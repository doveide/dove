//! Debugging a running program (frame C3): a debug target from Settings ›
//! Binary analysis starts the program under a debug server speaking the GDB
//! remote protocol, and the engine's debugger tools drive it. The paused
//! bar takes the breadcrumb's place in the binary's function documents, the
//! C shows the breakpoints, the paused line and the values seen live
//! (Debugger decorations), and the bottom panel gets Registers, Memory,
//! Stack, Breakpoints and Console. With no target yet, state 09 says so.
//!
//! One [`Debugger`] per open binary holds the session: its own clone of the
//! engine client (a connection to the server that started the program, so
//! the session outlives a reconnect), the breakpoints, the last stops and
//! what the tabs show. Breakpoints set before a session starts are placed
//! when it does.
//!
//! The engine keeps one debugger connection per binary, the view's and the
//! agents' alike: when an agent opens, runs or reads one ("Started tar under
//! the debugger"), the view follows that session as its own ([`follow`]),
//! and F5 takes up a session an agent already has.

mod bar;
mod decorate;
mod model;
mod tabs;

use gpui_kit::*;

use crate::{
    binary::session::{BinaryKey, BinarySession},
    pages::binary::bottom::{self, Tool},
};

pub use model::Debugger;

/// The bottom tabs a session adds, in the frame's order (Terminal is a
/// fixed tab and stays).
const TOOLS: [Tool; 5] = [Tool::Registers, Tool::Memory, Tool::Stack, Tool::Breakpoints, Tool::Console];

/// Start debugging `key`: through the first debug target, running to the
/// first breakpoint; continue when it is paused already. With no debug
/// target, the binary's documents say so (state 09).
pub fn start(session: &Entity<BinarySession>, key: BinaryKey, window: &mut Window, cx: &mut App) {
    let debugger = Debugger::of(session, key, cx);
    debugger.update(cx, |debugger, cx| debugger.start_or_continue(window, cx));
}

/// An agent used `key`'s debugger (and read the memory at `memory`): the
/// view shows the session where it stands.
pub fn follow(session: &Entity<BinarySession>, key: BinaryKey, memory: Option<u64>, cx: &mut App) {
    let debugger = Debugger::of(session, key, cx);
    debugger.update(cx, |debugger, cx| debugger.follow(memory, cx));
}

/// The debugger of the binary in front, when there is one.
fn active(session: &Entity<BinarySession>, cx: &mut App) -> Option<Entity<Debugger>> {
    let key = session.read(cx).active_key()?;
    Some(Debugger::of(session, key, cx))
}

/// The Binary view's handlers of the debug keys (F5, Shift+F5, F9, F10,
/// F11): on the view's key-context elements, so they win over the source
/// debugger's while the Binary view has the focus.
pub fn bind<E: InteractiveElement>(element: E, session: &Entity<BinarySession>) -> E {
    use crate::panes::debug::{PauseDebugging, StartDebugging, StepInto, StepOver, StopDebugging, ToggleBreakpoint};
    let (start, stop, pause, over, into, toggle) =
        (session.clone(), session.clone(), session.clone(), session.clone(), session.clone(), session.clone());
    element
        .on_action(move |_: &StartDebugging, window, cx| {
            if let Some(key) = start.read(cx).active_key() {
                self::start(&start, key, window, cx);
            }
        })
        .on_action(move |_: &StopDebugging, _, cx| {
            if let Some(debugger) = active(&stop, cx) {
                debugger.update(cx, |debugger, cx| debugger.stop(cx));
            }
        })
        .on_action(move |_: &PauseDebugging, _, cx| {
            if let Some(debugger) = active(&pause, cx) {
                debugger.update(cx, |debugger, cx| debugger.interrupt(cx));
            }
        })
        .on_action(move |_: &StepOver, _, cx| {
            if let Some(debugger) = active(&over, cx) {
                debugger.update(cx, |debugger, cx| debugger.step_over(cx));
            }
        })
        .on_action(move |_: &StepInto, _, cx| {
            if let Some(debugger) = active(&into, cx) {
                debugger.update(cx, |debugger, cx| debugger.step_into(cx));
            }
        })
        .on_action(move |_: &ToggleBreakpoint, _, cx| {
            if let Some(debugger) = active(&toggle, cx) {
                debugger.update(cx, |debugger, cx| debugger.toggle_breakpoint_at_selection(cx));
            }
        })
}

/// Add the session's tabs to the bottom panel, Registers in front.
fn show_tools(debugger: &Entity<Debugger>, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    // Each new tab goes after the ones before it, in the frame's order.
    for tool in TOOLS {
        let view = tabs::view(tool, debugger, window, cx);
        bottom::show_tool(session, tool, Some(view), window, cx);
    }
    bottom::show_tool(session, Tool::Registers, None, window, cx);
    bottom::set_debugging(session, true, window, cx);
    // The frame's taller panel: two columns of registers beside the memory.
    bottom::set_height(session, px(280.), window, cx);
}

/// Take the session's tabs away.
fn close_tools(session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) {
    for tool in TOOLS {
        bottom::close_tool(session, tool, window, cx);
    }
    bottom::set_debugging(session, false, window, cx);
    bottom::set_height(session, px(230.), window, cx);
}
