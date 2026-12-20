//! The daemon's side: a loopback listener, a thread per connection, and the
//! session table.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rand::RngCore;

use super::protocol::{
    ClientMsg, ErrorCode, Frame, PROTOCOL_VERSION, ServerMsg, SessionInfo, SpawnSpec, parse_control, read_frame, write_control,
};
use super::pty::{Session, Slot};
use super::{IO_TIMEOUT, StateFile, build_of, lock, now_ms, remove_state, write_state};

/// How often the idle monitor looks.
const IDLE_TICK: Duration = Duration::from_secs(1);

/// How long a detached, silent session may stay alive without any attached
/// client before the daemon reaps it so orphaned shells cannot accumulate
/// across restarts, crashes, or project switches.
const DETACHED_SESSION_TTL: Duration = Duration::from_secs(30 * 60);

struct Server {
    token: String,
    /// The build this daemon serves: its state dir's name.
    build: String,
    pid: u32,
    started_ms: u64,
    port: u16,
    sessions: Mutex<BTreeMap<u64, Arc<Session>>>,
    next_session: AtomicU64,
    next_conn: AtomicU64,
    /// Every open connection, so a shutdown can close them.
    conns: Mutex<HashMap<u64, TcpStream>>,
    stopping: AtomicBool,
}

/// A running daemon server. [`run`](super::run) is this plus waiting for the
/// idle timeout; tests start one in-process.
pub struct ServerHandle {
    server: Arc<Server>,
    accept: JoinHandle<()>,
    monitor: JoinHandle<()>,
    /// Dropping it stops the idle monitor.
    monitor_stop: mpsc::Sender<()>,
    state_dir: PathBuf,
}

impl ServerHandle {
    /// Binds 127.0.0.1 on a free port, writes the state file into
    /// `state_dir` and serves on background threads.
    pub fn start(state_dir: &Path) -> io::Result<ServerHandle> {
        Self::start_with(state_dir, super::IDLE_TIMEOUT)
    }

    /// Like [`Self::start`], with a custom idle timeout before exiting.
    pub fn start_with_idle(state_dir: &Path, idle_timeout: Duration) -> io::Result<ServerHandle> {
        Self::start_with(state_dir, idle_timeout)
    }

    pub(crate) fn start_with(state_dir: &Path, idle_timeout: Duration) -> io::Result<ServerHandle> {
        Self::start_with_timeouts(state_dir, idle_timeout, DETACHED_SESSION_TTL)
    }

    pub(crate) fn start_with_timeouts(state_dir: &Path, idle_timeout: Duration, detached_ttl: Duration) -> io::Result<ServerHandle> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let mut token = [0u8; 32];
        rand::rng().fill_bytes(&mut token);
        let token: String = token.iter().map(|b| format!("{b:02x}")).collect();
        let server = Arc::new(Server {
            token: token.clone(),
            build: build_of(state_dir),
            pid: std::process::id(),
            started_ms: now_ms(),
            port,
            sessions: Mutex::new(BTreeMap::new()),
            // Ids stay unique across daemon restarts (start ms × 1000, still
            // exact as a JSON number), so a layout saved against a daemon
            // that's gone can't reattach to an unrelated block of the next.
            next_session: AtomicU64::new(now_ms().saturating_mul(1000).max(1)),
            next_conn: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
            stopping: AtomicBool::new(false),
        });
        write_state(
            state_dir,
            &StateFile {
                port,
                token,
                pid: server.pid,
                version: PROTOCOL_VERSION,
                started_ms: server.started_ms,
                elevated: Some(dove_os::process::is_elevated()),
            },
        )?;
        let spawned = (|| {
            let for_accept = server.clone();
            let accept = thread::Builder::new().name("dove-daemon-accept".into()).spawn(move || for_accept.accept_loop(listener))?;
            let (monitor_stop, stop_rx) = mpsc::channel();
            let for_monitor = server.clone();
            let monitor = thread::Builder::new()
                .name("dove-daemon-idle".into())
                .spawn(move || for_monitor.idle_monitor(stop_rx, idle_timeout, detached_ttl));
            match monitor {
                Ok(monitor) => Ok((accept, monitor, monitor_stop)),
                Err(err) => {
                    server.stop();
                    let _ = accept.join();
                    Err(err)
                }
            }
        })();
        match spawned {
            Ok((accept, monitor, monitor_stop)) => {
                Ok(ServerHandle { server, accept, monitor, monitor_stop, state_dir: state_dir.to_path_buf() })
            }
            Err(err) => {
                remove_state(state_dir, &server.token);
                Err(err)
            }
        }
    }

    /// Stops serving, kills every session and removes the state file.
    pub fn shutdown(self) {
        self.server.stop();
        self.finish();
    }

    /// Blocks until the server stops on its own idle timeout, then tears down.
    pub fn wait_for_idle(self) {
        self.finish();
    }

    /// Blocks until the server stops (on idle, or after [`Self::shutdown`]
    /// called `stop`), then tears down.
    pub(crate) fn finish(self) {
        let _ = self.accept.join();
        drop(self.monitor_stop);
        let _ = self.monitor.join();
        let sessions = std::mem::take(&mut *lock(&self.server.sessions));
        for session in sessions.values() {
            session.kill();
        }
        for conn in lock(&self.server.conns).values() {
            let _ = conn.shutdown(Shutdown::Both);
        }
        remove_state(&self.state_dir, &self.server.token);
    }
}

impl Server {
    /// Idempotent; wakes the accept loop with a connection of its own.
    fn stop(&self) {
        if !self.stopping.swap(true, Ordering::SeqCst) {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
            let _ = TcpStream::connect_timeout(&addr, IO_TIMEOUT);
        }
    }

    fn accept_loop(self: Arc<Self>, listener: TcpListener) {
        for incoming in listener.incoming() {
            if self.stopping.load(Ordering::SeqCst) {
                break;
            }
            match incoming {
                Ok(stream) => {
                    let server = self.clone();
                    if let Err(err) = thread::Builder::new().name("dove-daemon-conn".into()).spawn(move || server.serve(stream)) {
                        log::warn!("daemon: can't start a connection thread: {err}");
                    }
                }
                Err(err) => {
                    // Out of handles, mostly; don't spin on it.
                    log::warn!("daemon: accept failed: {err}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    /// Reaps detached sessions that have been both unattached and silent for
    /// `detached_ttl`, then stops the daemon once it has had no running shell
    /// (sessions whose program exited don't count) and no connections for
    /// `timeout`.
    fn idle_monitor(&self, stop: mpsc::Receiver<()>, timeout: Duration, detached_ttl: Duration) {
        let mut idle_since: Option<Instant> = None;
        while let Err(mpsc::RecvTimeoutError::Timeout) = stop.recv_timeout(IDLE_TICK) {
            let abandoned: Vec<Arc<Session>> = {
                let mut sessions = lock(&self.sessions);
                let stale_ids: Vec<u64> = sessions
                    .iter()
                    .filter(|(_, session)| !session.exited() && session.is_abandoned(detached_ttl))
                    .map(|(&id, _)| id)
                    .collect();
                stale_ids.into_iter().filter_map(|id| sessions.remove(&id)).collect()
            };
            for session in abandoned {
                log::info!("daemon: reaping abandoned detached session {} after {:?}", session.id, detached_ttl);
                session.kill();
            }

            let idle = lock(&self.sessions).values().all(|session| session.exited()) && lock(&self.conns).is_empty();
            if !idle {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= timeout {
                log::info!("daemon: idle for {timeout:?}, exiting");
                self.stop();
                return;
            }
        }
    }

    fn serve(&self, stream: TcpStream) {
        let conn_id = self.next_conn.fetch_add(1, Ordering::Relaxed);
        match stream.try_clone() {
            Ok(clone) => {
                lock(&self.conns).insert(conn_id, clone);
            }
            Err(_) => return,
        }
        self.serve_conn(conn_id, stream);
        lock(&self.conns).remove(&conn_id);
    }

    fn serve_conn(&self, conn_id: u64, stream: TcpStream) {
        if self.stopping.load(Ordering::SeqCst) {
            return;
        }
        let _ = stream.set_nodelay(true);
        // A stalled client gets dropped rather than wedging a PTY reader.
        if stream.set_write_timeout(Some(IO_TIMEOUT)).is_err() || stream.set_read_timeout(Some(IO_TIMEOUT)).is_err() {
            return;
        }
        let reply = match read_frame(&mut &stream) {
            Ok(Some(Frame::Control(json))) => match parse_control::<ClientMsg>(&json) {
                Ok(ClientMsg::Hello { token, version, build }) => {
                    if !token_eq(&token, &self.token) {
                        Err(ServerMsg::error(ErrorCode::PermissionDenied, "dove daemon: bad token"))
                    } else if version != PROTOCOL_VERSION {
                        Err(ServerMsg::error(
                            ErrorCode::Unsupported,
                            format!("the dove daemon speaks protocol v{PROTOCOL_VERSION}, this dove speaks v{version}"),
                        ))
                    } else if build != self.build {
                        // Another build may have another idea of the wire
                        // format; it starts (or finds) its own daemon.
                        Err(ServerMsg::error(
                            ErrorCode::Unsupported,
                            format!("this dove daemon serves build {:?}, not {build:?}", self.build),
                        ))
                    } else {
                        Ok(ServerMsg::HelloOk {
                            pid: self.pid,
                            started_ms: self.started_ms,
                            version: PROTOCOL_VERSION,
                            build: self.build.clone(),
                        })
                    }
                }
                _ => Err(ServerMsg::error(ErrorCode::InvalidInput, "dove daemon: expected hello")),
            },
            _ => return,
        };
        match reply {
            Ok(ok) => {
                if write_control(&mut &stream, &ok).is_err() {
                    return;
                }
            }
            Err(err) => {
                let _ = write_control(&mut &stream, &err);
                return;
            }
        }
        if stream.set_read_timeout(None).is_err() {
            return;
        }
        loop {
            let msg = match read_frame(&mut &stream) {
                Ok(Some(Frame::Control(json))) => parse_control::<ClientMsg>(&json),
                Ok(Some(Frame::Data(_))) => Err(io::Error::other("input before attach")),
                Ok(None) | Err(_) => return,
            };
            let reply = match msg {
                Ok(ClientMsg::List) => ServerMsg::Sessions(self.list()),
                Ok(ClientMsg::Create(spec)) => match self.create(&spec) {
                    Ok(id) => ServerMsg::Created { id },
                    Err(err) => ServerMsg::error(ErrorCode::Other, format!("{}: {err:#}", spec.program)),
                },
                Ok(ClientMsg::Kill { id }) => match lock(&self.sessions).remove(&id) {
                    Some(session) => {
                        session.kill();
                        ServerMsg::Done
                    }
                    None => no_session(id),
                },
                Ok(ClientMsg::Attach { id, cols, rows }) => {
                    let session = lock(&self.sessions).get(&id).cloned();
                    match session {
                        Some(session) => return self.serve_attachment(conn_id, stream, &session, cols, rows),
                        None => no_session(id),
                    }
                }
                Ok(ClientMsg::Hello { .. }) => ServerMsg::error(ErrorCode::InvalidInput, "already said hello"),
                Ok(ClientMsg::Resize { .. }) => ServerMsg::error(ErrorCode::InvalidInput, "not attached"),
                Err(err) => ServerMsg::error(ErrorCode::InvalidInput, err.to_string()),
            };
            if write_control(&mut &stream, &reply).is_err() {
                return;
            }
        }
    }

    /// The rest of an attach connection: input and resizes until the client
    /// closes it, the session is killed, or a newer attach steals it.
    fn serve_attachment(&self, conn_id: u64, stream: TcpStream, session: &Session, cols: u16, rows: u16) {
        let Ok(write_half) = stream.try_clone() else { return };
        let slot = Slot::new(conn_id, write_half);
        if session.attach(&slot, cols, rows).is_err() {
            return;
        }
        loop {
            match read_frame(&mut &stream) {
                Ok(Some(Frame::Data(bytes))) => {
                    // Fails once the child is gone; the client hears about
                    // that through `Exited`.
                    if let Err(err) = session.write_input(&bytes) {
                        log::debug!("daemon session {}: input dropped: {err}", session.id);
                    }
                }
                Ok(Some(Frame::Control(json))) => {
                    if let Ok(ClientMsg::Resize { cols, rows }) = parse_control(&json)
                        && let Err(err) = session.resize(cols, rows)
                    {
                        log::debug!("daemon session {}: resize failed: {err}", session.id);
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
        session.detach(slot.id);
    }

    fn list(&self) -> Vec<SessionInfo> {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).values().cloned().collect();
        sessions.iter().map(|s| s.info()).collect()
    }

    fn create(&self, spec: &SpawnSpec) -> anyhow::Result<u64> {
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let session = Session::spawn(id, spec)?;
        lock(&self.sessions).insert(id, session);
        Ok(id)
    }
}

fn no_session(id: u64) -> ServerMsg {
    ServerMsg::error(ErrorCode::NotFound, format!("no daemon session {id}"))
}

/// Compares without an early exit, so timing doesn't leak the token.
fn token_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
