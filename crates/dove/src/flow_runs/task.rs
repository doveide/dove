//! A flow task's column (150201, 151255, sheet 150820 "After you send it
//! back" / "Approved", sheet 151912 "Resumed"): over its chat, the flow it
//! runs with Open flow ↗, a chip per step (done, running, waiting on you,
//! stopped), then what needs you (the flow's question, a pause) or what you
//! last answered, and "Done so far". Clicking the flow's header collapses or
//! expands the section at will; cleanly finished runs fold to a one-line
//! summary by default, and a new question or pause opens it automatically.

use std::{collections::HashMap, sync::Arc};

use dove_agents::{NodeState, RunId, RunOutcome};
use dove_flow::runs::{self, Ev, Mark, RunRecord, StepKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ask, node_hue, paused, trouble};
use crate::{
    agents::{AgentSession, RunView},
    kit::{Control as _, dot},
    theme::{Tokens, tokens, with_alpha},
};

/// A step chip's look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Done,
    Running,
    NeedsYou,
    Stopped,
    Ahead,
}

/// How a node's state reads as a chip.
pub fn chip(state: Option<&NodeState>) -> Chip {
    match state {
        Some(NodeState::Done) => Chip::Done,
        Some(NodeState::Running | NodeState::Waiting | NodeState::Queued) => Chip::Running,
        Some(NodeState::NeedsYou) => Chip::NeedsYou,
        Some(NodeState::Failed(_)) => Chip::Stopped,
        Some(NodeState::Idle | NodeState::Skipped) | None => Chip::Ahead,
    }
}

/// The user's explicit fold choice for one flow task's section.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FoldChoice {
    /// `true`: open; `false`: collapsed to the header bar.
    open: bool,
    /// The run this choice was made for; starting another run on the same
    /// session resets the section to the new run's default even when both runs
    /// share the same `default_open`.
    run_id: Option<RunId>,
    /// The phase default when the user toggled; when the run transitions
    /// between active and cleanly finished, the section follows the new
    /// phase's default.
    default_open: bool,
    /// Pending approval ids (`mine`) present when the user collapsed. A new
    /// approval not in this list auto-opens the section so it isn't missed.
    seen_approvals: Vec<Arc<str>>,
}

/// Per-session fold state for flow task sections.
#[derive(Default)]
struct SectionFolds(HashMap<EntityId, FoldChoice>);

impl Global for SectionFolds {}

/// Effective run outcome, falling back to the persisted [`RunRecord`] when a
/// replayed [`RunView`] has no `RunFinished` event (such as a run that was
/// stopped or cut off when Dove closed).
fn resolved_outcome(finished: Option<&RunOutcome>, record: Option<&RunRecord>, live: bool) -> Option<RunOutcome> {
    if let Some(outcome) = finished {
        return Some(outcome.clone());
    }
    if live {
        return None;
    }
    match record?.status(false) {
        runs::Status::Finished => Some(RunOutcome::Success),
        runs::Status::Failed => Some(RunOutcome::Failure(Arc::from(""))),
        runs::Status::Stopped => Some(RunOutcome::Stopped),
        runs::Status::Running | runs::Status::Waiting | runs::Status::Paused => None,
    }
}

/// Total USD cost of the run, preferring the live/finished [`RunView`] and
/// falling back to [`RunRecord::cost`] for replayed runs.
fn run_cost_usd(run_view: Option<&RunView>, record: Option<&RunRecord>) -> f64 {
    run_view
        .and_then(|run| {
            run.finished.as_ref().map(|f| f.cost_usd).filter(|&cost| cost > 0.).or_else(|| (run.spent_usd > 0.).then_some(run.spent_usd))
        })
        .or_else(|| record.map(RunRecord::cost))
        .unwrap_or(0.)
}

/// Whether a flow task's section defaults to open without a user override:
/// open while running, not yet started, failed/stopped, or waiting on you;
/// collapsed once finished cleanly (including a replayed completed run).
fn default_section_open(has_run: bool, live: bool, outcome: Option<&RunOutcome>, has_approvals: bool, has_failed_chip: bool) -> bool {
    if has_approvals || !has_run || live || has_failed_chip {
        return true;
    }
    match outcome {
        Some(RunOutcome::Success) | None => false,
        Some(RunOutcome::Failure(_) | RunOutcome::Stopped) => true,
    }
}

/// Whether the section is currently open, given the user's last choice,
/// the current run id, the current phase's default, and active approval ids.
fn section_is_open(choice: Option<&FoldChoice>, run_id: Option<&RunId>, default_open: bool, approvals: &[Arc<str>]) -> bool {
    let Some(choice) = choice else {
        return default_open;
    };
    if choice.run_id.as_ref() != run_id || choice.default_open != default_open {
        return default_open;
    }
    if !choice.open && approvals.iter().any(|id| !choice.seen_approvals.contains(id)) {
        return true;
    }
    choice.open
}

/// The choice to store after clicking the section's toggle header.
fn toggled_choice(currently_open: bool, run_id: Option<RunId>, default_open: bool, approvals: Vec<Arc<str>>) -> FoldChoice {
    FoldChoice { open: !currently_open, run_id, default_open, seen_approvals: approvals }
}

/// Visual tone for the collapsed flow header's compact summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryTone {
    Muted,
    Running,
    Done,
    NeedsYou,
    Stopped,
}

/// Compact summary shown beside the flow name while the section is collapsed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CollapsedSummary {
    tone: SummaryTone,
    text: String,
}

fn collapsed_summary(
    chips: &[Chip],
    has_run: bool,
    live: bool,
    outcome: Option<&RunOutcome>,
    has_pause_or_budget: bool,
    has_ask: bool,
    cost_usd: f64,
) -> CollapsedSummary {
    let total = chips.len();
    let done = chips.iter().filter(|look| **look == Chip::Done).count();
    let cost = (cost_usd > 0.).then(|| runs::money(cost_usd));
    let with_cost = |base: String| match &cost {
        Some(cost) => format!("{base} · {cost}"),
        None => base,
    };
    if has_pause_or_budget || (live && chips.contains(&Chip::Stopped)) {
        let text = if total > 0 { format!("paused · {done} of {total}") } else { "paused".to_owned() };
        return CollapsedSummary { tone: SummaryTone::Stopped, text };
    }
    if has_ask || chips.contains(&Chip::NeedsYou) {
        let text = if total > 0 { format!("needs you · {done} of {total}") } else { "needs you".to_owned() };
        return CollapsedSummary { tone: SummaryTone::NeedsYou, text };
    }
    if live {
        let base = if total > 0 { format!("{done} of {total}") } else { "running".to_owned() };
        return CollapsedSummary { tone: SummaryTone::Running, text: with_cost(base) };
    }
    if matches!(outcome, Some(RunOutcome::Failure(_))) || chips.contains(&Chip::Stopped) {
        let base = if total > 0 { format!("failed · {done} of {total}") } else { "failed".to_owned() };
        return CollapsedSummary { tone: SummaryTone::Stopped, text: with_cost(base) };
    }
    if matches!(outcome, Some(RunOutcome::Stopped)) {
        let base = if total > 0 { format!("stopped · {done} of {total}") } else { "stopped".to_owned() };
        return CollapsedSummary { tone: SummaryTone::Muted, text: with_cost(base) };
    }
    if has_run {
        let base = if total > 0 { format!("{done} of {total} done") } else { "done".to_owned() };
        return CollapsedSummary { tone: SummaryTone::Done, text: with_cost(base) };
    }
    let text = if total == 1 {
        "1 step".to_owned()
    } else if total > 1 {
        format!("{total} steps")
    } else {
        "flow".to_owned()
    };
    CollapsedSummary { tone: SummaryTone::Muted, text }
}

/// The section over a flow task's chat; `None` for a task on the built-in flow or with flow off.
pub fn section(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let flow = session.read(cx).flow()?.clone();
    if !flow.is_custom() {
        return None;
    }
    let t = tokens(cx);
    let graph = flow.flow.clone()?;
    let run_view = flow.run.clone();
    let record: Option<Arc<RunRecord>> = run_view.as_ref().and_then(|run| super::record(&run.id, cx));
    let paused_at = record.as_ref().and_then(|record| {
        let marks = record.marks();
        marks
            .into_iter()
            .find_map(|(node, (mark, detail))| (mark == Mark::NeedsYou && detail.is_some_and(|d| d.starts_with("Paused"))).then_some(node))
    });
    let steps = runs::steps_of(&graph);
    let step_looks: Vec<(String, Chip)> = steps
        .iter()
        .map(|node| {
            let state = run_view.as_ref().and_then(|run| run.nodes.get(node.as_str())).map(|node| &node.state);
            let look = if paused_at.as_deref() == Some(node.as_str()) { Chip::Stopped } else { chip(state) };
            let name = super::find(Some(&*graph), node)
                .map(|node| dove_flow::validate::node_title(node, &graph.swarms))
                .unwrap_or_else(|| node.clone());
            (name, look)
        })
        .collect();

    let mine = super::mine(session, cx);
    let approval_ids: Vec<Arc<str>> = mine.iter().map(|approval| approval.id.clone()).collect();
    let has_ask = mine.iter().any(|approval| ask::is_ask(&approval.id));
    let has_pause_or_budget = mine.iter().any(|approval| paused::is_pause(&approval.id) || trouble::is_budget(&approval.id));
    let has_run = run_view.is_some();
    let live = run_view.as_ref().is_some_and(|run| super::is_run_live(session.read(cx), run));
    let finished_outcome = run_view.as_ref().and_then(|run| run.finished.as_ref()).map(|finished| &finished.outcome);
    let outcome = resolved_outcome(finished_outcome, record.as_deref(), live);
    let looks: Vec<Chip> = step_looks.iter().map(|(_, look)| *look).collect();
    let has_failed_chip = looks.contains(&Chip::Stopped);
    let default_open = default_section_open(has_run, live, outcome.as_ref(), !mine.is_empty(), has_failed_chip);
    let run_id = run_view.as_ref().map(|run| run.id.clone());
    let session_key = session.entity_id();
    let open = section_is_open(
        cx.try_global::<SectionFolds>().and_then(|folds| folds.0.get(&session_key)),
        run_id.as_ref(),
        default_open,
        &approval_ids,
    );

    let summary = (!open).then(|| {
        let cost_usd = run_cost_usd(run_view.as_ref(), record.as_deref());
        collapsed_summary(&looks, has_run, live, outcome.as_ref(), has_pause_or_budget, has_ask, cost_usd)
    });

    let id: dove_flow::FlowId = dove_flow::FlowId::new(flow.id.to_string());
    let ran = graph.clone();
    let hover = t.surface_hover;
    let toggle_label = match &summary {
        Some(summary) => format!("{} flow, {}", flow.name, summary.text),
        None => format!("{} flow", flow.name),
    };
    let toggle_run_id = run_id.clone();
    let toggle_approvals = approval_ids.clone();
    let mut toggle = h_flex()
        .id("task-flow-toggle")
        .control(accesskit::Role::Button, toggle_label, &t)
        .aria_expanded(open)
        .flex_1()
        .min_w_0()
        .gap(px(6.))
        .py(px(2.))
        .px(px(4.))
        .ml(px(-4.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |this| this.bg(hover))
        .on_click(move |_, _, cx| {
            cx.default_global::<SectionFolds>()
                .0
                .insert(session_key, toggled_choice(open, toggle_run_id.clone(), default_open, toggle_approvals.clone()));
            cx.refresh_windows();
        })
        .child(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(t.text_muted))
        .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.orange))
        .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(flow.name.clone()));

    if let Some(summary) = summary {
        let mark: Option<AnyElement> = match summary.tone {
            SummaryTone::Done => Some(Icon::new(IconName::Check).size(px(12.)).text_color(t.green).into_any_element()),
            SummaryTone::Running => Some(crate::kit::spinner(11., t.blue).into_any_element()),
            SummaryTone::NeedsYou => Some(dot(t.yellow).size(px(6.)).into_any_element()),
            SummaryTone::Stopped => Some(Icon::new(IconName::TriangleAlert).size(px(11.)).text_color(t.red).into_any_element()),
            SummaryTone::Muted => None,
        };
        let text_color = match summary.tone {
            SummaryTone::NeedsYou | SummaryTone::Stopped => t.text_secondary,
            SummaryTone::Done | SummaryTone::Running | SummaryTone::Muted => t.text_muted,
        };
        toggle = toggle.children(mark).child(div().min_w_0().truncate().text_size(px(11.5)).text_color(text_color).child(summary.text));
    } else {
        toggle = toggle.child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child("flow"));
    }

    let top_row = h_flex().w_full().gap(px(8.)).child(toggle).child(
        h_flex()
            .id("task-open-flow")
            .control(accesskit::Role::Button, if live { "Watch live" } else { "Open flow" }, &t)
            .flex_none()
            .gap(px(5.))
            .py(px(2.))
            .px(px(5.))
            .mr(px(-4.))
            .rounded(px(5.))
            .when(live, |el| el.bg(with_alpha(t.blue, 0x18)))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .when(live, |el| el.child(dot(t.blue).size(px(6.))))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(if live { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(t.blue)
                    .child(if live { "Watch live ↗" } else { "Open flow ↗" }),
            )
            .on_click(move |_, window, cx| match &run_id {
                Some(run) if live => super::runs_view::open_live_run(id.clone(), run.to_string(), Some((*ran).clone()), window, cx),
                Some(run) => super::runs_view::open_run_with(id.clone(), run.to_string(), false, Some((*ran).clone()), window, cx),
                None => super::open_flow(id.clone(), Some((*ran).clone()), window, cx),
            }),
    );

    if !open {
        return Some(
            v_flex()
                .w_full()
                .flex_none()
                .py(px(8.))
                .px(px(14.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(top_row)
                .into_any_element(),
        );
    }

    let chips = h_flex().w_full().flex_wrap().gap(px(4.)).children(step_looks.into_iter().map(|(name, look)| step_chip(&name, look, &t)));
    let head = v_flex().w_full().gap(px(8.)).child(top_row).child(chips);

    let mut body = v_flex()
        .w_full()
        .flex_none()
        .gap(px(14.))
        .pt(px(8.))
        .pb(px(12.))
        .px(px(14.))
        .border_b_1()
        .border_color(t.border_subtle)
        .child(head);
    let mut asking = false;
    for approval in &mine {
        if ask::is_ask(&approval.id) {
            asking = true;
            body = body.children(ask::card(session, approval, window, cx));
        } else if paused::is_pause(&approval.id) || trouble::is_budget(&approval.id) {
            body = body.child(trouble::card(session, approval, window, cx).unwrap_or_else(|| paused::card(session, approval, cx)));
        }
    }
    if mine.is_empty()
        && let Some(record) = &record
    {
        body = body.children(answered(record, &t));
    }
    if (asking || mine.is_empty())
        && let Some(record) = &record
    {
        body = body.children(done_so_far(record, &graph, &t));
    }
    Some(body.into_any_element())
}

/// The pauses of a task on no flow of its own (Flock, or no flow): the same
/// cards over its chat, without the flow's head.
pub fn loose(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let mine: Vec<_> = super::mine(session, cx)
        .into_iter()
        .filter(|approval| paused::is_pause(&approval.id) || trouble::is_budget(&approval.id))
        .collect();
    if mine.is_empty() {
        return None;
    }
    let mut body = v_flex().w_full().flex_none().gap(px(14.)).pt(px(14.)).pb(px(10.)).px(px(14.));
    for approval in &mine {
        body = body.child(trouble::card(session, approval, window, cx).unwrap_or_else(|| paused::card(session, approval, cx)));
    }
    Some(body.into_any_element())
}

fn step_chip(name: &str, look: Chip, t: &Tokens) -> Div {
    let chip = h_flex().gap(px(4.)).py(px(2.)).pl(px(6.)).pr(px(7.)).rounded(px(5.));
    let (bg, mark, text): (Hsla, AnyElement, Hsla) = match look {
        Chip::Done => (t.surface_subtle, Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element(), t.text),
        Chip::Running => (with_alpha(t.blue, 0x1f), crate::kit::spinner(12., t.blue).into_any_element(), t.text),
        Chip::NeedsYou => (with_alpha(t.yellow, 0x29), dot(t.yellow).size(px(6.)).into_any_element(), t.text),
        Chip::Stopped => {
            (with_alpha(t.red, 0x29), Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(), t.text)
        }
        Chip::Ahead => (t.surface_subtle, dot(t.text_faint).size(px(6.)).into_any_element(), t.text_muted),
    };
    chip.bg(bg).child(mark).child(div().text_size(px(11.)).text_color(text).child(name.to_owned()))
}

/// What you last answered in the run, and where it went from there.
fn answered(record: &RunRecord, t: &Tokens) -> Option<AnyElement> {
    let names = record.names();
    let flow = record.flow();
    let now = chrono::Utc::now().timestamp_millis();
    let ago = |at: u64| {
        let mins = (now - record.head.started_at - at as i64).max(0) / 60_000;
        if mins == 0 { "just now".to_owned() } else { format!("{mins} min ago") }
    };
    // A pause that went on: the three lines of sheet 151912's "Resumed".
    let resumed = record.events.iter().rposition(|stamped| matches!(stamped.ev, Ev::Resumed { .. }));
    let last_answer = record.events.iter().rposition(|stamped| matches!(stamped.ev, Ev::Answered { .. }));
    if let Some(at) = resumed
        && last_answer.is_none_or(|answer| answer < at)
    {
        let Ev::Resumed { node, how } = &record.events[at].ev else { return None };
        let paused = record.events[..at].iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::Paused { reason, .. } => Some((stamped.t, reason.clone())),
            _ => None,
        });
        let name = record.name(&names, node);
        let reused: Vec<String> = record
            .steps()
            .into_iter()
            .filter(|step| step.kind == StepKind::Agent && step.mark == Mark::Done && step.node != *node)
            .map(|step| format!("{}'s", step.name))
            .collect();
        let mut lines: Vec<(IconName, String)> = Vec::new();
        if let Some((since, reason)) = paused {
            lines.push((IconName::Pause, format!("Paused {} min: {reason}", (record.events[at].t.saturating_sub(since)) / 60_000)));
        }
        lines.push((IconName::Undo2, how.clone()));
        lines.push((
            IconName::Play,
            match reused.as_slice() {
                [] => format!("Resumed from {name}."),
                done => format!("Resumed from {name}. {} work was reused.", done.join(" and ")),
            },
        ));
        return Some(
            v_flex()
                .w_full()
                .gap(px(8.))
                .child(v_flex().w_full().gap(px(5.)).p(px(10.)).rounded(px(8.)).bg(t.surface_subtle).children(lines.into_iter().map(
                    |(icon, line)| {
                        h_flex()
                            .gap(px(7.))
                            .child(Icon::new(icon).size(px(12.)).text_color(t.text_muted))
                            .child(div().text_size(px(11.5)).text_color(t.text_secondary).child(line))
                    },
                )))
                .child(working_line(record, node, &names, flow.as_ref(), t))
                .into_any_element(),
        );
    }
    let at = last_answer?;
    let Ev::Answered { node, answer, note } = &record.events[at].ev else { return None };
    let t_at = record.events[at].t;
    // The question it answered, for what was approved.
    let asked = record.events[..at].iter().rev().find_map(|stamped| match &stamped.ev {
        Ev::AskedYou { node: asked, shows, .. } if asked == node => Some(shows.clone()),
        _ => None,
    });
    match answer.as_str() {
        "changed" => {
            let target = record.events[at..].iter().find_map(|stamped| match &stamped.ev {
                Ev::Node { node, mark: Mark::Running, .. } => Some(node.clone()),
                _ => None,
            })?;
            let name = record.name(&names, &target);
            Some(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(4.))
                            .py(px(8.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(t.surface_subtle)
                            .child(div().text_size(px(12.)).text_color(t.text).child(format!("You sent it back to {name}")))
                            .children(note.as_ref().map(|note| {
                                h_flex()
                                    .items_start()
                                    .gap(px(6.))
                                    .child(Icon::new(IconName::Undo2).size(px(12.)).text_color(t.text_muted))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(11.5))
                                            .line_height(px(16.))
                                            .text_color(t.text_muted)
                                            .child(format!("“{note}”")),
                                    )
                            })),
                    )
                    .child(working_line(record, &target, &names, flow.as_ref(), t))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(format!("The flow will ask you again when {name} is done.")),
                    )
                    .into_any_element(),
            )
        }
        "stopped" => None,
        // Approved, a choice or a typed answer: recorded, and the next step starts.
        answer => {
            let what = if answer == "approved" {
                asked
                    .and_then(|shows| shows.first().cloned())
                    .map(|shown| match &shown.from {
                        Some(from) => {
                            format!("You approved {}'s {}", record.name(&names, from), super::ask::shown_name(&shown, flow.as_ref()))
                        }
                        None => format!("You approved the {}", super::ask::shown_name(&shown, flow.as_ref())),
                    })
                    .unwrap_or_else(|| "You approved".to_owned())
            } else {
                format!("You answered “{answer}”")
            };
            // The step approving started, while it still works.
            let marks = record.marks();
            let next = record.events[at..]
                .iter()
                .find_map(|stamped| match &stamped.ev {
                    Ev::Node { node, mark: Mark::Running, .. } => Some(node.clone()),
                    _ => None,
                })
                .filter(|next| marks.get(next).is_some_and(|(mark, _)| *mark == Mark::Running));
            Some(
                v_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(7.))
                            .py(px(7.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(with_alpha(t.green, 0x12))
                            .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
                            .child(div().text_size(px(12.)).text_color(t.text).child(what))
                            .child(div().flex_1())
                            .child(div().text_size(px(11.5)).text_color(t.text_muted).child(ago(t_at))),
                    )
                    .children(next.map(|next| working_line(record, &next, &names, flow.as_ref(), t)))
                    .into_any_element(),
            )
        }
    }
}

/// "● Coder ◌ writing crates/dove-re/src/checksum.rs": a step that works now.
fn working_line(
    record: &RunRecord,
    node: &str,
    names: &std::collections::HashMap<String, String>,
    flow: Option<&dove_flow::Flow>,
    t: &Tokens,
) -> Div {
    let doing = record
        .marks()
        .get(node)
        .and_then(|(mark, detail)| (*mark == Mark::Running).then(|| detail.clone()).flatten())
        .unwrap_or_else(|| "working".to_owned());
    h_flex()
        .gap(px(7.))
        .child(dot(node_hue(flow, node, t)).size(px(7.)))
        .child(div().text_size(px(12.)).text_color(t.text).child(record.name(names, node)))
        .child(crate::kit::spinner(12., t.blue))
        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(doing))
}

/// "Done so far": each finished step, what it did and cost.
fn done_so_far(record: &RunRecord, flow: &dove_flow::Flow, t: &Tokens) -> Option<AnyElement> {
    let done: Vec<runs::Step> = record.steps().into_iter().filter(|step| step.mark == Mark::Done && step.kind == StepKind::Agent).collect();
    if done.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Done so far"))
            .children(done.into_iter().map(|step| {
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.green))
                    .child(dot(node_hue(Some(flow), &step.node, t)).size(px(7.)))
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text).child(step.name.clone()))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(t.text_muted)
                            .child(step.note.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().to_owned()),
                    )
                    .child(div().flex_1())
                    .when(step.cost > 0., |this| {
                        this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(runs::money(step.cost)))
                    })
            }))
            .into_any_element(),
    )
}

/// The board card's flow line: "⑂ Reverse a function   step 3 of 6  [Live ↗]".
pub fn card_flow_line(session: &Entity<AgentSession>, cx: &App) -> Option<AnyElement> {
    let flow = session.read(cx).flow()?.clone();
    if !flow.is_custom() {
        return None;
    }
    let t = tokens(cx);
    let graph = flow.flow.clone()?;
    let steps = runs::steps_of(&graph);
    let at = flow.run.as_ref().and_then(|run| {
        // The furthest step that started.
        steps
            .iter()
            .rposition(|node| run.nodes.get(node.as_str()).is_some_and(|node| !matches!(node.state, NodeState::Idle | NodeState::Skipped)))
    });
    let live_run = flow.run.as_ref().filter(|r| super::is_run_live(session.read(cx), r)).map(|r| r.id.to_string());
    let flow_id = dove_flow::FlowId::new(flow.id.to_string());
    let hover = with_alpha(t.blue, 0x26);
    Some(
        h_flex()
            .w_full()
            .gap(px(6.))
            .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.orange))
            .child(div().truncate().text_size(px(12.)).text_color(t.text_secondary).child(flow.name.clone()))
            .child(div().flex_1())
            .children(at.map(|at| {
                div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(format!("step {} of {}", at + 1, steps.len()))
            }))
            .when_some(live_run, |row, run_id| {
                let ran = graph.clone();
                row.child(
                    h_flex()
                        .id(("card-watch-live", session.entity_id().as_u64()))
                        .flex_none()
                        .gap(px(4.))
                        .py(px(1.))
                        .px(px(6.))
                        .rounded(px(5.))
                        .bg(with_alpha(t.blue, 0x18))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            super::runs_view::open_live_run(flow_id.clone(), run_id.clone(), Some((*ran).clone()), window, cx);
                        })
                        .child(dot(t.blue).size(px(5.)))
                        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(t.blue).child("Live ↗")),
                )
            })
            .into_any_element(),
    )
}

/// The board card's section of a flow task that asks you: the question in
/// short with Change and Approve.
pub fn card_ask(session: &Entity<AgentSession>, cx: &mut App) -> Option<AnyElement> {
    let approval = session.read(cx).approvals().find(|approval| ask::is_ask(&approval.id)).cloned()?;
    let spent = session.read(cx).flow().and_then(|flow| flow.run.as_ref()).map_or(0., |run| run.spent_usd);
    ask::board_section(session, &approval, spent, cx)
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_flow::runs::{Outcome, RunHead, Stamped, StartedBy};

    use super::*;

    fn test_record(events: Vec<Stamped>) -> RunRecord {
        RunRecord {
            head: RunHead {
                id: "run-1".into(),
                flow: dove_flow::FlowId::new("flow-1"),
                flow_name: "Demo".into(),
                number: 1,
                asked: "do work".into(),
                by: StartedBy::Task,
                try_run: false,
                session: None,
                started_at: 0,
                flow_file: String::new(),
                again_from: None,
            },
            events,
        }
    }

    #[test]
    fn a_nodes_state_reads_as_its_chip() {
        assert_eq!(chip(Some(&NodeState::Done)), Chip::Done);
        assert_eq!(chip(Some(&NodeState::NeedsYou)), Chip::NeedsYou);
        assert_eq!(chip(Some(&NodeState::Failed("x".into()))), Chip::Stopped);
        assert_eq!(chip(None), Chip::Ahead);
        assert_eq!(chip(Some(&NodeState::Waiting)), Chip::Running);
    }

    #[test]
    fn flow_section_defaults_open_while_active_and_folds_when_finished_cleanly() {
        assert!(default_section_open(false, false, None, false, false), "not started yet");
        assert!(default_section_open(true, true, None, false, false), "running");
        assert!(default_section_open(true, false, Some(&RunOutcome::Failure("boom".into())), false, false), "failed");
        assert!(default_section_open(true, false, Some(&RunOutcome::Stopped), false, false), "stopped");
        assert!(default_section_open(true, false, None, false, true), "replayed with failed chip");
        assert!(default_section_open(true, false, Some(&RunOutcome::Success), true, false), "waiting on approval");
        assert!(!default_section_open(true, false, Some(&RunOutcome::Success), false, false), "finished cleanly");
        assert!(!default_section_open(true, false, None, false, false), "replayed completed run");
    }

    #[test]
    fn replayed_run_uses_record_status_to_distinguish_clean_finish_from_stopped_or_cut_off() {
        let partial = vec![Chip::Done, Chip::Done, Chip::Ahead];

        // Cleanly finished replayed run (no RunFinished on RunView, Ev::End Success in record).
        let succeeded = test_record(vec![Stamped { t: 100, ev: Ev::End { outcome: Outcome::Success, cost: 1.25 } }]);
        let outcome = resolved_outcome(None, Some(&succeeded), false);
        assert_eq!(outcome, Some(RunOutcome::Success));
        assert!(!default_section_open(true, false, outcome.as_ref(), false, false), "cleanly finished replayed run folds");
        assert_eq!(
            collapsed_summary(&partial, true, false, outcome.as_ref(), false, false, 1.25),
            CollapsedSummary { tone: SummaryTone::Done, text: "2 of 3 done · $1.25".into() }
        );

        // Explicitly stopped replayed run with no Chip::Stopped.
        let stopped = test_record(vec![Stamped { t: 100, ev: Ev::End { outcome: Outcome::Stopped, cost: 0.40 } }]);
        let outcome = resolved_outcome(None, Some(&stopped), false);
        assert_eq!(outcome, Some(RunOutcome::Stopped));
        assert!(default_section_open(true, false, outcome.as_ref(), false, false), "stopped replayed run stays open");
        assert_eq!(
            collapsed_summary(&partial, true, false, outcome.as_ref(), false, false, 0.40),
            CollapsedSummary { tone: SummaryTone::Muted, text: "stopped · 2 of 3 · $0.40".into() }
        );

        // Replayed run cut off when Dove closed (no Ev::End in record, no Chip::Stopped).
        let cut_off = test_record(vec![
            Stamped { t: 10, ev: Ev::Node { node: "a".into(), mark: Mark::Done, detail: None } },
            Stamped { t: 20, ev: Ev::Spend { node: Some("b".into()), usd: 0.35 } },
        ]);
        let outcome = resolved_outcome(None, Some(&cut_off), false);
        assert_eq!(outcome, Some(RunOutcome::Stopped));
        assert!(default_section_open(true, false, outcome.as_ref(), false, false), "cut-off replayed run stays open");
        assert_eq!(
            collapsed_summary(&partial, true, false, outcome.as_ref(), false, false, 0.35),
            CollapsedSummary { tone: SummaryTone::Muted, text: "stopped · 2 of 3 · $0.35".into() }
        );

        // Failed replayed run recorded in Ev::End even without a Chip::Stopped chip.
        let failed = test_record(vec![Stamped { t: 100, ev: Ev::End { outcome: Outcome::Failure { why: "boom".into() }, cost: 0.80 } }]);
        let outcome = resolved_outcome(None, Some(&failed), false);
        assert!(matches!(outcome, Some(RunOutcome::Failure(_))));
        assert!(default_section_open(true, false, outcome.as_ref(), false, false), "failed replayed run stays open");
        assert_eq!(
            collapsed_summary(&partial, true, false, outcome.as_ref(), false, false, 0.80),
            CollapsedSummary { tone: SummaryTone::Stopped, text: "failed · 2 of 3 · $0.80".into() }
        );

        // Live runs do not resolve to a terminal outcome from the record.
        assert_eq!(resolved_outcome(None, Some(&cut_off), true), None);
        // Explicit RunView finished outcome takes precedence over the record.
        assert_eq!(resolved_outcome(Some(&RunOutcome::Success), Some(&stopped), false), Some(RunOutcome::Success));
    }

    #[test]
    fn flow_section_toggles_at_will_and_reopens_for_new_approvals_or_new_runs() {
        let none: Vec<Arc<str>> = Vec::new();
        let a1: Vec<Arc<str>> = vec![Arc::from("flow-ask-1")];
        let a2: Vec<Arc<str>> = vec![Arc::from("flow-ask-2")];
        let r1: RunId = Arc::from("run-1");
        let r2: RunId = Arc::from("run-2");

        // Before any run starts: user collapses, then starting run 1 reopens it.
        let collapsed_before_run = toggled_choice(true, None, true, none.clone());
        assert!(!section_is_open(Some(&collapsed_before_run), None, true, &none));
        assert!(section_is_open(Some(&collapsed_before_run), Some(&r1), true, &none));

        // Running: defaults open, user collapses, user reopens.
        assert!(section_is_open(None, Some(&r1), true, &none));
        let collapsed = toggled_choice(true, Some(r1.clone()), true, none.clone());
        assert!(!section_is_open(Some(&collapsed), Some(&r1), true, &none));
        let reopened = toggled_choice(false, Some(r1.clone()), true, none.clone());
        assert!(section_is_open(Some(&reopened), Some(&r1), true, &none));

        // While collapsed, a new approval auto-opens the section.
        assert!(section_is_open(Some(&collapsed), Some(&r1), true, &a1));
        // Once answered, the user's collapse choice holds.
        assert!(!section_is_open(Some(&collapsed), Some(&r1), true, &none));
        // Collapsing while an approval is shown hides that approval until a different one arrives.
        let collapsed_with_ask = toggled_choice(true, Some(r1.clone()), true, a1.clone());
        assert!(!section_is_open(Some(&collapsed_with_ask), Some(&r1), true, &a1));
        assert!(section_is_open(Some(&collapsed_with_ask), Some(&r1), true, &a2));

        // Finishing cleanly resets to the finished default (collapsed), and user can expand it.
        assert!(!section_is_open(Some(&reopened), Some(&r1), false, &none));
        let expanded_done = toggled_choice(false, Some(r1.clone()), false, none.clone());
        assert!(section_is_open(Some(&expanded_done), Some(&r1), false, &none));
        let collapsed_done = toggled_choice(true, Some(r1.clone()), false, none.clone());
        assert!(!section_is_open(Some(&collapsed_done), Some(&r1), false, &none));

        // Starting a new run after a finished run resets to the active default (open).
        assert!(section_is_open(Some(&collapsed_done), Some(&r2), true, &none));

        // Collapsing a failed/stopped run (default_open = true) and starting a new run
        // (also default_open = true) on the same session reopens for the new run.
        let collapsed_failed = toggled_choice(true, Some(r1.clone()), true, none.clone());
        assert!(!section_is_open(Some(&collapsed_failed), Some(&r1), true, &none));
        assert!(section_is_open(Some(&collapsed_failed), Some(&r2), true, &none));
    }

    #[test]
    fn run_cost_uses_record_cost_including_non_done_and_run_level_spend() {
        // Unfinished/interrupted record: sums spend across failed, running, and run-level (None) nodes.
        let interrupted = test_record(vec![
            Stamped { t: 10, ev: Ev::Node { node: "a".into(), mark: Mark::Done, detail: None } },
            Stamped { t: 11, ev: Ev::Spend { node: Some("a".into()), usd: 0.25 } },
            Stamped { t: 20, ev: Ev::Node { node: "b".into(), mark: Mark::Failed, detail: Some("boom".into()) } },
            Stamped { t: 21, ev: Ev::Spend { node: Some("b".into()), usd: 0.40 } },
            Stamped { t: 30, ev: Ev::Node { node: "c".into(), mark: Mark::Running, detail: None } },
            Stamped { t: 31, ev: Ev::Spend { node: Some("c".into()), usd: 0.15 } },
            Stamped { t: 32, ev: Ev::Spend { node: None, usd: 0.05 } },
        ]);
        assert!((run_cost_usd(None, Some(&interrupted)) - 0.85).abs() < 1e-9);

        // Ended record: uses Ev::End total cost directly.
        let ended = test_record(vec![
            Stamped { t: 10, ev: Ev::Spend { node: Some("a".into()), usd: 0.25 } },
            Stamped { t: 20, ev: Ev::End { outcome: Outcome::Stopped, cost: 1.42 } },
        ]);
        assert!((run_cost_usd(None, Some(&ended)) - 1.42).abs() < 1e-9);

        // RunView with zero spend still falls back to record.cost(); non-zero RunView spend wins.
        let mut view = None;
        let now = std::time::Instant::now();
        crate::agents::FlowView::apply(
            &mut view,
            dove_agents::FlowEvent::Node { run: Arc::from("run-1"), node: Arc::from("a"), state: NodeState::Done, detail: None },
            now,
        );
        let replayed = view.as_ref().and_then(|v| v.run.as_ref());
        assert!((run_cost_usd(replayed, Some(&ended)) - 1.42).abs() < 1e-9);

        crate::agents::FlowView::apply(
            &mut view,
            dove_agents::FlowEvent::Spend { run: Arc::from("run-1"), node: Some(Arc::from("a")), node_usd: 2.10, total_usd: 2.10 },
            now,
        );
        let with_spend = view.as_ref().and_then(|v| v.run.as_ref());
        assert!((run_cost_usd(with_spend, Some(&ended)) - 2.10).abs() < 1e-9);
    }

    #[test]
    fn collapsed_summary_reflects_run_state_and_cost() {
        let all_done = vec![Chip::Done; 5];
        assert_eq!(
            collapsed_summary(&all_done, true, false, Some(&RunOutcome::Success), false, false, 1.69),
            CollapsedSummary { tone: SummaryTone::Done, text: "5 of 5 done · $1.69".into() }
        );
        assert_eq!(
            collapsed_summary(&all_done, true, false, Some(&RunOutcome::Success), false, false, 0.),
            CollapsedSummary { tone: SummaryTone::Done, text: "5 of 5 done".into() }
        );

        let mid_run = vec![Chip::Done, Chip::Done, Chip::Running, Chip::Ahead, Chip::Ahead];
        assert_eq!(
            collapsed_summary(&mid_run, true, true, None, false, false, 0.62),
            CollapsedSummary { tone: SummaryTone::Running, text: "2 of 5 · $0.62".into() }
        );
        assert_eq!(
            collapsed_summary(&mid_run, true, true, None, false, true, 0.62),
            CollapsedSummary { tone: SummaryTone::NeedsYou, text: "needs you · 2 of 5".into() }
        );
        assert_eq!(
            collapsed_summary(&mid_run, true, true, None, true, false, 0.62),
            CollapsedSummary { tone: SummaryTone::Stopped, text: "paused · 2 of 5".into() }
        );

        let failed = vec![Chip::Done, Chip::Done, Chip::Done, Chip::Stopped, Chip::Ahead];
        assert_eq!(
            collapsed_summary(&failed, true, false, Some(&RunOutcome::Failure("err".into())), false, false, 0.9),
            CollapsedSummary { tone: SummaryTone::Stopped, text: "failed · 3 of 5 · $0.90".into() }
        );
        assert_eq!(
            collapsed_summary(&mid_run, true, false, Some(&RunOutcome::Stopped), false, false, 0.),
            CollapsedSummary { tone: SummaryTone::Muted, text: "stopped · 2 of 5".into() }
        );

        let not_started = vec![Chip::Ahead; 3];
        assert_eq!(
            collapsed_summary(&not_started, false, false, None, false, false, 0.),
            CollapsedSummary { tone: SummaryTone::Muted, text: "3 steps".into() }
        );
        assert_eq!(
            collapsed_summary(&[Chip::Ahead], false, false, None, false, false, 0.),
            CollapsedSummary { tone: SummaryTone::Muted, text: "1 step".into() }
        );
        assert_eq!(
            collapsed_summary(&[], false, false, None, false, false, 0.),
            CollapsedSummary { tone: SummaryTone::Muted, text: "flow".into() }
        );
    }
}
