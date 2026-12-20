//! Pi (`~/.pi/agent/sessions`) and Pi-compatible JSONL session tree adapter.
//!
//! Reads append-only JSONL files with a `session` header followed by tree
//! entries (`id` / `parentId`): `message`, `model_change`,
//! `thinking_level_change`, `compaction`, `branch_summary`, `label`, and
//! `title` / `title_change`.
//!
//! Unknown or runtime-only entries never break the tree: every kept entry's
//! `parentId` is walked transitively up to the nearest kept ancestor.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use anyhow::Context as _;
use dove_llm::{Api, Content, Cost, Usage};
use serde_json::Value;

use super::{
    DiscoveredSession, ScanReport, SourceKind, SyncStatus, collect_files, ensure_non_empty, fallback_cwd, file_mtime_ms, fingerprint_bytes,
    make_assistant_message, make_tool_result, make_user_message, normalize_cwd, parse_effort, parse_stop_reason, parse_timestamp_ms,
    read_text_lossy, resolve_kept_parent, sanitize_entries_for_replay, summarize_entries,
};
use crate::session::{
    EntryBody,
    store::{ImportSessionSpec, ImportedEntry},
};

pub(crate) fn discover_in(dirs: &[PathBuf], report: &mut ScanReport) {
    let mut files = Vec::new();
    for dir in dirs {
        if dir.is_dir() {
            collect_files(dir, &["jsonl"], 4, &mut files);
        }
    }
    for file in files {
        discover_file(&file, report);
    }
}

pub(crate) fn discover_file(path: &Path, report: &mut ScanReport) {
    match parse_file(path) {
        Ok(spec) => {
            let (message_count, first_prompt, model) = summarize_entries(&spec.entries);
            if message_count == 0 {
                return;
            }
            report.sessions.push(DiscoveredSession {
                source: SourceKind::Pi,
                source_id: spec.source_id,
                source_path: path.to_path_buf(),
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
        Err(err) => {
            // Empty stub files (created on startup before any prompt) are common;
            // skip quietly unless there was an actual read error.
            log::debug!("skipping pi session {}: {err:#}", path.display());
        }
    }
}

/// Parse a Pi-compatible JSONL session file into an [`ImportSessionSpec`].
pub fn parse_file(path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let text = read_text_lossy(path)?;
    parse_jsonl(&text, path)
}

pub(crate) fn parse_jsonl(text: &str, path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let fingerprint = fingerprint_bytes(text.as_bytes());
    let mtime = file_mtime_ms(path);

    let mut session_id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut title: Option<String> = None;
    let mut title_auto = true;
    let mut created_at: Option<i64> = None;
    let mut updated_at: i64 = 0;

    // Record raw parent links for ALL entries (even skipped ones) so transitive
    // parent resolution never orphans children.
    let mut raw_parents: HashMap<String, Option<String>> = HashMap::new();
    let mut kept_ids: HashSet<String> = HashSet::new();
    let mut entries: Vec<ImportedEntry> = Vec::new();
    let mut last_kept_id: Option<String> = None;
    let mut seq_fallback: usize = 0;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let entry_ts = obj
            .get("timestamp")
            .and_then(parse_timestamp_ms)
            .or_else(|| obj.get("createdAt").and_then(parse_timestamp_ms))
            .or_else(|| obj.get("message").and_then(|m| m.get("timestamp")).and_then(parse_timestamp_ms))
            .unwrap_or(mtime);

        if let Some(id) = obj.get("id").and_then(Value::as_str) {
            let parent = obj.get("parentId").or_else(|| obj.get("parentUuid")).and_then(Value::as_str).map(str::to_owned);
            raw_parents.insert(id.to_owned(), parent);
        }

        match ty {
            "session" => {
                if session_id.is_none() {
                    session_id = obj.get("id").and_then(Value::as_str).map(str::to_owned);
                }
                if let Some(raw_cwd) = obj.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    cwd = Some(normalize_cwd(raw_cwd));
                }
                if let Some(t) = obj.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    title = Some(t.to_owned());
                }
                if created_at.is_none() {
                    created_at = Some(entry_ts);
                }
                updated_at = updated_at.max(entry_ts);
            }
            "title" | "title_change" | "session_info" => {
                if let Some(t) =
                    obj.get("title").or_else(|| obj.get("name")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
                {
                    title = Some(t.to_owned());
                    title_auto = obj.get("source").and_then(Value::as_str) != Some("user");
                }
            }
            "message" => {
                let Some(msg_val) = obj.get("message").and_then(Value::as_object) else { continue };
                let Some(body) = convert_message(msg_val, entry_ts) else { continue };
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("m-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").or_else(|| obj.get("parentUuid")).and_then(Value::as_str).map(str::to_owned);
                let parent_id = match raw_parent.as_deref() {
                    Some(pid) => resolve_kept_parent(Some(pid), &raw_parents, &kept_ids).or_else(|| last_kept_id.clone()),
                    None if obj.get("id").is_none() => last_kept_id.clone(),
                    None => None,
                };
                if created_at.is_none() {
                    created_at = Some(entry_ts);
                }
                updated_at = updated_at.max(entry_ts);
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry { id, parent_id, created_at: entry_ts, body });
            }
            "model_change" => {
                let model = obj.get("model").and_then(Value::as_str).map(str::to_owned).or_else(|| {
                    let provider = obj.get("provider").and_then(Value::as_str)?;
                    let model_id = obj.get("modelId").and_then(Value::as_str)?;
                    Some(format!("{provider}/{model_id}"))
                });
                let Some(model) = model.filter(|m| !m.trim().is_empty()) else { continue };
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("mc-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").and_then(Value::as_str);
                let parent_id = resolve_kept_parent(raw_parent, &raw_parents, &kept_ids).or_else(|| last_kept_id.clone());
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry { id, parent_id, created_at: entry_ts, body: EntryBody::ModelChange { model } });
            }
            "thinking_level_change" => {
                let level_raw = obj.get("thinkingLevel").and_then(Value::as_str).unwrap_or("off");
                let level = if level_raw.eq_ignore_ascii_case("off") { None } else { parse_effort(level_raw) };
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("tl-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").and_then(Value::as_str);
                let parent_id = resolve_kept_parent(raw_parent, &raw_parents, &kept_ids).or_else(|| last_kept_id.clone());
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry { id, parent_id, created_at: entry_ts, body: EntryBody::ThinkingLevelChange { level } });
            }
            "compaction" => {
                let Some(summary) = obj.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else { continue };
                let first_kept = obj
                    .get("firstKeptEntryId")
                    .and_then(Value::as_str)
                    .and_then(|fk| resolve_kept_parent(Some(fk), &raw_parents, &kept_ids))
                    .or_else(|| last_kept_id.clone());
                let Some(first_kept_entry_id) = first_kept else { continue };
                let tokens_before = obj.get("tokensBefore").and_then(Value::as_u64).unwrap_or(0);
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("cmp-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").and_then(Value::as_str);
                let parent_id = resolve_kept_parent(raw_parent, &raw_parents, &kept_ids).or_else(|| last_kept_id.clone());
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry {
                    id,
                    parent_id,
                    created_at: entry_ts,
                    body: EntryBody::Compaction {
                        summary: summary.to_owned(),
                        first_kept_entry_id: first_kept_entry_id.into(),
                        tokens_before,
                    },
                });
            }
            "branch_summary" => {
                let Some(summary) = obj.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else { continue };
                let from_id = obj
                    .get("fromId")
                    .and_then(Value::as_str)
                    .and_then(|fid| resolve_kept_parent(Some(fid), &raw_parents, &kept_ids))
                    .or_else(|| last_kept_id.clone());
                let Some(from_id) = from_id else { continue };
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("bs-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").and_then(Value::as_str);
                let parent_id = resolve_kept_parent(raw_parent, &raw_parents, &kept_ids).or_else(|| last_kept_id.clone());
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry {
                    id,
                    parent_id,
                    created_at: entry_ts,
                    body: EntryBody::BranchSummary { from_id: from_id.into(), summary: summary.to_owned() },
                });
            }
            "label" => {
                let Some(target) = obj.get("targetId").and_then(Value::as_str).filter(|tid| kept_ids.contains(*tid)) else {
                    continue;
                };
                let label = obj.get("label").and_then(Value::as_str).map(str::to_owned);
                let id = obj.get("id").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
                    seq_fallback += 1;
                    format!("lbl-{seq_fallback}")
                });
                let raw_parent = obj.get("parentId").and_then(Value::as_str);
                let parent_id = resolve_kept_parent(raw_parent, &raw_parents, &kept_ids).or_else(|| last_kept_id.clone());
                kept_ids.insert(id.clone());
                last_kept_id = Some(id.clone());
                entries.push(ImportedEntry {
                    id,
                    parent_id,
                    created_at: entry_ts,
                    body: EntryBody::Label { target_id: target.into(), label },
                });
            }
            _ => {
                // Skip tool-internal metadata entries cleanly; parent links walk through them.
            }
        }
    }

    ensure_non_empty(&entries, path)?;
    sanitize_entries_for_replay(&mut entries);

    let source_id =
        session_id.unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned).unwrap_or_else(|| fingerprint.clone()));
    let created = created_at.unwrap_or(mtime);
    let updated = if updated_at > 0 { updated_at } else { created };
    let cwd = cwd.unwrap_or_else(fallback_cwd);

    Ok(ImportSessionSpec {
        source: SourceKind::Pi.id().to_owned(),
        source_id,
        source_path: Some(path.to_path_buf()),
        cwd,
        title,
        title_auto,
        created_at: created,
        updated_at: updated,
        fingerprint,
        leaf_id: last_kept_id,
        entries,
        approval_mode: None,
        exclude_imported_usage: true,
        preferred_session_id: None,
    })
}

fn convert_message(msg: &serde_json::Map<String, Value>, fallback_ts: i64) -> Option<EntryBody> {
    let role = msg.get("role").and_then(Value::as_str)?;
    let ts = msg.get("timestamp").and_then(parse_timestamp_ms).unwrap_or(fallback_ts);
    match role {
        "user" => {
            let content = parse_content_blocks(msg.get("content")?);
            if content.is_empty() {
                return None;
            }
            Some(EntryBody::Message { message: make_user_message(content, ts) })
        }
        "assistant" => {
            let content = parse_content_blocks(msg.get("content")?);
            if content.is_empty() {
                return None;
            }
            let has_tools = content.iter().any(|b| matches!(b, Content::ToolCall { .. }));
            let provider = msg.get("provider").and_then(Value::as_str).unwrap_or_default();
            let model = msg.get("model").and_then(Value::as_str).unwrap_or_default();
            let api = msg.get("api").and_then(Value::as_str).and_then(|s| serde_json::from_value::<Api>(Value::String(s.to_owned())).ok());
            let stop_reason = parse_stop_reason(msg.get("stopReason").and_then(Value::as_str), has_tools);
            let usage = parse_usage(msg.get("usage"));
            Some(EntryBody::Message { message: make_assistant_message(content, provider, model, api, usage, stop_reason, ts) })
        }
        "toolResult" | "tool_result" => {
            let tool_call_id = msg.get("toolCallId").or_else(|| msg.get("tool_call_id")).and_then(Value::as_str)?.to_owned();
            let tool_name = msg.get("toolName").or_else(|| msg.get("tool_name")).and_then(Value::as_str).unwrap_or("tool").to_owned();
            let content = msg.get("content").map(parse_content_blocks).unwrap_or_default();
            let is_error = msg.get("isError").or_else(|| msg.get("is_error")).and_then(Value::as_bool).unwrap_or(false);
            Some(EntryBody::Message { message: make_tool_result(tool_call_id, tool_name, content, is_error, ts) })
        }
        // Skip `developer`, `system`, `custom`, `bashExecution`, etc.
        _ => None,
    }
}

fn parse_content_blocks(val: &Value) -> Vec<Content> {
    match val {
        Value::String(text) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![Content::Text { text: text.clone(), text_signature: None }]
            }
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(obj) = item.as_object() else { continue };
                let ty = obj.get("type").and_then(Value::as_str).unwrap_or_default();
                match ty {
                    "text" => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            out.push(Content::Text { text: text.to_owned(), text_signature: None });
                        }
                    }
                    "thinking" => {
                        if let Some(thinking) = obj.get("thinking").and_then(Value::as_str)
                            && !thinking.is_empty()
                        {
                            out.push(Content::Thinking { thinking: thinking.to_owned(), thinking_signature: None });
                        }
                    }
                    "image" => {
                        if let (Some(data), Some(mime_type)) = (
                            obj.get("data").and_then(Value::as_str),
                            obj.get("mimeType").or_else(|| obj.get("mime_type")).and_then(Value::as_str),
                        ) {
                            out.push(Content::Image { data: data.to_owned(), mime_type: mime_type.to_owned() });
                        }
                    }
                    "toolCall" | "tool_call" | "tool_use" => {
                        if let (Some(id), Some(name)) = (obj.get("id").and_then(Value::as_str), obj.get("name").and_then(Value::as_str)) {
                            let arguments = obj
                                .get("arguments")
                                .or_else(|| obj.get("input"))
                                .cloned()
                                .unwrap_or_else(|| Value::Object(Default::default()));
                            out.push(Content::ToolCall { id: id.to_owned(), name: name.to_owned(), arguments, thought_signature: None });
                        }
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn parse_usage(val: Option<&Value>) -> Usage {
    let Some(obj) = val.and_then(Value::as_object) else { return Usage::default() };
    Usage {
        input: obj.get("input").and_then(Value::as_u64).unwrap_or(0),
        output: obj.get("output").and_then(Value::as_u64).unwrap_or(0),
        cache_read: obj.get("cacheRead").or_else(|| obj.get("cache_read")).and_then(Value::as_u64).unwrap_or(0),
        cache_write: obj.get("cacheWrite").or_else(|| obj.get("cache_write")).and_then(Value::as_u64).unwrap_or(0),
        cache_write_1h: 0,
        reasoning: obj.get("reasoning").and_then(Value::as_u64),
        // Zero cost so external history never inflates Dove spending summaries.
        cost: Cost::default(),
        estimated: false,
    }
}

/// Helper for tests and callers inspecting a single Pi JSONL file directly.
pub fn read_file_checked(path: &Path) -> anyhow::Result<ImportSessionSpec> {
    parse_file(path).with_context(|| format!("parsing Pi session {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionStore, import::ImportOptions, import::import_sessions};
    use dove_llm::Message;

    #[test]
    fn parses_pi_tree_preserving_parents_across_skipped_entries() {
        let jsonl = r#"
{"type":"session","version":3,"id":"pi-ses-1","timestamp":"2026-12-10T10:00:00Z","cwd":"/work/repo"}
{"type":"title","v":1,"title":"Fix parser edge case","source":"auto"}
{"type":"credential_pin","id":"cp1","parentId":null,"timestamp":"2026-12-10T10:00:01Z","provider":"anthropic"}
{"type":"model_change","id":"mc1","parentId":"cp1","timestamp":"2026-12-10T10:00:02Z","model":"anthropic/claude-sonnet-4-5"}
{"type":"session_init","id":"si1","parentId":"mc1","timestamp":"2026-12-10T10:00:03Z","task":"hello"}
{"type":"message","id":"m1","parentId":"si1","timestamp":"2026-12-10T10:00:04Z","message":{"role":"user","content":"Check Cargo.toml","timestamp":1765360804000}}
{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-10T10:00:05Z","message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-5","content":[{"type":"thinking","thinking":"Inspecting","thinkingSignature":"sig-secret"},{"type":"toolCall","id":"call_1","name":"read","arguments":{"path":"Cargo.toml"}}],"stopReason":"toolUse"}}
{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-12-10T10:00:06Z","message":{"role":"toolResult","toolCallId":"call_1","toolName":"read","content":[{"type":"text","text":"[package]"}],"isError":false}}
{"type":"message","id":"m4","parentId":"m3","timestamp":"2026-12-10T10:00:07Z","message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-5","content":[{"type":"text","text":"Looks good!"}],"stopReason":"stop"}}
{"type":"message","id":"dev1","parentId":"m4","timestamp":"2026-12-10T10:00:08Z","message":{"role":"developer","content":[{"type":"text","text":"system reminder"}]}}
"#;
        let spec = parse_jsonl(jsonl, Path::new("/tmp/pi-ses-1.jsonl")).unwrap();
        assert_eq!(spec.source, "pi");
        assert_eq!(spec.source_id, "pi-ses-1");
        assert_eq!(spec.cwd, PathBuf::from("/work/repo"));
        assert_eq!(spec.title.as_deref(), Some("Fix parser edge case"));
        assert_eq!(spec.entries.len(), 5, "model_change + 4 messages; developer & internal entries skipped");
        // m1's parent should resolve transitively across skipped session_init to mc1.
        assert_eq!(spec.entries[1].id, "m1");
        assert_eq!(spec.entries[1].parent_id.as_deref(), Some("mc1"));
        // Thinking signature must be stripped for cross-provider replayability.
        let EntryBody::Message { message: Message::Assistant(a) } = &spec.entries[2].body else { panic!("expected assistant") };
        let Content::Thinking { thinking_signature, .. } = &a.content[0] else { panic!("expected thinking") };
        assert_eq!(thinking_signature, &None);

        // Round-trip through SessionStore and verify context + deduplication.
        let dir = crate::session::testing::TempDir::new();
        let store = SessionStore::open(dir.path()).unwrap();
        let path = dir.path().join("pi.jsonl");
        std::fs::write(&path, jsonl).unwrap();
        let mut scan = ScanReport::default();
        discover_file(&path, &mut scan);
        assert_eq!(scan.sessions.len(), 1);
        let rep = import_sessions(&store, Some(dir.path()), &scan.sessions, &ImportOptions::default());
        assert_eq!(rep.imported, 1);
        assert!(rep.backup_path.is_some());
        let sid = rep.items[0].session_id.as_ref().unwrap();
        let ctx = store.context(sid).unwrap();
        assert_eq!(ctx.messages.len(), 4);
        assert_eq!(ctx.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));

        // Re-importing the exact same session skips it.
        let rep2 = import_sessions(&store, None, &scan.sessions, &ImportOptions::default());
        assert_eq!(rep2.skipped, 1);
        assert_eq!(rep2.imported, 0);
    }
}
