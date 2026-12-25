//! Several requests waiting (sheet 149755): the status bar's "3 need you"
//! opens them all, across tasks — who asks in which task and since when,
//! what, and Open / Deny / Allow once (Delete, Install, Push…) to answer
//! without switching tasks. A task that waits on you with no request card
//! (a guard's pause, a paused tool, a question in its chat) gets an Open
//! row, with the pause's own answers ([`crate::tasks::offers`]), so the
//! popover lists as many rows as the status bar counts ([`cards_or_one`]).

use std::{collections::HashSet, sync::Arc};

use dove_agents::{Approval, RequestKind};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ago, asker, short};
use crate::{
    agents::{AgentSession, AgentStore},
    kit::{Role, dot, role_icon},
    tasks::{Answer, Column, Does, Offer, TaskSummary},
    theme::tokens,
};

/// What a task adds to the "need you" count: its requests with a card, or
/// one when it waits on you without any (shown as an Open row).
pub fn cards_or_one(session: &AgentSession, column: Column) -> usize {
    let cards = session.approvals().filter(|approval| super::has_card(approval)).count();
    if cards == 0 && column == Column::NeedsYou { 1 } else { cards }
}

/// Every request of the project's tasks that has a card, oldest task first.
pub fn needs(cx: &App) -> Vec<(Entity<AgentSession>, Approval)> {
    let shown: HashSet<EntityId> = crate::tasks::tasks(cx).iter().map(|task| task.session.entity_id()).collect();
    AgentStore::global(cx)
        .read(cx)
        .sessions()
        .iter()
        .filter(|session| shown.contains(&session.entity_id()))
        .flat_map(|session| {
            session
                .read(cx)
                .approvals()
                .filter(|approval| super::has_card(approval))
                .map(|approval| (session.clone(), approval.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// The popover: "3 need you · across 2 tasks" over a row per request,
/// then a row per task waiting on you without one. Open shows the task.
pub fn render_needs(cx: &App) -> AnyElement {
    let t = tokens(cx);
    let needs = needs(cx);
    let others: Vec<TaskSummary> = crate::tasks::tasks(cx)
        .into_iter()
        .filter(|task| task.column == Column::NeedsYou && !task.session.read(cx).approvals().any(super::has_card))
        .collect();
    let first_other = needs.len();
    let tasks: HashSet<EntityId> =
        needs.iter().map(|(session, _)| session.entity_id()).chain(others.iter().map(|task| task.session.entity_id())).collect();
    let count = needs.len() + others.len();
    let mut card = div()
        .id("needs-popover")
        .flex()
        .flex_col()
        .w(px(380.))
        .rounded(px(12.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .gap(px(7.))
                .py(px(10.))
                .px(px(12.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(dot(t.yellow).size(px(7.)))
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.text)
                        .child(if count == 1 { "1 needs you".to_owned() } else { format!("{count} need you") }),
                )
                .child(div().flex_1())
                .when(tasks.len() > 1, |this| {
                    this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(format!("across {} tasks", tasks.len())))
                }),
        );
    for (ix, (session, approval)) in needs.into_iter().enumerate() {
        let Some(request) = approval.request.as_deref().cloned() else { continue };
        let (role, name) = asker(&session, &approval, cx);
        let since = super::waited_so_far(&session, &approval, cx).map_or_else(|| "just now".to_owned(), ago);
        let task = crate::tasks::title(session.read(cx));
        let (verb, what) = short(&request);
        // A command shows whole, its words wrapping; one of more lines than
        // the row shows is answered in its task.
        let command = crate::tasks::request_parts(&approval.title, approval.detail.as_deref()).command;
        let whole = command.as_ref().is_none_or(|command| !command.contains('\n'));
        let what = command.as_deref().map(crate::tasks::command_shown).or(what);
        let go = match request.kind {
            RequestKind::Delete => "Delete",
            RequestKind::Install => "Install",
            RequestKind::Push => "Push",
            _ => "Allow once",
        };
        let last = ix + 1 == count;
        // Buttons keyed by the request, not its row: a list that changes
        // under a click never moves another request under it.
        let key = format!("{}-{}", session.entity_id(), approval.id);
        let (deny, allow, show) = ((session.clone(), approval.clone()), (session.clone(), approval.clone()), session.clone());
        let button = |id: String, label: &'static str| {
            let hover = t.surface_hover;
            div()
                .id(SharedString::from(id))
                .py(px(3.))
                .px(px(10.))
                .rounded(px(6.))
                .border_1()
                .border_color(t.border_strong)
                .text_size(px(12.))
                .line_height(px(15.))
                .text_color(t.text)
                .cursor_pointer()
                .hover(move |this| this.bg(hover))
                .child(label)
        };
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .py(px(9.))
                .px(px(10.))
                .when(!last, |this| this.border_b_1().border_color(t.border_subtle))
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, &t))
                        .child(div().text_size(px(12.)).line_height(px(15.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(task.to_string()))
                        .child(div().flex_1())
                        .child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(since)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(div().flex_none().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(verb))
                        .children(what.map(|what| {
                            div()
                                .min_w_0()
                                .py(px(1.))
                                .px(px(5.))
                                .rounded(px(4.))
                                .bg(t.shade(0x4d))
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(t.text)
                                .child(what)
                        })),
                )
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(div().flex_1())
                        .child(
                            button(format!("needs-open-{key}"), "Open")
                                .on_click(move |_, window, cx| crate::panes::agents_panel::open_task(show.clone(), window, cx)),
                        )
                        .child(
                            button(format!("needs-deny-{key}"), "Deny").on_click(move |_, _, cx| super::deny(&deny.0, &deny.1, None, cx)),
                        )
                        .when(whole, |this| {
                            this.child(
                                div()
                                    .id(SharedString::from(format!("needs-allow-{key}")))
                                    .py(px(3.))
                                    .px(px(9.))
                                    .rounded(px(6.))
                                    .bg(t.primary)
                                    .text_size(px(12.))
                                    .line_height(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.on_primary)
                                    .cursor_pointer()
                                    .hover(|this| this.opacity(0.88))
                                    .child(go)
                                    .on_click(move |_, _, cx| super::allow(&allow.0, &allow.1, cx)),
                            )
                        }),
                ),
        );
    }
    for (ix, task) in others.into_iter().enumerate() {
        let role = task.agents.iter().find(|agent| agent.needs_you).map_or(Role::Ai, |agent| agent.role);
        // A pause says what it stopped ("Paused: same failing command
        // ×3"); a question waits in the chat.
        let what = match &task.request {
            Some(request) => match (
                request.paused(),
                crate::panes::agent::guard_countdown_label(request.expires_at, crate::panes::agent::guard_now_ms()),
            ) {
                (Some(paused), Some(countdown)) => format!("{paused} · {countdown}"),
                (Some(paused), None) => paused,
                (None, _) => crate::palette::request_label(role, request),
            },
            None => "Waiting for your answer".to_owned(),
        };
        // A pause's own answers (Stop · Change approach · Continue), as
        // every place offers them, and Allow when the row names the whole
        // command; anything else is answered in the task.
        let answers: Vec<(Arc<str>, Offer)> = task
            .request
            .iter()
            .flat_map(|request| {
                let fits = crate::tasks::fits_a_line(request);
                request
                    .offers
                    .iter()
                    .filter(move |offer| {
                        offer.does != Does::Open
                            && offer.answer != Some(Answer::AlwaysAllow)
                            && (fits || offer.answer != Some(Answer::Allow))
                    })
                    .map(move |offer| (request.id.clone(), offer.clone()))
            })
            .collect();
        let since = ago(task.last_activity.elapsed());
        let last = first_other + ix + 1 == count;
        let show = task.session.clone();
        let hover = t.surface_hover;
        let open = div()
            .id(SharedString::from(format!("needs-open-task-{}", task.session.entity_id())))
            .flex_none()
            .py(px(3.))
            .px(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(t.border_strong)
            .text_size(px(12.))
            .line_height(px(15.))
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |this| this.bg(hover))
            .child("Open")
            .on_click(move |_, window, cx| crate::panes::agents_panel::open_task(show.clone(), window, cx));
        let head = h_flex().w_full().gap(px(6.)).child(role_icon(role, if role == Role::Worker { 13. } else { 15. }, &t)).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .line_height(px(15.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(role.label()),
                        )
                        .child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(task.title.clone()))
                        .child(div().flex_1())
                        .child(div().flex_none().text_size(px(11.)).text_color(t.text_faint).child(since)),
                )
                .child(div().min_w_0().text_size(px(12.)).line_height(px(15.)).text_color(t.text_secondary).child(what)),
        );
        let row =
            div().flex().flex_col().gap(px(6.)).py(px(9.)).px(px(10.)).when(!last, |this| this.border_b_1().border_color(t.border_subtle));
        card = card.child(if answers.is_empty() {
            row.child(head.child(open))
        } else {
            let entity = task.session.entity_id();
            let buttons = answers.into_iter().map(|(approval, offer)| {
                let session = task.session.clone();
                let slug = match &offer.does {
                    Does::Send(option) => option.to_string(),
                    Does::Open => String::new(),
                };
                let answer = div()
                    .id(SharedString::from(format!("needs-answer-{entity}-{slug}")))
                    .flex_none()
                    .py(px(3.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .cursor_pointer()
                    .child(offer.label.clone());
                let answer = if offer.primary {
                    answer.bg(t.primary).font_weight(FontWeight::SEMIBOLD).text_color(t.on_primary).hover(|this| this.opacity(0.88))
                } else {
                    answer.border_1().border_color(t.border_strong).text_color(t.text).hover(move |this| this.bg(hover))
                };
                answer.on_click(move |_, _, cx| {
                    crate::tasks::offers::send(&session, &approval, &offer, cx);
                })
            });
            row.child(head).child(h_flex().w_full().gap(px(6.)).child(div().flex_1()).child(open).children(buttons))
        });
    }
    card.into_any_element()
}

/// What a guard's pause stopped, from its request's title ("Guard · Same
/// failing command: same failing command ×3", maybe after "[Worker] "):
/// "same failing command ×3".
pub fn guard_pause(title: &str) -> Option<&str> {
    let title = title.strip_prefix('[').and_then(|rest| rest.split_once("] ")).map_or(title, |(_, title)| title);
    let rest = title.strip_prefix("Guard · ")?;
    Some(rest.split_once(": ").map_or(rest, |(_, summary)| summary).trim())
}

#[cfg(test)]
mod tests {
    use super::guard_pause;

    #[test]
    fn a_guard_pause_reads_as_what_it_stopped() {
        assert_eq!(guard_pause("Guard · Same failing command: same failing command ×3"), Some("same failing command ×3"));
        assert_eq!(guard_pause("[Worker] Guard · Same call repeated: read gutter.rs ×4"), Some("read gutter.rs ×4"));
        // Any other request is the agent's own.
        assert_eq!(guard_pause("$ cargo bench -p dove-git gutter"), None);
    }
}
