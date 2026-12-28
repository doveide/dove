//! The flow canvas (135464): the grid and wires in one `canvas()` paint,
//! comment boxes and node cards as absolutely positioned elements over it,
//! the pins and the drag's ghost wire painted over those, then the wire
//! label pills, the pin and refusal tips, the legend, the zoom control and,
//! inside a team, the "Inside Research team · Esc to go back" banner. The
//! same canvas runs the editor (gestures edit the [`FlowDoc`]) and the run
//! views (read-only, with a [`RunOverlay`] of node states and wire labels).
//!
//! Hit testing is geometric, from the layout drawn last frame: pins, reroute
//! dots, cards, comment heads, wires, the background.
//!
//! Gestures (139811): drag a card to move it (and the rest of the
//! selection; snaps to 8px, Alt doesn't); drag from a pin to see what fits
//! (inputs that take it light up; one that doesn't turns the wire red and
//! says why; let go on nothing for a search of what can take it); drag from
//! a plugged input to lift its wire; drag from "can ask" onto an agent to
//! let it ask that one; drag the background for a marquee (Shift adds);
//! middle-drag, Space and a drag, or the wheel to pan, Ctrl+wheel to zoom
//! about the pointer (a hint says so until it's closed or used);
//! double-click a wire for a reroute dot (drag it to bend the wire,
//! double-click it to take it out); drag a comment's title to move it with
//! the nodes inside, its corner to size it; right-click for the menus.
//! Keys: Tab moves through the selected node's pins, C connects from the
//! one in focus (else adds a comment around the selection), Enter opens
//! the details or a team, arrows move the node, Delete deletes.

use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::NodeState;
use dove_flow::{
    model::{Ask, Comment, Node, NodeId, NodeKind, PinType, PortId, PortRef, Wire, WireId, WireKind},
    ports::{self, PortDir, PortType},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    doc::{DocEvent, FlowDoc, SaveState, Selection},
    geometry::{self, Card, CardCx, Pin, Pos, Rect, Side, Viewport, WireLook, WirePath},
    node_card::{self, CardRun, CardView, OffAction},
    paint::{self, PortShape, WireShape},
    palette::PaletteDrag,
};
use crate::{
    actions::{
        FLOW_CANVAS_CONTEXT, FlowCopy, FlowCut, FlowDelete, FlowDuplicate, FlowEnterSwarm, FlowFit, FlowFrameSelection, FlowMakeSwarm,
        FlowNextPin, FlowNudgeDown, FlowNudgeDownFar, FlowNudgeLeft, FlowNudgeLeftFar, FlowNudgeRight, FlowNudgeRightFar, FlowNudgeUp,
        FlowNudgeUpFar, FlowPaste, FlowPrevPin, FlowQuickAdd, FlowRedo, FlowSave, FlowSelectAll, FlowTidy, FlowUndo, FlowUngroup,
        FlowZoomIn, FlowZoomOut,
    },
    kit::Control as _,
    motion,
    settings::state,
    theme::{Tokens, tokens, with_alpha},
    viewport_math,
};

/// A press moves this many px before it becomes a drag.
const DRAG_SLOP: f32 = 3.;
/// Arrows nudge the selection by this; with Shift, the far one.
const NUDGE: f32 = 8.;
const NUDGE_FAR: f32 = 32.;
/// Entering or leaving a team zooms over this long (none with reduced motion).
const SWARM_ZOOM: Duration = Duration::from_millis(220);
const CARD_FADE: Duration = Duration::from_millis(120);
/// A run's wire pulses stay this long.
const PULSE_LIFE: Duration = Duration::from_secs(4);
const OVERLAY_MARGIN: f32 = 14.;
/// The "Inside Research team" banner's height.
const TEAM_BANNER_H: f32 = 29.;
/// A comment box's title bar and its size handle.
const COMMENT_HEAD: f32 = 30.;
const COMMENT_HANDLE: f32 = 14.;

// The run views' overlay.

/// What a run shows on the canvas.
#[derive(Clone, Debug, Default)]
pub struct RunOverlay {
    /// By node path: `n4`, or `n9/n2` inside a team.
    pub nodes: HashMap<Arc<str>, NodeRun>,
    pub pulses: Vec<WirePulse>,
    /// Wires lit with a pill (`212 lines`, `asked 2 times`), drawn as long
    /// as they are set (no fading).
    pub lit: Vec<(Arc<str>, String)>,
    /// A replay at a loop: the wire that went back, lit red with its reason.
    pub back: Option<(Arc<str>, String)>,
}

#[derive(Clone, Debug)]
pub struct NodeRun {
    pub state: NodeState,
    /// "1 of 2 arrived", "round 2 of 5".
    pub detail: Option<String>,
    /// The node's copies: their agent names and states.
    pub copies: Vec<(Arc<str>, NodeState)>,
    /// A team's progress: copies done of started.
    pub progress: Option<(u32, u32)>,
    /// The node's spend so far.
    pub spend: Option<f64>,
    /// Live activity shown inside the card while running/waiting/failed
    /// ("Editing skate.js", "Thinking…", "Needs approval").
    pub activity: Option<String>,
    /// Compact timing/cost metrics on the right of the card's status strip
    /// ("18s · $0.02").
    pub metrics: Option<String>,
    /// A replay: not reached yet at this moment (drawn faded).
    pub dim: bool,
    /// It stopped and can be fixed ("Paused: Anthropic key not valid"):
    /// drawn red with this line and a Fix button (`CanvasEvent::Fix`).
    pub fix: Option<String>,
}

impl Default for NodeRun {
    fn default() -> Self {
        Self {
            state: NodeState::Idle,
            detail: None,
            copies: Vec::new(),
            progress: None,
            spend: None,
            activity: None,
            metrics: None,
            dim: false,
            fix: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct WirePulse {
    /// Scope path + wire id: `w5`, or `n3/v4` inside a team.
    pub wire: Arc<str>,
    pub label: String,
    pub since: Instant,
}

#[derive(Clone, Debug)]
pub enum CanvasEvent {
    /// Let go on nothing while dragging from a pin (`from`), Space, or the
    /// canvas menu's search: "Add a node" at `world`, shown at `screen`.
    /// `connect`: C on a focused pin ("Connect pseudocode to…").
    QuickAdd { screen: Point<Pixels>, world: Pos, from: Option<PortRef>, connect: bool },
    /// Something the user tried was refused.
    Notice(SharedString),
    /// The live view: an agent copy double-clicked (open its own chat).
    OpenCopy { agent: Arc<str> },
    /// The Fix button of a node with `NodeRun::fix` (its path).
    Fix(Arc<str>),
    /// Run view: a node clicked (its path), at `screen` (window px).
    RunNode { node: Arc<str>, screen: Point<Pixels> },
    /// Run view: a wire clicked (scope path + wire id), at `screen`.
    RunWire { wire: Arc<str>, screen: Point<Pixels> },
    /// Right-click: on `node` (selected first), else on the canvas at `world`.
    Menu { screen: Point<Pixels>, world: Pos, node: Option<NodeId> },
    /// A loop's wire or a "can ask" wire clicked: its popover.
    Wire { wire: WireId, screen: Point<Pixels> },
    /// A node's model select clicked (the picker opens at the select).
    Model { node: NodeId },
    /// A node's problem Fix clicked.
    Problem { node: NodeId, screen: Point<Pixels> },
    /// Enter or a double-click on a node that isn't a team: its details.
    Details { node: NodeId },
    /// A comment's title double-clicked: rename it.
    Comment { id: String, screen: Point<Pixels> },
    /// A turned-off node's Install: set its MCP server up.
    InstallServer,
    /// Save the flow now (the action pill's Save or Ctrl+S).
    Save,
    /// User manually panned or zoomed the canvas (live view disables Follow).
    UserPanned,
}

/// A pin under the pointer.
#[derive(Clone, Debug, PartialEq)]
struct Hit {
    port: PortRef,
    dir: PortDir,
    ty: PortType,
    side: Side,
    /// A data input's row for this wire.
    wire: Option<WireId>,
    pin: Pin,
    label: String,
    at: Pos,
}

/// The end of a drag from a pin that stays put.
#[derive(Clone, Debug, PartialEq)]
struct DragEnd {
    hit: Hit,
}

/// Where a drag from a pin would go: a pin that fits, or one that doesn't
/// (and why: the two lines of the tip).
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Fits(Hit),
    Refused(Hit, [String; 2]),
    /// An agent's card, for a "can ask" drag.
    Card(NodeId),
}

#[derive(Clone, Debug)]
enum Gesture {
    Idle,
    Panning {
        from: Point<Pixels>,
        pan0: Pos,
        /// Started by the left button with Space held: over once either is let go.
        space: bool,
    },
    /// Pressed on a card; becomes a move past the slop.
    Pressed {
        node: NodeId,
        from: Point<Pixels>,
        additive: bool,
    },
    Moving {
        from: Pos,
        starts: Vec<(NodeId, Pos)>,
        snap: bool,
    },
    Connecting {
        from: DragEnd,
        cursor: Pos,
        target: Option<Target>,
        replacing: Option<WireId>,
    },
    Marquee {
        from: Pos,
        to: Pos,
        base: Selection,
    },
    /// A reroute dot: the wire as it was, which dot.
    Dot {
        before: Wire,
        index: usize,
    },
    /// A comment's title (moving it and the nodes inside) or its corner.
    CommentMove {
        before: Vec<Comment>,
        id: String,
        from: Pos,
        start: Rect,
        nodes: Vec<(NodeId, Pos)>,
    },
    CommentSize {
        before: Vec<Comment>,
        id: String,
        from: Pos,
        start: Rect,
    },
    /// Pressed in the run view: a click once let go without moving.
    RunPress {
        from: Point<Pixels>,
        pan0: Pos,
    },
}

/// Space held on the canvas: a drag with the left button pans.
#[derive(Clone, Copy, Debug, Default)]
struct SpaceHeld {
    /// Space is bound to "Add a node", which opens once Space is let go.
    quick_add: bool,
    /// The canvas was scrolled or a pan started meanwhile: letting go of
    /// Space adds nothing.
    panned: bool,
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
    /// The graph's bounds with nothing revealed: what the auto-fit frames.
    stable_bounds: Option<Rect>,
}

impl Layout {
    fn card(&self, id: &NodeId) -> Option<&(Node, Card)> {
        self.cards.iter().find(|(node, _)| &node.id == id)
    }

    fn rect(&self, id: &NodeId) -> Option<Rect> {
        self.card(id).map(|(node, card)| geometry::node_rect(node, card))
    }

    fn anchor(&self, end: &PortRef, wire: Option<&Wire>) -> Option<Pos> {
        let (node, card) = self.card(&end.node)?;
        card.anchor(node.at, &end.port, wire)
    }

    /// The topmost card under `world`.
    fn node_at(&self, world: Pos) -> Option<&Node> {
        self.cards.iter().rev().find(|(node, card)| geometry::node_rect(node, card).contains(world)).map(|(node, _)| node)
    }

    /// The pin under `world`, within `reach` world units.
    fn pin_at(&self, world: Pos, reach: f32) -> Option<Hit> {
        self.pin_at_matching(world, reach, |_| true)
    }

    /// The pin under `world` matching `pred`, within `reach` world units.
    fn pin_at_matching(&self, world: Pos, reach: f32, mut pred: impl FnMut(&geometry::PortSlot) -> bool) -> Option<Hit> {
        let mut best: Option<(f32, Hit)> = None;
        for (node, card) in self.cards.iter().rev() {
            for slot in &card.ports {
                if !pred(slot) {
                    continue;
                }
                let at = [node.at[0] + slot.at[0], node.at[1] + slot.at[1]];
                let d = ((at[0] - world[0]).powi(2) + (at[1] - world[1]).powi(2)).sqrt();
                let reach = if matches!(slot.side, Side::Helper | Side::Talk) { reach * 1.6 } else { reach };
                if d <= reach && best.as_ref().is_none_or(|(best, _)| d < *best) {
                    let hit = Hit {
                        port: slot.port_ref(&node.id),
                        dir: slot.port.dir,
                        ty: slot.port.ty,
                        side: slot.side,
                        wire: slot.wire.clone(),
                        pin: slot.pin,
                        label: slot.label.clone(),
                        at,
                    };
                    best = Some((d, hit));
                }
            }
        }
        best.map(|(_, hit)| hit)
    }

    /// Every input pin of every card (for a drag's targets).
    fn inputs(&self) -> Vec<Hit> {
        let mut out = Vec::new();
        for (node, card) in &self.cards {
            for slot in card.ports.iter().filter(|slot| slot.side == Side::Left) {
                out.push(Hit {
                    port: slot.port_ref(&node.id),
                    dir: slot.port.dir,
                    ty: slot.port.ty,
                    side: slot.side,
                    wire: slot.wire.clone(),
                    pin: slot.pin,
                    label: slot.label.clone(),
                    at: [node.at[0] + slot.at[0], node.at[1] + slot.at[1]],
                });
            }
        }
        out
    }

    /// A reroute dot under `world`: its wire and index.
    fn dot_at(&self, world: Pos, reach: f32) -> Option<(Wire, usize)> {
        self.wires.iter().find_map(|(wire, _)| {
            wire.via
                .iter()
                .position(|dot| ((dot[0] - world[0]).powi(2) + (dot[1] - world[1]).powi(2)).sqrt() <= reach)
                .map(|index| (wire.clone(), index))
        })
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
        self.cards.iter().map(|(node, card)| geometry::node_rect(node, card)).reduce(|a, b| a.union(&b))
    }
}

fn comment_rect(comment: &Comment) -> Rect {
    Rect { x: comment.at[0], y: comment.at[1], w: comment.size[0], h: comment.size[1] }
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
    /// The user moved the view (pan, zoom, a team entered): stop auto-fitting.
    view_touched: bool,
    fitted_world: Option<Rect>,
    gesture: Gesture,
    space: Option<SpaceHeld>,
    hover_node: Option<NodeId>,
    hover_pin: Option<Hit>,
    hover_dot: bool,
    /// The pin a drag let go of on nothing, and where, while the search of
    /// what takes it is open: a dashed wire runs from it to there.
    pending: Option<(PortRef, Pos)>,
    /// The pin Tab moved to on the selected node.
    focus_pin: Option<usize>,
    layout: Layout,
    /// Nodes added since the canvas opened fade in; the generation keys it.
    known: BTreeSet<NodeId>,
    fresh: HashMap<NodeId, u64>,
    generation: u64,
    run: Option<RunOverlay>,
    /// What a wire carried on the last try (`212 lines, about 2K tokens`), for a pin's tip.
    carried: HashMap<WireId, String>,
    /// A run replays over the canvas: the legend and zoom make room for its play bar.
    replaying: bool,
    pulse_timer: Option<Task<()>>,
    /// Nodes whose Install was clicked: on again once their server is there.
    installing: BTreeSet<NodeId>,
    _subscriptions: Vec<Subscription>,
    /// What lets go of a held Space with the focus or the window (from the
    /// first render, which has the window).
    _window_subscriptions: Vec<Subscription>,
}

impl EventEmitter<CanvasEvent> for FlowCanvas {}

impl Focusable for FlowCanvas {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// A node's path in run events: the scope's team nodes, then its id.
pub fn node_path(scope: &[NodeId], node: &NodeId) -> String {
    let mut path = String::new();
    for step in scope {
        path.push_str(step.as_str());
        path.push('/');
    }
    path.push_str(node.as_str());
    path
}

/// The live status strip a run adds to a node card: `(left_text, right_metrics, tone)`.
fn run_status_strip(run: Option<&RunOverlay>, path: &str, is_trigger: bool) -> Option<(String, Option<String>, geometry::LiveTone)> {
    if is_trigger {
        return None;
    }
    let node = run?.nodes.get(path)?;
    if node.dim || matches!(node.state, NodeState::Idle | NodeState::Queued | NodeState::Skipped) {
        return None;
    }
    let tone = match &node.state {
        NodeState::Running => geometry::LiveTone::Running,
        NodeState::Done => geometry::LiveTone::Done,
        NodeState::NeedsYou | NodeState::Waiting => geometry::LiveTone::NeedsYou,
        NodeState::Failed(_) => geometry::LiveTone::Failed,
        NodeState::Idle | NodeState::Queued | NodeState::Skipped => geometry::LiveTone::Muted,
    };
    let progress_line = node.progress.map(|(done, total)| format!("{done} of {total} done"));
    let left = node.activity.clone().or(progress_line).or_else(|| node.detail.clone()).or_else(|| match &node.state {
        NodeState::Failed(why) if !why.is_empty() => Some(why.to_string()),
        NodeState::Done if node.metrics.is_some() => Some("Done".to_owned()),
        NodeState::NeedsYou => Some("Needs you".to_owned()),
        NodeState::Waiting => Some("Waiting for inputs".to_owned()),
        _ => None,
    })?;
    let right = node.metrics.clone().or_else(|| node.spend.filter(|&usd| usd > 0.).map(crate::display_fmt::format_cost));
    Some((left, right, tone))
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

fn lerp_view(a: Viewport, b: Viewport, t: f32) -> Viewport {
    let zoom = a.zoom * (b.zoom / a.zoom).powf(t);
    let pan = [a.pan[0] + (b.pan[0] - a.pan[0]) * t, a.pan[1] + (b.pan[1] - a.pan[1]) * t];
    Viewport { pan, zoom }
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
        stack.extend(
            graph.wires.iter().filter(|wire| wire.kind == WireKind::RunsNext && wire.from.node == node).map(|wire| wire.to.node.clone()),
        );
    }
    false
}

impl FlowCanvas {
    /// The editor's canvas over `doc`.
    pub fn new(doc: Entity<FlowDoc>, cx: &mut Context<Self>) -> Self {
        Self::build(doc, true, cx)
    }

    /// A read-only canvas for the run views; feed it with [`Self::set_run`].
    pub fn run_view(doc: Entity<FlowDoc>, cx: &mut Context<Self>) -> Self {
        Self::build(doc, false, cx)
    }

    fn build(doc: Entity<FlowDoc>, editable: bool, cx: &mut Context<Self>) -> Self {
        let known = doc.read(cx).graph().nodes.iter().map(|node| node.id.clone()).collect();
        // Before the key bindings: Space may be bound ("Add a node"), and
        // then no key listener hears it go down.
        let weak = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if event.keystroke.key == "space" && !event.keystroke.modifiers.modified() {
                let _ = weak.update(cx, |this, cx| this.hold_space(window, cx));
            }
        });
        let on_doc = cx.subscribe(&doc, |this: &mut Self, _, event: &DocEvent, cx| {
            match event {
                DocEvent::ScopeChanged => this.scope_changed(cx),
                DocEvent::Changed => this.note_new_nodes(cx),
                DocEvent::SelectionChanged => this.focus_pin = None,
                DocEvent::Saved if this.editable => {}
                DocEvent::Saved | DocEvent::Outside(_) => return,
            }
            cx.notify();
        });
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
            space: None,
            hover_node: None,
            hover_pin: None,
            hover_dot: false,
            pending: None,
            focus_pin: None,
            layout: Layout::default(),
            known,
            fresh: HashMap::new(),
            generation: 0,
            run: None,
            carried: HashMap::new(),
            replaying: false,
            pulse_timer: None,
            installing: BTreeSet::new(),
            _subscriptions: vec![keys, on_doc],
            _window_subscriptions: Vec::new(),
        }
    }

    #[cfg(automation)]
    pub fn viewport(&self) -> Viewport {
        self.view
    }

    /// A run's node states and wire labels.
    pub fn set_run(&mut self, run: RunOverlay, cx: &mut Context<Self>) {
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

    /// No run shown any more (the try ended and was put away).
    pub fn clear_run(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.pulse_timer = None;
        cx.notify();
    }

    /// What each wire carried on the last try, for the pins' tips.
    pub fn set_carried(&mut self, carried: HashMap<WireId, String>, cx: &mut Context<Self>) {
        self.carried = carried;
        cx.notify();
    }

    /// The pin whose search is open and the point it was let go at (none
    /// once the search closes).
    pub fn set_pending(&mut self, pending: Option<(PortRef, Pos)>, cx: &mut Context<Self>) {
        if self.pending != pending {
            self.pending = pending;
            cx.notify();
        }
    }

    /// A run replays over the canvas (its play bar takes the legend's and
    /// zoom's place).
    pub fn set_replaying(&mut self, replaying: bool, cx: &mut Context<Self>) {
        if self.replaying != replaying {
            self.replaying = replaying;
            cx.notify();
        }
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
        self.hover_pin = None;
        let from = self.view;
        if depth > self.saved_views.len() {
            // Entered: from the team node's bounds to the inside fitted.
            let card = self.doc.read(cx).selection().single_node().cloned();
            let card_rect = card.and_then(|card| self.layout.rect(&card));
            self.saved_views.push(self.view);
            self.layout = self.compute_layout(cx);
            let view_size = self.view_size();
            let Some(inner) = self.layout.bounds() else { return };
            let to = Viewport::fit(inner, view_size);
            let start = match card_rect {
                Some(card) => {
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
                self.view = self.saved_views.pop().unwrap_or_default();
            }
            self.start_transition(from, self.view, cx);
        }
    }

    fn start_transition(&mut self, from: Viewport, to: Viewport, cx: &mut Context<Self>) {
        let duration = motion::duration(SWARM_ZOOM, cx);
        self.transition = (!duration.is_zero() && from != to).then_some(Transition { from, to, started: Instant::now(), duration });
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

    /// Scroll so `rect` shows at the canvas's centre.
    pub fn center_on(&mut self, rect: Rect, cx: &mut Context<Self>) {
        self.view_touched = true;
        let [w, h] = self.view_size();
        let c = rect.center();
        let to = Viewport { pan: [w / 2. - c[0] * self.view.zoom, h / 2. - c[1] * self.view.zoom], zoom: self.view.zoom };
        self.start_transition(self.view, to, cx);
        self.view = to;
        cx.notify();
    }

    /// Smoothly frame a single node `id` (used by Live view's Follow active).
    /// When the node is already comfortably inside the viewport (for example,
    /// when the whole flow fits on screen), leaves the camera alone so the
    /// rest of the graph stays in view.
    pub fn focus_node(&mut self, id: &NodeId, cx: &mut Context<Self>) {
        self.layout = self.compute_layout(cx);
        let Some(rect) = self.layout.rect(id) else { return };
        let [w, h] = self.view_size();
        if w <= 1. || h <= 1. {
            return;
        }
        let usable_h = (h - 110.).max(h * 0.5);
        let top_left = self.view.to_screen([rect.x, rect.y]);
        let bot_right = self.view.to_screen([rect.right(), rect.bottom()]);
        let margin = 36.;
        if top_left[0] >= margin && top_left[1] >= margin && bot_right[0] <= w - margin && bot_right[1] <= usable_h - margin {
            return;
        }
        self.view_touched = true;
        let zoom = self.view.zoom.clamp(0.75, 1.05);
        let c = rect.center();
        let center_y = usable_h / 2.;
        let to = Viewport { pan: [w / 2. - c[0] * zoom, center_y - c[1] * zoom], zoom };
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

    /// Each installed server and its tools (as last listed).
    fn installed_tools(installed: Option<&[String]>, cx: &App) -> Vec<(String, Vec<String>)> {
        installed.unwrap_or_default().iter().filter_map(|name| Some((name.clone(), crate::ai::mcp::tools_of(name, cx)?.0))).collect()
    }

    /// The installed servers' names, read once when the flow has a node
    /// that is off (it may be off for a server that isn't installed).
    fn read_servers(&self, cx: &mut App) {
        if crate::ai::mcp::names(cx).is_none() && self.doc.read(cx).graph().nodes.iter().any(|node| node.off) {
            crate::ai::mcp::servers(cx);
        }
    }

    /// Nodes whose Install was clicked turn back on once their server is
    /// installed.
    fn turn_on_installed(&mut self, cx: &mut Context<Self>) {
        self.read_servers(cx);
        if self.installing.is_empty() {
            return;
        }
        let Some(installed) = crate::ai::mcp::names(cx) else { return };
        let ready: Vec<NodeId> = {
            let graph = self.doc.read(cx).graph();
            self.installing
                .iter()
                .filter(|id| graph.node(id).is_none_or(|node| geometry::missing_server(&node.kind, &installed).is_none()))
                .cloned()
                .collect()
        };
        for id in ready {
            self.installing.remove(&id);
            self.doc.update(cx, |doc, cx| doc.update_whole(&id, None, |node| node.off = false, cx));
        }
    }

    /// A turned-off node's Install (Settings › Tools and MCP servers; it
    /// turns on once the server is there) or "Use X instead" (its tool
    /// moves to that server and it turns on).
    fn turned_off_action(&mut self, id: &NodeId, action: OffAction, cx: &mut Context<Self>) {
        match action {
            OffAction::Install => {
                self.installing.insert(id.clone());
                cx.emit(CanvasEvent::InstallServer);
            }
            OffAction::Instead => {
                let Some(installed) = crate::ai::mcp::names(cx) else { return };
                let tools = Self::installed_tools(Some(installed.as_slice()), cx);
                let Some(kind) = self.doc.read(cx).graph().node(id).map(|node| node.kind.clone()) else { return };
                let Some((to, tool_name)) = geometry::instead(&kind, &tools) else { return };
                self.doc.update(cx, |doc, cx| {
                    doc.update_whole(
                        id,
                        None,
                        |node| {
                            match &mut node.kind {
                                NodeKind::McpTool { server, tool, .. } => {
                                    *server = to;
                                    *tool = tool_name;
                                }
                                // An agent's grant moves to that server, its tools by name.
                                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                                    if let dove_flow::model::McpGrants::Some(grants) = &mut agent.tools.mcp {
                                        let installed: Vec<String> = tools.iter().map(|(name, _)| name.clone()).collect();
                                        let missing = grants.keys().find(|name| !installed.contains(name)).cloned();
                                        if let Some(grant) = missing.and_then(|missing| grants.remove(&missing)) {
                                            let grant = match grant {
                                                dove_flow::model::McpGrant::Only(listed) => {
                                                    let theirs = tools
                                                        .iter()
                                                        .find(|(name, _)| *name == to)
                                                        .map(|(_, list)| list.as_slice())
                                                        .unwrap_or_default();
                                                    let first = |name: &str| {
                                                        name.split(['_', '-', '.']).next().unwrap_or_default().to_ascii_lowercase()
                                                    };
                                                    dove_flow::model::McpGrant::Only(
                                                        listed
                                                            .iter()
                                                            .filter_map(|tool| {
                                                                theirs
                                                                    .iter()
                                                                    .find(|other| *other == tool || first(other) == first(tool))
                                                                    .cloned()
                                                            })
                                                            .collect(),
                                                    )
                                                }
                                                all => all,
                                            };
                                            grants.insert(to, grant);
                                        }
                                    }
                                }
                                _ => {}
                            }
                            node.off = false;
                        },
                        cx,
                    )
                });
            }
        }
    }

    fn compute_layout(&self, cx: &App) -> Layout {
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let graph = doc.graph();
        let (connecting, talking, source, lifted) = match &self.gesture {
            Gesture::Connecting { from, replacing, .. } => {
                (true, from.hit.side == Side::Talk, Some(&from.hit.port.node), replacing.clone())
            }
            _ => (false, false, None, None),
        };
        let in_team = !doc.scope().is_empty();
        let problem = |node: &Node| -> Option<String> {
            let problem = doc.node_problems(&node.id).into_iter().find(|problem| problem.severity == dove_flow::Severity::Error)?;
            // A provider that isn't connected says so, and where else the
            // same model is (the Fix menu offers it).
            let signed_out = match problem.code {
                "C02" => super::models::node_model(&node.kind).and_then(|selector| super::models::catalog().not_connected(&selector)),
                _ => None,
            };
            Some(signed_out.unwrap_or_else(|| problem.message.clone()))
        };
        // Nodes turned off for an MCP server that isn't installed say so
        // (only read when something is off).
        let installed = graph.nodes.iter().any(|node| node.off).then(|| crate::ai::mcp::names(cx)).flatten();
        let tools = Self::installed_tools(installed.as_deref(), cx);
        let mut cards = Vec::with_capacity(graph.nodes.len());
        let mut stable: Option<Rect> = None;
        for node in &graph.nodes {
            // Hovered, selected, or drag-source cards show their optional
            // outputs, "can ask" footer, and "can talk" diamonds.
            let selected = doc.selection().nodes.contains(&node.id);
            let reveal = self.editable && (self.hover_node.as_ref() == Some(&node.id) || selected || source == Some(&node.id));
            let lay = |reveal: bool| {
                let mut card = geometry::card(&CardCx { flow, graph, in_team, reveal, connecting, talking, lifted: lifted.as_ref() }, node);
                if node.off
                    && let Some(installed) = &installed
                    && let Some(server) = geometry::missing_server(&node.kind, installed)
                {
                    let instead = geometry::instead(&node.kind, &tools);
                    geometry::add_turned_off(&mut card, server, instead.as_ref().map(|(server, _)| server.as_str()));
                }
                if self.editable
                    && let Some(problem) = problem(node)
                {
                    geometry::add_problem(&mut card, problem);
                }
                if let Some((text, right, tone)) =
                    run_status_strip(self.run.as_ref(), &node_path(doc.scope(), &node.id), node.kind.is_trigger())
                {
                    geometry::add_live_status(&mut card, text, right, tone);
                }
                card
            };
            let card = lay(reveal);
            let rest = if reveal { geometry::node_rect(node, &lay(false)) } else { geometry::node_rect(node, &card) };
            stable = Some(stable.map_or(rest, |stable| stable.union(&rest)));
            cards.push((node.clone(), card));
        }
        for comment in &graph.comments {
            let rect = comment_rect(comment);
            stable = Some(stable.map_or(rect, |stable| stable.union(&rect)));
        }
        let mut layout = Layout { cards, wires: Vec::new(), stable_bounds: stable };
        for wire in &graph.wires {
            // In a team, a member's "can ask" another is its card's chip.
            if Some(&wire.id) == lifted.as_ref() || (in_team && geometry::member_ask(graph, wire)) {
                continue;
            }
            let (Some(from_rect), Some(to_rect)) = (layout.rect(&wire.from.node), layout.rect(&wire.to.node)) else { continue };
            let path = if geometry::is_talk(wire) {
                if wire.from.node == wire.to.node {
                    let top = [from_rect.x + from_rect.w / 2., from_rect.y];
                    geometry::talk_self_path(top)
                } else {
                    let (Some((from_node, from_card)), Some((to_node, to_card))) =
                        (layout.card(&wire.from.node), layout.card(&wire.to.node))
                    else {
                        continue;
                    };
                    let (Some((from_pos, from_top)), Some((to_pos, to_top))) =
                        (from_card.talk_anchor(from_node.at, to_rect.center()), to_card.talk_anchor(to_node.at, from_rect.center()))
                    else {
                        continue;
                    };
                    geometry::talk_path(from_pos, to_pos, from_top, to_top)
                }
            } else {
                let (Some(from), Some(to)) = (layout.anchor(&wire.from, Some(wire)), layout.anchor(&wire.to, Some(wire))) else {
                    continue;
                };
                if geometry::is_ask(wire) {
                    let top = layout.card(&wire.to.node).and_then(|(_, card)| card.helper.as_ref()).is_some_and(|helper| helper.top);
                    geometry::ask_path(from, to, top)
                } else if !wire.via.is_empty() {
                    geometry::through(from, &wire.via, to)
                } else {
                    geometry::route(from, to, from_rect, to_rect, wire.retry.is_some())
                }
            };
            layout.wires.push((wire.clone(), path));
        }
        layout
    }

    // Input.

    /// Space went down (or repeats): only with the focus on the canvas
    /// itself, so a text field or a button in focus keeps it.
    fn hold_space(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.space.is_some() || !self.focus_handle.is_focused(window) {
            return;
        }
        let panned = matches!(self.gesture, Gesture::Panning { .. });
        self.space = Some(SpaceHeld { panned, ..Default::default() });
        self.hover_node = None;
        self.hover_pin = None;
        self.hover_dot = false;
        cx.notify();
    }

    /// Space let go, or no longer ours (the focus or the window went): a pan
    /// it started ends here.
    fn drop_space(&mut self, cx: &mut Context<Self>) -> Option<SpaceHeld> {
        let held = self.space.take()?;
        if matches!(self.gesture, Gesture::Panning { space: true, .. }) {
            self.gesture = Gesture::Idle;
        }
        cx.notify();
        Some(held)
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "space" {
            return;
        }
        let Some(held) = self.drop_space(cx) else { return };
        if held.quick_add && !held.panned {
            self.quick_add_here(window, cx);
        } else if matches!(self.gesture, Gesture::Idle) {
            self.update_hover(window.mouse_position(), cx);
        }
    }

    /// With Space held the left button pans, whatever is under it: caught
    /// before a node's own buttons hear the press.
    fn capture_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            self.drop_space(cx);
        }
        if self.space.is_none() || event.button != MouseButton::Left {
            return;
        }
        self.start_pan(event.position, true, cx);
        cx.stop_propagation();
    }

    fn start_pan(&mut self, from: Point<Pixels>, space: bool, cx: &mut Context<Self>) {
        self.transition = None;
        self.gesture = Gesture::Panning { from, pan0: self.view.pan, space };
        if let Some(held) = &mut self.space {
            held.panned = true;
        }
        self.view_touched = true;
        cx.notify();
    }

    /// The hint on moving and zooming was closed or isn't needed any more.
    fn hint_done(&mut self, cx: &mut Context<Self>) {
        if !state::read(|stored| stored.flow_canvas_hint_done) {
            state::update(|stored| stored.flow_canvas_hint_done = true);
            cx.notify();
        }
    }

    fn on_mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.editable {
            self.view_touched = true;
        }
        self.focus_handle.focus(window, cx);
        let world = self.world(event.position);
        let reach = geometry::PORT_HIT / self.view.zoom;
        let additive = event.modifiers.shift || event.modifiers.control;
        self.transition = None;

        if !self.editable {
            if event.click_count >= 2
                && let Some(node) = self.layout.node_at(world).cloned()
            {
                self.double_click(&node, cx);
                return;
            }
            self.gesture = Gesture::RunPress { from: event.position, pan0: self.view.pan };
            self.view_touched = true;
            cx.notify();
            return;
        }
        // Reroute dots.
        if let Some((wire, index)) = self.layout.dot_at(world, geometry::DOT_HIT / self.view.zoom) {
            if event.click_count >= 2 {
                let mut after = wire.clone();
                after.via.remove(index);
                self.doc.update(cx, |doc, cx| doc.put_wire(after, cx));
            } else {
                self.gesture = Gesture::Dot { before: wire, index };
            }
            cx.stop_propagation();
            return;
        }
        // Pins.
        if let Some(hit) = self.layout.pin_at(world, reach) {
            self.start_connect(hit, world, cx);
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
            self.gesture = Gesture::Pressed { node: node.id, from: event.position, additive };
            cx.notify();
            return;
        }
        // Comments: the title moves it, the corner sizes it.
        let comments = self.doc.read(cx).graph().comments.clone();
        for comment in comments.iter().rev() {
            let rect = comment_rect(comment);
            let corner = Rect { x: rect.right() - COMMENT_HANDLE, y: rect.bottom() - COMMENT_HANDLE, w: COMMENT_HANDLE, h: COMMENT_HANDLE };
            if corner.contains(world) {
                self.gesture = Gesture::CommentSize { before: comments.clone(), id: comment.id.clone(), from: world, start: rect };
                return;
            }
            let head = Rect { h: COMMENT_HEAD, ..rect };
            if head.contains(world) {
                if event.click_count >= 2 {
                    cx.emit(CanvasEvent::Comment { id: comment.id.clone(), screen: event.position });
                    return;
                }
                let nodes = self
                    .layout
                    .cards
                    .iter()
                    .filter(|(node, card)| rect.encloses(&geometry::node_rect(node, card)))
                    .map(|(node, _)| (node.id.clone(), node.at))
                    .collect();
                self.gesture = Gesture::CommentMove { before: comments.clone(), id: comment.id.clone(), from: world, start: rect, nodes };
                return;
            }
        }
        // Wires: a click selects (a loop's or an ask's opens its popover); a
        // double-click puts a reroute dot there.
        let preferred = self.doc.read(cx).selection().wires.clone();
        if let Some(id) = self.layout.wire_at(world, geometry::WIRE_HIT / self.view.zoom, &preferred) {
            let wire = self.layout.wires.iter().find(|(wire, _)| wire.id == id).map(|(wire, _)| wire.clone());
            if event.click_count >= 2
                && let Some(wire) = wire.filter(|wire| !geometry::is_ask(wire) && !geometry::is_talk(wire))
            {
                let mut after = wire.clone();
                let index = dot_index(&self.layout, &wire, world);
                after.via.insert(index, geometry::snap(world));
                self.doc.update(cx, |doc, cx| doc.put_wire(after, cx));
                return;
            }
            let mut next = if additive { self.doc.read(cx).selection().clone() } else { Selection::default() };
            if !next.wires.remove(&id) {
                next.wires.insert(id.clone());
            }
            self.doc.update(cx, |doc, cx| doc.select(next, cx));
            if let Some(wire) = self.layout.wires.iter().find(|(wire, _)| wire.id == id).map(|(wire, _)| wire)
                && (wire.retry.is_some() || geometry::is_ask(wire) || geometry::is_talk(wire))
            {
                cx.emit(CanvasEvent::Wire { wire: id, screen: event.position });
            }
            return;
        }
        // The background: a marquee.
        let base = if additive { self.doc.read(cx).selection().clone() } else { Selection::default() };
        self.doc.update(cx, |doc, cx| doc.select(base.clone(), cx));
        self.gesture = Gesture::Marquee { from: world, to: world, base };
        cx.notify();
    }

    fn on_right_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
        if !self.editable {
            return;
        }
        let world = self.world(event.position);
        let node = self.layout.node_at(world).map(|node| node.id.clone());
        if let Some(node) = &node
            && !self.doc.read(cx).selection().nodes.contains(node)
        {
            let node = node.clone();
            self.doc.update(cx, |doc, cx| doc.select(Selection::node(node), cx));
        }
        cx.emit(CanvasEvent::Menu { screen: event.position, world, node });
        cx.stop_propagation();
    }

    fn double_click(&mut self, node: &Node, cx: &mut Context<Self>) {
        self.gesture = Gesture::Idle;
        if matches!(node.kind, NodeKind::Swarm { .. }) {
            let id = node.id.clone();
            self.doc.update(cx, |doc, cx| {
                doc.select(Selection::node(id.clone()), cx);
                doc.enter(&id, cx);
            });
            return;
        }
        if !self.editable {
            if let Some(run) = &self.run {
                let scope = self.doc.read(cx).scope().to_vec();
                let path: Arc<str> = node_path(&scope, &node.id).into();
                if let Some((agent, _)) = run
                    .nodes
                    .get(&path)
                    .and_then(|state| state.copies.iter().find(|(_, state)| *state == NodeState::Running).or(state.copies.first()))
                {
                    cx.emit(CanvasEvent::OpenCopy { agent: agent.clone() });
                }
            }
            return;
        }
        cx.emit(CanvasEvent::Details { node: node.id.clone() });
    }

    fn start_connect(&mut self, hit: Hit, world: Pos, cx: &mut Context<Self>) {
        // Dragging from a plugged input lifts its wire off.
        if hit.dir == PortDir::In && !matches!(hit.side, Side::Helper | Side::Talk) {
            let graph = self.doc.read(cx).graph().clone();
            let lifted = match &hit.wire {
                Some(id) => graph.wire(id).cloned(),
                None => graph.wires.iter().rev().find(|wire| wire.to == hit.port && !geometry::is_ask(wire)).cloned(),
            };
            if let Some(wire) = lifted
                && let Some(from) = self.layout.cards.iter().find(|(node, _)| node.id == wire.from.node).and_then(|(node, card)| {
                    card.slot_for(&wire.from.port, Some(&wire)).map(|slot| Hit {
                        port: wire.from.clone(),
                        dir: slot.port.dir,
                        ty: slot.port.ty,
                        side: slot.side,
                        wire: None,
                        pin: slot.pin,
                        label: slot.label.clone(),
                        at: [node.at[0] + slot.at[0], node.at[1] + slot.at[1]],
                    })
                })
            {
                self.gesture = Gesture::Connecting { from: DragEnd { hit: from }, cursor: world, target: None, replacing: Some(wire.id) };
                cx.notify();
                return;
            }
        }
        self.gesture = Gesture::Connecting { from: DragEnd { hit }, cursor: world, target: None, replacing: None };
        cx.notify();
    }

    /// The wire a drag from `from` to `to` makes and the wires it takes the
    /// place of (the lifted one, and the one on a single input), or why it
    /// can't.
    fn candidate(&self, from: &DragEnd, to: &Hit, replacing: Option<&WireId>, cx: &App) -> Result<(Wire, BTreeSet<WireId>), [String; 2]> {
        let doc = self.doc.read(cx);
        let flow = doc.flow();
        let mut graph = doc.graph().clone();
        if let Some(lifted) = replacing {
            graph.wires.retain(|wire| &wire.id != lifted);
        }
        // "Can talk": undirected diamond-to-diamond (including self-loop for copies).
        if from.hit.side == Side::Talk || to.side == Side::Talk {
            if from.hit.side != Side::Talk || to.side != Side::Talk {
                return Err(["Can't connect".to_owned(), "Connect “can talk” to another agent's “can talk” diamond.".to_owned()]);
            }
            let (a, b) = (&from.hit.port.node, &to.port.node);
            if graph.wires.iter().any(|wire| {
                geometry::is_talk(wire) && ((&wire.from.node == a && &wire.to.node == b) || (&wire.from.node == b && &wire.to.node == a))
            }) {
                return Err(["Already connected".to_owned(), "These two can talk already.".to_owned()]);
            }
            let kind = ports::connect(&graph, &flow.swarms, &from.hit.port, &to.port)
                .map_err(|refusal| ["Can't connect".to_owned(), refusal.to_string()])?;
            let wire = Wire::new(WireId::new(""), kind, from.hit.port.clone(), to.port.clone());
            return Ok((wire, replacing.cloned().into_iter().collect()));
        }
        let (out, into) = if from.hit.dir == PortDir::In { (to, &from.hit) } else { (&from.hit, to) };
        if out.dir != PortDir::Out || into.dir != PortDir::In {
            return Err(["Can't connect".to_owned(), "Go from an output on the right to an input on the left.".to_owned()]);
        }
        if out.side == Side::Helper || into.side == Side::Helper {
            return Err(["Can't connect".to_owned(), "Drop “can ask” on an agent.".to_owned()]);
        }
        // A wire dropped on a single data input takes the place of the one
        // there; one dropped on an input that takes several (even on a row
        // already plugged) is one more input beside it.
        let mut replaces = into.wire.clone().filter(|_| into.ty != PortType::Data);
        if into.ty == PortType::Data {
            let given = geometry::source_pin(graph.node(&out.port.node), &flow.swarms, &out.port.port);
            let taken = match into.pin {
                Pin::Dot(ty) => Some(ty),
                _ => None,
            };
            if let Some(taken) = taken {
                let rows: Vec<(String, PinType)> = self
                    .layout
                    .card(&into.port.node)
                    .map(|(_, card)| {
                        card.ports
                            .iter()
                            .filter(|slot| slot.side == Side::Left)
                            .filter_map(|slot| match slot.pin {
                                Pin::Dot(ty) => Some((slot.label.clone(), ty)),
                                _ => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(refusal) = geometry::refusal(&out.label, given, &into.label, taken, &rows) {
                    return Err(refusal);
                }
            }
            replaces = geometry::replaced_by_drop(&graph, &flow.swarms, &into.port);
        }
        if let Some(old) = &replaces {
            graph.wires.retain(|wire| &wire.id != old);
        }
        if graph.wires.iter().any(|wire| wire.from == out.port && wire.to == into.port && replaces.is_none()) {
            return Err(["Already connected".to_owned(), "These two are wired already.".to_owned()]);
        }
        let kind = ports::connect(&graph, &flow.swarms, &out.port, &into.port)
            .map_err(|refusal| ["Can't connect".to_owned(), refusal.to_string()])?;
        let mut wire = Wire::new(WireId::new(""), kind, out.port.clone(), into.port.clone());
        // A then wire back into a node that leads here closes a loop: at most 2×.
        if kind == WireKind::RunsNext && reaches(&graph, &into.port.node, &out.port.node) {
            wire.retry = Some(2);
        }
        Ok((wire, replaces.into_iter().chain(replacing.cloned()).collect()))
    }

    fn drag_target(&self, from: &DragEnd, world: Pos, replacing: Option<&WireId>, cx: &App) -> Option<Target> {
        // "Can talk": onto another agent/team's talk diamond or card (or self for copies).
        if from.hit.side == Side::Talk {
            let reach = geometry::PORT_HIT * 2.0 / self.view.zoom;
            if let Some(hit) = self.layout.pin_at_matching(world, reach, |slot| slot.side == Side::Talk).filter(|hit| hit.at != from.hit.at)
            {
                return Some(match self.candidate(from, &hit, replacing, cx) {
                    Ok(_) => Target::Fits(hit),
                    Err(why) => Target::Refused(hit, why),
                });
            }
            let node = self.layout.node_at(world)?;
            let agent = node.kind.agent().is_some() || matches!(node.kind, NodeKind::Swarm { .. });
            if !agent {
                return None;
            }
            // Only snap to self if the pointer moved away from the starting diamond onto the card body.
            if node.id == from.hit.port.node {
                let dist = ((world[0] - from.hit.at[0]).powi(2) + (world[1] - from.hit.at[1]).powi(2)).sqrt();
                if dist < 24. / self.view.zoom {
                    return None;
                }
            }
            return Some(Target::Card(node.id.clone()));
        }
        // "Can ask": onto an agent or a team.
        if from.hit.side == Side::Helper {
            let node = self.layout.node_at(world)?;
            let agent = node.kind.agent().is_some() || matches!(node.kind, NodeKind::Swarm { .. });
            return (agent && node.id != from.hit.port.node).then(|| Target::Card(node.id.clone()));
        }
        let reach = geometry::PORT_HIT * 1.6 / self.view.zoom;
        if let Some(hit) = self
            .layout
            .pin_at_matching(world, reach, |slot| !matches!(slot.side, Side::Talk | Side::Helper))
            .filter(|hit| hit.port.node != from.hit.port.node || hit.port != from.hit.port)
        {
            return Some(match self.candidate(from, &hit, replacing, cx) {
                Ok(_) => Target::Fits(hit),
                Err(why) => Target::Refused(hit, why),
            });
        }
        // Over a card: its first input that fits.
        let node = self.layout.node_at(world)?.id.clone();
        self.layout
            .inputs()
            .into_iter()
            .filter(|hit| hit.port.node == node)
            .find(|hit| self.candidate(from, hit, replacing, cx).is_ok())
            .map(Target::Fits)
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.gesture, Gesture::Idle) {
            self.update_hover(event.position, cx);
            return;
        }
        self.drag_to(event.position, event.modifiers, cx);
    }

    fn update_hover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        if self.space.is_some() {
            return;
        }
        if !self.bounds.get().contains(&position) {
            if self.hover_node.is_some() || self.hover_pin.is_some() || self.hover_dot {
                self.hover_node = None;
                self.hover_pin = None;
                self.hover_dot = false;
                cx.notify();
            }
            return;
        }
        let world = self.world(position);
        let pin = self.layout.pin_at(world, geometry::PORT_HIT / self.view.zoom);
        let node = pin.as_ref().map(|pin| pin.port.node.clone()).or_else(|| self.layout.node_at(world).map(|node| node.id.clone()));
        let dot = self.layout.dot_at(world, geometry::DOT_HIT / self.view.zoom).is_some();
        if node != self.hover_node || pin != self.hover_pin || dot != self.hover_dot {
            self.hover_node = node;
            self.hover_pin = pin;
            self.hover_dot = dot;
            cx.notify();
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, modifiers: Modifiers, cx: &mut Context<Self>) {
        let world = self.world(position);
        match self.gesture.clone() {
            Gesture::Idle => {}
            Gesture::Panning { from, pan0, .. } | Gesture::RunPress { from, pan0 } => {
                let dx = f32::from(position.x - from.x);
                let dy = f32::from(position.y - from.y);
                self.view.pan = [pan0[0] + dx, pan0[1] + dy];
                if dx.abs().max(dy.abs()) >= DRAG_SLOP {
                    self.hint_done(cx);
                    cx.emit(CanvasEvent::UserPanned);
                }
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
            Gesture::Dot { before, index } => {
                let mut wire = before.clone();
                if let Some(dot) = wire.via.get_mut(index) {
                    *dot = if modifiers.alt { world } else { geometry::snap(world) };
                }
                self.doc.update(cx, |doc, cx| doc.preview_wire(&wire, cx));
            }
            Gesture::CommentMove { before, id, from, start, nodes } => {
                let delta = [world[0] - from[0], world[1] - from[1]];
                let at = geometry::snap([start.x + delta[0], start.y + delta[1]]);
                let shift = [at[0] - start.x, at[1] - start.y];
                let comments = before
                    .iter()
                    .map(|comment| if comment.id == id { Comment { at, ..comment.clone() } } else { comment.clone() })
                    .collect();
                let moves: Vec<(NodeId, Pos)> =
                    nodes.iter().map(|(node, at)| (node.clone(), [at[0] + shift[0], at[1] + shift[1]])).collect();
                self.doc.update(cx, |doc, cx| {
                    doc.preview_comments(comments, cx);
                    doc.preview_moves(&moves, cx);
                });
            }
            Gesture::CommentSize { before, id, from, start } => {
                let size = [(start.w + world[0] - from[0]).max(160.), (start.h + world[1] - from[1]).max(80.)];
                let comments = before
                    .iter()
                    .map(
                        |comment| {
                            if comment.id == id { Comment { size: geometry::snap(size), ..comment.clone() } } else { comment.clone() }
                        },
                    )
                    .collect();
                self.doc.update(cx, |doc, cx| doc.preview_comments(comments, cx));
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
            Gesture::RunPress { from, .. } => {
                let moved = f32::from((position.x - from.x).abs()).max(f32::from((position.y - from.y).abs()));
                if moved < DRAG_SLOP {
                    self.run_click(position, cx);
                }
            }
            Gesture::Dot { before, .. } => self.doc.update(cx, |doc, cx| doc.commit_wire(before, cx)),
            Gesture::CommentMove { before, nodes, .. } => {
                let moves: Vec<_> = {
                    let doc = self.doc.read(cx);
                    nodes.iter().filter_map(|(id, from)| doc.node(id).map(|node| (id.clone(), *from, node.at))).collect()
                };
                self.doc.update(cx, |doc, cx| doc.commit_comment_drag(before, moves, cx));
            }
            Gesture::CommentSize { before, .. } => self.doc.update(cx, |doc, cx| doc.commit_comment_drag(before, Vec::new(), cx)),
            Gesture::Connecting { from, target, replacing, .. } => self.end_connect(from, target, replacing, position, cx),
            _ => {}
        }
        // The hover froze while the drag ran: what's under the pointer now.
        self.update_hover(position, cx);
        cx.notify();
    }

    fn end_connect(
        &mut self,
        from: DragEnd,
        target: Option<Target>,
        replacing: Option<WireId>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        match target {
            Some(Target::Fits(hit)) => match self.candidate(&from, &hit, replacing.as_ref(), cx) {
                Ok((wire, replaces)) => self.doc.update(cx, |doc, cx| doc.connect(wire, replaces, cx)),
                Err(why) => cx.emit(CanvasEvent::Notice(why[1].clone().into())),
            },
            Some(Target::Refused(..)) => {
                // Said on the canvas while dragging; let go, nothing changes
                // (a lifted wire goes back).
            }
            Some(Target::Card(node)) if from.hit.side == Side::Talk => {
                let a = from.hit.port.node.clone();
                let b = node;
                let exists = self.doc.read(cx).graph().wires.iter().any(|wire| {
                    geometry::is_talk(wire) && ((wire.from.node == a && wire.to.node == b) || (wire.from.node == b && wire.to.node == a))
                });
                if exists {
                    cx.emit(CanvasEvent::Notice("These two can talk already.".into()));
                    return;
                }
                let wire = Wire::new(
                    WireId::new(""),
                    WireKind::CanTalk,
                    PortRef { node: a, port: PortId::new("talk") },
                    PortRef { node: b, port: PortId::new("talk") },
                );
                let id = self.doc.update(cx, |doc, cx| {
                    doc.connect(wire, None, cx);
                    doc.graph().wires.last().map(|wire| wire.id.clone())
                });
                if let Some(id) = id {
                    cx.emit(CanvasEvent::Wire { wire: id, screen: position });
                }
            }
            Some(Target::Card(node)) => {
                // "Can ask": the asker's hands into the other's task.
                let (asker, asked) = if from.hit.port.port.as_str() == "hands" {
                    (from.hit.port.node.clone(), node)
                } else {
                    (node, from.hit.port.node.clone())
                };
                let exists = self
                    .doc
                    .read(cx)
                    .graph()
                    .wires
                    .iter()
                    .any(|wire| geometry::is_ask(wire) && wire.from.node == asker && wire.to.node == asked);
                if exists {
                    cx.emit(CanvasEvent::Notice("It can ask that one already.".into()));
                    return;
                }
                let copies =
                    self.doc.read(cx).graph().node(&asked).and_then(|node| node.kind.agent()).map_or(1, |agent| agent.limits.copies);
                let mut ask = Ask::default();
                ask.max = ask.max.max(copies.min(u16::from(u8::MAX)) as u8);
                let mut wire = Wire::new(
                    WireId::new(""),
                    WireKind::HandsWorkTo,
                    PortRef { node: asker, port: PortId::new("hands") },
                    PortRef { node: asked, port: PortId::new("task") },
                );
                wire.ask = Some(ask);
                let id = self.doc.update(cx, |doc, cx| {
                    doc.connect(wire, None, cx);
                    doc.graph().wires.last().map(|wire| wire.id.clone())
                });
                if let Some(id) = id {
                    cx.emit(CanvasEvent::Wire { wire: id, screen: position });
                }
            }
            None => {
                if let Some(lifted) = replacing {
                    // Let go on nothing: the lifted wire is gone.
                    self.doc.update(cx, |doc, cx| {
                        if let Some(edit) = super::edit::Edit::remove(doc.flow(), doc.scope(), &BTreeSet::new(), &BTreeSet::from([lifted]))
                        {
                            doc.apply(edit, cx);
                        }
                    });
                } else if self.layout.node_at(self.world(position)).is_some() {
                    cx.emit(CanvasEvent::Notice("Nothing on that node takes this.".into()));
                } else if !matches!(from.hit.side, Side::Helper | Side::Talk) {
                    let world = self.world(position);
                    cx.emit(CanvasEvent::QuickAdd { screen: position, world, from: Some(from.hit.port), connect: false });
                }
            }
        }
    }

    /// A click in the run views: the node or wire under it.
    fn run_click(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let world = self.world(position);
        let scope = self.doc.read(cx).scope().to_vec();
        if let Some(node) = self.layout.node_at(world) {
            let node = node.id.clone();
            self.doc.update(cx, |doc, cx| doc.select(Selection::node(node.clone()), cx));
            cx.emit(CanvasEvent::RunNode { node: node_path(&scope, &node).into(), screen: position });
            return;
        }
        if let Some(wire) = self.layout.wire_at(world, geometry::WIRE_HIT / self.view.zoom, &BTreeSet::new()) {
            cx.emit(CanvasEvent::RunWire { wire: node_path(&scope, &NodeId::new(wire.as_str())).into(), screen: position });
            return;
        }
        self.doc.update(cx, |doc, cx| doc.select(Selection::default(), cx));
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.view_touched = true;
        let delta = event.delta.pixel_delta(window.line_height());
        let (dx, dy) = (f32::from(delta.x), f32::from(delta.y));
        self.transition = None;
        if let Some(held) = self.space.as_mut().filter(|_| dx != 0. || dy != 0.) {
            held.panned = true;
        }
        if event.modifiers.secondary(cx) {
            let anchor = self.local(event.position);
            self.view = self.view.zoom_about(viewport_math::wheel_scale(self.view.zoom, dy), anchor);
        } else {
            let (dx, dy) = if event.modifiers.shift && dx == 0. { (dy, 0.) } else { (dx, dy) };
            self.view.pan = [self.view.pan[0] + dx, self.view.pan[1] + dy];
            if dx != 0. || dy != 0. {
                self.hint_done(cx);
            }
        }
        cx.emit(CanvasEvent::UserPanned);
        cx.stop_propagation();
        cx.notify();
    }

    /// The selected node's pins, in Tab order (inputs top to bottom, then outputs).
    fn focusable_pins(&self, cx: &App) -> Vec<Hit> {
        let Some(id) = self.doc.read(cx).selection().single_node().cloned() else { return Vec::new() };
        let Some((node, card)) = self.layout.card(&id) else { return Vec::new() };
        let mut slots: Vec<&geometry::PortSlot> = card.ports.iter().filter(|slot| slot.side == Side::Left).collect();
        slots.extend(card.ports.iter().filter(|slot| slot.side != Side::Left));
        slots
            .into_iter()
            .map(|slot| Hit {
                port: slot.port_ref(&node.id),
                dir: slot.port.dir,
                ty: slot.port.ty,
                side: slot.side,
                wire: slot.wire.clone(),
                pin: slot.pin,
                label: slot.label.clone(),
                at: [node.at[0] + slot.at[0], node.at[1] + slot.at[1]],
            })
            .collect()
    }

    /// Tab / Shift+Tab: the selected node's next or previous pin. With no
    /// pin to focus the key goes on to the window's own focus order.
    fn step_pin(&mut self, back: bool, cx: &mut Context<Self>) {
        let count = if self.editable { self.focusable_pins(cx).len() } else { 0 };
        if count == 0 {
            cx.propagate();
            return;
        }
        self.focus_pin = Some(match (self.focus_pin, back) {
            (None, false) => 0,
            (None, true) => count - 1,
            (Some(at), false) => (at + 1) % count,
            (Some(at), true) => (at + count - 1) % count,
        });
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let plain = !event.keystroke.modifiers.control && !event.keystroke.modifiers.alt && !event.keystroke.modifiers.platform;
        match key {
            "escape" => {
                if !matches!(self.gesture, Gesture::Idle) {
                    // Cancel the drag: what it moved goes back.
                    match &self.gesture {
                        Gesture::Moving { starts, .. } => {
                            let starts = starts.clone();
                            self.doc.update(cx, |doc, cx| doc.preview_moves(&starts, cx));
                        }
                        Gesture::Dot { before, .. } => {
                            let before = before.clone();
                            self.doc.update(cx, |doc, cx| doc.preview_wire(&before, cx));
                        }
                        Gesture::CommentMove { before, nodes, .. } => {
                            let (before, nodes) = (before.clone(), nodes.clone());
                            self.doc.update(cx, |doc, cx| {
                                doc.preview_comments(before, cx);
                                doc.preview_moves(&nodes, cx);
                            });
                        }
                        Gesture::CommentSize { before, .. } => {
                            let before = before.clone();
                            self.doc.update(cx, |doc, cx| doc.preview_comments(before, cx));
                        }
                        _ => {}
                    }
                    self.gesture = Gesture::Idle;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if self.focus_pin.take().is_some() {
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
            "c" if self.editable && plain && !event.keystroke.modifiers.shift => {
                let pins = self.focusable_pins(cx);
                if let Some(pin) = self.focus_pin.and_then(|at| pins.get(at)) {
                    let screen = self.world_to_window(pin.at);
                    cx.emit(CanvasEvent::QuickAdd {
                        screen,
                        world: [pin.at[0] + 80., pin.at[1]],
                        from: Some(pin.port.clone()),
                        connect: true,
                    });
                } else {
                    self.comment_around_selection(cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    /// C, "Add a comment around": a comment box framing the selection (or
    /// at the canvas's centre).
    pub fn comment_around_selection(&mut self, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let selection = self.doc.read(cx).selection().clone();
        let rect = selection.nodes.iter().filter_map(|id| self.layout.rect(id)).reduce(|a, b| a.union(&b));
        let rect = match rect {
            Some(rect) => Rect { x: rect.x - 16., y: rect.y - COMMENT_HEAD - 12., w: rect.w + 32., h: rect.h + COMMENT_HEAD + 28. },
            None => {
                let c = self.center_world();
                Rect { x: c[0] - 160., y: c[1] - 90., w: 320., h: 180. }
            }
        };
        self.doc.update(cx, |doc, cx| {
            let mut comments = doc.graph().comments.clone();
            let id = doc.comment_id();
            comments.push(Comment {
                id,
                at: geometry::snap([rect.x, rect.y]),
                size: geometry::snap([rect.w, rect.h]),
                text: "Comment".to_owned(),
                color: None,
            });
            doc.set_comments(comments, None, cx);
        });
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

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        cx.emit(CanvasEvent::QuickAdd { screen, world, from: None, connect: false });
    }

    /// Open Quick Add centered over the canvas (from the bottom action pill).
    fn quick_add_center(&mut self, cx: &mut Context<Self>) {
        let world = self.center_world();
        let bounds = self.bounds.get();
        let screen =
            point(bounds.origin.x + (bounds.size.width - px(260.)) * 0.5, bounds.origin.y + (bounds.size.height * 0.45).max(px(120.)));
        cx.emit(CanvasEvent::QuickAdd { screen, world, from: None, connect: false });
    }

    /// Tidy the shown graph with height-aware layout, fit it into view, and notify.
    pub fn tidy(&mut self, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let moved = self.doc.update(cx, |doc, cx| doc.tidy(cx));
        self.fit(cx);
        if moved {
            let undo = crate::palette::keys_for(&FlowUndo, cx);
            let undo = undo.as_deref().filter(|s| !s.is_empty()).unwrap_or(concat!(crate::actions::secondary_name!(), "+Z"));
            cx.emit(CanvasEvent::Notice(format!("Arranged cards without overlaps ({undo} to undo).").into()));
        }
    }

    fn on_drop(&mut self, drag: &PaletteDrag, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable {
            return;
        }
        let world = self.world(window.mouse_position());
        let kind = drag.kind.clone();
        // An agent let go on "Add a member" joins the team, the Lead asking it.
        if matches!(kind, NodeKind::Agent(_)) && self.member_slot(cx).is_some_and(|slot| slot.contains(world)) {
            self.doc.update(cx, |doc, cx| doc.add_member(Some(kind), cx));
        } else {
            let at = geometry::snap([world[0] - 95., world[1] - geometry::HEAD_H / 2.]);
            self.doc.update(cx, |doc, cx| doc.add_node(kind, at, Vec::new(), cx));
        }
        self.focus_handle.focus(window, cx);
    }

    /// The "Add a member" card's place, inside a team with a Lead.
    fn member_slot(&self, cx: &App) -> Option<Rect> {
        if !self.editable {
            return None;
        }
        let rect = |node: &Node| {
            self.layout
                .cards
                .iter()
                .find(|(laid, _)| laid.id == node.id)
                .map_or(Rect { x: node.at[0], y: node.at[1], w: 0., h: 0. }, |(laid, card)| geometry::node_rect(laid, card))
        };
        geometry::member_slot(self.doc.read(cx).graph(), rect)
    }
}

/// Where a new reroute dot goes among `wire`'s dots: after the ones nearer
/// its start than `world`.
fn dot_index(layout: &Layout, wire: &Wire, world: Pos) -> usize {
    let Some(start) = layout.anchor(&wire.from, Some(wire)) else { return wire.via.len() };
    let along = |p: Pos| ((p[0] - start[0]).powi(2) + (p[1] - start[1]).powi(2)).sqrt();
    let here = along(world);
    wire.via.iter().filter(|dot| along(**dot) < here).count()
}

/// A wire label pill: an icon, the words, a border in the wire's colour.
pub(super) fn pill(icon: Option<IconName>, label: SharedString, border: Hsla, t: &Tokens) -> Div {
    h_flex()
        .flex_none()
        .h(px(19.))
        .pl(px(6.))
        .pr(px(7.))
        .gap(px(4.))
        .rounded(px(9.))
        .bg(t.flow.pill_bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.))
        .text_color(t.text_secondary)
        .whitespace_nowrap()
        .children(icon.map(|icon| Icon::new(icon).size(px(13.)).text_color(t.text_secondary)))
        .child(label)
}

/// A zero-size anchor at canvas-local `at` whose child is centred on it.
pub(super) fn centred_at(at: Pos, child: impl IntoElement) -> Div {
    div().absolute().left(px(at[0])).top(px(at[1])).size_0().flex().items_center().justify_center().child(child)
}

/// A tip card (pin hover, refusal, reroute dot) at canvas-local `at`.
fn tip(at: Pos, width: f32, lines: Vec<(SharedString, Hsla, bool)>, t: &Tokens) -> Div {
    div()
        .absolute()
        .left(px(at[0]))
        .top(px(at[1]))
        .w(px(width))
        .px(px(11.))
        .py(px(8.))
        .rounded(px(8.))
        // The design's canvas tips sit a step lighter than other tooltips (#48484a in Dark).
        .bg(t.tooltip_bg.blend(t.surface_step(0.07)))
        .border_1()
        .border_color(t.tooltip_border)
        .shadow(vec![t.drop_shadow(10., 24., 0x80)])
        .occlude()
        .child(v_flex().gap(px(3.)).children(lines.into_iter().map(|(text, color, strong)| {
            div()
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(color)
                .when(strong, |line| line.font_weight(FontWeight::SEMIBOLD))
                .child(text)
        })))
}

impl Render for FlowCanvas {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self._window_subscriptions.is_empty() {
            let focus = self.focus_handle.clone();
            self._window_subscriptions = vec![
                cx.on_blur(&focus, window, |this, _, cx| {
                    this.drop_space(cx);
                }),
                cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        this.drop_space(cx);
                    }
                }),
            ];
        }
        let t = tokens(cx);
        let f = t.flow.clone();
        self.turn_on_installed(cx);
        self.layout = self.compute_layout(cx);
        let view = self.shown_view(window);
        let z = view.zoom;
        let doc = self.doc.read(cx);
        let selection = doc.selection().clone();
        let scope = doc.scope().to_vec();
        let scope_swarm = doc.scope_swarm();
        let fade = motion::duration(CARD_FADE, cx);
        let ai = doc.ai().cloned();
        let weak = cx.weak_entity();

        // Comments, behind everything.
        let mut comments: Vec<AnyElement> = doc
            .graph()
            .comments
            .iter()
            .map(|comment| {
                let hue = comment.color.map_or(t.green, |color| node_card::hue(color, &t));
                let at = view.to_screen(comment.at);
                div()
                    .absolute()
                    .left(px(at[0]))
                    .top(px(at[1]))
                    .w(px(comment.size[0] * z))
                    .h(px(comment.size[1] * z))
                    .rounded(px(8. * z))
                    .bg(with_alpha(hue, 0x0f))
                    .border_1()
                    .border_color(with_alpha(hue, 0x4d))
                    .child(
                        h_flex()
                            .h(px(COMMENT_HEAD * z))
                            .px(px(10. * z))
                            .gap(px(7. * z))
                            .rounded_t(px(8. * z))
                            .bg(with_alpha(hue, 0x26))
                            .child(Icon::new(IconName::MessageSquare).size(px(13. * z)).text_color(hue))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5 * z))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.text)
                                    .child(comment.text.clone()),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        // Inside a team with a Lead: the dashed "Add a member" card right of
        // the members (141904); a click or an agent dropped on it adds one
        // the Lead can ask.
        if let Some(slot) = self.member_slot(cx) {
            let at = view.to_screen([slot.x, slot.y]);
            let hover = t.surface_hover;
            comments.push(
                v_flex()
                    .id("flow-add-member-card")
                    .absolute()
                    .left(px(at[0]))
                    .top(px(at[1]))
                    .w(px(slot.w * z))
                    .h(px(slot.h * z))
                    .rounded(px(geometry::RADIUS * z))
                    .border(px(1.5))
                    .border_dashed()
                    .border_color(t.border_strong)
                    .items_center()
                    .justify_center()
                    .gap(px(3. * z))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(Icon::new(IconName::Plus).size(px(14. * z)).text_color(t.text_secondary))
                    .child(div().text_size(px(12.5 * z)).text_color(t.text_secondary).child("Add a member"))
                    .child(div().text_size(px(11. * z)).text_color(t.text_muted).child("or drag an agent in"))
                    // The canvas under it would start a marquee.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.doc.update(cx, |doc, cx| doc.add_member(None, cx));
                    }))
                    .into_any_element(),
            );
        }

        // Several nodes selected with nothing else among them: one dashed box
        // round them all (139811 "Collapse into a team") instead of a border each.
        let group = (self.editable && selection.nodes.len() > 1)
            .then(|| {
                let picked = |node: &Node| selection.nodes.contains(&node.id);
                let outline = self
                    .layout
                    .cards
                    .iter()
                    .filter(|(node, _)| picked(node))
                    .map(|(node, card)| geometry::node_rect(node, card))
                    .reduce(|a, b| a.union(&b))?
                    .inflate(16.);
                let alone =
                    !self.layout.cards.iter().any(|(node, card)| !picked(node) && geometry::node_rect(node, card).intersects(&outline));
                alone.then_some(outline)
            })
            .flatten();

        // Cards.
        let cards: Vec<AnyElement> = self
            .layout
            .cards
            .iter()
            .map(|(node, card)| {
                let path = node_path(&scope, &node.id);
                let run = self.run.as_ref().and_then(|run| run.nodes.get(path.as_str()));
                let card_run = run.map(|run| CardRun { state: Some(run.state.clone()), dim: run.dim, fix: run.fix.clone() });
                let problem = card.lines.iter().any(|line| matches!(line, geometry::Line::Problem(_)));
                let id = node.id.clone();
                let on_model = self.editable.then(|| {
                    let weak = weak.clone();
                    let id = id.clone();
                    Rc::new(move |_: Point<Pixels>, _: &mut Window, cx: &mut App| {
                        let _ = weak.update(cx, |_, cx| cx.emit(CanvasEvent::Model { node: id.clone() }));
                    }) as Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>
                });
                let on_fix = {
                    let weak = weak.clone();
                    let id = id.clone();
                    let path: Arc<str> = path.clone().into();
                    let paused = card_run.as_ref().is_some_and(|run| run.fix.is_some());
                    Some(Rc::new(move |screen: Point<Pixels>, _: &mut Window, cx: &mut App| {
                        let _ = weak.update(cx, |_, cx| {
                            if paused {
                                cx.emit(CanvasEvent::Fix(path.clone()));
                            } else {
                                cx.emit(CanvasEvent::Problem { node: id.clone(), screen });
                            }
                        });
                    }) as Rc<dyn Fn(Point<Pixels>, &mut Window, &mut App)>)
                };
                let on_off = self.editable.then(|| {
                    let weak = weak.clone();
                    let id = id.clone();
                    Rc::new(move |action: OffAction, _: &mut Window, cx: &mut App| {
                        let _ = weak.update(cx, |this, cx| this.turned_off_action(&id, action, cx));
                    }) as Rc<dyn Fn(OffAction, &mut Window, &mut App)>
                });
                node_card::render(
                    CardView {
                        node,
                        card,
                        screen: view.to_screen(node.at),
                        zoom: z,
                        selected: selection.nodes.contains(&node.id) && group.is_none(),
                        problem,
                        ai: ai.as_ref().is_some_and(|ai| ai.contains_node(scope_swarm.as_ref(), &node.id)),
                        run: card_run.as_ref(),
                        fresh: self.fresh.get(&node.id).map(|generation| (*generation, fade)),
                        on_model,
                        on_fix,
                        on_off,
                    },
                    &t,
                )
            })
            .collect();

        // Wires and pins, for the paint closures.
        let flow = doc.flow();
        let graph = doc.graph();
        let connecting = match &self.gesture {
            Gesture::Connecting { from, cursor, target, replacing } => Some((from.clone(), *cursor, target.clone(), replacing.clone())),
            _ => None,
        };
        let path_of = |wire: &str| node_path(&scope, &NodeId::new(wire));
        let back = self.run.as_ref().and_then(|run| run.back.clone());
        let lit_wires: BTreeSet<String> = self
            .run
            .as_ref()
            .map(|run| {
                let mut set: BTreeSet<String> = run.lit.iter().map(|(wire, _)| wire.to_string()).collect();
                for pulse in run.pulses.iter().filter(|pulse| pulse.since.elapsed() < PULSE_LIFE) {
                    set.insert(pulse.wire.to_string());
                }
                if let Some((wire, _)) = &run.back {
                    set.insert(wire.to_string());
                }
                set
            })
            .unwrap_or_default();
        let reached = |node_id: &NodeId| {
            self.run.as_ref().is_none_or(|run| {
                if graph.node(node_id).is_some_and(|node| node.kind.is_trigger()) {
                    return true;
                }
                !matches!(
                    run.nodes.get(node_path(&scope, node_id).as_str()).map(|state| (&state.state, state.dim)),
                    None | Some((NodeState::Idle | NodeState::Queued, _)) | Some((_, true))
                )
            })
        };
        let wires: Vec<WireShape> = self
            .layout
            .wires
            .iter()
            .map(|(wire, path)| {
                let wire_path = path_of(wire.id.as_str());
                let is_lit = lit_wires.contains(&wire_path);
                let wire_reached = is_lit || (reached(&wire.from.node) && reached(&wire.to.node));
                WireShape {
                    path: path.clone(),
                    look: geometry::wire_look(graph, &flow.swarms, wire),
                    ai: ai.as_ref().is_some_and(|ai| ai.contains_wire(scope_swarm.as_ref(), &wire.id)),
                    selected: selection.wires.contains(&wire.id),
                    problem: {
                        let problems = doc.wire_problems(&wire.id);
                        let error = problems.iter().any(|problem| problem.severity == dove_flow::Severity::Error);
                        (!problems.is_empty()).then_some(if error { t.red } else { t.warning })
                    },
                    faded: connecting.is_some() || !wire_reached,
                    alarm: back.as_ref().is_some_and(|(id, _)| id.as_ref() == wire_path),
                    dots: wire.via.clone(),
                }
            })
            .collect();
        let focused = self.focus_pin.and_then(|at| self.focusable_pins(cx).get(at).cloned());
        let mut port_shapes: Vec<PortShape> = Vec::new();
        for (node, card) in &self.layout.cards {
            for slot in &card.ports {
                let at = [node.at[0] + slot.at[0], node.at[1] + slot.at[1]];
                let (lit, dimmed) = match &connecting {
                    Some((from, _, target, _)) => {
                        let is_from = from.hit.at == at;
                        let target_here = matches!(target, Some(Target::Fits(hit)) if hit.at == at);
                        let fits = match from.hit.side {
                            Side::Talk => slot.side == Side::Talk && at != from.hit.at,
                            Side::Helper => false,
                            _ => slot.side == Side::Left && from.hit.dir == PortDir::Out,
                        };
                        (is_from || target_here, !is_from && !target_here && !fits && !matches!(slot.side, Side::Helper | Side::Talk))
                    }
                    None => {
                        let hovered = self.hover_pin.as_ref().is_some_and(|hit| hit.at == at);
                        let focus = focused.as_ref().is_some_and(|hit| hit.at == at);
                        (hovered || focus, false)
                    }
                };
                port_shapes.push(PortShape { at, pin: slot.pin, lit, dimmed });
            }
        }
        let refused_pin = match &connecting {
            Some((_, _, Some(Target::Refused(hit, _)), _)) => Some(hit.at),
            _ => None,
        };
        let ghost = connecting
            .as_ref()
            .map(|(from, cursor, target, _)| {
                let fixed = from.hit.at;
                let (loose, refused) = match target {
                    Some(Target::Fits(hit)) => (hit.at, false),
                    Some(Target::Refused(hit, _)) => (hit.at, true),
                    _ => (*cursor, false),
                };
                let look = match (from.hit.side, from.hit.pin) {
                    (Side::Talk, _) => WireLook::Talk,
                    (Side::Helper, _) => WireLook::Ask,
                    (_, Pin::Dot(ty) | Pin::Ring(ty)) => WireLook::Data(ty),
                    _ => WireLook::Then,
                };
                let path = if from.hit.side == Side::Talk {
                    let from_top =
                        self.layout.card(&from.hit.port.node).is_some_and(|(node, card)| from.hit.at[1] <= node.at[1] + card.size[1] / 2.);
                    let snapped_node = match target {
                        Some(Target::Card(id)) => Some(id),
                        Some(Target::Fits(hit) | Target::Refused(hit, _)) => Some(&hit.port.node),
                        None => None,
                    };
                    if snapped_node == Some(&from.hit.port.node)
                        && let Some((node, card)) = self.layout.card(&from.hit.port.node)
                    {
                        geometry::talk_self_path([node.at[0] + card.size[0] / 2., node.at[1]])
                    } else if let Some(Target::Card(id)) = target
                        && let Some((node, card)) = self.layout.card(id)
                    {
                        let to_top = fixed[1] <= node.at[1] + card.size[1] / 2.;
                        let to = [node.at[0] + card.size[0] / 2., if to_top { node.at[1] } else { node.at[1] + card.size[1] }];
                        geometry::talk_path(fixed, to, from_top, to_top)
                    } else if let Some(Target::Fits(hit) | Target::Refused(hit, _)) = target
                        && let Some((node, card)) = self.layout.card(&hit.port.node)
                    {
                        let to_top = hit.at[1] <= node.at[1] + card.size[1] / 2.;
                        geometry::talk_path(fixed, loose, from_top, to_top)
                    } else {
                        geometry::talk_path(fixed, loose, from_top, loose[1] > fixed[1])
                    }
                } else if from.hit.side == Side::Helper {
                    geometry::ask_path(fixed, loose, false)
                } else {
                    geometry::ghost(fixed, loose, from.hit.dir == PortDir::In)
                };
                (path, look, refused, false)
            })
            .or_else(|| {
                // Let go on nothing: dashed to where the search opened.
                let (from, world) = self.pending.as_ref()?;
                let (node, card) = self.layout.card(&from.node)?;
                let slot = card.slot_for(&from.port, None)?;
                let at = card.anchor(node.at, &from.port, None)?;
                let look = match slot.pin {
                    Pin::Dot(ty) | Pin::Ring(ty) => WireLook::Data(ty),
                    _ => WireLook::Then,
                };
                Some((geometry::ghost(at, *world, slot.side == Side::Left), look, false, true))
            });
        let marquee = match &self.gesture {
            Gesture::Marquee { from, to, .. } => Some(Rect::from_points(*from, *to)),
            _ => None,
        };

        // Moving dots on wires into running nodes, from nodes this run
        // reached (a loop back that hasn't fired stays still), while the
        // window is active.
        let state_of =
            |node: &NodeId| self.run.as_ref().and_then(|run| run.nodes.get(node_path(&scope, node).as_str())).map(|node| &node.state);
        let running: BTreeSet<NodeId> = self
            .layout
            .cards
            .iter()
            .filter(|(node, _)| state_of(&node.id) == Some(&NodeState::Running))
            .map(|(node, _)| node.id.clone())
            .collect();
        let animate = !running.is_empty() && window.is_window_active() && !motion::duration(Duration::from_millis(1), cx).is_zero();
        let dots: Vec<(WirePath, Hsla)> = if animate {
            self.layout
                .wires
                .iter()
                .filter(|(wire, _)| {
                    !geometry::is_ask(wire)
                        && !geometry::is_talk(wire)
                        && running.contains(&wire.to.node)
                        && state_of(&wire.from.node).is_some_and(|state| !matches!(state, NodeState::Idle | NodeState::Queued))
                })
                .map(|(wire, path)| (path.clone(), paint::look_color(geometry::wire_look(graph, &flow.swarms, wire), &f)))
                .collect()
        } else {
            Vec::new()
        };
        if animate {
            window.request_animation_frame();
        }

        // Labels: loops' limits, "can ask", a run's lit wires and pulses.
        let mut labels: Vec<AnyElement> = Vec::new();
        let label_zoom = z >= geometry::LOD_HEADER;
        let lit: HashMap<String, String> = self
            .run
            .as_ref()
            .map(|run| {
                let mut lit: HashMap<String, String> = run.lit.iter().map(|(wire, label)| (wire.to_string(), label.clone())).collect();
                for pulse in run.pulses.iter().filter(|pulse| pulse.since.elapsed() < PULSE_LIFE) {
                    lit.insert(pulse.wire.to_string(), pulse.label.clone());
                }
                if let Some((wire, reason)) = &run.back {
                    lit.insert(wire.to_string(), reason.clone());
                }
                lit
            })
            .unwrap_or_default();
        let rects: Vec<geometry::Rect> = self.layout.cards.iter().map(|(node, card)| geometry::node_rect(node, card)).collect();
        // A pill slides along its wire (or beside it) until it's off every node.
        let spot = |path: &WirePath, text: &str, icon: bool| {
            let half = (text.chars().count() as f32 * 6. + 13. + if icon { 17. } else { 0. }) / 2.;
            view.to_screen(super::preview::clear_spot(path, &rects, z, half))
        };
        for (wire, path) in &self.layout.wires {
            let look = geometry::wire_look(graph, &flow.swarms, wire);
            let color = paint::look_color(look, &f);
            // A "then" carries nothing to name: no pill, its usual label stays.
            if let Some(label) = lit.get(&path_of(wire.id.as_str())).filter(|label| !label.is_empty()) {
                let icon = if geometry::is_talk(wire) {
                    Some(IconName::MessageCircle)
                } else if geometry::is_ask(wire) {
                    Some(IconName::Reply)
                } else {
                    None
                };
                labels.push(
                    centred_at(spot(path, label, icon.is_some()), pill(icon, label.clone().into(), with_alpha(color, 0x80), &t))
                        .into_any_element(),
                );
                continue;
            }
            if !label_zoom {
                continue;
            }
            let at = view.to_screen(path.label_at);
            if let Some(retry) = wire.retry {
                // In run mode, loop-back wires only show a pill when they actually fire (via `lit` / `back`).
                if self.run.is_some() {
                    continue;
                }
                let port = ports::find(
                    &graph.node(&wire.from.node).map(|node| node.kind.clone()).unwrap_or(NodeKind::OnPrompt),
                    &flow.swarms,
                    &wire.from.port,
                )
                .map_or_else(|| wire.from.port.to_string(), |port| port.label);
                let text = format!("{port} · at most {retry}×");
                labels.push(centred_at(spot(path, &text, false), pill(None, text.into(), with_alpha(color, 0x80), &t)).into_any_element());
            } else if geometry::is_talk(wire) && self.editable {
                let word = if wire.from.node == wire.to.node { "copies can talk" } else { "can talk" };
                labels
                    .push(centred_at(at, pill(Some(IconName::MessageCircle), word.into(), with_alpha(color, 0x80), &t)).into_any_element());
            } else if geometry::is_ask(wire)
                && self.editable
                // A Lead's asks: the member's "the Lead can ask" says it.
                && !graph.node(&wire.from.node).is_some_and(|from| matches!(from.kind, NodeKind::TeamLead(_)))
            {
                let word = if wire.ask.as_ref().is_some_and(|ask| ask.max > 1) { "can ask for more" } else { "can ask" };
                labels.push(centred_at(at, pill(Some(IconName::Reply), word.into(), with_alpha(color, 0x80), &t)).into_any_element());
            }
        }

        // Tips: a refused wire, a hovered pin, a reroute dot.
        let local = |world: Pos| view.to_screen(world);
        // Kept inside the canvas: the inspector covers what's right of it.
        let wide = f32::from(self.bounds.get().size.width);
        let fit = |place: [f32; 2], width: f32| [place[0].min(wide - width - 6.).max(4.), place[1]];
        let mut tips: Vec<AnyElement> = Vec::new();
        if let Some((_, _, Some(Target::Refused(hit, why)), _)) = &connecting {
            let at = local(hit.at);
            tips.push(
                tip(
                    fit([at[0] + 14., at[1] + 12.], 280.),
                    280.,
                    vec![
                        ("Can't connect".into(), t.red, true),
                        (why[0].clone().into(), t.text, false),
                        (why[1].clone().into(), t.text_secondary, false),
                    ],
                    &t,
                )
                .into_any_element(),
            );
        } else if connecting.is_none()
            && self.editable
            && let Some(hit) = &self.hover_pin
            && let Some(lines) = pin_tip(hit, doc, &self.carried)
        {
            let at = local(hit.at);
            // An input's tip hangs to its left, over the wire it comes in by.
            let place = fit(if hit.side == Side::Left { [at[0] - 280., at[1] + 18.] } else { [at[0] + 10., at[1] + 12.] }, 268.);
            tips.push(
                tip(
                    place,
                    268.,
                    lines
                        .into_iter()
                        .enumerate()
                        .map(|(ix, line)| (line.into(), if ix <= 1 { t.text } else { t.text_secondary }, ix == 0))
                        .collect(),
                    &t,
                )
                .into_any_element(),
            );
        } else if self.hover_dot && connecting.is_none() {
            let pointer = window.mouse_position();
            let at = self.local(pointer);
            tips.push(
                tip(
                    fit([at[0] + 12., at[1] + 12.], 240.),
                    240.,
                    vec![
                        ("Reroute dot".into(), t.text, true),
                        ("Double-click a wire to add one. Drag it to bend the wire.".into(), t.text_secondary, false),
                    ],
                    &t,
                )
                .into_any_element(),
            );
        }

        let bounds_cell = self.bounds.clone();
        if !self.view_touched && self.layout.stable_bounds != self.fitted_world {
            self.fit_pending = true;
        }
        let fit_pending = self.fit_pending;
        let grid_f = f.clone();
        let wires_f = f.clone();
        let danger = t.red;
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
                if let Some(rect) = group {
                    paint::paint_marquee(rect, bounds.origin, &view, &grid_f, window);
                }
                for wire in &wires {
                    paint::paint_wire(wire, bounds.origin, &view, &wires_f, danger, window);
                }
                let phase = (started.elapsed().as_secs_f32() * 0.6).fract();
                for (path, color) in &dots {
                    let samples = geometry::sample(path);
                    let count = (samples.len() / 12).max(2);
                    for k in 0..count {
                        let t = ((k as f32 + phase) / count as f32).fract();
                        let at = samples[((samples.len() - 1) as f32 * t) as usize];
                        let s = view.to_screen(at);
                        let r = (2.5 * view.zoom).max(1.5);
                        let c = point(bounds.origin.x + px(s[0]), bounds.origin.y + px(s[1]));
                        window.paint_quad(
                            fill(Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r))), *color).corner_radii(px(r)),
                        );
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        let top_f = f.clone();
        let node_bg = f.node_bg;
        let top = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                for port in &port_shapes {
                    paint::paint_port(port, bounds.origin, &view, &top_f, node_bg, window);
                }
                if let Some((path, look, refused, dashed)) = &ghost {
                    if *refused {
                        paint::paint_refused(path, bounds.origin, &view, danger, window);
                    } else {
                        paint::paint_ghost(path, *look, *dashed, bounds.origin, &view, &top_f, window);
                    }
                }
                if let Some(pin) = refused_pin {
                    paint::paint_pin_ring(pin, bounds.origin, &view, danger, window);
                }
                if let Some(rect) = marquee {
                    paint::paint_marquee(rect, bounds.origin, &view, &top_f, window);
                }
            },
        )
        .absolute()
        .inset_0();

        // Drags keep going outside the canvas: window-level listeners while one runs.
        let space_cursor = self.space.map(|_| match self.gesture {
            Gesture::Panning { .. } => CursorStyle::ClosedHand,
            _ => CursorStyle::OpenHand,
        });
        let canvas_bounds = self.bounds.clone();
        let drag_listeners = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                // Over the cursors of what's on the canvas: with Space held it all pans.
                if let Some(cursor) = space_cursor
                    && (dragging || canvas_bounds.get().contains(&window.mouse_position()))
                {
                    window.set_window_cursor_style(cursor);
                }
                if !dragging {
                    return;
                }
                let moves = weak.clone();
                let ups = moves_weak(&moves);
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
            Gesture::Panning { .. } | Gesture::Moving { .. } | Gesture::CommentMove { .. } | Gesture::Dot { .. } => CursorStyle::ClosedHand,
            Gesture::Connecting { .. } => CursorStyle::Crosshair,
            Gesture::CommentSize { .. } => CursorStyle::ResizeUpLeftDownRight,
            _ if (self.hover_pin.is_some() || self.hover_dot) && self.editable => CursorStyle::Crosshair,
            _ if self.hover_node.is_some() => CursorStyle::PointingHand,
            _ => CursorStyle::Arrow,
        };

        let team = (!scope.is_empty()).then(|| {
            let name = doc.scope_names().last().cloned().unwrap_or_default();
            h_flex()
                .id("flow-inside-team")
                .absolute()
                .left(px(OVERLAY_MARGIN))
                .top(px(OVERLAY_MARGIN))
                .h(px(TEAM_BANNER_H))
                .px(px(10.))
                .gap(px(8.))
                .rounded(px(7.))
                .bg(with_alpha(t.blue, 0x1f))
                .border_1()
                .border_color(with_alpha(t.blue, 0x66))
                .cursor_pointer()
                .occlude()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.doc.update(cx, |doc, cx| {
                        doc.leave(cx);
                    });
                }))
                .child(Icon::new(IconName::Bot).size(px(15.)).text_color(t.blue))
                .child(div().text_size(px(12.5)).text_color(t.text).child(format!("Inside {name}")))
                .child(div().text_size(px(12.)).text_color(t.text_muted).child("· Esc to go back"))
        });

        let done = state::read(|stored| stored.flow_canvas_hint_done);
        let hint = (!done && hint_fits(self.view_size())).then(|| self.render_hint(!scope.is_empty(), &t, cx).into_any_element());

        // Keyboard on the canvas (174566 "The flow editor"): what the keys
        // do, where the legend sits.
        let keys = (self.focus_pin.is_some() && self.editable).then(|| {
            let kbd = |key: &'static str| {
                div()
                    .flex_none()
                    .h(px(16.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .bg(t.surface_active)
                    .font_family(t.mono_font.clone())
                    .text_size(px(10.5))
                    .child(key)
            };
            h_flex()
                .id("flow-keys")
                .absolute()
                .left(px(OVERLAY_MARGIN))
                .bottom(px(OVERLAY_MARGIN + 2.))
                .h(px(30.))
                .px(px(10.))
                .gap(px(6.))
                .rounded(px(8.))
                .bg(f.legend_bg)
                .border_1()
                .border_color(f.legend_border)
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .children(
                    [("Tab", "next pin"), ("C", "connect"), ("Enter", "details"), ("arrows", "move node"), ("Del", "delete")]
                        .into_iter()
                        .flat_map(|(key, what)| [kbd(key).into_any_element(), div().child(what).into_any_element()]),
                )
        });

        div()
            .id("flow-canvas")
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && (this.hover_node.is_some() || this.hover_pin.is_some()) {
                    this.hover_node = None;
                    this.hover_pin = None;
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
            .capture_any_mouse_down(cx.listener(Self::capture_mouse_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_down))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus_handle.focus(window, cx);
                    this.start_pan(event.position, false, cx);
                }),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            // macOS sends no key up for a key let go while Cmd is down.
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                if event.modifiers.platform {
                    this.drop_space(cx);
                }
            }))
            .on_drop(cx.listener(Self::on_drop))
            .on_action(cx.listener(|this, _: &FlowUndo, _, cx| this.doc.update(cx, |doc, cx| doc.undo(cx))))
            .on_action(cx.listener(|this, _: &FlowRedo, _, cx| this.doc.update(cx, |doc, cx| doc.redo(cx))))
            .on_action(cx.listener(|this, _: &FlowSave, _, cx| {
                if this.editable {
                    cx.emit(CanvasEvent::Save);
                }
            }))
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
                if let Err(why) = this.doc.update(cx, |doc, cx| doc.make_swarm(true, cx)) {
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
            .on_action(cx.listener(|this, _: &FlowEnterSwarm, window, cx| {
                // A button on the canvas (the hint's X) has the focus: its key.
                if !this.focus_handle.is_focused(window) {
                    cx.propagate();
                    return;
                }
                let Some(node) = this.doc.read(cx).selection().single_node().cloned() else { return };
                let team = this.doc.read(cx).node(&node).is_some_and(|node| matches!(node.kind, NodeKind::Swarm { .. }));
                if team {
                    this.doc.update(cx, |doc, cx| doc.enter(&node, cx));
                } else if this.editable {
                    cx.emit(CanvasEvent::Details { node });
                }
            }))
            .on_action(cx.listener(|this, _: &FlowQuickAdd, window, cx| {
                if !this.focus_handle.is_focused(window) {
                    cx.propagate();
                    return;
                }
                if !this.editable {
                    return;
                }
                // Space may start a pan: it adds once let go.
                match &mut this.space {
                    Some(held) => held.quick_add = true,
                    None => this.quick_add_here(window, cx),
                }
            }))
            .on_action(cx.listener(|this, _: &FlowNudgeLeft, _, cx| this.nudge(-NUDGE, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeRight, _, cx| this.nudge(NUDGE, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeUp, _, cx| this.nudge(0., -NUDGE, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeDown, _, cx| this.nudge(0., NUDGE, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeLeftFar, _, cx| this.nudge(-NUDGE_FAR, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNextPin, _, cx| this.step_pin(false, cx)))
            .on_action(cx.listener(|this, _: &FlowPrevPin, _, cx| this.step_pin(true, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeRightFar, _, cx| this.nudge(NUDGE_FAR, 0., cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeUpFar, _, cx| this.nudge(0., -NUDGE_FAR, cx)))
            .on_action(cx.listener(|this, _: &FlowNudgeDownFar, _, cx| this.nudge(0., NUDGE_FAR, cx)))
            .on_action(cx.listener(|this, _: &FlowFit, _, cx| this.fit(cx)))
            .on_action(cx.listener(|this, _: &FlowTidy, _, cx| this.tidy(cx)))
            .on_action(cx.listener(|this, _: &FlowZoomIn, _, cx| this.zoom_step(true, cx)))
            .on_action(cx.listener(|this, _: &FlowZoomOut, _, cx| this.zoom_step(false, cx)))
            .on_action(cx.listener(|this, _: &FlowFrameSelection, _, cx| this.frame_selection(cx)))
            .child(base)
            .children(comments)
            .children(cards)
            .child(top)
            .children(labels)
            .children(tips)
            .child(drag_listeners)
            .children(hint)
            .children(team)
            .children(self.render_bottom_bar(wide, z, keys, &t, cx))
    }
}

fn moves_weak(weak: &WeakEntity<FlowCanvas>) -> WeakEntity<FlowCanvas> {
    weak.clone()
}

/// A hovered pin's tip (139811 "Hover a pin"): its name, its type and where
/// it comes from or goes, what it carried last time, and what the node gets.
fn pin_tip(hit: &Hit, doc: &FlowDoc, carried: &HashMap<WireId, String>) -> Option<Vec<String>> {
    let graph = doc.graph();
    let flow = doc.flow();
    let name = |id: &NodeId| graph.node(id).map(|node| geometry::node_title(&flow.swarms, node)).unwrap_or_default();
    match (hit.side, hit.pin) {
        (Side::Talk, _) => Some(vec![
            "Can talk".to_owned(),
            "Drag to another agent to let them message each other, or onto this card so its copies can talk.".to_owned(),
        ]),
        (Side::Helper, _) => Some(vec![hit.label.clone(), "Drag onto an agent to let it ask that one.".to_owned()]),
        (Side::Left, Pin::Dot(ty)) => {
            let wire = match &hit.wire {
                Some(id) => graph.wire(id),
                None => graph.wires.iter().find(|wire| wire.to == hit.port && !geometry::is_ask(wire)),
            }?;
            let mut lines = vec![hit.label.clone(), format!("{} · from {}", ty.word(), name(&wire.from.node))];
            if let Some(size) = carried.get(&wire.id) {
                lines.push(format!("Last run: {size}"));
            }
            if let Some(agent) = graph.node(&hit.port.node).and_then(|node| node.kind.agent())
                && agent.no_project_files
                && !agent.sees_conversation
            {
                lines.push(format!("{} gets only this and its instructions.", name(&hit.port.node)));
            }
            Some(lines)
        }
        (Side::Left, Pin::Ring(_)) => Some(vec![hit.label.clone(), "Drop any output here to give it one more input.".to_owned()]),
        (Side::Right, Pin::Dot(ty)) => {
            let to: Vec<String> = graph.wires.iter().filter(|wire| wire.from == hit.port).map(|wire| name(&wire.to.node)).collect();
            let mut lines = vec![hit.label.clone()];
            lines.push(if to.is_empty() {
                format!("{} · drag to see what takes it", ty.word())
            } else {
                format!("{} · to {}", ty.word(), to.join(", "))
            });
            Some(lines)
        }
        _ => None,
    }
}

/// How to move and zoom the canvas. A plain drag selects in the editor and
/// moves a run's read-only canvas.
fn hint_text(editable: bool) -> &'static str {
    if editable {
        concat!("Scroll, or hold Space and drag, to move · ", crate::actions::secondary_name!(), "+scroll to zoom")
    } else {
        concat!("Scroll or drag to move · ", crate::actions::secondary_name!(), "+scroll to zoom")
    }
}

/// Whether the hint at the top leaves the pills at the bottom clear (a
/// canvas not painted yet has no size).
fn hint_fits([w, h]: [f32; 2]) -> bool {
    h <= 1. || (w >= 240. && h >= 220.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LegendMode {
    Full,
    Compact,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PillAnchor {
    /// True horizontal center of the canvas.
    Center,
    /// Centered in the free space between the legend and zoom pills.
    Between,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BottomBarLayout {
    legend: LegendMode,
    action_pill: bool,
    compact_actions: bool,
    pill_anchor: PillAnchor,
}

/// Decide how the legend, bottom-center action pill, and zoom pills arrange
/// themselves at canvas width `wide` so they never overlap.
fn bottom_bar_layout(wide: f32, editable: bool, replaying: bool, keys_shown: bool) -> BottomBarLayout {
    if replaying {
        return BottomBarLayout { legend: LegendMode::Hidden, action_pill: false, compact_actions: false, pill_anchor: PillAnchor::Center };
    }
    // Before the first paint, `bounds.size.width` is 0; default to a normal desktop canvas width.
    let w = if wide <= 1. { 960. } else { wide };
    if !editable {
        let legend = if keys_shown {
            LegendMode::Hidden
        } else if w >= 620. {
            LegendMode::Full
        } else if w >= 380. {
            LegendMode::Compact
        } else {
            LegendMode::Hidden
        };
        return BottomBarLayout { legend, action_pill: false, compact_actions: false, pill_anchor: PillAnchor::Center };
    }
    if keys_shown {
        return BottomBarLayout {
            legend: LegendMode::Hidden,
            action_pill: w >= 1060.,
            compact_actions: false,
            pill_anchor: PillAnchor::Center,
        };
    }
    if w >= 1200. {
        BottomBarLayout { legend: LegendMode::Full, action_pill: true, compact_actions: false, pill_anchor: PillAnchor::Center }
    } else if w >= 780. {
        BottomBarLayout { legend: LegendMode::Compact, action_pill: true, compact_actions: false, pill_anchor: PillAnchor::Center }
    } else if w >= 680. {
        BottomBarLayout { legend: LegendMode::Compact, action_pill: true, compact_actions: false, pill_anchor: PillAnchor::Between }
    } else if w >= 480. {
        BottomBarLayout { legend: LegendMode::Hidden, action_pill: true, compact_actions: false, pill_anchor: PillAnchor::Between }
    } else {
        BottomBarLayout { legend: LegendMode::Hidden, action_pill: true, compact_actions: true, pill_anchor: PillAnchor::Between }
    }
}

impl FlowCanvas {
    /// How to move and zoom, at the top centre (under the team's banner
    /// inside one), until closed or the canvas is moved.
    fn render_hint(&self, in_team: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &t.flow;
        let top = if in_team { OVERLAY_MARGIN + TEAM_BANNER_H + 8. } else { OVERLAY_MARGIN };
        div().absolute().top(px(top)).left(px(OVERLAY_MARGIN)).right(px(OVERLAY_MARGIN)).flex().justify_center().child(
            h_flex()
                .id("flow-hint")
                .min_w_0()
                .min_h(px(30.))
                .pl(px(10.))
                .pr(px(5.))
                .py(px(4.))
                .gap(px(6.))
                .rounded(px(8.))
                .bg(f.legend_bg)
                .border_1()
                .border_color(f.legend_border)
                .text_size(px(11.5))
                .text_color(t.text_secondary)
                // Scrolling over it still moves the canvas.
                .block_mouse_except_scroll()
                .child(div().min_w_0().child(hint_text(self.editable)))
                .child(
                    div()
                        .id("flow-hint-close")
                        .control(accesskit::Role::Button, "Dismiss", t)
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.focus_handle.focus(window, cx);
                            this.hint_done(cx);
                        }))
                        .child(Icon::new(IconName::X).size(px(13.)).text_color(t.text_muted)),
                ),
        )
    }

    fn render_bottom_bar(&self, wide: f32, zoom: f32, keys: Option<Stateful<Div>>, t: &Tokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.replaying {
            return Vec::new();
        }
        let bar = bottom_bar_layout(wide, self.editable, self.replaying, keys.is_some());
        if bar.action_pill && bar.pill_anchor == PillAnchor::Between {
            let legend = match bar.legend {
                LegendMode::Full => Some(self.render_legend_pill(false, t).into_any_element()),
                LegendMode::Compact => Some(self.render_legend_pill(true, t).into_any_element()),
                LegendMode::Hidden => None,
            };
            return vec![
                h_flex()
                    .absolute()
                    .left(px(OVERLAY_MARGIN))
                    .right(px(OVERLAY_MARGIN))
                    .bottom(px(OVERLAY_MARGIN))
                    .items_center()
                    .gap(px(10.))
                    .children(legend)
                    .child(div().flex_1())
                    .child(self.render_action_pill(bar.compact_actions, t, cx))
                    .child(div().flex_1())
                    .child(self.render_zoom_pill(zoom, t, cx))
                    .into_any_element(),
            ];
        }
        let mut out: Vec<AnyElement> = Vec::new();
        if bar.action_pill {
            out.push(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(OVERLAY_MARGIN))
                    .flex()
                    .justify_center()
                    .child(self.render_action_pill(bar.compact_actions, t, cx))
                    .into_any_element(),
            );
        }
        if let Some(keys) = keys {
            out.push(keys.into_any_element());
        } else if bar.legend != LegendMode::Hidden {
            out.push(
                div()
                    .absolute()
                    .left(px(OVERLAY_MARGIN))
                    .bottom(px(OVERLAY_MARGIN + 2.))
                    .child(self.render_legend_pill(bar.legend == LegendMode::Compact, t))
                    .into_any_element(),
            );
        }
        out.push(
            div()
                .absolute()
                .right(px(OVERLAY_MARGIN))
                .bottom(px(OVERLAY_MARGIN + 2.))
                .child(self.render_zoom_pill(zoom, t, cx))
                .into_any_element(),
        );
        out
    }

    fn render_action_pill(&self, compact: bool, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &t.flow;
        let hover = t.hover_bg;
        let doc = self.doc.read(cx);
        let can_undo = doc.can_undo();
        let can_redo = doc.can_redo();
        let dirty = doc.is_dirty();
        let save_failed = matches!(doc.save_state(), SaveState::Failed(_));
        let with_key = |label: &str, keys: Option<SharedString>| -> SharedString {
            match keys {
                Some(keys) if !keys.is_empty() => format!("{label} ({keys})").into(),
                _ => label.to_owned().into(),
            }
        };
        let save_key = crate::palette::keys_for(&FlowSave, cx);
        let save_tooltip: SharedString = match (doc.place(), doc.ai().is_some(), doc.save_state()) {
            (_, true, _) => with_key("Keep AI changes & save", save_key),
            (None, _, _) => with_key("Save flow", save_key),
            (_, _, SaveState::Pending | SaveState::Saving) => with_key("Save now", save_key),
            (_, _, SaveState::Failed(err)) => format!("Not saved: {err}").into(),
            (_, _, SaveState::Saved) => with_key("Saved", save_key),
        };
        let undo_tip = with_key("Undo", crate::palette::keys_for(&FlowUndo, cx));
        let redo_tip = with_key("Redo", crate::palette::keys_for(&FlowRedo, cx));
        let add_tip = with_key("Add a node", crate::palette::keys_for(&FlowQuickAdd, cx));

        let divider = || div().flex_none().w(px(1.)).h(px(16.)).mx(px(3.)).bg(t.border_subtle);
        let icon_btn = |id: &'static str, icon: IconName, enabled: bool| {
            div()
                .id(id)
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .when(enabled, |btn| btn.cursor_pointer().hover(move |style| style.bg(hover)))
                .when(!enabled, |btn| btn.opacity(0.38))
                .child(Icon::new(icon).size(px(14.)).text_color(if enabled { t.text } else { t.text_muted }))
        };
        let action_btn = |id: &'static str, icon: IconName, label: &'static str| {
            h_flex()
                .id(id)
                .h(px(26.))
                .px(px(if compact { 6. } else { 8. }))
                .gap(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(Icon::new(icon).size(px(13.5)).text_color(t.text_secondary))
                .when(!compact, |btn| {
                    btn.child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).whitespace_nowrap().child(label))
                })
        };

        let save_color = if save_failed {
            t.red
        } else if dirty {
            t.blue
        } else {
            t.text_secondary
        };
        let save_bg = if save_failed {
            with_alpha(t.red, 0x1c)
        } else if dirty {
            with_alpha(t.blue, 0x1c)
        } else {
            gpui_kit::transparent_black()
        };
        let save_hover = if save_failed {
            with_alpha(t.red, 0x2a)
        } else if dirty {
            with_alpha(t.blue, 0x2a)
        } else {
            hover
        };
        let save_border = if save_failed {
            with_alpha(t.red, 0x48)
        } else if dirty {
            with_alpha(t.blue, 0x48)
        } else {
            gpui_kit::transparent_black()
        };
        let save_btn = h_flex()
            .id("flow-pill-save")
            .h(px(26.))
            .px(px(9.))
            .gap(px(5.))
            .rounded(px(6.))
            .bg(save_bg)
            .border_1()
            .border_color(save_border)
            .cursor_pointer()
            .hover(move |style| style.bg(save_hover))
            .tooltip(move |window, cx| Tooltip::new(save_tooltip.clone()).build(window, cx))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(CanvasEvent::Save)))
            .child(Icon::new(IconName::Save).size(px(13.5)).text_color(save_color))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(if dirty || save_failed { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                    .text_color(if dirty || save_failed { save_color } else { t.text })
                    .whitespace_nowrap()
                    .child("Save"),
            )
            .when(dirty || save_failed, |btn| btn.child(div().flex_none().size(px(5.)).rounded_full().bg(save_color)));

        h_flex()
            .id("flow-action-pill")
            .flex_none()
            .h(px(34.))
            .px(px(5.))
            .gap(px(2.))
            .rounded(px(10.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(f.legend_border)
            .shadow(vec![t.drop_shadow(4., 16., 0x2e)])
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                icon_btn("flow-pill-undo", IconName::Undo2, can_undo)
                    .tooltip(move |window, cx| Tooltip::new(undo_tip.clone()).build(window, cx))
                    .when(can_undo, |btn| {
                        btn.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.doc.update(cx, |doc, cx| doc.undo(cx))))
                    }),
            )
            .child(
                icon_btn("flow-pill-redo", IconName::Redo2, can_redo)
                    .tooltip(move |window, cx| Tooltip::new(redo_tip.clone()).build(window, cx))
                    .when(can_redo, |btn| {
                        btn.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.doc.update(cx, |doc, cx| doc.redo(cx))))
                    }),
            )
            .child(divider())
            .child(save_btn)
            .child(divider())
            .child(
                action_btn("flow-pill-add", IconName::Plus, "Add")
                    .tooltip(move |window, cx| Tooltip::new(add_tip.clone()).build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.quick_add_center(cx))),
            )
            .child(
                action_btn("flow-pill-note", IconName::FileText, "Note")
                    .tooltip(|window, cx| Tooltip::new("Add a note around selection (C)").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.comment_around_selection(cx))),
            )
            .child(
                action_btn("flow-pill-tidy", IconName::Network, "Tidy")
                    .tooltip(|window, cx| Tooltip::new("Tidy node layout").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.tidy(cx))),
            )
    }

    fn render_legend_pill(&self, compact: bool, t: &Tokens) -> impl IntoElement {
        let f = &t.flow;
        let dot = |color: Hsla, label: &'static str| h_flex().gap(px(5.)).child(div().size(px(8.)).rounded_full().bg(color)).child(label);
        h_flex()
            .id("flow-legend")
            .flex_none()
            .h(px(30.))
            .px(px(10.))
            .gap(px(12.))
            .rounded(px(8.))
            .bg(f.legend_bg)
            .border_1()
            .border_color(f.legend_border)
            .text_size(px(11.))
            .text_color(t.text_secondary)
            .occlude()
            .child(h_flex().gap(px(5.)).child(div().w(px(16.)).h(px(2.)).bg(f.exec)).child("then"))
            .child(dot(f.pin_text, "text"))
            .child(dot(f.pin_files, "files"))
            .when(!compact, |row| row.child(dot(f.pin_yesno, "yes / no")).child(dot(f.pin_list, "list")))
            .child(
                h_flex()
                    .gap(px(5.))
                    .child(h_flex().gap(px(5.)).children((0..3).map(|_| div().w(px(4.)).h(px(2.)).bg(f.ask))))
                    .child("can ask"),
            )
            .when(!compact, |row| {
                row.child(
                    h_flex()
                        .gap(px(5.))
                        .child(h_flex().gap(px(5.)).children((0..3).map(|_| div().w(px(4.)).h(px(2.)).bg(f.talk))))
                        .child("can talk"),
                )
            })
    }

    fn render_zoom_pill(&self, zoom: f32, t: &Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &t.flow;
        let hover = t.hover_bg;
        let button = |id: &'static str, icon: IconName, size: f32| {
            div()
                .id(id)
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(Icon::new(icon).size(px(size)).text_color(t.text_secondary))
        };
        h_flex()
            .id("flow-zoom")
            .flex_none()
            .h(px(30.))
            .px(px(4.))
            .gap(px(2.))
            .rounded(px(8.))
            .bg(f.legend_bg)
            .border_1()
            .border_color(f.legend_border)
            .occlude()
            .child(
                button("flow-zoom-out", IconName::Minus, 16.)
                    .tooltip(|window, cx| Tooltip::new("Zoom out").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_step(false, cx))),
            )
            .child(
                div()
                    .id("flow-zoom-reset")
                    .px(px(6.))
                    .text_size(px(11.5))
                    .text_color(t.text_secondary)
                    .cursor_pointer()
                    .tooltip(|window, cx| Tooltip::new("Zoom to 100%").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_to(1., cx)))
                    .child(format!("{}%", (zoom * 100.).round())),
            )
            .child(
                button("flow-zoom-in", IconName::Plus, 15.)
                    .tooltip(|window, cx| Tooltip::new("Zoom in").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.zoom_step(true, cx))),
            )
            .child(
                button("flow-zoom-fit", IconName::Maximize2, 17.)
                    .tooltip(|window, cx| Tooltip::new("Fit the flow").build(window, cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit(cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::component::{
        Root,
        input::{Input, InputState},
    };

    use super::*;
    use crate::flow_editor::{FlowEditor, Mode, doc::Selection};

    #[test]
    fn bottom_bar_adapts_without_overlapping_pills() {
        let wide = bottom_bar_layout(1360., true, false, false);
        assert_eq!(wide.legend, LegendMode::Full);
        assert!(wide.action_pill);
        assert_eq!(wide.pill_anchor, PillAnchor::Center);

        let laptop = bottom_bar_layout(860., true, false, false);
        assert_eq!(laptop.legend, LegendMode::Compact);
        assert!(laptop.action_pill);
        assert_eq!(laptop.pill_anchor, PillAnchor::Center);

        let tight = bottom_bar_layout(720., true, false, false);
        assert_eq!(tight.legend, LegendMode::Compact);
        assert!(tight.action_pill);
        assert_eq!(tight.pill_anchor, PillAnchor::Between);

        let narrow = bottom_bar_layout(420., true, false, false);
        assert_eq!(narrow.legend, LegendMode::Hidden);
        assert!(narrow.action_pill);
        assert!(narrow.compact_actions);

        let replay = bottom_bar_layout(1360., true, true, false);
        assert!(!replay.action_pill);
        assert_eq!(replay.legend, LegendMode::Hidden);

        let readonly = bottom_bar_layout(1360., false, false, false);
        assert!(!readonly.action_pill);
        assert_eq!(readonly.legend, LegendMode::Full);
    }

    #[test]
    fn the_hint_names_this_systems_key_and_what_a_drag_does() {
        let zoom = if cfg!(target_os = "macos") { "Cmd+scroll to zoom" } else { "Ctrl+scroll to zoom" };
        assert!(hint_text(true).ends_with(zoom));
        assert!(hint_text(true).contains("hold Space and drag"));
        assert!(hint_text(false).ends_with(zoom));
        assert!(!hint_text(false).contains("Space"), "a plain drag moves a run's canvas");
    }

    #[test]
    fn the_hint_stays_clear_of_the_pills_on_a_small_canvas() {
        assert!(hint_fits([1., 1.]), "not painted yet");
        assert!(hint_fits([900., 600.]));
        assert!(!hint_fits([900., 120.]));
        assert!(!hint_fits([160., 600.]));
    }

    const SCRATCH_HOME: &str = "DOVE_CANVAS_TEST_HOME";

    /// Run `test` in a process of its own, with a scratch dove home: moving
    /// the canvas writes dove's app state.
    fn in_scratch_home(name: &str, test: impl FnOnce()) {
        if std::env::var_os(SCRATCH_HOME).is_some() {
            return test();
        }
        let home = std::env::temp_dir().join(format!("dove-canvas-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("flow_editor::canvas::tests::{name}"), "--nocapture"])
            .env(SCRATCH_HOME, &home)
            .env(dove_home::OVERRIDE, &home)
            .status()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        assert!(status.success());
    }

    /// A text field over the canvas.
    struct Probe {
        field: Entity<InputState>,
        canvas: Entity<FlowCanvas>,
    }

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .child(div().flex_none().h(px(40.)).child(Input::new(&self.field)))
                .child(div().flex_1().min_h_0().child(self.canvas.clone()))
        }
    }

    struct Bench {
        cx: gpui_test::VisualTestContext,
        field: Entity<InputState>,
        canvas: Entity<FlowCanvas>,
        /// How often the canvas asked for "Add a node".
        adds: Rc<Cell<usize>>,
        /// How often it asked for a node's details.
        details: Rc<Cell<usize>>,
    }

    impl Bench {
        fn new(editable: bool) -> Self {
            let cx = gpui_test::TestAppContext::single();
            let adds = Rc::new(Cell::new(0));
            let details = Rc::new(Cell::new(0));
            let (counted, counted_details) = (adds.clone(), details.clone());
            let (handle, probe) = cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::init(crate::theme::ThemeKey::dark(), cx);
                crate::actions::bind_keys(cx);
                let mut probe = None;
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(900.))))),
                    ..Default::default()
                };
                let handle = cx
                    .open_window(options, |window, cx| {
                        let flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
                        let doc = cx.new(|_| FlowDoc::new(flow, None));
                        let canvas = cx.new(|cx| FlowCanvas::build(doc, editable, cx));
                        cx.subscribe(&canvas, move |_, event: &CanvasEvent, _| match event {
                            CanvasEvent::QuickAdd { .. } => counted.set(counted.get() + 1),
                            CanvasEvent::Details { .. } => counted_details.set(counted_details.get() + 1),
                            _ => {}
                        })
                        .detach();
                        let field = cx.new(|cx| InputState::new(window, cx));
                        let view = cx.new(|_| Probe { field, canvas });
                        probe = Some(view.clone());
                        cx.new(|cx| Root::new(view, window, cx))
                    })
                    .expect("the test platform opens windows");
                (handle, probe.expect("the window built the probe"))
            });
            let mut cx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
            let (field, canvas) = cx.update(|_, cx| (probe.read(cx).field.clone(), probe.read(cx).canvas.clone()));
            let mut bench = Self { cx, field, canvas, adds, details };
            bench.cx.update(|window, _| window.activate_window());
            bench.focus_canvas();
            bench
        }

        fn draw(&mut self) {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.run_until_parked();
        }

        fn focus_canvas(&mut self) {
            let canvas = self.canvas.clone();
            self.cx.update(|window, cx| canvas.focus_handle(cx).focus(window, cx));
            self.draw();
        }

        fn focus_field(&mut self) {
            let field = self.field.clone();
            self.cx.update(|window, cx| field.update(cx, |field, cx| field.focus(window, cx)));
            self.draw();
        }

        fn key_down(&mut self, key: &'static str) {
            let keystroke = Keystroke::parse(key).unwrap();
            self.cx.simulate_event(KeyDownEvent { keystroke, is_held: false, prefer_character_input: false });
            self.draw();
        }

        fn key_up(&mut self, key: &'static str) {
            self.cx.simulate_event(KeyUpEvent { keystroke: Keystroke::parse(key).unwrap() });
            self.draw();
        }

        fn space_down(&mut self) {
            self.key_down("space");
        }

        fn space_up(&mut self) {
            self.key_up("space");
        }

        fn press(&mut self, at: Point<Pixels>, button: MouseButton) {
            self.cx.simulate_mouse_move(at, None, Modifiers::default());
            self.cx.simulate_mouse_down(at, button, Modifiers::default());
            self.draw();
        }

        fn drag(&mut self, to: Point<Pixels>, button: MouseButton) {
            self.cx.simulate_mouse_move(to, Some(button), Modifiers::default());
            self.draw();
        }

        fn release(&mut self, at: Point<Pixels>, button: MouseButton) {
            self.cx.simulate_mouse_up(at, button, Modifiers::default());
            self.draw();
        }

        fn read<R>(&mut self, f: impl FnOnce(&FlowCanvas, &App) -> R) -> R {
            let canvas = self.canvas.clone();
            self.cx.update(|_, cx| f(canvas.read(cx), cx))
        }

        fn pan(&mut self) -> Pos {
            self.read(|canvas, _| canvas.view.pan)
        }

        /// The middle of the first card, in the window.
        fn card(&mut self) -> Point<Pixels> {
            self.read(|canvas, _| {
                let (node, card) = &canvas.layout.cards[0];
                canvas.world_to_window(geometry::node_rect(node, card).center())
            })
        }
    }

    fn hint_is_done() -> bool {
        state::read(|stored| stored.flow_canvas_hint_done)
    }

    fn moved(from: Point<Pixels>, dx: f32, dy: f32) -> Point<Pixels> {
        point(from.x + px(dx), from.y + px(dy))
    }

    fn near(pan: Pos, from: Pos, dx: f32, dy: f32) -> bool {
        (pan[0] - from[0] - dx).abs() < 0.01 && (pan[1] - from[1] - dy).abs() < 0.01
    }

    /// A workspace whose page takes the focus when its view shows. It doesn't
    /// draw the editor, which needs the app's agents.
    struct Host {
        editor: Entity<FlowEditor>,
        page: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.page)
                .on_action(cx.listener(|this, _: &crate::actions::ShowAgentsView, window, cx| this.page.focus(window, cx)))
        }
    }

    #[test]
    fn a_flow_opened_from_another_view_has_the_keys() {
        in_scratch_home("a_flow_opened_from_another_view_has_the_keys", || {
            assert!(opened_with_the_keys(false), "Space works without a click first");
        });
    }

    #[test]
    fn a_flow_opened_on_its_runs_leaves_the_keys_to_the_page() {
        in_scratch_home("a_flow_opened_on_its_runs_leaves_the_keys_to_the_page", || {
            assert!(!opened_with_the_keys(true), "the edit canvas isn't drawn there");
        });
    }

    /// Whether the edit canvas has the focus once a flow opened from another
    /// view, on its Runs tab or not.
    fn opened_with_the_keys(on_runs: bool) -> bool {
        let mut cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                let editor = cx.new(|cx| FlowEditor::new(window, cx));
                cx.new(|cx| Host { editor, page: cx.focus_handle() })
            })
            .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        window
            .update(&mut cx, |host, window, cx| {
                host.page.focus(window, cx);
                let flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
                if on_runs {
                    crate::flow_runs::runs_view::open_run_with(flow.id.clone(), "run".to_owned(), false, None, window, cx);
                }
                host.editor.update(cx, |editor, cx| editor.open(flow, None, None, window, cx));
            })
            .unwrap();
        window
            .update(&mut cx, |host, window, cx| {
                let editor = host.editor.read(cx);
                assert_eq!(editor.mode == Mode::Runs, on_runs);
                let canvas = editor.session.as_ref().expect("the flow is open").canvas.focus_handle(cx);
                assert_eq!(host.page.is_focused(window), !canvas.is_focused(window));
                canvas.is_focused(window)
            })
            .unwrap()
    }

    #[test]
    fn enter_and_space_on_the_hints_x_close_it_and_open_nothing() {
        in_scratch_home("enter_and_space_on_the_hints_x_close_it_and_open_nothing", || {
            let mut bench = Bench::new(true);
            // A card is selected: on the canvas Enter opens its details.
            let (canvas, id) = (bench.canvas.clone(), bench.read(|canvas, _| canvas.layout.cards[0].0.id.clone()));
            bench.cx.update(|_, cx| {
                let doc = canvas.read(cx).doc.clone();
                doc.update(cx, |doc, cx| doc.select(Selection::node(id), cx));
            });
            for key in ["enter", "space"] {
                state::update(|stored| stored.flow_canvas_hint_done = false);
                bench.focus_field();
                bench.cx.update(|window, cx| window.focus_next(cx));
                bench.draw();
                bench.key_down(key);
                bench.key_up(key);
                assert!(hint_is_done(), "{key}");
                assert_eq!((bench.adds.get(), bench.details.get()), (0, 0), "{key}");
                let canvas = bench.canvas.clone();
                assert!(bench.cx.update(|window, cx| canvas.focus_handle(cx).is_focused(window)), "{key}");
            }

            // The canvas has the keys again, with a pin focused too.
            bench.key_down("enter");
            bench.key_up("enter");
            bench.key_down("tab");
            bench.key_up("tab");
            assert!(bench.read(|canvas, _| canvas.focus_pin.is_some()));
            bench.key_down("enter");
            bench.key_up("enter");
            assert_eq!(bench.details.get(), 2);
            bench.space_down();
            bench.space_up();
            assert_eq!(bench.adds.get(), 1);
        });
    }

    #[test]
    fn scrolling_or_a_middle_drag_with_space_held_opens_no_search() {
        in_scratch_home("scrolling_or_a_middle_drag_with_space_held_opens_no_search", || {
            let mut bench = Bench::new(true);
            let from = bench.card();
            let pan = bench.pan();
            bench.space_down();
            bench.cx.simulate_event(ScrollEvent {
                position: from,
                delta: ScrollDelta::Pixels(point(px(0.), px(20.))),
                ..Default::default()
            });
            bench.draw();
            bench.space_up();
            assert!(near(bench.pan(), pan, 0., 20.));
            assert_eq!(bench.adds.get(), 0, "scrolled");

            // Space goes down before the middle button, then during its drag.
            for space_first in [true, false] {
                let pan = bench.pan();
                if space_first {
                    bench.space_down();
                }
                bench.press(from, MouseButton::Middle);
                if !space_first {
                    bench.space_down();
                }
                bench.drag(moved(from, 30., 10.), MouseButton::Middle);
                bench.release(moved(from, 30., 10.), MouseButton::Middle);
                bench.space_up();
                assert!(near(bench.pan(), pan, 30., 10.));
                assert_eq!(bench.adds.get(), 0, "space first: {space_first}");
            }
        });
    }

    #[test]
    fn a_hold_left_behind_without_the_focus_pans_nothing() {
        in_scratch_home("a_hold_left_behind_without_the_focus_pans_nothing", || {
            let mut bench = Bench::new(true);
            let from = bench.card();
            bench.focus_field();
            let canvas = bench.canvas.clone();
            bench.cx.update(|_, cx| canvas.update(cx, |canvas, _| canvas.space = Some(SpaceHeld::default())));
            bench.press(from, MouseButton::Left);
            assert!(bench.read(|canvas, _| canvas.space.is_none() && matches!(canvas.gesture, Gesture::Pressed { .. })));
        });
    }

    #[test]
    fn space_and_a_drag_pans_over_a_card_without_touching_it() {
        in_scratch_home("space_and_a_drag_pans_over_a_card_without_touching_it", || {
            let mut bench = Bench::new(true);
            let (from, pan) = (bench.card(), bench.pan());
            let at = bench.read(|canvas, _| canvas.layout.cards[0].0.at);
            assert!(!hint_is_done());

            bench.space_down();
            bench.press(from, MouseButton::Left);
            // A key held down repeats.
            bench.space_down();
            bench.drag(moved(from, 60., 40.), MouseButton::Left);
            assert!(near(bench.pan(), pan, 60., 40.));
            bench.release(moved(from, 60., 40.), MouseButton::Left);
            bench.space_up();

            assert_eq!(bench.adds.get(), 0, "a pan opens no search");
            assert!(hint_is_done(), "moving the canvas is what the hint is for");
            assert_eq!(bench.read(|canvas, _| canvas.layout.cards[0].0.at), at, "the card stayed");
            assert!(bench.read(|canvas, cx| canvas.doc.read(cx).selection().is_empty()), "nothing was selected");

            // Without Space the same drag moves the card, not the canvas.
            let (from, pan) = (bench.card(), bench.pan());
            bench.press(from, MouseButton::Left);
            bench.drag(moved(from, 60., 40.), MouseButton::Left);
            bench.release(moved(from, 60., 40.), MouseButton::Left);
            assert_eq!(bench.pan(), pan);
            assert_ne!(bench.read(|canvas, _| canvas.layout.cards[0].0.at), at);
        });
    }

    #[test]
    fn a_tap_on_space_adds_a_node_and_a_text_field_keeps_its_space() {
        in_scratch_home("a_tap_on_space_adds_a_node_and_a_text_field_keeps_its_space", || {
            let mut bench = Bench::new(true);
            bench.space_down();
            assert_eq!(bench.adds.get(), 0, "it may still become a pan");
            bench.space_up();
            assert_eq!(bench.adds.get(), 1);

            let field = bench.field.clone();
            bench.focus_field();
            bench.cx.simulate_keystrokes("a space b");
            assert!(bench.read(|canvas, _| canvas.space.is_none()));
            assert_eq!(bench.cx.update(|_, cx| field.read(cx).value()), "a b");
            assert_eq!(bench.adds.get(), 1);
        });
    }

    #[test]
    fn space_let_go_or_lost_ends_the_pan() {
        in_scratch_home("space_let_go_or_lost_ends_the_pan", || {
            let mut bench = Bench::new(true);
            let ways: [(&str, fn(&mut Bench)); 4] = [
                ("let go", Bench::space_up),
                ("focus lost", Bench::focus_field),
                ("window inactive", |bench| {
                    bench.cx.deactivate_window();
                    bench.draw();
                }),
                ("Cmd held", |bench| {
                    bench.cx.simulate_modifiers_change(Modifiers { platform: true, ..Default::default() });
                    bench.cx.simulate_modifiers_change(Modifiers::default());
                    bench.draw();
                }),
            ];
            for (way, end) in ways {
                bench.cx.update(|window, _| window.activate_window());
                bench.focus_canvas();
                let from = bench.card();
                bench.space_down();
                bench.press(from, MouseButton::Left);
                bench.drag(moved(from, 10., 10.), MouseButton::Left);
                assert!(bench.read(|canvas, _| matches!(canvas.gesture, Gesture::Panning { .. })), "{way}");
                end(&mut bench);
                assert!(bench.read(|canvas, _| canvas.space.is_none() && matches!(canvas.gesture, Gesture::Idle)), "{way}");
                let pan = bench.pan();
                bench.drag(moved(from, 50., 50.), MouseButton::Left);
                assert_eq!(bench.pan(), pan, "{way}");
                bench.release(moved(from, 50., 50.), MouseButton::Left);
                bench.space_up();
                assert_eq!(bench.adds.get(), 0, "{way}");
            }
        });
    }

    #[test]
    fn middle_drag_and_scrolling_pan_and_zooming_alone_keeps_the_hint() {
        in_scratch_home("middle_drag_and_scrolling_pan_and_zooming_alone_keeps_the_hint", || {
            let mut bench = Bench::new(true);
            let from = bench.card();
            let scroll = |modifiers| ScrollEvent {
                position: from,
                delta: ScrollDelta::Pixels(point(px(0.), px(20.))),
                modifiers,
                ..Default::default()
            };
            let zoom = bench.read(|canvas, _| canvas.view.zoom);
            bench.cx.simulate_mouse_move(from, None, Modifiers::default());
            let secondary = bench.cx.update(|_, cx| Modifiers::secondary_key(cx));
            bench.cx.simulate_event(scroll(secondary));
            bench.draw();
            assert_ne!(bench.read(|canvas, _| canvas.view.zoom), zoom);
            assert!(!hint_is_done(), "zooming isn't moving");

            let pan = bench.pan();
            bench.cx.simulate_event(scroll(Modifiers::default()));
            bench.draw();
            assert!(near(bench.pan(), pan, 0., 20.));
            assert!(hint_is_done());

            let pan = bench.pan();
            bench.press(from, MouseButton::Middle);
            bench.drag(moved(from, 30., 10.), MouseButton::Middle);
            bench.release(moved(from, 30., 10.), MouseButton::Middle);
            assert!(near(bench.pan(), pan, 30., 10.));
        });
    }

    #[test]
    fn a_runs_canvas_pans_with_space_and_adds_nothing() {
        in_scratch_home("a_runs_canvas_pans_with_space_and_adds_nothing", || {
            let mut bench = Bench::new(false);
            bench.space_down();
            bench.space_up();
            assert_eq!(bench.adds.get(), 0);

            let (from, pan) = (bench.card(), bench.pan());
            bench.space_down();
            bench.press(from, MouseButton::Left);
            bench.drag(moved(from, 60., 40.), MouseButton::Left);
            bench.release(moved(from, 60., 40.), MouseButton::Left);
            bench.space_up();
            assert!(near(bench.pan(), pan, 60., 40.));
        });
    }

    #[test]
    fn a_closed_hint_stays_away_after_a_restart() {
        in_scratch_home("a_closed_hint_stays_away_after_a_restart", || {
            let mut bench = Bench::new(true);
            let canvas = bench.canvas.clone();
            bench.cx.update(|_, cx| canvas.update(cx, |canvas, cx| canvas.hint_done(cx)));
            state::flush();
            let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(state::path()).unwrap()).unwrap();
            assert_eq!(saved["flow_canvas_hint_done"], true);
            let next: state::AppState = serde_json::from_value(saved).unwrap();
            assert!(next.flow_canvas_hint_done);
        });
    }
}
