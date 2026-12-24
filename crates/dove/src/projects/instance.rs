//! One dove per user, as VS Code does: a launch while dove runs hands its
//! folder (or a bare "show yourself") to the running instance over the
//! user's `dove-instance` endpoint (`dove_os::ipc`) and exits; the running one opens the
//! folder as a project, or shows it when it is open, and comes to the front.
//!
//! `--new-instance` (implied by `DOVE_AUTOMATION=1`, which the automation
//! harness and agents' test runs set) skips the hand-off: that instance
//! opens only the folder it was given and never saves its projects over the
//! main instance's.

use std::{
    ffi::OsString,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use dove_os::ipc::{Endpoint, Stream};

use gpui_kit::*;

/// How long a launch waits for the running instance to say it took over.
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Options for the `dove update` CLI subcommand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateCliArgs {
    pub help: bool,
    pub check: bool,
    pub force_release: bool,
    pub force_source: bool,
    pub source_dir: Option<PathBuf>,
    pub relaunch: bool,
}

/// What the command line asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    pub help: bool,
    pub version: bool,
    pub new_instance: bool,
    /// The folder argument as given (resolved by the caller).
    pub folder: Option<PathBuf>,
    /// `dove update [...]`: check for and install Dove updates from the CLI.
    pub update: Option<UpdateCliArgs>,
    /// `--cwd=DIR`: the directory the launch came from. The elevated relaunch
    /// and the `dove` command's background start pass it on, since those
    /// processes start elsewhere.
    pub cwd: Option<PathBuf>,
    /// `--foreground`: run in the terminal it was started from instead of
    /// leaving it (see `crate::cli`).
    pub foreground: bool,
    /// `--profile <name>`: isolated configuration, state, sessions, and
    /// credentials root under `profiles/<name>/`.
    pub profile: Option<String>,
    /// Repeatable `--config <file>` one-shot JSONC overlays (never persisted).
    pub configs: Vec<PathBuf>,
}

fn parse_update_args(iter: impl IntoIterator<Item = OsString>) -> Result<UpdateCliArgs, String> {
    let mut parsed = UpdateCliArgs::default();
    let mut iter = iter.into_iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("-h" | "--help") => parsed.help = true,
            Some("-c" | "--check") => parsed.check = true,
            Some("--release") => parsed.force_release = true,
            Some("--relaunch") => parsed.relaunch = true,
            Some("--source") => {
                parsed.force_source = true;
                if let Some(next) = iter.peek()
                    && !next.to_string_lossy().starts_with('-')
                {
                    let dir = iter.next().unwrap();
                    if dir.to_string_lossy().trim().is_empty() {
                        return Err("--source needs a directory path".to_owned());
                    }
                    parsed.source_dir = Some(PathBuf::from(dir));
                }
            }
            Some(flag) if flag.starts_with("--source=") => {
                let value = &flag["--source=".len()..];
                if value.trim().is_empty() {
                    return Err("--source needs a directory path".to_owned());
                }
                parsed.force_source = true;
                parsed.source_dir = Some(PathBuf::from(value));
            }
            _ => return Err(format!("unknown option for `dove update`: {}", arg.to_string_lossy())),
        }
    }
    if parsed.force_release && parsed.force_source {
        return Err("cannot combine --release and --source".to_owned());
    }
    Ok(parsed)
}

/// Read the command line (without the program name).
pub fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut parsed = Args::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("-h" | "--help") => parsed.help = true,
            Some("-V" | "--version") => parsed.version = true,
            Some("--new-instance") => parsed.new_instance = true,
            Some("--foreground") => parsed.foreground = true,
            Some("--profile") => {
                let name = iter.next().ok_or_else(|| "--profile needs a value".to_owned())?;
                parsed.profile = Some(name.to_string_lossy().into_owned());
            }
            Some(flag) if flag.starts_with("--profile=") => {
                let value = &flag["--profile=".len()..];
                if value.is_empty() {
                    return Err("--profile needs a value".to_owned());
                }
                parsed.profile = Some(value.to_owned());
            }
            Some("--config") => {
                let path = iter.next().ok_or_else(|| "--config needs a file path".to_owned())?;
                parsed.configs.push(PathBuf::from(path));
            }
            Some(flag) if flag.starts_with("--config=") => {
                let value = &flag["--config=".len()..];
                if value.is_empty() {
                    return Err("--config needs a file path".to_owned());
                }
                parsed.configs.push(PathBuf::from(value));
            }
            Some(flag) if flag.starts_with("--cwd=") => parsed.cwd = Some(PathBuf::from(&flag["--cwd=".len()..])),
            Some("update") if parsed.folder.is_none() => {
                parsed.update = Some(parse_update_args(iter)?);
                break;
            }
            _ if parsed.folder.is_none() => parsed.folder = Some(PathBuf::from(arg)),
            _ => {}
        }
    }
    Ok(parsed)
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
    if let Some(profile) = &args.profile {
        out.push(OsString::from(format!("--profile={profile}")));
    }
    for cfg in &args.configs {
        let mut flag = OsString::from("--config=");
        flag.push(cfg.as_os_str());
        out.push(flag);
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

/// Decide how to launch: `--new-instance`, `DOVE_AUTOMATION=1` (`automation`),
/// or `--config` overlays keep to themselves so one-shot overlays are never
/// dropped by IPC hand-off to an existing instance.
pub fn decide(args: &Args, automation: bool) -> Launch {
    let folder = args.folder.clone();
    if args.new_instance || automation || !args.configs.is_empty() { Launch::Isolated { folder } } else { Launch::Shared { folder } }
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

/// Short deterministic 16-hex-char token for a profile name so the Unix socket
/// path stays safely under `sockaddr_un.sun_path` (`104` bytes on macOS) even
/// for 64-character profile names.
fn profile_socket_token(profile: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in profile.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// The user's instance endpoint, scoped by active `--profile` so distinct
/// profiles can run side-by-side without handing off to one another.
fn endpoint() -> Endpoint {
    match dove_home::active_profile() {
        Some(profile) => Endpoint::for_user(&format!("dove-instance-p{}", profile_socket_token(&profile))),
        None => Endpoint::for_user("dove-instance"),
    }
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

/// Whether a main Dove instance is currently serving the instance endpoint.
pub fn is_running() -> bool {
    endpoint().connect(Duration::from_millis(150)).is_ok()
}

/// The running instance, when there is one. Every pipe instance serving
/// another launch: wait a second for one.
fn connect() -> Option<Stream> {
    endpoint().connect(Duration::from_secs(1)).ok()
}

/// Serve the instance endpoint: each request opens its folder in (or shows)
/// a dove window and brings it to the front; with no window open (macOS
/// keeps dove running), `reopen` opens one on the request's folder. Call
/// once, in the main instance, after its window opened.
pub fn serve(cx: &mut App, reopen: impl Fn(Option<PathBuf>, &mut App) + 'static) {
    let (requests, incoming) = smol::channel::unbounded::<(Request, Stream)>();
    let spawned = std::thread::Builder::new().name("dove-instance".into()).spawn(move || listen(&requests));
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

/// Open the request's folder in the window where it is open, else the
/// first dove window, and bring it up. False when no dove window is open.
fn take(request: Request, cx: &mut App) -> bool {
    let holder = match &request {
        Request::Open(path) => super::window_holding(path, cx),
        Request::Show => None,
    };
    for window in holder_first(super::project_windows(cx), holder) {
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

/// `windows` with `holder` (the one where the folder is open) first.
fn holder_first<W: PartialEq>(mut windows: Vec<W>, holder: Option<W>) -> Vec<W> {
    if let Some(ix) = holder.and_then(|holder| windows.iter().position(|window| *window == holder)) {
        let holder = windows.remove(ix);
        windows.insert(0, holder);
    }
    windows
}

/// Maximum bytes read for a single instance hand-off line.
const MAX_IPC_LINE: u64 = 1024 * 1024;
/// Maximum concurrent instance hand-off handler threads.
const MAX_IPC_CLIENTS: usize = 16;

/// Read one request per connection, each on a thread of its own.
fn listen(requests: &smol::channel::Sender<(Request, Stream)>) {
    let endpoint = endpoint();
    let mut listener = match endpoint.listen() {
        Ok(listener) => listener,
        Err(err) => {
            // Another dove owns the name (two launched at once): this one
            // runs on its own.
            log::warn!("dove instance endpoint {}: {err}", endpoint.path().display());
            return;
        }
    };
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        match listener.accept() {
            Ok(stream) => {
                if active.load(Ordering::Relaxed) >= MAX_IPC_CLIENTS {
                    log::warn!("dove instance endpoint: too many concurrent clients");
                    drop(stream);
                    continue;
                }
                let count = active.clone();
                count.fetch_add(1, Ordering::Relaxed);
                let requests = requests.clone();
                let spawned = std::thread::Builder::new().name("dove-instance-client".into()).spawn(move || {
                    struct Guard(Arc<AtomicUsize>);
                    impl Drop for Guard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::Relaxed);
                        }
                    }
                    let _guard = Guard(count);
                    read_request(stream, &requests);
                });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(err) => {
                log::warn!("dove instance endpoint {}: {err}", endpoint.path().display());
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }
}

fn read_request(stream: Stream, requests: &smol::channel::Sender<(Request, Stream)>) {
    let mut line = String::new();
    let Ok(read) = BufReader::new(&stream).take(MAX_IPC_LINE + 1).read_line(&mut line) else {
        return;
    };
    if read == 0 || read as u64 > MAX_IPC_LINE {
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
        parse_args(list.iter().map(OsString::from)).unwrap()
    }

    #[test]
    fn parses_update_subcommand_and_leaves_relative_update_folder_alone() {
        let parsed = args(&["update"]);
        assert_eq!(parsed.update, Some(UpdateCliArgs::default()));
        assert_eq!(parsed.folder, None);

        let parsed = args(&["update", "--check", "--release"]);
        assert_eq!(parsed.update, Some(UpdateCliArgs { check: true, force_release: true, ..UpdateCliArgs::default() }));

        let parsed = args(&["update", "--source", "/src/dove", "--relaunch"]);
        assert_eq!(
            parsed.update,
            Some(UpdateCliArgs {
                force_source: true,
                source_dir: Some(PathBuf::from("/src/dove")),
                relaunch: true,
                ..UpdateCliArgs::default()
            })
        );

        let parsed = args(&["update", "--source=/src/dove", "-c"]);
        assert_eq!(
            parsed.update,
            Some(UpdateCliArgs {
                check: true,
                force_source: true,
                source_dir: Some(PathBuf::from("/src/dove")),
                ..UpdateCliArgs::default()
            })
        );

        let parsed = args(&["update", "--source", "--check"]);
        assert_eq!(parsed.update, Some(UpdateCliArgs { check: true, force_source: true, source_dir: None, ..UpdateCliArgs::default() }));

        let parsed = args(&["update", "--help"]);
        assert_eq!(parsed.update, Some(UpdateCliArgs { help: true, ..UpdateCliArgs::default() }));

        // Explicit path `./update` opens the folder rather than invoking the subcommand.
        let parsed = args(&["./update"]);
        assert_eq!(parsed.update, None);
        assert_eq!(parsed.folder, Some(PathBuf::from("./update")));

        // Conflicting or unknown flags fail cleanly.
        assert!(parse_args(["update", "--release", "--source"].into_iter().map(OsString::from)).is_err());
        assert!(parse_args(["update", "--source="].into_iter().map(OsString::from)).is_err());
        assert!(parse_args(["update", "--bogus"].into_iter().map(OsString::from)).is_err());
    }

    #[test]
    fn missing_profile_or_config_value_is_an_error() {
        assert!(parse_args(["--profile"].into_iter().map(OsString::from)).is_err());
        assert!(parse_args(["--profile="].into_iter().map(OsString::from)).is_err());
        assert!(parse_args(["--config"].into_iter().map(OsString::from)).is_err());
        assert!(parse_args(["--config="].into_iter().map(OsString::from)).is_err());
    }

    #[test]
    fn config_overlay_forces_isolated_launch() {
        let folder = Some(PathBuf::from("/code/kestrel"));
        assert_eq!(decide(&args(&["--config", "./strict.jsonc", "/code/kestrel"]), false), Launch::Isolated { folder });
    }

    #[test]
    fn long_profile_socket_token_is_compact_and_deterministic() {
        let long = "a".repeat(64);
        let tok1 = profile_socket_token(&long);
        let tok2 = profile_socket_token(&long);
        assert_eq!(tok1, tok2);
        assert_eq!(tok1.len(), 16);
        assert_ne!(tok1, profile_socket_token("work"));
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
        assert_eq!(decide(&args(&["/code/kestrel"]), false), Launch::Shared { folder: folder.clone() });
        assert_eq!(decide(&args(&[]), false), Launch::Shared { folder: None });
        assert_eq!(decide(&args(&["--new-instance", "/code/kestrel"]), false), Launch::Isolated { folder: folder.clone() });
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

    #[test]
    fn a_folder_goes_to_the_window_where_it_is_open() {
        assert_eq!(holder_first(vec!["main", "second", "third"], Some("second")), ["second", "main", "third"]);
        assert_eq!(holder_first(vec!["main", "second"], None), ["main", "second"]);
        assert_eq!(holder_first(vec!["main", "second"], Some("closed")), ["main", "second"]);
    }
}
