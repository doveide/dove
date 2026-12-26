//! Every task of the project ("Tasks list · a busy project"): a search,
//! then NEEDS YOU, WORKING, READY TO REVIEW and DONE TODAY. A row has the
//! task's title, its context ring and age, its agents and what each is on;
//! a task waiting on you shows the request with its answers, one near a
//! full context offers Compact, one ready to review its files and Review,
//! a done one what became of it. Older done tasks fold under "Show N
//! earlier tasks"; Clear puts today's done tasks away (their chats stay in
//! the history).
//!
//! With a few tasks the list is roomy instead ("Agents panel · all tasks"):
//! no search, each request on its own card at the top, and each task a
//! card with its steps and a line per agent.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::AgentsPanel;
use crate::{
    agents::{AgentSession, AgentStore},
    kit::{Btn, Control as _, Role, ring, role_icon},
    tasks::{self, Answer, Column, Does, Offer, TaskSummary},
    theme::{Tokens, tokens, with_alpha},
};

/// Up to this many tasks the list is the roomy one.
const ROOMY_UP_TO: usize = 5;

pub struct TasksList {
    panel: WeakEntity<AgentsPanel>,
    search: Entity<InputState>,
    show_earlier: bool,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl TasksList {
    pub fn new(panel: WeakEntity<AgentsPanel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.read(cx).name()).unwrap_or_default();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(format!("Search tasks in {project}")));
        let store = AgentStore::global(cx);
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |_, _, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    cx.notify();
                }
            }),
            cx.observe(&store, |_, _, cx| cx.notify()),
        ];
        Self { panel, search, show_earlier: false, scroll: ScrollHandle::new(), _subscriptions: subscriptions }
    }

    /// Read the tasks again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    /// The tasks run past the bottom (as last laid out): the list scrolls.
    pub fn overflows(&self) -> bool {
        self.scroll.max_offset().y > px(0.)
    }

    fn open(&self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.panel.upgrade() {
            panel.update(cx, |panel, cx| {
                panel.open(session, window, cx);
            });
        }
    }

    fn render_row(&self, task: &TaskSummary, current: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let done = task.column == Column::Done;
        let coarse = done;
        let age = tasks::age(task.last_activity.elapsed().max(Duration::ZERO), coarse);
        let warn = task.context >= crate::ai::context_warning();
        let session = task.session.clone();
        // The design's lines: 16px under the title, 15px under 12px text,
        // 14px in the small buttons (6110).
        let line1 = h_flex()
            .w_full()
            .gap(px(6.))
            .line_height(px(16.))
            .when(task.answer, |this| this.child(role_icon(Role::Ai, 13., t)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if done { t.text_secondary } else { t.text })
                    .child(task.title.clone()),
            )
            .when(current, |this| this.child(div().flex_none().text_size(px(11.5)).text_color(t.blue).child("you're in it")))
            .child(div().flex_1())
            .when(!done, |this| {
                this.child(ring(14., 1.75, task.context, if warn { t.yellow } else { t.text }, t)).child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .when(warn, |this| this.font_weight(FontWeight::MEDIUM))
                        .text_color(if warn { t.yellow } else { t.text_muted })
                        .child(SharedString::from(format!("{}%", (task.context * 100.).round() as u32))),
                )
            })
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(age)));
        let mut column = v_flex().w_full().gap(px(5.)).line_height(px(15.)).child(line1);
        match task.column {
            Column::Done => {
                column = column.child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(task.outcome.label())));
            }
            Column::ReadyToReview => {
                let review = task.session.clone();
                column = column.child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .line_height(px(14.))
                        .child(div().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(match task.files {
                            1 => "1 file".to_string(),
                            n => format!("{n} files"),
                        })))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(t.text_muted)
                                .child(SharedString::from(format!("+{} −{}", task.added, task.removed))),
                        )
                        .child(div().flex_1())
                        .child(
                            Btn::new(SharedString::from(format!("review-{}", task.session.entity_id())), "Review")
                                .small()
                                .on_click(move |_, window, cx| crate::pages::changes::review_task(review.clone(), None, window, cx)),
                        ),
                );
            }
            _ if task.queued => {
                column =
                    column.child(div().text_size(px(12.)).text_color(t.text_muted).child(crate::ai::queue::label_of(&task.session, cx)));
            }
            _ if tasks::budget::holds(&task.session, cx) => {
                column = column.child(div().text_size(px(12.)).text_color(t.text_muted).child("Paused · budget reached"));
            }
            _ if task.column == Column::Working && tasks::paused(&task.session, cx).all => {
                column = column.child(div().text_size(px(12.)).text_color(t.text_muted).child("Paused by you"));
            }
            // A request it waits on shows under the default arm.
            _ if task.alone && task.column == Column::Working && task.request.is_none() => {
                let s = task.session.read(cx);
                column = column
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(tasks::alone_line(s.items(), |id| s.running_for(id))));
            }
            _ if task.answer && !task.alone => {
                column = column.child(div().text_size(px(12.)).text_color(t.text_muted).child("Answering · no agents"));
            }
            _ => {
                // Two lines at most under the title (6110): the request and
                // the context bar first, then the agents, the one asking
                // left out (its request says it).
                let asker = task.request.as_ref().and_then(|request| tasks::request_parts(&request.title, request.detail.as_deref()).agent);
                let almost_full = task.column == Column::Working && task.context >= crate::ai::context_warning();
                let room = 2usize.saturating_sub(usize::from(task.request.is_some()) + usize::from(almost_full));
                let shown = task
                    .agents
                    .iter()
                    .filter(|agent| {
                        asker.as_deref() != Some(&*agent.name) && !(task.request.is_some() && agent.activity.as_ref() == "needs you")
                    })
                    .take(room);
                for agent in shown {
                    column = column.child(
                        h_flex()
                            .gap(px(6.))
                            .child(role_icon(agent.role, if agent.role == Role::Worker { 13. } else { 15. }, t))
                            .child(div().flex_none().text_size(px(12.)).text_color(t.text).child(SharedString::from(agent.name.clone())))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .text_color(if agent.working { t.text_secondary } else { t.text_muted })
                                    .child(agent.activity.clone()),
                            ),
                    );
                }
            }
        }
        if let Some(request) = &task.request {
            column = column.child(self.render_request(task, request, t, cx));
        }
        if task.column == Column::Working && task.context >= crate::ai::context_warning() {
            let compact = task.session.clone();
            column = column.child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .line_height(px(14.))
                    .py(px(5.))
                    .pr(px(6.))
                    .pl(px(9.))
                    .rounded(px(6.))
                    .bg(with_alpha(t.yellow, 0x12))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.yellow).child("Context almost full"))
                    .child(div().flex_1())
                    .child(
                        Btn::new(SharedString::from(format!("compact-{}", task.session.entity_id())), "Compact")
                            .compact()
                            .on_click(move |_, _, cx| compact.update(cx, |session, cx| session.compact(cx))),
                    ),
            );
        }
        let hover = t.surface_hover;
        div()
            .id(SharedString::from(format!("task-row-{}", task.session.entity_id())))
            .control(accesskit::Role::Button, format!("Open task: {}", task.title), t)
            .w_full()
            .pt(px(8.))
            .px(px(10.))
            .pb(px(9.))
            .rounded(px(8.))
            .when(current, |this| this.bg(t.surface_subtle).border_1().border_color(with_alpha(t.blue, 0x59)))
            .when(!current, |this| this.hover(move |this| this.bg(hover)))
            .cursor_pointer()
            .child(column)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open(session.clone(), window, cx)))
            .into_any_element()
    }

    /// "Reviewer wants to run" with the command, Deny and Allow; a pause
    /// says what it stopped, with its own answers ([`tasks::offers`]).
    fn render_request(&self, task: &TaskSummary, request: &tasks::Request, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let parts = tasks::request_parts(&request.title, request.detail.as_deref());
        let who: String = parts
            .agent
            .as_deref()
            .and_then(|name| tasks::find_agent(task.session.read(cx).subagents(), name).map(|agent| agent.name.clone()))
            .unwrap_or_else(|| tasks::LEAD_NAME.to_owned());
        let paused = request.paused();
        let what = match (&paused, &parts.command, &parts.subject) {
            (Some(paused), _, _) => paused.clone(),
            (None, None, Some(subject)) => format!("{who} {} {subject}", parts.verb),
            _ => format!("{who} {}", parts.verb),
        };
        let deleting = parts.verb == "wants to delete";
        // Always allow needs more room than a row has.
        let offers: Vec<&Offer> = request.offers.iter().filter(|offer| offer.answer != Some(Answer::AlwaysAllow)).collect();
        let answer = |offer: &Offer, cx: &mut Context<Self>| {
            let (session, id, offer) = (task.session.clone(), request.id.clone(), offer.clone());
            let button =
                Btn::new(SharedString::from(format!("{}-{}-{}", offer.label, task.session.entity_id(), request.id)), offer.label.clone())
                    .compact();
            let button = if offer.primary { button.primary() } else { button };
            if offer.does == Does::Open {
                button.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open(session.clone(), window, cx)))
            } else {
                button.on_click(move |_, _, cx| {
                    tasks::offers::send(&session, &id, &offer, cx);
                })
            }
        };
        // The first answer on the left (Deny, Stop), unless See files is
        // there (6110) or it is the only one.
        let left = (!deleting && offers.len() > 1).then(|| answer(offers[0], cx));
        let right: Vec<Btn> = offers[usize::from(left.is_some())..].iter().map(|offer| answer(offer, cx)).collect();
        let paused_card = paused.is_some();
        let files = task.session.clone();
        v_flex()
            .w_full()
            .gap(px(7.))
            .pt(px(8.))
            .px(px(9.))
            .pb(px(9.))
            .rounded(px(7.))
            .bg(with_alpha(t.yellow, 0x12))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x47))
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(if paused_card { t.yellow } else { t.text_secondary })
                    .child(SharedString::from(what)),
            )
            .children(parts.command.map(|command| {
                div()
                    .w_full()
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(5.))
                    .bg(t.shade(0x4d))
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(t.text)
                    .child(SharedString::from(tasks::command_shown(&command)))
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .line_height(px(14.))
                    .when(deleting, |this| {
                        this.child(
                            Btn::new(SharedString::from(format!("see-files-{}-{}", task.session.entity_id(), request.id)), "See files")
                                .compact()
                                .on_click(move |_, window, cx| crate::pages::changes::review_task(files.clone(), None, window, cx)),
                        )
                    })
                    .children(left)
                    .child(div().flex_1())
                    .children(right),
            )
            .into_any_element()
    }

    /// A request on its own (the roomy list's NEEDS YOU): "👁 Reviewer
    /// wants to run a command  now", the command, Deny / Always allow /
    /// Allow; a pause "Paused: …" with its own answers.
    fn render_ask(&self, task: &TaskSummary, request: &tasks::Request, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let parts = tasks::request_parts(&request.title, request.detail.as_deref());
        let role = parts
            .agent
            .as_deref()
            .and_then(|name| tasks::find_agent(task.session.read(cx).subagents(), name).map(tasks::agent_role))
            .unwrap_or(Role::Ai);
        let what = match (request.paused(), &parts.command, &parts.subject) {
            (Some(paused), _, _) => paused,
            (None, Some(_), _) => format!("{} a command", parts.verb),
            (None, None, Some(subject)) => format!("{} {subject}", parts.verb),
            (None, None, None) => parts.verb.to_string(),
        };
        let age = tasks::age(task.last_activity.elapsed(), false);
        let list = cx.entity().downgrade();
        let answer = |offer: &Offer| {
            let (session, request, offer, list) = (task.session.clone(), request.id.clone(), offer.clone(), list.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                cx.stop_propagation();
                match offer.does {
                    Does::Open => {
                        let _ = list.update(cx, |list, cx| list.open(session.clone(), window, cx));
                    }
                    Does::Send(_) => {
                        // Always allow opens its menu in the task, to pick
                        // how far it goes.
                        if offer.answer == Some(Answer::AlwaysAllow) && crate::approvals::open_always(&session, &request, cx) {
                            let _ = list.update(cx, |list, cx| list.open(session.clone(), window, cx));
                        } else {
                            tasks::offers::send(&session, &request, &offer, cx);
                        }
                    }
                }
            }
        };
        let slug = |offer: &Offer| -> String {
            match (offer.answer, &offer.does) {
                (Some(Answer::Deny), _) => "deny".into(),
                (Some(Answer::AlwaysAllow), _) => "always".into(),
                (Some(Answer::Allow), _) => "allow".into(),
                (None, Does::Send(option)) => option.to_string(),
                (None, Does::Open) => "open".into(),
            }
        };
        let mut answers = h_flex().w_full().gap(px(8.));
        // The first answer on the left (Deny, Stop), the rest right; a lone
        // one right.
        if request.offers.len() < 2 {
            answers = answers.child(div().flex_1());
        }
        for (ix, offer) in request.offers.iter().enumerate() {
            let id = SharedString::from(format!("ask-{}-{}-{}", slug(offer), task.session.entity_id(), request.id));
            if offer.answer == Some(Answer::AlwaysAllow) {
                let hover = t.text;
                answers = answers.child(
                    div()
                        .id(id)
                        .control(accesskit::Role::Button, "Always allow", t)
                        .text_size(px(12.))
                        .text_color(t.text_secondary)
                        .cursor_pointer()
                        .hover(move |this| this.text_color(hover))
                        .child(offer.label.clone())
                        .on_click(answer(offer)),
                );
                continue;
            }
            let button = Btn::new(id, offer.label.clone()).tall();
            answers = answers.child(if offer.primary { button.primary() } else { button.outline() }.on_click(answer(offer)));
            if ix == 0 && request.offers.len() > 1 {
                answers = answers.child(div().flex_1());
            }
        }
        let session = task.session.clone();
        v_flex()
            .id(SharedString::from(format!("task-ask-{}-{}", task.session.entity_id(), request.id)))
            .control(accesskit::Role::Button, format!("Open task: {}", task.title), t)
            .w_full()
            .gap(px(8.))
            .py(px(10.))
            .px(px(12.))
            .rounded(px(9.))
            .bg(with_alpha(t.yellow, 0x0f))
            .border_1()
            .border_color(with_alpha(t.yellow, 0x4d))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open(session.clone(), window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .line_height(px(15.))
                    .child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, t))
                    .child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(role.label()))
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(SharedString::from(what)))
                    .child(div().flex_1())
                    .child(div().flex_none().text_size(px(11.)).text_color(t.text_muted).child(SharedString::from(age))),
            )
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
                    .child(SharedString::from(tasks::command_shown(&command)))
            }))
            .child(answers)
            .into_any_element()
    }

    /// A task in the roomy list: its title ("you're in it" for the one the
    /// panel showed last), its steps and time ("2 of 4 steps · 6m") or time
    /// and cost, and a line per agent with how it stands.
    fn render_card(&self, task: &TaskSummary, current: bool, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (done, steps) = task.progress();
        let right = if steps > 0 {
            let time = tasks::spent(task.elapsed, None);
            format!("{done} of {steps} steps · {time}")
        } else {
            tasks::spent(task.elapsed, task.cost)
        };
        let needs = task.request.as_ref().and_then(|request| tasks::request_parts(&request.title, request.detail.as_deref()).agent);
        let title = h_flex()
            .w_full()
            .gap(px(6.))
            .line_height(px(16.))
            .pb(px(4.))
            .px(px(8.))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(t.text)
                    .child(task.title.clone()),
            )
            .when(current, |this| this.child(div().flex_none().text_size(px(11.5)).text_color(t.blue).child("you're in it")))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(SharedString::from(right)));
        let agents = task.agents.iter().map(|agent| {
            let asks = agent.activity.as_ref() == "needs you" || needs.as_deref() == Some(&*agent.name);
            let (activity, ink, dot) = if asks {
                (SharedString::new_static("needs you"), t.yellow, t.yellow)
            } else if agent.to_keep > 0 {
                (agent.activity.clone(), t.text_secondary, t.text_secondary)
            } else {
                let activity = match agent.activity.strip_prefix("waits for ") {
                    Some(role) => SharedString::from(format!("starts after {role}")),
                    None => agent.activity.clone(),
                };
                (activity, t.text_muted, t.text_faint)
            };
            h_flex()
                .w_full()
                .h(px(25.))
                .gap(px(8.))
                .px(px(8.))
                .rounded(px(6.))
                .child(role_icon(agent.role, if agent.role == Role::Worker { 13. } else { 15. }, t))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.text)
                        .child(SharedString::from(agent.name.clone())),
                )
                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(ink).child(activity))
                .child(div().flex_1())
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
        });
        let hover = t.surface_hover;
        let session = task.session.clone();
        // Held before it began: by Tasks at once, or by the budget. Or cut
        // off when dove closed, or paused by you, waiting for Resume.
        let held = if task.queued {
            Some(crate::ai::queue::label_of(&task.session, cx))
        } else if let Some(cut) = task.session.read(cx).interruption() {
            Some(cut.line())
        } else if tasks::budget::holds(&task.session, cx) {
            Some("Paused · budget reached".to_string())
        } else {
            (task.column == Column::Working && tasks::paused(&task.session, cx).all).then(|| "Paused by you".to_string())
        };
        v_flex()
            .id(SharedString::from(format!("task-card-{}", task.session.entity_id())))
            .control(accesskit::Role::Button, format!("Open task: {}", task.title), t)
            .w_full()
            .pt(px(8.))
            .px(px(4.))
            .pb(px(6.))
            .rounded(px(9.))
            .when(current, |this| this.bg(t.surface_subtle).border_1().border_color(with_alpha(t.blue, 0x59)))
            .when(!current, |this| this.hover(move |this| this.bg(hover)))
            .cursor_pointer()
            .child(title)
            .children(held.map(|line| div().px(px(8.)).text_size(px(12.)).text_color(t.text_muted).child(line)))
            .children(agents)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open(session.clone(), window, cx)))
            .into_any_element()
    }

    /// A task ready to review in the roomy list: "flaky watcher test  3
    /// files  +12 −3", Review.
    fn render_ready(&self, task: &TaskSummary, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let (review, session) = (task.session.clone(), task.session.clone());
        let hover = t.surface_hover;
        let files = match task.files {
            1 => "1 file".to_string(),
            n => format!("{n} files"),
        };
        h_flex()
            .id(SharedString::from(format!("task-ready-{}", task.session.entity_id())))
            .control(accesskit::Role::Button, format!("Open task: {}, ready to review", task.title), t)
            .w_full()
            .gap(px(8.))
            .py(px(6.))
            .pr(px(8.))
            .pl(px(12.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child(
                div().min_w_0().truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(task.title.clone()),
            )
            .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(SharedString::from(files)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!("+{} −{}", task.added, task.removed))),
            )
            .child(div().flex_1())
            .child(
                Btn::new(SharedString::from(format!("review-{}", task.session.entity_id())), "Review")
                    .outline()
                    .tall()
                    .on_click(move |_, window, cx| crate::pages::changes::review_task(review.clone(), None, window, cx)),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.open(session.clone(), window, cx)))
            .into_any_element()
    }

    /// The roomy list's rows: what waits on you (requests, then tasks that
    /// wait with nothing at work: cut off when dove closed, held for their
    /// Start), then tasks at work (those asking among them), ready to
    /// review, done today.
    fn roomy_rows(
        &self,
        all: &[TaskSummary],
        current: Option<&Entity<AgentSession>>,
        t: &Tokens,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let asking: Vec<(&TaskSummary, &tasks::Request)> = all.iter().filter_map(|task| Some((task, task.request.as_ref()?))).collect();
        let waiting: Vec<&TaskSummary> = all.iter().filter(|task| waits_idle(task)).collect();
        if !asking.is_empty() || !waiting.is_empty() {
            rows.push(roomy_section(format!("Needs you · {}", asking.len() + waiting.len()), t.yellow));
            for (task, request) in asking {
                rows.push(self.render_ask(task, request, t, cx));
            }
            for task in waiting {
                rows.push(self.render_card(task, current == Some(&task.session), t, cx));
            }
        }
        let at_work: Vec<&TaskSummary> =
            all.iter().filter(|task| matches!(task.column, Column::NeedsYou | Column::Working) && !waits_idle(task)).collect();
        if !at_work.is_empty() {
            rows.push(roomy_section(format!("Working · {}", at_work.len()), t.text_muted));
            for task in at_work {
                rows.push(self.render_card(task, current == Some(&task.session), t, cx));
            }
        }
        let ready: Vec<&TaskSummary> = all.iter().filter(|task| task.column == Column::ReadyToReview).collect();
        if !ready.is_empty() {
            rows.push(roomy_section(format!("Ready to review · {}", ready.len()), t.green));
            for task in ready {
                rows.push(self.render_ready(task, t, cx));
            }
        }
        let done: Vec<&TaskSummary> = all.iter().filter(|task| task.column == Column::Done).collect();
        if !done.is_empty() {
            rows.push(roomy_section(format!("Done today · {}", done.len()), t.text_muted));
            for task in done {
                rows.push(self.render_row(task, false, t, cx));
            }
        }
        rows
    }
}

/// The section heading: "NEEDS YOU · 2", and Clear for today's done tasks.
fn section(label: String, color: Hsla, clear: Option<AnyElement>) -> AnyElement {
    h_flex()
        .w_full()
        .gap(px(6.))
        .pt(px(12.))
        .px(px(6.))
        .pb(px(4.))
        .child(crate::kit::section_label(label, color))
        .child(div().flex_1())
        .children(clear)
        .into_any_element()
}

/// The roomy list's section heading (5001), padded 14,4,6,4.
fn roomy_section(label: String, color: Hsla) -> AnyElement {
    h_flex().w_full().gap(px(6.)).pt(px(14.)).px(px(4.)).pb(px(6.)).child(crate::kit::section_label(label, color)).into_any_element()
}

/// Whether `task` waits on you with nothing at work and no request: cut off
/// when dove closed (Resume), held for its Start, failed. It is listed under
/// Needs you, not Working, and the header doesn't count it as running.
pub(super) fn waits_idle(task: &TaskSummary) -> bool {
    waits_idle_as(task.column, task.request.is_some(), task.working_agents())
}

/// [`waits_idle`] for a task in `column` that `asks` (a request with a
/// card) with `working` agents at work.
fn waits_idle_as(column: Column, asks: bool, working: usize) -> bool {
    column == Column::NeedsYou && !asks && working == 0
}

/// Whether `task` finished today (local time).
fn today(task: &TaskSummary) -> bool {
    let finished = std::time::SystemTime::now() - task.last_activity.elapsed();
    chrono::DateTime::<chrono::Local>::from(finished).date_naive() == chrono::Local::now().date_naive()
}

impl Render for TasksList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let query = self.search.read(cx).value().to_string();
        // The panel's own project: a window behind another lists its own tasks.
        let all = match self.panel.upgrade() {
            Some(panel) => tasks::tasks_of(Some(panel.read(cx).deps.project.read(cx).root()), cx),
            None => tasks::tasks(cx),
        };
        let total = all.len();
        let shown: Vec<TaskSummary> = all.into_iter().filter(|task| tasks::matches(task, &query, cx)).collect();
        let current = self.panel.upgrade().and_then(|panel| panel.read(cx).last_task());
        // A few tasks: the roomy list, with no search.
        let roomy = total <= ROOMY_UP_TO;
        let mut rows: Vec<AnyElement> = if roomy { self.roomy_rows(&shown, current.as_ref(), &t, cx) } else { Vec::new() };
        for column in Column::ALL.into_iter().filter(|_| !roomy) {
            let in_column: Vec<&TaskSummary> = shown.iter().filter(|task| task.column == column).collect();
            let (today_done, earlier): (Vec<&TaskSummary>, Vec<&TaskSummary>) =
                if column == Column::Done { in_column.into_iter().partition(|task| today(task)) } else { (in_column, Vec::new()) };
            if today_done.is_empty() && earlier.is_empty() {
                continue;
            }
            let (label, color) = match column {
                Column::NeedsYou => ("Needs you", t.yellow),
                Column::Working => ("Working", t.text_muted),
                Column::ReadyToReview => ("Ready to review", t.green),
                Column::Done => ("Done today", t.text_muted),
            };
            let clear = (column == Column::Done && !today_done.is_empty()).then(|| {
                let sessions: Vec<Entity<AgentSession>> = today_done.iter().map(|task| task.session.clone()).collect();
                let hover = t.text;
                div()
                    .id("tasks-clear")
                    .control(accesskit::Role::Button, "Clear done today", &t)
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .cursor_pointer()
                    .hover(move |this| this.text_color(hover))
                    .child("Clear")
                    .on_click(move |_, _, cx| {
                        let store = AgentStore::global(cx);
                        for session in &sessions {
                            store.update(cx, |store, cx| store.close(session, cx));
                        }
                    })
                    .into_any_element()
            });
            if !today_done.is_empty() || column != Column::Done {
                rows.push(section(format!("{label} · {}", today_done.len()), color, clear));
            }
            for task in &today_done {
                let current = current.as_ref() == Some(&task.session);
                rows.push(self.render_row(task, current, &t, cx));
            }
            if !earlier.is_empty() {
                if self.show_earlier {
                    rows.push(section(format!("Earlier · {}", earlier.len()), t.text_muted, None));
                    for task in &earlier {
                        rows.push(self.render_row(task, false, &t, cx));
                    }
                } else {
                    rows.push(
                        h_flex()
                            .id("tasks-earlier")
                            .control(accesskit::Role::Button, format!("Show {} earlier tasks", earlier.len()), &t)
                            .gap(px(6.))
                            .p(px(10.))
                            .cursor_pointer()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(t.blue)
                                    .child(SharedString::from(format!("Show {} earlier tasks", earlier.len()))),
                            )
                            .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.blue))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.show_earlier = true;
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
            }
        }
        v_flex()
            .size_full()
            .when(!roomy, |this| {
                this.child(
                    super::column().flex_none().pt(px(8.)).px(px(10.)).pb(px(2.)).child(
                        h_flex()
                            .w_full()
                            .h(px(28.))
                            .gap(px(7.))
                            .pl(px(9.))
                            .pr(px(10.))
                            .rounded(px(7.))
                            .bg(t.surface_subtle)
                            .border_1()
                            .border_color(t.border_subtle)
                            .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                            .child(div().flex_1().min_w_0().child(Input::new(&self.search).appearance(false).text_size(px(12.5))))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(11.5))
                                    .text_color(t.text_faint)
                                    .child(SharedString::from(format!("{total} total"))),
                            ),
                    ),
                )
            })
            .child(
                div().id("tasks-list").flex_1().min_h_0().w_full().overflow_y_scroll().track_scroll(&self.scroll).child(
                    super::column()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .when(roomy, |this| this.px(px(10.)).pb(px(6.)))
                        .when(!roomy, |this| this.px(px(8.)).pb(px(8.)))
                        .children(rows),
                ),
            )
    }
}

#[cfg(test)]
mod waits_tests {
    use super::{Column, waits_idle_as};

    #[test]
    fn a_task_cut_off_waits_under_needs_you_not_working() {
        assert!(waits_idle_as(Column::NeedsYou, false, 0), "interrupted when dove closed: nothing at work");
        assert!(!waits_idle_as(Column::NeedsYou, true, 1), "a request: its card asks, its task works");
        assert!(!waits_idle_as(Column::NeedsYou, false, 2), "agents still at work while one waits");
        assert!(!waits_idle_as(Column::Working, false, 0));
    }
}
