//! The review and the transitions of its threads.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::message::{AppliedNotice, Outgoing, applied_notice, reply_hint, review_message, thread_block};
use crate::model::{Agent, Anchor, Author, Comment, Suggestion, Thread, ThreadId, ThreadState, Timestamp};

/// A thread that moved from one state to another, or stayed where it was
/// when an action was accepted without changing its state (`from == to`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The thread.
    pub thread: ThreadId,
    /// The state it was in.
    pub from: ThreadState,
    /// The state it is in now.
    pub to: ThreadState,
}

/// What sending produced: the messages to deliver and the threads that
/// moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    /// One message per agent addressed.
    pub messages: Vec<Outgoing>,
    /// The threads that are now sent.
    pub transitions: Vec<Transition>,
}

/// Why an action was not carried out. Nothing changes when an action is
/// refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// There is no thread with this id.
    NoSuchThread(ThreadId),
    /// A thread with this id already exists.
    DuplicateThread(ThreadId),
    /// The thread is in a state the action does not start from.
    WrongState {
        /// The thread.
        thread: ThreadId,
        /// The state it is in.
        state: ThreadState,
        /// The action, as a verb phrase: "add to the review".
        action: &'static str,
    },
    /// The comment has no text and no suggestion.
    EmptyComment(ThreadId),
    /// The thread is not addressed to an agent.
    NotAddressed(ThreadId),
    /// The review has no pending comment to send.
    NothingPending,
    /// Pending comments are outdated, and sending was not confirmed. Ask
    /// the user, then send again with the confirmation.
    PendingOutdated {
        /// How many pending comments are outdated.
        count: usize,
    },
    /// The thread has no suggestion written by the user.
    NoSuggestion(ThreadId),
    /// The agent the thread is addressed to is working on it.
    AgentWorking(ThreadId),
    /// The thread is outdated: its lines changed under it.
    Outdated(ThreadId),
    /// The thread is not outdated, so there is nowhere to move it.
    NotOutdated(ThreadId),
    /// The anchored lines no longer hold the text the suggestion was
    /// written against.
    RangeChanged(ThreadId),
    /// The lines the suggestion was applied to have changed since, so the
    /// application cannot be undone.
    LinesChangedSince(ThreadId),
    /// The thread is on the old side of the change, which cannot be edited.
    OldSide(ThreadId),
    /// The comment that would be edited was written by an agent.
    NotYourComment(ThreadId),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoSuchThread(thread) => write!(f, "there is no thread {thread}"),
            Refused::DuplicateThread(thread) => write!(f, "thread {thread} already exists"),
            Refused::WrongState { thread, state, action } => write!(f, "cannot {action}: {thread} is {}", state.label().to_lowercase()),
            Refused::EmptyComment(thread) => write!(f, "{thread} has no text and no suggestion"),
            Refused::NotAddressed(thread) => write!(f, "{thread} is not addressed to an agent"),
            Refused::NothingPending => write!(f, "no comment is pending"),
            Refused::PendingOutdated { count: 1 } => write!(f, "1 pending comment is outdated"),
            Refused::PendingOutdated { count } => write!(f, "{count} pending comments are outdated"),
            Refused::NoSuggestion(thread) => write!(f, "{thread} has no suggestion of yours"),
            Refused::AgentWorking(thread) => write!(f, "the agent is working on {thread}"),
            Refused::Outdated(thread) => write!(f, "{thread} is outdated"),
            Refused::NotOutdated(thread) => write!(f, "{thread} is not outdated"),
            Refused::RangeChanged(thread) => write!(f, "the lines of {thread} changed"),
            Refused::LinesChangedSince(thread) => write!(f, "lines changed since {thread} was applied"),
            Refused::OldSide(thread) => write!(f, "{thread} is on the old side of the change"),
            Refused::NotYourComment(thread) => write!(f, "the comment in {thread} is not yours to edit"),
        }
    }
}

impl std::error::Error for Refused {}

/// The threads of one change: the user's comments, the agents' answers and
/// a reviewer's findings.
///
/// Every change to a thread goes through a method here. A method either
/// carries the action out and returns what changed, or returns [`Refused`]
/// and changes nothing. See the crate documentation for the states.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub(crate) threads: Vec<Thread>,
    /// Files of the change that were deleted; their threads are listed
    /// apart.
    pub(crate) removed_files: BTreeSet<String>,
    /// Applied suggestions the addressed agents have not been told about.
    pub(crate) notices: Vec<AppliedNotice>,
}

impl Review {
    /// An empty review.
    pub fn new() -> Self {
        Self::default()
    }

    /// Every thread, in the order they were created.
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// The thread with this id.
    pub fn thread(&self, id: ThreadId) -> Option<&Thread> {
        self.threads.iter().find(|thread| thread.id == id)
    }

    /// An id no thread has: one past the highest in use. Ids are the
    /// caller's to choose; this is the usual choice.
    pub fn next_id(&self) -> ThreadId {
        ThreadId(self.threads.iter().map(|thread| thread.id.0 + 1).max().unwrap_or(1))
    }

    pub(crate) fn thread_mut(&mut self, id: ThreadId) -> Result<&mut Thread, Refused> {
        self.threads.iter_mut().find(|thread| thread.id == id).ok_or(Refused::NoSuchThread(id))
    }

    /// The thread `id`, if it is in one of `states`; else the refusal for
    /// `action`.
    pub(crate) fn thread_in(&mut self, id: ThreadId, states: &[ThreadState], action: &'static str) -> Result<&mut Thread, Refused> {
        let thread = self.thread_mut(id)?;
        if states.contains(&thread.state) { Ok(thread) } else { Err(Refused::WrongState { thread: id, state: thread.state, action }) }
    }

    /// Start a comment on `anchor`, addressed to `to` (press C, or click
    /// the lane). The thread is a draft with an empty comment by the user.
    pub fn start_draft(&mut self, id: ThreadId, anchor: Anchor, to: Agent, time: Timestamp) -> Result<Transition, Refused> {
        if self.thread(id).is_some() {
            return Err(Refused::DuplicateThread(id));
        }
        self.threads.push(Thread {
            id,
            anchor,
            state: ThreadState::Draft,
            outdated: None,
            comments: vec![Comment { author: Author::User, body: String::new(), suggestion: None, time }],
            addressed_to: Some(to),
            edits: Vec::new(),
            severity: None,
            kept: false,
            applied: None,
            closed_from: None,
        });
        Ok(Transition { thread: id, from: ThreadState::Draft, to: ThreadState::Draft })
    }

    /// Replace the text of a comment that has not been sent: a draft or a
    /// pending comment.
    pub fn edit_body(&mut self, id: ThreadId, body: impl Into<String>) -> Result<(), Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft, ThreadState::Pending], "edit the comment")?;
        own_comment(thread)?.body = body.into();
        Ok(())
    }

    /// Attach a suggested replacement for the anchored lines to a comment
    /// that has not been sent, or take it away with `None`.
    pub fn set_suggestion(&mut self, id: ThreadId, text: Option<String>) -> Result<(), Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft, ThreadState::Pending], "change the suggestion")?;
        let replaces = thread.anchor.range.clone();
        own_comment(thread)?.suggestion = text.map(|text| Suggestion { replaces, text });
        Ok(())
    }

    /// Address a thread that has not been sent to another agent.
    pub fn address_to(&mut self, id: ThreadId, to: Agent) -> Result<(), Refused> {
        let thread =
            self.thread_in(id, &[ThreadState::Draft, ThreadState::Pending, ThreadState::Finding], "address it to another agent")?;
        thread.addressed_to = Some(to);
        Ok(())
    }

    /// Add a draft to the review (Enter): draft to pending. Refused while
    /// the comment is empty.
    pub fn add_to_review(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft], "add to the review")?;
        require_content(thread)?;
        thread.kept = false;
        Ok(set_state(thread, ThreadState::Pending))
    }

    /// Send a comment on its own, now (Ctrl Enter): a draft, or a pending
    /// comment taken out of the review, to open. Refused while the comment
    /// is empty.
    pub fn send_now(&mut self, id: ThreadId) -> Result<Sent, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft, ThreadState::Pending], "send")?;
        require_content(thread)?;
        let Some(to) = thread.addressed_to.clone() else {
            return Err(Refused::NotAddressed(id));
        };
        thread.kept = false;
        let transition = set_state(thread, ThreadState::Open);
        Ok(Sent { messages: vec![self.message_for(to, &[id], true)], transitions: vec![transition] })
    }

    /// Close the composer and keep the draft as one line (Esc). The thread
    /// stays a draft.
    pub fn keep_draft(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft], "keep the draft")?;
        thread.kept = true;
        Ok(set_state(thread, ThreadState::Draft))
    }

    /// Open the composer of a kept draft again (Continue).
    pub fn continue_draft(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft], "continue the draft")?;
        thread.kept = false;
        Ok(set_state(thread, ThreadState::Draft))
    }

    /// Take a pending comment out of the review without losing it: the
    /// user's own comment is a draft again, composer open, to be edited; a
    /// finding that was added to the review is a finding again.
    pub fn remove_from_review(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Pending], "take it out of the review")?;
        let own = thread.comments.last().is_some_and(|comment| comment.author == Author::User);
        Ok(set_state(thread, if own { ThreadState::Draft } else { ThreadState::Finding }))
    }

    /// Throw away a comment of the user's that was never sent: a draft
    /// (Discard) or a pending comment. Returns the thread that was removed.
    /// A finding is not thrown away; it is dismissed.
    pub fn discard(&mut self, id: ThreadId) -> Result<Thread, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Draft, ThreadState::Pending], "discard")?;
        if thread.comments.first().is_some_and(|comment| comment.author != Author::User) {
            return Err(Refused::NotYourComment(id));
        }
        let at = self.threads.iter().position(|thread| thread.id == id).ok_or(Refused::NoSuchThread(id))?;
        Ok(self.threads.remove(at))
    }

    /// Send the review (Ctrl Shift Enter): every pending comment becomes
    /// open, and there is one message per agent addressed, each with its
    /// threads in file and line order.
    ///
    /// When pending comments are outdated the user is asked first: the send
    /// is refused with [`Refused::PendingOutdated`] unless `confirm_outdated`
    /// is set.
    pub fn send_review(&mut self, confirm_outdated: bool) -> Result<Sent, Refused> {
        let mut pending: Vec<&Thread> = self.threads.iter().filter(|thread| thread.state == ThreadState::Pending).collect();
        if pending.is_empty() {
            return Err(Refused::NothingPending);
        }
        if let Some(thread) = pending.iter().find(|thread| thread.addressed_to.is_none()) {
            return Err(Refused::NotAddressed(thread.id));
        }
        let outdated = pending.iter().filter(|thread| thread.outdated.is_some()).count();
        if outdated > 0 && !confirm_outdated {
            return Err(Refused::PendingOutdated { count: outdated });
        }
        pending.sort_by(|a, b| order(a).cmp(&order(b)));
        // One group per agent, in the order each first appears.
        let mut groups: Vec<(Agent, Vec<ThreadId>)> = Vec::new();
        for thread in pending {
            let Some(agent) = &thread.addressed_to else { continue };
            match groups.iter_mut().find(|(to, _)| to.id == agent.id) {
                Some((_, ids)) => ids.push(thread.id),
                None => groups.push((agent.clone(), vec![thread.id])),
            }
        }
        let mut sent = Sent { messages: Vec::new(), transitions: Vec::new() };
        for (to, ids) in groups {
            for &id in &ids {
                let thread = self.thread_mut(id)?;
                sent.transitions.push(set_state(thread, ThreadState::Open));
            }
            sent.messages.push(self.message_for(to, &ids, true));
        }
        Ok(sent)
    }

    /// The agent picked the thread up: open to working. Call it at the
    /// agent's first tool call or reply after the message went out.
    pub fn agent_started(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Open], "start work")?;
        Ok(set_state(thread, ThreadState::Working))
    }

    /// The same for every open thread addressed to `agent`, which is what
    /// its first tool call after a review message means.
    pub fn agent_started_all(&mut self, agent: &Agent) -> Vec<Transition> {
        let addressed =
            |thread: &&mut Thread| thread.state == ThreadState::Open && thread.addressed_to.as_ref().is_some_and(|to| to.id == agent.id);
        self.threads.iter_mut().filter(addressed).map(|thread| set_state(thread, ThreadState::Working)).collect()
    }

    /// An agent replied in the thread, naming the follow-up edits it made
    /// for it.
    ///
    /// From the agent the thread is addressed to, while it is working (or
    /// still open: a reply is also a start), this is working to "to check".
    /// In a thread that is already "to check" any agent may reply, a
    /// reviewer saying "looks fixed" for one, and the thread stays "to
    /// check": only the user resolves. A reply from another agent while the
    /// addressed one is still at work is added without changing the state.
    pub fn agent_replied(
        &mut self,
        id: ThreadId,
        agent: &Agent,
        body: impl Into<String>,
        time: Timestamp,
        edits: &[u32],
    ) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Open, ThreadState::Working, ThreadState::ToCheck], "take a reply")?;
        thread.comments.push(Comment { author: Author::Agent(agent.clone()), body: body.into(), suggestion: None, time });
        for &edit in edits {
            if !thread.edits.contains(&edit) {
                thread.edits.push(edit);
            }
        }
        let addressed = thread.addressed_to.as_ref().is_some_and(|to| to.id == agent.id);
        let to = if addressed { ThreadState::ToCheck } else { thread.state };
        Ok(set_state(thread, to))
    }

    /// The user stopped the agent: working to open.
    pub fn stop(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Working], "stop")?;
        Ok(set_state(thread, ThreadState::Open))
    }

    /// Resolve the thread. This is the user's: "to check" to resolved, and
    /// any thread that is outdated and not closed yet to resolved.
    pub fn resolve(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_mut(id)?;
        let allowed = thread.state == ThreadState::ToCheck || (thread.outdated.is_some() && !thread.state.is_closed());
        if !allowed {
            return Err(Refused::WrongState { thread: id, state: thread.state, action: "resolve" });
        }
        thread.closed_from = Some(thread.state);
        Ok(set_state(thread, ThreadState::Resolved))
    }

    /// Reopen a resolved thread (Alt R): back to "to check". A thread that
    /// was closed from another state, a dismissed finding or an outdated
    /// comment that was resolved unsent, returns to that state instead.
    pub fn reopen(&mut self, id: ThreadId) -> Result<Transition, Refused> {
        let thread = self.thread_in(id, &[ThreadState::Resolved, ThreadState::Dismissed], "reopen")?;
        let to = thread.closed_from.take().unwrap_or(ThreadState::ToCheck);
        Ok(set_state(thread, to))
    }

    /// The user wrote in a thread that is with the agent or back from it:
    /// the words go to the same agent at once. A thread "to check" is open
    /// again; one the agent has not picked up yet, or is working on, stays
    /// as it is (the words join what it is doing).
    pub fn reply(&mut self, id: ThreadId, body: impl Into<String>, time: Timestamp) -> Result<Sent, Refused> {
        let body = body.into();
        let thread = self.thread_in(id, &[ThreadState::Open, ThreadState::Working, ThreadState::ToCheck], "reply")?;
        if body.trim().is_empty() {
            return Err(Refused::EmptyComment(id));
        }
        let Some(to) = thread.addressed_to.clone() else {
            return Err(Refused::NotAddressed(id));
        };
        thread.comments.push(Comment { author: Author::User, body, suggestion: None, time });
        let state = if thread.state == ThreadState::ToCheck { ThreadState::Open } else { thread.state };
        let transition = set_state(thread, state);
        Ok(Sent { messages: vec![self.message_for(to, &[id], false)], transitions: vec![transition] })
    }

    /// The change was kept. Whatever the agents had not been told about
    /// applied suggestions no longer needs telling.
    pub fn change_kept(&mut self) {
        self.notices.clear();
    }

    /// Build the message to `to` for `ids`, which are in the order they
    /// should appear. Each thread contributes its last comment. A review
    /// message opens with the count line; a reply is the thread's block
    /// alone. Either opens with the line about suggestions the user
    /// applied, if the agent is owed one.
    pub(crate) fn message_for(&mut self, to: Agent, ids: &[ThreadId], review: bool) -> Outgoing {
        let threads: Vec<&Thread> = ids.iter().filter_map(|&id| self.thread(id)).collect();
        let blocks: Vec<String> = threads.iter().filter_map(|thread| Some(thread_block(thread, thread.comments.last()?))).collect();
        let mut text = if review { review_message(&blocks) } else { blocks.join("\n\n") };
        if let Some(&first) = ids.first() {
            text = format!("{text}\n\n{}", reply_hint(first));
        }
        let owed: Vec<&AppliedNotice> = self.notices.iter().filter(|notice| notice.agent.id == to.id).collect();
        if !owed.is_empty() {
            text = format!("{}\n\n{text}", applied_notice(&owed));
            self.notices.retain(|notice| notice.agent.id != to.id);
        }
        Outgoing { to, text, threads: ids.to_vec() }
    }
}

/// File, then line, then id: the order threads have in a message and in
/// the Threads pane.
pub(crate) fn order(thread: &Thread) -> (&str, usize, ThreadId) {
    (&thread.anchor.path, thread.anchor.range.start, thread.id)
}

/// Move `thread` to `to` and say so.
pub(crate) fn set_state(thread: &mut Thread, to: ThreadState) -> Transition {
    let from = thread.state;
    thread.state = to;
    Transition { thread: thread.id, from, to }
}

/// The comment a draft or pending thread would send, if the user wrote it.
/// A finding that was added to the review carries the reviewer's words,
/// which are not the user's to edit.
fn own_comment(thread: &mut Thread) -> Result<&mut Comment, Refused> {
    let id = thread.id;
    thread.comments.last_mut().filter(|comment| comment.author == Author::User).ok_or(Refused::NotYourComment(id))
}

/// Refuse when the comment that would be sent says nothing.
fn require_content(thread: &Thread) -> Result<(), Refused> {
    let empty = thread.comments.last().is_none_or(|comment| comment.body.trim().is_empty() && comment.suggestion.is_none());
    if empty { Err(Refused::EmptyComment(thread.id)) } else { Ok(()) }
}
