//! The debugger: the Debug pane (threads, call stack, variables, watch,
//! breakpoints and exception breakpoints), the debug console, the floating
//! debug toolbar and the editor's breakpoint gutter, execution line and
//! inline values, over any Debug Adapter Protocol adapter (dove-dap).
//!
//! F5 starts debugging what Run runs (building it first) or continues;
//! Ctrl+F5 runs without the debugger. F9 toggles a breakpoint, F10, F11 and
//! Shift+F11 step over, in and out, Shift+F5 stops, Ctrl+Shift+F5 restarts,
//! F6 pauses.

pub mod agent;
pub mod condition;
pub mod console;
pub mod driver;
pub mod editor;
pub mod inline;
pub mod model;
pub mod panel;
mod picker;
pub mod rust_values;
pub mod store;
pub mod toolbar;

use gpui_kit::component::dock::{DockPlacement, panel_handle, register_panel};
use gpui_kit::*;

use crate::{
    actions::{FILE_CONTEXT, secondary},
    panes::PaneDeps,
    workspace::Workspace,
};

pub use store::{DebugStore, store};

actions!(
    debug,
    [
        /// Start debugging what Run runs (or `.dove/launch.json`'s first
        /// configuration, or the script in front); continue when paused.
        StartDebugging,
        StopDebugging,
        RestartDebugging,
        PauseDebugging,
        StepOver,
        StepInto,
        StepOut,
        /// Add or remove a breakpoint on the file pane's cursor line.
        ToggleBreakpoint,
        /// Debug a process that already runs: pick it from a list.
        AttachToProcess,
        /// The Debug pane.
        ShowDebug,
        /// Remove every breakpoint.
        RemoveAllBreakpoints,
    ]
);

/// Key bindings, the panes' builders (for saved layouts) and the actions
/// that need no particular pane.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f5", StartDebugging, None),
        KeyBinding::new("shift-f5", StopDebugging, None),
        KeyBinding::new(secondary!("shift-f5"), RestartDebugging, None),
        // F6 is NextArea (`actions`); while a session is live it pauses
        // (`Workspace::move_area`).
        KeyBinding::new("f10", StepOver, None),
        KeyBinding::new("f11", StepInto, None),
        KeyBinding::new("shift-f11", StepOut, None),
        KeyBinding::new("f9", ToggleBreakpoint, Some(FILE_CONTEXT)),
    ]);
    register_panel(cx, panel::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| panel::DebugPanel::new(deps, window, cx)))
    });
    register_panel(cx, console::PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| console::ConsolePanel::new(deps, window, cx)))
    });
    // Debugging builds and runs a project's program: with none open (the
    // empty window) these do nothing.
    // While an agent drives the session, the keys that move it are its
    // (the toolbar's buttons are off then too): Take over makes it yours.
    cx.on_action(|_: &StartDebugging, cx| {
        if !crate::panes::project_open(cx) || driver::agent_drives(cx) {
            return;
        }
        let window = cx.active_window();
        let active_file = cx
            .try_global::<PaneDeps>()
            .and_then(|deps| deps.workspace.upgrade())
            .and_then(|workspace| workspace.read(cx).active_file())
            .map(|file| file.read(cx).path().to_path_buf());
        store(cx).update(cx, |store, cx| store.start_or_continue(active_file, window, cx));
    });
    cx.on_action(|_: &StopDebugging, cx| store(cx).update(cx, |store, cx| store.stop(cx)));
    cx.on_action(|_: &RestartDebugging, cx| {
        if !driver::agent_drives(cx) {
            store(cx).update(cx, |store, cx| store.restart(cx));
        }
    });
    cx.on_action(|_: &PauseDebugging, cx| {
        if !driver::agent_drives(cx) {
            store(cx).update(cx, |store, cx| store.pause(cx));
        }
    });
    cx.on_action(|_: &StepOver, cx| {
        if !driver::agent_drives(cx) {
            store(cx).update(cx, |store, cx| store.step_over(cx));
        }
    });
    cx.on_action(|_: &StepInto, cx| {
        if !driver::agent_drives(cx) {
            store(cx).update(cx, |store, cx| store.step_in(cx));
        }
    });
    cx.on_action(|_: &StepOut, cx| {
        if !driver::agent_drives(cx) {
            store(cx).update(cx, |store, cx| store.step_out(cx));
        }
    });
    cx.on_action(|_: &RemoveAllBreakpoints, cx| store(cx).update(cx, |store, cx| store.remove_all_breakpoints(cx)));
    cx.on_action(|_: &ShowDebug, cx| {
        if crate::panes::project_open(cx) {
            with_active_workspace(cx, show_panes)
        }
    });
    cx.on_action(|_: &AttachToProcess, cx| {
        if !crate::panes::project_open(cx) {
            return;
        }
        with_active_workspace(cx, |workspace, window, cx| {
            let panel = workspace.show_pane(DockPlacement::Right, panel::DebugPanel::new, window, cx);
            panel.update(cx, |panel, cx| panel.open_picker(window, cx));
        });
    });
}

/// Whether `keystroke` continues or steps the program being debugged, by
/// the keys bound now: F5, F10, F11 and Shift+F11 unless the keymap says
/// otherwise.
pub fn steps(keystroke: &Keystroke, window: &Window) -> bool {
    let actions: [&dyn Action; 4] = [&StartDebugging, &StepOver, &StepInto, &StepOut];
    actions.into_iter().any(|action| {
        window
            .bindings_for_action(action)
            .iter()
            .any(|binding| binding.match_keystrokes(std::slice::from_ref(keystroke)) == Some(false))
    })
}

/// Run `f` on the workspace in the active window.
fn with_active_workspace(cx: &mut App, f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) {
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else {
        return;
    };
    let Some(window) = cx.active_window() else { return };
    let _ = window.update(cx, |_, window, cx| {
        let _ = workspace.update(cx, |workspace, cx| f(workspace, window, cx));
    });
}

/// The Debug pane in the right dock and the debug console in the bottom
/// one, added the first time; focus stays where it was.
pub fn show_panes(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    workspace.show_pane(DockPlacement::Bottom, console::ConsolePanel::new, window, cx);
    workspace.show_pane(DockPlacement::Right, panel::DebugPanel::new, window, cx);
}

/// The debugger's state in a word, for the flight bar's chip ("paused",
/// "running", "building"); `None` when no session is on its way.
pub fn activity(cx: &App) -> Option<SharedString> {
    activity_of(store::read(cx)?)
}

pub(crate) fn activity_of(store: &DebugStore) -> Option<SharedString> {
    use store::Phase;
    let label = match store.phase() {
        Phase::Preparing if store.is_configuring() => "building",
        Phase::Preparing | Phase::Starting { .. } => "starting",
        Phase::Building { .. } => "building",
        Phase::Installing { .. } => "installing",
        Phase::Live(live) if live.is_paused() => "paused",
        Phase::Live(_) => "running",
        Phase::Idle | Phase::Ended { .. } | Phase::NeedsAdapter { .. } => return None,
    };
    Some(SharedString::new_static(label))
}
