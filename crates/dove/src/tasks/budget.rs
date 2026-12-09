//! The limits (Settings › Spending, and each provider's own monthly budget)
//! as the agents keep them. Once today's spend reaches the daily limit and
//! "When one is reached" says Pause and ask me, every task running on a
//! paid model is held (`Command::HoldForBudget`: each agent stops before its
//! next step, as with Pause all, which is kept apart from it); once a
//! provider's spend this month reaches its budget, the tasks running on that
//! provider are. They stay held until the limit is raised or its day or
//! month ends, their model is switched to one on this machine, or the user
//! picks a model to go on with ("Pick a cheaper model" on the Agents tab's
//! banner).

use std::collections::{HashMap, HashSet};

use gpui_kit::*;

use crate::agents::{AgentSession, AgentStore};

/// What the budget holds, and what it watches to know when to.
#[derive(Default)]
struct Budget {
    /// The tasks the budget holds.
    held: HashSet<EntityId>,
    /// Tasks the user let go on past the budget (they picked a model for
    /// them on the banner, or "Let it go on"), until the budget is no
    /// longer reached. Past the per-task limit, it is for good
    /// ([`crate::spending::let_go_past_limit`]).
    let_go: HashSet<EntityId>,
    /// Each watched task's last (working, model, cost so far): a turn that
    /// ends refreshes the spend, a model switch may lift the hold, a new
    /// cost mid-turn may reach today's limit.
    seen: HashMap<EntityId, (bool, Option<std::sync::Arc<str>>, f64)>,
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

/// Hold a task that runs on a paid model while the budget pauses it
/// (`pausing`) unless the user let it go on; release one the budget held
/// once none of that holds any more.
fn act(pausing: bool, paid: bool, let_go: bool, held: bool) -> Act {
    match (pausing && paid && !let_go, held) {
        (true, false) => Act::Hold,
        (false, true) => Act::Release,
        _ => Act::Keep,
    }
}

/// Whether the budget pauses agents now: a limit is reached (today's, or a
/// provider's), and Settings says to pause and ask rather than only tell.
pub fn pausing(cx: &App) -> bool {
    crate::ai::budget_reached(cx) && crate::ai::budget_action(cx) == crate::ai::BudgetAction::PauseAndAsk
}

/// Whether the budget pauses `session`'s task: today's limit is reached,
/// or the budget of the provider it runs on, and Settings says to pause.
fn pausing_task(session: &AgentSession, cx: &App) -> bool {
    crate::ai::budget_action(cx) == crate::ai::BudgetAction::PauseAndAsk
        && reached_for(crate::spending::daily_reached(cx), &crate::ai::budget::providers_over(cx), provider_of(session))
}

/// Whether a limit holds a task on `provider`: today's (`daily`) holds
/// every one, a provider's only its own.
fn reached_for(daily: bool, providers_over: &[String], provider: Option<&str>) -> bool {
    daily || provider.is_some_and(|provider| providers_over.iter().any(|over| over == provider))
}

/// The provider `session`'s model is of.
fn provider_of(session: &AgentSession) -> Option<&str> {
    let (current, models) = session.models();
    let current = current.as_ref()?;
    models
        .iter()
        .find(|info| info.id == *current)
        .and_then(|info| info.provider.as_deref())
        .or_else(|| current.split_once('/').map(|(provider, _)| provider))
}

/// Whether `session` runs on a model that costs money: not one on this
/// machine (by its provider, or by the address of its server), and not one
/// you marked free in Settings › Spending.
pub fn paid(session: &AgentSession, cx: &App) -> bool {
    let Some(current) = session.models().0.as_deref() else { return true };
    let provider = provider_of(session);
    if provider.is_some_and(crate::ai::is_local_provider) {
        return false;
    }
    // A server you added (`models.yml`) on this machine: the model list
    // gives no price to a model on `localhost`.
    if crate::tasks::model_choices(cx).iter().any(|choice| *choice.id == *current && choice.price.is_none()) {
        return false;
    }
    let model = match provider {
        Some(provider) if !current.starts_with(&format!("{provider}/")) => format!("{provider}/{current}"),
        _ => current.to_owned(),
    };
    !crate::spending::prices(cx).get(&model).is_some_and(|price| price.free)
}

/// Whether the budget holds `session`'s task.
pub fn holds(session: &Entity<AgentSession>, cx: &App) -> bool {
    cx.try_global::<Budget>().is_some_and(|budget| budget.held.contains(&session.entity_id()))
}

/// Let `session`'s task go on past the budget (the user picked a model
/// for it on the banner).
pub fn go_on(session: &Entity<AgentSession>, cx: &mut App) {
    cx.default_global::<Budget>().let_go.insert(session.entity_id());
    crate::spending::let_go_past_limit(session, cx);
    enforce(cx);
}

/// Hold `session` now, before it is given its first prompt, when the
/// budget pauses it and it runs on a paid model: a held agent waits
/// before its next request, so a task started past the budget asks
/// nothing until the budget lets it (the store's observer would only see
/// it once that first request was already sent).
pub fn hold_new(session: &Entity<AgentSession>, cx: &mut App) {
    if !pausing_task(session.read(cx), cx) || !paid(session.read(cx), cx) {
        return;
    }
    session.update(cx, |session, cx| session.command(dove_agents::Command::HoldForBudget { held: true }, cx));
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
        let state = |session: &AgentSession| (session.is_working(), session.models().0.clone(), crate::spending::live_cost(session));
        let now = state(session.read(cx));
        let watch = cx.observe(&session, move |session, cx| {
            let now = state(session.read(cx));
            let Some(before) = cx.default_global::<Budget>().seen.insert(id, now.clone()) else { return };
            // A limit given before the first prompt is kept once the
            // session is saved.
            crate::spending::keep(&session, cx);
            // A turn that starts or ends: what was spent is read again
            // (from where the turn starts, only its own spend is new).
            if before.0 != now.0 {
                crate::ai::refresh_spend(cx);
            }
            // Spent more mid-turn: today's limit may be reached (a long
            // run's spend is read only when its turn ends).
            if before.2 != now.2 {
                crate::spending::check(cx);
                enforce(cx);
            }
            // Over its own limit mid-turn: held before its next step.
            if before.1 != now.1 || crate::spending::task_over(&session, cx) {
                enforce(cx);
                crate::spending::check_tasks(cx);
            }
        });
        let budget = cx.default_global::<Budget>();
        budget.seen.insert(id, now);
        budget.watching.push(watch);
    }
}

/// Hold or release each task as the budget says now.
fn enforce(cx: &mut App) {
    let pauses = crate::spending::pauses(cx);
    let sessions: Vec<Entity<AgentSession>> = AgentStore::global(cx).read(cx).sessions().to_vec();
    let mut changed = false;
    for session in sessions {
        let id = session.entity_id();
        let budget = cx.default_global::<Budget>();
        let (let_go, held) = (budget.let_go.contains(&id), budget.held.contains(&id));
        let past_limit = crate::spending::decided(&session, cx).let_go;
        // Over the per-task limit, when reaching one pauses: as if the
        // daily one were reached, for this task.
        let over = !past_limit && pauses && crate::spending::task_over(&session, cx);
        let pausing = pausing_task(session.read(cx), cx);
        match act(pausing || over, paid(session.read(cx), cx), let_go && !over, held) {
            Act::Hold => {
                session.update(cx, |session, cx| session.command(dove_agents::Command::HoldForBudget { held: true }, cx));
                cx.default_global::<Budget>().held.insert(id);
                changed = true;
            }
            Act::Release => {
                cx.default_global::<Budget>().held.remove(&id);
                // What the user paused (all, or agents by name) stays.
                session.update(cx, |session, cx| session.command(dove_agents::Command::HoldForBudget { held: false }, cx));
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

    /// Today's limit holds every task; a provider's budget only the tasks
    /// running on that provider.
    #[test]
    fn a_provider_budget_holds_only_its_own_tasks() {
        let over = ["openrouter".to_string()];
        assert!(reached_for(false, &over, Some("openrouter")));
        assert!(!reached_for(false, &over, Some("anthropic")), "another provider goes on");
        assert!(!reached_for(false, &over, None));
        assert!(reached_for(true, &[], Some("anthropic")), "today's limit holds every paid task");
    }
}
