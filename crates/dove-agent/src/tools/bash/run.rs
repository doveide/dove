//! Runs one command to its end: exit, timeout, abort, or the moment it
//! stops for a person.

use std::{
    io::Read,
    process::{Child, Command, ExitStatus},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use dove_os::process::{ProcessTree, Spawned};

use super::{decode::Decoder, sink::Sink};
use crate::tools::{
    ToolCx,
    service::Running,
    waiting::{Limits, Lookout, WaitReason},
};

/// How often the loop checks the deadline, the abort signal and the shell.
const POLL: Duration = Duration::from_millis(20);
/// Output still arriving after the shell exited is collected this long
/// before whatever it left behind is stopped.
const EXIT_GRACE: Duration = Duration::from_millis(250);
/// After the tree is killed, the pipes get this long to close (a process
/// outside the tree can hold them open forever).
const DRAIN: Duration = Duration::from_millis(750);
/// Output this recent at a timeout means the command was still working.
const FLOWING: Duration = Duration::from_secs(3);
const CHUNK: usize = 16 * 1024;
/// How much of the end of the output is kept at hand, to read the last
/// line of a command gone quiet.
const RECENT: usize = 1024;

pub(crate) enum End {
    Exited(ExitStatus),
    TimedOut {
        /// Output arrived shortly before the deadline.
        flowing: bool,
        /// Since the last output (or the start, with no output at all).
        quiet: Duration,
        any_output: bool,
    },
    /// It stopped for a person. It was stopped for good, unless it runs
    /// on ([`Ran::live`]).
    Waiting(WaitReason),
    Aborted,
}

/// How a command is watched for a stop for a person, where somebody can
/// take it over when it does (a session's `bash`, for an agent that has
/// `service`).
#[derive(Clone, Copy)]
pub(crate) struct Watch {
    pub limits: Limits,
    /// A plain stall ends the call too. Not when the call named its own
    /// timeout: its caller said how long to wait.
    pub stall: bool,
}

pub(crate) struct Ran {
    pub end: End,
    pub elapsed: Duration,
    /// Processes the shell left running, stopped when it exited
    /// (`Some(None)`: some, count unknown).
    pub stopped: Option<Option<usize>>,
    /// What the command started in all (Windows only).
    pub spawned: Option<Spawned>,
    /// The command itself, when it was left running ([`End::Waiting`]).
    pub live: Option<Running>,
}

/// Spawns `command` (already prepared with [`ProcessTree::prepare`]) and
/// feeds its merged output to `sink` and `cx.progress` until it ends.
///
/// Without `watch` that is its exit, `limit`, an abort or a dialog it puts
/// up (Windows) and leaves up over an idle program for ten seconds, which
/// nobody can answer once the call is over: the command is stopped. With
/// it, a command found waiting for an answer nobody can give (its stdin
/// is closed) is stopped; one that only looks that way, looks stalled or
/// shows a dialog is left running and handed back ([`Ran::live`]).
pub(crate) fn execute(
    mut command: Command,
    limit: Option<Duration>,
    cx: &ToolCx,
    sink: &mut Sink,
    program: &str,
    watch: Option<Watch>,
) -> Result<Ran, String> {
    let mut child = command.spawn().map_err(|error| format!("Could not start {program}: {error}"))?;
    let tree = match ProcessTree::adopt(&child) {
        Ok(tree) => tree,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Could not set up the command's process tree, so it was stopped: {error}"));
        }
    };
    let started = Instant::now();
    let rx = read_pipes(&mut child);
    let mut output = Output { rx, decoders: [Decoder::default(), Decoder::default()], open: true, last: None, recent: String::new() };
    // A dialog is looked for wherever the command runs; a question or a
    // silence ends the call only where somebody can take the command over
    // (`watch`).
    let keep = watch.is_some();
    let stall = watch.is_some_and(|watch| watch.stall);
    let lookout = Lookout::new(watch.map_or_else(Limits::default, |watch| watch.limits));
    // Stopping is surer than keeping: a dialog has to stand for a while
    // over an idle program first, so one the program closes itself goes.
    let mut lookout = if keep { lookout } else { lookout.stopping() };
    // Whether a silence may still end the wait: not once one was found
    // and let pass.
    let mut guessing = keep;
    let mut kept = false;

    let end = loop {
        output.wait(POLL, cx, sink);
        if cx.abort.is_aborted() {
            tree.kill();
            break End::Aborted;
        }
        if let Some(limit) = limit
            && started.elapsed() >= limit
        {
            tree.kill();
            let quiet = output.last.map_or(started.elapsed(), |last| last.elapsed());
            break End::TimedOut { flowing: output.last.is_some() && quiet < FLOWING, quiet, any_output: output.last.is_some() };
        }
        match child.try_wait() {
            Ok(Some(status)) => break End::Exited(status),
            Ok(None) => {}
            Err(_) => {
                tree.kill();
                break End::Aborted;
            }
        }
        // A dialog first, on its own clock: it counts whatever the command
        // prints. Nobody can press its button once this call is over: the
        // command goes on as a service where there is one, else it is
        // stopped, like a question nobody can answer.
        let quiet = output.last.map_or(started.elapsed(), |last| last.elapsed());
        if let Some(reason) = lookout.dialog(&tree, quiet, limit.map(|limit| started + limit)) {
            reason.said();
            if keep {
                kept = true;
            } else {
                tree.kill();
            }
            break End::Waiting(reason);
        }
        if guessing
            && lookout.due(quiet)
            && let Some(reason) = lookout.look(&tree, None, quiet, &dove_build::ansi::strip(&output.recent))
        {
            match reason {
                WaitReason::Prompt { reading: true, .. } if keep => {
                    tree.kill();
                    break End::Waiting(reason);
                }
                WaitReason::Stalled { .. } if !stall => {}
                _ if keep => {
                    kept = true;
                    break End::Waiting(reason);
                }
                _ => guessing = false,
            }
        }
    };
    let elapsed = started.elapsed();
    let spawned = tree.spawned();
    if kept {
        output.finish(cx, sink);
        let live = Running { child, tree, started, output: output.rx };
        return Ok(Ran { end, elapsed, stopped: None, spawned, live: Some(live) });
    }

    let mut stopped = None;
    if matches!(end, End::Exited(_)) {
        let settle = Instant::now() + EXIT_GRACE;
        output.drain(EXIT_GRACE, cx, sink);
        // A process on its way out (Git Bash ends a subshell just after the
        // shell) isn't left behind: the tree gets the same grace to empty.
        let mut count = tree.live_count();
        while count != Some(0) && Instant::now() < settle {
            thread::sleep(POLL);
            count = tree.live_count();
        }
        stopped = match count {
            Some(0) => None,
            count => Some(count),
        };
        tree.kill();
    }
    output.drain(DRAIN, cx, sink);
    output.finish(cx, sink);
    reap(&mut child);
    Ok(Ran { end, elapsed, stopped, spawned, live: None })
}

/// One reader thread per pipe; chunks arrive tagged with the pipe's index,
/// in arrival order.
fn read_pipes(child: &mut Child) -> Receiver<(usize, Vec<u8>)> {
    let (tx, rx) = mpsc::channel();
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
        child.stderr.take().map(|pipe| Box::new(pipe) as Box<dyn Read + Send>),
    ];
    for (index, pipe) in pipes.into_iter().enumerate() {
        let Some(mut pipe) = pipe else { continue };
        let tx = tx.clone();
        let _ = thread::Builder::new().name("dove-bash-pipe".into()).spawn(move || {
            let mut buffer = vec![0u8; CHUNK];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if tx.send((index, buffer[..read].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }
    rx
}

struct Output {
    rx: Receiver<(usize, Vec<u8>)>,
    decoders: [Decoder; 2],
    /// Some pipe is still open.
    open: bool,
    /// When output last arrived.
    last: Option<Instant>,
    /// The end of the output, about [`RECENT`] bytes of it.
    recent: String,
}

impl Output {
    /// Takes what arrives within `timeout` (everything already queued, at
    /// least).
    fn wait(&mut self, timeout: Duration, cx: &ToolCx, sink: &mut Sink) {
        if !self.open {
            thread::sleep(timeout);
            return;
        }
        match self.rx.recv_timeout(timeout) {
            Ok((index, bytes)) => {
                self.deliver(index, &bytes, cx, sink);
                while let Ok((index, bytes)) = self.rx.try_recv() {
                    self.deliver(index, &bytes, cx, sink);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => self.open = false,
        }
    }

    /// Takes output until the pipes close or `limit` passes.
    fn drain(&mut self, limit: Duration, cx: &ToolCx, sink: &mut Sink) {
        let until = Instant::now() + limit;
        while self.open {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match self.rx.recv_timeout(left) {
                Ok((index, bytes)) => self.deliver(index, &bytes, cx, sink),
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => self.open = false,
            }
        }
    }

    fn deliver(&mut self, index: usize, bytes: &[u8], cx: &ToolCx, sink: &mut Sink) {
        self.last = Some(Instant::now());
        let text = self.decoders[index].push(bytes);
        self.recent.push_str(&text);
        if self.recent.len() > 2 * RECENT {
            let mut cut = self.recent.len() - RECENT;
            while !self.recent.is_char_boundary(cut) {
                cut += 1;
            }
            self.recent.drain(..cut);
        }
        emit(&text, cx, sink);
    }

    fn finish(&mut self, cx: &ToolCx, sink: &mut Sink) {
        for decoder in &mut self.decoders {
            let text = decoder.finish();
            emit(&text, cx, sink);
        }
    }
}

fn emit(text: &str, cx: &ToolCx, sink: &mut Sink) {
    if !text.is_empty() {
        (cx.progress)(text);
        sink.push(text);
    }
}

/// Collects the killed shell's exit, without hanging on it.
fn reap(child: &mut Child) {
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(POLL);
    }
    let _ = child.kill();
}
