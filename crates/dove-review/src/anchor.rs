//! Keeping threads on their code while the file changes.

use std::ops::Range;

use dove_diff::{Diff, LineIndex, RangeMapping};

use crate::model::{Outdated, Side, ThreadId, ThreadState};
use crate::review::{Refused, Review, Transition, set_state};

/// How far either side of where an outdated thread sits "Move to" looks for
/// the text the thread was written on.
pub const MOVE_REACH: usize = 20;

/// What an edit did to one thread's anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RemapOutcome {
    /// Every anchored line is unchanged: the range moved with them.
    Shifted,
    /// Anchored lines were changed by an edit that names the thread: the
    /// anchor is now on the lines that replaced them, and a thread the agent
    /// had not answered yet is "to check".
    Followed,
    /// Anchored lines were changed by an edit that does not name the
    /// thread: it is outdated, keeps the text it was written on, and sits on
    /// the nearest line that survived.
    Outdated,
    /// The lines changed under a thread that is not flagged for it: one
    /// that is resolved or dismissed, or one that was outdated already. It
    /// sits on the nearest line that survived.
    Displaced,
}

/// A thread whose anchor an edit moved or broke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remapped {
    /// The thread.
    pub thread: ThreadId,
    /// What happened to its anchor.
    pub outcome: RemapOutcome,
    /// The lines it was on before the edit.
    pub from: Range<usize>,
    /// The lines it is on now.
    pub to: Range<usize>,
    /// The state change that came with it, if any.
    pub transition: Option<Transition>,
}

impl Review {
    /// Carry the threads of `path` through an edit to that file.
    ///
    /// `diff` is the diff from the file before the edit to the file after
    /// it, made with the default options, and `new_text` is the file after
    /// it. `edit` is the edit's number in the change, and `names` are the
    /// threads the edit says it answers: the ones an agent names while it
    /// handles a review message. Call this after every edit to the file,
    /// whoever made it; an undo is an edit too.
    ///
    /// Threads on the new side of `path` are remapped; the old side of a
    /// change never changes. Returns the threads whose anchor moved or
    /// broke. A named thread also gets the edit added to its follow-up
    /// edits, whether or not the edit touched its lines.
    pub fn remap(&mut self, path: &str, diff: &Diff, new_text: &str, edit: u32, names: &[ThreadId]) -> Vec<Remapped> {
        self.remap_except(path, diff, new_text, edit, names, None)
    }

    /// [`Review::remap`], leaving out the thread whose own application or
    /// undo is the edit: that thread's anchor is set by the caller.
    pub(crate) fn remap_except(
        &mut self,
        path: &str,
        diff: &Diff,
        new_text: &str,
        edit: u32,
        names: &[ThreadId],
        except: Option<ThreadId>,
    ) -> Vec<Remapped> {
        let new_lines = diff.new_lines();
        let old_length = diff.old_lines().len();
        let mut remapped = Vec::new();
        for thread in &mut self.threads {
            if thread.anchor.path != path || thread.anchor.side != Side::New || Some(thread.id) == except {
                continue;
            }
            let named = names.contains(&thread.id);
            if named && !thread.edits.contains(&edit) {
                thread.edits.push(edit);
            }
            thread.anchor.edit = edit;
            let from = thread.anchor.range.clone();
            // An anchor past the end of the old text means the caller's
            // texts and the review disagree; clamp rather than panic.
            let known = from.start.min(old_length)..from.end.min(old_length);
            let (outcome, transition) = match diff.map_range(dove_diff::Side::Old, known) {
                RangeMapping::Kept(to) => {
                    for comment in &mut thread.comments {
                        if let Some(suggestion) = &mut comment.suggestion
                            && suggestion.replaces == from
                        {
                            suggestion.replaces = to.clone();
                        }
                    }
                    thread.anchor.range = to;
                    thread.anchor.recapture_context(new_text, new_lines);
                    (RemapOutcome::Shifted, None)
                }
                RangeMapping::Changed { replaced_by, nearest } => {
                    let sits = nearest.map_or(0..0, |line| line..line + 1);
                    if thread.outdated.is_some() || matches!(thread.state, ThreadState::Resolved | ThreadState::Dismissed) {
                        thread.anchor.range = sits;
                        thread.anchor.recapture_context(new_text, new_lines);
                        (RemapOutcome::Displaced, None)
                    } else if named {
                        thread.anchor.range = if replaced_by.is_empty() { sits } else { replaced_by };
                        thread.anchor.recapture_with(new_text, new_lines);
                        let answered = matches!(thread.state, ThreadState::Open | ThreadState::Working);
                        (RemapOutcome::Followed, answered.then(|| set_state(thread, ThreadState::ToCheck)))
                    } else {
                        thread.anchor.range = sits;
                        thread.anchor.recapture_context(new_text, new_lines);
                        thread.outdated = Some(Outdated { edit, move_to: 0..0, written_on: from.clone() });
                        (RemapOutcome::Outdated, None)
                    }
                }
            };
            // Where "Move to" points depends on the text around the thread,
            // which this edit may have changed.
            if let Some(outdated) = &mut thread.outdated {
                outdated.move_to = best_match(&thread.anchor.text, new_text, new_lines, thread.anchor.range.start);
            }
            let to = thread.anchor.range.clone();
            if outcome != RemapOutcome::Shifted || from != to {
                remapped.push(Remapped { thread: thread.id, outcome, from, to, transition });
            }
        }
        remapped
    }

    /// Move an outdated thread to where its text was found again ("Move to
    /// L57"): the thread is no longer outdated, keeps the state it had
    /// underneath, and is anchored on [`Outdated::move_to`] of `text`, the
    /// file as it is now. Returns the lines it is on.
    pub fn move_to_match(&mut self, id: ThreadId, text: &str) -> Result<Range<usize>, Refused> {
        let thread = self.thread_mut(id)?;
        let Some(outdated) = thread.outdated.take() else {
            return Err(Refused::NotOutdated(id));
        };
        thread.anchor.range = outdated.move_to;
        thread.anchor.recapture(text);
        let to = thread.anchor.range.clone();
        // An open suggestion replaces the lines the thread is on. One that
        // was applied keeps the lines it replaced.
        if thread.state != ThreadState::Applied {
            for suggestion in thread.comments.iter_mut().filter_map(|comment| comment.suggestion.as_mut()) {
                suggestion.replaces = to.clone();
            }
        }
        Ok(to)
    }

    /// A file of the change was renamed: its threads follow it.
    pub fn rename_file(&mut self, from: &str, to: &str) {
        for thread in &mut self.threads {
            if thread.anchor.path == from {
                thread.anchor.path = to.to_owned();
            }
        }
        if self.removed_files.remove(from) {
            self.removed_files.insert(to.to_owned());
        }
        for notice in &mut self.notices {
            if notice.path == from {
                notice.path = to.to_owned();
            }
        }
    }

    /// A file of the change was deleted (`removed`), or came back. The
    /// threads of a deleted file stay, and are listed under "Removed files".
    pub fn set_file_removed(&mut self, path: &str, removed: bool) {
        if removed {
            self.removed_files.insert(path.to_owned());
        } else {
            self.removed_files.remove(path);
        }
    }

    /// Whether `path` is marked as deleted.
    pub fn is_file_removed(&self, path: &str) -> bool {
        self.removed_files.contains(path)
    }
}

/// Where the lines of `stored` are in `text` near line `sits`: the run of
/// as many lines, starting within [`MOVE_REACH`] lines of `sits`, in which
/// the most lines equal the stored ones (leading and trailing whitespace
/// aside). At least half must, and a single stored line must be found
/// exactly. The nearest run wins a tie. When nothing qualifies, the line at
/// `sits` itself.
pub(crate) fn best_match(stored: &str, text: &str, lines: &LineIndex, sits: usize) -> Range<usize> {
    let fallback = sits.min(lines.len())..(sits + 1).min(lines.len());
    let wanted: Vec<&str> = stored.split('\n').map(str::trim).collect();
    if stored.is_empty() || wanted.len() > lines.len() {
        return fallback;
    }
    let first = sits.saturating_sub(MOVE_REACH);
    let last = (sits + MOVE_REACH).min(lines.len() - wanted.len());
    let mut best: Option<(usize, usize, usize)> = None;
    for start in first..=last {
        let same = wanted.iter().enumerate().filter(|&(offset, line)| lines.line(text, start + offset).trim() == *line).count();
        let distance = start.abs_diff(sits);
        if same * 2 >= wanted.len() && same > 0 && best.is_none_or(|(most, nearest, _)| same > most || (same == most && distance < nearest))
        {
            best = Some((same, distance, start));
        }
    }
    best.map_or(fallback, |(_, _, start)| start..start + wanted.len())
}
