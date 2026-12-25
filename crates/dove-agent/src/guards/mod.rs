//! Guards (`guards-design.md`).
//!
//! A guard is a trigger, a response ladder and a message, scoped by tool,
//! path, model, role and flow node:
//!
//! - **pattern** guards match what the agent writes (regex or ast-grep, over
//!   prose, thinking and tool arguments as they stream; for `edit`/`write`,
//!   only what the call introduces);
//! - **behaviour** guards watch what it does (loops, the same failure,
//!   edits that go back and forth, no progress, spend spikes, weakened
//!   tests, edits out of scope);
//! - **judge** guards ask a light model about a candidate call once the
//!   cheap filters pass.
//!
//! The ladder: nudge (the correction rides on the tool result), rewind (the
//! stream is cut before the tool runs and the step retried with the
//! correction appended), pause (the user decides: Continue / Change
//! approach / Stop). A guard that trips again in the same turn climbs.
//!
//! Sources: the built-in packs ([`packs`]), `.dove/guards/*.md` (project),
//! `agent_dir/guards/*.md` (personal) and a Flock flow's guards. This
//! module is the library the UI uses
//! ([`catalog`], [`test`], [`stats`], …); [`engine`] runs them in a session.
//!
//! [`backtest`] replays a guard over saved chats ([`replay`]) without
//! calling a model; [`learn`] drafts guards from the user's corrections.

pub(crate) mod ast;
pub mod backtest;
pub(crate) mod behaviour;
pub(crate) mod engine;
pub(crate) mod judge;
pub mod learn;
#[cfg(test)]
mod learn_tests;
mod load;
pub(crate) mod matcher;
pub mod packs;
pub mod replay;
mod spec;
mod stats;
mod stream_args;
pub(crate) mod team;
#[cfg(test)]
mod tests;

use std::{ops::Range, path::PathBuf, sync::Arc};

pub use dove_agent_model::{GuardId, GuardPauseMode, GuardProblem, GuardStats, GuardStream};
pub(crate) use load::stamp as load_stamp;
pub use load::{
    Catalog, DEFAULT_PAUSE_TIMEOUT_SECS, Pack, catalog, delete_guard, flow_guards, personal_dir, project_dirs, save_guard, set_enabled,
    set_guards_enabled, set_learning, set_pack_enabled, set_pause_mode, set_pause_timeout_secs, set_team_ask_first, team_ask_first,
};
pub use spec::{Guard, InterruptMode, Repeat, guard_file_text, parse_guard};
pub use stats::{is_false_alarm, mark_backtest_hit, mark_false_alarm, stats};

/// What the live test of the guard editor checks a guard against.
#[derive(Clone, Debug, Default)]
pub struct Sample {
    /// The text: prose, thinking, or the tool call's argument text (for
    /// `edit`/`write`, the content it introduces).
    pub text: String,
    pub stream: Option<GuardStream>,
    /// The tool whose arguments `text` is (`stream` tool).
    pub tool: Option<String>,
    /// The file the call names.
    pub path: Option<PathBuf>,
    /// `provider/id`.
    pub model: Option<String>,
    /// The agent (`main`, `worker`, a definition's name).
    pub role: Option<String>,
    /// The flow node.
    pub node: Option<String>,
}

/// One condition's match in a [`Sample`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TestMatch {
    /// The regex, or the ast-grep pattern.
    pub condition: String,
    /// Byte range in [`Sample::text`].
    pub span: Range<usize>,
    pub excerpt: String,
}

/// What [`test`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TestOutcome {
    /// Why the guard doesn't apply to the sample at all (its scope, path,
    /// model, role or node), else `None`.
    pub not_applicable: Option<String>,
    pub matches: Vec<TestMatch>,
    /// Conditions that don't compile, with why.
    pub errors: Vec<String>,
}

/// Whether `guard` would fire on `sample`: its gates, then every condition.
/// Behaviour and judge guards only report their gates (they need a session).
pub fn test(guard: &Guard, sample: &Sample) -> TestOutcome {
    matcher::test(guard, sample)
}

/// The guard a firing came from, by id, across `catalog` (for the chips).
pub fn find<'a>(catalog: &'a Catalog, id: &str) -> Option<&'a Guard> {
    catalog.guards.iter().find(|guard| &*guard.id == id)
}

/// The id of a built-in guard: `<pack>/<name>`.
pub(crate) fn builtin_id(pack: &str, name: &str) -> GuardId {
    Arc::from(format!("{pack}/{name}"))
}
