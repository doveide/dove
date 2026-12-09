//! The text that goes to an agent.
//!
//! A review is one message per addressed agent:
//!
//! ```text
//! Review of your change: 2 comments. Reply in each thread, fix with edits.
//!
//! [t5] crates/dove-git/src/gutter.rs:42
//! > edits.settled(debounce).await;
//! This can starve under steady typing. Add a max wait.
//!
//! [t6] crates/dove/src/settings.rs:112
//! > pub debounce_ms: u64,
//! Say the unit in the doc comment: milliseconds.
//!
//! Answer in a thread with a paragraph that starts with its id: [t5] what you did, or why not.
//! ```
//!
//! Threads come in file and line order. Each is its id and location, the
//! anchored lines quoted, the comment, and the suggestion (if any) as a
//! fenced `suggestion` block that replaces the quoted lines. The last line
//! says how to answer, so the answers can be put in their threads
//! ([`crate::parse_replies`]). A message has no final newline.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::model::{Agent, Comment, Thread, ThreadId, line_span};

/// A message for the caller to deliver to an agent. The model does not send
/// anything; whether this becomes a prompt or a steer is the caller's call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outgoing {
    /// The agent it is for.
    pub to: Agent,
    /// The message, byte for byte.
    pub text: String,
    /// The threads it is about, in the order they appear in it.
    pub threads: Vec<ThreadId>,
}

/// A suggestion the user applied themselves, which the agent it was
/// addressed to has not been told about yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AppliedNotice {
    pub thread: ThreadId,
    pub agent: Agent,
    pub path: String,
    /// The lines the replacement occupies now.
    pub now: Range<usize>,
    /// The lines that were replaced.
    pub was: Range<usize>,
}

/// One thread as it appears in a message: location, quoted lines, and
/// `comment` with its suggestion. The quoted lines lose the indentation
/// they share, so a line from deep inside a function reads as it does in
/// the comment card.
pub(crate) fn thread_block(thread: &Thread, comment: &Comment) -> String {
    let mut block = format!("[{}] {}", thread.id, thread.anchor.location());
    let quoted = thread.anchor.lines();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut filled = quoted.iter().filter(|line| !line.trim().is_empty());
    let shared = match filled.next() {
        Some(first) => filled.fold(&first[..indent(first)], |shared, line| {
            let same: usize = shared.chars().zip(line.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
            &shared[..same]
        }),
        None => "",
    };
    for line in &quoted {
        let line = line.strip_prefix(shared).unwrap_or(line.trim_start());
        block.push_str(if line.is_empty() { "\n>" } else { "\n> " });
        block.push_str(line);
    }
    let body = comment.body.trim();
    if !body.is_empty() {
        block.push('\n');
        block.push_str(body);
    }
    if let Some(suggestion) = &comment.suggestion {
        // A fence longer than any run of backticks inside, so the text
        // cannot close it early.
        let longest = suggestion.text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        block.push_str(&format!("\n{fence}suggestion\n"));
        for line in suggestion.lines() {
            block.push_str(line);
            block.push('\n');
        }
        block.push_str(&fence);
    }
    block
}

/// A review message: the opening line and the threads' blocks.
pub(crate) fn review_message(blocks: &[String]) -> String {
    let count = blocks.len();
    let comments = if count == 1 { "comment" } else { "comments" };
    format!("Review of your change: {count} {comments}. Reply in each thread, fix with edits.\n\n{}", blocks.join("\n\n"))
}

/// The one-line steer that takes back a comment whose message already went
/// out: the user applied its suggestion.
pub(crate) fn dropped_notice(thread: ThreadId) -> String {
    format!("Dropped [{thread}]: applied by the user")
}

/// The line that ends a message with threads: how to answer in one, so the
/// answer lands in its thread rather than only in the transcript.
pub(crate) fn reply_hint(first: ThreadId) -> String {
    format!("Answer in a thread with a paragraph that starts with its id: [{first}] what you did, or why not.")
}

/// The line that opens the next message to an agent after the user applied
/// suggestions addressed to it, so its picture of the files is current.
pub(crate) fn applied_notice(notices: &[&AppliedNotice]) -> String {
    let count = notices.len();
    let suggestions = if count == 1 { "suggestion" } else { "suggestions" };
    let places: Vec<String> =
        notices.iter().map(|notice| format!("{}:{} (was {})", notice.path, line_span(&notice.now), line_span(&notice.was))).collect();
    format!("You applied {count} {suggestions} yourself: {}", places.join(", "))
}
