//! Running a [`Plan`]: each step as a child process without a console
//! window, stdout and stderr read line by line on their own threads, parsed
//! on a third, and sent out as [`BuildEvent`]s.

use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

use smol::channel::{Receiver, Sender};

use crate::{BuildEvent, Parser, Plan, Step};

/// Lines longer than this are cut (a minified bundle printed whole).
const MAX_LINE: usize = 4096;
/// A JSON message line is kept up to this (see [`read_lines`]).
const MAX_JSON_LINE: usize = 4 * 1024 * 1024;

/// A running build.
pub struct BuildHandle {
    /// Every event of the run, ending with [`BuildEvent::Finished`].
    pub events: Receiver<BuildEvent>,
    control: Arc<Control>,
}

#[derive(Default)]
struct Control {
    stopped: AtomicBool,
    /// The running step's process id.
    pid: Mutex<Option<u32>>,
}

impl BuildHandle {
    /// Stop the run: the running step and every process it started are
    /// killed, and no further step starts. The run still ends with
    /// [`BuildEvent::Finished`] (unsuccessful).
    pub fn stop(&self) {
        self.control.stopped.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.control.pid.lock().unwrap_or_else(|err| err.into_inner()) {
            kill_tree(pid);
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.control.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for BuildHandle {
    /// A build nobody listens to any more is not left running.
    fn drop(&mut self) {
        if !self.events.is_closed() {
            self.stop();
        }
    }
}

/// Start running `plan` on a background thread.
pub fn spawn(plan: Plan) -> BuildHandle {
    let (sender, events) = smol::channel::unbounded();
    let control = Arc::new(Control::default());
    let thread_control = control.clone();
    thread::Builder::new()
        .name("dove-build".into())
        .spawn(move || run(plan, &sender, &thread_control))
        .expect("spawning the build thread");
    BuildHandle { events, control }
}

fn run(plan: Plan, sender: &Sender<BuildEvent>, control: &Control) {
    let started = Instant::now();
    let send = |event| {
        let _ = sender.send_blocking(event);
    };
    send(BuildEvent::Started {
        command: plan.command.clone(),
    });
    let several = plan.steps.len() > 1;
    let mut success = true;
    for step in &plan.steps {
        if control.stopped.load(Ordering::SeqCst) {
            success = false;
            break;
        }
        if several {
            send(BuildEvent::Line(format!("$ {}", step.display)));
        }
        match run_step(step, sender, control) {
            Ok(true) => {}
            Ok(false) => {
                success = false;
                break;
            }
            Err(err) => {
                send(BuildEvent::Line(format!("error: could not start {}: {err}", step.display)));
                success = false;
                break;
            }
        }
    }
    send(BuildEvent::Finished {
        success: success && !control.stopped.load(Ordering::SeqCst),
        duration: started.elapsed(),
    });
}

/// Run one step to the end; whether it succeeded.
fn run_step(step: &Step, sender: &Sender<BuildEvent>, control: &Control) -> std::io::Result<bool> {
    let mut command = Command::new(&step.program);
    command
        .args(&step.args)
        .current_dir(&step.cwd)
        .envs(step.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        // Its own process group, so stopping it reaches the compilers it runs.
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(child.id());
    // Stopped between the check and the spawn: don't let it run.
    if control.stopped.load(Ordering::SeqCst) {
        kill_tree(child.id());
    }

    let (lines, received) = mpsc::channel::<String>();
    let readers = [
        child.stdout.take().map(|out| read_lines(out, lines.clone())),
        child.stderr.take().map(|err| read_lines(err, lines.clone())),
    ];
    drop(lines);

    let mut parser = Parser::new(step.tool, &step.cwd);
    let mut events = Vec::new();
    // Ends once both pipes closed (the process and everything it started
    // that held them exited).
    for line in received {
        parser.line(&line, &mut events);
        forward(&mut events, sender);
    }
    parser.finish(&mut events);
    forward(&mut events, sender);
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let status = child.wait();
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
    let stopped = control.stopped.load(Ordering::SeqCst);
    // Windows shows no box for it (dove's error mode), so say it here.
    if !stopped && let Some(why) = status.as_ref().ok().and_then(|status| status.code()).and_then(|code| unloadable(code, cfg!(windows))) {
        let _ = sender.send_blocking(BuildEvent::Line(format!("error: could not start {}: {why}", step.display)));
    }
    Ok(status.is_ok_and(|status| status.success()) && !stopped)
}

fn forward(events: &mut Vec<BuildEvent>, sender: &Sender<BuildEvent>) {
    for event in events.drain(..) {
        let _ = sender.send_blocking(event);
    }
}

/// Why a program that exited with `code` never ran, when the code is the
/// status Windows' loader ends a process with.
fn unloadable(code: i32, windows: bool) -> Option<&'static str> {
    if !windows {
        return None;
    }
    Some(match code as u32 {
        0xC000_0135 => "a DLL it needs was not found (exit status 0xC0000135)",
        0xC000_0139 => "a DLL it needs lacks a function it calls (exit status 0xC0000139)",
        0xC000_0142 => "a DLL it needs failed to initialize (exit status 0xC0000142)",
        0xC000_007B => "it, or a DLL it needs, is not a program for this system (exit status 0xC000007B)",
        _ => return None,
    })
}

/// Read `pipe` a line at a time (`\n` or `\r\n`; a bare `\r` rewrites the
/// line, so only what follows the last one is kept). Cargo's progress bar
/// draws over itself with `\r` between its lines: its last state is sent
/// as a line of its own, ahead of the line it was drawn over.
pub fn read_lines(pipe: impl Read + Send + 'static, lines: mpsc::Sender<String>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buffer = Vec::with_capacity(256);
        loop {
            buffer.clear();
            match reader.read_until(b'\n', &mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(buffer.last(), Some(b'\n' | b'\r')) {
                buffer.pop();
            }
            let start = buffer.iter().rposition(|&b| b == b'\r').map_or(0, |at| at + 1);
            let bar = buffer[..start]
                .split(|&b| b == b'\r')
                .rev()
                .map(String::from_utf8_lossy)
                .find(|segment| is_cargo_progress(segment));
            if let Some(bar) = bar
                && lines.send(bar.trim_end().to_owned()).is_err()
            {
                break;
            }
            let mut line = String::from_utf8_lossy(&buffer[start..]).into_owned();
            // What is left of a bar cleared at the end is no line.
            if start > 0 && line.trim().is_empty() {
                continue;
            }
            // A JSON message (cargo's, `go test -json`) is only read whole:
            // a linker error's carries the whole link command.
            let max = if line.starts_with('{') { MAX_JSON_LINE } else { MAX_LINE };
            if line.len() > max {
                let mut cut = max;
                while !line.is_char_boundary(cut) {
                    cut -= 1;
                }
                line.truncate(cut);
                line.push('…');
            }
            if lines.send(line).is_err() {
                break;
            }
        }
    })
}

/// `    Building [=====>     ] 148/212: dove-git`, coloured or not.
pub(crate) fn is_cargo_progress(segment: &str) -> bool {
    crate::ansi::strip(segment).trim_start().starts_with("Building [")
}

/// Kill process `pid` and every process it started.
pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    #[cfg(unix)]
    {
        // The step leads its own process group (see `run_step`).
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Job, Tool};

    fn shell(script: &str) -> Step {
        let (program, args) = if cfg!(windows) {
            ("cmd", vec!["/C".to_owned(), script.to_owned()])
        } else {
            ("sh", vec!["-c".to_owned(), script.to_owned()])
        };
        Step {
            program: program.into(),
            args,
            cwd: std::env::temp_dir(),
            display: script.to_owned(),
            tool: Tool::CFamily,
            env: Vec::new(),
        }
    }

    fn collect(handle: &BuildHandle) -> Vec<BuildEvent> {
        let mut events = Vec::new();
        while let Ok(event) = handle.events.recv_blocking() {
            let done = matches!(event, BuildEvent::Finished { .. });
            events.push(event);
            if done {
                break;
            }
        }
        events
    }

    #[test]
    fn streams_lines_and_diagnostics() {
        let handle = spawn(Plan {
            job: Job::Build,
            steps: vec![shell("echo [1/2] compiling && echo a.cpp:3:1: warning: unused x [-Wunused]")],
            command: "build".into(),
        });
        let events = collect(&handle);
        assert!(matches!(&events[0], BuildEvent::Started { command } if command == "build"));
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Progress { done: 1, total: Some(2) })));
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Diagnostic(d) if d.line == 3 && d.code.as_deref() == Some("-Wunused"))));
        assert!(matches!(events.last(), Some(BuildEvent::Finished { success: true, .. })));
    }

    #[test]
    fn a_failing_step_stops_the_plan() {
        let handle = spawn(Plan {
            job: Job::Build,
            steps: vec![shell("exit 3"), shell("echo never")],
            command: "build".into(),
        });
        let events = collect(&handle);
        assert!(!events.iter().any(|e| matches!(e, BuildEvent::Line(line) if line == "never")));
        assert!(matches!(events.last(), Some(BuildEvent::Finished { success: false, .. })));
    }

    #[test]
    fn stop_kills_the_step() {
        let script = if cfg!(windows) { "ping -n 30 127.0.0.1" } else { "sleep 30" };
        let handle = spawn(Plan {
            job: Job::Build,
            steps: vec![shell(script)],
            command: "build".into(),
        });
        thread::sleep(Duration::from_millis(300));
        handle.stop();
        let started = Instant::now();
        let events = collect(&handle);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(matches!(events.last(), Some(BuildEvent::Finished { success: false, .. })));
    }

    #[test]
    fn a_missing_program_is_reported() {
        let mut step = shell("");
        step.program = "dove-build-no-such-program".into();
        let handle = spawn(Plan {
            job: Job::Build,
            steps: vec![step],
            command: "x".into(),
        });
        let events = collect(&handle);
        assert!(events.iter().any(|e| matches!(e, BuildEvent::Line(line) if line.starts_with("error: could not start"))));
        assert!(matches!(events.last(), Some(BuildEvent::Finished { success: false, .. })));
    }

    #[test]
    fn a_program_windows_could_not_load_is_named_by_its_exit_status() {
        assert_eq!(unloadable(0xC000_0135_u32 as i32, true), Some("a DLL it needs was not found (exit status 0xC0000135)"));
        assert!(unloadable(0xC000_007B_u32 as i32, true).is_some_and(|why| why.contains("0xC000007B")));
        // An ordinary failure, a crash, and the same number on another system.
        assert_eq!(unloadable(1, true), None);
        assert_eq!(unloadable(0xC000_0005_u32 as i32, true), None);
        assert_eq!(unloadable(0xC000_0135_u32 as i32, false), None);
    }

    #[test]
    fn long_json_lines_are_read_whole_and_text_lines_cut() {
        let json = format!("{{\"message\":\"{}\"}}", "x".repeat(10_000));
        let text = "y".repeat(10_000);
        let (sender, received) = mpsc::channel();
        let input = format!("{json}\n{text}\n");
        read_lines(std::io::Cursor::new(input.into_bytes()), sender).join().unwrap();
        let lines: Vec<String> = received.into_iter().collect();
        assert_eq!(lines[0], json);
        assert_eq!(lines[1].chars().count(), MAX_LINE + 1);
    }

    #[test]
    fn cargo_s_bar_drawn_over_a_line_is_read_as_its_own() {
        let (sender, received) = mpsc::channel();
        let input = concat!(
            "\r    Building [=>   ] 3/10: a\r    Building [==>  ] 4/10: b\r                    \r   Compiling c v0.1.0\n",
            "plain\r rewritten\n",
            "\r    Building [====>] 9/10: d\r                    \r",
        );
        read_lines(std::io::Cursor::new(input.as_bytes().to_vec()), sender).join().unwrap();
        let lines: Vec<String> = received.into_iter().collect();
        assert_eq!(lines, ["    Building [==>  ] 4/10: b", "   Compiling c v0.1.0", " rewritten", "    Building [====>] 9/10: d"]);
    }
}
