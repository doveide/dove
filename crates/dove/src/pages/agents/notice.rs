//! "While you are in another tab": a task that needs you shows a small
//! notice in the corner, with the same buttons as its card. Open task
//! takes you to it on the Agents board.

use std::collections::HashSet;
use std::sync::Arc;

use dove_agents::Approval;
use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::board;
use crate::{
    actions::ShowAgentsView,
    agents::AgentSession,
    kit::{Btn, IconBtn, Role, role_icon},
    tasks::{self, Answer, Column},
    theme::{tokens, with_alpha},
};

/// Requests whose notice was closed (×): they show on the board only.
#[derive(Default)]
struct Dismissed(HashSet<Arc<str>>);

impl Global for Dismissed {}

/// The task Open task asked the board to open; the board takes it.
#[derive(Default)]
pub(super) struct OpenRequest(pub Option<Entity<AgentSession>>);

impl Global for OpenRequest {}

/// The past task (its chat id) Ctrl K `#` asked the board to reopen; the
/// board takes it once it has read the project's past tasks.
#[derive(Default)]
pub(super) struct OpenPastRequest(pub Option<Arc<str>>);

impl Global for OpenPastRequest {}

/// Show the Agents view with the past task `chat` reopened in its right
/// column, as clicking its done card does (Ctrl K `#`).
pub fn open_past(chat: Arc<str>, window: &mut Window, cx: &mut App) {
    cx.default_global::<OpenPastRequest>().0 = Some(chat);
    window.dispatch_action(Box::new(ShowAgentsView), cx);
    cx.refresh_windows();
}

/// Show the Agents view with `session`'s task open in its right column
/// (the notice's Open task, the agents panel's "Open in Agents").
pub fn open_task(session: Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    cx.default_global::<OpenRequest>().0 = Some(session);
    window.dispatch_action(Box::new(ShowAgentsView), cx);
    cx.refresh_windows();
}

/// The notice of the newest request waiting on you, drawn over the window
/// while `away` (any view but the Agents board). `shown`: the task the open
/// agents panel shows, whose request it answers itself. `beside`: how much
/// of the window's right edge the agents panel (or its rail) takes, which
/// the notice keeps clear of.
pub fn needs_you_notice(away: bool, shown: Option<EntityId>, beside: Pixels, cx: &mut App) -> Option<AnyElement> {
    if !away {
        return None;
    }
    let dismissed = cx.try_global::<Dismissed>();
    let task = tasks::tasks(cx)
        .into_iter()
        .filter(|task| task.column == Column::NeedsYou && Some(task.session.entity_id()) != shown)
        .find(|task| task.request.as_ref().is_some_and(|request| !dismissed.is_some_and(|dismissed| dismissed.0.contains(&request.id))))?;
    let session = task.session.clone();
    // The request the task summary names (a wait that retries by itself is
    // none), not merely its first approval.
    let named = task.request.as_ref()?.id.clone();
    let approval: Approval = session.read(cx).approvals().find(|approval| approval.id == named)?.clone();
    let t = tokens(cx);
    let parts = tasks::request_parts(&approval.title, approval.detail.as_deref());
    let role = match &parts.agent {
        Some(name) => tasks::role_of(session.read(cx), name),
        None if task.agents.len() == 1 => task.agents[0].role,
        None => Role::Ai,
    };
    let ask = board::ask(role.label(), &parts);
    // A run's own pause (a server not responding, Ask me, a spend limit)
    // has its answers in the run, where they say what they do: here only
    // Open task, never an Allow that silently restarts something.
    let mine = crate::flow_runs::is_mine(&approval);
    let allow = !mine && tasks::option_for(&approval, Answer::Allow).is_some();
    let deny = !mine && tasks::option_for(&approval, Answer::Deny).is_some();
    let request = approval.id.clone();
    let (open, allow_session, deny_session) = (session.clone(), session.clone(), session.clone());
    let (allow_request, deny_request, close_request) = (request.clone(), request.clone(), request.clone());
    Some(
        div()
            .absolute()
            .right(beside + px(16.))
            // 43703: 16px in from the right (of the agents panel when it
            // is beside or over the editor), its bottom 69px above the
            // window's (the status bar and 41px more).
            .bottom(crate::shell::status_bar::HEIGHT + px(41.))
            .child(
                div()
                    .id("needs-you-notice")
                    .occlude()
                    .flex()
                    .flex_col()
                    .w(px(340.))
                    .gap(px(9.))
                    .py(px(12.))
                    .px(px(14.))
                    .rounded(px(12.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(with_alpha(t.yellow, 0x59))
                    .shadow(vec![t.as_ref().drop_shadow(14., 36., 0xb0)])
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(div().size(px(7.)).rounded_full().bg(t.yellow))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(format!("{} needs you", task.title)),
                            )
                            .child(
                                IconBtn::new("close-notice", IconName::X)
                                    .name("Dismiss")
                                    .size(18., 16.)
                                    .radius(4.)
                                    .on_click(move |_, _, cx| {
                                        cx.default_global::<Dismissed>().0.insert(close_request.clone());
                                        cx.refresh_windows();
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(role_icon(role, 15., &t))
                            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(t.text_secondary).child(ask.line)),
                    )
                    .when_some(ask.command, |this, command| {
                        this.child(
                            div()
                                .w_full()
                                .py(px(5.))
                                .px(px(8.))
                                .rounded(px(6.))
                                .bg(with_alpha(t.well_bg, 0x40))
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text)
                                .child(command),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(Btn::new("notice-open", "Open task").on_click(move |_, window, cx| open_task(open.clone(), window, cx)))
                            .child(div().flex_1())
                            .when(deny, |this| {
                                this.child(Btn::new("notice-deny", "Deny").on_click(move |_, _, cx| {
                                    tasks::answer(&deny_session, &deny_request, Answer::Deny, cx);
                                }))
                            })
                            .when(allow, |this| {
                                this.child(Btn::new("notice-allow", "Allow").primary().on_click(move |_, _, cx| {
                                    tasks::answer(&allow_session, &allow_request, Answer::Allow, cx);
                                }))
                            }),
                    ),
            )
            .into_any_element(),
    )
}
