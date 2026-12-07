//! The pieces Settings › AI and models, Settings › Agents and the first run
//! share: signing in to a provider ([`login`], also used by tool servers'
//! sign-in), the provider roster and its logins ([`providers`]), guards
//! ([`guards`]) and the team's flows ([`flock_flows`]), and the small
//! helpers they draw with.

pub mod flock_flows;
pub mod guards;
pub mod login;
pub mod providers;
pub mod surface;

use std::{path::PathBuf, time::Duration};

use gpui_kit::component::{Sizable as _, h_flex, spinner::Spinner, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{panes::PaneDeps, theme::Tokens};

const ROW_TITLE_SIZE: f32 = 13.5;
const TOGGLE_WIDTH: f32 = 38.;
const TOGGLE_HEIGHT: f32 = 22.;
const TOGGLE_KNOB: f32 = 18.;
/// Fade and lift of each row as a page comes in.
const ROW_IN: Duration = Duration::from_millis(200);
/// How far rows lift from.
const ROW_LIFT: f32 = 4.;

/// The toggle knob: always the light ink.
fn knob_color(t: &Tokens) -> Hsla {
    if t.dark { t.text } else { t.on_primary }
}

fn small_shadow(color: Hsla, blur: f32) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(1.)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The rounded, bordered card rows sit in.
fn card(t: &Tokens) -> Div {
    v_flex()
        .w_full()
        .rounded(t.radius_popover)
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .overflow_hidden()
}

/// A card under its label.
fn section(header: impl IntoElement, body: impl IntoElement) -> AnyElement {
    v_flex().flex_none().w_full().gap(px(8.)).child(header).child(body).into_any_element()
}

/// The muted label over a card.
fn section_label(text: impl Into<SharedString>, t: &Tokens) -> Div {
    div().text_size(t.row_size).font_weight(FontWeight::MEDIUM).text_color(t.text_muted).child(text.into())
}

/// A small bordered button (Rescan, Cancel); callers add the icon, label
/// and click.
fn outline_button(id: impl Into<ElementId>, t: &Tokens) -> Stateful<Div> {
    h_flex()
        .id(id)
        .flex_none()
        .gap(px(6.))
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .text_size(t.row_size)
        .text_color(t.text)
}

/// A page's centred loading or empty state.
fn page_status(text: &'static str, loading: bool, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .py(px(40.))
        .justify_center()
        .gap(px(10.))
        .text_size(t.ui_size)
        .text_color(t.text_muted)
        .when(loading, |status| status.child(Spinner::new().small().color(t.text_muted)))
        .child(text)
}

/// The open project's folder.
pub fn project_root(cx: &App) -> Option<PathBuf> {
    cx.try_global::<PaneDeps>().map(|deps| deps.project.read(cx).root().to_path_buf())
}
