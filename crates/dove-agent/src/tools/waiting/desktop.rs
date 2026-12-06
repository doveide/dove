//! The desktop's way of waiting for a person: a dialog. A message box, an
//! assertion, a "save changes?" box, an installer's page; and Windows' own
//! administrator prompt, for a program that asks to run something
//! elevated.
//!
//! [`decide`] is the decision about one window, over facts alone, and
//! [`elevating`] the one about the administrator prompt; [`Desktop`]
//! gathers the facts. Listing a program's windows is cheap and done at
//! every look; a window is read (its controls asked for their text, or
//! its UI Automation tree) only once it is shaped like a dialog and has
//! stood for a while.
//!
//! Windows only ([`dialog::WATCHED`]): elsewhere no window is listed, and
//! a program stopped at a dialog is reported as stalled, a minute in.

use std::{
    collections::HashMap,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use dove_agent_model::{ImageSource, ServiceState};

use super::{Detector, Limits, Reach, Seen, WaitReason};
use crate::tools::{
    ToolCx, ToolOutput,
    computer::dialog::{self, Contents, TopWindow},
    image_output,
    service::duration,
    util,
};

/// Whether a program's windows are looked at on this platform.
pub(crate) const WATCHES_WINDOWS: bool = dialog::WATCHED;

/// What a top-level window is shaped like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// A dialog box (the class Windows gives message boxes, assertions,
    /// task dialogs, common dialogs and many installers' wizards), a
    /// dialog of Windows Installer, or a window with a title bar that
    /// keeps the one it belongs to disabled while it is up.
    Dialog,
    /// Framed like a dialog: a title bar with neither a minimize nor a
    /// maximize box. A toolkit's own dialog is all this says of itself,
    /// and so is a small fixed window that asks nothing.
    Framed,
}

/// The window classes of a dialog: Windows' dialog box, and the dialogs
/// Windows Installer shows for a package (with a close box, or without).
const DIALOG_CLASSES: [&str; 3] = ["#32770", "MsiDialogCloseClass", "MsiDialogNoCloseClass"];

/// Window classes that are never a dialog, whatever their frame: tips,
/// menus, consoles, input method windows.
const NEVER: [&str; 7] =
    ["tooltips_class32", "#32768", "ConsoleWindowClass", "PseudoConsoleWindow", "CASCADIA_HOSTING_WINDOW_CLASS", "IME", "MSCTFIME UI"];

/// What `window` is shaped like; `None` for one that is no dialog: a
/// program's main window, a splash screen, a tooltip, a console, a tool
/// palette, anything hidden or minimized.
pub(crate) fn shape(window: &TopWindow) -> Option<Shape> {
    if !window.shown || NEVER.contains(&window.class.as_str()) {
        return None;
    }
    if DIALOG_CLASSES.contains(&window.class.as_str()) || (window.modal && window.caption) {
        Some(Shape::Dialog)
    } else if window.caption && !window.sizes && !window.tool {
        Some(Shape::Framed)
    } else {
        None
    }
}

/// What to make of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nothing, for now.
    No,
    /// Read what it says and offers, and decide again with that.
    Read,
    /// It waits for a person.
    Asks,
}

/// Whether a window of `shape` waits for a person: it has `stood` for
/// that long, its program has done no work for `idle` (`None`: not
/// measurable), and `contents` is what it says and offers, once read.
///
/// - A dialog that has stood for [`Limits::prompt`] is read. It asks when
///   it has a button to press and shows no progress bar: a dialog is the
///   program saying so itself, so whether the rest of the program still
///   works (a render thread, a server) doesn't matter.
/// - A window only framed like one is read once the program has also
///   done no work for [`Limits::prompt`], and asks on the same terms: a
///   small window of a program at work is its own business.
/// - A progress bar is a program working, however still it sits: when it
///   hangs there, that is a stall.
pub(crate) fn decide(shape: Shape, stood: Duration, idle: Option<Duration>, contents: Option<&Contents>, limits: &Limits) -> Verdict {
    let settled = stood >= limits.prompt
        && match shape {
            Shape::Dialog => true,
            Shape::Framed => idle.is_some_and(|idle| idle >= limits.prompt),
        };
    match contents {
        _ if !settled => Verdict::No,
        None => Verdict::Read,
        Some(contents) if !contents.buttons.is_empty() && !contents.busy => Verdict::Asks,
        Some(_) => Verdict::No,
    }
}

/// How much later than a program stops working Windows' administrator
/// prompt may come up and still be taken for the program's: Windows
/// starts the prompt as a process of its own, which takes a moment.
const PROMPT_LAG: Duration = Duration::from_secs(5);
/// How much earlier: a look sees that work stopped up to a look late.
const PROMPT_LEAD: Duration = Duration::from_millis(1500);

/// How long a program has neither printed nor worked; `None` where work
/// can't be measured.
fn still(quiet: Duration, idle: Option<Duration>) -> Option<Duration> {
    idle.map(|idle| idle.min(quiet))
}

/// Whether to ask if Windows shows its administrator prompt, which costs
/// a listing of every process: only for a program that just went still.
/// One still for longer was either asked about already or stopped for
/// something else.
pub(crate) fn may_elevate(quiet: Duration, idle: Option<Duration>, limits: &Limits) -> bool {
    still(quiet, idle).is_some_and(|still| still >= limits.prompt && still <= limits.prompt + PROMPT_LAG * 2)
}

/// Whether the administrator prompt Windows has shown for `prompt` looks
/// like this program's: the program went still as the prompt came up.
/// That is all there is to go by. The prompt is drawn by the system on a
/// desktop of its own, for whichever program asked: neither its text nor
/// who it is for can be read.
pub(crate) fn elevating(prompt: Duration, quiet: Duration, idle: Option<Duration>, limits: &Limits) -> bool {
    still(quiet, idle).is_some_and(|still| {
        still >= limits.prompt && prompt >= limits.prompt && prompt <= still + PROMPT_LEAD && still <= prompt + PROMPT_LAG
    })
}

/// The dialogs reported, each with its process, by whichever wait saw it
/// first: a dialog is news once, also to the wait after that one and to
/// the service a `bash` command goes on as.
static REPORTED: Mutex<Vec<(isize, u32)>> = Mutex::new(Vec::new());

fn reported(window: &TopWindow) -> bool {
    REPORTED.lock().unwrap_or_else(PoisonError::into_inner).contains(&(window.id, window.pid))
}

fn report(window: &TopWindow) {
    let mut reported = REPORTED.lock().unwrap_or_else(PoisonError::into_inner);
    // Windows that closed since: their handles may name others one day.
    reported.retain(|(id, _)| dialog::open(*id));
    reported.push((window.id, window.pid));
}

/// A window being watched.
struct Standing {
    /// Since when it has stood, or was last read and found not asking.
    since: Instant,
    /// How long it stands before it is read (again): longer each time.
    wait: Duration,
}

/// The desktop's detector: a dialog of the program, else Windows'
/// administrator prompt.
#[derive(Default)]
pub(crate) struct Desktop {
    /// The windows shaped like a dialog that this wait has seen.
    standing: HashMap<isize, Standing>,
    /// The administrator prompt was reported: once per wait.
    elevation: bool,
}

/// A window found not to ask is read again after this many times
/// [`Limits::prompt`] at most.
const REREAD: u32 = 30;

impl Desktop {
    /// The first dialog of the program that asks.
    fn dialog(&mut self, seen: &Seen<'_>) -> Option<WaitReason> {
        let windows = dialog::windows_of(seen.pids);
        let now = Instant::now();
        self.standing.retain(|id, _| windows.iter().any(|window| window.id == *id));
        for window in &windows {
            let Some(shape) = shape(window) else { continue };
            let standing = self.standing.entry(window.id).or_insert(Standing { since: now, wait: seen.limits.prompt });
            let stood = now.duration_since(standing.since);
            if stood < standing.wait || reported(window) || decide(shape, stood, seen.idle, None, seen.limits) != Verdict::Read {
                continue;
            }
            let Some(contents) = dialog::read(window.id) else { continue };
            if decide(shape, stood, seen.idle, Some(&contents), seen.limits) == Verdict::Asks {
                report(window);
                return Some(WaitReason::Dialog {
                    window: window.id,
                    title: window.title.clone(),
                    text: contents.text,
                    buttons: contents.buttons,
                    picture: dialog::picture(window.id),
                    guarded: dialog::outranks(window.pid),
                });
            }
            *standing = Standing { since: now, wait: (standing.wait * 2).min(seen.limits.prompt * REREAD) };
        }
        None
    }

    /// Windows' administrator prompt, when it looks like the program's.
    fn elevation(&mut self, seen: &Seen<'_>) -> Option<WaitReason> {
        if self.elevation || !may_elevate(seen.quiet, seen.idle, seen.limits) {
            return None;
        }
        let prompt = dialog::admin_prompt()?;
        elevating(prompt, seen.quiet, seen.idle, seen.limits).then(|| {
            self.elevation = true;
            WaitReason::Elevation { asked: prompt }
        })
    }
}

impl Detector for Desktop {
    fn detect(&mut self, seen: &Seen<'_>) -> Option<WaitReason> {
        if !dialog::WATCHED || seen.pids.is_empty() {
            return None;
        }
        self.dialog(seen).or_else(|| self.elevation(seen))
    }
}

impl WaitReason {
    /// Whether what a wait found the program waiting for is still there to
    /// see: a dialog while its window is up; the rest until the program
    /// prints again.
    pub(crate) fn holds(&self) -> bool {
        match self {
            WaitReason::Dialog { window, .. } => dialog::open(*window),
            _ => true,
        }
    }

    /// Whether this is news to an agent already told that the program
    /// waits: a dialog is, whatever was said before it; each is reported
    /// once.
    pub(crate) fn news(&self) -> bool {
        matches!(self, WaitReason::Dialog { .. })
    }

    /// Adds what the reason has to show to the result of the tool whose
    /// wait ended on it: a dialog's picture, as an image for the model
    /// that the chat shows beside the result.
    pub(crate) fn show(&self, cx: &ToolCx, output: &mut ToolOutput) {
        static SHOTS: AtomicU32 = AtomicU32::new(0);
        let WaitReason::Dialog { title, picture: Some(picture), .. } = self else { return };
        let dir = cx.agent_dir.join("screenshots");
        let millis = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
        let path = dir.join(format!("dialog-{millis}-{}.png", SHOTS.fetch_add(1, Ordering::Relaxed)));
        if std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, &picture.png)).is_err() {
            return;
        }
        let caption = if title.is_empty() { "The dialog".to_owned() } else { format!("The dialog “{title}”") };
        let shown = image_output(&path, Some(caption), ImageSource::Screenshot);
        if !shown.is_error {
            output.content.extend(shown.content);
            output.details.locations.extend(shown.details.locations);
            output.details.images.extend(shown.details.images);
        }
    }

    /// What the reason shows of the program, on one line of `max`
    /// characters at most, for the end of a service's card: a dialog's
    /// title, text and buttons.
    pub(crate) fn card_line(&self, max: usize) -> Option<String> {
        let WaitReason::Dialog { title, text, buttons, .. } = self else { return None };
        let head = if title.is_empty() { "Dialog:".to_owned() } else { format!("Dialog “{title}”:") };
        let tail: String = buttons.iter().map(|button| format!(" [{}]", button.name)).collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let room = max.saturating_sub(head.chars().count() + tail.chars().count() + 2);
        let text = if text.is_empty() { String::new() } else { format!(" {}", util::truncate_chars(&text, room).0) };
        Some(format!("{head}{text}{tail}"))
    }
}

/// [`WaitReason::brief`] of the desktop's reasons.
pub(super) fn brief(reason: &WaitReason) -> &'static str {
    match reason {
        WaitReason::Elevation { .. } => "it looks like it is waiting for an administrator prompt",
        _ => "it is showing a dialog",
    }
}

/// [`WaitReason::card`] of the desktop's reasons: `waiting for a click`,
/// `waiting for an administrator`.
pub(super) fn card(reason: &WaitReason) -> ServiceState {
    let on = if matches!(reason, WaitReason::Elevation { .. }) { "an administrator" } else { "a click" };
    ServiceState::Waiting { on: on.into() }
}

/// [`WaitReason::says`] of the desktop's reasons.
pub(super) fn says(reason: &WaitReason, subject: &str) -> String {
    match reason {
        WaitReason::Dialog { window, title, text, buttons, guarded, .. } => {
            let text = if text.is_empty() {
                "  (no text could be read from it)".to_owned()
            } else {
                text.lines().map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
            };
            let buttons: Vec<String> =
                buttons.iter().map(|button| format!("{}{}", button.name, if button.default { " (the default)" } else { "" })).collect();
            let guarded = if *guarded {
                "\nIts program runs as administrator, which dove does not: Windows lets dove read this dialog, but not take \
                 its picture or press its buttons."
            } else {
                ""
            };
            format!(
                "{subject} is showing a dialog and waits for someone to answer it. Window {window}, titled \"{title}\", \
                 says:\n{text}\nIts buttons: {}.{guarded}",
                buttons.join(", ")
            )
        }
        WaitReason::Elevation { asked } => format!(
            "{subject} looks like it is waiting for Windows' administrator prompt (User Account Control): the prompt came \
             up {} ago, as it went still. The prompt is Windows' own, on a desktop of its own: what it says and which \
             program it is for can't be read from here, and it can't be answered from here.",
            duration(*asked)
        ),
        _ => String::new(),
    }
}

/// [`WaitReason::next`] of the desktop's reasons.
pub(super) fn next(reason: &WaitReason, reach: Reach<'_>) -> String {
    const ASK: &str = "If only the user can decide, `ask` them, quoting the dialog.";
    const UNELEVATED: &str = "do the step without administrator rights where that works (a per-user install, a folder of \
                              your own, a flag)";
    const APPROVE: &str = "Only a person at this computer can approve it: if the step has to run as administrator, `ask` \
                           the user to approve the prompt, or to run that step themselves.";
    match (reason, reach) {
        (WaitReason::Dialog { window, buttons, guarded, .. }, Reach::Service(name) | Reach::Kept(name)) => {
            let button = buttons.iter().find(|button| button.default).or(buttons.first()).map_or("OK", |button| &button.name);
            let (stop, wait) = if matches!(reach, Reach::Service(_)) { (format!("`stop` `{name}`"), "`wait`") } else { ("`service stop` it".to_owned(), "`service wait`") };
            let kept = if matches!(reach, Reach::Kept(_)) { format!(" It keeps running as service `{name}`.") } else { String::new() };
            let past = if *guarded {
                format!("{stop} (nothing here can press its buttons), or `ask` the user to answer the dialog")
            } else {
                format!(
                    "press one of its buttons with the `computer` tool ({{\"op\": \"click\", \"window\": {window}, \"element\": \
                     \"{button}\"}}) or {stop}"
                )
            };
            let ask = if *guarded { String::new() } else { format!(" {ASK}") };
            format!(
                "It says why the program stopped: read it.{kept} To get past it, {past}; then fix what it reports and run \
                 it again.{ask} If the dialog is the program working as it should, {wait} again: a dialog is reported once."
            )
        }
        (WaitReason::Dialog { .. }, Reach::Stopped) => format!(
            "It says why the program stopped: read it. The command was stopped, and the dialog went with it. Fix what it \
             reports and run it again; a program that needs a button pressed to go on, start with the `service` tool: it \
             keeps running there, and the `computer` tool can press the button. {ASK}"
        ),
        (WaitReason::Elevation { .. }, Reach::Service(name)) => format!(
            "`stop` `{name}` and {UNELEVATED}. {APPROVE} If it is only slow, `wait` again: this is reported once."
        ),
        (WaitReason::Elevation { .. }, Reach::Stopped) => format!("It was stopped. Run it again and {UNELEVATED}. {APPROVE}"),
        (WaitReason::Elevation { .. }, Reach::Kept(name)) => format!(
            "It keeps running as service `{name}`: `service stop` it and {UNELEVATED}. {APPROVE} If it is only slow, \
             `service wait` for it."
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::computer::Button;

    fn window(class: &str) -> TopWindow {
        TopWindow { id: 1, pid: 1, class: class.into(), title: "t".into(), shown: true, caption: true, sizes: false, tool: false, modal: false }
    }

    /// Which window is shaped like a dialog.
    #[test]
    fn a_dialog_is_told_from_a_programs_other_windows() {
        let main = TopWindow { sizes: true, ..window("MyAppMainWindow") };
        let splash = TopWindow { caption: false, ..window("MyAppSplash") };
        #[rustfmt::skip]
        let table: &[(TopWindow, Option<Shape>, &str)] = &[
            (window("#32770"),                                            Some(Shape::Dialog), "a message box, an assertion, a task dialog"),
            (TopWindow { sizes: true, ..window("#32770") },               Some(Shape::Dialog), "an installer's wizard, which can be minimized"),
            (TopWindow { sizes: true, ..window("MsiDialogCloseClass") },  Some(Shape::Dialog), "a page of a Windows Installer package"),
            (window("MsiDialogNoCloseClass"),                             Some(Shape::Dialog), "the same, one that can't be closed"),
            (TopWindow { shown: false, ..window("MsiHiddenWindow") },     None,                "Windows Installer's hidden window"),
            (TopWindow { caption: false, ..window("#32770") },            Some(Shape::Dialog), "a dialog box drawn without a title bar"),
            (TopWindow { modal: true, ..main.clone() },                   Some(Shape::Dialog), "a form shown modally: its owner is disabled"),
            (TopWindow { modal: true, ..window("SunAwtDialog") },         Some(Shape::Dialog), "a toolkit's modal dialog"),
            (window("Qt6QWindowIcon"),                                    Some(Shape::Framed), "a toolkit's dialog without an owner"),
            (main.clone(),                                                None,                "a program's main window"),
            (TopWindow { title: String::new(), ..main.clone() },          None,                "an untitled main window"),
            (splash.clone(),                                              None,                "a splash screen"),
            (TopWindow { modal: true, ..splash },                         None,                "a popup of a disabled window, without a title bar"),
            (TopWindow { caption: false, modal: true, ..window("tooltips_class32") }, None,    "a tooltip"),
            (TopWindow { modal: true, ..window("tooltips_class32") },     None,                "a tooltip, whatever its frame"),
            (window("#32768"),                                            None,                "a menu"),
            (TopWindow { sizes: true, ..window("ConsoleWindowClass") },   None,                "a console"),
            (window("PseudoConsoleWindow"),                               None,                "a hidden console's window"),
            (window("IME"),                                               None,                "an input method's window"),
            (TopWindow { tool: true, ..window("MyAppPalette") },          None,                "a tool palette"),
            (TopWindow { shown: false, ..window("#32770") },              None,                "a dialog box that is hidden or minimized"),
            (TopWindow { shown: false, modal: true, ..main },             None,                "a hidden window"),
        ];
        for (window, expected, why) in table {
            assert_eq!(shape(window), *expected, "{why}: {window:?}");
        }
    }

    /// The decision table: `(shape, stood ms, idle ms, contents, what)`.
    #[test]
    fn a_window_waits_for_a_person_only_on_these_facts() {
        let limits =
            Limits { look: Duration::from_millis(250), prompt: Duration::from_secs(1), guess: Duration::from_secs(5), stalled: Duration::from_secs(60) };
        let button = |name: &str| Button { name: name.into(), default: false };
        let asks = Contents { text: "Save changes?".into(), buttons: vec![button("Yes"), button("No")], busy: false };
        let silent = Contents { text: String::new(), buttons: vec![button("OK")], busy: false };
        let working = Contents { text: "Copying files…".into(), buttons: vec![button("Cancel")], busy: true };
        let notice = Contents { text: "Please wait…".into(), buttons: Vec::new(), busy: false };
        use Shape::{Dialog, Framed};
        use Verdict::{Asks, No, Read};
        #[rustfmt::skip]
        let table: &[(Shape, u64, Option<u64>, Option<&Contents>, Verdict, &str)] = &[
            // A dialog box, or a modal window.
            (Dialog, 0,      Some(0),      None,           No,   "just up: it may be gone again at once"),
            (Dialog, 900,    Some(900),    None,           No,   "not yet a second"),
            (Dialog, 1_000,  Some(1_000),  None,           Read, "it has stood for a second: worth reading"),
            (Dialog, 1_000,  Some(0),      None,           Read, "the rest of the program is busy: a dialog is read all the same"),
            (Dialog, 1_000,  None,         None,           Read, "work can't be measured: the same"),
            (Dialog, 1_000,  Some(1_000),  Some(&asks),    Asks, "text and buttons"),
            (Dialog, 1_000,  Some(0),      Some(&asks),    Asks, "a message box over a program that keeps rendering"),
            (Dialog, 1_000,  None,         Some(&asks),    Asks, "work can't be measured"),
            (Dialog, 1_000,  Some(1_000),  Some(&silent),  Asks, "a button and no text is still a button to press"),
            (Dialog, 60_000, Some(60_000), Some(&working), No,   "a progress bar: working, however long (a stall, if it hangs)"),
            (Dialog, 60_000, Some(60_000), Some(&notice),  No,   "nothing to press: it asks nothing"),
            (Dialog, 900,    Some(900),    Some(&asks),    No,   "read too early is still too early"),
            // A window only framed like a dialog.
            (Framed, 1_000,  Some(1_000),  None,           Read, "stood for a second, and the program does nothing"),
            (Framed, 60_000, Some(900),    None,           No,   "the program worked a moment ago: its window is its own business"),
            (Framed, 60_000, Some(0),      None,           No,   "a small window of a program at work"),
            (Framed, 60_000, None,         None,           No,   "work can't be measured: the frame alone is not enough"),
            (Framed, 900,    Some(60_000), None,           No,   "idle, but the window just came up"),
            (Framed, 1_000,  Some(1_000),  Some(&asks),    Asks, "a toolkit's message box"),
            (Framed, 1_000,  Some(1_000),  Some(&notice),  No,   "a small window without a button: an about box, a status window"),
            (Framed, 1_000,  Some(1_000),  Some(&working), No,   "a progress window"),
            (Framed, 1_000,  Some(0),      Some(&asks),    No,   "the program went back to work while it was read"),
        ];
        for &(shape, stood, idle, contents, expected, why) in table {
            let verdict = decide(shape, Duration::from_millis(stood), idle.map(Duration::from_millis), contents, &limits);
            assert_eq!(verdict, expected, "{why}");
        }
    }

    /// `(prompt up for ms, quiet ms, idle ms, asked about, taken for the
    /// program's)`.
    #[test]
    fn the_administrator_prompt_is_taken_for_the_programs_only_when_both_began_together() {
        let limits =
            Limits { look: Duration::from_millis(250), prompt: Duration::from_secs(1), guess: Duration::from_secs(5), stalled: Duration::from_secs(60) };
        #[rustfmt::skip]
        let table: &[(u64, u64, Option<u64>, bool, bool, &str)] = &[
            (1_500,   2_000,   Some(2_000),   true,  true,  "it went still, the prompt came up half a second later"),
            (1_000,   5_500,   Some(5_500),   true,  true,  "a slow machine: the prompt took four and a half seconds"),
            (2_000,   90_000,  Some(1_200),   true,  true,  "silent all along, but it worked until the prompt came up"),
            (2_000,   1_200,   Some(90_000),  true,  true,  "idle all along, but it printed as it asked"),
            (2_400,   1_000,   Some(1_000),   true,  true,  "the look saw the work stop a second late"),
            (800,     1_500,   Some(1_500),   true,  false, "the prompt is not a second old: wait for the next look"),
            (500,     700,     Some(700),     false, false, "not still for a second yet"),
            (1_000,   7_000,   Some(7_000),   true,  false, "it had been still for six seconds when the prompt came up: someone else's"),
            (30_000,  12_000,  Some(12_000),  false, false, "still for too long to ask: said already, or not this"),
            (30_000,  2_000,   Some(2_000),   true,  false, "the prompt was up long before it went still: someone else's"),
            (1_500,   2_000,   Some(0),       false, false, "it is working: whoever the prompt is for, it isn't waiting"),
            (1_500,   2_000,   None,          false, false, "work can't be measured: silence alone says nothing"),
        ];
        for &(prompt, quiet, idle, asked, expected, why) in table {
            let (prompt, quiet, idle) = (Duration::from_millis(prompt), Duration::from_millis(quiet), idle.map(Duration::from_millis));
            assert_eq!(may_elevate(quiet, idle, &limits), asked, "asked: {why}");
            assert_eq!(elevating(prompt, quiet, idle, &limits), expected, "{why}");
        }
    }

    #[test]
    fn the_desktops_reasons_say_what_is_shown_and_how_to_go_on() {
        let button = |name: &str, default| Button { name: name.into(), default };
        let dialog = |guarded| WaitReason::Dialog {
            window: 1312646,
            title: "Renderer error".into(),
            text: "Could not load shader 'water.frag'.\nThe renderer cannot start.".into(),
            buttons: vec![button("Retry", false), button("Cancel", true)],
            picture: None,
            guarded,
        };
        let shown = dialog(false);
        assert_eq!(shown.brief(), "it is showing a dialog");
        assert_eq!(
            shown.says("`game`"),
            "`game` is showing a dialog and waits for someone to answer it. Window 1312646, titled \"Renderer error\", says:\n  Could \
             not load shader 'water.frag'.\n  The renderer cannot start.\nIts buttons: Retry, Cancel (the default)."
        );
        assert_eq!(shown.card(), ServiceState::Waiting { on: "a click".into() });
        assert_eq!(
            shown.card_line(200).as_deref(),
            Some("Dialog “Renderer error”: Could not load shader 'water.frag'. The renderer cannot start. [Retry] [Cancel]")
        );
        let short = shown.card_line(60).unwrap();
        assert!(short.chars().count() <= 60 && short.ends_with("… [Retry] [Cancel]"), "{short}");
        assert!(shown.news() && !WaitReason::Stalled { quiet: Duration::ZERO, reading: false }.news());

        // The default button is the one to name; a service is stopped by its name.
        let next = shown.next(Reach::Service("game"));
        let press = "To get past it, press one of its buttons with the `computer` tool ({\"op\": \"click\", \"window\": 1312646, \
                     \"element\": \"Cancel\"}) or `stop` `game`; then fix what it reports and run it again.";
        assert!(next.starts_with("It says why the program stopped: read it. To get past it, press") && next.contains(press), "{next}");
        assert!(next.contains("If only the user can decide, `ask` them, quoting the dialog."), "{next}");
        assert!(next.ends_with("`wait` again: a dialog is reported once."), "{next}");
        let kept = shown.next(Reach::Kept("game"));
        assert!(kept.starts_with("It says why the program stopped: read it. It keeps running as service `game`. To get past it, press"), "{kept}");
        assert!(kept.contains("or `service stop` it;") && kept.ends_with("`service wait` again: a dialog is reported once."), "{kept}");
        let stopped = shown.next(Reach::Stopped);
        assert!(stopped.contains("The command was stopped, and the dialog went with it.") && !stopped.contains("\"op\""), "{stopped}");

        // A dialog of a program that runs as administrator: read, and out of reach.
        let guarded = dialog(true);
        assert!(guarded.says("It").ends_with(
            "Its buttons: Retry, Cancel (the default).\nIts program runs as administrator, which dove does not: Windows lets dove \
             read this dialog, but not take its picture or press its buttons."
        ));
        let next = guarded.next(Reach::Service("game"));
        assert!(next.contains("To get past it, `stop` `game` (nothing here can press its buttons), or `ask` the user to answer the dialog;"), "{next}");
        assert!(!next.contains("`computer`"), "{next}");

        // Nothing read of it, nothing titled: still a window and its buttons.
        let bare = WaitReason::Dialog { window: 7, title: String::new(), text: String::new(), buttons: vec![button("OK", false)], picture: None, guarded: false };
        assert!(bare.says("It").contains("Window 7, titled \"\", says:\n  (no text could be read from it)\nIts buttons: OK."));
        assert_eq!(bare.card_line(200).as_deref(), Some("Dialog: [OK]"));
        assert!(bare.next(Reach::Service("app")).contains("\"element\": \"OK\""));

        let elevation = WaitReason::Elevation { asked: Duration::from_millis(2500) };
        assert_eq!(elevation.brief(), "it looks like it is waiting for an administrator prompt");
        assert_eq!(
            elevation.says("`setup`"),
            "`setup` looks like it is waiting for Windows' administrator prompt (User Account Control): the prompt came up 2.5s ago, \
             as it went still. The prompt is Windows' own, on a desktop of its own: what it says and which program it is for can't \
             be read from here, and it can't be answered from here."
        );
        assert_eq!(elevation.card(), ServiceState::Waiting { on: "an administrator".into() });
        assert_eq!(elevation.card_line(200), None);
        assert!(!elevation.news() && elevation.holds());
        let next = elevation.next(Reach::Service("setup"));
        assert!(next.starts_with("`stop` `setup` and do the step without administrator rights where that works"), "{next}");
        assert!(next.contains("`ask` the user to approve the prompt") && next.ends_with("`wait` again: this is reported once."), "{next}");
        assert!(elevation.next(Reach::Kept("setup")).starts_with("It keeps running as service `setup`: `service stop` it and do the step"));
        assert!(elevation.next(Reach::Stopped).starts_with("It was stopped. Run it again and do the step without administrator rights"));
    }
}
