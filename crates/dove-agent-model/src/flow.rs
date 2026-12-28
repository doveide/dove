//! Flock flows in the session model: which flow a session runs
//! ([`FlowChoice`]), what fires a run ([`TriggerPayload`]), and the run's
//! live state for the UI ([`FlowEvent`]). The flow itself is `dove_flow`'s;
//! here it travels as its file's JSON, so this crate stays free of it.

use std::{path::PathBuf, sync::Arc};

use serde::Serialize;

/// A node's path in the flow: its id, or `swarm-node/inner-node` inside a swarm.
pub type NodePath = Arc<str>;
/// One firing of a trigger through the graph (a uuid v7).
pub type RunId = Arc<str>;

/// The flow a session runs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum FlowChoice {
    /// No flow: one solo agent with the task's selected model and full local
    /// tools (no delegation, bus tools, or automatic review).
    Off,
    /// The built-in "Flock (default)": today's Flock.
    Builtin,
    /// A saved flow of the user's, by id.
    Saved(Arc<str>),
    /// A `.dove-flow` file (`flock --flow path`).
    File(PathBuf),
    /// The editor's Test run of a saved flow: Report to you shows what each
    /// MCP destination would post ("Would post to Slack #eng-builds: …")
    /// unless `post` (the user opted in). `file`: the flow as the editor
    /// shows it (a project's file, or a change not kept yet), read instead
    /// of the saved one.
    TestRun { flow: Arc<str>, post: bool, file: Option<PathBuf> },
}

/// Why a session runs its flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum ChosenBy {
    /// The chat's flow chip.
    Chat,
    /// The project's mapping.
    Project,
    /// The flow for other projects.
    Default,
    /// Nothing chosen: the built-in.
    Builtin,
}

/// What a non-prompt trigger hands its run (`Command::Fire`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TriggerPayload {
    /// The work, as the trigger's `task` output carries it (a PR comment and
    /// its thread, the saved files, the schedule's time).
    pub text: String,
    pub files: Vec<PathBuf>,
    /// Structured details (`{"pr": 12, "comment": …}`).
    pub data: Option<serde_json::Value>,
}

/// Runtime → UI: a flow run's live state (`Event::Flow`). A run's events come
/// between its `RunStarted` and `RunFinished`; a copy's `Copy` comes before
/// that copy's `Event::Worker` traffic. A resumed chat's last run comes back
/// without a `RunStarted`: its `Node` states, then its `RunFinished` when it
/// had finished.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum FlowEvent {
    /// The flow the session runs: at start, after `SetFlow`, on resume. `file`
    /// is its `.dove-flow` JSON as it runs, so the live view never draws a
    /// newer edit than what runs.
    Loaded {
        flow: Arc<str>,
        name: String,
        rev: u32,
        chosen_by: ChosenBy,
        file: Arc<str>,
    },
    RunStarted {
        run: RunId,
        trigger: NodePath,
        at: i64,
        budget_usd: Option<f64>,
    },
    Node {
        run: RunId,
        node: NodePath,
        state: NodeState,
        detail: Option<String>,
    },
    /// A copy of an agent node: binds a `Subagent` (its id) to its node.
    Copy {
        run: RunId,
        node: NodePath,
        agent: Arc<str>,
        state: NodeState,
    },
    /// "9 of 12 done" on a swarm or a many-copy node.
    Progress {
        run: RunId,
        node: NodePath,
        done: u32,
        total: u32,
    },
    /// Something travelled a wire (`scope/wire`): a token, a result ("findings · 3 docs"),
    /// a message between agents that can talk.
    Wire {
        run: RunId,
        wire: Arc<str>,
        pulse: Pulse,
        label: String,
    },
    Spend {
        run: RunId,
        node: Option<NodePath>,
        node_usd: f64,
        total_usd: f64,
    },
    /// The run's budget: `Warning` at 80 %; `Paused` once spent — every agent
    /// waits before its next request until the user raises the limit
    /// (`Command::SetRunBudget`, or an option of the approval it raises) or stops.
    Budget {
        run: RunId,
        total_usd: f64,
        limit_usd: f64,
        state: BudgetState,
    },
    /// A Report to you destination was delivered (or previewed in a test run).
    Reported {
        run: RunId,
        destination: String,
        ok: bool,
        preview: bool,
        detail: String,
    },
    /// `files`: what the run changed in the project, measured from where it
    /// began, across resumes (the built-in flow's, in a repository).
    RunFinished {
        run: RunId,
        outcome: RunOutcome,
        cost_usd: f64,
        duration_ms: u64,
        files: Option<usize>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum NodeState {
    Idle,
    Queued,
    Running,
    /// Waiting on other nodes ("1 of 2 arrived").
    Waiting,
    /// An approval, an Ask me first, a paused budget.
    NeedsYou,
    Done,
    Failed(Arc<str>),
    /// Not reached in this run (the branch went the other way).
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Pulse {
    Token,
    Result,
    Message,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum BudgetState {
    Ok,
    Warning,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum RunOutcome {
    Success,
    Failure(Arc<str>),
    Stopped,
}
