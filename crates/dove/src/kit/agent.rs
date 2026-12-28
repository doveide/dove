//! Agent status, activity and shared controls.

use dove_agents::{Item, PlanStatus, Status, ToolKind, ToolStatus, Usage};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    agents::{AgentSession, status_color},
    motion,
    theme::Tokens,
};

/// A session's status colour: amber whenever it waits on you (an approval
/// can be pending while the backend still reports `Working`).
pub fn session_color(session: &AgentSession, t: &Tokens) -> Hsla {
    if session.needs_you() { t.warning } else { status_color(session.status(), t) }
}

/// The status pill's word: what a working agent is doing right now
/// (editing, running, reading...), else its status, lower case as the
/// design draws pills.
pub fn activity_label(session: &AgentSession) -> &'static str {
    if session.needs_you() {
        return "needs you";
    }
    match session.status() {
        Status::Starting => "starting",
        Status::Idle => "idle",
        Status::NeedsYou => "needs you",
        Status::Done => "done",
        Status::Interrupted => "interrupted",
        Status::Failed(_) => "failed",
        Status::Exited => "exited",
        Status::Working => {
            // The live tool is near the end of the transcript.
            let items = session.items();
            let running = items.iter().rev().take(16).find_map(|item| match item {
                Item::Tool(call) if matches!(call.status, ToolStatus::Pending | ToolStatus::Running) => Some(call.kind),
                _ => None,
            });
            match running {
                Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => "editing",
                Some(ToolKind::Execute) => "running",
                Some(ToolKind::Read | ToolKind::Search | ToolKind::Fetch) => "reading",
                Some(ToolKind::Task) => "delegating",
                Some(ToolKind::Think) => "thinking",
                Some(ToolKind::Other) => "working",
                None => match items.last() {
                    Some(Item::Thinking { .. }) => "thinking",
                    Some(Item::Assistant { .. }) => "writing",
                    _ => "working",
                },
            }
        }
    }
}

/// One line on what the session last did: the open question, the failure,
/// the running tool or the latest text.
pub fn activity_line(session: &AgentSession) -> SharedString {
    if let Some(approval) = session.approval() {
        return clip_line(&approval.title);
    }
    if let Status::Failed(reason) = session.status() {
        return clip_line(reason);
    }
    // What happened, and that it waits for Resume: not its last words.
    if let Some(cut) = session.interruption() {
        return cut.line().into();
    }
    match session.items().last() {
        Some(Item::Tool(call)) => clip_line(&call.title),
        Some(Item::User { text, .. }) if crate::panes::agent::turns::is_injected(text) => SharedString::new_static("reading messages…"),
        Some(Item::Assistant { text, .. } | Item::User { text, .. } | Item::Notice { text, .. }) => clip_line(text),
        Some(Item::Thinking { .. }) => SharedString::new_static("thinking…"),
        Some(Item::Image { path, caption, .. }) => match caption {
            Some(caption) => clip_line(caption),
            None => clip_line(&path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default()),
        },
        Some(Item::Plan { entries, .. }) => {
            let done = entries.iter().filter(|entry| entry.status == PlanStatus::Done).count();
            format!("plan · {done}/{} done", entries.len()).into()
        }
        None => SharedString::new_static(match session.status() {
            Status::Starting => "starting…",
            Status::Idle => "ready for a prompt",
            Status::Exited => "exited",
            _ => "",
        }),
    }
}

/// The last non-empty line of `text`, at most 120 characters.
fn clip_line(text: &str) -> SharedString {
    let line = text.trim_end().rsplit('\n').next().unwrap_or_default().trim();
    let line = line.char_indices().nth(120).map_or(line, |(end, _)| &line[..end]);
    SharedString::from(line.to_string())
}

/// Tokens in and out of a session.
pub fn total_tokens(usage: &Usage) -> u64 {
    usage.input_tokens + usage.output_tokens
}

/// A status pill: a dot and a word in `color` on its tint (the design's
/// `padding: 1px 8px`, 11px type).
pub fn status_pill(label: &'static str, color: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .px(px(8.))
        .py(px(1.))
        .rounded(px(20.))
        .bg(color.opacity(0.133))
        .child(div().flex_none().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(t.chip_size).whitespace_nowrap().text_color(color).child(label))
}

/// A 4px bar of how much of the context window is used, eased to its value.
/// Amber past 80%.
pub fn context_bar(id: impl Into<ElementId>, fraction: Option<f32>, width: f32, t: &Tokens) -> AnyElement {
    let fraction = fraction.unwrap_or(0.).clamp(0., 1.);
    let fill = if fraction > 0.8 { t.warning } else { t.text_secondary };
    div()
        .flex_none()
        .w(px(width))
        .h(px(4.))
        .rounded(px(2.))
        .bg(t.border)
        .overflow_hidden()
        .child(div().h_full().rounded_full().bg(fill).with_spring(
            id,
            SpringAnimation::new(motion::spring_move()).to(px(width * fraction)),
            |bar, width| bar.w(width),
        ))
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// Filled amber: the answer that unblocks an agent.
    Warning,
    /// Outlined, on the panel.
    Plain,
}

/// A small button. Pass `enabled = false` to draw it dimmed; the caller
/// then attaches no handler.
pub fn agent_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    kind: ButtonKind,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let (bg, fg, border) = match kind {
        ButtonKind::Warning => (t.warning, t.on_primary, t.warning),
        ButtonKind::Plain => (t.panel_bg, t.text, t.border_strong),
    };
    let hover = match kind {
        ButtonKind::Warning => bg.opacity(0.88),
        ButtonKind::Plain => t.hover_bg,
    };
    h_flex()
        .id(id)
        .flex_none()
        .h(px(26.))
        .px(px(10.))
        .gap(px(6.))
        .rounded(px(7.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(t.row_size)
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .text_color(fg)
        .when_some(icon, |button, icon| button.child(Icon::new(icon).size(px(13.)).text_color(fg)))
        .child(Into::<SharedString>::into(label))
        .map(|button| if enabled { button.cursor_pointer().hover(move |style| style.bg(hover)) } else { button.opacity(0.45) })
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    #[test]
    fn clips_to_the_last_line() {
        assert_eq!(super::clip_line("first\nsecond\n\n").as_ref(), "second");
        assert_eq!(super::clip_line(&"x".repeat(200)).len(), 120);
    }
}
