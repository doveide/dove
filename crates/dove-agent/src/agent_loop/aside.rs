//! What a `/btw` side thread is told of itself. It is a copy of the main
//! task's chat, plan and next steps included, so without a word it reads the
//! user's question as one more message of that job and carries the job on.
//! The note goes in after the question, never in the system prompt: the main
//! task's cached prompt stays the thread's too.

use dove_llm::Message;

use super::{Agent, text_of};
use crate::{
    session::{Entry, EntryBody, SideThreadRecord, context::sent_from},
    tools::{PlanItem, plan},
};

/// How a note to a side thread opens, which is how it is found again.
const OPENING: &str = "<flock-briefing>\nSide thread: ";

/// The note once the user made the side thread a task.
const PROMOTED: &str = "<flock-briefing>\nSide thread: the user made this side thread a task of its own. What was said \
     about leaving work to the main task is over: the work asked for here is yours to carry on. The main task keeps \
     what it had under way before this chat was forked.\n</flock-briefing>";

/// The note to a side thread of `main`, its main task's name while that is
/// open here.
fn note(main: Option<&str>) -> String {
    let named = main.map(|name| format!(", @{name}")).unwrap_or_default();
    let reach = main
        .map(|name| {
            format!(
                "- `agents` shows what @{name} is doing now. `message` it to pass on what the user asks you to, or before \
                 a change they asked for touches its files.\n"
            )
        })
        .unwrap_or_default();
    format!(
        "{OPENING}you are in a `/btw` side thread, a copy of the main task's chat that the user opened to ask something \
         on the side. All that came before the message that opened it belongs to the main task{named}, which goes on \
         with that work itself: its goals, plan, next steps, open questions and agents are background here, not yours \
         to carry on.\n\
         - Answer what the user asks in this side thread, briefly, then stop. Read and search as much as the answer \
         needs.\n\
         - Change things (files, commands with effects, git, issues, pull requests, messages to other agents) only \
         when a message in this side thread asks for it. A question that suggests a change gets an answer, not the \
         change.\n\
         - Work the user does ask for here is yours to finish, with the same tools and permissions as the main \
         task.\n\
         {reach}</flock-briefing>"
    )
}

/// Where the side thread's own entries begin in `branch`: after those it was
/// forked with.
fn own_from(side: &SideThreadRecord, branch: &[Entry]) -> usize {
    let last = side.forked_entry_id.as_deref();
    last.and_then(|last| branch.iter().position(|entry| &*entry.id == last)).map_or(0, |at| at + 1)
}

/// The newest note to a side thread in `entries`.
fn told(entries: &[Entry]) -> Option<String> {
    entries.iter().rev().find_map(|entry| match &entry.body {
        EntryBody::Message { message: Message::User(user) } => Some(text_of(&user.content)).filter(|text| text.starts_with(OPENING)),
        _ => None,
    })
}

impl Agent {
    /// The note the next request needs, when this is a side thread that
    /// hasn't been told what it is, or was and the request no longer says so
    /// (its chat was condensed). A promoted one is told once that the work is
    /// its own now.
    pub(super) fn side_note(&mut self) -> Option<String> {
        let side = self.side_thread.as_ref().filter(|_| !self.promotion_told)?;
        let branch = self.log.branch().ok()?;
        let own = own_from(side, &branch);
        if !side.is_unpromoted() {
            self.promotion_told = true;
            return told(&branch[own..]).filter(|last| last != PROMOTED).map(|_| PROMOTED.to_owned());
        }
        let main = (!self.shared.flow().is_off())
            .then(|| side.root_session_id.as_deref().and_then(|root| self.flock.as_ref()?.lead_of(root)))
            .flatten();
        let note = note(main.as_deref());
        match told(&branch[own.max(sent_from(&branch))..]) {
            // The main task was closed since: what was said still holds.
            Some(_) if main.is_none() => None,
            Some(last) if last == note => None,
            _ => Some(note),
        }
    }

    /// The plan a side thread made itself, which is the one to keep as its
    /// chat is condensed: the plan it was forked with is the main task's.
    /// `None`: this is no side thread, or no longer one.
    pub(super) fn side_plan(&self, branch: &[Entry]) -> Option<Vec<PlanItem>> {
        let side = self.side_thread.as_ref().filter(|side| side.is_unpromoted())?;
        Some(plan::replay(&branch[own_from(side, branch)..]))
    }
}
