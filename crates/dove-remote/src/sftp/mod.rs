//! Browsing and editing files on SSH hosts over SFTP.
//!
//! One connection per `~/.ssh/config` alias, kept in the global [`pool`].
//! The UI calls in from its own thread with short timeouts, so the pool runs
//! everything on a small tokio runtime of its own and the public API blocks
//! for at most the given timeout. A timed-out call keeps running in the
//! background: the connection it was waiting for is ready for the next call.
//!
//! Connections go straight to the host with russh when the config allows it,
//! else (or when that fails) through the system OpenSSH as `ssh -s <alias>
//! sftp`, which handles jump hosts, proxy commands and Tailscale SSH.

mod connect;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use connect::Connection;

/// How a connection reaches its host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// russh over a direct TCP connection.
    Direct,
    /// A `ssh -s <alias> sftp` child of the system OpenSSH.
    OpenSsh,
}

/// A file or directory on a host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: String,
    /// Directories and symlinks to directories.
    pub is_dir: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Where the connection to one host stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnState {
    Idle,
    Connecting,
    Ready { transport: Transport, home: String },
    /// The last attempt failed, with a message for the user.
    Failed(String),
}

/// The connections to SSH hosts, by alias.
pub struct SftpPool {
    runtime: tokio::runtime::Runtime,
    shared: Arc<Shared>,
}

/// Opens a connection to an alias; replaced in tests to skip `~/.ssh`.
type Connector = Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<Connection, String>> + Send>> + Send + Sync>;

/// What the pool's tasks share with it.
struct Shared {
    runtime: tokio::runtime::Handle,
    hosts: Mutex<HashMap<String, Arc<Slot>>>,
    connect: Connector,
}

/// One alias's connection.
struct Slot {
    alias: String,
    state: Mutex<SlotState>,
}

struct SlotState {
    phase: Phase,
    /// Bumped by every connection attempt and disconnect, so an attempt that
    /// finishes after being superseded leaves the state alone.
    generation: u64,
}

/// The result of a connection attempt, `None` while it runs.
type Attempt = Option<Result<Arc<Connection>, String>>;

enum Phase {
    Idle,
    Connecting(watch::Receiver<Attempt>),
    Ready(Arc<Connection>),
    Failed(String),
}

/// Why an operation failed: the file system said no, or the connection is
/// gone (worth reconnecting and trying once more).
enum OpError {
    Fs(io::Error),
    Lost(String),
}

/// The global pool, created on first use.
pub fn pool() -> &'static SftpPool {
    static POOL: LazyLock<SftpPool> =
        LazyLock::new(|| SftpPool::with_connector(Box::new(|alias| Box::pin(connect::connect_alias(alias)))));
    &POOL
}

impl SftpPool {
    fn with_connector(connect: Connector) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("dove-sftp")
            .enable_all()
            .build()
            .expect("the SFTP runtime starts");
        let shared =
            Arc::new(Shared { runtime: runtime.handle().clone(), hosts: Mutex::new(HashMap::new()), connect });
        Self { runtime, shared }
    }

    /// Start connecting to `alias` unless a connection is up or on its way.
    pub fn connect(&self, alias: &str) {
        let slot = self.shared.slot(alias);
        let mut state = lock(&slot.state);
        let usable = match &state.phase {
            Phase::Connecting(_) => true,
            Phase::Ready(connection) => connection.is_alive(),
            Phase::Idle | Phase::Failed(_) => false,
        };
        if !usable {
            self.shared.start_connect(&slot, &mut state);
        }
    }

    pub fn state(&self, alias: &str) -> ConnState {
        let Some(slot) = lock(&self.shared.hosts).get(alias).cloned() else {
            return ConnState::Idle;
        };
        let state = lock(&slot.state);
        match &state.phase {
            Phase::Idle => ConnState::Idle,
            Phase::Connecting(_) => ConnState::Connecting,
            // A dropped connection is replaced by the next operation.
            Phase::Ready(connection) if !connection.is_alive() => ConnState::Idle,
            Phase::Ready(connection) => {
                ConnState::Ready { transport: connection.transport, home: connection.home.clone() }
            }
            Phase::Failed(message) => ConnState::Failed(message.clone()),
        }
    }

    /// The user's home directory on the host, canonical.
    pub fn home(&self, alias: &str, timeout: Duration) -> io::Result<String> {
        self.run(alias, timeout, |connection| async move { Ok(connection.home.clone()) })
    }

    /// The entries of the directory at `path`, directories first, then by
    /// name; without `.` and `..`.
    pub fn read_dir(&self, alias: &str, path: &str, timeout: Duration) -> io::Result<Vec<RemoteEntry>> {
        let path = path.to_string();
        self.run(alias, timeout, move |connection| read_dir(connection, path.clone()))
    }

    /// The file or directory at `path`, following symlinks.
    pub fn metadata(&self, alias: &str, path: &str, timeout: Duration) -> io::Result<RemoteEntry> {
        let path = path.to_string();
        self.run(alias, timeout, move |connection| {
            let path = path.clone();
            async move {
                let attrs = connection.sftp.metadata(path.as_str()).await.map_err(|error| op_error(&path, error))?;
                Ok(entry(file_name(&path), &attrs))
            }
        })
    }

    /// The whole file at `path`.
    pub fn read(&self, alias: &str, path: &str, timeout: Duration) -> io::Result<Vec<u8>> {
        let path = path.to_string();
        self.run(alias, timeout, move |connection| {
            let path = path.clone();
            async move { connection.sftp.read(path.as_str()).await.map_err(|error| op_error(&path, error)) }
        })
    }

    /// Replace the file at `path` with `bytes`, creating it if needed.
    ///
    /// Written in place (truncated, not replaced by a renamed temp file) so
    /// the file keeps its permissions, owner and hard links.
    pub fn write(&self, alias: &str, path: &str, bytes: Vec<u8>, timeout: Duration) -> io::Result<()> {
        let path = path.to_string();
        let bytes = Arc::new(bytes);
        self.run(alias, timeout, move |connection| write(connection, path.clone(), bytes.clone()))
    }

    /// Close the connection to `alias`, or abandon the attempt under way.
    pub fn disconnect(&self, alias: &str) {
        let Some(slot) = lock(&self.shared.hosts).get(alias).cloned() else {
            return;
        };
        let mut state = lock(&slot.state);
        state.generation += 1;
        if let Phase::Ready(connection) = std::mem::replace(&mut state.phase, Phase::Idle) {
            self.runtime.spawn(async move { connection.close().await });
        }
    }

    /// Run `op` on the connection to `alias` (connecting first if needed),
    /// waiting at most `timeout`. A connection found dead is replaced, and
    /// the op tried once more.
    fn run<T, F, Fut>(&self, alias: &str, timeout: Duration, op: F) -> io::Result<T>
    where
        T: Send + 'static,
        F: Fn(Arc<Connection>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T, OpError>> + Send,
    {
        // Start connecting here rather than in the task, so `state` says
        // Connecting as soon as this returns, even on a timeout.
        self.connect(alias);
        let shared = self.shared.clone();
        let alias = alias.to_string();
        let (sender, receiver) = sync_channel(1);
        let task_alias = alias.clone();
        self.runtime.spawn(async move {
            let result = async {
                let connection = shared.connection(&task_alias).await?;
                match op(connection.clone()).await {
                    Err(OpError::Lost(message)) => {
                        log::info!("sftp: connection to {task_alias} lost ({message}); reconnecting");
                        shared.forget(&task_alias, &connection);
                        let connection = shared.connection(&task_alias).await?;
                        op(connection).await.map_err(|error| match error {
                            OpError::Fs(error) => error,
                            OpError::Lost(message) => io::Error::new(
                                io::ErrorKind::ConnectionAborted,
                                format!("lost the connection to {task_alias}: {message}"),
                            ),
                        })
                    }
                    Err(OpError::Fs(error)) => Err(error),
                    Ok(value) => Ok(value),
                }
            }
            .await;
            // The caller may have timed out and gone.
            let _ = sender.send(result);
        });
        match receiver.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, format!("{alias} didn't answer within {timeout:?}")))
            }
            Err(RecvTimeoutError::Disconnected) => Err(io::Error::other(format!("the SFTP task for {alias} stopped"))),
        }
    }
}

impl Shared {
    fn slot(&self, alias: &str) -> Arc<Slot> {
        lock(&self.hosts)
            .entry(alias.to_string())
            .or_insert_with(|| {
                Arc::new(Slot {
                    alias: alias.to_string(),
                    state: Mutex::new(SlotState { phase: Phase::Idle, generation: 0 }),
                })
            })
            .clone()
    }

    /// Start a connection attempt for `slot`, whose state the caller holds.
    fn start_connect(self: &Arc<Self>, slot: &Arc<Slot>, state: &mut SlotState) -> watch::Receiver<Attempt> {
        state.generation += 1;
        let generation = state.generation;
        let (sender, receiver) = watch::channel(None);
        state.phase = Phase::Connecting(receiver.clone());
        let attempt = (self.connect)(slot.alias.clone());
        let slot = slot.clone();
        self.runtime.spawn(async move {
            let result = attempt.await.map(Arc::new);
            let current = {
                let mut state = lock(&slot.state);
                let current = state.generation == generation;
                if current {
                    state.phase = match &result {
                        Ok(connection) => Phase::Ready(connection.clone()),
                        Err(message) => {
                            log::warn!("sftp: can't connect to {}: {message}", slot.alias);
                            Phase::Failed(message.clone())
                        }
                    };
                }
                current
            };
            let result = match result {
                Ok(connection) if !current => {
                    connection.close().await;
                    Err(format!("disconnected from {}", slot.alias))
                }
                result => result,
            };
            let _ = sender.send(Some(result));
        });
        receiver
    }

    /// The live connection to `alias`, connecting (or joining the attempt
    /// under way) if there is none.
    async fn connection(self: &Arc<Self>, alias: &str) -> io::Result<Arc<Connection>> {
        let slot = self.slot(alias);
        let mut attempt = {
            let mut state = lock(&slot.state);
            match &state.phase {
                Phase::Ready(connection) if connection.is_alive() => return Ok(connection.clone()),
                Phase::Connecting(attempt) => attempt.clone(),
                Phase::Ready(_) | Phase::Idle | Phase::Failed(_) => self.start_connect(&slot, &mut state),
            }
        };
        let result = attempt
            .wait_for(Option::is_some)
            .await
            .map(|result| result.clone())
            .map_err(|_| io::Error::new(io::ErrorKind::NotConnected, format!("the connection to {alias} was abandoned")))?;
        match result {
            Some(Ok(connection)) => Ok(connection),
            Some(Err(message)) => Err(io::Error::new(io::ErrorKind::NotConnected, message)),
            None => unreachable!("wait_for returns a finished attempt"),
        }
    }

    /// Drop `connection` from its slot if it is still the current one, so
    /// the next operation reconnects.
    fn forget(&self, alias: &str, connection: &Arc<Connection>) {
        let slot = self.slot(alias);
        let mut state = lock(&slot.state);
        if matches!(&state.phase, Phase::Ready(current) if Arc::ptr_eq(current, connection)) {
            state.phase = Phase::Idle;
        }
    }
}

async fn read_dir(connection: Arc<Connection>, path: String) -> Result<Vec<RemoteEntry>, OpError> {
    let listing = connection.sftp.read_dir(path.as_str()).await.map_err(|error| op_error(&path, error))?;
    let mut entries = Vec::new();
    // Listings report symlinks as such; stat them (all at once) to tell
    // links to directories from links to files.
    let mut links = tokio::task::JoinSet::new();
    for item in listing {
        let name = item.file_name();
        let attrs = item.metadata();
        if attrs.is_symlink() {
            let connection = connection.clone();
            let target = join(&path, &name);
            links.spawn(async move {
                let target = connection.sftp.metadata(target).await;
                // A dangling link is listed as the link itself.
                (name, target.unwrap_or(attrs))
            });
        } else {
            entries.push(entry(name, &attrs));
        }
    }
    while let Some(link) = links.join_next().await {
        let (name, attrs) = link.map_err(|error| OpError::Fs(io::Error::other(error)))?;
        entries.push(entry(name, &attrs));
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    Ok(entries)
}

async fn write(connection: Arc<Connection>, path: String, bytes: Arc<Vec<u8>>) -> Result<(), OpError> {
    let mut file = connection
        .sftp
        .open_with_flags(path.as_str(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE)
        .await
        .map_err(|error| op_error(&path, error))?;
    let written = async {
        file.write_all(&bytes).await?;
        file.close().await
    }
    .await;
    written.map_err(|error| {
        if connection.is_alive() {
            OpError::Fs(io::Error::new(error.kind(), format!("{path}: {error}")))
        } else {
            OpError::Lost(error.to_string())
        }
    })
}

/// Sort an SFTP error into a file system answer or a lost connection.
fn op_error(path: &str, error: SftpError) -> OpError {
    match error {
        SftpError::Status(status) => {
            let kind = match status.status_code {
                StatusCode::NoSuchFile => io::ErrorKind::NotFound,
                StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied,
                StatusCode::OpUnsupported => io::ErrorKind::Unsupported,
                _ => io::ErrorKind::Other,
            };
            let message = if status.error_message.is_empty() {
                status.status_code.to_string()
            } else {
                status.error_message
            };
            OpError::Fs(io::Error::new(kind, format!("{path}: {message}")))
        }
        SftpError::Limited(_) | SftpError::UnexpectedPacket => {
            OpError::Fs(io::Error::other(format!("{path}: {error}")))
        }
        SftpError::IO(_) | SftpError::Timeout | SftpError::UnexpectedBehavior(_) => OpError::Lost(error.to_string()),
    }
}

fn entry(name: String, attrs: &FileAttributes) -> RemoteEntry {
    RemoteEntry {
        name,
        is_dir: attrs.is_dir(),
        len: attrs.size.unwrap_or(0),
        modified: attrs.mtime.map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds.into())),
    }
}

/// The last component of a remote path (`/` for the root).
fn file_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rsplit_once('/') {
        Some((_, name)) => name.to_string(),
        None if trimmed.is_empty() && path.starts_with('/') => "/".to_string(),
        None => trimmed.to_string(),
    }
}

/// `name` inside the remote directory `dir`.
fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Lock, ignoring poisoning: the guarded states stay consistent between
/// statements, and a panicked UI call shouldn't take SFTP down for good.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
