//! OpenCode (`~/.local/share/opencode/opencode.db` and legacy JSON `storage/`)
//! session adapter.
//!
//! Opens `opencode.db` strictly read-only so it never modifies OpenCode's WAL
//! or blocks a running OpenCode instance on Windows, macOS, or Linux. Also
//! supports OpenCode's legacy JSON file tree under `storage/{session,message,part}/`.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, anyhow};
use dove_llm::{Content, Cost, StopReason, Usage};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use super::{
    DiscoveredSession, ScanReport, SourceKind, SyncStatus, collect_files, ensure_non_empty, fallback_cwd, fingerprint_bytes,
    make_assistant_message, make_tool_result, make_user_message, normalize_cwd, parse_timestamp_ms, read_text_lossy,
    sanitize_entries_for_replay, summarize_entries,
};
use crate::session::{
    EntryBody,
    store::{ImportSessionSpec, ImportedEntry},
};

pub(crate) fn discover_in(dirs: &[PathBuf], report: &mut ScanReport) {
    for dir in dirs {
        if !dir.exists() {
            continue;
        }
        let db_path = dir.join("opencode.db");
        if db_path.is_file() {
            discover_sqlite_file(&db_path, report);
        }
        let legacy_sessions = dir.join("storage").join("session");
        if legacy_sessions.is_dir() {
            discover_legacy_storage(dir, report);
        }
    }
}

/// True when `path` is a SQLite database containing OpenCode's `session` + `message` tables
/// (and not a Dove database).
pub(crate) fn is_opencode_sqlite(path: &Path) -> bool {
    let Ok(db) = open_readonly(path) else { return false };
    let has = |table: &str| db.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |_| Ok(())).is_ok();
    !has("entries") && has("session") && (has("message") || has("part"))
}

pub(crate) fn discover_sqlite_file(db_path: &Path, report: &mut ScanReport) {
    let db = match open_readonly(db_path) {
        Ok(db) => db,
        Err(err) => {
            report.warnings.push(format!("cannot open OpenCode database {}: {err:#}", db_path.display()));
            return;
        }
    };
    let sessions = match read_sqlite_sessions(&db, db_path) {
        Ok(list) => list,
        Err(err) => {
            log::debug!("skipping OpenCode database {}: {err:#}", db_path.display());
            return;
        }
    };
    for spec in sessions {
        let (message_count, first_prompt, model) = summarize_entries(&spec.entries);
        if message_count == 0 {
            continue;
        }
        report.sessions.push(DiscoveredSession {
            source: SourceKind::OpenCode,
            source_id: spec.source_id,
            source_path: db_path.to_path_buf(),
            cwd: spec.cwd,
            title: spec.title,
            first_prompt,
            model,
            created_at: spec.created_at,
            updated_at: spec.updated_at,
            message_count,
            fingerprint: spec.fingerprint,
            sync_status: SyncStatus::New,
        });
    }
}

pub(crate) fn parse_discovered(session: &DiscoveredSession) -> anyhow::Result<ImportSessionSpec> {
    if session.source_path.is_file() && super::is_sqlite_file(&session.source_path) {
        let db = open_readonly(&session.source_path)?;
        let specs = read_sqlite_sessions(&db, &session.source_path)?;
        specs
            .into_iter()
            .find(|s| s.source_id == session.source_id)
            .ok_or_else(|| anyhow!("OpenCode session {} not found in {}", session.source_id, session.source_path.display()))
    } else {
        parse_legacy_session(&session.source_path, &session.source_id)
    }
}

fn open_readonly(path: &Path) -> anyhow::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags).with_context(|| format!("opening {}", path.display()))?;
    let _ = db.busy_timeout(Duration::from_secs(2));
    let _ = db.pragma_update(None, "query_only", true);
    Ok(db)
}

fn column_names(db: &Connection, table: &str) -> Vec<String> {
    let Ok(mut stmt) = db.prepare(&format!("PRAGMA table_info({table})")) else { return Vec::new() };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) else { return Vec::new() };
    rows.filter_map(Result::ok).collect()
}

fn read_sqlite_sessions(db: &Connection, db_path: &Path) -> anyhow::Result<Vec<ImportSessionSpec>> {
    let sess_cols = column_names(db, "session");
    let msg_cols = column_names(db, "message");
    let part_cols = column_names(db, "part");
    if sess_cols.is_empty() || msg_cols.is_empty() {
        return Ok(Vec::new());
    }

    // Map project_id -> worktree when the `project` table exists.
    let mut projects: HashMap<String, String> = HashMap::new();
    let proj_cols = column_names(db, "project");
    if proj_cols.iter().any(|c| c == "id")
        && proj_cols.iter().any(|c| c == "worktree")
        && let Ok(mut stmt) = db.prepare("SELECT id, worktree FROM project")
        && let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
    {
        for row in rows.flatten() {
            if let (id, Some(wt)) = row
                && !wt.trim().is_empty()
            {
                projects.insert(id, wt);
            }
        }
    }

    let has_col = |cols: &[String], name: &str| cols.iter().any(|c| c == name);
    let col_expr = |cols: &[String], name: &'static str, fallback: &'static str| if has_col(cols, name) { name } else { fallback };

    let query = format!(
        "SELECT id, {}, {}, {}, {}, {} FROM session ORDER BY {} DESC",
        col_expr(&sess_cols, "project_id", "NULL"),
        col_expr(&sess_cols, "directory", "NULL"),
        col_expr(&sess_cols, "title", "NULL"),
        col_expr(&sess_cols, "time_created", "0"),
        col_expr(&sess_cols, "time_updated", "0"),
        col_expr(&sess_cols, "time_updated", "id"),
    );

    let mut stmt = db.prepare(&query)?;
    let raw_sessions: Vec<(String, Option<String>, Option<String>, Option<String>, i64, i64)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.filter_map(Result::ok).collect();

    // Load all parts grouped by message_id in one pass.
    let mut parts_by_msg: HashMap<String, Vec<(String, i64, Value)>> = HashMap::new();
    if !part_cols.is_empty() && has_col(&part_cols, "message_id") && has_col(&part_cols, "data") {
        let p_order = if has_col(&part_cols, "time_created") { "time_created ASC, id ASC" } else { "id ASC" };
        let p_ts = col_expr(&part_cols, "time_created", "0");
        let p_query = format!("SELECT id, message_id, {p_ts}, data FROM part ORDER BY {p_order}");
        if let Ok(mut pstmt) = db.prepare(&p_query)
            && let Ok(rows) =
                pstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)))
        {
            for row in rows.flatten() {
                let (pid, mid, ts, data_str) = row;
                if let Ok(val) = serde_json::from_str::<Value>(&data_str) {
                    parts_by_msg.entry(mid).or_default().push((pid, ts, val));
                }
            }
        }
    }

    let m_ts = col_expr(&msg_cols, "time_created", "0");
    let m_order = if has_col(&msg_cols, "time_created") { "time_created ASC, id ASC" } else { "id ASC" };
    let m_query = format!("SELECT id, {m_ts}, data FROM message WHERE session_id = ?1 ORDER BY {m_order}");
    let mut mstmt = db.prepare(&m_query)?;

    let mut out = Vec::new();
    for (sid, project_id, directory, title, time_created, time_updated) in raw_sessions {
        let raw_msgs: Vec<(String, i64, Value)> = mstmt
            .query_map([&sid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?
            .filter_map(Result::ok)
            .filter_map(|(mid, ts, data_str)| serde_json::from_str::<Value>(&data_str).ok().map(|v| (mid, ts, v)))
            .collect();
        if raw_msgs.is_empty() {
            continue;
        }

        let cwd = directory
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| project_id.as_deref().and_then(|pid| projects.get(pid).map(String::as_str)))
            .map(normalize_cwd)
            .unwrap_or_else(fallback_cwd);

        if let Ok(spec) = build_opencode_spec(
            sid,
            db_path.to_path_buf(),
            cwd,
            title.filter(|t| !t.trim().is_empty()),
            time_created,
            time_updated,
            &raw_msgs,
            &parts_by_msg,
        ) {
            out.push(spec);
        }
    }
    Ok(out)
}

fn discover_legacy_storage(root: &Path, report: &mut ScanReport) {
    let session_root = root.join("storage").join("session");
    let mut files = Vec::new();
    collect_files(&session_root, &["json"], 4, &mut files);
    for file in files {
        let Ok(raw) = read_text_lossy(&file) else { continue };
        let Ok(doc) = serde_json::from_str::<Value>(&raw) else { continue };
        let Some(sid) = doc.get("id").and_then(Value::as_str) else { continue };
        if let Ok(spec) = parse_legacy_session(root, sid) {
            let (message_count, first_prompt, model) = summarize_entries(&spec.entries);
            if message_count == 0 {
                continue;
            }
            report.sessions.push(DiscoveredSession {
                source: SourceKind::OpenCode,
                source_id: spec.source_id,
                source_path: root.to_path_buf(),
                cwd: spec.cwd,
                title: spec.title,
                first_prompt,
                model,
                created_at: spec.created_at,
                updated_at: spec.updated_at,
                message_count,
                fingerprint: spec.fingerprint,
                sync_status: SyncStatus::New,
            });
        }
    }
}

fn parse_legacy_session(root: &Path, session_id: &str) -> anyhow::Result<ImportSessionSpec> {
    let storage = root.join("storage");
    let mut session_doc: Option<Value> = None;
    let mut files = Vec::new();
    collect_files(&storage.join("session"), &["json"], 4, &mut files);
    for f in files {
        if f.file_stem().and_then(|s| s.to_str()) == Some(session_id)
            && let Ok(text) = read_text_lossy(&f)
            && let Ok(val) = serde_json::from_str::<Value>(&text)
        {
            session_doc = Some(val);
            break;
        }
    }
    let session_doc = session_doc.ok_or_else(|| anyhow!("legacy OpenCode session {session_id} not found"))?;
    let cwd = session_doc
        .get("directory")
        .or_else(|| session_doc.get("cwd"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(normalize_cwd)
        .unwrap_or_else(fallback_cwd);
    let title = session_doc.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    let created = session_doc.get("time").and_then(|t| t.get("created")).and_then(parse_timestamp_ms).unwrap_or(0);
    let updated = session_doc.get("time").and_then(|t| t.get("updated")).and_then(parse_timestamp_ms).unwrap_or(created);

    let msg_dir = storage.join("message").join(session_id);
    let mut raw_msgs: Vec<(String, i64, Value)> = Vec::new();
    if let Ok(read) = fs::read_dir(&msg_dir) {
        for entry in read.filter_map(Result::ok) {
            let p = entry.path();
            if p.extension().is_some_and(|e| e == "json")
                && let Ok(text) = read_text_lossy(&p)
                && let Ok(val) = serde_json::from_str::<Value>(&text)
                && let Some(mid) = val.get("id").and_then(Value::as_str)
            {
                let ts = val.get("time").and_then(|t| t.get("created")).and_then(parse_timestamp_ms).unwrap_or(created);
                raw_msgs.push((mid.to_owned(), ts, val));
            }
        }
    }
    raw_msgs.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut parts_by_msg: HashMap<String, Vec<(String, i64, Value)>> = HashMap::new();
    for (mid, _, _) in &raw_msgs {
        let pdir = storage.join("part").join(mid);
        if let Ok(read) = fs::read_dir(&pdir) {
            let mut list = Vec::new();
            for entry in read.filter_map(Result::ok) {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "json")
                    && let Ok(text) = read_text_lossy(&p)
                    && let Ok(val) = serde_json::from_str::<Value>(&text)
                {
                    let pid = val.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let ts = val.get("time").and_then(|t| t.get("start")).and_then(parse_timestamp_ms).unwrap_or(0);
                    list.push((pid, ts, val));
                }
            }
            list.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            parts_by_msg.insert(mid.clone(), list);
        }
    }

    build_opencode_spec(session_id.to_owned(), root.to_path_buf(), cwd, title, created, updated, &raw_msgs, &parts_by_msg)
}

#[allow(clippy::too_many_arguments)]
fn build_opencode_spec(
    session_id: String,
    source_path: PathBuf,
    cwd: PathBuf,
    title: Option<String>,
    time_created: i64,
    time_updated: i64,
    raw_msgs: &[(String, i64, Value)],
    parts_by_msg: &HashMap<String, Vec<(String, i64, Value)>>,
) -> anyhow::Result<ImportSessionSpec> {
    let mut fp_buf = String::new();
    fp_buf.push_str(&session_id);
    fp_buf.push(':');
    fp_buf.push_str(&time_updated.to_string());

    let mut entries: Vec<ImportedEntry> = Vec::new();
    let mut last_id: Option<String> = None;
    let mut seq: usize = 0;

    for (mid, mts, mdata) in raw_msgs {
        fp_buf.push('|');
        fp_buf.push_str(mid);
        let role = mdata.get("role").and_then(Value::as_str).unwrap_or_default();
        let ts = mdata.get("time").and_then(|t| t.get("created")).and_then(parse_timestamp_ms).unwrap_or(*mts);
        let parts = parts_by_msg.get(mid).map(Vec::as_slice).unwrap_or(&[]);

        if role == "user" {
            let mut content = Vec::new();
            for (pid, _, p) in parts {
                fp_buf.push(',');
                fp_buf.push_str(pid);
                if p.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = p.get("text").and_then(Value::as_str)
                    && !text.trim().is_empty()
                {
                    content.push(Content::Text { text: text.to_owned(), text_signature: None });
                }
            }
            if content.is_empty()
                && let Some(text) = mdata.get("content").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
            {
                content.push(Content::Text { text: text.to_owned(), text_signature: None });
            }
            if !content.is_empty() {
                seq += 1;
                let id = format!("oc-{seq}");
                entries.push(ImportedEntry {
                    id: id.clone(),
                    parent_id: last_id.clone(),
                    created_at: ts,
                    body: EntryBody::Message { message: make_user_message(content, ts) },
                });
                last_id = Some(id);
            }
        } else if role == "assistant" {
            let provider = mdata.get("providerID").or_else(|| mdata.get("provider")).and_then(Value::as_str).unwrap_or_default();
            let model = mdata.get("modelID").or_else(|| mdata.get("model")).and_then(Value::as_str).unwrap_or("opencode");
            let usage = parse_opencode_usage(mdata.get("tokens"));

            let mut current_blocks: Vec<Content> = Vec::new();
            let mut deferred_results: Vec<(String, String, Vec<Content>, bool)> = Vec::new();

            let flush_assistant = |blocks: &mut Vec<Content>,
                                   results: &mut Vec<(String, String, Vec<Content>, bool)>,
                                   entries: &mut Vec<ImportedEntry>,
                                   last_id: &mut Option<String>,
                                   seq: &mut usize| {
                if !blocks.is_empty() {
                    let content = std::mem::take(blocks);
                    let has_tools = content.iter().any(|b| matches!(b, Content::ToolCall { .. }));
                    let stop = if has_tools { StopReason::ToolUse } else { StopReason::Stop };
                    let msg = make_assistant_message(content, provider, model, None, usage.clone(), stop, ts);
                    *seq += 1;
                    let id = format!("oc-{seq}");
                    entries.push(ImportedEntry {
                        id: id.clone(),
                        parent_id: last_id.clone(),
                        created_at: ts,
                        body: EntryBody::Message { message: msg },
                    });
                    *last_id = Some(id);
                }
                for (call_id, tool_name, result_content, is_error) in results.drain(..) {
                    *seq += 1;
                    let id = format!("oc-{seq}");
                    entries.push(ImportedEntry {
                        id: id.clone(),
                        parent_id: last_id.clone(),
                        created_at: ts,
                        body: EntryBody::Message { message: make_tool_result(call_id, tool_name, result_content, is_error, ts) },
                    });
                    *last_id = Some(id);
                }
            };

            for (pid, _, p) in parts {
                fp_buf.push(',');
                fp_buf.push_str(pid);
                match p.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text" => {
                        if let Some(text) = p.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            if !deferred_results.is_empty() {
                                flush_assistant(&mut current_blocks, &mut deferred_results, &mut entries, &mut last_id, &mut seq);
                            }
                            current_blocks.push(Content::Text { text: text.to_owned(), text_signature: None });
                        }
                    }
                    "reasoning" => {
                        if let Some(thinking) = p.get("text").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            current_blocks.push(Content::Thinking { thinking: thinking.to_owned(), thinking_signature: None });
                        }
                    }
                    "tool" => {
                        let call_id = p.get("callID").or_else(|| p.get("id")).and_then(Value::as_str).unwrap_or(pid).to_owned();
                        let tool_name = p.get("tool").and_then(Value::as_str).unwrap_or("tool").to_owned();
                        let state = p.get("state").and_then(Value::as_object);
                        let arguments = state.and_then(|s| s.get("input")).cloned().unwrap_or_else(|| json!({}));
                        current_blocks.push(Content::ToolCall {
                            id: call_id.clone(),
                            name: tool_name.clone(),
                            arguments,
                            thought_signature: None,
                        });
                        let is_error = state.and_then(|s| s.get("status")).and_then(Value::as_str) == Some("error");
                        let output_text = state
                            .and_then(|s| s.get("output").or_else(|| s.get("error")))
                            .map(|v| match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        let result_blocks = if output_text.is_empty() {
                            Vec::new()
                        } else {
                            vec![Content::Text { text: output_text, text_signature: None }]
                        };
                        deferred_results.push((call_id, tool_name, result_blocks, is_error));
                    }
                    _ => {}
                }
            }

            flush_assistant(&mut current_blocks, &mut deferred_results, &mut entries, &mut last_id, &mut seq);
        }
    }

    ensure_non_empty(&entries, &source_path)?;
    sanitize_entries_for_replay(&mut entries);

    let created = if time_created > 0 { time_created } else { entries[0].created_at };
    let updated = if time_updated > 0 { time_updated } else { entries.last().map_or(created, |e| e.created_at) };

    Ok(ImportSessionSpec {
        source: SourceKind::OpenCode.id().to_owned(),
        source_id: session_id,
        source_path: Some(source_path),
        cwd,
        title,
        title_auto: true,
        created_at: created,
        updated_at: updated,
        fingerprint: fingerprint_bytes(fp_buf.as_bytes()),
        leaf_id: last_id,
        entries,
        approval_mode: None,
        exclude_imported_usage: true,
        preferred_session_id: None,
    })
}

fn parse_opencode_usage(val: Option<&Value>) -> Usage {
    let Some(obj) = val.and_then(Value::as_object) else { return Usage::default() };
    let cache = obj.get("cache").and_then(Value::as_object);
    Usage {
        input: obj.get("input").and_then(Value::as_u64).unwrap_or(0),
        output: obj.get("output").and_then(Value::as_u64).unwrap_or(0),
        cache_read: cache.and_then(|c| c.get("read")).and_then(Value::as_u64).unwrap_or(0),
        cache_write: cache.and_then(|c| c.get("write")).and_then(Value::as_u64).unwrap_or(0),
        cache_write_1h: 0,
        reasoning: obj.get("reasoning").and_then(Value::as_u64),
        cost: Cost::default(),
        estimated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::testing::TempDir;

    #[test]
    fn reads_opencode_sqlite_sessions_messages_and_tool_parts() {
        let dir = TempDir::new();
        let db_path = dir.path().join("opencode.db");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT);
             CREATE TABLE session (id TEXT PRIMARY KEY, project_id TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO project VALUES ('proj1', '/work/opencode-repo');
             INSERT INTO session VALUES ('ses_oc_1', 'proj1', 'Add dark mode', 1765000000000, 1765000005000);
             INSERT INTO message VALUES ('msg_1', 'ses_oc_1', 1765000001000, '{\"role\":\"user\"}');
             INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_oc_1', 1765000001000, '{\"type\":\"text\",\"text\":\"Toggle dark theme\"}');
             INSERT INTO message VALUES ('msg_2', 'ses_oc_1', 1765000002000, '{\"role\":\"assistant\",\"providerID\":\"openai\",\"modelID\":\"gpt-5\"}');
             INSERT INTO part VALUES ('prt_2', 'msg_2', 'ses_oc_1', 1765000002000, '{\"type\":\"tool\",\"callID\":\"tc1\",\"tool\":\"read\",\"state\":{\"status\":\"completed\",\"input\":{\"path\":\"theme.css\"},\"output\":\":root {}\"}}');
             INSERT INTO part VALUES ('prt_3', 'msg_2', 'ses_oc_1', 1765000003000, '{\"type\":\"text\",\"text\":\"Updated theme.css.\"}');",
        )
        .unwrap();
        drop(db);

        let mut report = ScanReport::default();
        discover_in(&[dir.path().to_path_buf()], &mut report);
        assert_eq!(report.sessions.len(), 1);
        assert_eq!(report.sessions[0].title.as_deref(), Some("Add dark mode"));
        assert_eq!(report.sessions[0].cwd, PathBuf::from("/work/opencode-repo"));
        let spec = parse_discovered(&report.sessions[0]).unwrap();
        // user + assistant(tool_call) + tool_result + assistant(text)
        assert_eq!(spec.entries.len(), 4);
    }
}
