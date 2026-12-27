//! Where everything on the flow canvas is, in world units (px at 100 %):
//! node cards and their pin rows, pin anchors, wire routes and their label
//! anchors, hit tests, the viewport and the level of detail. Pure, so card
//! heights are known in the frame they change in (wires never lag a frame
//! behind their nodes) and everything here is unit-tested.
//!
//! A card is the design's node (135464): a 30px coloured head, a block of
//! 22px pin rows (inputs at the left, outputs at the right, the pins 12px
//! in from the edges), a body of lines (the model select, tool chips, a
//! command, a quoted question), and a 22px footer for "can ask" / "can be
//! asked". A data input takes one row per wire plugged into it, named after
//! what the wire carries ("pseudocode"); "+ input" offers a new one while
//! the node is hovered or selected or a wire is being dragged.

use std::collections::BTreeMap;

use dove_flow::model::{
    Builtin, CommitMessage, Condition, Effort, Flow, Graph, McpGrants, Node, NodeColor, NodeId, NodeKind, PinType, PortId, PortRef,
    PrCommentFilter, Schedule, Swarm, SwarmId, Wire, WireId, WireKind,
};
use dove_flow::ports::{self, Port, PortDir, PortType};

use crate::viewport_math;

pub type Pos = [f32; 2];

pub const HEAD_H: f32 = 30.;
pub const ROW_H: f32 = 22.;
/// The pin block's padding above its first row and below its last.
pub const PINS_TOP: f32 = 4.;
pub const PINS_BOTTOM: f32 = 2.;
/// A pin's centre from the card's side.
pub const PIN_INSET: f32 = 12.;
/// The label's start from the card's side (pin, then a 5px gap).
pub const LABEL_INSET: f32 = 24.;
pub const HELPER_H: f32 = 22.;
/// The body's padding (top, sides, bottom) and the gap between its lines.
pub const BODY_TOP: f32 = 4.;
pub const BODY_X: f32 = 8.;
pub const BODY_BOTTOM: f32 = 8.;
pub const BODY_GAP: f32 = 5.;
pub const RADIUS: f32 = 9.;
/// A data dot's and a ring's diameter; the exec triangle's size; the talk diamond's half-diagonal.
pub const DOT: f32 = 9.;
pub const DIAMOND: f32 = 6.5;
pub const EXEC_W: f32 = 10.;
pub const EXEC_H: f32 = 14.;
pub const GRID: f32 = 40.;
/// Every this many grid lines is a stronger one.
pub const GRID_MAJOR: i32 = 5;
/// Moves snap to this; Alt turns it off.
pub const SNAP: f32 = 8.;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.;
/// The stops Ctrl+= / Ctrl+- and the zoom control step through.
pub const ZOOM_STEPS: [f32; 10] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1., 1.25, 1.5, 2.];
/// Below this a card draws its head and pins only; below the second, only its head.
pub const LOD_PORTS: f32 = 0.3;
pub const LOD_HEADER: f32 = 0.2;

/// A pin is hit within this many screen px of its centre; a wire within this.
pub const PORT_HIT: f32 = 9.;
pub const WIRE_HIT: f32 = 6.;
/// Segments a wire is sampled in for hit tests.
pub const WIRE_SAMPLES: usize = 24;
/// A reroute dot's radius and how near a press must be to grab it.
pub const DOT_R: f32 = 5.;
pub const DOT_HIT: f32 = 8.;

/// How the space around a fitted graph is kept, in screen px.
pub const FIT_MARGIN: f32 = 48.;

/// A wire going back (or down past its node) runs out this far from its
/// pins before it turns, and rounds its corners this much.
pub const ROUTE_OUT: f32 = 16.;
pub const ROUTE_RADIUS: f32 = 12.;
/// A loop runs this far above the higher of its two nodes.
pub const LOOP_RISE: f32 = 34.;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn from_points(a: Pos, b: Pos) -> Rect {
        Rect { x: a[0].min(b[0]), y: a[1].min(b[1]), w: (a[0] - b[0]).abs(), h: (a[1] - b[1]).abs() }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center(&self) -> Pos {
        [self.x + self.w / 2., self.y + self.h / 2.]
    }

    pub fn contains(&self, p: Pos) -> bool {
        p[0] >= self.x && p[0] <= self.right() && p[1] >= self.y && p[1] <= self.bottom()
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x <= other.right() && other.x <= self.right() && self.y <= other.bottom() && other.y <= self.bottom()
    }

    /// `other` lies wholly inside.
    pub fn encloses(&self, other: &Rect) -> bool {
        other.x >= self.x && other.y >= self.y && other.right() <= self.right() && other.bottom() <= self.bottom()
    }

    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect { x, y, w: self.right().max(other.right()) - x, h: self.bottom().max(other.bottom()) - y }
    }

    pub fn inflate(&self, by: f32) -> Rect {
        Rect { x: self.x - by, y: self.y - by, w: self.w + 2. * by, h: self.h + 2. * by }
    }
}

// Viewport.

/// The canvas's view of the world: `screen = canvas origin + pan + world × zoom`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub pan: Pos,
    pub zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Viewport { pan: [0., 0.], zoom: 1. }
    }
}

impl Viewport {
    /// A world point in canvas-local screen px.
    pub fn to_screen(self, p: Pos) -> Pos {
        [self.pan[0] + p[0] * self.zoom, self.pan[1] + p[1] * self.zoom]
    }

    /// A canvas-local screen point in world units.
    pub fn to_world(self, s: Pos) -> Pos {
        [(s[0] - self.pan[0]) / self.zoom, (s[1] - self.pan[1]) / self.zoom]
    }

    /// Zoomed to `zoom` (clamped), keeping the world point under `anchor`
    /// (canvas-local screen px) where it is.
    pub fn zoom_about(&self, zoom: f32, anchor: Pos) -> Viewport {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let pan =
            viewport_math::pan_for_zoom(gpui_kit::point(self.pan[0], self.pan[1]), gpui_kit::point(anchor[0], anchor[1]), self.zoom, zoom);
        Viewport { pan: [pan.x, pan.y], zoom }
    }

    /// The next zoom stop up or down, about `anchor`.
    pub fn step(&self, up: bool, anchor: Pos) -> Viewport {
        self.zoom_about(viewport_math::step_scale(self.zoom, up, &ZOOM_STEPS), anchor)
    }

    /// `world` fitted in a view of `view` size, never above 100 %.
    pub fn fit(world: Rect, view: [f32; 2]) -> Viewport {
        let zoom = viewport_math::fit_scale(
            gpui_kit::size(view[0], view[1]),
            gpui_kit::size(world.w.max(1.), world.h.max(1.)),
            FIT_MARGIN,
            MIN_ZOOM,
            1.,
        );
        let center = world.center();
        Viewport { pan: [view[0] / 2. - center[0] * zoom, view[1] / 2. - center[1] * zoom], zoom }
    }

    /// The world rectangle a view of `view` size shows.
    pub fn visible(&self, view: [f32; 2]) -> Rect {
        let a = self.to_world([0., 0.]);
        let b = self.to_world(view);
        Rect::from_points(a, b)
    }
}

/// How much of a card is drawn at a zoom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lod {
    Full,
    /// Head and pins, no body text.
    Ports,
    /// Only the coloured head.
    Header,
}

pub fn lod(zoom: f32) -> Lod {
    if zoom < LOD_HEADER {
        Lod::Header
    } else if zoom < LOD_PORTS {
        Lod::Ports
    } else {
        Lod::Full
    }
}

/// `p` snapped to the move grid.
pub fn snap(p: Pos) -> Pos {
    [(p[0] / SNAP).round() * SNAP, (p[1] / SNAP).round() * SNAP]
}

// Words.

/// The model as a card shows it when the catalogue doesn't know it: the id
/// without its provider and effort suffix ("claude-opus-5-5"), a role
/// selector as is, blank as the flow's.
pub fn model_label(selector: &str) -> String {
    let selector = selector.trim();
    if selector.is_empty() {
        return "The task's model".to_owned();
    }
    let first = selector.split(',').next().unwrap_or(selector);
    let without_effort = strip_effort(first);
    if let Some(role) = without_effort.strip_prefix('@') {
        return format!("{}'s model", title_case(role));
    }
    without_effort.rsplit_once('/').map_or(without_effort, |(_, id)| id).to_owned()
}

/// A selector without its `:effort` suffix.
pub fn strip_effort(selector: &str) -> &str {
    match selector.rsplit_once(':') {
        Some((head, tail)) if effort_from(tail).is_some() || tail == "off" || tail == "minimal" => head,
        _ => selector,
    }
}

pub fn effort_from(word: &str) -> Option<Effort> {
    Some(match word {
        "low" => Effort::Low,
        "medium" => Effort::Medium,
        "high" => Effort::High,
        "xhigh" => Effort::XHigh,
        "max" => Effort::Max,
        _ => return None,
    })
}

/// An agent's effort as set, else its selector's suffix.
pub fn agent_effort(agent: &dove_flow::model::AgentNode) -> Option<Effort> {
    agent.effort.or_else(|| agent.model.rsplit_once(':').and_then(|(_, suffix)| effort_from(suffix)))
}

/// The built-in grants as the node's chips write them.
pub fn builtin_word(builtin: Builtin) -> &'static str {
    match builtin {
        Builtin::Terminal => "Terminal",
        Builtin::EditFiles => "Edit files",
        Builtin::Debugger => "Debugger",
        Builtin::Browser => "Browser",
        Builtin::Computer => "Computer",
        Builtin::Web => "Web",
    }
}

/// One chip in a node's tools row.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolChip {
    /// An MCP server and how many of its tools ("IDA · 3"; `None`: all).
    Server(String, Option<usize>),
    Builtin(Builtin),
    /// Inside a team, a member another member can ask ("can ask Analyst",
    /// 141904): a chip, not a wire.
    Asks(String),
}

impl ToolChip {
    pub fn label(&self) -> String {
        match self {
            ToolChip::Server(server, Some(count)) => format!("{} · {count}", title_case(server)),
            ToolChip::Server(server, None) => title_case(server),
            ToolChip::Builtin(builtin) => builtin_word(*builtin).to_owned(),
            ToolChip::Asks(name) => format!("can ask {name}"),
        }
    }
}

/// An agent's tools as chips: MCP servers first, then built-ins.
pub fn tool_chips(agent: &dove_flow::model::AgentNode) -> Vec<ToolChip> {
    let mut chips: Vec<ToolChip> = match &agent.tools.mcp {
        McpGrants::All => vec![ToolChip::Server("all MCP".to_owned(), None)],
        McpGrants::Some(servers) => servers
            .iter()
            .map(|(server, grant)| {
                let count = match grant {
                    dove_flow::model::McpGrant::All => None,
                    dove_flow::model::McpGrant::Only(tools) => Some(tools.len()),
                };
                ToolChip::Server(server.clone(), count)
            })
            .collect(),
    };
    chips.extend(agent.tools.builtin.iter().map(|builtin| ToolChip::Builtin(*builtin)));
    chips
}

pub fn condition_text(condition: &Condition) -> String {
    match condition {
        Condition::Passed => "passed".to_owned(),
        Condition::Contains { text } => format!("contains “{text}”"),
        Condition::Field { path, equals } => {
            let value = equals.as_str().map_or_else(|| equals.to_string(), str::to_owned);
            format!("{path} = {value}")
        }
        Condition::Judge { question, .. } => question.clone(),
    }
}

pub fn schedule_text(schedule: &Schedule) -> String {
    match schedule {
        Schedule::EveryMinutes { minutes } if *minutes == 60 => "Every hour".to_owned(),
        Schedule::EveryMinutes { minutes } => format!("Every {minutes} min"),
        Schedule::Daily { at } => format!("Every day at {at}"),
        Schedule::Weekdays { at } => format!("Weekdays at {at}"),
    }
}

pub fn pr_filter_text(filter: &PrCommentFilter) -> String {
    match filter {
        PrCommentFilter::Mentions => "Comments that mention @dove".to_owned(),
        PrCommentFilter::Any => "Every review comment".to_owned(),
        PrCommentFilter::Label { label } => format!("Pull requests labelled {label}"),
    }
}

/// `slack` → `Slack`, `github` → `GitHub`, `ida` → `IDA`.
pub fn title_case(server: &str) -> String {
    match server.to_lowercase().as_str() {
        "github" => "GitHub".to_owned(),
        "gitlab" => "GitLab".to_owned(),
        "ida" => "IDA".to_owned(),
        "mcp" => "MCP".to_owned(),
        _ => {
            let mut chars = server.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// The name a node shows: its agent's role, its tool's title, a check's
/// title, else its kind's name in the design's words.
pub fn title(swarms: &BTreeMap<SwarmId, Swarm>, kind: &NodeKind) -> String {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) if !agent.role.trim().is_empty() => agent.role.clone(),
        NodeKind::Swarm { swarm } => swarms.get(swarm).map_or_else(|| "Team".to_owned(), |swarm| swarm.name.clone()),
        NodeKind::RunCommand { title, .. }
        | NodeKind::RunTests { title, .. }
        | NodeKind::Build { title, .. }
        | NodeKind::McpTool { title, .. }
        | NodeKind::OpenPullRequest { title, .. }
            if !title.trim().is_empty() && !matches!(kind, NodeKind::OpenPullRequest { .. }) =>
        {
            title.clone()
        }
        kind => kind_name(kind).to_owned(),
    }
}

/// The name a node shows on the canvas: its own name, else [`title`].
pub fn node_title(swarms: &BTreeMap<SwarmId, Swarm>, node: &Node) -> String {
    if node.name.trim().is_empty() { title(swarms, &node.kind) } else { node.name.trim().to_owned() }
}

/// A kind's name, as "Add a node" lists it.
pub fn kind_name(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::Agent(_) => "Agent",
        NodeKind::TeamLead(_) => "Lead",
        NodeKind::Swarm { .. } => "Team",
        NodeKind::SwarmInput => "From the flow",
        NodeKind::SwarmOutput { .. } => "Back to the flow",
        NodeKind::Branch { .. } => "Check",
        NodeKind::Parallel { .. } => "At the same time",
        NodeKind::WaitForAll { .. } => "Wait for all",
        NodeKind::LoopUntil { .. } => "Loop until",
        NodeKind::AskMeFirst { .. } => "Ask me",
        NodeKind::RunCommand { .. } => "Command",
        NodeKind::RunTests { .. } => "Run tests",
        NodeKind::Build { .. } => "Build",
        NodeKind::Commit { .. } => "Commit",
        NodeKind::OpenPullRequest { .. } => "Open a pull request",
        NodeKind::McpTool { .. } => "MCP tool",
        NodeKind::OnPrompt => "On task",
        NodeKind::OnPrComment { .. } => "On PR comment",
        NodeKind::OnFileSave { .. } => "On file save",
        NodeKind::OnSchedule { .. } => "On schedule",
        NodeKind::OnMerge { .. } => "On merge",
        NodeKind::OnIssue { .. } => "On issue",
        NodeKind::OnPullRequest { .. } => "On PR",
        NodeKind::ReportToYou(_) => "Report to you",
    }
}

/// The colour a node wears: its own, else its kind's (agents teal, checks
/// orange, tools grey, triggers green, Report yellow, teams blue).
pub fn node_color(node: &Node) -> NodeColor {
    node.color.unwrap_or(match &node.kind {
        NodeKind::Agent(_) => NodeColor::Teal,
        NodeKind::TeamLead(_) | NodeKind::Swarm { .. } => NodeColor::Blue,
        NodeKind::Branch { .. } | NodeKind::LoopUntil { .. } => NodeColor::Orange,
        NodeKind::AskMeFirst { .. } | NodeKind::ReportToYou(_) | NodeKind::SwarmOutput { .. } => NodeColor::Yellow,
        NodeKind::OpenPullRequest { .. } => NodeColor::Yellow,
        NodeKind::OnPrompt
        | NodeKind::OnPrComment { .. }
        | NodeKind::OnFileSave { .. }
        | NodeKind::OnSchedule { .. }
        | NodeKind::OnMerge { .. }
        | NodeKind::OnPullRequest { .. }
        | NodeKind::OnIssue { .. }
        | NodeKind::SwarmInput => NodeColor::Green,
        NodeKind::Parallel { .. }
        | NodeKind::WaitForAll { .. }
        | NodeKind::RunCommand { .. }
        | NodeKind::RunTests { .. }
        | NodeKind::Build { .. }
        | NodeKind::Commit { .. }
        | NodeKind::McpTool { .. } => NodeColor::Grey,
    })
}

/// A team's lead: the first agent its input hands work (or runs) to.
pub fn swarm_lead(swarm: &Swarm) -> Option<&Node> {
    let input = swarm.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput))?;
    let target = swarm
        .graph
        .wires
        .iter()
        .find(|wire| wire.from.node == input.id && wire.kind == WireKind::HandsWorkTo)
        .or_else(|| swarm.graph.wires.iter().find(|wire| wire.from.node == input.id))?;
    swarm.graph.node(&target.to.node)
}

/// A team's members (every agent but its lead), in order.
pub fn swarm_members(swarm: &Swarm) -> Vec<&Node> {
    let lead = swarm_lead(swarm).map(|lead| lead.id.clone());
    swarm.graph.nodes.iter().filter(|node| node.kind.agent().is_some() && Some(&node.id) != lead.as_ref()).collect()
}

/// Between two members' cards in a team's row (141904).
pub const MEMBER_GAP: f32 = 30.;

/// Inside a team with a Lead, the dashed "Add a member" card (141904):
/// right of the members' row, as tall as its tallest card (below the Lead
/// while it has none). `rect` gives a node's card on the canvas.
pub fn member_slot(graph: &Graph, rect: impl Fn(&Node) -> Rect) -> Option<Rect> {
    let lead = graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::TeamLead(_)))?;
    let members: Vec<Rect> = graph.nodes.iter().filter(|node| matches!(node.kind, NodeKind::Agent(_))).map(&rect).collect();
    let w = 195.;
    if members.is_empty() {
        let lead = rect(lead);
        return Some(Rect { x: lead.x - 188., y: lead.bottom() + 168., w, h: 147. });
    }
    let y = members.iter().map(|member| member.y).fold(f32::MAX, f32::min);
    let h = members.iter().map(|member| member.h).fold(0., f32::max).max(120.);
    // Right of everything in the members' row (a check collapsed in with
    // them too), so the card never covers one.
    let x = graph
        .nodes
        .iter()
        .filter(|node| !matches!(node.kind, NodeKind::TeamLead(_) | NodeKind::SwarmInput | NodeKind::SwarmOutput { .. }))
        .map(&rect)
        .filter(|card| card.y < y + h && card.bottom() > y)
        .map(|card| card.right())
        .fold(f32::MIN, f32::max)
        + MEMBER_GAP;
    Some(Rect { x, y, w, h })
}

// Wires.

/// How a wire looks: its colour and dash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireLook {
    /// Runs next (light).
    Then,
    /// A check's yes (green) or no (red).
    Yes,
    No,
    /// Data of a type (its pin's colour).
    Data(PinType),
    /// "Can ask": dashed grey between the footers.
    Ask,
    /// "Can talk": dashed violet between the top/bottom diamonds.
    Talk,
}

/// Whether a wire is a "can talk" peer wire.
pub fn is_talk(wire: &Wire) -> bool {
    wire.kind == WireKind::CanTalk
}

/// Whether a wire is a "can ask" delegation wire (an agent's `hands` into another's `task`).
pub fn is_ask(wire: &Wire) -> bool {
    wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() == "hands"
}

/// Inside a team, a "can ask" between two members (not the Lead's): drawn
/// as the asker's "can ask Analyst" chip instead of a wire (141904).
pub fn member_ask(graph: &Graph, wire: &Wire) -> bool {
    let lead = |id: &NodeId| graph.node(id).is_some_and(|node| matches!(node.kind, NodeKind::TeamLead(_)));
    is_ask(wire)
        && graph.nodes.iter().any(|node| matches!(node.kind, NodeKind::TeamLead(_)))
        && !lead(&wire.from.node)
        && !lead(&wire.to.node)
}

/// What `wire` in `graph` looks like.
pub fn wire_look(graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>, wire: &Wire) -> WireLook {
    if is_talk(wire) {
        return WireLook::Talk;
    }
    if is_ask(wire) {
        return WireLook::Ask;
    }
    let from = graph.node(&wire.from.node);
    match wire.kind {
        WireKind::RunsNext => match (from.map(|node| &node.kind), wire.from.port.as_str()) {
            (Some(NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. }), "yes") => WireLook::Yes,
            (Some(NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. }), "no") => WireLook::No,
            (_, "failed" | "declined" | "gaveUp" | "conflict") => WireLook::No,
            _ => WireLook::Then,
        },
        _ => WireLook::Data(source_pin(from, swarms, &wire.from.port)),
    }
}

/// The type of what an output gives.
pub fn source_pin(node: Option<&Node>, swarms: &BTreeMap<SwarmId, Swarm>, port: &PortId) -> PinType {
    node.and_then(|node| ports::find(&node.kind, swarms, port)).and_then(|port| port.pin).unwrap_or(match node.map(|node| &node.kind) {
        Some(NodeKind::WaitForAll { .. }) => PinType::List,
        _ => PinType::Text,
    })
}

// Cards.

/// How a pin is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    /// The play triangle of then / yes / no.
    Exec,
    /// A filled dot in its type's colour.
    Dot(PinType),
    /// An open ring: an input that takes any type ("+ input").
    Ring(PinType),
    /// The reply arrow of "can ask" / "can be asked".
    Ask,
    /// The diamond of "can talk" on top and bottom of an agent or team card.
    Talk,
}

/// Which side of a card a pin sits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    /// The "can ask" footer (or, inside a team, the header's "the Lead can ask").
    Helper,
    /// A "can talk" diamond on the top or bottom border of the card.
    Talk,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortSlot {
    pub port: Port,
    pub side: Side,
    /// The pin's centre, from the card's top left.
    pub at: Pos,
    /// A data input's row for one wire plugged into it.
    pub wire: Option<WireId>,
    pub label: String,
    pub pin: Pin,
}

impl PortSlot {
    pub fn port_ref(&self, node: &dove_flow::model::NodeId) -> PortRef {
        PortRef { node: node.clone(), port: self.port.id.clone() }
    }
}

/// One line of a card's body.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// The model select (its selector; the canvas names it).
    Model(String),
    /// "Lead" then the model select (a team node).
    Lead(String),
    /// The tools row.
    Tools(Vec<ToolChip>),
    /// The members row of a team node (their names and colours).
    Members(Vec<(String, NodeColor)>),
    /// Muted text, one line ("When you pick this flow", "no tools").
    Muted(String),
    /// A purpose, wrapped (members inside a team, the lead).
    Text(String),
    /// A check's quoted question, wrapped.
    Quote(String),
    /// A command in its mono field.
    Mono(String),
    /// A faint hint ("Double-click to open").
    Hint(String),
    /// What's wrong, in red under the head, with its Fix.
    Problem(String),
    /// Turned off for a missing MCP server: why, in yellow, then Install
    /// and the server to use instead ("IDA").
    TurnedOff { text: String, instead: Option<String> },
    /// Live run status strip at the bottom of a card (what it's doing now,
    /// plus elapsed time / spend on the right).
    LiveStatus { text: String, right: Option<String>, tone: LiveTone },
}

/// Visual tone for [`Line::LiveStatus`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveTone {
    Running,
    Done,
    NeedsYou,
    Failed,
    Muted,
}

/// Approximate widths at 100 % (Inter); cards never measure text.
const CHAR_10: f32 = 5.6;
const CHAR_11: f32 = 6.1;
const TITLE_CHAR: f32 = 7.1;

/// Lines `text` wraps to in `width` px at about `char_w` a character.
pub fn wrap_lines(text: &str, width: f32, char_w: f32) -> usize {
    let per_line = (width / char_w).floor().max(1.) as usize;
    let mut lines = 1;
    let mut used = 0;
    for word in text.split_whitespace() {
        let len = word.chars().count();
        if used == 0 {
            used = len;
        } else if used + 1 + len <= per_line {
            used += 1 + len;
        } else {
            lines += 1;
            used = len;
        }
        while used > per_line {
            lines += 1;
            used -= per_line;
        }
    }
    lines
}

impl Line {
    /// Its height in a body `inner` px wide.
    pub fn height(&self, inner: f32) -> f32 {
        match self {
            Line::Model(_) | Line::Lead(_) | Line::Tools(_) => 21.,
            Line::Members(_) => 17.,
            Line::Mono(_) => 20.,
            Line::Muted(_) | Line::Hint(_) => 13.,
            Line::Text(text) => 15. * wrap_lines(text, inner, CHAR_11) as f32,
            Line::Quote(text) => 14. * wrap_lines(text, inner, CHAR_10).min(3) as f32,
            Line::Problem(text) => 12. + 15. * wrap_lines(text, inner - 26., CHAR_11) as f32,
            // The yellow note, then Install and "Use X instead".
            Line::TurnedOff { text, .. } => 12. + 15. * wrap_lines(text, inner - 32., CHAR_11) as f32 + BODY_GAP + 23.,
            Line::LiveStatus { .. } => 23.,
        }
    }
}

/// The footer: "can ask", "can be asked", or a member's "the Lead can ask"
/// above its head.
#[derive(Clone, Debug, PartialEq)]
pub struct Helper {
    pub label: String,
    pub top: bool,
}

/// A laid-out card.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub size: [f32; 2],
    pub title: String,
    /// Muted words after the title ("yes / no", "team").
    pub tag: Option<String>,
    pub color: NodeColor,
    /// Pin rows: the left and right slots (indexes into `ports`).
    pub rows: Vec<[Option<usize>; 2]>,
    pub lines: Vec<Line>,
    pub helper: Option<Helper>,
    pub ports: Vec<PortSlot>,
}

impl Card {
    /// The top of the pin block.
    pub fn pins_top(&self) -> f32 {
        let above = if self.helper.as_ref().is_some_and(|helper| helper.top) { HELPER_H } else { 0. };
        above + HEAD_H + 1.
    }

    /// The top of the body.
    pub fn body_top(&self) -> f32 {
        let pins = if self.rows.is_empty() { 0. } else { PINS_TOP + ROW_H * self.rows.len() as f32 + PINS_BOTTOM };
        self.pins_top() + pins
    }

    /// The slot a wire's end meets: a data input's own row for `wire`, the
    /// footer for "can ask" wires, a talk diamond for "can talk" wires, else
    /// the port's row.
    pub fn slot_for(&self, end: &PortId, wire: Option<&Wire>) -> Option<&PortSlot> {
        if let Some(wire) = wire {
            if is_talk(wire)
                && let Some(slot) = self.ports.iter().find(|slot| slot.side == Side::Talk)
            {
                return Some(slot);
            }
            if is_ask(wire)
                && let Some(slot) = self.ports.iter().find(|slot| slot.side == Side::Helper)
            {
                return Some(slot);
            }
            if let Some(slot) = self.ports.iter().find(|slot| slot.wire.as_ref() == Some(&wire.id)) {
                return Some(slot);
            }
        }
        self.ports
            .iter()
            .find(|slot| &slot.port.id == end && slot.wire.is_none() && !matches!(slot.side, Side::Helper | Side::Talk))
            .or_else(|| self.ports.iter().find(|slot| &slot.port.id == end))
    }

    /// Where a wire's end meets the card, in world units.
    pub fn anchor(&self, origin: Pos, end: &PortId, wire: Option<&Wire>) -> Option<Pos> {
        let slot = self.slot_for(end, wire)?;
        Some([origin[0] + slot.at[0], origin[1] + slot.at[1]])
    }

    /// Where a "can talk" wire meets the card: top or bottom diamond, whichever
    /// faces `toward` (and whether that's the top diamond).
    pub fn talk_anchor(&self, origin: Pos, toward: Pos) -> Option<(Pos, bool)> {
        let mut slots = self.ports.iter().filter(|slot| slot.side == Side::Talk);
        let first = slots.next()?;
        let second = slots.next();
        let chosen = match second {
            Some(bottom) if toward[1] > origin[1] + self.size[1] / 2. => (bottom, false),
            _ => (first, first.at[1] <= self.size[1] / 2.),
        };
        Some(([origin[0] + chosen.0.at[0], origin[1] + chosen.0.at[1]], chosen.1))
    }
}

/// What laying out a card needs beside the node.
pub struct CardCx<'a> {
    pub flow: &'a Flow,
    /// The graph the node is in.
    pub graph: &'a Graph,
    /// Inside a team: members say what they do and the lead's asks meet them on top.
    pub in_team: bool,
    /// Hovered, selected, or a wire is being dragged: "+ input" and "can ask" show.
    pub reveal: bool,
    /// A wire is being dragged: an agent's unwired request is offered too.
    pub connecting: bool,
    /// A "can talk" wire is being dragged: unwired talk diamonds show as targets.
    pub talking: bool,
    /// A wire lifted off by a drag: left out.
    pub lifted: Option<&'a WireId>,
}

/// A card's width by kind (the design's numbers).
pub fn node_width(kind: &NodeKind, in_team: bool) -> f32 {
    match kind {
        _ if kind.is_trigger() => 150.,
        NodeKind::Agent(_) if in_team => 220.,
        NodeKind::Agent(_) => 190.,
        NodeKind::TeamLead(_) => 230.,
        NodeKind::Swarm { .. } => 220.,
        NodeKind::SwarmInput => 160.,
        NodeKind::SwarmOutput { .. } => 180.,
        NodeKind::Branch { .. } if in_team => 180.,
        _ => 170.,
    }
}

/// The label a data input row shows for a wire: what the wire carries
/// (the source's output name), with the source's last word when two rows
/// would read the same ("answer A", "answer B").
pub fn input_labels(flow: &Flow, graph: &Graph, wires: &[&Wire]) -> Vec<String> {
    let base: Vec<String> = wires
        .iter()
        .map(|wire| {
            let from = graph.node(&wire.from.node);
            match from.and_then(|node| ports::find(&node.kind, &flow.swarms, &wire.from.port)) {
                Some(port) if port.ty == PortType::Work => "request".to_owned(),
                Some(port) => port.label,
                None => wire.from.port.as_str().to_owned(),
            }
        })
        .collect();
    base.iter()
        .zip(wires)
        .map(|(label, wire)| {
            if base.iter().filter(|other| *other == label).count() < 2 {
                return label.clone();
            }
            let source = graph.node(&wire.from.node).map(|node| node_title(&flow.swarms, node)).unwrap_or_default();
            let last = source.split_whitespace().last().unwrap_or("").to_owned();
            format!("{label} {last}")
        })
        .collect()
}

/// The label a port's row shows: exec inputs none, a trigger's or an
/// agent's task "request", a check's value "question".
pub fn port_label(kind: &NodeKind, port: &Port) -> String {
    match (port.ty, port.dir, port.id.as_str()) {
        (PortType::Exec, PortDir::In, _) => String::new(),
        // A Lead goes on when the team is done, as anything does: "then".
        (PortType::Exec, PortDir::Out, "then") if matches!(kind, NodeKind::TeamLead(_)) => "then".to_owned(),
        (PortType::Work | PortType::Task, ..) => "request".to_owned(),
        (_, _, "value") if matches!(kind, NodeKind::Branch { .. }) => "question".to_owned(),
        (_, _, "context") if matches!(kind, NodeKind::AskMeFirst { .. }) => "show".to_owned(),
        _ => port.label.clone(),
    }
}

fn pin_of(port: &Port) -> Pin {
    match port.ty {
        PortType::Exec => Pin::Exec,
        PortType::Work | PortType::Task => Pin::Dot(PinType::Text),
        PortType::Delegate => Pin::Ask,
        PortType::Talk => Pin::Talk,
        PortType::Data => Pin::Dot(port.pin.unwrap_or(PinType::Text)),
    }
}

/// Whether a card shows `port` (not counting data inputs, which get a row per wire).
fn shows(kind: &NodeKind, port: &Port, wired: bool, cx: &CardCx) -> bool {
    let reveal = cx.reveal;
    let id = port.id.as_str();
    match (kind, port.ty) {
        // Agents and teams: start and then always; the request while wired
        // (or offered to a dragged wire); the result always (it is what the node gives).
        (NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }, PortType::Exec) => true,
        (NodeKind::Agent(_) | NodeKind::TeamLead(_), PortType::Data) if id == "result" => true,
        (NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }, PortType::Task) => wired || cx.connecting,
        (_, PortType::Delegate | PortType::Talk) => false,
        // Run tests and Build: then and passed the design's way; yes / no
        // only for flows wired the old way.
        (NodeKind::RunTests { .. } | NodeKind::Build { .. }, _) if matches!(id, "then" | "passed") => true,
        (NodeKind::RunTests { .. } | NodeKind::Build { .. }, _) if matches!(id, "yes" | "no") => wired,
        (NodeKind::Branch { .. }, _) if id == "value" => true,
        // Optional outputs show on a hovered card (to drag from them, so
        // also while that drag runs); optional inputs only to a wire being dragged.
        _ => !port.optional || wired || if port.dir == PortDir::In { cx.connecting } else { reveal },
    }
}

/// Lay out `node`'s card.
pub fn card(cx: &CardCx, node: &Node) -> Card {
    let kind = &node.kind;
    let flow = cx.flow;
    let graph = cx.graph;
    let width = node_width(kind, cx.in_team);
    let live = |wire: &&Wire| Some(&wire.id) != cx.lifted;
    let wires_in: Vec<&Wire> = graph.wires.iter().filter(live).filter(|wire| wire.to.node == node.id).collect();
    let wires_out: Vec<&Wire> = graph.wires.iter().filter(live).filter(|wire| wire.from.node == node.id).collect();
    let wired = |port: &PortId| {
        wires_in.iter().any(|wire| &wire.to.port == port && !is_ask(wire))
            || wires_out.iter().any(|wire| &wire.from.port == port && !is_ask(wire))
    };

    let mut lefts: Vec<PortSlot> = Vec::new();
    let mut rights: Vec<PortSlot> = Vec::new();
    for port in ports::ports(kind, &flow.swarms) {
        match port.dir {
            PortDir::Side => {}
            PortDir::In if port.ty == PortType::Data && port.multi => {
                // A row per wire plugged in, then "+ input" while offered.
                let plugged: Vec<&Wire> = wires_in.iter().copied().filter(|wire| wire.to.port == port.id).collect();
                let labels = input_labels(flow, graph, &plugged);
                for (wire, label) in plugged.iter().zip(labels) {
                    let pin = Pin::Dot(source_pin(graph.node(&wire.from.node), &flow.swarms, &wire.from.port));
                    lefts.push(PortSlot { port: port.clone(), side: Side::Left, at: [0., 0.], wire: Some(wire.id.clone()), label, pin });
                }
                let named = matches!(kind, NodeKind::SwarmOutput { .. });
                if cx.connecting || (named && plugged.is_empty()) {
                    let label = if named { port.label.clone() } else { "+ input".to_owned() };
                    let pin = if named { Pin::Dot(PinType::Text) } else { Pin::Ring(PinType::Text) };
                    lefts.push(PortSlot { port: port.clone(), side: Side::Left, at: [0., 0.], wire: None, label, pin });
                }
            }
            PortDir::In => {
                if shows(kind, &port, wired(&port.id), cx) {
                    let label = port_label(kind, &port);
                    let pin = match (port.ty, port.pin) {
                        (PortType::Data, None) => {
                            let source = wires_in.iter().find(|wire| wire.to.port == port.id);
                            source.map_or(Pin::Ring(PinType::Text), |wire| {
                                Pin::Dot(source_pin(graph.node(&wire.from.node), &flow.swarms, &wire.from.port))
                            })
                        }
                        _ => pin_of(&port),
                    };
                    lefts.push(PortSlot { port, side: Side::Left, at: [0., 0.], wire: None, label, pin });
                }
            }
            PortDir::Out => {
                if shows(kind, &port, wired(&port.id), cx) {
                    let label = port_label(kind, &port);
                    let pin = pin_of(&port);
                    rights.push(PortSlot { port, side: Side::Right, at: [0., 0.], wire: None, label, pin });
                }
            }
        }
    }

    // The footer: who may ask whom (only agents/leads have an outgoing `hands` port;
    // Teams can be asked via `task` and peer-chat via `talk` diamonds).
    let can_ask_out = kind.agent().is_some();
    // A member's asks of another member show as chips, not the footer.
    let wire_ask = |wire: &Wire| is_ask(wire) && !(cx.in_team && member_ask(graph, wire));
    let asks = wires_out.iter().any(|wire| wire_ask(wire));
    let led = wires_in
        .iter()
        .any(|wire| is_ask(wire) && graph.node(&wire.from.node).is_some_and(|from| matches!(from.kind, NodeKind::TeamLead(_))));
    let asked = wires_in.iter().any(|wire| wire_ask(wire))
        || wires_out.iter().any(|wire| wire_ask(wire) && wire.ask.as_ref().is_some_and(|ask| ask.both_ways));
    let helper = if led {
        Some(Helper { label: "the Lead can ask".to_owned(), top: true })
    } else if asks {
        Some(Helper { label: "can ask".to_owned(), top: false })
    } else if asked {
        // When hovered or selected, agents also offer outgoing "can ask" from the footer.
        let label = if can_ask_out && cx.reveal { "can ask" } else { "can be asked" };
        Some(Helper { label: label.to_owned(), top: false })
    } else if can_ask_out && cx.reveal {
        Some(Helper { label: "can ask".to_owned(), top: false })
    } else {
        None
    };

    let lines = body_lines(cx, node);
    let inner = width - 2. * BODY_X;
    let rows_n = lefts.len().max(rights.len());
    let mut card = Card {
        size: [width, 0.],
        title: node_title(&flow.swarms, node),
        tag: tag(kind, graph, node),
        color: node_color(node),
        rows: Vec::with_capacity(rows_n),
        lines,
        helper,
        ports: Vec::new(),
    };
    let pins_top = card.pins_top();
    for row in 0..rows_n {
        let y = pins_top + PINS_TOP + row as f32 * ROW_H + ROW_H / 2.;
        let mut cells = [None, None];
        if let Some(mut slot) = lefts.get(row).cloned() {
            slot.at = [PIN_INSET, y];
            cells[0] = Some(card.ports.len());
            card.ports.push(slot);
        }
        if let Some(mut slot) = rights.get(row).cloned() {
            slot.at = [width - PIN_INSET, y];
            cells[1] = Some(card.ports.len());
            card.ports.push(slot);
        }
        card.rows.push(cells);
    }
    let body_top = card.body_top();
    let body: f32 = if card.lines.is_empty() {
        0.
    } else {
        BODY_TOP + card.lines.iter().map(|line| line.height(inner)).sum::<f32>() + BODY_GAP * (card.lines.len() - 1) as f32 + BODY_BOTTOM
    };
    let mut height = body_top + body;
    if let Some(helper) = &card.helper {
        let text = helper.label.chars().count() as f32 * CHAR_10;
        let x = width / 2. - (12. + 5. + text) / 2. + 6.;
        let (port_id, dir) = if asks || helper.label == "can ask" { ("hands", PortDir::Out) } else { ("task", PortDir::In) };
        let found = ports::find(kind, &flow.swarms, &PortId::new(port_id));
        if let Some(port) = found.filter(|port| port.dir == dir) {
            let y = if helper.top { HELPER_H / 2. } else { height + HELPER_H / 2. };
            card.ports.push(PortSlot { port, side: Side::Helper, at: [x, y], wire: None, label: helper.label.clone(), pin: Pin::Ask });
        }
        if !helper.top {
            height += HELPER_H;
        }
    }
    card.size = [width, (height + 1.).max(HEAD_H + 2.)];
    // "Can talk" diamonds sit on the top and bottom borders of agents and teams.
    let has_talk = wires_in.iter().any(|wire| is_talk(wire)) || wires_out.iter().any(|wire| is_talk(wire));
    if (has_talk || cx.reveal || cx.talking)
        && let Some(port) = ports::find(kind, &flow.swarms, &PortId::new("talk"))
    {
        let h = card.size[1];
        card.ports.push(PortSlot {
            port: port.clone(),
            side: Side::Talk,
            at: [width / 2., 0.],
            wire: None,
            label: "can talk".to_owned(),
            pin: Pin::Talk,
        });
        card.ports.push(PortSlot { port, side: Side::Talk, at: [width / 2., h], wire: None, label: "can talk".to_owned(), pin: Pin::Talk });
    }
    fit_title(&mut card);
    card
}

/// The wire a new one dropped on the data input `into` takes the place of:
/// the one on an input that takes a single wire. An input that takes
/// several (an agent's inputs) gets one more row instead, so no wire goes
/// without the user lifting it off.
pub fn replaced_by_drop(graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>, into: &PortRef) -> Option<WireId> {
    let port = graph.node(&into.node).and_then(|node| ports::find(&node.kind, swarms, &into.port))?;
    if port.multi {
        return None;
    }
    graph.wires.iter().find(|wire| &wire.to == into).map(|wire| wire.id.clone())
}

/// The muted words after a node's title.
fn tag(kind: &NodeKind, graph: &Graph, node: &Node) -> Option<String> {
    let waits = if matches!(kind, NodeKind::ReportToYou(_)) {
        0
    } else {
        let joined = dove_flow::validate::exec_join_count(graph, &node.id);
        if joined >= 2 {
            joined
        } else if !graph.nodes.iter().any(|n| n.kind.is_trigger() || matches!(n.kind, NodeKind::SwarmInput))
            && !graph.wires.iter().any(|w| w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
        {
            // Triggerless work-in-progress graph (upstream fork not wired yet).
            graph
                .wires
                .iter()
                .filter(|wire| {
                    wire.to.node == node.id && wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.from.port.as_str() == "then"
                })
                .map(|wire| &wire.to.port)
                .fold(BTreeMap::<&PortId, usize>::new(), |mut counts, port| {
                    *counts.entry(port).or_default() += 1;
                    counts
                })
                .into_values()
                .max()
                .unwrap_or(0)
        } else {
            0
        }
    };
    match waits {
        0 | 1 => {}
        2 => return Some("waits for both".to_owned()),
        n => return Some(format!("waits for all {n}")),
    }
    match kind {
        NodeKind::Branch { .. } => Some("yes / no".to_owned()),
        NodeKind::Swarm { .. } => Some("team".to_owned()),
        NodeKind::Agent(agent) if agent.limits.copies > 1 => Some(format!("up to {} at once", agent.limits.copies)),
        _ => None,
    }
}

fn body_lines(cx: &CardCx, node: &Node) -> Vec<Line> {
    let swarms = &cx.flow.swarms;
    let mut lines = Vec::new();
    match &node.kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
            let lead = matches!(node.kind, NodeKind::TeamLead(_));
            let purpose = agent.purpose.trim();
            if cx.in_team && !lead && !purpose.is_empty() {
                lines.push(Line::Text(purpose.to_owned()));
            }
            lines.push(Line::Model(agent.model.clone()));
            if cx.in_team && lead && !purpose.is_empty() {
                lines.push(Line::Text(purpose.to_owned()));
            }
            let mut chips = tool_chips(agent);
            if cx.in_team && !lead {
                chips.extend(
                    cx.graph
                        .wires
                        .iter()
                        .filter(|wire| wire.from.node == node.id && member_ask(cx.graph, wire))
                        .filter_map(|wire| cx.graph.node(&wire.to.node))
                        .map(|other| ToolChip::Asks(node_title(swarms, other))),
                );
            }
            if !chips.is_empty() {
                lines.push(Line::Tools(chips));
            } else {
                lines.push(Line::Muted("read-only · no tools".to_owned()));
            }
        }
        NodeKind::Swarm { swarm } => match swarms.get(swarm) {
            Some(def) => {
                let lead = swarm_lead(def).and_then(|lead| lead.kind.agent()).map(|agent| agent.model.clone()).unwrap_or_default();
                lines.push(Line::Lead(lead));
                let members: Vec<(String, NodeColor)> =
                    swarm_members(def).iter().map(|member| (node_title(swarms, member), node_color(member))).collect();
                if !members.is_empty() {
                    lines.push(Line::Members(members));
                }
                lines.push(Line::Hint("Double-click to open".to_owned()));
            }
            None => lines.push(Line::Muted("This team is missing".to_owned())),
        },
        NodeKind::SwarmInput => lines.push(Line::Muted("What the team node gets".to_owned())),
        NodeKind::SwarmOutput { .. } => lines.push(Line::Muted("What the team node returns".to_owned())),
        NodeKind::Branch { condition: Condition::Judge { question, model } } => {
            lines.push(Line::Model(model.clone()));
            if !question.trim().is_empty() {
                lines.push(Line::Quote(format!("“{}”", question.trim())));
            }
        }
        NodeKind::Branch { condition } => lines.push(Line::Muted(condition_text(condition))),
        NodeKind::Parallel { lanes } => lines.push(Line::Muted(format!("{lanes} at once"))),
        NodeKind::WaitForAll { inputs } => lines.push(Line::Muted(format!("Waits for {inputs}"))),
        NodeKind::LoopUntil { condition, max_rounds } => {
            lines.push(Line::Muted(format!("{} · up to {max_rounds}", condition_text(condition))));
        }
        NodeKind::AskMeFirst { question, .. } => {
            let question = question.trim();
            lines.push(Line::Quote(if question.is_empty() { "Ask before going on".to_owned() } else { format!("“{question}”") }));
        }
        NodeKind::RunCommand { command, .. } => {
            lines.push(Line::Mono(if command.trim().is_empty() { "no command yet".to_owned() } else { command.clone() }));
        }
        NodeKind::RunTests { filter, command, .. } => {
            let set = |text: &Option<String>| text.as_deref().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned);
            lines.push(Line::Mono(set(command).or_else(|| set(filter)).unwrap_or_else(|| "every test".to_owned())));
        }
        NodeKind::Build { check_only, .. } => lines.push(Line::Mono(if *check_only { "check" } else { "build" }.to_owned())),
        NodeKind::Commit { message, push } => {
            let message = match message {
                CommitMessage::Written => "Message written from the changes".to_owned(),
                CommitMessage::Template { text } => text.clone(),
            };
            lines.push(Line::Muted(if *push { format!("{message} · push") } else { message }));
        }
        NodeKind::OpenPullRequest { title, draft } => {
            let title = if title.trim().is_empty() { "Title from the changes".to_owned() } else { title.trim().to_owned() };
            lines.push(Line::Muted(if *draft { format!("Draft · {title}") } else { title }));
        }
        NodeKind::McpTool { server, tool, .. } => {
            lines.push(Line::Mono(match (server.is_empty(), tool.is_empty()) {
                (true, _) => "pick a tool".to_owned(),
                (false, true) => server.clone(),
                (false, false) => format!("{server} · {tool}"),
            }));
        }
        NodeKind::OnPrompt => lines.push(Line::Muted("When you pick this flow".to_owned())),
        NodeKind::OnPrComment { filter } => lines.push(Line::Muted(pr_filter_text(filter))),
        NodeKind::OnFileSave { pattern, .. } => {
            lines.push(Line::Mono(if pattern.trim().is_empty() { "no pattern yet".to_owned() } else { pattern.clone() }));
        }
        NodeKind::OnSchedule { schedule } => lines.push(Line::Muted(schedule_text(schedule))),
        NodeKind::OnMerge { branch } => lines.push(Line::Muted(match branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(branch) => format!("Merged into {branch}"),
            None => "Merged into the main branch".to_owned(),
        })),
        NodeKind::OnIssue { label } => lines.push(Line::Muted(match label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
            Some(label) => format!("New issues labelled {label}"),
            None => "Every new issue".to_owned(),
        })),
        NodeKind::OnPullRequest { branch } => lines.push(Line::Muted(match branch.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(branch) => format!("A pull request into {branch}"),
            None => "Every new pull request".to_owned(),
        })),
        NodeKind::ReportToYou(report) => {
            let places: Vec<String> = report.destinations.iter().filter(|d| d.enabled).map(|d| title_case(&d.server)).collect();
            lines.push(Line::Muted(if places.is_empty() {
                "In the task's chat".to_owned()
            } else {
                format!("In the task's chat · {}", places.join(" · "))
            }));
        }
    }
    lines
}

/// Widen `card` (up to 320) so its title and tag read in full; right-hand
/// pins move with it.
pub fn fit_title(card: &mut Card) {
    let tag = card.tag.as_ref().map_or(0., |tag| 7. + tag.chars().count() as f32 * CHAR_10 + 12.);
    let needed = 8. + 15. + 7. + card.title.chars().count() as f32 * TITLE_CHAR + tag + 8.;
    let width = card.size[0].max(needed.min(320.)).ceil();
    if width <= card.size[0] {
        return;
    }
    let grow = width - card.size[0];
    for slot in &mut card.ports {
        match slot.side {
            Side::Right => slot.at[0] = width - PIN_INSET,
            Side::Helper | Side::Talk => slot.at[0] += grow / 2.,
            Side::Left => {}
        }
    }
    card.size[0] = width;
}

/// Put a problem in red at the top of `card`'s body (the card grows; its
/// footer moves down with it).
pub fn add_problem(card: &mut Card, problem: String) {
    let inner = card.size[0] - 2. * BODY_X;
    let line = Line::Problem(problem);
    let grow = line.height(inner) + if card.lines.is_empty() { BODY_TOP + BODY_BOTTOM } else { BODY_GAP };
    card.lines.insert(0, line);
    grow_body(card, grow);
}

/// Append a live run status strip to `card`'s body (growing the card cleanly).
pub fn add_live_status(card: &mut Card, text: String, right: Option<String>, tone: LiveTone) {
    let inner = card.size[0] - 2. * BODY_X;
    let line = Line::LiveStatus { text, right, tone };
    let grow = line.height(inner) + if card.lines.is_empty() { BODY_TOP + BODY_BOTTOM } else { BODY_GAP };
    card.lines.push(line);
    grow_body(card, grow);
}

/// The card's body grew by `grow` (negative: shrank): so does the card, and
/// its footer moves with it.
fn grow_body(card: &mut Card, grow: f32) {
    card.size[1] += grow;
    for slot in &mut card.ports {
        let bottom_helper = slot.side == Side::Helper && !card.helper.as_ref().is_some_and(|helper| helper.top);
        let bottom_talk = slot.side == Side::Talk && slot.at[1] > 1.;
        if bottom_helper || bottom_talk {
            slot.at[1] += grow;
        }
    }
}

/// The MCP server a node needs that isn't among `installed`: an MCP tool's
/// server, else the first server an agent is granted.
pub fn missing_server<'a>(kind: &'a NodeKind, installed: &[String]) -> Option<&'a str> {
    let missing = |server: &&String| !server.is_empty() && !installed.contains(server);
    match kind {
        NodeKind::McpTool { server, .. } => Some(server).filter(missing).map(String::as_str),
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => match &agent.tools.mcp {
            McpGrants::Some(map) => map.keys().find(missing).map(String::as_str),
            McpGrants::All => None,
        },
        _ => None,
    }
}

/// An installed server a node can use in place of the missing one. An MCP
/// tool node: one with a tool of the same name, else one whose tool starts
/// with the same word (`decompile_function` → `decompile`), and that tool.
/// An agent (no tool, `""`): one with a tool matching a tool it may use
/// there, or for "every tool" one whose tool's first word begins a word of
/// its role or purpose ("Decompiles in IDA" → `decompile`), as 160509's
/// Decompiler is offered IDA. `tools`: each installed server and its tools.
pub fn instead(kind: &NodeKind, tools: &[(String, Vec<String>)]) -> Option<(String, String)> {
    let word = |name: &str| name.split(['_', '-', '.']).next().unwrap_or_default().to_ascii_lowercase();
    let matching = |missing: &str, tool: &str| -> Option<(String, String)> {
        let others = || tools.iter().filter(|(name, _)| name != missing);
        if let Some((name, _)) = others().find(|(_, list)| list.iter().any(|other| other == tool)) {
            return Some((name.clone(), tool.to_owned()));
        }
        let wanted = word(tool);
        if wanted.is_empty() {
            return None;
        }
        others().find_map(|(name, list)| list.iter().find(|other| word(other) == wanted).map(|other| (name.clone(), other.clone())))
    };
    match kind {
        NodeKind::McpTool { server, tool, .. } => matching(server, tool),
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
            let installed: Vec<String> = tools.iter().map(|(name, _)| name.clone()).collect();
            let missing = missing_server(kind, &installed)?;
            let McpGrants::Some(grants) = &agent.tools.mcp else { return None };
            let server = match grants.get(missing)? {
                dove_flow::model::McpGrant::Only(listed) => listed.iter().find_map(|tool| matching(missing, tool))?.0,
                dove_flow::model::McpGrant::All => {
                    let words: Vec<String> = format!("{} {}", agent.role, agent.purpose)
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|part| part.len() > 3)
                        .map(str::to_lowercase)
                        .collect();
                    tools
                        .iter()
                        .filter(|(name, _)| name != missing && !grants.contains_key(name))
                        .find(|(_, list)| {
                            list.iter()
                                .map(|tool| word(tool))
                                .any(|first| first.len() > 3 && words.iter().any(|said| said.starts_with(&first)))
                        })?
                        .0
                        .clone()
                }
            };
            Some((server, String::new()))
        }
        _ => None,
    }
}

/// A server's name as a card says it: `ida` → IDA, `ghidra` → Ghidra.
pub fn server_title(server: &str) -> String {
    if server.chars().count() <= 3 {
        return server.to_uppercase();
    }
    let mut chars = server.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// A node turned off because `server` isn't installed (sheet 160509, "A
/// tool it needs is missing"): its body is only the note, with Install and
/// the server to use instead.
pub fn add_turned_off(card: &mut Card, server: &str, instead: Option<&str>) {
    let inner = card.size[0] - 2. * BODY_X;
    if !card.lines.is_empty() {
        let body: f32 = card.lines.iter().map(|line| line.height(inner)).sum::<f32>() + BODY_GAP * (card.lines.len() - 1) as f32;
        card.lines.clear();
        grow_body(card, -(body + BODY_TOP + BODY_BOTTOM));
    }
    let line = Line::TurnedOff {
        text: format!("Turned off: the {} MCP server isn't installed.", server_title(server)),
        instead: instead.map(server_title),
    };
    let grow = line.height(inner) + BODY_TOP + BODY_BOTTOM;
    card.lines.insert(0, line);
    grow_body(card, grow);
}

pub fn node_rect(node: &Node, card: &Card) -> Rect {
    Rect { x: node.at[0], y: node.at[1], w: card.size[0], h: card.size[1] }
}

/// Every card of `graph`, laid out as it rests (nothing revealed).
pub fn cards(flow: &Flow, graph: &Graph, in_team: bool) -> Vec<(Node, Card)> {
    graph
        .nodes
        .iter()
        .map(|node| {
            let cx = CardCx { flow, graph, in_team, reveal: false, connecting: false, talking: false, lifted: None };
            (node.clone(), card(&cx, node))
        })
        .collect()
}

/// The size `node` rests at wherever it is in `flow` (making and opening a
/// team place its cards by it).
pub fn card_size(flow: &Flow, node: &Node) -> [f32; 2] {
    let in_team = flow.graph.node(&node.id).is_none_or(|found| found != node);
    let graph = std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .find(|graph| graph.node(&node.id).is_some_and(|found| found == node));
    match graph {
        Some(graph) => card(&CardCx { flow, graph, in_team, reveal: false, connecting: false, talking: false, lifted: None }, node).size,
        None => [node_width(&node.kind, in_team), HEAD_H + PINS_TOP + PINS_BOTTOM + 2. * ROW_H],
    }
}

// Wire paths.

/// One cubic segment: start, two controls, end.
pub type Cubic = [Pos; 4];

/// A wire as drawn: its segments and where its label pill sits.
#[derive(Clone, Debug, PartialEq)]
pub struct WirePath {
    pub segments: Vec<Cubic>,
    /// The label pill's centre.
    pub label_at: Pos,
}

fn lerp(a: Pos, b: Pos, t: f32) -> Pos {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

/// A straight segment as a cubic.
fn line(a: Pos, b: Pos) -> Cubic {
    [a, lerp(a, b, 1. / 3.), lerp(a, b, 2. / 3.), b]
}

pub fn eval(c: &Cubic, t: f32) -> Pos {
    let u = 1. - t;
    let (a, b, cc, d) = (u * u * u, 3. * u * u * t, 3. * u * t * t, t * t * t);
    [a * c[0][0] + b * c[1][0] + cc * c[2][0] + d * c[3][0], a * c[0][1] + b * c[1][1] + cc * c[2][1] + d * c[3][1]]
}

/// A horizontal S-curve from an output to an input.
pub fn s_curve(from: Pos, to: Pos) -> Cubic {
    let bend = ((to[0] - from[0]).abs() / 2.).clamp(24., 120.);
    [from, [from[0] + bend, from[1]], [to[0] - bend, to[1]], to]
}

/// A polyline with rounded corners, as cubics.
pub fn rounded(points: &[Pos], radius: f32) -> Vec<Cubic> {
    let mut out = Vec::new();
    if points.len() < 2 {
        return out;
    }
    let mut start = points[0];
    for i in 1..points.len() - 1 {
        let (prev, at, next) = (points[i - 1], points[i], points[i + 1]);
        let into = ((at[0] - prev[0]).abs() + (at[1] - prev[1]).abs()).max(0.01);
        let out_len = ((next[0] - at[0]).abs() + (next[1] - at[1]).abs()).max(0.01);
        let r = radius.min(into / 2.).min(out_len / 2.);
        let a = lerp(at, prev, r / into);
        let b = lerp(at, next, r / out_len);
        out.push(line(start, a));
        // A quarter turn: both controls pulled toward the corner.
        out.push([a, lerp(a, at, 0.55), lerp(b, at, 0.55), b]);
        start = b;
    }
    out.push(line(start, points[points.len() - 1]));
    out
}

/// The midpoint of a path, by its segments' polygon length.
fn midpoint(segments: &[Cubic]) -> Pos {
    let lengths: Vec<f32> = segments.iter().map(|c| ((c[3][0] - c[0][0]).powi(2) + (c[3][1] - c[0][1]).powi(2)).sqrt()).collect();
    let total: f32 = lengths.iter().sum();
    let mut left = total / 2.;
    for (segment, length) in segments.iter().zip(&lengths) {
        if left <= *length && *length > 0. {
            return eval(segment, left / length);
        }
        left -= length;
    }
    segments.last().map_or([0., 0.], |c| c[3])
}

/// The route of a wire from an output pin at `from` (on a card `from_rect`)
/// to an input pin at `to` (on `to_rect`): an S-curve when it runs forward;
/// otherwise out to the right, along a lane between (or above) the two
/// cards, and into the input from its left, with rounded corners. A
/// `loop_back` (a retry) always takes the lane above both cards.
pub fn route(from: Pos, to: Pos, from_rect: Rect, to_rect: Rect, loop_back: bool) -> WirePath {
    if !loop_back && to[0] >= from[0] + 2. * ROUTE_OUT {
        let curve = s_curve(from, to);
        return WirePath { label_at: eval(&curve, 0.5), segments: vec![curve] };
    }
    let out_x = from_rect.right().max(from[0]) + ROUTE_OUT;
    let in_x = to_rect.x.min(to[0]) - ROUTE_OUT;
    let lane = if loop_back {
        from_rect.y.min(to_rect.y) - LOOP_RISE
    } else if to_rect.y > from_rect.bottom() + 8. {
        (from_rect.bottom() + to_rect.y) / 2.
    } else if to_rect.bottom() < from_rect.y - 8. {
        (to_rect.bottom() + from_rect.y) / 2.
    } else {
        // Back to a node on the same row without being a loop (data going
        // back): under both, so it never hides a loop drawn over the top.
        from_rect.bottom().max(to_rect.bottom()) + LOOP_RISE
    };
    let points = [from, [out_x, from[1]], [out_x, lane], [in_x, lane], [in_x, to[1]], to];
    let segments = rounded(&points, ROUTE_RADIUS);
    WirePath { label_at: [(out_x + in_x) / 2., lane], segments }
}

/// A wire through its reroute dots: S-curves dot to dot.
pub fn through(from: Pos, via: &[Pos], to: Pos) -> WirePath {
    let mut points = vec![from];
    points.extend_from_slice(via);
    points.push(to);
    let segments: Vec<Cubic> = points.windows(2).map(|pair| s_curve(pair[0], pair[1])).collect();
    WirePath { label_at: midpoint(&segments), segments }
}

/// A "can ask" wire between two footers: a curve sagging below both (or,
/// from a lead to a member's top, a vertical S).
pub fn ask_path(from: Pos, to: Pos, to_top: bool) -> WirePath {
    let curve = if to_top {
        let mid = (from[1] + to[1]) / 2.;
        [from, [from[0], mid], [to[0], mid], to]
    } else {
        let sag = 30. + (from[0] - to[0]).abs() * 0.08;
        let low = from[1].max(to[1]) + sag;
        [from, [from[0], low], [to[0], low], to]
    };
    WirePath { label_at: eval(&curve, 0.5), segments: vec![curve] }
}

/// A "can talk" wire between two top/bottom diamonds.
pub fn talk_path(from: Pos, to: Pos, from_top: bool, to_top: bool) -> WirePath {
    let dir_a = if from_top { -1. } else { 1. };
    let dir_b = if to_top { -1. } else { 1. };
    let curve = if from_top == to_top {
        let lift = 34. + (from[0] - to[0]).abs() * 0.1;
        let edge = if from_top { from[1].min(to[1]) - lift } else { from[1].max(to[1]) + lift };
        [from, [from[0], edge], [to[0], edge], to]
    } else {
        let bend = ((to[1] - from[1]).abs() / 2.).clamp(28., 110.);
        [from, [from[0], from[1] + dir_a * bend], [to[0], to[1] + dir_b * bend], to]
    };
    WirePath { label_at: eval(&curve, 0.5), segments: vec![curve] }
}

/// A "can talk" self-loop above a card's top diamond (copies of one agent talking to each other).
pub fn talk_self_path(top: Pos) -> WirePath {
    let left = [top[0] - 46., top[1] - 46.];
    let right = [top[0] + 46., top[1] - 46.];
    let curve = [top, left, right, top];
    WirePath { label_at: eval(&curve, 0.5), segments: vec![curve] }
}

/// The ghost of a wire being dragged from `fixed` to the pointer.
pub fn ghost(fixed: Pos, loose: Pos, from_input: bool) -> WirePath {
    let curve = if from_input { s_curve(loose, fixed) } else { s_curve(fixed, loose) };
    WirePath { label_at: eval(&curve, 0.5), segments: vec![curve] }
}

/// `WIRE_SAMPLES` points per segment along the path.
pub fn sample(path: &WirePath) -> Vec<Pos> {
    let mut points = Vec::with_capacity(path.segments.len() * WIRE_SAMPLES + 1);
    for (ix, segment) in path.segments.iter().enumerate() {
        let start = if ix == 0 { 0 } else { 1 };
        for step in start..=WIRE_SAMPLES {
            points.push(eval(segment, step as f32 / WIRE_SAMPLES as f32));
        }
    }
    points
}

fn distance_to_segment(p: Pos, a: Pos, b: Pos) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0. { 0. } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0., 1.) };
    let (x, y) = (a[0] + t * dx, a[1] + t * dy);
    ((p[0] - x).powi(2) + (p[1] - y).powi(2)).sqrt()
}

/// The distance from `p` to the sampled path (world units), and where along
/// it (0..1 of its samples) the nearest point is.
pub fn distance(path: &WirePath, p: Pos) -> f32 {
    let points = sample(path);
    points.windows(2).map(|pair| distance_to_segment(p, pair[0], pair[1])).fold(f32::MAX, f32::min)
}

// Fitting.

/// Why a data wire can't go from an output of type `given` (`from_label`)
/// to an input row that takes `taken` (`to_label`), and where it could go
/// instead (`rows`: the target node's input rows and what they take).
pub fn refusal(from_label: &str, given: PinType, to_label: &str, taken: PinType, rows: &[(String, PinType)]) -> Option<[String; 2]> {
    if given == taken {
        return None;
    }
    let why = format!("{to_label} takes {}. {from_label} is {}.", taken.word(), given.word());
    let fits: Vec<&str> = rows.iter().filter(|(label, ty)| *ty == given && label != to_label).map(|(label, _)| label.as_str()).collect();
    let instead = match (fits.first(), given) {
        (Some(row), PinType::YesNo) => format!("Plug it into {row}, or use a Check to choose a path."),
        (Some(row), _) => format!("Plug it into {row}."),
        (None, PinType::YesNo) => "Use a Check to choose a path.".to_owned(),
        (None, _) => "Plug it into + input to add it as one more.".to_owned(),
    };
    Some([why, instead])
}

#[cfg(test)]
mod tests;
