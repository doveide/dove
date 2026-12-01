//! The pieces every projects view draws: a project's lettered tile with its
//! count badge, an agent's logo inside its progress ring, a row of those
//! rings, and the small buttons of approvals and cards.

use std::time::Instant;

use dove_agents::{ApprovalKind, AgentInfo};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::status::{AgentRow, AgentState, ProjectStatus};
use crate::{
    chrome::agent_stack::agent_logo,
    desktop_dock::ring::{Sweep, ring},
    theme::Tokens,
};

/// A project's tile: its initials on its hue.
pub fn tile(status: &ProjectStatus, size: f32, t: &Tokens) -> Div {
    letters(&status.initials, t.avatars[status.hue % t.avatars.len()], size, t)
}

/// Initials on `fill`, `size` square with the frames' 30% corner and type.
pub fn letters(initials: &SharedString, fill: Hsla, size: f32, t: &Tokens) -> Div {
    // The frames: 24px → 9.5px bold, 26 → 10, 28 → 11, 30 → 11, 32 → 12 semibold.
    let (text, weight) = match size {
        s if s <= 24. => (9.5, FontWeight::BOLD),
        s if s <= 26. => (10., FontWeight::SEMIBOLD),
        s if s <= 30. => (11., FontWeight::SEMIBOLD),
        _ => (12., FontWeight::SEMIBOLD),
    };
    div()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(if size <= 24. { 7. } else { size * 0.3 }))
        .bg(fill)
        .text_color(t.on_primary)
        .text_size(px(text))
        .font_weight(weight)
        .line_height(px(text + 2.))
        .child(initials.clone())
}

/// The count bubble on a tile: amber while something needs you, else the
/// accent for news. `ring` is the colour of the 2px rim around it (what the
/// tile sits on).
pub fn badge(count: usize, color: Hsla, size: f32, ring: Hsla, t: &Tokens) -> Div {
    let text = if count > 99 { "99+".to_string() } else { count.to_string() };
    div()
        .flex_none()
        .h(px(size))
        .min_w(px(size))
        .px(px(if count > 9 { 3. } else { 0. }))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(size / 2.))
        .bg(color)
        .border_2()
        .border_color(ring)
        .text_color(t.on_primary)
        .text_size(px(if size < 18. { 9. } else { 10. }))
        .font_weight(FontWeight::BOLD)
        .line_height(px(11.))
        .child(text)
}

/// The badge a project shows, if any: what needs you, else news.
pub fn project_badge(status: &ProjectStatus, t: &Tokens) -> Option<(usize, Hsla)> {
    if status.needs_you > 0 {
        Some((status.needs_you, t.warning))
    } else if status.unseen > 0 {
        Some((status.unseen, t.accent))
    } else {
        None
    }
}

/// A tile `size` across with its badge over the top right corner, offset as
/// in the frames.
pub fn tile_with_badge(status: &ProjectStatus, size: f32, badge_size: f32, rim: Hsla, t: &Tokens) -> Div {
    let mut holder = div().relative().flex_none().size(px(size)).child(tile(status, size, t));
    if let Some((count, color)) = project_badge(status, t) {
        holder = holder.child(
            div()
                .absolute()
                .left(px(size - 11.))
                .top(px(-6.))
                .child(badge(count, color, badge_size, rim, t)),
        );
    }
    holder
}

/// The colour of an agent's ring and bars.
pub fn state_color(state: AgentState, t: &Tokens) -> Hsla {
    match state {
        AgentState::NeedsYou => t.warning,
        AgentState::Working => t.accent,
        AgentState::Done => t.git_added,
        AgentState::Failed => t.danger,
        AgentState::Idle => t.text_muted,
    }
}

/// How an agent's ring sweeps: its progress, a spinning arc while it works
/// without one (still under reduced motion), full once done.
pub fn sweep(row: &AgentRow, reduce_motion: bool, since: Instant) -> Sweep {
    match (row.progress, row.state) {
        (Some(progress), _) => Sweep::Fraction(progress),
        (None, AgentState::Working | AgentState::NeedsYou) if !reduce_motion => Sweep::Spin(since),
        (None, AgentState::Working | AgentState::NeedsYou) => Sweep::Still,
        (None, AgentState::Done) => Sweep::Fraction(1.),
        (None, _) => Sweep::Fraction(0.),
    }
}

/// An agent's logo (`logo` across) centred in its ring (`size` across).
pub fn ringed(info: &AgentInfo, size: f32, logo: f32, arc: Sweep, color: Hsla, t: &Tokens) -> Div {
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(ring(px(size), arc, color, t.border))
        .child(agent_logo(info, px(logo), t))
}

/// Up to three agents' rings, overlapping by 6px, then `+N`.
pub fn ring_row(agents: &[AgentRow], size: f32, logo: f32, cx: &App, t: &Tokens) -> Div {
    let reduce = cx.reduce_motion();
    let mut row = div().flex().flex_none().items_center();
    for (ix, agent) in agents.iter().take(3).enumerate() {
        let started = agent
            .session
            .read(cx)
            .turn_started()
            .unwrap_or_else(|| agent.session.read(cx).started_at());
        row = row.child(
            ringed(&agent.info, size, logo, sweep(agent, reduce, started), state_color(agent.state, t), t)
                .when(ix > 0, |el| el.ml(px(-6.))),
        );
    }
    if agents.len() > 3 {
        row = row.child(
            div()
                .flex_none()
                .size(px(size))
                .ml(px(-6.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .size(px(logo))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(t.raised_bg)
                        .text_color(t.text_secondary)
                        .text_size(px(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("+{}", agents.len() - 3)),
                ),
        );
    }
    row
}

/// A small text button: `Deny`, `Open`, `Review diff` (filled with `fill`,
/// text in `ink`, stroked with `stroke` when given).
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    fill: Hsla,
    ink: Hsla,
    stroke: Option<Hsla>,
    strong: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.hover_bg;
    div()
        .id(id.into())
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(fill)
        .when_some(stroke, |el, stroke| el.border_1().border_color(stroke))
        .text_size(px(12.5))
        .line_height(px(15.))
        .text_color(ink)
        .when(strong, |el| el.font_weight(FontWeight::SEMIBOLD))
        .cursor_pointer()
        .hover(move |style| style.opacity(0.88).border_color(hover))
        .child(label.into())
}

/// Answer the agent's open question with its option of `kind` (allow once,
/// reject once).
pub fn respond(row: &AgentRow, kind: ApprovalKind, cx: &mut App) {
    let Some(approval) = row.approval.as_ref() else { return };
    let option = approval
        .options
        .iter()
        .find(|option| option.kind == kind)
        .or_else(|| match kind {
            ApprovalKind::RejectOnce => approval.options.iter().find(|option| option.kind == ApprovalKind::RejectAlways),
            _ => None,
        });
    let Some(option) = option else { return };
    let (approval_id, option_id) = (approval.id.clone(), option.id.clone());
    row.session
        .update(cx, |session, cx| session.respond(approval_id, option_id, cx));
}

/// Whether the agent offers `kind` for its open question.
pub fn offers(row: &AgentRow, kind: ApprovalKind) -> bool {
    row.approval
        .as_ref()
        .is_some_and(|approval| approval.options.iter().any(|option| option.kind == kind))
}
