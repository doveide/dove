//! Deterministic user-request ledger and verbatim active-request blocks for
//! compaction summaries, replayed directly from the session branch.
//!
//! Because both blocks are rebuilt from the branch on every compaction rather
//! than retold by the summarizer, the chronological order of user requests
//! never drifts across repeated compactions, and an in-flight user message
//! split across a mid-turn cut survives word for word.

use dove_llm::{Content, Message, UserMessage};

use crate::session::{Entry, EntryBody};

/// Opening/closing markers for the chronological user-requests block.
pub(super) const USER_REQUESTS_OPEN: &str = "<user-requests>";
pub(super) const USER_REQUESTS_CLOSE: &str = "</user-requests>";
pub(super) const USER_REQUESTS_CAPTION: &str = "User requests in chronological order (oldest first):";

/// Opening/closing markers for the verbatim active-request block when
/// compaction cuts mid-turn after the latest user message.
pub(super) const CURRENT_REQUEST_OPEN: &str = "<current-request>";
pub(super) const CURRENT_REQUEST_CLOSE: &str = "</current-request>";

/// Maximum characters kept per request inside `<user-requests>`.
const MAX_REQUEST_CHARS: usize = 600;
/// Maximum total characters serialized for `<user-requests>`.
const MAX_BLOCK_CHARS: usize = 8_000;
/// Maximum characters serialized for `<current-request>` so huge pasted payloads
/// (logs, diffs, JSON) cannot defeat compaction or overflow recovery.
const MAX_CURRENT_REQUEST_CHARS: usize = 16_000;

/// Synthetic/injected XML-like wrapper tags dove places inside user-role
/// messages that must be excluded from user-authored requests.
const SYNTHETIC_TAGS: [&str; 6] = ["project-digest", "project-memory", "flock-briefing", "system-reminder", "dove-guard", "summary"];

/// One real user message replayed from the session branch, with its
/// permanent 1-based chronological sequence number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRequest {
    /// 1-based chronological position across all real user messages on the branch.
    pub seq: usize,
    /// User-authored text of the message with synthetic dove blocks excluded.
    pub text: String,
}

/// Replay every real user message from `branch` in chronological order (oldest
/// first), paired with its index in `branch`.
pub(super) fn collect_indexed(branch: &[Entry]) -> Vec<(usize, UserRequest)> {
    let mut requests = Vec::new();
    for (branch_idx, entry) in branch.iter().enumerate() {
        let EntryBody::Message { message: Message::User(user) } = &entry.body else {
            continue;
        };
        let Some(text) = extract_user_text(user) else {
            continue;
        };
        let seq = requests.len() + 1;
        requests.push((branch_idx, UserRequest { seq, text }));
    }
    requests
}

/// Whether `user` consists solely of dove-injected synthetic text blocks (such
/// as `<flock-briefing>`, `<system-reminder>`, `<dove-guard>`, `<summary>`,
/// project digest, or project memory) with no user-authored text or images.
pub(super) fn is_synthetic_only(user: &UserMessage) -> bool {
    let mut saw_non_empty_text = false;
    for block in &user.content {
        match block {
            Content::Text { text, .. } => {
                if !text.trim().is_empty() {
                    saw_non_empty_text = true;
                    if clean_user_block(text).is_some() {
                        return false;
                    }
                }
            }
            _ => return false,
        }
    }
    saw_non_empty_text
}

/// Extract user-authored text from `user`, excluding synthetic/injected dove
/// blocks while keeping the user's exact wording verbatim.
pub(super) fn extract_user_text(user: &UserMessage) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for block in &user.content {
        let Content::Text { text, .. } = block else {
            continue;
        };
        if let Some(clean) = clean_user_block(text) {
            parts.push(clean);
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// Strip leading and trailing block-level synthetic dove tags from one text
/// block; returns `None` when nothing user-authored remains.
fn clean_user_block(text: &str) -> Option<&str> {
    let without_leading = strip_leading_synthetic(text)?;
    let cleaned = strip_trailing_synthetic(without_leading.trim_end());
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Remove one or more synthetic dove tag blocks from the start of `s`.
/// An unclosed leading synthetic block consumes the entire slice (`None`).
fn strip_leading_synthetic(mut s: &str) -> Option<&str> {
    loop {
        s = s.trim_start();
        if s.is_empty() {
            return None;
        }
        if crate::prompt::digest::is_digest(s) {
            let end = s.find("</project-digest>")?;
            s = &s[end + "</project-digest>".len()..];
            continue;
        }
        if crate::memory::is_memory(s) {
            let end = s.find("</project-memory>")?;
            s = &s[end + "</project-memory>".len()..];
            continue;
        }
        let mut matched = false;
        for tag in SYNTHETIC_TAGS {
            let Some(after_open) = open_tag_end(s, tag) else {
                continue;
            };
            let close = format!("</{tag}>");
            let rel_end = s[after_open..].find(&close)?;
            s = &s[after_open + rel_end + close.len()..];
            matched = true;
            break;
        }
        if !matched {
            return Some(s);
        }
    }
}

/// Remove one or more trailing block-level synthetic dove tag blocks that begin
/// on their own line (e.g. `\n<system-reminder reason="services">...</system-reminder>`).
fn strip_trailing_synthetic(mut s: &str) -> &str {
    loop {
        let mut stripped = false;
        for tag in SYNTHETIC_TAGS {
            let close_len = tag.len() + 3; // "</" + tag + ">"
            if s.len() < close_len || !s.ends_with('>') {
                continue;
            }
            let close_start = s.len() - close_len;
            if !s.is_char_boundary(close_start) {
                continue;
            }
            let tail = &s[close_start..];
            if tail.strip_prefix("</").and_then(|rest| rest.strip_suffix('>')) != Some(tag) {
                continue;
            }
            let before_close = &s[..close_start];
            let needle = format!("\n<{tag}");
            let Some(nl_pos) = before_close.rfind(&needle) else {
                continue;
            };
            let tag_start = nl_pos + 1;
            let Some(after_open) = open_tag_end(&before_close[tag_start..], tag) else {
                continue;
            };
            let inner = &before_close[tag_start + after_open..];
            let close_marker = format!("</{tag}>");
            if inner.contains(&close_marker) {
                continue;
            }
            s = s[..nl_pos].trim_end();
            stripped = true;
            break;
        }
        if !stripped {
            return s;
        }
    }
}

/// If `s` starts with `<tag>` or `<tag ...>`, return the byte offset right
/// after the opening tag's `>`.
fn open_tag_end(s: &str, tag: &str) -> Option<usize> {
    let rest = s.strip_prefix('<')?.strip_prefix(tag)?;
    let first = rest.chars().next()?;
    if first == '>' {
        return Some(1 + tag.len() + 1);
    }
    if !first.is_ascii_whitespace() {
        return None;
    }
    let rel_gt = rest.find('>')?;
    Some(1 + tag.len() + rel_gt + 1)
}

/// Normalize CRLF and collapse runs of 2+ consecutive blank lines down to a
/// single blank line while preserving wording and line indentation.
fn normalize_blank_lines(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let mut out = String::with_capacity(normalized.len());
    let mut pending_blank = false;
    for line in normalized.lines() {
        if line.trim().is_empty() {
            if !out.is_empty() {
                pending_blank = true;
            }
        } else {
            if !out.is_empty() {
                out.push('\n');
                if pending_blank {
                    out.push('\n');
                }
            }
            pending_blank = false;
            out.push_str(line.trim_end());
        }
    }
    out
}

/// Keep a request's exact wording up to `max_chars`, appending `...` only when
/// truncated.
fn clip_request(text: &str, max_chars: usize) -> String {
    let normalized = normalize_blank_lines(text);
    if normalized.chars().count() <= max_chars {
        return normalized;
    }
    let keep = max_chars.saturating_sub(3);
    let cut = normalized.char_indices().nth(keep).map_or(normalized.len(), |(at, _)| at);
    format!("{}...", normalized[..cut].trim_end())
}

fn format_entry(req: &UserRequest) -> String {
    let body = clip_request(&req.text, MAX_REQUEST_CHARS);
    let mut lines = body.lines();
    let first = lines.next().unwrap_or("");
    let mut entry = format!("{}. {first}", req.seq);
    for line in lines {
        entry.push('\n');
        if !line.is_empty() {
            entry.push_str("   ");
            entry.push_str(line);
        }
    }
    entry
}

/// Render the deterministic `<user-requests>` block in exact chronological
/// order; empty when the branch has no real user requests.
///
/// For normal sessions every request is listed in full order (`1.`, `2.`, …).
/// When a very long session would exceed [`MAX_BLOCK_CHARS`], request #1 (the
/// original request) and the most recent requests are preserved with a count
/// of omitted middle requests.
pub(super) fn user_requests_block(requests: &[UserRequest]) -> String {
    if requests.is_empty() {
        return String::new();
    }
    let entries: Vec<String> = requests.iter().map(format_entry).collect();
    let full = format!("{USER_REQUESTS_OPEN}\n{USER_REQUESTS_CAPTION}\n{}\n{USER_REQUESTS_CLOSE}", entries.join("\n"));
    if full.chars().count() <= MAX_BLOCK_CHARS || entries.len() <= 2 {
        return full;
    }

    let first = &entries[0];
    let header_footer = USER_REQUESTS_OPEN.len() + 1 + USER_REQUESTS_CAPTION.len() + 1 + 1 + USER_REQUESTS_CLOSE.len();
    let omit_reserve = 50;
    let mut used = header_footer + first.chars().count();
    let mut kept_tail = Vec::new();
    for idx in (1..entries.len()).rev() {
        let cost = 1 + entries[idx].chars().count();
        if !kept_tail.is_empty() && used + cost + omit_reserve > MAX_BLOCK_CHARS {
            break;
        }
        used += cost;
        kept_tail.push(idx);
    }
    kept_tail.reverse();
    let omitted = kept_tail.first().copied().unwrap_or(entries.len()).saturating_sub(1);

    let mut lines = Vec::with_capacity(kept_tail.len() + 4);
    lines.push(USER_REQUESTS_OPEN.to_owned());
    lines.push(USER_REQUESTS_CAPTION.to_owned());
    lines.push(first.clone());
    if omitted > 0 {
        let noun = if omitted == 1 { "request" } else { "requests" };
        lines.push(format!("... ({omitted} earlier {noun} omitted)"));
    }
    for idx in kept_tail {
        lines.push(entries[idx].clone());
    }
    lines.push(USER_REQUESTS_CLOSE.to_owned());
    lines.join("\n")
}

/// Keep a current-request payload bounded by preserving both its opening and
/// trailing portions on UTF-8 character boundaries when it exceeds `max_chars`.
fn clip_current_request(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let marker_reserve = 48;
    let budget = max_chars.saturating_sub(marker_reserve);
    let head_chars = (budget * 3) / 5;
    let tail_chars = budget.saturating_sub(head_chars);
    let head_end = text.char_indices().nth(head_chars).map_or(text.len(), |(at, _)| at);
    let tail_start = text.char_indices().nth(total.saturating_sub(tail_chars)).map_or(text.len(), |(at, _)| at);
    let omitted = total.saturating_sub(head_chars + tail_chars);
    format!("{}\n\n... ({omitted} chars omitted) ...\n\n{}", text[..head_end].trim_end(), text[tail_start..].trim_start())
}

/// Neutralize any standalone closing-tag line inside raw user text so
/// `strip_tag_blocks` / `find_line_close` cannot terminate the enclosing
/// managed block prematurely on re-compaction.
fn neutralize_closing_lines(text: &str, close: &str) -> String {
    let escaped = close.strip_prefix('<').map_or_else(|| close.to_owned(), |rest| format!("&lt;{rest}"));
    let mut out = String::with_capacity(text.len());
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if let Some(cr) = line.strip_suffix('\r') {
            if cr == close {
                out.push_str(&escaped);
                out.push('\r');
            } else {
                out.push_str(line);
            }
        } else if line == close {
            out.push_str(&escaped);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Render the verbatim `<current-request>` block when an active in-progress
/// user message was cut before `first_kept_entry_id`; empty otherwise.
pub(super) fn current_request_block(current: Option<&(usize, String)>) -> String {
    let Some((seq, text)) = current else {
        return String::new();
    };
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    let clipped = clip_current_request(text, MAX_CURRENT_REQUEST_CHARS);
    let safe = neutralize_closing_lines(&clipped, CURRENT_REQUEST_CLOSE);
    format!("{CURRENT_REQUEST_OPEN}\nCurrent user request (message #{seq}, verbatim — still in progress):\n{safe}\n{CURRENT_REQUEST_CLOSE}")
}
