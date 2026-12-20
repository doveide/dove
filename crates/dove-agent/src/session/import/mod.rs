//! Importing sessions from external coding agents (Pi, Claude Code, Codex,
//! OpenCode, and user-configured extra directories) and portable backup/restore
//! of Dove sessions.
//!
//! Every source lives behind a small adapter returning [`DiscoveredSession`]
//! previews and [`ImportSessionSpec`] payloads ready for [`SessionStore`].
//! All discovery respects `DOVE_HOME` (via `dove_home`) and per-tool
//! environment overrides across Windows, macOS, and Linux, so tests never read
//! a developer's real home folder.

pub mod backup;
pub mod claude;
pub mod codex;
pub mod opencode;
pub mod pi;

use std::{
    collections::{HashMap, HashSet},
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, anyhow};
use dove_llm::{Api, AssistantMessage, Content, Effort, Message, StopReason, ToolResultMessage, Usage, UserMessage};
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

use super::{
    EntryBody, SessionStore,
    store::{ImportMode, ImportOutcome, ImportRecord, ImportSessionSpec, ImportedEntry},
};

/// External or backup source of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Pi,
    ClaudeCode,
    Codex,
    OpenCode,
    DoveBackup,
}

impl SourceKind {
    /// All external coding agents scanned by default.
    pub const ALL_EXTERNAL: [SourceKind; 4] = [SourceKind::Pi, SourceKind::ClaudeCode, SourceKind::Codex, SourceKind::OpenCode];

    /// Stable identifier stored in `session_imports.source` and CLI flags.
    pub const fn id(self) -> &'static str {
        match self {
            SourceKind::Pi => "pi",
            SourceKind::ClaudeCode => "claude",
            SourceKind::Codex => "codex",
            SourceKind::OpenCode => "opencode",
            SourceKind::DoveBackup => "dove",
        }
    }

    /// Full human-readable name for UI tabs and summaries.
    pub const fn label(self) -> &'static str {
        match self {
            SourceKind::Pi => "Pi",
            SourceKind::ClaudeCode => "Claude Code",
            SourceKind::Codex => "Codex",
            SourceKind::OpenCode => "OpenCode",
            SourceKind::DoveBackup => "Dove backup",
        }
    }

    /// Compact badge label for Chat History rows and pills.
    pub const fn short_label(self) -> &'static str {
        match self {
            SourceKind::Pi => "Pi",
            SourceKind::ClaudeCode => "Claude",
            SourceKind::Codex => "Codex",
            SourceKind::OpenCode => "OpenCode",
            SourceKind::DoveBackup => "Backup",
        }
    }

    /// Parse a CLI/stored source identifier.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pi" => Some(SourceKind::Pi),
            "claude" | "claude-code" | "claude_code" | "claudecode" => Some(SourceKind::ClaudeCode),
            "codex" => Some(SourceKind::Codex),
            "opencode" | "open-code" | "open_code" => Some(SourceKind::OpenCode),
            "dove" | "dove-backup" | "dove_backup" | "backup" => Some(SourceKind::DoveBackup),
            _ => None,
        }
    }
}

/// Relationship between a discovered external/backup session and `dove.db`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SyncStatus {
    /// Not yet present in Dove.
    New,
    /// Previously imported, and the source file has newer or changed content
    /// while the Dove copy has no local turns after the import.
    Updated { session_id: String },
    /// Already imported with the exact same fingerprint.
    Imported { session_id: String },
    /// Previously imported, the source changed, AND the user already continued
    /// the session inside Dove — safe to import as a copy, never overwritten.
    Diverged { session_id: String },
}

impl SyncStatus {
    pub fn is_actionable(&self) -> bool {
        matches!(self, SyncStatus::New | SyncStatus::Updated { .. })
    }

    pub const fn label(&self) -> &'static str {
        match self {
            SyncStatus::New => "New",
            SyncStatus::Updated { .. } => "Updated",
            SyncStatus::Imported { .. } => "Imported",
            SyncStatus::Diverged { .. } => "Continued in Dove",
        }
    }
}

/// Lightweight preview of one discovered external or backup session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSession {
    pub source: SourceKind,
    pub source_id: String,
    pub source_path: PathBuf,
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub first_prompt: Option<String>,
    pub model: Option<String>,
    /// Unix milliseconds.
    pub created_at: i64,
    /// Unix milliseconds.
    pub updated_at: i64,
    pub message_count: usize,
    pub fingerprint: String,
    pub sync_status: SyncStatus,
}

impl DiscoveredSession {
    /// Best display title for UI lists and CLI output.
    pub fn display_title(&self) -> &str {
        if let Some(title) = self.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            return title;
        }
        if let Some(prompt) = self.first_prompt.as_deref().and_then(|p| p.lines().map(str::trim).find(|l| !l.is_empty())) {
            return prompt;
        }
        "Untitled session"
    }
}

/// Platform-aware roots searched for external coding agents.
#[derive(Clone, Debug, Default)]
pub struct DiscoveryRoots {
    pub pi_sessions: Vec<PathBuf>,
    pub claude_projects: Vec<PathBuf>,
    pub codex_sessions: Vec<PathBuf>,
    pub opencode_data: Vec<PathBuf>,
    /// Additional user-configured session directories (`DOVE_EXTRA_SESSION_DIRS`,
    /// separated by `:` on Unix and `;` on Windows) auto-detected by format.
    pub extra_dirs: Vec<PathBuf>,
}

impl DiscoveryRoots {
    /// Resolve default discovery roots for the current OS using `dove_home`
    /// and standard per-tool environment variables.
    pub fn detect() -> Self {
        Self::detect_with(dove_home::home_dir(), &|name| env::var_os(name))
    }

    /// Testable root resolution accepting an injected home folder and env lookup.
    pub fn detect_with(home: Option<PathBuf>, env_var: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let var_path = |name: &str| env_var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let mut roots = Self::default();

        // Pi: ~/.pi/agent/sessions
        if let Some(home) = &home {
            push_unique(&mut roots.pi_sessions, home.join(".pi").join("agent").join("sessions"));
        }

        // Claude Code: $CLAUDE_CONFIG_DIR/projects or ~/.claude/projects
        if let Some(dir) = var_path("CLAUDE_CONFIG_DIR") {
            push_unique(&mut roots.claude_projects, dir.join("projects"));
        }
        if let Some(home) = &home {
            push_unique(&mut roots.claude_projects, home.join(".claude").join("projects"));
        }

        // Codex: $CODEX_HOME/sessions or ~/.codex/sessions
        if let Some(dir) = var_path("CODEX_HOME") {
            push_unique(&mut roots.codex_sessions, dir.join("sessions"));
        }
        if let Some(home) = &home {
            push_unique(&mut roots.codex_sessions, home.join(".codex").join("sessions"));
        }

        // OpenCode:
        // - explicit $OPENCODE_DB / $OPENCODE_DATA
        // - Unix/macOS: $XDG_DATA_HOME/opencode and ~/.local/share/opencode
        // - Windows: %LOCALAPPDATA%\opencode, %APPDATA%\opencode, and ~/.local/share/opencode
        //   (Git Bash / MSYS2 / XDG on Windows)
        if let Some(db) = var_path("OPENCODE_DB") {
            let dir = if db.extension().is_some() { db.parent().map(Path::to_path_buf).unwrap_or(db) } else { db };
            push_unique(&mut roots.opencode_data, dir);
        }
        if let Some(dir) = var_path("OPENCODE_DATA") {
            push_unique(&mut roots.opencode_data, dir);
        }
        if let Some(xdg) = var_path("XDG_DATA_HOME") {
            push_unique(&mut roots.opencode_data, xdg.join("opencode"));
        }
        if cfg!(windows) {
            if let Some(local) = var_path("LOCALAPPDATA") {
                push_unique(&mut roots.opencode_data, local.join("opencode"));
            }
            if let Some(roaming) = var_path("APPDATA") {
                push_unique(&mut roots.opencode_data, roaming.join("opencode"));
            }
            if let Some(home) = &home {
                push_unique(&mut roots.opencode_data, home.join("AppData").join("Local").join("opencode"));
                push_unique(&mut roots.opencode_data, home.join("AppData").join("Roaming").join("opencode"));
            }
        }
        if let Some(home) = &home {
            push_unique(&mut roots.opencode_data, home.join(".local").join("share").join("opencode"));
        }

        // Additional user-configured directories (`DOVE_EXTRA_SESSION_DIRS`).
        if let Some(raw_list) = env_var("DOVE_EXTRA_SESSION_DIRS").filter(|v| !v.is_empty()) {
            for dir in env::split_paths(&raw_list) {
                if !dir.as_os_str().is_empty() {
                    push_unique(&mut roots.extra_dirs, dir);
                }
            }
        }

        roots
    }

    /// Build roots pointing under a single fake home folder (convenience for tests).
    pub fn under_home(home: &Path) -> Self {
        Self::detect_with(Some(home.to_path_buf()), &|_| None)
    }
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|existing| existing == &path) {
        list.push(path);
    }
}

/// Output of scanning one or more sources.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub sessions: Vec<DiscoveredSession>,
    pub warnings: Vec<String>,
}

/// Options controlling how selected sessions are imported into `dove.db`.
#[derive(Clone, Debug)]
pub struct ImportOptions {
    /// Update previously imported sessions whose source changed (unless
    /// locally continued in Dove).
    pub update_existing: bool,
    /// Import even already-imported or diverged sessions as fresh copies.
    pub import_as_copy: bool,
    /// Create a pre-import backup of `dove.db` under `<agent_dir>/backups/`
    /// before writing any sessions.
    pub auto_backup: bool,
    /// Do not write anything to `dove.db`; compute what would happen.
    pub dry_run: bool,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self { update_existing: true, import_as_copy: false, auto_backup: true, dry_run: false }
    }
}

/// Result for one session inside [`ImportReport`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportItemResult {
    pub source: SourceKind,
    pub source_id: String,
    pub title: String,
    pub action: String,
    pub session_id: Option<String>,
    pub error: Option<String>,
}

/// Summary returned after importing a batch of sessions.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub imported: usize,
    pub updated: usize,
    pub skipped: usize,
    pub diverged: usize,
    pub failed: usize,
    pub backup_path: Option<PathBuf>,
    pub items: Vec<ImportItemResult>,
}

/// Scan the requested external sources under `roots` and annotate each
/// discovered session with its current [`SyncStatus`] against `store`.
pub fn scan_sources(roots: &DiscoveryRoots, store: Option<&SessionStore>, sources: &[SourceKind]) -> ScanReport {
    let existing = store.and_then(|s| s.import_records().ok()).unwrap_or_default();
    let mut report = ScanReport::default();

    for &source in sources {
        match source {
            SourceKind::Pi => pi::discover_in(&roots.pi_sessions, &mut report),
            SourceKind::ClaudeCode => claude::discover_in(&roots.claude_projects, &mut report),
            SourceKind::Codex => codex::discover_in(&roots.codex_sessions, &mut report),
            SourceKind::OpenCode => opencode::discover_in(&roots.opencode_data, &mut report),
            SourceKind::DoveBackup => {}
        }
    }

    for extra in &roots.extra_dirs {
        let mut extra_report = ScanReport::default();
        if extra.is_file() {
            scan_single_file(extra, None, &mut extra_report);
        } else if extra.is_dir() {
            let mut files = Vec::new();
            collect_files(extra, &["jsonl", "db"], 6, &mut files);
            for file in files {
                scan_single_file(&file, None, &mut extra_report);
            }
        }
        for s in extra_report.sessions {
            if sources.contains(&s.source) {
                report.sessions.push(s);
            }
        }
        report.warnings.extend(extra_report.warnings);
    }

    let mut seen = HashSet::new();
    report.sessions.retain(|s| seen.insert((s.source, s.source_id.clone())));

    annotate_sync_status(&mut report.sessions, store, &existing);
    report.sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.source_id.cmp(&b.source_id)));
    report
}

/// Scan an arbitrary user-selected file or folder, auto-detecting Pi-compatible
/// JSONL trees, Claude Code, Codex, OpenCode, Dove JSONL backups, or Dove
/// SQLite `.db` files.
pub fn scan_custom_path(path: &Path, store: Option<&SessionStore>) -> ScanReport {
    let existing = store.and_then(|s| s.import_records().ok()).unwrap_or_default();
    let mut report = ScanReport::default();

    if path.is_file() {
        scan_single_file(path, None, &mut report);
    } else if path.is_dir() {
        // Check for OpenCode DB/storage inside the picked directory.
        let mut oc_handled = false;
        if path.join("opencode.db").is_file() || path.join("storage").join("session").is_dir() {
            opencode::discover_in(&[path.to_path_buf()], &mut report);
            oc_handled = true;
        }
        // Walk recursively for `.jsonl` and `.db` files.
        let mut files = Vec::new();
        collect_files(path, &["jsonl", "db"], 6, &mut files);
        for file in files {
            if oc_handled && file.file_name().is_some_and(|n| n == "opencode.db") {
                continue;
            }
            scan_single_file(&file, None, &mut report);
        }
    } else {
        report.warnings.push(format!("path does not exist: {}", path.display()));
    }

    // Deduplicate by (source, source_id) if the same file was discovered twice.
    let mut seen = HashSet::new();
    report.sessions.retain(|s| seen.insert((s.source, s.source_id.clone())));

    annotate_sync_status(&mut report.sessions, store, &existing);
    report.sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.source_id.cmp(&b.source_id)));
    report
}

fn scan_single_file(path: &Path, hint: Option<SourceKind>, report: &mut ScanReport) {
    if is_sqlite_file(path) {
        if backup::is_dove_sqlite(path) {
            backup::discover_sqlite_file(path, report);
        } else if opencode::is_opencode_sqlite(path) {
            opencode::discover_sqlite_file(path, report);
        }
        return;
    }

    let Some(kind) = hint.or_else(|| sniff_jsonl_kind(path)) else {
        return;
    };
    match kind {
        SourceKind::DoveBackup => backup::discover_jsonl_file(path, report),
        SourceKind::Pi => pi::discover_file(path, report),
        SourceKind::ClaudeCode => claude::discover_file(path, report),
        SourceKind::Codex => codex::discover_file(path, report),
        SourceKind::OpenCode => {}
    }
}

/// Inspect the first few lines of a `.jsonl` file to classify its source tool.
pub fn sniff_jsonl_kind(path: &Path) -> Option<SourceKind> {
    let file = fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    use std::io::BufRead as _;
    let mut saw_pi_header = false;
    for line in reader.lines().take(25).flatten() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let ty = val.get("type").and_then(serde_json::Value::as_str).unwrap_or_default();
        match ty {
            "dove_backup" => return Some(SourceKind::DoveBackup),
            "session_meta" | "turn_context" | "response_item" | "event_msg" => return Some(SourceKind::Codex),
            "user" | "assistant" | "custom-title" | "ai-title" | "file-history-snapshot"
                if val.get("sessionId").is_some() || val.get("parentUuid").is_some() =>
            {
                return Some(SourceKind::ClaudeCode);
            }
            "session" => {
                saw_pi_header = true;
            }
            _ => {}
        }
    }
    if saw_pi_header {
        return Some(SourceKind::Pi);
    }
    None
}

/// Parse one discovered session into a full [`ImportSessionSpec`].
pub fn parse_discovered(session: &DiscoveredSession) -> anyhow::Result<ImportSessionSpec> {
    match session.source {
        SourceKind::Pi => pi::parse_file(&session.source_path),
        SourceKind::ClaudeCode => claude::parse_file(&session.source_path),
        SourceKind::Codex => codex::parse_file(&session.source_path),
        SourceKind::OpenCode => opencode::parse_discovered(session),
        SourceKind::DoveBackup => backup::parse_discovered(session),
    }
}

/// Import the chosen `sessions` into `store`, taking an optional automatic
/// pre-import SQLite backup when `agent_dir` is provided.
pub fn import_sessions(
    store: &SessionStore,
    agent_dir: Option<&Path>,
    sessions: &[DiscoveredSession],
    options: &ImportOptions,
) -> ImportReport {
    let mut report = ImportReport::default();
    if sessions.is_empty() {
        return report;
    }

    let mode = if options.import_as_copy {
        ImportMode::ImportCopy
    } else if options.update_existing {
        ImportMode::UpdateIfChanged
    } else {
        ImportMode::SkipExisting
    };

    if !options.dry_run
        && options.auto_backup
        && let Some(dir) = agent_dir
    {
        match store.auto_backup_before_import(dir) {
            Ok(path) => report.backup_path = Some(path),
            Err(err) => log::warn!("could not create pre-import backup: {err:#}"),
        }
    }

    for discovered in sessions {
        let title = discovered.display_title().to_owned();
        if options.dry_run {
            let action = match (&discovered.sync_status, mode) {
                (_, ImportMode::ImportCopy) => {
                    report.imported += 1;
                    "would_import"
                }
                (SyncStatus::New, _) => {
                    report.imported += 1;
                    "would_import"
                }
                (SyncStatus::Updated { .. }, ImportMode::UpdateIfChanged) => {
                    report.updated += 1;
                    "would_update"
                }
                (SyncStatus::Diverged { .. }, ImportMode::UpdateIfChanged) => {
                    report.diverged += 1;
                    "would_skip_diverged"
                }
                _ => {
                    report.skipped += 1;
                    "would_skip"
                }
            };
            report.items.push(ImportItemResult {
                source: discovered.source,
                source_id: discovered.source_id.clone(),
                title,
                action: action.to_owned(),
                session_id: None,
                error: None,
            });
            continue;
        }

        let spec = match parse_discovered(discovered) {
            Ok(spec) => spec,
            Err(err) => {
                report.failed += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "failed".to_owned(),
                    session_id: None,
                    error: Some(format!("{err:#}")),
                });
                continue;
            }
        };

        match store.import_session(&spec, mode) {
            Ok(ImportOutcome::Imported { session_id }) => {
                report.imported += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "imported".to_owned(),
                    session_id: Some(session_id.to_string()),
                    error: None,
                });
            }
            Ok(ImportOutcome::Updated { session_id }) => {
                report.updated += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "updated".to_owned(),
                    session_id: Some(session_id.to_string()),
                    error: None,
                });
            }
            Ok(ImportOutcome::Skipped { session_id }) => {
                report.skipped += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "skipped".to_owned(),
                    session_id: Some(session_id.to_string()),
                    error: None,
                });
            }
            Ok(ImportOutcome::Diverged { session_id }) => {
                report.diverged += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "diverged".to_owned(),
                    session_id: Some(session_id.to_string()),
                    error: None,
                });
            }
            Err(err) => {
                report.failed += 1;
                report.items.push(ImportItemResult {
                    source: discovered.source,
                    source_id: discovered.source_id.clone(),
                    title,
                    action: "failed".to_owned(),
                    session_id: None,
                    error: Some(format!("{err:#}")),
                });
            }
        }
    }

    report
}

fn annotate_sync_status(
    sessions: &mut [DiscoveredSession],
    store: Option<&SessionStore>,
    existing: &HashMap<(String, String), ImportRecord>,
) {
    let native_ids: HashSet<String> =
        store.and_then(|s| s.list_all_sessions().ok()).map(|list| list.into_iter().map(|s| s.id.to_string()).collect()).unwrap_or_default();

    for session in sessions {
        let key = (session.source.id().to_owned(), session.source_id.clone());
        if let Some(rec) = existing.get(&key) {
            if rec.fingerprint == session.fingerprint {
                session.sync_status = SyncStatus::Imported { session_id: rec.session_id.to_string() };
            } else if rec.has_local_continuation() {
                session.sync_status = SyncStatus::Diverged { session_id: rec.session_id.to_string() };
            } else {
                session.sync_status = SyncStatus::Updated { session_id: rec.session_id.to_string() };
            }
        } else if session.source == SourceKind::DoveBackup && native_ids.contains(&session.source_id) {
            session.sync_status = SyncStatus::Imported { session_id: session.source_id.clone() };
        } else {
            session.sync_status = SyncStatus::New;
        }
    }
}

/// Filter discovered sessions by project roots (matching `cwd` inside any root
/// using cross-platform `dove_os::paths::within`).
pub fn matches_project(cwd: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| dove_os::paths::within(root, cwd))
}

/// Collect files matching any extension in `exts` up to `max_depth` levels deep.
pub(crate) fn collect_files(dir: &Path, exts: &[&str], max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 {
        return;
    }
    let Ok(read) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = read.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_files(&path, exts, max_depth - 1, out);
        } else if path.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && exts.iter().any(|wanted| ext.eq_ignore_ascii_case(wanted))
        {
            out.push(path);
        }
    }
}

/// Check the 16-byte SQLite 3 magic header without reading the whole file.
pub(crate) fn is_sqlite_file(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = fs::File::open(path) else { return false };
    let mut header = [0u8; 16];
    file.read_exact(&mut header).is_ok() && &header == b"SQLite format 3\0"
}

/// Compute a stable 64-bit hex fingerprint from bytes.
pub(crate) fn fingerprint_bytes(bytes: &[u8]) -> String {
    format!("{:016x}", xxh64(bytes, 0))
}

/// Current Unix timestamp in milliseconds.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// File modification time in Unix milliseconds.
pub(crate) fn file_mtime_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or_else(now_ms, |d| d.as_millis() as i64)
}

/// Parse a JSON timestamp field: Unix milliseconds, Unix seconds, or ISO-8601 / RFC 3339 string.
pub fn parse_timestamp_ms(value: &serde_json::Value) -> Option<i64> {
    match value {
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                // Distinguish Unix seconds (~1.7e9) from milliseconds (~1.7e12).
                Some(if i.abs() < 100_000_000_000 { i * 1_000 } else { i })
            } else {
                n.as_f64().map(|f| if f.abs() < 100_000_000_000.0 { (f * 1_000.0) as i64 } else { f as i64 })
            }
        }
        serde_json::Value::String(s) => parse_rfc3339_ms(s),
        _ => None,
    }
}

/// Parse RFC 3339 / ISO-8601 timestamps like `2026-12-19T18:08:56.123Z` or
/// `2026-12-19T13:08:56-05:00` into Unix milliseconds without extra crates.
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        let frac = &after_dot[..digits_len];
        if !frac.is_empty() {
            let mut scaled = String::with_capacity(3);
            for ch in frac.chars().take(3) {
                scaled.push(ch);
            }
            while scaled.len() < 3 {
                scaled.push('0');
            }
            millis = scaled.parse().ok()?;
        }
        rest = &after_dot[digits_len..];
    }

    let mut tz_offset_secs: i64 = 0;
    if let Some(sign_char) = rest.chars().next()
        && (sign_char == '+' || sign_char == '-')
    {
        let sign = if sign_char == '+' { 1 } else { -1 };
        let tz = &rest[1..];
        let (tz_h, tz_m) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<i64>().ok()?, m.get(..2)?.parse::<i64>().ok()?)
        } else if tz.len() >= 4 {
            (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
        } else {
            return None;
        };
        tz_offset_secs = sign * (tz_h * 3600 + tz_m * 60);
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(secs * 1_000 + millis)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Normalize a working directory string across OS path styles (canonicalizing
/// existing native paths so symlinks like macOS `/var` → `/private/var` match
/// Dove's workspace root, stripping Windows `\\?\`, and trimming trailing
/// slashes while preserving filesystem roots like `/` or `C:\`).
pub(crate) fn normalize_cwd(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    let stripped = strip_windows_verbatim(trimmed);
    let candidate = Path::new(&stripped);
    let should_canonicalize = is_native_absolute(&stripped);
    let resolved = if should_canonicalize && candidate.exists() {
        fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf())
    } else {
        candidate.to_path_buf()
    };
    let text = resolved.to_string_lossy();
    let no_verbatim = strip_windows_verbatim(&text);
    let cleaned = no_verbatim.trim_end_matches(['/', '\\']);
    if cleaned.is_empty() || cleaned.ends_with(':') { PathBuf::from(no_verbatim) } else { PathBuf::from(cleaned) }
}

fn strip_windows_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

fn is_native_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        let is_drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
        is_drive || path.starts_with(r"\\")
    } else {
        path.starts_with('/')
    }
}

/// Fallback when an external session file has no `cwd` field.
pub(crate) fn fallback_cwd() -> PathBuf {
    dove_home::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

/// Infer a Dove [`Api`] wire protocol from a provider/model hint.
pub(crate) fn infer_api(provider: &str, model: &str) -> Api {
    let p = provider.to_ascii_lowercase();
    let m = model.to_ascii_lowercase();
    if p.contains("anthropic") || m.starts_with("claude") {
        Api::AnthropicMessages
    } else if p.contains("codex") {
        Api::OpenAiCodexResponses
    } else if p.contains("openai") || m.starts_with("gpt-") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") {
        Api::OpenAiResponses
    } else if p.contains("gemini-cli") {
        Api::GoogleGeminiCli
    } else if p.contains("vertex") {
        Api::GoogleVertex
    } else if p.contains("google") || m.starts_with("gemini") {
        Api::GoogleGenerativeAi
    } else if p.contains("bedrock") {
        Api::BedrockConverseStream
    } else {
        Api::OpenAiChat
    }
}

/// Infer a provider string from a model id when the source did not specify one.
pub(crate) fn infer_provider(model: &str) -> &'static str {
    let m = model.to_ascii_lowercase();
    if m.starts_with("claude") {
        "anthropic"
    } else if m.starts_with("gpt-") || m.starts_with("o1") || m.starts_with("o3") || m.starts_with("o4") || m.contains("codex") {
        "openai"
    } else if m.starts_with("gemini") {
        "google"
    } else if m.starts_with("deepseek") {
        "deepseek"
    } else {
        "imported"
    }
}

/// Parse an effort level string across tool dialects (`minimal`, `low`, `medium`, `high`, `xhigh`, `max`).
pub(crate) fn parse_effort(raw: &str) -> Option<Effort> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" | "min" => Some(Effort::Minimal),
        "low" => Some(Effort::Low),
        "medium" | "med" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" | "extra_high" | "extra-high" | "very_high" => Some(Effort::XHigh),
        "max" => Some(Effort::Max),
        _ => None,
    }
}

/// Parse a stop reason string across tool dialects.
pub(crate) fn parse_stop_reason(raw: Option<&str>, has_tool_calls: bool) -> StopReason {
    match raw.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("tool_use" | "tooluse" | "tool_calls") => StopReason::ToolUse,
        Some("length" | "max_tokens") => StopReason::Length,
        Some("error") => StopReason::Error,
        Some("aborted" | "cancelled" | "canceled") => StopReason::Aborted,
        Some("stop" | "end_turn" | "stop_sequence") => StopReason::Stop,
        _ if has_tool_calls => StopReason::ToolUse,
        _ => StopReason::Stop,
    }
}

/// Strip provider-bound cryptographic signatures (`thinking_signature`,
/// `thought_signature`, `text_signature`, `RedactedThinking`) from imported
/// entries so the session can be resumed cleanly on ANY provider in Dove.
pub(crate) fn sanitize_entries_for_replay(entries: &mut [ImportedEntry]) {
    for entry in entries.iter_mut() {
        if let EntryBody::Message { message: Message::Assistant(assistant) } = &mut entry.body {
            assistant.content.retain(|block| !matches!(block, Content::RedactedThinking { .. }));
            for block in &mut assistant.content {
                match block {
                    Content::Text { text_signature, .. } => *text_signature = None,
                    Content::Thinking { thinking_signature, .. } => *thinking_signature = None,
                    Content::ToolCall { thought_signature, .. } => *thought_signature = None,
                    _ => {}
                }
            }
            assistant.response_id = None;
        }
    }
}

/// Construct a clean [`Message::User`] with text/image blocks.
pub(crate) fn make_user_message(content: Vec<Content>, timestamp: i64) -> Message {
    Message::User(UserMessage { content, timestamp })
}

/// Construct a clean [`Message::Assistant`].
pub(crate) fn make_assistant_message(
    content: Vec<Content>,
    provider: &str,
    model: &str,
    api: Option<Api>,
    usage: Usage,
    stop_reason: StopReason,
    timestamp: i64,
) -> Message {
    let provider_str = if provider.is_empty() { infer_provider(model) } else { provider };
    let api = api.unwrap_or_else(|| infer_api(provider_str, model));
    Message::Assistant(AssistantMessage {
        content,
        api,
        provider: Arc::from(provider_str),
        model: Arc::from(model),
        usage,
        stop_reason,
        error_message: None,
        response_id: None,
        timestamp,
    })
}

/// Construct a clean [`Message::ToolResult`].
pub(crate) fn make_tool_result(tool_call_id: String, tool_name: String, content: Vec<Content>, is_error: bool, timestamp: i64) -> Message {
    Message::ToolResult(ToolResultMessage { tool_call_id, tool_name, content, is_error, timestamp })
}

/// Count visible text user/assistant messages and extract first prompt + latest model
/// from a parsed list of [`ImportedEntry`]s.
pub(crate) fn summarize_entries(entries: &[ImportedEntry]) -> (usize, Option<String>, Option<String>) {
    let mut messages = 0usize;
    let mut first_prompt: Option<String> = None;
    let mut model: Option<String> = None;
    for entry in entries {
        match &entry.body {
            EntryBody::ModelChange { model: m } if !m.trim().is_empty() => {
                model = Some(m.clone());
            }
            EntryBody::Message { message: Message::User(user) } => {
                let text = extract_text(&user.content);
                if !text.is_empty() {
                    messages += 1;
                    if first_prompt.is_none() {
                        first_prompt = Some(truncate_preview(&text, 240));
                    }
                }
            }
            EntryBody::Message { message: Message::Assistant(assistant) } => {
                let text = extract_text(&assistant.content);
                if !text.is_empty() {
                    messages += 1;
                }
                if !assistant.model.is_empty() {
                    model = Some(if !assistant.provider.is_empty() {
                        format!("{}/{}", assistant.provider, assistant.model)
                    } else {
                        assistant.model.to_string()
                    });
                }
            }
            _ => {}
        }
    }
    (messages, first_prompt, model)
}

pub(crate) fn extract_text(content: &[Content]) -> String {
    let parts: Vec<&str> = content
        .iter()
        .filter_map(|c| match c {
            Content::Text { text, .. } if !text.trim().is_empty() => Some(text.trim()),
            _ => None,
        })
        .collect();
    parts.join("\n")
}

pub(crate) fn truncate_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in text.chars().take(max_chars) {
        out.push(ch);
    }
    out
}

/// Resolve the nearest kept ancestor in `parent_map` when intermediate entries
/// (such as tool-internal metadata rows) were filtered out.
pub(crate) fn resolve_kept_parent<'a>(
    mut parent_id: Option<&'a str>,
    parent_map: &'a HashMap<String, Option<String>>,
    kept: &HashSet<String>,
) -> Option<String> {
    let mut hops = 0usize;
    while let Some(pid) = parent_id {
        if kept.contains(pid) {
            return Some(pid.to_owned());
        }
        hops += 1;
        if hops > 100_000 {
            return None;
        }
        parent_id = parent_map.get(pid).and_then(Option::as_deref);
    }
    None
}

/// Helper to read a file as UTF-8 text (lossy on invalid bytes so a single bad
/// byte in a huge log never blocks importing the rest of the session).
pub(crate) fn read_text_lossy(path: &Path) -> anyhow::Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Require a non-empty entry list before building an [`ImportSessionSpec`].
pub(crate) fn ensure_non_empty(entries: &[ImportedEntry], path: &Path) -> anyhow::Result<()> {
    if entries.is_empty() {
        return Err(anyhow!("no conversation messages found in {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_timestamps_parse_utc_and_offsets() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.250Z"), Some(1_250));
        assert_eq!(parse_rfc3339_ms("2026-12-19T18:00:00Z"), parse_rfc3339_ms("2026-12-19T13:00:00-05:00"));
        assert_eq!(parse_rfc3339_ms("2026-12-19T18:00:00Z"), parse_rfc3339_ms("2026-12-19T20:00:00+02:00"));
        assert_eq!(parse_rfc3339_ms("not-a-timestamp"), None);
    }

    #[test]
    fn discovery_roots_respect_env_overrides_and_home() {
        let home = PathBuf::from("/fake/home");
        let extra = env::join_paths([Path::new("/custom/extra1"), Path::new("/custom/extra2")]).unwrap();
        let vars = |name: &str| match name {
            "CODEX_HOME" => Some(OsString::from("/custom/codex")),
            "XDG_DATA_HOME" => Some(OsString::from("/custom/xdg")),
            "DOVE_EXTRA_SESSION_DIRS" => Some(extra.clone()),
            _ => None,
        };
        let roots = DiscoveryRoots::detect_with(Some(home.clone()), &vars);
        assert!(roots.codex_sessions.contains(&PathBuf::from("/custom/codex/sessions")));
        assert!(roots.codex_sessions.contains(&home.join(".codex/sessions")));
        assert!(roots.opencode_data.contains(&PathBuf::from("/custom/xdg/opencode")));
        assert!(roots.pi_sessions.contains(&home.join(".pi/agent/sessions")));
        assert!(roots.claude_projects.contains(&home.join(".claude/projects")));
        assert_eq!(roots.extra_dirs, vec![PathBuf::from("/custom/extra1"), PathBuf::from("/custom/extra2")]);
    }

    #[test]
    fn normalize_cwd_handles_windows_and_unix_paths() {
        assert_eq!(normalize_cwd("/Users/alice/app/"), PathBuf::from("/Users/alice/app"));
        assert_eq!(normalize_cwd("/"), PathBuf::from("/"));
        assert_eq!(normalize_cwd(r"\\?\C:\Users\alice\app\"), PathBuf::from(r"C:\Users\alice\app"));
        assert_eq!(normalize_cwd(r"\\?\UNC\server\share\app\"), PathBuf::from(r"\\server\share\app"));
        assert_eq!(normalize_cwd(r"C:\"), PathBuf::from(r"C:\"));
        let tmp = crate::session::testing::TempDir::new();
        let canonical = fs::canonicalize(tmp.path()).unwrap();
        let expected = PathBuf::from(strip_windows_verbatim(&canonical.to_string_lossy()));
        assert_eq!(normalize_cwd(&tmp.path().to_string_lossy()), expected);
    }

    #[test]
    fn source_kind_round_trips_cli_names() {
        for kind in SourceKind::ALL_EXTERNAL {
            assert_eq!(SourceKind::parse(kind.id()), Some(kind));
        }
        assert_eq!(SourceKind::parse("claude-code"), Some(SourceKind::ClaudeCode));
        assert_eq!(SourceKind::parse("dove"), Some(SourceKind::DoveBackup));
    }
}
