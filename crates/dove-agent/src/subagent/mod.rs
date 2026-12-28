//! Subagents (§5): definitions, the `task` spawner and the Flock bus the
//! agents of a run coordinate on (`bus`).

pub(crate) mod bus;
pub mod defs;
pub(crate) mod isolation;
pub mod mailbox_policy;
mod neighbors;
pub(crate) mod policy;
pub mod registry;
pub(crate) mod watch;

use std::{sync::Arc, time::Duration};

use dove_agent_model::Item;

use crate::session::SessionStore;

/// The saved transcript of `agent`, a Flock agent (worker) of the session
/// `session_id`, as the items its own chat shows, each with when it was
/// saved (ms since the epoch): a finished or interrupted one, or one still
/// running (up to its last saved entry). Empty when no such agent ran.
/// Blocking (SQLite).
pub fn worker_transcript(sessions: &Arc<SessionStore>, session_id: &str, agent: &str) -> anyhow::Result<Vec<(Item, i64)>> {
    let info = sessions.open_session(session_id)?;
    let entries = bus::saved_transcript(sessions.clone(), &info.id, agent)?;
    Ok(crate::agent_loop::transcript_items(&entries, &info.cwd))
}

pub use defs::{AgentDef, DEFAULT_AGENT, bundled_definition, discover_agents};
use dove_llm::{AbortSignal, Effort, Json, Usage};
pub use isolation::MergeMode;

/// Given to [`crate::ToolCx`] for `task`. `call` is the `task` call's id:
/// at most [`registry::MAX_CONCURRENCY`] agents of one call run at once.
pub trait SubagentSpawner: Sync {
    /// Run `tasks` in parallel to completion; results in task order.
    fn run_batch(&self, call: &str, context: &str, tasks: Vec<TaskSpec>, abort: &AbortSignal) -> Vec<TaskResult>;

    /// Start `tasks` in the background and return at once; each result
    /// reaches the parent as a bus message when its agent finishes.
    fn spawn_batch(&self, call: &str, context: &str, tasks: Vec<TaskSpec>) -> Vec<Started>;

    /// The agents started for `call`'s items while it streamed, by item:
    /// those whose item (`tasks[index]`) and `context` are what they
    /// started with become the call's; the others are dropped.
    fn adopt(&self, _call: &str, _context: &str, tasks: &[TaskSpec]) -> Vec<Option<Started>> {
        vec![None; tasks.len()]
    }

    /// Why `task` starts none of `tasks`: an agent the run's rules don't
    /// let this one start now (a review the work doesn't call for,
    /// `policy`). `None` starts them.
    fn declined(&self, _tasks: &[TaskSpec]) -> Option<String> {
        None
    }

    /// Active ownership scopes (`(primary, narrow)`) of currently running
    /// non-isolated workers (excluding unadopted early agents of `call`),
    /// so `task` can auto-isolate new tasks whose `owns` overlap them.
    fn active_owns(&self, _call: &str) -> Vec<(Vec<String>, Vec<String>)> {
        Vec::new()
    }
}

/// A background agent `spawn_batch` started (or couldn't).
#[derive(Clone, Debug, PartialEq)]
pub struct Started {
    pub id: String,
    pub agent: String,
    /// The model it runs on, `provider/id`, with `:<effort>` when it thinks.
    pub model: Option<String>,
    /// Why it didn't start.
    pub error: Option<String>,
}

/// One entry of `task`'s `tasks`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskSpec {
    pub name: Option<String>,
    /// Agent definition name; `None` is [`DEFAULT_AGENT`].
    pub agent: Option<String>,
    pub task: String,
    /// A Flock role (`lead`, `worker`, `runner`, `reviewer`) whose model
    /// runs the agent instead of the definition's.
    pub role: Option<String>,
    /// An explicit model selector; beats `role`.
    pub model: Option<String>,
    /// How hard it thinks; beats a `model` selector's suffix, the
    /// definition's `thinking` and the parent's effort.
    pub effort: Option<Effort>,
    /// JSON Schema the `yield` data must match.
    pub output_schema: Option<Json>,
    /// Revive this agent of the session, finished or stopped (its own
    /// transcript continues, with `task` as the new instruction) instead of
    /// starting a fresh one.
    pub resume: Option<String>,
    /// Run in a copy of the project (a git worktree), merged back when it
    /// finishes; a definition's `isolated: true` also asks for it.
    pub isolated: bool,
    /// What an isolated agent's finished changes do; `None` is the
    /// session's `isolation.merge` setting.
    pub merge: Option<MergeMode>,
    /// Project-relative files to auto-pack as compact `<code-graph-ir>`
    /// API outlines into the subagent's Turn-0 prompt (0 LLM tokens).
    pub files: Vec<String>,
    /// Project-relative files/prefixes this agent exclusively owns; overlaps
    /// across siblings automatically promote the overlapping agents to `isolated: true`.
    pub owns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TaskResult {
    pub id: String,
    pub agent: String,
    /// The model it ran on, `provider/id`.
    pub model: Option<String>,
    pub exit_code: i32,
    /// The user stopped it before it finished (`output` says why): not a
    /// failure; its parent may set it going again.
    pub stopped: bool,
    /// Its assignment called for no work (`output` says why).
    pub nothing_to_do: bool,
    /// It, or its model, declined the assignment (`output` says why): not
    /// to be started again unless the user asks.
    pub declined: bool,
    /// Loose ends it left for someone else to pick up.
    pub open: Vec<String>,
    /// Text output (the yielded data rendered, or the last assistant turn).
    pub output: String,
    pub structured_output: Option<Json>,
    /// Ground-truth project-relative paths edited/created/merged by this agent.
    pub files: Vec<String>,
    pub usage: Usage,
    pub duration: Duration,
}
