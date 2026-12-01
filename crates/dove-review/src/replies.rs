//! An agent's answers, put back in their threads.
//!
//! A message with threads ends by asking the agent to answer in a thread
//! with a paragraph that starts with its id: `[t5] Added a max wait.` What
//! the agent then writes (its reply in the transcript, a worker's result)
//! is read here: every paragraph that opens with the id of a thread the
//! agent was asked about is that thread's reply. Everything else stays in
//! the transcript.

use crate::model::ThreadId;

/// The replies in `text` to the threads `asked` (the ones the agent was
/// sent and has not answered yet), in the order they appear. A reply is the
/// paragraph that opens with the thread's id, up to the next blank line
/// outside a code fence. A reply that names several threads
/// (`[t5] [t6] Both fixed.`) is a reply in each. Two replies to the same
/// thread are joined as paragraphs. Ids the agent was not asked about are
/// left as text, so a mention of another thread does not end up in it.
///
/// The id may follow the markdown a model puts before a paragraph (a list
/// mark, a quote, a heading, bold) and may itself be bold or code:
/// `- **[t5]**: done` is a reply to t5 saying "done".
pub fn parse_replies(text: &str, asked: &[ThreadId]) -> Vec<(ThreadId, String)> {
    let mut replies: Vec<(Vec<ThreadId>, Vec<&str>)> = Vec::new();
    // Whether the last reply is still being read, and whether that is
    // inside a code fence.
    let (mut reading, mut fenced) = (false, false);
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```");
        if fenced {
            if reading && let Some((_, lines)) = replies.last_mut() {
                lines.push(line);
            }
            fenced = !fence;
            continue;
        }
        if let Some((ids, rest)) = reply_start(line, asked) {
            replies.push((ids, vec![rest]));
            reading = true;
        } else if line.trim().is_empty() {
            // A heading that is only the id ("### [t5]") takes the
            // paragraph after it.
            reading = reading && replies.last().is_some_and(|(_, lines)| lines.iter().all(|line| line.trim().is_empty()));
        } else {
            if reading && let Some((_, lines)) = replies.last_mut() {
                lines.push(line);
            }
            fenced = fence;
        }
    }
    let mut out: Vec<(ThreadId, String)> = Vec::new();
    for (ids, lines) in replies {
        let body = lines.join("\n").trim().to_owned();
        if body.is_empty() {
            continue;
        }
        for id in ids {
            match out.iter_mut().find(|(known, _)| *known == id) {
                Some((_, joined)) => {
                    joined.push_str("\n\n");
                    joined.push_str(&body);
                }
                None => out.push((id, body.clone())),
            }
        }
    }
    out
}

/// Whether `line` opens a reply: the threads it names, and the rest of the
/// line after them.
fn reply_start<'a>(line: &'a str, asked: &[ThreadId]) -> Option<(Vec<ThreadId>, &'a str)> {
    let mut rest = strip_lead(line);
    let mut ids = Vec::new();
    loop {
        let after = rest.trim_start_matches(['*', '_', '`', ' ', ',']);
        let Some((id, tail)) = thread_tag(after) else { break };
        if !asked.contains(&id) {
            break;
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
        rest = tail;
    }
    if ids.is_empty() {
        return None;
    }
    let rest = rest.trim_start_matches(['*', '_', '`', ' ', ',', ':', '-', '\u{2013}', '\u{2014}']);
    Some((ids, rest))
}

/// `line` without what markdown puts before a paragraph: indentation, a
/// list mark, a quote mark, a heading's hashes.
fn strip_lead(line: &str) -> &str {
    let mut rest = line.trim_start();
    loop {
        let before = rest;
        for mark in ["- ", "* ", "+ ", "> ", ">"] {
            if let Some(after) = rest.strip_prefix(mark) {
                rest = after.trim_start();
            }
        }
        let hashes = rest.len() - rest.trim_start_matches('#').len();
        if hashes > 0 && rest[hashes..].starts_with(' ') {
            rest = rest[hashes..].trim_start();
        }
        // A numbered list: "1. " or "1) ".
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits > 0 && (rest[digits..].starts_with(". ") || rest[digits..].starts_with(") ")) {
            rest = rest[digits + 2..].trim_start();
        }
        if rest == before {
            return rest;
        }
    }
}

/// `[t5]` at the start of `text`: the id and what follows it.
fn thread_tag(text: &str) -> Option<(ThreadId, &str)> {
    let inner = text.strip_prefix("[t")?;
    let digits = inner.len() - inner.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let tail = inner[digits..].strip_prefix(']')?;
    let id = inner[..digits].parse().ok()?;
    Some((ThreadId(id), tail))
}
