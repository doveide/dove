//! The desktop's way of waiting for a person: a dialog. A message box, an
//! assertion, a "save changes?" box, an installer's page.
//!
//! [`shape`], [`is_main`] and [`decide`] are the decision about one
//! window, over facts alone; [`Desktop`] gathers the facts and keeps the
//! books: since when each window has stood, which is the program's own
//! main window, what was already said ([`Memory`]). Listing a program's
//! windows is cheap and done on a clock of its own, whatever the program
//! prints ([`super::Lookout::dialog`]); a window is read (its controls,
//! or its element tree) only once it is shaped like a dialog and has
//! stood for a while, and a read takes [`READ`] at most.
//!
//! Where other programs' windows can't be listed ([`watches_windows`]
//! false: Wayland) a program stopped at a dialog is reported as stalled,
//! a minute in. Windows' administrator prompt is not a window of the
//! program, nor one that can be listed: a program waiting for it is
//! reported as stalled.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use dove_agent_model::{ImageSource, ServiceState};

use super::{Limits, Reach, WaitReason};
use crate::tools::{
    ToolCx, ToolOutput,
    computer::{
        Button, Picture,
        dialog::{self, Contents, TopWindow},
    },
    image_output, util,
};

/// Whether a program's windows are looked at in this session.
pub(crate) fn watches_windows() -> bool {
    dialog::watched()
}

/// The longest reading one window may hold a wait: its controls are
/// asked for their text one after the other until this has passed or one
/// of them doesn't answer. A wait's deadline, when sooner, ends it too.
pub(crate) const READ: Duration = Duration::from_millis(500);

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

/// The window classes of a dialog box: Windows' class, a macOS window's
/// Accessibility subrole, an X11 window's `_NET_WM_WINDOW_TYPE`.
const DIALOG_CLASSES: [&str; 4] = ["#32770", "AXDialog", "AXSystemDialog", "dialog"];

/// The dialogs Windows Installer shows for a package (with a close box,
/// or without): pages of an installer, never a program's own window.
const INSTALLER_CLASSES: [&str; 2] = ["MsiDialogCloseClass", "MsiDialogNoCloseClass"];

/// Window classes that are never a dialog, whatever their frame: tips,
/// menus, consoles, input method windows.
const NEVER: [&str; 7] =
    ["tooltips_class32", "#32768", "ConsoleWindowClass", "PseudoConsoleWindow", "CASCADIA_HOSTING_WINDOW_CLASS", "IME", "MSCTFIME UI"];

/// What `window` is shaped like; `None` for one that is no dialog: a
/// program's ordinary main window, a splash screen, a tooltip, a console,
/// a tool palette, anything hidden or minimized.
pub(crate) fn shape(window: &TopWindow) -> Option<Shape> {
    let class = window.class.as_str();
    if !window.shown || NEVER.contains(&class) {
        return None;
    }
    if DIALOG_CLASSES.contains(&class) || INSTALLER_CLASSES.contains(&class) || (window.modal && window.caption) {
        Some(Shape::Dialog)
    } else if window.caption && !window.sizes && !window.tool {
        Some(Shape::Framed)
    } else {
        None
    }
}

/// Whether `window` is the program itself rather than a dialog of it,
/// whatever its shape: it belongs to no other window and was `first`,
/// the program's only titled window when it came up. A program whose
/// main window is a dialog box shows one of these. An installer's page
/// never is: the installer is its pages.
pub(crate) fn is_main(window: &TopWindow, first: bool) -> bool {
    first && !window.owned && !INSTALLER_CLASSES.contains(&window.class.as_str())
}

/// What is known of a window when it is decided on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Facts<'a> {
    pub shape: Shape,
    /// It is the program's own main window ([`is_main`]).
    pub main: bool,
    /// For how long it has stood (or since it was last read).
    pub stood: Duration,
    /// For how long its program has done no work; `None`: not known.
    pub idle: Option<Duration>,
    /// What it says and offers, once read.
    pub contents: Option<&'a Contents>,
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

/// Whether a window waits for a person.
///
/// - A dialog that has stood for [`Limits::prompt`] is read. It asks when
///   it has a button to press and shows no progress bar: a dialog is the
///   program saying so itself, so whether the rest of the program still
///   works or prints (a render thread, a server) doesn't matter.
/// - A window only framed like one is read once the program has also
///   done no work for [`Limits::prompt`], and asks on the same terms: a
///   small window of a program at work is its own business.
/// - The program's own main window is the program, not a question, even
///   when it is a dialog box with buttons. It asks only when it has the
///   shape of a message box (a program that is nothing but its
///   `MessageBox`) or shows a licence to read (an installer's page); one
///   that is only framed like a dialog is never read.
/// - A progress bar is a program working, however still it sits: when it
///   hangs there, that is a stall.
pub(crate) fn decide(facts: &Facts<'_>, limits: &Limits) -> Verdict {
    let settled = facts.stood >= limits.prompt
        && match facts.shape {
            Shape::Dialog => true,
            Shape::Framed => !facts.main && facts.idle.is_some_and(|idle| idle >= limits.prompt),
        };
    match facts.contents {
        _ if !settled => Verdict::No,
        None => Verdict::Read,
        Some(contents) if contents.buttons.is_empty() || contents.busy => Verdict::No,
        Some(contents) if facts.main && !contents.plain && !contents.licence => Verdict::No,
        Some(_) => Verdict::Asks,
    }
}

/// What a dialog says: its title, text and buttons, and whether its
/// window answered the read (`hung` when it didn't).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Said {
    title: String,
    text: String,
    buttons: Vec<Button>,
    hung: bool,
}

impl Said {
    fn is(&self, title: &str, contents: &Contents) -> bool {
        self.title == title && self.text == contents.text && self.buttons == contents.buttons && self.hung == contents.unanswered
    }
}

/// A dialog the agent was told of, and what became of it since.
struct Told {
    /// What it said when the agent was last told.
    said: Said,
    /// It still shows that, as far as the last read that could tell saw.
    shows: bool,
    /// What the last read found it saying instead: news when the next
    /// read finds the same (a text that keeps changing never is).
    changed: Option<Said>,
    /// How many times the agent was told of this window.
    times: u32,
}

/// What the waits remember of windows from one to the next, and from a
/// `bash` command to the service it goes on as: a dialog is news once,
/// and a program's main window stays its main window. Both are forgotten
/// when the window is no longer shown (its handle may name another one
/// day).
#[derive(Default)]
pub(crate) struct Memory {
    /// The dialogs the agent was told of: a window that says something
    /// else now may be news again.
    told: HashMap<isize, Told>,
    /// The windows found to be their program's own main window.
    mains: HashSet<isize>,
}

impl Memory {
    /// Whether window `id`, read as `title` and `contents` and found to
    /// ask, is news. One the agent wasn't told of is. One it was is news
    /// again when its buttons changed, or when what it says changed and
    /// the read before found it saying the same; [`TOLD`] times at most.
    /// A read of a window that didn't answer and one of a window that did
    /// are never compared: a text box reads empty in one, and the default
    /// button is unknown.
    fn news(&mut self, id: isize, title: &str, contents: &Contents, asks: bool) -> bool {
        let Some(told) = self.told.get_mut(&id) else { return asks };
        if told.said.hung != contents.unanswered {
            return false;
        }
        if told.said.is(title, contents) {
            told.shows = true;
            told.changed = None;
            return false;
        }
        told.shows = false;
        let still = told.changed.as_ref().is_some_and(|changed| changed.is(title, contents));
        let news = asks && told.times < TOLD && (still || told.said.buttons != contents.buttons);
        if !still {
            let read =
                Said { title: title.to_owned(), text: contents.text.clone(), buttons: contents.buttons.clone(), hung: contents.unanswered };
            told.changed = Some(read);
        }
        news
    }
}

pub(super) static MEMORY: LazyLock<Mutex<Memory>> = LazyLock::new(Mutex::default);

fn locked(memory: &Mutex<Memory>) -> std::sync::MutexGuard<'_, Memory> {
    memory.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The agent was told `reason`: a dialog is remembered with what it said.
fn remember(memory: &Mutex<Memory>, reason: &WaitReason) {
    let WaitReason::Dialog { window, title, text, buttons, hung, .. } = reason else { return };
    let said = Said { title: title.clone(), text: text.clone(), buttons: buttons.clone(), hung: *hung };
    let mut memory = locked(memory);
    let times = memory.told.get(window).map_or(0, |told| told.times) + 1;
    memory.told.insert(*window, Told { said, shows: true, changed: None, times });
}

/// Whether the dialog of `reason` is still what its window, `open` or
/// not, was last known to show.
fn held(memory: &Mutex<Memory>, reason: &WaitReason, open: impl Fn(isize) -> bool) -> bool {
    let WaitReason::Dialog { window, title, text, buttons, hung, .. } = reason else { return true };
    let same = locked(memory).told.get(window).is_some_and(|told| {
        let said = &told.said;
        told.shows && said.title == *title && said.text == *text && said.buttons == *buttons && said.hung == *hung
    });
    same && open(*window)
}

/// Where windows are listed and read: the desktop ([`Screen`]), or a
/// test's own.
pub(crate) trait Desk {
    fn windows(&self, pids: &[u32]) -> Vec<TopWindow>;
    fn read(&self, id: isize, until: Instant) -> Option<Contents>;
    fn picture(&self, id: isize) -> Option<Picture>;
    fn open(&self, id: isize) -> bool;
    fn outranks(&self, pid: u32) -> bool;
}

/// The real desktop.
pub(super) struct Screen;

impl Desk for Screen {
    fn windows(&self, pids: &[u32]) -> Vec<TopWindow> {
        dialog::windows_of(pids)
    }

    fn read(&self, id: isize, until: Instant) -> Option<Contents> {
        dialog::read(id, until)
    }

    fn picture(&self, id: isize) -> Option<Picture> {
        dialog::picture(id)
    }

    fn open(&self, id: isize) -> bool {
        dialog::open(id)
    }

    fn outranks(&self, pid: u32) -> bool {
        dialog::outranks(pid)
    }
}

/// A window being watched.
struct Standing {
    /// Since when it has stood, or was last read and found not to be
    /// news.
    since: Instant,
    /// How long it stands before it is read (again): longer each time.
    wait: Duration,
}

/// A window found not to ask is read again after this many times
/// [`Limits::prompt`] at most; one the agent was told of, which may turn
/// its page, after [`REREAD_SAID`] times.
const REREAD: u32 = 30;
const REREAD_SAID: u32 = 4;

/// How many times the agent is told of one window at most, while it is
/// up: a dialog that keeps saying something new (a value it shows, a
/// countdown slower than the reads) doesn't end every wait.
const TOLD: u32 = 5;

/// How long after a told window was found saying something else it is
/// read again: news if it still says that then. Longer than a second, so
/// that a value it shows or a countdown, which changes every second or
/// faster, never holds still.
const HOLD: Duration = Duration::from_secs(2);

/// How long a dialog stands, its program doing no work all the while,
/// before a command nobody can take over is stopped for it: long enough
/// for a dialog the program closes itself (a UI test's own, a message box
/// that times out) to go.
pub(crate) const STOP_AFTER: Duration = Duration::from_secs(10);

/// One wait's eye on its program's windows.
#[derive(Default)]
pub(crate) struct Desktop {
    /// The windows shaped like a dialog that this wait has seen.
    standing: HashMap<isize, Standing>,
    /// Every titled window of the program this wait has seen.
    known: HashSet<isize>,
    /// Where a dialog stops the program: it counts only once it has stood
    /// this long and the program has done no work for as long.
    sure: Option<Duration>,
}

impl Desktop {
    /// An eye for a wait that stops the program on a dialog: one counts
    /// after [`STOP_AFTER`] of standing over an idle program.
    pub fn sure() -> Self {
        Self { sure: Some(STOP_AFTER), ..Self::default() }
    }

    /// The first dialog of the processes `pids` that asks and is news,
    /// the program having done no work for `idle` (`None`: not known).
    /// The caller says so when it tells the agent ([`WaitReason::said`]);
    /// until then the dialog stays news.
    #[allow(clippy::too_many_arguments)] // The facts of one look, and where they come from.
    pub(super) fn look_at(
        &mut self,
        desk: &dyn Desk,
        memory: &Mutex<Memory>,
        now: Instant,
        pids: &[u32],
        idle: Option<Duration>,
        limits: &Limits,
        until: Option<Instant>,
    ) -> Option<WaitReason> {
        let windows = desk.windows(pids);
        {
            let mut memory = locked(memory);
            memory.told.retain(|id, _| desk.open(*id));
            memory.mains.retain(|id| desk.open(*id));
        }
        let titled: Vec<isize> = windows.iter().filter(|window| window.shown && window.caption).map(|window| window.id).collect();
        // The program's first titled window, alone: the program itself.
        let first = if self.known.is_empty() && titled.len() == 1 { titled.first().copied() } else { None };
        self.known.extend(&titled);
        self.standing.retain(|id, _| windows.iter().any(|window| window.id == *id && window.shown));
        let decided = match self.sure {
            Some(sure) => Limits { prompt: limits.prompt.max(sure), ..*limits },
            None => *limits,
        };
        let idle_enough = self.sure.is_none_or(|sure| idle.is_some_and(|idle| idle >= sure));
        for window in &windows {
            let Some(shape) = shape(window) else { continue };
            let main = {
                let mut memory = locked(memory);
                if is_main(window, first == Some(window.id)) {
                    memory.mains.insert(window.id);
                }
                memory.mains.contains(&window.id)
            };
            let standing = self.standing.entry(window.id).or_insert(Standing { since: now, wait: limits.prompt });
            let stood = now.duration_since(standing.since);
            let facts = Facts { shape, main, stood, idle, contents: None };
            if stood < standing.wait || !idle_enough || decide(&facts, &decided) != Verdict::Read {
                continue;
            }
            let deadline = until.map_or(now + READ, |until| until.min(now + READ));
            let Some(contents) = desk.read(window.id, deadline) else { continue };
            let asks = decide(&Facts { contents: Some(&contents), ..facts }, &decided) == Verdict::Asks;
            let (news, told, changed) = {
                let mut memory = locked(memory);
                let news = memory.news(window.id, &window.title, &contents, asks);
                let told = memory.told.get(&window.id);
                (news, told.is_some(), told.is_some_and(|told| told.changed.is_some()))
            };
            if news {
                // A window that doesn't answer can't draw itself either.
                let picture = if contents.unanswered { None } else { desk.picture(window.id) };
                return Some(WaitReason::Dialog {
                    window: window.id,
                    title: window.title.clone(),
                    text: contents.text,
                    buttons: contents.buttons,
                    picture,
                    guarded: desk.outranks(window.pid),
                    hung: contents.unanswered,
                });
            }
            // A told window that says something else is read again soon,
            // to see whether that holds.
            let most = limits.prompt * if told { REREAD_SAID } else { REREAD };
            let wait = if changed { HOLD } else { (standing.wait * 2).min(most) };
            *standing = Standing { since: now, wait };
        }
        None
    }
}

impl WaitReason {
    /// The agent is being told this: a dialog is remembered, so that it
    /// is news once, to this wait and the ones after it.
    pub(crate) fn said(&self) {
        remember(&MEMORY, self);
    }

    /// Whether what a wait found the program waiting for is still there to
    /// see: a dialog while its window is up and says what it said; the
    /// rest until the program prints again.
    pub(crate) fn holds(&self) -> bool {
        held(&MEMORY, self, dialog::open)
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

/// [`WaitReason::brief`] of a dialog.
pub(super) fn brief() -> &'static str {
    "it is showing a dialog"
}

/// [`WaitReason::card`] of a dialog: `waiting for a click`.
pub(super) fn card() -> ServiceState {
    ServiceState::Waiting { on: "a click".into() }
}

/// [`WaitReason::says`] of a dialog.
pub(super) fn says(reason: &WaitReason, subject: &str) -> String {
    let WaitReason::Dialog { window, title, text, buttons, guarded, hung, .. } = reason else { return String::new() };
    let text = if text.is_empty() {
        "  (no text could be read from it)".to_owned()
    } else {
        text.lines().map(|line| format!("  {line}")).collect::<Vec<_>>().join("\n")
    };
    let buttons: Vec<String> =
        buttons.iter().map(|button| format!("{}{}", button.name, if button.default { " (the default)" } else { "" })).collect();
    let hung = if *hung {
        "\nThe window did not answer when asked (its program is busy or hung): this is what could be read without it, and no \
         picture of it could be taken."
    } else {
        ""
    };
    let guarded = if *guarded {
        "\nIts program runs as administrator, which dove does not: Windows lets dove read this dialog, but not take its \
         picture or press its buttons."
    } else {
        ""
    };
    format!(
        "{subject} is showing a dialog and waits for someone to answer it. Window {window}, titled \"{title}\", says:\n{text}\nIts \
         buttons: {}.{hung}{guarded}",
        buttons.join(", ")
    )
}

/// [`WaitReason::next`] of a dialog. The buttons are named by the
/// result; which one fits is the agent's to decide (the default is only
/// what Enter would press).
pub(super) fn next(reason: &WaitReason, reach: Reach<'_>) -> String {
    const ASK: &str = "If only the user can decide, `ask` them, quoting the dialog.";
    let WaitReason::Dialog { window, guarded, hung, .. } = reason else { return String::new() };
    let name = match reach {
        Reach::Service(name) | Reach::Kept(name) => name,
        Reach::Stopped => {
            return format!(
                "It says why the program stopped: read it. The command was stopped, and the dialog went with it. Fix what it \
                 reports and run it again; a program that needs a button pressed to go on, start with the `service` tool: it \
                 keeps running there, and the `computer` tool can press the button. {ASK}"
            );
        }
    };
    let service = matches!(reach, Reach::Service(_));
    let (stop, wait) = if service { (format!("`stop` `{name}`"), "`wait`") } else { ("`service stop` it".to_owned(), "`service wait`") };
    let kept = if service { String::new() } else { format!(" It keeps running as service `{name}`.") };
    let past = if *hung {
        format!("{stop} (a window that doesn't answer can't be pressed)")
    } else if *guarded {
        format!("{stop} (nothing here can press its buttons), or `ask` the user to answer the dialog")
    } else {
        format!(
            "get the button that fits pressed (with the `computer` tool, if you have it: {{\"op\": \"click\", \"window\": {window}, \
             \"element\": \"<the button's name>\"}}; without it, `ask` the user to press it) or {stop}"
        )
    };
    let ask = if *hung || *guarded { String::new() } else { format!(" {ASK}") };
    format!(
        "It says why the program stopped: read it.{kept} To get past it, {past}; then fix what it reports and run it again.{ask} \
         If the dialog is the program working as it should, {wait} again: a dialog is reported once."
    )
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use dove_os::process::Census;

    use super::*;
    use crate::tools::waiting::Lookout;

    const LIMITS: Limits = Limits {
        look: Duration::from_millis(250),
        prompt: Duration::from_secs(1),
        guess: Duration::from_secs(5),
        stalled: Duration::from_secs(60),
        served: Duration::from_secs(20),
        quiet_cap: Duration::from_secs(600),
    };

    fn window(class: &str) -> TopWindow {
        TopWindow { id: 1, pid: 1, class: class.into(), title: "t".into(), shown: true, caption: true, ..TopWindow::default() }
    }

    fn button(name: &str, default: bool) -> Button {
        Button { name: name.into(), default }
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
            (TopWindow { owned: true, modal: true, ..main.clone() },      Some(Shape::Dialog), "a form shown modally: its owner is disabled"),
            (TopWindow { owned: true, modal: true, ..window("SunAwtDialog") }, Some(Shape::Dialog), "a toolkit's modal dialog"),
            (TopWindow { owned: true, ..window("AXDialog") },             Some(Shape::Dialog), "a Mac app's dialog"),
            (TopWindow { sizes: true, ..window("dialog") },               Some(Shape::Dialog), "an X11 window typed a dialog"),
            (TopWindow { sizes: true, ..window("AXStandardWindow") },     None,                "a Mac app's own window"),
            (window("Qt6QWindowIcon"),                                    Some(Shape::Framed), "a toolkit's dialog without an owner"),
            (TopWindow { owned: true, ..window("Qt6QWindowIcon") },       Some(Shape::Framed), "one that belongs to a window it leaves enabled"),
            (main.clone(),                                                None,                "a program's main window"),
            (TopWindow { owned: true, ..main.clone() },                   None,                "a second window of the program's, with all its boxes"),
            (TopWindow { title: String::new(), ..main.clone() },          None,                "an untitled main window"),
            (splash.clone(),                                              None,                "a splash screen"),
            (TopWindow { owned: true, modal: true, ..splash },            None,                "a popup of a disabled window, without a title bar"),
            (TopWindow { caption: false, owned: true, modal: true, ..window("tooltips_class32") }, None, "a tooltip"),
            (TopWindow { owned: true, modal: true, ..window("tooltips_class32") }, None,       "a tooltip, whatever its frame"),
            (window("#32768"),                                            None,                "a menu"),
            (TopWindow { sizes: true, ..window("ConsoleWindowClass") },   None,                "a console"),
            (window("PseudoConsoleWindow"),                               None,                "a hidden console's window"),
            (window("IME"),                                               None,                "an input method's window"),
            (TopWindow { tool: true, ..window("MyAppPalette") },          None,                "a tool palette"),
            (TopWindow { shown: false, ..window("#32770") },              None,                "a dialog box that is hidden or minimized"),
            (TopWindow { shown: false, owned: true, modal: true, ..main }, None,               "a hidden window"),
        ];
        for (window, expected, why) in table {
            assert_eq!(shape(window), *expected, "{why}: {window:?}");
        }
    }

    /// Which window is the program itself.
    #[test]
    fn a_programs_own_window_is_its_first_and_belongs_to_no_other() {
        #[rustfmt::skip]
        let table: &[(TopWindow, bool, bool, &str)] = &[
            (window("#32770"),                                   true,  true,  "a program whose main window is a dialog box"),
            (window("MyFixedWindow"),                            true,  true,  "a small fixed window that is the whole program"),
            (window("#32770"),                                   false, false, "a message box with no owner, beside the main window"),
            (TopWindow { owned: true, ..window("#32770") },      true,  false, "a dialog of a window that isn't shown: still a dialog"),
            (TopWindow { owned: true, modal: true, ..window("#32770") }, false, false, "a message box over the main window"),
            (window("MsiDialogCloseClass"),                      true,  false, "an installer's first page: the installer is its pages"),
        ];
        for (window, first, expected, why) in table {
            assert_eq!(is_main(window, *first), *expected, "{why}");
        }
    }

    /// The decision table: `(shape, main, stood ms, idle ms, contents, what)`.
    #[test]
    fn a_window_waits_for_a_person_only_on_these_facts() {
        let said = |text: &str, buttons: &[&str]| Contents {
            text: text.into(),
            buttons: buttons.iter().map(|name| button(name, false)).collect(),
            ..Contents::default()
        };
        let asks = Contents { plain: true, ..said("Save changes?", &["Yes", "No"]) };
        let silent = Contents { plain: true, ..said("", &["OK"]) };
        let working = Contents { busy: true, ..said("Copying files…", &["Cancel"]) };
        let notice = said("Please wait…", &[]);
        let app = said("Items: 3", &["Add", "Remove"]);
        let licence = Contents { licence: true, ..said("All rights reserved.", &["I Agree", "Cancel"]) };
        let unanswered = Contents { plain: true, unanswered: true, ..said("Disk full.", &["OK"]) };
        use Shape::{Dialog, Framed};
        use Verdict::{Asks, No, Read};
        #[rustfmt::skip]
        let table: &[(Shape, bool, u64, Option<u64>, Option<&Contents>, Verdict, &str)] = &[
            // A dialog box, or a modal window.
            (Dialog, false, 0,      Some(0),      None,              No,   "just up: it may be gone again at once"),
            (Dialog, false, 900,    Some(900),    None,              No,   "not yet a second"),
            (Dialog, false, 1_000,  Some(1_000),  None,              Read, "it has stood for a second: worth reading"),
            (Dialog, false, 1_000,  Some(0),      None,              Read, "the rest of the program is busy: a dialog is read all the same"),
            (Dialog, false, 1_000,  None,         None,              Read, "it prints without pause, so its work isn't measured: the same"),
            (Dialog, false, 1_000,  Some(1_000),  Some(&asks),       Asks, "text and buttons"),
            (Dialog, false, 1_000,  Some(0),      Some(&asks),       Asks, "a message box over a program that keeps rendering"),
            (Dialog, false, 1_000,  None,         Some(&asks),       Asks, "a message box over a program that keeps printing"),
            (Dialog, false, 1_000,  Some(1_000),  Some(&silent),     Asks, "a button and no text is still a button to press"),
            (Dialog, false, 1_000,  Some(1_000),  Some(&app),        Asks, "a dialog of the program's own, over its main window"),
            (Dialog, false, 1_000,  Some(1_000),  Some(&unanswered), Asks, "a dialog of a program that hangs: what Windows knows of it is enough"),
            (Dialog, false, 60_000, Some(60_000), Some(&working),    No,   "a progress bar: working, however long (a stall, if it hangs)"),
            (Dialog, false, 60_000, Some(60_000), Some(&notice),     No,   "nothing to press: it asks nothing"),
            (Dialog, false, 900,    Some(900),    Some(&asks),       No,   "read too early is still too early"),
            // The program's own main window, when that is a dialog box.
            (Dialog, true,  1_000,  Some(1_000),  None,              Read, "what it holds says whether it is a message box"),
            (Dialog, true,  60_000, Some(60_000), Some(&app),        No,   "a program that is a dialog box, showing itself"),
            (Dialog, true,  1_000,  Some(1_000),  Some(&asks),       Asks, "a program that is nothing but its message box"),
            (Dialog, true,  1_000,  Some(1_000),  Some(&licence),    Asks, "an installer's first page, with its licence"),
            (Dialog, true,  60_000, Some(60_000), Some(&working),    No,   "an installer at work"),
            // A window only framed like a dialog.
            (Framed, false, 1_000,  Some(1_000),  None,              Read, "stood for a second, and the program does nothing"),
            (Framed, false, 60_000, Some(900),    None,              No,   "the program worked a moment ago: its window is its own business"),
            (Framed, false, 60_000, Some(0),      None,              No,   "a small window of a program at work"),
            (Framed, false, 60_000, None,         None,              No,   "work can't be measured: the frame alone is not enough"),
            (Framed, false, 900,    Some(60_000), None,              No,   "idle, but the window just came up"),
            (Framed, false, 1_000,  Some(1_000),  Some(&app),        Asks, "a toolkit's dialog beside the main window"),
            (Framed, false, 1_000,  Some(1_000),  Some(&notice),     No,   "a small window without a button: an about box, a status window"),
            (Framed, false, 1_000,  Some(1_000),  Some(&working),    No,   "a progress window"),
            (Framed, false, 1_000,  Some(0),      Some(&asks),       No,   "the program went back to work while it was read"),
            (Framed, true,  60_000, Some(60_000), None,              No,   "a small fixed window that is the whole program: never read"),
            (Framed, true,  60_000, Some(60_000), Some(&asks),       No,   "and never a dialog, whatever it holds"),
        ];
        for &(shape, main, stood, idle, contents, expected, why) in table {
            let facts = Facts { shape, main, stood: Duration::from_millis(stood), idle: idle.map(Duration::from_millis), contents };
            assert_eq!(decide(&facts, &LIMITS), expected, "{why}");
        }
    }

    /// A desktop of a test's own: the windows it lists, what each says,
    /// and how often it was asked.
    #[derive(Default)]
    struct Fake {
        windows: RefCell<Vec<TopWindow>>,
        contents: RefCell<HashMap<isize, Contents>>,
        reads: Cell<usize>,
        pictures: Cell<usize>,
        deadline: Cell<Option<Instant>>,
        /// What a window shows at the next read, and this read's after
        /// it: a window that is read one way, then the other.
        swap: RefCell<Option<Contents>>,
    }

    impl Fake {
        fn show(&self, window: TopWindow, contents: Contents) {
            self.contents.borrow_mut().insert(window.id, contents);
            self.windows.borrow_mut().retain(|other| other.id != window.id);
            self.windows.borrow_mut().push(window);
        }

        fn close(&self, id: isize) {
            self.windows.borrow_mut().retain(|window| window.id != id);
        }
    }

    impl Desk for Fake {
        fn windows(&self, _: &[u32]) -> Vec<TopWindow> {
            self.windows.borrow().clone()
        }

        fn read(&self, id: isize, until: Instant) -> Option<Contents> {
            self.reads.set(self.reads.get() + 1);
            self.deadline.set(Some(until));
            let found = self.contents.borrow().get(&id).cloned();
            if let Some(other) = self.swap.borrow_mut().as_mut()
                && let Some(contents) = self.contents.borrow_mut().get_mut(&id)
            {
                std::mem::swap(contents, other);
            }
            found
        }

        fn picture(&self, _: isize) -> Option<Picture> {
            self.pictures.set(self.pictures.get() + 1);
            None
        }

        fn open(&self, id: isize) -> bool {
            self.windows.borrow().iter().any(|window| window.id == id && window.shown)
        }

        fn outranks(&self, _: u32) -> bool {
            false
        }
    }

    /// One program's waits on a fake desktop, at times counted from a
    /// start.
    struct Looks {
        desk: Fake,
        memory: Mutex<Memory>,
        start: Instant,
    }

    impl Looks {
        fn new() -> Self {
            Self { desk: Fake::default(), memory: Mutex::default(), start: Instant::now() }
        }

        /// A look by `desktop` at `ms`, the program idle all along.
        fn at(&self, desktop: &mut Desktop, ms: u64) -> Option<WaitReason> {
            let now = self.start + Duration::from_millis(ms);
            desktop.look_at(&self.desk, &self.memory, now, &[1], Some(Duration::from_millis(ms)), &LIMITS, None)
        }

        fn held(&self, reason: &WaitReason) -> bool {
            held(&self.memory, reason, |id| self.desk.open(id))
        }
    }

    fn message_box(id: isize, text: &str, buttons: &[&str]) -> (TopWindow, Contents) {
        let contents = Contents {
            text: text.into(),
            buttons: buttons.iter().map(|name| button(name, false)).collect(),
            plain: true,
            ..Contents::default()
        };
        (TopWindow { id, title: "Setup".into(), ..window("#32770") }, contents)
    }

    fn text_of(reason: &Option<WaitReason>) -> Option<&str> {
        match reason {
            Some(WaitReason::Dialog { text, .. }) => Some(text),
            _ => None,
        }
    }

    /// A dialog is read once it has stood, is news until the agent is
    /// told, then read less and less often, and forgotten when it closes.
    #[test]
    fn a_dialog_is_news_until_it_is_said_and_again_when_it_says_something_else() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        let (dialog, contents) = message_box(7, "Page 1", &["Next", "Cancel"]);
        looks.desk.show(dialog.clone(), contents.clone());
        assert_eq!(looks.at(&mut desktop, 0), None);
        assert_eq!(looks.at(&mut desktop, 750), None);
        assert_eq!(looks.desk.reads.get(), 0, "not read before it has stood for a second");
        let found = looks.at(&mut desktop, 1_000);
        assert_eq!(text_of(&found), Some("Page 1"));
        assert_eq!((looks.desk.reads.get(), looks.desk.pictures.get()), (1, 1));
        assert_eq!(looks.desk.deadline.get(), Some(looks.start + Duration::from_millis(1_000) + READ), "a read has its deadline");
        // Nobody was told (the wait dropped it): it is still news.
        assert!(!looks.held(found.as_ref().unwrap()));
        let found = looks.at(&mut desktop, 1_250);
        assert_eq!(text_of(&found), Some("Page 1"));
        let reason = found.unwrap();
        remember(&looks.memory, &reason);
        assert!(looks.held(&reason));

        // Told: not news, and read again after 2 s, then every 4 s.
        let reads = looks.desk.reads.get();
        for ms in [1_500, 2_000, 3_000] {
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        assert_eq!(looks.desk.reads.get(), reads + 1, "read once in those: after the second it stands before the first read");
        for ms in (3_250..=20_000).step_by(250) {
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        let later = looks.desk.reads.get() - reads;
        assert!((4..=6).contains(&later), "a told dialog is read every four seconds at most: {later} reads in 18 s");
        // The next wait has its own eye, and the same memory.
        let mut next = Desktop::default();
        for ms in [20_000, 21_000, 23_000] {
            assert_eq!(looks.at(&mut next, ms), None, "{ms}");
        }

        // The page turns in the same window: news once it still says so
        // at the next read, and what was said is no longer held.
        looks.desk.show(dialog.clone(), Contents { text: "Page 2".into(), ..contents.clone() });
        let turned = (23_250..=30_000).step_by(250).find_map(|ms| looks.at(&mut next, ms));
        assert_eq!(text_of(&turned), Some("Page 2"));
        remember(&looks.memory, turned.as_ref().unwrap());
        assert!(!looks.held(&reason) && looks.held(turned.as_ref().unwrap()));

        // The page turns to one that asks nothing (the install runs):
        // what was said goes, and nothing is news.
        looks.desk.show(dialog.clone(), Contents { busy: true, ..contents.clone() });
        assert_eq!((30_250..=36_000).step_by(250).find_map(|ms| looks.at(&mut next, ms)), None);
        assert!(!looks.held(turned.as_ref().unwrap()));

        // Hidden, it is forgotten; shown again with the same handle and
        // the first page's words, it is news again.
        looks.desk.close(7);
        assert_eq!(looks.at(&mut next, 36_250), None);
        looks.desk.show(dialog, contents);
        let again = (36_500..=39_000).step_by(250).find_map(|ms| looks.at(&mut next, ms));
        assert_eq!(text_of(&again), Some("Page 1"));
    }

    /// A window that asks nothing is read less and less often; one that
    /// is only framed like a dialog not at all while the program works.
    #[test]
    fn a_window_that_asks_nothing_is_read_less_and_less_often() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        looks.desk.show(TopWindow { id: 1, sizes: true, ..window("MyMain") }, Contents::default());
        looks.at(&mut desktop, 0);
        let (progress, contents) = message_box(2, "Copying…", &["Cancel"]);
        looks.desk.show(progress, Contents { busy: true, ..contents });
        for ms in (250..=120_000).step_by(250) {
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        // After 1, 2, 4, 8 and 16 s, then every 30 s.
        assert_eq!(looks.desk.reads.get(), 7, "seven reads in two minutes");
        looks.desk.close(2);

        let framed = TopWindow { id: 3, ..window("Qt6QWindowIcon") };
        looks.desk.show(framed, Contents { text: "About".into(), buttons: vec![button("OK", false)], ..Contents::default() });
        let reads = looks.desk.reads.get();
        let busy = |desktop: &mut Desktop, ms| {
            desktop.look_at(&looks.desk, &looks.memory, looks.start + Duration::from_millis(ms), &[1], Some(Duration::ZERO), &LIMITS, None)
        };
        for ms in (120_250..=125_000).step_by(250) {
            assert_eq!(busy(&mut desktop, ms), None);
        }
        assert_eq!(looks.desk.reads.get(), reads, "a framed window of a program at work is not read");
        assert!(looks.at(&mut desktop, 125_250).is_some(), "once the program is idle, it is, and it asks");
    }

    /// The program's own main window stays its main window, for this wait
    /// and the next: a dialog box with the program's own buttons isn't
    /// reported, the message box it puts up is.
    #[test]
    fn the_programs_own_window_is_remembered_as_such() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        let app = TopWindow { id: 1, title: "Items".into(), ..window("#32770") };
        let own = Contents { text: "Items: 0".into(), buttons: vec![button("Add", true), button("Remove", false)], ..Contents::default() };
        looks.desk.show(app.clone(), own.clone());
        for ms in (0..=5_000).step_by(250) {
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        // A message box with no owner, beside it.
        let (alert, contents) = message_box(2, "Disk full.", &["OK"]);
        looks.desk.show(alert, contents);
        let found = (5_250..=7_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms));
        assert_eq!(text_of(&found), Some("Disk full."));
        remember(&looks.memory, found.as_ref().unwrap());
        // The next wait finds both up at its first look.
        let mut next = Desktop::default();
        for ms in (7_250..=12_000).step_by(250) {
            assert_eq!(looks.at(&mut next, ms), None, "{ms}");
        }
        // A program that is nothing but its message box: reported.
        let alone = Looks::new();
        let (alert, contents) = message_box(5, "Could not start.", &["OK"]);
        alone.desk.show(alert, contents);
        let found = (0..=2_000).step_by(250).find_map(|ms| alone.at(&mut Desktop::default(), ms));
        assert_eq!(found, None, "a fresh eye each time never sees it stand");
        let mut eye = Desktop::default();
        assert_eq!(text_of(&(0..=2_000).step_by(250).find_map(|ms| alone.at(&mut eye, ms))), Some("Could not start."));
        // A small fixed window that is the whole program: never read.
        let fixed = Looks::new();
        let mut eye = Desktop::default();
        fixed.desk.show(TopWindow { id: 9, ..window("MyFixedWindow") }, own);
        for ms in (0..=10_000).step_by(250) {
            assert_eq!(fixed.at(&mut eye, ms), None);
        }
        assert_eq!(fixed.desk.reads.get(), 0);
    }

    /// A window that doesn't answer: reported with what was read of it,
    /// and not asked for a picture.
    #[test]
    fn a_window_that_does_not_answer_is_reported_without_a_picture() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        let (alert, contents) = message_box(4, "Disk full.", &["OK"]);
        looks.desk.show(alert, Contents { unanswered: true, ..contents });
        let found = (0..=2_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms));
        assert!(matches!(found, Some(WaitReason::Dialog { hung: true, picture: None, .. })), "{found:?}");
        assert_eq!(looks.desk.pictures.get(), 0);
        // A read ends with the wait, when that is sooner than its own limit.
        let soon = looks.start + Duration::from_millis(2_100);
        let mut eye = Desktop::default();
        for ms in [0, 2_000] {
            eye.look_at(&looks.desk, &looks.memory, looks.start + Duration::from_millis(ms), &[1], None, &LIMITS, Some(soon));
        }
        assert_eq!(looks.desk.deadline.get(), Some(soon));
    }

    /// A dialog whose text keeps changing (a countdown, a live value) is
    /// not news at every read: a window the agent was told of is news
    /// again when its buttons change, or when what it says changed and
    /// then held still for a read; and [`TOLD`] times at most.
    #[test]
    fn a_dialog_whose_text_keeps_changing_does_not_end_every_wait() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        let (dialog, contents) = message_box(7, "Retrying in 120 s…", &["Retry now", "Cancel"]);
        looks.desk.show(dialog.clone(), contents.clone());
        let found = (0..=2_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms));
        remember(&looks.memory, found.as_ref().unwrap());
        // Its label changes every second, for two minutes: never news.
        for ms in (2_250..=120_000).step_by(250) {
            looks.desk.show(dialog.clone(), Contents { text: format!("Retrying in {} s…", 120 - ms / 1_000), ..contents.clone() });
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        assert!(!looks.held(found.as_ref().unwrap()), "it no longer says what it said");
        // Its buttons change: news at the next read.
        let cancel = Contents { buttons: vec![button("Cancel", false)], ..contents.clone() };
        looks.desk.show(dialog.clone(), Contents { text: "Retrying…".into(), ..cancel.clone() });
        let changed = (120_250..=125_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms));
        assert_eq!(text_of(&changed), Some("Retrying…"));
        remember(&looks.memory, changed.as_ref().unwrap());
        // What it says changes once and stays: news once it held for a read.
        looks.desk.show(dialog.clone(), Contents { text: "Could not connect.".into(), ..cancel.clone() });
        let still = (125_250..=134_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms));
        assert_eq!(text_of(&still), Some("Could not connect."));
        remember(&looks.memory, still.as_ref().unwrap());
        assert!(looks.held(still.as_ref().unwrap()));
        // A text that changes every ten seconds holds for a read each
        // time: reported until the window was told of [`TOLD`] times.
        let mut told = 3;
        for ms in (134_250..=434_000).step_by(250) {
            looks.desk.show(dialog.clone(), Contents { text: format!("Attempt {} failed.", ms / 10_000), ..cancel.clone() });
            if let Some(reason) = looks.at(&mut desktop, ms) {
                remember(&looks.memory, &reason);
                told += 1;
            }
        }
        assert_eq!(told, TOLD, "one window is reported {TOLD} times at most");
    }

    /// A window that answers one read and not the next isn't news each
    /// time: what a read without its answers gives (no text box's text,
    /// no default button) is never compared with what one with them said.
    #[test]
    fn a_window_that_answers_only_now_and_then_is_not_news_each_time() {
        let looks = Looks::new();
        let mut desktop = Desktop::default();
        let (dialog, contents) = message_box(4, "Licence:\nAll rights reserved.", &["I Agree", "Cancel"]);
        looks.desk.show(dialog, contents.clone());
        let found = (0..=2_000).step_by(250).find_map(|ms| looks.at(&mut desktop, ms)).unwrap();
        remember(&looks.memory, &found);
        // From now on each read finds it the other way: busy, then not.
        *looks.desk.swap.borrow_mut() = Some(Contents { text: "Licence:".into(), unanswered: true, ..contents });
        let reads = looks.desk.reads.get();
        for ms in (2_250..=120_000).step_by(250) {
            assert_eq!(looks.at(&mut desktop, ms), None, "{ms}");
        }
        assert!(looks.desk.reads.get() - reads > 20, "read all along");
        assert!(looks.held(&found), "it still shows what it said");
    }

    /// A program once seen idle that then works for minutes, printing
    /// nothing: its window only framed like a dialog is its own business,
    /// though the looks at a quiet program stopped long ago (a silence
    /// reported or let pass) and last saw it idle. Its work is measured
    /// at every listing of its windows.
    #[test]
    fn a_program_at_work_is_not_idle_because_the_looks_at_it_stopped() {
        let looks = Looks::new();
        let mut lookout = Lookout::new(LIMITS);
        // What the last look at the quiet program saw: idle since the start.
        lookout.idle_since = Some(looks.start);
        let census = |cpu: u64| Census { pids: vec![1], cpu: Duration::from_millis(cpu), started: Some(1), stopped: false };
        let at = |lookout: &mut Lookout, ms: u64, cpu: u64, quiet: u64| {
            let now = looks.start + Duration::from_millis(ms);
            lookout.dialog_at(&looks.desk, &looks.memory, census(cpu), Duration::from_millis(quiet), now, None)
        };
        looks.desk.show(TopWindow { id: 1, sizes: true, ..window("MyMain") }, Contents::default());
        assert_eq!(at(&mut lookout, 0, 0, 60_000), None);
        let framed = TopWindow { id: 3, ..window("Qt6QWindowIcon") };
        looks.desk.show(framed, Contents { text: "Rendering…".into(), buttons: vec![button("Hide", false)], ..Contents::default() });
        // Half a core busy for a minute, printing nothing.
        for ms in (250..=60_000).step_by(250) {
            assert_eq!(at(&mut lookout, ms, ms / 2, 60_000 + ms), None, "{ms}");
        }
        // Idle, but printing.
        for ms in (60_250..=70_000).step_by(250) {
            assert_eq!(at(&mut lookout, ms, 30_000, 0), None, "{ms}");
        }
        assert_eq!(looks.desk.reads.get(), 0, "a framed window of a program at work is not read");
        // Idle and silent: read a second later, and it asks.
        let found = (70_250..=72_000).step_by(250).find_map(|ms| at(&mut lookout, ms, 30_000, ms - 70_000));
        assert_eq!(text_of(&found), Some("Rendering…"));
    }

    /// Where a dialog gets the program stopped (nobody can take it over),
    /// it has to stand for [`STOP_AFTER`] over a program that does no
    /// work all the while; one over a program at work never counts.
    #[test]
    fn a_dialog_that_stops_the_program_has_stood_ten_seconds_over_an_idle_one() {
        let looks = Looks::new();
        let mut desktop = Desktop::sure();
        let (alert, contents) = message_box(4, "Disk full.", &["OK"]);
        looks.desk.show(alert, contents);
        let at = |desktop: &mut Desktop, ms: u64, idle: u64| {
            let now = looks.start + Duration::from_millis(ms);
            desktop.look_at(&looks.desk, &looks.memory, now, &[1], Some(Duration::from_millis(idle)), &LIMITS, None)
        };
        for ms in (0..=30_000).step_by(250) {
            assert_eq!(at(&mut desktop, ms, 0), None, "the program works: {ms}");
        }
        for ms in (30_250..40_000).step_by(250) {
            assert_eq!(at(&mut desktop, ms, ms - 30_000), None, "idle for less than ten seconds: {ms}");
        }
        assert_eq!(looks.desk.reads.get(), 0);
        assert_eq!(text_of(&at(&mut desktop, 40_000, 10_000)), Some("Disk full."));
    }

    #[test]
    fn a_dialog_says_what_it_shows_and_how_to_go_on() {
        let dialog = |guarded, hung| WaitReason::Dialog {
            window: 1312646,
            title: "Renderer error".into(),
            text: "Could not load shader 'water.frag'.\nThe renderer cannot start.".into(),
            buttons: vec![button("Retry", false), button("Cancel", true)],
            picture: None,
            guarded,
            hung,
        };
        let shown = dialog(false, false);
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

        // The buttons are named by what the dialog says; none is chosen:
        // the default of "Delete everything?" is whatever Enter does.
        let next = shown.next(Reach::Service("game"));
        let press = "To get past it, get the button that fits pressed (with the `computer` tool, if you have it: {\"op\": \"click\", \
                     \"window\": 1312646, \"element\": \"<the button's name>\"}; without it, `ask` the user to press it) or `stop` \
                     `game`; then fix what it reports and run it again.";
        assert!(
            next.starts_with("It says why the program stopped: read it. To get past it, get the button") && next.contains(press),
            "{next}"
        );
        assert!(!next.contains("Cancel") && !next.contains("Retry"), "{next}");
        assert!(next.contains("If only the user can decide, `ask` them, quoting the dialog."), "{next}");
        assert!(next.ends_with("`wait` again: a dialog is reported once."), "{next}");
        let kept = shown.next(Reach::Kept("game"));
        assert!(
            kept.starts_with(
                "It says why the program stopped: read it. It keeps running as service `game`. To get past it, get the button"
            ),
            "{kept}"
        );
        assert!(kept.contains("or `service stop` it;") && kept.ends_with("`service wait` again: a dialog is reported once."), "{kept}");
        let stopped = shown.next(Reach::Stopped);
        assert!(stopped.contains("The command was stopped, and the dialog went with it.") && !stopped.contains("\"op\""), "{stopped}");

        // A dialog of a program that runs as administrator: read, and out of reach.
        let guarded = dialog(true, false);
        assert!(guarded.says("It").ends_with(
            "Its buttons: Retry, Cancel (the default).\nIts program runs as administrator, which dove does not: Windows lets dove \
             read this dialog, but not take its picture or press its buttons."
        ));
        let next = guarded.next(Reach::Service("game"));
        assert!(
            next.contains("To get past it, `stop` `game` (nothing here can press its buttons), or `ask` the user to answer the dialog;"),
            "{next}"
        );
        assert!(!next.contains("`computer`"), "{next}");

        // One whose program doesn't answer.
        let hung = dialog(false, true);
        assert!(hung.says("It").ends_with(
            "Its buttons: Retry, Cancel (the default).\nThe window did not answer when asked (its program is busy or hung): this is \
             what could be read without it, and no picture of it could be taken."
        ));
        let next = hung.next(Reach::Service("game"));
        assert!(next.contains("To get past it, `stop` `game` (a window that doesn't answer can't be pressed); then fix"), "{next}");
        assert!(!next.contains("`computer`"), "{next}");

        // Nothing read of it, nothing titled: still a window and its buttons.
        let bare = WaitReason::Dialog {
            window: 7,
            title: String::new(),
            text: String::new(),
            buttons: vec![button("OK", false)],
            picture: None,
            guarded: false,
            hung: false,
        };
        assert!(bare.says("It").contains("Window 7, titled \"\", says:\n  (no text could be read from it)\nIts buttons: OK."));
        assert_eq!(bare.card_line(200).as_deref(), Some("Dialog: [OK]"));
        // What isn't a dialog holds until the program prints, and shows nothing.
        let stalled = WaitReason::Stalled { quiet: Duration::ZERO, reading: false };
        assert!(stalled.holds() && stalled.card_line(200).is_none());
    }
}
