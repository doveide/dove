//! Pieces the sidebar's tabs share: the spinner, the key hints that float
//! under a row ("Enter create in dove-git/src · Esc cancel"), the Ask AI
//! footer, the centred empty and loading states with their buttons, the
//! progress bar and the skeleton rows.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::Control as _,
    motion::{self, Pace},
    theme::{Tokens, with_alpha},
};

/// A turning loader at `size`, still when motion is reduced.
pub(crate) fn spinner(id: &'static str, size: f32, color: Hsla, cx: &App) -> AnyElement {
    let icon = Icon::new(IconName::LoaderCircle).size(px(size)).text_color(color);
    if motion::pace(cx) == Pace::Fast || cx.reduce_motion() {
        return icon.into_any_element();
    }
    icon.with_animation(id, Animation::new(Duration::from_millis(900)).repeat(), |icon, turn| {
        icon.transform(Transformation::rotate(percentage(turn)))
    })
    .into_any_element()
}

/// A hint chip: `keys` in mono, what they do, and a muted tail. Without
/// keys ("Move into tests") the words are in full ink.
pub(crate) fn hint(keys: Option<&'static str>, text: impl Into<SharedString>, tail: Option<SharedString>, t: &Tokens) -> Div {
    let ink = if keys.is_some() { t.text_secondary } else { t.text };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.veil(0x1a))
        .whitespace_nowrap()
        .when_some(keys, |this, keys| {
            this.child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(t.text_secondary)
                    .child(keys),
            )
        })
        .child(div().text_size(px(11.5)).text_color(ink).child(text.into()))
        .when_some(tail, |this, tail| this.child(div().text_size(px(11.5)).text_color(t.text_muted).child(tail)))
}

/// The footer of Search and Outline: one purple outlined button with its
/// shortcut ("Ask AI about these results  Ctrl I").
pub(crate) fn ask_footer(
    id: &'static str,
    label: impl Into<SharedString>,
    keys: &'static str,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let label: SharedString = label.into();
    div()
        .flex_none()
        .w_full()
        .pt(px(8.))
        .px(px(10.))
        .pb(px(10.))
        .border_t_1()
        .border_color(t.veil(0x0f))
        .child(
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(px(7.))
                .pt(px(6.))
                .pb(px(6.))
                .pl(px(9.))
                .pr(px(10.))
                .rounded(px(7.))
                .border_1()
                .border_color(with_alpha(t.purple, 0x59))
                .cursor_pointer()
                .hover(|this| this.bg(with_alpha(t.purple, 0x14)))
                .on_click(on_click)
                .control(accesskit::Role::Button, label.clone(), t)
                .aria_keyshortcuts(keys)
                .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.purple).child(label))
                .child(
                    div()
                        .flex_none()
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .child(keys),
                ),
        )
}

/// A small outlined button of an empty state ("New file", "Include
/// ignored files").
pub(crate) fn state_button(
    id: &'static str,
    icon: Option<IconName>,
    label: &'static str,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .pt(px(3.))
        .pb(px(3.))
        .pl(px(8.))
        .pr(px(9.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.veil(0x24))
        .cursor_pointer()
        .hover(|this| this.bg(t.veil(0x0d)))
        .on_click(on_click)
        .control(accesskit::Role::Button, label, t)
        .when_some(icon, |this, icon| this.child(Icon::new(icon).size(px(15.)).text_color(t.text)))
        .child(div().text_size(px(12.)).text_color(t.text).child(label))
}

/// The filled button of a state ("Restart", "Install"): ink on the
/// sidebar's colour.
pub(crate) fn primary_button(
    id: &'static str,
    label: &'static str,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .pt(px(3.))
        .pb(px(3.))
        .pl(px(8.))
        .pr(px(9.))
        .rounded(px(6.))
        .bg(t.text)
        .cursor_pointer()
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(t.chrome_bg)
        .child(label)
        .on_click(on_click)
        .control(accesskit::Role::Button, label, t)
}

/// The purple AI button of an empty state ("Start with AI", "Search by
/// meaning instead").
pub(crate) fn ai_button(
    id: &'static str,
    label: impl Into<SharedString>,
    t: &Tokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label: SharedString = label.into();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .pt(px(3.))
        .pb(px(3.))
        .pl(px(9.))
        .pr(px(10.))
        .rounded(px(6.))
        .bg(with_alpha(t.purple, 0x24))
        .border_1()
        .border_color(with_alpha(t.purple, 0x73))
        .cursor_pointer()
        .hover(|this| this.bg(with_alpha(t.purple, 0x33)))
        .on_click(on_click)
        .control(accesskit::Role::Button, label.clone(), t)
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
        .child(div().text_size(px(12.)).text_color(t.purple).child(label))
}

/// A centred state: an icon in a 40px tile, a title, a muted paragraph
/// 220 wide, then `below` (buttons, a progress bar).
pub(crate) fn centred_state(
    icon: AnyElement,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    below: Vec<AnyElement>,
    t: &Tokens,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .w_full()
        .gap(px(10.))
        .px(px(20.))
        .py(px(28.))
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(40.))
                .rounded(px(12.))
                .bg(t.veil(0x0f))
                .child(icon),
        )
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.text)
                .text_center()
                .child(title.into()),
        )
        .child(
            div()
                .w(px(220.))
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(t.text_muted)
                .text_center()
                .child(body.into()),
        )
        .children(below)
}

/// A thin progress bar: `done` of it blue, the rest a faint track.
pub(crate) fn progress_bar(done: f32, height: f32, rounded: bool, t: &Tokens) -> Div {
    div()
        .flex_none()
        .w_full()
        .h(px(height))
        .when(rounded, |this| this.rounded(px(2.)))
        .bg(t.veil(if rounded { 0x1a } else { 0x14 }))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(done.clamp(0., 1.)))
                .when(rounded, |this| this.rounded(px(2.)))
                .bg(t.blue),
        )
}

/// A skeleton row: a 14×12 icon block (`#ffffff12`) and a 9px bar `width`
/// long in the veil at `bar_alpha` (the tree's `0x14`, the Outline's
/// `0x0f`), `indent` from the left.
pub(crate) fn skeleton_row(id: (&'static str, usize), indent: f32, width: f32, bar_alpha: u8, t: &Tokens, cx: &App) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(24.))
        .gap(px(7.))
        .pl(px(indent))
        .pr(px(12.))
        .child(crate::kit::skeleton_veiled((id.0, id.1 * 2), px(14.).into(), 12., 0x12, t, cx))
        .child(crate::kit::skeleton_veiled((id.0, id.1 * 2 + 1), px(width).into(), 9., bar_alpha, t, cx))
}

/// A thousands-separated count: 12,431.
pub(crate) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, digit) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::thousands;

    #[test]
    fn counts_read_with_thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1204), "1,204");
        assert_eq!(thousands(12431), "12,431");
        assert_eq!(thousands(1_000_000), "1,000,000");
    }
}
