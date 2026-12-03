//! The status bar along the bottom of the Compact layout: the agent stack,
//! the branch with what it is ahead and behind by, the problem counts and
//! the view's controls (the run configuration, Run and Test, which the top
//! strip holds in Islands); then the front file's cursor and details, and
//! the bell. The branch opens
//! the git panel and the counts the problems block.
//!
//! The cursor is a view of its own ([`CursorStatus`]), so a caret moving
//! redraws those few characters and not the window.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{ShowProblems, ToggleGitPanel},
    panes::file::FilePanel,
    theme::{Tokens, tokens},
};

const ICON: Pixels = px(13.);
const ITEM_HEIGHT: Pixels = px(22.);

/// What the bar's left side shows.
pub struct Status {
    /// The branch, and the commits it is ahead of and behind its upstream.
    pub branch: Option<(SharedString, usize, usize)>,
    pub errors: usize,
    pub warnings: usize,
}

/// A clickable item of the bar.
fn item(id: &'static str, action: impl Action, t: &Tokens) -> Stateful<Div> {
    let hover = t.hover_bg;
    h_flex()
        .id(id)
        .flex_none()
        .h(ITEM_HEIGHT)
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

/// The bar: `agents` (the agent stack), `status` and `controls` on the
/// left, `cursor` ([`CursorStatus`]) and `bell` on the right.
pub fn status_bar(
    agents: Option<AnyElement>,
    status: Status,
    controls: Vec<AnyElement>,
    cursor: AnyElement,
    bell: AnyElement,
    t: &Tokens,
) -> Div {
    h_flex()
        .occlude()
        .w_full()
        .h(t.dock_bar_height)
        .px(px(8.))
        .gap(px(2.))
        .border_t_1()
        .border_color(t.border)
        .font_family(t.ui_font.clone())
        .text_size(t.status_size)
        .text_color(t.text_secondary)
        .children(agents)
        .when_some(status.branch, |bar, (name, ahead, behind)| {
            bar.child(
                item("status-branch", ToggleGitPanel, t)
                    .child(Icon::new(IconName::GitBranch).size(ICON).text_color(t.text_muted))
                    .child(div().max_w(px(220.)).truncate().child(name))
                    .when(ahead > 0, |item| item.child(SharedString::from(format!("↑{ahead}"))))
                    .when(behind > 0, |item| item.child(SharedString::from(format!("↓{behind}")))),
            )
        })
        .child(
            item("status-problems", ShowProblems, t)
                .child(count(IconName::CircleX, status.errors, t.danger, t))
                .child(count(IconName::TriangleAlert, status.warnings, t.warning, t)),
        )
        .child(h_flex().flex_none().pl(px(8.)).gap(px(8.)).children(controls))
        .child(div().flex_1())
        .child(cursor)
        .child(bell)
}

/// "Ln 9, Col 41" and the details ("Rust · 4 spaces · UTF-8 · LF") of the
/// file in front; nothing while none is.
pub struct CursorStatus {
    file: Option<WeakEntity<FilePanel>>,
    _editor: Option<Subscription>,
}

impl CursorStatus {
    pub fn new() -> Self {
        Self { file: None, _editor: None }
    }

    /// Follow `file`'s cursor (or nothing).
    pub fn set_file(&mut self, file: Option<&Entity<FilePanel>>, cx: &mut Context<Self>) {
        self._editor = file.map(|file| {
            let editor = file.read(cx).editor().clone();
            cx.observe(&editor, |_, _, cx| cx.notify())
        });
        self.file = file.map(Entity::downgrade);
        cx.notify();
    }
}

impl Render for CursorStatus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(file) = self.file.as_ref().and_then(WeakEntity::upgrade) else {
            return Empty.into_any_element();
        };
        let t = tokens(cx);
        let file = file.read(cx);
        let (line, col) = file.cursor(cx);
        h_flex()
            .flex_none()
            .px(px(6.))
            .gap(px(14.))
            .text_size(t.status_size)
            .text_color(t.text_secondary)
            .child(SharedString::from(format!("Ln {line}, Col {col}")))
            .child(file.details().clone())
            .into_any_element()
    }
}
