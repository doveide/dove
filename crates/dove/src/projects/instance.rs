//! One dove per user, as VS Code does: a launch while dove runs hands its
//! folder (or a bare "show yourself") to the running instance over a named
//! pipe (a Unix socket off Windows) and exits; the running one opens the
//! folder as a project, or shows it when it is open, and comes to the front.
//!
//! `--new-instance` (implied by `DOVE_AUTOMATION=1`, which the automation
//! harness and agents' test runs set) skips the hand-off: that instance
//! opens only the folder it was given and never saves its projects over the
//! main instance's.

use std::{
    ffi::OsString,
    io::{BufRead as _, BufReader, Write as _},
    path::{Path, PathBuf},
    time::Duration,
};

use gpui_kit::*;

/// How long a launch waits for the running instance to say it took over.
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// What the command line asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub help: bool,
    pub version: bool,
    pub new_instance: bool,
    /// The folder argument as given (resolved by the caller).
    pub folder: Option<PathBuf>,
    /// `--cwd=DIR`: the directory the launch came from. The elevated relaunch
    /// and the `dove` command's background start pass it on, since those
    /// processes start elsewhere.
    pub cwd: Option<PathBuf>,
    /// `--foreground`: run in the terminal it was started from instead of
    /// leaving it (see `crate::cli`).
    pub foreground: bool,
}

/// Read the command line (without the program name).
pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Args {
    let mut parsed = Args::default();
    for arg in args {
        match arg.to_str() {
            Some("-h" | "--help") => parsed.help = true,
            Some("-V" | "--version") => parsed.version = true,
            Some("--new-instance") => parsed.new_instance = true,
            Some("--foreground") => parsed.foreground = true,
            Some(flag) if flag.starts_with("--cwd=") => parsed.cwd = Some(PathBuf::from(&flag["--cwd=".len()..])),
            _ if parsed.folder.is_none() => parsed.folder = Some(PathBuf::from(arg)),
            _ => {}
        }
    }
    parsed
}

/// The arguments that start dove again as this launch asked: the same flags
/// and (resolved) folder, plus where the launch came from (`cwd`, unless it
/// was itself relaunched). For the elevated relaunch on Windows and the
/// `dove` command's background start (`crate::cli`).
pub fn relaunch_args(args: &Args, cwd: &Path) -> Vec<OsString> {
    let mut out = Vec::new();
    if args.new_instance {
        out.push(OsString::from("--new-instance"));
    }
    let mut cwd_flag = OsString::from("--cwd=");
    cwd_flag.push(args.cwd.as_deref().unwrap_or(cwd));
    out.push(cwd_flag);
    if let Some(folder) = &args.folder {
        out.push(folder.as_os_str().to_owned());
    }
    out
}

/// How this launch runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Hand `folder` (or a bare launch) to a running dove; be the one dove
    /// (restoring the open projects) when none runs.
    Shared { folder: Option<PathBuf> },
    /// An instance of its own: only `folder` (else the current directory),
    /// nothing restored, its projects not saved over the main instance's.
    Isolated { folder: Option<PathBuf> },
}

/// Decide how to launch: `--new-instance`, or `DOVE_AUTOMATION=1`
/// (`automation`), keeps to itself.
pub fn decide(args: &Args, automation: bool) -> Launch {
    let folder = args.folder.clone();
    if args.new_instance || automation {
        Launch::Isolated { folder }
    } else {
        Launch::Shared { folder }
    }
}

/// What one launch asks the running instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Open (or show) this folder as a project.
    Open(PathBuf),
    /// Come to the front.
    Show,
}

impl Request {
    /// One line on the pipe: `open\t<path>` or `show`.
    pub fn encode(&self) -> String {
        match self {
            Request::Open(path) => format!("open\t{}\n", path.to_string_lossy()),
            Request::Show => "show\n".into(),
        }
    }

    pub fn decode(line: &str) -> Option<Self> {
        let line = line.trim_end_matches(['\r', '\n']);
        match line.split_once('\t') {
            Some(("open", path)) if !path.is_empty() => Some(Request::Open(PathBuf::from(path))),
            None if line == "show" => Some(Request::Show),
            _ => None,
        }
    }
}

/// The user's instance endpoint.
#[cfg(windows)]
fn endpoint() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let user: String = user.chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_').collect();
    format!(r"\\.\pipe\dove-instance-{user}")
}

#[cfg(not(windows))]
fn endpoint() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let user = std::env::var("USER").unwrap_or_default();
    dir.join(format!("dove-instance-{user}.sock"))
}

/// Hand `request` to the running instance. True when one took it (this
/// launch should exit); false when none runs.
pub fn hand_off(request: &Request) -> bool {
    let Some(stream) = connect() else {
        return false;
    };
    let line = request.encode();
    let (done, wait) = std::sync::mpsc::channel();
    // The instance answers once its window took the request; never hang a
    // launch on a stuck instance.
    let _ = std::thread::Builder::new().name("dove-hand-off".into()).spawn(move || {
        let mut stream = stream;
        let sent = stream.write_all(line.as_bytes()).and_then(|()| stream.flush()).is_ok();
        let mut ack = String::new();
        let _ = BufReader::new(&mut stream).read_line(&mut ack);
        let _ = done.send(sent);
    });
    // Delivered unless writing failed; a slow answer still counts.
    wait.recv_timeout(ACK_TIMEOUT).unwrap_or(true)
}

#[cfg(windows)]
type Stream = std::fs::File;
#[cfg(not(windows))]
type Stream = std::os::unix::net::UnixStream;

#[cfg(windows)]
fn connect() -> Option<Stream> {
    /// Every instance of the pipe is serving another launch.
    const ERROR_PIPE_BUSY: i32 = 231;
    let name = endpoint();
    for _ in 0..40 {
        match std::fs::OpenOptions::new().read(true).write(true).open(&name) {
            Ok(file) => return Some(file),
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return None,
        }
    }
    None
}

#[cfg(not(windows))]
fn connect() -> Option<Stream> {
    std::os::unix::net::UnixStream::connect(endpoint()).ok()
}

/// Serve the instance endpoint: each request opens its folder in (or shows)
/// a dove window and brings it to the front; with no window open (macOS
/// keeps dove running), `reopen` opens one on the request's folder. Call
/// once, in the main instance, after its window opened.
pub fn serve(cx: &mut App, reopen: impl Fn(Option<PathBuf>, &mut App) + 'static) {
    let (requests, incoming) = smol::channel::unbounded::<(Request, Stream)>();
    let spawned = std::thread::Builder::new()
        .name("dove-instance".into())
        .spawn(move || listen(&requests));
    if let Err(err) = spawned {
        log::warn!("can't serve other dove launches: {err}");
        return;
    }
    cx.spawn(async move |cx| {
        while let Ok((request, mut stream)) = incoming.recv().await {
            cx.update(|cx| {
                if !take(request.clone(), cx) {
                    let folder = match request {
                        Request::Open(path) => Some(path),
                        Request::Show => None,
                    };
                    reopen(folder, cx);
                }
            });
            let _ = stream.write_all(b"ok\n");
        }
    })
    .detach();
}

/// Open the request's folder in the first dove window and bring it up.
/// False when no dove window is open.
fn take(request: Request, cx: &mut App) -> bool {
    for window in super::project_windows(cx) {
        let request = request.clone();
        let taken = window.update(cx, |_, window, cx| {
            if let Request::Open(path) = request {
                super::open_project(path, window, cx);
            }
            window.activate_window();
        });
        if taken.is_ok() {
            // Above the terminal the launch came from, not only above
            // dove's other windows.
            cx.activate(true);
            return true;
        }
    }
    false
}

/// Read one request per connection; a fresh pipe instance is up before a
/// connection is handled, so launches never find the name missing.
#[cfg(windows)]
fn listen(requests: &smol::channel::Sender<(Request, Stream)>) {
    let name = endpoint();
    let mut first = true;
    loop {
        match crate::automation::pipe::accept(&name, first) {
            Ok(file) => {
                first = false;
                let requests = requests.clone();
                let _ = std::thread::Builder::new()
                    .name("dove-instance-client".into())
                    .spawn(move || read_request(file, &requests));
            }
            Err(err) => {
                // Another dove owns the name (two launched at once): this
                // one runs on its own.
                log::warn!("dove instance pipe {name}: {err}");
                if first {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(not(windows))]
fn listen(requests: &smol::channel::Sender<(Request, Stream)>) {
    let path = endpoint();
    // A socket left by a dove that crashed: nobody answers on it.
    if std::os::unix::net::UnixStream::connect(&path).is_err() {
        let _ = std::fs::remove_file(&path);
    }
    let listener = match std::os::unix::net::UnixListener::bind(&path) {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!("dove instance socket {}: {err}", path.display());
            return;
        }
    };
    for stream in listener.incoming().flatten() {
        let requests = requests.clone();
        let _ = std::thread::Builder::new()
            .name("dove-instance-client".into())
            .spawn(move || read_request(stream, &requests));
    }
}

fn read_request(stream: Stream, requests: &smol::channel::Sender<(Request, Stream)>) {
    let mut line = String::new();
    if BufReader::new(&stream).read_line(&mut line).is_err() {
        return;
    }
    if let Some(request) = Request::decode(&line) {
        let _ = requests.send_blocking((request, stream));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn args(list: &[&str]) -> Args {
        parse_args(list.iter().map(OsString::from))
    }

    #[test]
    fn the_command_line_parses() {
        assert_eq!(args(&[]), Args::default());
        let parsed = args(&["--new-instance", r"C:\code\kestrel"]);
        assert!(parsed.new_instance);
        assert_eq!(parsed.folder, Some(PathBuf::from(r"C:\code\kestrel")));
        let parsed = args(&["kestrel", "--new-instance", "other"]);
        assert_eq!(parsed.folder, Some(PathBuf::from("kestrel")));
        assert!(parsed.new_instance);
        assert!(args(&["-h"]).help);
        let parsed = args(&["--foreground", "--cwd=/code", "kestrel"]);
        assert!(parsed.foreground);
        assert_eq!(parsed.cwd, Some(PathBuf::from("/code")));
        assert_eq!(parsed.folder, Some(PathBuf::from("kestrel")));
        assert!(args(&["--version"]).version);
    }

    #[test]
    fn launches_share_the_running_dove_unless_kept_apart() {
        let folder = Some(PathBuf::from("/code/kestrel"));
        assert_eq!(
            decide(&args(&["/code/kestrel"]), false),
            Launch::Shared { folder: folder.clone() }
        );
        assert_eq!(decide(&args(&[]), false), Launch::Shared { folder: None });
        assert_eq!(
            decide(&args(&["--new-instance", "/code/kestrel"]), false),
            Launch::Isolated { folder: folder.clone() }
        );
        // The automation harness implies --new-instance.
        assert_eq!(decide(&args(&["/code/kestrel"]), true), Launch::Isolated { folder });
        assert_eq!(decide(&args(&[]), true), Launch::Isolated { folder: None });
    }

    #[test]
    fn requests_round_trip_as_lines() {
        for request in [Request::Open(PathBuf::from(r"C:\code\my project")), Request::Show] {
            let line = request.encode();
            assert!(line.ends_with('\n') && line.matches('\n').count() == 1);
            assert_eq!(Request::decode(&line), Some(request));
        }
        assert_eq!(Request::decode("open\t\n"), None);
        assert_eq!(Request::decode("format c:\n"), None);
        assert_eq!(Request::decode("show\r\n"), Some(Request::Show));
    }
}
