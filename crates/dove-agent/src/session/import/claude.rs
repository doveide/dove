//! Claude Code (`~/.claude/projects/**/*.jsonl`) session adapter.
//!
//! Claude Code stores each session as a JSONL tree keyed by `uuid`/`parentUuid`.
//! Key differences from Dove's model that this adapter normalizes:
//! - Tool results arrive as `tool_result` blocks inside `type: "user"` entries
//!   and are split into Dove [`Message::ToolResult`] entries (with `tool_name`
//!   resolved from the matching assistant `tool_use` block).
//! - Streamed assistant entries sharing the same `message.id` are merged into
//!   a single coherent [`Message::Assistant`] turn.
//! - Sidechains (`isSidechain: true`), meta injections (`isMeta: true`), and
//!   snapshot/telemetry rows are skipped without breaking parent links.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use dove_llm::{Api, Content, Cost, Message, Usage};
use serde_json::Value;

use super::{
    DiscoveredSession, ScanReport, SourceKind, SyncStatus, collect_files, ensure_non_empty, fallback_cwd, file_mtime_ms, fingerprint_bytes,
    make_assistant_message, make_tool_result, make_user_message, normalize_cwd, parse_stop_reason, parse_timestamp_ms, read_text_lossy,
    resolve_kept_parent, sanitize_entries_for_replay, summarize_entries,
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
        // Skip Claude Code subagent sidechain files living in `<session>/subagents/`.
        if file.components().any(|c| c.as_os_str() == "subagents") {
            continue;
        }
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
                source: SourceKind::ClaudeCode,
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
            log::debug!("skipping claude session {}: {err:#}", path.display());
        }
    }
}

/// Parse one Claude Code `.jsonl` transcript into an [`ImportSessionSpec`].
pub fn parse_file(path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let text = read_text_lossy(path)?;
    parse_jsonl(&text, path)
}

pub(crate) fn parse_jsonl(text: &str, path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let fingerprint = fingerprint_bytes(text.as_bytes());
    let mtime = file_mtime_ms(path);

    let mut session_id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut created_at: Option<i64> = None;
    let mut updated_at: i64 = 0;

    let mut raw_parents: HashMap<String, Option<String>> = HashMap::new();
    let mut kept_ids: HashSet<String> = HashSet::new();
    // Map raw Claude UUID -> final kept entry id (when one user entry expands into
    // tool_results + user text, children point to the last emitted entry).
    let mut alias_tail: HashMap<String, String> = HashMap::new();
    // Map Anthropic `message.id` -> index into `entries` so streamed chunks merge.
    let mut assistant_by_msg_id: HashMap<String, usize> = HashMap::new();
    // Map `tool_use.id` -> `tool_use.name` for populating `ToolResultMessage.tool_name`.
    let mut tool_names: HashMap<String, String> = HashMap::new();

    let mut entries: Vec<ImportedEntry> = Vec::new();
    let mut last_kept_id: Option<String> = None;
    let mut synth_seq: usize = 0;

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if session_id.is_none()
            && let Some(sid) = obj.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }
        if cwd.is_none()
            && let Some(raw_cwd) = obj.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
        {
            cwd = Some(normalize_cwd(raw_cwd));
        }

        let ty = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let entry_ts = obj.get("timestamp").and_then(parse_timestamp_ms).unwrap_or(mtime);

        if let Some(uuid) = obj.get("uuid").and_then(Value::as_str) {
            let parent = obj.get("parentUuid").and_then(Value::as_str).map(str::to_owned);
            raw_parents.insert(uuid.to_owned(), parent);
        }

        match ty {
            "custom-title" => {
                if let Some(t) = obj.get("customTitle").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    custom_title = Some(t.to_owned());
                }
                continue;
            }
            "ai-title" => {
                if let Some(t) = obj.get("aiTitle").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    ai_title = Some(t.to_owned());
                }
                continue;
            }
            "user" | "assistant" => {}
            _ => continue,
        }

        if obj.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || obj.get("isMeta").and_then(Value::as_bool) == Some(true)
            || obj.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }

        let Some(msg) = obj.get("message").and_then(Value::as_object) else { continue };
        let uuid = obj.get("uuid").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| {
            synth_seq += 1;
            format!("cl-{synth_seq}")
        });
        let raw_parent = obj.get("parentUuid").and_then(Value::as_str);

        let resolve_parent = |raw_p: Option<&str>,
                              raw_parents: &HashMap<String, Option<String>>,
                              kept: &HashSet<String>,
                              aliases: &HashMap<String, String>,
                              fallback: &Option<String>| {
            if let Some(p) = raw_p {
                if let Some(tail) = aliases.get(p) {
                    return Some(tail.clone());
                }
                if let Some(anc) = resolve_kept_parent(Some(p), raw_parents, kept) {
                    return Some(aliases.get(&anc).cloned().unwrap_or(anc));
                }
            }
            fallback.clone()
        };

        if ty == "assistant" {
            let content = msg.get("content").map(|c| parse_assistant_content(c, &mut tool_names)).unwrap_or_default();
            if content.is_empty() {
                continue;
            }
            let model = msg.get("model").and_then(Value::as_str).unwrap_or("claude");
            let usage = parse_anthropic_usage(msg.get("usage"));
            let has_tools = content.iter().any(|b| matches!(b, Content::ToolCall { .. }));
            let stop_reason = parse_stop_reason(msg.get("stop_reason").and_then(Value::as_str), has_tools);

            if created_at.is_none() {
                created_at = Some(entry_ts);
            }
            updated_at = updated_at.max(entry_ts);

            // Merge streamed chunks sharing the same Anthropic message id.
            if let Some(msg_id) = msg.get("id").and_then(Value::as_str).filter(|s| !s.is_empty())
                && let Some(&idx) = assistant_by_msg_id.get(msg_id)
                && let EntryBody::Message { message: Message::Assistant(existing) } = &mut entries[idx].body
            {
                existing.content.extend(content);
                if has_tools || matches!(stop_reason, dove_llm::StopReason::ToolUse) {
                    existing.stop_reason = dove_llm::StopReason::ToolUse;
                } else {
                    existing.stop_reason = stop_reason;
                }
                existing.usage.input = existing.usage.input.max(usage.input);
                existing.usage.output = existing.usage.output.max(usage.output);
                existing.usage.cache_read = existing.usage.cache_read.max(usage.cache_read);
                existing.usage.cache_write = existing.usage.cache_write.max(usage.cache_write);
                alias_tail.insert(uuid, entries[idx].id.clone());
                continue;
            }

            let parent_id = resolve_parent(raw_parent, &raw_parents, &kept_ids, &alias_tail, &last_kept_id);
            let message = make_assistant_message(content, "anthropic", model, Some(Api::AnthropicMessages), usage, stop_reason, entry_ts);
            let idx = entries.len();
            if let Some(msg_id) = msg.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                assistant_by_msg_id.insert(msg_id.to_owned(), idx);
            }
            kept_ids.insert(uuid.clone());
            alias_tail.insert(uuid.clone(), uuid.clone());
            last_kept_id = Some(uuid.clone());
            entries.push(ImportedEntry { id: uuid, parent_id, created_at: entry_ts, body: EntryBody::Message { message } });
        } else {
            // `user` entry: may contain tool_result blocks, plain user text/images, or both.
            let Some(content_val) = msg.get("content") else { continue };
            let (tool_results, user_blocks) = split_claude_user_content(content_val, &tool_names);
            if tool_results.is_empty() && user_blocks.is_empty() {
                continue;
            }
            if created_at.is_none() {
                created_at = Some(entry_ts);
            }
            updated_at = updated_at.max(entry_ts);

            let mut current_parent = resolve_parent(raw_parent, &raw_parents, &kept_ids, &alias_tail, &last_kept_id);
            let mut tail_id: Option<String> = None;

            for (i, (call_id, tool_name, result_content, is_error)) in tool_results.into_iter().enumerate() {
                let id = if user_blocks.is_empty() && i == 0 { uuid.clone() } else { format!("{uuid}-tr-{i}") };
                kept_ids.insert(id.clone());
                entries.push(ImportedEntry {
                    id: id.clone(),
                    parent_id: current_parent.take(),
                    created_at: entry_ts,
                    body: EntryBody::Message { message: make_tool_result(call_id, tool_name, result_content, is_error, entry_ts) },
                });
                current_parent = Some(id.clone());
                tail_id = Some(id);
            }

            if !user_blocks.is_empty() {
                let id = if tail_id.is_none() { uuid.clone() } else { format!("{uuid}-u") };
                kept_ids.insert(id.clone());
                entries.push(ImportedEntry {
                    id: id.clone(),
                    parent_id: current_parent,
                    created_at: entry_ts,
                    body: EntryBody::Message { message: make_user_message(user_blocks, entry_ts) },
                });
                tail_id = Some(id);
            }

            if let Some(tail) = tail_id {
                kept_ids.insert(uuid.clone());
                alias_tail.insert(uuid, tail.clone());
                last_kept_id = Some(tail);
            }
        }
    }

    ensure_non_empty(&entries, path)?;
    sanitize_entries_for_replay(&mut entries);

    let (title, title_auto) = match (custom_title, ai_title) {
        (Some(t), _) => (Some(t), false),
        (None, Some(t)) => (Some(t), true),
        (None, None) => (None, true),
    };
    let source_id =
        session_id.unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned).unwrap_or_else(|| fingerprint.clone()));
    let created = created_at.unwrap_or(mtime);
    let updated = if updated_at > 0 { updated_at } else { created };
    let cwd = cwd.unwrap_or_else(fallback_cwd);

    Ok(ImportSessionSpec {
        source: SourceKind::ClaudeCode.id().to_owned(),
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

fn parse_assistant_content(val: &Value, tool_names: &mut HashMap<String, String>) -> Vec<Content> {
    let mut out = Vec::new();
    match val {
        Value::String(text) if !text.is_empty() => out.push(Content::Text { text: text.clone(), text_signature: None }),
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else { continue };
                match obj.get("type").and_then(Value::as_str).unwrap_or_default() {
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
                    "tool_use" => {
                        if let (Some(id), Some(name)) = (obj.get("id").and_then(Value::as_str), obj.get("name").and_then(Value::as_str)) {
                            tool_names.insert(id.to_owned(), name.to_owned());
                            let arguments = obj.get("input").cloned().unwrap_or_else(|| Value::Object(Default::default()));
                            out.push(Content::ToolCall { id: id.to_owned(), name: name.to_owned(), arguments, thought_signature: None });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

type ToolResultTuple = (String, String, Vec<Content>, bool);

fn split_claude_user_content(val: &Value, tool_names: &HashMap<String, String>) -> (Vec<ToolResultTuple>, Vec<Content>) {
    let mut tool_results = Vec::new();
    let mut user_blocks = Vec::new();
    match val {
        Value::String(text) => {
            if !text.trim().is_empty() && !is_claude_internal_command(text) {
                user_blocks.push(Content::Text { text: text.clone(), text_signature: None });
            }
        }
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else { continue };
                match obj.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "tool_result" => {
                        if let Some(call_id) = obj.get("tool_use_id").and_then(Value::as_str) {
                            let tool_name = tool_names.get(call_id).cloned().unwrap_or_else(|| "tool".to_owned());
                            let is_error = obj.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            let content = obj.get("content").map(parse_tool_result_content).unwrap_or_default();
                            tool_results.push((call_id.to_owned(), tool_name, content, is_error));
                        }
                    }
                    "text" => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str)
                            && !text.trim().is_empty()
                            && !is_claude_internal_command(text)
                        {
                            user_blocks.push(Content::Text { text: text.to_owned(), text_signature: None });
                        }
                    }
                    "image" => {
                        if let Some(img) = parse_anthropic_image(obj) {
                            user_blocks.push(img);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    (tool_results, user_blocks)
}

fn parse_tool_result_content(val: &Value) -> Vec<Content> {
    match val {
        Value::String(s) => vec![Content::Text { text: s.clone(), text_signature: None }],
        Value::Array(items) => {
            let mut out = Vec::new();
            for item in items {
                let Some(obj) = item.as_object() else { continue };
                match obj.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "text" => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str) {
                            out.push(Content::Text { text: text.to_owned(), text_signature: None });
                        }
                    }
                    "image" => {
                        if let Some(img) = parse_anthropic_image(obj) {
                            out.push(img);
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

fn parse_anthropic_image(obj: &serde_json::Map<String, Value>) -> Option<Content> {
    let source = obj.get("source").and_then(Value::as_object)?;
    if source.get("type").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let data = source.get("data").and_then(Value::as_str)?.to_owned();
    let mime_type = source.get("media_type").and_then(Value::as_str)?.to_owned();
    Some(Content::Image { data, mime_type })
}

fn parse_anthropic_usage(val: Option<&Value>) -> Usage {
    let Some(obj) = val.and_then(Value::as_object) else { return Usage::default() };
    Usage {
        input: obj.get("input_tokens").and_then(Value::as_u64).unwrap_or(0),
        output: obj.get("output_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_read: obj.get("cache_read_input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_write: obj.get("cache_creation_input_tokens").and_then(Value::as_u64).unwrap_or(0),
        cache_write_1h: 0,
        reasoning: None,
        cost: Cost::default(),
        estimated: false,
    }
}

fn is_claude_internal_command(text: &str) -> bool {
    let t = text.trim();
    t.starts_with("<local-command-caveat>") || t.starts_with("<command-name>") && t.ends_with("</command-args>")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_tool_results_and_merges_streamed_assistant_chunks() {
        let jsonl = r#"
{"type":"custom-title","customTitle":"Refactor auth middleware","sessionId":"cl-ses-1"}
{"type":"user","uuid":"u1","parentUuid":null,"sessionId":"cl-ses-1","cwd":"/work/app","timestamp":"2026-12-11T12:00:00Z","message":{"role":"user","content":"Check src/auth.rs"}}
{"type":"assistant","uuid":"a1","parentUuid":"u1","sessionId":"cl-ses-1","cwd":"/work/app","timestamp":"2026-12-11T12:00:01Z","message":{"id":"msg_01","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"thinking","thinking":"Let me read it","signature":"sig123"}],"stop_reason":null}}
{"type":"assistant","uuid":"a2","parentUuid":"a1","sessionId":"cl-ses-1","cwd":"/work/app","timestamp":"2026-12-11T12:00:02Z","message":{"id":"msg_01","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"file_path":"src/auth.rs"}}],"stop_reason":"tool_use"}}
{"type":"user","uuid":"u2","parentUuid":"a2","sessionId":"cl-ses-1","cwd":"/work/app","timestamp":"2026-12-11T12:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"fn verify() {}"}]}}
{"type":"assistant","uuid":"a3","parentUuid":"u2","sessionId":"cl-ses-1","cwd":"/work/app","timestamp":"2026-12-11T12:00:04Z","message":{"id":"msg_02","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"All set."}],"stop_reason":"end_turn"}}
"#;
        let spec = parse_jsonl(jsonl, Path::new("/tmp/cl-ses-1.jsonl")).unwrap();
        assert_eq!(spec.source, "claude");
        assert_eq!(spec.source_id, "cl-ses-1");
        assert_eq!(spec.title.as_deref(), Some("Refactor auth middleware"));
        assert!(!spec.title_auto);
        assert_eq!(spec.entries.len(), 4, "u1, merged a1+a2, tool_result u2, a3");

        let EntryBody::Message { message: Message::Assistant(first_a) } = &spec.entries[1].body else { panic!("expected assistant") };
        assert_eq!(first_a.content.len(), 2, "thinking + tool_use merged");
        let EntryBody::Message { message: Message::ToolResult(tr) } = &spec.entries[2].body else { panic!("expected tool result") };
        assert_eq!(tr.tool_call_id, "toolu_1");
        assert_eq!(tr.tool_name, "Read");
    }
}
