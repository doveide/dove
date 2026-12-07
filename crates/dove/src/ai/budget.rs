//! Spending (Settings › AI and models › Spending): what the keys used
//! through dove this calendar month, from the session store's usage (each
//! answer's cost as its provider prices it), and the monthly budget with
//! what happens when it is reached.

use chrono::{DateTime, Datelike as _, Local, LocalResult, TimeZone as _};
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::*;
use serde_json::json;

use super::ids;
use crate::settings::store::{self, Scope};

/// "When the budget is reached".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BudgetAction {
    /// Agents stop before their next request until the budget is raised,
    /// a local model is picked, or the month ends.
    #[default]
    PauseAndAsk,
    /// A notice, and agents go on.
    TellMe,
}

impl BudgetAction {
    fn parse(value: &str) -> Self {
        match value {
            "tell" => BudgetAction::TellMe,
            _ => BudgetAction::PauseAndAsk,
        }
    }
}

/// This month's spend, as last read.
#[derive(Clone, Debug, Default)]
pub struct MonthSpend {
    /// `None` until first read.
    pub total: Option<f64>,
    /// Per provider id, in USD.
    pub by_provider: Vec<(String, f64)>,
}

impl Global for MonthSpend {}

/// The monthly budget in USD; `None`: no budget.
pub fn budget(_: &App) -> Option<f64> {
    store::get::<Option<f64>>(ids::BUDGET, None).filter(|budget| *budget > 0.)
}

pub fn set_budget(budget: Option<f64>, cx: &mut App) {
    store::set(ids::BUDGET, &Scope::User, budget.map(|budget| json!(budget)), cx);
}

pub fn budget_action(_: &App) -> BudgetAction {
    BudgetAction::parse(&store::get::<String>(ids::BUDGET_REACHED, None))
}

/// This calendar month's spend in USD; `None` until read.
pub fn month_spend(cx: &App) -> Option<f64> {
    cx.try_global::<MonthSpend>().and_then(|spend| spend.total)
}

/// What `provider` cost this month.
pub fn provider_spend(provider: &str, cx: &App) -> f64 {
    cx.try_global::<MonthSpend>()
        .map(|spend| spend.by_provider.iter().filter(|(id, _)| id == provider).map(|(_, usd)| usd).sum())
        .unwrap_or(0.)
}

/// Whether this month's spend reached the budget (or a provider's own).
pub fn budget_reached(cx: &App) -> bool {
    let total = month_spend(cx).unwrap_or(0.);
    if budget(cx).is_some_and(|budget| total >= budget) {
        return true;
    }
    let own: serde_json::Map<String, serde_json::Value> = store::get(ids::PROVIDER_BUDGETS, None);
    own.iter().any(|(provider, budget)| budget.as_f64().is_some_and(|budget| budget > 0. && provider_spend(provider, cx) >= budget))
}

/// Read this month's spend again, off the UI thread.
pub fn refresh_spend(cx: &mut App) {
    let since = month_start(Local::now());
    let read = cx.background_executor().spawn(async move {
        dove_agents::native::sessions().and_then(|sessions| sessions.spend_since(since))
    });
    cx.spawn(async move |cx| match read.await {
        Ok(by_provider) => cx.update(|cx| {
            let was_reached = budget_reached(cx);
            let total = by_provider.iter().map(|(_, usd)| usd).sum();
            cx.set_global(MonthSpend { total: Some(total), by_provider });
            if !was_reached && budget_reached(cx) && budget_action(cx) == BudgetAction::TellMe {
                tell_budget_reached(cx);
            }
            cx.refresh_windows();
        }),
        Err(error) => log::warn!("reading this month's spend: {error:#}"),
    })
    .detach();
}

/// "When the budget is reached: Just tell me": a notice in every window;
/// agents go on.
fn tell_budget_reached(cx: &mut App) {
    let Some(budget) = budget(cx) else { return };
    let text = format!("You've reached your ${} budget for this month. Agents go on, as Settings › AI and models says.", money(budget));
    for handle in cx.windows() {
        let text = text.clone();
        let _ = handle.update(cx, |_, window, cx| {
            window.push_notification(Notification::info(text).autohide(true), cx);
        });
    }
}

/// Dollars as the page writes them: "50", "12.40". Nothing spent is "0"
/// (an empty sum of f64 is -0.0, which would print "-0").
pub fn money(usd: f64) -> String {
    let usd = usd + 0.;
    if usd.fract() == 0. { format!("{usd:.0}") } else { format!("{usd:.2}") }
}

/// Midnight of the first of `now`'s month, local time, in ms.
fn month_start(now: DateTime<Local>) -> i64 {
    match Local.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0) {
        LocalResult::Single(start) | LocalResult::Ambiguous(start, _) => start.timestamp_millis(),
        // Midnight skipped by a clock change: the month began at 1 am.
        LocalResult::None => Local
            .with_ymd_and_hms(now.year(), now.month(), 1, 1, 0, 0)
            .earliest()
            .map_or(0, |start| start.timestamp_millis()),
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn the_month_starts_on_the_first_at_midnight() {
        let now = Local.with_ymd_and_hms(2026, 12, 7, 15, 30, 0).unwrap();
        let start = Local.timestamp_millis_opt(month_start(now)).unwrap();
        assert_eq!((start.year(), start.month(), start.day()), (2026, 12, 1));
        assert_eq!(start.format("%H:%M").to_string(), "00:00");
        assert_eq!(BudgetAction::parse("tell"), BudgetAction::TellMe);
        assert_eq!(BudgetAction::parse("anything"), BudgetAction::PauseAndAsk);
    }

    #[test]
    fn nothing_spent_reads_zero_dollars() {
        let nothing: f64 = std::iter::empty::<f64>().sum();
        assert_eq!(money(nothing), "0");
        assert_eq!(money(12.4), "12.40");
        assert_eq!(money(50.), "50");
    }
}
