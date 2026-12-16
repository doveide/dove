//! Disassembly and loop analysis, for any native binary: the assembly pane
//! (source ↔ asm colour bands, jump arrows, the instruction and register
//! tooltips, LLVM IR and optimisation remarks, the profiler's hot
//! instructions) beside the source file, and the loop analysis pane under
//! them (llvm-mca's cycles and IPC, the loop's vector width and what bounds
//! it, compared with another build).
//!
//! The work is in the `dove-disasm` crate; [`session::Disasm`] holds what
//! both panes show.

pub mod asm;
pub mod loops;
mod picker;
pub(crate) mod session;

use std::{path::PathBuf, sync::Arc};

use dove_disasm::HotSamples;
use gpui_kit::component::dock::{PanelInfo, panel_handle, register_panel};
use gpui_kit::*;
use serde::{Deserialize, Serialize};

use crate::{
    panes::{PaneDeps, file::FilePanel},
    workspace::Workspace,
};
use session::{Disasm, Request};

pub const PANEL_NAME: &str = "dove.disasm";
pub const LOOPS_PANEL_NAME: &str = "dove.disasm.loops";

/// The profiler's samples, for the hot-instruction overlay.
pub struct HotStore {
    pub(crate) samples: Option<Arc<HotSamples>>,
}

struct HotGlobal(Entity<HotStore>);

impl Global for HotGlobal {}

pub(crate) fn hot_store(cx: &mut App) -> Entity<HotStore> {
    if let Some(global) = cx.try_global::<HotGlobal>() {
        return global.0.clone();
    }
    let store = cx.new(|_| HotStore { samples: None });
    cx.set_global(HotGlobal(store.clone()));
    store
}

/// Show `samples` on the disassembly's instructions (the profiler calls
/// this whenever a profile with native addresses loads or changes).
pub fn publish_hot(samples: HotSamples, cx: &mut App) {
    let store = hot_store(cx);
    store.update(cx, |store, cx| {
        store.samples = Some(Arc::new(samples));
        cx.notify();
    });
}

/// Take the profiler's samples off the disassembly.
pub fn clear_hot(cx: &mut App) {
    let store = hot_store(cx);
    store.update(cx, |store, cx| {
        if store.samples.take().is_some() {
            cx.notify();
        }
    });
}

struct SessionGlobal(Entity<Disasm>);

impl Global for SessionGlobal {}

/// The disassembly session both panes show.
pub(crate) fn session(cx: &mut App) -> Entity<Disasm> {
    if let Some(global) = cx.try_global::<SessionGlobal>() {
        return global.0.clone();
    }
    let deps = cx.global::<PaneDeps>().clone();
    let session = cx.new(|cx| Disasm::new(deps, cx));
    cx.set_global(SessionGlobal(session.clone()));
    session
}

/// Put the session's bands in a file pane just opened (after the update
/// opening it), when it shows the disassembled function's source.
pub(crate) fn relink_later(cx: &mut App) {
    let Some(session) = cx.try_global::<SessionGlobal>().map(|global| global.0.clone()) else {
        return;
    };
    cx.defer(move |cx| session.update(cx, |session, cx| session.relink(cx)));
}

/// What a disassembly pane restores.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DisasmState {
    #[serde(default)]
    pub binary: Option<PathBuf>,
    #[serde(default)]
    pub function: Option<String>,
}

/// "Show machine code": the function at `file`'s cursor, in the build's
/// output, beside the file with the loop analysis under it.
pub fn show_for_file(file: &Entity<FilePanel>, window: &mut Window, cx: &mut App) {
    let (path, line, workspace) = {
        let panel = file.read(cx);
        let (line, _) = panel.cursor(cx);
        (panel.path().to_path_buf(), line, panel.workspace())
    };
    let session = session(cx);
    session.update(cx, |session, cx| session.show(Request { binary: None, source: Some((path, line)), function: None }, cx));
    let beside = file.entity_id();
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| open_panes(workspace, Some(beside), window, cx));
    });
}

/// The source's and the machine code's widths in the design frame (E3: the
/// editor area's 830 as 437, the 1px between them, and 392).
const SPLIT_WIDTHS: (Pixels, Pixels) = (px(437.), px(392.));

/// The machine code pane right of `beside` (or brought forward). E3 shows
/// it alone beside the source; the loop analysis opens from its ⋯ menu
/// ([`open_loops`]).
pub(crate) fn open_panes(workspace: &mut Workspace, beside: Option<EntityId>, window: &mut Window, cx: &mut Context<Workspace>) {
    workspace.show_pane_beside::<asm::AsmPanel>(beside, Some(SPLIT_WIDTHS), asm::AsmPanel::new, window, cx);
}

/// The loop analysis pane in the bottom dock.
pub(crate) fn open_loops(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    workspace.show_pane::<loops::LoopPanel>(gpui_kit::component::dock::DockPlacement::Bottom, loops::LoopPanel::new, window, cx);
}

fn read_state(info: &PanelInfo) -> DisasmState {
    match info {
        PanelInfo::Panel(value) => serde_json::from_value(value.clone()).unwrap_or_default(),
        _ => DisasmState::default(),
    }
}

/// Builders for restoring the panes from a saved layout.
pub fn register(cx: &mut App) {
    register_panel(cx, PANEL_NAME, |context, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        let state = read_state(context.info());
        let panel = cx.new(|cx| asm::AsmPanel::new(deps, window, cx));
        if state.binary.is_some() && state.function.is_some() {
            let session = session(cx);
            session.update(cx, |session, cx| {
                if session.listing.is_none() {
                    session.show(Request { binary: state.binary, source: None, function: state.function }, cx);
                }
            });
        }
        panel_handle(panel)
    });
    register_panel(cx, LOOPS_PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| loops::LoopPanel::new(deps, window, cx)))
    });
}
