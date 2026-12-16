//! dove's connection to its persistence daemon (`dove --daemon`), which owns
//! every terminal's PTY so blocks keep running, with their scrollback, while
//! the window is closed.
//!
//! Each build of dove has its own daemon, running from a copy of dove in the
//! build's daemon dir (so this exe stays free to be replaced); see
//! [`dove_remote::daemon::install`]. New blocks go to this build's daemon.
//! Blocks an older build's daemon still owns are reattached and closed
//! through that daemon (it speaks to its own build only, so each block
//! remembers its daemon's build), and that daemon exits once idle.
//!
//! The daemon is started (or found) on a background thread at launch;
//! terminals wait for it briefly and fall back to a PTY of their own when it
//! can't be reached. On Windows a dove running as administrator doesn't use
//! it at all ([`daemon::usable`]): its terminals end when it closes.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::{Condvar, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use dove_remote::daemon::{self, Attachment, Client, SessionInfo, SpawnSpec};

/// How long a terminal waits for the daemon to come up before running
/// without it.
const STARTUP_WAIT: Duration = Duration::from_secs(8);
/// After failing, how long before connecting is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(10);

enum Conn {
    Starting,
    Ready(Client),
    Failed { error: String, at: Instant },
}

struct Shared {
    conn: Mutex<Conn>,
    changed: Condvar,
    /// This build's daemon dir and the copy of dove it runs from.
    installed: Mutex<Option<daemon::Installed>>,
    /// Older builds' daemons already confirmed to have no live or attached
    /// sessions: an older build never creates new sessions, so skipping them
    /// stops repeated `list()` polls from reconnecting and resetting their idle
    /// timer.
    drained_others: Mutex<HashSet<String>>,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    conn: Mutex::new(Conn::Starting),
    changed: Condvar::new(),
    installed: Mutex::new(None),
    drained_others: Mutex::new(HashSet::new()),
});

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Find this build's daemon, starting it when none runs, on a background
/// thread.
pub fn start() {
    std::thread::Builder::new()
        .name("dove-daemon-connect".into())
        .spawn(|| {
            let result = connect();
            let mut conn = lock(&SHARED.conn);
            *conn = match result {
                Ok(client) => Conn::Ready(client),
                Err(err) => {
                    log::warn!("dove daemon unavailable, terminals end with the window: {err}");
                    Conn::Failed { error: err.to_string(), at: Instant::now() }
                }
            };
            SHARED.changed.notify_all();
        })
        .ok();
}

fn root() -> PathBuf {
    daemon::default_state_dir()
}

/// Install this build's daemon dir (once) and connect, starting the daemon
/// from its copy of dove when it isn't running.
fn connect() -> io::Result<Client> {
    // On Windows, a dove running as administrator keeps its terminals itself.
    daemon::usable()?;
    let installed = {
        let mut installed = lock(&SHARED.installed);
        match &*installed {
            Some(done) => done.clone(),
            None => {
                let done = daemon::install(&root(), &std::env::current_exe()?)?;
                *installed = Some(done.clone());
                done
            }
        }
    };
    Client::connect_or_spawn(&installed.dir, &installed.exe)
}

/// This build's id, the daemon new blocks go to.
pub fn build() -> Option<String> {
    lock(&SHARED.installed).as_ref().map(|installed| installed.build.clone())
}

/// What the switcher's footer says about the daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Starting,
    Running { pid: u32 },
    Unavailable(String),
}

pub fn status() -> Status {
    match &*lock(&SHARED.conn) {
        Conn::Starting => Status::Starting,
        Conn::Ready(client) => Status::Running { pid: client.daemon_info().pid },
        Conn::Failed { error, .. } => Status::Unavailable(error.clone()),
    }
}

/// Run `op` on this build's daemon, waiting for startup. A connection that
/// broke (the daemon was stopped or crashed) is replaced once, which starts
/// a new daemon; after a failure, connecting is retried now and then.
/// `None` when the daemon isn't available.
fn with_client<R>(mut op: impl FnMut(&mut Client) -> io::Result<R>) -> Option<io::Result<R>> {
    let guard = lock(&SHARED.conn);
    let (mut conn, _) = SHARED
        .changed
        .wait_timeout_while(guard, STARTUP_WAIT, |conn| matches!(conn, Conn::Starting))
        .unwrap_or_else(|poison| poison.into_inner());
    if let Conn::Failed { at, .. } = &*conn
        && at.elapsed() >= RETRY_AFTER
    {
        *conn = match connect() {
            Ok(client) => Conn::Ready(client),
            Err(err) => Conn::Failed { error: err.to_string(), at: Instant::now() },
        };
    }
    let Conn::Ready(client) = &mut *conn else {
        return None;
    };
    match op(client) {
        Err(err) if is_broken(&err) => match connect() {
            Ok(fresh) => {
                *conn = Conn::Ready(fresh);
                let Conn::Ready(client) = &mut *conn else { unreachable!() };
                Some(op(client))
            }
            Err(reconnect) => {
                log::warn!("dove daemon lost ({err}); restarting it failed: {reconnect}");
                *conn = Conn::Failed { error: reconnect.to_string(), at: Instant::now() };
                None
            }
        },
        result => Some(result),
    }
}

/// Errors that mean the daemon itself is gone, not that the request failed.
fn is_broken(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::NotConnected
            | io::ErrorKind::TimedOut
    )
}

/// Run `op` on the daemon of an older `build`, if it still runs, using a
/// short-lived control connection so we never pin an idle older daemon alive.
/// Never starts one: that build's sessions only exist while it does.
fn with_other<R>(build: &str, mut op: impl FnMut(&mut Client) -> io::Result<R>) -> io::Result<R> {
    daemon::usable()?;
    let mut client = Client::connect(&root().join(build))?;
    op(&mut client)
}

/// Whether `build` is another build than this one's.
fn is_other(build: Option<&str>) -> Option<&str> {
    let build = build?;
    (Some(build) != self::build().as_deref()).then_some(build)
}

/// Query every alive daemon under `root` other than `ours`, skipping builds
/// already recorded in `drained`. Each query uses a short-lived connection and
/// marks builds with no live or attached sessions as drained so they can
/// idle-exit. `drained` is snapshotted before the loop and updated under a
/// short lock afterwards so concurrent `list()` callers aren't blocked during
/// socket I/O.
fn list_other_daemons(root: &Path, ours: &str, drained: &Mutex<HashSet<String>>) -> Vec<(String, SessionInfo)> {
    let already_drained = lock(drained).clone();
    let mut newly_drained = Vec::new();
    let mut sessions = Vec::new();
    for dir in daemon::builds(root) {
        let Some(build) = dir.file_name().map(|name| name.to_string_lossy().into_owned()) else { continue };
        if build == ours || already_drained.contains(&build) || !daemon::daemon_alive(&dir) {
            continue;
        }
        match Client::connect(&dir).and_then(|mut client| client.list()) {
            Ok(listed) => {
                if listed.iter().all(|session| session.exit_code.is_some() && !session.attached) {
                    newly_drained.push(build.clone());
                }
                sessions.extend(listed.into_iter().map(|session| (build.clone(), session)));
            }
            Err(err) => log::debug!("daemon of build {build}: {err}"),
        }
    }
    if !newly_drained.is_empty() {
        lock(drained).extend(newly_drained);
    }
    sessions
}

/// Every running daemon's sessions, each with its daemon's build: this
/// build's, then older builds' still running.
pub fn list() -> Option<io::Result<Vec<(String, SessionInfo)>>> {
    let ours = build()?;
    let mut sessions: Vec<(String, SessionInfo)> = match with_client(|client| client.list())? {
        Ok(listed) => listed.into_iter().map(|session| (ours.clone(), session)).collect(),
        Err(err) => return Some(Err(err)),
    };
    if daemon::usable().is_ok() {
        sessions.extend(list_other_daemons(&root(), &ours, &SHARED.drained_others));
    }
    Some(Ok(sessions))
}

/// Start a session in this build's daemon: its build and id. `None` when
/// the daemon isn't available.
pub fn create(spec: &SpawnSpec) -> Option<io::Result<(String, u64)>> {
    let id = with_client(|client| client.create(spec))?;
    Some(id.map(|id| (build().unwrap_or_default(), id)))
}

/// Attach to session `id` of the daemon of `build` (this build's when
/// `None`).
pub fn attach(build: Option<&str>, id: u64, cols: u16, rows: u16) -> Option<io::Result<Attachment>> {
    match is_other(build) {
        Some(other) => Some(with_other(other, |client| client.attach(id, cols, rows))),
        None => with_client(|client| client.attach(id, cols, rows)),
    }
}

pub fn kill(build: Option<&str>, id: u64) -> Option<io::Result<()>> {
    match is_other(build) {
        Some(other) => Some(with_other(other, |client| client.kill(id))),
        None => with_client(|client| client.kill(id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpListener};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "dove-remote-daemon-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn exited_session_spec() -> SpawnSpec {
        let (program, args) = if cfg!(windows) { ("cmd.exe", vec!["/c", "exit 0"]) } else { ("sh", vec!["-c", "exit 0"]) };
        SpawnSpec {
            program: program.into(),
            args: args.into_iter().map(String::from).collect(),
            cwd: Some(std::env::temp_dir()),
            env: Vec::new(),
            cols: 80,
            rows: 24,
            host: "local".into(),
            group: "tests".into(),
            title: "exited".into(),
        }
    }

    #[test]
    fn listing_empty_older_daemon_does_not_pin_it_alive() {
        let root = TempDir::new("drain");
        let old_build = "0123456789abcdef";
        let current_build = "fedcba9876543210";
        let old_dir = root.0.join(old_build);

        let server = daemon::ServerHandle::start_with_idle(&old_dir, Duration::from_millis(200)).unwrap();
        let stopping = thread::spawn(move || server.wait_for_idle());
        let drained = Mutex::new(HashSet::new());

        // Repeatedly polling `list_other_daemons` (as the host switcher does)
        // must close its connection immediately and mark the empty older
        // daemon drained so its idle monitor can exit instead of staying
        // pinned alive indefinitely.
        let listed = list_other_daemons(&root.0, current_build, &drained);
        assert!(listed.is_empty());
        assert!(lock(&drained).contains(old_build));

        let deadline = Instant::now() + Duration::from_secs(5);
        while !stopping.is_finished() {
            assert!(Instant::now() < deadline, "older empty daemon stayed alive instead of idle-exiting");
            // Keep polling while waiting — must not reconnect and reset idle.
            assert!(list_other_daemons(&root.0, current_build, &drained).is_empty());
            thread::sleep(Duration::from_millis(50));
        }

        stopping.join().unwrap();
        assert!(!daemon::daemon_alive(&old_dir));
    }

    #[test]
    fn attached_exited_session_is_not_marked_drained_until_detached() {
        let root = TempDir::new("attached-exited");
        let old_build = "1122334455667788";
        let current_build = "8877665544332211";
        let old_dir = root.0.join(old_build);

        let server = daemon::ServerHandle::start_with_idle(&old_dir, Duration::from_millis(200)).unwrap();
        let stopping = thread::spawn(move || server.wait_for_idle());
        let drained = Mutex::new(HashSet::new());

        let attachment = {
            let mut client = Client::connect(&old_dir).unwrap();
            let id = client.create(&exited_session_spec()).unwrap();
            client.attach(id, 80, 24).unwrap()
        };

        // Wait for the child to exit while keeping the pane's attachment open.
        if attachment.info.exit_code.is_none() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for child process to exit");
                match attachment.events.recv_timeout(remaining) {
                    Ok(daemon::AttachEvent::Exited(_)) => break,
                    Ok(daemon::AttachEvent::Output(_)) => continue,
                    other => panic!("unexpected attach event while waiting for exit: {other:?}"),
                }
            }
        }

        // While attached to the exited session, listing must still report it
        // and must NOT mark the older build drained.
        let listed = list_other_daemons(&root.0, current_build, &drained);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, old_build);
        assert!(listed[0].1.exit_code.is_some());
        assert!(listed[0].1.attached);
        assert!(!lock(&drained).contains(old_build));

        // A subsequent poll must still return the attached exited session.
        let listed_again = list_other_daemons(&root.0, current_build, &drained);
        assert_eq!(listed_again.len(), 1);
        assert_eq!(listed_again[0].0, old_build);
        assert!(!lock(&drained).contains(old_build));

        // Detaching lets the older build drain and idle-exit.
        drop(attachment);

        let drain_deadline = Instant::now() + Duration::from_secs(5);
        while !lock(&drained).contains(old_build) {
            assert!(Instant::now() < drain_deadline, "detached exited daemon was not marked drained");
            let _ = list_other_daemons(&root.0, current_build, &drained);
            thread::sleep(Duration::from_millis(50));
        }

        let idle_deadline = Instant::now() + Duration::from_secs(5);
        while !stopping.is_finished() {
            assert!(Instant::now() < idle_deadline, "detached older daemon stayed alive instead of idle-exiting");
            assert!(list_other_daemons(&root.0, current_build, &drained).is_empty());
            thread::sleep(Duration::from_millis(50));
        }

        stopping.join().unwrap();
        assert!(!daemon::daemon_alive(&old_dir));
    }

    #[test]
    fn list_other_daemons_does_not_hold_drained_lock_during_io() {
        let root = TempDir::new("lock-during-io");
        let stalled_build = "aabbccddeeff0011";
        let current_build = "1100ffeeddccbbaa";
        let stalled_dir = root.0.join(stalled_build);
        std::fs::create_dir_all(&stalled_dir).unwrap();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = serde_json::json!({
            "port": port,
            "token": "00",
            "pid": std::process::id(),
            "version": daemon::PROTOCOL_VERSION,
            "started_ms": 0,
            "elevated": dove_os::process::is_elevated(),
        });
        std::fs::write(stalled_dir.join(format!("daemon-v{}.json", daemon::PROTOCOL_VERSION)), serde_json::to_vec(&state).unwrap())
            .unwrap();

        let drained = Arc::new(Mutex::new(HashSet::new()));
        let worker_root = root.0.clone();
        let worker_drained = Arc::clone(&drained);
        let worker = thread::spawn(move || list_other_daemons(&worker_root, current_build, &worker_drained));

        // Once the listener accepts the connection, `list_other_daemons` is
        // blocked inside `Client::connect` waiting for the Hello reply. The
        // `drained` mutex must remain unlocked during this I/O.
        let (stream, _) = listener.accept().unwrap();
        assert!(drained.try_lock().is_ok(), "drained mutex was held across daemon socket I/O");

        // Close the stalled peer so `Client::connect` fails immediately instead
        // of waiting for IO_TIMEOUT.
        drop(stream);
        assert!(worker.join().unwrap().is_empty());
        assert!(!lock(&drained).contains(stalled_build));
    }
}
