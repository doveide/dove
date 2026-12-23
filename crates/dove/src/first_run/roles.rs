//! Step 3, "Who does what" (frame 145075): which model each job runs on,
//! picked from what was connected and leaning toward the best results, a
//! balance, or the lowest cost; what each costs in a typical use; and a
//! daily spend limit. Every select is Settings › AI and models' model
//! select ([`crate::ai::ui::model_select`]); the limit is Settings ›
//! Spending's.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::FirstRun;
use crate::{
    ai::{
        ids, models,
        ui::{Job, model_select},
    },
    settings::store::{self, Scope},
    theme::{Tokens, tokens},
};

/// Settings › Spending's daily limit, in dollars (0: none).
pub const DAILY_LIMIT: &str = "spend.daily_limit";
/// The limit the first launch suggests.
const SUGGESTED_LIMIT: f64 = 5.;

/// What "Lean toward" picks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lean {
    Best,
    Balanced,
    Cheapest,
}

/// Where a job's model is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// An agent role (`roles.<role>` in the agent config).
    Role(&'static str),
    /// A registry setting holding a model selector.
    Setting(&'static str),
}

/// One job of the list.
pub struct Row {
    pub label: &'static str,
    pub description: &'static str,
    pub icon: IconName,
    pub slot: Slot,
    /// Input tokens a typical use sends: with the model's price, what one
    /// use costs.
    pub tokens: u32,
}

pub const ROWS: [Row; 7] = [
    Row {
        label: "Ask AI",
        description: "Answers questions and makes small edits",
        icon: IconName::Sparkles,
        slot: Slot::Role("ask"),
        tokens: 7_000,
    },
    Row {
        label: "Lead",
        description: "Plans a task and hands out the steps",
        icon: IconName::Bot,
        slot: Slot::Role("lead"),
        tokens: 24_000,
    },
    Row { label: "Worker", description: "Writes the code", icon: IconName::Pencil, slot: Slot::Role("worker"), tokens: 33_000 },
    Row {
        label: "Reviewer",
        description: "Reads changes and runs checks",
        icon: IconName::Eye,
        slot: Slot::Role("reviewer"),
        tokens: 20_000,
    },
    Row { label: "Tester", description: "Writes and runs tests", icon: IconName::FlaskConical, slot: Slot::Role("runner"), tokens: 13_000 },
    Row {
        label: "Small jobs",
        description: "Commit messages, names, summaries",
        icon: IconName::FileText,
        slot: Slot::Setting(ids::TITLES_MODEL),
        tokens: 3_000,
    },
    Row {
        label: "Suggestions as you type",
        description: "Gray text you accept with Tab",
        icon: IconName::Keyboard,
        slot: Slot::Setting(ids::SUGGESTIONS_MODEL),
        tokens: 2_000,
    },
];

/// A model that can be picked: `provider/id` and its price per million
/// input tokens (`None`: runs on this computer, free).
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub price: Option<f64>,
}

/// The model for each of [`ROWS`] when leaning `lean`, from `candidates`.
pub fn picks(lean: Lean, candidates: &[Candidate]) -> [Option<String>; 7] {
    let mut cloud: Vec<&Candidate> = candidates.iter().filter(|candidate| candidate.price.is_some()).collect();
    cloud.sort_by(|a, b| b.price.partial_cmp(&a.price).unwrap_or(std::cmp::Ordering::Equal));
    let local = candidates.iter().find(|candidate| candidate.price.is_none()).map(|candidate| candidate.id.clone());
    let strongest = cloud.first().map(|candidate| candidate.id.clone());
    // The family of the strongest: its provider's models, priciest first.
    let provider = strongest.as_deref().and_then(|id| id.split('/').next()).unwrap_or_default();
    let family: Vec<&Candidate> = cloud.iter().copied().filter(|candidate| candidate.id.split('/').next() == Some(provider)).collect();
    let middle = family.get(family.len() / 2).map(|candidate| candidate.id.clone());
    let cheapest = family.last().map(|candidate| candidate.id.clone());
    let small = local.clone().or_else(|| cheapest.clone());
    let any = |pick: Option<String>| pick.or_else(|| local.clone());
    match lean {
        Lean::Best => [
            strongest.clone(),
            strongest.clone(),
            strongest.clone(),
            strongest.clone(),
            strongest.clone(),
            any(middle.clone()),
            any(middle),
        ]
        .map(any),
        Lean::Balanced => [middle.clone(), strongest, middle.clone(), cheapest, middle, small.clone(), small].map(any),
        Lean::Cheapest => [small.clone(), small.clone(), small.clone(), small.clone(), small.clone(), small.clone(), small].map(any),
    }
}

/// What one typical use costs at `price` ($ per million input tokens);
/// `None` when it runs on this computer.
pub fn cost(price: Option<f64>, tokens: u32) -> Option<f64> {
    price.map(|price| price * f64::from(tokens) / 1_000_000.)
}

/// "$0.12", or "free".
pub fn cost_label(cost: Option<f64>) -> String {
    match cost {
        None => "free".into(),
        Some(cost) => format!("${cost:.2}"),
    }
}

/// "about $0.30": a typical task (the lead, a worker, a reviewer and a
/// tester each at work once), to the nearest five cents; "nothing" when
/// every one of them is free.
pub fn task_label(costs: &[Option<f64>]) -> String {
    let total: f64 = costs.iter().flatten().sum();
    if total <= 0. {
        return "nothing".into();
    }
    let rounded = ((total * 20.).round() / 20.).max(0.05);
    format!("about ${rounded:.2}")
}

/// The model a slot holds now.
fn current(slot: Slot, cx: &mut App) -> Option<Arc<str>> {
    match slot {
        Slot::Role(role) => models::role_model(role, cx).or_else(|| models::configured_role(role, cx).map(Arc::from)),
        Slot::Setting(id) => Some(store::get::<String>(id, None)).filter(|id| !id.is_empty()).map(Arc::from),
    }
}

fn job(slot: Slot) -> Job {
    match slot {
        Slot::Role(role) => Job::Role(role),
        Slot::Setting(id) => Job::Setting(id),
    }
}

fn apply(slot: Slot, model: &str, cx: &mut App) {
    match slot {
        Slot::Role(role) => {
            let roles: &'static [&'static str] = match role {
                "ask" => &["ask"],
                "lead" => &["lead"],
                "worker" => &["worker"],
                "reviewer" => &["reviewer"],
                _ => &["runner"],
            };
            models::set_roles(roles, Some(Arc::from(model)), cx);
        }
        Slot::Setting(id) => store::set(id, &Scope::User, Some(json!(model)), cx),
    }
}

/// What showing step 3 writes by itself: the balanced picks while no job
/// has a model the user chose (`chosen`), and the suggested daily limit on
/// the very first launch (not Help › Welcome again) while none is set.
/// Models picked before are never replaced; the lean buttons still apply.
pub fn on_entering(chosen: bool, first_launch: bool, limit: f64) -> (bool, bool) {
    (!chosen, first_launch && limit <= 0.)
}

/// Whether a job of [`ROWS`] has a model the user chose: its role in the
/// agent config, its model setting.
fn any_chosen() -> bool {
    let roles = models::read_configured();
    ROWS.iter().any(|row| match row.slot {
        Slot::Role(role) => roles.get(role).is_some_and(|model| !model.is_empty()),
        Slot::Setting(id) => store::own(id, &Scope::User).is_some_and(|model| model.as_str().is_some_and(|model| !model.is_empty())),
    })
}

impl FirstRun {
    /// Step 3 shows: the first time, pick for the balance and suggest the
    /// daily limit, as [`on_entering`] allows.
    pub(super) fn enter_roles(&mut self, cx: &mut Context<Self>) {
        if !self.roles_picked {
            self.roles_picked = true;
            let first_launch = !crate::settings::state::read(|stored| stored.first_run_done);
            let (pick, limit) = on_entering(any_chosen(), first_launch, store::get::<f64>(DAILY_LIMIT, None));
            if pick {
                self.lean(Lean::Balanced, cx);
            }
            if limit {
                store::set(DAILY_LIMIT, &Scope::User, Some(json!(SUGGESTED_LIMIT)), cx);
            }
        }
    }

    fn candidates(cx: &App) -> Vec<Candidate> {
        models::picker_models(cx)
            .into_iter()
            .filter(|(_, shown)| *shown)
            .map(|(choice, _)| Candidate {
                id: choice.id.to_string(),
                price: choice.price.filter(|_| !crate::ai::is_local_provider(&choice.provider)),
            })
            .collect()
    }

    pub(super) fn lean(&mut self, lean: Lean, cx: &mut Context<Self>) {
        self.lean = lean;
        let picked = picks(lean, &Self::candidates(cx));
        for (row, pick) in ROWS.iter().zip(picked) {
            if let Some(model) = pick {
                apply(row.slot, &model, cx);
            }
        }
        cx.notify();
    }

    fn step_limit(&mut self, by: f64, cx: &mut Context<Self>) {
        let now: f64 = store::get(DAILY_LIMIT, None);
        let next = (now + by).max(0.);
        store::set(DAILY_LIMIT, &Scope::User, (next > 0.).then(|| json!(next)), cx);
        cx.notify();
    }

    pub(super) fn render_roles(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let leans = [(Lean::Best, "Best results"), (Lean::Balanced, "Balanced"), (Lean::Cheapest, "Lowest cost")];
        let segmented = leans.iter().fold(
            div().flex().flex_none().items_center().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.surface_subtle),
            |row, (lean, label)| {
                let on = self.lean == *lean;
                let lean = *lean;
                row.child(
                    div()
                        .id(SharedString::from(format!("lean-{label}")))
                        .py(px(3.))
                        .px(px(10.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(on, |this| this.bg(t.surface_active).font_weight(FontWeight::MEDIUM))
                        .text_size(px(12.))
                        .line_height(px(15.))
                        .text_color(if on { t.text } else { t.text_secondary })
                        .on_click(cx.listener(move |this, _, _, cx| this.lean(lean, cx)))
                        .child(*label),
                )
            },
        );
        let mut costs: Vec<Option<f64>> = Vec::new();
        let mut local_used = None;
        let mut rows: Vec<AnyElement> = Vec::new();
        for (ix, row) in ROWS.iter().enumerate() {
            let model = current(row.slot, cx);
            let choice = model.as_deref().and_then(|id| models::choice(id, cx));
            let local = choice.as_ref().is_some_and(|choice| crate::ai::is_local_provider(&choice.provider));
            if local && local_used.is_none() {
                local_used = choice.as_ref().map(|choice| choice.group.to_string());
            }
            let row_cost = choice.as_ref().and_then(|choice| if local { None } else { cost(choice.price, row.tokens) });
            if (1..=4).contains(&ix) {
                costs.push(row_cost);
            }
            let hue = match row.label {
                "Ask AI" => t.purple,
                "Lead" => t.blue,
                "Worker" => t.pink,
                "Reviewer" => t.teal,
                "Tester" => t.indigo,
                _ => t.text_secondary,
            };
            let price = match (&choice, local) {
                (None, _) => div().text_size(px(11.5)).text_color(t.text_faint).child("—"),
                (Some(_), true) => div().text_size(px(11.5)).text_color(t.green).child("free"),
                (Some(_), false) => div().text_size(px(11.5)).text_color(t.text_muted).child(cost_label(row_cost)),
            };
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .py(px(11.))
                    .px(px(14.))
                    .when(ix + 1 < ROWS.len(), |this| this.border_b_1().border_color(t.border_subtle))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(Icon::new(row.icon).size(px(14.)).text_color(hue))
                                    .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child(row.label)),
                            )
                            .child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_muted).child(row.description)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(model_select(format!("first-run-{}", row.label), job(row.slot), window, cx))
                            .child(div().flex().justify_end().w(px(58.)).child(price)),
                    )
                    .into_any_element(),
            );
        }
        let limit: f64 = store::get(DAILY_LIMIT, None);
        let stepper_button = |id: &'static str, icon: IconName, by: f64| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .cursor_pointer()
                .hover(|this| this.bg(t.surface_hover))
                .on_click(cx.listener(move |this, _, _, cx| this.step_limit(by, cx)))
                .child(Icon::new(icon).size(px(15.)).text_color(t.text_secondary))
        };
        let summary = {
            let mut text = format!("A typical task costs {} with these.", task_label(&costs));
            if let Some(local) = local_used {
                text.push_str(&format!(" {local} runs on this computer, so its jobs are free."));
            }
            text
        };
        div()
            .flex()
            .flex_col()
            .w(px(720.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(12.5)).line_height(px(15.)).text_color(t.text_secondary).child("Lean toward"))
                    .child(segmented)
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(t.text_faint).child("per typical use")),
            )
            .child(div().h(px(12.)))
            .child(card(&t).children(rows))
            .child(div().h(px(14.)))
            .child(
                card(&t).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(16.))
                        .py(px(11.))
                        .px(px(14.))
                        .child(
                            div()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(Icon::new(IconName::Wallet).size(px(15.)).text_color(t.text_secondary))
                                        .child(div().text_size(px(13.)).line_height(px(16.)).text_color(t.text).child("Daily spend limit")),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .line_height(px(17.))
                                        .text_color(t.text_muted)
                                        .child("Your own cap across all tasks. Agents pause and ask you when it's reached."),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .p(px(1.))
                                .rounded(px(6.))
                                .bg(t.surface_subtle)
                                .border_1()
                                .border_color(t.border_default)
                                .child(stepper_button("limit-less", IconName::Minus, -1.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .h(px(26.))
                                        .px(px(8.))
                                        .border_l_1()
                                        .border_r_1()
                                        .border_color(t.border_subtle)
                                        .map(|this| {
                                            if limit > 0. {
                                                this.child(div().text_size(px(12.5)).text_color(t.text).child(format!("${limit:.0}")))
                                                    .child(div().text_size(px(11.5)).text_color(t.text_muted).child("a day"))
                                            } else {
                                                this.child(div().text_size(px(12.5)).text_color(t.text).child("No limit"))
                                            }
                                        }),
                                )
                                .child(stepper_button("limit-more", IconName::Plus, 1.)),
                        ),
                ),
            )
            .child(div().h(px(12.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(4.))
                    .child(Icon::new(IconName::CircleCheck).size(px(12.)).text_color(t.green))
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(summary)),
            )
            .into_any_element()
    }
}

fn card(t: &Tokens) -> Div {
    div().flex().flex_col().rounded(px(10.)).bg(t.raised_bg).border_1().border_color(t.border_subtle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn candidate(id: &str, price: Option<f64>) -> Candidate {
        Candidate { id: id.into(), price }
    }

    #[test]
    fn balanced_leads_strong_reviews_light_and_keeps_small_jobs_local() {
        let candidates = [
            candidate("anthropic/haiku-5", Some(1.)),
            candidate("anthropic/opus-5-5", Some(5.)),
            candidate("anthropic/sonnet-5", Some(3.)),
            candidate("ollama/qwen3-coder:30b", None),
        ];
        let picked = picks(Lean::Balanced, &candidates);
        let ids: Vec<&str> = picked.iter().map(|pick| pick.as_deref().unwrap()).collect();
        assert_eq!(
            ids,
            [
                "anthropic/sonnet-5",
                "anthropic/opus-5-5",
                "anthropic/sonnet-5",
                "anthropic/haiku-5",
                "anthropic/sonnet-5",
                "ollama/qwen3-coder:30b",
                "ollama/qwen3-coder:30b"
            ]
        );
        let best = picks(Lean::Best, &candidates);
        assert_eq!(best[3].as_deref(), Some("anthropic/opus-5-5"), "best results review with the strongest");
        let cheapest = picks(Lean::Cheapest, &candidates);
        assert!(cheapest.iter().all(|pick| pick.as_deref() == Some("ollama/qwen3-coder:30b")));
    }

    #[test]
    fn with_only_a_local_model_everything_runs_on_it() {
        let picked = picks(Lean::Balanced, &[candidate("ollama/qwen3", None)]);
        assert!(picked.iter().all(|pick| pick.as_deref() == Some("ollama/qwen3")));
        assert!(picks(Lean::Best, &[]).iter().all(Option::is_none));
    }

    #[test]
    fn costs_read_like_the_frame() {
        assert_eq!(cost_label(cost(Some(5.), 24_000)), "$0.12");
        assert_eq!(cost_label(cost(Some(3.), 33_000)), "$0.10");
        assert_eq!(cost_label(cost(None, 2_000)), "free");
        let task = [cost(Some(5.), 24_000), cost(Some(3.), 33_000), cost(Some(1.), 20_000), cost(Some(3.), 13_000)];
        assert_eq!(task_label(&task), "about $0.30");
        assert_eq!(task_label(&[None, None]), "nothing");
        assert_eq!(task_label(&[None, Some(0.001)]), "about $0.05");
    }

    #[test]
    fn showing_the_welcome_again_replaces_no_model_and_sets_no_limit() {
        // The first launch, nothing chosen: the balance is picked, $5 suggested.
        assert_eq!(on_entering(false, true, 0.), (true, true));
        // Help › Welcome again with models chosen: nothing is written.
        assert_eq!(on_entering(true, false, 0.), (false, false));
        // Again with no model chosen yet: the picks fill the empty jobs, no limit.
        assert_eq!(on_entering(false, false, 0.), (true, false));
        // A limit of the user's stays.
        assert_eq!(on_entering(true, true, 20.), (false, false));
    }
}
