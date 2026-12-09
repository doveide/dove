//! Applying the user's own suggestion, and undoing it.
//!
//! Applying edits the file as the user: no agent runs and nothing is sent,
//! except a one-line steer when the comment's message had already gone out
//! and the agent has not started on it. The model returns the new file text;
//! writing it, through an open buffer or to disk, is the caller's.

use std::ops::Range;

use dove_diff::{Diff, DiffOptions, LineEnding, LineIndex};

use crate::anchor::Remapped;
use crate::message::{AppliedNotice, Outgoing, dropped_notice};
use crate::model::{Applied, Side, ThreadId, ThreadState};
use crate::review::{Refused, Review, Transition, set_state};

/// What applying a suggestion did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedSuggestion {
    /// The file with the suggestion applied. Write this.
    pub text: String,
    /// The thread's move to applied.
    pub transition: Transition,
    /// The lines that were replaced, as they were numbered before.
    pub was: Range<usize>,
    /// The lines the replacement occupies now, where the thread is anchored.
    pub now: Range<usize>,
    /// When the comment's message had already gone out and the agent had
    /// not started on it: the steer that tells it to drop the comment.
    /// Deliver it now.
    pub steer: Option<Outgoing>,
    /// The other threads of the file whose anchors the edit moved or broke.
    pub remapped: Vec<Remapped>,
}

/// What undoing an applied suggestion did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoneSuggestion {
    /// The file with the original lines back. Write this.
    pub text: String,
    /// The thread's return to the state it was applied from.
    pub transition: Transition,
    /// When the agent had been told to drop the comment: the comment again,
    /// to deliver now, since the thread is open once more.
    pub resend: Option<Outgoing>,
    /// The other threads of the file whose anchors the edit moved or broke.
    pub remapped: Vec<Remapped>,
}

impl Review {
    /// Whether [`Review::apply_suggestion`] would go through for thread
    /// `id` on `text`, and if not, why: what decides whether the suggestion
    /// block offers Apply, shows it disabled, or says "Can't apply".
    pub fn can_apply(&self, id: ThreadId, text: &str) -> Result<(), Refused> {
        let thread = self.thread(id).ok_or(Refused::NoSuchThread(id))?;
        if thread.own_suggestion().is_none() {
            return Err(Refused::NoSuggestion(id));
        }
        match thread.state {
            ThreadState::Draft | ThreadState::Pending | ThreadState::Open => {}
            ThreadState::Working => return Err(Refused::AgentWorking(id)),
            state => return Err(Refused::WrongState { thread: id, state, action: "apply the suggestion" }),
        }
        if thread.anchor.side == Side::Old {
            return Err(Refused::OldSide(id));
        }
        if thread.outdated.is_some() {
            return Err(Refused::Outdated(id));
        }
        if !holds(text, &LineIndex::new(text), &thread.anchor.range, &thread.anchor.lines()) {
            return Err(Refused::RangeChanged(id));
        }
        Ok(())
    }

    /// Whether [`Review::undo_apply`] would go through for thread `id` on
    /// `text`, and if not, why: Undo is offered only while the replaced
    /// lines are still exactly the suggestion.
    pub fn can_undo_apply(&self, id: ThreadId, text: &str) -> Result<(), Refused> {
        let thread = self.thread(id).ok_or(Refused::NoSuchThread(id))?;
        if thread.state != ThreadState::Applied || thread.applied.is_none() {
            return Err(Refused::WrongState { thread: id, state: thread.state, action: "undo" });
        }
        if thread.outdated.is_some() {
            return Err(Refused::Outdated(id));
        }
        let suggested = thread.own_suggestion().map(|suggestion| suggestion.lines()).unwrap_or_default();
        if !holds(text, &LineIndex::new(text), &thread.anchor.range, &suggested) {
            return Err(Refused::LinesChangedSince(id));
        }
        Ok(())
    }

    /// Apply the suggestion the user wrote in thread `id` to `text`, the
    /// current content of the thread's file. `edit` is the number the
    /// application gets in the change ("Edit 4 · you").
    ///
    /// Allowed from draft, pending and open. Refused when the thread has no
    /// suggestion of the user's, while the addressed agent is working on
    /// it, when the thread is outdated, and when the anchored lines no
    /// longer hold the text the suggestion was written against.
    ///
    /// The thread becomes applied and is anchored on the replacement lines.
    /// A pending comment thereby leaves the review. The agent the thread is
    /// addressed to is told with the next message that goes to it; see
    /// [`Review::change_kept`] for when that never happens. The other
    /// threads of the file are remapped through the edit here, so the
    /// caller must not call [`Review::remap`] for it again.
    pub fn apply_suggestion(&mut self, id: ThreadId, text: &str, edit: u32) -> Result<AppliedSuggestion, Refused> {
        self.can_apply(id, text)?;
        let thread = self.thread_mut(id)?;
        let replacement: Vec<String> =
            thread.own_suggestion().ok_or(Refused::NoSuggestion(id))?.lines().into_iter().map(str::to_owned).collect();
        let lines = LineIndex::new(text);
        let was = thread.anchor.range.clone();
        let new_text = replace_lines(text, &lines, &was, &replacement);
        let now = was.start..was.start + replacement.len();
        let from = thread.state;
        let dropped = from == ThreadState::Open;
        thread.applied = Some(Applied { edit, from, was: was.clone(), original: thread.anchor.text.clone(), dropped });
        thread.anchor.range = now.clone();
        thread.anchor.edit = edit;
        thread.anchor.recapture(&new_text);
        thread.kept = false;
        let transition = set_state(thread, ThreadState::Applied);
        let (path, agent) = (thread.anchor.path.clone(), thread.addressed_to.clone());

        let steer = agent.clone().filter(|_| dropped).map(|to| Outgoing { to, text: dropped_notice(id), threads: vec![id] });
        if let Some(agent) = agent {
            self.notices.push(AppliedNotice { thread: id, agent, path: path.clone(), now: now.clone(), was: was.clone() });
        }
        let diff = Diff::new(text, &new_text, &DiffOptions::default());
        let remapped = self.remap_except(&path, &diff, &new_text, edit, &[], Some(id));
        Ok(AppliedSuggestion { text: new_text, transition, was, now, steer, remapped })
    }

    /// Undo the application of thread `id`'s suggestion in `text`, the
    /// current content of its file. `edit` is the number the undo gets in
    /// the change.
    ///
    /// Refused unless the thread is applied, when it is outdated, and when
    /// the replaced lines are no longer exactly the suggestion.
    ///
    /// The original lines come back and the thread returns to where it was:
    /// a draft with its composer open, a pending comment back in the
    /// review, a sent one open again. If the agent had not been told about
    /// the application yet, it never is. The other threads of the file are
    /// remapped here, as for applying.
    pub fn undo_apply(&mut self, id: ThreadId, text: &str, edit: u32) -> Result<UndoneSuggestion, Refused> {
        self.can_undo_apply(id, text)?;
        let thread = self.thread_mut(id)?;
        let Some(applied) = thread.applied.clone() else {
            return Err(Refused::WrongState { thread: id, state: thread.state, action: "undo" });
        };
        let lines = LineIndex::new(text);
        let now = thread.anchor.range.clone();

        let original: Vec<String> =
            if applied.was.is_empty() { Vec::new() } else { applied.original.split('\n').map(str::to_owned).collect() };
        let new_text = replace_lines(text, &lines, &now, &original);
        thread.applied = None;
        thread.anchor.range = applied.was.clone();
        thread.anchor.edit = edit;
        thread.anchor.recapture(&new_text);
        let transition = set_state(thread, applied.from);
        let (path, agent) = (thread.anchor.path.clone(), thread.addressed_to.clone());

        self.notices.retain(|notice| notice.thread != id);
        let resend = if applied.dropped { agent.map(|to| self.message_for(to, &[id], true)) } else { None };
        let diff = Diff::new(text, &new_text, &DiffOptions::default());
        let remapped = self.remap_except(&path, &diff, &new_text, edit, &[], Some(id));
        Ok(UndoneSuggestion { text: new_text, transition, resend, remapped })
    }
}

/// Whether the lines `range` of `text` are exactly `expected`.
fn holds(text: &str, lines: &LineIndex, range: &Range<usize>, expected: &[&str]) -> bool {
    range.end <= lines.len()
        && range.len() == expected.len()
        && range.clone().zip(expected).all(|(line, expected)| lines.line(text, line) == *expected)
}

/// `text` with the lines `range` replaced by `replacement`.
///
/// The new lines get the file's usual line ending. Whether the text ends
/// with a newline does not change, except that deleting the last line of a
/// text without one leaves the line before it, which has one.
fn replace_lines(text: &str, lines: &LineIndex, range: &Range<usize>, replacement: &[String]) -> String {
    let ending = lines.ending_style().unwrap_or(LineEnding::Lf).as_str();
    let span = lines.span(range.clone());
    let mut out = String::with_capacity(text.len() + replacement.iter().map(|line| line.len() + ending.len()).sum::<usize>());
    out.push_str(&text[..span.start]);
    // Lines put after a last line that has no newline need one before them.
    if !replacement.is_empty() && !out.is_empty() && !out.ends_with('\n') {
        out.push_str(ending);
    }
    let rest = &text[span.end..];
    // The last new line ends the way the text did there: with a newline
    // unless it is now the last line of a text that had none.
    let ends_text = rest.is_empty() && !lines.has_final_newline();
    for (index, line) in replacement.iter().enumerate() {
        out.push_str(line);
        if index + 1 < replacement.len() || !ends_text {
            out.push_str(ending);
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn replace(text: &str, range: Range<usize>, replacement: &[&str]) -> String {
        let replacement: Vec<String> = replacement.iter().map(|line| (*line).to_owned()).collect();
        replace_lines(text, &LineIndex::new(text), &range, &replacement)
    }

    #[test]
    fn replaced_lines_take_the_files_line_ending() {
        assert_eq!(replace("a\nb\nc\n", 1..2, &["B", "B2"]), "a\nB\nB2\nc\n");
        assert_eq!(replace("a\r\nb\r\nc\r\n", 1..3, &["X"]), "a\r\nX\r\n");
        assert_eq!(replace("a\nb\nc\n", 0..3, &[]), "");
        assert_eq!(replace("a\nb\nc\n", 1..2, &[]), "a\nc\n");
        assert_eq!(replace("a\nb\n", 1..1, &["new"]), "a\nnew\nb\n");
    }

    #[test]
    fn a_missing_final_newline_stays_missing() {
        assert_eq!(replace("a\nb", 1..2, &["B"]), "a\nB");
        assert_eq!(replace("a\nb", 1..2, &["B", "C"]), "a\nB\nC");
        assert_eq!(replace("a\nb", 0..1, &["A"]), "A\nb");
        // Deleting the unterminated last line leaves the line before it.
        assert_eq!(replace("a\nb", 1..2, &[]), "a\n");
        // Appending after it gives it the newline it now needs.
        assert_eq!(replace("a\nb", 2..2, &["c"]), "a\nb\nc");
        assert_eq!(replace("", 0..0, &["first"]), "first\n");
    }
}
