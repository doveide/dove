//! The tools' waits on real windows (Windows): this test binary, run again
//! as [`child`], is a desktop program that shows a main window, a dialog
//! box, or both. Every window is placed far off-screen and never takes the
//! focus, so listing, reading and printing them is all anyone sees of them.

use std::{
    io::Write,
    time::{Duration, Instant},
};

use dove_agent_model::{ServiceCard, ServiceState, ToolCard};
use dove_llm::Content;
use serde_json::json;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DLGTEMPLATE, DefWindowProcW, DialogBoxIndirectParamW, DispatchMessageW, EndDialog, GetMessageW, KillTimer,
            MSG, PostQuitMessage, RegisterClassW, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetTimer, SetWindowPos, TranslateMessage,
            WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_INITDIALOG, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_CHILD,
            WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    },
    core::w,
};

use super::testing::{FAST, FAST_PROMPTS};
use crate::tools::{
    ToolOutput,
    bash::{BashTool, SessionBash, ShellKind, shell},
    computer::ComputerTool,
    service::{ServiceTool, Services},
    testing::Harness,
};

/// Where the child's windows go: far off every screen.
const OFF_SCREEN: i32 = -30_000;
const TITLE: &str = "dove test: scene.dat";
/// The dialog's two buttons, by the id it ends with.
const RETRY: u16 = 4;
const CANCEL: u16 = 2;

/// A desktop program: this test binary run again as [`child`], as `kind`:
/// - `dialog`: prints `starting` and shows a dialog box, as a program
///   does that calls `MessageBox` on start;
/// - `window`: prints `starting` and shows its main window, for good;
/// - `window-dialog`: its main window, and two seconds later (or after
///   `DOVE_DESKTOP_DELAY` milliseconds) a dialog box that belongs to it and
///   keeps it disabled.
///
/// The dialog is titled [`TITLE`], says `Could not load scene.dat.` and
/// `Try again?`, and has the buttons Retry (the default) and Cancel; the
/// program prints `pressed: <button>` and exits with 0 when one is
/// pressed. Returns the harness whose commands run it, and its bash
/// command line.
fn shows(kind: &str) -> (Harness, String) {
    let mut harness = Harness::new();
    harness.env.push(("DOVE_DESKTOP_CHILD".to_owned(), kind.to_owned()));
    let exe = std::env::current_exe().unwrap().display().to_string().replace('\\', "/");
    (harness, format!("'{exe}' tools::waiting::desktop_tests::child --exact --nocapture"))
}

fn say(text: &str) {
    let mut out = std::io::stdout();
    out.write_all(text.as_bytes()).unwrap();
    out.flush().unwrap();
}

/// A dialog template in memory: a caption, a text and the two buttons.
fn template() -> Vec<u32> {
    fn long(words: &mut Vec<u16>, value: u32) {
        words.extend([value as u16, (value >> 16) as u16]);
    }
    fn text(words: &mut Vec<u16>, text: &str) {
        words.extend(text.encode_utf16().chain([0]));
    }
    /// One control: `class` is the atom of a system class (`0x80` button,
    /// `0x82` static).
    fn item(words: &mut Vec<u16>, style: u32, at: [u16; 4], id: u16, class: u16, label: &str) {
        if words.len() % 2 == 1 {
            words.push(0);
        }
        long(words, style | WS_CHILD.0 | WS_VISIBLE.0);
        long(words, 0);
        words.extend(at);
        words.extend([id, 0xFFFF, class]);
        text(words, label);
        words.push(0);
    }
    const DS_MODALFRAME: u32 = 0x80;
    const BS_DEFPUSHBUTTON: u32 = 0x1;
    let mut words = Vec::new();
    long(&mut words, WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | DS_MODALFRAME);
    long(&mut words, WS_EX_NOACTIVATE.0);
    // Three controls; the dialog's place and size, in dialog units.
    words.extend([3, 0, 0, 220, 70]);
    // No menu, the dialog class.
    words.extend([0, 0]);
    text(&mut words, TITLE);
    item(&mut words, 0, [10, 10, 200, 24], 0xFFFF, 0x82, "Could not load scene.dat.\r\nTry again?");
    item(&mut words, WS_TABSTOP.0 | BS_DEFPUSHBUTTON, [100, 46, 50, 14], RETRY, 0x80, "&Retry");
    item(&mut words, WS_TABSTOP.0, [160, 46, 50, 14], CANCEL, 0x80, "Cancel");
    // The template is read as 32-bit words.
    words.chunks(2).map(|pair| u32::from(pair[0]) | u32::from(pair.get(1).copied().unwrap_or(0)) << 16).collect()
}

unsafe extern "system" fn dialog_proc(h: HWND, message: u32, wparam: WPARAM, _: LPARAM) -> isize {
    unsafe {
        match message {
            WM_INITDIALOG => {
                let _ = SetWindowPos(h, None, OFF_SCREEN, OFF_SCREEN, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                1
            }
            WM_COMMAND => {
                let _ = EndDialog(h, (wparam.0 & 0xFFFF) as isize);
                1
            }
            WM_CLOSE => {
                let _ = EndDialog(h, CANCEL as isize);
                1
            }
            _ => 0,
        }
    }
}

/// Shows the dialog box (over `owner`, when given) until a button ends it,
/// then says which and exits.
fn ask(owner: Option<HWND>) -> ! {
    let template = template();
    let pressed = unsafe { DialogBoxIndirectParamW(None, template.as_ptr().cast::<DLGTEMPLATE>(), owner, Some(dialog_proc), LPARAM(0)) };
    say(&format!("pressed: {}\n", if pressed == RETRY as isize { "Retry" } else { "Cancel" }));
    std::process::exit(0);
}

unsafe extern "system" fn window_proc(h: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_TIMER => {
                let _ = KillTimer(Some(h), wparam.0);
                ask(Some(h));
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, message, wparam, lparam),
        }
    }
}

/// Shows a main window off-screen and runs its messages; with
/// `then_asks`, the dialog box comes up over it two seconds later (or
/// after `DOVE_DESKTOP_DELAY` milliseconds).
fn main_window(then_asks: bool) -> ! {
    unsafe {
        let class = w!("DoveDesktopTestWindow");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), lpszClassName: class, ..Default::default() });
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class,
            w!("dove test: main window"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            OFF_SCREEN,
            OFF_SCREEN,
            640,
            400,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        if then_asks {
            let delay = std::env::var("DOVE_DESKTOP_DELAY").ok().and_then(|delay| delay.parse().ok()).unwrap_or(2000);
            SetTimer(Some(window), 1, delay, None);
        }
        let mut message = MSG::default();
        while GetMessageW(&raw mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
    std::process::exit(0);
}

#[test]
fn child() {
    let Some(kind) = std::env::var_os("DOVE_DESKTOP_CHILD") else { return };
    say("starting\n");
    match kind.to_str() {
        Some("dialog") => ask(None),
        Some("window") => main_window(false),
        Some("window-dialog") => main_window(true),
        other => panic!("no such child: {other:?}"),
    }
}

fn bash() -> bool {
    shell().kind == ShellKind::Bash
}

fn card_of(output: &ToolOutput) -> &ServiceCard {
    match &output.details.card {
        Some(ToolCard::Service(card)) => card,
        other => panic!("no service card: {other:?}"),
    }
}

/// The window id a result names.
fn window_of(text: &str) -> i64 {
    let rest = text.split("Window ").nth(1).unwrap_or_else(|| panic!("no window named: {text}"));
    rest.split(',').next().unwrap().parse().unwrap_or_else(|_| panic!("no window id: {text}"))
}

/// The dialog as every result says it, and how the picture of it comes
/// with the result: an image for the model, shown in the chat.
fn assert_dialog(h: &Harness, output: &ToolOutput, subject: &str) -> i64 {
    let text = h.text(output);
    let window = window_of(&text);
    let said = format!(
        "{subject} is showing a dialog and waits for someone to answer it. Window {window}, titled \"{TITLE}\", says:\n  Could \
         not load scene.dat.\n  Try again?\nIts buttons: Retry (the default), Cancel.\n"
    );
    assert!(text.contains(&said), "{text}");
    let images = output.content.iter().filter(|content| matches!(content, Content::Image { .. })).count();
    assert_eq!((images, output.details.images.len()), (1, 1), "the dialog's picture: {text}");
    let shown = &output.details.images[0];
    assert!(shown.width > 100 && shown.height > 50, "{shown:?}");
    assert_eq!(shown.caption.as_deref(), Some(&*format!("The dialog “{TITLE}”")));
    assert!(shown.path.is_file(), "{shown:?}");
    window
}

/// Done-when 1 of #113: a desktop program that puts up a dialog on start.
/// `start` ends on it instead of sitting out its readiness check, with
/// the dialog's title, text, buttons and picture; it is said once; and
/// its button, pressed through the `computer` tool, lets the program
/// finish.
#[test]
fn start_ends_on_a_dialog_and_pressing_its_button_lets_the_service_finish() {
    if !bash() {
        return;
    }
    let (h, shows) = shows("dialog");
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let began = Instant::now();
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 120 }));
    let text = h.text(&started);
    assert!(began.elapsed() < Duration::from_secs(60), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert!(started.is_error, "{text}");
    assert!(text.starts_with("Started `app` (pid ") && text.contains("), but it is not ready. It is showing a dialog"), "{text}");
    let window = assert_dialog(&h, &started, "It");
    let press = format!("press one of its buttons with the `computer` tool ({{\"op\": \"click\", \"window\": {window}, \"element\": \"Retry\"}})");
    assert!(text.contains(&press) && text.contains("or `stop` `app`"), "{text}");
    let card = card_of(&started);
    assert_eq!(card.state, ServiceState::Waiting { on: "a click".into() });
    let line = format!("Dialog “{TITLE}”: Could not load scene.dat. Try again? [Retry] [Cancel]");
    assert_eq!(card.log.last(), Some(&line), "the card ends on what the dialog says");

    // Still up, and said wherever the service is looked at; a wait doesn't
    // end on it a second time, and shows no second picture.
    let listed = h.text(&h.run(&tool, json!({ "op": "list" })));
    assert!(listed.contains("app: running") && listed.contains("\nIt is showing a dialog and waits for someone to answer it."), "{listed}");
    let again = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 2 }));
    let text = h.text(&again);
    assert!(!again.is_error && text.starts_with("`app` is still running after 2s."), "{text}");
    assert!(text.contains("\nIt is showing a dialog") && again.details.images.is_empty(), "{text}");
    assert_eq!(card_of(&again).state, ServiceState::Waiting { on: "a click".into() });

    // What the result says to do: the named button, pressed through the
    // `computer` tool (by its pattern: no pointer, no focus).
    let pressed = h.run(&ComputerTool::new(), json!({ "op": "click", "window": window, "element": "Retry" }));
    assert!(!pressed.is_error && h.text(&pressed).starts_with("Invoked Button \"Retry\""), "{}", h.text(&pressed));
    let ended = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 20 }));
    let text = h.text(&ended);
    assert!(!ended.is_error && text.starts_with("`app` exited with code 0."), "{text}");
    assert!(text.contains("pressed: Retry") && !text.contains("is showing a dialog"), "{text}");
    assert_eq!(card_of(&ended).state, ServiceState::Exited { code: Some(0) });
    assert_eq!(card_of(&ended).log.last().map(String::as_str), Some("pressed: Retry"));
}

/// A program that shows its main window and sits there is doing what a
/// desktop program does: no wait ends on that window.
#[test]
fn a_program_showing_its_main_window_is_not_waiting_for_anyone() {
    if !bash() {
        return;
    }
    let (h, shows) = shows("window");
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows }));
    let text = h.text(&started);
    assert!(!started.is_error && text.contains("no readiness check"), "{text}");
    let waited = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 5 }));
    let text = h.text(&waited);
    assert!(!waited.is_error && text.starts_with("`app` is still running after 5s."), "{text}");
    assert!(!text.contains("dialog") && waited.details.images.is_empty(), "{text}");
    assert_eq!(card_of(&waited).state, ServiceState::Running);
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// A dialog that came up while nobody waited is news to the wait that
/// begins next: nobody has been told of it. Told once, it is not news to
/// the wait after. Here it belongs to the program's main window, which is
/// not reported, before the dialog or with it.
#[test]
fn a_dialog_that_came_up_between_waits_ends_the_next_one_once() {
    if !bash() {
        return;
    }
    let (h, shows) = shows("window-dialog");
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "timeout": 1 }));
    let text = h.text(&started);
    assert!(!started.is_error && text.contains("no readiness check"), "its window alone is nothing to report: {text}");
    // The dialog comes up two seconds after the window: by now, it has.
    std::thread::sleep(Duration::from_secs(4));
    let began = Instant::now();
    let waited = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:", "timeout": 120 }));
    let text = h.text(&waited);
    assert!(began.elapsed() < Duration::from_secs(60), "{:?}\n{text}", began.elapsed());
    assert!(waited.is_error, "a dialog is the wait's failure: {text}");
    assert!(text.starts_with("`app` is showing a dialog and waits for someone to answer it."), "{text}");
    assert_dialog(&h, &waited, "`app`");
    assert!(!text.contains("main window"), "only the dialog is reported: {text}");
    let again = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 2 }));
    let text = h.text(&again);
    assert!(!again.is_error && text.starts_with("`app` is still running after 2s.") && again.details.images.is_empty(), "{text}");
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// A desktop program sitting idle with its window up is, to the command
/// line's eye, stalled, and reported so once. That must not close the
/// eye on its windows: the dialog it puts up later ends the next wait.
#[test]
fn a_dialog_ends_the_wait_on_a_program_already_reported_stalled() {
    if !bash() {
        return;
    }
    let (mut h, shows) = shows("window-dialog");
    // Long after the stall threshold, however slow the machine.
    h.env.push(("DOVE_DESKTOP_DELAY".to_owned(), "10000".to_owned()));
    let tool = ServiceTool::new(Services::with_limits(None, FAST));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "timeout": 1 }));
    assert!(!started.is_error, "{}", h.text(&started));
    let stalled = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:", "timeout": 120 }));
    let text = h.text(&stalled);
    assert!(!stalled.is_error && text.starts_with("`app` looks stalled: no output for "), "{text}");
    assert_eq!(card_of(&stalled).state, ServiceState::Stalled);
    let began = Instant::now();
    let waited = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:", "timeout": 120 }));
    let text = h.text(&waited);
    assert!(began.elapsed() < Duration::from_secs(60), "{:?}\n{text}", began.elapsed());
    assert!(waited.is_error && text.starts_with("`app` is showing a dialog and waits for someone to answer it."), "{text}");
    assert_dialog(&h, &waited, "`app`");
    assert_eq!(card_of(&waited).state, ServiceState::Waiting { on: "a click".into() });
    // The stall is not said again while the dialog stands, nor the dialog.
    let again = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 4 }));
    let text = h.text(&again);
    assert!(!again.is_error && text.starts_with("`app` is still running after 4s."), "{text}");
    assert!(text.contains("\nIt is showing a dialog") && !text.contains("stalled"), "{text}");
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// The same program run by `bash` in a session: the call ends on the
/// dialog, with its picture, and the command runs on as a service whose
/// dialog can still be answered, and is not reported a second time.
#[test]
fn a_command_that_shows_a_dialog_ends_the_call_and_runs_on_as_a_service() {
    if !bash() {
        return;
    }
    let (h, shows) = shows("dialog");
    let services = Services::with_limits(None, FAST_PROMPTS);
    let began = Instant::now();
    let output = h.run(&SessionBash::new(services.clone()), json!({ "command": shows, "timeout": 300 }));
    let text = h.text(&output);
    assert!(began.elapsed() < Duration::from_secs(60), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert!(output.is_error, "{text}");
    let name = text.split("as service `").nth(1).and_then(|rest| rest.split('`').next()).unwrap_or_else(|| panic!("{text}")).to_owned();
    assert!(text.starts_with("[Still running after ") && text.contains(&format!(", as service `{name}`: it is showing a dialog]\n")), "{text}");
    assert!(text.contains("starting"), "what it printed so far: {text}");
    let window = assert_dialog(&h, &output, "It");
    assert!(text.contains(&format!("It keeps running as service `{name}`. To get past it, press one of its buttons")), "{text}");

    let service = ServiceTool::new(services);
    let waited = h.run(&service, json!({ "op": "wait", "name": name, "timeout": 2 }));
    let text = h.text(&waited);
    assert!(text.starts_with(&format!("`{name}` is still running after 2s.")), "said once, then waited for: {text}");
    assert!(text.contains("\nIt is showing a dialog"), "{text}");
    let pressed = h.run(&ComputerTool::new(), json!({ "op": "click", "window": window, "element": "Cancel" }));
    assert!(!pressed.is_error, "{}", h.text(&pressed));
    let ended = h.text(&h.run(&service, json!({ "op": "wait", "name": name, "timeout": 20 })));
    assert!(ended.starts_with(&format!("`{name}` exited with code 0.")) && ended.contains("pressed: Cancel"), "{ended}");
}

/// Without a session there is nowhere to keep the command, and nobody
/// could press the button once the call is over: it is stopped, and the
/// result has what its dialog said.
#[test]
fn outside_a_session_a_command_that_shows_a_dialog_is_stopped_with_what_it_said() {
    if !bash() {
        return;
    }
    let (h, shows) = shows("dialog");
    let began = Instant::now();
    let output = h.run(&BashTool, json!({ "command": shows, "timeout": 300 }));
    let text = h.text(&output);
    assert!(began.elapsed() < Duration::from_secs(60), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert!(output.is_error, "{text}");
    assert!(text.starts_with("[Stopped after ") && text.contains(": it is showing a dialog]\n"), "{text}");
    let window = assert_dialog(&h, &output, "It");
    assert!(text.contains("The command was stopped, and the dialog went with it."), "{text}");
    assert!(!crate::tools::computer::dialog::open(window as isize), "the dialog is gone with the command");
}
