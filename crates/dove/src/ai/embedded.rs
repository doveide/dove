//! The pages Settings › Agents took over whole from the old settings sheet:
//! guards and, where dove has one, the desktop dock. Each is its own entity,
//! made the first time the page draws it and read again then.

use gpui_kit::*;

use super::sheet::guards::GuardsPage;
use crate::{desktop_dock::DesktopDockPage, settings::store::RowCx};

struct Embedded {
    guards: Entity<GuardsPage>,
    dock: Entity<DesktopDockPage>,
}

impl Global for Embedded {}

fn embedded(cx: &mut App) -> &Embedded {
    if !cx.has_global::<Embedded>() {
        let guards = cx.new(GuardsPage::new);
        let dock = cx.new(DesktopDockPage::new);
        let root = super::sheet::project_root(cx);
        guards.update(cx, |page, cx| page.reload(root, cx));
        dock.update(cx, |page, cx| page.reload(cx));
        cx.set_global(Embedded { guards, dock });
    }
    cx.global::<Embedded>()
}

pub fn guards(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    embedded(cx).guards.clone().into_any_element()
}

pub fn dock(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    embedded(cx).dock.clone().into_any_element()
}

/// Esc: close the guard editor; `false` when it wasn't open.
pub fn escape(cx: &mut App) -> bool {
    let Some(embedded) = cx.try_global::<Embedded>() else { return false };
    let guards = embedded.guards.clone();
    guards.update(cx, |page, cx| page.escape(cx))
}

/// The guards section for scripted screenshots: its editor and click
/// targets; `null` until the Agents page drew it.
#[cfg(automation)]
pub fn guards_state(cx: &App) -> serde_json::Value {
    cx.try_global::<Embedded>().map_or(serde_json::Value::Null, |embedded| embedded.guards.read(cx).automation_state(cx))
}
