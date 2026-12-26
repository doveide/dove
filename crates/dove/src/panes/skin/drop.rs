//! A tab dragged out of its bar (frames "Editor tabs · interactions" and
//! "Code tab · panes: resize, hide, split and move"): its ghost follows the
//! pointer; over a group, five zones: the four edges split the group that
//! way and the middle moves the tab into it, with a preview of the space
//! the new pane takes and what dropping does; over a tab bar, the right
//! half of the group offers a split; Esc cancels.
//!
//! The agents panel at a side has no tab: its header drags as one
//! ([`agents_handle`]). It lands in the editor area only ([`agents_land`]):
//! in another dock it would cover the panes there.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Placement,
    dock::{DockArea, DragPanel, InsertTarget, NodeId, PanelId, TabGroupContext},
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
}

impl Global for TabDrag {}

/// A tab of group `node`, the agents panel's (`agents`) or another, started
/// being dragged.
pub(super) fn tab_drag_started(node: NodeId, agents: bool, cx: &mut App) {
    cx.set_global(TabDrag { from: Some(node), agents });
}

/// `header`, of the agents panel `panel` alone in the group `node` of a side
/// dock, dragged like a tab.
pub(crate) fn agents_handle(header: Stateful<Div>, panel: PanelId, node: NodeId) -> Stateful<Div> {
    header.on_drag(DragPanel::new(panel, node), move |drag, offset, _, cx| {
        cx.stop_propagation();
        tab_drag_started(node, true, cx);
        drag.set_drag_offset(offset);
        drag.set_preview_size(GHOST_SIZE);
        cx.new(|_| GhostTab::of(None, "Agents".into()).grabbed_at(offset))
    })
}

/// Drop the agents panel dragged from its side dock at `target`: the
/// workspace moves it, as it keeps where the panel sits. False for any other
/// tab.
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
    // The agents panel dropped outside the editor area stays where it is.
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
        .when(refused, |this| this.child(div().absolute().inset_0().on_drop::<DragPanel>(|_, _, _| {}).child(EscCancels)))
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
    let current = *zone.read(cx);
    let over_bar = cx.try_global::<OverBar>().and_then(|over| over.0) == Some(node);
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
            .child(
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
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(label)),
            );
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
        .child(EscCancels)
}

/// Esc while a tab is dragged ends the drag where it began.
struct EscCancels;

impl IntoElement for EscCancels {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for EscCancels {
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
        window.on_key_event(|event: &KeyDownEvent, phase, window, cx| {
            if phase.capture() && event.keystroke.key == "escape" && cx.stop_active_drag(window) {
                cx.set_global(OverBar(None));
                cx.stop_propagation();
                window.refresh();
            }
        });
    }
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
        let over_bar = cx.try_global::<OverBar>().is_some_and(|over| over.0.is_some());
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
}
