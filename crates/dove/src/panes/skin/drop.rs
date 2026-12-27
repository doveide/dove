//! A tab dragged out of its bar (frames "Editor tabs · interactions" and
//! "Code tab · panes: resize, hide, split and move"): its ghost follows the
//! pointer; over a group, five zones: the four edges split the group that
//! way and the middle moves the tab into it, with a preview of the space
//! the new pane takes and what dropping does; over a tab bar, the right
//! half of the group offers a split; Esc cancels.
//!
//! The agents panel at a side has no tab: its header drags as one
//! ([`agents_handle`]). It lands in the editor area ([`agents_land`]) or at
//! the left or right side ([`agents_sides`]), beside the panes there; in the
//! bottom panel it would cover them.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Placement,
    dock::{DockArea, DockPlacement, DragPanel, InsertTarget, NodeId, PanelId, TabGroupContext},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::Region;
use crate::{
    panes::{ease_id, file::FilePanel, file_icon},
    theme::{Tokens, tokens, with_alpha},
    workspace::Workspace,
};

/// The size reported to the dock for the ghost that follows a dragged tab.
pub(super) const GHOST_SIZE: Size<Pixels> = size(px(110.), px(34.));
/// How deep (as a fraction of the group's width or height) each edge's
/// split zone reaches into a group while a tab is dragged over it.
const EDGE_BAND: f32 = 0.25;
/// How far the preview sits inside the space it shows.
const PREVIEW_INSET: Pixels = px(2.);
/// A file pane's breadcrumb strip: the preview covers the code under it.
const BREADCRUMB: Pixels = px(28.);
/// Where the ghost hangs from the pointer.
const GHOST_FROM_POINTER: Pixels = px(4.);
/// How far the pointer goes with the agents panel's header held before the
/// panel is dragged: a click on a button there may move a little.
const HEADER_THRESHOLD: f64 = 6.;
/// How deep a side with no dock of its own reaches into the Code view while
/// the agents panel is dragged.
const SIDE_BAND: Pixels = px(80.);

/// The group whose tab bar a tab is dragged over, if any.
#[derive(Default)]
struct OverBar(Option<NodeId>);

impl Global for OverBar {}

/// A tab dragged over group `node`'s bar (`over`) or off it.
pub(super) fn over_bar(node: NodeId, over: bool, cx: &mut App) {
    let current = cx.default_global::<OverBar>().0;
    let next = if over {
        Some(node)
    } else if current == Some(node) {
        None
    } else {
        current
    };
    if next != current {
        cx.set_global(OverBar(next));
        cx.refresh_windows();
    }
}

/// The group a tab is being dragged out of. Other drags (a pane's edge, a
/// file from the tree) show no drop zones.
#[derive(Default)]
struct TabDrag {
    from: Option<NodeId>,
    /// The tab is the agents panel's.
    agents: bool,
    /// The side of the Code view it is dragged over ([`agents_sides`]).
    side: Option<DockPlacement>,
    /// Esc ends the drag where it began, whatever has the focus.
    _esc: Option<Subscription>,
}

impl Global for TabDrag {}

/// A tab of group `node`, the agents panel's (`agents`) or another, started
/// being dragged.
pub(super) fn tab_drag_started(node: NodeId, agents: bool, cx: &mut App) {
    // Before any key binding sees the key: Esc in the focused pane has a use
    // of its own.
    let esc = cx.intercept_keystrokes(|event, window, cx| {
        if event.keystroke.key == "escape" && cx.stop_active_drag(window) {
            cx.set_global(OverBar(None));
            cx.stop_propagation();
        }
    });
    cx.set_global(TabDrag { from: Some(node), agents, side: None, _esc: Some(esc) });
}

/// The group the agents panel is being dragged out of, if it is.
pub(crate) fn agents_dragged_from(cx: &App) -> Option<NodeId> {
    cx.try_global::<TabDrag>().filter(|drag| drag.agents && cx.has_active_drag()).and_then(|drag| drag.from)
}

/// Whether the agents panel is dragged over a side of the Code view, which
/// takes it whatever is under it there.
pub(super) fn over_side(cx: &App) -> bool {
    agents_dragged_from(cx).is_some() && cx.global::<TabDrag>().side.is_some()
}

/// `header`, of the agents panel `panel` in the group `node`, dragged like a
/// tab.
pub(crate) fn agents_handle(header: Stateful<Div>, panel: PanelId, node: NodeId, window: &mut Window, cx: &mut App) -> Stateful<Div> {
    let pressed = window.use_keyed_state("agents-panel-header-pressed", cx, |_, _| None::<Point<Pixels>>);
    let (from, over, out) = (pressed.clone(), pressed.clone(), pressed.clone());
    header
        .relative()
        // Over the header, under its buttons: it hears of the pointer before
        // the header does, and keeps the small moves from it.
        .child(
            div()
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, move |event, _, cx| pressed.update(cx, |pressed, _| *pressed = Some(event.position)))
                .on_mouse_move(move |event, _, cx| {
                    let near = from.read(cx).is_some_and(|from| (event.position - from).magnitude() <= HEADER_THRESHOLD);
                    if near && event.pressed_button == Some(MouseButton::Left) && !cx.has_active_drag() {
                        cx.stop_propagation();
                    }
                })
                // Let go anywhere (a button under the pointer keeps the event
                // to itself), a later drag passing here is not the header's.
                .capture_any_mouse_up(move |_, _, cx| over.update(cx, |pressed, _| *pressed = None))
                .on_mouse_up_out(MouseButton::Left, move |_, _, cx| out.update(cx, |pressed, _| *pressed = None)),
        )
        .on_drag(DragPanel::new(panel, node), move |drag, offset, _, cx| {
            cx.stop_propagation();
            tab_drag_started(node, true, cx);
            drag.set_drag_offset(offset);
            drag.set_preview_size(GHOST_SIZE);
            cx.new(|_| GhostTab::of(None, "Agents".into()).grabbed_at(offset))
        })
}

/// The part of the Code view that puts the agents panel dragged there at
/// `side`: from that edge `width` in, below `top`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SideZone {
    side: DockPlacement,
    width: Pixels,
    top: Pixels,
}

impl SideZone {
    /// The zones for the panel dragged from `place`, none at the side it is
    /// at: the dock there (`docks`, the left one's width and the right
    /// one's), else a band along the edge; the left one with the sidebar's
    /// `rail` outside it. A tab dragged along the editor area's top `bar`
    /// moves among the tabs, so there the band starts below it.
    fn all(place: DockPlacement, rail: Pixels, docks: [Option<Pixels>; 2], bar: Pixels) -> Vec<Self> {
        [DockPlacement::Left, DockPlacement::Right]
            .into_iter()
            .zip(docks)
            .filter(|(side, _)| *side != place)
            .map(|(side, dock)| Self {
                side,
                width: dock.unwrap_or(SIDE_BAND) + if side == DockPlacement::Left { rail } else { px(0.) },
                top: if dock.is_none() && place == DockPlacement::Center { bar } else { px(0.) },
            })
            .collect()
    }

    /// The side the pointer at `position` picks in the Code view at `view`;
    /// none over the editor area, whose groups have zones of their own
    /// ([`Zone::at`]), and outside the view.
    fn at(zones: &[Self], view: Bounds<Pixels>, position: Point<Pixels>) -> Option<DockPlacement> {
        let inside = |zone: &&Self| {
            let in_from_edge = match zone.side {
                DockPlacement::Left => position.x - view.left(),
                _ => view.right() - position.x,
            };
            view.contains(&position) && in_from_edge < zone.width && position.y >= view.top() + zone.top
        };
        zones.iter().find(inside).map(|zone| zone.side)
    }
}

/// Over the Code view while the agents panel is dragged from `place`: the
/// sides it can be dropped at, and over one the space it takes there, `width`
/// wide. `rail` is the width of the sidebar's rail (none shows on the right
/// while the panel is docked, as it is here), `docks` those of the left dock
/// and the right one.
pub(crate) fn agents_sides(
    place: DockPlacement,
    rail: Pixels,
    docks: [Option<Pixels>; 2],
    width: Pixels,
    workspace: &WeakEntity<Workspace>,
    cx: &App,
) -> AnyElement {
    let t = tokens(cx);
    let zones = SideZone::all(place, rail, docks, t.editor_bar());
    let preview = cx.try_global::<TabDrag>().and_then(|drag| drag.side).map(|side| {
        let space = div().debug_selector(|| "agents-side-preview".into()).absolute().top_0().bottom_0().w(width).p(PREVIEW_INSET);
        // The sidebar stays outermost.
        if side == DockPlacement::Left {
            space.left(rail + docks[0].unwrap_or_default()).child(preview_card(IconName::PanelLeft, "Move to the left", &t))
        } else {
            space.right_0().child(preview_card(IconName::PanelRight, "Move to the right", &t))
        }
    });
    div()
        .id("dove-agents-sides")
        .absolute()
        .inset_0()
        .overflow_hidden()
        .on_drag_move::<DragPanel>({
            let zones = zones.clone();
            move |event, window, cx| {
                let side = SideZone::at(&zones, event.bounds, event.event.position);
                if cx.default_global::<TabDrag>().side != side {
                    cx.global_mut::<TabDrag>().side = side;
                    window.refresh();
                }
            }
        })
        .children(zones.into_iter().map(|zone| {
            let workspace = workspace.clone();
            div()
                .absolute()
                .top(zone.top)
                .bottom_0()
                .w(zone.width)
                .map(|this| if zone.side == DockPlacement::Left { this.left_0() } else { this.right_0() })
                .on_drop::<DragPanel>(move |drag, window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.drop_agents_at_side(drag.panel(), zone.side, window, cx));
                })
        }))
        .children(preview)
        .into_any_element()
}

/// The space a dragged tab takes where it is dropped, saying what dropping
/// it does.
fn preview_card(icon: IconName, label: &'static str, t: &Tokens) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(px(6.))
        .bg(with_alpha(t.blue, 0x29))
        .border_2()
        .border_color(t.blue)
        .child(Icon::new(icon).size(px(15.)).text_color(t.text))
        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(label))
}

/// Drop the agents panel dragged from its side dock at `target` in the
/// editor area: the workspace moves it, as it keeps where the panel sits.
/// False for any other tab.
pub(super) fn agents_land(
    drag: &DragPanel,
    target: InsertTarget,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    workspace.update(cx, |workspace, cx| workspace.drop_agents_panel(drag.panel(), target, window, cx)).unwrap_or(false)
}

/// Move the dragged tab to `target`.
pub(super) fn land(
    drag: &DragPanel,
    target: InsertTarget,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    if !agents_land(drag, target, workspace, window, cx) {
        let _ = area.update(cx, |area, cx| area.move_panel(drag.panel(), target, window, cx));
    }
}

/// Where a tab dragged over a group would land: split off to one side of
/// the group, or added to it as a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    Tabs,
    Split(Placement),
}

impl Zone {
    /// The zone under `position` in a group whose content is `bounds`: the
    /// nearest edge when it is within `EDGE_BAND` of it (by fraction of the
    /// group's size, so corners divide diagonally), else the middle.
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
        if nearest.0 < EDGE_BAND { Self::Split(nearest.1) } else { Self::Tabs }
    }

    /// The space the dropped tab would take, as fractions of the group:
    /// `(left, top, right, bottom)`. A split shares the group equally.
    fn region(self) -> [f32; 4] {
        match self {
            Self::Tabs => [0., 0., 1., 1.],
            Self::Split(Placement::Left) => [0., 0., 0.5, 1.],
            Self::Split(Placement::Right) => [0.5, 0., 1., 1.],
            Self::Split(Placement::Top) => [0., 0., 1., 0.5],
            Self::Split(Placement::Bottom) => [0., 0.5, 1., 1.],
        }
    }

    fn label(self) -> (IconName, &'static str) {
        match self {
            Self::Tabs => (IconName::Move, "Move here"),
            Self::Split(Placement::Left) => (IconName::Columns2, "Split left"),
            Self::Split(Placement::Right) => (IconName::Columns2, "Split right"),
            Self::Split(Placement::Top) => (IconName::Rows2, "Split up"),
            Self::Split(Placement::Bottom) => (IconName::Rows2, "Split down"),
        }
    }

    /// What the dock does with a tab dropped here, on group `node`.
    fn target(self, node: NodeId) -> InsertTarget {
        match self {
            Self::Tabs => InsertTarget::Tabs { node, ix: None, activate: true },
            Self::Split(placement) => InsertTarget::Split { node, placement, size: None },
        }
    }

    /// Whether dropping `drag` here would change nothing: a tab put back
    /// into its own group, or split off a group it is alone in (base
    /// refuses both the same way).
    fn is_noop(self, drag: &DragPanel, node: NodeId, panels: usize) -> bool {
        drag.source() == node && (self == Self::Tabs || panels <= 1)
    }
}

/// The group's content with the drop zones over it while a tab is dragged. A
/// panel that draws its own header has none.
pub(super) fn over_content(
    content: AnyElement,
    group: &TabGroupContext,
    region: Region,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let node = group.node();
    let zone = window.use_keyed_state(ease_id("dove-drop-zone", node.as_u64()), cx, |_, _| None::<Zone>);
    let dragging = cx.has_active_drag() && cx.try_global::<TabDrag>().is_some_and(|drag| drag.from.is_some());
    // The agents panel dropped outside the editor area stays where it is
    // (a side takes it over this: `agents_sides`).
    let refused = dragging && region != Region::Editor && cx.global::<TabDrag>().agents;
    // A drag that ended elsewhere (or was cancelled) leaves nothing behind.
    if !cx.has_active_drag() {
        if zone.read(cx).is_some() {
            zone.update(cx, |zone, _| *zone = None);
        }
        if cx.try_global::<OverBar>().is_some_and(|over| over.0.is_some()) {
            cx.set_global(OverBar(None));
        }
        if cx.try_global::<TabDrag>().is_some_and(|drag| drag.from.is_some()) {
            cx.set_global(TabDrag::default());
        }
    }
    div()
        .relative()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(content)
        .when(dragging && !refused && region != Region::Bare, |this| this.child(zones(group, zone, area, workspace, cx)))
        .when(refused, |this| this.child(div().absolute().inset_0().on_drop::<DragPanel>(|_, _, _| {})))
        .into_any_element()
}

fn zones(
    group: &TabGroupContext,
    zone: Entity<Option<Zone>>,
    area: &WeakEntity<DockArea>,
    workspace: &WeakEntity<Workspace>,
    cx: &mut App,
) -> impl IntoElement {
    let t = tokens(cx);
    let node = group.node();
    let panels = group.panels().len();
    let over_side = over_side(cx);
    let current = zone.read(cx).filter(|_| !over_side);
    let over_bar = !over_side && cx.try_global::<OverBar>().and_then(|over| over.0) == Some(node);
    // "Esc cancels" once, in the group the tab came from.
    let source = cx.try_global::<TabDrag>().and_then(|drag| drag.from) == Some(node);
    let below = if group.active_panel().is_some_and(|panel| panel.view().downcast::<FilePanel>().is_ok()) { BREADCRUMB } else { px(0.) };

    let preview = current.map(|zone| {
        let [left, top, right, bottom] = zone.region();
        let (icon, label) = zone.label();
        let space = div()
            .absolute()
            .left(relative(left))
            .top(relative(top))
            .w(relative(right - left))
            .h(relative(bottom - top))
            .p(PREVIEW_INSET)
            .child(preview_card(icon, label, &t));
        div().absolute().top(below).bottom_0().left_0().right_0().child(space)
    });
    // Over the tab bar, the right half says a drop there splits.
    let bar_hint = (over_bar && current.is_none() && panels > 1).then(|| {
        div().absolute().top(px(14.)).h(px(270.)).left(relative(0.5)).ml(px(-5.)).right(px(10.)).child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(with_alpha(t.blue, 0x0d))
                .border_1()
                .border_color(with_alpha(t.blue, 0x59))
                .text_size(px(12.))
                .text_color(t.blue)
                .child("or drop here to split right"),
        )
    });

    div()
        .id(("dove-drop-zones", node.as_u64() as usize))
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
                    .then(|| Zone::at(event.bounds, position))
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
            let (area, workspace) = (area.clone(), workspace.clone());
            move |drag, window, cx| {
                let Some(landing) = zone.update(cx, |zone, _| zone.take()) else {
                    return;
                };
                if landing.is_noop(drag, node, panels) {
                    return;
                }
                land(drag, landing.target(node), &area, &workspace, window, cx);
            }
        })
        .children(preview)
        .children(bar_hint)
        .when(source, |this| {
            this.child(
                div()
                    .absolute()
                    .left(px(16.))
                    .bottom(px(16.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .bg(t.tooltip_bg)
                    .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).text_color(t.text_muted).child("Esc"))
                    .child(div().text_size(px(11.5)).text_color(t.text).child("cancels")),
            )
        })
}

/// The tab that follows the pointer while it is dragged: a tab-like chip
/// over a tab bar, a smaller card over the panes.
#[derive(Clone)]
pub(super) struct GhostTab {
    file: Option<PathBuf>,
    name: SharedString,
    /// Where the pointer took hold of the tab: gpui draws the ghost that
    /// far up and left of the pointer, so the ghost pads it back.
    grabbed: Point<Pixels>,
}

impl GhostTab {
    pub(super) fn of(file: Option<PathBuf>, name: SharedString) -> Self {
        Self { file, name, grabbed: Point::default() }
    }

    pub(super) fn grabbed_at(mut self, offset: Point<Pixels>) -> Self {
        self.grabbed = offset;
        self
    }
}

impl Render for GhostTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let over_bar = !over_side(cx) && cx.try_global::<OverBar>().is_some_and(|over| over.0.is_some());
        // Over a tab bar the chip shows a blue page, as drawn ("Editor tabs ·
        // interactions", Dragging a tab); over the panes, the file's own icon.
        let icon = match &self.file {
            Some(path) if !over_bar => file_icon(path, t.text_secondary, &t).size(px(14.)),
            Some(_) => Icon::new(IconName::FileText).size(px(13.)).text_color(t.blue),
            None if cx.try_global::<TabDrag>().is_some_and(|drag| drag.agents) => {
                Icon::new(IconName::Bot).size(px(14.)).text_color(t.text_secondary)
            }
            None => Icon::new(IconName::FileText).size(px(13.)).text_color(t.text_secondary),
        };
        let ghost = div()
            .id("dove-ghost-tab")
            .cursor_grab()
            .flex()
            .items_center()
            .rounded(px(7.))
            .bg(t.raised_bg)
            .border_1()
            .whitespace_nowrap()
            .text_color(t.text)
            .child(icon);
        let ghost = if over_bar {
            ghost
                .gap(px(7.))
                .px(px(12.))
                .py(px(8.))
                .opacity(0.95)
                .border_color(with_alpha(t.blue, 0x99))
                .shadow(vec![Tokens::drop_shadow(&t, 10., 24., 0xa0)])
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(self.name.clone()))
        } else {
            ghost
                .gap(px(6.))
                .pl(px(9.))
                .pr(px(10.))
                .py(px(5.))
                .opacity(0.92)
                .border_color(t.border_strong)
                .shadow(vec![Tokens::drop_shadow(&t, 8., 20., 0xa0)])
                .child(div().text_size(px(12.5)).child(self.name.clone()))
        };
        div().pl(self.grabbed.x + GHOST_FROM_POINTER).pt(self.grabbed.y + GHOST_FROM_POINTER).child(ghost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    fn group() -> Bounds<Pixels> {
        Bounds { origin: point(px(100.), px(50.)), size: size(px(800.), px(400.)) }
    }

    #[test]
    fn the_edges_split_and_the_middle_moves() {
        assert_eq!(Zone::at(group(), point(px(850.), px(250.))), Zone::Split(Placement::Right));
        assert_eq!(Zone::at(group(), point(px(120.), px(250.))), Zone::Split(Placement::Left));
        assert_eq!(Zone::at(group(), point(px(500.), px(60.))), Zone::Split(Placement::Top));
        assert_eq!(Zone::at(group(), point(px(500.), px(440.))), Zone::Split(Placement::Bottom));
        assert_eq!(Zone::at(group(), point(px(500.), px(250.))), Zone::Tabs);
    }

    /// Near a corner the nearer edge wins, by fraction of the group's size.
    #[test]
    fn corners_divide_diagonally() {
        // 5% from the right, 10% from the top.
        assert_eq!(Zone::at(group(), point(px(860.), px(90.))), Zone::Split(Placement::Right));
        // 10% from the right, 5% from the top.
        assert_eq!(Zone::at(group(), point(px(820.), px(70.))), Zone::Split(Placement::Top));
    }

    /// Where the agents panel dragged from `place` goes, let go at (`x`, `y`)
    /// in a view from (100, 50) to (900, 450).
    fn side(place: DockPlacement, docks: [Option<Pixels>; 2], x: f32, y: f32) -> Option<DockPlacement> {
        side_with_rail(place, px(0.), docks, x, y)
    }

    /// The same with the sidebar's rail, `rail` wide, at the view's left.
    fn side_with_rail(place: DockPlacement, rail: Pixels, docks: [Option<Pixels>; 2], x: f32, y: f32) -> Option<DockPlacement> {
        SideZone::at(&SideZone::all(place, rail, docks, px(38.)), group(), point(px(x), px(y)))
    }

    #[test]
    fn a_side_is_its_dock_or_a_band_at_the_edge() {
        use DockPlacement::{Left, Right};
        let sidebar = [Some(px(265.)), None];
        assert_eq!(side(Right, sidebar, 100., 60.), Some(Left));
        assert_eq!(side(Right, sidebar, 364., 440.), Some(Left), "over the sidebar");
        assert_eq!(side(Right, sidebar, 365., 250.), None, "over the editor area");
        assert_eq!(side(Right, [None, Some(px(345.))], 179., 250.), Some(Left), "the sidebar is hidden");
        assert_eq!(side(Right, [None, Some(px(345.))], 180., 250.), None);
        assert_eq!(side(Left, sidebar, 821., 60.), Some(Right));
        assert_eq!(side(Left, sidebar, 820., 60.), None);
    }

    /// The band is as deep over the editor area as with no rail.
    #[test]
    fn the_left_side_reaches_past_the_sidebars_rail() {
        use DockPlacement::{Center, Left, Right};
        let rail = px(45.);
        assert_eq!(side_with_rail(Right, rail, [None, None], 100., 250.), Some(Left), "over the rail");
        assert_eq!(side_with_rail(Right, rail, [None, None], 224., 250.), Some(Left));
        assert_eq!(side_with_rail(Right, rail, [None, None], 225., 250.), None);
        assert_eq!(side_with_rail(Right, rail, [Some(px(200.)), None], 344., 250.), Some(Left), "and past a dock beside it");
        assert_eq!(side_with_rail(Right, rail, [Some(px(200.)), None], 345., 250.), None);
        assert_eq!(side_with_rail(Center, rail, [None, None], 821., 250.), Some(Right), "the right side has none");
        assert_eq!(side_with_rail(Center, rail, [None, None], 820., 250.), None);
    }

    #[test]
    fn the_side_it_is_at_and_outside_the_view_are_no_place() {
        use DockPlacement::{Left, Right};
        let docks = [Some(px(265.)), Some(px(345.))];
        assert_eq!(side(Right, docks, 880., 250.), None);
        assert_eq!(side(Left, docks, 110., 250.), None);
        for (x, y) in [(99., 250.), (901., 250.), (110., 49.), (110., 451.)] {
            assert_eq!(side(DockPlacement::Center, docks, x, y), None, "{x}, {y}");
        }
    }

    /// Its tab still goes first or last in the bar.
    #[test]
    fn from_the_editor_area_the_bands_start_below_the_tabs() {
        use DockPlacement::{Center, Left, Right};
        assert_eq!(side(Center, [None, None], 110., 87.), None);
        assert_eq!(side(Center, [None, None], 110., 88.), Some(Left));
        assert_eq!(side(Center, [None, None], 890., 88.), Some(Right));
        assert_eq!(side(Center, [Some(px(265.)), None], 110., 60.), Some(Left), "the sidebar has no tabs of the editor's");
    }
}
