//! The tools' waits on real windows (Windows): this test binary, run again
//! as [`child`], is a desktop program that shows a main window, a dialog
//! box, or both. Every window is placed far off-screen and never takes the
//! focus, so listing, reading and printing them is all anyone sees of them.

use std::{
    io::Write,
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};

use dove_agent_model::{ServiceCard, ServiceState, ToolCard};
use dove_llm::Content;
use serde_json::json;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DLGTEMPLATE, DefWindowProcW, DialogBoxIndirectParamW, DispatchMessageW, EndDialog, GetMessageW, HMENU,
            KillTimer, MSG, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetDlgItemTextW,
            SetTimer, SetWindowPos, ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_INITDIALOG, WM_TIMER, WNDCLASSW,
            WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    },
    core::{HSTRING, w},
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
/// The message box's two buttons, by the id it ends with (the ids Windows
/// gives a message box's Retry and Cancel).
const RETRY: u16 = 4;
const CANCEL: u16 = 2;
/// The id of a dialog's text.
const TEXT: u16 = 20;

/// A desktop program: this test binary run again as [`child`], as `kind`:
/// - `dialog`: prints `starting` and shows a message box, as a program
///   does that calls `MessageBox` on start;
/// - `hung`: the same, and its thread stops for good once the box is up;
/// - `slow`: the same, and its thread answers only every three seconds;
/// - `wizard`: a dialog with two pages in one window: `I Agree` on the
///   first turns it into the second, whose `Install` ends it;
/// - `closes`: the message box, which the program closes itself (as
///   Cancel) after [`delay`], as a UI test does with its own modal
///   dialog, or a message box with a timeout;
/// - `ticks`: the message box, whose text counts down every second;
/// - `window`: prints `starting` and shows its main window, for good;
/// - `window-dialog`: its main window, and two seconds later the message
///   box, which belongs to it and keeps it disabled;
/// - `dialog-app`: a program whose main window is a dialog box (a text, a
///   text box, `Add` and `Remove`), and two seconds later the message box
///   over it;
/// - `framed`: its main window, and two seconds later a second window of
///   its own class with a title bar, no minimize or maximize box, a text
///   and a `Dismiss` button (`Close` is the title bar's).
///
/// `DOVE_DESKTOP_DELAY` is the two seconds, in milliseconds;
/// `DOVE_DESKTOP_PRINT` has a second thread print `tick` that often;
/// with `DOVE_DESKTOP_STAY` a `dialog-app` runs on, silent, once its
/// message box is answered.
///
/// The message box is titled [`TITLE`], says `Could not load scene.dat.`
/// and `Try again?`, and has the buttons Retry (the default) and Cancel;
/// the program prints `pressed: <button>` and exits with 0 when a button
/// ends it. Returns the harness whose commands run it, and its bash
/// command line.
fn shows(kind: &str, env: &[(&str, &str)]) -> (Harness, String) {
    let mut harness = Harness::new();
    harness.env.push(("DOVE_DESKTOP_CHILD".to_owned(), kind.to_owned()));
    harness.env.extend(env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())));
    let exe = std::env::current_exe().unwrap().display().to_string().replace('\\', "/");
    (harness, format!("'{exe}' tools::waiting::desktop_tests::child --exact --nocapture"))
}

fn say(text: &str) {
    let mut out = std::io::stdout();
    out.write_all(text.as_bytes()).unwrap();
    out.flush().unwrap();
}

/// What the dialog's thread does once the dialog is up.
const PLAIN: u8 = 0;
const HUNG: u8 = 1;
const SLOW: u8 = 2;
const WIZARD: u8 = 3;
const CLOSES: u8 = 4;
const TICKS: u8 = 5;
static MODE: AtomicU8 = AtomicU8::new(PLAIN);
static PAGE: AtomicU8 = AtomicU8::new(0);

/// A dialog template in memory: a caption, a text, a text box when
/// `edit`, and `buttons` (id, label, whether it is the default).
fn template(title: &str, text: &str, edit: bool, buttons: &[(u16, &str, bool)]) -> Vec<u32> {
    fn long(words: &mut Vec<u16>, value: u32) {
        words.extend([value as u16, (value >> 16) as u16]);
    }
    fn string(words: &mut Vec<u16>, text: &str) {
        words.extend(text.encode_utf16().chain([0]));
    }
    /// One control: `class` is the atom of a system class (`0x80` button,
    /// `0x81` edit, `0x82` static).
    fn item(words: &mut Vec<u16>, style: u32, at: [u16; 4], id: u16, class: u16, label: &str) {
        if words.len() % 2 == 1 {
            words.push(0);
        }
        long(words, style | WS_CHILD.0 | WS_VISIBLE.0);
        long(words, 0);
        words.extend(at);
        words.extend([id, 0xFFFF, class]);
        string(words, label);
        words.push(0);
    }
    const DS_MODALFRAME: u32 = 0x80;
    const BS_DEFPUSHBUTTON: u32 = 0x1;
    let mut words = Vec::new();
    long(&mut words, WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0 | DS_MODALFRAME);
    long(&mut words, WS_EX_NOACTIVATE.0);
    // The controls; the dialog's place and size, in dialog units.
    words.extend([1 + u16::from(edit) + buttons.len() as u16, 0, 0, 220, 70]);
    // No menu, the dialog class.
    words.extend([0, 0]);
    string(&mut words, title);
    item(&mut words, 0, [10, 10, 200, 24], TEXT, 0x82, text);
    if edit {
        item(&mut words, WS_TABSTOP.0, [10, 30, 80, 12], 21, 0x81, "");
    }
    for (n, (id, label, default)) in buttons.iter().enumerate() {
        let style = WS_TABSTOP.0 | if *default { BS_DEFPUSHBUTTON } else { 0 };
        item(&mut words, style, [100 + 60 * n as u16, 46, 50, 14], *id, 0x80, label);
    }
    // The template is read as 32-bit words.
    words.chunks(2).map(|pair| u32::from(pair[0]) | u32::from(pair.get(1).copied().unwrap_or(0)) << 16).collect()
}

fn off_screen(h: HWND) {
    let _ = unsafe { SetWindowPos(h, None, OFF_SCREEN, OFF_SCREEN, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

unsafe extern "system" fn dialog_proc(h: HWND, message: u32, wparam: WPARAM, _: LPARAM) -> isize {
    unsafe {
        match message {
            WM_INITDIALOG => {
                off_screen(h);
                // Shown now, not when the dialog's loop first finds no
                // message: a thread that hangs on its first timer would
                // otherwise never show it.
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                match MODE.load(Ordering::Relaxed) {
                    HUNG => drop(SetTimer(Some(h), 7, 100, None)),
                    SLOW => drop(SetTimer(Some(h), 7, 100, None)),
                    CLOSES => drop(SetTimer(Some(h), 7, delay(), None)),
                    TICKS => drop(SetTimer(Some(h), 7, 1000, None)),
                    _ => {}
                }
                1
            }
            WM_TIMER => {
                match MODE.load(Ordering::Relaxed) {
                    HUNG => loop {
                        std::thread::sleep(Duration::from_secs(3600));
                    },
                    CLOSES => {
                        let _ = EndDialog(h, CANCEL as isize);
                    }
                    TICKS => {
                        let left = 120 - u32::from(PAGE.fetch_add(1, Ordering::Relaxed)) - 1;
                        let _ = SetDlgItemTextW(h, i32::from(TEXT), &HSTRING::from(format!("Retrying in {left} s…")));
                    }
                    _ => std::thread::sleep(Duration::from_secs(3)),
                }
                1
            }
            WM_COMMAND => {
                let id = (wparam.0 & 0xFFFF) as u16;
                if MODE.load(Ordering::Relaxed) == WIZARD && id == 1 && PAGE.swap(1, Ordering::Relaxed) == 0 {
                    let _ = SetDlgItemTextW(h, i32::from(TEXT), w!("Choose what to install: page 2 of 2."));
                    let _ = SetDlgItemTextW(h, 1, w!("&Install"));
                    return 1;
                }
                let _ = EndDialog(h, id as isize);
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

/// Shows the message box (over `owner`, when given) until a button ends
/// it: which one.
fn ask(owner: Option<HWND>) -> u16 {
    let template = if MODE.load(Ordering::Relaxed) == WIZARD {
        template("dove test: setup", "Do you accept the licence? Page 1 of 2.", false, &[(1, "I &Agree", true), (CANCEL, "Cancel", false)])
    } else {
        template(TITLE, "Could not load scene.dat.\r\nTry again?", false, &[(RETRY, "&Retry", true), (CANCEL, "Cancel", false)])
    };
    (unsafe { DialogBoxIndirectParamW(None, template.as_ptr().cast::<DLGTEMPLATE>(), owner, Some(dialog_proc), LPARAM(0)) }) as u16
}

/// Says which button ended the message box, and exits.
fn finish(pressed: u16) -> ! {
    let name = match pressed {
        RETRY => "Retry",
        1 => "Install",
        _ => "Cancel",
    };
    say(&format!("pressed: {name}\n"));
    std::process::exit(0);
}

fn delay() -> u32 {
    std::env::var("DOVE_DESKTOP_DELAY").ok().and_then(|delay| delay.parse().ok()).unwrap_or(2000)
}

/// The main window of a program that is a dialog box.
unsafe extern "system" fn app_proc(h: HWND, message: u32, wparam: WPARAM, _: LPARAM) -> isize {
    unsafe {
        match message {
            WM_INITDIALOG => {
                off_screen(h);
                SetTimer(Some(h), 1, delay(), None);
                1
            }
            WM_TIMER => {
                let _ = KillTimer(Some(h), wparam.0);
                let pressed = ask(Some(h));
                if std::env::var_os("DOVE_DESKTOP_STAY").is_none() {
                    finish(pressed);
                }
                1
            }
            WM_CLOSE => {
                let _ = EndDialog(h, 0);
                1
            }
            _ => 0,
        }
    }
}

unsafe extern "system" fn window_proc(h: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match message {
            WM_TIMER => {
                let _ = KillTimer(Some(h), wparam.0);
                if wparam.0 == 1 {
                    finish(ask(Some(h)));
                }
                framed_window();
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, message, wparam, lparam),
        }
    }
}

unsafe extern "system" fn framed_proc(h: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_COMMAND {
        say("pressed: Dismiss\n");
        std::process::exit(0);
    }
    unsafe { DefWindowProcW(h, message, wparam, lparam) }
}

/// A window framed like a dialog, of a class of this program's own: a
/// title bar without minimize or maximize box, a text and a button.
fn framed_window() {
    unsafe {
        let class = w!("DoveDesktopTestFramed");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(framed_proc), lpszClassName: class, ..Default::default() });
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class,
            w!("dove test: licence"),
            style,
            OFF_SCREEN,
            OFF_SCREEN,
            360,
            160,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let child = WS_CHILD | WS_VISIBLE;
        CreateWindowExW(
            Default::default(),
            w!("Static"),
            w!("The licence key is missing."),
            child,
            10,
            10,
            320,
            24,
            Some(window),
            None,
            None,
            None,
        )
        .unwrap();
        let id = Some(HMENU(8 as *mut _));
        CreateWindowExW(
            Default::default(),
            w!("Button"),
            w!("&Dismiss"),
            child | WS_TABSTOP,
            240,
            80,
            90,
            28,
            Some(window),
            id,
            None,
            None,
        )
        .unwrap();
    }
}

/// Shows a main window off-screen and runs its messages; `then` is the
/// timer that goes off after [`delay`]: 1 the message box over it, 2 the
/// framed window beside it, 0 none.
fn main_window(then: usize) -> ! {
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
        if then != 0 {
            SetTimer(Some(window), then, delay(), None);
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
    if let Some(every) = std::env::var("DOVE_DESKTOP_PRINT").ok().and_then(|every| every.parse().ok()) {
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(every));
                say("tick\n");
            }
        });
    }
    match kind.to_str() {
        Some("dialog") => finish(ask(None)),
        Some("hung") => {
            MODE.store(HUNG, Ordering::Relaxed);
            finish(ask(None))
        }
        Some("slow") => {
            MODE.store(SLOW, Ordering::Relaxed);
            finish(ask(None))
        }
        Some("wizard") => {
            MODE.store(WIZARD, Ordering::Relaxed);
            finish(ask(None))
        }
        Some("closes") => {
            MODE.store(CLOSES, Ordering::Relaxed);
            finish(ask(None))
        }
        Some("ticks") => {
            MODE.store(TICKS, Ordering::Relaxed);
            finish(ask(None))
        }
        Some("window") => main_window(0),
        Some("window-dialog") => main_window(1),
        Some("framed") => main_window(2),
        Some("dialog-app") => {
            let template = template("dove test: items", "Items: 0", true, &[(100, "&Add", true), (101, "Remove", false)]);
            unsafe { DialogBoxIndirectParamW(None, template.as_ptr().cast::<DLGTEMPLATE>(), None, Some(app_proc), LPARAM(0)) };
            std::process::exit(0);
        }
        other => panic!("no such child: {other:?}"),
    }
}

/// Whether these tests can run: they start their program through Git
/// Bash. Without it they are skipped, and say so; on CI, whose Windows
/// runners have it, that is a failure.
fn runs() -> bool {
    if shell().kind == ShellKind::Bash {
        return true;
    }
    assert!(std::env::var_os("CI").is_none(), "CI's Windows runners have Git Bash: this test must run there");
    eprintln!("skipped: this test starts its program through Git Bash, and the shell here is {}", shell().program.display());
    false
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

/// A dialog as every result says it (`said`: its title, the lines of
/// its text, its buttons), and how its picture comes with the result: an
/// image for the model, shown in the chat. Its window.
fn assert_said(h: &Harness, output: &ToolOutput, subject: &str, (title, lines, buttons): (&str, &[&str], &str), pictured: bool) -> i64 {
    let text = h.text(output);
    let window = window_of(&text);
    let lines: String = lines.iter().map(|line| format!("  {line}\n")).collect();
    let said = format!(
        "{subject} is showing a dialog and waits for someone to answer it. Window {window}, titled \"{title}\", says:\n{lines}Its \
         buttons: {buttons}.\n"
    );
    assert!(text.contains(&said), "{text}");
    let images = output.content.iter().filter(|content| matches!(content, Content::Image { .. })).count();
    assert_eq!((images, output.details.images.len()), (usize::from(pictured), usize::from(pictured)), "the dialog's picture: {text}");
    if pictured {
        let shown = &output.details.images[0];
        assert!(shown.width > 100 && shown.height > 50, "{shown:?}");
        assert_eq!(shown.caption.as_deref(), Some(&*format!("The dialog “{title}”")));
        assert!(shown.path.is_file(), "{shown:?}");
    }
    window
}

/// The message box.
const BOX: (&str, &[&str], &str) = (TITLE, &["Could not load scene.dat.", "Try again?"], "Retry (the default), Cancel");

fn assert_dialog(h: &Harness, output: &ToolOutput, subject: &str) -> i64 {
    assert_said(h, output, subject, BOX, true)
}

/// Presses `button` in `window` through the `computer` tool. On a loaded
/// machine UI Automation now and then fails to reach a window it read a
/// moment before ("An event was unable to invoke any of the subscribers",
/// a slow arm64 runner): the press is made again, a few times.
fn press(h: &Harness, window: i64, button: &str) {
    const TRIES: usize = 3;
    for tried in 1..=TRIES {
        let pressed = h.run(&ComputerTool::new(), json!({ "op": "click", "window": window, "element": button }));
        let text = h.text(&pressed);
        if tried < TRIES && pressed.is_error && text.starts_with("UI Automation couldn't reach the window") {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        }
        assert!(!pressed.is_error && text.starts_with(&format!("Invoked Button \"{button}\"")), "{text}");
        return;
    }
}

/// Done-when 1 of #113: a desktop program that puts up a dialog on start.
/// `start` ends on it instead of sitting out its readiness check, with
/// the dialog's title, text, buttons and picture; it is said once; and
/// its button, pressed through the `computer` tool, lets the program
/// finish.
#[test]
fn start_ends_on_a_dialog_and_pressing_its_button_lets_the_service_finish() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("dialog", &[]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let began = Instant::now();
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 120 }));
    let text = h.text(&started);
    assert!(began.elapsed() < Duration::from_secs(60), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert!(started.is_error, "{text}");
    assert!(text.starts_with("Started `app` (pid ") && text.contains("), but it is not ready. It is showing a dialog"), "{text}");
    let window = assert_dialog(&h, &started, "It");
    // The buttons are named, none is chosen for the agent.
    let press_it = format!(
        "with the `computer` tool, if you have it: {{\"op\": \"click\", \"window\": {window}, \"element\": \"<the button's name>\"}}; \
         without it, `ask` the user to press it)"
    );
    assert!(text.contains(&press_it) && text.contains("or `stop` `app`") && !text.contains("\"element\": \"Retry\""), "{text}");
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

    // What the result says to do: a button, pressed by its name through
    // the `computer` tool (by its pattern: no pointer, no focus).
    press(&h, window, "Retry");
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
    if !runs() {
        return;
    }
    let (h, shows) = shows("window", &[]);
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
    if !runs() {
        return;
    }
    let (h, shows) = shows("window-dialog", &[]);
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
    if !runs() {
        return;
    }
    // Long after the stall threshold, however slow the machine.
    let (h, shows) = shows("window-dialog", &[("DOVE_DESKTOP_DELAY", "10000")]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "timeout": 1 }));
    assert!(!started.is_error, "{}", h.text(&started));
    // No `timeout`: a wait given one lasts that long whatever the silence.
    let stalled = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:" }));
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

/// A program that never stops printing (a render loop, a server logging
/// each request) is looked at all the same: its windows are listed on a
/// clock of their own, whatever it prints.
#[test]
fn a_dialog_ends_the_wait_on_a_program_that_prints_without_pause() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("dialog", &[("DOVE_DESKTOP_PRINT", "100")]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let began = Instant::now();
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 30 }));
    let text = h.text(&started);
    assert!(began.elapsed() < Duration::from_secs(25), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert_dialog(&h, &started, "It");
    assert!(text.contains("\ntick\n"), "it was printing: {text}");
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// A dialog whose program stopped answering: the wait still ends, in
/// time, with what can be read without asking the program (its title,
/// its labels, its buttons), no picture, and a note that it doesn't
/// answer.
#[test]
fn a_dialog_that_does_not_answer_still_ends_the_wait_in_time() {
    if !runs() {
        return;
    }
    for kind in ["hung", "slow"] {
        let (h, shows) = shows(kind, &[]);
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let began = Instant::now();
        let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 30 }));
        let text = h.text(&started);
        assert!(began.elapsed() < Duration::from_secs(12), "{kind}: ended on the dialog, promptly: {:?}\n{text}", began.elapsed());
        assert_said(&h, &started, "It", BOX, false);
        assert!(text.contains("\nThe window did not answer when asked (its program is busy or hung)"), "{kind}: {text}");
        assert!(text.contains("`stop` `app` (a window that doesn't answer can't be pressed)"), "{kind}: {text}");
        let stopped = Instant::now();
        h.run(&tool, json!({ "op": "stop", "name": "app" }));
        assert!(stopped.elapsed() < Duration::from_secs(5), "{kind}: {:?}", stopped.elapsed());
    }
}

/// Output that arrives while a dialog is being read doesn't lose the
/// dialog: here the read is slow (the window doesn't answer) and the
/// program prints three times a second.
#[test]
fn output_during_the_look_does_not_lose_the_dialog() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("hung", &[("DOVE_DESKTOP_PRINT", "300")]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 20 }));
    let text = h.text(&started);
    assert!(text.contains("It is showing a dialog and waits for someone to answer it."), "{text}");
    assert_said(&h, &started, "It", BOX, false);
    let listed = h.text(&h.run(&tool, json!({ "op": "list" })));
    assert!(listed.contains("\nIt is showing a dialog"), "it is held, though the program prints: {listed}");
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// A wizard changes its page inside one window: the second page is news
/// of its own, and the first is no longer what the service waits on.
#[test]
fn a_page_that_changes_in_one_window_is_reported_again() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("wizard", &[]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "setup", "command": shows, "ready_log": "^pressed:", "timeout": 60 }));
    let first = ("dove test: setup", &["Do you accept the licence? Page 1 of 2."][..], "I Agree (the default), Cancel");
    let window = assert_said(&h, &started, "It", first, true);
    press(&h, window, "I Agree");
    let began = Instant::now();
    let waited = h.run(&tool, json!({ "op": "wait", "name": "setup", "until": "^pressed:", "timeout": 30 }));
    let text = h.text(&waited);
    assert!(began.elapsed() < Duration::from_secs(25), "ended on the second page, not on the timeout: {:?}\n{text}", began.elapsed());
    let second = ("dove test: setup", &["Choose what to install: page 2 of 2."][..], "Install (the default), Cancel");
    assert_eq!(assert_said(&h, &waited, "`setup`", second, true), window, "the same window");
    let line = "Dialog “dove test: setup”: Choose what to install: page 2 of 2. [Install] [Cancel]";
    assert_eq!(card_of(&waited).log.last().map(String::as_str), Some(line), "the card quotes the page that is up");
    press(&h, window, "Install");
    let ended = h.text(&h.run(&tool, json!({ "op": "wait", "name": "setup", "timeout": 20 })));
    assert!(ended.starts_with("`setup` exited with code 0.") && ended.contains("pressed: Install"), "{ended}");
}

/// A program whose main window is a dialog box is not waiting for anyone
/// by showing it: it is reported stalled when it sits idle, like any
/// program. The message box it puts up later is a dialog; and once that
/// is answered, the silence that was reported is not reported again.
#[test]
fn a_program_that_is_a_dialog_box_is_not_a_dialog_but_its_message_box_is() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("dialog-app", &[("DOVE_DESKTOP_DELAY", "10000"), ("DOVE_DESKTOP_STAY", "1")]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "timeout": 1 }));
    let text = h.text(&started);
    assert!(!started.is_error && text.contains("no readiness check"), "{text}");
    // No `timeout`: a wait given one lasts that long whatever the silence.
    let stalled = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:" }));
    let text = h.text(&stalled);
    assert!(!stalled.is_error && text.starts_with("`app` looks stalled: no output for "), "its own window is no dialog: {text}");
    assert!(!text.contains("dialog") && stalled.details.images.is_empty(), "{text}");
    let waited = h.run(&tool, json!({ "op": "wait", "name": "app", "until": "^pressed:", "timeout": 120 }));
    let text = h.text(&waited);
    assert!(waited.is_error && text.starts_with("`app` is showing a dialog and waits for someone to answer it."), "{text}");
    let window = assert_dialog(&h, &waited, "`app`");
    assert!(!text.contains("dove test: items"), "the message box, not the program's own window: {text}");
    press(&h, window, "Cancel");
    let after = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 5 }));
    let text = h.text(&after);
    assert!(!after.is_error && text.starts_with("`app` is still running after 5s."), "the same silence is not news twice: {text}");
    assert!(!text.contains("is showing a dialog") && text.contains("\nIt looks stalled"), "{text}");
    assert_eq!(card_of(&after).state, ServiceState::Stalled);
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}

/// A window of a class of the program's own, framed like a dialog and
/// beside the program's main window: read once the program is idle, and
/// reported with its text and its button.
#[test]
fn a_window_framed_like_a_dialog_beside_the_main_window_is_one() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("framed", &[]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 60 }));
    let framed = ("dove test: licence", &["The licence key is missing."][..], "Dismiss");
    let window = assert_said(&h, &started, "It", framed, true);
    press(&h, window, "Dismiss");
    let ended = h.text(&h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 20 })));
    assert!(ended.starts_with("`app` exited with code 0.") && ended.contains("pressed: Dismiss"), "{ended}");
}

/// The same program run by `bash` in a session: the call ends on the
/// dialog, with its picture, and the command runs on as a service whose
/// dialog can still be answered, and is not reported a second time.
#[test]
fn a_command_that_shows_a_dialog_ends_the_call_and_runs_on_as_a_service() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("dialog", &[]);
    let services = Services::with_limits(None, FAST_PROMPTS);
    let began = Instant::now();
    let output = h.run(&SessionBash::new(services.clone()), json!({ "command": shows, "timeout": 300 }));
    let text = h.text(&output);
    assert!(began.elapsed() < Duration::from_secs(60), "ended on the dialog, not on the timeout: {:?}\n{text}", began.elapsed());
    assert!(output.is_error, "{text}");
    let name = text.split("as service `").nth(1).and_then(|rest| rest.split('`').next()).unwrap_or_else(|| panic!("{text}")).to_owned();
    assert!(
        text.starts_with("[Still running after ") && text.contains(&format!(", as service `{name}`: it is showing a dialog]\n")),
        "{text}"
    );
    assert!(text.contains("starting"), "what it printed so far: {text}");
    let window = assert_dialog(&h, &output, "It");
    assert!(text.contains(&format!("It keeps running as service `{name}`. To get past it, get the button that fits pressed")), "{text}");

    let service = ServiceTool::new(services);
    let waited = h.run(&service, json!({ "op": "wait", "name": name, "timeout": 2 }));
    let text = h.text(&waited);
    assert!(text.starts_with(&format!("`{name}` is still running after 2s.")), "said once, then waited for: {text}");
    assert!(text.contains("\nIt is showing a dialog"), "{text}");
    press(&h, window, "Cancel");
    let ended = h.text(&h.run(&service, json!({ "op": "wait", "name": name, "timeout": 20 })));
    assert!(ended.starts_with(&format!("`{name}` exited with code 0.")) && ended.contains("pressed: Cancel"), "{ended}");
}

/// Without a session there is nowhere to keep the command, and nobody
/// could press the button once the call is over: it is stopped, and the
/// result has what its dialog said.
#[test]
fn outside_a_session_a_command_that_shows_a_dialog_is_stopped_with_what_it_said() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("dialog", &[]);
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

/// A dialog the program closes itself after a few seconds (a UI test's
/// own modal, a message box that times out) doesn't get the command
/// stopped where nobody could take it over: only one that stands over
/// an idle program for ten seconds does.
#[test]
fn outside_a_session_a_dialog_the_program_closes_itself_lets_it_finish() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("closes", &[("DOVE_DESKTOP_DELAY", "4000")]);
    let output = h.run(&BashTool, json!({ "command": shows, "timeout": 60 }));
    let text = h.text(&output);
    assert!(!output.is_error && text.contains("pressed: Cancel"), "it ran to its end: {text}");
    assert!(!text.contains("showing a dialog"), "{text}");
}

/// A dialog whose text changes every second (a countdown) is reported
/// once: the waits after that one wait.
#[test]
fn a_dialog_whose_text_keeps_changing_is_reported_once() {
    if !runs() {
        return;
    }
    let (h, shows) = shows("ticks", &[]);
    let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
    let started = h.run(&tool, json!({ "op": "start", "name": "app", "command": shows, "ready_log": "^pressed:", "timeout": 30 }));
    assert!(h.text(&started).contains("It is showing a dialog and waits for someone to answer it."), "{}", h.text(&started));
    let waited = h.run(&tool, json!({ "op": "wait", "name": "app", "timeout": 15 }));
    let text = h.text(&waited);
    assert!(!waited.is_error && text.starts_with("`app` is still running after 15s."), "not reported again: {text}");
    assert!(waited.details.images.is_empty(), "{text}");
    h.run(&tool, json!({ "op": "stop", "name": "app" }));
}
