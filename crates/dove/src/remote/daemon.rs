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
    collections::HashMap,
    io,
    path::PathBuf,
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
    /// Control connections to older builds' daemons, by build.
    others: Mutex<HashMap<String, Client>>,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    conn: Mutex::new(Conn::Starting),
    changed: Condvar::new(),
    installed: Mutex::new(None),
    others: Mutex::new(HashMap::new()),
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

/// Run `op` on the daemon of an older `build`, if it still runs. Never
/// starts one: that build's sessions only exist while it does.
fn with_other<R>(build: &str, mut op: impl FnMut(&mut Client) -> io::Result<R>) -> io::Result<R> {
    daemon::usable()?;
    let mut others = lock(&SHARED.others);
    if let Some(client) = others.get_mut(build) {
        match op(client) {
            Err(err) if is_broken(&err) => {
                others.remove(build);
            }
            result => return result,
        }
    }
    let mut client = Client::connect(&root().join(build))?;
    let result = op(&mut client);
    others.insert(build.to_string(), client);
    result
}

/// Whether `build` is another build than this one's.
fn is_other(build: Option<&str>) -> Option<&str> {
    let build = build?;
    (Some(build) != self::build().as_deref()).then_some(build)
}

/// Every running daemon's sessions, each with its daemon's build: this
/// build's, then older builds' still running.
pub fn list() -> Option<io::Result<Vec<(String, SessionInfo)>>> {
    let ours = build()?;
    let mut sessions: Vec<(String, SessionInfo)> = match with_client(|client| client.list())? {
        Ok(listed) => listed.into_iter().map(|session| (ours.clone(), session)).collect(),
        Err(err) => return Some(Err(err)),
    };
    for dir in daemon::builds(&root()) {
        let Some(build) = dir.file_name().map(|name| name.to_string_lossy().into_owned()) else { continue };
        if build == ours || !daemon::daemon_alive(&dir) {
            continue;
        }
        match with_other(&build, |client| client.list()) {
            Ok(listed) => sessions.extend(listed.into_iter().map(|session| (build.clone(), session))),
            Err(err) => log::debug!("daemon of build {build}: {err}"),
        }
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
