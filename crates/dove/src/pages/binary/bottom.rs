//! The Binary view's bottom panel (frame A3's "Bottom panel · Binary"): a
//! tab group 230 high under the documents. Its fixed tabs are always there
//! (References, Call tree, Bytes, Output and a terminal at the project's
//! folder); contextual ones come and go with what the user does (Flow,
//! Emulate, Patch, the debugger's Registers, Memory, Stack, Breakpoints and
//! Console, an app's Preview, Manifest and Resources), added and taken away
//! through [`show_tool`] and [`close_tool`].

use gpui_kit::component::dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState};
use gpui_kit::*;

use crate::binary::session::BinarySession;

pub const PANEL_NAME: &str = "dove.binary.tool";

/// A tab of the bottom panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    References,
    CallTree,
    Bytes,
    Output,
    Terminal,
    Flow,
    Emulate,
    Patch,
    Registers,
    Memory,
    Stack,
    Breakpoints,
    Console,
    Preview,
    Manifest,
    Resources,
}

impl Tool {
    /// The tabs the panel always has, in their order.
    pub const FIXED: [Tool; 5] = [Tool::References, Tool::CallTree, Tool::Bytes, Tool::Output, Tool::Terminal];

    pub fn label(self) -> &'static str {
        match self {
            Tool::References => "References",
            Tool::CallTree => "Call tree",
            Tool::Bytes => "Bytes",
            Tool::Output => "Output",
            Tool::Terminal => "Terminal",
            Tool::Flow => "Flow",
            Tool::Emulate => "Emulate",
            Tool::Patch => "Patch",
            Tool::Registers => "Registers",
            Tool::Memory => "Memory",
            Tool::Stack => "Stack",
            Tool::Breakpoints => "Breakpoints",
            Tool::Console => "Console",
            Tool::Preview => "Preview",
            Tool::Manifest => "Manifest",
            Tool::Resources => "Resources",
        }
    }

    pub fn is_fixed(self) -> bool {
        Self::FIXED.contains(&self)
    }

    /// Where a tab sits among the others (the frames' strips: B3's
    /// References · Flow · Call tree…, B4's Preview · References…, C4's
    /// Patch · References…); none for the debugger's, which it orders.
    pub fn place(self) -> Option<usize> {
        const ORDER: [Tool; 11] = [
            Tool::Preview,
            Tool::Patch,
            Tool::References,
            Tool::Flow,
            Tool::Emulate,
            Tool::Manifest,
            Tool::Resources,
            Tool::CallTree,
            Tool::Bytes,
            Tool::Output,
            Tool::Terminal,
        ];
        ORDER.iter().position(|tool| *tool == self)
    }

    /// Where this contextual tab goes among the tabs `open` (in their
    /// order): after every tab that comes before it.
    pub fn insert_at(self, open: &[Tool]) -> Option<usize> {
        let place = self.place()?;
        Some(open.iter().filter(|open| open.place().is_some_and(|other| other < place)).count())
    }

    /// The fixed tabs a contextual one puts away while it is open (B4,
    /// C2, C4, D1); Flow keeps them all (B3).
    pub fn puts_away(self) -> &'static [Tool] {
        match self {
            Tool::Emulate | Tool::Patch => &[Tool::CallTree],
            Tool::Preview | Tool::Manifest | Tool::Resources => &[Tool::CallTree, Tool::Bytes],
            _ => &[],
        }
    }
}

/// Bring `tool`'s tab forward in the Binary view of `session`'s project,
/// showing the bottom panel. A contextual tool not there yet is added with
/// `view` (one there already shows `view` instead, when given); a fixed
/// tool ignores `view`.
pub fn show_tool(session: &Entity<BinarySession>, tool: Tool, view: Option<AnyView>, window: &mut Window, cx: &mut App) {
    let workspace = session.read(cx).workspace().clone();
    let _ = workspace.update(cx, |workspace, cx| workspace.binary_show_tool(tool, view, window, cx));
}

/// Set the bottom panel's height (its tabs and body, without the hairline)
/// in the Binary view of `session`'s project: 280 while Emulate shows
/// (frame C2), 230 otherwise.
pub fn set_height(session: &Entity<BinarySession>, height: Pixels, window: &mut Window, cx: &mut App) {
    let workspace = session.read(cx).workspace().clone();
    let _ = workspace.update(cx, |workspace, cx| workspace.binary_set_bottom_height(height, window, cx));
}

/// While `debugging`, the bottom panel shows the debugger's tabs and the
/// Terminal, the other fixed tabs put away (frame C3); the Terminal moves
/// after the debugger's tabs.
pub fn set_debugging(session: &Entity<BinarySession>, debugging: bool, window: &mut Window, cx: &mut App) {
    let workspace = session.read(cx).workspace().clone();
    let _ = workspace.update(cx, |workspace, cx| workspace.binary_set_debugging(debugging, window, cx));
}

/// Show `count` beside `tool`'s tab name ("Breakpoints 1"), or nothing.
pub fn set_tool_count(session: &Entity<BinarySession>, tool: Tool, count: Option<usize>, cx: &mut App) {
    let workspace = session.read(cx).workspace().clone();
    let Some(panel) = workspace.upgrade().and_then(|workspace| workspace.read(cx).binary_tool_panel(tool, cx)) else {
        return;
    };
    panel.update(cx, |panel, cx| {
        if panel.count != count {
            panel.count = count;
            cx.notify();
        }
    });
}

/// Take contextual `tool`'s tab away (fixed tools stay).
pub fn close_tool(session: &Entity<BinarySession>, tool: Tool, window: &mut Window, cx: &mut App) {
    let workspace = session.read(cx).workspace().clone();
    let _ = workspace.update(cx, |workspace, cx| workspace.binary_close_tool(tool, window, cx));
}

/// One tab of the bottom panel: a tool's view.
pub struct ToolPanel {
    tool: Tool,
    session: Entity<BinarySession>,
    view: AnyView,
    /// A count the tab shows after its name ([`set_tool_count`]).
    count: Option<usize>,
    focus_handle: FocusHandle,
    /// Put away while the document in front doesn't use it
    /// (`Document::hides_tools`); its place in the group stays.
    hidden: bool,
}

impl ToolPanel {
    pub fn new(tool: Tool, session: Entity<BinarySession>, view: AnyView, cx: &mut Context<Self>) -> Self {
        Self { tool, session, view, count: None, focus_handle: cx.focus_handle(), hidden: false }
    }

    /// What the tab shows after its name.
    pub fn count(&self) -> Option<usize> {
        self.count
    }

    pub fn hidden(&self) -> bool {
        self.hidden
    }

    pub fn set_hidden(&mut self, hidden: bool, cx: &mut Context<Self>) {
        if self.hidden != hidden {
            self.hidden = hidden;
            cx.notify();
        }
    }

    pub fn tool(&self) -> Tool {
        self.tool
    }

    pub fn set_view(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.view = view;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for ToolPanel {}

impl Focusable for ToolPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ToolPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }

    fn visible(&self, _: &App) -> bool {
        !self.hidden
    }
}

impl Panel for ToolPanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some(self.tool.label().into())
    }

    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.tool.label()
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ToolPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tool = div().id("binary-tool").track_focus(&self.focus_handle).size_full().child(self.view.clone());
        crate::pages::binary::debug::bind(tool, &self.session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn contextual_tabs_sit_where_the_frames_put_them() {
        let fixed = Tool::FIXED;
        assert_eq!(Tool::Flow.insert_at(&fixed), Some(1), "B3: after References");
        assert_eq!(Tool::Emulate.insert_at(&fixed), Some(1), "C2");
        assert_eq!(Tool::Preview.insert_at(&fixed), Some(0), "B4: first");
        assert_eq!(Tool::Patch.insert_at(&fixed), Some(0), "C4: first");
        let with_manifest = [Tool::References, Tool::Manifest, Tool::CallTree, Tool::Bytes, Tool::Output, Tool::Terminal];
        assert_eq!(Tool::Resources.insert_at(&with_manifest), Some(2), "D1: after Manifest");
        assert_eq!(Tool::Registers.insert_at(&fixed), None, "the debugger orders its own");
        assert_eq!(Tool::Preview.puts_away(), [Tool::CallTree, Tool::Bytes]);
        assert!(Tool::Flow.puts_away().is_empty());
    }
}
