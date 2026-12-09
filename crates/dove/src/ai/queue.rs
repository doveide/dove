//! Settings › Agents › Tasks at once: a new task whose prompt would make
//! more tasks work at once than the setting allows waits in Working, its
//! prompt held here, and starts when one of the working tasks finishes,
//! oldest first.

use std::time::Duration;

use dove_agents::Attachment;
use gpui_kit::*;

use super::ids;
use crate::{
    agents::{AgentSession, AgentStore},
    settings::store,
};

/// How often waiting tasks look for a free place.
const POLL: Duration = Duration::from_secs(1);

struct Queued {
    session: WeakEntity<AgentSession>,
    prompt: String,
    attachments: Vec<Attachment>,
}

#[derive(Default)]
struct Waiting {
    list: Vec<Queued>,
    poll: Option<Task<()>>,
}

impl Global for Waiting {}

/// How many tasks may work at once.
pub fn limit() -> usize {
    store::get::<u32>(ids::TASKS_AT_ONCE, None).max(1) as usize
}

/// Tasks working now, every project's.
fn working(cx: &App) -> usize {
    AgentStore::read_global(cx).sessions().iter().filter(|session| session.read(cx).is_working() || session.read(cx).is_busy()).count()
}

/// Whether a task may start now: fewer than `limit` work and none waits
/// before it.
fn may_start(working: usize, limit: usize, waiting: usize) -> bool {
    waiting == 0 && working < limit
}

/// Give `session` its first prompt now, or hold it until a task finishes.
pub fn prompt_or_wait(session: &Entity<AgentSession>, prompt: String, attachments: Vec<Attachment>, cx: &mut App) {
    let waiting = cx.try_global::<Waiting>().map_or(0, |waiting| waiting.list.len());
    if may_start(working(cx), limit(), waiting) {
        // Past the budget, it waits before its first request.
        crate::tasks::budget::hold_new(session, cx);
        session.update(cx, |session, cx| session.prompt(prompt, attachments, cx));
        return;
    }
    let queue = cx.default_global::<Waiting>();
    queue.list.push(Queued { session: session.downgrade(), prompt, attachments });
    if queue.poll.is_none() {
        let poll = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let done = cx.update(drain);
                if done {
                    break;
                }
            }
        });
        cx.default_global::<Waiting>().poll = Some(poll);
    }
    cx.refresh_windows();
}

/// Start waiting tasks while there is room; `true` once none waits.
fn drain(cx: &mut App) -> bool {
    loop {
        let Some(waiting) = cx.try_global::<Waiting>() else { return true };
        if waiting.list.is_empty() {
            cx.default_global::<Waiting>().poll = None;
            return true;
        }
        if working(cx) >= limit() {
            return false;
        }
        let next = cx.default_global::<Waiting>().list.remove(0);
        if let Some(session) = next.session.upgrade() {
            crate::tasks::budget::hold_new(&session, cx);
            session.update(cx, |session, cx| session.prompt(next.prompt, next.attachments, cx));
            cx.refresh_windows();
        }
    }
}

/// The prompt `session` waits to start with, while it waits.
pub fn waiting_prompt(session: &Entity<AgentSession>, cx: &App) -> Option<String> {
    let id = session.entity_id();
    cx.try_global::<Waiting>()?.list.iter().find(|queued| queued.session.entity_id() == id).map(|queued| queued.prompt.clone())
}

/// Take task `session` out of the wait (it was stopped or undone): its
/// prompt is never sent.
pub fn forget(session: EntityId, cx: &mut App) {
    let Some(waiting) = cx.try_global::<Waiting>() else { return };
    if !waiting.list.iter().any(|queued| queued.session.entity_id() == session) {
        return;
    }
    cx.default_global::<Waiting>().list.retain(|queued| queued.session.entity_id() != session);
    cx.refresh_windows();
}

/// What a held task's card and row say: "Waiting for a free slot · 1 task
/// at once".
pub fn waiting_label() -> String {
    match limit() {
        1 => "Waiting for a free slot · 1 task at once".to_string(),
        n => format!("Waiting for a free slot · {n} tasks at once"),
    }
}

/// A task held by Tasks at once, as its chat shows it until it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    /// The prompt it starts with.
    pub prompt: String,
    /// Why it waits: "5 tasks at once; 5 are working".
    pub reason: String,
}

/// `session`'s wait, while it waits for a free slot.
pub fn held(session: &Entity<AgentSession>, cx: &App) -> Option<Held> {
    let prompt = waiting_prompt(session, cx)?;
    Some(Held { prompt, reason: reason(limit(), working(cx)) })
}

/// "5 tasks at once; 5 are working", "1 task at once; 1 is working".
fn reason(limit: usize, working: usize) -> String {
    let at_once = if limit == 1 { "1 task at once".to_string() } else { format!("{limit} tasks at once") };
    let are = if working == 1 { "is" } else { "are" };
    format!("{at_once}; {working} {are} working")
}

/// How many of the tasks `keep` picks wait for a free slot.
pub fn waiting_count(cx: &App, keep: impl Fn(&AgentSession) -> bool) -> usize {
    let Some(waiting) = cx.try_global::<Waiting>() else { return 0 };
    waiting.list.iter().filter_map(|queued| queued.session.upgrade()).filter(|session| keep(session.read(cx))).count()
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_task_waits_while_the_limit_works_or_another_waits() {
        assert!(may_start(4, 5, 0));
        assert!(!may_start(5, 5, 0), "five work: the sixth waits");
        assert!(!may_start(2, 5, 1), "one waits already: it goes first");
    }

    #[test]
    fn a_task_stopped_while_it_waits_leaves_the_wait() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let session = cx.new(|_| crate::agents::tests::session());
            let queued = Queued { session: session.downgrade(), prompt: "fix the gutter".into(), attachments: Vec::new() };
            cx.default_global::<Waiting>().list.push(queued);
            assert_eq!(waiting_prompt(&session, cx).as_deref(), Some("fix the gutter"));
            session.update(cx, |session, cx| session.cancel(cx));
            assert_eq!(waiting_prompt(&session, cx), None, "Stop takes it out of the wait: its prompt is never sent");
        });
    }

    #[test]
    fn a_held_task_shows_its_prompt_and_why_it_waits() {
        assert_eq!(reason(5, 5), "5 tasks at once; 5 are working");
        assert_eq!(reason(1, 1), "1 task at once; 1 is working");
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            crate::agents::tests::install_store(cx);
            let (held_one, other) = (cx.new(|_| crate::agents::tests::session()), cx.new(|_| crate::agents::tests::session()));
            assert_eq!(held(&held_one, cx), None, "a task that started waits for nothing");
            let queued = Queued { session: held_one.downgrade(), prompt: "fix the gutter\nin the diff".into(), attachments: Vec::new() };
            cx.default_global::<Waiting>().list.push(queued);
            let shown = held(&held_one, cx).expect("it waits");
            assert_eq!(shown.prompt, "fix the gutter\nin the diff");
            assert_eq!(shown.reason, reason(limit(), 0));
            assert_eq!(crate::tasks::title_of(&held_one, cx).as_ref(), "fix the gutter", "titled from its prompt, not the agent's name");
            assert_eq!(held(&other, cx), None);
            assert_eq!(waiting_count(cx, |_| true), 1);
            assert_eq!(waiting_count(cx, |_| false), 0);
        });
    }
}
