//! Sessions (§4) in SQLite: one `dove.db` per agent directory holding the
//! entry tree (`id`/`parent_id`, leaf, branch, fork, rewind), titles and a
//! full-text index of message text. Slice 4.

pub mod compaction;
pub mod context;
pub mod entries;
pub mod import;
pub(crate) mod owner;
pub mod store;
#[cfg(test)]
pub(crate) mod testing;
pub mod title;

pub use compaction::{
    COMPACTION_IN_PLACE_PROMPT, CompactionPlan, CompactionSettings, FileAccess, SummaryRequest, UserRequest, assemble_summary, carry_cost,
    compaction_trigger, condensed_tokens, estimate_tokens, needs_compaction, pays_to_compact, plan_compaction, summary_max_tokens,
    summary_requests,
};
pub use context::{SessionContext, build_context, interrupted_turn};
pub use entries::{Entry, EntryBody};
pub use store::{
    ChatSummary, ImportMode, ImportOutcome, ImportRecord, ImportSessionSpec, ImportedEntry, SCHEMA, SearchHit, SessionInfo, SessionStore,
    SideThreadRecord, WorkerTranscript,
};
pub use title::{TITLE_PROMPT, parse_title, title_messages};

use std::sync::Arc;

/// A session id (UUID v7).
pub type SessionId = Arc<str>;

/// An entry id (UUID v7; unique across sessions, since `entries.id` is the
/// table's primary key).
pub type EntryId = Arc<str>;
