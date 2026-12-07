//! The pages Settings › Agents took over whole from the old settings sheet:
//! guards, the team's flows (Edit opens the flow editor) and, where dove has
//! one, the desktop dock. Each is its own entity, made the first time the
//! page draws it and read again then.

use gpui_kit::*;

use super::sheet::{
    flock_flows::{FlockFlows, FlockFlowsEvent},
    guards::GuardsPage,
};
use crate::{desktop_dock::DesktopDockPage, panes::PaneDeps, settings::store::RowCx};

struct Embedded {
    guards: Entity<GuardsPage>,
    flows: Entity<FlockFlows>,
    dock: Entity<DesktopDockPage>,
    _events: Subscription,
}

impl Global for Embedded {}

fn embedded(cx: &mut App) -> &Embedded {
    if !cx.has_global::<Embedded>() {
        let guards = cx.new(GuardsPage::new);
        let flows = cx.new(FlockFlows::new);
        let dock = cx.new(DesktopDockPage::new);
        let root = super::sheet::project_root(cx);
        guards.update(cx, |page, cx| page.reload(root, cx));
        flows.update(cx, |page, cx| page.reload(cx));
        dock.update(cx, |page, cx| page.reload(cx));
        let events = cx.subscribe(&flows, |_, event: &FlockFlowsEvent, cx| match event {
            FlockFlowsEvent::Edit(id) => {
                let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
                let Some(window) = cx.active_window() else { return };
                let id = id.clone();
                let _ = window.update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.open_flow_editor(id, true, window, cx)).ok();
                });
            }
        });
        cx.set_global(Embedded { guards, flows, dock, _events: events });
    }
    cx.global::<Embedded>()
}

pub fn guards(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    embedded(cx).guards.clone().into_any_element()
}

pub fn flows(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    embedded(cx).flows.clone().into_any_element()
}

pub fn dock(_: &RowCx, _: &mut Window, cx: &mut App) -> AnyElement {
    embedded(cx).dock.clone().into_any_element()
}

/// Esc: close the guard editor, else the flow template picker; `false` when
/// neither was open.
pub fn escape(cx: &mut App) -> bool {
    let Some(embedded) = cx.try_global::<Embedded>() else { return false };
    let (guards, flows) = (embedded.guards.clone(), embedded.flows.clone());
    guards.update(cx, |page, cx| page.escape(cx)) || flows.update(cx, |page, cx| page.escape(cx))
}

/// The guards section for scripted screenshots: its editor and click
/// targets; `null` until the Agents page drew it.
#[cfg(automation)]
pub fn guards_state(cx: &App) -> serde_json::Value {
    cx.try_global::<Embedded>().map_or(serde_json::Value::Null, |embedded| embedded.guards.read(cx).automation_state(cx))
}
