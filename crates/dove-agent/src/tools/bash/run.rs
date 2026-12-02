//! Runs one command to its end: exit, timeout or abort.

use std::{
    io::Read,
    process::{Child, Command, ExitStatus},
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

use super::{
    decode::Decoder,
    sink::Sink,
    tree::{ProcessTree, Spawned},
};
use crate::tools::ToolCx;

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

pub(crate) enum End {
    Exited(ExitStatus),
    TimedOut {
        /// Output arrived shortly before the deadline.
        flowing: bool,
        /// Since the last output (or the start, with no output at all).
        quiet: Duration,
        any_output: bool,
    },
    Aborted,
}

pub(crate) struct Ran {
    pub end: End,
    pub elapsed: Duration,
    /// Processes the shell left running, stopped when it exited
    /// (`Some(None)`: some, count unknown).
    pub stopped: Option<Option<usize>>,
    /// What the command started in all (Windows only).
    pub spawned: Option<Spawned>,
}

/// Spawns `command` (already prepared with [`super::tree::prepare`]) and
/// feeds its merged output to `sink` and `cx.progress` until it ends.
pub(crate) fn execute(mut command: Command, limit: Option<Duration>, cx: &ToolCx, sink: &mut Sink, program: &str) -> Result<Ran, String> {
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
    let mut output = Output { rx, decoders: [Decoder::default(), Decoder::default()], open: true, last: None };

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
    };
    let elapsed = started.elapsed();
    let spawned = tree.spawned();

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
    Ok(Ran { end, elapsed, stopped, spawned })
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
