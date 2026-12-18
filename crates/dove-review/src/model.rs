//! What a review is made of: threads, comments, suggestions and anchors.

use std::fmt;
use std::ops::Range;

use dove_diff::LineIndex;
use serde::{Deserialize, Serialize};

/// How many lines either side of an anchored range are stored with it.
pub const CONTEXT_LINES: usize = 3;

/// The identity of a thread within its review. Shown as `t5`, which is also
/// how messages to an agent name a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ThreadId(pub u64);

impl fmt::Display for ThreadId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "t{}", self.0)
    }
}

/// When something happened, in milliseconds since the Unix epoch. The model
/// never reads a clock; it stores the times it is given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub i64);

/// An agent that writes comments or receives them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Agent {
    /// What tells this agent from every other: its session id, or whatever
    /// the caller uses to reach it. Two agents are the same when their ids
    /// are.
    pub id: String,
    /// The name shown for it: "Worker", "Reviewer".
    pub name: String,
}

impl Agent {
    /// An agent with this id and name.
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self { id: id.into(), name: name.into() }
    }
}

/// Who wrote a comment.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    /// The person reviewing.
    User,
    /// An agent.
    Agent(Agent),
}

/// Which text of the change an anchor is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The file as the change leaves it. Edits move anchors on this side.
    New,
    /// The file as it was before the change, for a comment on a removed
    /// line. That text never changes, so these anchors never move.
    Old,
}

/// How much a reviewer's finding matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Must be fixed before the change is kept.
    Blocker,
    /// Should be fixed.
    Major,
    /// Worth a look.
    Minor,
}

/// A replacement for the lines a comment is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suggestion {
    /// The lines it replaces (0-based, end exclusive). The model keeps this
    /// equal to the thread's anchored range while the suggestion is open.
    pub replaces: Range<usize>,
    /// The replacement, lines separated by `\n`. Empty means "delete these
    /// lines".
    pub text: String,
}

impl Suggestion {
    /// The replacement as lines. The empty text is no lines; a single final
    /// newline does not start another line.
    pub fn lines(&self) -> Vec<&str> {
        split_lines(&self.text)
    }
}

/// One message in a thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    /// Who wrote it.
    pub author: Author,
    /// The text, as markdown.
    pub body: String,
    /// A replacement for the anchored lines, if the comment proposes one.
    pub suggestion: Option<Suggestion>,
    /// When it was written.
    pub time: Timestamp,
}

/// Where a thread is attached: a run of lines of one file, with enough of
/// the text to find it again or to show it after it is gone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    /// The file, as the change names it.
    pub path: String,
    /// Which text of the change the lines are in.
    pub side: Side,
    /// The lines (0-based, end exclusive). For an outdated thread this is
    /// the single surviving line the thread sits on.
    pub range: Range<usize>,
    /// The text of the lines the comment was written on, joined with `\n`.
    /// An outdated thread keeps it though the file no longer has it.
    pub text: String,
    /// Up to [`CONTEXT_LINES`] lines before the range.
    pub before: Vec<String>,
    /// Up to [`CONTEXT_LINES`] lines after the range.
    pub after: Vec<String>,
    /// The number of the edit whose result the range is counted in.
    pub edit: u32,
}

impl Anchor {
    /// Anchor `range` of `text`, the content of `path` on `side` after edit
    /// number `edit`. The range is clamped to the lines the text has.
    pub fn capture(path: impl Into<String>, side: Side, range: Range<usize>, text: &str, edit: u32) -> Self {
        let lines = LineIndex::new(text);
        Self::capture_with(path, side, range, text, &lines, edit)
    }

    /// Anchor `range` of `text` using a pre-built [`LineIndex`].
    pub(crate) fn capture_with(path: impl Into<String>, side: Side, range: Range<usize>, text: &str, lines: &LineIndex, edit: u32) -> Self {
        let mut anchor = Self { path: path.into(), side, range, text: String::new(), before: Vec::new(), after: Vec::new(), edit };
        anchor.recapture_with(text, lines);
        anchor
    }

    /// Read the anchored text and its context again from `text`.
    pub(crate) fn recapture(&mut self, text: &str) {
        let lines = LineIndex::new(text);
        self.recapture_with(text, &lines);
    }

    /// Read the anchored text and its context again using a pre-built [`LineIndex`].
    pub(crate) fn recapture_with(&mut self, text: &str, lines: &LineIndex) {
        let end = self.range.end.min(lines.len());
        self.range = self.range.start.min(end)..end;
        self.text = self.range.clone().map(|line| lines.line(text, line)).collect::<Vec<_>>().join("\n");
        self.recapture_context(text, lines);
    }

    /// Read only the context again, leaving the anchored text as it is.
    pub(crate) fn recapture_context(&mut self, text: &str, lines: &LineIndex) {
        let start = self.range.start.min(lines.len());
        let end = self.range.end.clamp(start, lines.len());
        let line = |line| lines.line(text, line).to_owned();
        self.before = (start.saturating_sub(CONTEXT_LINES)..start).map(line).collect();
        self.after = (end..(end + CONTEXT_LINES).min(lines.len())).map(line).collect();
    }

    /// The anchored text as lines.
    pub fn lines(&self) -> Vec<&str> {
        if self.range.is_empty() { Vec::new() } else { self.text.split('\n').collect() }
    }

    /// Where the anchor is, the way a compiler would say it: `path:42`, or
    /// `path:42-45` for several lines, counting lines from 1.
    pub fn location(&self) -> String {
        match self.range.len() {
            0 | 1 => format!("{}:{}", self.path, self.range.start + 1),
            _ => format!("{}:{}-{}", self.path, self.range.start + 1, self.range.end),
        }
    }
}

/// Lines for a reader: `L43`, or `L43–45` for several, counting from 1.
pub fn line_label(range: &Range<usize>) -> String {
    format!("L{}", line_span(range))
}

/// `43`, or `43–45` for several lines, counting from 1. An empty range is
/// the line it sits before.
pub(crate) fn line_span(range: &Range<usize>) -> String {
    match range.len() {
        0 | 1 => format!("{}", range.start + 1),
        _ => format!("{}\u{2013}{}", range.start + 1, range.end),
    }
}

/// `text` as lines: the empty text is no lines, and a single final newline
/// does not start another line. A `\r` before a newline is dropped.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n').unwrap_or(text).split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

/// Where a thread is in its life. See the crate documentation for the
/// transitions between the states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadState {
    /// Being written. Not part of the review yet.
    Draft,
    /// In the review, waiting to be sent.
    Pending,
    /// Sent; the agent has not picked it up.
    Open,
    /// The agent is working on it.
    Working,
    /// The agent answered; the user has not looked.
    ToCheck,
    /// The user closed it.
    Resolved,
    /// A finding the user dismissed. Counts as resolved.
    Dismissed,
    /// The user applied their own suggestion. Counts as resolved.
    Applied,
    /// A reviewer agent's finding, waiting for the user to send it on, add
    /// it to the review or dismiss it.
    Finding,
}

impl ThreadState {
    /// Whether the thread is closed: resolved, dismissed or applied.
    pub fn is_closed(self) -> bool {
        matches!(self, ThreadState::Resolved | ThreadState::Dismissed | ThreadState::Applied)
    }

    /// The state in a few words, as the Threads pane shows it.
    pub fn label(self) -> &'static str {
        match self {
            ThreadState::Draft => "Draft",
            ThreadState::Pending => "Pending",
            ThreadState::Open => "Sent",
            ThreadState::Working => "Working",
            ThreadState::ToCheck => "To check",
            ThreadState::Resolved => "Resolved",
            ThreadState::Dismissed => "Dismissed",
            ThreadState::Applied => "Applied",
            ThreadState::Finding => "Finding",
        }
    }
}

/// Why a thread no longer sits on the code it was written on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outdated {
    /// The edit that changed the anchored lines: the one "Show the old
    /// code" opens.
    pub edit: u32,
    /// Where "Move to" would put the thread: the best match of the stored
    /// text near where the thread sits, or the line it sits on when nothing
    /// nearby matches.
    pub move_to: Range<usize>,
    /// The lines it was written on, in the text before [`Self::edit`]
    /// changed them ("Written on L10"); empty in reviews saved before this
    /// was kept.
    #[serde(default)]
    pub written_on: Range<usize>,
}

/// What applying the user's own suggestion did, kept so it can be undone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    /// The number of the edit the application was recorded as.
    pub edit: u32,
    /// The state the thread was in, which undo restores.
    pub from: ThreadState,
    /// The lines that were replaced, as they were numbered before.
    pub was: Range<usize>,
    /// The text of those lines, joined with `\n`.
    pub original: String,
    /// Whether the agent was told to drop the comment because its message
    /// had already gone out. Undo then has to send the comment again.
    pub dropped: bool,
}

/// A comment thread on a run of lines.
///
/// Threads are read through [`Review`](crate::Review) and changed only by its
/// methods, so every thread a view sees is in a state the transitions allow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    /// The thread's identity.
    pub id: ThreadId,
    /// Where it is attached.
    pub anchor: Anchor,
    /// Where it is in its life.
    pub state: ThreadState,
    /// Set when an edit that does not name the thread changed its lines.
    /// The state is kept as it was underneath.
    pub outdated: Option<Outdated>,
    /// The comments, oldest first. Never empty.
    pub comments: Vec<Comment>,
    /// The agent the thread is addressed to. `None` only for a finding
    /// that has not been sent on.
    pub addressed_to: Option<Agent>,
    /// The numbers of the follow-up edits that answered it.
    pub edits: Vec<u32>,
    /// For a finding, or a thread that started as one: how much it matters.
    pub severity: Option<Severity>,
    /// For a draft: the composer was closed and the draft kept as one line
    /// (Continue, Discard).
    pub kept: bool,
    /// For an applied thread: what was applied.
    pub applied: Option<Applied>,
    /// For a closed thread: the state "reopen" returns it to.
    pub closed_from: Option<ThreadState>,
}

impl Thread {
    /// The first line of the first comment, for a one-line summary. When the
    /// comment is only a suggestion, the first line of the suggestion.
    pub fn first_line(&self) -> &str {
        let Some(comment) = self.comments.first() else { return "" };
        let body = comment.body.lines().map(str::trim).find(|line| !line.is_empty());
        let suggested =
            || comment.suggestion.as_ref().and_then(|suggestion| suggestion.text.lines().map(str::trim).find(|line| !line.is_empty()));
        body.or_else(suggested).unwrap_or("")
    }

    /// The suggestion the user wrote in this thread, if any: the one Apply
    /// applies.
    pub fn own_suggestion(&self) -> Option<&Suggestion> {
        self.comments.iter().rev().filter(|comment| comment.author == Author::User).find_map(|comment| comment.suggestion.as_ref())
    }

    /// Whether the thread counts as never sent: a draft or a pending
    /// comment.
    pub fn is_unsent(&self) -> bool {
        matches!(self.state, ThreadState::Draft | ThreadState::Pending)
    }
}
