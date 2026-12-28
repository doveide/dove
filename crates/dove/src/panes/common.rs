use gpui_kit::*;

use super::PaneDeps;

/// Remove `panel` from the dock once the current update is through.
pub(crate) fn remove_later<P: gpui_kit::component::dock::Panel>(deps: &PaneDeps, panel: Entity<P>, window: &mut Window, cx: &mut App) {
    let workspace = deps.workspace.clone();
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(panel, window, cx));
    });
}
