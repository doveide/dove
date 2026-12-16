//! Opt-in automation: with `DOVE_AUTOMATION=1`, dove serves the endpoint
//! `dove-automation-<pid>` (`dove_os::ipc`: the named pipe
//! `\\.\pipe\dove-automation-<pid>` on Windows, a socket of that name in the
//! runtime directory elsewhere; `cfg(automation)`, set in build.rs; the name
//! goes to stderr), so a script can
//! drive the real UI without OS input, e.g. while the desktop is locked.
//!
//! Each line on the pipe is a JSON request ([`protocol`]); the answer is one
//! JSON line. Input runs on the UI thread through the window's own input
//! paths (`Window::dispatch_keystroke` and `dispatch_event` with
//! synthesized platform events), so focus, key bindings, hover and clicks
//! behave as they do for a user. After each input step the harness waits
//! for the window to draw, so the next step meets the updated UI (the
//! input handler of a newly focused field, a popover's hitboxes).
//!
//! `crates/dove-ctl` is the command-line client.

#[cfg(any(automation, test))]
pub mod protocol;
#[cfg(frame_tap)]
mod record;

#[cfg(automation)]
use dove_os::ipc::{Endpoint, Stream};
use std::{
    collections::VecDeque,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};
#[cfg(automation)]
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    sync::{Arc, atomic::AtomicUsize},
    thread,
    time::Duration,
};

use gpui_kit::*;
#[cfg(automation)]
use serde_json::{Value, json};

#[cfg(automation)]
use self::protocol::{Command, Request, Target};
#[cfg(automation)]
use crate::{
    agents::AgentStore,
    capture::CaptureTarget,
    desktop_dock::DesktopDock,
    driving::{DrivingIndicator, DrivingWindow},
};

/// The variable that turns the server on (`DOVE_AUTOMATION=1`).
const ENV_VAR: &str = "DOVE_AUTOMATION";
/// Under automation, `DOVE_REDUCE_MOTION=1` turns motion off at launch, as
/// Windows' Animation effects switched off would, so a test can check what
/// reduced motion draws without touching the system setting.
const REDUCE_MOTION_VAR: &str = "DOVE_REDUCE_MOTION";
/// Log lines `state` reports.
const LOG_LINES: usize = 50;
/// How long to wait for the window to draw after an input step.
#[cfg(automation)]
const SETTLE_TIMEOUT: Duration = Duration::from_secs(2);

static RECORDING: AtomicBool = AtomicBool::new(false);
static LOG: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Keep `line` for `state` (only while automation is on).
pub fn log_line(line: &str) {
    if !RECORDING.load(Ordering::Relaxed) {
        return;
    }
    let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
    if log.len() == LOG_LINES {
        log.pop_front();
    }
    log.push_back(line.to_owned());
}

#[cfg(automation)]
fn log_lines() -> Vec<String> {
    LOG.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect()
}

/// Open `url` in the browser; under automation only note it for `state`
/// (`open_url <url>`), so a test instance never opens a browser on screen.
pub fn open_url(url: &str, cx: &App) {
    if RECORDING.load(Ordering::Relaxed) {
        log_line(&format!("open_url {url}"));
    } else {
        cx.open_url(url);
    }
}

/// Reveal `path` in the OS file manager; under automation only note it for
/// `state` (`reveal_path <path>`), so a test instance never opens Finder or
/// File Explorer on screen.
pub fn reveal_path(path: &std::path::Path, cx: &App) {
    if RECORDING.load(Ordering::Relaxed) {
        log_line(&format!("reveal_path {}", path.display()));
    } else {
        cx.reveal_path(path);
    }
}

/// At launch, after `gpui_kit::init` read the system's preference: motion
/// off when a test asks for it ([`REDUCE_MOTION_VAR`]).
pub fn force_reduced_motion(cx: &mut App) {
    if reduces_motion(std::env::var_os(ENV_VAR).as_deref(), std::env::var_os(REDUCE_MOTION_VAR).as_deref()) {
        log::info!("automation: reduced motion");
        cx.set_reduce_motion(true);
    }
}

/// Whether `DOVE_REDUCE_MOTION` (`reduce`) applies: only under automation.
fn reduces_motion(automation: Option<&std::ffi::OsStr>, reduce: Option<&std::ffi::OsStr>) -> bool {
    automation.is_some_and(|value| value == "1") && reduce.is_some_and(|value| value == "1")
}

/// What the UI thread does for a client.
#[cfg(automation)]
enum Work {
    Run(Target, Command),
    /// Wait for the window to draw (before a screenshot); for the dock,
    /// point the dock's capture at its window first.
    Settle(Target),
    /// Have every window draw a frame (no waiting): a recording of the
    /// other windows gets each one's latest frame (the tap hands a frame
    /// over at the next present).
    #[cfg(frame_tap)]
    RefreshAll,
}

#[cfg(automation)]
struct Job {
    work: Work,
    reply: mpsc::Sender<Result<Value, String>>,
}

/// Serve the pipe for `window` when `DOVE_AUTOMATION=1`, from the moment it
/// opens.
pub fn start(window: &Window, cx: &mut App) {
    if std::env::var_os(ENV_VAR).is_none_or(|value| value != "1") {
        return;
    }
    #[cfg(not(automation))]
    {
        let _ = window;
        eprintln!("dove: {ENV_VAR} is only supported on Windows, macOS and Linux");
        cx.quit();
    }
    #[cfg(automation)]
    {
        RECORDING.store(true, Ordering::Relaxed);
        record_frame_sources(true);
        let endpoint = endpoint(std::process::id());
        eprintln!("dove: automation pipe {}", endpoint.path().display());
        let (jobs, queue) = smol::channel::unbounded::<Job>();
        // The project windows' capture, pointed at the one a request drives
        // before each `screenshot` (the agents' own capture follows the
        // window that drew last).
        let capture = CaptureTarget::new();
        let dock_capture = CaptureTarget::new();
        let driving_capture = CaptureTarget::new();
        let captures = Captures { main: capture.clone(), dock: dock_capture.clone(), driving: driving_capture.clone() };
        let spawned = thread::Builder::new().name("dove-automation".into()).spawn(move || listen(&endpoint, &jobs, &captures));
        if let Err(error) = spawned {
            eprintln!("dove: can't start the automation server: {error}");
            return;
        }

        let main = window.window_handle();
        cx.spawn(async move |cx| {
            while let Ok(job) = queue.recv().await {
                let result = match job.work {
                    Work::Run(target, command) => match target_window(target, main, cx) {
                        Ok(handle) => run(command, handle, cx).await,
                        Err(error) => Err(error),
                    },
                    Work::Settle(target) => match target_window(target, main, cx) {
                        Ok(handle) => {
                            match target {
                                Target::Main | Target::Project(_) => {
                                    let _ = with_window(handle, cx, |window, _| capture.set_window(window, None, true));
                                }
                                Target::Dock => {
                                    let _ = with_window(handle, cx, |window, _| dock_capture.set_window(window, None, true));
                                }
                                _ => {
                                    let _ = with_window(handle, cx, |window, _| driving_capture.set_window(window, None, true));
                                }
                            }
                            Ok(json!({ "settled": settle(handle, cx).await }))
                        }
                        Err(error) => Err(error),
                    },
                    #[cfg(frame_tap)]
                    Work::RefreshAll => {
                        cx.update(|cx| {
                            for handle in cx.windows() {
                                let _ = handle.update(cx, |_, window, _| window.refresh());
                            }
                        });
                        Ok(Value::Null)
                    }
                };
                let _ = job.reply.send(result);
            }
        })
        .detach();
    }
}

/// What `screenshot` reads: the project window last asked for, the dock's
/// once a request for it pointed it there, and likewise the driving window
/// last asked for.
#[cfg(automation)]
#[derive(Clone)]
struct Captures {
    main: CaptureTarget,
    dock: CaptureTarget,
    driving: CaptureTarget,
}

/// The window `target` names: a project window (the one in front, else
/// the one automation started with), or the dock's or a driving window
/// while open.
#[cfg(automation)]
fn target_window(target: Target, main: AnyWindowHandle, cx: &mut AsyncApp) -> Result<AnyWindowHandle, String> {
    let driving = |which: DrivingWindow, cx: &mut AsyncApp, what: &str| {
        cx.update(|cx| DrivingIndicator::window(which, cx)).ok_or_else(|| format!("the {what} isn't showing"))
    };
    match target {
        Target::Main | Target::Project(_) => {
            cx.update(|cx| project_window(target, crate::projects::front_window(cx), main, &crate::projects::project_windows(cx)))
        }
        Target::Dock => cx
            .update(|cx| DesktopDock::window(cx))
            .ok_or_else(|| "the desktop dock isn't open (its Show setting is Off, or nothing made it show)".to_owned()),
        Target::HeadsUp => driving(DrivingWindow::HeadsUp, cx, "computer tool's heads-up"),
        Target::DriveBar => driving(DrivingWindow::Bar, cx, "driving bar"),
        Target::DriveOutline => driving(DrivingWindow::Outline, cx, "driven window's outline"),
        Target::DriveSteps => driving(DrivingWindow::Steps, cx, "driving step list"),
    }
}

/// The project window a request for `target` drives among `windows` (in
/// the order they opened): for [`Target::Project`] the one at its place;
/// otherwise the one in front (`front`), else `main` (the window automation
/// started with) while open, else the first one.
#[cfg(automation)]
fn project_window<W: Copy + PartialEq>(target: Target, front: Option<W>, main: W, windows: &[W]) -> Result<W, String> {
    if let Target::Project(n) = target {
        return windows.get(n).copied().ok_or_else(|| match windows.len() {
            0 => "no project window is open".to_owned(),
            1 => format!("there is no project window {n}: one is open (0)"),
            open => format!("there is no project window {n}: {open} are open (0 to {})", open - 1),
        });
    }
    let open = |window: &W| windows.contains(window);
    Ok(front.filter(open).or_else(|| open(&main).then_some(main)).or_else(|| windows.first().copied()).unwrap_or(main))
}

/// Where dove `pid` listens.
#[cfg(automation)]
fn endpoint(pid: u32) -> Endpoint {
    Endpoint::for_name(&format!("dove-automation-{pid}"))
}

/// Maximum bytes read for a single automation JSON request line.
#[cfg(automation)]
const MAX_IPC_LINE: u64 = 1024 * 1024;
/// Maximum concurrent automation client threads.
#[cfg(automation)]
const MAX_IPC_CLIENTS: usize = 16;

/// Accept clients on `endpoint` until the process ends, each on a thread.
#[cfg(automation)]
fn listen(endpoint: &Endpoint, jobs: &smol::channel::Sender<Job>, captures: &Captures) {
    let mut listener = match endpoint.listen() {
        Ok(listener) => listener,
        Err(error) => return eprintln!("dove: automation endpoint {}: {error}", endpoint.path().display()),
    };
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        match listener.accept() {
            Ok(client) => {
                if active.load(Ordering::Relaxed) >= MAX_IPC_CLIENTS {
                    eprintln!("dove: automation endpoint: too many concurrent clients");
                    drop(client);
                    continue;
                }
                let count = active.clone();
                count.fetch_add(1, Ordering::Relaxed);
                let (jobs, captures) = (jobs.clone(), captures.clone());
                let spawned = thread::Builder::new().name("dove-automation-client".into()).spawn(move || {
                    struct Guard(Arc<AtomicUsize>);
                    impl Drop for Guard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    let _guard = Guard(count);
                    serve(&client, &jobs, &captures);
                });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(error) => {
                eprintln!("dove: automation endpoint {}: {error}", endpoint.path().display());
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

/// Answer one client's requests, a line each, until it disconnects or quits.
#[cfg(automation)]
fn serve(file: &Stream, jobs: &smol::channel::Sender<Job>, captures: &Captures) {
    let write = |line: String| -> bool {
        let mut writer = file;
        writer.write_all(line.as_bytes()).and_then(|()| writer.write_all(b"\n")).is_ok()
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let Ok(read) = (&mut reader).take(MAX_IPC_LINE + 1).read_line(&mut line) else { return };
        if read == 0 {
            return;
        }
        if read as u64 > MAX_IPC_LINE {
            let _ = write(protocol::response(None, Err("request line exceeds 1 MiB limit".to_owned())));
            return;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Request { id, window, command } = match protocol::parse_request(&line) {
            Ok(request) => request,
            Err(error) => {
                if !write(protocol::response(None, Err(error))) {
                    return;
                }
                continue;
            }
        };
        let result = match command {
            Command::Quit => {
                // Answer before dove exits, and make sure the client has it.
                write(protocol::response(id.as_ref(), Ok(Value::Null)));
                let _ = file.drain();
                let _ = on_ui(jobs, Work::Run(Target::Main, Command::Quit));
                return;
            }
            Command::Wait { ms } => {
                thread::sleep(Duration::from_millis(ms));
                Ok(Value::Null)
            }
            // `PrintWindow` waits for the UI thread to paint: capture here.
            Command::Screenshot { path } => {
                let capture = match window {
                    Target::Main | Target::Project(_) => &captures.main,
                    Target::Dock => &captures.dock,
                    _ => &captures.driving,
                };
                screenshot(&path, window, jobs, capture)
            }
            // Takes the frames off the UI thread, for as long as it runs:
            // this connection waits; others go on driving the window.
            #[cfg(frame_tap)]
            Command::Record { dir, fps, seconds, others } => match window {
                target @ (Target::Main | Target::Project(_)) => {
                    // The capture points at the window recorded.
                    let _ = on_ui(jobs, Work::Settle(target));
                    let jobs = jobs.clone();
                    let refresh = others.then(|| {
                        let jobs = jobs.clone();
                        move || {
                            let _ = on_ui(&jobs, Work::RefreshAll);
                        }
                    });
                    captures.main.window().ok_or_else(|| "dove's window isn't available to record".to_owned()).and_then(|window| {
                        let hwnd = window.0;
                        record::record(
                            hwnd,
                            &dir,
                            fps,
                            seconds,
                            move || {
                                let _ = on_ui(&jobs, Work::Settle(target));
                            },
                            refresh,
                        )
                    })
                }
                _ => Err("`record` records a project window (and with `others` the rest)".into()),
            },
            #[cfg(frame_tap)]
            Command::RecordStop => Ok(record::stop()),
            #[cfg(not(frame_tap))]
            Command::Record { .. } | Command::RecordStop => {
                Err("`record` works on Windows only: it needs GPUI's frame tap, which only its Windows platform has".into())
            }
            command => on_ui(jobs, Work::Run(window, command)),
        };
        if !write(protocol::response(id.as_ref(), result)) {
            return;
        }
    }
}

/// Run `work` on the UI thread and wait for its result.
#[cfg(automation)]
fn on_ui(jobs: &smol::channel::Sender<Job>, work: Work) -> Result<Value, String> {
    let gone = || "dove is shutting down".to_owned();
    let (reply, result) = mpsc::channel();
    jobs.try_send(Job { work, reply }).map_err(|_| gone())?;
    result.recv().map_err(|_| gone())?
}

/// Why a capture may have come back all black, on this system.
#[cfg(automation)]
fn black_capture() -> &'static str {
    if cfg!(windows) {
        "the capture came back black: Windows didn't render dove's window to PrintWindow or the screen \
         (desktop locked, or the window minimized or off screen)"
    } else if cfg!(target_os = "macos") {
        "the capture came back black: macOS gave no image of dove's window (Screen Recording not allowed for \
         the app that started dove, or the window minimized or on another Space)"
    } else {
        "the capture came back black: the X server gave no image of dove's window (the window minimized or off screen)"
    }
}

/// Save `target`'s window as a PNG at `path` once it has drawn.
#[cfg(automation)]
fn screenshot(path: &Path, target: Target, jobs: &smol::channel::Sender<Job>, capture: &CaptureTarget) -> Result<Value, String> {
    let settled = on_ui(jobs, Work::Settle(target))?;
    let (width, height, pixels) = capture.capture_rgba()?;
    if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[..3] == [0, 0, 0]) {
        return Err(black_capture().into());
    }
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|error| format!("can't create {}: {error}", parent.display()))?;
    }
    image::save_buffer_with_format(path, &pixels, width, height, image::ExtendedColorType::Rgba8, image::ImageFormat::Png)
        .map_err(|error| format!("can't save {}: {error}", path.display()))?;
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(json!({ "path": path, "width": width, "height": height, "settled": settled["settled"] }))
}

#[cfg(automation)]
fn with_window<R>(handle: AnyWindowHandle, cx: &mut AsyncApp, update: impl FnOnce(&mut Window, &mut App) -> R) -> Result<R, String> {
    cx.update_window(handle, |_, window, cx| update(window, cx)).map_err(|_| "dove's window is closed".to_owned())
}

/// Wait until the window has drawn a frame after everything dispatched so
/// far: `false` when it didn't within [`SETTLE_TIMEOUT`].
#[cfg(automation)]
async fn settle(handle: AnyWindowHandle, cx: &mut AsyncApp) -> bool {
    let (done, drawn) = smol::channel::bounded::<()>(1);
    let scheduled = with_window(handle, cx, move |window, _| {
        window.refresh();
        // Next-frame callbacks run before that frame draws: the second one
        // runs once the first frame is on screen.
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, _| {
                let _ = done.try_send(());
            });
        });
    });
    if scheduled.is_err() {
        return false;
    }
    let timer = cx.background_executor().timer(SETTLE_TIMEOUT);
    smol::future::or(async { drawn.recv().await.is_ok() }, async {
        timer.await;
        false
    })
    .await
}

#[cfg(automation)]
fn set_modifiers(window: &mut Window, modifiers: Modifiers, cx: &mut App) {
    if window.modifiers() != modifiers {
        let capslock = window.capslock();
        window.dispatch_event(PlatformInput::ModifiersChanged(ModifiersChangedEvent { modifiers, capslock }), cx);
    }
}

/// Press and release `keystroke` with its modifiers held: whether a key
/// binding or the input handler took it.
#[cfg(automation)]
fn press(window: &mut Window, keystroke: Keystroke, cx: &mut App) -> bool {
    set_modifiers(window, keystroke.modifiers, cx);
    let handled = window.dispatch_keystroke(keystroke.clone(), cx);
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    set_modifiers(window, Modifiers::none(), cx);
    handled
}

#[cfg(automation)]
fn mouse_move(window: &mut Window, position: Point<Pixels>, pressed_button: Option<MouseButton>, modifiers: Modifiers, cx: &mut App) {
    set_modifiers(window, modifiers, cx);
    window.dispatch_event(PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button, modifiers }), cx);
}

#[cfg(automation)]
fn mouse_down(window: &mut Window, position: Point<Pixels>, button: MouseButton, modifiers: Modifiers, click_count: usize, cx: &mut App) {
    window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent { button, position, modifiers, click_count, first_mouse: false }), cx);
}

#[cfg(automation)]
fn mouse_up(window: &mut Window, position: Point<Pixels>, button: MouseButton, modifiers: Modifiers, click_count: usize, cx: &mut App) {
    window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent { button, position, modifiers, click_count }), cx);
}

/// `(x, y)` as a window position, checked against the window's size.
#[cfg(automation)]
fn position(handle: AnyWindowHandle, cx: &mut AsyncApp, x: f32, y: f32) -> Result<Point<Pixels>, String> {
    let size = with_window(handle, cx, |window, _| window.viewport_size())?;
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    if !(0.0..width).contains(&x) || !(0.0..height).contains(&y) {
        return Err(format!("({x}, {y}) is outside the window ({width}x{height})"));
    }
    Ok(point(px(x), px(y)))
}

/// Run `command` (anything but `wait`, `screenshot` and `quit`'s answer) on
/// the UI thread.
#[cfg(automation)]
async fn run(command: Command, handle: AnyWindowHandle, cx: &mut AsyncApp) -> Result<Value, String> {
    match command {
        Command::Key { keys } => {
            let os = cx.update(|cx| cx.platform_info().os);
            let mut handled = Vec::new();
            let mut settled = true;
            for keystroke in protocol::parse_keys(&keys, os)? {
                handled.push(with_window(handle, cx, |window, cx| press(window, keystroke, cx))?);
                settled &= settle(handle, cx).await;
            }
            Ok(json!({ "handled": handled, "settled": settled }))
        }
        Command::Type { text } => {
            let mut typed = 0;
            let mut settled = true;
            for keystroke in text.chars().filter_map(protocol::char_keystroke) {
                // Enter and Tab may move focus: let the window catch up.
                let moves_focus = matches!(keystroke.key.as_str(), "enter" | "tab");
                with_window(handle, cx, |window, cx| press(window, keystroke, cx))?;
                typed += 1;
                if moves_focus {
                    settled &= settle(handle, cx).await;
                }
            }
            settled &= settle(handle, cx).await;
            Ok(json!({ "typed": typed, "settled": settled }))
        }
        Command::Click { x, y, button, count, modifiers } => {
            let modifiers = protocol::parse_modifiers(&modifiers)?;
            let position = position(handle, cx, x, y)?;
            let button = button.to_gpui();
            with_window(handle, cx, |window, cx| mouse_move(window, position, None, modifiers, cx))?;
            // Hover can reveal what is clicked: draw before pressing.
            let mut settled = settle(handle, cx).await;
            for click_count in 1..=count.max(1) {
                with_window(handle, cx, |window, cx| {
                    mouse_down(window, position, button, modifiers, click_count, cx);
                    mouse_up(window, position, button, modifiers, click_count, cx);
                })?;
                settled &= settle(handle, cx).await;
            }
            with_window(handle, cx, |window, cx| set_modifiers(window, Modifiers::none(), cx))?;
            Ok(json!({ "settled": settled }))
        }
        Command::Move { x, y, modifiers } => {
            let modifiers = protocol::parse_modifiers(&modifiers)?;
            let position = position(handle, cx, x, y)?;
            with_window(handle, cx, |window, cx| mouse_move(window, position, None, modifiers, cx))?;
            Ok(json!({ "settled": settle(handle, cx).await }))
        }
        Command::Drag { from, to, steps, button, modifiers, hold } => {
            let modifiers = protocol::parse_modifiers(&modifiers)?;
            let (from_x, from_y) = from.xy();
            let (to_x, to_y) = to.xy();
            let start = position(handle, cx, from_x, from_y)?;
            let end = position(handle, cx, to_x, to_y)?;
            let button = button.to_gpui();
            with_window(handle, cx, |window, cx| mouse_move(window, start, None, modifiers, cx))?;
            let mut settled = settle(handle, cx).await;
            with_window(handle, cx, |window, cx| mouse_down(window, start, button, modifiers, 1, cx))?;
            settled &= settle(handle, cx).await;
            let steps = steps.max(1);
            for step in 1..=steps {
                let t = step as f32 / steps as f32;
                let at = point(px(from_x + (to_x - from_x) * t), px(from_y + (to_y - from_y) * t));
                with_window(handle, cx, |window, cx| mouse_move(window, at, Some(button), modifiers, cx))?;
                settled &= settle(handle, cx).await;
            }
            if hold {
                return Ok(json!({ "settled": settled }));
            }
            with_window(handle, cx, |window, cx| {
                mouse_up(window, end, button, modifiers, 1, cx);
                set_modifiers(window, Modifiers::none(), cx);
            })?;
            settled &= settle(handle, cx).await;
            Ok(json!({ "settled": settled }))
        }
        Command::Release { x, y, button } => {
            let position = position(handle, cx, x, y)?;
            with_window(handle, cx, |window, cx| {
                mouse_up(window, position, button.to_gpui(), Modifiers::none(), 1, cx);
                set_modifiers(window, Modifiers::none(), cx);
            })?;
            Ok(json!({ "settled": settle(handle, cx).await }))
        }
        Command::Scroll { x, y, dx, dy, modifiers } => {
            let modifiers = protocol::parse_modifiers(&modifiers)?;
            let position = position(handle, cx, x, y)?;
            with_window(handle, cx, |window, cx| mouse_move(window, position, None, modifiers, cx))?;
            let mut settled = settle(handle, cx).await;
            with_window(handle, cx, |window, cx| {
                // A wheel turned toward the user (down) reports negative lines.
                let delta = ScrollDelta::Lines(point(-dx, -dy));
                window.dispatch_event(PlatformInput::Scroll(ScrollEvent { position, delta, modifiers, ..Default::default() }), cx);
                set_modifiers(window, Modifiers::none(), cx);
            })?;
            settled &= settle(handle, cx).await;
            Ok(json!({ "settled": settled }))
        }
        Command::Drop { x, y, paths } => {
            let position = position(handle, cx, x, y)?;
            let paths: Vec<PathBuf> = paths.into_iter().map(|path| std::path::absolute(&path).unwrap_or(path)).collect();
            with_window(handle, cx, |window, cx| {
                let paths = ExternalPaths(paths.into());
                window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Entered { position, paths }), cx);
                window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Pending { position }), cx);
            })?;
            let mut settled = settle(handle, cx).await;
            with_window(handle, cx, |window, cx| {
                window.dispatch_event(PlatformInput::FileDrop(FileDropEvent::Submit { position }), cx);
            })?;
            settled &= settle(handle, cx).await;
            Ok(json!({ "settled": settled }))
        }
        Command::Action { name, data } => {
            let action = cx.update(|cx| cx.build_action(&name, data)).map_err(|error| error.to_string())?;
            let available = with_window(handle, cx, |window, cx| {
                let available = window.is_action_available(action.as_ref(), cx);
                window.dispatch_action(action, cx);
                available
            })?;
            Ok(json!({ "available": available, "settled": settle(handle, cx).await }))
        }
        Command::State => with_window(handle, cx, |window, cx| state(window, cx)),
        Command::Stats => Ok(cx.update(|cx| stats(handle, cx))),
        Command::Active { active } => {
            with_window(handle, cx, |window, cx| window.set_active_status(active, cx))?;
            Ok(json!({ "settled": settle(handle, cx).await }))
        }
        Command::Resize { width, height } => {
            if !(width >= 1. && height >= 1.) {
                return Err(format!("{width} x {height} is not a window size"));
            }
            with_window(handle, cx, |window, _| window.resize(size(px(width), px(height))))?;
            let settled = settle(handle, cx).await;
            let shown = with_window(handle, cx, |window, _| window.viewport_size())?;
            Ok(json!({
                "settled": settled,
                "width": f32::from(shown.width),
                "height": f32::from(shown.height),
            }))
        }
        Command::Panic => cx.update(|_| panic!("automation: a forced test panic")),
        Command::Quit => {
            cx.update(|cx| cx.quit());
            Ok(Value::Null)
        }
        Command::Wait { .. } | Command::Screenshot { .. } | Command::Record { .. } | Command::RecordStop => {
            Err("handled off the UI thread".into())
        }
    }
}

#[cfg(automation)]
fn bounds_json(bounds: Bounds<Pixels>) -> Value {
    json!({
        "x": f32::from(bounds.origin.x),
        "y": f32::from(bounds.origin.y),
        "width": f32::from(bounds.size.width),
        "height": f32::from(bounds.size.height),
    })
}

/// Counters for `stats`. Reading them invalidates nothing, so a script can
/// tell whether dove draws while nothing happens (`input_events` standing
/// still: nobody moved the mouse over the window either). `draw_us` and
/// `present_us` summarise how long the frames since the previous `stats`
/// took on the UI thread, so two queries bracket an interaction, and
/// `frame_sources` says what asked for those frames.
#[cfg(automation)]
fn stats(main: AnyWindowHandle, cx: &mut App) -> Value {
    let windows: Vec<Value> = cx
        .windows()
        .into_iter()
        .filter_map(|handle| {
            handle
                .update(cx, |_, window, _| {
                    let (draws, presents) = window.take_frame_times();
                    let sources: Vec<Value> = take_frame_sources(handle.window_id())
                        .into_iter()
                        .map(|source| {
                            json!({
                                "what": source.what,
                                "at": format!("{}:{}", source.at.file(), source.at.line()),
                                "count": source.count,
                            })
                        })
                        .collect();
                    json!({
                        "main": handle == main,
                        "active": window.is_window_active(),
                        "frames_drawn": window.frames_drawn(),
                        "frames_presented": window.frames_presented(),
                        "input_events": window.input_events(),
                        "draw_us": percentiles(draws),
                        "present_us": percentiles(presents),
                        "frame_sources": sources,
                    })
                })
                .ok()
        })
        .collect();
    json!({ "entities": cx.entity_count(), "windows": windows })
}

/// How many durations there are, and their median, 95th percentile and
/// longest, in microseconds.
#[cfg(automation)]
fn percentiles(mut times: Vec<u32>) -> Value {
    times.sort_unstable();
    let at = |fraction: f64| match times.len() {
        0 => 0,
        n => times[(((n - 1) as f64) * fraction).round() as usize],
    };
    json!({ "n": times.len(), "p50": at(0.5), "p95": at(0.95), "max": times.last().copied().unwrap_or(0) })
}

/// The window, focus, panes, overlays and recent log, for `state`.
#[cfg(automation)]
fn state(window: &Window, cx: &App) -> Value {
    let shown_workspace = crate::projects::window_workspace(window, cx)
        .or_else(|| cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()));
    let (this, front) = (window.window_handle(), crate::projects::front_window(cx));
    // The project windows, by the number a request's `window` names them.
    let windows: Vec<Value> = crate::projects::shown_roots(cx)
        .into_iter()
        .enumerate()
        .map(|(ix, (handle, root))| json!({ "window": ix, "project": root, "front": Some(handle) == front, "this": handle == this }))
        .collect();
    let viewport = window.viewport_size();
    let mouse = window.mouse_position();
    let panes: Vec<Value> = AgentStore::read_global(cx)
        .capture_target()
        .panes(window.window_handle().window_id())
        .into_iter()
        .map(|(title, bounds)| {
            let mut pane = bounds_json(bounds);
            pane["title"] = Value::String(title);
            pane
        })
        .collect();
    json!({
        "window": {
            "width": f32::from(viewport.width),
            "height": f32::from(viewport.height),
            "scale": window.scale_factor(),
            "active": window.is_window_active(),
            "screen_bounds": bounds_json(window.bounds()),
        },
        "mouse": { "x": f32::from(mouse.x), "y": f32::from(mouse.y) },
        "focus": {
            "focused": window.focused(cx).is_some(),
            // Outermost first: the focused element's key contexts.
            "contexts": window.context_stack().iter().map(|context| format!("{context:?}")).collect::<Vec<_>>(),
        },
        // The shown view of the window's shown project: "code", "git",
        // "flow", "profiler" or "orchestration" (crate::views).
        "view": shown_workspace.as_ref().map(|workspace| workspace.read(cx).view().name()),
        "workspace": shown_workspace.as_ref().map(|workspace| workspace.read(cx).automation_state(cx)),
        // The shown project's open binaries (each with its load, format
        // and place) and the active one (crate::binary).
        "binary": shown_workspace.as_ref().map(|workspace| workspace.read(cx).binary_session().read(cx).automation_state()),
        // What Dove learned of them: the agents' changes waiting for
        // you, kept counts, bookmarks, the notes file (crate::binary::learn).
        "binary_learn": shown_workspace.as_ref().and_then(|workspace| {
            crate::binary::learn::existing(workspace.read(cx).binary_session(), cx).map(|learn| learn.read(cx).automation_state())
        }),
        "windows": windows,
        "panes": panes,
        // The confirmation card open over the window, if any (title,
        // detail, buttons with their bounds), or the agents' close
        // question (with its choices too): answer it with `click` or `key`.
        "confirm": match crate::chrome::confirm::automation_state(window, cx) {
            Value::Null => crate::projects::automation_confirm(window, cx).unwrap_or(Value::Null),
            card => card,
        },
        // Every agent session (headless ones too) with the Flock flow it
        // runs and its run's state (crate::agents).
        "agents": crate::agents::automation_state(cx),
        // The language servers (language, status, program), the install
        // bars shown (text, buttons with their bounds) and the installs
        // running or failed (crate::lsp).
        "language_servers": crate::lsp::automation_state(cx),
        "log": log_lines(),
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn reduced_motion_is_forced_only_under_automation() {
        let one = Some(std::ffi::OsStr::new("1"));
        assert!(reduces_motion(one, one));
        assert!(!reduces_motion(None, one), "not for a user's dove");
        assert!(!reduces_motion(one, None));
        assert!(!reduces_motion(one, Some(std::ffi::OsStr::new("0"))));
    }

    #[cfg(automation)]
    #[test]
    fn a_black_capture_names_this_system() {
        assert_eq!(super::black_capture().contains("Windows"), cfg!(windows));
    }

    /// #299: every request goes to the same project window, the one in
    /// front unless one is named by its number.
    #[cfg(automation)]
    #[test]
    fn requests_go_to_the_project_window_in_front_or_the_one_named() {
        // Windows 10 (automation started with it) and 20, 20 in front.
        let windows = [10, 20];
        assert_eq!(project_window(Target::Main, Some(20), 10, &windows), Ok(20), "the one in front, not the first");
        assert_eq!(project_window(Target::Main, None, 10, &windows), Ok(10), "none in front: the first one");
        assert_eq!(project_window(Target::Main, Some(30), 10, &[20]), Ok(20), "closed ones are skipped");
        assert_eq!(project_window(Target::Project(0), Some(20), 10, &windows), Ok(10));
        assert_eq!(project_window(Target::Project(1), None, 10, &windows), Ok(20));
        assert_eq!(
            project_window(Target::Project(2), None, 10, &windows),
            Err("there is no project window 2: 2 are open (0 to 1)".to_owned())
        );
    }
}
