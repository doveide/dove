//! What the `debug` tool drives: a debug session's lifecycle, its control
//! (resume, pause, steps), breakpoints, exception filters and program
//! output. The tool reads threads, stacks, scopes and variables straight
//! from the [`Session`] it is given.
//!
//! Two backends: [`super::standalone::Standalone`] owns its session (the
//! `flock` CLI), and dove's own drives the debugger the user sees in the
//! Debug panel.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dove_dap::{Session, protocol::ExceptionBreakpointsFilter, session::Granularity};

/// What to debug.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// What the project debugs by default: the first `.dove/launch.json`
    /// (or `.vscode/launch.json`) configuration; in dove, else what Run
    /// runs (built first).
    Default,
    /// A `launch.json` configuration, by name.
    Config(String),
    Program {
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        stop_on_entry: bool,
    },
    /// A running process.
    Attach(u32),
}

/// Where the session is.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// No session yet.
    Idle,
    /// On its way: what it does ("building", "starting").
    Starting(String),
    /// Its adapter isn't installed: what to do about it.
    NeedsAdapter(String),
    Running,
    Paused {
        thread: Option<i64>,
        /// `breakpoint`, `step`, `exception`, `pause`, `entry`.
        reason: String,
        /// The adapter's description or exception text.
        text: Option<String>,
    },
    /// The last session ended: why (or how the program exited).
    Ended(String),
}

/// The session's state at one moment.
#[derive(Clone)]
pub struct Snapshot {
    pub state: State,
    /// Counts stops over the backend's life: a stop after another has a
    /// higher count.
    pub stops: u64,
    pub session: Option<Arc<Session>>,
}

/// A breakpoint as set, and what the adapter made of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Breakpoint {
    pub path: PathBuf,
    /// 1-based.
    pub line: u32,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
    pub log_message: Option<String>,
    pub enabled: bool,
    /// `None` until a session set it.
    pub verified: Option<bool>,
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Over,
    In,
    Out,
}

pub trait DebugBackend: Send + Sync {
    /// Start debugging `target` (ending the session that runs). Returns
    /// once the start is under way or failed; the snapshot says the rest.
    fn start(&self, target: Target, cwd: &Path) -> Result<(), String>;

    fn snapshot(&self) -> Snapshot;

    /// Block until anything may have changed, at most `timeout`.
    fn wait(&self, timeout: Duration);

    /// Resume the program (every thread).
    fn resume(&self) -> Result<(), String>;

    fn pause(&self) -> Result<(), String>;

    /// Step `thread` (the stopped one when `None`).
    fn step(&self, step: Step, thread: Option<i64>, granularity: Granularity) -> Result<(), String>;

    fn breakpoints(&self) -> Vec<Breakpoint>;

    /// Add the breakpoint, replacing the one on its line.
    fn set_breakpoint(&self, breakpoint: Breakpoint) -> Result<(), String>;

    /// Remove the breakpoints of `path` (on `line` only, when given), or
    /// every breakpoint when `path` is `None`. Returns how many.
    fn clear_breakpoints(&self, path: Option<&Path>, line: Option<u32>) -> usize;

    /// The adapter's exception filters and whether each is on (empty
    /// before the first session: the adapter names them).
    fn exception_filters(&self) -> Vec<(ExceptionBreakpointsFilter, bool)>;

    /// Turn on exactly `filters`.
    fn set_exception_filters(&self, filters: &[String]) -> Result<(), String>;

    /// Program and debugger output from line `from` (counted over the
    /// backend's life), and the count after the last line.
    fn output(&self, from: u64) -> (Vec<String>, u64);

    /// Show `frame` (an index into `thread`'s stack) where the user looks;
    /// after an evaluation, its values again.
    fn show(&self, _thread: i64, _frame: usize) {}

    /// Call `item_id` of agent `agent` (`None`: the session's own) is about
    /// to run `op`: whose the session is, for the debugger to show. `Err`
    /// refuses the op (the user took the session over).
    fn drive(&self, _op: &str, _item_id: &str, _agent: Option<&str>) -> Result<(), String> {
        Ok(())
    }

    /// End the session (killing what it launched).
    fn stop(&self);
}
