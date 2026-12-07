//! One supervised language-server process: started, handshaken, restarted
//! with backoff when it crashes, shut down when asked or dropped.

use std::{
    future::Future,
    io::{self, BufRead as _, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{Client, Event, ServerInfo};

/// How long the server may take to answer `initialize`.
const INIT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `shutdown`, `exit` and the process ending may take before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// How much of a stderr line is kept for a crash message.
const STDERR_TAIL: usize = 300;
/// Lines of a server's stderr kept for its log, oldest dropped first.
const LOG_LINES: usize = 2000;

/// What a server wrote to stderr, across its restarts: the last
/// [`LOG_LINES`] lines (its log, for "Show log"), and the last line of the
/// current run (for crash messages). Clones share it.
#[derive(Clone, Default)]
pub struct StderrLog(Arc<Mutex<LogLines>>);

#[derive(Default)]
struct LogLines {
    lines: std::collections::VecDeque<String>,
    /// The last line since the process started.
    run_tail: Option<String>,
}

impl StderrLog {
    fn lock(&self) -> MutexGuard<'_, LogLines> {
        self.0.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// A new process starts writing: its crash message starts empty.
    fn begin_run(&self) {
        self.lock().run_tail = None;
    }

    fn push(&self, line: &str) {
        let mut log = self.lock();
        if log.lines.len() == LOG_LINES {
            log.lines.pop_front();
        }
        log.lines.push_back(line.to_owned());
        log.run_tail = Some(line[..line.floor_char_boundary(STDERR_TAIL)].to_owned());
    }

    /// The lines kept, oldest first.
    pub fn lines(&self) -> Vec<String> {
        self.lock().lines.iter().cloned().collect()
    }

    /// The current run's last line.
    fn run_tail(&self) -> Option<String> {
        self.lock().run_tail.clone()
    }
}

/// How often a crashing server is restarted.
#[derive(Clone, Copy, Debug)]
pub struct Backoff {
    /// The wait before the first restart; it doubles with each one after.
    pub initial: Duration,
    pub max: Duration,
    /// Crashes in a row after which the server is left stopped.
    pub max_restarts: u32,
    /// A server that ran this long before crashing starts counting again.
    pub healthy_after: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(500),
            max: Duration::from_secs(30),
            max_restarts: 5,
            healthy_after: Duration::from_secs(60),
        }
    }
}

impl Backoff {
    /// The wait before restart number `attempt` (1-based).
    pub fn delay(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(20);
        self.initial.saturating_mul(1 << doublings).min(self.max)
    }
}

/// What to run, for which workspace.
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// How dove calls it: "clangd", "rust-analyzer".
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The workspace root, also the process's working directory.
    pub root: PathBuf,
    pub initialization_options: Option<Value>,
    /// The workspace configuration, given after every handshake
    /// ([`Client::configure`]).
    pub settings: Option<Value>,
    pub backoff: Backoff,
}

/// A started server's stdio.
pub struct Connection {
    /// The server's stdout.
    pub reader: Box<dyn Read + Send>,
    /// The server's stdin.
    pub writer: Box<dyn Write + Send>,
    /// The process, killed and reaped when the connection ends.
    pub child: Option<Child>,
    /// What the server writes to stderr: its log and the last line, for
    /// crash messages.
    pub stderr: Option<StderrLog>,
}

/// Starts the server, once per (re)start.
pub type Launcher = Box<dyn FnMut() -> io::Result<Connection> + Send>;

/// Run `program` with piped stdio and no console window. Its stderr is
/// logged at debug level and kept in a fresh [`StderrLog`].
pub fn spawn_process(name: &str, program: &Path, args: &[String], cwd: &Path) -> io::Result<Connection> {
    spawn_process_logged(name, program, args, cwd, StderrLog::default())
}

/// [`spawn_process`], its stderr added to `log` (kept across restarts).
pub fn spawn_process_logged(
    name: &str,
    program: &Path,
    args: &[String],
    cwd: &Path,
    log: StderrLog,
) -> io::Result<Connection> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if cwd.is_dir() {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn()?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("the server's stdio was not piped"));
    };
    log.begin_run();
    let log_lines = log.clone();
    let log_name = name.to_owned();
    thread::Builder::new()
        .name(format!("lsp-{name}-stderr"))
        .spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else {
                    break;
                };
                let line = line.trim_end();
                if line.is_empty() {
                    continue;
                }
                log::debug!("{log_name}: {line}");
                log_lines.push(line);
            }
        })?;
    Ok(Connection {
        reader: Box::new(stdout),
        writer: Box::new(stdin),
        child: Some(child),
        stderr: Some(log),
    })
}

/// Where a server is in its life.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    Starting,
    Running,
    /// Crashed; starts again after a wait.
    Restarting { attempt: u32 },
    /// Crashed too often; left stopped.
    Failed(String),
    /// Shut down on request.
    Stopped,
}

struct Slot {
    state: ServerState,
    client: Option<Client>,
    child: Option<Child>,
    stopping: bool,
    /// The running (or last) process's stderr.
    log: Option<StderrLog>,
}

struct Shared {
    name: String,
    slot: Mutex<Slot>,
    /// Signals state changes and wakes a backoff wait on shutdown.
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn set_state(&self, state: ServerState) {
        self.lock().state = state;
        self.changed.notify_all();
    }

    fn stopping(&self) -> bool {
        self.lock().stopping
    }

    /// Wait `delay`, or less if shutdown is asked for meanwhile.
    fn sleep(&self, delay: Duration) {
        let deadline = Instant::now() + delay;
        let mut slot = self.lock();
        while !slot.stopping {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            slot = self
                .changed
                .wait_timeout(slot, left)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
    }

    fn kill_child(&self) {
        if let Some(child) = self.lock().child.as_mut() {
            let _ = child.kill();
        }
    }

    /// Ask for shutdown: no more restarts, the server told to exit (and
    /// killed if it doesn't).
    fn stop(self: &Arc<Self>) {
        let client = {
            let mut slot = self.lock();
            if slot.stopping {
                return;
            }
            slot.stopping = true;
            slot.client.clone()
        };
        self.changed.notify_all();
        let shared = self.clone();
        let spawned = thread::Builder::new()
            .name(format!("lsp-{}-shutdown", self.name))
            .spawn(move || match client {
                Some(client) => shared.shut_down(&client),
                // Still starting: there is no one to ask.
                None => shared.kill_child(),
            });
        if spawned.is_err() {
            self.kill_child();
        }
    }

    /// `shutdown` and `exit`, then kill the process if it is still there.
    fn shut_down(&self, client: &Client) {
        let _ = smol::block_on(with_timeout(client.shutdown(), SHUTDOWN_GRACE));
        if !client.wait_closed(Some(SHUTDOWN_GRACE)) {
            log::debug!("{}: did not exit; killing it", self.name);
        }
        self.kill_child();
    }
}

/// Resolve `future`, or `None` after `timeout`.
async fn with_timeout<T>(future: impl Future<Output = T>, timeout: Duration) -> Option<T> {
    smol::future::or(async { Some(future.await) }, async {
        smol::Timer::after(timeout).await;
        None
    })
    .await
}

/// Drops the supervisor's last handle: shuts the server down.
struct Handle(Arc<Shared>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// A supervised language server. Clones share the server; dropping the
/// last one shuts it down.
#[derive(Clone)]
pub struct LanguageServer {
    handle: Arc<Handle>,
}

impl std::fmt::Debug for LanguageServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LanguageServer")
            .field("name", &self.name())
            .field("state", &self.state())
            .finish()
    }
}

impl LanguageServer {
    /// Start `config.program` and keep it running. Everything it reports
    /// comes on the returned channel.
    pub fn start(config: ServerConfig) -> io::Result<(Self, smol::channel::Receiver<Event>)> {
        let (name, program, args, root) =
            (config.name.clone(), config.program.clone(), config.args.clone(), config.root.clone());
        // One log across restarts: a crash's lines stay readable.
        let log = StderrLog::default();
        Self::start_with(config, Box::new(move || spawn_process_logged(&name, &program, &args, &root, log.clone())))
    }

    /// [`LanguageServer::start`] with a custom way of starting the server.
    pub fn start_with(
        config: ServerConfig,
        launcher: Launcher,
    ) -> io::Result<(Self, smol::channel::Receiver<Event>)> {
        let shared = Arc::new(Shared {
            name: config.name.clone(),
            slot: Mutex::new(Slot {
                state: ServerState::Starting,
                client: None,
                child: None,
                stopping: false,
                log: None,
            }),
            changed: Condvar::new(),
        });
        let (events, receiver) = smol::channel::unbounded();
        let supervisor = shared.clone();
        thread::Builder::new()
            .name(format!("lsp-{}", config.name))
            .spawn(move || supervise(&supervisor, config, launcher, events))?;
        Ok((
            Self {
                handle: Arc::new(Handle(shared)),
            },
            receiver,
        ))
    }

    pub fn name(&self) -> &str {
        &self.handle.0.name
    }

    pub fn state(&self) -> ServerState {
        self.handle.0.lock().state.clone()
    }

    /// What the server wrote to stderr, oldest line first (across
    /// restarts when started with [`LanguageServer::start`]).
    pub fn log(&self) -> Vec<String> {
        self.handle.0.lock().log.as_ref().map(StderrLog::lines).unwrap_or_default()
    }

    /// The connection while the server runs.
    pub fn client(&self) -> Option<Client> {
        let slot = self.handle.0.lock();
        slot.client.clone().filter(|_| slot.state == ServerState::Running)
    }

    /// What the running server said about itself.
    pub fn info(&self) -> Option<Arc<ServerInfo>> {
        self.client().and_then(|client| client.info())
    }

    /// Shut the server down for good.
    pub fn shutdown(&self) {
        self.handle.0.stop();
    }

    /// Block until the server is stopped or failed, or `timeout` passes.
    /// True when it has.
    pub fn wait_stopped(&self, timeout: Duration) -> bool {
        let shared = &self.handle.0;
        let deadline = Instant::now() + timeout;
        let mut slot = shared.lock();
        loop {
            if matches!(slot.state, ServerState::Stopped | ServerState::Failed(_)) {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            slot = shared
                .changed
                .wait_timeout(slot, left)
                .unwrap_or_else(|poison| poison.into_inner())
                .0;
        }
    }
}

fn supervise(shared: &Arc<Shared>, config: ServerConfig, mut launcher: Launcher, events: smol::channel::Sender<Event>) {
    let backoff = config.backoff;
    let mut attempt = 0;
    loop {
        if shared.stopping() {
            break;
        }
        let started = Instant::now();
        let reason = match run_once(shared, &config, &mut launcher, &events) {
            Ok(()) => break,
            Err(reason) => reason,
        };
        if shared.stopping() {
            break;
        }
        log::warn!("{}: {reason}", config.name);
        if started.elapsed() >= backoff.healthy_after {
            attempt = 0;
        }
        attempt += 1;
        if attempt > backoff.max_restarts {
            shared.set_state(ServerState::Failed(reason.clone()));
            let _ = events.try_send(Event::Failed(reason));
            return;
        }
        let restart_in = backoff.delay(attempt);
        shared.set_state(ServerState::Restarting { attempt });
        let _ = events.try_send(Event::Crashed {
            reason,
            attempt,
            restart_in,
        });
        shared.sleep(restart_in);
        if !shared.stopping() {
            shared.set_state(ServerState::Starting);
        }
    }
    shared.set_state(ServerState::Stopped);
    let _ = events.try_send(Event::Stopped);
}

/// Start the server once and serve it until it exits. `Ok` when it was
/// asked to stop, otherwise why it ended.
fn run_once(
    shared: &Arc<Shared>,
    config: &ServerConfig,
    launcher: &mut Launcher,
    events: &smol::channel::Sender<Event>,
) -> Result<(), String> {
    let connection = launcher().map_err(|err| format!("could not start {}: {err}", config.program.display()))?;
    let Connection {
        reader,
        writer,
        child,
        stderr,
    } = connection;
    let client = Client::new(config.name.clone(), reader, writer, events.clone());
    {
        let mut slot = shared.lock();
        slot.child = child;
        if stderr.is_some() {
            slot.log = stderr.clone();
        }
    }
    let ended = |what: String| -> String {
        let status = reap(shared);
        let tail = stderr.as_ref().and_then(StderrLog::run_tail);
        let mut reason = what;
        if let Some(status) = status {
            reason.push_str(&format!(" ({status})"));
        }
        if let Some(tail) = tail {
            reason.push_str(": ");
            reason.push_str(&tail);
        }
        reason
    };

    let init = client.initialize(&config.root, config.initialization_options.clone());
    let info = match smol::block_on(with_timeout(init, INIT_TIMEOUT)) {
        Some(Ok(info)) => info,
        Some(Err(err)) => {
            shared.kill_child();
            return Err(ended(format!("initialize failed: {err}")));
        }
        None => {
            shared.kill_child();
            return Err(ended("initialize timed out".to_owned()));
        }
    };
    let stopping = {
        let mut slot = shared.lock();
        if !slot.stopping {
            slot.client = Some(client.clone());
            slot.state = ServerState::Running;
        }
        slot.stopping
    };
    shared.changed.notify_all();
    if stopping {
        // Asked to stop while starting: nobody could tell it yet.
        shared.shut_down(&client);
        client.wait_closed(Some(SHUTDOWN_GRACE));
        reap(shared);
        return Ok(());
    }
    if let Some(settings) = &config.settings {
        let _ = client.configure(settings.clone());
    }
    let _ = events.try_send(Event::Started(info));

    client.wait_closed(None);
    shared.lock().client = None;
    if shared.stopping() {
        reap(shared);
        return Ok(());
    }
    Err(ended(format!("{} exited", config.name)))
}

/// Kill (if needed) and wait for the process; its exit status.
fn reap(shared: &Shared) -> Option<String> {
    let mut child = shared.lock().child.take()?;
    let status = match child.try_wait() {
        Ok(Some(status)) => status,
        _ => {
            let _ = child.kill();
            child.wait().ok()?
        }
    };
    Some(status.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{Peer, pipes};
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    const WAIT: Duration = Duration::from_secs(5);

    fn config(backoff: Backoff) -> ServerConfig {
        ServerConfig {
            name: "fake".into(),
            program: PathBuf::from("fake-server"),
            args: Vec::new(),
            root: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            initialization_options: None,
            settings: None,
            backoff,
        }
    }

    fn quick() -> Backoff {
        Backoff {
            initial: Duration::from_millis(5),
            max: Duration::from_millis(20),
            max_restarts: 3,
            healthy_after: Duration::from_secs(60),
        }
    }

    /// Answer the handshake, then crash right away or serve until `exit`.
    /// Every method the client sent goes to `log`.
    fn serve(mut peer: Peer, crash: bool, log: Arc<Mutex<Vec<String>>>) {
        thread::spawn(move || {
            while let Some(message) = peer.try_recv(WAIT) {
                let method = message["method"].as_str().unwrap_or_default().to_owned();
                log.lock().unwrap().push(method.clone());
                match method.as_str() {
                    "initialize" => peer.respond(
                        &message,
                        json!({ "capabilities": {}, "serverInfo": { "name": "fake", "version": "1.2.3" } }),
                    ),
                    "initialized" if crash => {
                        peer.close();
                        return;
                    }
                    "shutdown" => peer.respond(&message, Value::Null),
                    "exit" => {
                        peer.close();
                        return;
                    }
                    _ => {}
                }
            }
        });
    }

    fn launcher(crashes: u32, log: Arc<Mutex<Vec<String>>>) -> (Launcher, Arc<AtomicU32>) {
        let launches = Arc::new(AtomicU32::new(0));
        let count = launches.clone();
        let launcher: Launcher = Box::new(move || {
            let n = count.fetch_add(1, Ordering::SeqCst);
            let ((reader, writer), peer) = pipes();
            serve(peer, n < crashes, log.clone());
            Ok(Connection {
                reader: Box::new(reader),
                writer: Box::new(writer),
                child: None,
                stderr: None,
            })
        });
        (launcher, launches)
    }

    #[test]
    fn the_log_outlives_a_restart_but_a_crash_names_only_its_own_last_line() {
        let log = StderrLog::default();
        log.begin_run();
        log.push("loading workspace");
        log.push("thread 'main' panicked: out of memory");
        assert_eq!(log.run_tail().as_deref(), Some("thread 'main' panicked: out of memory"));
        log.begin_run();
        assert_eq!(log.run_tail(), None);
        log.push("restarted");
        assert_eq!(log.lines(), ["loading workspace", "thread 'main' panicked: out of memory", "restarted"]);
        for n in 0..LOG_LINES {
            log.push(&format!("line {n}"));
        }
        let lines = log.lines();
        assert_eq!(lines.len(), LOG_LINES);
        assert_eq!(lines[0], "line 0");
    }

    fn next(events: &smol::channel::Receiver<Event>) -> Event {
        smol::block_on(with_timeout(events.recv(), WAIT))
            .expect("no event in time")
            .expect("the event channel closed")
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let backoff = Backoff::default();
        assert_eq!(backoff.delay(1), Duration::from_millis(500));
        assert_eq!(backoff.delay(2), Duration::from_secs(1));
        assert_eq!(backoff.delay(4), Duration::from_secs(4));
        assert_eq!(backoff.delay(10), Duration::from_secs(30));
        assert_eq!(backoff.delay(u32::MAX), Duration::from_secs(30));
    }

    #[test]
    fn restarts_after_a_crash() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (launcher, launches) = launcher(1, log.clone());
        let (server, events) = LanguageServer::start_with(config(quick()), launcher).unwrap();

        let Event::Started(info) = next(&events) else {
            panic!("expected Started");
        };
        assert_eq!(info.name, "fake");
        assert_eq!(info.version.as_deref(), Some("1.2.3"));
        match next(&events) {
            Event::Crashed {
                attempt, restart_in, ..
            } => {
                assert_eq!(attempt, 1);
                assert_eq!(restart_in, Duration::from_millis(5));
            }
            other => panic!("expected Crashed, got {other:?}"),
        }
        assert!(matches!(next(&events), Event::Started(_)));
        assert_eq!(launches.load(Ordering::SeqCst), 2);
        assert_eq!(server.state(), ServerState::Running);
        assert!(server.client().is_some());
        assert_eq!(server.info().unwrap().name, "fake");

        server.shutdown();
        assert!(matches!(next(&events), Event::Stopped));
        assert!(server.wait_stopped(WAIT));
        assert_eq!(server.state(), ServerState::Stopped);
        assert!(server.client().is_none());
        let log = log.lock().unwrap();
        assert_eq!(
            *log,
            ["initialize", "initialized", "initialize", "initialized", "shutdown", "exit"]
        );
    }

    #[test]
    fn gives_up_after_repeated_crashes() {
        let launches = Arc::new(AtomicU32::new(0));
        let count = launches.clone();
        let launcher: Launcher = Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::new(io::ErrorKind::NotFound, "no such program"))
        });
        let (server, events) = LanguageServer::start_with(config(quick()), launcher).unwrap();
        for attempt in 1..=3 {
            match next(&events) {
                Event::Crashed { attempt: n, reason, .. } => {
                    assert_eq!(n, attempt);
                    assert!(reason.contains("no such program"), "{reason}");
                }
                other => panic!("expected Crashed, got {other:?}"),
            }
        }
        assert!(matches!(next(&events), Event::Failed(reason) if reason.contains("could not start")));
        assert!(server.wait_stopped(WAIT));
        assert!(matches!(server.state(), ServerState::Failed(_)));
        assert_eq!(launches.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn dropping_the_last_handle_shuts_down() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (launcher, _) = launcher(0, log.clone());
        let (server, events) = LanguageServer::start_with(config(quick()), launcher).unwrap();
        assert!(matches!(next(&events), Event::Started(_)));
        let clone = server.clone();
        drop(server);
        assert!(clone.client().is_some(), "a clone keeps it running");
        drop(clone);
        assert!(matches!(next(&events), Event::Stopped));
        assert!(log.lock().unwrap().ends_with(&["shutdown".to_owned(), "exit".to_owned()]));
    }

    #[test]
    fn a_real_process_without_a_console() {
        // Any program that exits at once stands in for a crashing server.
        let program = if cfg!(windows) { "cmd" } else { "true" };
        let args = if cfg!(windows) {
            vec!["/C".to_owned(), "echo broken 1>&2".to_owned()]
        } else {
            Vec::new()
        };
        let mut config = config(Backoff {
            max_restarts: 0,
            ..quick()
        });
        config.program = PathBuf::from(program);
        config.args = args;
        let (server, events) = LanguageServer::start(config).unwrap();
        match next(&events) {
            Event::Failed(reason) => assert!(reason.contains("initialize failed"), "{reason}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(server.wait_stopped(WAIT));
    }
}
