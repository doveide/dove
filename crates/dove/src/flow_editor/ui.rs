//! The flow editor's small pieces, drawn to the design's numbers and shared
//! by its panels: a details section (an 11.5 medium heading over its rows,
//! a hairline under it), the select button, the outline and white buttons,
//! the option segments, the stepper, the field box and the dots.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Tokens;

/// The right panel's width (the left one's is dragged: `left_width`).
pub const RIGHT_W: f32 = 320.;
/// The rail a narrow window's left panel opens from.
pub const RAIL_W: f32 = 36.;
/// The flow header's height.
pub const HEADER_H: f32 = 52.;
/// The left panel's tab row and the right panel's plain head.
pub const TABS_H: f32 = 44.;

/// A details section: its heading (and what's at the heading's right),
/// then its rows, 7 apart, a hairline under it.
pub fn section(title: impl Into<SharedString>, right: Option<AnyElement>, t: &Tokens) -> Div {
    v_flex().w_full().flex_none().gap(px(7.)).pt(px(11.)).pb(px(11.)).px(px(14.)).border_b_1().border_color(t.border_subtle).child(
        h_flex()
            .w_full()
            .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(title.into()))
            .child(div().flex_1())
            .children(right),
    )
}

/// A muted right-hand note for a section heading ("from Analyst", "2 of up to 5").
pub fn muted(text: impl Into<SharedString>, t: &Tokens) -> AnyElement {
    div().text_size(px(11.5)).text_color(t.text_muted).child(text.into()).into_any_element()
}

/// An upper-case group label ("MODELS", "THIS RUN").
pub fn caps(text: &'static str, t: &Tokens) -> Div {
    div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_muted).child(text)
}

/// The select button: a value and a chevron (25 tall). Narrower than its
/// value (the inspector's Model row beside the effort), the value ends
/// in "…".
pub fn select(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: Option<AnyElement>, t: &Tokens) -> Stateful<Div> {
    let hover = t.surface_hover;
    h_flex()
        .id(id)
        .min_w_0()
        .h(px(25.))
        .pl(px(10.))
        .pr(px(8.))
        .gap(px(6.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(t.border_default)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .children(icon.map(|icon| h_flex().flex_none().child(icon)))
        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.text).child(label.into()))
        .child(div().flex_none().child(Icon::new(IconName::ChevronDown).size(px(14.)).text_color(t.text_secondary)))
}

/// The outline button (23 tall, 12px words).
pub fn outline(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: Option<IconName>, t: &Tokens) -> Stateful<Div> {
    let hover = t.surface_hover;
    h_flex()
        .id(id)
        .flex_none()
        .h(px(23.))
        .pl(px(if icon.is_some() { 8. } else { 10. }))
        .pr(px(if icon.is_some() { 9. } else { 10. }))
        .gap(px(5.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_strong)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .children(icon.map(|icon| Icon::new(icon).size(px(13.)).text_color(t.text)))
        .child(div().text_size(px(12.)).text_color(t.text).whitespace_nowrap().child(label.into()))
}

/// The filled primary button ("Try it", "Keep"): light ink on dark in Dark,
/// the other way round in Light.
pub fn white(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: Option<IconName>, t: &Tokens) -> Stateful<Div> {
    let bg = t.primary;
    h_flex()
        .id(id)
        .flex_none()
        .h(px(23.))
        .pl(px(10.))
        .pr(px(if icon.is_some() { 12. } else { 10. }))
        .gap(px(6.))
        .rounded(px(7.))
        .bg(bg)
        .cursor_pointer()
        .hover(move |style| style.bg(bg.opacity(0.88)))
        .children(icon.map(|icon| Icon::new(icon).size(px(15.)).text_color(t.on_primary)))
        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_primary).whitespace_nowrap().child(label.into()))
}

/// The blue primary button ("Save flow" on a template's copy).
pub fn blue(id: impl Into<ElementId>, label: impl Into<SharedString>, t: &Tokens) -> Stateful<Div> {
    let bg = t.accent;
    h_flex()
        .id(id)
        .flex_none()
        .h(px(23.))
        .px(px(10.))
        .rounded(px(6.))
        .bg(bg)
        .cursor_pointer()
        .hover(move |style| style.bg(bg.opacity(0.88)))
        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.on_accent).whitespace_nowrap().child(label.into()))
}

/// Option segments ("Only what the Lead sends | Also the request",
/// "Edit | Runs | Versions"): `on(ix)` picks one.
pub fn options(
    id: &'static str,
    labels: &[&'static str],
    picked: usize,
    t: &Tokens,
    on: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let on = std::rc::Rc::new(on);
    h_flex().id(id).flex_none().p(px(2.)).gap(px(2.)).rounded(px(7.)).bg(t.surface_subtle).children(labels.iter().enumerate().map(
        |(ix, label)| {
            let on = on.clone();
            let selected = ix == picked;
            let hover = t.surface_hover;
            div()
                .id((id, ix))
                .h(px(21.))
                .px(px(10.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .text_size(px(12.))
                .whitespace_nowrap()
                .cursor_pointer()
                .when(selected, |opt| opt.bg(t.surface_active).text_color(t.text).font_weight(FontWeight::MEDIUM))
                .when(!selected, |opt| opt.text_color(t.text_secondary).hover(move |style| style.bg(hover)))
                // The one picked already changes nothing.
                .when(!selected, |opt| opt.on_click(move |_, window, cx| on(ix, window, cx)))
                .child(*label)
        },
    ))
}

/// The stepper: − value unit +.
pub fn stepper(
    id: &'static str,
    value: impl Into<SharedString>,
    unit: &'static str,
    t: &Tokens,
    on_step: impl Fn(bool, &mut Window, &mut App) + 'static,
) -> Div {
    let on_step = std::rc::Rc::new(on_step);
    let button = |up: bool| {
        let on_step = on_step.clone();
        let hover = t.surface_hover;
        div()
            .id((id, usize::from(up)))
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(move |_, window, cx| on_step(up, window, cx))
            .child(
                Icon::new(if up { IconName::Plus } else { IconName::Minus })
                    .size(px(if up { 15. } else { 16. }))
                    .text_color(t.text_secondary),
            )
    };
    h_flex()
        .flex_none()
        .h(px(28.))
        .rounded(px(6.))
        .bg(t.surface_subtle)
        .border_1()
        .border_color(t.border_default)
        .child(button(false))
        .child(
            h_flex()
                .h_full()
                .px(px(8.))
                .gap(px(4.))
                .border_l_1()
                .border_r_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(12.5)).text_color(t.text).child(value.into()))
                .child(div().text_size(px(11.5)).text_color(t.text_muted).child(unit)),
        )
        .child(button(true))
}

/// The field box a text input sits in (`#1a1a1c`, hairline, radius 6).
pub fn field_box(t: &Tokens) -> Div {
    h_flex().w_full().px(px(10.)).rounded(px(6.)).bg(t.input_bg).border_1().border_color(t.border_default)
}

/// A 7px dot in `color`.
pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color)
}

/// A blue "+ Add …" link row.
pub fn add_link(id: impl Into<ElementId>, label: &'static str, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(5.))
        .cursor_pointer()
        .child(Icon::new(IconName::Plus).size(px(15.)).text_color(t.blue))
        .child(div().text_size(px(12.)).text_color(t.blue).child(label))
}

/// A popover card, drawn over everything where its caller anchors it.
pub fn floating(id: impl Into<ElementId>, width: f32, t: &Tokens) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .rounded(px(10.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .shadow(vec![t.drop_shadow(16., 40., 0xb0)])
        .font_family(t.ui_font.clone())
        .occlude()
}

/// "$0.40", "$1.20".
pub fn money(usd: f64) -> String {
    super::models::money(usd)
}

/// "41 s", "1 m", "2 m".
pub fn took(seconds: u64) -> String {
    if seconds < 60 { format!("{seconds} s") } else { format!("{} m", seconds / 60) }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_run_step_says_seconds_then_minutes() {
        assert_eq!(took(41), "41 s");
        assert_eq!(took(60), "1 m");
        assert_eq!(took(150), "2 m");
    }
}
