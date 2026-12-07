//! [`Background`]: what runs in the background of the project — the
//! services the agents started (`npm run dev` for a page they work on) and
//! the commands started from the Run view (a dev server from the Run menu,
//! a service restarted from its menu) — with their output, the address
//! they serve, and, when one stopped because its port was taken, which
//! program holds the port.

use std::{
    collections::VecDeque,
    io::{BufRead as _, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dove_agent::tools::service::{FeedEvent, FeedStatus, ServiceFeed};
use gpui_kit::*;

/// Output lines kept per process.
const MAX_LINES: usize = 5000;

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
    /// It ended on its own, with its exit code when it had one.
    Exited(Option<i32>),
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
    pub pid: u32,
    pub status: Status,
    /// The port it serves: as started, else as its output says.
    pub port: Option<u16>,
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
    root: Option<PathBuf>,
    processes: Vec<Process>,
    next_key: u64,
    _services: Option<Subscription>,
}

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
            this.add_service(started.0.clone(), cx);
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

impl Background {
    /// The processes of the project in `root`: running ones first, then
    /// the ones that stopped because a port was taken.
    pub fn listed(&self) -> impl Iterator<Item = &Process> {
        let root = self.root.clone();
        self.processes
            .iter()
            .filter(move |process| root.as_ref().is_none_or(|root| process.cwd.starts_with(root)))
            .filter(|process| process.is_running() || process.port_taken.is_some())
    }

    pub fn get(&self, key: u64) -> Option<&Process> {
        self.processes.iter().find(|process| process.key == key)
    }

    pub fn set_root(&mut self, root: &Path) {
        self.root = Some(root.to_path_buf());
    }

    fn next_key(&mut self) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        key
    }

    fn add_service(&mut self, feed: ServiceFeed, cx: &mut Context<Self>) {
        // A restarted service replaces its old row.
        self.processes.retain(|process| !matches!(&process.origin, Origin::Agent(old) if old.name() == feed.name() && old.cwd() == feed.cwd()));
        let key = self.next_key();
        let (replay, events) = feed.subscribe();
        let (sender, received) = smol::channel::unbounded::<Event>();
        let _ = std::thread::Builder::new().name("dove-run-service".into()).spawn(move || {
            for event in events {
                let event = match event {
                    FeedEvent::Output(bytes) => Event::Output(String::from_utf8_lossy(&bytes).into_owned()),
                    FeedEvent::Exited(code) => Event::Exited(code),
                };
                if sender.send_blocking(event).is_err() {
                    break;
                }
            }
        });
        let status = match feed.status() {
            FeedStatus::Running { .. } => Status::Running,
            FeedStatus::Exited { code, .. } => Status::Exited(code),
            FeedStatus::Stopped { .. } => Status::Stopped,
        };
        let mut process = Process {
            key,
            command: feed.command().to_owned().into(),
            cwd: feed.cwd().to_path_buf(),
            pid: feed.pid(),
            port: feed.port(),
            origin: Origin::Agent(feed),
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
    }

    /// Run `command` in `cwd` in the background (through the system's
    /// shell), with `env` set on top of dove's.
    pub fn start(&mut self, command: String, cwd: PathBuf, env: Vec<(String, String)>, cx: &mut Context<Self>) -> Result<u64, String> {
        let mut shell = shell_command(&command);
        shell
            .current_dir(&cwd)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            shell.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            shell.process_group(0);
        }
        let mut child = shell.spawn().map_err(|err| format!("Could not start {command}: {err}"))?;
        let key = self.next_key();
        let pid = child.id();
        let (sender, received) = smol::channel::unbounded::<Event>();
        let readers: Vec<_> = [
            child.stdout.take().map(|out| read_pipe(out, sender.clone())),
            child.stderr.take().map(|err| read_pipe(err, sender.clone())),
        ]
        .into_iter()
        .flatten()
        .collect();
        let _ = std::thread::Builder::new().name("dove-run-bg-wait".into()).spawn(move || {
            let code = child.wait().ok().and_then(|status| status.code());
            for reader in readers {
                let _ = reader.join();
            }
            let _ = sender.send_blocking(Event::Exited(code));
        });
        let stopped = Arc::new(AtomicBool::new(false));
        let mut process = Process {
            key,
            command: command.into(),
            cwd,
            origin: Origin::Own { stopped },
            pid,
            status: Status::Running,
            port: None,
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

    /// Stop process `key` (and what it started).
    pub fn stop(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(process) = self.processes.iter_mut().find(|process| process.key == key) else { return };
        match &process.origin {
            Origin::Agent(feed) => {
                let feed = feed.clone();
                // Blocks until it ended.
                cx.background_executor().spawn(async move { feed.stop() }).detach();
            }
            Origin::Own { stopped } => {
                stopped.store(true, Ordering::SeqCst);
                let pid = process.pid;
                cx.background_executor().spawn(async move { dove_build::kill_tree(pid) }).detach();
            }
        }
        // A row that only said its port was taken goes.
        if !process.is_running() {
            self.processes.retain(|process| process.key != key);
        }
        cx.notify();
    }

    /// Stop process `key` and run its command again from the Run view,
    /// on `port` when given (the busy-port offer's "Use port 5174").
    pub fn restart(&mut self, key: u64, port: Option<u16>, cx: &mut Context<Self>) -> Result<u64, String> {
        let process = self.get(key).ok_or("It already ended")?;
        let command = match port {
            Some(port) => with_port(&process.command, port),
            None => process.command.to_string(),
        };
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
    /// the process again.
    pub fn free_port(&mut self, key: u64, cx: &mut Context<Self>) {
        let Some(owner) = self.get(key).and_then(|process| process.port_taken.clone()).and_then(|(_, owner)| owner) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { dove_build::kill_tree(owner.pid) }).await;
            let _ = this.update(cx, |this, cx| {
                let _ = this.restart(key, None, cx);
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
    }
}

impl Process {
    fn push_text(&mut self, text: &str) {
        let mut port = self.port;
        self.open = append(&mut self.lines, self.open, text, |line| {
            if port.is_none() {
                port = served_port(line);
            }
        });
        self.port = port;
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
        open = !ended && !line.is_empty();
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
    Exited(Option<i32>),
}

async fn follow(this: WeakEntity<Background>, key: u64, received: smol::channel::Receiver<Event>, cx: &mut AsyncApp) {
    while let Ok(first) = received.recv().await {
        let mut batch = vec![first];
        while batch.len() < 256
            && let Ok(next) = received.try_recv()
        {
            batch.push(next);
        }
        if this.update(cx, |this, cx| this.apply(key, batch, cx)).is_err() {
            return;
        }
    }
}

fn read_pipe(pipe: impl Read + Send + 'static, sender: smol::channel::Sender<Event>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send_blocking(Event::Output(String::from_utf8_lossy(&buffer).into_owned())).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

fn shell_command(command: &str) -> Command {
    if cfg!(windows) {
        let mut shell = Command::new("cmd");
        shell.args(["/D", "/S", "/C", command]);
        shell
    } else {
        let mut shell = Command::new("sh");
        shell.args(["-c", command]);
        shell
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
        if !taken {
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

/// `command` asked to serve on `port`: `npm run dev -- --port 5174` for a
/// package script, else the command with `--port 5174` after it.
pub fn with_port(command: &str, port: u16) -> String {
    let command = command.trim();
    let script = ["npm run ", "pnpm run ", "yarn run ", "npm start", "bun run "].iter().any(|prefix| command.starts_with(prefix));
    if script && !command.contains(" -- ") {
        format!("{command} -- --port {port}")
    } else {
        format!("{command} --port {port}")
    }
}

/// Who listens on TCP `port` on this machine. Blocking.
fn port_owner(port: u16) -> Option<PortOwner> {
    let pid = listening_pid(port)?;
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

#[cfg(windows)]
fn listening_pid(port: u16) -> Option<u32> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    netstat_listener(&String::from_utf8_lossy(&output.stdout), port)
}

#[cfg(unix)]
fn listening_pid(port: u16) -> Option<u32> {
    let output = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).lines().find_map(|line| line.trim().parse().ok())
}

/// The process listening on `port` in `netstat -ano` output.
#[cfg_attr(not(windows), allow(dead_code))] // Read on Windows; tested everywhere.
fn netstat_listener(text: &str, port: u16) -> Option<u32> {
    let suffix = format!(":{port}");
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields.as_slice() {
            [_, local, _, state, pid] if local.ends_with(&suffix) && state.eq_ignore_ascii_case("LISTENING") => pid.parse().ok(),
            _ => None,
        }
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
        let vite = ["Port 5173 is in use, trying another one..."];
        assert_eq!(taken_port(vite.iter().copied(), None), Some(5173));
        let node = ["Error: listen EADDRINUSE: address already in use :::5173"];
        assert_eq!(taken_port(node.iter().copied(), None), Some(5173));
        let rust = ["Error: Os { code: 10048, kind: AddrInUse, message: \"Only one usage of each socket address\" }"];
        assert_eq!(taken_port(rust.iter().copied(), Some(8080)), Some(8080));
        assert_eq!(taken_port(["all good"].iter().copied(), Some(80)), None);
    }

    #[test]
    fn another_port_goes_where_the_tool_reads_it() {
        assert_eq!(with_port("npm run dev", 5174), "npm run dev -- --port 5174");
        assert_eq!(with_port("vite", 5174), "vite --port 5174");
        assert_eq!(with_port("npm run dev -- --host", 5174), "npm run dev -- --host --port 5174");
    }

    #[test]
    fn netstat_names_the_listener() {
        let text = "
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1112
  TCP    127.0.0.1:51730        127.0.0.1:5173         ESTABLISHED     900
  TCP    [::1]:5173             [::]:0                 LISTENING       4412
";
        assert_eq!(netstat_listener(text, 5173), Some(4412));
        assert_eq!(netstat_listener(text, 135), Some(1112));
        assert_eq!(netstat_listener(text, 8080), None);
    }

    #[test]
    fn durations_read_coarsely() {
        assert_eq!(coarse(Duration::from_secs(3 * 3600 + 5)), "3 h");
        assert_eq!(coarse(Duration::from_secs(150)), "2 min");
        assert_eq!(coarse(Duration::from_secs(40)), "40 s");
    }
}
