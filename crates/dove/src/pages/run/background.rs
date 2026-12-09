//! [`Background`]: what runs in the background of the project — the
//! services the agents started (`npm run dev` for a page they work on) and
//! the commands started from the Run view (a dev server from the Run menu,
//! a service restarted from its menu) — with their output, the address
//! they serve, and, when one stopped because its port was taken, which
//! program holds the port.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dove_agent::tools::service::{FeedEvent, FeedStatus, ServiceFeed};
use dove_os::process::{Ended, ProcessTree};
use gpui_kit::*;

use crate::agents::{AgentSession, AgentStore};

/// Output lines kept per process.
const MAX_LINES: usize = 5000;

/// A task as the servers its agents started are told by: its session in
/// this dove, and the id of its saved chat, which stays the same across a
/// resume and a reopened chat while the session in front may not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskKey {
    pub entity: EntityId,
    pub chat: Option<Arc<str>>,
}

impl TaskKey {
    pub fn of(session: &Entity<AgentSession>, cx: &App) -> Self {
        Self { entity: session.entity_id(), chat: session.read(cx).session_id().cloned() }
    }

    /// Whether `other` is the same task: the same session, or the same
    /// saved chat.
    pub fn same(&self, other: &TaskKey) -> bool {
        self.entity == other.entity || (self.chat.is_some() && self.chat == other.chat)
    }
}

/// Who started a process.
#[derive(Clone)]
pub enum Origin {
    /// An agent's `service` tool.
    Agent(ServiceFeed),
    /// The Run view; `stopped` is set when the user stops it.
    Own { stopped: Arc<AtomicBool> },
}

/// Where a process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    /// It ended on its own, as `Ended` says.
    Exited(Ended),
    Stopped,
}

/// The program that holds a port another process wanted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortOwner {
    pub port: u16,
    pub pid: u32,
    pub name: String,
    /// How long it has run, when the system says.
    pub running_for: Option<Duration>,
}

pub struct Process {
    /// Unique among the processes listed (agents' and own share the space).
    pub key: u64,
    pub command: SharedString,
    pub cwd: PathBuf,
    pub origin: Origin,
    /// The task whose agent started it; `None` for the Run view's own.
    pub task: Option<TaskKey>,
    /// The project it belongs to, by name: its task's (a task worktree is
    /// its project's), not the folder it runs in (an agent's scratch
    /// folder, say).
    pub project: SharedString,
    pub pid: u32,
    pub status: Status,
    /// The port it serves: as started, else as its output says.
    pub port: Option<u16>,
    /// `port` is the one it was started on or announced it listens on, not
    /// an address it only mentioned ("connected to localhost:27017").
    port_announced: bool,
    /// It stopped because a port was taken: by whom, once found.
    pub port_taken: Option<(u16, Option<PortOwner>)>,
    pub lines: VecDeque<SharedString>,
    /// The last line hasn't ended yet: the next output carries on with it.
    open: bool,
    _task: Option<Task<()>>,
}

impl Process {
    pub fn is_running(&self) -> bool {
        self.status == Status::Running
    }

    /// "localhost:5173".
    pub fn address(&self) -> Option<SharedString> {
        self.port.map(|port| format!("localhost:{port}").into())
    }

    pub fn by_agent(&self) -> bool {
        matches!(self.origin, Origin::Agent(_))
    }
}

#[derive(Default)]
pub struct Background {
    processes: Vec<Process>,
    next_key: u64,
    /// The agents' servers running when [`ServersChanged`] last went out,
    /// with their ports.
    servers_told: Vec<(u64, Option<u16>)>,
    _services: Option<Subscription>,
}

/// The servers agents left running changed: one started or ended, or
/// said its port. (Output alone isn't news: the bars and the board,
/// which show only these, redraw on this.)
pub struct ServersChanged;

impl EventEmitter<ServersChanged> for Background {}

struct BackgroundGlobal(Entity<Background>);

impl Global for BackgroundGlobal {}

/// The app's background processes (created on first use; it starts
/// listening for agent services then).
pub fn background(cx: &mut App) -> Entity<Background> {
    if let Some(global) = cx.try_global::<BackgroundGlobal>() {
        return global.0.clone();
    }
    let tabs = crate::tool_watch::service_tabs(cx);
    let background = cx.new(|cx| {
        let subscription = cx.subscribe(&tabs, |this: &mut Background, _, started: &crate::tool_watch::ServiceStarted, cx| {
            this.add_service(started.0.clone(), started.1, cx);
        });
        Background {
            next_key: 1,
            _services: Some(subscription),
            ..Background::default()
        }
    });
    cx.set_global(BackgroundGlobal(background.clone()));
    background
}

/// The app's background processes, once [`background`] made them (the
/// first workspace does).
pub fn existing(cx: &App) -> Option<Entity<Background>> {
    cx.try_global::<BackgroundGlobal>().map(|global| global.0.clone())
}

impl Background {
    /// The processes of the project in `root` (or its task worktrees):
    /// running ones first, then the ones that stopped because a port was
    /// taken.
    pub fn listed<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a Process> {
        let ours = crate::tasks::in_project(root);
        self.processes
            .iter()
            .filter(move |process| ours(&process.cwd))
            .filter(|process| process.is_running() || process.port_taken.is_some())
    }

    pub fn get(&self, key: u64) -> Option<&Process> {
        self.processes.iter().find(|process| process.key == key)
    }

    /// What agents started that still runs, in every project: the servers
    /// they left running.
    pub fn agents_running(&self) -> impl Iterator<Item = &Process> {
        self.processes.iter().filter(|process| process.by_agent() && process.is_running())
    }

    /// What the agents of `task` started that still runs, whichever run of
    /// it (before a resume or after) started it.
    pub fn of_task(&self, task: &TaskKey) -> impl Iterator<Item = &Process> {
        self.agents_running().filter(move |process| process.task.as_ref().is_some_and(|started| started.same(task)))
    }

    fn next_key(&mut self) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        key
    }

    fn add_service(&mut self, feed: ServiceFeed, task: EntityId, cx: &mut Context<Self>) {
        // A restarted service replaces its old row.
        self.processes.retain(|process| !matches!(&process.origin, Origin::Agent(old) if old.name() == feed.name() && old.cwd() == feed.cwd()));
        let key = self.next_key();
        let (replay, events) = feed.subscribe();
        let (sender, received) = smol::channel::bounded::<Event>(super::program::BACKLOG);
        let _ = std::thread::Builder::new().name("dove-run-service".into()).spawn(move || {
            for event in events {
                let event = match event {
                    FeedEvent::Output(bytes) => Event::Output(String::from_utf8_lossy(&bytes).into_owned()),
                    FeedEvent::Exited(code) => Event::Exited(feed_ended(code)),
                };
                if sender.send_blocking(event).is_err() {
                    break;
                }
            }
        });
        let session = AgentStore::read_global(cx).sessions().iter().find(|session| session.entity_id() == task).cloned();
        let task_cwd = session.as_ref().map(|session| session.read(cx).cwd().to_path_buf());
        let task = session.map_or(TaskKey { entity: task, chat: None }, |session| TaskKey::of(&session, cx));
        let project = crate::servers::project_label(task_cwd.as_deref().unwrap_or(feed.cwd()), cx);
        let status = match feed.status() {
            FeedStatus::Running { .. } => Status::Running,
            FeedStatus::Exited { code, .. } => Status::Exited(feed_ended(code)),
            FeedStatus::Stopped { .. } => Status::Stopped,
        };
        let mut process = Process {
            key,
            command: feed.command().to_owned().into(),
            cwd: feed.cwd().to_path_buf(),
            pid: feed.pid(),
            port: feed.port(),
            port_announced: feed.port().is_some(),
            origin: Origin::Agent(feed),
            task: Some(task),
            project,
            status,
            port_taken: None,
            lines: VecDeque::new(),
            open: false,
            _task: None,
        };
        process.push_text(&String::from_utf8_lossy(&replay));
        process._task = Some(cx.spawn(async move |this, cx| follow(this, key, received, cx).await));
        self.processes.push(process);
        cx.notify();
        self.tell_servers(cx);
    }

    /// Run `command` in `cwd` in the background (through the system's
    /// shell), with `env` set on top of dove's.
    pub fn start(&mut self, command: String, cwd: PathBuf, env: Vec<(String, String)>, cx: &mut Context<Self>) -> Result<u64, String> {
        let mut shell = dove_os::spawn::shell_line(&command);
        shell.current_dir(&cwd).env("PYTHONUNBUFFERED", "1").envs(env).stdin(Stdio::null());
        // A tree of its own: Stop reaches what it starts, and it all ends
        // when dove quits.
        ProcessTree::prepare(&mut shell);
        // stdout and stderr down one pipe, in the order they were written.
        let spawned = super::program::output_pipe(&mut shell).and_then(|output| Ok((shell.spawn()?, output)));
        drop(shell);
        let spawned = spawned.and_then(|(mut child, output)| match ProcessTree::adopt(&child) {
            Ok(tree) => Ok((child, tree, output)),
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(err)
            }
        });
        let (mut child, tree, output) = spawned.map_err(|err| format!("Could not start {command}: {err}"))?;
        let key = self.next_key();
        let pid = child.id();
        let (sender, received) = smol::channel::bounded::<Event>(super::program::BACKLOG);
        let output_sender = sender.clone();
        let reader = super::program::read_chunks(output, move |text| output_sender.send_blocking(Event::Output(text)).is_ok()).ok();
        tree.kill_at_exit();
        let _ = std::thread::Builder::new().name("dove-run-bg-wait".into()).spawn(move || {
            let ended = child.wait().map_or(Ended::Unknown, dove_os::process::ended);
            // What it left running in its tree goes with it.
            drop(tree);
            if let Some(reader) = reader {
                let _ = reader.join();
            }
            let _ = sender.send_blocking(Event::Exited(ended));
        });
        let stopped = Arc::new(AtomicBool::new(false));
        let project = crate::servers::project_label(&cwd, cx);
        let mut process = Process {
            key,
            command: command.into(),
            cwd,
            origin: Origin::Own { stopped },
            task: None,
            project,
            pid,
            status: Status::Running,
            port: None,
            port_announced: false,
            port_taken: None,
            lines: VecDeque::new(),
            open: false,
            _task: None,
        };
        process._task = Some(cx.spawn(async move |this, cx| follow(this, key, received, cx).await));
        self.processes.push(process);
        cx.notify();
        Ok(key)
    }

    /// Stop process `key` (and what it started); a row of one that ended
    /// (its port was taken) goes.
    pub fn stop(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(process) = self.processes.iter_mut().find(|process| process.key == key) else { return };
        // Its pid may be another program's by now.
        if !process.is_running() {
            self.processes.retain(|process| process.key != key);
            cx.notify();
            return;
        }
        match &process.origin {
            Origin::Agent(feed) => {
                let feed = feed.clone();
                // Blocks until it ended.
                cx.background_executor().spawn(async move { feed.stop() }).detach();
            }
            Origin::Own { stopped } => {
                stopped.store(true, Ordering::SeqCst);
                let pid = process.pid;
                cx.background_executor().spawn(async move { dove_os::process::kill_tree(pid) }).detach();
            }
        }
        cx.notify();
    }

    /// Stop process `key` and run its command again from the Run view,
    /// on `port` when given (the busy-port offer's "Use port 5174"): asked
    /// for with `--port` where the command is known to read it, and in
    /// `PORT` always.
    pub fn restart(&mut self, key: u64, port: Option<u16>, cx: &mut Context<Self>) -> Result<u64, String> {
        let process = self.get(key).ok_or("It already ended")?;
        let command = port.and_then(|port| with_port(&process.command, port)).unwrap_or_else(|| process.command.to_string());
        let cwd = process.cwd.clone();
        let running = process.is_running();
        if running {
            self.stop(key, cx);
        }
        self.processes.retain(|process| process.key != key);
        let env = port.map(|port| vec![("PORT".to_owned(), port.to_string())]).unwrap_or_default();
        self.start(command, cwd, env, cx)
    }

    /// Stop the program that holds the port process `key` wanted, and start
    /// the process again. Who holds the port is read again first: when
    /// that changed (the program ended, another took its pid), the row
    /// says so instead and nothing is stopped.
    pub fn free_port(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some((port, Some(owner))) = self.get(key).and_then(|process| process.port_taken.clone()) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            let now = cx.background_executor().spawn(async move { port_owner(port) }).await;
            let same = now.as_ref().is_some_and(|now| now.pid == owner.pid && now.name == owner.name);
            if same {
                cx.background_executor().spawn(async move { dove_os::process::kill_tree(owner.pid) }).await;
            }
            let _ = this.update(cx, |this, cx| {
                if same || now.is_none() {
                    let _ = this.restart(key, None, cx);
                } else if let Some(process) = this.processes.iter_mut().find(|process| process.key == key) {
                    process.port_taken = Some((port, now));
                    cx.notify();
                }
            });
        });
        task.detach();
    }

    fn apply(&mut self, key: u64, events: Vec<Event>, cx: &mut Context<Self>) {
        let Some(process) = self.processes.iter_mut().find(|process| process.key == key) else { return };
        let mut ended = None;
        for event in events {
            match event {
                Event::Output(text) => process.push_text(&text),
                Event::Exited(code) => ended = Some(code),
            }
        }
        if let Some(code) = ended {
            let stopped = match &process.origin {
                Origin::Own { stopped } => stopped.load(Ordering::SeqCst),
                Origin::Agent(feed) => matches!(feed.status(), FeedStatus::Stopped { .. }),
            };
            process.status = if stopped { Status::Stopped } else { Status::Exited(code) };
            if !stopped && let Some(port) = taken_port(process.lines.iter().map(|line| line.as_ref()), process.port) {
                process.port_taken = Some((port, None));
                let task = cx.spawn(async move |this, cx| {
                    let owner = cx.background_executor().spawn(async move { port_owner(port) }).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some(process) = this.processes.iter_mut().find(|process| process.key == key) {
                            process.port_taken = Some((port, owner));
                            cx.notify();
                        }
                    });
                });
                task.detach();
            }
        }
        cx.notify();
        self.tell_servers(cx);
    }

    /// Emit [`ServersChanged`] when the running agents' servers differ
    /// from those last told.
    fn tell_servers(&mut self, cx: &mut Context<Self>) {
        let now: Vec<(u64, Option<u16>)> = self.agents_running().map(|process| (process.key, process.port)).collect();
        if now != self.servers_told {
            self.servers_told = now;
            cx.emit(ServersChanged);
        }
    }
}

impl Process {
    fn push_text(&mut self, text: &str) {
        let (mut port, mut announced) = (self.port, self.port_announced);
        self.open = append(&mut self.lines, self.open, text, |line| {
            if announced {
                return;
            }
            if let Some(found) = served_port(line) {
                announced = announces(line);
                if announced || port.is_none() {
                    port = Some(found);
                }
            }
        });
        (self.port, self.port_announced) = (port, announced);
    }
}

/// Add output `text` to `lines`, calling `each` with every line it adds or
/// extends. Output comes in chunks that may end mid-line (`open`): the
/// next chunk carries on with that line; a carriage return redraws it.
/// Empty lines are left out. Whether the last line is still open.
fn append(lines: &mut VecDeque<SharedString>, open: bool, text: &str, mut each: impl FnMut(&str)) -> bool {
    let mut open = open;
    let mut segments = text.split('\n').peekable();
    while let Some(segment) = segments.next() {
        // A line ending in a carriage return is done too (the next output
        // would redraw it; it shows as a line of its own).
        let ended = segments.peek().is_some() || segment.ends_with('\r');
        let segment = segment.trim_end_matches('\r');
        let (redrawn, segment) = segment.rsplit_once('\r').map_or((false, segment), |(_, after)| (true, after));
        let segment = dove_build::ansi::strip(segment);
        let line = match lines.back().filter(|_| open && !redrawn) {
            Some(before) => format!("{before}{segment}"),
            None => segment.into_owned(),
        };
        if open {
            lines.pop_back();
        }
        // A line that never ends (megabytes without a newline) is cut.
        open = !ended && !line.is_empty() && line.len() < super::program::MAX_LINE;
        if line.is_empty() {
            continue;
        }
        each(&line);
        if lines.len() == MAX_LINES {
            lines.pop_front();
        }
        lines.push_back(line.into());
    }
    open
}

enum Event {
    Output(String),
    Exited(Ended),
}

/// How an agent's service ended, from the exit code its feed carries.
fn feed_ended(code: Option<i32>) -> Ended {
    code.map_or(Ended::Unknown, |code| dove_os::process::ended(dove_os::process::exit_status(code)))
}

async fn follow(this: WeakEntity<Background>, key: u64, received: smol::channel::Receiver<Event>, cx: &mut AsyncApp) {
    use super::program::{BATCH, BATCH_PAUSE};
    while let Ok(first) = received.recv().await {
        let mut batch = vec![first];
        while batch.len() < BATCH
            && let Ok(next) = received.try_recv()
        {
            batch.push(next);
        }
        let more = batch.len() == BATCH;
        if this.update(cx, |this, cx| this.apply(key, batch, cx)).is_err() {
            return;
        }
        // More waits: a frame (and a click on Stop) before the next batch.
        if more {
            cx.background_executor().timer(BATCH_PAUSE).await;
        }
    }
}

/// The port a server's output says it listens on: `http://localhost:5173/`,
/// `127.0.0.1:8000`, `0.0.0.0:3000`, `[::]:8080`.
pub fn served_port(line: &str) -> Option<u16> {
    let lower = line.to_lowercase();
    for host in ["localhost:", "127.0.0.1:", "0.0.0.0:", "[::]:", "[::1]:"] {
        let mut from = 0;
        while let Some(at) = lower[from..].find(host) {
            let start = from + at + host.len();
            let digits: String = lower[start..].chars().take_while(char::is_ascii_digit).collect();
            if let Ok(port) = digits.parse::<u16>()
                && port > 0
            {
                return Some(port);
            }
            from = start;
        }
    }
    None
}

/// Whether `line` is a server saying where it listens ("Local:
/// http://localhost:5173/", "Listening on 0.0.0.0:3000"), not an address
/// it uses ("MongoDB connected: localhost:27017").
fn announces(line: &str) -> bool {
    let lower = line.to_lowercase();
    ["http://", "https://", "listen", "serving", "running on", "running at", "server at", "local:"].iter().any(|word| lower.contains(word))
}

/// The port a process could not have, when its output says one was taken
/// (Node's `EADDRINUSE`, Vite's "Port 5173 is in use", the OS's "address
/// already in use"); `known` when the line names none.
pub fn taken_port<'a>(lines: impl Iterator<Item = &'a str>, known: Option<u16>) -> Option<u16> {
    for line in lines {
        let lower = line.to_lowercase();
        let taken = lower.contains("eaddrinuse")
            || lower.contains("address already in use")
            || lower.contains("only one usage of each socket address")
            || (lower.contains("port ") && lower.contains(" is in use"))
            || (lower.contains("port ") && lower.contains("already in use"));
        // Vite's "Port 5173 is in use, trying another one...": it goes on.
        if !taken || lower.contains("trying another") {
            continue;
        }
        let named = served_port(line).or_else(|| {
            lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .skip_while(|word| *word != "port")
                .nth(1)
                .and_then(|word| word.parse::<u16>().ok())
        });
        // `:::5173` (Node's "address already in use :::5173").
        let colons = || {
            lower
                .rsplit(':')
                .next()
                .and_then(|tail| tail.trim().trim_end_matches(|c: char| !c.is_ascii_digit()).parse::<u16>().ok())
        };
        return named.or_else(colons).or(known);
    }
    None
}

/// `command` asked to serve on `port`, where it is known to take
/// `--port`: `npm run dev -- --port 5174` for a package script, `vite
/// --port 5174`; `None` for another command (`cargo run` would refuse it).
pub fn with_port(command: &str, port: u16) -> Option<String> {
    let command = command.trim();
    let script = ["npm run ", "pnpm run ", "yarn run ", "npm start", "bun run "].iter().any(|prefix| command.starts_with(prefix));
    if script {
        return Some(if command.contains(" -- ") { format!("{command} --port {port}") } else { format!("{command} -- --port {port}") });
    }
    let mut words = command.split_whitespace();
    let tool = match words.next()? {
        "npx" | "bunx" | "pnpx" => words.next()?,
        word => word,
    };
    let takes_port = ["vite", "next", "astro", "nuxt", "nuxi", "ng", "flask", "uvicorn", "hugo"];
    takes_port.contains(&tool).then(|| format!("{command} --port {port}"))
}

/// Who listens on TCP `port` on this machine. Blocking.
fn port_owner(port: u16) -> Option<PortOwner> {
    let pid = dove_os::process::listening_pid(port)?;
    let mut system = sysinfo::System::new();
    let sys_pid = sysinfo::Pid::from_u32(pid);
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[sys_pid]));
    let process = system.process(sys_pid);
    Some(PortOwner {
        port,
        pid,
        name: process
            .map(|process| process.name().to_string_lossy().trim_end_matches(".exe").to_owned())
            .unwrap_or_else(|| format!("pid {pid}")),
        running_for: process.map(|process| Duration::from_secs(process.run_time())),
    })
}

/// "3 h", "12 min", "40 s": how long, coarsely.
pub fn coarse(duration: Duration) -> String {
    let secs = duration.as_secs();
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min", secs / 60),
        3600..86400 => format!("{} h", secs / 3600),
        _ => format!("{} d", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn output_split_mid_line_reads_as_one_line() {
        let mut lines = VecDeque::new();
        let open = append(&mut lines, false, "Reply from 127.0.0.1:", |_| {});
        let open = append(&mut lines, open, " bytes=32\nPinging", |_| {});
        assert!(open);
        let open = append(&mut lines, open, " again\n\n", |_| {});
        assert!(!open);
        let open = append(&mut lines, open, "50%\r", |_| {});
        let open = append(&mut lines, open, "\r100%\n", |_| {});
        assert!(!open);
        let lines: Vec<&str> = lines.iter().map(|line| line.as_ref()).collect();
        assert_eq!(lines, ["Reply from 127.0.0.1: bytes=32", "Pinging again", "50%", "100%"]);
    }

    #[test]
    fn a_servers_address_comes_from_its_output() {
        assert_eq!(served_port("  ➜  Local:   http://localhost:5173/"), Some(5173));
        assert_eq!(served_port("Listening on 0.0.0.0:3000"), Some(3000));
        assert_eq!(served_port("Serving HTTP on [::]:8000"), Some(8000));
        assert_eq!(served_port("compiled in 3.2s"), None);
        assert_eq!(served_port("localhost: ready"), None);
    }

    #[test]
    fn a_taken_port_is_read_from_what_the_server_said() {
        let vite = ["Error: Port 5173 is already in use"];
        assert_eq!(taken_port(vite.iter().copied(), None), Some(5173));
        let moved_on = ["Port 5173 is in use, trying another one..."];
        assert_eq!(taken_port(moved_on.iter().copied(), None), None);
        let node = ["Error: listen EADDRINUSE: address already in use :::5173"];
        assert_eq!(taken_port(node.iter().copied(), None), Some(5173));
        let rust = ["Error: Os { code: 10048, kind: AddrInUse, message: \"Only one usage of each socket address\" }"];
        assert_eq!(taken_port(rust.iter().copied(), Some(8080)), Some(8080));
        assert_eq!(taken_port(["all good"].iter().copied(), Some(80)), None);
    }

    #[test]
    fn another_port_goes_where_the_tool_reads_it() {
        assert_eq!(with_port("npm run dev", 5174).as_deref(), Some("npm run dev -- --port 5174"));
        assert_eq!(with_port("vite", 5174).as_deref(), Some("vite --port 5174"));
        assert_eq!(with_port("npm run dev -- --host", 5174).as_deref(), Some("npm run dev -- --host --port 5174"));
        assert_eq!(with_port("npx next dev", 3001).as_deref(), Some("npx next dev --port 3001"));
        assert_eq!(with_port("cargo run", 5174), None, "a command not known to take --port gets PORT alone");
    }

    #[test]
    fn durations_read_coarsely() {
        assert_eq!(coarse(Duration::from_secs(3 * 3600 + 5)), "3 h");
        assert_eq!(coarse(Duration::from_secs(150)), "2 min");
        assert_eq!(coarse(Duration::from_secs(40)), "40 s");
    }

    /// A task's card finds the servers its agents started whichever run of
    /// it started them: one its resumed run started after a relaunch, or
    /// one the run before started, shown now by a reopened chat (another
    /// session in front, the same saved chat).
    #[test]
    fn a_task_is_known_by_its_saved_chat_across_resumes() {
        let key = |entity: u64, chat: Option<&str>| TaskKey { entity: EntityId::from(entity), chat: chat.map(Arc::from) };
        let card = key(7, Some("chat-sqlite"));
        assert!(key(7, Some("chat-sqlite")).same(&card), "started by the resumed run of the task in front");
        assert!(key(3, Some("chat-sqlite")).same(&card), "started by its run before the chat was reopened");
        assert!(key(7, None).same(&card), "the same session, its chat not known yet");
        assert!(!key(3, Some("chat-other")).same(&card), "another task");
        assert!(!key(3, None).same(&key(4, None)), "no chat to tell by: another session is another task");
    }

    #[test]
    fn a_project_lists_only_its_own_processes() {
        let process = |key, cwd: &str| Process {
            key,
            command: "npm run dev".into(),
            cwd: cwd.into(),
            origin: Origin::Own { stopped: Arc::default() },
            task: None,
            project: "a".into(),
            pid: 1,
            status: Status::Running,
            port: None,
            port_announced: false,
            port_taken: None,
            lines: VecDeque::new(),
            open: false,
            _task: None,
        };
        let background = Background {
            processes: vec![process(1, "/p/a"), process(2, "/p/a/web"), process(3, "/p/a-kit"), process(4, "/p/b")],
            next_key: 5,
            servers_told: Vec::new(),
            _services: None,
        };
        let keys = |root: &str| background.listed(Path::new(root)).map(|process| process.key).collect::<Vec<_>>();
        assert_eq!(keys("/p/a"), [1, 2]);
        assert_eq!(keys("/p/b"), [4]);
    }

    #[test]
    fn the_address_a_server_announces_wins_over_one_it_mentions() {
        assert!(!announces("MongoDB connected: localhost:27017"));
        assert!(announces("Server listening on localhost:3000"));
        assert!(announces("  ➜  Local:   http://localhost:5173/"));
    }
}
