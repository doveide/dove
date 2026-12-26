//! A dock's edge (frame "Code tab · panes: resize, hide, split and move"):
//! the hairline between it and the editor, which lights up blue under the
//! pointer ("Drag to resize · double-click to reset"), shows the width while
//! it is dragged ("Sidebar · 330 px"), puts it back to its default size on a
//! double-click, and dragged past the pane's smallest size turns yellow,
//! fades the pane and says it will hide; let go there and it hides.

use std::cell::Cell;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{DockArea, DockArrangement, DockContext, DockEvent, DockPlacement},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{AGENTS_PANEL, AGENTS_WIDTH, BOTTOM_HEIGHT, SIDEBAR, SIDEBAR_WIDTH};
use crate::{
    actions::{ToggleAgentsPanel, ToggleBottomPanel, ToggleSidebar},
    theme::{Tokens, tokens},
};

/// How far into the dock the grab band reaches from its edge.
const BAND: Pixels = px(5.);
/// The lit edge's width.
const LIT: Pixels = px(3.);
/// The smallest a side panel and the bottom panel are kept at; dragged
/// below, they hide on release.
const SIDE_MIN: Pixels = px(200.);
const BOTTOM_MIN: Pixels = px(120.);
/// What the editor keeps while a dock grows.
pub(crate) const EDITOR_MIN: Pixels = px(240.);
/// base's floor for a dock's size, which a dock being dragged toward hiding
/// stops at.
const DOCK_FLOOR: Pixels = px(100.);

/// The 1px a dock gives its hairline, on top of the pane's own width or
/// height.
pub(crate) fn hairline_extent(size: Pixels) -> Pixels {
    size + px(1.)
}

/// What a dock holds, as far as its edge cares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Holds {
    pub sidebar: bool,
    pub agents: bool,
}

/// The design frame's window, which the panes' sizes are drawn for.
pub(crate) const DESIGN_FRAME: Size<Pixels> = size(px(1440.), px(900.));

/// A pane's size along its dock's axis in a window `extent` across (down,
/// for the bottom panel), where the design frame is `frame`: its `design`
/// size from the frame's size up, and in a smaller window that share of it,
/// down to `min`.
fn pane_size(design: Pixels, min: Pixels, extent: Pixels, frame: Pixels) -> Pixels {
    (design * (extent / frame)).max(min).min(design)
}

/// A dock's size in the default layout in a window `window` big, hairline
/// included: the sidebar's 264 and the agents panel's 344 (both, side by
/// side, when the agents panel sits left), the bottom panel's 270, or
/// beside the editor 344, in a window the design frame's size or larger. A
/// smaller window gives each pane its share of the window, down to the
/// theme's minimum (the docks follow the window).
pub(crate) fn default_dock_size(
    placement: DockPlacement,
    arrangement: DockArrangement,
    holds: Holds,
    window: Size<Pixels>,
    t: &Tokens,
) -> Pixels {
    let sidebar = pane_size(SIDEBAR_WIDTH, t.left_dock_min_width, window.width, DESIGN_FRAME.width);
    let agents = pane_size(AGENTS_WIDTH, t.right_dock_min_width, window.width, DESIGN_FRAME.width);
    match placement {
        DockPlacement::Bottom if arrangement.bottom_beside => hairline_extent(agents),
        DockPlacement::Bottom => hairline_extent(pane_size(BOTTOM_HEIGHT, t.bottom_dock_min_height, window.height, DESIGN_FRAME.height)),
        _ => match (holds.sidebar, holds.agents) {
            (true, true) => sidebar + hairline_extent(hairline_extent(agents)),
            (true, false) => hairline_extent(sidebar),
            _ => hairline_extent(agents),
        },
    }
}

/// What the edge drag calls the pane it sizes, and the pane it hides.
fn label(placement: DockPlacement, holds: Holds) -> &'static str {
    match placement {
        DockPlacement::Bottom => "Bottom panel",
        // The agents panel is the slot that grows when both share a dock.
        _ if holds.agents => "Agents panel",
        _ if holds.sidebar => "Sidebar",
        _ => "Panel",
    }
}

pub(crate) fn holds(area: &DockArea, placement: DockPlacement, cx: &App) -> Holds {
    let mut holds = Holds::default();
    if let Some(tree) = area.layout(placement) {
        for id in tree.panels() {
            match area.panel(id).map(|panel| panel.panel_name(cx)) {
                Some(SIDEBAR) => holds.sidebar = true,
                Some(AGENTS_PANEL) => holds.agents = true,
                _ => {}
            }
        }
    }
    holds
}

/// One edge being dragged.
#[derive(Clone, Copy, Debug)]
struct Drag {
    placement: DockPlacement,
    holds: Holds,
    /// The dock's size when the drag began, which a hide puts back so the
    /// pane comes back as it was.
    start: Pixels,
    /// The pane's size (without its hairline) the pointer asks for.
    size: Pixels,
    pointer: Point<Pixels>,
    hiding: bool,
}

/// The edges' shared state: where the area and each dock are, and the drag.
#[derive(Default)]
pub(super) struct Edges {
    area: Cell<Bounds<Pixels>>,
    docks: Cell<[Option<Bounds<Pixels>>; 3]>,
    drag: Cell<Option<Drag>>,
}

fn slot(placement: DockPlacement) -> usize {
    match placement {
        DockPlacement::Left => 0,
        DockPlacement::Right => 1,
        _ => 2,
    }
}

impl Edges {
    /// Where the area is in the frame being laid out, before its docks say
    /// where they are ([`Self::set_dock`]): one that is gone (hidden, or
    /// moved to the other side) is forgotten, so it takes no room from a drag.
    pub(super) fn set_area(&self, bounds: Bounds<Pixels>) {
        self.area.set(bounds);
        self.docks.set(Default::default());
    }

    fn set_dock(&self, placement: DockPlacement, bounds: Bounds<Pixels>) {
        let mut docks = self.docks.get();
        docks[slot(placement)] = Some(bounds);
        self.docks.set(docks);
    }

    fn dock(&self, placement: DockPlacement) -> Option<Bounds<Pixels>> {
        self.docks.get()[slot(placement)]
    }
}

/// The pane size (no hairline) the pointer at `pointer` asks of a dock at
/// `bounds`.
fn size_at(placement: DockPlacement, beside: bool, bounds: Bounds<Pixels>, pointer: Point<Pixels>) -> Pixels {
    match placement {
        DockPlacement::Left => pointer.x - bounds.left(),
        DockPlacement::Bottom if !beside => bounds.bottom() - pointer.y,
        _ => bounds.right() - pointer.x,
    }
}

/// The pointer that asks base for a dock of `size` (hairline included):
/// base measures a left dock from the area's left edge, a right one from its
/// right edge and the bottom one from its bottom edge.
fn base_pointer(placement: DockPlacement, area: Bounds<Pixels>, size: Pixels) -> Point<Pixels> {
    match placement {
        DockPlacement::Left => point(area.left() + size, area.top()),
        DockPlacement::Right => point(area.right() - size, area.top()),
        _ => point(area.left(), area.bottom() - size),
    }
}

/// The payload an edge drag carries; it draws nothing.
#[derive(Clone)]
struct EdgeDrag;

impl Render for EdgeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A dock with its edge.
pub(super) fn render(
    dock: &DockContext,
    content: AnyElement,
    edges: &std::rc::Rc<Edges>,
    area: &WeakEntity<DockArea>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let t = tokens(cx);
    let placement = dock.placement();
    let arrangement = dock.arrangement();
    let beside = arrangement.bottom_beside;
    // Which side of the dock faces the editor.
    let vertical_edge = placement != DockPlacement::Bottom || beside;
    let at_right = placement == DockPlacement::Left;
    let drag = edges.drag.get().filter(|drag| drag.placement == placement);
    let hiding = drag.is_some_and(|drag| drag.hiding);
    let id = match placement {
        DockPlacement::Left => "dove-edge-left",
        DockPlacement::Right => "dove-edge-right",
        _ => "dove-edge-bottom",
    };
    let hovered = window.use_keyed_state(ElementId::Name(format!("{id}-hover").into()), cx, |_, _| false);
    let lit = drag.is_some() || *hovered.read(cx);
    let maximized = arrangement.bottom_maximized && placement == DockPlacement::Bottom;

    // Places a strip of `width` along the edge facing the editor.
    let along = move |strip: Div, width: Pixels| {
        let strip = strip.absolute();
        match (vertical_edge, at_right) {
            (true, true) => strip.top_0().bottom_0().right_0().w(width),
            (true, false) => strip.top_0().bottom_0().left_0().w(width),
            _ => strip.left_0().right_0().top_0().h(width),
        }
    };

    let band = along(div(), BAND)
        .id(id)
        .occlude()
        .map(|band| if vertical_edge { band.cursor_col_resize() } else { band.cursor_row_resize() })
        .on_hover(move |inside, _, cx| {
            hovered.update(cx, |hovered, cx| {
                if hovered != inside {
                    *hovered = *inside;
                    cx.notify();
                }
            })
        })
        .when(drag.is_none(), |band| band.tooltip(|window, cx| Tooltip::new("Drag to resize · double-click to reset").build(window, cx)))
        .on_click({
            let area = area.clone();
            move |event, window, cx| {
                if event.click_count() != 2 {
                    return;
                }
                let _ = area.update(cx, |area, cx| {
                    let holds = holds(area, placement, cx);
                    let size = default_dock_size(placement, area.arrangement(), holds, window.viewport_size(), &tokens(cx));
                    area.set_dock_size(placement, size, window, cx);
                });
            }
        })
        .on_drag(EdgeDrag, {
            let edges = edges.clone();
            let area = area.clone();
            move |_, _, _, cx| {
                cx.stop_propagation();
                let (holds, start) = area
                    .upgrade()
                    .map(|area| {
                        let area = area.read(cx);
                        (holds(area, placement, cx), area.dock_size(placement).unwrap_or_default())
                    })
                    .unwrap_or_default();
                edges.drag.set(Some(Drag { placement, holds, start, size: start - px(1.), pointer: point(px(0.), px(0.)), hiding: false }));
                cx.new(|_| EdgeDrag)
            }
        });

    let edge_color = if hiding { t.yellow } else { t.blue };
    div()
        .id(ElementId::Name(format!("{id}-dock").into()))
        .relative()
        .flex()
        .size_full()
        .child(
            canvas(
                {
                    let edges = edges.clone();
                    move |bounds, _, _| edges.set_dock(placement, bounds)
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        .child(div().relative().flex().size_full().when(hiding, |this| this.opacity(0.35)).child(content))
        // The hairline: the dock's own outermost pixel toward the editor.
        .when(!maximized, |this| this.child(along(div(), px(1.)).bg(t.hairline)))
        .when(lit && !maximized, |this| this.child(along(div(), LIT).bg(edge_color)))
        .when_some(drag.filter(|drag| drag.hiding), |this, drag| this.child(hide_hint(drag, vertical_edge, edges, cx)))
        .when(!maximized, |this| this.child(band))
        .when_some(drag.filter(|drag| !drag.hiding && drag.pointer != Point::default()), |this, drag| {
            this.child(size_pill(drag, vertical_edge, edges, cx))
        })
        .child(Tracker { dock: dock.clone(), beside, edges: edges.clone(), area: area.clone() })
        .into_any_element()
}

/// The "Let go to hide" card's size, and how far above the pointer it ends.
const HINT_WIDTH: Pixels = px(100.);
const HINT_HEIGHT: Pixels = px(51.);
const HINT_ABOVE: Pixels = px(40.);

/// "Let go to hide", over the fading pane: centred across a side panel just
/// above the pointer, or in the middle of the bottom panel.
fn hide_hint(drag: Drag, vertical_edge: bool, edges: &Edges, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let icon = match drag.placement {
        DockPlacement::Left => IconName::PanelLeft,
        DockPlacement::Right => IconName::PanelRight,
        _ => IconName::PanelBottom,
    };
    let card = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.))
        .w(HINT_WIDTH)
        .h(HINT_HEIGHT)
        .p(px(8.))
        .rounded(px(8.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .child(Icon::new(icon).size(px(15.)).text_color(t.text_secondary))
        .child(div().text_size(px(11.5)).text_color(t.text).whitespace_nowrap().child("Let go to hide"));
    match edges.dock(drag.placement).filter(|_| vertical_edge && drag.pointer != Point::default()) {
        Some(bounds) => {
            let x = bounds.left() + (bounds.size.width - HINT_WIDTH) / 2.;
            let y = (drag.pointer.y - HINT_ABOVE - HINT_HEIGHT).max(bounds.top() + px(8.));
            deferred(anchored().position(point(x, y)).child(card)).with_priority(2).into_any_element()
        }
        None => div().absolute().inset_0().flex().items_center().justify_center().child(card).into_any_element(),
    }
}

/// "Sidebar · 330 px", beside the pointer while the edge is dragged.
fn size_pill(drag: Drag, vertical_edge: bool, edges: &Edges, cx: &App) -> impl IntoElement {
    let t = tokens(cx);
    let edge = edges.dock(drag.placement).map(|bounds| match drag.placement {
        DockPlacement::Left => bounds.right(),
        DockPlacement::Bottom if !vertical_edge => bounds.top(),
        _ => bounds.left(),
    });
    let at = match (vertical_edge, edge) {
        (true, Some(x)) => point(x + px(14.), drag.pointer.y - px(10.)),
        (false, Some(y)) => point(drag.pointer.x + px(14.), y - px(28.)),
        _ => drag.pointer,
    };
    let text = format!("{} · {} px", label(drag.placement, drag.holds), f32::from(drag.size).round() as i32);
    deferred(
        anchored().position(at).child(
            div()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(t.blue)
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(super::on_blue(&t))
                .whitespace_nowrap()
                .child(text),
        ),
    )
    .with_priority(2)
}

/// Turns window mouse moves into resizing while an edge is dragged.
/// Registered from `paint`, the only place window-level listeners can be.
struct Tracker {
    dock: DockContext,
    beside: bool,
    edges: std::rc::Rc<Edges>,
    area: WeakEntity<DockArea>,
}

impl IntoElement for Tracker {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Tracker {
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
        let beside = self.beside;
        window.on_mouse_event({
            let dock = self.dock.clone();
            let edges = self.edges.clone();
            move |event: &MouseMoveEvent, phase, window, cx| {
                let Some(mut drag) = edges.drag.get().filter(|drag| drag.placement == placement) else {
                    return;
                };
                if !phase.bubble() {
                    return;
                }
                let (Some(bounds), area) = (edges.dock(placement), edges.area.get()) else {
                    return;
                };
                // The size includes the hairline; the pane is a pixel less.
                let asked = size_at(placement, beside, bounds, event.position);
                let min = if placement == DockPlacement::Bottom && !beside { BOTTOM_MIN } else { SIDE_MIN };
                let room = if placement == DockPlacement::Bottom && !beside {
                    area.size.height - EDITOR_MIN
                } else {
                    // The other side dock keeps its width.
                    let others: Pixels = edges
                        .docks
                        .get()
                        .iter()
                        .enumerate()
                        .filter(|(ix, _)| *ix != slot(placement) && (*ix < 2 || beside))
                        .filter_map(|(_, bounds)| bounds.map(|bounds| bounds.size.width))
                        .sum();
                    area.size.width - others - EDITOR_MIN
                };
                let size = asked.min(room).max(DOCK_FLOOR);
                drag.hiding = asked < min;
                drag.size = size - px(1.);
                drag.pointer = event.position;
                edges.drag.set(Some(drag));
                dock.resize_to(base_pointer(placement, area, size), window, cx);
                window.refresh();
            }
        });
        window.on_mouse_event({
            let dock = self.dock.clone();
            let edges = self.edges.clone();
            let area = self.area.clone();
            move |_: &MouseUpEvent, phase, window, cx| {
                if !phase.bubble() {
                    return;
                }
                let Some(drag) = edges.drag.get().filter(|drag| drag.placement == placement) else {
                    return;
                };
                edges.drag.set(None);
                dock.end_resize(window, cx);
                if drag.hiding {
                    // It comes back at the size it had.
                    dock.resize_to(base_pointer(placement, edges.area.get(), drag.start), window, cx);
                    let hide: Box<dyn Action> = match placement {
                        DockPlacement::Bottom => Box::new(ToggleBottomPanel),
                        _ if drag.holds.agents => Box::new(ToggleAgentsPanel),
                        _ if drag.holds.sidebar => Box::new(ToggleSidebar),
                        _ => {
                            dock.toggle(window, cx);
                            return;
                        }
                    };
                    window.dispatch_action(hide, cx);
                }
                // The size lives on the dock, not in the layout tree, so
                // nothing else tells the workspace to persist it.
                let _ = area.update(cx, |_, cx| cx.emit(DockEvent::LayoutChanged));
                window.refresh();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds { origin: point(px(x), px(y)), size: size(px(w), px(h)) }
    }

    /// The pointer that base turns back into a size has to give the size
    /// asked for, whichever side the dock is on.
    #[test]
    fn base_is_asked_for_the_size_the_pointer_gave() {
        let area = bounds(0., 45., 1440., 826.);
        let left = bounds(0., 45., 265., 826.);
        let pointer = point(px(330.), px(300.));
        let asked = size_at(DockPlacement::Left, false, left, pointer);
        assert_eq!(asked, px(330.));
        assert_eq!(base_pointer(DockPlacement::Left, area, asked).x - area.left(), asked);

        let right = bounds(1095., 45., 345., 826.);
        let asked = size_at(DockPlacement::Right, false, right, point(px(1000.), px(300.)));
        assert_eq!(asked, px(440.));
        assert_eq!(area.right() - base_pointer(DockPlacement::Right, area, asked).x, asked);

        let bottom = bounds(265., 600., 830., 271.);
        let asked = size_at(DockPlacement::Bottom, false, bottom, point(px(500.), px(500.)));
        assert_eq!(asked, px(371.));
        assert_eq!(area.bottom() - base_pointer(DockPlacement::Bottom, area, asked).y, asked);
    }

    /// Beside the editor the bottom panel is sized by its left edge.
    #[test]
    fn a_bottom_panel_beside_the_editor_is_a_width() {
        let bottom = bounds(750., 45., 345., 826.);
        assert_eq!(size_at(DockPlacement::Bottom, true, bottom, point(px(700.), px(500.))), px(395.));
    }

    #[test]
    fn default_sizes_include_the_hairline() {
        let t = Tokens::dark();
        let below = DockArrangement::default();
        let sidebar = Holds { sidebar: true, agents: false };
        let agents = Holds { sidebar: false, agents: true };
        assert_eq!(default_dock_size(DockPlacement::Left, below, sidebar, DESIGN_FRAME, &t), px(265.));
        assert_eq!(default_dock_size(DockPlacement::Right, below, agents, DESIGN_FRAME, &t), px(345.));
        assert_eq!(default_dock_size(DockPlacement::Bottom, below, Holds::default(), DESIGN_FRAME, &t), px(271.));
        // Both on the left: 264, a hairline, 344, a hairline.
        let both = Holds { sidebar: true, agents: true };
        assert_eq!(default_dock_size(DockPlacement::Left, below, both, DESIGN_FRAME, &t), px(610.));
    }

    /// A window smaller than the design frame gives each pane its share of
    /// it, never less than its minimum; a larger one, its design size.
    #[test]
    fn the_docks_follow_the_window() {
        let t = Tokens::dark();
        let below = DockArrangement::default();
        let sidebar = Holds { sidebar: true, agents: false };
        let agents = Holds { sidebar: false, agents: true };
        let close = |placement, holds, width: f32, height: f32, expected: f32| {
            let size = default_dock_size(placement, below, holds, size(px(width), px(height)), &t);
            assert!((size - px(expected)).abs() < px(0.01), "{placement:?} in {width} × {height}: {size:?}");
        };
        // Nine tenths of the frame: nine tenths of each pane, and a hairline.
        close(DockPlacement::Left, sidebar, 1296., 810., 238.6);
        close(DockPlacement::Right, agents, 1296., 810., 310.6);
        close(DockPlacement::Bottom, Holds::default(), 1296., 810., 244.);
        // Never under the minimum, never over the design size.
        close(DockPlacement::Left, sidebar, 1000., 600., 201.);
        close(DockPlacement::Right, agents, 1000., 600., 281.);
        close(DockPlacement::Bottom, Holds::default(), 1000., 400., 161.);
        close(DockPlacement::Left, sidebar, 2560., 1600., 265.);
        close(DockPlacement::Right, agents, 2560., 1600., 345.);
        close(DockPlacement::Bottom, Holds::default(), 2560., 1600., 271.);
    }
}
