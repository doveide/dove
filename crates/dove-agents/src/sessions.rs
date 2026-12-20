//! High-level session import, discovery, and backup/restore helpers built on
//! [`dove_agent::session::import`] and the shared [`crate::native::sessions`] store.

use std::path::Path;

use anyhow::Context as _;
pub use dove_agent::session::import::{
    DiscoveredSession, DiscoveryRoots, ImportItemResult, ImportOptions, ImportReport, ScanReport, SourceKind, SyncStatus,
    backup::{ExportOptions, ExportReport},
    matches_project,
};

use crate::native;

/// Scan external coding agents (`sources`) using platform discovery roots and
/// annotate every discovered session with its current sync status against `dove.db`.
pub fn scan_external(sources: &[SourceKind]) -> anyhow::Result<ScanReport> {
    let store = native::sessions()?;
    let roots = DiscoveryRoots::detect();
    Ok(dove_agent::session::import::scan_sources(&roots, Some(&store), sources))
}

/// Scan an arbitrary user-picked file or directory (Pi-compatible JSONL,
/// Claude Code, Codex, OpenCode, Dove JSONL backup, or Dove SQLite `.db`).
pub fn scan_path(path: &Path) -> anyhow::Result<ScanReport> {
    let store = native::sessions()?;
    Ok(dove_agent::session::import::scan_custom_path(path, Some(&store)))
}

/// Import or restore `sessions` into the active Dove session store, creating an
/// automatic pre-import backup under `<agent_dir>/backups/` when enabled.
pub fn import(sessions: &[DiscoveredSession], options: &ImportOptions) -> anyhow::Result<ImportReport> {
    let store = native::sessions()?;
    let agent_dir = native::agent_dir();
    Ok(dove_agent::session::import::import_sessions(&store, agent_dir.as_deref(), sessions, options))
}

/// Export Dove sessions to `dest` (`.jsonl` portable bundle or `.db` SQLite snapshot).
pub fn export(dest: &Path, options: &ExportOptions) -> anyhow::Result<ExportReport> {
    let store = native::sessions()?;
    dove_agent::session::import::backup::export_backup(&store, dest, options)
        .with_context(|| format!("exporting sessions to {}", dest.display()))
}
