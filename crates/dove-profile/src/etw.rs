//! Recording on Windows when dove runs elevated: dove starts the kernel
//! trace with xperf itself, runs the program, stops the trace and has
//! `samply import` turn it into a profile, the same steps samply's
//! `record` takes in its elevated helper.
//!
//! samply's helper is started through UAC, so it sees the machine's `PATH`
//! rather than dove's and takes the first xperf there, often the Windows
//! 8.1 kit's. It also ignores xperf's exit code: when xperf refuses to
//! start the trace, samply goes on to read a trace that was never written
//! and stops with "The handle is invalid". Driving xperf here picks a
//! current xperf (dove installs one when there is none), checks that the
//! trace started and was written, and shows xperf's own message when not.

use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use crate::{
    record::{Control, Event, Failure, Target},
    sys,
    tools::tools_dir,
};

/// Samples per second, as `samply record` takes them by default.
const RATE_HZ: u64 = 1000;
/// Lines of output kept for a failure.
const TAIL: usize = 12;
/// How long a stopped program has to exit before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(3);
/// The user-mode session for .NET's runtime events.
const USER_SESSION: &str = "DoveSamplySession";

/// An xperf, and the version its banner reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xperf {
    pub path: PathBuf,
    /// Major, minor, build.
    pub version: Option<(u32, u32, u32)>,
}

impl Xperf {
    /// From the Windows 10 kit or later. Older ones (the 8.1 kit's 6.3)
    /// predate the Windows releases they would trace.
    pub fn is_current(&self) -> bool {
        self.version.is_some_and(|(major, ..)| major >= 10)
    }

    /// "6.3.9600", or "unknown".
    pub fn version_label(&self) -> String {
        match self.version {
            Some((major, minor, build)) => format!("{major}.{minor}.{build}"),
            None => "of unknown version".into(),
        }
    }

    /// Run it without arguments and read the version from its banner.
    /// Spawns a process: off the main thread.
    fn probe(path: PathBuf) -> Self {
        let mut command = Command::new(&path);
        command.stdin(Stdio::null());
        hide(&mut command);
        let version = command.output().ok().and_then(|output| {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            parse_version(&text)
        });
        Self { path, version }
    }
}

/// The version in xperf's banner: "Performance Analyzer Version 10.0.26100".
pub fn parse_version(banner: &str) -> Option<(u32, u32, u32)> {
    banner.split_whitespace().find_map(|word| {
        let mut parts = word.split('.').map(|part| part.parse::<u32>().ok());
        match (parts.next()?, parts.next()?, parts.next()?) {
            (Some(major), Some(minor), Some(build)) => Some((major, minor, build)),
            _ => None,
        }
    })
}

/// Where dove installs xperf (unpacked from the Windows SDK's installer).
pub fn own_xperf_dir() -> PathBuf {
    tools_dir().join("xperf")
}

/// The xperf.exe inside [`own_xperf_dir`].
pub fn own_xperf() -> PathBuf {
    own_xperf_dir()
        .join("Windows Kits")
        .join("10")
        .join("Windows Performance Toolkit")
        .join("xperf.exe")
}

/// The xperf to record with: the Windows 10 kit's, dove's own, or one on
/// `PATH`, the first current one; an old one only when that is all there
/// is (so the caller can say so). Spawns processes: off the main thread.
pub fn find_xperf() -> Option<Xperf> {
    if !cfg!(windows) {
        return None;
    }
    let kits = std::env::var_os("ProgramFiles(x86)")
        .map(|base| PathBuf::from(base).join("Windows Kits"))
        .map(|kits| (kits.join("10"), kits.join("8.1")));
    let kit = |dir: &Path| dir.join("Windows Performance Toolkit").join("xperf.exe");
    let mut candidates = Vec::new();
    if let Some((ten, _)) = &kits {
        candidates.push(kit(ten));
    }
    candidates.push(own_xperf());
    candidates.extend(dove_build::which("xperf"));
    if let Some((_, eight)) = &kits {
        candidates.push(kit(eight));
    }
    let mut fallback = None;
    let mut seen = Vec::new();
    for path in candidates {
        let key = path.to_string_lossy().to_ascii_lowercase();
        if seen.contains(&key) || !path.is_file() {
            continue;
        }
        seen.push(key);
        let xperf = Xperf::probe(path);
        if xperf.is_current() {
            return Some(xperf);
        }
        fallback.get_or_insert(xperf);
    }
    fallback
}

/// The xperf samply's own helper would run (the first on `PATH`), when it
/// is an old one.
pub fn old_xperf_on_path() -> Option<Xperf> {
    let path = dove_build::which("xperf")?;
    let xperf = Xperf::probe(path);
    (!xperf.is_current()).then_some(xperf)
}

/// The kernel trace beside `output`, named as samply names it:
/// `hot-17.json.gz` → `hot-17.kernel.etl`.
pub fn trace_path(output: &Path, kind: &str) -> PathBuf {
    let name = output.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = name.strip_suffix(".json.gz").or_else(|| name.strip_suffix(".gz")).unwrap_or(&name);
    output.with_file_name(format!("{stem}.{kind}.etl"))
}

/// xperf's arguments to start tracing CPU samples with stacks into
/// `kernel`, and the user-mode `providers` (if any) into `user`.
pub fn start_args(kernel: &Path, user: Option<(&Path, &[String])>) -> Vec<String> {
    // The sampling interval is in 100 ns ticks.
    let ticks = 1_000_000_000 / RATE_HZ / 100;
    let mut args: Vec<String> = vec![
        "-SetProfInt".into(),
        ticks.to_string(),
        "-on".into(),
        "PROC_THREAD+LOADER+PROFILE+CSWITCH".into(),
        "-stackwalk".into(),
        "PROFILE+CSWITCH".into(),
        "-f".into(),
        kernel.to_string_lossy().into_owned(),
        // 1 MB buffers, the most ETW allows.
        "-BufferSize".into(),
        "1024".into(),
    ];
    if let Some((user, providers)) = user {
        args.extend([
            "-start".into(),
            USER_SESSION.into(),
            "-on".into(),
            providers.join("+"),
            "-f".into(),
            user.to_string_lossy().into_owned(),
            "-BufferSize".into(),
            "1024".into(),
        ]);
    }
    args
}

/// xperf's arguments to stop what [`start_args`] started.
pub fn stop_args(user: bool) -> Vec<String> {
    let mut args = vec!["-stop".to_owned()];
    if user {
        args.extend(["-stop".into(), USER_SESSION.into()]);
    }
    args
}

/// .NET's runtime events samply needs for managed frames (as its
/// `--coreclr` asks for): loader at informational level, JIT and NGen
/// method names at verbose level.
pub fn coreclr_providers() -> Vec<String> {
    vec![
        "Microsoft-Windows-DotNETRuntime:0x8:4".into(),
        "Microsoft-Windows-DotNETRuntime:0x30:5".into(),
    ]
}

/// What xperf's output says went wrong.
pub fn xperf_failure(output: &str) -> Failure {
    let lower = output.to_ascii_lowercase();
    // Access denied, or (from -SetProfInt) STATUS_PRIVILEGE_NOT_HELD.
    if lower.contains("access is denied") || lower.contains("(0x5)") || lower.contains("0000061") {
        return Failure::NeedsElevation;
    }
    if lower.contains("already exists") || lower.contains("(0xb7)") {
        return Failure::KernelLoggerBusy;
    }
    let message = output
        .lines()
        .map(str::trim)
        .find(|line| line.to_ascii_lowercase().contains("error"))
        .or_else(|| output.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("xperf exited without a message");
    // "C:\…\xperf: error: NT Kernel Logger: Invalid flags. (0x3ec)."
    let message = message.split_once("error: ").map_or(message, |(_, rest)| rest);
    Failure::XperfFailed(message.trim().to_owned())
}

/// `samply import`'s arguments: the traces, only process `pid`, written to
/// `output` with symbols beside it.
pub fn import_args(kernel: &Path, user: Option<&Path>, output: &Path, pid: u32, name: &str) -> Vec<String> {
    let mut args = vec!["import".to_owned(), kernel.to_string_lossy().into_owned()];
    args.extend(user.map(|user| user.to_string_lossy().into_owned()));
    args.extend([
        "--save-only".into(),
        "--unstable-presymbolicate".into(),
        "--profile-name".into(),
        name.to_owned(),
        "--pid".into(),
        pid.to_string(),
        "-o".into(),
        output.to_string_lossy().into_owned(),
    ]);
    args
}

fn hide(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(crate::CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

fn quoted(program: &Path, args: &[String]) -> String {
    let program = program.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    std::iter::once(program)
        .chain(args.iter().map(|arg| if arg.contains(' ') { format!("\"{arg}\"") } else { arg.clone() }))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run xperf to the end, forwarding its output; its output and whether it
/// succeeded.
fn run_xperf(xperf: &Path, args: &[String], sender: &mpsc::Sender<Event>) -> (bool, String) {
    let _ = sender.send(Event::Line(quoted(xperf, args)));
    let mut command = Command::new(xperf);
    command.args(args).stdin(Stdio::null());
    hide(&mut command);
    match command.output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                let _ = sender.send(Event::Line(line.trim_end().to_owned()));
            }
            // Some of xperf's errors still exit with 0.
            let errors = text.lines().any(|line| line.to_ascii_lowercase().contains(": error:"));
            (output.status.success() && !errors, text)
        }
        Err(err) => (false, format!("xperf: error: {err}")),
    }
}

/// The kernel (and .NET) trace while it runs: stopped when dropped, so no
/// path out of a recording leaves it running.
struct Session<'a> {
    xperf: &'a Path,
    user: bool,
    running: bool,
}

impl Session<'_> {
    fn stop(&mut self, sender: &mpsc::Sender<Event>) -> Result<(), Failure> {
        if !std::mem::replace(&mut self.running, false) {
            return Ok(());
        }
        let (ok, output) = run_xperf(self.xperf, &stop_args(self.user), sender);
        if ok { Ok(()) } else { Err(xperf_failure(&output)) }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if self.running {
            let mut command = Command::new(self.xperf);
            command.args(stop_args(self.user)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            hide(&mut command);
            let _ = command.status();
        }
    }
}

/// Forward a child's output lines into `lines`.
fn pipe_lines(child: &mut Child, lines: &mpsc::Sender<String>) {
    if let Some(out) = child.stdout.take() {
        dove_build::read_lines(out, lines.clone());
    }
    if let Some(err) = child.stderr.take() {
        dove_build::read_lines(err, lines.clone());
    }
}

fn keep(tail: &mut Vec<String>, line: String) {
    if tail.len() == TAIL {
        tail.remove(0);
    }
    tail.push(line);
}

/// Record `target` into `output` (a samply `.json.gz`) with `xperf` and
/// `samply`. Blocking: the recording's thread.
pub(crate) fn record(
    target: &Target,
    xperf: &Path,
    samply: &Path,
    output: &Path,
    sender: &mpsc::Sender<Event>,
    control: &Control,
) -> Result<PathBuf, Failure> {
    let kernel = trace_path(output, "kernel");
    let user_trace = trace_path(output, "user");
    let dotnet = matches!(target, Target::Launch { program, .. } if program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("dotnet")));
    let providers = if dotnet { coreclr_providers() } else { Vec::new() };
    let user = (!providers.is_empty()).then_some((user_trace.as_path(), providers.as_slice()));
    let traces = [kernel.clone(), user_trace.clone()];
    let remove_traces = || {
        for trace in &traces {
            let _ = std::fs::remove_file(trace);
        }
    };

    let (ok, text) = run_xperf(xperf, &start_args(&kernel, user), sender);
    // What was started is stopped, also when only part of it started; but
    // a kernel trace that was already running is someone else's.
    let failure = if !ok {
        Some(xperf_failure(&text))
    } else if !kernel.exists() {
        Some(Failure::NoTrace { old_xperf: None })
    } else {
        None
    };
    let mut session = Session {
        xperf,
        user: user.is_some(),
        running: failure != Some(Failure::KernelLoggerBusy),
    };
    if let Some(failure) = failure {
        // Quietly: when nothing started, xperf's complaint is only noise.
        drop(session);
        remove_traces();
        return Err(failure);
    }
    let _ = sender.send(Event::Recording);

    let (lines_sender, lines) = mpsc::channel::<String>();
    let mut tail = Vec::new();
    let (pid, name) = match target {
        Target::Launch { program, args, cwd } => {
            let mut command = Command::new(program);
            command
                .args(args)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            hide(&mut command);
            let _ = sender.send(Event::Line(quoted(program, args)));
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(err) => {
                    let _ = session.stop(sender);
                    remove_traces();
                    return Err(Failure::Spawn(format!("{}: {err}", program.display())));
                }
            };
            let pid = child.id();
            *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(pid);
            pipe_lines(&mut child, &lines_sender);
            drop(lines_sender);
            let mut stopped_at: Option<Instant> = None;
            loop {
                while let Ok(line) = lines.try_recv() {
                    keep(&mut tail, line.clone());
                    let _ = sender.send(Event::Line(line));
                }
                if control.cancelled.load(Ordering::SeqCst) {
                    dove_build::kill_tree(pid);
                    let _ = child.wait();
                    break;
                }
                if !matches!(child.try_wait(), Ok(None)) {
                    break;
                }
                // Stop sent the program Ctrl+C; one that ignores it is ended.
                if control.stopping.load(Ordering::SeqCst)
                    && stopped_at.get_or_insert_with(Instant::now).elapsed() > STOP_GRACE
                {
                    dove_build::kill_tree(pid);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
            let name = program.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            (pid, name)
        }
        Target::Attach { pid, name } => {
            drop(lines_sender);
            let mut checked = Instant::now();
            loop {
                if control.cancelled.load(Ordering::SeqCst) || control.stopping.load(Ordering::SeqCst) {
                    break;
                }
                if checked.elapsed() > Duration::from_millis(500) {
                    checked = Instant::now();
                    if !sys::is_running(*pid) {
                        let _ = sender.send(Event::Line(format!("{name} (pid {pid}) exited")));
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            (*pid, name.clone())
        }
        Target::GoTest { .. } | Target::GoHttp { .. } => {
            let _ = session.stop(sender);
            remove_traces();
            return Err(Failure::Spawn("samply records programs and processes only".into()));
        }
    };

    let _ = sender.send(Event::Processing);
    let stopped = session.stop(sender);
    if control.cancelled.load(Ordering::SeqCst) {
        remove_traces();
        return Err(Failure::Cancelled);
    }
    stopped.inspect_err(|_| remove_traces())?;
    if !kernel.metadata().is_ok_and(|meta| meta.len() > 0) {
        remove_traces();
        return Err(Failure::NoTrace { old_xperf: None });
    }

    let args = import_args(&kernel, user.map(|(user, _)| user), output, pid, &name);
    let _ = sender.send(Event::Line(quoted(samply, &args)));
    let mut command = Command::new(samply);
    command.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    hide(&mut command);
    let mut child = command.spawn().map_err(|err| {
        remove_traces();
        Failure::Spawn(format!("{}: {err}", samply.display()))
    })?;
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(child.id());
    let (lines_sender, lines) = mpsc::channel::<String>();
    pipe_lines(&mut child, &lines_sender);
    drop(lines_sender);
    for line in lines {
        keep(&mut tail, line.clone());
        let _ = sender.send(Event::Line(line));
    }
    let status = child.wait().ok();
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
    remove_traces();
    if control.cancelled.load(Ordering::SeqCst) {
        return Err(Failure::Cancelled);
    }
    if output.metadata().is_ok_and(|meta| meta.len() > 0) && status.is_some_and(|status| status.success()) {
        Ok(output.to_path_buf())
    } else {
        Err(Failure::Exited {
            code: status.and_then(|status| status.code()),
            tail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn reads_the_version_from_the_banner() {
        let old = "\n    Microsoft (R) Windows (R) Performance Analyzer Version 6.3.9600\n    Performance Analyzer Command Line\n";
        assert_eq!(parse_version(old), Some((6, 3, 9600)));
        let new = "Microsoft (R) Windows (R) Performance Analyzer Version 10.0.26100\nCopyright (c) 2024";
        assert_eq!(parse_version(new), Some((10, 0, 26100)));
        assert_eq!(parse_version("xperf: error: -on: Invalid argument"), None);
        let xperf = |version| Xperf {
            path: PathBuf::from("xperf.exe"),
            version,
        };
        assert!(!xperf(Some((6, 3, 9600))).is_current());
        assert!(xperf(Some((10, 0, 26100))).is_current());
        assert!(!xperf(None).is_current());
    }

    #[test]
    fn traces_sit_beside_the_profile() {
        let output = Path::new(r"C:\p\.dove\profiles\kestrel-exe-1794398299.json.gz");
        assert_eq!(
            trace_path(output, "kernel"),
            Path::new(r"C:\p\.dove\profiles\kestrel-exe-1794398299.kernel.etl")
        );
        assert_eq!(trace_path(output, "user"), Path::new(r"C:\p\.dove\profiles\kestrel-exe-1794398299.user.etl"));
    }

    #[test]
    fn starts_what_samply_records() {
        let args = start_args(Path::new("k.etl"), None);
        assert_eq!(args[..2], ["-SetProfInt", "10000"]);
        assert!(args.windows(2).any(|pair| pair == ["-on", "PROC_THREAD+LOADER+PROFILE+CSWITCH"]));
        assert!(args.windows(2).any(|pair| pair == ["-stackwalk", "PROFILE+CSWITCH"]));
        assert!(args.windows(2).any(|pair| pair == ["-f", "k.etl"]));
        assert!(!args.contains(&"-start".to_owned()));
        assert_eq!(stop_args(false), ["-stop"]);

        let providers = coreclr_providers();
        let args = start_args(Path::new("k.etl"), Some((Path::new("u.etl"), &providers)));
        let start = args.iter().position(|arg| arg == "-start").unwrap();
        assert_eq!(args[start + 1], USER_SESSION);
        assert_eq!(
            args[start + 3],
            "Microsoft-Windows-DotNETRuntime:0x8:4+Microsoft-Windows-DotNETRuntime:0x30:5"
        );
        assert_eq!(stop_args(true), ["-stop", "-stop", USER_SESSION]);
    }

    #[test]
    fn imports_only_the_recorded_process() {
        let args = import_args(Path::new("k.etl"), None, Path::new("p.json.gz"), 42, "kestrel.exe");
        assert_eq!(args[..2], ["import", "k.etl"]);
        assert!(args.windows(2).any(|pair| pair == ["--pid", "42"]));
        assert!(args.windows(2).any(|pair| pair == ["-o", "p.json.gz"]));
        assert!(args.contains(&"--save-only".to_owned()));
        let args = import_args(Path::new("k.etl"), Some(Path::new("u.etl")), Path::new("p.json.gz"), 42, "dotnet.exe");
        assert_eq!(args[..3], ["import", "k.etl", "u.etl"]);
    }

    #[test]
    fn classifies_what_xperf_says() {
        assert_eq!(
            xperf_failure("xperf: error: NT Kernel Logger: Access is denied. (0x5)."),
            Failure::NeedsElevation
        );
        // Unelevated, xperf can't take the profiling privilege.
        assert_eq!(xperf_failure("./xperf: error: -SetProfInt: Unknown (0xd0000061)."), Failure::NeedsElevation);
        assert_eq!(
            xperf_failure("xperf: error: NT Kernel Logger: Cannot create a file when that file already exists. (0xb7)."),
            Failure::KernelLoggerBusy
        );
        assert_eq!(
            xperf_failure(
                "C:\\Program Files (x86)\\Windows Kits\\8.1\\Windows Performance Toolkit\\xperf: error: NT Kernel Logger: Invalid flags. (0x3ec)."
            ),
            Failure::XperfFailed("NT Kernel Logger: Invalid flags. (0x3ec).".into())
        );
        assert_eq!(xperf_failure(""), Failure::XperfFailed("xperf exited without a message".into()));
    }
}

/// The whole recording on this machine, with the samply and xperf dove
/// would use (installed when missing): `cargo test -p dove-profile --
/// --ignored etw_end_to_end`. Elevated, it profiles a busy `cmd.exe` and
/// reads the profile; not elevated, xperf must refuse and say why, and no
/// trace may be left behind.
#[cfg(all(test, windows))]
mod end_to_end {
    use super::*;
    use crate::{record::Control, tools::{self, Tool}};
    use core::prelude::v1::test;
    use std::sync::atomic::AtomicBool;

    #[test]
    #[ignore = "installs samply and xperf, and needs administrator rights to record"]
    fn etw_end_to_end() {
        let install = |tool: Tool| {
            tool.find()
                .unwrap_or_else(|| tools::install(tool, &|_| {}, &AtomicBool::new(false)).expect("installs"))
        };
        let (samply, xperf) = (install(Tool::Samply), install(Tool::Xperf));
        let found = find_xperf().expect("an xperf");
        assert!(found.is_current(), "{found:?}");
        assert_eq!(found.path, xperf);

        let dir = std::env::temp_dir().join(format!("dove-etw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join("busy-1.json.gz");
        let target = Target::Launch {
            program: PathBuf::from(std::env::var_os("ComSpec").unwrap_or("cmd.exe".into())),
            args: vec!["/c".into(), "for /L %i in (1,1,400000) do @rem".into()],
            cwd: dir.clone(),
        };
        let (sender, events) = mpsc::channel();
        let result = record(&target, &xperf, &samply, &output, &sender, &Control::default());
        drop(sender);
        let lines: Vec<String> = events
            .into_iter()
            .filter_map(|event| match event {
                Event::Line(line) => Some(line),
                _ => None,
            })
            .collect();
        let leftovers = ["kernel", "user"].map(|kind| trace_path(&output, kind).exists());
        assert_eq!(leftovers, [false, false], "traces are removed");
        if sys::is_elevated() {
            let path = result.unwrap_or_else(|failure| panic!("{failure:?}\n{}", lines.join("\n")));
            let profile = crate::load(&path).expect("reads the profile");
            assert!(!profile.samples.is_empty(), "samples of cmd.exe");
        } else {
            let failure = result.expect_err("recording needs administrator rights");
            eprintln!("{failure:?}\n{}", lines.join("\n"));
            assert!(
                matches!(failure, Failure::NeedsElevation | Failure::XperfFailed(_)),
                "{failure:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
