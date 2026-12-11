//! Three-tier code-anchored memory system for Flock:
//! - Tier 1 ([`prune`]): active pruning of superseded large tool outputs and
//!   context-budget advisories before full compaction.
//! - Tier 2 ([`store`], [`portable`]): code-anchored semantic & decision memory
//!   in `dove.db` with FTS5 search, git blob-SHA staleness invalidation,
//!   portable `~/.config/dove/memory/` & `.dove/memory/` dotfiles, and a
//!   `<= 2,000`-token Project Decision Ledger injected into user message #1.
//! - Tier 3 ([`sleep`]): offline sleep-time consolidator with SQLite lease
//!   protection, daily USD spend cap, and ACE incremental delta updates.

pub mod portable;
pub mod prune;
pub mod sleep;
pub mod store;

pub use store::{
    DeltaOp, LEDGER_MAX_CHARS, MemoryAnchor, MemoryDelta, MemoryRecord, OPEN, RecalledMemory, Veracity, apply_delta, build_ledger,
    is_memory, read_by_id, recall,
};
