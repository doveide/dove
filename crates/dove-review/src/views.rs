//! What the views read: the review bar's counts, the Threads pane's list
//! and the markers in the lane beside the code.

use std::ops::Range;

use crate::model::{Agent, Author, Severity, Side, Thread, ThreadId, ThreadState};
use crate::review::{Review, order};

/// The numbers the review bar shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// "7 comments": every thread except drafts, which are not comments
    /// yet. Closed threads and findings count.
    pub comments: usize,
    /// Comments in the review, not sent.
    pub pending: usize,
    /// Threads the agent answered and the user has not looked at.
    pub to_check: usize,
    /// Threads an agent is working on.
    pub working: usize,
    /// Findings waiting for the user.
    pub findings: usize,
    /// Comments that were never sent: drafts and pending ones. What "Keep"
    /// asks about first.
    pub unsent: usize,
    /// Threads that are outdated and not closed.
    pub outdated: usize,
    /// Pending comments that are outdated. Sending asks first when this is
    /// not zero.
    pub pending_outdated: usize,
}

impl Counts {
    /// Whether anything is outdated.
    pub fn any_outdated(&self) -> bool {
        self.outdated > 0
    }

    /// Whether keeping the change should ask first: comments were never
    /// sent, or answers were never checked.
    pub fn keep_asks_first(&self) -> bool {
        self.unsent > 0 || self.to_check > 0
    }
}

/// What the lane shows for a thread: its state as an icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Marker {
    /// A comment being written, composer open or kept.
    Draft,
    /// In the review, not sent.
    Pending,
    /// Sent, not picked up.
    Open,
    /// The agent is working on it.
    Working,
    /// The agent answered.
    ToCheck,
    /// Resolved, dismissed or applied.
    Resolved,
    /// The code under it changed.
    Outdated,
    /// A reviewer's finding.
    Finding(Severity),
}

impl Thread {
    /// The marker for this thread. A closed thread shows as resolved even
    /// when its code changed; any other outdated thread shows as outdated,
    /// whatever its state underneath.
    pub fn marker(&self) -> Marker {
        match self.state {
            ThreadState::Resolved | ThreadState::Dismissed => Marker::Resolved,
            _ if self.outdated.is_some() => Marker::Outdated,
            ThreadState::Applied => Marker::Resolved,
            ThreadState::Draft => Marker::Draft,
            ThreadState::Pending => Marker::Pending,
            ThreadState::Open => Marker::Open,
            ThreadState::Working => Marker::Working,
            ThreadState::ToCheck => Marker::ToCheck,
            ThreadState::Finding => Marker::Finding(self.severity.unwrap_or(Severity::Minor)),
        }
    }
}

/// A thread's marker and where it goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMarker {
    /// The thread.
    pub thread: ThreadId,
    /// The icon.
    pub marker: Marker,
    /// The lines the thread is on: the marker goes on the first, the range
    /// bar runs to the last.
    pub range: Range<usize>,
}

/// Which threads the Threads pane lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThreadFilter {
    /// Every thread.
    #[default]
    All,
    /// Threads that are not closed.
    Open,
    /// Threads that are resolved, dismissed or applied.
    Resolved,
}

/// One row of the Threads pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSummary {
    /// The thread.
    pub thread: ThreadId,
    /// Its state.
    pub state: ThreadState,
    /// Whether it is outdated.
    pub outdated: bool,
    /// Its marker.
    pub marker: Marker,
    /// The lines it is on.
    pub range: Range<usize>,
    /// The first line of its first comment.
    pub first_line: String,
    /// Who wrote the first comment.
    pub author: Author,
    /// The agent it is addressed to.
    pub addressed_to: Option<Agent>,
    /// For a finding: how much it matters.
    pub severity: Option<Severity>,
    /// The follow-up edits that answered it.
    pub edits: Vec<u32>,
}

/// The threads of one file, for the Threads pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileThreads {
    /// The file.
    pub path: String,
    /// Whether the file was deleted: these go under "Removed files".
    pub removed: bool,
    /// Its threads, top to bottom.
    pub threads: Vec<ThreadSummary>,
}

impl Review {
    /// The review bar's numbers.
    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for thread in &self.threads {
            let outdated = thread.outdated.is_some() && !thread.state.is_closed();
            counts.comments += usize::from(thread.state != ThreadState::Draft);
            counts.pending += usize::from(thread.state == ThreadState::Pending);
            counts.to_check += usize::from(thread.state == ThreadState::ToCheck);
            counts.working += usize::from(thread.state == ThreadState::Working);
            counts.findings += usize::from(thread.state == ThreadState::Finding);
            counts.unsent += usize::from(thread.is_unsent());
            counts.outdated += usize::from(outdated);
            counts.pending_outdated += usize::from(outdated && thread.state == ThreadState::Pending);
        }
        counts
    }

    /// The agents the pending comments are addressed to and how many each
    /// gets, in the order the messages would go out: "Send 2 to Worker",
    /// "Send 3 to 2 agents".
    pub fn pending_by_agent(&self) -> Vec<(Agent, usize)> {
        let mut pending: Vec<&Thread> = self.threads.iter().filter(|thread| thread.state == ThreadState::Pending).collect();
        pending.sort_by(|a, b| order(a).cmp(&order(b)));
        let mut agents: Vec<(Agent, usize)> = Vec::new();
        for agent in pending.iter().filter_map(|thread| thread.addressed_to.as_ref()) {
            match agents.iter_mut().find(|(known, _)| known.id == agent.id) {
                Some((_, count)) => *count += 1,
                None => agents.push((agent.clone(), 1)),
            }
        }
        agents
    }

    /// The threads grouped by file for the Threads pane: files in path
    /// order with deleted files last, threads in line order. Files with no
    /// thread passing `filter` are left out.
    pub fn files(&self, filter: ThreadFilter) -> Vec<FileThreads> {
        let mut threads: Vec<&Thread> = self
            .threads
            .iter()
            .filter(|thread| match filter {
                ThreadFilter::All => true,
                ThreadFilter::Open => !thread.state.is_closed(),
                ThreadFilter::Resolved => thread.state.is_closed(),
            })
            .collect();
        threads.sort_by(|a, b| (self.is_file_removed(&a.anchor.path), order(a)).cmp(&(self.is_file_removed(&b.anchor.path), order(b))));
        let mut files: Vec<FileThreads> = Vec::new();
        for thread in threads {
            let summary = ThreadSummary {
                thread: thread.id,
                state: thread.state,
                outdated: thread.outdated.is_some(),
                marker: thread.marker(),
                range: thread.anchor.range.clone(),
                first_line: thread.first_line().to_owned(),
                author: thread.comments.first().map_or(Author::User, |comment| comment.author.clone()),
                addressed_to: thread.addressed_to.clone(),
                severity: thread.severity,
                edits: thread.edits.clone(),
            };
            match files.last_mut() {
                Some(file) if file.path == thread.anchor.path => file.threads.push(summary),
                _ => files.push(FileThreads {
                    path: thread.anchor.path.clone(),
                    removed: self.is_file_removed(&thread.anchor.path),
                    threads: vec![summary],
                }),
            }
        }
        files
    }

    /// The markers of every thread on `side` of `path`, top to bottom. A
    /// view draws the lane from this once per file rather than asking line
    /// by line.
    pub fn markers(&self, path: &str, side: Side) -> Vec<LineMarker> {
        let mut threads: Vec<&Thread> =
            self.threads.iter().filter(|thread| thread.anchor.path == path && thread.anchor.side == side).collect();
        threads.sort_by(|a, b| order(a).cmp(&order(b)));
        threads
            .into_iter()
            .map(|thread| LineMarker { thread: thread.id, marker: thread.marker(), range: thread.anchor.range.clone() })
            .collect()
    }

    /// The marker to draw on `line`: that of the thread that starts there.
    /// When several do, the one that most needs the user: a thread to
    /// check, then a finding, a working, an open, a draft, a pending, an
    /// outdated and last a resolved one.
    pub fn marker_at(&self, path: &str, side: Side, line: usize) -> Option<LineMarker> {
        let urgency = |marker: &Marker| match marker {
            Marker::ToCheck => 0,
            Marker::Finding(severity) => 1 + *severity as usize,
            Marker::Working => 4,
            Marker::Open => 5,
            Marker::Draft => 6,
            Marker::Pending => 7,
            Marker::Outdated => 8,
            Marker::Resolved => 9,
        };
        self.markers(path, side).into_iter().filter(|marker| marker.range.start == line).min_by_key(|marker| urgency(&marker.marker))
    }
}
