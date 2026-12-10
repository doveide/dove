//! Running commands: discovery's (to the end, output collected) and test
//! runs' (streamed through the plan's parser as [`TestEvent`]s on a
//! background thread, stoppable).

use std::{
    io::{BufRead as _, BufReader, Read},
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

use smol::channel::{Receiver, Sender};

use crate::{
    model::TestEvent,
    runner::{Command, OutputParser, RunPlan},
};

/// What a command printed.
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
}

fn command(spec: &Command) -> std::process::Command {
    let mut command = std::process::Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    dove_os::spawn::own_group(dove_os::spawn::quiet(&mut command));
    command
}

/// Run `spec` to the end (blocking) and collect what it printed. An error
/// when it could not start.
pub fn output(spec: &Command) -> Result<Output, String> {
    output_lines(spec, &mut |_| {}, &|_| {})
}

/// [`output`], handing each line of stdout to `on_line` and each line of
/// stderr to `on_error_line` as they are printed (discovery counts what
/// cargo built, and shows cargo's status lines, while it builds).
pub fn output_lines(spec: &Command, on_line: &mut dyn FnMut(&str), on_error_line: &(dyn Fn(&str) + Sync)) -> Result<Output, String> {
    let mut child = command(spec).spawn().map_err(|err| format!("could not start {}: {err}", spec.display()))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout, stderr) = thread::scope(|scope| {
        // Both pipes drain at once, so a chatty stderr can't block stdout.
        let stderr = stderr_pipe.map(|pipe| scope.spawn(move || read_lines(pipe, on_error_line)));
        let stdout = stdout_pipe.map(|pipe| read_lines(pipe, on_line)).unwrap_or_default();
        (stdout, stderr.and_then(|reader| reader.join().ok()).unwrap_or_default())
    });
    let success = child.wait().is_ok_and(|status| status.success());
    Ok(Output { stdout: String::from_utf8_lossy(&stdout).into_owned(), stderr: String::from_utf8_lossy(&stderr).into_owned(), success })
}

/// Everything `pipe` gives until it closes, each line handed to `on_line`
/// (without its line break) as it comes. A bare `\r` draws over the line
/// (cargo's progress bar does): only what follows the last one is the
/// line, and a bar drawn before it goes first, as a line of its own.
fn read_lines(pipe: impl Read, mut on_line: impl FnMut(&str)) -> Vec<u8> {
    let mut reader = BufReader::new(pipe);
    let mut all = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end();
        let Some((drawn, kept)) = text.rsplit_once('\r') else {
            on_line(text);
            all.append(&mut line);
            continue;
        };
        if let Some(bar) = drawn.rsplit('\r').find(|segment| dove_build::cargo_progress_bar(segment).is_some()) {
            on_line(bar.trim_end());
        }
        // What is left of a bar cleared at the end is no line.
        if !kept.trim().is_empty() {
            on_line(kept);
            all.extend_from_slice(kept.as_bytes());
            all.push(b'\n');
        }
        line.clear();
    }
    all
}

/// A running test command.
pub struct RunHandle {
    /// Every event of the run, ending with [`TestEvent::Done`].
    pub events: Receiver<TestEvent>,
    control: Arc<Control>,
}

#[derive(Default)]
struct Control {
    stopped: AtomicBool,
    pid: Mutex<Option<u32>>,
}

impl RunHandle {
    /// Stop the run: the running step and everything it started are killed
    /// and no further step starts. The run still ends with
    /// [`TestEvent::Done`] (unsuccessful).
    pub fn stop(&self) {
        self.control.stopped.store(true, Ordering::SeqCst);
        if let Some(pid) = *self.control.pid.lock().unwrap_or_else(|err| err.into_inner()) {
            dove_os::process::kill_tree(pid);
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.control.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for RunHandle {
    fn drop(&mut self) {
        if !self.events.is_closed() {
            self.stop();
        }
    }
}

/// Start running `plan` on a background thread.
pub fn spawn(plan: RunPlan) -> RunHandle {
    let (sender, events) = smol::channel::unbounded();
    let control = Arc::new(Control::default());
    let thread_control = control.clone();
    thread::Builder::new().name("dove-tests".into()).spawn(move || run(plan, &sender, &thread_control)).expect("spawning the test thread");
    RunHandle { events, control }
}

fn run(plan: RunPlan, sender: &Sender<TestEvent>, control: &Control) {
    let started = Instant::now();
    let RunPlan { steps, builds, mut parser } = plan;
    let mut events = Vec::new();
    let mut success = true;
    let mut build_failed = false;
    for (index, step) in steps.iter().enumerate() {
        if control.stopped.load(Ordering::SeqCst) {
            success = false;
            break;
        }
        events.push(TestEvent::Line(format!("$ {}", step.display())));
        parser.step(index, &mut events);
        forward(&mut events, sender);
        match run_step(step, parser.as_mut(), sender, control) {
            Ok(passed) => {
                success &= passed;
                if !passed && index < builds && !control.stopped.load(Ordering::SeqCst) {
                    build_failed = true;
                    break;
                }
            }
            Err(err) => {
                let _ = sender.send_blocking(TestEvent::Line(format!("error: could not start {}: {err}", step.display())));
                success = false;
                break;
            }
        }
    }
    parser.finish(&mut events);
    if build_failed {
        events.push(TestEvent::Line("error: the build failed, so the tests didn't run".into()));
        events.push(TestEvent::BuildFailed);
    }
    forward(&mut events, sender);
    let _ =
        sender.send_blocking(TestEvent::Done { success: success && !control.stopped.load(Ordering::SeqCst), duration: started.elapsed() });
}

fn run_step(step: &Command, parser: &mut dyn OutputParser, sender: &Sender<TestEvent>, control: &Control) -> std::io::Result<bool> {
    let mut child = command(step).spawn()?;
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(child.id());
    if control.stopped.load(Ordering::SeqCst) {
        dove_os::process::kill_tree(child.id());
    }
    let (lines, received) = mpsc::channel::<String>();
    let readers = [
        child.stdout.take().map(|out| dove_build::read_lines(out, lines.clone())),
        child.stderr.take().map(|err| dove_build::read_lines(err, lines.clone())),
    ];
    drop(lines);
    let mut events = Vec::new();
    for line in received {
        parser.line(&line, &mut events);
        forward(&mut events, sender);
    }
    for reader in readers.into_iter().flatten() {
        let _ = reader.join();
    }
    let status = wait(&mut child);
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = None;
    Ok(status && !control.stopped.load(Ordering::SeqCst))
}

fn forward(events: &mut Vec<TestEvent>, sender: &Sender<TestEvent>) {
    for event in events.drain(..) {
        let _ = sender.send_blocking(event);
    }
}

fn wait(child: &mut Child) -> bool {
    child.wait().is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::{read_lines, spawn};
    use crate::{Command, OutputParser, RunPlan, TestEvent};

    struct Echo;

    impl OutputParser for Echo {
        fn line(&mut self, line: &str, out: &mut Vec<TestEvent>) {
            out.push(TestEvent::Line(line.to_owned()));
        }

        fn finish(&mut self, _out: &mut Vec<TestEvent>) {}
    }

    fn events(builds: usize) -> Vec<TestEvent> {
        let git = |arg: &str| Command::new("git", std::env::temp_dir()).arg(arg);
        let plan = RunPlan { steps: vec![git("--no-such-option"), git("--version")], builds, parser: Box::new(Echo) };
        let handle = spawn(plan);
        std::iter::from_fn(|| handle.events.recv_blocking().ok()).collect()
    }

    #[test]
    fn a_failed_build_step_stops_the_run() {
        let ran =
            |events: &[TestEvent]| events.iter().any(|event| matches!(event, TestEvent::Line(line) if line.starts_with("git version")));
        let built = |events: &[TestEvent]| !events.iter().any(|event| matches!(event, TestEvent::BuildFailed));
        let gated = events(1);
        assert!(!ran(&gated) && !built(&gated));
        assert!(matches!(gated.last(), Some(TestEvent::Done { success: false, .. })));
        // A step that isn't a build failing (its tests did) lets the next one run.
        let ungated = events(0);
        assert!(ran(&ungated) && built(&ungated));
    }

    #[test]
    fn a_bar_drawn_over_a_line_comes_ahead_of_it_and_stays_out_of_the_output() {
        let pipe = "\r    Building [=>  ] 1/4: dove-git\r                \r   Compiling dove v0.1.0\r\nplain\n";
        let mut lines = Vec::new();
        let all = read_lines(pipe.as_bytes(), |line| lines.push(line.to_owned()));
        assert_eq!(lines, ["    Building [=>  ] 1/4: dove-git", "   Compiling dove v0.1.0", "plain"]);
        assert_eq!(String::from_utf8(all).unwrap(), "   Compiling dove v0.1.0\nplain\n");
    }
}
