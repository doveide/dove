//! Inline review threads as a pure model.
//!
//! A comment in a review is an instruction anchored to code. This crate is
//! what the review UI and the agent glue drive: the threads of one change,
//! the states they move through, the message that goes to an agent, and the
//! anchors that keep a thread on its code while the file is edited. It has
//! no UI, no I/O, no clock and no randomness: ids and times are passed in,
//! file texts are passed in, and messages come back as strings for the
//! caller to deliver.
//!
//! # The model
//!
//! A [`Review`] holds the [`Thread`]s of one change (one agent's edits,
//! numbered in arrival order). A thread has an [`Anchor`] (a run of lines of
//! one file), a [`ThreadState`], [`Comment`]s by the user or by agents
//! ([`Author`]), the [`Agent`] it is addressed to, the numbers of the
//! follow-up edits that answered it, and for a reviewer's finding a
//! [`Severity`]. A comment may carry a [`Suggestion`]: a replacement for the
//! anchored lines.
//!
//! Lines are 0-based with an exclusive end, as in `dove-diff`. What is shown
//! to people and agents counts from 1: [`line_label`] gives `L43–45`,
//! [`Anchor::location`] gives `path:43-45`.
//!
//! # States
//!
//! Every change to a thread is a method on [`Review`]. It either does the
//! thing and returns what changed (a [`Transition`], or a richer result that
//! contains one), or returns [`Refused`] with the reason and changes
//! nothing.
//!
//! | From | Action | To | Method |
//! |---|---|---|---|
//! | (a line) | C, or click the lane | draft | [`Review::start_draft`] |
//! | draft | Enter | pending | [`Review::add_to_review`] |
//! | draft, pending | Ctrl Enter | open | [`Review::send_now`] |
//! | draft | Esc | draft, kept as one line | [`Review::keep_draft`], then [`Review::continue_draft`] or [`Review::discard`] |
//! | pending | Send review | open | [`Review::send_review`] |
//! | open | the agent starts | working | [`Review::agent_started`], [`Review::agent_started_all`] |
//! | working | the agent replies, with its edits | to check | [`Review::agent_replied`] |
//! | working | Stop | open | [`Review::stop`] |
//! | to check | Resolve | resolved | [`Review::resolve`] |
//! | to check | the user replies | open, sent at once | [`Review::reply`] |
//! | open, working | the user adds to it | the same, sent at once | [`Review::reply`] |
//! | resolved | Alt R | to check | [`Review::reopen`] |
//! | finding | Send to Worker | open | [`Review::send_finding`] |
//! | finding | Add to review | pending | [`Review::add_finding_to_review`] |
//! | finding | Dismiss | dismissed | [`Review::dismiss`] |
//! | draft, pending, open | Apply your own suggestion | applied | [`Review::apply_suggestion`] |
//! | applied | Undo | the state it came from | [`Review::undo_apply`] |
//! | any not closed | its code is changed by an edit that does not name it | the same, flagged outdated | [`Review::remap`] |
//! | outdated | Move to L57 | the same, on the new lines | [`Review::move_to_match`] |
//! | outdated | Resolve | resolved | [`Review::resolve`] |
//!
//! Resolved, dismissed and applied are the closed states
//! ([`ThreadState::is_closed`]). Outdated is not a state but a flag
//! ([`Thread::outdated`]) over the state the thread keeps underneath.
//! Resolving is the user's alone: an agent's reply never closes a thread.
//!
//! Beside the table, [`Review::edit_body`], [`Review::set_suggestion`] and
//! [`Review::address_to`] change a comment that has not been sent, and
//! [`Review::remove_from_review`] takes a pending comment back out.
//!
//! # Sending
//!
//! Sending returns [`Outgoing`] messages: the agent, the text, the threads.
//! The model does not deliver them, and does not decide between prompting
//! an idle agent and steering a running one.
//!
//! [`Review::send_review`] makes one message per agent addressed, with that
//! agent's threads in file and line order:
//!
//! ```
//! use dove_review::{Agent, Anchor, Review, Side, ThreadId, Timestamp};
//!
//! let file = "fn settle() {\n    edits.settled(debounce).await;\n}\n";
//! let worker = Agent::new("session-1", "Worker");
//! let mut review = Review::new();
//! let id = ThreadId(5);
//! let anchor = Anchor::capture("src/gutter.rs", Side::New, 1..2, file, 1);
//! review.start_draft(id, anchor, worker, Timestamp(0)).unwrap();
//! review.edit_body(id, "This can starve under steady typing. Add a max wait.").unwrap();
//! review.set_suggestion(id, Some("    edits.settled_within(debounce, max_wait).await;".into())).unwrap();
//! review.add_to_review(id).unwrap();
//!
//! let sent = review.send_review(false).unwrap();
//! assert_eq!(
//!     sent.messages[0].text,
//!     "Review of your change: 1 comment. Reply in each thread, fix with edits.\n\
//!      \n\
//!      [t5] src/gutter.rs:2\n\
//!      > edits.settled(debounce).await;\n\
//!      This can starve under steady typing. Add a max wait.\n\
//!      ```suggestion\n    edits.settled_within(debounce, max_wait).await;\n```\n\
//!      \n\
//!      Answer in a thread with a paragraph that starts with its id: [t5] what you did, or why not."
//! );
//! ```
//!
//! Each thread is its id and location, the anchored lines quoted without
//! the indentation they share, the comment, and the suggestion, if there is
//! one, as a fenced `suggestion` block that replaces the quoted lines. The
//! last line asks for answers in a form [`parse_replies`] reads back into
//! their threads. The message has no final newline. [`Review::send_now`]
//! and [`Review::send_finding`] send a review of one comment. A user's
//! reply ([`Review::reply`]) is the thread's block alone, without the
//! opening line.
//!
//! # Answers
//!
//! [`parse_replies`] finds the paragraphs an agent opened with a thread's
//! id (`[t5] Added a max wait.`); each goes to [`Review::agent_replied`].
//!
//! # Anchors
//!
//! An [`Anchor`] stores the path, the side of the change, the lines, their
//! text, three lines of context either side, and the number of the edit it
//! is counted against. After every edit to a file the caller diffs the file
//! before and after with `dove-diff` and calls [`Review::remap`]:
//!
//! - lines that are all unchanged shift with the text;
//! - lines changed by an edit that names the thread (an agent's follow-up)
//!   move the anchor onto what replaced them, and the thread is "to check";
//! - lines changed by any other edit make the thread outdated: it keeps the
//!   text it was written on, sits on the nearest surviving line, and offers
//!   [`Outdated::move_to`], the best match of its text nearby.
//!
//! Anchors on the old side of a change never move; that text is fixed.
//! [`Review::rename_file`] and [`Review::set_file_removed`] follow renames
//! and deletions.
//!
//! # Applying your own suggestion
//!
//! [`Review::apply_suggestion`] takes the file's text and returns the new
//! text for the caller to write; the thread becomes applied and anchors on
//! the replacement. Nothing is sent, with one exception: if the comment had
//! already gone out and the agent has not started on it, the result carries
//! the steer "Dropped \[t5\]: applied by the user". The next message to that
//! agent opens with "You applied 1 suggestion yourself: ...", unless
//! [`Review::change_kept`] or [`Review::undo_apply`] comes first.
//!
//! # Findings
//!
//! [`ReviewerReport::from_json`] reads a reviewer agent's output and
//! [`Review::import_findings`] turns its [`Issue`]s into threads in state
//! finding, which wait for the user.
//!
//! # What the views read
//!
//! [`Review::counts`] for the review bar, [`Review::pending_by_agent`] for
//! its Send button, [`Review::files`] for the Threads pane,
//! [`Review::markers`] and [`Review::marker_at`] for the lane, and the
//! threads themselves ([`Review::threads`], [`Review::thread`]) for the
//! cards.
//!
//! # Saving
//!
//! [`Review::to_json`] and [`Review::from_json`] store a review with its
//! session in a versioned form ([`FORMAT_VERSION`]).

mod anchor;
mod apply;
mod findings;
mod message;
mod model;
mod persist;
mod replies;
mod review;
mod views;

#[cfg(test)]
mod tests;

pub use anchor::{MOVE_REACH, RemapOutcome, Remapped};
pub use apply::{AppliedSuggestion, UndoneSuggestion};
pub use findings::{Issue, ReviewerReport, Verdict};
pub use message::Outgoing;
pub use model::{
    Agent, Anchor, Applied, Author, CONTEXT_LINES, Comment, Outdated, Severity, Side, Suggestion, Thread, ThreadId, ThreadState, Timestamp,
    line_label,
};
pub use persist::{FORMAT_VERSION, LoadError};
pub use replies::parse_replies;
pub use review::{Refused, Review, Sent, Transition};
pub use views::{Counts, FileThreads, LineMarker, Marker, ThreadFilter, ThreadSummary};
