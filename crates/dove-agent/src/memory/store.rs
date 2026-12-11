//! Tier 2 code-anchored semantic & decision memory backed by `dove.db`
//! (`memories`, `memories_fts`, `memory_anchors`) with git blob-SHA staleness
//! validation and BM25 × veracity × recency × freshness ranking.

use std::{
    collections::HashMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::portable::{self, sanitize};
use crate::session::SessionStore;

/// Strict character budget for the injected Project Decision Ledger (~2,000 tokens).
pub const LEDGER_MAX_CHARS: usize = 7_600;
/// Opening XML marker (so user chat rendering hides the injected ledger cleanly).
pub const OPEN: &str = "<project-memory>";
const CLOSE: &str = "</project-memory>";

/// Whether a user message block is an injected Project Decision Ledger.
pub fn is_memory(text: &str) -> bool {
    text.starts_with(OPEN)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Veracity {
    UserStated,
    VerifiedRun,
    Extracted,
    Inferred,
}

impl Veracity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UserStated => "user_stated",
            Self::VerifiedRun => "verified_run",
            Self::Extracted => "extracted",
            Self::Inferred => "inferred",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "user_stated" => Self::UserStated,
            "verified_run" => Self::VerifiedRun,
            "extracted" => Self::Extracted,
            _ => Self::Inferred,
        }
    }

    pub fn weight(self) -> f64 {
        match self {
            Self::UserStated => 1.0,
            Self::VerifiedRun => 0.9,
            Self::Extracted => 0.7,
            Self::Inferred => 0.5,
        }
    }
}

/// ACE-style incremental delta operation (never full rewrites).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaOp {
    Add,
    Merge,
    Supersede,
    Obsolete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryAnchor {
    pub rel_path: String,
    pub symbol_hint: Option<String>,
    pub git_blob_sha: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryRecord {
    pub id: String,
    pub project_key: String,
    pub scope: String,
    pub category: String,
    pub title: String,
    pub body: String,
    pub veracity: Veracity,
    pub confidence: f64,
    pub source_session_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub superseded_by: Option<String>,
    pub anchors: Vec<MemoryAnchor>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecalledMemory {
    pub record: MemoryRecord,
    pub score: f64,
    pub stale_paths: Vec<String>,
}

impl RecalledMemory {
    pub fn is_stale(&self) -> bool {
        !self.stale_paths.is_empty()
    }

    pub fn staleness_tag(&self) -> Option<String> {
        if self.stale_paths.is_empty() {
            return None;
        }
        Some(format!("[STALE — {} changed since recorded; verify against current code]", self.stale_paths.join(", ")))
    }
}

/// Stable project key derived from canonical cwd (or normalized path).
pub fn project_key(cwd: &Path) -> String {
    let canon = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    canon.to_string_lossy().replace('\\', "/")
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Capture live git blob SHAs for relative paths under `cwd` (rejecting
/// absolute paths, `..`, and Windows drive-letter / stream paths containing `:`).
pub fn capture_anchors(cwd: &Path, paths: &[(String, Option<String>)]) -> Vec<MemoryAnchor> {
    let mut out = Vec::new();
    for (rel, symbol) in paths {
        let norm = rel.trim().replace('\\', "/");
        if norm.is_empty() || norm.starts_with('/') || norm.contains("..") || norm.contains(':') || Path::new(&norm).is_absolute() {
            continue;
        }
        let abs = cwd.join(&norm);
        let Some(sha) = dove_git::file_blob_sha(&abs) else { continue };
        out.push(MemoryAnchor { rel_path: norm, symbol_hint: symbol.clone(), git_blob_sha: sha });
    }
    out
}

/// Validate stored `memory_anchors` against live files in `cwd` using git blob SHAs,
/// reusing a per-call cache so shared anchored files are hashed at most once.
pub fn stale_anchor_paths(cwd: &Path, anchors: &[MemoryAnchor]) -> Vec<String> {
    let mut cache = HashMap::new();
    stale_anchor_paths_cached(cwd, anchors, &mut cache)
}

fn stale_anchor_paths_cached(cwd: &Path, anchors: &[MemoryAnchor], cache: &mut HashMap<String, Option<String>>) -> Vec<String> {
    let mut stale = Vec::new();
    for anchor in anchors {
        let live = cache.entry(anchor.rel_path.clone()).or_insert_with(|| dove_git::file_blob_sha(&cwd.join(&anchor.rel_path)));
        match live.as_deref() {
            Some(sha) if sha == anchor.git_blob_sha => {}
            _ => {
                if !stale.contains(&anchor.rel_path) {
                    stale.push(anchor.rel_path.clone());
                }
            }
        }
    }
    stale
}

/// Parameters for an incremental memory delta operation.
pub struct MemoryDelta<'a> {
    pub op: DeltaOp,
    pub scope: &'a str,
    pub category: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub veracity: Veracity,
    pub source_session_id: Option<&'a str>,
    pub anchors: &'a [(String, Option<String>)],
}

/// Apply an ACE-style incremental delta (`add` / `merge` / `supersede` / `obsolete`)
/// to `dove.db` inside a single `BEGIN IMMEDIATE` transaction.
pub fn apply_delta(store: &SessionStore, cwd: &Path, delta: MemoryDelta<'_>) -> anyhow::Result<String> {
    let title = sanitize(delta.title);
    let body = sanitize(delta.body);
    let pkey = if delta.scope == "personal" { "global".to_owned() } else { project_key(cwd) };
    let anchors = if delta.scope == "personal" { Vec::new() } else { capture_anchors(cwd, delta.anchors) };
    let ts = now_ms();
    let conn = store.connection();
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let res = apply_delta_tx(&conn, &pkey, &title, &body, &delta, ts, &anchors);
    match res {
        Ok(id) => {
            conn.execute_batch("COMMIT")?;
            Ok(id)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

fn apply_delta_tx(
    conn: &Connection,
    pkey: &str,
    title: &str,
    body: &str,
    delta: &MemoryDelta<'_>,
    ts: i64,
    anchors: &[MemoryAnchor],
) -> anyhow::Result<String> {
    let existing: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT rowid, id, body FROM memories WHERE project_key = ?1 AND lower(category) = lower(?2) AND lower(title) = lower(?3) AND superseded_by IS NULL LIMIT 1",
            params![pkey, delta.category, title],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    match delta.op {
        DeltaOp::Obsolete => {
            if let Some((rowid, id, _)) = existing {
                conn.execute("UPDATE memories SET superseded_by = 'obsolete', updated_at = ?2 WHERE id = ?1", params![&id, ts])?;
                delete_fts(conn, rowid, &id)?;
                return Ok(id);
            }
            Ok(String::new())
        }
        DeltaOp::Merge if existing.is_some() => {
            let (rowid, id, old_body) = existing.unwrap();
            let merged = merge_body(&old_body, body);
            conn.execute(
                "UPDATE memories SET body = ?2, veracity = ?3, updated_at = ?4, source_session_id = COALESCE(?5, source_session_id) WHERE id = ?1",
                params![&id, &merged, delta.veracity.as_str(), ts, delta.source_session_id],
            )?;
            replace_fts(conn, rowid, &id, pkey, delta.category, title, &merged)?;
            if !anchors.is_empty() {
                upsert_anchors(conn, &id, anchors)?;
            }
            Ok(id)
        }
        DeltaOp::Supersede if existing.is_some() => {
            let (old_rowid, old_id, _) = existing.unwrap();
            let new_id = Uuid::now_v7().to_string();
            insert_memory(conn, &new_id, pkey, title, body, delta, ts, anchors)?;
            conn.execute("UPDATE memories SET superseded_by = ?2, updated_at = ?3 WHERE id = ?1", params![&old_id, &new_id, ts])?;
            delete_fts(conn, old_rowid, &old_id)?;
            Ok(new_id)
        }
        _ => {
            if let Some((rowid, id, old_body)) = existing {
                // Idempotent update when exact title already exists. If the body
                // is unchanged, preserve existing anchors so previously recorded
                // git blob SHAs still detect staleness instead of being refreshed.
                if old_body != body {
                    conn.execute(
                        "UPDATE memories SET body = ?2, veracity = ?3, updated_at = ?4 WHERE id = ?1",
                        params![&id, body, delta.veracity.as_str(), ts],
                    )?;
                    replace_fts(conn, rowid, &id, pkey, delta.category, title, body)?;
                    if !anchors.is_empty() {
                        conn.execute("DELETE FROM memory_anchors WHERE memory_id = ?1", params![&id])?;
                        insert_anchors(conn, &id, anchors)?;
                    }
                }
                return Ok(id);
            }
            let id = Uuid::now_v7().to_string();
            insert_memory(conn, &id, pkey, title, body, delta, ts, anchors)?;
            Ok(id)
        }
    }
}

/// Cap merged memory bodies so repeatedly merged architecture entries stay
/// compact and never crowd out the ledger.
const MAX_MERGED_BODY_CHARS: usize = 4_000;

/// Extract the leading ``- `<key>`:`` prefix of a bullet line so updated
/// outlines for the same file replace the previous line rather than growing
/// indefinitely.
fn bullet_key(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix("- `")?;
    let end = rest.find('`')?;
    let key = &rest[..end];
    (!key.is_empty()).then_some(key)
}

fn merge_body(old: &str, addition: &str) -> String {
    if addition.is_empty() || old == addition {
        return old.to_owned();
    }
    let mut lines: Vec<String> = old.lines().map(str::to_owned).collect();
    for line in addition.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(key) = bullet_key(trimmed) {
            if let Some(existing) = lines.iter_mut().find(|existing| bullet_key(existing) == Some(key)) {
                *existing = line.to_owned();
                continue;
            }
        } else if lines.iter().any(|existing| existing.trim() == trimmed) {
            continue;
        }
        lines.push(line.to_owned());
    }
    let mut joined = lines.join("\n");
    if joined.len() > MAX_MERGED_BODY_CHARS {
        let mut end = MAX_MERGED_BODY_CHARS;
        while end > 0 && !joined.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(nl) = joined[..end].rfind('\n') {
            joined.truncate(nl);
        } else {
            joined.truncate(end);
        }
    }
    joined
}

fn insert_memory(
    conn: &Connection,
    id: &str,
    pkey: &str,
    title: &str,
    body: &str,
    delta: &MemoryDelta<'_>,
    ts: i64,
    anchors: &[MemoryAnchor],
) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO memories (id, project_key, scope, category, title, body, veracity, confidence, source_session_id, created_at, updated_at, superseded_by)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1.0, ?8, ?9, ?9, NULL)",
        params![id, pkey, delta.scope, delta.category, title, body, delta.veracity.as_str(), delta.source_session_id, ts],
    )?;
    let rowid = conn.last_insert_rowid();
    replace_fts(conn, rowid, id, pkey, delta.category, title, body)?;
    insert_anchors(conn, id, anchors)?;
    Ok(())
}

fn delete_fts(conn: &Connection, rowid: i64, id: &str) -> anyhow::Result<()> {
    let deleted = conn.execute("DELETE FROM memories_fts WHERE rowid = ?1", params![rowid])?;
    if deleted == 0 {
        // Back-compat for rows written before rowid alignment.
        conn.execute("DELETE FROM memories_fts WHERE memory_id = ?1", params![id])?;
    }
    Ok(())
}

fn replace_fts(conn: &Connection, rowid: i64, id: &str, pkey: &str, category: &str, title: &str, body: &str) -> anyhow::Result<()> {
    delete_fts(conn, rowid, id)?;
    conn.execute(
        "INSERT INTO memories_fts (rowid, title, body, category, memory_id, project_key) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![rowid, title, body, category, id, pkey],
    )?;
    Ok(())
}

fn insert_anchors(conn: &Connection, id: &str, anchors: &[MemoryAnchor]) -> anyhow::Result<()> {
    for a in anchors {
        conn.execute(
            "INSERT OR IGNORE INTO memory_anchors (memory_id, rel_path, symbol_hint, git_blob_sha) VALUES (?1, ?2, ?3, ?4)",
            params![id, &a.rel_path, a.symbol_hint.as_deref(), &a.git_blob_sha],
        )?;
    }
    Ok(())
}

fn upsert_anchors(conn: &Connection, id: &str, anchors: &[MemoryAnchor]) -> anyhow::Result<()> {
    for a in anchors {
        conn.execute("DELETE FROM memory_anchors WHERE memory_id = ?1 AND rel_path = ?2", params![id, &a.rel_path])?;
        conn.execute(
            "INSERT OR IGNORE INTO memory_anchors (memory_id, rel_path, symbol_hint, git_blob_sha) VALUES (?1, ?2, ?3, ?4)",
            params![id, &a.rel_path, a.symbol_hint.as_deref(), &a.git_blob_sha],
        )?;
    }
    Ok(())
}

/// Sync portable Markdown dotfiles (`~/.config/dove/memory/*.md` and, when
/// `include_project` is true, `<cwd>/.dove/memory/*.md`) into `dove.db`
/// idempotently without overwriting existing anchors' recorded blob SHAs.
pub fn sync_portable(store: &SessionStore, cwd: &Path, config_dir: Option<&Path>, include_project: bool) {
    let entries = portable::load_portable(cwd, config_dir, include_project);
    for entry in entries {
        let veracity = if entry.scope == "personal" { Veracity::UserStated } else { Veracity::Extracted };
        let _ = apply_delta(
            store,
            cwd,
            MemoryDelta {
                op: DeltaOp::Add,
                scope: entry.scope,
                category: &entry.category,
                title: &entry.title,
                body: &entry.body,
                veracity,
                source_session_id: None,
                anchors: &entry.anchors,
            },
        );
    }
}

/// Recall memories matching `query` ranked by `BM25 × veracity × recency × freshness`,
/// validating git blob-SHA anchors against `cwd`.
pub fn recall(store: &SessionStore, cwd: &Path, query: &str, limit: usize) -> anyhow::Result<Vec<RecalledMemory>> {
    let pkey = project_key(cwd);
    let now = now_ms();
    let fts_query = build_fts_query(query);
    let mut rows = {
        let conn = store.connection();
        let mut list = if let Some(q) = fts_query {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.project_key, m.scope, m.category, m.title, m.body, m.veracity, m.confidence,
                        m.source_session_id, m.created_at, m.updated_at, m.superseded_by, bm25(memories_fts) AS rank
                 FROM memories_fts
                 JOIN memories m ON m.id = memories_fts.memory_id
                 WHERE memories_fts MATCH ?1
                   AND m.superseded_by IS NULL
                   AND (m.project_key = ?2 OR m.project_key = 'global')
                 ORDER BY rank ASC
                 LIMIT ?3",
            )?;
            let mut list = Vec::new();
            let mut iter = stmt.query(params![q, &pkey, (limit.max(1) * 3) as i64])?;
            while let Some(row) = iter.next()? {
                let rank: f64 = row.get(12)?;
                let rec = row_to_record_without_anchors(row)?;
                list.push((rec, rank));
            }
            list
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, project_key, scope, category, title, body, veracity, confidence,
                        source_session_id, created_at, updated_at, superseded_by
                 FROM memories
                 WHERE superseded_by IS NULL AND (project_key = ?1 OR project_key = 'global')
                 ORDER BY updated_at DESC
                 LIMIT ?2",
            )?;
            let mut list = Vec::new();
            let mut iter = stmt.query(params![&pkey, (limit.max(1) * 3) as i64])?;
            while let Some(row) = iter.next()? {
                let rec = row_to_record_without_anchors(row)?;
                list.push((rec, -1.0));
            }
            list
        };
        attach_anchors_batch(&conn, &mut list)?;
        list
    };

    let mut sha_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut ranked: Vec<RecalledMemory> = rows
        .drain(..)
        .map(|(record, bm25_raw)| {
            // SQLite FTS5 bm25() returns negative scores where more-negative is better.
            let bm25_norm = 1.0 / (1.0 + bm25_raw.min(0.0).abs().recip().min(10.0));
            let age_days = ((now - record.updated_at).max(0) as f64) / 86_400_000.0;
            let recency = 1.0 / (1.0 + age_days / 30.0);
            let stale_paths = stale_anchor_paths_cached(cwd, &record.anchors, &mut sha_cache);
            let freshness = if stale_paths.is_empty() { 1.0 } else { 0.45 };
            let score = bm25_norm * record.veracity.weight() * recency * freshness * record.confidence;
            RecalledMemory { record, score, stale_paths }
        })
        .collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
    ranked.truncate(limit.max(1));
    Ok(ranked)
}

/// Read a single memory record by `id` with live anchor validation.
pub fn read_by_id(store: &SessionStore, cwd: &Path, id: &str) -> anyhow::Result<Option<RecalledMemory>> {
    let record = {
        let conn = store.connection();
        conn.query_row(
            "SELECT id, project_key, scope, category, title, body, veracity, confidence,
                    source_session_id, created_at, updated_at, superseded_by
             FROM memories WHERE id = ?1",
            params![id],
            |row| Ok(row_to_record(&conn, row)),
        )
        .optional()?
        .transpose()?
    };
    Ok(record.map(|record| {
        let stale_paths = stale_anchor_paths(cwd, &record.anchors);
        RecalledMemory { record, score: 1.0, stale_paths }
    }))
}

/// Build the compact Project Decision Ledger (`<= 2,000` tokens) injected into
/// user message #1 alongside `<project-digest>` without touching the static
/// system prompt cache.
pub fn build_ledger(store: &SessionStore, cwd: &Path, config_dir: Option<&Path>, include_project_portable: bool) -> Option<String> {
    sync_portable(store, cwd, config_dir, include_project_portable);
    let recalled = recall(store, cwd, "", 16).ok()?;
    if recalled.is_empty() {
        return None;
    }
    let mut out = String::from(OPEN);
    out.push_str("\nProject Decision Ledger (verified facts & conventions; use `tool` with `memory_recall` / `memory_read` for more):\n");
    let mut included = 0usize;
    for item in recalled {
        let mut entry = format!("\n## [{}] {} ({})\n", item.record.category, item.record.title, item.record.veracity.as_str());
        if let Some(tag) = item.staleness_tag() {
            entry.push_str(&tag);
            entry.push('\n');
        }
        if !item.record.anchors.is_empty() {
            let paths: Vec<&str> = item.record.anchors.iter().take(6).map(|a| a.rel_path.as_str()).collect();
            entry.push_str(&format!("anchors: {}\n", paths.join(", ")));
        }
        entry.push_str(item.record.body.trim());
        entry.push('\n');
        let remaining = LEDGER_MAX_CHARS.saturating_sub(out.len() + CLOSE.len() + 2);
        if entry.len() > remaining {
            if remaining < 120 {
                continue;
            }
            let suffix = "\n… (truncated; use memory_read)\n";
            let keep = remaining.saturating_sub(suffix.len());
            let mut end = keep.min(entry.len());
            while end > 0 && !entry.is_char_boundary(end) {
                end -= 1;
            }
            entry.truncate(end);
            entry.push_str(suffix);
        }
        out.push_str(&entry);
        included += 1;
    }
    if included == 0 {
        return None;
    }
    out.push_str(CLOSE);
    Some(out)
}

fn row_to_record_without_anchors(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    Ok(MemoryRecord {
        id: row.get(0)?,
        project_key: row.get(1)?,
        scope: row.get(2)?,
        category: row.get(3)?,
        title: row.get(4)?,
        body: row.get(5)?,
        veracity: Veracity::from_str_lossy(&row.get::<_, String>(6)?),
        confidence: row.get(7)?,
        source_session_id: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        superseded_by: row.get(11)?,
        anchors: Vec::new(),
    })
}

fn attach_anchors_batch(conn: &Connection, records: &mut [(MemoryRecord, f64)]) -> rusqlite::Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; records.len()].join(", ");
    let sql = format!(
        "SELECT memory_id, rel_path, symbol_hint, git_blob_sha FROM memory_anchors WHERE memory_id IN ({placeholders}) ORDER BY rel_path"
    );
    let mut stmt = conn.prepare(&sql)?;
    let ids: Vec<&dyn rusqlite::ToSql> = records.iter().map(|(r, _)| &r.id as &dyn rusqlite::ToSql).collect();
    let mut by_id: HashMap<String, Vec<MemoryAnchor>> = HashMap::new();
    let mut rows = stmt.query(ids.as_slice())?;
    while let Some(row) = rows.next()? {
        let mid: String = row.get(0)?;
        by_id.entry(mid).or_default().push(MemoryAnchor { rel_path: row.get(1)?, symbol_hint: row.get(2)?, git_blob_sha: row.get(3)? });
    }
    for (rec, _) in records {
        if let Some(anchors) = by_id.remove(&rec.id) {
            rec.anchors = anchors;
        }
    }
    Ok(())
}

fn row_to_record(conn: &Connection, row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryRecord> {
    let mut rec = row_to_record_without_anchors(row)?;
    rec.anchors = load_anchors(conn, &rec.id)?;
    Ok(rec)
}

fn load_anchors(conn: &Connection, memory_id: &str) -> rusqlite::Result<Vec<MemoryAnchor>> {
    let mut stmt = conn.prepare("SELECT rel_path, symbol_hint, git_blob_sha FROM memory_anchors WHERE memory_id = ?1 ORDER BY rel_path")?;
    let rows =
        stmt.query_map(params![memory_id], |r| Ok(MemoryAnchor { rel_path: r.get(0)?, symbol_hint: r.get(1)?, git_blob_sha: r.get(2)? }))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn build_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(str::trim)
        .filter(|t| t.len() >= 2)
        .take(10)
        .map(|t| format!("\"{t}\"*"))
        .collect();
    if tokens.is_empty() { None } else { Some(tokens.join(" OR ")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::TempDir;

    #[test]
    fn code_anchored_memory_detects_git_blob_sha_staleness_and_respects_ledger_budget() {
        let dir = TempDir::new();
        let db_dir = TempDir::new();
        let store = SessionStore::open(db_dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/combat.rs"), "pub struct Stamina { pub cur: f32 }\n").unwrap();

        let id = apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Add,
                scope: "project",
                category: "architecture",
                title: "Combat Stamina System",
                body: "Stamina lives in src/combat.rs and regenerates after a short delay.",
                veracity: Veracity::VerifiedRun,
                source_session_id: None,
                anchors: &[("src/combat.rs".into(), Some("Stamina".into()))],
            },
        )
        .unwrap();

        // Fresh before file changes.
        let hits = recall(&store, dir.path(), "stamina combat", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record.id, id);
        assert!(!hits[0].is_stale());

        // Modify anchored file -> git blob SHA changes -> staleness detected automatically!
        std::fs::write(dir.path().join("src/combat.rs"), "pub struct Stamina { pub cur: f32, pub max: f32 }\n").unwrap();
        let hits_after = recall(&store, dir.path(), "stamina combat", 5).unwrap();
        assert_eq!(hits_after.len(), 1);
        assert!(hits_after[0].is_stale());
        assert!(hits_after[0].staleness_tag().unwrap().contains("STALE — src/combat.rs changed"));

        // Ledger injection respects <= LEDGER_MAX_CHARS and carries staleness warning.
        let ledger = build_ledger(&store, dir.path(), None, false).expect("ledger");
        assert!(is_memory(&ledger));
        assert!(ledger.len() <= LEDGER_MAX_CHARS);
        assert!(ledger.contains("STALE — src/combat.rs changed"), "{ledger}");
    }

    #[test]
    fn sync_portable_preserves_stale_shas_and_merge_keeps_prior_anchors() {
        let dir = TempDir::new();
        let db_dir = TempDir::new();
        let store = SessionStore::open(db_dir.path()).unwrap();
        std::fs::create_dir_all(dir.path().join(".dove/memory")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "pub fn a() {}\n").unwrap();
        std::fs::write(dir.path().join("src/b.rs"), "pub fn b() {}\n").unwrap();
        std::fs::write(dir.path().join(".dove/memory/architecture.md"), "## Module A\n- anchor: src/a.rs\nModule A handles parsing.\n")
            .unwrap();

        // Untrusted workspace skips `.dove/memory/*.md`.
        sync_portable(&store, dir.path(), None, false);
        assert!(recall(&store, dir.path(), "Module A", 5).unwrap().is_empty());

        // Trusted workspace syncs it and captures initial SHA.
        sync_portable(&store, dir.path(), None, true);
        let first = recall(&store, dir.path(), "Module A", 5).unwrap();
        assert_eq!(first.len(), 1);
        assert!(!first[0].is_stale());

        // Mutate `src/a.rs` and re-run `sync_portable`: existing stale SHA must NOT be overwritten.
        std::fs::write(dir.path().join("src/a.rs"), "pub fn a_v2() {}\n").unwrap();
        sync_portable(&store, dir.path(), None, true);
        let after = recall(&store, dir.path(), "Module A", 5).unwrap();
        assert!(after[0].is_stale(), "re-syncing unchanged portable doc must preserve staleness");

        // Merging a second file keeps `src/a.rs` anchor alongside `src/b.rs`.
        apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Merge,
                scope: "project",
                category: "architecture",
                title: "Module A",
                body: "- `src/b.rs`: b",
                veracity: Veracity::VerifiedRun,
                source_session_id: None,
                anchors: &[("src/b.rs".into(), None)],
            },
        )
        .unwrap();
        let merged = recall(&store, dir.path(), "Module A", 5).unwrap();
        let paths: Vec<&str> = merged[0].record.anchors.iter().map(|a| a.rel_path.as_str()).collect();
        assert!(paths.contains(&"src/a.rs") && paths.contains(&"src/b.rs"), "{paths:?}");
    }

    #[test]
    fn ace_delta_operations_merge_supersede_and_obsolete_cleanly() {
        let dir = TempDir::new();
        let db_dir = TempDir::new();
        let store = SessionStore::open(db_dir.path()).unwrap();

        let id1 = apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Add,
                scope: "project",
                category: "conventions",
                title: "Build",
                body: "Use cargo check.",
                veracity: Veracity::VerifiedRun,
                source_session_id: None,
                anchors: &[],
            },
        )
        .unwrap();
        let id2 = apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Merge,
                scope: "project",
                category: "conventions",
                title: "Build",
                body: "Run cargo test.",
                veracity: Veracity::VerifiedRun,
                source_session_id: None,
                anchors: &[],
            },
        )
        .unwrap();
        assert_eq!(id1, id2);
        let rec = read_by_id(&store, dir.path(), &id1).unwrap().unwrap();
        assert!(rec.record.body.contains("cargo check") && rec.record.body.contains("cargo test"));

        let id3 = apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Supersede,
                scope: "project",
                category: "conventions",
                title: "Build",
                body: "Use cargo nextest.",
                veracity: Veracity::UserStated,
                source_session_id: None,
                anchors: &[],
            },
        )
        .unwrap();
        assert_ne!(id3, id1);
        let hits = recall(&store, dir.path(), "Build", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].record.id, id3);

        apply_delta(
            &store,
            dir.path(),
            MemoryDelta {
                op: DeltaOp::Obsolete,
                scope: "project",
                category: "conventions",
                title: "Build",
                body: "",
                veracity: Veracity::UserStated,
                source_session_id: None,
                anchors: &[],
            },
        )
        .unwrap();
        assert!(recall(&store, dir.path(), "Build", 5).unwrap().is_empty());
    }
}
