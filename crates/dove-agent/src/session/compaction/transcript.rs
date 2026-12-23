//! A span of the conversation as plain text for a retold summary: one
//! labelled paragraph per part, tool results cut short, the whole clamped
//! to what the summarizer can read, and the request's boundary tags
//! neutralised wherever the conversation spells them.

use dove_llm::{Content, Message, Model};

/// Characters of a tool result kept in a transcript (head + tail, so both
/// command/file headers and trailing compiler/test errors survive).
const RESULT_CHARS: usize = 3_000;
/// Share of a truncated tool result kept from its start (the rest comes
/// from its end).
const RESULT_HEAD_PERCENT: usize = 60;
/// Share of the summarizer's window, in percent, the transcript may fill
/// besides its output: the rest is the system prompt, the instruction and
/// the previous notes.
const INPUT_PERCENT: u64 = 75;
/// The least a clamped transcript keeps, in tokens (and characters): a
/// window too small for more still gets a page of the conversation.
const MIN_KEPT: u64 = 4_096;
/// Share of a clamped transcript kept from its start, in percent; the rest
/// comes from its end, next to the part kept verbatim, where the work
/// stands now.
const HEAD_PERCENT: usize = 33;
/// The request's boundary tags.
const BOUNDARY_TAGS: [&str; 2] = ["conversation", "previous-summary"];

// Model-facing labels.
const USER: &str = "User:";
const THINKING: &str = "Assistant (reasoning):";
const ASSISTANT: &str = "Assistant:";
const CALL: &str = "Assistant called:";
const RESULT: &str = "Tool result";

fn left_out(chars: usize) -> String {
    format!("[{chars} more characters left out]")
}

fn text_blocks(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `name(key=value, …)`, values as JSON.
fn call_line(name: &str, arguments: &dove_llm::Json) -> String {
    let arguments = match arguments.as_object() {
        Some(fields) => fields.iter().map(|(key, value)| format!("{key}={value}")).collect::<Vec<_>>().join(", "),
        None if arguments.is_null() => String::new(),
        None => arguments.to_string(),
    };
    format!("{name}({arguments})")
}

/// Keep the start and end of `text` totaling at most `max` characters,
/// returning `(head, tail, dropped)`. When `text` fits, `tail` is empty and
/// `dropped` is 0.
fn head_tail_chars(text: &str, max: usize) -> (&str, &str, usize) {
    let total = text.chars().count();
    if total <= max {
        return (text, "", 0);
    }
    let head = max * RESULT_HEAD_PERCENT / 100;
    let tail = max - head;
    let head_end = text.char_indices().nth(head).map_or(text.len(), |(at, _)| at);
    let tail_start = text.char_indices().nth(total - tail).map_or(text.len(), |(at, _)| at);
    (&text[..head_end], &text[tail_start..], total - max)
}

/// The transcript of `messages`.
pub(super) fn render(messages: &[Message]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for message in messages {
        match message {
            Message::User(user) => {
                let text = text_blocks(&user.content);
                if !text.is_empty() {
                    parts.push(format!("{USER} {text}"));
                }
            }
            Message::Assistant(reply) => {
                for block in &reply.content {
                    match block {
                        Content::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                            parts.push(format!("{THINKING} {thinking}"));
                        }
                        Content::Text { text, .. } if !text.trim().is_empty() => parts.push(format!("{ASSISTANT} {text}")),
                        Content::ToolCall { name, arguments, .. } => {
                            parts.push(format!("{CALL} {}", call_line(name, arguments)));
                        }
                        _ => {}
                    }
                }
            }
            Message::ToolResult(result) => {
                let text = text_blocks(&result.content);
                if text.is_empty() {
                    continue;
                }
                let (head, tail, dropped) = head_tail_chars(&text, RESULT_CHARS);
                let label = format!("{RESULT} ({}{}):", result.tool_name, if result.is_error { ", error" } else { "" });
                if dropped > 0 {
                    parts.push(format!("{label} {}\n{}\n{}", head.trim_end(), left_out(dropped), tail.trim_start()));
                } else {
                    parts.push(format!("{label} {head}"));
                }
            }
        }
    }
    parts.join("\n\n")
}

/// `transcript`, cut to what a summarizer with `model`'s window can read
/// besides its `max_tokens` of output: its start and its end, the middle
/// left out with a note.
pub(super) fn clamp(transcript: String, model: &Model, max_tokens: u32) -> String {
    let window = match u64::from(model.context_window) {
        0 => super::ASSUMED_WINDOW,
        window => window,
    };
    let budget = (window * INPUT_PERCENT / 100).saturating_sub(u64::from(max_tokens)).max(MIN_KEPT);
    let chars = transcript.chars().count();
    let estimate = (chars as u64).div_ceil(4);
    if estimate <= budget {
        return transcript;
    }
    // Estimates are rough: keep a tenth less than the budget allows.
    let keep = ((chars as f64 * budget as f64 * 0.9 / estimate as f64) as usize).max(MIN_KEPT as usize).min(chars);
    let head = keep * HEAD_PERCENT / 100;
    let tail = keep - head;
    let head_end = transcript.char_indices().nth(head).map_or(transcript.len(), |(at, _)| at);
    let tail_start = transcript.char_indices().nth(chars - tail).map_or(transcript.len(), |(at, _)| at);
    format!("{}\n\n{}\n\n{}", transcript[..head_end].trim_end(), left_out(chars - keep), transcript[tail_start..].trim_start())
}

/// `text` with every opening or closing boundary tag (any case, spaces
/// inside the brackets) made inert: its `<` becomes `&lt;`.
pub(super) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        if is_boundary_tag(tail) {
            out.push_str("&lt;");
        } else {
            out.push('<');
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Whether `after` (what follows a `<`) closes a boundary tag: optional
/// spaces, an optional `/`, spaces, the name, spaces, `>`.
fn is_boundary_tag(after: &str) -> bool {
    let inner = after.trim_start();
    let inner = inner.strip_prefix('/').unwrap_or(inner).trim_start();
    BOUNDARY_TAGS.iter().any(|tag| {
        inner.len() >= tag.len()
            && inner.is_char_boundary(tag.len())
            && inner[..tag.len()].eq_ignore_ascii_case(tag)
            && inner[tag.len()..].trim_start().starts_with('>')
    })
}
