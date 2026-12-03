//! The docked bar's status items (the Compact layout): the branch with what
//! it is ahead and behind by, the problem counts and the front file's
//! language. Plain data in; the branch opens the git panel and the counts
//! the problems block.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{ShowProblems, ToggleGitPanel},
    theme::Tokens,
};

const ICON: Pixels = px(13.);

/// What the status items show.
pub struct Status {
    /// The branch, and the commits it is ahead of and behind its upstream.
    pub branch: Option<(SharedString, usize, usize)>,
    pub errors: usize,
    pub warnings: usize,
    /// The front file's language.
    pub language: Option<&'static str>,
}

/// A clickable group of the strip.
fn item(id: &'static str, action: impl Action, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .flex_none()
        .h(px(22.))
        .px(px(6.))
        .gap(px(4.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

fn count(icon: IconName, count: usize, color: Hsla, t: &Tokens) -> Div {
    let color = if count == 0 { t.text_muted } else { color };
    h_flex()
        .gap(px(3.))
        .child(Icon::new(icon).size(ICON).text_color(color))
        .child(SharedString::from(count.to_string()))
}

pub fn status_items(status: Status, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .gap(px(2.))
        .text_size(t.status_size)
        .text_color(t.text_secondary)
        .when_some(status.branch, |row, (name, ahead, behind)| {
            row.child(
                item("status-branch", ToggleGitPanel, t)
                    .child(Icon::new(IconName::GitBranch).size(ICON).text_color(t.text_muted))
                    .child(div().max_w(px(180.)).truncate().child(name))
                    .when(ahead > 0, |item| item.child(SharedString::from(format!("↑{ahead}"))))
                    .when(behind > 0, |item| item.child(SharedString::from(format!("↓{behind}")))),
            )
        })
        .child(
            item("status-problems", ShowProblems, t)
                .child(count(IconName::CircleX, status.errors, t.danger, t))
                .child(count(IconName::TriangleAlert, status.warnings, t.warning, t)),
        )
        .when_some(status.language, |row, language| row.child(div().px(px(6.)).child(language)))
}
