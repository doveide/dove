//! "While you are in another tab": a task that needs you shows a small
//! notice in the corner, with the answers every place offers for what it
//! waits on ([`tasks::offers`]). Open task takes you to it on the Agents
//! board.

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
    tasks::{self, Answer, Column, Does},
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
/// (the notice's Open task, the agents panel's "Open in Agents"). Switches to
/// `session`'s project first when it belongs to another project.
pub fn open_task(session: Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    let cwd = session.read(cx).cwd().to_path_buf();
    let in_current = crate::projects::window_root(window, cx).is_none_or(|root| tasks::in_project(&root)(&cwd));
    if !in_current {
        let target = crate::projects::open_roots(cx).into_iter().find(|root| tasks::in_project(root)(&cwd)).unwrap_or(cwd);
        crate::projects::open_project(target, window, cx);
    }
    cx.default_global::<OpenRequest>().0 = Some(session);
    window.dispatch_action(Box::new(ShowAgentsView), cx);
    cx.refresh_windows();
}

/// Whether a waiting task should raise the corner notice: tasks in another
/// project always raise it (the current project's board never shows them);
/// tasks in the current project raise it while `away` from the Agents board.
fn show_for_project(same_project: bool, away: bool) -> bool {
    !same_project || away
}

/// The notice's heading: names the project when the task is in another one.
fn notice_heading(task_title: &str, other_project: Option<&str>) -> String {
    match other_project.filter(|name| !name.is_empty()) {
        Some(project) => format!("{project} · {task_title} needs you"),
        None => format!("{task_title} needs you"),
    }
}

/// The request whose notice the pointer is over.
#[derive(Default)]
struct UnderPointer(Option<Arc<str>>);

impl Global for UnderPointer {}

/// The notice of the newest request waiting on you — in the project at `root`
/// while `away` (any view but the Agents board), or in any other project from
/// any view. `shown`: the task the open agents panel shows, whose request it
/// answers itself. `beside`: how much of the window's right edge the agents
/// panel (or its rail) takes, which the notice keeps clear of.
pub fn needs_you_notice(root: &std::path::Path, away: bool, shown: Option<EntityId>, beside: Pixels, cx: &mut App) -> Option<AnyElement> {
    let dismissed = cx.try_global::<Dismissed>();
    let here = tasks::in_project(root);
    let waiting: Vec<_> = tasks::all_tasks(cx)
        .into_iter()
        .filter(|task| task.column == Column::NeedsYou && Some(task.session.entity_id()) != shown)
        .filter(|task| show_for_project(here(task.session.read(cx).cwd()), away))
        .filter(|task| task.request.as_ref().is_some_and(|request| !dismissed.is_some_and(|dismissed| dismissed.0.contains(&request.id))))
        .collect();
    // Under the pointer the notice keeps the request it shows: a newer one
    // never slides under a click.
    let held = cx.try_global::<UnderPointer>().and_then(|under| under.0.clone());
    let at = waiting.iter().position(|task| task.request.as_ref().map(|request| &request.id) == held.as_ref()).unwrap_or(0);
    let task = waiting.into_iter().nth(at)?;
    let session = task.session.clone();
    let other_project = {
        let cwd = session.read(cx).cwd();
        (!here(cwd)).then(|| {
            let owner = crate::projects::open_roots(cx).into_iter().find(|project| tasks::in_project(project)(cwd));
            let path = owner.as_deref().unwrap_or(cwd);
            path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
        })
    };
    let heading = notice_heading(&task.title, other_project.as_deref());
    let named = task.request.as_ref()?;
    let approval: Approval = session.read(cx).approvals().find(|approval| approval.id == named.id)?.clone();
    let t = tokens(cx);
    let parts = tasks::request_parts(&approval.title, approval.detail.as_deref());
    let role = match &parts.agent {
        Some(name) => tasks::role_of(session.read(cx), name),
        None if task.agents.len() == 1 => task.agents[0].role,
        None => Role::Ai,
    };
    let mut ask = board::ask(role.label(), &parts);
    // A pause says what it stopped, and offers its own answers: never an
    // Allow that a guard reads as Stop or that silently restarts a server.
    if let Some(paused) = named.paused() {
        ask.line = paused;
        ask.command = None;
    }
    let request = approval.id.clone();
    let buttons: Vec<Btn> = named
        .offers
        .iter()
        .filter(|offer| offer.does != Does::Open && offer.answer != Some(Answer::AlwaysAllow))
        .map(|offer| {
            let (session, request, offer) = (session.clone(), request.clone(), offer.clone());
            // A permission's keep their ids (notice-allow, notice-deny).
            let id = match (&offer.answer, &offer.does) {
                (Some(Answer::Allow), _) => "notice-allow".to_owned(),
                (Some(Answer::Deny), _) => "notice-deny".to_owned(),
                (_, Does::Send(option)) => format!("notice-{option}"),
                (_, Does::Open) => "notice-answer".to_owned(),
            };
            let button = Btn::new(SharedString::from(id), offer.label.clone());
            let button = if offer.primary { button.primary() } else { button };
            button.on_click(move |_, _, cx| {
                tasks::offers::send(&session, &request, &offer, cx);
            })
        })
        .collect();

    let open = session.clone();
    let close_request = request.clone();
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
                    .on_hover({
                        let request = request.clone();
                        move |hovered: &bool, _, cx| cx.default_global::<UnderPointer>().0 = hovered.then(|| request.clone())
                    })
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
                                    .child(heading),
                            )
                            .child(IconBtn::new("close-notice", IconName::X).name("Dismiss").size(18., 16.).radius(4.).on_click(
                                move |_, _, cx| {
                                    cx.default_global::<Dismissed>().0.insert(close_request.clone());
                                    cx.refresh_windows();
                                },
                            )),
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
                                .child(tasks::command_shown(&command)),
                        )
                    })
                    .map(|this| {
                        let open = Btn::new("notice-open", "Open task").on_click(move |_, window, cx| open_task(open.clone(), window, cx));
                        if buttons.len() < 3 {
                            return this.child(div().flex().items_center().gap(px(6.)).child(open).child(div().flex_1()).children(buttons));
                        }
                        // A guard's three answers fill the line, as on its card
                        // (Stop · Change approach · Continue): Open task goes under.
                        let mut buttons = buttons.into_iter();
                        this.child(div().flex().items_center().gap(px(6.)).children(buttons.next()).child(div().flex_1()).children(buttons))
                            .child(div().flex().child(open))
                    }),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::{notice_heading, show_for_project};

    #[test]
    fn other_projects_always_raise_a_needs_you_notice() {
        assert!(show_for_project(false, false), "another project's request shows even on Agents board");
        assert!(show_for_project(false, true), "another project's request shows away from Agents board");
        assert!(!show_for_project(true, false), "current project's Agents board already shows its own");
        assert!(show_for_project(true, true), "current project's request shows when away from board");
    }

    #[test]
    fn heading_names_other_project_when_cross_project() {
        assert_eq!(notice_heading("build tetris", Some("tetris-wasm")), "tetris-wasm · build tetris needs you");
        assert_eq!(notice_heading("build tetris", None), "build tetris needs you");
    }
}
