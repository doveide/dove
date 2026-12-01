//! Running commands: discovery's (to the end, output collected) and test
//! runs' (streamed through the plan's parser as [`TestEvent`]s on a
//! background thread, stoppable).

use std::{
    io::Read,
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command
}

/// Run `spec` to the end (blocking) and collect what it printed. An error
/// when it could not start.
pub fn output(spec: &Command) -> Result<Output, String> {
    let mut child = command(spec)
        .spawn()
        .map_err(|err| format!("could not start {}: {err}", spec.display()))?;
    // Both pipes drain at once, so a chatty stderr can't block stdout.
    let stderr = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });
    let mut stdout = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_end(&mut stdout);
    }
    let stderr = stderr.and_then(|reader| reader.join().ok()).unwrap_or_default();
    let success = child.wait().is_ok_and(|status| status.success());
    Ok(Output {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        success,
    })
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
            dove_build::kill_tree(pid);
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
    thread::Builder::new()
        .name("dove-tests".into())
        .spawn(move || run(plan, &sender, &thread_control))
        .expect("spawning the test thread");
    RunHandle { events, control }
}

fn run(plan: RunPlan, sender: &Sender<TestEvent>, control: &Control) {
    let started = Instant::now();
    let RunPlan { steps, mut parser } = plan;
    let mut events = Vec::new();
    let mut success = true;
    for (index, step) in steps.iter().enumerate() {
        if control.stopped.load(Ordering::SeqCst) {
            success = false;
            break;
        }
        events.push(TestEvent::Line(format!("$ {}", step.display())));
        parser.step(index, &mut events);
        forward(&mut events, sender);
        match run_step(step, parser.as_mut(), sender, control) {
            Ok(passed) => success &= passed,
            Err(err) => {
                let _ = sender.send_blocking(TestEvent::Line(format!("error: could not start {}: {err}", step.display())));
                success = false;
                break;
            }
        }
    }
    parser.finish(&mut events);
    forward(&mut events, sender);
    let _ = sender.send_blocking(TestEvent::Done {
        success: success && !control.stopped.load(Ordering::SeqCst),
        duration: started.elapsed(),
    });
}

fn run_step(
    step: &Command,
    parser: &mut dyn OutputParser,
    sender: &Sender<TestEvent>,
    control: &Control,
) -> std::io::Result<bool> {
    let mut child = command(step).spawn()?;
    *control.pid.lock().unwrap_or_else(|err| err.into_inner()) = Some(child.id());
    if control.stopped.load(Ordering::SeqCst) {
        dove_build::kill_tree(child.id());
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
