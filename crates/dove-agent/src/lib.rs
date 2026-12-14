//! dove's own coding agent runtime (`Backend::Native`), built on
//! [`dove_llm`], speaking [`dove_agent_model`] directly.
//!
//! - [`runtime`]: [`start`] a session thread from [`RuntimeDeps`] (slice 5).
//! - [`agent_loop`]: the turn engine, queues, abort, retries (slice 5).
//! - [`approval`]: tiers, modes and session grants (slice 5).
//! - [`tools`]: the builtin tools and the [`Tool`] contract (slice 3).
//! - [`session`]: the SQLite [`SessionStore`], context, compaction, titles (slice 4).
//! - [`prompt`]: the system prompt, context files, skills (slice 4).
//! - [`subagent`]: agent definitions and the `task` spawner (slice 5).
//! - [`roles`]: model selectors and Flock's roles, derived when unassigned.
//! - [`mcp`]: MCP configs and the [`McpHub`] (slice 6).
//! - `flow`: Flock flows compiled onto all of the above, and their runs.

pub mod agent_loop;
pub mod approval;
pub(crate) mod flow;
pub mod guards;
mod hold;
pub mod mcp;
pub mod memory;
pub mod permissions;
pub mod privacy;
pub mod prompt;
pub mod roles;
pub mod runtime;
pub mod session;
mod stops;
pub mod subagent;
pub mod team;
pub mod tools;
mod warm_gate;

pub use approval::{ApprovalMode, ApprovalPolicy, Policy};
pub use mcp::{McpAuth, McpChange, McpHub, McpPromptArgument, McpPromptInfo, McpServerConfig, McpStatus, McpTransport, load_mcp_configs};
pub use roles::{
    Defaults, RoleInfo, RoleSource, Routing, assigned_model, load_defaults, load_routing, resolve_roles, save_approval_mode,
    save_compaction, save_computer_heads_up, save_config_value, save_flock_thinking, save_role, save_routing, save_thinking,
};
pub use runtime::{McpPreview, Overrides, RequestPreview, RuntimeDeps, Thinking, preview_request, start};
pub use session::{
    ChatSummary, Entry, EntryBody, EntryId, SearchHit, SessionContext, SessionId, SessionInfo, SessionStore, SideThreadRecord,
};
pub use subagent::policy::{CACHES as CACHE_DIRS, UNTRACKED_MAX};
pub use subagent::{AgentDef, SubagentSpawner, TaskResult, TaskSpec, bundled_definition, discover_agents, worker_transcript};
/// Isolated agents' changes kept for the user (`merge: "review"`, or a
/// conflict): list, merge or discard them; and the unfinished changes of
/// agents that stopped, saved as patches: list or apply them.
pub mod isolation {
    pub use crate::subagent::isolation::{
        HeldMerge, MergeMode, SavedChange, apply_saved, default_merge, discard_held, held_merges, merge_held, saved_changes,
        set_default_merge,
    };
}
pub use tools::bash::classify::{Classification, OutputKind, classify_command, classify_kind};
pub use tools::{
    AskAnswer, AskOption, AskQuestion, Concurrency, EditStore, PlanItem, PlanState, Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier,
    ToolUi, builtin_tools, file_version,
};

/// The environment problems of a Flock flow (C01–C06: models in the catalog
/// and signed in, MCP servers and tools set up), for the editor's chip.
pub fn check_flow(
    flow: &dove_flow::Flow,
    catalog: &dove_llm::Catalog,
    creds: &dyn dove_llm::CredentialSource,
    mcp: Option<&McpHub>,
) -> Vec<dove_flow::Problem> {
    flow::check::check(flow, catalog, creds, mcp)
}
