//! The plan card once the lead started agents (cell 199817 "Starting other
//! agents"): "👥 Started 3 agents  2 working · 1 waiting" over a row per
//! agent (its role's mark, its name, what it is doing now, a pill: working,
//! tests, waiting, needs you, done), an agent's request in its row, and
//! "1 of 4 steps done   Open in Agents ↗". Once every agent finished it
//! folds to "› 👥 3 agents finished · 6m 12s · 12 messages" ("2 agents
//! stopped" when the task's stop cut them off). The card's ⋯
//! (hovered) has Pause all and Edit plan; each row's ⋯ (hovered, beside its
//! pill) the step's menu. A plan with no agents keeps the Plan
//! card.

use std::{collections::HashSet, time::SystemTime};

use dove_agents::{Item, Status, Subagent};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Standing, StepView};
use crate::{
    agents::AgentSession,
    kit::{Control as _, Menu, MenuItem, Role, role_icon},
    panes::agents_panel::{
        steps::{self, Object},
        task_view::{Host, TaskView},
    },
    tasks,
    theme::{Tokens, with_alpha},
};

/// The tasks whose finished team you opened again.
#[derive(Default)]
struct Opened(HashSet<EntityId>);

impl Global for Opened {}

/// The team card's hover group: its ⋯ shows while the card is hovered.
const TEAM_CARD: &str = "team-card";

/// A row's pill label: an agent at work that `waits` (for messages, an
/// answer, its own agents) reads "waiting"; a user-stopped worker reads
/// "stopped".
fn pill_label(standing: &Standing, role: Option<Role>, waits: bool) -> &'static str {
    match standing {
        Standing::NeedsYou => "needs you",
        Standing::Held { clean: true } => "review",
        Standing::Held { clean: false } => "conflict",
        Standing::Working(_) if waits => "waiting",
        Standing::Working(_) => match role {
            Some(Role::Tester) => "tests",
            Some(Role::Reviewer) => "reviewing",
            _ => "working",
        },
        Standing::Done | Standing::DoneChanged(..) | Standing::ToKeep(_) => "done",
        Standing::Failed => "failed",
        Standing::Paused => "paused",
        Standing::Stopped => "stopped",
        Standing::Interrupted => "interrupted",
        Standing::After(_) | Standing::Quiet => "waiting",
    }
}

/// A row's pill: its words and hue.
fn pill(standing: &Standing, role: Option<Role>, waits: bool, t: &Tokens) -> (&'static str, Hsla) {
    let hue = match standing {
        Standing::NeedsYou => t.yellow,
        Standing::Held { clean: true } => t.yellow,
        Standing::Held { clean: false } => t.red,
        Standing::Working(_) if waits => t.text_muted,
        Standing::Working(_) => match role {
            Some(Role::Tester) => t.indigo,
            Some(Role::Reviewer) => t.teal,
            _ => t.blue,
        },
        Standing::Done | Standing::DoneChanged(..) | Standing::ToKeep(_) => t.green,
        Standing::Failed => t.red,
        Standing::Paused | Standing::Stopped => t.text_muted,
        Standing::Interrupted => t.warning,
        Standing::After(_) | Standing::Quiet => t.text_muted,
    };
    (pill_label(standing, role, waits), hue)
}

/// "2 working · 1 waiting": the rows by how they stand, and whether each
/// waits.
fn tally<'a>(rows: impl IntoIterator<Item = (&'a Standing, bool)>) -> String {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for (standing, waits) in rows {
        let word = match standing {
            Standing::NeedsYou => "need you",
            Standing::Held { clean: false } => "conflict",
            Standing::Held { clean: true } => "to review",
            Standing::Working(_) if waits => "waiting",
            Standing::Working(_) => "working",
            Standing::Done | Standing::DoneChanged(..) | Standing::ToKeep(_) => "done",
            Standing::Failed => "failed",
            Standing::Paused => "paused",
            Standing::Stopped => "stopped",
            Standing::Interrupted => "interrupted",
            Standing::After(_) | Standing::Quiet => "waiting",
        };
        match counts.iter_mut().find(|(known, _)| *known == word) {
            Some((_, count)) => *count += 1,
            None => counts.push((word, 1)),
        }
    }
    let order = ["need you", "conflict", "to review", "working", "waiting", "paused", "interrupted", "failed", "stopped", "done"];
    counts.sort_by_key(|(word, _)| order.iter().position(|known| known == word));
    counts
        .into_iter()
        .map(|(word, count)| match (word, count) {
            ("need you", 1) => "1 needs you".to_string(),
            ("conflict", n) if n != 1 => format!("{n} conflicts"),
            _ => format!("{count} {word}"),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What an agent is doing, from its latest step as its log words it:
/// "editing gutter.rs", "running cargo test", "waiting for messages",
/// "asking Reviewer"; "thinking" while it thinks. With it, whether that
/// step waits on someone.
fn doing(worker: &AgentSession) -> Option<(String, bool)> {
    let items = worker.items();
    let ix = items.iter().rposition(|item| match item {
        Item::Tool(call) => steps::is_work(call),
        Item::Thinking { text, .. } => !text.trim().is_empty(),
        _ => false,
    })?;
    let Item::Tool(call) = &items[ix] else { return Some(("thinking".into(), false)) };
    let facts = steps::Facts { items, times: worker.times(), working: true, waiting: &[], ended: &|_| None, began: &|_| None };
    let step = steps::steps(ix..ix + 1, &facts).pop()?;
    let waits = step.end == steps::End::Running && ["inbox", "wait_agents", "ask_agent"].iter().any(|tool| steps::tool_is(call, tool));
    let what = match step.object {
        // A command's log line leaves it to its block: here it is named.
        Object::Nothing if call.kind == dove_agents::ToolKind::Execute => steps::subject(call),
        Object::Nothing => String::new(),
        Object::Files(paths) => paths.iter().map(|path| steps::file_name(path)).collect::<Vec<_>>().join(", "),
        Object::Code(text)
        | Object::Note(text)
        | Object::Struck(text)
        | Object::Name(text)
        | Object::Place(text)
        | Object::Agent { name: text, .. } => text.to_string(),
    };
    let verb = super::super::chat::lowercase_first(&step.verb);
    Some((if what.is_empty() { verb } else { format!("{verb} {what}") }, waits))
}

/// What a row says after its name: what its agent does now, whom it waits
/// for, what it left you; and whether its agent waits.
fn what(row: &StepView, worker: Option<&AgentSession>) -> (String, bool) {
    let line = match &row.standing {
        Standing::Working(_) => return worker.and_then(doing).unwrap_or_default(),
        Standing::NeedsYou => "waiting for your answer".into(),
        Standing::Held { clean: true } if row.added + row.removed > 0 => format!("ready for review · +{} −{}", row.added, row.removed),
        Standing::Held { clean: true } => "ready for review".into(),
        Standing::Held { clean: false } => "merge conflict".into(),
        Standing::After(role) => format!("waiting for {}", role.label()),
        Standing::ToKeep(lines) => Standing::ToKeep(*lines).label(),
        Standing::DoneChanged(added, removed) => format!("+{added} −{removed}"),
        Standing::Failed | Standing::Paused | Standing::Stopped | Standing::Interrupted | Standing::Done | Standing::Quiet => String::new(),
    };
    (line, false)
}

/// How long the agents worked together, from the first one's start to
/// the last one's end: "6m 12s".
fn together(workers: &[&AgentSession]) -> Option<std::time::Duration> {
    let start: SystemTime = workers.iter().filter_map(|worker| worker.times().first().copied()).min()?;
    let end: SystemTime = workers.iter().filter_map(|worker| worker.times().last().copied()).max()?;
    end.duration_since(start).ok()
}

/// The messages the agents sent each other (and their lead to them).
fn messages(transcripts: &[&[Item]]) -> usize {
    transcripts
        .iter()
        .flat_map(|items| items.iter())
        .filter(|item| match item {
            Item::Tool(call) => ["message", "ask_agent", "answer", "handoff"].iter().any(|tool| steps::tool_is(call, tool)),
            _ => false,
        })
        .count()
}

/// Whether an agent's run is over (finished, exited, user-stopped, or failed)
/// so the team card may fold once every agent in the tree reaches one.
fn is_finished(status: &Status) -> bool {
    matches!(status, Status::Done | Status::Exited | Status::Idle | Status::Failed(_))
}

/// Whether the team card may fold: every planned row has its agent, no agent
/// has an open approval request, and every subagent (including grandchildren)
/// has finished or been stopped.
fn team_finished(rows: &[(usize, StepView)], agents: &[Subagent]) -> bool {
    !rows.is_empty()
        && !agents.is_empty()
        && rows.iter().all(|(_, row)| row.agent.is_some() && row.request.is_none())
        && agents.iter().all(|agent| is_finished(&agent.status))
}

/// How many subagents (including grandchildren) were stopped by the user or
/// cut off by the task's stop.
fn stopped_count(agents: &[Subagent]) -> usize {
    agents.iter().filter(|agent| tasks::aborted(&agent.status)).count()
}

impl TaskView {
    /// The plan card as the team it started: see the module's docs.
    pub(super) fn render_team(&mut self, steps: Vec<StepView>, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let started = session.subagents().len();
        let done = steps.iter().filter(|step| step.finished).count();
        let total = steps.len();
        let rows: Vec<(usize, StepView)> =
            steps.into_iter().enumerate().filter(|(_, step)| step.agent.is_some() || step.role.is_some()).collect();
        let has_held = rows.iter().any(|(_, row)| matches!(row.standing, Standing::Held { .. })) || !session.held_merges().is_empty();
        let finished = !has_held && team_finished(&rows, session.subagents());
        let key = self.session.entity_id();
        let opened = cx.try_global::<Opened>().is_some_and(|opened| opened.0.contains(&key));
        if finished && !opened {
            let stopped = stopped_count(session.subagents());
            return self.render_team_folded(started, stopped, t, cx);
        }
        let workers: Vec<Option<Entity<AgentSession>>> = rows
            .iter()
            .map(|(_, row)| {
                row.agent
                    .as_ref()
                    .and_then(|agent| tasks::find_agent(session.subagents(), agent))
                    .and_then(|agent| session.worker_session(&agent.name).cloned())
            })
            .collect();
        let paused = matches!(session.status(), Status::Interrupted) || !tasks::paused(&self.session, cx).is_empty();
        let lines: Vec<(String, bool)> =
            rows.iter().zip(&workers).map(|((_, row), worker)| what(row, worker.as_ref().map(|worker| worker.read(cx)))).collect();
        let tally = tally(rows.iter().zip(&lines).map(|((_, row), (_, waits))| (&row.standing, *waits)));
        let keyboard = window.last_input_was_keyboard();
        let title = if started == 1 { "Started 1 agent".to_string() } else { format!("Started {started} agents") };
        let more_bounds = self.step_more_bounds.clone();
        let more_hover = t.border_default;
        let head = h_flex()
            .id("team-head")
            .w_full()
            .gap(px(7.))
            .py(px(7.))
            .px(px(9.))
            .child(Icon::new(IconName::Users).size(px(15.)).text_color(t.text_secondary))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(SharedString::from(title)),
            )
            .child(div().flex_1())
            .when(!tally.is_empty(), |this| this.child(quiet_pill(tally, t)))
            .child(
                div()
                    .id("team-more")
                    .control(accesskit::Role::Button, "More for this team", t)
                    .relative()
                    .flex_none()
                    .my(px(-3.))
                    .py(px(2.))
                    .px(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .hover(move |this| this.bg(more_hover))
                    // Quiet until the card is hovered, as the rows' ⋯ are; there for the keyboard.
                    .when(!keyboard, |this| this.invisible().group_hover(TEAM_CARD, |style| style.visible()))
                    .child(Icon::new(IconName::Ellipsis).size(px(14.)).text_color(t.text_muted))
                    .child(canvas(move |bounds, _, _| more_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_team_menu(paused, window, cx);
                    })),
            )
            .when(finished, |this| {
                // Opened again once finished: a click on its head folds it.
                this.cursor_pointer().on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.default_global::<Opened>().0.remove(&key);
                    cx.notify();
                }))
            });
        let mut body = v_flex().w_full().gap(px(6.)).px(px(9.)).pb(px(9.));
        for ((ix, row), (line, waits)) in rows.into_iter().zip(lines) {
            body = body.child(self.render_team_row(ix, row, line, waits, keyboard, t, cx));
        }
        let link = match self.host {
            Host::CodePanel => "Open in Agents ↗",
            Host::AgentsTab => "See changes ↗",
        };
        let footer = h_flex()
            .relative()
            .w_full()
            .gap(px(12.))
            .py(px(6.))
            .px(px(9.))
            .bg(t.shade(0x24))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!("{done} of {total} steps done"))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("plan-open")
                    .control(accesskit::Role::Link, link.trim_end_matches(" ↗"), t)
                    .text_size(px(11.5))
                    .text_color(t.blue)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .child(link)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.plan_link(window, cx))),
            );
        v_flex()
            .group(TEAM_CARD)
            .w_full()
            .rounded(px(8.))
            .bg(t.surface_subtle)
            .border_1()
            .border_color(t.border_subtle)
            .overflow_hidden()
            .child(head)
            .child(body)
            .child(footer)
            .into_any_element()
    }

    /// One agent's row: its mark, name, what it does, its pill (and, hovered,
    /// its step's ⋯ beside it), and its request under it.
    #[allow(clippy::too_many_arguments)] // Why: one row of the design's team card; each part is drawn as given.
    fn render_team_row(
        &mut self,
        ix: usize,
        row: StepView,
        line: String,
        waits: bool,
        keyboard: bool,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hovered = self.step_hovered == Some(ix);
        let menu_open = self.step_menu == Some(ix);
        let (label, hue) = pill(&row.standing, row.role, waits, t);
        let who = row.who().unwrap_or_else(|| SharedString::new_static(tasks::LEAD_NAME));
        let name = super::step_name(ix, Some(&*who), &line, label);
        let icon = row.role.map(|role| role_icon(role, if role == Role::Worker { 13. } else { 15. }, t));
        let more = (hovered || menu_open).then(|| {
            let more_bounds = self.step_more_bounds.clone();
            div()
                .id(("plan-step-more", ix))
                .control(accesskit::Role::Button, format!("More for step {}", ix + 1), t)
                .relative()
                .flex_none()
                .my(px(-3.))
                .py(px(2.))
                .px(px(4.))
                .rounded(px(5.))
                .bg(t.surface_active)
                .cursor_pointer()
                .child(Icon::new(IconName::Ellipsis).size(px(14.)).text_color(t.text_secondary))
                .child(canvas(move |bounds, _, _| more_bounds.set(bounds), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_step_menu(ix, window, cx);
                }))
        });
        let request = row.request.clone().map(|approval| self.render_request(&approval, false, keyboard, t, cx));
        let agent = row.agent.clone();
        let depth = row.row.depth;
        let nested_pad = if depth > 0 { 6. + (depth.saturating_sub(1).min(3) as f32) * 14. } else { 0. };
        let request_pad = if depth > 0 { nested_pad + 39. } else { 20. };
        let branch = (depth > 0).then(|| Icon::new(IconName::CornerDownRight).size(px(12.)).text_color(t.text_muted));
        let row_hover = t.surface_subtle;
        v_flex()
            .id(("plan-step", ix))
            .map(|this| {
                if agent.is_some() {
                    this.control(accesskit::Role::Button, name, t)
                } else {
                    this.role(accesskit::Role::ListItem).aria_label(name)
                }
            })
            .w_full()
            .gap(px(6.))
            .rounded(px(5.))
            .when(agent.is_some(), |this| this.cursor_pointer().hover(move |this| this.bg(row_hover)))
            .child(
                h_flex()
                    .w_full()
                    .h(px(24.))
                    .when(depth > 0, |this| this.pl(px(nested_pad)))
                    .gap(px(7.))
                    .children(branch)
                    .children(icon)
                    .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(who))
                    .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(line)))
                    .child(colored_pill(label, hue))
                    .children(more),
            )
            .children(request.map(|request| div().w_full().pl(px(request_pad)).pb(px(4.)).child(request)))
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
            }))
            .into_any_element()
    }

    /// "› 👥 3 agents finished · 6m 12s · 12 messages" ("2 agents stopped"
    /// when the task's stop cut them off): a click opens the card again.
    fn render_team_folded(&self, started: usize, stopped: usize, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let workers: Vec<&AgentSession> =
            session.subagents().iter().filter_map(|agent| session.worker_session(&agent.name)).map(|worker| worker.read(cx)).collect();
        let mut transcripts: Vec<&[Item]> = vec![session.items()];
        transcripts.extend(workers.iter().map(|worker| worker.items()));
        let mut rest = Vec::new();
        if let Some(took) = together(&workers) {
            rest.push(steps::clock(took));
        }
        let sent = messages(&transcripts);
        if sent > 0 {
            rest.push(steps::count(sent, "message", "messages"));
        }
        let title = folded_title(started, stopped);
        let rest: String = rest.into_iter().map(|part| format!(" · {part}")).collect();
        let key = self.session.entity_id();
        let hover = t.surface_hover;
        h_flex()
            .id("team-folded")
            .control(accesskit::Role::Button, format!("{title}{rest}"), t)
            .aria_expanded(false)
            .w_full()
            .gap(px(6.))
            .h(px(15.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
            .child(Icon::new(IconName::Users).size(px(15.)).text_color(t.text_muted))
            .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(SharedString::from(title)))
            .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(rest)))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.default_global::<Opened>().0.insert(key);
                cx.notify();
            }))
            .into_any_element()
    }

    /// The team card's ⋯: Pause all (Resume all), Edit plan.
    fn open_team_menu(&mut self, paused: bool, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let (pause, edit) = (weak.clone(), weak);
        let items = vec![
            MenuItem::new(if paused { "Resume all" } else { "Pause all" })
                .icon(if paused { IconName::Play } else { IconName::Pause })
                .on_select(move |window, cx| {
                    pause.update(cx, |this, cx| if paused { this.resume_all(window, cx) } else { this.pause_all(cx) }).ok();
                }),
            MenuItem::new("Edit plan").icon(IconName::ListChecks).on_select(move |window, cx| {
                edit.update(cx, |this, cx| this.edit_plan(window, cx)).ok();
            }),
        ];
        let anchor = self.step_more_bounds.get();
        let position = point(anchor.right() + px(3.), anchor.bottom() + px(6.));
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopRight, window, cx));
        self.open_menu(menu, window, cx);
    }
}

/// The folded team's title: how many agents it started, and how many of
/// them the task's stop cut off.
fn folded_title(started: usize, stopped: usize) -> String {
    let agents = if started == 1 { "1 agent".to_string() } else { format!("{started} agents") };
    match stopped {
        0 => format!("{agents} finished"),
        _ if stopped >= started => format!("{agents} stopped"),
        stopped => format!("{agents} · {stopped} stopped"),
    }
}

/// A grey pill ("2 working · 1 waiting").
fn quiet_pill(label: String, t: &Tokens) -> AnyElement {
    colored_pill_text(SharedString::from(label), t.text_muted)
}

fn colored_pill(label: &'static str, hue: Hsla) -> AnyElement {
    colored_pill_text(SharedString::new_static(label), hue)
}

fn colored_pill_text(label: SharedString, hue: Hsla) -> AnyElement {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(hue, 0x29))
        .text_size(px(10.5))
        .line_height(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(hue)
        .whitespace_nowrap()
        .child(label)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use dove_agents::{PlanStatus, ToolCall, ToolKind, ToolStatus};

    use super::*;

    fn row(standing: Standing, role: Option<Role>) -> StepView {
        StepView {
            row: tasks::PlanRow { text: "x".into(), status: PlanStatus::InProgress, agent: Some(0), role, depth: 0 },
            role,
            agent: Some("a".into()),
            standing,
            request: None,
            ran: None,
            added: 0,
            removed: 0,
            finished: false,
        }
    }

    fn subagent(name: &str, status: Status, parent: Option<&str>) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.to_string(),
            task: "work".into(),
            status,
            usage: Default::default(),
            role: None,
            model: None,
            activity: None,
            parent: parent.map(Into::into),
            agent: Some("worker".into()),
            node: None,
            isolated: false,
            ran_ms: None,
        }
    }

    #[test]
    fn the_team_says_how_its_agents_stand() {
        let stand = |rows: &[StepView], waits: &[bool]| tally(rows.iter().zip(waits).map(|(row, waits)| (&row.standing, *waits)));
        let rows = vec![
            row(Standing::Working("working"), Some(Role::Worker)),
            row(Standing::Working("testing"), Some(Role::Tester)),
            row(Standing::After(Role::Worker), Some(Role::Reviewer)),
        ];
        assert_eq!(stand(&rows, &[false; 3]), "2 working · 1 waiting");
        // One at work that waits for an answer counts as waiting.
        assert_eq!(stand(&rows, &[false, true, false]), "1 working · 2 waiting");
        let rows = vec![
            row(Standing::NeedsYou, Some(Role::Worker)),
            row(Standing::DoneChanged(3, 1), Some(Role::Worker)),
            row(Standing::Done, Some(Role::Tester)),
        ];
        assert_eq!(stand(&rows, &[false; 3]), "1 needs you · 2 done");
        let with_stopped = vec![row(Standing::Working("working"), Some(Role::Worker)), row(Standing::Stopped, Some(Role::Worker))];
        assert_eq!(stand(&with_stopped, &[false, false]), "1 working · 1 stopped");
        assert_eq!(pill_label(&Standing::Stopped, Some(Role::Worker), false), "stopped");
        assert_eq!(pill_label(&Standing::After(Role::Worker), Some(Role::Tester), false), "waiting");
        assert_eq!(what(&row(Standing::Stopped, Some(Role::Worker)), None), (String::new(), false));
        assert_eq!(what(&row(Standing::After(Role::Worker), Some(Role::Reviewer)), None), ("waiting for Worker".into(), false));
        assert_eq!(what(&row(Standing::DoneChanged(18, 2), Some(Role::Worker)), None), ("+18 −2".into(), false));

        // Held merges surface explicit review and conflict pills and tallies.
        let t = crate::theme::Tokens::dark();
        assert_eq!(pill(&Standing::Held { clean: true }, Some(Role::Worker), false, &t).0, "review");
        assert_eq!(pill(&Standing::Held { clean: false }, Some(Role::Worker), false, &t).0, "conflict");
        let held_rows = vec![
            row(Standing::Held { clean: true }, Some(Role::Worker)),
            row(Standing::Held { clean: false }, Some(Role::Worker)),
            row(Standing::Held { clean: false }, Some(Role::Tester)),
        ];
        assert_eq!(stand(&held_rows, &[false; 3]), "2 conflicts · 1 to review");
        let mut review_row = row(Standing::Held { clean: true }, Some(Role::Worker));
        review_row.added = 12;
        review_row.removed = 3;
        assert_eq!(what(&review_row, None), ("ready for review · +12 −3".into(), false));
        assert_eq!(what(&row(Standing::Held { clean: false }, Some(Role::Worker)), None), ("merge conflict".into(), false));
    }

    #[test]
    fn stopped_workers_allow_folding_and_running_grandchildren_block_folding() {
        // User-stopped Worker1 (Status::Idle) + finished Worker2 folds cleanly as "2 agents · 1 stopped".
        let agents = [subagent("Worker1", Status::Idle, None), subagent("Worker2", Status::Done, None)];
        let rows = vec![(0, row(Standing::Stopped, Some(Role::Worker))), (1, row(Standing::Done, Some(Role::Worker)))];
        assert!(team_finished(&rows, &agents));
        assert_eq!(stopped_count(&agents), 1);
        assert_eq!(folded_title(agents.len(), stopped_count(&agents)), "2 agents · 1 stopped");

        // All user-stopped workers fold as "2 agents stopped".
        let all_stopped = [subagent("Worker1", Status::Idle, None), subagent("Worker2", Status::Idle, None)];
        assert!(team_finished(&rows, &all_stopped));
        assert_eq!(folded_title(all_stopped.len(), stopped_count(&all_stopped)), "2 agents stopped");

        // A running grandchild keeps the Team card unfolded even when its parent is Done.
        let with_running_grandchild = [subagent("Worker1", Status::Done, None), subagent("Sub1", Status::Working, Some("Worker1"))];
        let nested_rows = vec![
            (0, row(Standing::Done, Some(Role::Worker))),
            (
                1,
                StepView {
                    row: tasks::PlanRow { depth: 1, ..row(Standing::Working("working"), Some(Role::Worker)).row },
                    ..row(Standing::Working("working"), Some(Role::Worker))
                },
            ),
        ];
        assert!(!team_finished(&nested_rows, &with_running_grandchild));

        // Once the grandchild finishes (or is stopped), the Team card folds and counts it.
        let with_stopped_grandchild = [subagent("Worker1", Status::Done, None), subagent("Sub1", Status::Idle, Some("Worker1"))];
        let settled_nested_rows = vec![
            (0, row(Standing::Done, Some(Role::Worker))),
            (
                1,
                StepView {
                    row: tasks::PlanRow { depth: 1, ..row(Standing::Stopped, Some(Role::Worker)).row },
                    ..row(Standing::Stopped, Some(Role::Worker))
                },
            ),
        ];
        assert!(team_finished(&settled_nested_rows, &with_stopped_grandchild));
        assert_eq!(stopped_count(&with_stopped_grandchild), 1);
        assert_eq!(folded_title(with_stopped_grandchild.len(), stopped_count(&with_stopped_grandchild)), "2 agents · 1 stopped");
    }

    #[test]
    fn the_messages_count_what_agents_said_to_each_other() {
        let call = |title: &str| {
            Item::Tool(ToolCall {
                id: title.into(),
                kind: ToolKind::Other,
                title: title.into(),
                status: ToolStatus::Done,
                output: String::new(),
                locations: Vec::new(),
                diff: None,
                duration: None,
                card: None,
                input: None,
                exit: None,
            })
        };
        let lead = vec![call("message: Worker"), call("read: a.rs")];
        let worker = vec![call("ask_agent: Reviewer: ok?"), call("answer"), call("inbox")];
        assert_eq!(messages(&[lead.as_slice(), worker.as_slice()]), 3);
    }

    #[test]
    fn a_team_the_stop_cut_off_says_stopped_not_finished() {
        assert_eq!(folded_title(3, 0), "3 agents finished");
        assert_eq!(folded_title(1, 0), "1 agent finished");
        assert_eq!(folded_title(2, 2), "2 agents stopped");
        assert_eq!(folded_title(3, 1), "3 agents · 1 stopped");
    }
}
