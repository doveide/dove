//! The working agent's caret ("Dove IDE · Code view", "Editor · more
//! interactions" Hover Worker's cursor): where an agent is writing in this
//! file, a 2px caret in its role's colour at the end of the line with a
//! flag naming it ("Worker"). Hovering the flag opens a card: what the
//! agent is doing, its step of the task, and Follow (keep its line in
//! view), Pause (or Resume) and Open chat.
//!
//! The place is the session's current edit when it is in this file, else
//! the end of the agent's latest change here.

use std::{sync::Arc, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, input::RopeExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::FilePanel;
use crate::{
    agents::AgentSession,
    chrome::quick_fix::lower_first,
    kit::{Role, role_icon},
    tasks,
    theme::{Tokens, tokens},
};

/// How long the card stays after the pointer leaves the flag, to cross
/// the gap to it.
const LINGER: Duration = Duration::from_millis(200);

/// The agent at work in the file, and where.
#[derive(Clone)]
pub(super) struct AtWork {
    session: Entity<AgentSession>,
    pub(super) agent: Arc<str>,
    role: Role,
    /// 0-based buffer line.
    line: usize,
    paused: bool,
}

#[derive(Default)]
pub(super) struct AgentCaret {
    flag_hovered: bool,
    card_hovered: bool,
    /// Keep the agent's line in view.
    following: bool,
    /// The line last scrolled to while following.
    followed: Option<usize>,
    closing: Option<Task<()>>,
}

impl FilePanel {
    /// How many of `agent`'s changes (hunks) in this file wait to be kept
    /// or undone: "2 changes waiting for you" on its tab (18697).
    pub(crate) fn agent_changes_of(&self, agent: &str) -> usize {
        self.agent_changes.hunks().iter().filter(|hunk| &*hunk.agent == agent).count()
    }

    /// The name of the agent writing in this file (or paused there).
    pub(super) fn agent_at_work_name(&self, cx: &mut App) -> Option<Arc<str>> {
        self.agent_at_work(cx).map(|at| at.agent)
    }

    /// The agent writing in this file (or paused there) and its line.
    pub(super) fn agent_at_work(&self, cx: &mut App) -> Option<AtWork> {
        for in_file in tasks::agents_in_file(&self.path, cx) {
            let paused = tasks::paused(&in_file.session, cx).holds(&in_file.agent);
            let working =
                in_file.session.read(cx).subagents().iter().any(|sub| {
                    sub.id == in_file.agent && matches!(sub.status, dove_agents::Status::Working | dove_agents::Status::NeedsYou)
                });
            if !working && !paused {
                continue;
            }
            let current = in_file
                .session
                .read(cx)
                .work()
                .current()
                .filter(|current| current.path == self.path)
                .and_then(|current| current.line)
                .map(|line| line.saturating_sub(1) as usize);
            let latest = self
                .agent_changes
                .hunks()
                .iter()
                .filter(|hunk| hunk.agent == in_file.agent && !hunk.placed.lines.is_empty())
                .map(|hunk| hunk.placed.lines.end - 1)
                .max();
            let Some(line) = current.or(latest) else { continue };
            return Some(AtWork { session: in_file.session.clone(), agent: in_file.agent.clone(), role: in_file.role, line, paused });
        }
        None
    }

    fn hover_flag(&mut self, hovered: bool, card: bool, cx: &mut Context<Self>) {
        if card {
            self.caret.card_hovered = hovered;
        } else {
            self.caret.flag_hovered = hovered;
        }
        if hovered {
            self.caret.closing = None;
            cx.notify();
            return;
        }
        self.caret.closing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINGER).await;
            let _ = this.update(cx, |this, cx| {
                this.caret.closing = None;
                cx.notify();
            });
        }));
    }

    /// While following: scroll the agent's line into view when it moves.
    pub(super) fn follow_agent(&mut self, cx: &mut Context<Self>) {
        if !self.caret.following {
            return;
        }
        let Some(at) = self.agent_at_work(cx) else {
            self.caret.following = false;
            self.caret.followed = None;
            return;
        };
        if self.caret.followed == Some(at.line) {
            return;
        }
        self.caret.followed = Some(at.line);
        let line_height = tokens(cx).editor_line_height;
        self.editor.update(cx, |editor, cx| {
            let start = editor.text().line_start_offset(at.line);
            let shown = editor.range_to_bounds(&(start..start)).is_some_and(|line| {
                let view = editor.input_bounds();
                line.top() >= view.top() && line.bottom() <= view.bottom()
            });
            if !shown {
                // A third of the view above it.
                let top = (at.line as f32 - 8.).max(0.) * f32::from(line_height);
                let offset = editor.scroll_offset();
                editor.set_scroll_offset(point(offset.x, px(-top)), cx);
            }
        });
    }

    /// The caret and its flag, and the card while the flag is hovered.
    /// While an agent writes here its line's number is the bright one, not
    /// the cursor's (every editor frame lights L44, the Worker's line).
    pub(super) fn render_agent_caret(&self, at: Option<AtWork>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = (self.load_error.is_none() && !self.rendered).then_some(at).flatten();
        let bright = at.as_ref().map(|at| vec![at.line]);
        self.editor.update(cx, |editor, cx| editor.set_bright_line_numbers(bright, cx));
        let at = at?;
        let (line, height) = {
            let editor = self.editor.read(cx);
            // Off screen, the line has no place (range_to_bounds would give
            // the first shown line's).
            if !editor.visible_row_range().is_some_and(|rows| rows.contains(&at.line)) {
                return None;
            }
            let end = editor.text().line_end_offset(at.line);
            let bounds = editor.range_to_bounds(&(end..end))?;
            (bounds, bounds.size.height)
        };
        let pane = self.bounds.get();
        let t = tokens(cx);
        // The flag and caret are solid marks: the vivid hue in both themes.
        let color = crate::theme::derive_vivid(at.role.color(&t));
        let left = line.left() - pane.left();
        let top = line.top() - pane.top();
        let flag = div()
            .id("agent-flag")
            .absolute()
            .left(left + px(2.))
            .top(top + px(2.5))
            .h(px(15.))
            .px(px(6.))
            .py(px(1.))
            .flex()
            .items_center()
            .rounded(px(4.))
            .bg(color)
            .text_size(px(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.flag_ink)
            .font_family(t.ui_font.clone())
            .child(at.role.label())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.hover_flag(*hovered, false, cx)));
        let caret = div().absolute().left(left).top(top + (height - px(17.)) / 2.).w(px(2.)).h(px(17.)).bg(color);
        let open = self.caret.flag_hovered || self.caret.card_hovered || self.caret.closing.is_some();
        // 16802: the card's left 39.5px right of the caret, 2px under the row.
        let card = open.then(|| self.render_agent_card(&at, left + px(39.5), top + height + px(2.), &t, cx));
        Some(div().absolute().top_0().left_0().size_full().child(caret).child(flag).children(card).into_any_element())
    }

    fn render_agent_card(&self, at: &AtWork, left: Pixels, top: Pixels, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let summary = tasks::summarize(&at.session, cx);
        let line = summary.agents.iter().find(|line| line.name == at.agent);
        let activity = match (at.paused, line) {
            (true, _) => "paused".to_string(),
            (false, Some(line)) => lower_first(&line.activity),
            (false, None) => String::new(),
        };
        let ago = tasks::age(at.session.read(cx).last_activity().elapsed(), false);
        let (done, total) = summary.progress();
        let task = at
            .session
            .read(cx)
            .subagents()
            .iter()
            .find(|sub| *sub.id == *at.agent || sub.name == *at.agent)
            .map(|sub| sub.task.clone())
            .unwrap_or_else(|| summary.title.to_string());
        let step = step_line(done, total, &task);
        let following = self.caret.following;
        let paused = at.paused;
        let (session, agent) = (at.session.clone(), at.agent.clone());
        let (chat_session, chat_agent) = (at.session.clone(), at.agent.clone());
        let action = |id: &'static str, icon: IconName, size: f32, label: &'static str, color: Hsla| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(color)
                .child(Icon::new(icon).size(px(size)).text_color(color))
                .child(label)
        };
        div()
            .id("agent-card")
            .absolute()
            .left(left)
            .top(top)
            .w(px(330.))
            .flex()
            .flex_col()
            .occlude()
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![Tokens::drop_shadow(t, 12., 32., 0xb0)])
            .overflow_hidden()
            .font_family(t.ui_font.clone())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.hover_flag(*hovered, true, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(10.))
                    .pb(px(10.))
                    .px(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(role_icon(at.role, 13., t))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(at.role.label()),
                            )
                            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_muted).child(activity))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(ago)),
                    )
                    .when_some(step, |this, step| {
                        this.child(div().text_size(px(12.)).line_height(px(17.)).text_color(t.text_secondary).child(step))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .pt(px(7.))
                    .pb(px(8.))
                    .px(px(12.))
                    .bg(t.shade(0x26))
                    .child(action("agent-follow", IconName::Eye, 15., if following { "Following" } else { "Follow" }, t.text).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.caret.following = !this.caret.following;
                            this.caret.followed = None;
                            this.follow_agent(cx);
                            cx.notify();
                        }),
                    ))
                    .child(
                        action(
                            "agent-pause",
                            if paused { IconName::Play } else { IconName::Pause },
                            14.,
                            if paused { "Resume" } else { "Pause" },
                            t.text_secondary,
                        )
                        .on_click(move |_, _, cx| {
                            if paused {
                                tasks::resume(&session, Some(&agent), cx);
                            } else {
                                tasks::pause(&session, Some(&agent), cx);
                            }
                        }),
                    )
                    .child(div().flex_1())
                    .child(div().id("agent-open-chat").cursor_pointer().text_size(px(12.)).text_color(t.blue).child("Open chat").on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            let (session, agent) = (chat_session.clone(), chat_agent.clone());
                            let workspace = this.deps.workspace.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, Some(agent), window, cx));
                            });
                        }),
                    )),
            )
            .into_any_element()
    }
}

/// "Step 2 of 4 · Add gutter.debounce_ms and wire it in": the step being
/// worked on (one past those done) and the agent's task; the task alone
/// without a plan, nothing without either.
fn step_line(done: usize, total: usize, task: &str) -> Option<String> {
    let task = task.lines().next().unwrap_or_default().trim();
    match (total, task.is_empty()) {
        (0, true) => None,
        (0, false) => Some(task.to_string()),
        (total, true) => Some(format!("Step {} of {total}", (done + 1).min(total))),
        (total, false) => Some(format!("Step {} of {total} · {task}", (done + 1).min(total))),
    }
}

#[cfg(test)]
mod tests {
    use super::step_line;

    #[test]
    fn the_step_is_the_one_after_those_done() {
        assert_eq!(
            step_line(1, 4, "Add gutter.debounce_ms and wire it in").as_deref(),
            Some("Step 2 of 4 · Add gutter.debounce_ms and wire it in")
        );
        assert_eq!(step_line(4, 4, "").as_deref(), Some("Step 4 of 4"));
        assert_eq!(step_line(0, 0, "Fix it\nmore").as_deref(), Some("Fix it"));
        assert_eq!(step_line(0, 0, " "), None);
    }
}
