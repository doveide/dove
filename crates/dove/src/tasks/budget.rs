//! The monthly budget (Settings › AI and models › Spending) as the agents
//! keep it. Once this month's spend reaches it and "When the budget is
//! reached" says Pause and ask me, every task running on a paid model is
//! held (`Command::Hold`, as Pause all does: each agent stops before its
//! next step) until the budget is raised or the month ends, its model is
//! switched to one on this machine, or the user picks a model to go on
//! with ("Pick a cheaper model" on the Agents tab's banner).

use std::collections::{HashMap, HashSet};

use gpui_kit::*;

use crate::agents::{AgentSession, AgentStore};

/// What the budget holds, and what it watches to know when to.
#[derive(Default)]
struct Budget {
    /// The tasks the budget holds.
    held: HashSet<EntityId>,
    /// Tasks the user let go on past the budget (they picked a model for
    /// them on the banner), until the budget is no longer reached.
    let_go: HashSet<EntityId>,
    /// Each watched task's last (working, model): a turn that ends
    /// refreshes the spend, a model switch may lift the hold.
    seen: HashMap<EntityId, (bool, Option<std::sync::Arc<str>>)>,
    watching: Vec<Subscription>,
}

impl Global for Budget {}

/// What the budget does to one task now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Hold,
    Release,
    Keep,
}

/// Hold a task that runs on a paid model while the budget pauses agents
/// (`pausing`) unless the user let it go on; release one the budget held
/// once none of that holds any more.
fn act(pausing: bool, paid: bool, let_go: bool, held: bool) -> Act {
    match (pausing && paid && !let_go, held) {
        (true, false) => Act::Hold,
        (false, true) => Act::Release,
        _ => Act::Keep,
    }
}

/// Whether the budget pauses agents now: it is reached, and Settings says
/// to pause and ask rather than only tell.
pub fn pausing(cx: &App) -> bool {
    crate::ai::budget_reached(cx) && crate::ai::budget_action(cx) == crate::ai::BudgetAction::PauseAndAsk
}

/// Whether `session` runs on a model that costs money (not one on this
/// machine).
fn paid(session: &AgentSession) -> bool {
    let (current, models) = session.models();
    let Some(current) = current else { return true };
    let provider = models
        .iter()
        .find(|info| info.id == *current)
        .and_then(|info| info.provider.as_deref())
        .or_else(|| current.split_once('/').map(|(provider, _)| provider));
    !provider.is_some_and(crate::ai::is_local_provider)
}

/// Whether the budget holds `session`'s task.
pub fn holds(session: &Entity<AgentSession>, cx: &App) -> bool {
    cx.try_global::<Budget>().is_some_and(|budget| budget.held.contains(&session.entity_id()))
}

/// Let `session`'s task go on past the budget (the user picked a model
/// for it on the banner).
pub fn go_on(session: &Entity<AgentSession>, cx: &mut App) {
    cx.default_global::<Budget>().let_go.insert(session.entity_id());
    enforce(cx);
}

/// Hold `session` now, before it is given its first prompt, when the
/// budget pauses agents and it runs on a paid model: a held agent waits
/// before its next request, so a task started past the budget asks
/// nothing until the budget lets it (the store's observer would only see
/// it once that first request was already sent).
pub fn hold_new(session: &Entity<AgentSession>, cx: &mut App) {
    if !pausing(cx) || !paid(session.read(cx)) {
        return;
    }
    session.update(cx, |session, cx| session.command(dove_agents::Command::Hold { agent: None, held: true }, cx));
    cx.default_global::<Budget>().held.insert(session.entity_id());
}

/// Watch the budget and the tasks. Once (from [`super::init`]).
pub(super) fn init(cx: &mut App) {
    if cx.try_global::<Budget>().is_some_and(|budget| !budget.watching.is_empty()) {
        return;
    }
    let store = AgentStore::global(cx);
    let tasks = cx.observe(&store, |_, cx| {
        watch_sessions(cx);
        enforce(cx);
    });
    // A new spend reading, or the budget or "When the budget is reached"
    // changed in Settings (the spend is read again then too: settings
    // were reloaded, maybe after a while).
    let spend = cx.observe_global::<crate::ai::budget::MonthSpend>(budget_changed);
    let settings = cx.observe_global::<crate::settings::store::Changed>(|cx| {
        crate::ai::refresh_spend(cx);
        budget_changed(cx);
    });
    cx.default_global::<Budget>().watching.extend([tasks, spend, settings]);
    watch_sessions(cx);
    crate::ai::refresh_spend(cx);
    enforce(cx);
}

/// The spend or the budget changed: once it is no longer reached, a task
/// the user let go on past it is held again next time.
fn budget_changed(cx: &mut App) {
    if !crate::ai::budget_reached(cx) {
        cx.default_global::<Budget>().let_go.clear();
    }
    enforce(cx);
}

/// Watch every task not watched yet: a turn that ends refreshes this
/// month's spend; a model switch may lift the hold.
fn watch_sessions(cx: &mut App) {
    let sessions: Vec<Entity<AgentSession>> = AgentStore::global(cx).read(cx).sessions().to_vec();
    for session in sessions {
        let id = session.entity_id();
        if cx.default_global::<Budget>().seen.contains_key(&id) {
            continue;
        }
        let state = |session: &AgentSession| (session.is_working(), session.models().0.clone());
        let now = state(session.read(cx));
        let watch = cx.observe(&session, move |session, cx| {
            let now = state(session.read(cx));
            let Some(before) = cx.default_global::<Budget>().seen.insert(id, now.clone()) else { return };
            if before.0 && !now.0 {
                crate::ai::refresh_spend(cx);
            }
            if before.1 != now.1 {
                enforce(cx);
            }
        });
        let budget = cx.default_global::<Budget>();
        budget.seen.insert(id, now);
        budget.watching.push(watch);
    }
}

/// Hold or release each task as the budget says now.
fn enforce(cx: &mut App) {
    let pausing = pausing(cx);
    let sessions: Vec<Entity<AgentSession>> = AgentStore::global(cx).read(cx).sessions().to_vec();
    let mut changed = false;
    for session in sessions {
        let id = session.entity_id();
        let budget = cx.default_global::<Budget>();
        let (let_go, held) = (budget.let_go.contains(&id), budget.held.contains(&id));
        match act(pausing, paid(session.read(cx)), let_go, held) {
            Act::Hold => {
                session.update(cx, |session, cx| session.command(dove_agents::Command::Hold { agent: None, held: true }, cx));
                cx.default_global::<Budget>().held.insert(id);
                changed = true;
            }
            Act::Release => {
                cx.default_global::<Budget>().held.remove(&id);
                // The user's own Pause all stays.
                if !super::paused(&session, cx).all {
                    session.update(cx, |session, cx| session.command(dove_agents::Command::Hold { agent: None, held: false }, cx));
                }
                changed = true;
            }
            Act::Keep => {}
        }
    }
    if changed {
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    /// Paid tasks are held while the budget pauses agents; a local model,
    /// a task the user let go on, or the budget lifting releases them; a
    /// task the budget never held is left alone.
    #[test]
    fn holds_paid_tasks_while_the_budget_pauses() {
        assert_eq!(act(true, true, false, false), Act::Hold);
        assert_eq!(act(true, true, false, true), Act::Keep);
        assert_eq!(act(true, false, false, true), Act::Release, "switched to a local model");
        assert_eq!(act(true, true, true, true), Act::Release, "the user picked a model to go on with");
        assert_eq!(act(false, true, false, true), Act::Release, "budget raised or a new month");
        assert_eq!(act(true, false, false, false), Act::Keep, "a local model is never held");
        assert_eq!(act(false, true, false, false), Act::Keep);
    }
}
