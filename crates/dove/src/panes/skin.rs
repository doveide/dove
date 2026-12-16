//! Dove's dock chrome (frame "Dove IDE · Code view"): flat regions edge to
//! edge, the window's colour showing between them as 1px hairlines.
//!
//! gpui-component's [`DockSkin`] stays underneath for what is behaviour
//! rather than looks (the zoom and close actions on a group's frame, how a
//! panel's view is cached into its content); everything drawn is here:
//!
//! - the editor groups' 38px tab bar, with its menus, its agent cards and
//!   its close confirmation ([`editor_tabs`]);
//! - the bottom panel's tabs: Terminal, Problems, Output and the agents'
//!   terminals, with + and maximize ([`panel_tabs`]);
//! - the panels that draw their own header ([`is_bare`]) drawn bare;
//! - every pane edge's hover, drag, size tooltip, reset and drag-to-hide
//!   ([`edges`]), and the dividers between split groups;
//! - the five drop zones a dragged tab lands in, its ghost and Esc
//!   ([`drop`]);
//! - the centre with nothing open ([`empty`]);
//! - the hidden sidebar's strip, left of everything.

mod drop;
mod edges;
mod editor_tabs;
mod empty;
pub(crate) mod file_window;
pub(crate) mod menus;
mod panel_tabs;

use std::{rc::Rc, sync::Arc};

use gpui_kit::base::{ResizeHandleContext, ResizeHandleState};
use gpui_kit::component::dock::{
    BasePanelView, ClosePanel, DockArea, DockAreaRenderer, DockContext, DockPlacement, DockSkin, DropIndicator, NodeId, PanelId,
    PanelState, TabGroupContext, TabGroupRenderer,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{theme::tokens, workspace::Workspace};

pub(crate) use edges::{DESIGN_FRAME, Holds, default_dock_size, holds, pane_size};

/// The Code view's left panel (Files, Search, Outline), which draws its own
/// header.
pub(crate) const SIDEBAR: &str = "dove.sidebar";
/// The Code view's agents panel, which draws its own header.
pub(crate) const AGENTS_PANEL: &str = "dove.agents-panel";
/// The sidebar's width, the agents panel's and the bottom panel's height in
/// the default layout, each without the hairline beside it.
pub(crate) const SIDEBAR_WIDTH: Pixels = px(264.);
pub(crate) const AGENTS_WIDTH: Pixels = px(344.);
pub(crate) const BOTTOM_HEIGHT: Pixels = px(270.);
/// The hidden sidebar's strip of tabs.
const RAIL_WIDTH: Pixels = px(36.);
/// The session id base gives host-owned drags (`AnyDrag`) in a
/// [`DropIndicator`]; a dragged tab always has a non-zero one.
const ITEM_DRAG_SESSION_ID: u64 = 0;

/// Whether the panel named `panel_name` is drawn with no tab bar or frame:
/// the sidebar, the agents panel and every page draw their own header.
pub(crate) fn is_bare(panel_name: &str) -> bool {
    panel_name == SIDEBAR || panel_name == AGENTS_PANEL || crate::pages::is_page(panel_name)
}

/// Build a [`DockArea`] drawn with dove's chrome, and the gpui-component skin
/// handle underneath it (for its settings). Its panes close, split and move
/// through `workspace` (its `close_panel` is the one way a pane closes).
pub fn dock_area(
    id: impl Into<SharedString>,
    version: Option<usize>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<DockArea>, Rc<DockSkin>) {
    let id: SharedString = id.into();
    let binary = id == crate::views::ViewKind::Binary.dock_id();
    let mut skin = None;
    let area = cx.new(|cx| {
        let inner = DockSkin::new(cx);
        skin = Some(inner.clone());
        let renderer = Rc::new(DoveDock { inner, area: cx.weak_entity(), workspace, edges: Rc::default(), binary });
        let mut area = DockArea::new(id, version, window, cx).with_renderer(renderer);
        // A hidden bottom panel takes no room: Settings › Layout and the
        // panel's own buttons bring it back, not a strip.
        let mut arrangement = area.arrangement();
        arrangement.closed_bottom_strip = false;
        area.set_arrangement(arrangement, cx);
        area
    });
    (area, skin.expect("the dock area constructor ran"))
}

/// Whether `area` is the Binary view's dock, whose chrome differs from the
/// Code view's where its frames do (its empty centre, its bottom tabs).
pub(crate) fn is_binary(area: &WeakEntity<DockArea>, cx: &App) -> bool {
    area.upgrade().is_some_and(|area| area.read(cx).id() == crate::views::ViewKind::Binary.dock_id())
}

/// Text on a blue fill (the size tooltip, the drop zone's label): white in
/// either theme.
fn on_blue(t: &crate::theme::Tokens) -> Hsla {
    if t.dark { t.mark_bg } else { t.on_primary }
}

/// Close `panel` the way every close affordance does.
fn close_panel(workspace: &WeakEntity<Workspace>, panel: PanelId, window: &mut Window, cx: &mut App) {
    let _ = workspace.update(cx, |workspace, cx| workspace.close_panel(panel, window, cx));
}

/// What a group is drawn as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    /// A group of the centre: files and the other editors, under the 38px
    /// tab bar.
    Editor,
    /// A group of a dock: the bottom panel's tabs.
    Panel,
    /// A panel that draws its own header: no chrome at all.
    Bare,
}

fn region(area: &WeakEntity<DockArea>, group: &TabGroupContext, cx: &App) -> Region {
    let shown = group.active_panel().or_else(|| group.panels().first());
    if shown.is_some_and(|panel| is_bare(panel.panel_name(cx))) {
        return Region::Bare;
    }
    let in_centre = area
        .upgrade()
        .and_then(|area| area.read(cx).layout(DockPlacement::Center).map(|tree| tree.find_node(group.node()).is_some()))
        .unwrap_or(true);
    if in_centre { Region::Editor } else { Region::Panel }
}

/// The area renderer: gpui-component's skin for structure, ours for chrome.
struct DoveDock {
    inner: Rc<DockSkin>,
    area: WeakEntity<DockArea>,
    workspace: WeakEntity<Workspace>,
    edges: Rc<edges::Edges>,
    /// The Binary view's dock: known when it is made, as the dock can't
    /// be read while it draws.
    binary: bool,
}

impl DockAreaRenderer for DoveDock {
    /// No fill (the window's colour is the hairlines), the hidden sidebar's
    /// strip first in the row, and the area's bounds for the edges.
    fn frame(&self, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let edges = self.edges.clone();
        let rail = self.workspace.upgrade().and_then(|workspace| workspace.read(cx).sidebar_rail(cx));
        div()
            .id("dove-dock-area")
            .child(canvas(move |bounds, _, _| edges.set_area(bounds), |_, _, _, _| {}).absolute().size_full())
            .when_some(rail, |this, rail| {
                let t = tokens(cx);
                this.child(
                    div()
                        .id("dove-sidebar-rail")
                        .flex_none()
                        .h_full()
                        .w(RAIL_WIDTH + px(1.))
                        .pr(px(1.))
                        .child(div().size_full().bg(t.chrome_bg).overflow_hidden().child(rail)),
                )
            })
    }

    /// The column of the centre and the bottom panel: a 1px gap between
    /// them is the hairline.
    fn center_frame(&self, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id("dove-dock-centre")
    }

    /// The centre with nothing open: recent files and the main shortcuts.
    fn render_empty_center(&self, root: NodeId, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        // The Binary view with nothing open: state 1.
        if self.binary {
            return Some(crate::pages::binary::home::render(self.workspace.clone(), window, cx));
        }
        Some(empty::render(root, self.area.clone(), self.workspace.clone(), window, cx))
    }

    fn split_frame(&self, node: NodeId, _: Axis, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id(("dove-split-frame", node.as_u64() as usize))
    }

    /// The hairline between two split groups, which lights up blue while the
    /// pointer is on it and while it is dragged.
    fn render_split_handle(&self, handle: &ResizeHandleContext, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let t = tokens(cx);
        let active = !matches!(handle.state(), ResizeHandleState::Idle);
        let axis = handle.axis();
        let width = if active { px(3.) } else { px(1.) };
        Some(
            div()
                .flex_none()
                .bg(if active { t.blue } else { t.hairline })
                .map(|line| match axis {
                    Axis::Horizontal => line.h_full().w(width).ml((px(1.) - width) / 2.),
                    Axis::Vertical => line.w_full().h(width).mt((px(1.) - width) / 2.),
                })
                .into_any_element(),
        )
    }

    /// The dock's content, the hairline on its inner edge and the edge that
    /// resizes and hides it (see [`edges`]).
    fn render_dock(&self, dock: &DockContext, content: AnyElement, window: &mut Window, cx: &mut App) -> AnyElement {
        edges::render(dock, content, &self.edges, &self.area, window, cx)
    }

    fn build_placeholder(&self, state: &PanelState, window: &mut Window, cx: &mut App) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(DoveTabs { inner: self.inner.tab_group_renderer(), area: self.area.clone(), workspace: self.workspace.clone() })
    }
}

/// One tab group's chrome.
struct DoveTabs {
    /// gpui-component's group renderer: the zoom/close actions on the frame,
    /// the panel content and the drop placeholder of host-owned drags.
    inner: Rc<dyn TabGroupRenderer>,
    area: WeakEntity<DockArea>,
    workspace: WeakEntity<Workspace>,
}

impl TabGroupRenderer for DoveTabs {
    /// The skin's frame (it carries the zoom and close actions) with the
    /// region's fill. Close (the dock's action, from a menu or the palette)
    /// is taken before the skin's own handler and closes the shown pane the
    /// way its ✕ does.
    fn frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let t = tokens(cx);
        let region = region(&self.area, group, cx);
        let shown = (!group.is_collapsed()).then(|| group.active_panel().map(|panel| panel.panel_id(cx))).flatten();
        let workspace = self.workspace.clone();
        let frame = self.inner.frame(group, window, cx).relative();
        let frame = match region {
            Region::Bare => frame.bg(t.chrome_bg),
            Region::Editor | Region::Panel => frame.bg(t.panel_bg),
        };
        // Where this pane is, for the agents' `screenshot` tool (`pane:<title>`).
        let frame = match group.active_panel() {
            Some(panel) if !group.is_collapsed() => {
                let node = group.node().as_u64();
                let title = gpui_kit::component::dock::PanelHandle::of(panel)
                    .and_then(|handle| handle.tab_name(cx))
                    .unwrap_or_else(|| SharedString::new_static(panel.panel_name(cx)));
                frame.child(
                    canvas(
                        move |bounds, window, cx| {
                            crate::agents::AgentStore::read_global(cx).record_pane(window.window_handle().window_id(), node, &title, bounds)
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
            }
            _ => frame,
        };
        // Closing a file an agent changed without keeping it asks first.
        let asks = (region == Region::Editor).then(|| shown.and_then(|panel| editor_tabs::close_asks(group, panel, window, cx))).flatten();
        frame.when_some(shown, |this, panel| {
            this.capture_action(move |_: &ClosePanel, window, cx| {
                cx.stop_propagation();
                match &asks {
                    Some(bar) => editor_tabs::ask_close(bar, panel, cx),
                    None => close_panel(&workspace, panel, window, cx),
                }
            })
        })
    }

    fn content_frame(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id("dove-pane-content")
    }

    fn render_tab_bar(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        if group.active_panel().is_none() && group.panels().is_empty() {
            return Empty.into_any_element();
        }
        match region(&self.area, group, cx) {
            Region::Bare => Empty.into_any_element(),
            Region::Editor => editor_tabs::render(group, &self.area, &self.workspace, window, cx),
            Region::Panel => panel_tabs::render(group, &self.area, &self.workspace, window, cx),
        }
    }

    /// The skin's panel content, with the drop zones laid over it while a
    /// tab is dragged (see [`drop`]), and the bottom panel's "no terminals"
    /// cover when its Terminal tab is picked with none open.
    fn render_active_panel(&self, panel: AnyView, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        let region = region(&self.area, group, cx);
        if region == Region::Panel && panel_tabs::covered(group, window, cx) {
            return panel_tabs::render_cover(group, &self.workspace, window, cx);
        }
        let content = self.inner.render_active_panel(panel, group, window, cx);
        if region == Region::Bare || group.is_collapsed() || !group.is_droppable() {
            return content;
        }
        drop::over_content(content, group, &self.area, window, cx)
    }

    /// Only host-owned drags (`AnyDrag`) use base's indicator; a dragged tab
    /// is shown by dove's own drop zones.
    fn render_drop_indicator(&self, indicator: DropIndicator, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
        if indicator.drag_session_id() != ITEM_DRAG_SESSION_ID {
            return None;
        }
        self.inner.render_drop_indicator(indicator, window, cx)
    }

    fn render_empty(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> Option<AnyElement> {
        None
    }
}
