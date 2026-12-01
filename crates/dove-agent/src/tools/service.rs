//! `service`: long-running commands (a dev server, the app, a watcher) that
//! outlive the call. One tool, by `op`: `start` runs a command as a named
//! service in the bash tool's shell and waits until a port answers or a log
//! line matches; `logs` reads its output (the tail, what came since the last
//! read, or the lines matching a pattern); `wait` blocks until it exits or
//! prints a matching line; `send` writes to its stdin; `restart`, `stop` and
//! `list`.
//!
//! A service runs in a Job Object (Windows) or its own process group (Unix),
//! like a bash call, so stopping it ends everything it started. The
//! session's services live in one [`Services`] shared by its agents and are
//! stopped when the session ends (the registry drops). Output is kept as
//! lines (the last [`MAX_LINES`]) for the model, as raw bytes (the last
//! [`MAX_RAW`]) for a terminal view of it, and whole in a log file under the
//! session's artifacts.
//!
//! The embedding app may watch services start ([`ServiceWatch`]): dove
//! opens a terminal tab on each one's output ([`ServiceFeed`]).

use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dove_agent_model::{ServiceCard, ServiceState, ToolCard};
use dove_llm::{Json, ToolSpec};
use regex::Regex;
use serde_json::json;

use super::{
    Scratch, Tier, Tool, ToolCx, ToolOutput, ToolTier,
    bash::{session_command, shell, tree::ProcessTree},
    util,
};

/// Output lines kept per service (older ones stay in its log file).
const MAX_LINES: usize = 10_000;
/// Raw output kept per service, replayed to a terminal that attaches late.
const MAX_RAW: usize = 256 * 1024;
/// A line longer than this is cut.
const MAX_LINE: usize = 2_000;
/// Lines and bytes one result shows.
const SHOW_LINES: usize = 200;
const SHOW_BYTES: usize = 32 * 1024;
/// Lines shown by default (`logs` without `tail`, the end of `start`).
const DEFAULT_TAIL: usize = 40;
const DEFAULT_READY_SECS: u64 = 60;
const DEFAULT_WAIT_SECS: u64 = 120;
const MAX_WAIT_SECS: u64 = 600;
/// Without a readiness check, how long `start` watches before returning.
const SETTLE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(100);
const PORT_POLL: Duration = Duration::from_millis(250);
/// Output lines a service's card shows.
const CARD_LINES: usize = 6;
const CARD_LINE_CHARS: usize = 200;
/// A service with no readiness check that printed nothing for this long
/// gets [`quiet_note`] on `logs` and `wait`: likely a measurement (a
/// baseline, a benchmark) too big to finish soon.
const QUIET: Duration = Duration::from_secs(60);

const DESCRIPTION: &str = "Long-running commands (dev server, app, watcher) as named services that outlive the call; \
they stop when the session ends. `op`: start (`command`, and a `name` to call it by; waits until `ready_port` \
answers on localhost or a line matches `ready_log` regex, up to `timeout` s, default 60), logs (`tail` N lines; \
`since_last` only new lines; `grep` regex filter), wait (blocks until it exits or a new line matches `until` regex, \
up to `timeout` s, default 120; returns its exit code and new output: use it instead of `sleep`), send (`input` + \
newline to stdin), restart, stop, list. Without `op`: start when there is a `command`, send with `input`, logs with \
a `name`, else list. Runs in the bash shell; use it instead of backgrounding with `&`.";

/// The embedding app's view of services (dove's terminal tabs).
pub trait ServiceWatch: Send + Sync {
    /// `service` started (or restarted, as a new feed).
    fn started(&self, service: ServiceFeed);
}

impl std::fmt::Debug for dyn ServiceWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceWatch")
    }
}

/// One service's output and stdin, for a terminal view.
#[derive(Clone)]
pub struct ServiceFeed(Arc<Service>);

/// A [`ServiceFeed`] that lets the service go once nothing else holds it
/// (its session ended and no pane shows it).
#[derive(Clone)]
pub struct WeakServiceFeed(Weak<Service>);

impl WeakServiceFeed {
    pub fn upgrade(&self) -> Option<ServiceFeed> {
        self.0.upgrade().map(ServiceFeed)
    }
}

/// What a [`ServiceFeed`] subscription receives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedEvent {
    /// Output, stdout and stderr as they came (LF line ends as written).
    Output(Vec<u8>),
    /// The service ended, with its exit code when it had one.
    Exited(Option<i32>),
}

/// Where a service is, for a view of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedStatus {
    Running { up: Duration },
    /// It ended on its own, with its exit code when it had one.
    Exited { code: Option<i32>, after: Duration },
    /// `stop` (or a restart, or the user) ended it.
    Stopped { after: Duration },
}

impl ServiceFeed {
    pub fn name(&self) -> &str {
        &self.0.name
    }

    pub fn command(&self) -> &str {
        &self.0.spec.command
    }

    pub fn cwd(&self) -> &Path {
        &self.0.spec.cwd
    }

    pub fn pid(&self) -> u32 {
        self.0.pid
    }

    pub fn status(&self) -> FeedStatus {
        let state = self.0.lock();
        let after = state.ended_after.unwrap_or_default();
        match (state.exit, state.stopped) {
            (None, _) => FeedStatus::Running { up: self.0.started.elapsed() },
            (Some(_), true) => FeedStatus::Stopped { after },
            (Some(code), false) => FeedStatus::Exited { code, after },
        }
    }

    /// Kill it and everything it started; blocks (up to a few seconds)
    /// until it ended.
    pub fn stop(&self) {
        if self.0.running() {
            self.0.stop();
        }
    }

    /// Block until it ended.
    pub fn wait_end(&self) {
        let mut state = self.0.lock();
        while state.exit.is_none() {
            state = self.0.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// A handle that doesn't keep the service's output alive.
    pub fn downgrade(&self) -> WeakServiceFeed {
        WeakServiceFeed(Arc::downgrade(&self.0))
    }

    /// The output so far and a channel of what follows (ending with
    /// [`FeedEvent::Exited`]), taken together so nothing is missed or
    /// doubled.
    pub fn subscribe(&self) -> (Vec<u8>, mpsc::Receiver<FeedEvent>) {
        let (sender, receiver) = mpsc::channel();
        let mut state = self.0.lock();
        let replay = state.raw.iter().copied().collect();
        match state.exit {
            Some(code) => {
                let _ = sender.send(FeedEvent::Exited(code));
            }
            None => state.subscribers.push(sender),
        }
        (replay, receiver)
    }

    /// Write `bytes` to the service's stdin.
    pub fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        self.0.write_stdin(bytes)
    }
}

/// How to (re)start a service.
#[derive(Clone, Debug)]
struct Spec {
    command: String,
    cwd: PathBuf,
    port: Option<u16>,
    ready_log: Option<String>,
    env: Vec<(String, String)>,
    /// The session's scratch folder, its temp folder.
    scratch: Option<Arc<Scratch>>,
}

/// A started service (running or ended).
struct Service {
    name: String,
    spec: Spec,
    pid: u32,
    started: Instant,
    tree: ProcessTree,
    stdin: Mutex<Option<ChildStdin>>,
    log_path: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// The newest lines; `lines[0]` is line number `first` (0-based, of all
    /// the output).
    lines: VecDeque<String>,
    first: u64,
    /// The unfinished last line of stdout and of stderr.
    partial: [String; 2],
    /// Lines up to here were shown to the model.
    read_mark: u64,
    raw: VecDeque<u8>,
    subscribers: Vec<mpsc::Sender<FeedEvent>>,
    log: Option<File>,
    /// `Some` once it ended: its exit code, when it had one.
    exit: Option<Option<i32>>,
    ended_after: Option<Duration>,
    /// When it last printed anything.
    last_output: Option<Instant>,
    /// Ended by `stop` (or `restart`).
    stopped: bool,
}

impl State {
    fn total(&self) -> u64 {
        self.first + self.lines.len() as u64
    }

    fn push_line(&mut self, line: &str) {
        // A bare `\r` rewrites the line (progress bars): keep what follows
        // the last one.
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line = line.rsplit('\r').next().unwrap_or(line);
        let plain = dove_build::ansi::strip(line);
        let (cut, _) = util::truncate_chars(&plain, MAX_LINE);
        self.lines.push_back(cut.into_owned());
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
            self.first += 1;
        }
    }

    /// Lines numbered `from..` that are still kept.
    fn lines_from(&self, from: u64) -> impl Iterator<Item = (u64, &str)> {
        let skip = from.saturating_sub(self.first) as usize;
        self.lines
            .iter()
            .enumerate()
            .skip(skip)
            .map(|(ix, line)| (self.first + ix as u64, line.as_str()))
    }
}

impl Service {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn running(&self) -> bool {
        self.lock().exit.is_none()
    }

    fn write_stdin(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pipe) = stdin.as_mut() else {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the service's stdin is closed"));
        };
        pipe.write_all(bytes)?;
        pipe.flush()
    }

    /// Output from pipe `stream` (0 stdout, 1 stderr); `None` at its end.
    fn output(&self, stream: usize, chunk: Option<&[u8]>) {
        let mut state = self.lock();
        match chunk {
            Some(bytes) => {
                if let Some(log) = state.log.as_mut() {
                    let _ = log.write_all(bytes);
                }
                state.raw.extend(bytes);
                if !bytes.is_empty() {
                    state.last_output = Some(Instant::now());
                }
                let excess = state.raw.len().saturating_sub(MAX_RAW);
                state.raw.drain(..excess);
                state.subscribers.retain(|subscriber| subscriber.send(FeedEvent::Output(bytes.to_vec())).is_ok());
                let text = String::from_utf8_lossy(bytes);
                let mut partial = std::mem::take(&mut state.partial[stream]);
                partial.push_str(&text);
                let mut rest = partial.as_str();
                while let Some(end) = rest.find('\n') {
                    state.push_line(&rest[..end]);
                    rest = &rest[end + 1..];
                }
                state.partial[stream] = rest.to_owned();
            }
            None => {
                let partial = std::mem::take(&mut state.partial[stream]);
                if !partial.is_empty() {
                    state.push_line(&partial);
                }
            }
        }
        drop(state);
        self.changed.notify_all();
    }

    fn ended(&self, code: Option<i32>) {
        let mut state = self.lock();
        state.exit = Some(code);
        state.ended_after = Some(self.started.elapsed());
        if let Some(log) = state.log.as_mut() {
            let _ = log.flush();
        }
        for subscriber in state.subscribers.drain(..) {
            let _ = subscriber.send(FeedEvent::Exited(code));
        }
        drop(state);
        self.stdin.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.changed.notify_all();
    }

    /// Kill it and everything it started; wait (a little) until it ended.
    fn stop(&self) {
        self.lock().stopped = true;
        self.tree.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = self.lock();
        while state.exit.is_none() && Instant::now() < deadline {
            state = self
                .changed
                .wait_timeout(state, POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// `web: running · pid 1234 · up 1m05s · 230 lines`.
    fn status_line(&self) -> String {
        let state = self.lock();
        let status = match (state.exit, state.stopped) {
            (None, _) => format!("running · pid {} · up {}", self.pid, duration(self.started.elapsed())),
            // Killed by `stop`: its exit code is the kill's.
            (Some(_), true) => format!("stopped after {}", state.ended_after.map(duration).unwrap_or_default()),
            (Some(code), false) => {
                let code = code.map_or_else(String::new, |code| format!(" (code {code})"));
                let after = state.ended_after.map(duration).unwrap_or_default();
                format!("exited{code} after {after}")
            }
        };
        let port = self.spec.port.map_or_else(String::new, |port| format!(" · port {port}"));
        format!("{}: {status}{port} · {} lines", self.name, state.total())
    }

    /// Its card in `state`: the last lines of its output, when it started.
    fn card(&self, state: ServiceState, ready_in: Option<Duration>) -> ToolCard {
        let lines = self.lock();
        let log = lines
            .lines
            .iter()
            .rev()
            .filter(|line| !line.trim().is_empty())
            .take(CARD_LINES)
            .map(|line| util::truncate_chars(line.trim_end(), CARD_LINE_CHARS).0.into_owned())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let ran_for = lines.ended_after.map(|after| after.as_secs_f64());
        drop(lines);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let started_at = now.saturating_sub(self.started.elapsed()).as_millis() as i64;
        ToolCard::Service(ServiceCard {
            name: self.name.clone(),
            command: model_line(&self.spec.command).to_owned(),
            cwd: self.spec.cwd.clone(),
            pid: self.pid,
            state,
            port: self.spec.port,
            ready_in: ready_in.map(|ready| ready.as_secs_f64()),
            log,
            started_at,
            ran_for,
        })
    }

    /// How it ended (`None` while it runs).
    fn ended_state(&self) -> Option<ServiceState> {
        let state = self.lock();
        match (state.exit, state.stopped) {
            (None, _) => None,
            (Some(_), true) => Some(ServiceState::Stopped),
            (Some(code), false) => Some(ServiceState::Exited { code }),
        }
    }

    /// [`quiet_note`] for it as a line after its status line, or nothing.
    fn quiet_line(&self) -> String {
        let state = self.lock();
        let since = state.last_output.unwrap_or(self.started);
        let running = state.exit.is_none();
        drop(state);
        let checked = self.spec.port.is_some() || self.spec.ready_log.is_some();
        quiet_note(&self.name, running && !checked, since.elapsed()).map_or_else(String::new, |note| format!("\n{note}"))
    }
}

/// `1m05s`, `12s`, `2h03m`.
fn duration(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{:.1}s", elapsed.as_secs_f64()),
        60..3600 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, secs / 60 % 60),
    }
}

/// The note for service `name`, `quiet` that long, when it may be a
/// measurement (`unchecked`: running, started with no readiness check, as
/// a dev server has) and that is [`QUIET`] or more.
fn quiet_note(name: &str, unchecked: bool, quiet: Duration) -> Option<String> {
    (unchecked && quiet >= QUIET).then(|| {
        format!(
            "No output from `{name}` for {}. If it is a measurement (a baseline, a benchmark), run it at a size that \
             finishes in about a minute instead of waiting on it.",
            duration(quiet)
        )
    })
}

fn port_answers(port: u16) -> bool {
    [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)]
        .into_iter()
        .any(|ip| TcpStream::connect_timeout(&SocketAddr::new(ip, port), Duration::from_millis(200)).is_ok())
}

/// A session's services.
pub struct Services {
    map: Mutex<BTreeMap<String, Arc<Service>>>,
    watch: Option<Arc<dyn ServiceWatch>>,
}

impl Services {
    pub fn new(watch: Option<Arc<dyn ServiceWatch>>) -> Arc<Self> {
        Arc::new(Self { map: Mutex::default(), watch })
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Service>>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, name: &str) -> Option<Arc<Service>> {
        self.map().get(name).cloned()
    }

    /// `web (port 5173), watcher`: the services still running.
    fn running(&self) -> Option<String> {
        let running: Vec<String> = self
            .map()
            .values()
            .filter(|service| service.running())
            .map(|service| match service.spec.port {
                Some(port) => format!("{} (port {port})", service.name),
                None => service.name.clone(),
            })
            .collect();
        (!running.is_empty()).then(|| running.join(", "))
    }

    /// One line naming the services still running, for an agent whose work
    /// looks done; `None` when none runs.
    pub fn running_note(&self) -> Option<String> {
        self.running().map(|running| {
            format!("Services still running: {running}. Stop each one you no longer need with `service stop`.")
        })
    }

    /// The session ended: so do its services, and everything they started.
    /// Called when the session closes, and when the registry drops.
    pub fn stop_all(&self) {
        if let Some(running) = self.running() {
            log::info!("session ended with services running; stopping {running}");
        }
        for service in self.map().values() {
            if service.running() {
                service.lock().stopped = true;
                service.tree.kill();
            }
        }
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// The process's running services, killed when it exits, for an exit that
/// skips the sessions' teardown (`process::exit`, a session never closed).
/// Windows needs no list: a service's job is closed with the process, and
/// closing it kills what is in it (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
#[cfg(unix)]
mod at_exit {
    use std::sync::{Arc, Mutex, Once, Weak};

    use super::Service;

    static LIVE: Mutex<Vec<Weak<Service>>> = Mutex::new(Vec::new());

    pub(super) fn register(service: &Arc<Service>) {
        static HOOK: Once = Once::new();
        // SAFETY: `kill_all` is a plain `extern "C" fn()` that never unwinds.
        HOOK.call_once(|| unsafe {
            libc::atexit(kill_all);
        });
        let mut live = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        live.retain(|service| service.strong_count() > 0);
        live.push(Arc::downgrade(service));
    }

    extern "C" fn kill_all() {
        // A thread holding the list at exit: leave it (never block exit).
        let Ok(live) = LIVE.try_lock() else { return };
        for service in live.iter().filter_map(Weak::upgrade) {
            service.tree.kill();
        }
    }
}

/// Start `spec` as service `name`.
fn spawn(name: &str, spec: Spec, artifacts_dir: &Path) -> Result<Arc<Service>, String> {
    let mut process = session_command(shell(), &spec.command, spec.scratch.as_deref());
    process
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in &spec.env {
        process.env(key, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(super::bash::tree::CREATION_FLAGS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let _ = std::fs::create_dir_all(artifacts_dir);
    let slug: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let log_path = artifacts_dir.join(format!("service-{slug}-{stamp}.log"));
    let log = File::create(&log_path).ok();

    let mut child = process
        .spawn()
        .map_err(|error| format!("Failed to start {}: {error}", shell().program.display()))?;
    let tree = match ProcessTree::adopt(&child) {
        Ok(tree) => tree,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Failed to start the command: {error}"));
        }
    };
    let service = Arc::new(Service {
        name: name.to_owned(),
        pid: child.id(),
        started: Instant::now(),
        tree,
        stdin: Mutex::new(child.stdin.take()),
        log_path,
        state: Mutex::new(State { log, ..State::default() }),
        changed: Condvar::new(),
        spec,
    });
    #[cfg(unix)]
    at_exit::register(&service);
    let readers: Vec<_> = [
        child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .enumerate()
    .filter_map(|(stream, pipe)| {
        let mut pipe = pipe?;
        let service = service.clone();
        thread::Builder::new()
            .name("dove-service-pipe".into())
            .spawn(move || {
                let mut buffer = vec![0u8; 16 * 1024];
                loop {
                    match pipe.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => service.output(stream, Some(&buffer[..n])),
                    }
                }
                service.output(stream, None);
            })
            .ok()
    })
    .collect();
    let waiter = service.clone();
    thread::Builder::new()
        .name("dove-service-wait".into())
        .spawn(move || {
            let code = child.wait().ok().and_then(|status| status.code());
            // The shell is gone: end whatever it left behind, so the pipes
            // close and the port frees.
            waiter.tree.kill();
            for reader in readers {
                let _ = reader.join();
            }
            waiter.ended(code);
        })
        .map_err(|error| format!("Failed to watch the service: {error}"))?;
    Ok(service)
}

enum Readiness {
    Ready(String),
    /// No check was asked for: it kept running for [`SETTLE`].
    Settled,
    Exited,
    TimedOut,
    Aborted,
}

/// Wait until `service` is ready (or ended, or `timeout` passed), streaming
/// its new lines to `progress`.
fn wait_ready(service: &Service, timeout: Duration, cx: &ToolCx) -> Readiness {
    let ready_log = service.spec.ready_log.as_deref().and_then(|pattern| Regex::new(pattern).ok());
    let check = ready_log.is_some() || service.spec.port.is_some();
    let started = Instant::now();
    let deadline = started + if check { timeout } else { SETTLE.min(timeout) };
    let watched = watch(service, 0, ready_log.as_ref(), service.spec.port, deadline, ServiceState::Starting, cx);
    let waited = duration(started.elapsed());
    match watched {
        Watched::Matched(line) => Readiness::Ready(format!("log matched after {waited}: {line}")),
        Watched::PortAnswered(port) => Readiness::Ready(format!("port {port} answered after {waited}")),
        Watched::Exited => Readiness::Exited,
        Watched::Deadline if check => Readiness::TimedOut,
        Watched::Deadline => Readiness::Settled,
        Watched::Aborted => Readiness::Aborted,
    }
}

/// How a [`watch`] ended.
enum Watched {
    /// A line matched: it (trimmed, cut).
    Matched(String),
    PortAnswered(u16),
    Exited,
    Deadline,
    Aborted,
}

/// Follow `service`'s output from line `from` until a line matches `until`,
/// `port` answers, it ends, `deadline` passes or the call is aborted,
/// streaming its new lines to `progress` (with its card, in `shown`).
fn watch(
    service: &Service,
    from: u64,
    until: Option<&Regex>,
    port: Option<u16>,
    deadline: Instant,
    shown: ServiceState,
    cx: &ToolCx,
) -> Watched {
    let mut scanned = from;
    let mut next_port_check = Instant::now();
    loop {
        let state = service.lock();
        let mut new = String::new();
        let mut matched = None;
        for (_, line) in state.lines_from(scanned) {
            new.push_str(line);
            new.push('\n');
            if matched.is_none() && until.is_some_and(|regex| regex.is_match(line)) {
                matched = Some(line.to_owned());
            }
        }
        scanned = state.total();
        let exited = state.exit.is_some();
        drop(state);
        if !new.is_empty() {
            (cx.progress)(&new);
            (cx.card)(service.card(shown.clone(), None));
        }
        if let Some(line) = matched {
            return Watched::Matched(util::truncate_chars(line.trim(), 120).0.into_owned());
        }
        if exited {
            return Watched::Exited;
        }
        if let Some(port) = port
            && Instant::now() >= next_port_check
        {
            if port_answers(port) {
                return Watched::PortAnswered(port);
            }
            next_port_check = Instant::now() + PORT_POLL;
        }
        if cx.abort.is_aborted() {
            return Watched::Aborted;
        }
        if Instant::now() >= deadline {
            return Watched::Deadline;
        }
        let state = service.lock();
        if state.total() == scanned && state.exit.is_none() {
            drop(service.changed.wait_timeout(state, POLL).unwrap_or_else(PoisonError::into_inner));
        }
    }
}

/// The lines to show: those numbered `from..` (all kept when `None`),
/// matching `grep`, the last `tail` of them; within [`SHOW_LINES`] and
/// [`SHOW_BYTES`]. Marks everything read.
fn render_lines(service: &Service, from: Option<u64>, grep: Option<&Regex>, tail: usize) -> String {
    let mut state = service.lock();
    let total = state.total();
    let from = from.unwrap_or(state.first);
    let pool: Vec<&str> = state
        .lines_from(from)
        .map(|(_, line)| line)
        .filter(|line| grep.is_none_or(|regex| regex.is_match(line)))
        .collect();
    let mut take = pool.len().min(tail.min(SHOW_LINES));
    let mut bytes = 0;
    for (count, line) in pool.iter().rev().take(take).enumerate() {
        bytes += line.len() + 1;
        if bytes > SHOW_BYTES {
            take = count;
            break;
        }
    }
    let omitted = pool.len() - take;
    let mut out = String::new();
    if omitted > 0 {
        out.push_str(&format!("[{omitted} earlier matching lines not shown; whole log: {}]\n", util::slash(&service.log_path)));
    }
    if from < state.first {
        out.push_str(&format!("[{} lines dropped from memory; whole log: {}]\n", state.first - from, util::slash(&service.log_path)));
    }
    for line in &pool[pool.len() - take..] {
        out.push_str(line);
        out.push('\n');
    }
    if pool.is_empty() {
        out.push_str(match (grep.is_some(), from >= total) {
            (true, _) => "(no matching lines)\n",
            (false, true) => "(no new output)\n",
            (false, false) => "(no output)\n",
        });
    }
    state.read_mark = total;
    out
}

pub struct ServiceTool {
    services: Arc<Services>,
}

impl ServiceTool {
    /// The tool over `services` (the session's, shared by its agents).
    pub fn new(services: Arc<Services>) -> Self {
        Self { services }
    }
}

/// The call's op: `op`, else what its fields say (a `command` starts,
/// `input` sends, a `name` alone reads the logs, nothing lists).
pub(crate) fn op_of(args: &Json) -> &str {
    if let Some(op) = util::str_arg(args, "op").map(str::trim).filter(|op| !op.is_empty()) {
        return op;
    }
    if util::str_arg(args, "command").is_some_and(|command| !command.trim().is_empty()) {
        "start"
    } else if args.get("input").is_some_and(Json::is_string) {
        "send"
    } else if util::str_arg(args, "name").is_some() {
        "logs"
    } else {
        "list"
    }
}

/// A name for a service started without one: its program's (`npm run
/// dev` → `npm`, `.\target\debug\chat_server.exe --port 8080` →
/// `chat_server`).
fn default_name(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or("service").trim_matches(['"', '\'']);
    let file = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let name: String = stem.chars().filter(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
    if name.is_empty() { "service".to_owned() } else { name }
}

impl Tool for ServiceTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "service".into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": { "enum": ["start", "logs", "wait", "send", "restart", "stop", "list"] },
                    "name": { "type": "string" },
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "ready_port": { "type": "integer" },
                    "ready_log": { "type": "string" },
                    "timeout": { "type": "number" },
                    "tail": { "type": "integer" },
                    "since_last": { "type": "boolean" },
                    "grep": { "type": "string" },
                    "until": { "type": "string" },
                    "input": { "type": "string" }
                },
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    fn tier(&self, args: &Json) -> ToolTier {
        let tier = match op_of(args) {
            "logs" | "list" | "wait" => Tier::Read,
            "stop" => Tier::Write,
            _ => Tier::Exec,
        };
        ToolTier { tier, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let op = op_of(&args);
        if op == "list" {
            return self.list();
        }
        let named = util::str_arg(&args, "name").map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned);
        let name = match (named, op) {
            (Some(name), _) => name,
            (None, "start") => default_name(util::str_arg(&args, "command").unwrap_or_default()),
            (None, _) => {
                let known: Vec<String> = self.services.map().keys().cloned().collect();
                let example = known.first().map_or("web", String::as_str);
                return util::err(format!(
                    "`name` is required for op `{op}`: the service's, e.g. {{\"op\": \"{op}\", \"name\": \"{example}\"}}. {}",
                    if known.is_empty() { "None started yet.".to_owned() } else { format!("Services: {}.", known.join(", ")) }
                ));
            },
        };
        let name = name.as_str();
        match op {
            "start" => self.start(name, &args, cx),
            "restart" => self.restart(name, &args, cx),
            "logs" => self.logs(name, &args),
            "wait" => self.wait(name, &args, cx),
            "send" => self.send(name, &args, cx),
            "stop" => self.stop(name),
            other => util::err(format!(
                "Unknown op `{other}`: start, logs, wait, send, restart, stop or list, e.g. {{\"op\": \"start\", \"name\": \"web\", \"command\": \"npm run dev\", \"ready_port\": 5173}}."
            )),
        }
    }
}

impl ServiceTool {
    fn unknown(&self, name: &str) -> ToolOutput {
        let known: Vec<String> = self.services.map().keys().cloned().collect();
        if known.is_empty() {
            util::err(format!("No service `{name}`; none started yet."))
        } else {
            util::err(format!("No service `{name}`; services: {}.", known.join(", ")))
        }
    }

    fn start(&self, name: &str, args: &Json, cx: &ToolCx) -> ToolOutput {
        if let Some(service) = self.services.get(name).filter(|service| service.running()) {
            return util::err(format!(
                "Service `{name}` is already running ({}); use op restart, or stop it first.",
                service.spec.command
            ));
        }
        let Some(command) = util::str_arg(args, "command").filter(|command| !command.trim().is_empty()) else {
            return util::err("`command` is required to start a service.");
        };
        let cwd = util::str_arg(args, "cwd")
            .filter(|cwd| !cwd.trim().is_empty())
            .map_or_else(|| cx.cwd.to_path_buf(), |cwd| cx.resolve(cwd));
        if !cwd.is_dir() {
            return util::err(format!("Working directory does not exist: {}", util::display_path(cx.cwd, &cwd)));
        }
        let port = match args.get("ready_port").and_then(Json::as_u64) {
            Some(port) => match u16::try_from(port) {
                Ok(port) if port > 0 => Some(port),
                _ => return util::err(format!("`ready_port` {port} is not a TCP port.")),
            },
            None => None,
        };
        let ready_log = util::str_arg(args, "ready_log").filter(|pattern| !pattern.is_empty());
        if let Some(pattern) = ready_log
            && let Err(error) = Regex::new(pattern)
        {
            return util::err(format!("`ready_log` is not a valid regex: {error}"));
        }
        if let Some(port) = port
            && port_answers(port)
        {
            return util::err(format!(
                "Port {port} already answers before `{name}` started: another process holds it. Stop that one, or \
                 start this service on another port."
            ));
        }
        let spec = Spec {
            command: command.to_owned(),
            cwd,
            port,
            ready_log: ready_log.map(str::to_owned),
            env: cx.env.to_vec(),
            scratch: cx.scratch.cloned(),
        };
        self.launch(name, spec, "Started", args, cx)
    }

    fn restart(&self, name: &str, args: &Json, cx: &ToolCx) -> ToolOutput {
        let Some(old) = self.services.get(name) else {
            return self.unknown(name);
        };
        let mut spec = old.spec.clone();
        if let Some(command) = util::str_arg(args, "command").filter(|command| !command.trim().is_empty()) {
            command.clone_into(&mut spec.command);
        }
        if old.running() {
            old.stop();
        }
        // Let the port go before the new one binds it.
        if let Some(port) = spec.port {
            let deadline = Instant::now() + Duration::from_secs(5);
            while port_answers(port) && Instant::now() < deadline {
                thread::sleep(PORT_POLL);
            }
        }
        self.launch(name, spec, "Restarted", args, cx)
    }

    fn launch(&self, name: &str, spec: Spec, verb: &str, args: &Json, cx: &ToolCx) -> ToolOutput {
        let service = match spawn(name, spec, cx.artifacts_dir) {
            Ok(service) => service,
            Err(error) => return util::err(error),
        };
        self.services.map().insert(name.to_owned(), service.clone());
        if let Some(watch) = &self.services.watch {
            watch.started(ServiceFeed(service.clone()));
        }
        (cx.card)(service.card(ServiceState::Starting, None));
        let timeout = timeout_secs(args, DEFAULT_READY_SECS);
        let readiness = wait_ready(&service, Duration::from_secs(timeout), cx);
        let waited = service.started.elapsed();
        let (headline, is_error) = match &readiness {
            Readiness::Ready(how) => (format!("{verb} `{name}` (pid {}): ready, {how}.", service.pid), false),
            Readiness::Settled => (
                format!("{verb} `{name}` (pid {}); running after {} (no readiness check given).", service.pid, duration(SETTLE)),
                false,
            ),
            Readiness::Exited => {
                let code = service.lock().exit.flatten().map_or_else(|| "no code".to_owned(), |code| format!("code {code}"));
                (format!("`{name}` exited ({code}) before it was ready."), true)
            }
            Readiness::TimedOut => (
                format!("`{name}` (pid {}) is not ready after {timeout}s; it is still running. Read its logs, or stop it.", service.pid),
                true,
            ),
            Readiness::Aborted => (format!("Stopped waiting for `{name}`; it is still running."), true),
        };
        let body = render_lines(&service, None, None, DEFAULT_TAIL);
        let text = format!(
            "{headline}\n{}\nlog: {}\n{body}",
            service.status_line(),
            util::slash(&service.log_path)
        );
        let state = match &readiness {
            Readiness::Ready(_) => ServiceState::Ready,
            Readiness::Settled => ServiceState::Running,
            Readiness::Exited => service.ended_state().unwrap_or(ServiceState::Exited { code: None }),
            Readiness::TimedOut | Readiness::Aborted => ServiceState::NotReady,
        };
        let ready_in = matches!(readiness, Readiness::Ready(_)).then_some(waited);
        let mut output = if is_error { util::err(text) } else { util::ok(text) };
        output.details.card = Some(service.card(state, ready_in));
        output
    }

    fn logs(&self, name: &str, args: &Json) -> ToolOutput {
        let Some(service) = self.services.get(name) else {
            return self.unknown(name);
        };
        let grep = match util::str_arg(args, "grep").filter(|pattern| !pattern.is_empty()) {
            Some(pattern) => match Regex::new(pattern) {
                Ok(regex) => Some(regex),
                Err(error) => return util::err(format!("`grep` is not a valid regex: {error}")),
            },
            None => None,
        };
        let since_last = util::bool_arg(args, "since_last") == Some(true);
        let from = since_last.then(|| service.lock().read_mark);
        let tail = args
            .get("tail")
            .and_then(Json::as_u64)
            .map_or(if since_last || grep.is_some() { SHOW_LINES } else { DEFAULT_TAIL }, |tail| tail as usize);
        let body = render_lines(&service, from, grep.as_ref(), tail.max(1));
        util::ok(format!("{}{}\n{body}", service.status_line(), service.quiet_line()))
    }

    /// Block until the service exits, prints a new line matching `until`,
    /// or `timeout` passes; then how it went and the output since the last
    /// read.
    fn wait(&self, name: &str, args: &Json, cx: &ToolCx) -> ToolOutput {
        let Some(service) = self.services.get(name) else {
            return self.unknown(name);
        };
        let until = match util::str_arg(args, "until").filter(|pattern| !pattern.is_empty()) {
            Some(pattern) => match Regex::new(pattern) {
                Ok(regex) => Some(regex),
                Err(error) => return util::err(format!("`until` is not a valid regex: {error}")),
            },
            None => None,
        };
        let timeout = timeout_secs(args, DEFAULT_WAIT_SECS);
        let from = service.lock().read_mark;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(timeout);
        let watched = watch(&service, from, until.as_ref(), None, deadline, ServiceState::Running, cx);
        let waited = duration(started.elapsed());
        let unmatched = if until.is_some() { " with no line matching `until`" } else { "" };
        let (headline, is_error) = match watched {
            Watched::Matched(line) => (format!("`{name}` printed a line matching `until` after {waited}: {line}"), false),
            Watched::Exited => {
                let state = service.lock();
                let ended = match (state.exit.flatten(), state.stopped) {
                    (_, true) => "was stopped".to_owned(),
                    (Some(code), false) => format!("exited with code {code}"),
                    (None, false) => "exited (no code)".to_owned(),
                };
                drop(state);
                (format!("`{name}` {ended}{unmatched}."), false)
            }
            Watched::Deadline => (format!("`{name}` is still running after {timeout}s{unmatched}."), false),
            Watched::PortAnswered(_) | Watched::Aborted => (format!("Stopped waiting for `{name}`; it is still running."), true),
        };
        let body = render_lines(&service, Some(from), None, DEFAULT_TAIL);
        let text = format!("{headline}\n{}{}\n{body}", service.status_line(), service.quiet_line());
        let mut output = if is_error { util::err(text) } else { util::ok(text) };
        output.details.card = Some(service.card(service.ended_state().unwrap_or(ServiceState::Running), None));
        output
    }

    fn send(&self, name: &str, args: &Json, cx: &ToolCx) -> ToolOutput {
        let Some(service) = self.services.get(name) else {
            return self.unknown(name);
        };
        let Some(input) = util::str_arg(args, "input") else {
            return util::err("`input` is required to send.");
        };
        if !service.running() {
            return util::err(format!("{} — nothing to send to.", service.status_line()));
        }
        let mark = service.lock().total();
        let mut bytes = input.as_bytes().to_vec();
        if !input.ends_with('\n') {
            bytes.push(b'\n');
        }
        if let Err(error) = service.write_stdin(&bytes) {
            return util::err(format!("Could not write to `{name}`: {error}"));
        }
        // What it answers within a second (or `timeout`).
        let wait = util::num_arg(args, "timeout")
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .map_or(Duration::from_secs(1), |secs| Duration::from_secs_f64(secs.min(30.0)));
        let deadline = Instant::now() + wait;
        let mut state = service.lock();
        while Instant::now() < deadline && state.exit.is_none() && !cx.abort.is_aborted() {
            state = service.changed.wait_timeout(state, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(state);
        let body = render_lines(&service, Some(mark), None, SHOW_LINES);
        util::ok(format!("Sent {} bytes.\n{}\n{body}", bytes.len(), service.status_line()))
    }

    fn stop(&self, name: &str) -> ToolOutput {
        let Some(service) = self.services.get(name) else {
            return self.unknown(name);
        };
        if !service.running() {
            return util::ok(format!("{} — already ended.", service.status_line()));
        }
        service.stop();
        let body = render_lines(&service, None, None, 10);
        let mut output = util::ok(format!("{}\nlast output:\n{body}", service.status_line()));
        output.details.card = Some(service.card(service.ended_state().unwrap_or(ServiceState::Stopped), None));
        output
    }

    fn list(&self) -> ToolOutput {
        let services: Vec<Arc<Service>> = self.services.map().values().cloned().collect();
        if services.is_empty() {
            return util::ok("No services.");
        }
        let lines: Vec<String> = services
            .iter()
            .map(|service| {
                let (command, _) = util::truncate_chars(model_line(&service.spec.command), 80);
                format!("{} — {command}{}", service.status_line(), service.quiet_line())
            })
            .collect();
        util::ok(lines.join("\n"))
    }
}

/// The call's `timeout` in whole seconds, `default` when absent, within
/// [`MAX_WAIT_SECS`].
fn timeout_secs(args: &Json, default: u64) -> u64 {
    util::num_arg(args, "timeout")
        .filter(|secs| secs.is_finite() && *secs > 0.0)
        .map_or(default, |secs| (secs.ceil() as u64).clamp(1, MAX_WAIT_SECS))
}

fn model_line(command: &str) -> &str {
    command.trim().lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::{bash::ShellKind, testing::Harness};

    fn bash() -> bool {
        shell().kind == ShellKind::Bash
    }

    #[test]
    fn a_call_without_op_does_what_its_fields_say() {
        assert_eq!(op_of(&json!({ "name": "web", "command": "npm run dev" })), "start");
        assert_eq!(op_of(&json!({ "name": "web", "input": "q" })), "send");
        assert_eq!(op_of(&json!({ "name": "web" })), "logs");
        assert_eq!(op_of(&json!({})), "list");
        assert_eq!(op_of(&json!({ "op": "stop", "name": "web" })), "stop");
        let tool = ServiceTool::new(Services::new(None));
        assert_eq!(tool.tier(&json!({ "command": "npm run dev" })).tier, Tier::Exec);
        assert_eq!(tool.tier(&json!({ "name": "web" })).tier, Tier::Read);
        assert_eq!(default_name("npm run dev"), "npm");
        assert_eq!(default_name(".\\target\\debug\\chat_server.exe --port 8080"), "chat_server");
        let h = Harness::new();
        assert_eq!(h.text(&h.run(&tool, json!({}))), h.text(&tool.list()));
        let missing = h.run(&tool, json!({ "op": "stop" }));
        let text = h.text(&missing);
        assert!(missing.is_error && text.starts_with("`name` is required for op `stop`: the service's, e.g. {\"op\": \"stop\", \"name\": \"web\"}. None started yet."), "{text}");
    }

    /// A running service with no readiness check, quiet for a minute or
    /// more: maybe a measurement too big to finish soon.
    #[test]
    fn a_quiet_unchecked_service_gets_the_note() {
        let minutes = Duration::from_secs(188);
        assert_eq!(
            quiet_note("baseline", true, minutes).as_deref(),
            Some(
                "No output from `baseline` for 3m08s. If it is a measurement (a baseline, a benchmark), run it at a size \
                 that finishes in about a minute instead of waiting on it."
            )
        );
        assert!(quiet_note("baseline", true, QUIET).is_some());
        assert_eq!(quiet_note("baseline", true, QUIET - Duration::from_millis(1)), None);
        // A dev server (it had a readiness check) or one that ended: no note.
        assert_eq!(quiet_note("web", false, minutes), None);
    }

    /// `list`, `logs` and a `wait` that times out all show the note for a
    /// quiet service; not for one that just printed.
    #[test]
    fn polling_a_quiet_service_any_way_shows_the_note() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let started = h.run(&tool, json!({ "op": "start", "name": "baseline", "command": "echo go; sleep 30" }));
        assert!(!started.is_error, "{}", h.text(&started));
        let note = "No output from `baseline` for ";
        let polls = [json!({ "op": "list" }), json!({ "op": "logs", "name": "baseline" }), json!({ "op": "wait", "name": "baseline", "timeout": 1 })];
        for poll in &polls {
            let text = h.text(&h.run(&tool, poll.clone()));
            assert!(!text.contains(note), "{poll}: {text}");
        }
        // As if its last line came 61 s ago.
        let service = tool.services.get("baseline").unwrap();
        service.lock().last_output = Some(Instant::now() - Duration::from_secs(61));
        for poll in &polls {
            let text = h.text(&h.run(&tool, poll.clone()));
            assert!(text.contains(&format!("{note}1m0")), "{poll}: {text}");
        }
        service.stop();
    }

    #[test]
    fn a_service_starts_ready_on_its_log_reads_new_output_and_stops() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let started = h.run(
            &tool,
            json!({
                "op": "start", "name": "echo",
                "command": "echo booting; echo 'listening on 4000'; while read line; do echo \"got $line\"; done",
                "ready_log": "listening on \\d+", "timeout": 20
            }),
        );
        let text = h.text(&started);
        assert!(!started.is_error, "{text}");
        assert!(text.contains("ready, log matched"), "{text}");
        assert!(text.contains("booting"), "{text}");
        let Some(ToolCard::Service(card)) = &started.details.card else { panic!("no card: {:?}", started.details.card) };
        assert_eq!((card.name.as_str(), card.state.clone(), card.port), ("echo", ServiceState::Ready, None));
        assert_eq!(card.log, ["booting", "listening on 4000"]);
        assert!(card.ready_in.is_some() && card.ran_for.is_none() && card.started_at > 0);
        let streamed = h.cards.lock().unwrap().clone();
        assert!(
            matches!(streamed.first(), Some(ToolCard::Service(card)) if card.state == ServiceState::Starting),
            "it shows starting while it waits: {streamed:?}"
        );

        let sent = h.run(&tool, json!({"op": "send", "name": "echo", "input": "ping", "timeout": 5}));
        let text = h.text(&sent);
        assert!(text.contains("got ping"), "{text}");
        assert!(!text.contains("booting"), "only what came after the send: {text}");

        let fresh = h.run(&tool, json!({"op": "logs", "name": "echo", "since_last": true}));
        assert!(h.text(&fresh).contains("(no new output)"), "{}", h.text(&fresh));
        let grep = h.run(&tool, json!({"op": "logs", "name": "echo", "grep": "^got"}));
        let text = h.text(&grep);
        assert!(text.contains("got ping") && !text.contains("booting"), "{text}");

        let again = h.run(&tool, json!({"op": "start", "name": "echo", "command": "echo x"}));
        assert!(again.is_error && h.text(&again).contains("already running"));

        let stopped = h.run(&tool, json!({"op": "stop", "name": "echo"}));
        assert!(h.text(&stopped).contains("echo: stopped"), "{}", h.text(&stopped));
        let Some(ToolCard::Service(card)) = &stopped.details.card else { panic!("no card") };
        assert!(card.state == ServiceState::Stopped && card.ran_for.is_some(), "{card:?}");
        let listed = h.run(&tool, json!({"op": "list"}));
        assert!(h.text(&listed).starts_with("echo: stopped"), "{}", h.text(&listed));
        // The whole output is in the log file.
        let log = tool.services.get("echo").unwrap().log_path.clone();
        assert!(std::fs::read_to_string(log).unwrap().contains("got ping"));
    }

    #[test]
    fn a_service_that_exits_early_reports_it() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let out = h.run(
            &tool,
            json!({"op": "start", "name": "bad", "command": "echo 'no such script' >&2; exit 3", "ready_port": 1, "timeout": 10}),
        );
        let text = h.text(&out);
        assert!(out.is_error);
        assert!(text.contains("exited (code 3) before it was ready"), "{text}");
        let Some(ToolCard::Service(card)) = &out.details.card else { panic!("no card") };
        assert_eq!((card.state.clone(), card.log.as_slice()), (ServiceState::Exited { code: Some(3) }, &["no such script".to_owned()][..]));
        assert!(text.contains("no such script"), "{text}");
        // An ended service starts again under its name.
        let out = h.run(&tool, json!({"op": "start", "name": "bad", "command": "echo fine; sleep 30"}));
        assert!(!out.is_error, "{}", h.text(&out));
        assert!(h.text(&out).contains("no readiness check"), "{}", h.text(&out));
        let restarted = h.run(&tool, json!({"op": "restart", "name": "bad", "ready_log": "fine"}));
        assert!(!restarted.is_error, "{}", h.text(&restarted));
        assert!(h.text(&restarted).starts_with("Restarted `bad`"), "{}", h.text(&restarted));
    }

    #[test]
    fn wait_blocks_until_a_line_matches_or_the_service_exits() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let services = Services::new(None);
        let tool = ServiceTool::new(services.clone());
        let command = "echo start; sleep 2; echo 'phase two'; sleep 1; echo done; exit 4";
        let out = h.run(&tool, json!({"op": "start", "name": "job", "command": command, "ready_log": "start"}));
        assert!(!out.is_error, "{}", h.text(&out));
        assert_eq!(
            services.running_note().as_deref(),
            Some("Services still running: job. Stop each one you no longer need with `service stop`.")
        );

        let matched = h.run(&tool, json!({"op": "wait", "name": "job", "until": "phase \\w+", "timeout": 20}));
        let text = h.text(&matched);
        assert!(!matched.is_error && text.starts_with("`job` printed a line matching `until` after "), "{text}");
        assert!(text.contains("phase two") && !text.contains("start\n"), "only the new output: {text}");

        let ended = h.run(&tool, json!({"op": "wait", "name": "job", "timeout": 20}));
        let text = h.text(&ended);
        assert!(!ended.is_error && text.starts_with("`job` exited with code 4.\njob: exited (code 4)"), "{text}");
        assert!(text.contains("done") && !text.contains("phase two"), "{text}");
        let Some(ToolCard::Service(card)) = &ended.details.card else { panic!("no card") };
        assert_eq!(card.state, ServiceState::Exited { code: Some(4) });
        assert_eq!(services.running_note(), None);
        // An ended service answers at once.
        let again = h.run(&tool, json!({"op": "wait", "name": "job", "until": "never", "timeout": 20}));
        assert!(h.text(&again).starts_with("`job` exited with code 4 with no line matching `until`."), "{}", h.text(&again));

        let out = h.run(&tool, json!({"op": "start", "name": "slow", "command": "echo up; sleep 30", "ready_port": 1, "ready_log": "up"}));
        assert!(!out.is_error, "{}", h.text(&out));
        let timed_out = h.run(&tool, json!({"op": "wait", "name": "slow", "timeout": 1}));
        assert!(!timed_out.is_error && h.text(&timed_out).starts_with("`slow` is still running after 1s."), "{}", h.text(&timed_out));
        assert_eq!(
            services.running_note().as_deref(),
            Some("Services still running: slow (port 1). Stop each one you no longer need with `service stop`.")
        );
        let bad = h.run(&tool, json!({"op": "wait", "name": "slow", "until": "("}));
        assert!(bad.is_error && h.text(&bad).starts_with("`until` is not a valid regex"), "{}", h.text(&bad));
    }

    #[test]
    fn readiness_by_port_waits_for_the_listener() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        // The service is `sleep`; a thread here opens the port a moment later.
        let opener = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
            thread::sleep(Duration::from_secs(3));
            drop(listener);
        });
        let out = h.run(&tool, json!({"op": "start", "name": "srv", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        assert!(!out.is_error, "{}", h.text(&out));
        assert!(h.text(&out).contains(&format!("port {port} answered")), "{}", h.text(&out));
        opener.join().unwrap();
    }

    #[test]
    fn the_registry_stops_services_when_the_session_ends() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let services = Services::new(None);
        let tool = ServiceTool::new(services.clone());
        let out = h.run(&tool, json!({"op": "start", "name": "long", "command": "sleep 60"}));
        assert!(!out.is_error, "{}", h.text(&out));
        let service = services.get("long").unwrap();
        drop(tool);
        drop(services);
        let deadline = Instant::now() + Duration::from_secs(5);
        while service.running() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
        assert!(!service.running());
    }

    /// The heartbeat file's size, a moment apart: whether the service that
    /// writes it still runs.
    fn beating(file: &Path) -> bool {
        let size = || std::fs::metadata(file).map_or(0, |meta| meta.len());
        let before = size();
        thread::sleep(Duration::from_millis(800));
        size() != before
    }

    const BEAT: &str = "while :; do echo x >> beat.txt; sleep 0.1; done";

    /// A process that exits without ending its sessions (a headless run
    /// that `exit`s, a crash path) takes its services with it. The test runs
    /// itself as that process (`DOVE_SERVICE_EXIT_CHILD`).
    #[test]
    fn services_die_with_the_process() {
        if !bash() {
            return;
        }
        if std::env::var_os("DOVE_SERVICE_EXIT_CHILD").is_some() {
            let h = Harness::new();
            let services = Services::new(None);
            let tool = ServiceTool::new(services.clone());
            let out = h.run(&tool, json!({"op": "start", "name": "beat", "command": BEAT}));
            assert!(!out.is_error, "{}", h.text(&out));
            println!("BEAT {}", h.path("beat.txt").display());
            // Neither the registry nor its services are dropped.
            std::mem::forget(services);
            std::mem::forget(tool);
            std::process::exit(0);
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["tools::service::tests::services_die_with_the_process", "--exact", "--nocapture", "--test-threads=1"])
            .env("DOVE_SERVICE_EXIT_CHILD", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        let file = stdout.lines().find_map(|line| line.split_once("BEAT ").map(|(_, path)| path)).unwrap_or_else(|| panic!("{stdout}"));
        let file = PathBuf::from(file.trim());
        assert!(file.exists(), "the service ran: {}", file.display());
        thread::sleep(Duration::from_millis(300));
        let alive = beating(&file);
        let root = file.parent().unwrap();
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(format!("{}-artifacts", root.display()));
        assert!(!alive, "the service outlived its process");
    }

    #[test]
    fn feeds_replay_then_follow_and_lines_split_on_carriage_returns() {
        let mut state = State::default();
        state.push_line("10%\r50%\r100% done\r");
        state.push_line("\x1b[32mgreen\x1b[0m");
        let lines: Vec<&str> = state.lines_from(0).map(|(_, line)| line).collect();
        assert_eq!(lines, ["100% done", "green"]);
        if !bash() {
            return;
        }
        let h = Harness::new();
        let watched = Arc::new(Mutex::new(Vec::<ServiceFeed>::new()));
        struct Watch(Arc<Mutex<Vec<ServiceFeed>>>);
        impl ServiceWatch for Watch {
            fn started(&self, service: ServiceFeed) {
                self.0.lock().unwrap().push(service);
            }
        }
        let tool = ServiceTool::new(Services::new(Some(Arc::new(Watch(watched.clone())))));
        let out = h.run(&tool, json!({"op": "start", "name": "w", "command": "echo one; read x; echo two", "ready_log": "one"}));
        assert!(!out.is_error, "{}", h.text(&out));
        let feed = watched.lock().unwrap()[0].clone();
        assert_eq!(feed.name(), "w");
        let (replay, events) = feed.subscribe();
        assert!(String::from_utf8_lossy(&replay).contains("one"));
        feed.write(b"go\n").unwrap();
        let mut seen = Vec::new();
        while let Ok(event) = events.recv_timeout(Duration::from_secs(10)) {
            let exited = matches!(event, FeedEvent::Exited(_));
            seen.push(event);
            if exited {
                break;
            }
        }
        assert!(seen.iter().any(|event| matches!(event, FeedEvent::Output(bytes) if String::from_utf8_lossy(bytes).contains("two"))));
        assert_eq!(seen.last(), Some(&FeedEvent::Exited(Some(0))));
    }
}
