//! What the Binary view shows in place of a document when the file itself
//! is the news (the states board): a file Dove can't read as a program
//! ([`unreadable`], state 3), a file that looks packed ([`packed`], state
//! 5), and an analysis that stopped at a limit ([`stopped`], state 7).
//! Each is a 446px block; the Overview shows it centred when nothing else
//! of the file can be shown, and at its top otherwise.

pub mod packed;
pub mod stopped;
pub mod unreadable;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{Tokens, with_alpha};

/// Width of a state's block.
pub const WIDTH: f32 = 446.;

/// A state's block centred in the document.
pub(crate) fn centred(id: impl Into<ElementId>, block: impl IntoElement) -> Stateful<Div> {
    div().id(id).size_full().flex().items_center().justify_center().p(px(16.)).child(block)
}

/// The design's outline button: 12px medium text, 3px/9px padding, an
/// optional 14px icon.
pub(crate) fn outline_button(
    id: impl Into<ElementId>,
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    t: &Tokens,
) -> Stateful<Div> {
    let hover = t.veil(0x0d);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(23.))
        .py(px(3.))
        .px(px(9.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .when_some(icon, |this, icon| this.child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary)))
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(15.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .whitespace_nowrap()
                .child(label.into()),
        )
}

/// The design's light, filled button: 12px semibold dark text.
pub(crate) fn primary_button(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let hover = t.primary.opacity(0.88);
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .h(px(21.))
        .py(px(3.))
        .px(px(9.))
        .rounded(px(6.))
        .bg(t.primary)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .text_size(px(12.))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.on_primary)
                .whitespace_nowrap()
                .child(label.into()),
        )
}

/// A tinted banner: `hue` at 8% with a 35% border, 12px padding.
pub(crate) fn banner(hue: Hsla, icon: IconName, icon_size: f32, title: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(9.))
        .bg(with_alpha(hue, 0x14))
        .border_1()
        .border_color(with_alpha(hue, 0x59))
        .child(
            div().flex().items_center().gap(px(8.)).child(Icon::new(icon).size(px(icon_size)).text_color(hue)).child(
                div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into()),
            ),
        )
}

/// A banner's paragraph: 12px on 18px lines.
pub(crate) fn paragraph(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(text.into())
}
