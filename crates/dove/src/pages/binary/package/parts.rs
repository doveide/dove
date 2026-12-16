//! The pieces the package documents share with the function document's
//! chrome (frames D1, D2): the 40px header row, its state chip, the view
//! switch, the code font's table cells; and the card the key and firmware
//! prompts sit in (state 04).

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::{Tokens, with_alpha};

/// The header row under the breadcrumb: 40 high, 16 left and 12 right,
/// items 9 apart, a hairline under it.
pub fn header(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    h_flex().id(id).flex_none().w_full().h(px(40.)).gap(px(9.)).pl(px(16.)).pr(px(12.)).border_b_1().border_color(t.veil(0x0f))
}

/// The header's title: 13.5 semibold.
pub fn title(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(text.into())
}

/// The header's facts after the chip: 11.5 muted, cut when narrow.
pub fn facts(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.5)).text_color(t.text_muted).child(text.into())
}

/// A state chip: a dot and a word in `color` on its 14% tint.
pub fn chip(label: impl Into<SharedString>, color: Hsla) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .pl(px(6.))
        .pr(px(7.))
        .py(px(1.))
        .rounded(px(8.))
        .bg(with_alpha(color, 0x24))
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(color).child(label.into()))
}

/// One segment of a view switch (Pseudocode · Bytecode, Kexts · Syscalls ·
/// Mach traps · MIG): its icon at `icon_size` in a 13px box and its word.
pub fn segment(id: impl Into<ElementId>, icon: IconName, icon_size: f32, label: &'static str, on: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .gap(px(5.))
        .pl(px(8.))
        .pr(px(9.))
        .py(px(3.))
        .rounded(px(5.))
        .cursor_pointer()
        .role(accesskit::Role::Tab)
        .aria_label(label)
        .aria_selected(on)
        .when(on, |item| item.bg(t.veil(0x1c)))
        .when(!on, |item| item.hover(|item| item.bg(t.veil(0x0f))))
        .child(div().flex().items_center().justify_center().size(px(13.)).child(Icon::new(icon).size(px(icon_size)).text_color(if on {
            t.text
        } else {
            t.text_muted
        })))
        .child(
            div()
                .text_size(px(12.))
                .font_weight(if on { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                .text_color(if on { t.text } else { t.text_secondary })
                .child(label),
        )
}

/// The switch's track around its segments.
pub fn switch(t: &Tokens) -> Div {
    h_flex().flex_none().gap(px(2.)).p(px(2.)).rounded(px(7.)).bg(t.veil(0x0d))
}

/// The prompt card of state 04 (`stage`): 480 wide, 16 padding, 10
/// radius, the editor's surface and a 7% hairline; its rows 10 apart.
pub fn card(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .w(px(480.))
        .max_w_full()
        .gap(px(10.))
        .p(px(16.))
        .rounded(px(10.))
        .border_1()
        .border_color(t.veil(0x12))
        .bg(t.panel_bg)
}

/// The yellow banner inside a prompt card (`banner`): an icon, a title and
/// the words under it ("The restore volume is encrypted").
pub fn notice(icon: IconName, title: impl Into<SharedString>, body: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(9.))
        .border_1()
        .border_color(with_alpha(t.yellow, 0x59))
        .bg(with_alpha(t.yellow, 0x14))
        .child(
            h_flex()
                .gap(px(8.))
                .child(
                    div().flex().items_center().justify_center().size(px(15.)).child(Icon::new(icon).size(px(12.75)).text_color(t.yellow)),
                )
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into())),
        )
        .child(div().w_full().text_size(px(12.)).line_height(px(18.)).text_color(t.text_secondary).child(body.into()))
}

/// A field row of a prompt card (`field`): 30 high, 10 across, a dark
/// well whose border is blue while it has focus.
pub fn field(id: impl Into<ElementId>, focused: bool, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(px(30.))
        .gap(px(8.))
        .px(px(10.))
        .rounded(px(7.))
        .bg(with_alpha(gpui_kit::black(), 0x40))
        .border_1()
        .border_color(if focused { with_alpha(t.blue, 0x99) } else { t.veil(0x12) })
}

/// A filled button (Open) and a bordered one (Cancel): 3 / 9 padding,
/// 6 radius, 12px.
pub fn button(id: impl Into<ElementId>, label: &'static str, primary: bool, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .px(px(9.))
        .py(px(3.))
        .rounded(px(6.))
        .cursor_pointer()
        .role(accesskit::Role::Button)
        .aria_label(label)
        .text_size(px(12.))
        .when(primary, |button| button.bg(t.text).text_color(t.panel_bg).font_weight(FontWeight::SEMIBOLD))
        .when(!primary, |button| {
            button.border_1().border_color(t.veil(0x24)).text_color(t.text).font_weight(FontWeight::MEDIUM).hover(|b| b.bg(t.veil(0x0f)))
        })
        .child(label)
}

/// The message a document shows while it waits or when its fetch failed.
pub fn message(id: impl Into<ElementId>, text: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .text_size(px(12.5))
        .text_color(t.text_muted)
        .child(text.into())
}
