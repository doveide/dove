//! [`Program`]: the project's own program run from the Run view (Run, or
//! Ctrl+F5) without the debugger: built first by the app's build runner,
//! then started with its output read as a log ([`super::log`]), a line of
//! input to send it, what it uses ([`super::stats`]) and how it ended
//! (stopped, exited, or crashed with a panic).

use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, BufRead as _, BufReader, PipeReader, Read, Write as _},
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dove_build::RunCommand;
use dove_dap::LaunchConfig;
use gpui_kit::*;

use super::{
    log::{self, LogLine, Panic},
    stats::{History, Sampler},
};
use crate::panes::build::{self, BuildsEvent};

/// Lines of output kept; older ones are dropped.
const MAX_LINES: usize = 20_000;
/// Raw lines kept to find a panic in once it crashed.
const PANIC_TAIL: usize = 200;
/// How often what the program uses is read.
const SAMPLE_EVERY: Duration = Duration::from_secs(1);

/// Where the program is.
#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    /// The build runner builds it (run `run`).
    Building { run: u64 },
    /// The build failed (run `run`), so it never started.
    BuildFailed { run: u64 },
    /// It could not start: nothing to run, or the program would not launch.
    Failed { message: SharedString },
    Running { pid: u32, started: Instant },
    /// It ended: `stopped` by the user, else on its own with `code`;
    /// `panic` when its output says it panicked.
    Ended {
        pid: u32,
        code: Option<i32>,
        after: Duration,
        stopped: bool,
        panic: Option<Panic>,
    },
}

impl Phase {
    pub fn is_running(&self) -> bool {
        matches!(self, Phase::Running { .. })
    }

    /// It ended on its own with a failure (a non-zero code or a panic).
    pub fn crashed(&self) -> bool {
        matches!(self, Phase::Ended { stopped: false, code, panic, .. } if panic.is_some() || code.is_some_and(|code| code != 0))
    }
}

pub struct Program {
    root: Option<PathBuf>,
    /// The project's toolchain's Rust sources, when rust-src is installed:
    /// where a backtrace's `/rustc/<commit>/library/…` places are.
    rust_src: Option<PathBuf>,
    /// A program of launch.json it runs instead of Run's target.
    config: Option<LaunchConfig>,
    /// "dove · debug build": the target and its configuration.
    label: SharedString,
    phase: Phase,
    lines: VecDeque<LogLine>,
    /// Lines as they came, for finding a panic.
    raw_tail: VecDeque<String>,
    warnings: usize,
    errors: usize,
    stdin: Option<Arc<Mutex<ChildStdin>>>,
    stop: Option<Arc<AtomicBool>>,
    pub history: History,
    _builds: Subscription,
    tasks: Vec<Task<()>>,
}

struct ProgramGlobal(Entity<Program>);

impl Global for ProgramGlobal {}

/// The app's program runner (created on first use).
pub fn program(cx: &mut App) -> Entity<Program> {
    if let Some(global) = cx.try_global::<ProgramGlobal>() {
        return global.0.clone();
    }
    let program = cx.new(|cx| {
        let builds = build::builds(cx);
        let subscription = cx.subscribe(&builds, |this: &mut Program, _, event: &BuildsEvent, cx| {
            let BuildsEvent::Finished { run, success, .. } = *event;
            this.build_finished(run, success, cx);
        });
        Program {
            root: None,
            rust_src: None,
            config: None,
            label: SharedString::default(),
            phase: Phase::Idle,
            lines: VecDeque::new(),
            raw_tail: VecDeque::new(),
            warnings: 0,
            errors: 0,
            stdin: None,
            stop: None,
            history: History::default(),
            _builds: subscription,
            tasks: Vec::new(),
        }
    });
    cx.set_global(ProgramGlobal(program.clone()));
    program
}

/// The program runner, when it exists (for drawing without creating it).
pub fn read(cx: &App) -> Option<&Program> {
    cx.try_global::<ProgramGlobal>().map(|global| global.0.read(cx))
}

/// "dove · debug build" from Run's target and configuration.
pub fn run_label(cx: &App) -> Option<SharedString> {
    let labels = build::run_labels(cx)?;
    Some(match &labels.config {
        Some(config) => format!("{} · {} build", labels.target, config.to_lowercase()).into(),
        None => labels.target.clone(),
    })
}

impl Program {
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }

    pub fn lines(&self) -> &VecDeque<LogLine> {
        &self.lines
    }

    pub fn warnings(&self) -> usize {
        self.warnings
    }

    pub fn errors(&self) -> usize {
        self.errors
    }

    pub fn pid(&self) -> Option<u32> {
        match self.phase {
            Phase::Running { pid, .. } => Some(pid),
            _ => None,
        }
    }

    /// Something to show: it builds, runs, or ran.
    pub fn is_active(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// Build Run's target, then run it, stopping the one that runs.
    pub fn start(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.config = None;
        self.begin(root, cx);
    }

    /// Build the project, then run `config` (a program of launch.json, run
    /// without the debugger), stopping the one that runs.
    pub fn start_config(&mut self, root: PathBuf, config: LaunchConfig, cx: &mut Context<Self>) {
        self.config = Some(config);
        self.begin(root, cx);
    }

    fn begin(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        self.stop_process();
        self.label = match &self.config {
            Some(config) => config.name.clone().into(),
            None => run_label(cx).unwrap_or_else(|| SharedString::new_static("Run")),
        };
        if self.root.as_ref() != Some(&root) {
            self.rust_src = None;
            let dir = root.clone();
            cx.spawn(async move |this, cx| {
                let found = cx.background_executor().spawn({
                    let dir = dir.clone();
                    async move { rust_src(&dir) }
                });
                let found = found.await;
                let _ = this.update(cx, |this, cx| {
                    if this.root.as_ref() == Some(&dir) {
                        this.rust_src = found;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.root = Some(root.clone());
        let built = match self.config {
            Some(_) => build::build_project(root, cx),
            None => build::build_for_run(root, cx).map(Some),
        };
        match built {
            Ok(Some(run)) => self.phase = Phase::Building { run },
            // Nothing to build first.
            Ok(None) => self.launch_next(cx),
            Err(message) => self.phase = Phase::Failed { message: message.into() },
        }
        cx.notify();
    }

    /// Stop it and start it again (building first).
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        self.begin(root, cx);
    }

    /// Stop the build for it, or the program.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Building { .. } => {
                build::stop(cx);
                self.phase = Phase::Idle;
            }
            Phase::Running { .. } => self.stop_process(),
            _ => return,
        }
        cx.notify();
    }

    fn stop_process(&mut self) {
        if let Phase::Running { pid, .. } = self.phase
            && let Some(stop) = &self.stop
        {
            stop.store(true, Ordering::SeqCst);
            let _ = std::thread::Builder::new()
                .name("dove-run-stop".into())
                .spawn(move || dove_os::process::kill_tree(pid));
        }
    }

    /// Send a line to its stdin.
    pub fn send_input(&mut self, text: &str) -> Result<(), String> {
        let stdin = self.stdin.as_ref().ok_or("The program isn't running")?;
        let mut stdin = stdin.lock().unwrap_or_else(|err| err.into_inner());
        stdin
            .write_all(format!("{text}\n").as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("Could not send it: {err}"))
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.lines.clear();
        self.warnings = 0;
        self.errors = 0;
        cx.notify();
    }

    fn build_finished(&mut self, run: u64, success: bool, cx: &mut Context<Self>) {
        if self.phase != (Phase::Building { run }) {
            return;
        }
        if !success {
            self.phase = Phase::BuildFailed { run };
            cx.notify();
            return;
        }
        self.launch_next(cx);
    }

    /// Start what was built: the configuration, else Run's target.
    fn launch_next(&mut self, cx: &mut Context<Self>) {
        let command = match &self.config {
            Some(config) => match &config.program {
                Some(program) => Ok((
                    RunCommand {
                        program: program.clone(),
                        args: config.args.clone(),
                        cwd: config.cwd.clone().or_else(|| self.root.clone()).unwrap_or_default(),
                    },
                    config.env.clone(),
                )),
                None => Err(format!("{} names no program to run", config.name)),
            },
            None => build::run_command(cx).map(|command| (command, BTreeMap::new())),
        };
        match command {
            Ok((command, env)) => self.launch(command, env, cx),
            Err(message) => {
                self.phase = Phase::Failed { message: message.into() };
                cx.notify();
            }
        }
    }

    fn launch(&mut self, run: RunCommand, env: BTreeMap<String, String>, cx: &mut Context<Self>) {
        let mut command = Command::new(&run.program);
        command.args(&run.args).current_dir(&run.cwd).envs(env).stdin(Stdio::piped());
        // Its own process group, so Stop reaches what it starts.
        dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
        let spawned = output_pipe(&mut command).and_then(|output| Ok((command.spawn()?, output)));
        // The pipe's writing ends go with it: reading ends when the program does.
        drop(command);
        let (mut child, output) = match spawned {
            Ok(spawned) => spawned,
            Err(err) => {
                self.phase = Phase::Failed {
                    message: format!("Could not start {}: {err}", run.program.display()).into(),
                };
                cx.notify();
                return;
            }
        };
        let pid = child.id();
        let started = Instant::now();
        self.lines.clear();
        self.raw_tail.clear();
        self.warnings = 0;
        self.errors = 0;
        self.history.clear();
        self.phase = Phase::Running { pid, started };
        self.stdin = child.stdin.take().map(|stdin| Arc::new(Mutex::new(stdin)));
        let stop = Arc::new(AtomicBool::new(false));
        self.stop = Some(stop.clone());

        let (lines, received) = smol::channel::unbounded::<String>();
        read_pipe(output, lines);
        let (exit_sender, exited) = smol::channel::bounded::<Option<i32>>(1);
        let _ = std::thread::Builder::new().name("dove-run-wait".into()).spawn(move || {
            let code = child.wait().ok().and_then(|status| status.code());
            let _ = exit_sender.send_blocking(code);
        });

        // Output, in batches so a flood still lets frames through.
        let output = cx.spawn(async move |this, cx| {
            while let Ok(first) = received.recv().await {
                let mut batch = vec![first];
                while batch.len() < 512
                    && let Ok(next) = received.try_recv()
                {
                    batch.push(next);
                }
                if this.update(cx, |this, cx| this.push_lines(batch, cx)).is_err() {
                    return;
                }
            }
            // Both pipes closed: the program (and what held them) ended.
            let code = exited.recv().await.ok().flatten();
            let _ = this.update(cx, |this, cx| this.ended(pid, code, started, cx));
        });
        let sampler = Arc::new(Sampler::new(pid));
        let sampling = cx.spawn(async move |this, cx| {
            loop {
                let sampler = sampler.clone();
                let reading = cx.background_executor().spawn(async move { sampler.read() }).await;
                let Some(reading) = reading else { return };
                let running = this
                    .update(cx, |this, cx| {
                        let running = this.pid() == Some(pid);
                        if running {
                            this.history.push(reading);
                            cx.notify();
                        }
                        running
                    })
                    .unwrap_or(false);
                if !running {
                    return;
                }
                cx.background_executor().timer(SAMPLE_EVERY).await;
            }
        });
        self.tasks = vec![output, sampling];
        cx.notify();
    }

    fn push_lines(&mut self, batch: Vec<String>, cx: &mut Context<Self>) {
        let now = chrono::Local::now().format("%H:%M:%S%.3f").to_string();
        for raw in batch {
            let text = dove_build::ansi::strip(&raw).into_owned();
            let line = log::parse(&text, &now, false);
            if line.is_warning() {
                self.warnings += 1;
            } else if line.is_error() {
                self.errors += 1;
            }
            if self.lines.len() == MAX_LINES {
                self.lines.pop_front();
            }
            self.lines.push_back(line);
            if self.raw_tail.len() == PANIC_TAIL {
                self.raw_tail.pop_front();
            }
            self.raw_tail.push_back(text);
        }
        cx.notify();
    }

    fn ended(&mut self, pid: u32, code: Option<i32>, started: Instant, cx: &mut Context<Self>) {
        if self.pid() != Some(pid) {
            return;
        }
        let stopped = self.stop.as_ref().is_some_and(|stop| stop.load(Ordering::SeqCst));
        let panic = (!stopped).then(|| log::last_panic(self.raw_tail.iter().map(String::as_str))).flatten();
        self.phase = Phase::Ended {
            pid,
            code,
            after: started.elapsed(),
            stopped,
            panic,
        };
        self.stdin = None;
        self.stop = None;
        cx.notify();
    }

    /// Where a place the output names is on this computer: against the
    /// project when relative (the output names it relative to where cargo
    /// ran), in the toolchain's Rust sources when it is in Rust's own
    /// library (`/rustc/<commit>/library/…`). `None` for those without
    /// rust-src.
    pub fn resolve(&self, path: &Path) -> Option<PathBuf> {
        if let Some(part) = log::rust_library_part(path) {
            return self.rust_src.as_ref().map(|src| src.join(part));
        }
        Some(match &self.root {
            Some(root) if path.is_relative() => root.join(path),
            _ => path.to_path_buf(),
        })
    }
}

/// The Rust sources of the toolchain `root` builds with
/// (`<sysroot>/lib/rustlib/src/rust`), when rustup's rust-src is installed.
/// Blocking: asks rustc.
fn rust_src(root: &Path) -> Option<PathBuf> {
    let mut command = Command::new(dove_os::paths::find_program("rustc")?);
    command.args(["--print", "sysroot"]).current_dir(root).stdin(Stdio::null());
    let output = dove_os::spawn::quiet(&mut command).output().ok().filter(|output| output.status.success())?;
    let src = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()).join("lib").join("rustlib").join("src").join("rust");
    src.join("library").is_dir().then_some(src)
}

/// Send `command`'s stdout and stderr down one pipe, as a terminal gets
/// them, and return its reading end: lines then come in the order they were
/// written (two pipes read on two threads come in whichever order the
/// threads run, so a program's stderr could show before the stdout it
/// wrote first).
pub(super) fn output_pipe(command: &mut Command) -> io::Result<PipeReader> {
    let (reader, writer) = io::pipe()?;
    command.stdout(writer.try_clone()?).stderr(writer);
    Ok(reader)
}

/// Read `pipe` a line at a time into `lines` (on its own thread).
fn read_pipe(pipe: impl Read + Send + 'static, lines: smol::channel::Sender<String>) {
    let _ = std::thread::Builder::new().name("dove-run-output".into()).spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buffer);
                    let text = text.trim_end_matches(['\n', '\r']);
                    // A bare `\r` rewrites the line: keep what follows the last.
                    let text = text.rsplit('\r').next().unwrap_or(text).to_owned();
                    if lines.send_blocking(text).is_err() {
                        break;
                    }
                }
            }
        }
    });
}
