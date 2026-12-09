//! The limits as the agents keep them: Settings › Spending's daily limit
//! ([`crate::spending`]) and each provider's own monthly budget (set in its
//! dialog, [`super::dialog`]), with what happens when one is reached.

use chrono::{Datelike as _, Local};
use gpui_kit::*;

use super::ids;
use crate::settings::store;

/// "When one is reached".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BudgetAction {
    /// Agents stop before their next request until the limit is raised,
    /// a local model is picked, or the day ends.
    #[default]
    PauseAndAsk,
    /// A notification, and agents go on.
    TellMe,
}

/// This month's spend per provider, as last read.
#[derive(Clone, Debug, Default)]
pub struct MonthSpend {
    /// Per provider id, in USD.
    pub by_provider: Vec<(String, f64)>,
}

impl Global for MonthSpend {}

pub fn budget_action(cx: &App) -> BudgetAction {
    if crate::spending::pauses(cx) { BudgetAction::PauseAndAsk } else { BudgetAction::TellMe }
}

/// What `provider` cost this month.
pub fn provider_spend(provider: &str, cx: &App) -> f64 {
    cx.try_global::<MonthSpend>()
        .map(|spend| spend.by_provider.iter().filter(|(id, _)| id == provider).map(|(_, usd)| usd).sum())
        .unwrap_or(0.)
}

/// Whether today's spend reached the daily limit, or a provider's spend
/// this month its own budget.
pub fn budget_reached(cx: &App) -> bool {
    crate::spending::daily_reached(cx) || !providers_over(cx).is_empty()
}

/// The providers whose spend this month reached their own budget.
pub fn providers_over(cx: &App) -> Vec<String> {
    let own: serde_json::Map<String, serde_json::Value> = store::get(ids::PROVIDER_BUDGETS, None);
    over_budget(&own, |provider| provider_spend(provider, cx))
}

/// The providers of `budgets` (id → dollars; 0: none) that `spent` (by
/// provider) reached.
fn over_budget(budgets: &serde_json::Map<String, serde_json::Value>, spent: impl Fn(&str) -> f64) -> Vec<String> {
    budgets
        .iter()
        .filter(|(provider, budget)| budget.as_f64().is_some_and(|budget| budget > 0. && spent(provider) >= budget))
        .map(|(provider, _)| provider.clone())
        .collect()
}

/// Read what was spent again, off the UI thread.
pub fn refresh_spend(cx: &mut App) {
    crate::spending::refresh(cx);
}

/// What was spent was read: this month's by provider, for the providers'
/// own budgets.
pub fn spend_read(cx: &mut App) {
    let today = Local::now().date_naive();
    let first = today.with_day(1).unwrap_or(today);
    let mut by_provider: Vec<(String, f64)> = Vec::new();
    for used in crate::spending::uses(cx).iter().filter(|used| used.at.date_naive() >= first) {
        match by_provider.iter_mut().find(|(provider, _)| *provider == used.provider) {
            Some((_, usd)) => *usd += used.cost,
            None => by_provider.push((used.provider.clone(), used.cost)),
        }
    }
    cx.set_global(MonthSpend { by_provider });
}

/// Dollars as the page writes them: "50", "12.40". Nothing spent is "0"
/// (an empty sum of f64 is -0.0, which would print "-0").
pub fn money(usd: f64) -> String {
    let usd = usd + 0.;
    if usd.fract() == 0. { format!("{usd:.0}") } else { format!("{usd:.2}") }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn nothing_spent_reads_zero_dollars() {
        let nothing: f64 = std::iter::empty::<f64>().sum();
        assert_eq!(money(nothing), "0");
        assert_eq!(money(12.4), "12.40");
        assert_eq!(money(50.), "50");
    }

    /// One provider's budget reached holds only that provider.
    #[test]
    fn a_provider_budget_is_its_own() {
        let budgets = serde_json::json!({"openrouter": 5.0, "anthropic": 50.0, "openai": 0.0});
        let budgets = budgets.as_object().unwrap();
        let spent = |provider: &str| match provider {
            "openrouter" => 5.,
            "anthropic" => 12.,
            _ => 99.,
        };
        assert_eq!(over_budget(budgets, spent), ["openrouter"], "OpenAI has no budget (0)");
    }
}
