//! What the Guards and flows sections share: the rows' entrance and the row
//! buttons of their cards. Sizes and colours are the FigCraft frames'.

use std::time::Duration;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ROW_IN, ROW_LIFT};
use crate::{motion, theme::Tokens};

/// `element` fading and lifting in as the `index`th row, as the settings
/// pages' rows do; `generation` replays it.
pub(super) fn enter(
    element: impl IntoElement,
    id: &'static str,
    generation: u64,
    index: &mut usize,
    cx: &App,
) -> AnyElement {
    let delay = motion::stagger(*index, cx);
    let total = (delay + motion::duration(ROW_IN, cx)).max(Duration::from_millis(1));
    let id = ElementId::NamedInteger(id.into(), (generation << 16) | *index as u64);
    *index += 1;
    div()
        .relative()
        .flex_none()
        .w_full()
        .child(element)
        .with_animation(id, Animation::new(total), move |wrapper, t| {
            let t = motion::delayed(t, delay, total);
            let eased = 1. - (1. - t).powi(5);
            wrapper.opacity(eased).top(px(ROW_LIFT * (1. - eased)))
        })
        .into_any_element()
}

/// A card row's small bordered button (Edit, Reveal file); callers add the
/// click.
pub(super) fn row_button(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    div()
        .id(id)
        .flex_none()
        .px(px(10.))
        .py(px(4.))
        .rounded(px(7.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .text_size(px(12.))
        .text_color(t.text)
        .child(label.into())
}

/// The accent button that commits an expanded row; dimmed and inert unless
/// `enabled`.
pub(super) fn accent_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.accent.opacity(0.88);
    div()
        .id(id)
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(t.accent)
        .text_size(t.row_size)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.on_primary)
        .child(label.into())
        .map(|button| if enabled { button.cursor_pointer().hover(move |style| style.bg(hover)) } else { button.opacity(0.45) })
}
