//! Tier 1 hot working memory: active pruning of superseded large tool outputs
//! and concise `<context-budget>` advisories at 70% / 85% utilization before
//! full compaction triggers.

use std::collections::HashMap;

use dove_llm::{Content, Json, Message};

/// Keep this many trailing messages untouched so active working state stays
/// verbatim.
const KEEP_RECENT: usize = 6;
/// Only prune older tool outputs larger than this character threshold.
const PRUNE_MIN_CHARS: usize = 2_500;
/// Only activate pruning once estimated context utilization reaches this
/// high-water threshold so normal turns preserve provider prompt-cache prefixes.
const PRUNE_TRIGGER_PCT: u8 = 65;

/// Summary of what Tier 1 active pruning did on one outgoing request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub pruned_outputs: usize,
    pub saved_chars: usize,
    pub utilization_pct: u8,
}

#[derive(Clone, Debug)]
struct CallInfo {
    tool: String,
    paths: Vec<String>,
    /// True for full-file reads (no `offset`/`limit`/`ranges`) and edits/writes.
    /// Partial range reads must not supersede earlier full reads.
    supersedes: bool,
}

/// Prune superseded older large `read` outputs from an in-flight request's
/// message vector (without mutating persisted history) once context utilization
/// crosses [`PRUNE_TRIGGER_PCT`].
///
/// Only successful full reads, edits, or writes supersede earlier reads; partial
/// range reads and failed edit/write calls never prune prior reads.
pub fn prune_request_messages(messages: &mut [Message], context_window: u32) -> PruneReport {
    let mut report = PruneReport { utilization_pct: estimate_utilization(messages, context_window), ..Default::default() };
    if messages.len() <= KEEP_RECENT || report.utilization_pct < PRUNE_TRIGGER_PCT {
        return report;
    }

    let mut call_meta: HashMap<String, CallInfo> = HashMap::new();
    for msg in messages.iter() {
        let Message::Assistant(reply) = msg else { continue };
        for block in &reply.content {
            let Content::ToolCall { id, name, arguments, .. } = block else { continue };
            let paths = call_paths(name, arguments);
            if paths.is_empty() {
                continue;
            }
            let supersedes = match name.as_str() {
                "read" => !is_partial_read(arguments),
                "write" | "edit" => true,
                _ => false,
            };
            call_meta.insert(id.clone(), CallInfo { tool: name.clone(), paths, supersedes });
        }
    }

    // Track the latest *successful* superseding tool result index per path.
    let mut latest_success: HashMap<String, usize> = HashMap::new();
    for (idx, msg) in messages.iter().enumerate() {
        let Message::ToolResult(res) = msg else { continue };
        if res.is_error {
            continue;
        }
        let Some(info) = call_meta.get(&res.tool_call_id) else { continue };
        if !info.supersedes {
            continue;
        }
        for path in &info.paths {
            latest_success.insert(path.clone(), idx);
        }
    }

    let cutoff = messages.len().saturating_sub(KEEP_RECENT);
    for (idx, msg) in messages[..cutoff].iter_mut().enumerate() {
        let Message::ToolResult(res) = msg else { continue };
        let Some(info) = call_meta.get(&res.tool_call_id) else { continue };
        if info.tool != "read" || info.paths.is_empty() {
            continue;
        }
        // Only prune when *every* path in this read was superseded by a later
        // successful full read, edit, or write.
        let all_superseded = info.paths.iter().all(|path| latest_success.get(path).is_some_and(|&last| last > idx));
        if !all_superseded {
            continue;
        }
        let total_chars: usize = res
            .content
            .iter()
            .filter_map(|b| match b {
                Content::Text { text, .. } => Some(text.len()),
                _ => None,
            })
            .sum();
        if total_chars < PRUNE_MIN_CHARS {
            continue;
        }
        let label = info.paths.join("`, `");
        let stub = format!("[pruned older read of `{label}` ({total_chars} chars) — superseded by a later read/edit]");
        report.saved_chars += total_chars.saturating_sub(stub.len());
        report.pruned_outputs += 1;
        res.content = vec![Content::Text { text: stub, text_signature: None }];
    }

    report.utilization_pct = estimate_utilization(messages, context_window);
    report
}

fn is_partial_read(args: &Json) -> bool {
    args.get("offset").is_some()
        || args.get("limit").is_some()
        || args.get("ranges").is_some()
        || args.get("start_line").is_some()
        || args.get("end_line").is_some()
}

fn call_paths(tool: &str, args: &Json) -> Vec<String> {
    if !matches!(tool, "read" | "write" | "edit") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push = |raw: &str| {
        let norm = raw.trim().replace('\\', "/");
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    };
    if let Some(p) = args.get("path").and_then(Json::as_str) {
        push(p);
    }
    if let Some(paths) = args.get("paths").and_then(Json::as_array) {
        for item in paths {
            if let Some(p) = item.as_str() {
                push(p);
            } else if let Some(p) = item.get("path").and_then(Json::as_str) {
                push(p);
            }
        }
    }
    if let Some(files) = args.get("files").and_then(Json::as_array) {
        for f in files {
            if let Some(p) = f.get("path").and_then(Json::as_str) {
                push(p);
            }
        }
    }
    out
}

fn estimate_utilization(messages: &[Message], context_window: u32) -> u8 {
    if context_window == 0 {
        return 0;
    }
    let chars: usize = messages
        .iter()
        .map(|m| match m {
            Message::User(u) => blocks_chars(&u.content),
            Message::Assistant(a) => blocks_chars(&a.content),
            Message::ToolResult(r) => blocks_chars(&r.content),
        })
        .sum();
    let est_tokens = (chars / 4) as u64;
    let pct = est_tokens.saturating_mul(100) / u64::from(context_window);
    pct.min(100) as u8
}

fn blocks_chars(blocks: &[Content]) -> usize {
    blocks
        .iter()
        .map(|b| match b {
            Content::Text { text, .. } | Content::Thinking { thinking: text, .. } => text.len(),
            Content::ToolCall { name, arguments, .. } => name.len() + arguments.to_string().len(),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use dove_llm::{StopReason, ToolResultMessage, Usage, UserMessage};
    use serde_json::json;

    use super::*;
    use crate::session::testing::assistant_with;

    #[test]
    fn superseded_large_reads_are_pruned_while_recent_stay_verbatim() {
        let big = "fn line() {}\n".repeat(300); // > 3,900 chars
        let mut msgs = vec![
            Message::User(UserMessage { content: vec![Content::Text { text: "go".into(), text_signature: None }], timestamp: 0 }),
            assistant_with(
                vec![Content::ToolCall {
                    id: "r1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "src/main.rs" }),
                    thought_signature: None,
                }],
                StopReason::ToolUse,
                Usage::default(),
            ),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "r1".into(),
                tool_name: "read".into(),
                content: vec![Content::Text { text: big.clone(), text_signature: None }],
                is_error: false,
                timestamp: 0,
            }),
            assistant_with(
                vec![Content::ToolCall {
                    id: "e1".into(),
                    name: "edit".into(),
                    arguments: json!({ "path": "src/main.rs" }),
                    thought_signature: None,
                }],
                StopReason::ToolUse,
                Usage::default(),
            ),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "e1".into(),
                tool_name: "edit".into(),
                content: vec![Content::Text { text: "Edited src/main.rs".into(), text_signature: None }],
                is_error: false,
                timestamp: 0,
            }),
        ];
        // Add 6 more recent messages so r1 falls outside KEEP_RECENT.
        for i in 0..6 {
            msgs.push(Message::User(UserMessage {
                content: vec![Content::Text { text: format!("turn {i}"), text_signature: None }],
                timestamp: 0,
            }));
        }
        // Below the 65% threshold, pruning stays off to preserve prompt caches.
        let low = prune_request_messages(&mut msgs, 100_000);
        assert_eq!(low.pruned_outputs, 0);

        // Above the 65% threshold, superseded full reads outside KEEP_RECENT are pruned.
        let report = prune_request_messages(&mut msgs, 1_200);
        assert_eq!(report.pruned_outputs, 1);
        assert!(report.saved_chars > 3_000);
        let Message::ToolResult(r1) = &msgs[2] else { panic!("expected tool result") };
        let Content::Text { text, .. } = &r1.content[0] else { panic!("expected text") };
        assert!(text.contains("pruned older read of `src/main.rs`"), "{text}");
    }

    #[test]
    fn partial_reads_and_failed_edits_do_not_prune_prior_full_reads() {
        let big = "fn line() {}\n".repeat(300);
        let mut msgs = vec![
            Message::User(UserMessage { content: vec![Content::Text { text: "go".into(), text_signature: None }], timestamp: 0 }),
            assistant_with(
                vec![Content::ToolCall {
                    id: "r1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "src/main.rs" }),
                    thought_signature: None,
                }],
                StopReason::ToolUse,
                Usage::default(),
            ),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "r1".into(),
                tool_name: "read".into(),
                content: vec![Content::Text { text: big.clone(), text_signature: None }],
                is_error: false,
                timestamp: 0,
            }),
            // A partial range read and a failed edit must NOT supersede r1.
            assistant_with(
                vec![
                    Content::ToolCall {
                        id: "r2".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "src/main.rs", "offset": 10, "limit": 20 }),
                        thought_signature: None,
                    },
                    Content::ToolCall {
                        id: "e1".into(),
                        name: "edit".into(),
                        arguments: json!({ "path": "src/main.rs" }),
                        thought_signature: None,
                    },
                ],
                StopReason::ToolUse,
                Usage::default(),
            ),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "r2".into(),
                tool_name: "read".into(),
                content: vec![Content::Text { text: "lines 10..30".into(), text_signature: None }],
                is_error: false,
                timestamp: 0,
            }),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "e1".into(),
                tool_name: "edit".into(),
                content: vec![Content::Text { text: "old_string not found".into(), text_signature: None }],
                is_error: true,
                timestamp: 0,
            }),
        ];
        for i in 0..6 {
            msgs.push(Message::User(UserMessage {
                content: vec![Content::Text { text: format!("turn {i}"), text_signature: None }],
                timestamp: 0,
            }));
        }
        let report = prune_request_messages(&mut msgs, 1_200);
        assert_eq!(report.pruned_outputs, 0);
    }
}
