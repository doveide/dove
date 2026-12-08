//! What a request sends, rebuilt from a session branch (root → leaf): the
//! messages, and the model and effort in force.
//!
//! The newest compaction stands in for everything before its kept span;
//! branch summaries and guard corrections read as user messages; turns that
//! failed and tool calls that never got a result are left out, since
//! providers refuse a call without its result.

use std::collections::HashSet;

use dove_llm::{AssistantMessage, Content, Effort, Message, StopReason, UserMessage};

use super::{Entry, EntryBody};

/// Wraps a compaction's summary at the head of the rebuilt context.
const SUMMARY_FRAME: &str = include_str!("../prompt/templates/compaction-summary-context.md");
/// Wraps a branch summary.
const BRANCH_FRAME: &str = include_str!("../prompt/templates/branch-summary-context.md");

/// The request context of a branch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionContext {
    pub messages: Vec<Message>,
    /// `"provider/id"`.
    pub model: Option<String>,
    /// `None`: off, or never set.
    pub effort: Option<Effort>,
}

/// The context `branch` sends.
pub fn build_context(branch: &[Entry]) -> SessionContext {
    let (model, effort) = model_and_effort(branch);
    let compaction = branch.iter().rposition(|entry| matches!(entry.body, EntryBody::Compaction { .. }));
    let mut messages = Vec::with_capacity(branch.len() + 1);
    match compaction {
        Some(at) => {
            let EntryBody::Compaction { summary, first_kept_entry_id, .. } = &branch[at].body else { unreachable!() };
            messages.push(summary_message(summary, branch[at].created_at));
            let kept = branch[..at].iter().position(|entry| entry.id == *first_kept_entry_id).unwrap_or(at);
            for entry in &branch[kept..at] {
                if let Some(mut message) = entry_message(entry) {
                    if let Message::Assistant(assistant) = &mut message {
                        // Their signatures vouch for a history the summary
                        // has replaced; providers refuse them.
                        unsign(assistant);
                    }
                    messages.push(message);
                }
            }
            messages.extend(branch[at + 1..].iter().filter_map(entry_message));
        }
        None => messages.extend(branch.iter().filter_map(entry_message)),
    }
    SessionContext { messages: replayable(messages), model, effort }
}

/// Where the entries a request sends from `branch` begin: the newest
/// compaction's first kept entry, else the root.
pub(crate) fn sent_from(branch: &[Entry]) -> usize {
    let Some(at) = branch.iter().rposition(|entry| matches!(entry.body, EntryBody::Compaction { .. })) else { return 0 };
    let EntryBody::Compaction { first_kept_entry_id, .. } = &branch[at].body else { unreachable!() };
    branch[..at].iter().position(|entry| entry.id == *first_kept_entry_id).unwrap_or(at)
}

/// The latest model change, else (until the first one) the model of the
/// latest assistant message; the latest effort change.
fn model_and_effort(branch: &[Entry]) -> (Option<String>, Option<Effort>) {
    let mut model = None;
    let mut chosen = false;
    let mut effort = None;
    for entry in branch {
        match &entry.body {
            EntryBody::ModelChange { model: selected } => {
                model = Some(selected.clone());
                chosen = true;
            }
            EntryBody::ThinkingLevelChange { level } => effort = *level,
            EntryBody::Message { message: Message::Assistant(reply) } if !chosen => {
                model = Some(format!("{}/{}", reply.provider, reply.model));
            }
            _ => {}
        }
    }
    (model, effort)
}

/// The message an entry contributes to the context, if any.
pub(crate) fn entry_message(entry: &Entry) -> Option<Message> {
    match &entry.body {
        EntryBody::Message { message } => Some(message.clone()),
        EntryBody::BranchSummary { summary, .. } if !summary.trim().is_empty() => {
            Some(user_message(framed(BRANCH_FRAME, summary), entry.created_at))
        }
        EntryBody::CustomMessage { content, .. } if !content.trim().is_empty() => {
            Some(user_message(content.trim_end().to_owned(), entry.created_at))
        }
        _ => None,
    }
}

/// A compaction's summary as the user message heading the context.
pub(crate) fn summary_message(summary: &str, timestamp: i64) -> Message {
    user_message(framed(SUMMARY_FRAME, summary), timestamp)
}

fn framed(template: &str, summary: &str) -> String {
    template.replace("{{summary}}", summary.trim()).trim_end().to_owned()
}

fn user_message(text: String, timestamp: i64) -> Message {
    Message::User(UserMessage { content: vec![Content::Text { text, text_signature: None }], timestamp })
}

/// Thinking kept as unsigned text, redacted thinking dropped.
fn unsign(reply: &mut AssistantMessage) {
    reply.content.retain(|block| !matches!(block, Content::RedactedThinking { .. }));
    for block in &mut reply.content {
        if let Content::Thinking { thinking_signature, .. } = block {
            *thinking_signature = None;
        }
    }
}

fn failed(reply: &AssistantMessage) -> bool {
    matches!(reply.stop_reason, StopReason::Error | StopReason::Aborted)
}

/// `messages` without what cannot be replayed: tool calls with no result
/// anywhere (the turn that made one is unsigned, since it was changed;
/// left empty, it goes), then failed turns with their calls' results.
fn replayable(messages: Vec<Message>) -> Vec<Message> {
    let answered: HashSet<String> = messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some(result.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    let mut dropped_calls: HashSet<String> = HashSet::new();
    let mut kept = Vec::with_capacity(messages.len());
    for mut message in messages {
        match &mut message {
            Message::Assistant(reply) => {
                let before = reply.content.len();
                reply.content.retain(|block| !matches!(block, Content::ToolCall { id, .. } if !answered.contains(id.as_str())));
                if reply.content.len() != before {
                    unsign(reply);
                }
                if failed(reply) {
                    dropped_calls.extend(reply.content.iter().filter_map(|block| match block {
                        Content::ToolCall { id, .. } => Some(id.clone()),
                        _ => None,
                    }));
                    continue;
                }
                if reply.content.is_empty() {
                    continue;
                }
            }
            Message::ToolResult(result) if dropped_calls.contains(&result.tool_call_id) => continue,
            _ => {}
        }
        kept.push(message);
    }
    kept
}

/// dove's record ([`EntryBody::Custom`]) that a turn ended on purpose
/// where its messages alone would read as cut off: it was stopped, it
/// failed, or it finished on a reply that made calls.
pub const TURN_END: &str = "dove_turn_end";

/// dove's record ([`EntryBody::Custom`]) that a turn starts, saved before
/// its prompt: a turn that has one and no [`TURN_END`] after it was running
/// when dove closed. Transcripts saved by a dove from before it have none.
pub const TURN_START: &str = "dove_turn_start";

/// Whether the branch ends in a turn that was cut off (dove closed while
/// it ran): one that a [`TURN_START`] opened and no [`TURN_END`] closed,
/// whose messages since read as unfinished (an unanswered prompt, or tool
/// calls whose next step never came). Without that record the messages
/// can't tell dove's closing from a stop or a turn that ended on a reply
/// that made calls, so a turn saved by an older dove never reads as cut off.
pub fn interrupted_turn(branch: &[Entry]) -> bool {
    // What the latest messages say, once one does.
    let mut unfinished = None;
    for entry in branch.iter().rev() {
        let message = match &entry.body {
            EntryBody::Custom { custom_type, .. } if custom_type == TURN_END => return false,
            EntryBody::Custom { custom_type, .. } if custom_type == TURN_START => return unfinished.unwrap_or(false),
            EntryBody::Message { message } if unfinished.is_none() => message,
            _ => continue,
        };
        unfinished = match message {
            Message::User(_) => Some(true),
            Message::ToolResult(_) => None,
            Message::Assistant(reply) => {
                Some(!failed(reply) && reply.content.iter().any(|block| matches!(block, Content::ToolCall { .. })))
            }
        };
    }
    false
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
