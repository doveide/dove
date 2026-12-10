//! A flow task's column (150201, 151255, sheet 150820 "After you send it
//! back" / "Approved", sheet 151912 "Resumed"): over its chat, the flow it
//! runs with Open flow ↗, a chip per step (done, running, waiting on you,
//! stopped), then what needs you (the flow's question, a pause) or what you
//! last answered, and "Done so far".

use std::sync::Arc;

use dove_agents::NodeState;
use dove_flow::runs::{self, Ev, Mark, RunRecord, StepKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ask, node_hue, paused, trouble};
use crate::{
    agents::AgentSession,
    kit::dot,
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

/// The section over a flow task's chat; `None` for a task on the built-in flow.
pub fn section(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let flow = session.read(cx).flow()?.clone();
    if flow.is_builtin() {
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
    let chips = h_flex().w_full().flex_wrap().gap(px(4.)).children(steps.iter().map(|node| {
        let state = run_view.as_ref().and_then(|run| run.nodes.get(node.as_str())).map(|node| &node.state);
        let look = if paused_at.as_deref() == Some(node.as_str()) { Chip::Stopped } else { chip(state) };
        let name = super::find(Some(&*graph), node)
            .map(|node| dove_flow::validate::node_title(node, &graph.swarms))
            .unwrap_or_else(|| node.clone());
        step_chip(&name, look, &t)
    }));
    let id: dove_flow::FlowId = dove_flow::FlowId::new(flow.id.to_string());
    let run_id = run_view.as_ref().map(|run| run.id.clone());
    let ran = graph.clone();
    let head = v_flex()
        .w_full()
        .gap(px(8.))
        .child(
            h_flex()
                .w_full()
                .gap(px(6.))
                .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.orange))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(flow.name.clone()))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child("flow"))
                .child(div().flex_1())
                .child(div().id("task-open-flow").text_size(px(11.5)).text_color(t.blue).cursor_pointer().child("Open flow ↗").on_click(
                    move |_, window, cx| match &run_id {
                        Some(run) => super::runs_view::open_run_with(id.clone(), run.to_string(), false, Some((*ran).clone()), window, cx),
                        None => super::open_flow(id.clone(), Some((*ran).clone()), window, cx),
                    },
                )),
        )
        .child(chips);

    let mine = super::mine(session, cx);
    let mut body = v_flex().w_full().flex_none().gap(px(14.)).pt(px(14.)).pb(px(10.)).px(px(14.)).child(head);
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
        Chip::Done => (t.veil(0x0d), Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element(), t.text),
        Chip::Running => (with_alpha(t.blue, 0x1f), crate::kit::spinner(12., t.blue).into_any_element(), t.text),
        Chip::NeedsYou => (with_alpha(t.yellow, 0x29), dot(t.yellow).size(px(6.)).into_any_element(), t.text),
        Chip::Stopped => {
            (with_alpha(t.red, 0x29), Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(), t.text)
        }
        Chip::Ahead => (t.veil(0x0d), dot(t.text_faint).size(px(6.)).into_any_element(), t.text_muted),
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
                .child(v_flex().w_full().gap(px(5.)).p(px(10.)).rounded(px(8.)).bg(t.veil(0x08)).children(lines.into_iter().map(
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
                            .bg(t.veil(0x08))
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

/// The board card's flow line: "⑂ Reverse a function   step 3 of 6".
pub fn card_flow_line(session: &Entity<AgentSession>, cx: &App) -> Option<AnyElement> {
    let flow = session.read(cx).flow()?;
    if flow.is_builtin() {
        return None;
    }
    let t = tokens(cx);
    let graph = flow.flow.as_ref()?;
    let steps = runs::steps_of(graph);
    let at = flow.run.as_ref().and_then(|run| {
        // The furthest step that started.
        steps
            .iter()
            .rposition(|node| run.nodes.get(node.as_str()).is_some_and(|node| !matches!(node.state, NodeState::Idle | NodeState::Skipped)))
    });
    Some(
        h_flex()
            .w_full()
            .gap(px(6.))
            .child(Icon::new(IconName::GitFork).size(px(13.)).text_color(t.orange))
            .child(div().text_size(px(12.)).text_color(t.text_secondary).child(flow.name.clone()))
            .child(div().flex_1())
            .children(at.map(|at| div().text_size(px(11.5)).text_color(t.text_muted).child(format!("step {} of {}", at + 1, steps.len()))))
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

    use super::*;

    #[test]
    fn a_nodes_state_reads_as_its_chip() {
        assert_eq!(chip(Some(&NodeState::Done)), Chip::Done);
        assert_eq!(chip(Some(&NodeState::NeedsYou)), Chip::NeedsYou);
        assert_eq!(chip(Some(&NodeState::Failed("x".into()))), Chip::Stopped);
        assert_eq!(chip(None), Chip::Ahead);
        assert_eq!(chip(Some(&NodeState::Waiting)), Chip::Running);
    }
}
