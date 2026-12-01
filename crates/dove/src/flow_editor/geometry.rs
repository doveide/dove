//! Where everything on the flow canvas is, in world units (px at 100 %):
//! node cards and their rows, port anchors, wire curves and their label
//! anchors, hit tests, the viewport and the level of detail. Pure, so card
//! heights are known in the frame they change in (wires never lag a frame
//! behind their nodes) and everything here is unit-tested.
//!
//! A card's height comes from its kind and fields, never from measuring
//! text: a header, the kind's body lines, then one row per port pair
//! (inputs on the left edge, outputs on the right). Optional ports (an
//! agent's `start`, `hands`, `result`, `talk`…) take a row only while wired,
//! or while revealed (the node is hovered, or a connect drag is going on).

use std::collections::BTreeMap;

use dove_flow::model::{
    CommitMessage, Condition, Effort, Flow, McpGrants, Node, NodeKind, PortId, PrCommentFilter, Schedule, Swarm, SwarmId,
    WireKind,
};
use dove_flow::ports::{self, Port, PortDir, PortType};

use crate::viewport_math;

pub type Pos = [f32; 2];

pub const NODE_W: f32 = 168.;
/// A Swarm card (flock-flow-swarms-live.png).
pub const SWARM_W: f32 = 248.;
pub const HEADER_H: f32 = 34.;
pub const ROW_H: f32 = 21.;
/// A body line holding the mono model chip.
pub const CHIP_ROW_H: f32 = 22.;
pub const BODY_PAD: f32 = 6.;
pub const PORT_R: f32 = 4.5;
/// Half the diagonal of a can-talk diamond.
pub const DIAMOND: f32 = 7.;
/// The exec triangle: its length along the wire and its half height.
pub const TRIANGLE_LEN: f32 = 9.;
pub const TRIANGLE_HALF: f32 = 5.5;
pub const GRID: f32 = 24.;
/// Every this many grid lines is a stronger one.
pub const GRID_MAJOR: i32 = 5;
pub const RADIUS: f32 = 10.;
/// Moves snap to this; Alt turns it off.
pub const SNAP: f32 = 8.;

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 2.;
/// The stops Ctrl+= / Ctrl+- and the zoom control step through.
pub const ZOOM_STEPS: [f32; 10] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1., 1.25, 1.5, 2.];
/// Below this a card draws its header and ports only; below the second, only its header bar.
pub const LOD_PORTS: f32 = 0.3;
pub const LOD_HEADER: f32 = 0.2;

/// A port is hit within this many screen px of its anchor; a wire within this.
pub const PORT_HIT: f32 = 9.;
pub const WIRE_HIT: f32 = 6.;
/// Segments a wire is sampled in for hit tests.
pub const WIRE_SAMPLES: usize = 24;

/// How the space around a fitted graph is kept, in screen px.
pub const FIT_MARGIN: f32 = 48.;

/// The retry arc: how far above the higher of its two nodes it runs, and
/// its corners' radius.
pub const RETRY_RISE: f32 = 44.;
pub const RETRY_RADIUS: f32 = 22.;
/// How far a retry arc runs out sideways from its two ports.
pub const RETRY_OUT: f32 = 22.;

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

    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Rect { x, y, w: self.right().max(other.right()) - x, h: self.bottom().max(other.bottom()) - y }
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
    pub fn to_screen(&self, p: Pos) -> Pos {
        [self.pan[0] + p[0] * self.zoom, self.pan[1] + p[1] * self.zoom]
    }

    /// A canvas-local screen point in world units.
    pub fn to_world(&self, s: Pos) -> Pos {
        [(s[0] - self.pan[0]) / self.zoom, (s[1] - self.pan[1]) / self.zoom]
    }

    /// Zoomed to `zoom` (clamped), keeping the world point under `anchor`
    /// (canvas-local screen px) where it is.
    pub fn zoom_about(&self, zoom: f32, anchor: Pos) -> Viewport {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let pan = viewport_math::pan_for_zoom(
            gpui_kit::point(self.pan[0], self.pan[1]),
            gpui_kit::point(anchor[0], anchor[1]),
            self.zoom,
            zoom,
        );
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
    /// Header and ports, no body text.
    Ports,
    /// Only the coloured header bar.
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

// Cards.

/// The palette group a kind belongs to: its header tint and glyph colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Agent,
    Control,
    Tool,
    Trigger,
    Output,
}

pub fn group(kind: &NodeKind) -> Group {
    match kind {
        NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } => Group::Agent,
        NodeKind::SwarmInput | NodeKind::SwarmOutput { .. } => Group::Trigger,
        // Checks that answer yes or no read as flow control (the design's
        // "Tests pass?" card); commands that just run are tools.
        NodeKind::Branch { .. }
        | NodeKind::Parallel { .. }
        | NodeKind::WaitForAll { .. }
        | NodeKind::LoopUntil { .. }
        | NodeKind::AskMeFirst { .. }
        | NodeKind::RunTests { .. }
        | NodeKind::Build { .. } => Group::Control,
        NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::McpTool { .. } => Group::Tool,
        NodeKind::OnPrompt | NodeKind::OnPrComment { .. } | NodeKind::OnFileSave { .. } | NodeKind::OnSchedule { .. } => {
            Group::Trigger
        }
        NodeKind::ReportToYou(_) => Group::Output,
    }
}

/// One line of a card's body.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// The mono model chip ("claude-opus-5-5").
    Chip(String),
    /// Secondary text ("high · plans the work").
    Muted(String),
    /// Mono text ("ctest", "*.rs").
    Mono(String),
    /// Faint mono ("ida · terminal").
    Dim(String),
    /// A hint at the card's foot ("Double-click to open").
    Hint(String),
    /// The live view's progress bar (done of total).
    Progress(u32, u32),
}

/// The progress bar's row.
pub const PROGRESS_ROW_H: f32 = 12.;

impl Line {
    pub fn height(&self) -> f32 {
        match self {
            Line::Chip(_) => CHIP_ROW_H,
            Line::Progress(..) => PROGRESS_ROW_H,
            _ => ROW_H,
        }
    }
}

/// Which way a port faces on its card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    /// A can-talk diamond: top and bottom centre.
    Talk,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PortSlot {
    pub port: Port,
    pub side: Side,
    /// From the card's top left; for a talk port, the top diamond.
    pub at: Pos,
}

/// A laid-out card: its size, body lines, port rows (indexes into `ports`).
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub size: [f32; 2],
    pub title: String,
    pub lines: Vec<Line>,
    pub rows: Vec<[Option<usize>; 2]>,
    pub ports: Vec<PortSlot>,
}

impl Card {
    pub fn port(&self, id: &PortId) -> Option<&PortSlot> {
        self.ports.iter().find(|slot| &slot.port.id == id)
    }

    /// Where a wire meets `id`: on the card edge for a row port; for a
    /// talk port the top or bottom diamond, whichever faces `toward`.
    pub fn anchor(&self, origin: Pos, id: &PortId, toward: Option<Pos>) -> Option<Pos> {
        let slot = self.port(id)?;
        let top = [origin[0] + slot.at[0], origin[1] + slot.at[1]];
        if slot.side != Side::Talk {
            return Some(top);
        }
        let bottom = [top[0], origin[1] + self.size[1]];
        Some(match toward {
            Some(other) if other[1] > origin[1] + self.size[1] / 2. => bottom,
            _ => top,
        })
    }
}

/// The model as a card shows it: the id without its provider and effort
/// suffix ("claude-opus-5-5"), a role selector as is, blank as the parent's.
pub fn model_label(selector: &str) -> String {
    let selector = selector.trim();
    if selector.is_empty() {
        return "parent's model".to_owned();
    }
    let first = selector.split(',').next().unwrap_or(selector);
    let without_effort = match first.rsplit_once(':') {
        Some((head, tail)) if effort_from(tail).is_some() || tail == "off" || tail == "minimal" => head,
        _ => first,
    };
    if without_effort.starts_with('@') {
        return without_effort.to_owned();
    }
    without_effort.rsplit_once('/').map_or(without_effort, |(_, id)| id).to_owned()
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

pub fn effort_word(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

/// An agent's effort as set, else its selector's suffix.
pub fn agent_effort(agent: &dove_flow::model::AgentNode) -> Option<Effort> {
    agent.effort.or_else(|| agent.model.rsplit_once(':').and_then(|(_, suffix)| effort_from(suffix)))
}

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The builtin grants' names as cards and chips write them.
pub fn builtin_word(builtin: dove_flow::model::Builtin) -> &'static str {
    use dove_flow::model::Builtin::*;
    match builtin {
        Terminal => "terminal",
        EditFiles => "edit files",
        Debugger => "debugger",
        Browser => "browser",
        Computer => "computer",
        Web => "web",
    }
}

/// "ida · terminal · web": MCP servers, then built-ins.
pub fn tools_line(agent: &dove_flow::model::AgentNode) -> Option<String> {
    let mut words: Vec<String> = match &agent.tools.mcp {
        McpGrants::All => vec!["all mcp".to_owned()],
        McpGrants::Some(servers) => servers.keys().map(|server| server.to_lowercase()).collect(),
    };
    words.extend(agent.tools.builtin.iter().map(|builtin| builtin_word(*builtin).to_owned()));
    if words.is_empty() {
        return agent.definition.as_ref().map(|definition| format!("based on {definition}"));
    }
    Some(words.join(" · "))
}

pub fn condition_text(condition: &Condition) -> String {
    match condition {
        Condition::Passed => "passed".to_owned(),
        Condition::Contains { text } => format!("contains “{text}”"),
        Condition::Field { path, equals } => {
            let value = equals.as_str().map_or_else(|| equals.to_string(), str::to_owned);
            format!("{path} = {value}")
        }
        Condition::Judge { question } => question.clone(),
    }
}

pub fn schedule_text(schedule: &Schedule) -> String {
    match schedule {
        Schedule::EveryMinutes { minutes } if *minutes == 60 => "every hour".to_owned(),
        Schedule::EveryMinutes { minutes } => format!("every {minutes} min"),
        Schedule::Daily { at } => format!("daily at {at}"),
        Schedule::Weekdays { at } => format!("weekdays at {at}"),
    }
}

pub fn pr_filter_text(filter: &PrCommentFilter) -> String {
    match filter {
        PrCommentFilter::Mentions => "comments that mention @flock".to_owned(),
        PrCommentFilter::Any => "every review comment".to_owned(),
        PrCommentFilter::Label { label } => format!("PRs labelled {label}"),
    }
}

/// The title a card's header shows.
pub fn title(flow_swarms: &BTreeMap<SwarmId, Swarm>, kind: &NodeKind) -> String {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) if !agent.role.trim().is_empty() => agent.role.clone(),
        NodeKind::Swarm { swarm } => flow_swarms.get(swarm).map_or_else(|| "Swarm".to_owned(), |swarm| swarm.name.clone()),
        NodeKind::RunCommand { title, .. }
        | NodeKind::RunTests { title, .. }
        | NodeKind::Build { title, .. }
        | NodeKind::McpTool { title, .. }
            if !title.trim().is_empty() =>
        {
            title.clone()
        }
        kind => super::edit::kind_name(kind).to_owned(),
    }
}

/// A swarm's lead: the first agent its input hands work (or runs) to.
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

fn body_lines(swarms: &BTreeMap<SwarmId, Swarm>, kind: &NodeKind) -> Vec<Line> {
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
            let mut lines = vec![Line::Chip(model_label(&agent.model))];
            let purpose = lower_first(agent.purpose.trim());
            let effort = agent_effort(agent).map(effort_word);
            let muted = match (effort, purpose.is_empty()) {
                (Some(effort), false) => format!("{effort} · {purpose}"),
                (Some(effort), true) => effort.to_owned(),
                (None, false) => purpose,
                (None, true) => "no purpose yet".to_owned(),
            };
            lines.push(Line::Muted(muted));
            if let Some(tools) = tools_line(agent) {
                lines.push(Line::Dim(tools));
            }
            lines
        }
        NodeKind::Swarm { swarm } => {
            let Some(def) = swarms.get(swarm) else { return vec![Line::Muted("missing swarm".to_owned())] };
            let lead = swarm_lead(def);
            let mut chip = vec!["lead".to_owned()];
            if let Some(agent) = lead.and_then(|lead| lead.kind.agent()) {
                chip.push(model_label(&agent.model));
                if let Some(effort) = agent_effort(agent) {
                    chip.push(effort_word(effort).to_owned());
                }
            }
            let members: Vec<String> = def
                .graph
                .nodes
                .iter()
                .filter(|node| Some(&node.id) != lead.map(|lead| &lead.id))
                .filter_map(|node| match &node.kind {
                    NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                        let role = lower_first(&agent.role);
                        let plural = if agent.limits.copies > 1 && !role.ends_with('s') { "s" } else { "" };
                        Some(format!("×{} {role}{plural}", agent.limits.copies))
                    }
                    NodeKind::Swarm { swarm } => swarms.get(swarm).map(|inner| lower_first(&inner.name)),
                    _ => None,
                })
                .collect();
            let mut lines = vec![Line::Chip(chip.join(" · "))];
            if !members.is_empty() {
                lines.push(Line::Muted(members.join(" · ")));
            }
            lines.push(Line::Hint("Double-click to open".to_owned()));
            lines
        }
        NodeKind::SwarmInput => vec![Line::Muted("the swarm's task".to_owned())],
        NodeKind::SwarmOutput { .. } => Vec::new(),
        NodeKind::Branch { condition } => vec![Line::Muted(condition_text(condition))],
        NodeKind::Parallel { lanes } => {
            vec![Line::Muted(if *lanes == 2 { "Both at once".to_owned() } else { format!("All {lanes} at once") })]
        }
        NodeKind::WaitForAll { inputs } => vec![Line::Muted(format!("Waits for {inputs}"))],
        NodeKind::LoopUntil { condition, max_rounds } => {
            vec![Line::Muted(format!("{} · up to {max_rounds}", condition_text(condition)))]
        }
        NodeKind::AskMeFirst { question } => {
            vec![Line::Muted(if question.trim().is_empty() { "Ask before going on".to_owned() } else { question.clone() })]
        }
        NodeKind::RunCommand { command, .. } => {
            vec![Line::Mono(if command.trim().is_empty() { "no command yet".to_owned() } else { command.clone() })]
        }
        NodeKind::RunTests { filter, .. } => {
            vec![Line::Mono(filter.clone().filter(|filter| !filter.trim().is_empty()).unwrap_or_else(|| "all tests".to_owned()))]
        }
        NodeKind::Build { check_only, .. } => vec![Line::Mono(if *check_only { "check" } else { "build" }.to_owned())],
        NodeKind::Commit { message, push } => {
            let message = match message {
                CommitMessage::Written => "message by @runner".to_owned(),
                CommitMessage::Template { text } => text.clone(),
            };
            vec![Line::Muted(if *push { format!("{message} · push") } else { message })]
        }
        NodeKind::McpTool { server, tool, .. } => {
            let label = match (server.is_empty(), tool.is_empty()) {
                (true, _) => "pick a tool".to_owned(),
                (false, true) => server.clone(),
                (false, false) => format!("{server} · {tool}"),
            };
            vec![Line::Mono(label)]
        }
        NodeKind::OnPrompt => vec![Line::Muted("Your message to Flock".to_owned())],
        NodeKind::OnPrComment { filter } => vec![Line::Muted(pr_filter_text(filter))],
        NodeKind::OnFileSave { pattern, .. } => {
            vec![Line::Mono(if pattern.trim().is_empty() { "no pattern yet".to_owned() } else { pattern.clone() })]
        }
        NodeKind::OnSchedule { schedule } => vec![Line::Muted(schedule_text(schedule))],
        NodeKind::ReportToYou(report) => {
            let destinations: Vec<String> = report
                .destinations
                .iter()
                .filter(|destination| destination.enabled)
                .map(|destination| {
                    let server = title_case(&destination.server);
                    match destination.args.get("channel").and_then(|channel| channel.as_str()) {
                        Some(channel) => format!("{server} {channel}"),
                        None => server,
                    }
                })
                .collect();
            if destinations.is_empty() {
                vec![Line::Muted("Summary + diff in chat".to_owned())]
            } else {
                vec![Line::Muted(format!("Chat · {}", destinations.join(" · ")))]
            }
        }
    }
}

/// `slack` → `Slack`, `github` → `GitHub`.
pub fn title_case(server: &str) -> String {
    match server.to_lowercase().as_str() {
        "github" => "GitHub".to_owned(),
        "gitlab" => "GitLab".to_owned(),
        "ida" => "IDA".to_owned(),
        _ => {
            let mut chars = server.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    }
}

/// Outputs in the order a card draws them: an agent's "hands work to"
/// comes first (as the design draws it), then `then`, then `result`.
fn output_order(kind: &NodeKind, port: &Port) -> u8 {
    match (kind, port.id.as_str()) {
        (NodeKind::Agent(_) | NodeKind::TeamLead(_), "hands") => 0,
        (NodeKind::Agent(_) | NodeKind::TeamLead(_), "then") => 1,
        _ => 2,
    }
}

/// Whether a card shows `port`: required ports always, optional ones while
/// wired or revealed. An agent's `then` counts as optional on the card (the
/// design shows it only when something runs next).
fn shows(kind: &NodeKind, port: &Port, wired: bool, reveal: bool) -> bool {
    let optional = port.optional || (kind.agent().is_some() && port.id.as_str() == "then");
    !optional || wired || reveal
}

/// A card's width: swarms are wider, for their lead line and members.
pub fn node_width(kind: &NodeKind) -> f32 {
    match kind {
        NodeKind::Swarm { .. } => SWARM_W,
        _ => NODE_W,
    }
}

/// Lay out `node`'s card. `wired(port)` says whether a wire ends at it;
/// `reveal` shows every optional port (hover, connect drag); `extra` lines
/// go after the kind's own (the live view's progress).
pub fn card(swarms: &BTreeMap<SwarmId, Swarm>, node: &Node, wired: &dyn Fn(&PortId) -> bool, reveal: bool, extra: &[Line]) -> Card {
    let kind = &node.kind;
    let mut lines = body_lines(swarms, kind);
    lines.extend(extra.iter().cloned());
    let all = ports::ports(kind, swarms);
    let mut inputs: Vec<Port> = Vec::new();
    let mut outputs: Vec<Port> = Vec::new();
    let mut talk: Option<Port> = None;
    // Revealed ports go after the ones shown anyway, so a hover never moves
    // a port that is already under the pointer.
    let mut revealed_in: Vec<Port> = Vec::new();
    let mut revealed_out: Vec<Port> = Vec::new();
    for port in all {
        let wired = wired(&port.id);
        let shown = shows(kind, &port, wired, false);
        if !shown && !shows(kind, &port, wired, reveal) {
            continue;
        }
        match (port.dir, shown) {
            (PortDir::Side, _) => talk = Some(port),
            (PortDir::In, true) => inputs.push(port),
            (PortDir::Out, true) => outputs.push(port),
            (PortDir::In, false) => revealed_in.push(port),
            (PortDir::Out, false) => revealed_out.push(port),
        }
    }
    outputs.sort_by_key(|port| output_order(kind, port));
    revealed_out.sort_by_key(|port| output_order(kind, port));
    inputs.extend(revealed_in);
    outputs.extend(revealed_out);
    let width = node_width(kind);
    let rows_n = inputs.len().max(outputs.len());
    let lines_h: f32 = lines.iter().map(Line::height).sum();
    let has_body = !lines.is_empty() || rows_n > 0;
    let height = HEADER_H + if has_body { 2. * BODY_PAD + lines_h + rows_n as f32 * ROW_H } else { 0. };
    let first_row = HEADER_H + BODY_PAD + lines_h;
    let mut ports = Vec::new();
    let mut rows = Vec::with_capacity(rows_n);
    for row in 0..rows_n {
        let y = first_row + row as f32 * ROW_H + ROW_H / 2.;
        let mut cells = [None, None];
        if let Some(port) = inputs.get(row) {
            cells[0] = Some(ports.len());
            ports.push(PortSlot { port: port.clone(), side: Side::Left, at: [0., y] });
        }
        if let Some(port) = outputs.get(row) {
            cells[1] = Some(ports.len());
            ports.push(PortSlot { port: port.clone(), side: Side::Right, at: [width, y] });
        }
        rows.push(cells);
    }
    if let Some(port) = talk {
        ports.push(PortSlot { port, side: Side::Talk, at: [width / 2., 0.] });
    }
    let title = title(swarms, kind);
    let badge = kind.agent().filter(|agent| agent.limits.copies > 1).map(|agent| copies_badge_width(agent.limits.copies));
    let mut card = Card { size: [width, height], title, lines, rows, ports };
    fit_title(&mut card, badge);
    card
}

/// Approximate widths at 100 % (Inter): a 13px semibold title character,
/// an 11px chip character. Cards never measure text; these are generous.
const TITLE_CHAR: f32 = 7.6;
const CHIP_CHAR: f32 = 6.6;
/// A card never grows past this to fit its title.
pub const MAX_NODE_W: f32 = 300.;

/// The copies badge ("● ×12").
pub fn copies_badge_width(copies: u16) -> f32 {
    6. + 6. + 3. + (1 + copies.to_string().len()) as f32 * CHIP_CHAR + 6. + 2.
}

/// A run-state chip ("● running", "✓ done", "queued").
pub fn state_chip_width(label: &str) -> f32 {
    // Padding 7 each side, an 11px check or 6px dot, a 4px gap, the word.
    7. + 11. + 4. + label.chars().count() as f32 * CHIP_CHAR + 7. + 2.
}

/// Widen `card` (up to [`MAX_NODE_W`]) so its title reads in full beside
/// a chip of `chip` width; right-hand ports and the talk diamond move with it.
pub fn fit_title(card: &mut Card, chip: Option<f32>) {
    let needed = 10. + 18. + 6. + card.title.chars().count() as f32 * TITLE_CHAR + chip.map_or(0., |chip| 6. + chip) + 10.;
    let width = card.size[0].max(needed.min(MAX_NODE_W)).ceil();
    if width <= card.size[0] {
        return;
    }
    for slot in &mut card.ports {
        match slot.side {
            Side::Right => slot.at[0] = width,
            Side::Talk => slot.at[0] = width / 2.,
            Side::Left => {}
        }
    }
    card.size[0] = width;
}

/// Every node of a graph laid out, in drawing order, with which ports are wired.
pub fn cards(flow: &Flow, graph: &dove_flow::model::Graph, reveal: &dyn Fn(&Node) -> bool) -> Vec<Card> {
    graph
        .nodes
        .iter()
        .map(|node| {
            let wired = |port: &PortId| {
                graph.wires.iter().any(|wire| {
                    (wire.from.node == node.id && &wire.from.port == port) || (wire.to.node == node.id && &wire.to.port == port)
                })
            };
            card(&flow.swarms, node, &wired, reveal(node), &[])
        })
        .collect()
}

/// A node's card as it sits on the canvas, without wires (for sizes).
pub fn card_size(flow: &Flow, node: &Node) -> [f32; 2] {
    let graph_has = |graph: &dove_flow::model::Graph| graph.node(&node.id).is_some_and(|found| found == node);
    let graph = std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .find(|graph| graph_has(graph));
    let wired = |port: &PortId| {
        graph.is_some_and(|graph| {
            graph.wires.iter().any(|wire| {
                (wire.from.node == node.id && &wire.from.port == port) || (wire.to.node == node.id && &wire.to.port == port)
            })
        })
    };
    card(&flow.swarms, node, &wired, false, &[]).size
}

pub fn node_rect(node: &Node, card: &Card) -> Rect {
    Rect { x: node.at[0], y: node.at[1], w: card.size[0], h: card.size[1] }
}

// Wires.

/// One cubic segment: start, two controls, end.
pub type Cubic = [Pos; 4];

/// A wire as drawn: its segments and where its label pill sits.
#[derive(Clone, Debug, PartialEq)]
pub struct WirePath {
    pub segments: Vec<Cubic>,
    /// The label pill's centre (t = 0.5, or the retry arc's apex).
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
    [
        a * c[0][0] + b * c[1][0] + cc * c[2][0] + d * c[3][0],
        a * c[0][1] + b * c[1][1] + cc * c[2][1] + d * c[3][1],
    ]
}

/// A horizontal S-curve from an output to an input: controls at
/// ±max(40, dx/2), so a wire running backwards loops round.
pub fn s_curve(from: Pos, to: Pos) -> Cubic {
    let bend = ((to[0] - from[0]).abs() / 2.).max(40.);
    [from, [from[0] + bend, from[1]], [to[0] - bend, to[1]], to]
}

/// A can-talk wire between two diamonds: straight when they line up, else
/// a vertical S.
pub fn talk_curve(from: Pos, to: Pos) -> Cubic {
    if (from[0] - to[0]).abs() < 1. {
        return line(from, to);
    }
    let bend = (to[1] - from[1]) / 2.;
    [from, [from[0], from[1] + bend], [to[0], to[1] - bend], to]
}

/// A quarter turn from `a` (moving along `dir_a`) to `b`, as a cubic.
fn corner(a: Pos, b: Pos, turn_at: Pos) -> Cubic {
    const K: f32 = 0.5523;
    [a, lerp(a, turn_at, K), lerp(b, turn_at, K), b]
}

/// The retry arc: out of `from` to the right, up above `top`, across, and
/// down into `to` from its left, with rounded corners; label at the apex.
pub fn retry_path(from: Pos, to: Pos, top: f32) -> WirePath {
    let y = top - RETRY_RISE;
    let r = RETRY_RADIUS;
    let right = from[0].max(to[0]) + RETRY_OUT;
    let left = to[0].min(from[0]) - RETRY_OUT;
    let r_down = r.min((from[1] - y).abs() / 2.).max(1.);
    let r_up = r.min((to[1] - y).abs() / 2.).max(1.);
    let mut segments = Vec::new();
    // Out to the right…
    segments.push(line(from, [right - r_down, from[1]]));
    segments.push(corner([right - r_down, from[1]], [right, from[1] - r_down], [right, from[1]]));
    // …up…
    segments.push(line([right, from[1] - r_down], [right, y + r]));
    segments.push(corner([right, y + r], [right - r, y], [right, y]));
    // …across…
    segments.push(line([right - r, y], [left + r, y]));
    segments.push(corner([left + r, y], [left, y + r], [left, y]));
    // …down, and into the input.
    segments.push(line([left, y + r], [left, to[1] - r_up]));
    segments.push(corner([left, to[1] - r_up], [left + r_up, to[1]], [left, to[1]]));
    segments.push(line([left + r_up, to[1]], to));
    WirePath { segments, label_at: [(left + right) / 2., y] }
}

pub fn simple_path(c: Cubic) -> WirePath {
    WirePath { label_at: eval(&c, 0.5), segments: vec![c] }
}

/// The path of a wire of `kind` from `from` to `to`. `retry_top` is the
/// top of the higher of the wire's two nodes when it is a retry back-edge.
pub fn wire_path(kind: WireKind, from: Pos, to: Pos, retry_top: Option<f32>) -> WirePath {
    match (kind, retry_top) {
        (WireKind::RunsNext, Some(top)) => retry_path(from, to, top),
        (WireKind::CanTalk, _) => simple_path(talk_curve(from, to)),
        _ => simple_path(s_curve(from, to)),
    }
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
    let len = dx * dx + dy * dy;
    let t = if len <= f32::EPSILON { 0. } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len).clamp(0., 1.) };
    let (x, y) = (a[0] + dx * t, a[1] + dy * t);
    ((p[0] - x).powi(2) + (p[1] - y).powi(2)).sqrt()
}

/// The distance from `p` to the sampled path (world units).
pub fn distance(path: &WirePath, p: Pos) -> f32 {
    let points = sample(path);
    points.windows(2).map(|pair| distance_to_segment(p, pair[0], pair[1])).fold(f32::INFINITY, f32::min)
}

/// The bounding box of a path's control polygon (covers the curve).
pub fn path_bounds(path: &WirePath) -> Rect {
    let mut rect: Option<Rect> = None;
    for segment in &path.segments {
        for point in segment {
            let one = Rect { x: point[0], y: point[1], w: 0., h: 0. };
            rect = Some(rect.map_or(one, |rect| rect.union(&one)));
        }
    }
    rect.unwrap_or_default()
}

/// The port type a wire of `kind` joins (for colour).
pub fn wire_port_type(kind: WireKind) -> PortType {
    match kind {
        WireKind::RunsNext => PortType::Exec,
        WireKind::HandsWorkTo => PortType::Delegate,
        WireKind::Results => PortType::Data,
        WireKind::CanTalk => PortType::Talk,
    }
}

#[cfg(test)]
mod tests;
