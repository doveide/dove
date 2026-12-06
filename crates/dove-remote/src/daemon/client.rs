//! dove's side: a control connection for list/create/kill, and one
//! connection per attachment.

use std::io;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::protocol::{
    ClientMsg, Frame, PROTOCOL_VERSION, ServerMsg, SessionInfo, SpawnSpec, parse_control, read_frame, write_control,
    write_data,
};
use super::{IO_TIMEOUT, build_of, lock, read_state, state_path};

/// How long `connect_or_spawn` waits for a fresh daemon.
const SPAWN_WAIT: Duration = Duration::from_secs(5);
const SPAWN_POLL: Duration = Duration::from_millis(50);
/// How long a control request may take (spawning a shell is the slow one).
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// The daemon a [`Client`] talks to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonInfo {
    pub pid: u32,
    /// Unix ms.
    pub started_ms: u64,
    pub version: u32,
    /// The dove build it serves (see [`super::install`]).
    pub build: String,
}

#[derive(Clone)]
struct Endpoint {
    port: u16,
    token: String,
    build: String,
}

impl Endpoint {
    fn load(state_dir: &Path) -> io::Result<Endpoint> {
        let state = read_state(state_dir).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no dove daemon running ({} is missing)", state_path(state_dir).display()),
                )
            } else {
                err
            }
        })?;
        // The file name carries the version, so this is a corrupt or
        // hand-edited file; connect_or_spawn replaces its daemon.
        if state.version != PROTOCOL_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{} names a daemon speaking protocol v{}; this dove speaks v{PROTOCOL_VERSION}",
                    state_path(state_dir).display(),
                    state.version
                ),
            ));
        }
        // A crashed daemon leaves its file behind. Checking the pid first
        // matters on Windows, where connecting to a closed loopback port
        // takes seconds of SYN retries instead of failing at once.
        if !process_alive(state.pid) {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("stale {} (pid {} is gone)", state_path(state_dir).display(), state.pid),
            ));
        }
        Ok(Endpoint { port: state.port, token: state.token, build: build_of(state_dir) })
    }

    /// A connection past the hello.
    fn open(&self) -> io::Result<(TcpStream, DaemonInfo)> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let stream = TcpStream::connect_timeout(&addr, IO_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        // A stale port reused by something else may never answer.
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        let hello = ClientMsg::Hello { token: self.token.clone(), version: PROTOCOL_VERSION, build: self.build.clone() };
        write_control(&mut &stream, &hello)?;
        let info = match read_reply(&stream)? {
            ServerMsg::HelloOk { pid, started_ms, version, build } => DaemonInfo { pid, started_ms, version, build },
            other => return Err(unexpected(&other)),
        };
        stream.set_read_timeout(Some(REPLY_TIMEOUT))?;
        Ok((stream, info))
    }
}

/// The reply to a request; daemon errors become `io::Error`s of the kind
/// the daemon chose.
fn read_reply(stream: &TcpStream) -> io::Result<ServerMsg> {
    match read_frame(&mut &*stream)? {
        Some(Frame::Control(json)) => match parse_control::<ServerMsg>(&json)? {
            ServerMsg::Error { code, message } => Err(code.into_io(message)),
            msg => Ok(msg),
        },
        Some(Frame::Data(_)) => Err(io::Error::new(io::ErrorKind::InvalidData, "dove daemon sent data, not a reply")),
        None => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the dove daemon closed the connection")),
    }
}

fn unexpected(msg: &ServerMsg) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unexpected reply from the dove daemon: {msg:?}"))
}

/// A control connection to the daemon.
pub struct Client {
    stream: TcpStream,
    endpoint: Endpoint,
    info: DaemonInfo,
}

impl Client {
    /// Connects to the daemon of this protocol version whose state file is
    /// in `state_dir`. Fails with `NotFound` when there's none,
    /// `ConnectionRefused` for a stale file, and `Unsupported` when the file
    /// names another protocol version.
    pub fn connect(state_dir: &Path) -> io::Result<Client> {
        let endpoint = Endpoint::load(state_dir)?;
        let (stream, info) = endpoint.open()?;
        Ok(Client { stream, endpoint, info })
    }

    /// [`Self::connect`], starting `exe --daemon` first if no daemon of this
    /// protocol version answers (daemons of other versions have their own
    /// state files and are left alone with their sessions).
    pub fn connect_or_spawn(state_dir: &Path, exe: &Path) -> io::Result<Client> {
        if let Ok(client) = Self::connect(state_dir) {
            return Ok(client);
        }
        let mut child = spawn_daemon(exe, state_dir)?;
        let deadline = Instant::now() + SPAWN_WAIT;
        loop {
            // Until the new daemon writes its state file this still sees
            // the missing or stale one.
            let err = match Self::connect(state_dir) {
                Ok(client) => return Ok(client),
                Err(err) => err,
            };
            // A clean exit means it found another daemon starting up; keep
            // polling for that one.
            if let Some(status) = child.try_wait()?
                && !status.success()
            {
                return Err(io::Error::other(format!("the dove daemon exited during startup ({status})")));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("the dove daemon didn't start within {SPAWN_WAIT:?}: {err}"),
                ));
            }
            thread::sleep(SPAWN_POLL);
        }
    }

    pub fn daemon_info(&self) -> &DaemonInfo {
        &self.info
    }

    pub fn list(&mut self) -> io::Result<Vec<SessionInfo>> {
        match self.request(&ClientMsg::List)? {
            ServerMsg::Sessions(sessions) => Ok(sessions),
            other => Err(unexpected(&other)),
        }
    }

    /// Spawns `spec` in a new daemon PTY. A failed spawn is an error with
    /// the OS's message.
    pub fn create(&mut self, spec: &SpawnSpec) -> io::Result<u64> {
        match self.request(&ClientMsg::Create(spec.clone()))? {
            ServerMsg::Created { id } => Ok(id),
            other => Err(unexpected(&other)),
        }
    }

    /// Kills the child and forgets the session and its scrollback.
    pub fn kill(&mut self, id: u64) -> io::Result<()> {
        match self.request(&ClientMsg::Kill { id })? {
            ServerMsg::Done => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    /// Attaches to session `id` over a new connection, stealing it from any
    /// other attachment, and resizes it to `cols` x `rows`.
    pub fn attach(&self, id: u64, cols: u16, rows: u16) -> io::Result<Attachment> {
        let (stream, _) = self.endpoint.open()?;
        write_control(&mut &stream, &ClientMsg::Attach { id, cols, rows })?;
        let ServerMsg::Attached { info, offline_ms, replay_len } = read_reply(&stream)? else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected reply to attach"));
        };
        // From here the daemon speaks when the PTY does.
        stream.set_read_timeout(None)?;
        let reader = stream.try_clone()?;
        let (tx, events) = mpsc::channel();
        thread::Builder::new().name(format!("dove-attach-{id}")).spawn(move || pump_events(&reader, &tx))?;
        Ok(Attachment {
            info: *info,
            offline: offline_ms.map(Duration::from_millis),
            replay_len: replay_len as usize,
            events,
            link: AttachLink { inner: Arc::new(LinkInner { stream, write: Mutex::new(()) }) },
        })
    }

    fn request(&mut self, msg: &ClientMsg) -> io::Result<ServerMsg> {
        write_control(&mut &self.stream, msg)?;
        read_reply(&self.stream)
    }
}

fn pump_events(stream: &TcpStream, tx: &Sender<AttachEvent>) {
    loop {
        let event = match read_frame(&mut &*stream) {
            Ok(Some(Frame::Data(bytes))) => AttachEvent::Output(bytes),
            Ok(Some(Frame::Control(json))) => match parse_control::<ServerMsg>(&json) {
                Ok(ServerMsg::Exited { code }) => AttachEvent::Exited(code),
                Ok(other) => {
                    log::debug!("dove daemon: ignoring {other:?} on an attachment");
                    continue;
                }
                Err(_) => break,
            },
            Ok(None) | Err(_) => break,
        };
        if tx.send(event).is_err() {
            return;
        }
    }
    let _ = tx.send(AttachEvent::Closed);
}

/// A live attachment to a daemon session.
pub struct Attachment {
    pub info: SessionInfo,
    /// How long the session went unattached before this attach; `None` if
    /// it was never attached (or was stolen from a live attachment).
    pub offline: Option<Duration>,
    /// Length of the scrollback replay, the first `Output` event when
    /// non-zero.
    pub replay_len: usize,
    pub events: Receiver<AttachEvent>,
    /// Dropping the last link (this one and its clones) detaches.
    pub link: AttachLink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachEvent {
    Output(Vec<u8>),
    Exited(i32),
    /// Stolen by a newer attach, killed, or the daemon is gone.
    Closed,
}

/// Input and resizes to an attached session.
#[derive(Clone)]
pub struct AttachLink {
    inner: Arc<LinkInner>,
}

struct LinkInner {
    stream: TcpStream,
    /// Keeps frames from clones on different threads whole.
    write: Mutex<()>,
}

impl Drop for LinkInner {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl AttachLink {
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let _guard = lock(&self.inner.write);
        write_data(&mut &self.inner.stream, bytes)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        let _guard = lock(&self.inner.write);
        write_control(&mut &self.inner.stream, &ClientMsg::Resize { cols, rows })
    }

    /// Ends the attachment now (the session keeps running); the events end
    /// with `Closed`.
    pub fn detach(&self) {
        let _ = self.inner.stream.shutdown(Shutdown::Both);
    }
}

/// Whether a state file's daemon pid is still running. A reused pid reads as
/// alive; the connect that follows sorts that out.
#[cfg(windows)]
pub(super) fn process_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
    use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: the handle is checked by `Result` and closed before returning.
    unsafe {
        let handle = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(handle) => handle,
            // Anything but "no such process" (say, access denied) means it exists.
            Err(err) => return err.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(handle);
        alive
    }
}

/// Elsewhere a refused loopback connect fails at once, so the connect is
/// the liveness check.
#[cfg(not(windows))]
pub(super) fn process_alive(_pid: u32) -> bool {
    true
}

/// `exe --daemon --daemon-dir <state_dir>`: the daemon serves the build
/// that dir is for.
fn daemon_command(exe: &Path, state_dir: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.arg("--daemon")
        .arg("--daemon-dir")
        .arg(state_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Sessions without a cwd start here, and on Windows a process's cwd
    // can't be deleted; dove's own cwd is neither stable nor neutral.
    if let Some(home) = dove_home::home_dir() {
        cmd.current_dir(home);
    }
    cmd
}

#[cfg(windows)]
fn spawn_daemon(exe: &Path, state_dir: &Path) -> io::Result<std::process::Child> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_DEFAULT_ERROR_MODE, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW,
        DETACHED_PROCESS,
    };
    // The default error mode, not dove's quiet one (dove-agent's
    // `hard_errors`): a program the user runs in a terminal that can't start
    // says so in Windows' own dialog, as in any other terminal.
    let flags =
        DETACHED_PROCESS.0 | CREATE_NEW_PROCESS_GROUP.0 | CREATE_NO_WINDOW.0 | CREATE_DEFAULT_ERROR_MODE.0;
    // Leaving dove's job (a terminal's or an IDE's) lets the daemon outlive
    // it; jobs that forbid breakaway fail the spawn, so retry inside.
    daemon_command(exe, state_dir)
        .creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB.0)
        .spawn()
        .or_else(|_| daemon_command(exe, state_dir).creation_flags(flags).spawn())
}

#[cfg(unix)]
fn spawn_daemon(exe: &Path, state_dir: &Path) -> io::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    // Out of dove's process group, so a Ctrl-C or hangup aimed at dove
    // doesn't reach it.
    daemon_command(exe, state_dir).process_group(0).spawn()
}
