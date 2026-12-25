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
    process::{Child, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use dove_agent_model::{ServiceCard, ServiceState, ToolCard};
use dove_llm::{Json, ToolSpec};
use dove_os::process::{Census, ProcessTree, Stdin};
use regex::Regex;
use serde_json::json;

use super::{
    Scratch, Tier, Tool, ToolCx, ToolOutput, ToolTier,
    bash::{PreparedCommand, ScriptFile, keys_removed, session_command, shell},
    util,
    waiting::{FirstPage, Limits, Lookout, Reach, WaitReason, first_page},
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
/// How long a server whose port closed the first request's connection
/// without a word is given to exit, before the port counts as ready: the
/// request may have killed it.
const HUNG_UP: Duration = Duration::from_millis(500);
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
a `name`, else list. Runs in the bash shell; use it instead of backgrounding with `&`.\n\
start and wait also end when the service stops for a person: it asked a question and waits for the answer (the \
result quotes it: answer with send, or restart it so that it doesn't ask), or it has printed nothing and done no \
work for a minute (stalled; reported once per silence, wait again to keep waiting). Treat either like a failure: \
read what it says, get past it, fix the cause.\n\
On Windows they end the same way when the service shows a dialog: a message box, an assertion, an installer's page, \
whatever else it prints meanwhile. The result has the dialog's title, text and buttons and a picture of it: get the \
button that fits pressed (with the computer tool, if you have it, else by the user), or stop the service, and fix what \
it reports. Windows' administrator prompt \
is not a window of the service: one waiting for it is reported as stalled, as is a program stopped at a dialog on \
macOS and Linux, where no window is looked at.\n\
With `ready_port`, start also asks the server for `/` (one `GET`, on localhost) once the port answers and says its \
first response (`GET http://localhost:5173/ → 200 OK`). A 5xx fails the start with the error page's message, though \
the service keeps running: read it, fix the cause, restart. For a port that is not a web server (a database, a \
custom TCP server), pass `ready_http: false`: nothing is sent to it. restart takes `ready_http` too, and keeps the \
start's otherwise. A start readied by `ready_log`, or with no check, gets no such request.";

/// How a start is kept from asking the port for its first page, in the
/// words of every result that names that request.
const SKIP_REQUEST: &str = "`ready_http: false` skips that request";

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
    Running {
        up: Duration,
    },
    /// It ended on its own, with its exit code when it had one.
    Exited {
        code: Option<i32>,
        after: Duration,
    },
    /// `stop` (or a restart, or the user) ended it.
    Stopped {
        after: Duration,
    },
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

    /// The processes it runs now: its shell and what that started (a
    /// server the shell forked, which may outlive it). Only its own pid
    /// where they can't be listed.
    pub fn pids(&self) -> Vec<u32> {
        self.0.tree.census().map_or_else(|| vec![self.0.pid], |census| census.pids)
    }

    /// The port it was started to serve on, when the start named one.
    pub fn port(&self) -> Option<u16> {
        self.0.spec.port
    }

    /// The agent that started it: a Flock worker's name, `None` for the
    /// session's own agent (its lead).
    pub fn agent(&self) -> Option<&str> {
        self.0.spec.agent.as_deref()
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

    /// What it was last found waiting for and still is (it runs, and has
    /// neither printed nor been sent anything since, or the dialog it was
    /// found showing is still up and says the same), as a card's state.
    pub fn waits(&self) -> Option<ServiceState> {
        self.0.lock().waiting().map(WaitReason::card)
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
    /// Whether `port` is asked for its first page once it answers.
    http: bool,
    ready_log: Option<String>,
    env: Vec<(String, String)>,
    /// The session's scratch folder, its temp folder.
    scratch: Option<Arc<Scratch>>,
    /// The agent that started it: a Flock worker's name, `None` for the
    /// session's own agent.
    agent: Option<String>,
}

/// A started service (running or ended).
struct Service {
    name: String,
    spec: Spec,
    pid: u32,
    started: Instant,
    tree: ProcessTree,
    /// Its stdin; `None` once it ended, and for a command `bash` started
    /// (whose stdin was closed all along).
    stdin: Mutex<Option<Stdin>>,
    /// `bash` started it and handed it over (a server it ran in the
    /// foreground, a command gone silent): it ends with the task's turn
    /// ([`Services::stop_kept`]), not only with the session.
    kept: bool,
    /// When its silence counts as waiting for someone.
    limits: Limits,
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
    /// How much it has printed in all, and which stream last (0 stdout,
    /// 1 stderr).
    printed: u64,
    last_stream: usize,
    /// What a wait last found it waiting for, and how much it had printed
    /// then: said once, and true until it prints or is sent something.
    told: Option<(WaitReason, u64)>,
    /// What it printed since it was last sent something, as a wait judges
    /// it; `None` until then.
    heard: Option<Heard>,
    /// Its readiness check passed: from then on, sitting idle is what it
    /// is for (a server between requests), never a stall.
    ready: bool,
    /// The dialog it was last said to show: held for as long as its
    /// window is up and says the same, whatever the service prints.
    dialog: Option<WaitReason>,
    /// Ended by `stop` (or `restart`).
    stopped: bool,
    /// Temporary script file for a long command, removed once it exits.
    script: Option<ScriptFile>,
}

impl State {
    fn total(&self) -> u64 {
        self.first + self.lines.len() as u64
    }

    fn push_line(&mut self, line: &str) {
        self.lines.push_back(clean_line(line));
        if self.lines.len() > MAX_LINES {
            self.lines.pop_front();
            self.first += 1;
        }
    }

    /// Lines numbered `from..` that are still kept.
    fn lines_from(&self, from: u64) -> impl Iterator<Item = (u64, &str)> {
        let skip = from.saturating_sub(self.first) as usize;
        self.lines.iter().enumerate().skip(skip).map(|(ix, line)| (self.first + ix as u64, line.as_str()))
    }

    /// The line the stream that printed last left unfinished, from byte
    /// `from` of it, as a prompt is, without colors.
    fn open_line(&self, from: usize) -> Option<String> {
        let open = self.partial[self.last_stream][from..].trim_end_matches('\r');
        let open = dove_build::ansi::strip(open.rsplit('\r').next().unwrap_or(open));
        (!open.trim().is_empty()).then(|| open.into_owned())
    }

    /// The end of the output a wait judges: the unfinished line, else the
    /// last line with its line end. Once it was sent something, only what
    /// it printed since: the question that was answered is no question it
    /// waits on, though it is still on screen (a pipe echoes nothing, not
    /// even the line end) and what it prints next goes on its line.
    fn tail(&self) -> String {
        let Some(heard) = &self.heard else {
            let last = || self.lines.iter().rev().find(|line| !line.trim().is_empty());
            return self.open_line(0).unwrap_or_else(|| last().map_or_else(String::new, |line| format!("{line}\n")));
        };
        self.open_line(heard.open[self.last_stream])
            .unwrap_or_else(|| heard.line.as_ref().map_or_else(String::new, |line| format!("{line}\n")))
    }

    /// What it was last found waiting for, while that still holds: it
    /// runs, and a dialog it showed is still up and says the same, or it
    /// has printed nothing since a question or a silence.
    fn waiting(&self) -> Option<&WaitReason> {
        if self.exit.is_some() {
            return None;
        }
        let told = || self.told.as_ref().filter(|(_, printed)| *printed == self.printed).map(|(reason, _)| reason);
        self.dialog.as_ref().filter(|dialog| dialog.holds()).or_else(told)
    }
}

/// What a service printed since it was last sent something.
struct Heard {
    /// How much of each stream's unfinished line it had printed by then
    /// (bytes of `State::partial`); 0 once that line ended.
    open: [usize; 2],
    /// The last line it finished since with anything on it, without what
    /// it printed before.
    line: Option<String>,
}

impl Heard {
    /// Stream `stream` finished `line`, its unfinished line and the rest.
    fn finished(&mut self, stream: usize, line: &str) {
        let since = clean_line(&line[std::mem::take(&mut self.open[stream])..]);
        if !since.trim().is_empty() {
            self.line = Some(since);
        }
    }
}

/// A line of output as it is kept: a bare `\r` rewrites the line (progress
/// bars), so what follows the last one, without colors, cut to
/// [`MAX_LINE`].
fn clean_line(line: &str) -> String {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line = line.rsplit('\r').next().unwrap_or(line);
    let plain = dove_build::ansi::strip(line);
    util::truncate_chars(&plain, MAX_LINE).0.into_owned()
}

impl Service {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn running(&self) -> bool {
        self.lock().exit.is_none()
    }

    fn write_stdin(&self, bytes: &[u8]) -> std::io::Result<()> {
        let stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pipe) = stdin.as_ref() else {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "the service's stdin is closed"));
        };
        // What it waited for is answered now, as far as anyone can tell.
        let mut state = self.lock();
        state.told = None;
        state.heard = Some(Heard { open: [state.partial[0].len(), state.partial[1].len()], line: None });
        drop(state);
        pipe.write_all(bytes)
    }

    /// What the service is waiting for, when `lookout` finds it waiting
    /// for someone: asked on every turn of a wait's loop, which ends at
    /// `deadline`. A dialog is reported once, whatever the service prints
    /// and whatever was said of it before; a question or a silence once
    /// per silence: the wait after that one waits. With `stall` false a
    /// plain stall is no reason (the wait was told how long to last); a
    /// service that passed its readiness check never stalls.
    fn waits(&self, lookout: &mut Lookout, deadline: Instant, stall: bool) -> Option<WaitReason> {
        if !self.running() {
            return None;
        }
        // No lock is held while a window is read, and no pipe.
        let quiet = self.lock().last_output.unwrap_or(self.started).elapsed();
        if let Some(reason) = lookout.dialog(&self.tree, quiet, Some(deadline)) {
            reason.said();
            self.lock().dialog = Some(reason.clone());
            return Some(reason);
        }
        let state = self.lock();
        let quiet = state.last_output.unwrap_or(self.started).elapsed();
        // Said already, and it still holds: nothing more to look for.
        if state.exit.is_some() || state.waiting().is_some() || !lookout.due(quiet) {
            return None;
        }
        let (tail, printed) = (state.tail(), state.printed);
        let stall = stall && !state.ready;
        drop(state);
        // A `send` under way holds the pipe: look without it.
        let stdin = self.stdin.try_lock().ok();
        let reason = lookout.look(&self.tree, stdin.as_deref().and_then(Option::as_ref), quiet, &tail)?;
        drop(stdin);
        if !stall && matches!(reason, WaitReason::Stalled { .. }) {
            return None;
        }
        let mut state = self.lock();
        // It printed while it was looked at: not waiting.
        (state.printed == printed).then(|| {
            state.told = Some((reason.clone(), printed));
            reason
        })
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
                    state.printed += bytes.len() as u64;
                    state.last_stream = stream;
                }
                let excess = state.raw.len().saturating_sub(MAX_RAW);
                state.raw.drain(..excess);
                state.subscribers.retain(|subscriber| subscriber.send(FeedEvent::Output(bytes.to_vec())).is_ok());
                let text = String::from_utf8_lossy(bytes);
                let mut partial = std::mem::take(&mut state.partial[stream]);
                partial.push_str(&text);
                let mut rest = partial.as_str();
                while let Some(end) = rest.find('\n') {
                    if let Some(heard) = state.heard.as_mut() {
                        heard.finished(stream, &rest[..end]);
                    }
                    state.push_line(&rest[..end]);
                    rest = &rest[end + 1..];
                }
                state.partial[stream] = rest.to_owned();
            }
            None => {
                let partial = std::mem::take(&mut state.partial[stream]);
                if let Some(heard) = state.heard.as_mut() {
                    heard.finished(stream, &partial);
                }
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
        state.script = None;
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
            state = self.changed.wait_timeout(state, POLL).unwrap_or_else(PoisonError::into_inner).0;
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

    /// Its card in `state`: the last lines of its output (the unfinished
    /// one too: a question is one), then what a dialog it shows says;
    /// when it started.
    fn card(&self, state: ServiceState, ready_in: Option<Duration>) -> ToolCard {
        let lines = self.lock();
        let open = lines.open_line(0);
        let mut log: Vec<String> = open
            .iter()
            .chain(lines.lines.iter().rev())
            .filter(|line| !line.trim().is_empty())
            .take(CARD_LINES)
            .map(|line| util::truncate_chars(line.trim_end(), CARD_LINE_CHARS).0.into_owned())
            .collect();
        log.reverse();
        log.extend(lines.waiting().and_then(|reason| reason.card_line(CARD_LINE_CHARS)));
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

    /// What its card shows after a wait: how it ended, what it is waiting
    /// for, else that it runs.
    fn shown_state(&self) -> ServiceState {
        let waiting = || self.lock().waiting().map(WaitReason::card);
        self.ended_state().or_else(waiting).unwrap_or(ServiceState::Running)
    }

    /// Whether it worked (CPU time, a new process, output) since the
    /// returned closure was last asked; `false` when first asked.
    fn worked(&self) -> impl FnMut() -> bool + '_ {
        let mut last: Option<(Option<Census>, Instant, u64)> = None;
        move || {
            let (census, now, printed) = (self.tree.census(), Instant::now(), self.lock().printed);
            let worked = last.as_ref().is_some_and(|(before, at, had)| {
                let busy = census
                    .as_ref()
                    .zip(before.as_ref())
                    .is_some_and(|(census, before)| census.worked_since(before, now.duration_since(*at)));
                printed != *had || busy
            });
            last = Some((census, now, printed));
            worked
        }
    }

    /// Whether it ends within `limit`.
    fn ends_within(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        let mut state = self.lock();
        while state.exit.is_none() && Instant::now() < deadline {
            state = self.changed.wait_timeout(state, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        state.exit.is_some()
    }

    /// What it was found waiting for and still is, else [`quiet_note`]
    /// for it: a line after its status line, or nothing.
    fn quiet_line(&self) -> String {
        let state = self.lock();
        let since = state.last_output.unwrap_or(self.started);
        match state.waiting() {
            // Its silence has gone on since it was found.
            Some(WaitReason::Stalled { reading, .. }) => {
                let now = WaitReason::Stalled { quiet: since.elapsed(), reading: *reading };
                return format!("\n{}", now.says("It"));
            }
            Some(reason) => return format!("\n{}", reason.says("It")),
            None => {}
        }
        let running = state.exit.is_none();
        let ready = state.ready;
        drop(state);
        let checked = ready || self.spec.port.is_some() || self.spec.ready_log.is_some();
        quiet_note(&self.name, running && !checked, since.elapsed()).map_or_else(String::new, |note| format!("\n{note}"))
    }
}

/// `1m05s`, `12s`, `2h03m`.
pub(crate) fn duration(elapsed: Duration) -> String {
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
    /// When a silent service counts as waiting for someone.
    limits: Limits,
}

impl Services {
    pub fn new(watch: Option<Arc<dyn ServiceWatch>>) -> Arc<Self> {
        Self::with_limits(watch, Limits::default())
    }

    /// [`Self::new`] with other `limits` than the defaults (tests: short
    /// ones).
    pub fn with_limits(watch: Option<Arc<dyn ServiceWatch>>, limits: Limits) -> Arc<Self> {
        Arc::new(Self { map: Mutex::default(), watch, limits })
    }

    /// When a silent command of the session counts as waiting for someone.
    pub(crate) fn limits(&self) -> Limits {
        self.limits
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
        self.running().map(|running| format!("Services still running: {running}. Stop each one you no longer need with `service stop`."))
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

    /// The task's turn is over: so are the commands `bash` handed over as
    /// services, which the agent never chose to keep running (a server it
    /// started in the foreground, a command gone silent). What it started
    /// with `service` runs on until the session ends.
    pub fn stop_kept(&self) {
        for service in self.map().values().filter(|service| service.kept && service.running()) {
            log::info!("the task's turn ended with `{}` running on from `bash`; stopping it", service.name);
            service.lock().stopped = true;
            service.tree.kill();
        }
    }
}

impl Drop for Services {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// Start `spec` as service `name`.
fn spawn(name: &str, spec: Spec, artifacts_dir: &Path, limits: Limits) -> Result<Arc<Service>, String> {
    let (reader, stdin) = Stdin::pipe().map_err(|error| format!("Failed to start the command: {error}"))?;
    let PreparedCommand { command: mut process, script } =
        session_command(shell(), &spec.command, spec.scratch.as_deref(), Some(artifacts_dir));
    process.current_dir(&spec.cwd).stdin(reader).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (key, value) in &spec.env {
        process.env(key, value);
    }
    ProcessTree::prepare(&mut process);
    let mut child = process.spawn().map_err(|error| format!("Failed to start {}: {error}", shell().program.display()))?;
    // The command's own handle on the reading end of stdin goes with it:
    // the service's processes hold the only ones.
    drop(process);
    let tree = match ProcessTree::adopt(&child) {
        Ok(tree) => tree,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Failed to start the command: {error}"));
        }
    };
    let service = Service::new(name, spec, child.id(), Instant::now(), tree, Some(stdin), script, artifacts_dir, limits);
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
    supervise(&service, child, readers)?;
    Ok(service)
}

impl Service {
    /// The service `name` for the process `pid`, started at `started` as
    /// `tree`, with a log file of its own under `artifacts_dir`. Its
    /// output and its end are the caller's to deliver ([`supervise`]).
    fn new(
        name: &str,
        spec: Spec,
        pid: u32,
        started: Instant,
        tree: ProcessTree,
        stdin: Option<Stdin>,
        script: Option<ScriptFile>,
        artifacts_dir: &Path,
        limits: Limits,
    ) -> Arc<Self> {
        let kept = stdin.is_none();
        let _ = std::fs::create_dir_all(artifacts_dir);
        let slug: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis());
        let log_path = artifacts_dir.join(format!("service-{slug}-{stamp}.log"));
        let log = File::create(&log_path).ok();
        let service = Arc::new(Service {
            name: name.to_owned(),
            pid,
            started,
            tree,
            stdin: Mutex::new(stdin),
            kept,
            limits,
            log_path,
            state: Mutex::new(State { log, script, ..State::default() }),
            changed: Condvar::new(),
            spec,
        });
        // Killed when dove exits, even past the sessions' teardown
        // (`process::exit`, a session never closed).
        service.tree.kill_at_exit();
        service
    }
}

/// Wait for `child`, the process of `service`, on a thread of its own:
/// when it exits, whatever it left behind ends too, the `readers` of its
/// output finish, and the service has ended.
fn supervise(service: &Arc<Service>, mut child: Child, readers: Vec<thread::JoinHandle<()>>) -> Result<(), String> {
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
        .map(drop)
        .map_err(|error| {
            // Nobody will wait for it: it must not run on unwatched, its
            // output's readers keeping the service alive.
            service.tree.kill();
            format!("Failed to watch the service: {error}")
        })
}

/// A command `bash` started that is still running, with what it takes to
/// go on following it.
pub(crate) struct Running {
    pub child: Child,
    pub tree: ProcessTree,
    pub started: Instant,
    /// What its pipes deliver from here on: the stream (0 stdout, 1
    /// stderr) and the bytes.
    pub output: mpsc::Receiver<(usize, Vec<u8>)>,
    /// Temporary script file for a long command, kept alive until the service ends.
    pub script: Option<ScriptFile>,
}

/// Why `bash` stopped waiting for a command it hands over as a service.
pub(crate) enum Handover {
    /// It waits for someone (or looks stalled).
    Waiting(WaitReason),
    /// It is a server up and waiting for requests, on `port` when known.
    Serving { port: Option<u16> },
}

impl Services {
    /// Take over `command`, which `bash` started in `cwd` and stopped
    /// waiting for: it runs on as a service, named after its program, so
    /// the agent can wait for it, read it or stop it. `why` is why `bash`
    /// stopped waiting and `printed` its output so far; its stdin stays
    /// closed. Returns the service's name.
    pub(crate) fn adopt(
        &self,
        command: &str,
        cwd: &Path,
        running: Running,
        why: Handover,
        printed: &str,
        cx: &ToolCx,
    ) -> Result<String, String> {
        let Running { child, tree, started, output, script } = running;
        let spec = Spec {
            command: command.to_owned(),
            cwd: cwd.to_path_buf(),
            port: match why {
                Handover::Serving { port } => port,
                Handover::Waiting(_) => None,
            },
            http: false,
            ready_log: None,
            env: cx.env.to_vec(),
            scratch: cx.scratch.cloned(),
            agent: cx.agent.map(str::to_owned),
        };
        let mut map = self.map();
        // Its program is the first word that sets no variable (`CI=1 npm test`).
        let sets = |word: &str| {
            word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        };
        let base = default_name(command.split_whitespace().find(|word| !sets(word)).unwrap_or(command));
        let name = (1usize..)
            .map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") })
            .find(|name| !map.get(name).is_some_and(|service| service.running()))
            .unwrap_or(base);
        let service = Service::new(&name, spec, child.id(), started, tree, None, script, cx.artifacts_dir, self.limits);
        // As if it had been a service all along: its output so far, last
        // printed when it was, and already said to be waiting, or ready.
        let quiet = match &why {
            Handover::Waiting(WaitReason::Stalled { quiet, .. }) => *quiet,
            _ => Duration::ZERO,
        };
        service.output(0, Some(printed.as_bytes()));
        let mut state = service.lock();
        state.last_output = Instant::now().checked_sub(quiet);
        match why {
            Handover::Waiting(reason @ WaitReason::Dialog { .. }) => state.dialog = Some(reason),
            Handover::Waiting(reason) => state.told = Some((reason, state.printed)),
            Handover::Serving { .. } => state.ready = true,
        }
        drop(state);
        let follower = service.clone();
        let reader = thread::Builder::new()
            .name("dove-service-pipe".into())
            .spawn(move || {
                for (stream, bytes) in output {
                    follower.output(stream, Some(&bytes));
                }
                follower.output(0, None);
                follower.output(1, None);
            })
            .map_err(|error| format!("Failed to follow the command: {error}"))?;
        supervise(&service, child, vec![reader])?;
        map.insert(name.clone(), service.clone());
        drop(map);
        if let Some(watch) = &self.watch {
            watch.started(ServiceFeed(service));
        }
        Ok(name)
    }
}

enum Readiness {
    Ready(String),
    /// No check was asked for: it kept running for [`SETTLE`].
    Settled,
    /// It ended before it was ready; `asked`: right after dove's request
    /// for its first page, on that port.
    Exited {
        asked: Option<u16>,
    },
    TimedOut,
    /// It stopped for a person before it was ready.
    Waiting(WaitReason),
    Aborted,
}

/// Wait until `service` is ready (or ended, or `timeout` passed), streaming
/// its new lines to `progress`.
fn wait_ready(service: &Service, timeout: Duration, stall: bool, cx: &ToolCx) -> Readiness {
    let ready_log = service.spec.ready_log.as_deref().and_then(|pattern| Regex::new(pattern).ok());
    let check = ready_log.is_some() || service.spec.port.is_some();
    let started = Instant::now();
    let deadline = started + if check { timeout } else { SETTLE.min(timeout) };
    let watched = watch(service, 0, ready_log.as_ref(), service.spec.port, deadline, stall, ServiceState::Starting, cx);
    let waited = duration(started.elapsed());
    match watched {
        Watched::Matched(line) => Readiness::Ready(format!("log matched after {waited}: {line}")),
        Watched::PortAnswered(port) if !service.spec.http => Readiness::Ready(format!("port {port} answered after {waited}")),
        // A port that answers is not a page that works: its first response
        // is part of the answer, and a 5xx fails the start.
        Watched::PortAnswered(port) => {
            let answered = format!("port {port} answered after {waited}");
            let asked = Instant::now();
            match first_page(port, deadline, &mut service.worked(), &|| cx.abort.is_aborted()) {
                FirstPage::Error(reason) => Readiness::Waiting(reason),
                FirstPage::Answered(said) => Readiness::Ready(format!("{answered}; {said}")),
                // A request that kills the server (an exception nothing
                // catches) looks like this for the moment it takes to die.
                FirstPage::HungUp if service.ends_within(HUNG_UP) => Readiness::Exited { asked: Some(port) },
                // What isn't a web server got a request it didn't expect,
                // and may say so in its log: the result names the request.
                FirstPage::HungUp => {
                    Readiness::Ready(format!("{answered}; it closed the connection on dove's `GET /` without an answer ({SKIP_REQUEST})"))
                }
                FirstPage::NotHttp => Readiness::Ready(format!("{answered}; its answer to dove's `GET /` was not HTTP ({SKIP_REQUEST})")),
                // Given up on: a port that is no web server, or one busy
                // for long. The wait for it is said, with how to skip it.
                FirstPage::Silent => Readiness::Ready(format!(
                    "{answered}; it sent nothing back to dove's `GET /` (sent to see its first page) in {}, so that \
                     page was not checked ({SKIP_REQUEST})",
                    duration(asked.elapsed())
                )),
            }
        }
        Watched::Exited => Readiness::Exited { asked: None },
        Watched::Deadline if check => Readiness::TimedOut,
        Watched::Deadline => Readiness::Settled,
        Watched::Waiting(reason) => Readiness::Waiting(reason),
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
    /// The service waits for someone ([`Service::waits`]).
    Waiting(WaitReason),
    Aborted,
}

/// Follow `service`'s output from line `from` until a line matches `until`,
/// `port` answers, it ends, it stops for a person, `deadline` passes or the
/// call is aborted, streaming its new lines to `progress` (with its card,
/// in `shown`). `stall`: a plain stall ends it too (the call named no
/// deadline of its own).
fn watch(
    service: &Service,
    from: u64,
    until: Option<&Regex>,
    port: Option<u16>,
    deadline: Instant,
    stall: bool,
    shown: ServiceState,
    cx: &ToolCx,
) -> Watched {
    let mut scanned = from;
    let mut next_port_check = Instant::now();
    let mut lookout = Lookout::new(service.limits);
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
        if let Some(reason) = service.waits(&mut lookout, deadline, stall) {
            return Watched::Waiting(reason);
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
    let pool: Vec<&str> =
        state.lines_from(from).map(|(_, line)| line).filter(|line| grep.is_none_or(|regex| regex.is_match(line))).collect();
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
            description: format!("{DESCRIPTION}\n{}", keys_removed()),
            parameters: json!({
                "type": "object",
                "properties": {
                    "op": { "enum": ["start", "logs", "wait", "send", "restart", "stop", "list"] },
                    "name": { "type": "string" },
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "ready_port": { "type": "integer" },
                    "ready_log": { "type": "string" },
                    "ready_http": { "type": "boolean" },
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
            }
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
            return util::err(format!("Service `{name}` is already running ({}); use op restart, or stop it first.", service.spec.command));
        }
        let Some(command) = util::str_arg(args, "command").filter(|command| !command.trim().is_empty()) else {
            return util::err("`command` is required to start a service.");
        };
        let cwd =
            util::str_arg(args, "cwd").filter(|cwd| !cwd.trim().is_empty()).map_or_else(|| cx.cwd.to_path_buf(), |cwd| cx.resolve(cwd));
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
            http: util::bool_arg(args, "ready_http") != Some(false),
            ready_log: ready_log.map(str::to_owned),
            env: cx.env.to_vec(),
            scratch: cx.scratch.cloned(),
            agent: cx.agent.map(str::to_owned),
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
        if let Some(http) = util::bool_arg(args, "ready_http") {
            spec.http = http;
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
        let service = match spawn(name, spec, cx.artifacts_dir, self.services.limits) {
            Ok(service) => service,
            Err(error) => return util::err(error),
        };
        self.services.map().insert(name.to_owned(), service.clone());
        if let Some(watch) = &self.services.watch {
            watch.started(ServiceFeed(service.clone()));
        }
        (cx.card)(service.card(ServiceState::Starting, None));
        let timeout = timeout_secs(args, DEFAULT_READY_SECS);
        let readiness = wait_ready(&service, Duration::from_secs(timeout), !names_timeout(args), cx);
        // A port that answers with an error page passed the check too: a
        // server sits idle between requests, whatever it serves.
        if matches!(readiness, Readiness::Ready(_) | Readiness::Waiting(WaitReason::ServesError { .. })) {
            service.lock().ready = true;
        }
        let waited = service.started.elapsed();
        let (headline, is_error) = match &readiness {
            Readiness::Ready(how) => (format!("{verb} `{name}` (pid {}): ready, {how}.", service.pid), false),
            Readiness::Settled => {
                (format!("{verb} `{name}` (pid {}); running after {} (no readiness check given).", service.pid, duration(SETTLE)), false)
            }
            Readiness::Exited { asked } => {
                let code = service.lock().exit.flatten().map_or_else(|| "no code".to_owned(), |code| format!("code {code}"));
                let after = asked.map_or_else(String::new, |port| {
                    format!(", right after dove's `GET /` to port {port} (sent to see its first page; {SKIP_REQUEST})")
                });
                (format!("`{name}` exited ({code}) before it was ready{after}."), true)
            }
            Readiness::TimedOut => (
                format!("`{name}` (pid {}) is not ready after {timeout}s; it is still running. Read its logs, or stop it.", service.pid),
                true,
            ),
            Readiness::Waiting(reason) => {
                let checked = service.spec.port.is_some() || service.spec.ready_log.is_some();
                let unready = if checked { ", but it is not ready" } else { "" };
                let next = reason.next(Reach::Service(name));
                // A question or a dialog is in the way of its start; a
                // silence may not be.
                let asked = !matches!(reason, WaitReason::Stalled { .. });
                (format!("{verb} `{name}` (pid {}){unready}. {}\n{next}", service.pid, reason.says("It")), asked)
            }
            Readiness::Aborted => (format!("Stopped waiting for `{name}`; it is still running."), true),
        };
        let body = render_lines(&service, None, None, DEFAULT_TAIL);
        let text = format!("{headline}\n{}\nlog: {}\n{body}", service.status_line(), util::slash(&service.log_path));
        let state = match &readiness {
            Readiness::Ready(_) => ServiceState::Ready,
            Readiness::Settled => ServiceState::Running,
            Readiness::Exited { .. } => service.ended_state().unwrap_or(ServiceState::Exited { code: None }),
            Readiness::TimedOut | Readiness::Aborted => ServiceState::NotReady,
            Readiness::Waiting(reason) => reason.card(),
        };
        let ready_in = matches!(readiness, Readiness::Ready(_)).then_some(waited);
        let mut output = if is_error { util::err(text) } else { util::ok(text) };
        output.details.card = Some(service.card(state, ready_in));
        if let Readiness::Waiting(reason) = &readiness {
            reason.show(cx, &mut output);
        }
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
    /// stops for a person or `timeout` passes; then how it went and the
    /// output since the last read.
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
        let watched = watch(&service, from, until.as_ref(), None, deadline, !names_timeout(args), ServiceState::Running, cx);
        let waited = duration(started.elapsed());
        let unmatched = if until.is_some() { " with no line matching `until`" } else { "" };
        let mut waiting = None;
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
            // A question or a dialog is a failure of the wait, to act on; a
            // stall is news about a service that may be fine.
            Watched::Waiting(reason) => {
                let said = format!("{}\n{}", reason.says(&format!("`{name}`")), reason.next(Reach::Service(name)));
                let failed = !matches!(reason, WaitReason::Stalled { .. });
                waiting = Some(reason);
                (said, failed)
            }
            Watched::PortAnswered(_) | Watched::Aborted => (format!("Stopped waiting for `{name}`; it is still running."), true),
        };
        let body = render_lines(&service, Some(from), None, DEFAULT_TAIL);
        // The headline of a wait that found it waiting says so already.
        let note = if waiting.is_some() { String::new() } else { service.quiet_line() };
        let text = format!("{headline}\n{}{note}\n{body}", service.status_line());
        let mut output = if is_error { util::err(text) } else { util::ok(text) };
        output.details.card = Some(service.card(service.shown_state(), None));
        if let Some(reason) = &waiting {
            reason.show(cx, &mut output);
        }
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

/// Whether the call says itself how long to wait.
fn names_timeout(args: &Json) -> bool {
    util::num_arg(args, "timeout").is_some_and(|secs| secs.is_finite() && secs > 0.0)
}

fn model_line(command: &str) -> &str {
    command.trim().lines().next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tools::{
        bash::ShellKind,
        testing::Harness,
        waiting::testing::{FAST, FAST_PROMPTS, PATIENT, SLEEPS, WORKS, asks, asks_twice},
    };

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
        assert!(
            missing.is_error
                && text.starts_with(
                    "`name` is required for op `stop`: the service's, e.g. {\"op\": \"stop\", \"name\": \"web\"}. None started yet."
                ),
            "{text}"
        );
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
        let polls = [
            json!({ "op": "list" }),
            json!({ "op": "logs", "name": "baseline" }),
            json!({ "op": "wait", "name": "baseline", "timeout": 1 }),
        ];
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
        let (reserved, port) = reserved_port();
        // The service is `sleep`; a thread here opens the port a moment
        // later, and never takes a connection: a port that says nothing.
        let (opened, at) = mpsc::channel();
        let opener = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            let listener = open(reserved);
            opened.send(Instant::now()).unwrap();
            thread::sleep(Duration::from_secs(3));
            drop(listener);
        });
        let out = h.run(&tool, json!({"op": "start", "name": "srv", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        let waited = at.recv().unwrap().elapsed();
        let text = h.text(&out);
        assert!(!out.is_error, "{text}");
        let headline = text.lines().next().unwrap();
        assert!(headline.contains(&format!("ready, port {port} answered after ")), "{text}");
        // The request it got and how long it was waited for are said, with
        // how to start without it.
        assert!(headline.contains("s; it sent nothing back to dove's `GET /` (sent to see its first page) in "), "{text}");
        assert!(headline.ends_with("s, so that page was not checked (`ready_http: false` skips that request)."), "{text}");
        assert!(waited >= Duration::from_secs(1), "the second of silence was waited out: {waited:?}");
        opener.join().unwrap();
    }

    /// A port of 127.0.0.1 held for a server of this test before it opens:
    /// bound and not listening, so a connection is refused, as to a port
    /// nobody holds, and no other socket is given the port in the meantime.
    /// [`open`] starts listening on it. The socket, and its port.
    fn reserved_port() -> (socket2::Socket, u16) {
        let socket = reserve(0);
        let port = socket.local_addr().unwrap().as_socket().unwrap().port();
        (socket, port)
    }

    /// A socket bound to `port` of 127.0.0.1 (a free one for 0), not
    /// listening yet.
    fn reserve(port: u16) -> socket2::Socket {
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        // As `TcpListener::bind` does on Unix: the port can be bound again
        // while the connections an earlier listener took are still closing
        // (TIME_WAIT). Linux allows that only when the earlier socket had
        // the flag too, and its connections inherit it, so every socket
        // here sets it. Windows binds again without the flag, and there it
        // would let another socket take the port from this one.
        #[cfg(not(windows))]
        socket.set_reuse_address(true).unwrap();
        socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)).into()).unwrap();
        socket
    }

    /// The server's port opens: connections to it are taken from now on.
    fn open(reserved: socket2::Socket) -> std::net::TcpListener {
        reserved.listen(128).unwrap();
        reserved.into()
    }

    /// A server in this process whose port opens 500 ms from now, as a
    /// service's would a moment after its start (the service itself is
    /// `sleep`): each connection gets `answer` once it sent a request.
    /// The port, and when it opened.
    fn opens_soon(answer: Vec<u8>) -> (u16, mpsc::Receiver<Instant>) {
        use std::io::{BufRead, BufReader};
        let (reserved, port) = reserved_port();
        let (opened, at) = mpsc::channel();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            let listener = open(reserved);
            let _ = opened.send(Instant::now());
            for mut stream in listener.incoming().flatten() {
                let answer = answer.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    // The check that the port answers connects and says nothing.
                    if reader.read_line(&mut request).unwrap_or_default() == 0 {
                        return;
                    }
                    while reader.read_line(&mut String::new()).is_ok_and(|read| read > 2) {}
                    let _ = stream.write_all(&answer);
                });
            }
        });
        (port, at)
    }

    fn http(status: &str, kind: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
            .into_bytes()
    }

    /// Done-when case 3 of #113, on the server's side: the port answers,
    /// and the page is the framework's error page.
    #[test]
    fn a_server_whose_first_page_is_an_error_fails_the_start_with_its_message() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        // The page Express 5.3 answers with when a handler throws.
        let page = include_str!("waiting/recorded/express-500.html");
        let (port, _opened) = opens_soon(http("500 Internal Server Error", "text/html; charset=utf-8", page));
        let out = h.run(&tool, json!({"op": "start", "name": "web", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        let text = h.text(&out);
        assert!(out.is_error, "a start that serves an error failed: {text}");
        let pid = tool.services.get("web").unwrap().pid;
        assert!(
            text.starts_with(&format!(
                "Started `web` (pid {pid}), but it is not ready. It answers on its port with an error: GET \
                 http://localhost:{port}/ → 500 Internal Server Error\n\
                 ReferenceError: db is not defined\n\
                 at /app/server.js:3:39\n\
                 at Layer.handleRequest (/app/node_modules/router/lib/layer.js:169:33)\n"
            )),
            "{text}"
        );
        assert!(text.contains("\nThe start failed, though `web` keeps running: read the error"), "{text}");
        assert!(!text.contains("<pre>") && !text.contains("DOCTYPE"), "the message, not the markup: {text}");
        assert!(text.contains(&format!("\nweb: running · pid {pid} · up ")), "it keeps running: {text}");
        assert_eq!(card_of(&out).state, ServiceState::ServesError { status: 500 });
        // The agent fixes the cause and restarts; here it only stops it.
        let stopped = h.run(&tool, json!({"op": "stop", "name": "web"}));
        assert!(h.text(&stopped).starts_with("web: stopped"), "{}", h.text(&stopped));
    }

    #[test]
    fn a_server_that_answers_says_its_first_response_in_the_line_that_says_it_is_ready() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let (port, _opened) = opens_soon(http("200 OK", "text/html", "<h1>Corner Shop</h1>"));
        let out = h.run(&tool, json!({"op": "start", "name": "web", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        let text = h.text(&out);
        assert!(!out.is_error, "{text}");
        let headline = text.lines().next().unwrap();
        assert!(headline.contains(&format!("ready, port {port} answered after ")), "{text}");
        assert!(headline.ends_with(&format!("s; GET http://localhost:{port}/ → 200 OK.")), "{text}");
        assert!(!text.contains("Corner Shop"), "a page that works is not quoted: {text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
        // No page at `/` (an API): said with what the body says, and ready.
        let (port, _opened) = opens_soon(http("404 Not Found", "application/json", r#"{"detail":"Not Found"}"#));
        let out = h.run(&tool, json!({"op": "start", "name": "api", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        let text = h.text(&out);
        assert!(!out.is_error, "{text}");
        assert!(text.lines().next().unwrap().ends_with(&format!("s; GET http://localhost:{port}/ → 404 Not Found (Not Found).")), "{text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
    }

    /// A port that speaks something else than HTTP (a line protocol's
    /// error to the request, here) is ready as before, decided from what
    /// it sent; the result names the request dove made, and how to start
    /// without it.
    #[test]
    fn a_port_that_does_not_speak_http_is_ready_and_told_what_it_was_sent() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let (port, _opened) = opens_soon(b"-ERR unknown command 'GET'\r\n".to_vec());
        let out = h.run(&tool, json!({"op": "start", "name": "cache", "command": "sleep 30", "ready_port": port, "timeout": 10}));
        let text = h.text(&out);
        assert!(!out.is_error, "{text}");
        let headline = text.lines().next().unwrap();
        assert!(headline.contains(&format!("ready, port {port} answered after ")), "{text}");
        assert!(headline.ends_with("s; its answer to dove's `GET /` was not HTTP (`ready_http: false` skips that request)."), "{text}");
        assert!(!text.contains("ERR"), "what it answered is not quoted: {text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
    }

    /// `ready_http: false`: the port answering is all that is asked, and
    /// nothing is sent to it (the 500 it would answer is never seen).
    #[test]
    fn a_start_told_not_to_ask_for_a_page_sends_the_port_nothing() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let (port, requests) = serves_while_up(h.path("up"), vec![http("500 Internal Server Error", "text/plain", "boom")]);
        let start =
            json!({"op": "start", "name": "db", "command": "touch up; sleep 30", "ready_port": port, "ready_http": false, "timeout": 10});
        let out = h.run(&tool, start);
        let text = h.text(&out);
        let headline = text.lines().next().unwrap();
        assert!(!out.is_error && headline.contains(&format!("ready, port {port} answered after ")) && headline.ends_with("s."), "{text}");
        // What the server got, and what it would have answered. Not "500"
        // anywhere in the result: its pid, port and log path are numbers
        // that may hold it.
        assert_eq!(requests.try_iter().count(), 0, "{text}");
        assert!(!text.contains("GET ") && !text.contains("Internal Server Error") && !text.contains("boom"), "{text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
    }

    /// A server in this process on a free port that is up while the file
    /// `up` is there, as a service's would be: the service writes it when
    /// it starts, and the test takes it away before a restart, as the
    /// stopped server's port closes. Each time it is up it answers every
    /// request with the next of `pages`. The port, and the request lines.
    fn serves_while_up(up: PathBuf, pages: Vec<Vec<u8>>) -> (u16, mpsc::Receiver<String>) {
        use std::io::{BufRead, BufReader};
        let (mut reserved, port) = reserved_port();
        let (asked, requests) = mpsc::channel();
        thread::spawn(move || {
            for page in pages {
                while !up.exists() {
                    thread::sleep(Duration::from_millis(20));
                }
                let listener = open(reserved);
                listener.set_nonblocking(true).unwrap();
                while up.exists() {
                    let Ok((mut stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(20));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    // The check of the port connects and says nothing.
                    if reader.read_line(&mut request).unwrap_or_default() == 0 {
                        continue;
                    }
                    while reader.read_line(&mut String::new()).is_ok_and(|read| read > 2) {}
                    let _ = asked.send(request.trim().to_owned());
                    let _ = stream.write_all(&page);
                }
                // Down: the port closes, and is held again right away, until
                // the next start opens it.
                drop(listener);
                reserved = reserve(port);
            }
        });
        (port, requests)
    }

    /// `restart` asks again: the page the agent fixed is in the line that
    /// says the service is ready, and the card no longer reads an error.
    #[test]
    fn a_restart_asks_for_the_first_page_again() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let up = h.path("up");
        let pages =
            vec![http("500 Internal Server Error", "text/plain", "db is not defined"), http("200 OK", "text/html", "<h1>Shop</h1>")];
        let (port, _requests) = serves_while_up(up.clone(), pages);
        let start = json!({"op": "start", "name": "web", "command": "touch up; sleep 30", "ready_port": port, "timeout": 10});
        let out = h.run(&tool, start);
        assert!(out.is_error && h.text(&out).contains("→ 500 Internal Server Error\ndb is not defined\n"), "{}", h.text(&out));
        assert_eq!(card_of(&out).state, ServiceState::ServesError { status: 500 });
        std::fs::remove_file(&up).unwrap();
        let out = h.run(&tool, json!({"op": "restart", "name": "web", "timeout": 10}));
        let text = h.text(&out);
        let headline = text.lines().next().unwrap();
        assert!(!out.is_error && headline.starts_with("Restarted `web` (pid "), "{text}");
        assert!(headline.ends_with(&format!("; GET http://localhost:{port}/ → 200 OK.")), "{text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
        h.run(&tool, json!({"op": "stop", "name": "web"}));
    }

    /// `restart` takes `ready_http` as `start` does: a port that turned
    /// out not to be a web server is restarted without the request.
    #[test]
    fn a_restart_told_not_to_ask_for_a_page_sends_the_port_nothing() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let up = h.path("up");
        let error = http("500 Internal Server Error", "text/plain", "boom");
        let (port, requests) = serves_while_up(up.clone(), vec![error.clone(), error]);
        let start = json!({"op": "start", "name": "db", "command": "touch up; sleep 30", "ready_port": port, "timeout": 10});
        let out = h.run(&tool, start);
        assert!(out.is_error, "{}", h.text(&out));
        assert_eq!(requests.try_iter().collect::<Vec<_>>(), ["GET / HTTP/1.1"]);
        std::fs::remove_file(&up).unwrap();
        let out = h.run(&tool, json!({"op": "restart", "name": "db", "ready_http": false, "timeout": 10}));
        let text = h.text(&out);
        let headline = text.lines().next().unwrap();
        assert!(!out.is_error && headline.contains(&format!("ready, port {port} answered after ")) && headline.ends_with("s."), "{text}");
        assert_eq!(requests.try_iter().count(), 0, "nothing was sent to the port: {text}");
        assert_eq!(card_of(&out).state, ServiceState::Ready);
        h.run(&tool, json!({"op": "stop", "name": "db"}));
    }

    /// A server the first request kills (an exception nothing catches):
    /// its port answered, the connection closed without a response, and
    /// the service is gone. The start says that, not that it is ready.
    #[test]
    fn a_server_that_the_first_request_kills_did_not_start() {
        use std::io::{BufRead, BufReader};
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::new(None));
        let (reserved, port) = reserved_port();
        // The service waits for this file and dies of it; the server here
        // writes it when a request comes, and lets go of the connection a
        // moment later, as the dying process would.
        let killed = h.path("killed");
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            let listener = open(reserved);
            for stream in listener.incoming().flatten() {
                if BufReader::new(&stream).read_line(&mut String::new()).unwrap_or_default() > 0 {
                    std::fs::write(&killed, "").unwrap();
                    thread::sleep(Duration::from_millis(700));
                }
            }
        });
        let command = "while [ ! -e killed ]; do sleep 0.05; done; echo 'TypeError: products is not iterable' >&2; exit 1";
        let out = h.run(&tool, json!({"op": "start", "name": "web", "command": command, "ready_port": port, "timeout": 10}));
        let text = h.text(&out);
        assert!(out.is_error, "{text}");
        assert!(
            text.starts_with(&format!(
                "`web` exited (code 1) before it was ready, right after dove's `GET /` to port {port} (sent to see its first \
                 page; `ready_http: false` skips that request)."
            )),
            "{text}"
        );
        assert!(text.contains("TypeError: products is not iterable"), "its last words: {text}");
        assert_eq!(card_of(&out).state, ServiceState::Exited { code: Some(1) });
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
        assert!(feed.pids().contains(&feed.pid()), "its processes, its shell among them: {:?}", feed.pids());
        assert_eq!(feed.agent(), None, "the session's own agent (its lead) started it");
        // A worker's service says whose it is: its terminal is named so.
        let mut cx = h.cx();
        cx.agent = Some("worker-2");
        let by_worker = tool.run(json!({"op": "start", "name": "x", "command": "echo up; sleep 30", "ready_log": "up"}), &cx);
        assert!(!by_worker.is_error, "{}", h.text(&by_worker));
        assert_eq!(watched.lock().unwrap()[1].agent(), Some("worker-2"));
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

    fn card_of(output: &ToolOutput) -> &ServiceCard {
        match &output.details.card {
            Some(ToolCard::Service(card)) => card,
            other => panic!("no service card: {other:?}"),
        }
    }

    /// Done-when 2 of #113: a program that asks `Continue? [y/N]` and reads
    /// the answer. `start` ends on the question instead of sitting out its
    /// readiness check, the question is said once, and the answer, sent,
    /// lets the program finish.
    #[test]
    fn start_ends_on_a_question_and_the_answer_sent_lets_the_service_finish() {
        if !bash() {
            return;
        }
        let (h, ask) = asks();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let began = Instant::now();
        let started = h.run(&tool, json!({ "op": "start", "name": "deploy", "command": ask, "ready_log": "^answer:", "timeout": 120 }));
        let text = h.text(&started);
        assert!(began.elapsed() < Duration::from_secs(60), "ended on the question, not on the timeout: {:?}\n{text}", began.elapsed());
        assert!(started.is_error, "{text}");
        let pid = tool.services.get("deploy").unwrap().pid;
        let said = format!("Started `deploy` (pid {pid}), but it is not ready. It is waiting for an answer. It asks: Continue? [y/N]\n");
        assert!(text.starts_with(&said), "{text}");
        assert!(text.contains("Answer it with {\"op\": \"send\", \"name\": \"deploy\", \"input\": \"…\"}"), "{text}");
        let card = card_of(&started);
        assert_eq!(card.state, ServiceState::Waiting { on: "input".into() });
        assert_eq!(card.log.last().map(String::as_str), Some("Continue? [y/N]"), "the card ends on the question");

        // Still true, and said wherever the service is looked at; a wait
        // doesn't end on it a second time.
        let waiting = "\nIt is waiting for an answer. It asks: Continue? [y/N]\n";
        let listed = h.text(&h.run(&tool, json!({ "op": "list" })));
        assert!(listed.contains("deploy: running") && listed.ends_with(waiting.trim_end()), "{listed}");
        let again = h.run(&tool, json!({ "op": "wait", "name": "deploy", "timeout": 2 }));
        let text = h.text(&again);
        assert!(!again.is_error && text.starts_with("`deploy` is still running after 2s.") && text.contains(waiting), "{text}");
        assert_eq!(card_of(&again).state, ServiceState::Waiting { on: "input".into() });

        let sent = h.run(&tool, json!({ "op": "send", "name": "deploy", "input": "y", "timeout": 20 }));
        assert!(h.text(&sent).contains("answer: y"), "{}", h.text(&sent));
        let ended = h.run(&tool, json!({ "op": "wait", "name": "deploy", "timeout": 20 }));
        let text = h.text(&ended);
        assert!(!ended.is_error && text.starts_with("`deploy` exited with code 0."), "{text}");
        assert!(!text.contains("waiting for an answer"), "answered: {text}");
    }

    /// The same question met by `wait`, on a service that asks only later.
    #[test]
    fn wait_ends_on_a_question_asked_later() {
        if !bash() {
            return;
        }
        let (h, ask) = asks();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let started = h.run(&tool, json!({ "op": "start", "name": "late", "command": format!("echo starting; sleep 3; {ask}") }));
        assert!(!started.is_error && h.text(&started).contains("no readiness check"), "{}", h.text(&started));
        let began = Instant::now();
        let waited = h.run(&tool, json!({ "op": "wait", "name": "late", "until": "^answer:", "timeout": 120 }));
        let text = h.text(&waited);
        assert!(began.elapsed() < Duration::from_secs(60), "{:?}\n{text}", began.elapsed());
        assert!(waited.is_error, "a question is the wait's failure: {text}");
        assert!(text.starts_with("`late` is waiting for an answer. It asks: Continue? [y/N]\nAnswer it with"), "{text}");
        assert_eq!(card_of(&waited).state, ServiceState::Waiting { on: "input".into() });
        // The wait after the answer ends on the line it was waiting for.
        let sent = h.run(&tool, json!({ "op": "send", "name": "late", "input": "y", "timeout": 20 }));
        assert!(h.text(&sent).contains("answer: y"), "{}", h.text(&sent));
    }

    /// A question on screen and then nothing at all, from a program nobody
    /// can see reading (here it never does): said as a guess, later than a
    /// read that was seen, and once.
    #[test]
    fn a_question_and_then_stillness_is_taken_for_a_prompt_as_a_guess() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let command = "printf 'Continue? [y/N] '; sleep 120";
        let started = h.run(&tool, json!({ "op": "start", "name": "quiz", "command": command, "ready_log": "^never$", "timeout": 120 }));
        let text = h.text(&started);
        assert!(started.is_error, "{text}");
        let said = "but it is not ready. It looks like it is waiting for an answer: it has printed nothing and done no work since it asked: \
                    Continue? [y/N]\n";
        assert!(text.contains(said), "{text}");
        assert!(text.contains("If it is only slow, `wait` again: this is reported once."), "{text}");
        assert_eq!(card_of(&started).state, ServiceState::Waiting { on: "input".into() });
        let again = h.text(&h.run(&tool, json!({ "op": "wait", "name": "quiz", "timeout": 3 })));
        assert!(again.starts_with("`quiz` is still running after 3s."), "{again}");
        tool.services.get("quiz").unwrap().stop();
    }

    /// A program that prints the same question and then works, without
    /// reading anything: quiet, but no prompt and no stall. The wait runs
    /// to what it was waiting for.
    #[test]
    fn a_quiet_service_that_is_working_is_neither_asking_nor_stalled() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, PATIENT));
        let started = h.run(&tool, json!({ "op": "start", "name": "build", "command": WORKS, "ready_log": "^worked", "timeout": 120 }));
        let text = h.text(&started);
        assert!(!started.is_error && text.contains("ready, log matched"), "{text}");
        assert!(!text.contains("waiting for an answer") && !text.contains("stalled"), "{text}");
        assert_eq!(card_of(&started).state, ServiceState::Ready);
    }

    /// A service that prints nothing and does nothing: the wait ends at the
    /// stall threshold saying so, once, and leaves it running.
    #[test]
    fn a_silent_idle_service_is_reported_stalled_once_and_keeps_running() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, FAST));
        let started = h.run(&tool, json!({ "op": "start", "name": "nap", "command": SLEEPS }));
        assert!(!started.is_error && h.text(&started).contains("no readiness check"), "{}", h.text(&started));
        // A wait that says how long to wait is not cut short by a silence.
        let timed = h.run(&tool, json!({ "op": "wait", "name": "nap", "timeout": 4 }));
        let text = h.text(&timed);
        assert!(text.starts_with("`nap` is still running after 4s.") && !text.contains("stalled"), "{text}");
        assert_eq!(card_of(&timed).state, ServiceState::Running);
        let began = Instant::now();
        let waited = h.run(&tool, json!({ "op": "wait", "name": "nap" }));
        let text = h.text(&waited);
        assert!(began.elapsed() < Duration::from_secs(60), "ended at the threshold, not on the timeout: {:?}\n{text}", began.elapsed());
        assert!(!waited.is_error, "a stall is news, not a failed call: {text}");
        assert!(text.starts_with("`nap` looks stalled: no output for "), "{text}");
        assert!(
            text.contains("no work on this machine since (no CPU time, no new process). It may be waiting on something elsewhere"),
            "{text}"
        );
        assert!(text.contains("or be stuck.\nIt is still running."), "{text}");
        assert!(text.contains("`wait` again: a silence is reported once"), "{text}");
        assert_eq!(card_of(&waited).state, ServiceState::Stalled);
        let service = tool.services.get("nap").unwrap();
        assert!(service.running(), "reported, not stopped");
        // Waiting again waits: the same silence is not news twice.
        let again = h.run(&tool, json!({ "op": "wait", "name": "nap", "timeout": 4 }));
        let text = h.text(&again);
        assert!(text.starts_with("`nap` is still running after 4s.") && text.contains("\nIt looks stalled: no output for "), "{text}");
        service.stop();
    }
    /// An answer was sent, and the program works on without a word: the
    /// question is still the last thing on screen (a pipe echoes nothing),
    /// but it was answered, so it is not what the program waits for.
    #[test]
    fn an_answered_question_is_not_reported_again_while_the_program_works_on_silently() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let command = "printf 'Continue? [y/N] '; read answer; sleep 6; echo; echo \"done: $answer\"";
        let started = h.run(&tool, json!({ "op": "start", "name": "deploy", "command": command, "ready_log": "^done", "timeout": 120 }));
        let text = h.text(&started);
        assert!(started.is_error && text.contains("waiting for an answer") && text.contains("Continue? [y/N]"), "{text}");
        let sent = h.run(&tool, json!({ "op": "send", "name": "deploy", "input": "y" }));
        assert!(!sent.is_error, "{}", h.text(&sent));
        let waited = h.run(&tool, json!({ "op": "wait", "name": "deploy", "until": "^done", "timeout": 60 }));
        let text = h.text(&waited);
        assert!(!waited.is_error && text.starts_with("`deploy` printed a line matching `until`"), "{text}");
        assert!(text.contains("done: y") && !text.contains("waiting for an answer"), "{text}");
    }

    /// An answer was sent and the program goes on printing: a pipe echoes
    /// no line end, so what it prints lands on the question's line
    /// (`Continue? [y/N] Deploying...`). Then it works on silently: the
    /// question on that line was answered, and is not reported again.
    #[test]
    fn output_after_the_answer_on_the_questions_line_is_no_question() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        for (name, question) in [("deploy", "Continue? [y/N] "), ("press", "Press Enter to deploy. ")] {
            let command = format!("printf '{question}'; read answer; printf 'Deploying...'; sleep 6; echo; echo \"done: $answer\"");
            let started = h.run(&tool, json!({ "op": "start", "name": name, "command": command, "ready_log": "^done", "timeout": 120 }));
            let text = h.text(&started);
            assert!(started.is_error && text.contains("waiting for an answer") && text.contains(question.trim()), "{text}");
            let sent = h.run(&tool, json!({ "op": "send", "name": name, "input": "y" }));
            assert!(!sent.is_error, "{}", h.text(&sent));
            let waited = h.run(&tool, json!({ "op": "wait", "name": name, "until": "^done", "timeout": 60 }));
            let text = h.text(&waited);
            assert!(!waited.is_error && text.starts_with(&format!("`{name}` printed a line matching `until`")), "{text}");
            assert!(text.contains("done: y") && !text.contains("waiting for an answer"), "{text}");
        }
    }

    /// A server that passed its readiness check and then has nothing to
    /// do is idle, which is what a server is: never stalled.
    #[test]
    fn a_service_that_passed_its_readiness_check_is_never_stalled() {
        if !bash() {
            return;
        }
        let h = Harness::new();
        let tool = ServiceTool::new(Services::with_limits(None, PATIENT));
        let command = "echo listening; sleep 10; echo closing";
        let started = h.run(&tool, json!({ "op": "start", "name": "web", "command": command, "ready_log": "^listening" }));
        assert!(!started.is_error && h.text(&started).contains("ready, log matched"), "{}", h.text(&started));
        let waited = h.run(&tool, json!({ "op": "wait", "name": "web" }));
        let text = h.text(&waited);
        assert!(text.starts_with("`web` exited with code 0.") && text.contains("closing") && !text.contains("stalled"), "{text}");
        assert_eq!(card_of(&waited).state, ServiceState::Exited { code: Some(0) });
    }

    /// A program that asks again right after it took the answer, reading
    /// a byte at a time (Go's `fmt.Scanln`): the second read is seen like
    /// the first, though the bytes sent for the first are still counted.
    #[test]
    fn a_second_question_right_after_the_answer_is_seen_being_read() {
        if !bash() {
            return;
        }
        let (h, ask) = asks_twice();
        let tool = ServiceTool::new(Services::with_limits(None, FAST_PROMPTS));
        let started = h.run(&tool, json!({ "op": "start", "name": "setup", "command": ask, "ready_log": "^answers:", "timeout": 120 }));
        let text = h.text(&started);
        assert!(text.contains("It is waiting for an answer. It asks: First? [y/N]\n"), "{text}");
        let sent = h.run(&tool, json!({ "op": "send", "name": "setup", "input": "y" }));
        assert!(h.text(&sent).contains("First? [y/N] ok"), "{}", h.text(&sent));
        let waited = h.run(&tool, json!({ "op": "wait", "name": "setup", "until": "^answers:", "timeout": 120 }));
        let text = h.text(&waited);
        assert!(text.starts_with("`setup` is waiting for an answer. It asks: Second? [y/N]\n"), "{text}");
        let sent = h.run(&tool, json!({ "op": "send", "name": "setup", "input": "n", "timeout": 20 }));
        assert!(h.text(&sent).contains("answers: y n"), "{}", h.text(&sent));
    }
}
