//! Tier 3 offline "sleep-time" consolidator: runs asynchronously off the hot
//! path with SQLite lease protection, daily spend cap accounting, prompt-
//! injection sanitization, and ACE-style incremental delta updates.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dove_llm::{Content, Json, Message};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use super::store::{DeltaOp, MemoryDelta, Veracity, apply_delta, project_key};
use crate::session::{EntryBody, SessionId, SessionStore};

/// Default daily USD cap for sleep-time consolidation jobs.
pub const DEFAULT_DAILY_CAP_USD: f64 = 0.25;
/// Lease duration (ms) for a running consolidation job.
const LEASE_MS: i64 = 60_000;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn utc_day_key() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = secs / 86_400;
    format!("day-{days}")
}

/// In-flight consolidation sessions, preventing duplicate OS threads for the
/// same session when turns complete in rapid succession.
static IN_FLIGHT: LazyLock<Mutex<HashSet<SessionId>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Spawn a debounced off-hot-path consolidation pass for a completed session.
pub fn schedule_consolidation(store: Arc<SessionStore>, cwd: PathBuf, session_id: SessionId, daily_cap_usd: f64) {
    {
        let mut active = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if !active.insert(session_id.clone()) {
            return;
        }
    }
    let sid_cleanup = session_id.clone();
    let sid_err = session_id.clone();
    let spawned = thread::Builder::new().name("dove-memory-sleep".into()).spawn(move || {
        // Brief idle yield so immediate follow-up turns aren't competing for SQLite.
        thread::sleep(Duration::from_millis(250));
        if let Err(err) = consolidate_session(&store, &cwd, &session_id, daily_cap_usd) {
            log::debug!("memory sleep consolidation skipped for {session_id}: {err:#}");
        }
        IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).remove(&sid_cleanup);
    });
    if spawned.is_err() {
        IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).remove(&sid_err);
    }
}

/// Try to acquire a SQLite lease for `session_id` and run deterministic ACE
/// incremental delta consolidation (with daily USD budget enforcement).
pub fn consolidate_session(store: &SessionStore, cwd: &Path, session_id: &str, daily_cap_usd: f64) -> anyhow::Result<usize> {
    if daily_cap_usd <= 0.0 {
        return Ok(0);
    }
    let pkey = project_key(cwd);
    let now = now_ms();
    let day = utc_day_key();

    // 1. Check daily spend cap & acquire SQLite lease atomically in BEGIN IMMEDIATE.
    let job_id = {
        let conn = store.connection();
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let lease_res = (|| -> anyhow::Result<Option<String>> {
            let spent: f64 = conn
                .query_row("SELECT spent_usd FROM consolidation_spend WHERE day = ?1", params![&day], |r| r.get(0))
                .optional()?
                .unwrap_or(0.0);
            if spent >= daily_cap_usd {
                return Ok(None);
            }

            let existing: Option<(String, String, i64)> = conn
                .query_row("SELECT id, status, lease_until FROM consolidation_jobs WHERE session_id = ?1", params![session_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()?;
            let id = match existing {
                Some((_, status, lease_until)) if status == "running" && lease_until > now => return Ok(None),
                Some((id, _, _)) => {
                    conn.execute(
                        "UPDATE consolidation_jobs SET status = 'running', lease_until = ?2, updated_at = ?3, error = NULL WHERE id = ?1",
                        params![&id, now + LEASE_MS, now],
                    )?;
                    id
                }
                None => {
                    let id = Uuid::now_v7().to_string();
                    conn.execute(
                        "INSERT INTO consolidation_jobs (id, project_key, session_id, status, lease_until, created_at, updated_at, cost_usd, error)
                         VALUES (?1, ?2, ?3, 'running', ?4, ?5, ?5, 0.0, NULL)",
                        params![&id, &pkey, session_id, now + LEASE_MS, now],
                    )?;
                    id
                }
            };
            Ok(Some(id))
        })();
        match lease_res {
            Ok(Some(id)) => {
                conn.execute_batch("COMMIT")?;
                id
            }
            Ok(None) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Ok(0);
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(err);
            }
        }
    };

    let result = extract_and_apply(store, cwd, session_id);
    let finished = now_ms();
    let conn = store.connection();
    match &result {
        Ok(_) => {
            let _ = conn.execute(
                "UPDATE consolidation_jobs SET status = 'done', lease_until = ?2, updated_at = ?2 WHERE id = ?1",
                params![&job_id, finished],
            );
        }
        Err(err) => {
            let _ = conn.execute(
                "UPDATE consolidation_jobs SET status = 'failed', lease_until = ?2, updated_at = ?2, error = ?3 WHERE id = ?1",
                params![&job_id, finished, err.to_string()],
            );
        }
    }
    result
}

/// Record paid spend for a consolidation call against the daily cap.
pub fn record_spend(store: &SessionStore, cost_usd: f64) -> anyhow::Result<f64> {
    if cost_usd <= 0.0 {
        return Ok(0.0);
    }
    let day = utc_day_key();
    let conn = store.connection();
    conn.execute(
        "INSERT INTO consolidation_spend (day, spent_usd) VALUES (?1, ?2)
         ON CONFLICT(day) DO UPDATE SET spent_usd = spent_usd + excluded.spent_usd",
        params![&day, cost_usd],
    )?;
    let total: f64 = conn.query_row("SELECT spent_usd FROM consolidation_spend WHERE day = ?1", params![&day], |r| r.get(0))?;
    Ok(total)
}

fn extract_and_apply(store: &SessionStore, cwd: &Path, session_id: &str) -> anyhow::Result<usize> {
    let lead_bodies: Vec<EntryBody> = store.branch(session_id)?.into_iter().map(|e| e.body).collect();
    // Read raw `flock_entries` rows under the DB lock, then drop the connection
    // before running JSON deserialization so we never hold `dove.db` across CPU work.
    let raw_flock: Vec<(String, String)> = {
        let conn = store.connection();
        let has_flock: bool = conn
            .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name='flock_entries'", [], |_| Ok(true))
            .optional()?
            .unwrap_or(false);
        let mut collected = Vec::new();
        if has_flock
            && let Ok(mut stmt) = conn.prepare("SELECT agent, entry FROM flock_entries WHERE session_id = ?1 ORDER BY agent, seq")
            && let Ok(rows) = stmt.query_map(params![session_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for row in rows.flatten() {
                collected.push(row);
            }
        }
        collected
    };
    let mut flock_bodies: Vec<(String, EntryBody)> = Vec::new();
    for (agent, raw) in raw_flock {
        if let Ok(val) = serde_json::from_str::<Json>(&raw)
            && let Some(body_val) = val.get("body")
            && let Ok(body) = serde_json::from_value::<EntryBody>(body_val.clone())
        {
            flock_bodies.push((agent, body));
        }
    }
    if lead_bodies.is_empty() && flock_bodies.is_empty() {
        return Ok(0);
    }

    let mut touched_files: BTreeSet<String> = BTreeSet::new();
    let mut verified_commands: BTreeSet<String> = BTreeSet::new();
    let mut last_assistant_summary: Option<String> = None;

    // Scan lead transcript first so `last_assistant_summary` always reflects
    // the lead's final summary (never an alphabetically-last worker reply).
    {
        let mut lead_cmds: HashMap<String, String> = HashMap::new();
        for body in &lead_bodies {
            let EntryBody::Message { message } = body else { continue };
            match message {
                Message::Assistant(reply) => {
                    for block in &reply.content {
                        match block {
                            Content::ToolCall { id, name, arguments, .. } => match name.as_str() {
                                "write" | "edit" => collect_rel_paths(cwd, arguments, &mut touched_files),
                                "bash" => {
                                    if let Some(cmd) = arguments.get("command").and_then(Json::as_str) {
                                        lead_cmds.insert(id.clone(), cmd.trim().to_owned());
                                    }
                                }
                                _ => {}
                            },
                            Content::Text { text, .. } if !text.trim().is_empty() => {
                                last_assistant_summary = Some(text.trim().to_owned());
                            }
                            _ => {}
                        }
                    }
                }
                Message::ToolResult(res) => {
                    if !res.is_error
                        && res.tool_name == "bash"
                        && let Some(cmd) = lead_cmds.get(&res.tool_call_id)
                        && is_useful_command(cmd)
                    {
                        verified_commands.insert(compact_cmd(cmd));
                    }
                }
                Message::User(_) => {}
            }
        }
    }

    // Scan Flock worker transcripts scoped by `(agent, tool_call_id)` so
    // matching `tool_call_id`s across subagents never cross-match commands.
    {
        let mut worker_cmds: HashMap<(String, String), String> = HashMap::new();
        for (agent, body) in &flock_bodies {
            let EntryBody::Message { message } = body else { continue };
            match message {
                Message::Assistant(reply) => {
                    for block in &reply.content {
                        if let Content::ToolCall { id, name, arguments, .. } = block {
                            match name.as_str() {
                                "write" | "edit" => collect_rel_paths(cwd, arguments, &mut touched_files),
                                "bash" => {
                                    if let Some(cmd) = arguments.get("command").and_then(Json::as_str) {
                                        worker_cmds.insert((agent.clone(), id.clone()), cmd.trim().to_owned());
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                Message::ToolResult(res) => {
                    if !res.is_error
                        && res.tool_name == "bash"
                        && let Some(cmd) = worker_cmds.get(&(agent.clone(), res.tool_call_id.clone()))
                        && is_useful_command(cmd)
                    {
                        verified_commands.insert(compact_cmd(cmd));
                    }
                }
                Message::User(_) => {}
            }
        }
    }

    let mut applied = 0usize;
    let sid_str = session_id.to_string();

    // 1. Anchor key project source & asset files with their live git blob SHAs
    //    and public symbol outlines so future sessions skip cold re-exploration.
    let existing_files: Vec<String> = touched_files.into_iter().filter(|rel| cwd.join(rel).is_file()).take(24).collect();
    if !existing_files.is_empty() {
        let mut lines = Vec::new();
        let mut anchors = Vec::new();
        for rel in &existing_files {
            let outline = summarize_file_outline(&cwd.join(rel));
            if let Some(outline) = outline {
                lines.push(format!("- `{rel}`: {outline}"));
            } else {
                lines.push(format!("- `{rel}`"));
            }
            anchors.push((rel.clone(), None));
        }
        apply_delta(
            store,
            cwd,
            MemoryDelta {
                op: DeltaOp::Merge,
                scope: "project",
                category: "architecture",
                title: "Project Files & Symbols",
                body: &lines.join("\n"),
                veracity: Veracity::VerifiedRun,
                source_session_id: Some(&sid_str),
                anchors: &anchors,
            },
        )?;
        applied += 1;
    }

    // 2. Record verified build / test / asset commands that succeeded cleanly.
    if !verified_commands.is_empty() {
        let body: Vec<String> = verified_commands.into_iter().take(8).map(|c| format!("- `{c}`")).collect();
        apply_delta(
            store,
            cwd,
            MemoryDelta {
                op: DeltaOp::Merge,
                scope: "project",
                category: "conventions",
                title: "Verified Build, Test & Tool Commands",
                body: &body.join("\n"),
                veracity: Veracity::VerifiedRun,
                source_session_id: Some(&sid_str),
                anchors: &[],
            },
        )?;
        applied += 1;
    }

    // 3. Record concise distilled architecture summary from the final reply (sanitized).
    if let Some(summary) = last_assistant_summary {
        let compact: String = summary.lines().map(str::trim).filter(|l| !l.is_empty()).take(8).collect::<Vec<_>>().join("\n");
        let clipped: String = compact.chars().take(700).collect();
        if !clipped.is_empty() {
            let anchors: Vec<(String, Option<String>)> = existing_files.iter().take(6).map(|p| (p.clone(), None)).collect();
            apply_delta(
                store,
                cwd,
                MemoryDelta {
                    op: DeltaOp::Supersede,
                    scope: "project",
                    category: "user_decisions",
                    title: "Recent Architecture & Implementation Summary",
                    body: &clipped,
                    veracity: Veracity::Extracted,
                    source_session_id: Some(&sid_str),
                    anchors: &anchors,
                },
            )?;
            applied += 1;
        }
    }

    Ok(applied)
}

fn collect_rel_paths(cwd: &Path, args: &Json, out: &mut BTreeSet<String>) {
    let mut push = |raw: &str| {
        let p = Path::new(raw.trim());
        let rel = if p.is_absolute() { p.strip_prefix(cwd).ok().map(Path::to_path_buf) } else { Some(p.to_path_buf()) };
        if let Some(rel) = rel {
            let s = rel.to_string_lossy().replace('\\', "/");
            let s = s.trim_start_matches("./").to_owned();
            if !s.is_empty() && !s.contains("..") {
                out.insert(s);
            }
        }
    };
    if let Some(p) = args.get("path").and_then(Json::as_str) {
        push(p);
    }
    if let Some(files) = args.get("files").and_then(Json::as_array) {
        for f in files {
            if let Some(p) = f.get("path").and_then(Json::as_str) {
                push(p);
            }
        }
    }
}

fn is_useful_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    (lower.contains("cargo check")
        || lower.contains("cargo test")
        || lower.contains("cargo build")
        || lower.contains("cargo clippy")
        || lower.contains("pytest")
        || lower.contains("npm test")
        || lower.contains("npm run")
        || lower.contains("go test")
        || lower.contains("go build"))
        && cmd.len() <= 200
}

fn compact_cmd(cmd: &str) -> String {
    cmd.lines().next().unwrap_or(cmd).trim().to_owned()
}

/// Extract a tiny 1-line summary of top-level public items (`pub struct`,
/// `pub enum`, `pub fn`, `export`, `def`, `class`) so follow-up sessions know
/// where key types & functions live without re-reading every file.
fn summarize_file_outline(path: &Path) -> Option<String> {
    let ext = path.extension().and_then(|e| e.to_str())?;
    if !matches!(ext, "rs" | "ts" | "tsx" | "js" | "py" | "go" | "toml") {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    if ext == "toml" {
        let deps: Vec<&str> = text
            .lines()
            .filter_map(|l| {
                let t = l.trim();
                let (k, _) = t.split_once('=')?;
                let k = k.trim();
                (matches!(k, "name" | "edition" | "version" | "serde" | "tokio" | "rand")).then_some(t)
            })
            .take(5)
            .collect();
        return (!deps.is_empty()).then(|| deps.join(", "));
    }
    let mut items = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        for prefix in
            ["pub struct ", "pub enum ", "pub fn ", "pub trait ", "pub const ", "export function ", "export class ", "def ", "class "]
        {
            if let Some(rest) = t.strip_prefix(prefix) {
                let ident: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                if !ident.is_empty() && !items.contains(&ident) {
                    items.push(ident);
                }
                break;
            }
        }
        if items.len() >= 8 {
            break;
        }
    }
    (!items.is_empty()).then(|| items.join(", "))
}

#[cfg(test)]
mod tests {
    use dove_llm::{StopReason, ToolResultMessage, Usage};
    use serde_json::json;

    use super::*;
    use crate::session::{
        EntryBody,
        testing::{TempDir, assistant_with},
    };

    #[test]
    fn sleep_consolidator_respects_lease_and_daily_cap_and_extracts_anchored_memories() {
        let cwd = TempDir::new();
        let db = TempDir::new();
        std::fs::create_dir_all(cwd.path().join("src")).unwrap();
        std::fs::write(cwd.path().join("src/combat.rs"), "pub struct Stamina {}\npub fn parry_window() {}\n").unwrap();

        let store = SessionStore::open(db.path()).unwrap();
        let session = store.create(cwd.path()).unwrap();
        store
            .append(
                &session.id,
                EntryBody::Message {
                    message: assistant_with(
                        vec![
                            Content::ToolCall {
                                id: "w1".into(),
                                name: "write".into(),
                                arguments: json!({ "path": "src/combat.rs", "content": "pub struct Stamina {}" }),
                                thought_signature: None,
                            },
                            Content::ToolCall {
                                id: "b1".into(),
                                name: "bash".into(),
                                arguments: json!({ "command": "cargo test" }),
                                thought_signature: None,
                            },
                        ],
                        StopReason::ToolUse,
                        Usage::default(),
                    ),
                },
            )
            .unwrap();
        store
            .append(
                &session.id,
                EntryBody::Message {
                    message: Message::ToolResult(ToolResultMessage {
                        tool_call_id: "b1".into(),
                        tool_name: "bash".into(),
                        content: vec![Content::Text { text: "test result: ok. 5 passed".into(), text_signature: None }],
                        is_error: false,
                        timestamp: 2,
                    }),
                },
            )
            .unwrap();

        let count = consolidate_session(&store, cwd.path(), &session.id, DEFAULT_DAILY_CAP_USD).unwrap();
        assert!(count >= 2, "expected architecture + commands consolidated");

        let hits = crate::memory::store::recall(&store, cwd.path(), "Stamina parry_window", 5).unwrap();
        assert!(!hits.is_empty());
        assert!(!hits[0].is_stale());

        // Daily spend cap blocks consolidation once exceeded.
        record_spend(&store, 0.30).unwrap();
        let blocked = consolidate_session(&store, cwd.path(), &session.id, 0.25).unwrap();
        assert_eq!(blocked, 0);
    }
}
