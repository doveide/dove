//! The Binary view's dock (frames A2–A5): the sidebar left at 264px, the
//! documents' editor groups in the centre, the bottom panel of References,
//! Call tree, Bytes, Output and a terminal under them at 230px, and the
//! view's own agents panel right at 344px (shown or hidden as the Code
//! view's is). Like the other tool views it is built anew each time it
//! opens and isn't saved.
//!
//! The view follows the project's [`BinarySession`]: each stop the session
//! goes to (a place in a function, a page such as the Overview) opens or
//! brings forward its document, and the document brought to the front
//! (a tab click, Ctrl W on the one in front, focus in another split) is a
//! stop the session goes to, so Back and Forward walk the documents.

use super::*;

use crate::{
    binary::session::{Page, Stop},
    pages::binary::{
        DocumentId, DocumentPanel, FunctionDocument, SidebarPanel,
        bottom::{Tool, ToolPanel},
        call_tree::CallTreeView,
        document::{self, Document as _, Landing, function::Mode, overview},
        home,
        output::OutputView,
        package,
    },
    panes::{agents_panel::AgentsPanel, skin::pane_size},
};

/// The bottom panel's height in the design frame, without its hairline.
const BOTTOM_HEIGHT: Pixels = px(230.);
/// The C beside a function's graph (frame A5).
const GRAPH_C_WIDTH: Pixels = px(534.);
/// The graph's group beside it.
const GRAPH_WIDTH: Pixels = px(640.);

/// What the Binary view keeps between edits.
#[derive(Default)]
pub(super) struct State {
    /// A program is being debugged: the bottom panel holds the debugger's
    /// tabs and the Terminal (frame C3), the other fixed tabs put away.
    debugging: bool,
    /// The document in front, as the session was last told.
    front: Option<PanelId>,
    /// The documents brought to the front, the latest last.
    recent: Vec<PanelId>,
    /// The block that had focus at the last look.
    focused: Option<NodeId>,
    /// RECENT on the empty view: the binaries opened in this project.
    opened: Option<Vec<home::Recent>>,
    /// A function shown as its graph: its panel, the C copy split beside
    /// it, and whether the agents and bottom panels showed before (frame A5).
    graph: Option<(PanelId, PanelId, (bool, bool))>,
    /// A wide document (frame C1) or one without a bottom panel (frame C5)
    /// is in front: the bottom and agents panels it put away, which showed
    /// before it came.
    wide: Option<(bool, bool)>,
}

/// One open document: its panel id, what it shows, its group, the panel.
type Doc = (PanelId, DocumentId, NodeId, Entity<DocumentPanel>);

impl Workspace {
    fn binary_dock(&self) -> Option<Entity<DockArea>> {
        self.views.get(ViewKind::Binary).map(|slot| slot.dock.clone())
    }

    /// How wide the Binary view's own agents panel is while it shows (0
    /// while it is put away): the "needs you" notice keeps clear of it, and
    /// leaves the task it shows to its own request card (E2).
    pub(crate) fn binary_agents_extent(&self, cx: &App) -> Pixels {
        let Some(dock) = self.binary_dock() else {
            return px(0.);
        };
        let dock = dock.read(cx);
        match dock.dock_size(DockPlacement::Right) {
            Some(size) if dock.is_dock_open(DockPlacement::Right) => size,
            _ => px(0.),
        }
    }

    /// The documents open in the Binary view, in its groups' order.
    fn binary_docs(&self, cx: &App) -> Vec<Doc> {
        let Some(dock) = self.binary_dock() else {
            return Vec::new();
        };
        let area = dock.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return Vec::new();
        };
        tree.panels()
            .filter_map(|id| {
                let panel = area.panel(id)?.view().downcast::<DocumentPanel>().ok()?;
                let group = tree.find_panel_node(id)?;
                Some((id, panel.read(cx).id(cx), group, panel))
            })
            .collect()
    }

    /// The documents open in the Binary view.
    pub(crate) fn binary_documents(&self, cx: &App) -> Vec<Entity<DocumentPanel>> {
        self.binary_docs(cx).into_iter().map(|(_, _, _, panel)| panel).collect()
    }

    /// The document in front in the Binary view.
    pub(crate) fn binary_active_document(&self, cx: &App) -> Option<Entity<DocumentPanel>> {
        let front = self.binary_view.front?;
        self.binary_docs(cx).into_iter().find(|(id, ..)| *id == front).map(|(.., panel)| panel)
    }

    /// Whether the top bar shows the Binary tab: while the view is open or
    /// a binary is, or always (Settings › Binary analysis › Show the
    /// Binary tab).
    pub(super) fn binary_tab_shown(&self, cx: &App) -> bool {
        self.views.is_open(ViewKind::Binary)
            || !self.binary.read(cx).is_empty()
            || crate::ai::binary::show_binary_tab(&self.root(cx)) == crate::ai::binary::ShowTab::Always
    }

    /// RECENT: the binaries opened in this project, the latest first.
    pub(crate) fn binary_recent(&self) -> &[home::Recent] {
        self.binary_view.opened.as_deref().unwrap_or_default()
    }

    /// The panel a group shows.
    fn shown_in(dock: &DockArea, group: NodeId) -> Option<PanelId> {
        let tree = dock.layout(DockPlacement::Center)?;
        match tree.find_node(group)?.kind() {
            PaneRef::Tabs { panels, active_ix } => panels.get(active_ix).copied(),
            PaneRef::Split { .. } => None,
        }
    }

    /// Build the Binary view and show it: the sidebar, the document of the
    /// session's stop (or the empty view), the bottom panel and the agents
    /// panel, at the Code view's sizes.
    pub(super) fn open_binary_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.binary_view.opened.is_none() {
            self.binary_view.opened = Some(home::load_recent(&self.root(cx)));
        }
        let session = self.binary.clone();
        let sidebar = cx.new(|cx| SidebarPanel::new(session.clone(), window, cx));
        let sidebar_id = PanelId::from(sidebar.entity_id());
        let stop = session.read(cx).current();
        let doc = stop.and_then(|(key, stop)| DocumentId::of_stop(key, &stop)).and_then(|id| document::open(&id, &session, window, cx));
        let (centre, primary) = match &doc {
            Some(doc) => (
                DockLayout::v_split().child(DockLayout::tabs().panel_view(panel_handle(doc.clone()), cx), None),
                PanelId::from(doc.entity_id()),
            ),
            None => (DockLayout::v_split(), sidebar_id),
        };
        self.build_view(ViewKind::Binary, centre, primary, None, window, cx);
        let bottom = self.binary_bottom(&session, window, cx);
        let agents = panel_handle(cx.new(|cx| AgentsPanel::new(self.deps(), window, cx)));
        let shows_agents = self.code_layout.agents_panel;
        let Some(dock) = self.binary_dock() else {
            return;
        };
        let t = tokens(cx);
        let viewport = window.viewport_size();
        dock.update(cx, |dock, cx| {
            dock.set_arrangement(DockArrangement { closed_bottom_strip: false, ..DockArrangement::default() }, cx);
            dock.set_dock(
                DockPlacement::Left,
                DockLayout::v_split().child(DockLayout::tabs().panel_view(panel_handle(sidebar), cx), None),
                window,
                cx,
            );
            dock.set_dock(DockPlacement::Right, DockLayout::v_split().child(DockLayout::tabs().panel_view(agents, cx), None), window, cx);
            dock.set_dock(DockPlacement::Bottom, bottom, window, cx);
            let arrangement = dock.arrangement();
            let left =
                skin::default_dock_size(DockPlacement::Left, arrangement, skin::Holds { sidebar: true, agents: false }, viewport, &t);
            let right =
                skin::default_dock_size(DockPlacement::Right, arrangement, skin::Holds { sidebar: false, agents: true }, viewport, &t);
            let bottom = pane_size(BOTTOM_HEIGHT, t.bottom_dock_min_height, viewport.height, skin::DESIGN_FRAME.height) + px(1.);
            dock.set_dock_size(DockPlacement::Left, left, window, cx);
            dock.set_dock_size(DockPlacement::Right, right, window, cx);
            dock.set_dock_size(DockPlacement::Bottom, bottom, window, cx);
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                dock.set_dock_collapsible(placement, true, window, cx);
            }
            if !shows_agents {
                dock.toggle_dock(DockPlacement::Right, window, cx);
            }
        });
        if let Some(doc) = doc {
            let id = PanelId::from(doc.entity_id());
            self.binary_view.front = Some(id);
            self.binary_view.recent = vec![id];
        }
    }

    /// The bottom panel's fixed tabs, References in front.
    fn binary_bottom(&self, session: &Entity<BinarySession>, window: &mut Window, cx: &mut Context<Self>) -> DockLayout {
        let mut tabs = DockLayout::tabs();
        for tool in Tool::FIXED {
            let panel: Arc<dyn BasePanelView> = match tool {
                Tool::Terminal => panel_handle(cx.new(|cx| TerminalPanel::new(self.deps(), self.root(cx), window, cx))),
                _ => {
                    let view = Self::binary_tool_view(tool, session, window, cx);
                    panel_handle(cx.new(|cx| ToolPanel::new(tool, session.clone(), view, cx)))
                }
            };
            tabs = tabs.panel_view(panel, cx);
        }
        DockLayout::v_split().child(tabs.active_index(0), None)
    }

    /// The view of a tool the shell makes itself.
    fn binary_tool_view(tool: Tool, session: &Entity<BinarySession>, window: &mut Window, cx: &mut App) -> AnyView {
        let session = session.clone();
        match tool {
            Tool::References => cx.new(|cx| crate::pages::binary::ReferencesView::new(session, window, cx)).into(),
            Tool::CallTree => cx.new(|cx| CallTreeView::new(session, cx)).into(),
            Tool::Bytes => cx.new(|cx| crate::pages::binary::BytesView::new(session, window, cx)).into(),
            Tool::Output => cx.new(|cx| OutputView::new(session, cx)).into(),
            _ => cx.new(|cx| crate::pages::binary::FlowView::new(session, window, cx)).into(),
        }
    }

    /// The tool panels of the bottom panel, with their tool (a terminal is
    /// the Terminal tool).
    fn binary_tools(&self, cx: &App) -> Vec<(Tool, PanelId, Option<Entity<ToolPanel>>)> {
        let Some(dock) = self.binary_dock() else {
            return Vec::new();
        };
        let area = dock.read(cx);
        let Some(tree) = area.layout(DockPlacement::Bottom) else {
            return Vec::new();
        };
        tree.panels()
            .filter_map(|id| {
                let view = area.panel(id)?.view();
                if view.clone().downcast::<TerminalPanel>().is_ok() {
                    return Some((Tool::Terminal, id, None));
                }
                let panel = view.downcast::<ToolPanel>().ok()?;
                Some((panel.read(cx).tool(), id, Some(panel)))
            })
            .collect()
    }

    /// [`bottom::show_tool`].
    /// The bottom panel's tab of contextual or fixed `tool`, when it is open.
    pub(crate) fn binary_tool_panel(&self, tool: Tool, cx: &App) -> Option<Entity<ToolPanel>> {
        self.binary_tools(cx).into_iter().find_map(|(open, _, panel)| panel.filter(|_| open == tool))
    }

    pub(crate) fn binary_show_tool(&mut self, tool: Tool, view: Option<AnyView>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.is_open(ViewKind::Binary) {
            self.open_binary_view(window, cx);
        }
        let Some(dock) = self.binary_dock() else {
            return;
        };
        let tools = self.binary_tools(cx);
        let id = match tools.iter().find(|(open, ..)| *open == tool) {
            Some((_, id, panel)) => {
                if let (Some(panel), Some(view)) = (panel, view.filter(|_| !tool.is_fixed())) {
                    panel.update(cx, |panel, cx| panel.set_view(view, cx));
                }
                *id
            }
            // Not there: a contextual tool with its view, or a fixed one (or
            // Flow) made again after it was closed from its menu.
            None => {
                let session = self.binary.clone();
                let panel: Arc<dyn BasePanelView> = match (tool, view) {
                    (Tool::Terminal, _) => panel_handle(cx.new(|cx| TerminalPanel::new(self.deps(), self.root(cx), window, cx))),
                    (_, Some(view)) => panel_handle(cx.new(|cx| ToolPanel::new(tool, session, view, cx))),
                    (Tool::References | Tool::CallTree | Tool::Bytes | Tool::Output | Tool::Flow, None) => {
                        let view = Self::binary_tool_view(tool, &session, window, cx);
                        panel_handle(cx.new(|cx| ToolPanel::new(tool, session, view, cx)))
                    }
                    (_, None) => return,
                };
                let id = panel.panel_id(cx);
                let height =
                    pane_size(BOTTOM_HEIGHT, tokens(cx).bottom_dock_min_height, window.viewport_size().height, skin::DESIGN_FRAME.height)
                        + px(1.);
                let group = tools.first().and_then(|(_, first, _)| dock.read(cx).layout(DockPlacement::Bottom)?.find_panel_node(*first));
                let open: Vec<Tool> = tools.iter().map(|(tool, ..)| *tool).collect();
                let ix = tool.insert_at(&open);
                dock.update(cx, |dock, cx| {
                    dock.add_panel_view(panel, DockPlacement::Bottom, Some(height), window, cx);
                    dock.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
                    if let Some(node) = group {
                        // Where the frames put it (B3, B4, C2, C4, D1).
                        dock.move_panel(id, InsertTarget::Tabs { node, ix, activate: true }, window, cx);
                    }
                });
                id
            }
        };
        dock.update(cx, |dock, cx| {
            if !dock.is_dock_open(DockPlacement::Bottom) {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
            dock.select_panel(id, window, cx);
        });
    }

    /// The bottom tabs put away: `hidden` (the document in front doesn't use
    /// them) and, while debugging, the fixed ones but the Terminal.
    fn binary_hide_tools(&self, hidden: &[Tool], cx: &mut Context<Self>) {
        let debugging = self.binary_view.debugging;
        let tools = self.binary_tools(cx);
        // The fixed tabs the open contextual ones put away (B4, C2, C4, D1).
        let away: Vec<Tool> = tools.iter().flat_map(|(tool, ..)| tool.puts_away().iter().copied()).collect();
        for (tool, _, panel) in tools {
            let hide = hidden.contains(&tool) || (debugging && tool.is_fixed() && tool != Tool::Terminal) || away.contains(&tool);
            if let Some(panel) = panel.filter(|panel| panel.read(cx).hidden() != hide) {
                panel.update(cx, |panel, cx| panel.set_hidden(hide, cx));
            }
        }
    }

    /// [`crate::pages::binary::bottom::set_debugging`].
    pub(crate) fn binary_set_debugging(&mut self, debugging: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.binary_view.debugging == debugging {
            return;
        }
        self.binary_view.debugging = debugging;
        if let Some(dock) = self.binary_dock() {
            let terminal = self.binary_tools(cx).into_iter().find(|(tool, ..)| *tool == Tool::Terminal).map(|(_, id, _)| id);
            // The Terminal goes last, after the debugger's tabs.
            if let Some(id) = terminal
                && let Some(node) = dock.read(cx).layout(DockPlacement::Bottom).and_then(|tree| tree.find_panel_node(id))
            {
                dock.update(cx, |dock, cx| dock.move_panel(id, InsertTarget::Tabs { node, ix: None, activate: false }, window, cx));
            }
        }
        self.binary_follow_front(window, cx);
        if !debugging {
            self.binary_hide_tools(&[], cx);
        }
    }

    /// [`crate::pages::binary::bottom::set_height`].
    pub(crate) fn binary_set_bottom_height(&mut self, height: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock) = self.binary_dock() {
            dock.update(cx, |dock, cx| dock.set_dock_size(DockPlacement::Bottom, height + px(1.), window, cx));
        }
    }

    /// [`crate::pages::binary::bottom::close_tool`].
    pub(crate) fn binary_close_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        if tool.is_fixed() {
            return;
        }
        let Some(dock) = self.binary_dock() else {
            return;
        };
        for (_, id, _) in self.binary_tools(cx).into_iter().filter(|(open, ..)| *open == tool) {
            dock.update(cx, |dock, cx| dock.remove_panel_id(id, window, cx));
        }
    }

    /// The session moved: what happens to the view.
    pub(super) fn binary_session_event(&mut self, event: SessionEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Opened(key) => {
                let root = self.root(cx);
                if let Some(path) = self.binary.read(cx).get(key).map(|binary| binary.path.clone()) {
                    let opened = self.binary_view.opened.get_or_insert_with(|| home::load_recent(&root));
                    home::remember(&root, opened, &path);
                }
            }
            // A binary read for the first time opens on its Overview, a
            // package on its contents; a member opens where its opener goes.
            SessionEvent::Ready(key) => {
                let binary = self.binary.read(cx).get(key);
                let ready = binary.is_some_and(|binary| binary.is_ready() && binary.parent.is_none());
                let page = binary.and_then(package::first_page).unwrap_or_else(overview::page);
                if ready && self.views.is_open(ViewKind::Binary) && !self.binary_docs(cx).iter().any(|(_, id, ..)| id.binary == key) {
                    let session = self.binary.clone();
                    session.update(cx, |session, cx| session.navigate_page(key, page, cx));
                }
            }
            SessionEvent::Navigated(_) | SessionEvent::Activated(_) => self.binary_show_stop(window, cx),
            SessionEvent::Selected(_) | SessionEvent::Reconnected => {}
            SessionEvent::Closed(key) => {
                let open: Vec<(PanelId, DocumentId, NodeId)> =
                    self.binary_docs(cx).into_iter().map(|(id, doc, group, _)| (id, doc, group)).collect();
                if let Some(dock) = self.binary_dock() {
                    for id in document::of_binary(key, &open) {
                        dock.update(cx, |dock, cx| dock.remove_panel_id(id, window, cx));
                    }
                }
                // The view stays on its empty state while it shows; in the
                // background it goes with the last binary.
                if self.binary.read(cx).is_empty() && self.views.current() != ViewKind::Binary {
                    self.close_view(ViewKind::Binary, window, cx);
                }
            }
        }
    }

    /// Bring the document of the session's stop forward, opening it beside
    /// the one in front when it isn't open; a place outside every function
    /// shows in Bytes.
    fn binary_show_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.is_open(ViewKind::Binary) {
            return;
        }
        let session = self.binary.clone();
        let Some((key, stop)) = session.read(cx).current() else {
            return;
        };
        match DocumentId::of_stop(key, &stop) {
            Some(id) => self.binary_open_document(&id, window, cx),
            None if matches!(stop, Stop::Place(_)) => self.binary_show_tool(Tool::Bytes, None, window, cx),
            None => {}
        }
    }

    /// Open document `id` (its tab brought forward if it has one).
    fn binary_open_document(&mut self, id: &DocumentId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock) = self.binary_dock() else {
            return;
        };
        let docs = self.binary_docs(cx);
        // Keys stay in the documents (state 24's Alt ← then Alt →): the one
        // brought forward takes the focus one of them had.
        let had_focus = docs.iter().any(|(.., doc)| Focusable::focus_handle(doc, cx).contains_focused(window, cx));
        let front_group =
            self.binary_view.front.and_then(|front| docs.iter().find(|(panel, ..)| *panel == front).map(|(_, _, group, _)| *group));
        let open: Vec<(PanelId, DocumentId, NodeId)> = docs.iter().map(|(panel, id, group, _)| (*panel, id.clone(), *group)).collect();
        let panel = match document::landing(id, &open, front_group, &self.binary_view.recent) {
            Landing::Tab(panel) => {
                dock.update(cx, |dock, cx| dock.select_panel(panel, window, cx));
                panel
            }
            Landing::New => {
                let session = self.binary.clone();
                let Some(doc) = document::open(id, &session, window, cx) else {
                    return;
                };
                let panel = PanelId::from(doc.entity_id());
                let group = front_group.or_else(|| open.first().map(|(_, _, group)| *group));
                dock.update(cx, |dock, cx| {
                    dock.add_panel_view(panel_handle(doc), DockPlacement::Center, None, window, cx);
                    if let Some(node) =
                        group.filter(|node| dock.layout(DockPlacement::Center).and_then(|tree| tree.find_node(*node)).is_some())
                    {
                        dock.move_panel(panel, InsertTarget::Tabs { node, ix: None, activate: true }, window, cx);
                    }
                    dock.select_panel(panel, window, cx);
                });
                panel
            }
        };
        let docs = self.binary_docs(cx);
        if had_focus && let Some((.., doc)) = docs.iter().find(|(id, ..)| *id == panel) {
            Focusable::focus_handle(doc, cx).focus(window, cx);
        }
        let open: Vec<PanelId> = docs.iter().map(|(panel, ..)| *panel).collect();
        document::touched(&mut self.binary_view.recent, panel, &open);
        self.binary_view.front = Some(panel);
        self.binary_report(cx);
    }

    /// Follow the document in front: the one focus went into, or the tab
    /// brought forward in the front document's group, or after it closed,
    /// the one used before. The session goes to its stop (Back returns),
    /// and hears what it shows (the status bar).
    pub(super) fn binary_follow_front(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.views.current() != ViewKind::Binary {
            return;
        }
        let Some(dock) = self.binary_dock() else {
            return;
        };
        let docs = self.binary_docs(cx);
        let is_doc = |panel: PanelId| docs.iter().any(|(id, ..)| *id == panel);
        // The graph's document closed (Ctrl W, its binary closed): its C
        // goes, and the panels it put away come back.
        if let Some((graph, copy, (agents, bottom))) = self.binary_view.graph
            && !is_doc(graph)
        {
            self.binary_view.graph = None;
            dock.update(cx, |dock, cx| {
                if is_doc(copy) {
                    dock.remove_panel_id(copy, window, cx);
                }
                for (placement, open) in [(DockPlacement::Right, agents), (DockPlacement::Bottom, bottom)] {
                    if open && !dock.is_dock_open(placement) {
                        dock.toggle_dock(placement, window, cx);
                    }
                }
            });
            return;
        }
        let focused = self.focused_block.filter(|node| self.binary_view.focused != Some(*node));
        self.binary_view.focused = self.focused_block;
        let area = dock.read(cx);
        let by_focus = focused.and_then(|node| Self::shown_in(area, node)).filter(|panel| is_doc(*panel));
        let by_tab = self
            .binary_view
            .front
            .and_then(|front| docs.iter().find(|(id, ..)| *id == front))
            .and_then(|(_, _, group, _)| Self::shown_in(area, *group))
            .filter(|panel| is_doc(*panel));
        let by_recent =
            || self.binary_view.recent.iter().rev().copied().find(|panel| is_doc(*panel)).or_else(|| docs.first().map(|(id, ..)| *id));
        let front = by_focus.or(by_tab).or_else(by_recent);
        let front_doc =
            front.and_then(|front| docs.iter().find(|(id, ..)| *id == front)).map(|(.., panel)| panel.read(cx).document().clone());
        let wide = front_doc.as_ref().is_some_and(|doc| doc.wide(cx));
        // Nothing open (state 1): only the empty view, no bottom panel.
        let bottomless = front_doc.as_ref().is_none_or(|doc| doc.bottomless(cx));
        self.binary_fit_wide((wide || bottomless, wide), window, cx);
        // The bottom tabs the document in front doesn't use are put away.
        let hidden = front_doc.as_ref().map_or(&[][..], |doc| doc.hides_tools(cx));
        self.binary_hide_tools(hidden, cx);
        if front != self.binary_view.front {
            self.binary_view.front = front;
            if let Some(front) = front {
                let open: Vec<PanelId> = docs.iter().map(|(id, ..)| *id).collect();
                document::touched(&mut self.binary_view.recent, front, &open);
                if let Some((_, id, _, panel)) = docs.iter().find(|(panel, ..)| *panel == front) {
                    let stop = panel.read(cx).document().stop(cx);
                    let (key, session) = (id.binary, self.binary.clone());
                    cx.defer_in(window, move |_, _, cx| {
                        session.update(cx, |session, cx| match stop {
                            Stop::Place(place) => session.navigate(key, place, cx),
                            Stop::Page(page) => session.navigate_page(key, page, cx),
                        })
                    });
                }
            }
        }
        self.binary_report(cx);
    }

    /// Tell the session what the document in front shows.
    fn binary_report(&mut self, cx: &mut Context<Self>) {
        let shown = self.binary_active_document(cx).map(|panel| panel.read(cx).document().shown(cx)).unwrap_or_default();
        let session = self.binary.clone();
        session.update(cx, |session, cx| session.set_shown(shown, cx));
    }

    /// The function document in front, if a function is in front.
    fn binary_front_function(&self, cx: &App) -> Option<Entity<FunctionDocument>> {
        self.binary_active_document(cx)?.read(cx).document().view().downcast::<FunctionDocument>().ok()
    }

    /// C, Assembly, Graph (and Tab, between C and assembly) for the
    /// function in front.
    pub(super) fn binary_mode(&mut self, mode: Option<Mode>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(function) = self.binary_front_function(cx) else {
            return;
        };
        let current = function.read(cx).mode();
        let mode = mode.unwrap_or(if current == Mode::C { Mode::Assembly } else { Mode::C });
        self.binary_set_mode(&function, mode, window, cx);
    }

    /// Show `function` as `mode`. Its graph takes the group with its C
    /// split beside it and the agents panel put away (frame A5); leaving
    /// the graph closes the C and brings the panel back.
    pub(crate) fn binary_set_mode(&mut self, function: &Entity<FunctionDocument>, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        let was = function.read(cx).mode();
        // The keys stay with the function (state 24: Tab, then F8): the view
        // it shows now takes the focus the hidden one had.
        let focused = function.read(cx).has_focus(window, cx);
        function.update(cx, |function, cx| function.set_mode(mode, cx));
        if focused {
            function.focus_handle(cx).focus(window, cx);
        }
        let panel = self
            .binary_docs(cx)
            .into_iter()
            .find(|(.., doc)| doc.read(cx).document().view().downcast::<FunctionDocument>().ok().as_ref() == Some(function));
        if let (Some((panel, ..)), Some(dock)) = (panel, self.binary_dock()) {
            match (was == Mode::Graph, mode == Mode::Graph) {
                (false, true) if self.binary_view.graph.is_none() => {
                    let agents = (dock.read(cx).is_dock_open(DockPlacement::Right), dock.read(cx).is_dock_open(DockPlacement::Bottom));
                    // The graph and its C take the view (A5): no agents or bottom
                    // panel. Put away first, so the split shares the whole width.
                    dock.update(cx, |dock, cx| {
                        for (placement, open) in [(DockPlacement::Right, agents.0), (DockPlacement::Bottom, agents.1)] {
                            if open {
                                dock.toggle_dock(placement, window, cx);
                            }
                        }
                    });
                    let before: Vec<PanelId> = self.binary_docs(cx).iter().map(|(id, ..)| *id).collect();
                    // The C beside the graph is 534 wide in the design frame (A5).
                    self.binary_split(panel, Placement::Right, Some(GRAPH_C_WIDTH), window, cx);
                    let copy = self.binary_docs(cx).into_iter().map(|(id, ..)| id).find(|id| !before.contains(id));
                    if let Some(copy) = copy {
                        // The C beside follows the graph (its sync bar).
                        let copy_panel = self.binary_docs(cx).into_iter().find(|(id, ..)| *id == copy).map(|(.., doc)| doc);
                        let graph = function.read(cx).graph().cloned();
                        if let (Some(copy_panel), Some(graph)) = (copy_panel, graph)
                            && let Ok(copy_doc) = copy_panel.read(cx).document().view().downcast::<FunctionDocument>()
                        {
                            copy_doc.update(cx, |doc, cx| doc.set_linked(true, cx));
                            let bar = crate::pages::binary::graph::link(&graph, &copy_doc, window, cx);
                            copy_panel.update(cx, |panel, cx| panel.set_bar(Some(bar), cx));
                        }
                        self.binary_view.graph = Some((panel, copy, agents));
                        // 640 | 534 in the design frame, whatever the split
                        // made of the width the docks gave back.
                        let split = dock.read(cx).layout(DockPlacement::Center).and_then(|tree| {
                            let (graph, c) = (tree.find_panel_node(panel)?, tree.find_panel_node(copy)?);
                            let mut found = None;
                            tree.root().walk(&mut |node| {
                                if let PaneRef::Split { axis: Axis::Horizontal, children, .. } = node.kind()
                                    && children.len() == 2
                                    && children[0].id() == graph
                                    && children[1].id() == c
                                {
                                    found = Some(node.id());
                                }
                            });
                            found
                        });
                        if let Some(split) = split {
                            let width = window.viewport_size().width / skin::DESIGN_FRAME.width;
                            let sizes = vec![GRAPH_WIDTH * width, GRAPH_C_WIDTH * width];
                            dock.update(cx, |dock, cx| dock.set_split_sizes(split, sizes, window, cx));
                        }
                        // The graph stays the document in front.
                        dock.update(cx, |dock, cx| dock.select_panel(panel, window, cx));
                    }
                }
                (true, false) => {
                    if let Some((graph, copy, agents)) = self.binary_view.graph.take_if(|(graph, ..)| *graph == panel) {
                        let _ = graph;
                        dock.update(cx, |dock, cx| {
                            dock.remove_panel_id(copy, window, cx);
                            for (placement, open) in [(DockPlacement::Right, agents.0), (DockPlacement::Bottom, agents.1)] {
                                if open && !dock.is_dock_open(placement) {
                                    dock.toggle_dock(placement, window, cx);
                                }
                            }
                        });
                    }
                }
                _ => {}
            }
        }
        self.binary_report(cx);
    }

    /// While the document in front spans the view, the bottom and agents
    /// panels are put away (`away`: bottom, agents); one without a bottom
    /// panel puts only that away. Each comes back as it was when the
    /// document leaves.
    fn binary_fit_wide(&mut self, away: (bool, bool), window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock) = self.binary_dock() else {
            return;
        };
        let before = self.binary_view.wide.unwrap_or((false, false));
        let mut now = (false, false);
        dock.update(cx, |dock, cx| {
            for (placement, hide, put_away, slot) in
                [(DockPlacement::Bottom, away.0, before.0, &mut now.0), (DockPlacement::Right, away.1, before.1, &mut now.1)]
            {
                let open = dock.is_dock_open(placement);
                match (hide, put_away) {
                    // Still away; it showed before.
                    (true, true) => *slot = true,
                    (true, false) if open => {
                        dock.toggle_dock(placement, window, cx);
                        *slot = true;
                    }
                    (false, true) if !open => dock.toggle_dock(placement, window, cx),
                    _ => {}
                }
            }
        });
        self.binary_view.wide = (now != (false, false)).then_some(now);
    }

    /// The binary's Overview.
    pub(super) fn binary_overview(&mut self, cx: &mut Context<Self>) {
        let session = self.binary.clone();
        let Some(key) = session.read(cx).active_key() else {
            return;
        };
        session.update(cx, |session, cx| session.navigate_page(key, Page::new(overview::KIND.name), cx));
    }

    /// Ask AI about the function in front (the Ask chip, Ctrl K): the
    /// agents panel's composer, with the place as its context.
    pub(super) fn binary_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.binary_front_place(cx) {
            crate::ai::binary::ask_about(place, window, cx);
        }
    }

    /// The place the user is at in the Binary view, as the composer names
    /// it: the function and its C line, or in Assembly the instruction (its
    /// mnemonic after it). None unless the view shows a function in front.
    pub(crate) fn binary_front_place(&self, cx: &App) -> Option<crate::ai::binary::AskPlace> {
        if self.views.current() != ViewKind::Binary {
            return None;
        }
        let Some(function) = self.binary_front_function(cx) else {
            // Any other document names what it shows.
            let panel = self.binary_active_document(cx)?;
            let document = panel.read(cx).document();
            let path = self.binary.read(cx).get(document.id(cx).binary)?.path.clone();
            let (name, detail) = document.chip(cx);
            return Some(crate::ai::binary::AskPlace { path, name, line: None, detail: Some(detail), code: String::new(), language: "c" });
        };
        let function = function.read(cx);
        let binary = self.binary.read(cx).get(function.key())?;
        let code = function.code().read(cx).text().unwrap_or_default();
        let path = binary.path.clone();
        let selected = binary.place.as_ref().filter(|place| place.function == Some(function.address())).and_then(|place| place.address);
        Some(match function.mode() {
            Mode::Assembly => {
                let address = selected.unwrap_or(function.address());
                let assembly = function.assembly().map(|assembly| assembly.read(cx));
                // A patch being drafted is what the agent gets asked about.
                let detail = match assembly {
                    Some(assembly) if assembly.patching(cx) => Some("patch".into()),
                    _ => assembly
                        .and_then(|assembly| assembly.instruction_text(address))
                        .and_then(|text| text.split_whitespace().next().map(|mnemonic| SharedString::from(mnemonic.to_owned()))),
                };
                crate::ai::binary::AskPlace { path, name: dove_binary::wire::hex(address).into(), line: None, detail, code, language: "c" }
            }
            Mode::C | Mode::Graph => {
                let shown = function.shown(cx);
                // What brought you here (a string's use, a search hit), else
                // the token at the caret, else the line.
                let pinned = binary.pinned.as_ref().filter(|pinned| Some(pinned.site) == selected);
                let (name, line, detail) = match (pinned, function.code().read(cx).caret_token()) {
                    (Some(pinned), _) => (pinned.name.clone(), None, Some(pinned.detail.clone())),
                    (None, Some(token)) => (shown.title, None, Some(token)),
                    (None, None) => (shown.title, shown.line, Some(SharedString::default())),
                };
                crate::ai::binary::AskPlace { path, name, line, detail, code, language: "c" }
            }
        })
    }

    /// Ctrl B, Ctrl L and Ctrl J in the Binary view: its sidebar, its agents
    /// panel and its bottom panel shown or hidden.
    pub(super) fn binary_toggle(&mut self, placement: DockPlacement, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock) = self.binary_dock() else {
            return;
        };
        // The sidebar or the agents panel closed from its menu: made again.
        let missing = {
            let area = dock.read(cx);
            let has = |found: &dyn Fn(&AnyView) -> bool| {
                area.layout(placement).is_some_and(|tree| tree.panels().any(|id| area.panel(id).is_some_and(|panel| found(&panel.view()))))
            };
            match placement {
                DockPlacement::Left => !has(&|view| view.clone().downcast::<SidebarPanel>().is_ok()),
                DockPlacement::Right => !has(&|view| view.clone().downcast::<AgentsPanel>().is_ok()),
                _ => !area.has_dock(placement),
            }
        };
        // Every bottom tab closed: References comes back with the panel.
        if missing && placement == DockPlacement::Bottom {
            return self.binary_show_tool(Tool::References, None, window, cx);
        }
        if !missing {
            dock.update(cx, |dock, cx| dock.toggle_dock(placement, window, cx));
            return;
        }
        let panel = match placement {
            DockPlacement::Left => panel_handle(cx.new(|cx| SidebarPanel::new(self.binary.clone(), window, cx))),
            _ => panel_handle(cx.new(|cx| AgentsPanel::new(self.deps(), window, cx))),
        };
        let t = tokens(cx);
        let holds = skin::Holds { sidebar: placement == DockPlacement::Left, agents: placement == DockPlacement::Right };
        dock.update(cx, |dock, cx| {
            let size = skin::default_dock_size(placement, dock.arrangement(), holds, window.viewport_size(), &t);
            dock.set_dock(placement, DockLayout::v_split().child(DockLayout::tabs().panel_view(panel, cx), None), window, cx);
            dock.set_dock_size(placement, size, window, cx);
            dock.set_dock_collapsible(placement, true, window, cx);
            if !dock.is_dock_open(placement) {
                dock.toggle_dock(placement, window, cx);
            }
        });
    }

    /// The Binary view's agents panel, shown (where `agents_panel::with_panel`
    /// puts what it is asked to while the view shows).
    pub(super) fn reveal_binary_agents_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<AgentsPanel>> {
        let dock = self.binary_dock()?;
        let (id, panel) = {
            let area = dock.read(cx);
            let tree = area.layout(DockPlacement::Right)?;
            tree.panels().find_map(|id| Some((id, area.panel(id)?.view().downcast::<AgentsPanel>().ok()?)))?
        };
        dock.update(cx, |dock, cx| {
            if !dock.is_dock_open(DockPlacement::Right) {
                dock.toggle_dock(DockPlacement::Right, window, cx);
            }
            dock.select_panel(id, window, cx);
        });
        Some(panel)
    }

    /// Split a document: a second view of it beside its group.
    pub(super) fn binary_split(
        &mut self,
        panel: PanelId,
        side: Placement,
        size: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dock) = self.binary_dock() else {
            return false;
        };
        let Some((_, _, group, doc)) = self.binary_docs(cx).into_iter().find(|(id, ..)| *id == panel) else {
            return false;
        };
        let source = doc.read(cx).document().clone();
        let Some(copy) = source.split(window, cx) else {
            return true;
        };
        let session = self.binary.clone();
        let copy = cx.new(|cx| DocumentPanel::new(copy, session, cx));
        let id = PanelId::from(copy.entity_id());
        dock.update(cx, |dock, cx| {
            dock.add_panel_view(panel_handle(copy), DockPlacement::Center, None, window, cx);
            dock.move_panel(id, InsertTarget::Split { node: group, placement: side, size }, window, cx);
            dock.select_panel(id, window, cx);
        });
        true
    }

    /// Whether `panel` is a document that splits.
    pub(super) fn binary_can_split(&self, panel: PanelId, cx: &App) -> Option<bool> {
        let (_, id, ..) = self.binary_docs(cx).into_iter().find(|(open, ..)| *open == panel)?;
        Some(id.kind == document::function::KIND.name)
    }
}
