//! Recording a profile: which recorder fits a target, the command it runs,
//! and the run itself as [`Event`]s, ending in the file it wrote or a
//! [`Failure`] that says what the user can do about it.
//!
//! samply profiles any native code (C, C++, Rust, Go, Zig, Swift…) on
//! Linux (perf events), macOS and Windows (ETW). On Windows an elevated
//! dove drives xperf itself and has samply import the trace (see
//! [`crate::etw`]); otherwise samply records through its own elevated
//! helper, which Windows asks the user to approve. Python goes to
//! py-spy and .NET to dotnet-trace when they are installed, since they see
//! interpreted frames samply can't; Go tests use the Go runtime's own
//! profiler, and a Go service its `net/http/pprof` endpoint.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::tools::Tool;

/// What to profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Run a program and record it until it exits (or is stopped).
    Launch {
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
    },
    /// Record a running process until stopped.
    Attach { pid: u32, name: String },
    /// A Go package's tests, with the runtime's CPU profiler.
    GoTest {
        dir: PathBuf,
        /// `-run` pattern; every test when `None`.
        run: Option<String>,
    },
    /// A Go service's `net/http/pprof` endpoint for `seconds`.
    GoHttp { url: String, seconds: u32 },
}

impl Target {
    /// "hot.exe", "pid 4312 · api.exe", "go test ./store".
    pub fn label(&self) -> String {
        match self {
            Target::Launch { program, args, .. } => {
                let name = program.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                match args.first() {
                    Some(first) if is_python(program) || is_dotnet(program) => format!("{name} {first}"),
                    _ => name,
                }
            }
            Target::Attach { pid, name } => format!("{name} · pid {pid}"),
            Target::GoTest { dir, run } => {
                let package = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                match run {
                    Some(run) => format!("go test {package} -run {run}"),
                    None => format!("go test {package}"),
                }
            }
            Target::GoHttp { url, seconds } => format!("{} · {seconds} s", short_url(url)),
        }
    }
}

fn short_url(url: &str) -> &str {
    let url = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).unwrap_or(url);
    url.split('/').next().unwrap_or(url)
}

/// How a target is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Samply,
    PySpy,
    DotnetTrace,
    GoTest,
    GoHttp,
}

impl Backend {
    pub fn tool(self) -> Option<Tool> {
        match self {
            Backend::Samply => Some(Tool::Samply),
            Backend::PySpy => Some(Tool::PySpy),
            Backend::DotnetTrace => Some(Tool::DotnetTrace),
            Backend::GoTest => Some(Tool::Go),
            Backend::GoHttp => None,
        }
    }

    /// Everything it needs installed: on Windows, an elevated dove records
    /// with xperf itself (a current one, which dove installs).
    pub fn tools(self) -> Vec<Tool> {
        match self {
            Backend::Samply if records_etw_itself() => vec![Tool::Samply, Tool::Xperf],
            backend => backend.tool().into_iter().collect(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Backend::Samply => "samply",
            Backend::PySpy => "py-spy",
            Backend::DotnetTrace => "dotnet-trace",
            Backend::GoTest => "go test",
            Backend::GoHttp => "pprof",
        }
    }

    /// The file it writes.
    fn extension(self) -> &'static str {
        match self {
            Backend::Samply => "json.gz",
            Backend::PySpy | Backend::DotnetTrace => "speedscope.json",
            Backend::GoTest => "pprof",
            Backend::GoHttp => "pb.gz",
        }
    }
}

fn stem(program: &Path) -> String {
    program.file_stem().map(|stem| stem.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

fn is_python(program: &Path) -> bool {
    let stem = stem(program);
    stem == "py" || stem.starts_with("python") || program.extension().is_some_and(|ext| ext == "py")
}

fn is_dotnet(program: &Path) -> bool {
    stem(program) == "dotnet"
}

/// The recorder for `target`: the language's own profiler where it sees
/// more than samply and is installed (or `installable`), else samply.
pub fn backend_for(target: &Target, installed: impl Fn(Tool) -> bool) -> Backend {
    match target {
        Target::GoTest { .. } => Backend::GoTest,
        Target::GoHttp { .. } => Backend::GoHttp,
        Target::Launch { program, .. } if is_python(program) && installed(Tool::PySpy) => Backend::PySpy,
        Target::Launch { program, .. } if is_dotnet(program) && installed(Tool::DotnetTrace) => Backend::DotnetTrace,
        Target::Attach { name, .. } if is_python(Path::new(name)) && installed(Tool::PySpy) => Backend::PySpy,
        Target::Attach { name, .. } if is_dotnet(Path::new(name)) && installed(Tool::DotnetTrace) => Backend::DotnetTrace,
        _ => Backend::Samply,
    }
}

/// A command to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    /// What it writes.
    pub output: PathBuf,
    /// Whether recording starts only once Windows approved samply's
    /// elevated helper (it says so on stderr).
    pub awaits_elevation: bool,
}

/// The command that records `target` with `backend` (whose program is at
/// `tool`) into a file under `out_dir`. `None` for [`Backend::GoHttp`],
/// which is a download.
pub fn invocation(target: &Target, backend: Backend, tool: &Path, out_dir: &Path) -> Option<Invocation> {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let slug: String = target
        .label()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .take(4)
        .collect::<Vec<_>>()
        .join("-");
    let output = out_dir.join(format!("{slug}-{stamp}.{}", backend.extension()));
    let out = output.to_string_lossy().into_owned();
    let mut env = Vec::new();
    let mut awaits_elevation = false;
    let (args, cwd): (Vec<String>, Option<PathBuf>) = match (backend, target) {
        (Backend::Samply, _) => {
            let mut args = vec!["record".into(), "--save-only".into(), "--unstable-presymbolicate".into(), "-o".into(), out];
            if cfg!(windows) {
                // The elevated helper's replies (on stderr) say when the
                // recording started. It finds xperf itself: UAC starts it
                // with the machine's environment, not this one.
                env.push(("RUST_LOG".into(), "samply::windows=info".into()));
                awaits_elevation = !dove_os::process::is_elevated();
            }
            match target {
                Target::Launch { program, args: rest, cwd } => {
                    if cfg!(windows) && is_dotnet(program) {
                        args.push("--coreclr".into());
                    }
                    args.push("--".into());
                    args.push(program.to_string_lossy().into_owned());
                    args.extend(rest.iter().cloned());
                    (args, Some(cwd.clone()))
                }
                Target::Attach { pid, .. } => {
                    args.extend(["--pid".into(), pid.to_string()]);
                    (args, None)
                }
                _ => return None,
            }
        }
        (Backend::PySpy, Target::Launch { program, args: rest, cwd }) => {
            let mut args = vec!["record".into(), "--format".into(), "speedscope".into(), "-o".into(), out, "--".into()];
            args.push(program.to_string_lossy().into_owned());
            args.extend(rest.iter().cloned());
            (args, Some(cwd.clone()))
        }
        (Backend::PySpy, Target::Attach { pid, .. }) => (
            vec![
                "record".into(),
                "--format".into(),
                "speedscope".into(),
                "-o".into(),
                out,
                "--pid".into(),
                pid.to_string(),
            ],
            None,
        ),
        (Backend::DotnetTrace, Target::Launch { program, args: rest, cwd }) => {
            let mut args = vec!["collect".into(), "--format".into(), "Speedscope".into(), "-o".into(), out, "--".into()];
            args.push(program.to_string_lossy().into_owned());
            args.extend(rest.iter().cloned());
            (args, Some(cwd.clone()))
        }
        (Backend::DotnetTrace, Target::Attach { pid, .. }) => (
            vec![
                "collect".into(),
                "--format".into(),
                "Speedscope".into(),
                "-o".into(),
                out,
                "-p".into(),
                pid.to_string(),
            ],
            None,
        ),
        (Backend::GoTest, Target::GoTest { dir, run }) => {
            let mut args = vec!["test".into(), "-count=1".into(), "-cpuprofile".into(), out];
            if let Some(run) = run {
                args.extend(["-run".into(), run.clone()]);
            }
            args.push(".".into());
            (args, Some(dir.clone()))
        }
        _ => return None,
    };
    Some(Invocation {
        program: tool.to_path_buf(),
        args,
        cwd,
        env,
        output,
        awaits_elevation,
    })
}

/// What a recording reports, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A line of the recorder's (or the profiled program's) output.
    Line(String),
    /// Samples are being taken (on Windows, once the user approved the
    /// elevated helper).
    Recording,
    /// The recorder is writing and symbolicating the profile.
    Processing,
    Finished(Result<PathBuf, Failure>),
}

/// Why a recording produced no profile, as the user can act on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Windows records through ETW, which needs administrator rights: the
    /// approval prompt was declined (or dove could not show it).
    NeedsElevation,
    /// Windows records with xperf, from the Windows Performance Toolkit.
    XperfMissing,
    /// Another trace holds the kernel logger (Windows runs one at a time).
    KernelLoggerBusy,
    /// xperf refused to start the trace; its message.
    XperfFailed(String),
    /// xperf wrote no trace, so there was nothing to read (samply then
    /// says "The handle is invalid"); the old xperf samply's helper used,
    /// when that is the likely reason ("6.3.9600").
    NoTrace { old_xperf: Option<String> },
    /// Linux refused perf events (`kernel.perf_event_paranoid` is above 1).
    PerfEventsRestricted,
    /// The OS refused attaching to the process.
    AttachDenied(String),
    /// The recorder could not start.
    Spawn(String),
    /// It ended without writing a profile; the last lines it printed.
    Exited { code: Option<i32>, tail: Vec<String> },
    Cancelled,
}

impl Failure {
    /// What went wrong, in a few words.
    pub fn title(&self) -> String {
        match self {
            Failure::NeedsElevation => "Recording needs administrator approval".into(),
            Failure::XperfMissing => "Recording on Windows needs xperf".into(),
            Failure::KernelLoggerBusy => "Another trace is using the kernel logger".into(),
            Failure::XperfFailed(_) => "xperf could not start the trace".into(),
            Failure::NoTrace { .. } => "The trace was never written".into(),
            Failure::PerfEventsRestricted => "Linux is not allowing perf events".into(),
            Failure::AttachDenied(_) => "Attaching to the process was refused".into(),
            Failure::Spawn(_) => "The recorder could not start".into(),
            Failure::Exited { code: Some(code), .. } => format!("The recorder stopped with exit code {code}"),
            Failure::Exited { code: None, .. } => "The recorder stopped without writing a profile".into(),
            Failure::Cancelled => "Recording cancelled".into(),
        }
    }

    /// What happened and what to do, in plain words; the recorder's own
    /// output is shown apart from it.
    pub fn guidance(&self) -> String {
        match self {
            Failure::NeedsElevation => "Windows samples CPUs through ETW, which only administrators may start. \
                Record again and choose Yes when Windows asks whether samply may make changes, or turn on \
                Settings › General › Run Dove as administrator and start dove again."
                .into(),
            Failure::XperfMissing => "dove samples CPUs on Windows with xperf, from the Windows Performance \
                Toolkit. Turn on Settings › General › Run Dove as administrator, start dove again and record to \
                have dove download it from Microsoft, or install the Windows Performance Toolkit yourself."
                .into(),
            Failure::KernelLoggerBusy => "Windows runs one kernel trace at a time, and another one is running \
                (Process Monitor, WPR or a recording that never stopped). Stop it, for example with `xperf -stop` \
                in an administrator terminal, then record again."
                .into(),
            Failure::XperfFailed(message) => format!(
                "xperf refused to start the kernel trace: “{message}” Close other profilers that may be tracing, \
                 then record again."
            ),
            Failure::NoTrace { old_xperf: Some(version) } => format!(
                "samply's elevated helper ran xperf {version}, an old one that comes first on the system PATH, \
                 and it did not start the trace. Turn on Settings › General › Run Dove as administrator and start \
                 dove again, so dove records with its own, current xperf."
            ),
            Failure::NoTrace { old_xperf: None } => "xperf did not start the kernel trace, so there was nothing \
                to read. Close other profilers that may be tracing, then record again."
                .into(),
            Failure::PerfEventsRestricted => "Allow perf events for your user with \
                `echo 1 | sudo tee /proc/sys/kernel/perf_event_paranoid`, then record again."
                .into(),
            Failure::AttachDenied(_) => "The system did not let the recorder read the process. On macOS run \
                `samply setup` once; on Linux allow ptrace (`echo 0 | sudo tee /proc/sys/kernel/yama/ptrace_scope`) \
                or record with sudo."
                .into(),
            Failure::Spawn(err) => format!("{err}. Check that the recorder is installed and runs from a terminal."),
            Failure::Exited { .. } => "It ended before writing a profile. Its last words are in the recorder \
                output; fix what it reports, then record again."
                .into(),
            Failure::Cancelled => String::new(),
        }
    }

    /// Whether this is about rights the user can grant.
    pub fn is_permission(&self) -> bool {
        matches!(
            self,
            Failure::NeedsElevation | Failure::PerfEventsRestricted | Failure::AttachDenied(_)
        )
    }

    /// A page that helps: its link text and URL.
    pub fn help(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Failure::XperfMissing | Failure::NoTrace { old_xperf: Some(_) } => Some((
                "Get the Windows Performance Toolkit",
                "https://learn.microsoft.com/windows-hardware/test/wpt/",
            )),
            _ => None,
        }
    }
}

/// What a recorder's output line says about how it is going.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Recording,
    Processing,
    /// It failed this way, and (samply on Windows, where a declined prompt
    /// leaves it waiting forever) won't exit by itself.
    Failed(Failure, bool),
}

/// Read one line of a recorder's output.
pub fn signal(backend: Backend, line: &str) -> Option<Signal> {
    let lower = line.to_ascii_lowercase();
    match backend {
        Backend::Samply => {
            if line.contains("AckStartXperf") || line.contains("xperf session running") {
                Some(Signal::Recording)
            } else if line.contains("Stopping xperf") || line.contains("Processing ETL trace") {
                Some(Signal::Processing)
            } else if line.contains("Failed to execute elevated helper")
                || line.contains("Couldn't start elevated helper")
            {
                Some(Signal::Failed(Failure::NeedsElevation, true))
            } else if line.contains("requires Administrator privileges") {
                Some(Signal::Failed(Failure::NeedsElevation, false))
            } else if line.contains("Could not find an xperf installation") {
                Some(Signal::Failed(Failure::XperfMissing, false))
            } else if line.contains("-2147024890") || line.contains("The handle is invalid") {
                // ProcessTrace on a trace xperf never wrote (samply goes on
                // whether or not xperf started).
                Some(Signal::Failed(Failure::NoTrace { old_xperf: None }, false))
            } else if lower.contains("perf_event_paranoid") {
                Some(Signal::Failed(Failure::PerfEventsRestricted, false))
            } else if lower.contains("task_for_pid") || lower.contains("samply setup") {
                Some(Signal::Failed(Failure::AttachDenied(line.trim().to_owned()), false))
            } else {
                None
            }
        }
        Backend::PySpy => {
            if lower.contains("permission denied") || lower.contains("operation not permitted") {
                Some(Signal::Failed(Failure::AttachDenied(line.trim().to_owned()), false))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// A recording in progress.
pub struct Recording {
    pub backend: Backend,
    pub output: PathBuf,
    pub events: mpsc::Receiver<Event>,
    control: Arc<Control>,
}

#[derive(Default)]
pub(crate) struct Control {
    pub(crate) pid: Mutex<Option<u32>>,
    pub(crate) cancelled: AtomicBool,
    pub(crate) stopping: AtomicBool,
}

impl Recording {
    /// Stop recording and keep what was recorded (Ctrl+C to the recorder).
    pub fn stop(&self) {
        self.control.stopping.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.control.pid.lock().unwrap_or_else(|err| err.into_inner())
            && let Err(err) = dove_os::process::interrupt(pid)
        {
            log::warn!("could not send Ctrl+C to the recorder (pid {pid}): {err}");
        }
    }

    /// Abandon the recording.
    pub fn cancel(&self) {
        self.control.cancelled.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.control.pid.lock().unwrap_or_else(|err| err.into_inner()) {
            dove_os::process::kill_tree(pid);
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // A recording nobody listens to is abandoned (an attached one
        // waits for this, with no process of its own to kill).
        self.cancel();
    }
}

/// Whether samply recordings on this machine run through [`crate::etw`]:
/// on Windows, when dove is elevated.
pub fn records_etw_itself() -> bool {
    cfg!(windows) && dove_os::process::is_elevated()
}

/// Start recording `target` with `backend` (its tool at `tool`, unused for
/// [`Backend::GoHttp`]), writing under `out_dir`.
pub fn start(target: &Target, backend: Backend, tool: Option<&Path>, out_dir: &Path) -> Result<Recording, Failure> {
    std::fs::create_dir_all(out_dir).map_err(|err| Failure::Spawn(format!("{}: {err}", out_dir.display())))?;
    let (sender, events) = mpsc::channel();
    let control = Arc::new(Control::default());
    if let Target::GoHttp { url, seconds } = target {
        let output = invocation_output_for_http(target, out_dir);
        let url = pprof_url(url, *seconds);
        let path = output.clone();
        let timeout = Duration::from_secs(u64::from(*seconds) + 30);
        let cancel = control.clone();
        std::thread::spawn(move || {
            let _ = sender.send(Event::Line(format!("GET {url}")));
            let _ = sender.send(Event::Recording);
            let result = download(&url, &path, timeout);
            let result = if cancel.cancelled.load(Ordering::SeqCst) {
                Err(Failure::Cancelled)
            } else {
                result.map(|()| path)
            };
            let _ = sender.send(Event::Finished(result));
        });
        return Ok(Recording {
            backend,
            output,
            events,
            control,
        });
    }
    let tool = tool.ok_or_else(|| Failure::Spawn(format!("{} is not installed", backend.label())))?;
    let invocation =
        invocation(target, backend, tool, out_dir).ok_or_else(|| Failure::Spawn("Nothing to record".into()))?;
    if backend == Backend::Samply && records_etw_itself() {
        let output = invocation.output.clone();
        let (target, samply, worker) = (target.clone(), tool.to_path_buf(), control.clone());
        let path = output.clone();
        std::thread::spawn(move || {
            let result = match Tool::Xperf.find() {
                Some(xperf) => crate::etw::record(&target, &xperf, &samply, &path, &sender, &worker),
                None => Err(Failure::XperfMissing),
            };
            *worker.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
            let _ = sender.send(Event::Finished(result));
        });
        return Ok(Recording {
            backend,
            output,
            events,
            control,
        });
    }
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &invocation.cwd {
        command.current_dir(cwd);
    }
    for (key, value) in &invocation.env {
        command.env(key, value);
    }
    // A group of its own, so cancelling reaches what it starts.
    dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
    let mut child = command.spawn().map_err(|err| Failure::Spawn(err.to_string()))?;
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(child.id());
    let _ = sender.send(Event::Line(display_command(&invocation)));
    if !invocation.awaits_elevation {
        let _ = sender.send(Event::Recording);
    }
    let output = invocation.output.clone();
    let worker = control.clone();
    std::thread::spawn(move || {
        let result = watch(&mut child, backend, &invocation, &sender, &worker);
        *worker.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
        let _ = sender.send(Event::Finished(result));
    });
    Ok(Recording {
        backend,
        output,
        events,
        control,
    })
}

fn invocation_output_for_http(target: &Target, out_dir: &Path) -> PathBuf {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let seconds = match target {
        Target::GoHttp { seconds, .. } => *seconds,
        _ => 0,
    };
    out_dir.join(format!("cpu-{seconds}s-{stamp}.pb.gz"))
}

/// The CPU profile URL of a `net/http/pprof` endpoint: `:6060`,
/// `localhost:6060` or a full URL.
pub fn pprof_url(endpoint: &str, seconds: u32) -> String {
    let endpoint = endpoint.trim();
    let base = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        endpoint.to_owned()
    } else if let Some(port) = endpoint.strip_prefix(':') {
        format!("http://localhost:{port}")
    } else {
        format!("http://{endpoint}")
    };
    let base = base.trim_end_matches('/');
    if base.contains("/debug/pprof/profile") {
        if base.contains("seconds=") {
            base.to_owned()
        } else {
            format!("{base}?seconds={seconds}")
        }
    } else {
        format!("{base}/debug/pprof/profile?seconds={seconds}")
    }
}

fn download(url: &str, path: &Path, timeout: Duration) -> Result<(), Failure> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_global(Some(timeout))
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|err| Failure::Exited {
        code: None,
        tail: vec![format!("{url}: {err}")],
    })?;
    let bytes = response.body_mut().with_config().limit(1 << 30).read_to_vec().map_err(|err| Failure::Exited {
        code: None,
        tail: vec![format!("{url}: {err}")],
    })?;
    std::fs::write(path, bytes).map_err(|err| Failure::Spawn(format!("{}: {err}", path.display())))
}

fn display_command(invocation: &Invocation) -> String {
    let program = invocation.program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    std::iter::once(program)
        .chain(invocation.args.iter().map(|arg| {
            if arg.contains(' ') {
                format!("\"{arg}\"")
            } else {
                arg.clone()
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Forward the recorder's output until it exits; what it produced.
fn watch(
    child: &mut Child,
    backend: Backend,
    invocation: &Invocation,
    sender: &mpsc::Sender<Event>,
    control: &Control,
) -> Result<PathBuf, Failure> {
    let (lines_sender, lines) = mpsc::channel();
    let readers = [
        child.stdout.take().map(|out| dove_build::read_lines(out, lines_sender.clone())),
        child.stderr.take().map(|err| dove_build::read_lines(err, lines_sender.clone())),
    ];
    drop(lines_sender);
    let mut tail: Vec<String> = Vec::new();
    let mut failure = None;
    for line in lines {
        match signal(backend, &line) {
            Some(Signal::Recording) => {
                let _ = sender.send(Event::Recording);
            }
            Some(Signal::Processing) => {
                let _ = sender.send(Event::Processing);
            }
            Some(Signal::Failed(reason, stuck)) => {
                if stuck {
                    dove_os::process::kill_tree(child.id());
                }
                failure.get_or_insert(reason);
            }
            None => {}
        }
        if tail.len() == 12 {
            tail.remove(0);
        }
        tail.push(line.clone());
        let _ = sender.send(Event::Line(line));
    }
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let status = child.wait().ok();
    if control.cancelled.load(Ordering::SeqCst) {
        return Err(Failure::Cancelled);
    }
    if let Some(failure) = failure {
        return Err(match failure {
            // samply's helper takes the first xperf on the system PATH.
            Failure::NoTrace { .. } => Failure::NoTrace {
                old_xperf: crate::etw::old_xperf_on_path().map(|xperf| xperf.version_label()),
            },
            failure => failure,
        });
    }
    match find_output(backend, &invocation.output) {
        Some(path) => Ok(path),
        None => Err(Failure::Exited {
            code: status.and_then(|status| status.code()),
            tail,
        }),
    }
}

/// The file a recorder wrote: dotnet-trace names its speedscope file after
/// the trace it converts.
fn find_output(backend: Backend, expected: &Path) -> Option<PathBuf> {
    if expected.metadata().is_ok_and(|meta| meta.len() > 0) {
        return Some(expected.to_path_buf());
    }
    if backend != Backend::DotnetTrace {
        return None;
    }
    let dir = expected.parent()?;
    let stem = expected.file_name()?.to_string_lossy().split('.').next()?.to_owned();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            name.starts_with(&stem) && name.ends_with(".speedscope.json")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn launch(program: &str) -> Target {
        Target::Launch {
            program: PathBuf::from(program),
            args: vec!["app.py".into()],
            cwd: PathBuf::from("/w"),
        }
    }

    #[test]
    fn picks_the_language_profiler_when_installed() {
        assert_eq!(backend_for(&launch("/usr/bin/python3"), |_| true), Backend::PySpy);
        assert_eq!(backend_for(&launch("/usr/bin/python3"), |_| false), Backend::Samply);
        assert_eq!(backend_for(&launch("/usr/share/dotnet/dotnet"), |_| true), Backend::DotnetTrace);
        assert_eq!(backend_for(&launch("/w/target/release/hot"), |_| true), Backend::Samply);
        assert_eq!(
            backend_for(
                &Target::Attach {
                    pid: 3,
                    name: "python.exe".into()
                },
                |tool| tool == Tool::PySpy
            ),
            Backend::PySpy
        );
    }

    #[test]
    fn samply_records_the_program_after_a_double_dash() {
        let target = Target::Launch {
            program: PathBuf::from("/w/hot"),
            args: vec!["--fast".into()],
            cwd: PathBuf::from("/w"),
        };
        let invocation = invocation(&target, Backend::Samply, Path::new("/t/samply"), Path::new("/o")).unwrap();
        let dash = invocation.args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(&invocation.args[..3], ["record", "--save-only", "--unstable-presymbolicate"]);
        assert_eq!(&invocation.args[dash + 1..], ["/w/hot", "--fast"]);
        assert!(invocation.output.to_string_lossy().ends_with(".json.gz"));
        assert_eq!(invocation.cwd, Some(PathBuf::from("/w")));
        let attach = super::invocation(
            &Target::Attach {
                pid: 42,
                name: "api".into(),
            },
            Backend::Samply,
            Path::new("/t/samply"),
            Path::new("/o"),
        )
        .unwrap();
        assert!(attach.args.ends_with(&["--pid".into(), "42".into()]));
    }

    #[test]
    fn go_tests_use_the_runtime_profiler() {
        let target = Target::GoTest {
            dir: PathBuf::from("/w/store"),
            run: Some("TestOrder".into()),
        };
        let invocation = invocation(&target, Backend::GoTest, Path::new("go"), Path::new("/o")).unwrap();
        assert_eq!(invocation.args[..3], ["test", "-count=1", "-cpuprofile"]);
        assert!(invocation.args.ends_with(&["-run".into(), "TestOrder".into(), ".".into()]));
        assert_eq!(target.label(), "go test store -run TestOrder");
    }

    #[test]
    fn pprof_endpoints() {
        assert_eq!(pprof_url(":6060", 30), "http://localhost:6060/debug/pprof/profile?seconds=30");
        assert_eq!(pprof_url("api:8080/", 5), "http://api:8080/debug/pprof/profile?seconds=5");
        assert_eq!(
            pprof_url("http://h/debug/pprof/profile?seconds=9", 30),
            "http://h/debug/pprof/profile?seconds=9"
        );
    }

    #[test]
    fn reads_samply_windows_states() {
        assert_eq!(
            signal(
                Backend::Samply,
                "[INFO samply::windows::utility_process::parent] Received reply from elevated helper: AckMsg(AckStartXperf)"
            ),
            Some(Signal::Recording)
        );
        assert_eq!(
            signal(
                Backend::Samply,
                "thread 'UtilityProcessSession' panicked at samply\\src\\windows\\elevated_helper.rs:164:51:\nFailed to execute elevated helper: Os { code: 1223 }"
            ),
            Some(Signal::Failed(Failure::NeedsElevation, true))
        );
        assert_eq!(
            signal(Backend::Samply, "samply requires Administrator privileges for profiling on Windows."),
            Some(Signal::Failed(Failure::NeedsElevation, false))
        );
        assert_eq!(
            signal(Backend::Samply, "Could not find an xperf installation."),
            Some(Signal::Failed(Failure::XperfMissing, false))
        );
        assert_eq!(
            signal(Backend::Samply, "'/proc/sys/kernel/perf_event_paranoid' is currently set to 2."),
            Some(Signal::Failed(Failure::PerfEventsRestricted, false))
        );
        assert_eq!(signal(Backend::Samply, "hello from the program"), None);
    }

    /// samply's log when xperf never wrote the trace (dove's report of
    /// kestrel-exe-1794398299): `dbg!` prints the error over several lines.
    #[test]
    fn a_trace_that_was_never_written() {
        let log = r#"[INFO samply::windows::utility_process::parent] Received reply from elevated helper: AckMsg(AckStopXperf { kernel_output_file: "C:\\Users\\dev\\code\\_scratch\\kestrel-dbg\\.dove\\profiles\\kestrel-exe-1794398299.kernel.etl", user_output_file: None })
Processing ETL trace...
[samply\src\windows\etw_gecko.rs:39:9] etl_file = "C:\\Users\\dev\\code\\_scratch\\kestrel-dbg\\.dove\\profiles\\kestrel-exe-1794398299.kernel.etl"
[samply\src\windows\etw_gecko.rs:40:9] &result = Err(
    Os {
        code: -2147024890,
        kind: Uncategorized,
        message: "The handle is invalid.",
    },
)"#;
        let failures: Vec<Failure> = log
            .lines()
            .filter_map(|line| match signal(Backend::Samply, line) {
                Some(Signal::Failed(failure, stuck)) => {
                    assert!(!stuck, "samply exits by itself");
                    Some(failure)
                }
                _ => None,
            })
            .collect();
        assert_eq!(failures.first(), Some(&Failure::NoTrace { old_xperf: None }));
        assert_eq!(
            signal(Backend::Samply, r#"[samply\src\windows\etw_gecko.rs:40:9] &result = Err(Os { code: -2147024890, message: "The handle is invalid." })"#),
            Some(Signal::Failed(Failure::NoTrace { old_xperf: None }, false))
        );

        let old = Failure::NoTrace {
            old_xperf: Some("6.3.9600".into()),
        };
        assert_eq!(old.title(), "The trace was never written");
        assert!(old.guidance().contains("xperf 6.3.9600"));
        assert!(old.guidance().contains("Run Dove as administrator"));
        assert!(old.help().is_some());
        assert!(Failure::NoTrace { old_xperf: None }.help().is_none());
    }

    /// The sentence under a failure is never the recorder's raw output.
    #[test]
    fn guidance_is_a_sentence_not_a_log() {
        let exited = Failure::Exited {
            code: Some(1),
            tail: vec!["line one".into(), "line two".into()],
        };
        assert_eq!(exited.title(), "The recorder stopped with exit code 1");
        for failure in [
            exited,
            Failure::AttachDenied("task_for_pid failed".into()),
            Failure::PerfEventsRestricted,
            Failure::KernelLoggerBusy,
            Failure::XperfFailed("NT Kernel Logger: Invalid flags. (0x3ec).".into()),
            Failure::XperfMissing,
        ] {
            let guidance = failure.guidance();
            assert!(!guidance.contains('\n'), "{guidance}");
            assert!(!guidance.contains("line one") && !guidance.contains("task_for_pid failed"), "{guidance}");
        }
    }
}
