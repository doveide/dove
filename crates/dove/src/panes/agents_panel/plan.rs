//! The Plan card ("Dove IDE · Code view" › `plan card`) and its pinned
//! summary ("Code view · scrolled up, plan pinned"): "Plan  2 of 4 done ·
//! 6m · $0.41" over a progress line, one row per step (the lead's own
//! with a check, an agent's with its role's mark, what it is on, and how
//! it stands: "4 lines to keep", "● needs you", "after Worker", "done ·
//! +18 −2"), an agent's request inside its row ("wants to run" the
//! command, Deny / Always allow / Allow), and the footer: Pause all, Edit
//! plan, Open in Agents ↗ (See changes ↗ in the Agents tab).
//!
//! Hovering a step shows ⋯: everything you can do to one agent's step
//! ("Agents panel · interactions" › Plan row ⋯). Clicking an agent's step
//! opens its own chat.

mod team;

use std::sync::Arc;

use dove_agents::{Approval, PlanStatus, Status, Subagent, ToolKind, ToolStatus};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::task_view::{Host, TaskView};
use crate::{
    agents::AgentSession,
    kit::{Btn, Control as _, Menu, MenuItem, Role, role_icon},
    tasks::{self, Answer, PlanRow},
    theme::{Tokens, with_alpha},
};

/// How a step stands, as its row's right end says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// Nothing to say (a step not started).
    Quiet,
    Done,
    /// "4 lines to keep".
    ToKeep(usize),
    /// "done · +18 −2".
    DoneChanged(usize, usize),
    NeedsYou,
    /// "reviewing", "testing", "working".
    Working(&'static str),
    /// "after Worker".
    After(Role),
    Failed,
    Paused,
    /// Stopped by the user (`StopWorker` or task cancel).
    Stopped,
    /// Cut off when dove closed, waiting for Resume.
    Interrupted,
    /// Isolated worker change kept for review (`clean: true`) or merge
    /// conflict (`clean: false`), waiting for Review / Merge / Discard.
    Held {
        clean: bool,
    },
}

impl Standing {
    pub fn label(&self) -> String {
        match self {
            Standing::Quiet => String::new(),
            Standing::Done => "done".into(),
            Standing::ToKeep(1) => "1 line to keep".into(),
            Standing::ToKeep(lines) => format!("{lines} lines to keep"),
            Standing::DoneChanged(added, removed) => format!("done · +{added} −{removed}"),
            Standing::NeedsYou => "needs you".into(),
            Standing::Working(verb) => (*verb).into(),
            Standing::After(role) => format!("after {}", role.label()),
            Standing::Failed => "failed".into(),
            Standing::Paused => "paused".into(),
            Standing::Stopped => "stopped".into(),
            Standing::Interrupted => "interrupted".into(),
            Standing::Held { clean: true } => "held for review".into(),
            Standing::Held { clean: false } => "merge conflict".into(),
        }
    }
}

/// What an agent is doing, in one word.
fn verb(role: Role) -> &'static str {
    match role {
        Role::Worker => "working",
        Role::Reviewer => "reviewing",
        Role::Tester => "testing",
        Role::Ai => "answering",
    }
}

/// A step's name for screen readers: "Step 5: Parser, write src/parse.rs
/// only, done" (`who`: the agent or role on it; `standing`: how it stands).
fn step_name(ix: usize, who: Option<&str>, text: &str, standing: &str) -> String {
    let text = text.trim().trim_end_matches(['.', ',', ';']);
    let parts: Vec<&str> = [who.unwrap_or_default(), text, standing].into_iter().filter(|part| !part.is_empty()).collect();
    format!("Step {}: {}", ix + 1, parts.join(", "))
}

/// How agent `agent`'s step stands: it waits on you, has a held isolated
/// change awaiting review or conflicting, has lines you haven't kept, is
/// paused (`held`), works, is done (with what it changed), or waits for
/// another.
#[allow(clippy::too_many_arguments)] // Pure step-standing classifier taking the agent's status signals directly.
pub(super) fn standing(
    agent: &Subagent,
    agents: &[Subagent],
    needs_you: bool,
    held: bool,
    held_merge: Option<bool>,
    to_keep: usize,
    changed: (usize, usize),
    waits_on: Option<Role>,
) -> Standing {
    if needs_you {
        return Standing::NeedsYou;
    }
    if let Some(clean) = held_merge
        && !crate::agents::is_running(&agent.status)
    {
        return Standing::Held { clean };
    }
    if to_keep > 0 {
        return Standing::ToKeep(to_keep);
    }
    match &agent.status {
        Status::Working | Status::NeedsYou | Status::Starting if held => Standing::Paused,
        Status::Working | Status::NeedsYou => Standing::Working(verb(tasks::agent_role(agent))),
        Status::Done | Status::Exited if changed != (0, 0) => Standing::DoneChanged(changed.0, changed.1),
        Status::Done | Status::Exited => Standing::Done,
        Status::Idle => Standing::Stopped,
        Status::Failed(_) if tasks::aborted(&agent.status) => Standing::Stopped,
        Status::Failed(_) => Standing::Failed,
        Status::Interrupted => Standing::Interrupted,
        Status::Starting => match waits_on {
            Some(role) => Standing::After(role),
            None if agents.iter().any(|other| other.id != agent.id && matches!(other.status, Status::Working | Status::NeedsYou)) => {
                Standing::After(
                    agents
                        .iter()
                        .find(|other| other.id != agent.id && matches!(other.status, Status::Working | Status::NeedsYou))
                        .map(tasks::agent_role)
                        .unwrap_or(Role::Worker),
                )
            }
            None => Standing::Quiet,
        },
    }
}

/// The approval of `approvals` an agent asked for, by its name.
pub(super) fn approval_of<'a>(approvals: impl Iterator<Item = &'a Approval>, agent: &Subagent) -> Option<&'a Approval> {
    approvals.into_iter().find(|approval| {
        tasks::request_parts(&approval.title, approval.detail.as_deref()).agent.is_some_and(|name| name == agent.name || name == *agent.id)
    })
}

/// One step as drawn.
struct StepView {
    row: PlanRow,
    role: Option<Role>,
    agent: Option<Arc<str>>,
    standing: Standing,
    request: Option<Approval>,
    /// "ran cargo test · 12 passed": what it last ran, while it works.
    ran: Option<String>,
    added: usize,
    removed: usize,
    /// The step is over: the lead's marked done, or its agent finished
    /// (with lines still to keep, it counts as done all the same).
    finished: bool,
}

impl StepView {
    /// Who is on the step: its agent by the name its lead gave it
    /// ("Parser"), else the role that takes it ("Tester").
    fn who(&self) -> Option<SharedString> {
        match (&self.agent, self.role) {
            (Some(agent), _) => Some(SharedString::from(agent.to_string())),
            (None, Some(role)) => Some(SharedString::new_static(role.label())),
            (None, None) => None,
        }
    }
}

impl TaskView {
    /// The plan's steps as drawn, with how each stands.
    fn plan_steps(&self, cx: &mut App) -> Vec<StepView> {
        let set = tasks::change_set(&self.session, cx);
        let session = self.session.read(cx);
        let agents = session.subagents();
        let rows = tasks::plan_rows(session.items(), agents);
        let set = set.read(cx);
        let keeping = agents.iter().find(|agent| tasks::lines_to_keep(set, &agent.id) > 0).map(tasks::agent_role);
        let paused = tasks::paused(&self.session, cx);
        // Whom a step not started yet waits for: one rule for the plan card
        // and the tasks list.
        let waits: Vec<Option<Role>> = rows
            .iter()
            .map(|row| {
                let role = row.role.or_else(|| row.agent.and_then(|ix| agents.get(ix)).map(tasks::agent_role))?;
                tasks::waits_for(&rows, agents, role, keeping)
            })
            .collect();
        rows.into_iter()
            .zip(waits)
            .map(|(row, waits_on)| {
                let Some(agent) = row.agent.and_then(|ix| agents.get(ix)) else {
                    // A role's step whose agent the lead starts later
                    // ("Tester: cover 0 ms").
                    let standing = match (row.status, row.role) {
                        (PlanStatus::Done, _) => Standing::Done,
                        (PlanStatus::Pending, Some(_)) => waits_on.map_or(Standing::Quiet, Standing::After),
                        _ => Standing::Quiet,
                    };
                    let role = row.role;
                    let finished = row.status == PlanStatus::Done;
                    return StepView { row, role, agent: None, standing, request: None, ran: None, added: 0, removed: 0, finished };
                };
                let request = approval_of(session.approvals(), agent).cloned();
                let to_keep = tasks::lines_to_keep(set, &agent.id);
                let held_merge = session.held_merge(&agent.id).or_else(|| session.held_merge(&agent.name));
                let (mut added, mut removed) = agent_changes(session, agent, cx);
                if (added, removed) == (0, 0)
                    && let Some(merge) = held_merge
                {
                    added = merge.added;
                    removed = merge.removed;
                }
                let held = paused.holds(&agent.name);
                let standing = standing(
                    agent,
                    agents,
                    request.is_some(),
                    held,
                    held_merge.map(|merge| merge.clean),
                    to_keep,
                    (added, removed),
                    waits_on,
                );
                let ran = matches!(agent.status, Status::Working)
                    .then(|| session.worker_session(&agent.name).and_then(|worker| last_ran(worker.read(cx))))
                    .flatten();
                let finished = row.status == PlanStatus::Done || matches!(agent.status, Status::Done | Status::Exited);
                StepView {
                    row,
                    role: Some(tasks::agent_role(agent)),
                    agent: Some(agent.id.clone()),
                    standing,
                    request,
                    ran,
                    added,
                    removed,
                    finished,
                }
            })
            .collect()
    }

    /// The Plan card; once the lead started agents, the team it started
    /// ([`team`]).
    pub(super) fn render_plan(&mut self, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let steps = self.plan_steps(cx);
        if !self.session.read(cx).subagents().is_empty() {
            return self.render_team(steps, t, window, cx);
        }
        let session = self.session.read(cx);
        let done = steps.iter().filter(|step| step.finished).count();
        let total = steps.len().max(1);
        let spent = tasks::spent(session.elapsed(), crate::spending::task_cost(session));
        let paused = matches!(session.status(), Status::Interrupted) || !tasks::paused(&self.session, cx).is_empty();
        // "6m · $0.41": a click shows what it cost by agent and model, in a
        // card hanging under the head.
        let (cost, cost_card) = crate::spending::popover::task_cost_chip(&self.session, spent, t, window, cx);
        let header = h_flex()
            .relative()
            .w_full()
            .gap(px(8.))
            .py(px(9.))
            .px(px(10.))
            .child(Icon::new(IconName::ListChecks).size(px(15.)).text_color(t.text_secondary))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Plan"))
            .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(format!("{done} of {} done", steps.len()))))
            .child(div().flex_1())
            .child(cost)
            .children(cost_card);
        let progress = progress_bar(done as f32 / total as f32, t);
        let count = steps.len();
        let keyboard = window.last_input_was_keyboard();
        let rows: Vec<AnyElement> =
            steps.into_iter().enumerate().map(|(ix, step)| self.render_step(ix, count, step, keyboard, t, cx)).collect();
        let link = match self.host {
            Host::CodePanel => "Open in Agents ↗",
            Host::AgentsTab => "See changes ↗",
        };
        let hover = t.text;
        let footer = h_flex()
            .w_full()
            .gap(px(14.))
            .pt(px(8.))
            .px(px(10.))
            .pb(px(9.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .id("plan-pause")
                    .control(accesskit::Role::Button, if paused { "Resume all" } else { "Pause all" }, t)
                    .gap(px(5.))
                    .cursor_pointer()
                    .text_color(t.text_secondary)
                    .hover(move |this| this.text_color(hover))
                    .child(Icon::new(if paused { IconName::Play } else { IconName::Pause }).size(px(14.)))
                    .child(div().text_size(px(12.)).child(if paused { "Resume all" } else { "Pause all" }))
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            if paused { this.resume_all(window, cx) } else { this.pause_all(cx) }
                        },
                    )),
            )
            .child(
                div()
                    .id("plan-edit")
                    .control(accesskit::Role::Button, "Edit plan", t)
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .hover(move |this| this.text_color(hover))
                    .child("Edit plan")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.edit_plan(window, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("plan-open")
                    .control(accesskit::Role::Link, link.trim_end_matches(" ↗"), t)
                    .text_size(px(12.))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .child(link)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.plan_link(window, cx))),
            );
        v_flex()
            .w_full()
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_subtle)
            .overflow_hidden()
            .child(header)
            .child(progress)
            .children(rows)
            .child(footer)
            .into_any_element()
    }

    /// One step's row.
    fn render_step(&mut self, ix: usize, count: usize, step: StepView, keyboard: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let needs_you = step.standing == Standing::NeedsYou;
        let hovered = self.step_hovered == Some(ix);
        let menu_open = self.step_menu == Some(ix);
        let icon = match step.role {
            Some(role) => role_icon(role, if role == Role::Worker { 13. } else { 15. }, t).into_any_element(),
            None => match step.row.status {
                PlanStatus::Done => Icon::new(IconName::Check).size(px(14.)).text_color(t.green).into_any_element(),
                PlanStatus::InProgress => gpui_kit::component::spinner::Spinner::new().xsmall().color(t.text_secondary).into_any_element(),
                PlanStatus::Pending => Icon::new(IconName::Circle).size(px(14.)).text_color(t.text_faint).into_any_element(),
            },
        };
        // An agent's step goes by the name its lead gave it ("Parser"),
        // its mark saying its role; a role's step not started by the role.
        let who = step.who();
        let (title, title_color) = match &who {
            Some(who) => (who.clone(), t.text),
            None => {
                (SharedString::from(step.row.text.clone()), if step.row.status == PlanStatus::Done { t.text_secondary } else { t.text })
            }
        };
        let label = step.standing.label();
        let name = step_name(ix, who.as_deref(), &step.row.text, &label);
        let status = match &step.standing {
            Standing::NeedsYou => h_flex()
                .flex_none()
                .gap(px(7.))
                .child(div().size(px(6.)).rounded_full().bg(t.yellow))
                .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.yellow).child("needs you"))
                .into_any_element(),
            standing => div()
                .flex_none()
                .text_size(px(12.))
                .text_color(match standing {
                    Standing::ToKeep(_) | Standing::DoneChanged(..) | Standing::Working(_) => t.text_secondary,
                    Standing::Held { clean: true } => t.yellow,
                    Standing::Held { clean: false } | Standing::Failed => t.red,
                    _ => t.text_muted,
                })
                .child(SharedString::from(label))
                .into_any_element(),
        };
        // Hovered, the ⋯ follows the status, so neither covers the other
        // (the design's 33355 drew it over the status's end, where "working"
        // showed through it). Its negative margin keeps the line's height.
        let status = if hovered || menu_open {
            let more_bounds = self.step_more_bounds.clone();
            let more = div()
                .id(("plan-step-more", ix))
                .control(accesskit::Role::Button, format!("More for step {}", ix + 1), t)
                .relative()
                .flex_none()
                .my(px(-3.))
                .py(px(3.))
                .px(px(6.))
                .rounded(px(6.))
                .bg(t.surface_active)
                .cursor_pointer()
                .child(Icon::new(IconName::Ellipsis).size(px(15.)).text_color(t.text_secondary))
                .child(canvas(move |bounds, _, _| more_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_step_menu(ix, window, cx);
                }));
            h_flex().flex_none().gap(px(6.)).child(status).child(more).into_any_element()
        } else {
            status
        };
        let line1 = h_flex()
            .w_full()
            .gap(px(7.))
            .child(icon)
            .child(div().min_w_0().truncate().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(title_color).child(title))
            .child(div().flex_1())
            .child(status);
        let line2 = step.role.map(|_| {
            div().w_full().pl(px(21.)).text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(step.row.text.clone()))
        });
        let ran = step.ran.clone().map(|ran| {
            h_flex()
                .w_full()
                .gap(px(6.))
                .pl(px(21.))
                .pt(px(2.))
                .child(Icon::new(IconName::Check).size(px(14.)).text_color(t.text_muted))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(ran)))
        });
        let request = step.request.clone().map(|approval| self.render_request(&approval, false, keyboard, t, cx));
        // A step with a third row (what it ran, its request) spaces its rows
        // wider: gap 6 and 10 below (4315's and 7996's Reviewer).
        let roomy = needs_you || ran.is_some() || request.is_some();
        let agent = step.agent.clone();
        let row_hover = t.surface_subtle;
        let row = v_flex()
            .id(("plan-step", ix))
            .map(|this| {
                if agent.is_some() {
                    this.control(accesskit::Role::Button, name, t)
                } else {
                    this.role(accesskit::Role::ListItem).aria_label(name)
                }
            })
            .w_full()
            .gap(px(if roomy { 6. } else { 3. }))
            .pt(px(8.))
            .px(px(10.))
            .pb(px(if roomy { 10. } else { 8. }))
            .when(needs_you, |this| this.bg(with_alpha(t.yellow, 0x08)))
            .when(agent.is_some(), |this| this.cursor_pointer())
            .child(line1)
            .children(line2)
            .children(ran)
            .children(request.map(|request| div().w_full().pl(px(21.)).pt(px(2.)).child(request)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let now = if *hovered {
                    Some(ix)
                } else if this.step_hovered == Some(ix) {
                    None
                } else {
                    this.step_hovered
                };
                if this.step_hovered != now {
                    this.step_hovered = now;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if let Some(agent) = agent.clone() {
                    this.open_agent(Some(agent), window, cx);
                }
            }));
        // The hovered step is lit inside the card's padding, rounded.
        div()
            .w_full()
            .when(hovered && !needs_you, |this| this.px(px(0.)))
            .child(row.when(hovered && !needs_you, move |this| this.bg(row_hover).rounded(px(6.))))
            .when(ix + 1 == count, |this| this)
            .into_any_element()
    }

    /// An agent's request: "wants to run", the command, and Deny / Always
    /// allow / Allow. `standalone` frames a request no plan step holds
    /// (the lead's own, a question).
    /// `keyboard`: the window's last input was the keyboard (a card shows
    /// the keys that answer it).
    pub(super) fn render_request(
        &self,
        approval: &Approval,
        standalone: bool,
        keyboard: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A flow's question or a pause: the task's flow section draws it (flow_runs).
        if crate::flow_runs::is_mine(approval) {
            return div().into_any_element();
        }
        // A call asking permission: its own card (sheet 149755).
        let at = crate::approvals::At::Panel { standalone, keyboard };
        if let Some(card) = crate::approvals::card(&self.session, approval, at, cx) {
            return card;
        }
        // An `ask` question: its own card (cell 200065), with a field for a
        // written answer.
        if let Some(card) = crate::approvals::ask_card(&self.session, approval, cx) {
            return card;
        }
        // A guard's pause: its own card.
        if approval.options.iter().any(|option| option.id.as_ref() == dove_agents::GUARD_CHANGE) {
            return self.render_guard_pause(approval, t, cx);
        }
        let parts = tasks::request_parts(&approval.title, approval.detail.as_deref());
        let id = approval.id.clone();
        let session = self.session.clone();
        let respond = move |answer: Answer| {
            let (session, id) = (session.clone(), id.clone());
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                tasks::answer(&session, &id, answer, cx);
            }
        };
        let who = if standalone {
            match parts.agent.as_deref().and_then(|name| tasks::find_agent(self.session.read(cx).subagents(), name)) {
                Some(agent) => format!("{} {}", agent.name, parts.verb),
                None => format!("AI {}", parts.verb),
            }
        } else {
            parts.verb.to_string()
        };
        let what = match &parts.subject {
            Some(subject) if parts.command.is_none() => format!("{who} {subject}"),
            _ => who,
        };
        let simple = approval.options.iter().all(|option| {
            matches!(
                option.kind,
                dove_agents::ApprovalKind::AllowOnce
                    | dove_agents::ApprovalKind::AllowAlways
                    | dove_agents::ApprovalKind::RejectOnce
                    | dove_agents::ApprovalKind::RejectAlways
            )
        });
        let answers: AnyElement = if simple {
            let always = tasks::option_for(approval, Answer::AlwaysAllow)
                .filter(|option| Some(option) != tasks::option_for(approval, Answer::Allow).as_ref());
            // The runtime's own words for its grant: what it allows.
            let always_label = approval
                .options
                .iter()
                .find(|option| Some(&option.id) == always.as_ref())
                .map_or_else(|| "Always allow".to_owned(), |option| option.label.clone());
            let hover = t.text;
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(Btn::new(SharedString::from(format!("deny-{}", approval.id)), "Deny").tall().on_click(respond(Answer::Deny)))
                .child(div().flex_1())
                .when(always.is_some(), |this| {
                    this.child(
                        div()
                            .id(SharedString::from(format!("always-{}", approval.id)))
                            .control(accesskit::Role::Button, always_label.clone(), t)
                            .text_size(px(12.))
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(move |this| this.text_color(hover))
                            .child(always_label)
                            .on_click(respond(Answer::AlwaysAllow)),
                    )
                })
                .child(
                    Btn::new(SharedString::from(format!("allow-{}", approval.id)), "Allow")
                        .primary()
                        .tall()
                        .on_click(respond(Answer::Allow)),
                )
                .into_any_element()
        } else {
            // A question: its own choices.
            let session = self.session.clone();
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(6.))
                .children(approval.options.iter().filter(|option| option.kind != dove_agents::ApprovalKind::Typed).enumerate().map(
                    |(ix, option)| {
                        let (session, id, choice) = (session.clone(), approval.id.clone(), option.id.clone());
                        let button =
                            Btn::new(SharedString::from(format!("choice-{}-{ix}", approval.id)), SharedString::from(option.label.clone()));
                        let button = if ix == 0 { button.primary() } else { button };
                        button.on_click(move |_, _, cx| session.update(cx, |session, cx| session.respond(id.clone(), choice.clone(), cx)))
                    },
                ))
                .into_any_element()
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .pt(px(8.))
            .px(px(10.))
            .pb(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(t.yellow, 0x12))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x4d))
            .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(SharedString::from(what)))
            .children(parts.command.map(|command| {
                div()
                    .w_full()
                    .py(px(6.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.shade(0x4d))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.5))
                    .line_height(px(15.))
                    .text_color(t.text)
                    .child(SharedString::from(command))
            }))
            .when(!simple && approval.detail.is_some() && standalone, |this| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.text_muted)
                        .child(SharedString::from(approval.detail.clone().unwrap_or_default())),
                )
            })
            .child(answers)
            .into_any_element()
    }

    /// A guard's pause (cell 199977 "A guard steps in"): "Guard · tests
    /// before push" with whom it paused at the right, why it paused (the
    /// reason the board's card says too), and Stop, then Change approach
    /// and Continue.
    fn render_guard_pause(&self, approval: &Approval, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        if approval.expires_at.is_some() {
            self.redraw_in(std::time::Duration::from_secs(1), cx);
        }
        let session = self.session.read(cx);
        let firing = session.guard_pause(&approval.id);
        let what = firing
            .map(|firing| firing.name.clone())
            .or_else(|| crate::approvals::guard_pause(&approval.title).map(str::to_owned))
            .unwrap_or_else(|| approval.title.to_string());
        let why = firing.map(crate::panes::agent::guard_reason).filter(|why| !why.is_empty()).or_else(|| approval.detail.clone());
        let agent = tasks::request_parts(&approval.title, None)
            .agent
            .and_then(|name| tasks::find_agent(session.subagents(), &name).map(|agent| agent.name.clone()));
        let countdown = crate::panes::agent::guard_countdown_label(approval.expires_at, crate::panes::agent::guard_now_ms());
        let corner = guard_pause_corner(agent.as_deref(), countdown.as_deref());
        let corner_color = if countdown.is_some() { t.yellow } else { t.text_muted };
        let call = firing
            .and_then(|f| f.tool.as_ref().or_else(|| f.dropped.as_ref().and_then(|d| d.items.first())))
            .or(approval.tool.as_ref())
            .and_then(|tool_id| {
                session.items().iter().find_map(|item| match item {
                    dove_agents::Item::Tool(call) if &call.id == tool_id => Some(call),
                    _ => None,
                })
            });
        let details = firing
            .map(|f| crate::panes::agent::guard_details(f, call))
            .filter(|d| !d.is_empty())
            .or_else(|| crate::panes::agent::guard_fallback_details(approval.detail.as_deref(), why.as_deref()));
        let details_open = details.is_some() && self.open_guard_pauses.contains(&approval.id);
        let toggle_id = approval.id.clone();
        let hover_bg = t.surface_hover;
        let summary_row = if details.is_some() {
            let toggle_label = if details_open { "Hide details" } else { "Details" };
            let chev_id = SharedString::from(format!("guard-pause-chev-{}", approval.id));
            Some(
                h_flex()
                    .id(SharedString::from(format!("guard-pause-details-toggle-{}", approval.id)))
                    .relative()
                    .control(accesskit::Role::Button, format!("{toggle_label} for guard {what}"), t)
                    .aria_expanded(details_open)
                    .w_full()
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(move |this| this.bg(hover_bg))
                    .child(crate::panes::agent::guard_probe(format!("pause-details-{}", approval.id)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(t.text_secondary)
                            .child(SharedString::from(why.unwrap_or_default())),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap(px(4.))
                            .items_center()
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .child(div().text_size(px(11.)).text_color(t.text_muted).child(toggle_label))
                            .child(crate::motion::chevron(chev_id, details_open, 12., t.text_muted)),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.open_guard_pauses.remove(&toggle_id) {
                            this.open_guard_pauses.insert(toggle_id.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            )
        } else {
            why.map(|why| {
                div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(SharedString::from(why)).into_any_element()
            })
        };
        let details_panel = details.filter(|_| details_open).map(|details| crate::panes::agent::render_guard_details(&details, t));
        let button = |option: &str, label: &'static str, primary: bool| {
            approval.options.iter().any(|known| known.id.as_ref() == option).then(|| {
                let (session, id, option): (Entity<AgentSession>, Arc<str>, Arc<str>) =
                    (self.session.clone(), approval.id.clone(), option.into());
                let button = Btn::new(SharedString::from(format!("guard-{option}-{id}")), label);
                let button = if primary { button.primary() } else { button };
                button.on_click(move |_, _, cx| session.update(cx, |session, cx| session.respond(id.clone(), option.clone(), cx)))
            })
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(with_alpha(t.yellow, 0x0f))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x59))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(Icon::new(IconName::ShieldQuestionMark).size(px(15.)).text_color(t.yellow))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .line_height(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(SharedString::from(format!("Guard · {what}"))),
                    )
                    .child(div().flex_1())
                    .child(div().flex_none().text_size(px(11.)).text_color(corner_color).child(SharedString::from(corner))),
            )
            .children(summary_row)
            .children(details_panel)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .children(button(dove_agents::GUARD_STOP, "Stop", false))
                    .child(div().flex_1())
                    .children(button(dove_agents::GUARD_CHANGE, "Change approach", false))
                    .children(button(dove_agents::GUARD_CONTINUE, "Continue", true)),
            )
            .into_any_element()
    }

    /// The plan pinned under the header while its card is scrolled away:
    /// "☰ Plan 2 of 4 | ● Reviewer needs you   Show ⌄".
    pub(super) fn render_pinned_plan(&mut self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let steps = self.plan_steps(cx);
        // As the card counts them: a Worker done with lines to keep is done.
        let done = steps.iter().filter(|step| step.finished).count();
        let total = steps.len();
        let needs = steps.iter().find(|step| step.standing == Standing::NeedsYou);
        let held_step = steps.iter().find(|step| matches!(step.standing, Standing::Held { .. }));
        let working = steps.iter().find(|step| matches!(step.standing, Standing::Working(_)));
        let state: AnyElement =
            match (needs, working, held_step) {
                (Some(step), _, _) => h_flex()
                    .min_w_0()
                    .gap(px(7.))
                    .child(div().flex_none().size(px(6.)).rounded_full().bg(t.yellow))
                    .child(div().min_w_0().truncate().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.yellow).child(
                        SharedString::from(format!("{} needs you", step.who().unwrap_or(SharedString::new_static(Role::Worker.label())))),
                    ))
                    .into_any_element(),
                (None, Some(step), _) => {
                    let role = step.role.unwrap_or(Role::Worker);
                    let activity = step
                        .agent
                        .as_deref()
                        .and_then(|agent| tasks::find_agent(self.session.read(cx).subagents(), agent))
                        .and_then(|agent| agent.activity.clone())
                        .map(|activity| tasks::short_activity(&activity))
                        .unwrap_or_else(|| verb(role).to_string());
                    h_flex()
                        .min_w_0()
                        .gap(px(7.))
                        .child(role_icon(role, 13., t))
                        .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(SharedString::from(
                            format!("{} {activity}", step.who().unwrap_or(SharedString::new_static(role.label()))),
                        )))
                        .into_any_element()
                }
                (None, None, Some(step)) => {
                    let clean = matches!(step.standing, Standing::Held { clean: true });
                    let hue = if clean { t.yellow } else { t.red };
                    let who = step.who().unwrap_or(SharedString::new_static(Role::Worker.label()));
                    let text = if clean { format!("{who} ready for review") } else { format!("{who} has a merge conflict") };
                    h_flex()
                        .min_w_0()
                        .gap(px(7.))
                        .child(div().flex_none().size(px(6.)).rounded_full().bg(hue))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(hue)
                                .child(SharedString::from(text)),
                        )
                        .into_any_element()
                }
                (None, None, None) => div().into_any_element(),
            };
        let hover = t.surface_hover;
        v_flex()
            .w_full()
            .flex_none()
            .bg(t.raised_bg)
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(7.))
                    .pt(px(8.))
                    .pr(px(10.))
                    .pb(px(7.))
                    .pl(px(12.))
                    .child(Icon::new(IconName::ListChecks).size(px(15.)).text_color(t.text_secondary))
                    .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Plan"))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child(SharedString::from(format!("{done} of {total}"))),
                    )
                    .child(div().flex_none().w(px(1.)).h(px(12.)).bg(t.surface_active))
                    .child(div().flex_1().min_w_0().child(state))
                    .child(
                        h_flex()
                            .id("pinned-plan-show")
                            .control(accesskit::Role::Button, "Show the plan", t)
                            .flex_none()
                            .gap(px(4.))
                            .py(px(2.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(t.surface_subtle)
                            .cursor_pointer()
                            .hover(move |this| this.bg(hover))
                            .child(div().text_size(px(11.5)).text_color(t.text).child("Show"))
                            .child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_secondary))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_plan(cx))),
                    ),
            )
            .child(progress_bar(if total == 0 { 0. } else { done as f32 / total as f32 }, t))
            .into_any_element()
    }

    /// The menu of step `ix`'s ⋯.
    fn open_step_menu(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let steps = self.plan_steps(cx);
        let count = steps.len();
        let Some(step) = steps.into_iter().nth(ix) else { return };
        let session = self.session.clone();
        let role = step.role.unwrap_or(Role::Ai);
        let label = step.who().map_or_else(|| tasks::LEAD_NAME.to_string(), |who| who.to_string());
        let mut items = vec![MenuItem::role_header(role, label.clone(), Some(format!("step {} of {count}", ix + 1).into()))];
        let text = step.row.text.clone();
        if let Some(agent) = step.agent.clone() {
            let weak = cx.weak_entity();
            let open = agent.clone();
            items.push(MenuItem::new(format!("Open {label}'s chat")).icon(IconName::ExternalLink).on_select({
                let weak = weak.clone();
                move |window, cx| {
                    weak.update(cx, |this, cx| this.open_agent(Some(open.clone()), window, cx)).ok();
                }
            }));
            let changes = agent.clone();
            let review = session.clone();
            let held_merge = session.read(cx).held_merge(&agent).cloned();
            let has_changes = step.added + step.removed > 0 || held_merge.is_some();
            items.push(
                MenuItem::new("Show its changes")
                    .icon(IconName::Columns2)
                    .detail(format!("+{} −{}", step.added, step.removed))
                    .disabled(!has_changes)
                    .on_select(move |window, cx| match &held_merge {
                        Some(held) => super::held::open_held_review(&review, held, window, cx),
                        None => crate::pages::changes::review_task(review.clone(), Some(changes.clone()), window, cx),
                    }),
            );
            items.push(MenuItem::separator());
            let paused = matches!(step.standing, Standing::Paused | Standing::Interrupted);
            let pause = (session.clone(), agent.clone());
            items.push(
                MenuItem::new(if paused { format!("Resume {label}") } else { format!("Pause {label}") })
                    .icon(if paused { IconName::Play } else { IconName::Pause })
                    .on_select(move |_, cx| {
                        let (session, agent) = (pause.0.clone(), pause.1.clone());
                        if !paused {
                            tasks::pause(&session, Some(&agent), cx);
                            return;
                        }
                        // Cut off by dove's closing, it is taken up again;
                        // paused by you, it is let go.
                        let interrupted = tasks::find_agent(session.read(cx).subagents(), &agent)
                            .is_some_and(|found| matches!(found.status, Status::Interrupted));
                        if interrupted {
                            session.update(cx, |session, cx| session.command(dove_agents::Command::Resume, cx));
                        }
                        tasks::resume(&session, Some(&agent), cx);
                    }),
            );
            let restart = (session.clone(), agent.clone(), text.clone());
            items.push(MenuItem::new("Restart this step").icon(IconName::RotateCcw).on_select(move |_, cx| {
                let (session, agent, text) = restart.clone();
                session.update(cx, |session, cx| {
                    let status = tasks::find_agent(session.subagents(), &agent).map(|found| found.status.clone());
                    for command in restart_step_commands(agent, status.as_ref(), &text) {
                        session.command(command, cx);
                    }
                });
            }));
            let model = tasks::find_agent(session.read(cx).subagents(), &agent).and_then(|agent| agent.model.clone());
            let current = model
                .as_deref()
                .and_then(|model| tasks::model_choices(cx).into_iter().find(|choice| &*choice.id == model))
                .map(|choice| SharedString::from(super::model_menu::short_name(&choice.name).to_string()));
            let logo = model.as_deref().and_then(|model| crate::chrome::provider_logo::logo(model, None));
            let change = MenuItem::new("Change model…");
            // The model's provider logo ("brand/anthropic"), else the bot.
            let change = if logo.is_some() { change.logo(logo) } else { change.icon(IconName::Bot) };
            let detail = current.unwrap_or_else(|| model.clone().map(|model| SharedString::from(model.to_string())).unwrap_or_default());
            let (session, text) = (session.clone(), text.clone());
            items.push(change.detail(detail).on_select(move |window, cx| {
                let (session, agent, text, model) = (session.clone(), agent.clone(), text.clone(), model.clone());
                // Once the menu is gone, the picker where it was.
                window.defer(cx, move |window, cx| {
                    let key = format!("plan-step-model-{agent}");
                    crate::ai::picker::Request::new(key, model).tools().open(window, cx, move |id, _, _, cx| {
                        // A running agent keeps its model: its lead starts
                        // the step again on the one picked.
                        session.update(cx, |session, cx| {
                            session.command(dove_agents::Command::StopWorker { name: agent.clone(), reason: format!("The user moved this step to {id}.") }, cx);
                            session.steer(format!("Run the step \"{text}\" again with a new agent on the model `{id}` (task tool: model \"{id}\"), in place of {agent}."), Vec::new(), cx);
                        });
                    });
                });
            }));
        }
        items.push(MenuItem::separator());
        let skip = (session.clone(), text.clone(), step.agent.clone());
        items.push(MenuItem::new("Skip this step").on_select(move |_, cx| {
            let (session, text, agent) = skip.clone();
            session.update(cx, |session, cx| {
                if let Some(agent) = agent {
                    session.command(dove_agents::Command::StopWorker { name: agent, reason: "The user skipped this step.".into() }, cx);
                }
                session.steer(
                    format!("Skip the plan step \"{text}\": mark it done without doing it and go on with the rest."),
                    Vec::new(),
                    cx,
                );
            });
        }));
        let remove = (session, text, step.agent);
        items.push(MenuItem::new("Remove from the plan").on_select(move |_, cx| {
            let (session, text, agent) = remove.clone();
            session.update(cx, |session, cx| {
                if let Some(agent) = agent {
                    session.command(
                        dove_agents::Command::StopWorker { name: agent, reason: "The user removed this step from the plan.".into() },
                        cx,
                    );
                }
                session.steer(
                    format!("Remove the step \"{text}\" from the plan (update the plan without it) and don't do it."),
                    Vec::new(),
                    cx,
                );
            });
        }));
        let anchor = self.step_more_bounds.get();
        let position = point(anchor.right() + px(3.), anchor.bottom() + px(6.));
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopRight, window, cx));
        self.open_menu(menu, window, cx);
        self.step_menu = Some(ix);
        cx.notify();
    }
}

/// Commands for "Restart this step": stop an active worker first so it does
/// not keep running its old turn/tool call, then send the restart instruction.
fn restart_step_commands(agent: Arc<str>, status: Option<&Status>, text: &str) -> Vec<dove_agents::Command> {
    let mut commands = Vec::new();
    if status.is_some_and(|status| matches!(status, Status::Working | Status::NeedsYou | Status::Starting)) {
        commands.push(dove_agents::Command::StopWorker { name: agent.clone(), reason: "The user restarted this step.".into() });
    }
    commands.push(dove_agents::Command::Message {
        to: agent,
        text: format!("Start this step over from the beginning: {text}. Undo nothing yourself; the user keeps or undoes your changes."),
        attachments: Vec::new(),
    });
    commands
}

/// A plan's progress: a 2px track with the share done in green.
fn progress_bar(done: f32, t: &Tokens) -> AnyElement {
    div().w_full().h(px(2.)).bg(t.surface_subtle).child(div().h_full().w(relative(done.clamp(0., 1.))).bg(t.green)).into_any_element()
}

/// Lines `agent` added and removed over its edits: as they came in, else
/// (a reopened task, whose agents' edits don't come back) over the edits
/// of its saved transcript.
fn agent_changes(session: &AgentSession, agent: &Subagent, cx: &App) -> (usize, usize) {
    let sum = |(added, removed): (usize, usize), (a, r): (usize, usize)| (added + a, removed + r);
    let live = session
        .worker_edits()
        .iter()
        .filter(|edit| edit.agent == agent.id || *edit.agent == *agent.name)
        .filter_map(|edit| edit.call.diff.as_ref())
        .map(|diff| crate::changes::edits::line_counts(diff.old_text.as_deref(), &diff.new_text))
        .fold((0, 0), sum);
    if live != (0, 0) {
        return live;
    }
    let Some(worker) = session.worker_session(&agent.name) else { return live };
    worker
        .read(cx)
        .items()
        .iter()
        .filter_map(|item| match item {
            dove_agents::Item::Tool(call) if call.status == ToolStatus::Done => super::steps::call_counts(call),
            _ => None,
        })
        .fold((0, 0), sum)
}

/// What a working agent last ran: "ran cargo test · 12 passed". A call
/// you said no to didn't run.
fn last_ran(worker: &AgentSession) -> Option<String> {
    worker.items().iter().rev().find_map(|item| match item {
        dove_agents::Item::Tool(call)
            if call.kind == ToolKind::Execute
                && matches!(call.status, ToolStatus::Done | ToolStatus::Failed)
                && crate::approvals::outcome(call).is_none() =>
        {
            let command = call.title.strip_prefix("$ ").unwrap_or(&call.title);
            let command: String = command.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
            Some(format!("ran {command} · {}", run_outcome(&call.output, call.status)))
        }
        _ => None,
    })
}

/// "12 passed" from a test run's output, else whether it passed.
pub(super) fn run_outcome(output: &str, status: ToolStatus) -> String {
    let passed = output.lines().rev().find_map(|line| {
        let line = line.trim();
        let at = line.find(" passed")?;
        let number: String = line[..at].chars().rev().take_while(|c| c.is_ascii_digit()).collect::<Vec<_>>().into_iter().rev().collect();
        (!number.is_empty()).then_some(number)
    });
    match (passed, status) {
        (Some(count), ToolStatus::Done) => format!("{count} passed"),
        (_, ToolStatus::Failed) => "failed".into(),
        _ => "passed".into(),
    }
}

/// Corner label on a guard pause card: names the paused subagent and live
/// auto-continue countdown when active, or `"paused"` for the lead / solo task
/// (never `"paused AI"`).
fn guard_pause_corner(agent: Option<&str>, countdown: Option<&str>) -> String {
    match (agent, countdown) {
        (Some(name), Some(countdown)) => format!("paused {name} · {countdown}"),
        (Some(name), None) => format!("paused {name}"),
        (None, Some(countdown)) => countdown.to_owned(),
        (None, None) => "paused".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use dove_agents::{Status, ToolStatus};

    use super::{Standing, restart_step_commands, run_outcome, standing, step_name};
    use crate::kit::Role;

    fn agent(id: &str, kind: &str, status: Status) -> dove_agents::Subagent {
        dove_agents::Subagent {
            id: id.into(),
            name: id.to_string(),
            task: String::new(),
            status,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: Some(kind.into()),
            node: None,
            isolated: false,
            ran_ms: None,
        }
    }

    #[test]
    fn a_step_says_how_it_stands() {
        let worker = agent("Worker1", "worker", Status::Working);
        let tester = agent("Tester1", "runner", Status::Starting);
        let reviewer = agent("Reviewer1", "reviewer", Status::Working);
        let stopped = agent("Helper1", "worker", Status::Idle);
        let aborted = agent("Helper2", "worker", Status::Failed("Aborted.".into()));
        let all = [worker.clone(), tester.clone(), reviewer.clone(), stopped.clone(), aborted.clone()];
        assert_eq!(standing(&reviewer, &all, true, false, None, 0, (0, 0), None), Standing::NeedsYou);
        assert_eq!(standing(&worker, &all, false, false, None, 4, (4, 0), None).label(), "4 lines to keep");
        assert_eq!(standing(&reviewer, &all, false, false, None, 0, (0, 0), None).label(), "reviewing");
        assert_eq!(standing(&reviewer, &all, false, true, None, 0, (0, 0), None).label(), "paused");
        assert_eq!(
            standing(&reviewer, &all, true, true, None, 0, (0, 0), None),
            Standing::NeedsYou,
            "a paused agent's request still needs you"
        );
        assert_eq!(standing(&tester, &all, false, false, None, 0, (0, 0), Some(Role::Worker)).label(), "after Worker");
        assert_eq!(
            standing(&stopped, &all, false, false, None, 0, (0, 0), Some(Role::Worker)),
            Standing::Stopped,
            "user-stopped worker must show stopped, never waiting"
        );
        assert_eq!(standing(&stopped, &all, false, false, None, 0, (0, 0), None).label(), "stopped");
        assert_eq!(standing(&aborted, &all, false, false, None, 0, (0, 0), None), Standing::Stopped);
        let cut = agent("Reviewer1", "reviewer", Status::Interrupted);
        assert_eq!(
            standing(&cut, &all, false, false, None, 0, (0, 0), None).label(),
            "interrupted",
            "cut off by dove's closing, as the board says"
        );
        let done = agent("Worker1", "worker", Status::Done);
        assert_eq!(standing(&done, &all, false, true, None, 0, (18, 2), None).label(), "done · +18 −2", "a finished step isn't paused");
        assert_eq!(standing(&done, &all, false, false, Some(true), 0, (18, 2), None), Standing::Held { clean: true });
        assert_eq!(standing(&done, &all, false, false, Some(true), 0, (18, 2), None).label(), "held for review");
        assert_eq!(standing(&done, &all, false, false, Some(false), 0, (18, 2), None), Standing::Held { clean: false });
        assert_eq!(standing(&done, &all, false, false, Some(false), 0, (18, 2), None).label(), "merge conflict");
        assert_eq!(
            standing(&worker, &all, false, false, Some(true), 0, (0, 0), None).label(),
            "working",
            "a running worker shows working even before a stale held snapshot refreshes"
        );
    }

    #[test]
    fn restarting_an_active_step_stops_its_worker_before_messaging() {
        for active in [Status::Working, Status::NeedsYou, Status::Starting] {
            let cmds = restart_step_commands("Worker1".into(), Some(&active), "parse config");
            assert_eq!(cmds.len(), 2, "expected StopWorker + Message for {active:?}");
            assert!(matches!(&cmds[0], dove_agents::Command::StopWorker { name, .. } if &**name == "Worker1"));
            assert!(matches!(&cmds[1], dove_agents::Command::Message { to, text, .. }
                if &**to == "Worker1" && text.contains("Start this step over")));
        }
        for ended in [Status::Done, Status::Idle, Status::Exited, Status::Failed("boom".into())] {
            let cmds = restart_step_commands("Worker1".into(), Some(&ended), "parse config");
            assert_eq!(cmds.len(), 1, "already-ended {ended:?} worker needs only Message");
            assert!(matches!(&cmds[0], dove_agents::Command::Message { to, .. } if &**to == "Worker1"));
        }
    }

    #[test]
    fn a_step_is_named_by_its_agent() {
        assert_eq!(step_name(4, Some("Parser"), "Write src/parse.rs only.", "done"), "Step 5: Parser, Write src/parse.rs only, done");
        assert_eq!(step_name(0, None, "Read the settings", ""), "Step 1: Read the settings");
    }

    #[test]
    fn a_test_run_says_how_many_passed() {
        assert_eq!(run_outcome("running 12 tests\ntest result: ok. 12 passed; 0 failed", ToolStatus::Done), "12 passed");
        assert_eq!(run_outcome("", ToolStatus::Failed), "failed");
    }

    #[test]
    fn guard_pause_corner_names_subagents_without_saying_paused_ai() {
        assert_eq!(super::guard_pause_corner(None, None), "paused");
        assert_eq!(super::guard_pause_corner(Some("Worker"), None), "paused Worker");
        assert_eq!(super::guard_pause_corner(None, Some("Continuing in 24 s")), "Continuing in 24 s");
        assert_eq!(super::guard_pause_corner(Some("Worker"), Some("Continuing in 24 s")), "paused Worker · Continuing in 24 s");
    }
}
