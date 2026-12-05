//! Dove's dock chrome: every tab group drawn as an island.
//!
//! gpui-component's [`DockSkin`] draws a 30 px title strip and boxed tabs, and
//! offers no hook for either, so this renderer wraps it: the resize and zoom
//! behaviour, the panel content and the drop placeholder for host-owned drags
//! stay the skin's, while the island, its 40 px header, the underlined tabs,
//! the focus ring, the dividers and the drop zones a dragged tab splits or
//! joins a group through ([`DropZone`]) are drawn here from the `Panel`
//! traits (title, title suffix, dropdown menu) each pane already implements
//! and the header tools ([`Tools`]) of dove's panes.
//!
//! In the Compact layout (`Tokens::compact`) the same islands lie flush:
//! square, a hairline on their top and left edges for the dividers, boxed
//! tabs, and a line over the focused one's header in place of the ring.
//! The left dock is the side bar there, under a row of buttons for what
//! it shows ([`activity_row`]).
//!
//! A tab group's frame clips its children, so the island sits inset by half
//! the pane gap inside it and the group's content is laid out beneath the
//! island's header. The focus glow would be cut off by that clip, so the dock
//! area paints it beneath every island ([`FocusGlow`]).

use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::{Spring, spring};
use gpui_kit::base::{HandleEdge, ResizeHandleContext, ResizeHandleRenderer, ResizeHandleState, resize_handle};
use gpui_kit::component::{
    Icon, Placement, Sizable as _,
    badge::Badge,
    button::{Button, ButtonVariants as _},
    v_flex,
    dock::{
        AnyDrag, BasePanelView, ClosePanel, DockArea, DockAreaRenderer, DockContext, DockEvent,
        DockPlacement, DockSkin, DragPanel, DropIndicator, InsertTarget, NodeId, PanelControl, PanelHandle,
        PanelId, PanelState, TabGroupContext, TabGroupRenderer, ToggleZoom,
    },
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::{CloseFile, FileFinder, NestOverview, ToggleExplorer, ToggleGitPanel},
    motion,
    panes::{
        PaneDeps, debug::ShowDebug,
        HOVER_EASE, SELECT_EASE, Tools, ease, ease_id, explorer::ExplorerPanel, file::FilePanel, git::GitPanel, mix,
        problems::ProblemsPanel, terminal::TerminalPanel, tests::explorer::TestsPanel, watch::WatchPanel,
    },
    theme::tokens,
};

/// Left and right padding of a pane header.
const HEADER_PAD_LEFT: Pixels = px(10.);
const HEADER_PAD_RIGHT: Pixels = px(8.);
/// Space between the header's parts: the tab strip, the drop room past it,
/// the title suffix and the toolbar.
const HEADER_GAP: Pixels = px(8.);
/// Space between neighbouring tabs.
const TAB_GAP: Pixels = px(26.);
/// A button of the row over the Compact layout's side bar.
const ACTIVITY_BUTTON: Pixels = px(26.);
/// Left and right padding of a boxed tab (the Compact layout's).
const BOXED_TAB_PAD: Pixels = px(12.);
/// The narrowest a tab shrinks to (its label ellipsized) before the strip
/// scrolls instead, and the room the strip keeps before toolbar tools give
/// way to it.
const TAB_MIN_WIDTH: Pixels = px(56.);
/// Room kept past the last tab, for dropping a tab at the end, before the
/// toolbar's tools give way.
const TAB_END_MIN_WIDTH: Pixels = px(16.);
/// A small icon button in the toolbar, and the space between two.
const CONTROL_SIZE: Pixels = px(24.);
const TOOLBAR_GAP: Pixels = px(4.);
/// How far the active tab's underline is inset from the tab's edges.
const UNDERLINE_INSET: Pixels = px(2.);
/// Width of a pane's resting border (the focused ring is
/// `Tokens::pane_focus_border`).
const BORDER: Pixels = px(1.);
/// Size reported to the dock for the preview that follows a dragged tab.
const DRAG_PREVIEW_SIZE: Size<Pixels> = size(px(120.), px(30.));
/// Thickness of a divider's hover pill.
const HANDLE_PILL: Pixels = px(3.);
/// Space between a tab's title and its close button, and the button's size.
const TAB_CLOSE_GAP: Pixels = px(7.);
const TAB_CLOSE_SIZE: Pixels = px(16.);
/// How small the close button's ✕ starts as it grows in.
const TAB_CLOSE_MIN_SCALE: f32 = 0.6;
/// How deep (as a fraction of the group's width or height) each edge's
/// split zone reaches into a group's content while a tab is dragged over it.
const DROP_EDGE_BAND: f32 = 0.25;
/// Response of the spring that carries the drop preview between zones
/// (before the pace scales it), and how far it sits inside its region.
const DROP_SPRING: Duration = Duration::from_millis(260);
const DROP_PREVIEW_INSET: Pixels = px(6.);
/// The session id base gives host-owned drags (`AnyDrag`) in a
/// [`DropIndicator`]; a dragged tab always has a non-zero one.
const ITEM_DRAG_SESSION_ID: u64 = 0;
/// The empty canvas's one line, shown while the centre holds no pane.
const EMPTY_CANVAS: &str = concat!("Empty. Add a block from the dock or ", crate::actions::secondary_name!(), "+K.");

/// Closes a pane by id, the one way every close affordance closes one
/// ([`Workspace::close_panel`]: the pane's own pre-close step, then out of
/// its dock, whichever dock and however alone). The workspace hands it to
/// [`dock_area`].
///
/// [`Workspace::close_panel`]: crate::workspace::Workspace::close_panel
pub(crate) type CloseHandler = Rc<dyn Fn(PanelId, &mut Window, &mut App)>;

/// Build a [`DockArea`] drawn with dove's chrome, and the gpui-component skin
/// handle underneath it (for its settings). Same shape as
/// [`DockSkin::dock_area`], which it replaces, plus how its panes close.
pub fn dock_area(
    id: impl Into<SharedString>,
    version: Option<usize>,
    close: CloseHandler,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<DockArea>, Rc<DockSkin>) {
    let mut skin = None;
    let area = cx.new(|cx| {
        let inner = DockSkin::new(cx);
        skin = Some(inner.clone());
        let renderer = Rc::new(DoveDock {
            inner,
            area: cx.weak_entity(),
            resizing: Rc::new(Cell::new(None)),
            handle: Rc::new(render_handle),
            glow: Rc::default(),
            close,
        });
        DockArea::new(id, version, window, cx).with_renderer(renderer)
    });
    (area, skin.expect("the dock area constructor ran"))
}

/// The area renderer: gpui-component's skin for structure, ours for chrome.
struct DoveDock {
    inner: Rc<DockSkin>,
    area: WeakEntity<DockArea>,
    /// The dock whose edge is being dragged, if any. Only one can be.
    resizing: Rc<Cell<Option<DockPlacement>>>,
    /// The divider appearance, built once and shared by every handle.
    handle: ResizeHandleRenderer,
    glow: Rc<FocusGlow>,
    close: CloseHandler,
}

/// The soft glow around the focused island.
///
/// Base clips every tab group (and every split slot) at its bounds, so a
/// shadow on the island is cut off half a pane gap out, as a hard second
/// line. Instead the focused island records where it is during prepaint,
/// and the dock area paints the glow beneath every island, unclipped, where
/// it can spill into the gaps.
#[derive(Default)]
struct FocusGlow {
    /// The focused island's bounds and ring strength, this frame.
    island: Cell<Option<(Bounds<Pixels>, f32)>>,
}

impl FocusGlow {
    fn paint(&self, window: &mut Window, cx: &App) {
        let Some((bounds, ring)) = self.island.take() else {
            return;
        };
        let t = tokens(cx);
        let glow = &t.pane_focus_shadow;
        window.paint_drop_shadows(
            bounds,
            Corners::all(t.radius_pane),
            &[BoxShadow {
                color: glow.color.opacity(ring),
                ..glow.clone()
            }],
        );
    }
}

impl DockAreaRenderer for DoveDock {
    /// The skin's frame, with the focus glow as its first child so it
    /// paints beneath the docks and the centre.
    fn frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let prepaint = self.glow.clone();
        let paint = self.glow.clone();
        DockAreaRenderer::frame(&*self.inner, window, cx).child(
            // Prepainted before every island, painted after they have all
            // been prepainted.
            canvas(move |_, _, _| prepaint.island.set(None), move |_, _, window, cx| paint.paint(window, cx))
                .absolute()
                .size_0(),
        )
    }

    fn center_frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        DockAreaRenderer::center_frame(&*self.inner, window, cx)
    }

    /// The empty canvas: the window colour with one quiet line. A tab
    /// dragged over it shows where it lands, and dropped, it takes the
    /// centre.
    fn render_empty_center(&self, root: NodeId, _: &mut Window, cx: &mut App) -> Option<AnyElement> {
        let t = tokens(cx);
        let (tint, border) = (t.accent_tint, t.accent_border);
        let area = self.area.clone();
        Some(
            div()
                .id("dove-empty-centre")
                .group("dove-empty-centre")
                .relative()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .items_center()
                .justify_center()
                .on_drop::<DragPanel>(move |drag, window, cx| {
                    let target = DropZone::Split(Placement::Right).target(root);
                    let panel = drag.panel();
                    let _ = area.update(cx, |area, cx| area.move_panel(panel, target, window, cx));
                })
                .child(
                    div().absolute().inset_0().p(DROP_PREVIEW_INSET).child(
                        div()
                            .size_full()
                            .rounded(t.radius_pane)
                            .border_2()
                            .border_color(transparent_black())
                            .group_drag_over::<DragPanel>("dove-empty-centre", move |style| {
                                style.bg(tint).border_color(border)
                            }),
                    ),
                )
                .child(
                    div()
                        .text_size(t.row_size)
                        .text_color(t.text_muted)
                        .child(EMPTY_CANVAS),
                )
                .into_any_element(),
        )
    }

    /// Transparent: the window shows between the islands.
    fn split_frame(&self, node: NodeId, _: Axis, _: &mut Window, _: &mut App) -> Stateful<Div> {
        div().id(("dove-split-frame", node.as_u64() as usize))
    }

    fn render_split_handle(
        &self,
        handle: &ResizeHandleContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        (self.handle)(handle, window, cx)
    }

    /// The dock's content plus the edge it is resized by, drawn with our
    /// divider (the skin's own draws a hairline across the pane gap).
    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let placement = dock.placement();
        let content = if placement == DockPlacement::Left && tokens(cx).compact {
            v_flex()
                .size_full()
                .child(activity_row(cx))
                .child(div().flex().flex_1().min_h_0().child(content))
                .into_any_element()
        } else {
            content
        };
        // One id per placement: the docks render under one stateful ancestor,
        // and a shared id would share the handles' element state.
        let id = match placement {
            DockPlacement::Left => "dove-resize-left",
            DockPlacement::Right => "dove-resize-right",
            DockPlacement::Bottom => "dove-resize-bottom",
            DockPlacement::Center => "dove-resize-center",
        };
        let edge = match placement {
            DockPlacement::Left => HandleEdge::Trailing,
            _ => HandleEdge::Leading,
        };
        let resizing = self.resizing.clone();
        div()
            .flex()
            .size_full()
            .relative()
            .child(content)
            .child(
                resize_handle::<DockResize, DockResize>(id, placement.axis())
                    .with_appearance(self.handle.clone())
                    .inside(edge)
                    .on_drag(DockResize, move |info, _, _, cx| {
                        cx.stop_propagation();
                        resizing.set(Some(placement));
                        cx.new(|_| info.clone())
                    }),
            )
            .child(DockResizeTracker {
                dock: dock.clone(),
                resizing: self.resizing.clone(),
                area: self.area.clone(),
            })
            .into_any_element()
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(DoveTabs {
            inner: self.inner.tab_group_renderer(),
            area: self.area.clone(),
            strip: Rc::default(),
            fit: Rc::default(),
            glow: self.glow.clone(),
            focused_since: Cell::new(None),
            close: self.close.clone(),
        })
    }
}

/// The row over the Compact layout's side bar: the files, finding one, git
/// (with the count of changed files), the debugger and every block.
fn activity_row(cx: &App) -> Div {
    let t = tokens(cx);
    let changes = cx
        .try_global::<PaneDeps>()
        .and_then(|deps| deps.project.read(cx).git().map(|git| git.files.len()))
        .unwrap_or(0);
    let button = |id: &'static str, icon: IconName, label: &'static str, action: Box<dyn Action>| {
        Button::new(id)
            .ghost()
            .size(ACTIVITY_BUTTON)
            .p_0()
            .tab_stop(false)
            .child(Icon::new(icon).size(px(16.)).text_color(t.text_secondary))
            .tooltip_with_action(label, action.as_ref(), None)
            .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
    };
    h_flex()
        .flex_none()
        .h(t.pane_header_height)
        .pl(HEADER_PAD_LEFT - px(4.))
        .gap(px(4.))
        .border_t_1()
        .border_color(t.border)
        .bg(t.panel_bg)
        .child(button("activity-files", IconName::Folder, "Files", Box::new(ToggleExplorer)))
        .child(button("activity-find", IconName::Search, "Open file", Box::new(FileFinder)))
        .child(
            Badge::new()
                .count(changes)
                .max(99)
                .child(button("activity-git", IconName::GitBranch, "Git changes", Box::new(ToggleGitPanel))),
        )
        .child(button("activity-debug", IconName::Bug, "Debugger", Box::new(ShowDebug)))
        .child(button("activity-blocks", IconName::LayoutGrid, "All blocks", Box::new(NestOverview)))
}

/// A divider: invisible at rest (the pane gap is the divider), with a pill
/// that grows and firms up as the pointer engages it.
fn render_handle(handle: &ResizeHandleContext, window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let t = tokens(cx);
    let (length, alpha) = match handle.state() {
        ResizeHandleState::Idle => (px(0.), 0.),
        ResizeHandleState::Hovered => (px(20.), 0.35),
        ResizeHandleState::Pressed => (px(28.), 0.6),
        ResizeHandleState::Dragging => (px(44.), 0.9),
    };
    let length = ease(ease_id("dove-handle-length", 0), length, HOVER_EASE, window, cx);
    let alpha = ease(ease_id("dove-handle-alpha", 0), alpha, HOVER_EASE, window, cx).clamp(0., 1.);
    let axis = handle.axis();
    let line = div()
        .flex_none()
        .flex()
        .map(|line| match axis {
            Axis::Horizontal => line.w(px(1.)).h_full().items_center(),
            Axis::Vertical => line.h(px(1.)).w_full().items_start().justify_center(),
        })
        .when(length > px(0.5), |line| {
            let pill = div()
                .flex_none()
                .rounded_full()
                .bg(t.text_muted)
                .opacity(alpha)
                .map(|pill| match axis {
                    Axis::Horizontal => pill.w(HANDLE_PILL).h(length).ml((HANDLE_PILL - px(1.)) * -0.5),
                    Axis::Vertical => pill.h(HANDLE_PILL).w(length).mt((HANDLE_PILL - px(1.)) * -0.5),
                });
            // A dock edge's hairline is the dock's outermost pixel, where its
            // clip would cut the pill in half; deferring paints it above.
            line.child(match handle.edge() {
                Some(_) => deferred(pill).into_any_element(),
                None => pill.into_any_element(),
            })
        })
        .into_any_element();
    Some(line)
}

/// The payload a dock edge drags; it draws nothing.
#[derive(Clone)]
struct DockResize;

impl Render for DockResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Turns window mouse moves into dock resizing while a dock edge is dragged.
/// Registered from `paint`, the only place window-level listeners can be.
struct DockResizeTracker {
    dock: DockContext,
    resizing: Rc<Cell<Option<DockPlacement>>>,
    area: WeakEntity<DockArea>,
}

impl IntoElement for DockResizeTracker {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for DockResizeTracker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (window.request_layout(Style::default(), None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        _: &mut App,
    ) {
        let placement = self.dock.placement();
        window.on_mouse_event({
            let dock = self.dock.clone();
            let resizing = self.resizing.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase.bubble() && resizing.get() == Some(placement) {
                    dock.resize_to(event.position, window, cx);
                }
            }
        });
        window.on_mouse_event({
            let dock = self.dock.clone();
            let resizing = self.resizing.clone();
            let area = self.area.clone();
            move |_: &MouseUpEvent, phase, window, cx| {
                if !phase.bubble() || resizing.get() != Some(placement) {
                    return;
                }
                resizing.set(None);
                dock.end_resize(window, cx);
                // The size lives on the dock, not in the layout tree, so
                // nothing else tells the workspace to persist it.
                let _ = area.update(cx, |_, cx| cx.emit(DockEvent::LayoutChanged));
            }
        });
    }
}

/// One tab group's chrome. Built once per group, so the tab strip's scroll
/// position and the focus ring belong to the group they draw.
struct DoveTabs {
    /// gpui-component's group renderer: the zoom/close actions on the frame,
    /// the panel content and the drop placeholder of host-owned drags.
    inner: Rc<dyn TabGroupRenderer>,
    area: WeakEntity<DockArea>,
    strip: Rc<TabStrip>,
    fit: Rc<HeaderFit>,
    glow: Rc<FocusGlow>,
    /// When this group took focus, while it holds it. The ring eases in
    /// from then and is gone the first frame the group no longer holds focus.
    focused_since: Cell<Option<Instant>>,
    close: CloseHandler,
}

/// The header's width and its title suffix's, from the latest layout. They
/// decide how many toolbar tools fit beside the title; a change is measured
/// after this frame's layout, so the next frame draws the new fit.
#[derive(Default)]
struct HeaderFit {
    /// `None` until the header has been laid out once.
    header: Cell<Option<Pixels>>,
    suffix: Cell<Pixels>,
}

impl HeaderFit {
    fn measure_header(&self, width: Pixels, window: &mut Window) {
        if self.header.replace(Some(width)) != Some(width) {
            window.request_animation_frame();
        }
    }

    fn measure_suffix(&self, width: Pixels, window: &mut Window) {
        if self.suffix.replace(width) != width {
            window.request_animation_frame();
        }
    }

    /// How many of `collapsible` toolbar controls fit beside a
    /// `TAB_MIN_WIDTH` tab strip, its drop room, the suffix and the `fixed`
    /// controls that always show.
    fn fitting(&self, collapsible: usize, fixed: usize, has_suffix: bool) -> usize {
        let Some(header) = self.header.get() else {
            return collapsible;
        };
        let mut used = HEADER_PAD_LEFT
            + HEADER_PAD_RIGHT
            + TAB_MIN_WIDTH
            + HEADER_GAP
            + TAB_END_MIN_WIDTH
            + HEADER_GAP
            + CONTROL_SIZE * fixed as f32
            + TOOLBAR_GAP * fixed.saturating_sub(1) as f32;
        if has_suffix {
            used = used + self.suffix.get() + HEADER_GAP;
        }
        let room = f32::from(header - used);
        if room <= 0. {
            return 0;
        }
        ((room / f32::from(CONTROL_SIZE + TOOLBAR_GAP)) as usize).min(collapsible)
    }
}

/// The header tools of a dove pane.
fn pane_tools(panel: &Arc<dyn BasePanelView>, cx: &App) -> Option<Tools> {
    let view = panel.view();
    if let Ok(file) = view.clone().downcast::<FilePanel>() {
        Some(file.read(cx).tools().clone())
    } else if let Ok(terminal) = view.clone().downcast::<TerminalPanel>() {
        Some(terminal.read(cx).tools().clone())
    } else if let Ok(explorer) = view.clone().downcast::<ExplorerPanel>() {
        Some(explorer.read(cx).tools().clone())
    } else if let Ok(git) = view.clone().downcast::<GitPanel>() {
        Some(git.read(cx).tools().clone())
    } else if let Ok(history) = view.clone().downcast::<super::git_graph::HistoryPanel>() {
        Some(history.read(cx).tools().clone())
    } else if let Ok(card) = view.clone().downcast::<super::flow::FlowCardPanel>() {
        Some(card.read(cx).tools().clone())
    } else if let Ok(problems) = view.clone().downcast::<ProblemsPanel>() {
        Some(problems.read(cx).tools().clone())
    } else if let Ok(tests) = view.clone().downcast::<TestsPanel>() {
        Some(tests.read(cx).tools().clone())
    } else if let Ok(console) = view.clone().downcast::<super::debug::console::ConsolePanel>() {
        Some(console.read(cx).tools().clone())
    } else if let Ok(asm) = view.clone().downcast::<super::disasm::asm::AsmPanel>() {
        Some(asm.read(cx).tools().clone())
    } else if let Ok(watch) = view.downcast::<WatchPanel>() {
        Some(watch.read(cx).tools().clone())
    } else {
        None
    }
}

/// A tab group's scrolling tab strip, and what keeps its displayed tab in
/// view: when the displayed tab or the set of tabs changes, and when the
/// strip changes width (a new, moved or resized group).
#[derive(Default)]
struct TabStrip {
    scroll: ScrollHandle,
    /// The displayed tab's index among the drawn tabs, and how many tabs are
    /// drawn, as of the latest frame.
    shown: Cell<Option<(Option<usize>, usize)>>,
    /// The strip's width as of the latest frame.
    width: Cell<Pixels>,
    /// The displayed tab still has to be brought into view.
    reveal: Cell<bool>,
}

impl TabStrip {
    /// Record what this frame draws: `target` is the displayed tab's index
    /// among the `count` drawn tabs.
    fn show(&self, target: Option<usize>, count: usize) {
        if self.shown.replace(Some((target, count))) == Some((target, count)) {
            return;
        }
        self.reveal.set(true);
        // Lands this frame when the strip has not moved; `settle` checks it
        // against this frame's layout either way.
        if let Some(ix) = target {
            self.scroll.scroll_to_item(ix);
        }
    }

    /// Run right after the strip's prepaint. `ScrollHandle::scroll_to_item`
    /// measures this frame's tabs against the strip's bounds from the frame
    /// before, which are empty for a new group and stale for one that moved
    /// or was resized, so the displayed tab could stay scrolled out of view.
    /// This measures both from this frame and corrects the offset.
    fn settle(&self, window: &mut Window) {
        let viewport = self.scroll.bounds();
        if self.width.replace(viewport.size.width) != viewport.size.width {
            self.reveal.set(true);
        }
        if !self.reveal.replace(false) {
            return;
        }
        let Some(tab) = self
            .shown
            .get()
            .and_then(|(target, _)| target)
            .and_then(|ix| self.scroll.bounds_for_item(ix))
        else {
            return;
        };
        // Tab bounds are laid out without the strip's own scroll offset.
        let offset = self.scroll.offset();
        let x = if tab.size.width >= viewport.size.width || tab.left() + offset.x < viewport.left() {
            viewport.left() - tab.left()
        } else if tab.right() + offset.x > viewport.right() {
            viewport.right() - tab.right()
        } else {
            offset.x
        };
        let x = x.clamp(-self.scroll.max_offset().x, px(0.));
        if x != offset.x {
            self.scroll.set_offset(point(x, offset.y));
            // The tabs are already placed for this frame; draw the next.
            window.request_animation_frame();
        }
    }
}

/// Where a tab dragged over a group's content would land: split off to one
/// side of the group, or added to it as a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropZone {
    Tabs,
    Split(Placement),
}

impl DropZone {
    /// The zone under `position` in a group whose content is `bounds`: the
    /// nearest edge when it is within `DROP_EDGE_BAND` of it (by fraction of
    /// the group's size, so corners divide diagonally), else the centre.
    fn at(bounds: Bounds<Pixels>, position: Point<Pixels>) -> Self {
        let width = f32::from(bounds.size.width).max(1.);
        let height = f32::from(bounds.size.height).max(1.);
        let x = f32::from(position.x - bounds.left()) / width;
        let y = f32::from(position.y - bounds.top()) / height;
        let mut nearest = (x, Placement::Left);
        for edge in [(1. - x, Placement::Right), (y, Placement::Top), (1. - y, Placement::Bottom)] {
            if edge.0 < nearest.0 {
                nearest = edge;
            }
        }
        if nearest.0 < DROP_EDGE_BAND { Self::Split(nearest.1) } else { Self::Tabs }
    }

    /// The region the dropped tab would take, as fractions of the group's
    /// content: `(left, top, right, bottom)`. A split shares the group
    /// equally, so it takes the half on its side.
    fn region(self) -> [f32; 4] {
        match self {
            Self::Tabs => [0., 0., 1., 1.],
            Self::Split(Placement::Left) => [0., 0., 0.5, 1.],
            Self::Split(Placement::Right) => [0.5, 0., 1., 1.],
            Self::Split(Placement::Top) => [0., 0., 1., 0.5],
            Self::Split(Placement::Bottom) => [0., 0.5, 1., 1.],
        }
    }

    /// What the dock does with a tab dropped here, on group `node`.
    fn target(self, node: NodeId) -> InsertTarget {
        match self {
            Self::Tabs => InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            },
            Self::Split(placement) => InsertTarget::Split {
                node,
                placement,
                size: None,
            },
        }
    }

    /// Whether dropping `drag` here would change nothing: a tab put back
    /// into its own group, or split off a group it is alone in (base
    /// refuses both the same way).
    fn is_noop(self, drag: &DragPanel, node: NodeId, panels: usize) -> bool {
        drag.source() == node && (self == Self::Tabs || panels <= 1)
    }
}

/// Where the zoom control goes for the displayed panel, if anywhere: the
/// panel has to offer one and base has to allow zooming it.
fn zoom_control(group: &TabGroupContext, cx: &App) -> Option<PanelControl> {
    let panel = group.active_panel()?;
    panel
        .zoomable(cx)
        .then(|| PanelHandle::of(panel).and_then(|handle| handle.zoom_control(cx)))
        .flatten()
}

impl DoveTabs {
    fn render_tab(
        &self,
        group: &TabGroupContext,
        ix: usize,
        selected: bool,
        underline: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let t = tokens(cx);
        // Compact marks the active tab of several with a raised box.
        let boxed = t.compact && underline;
        let panel = &group.panels()[ix];
        let node = group.node();
        let key = (node.as_u64() << 16) | ix as u64;
        let collapsed = group.is_collapsed();

        let hover_state = window.use_keyed_state(ease_id("dove-tab-hover", key), cx, |_, _| false);
        let hovered = *hover_state.read(cx);
        let active = ease(
            ease_id("dove-tab-active", key),
            if selected { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let hover = ease(
            ease_id("dove-tab-hovered", key),
            if hovered { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );
        let color = mix(mix(t.text_muted, t.text_secondary, hover), t.text, active);
        // Closing goes through the workspace (`CloseHandler`), which the
        // group's own constraints (a dock's last panel stays) do not apply to.
        let closable = !collapsed && panel.closable(cx);
        let title = match PanelHandle::of(panel) {
            Some(handle) => handle.title(window, cx),
            None => SharedString::new_static(panel.panel_name(cx)).into_any_element(),
        };
        let drag = (!collapsed && group.is_draggable())
            .then(|| group.drag_panel(ix, cx))
            .flatten();
        let droppable = !collapsed && group.is_droppable();

        div()
            .id(("dove-tab", ix))
            .relative()
            .h_full()
            .flex()
            // The shown tab keeps its whole title; the others shrink (to
            // `TAB_MIN_WIDTH`, then the strip scrolls) so a crowded block
            // still says what it is showing.
            .flex_shrink(if selected { 0. } else { 1. })
            .min_w(TAB_MIN_WIDTH)
            .overflow_hidden()
            .items_center()
            .map(|this| {
                if boxed {
                    this.px(BOXED_TAB_PAD)
                        .border_r_1()
                        .border_color(t.border)
                        .bg(t.raised_bg.opacity(active))
                } else {
                    this.px(px(4.))
                }
            })
            .text_size(t.row_size)
            .text_color(color)
            .font_weight(if active > 0.5 { FontWeight::MEDIUM } else { FontWeight::NORMAL })
            .cursor_pointer()
            // A block, so the title is laid out at this wrapper's width
            // rather than its own, and its labels ellipsize as the tab shrinks.
            .child(div().min_w_0().overflow_hidden().child(title))
            .when(closable, |this| {
                this.child(self.render_tab_close(panel.panel_id(cx), ix, hovered, cx))
            })
            .when(underline && !boxed && active > 0.01, |this| {
                this.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left(UNDERLINE_INSET)
                        .right(UNDERLINE_INSET)
                        .h(t.tab_underline)
                        .rounded(t.tab_underline / 2.)
                        .bg(t.accent)
                        .opacity(active),
                )
            })
            .on_hover(move |hovered, _, cx| {
                hover_state.update(cx, |state, cx| {
                    if *state != *hovered {
                        *state = *hovered;
                        cx.notify();
                    }
                });
            })
            .on_click({
                let group = group.clone();
                let area = self.area.clone();
                move |_, window, cx| {
                    group.select_tab(ix, window, cx);
                    // A closed bottom dock keeps a strip of tabs, and clicking
                    // one is how the dock opens again.
                    if collapsed {
                        let _ = area.update(cx, |area, cx| {
                            if !area.is_dock_open(DockPlacement::Bottom) {
                                area.toggle_dock(DockPlacement::Bottom, window, cx);
                            }
                        });
                    }
                }
            })
            .when_some(drag, |this, drag| {
                let panel = panel.clone();
                this.on_drag(drag, move |drag, offset, _, cx| {
                    cx.stop_propagation();
                    drag.set_drag_offset(offset);
                    drag.set_preview_size(DRAG_PREVIEW_SIZE);
                    let panel = panel.clone();
                    cx.new(|_| TabDragPreview { panel })
                })
            })
            .when(droppable, |this| {
                let tint = t.accent_tint;
                this.drag_over::<DragPanel>(move |style, _, _, _| style.bg(tint))
                    .drag_over::<AnyDrag>(move |style, _, _, _| style.bg(tint))
                    .on_drop({
                        let group = group.clone();
                        move |drag: &DragPanel, window, cx| {
                            group.drop_panel(drag.clone(), Some(ix), true, window, cx)
                        }
                    })
                    .on_drop({
                        let group = group.clone();
                        move |item: &AnyDrag, window, cx| group.drop_item(item.clone(), None, window, cx)
                    })
            })
    }

    /// A tab's close button, revealed while the tab is hovered. One spring
    /// opens room for it (so the tab widens smoothly, its neighbours slide
    /// along and its underline follows) while the ✕ fades and grows in; on
    /// leave it all runs back. At rest, unhovered, the slot is empty and
    /// takes no width.
    fn render_tab_close(&self, panel: PanelId, ix: usize, hovered: bool, cx: &App) -> impl IntoElement {
        let t = tokens(cx);
        let (muted, strong, hover_bg) = (t.text_muted, t.text, t.hover_bg);
        let close = self.close.clone();
        div()
            .flex_none()
            .h_full()
            .flex()
            .items_center()
            .overflow_hidden()
            .with_spring(
                "dove-tab-close-reveal",
                SpringAnimation::new(motion::spring_move()).to(if hovered { 1f32 } else { 0f32 }),
                move |slot, shown| {
                    let shown = shown.clamp(0., 1.);
                    let slot = slot.w((TAB_CLOSE_GAP + TAB_CLOSE_SIZE) * shown);
                    if shown < 0.01 {
                        return slot;
                    }
                    let scale = TAB_CLOSE_MIN_SCALE + (1. - TAB_CLOSE_MIN_SCALE) * shown;
                    slot.child(
                        div()
                            .id(("dove-tab-close", ix))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .ml(TAB_CLOSE_GAP)
                            .size(TAB_CLOSE_SIZE)
                            .rounded(px(4.))
                            .opacity(shown)
                            .text_color(muted)
                            .hover(move |style| style.bg(hover_bg).text_color(strong))
                            .child(
                                Icon::new(IconName::X)
                                    .xsmall()
                                    .transform(Transformation::scale(size(scale, scale))),
                            )
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                close(panel, window, cx);
                            }),
                    )
                },
            )
    }

    /// The drop zones over a group's content while something is dragged:
    /// the four edge bands split the group that way and the centre adds the
    /// tab to it. A translucent accent preview of the region the tab would
    /// take springs between zones, fading in as the drag enters the group
    /// and out as it leaves. Dropping a tab here makes the move through
    /// [`DockArea::move_panel`].
    fn render_drop_zones(
        &self,
        group: &TabGroupContext,
        zone: Entity<Option<DropZone>>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let t = tokens(cx);
        let node = group.node();
        let key = node.as_u64();
        let panels = group.panels().len();
        let current = *zone.read(cx);

        let policy = Spring::new(motion::duration(DROP_SPRING, cx))
            .with_damping(0.9)
            .with_epsilon(0.001);
        // Between zones the preview keeps its last region, so it fades out
        // where it was rather than collapsing.
        let region = current.unwrap_or(DropZone::Tabs).region();
        let [left, top, right, bottom] = [
            spring(ease_id("dove-drop-left", key), region[0], policy, window, cx),
            spring(ease_id("dove-drop-top", key), region[1], policy, window, cx),
            spring(ease_id("dove-drop-right", key), region[2], policy, window, cx),
            spring(ease_id("dove-drop-bottom", key), region[3], policy, window, cx),
        ];
        let shown = spring(
            ease_id("dove-drop-shown", key),
            if current.is_some() { 1f32 } else { 0f32 },
            policy,
            window,
            cx,
        )
        .clamp(0., 1.);

        div()
            .id(("dove-drop-zones", key as usize))
            .absolute()
            .inset_0()
            .on_drag_move::<DragPanel>({
                let zone = zone.clone();
                move |event, _, cx| {
                    let position = event.event.position;
                    let drag = event.drag(cx);
                    let next = event
                        .bounds
                        .contains(&position)
                        .then(|| DropZone::at(event.bounds, position))
                        .filter(|zone| !zone.is_noop(drag, node, panels));
                    zone.update(cx, |zone, cx| {
                        if *zone != next {
                            *zone = next;
                            cx.notify();
                        }
                    });
                }
            })
            .on_drop::<DragPanel>({
                let area = self.area.clone();
                move |drag, window, cx| {
                    let Some(landing) = zone.update(cx, |zone, _| zone.take()) else {
                        return;
                    };
                    if landing.is_noop(drag, node, panels) {
                        return;
                    }
                    let panel = drag.panel();
                    let _ = area.update(cx, |area, cx| area.move_panel(panel, landing.target(node), window, cx));
                }
            })
            .when(shown > 0.001, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(relative(left))
                        .top(relative(top))
                        .w(relative((right - left).max(0.)))
                        .h(relative((bottom - top).max(0.)))
                        .p(DROP_PREVIEW_INSET)
                        .opacity(shown)
                        .child(
                            div()
                                .size_full()
                                .rounded(t.radius_pane)
                                .bg(t.accent_tint)
                                .border_2()
                                .border_color(t.accent_border),
                        ),
                )
            })
    }

    /// The trailing controls: the pane's tools, the zoom control when the
    /// panel puts it in the toolbar, the ellipsis menu and the close button.
    ///
    /// When the header is too narrow for all of them beside a
    /// `TAB_MIN_WIDTH` title, the tools (then the zoom control) leave the
    /// toolbar from the left and the tools are offered in the ⋯ menu
    /// instead; the ⋯ and the close button always stay.
    fn render_toolbar(&self, group: &TabGroupContext, has_suffix: bool, cx: &mut App) -> Div {
        let node = group.node().as_u64() as usize;
        let zoomed = group.is_zoomed();
        let control = zoom_control(group, cx);
        let toolbar_zoom = control.is_some_and(|control| control.toolbar_visible()) || zoomed;
        let menu_zoom = control.is_some_and(|control| control.menu_visible());
        let active = group.active_panel();
        // Every pane can be closed from its header, a dock's last one too.
        let closable = active.filter(|panel| panel.closable(cx)).map(|panel| panel.panel_id(cx));
        let tools = active.and_then(|panel| pane_tools(panel, cx));
        let tool_count = tools.as_ref().map_or(0, |tools| tools.len());
        let collapsible = tool_count + usize::from(toolbar_zoom);
        let fixed = 1 + usize::from(closable.is_some());
        let hidden = collapsible - self.fit.fitting(collapsible, fixed, has_suffix);
        // Tools go first; the zoom control only once every tool has gone.
        let hidden_tools = hidden.min(tool_count);
        let show_zoom = toolbar_zoom && hidden <= tool_count;
        // A zoom control that left the toolbar is still offered in the menu.
        let menu_zoom = menu_zoom || (toolbar_zoom && !show_zoom);
        let menu_panel = active.and_then(PanelHandle::of).map(|handle| handle.panel());
        let focus = active.map(|panel| panel.focus_handle(cx));
        let is_file = active.is_some_and(|panel| panel.view().downcast::<FilePanel>().is_ok());
        let menu_close = closable.map(|panel| (self.close.clone(), panel));
        let menu_tools = tools.clone().filter(|_| hidden_tools > 0);

        h_flex()
            .flex_none()
            .gap(TOOLBAR_GAP)
            .occlude()
            .when_some(tools, |this, tools| {
                this.children((hidden_tools..tools.len()).map(|ix| {
                    let tool = &tools[ix];
                    let run = tools.clone();
                    Button::new(tool.id)
                        .icon(tool.icon)
                        .small()
                        .ghost()
                        .tab_stop(false)
                        .tooltip(tool.label)
                        .on_click(move |_, window, cx| (run[ix].run)(window, cx))
                }))
            })
            .when(show_zoom, |this| {
                let group = group.clone();
                this.child(
                    Button::new(("dove-pane-zoom", node))
                        .icon(if zoomed { IconName::Minimize } else { IconName::Maximize })
                        .small()
                        .ghost()
                        .tab_stop(false)
                        .tooltip(if zoomed { "Zoom out" } else { "Zoom in" })
                        .on_click(move |_, window, cx| group.toggle_zoom(window, cx)),
                )
            })
            .child(
                Button::new(("dove-pane-menu", node))
                    .icon(IconName::Ellipsis)
                    .small()
                    .ghost()
                    .tab_stop(false)
                    .dropdown_menu(move |menu, window, cx| {
                        // Act on this pane, not on whichever pane has focus.
                        let mut menu = match &focus {
                            Some(focus) => menu.action_context(focus.clone()),
                            None => menu,
                        };
                        // The tools the toolbar had no room for, in its order.
                        if let Some(tools) = &menu_tools {
                            for ix in 0..hidden_tools {
                                let tool = &tools[ix];
                                let run = tools.clone();
                                menu = menu.item(
                                    PopupMenuItem::new(tool.label)
                                        .icon(tool.icon)
                                        .on_click(move |_, window, cx| (run[ix].run)(window, cx)),
                                );
                            }
                            menu = menu.separator();
                        }
                        menu.when_some(menu_panel.clone(), |menu, panel| {
                            panel.dropdown_menu(menu, window, cx)
                        })
                        .separator()
                        .menu_with_disabled(
                            if zoomed { "Zoom Out" } else { "Zoom In" },
                            Box::new(ToggleZoom),
                            !menu_zoom,
                        )
                        .when_some(menu_close.clone(), |menu, (close_pane, panel)| {
                            let close: Box<dyn Action> =
                                if is_file { Box::new(CloseFile) } else { Box::new(ClosePanel) };
                            menu.separator().item(
                                PopupMenuItem::new("Close")
                                    .action(close)
                                    .on_click(move |_, window, cx| close_pane(panel, window, cx)),
                            )
                        })
                    })
                    .anchor(Anchor::TopRight),
            )
            .when_some(closable, |this, panel| {
                let close = self.close.clone();
                this.child(
                    Button::new(("dove-pane-close", node))
                        .icon(IconName::X)
                        .small()
                        .ghost()
                        .tab_stop(false)
                        .tooltip("Close")
                        .on_click(move |_, window, cx| close(panel, window, cx)),
                )
            })
    }

    /// How strongly the focus ring shows, 0..=1: eased in from the moment
    /// this group took focus, and 0 on the first frame it no longer holds it.
    ///
    /// Easing the ring out as well meant two groups were ringed during every
    /// hand-off, and stayed so on screen whenever no further frame came to
    /// finish the crossfade. Dropping at once means a group only ever draws a
    /// ring while it holds focus.
    fn focus_ring(&self, focused: bool, window: &mut Window, cx: &App) -> f32 {
        if !focused {
            self.focused_since.set(None);
            return 0.;
        }
        let now = cx.background_executor().now();
        let since = match self.focused_since.get() {
            Some(since) => since,
            None => {
                self.focused_since.set(Some(now));
                now
            }
        };
        let total = motion::duration(SELECT_EASE, cx);
        let t = if total.is_zero() {
            1.
        } else {
            (now.saturating_duration_since(since).as_secs_f32() / total.as_secs_f32()).min(1.)
        };
        if t < 1. {
            window.request_animation_frame();
        }
        // Ease out (cubic).
        1. - (1. - t).powi(3)
    }
}

impl TabGroupRenderer for DoveTabs {
    /// The skin's frame (it carries the zoom and close actions), made
    /// transparent: the island is drawn by the header. Close (the dock's
    /// action, from a menu or the palette) is taken before the skin's own
    /// handler, which keeps a dock's last pane, and closes the shown pane
    /// the way its ✕ does.
    fn frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let shown = (!group.is_collapsed())
            .then(|| group.active_panel().map(|panel| panel.panel_id(cx)))
            .flatten();
        let close = self.close.clone();
        self.inner
            .frame(group, window, cx)
            .relative()
            .bg(transparent_black())
            .when_some(shown, |this, panel| {
                this.capture_action(move |_: &ClosePanel, window, cx| {
                    cx.stop_propagation();
                    close(panel, window, cx);
                })
            })
    }

    /// The region under the island's header, inside its border (at its
    /// focused width, so the content never covers the ring). A group with
    /// nothing to show has no island and no inset.
    fn content_frame(&self, group: &TabGroupContext, _: &mut Window, cx: &mut App) -> Stateful<Div> {
        let t = tokens(cx);
        div()
            .id("dove-pane-content")
            .when(!group.is_collapsed() && group.active_panel().is_some(), |this| {
                if t.compact {
                    // Inside the island's top and left hairlines.
                    this.mt(BORDER + t.pane_header_height).ml(BORDER)
                } else {
                    let inset = t.pane_gap / 2. + t.pane_focus_border;
                    this.mt(t.pane_gap / 2. + t.pane_header_height).mx(inset).mb(inset)
                }
            })
    }

    /// The island itself, positioned over the whole group and painted under
    /// the content, with the header at its top. Nothing at all for a group
    /// with no visible panel.
    fn render_tab_bar(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> AnyElement {
        if group.active_panel().is_none() {
            self.focused_since.set(None);
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let node = group.node().as_u64();
        let collapsed = group.is_collapsed();
        let focused = !collapsed
            && group
                .active_panel()
                .is_some_and(|panel| panel.focus_handle(cx).contains_focused(window, cx));
        let ring = self.focus_ring(focused, window, cx);

        let displayed = group.active_panel().map(|panel| panel.panel_id(cx));
        // A lone pane shows its title plainly; the underline marks the active
        // tab only when there are tabs to choose between.
        let underline = group.panels().iter().filter(|panel| panel.visible(cx)).count() > 1;
        let boxed = t.compact && underline;
        let mut tabs = Vec::with_capacity(group.panels().len());
        let mut target = None;
        for (ix, panel) in group.panels().iter().enumerate() {
            if !panel.visible(cx) {
                continue;
            }
            let selected = !collapsed && displayed == Some(panel.panel_id(cx));
            if selected {
                target = Some(tabs.len());
            }
            tabs.push(self.render_tab(group, ix, selected, underline, window, cx));
        }
        self.strip.show(target, tabs.len());
        let tabs_count = group.panels().len();
        let droppable = !collapsed && group.is_droppable();
        let suffix = (!collapsed)
            .then(|| group.active_panel().and_then(PanelHandle::of))
            .flatten()
            .and_then(|handle| handle.title_suffix(window, cx));
        let has_suffix = suffix.is_some();
        if !has_suffix {
            self.fit.suffix.set(px(0.));
        }

        // One crisp stroke in place of the resting border; the glow around
        // it is painted by the dock area (see `FocusGlow`).
        let mut island = div()
            .absolute()
            .top(t.pane_gap / 2.)
            .left(t.pane_gap / 2.)
            .right(t.pane_gap / 2.)
            .bottom(t.pane_gap / 2.)
            .flex()
            .flex_col()
            .bg(t.panel_bg);
        if t.compact {
            // The hairlines are the dividers; focus is a line over the header.
            island = island.border_t_1().border_l_1().border_color(t.border).when(ring > 0.01, |island| {
                island.child(
                    div()
                        .absolute()
                        .top(-BORDER)
                        .left_0()
                        .right_0()
                        .h(BORDER)
                        .bg(t.accent.opacity(ring)),
                )
            });
        } else {
            island = island.rounded(t.radius_pane).border_color(mix(t.border, t.accent_border, ring));
            let width = if ring > 0. { t.pane_focus_border } else { BORDER };
            island.style().border_widths = EdgesRefinement {
                top: Some(width.into()),
                right: Some(width.into()),
                bottom: Some(width.into()),
                left: Some(width.into()),
            };
        }
        if ring > 0.01 && !t.compact {
            let glow = self.glow.clone();
            island = island.child(
                canvas(move |bounds, _, _| glow.island.set(Some((bounds, ring))), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            );
        }
        // Where this pane is, for Flock's `screenshot` tool (`pane:<title>`).
        if !collapsed && let Some(panel) = group.active_panel() {
            let title = PanelHandle::of(panel)
                .and_then(|handle| handle.tab_name(cx))
                .unwrap_or_else(|| SharedString::new_static(panel.panel_name(cx)));
            island = island.child(
                canvas(
                    move |bounds, _, cx| crate::agents::AgentStore::read_global(cx).record_pane(node, &title, bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        }

        island
            .child(
                h_flex()
                    .id(("dove-pane-header", node as usize))
                    .relative()
                    .flex_none()
                    .map(|this| if collapsed { this.h_full() } else { this.h(t.pane_header_height) })
                    // Boxed tabs start at the island's edge.
                    .pl(if boxed { px(0.) } else { HEADER_PAD_LEFT })
                    .pr(HEADER_PAD_RIGHT)
                    .when(t.compact && !collapsed, |this| this.border_b_1().border_color(t.border))
                    .gap(HEADER_GAP)
                    .child(
                        // Tabs shrink to `TAB_MIN_WIDTH`, then the strip
                        // scrolls (the wheel scrolls it sideways). It keeps
                        // that much room; the toolbar gives way first.
                        h_flex()
                            .id(("dove-tabs", node as usize))
                            .h_full()
                            .min_w(TAB_MIN_WIDTH)
                            .gap(if boxed { px(0.) } else { TAB_GAP })
                            .overflow_x_scroll()
                            .track_scroll(&self.strip.scroll)
                            .children(tabs),
                    )
                    .child({
                        // Covers the header and is prepainted after the
                        // strip, so it sees this frame's layout of both.
                        let strip = self.strip.clone();
                        let fit = self.fit.clone();
                        canvas(
                            move |bounds, window, _| {
                                strip.settle(window);
                                fit.measure_header(bounds.size.width, window);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                    })
                    .child(
                        // Room past the last tab, so a tab can be dropped at the end.
                        div()
                            .id(("dove-tab-end", node as usize))
                            .h_full()
                            .flex_1()
                            // The tools give way before this does (see
                            // `HeaderFit`); in a header too narrow for even
                            // the ⋯ and the close button, it goes first.
                            .min_w_0()
                            .when(droppable, |this| {
                                let tint = t.accent_tint;
                                this.drag_over::<DragPanel>(move |style, _, _, _| style.bg(tint))
                                    .drag_over::<AnyDrag>(move |style, _, _, _| style.bg(tint))
                                    .on_drop({
                                        let group = group.clone();
                                        let node = group.node();
                                        move |drag: &DragPanel, window, cx| {
                                            // Dropped past its own last tab, a tab moves
                                            // to the end; one from elsewhere is appended.
                                            let ix = (drag.source() == node).then(|| tabs_count - 1);
                                            group.drop_panel(drag.clone(), ix, false, window, cx);
                                        }
                                    })
                                    .on_drop({
                                        let group = group.clone();
                                        move |item: &AnyDrag, window, cx| {
                                            group.drop_item(item.clone(), None, window, cx)
                                        }
                                    })
                            }),
                    )
                    .when_some(suffix, |this, suffix| {
                        let fit = self.fit.clone();
                        this.child(
                            div().flex_none().relative().child(suffix).child(
                                canvas(
                                    move |bounds, window, _| fit.measure_suffix(bounds.size.width, window),
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .inset_0(),
                            ),
                        )
                    })
                    .when(!collapsed, |this| this.child(self.render_toolbar(group, has_suffix, cx))),
            )
            .into_any_element()
    }

    /// The skin's panel content, with dove's drop zones laid over it while
    /// something is dragged (see [`DoveTabs::render_drop_zones`]). They sit
    /// above the content, so nothing the panel draws can keep a drop from
    /// reaching them.
    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let content = self.inner.render_active_panel(panel, group, window, cx);
        if group.is_collapsed() || !group.is_droppable() {
            return content;
        }
        let zone = window.use_keyed_state(ease_id("dove-drop-zone", group.node().as_u64()), cx, |_, _| {
            None::<DropZone>
        });
        let dragging = cx.has_active_drag();
        // A drag that ended elsewhere (or was cancelled) leaves no zone behind
        // for the next one to start from.
        if !dragging && zone.read(cx).is_some() {
            zone.update(cx, |zone, _| *zone = None);
        }
        div()
            .relative()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(content)
            .when(dragging, |this| this.child(self.render_drop_zones(group, zone, window, cx)))
            .into_any_element()
    }

    /// Only host-owned drags (`AnyDrag`) use base's indicator; a dragged tab
    /// is shown by dove's own drop zones.
    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if indicator.drag_session_id() != ITEM_DRAG_SESSION_ID {
            return None;
        }
        self.inner.render_drop_indicator(indicator, window, cx)
    }

    /// Nothing: a group with no panels takes no island.
    fn render_empty(&self, _: &TabGroupContext, _: &mut Window, _: &mut App) -> Option<AnyElement> {
        None
    }
}

/// The glass chip that follows the pointer while a tab is dragged.
struct TabDragPreview {
    panel: Arc<dyn BasePanelView>,
}

impl Render for TabDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let title = match PanelHandle::of(&self.panel) {
            Some(handle) => handle.title(window, cx),
            None => SharedString::new_static(self.panel.panel_name(cx)).into_any_element(),
        };
        h_flex()
            .id("dove-tab-drag")
            .cursor_grab()
            .h(DRAG_PREVIEW_SIZE.height)
            .max_w(px(240.))
            .px(px(12.))
            .overflow_hidden()
            .whitespace_nowrap()
            .rounded(t.radius_control)
            .bg(t.glass_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .text_size(t.row_size)
            .text_color(t.text)
            .font_weight(FontWeight::MEDIUM)
            .child(title)
    }
}
