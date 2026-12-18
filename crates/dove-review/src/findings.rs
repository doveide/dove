//! A reviewer agent's findings as threads.
//!
//! The reviewer agent returns `{verdict, summary, issues}` where each issue
//! is `{path: "src/lib.rs:88", severity, problem, fix}`. Each issue becomes a
//! thread in state finding on its line, and waits for the user: send it to
//! the worker, add it to the review, or dismiss it.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::model::{Agent, Anchor, Author, Comment, Severity, Side, Thread, ThreadId, ThreadState, Timestamp};
use crate::review::{Refused, Review, Sent, Transition, set_state};

/// Whether the reviewer lets the change through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Nothing blocks the change.
    Approve,
    /// Something must be fixed first.
    Changes,
}

/// One problem a reviewer found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// Where: a path, with a line (`src/lib.rs:88`) or lines
    /// (`src/lib.rs:88-92`) counted from 1. Without a line the issue is put
    /// on the file's first line.
    pub path: String,
    /// How much it matters.
    pub severity: Severity,
    /// What is wrong and what it breaks.
    pub problem: String,
    /// The change that resolves it.
    #[serde(default)]
    pub fix: String,
}

impl Issue {
    /// The path and the lines (0-based, end exclusive) of `path`.
    pub fn location(&self) -> (&str, Range<usize>) {
        let whole = (self.path.as_str(), 0..1);
        let Some((path, lines)) = self.path.rsplit_once(':') else { return whole };
        let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
        match (first.trim().parse::<usize>(), last.trim().parse::<usize>()) {
            (Ok(first), Ok(last)) if first >= 1 && last >= first => (path, first - 1..last),
            _ => whole,
        }
    }
}

/// What the reviewer agent returns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerReport {
    /// Whether the change may go through.
    pub verdict: Verdict,
    /// The review in a sentence or two.
    #[serde(default)]
    pub summary: String,
    /// The problems found, most severe first.
    #[serde(default)]
    pub issues: Vec<Issue>,
}

impl ReviewerReport {
    /// Read the reviewer agent's structured output.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }

    /// Read a report out of what a finished Flock agent sends its lead:
    /// `<agent-report from="Reviewer" agent="reviewer" ...>` with the output between
    /// `<output>` and `</output>`. The output may be the JSON alone or the
    /// JSON in a fenced block. `None` when there is no report in it: another
    /// agent's result, or a reviewer that failed.
    pub fn from_result(body: &str) -> Option<Self> {
        let output = match (body.find("<output>"), body.rfind("</output>")) {
            (Some(start), Some(end)) if start + "<output>".len() <= end => &body[start + "<output>".len()..end],
            _ => body,
        };
        let (start, end) = (output.find('{')?, output.rfind('}')?);
        if start >= end {
            return None;
        }
        Self::from_json(&output[start..=end]).ok()
    }
}

impl Review {
    /// Turn a reviewer's issues into finding threads.
    ///
    /// The threads get the ids `first_id`, `first_id + 1` and so on, in the
    /// order of `issues`; the ids are returned. Each is anchored on the new
    /// side of its file at the issue's lines, and its one comment, written
    /// by `reviewer`, is the problem with the fix as a second paragraph.
    /// `file` gives the current text of a path so the anchor can hold the
    /// lines it is on; for a path it does not know the anchor has no text.
    /// `edit` is the number of the change's latest edit.
    ///
    /// Refused, with nothing imported, when one of the ids is taken.
    pub fn import_findings<'a>(
        &mut self,
        issues: &[Issue],
        reviewer: &Agent,
        first_id: ThreadId,
        time: Timestamp,
        edit: u32,
        file: impl Fn(&str) -> Option<&'a str>,
    ) -> Result<Vec<ThreadId>, Refused> {
        let ids: Vec<ThreadId> = (0..issues.len() as u64).map(|offset| ThreadId(first_id.0 + offset)).collect();
        if let Some(&taken) = ids.iter().find(|&&id| self.thread(id).is_some()) {
            return Err(Refused::DuplicateThread(taken));
        }
        let mut line_cache: std::collections::HashMap<&str, Option<(&'a str, dove_diff::LineIndex)>> = std::collections::HashMap::new();
        for (issue, &id) in issues.iter().zip(&ids) {
            let (path, range) = issue.location();
            let entry = line_cache.entry(path).or_insert_with(|| file(path).map(|text| (text, dove_diff::LineIndex::new(text))));
            let anchor = match entry {
                Some((text, lines)) => Anchor::capture_with(path, Side::New, range, text, lines, edit),
                None => Anchor {
                    path: path.to_owned(),
                    side: Side::New,
                    range,
                    text: String::new(),
                    before: Vec::new(),
                    after: Vec::new(),
                    edit,
                },
            };
            let (problem, fix) = (issue.problem.trim(), issue.fix.trim());
            let body = if fix.is_empty() { problem.to_owned() } else { format!("{problem}\n\n{fix}") };
            self.threads.push(Thread {
                id,
                anchor,
                state: ThreadState::Finding,
                outdated: None,
                comments: vec![Comment { author: Author::Agent(reviewer.clone()), body, suggestion: None, time }],
                addressed_to: None,
                edits: Vec::new(),
                severity: Some(issue.severity),
                kept: false,
                applied: None,
                closed_from: None,
            });
        }
        Ok(ids)
    }

    /// Send a finding to `to` now ("Send to Worker"): finding to open. The
    /// message is a review of one comment, carrying the reviewer's words.
    pub fn send_finding(&mut self, id: ThreadId, to: Agent) -> Result<Sent, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Finding], "send the finding")?;
        thread.addressed_to = Some(to.clone());
        let transition = set_state(thread, ThreadState::Open);
        Ok(Sent { messages: vec![self.message_for(to, &[id], true)], transitions: vec![transition] })
    }

    /// Put a finding into the review, addressed to `to` ("Add to review"):
    /// finding to pending. It goes out with the next review.
    pub fn add_finding_to_review(&mut self, id: ThreadId, to: Agent) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Finding], "add the finding to the review")?;
        thread.addressed_to = Some(to);
        Ok(set_state(thread, ThreadState::Pending))
    }

    /// Dismiss a finding: it is closed, as dismissed.
    pub fn dismiss(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Finding], "dismiss")?;
        thread.closed_from = Some(ThreadState::Finding);
        Ok(set_state(thread, ThreadState::Dismissed))
    }
}
