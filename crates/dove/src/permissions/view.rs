//! A permission's row: its title, what dove does with it, a status chip and
//! the one button (none once it is on). `Settings › Permissions` and the
//! first run's Permissions step draw the same row.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Permissions,
    model::{Action, Chip, Permission, Row, Status},
};
use crate::{settings_sheet::status_pill, theme::Tokens};

// The settings rows' sizes (the desktop dock page's), and the first run's
// small bordered buttons.
const ROW_TITLE: f32 = 13.5;
const BUTTON_TEXT: f32 = 12.5;
const BUTTON_ICON: f32 = 13.;
const BUTTON_RADIUS: f32 = 8.;

/// How a row is laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Settings › Permissions: the title over the reason and the note.
    Page,
    /// The first run: the title and the reason on one line.
    Compact,
}

/// `permission`'s row at `status`; `last` has no rule under it.
pub fn row(permission: Permission, status: Status, layout: Layout, last: bool, t: &Tokens) -> AnyElement {
    let shown = Row::new(permission, status);
    let title = h_flex()
        .flex_none()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(ROW_TITLE))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.text)
                .child(permission.title()),
        )
        .when(permission.optional(), |title| title.child(optional_tag(t)));
    let reason = div().text_size(t.row_size).line_height(px(18.)).text_color(t.text_muted);
    let text = match layout {
        Layout::Page => v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(3.))
            .child(title)
            .child(reason.child(permission.reason()))
            .children(shown.note.map(|note| div().text_size(t.chip_size).text_color(t.text_secondary).child(note))),
        Layout::Compact => h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(10.))
            .child(title)
            .child(reason.min_w_0().truncate().child(permission.reason())),
    };
    let (pad_x, pad_y) = match layout {
        Layout::Page => (16., 12.),
        Layout::Compact => (0., 7.),
    };
    h_flex()
        .w_full()
        .gap(px(20.))
        .py(px(pad_y))
        .px(px(pad_x))
        .items_center()
        .when(!last, |row| row.border_b_1().border_color(t.border))
        .child(text)
        .child(
            h_flex()
                .flex_none()
                .gap(px(10.))
                .child(chip(shown.chip, t))
                .children(shown.action.map(|action| button(permission, action, t))),
        )
        .into_any_element()
}

/// "On ✓" in green, "Off" in amber, the rest muted.
fn chip(chip: Chip, t: &Tokens) -> Div {
    let color = match chip {
        Chip::On => t.status_done,
        Chip::Off => t.warning,
        Chip::NotAsked | Chip::Unknown => t.text_muted,
    };
    status_pill(chip.label().into(), color, t)
}

fn optional_tag(t: &Tokens) -> Div {
    div()
        .px(px(6.))
        .rounded(px(4.))
        .bg(t.raised_bg)
        .text_size(t.chip_size)
        .text_color(t.text_muted)
        .child("Optional")
}

/// Allow (filled: macOS's prompt) or Open Settings (bordered, with the
/// external-link icon: it leaves dove). A click does what `permission`'s
/// row offers ([`Permissions::act`]).
pub fn button(permission: Permission, action: Action, t: &Tokens) -> AnyElement {
    let button = h_flex()
        .id(("permission-action", permission as usize))
        .flex_none()
        .gap(px(6.))
        .px(px(11.))
        .py(px(5.))
        .rounded(px(BUTTON_RADIUS))
        .text_size(px(BUTTON_TEXT))
        .cursor_pointer()
        .on_click(move |_, _, cx| Permissions::act(permission, cx));
    match action {
        Action::Ask => {
            let hover = t.primary.opacity(0.88);
            button
                .bg(t.primary)
                .text_color(t.on_primary)
                .font_weight(FontWeight::MEDIUM)
                .hover(move |style| style.bg(hover))
                .child(action.label())
        }
        Action::OpenSettings => {
            let hover = t.hover_bg;
            button
                .bg(t.panel_bg)
                .border_1()
                .border_color(t.border_strong)
                .text_color(t.text)
                .hover(move |style| style.bg(hover))
                .child(action.label())
                .child(Icon::new(IconName::ExternalLink).size(px(BUTTON_ICON)).text_color(t.text_secondary))
        }
    }
    .into_any_element()
}
