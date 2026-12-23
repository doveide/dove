//! A permission's row, as Settings › Permissions and the first launch draw
//! it: its title (with "Optional"), what Dove does with it and any note,
//! then a status chip and the one button (none once it is on).

use dove_os::privacy::Permission;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    Permissions,
    model::{self, Action, Chip},
};
use crate::{
    pages::settings::kit,
    theme::{Tokens, with_alpha},
};

/// `permission`'s row as `permissions` has it now.
pub fn row(permission: Permission, permissions: &Permissions, t: &Tokens) -> AnyElement {
    let shown = permissions.row(permission);
    let title = div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(kit::label(model::title(permission), t))
        .when(model::optional(permission), |title| title.child(optional_tag(t)));
    let restart = model::needs_restart(permission) && shown.note.is_some();
    let note = shown.note.map(|note| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().text_size(px(11.5)).line_height(px(15.)).text_color(t.text_secondary).child(note))
            .when(restart, |line| {
                line.child(kit::link(("permission-restart", permission as usize), "Restart Dove", 11.5, t, |_, cx| {
                    crate::pages::settings::restart::restart(cx)
                }))
            })
    });
    let text = div().flex().flex_col().gap(px(3.)).child(title).child(kit::description(model::reason(permission), t)).children(note);
    let control = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .child(chip(shown.chip, t))
        .children(shown.action.map(|action| button(permission, action, t)))
        .into_any_element();
    kit::row(text, Some(control)).into_any_element()
}

/// "On" in green with a check, "Off" in yellow, the rest muted.
fn chip(chip: Chip, t: &Tokens) -> Div {
    let color = match chip {
        Chip::On => t.green,
        Chip::Off => t.yellow,
        Chip::NotAsked | Chip::Unknown => t.text_muted,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.))
        .px(px(7.))
        .py(px(2.))
        .rounded(px(5.))
        .bg(with_alpha(color, 0x24))
        .when(chip == Chip::On, |chip| chip.child(Icon::new(IconName::Check).size(px(12.)).text_color(color)))
        .child(div().text_size(px(11.5)).line_height(px(14.)).font_weight(FontWeight::MEDIUM).text_color(color).child(chip.label()))
}

fn optional_tag(t: &Tokens) -> Div {
    div().px(px(6.)).rounded(px(4.)).bg(t.surface_subtle).text_size(px(11.)).line_height(px(15.)).text_color(t.text_muted).child("Optional")
}

/// Allow (filled: macOS's prompt) or Open Settings (outlined: it leaves
/// Dove). A click does what the row offers then ([`Permissions::act`]).
fn button(permission: Permission, action: Action, t: &Tokens) -> AnyElement {
    let id = ("permission-action", permission as usize);
    let act = move |_: &mut Window, cx: &mut App| Permissions::act(permission, cx);
    match action {
        Action::Ask => kit::primary_button(id, action.label(), t, act).into_any_element(),
        Action::OpenSettings => kit::outline_button(id, action.label(), t, act)
            .child(Icon::new(IconName::ExternalLink).size(px(12.)).text_color(t.text_secondary))
            .into_any_element(),
    }
}
