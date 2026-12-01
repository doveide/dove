//! The flow canvas: the grid and wires in one `canvas()` paint, the node
//! cards as absolutely positioned elements over it, the ports and the
//! drag's ghost wire painted over those, then the wire label pills, the
//! legend, the zoom control and the minimap. The same canvas runs the
//! editor (gestures edit the [`FlowDoc`]) and the live view (read-only, with
//! a [`RunOverlay`] of node states and wire pulses).
//!
//! Hit testing is geometric, from the layout drawn last frame, in the
//! design's order: ports, cards, wire pills, wires, the background.
//!
//! Gestures: drag a card to move it (and the rest of the selection; snaps
//! to 8px, Alt doesn't), drag from a port to connect (compatible ports light
//! up; release on a card for its first compatible free port, on the
//! background for quick add), drag from a wired input to lift its wire off,
//! drag the background for a marquee (Shift adds), middle-drag or the wheel
//! to pan, Ctrl+wheel to zoom about the pointer.
//!
//! Nothing animates at rest: hover only re-renders on input, the swarm
//! zoom is a one-shot transition, and the live view's moving dots ask for
//! frames only while a node runs and the window is active.

use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{NodeState, Pulse};
use dove_flow::{
    model::{Node, NodeId, NodeKind, PortId, PortRef, Wire, WireId, WireKind},
    ports::{self, PortDir, PortType},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    doc::{DocEvent, FlowDoc, Selection},
    geometry::{self, Card, Line, Pos, Rect, Viewport, WirePath},
    node_card::{self, CardRun, CardView},
    paint::{self, PortShape, WireShape},
    palette::PaletteDrag,
};
use crate::{
    actions::{
        FLOW_CANVAS_CONTEXT, FlowCopy, FlowCut, FlowDelete, FlowDuplicate, FlowEnterSwarm, FlowFit, FlowFrameSelection,
        FlowMakeSwarm, FlowNudgeDown, FlowNudgeDownFar, FlowNudgeLeft, FlowNudgeLeftFar, FlowNudgeRight, FlowNudgeRightFar,
        FlowNudgeUp, FlowNudgeUpFar, FlowPaste, FlowQuickAdd, FlowRedo, FlowSelectAll, FlowUndo, FlowUngroup, FlowZoomIn,
        FlowZoomOut,
    },
    motion,
    theme::{Tokens, tokens},
    viewport_math,
};

/// A press moves this many px before it becomes a drag.
const DRAG_SLOP: f32 = 3.;
/// Arrows nudge the selection by this; with Shift, the far one.
const NUDGE: f32 = 8.;
const NUDGE_FAR: f32 = 32.;
/// Entering or leaving a swarm zooms over this long (none with reduced motion).
const SWARM_ZOOM: Duration = Duration::from_millis(220);
const CARD_FADE: Duration = Duration::from_millis(120);
/// The live view's wire pulses stay this long.
const PULSE_LIFE: Duration = Duration::from_secs(4);
const MINIMAP_W: f32 = 180.;
const MINIMAP_H: f32 = 116.;
const LEGEND_H: f32 = 36.;
const OVERLAY_MARGIN: f32 = 12.;

// The live view's overlay.

/// What a run shows on the canvas (the live view feeds this from
/// `FlowEvent`s).
#[derive(Clone, Debug, Default)]
pub struct RunOverlay {
    /// By node path: `n4`, or `n9/n2` inside a swarm.
    pub nodes: HashMap<Arc<str>, NodeRun>,
    pub pulses: Vec<WirePulse>,
}

#[derive(Clone, Debug)]
pub struct NodeRun {
    pub state: NodeState,
    /// "1 of 2 arrived", "round 2 of 5".
    pub detail: Option<String>,
    /// The node's copies: their agent names and states.
    pub copies: Vec<(Arc<str>, NodeState)>,
    /// A swarm's progress: copies done of started.
    pub progress: Option<(u32, u32)>,
    /// The node's spend so far.
    pub spend: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct WirePulse {
    /// Scope path + wire id: `w5`, or `n3/v4` inside a swarm.
    pub wire: Arc<str>,
    pub label: String,
    pub pulse: Pulse,
    pub since: Instant,
}

#[derive(Clone, Debug)]
pub enum CanvasEvent {
    /// A connect drag let go on the background (`from`: the port it came
    /// from), or Space: quick add at `world`, shown at `screen` (window px).
    QuickAdd { screen: Point<Pixels>, world: Pos, from: Option<PortRef> },
    /// Something the user tried was refused ("‘result’ can't connect to ‘start’").
    Notice(SharedString),
    /// The live view: an agent copy double-clicked (open its watch tab).
    OpenCopy { node: Arc<str>, agent: Arc<str> },
}

/// The end of a connect drag that stays put.
#[derive(Clone, Debug, PartialEq)]
struct DragEnd {
    port: PortRef,
    dir: PortDir,
    ty: PortType,
}

#[derive(Clone, Debug)]
enum Gesture {
    Idle,
    Panning { from: Point<Pixels>, pan0: Pos },
    /// Pressed on a card; becomes a move past the slop.
    Pressed { node: NodeId, from: Point<Pixels>, additive: bool },
    Moving { from: Pos, starts: Vec<(NodeId, Pos)>, snap: bool },
    Connecting { from: DragEnd, cursor: Pos, target: Option<PortRef>, replacing: Option<WireId> },
    Marquee { from: Pos, to: Pos, base: Selection },
    /// Dragging on the minimap.
    Minimap,
}

#[derive(Clone, Copy, Debug)]
struct Transition {
    from: Viewport,
    to: Viewport,
    started: Instant,
    duration: Duration,
}

/// What was drawn last frame, for hit tests.
#[derive(Default)]
struct Layout {
    cards: Vec<(Node, Card)>,
    wires: Vec<(Wire, WirePath)>,
    /// The graph's bounds with no ports revealed: what the auto-fit frames.
    stable_bounds: Option<Rect>,
}

impl Layout {
    fn card(&self, id: &NodeId) -> Option<&(Node, Card)> {
        self.cards.iter().find(|(node, _)| &node.id == id)
    }

    fn rect(&self, id: &NodeId) -> Option<Rect> {
        self.card(id).map(|(node, card)| geometry::node_rect(node, card))
    }

    fn anchor(&self, end: &PortRef, toward: Option<Pos>) -> Option<Pos> {
        let (node, card) = self.card(&end.node)?;
        card.anchor(node.at, &end.port, toward)
    }

    /// The topmost card under `world`.
    fn node_at(&self, world: Pos) -> Option<&Node> {
        self.cards
            .iter()
            .rev()
            .find(|(node, card)| geometry::node_rect(node, card).contains(world))
            .map(|(node, _)| node)
    }

    /// The port under `world`, within `reach` world units.
    fn port_at(&self, world: Pos, reach: f32) -> Option<(PortRef, PortDir, PortType)> {
        let mut best: Option<(f32, PortRef, PortDir, PortType)> = None;
        for (node, card) in self.cards.iter().rev() {
            for slot in &card.ports {
                let anchors = match slot.side {
                    geometry::Side::Talk => vec![
                        [node.at[0] + slot.at[0], node.at[1]],
                        [node.at[0] + slot.at[0], node.at[1] + card.size[1]],
                    ],
                    _ => vec![[node.at[0] + slot.at[0], node.at[1] + slot.at[1]]],
                };
                for anchor in anchors {
                    let d = ((anchor[0] - world[0]).powi(2) + (anchor[1] - world[1]).powi(2)).sqrt();
                    if d <= reach && best.as_ref().is_none_or(|(best, ..)| d < *best) {
                        best = Some((d, PortRef { node: node.id.clone(), port: slot.port.id.clone() }, slot.port.dir, slot.port.ty));
                    }
                }
            }
        }
        best.map(|(_, port, dir, ty)| (port, dir, ty))
    }

    fn wire_at(&self, world: Pos, reach: f32, prefer: &BTreeSet<WireId>) -> Option<WireId> {
        let mut best: Option<(f32, &WireId)> = None;
        for (wire, path) in &self.wires {
            let d = geometry::distance(path, world) - if prefer.contains(&wire.id) { reach / 2. } else { 0. };
            if d <= reach && best.is_none_or(|(best, _)| d < best) {
                best = Some((d, &wire.id));
            }
        }
        best.map(|(_, id)| id.clone())
    }

    fn bounds(&self) -> Option<Rect> {
        self.cards
            .iter()
            .map(|(node, card)| geometry::node_rect(node, card))
            .reduce(|a, b| a.union(&b))
    }
}

pub struct FlowCanvas {
    doc: Entity<FlowDoc>,
    editable: bool,
    focus_handle: FocusHandle,
    view: Viewport,
    /// The views of the levels above the one shown (restored on the way up).
    saved_views: Vec<Viewport>,
    transition: Option<Transition>,
    /// The canvas's window bounds, from its last paint.
    bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Fit the graph once the canvas knows its size.
    fit_pending: bool,
    /// The user moved the view (pan, zoom, a swarm entered): stop auto-fitting.
    view_touched: bool,
    /// The graph bounds the view was last fitted to.
    fitted_world: Option<Rect>,
    gesture: Gesture,
    hover_node: Option<NodeId>,
    hover_port: Option<PortRef>,
    layout: Layout,
    /// Nodes added since the canvas opened fade in; the generation keys it.
    known: BTreeSet<NodeId>,
    fresh: HashMap<NodeId, u64>,
    generation: u64,
    minimap: bool,
    run: Option<RunOverlay>,
    pulse_timer: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<CanvasEvent> for FlowCanvas {}

impl Focusable for FlowCanvas {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A node's path in run events: the scope's swarm nodes, then its id.
pub fn node_path(scope: &[NodeId], node: &NodeId) -> String {
    let mut path = String::new();
    for step in scope {
        path.push_str(step.as_str());
        path.push('/');
    }
    path.push_str(node.as_str());
    path
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

fn lerp_view(a: Viewport, b: Viewport, t: f32) -> Viewport {
    // Zoom eases geometrically so the motion feels even.
    let zoom = a.zoom * (b.zoom / a.zoom).powf(t);
    // The world point at the view's centre-ish moves linearly in screen terms.
    let pan = [a.pan[0] + (b.pan[0] - a.pan[0]) * t, a.pan[1] + (b.pan[1] - a.pan[1]) * t];
    Viewport { pan, zoom }
}

impl FlowCanvas {
    /// The editor's canvas over `doc`.
    pub fn new(doc: Entity<FlowDoc>, cx: &mut Context<Self>) -> Self {
        Self::build(doc, true, cx)
    }

    /// A read-only canvas for the live view; feed it with [`Self::set_run`].
    pub fn run_view(doc: Entity<FlowDoc>, cx: &mut Context<Self>) -> Self {
        Self::build(doc, false, cx)
    }

    fn build(doc: Entity<FlowDoc>, editable: bool, cx: &mut Context<Self>) -> Self {
        let known = doc.read(cx).graph().nodes.iter().map(|node| node.id.clone()).collect();
        let subscriptions = vec![cx.subscribe(&doc, |this: &mut Self, _, event: &DocEvent, cx| {
            match event {
                DocEvent::ScopeChanged => this.scope_changed(cx),
                DocEvent::Changed => this.note_new_nodes(cx),
                DocEvent::SelectionChanged => {}
                // Saving changes nothing the canvas draws.
                DocEvent::Saved => return,
            }
            cx.notify();
        })];
        FlowCanvas {
            doc,
            editable,
            focus_handle: cx.focus_handle(),
            view: Viewport::default(),
            saved_views: Vec::new(),
            transition: None,
            bounds: Rc::default(),
            fit_pending: true,
            view_touched: false,
            fitted_world: None,
            gesture: Gesture::Idle,
            hover_node: None,
            hover_port: None,
            layout: Layout::default(),
            known,
            fresh: HashMap::new(),
            generation: 0,
            minimap: false,
            run: None,
            pulse_timer: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn doc(&self) -> &Entity<FlowDoc> {
        &self.doc
    }

    pub fn viewport(&self) -> Viewport {
        self.view
    }

    /// The live view's node states and pulses.
    pub fn set_run(&mut self, run: RunOverlay, cx: &mut Context<Self>) {
        // One timer for the next pulse to fade, not frames.
        let next_expiry = run.pulses.iter().map(|pulse| pulse.since + PULSE_LIFE).min();
        self.pulse_timer = next_expiry.map(|at| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(at.saturating_duration_since(Instant::now())).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(run) = &mut this.run {
                        run.pulses.retain(|pulse| pulse.since.elapsed() < PULSE_LIFE);
                    }
                    let run = this.run.take().unwrap_or_default();
                    this.set_run(run, cx);
                });
            })
        });
        self.run = Some(run);
        cx.notify();
    }

    fn note_new_nodes(&mut self, cx: &mut Context<Self>) {
        let now: BTreeSet<NodeId> = self.doc.read(cx).graph().nodes.iter().map(|node| node.id.clone()).collect();
        for id in now.difference(&self.known) {
            self.generation += 1;
            self.fresh.insert(id.clone(), self.generation);
        }
        self.fresh.retain(|id, _| now.contains(id));
        self.known = now;
    }

    fn scope_changed(&mut self, cx: &mut Context<Self>) {
        self.view_touched = true;
        let depth = self.doc.read(cx).scope().len();
        self.known = self.doc.read(cx).graph().nodes.iter().map(|node| node.id.clone()).collect();
        self.fresh.clear();
        self.gesture = Gesture::Idle;
        self.hover_node = None;
        self.hover_port = None;
        let from = self.view;
        if depth > self.saved_views.len() {
            // Entered: from the swarm card's bounds to the inner graph fitted.
            let card = self.doc.read(cx).selection().single_node().cloned();
            let card_rect = card.and_then(|card| self.layout.rect(&card));
            self.saved_views.push(self.view);
            self.layout = self.compute_layout(cx);
            let view_size = self.view_size();
            let Some(inner) = self.layout.bounds() else { return };
            let to = Viewport::fit(inner, view_size);
            let start = match card_rect {
                Some(card) => {
                    // The inner graph squeezed into the card's screen rect.
                    let screen = [from.to_screen([card.x, card.y]), from.to_screen([card.right(), card.bottom()])];
                    let zoom = ((screen[1][0] - screen[0][0]) / inner.w.max(1.)).min((screen[1][1] - screen[0][1]) / inner.h.max(1.));
                    let zoom = zoom.max(0.02);
                    let center = [(screen[0][0] + screen[1][0]) / 2., (screen[0][1] + screen[1][1]) / 2.];
                    let c = inner.center();
                    Viewport { pan: [center[0] - c[0] * zoom, center[1] - c[1] * zoom], zoom }
                }
                None => to,
            };
            self.view = to;
            self.start_transition(start, to, cx);
        } else {
            while self.saved_views.len() > depth {
                let restored = self.saved_views.pop().unwrap_or_default();
                self.view = restored;
            }
            self.start_transition(from, self.view, cx);
        }
    }

    fn start_transition(&mut self, from: Viewport, to: Viewport, cx: &mut Context<Self>) {
        let duration = motion::duration(SWARM_ZOOM, cx);
        self.transition =
            (!duration.is_zero() && from != to).then_some(Transition { from, to, started: Instant::now(), duration });
        cx.notify();
    }

    fn shown_view(&mut self, window: &mut Window) -> Viewport {
        let Some(transition) = self.transition else { return self.view };
        let t = transition.started.elapsed().as_secs_f32() / transition.duration.as_secs_f32();
        if t >= 1. {
            self.transition = None;
            return self.view;
        }
        window.request_animation_frame();
        lerp_view(transition.from, transition.to, ease_out(t))
    }

    fn view_size(&self) -> [f32; 2] {
        let bounds = self.bounds.get();
        [f32::from(bounds.size.width).max(1.), f32::from(bounds.size.height).max(1.)]
    }

    fn local(&self, position: Point<Pixels>) -> Pos {
        let origin = self.bounds.get().origin;
        [f32::from(position.x - origin.x), f32::from(position.y - origin.y)]
    }

    fn world(&self, position: Point<Pixels>) -> Pos {
        self.view.to_world(self.local(position))
    }

    /// Fit the shown graph in the canvas.
    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.view_touched = false;
        self.layout = self.compute_layout(cx);
        if let Some(bounds) = self.layout.bounds() {
            let to = Viewport::fit(bounds, self.view_size());
            self.start_transition(self.view, to, cx);
            self.view = to;
        }
        cx.notify();
    }

    /// Frame the selection (F), or everything when nothing is selected.
    pub fn frame_selection(&mut self, cx: &mut Context<Self>) {
        self.view_touched = true;
        let selection = self.doc.read(cx).selection().clone();
        let rect = selection.nodes.iter().filter_map(|id| self.layout.rect(id)).reduce(|a, b| a.union(&b));
        let Some(rect) = rect else { return self.fit(cx) };
        let to = Viewport::fit(rect, self.view_size());
        self.start_transition(self.view, to, cx);
        self.view = to;
        cx.notify();
    }

    pub fn zoom_step(&mut self, up: bool, cx: &mut Context<Self>) {
        self.view_touched = true;
        let [w, h] = self.view_size();
        self.view = self.view.step(up, [w / 2., h / 2.]);
        cx.notify();
    }

    pub fn zoom_to(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.view_touched = true;
        let [w, h] = self.view_size();
        self.view = self.view.zoom_about(zoom, [w / 2., h / 2.]);
        cx.notify();
    }

    /// Scroll so `world` shows at the canvas's centre (a problem's node).
    pub fn center_on(&mut self, rect: Rect, cx: &mut Context<Self>) {
        self.view_touched = true;
        let [w, h] = self.view_size();
        let c = rect.center();
        let to = Viewport { pan: [w / 2. - c[0] * self.view.zoom, h / 2. - c[1] * self.view.zoom], zoom: self.view.zoom };
        self.start_transition(self.view, to, cx);
        self.view = to;
        cx.notify();
    }

    /// The world point at the canvas's centre.
    pub fn center_world(&self) -> Pos {
        let [w, h] = self.view_size();
        self.view.to_world([w / 2., h / 2.])
    }

    pub fn node_rect(&self, id: &NodeId) -> Option<Rect> {
        self.layout.rect(id)
    }

    /// Where the pointer is in world units, when it's over the canvas.
    pub fn pointer_world(&self, window: &Window) -> Option<Pos> {
        let position = window.mouse_position();
        self.bounds.get().contains(&position).then(|| self.world(position))
    }

    pub fn world_to_window(&self, world: Pos) -> Point<Pixels> {
        let s = self.view.to_screen(world);
        let origin = self.bounds.get().origin;
        point(origin.x + px(s[0]), origin.y + px(s[1]))
    }

    // Layout.

    fn compute_layout(&self, cx: &App) -> Layout {
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let graph = doc.graph();
        let connecting = matches!(self.gesture, Gesture::Connecting { .. });
        let lifted = match &self.gesture {
            Gesture::Connecting { replacing: Some(id), .. } => Some(id.clone()),
            _ => None,
        };
        let scope = doc.scope().to_vec();
        let run = self.run.as_ref();
        let laid: Vec<(Node, Card, Rect)> = graph
            .nodes
            .iter()
            .map(|node| {
                let wired = |port: &PortId| {
                    graph.wires.iter().any(|wire| {
                        Some(&wire.id) != lifted.as_ref()
                            && ((wire.from.node == node.id && &wire.from.port == port)
                                || (wire.to.node == node.id && &wire.to.port == port))
                    })
                };
                let reveal = self.editable && (connecting || self.hover_node.as_ref() == Some(&node.id));
                let extra = run.map(|run| run_lines(run, &node_path(&scope, &node.id))).unwrap_or_default();
                let chip = run
                    .and_then(|run| run.nodes.get(node_path(&scope, &node.id).as_str()))
                    .and_then(|state| node_card::state_label(&state.state))
                    .map(geometry::state_chip_width);
                let lay = |reveal: bool| {
                    let mut card = geometry::card(&flow.swarms, node, &wired, reveal, &extra);
                    // A run's state chip takes the badge's place: room for it beside the title.
                    if chip.is_some() {
                        geometry::fit_title(&mut card, chip);
                    }
                    card
                };
                let card = lay(reveal);
                // What the auto-fit frames: the card as it is when nothing reveals its ports.
                let stable = if reveal { geometry::node_rect(node, &lay(false)) } else { geometry::node_rect(node, &card) };
                (node.clone(), card, stable)
            })
            .collect();
        let stable_bounds = laid.iter().map(|(_, _, rect)| *rect).reduce(|a, b| a.union(&b));
        let cards = laid.into_iter().map(|(node, card, _)| (node, card)).collect();
        let mut layout = Layout { cards, wires: Vec::new(), stable_bounds };
        for wire in &graph.wires {
            if Some(&wire.id) == lifted.as_ref() {
                continue;
            }
            let from_rect = layout.rect(&wire.from.node);
            let to_rect = layout.rect(&wire.to.node);
            let toward_to = to_rect.map(|rect| rect.center());
            let toward_from = from_rect.map(|rect| rect.center());
            let (Some(from), Some(to)) = (layout.anchor(&wire.from, toward_to), layout.anchor(&wire.to, toward_from)) else {
                continue;
            };
            let retry_top = (wire.kind == WireKind::RunsNext && wire.retry.is_some())
                .then(|| from_rect.zip(to_rect).map(|(a, b)| a.y.min(b.y)))
                .flatten();
            layout.wires.push((wire.clone(), geometry::wire_path(wire.kind, from, to, retry_top)));
        }
        layout
    }

    // Input.

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // In the editor any press means the user is at work: the view stays put from now on.
        if self.editable {
            self.view_touched = true;
        }
        self.focus_handle.focus(window, cx);
        let world = self.world(event.position);
        let reach = geometry::PORT_HIT / self.view.zoom;
        let additive = event.modifiers.shift || event.modifiers.control;
        self.transition = None;

        // Ports.
        if self.editable
            && let Some((port, dir, ty)) = self.layout.port_at(world, reach)
        {
            self.start_connect(port, dir, ty, world, cx);
            cx.stop_propagation();
            return;
        }
        // Cards.
        if let Some(node) = self.layout.node_at(world).cloned() {
            if event.click_count >= 2 {
                self.double_click(&node, cx);
                return;
            }
            let selection = self.doc.read(cx).selection().clone();
            let selected = selection.nodes.contains(&node.id);
            let next = if additive {
                let mut next = selection.clone();
                if !next.nodes.remove(&node.id) {
                    next.nodes.insert(node.id.clone());
                }
                next
            } else if selected {
                selection.clone()
            } else {
                Selection::node(node.id.clone())
            };
            self.doc.update(cx, |doc, cx| doc.select(next, cx));
            if self.editable {
                self.gesture = Gesture::Pressed { node: node.id, from: event.position, additive };
            }
            cx.notify();
            return;
        }
        // Wires.
        let preferred = self.doc.read(cx).selection().wires.clone();
        if let Some(wire) = self.layout.wire_at(world, geometry::WIRE_HIT / self.view.zoom, &preferred) {
            let mut next = if additive { self.doc.read(cx).selection().clone() } else { Selection::default() };
            if !next.wires.remove(&wire) {
                next.wires.insert(wire);
            }
            self.doc.update(cx, |doc, cx| doc.select(next, cx));
            return;
        }
        // The background: a marquee (the editor) or a pan (the live view).
        if self.editable {
            let base = if additive { self.doc.read(cx).selection().clone() } else { Selection::default() };
            self.doc.update(cx, |doc, cx| doc.select(base.clone(), cx));
            self.gesture = Gesture::Marquee { from: world, to: world, base };
        } else {
            self.doc.update(cx, |doc, cx| doc.select(Selection::default(), cx));
            self.gesture = Gesture::Panning { from: event.position, pan0: self.view.pan };
            self.view_touched = true;
        }
        cx.notify();
    }

    fn double_click(&mut self, node: &Node, cx: &mut Context<Self>) {
        if matches!(node.kind, NodeKind::Swarm { .. }) {
            self.gesture = Gesture::Idle;
            let id = node.id.clone();
            self.doc.update(cx, |doc, cx| {
                doc.select(Selection::node(id.clone()), cx);
                doc.enter(&id, cx);
            });
            return;
        }
        if !self.editable
            && let Some(run) = &self.run
        {
            let scope = self.doc.read(cx).scope().to_vec();
            let path: Arc<str> = node_path(&scope, &node.id).into();
            if let Some((agent, _)) = run.nodes.get(&path).and_then(|state| {
                state.copies.iter().find(|(_, state)| *state == NodeState::Running).or(state.copies.first())
            }) {
                cx.emit(CanvasEvent::OpenCopy { node: path.clone(), agent: agent.clone() });
            }
        }
    }

    fn start_connect(&mut self, port: PortRef, dir: PortDir, ty: PortType, world: Pos, cx: &mut Context<Self>) {
        let graph = self.doc.read(cx).graph().clone();
        // Dragging from a wired input lifts its (last) wire off, as in UE.
        if dir == PortDir::In
            && let Some(wire) = graph.wires.iter().rev().find(|wire| wire.to == port)
        {
            let flow = self.doc.read(cx).flow().clone();
            let from_node = graph.node(&wire.from.node);
            let found = from_node.and_then(|node| ports::find(&node.kind, &flow.swarms, &wire.from.port));
            if let Some(from_port) = found {
                self.gesture = Gesture::Connecting {
                    from: DragEnd { port: wire.from.clone(), dir: from_port.dir, ty: from_port.ty },
                    cursor: world,
                    target: None,
                    replacing: Some(wire.id.clone()),
                };
                cx.notify();
                return;
            }
        }
        self.gesture = Gesture::Connecting { from: DragEnd { port, dir, ty }, cursor: world, target: None, replacing: None };
        cx.notify();
    }

    /// Whether a wire from the drag's fixed end to `other` would be allowed,
    /// and the wire (outputs first).
    fn candidate(&self, from: &DragEnd, other: &PortRef, replacing: Option<&WireId>, cx: &App) -> Result<Wire, String> {
        let doc = self.doc.read(cx);
        let mut graph = doc.graph().clone();
        if let Some(lifted) = replacing {
            graph.wires.retain(|wire| &wire.id != lifted);
        }
        let flow = doc.flow();
        let other_dir = graph
            .node(&other.node)
            .and_then(|node| ports::find(&node.kind, &flow.swarms, &other.port))
            .map(|port| port.dir)
            .ok_or_else(|| "That port is gone.".to_owned())?;
        let (out, into) = match (from.dir, other_dir) {
            (PortDir::In, _) => (other.clone(), from.port.clone()),
            (PortDir::Side, PortDir::Side) => (from.port.clone(), other.clone()),
            _ => (from.port.clone(), other.clone()),
        };
        if graph.wires.iter().any(|wire| wire.from == out && wire.to == into) {
            return Err("They're already wired.".to_owned());
        }
        let kind = ports::connect(&graph, &flow.swarms, &out, &into).map_err(|refusal| refusal.to_string())?;
        // A runs-next wire back into an agent's start that closes a loop is a retry.
        let retry = (kind == WireKind::RunsNext && into.port.as_str() == "start" && reaches(&graph, &into.node, &out.node))
            .then_some(3);
        Ok(Wire { id: WireId::new(""), kind, from: out, to: into, retry })
    }

    fn drag_target(&self, from: &DragEnd, world: Pos, replacing: Option<&WireId>, cx: &App) -> Option<PortRef> {
        let reach = geometry::PORT_HIT * 1.5 / self.view.zoom;
        if let Some((port, ..)) = self.layout.port_at(world, reach)
            && self.candidate(from, &port, replacing, cx).is_ok()
        {
            return Some(port);
        }
        // Over a card: its first compatible free port.
        let node = self.layout.node_at(world)?;
        let doc = self.doc.read(cx);
        let ports = ports::ports(&node.kind, &doc.flow().swarms);
        ports
            .iter()
            .map(|port| PortRef { node: node.id.clone(), port: port.id.clone() })
            .filter(|port| port != &from.port)
            .find(|port| {
                let free = !doc.graph().wires.iter().any(|wire| &wire.to == port || &wire.from == port);
                free && self.candidate(from, port, replacing, cx).is_ok()
            })
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.gesture, Gesture::Idle) {
            self.update_hover(event.position, cx);
            return;
        }
        let _ = window;
        self.drag_to(event.position, event.modifiers, cx);
    }

    fn update_hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !self.bounds.get().contains(&position) {
            if self.hover_node.is_some() || self.hover_port.is_some() {
                self.hover_node = None;
                self.hover_port = None;
                cx.notify();
            }
            return;
        }
        let world = self.world(position);
        let port = self.layout.port_at(world, geometry::PORT_HIT / self.view.zoom).map(|(port, ..)| port);
        let node = port.as_ref().map(|port| port.node.clone()).or_else(|| self.layout.node_at(world).map(|node| node.id.clone()));
        if node != self.hover_node || port != self.hover_port {
            self.hover_node = node;
            self.hover_port = port;
            cx.notify();
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, modifiers: Modifiers, cx: &mut Context<Self>) {
        let world = self.world(position);
        match self.gesture.clone() {
            Gesture::Idle | Gesture::Minimap => {}
            Gesture::Panning { from, pan0 } => {
                self.view.pan = [pan0[0] + f32::from(position.x - from.x), pan0[1] + f32::from(position.y - from.y)];
                cx.notify();
            }
            Gesture::Pressed { node, from, .. } => {
                let moved = f32::from((position.x - from.x).abs()).max(f32::from((position.y - from.y).abs()));
                if moved < DRAG_SLOP {
                    return;
                }
                let doc = self.doc.read(cx);
                let mut ids = doc.selection().nodes.clone();
                ids.insert(node);
                let starts = ids.iter().filter_map(|id| doc.node(id).map(|node| (id.clone(), node.at))).collect();
                self.gesture = Gesture::Moving { from: self.world(from), starts, snap: !modifiers.alt };
                self.drag_to(position, modifiers, cx);
            }
            Gesture::Moving { from, starts, .. } => {
                let delta = [world[0] - from[0], world[1] - from[1]];
                let snap = !modifiers.alt;
                let moves: Vec<(NodeId, Pos)> = starts
                    .iter()
                    .map(|(id, at)| {
                        let to = [at[0] + delta[0], at[1] + delta[1]];
                        (id.clone(), if snap { geometry::snap(to) } else { to })
                    })
                    .collect();
                if let Gesture::Moving { snap: held, .. } = &mut self.gesture {
                    *held = snap;
                }
                self.doc.update(cx, |doc, cx| doc.preview_moves(&moves, cx));
            }
            Gesture::Connecting { from, replacing, .. } => {
                let target = self.drag_target(&from, world, replacing.as_ref(), cx);
                self.gesture = Gesture::Connecting { from, cursor: world, target, replacing };
                cx.notify();
            }
            Gesture::Marquee { from, base, .. } => {
                let rect = Rect::from_points(from, world);
                let mut next = base.clone();
                for (node, card) in &self.layout.cards {
                    if geometry::node_rect(node, card).intersects(&rect) {
                        next.nodes.insert(node.id.clone());
                    }
                }
                self.gesture = Gesture::Marquee { from, to: world, base };
                self.doc.update(cx, |doc, cx| doc.select(next, cx));
                cx.notify();
            }
        }
    }

    fn end_gesture(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let gesture = std::mem::replace(&mut self.gesture, Gesture::Idle);
        match gesture {
            Gesture::Pressed { node, additive: false, .. } => {
                // A click on one of several selected cards selects just it.
                self.doc.update(cx, |doc, cx| doc.select(Selection::node(node), cx));
            }
            Gesture::Moving { starts, .. } => {
                let moves: Vec<_> = {
                    let doc = self.doc.read(cx);
                    starts.iter().filter_map(|(id, from)| doc.node(id).map(|node| (id.clone(), *from, node.at))).collect()
                };
                self.doc.update(cx, |doc, cx| doc.commit_moves(moves, cx));
            }
            Gesture::Connecting { from, target, replacing, .. } => match target {
                Some(target) => match self.candidate(&from, &target, replacing.as_ref(), cx) {
                    Ok(wire) => self.doc.update(cx, |doc, cx| doc.connect(wire, replacing, cx)),
                    Err(why) => cx.emit(CanvasEvent::Notice(why.into())),
                },
                None => {
                    if let Some(lifted) = replacing {
                        // Let go on nothing: the lifted wire is removed.
                        self.doc.update(cx, |doc, cx| {
                            if let Some(edit) = super::edit::Edit::remove(
                                doc.flow(),
                                doc.scope(),
                                &BTreeSet::new(),
                                &BTreeSet::from([lifted]),
                            ) {
                                doc.apply(edit, cx);
                            }
                        });
                    } else if let Some((port, ..)) =
                        self.layout.port_at(self.world(position), geometry::PORT_HIT * 1.5 / self.view.zoom)
                    {
                        // Let go on a port that doesn't take it: say why.
                        let why = match self.candidate(&from, &port, None, cx) {
                            Err(why) => why,
                            Ok(_) => "That port is taken; remove its wire first.".to_owned(),
                        };
                        cx.emit(CanvasEvent::Notice(why.into()));
                    } else if self.layout.node_at(self.world(position)).is_some() {
                        cx.emit(CanvasEvent::Notice("Nothing on that node takes this wire.".into()));
                    } else {
                        let world = self.world(position);
                        cx.emit(CanvasEvent::QuickAdd { screen: position, world, from: Some(from.port) });
                    }
                }
            },
            _ => {}
        }
        cx.notify();
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.view_touched = true;
        let delta = event.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        self.transition = None;
        if event.modifiers.secondary(cx) {
            let anchor = self.local(event.position);
            self.view = self.view.zoom_about(viewport_math::wheel_scale(self.view.zoom, dy), anchor);
        } else {
            let (dx, dy) = if event.modifiers.shift && dx == 0. { (dy, 0.) } else { (dx, dy) };
            self.view.pan = [self.view.pan[0] + dx, self.view.pan[1] + dy];
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        if !matches!(self.gesture, Gesture::Idle) {
            // Cancel the drag: moved cards go back.
            if let Gesture::Moving { starts, .. } = &self.gesture {
                let starts = starts.clone();
                self.doc.update(cx, |doc, cx| doc.preview_moves(&starts, cx));
            }
            self.gesture = Gesture::Idle;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let handled = self.doc.update(cx, |doc, cx| {
            if doc.leave(cx) {
                true
            } else if !doc.selection().is_empty() {
                doc.select(Selection::default(), cx);
                true
            } else {
                false
            }
        });
        if handled {
            cx.stop_propagation();
        }
    }

    fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let moves: Vec<_> = {
            let doc = self.doc.read(cx);
            doc.selection()
                .nodes
                .iter()
                .filter_map(|id| doc.node(id).map(|node| (id.clone(), node.at, [node.at[0] + dx, node.at[1] + dy])))
                .collect()
        };
        if moves.is_empty() {
            return;
        }
        self.doc.update(cx, |doc, cx| {
            let preview: Vec<_> = moves.iter().map(|(id, _, to)| (id.clone(), *to)).collect();
            doc.preview_moves(&preview, cx);
            doc.commit_moves(moves, cx);
        });
    }

    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return };
        let at = self.pointer_world(window).unwrap_or_else(|| self.center_world());
        let pasted = self.doc.update(cx, |doc, cx| doc.paste(&text, geometry::snap(at), cx));
        if !pasted {
            cx.emit(CanvasEvent::Notice("The clipboard holds no flow nodes.".into()));
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) -> bool {
        match self.doc.read(cx).copy() {
            Some(json) => {
                cx.write_to_clipboard(ClipboardItem::new_string(json));
                true
            }
            None => false,
        }
    }

    fn quick_add_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let position = window.mouse_position();
        let (screen, world) = if self.bounds.get().contains(&position) {
            (position, self.world(position))
        } else {
            let world = self.center_world();
            (self.world_to_window(world), world)
        };
        cx.emit(CanvasEvent::QuickAdd { screen, world, from: None });
    }

    fn on_drop(&mut self, drag: &PaletteDrag, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let world = self.world(window.mouse_position());
        let at = geometry::snap([world[0] - geometry::NODE_W / 2., world[1] - geometry::HEADER_H / 2.]);
        let kind = drag.kind.clone();
        self.doc.update(cx, |doc, cx| doc.add_node(kind, at, Vec::new(), cx));
        self.focus_handle.focus(window, cx);
    }

    fn minimap_jump(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.view_touched = true;
        let Some(world) = self.layout.bounds() else { return };
        let bounds = self.bounds.get();
        let map = minimap_rect(bounds);
        let scale = minimap_scale(world);
        let local = [f32::from(position.x - map.origin.x) - 6., f32::from(position.y - map.origin.y) - 6.];
        let target = [world.x + local[0] / scale, world.y + local[1] / scale];
        let [w, h] = self.view_size();
        self.view.pan = [w / 2. - target[0] * self.view.zoom, h / 2. - target[1] * self.view.zoom];
        cx.notify();
    }
}

/// Whether runs-next wires lead from `start` to `goal` (so a wire back
/// from `goal` to `start` closes a loop).
fn reaches(graph: &dove_flow::model::Graph, start: &NodeId, goal: &NodeId) -> bool {
    let mut seen = BTreeSet::new();
    let mut stack = vec![start.clone()];
    while let Some(node) = stack.pop() {
        if &node == goal {
            return true;
        }
        if !seen.insert(node.clone()) {
            continue;
        }
        stack.extend(graph.wires.iter().filter(|wire| wire.kind == WireKind::RunsNext && wire.from.node == node).map(|wire| wire.to.node.clone()));
    }
    false
}

/// The extra card lines a run adds: progress and detail.
fn run_lines(run: &RunOverlay, path: &str) -> Vec<Line> {
    let Some(state) = run.nodes.get(path) else { return Vec::new() };
    let mut lines = Vec::new();
    if let Some((done, total)) = state.progress {
        lines.push(Line::Progress(done, total));
        let mut text = format!("{done} of {total} done");
        if let Some(spend) = state.spend {
            text.push_str(&format!(" · ${spend:.2}"));
        }
        lines.push(Line::Muted(text));
    } else if let Some(detail) = &state.detail {
        lines.push(Line::Muted(detail.clone()));
    }
    lines
}

fn minimap_rect(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let right = bounds.origin.x + bounds.size.width - px(OVERLAY_MARGIN);
    let bottom = bounds.origin.y + bounds.size.height - px(OVERLAY_MARGIN + LEGEND_H + 8.);
    Bounds::new(point(right - px(MINIMAP_W), bottom - px(MINIMAP_H)), size(px(MINIMAP_W), px(MINIMAP_H)))
}

fn minimap_scale(world: Rect) -> f32 {
    ((MINIMAP_W - 12.) / world.w.max(1.)).min((MINIMAP_H - 12.) / world.h.max(1.))
}

fn pill(icon: Option<IconName>, label: SharedString, color: Hsla, t: &Tokens) -> Div {
    let f = &t.flow;
    h_flex()
        .flex_none()
        .h(px(22.))
        .px(px(9.))
        .gap(px(5.))
        .rounded_full()
        .bg(f.pill_bg)
        .border_1()
        .border_color(f.pill_border)
        .text_size(px(12.))
        .text_color(color)
        .whitespace_nowrap()
        .children(icon.map(|icon| Icon::new(icon).size(px(13.)).text_color(color)))
        .child(label)
}

/// A zero-size anchor at canvas-local `at` whose child is centred on it.
fn centred_at(at: Pos, child: impl IntoElement) -> Div {
    div()
        .absolute()
        .left(px(at[0]))
        .top(px(at[1]))
        .size_0()
        .flex()
        .items_center()
        .justify_center()
        .child(child)
}

impl Render for FlowCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let f = t.flow.clone();
        self.layout = self.compute_layout(cx);
        let view = self.shown_view(window);
        let z = view.zoom;
        let doc = self.doc.read(cx);
        let selection = doc.selection().clone();
        let scope = doc.scope().to_vec();
        let fade = motion::duration(CARD_FADE, cx);

        // Cards.
        let cards: Vec<AnyElement> = self
            .layout
            .cards
            .iter()
            .map(|(node, card)| {
                let path = node_path(&scope, &node.id);
                let run = self.run.as_ref().and_then(|run| run.nodes.get(path.as_str()));
                let card_run = run.map(|run| CardRun {
                    state: Some(run.state.clone()),
                    copies_running: (run.copies.len() as u32).max(run.progress.map_or(0, |(_, total)| total)),
                });
                let errors = doc.node_problems(&node.id).iter().filter(|problem| problem.severity == dove_flow::Severity::Error).count();
                node_card::render(
                    CardView {
                        node,
                        card,
                        screen: view.to_screen(node.at),
                        zoom: z,
                        selected: selection.nodes.contains(&node.id),
                        errors,
                        run: card_run.as_ref(),
                        fresh: self.fresh.get(&node.id).map(|generation| (*generation, fade)),
                    },
                    &t,
                )
            })
            .collect();

        // Wires and ports, for the paint closures.
        let wire_problems: BTreeSet<WireId> =
            self.layout.wires.iter().filter(|(wire, _)| !doc.wire_problems(&wire.id).is_empty()).map(|(wire, _)| wire.id.clone()).collect();
        let connecting = match &self.gesture {
            Gesture::Connecting { from, cursor, target, replacing } => Some((from.clone(), *cursor, target.clone(), replacing.clone())),
            _ => None,
        };
        // In a run, a wire into a node that hasn't started is a grey dashed
        // pending path (flock-flow-swarms-live.png).
        let pending = |to: &NodeId| {
            self.run.as_ref().is_some_and(|run| {
                matches!(
                    run.nodes.get(node_path(&scope, to).as_str()).map(|state| &state.state),
                    None | Some(NodeState::Idle | NodeState::Queued)
                )
            })
        };
        let wires: Vec<WireShape> = self
            .layout
            .wires
            .iter()
            .map(|(wire, path)| {
                let pending = wire.kind != WireKind::CanTalk && pending(&wire.to.node);
                WireShape {
                    path: path.clone(),
                    ty: geometry::wire_port_type(wire.kind),
                    dashed: wire.kind == WireKind::CanTalk || pending,
                    dotted: wire.retry.is_some(),
                    selected: selection.wires.contains(&wire.id),
                    problem: wire_problems.contains(&wire.id),
                    faded: connecting.is_some(),
                    pending,
                }
            })
            .collect();
        let mut port_shapes: Vec<PortShape> = Vec::new();
        for (node, card) in &self.layout.cards {
            for slot in &card.ports {
                let port_ref = PortRef { node: node.id.clone(), port: slot.port.id.clone() };
                let (lit, dimmed) = match &connecting {
                    Some((from, _, target, replacing)) => {
                        let is_from = from.port == port_ref;
                        let ok = !is_from && self.candidate(from, &port_ref, replacing.as_ref(), cx).is_ok();
                        (target.as_ref() == Some(&port_ref) || is_from, !ok && !is_from)
                    }
                    None => (self.hover_port.as_ref() == Some(&port_ref), false),
                };
                let mut anchors = vec![[node.at[0] + slot.at[0], node.at[1] + slot.at[1]]];
                if slot.side == geometry::Side::Talk {
                    anchors.push([node.at[0] + slot.at[0], node.at[1] + card.size[1]]);
                    // A wired diamond shows only where its wires meet the card.
                    let ends: Vec<Pos> = self
                        .layout
                        .wires
                        .iter()
                        .filter_map(|(wire, path)| {
                            let first = path.segments.first()?[0];
                            let last = path.segments.last()?[3];
                            if wire.from == port_ref {
                                Some(first)
                            } else if wire.to == port_ref {
                                Some(last)
                            } else {
                                None
                            }
                        })
                        .collect();
                    if !ends.is_empty() && connecting.is_none() {
                        anchors.retain(|at| ends.iter().any(|end| (end[1] - at[1]).abs() < 0.5));
                    }
                }
                for at in anchors {
                    port_shapes.push(PortShape { at, ty: slot.port.ty, dir: slot.port.dir, lit, dimmed });
                }
            }
        }
        let ghost = connecting.as_ref().and_then(|(from, cursor, target, _)| {
            let fixed = self.layout.anchor(&from.port, Some(*cursor))?;
            let loose = target.as_ref().and_then(|target| self.layout.anchor(target, Some(fixed))).unwrap_or(*cursor);
            let path = match (from.ty, from.dir) {
                (PortType::Talk, _) => geometry::wire_path(WireKind::CanTalk, fixed, loose, None),
                (_, PortDir::In) => geometry::wire_path(WireKind::Results, loose, fixed, None),
                _ => geometry::wire_path(WireKind::Results, fixed, loose, None),
            };
            Some((path, from.ty))
        });
        let marquee = match &self.gesture {
            Gesture::Marquee { from, to, .. } => Some(Rect::from_points(*from, *to)),
            _ => None,
        };

        // The live view's moving dots: on wires into running nodes, only
        // while the window is active (frames stop when it isn't).
        let running: BTreeSet<NodeId> = self
            .run
            .as_ref()
            .map(|run| {
                self.layout
                    .cards
                    .iter()
                    .filter(|(node, _)| {
                        run.nodes.get(node_path(&scope, &node.id).as_str()).is_some_and(|state| state.state == NodeState::Running)
                    })
                    .map(|(node, _)| node.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let animate = !running.is_empty() && window.is_window_active() && !motion::duration(Duration::from_millis(1), cx).is_zero();
        let dots: Vec<(WirePath, PortType)> = if animate {
            self.layout
                .wires
                .iter()
                .filter(|(wire, _)| matches!(wire.kind, WireKind::RunsNext | WireKind::HandsWorkTo) && running.contains(&wire.to.node))
                .map(|(wire, path)| (path.clone(), geometry::wire_port_type(wire.kind)))
                .collect()
        } else {
            Vec::new()
        };
        if animate {
            window.request_animation_frame();
        }

        // Labels: can talk, retries, live pulses; the crossing-talk stubs inside a swarm.
        let mut labels: Vec<AnyElement> = Vec::new();
        let label_zoom = z >= geometry::LOD_HEADER;
        let run_pulses: HashMap<String, &WirePulse> = self
            .run
            .as_ref()
            .map(|run| {
                run.pulses
                    .iter()
                    .filter(|pulse| pulse.since.elapsed() < PULSE_LIFE)
                    .map(|pulse| (pulse.wire.to_string(), pulse))
                    .collect()
            })
            .unwrap_or_default();
        for (wire, path) in &self.layout.wires {
            let at = view.to_screen(path.label_at);
            let key = node_path(&scope, &NodeId::new(wire.id.as_str()));
            if let Some(pulse) = run_pulses.get(&key) {
                let (icon, color) = match pulse.pulse {
                    Pulse::Message => (IconName::MessageSquare, f.talk),
                    Pulse::Result => (IconName::Circle, f.data),
                    Pulse::Token => (IconName::ArrowRight, f.exec),
                };
                labels.push(centred_at(at, pill(Some(icon), pulse.label.clone().into(), color, &t)).into_any_element());
                continue;
            }
            if !label_zoom {
                continue;
            }
            if let Some(retry) = wire.retry {
                labels.push(
                    centred_at(at, pill(Some(IconName::Repeat), format!("retry · up to {retry}").into(), t.text_secondary, &t))
                        .into_any_element(),
                );
            } else if wire.kind == WireKind::CanTalk {
                labels.push(centred_at(at, pill(Some(IconName::MessageSquare), "can talk".into(), f.talk, &t)).into_any_element());
            }
        }
        if let Some((outer_scope, swarm_node)) = scope.split_last().map(|(last, rest)| (rest.to_vec(), last.clone())) {
            let flow = doc.flow();
            if let (Some(outer), Some(lead)) = (
                super::edit::graph(flow, &outer_scope),
                doc.flow().swarms.get(&doc.scope_swarm().unwrap_or_default()).and_then(geometry::swarm_lead),
            ) {
                let others: Vec<String> = outer
                    .wires
                    .iter()
                    .filter(|wire| wire.kind == WireKind::CanTalk && (wire.from.node == swarm_node || wire.to.node == swarm_node))
                    .filter_map(|wire| {
                        let other = if wire.from.node == swarm_node { &wire.to.node } else { &wire.from.node };
                        outer.node(other).map(|node| super::edit::node_name(flow, node))
                    })
                    .collect();
                if let (Some(rect), false) = (self.layout.rect(&lead.id), others.is_empty()) {
                    let at = view.to_screen([rect.center()[0], rect.y - 18.]);
                    labels.push(
                        centred_at(at, pill(Some(IconName::MessageSquare), format!("talks to {}", others.join(", ")).into(), f.talk, &t))
                            .into_any_element(),
                    );
                }
            }
        }

        let bounds_cell = self.bounds.clone();
        if !self.view_touched && self.layout.stable_bounds != self.fitted_world {
            self.fit_pending = true;
        }
        let fit_pending = self.fit_pending;
        let weak = cx.weak_entity();
        let grid_f = f.clone();
        let wires_f = f.clone();
        let danger = t.danger;
        let dragging = !matches!(self.gesture, Gesture::Idle);
        let started = Instant::now();
        let base = canvas(
            {
                let weak = weak.clone();
                move |bounds, _, cx| {
                    let resized = bounds_cell.get().size != bounds.size;
                    bounds_cell.set(bounds);
                    if (resized || fit_pending) && f32::from(bounds.size.width) > 1. {
                        let _ = weak.update(cx, |this, cx| {
                            // Until the user pans or zooms, the view keeps the
                            // whole graph in sight as the panel or the cards change size.
                            if this.view_touched {
                                return;
                            }
                            this.fit_pending = false;
                            if let Some(world) = this.layout.stable_bounds {
                                this.fitted_world = Some(world);
                                let fitted = Viewport::fit(world, this.view_size());
                                if fitted != this.view {
                                    this.view = fitted;
                                    cx.notify();
                                }
                            }
                        });
                    }
                }
            },
            move |bounds, _, window, _| {
                window.paint_quad(fill(bounds, grid_f.canvas_bg));
                paint::paint_grid(bounds, &view, &grid_f, window);
                for wire in &wires {
                    paint::paint_wire(wire, bounds.origin, &view, &wires_f, danger, window);
                }
                // Moving dots on wires into running nodes.
                let phase = (started.elapsed().as_secs_f32() * 0.6).fract();
                for (path, ty) in &dots {
                    let color = paint::wire_color(*ty, &wires_f);
                    let samples = geometry::sample(path);
                    let count = (samples.len() / 12).max(2);
                    for k in 0..count {
                        let t = ((k as f32 + phase) / count as f32).fract();
                        let at = samples[((samples.len() - 1) as f32 * t) as usize];
                        let s = view.to_screen(at);
                        let r = (2.5 * view.zoom).max(1.5);
                        let c = point(bounds.origin.x + px(s[0]), bounds.origin.y + px(s[1]));
                        window.paint_quad(fill(Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r))), color).corner_radii(px(r)));
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        let top_f = f.clone();
        let top = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for port in &port_shapes {
                    paint::paint_port(port, bounds.origin, &view, &top_f, window);
                }
                if let Some((path, ty)) = &ghost {
                    paint::paint_ghost(path, *ty, bounds.origin, &view, &top_f, window);
                }
                if let Some(rect) = marquee {
                    paint::paint_marquee(rect, bounds.origin, &view, &top_f, window);
                }
            },
        )
        .absolute()
        .inset_0();

        // Drags keep going outside the canvas: window-level listeners while one runs.
        let drag_listeners = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let moves = weak.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = moves.update(cx, |this, cx| {
                            if event.pressed_button.is_none() {
                                this.end_gesture(event.position, cx);
                            } else {
                                this.drag_to(event.position, event.modifiers, cx);
                            }
                        });
                    }
                });
                let ups = weak.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        let _ = ups.update(cx, |this, cx| this.end_gesture(event.position, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();

        let cursor = match &self.gesture {
            Gesture::Panning { .. } => CursorStyle::ClosedHand,
            Gesture::Moving { .. } => CursorStyle::ClosedHand,
            Gesture::Connecting { .. } => CursorStyle::Crosshair,
            _ if self.hover_port.is_some() && self.editable => CursorStyle::Crosshair,
            _ if self.hover_node.is_some() && self.editable => CursorStyle::PointingHand,
            _ => CursorStyle::Arrow,
        };

        let minimap = self.minimap.then(|| self.render_minimap(view, &t, cx));
        div()
            .id("flow-canvas")
            // Leaving the canvas hides the ports a hover revealed.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && (this.hover_node.is_some() || this.hover_port.is_some()) {
                    this.hover_node = None;
                    this.hover_port = None;
                    cx.notify();
                }
            }))
            .key_context(FLOW_CANVAS_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(f.canvas_bg)
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.transition = None;
                    this.gesture = Gesture::Panning { from: event.position, pan0: this.view.pan };
                    this.view_touched = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_drop(cx.listener(Self::on_drop))
            .on_action(cx.listener(|this, _: &FlowUndo, _, cx| this.doc.update(cx, |doc, cx| doc.undo(cx))))
            .on_action(cx.listener(|this, _: &FlowRedo, _, cx| this.doc.update(cx, |doc, cx| doc.redo(cx))))
            .on_action(cx.listener(|this, _: &FlowDelete, _, cx| {
                if this.editable {
                    this.doc.update(cx, |doc, cx| doc.delete_selection(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FlowDuplicate, _, cx| {
                if this.editable {
                    this.doc.update(cx, |doc, cx| doc.duplicate(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FlowCopy, _, cx| {
                this.copy(cx);
            }))
            .on_action(cx.listener(|this, _: &FlowCut, _, cx| {
                if this.editable && this.copy(cx) {
                    this.doc.update(cx, |doc, cx| doc.delete_selection(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &FlowPaste, window, cx| {
                if this.editable {
                    this.paste(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FlowSelectAll, _, cx| this.doc.update(cx, |doc, cx| doc.select_all(cx))))
            .on_action(cx.listener(|this, _: &FlowMakeSwarm, _, cx| {
                if !this.editable {
                    return;
                }
                if let Err(why) = this.doc.update(cx, |doc, cx| doc.make_swarm(cx)) {
                    cx.emit(CanvasEvent::Notice(why.into()));
                }
            }))
            .on_action(cx.listener(|this, _: &FlowUngroup, _, cx| {
                if !this.editable {
                    return;
                }
                if let Err(why) = this.doc.update(cx, |doc, cx| doc.ungroup(cx)) {
                    cx.emit(CanvasEvent::Notice(why.into()));
                }
            }))
            .on_action(cx.listener(|this, _: &FlowEnterSwarm, _, cx| {
                let Some(node) = this.doc.read(cx).selection().single_node().cloned() else { return };
                this.doc.update(cx, |doc, cx| doc.enter(&node, cx));
            }))
            .on_action(cx.listener(|this, _: &FlowQuickAdd, window, cx| {
                if this.editable {
                    this.quick_add_here(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FlowNudgeLeft, _, cx| this.nudge(-NUDGE, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeRight, _, cx| this.nudge(NUDGE, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeUp, _, cx| this.nudge(0., -NUDGE, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeDown, _, cx| this.nudge(0., NUDGE, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeLeftFar, _, cx| this.nudge(-NUDGE_FAR, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeRightFar, _, cx| this.nudge(NUDGE_FAR, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeUpFar, _, cx| this.nudge(0., -NUDGE_FAR, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeDownFar, _, cx| this.nudge(0., NUDGE_FAR, cx)))
            .on_action(cx.listener(|this, _: &FlowFit, _, cx| this.fit(cx)))
            .on_action(cx.listener(|this, _: &FlowZoomIn, _, cx| this.zoom_step(true, cx)))
            .on_action(cx.listener(|this, _: &FlowZoomOut, _, cx| this.zoom_step(false, cx)))
            .on_action(cx.listener(|this, _: &FlowFrameSelection, _, cx| this.frame_selection(cx)))
            .child(base)
            .children(cards)
            .child(top)
            .children(labels)
            .child(drag_listeners)
            .child(self.render_legend(&t))
            .children(minimap)
            .child(self.render_zoom(z, &t, cx))
    }
}

impl FlowCanvas {
    fn render_legend(&self, t: &Tokens) -> impl IntoElement {
        let f = &t.flow;
        let sample = |color: Hsla, dashed: bool| -> AnyElement {
            if dashed {
                h_flex()
                    .w(px(22.))
                    .gap(px(3.))
                    .children((0..3).map(|_| div().w(px(5.)).h(px(2.)).rounded_full().bg(color)))
                    .into_any_element()
            } else {
                div().w(px(22.)).h(px(2.)).rounded_full().bg(color).into_any_element()
            }
        };
        let entry = |color: Hsla, dashed: bool, label: &'static str| {
            h_flex().gap(px(7.)).child(sample(color, dashed)).child(div().text_color(t.text_secondary).child(label))
        };
        h_flex()
            .id("flow-legend")
            .absolute()
            .left(px(OVERLAY_MARGIN + 4.))
            .bottom(px(OVERLAY_MARGIN))
            .h(px(LEGEND_H - 8.))
            .px(px(12.))
            .gap(px(20.))
            .rounded(px(8.))
            .bg(f.chrome_bg.opacity(0.92))
            .border_1()
            .border_color(t.border_strong)
            .text_size(px(12.))
            .occlude()
            .child(entry(f.exec, false, "runs next"))
            .child(entry(f.delegate, false, "hands work to"))
            .child(entry(f.data, false, "results"))
            .child(entry(f.talk, true, "can talk"))
    }

    fn render_zoom(&self, zoom: f32, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &t.flow;
        let hover = t.hover_bg;
        let button = |id: &'static str, icon: IconName| {
            div()
                .id(id)
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary))
        };
        h_flex()
            .id("flow-zoom")
            .absolute()
            .right(px(OVERLAY_MARGIN + 4.))
            .bottom(px(OVERLAY_MARGIN))
            .h(px(LEGEND_H - 8.))
            .px(px(4.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(f.chrome_bg.opacity(0.92))
            .border_1()
            .border_color(t.border_strong)
            .occlude()
            .child(
                button("flow-zoom-map", IconName::Map)
                    .when(self.minimap, |b| b.bg(t.hover_bg))
                    .tooltip(|window, cx| Tooltip::new("Minimap").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.minimap = !this.minimap;
                        cx.notify();
                    })),
            )
            .child(div().w(px(1.)).h(px(14.)).bg(t.border))
            .child(
                button("flow-zoom-out", IconName::Minus)
                    .tooltip(|window, cx| Tooltip::new("Zoom out").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_step(false, cx))),
            )
            .child(
                div()
                    .id("flow-zoom-reset")
                    .w(px(48.))
                    .text_center()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Zoom to 100% · Ctrl+0 fits").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_to(1., cx)))
                    .child(format!("{}%", (zoom * 100.).round())),
            )
            .child(
                button("flow-zoom-in", IconName::Plus)
                    .tooltip(|window, cx| Tooltip::new("Zoom in").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_step(true, cx))),
            )
    }

    fn render_minimap(&self, view: Viewport, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let f = t.flow.clone();
        let Some(world) = self.layout.bounds() else { return div().into_any_element() };
        let scale = minimap_scale(world);
        let rects: Vec<(Rect, Hsla)> = self
            .layout
            .cards
            .iter()
            .map(|(node, card)| {
                let (head, _) = node_card::group_colors(geometry::group(&node.kind), t);
                (geometry::node_rect(node, card), head)
            })
            .collect();
        let visible = view.visible(self.view_size());
        let selection = f.selection;
        div()
            .id("flow-minimap")
            .absolute()
            .right(px(OVERLAY_MARGIN + 4.))
            .bottom(px(OVERLAY_MARGIN + LEGEND_H + 8.))
            .w(px(MINIMAP_W))
            .h(px(MINIMAP_H))
            .rounded(px(8.))
            .bg(f.chrome_bg.opacity(0.92))
            .border_1()
            .border_color(t.border_strong)
            .overflow_hidden()
            .occlude()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.gesture = Gesture::Minimap;
                    this.minimap_jump(event.position, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if matches!(this.gesture, Gesture::Minimap) && event.pressed_button == Some(MouseButton::Left) {
                    this.minimap_jump(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.gesture = Gesture::Idle;
                    cx.notify();
                }),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let map = |p: Pos| {
                            point(bounds.origin.x + px(6. + (p[0] - world.x) * scale), bounds.origin.y + px(6. + (p[1] - world.y) * scale))
                        };
                        for (rect, color) in &rects {
                            let b = Bounds::from_corners(map([rect.x, rect.y]), map([rect.right(), rect.bottom()]));
                            window.paint_quad(fill(b, *color).corner_radii(px(2.)));
                        }
                        let a = map([visible.x, visible.y]);
                        let b = map([visible.right(), visible.bottom()]);
                        let shown = Bounds::from_corners(a, b).intersect(&bounds);
                        window.paint_quad(quad(shown, px(2.), selection.opacity(0.08), px(1.), selection, BorderStyle::Solid));
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}
