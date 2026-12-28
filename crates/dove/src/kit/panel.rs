//! Shared controls for dockable panes and overlays.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::*;

use crate::theme::Tokens;

/// A block header's icon tile (`tile-workflow`): a 22px raised square.
pub(crate) fn header_tile(icon: IconName, t: &Tokens) -> Div {
    div()
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(t.raised_bg)
        .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary))
}

/// The queue's and cards' buttons: raised (`b-deny`), or filled clay for
/// the one that settles it (`b-allow-once`, `b-merge`).
pub(crate) fn action_button(id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool, t: &Tokens) -> Stateful<Div> {
    let (bg, fg) = if primary { (t.primary, t.on_primary) } else { (t.raised_bg, t.text) };
    let hover = if primary { t.primary.opacity(0.88) } else { t.hover_bg };
    h_flex()
        .id(id)
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(bg)
        .text_size(px(12.))
        .font_weight(if primary { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .whitespace_nowrap()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
}

/// A keycap: `Ctrl`, `K`, or an arrow icon.
pub(crate) fn key_chip(content: impl IntoElement, t: &Tokens) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(14.))
        .text_color(t.text_secondary)
        .child(content)
}
