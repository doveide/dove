//! Changes in a narrow window (sheet "Narrow windows · how the layout
//! adapts", Changes): one step at a time. The files (with committing
//! beside them) fill the view; picking one shows its diff alone, under
//! "‹ Files" that goes back.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;

use super::{ChangesPage, Pick};
use crate::{kit::Control as _, theme::tokens};

/// The Changes pages showing a diff alone (narrow windows).
#[derive(Default)]
struct OnDiff(HashSet<EntityId>);

impl Global for OnDiff {}

/// Whether the narrow window's Changes `page` is on its diff step.
pub(super) fn on_diff(page: EntityId, cx: &App) -> bool {
    cx.try_global::<OnDiff>().is_some_and(|steps| steps.0.contains(&page))
}

/// Move `page` to its diff (a file was picked) or back to the files.
pub(super) fn set_on_diff(page: EntityId, diff: bool, cx: &mut App) {
    let steps = cx.default_global::<OnDiff>();
    if diff {
        steps.0.insert(page);
    } else {
        steps.0.remove(&page);
    }
}

impl ChangesPage {
    /// Over the diff step: "‹ Files" and the file shown.
    pub(super) fn render_step_back(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let name: SharedString = match &self.picked {
            Some(Pick::Mine(path)) => path.rsplit('/').next().unwrap_or(path).to_string().into(),
            Some(Pick::Agent { path, .. }) => path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into(),
            None => SharedString::default(),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .py(px(10.))
            .px(px(10.))
            .child(
                div()
                    .id("changes-step-back")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .pl(px(6.))
                    .pr(px(8.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(t.border_strong)
                    .cursor_pointer()
                    .hover(|this| this.bg(t.surface_hover))
                    .control(accesskit::Role::Button, "Back to the files", &t)
                    .on_click(cx.listener(|_, _, _, cx| {
                        set_on_diff(cx.entity_id(), false, cx);
                        cx.notify();
                    }))
                    .child(Icon::new(IconName::ChevronLeft).size(px(12.)).text_color(t.text))
                    .child(div().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child("Files")),
            )
            .child(div().min_w_0().truncate().text_size(px(12.)).line_height(px(15.)).text_color(t.text).child(name))
            .into_any_element()
    }
}
