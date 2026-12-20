//! OpenAI Codex CLI (`~/.codex/sessions/**/*.jsonl`) session adapter.
//!
//! Codex writes rollout JSONL files containing `session_meta`, `turn_context`,
//! `response_item` (`message`, `reasoning`, `function_call`,
//! `function_call_output`, `custom_tool_call`, `custom_tool_call_output`), and
//! `event_msg` records.
//!
//! Consecutive assistant-side items (`reasoning` + `function_call` + assistant
//! `message`) are grouped into cohesive Dove [`Message::Assistant`] turns while
//! skipping injected `developer` / `system` instructions.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use dove_llm::{Api, Content, Cost, StopReason, Usage};
use serde_json::{Value, json};

use super::{
    DiscoveredSession, ScanReport, SourceKind, SyncStatus, collect_files, ensure_non_empty, fallback_cwd, file_mtime_ms, fingerprint_bytes,
    make_assistant_message, make_tool_result, make_user_message, normalize_cwd, parse_effort, parse_timestamp_ms, read_text_lossy,
    sanitize_entries_for_replay, summarize_entries,
};
use crate::session::{
    EntryBody,
    store::{ImportSessionSpec, ImportedEntry},
};

pub(crate) fn discover_in(dirs: &[PathBuf], report: &mut ScanReport) {
    let mut files = Vec::new();
    for dir in dirs {
        if dir.is_dir() {
            collect_files(dir, &["jsonl"], 6, &mut files);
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
                source: SourceKind::Codex,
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
            log::debug!("skipping codex session {}: {err:#}", path.display());
        }
    }
}

/// Parse one Codex rollout `.jsonl` file into an [`ImportSessionSpec`].
pub fn parse_file(path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let text = read_text_lossy(path)?;
    parse_jsonl(&text, path)
}

pub(crate) fn parse_jsonl(text: &str, path: &Path) -> anyhow::Result<ImportSessionSpec> {
    let fingerprint = fingerprint_bytes(text.as_bytes());
    let mtime = file_mtime_ms(path);

    let mut session_id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut provider = "openai".to_owned();
    let mut current_model = "gpt-5".to_owned();
    let mut created_at: Option<i64> = None;
    let mut updated_at: i64 = 0;

    let mut entries: Vec<ImportedEntry> = Vec::new();
    let mut last_id: Option<String> = None;
    let mut seq: usize = 0;
    let mut tool_names: HashMap<String, String> = HashMap::new();

    // Buffer consecutive assistant-side blocks (reasoning + tool calls + assistant text)
    // so they become a single clean AssistantMessage before a tool output or user turn.
    let mut pending_assistant: Vec<Content> = Vec::new();
    let mut pending_assistant_ts: i64 = mtime;

    let push_entry = |body: EntryBody, ts: i64, entries: &mut Vec<ImportedEntry>, last_id: &mut Option<String>, seq: &mut usize| {
        *seq += 1;
        let id = format!("cx-{seq}");
        entries.push(ImportedEntry { id: id.clone(), parent_id: last_id.clone(), created_at: ts, body });
        *last_id = Some(id);
    };

    let flush_assistant = |pending: &mut Vec<Content>,
                           ts: i64,
                           provider: &str,
                           model: &str,
                           entries: &mut Vec<ImportedEntry>,
                           last_id: &mut Option<String>,
                           seq: &mut usize| {
        if pending.is_empty() {
            return;
        }
        let blocks = std::mem::take(pending);
        let has_tools = blocks.iter().any(|b| matches!(b, Content::ToolCall { .. }));
        let stop = if has_tools { StopReason::ToolUse } else { StopReason::Stop };
        let msg = make_assistant_message(
            blocks,
            provider,
            model,
            Some(Api::OpenAiCodexResponses),
            Usage { cost: Cost::default(), ..Usage::default() },
            stop,
            ts,
        );
        *seq += 1;
        let id = format!("cx-{seq}");
        entries.push(ImportedEntry {
            id: id.clone(),
            parent_id: last_id.clone(),
            created_at: ts,
            body: EntryBody::Message { message: msg },
        });
        *last_id = Some(id);
    };

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let ty = obj.get("type").and_then(Value::as_str).unwrap_or_default();
        let entry_ts = obj.get("timestamp").and_then(parse_timestamp_ms).unwrap_or(mtime);
        let Some(payload) = obj.get("payload").and_then(Value::as_object) else { continue };

        match ty {
            "session_meta" => {
                if session_id.is_none() {
                    session_id = payload
                        .get("id")
                        .or_else(|| payload.get("session_id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if let Some(raw_cwd) = payload.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    cwd = Some(normalize_cwd(raw_cwd));
                }
                if let Some(p) = payload.get("model_provider").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    provider = p.to_owned();
                }
                if let Some(ts) = payload.get("timestamp").and_then(parse_timestamp_ms) {
                    created_at.get_or_insert(ts);
                    updated_at = updated_at.max(ts);
                }
            }
            "turn_context" => {
                if cwd.is_none()
                    && let Some(raw_cwd) = payload.get("cwd").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
                {
                    cwd = Some(normalize_cwd(raw_cwd));
                }
                if let Some(model) = payload.get("model").and_then(Value::as_str).filter(|s| !s.trim().is_empty())
                    && model != current_model
                {
                    flush_assistant(
                        &mut pending_assistant,
                        pending_assistant_ts,
                        &provider,
                        &current_model,
                        &mut entries,
                        &mut last_id,
                        &mut seq,
                    );
                    current_model = model.to_owned();
                    let full = if model.contains('/') { model.to_owned() } else { format!("{provider}/{model}") };
                    push_entry(EntryBody::ModelChange { model: full }, entry_ts, &mut entries, &mut last_id, &mut seq);
                }
                if let Some(effort_str) = payload.get("effort").and_then(Value::as_str)
                    && let Some(level) = parse_effort(effort_str)
                {
                    flush_assistant(
                        &mut pending_assistant,
                        pending_assistant_ts,
                        &provider,
                        &current_model,
                        &mut entries,
                        &mut last_id,
                        &mut seq,
                    );
                    push_entry(EntryBody::ThinkingLevelChange { level: Some(level) }, entry_ts, &mut entries, &mut last_id, &mut seq);
                }
            }
            "response_item" => {
                let item_type = payload.get("type").and_then(Value::as_str).unwrap_or_default();
                match item_type {
                    "message" => {
                        let role = payload.get("role").and_then(Value::as_str).unwrap_or_default();
                        match role {
                            "user" => {
                                let blocks = payload.get("content").map(parse_codex_content).unwrap_or_default();
                                if blocks.is_empty() || is_codex_injected_context(&blocks) {
                                    continue;
                                }
                                flush_assistant(
                                    &mut pending_assistant,
                                    pending_assistant_ts,
                                    &provider,
                                    &current_model,
                                    &mut entries,
                                    &mut last_id,
                                    &mut seq,
                                );
                                created_at.get_or_insert(entry_ts);
                                updated_at = updated_at.max(entry_ts);
                                push_entry(
                                    EntryBody::Message { message: make_user_message(blocks, entry_ts) },
                                    entry_ts,
                                    &mut entries,
                                    &mut last_id,
                                    &mut seq,
                                );
                            }
                            "assistant" => {
                                let blocks = payload.get("content").map(parse_codex_content).unwrap_or_default();
                                if blocks.is_empty() {
                                    continue;
                                }
                                created_at.get_or_insert(entry_ts);
                                updated_at = updated_at.max(entry_ts);
                                if pending_assistant.is_empty() {
                                    pending_assistant_ts = entry_ts;
                                }
                                pending_assistant.extend(blocks);
                            }
                            // Skip `developer` / `system` instructions injected by Codex.
                            _ => {}
                        }
                    }
                    "reasoning" => {
                        if let Some(summary) = payload.get("summary").and_then(Value::as_array) {
                            let texts: Vec<&str> = summary
                                .iter()
                                .filter_map(|item| item.get("text").and_then(Value::as_str))
                                .filter(|s| !s.trim().is_empty())
                                .collect();
                            if !texts.is_empty() {
                                if pending_assistant.is_empty() {
                                    pending_assistant_ts = entry_ts;
                                }
                                pending_assistant.push(Content::Thinking { thinking: texts.join("\n"), thinking_signature: None });
                            }
                        }
                    }
                    "function_call" => {
                        if let (Some(call_id), Some(name)) =
                            (payload.get("call_id").and_then(Value::as_str), payload.get("name").and_then(Value::as_str))
                        {
                            tool_names.insert(call_id.to_owned(), name.to_owned());
                            let arguments = match payload.get("arguments") {
                                Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "raw": s })),
                                Some(other) => other.clone(),
                                None => json!({}),
                            };
                            created_at.get_or_insert(entry_ts);
                            updated_at = updated_at.max(entry_ts);
                            if pending_assistant.is_empty() {
                                pending_assistant_ts = entry_ts;
                            }
                            pending_assistant.push(Content::ToolCall {
                                id: call_id.to_owned(),
                                name: name.to_owned(),
                                arguments,
                                thought_signature: None,
                            });
                        }
                    }
                    "custom_tool_call" => {
                        if let (Some(call_id), Some(name)) =
                            (payload.get("call_id").and_then(Value::as_str), payload.get("name").and_then(Value::as_str))
                        {
                            tool_names.insert(call_id.to_owned(), name.to_owned());
                            let arguments = match payload.get("input") {
                                Some(Value::String(s)) => serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({ "input": s })),
                                Some(other) => other.clone(),
                                None => json!({}),
                            };
                            created_at.get_or_insert(entry_ts);
                            updated_at = updated_at.max(entry_ts);
                            if pending_assistant.is_empty() {
                                pending_assistant_ts = entry_ts;
                            }
                            pending_assistant.push(Content::ToolCall {
                                id: call_id.to_owned(),
                                name: name.to_owned(),
                                arguments,
                                thought_signature: None,
                            });
                        }
                    }
                    "function_call_output" | "custom_tool_call_output" => {
                        if let Some(call_id) = payload.get("call_id").and_then(Value::as_str) {
                            flush_assistant(
                                &mut pending_assistant,
                                pending_assistant_ts,
                                &provider,
                                &current_model,
                                &mut entries,
                                &mut last_id,
                                &mut seq,
                            );
                            let tool_name = tool_names.get(call_id).cloned().unwrap_or_else(|| "tool".to_owned());
                            let output = payload.get("output").map(parse_codex_output).unwrap_or_default();
                            updated_at = updated_at.max(entry_ts);
                            push_entry(
                                EntryBody::Message { message: make_tool_result(call_id.to_owned(), tool_name, output, false, entry_ts) },
                                entry_ts,
                                &mut entries,
                                &mut last_id,
                                &mut seq,
                            );
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    flush_assistant(&mut pending_assistant, pending_assistant_ts, &provider, &current_model, &mut entries, &mut last_id, &mut seq);

    ensure_non_empty(&entries, path)?;
    sanitize_entries_for_replay(&mut entries);

    let source_id =
        session_id.unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).map(str::to_owned).unwrap_or_else(|| fingerprint.clone()));
    let created = created_at.unwrap_or(mtime);
    let updated = if updated_at > 0 { updated_at } else { created };
    let cwd = cwd.unwrap_or_else(fallback_cwd);

    Ok(ImportSessionSpec {
        source: SourceKind::Codex.id().to_owned(),
        source_id,
        source_path: Some(path.to_path_buf()),
        cwd,
        title: None,
        title_auto: true,
        created_at: created,
        updated_at: updated,
        fingerprint,
        leaf_id: last_id,
        entries,
        approval_mode: None,
        exclude_imported_usage: true,
        preferred_session_id: None,
    })
}

fn parse_codex_content(val: &Value) -> Vec<Content> {
    let mut out = Vec::new();
    match val {
        Value::String(s) if !s.trim().is_empty() => out.push(Content::Text { text: s.clone(), text_signature: None }),
        Value::Array(items) => {
            for item in items {
                let Some(obj) = item.as_object() else { continue };
                match obj.get("type").and_then(Value::as_str).unwrap_or_default() {
                    "input_text" | "output_text" | "text" => {
                        if let Some(text) = obj.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            out.push(Content::Text { text: text.to_owned(), text_signature: None });
                        }
                    }
                    "input_image" => {
                        if let Some(url) = obj.get("image_url").and_then(Value::as_str)
                            && let Some((mime, data)) = parse_data_uri(url)
                        {
                            out.push(Content::Image { data, mime_type: mime });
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

fn parse_codex_output(val: &Value) -> Vec<Content> {
    match val {
        Value::String(s) => vec![Content::Text { text: s.clone(), text_signature: None }],
        Value::Array(_) => parse_codex_content(val),
        Value::Object(_) => vec![Content::Text { text: val.to_string(), text_signature: None }],
        _ => Vec::new(),
    }
}

fn parse_data_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    Some((mime.to_owned(), data.to_owned()))
}

fn is_codex_injected_context(blocks: &[Content]) -> bool {
    blocks.len() == 1
        && matches!(
            &blocks[0],
            Content::Text { text, .. }
                if text.trim_start().starts_with("<environment_context>")
                    || text.trim_start().starts_with("# AGENTS.md instructions")
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dove_llm::Message;

    #[test]
    fn parses_codex_rollout_grouping_reasoning_and_tool_calls() {
        let jsonl = r#"
{"timestamp":"2026-12-11T15:00:00Z","type":"session_meta","payload":{"id":"codex-1","cwd":"/work/dove","model_provider":"openai","timestamp":"2026-12-11T15:00:00Z"}}
{"timestamp":"2026-12-11T15:00:01Z","type":"turn_context","payload":{"cwd":"/work/dove","model":"gpt-5.2-codex","effort":"high"}}
{"timestamp":"2026-12-11T15:00:02Z","type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"system prompt"}]}}
{"timestamp":"2026-12-11T15:00:03Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Run cargo test"}]}}
{"timestamp":"2026-12-11T15:00:04Z","type":"response_item","payload":{"type":"reasoning","summary":[{"type":"summary_text","text":"Running tests"}]}}
{"timestamp":"2026-12-11T15:00:05Z","type":"response_item","payload":{"type":"function_call","call_id":"fc_1","name":"shell","arguments":"{\"cmd\":\"cargo test\"}"}}
{"timestamp":"2026-12-11T15:00:06Z","type":"response_item","payload":{"type":"function_call_output","call_id":"fc_1","output":"test result: ok. 5 passed"}}
{"timestamp":"2026-12-11T15:00:07Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All 5 tests passed."}]}}
"#;
        let spec = parse_jsonl(jsonl, Path::new("/tmp/rollout.jsonl")).unwrap();
        assert_eq!(spec.source, "codex");
        assert_eq!(spec.source_id, "codex-1");
        assert_eq!(spec.cwd, PathBuf::from("/work/dove"));
        // ModelChange + ThinkingLevelChange + User + Assistant(reasoning+tool) + ToolResult + Assistant(text)
        assert_eq!(spec.entries.len(), 6);
        let EntryBody::Message { message: Message::Assistant(a) } = &spec.entries[3].body else { panic!("expected assistant") };
        assert_eq!(a.content.len(), 2);
        let EntryBody::Message { message: Message::ToolResult(tr) } = &spec.entries[4].body else { panic!("expected tool result") };
        assert_eq!(tr.tool_name, "shell");
        assert_eq!(tr.tool_call_id, "fc_1");
    }
}
