//! Pure, deterministic, zero-overlap auto-layout engine and live session graph
//! builder for Dove's Live Agent Flow & Communication Graph.
//!
//! Layout guarantees (matching the approved FigCraft design):
//! 1. **Stage Columns**: Nodes are placed into deterministic left-to-right
//!    stage columns (Lead → Workers → Review for Default Team / Flock runs;
//!    topological longest-path stages for Custom Flows, ignoring back-edges).
//! 2. **Talk-Affinity Column Sorting**: Within each column, agents that talk
//!    to each other are sorted adjacent, with a dedicated `54px` vertical
//!    Peer-Talk Slot between them holding an animated dashed connector and
//!    centered clickable pill.
//! 3. **Reserved Routing Corridors** (lines never cut through cards):
//!    - Forward flow wires route orthogonally with rounded corners inside
//!      `104px` inter-column gutters (skip-column edges route cleanly around
//!      intermediate columns).
//!    - Loop-back wires route strictly inside the **Top Loop Corridor** above
//!      all column headers and cards.
//!    - Cross-column / non-adjacent talks route strictly inside the **Bottom
//!      Talk Bus** below all cards; non-bottom cards exit horizontally into the
//!      nearest empty inter-column gutter before dropping down to their bus lane.

use std::collections::{HashMap, HashSet};

use dove_agents::{MessageKind, NodeState, PlanStatus, Status, Subagent};
use dove_flow::{Flow, Node, NodeColor, NodeKind, WireKind, runs};
use gpui_kit::App;

use crate::{
    agents::{AgentSession, FlockMessage},
    kit::Role,
    tasks,
};

pub const CARD_W: f32 = 224.0;
pub const CARD_H: f32 = 88.0;
pub const COL_GAP: f32 = 104.0;
pub const ROW_GAP: f32 = 22.0;
pub const PEER_TALK_GAP: f32 = 54.0;
pub const PAD_X: f32 = 36.0;
pub const TOP_LOOP_BASE: f32 = 44.0;
pub const LOOP_LANE_H: f32 = 30.0;
pub const BUS_LANE_H: f32 = 38.0;
pub const CORNER_R: f32 = 10.0;
pub const LEAD_NODE_ID: &str = "__lead__";

/// 2D point in canvas world coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

impl Point2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle in canvas world coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect2 {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect2 {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    #[cfg(test)]
    pub fn intersects(self, other: Rect2) -> bool {
        self.x < other.right() && self.right() > other.x && self.y < other.bottom() && self.bottom() > other.y
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphStatus {
    Working,
    NeedsYou,
    Waiting,
    Done,
    Failed,
    Queued,
}

impl GraphStatus {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Working => "Running",
            Self::NeedsYou => "Needs you",
            Self::Waiting => "Waiting",
            Self::Done => "Done",
            Self::Failed => "Failed",
            Self::Queued => "Queued",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphColor {
    Blue,
    Teal,
    Purple,
    Amber,
    Green,
    Pink,
    Orange,
    Grey,
}

impl GraphColor {
    pub fn from_node_color(color: NodeColor) -> Self {
        match color {
            NodeColor::Blue => Self::Blue,
            NodeColor::Teal => Self::Teal,
            NodeColor::Indigo => Self::Purple,
            NodeColor::Yellow => Self::Amber,
            NodeColor::Green => Self::Green,
            NodeColor::Pink => Self::Pink,
            NodeColor::Orange => Self::Orange,
            NodeColor::Grey => Self::Grey,
        }
    }

    pub fn from_role(role: Role) -> Self {
        match role {
            Role::Ai => Self::Blue,
            Role::Worker => Self::Teal,
            Role::Reviewer => Self::Pink,
            Role::Tester => Self::Amber,
        }
    }
}

#[derive(Clone, Debug)]
pub struct GraphNode {
    pub id: String,
    pub name: String,
    pub role_label: String,
    pub status: GraphStatus,
    pub color: GraphColor,
    pub col: usize,
    pub tldr: String,
    pub detail: String,
    pub meta: String,
    pub talk_count: usize,
    /// Backing Flock subagent display name (for `watch_worker` / steering).
    pub agent_name: Option<String>,
    pub elapsed_ms: Option<u64>,
    pub is_lead: bool,
}

#[derive(Clone, Debug)]
pub struct GraphFlowEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub active: bool,
    pub done: bool,
    pub faded: bool,
}

#[derive(Clone, Debug)]
pub struct TalkMessage {
    pub from_name: String,
    pub to_name: String,
    pub kind: MessageKind,
    pub body: String,
}

#[derive(Clone, Debug)]
pub struct GraphTalk {
    pub id: String,
    pub from: String,
    pub to: String,
    pub pill: String,
    pub summary: String,
    pub kind: MessageKind,
    pub messages: Vec<TalkMessage>,
    pub is_loop: bool,
}

#[derive(Clone, Debug)]
pub struct GraphScene {
    pub title: String,
    pub subtitle: String,
    pub tldr: String,
    pub columns: Vec<String>,
    pub nodes: Vec<GraphNode>,
    pub flow_edges: Vec<GraphFlowEdge>,
    pub talks: Vec<GraphTalk>,
    pub loops: Vec<GraphTalk>,
}

#[derive(Clone, Copy, Debug)]
pub struct NodePlacement {
    pub rect: Rect2,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub struct FlowRoute {
    pub edge_index: usize,
    pub points: Vec<Point2>,
    pub label_pos: Point2,
}

#[derive(Clone, Debug)]
pub struct PeerTalkRoute {
    pub talk_index: usize,
    pub x: f32,
    pub y1: f32,
    pub y2: f32,
    pub pill_pos: Point2,
}

#[derive(Clone, Debug)]
pub struct LoopRoute {
    pub loop_index: usize,
    pub points: Vec<Point2>,
    pub start: Point2,
    pub end: Point2,
    pub pill_pos: Point2,
}

#[derive(Clone, Debug)]
pub struct BusRoute {
    pub talk_index: usize,
    pub points: Vec<Point2>,
    pub start: Point2,
    pub end: Point2,
    pub pill_pos: Point2,
}

#[derive(Clone, Debug)]
pub struct ColumnHeader {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

#[derive(Clone, Debug)]
pub struct GraphLayout {
    pub positions: HashMap<String, NodePlacement>,
    pub flow_routes: Vec<FlowRoute>,
    pub peer_talk_routes: Vec<PeerTalkRoute>,
    pub loop_routes: Vec<LoopRoute>,
    pub bus_routes: Vec<BusRoute>,
    pub col_headers: Vec<ColumnHeader>,
    pub bus_top_y: f32,
    pub total_w: f32,
    pub total_h: f32,
}

#[derive(Clone, Debug)]
pub struct TimelineLane {
    pub node_id: String,
    pub name: String,
    pub color: GraphColor,
    pub status: GraphStatus,
    /// Normalized start/end in `0.0..=1.0`.
    pub start_frac: f32,
    pub end_frac: f32,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct TimelineTalk {
    pub talk_id: String,
    pub label: String,
    pub frac: f32,
}

/// Compute a deterministic, collision-free layout for `scene`.
pub fn auto_layout(scene: &GraphScene) -> GraphLayout {
    let num_cols = scene.columns.len().max(1);
    let mut cols: Vec<Vec<&GraphNode>> = vec![Vec::new(); num_cols];
    let node_col: HashMap<&str, usize> = scene.nodes.iter().map(|n| (n.id.as_str(), n.col.min(num_cols - 1))).collect();

    for node in &scene.nodes {
        let c = node.col.min(num_cols - 1);
        cols[c].push(node);
    }

    // 1. Sort each column so same-column talking peers sit ADJACENT.
    for (c_idx, col_nodes) in cols.iter_mut().enumerate() {
        if col_nodes.len() <= 2 {
            continue;
        }
        let peer_pairs: Vec<(&str, &str)> = scene
            .talks
            .iter()
            .filter_map(|t| {
                let ca = node_col.get(t.from.as_str())?;
                let cb = node_col.get(t.to.as_str())?;
                (*ca == c_idx && *cb == c_idx && t.from != t.to).then_some((t.from.as_str(), t.to.as_str()))
            })
            .collect();
        if peer_pairs.is_empty() {
            continue;
        }
        let mut ordered: Vec<&GraphNode> = Vec::with_capacity(col_nodes.len());
        let mut used: HashSet<&str> = HashSet::new();
        for (a, b) in peer_pairs {
            for id in [a, b] {
                if used.insert(id)
                    && let Some(found) = col_nodes.iter().find(|n| n.id == id)
                {
                    ordered.push(*found);
                }
            }
        }
        for n in col_nodes.iter() {
            if used.insert(n.id.as_str()) {
                ordered.push(*n);
            }
        }
        *col_nodes = ordered;
    }

    // Reserve top corridor height dynamically for loops AND skip-column edges.
    let loop_band = if scene.loops.is_empty() { 0.0 } else { scene.loops.len() as f32 * LOOP_LANE_H + 22.0 };
    let header_y = 22.0 + loop_band;
    let base_y = header_y + 28.0;

    // 2. Measure column heights (adding PEER_TALK_GAP between adjacent talking peers).
    let find_peer_talk =
        |a: &str, b: &str| -> Option<usize> { scene.talks.iter().position(|t| (t.from == a && t.to == b) || (t.from == b && t.to == a)) };

    let col_heights: Vec<f32> = cols
        .iter()
        .map(|col_nodes| {
            let mut y = 0.0f32;
            for (i, curr) in col_nodes.iter().enumerate() {
                if i > 0 {
                    let prev = col_nodes[i - 1];
                    y += if find_peer_talk(&prev.id, &curr.id).is_some() { PEER_TALK_GAP } else { ROW_GAP };
                }
                y += CARD_H;
            }
            y
        })
        .collect();

    let max_col_h = col_heights.iter().copied().fold(CARD_H, f32::max);

    // 3. Place cards (vertically centered per column) and record adjacent peer-talk slots.
    let mut positions: HashMap<String, NodePlacement> = HashMap::with_capacity(scene.nodes.len());
    let mut peer_talk_routes: Vec<PeerTalkRoute> = Vec::new();
    let mut placed_talk_indices: HashSet<usize> = HashSet::new();
    let mut top_node_in_col: HashMap<usize, String> = HashMap::new();
    let mut bottom_node_in_col: HashMap<usize, String> = HashMap::new();

    for (c_idx, col_nodes) in cols.iter().enumerate() {
        let x = PAD_X + c_idx as f32 * (CARD_W + COL_GAP);
        let mut y = base_y + ((max_col_h - col_heights[c_idx]) * 0.5).round();
        if let Some(first) = col_nodes.first() {
            top_node_in_col.insert(c_idx, first.id.clone());
        }
        if let Some(last) = col_nodes.last() {
            bottom_node_in_col.insert(c_idx, last.id.clone());
        }
        for (row, node) in col_nodes.iter().enumerate() {
            if row > 0 {
                let prev = col_nodes[row - 1];
                if let Some(talk_idx) = find_peer_talk(&prev.id, &node.id)
                    && placed_talk_indices.insert(talk_idx)
                {
                    let slot_x = x + CARD_W * 0.5;
                    let y1 = y;
                    let y2 = y + PEER_TALK_GAP;
                    peer_talk_routes.push(PeerTalkRoute {
                        talk_index: talk_idx,
                        x: slot_x,
                        y1,
                        y2,
                        pill_pos: Point2::new(slot_x, (y1 + y2) * 0.5),
                    });
                    y += PEER_TALK_GAP;
                } else {
                    y += ROW_GAP;
                }
            }
            positions.insert(node.id.clone(), NodePlacement { rect: Rect2::new(x, y, CARD_W, CARD_H), col: c_idx });
            y += CARD_H;
        }
    }

    // Remaining talks go into the dedicated Bottom Talk Bus.
    let bus_talk_indices: Vec<usize> = (0..scene.talks.len()).filter(|ix| !placed_talk_indices.contains(ix)).collect();

    // 4. Orthogonal inter-column flow routes (strictly inside gutters; skip-column
    //    edges route through a clean corridor below cards so they never cross a middle column).
    let mut gutter_counts: HashMap<(usize, usize), usize> = HashMap::new();
    let mut skip_corridor_slot = 0usize;
    let skip_base_y = base_y + max_col_h + 16.0;
    let mut flow_routes: Vec<FlowRoute> = Vec::new();

    for (edge_index, edge) in scene.flow_edges.iter().enumerate() {
        let (Some(a), Some(b)) = (positions.get(&edge.from), positions.get(&edge.to)) else {
            continue;
        };
        let x1 = a.rect.right();
        let y1 = a.rect.y + a.rect.h * 0.5;
        let x2 = b.rect.x;
        let y2 = b.rect.y + b.rect.h * 0.5;

        if b.col > a.col + 1 {
            // Skip-column forward edge: exit right into adjacent gutter, drop
            // below all columns, traverse cleanly, then rise in target gutter!
            let lane_y = skip_base_y + skip_corridor_slot as f32 * 16.0;
            skip_corridor_slot += 1;
            let drop_x = x1 + 20.0 + ((skip_corridor_slot % 3) as f32) * 10.0;
            let rise_x = x2 - 20.0 - ((skip_corridor_slot % 3) as f32) * 10.0;
            let waypoints = vec![
                Point2::new(x1, y1),
                Point2::new(drop_x, y1),
                Point2::new(drop_x, lane_y),
                Point2::new(rise_x, lane_y),
                Point2::new(rise_x, y2),
                Point2::new(x2, y2),
            ];
            let points = rounded_polyline(&waypoints, CORNER_R);
            flow_routes.push(FlowRoute { edge_index, points, label_pos: Point2::new((drop_x + rise_x) * 0.5, lane_y - 10.0) });
        } else if b.col == a.col + 1 {
            let slot = *gutter_counts.entry((a.col, b.col)).and_modify(|c| *c += 1).or_insert(1);
            let mid_x = x1 + COL_GAP * 0.36 + ((slot - 1) % 3) as f32 * 14.0;
            let waypoints = if (y1 - y2).abs() < 2.0 {
                vec![Point2::new(x1, y1), Point2::new(x2, y2)]
            } else {
                vec![Point2::new(x1, y1), Point2::new(mid_x, y1), Point2::new(mid_x, y2), Point2::new(x2, y2)]
            };
            let points = rounded_polyline(&waypoints, CORNER_R);
            let label_pos =
                if (y1 - y2).abs() < 2.0 { Point2::new((x1 + x2) * 0.5, y1 - 12.0) } else { Point2::new((mid_x + x2) * 0.5, y2 - 12.0) };
            flow_routes.push(FlowRoute { edge_index, points, label_pos });
        } else if b.col == a.col {
            // Same-column flow edge: route via the column's right gutter cleanly.
            let gutter_x = a.rect.right() + 24.0;
            let waypoints =
                vec![Point2::new(x1, y1), Point2::new(gutter_x, y1), Point2::new(gutter_x, y2), Point2::new(b.rect.right(), y2)];
            let points = rounded_polyline(&waypoints, CORNER_R);
            flow_routes.push(FlowRoute { edge_index, points, label_pos: Point2::new(gutter_x + 16.0, (y1 + y2) * 0.5) });
        } else {
            // Backward flow edge (`b.col < a.col`): route via the skip corridor below
            // all cards so it never cuts across intermediate columns.
            let lane_y = skip_base_y + skip_corridor_slot as f32 * 16.0;
            skip_corridor_slot += 1;
            let drop_x = x1 + 20.0 + ((skip_corridor_slot % 3) as f32) * 10.0;
            let rise_x = b.rect.right() + 20.0 + ((skip_corridor_slot % 3) as f32) * 10.0;
            let waypoints = vec![
                Point2::new(x1, y1),
                Point2::new(drop_x, y1),
                Point2::new(drop_x, lane_y),
                Point2::new(rise_x, lane_y),
                Point2::new(rise_x, y2),
                Point2::new(b.rect.right(), y2),
            ];
            let points = rounded_polyline(&waypoints, CORNER_R);
            flow_routes.push(FlowRoute { edge_index, points, label_pos: Point2::new((drop_x + rise_x) * 0.5, lane_y - 10.0) });
        }
    }

    // 5. Top Loop Corridor routes (strictly above header_y, zero card overlap).
    let mut loop_routes: Vec<LoopRoute> = Vec::new();
    for (idx, lp) in scene.loops.iter().enumerate() {
        let (Some(a), Some(b)) = (positions.get(&lp.from), positions.get(&lp.to)) else {
            continue;
        };
        let top_y = TOP_LOOP_BASE + idx as f32 * LOOP_LANE_H;
        let stagger = ((idx % 3) as f32 - 1.0) * 8.0;

        let exit_top = |id: &str, pos: &NodePlacement, other: &NodePlacement, stag: f32| -> (Point2, f32, Vec<Point2>) {
            let is_top = top_node_in_col.get(&pos.col).is_some_and(|top_id| top_id == id);
            if is_top {
                let x = pos.rect.x + pos.rect.w * 0.5 + stag;
                let anchor = Point2::new(x, pos.rect.y);
                (anchor, x, vec![anchor, Point2::new(x, top_y)])
            } else {
                let go_right = other.col > pos.col;
                let anchor_x = if go_right { pos.rect.right() } else { pos.rect.x };
                let anchor_y = pos.rect.y + 14.0;
                let gutter_x = if go_right { pos.rect.right() + 20.0 + stag.abs() } else { pos.rect.x - 20.0 - stag.abs() };
                let anchor = Point2::new(anchor_x, anchor_y);
                (anchor, gutter_x, vec![anchor, Point2::new(gutter_x, anchor_y), Point2::new(gutter_x, top_y)])
            }
        };

        let (start, x_top_1, mut pts1) = exit_top(&lp.from, a, b, stagger);
        let (end, x_top_2, mut pts2) = exit_top(&lp.to, b, a, -stagger);
        pts2.reverse();
        pts1.extend(pts2);
        let points = rounded_polyline(&pts1, CORNER_R);
        loop_routes.push(LoopRoute { loop_index: idx, points, start, end, pill_pos: Point2::new((x_top_1 + x_top_2) * 0.5, top_y) });
    }

    // 6. Bottom Talk Bus (strictly below all cards AND any skip-column flow edges).
    let skip_band = if skip_corridor_slot > 0 { skip_corridor_slot as f32 * 16.0 + 18.0 } else { 0.0 };
    let bus_top_y = base_y + max_col_h + 26.0 + skip_band;
    let mut bus_routes: Vec<BusRoute> = Vec::new();

    for (lane_idx, &talk_index) in bus_talk_indices.iter().enumerate() {
        let talk = &scene.talks[talk_index];
        let (Some(a), Some(b)) = (positions.get(&talk.from), positions.get(&talk.to)) else {
            continue;
        };
        let lane_y = bus_top_y + 18.0 + lane_idx as f32 * BUS_LANE_H;
        let stagger = ((lane_idx % 3) as f32 - 1.0) * 10.0;

        let exit_bottom = |id: &str, pos: &NodePlacement, other: &NodePlacement, stag: f32| -> (Point2, f32, Vec<Point2>) {
            let is_bottom = bottom_node_in_col.get(&pos.col).is_some_and(|bot_id| bot_id == id);
            if is_bottom {
                let x = pos.rect.x + pos.rect.w * 0.5 + stag;
                let anchor = Point2::new(x, pos.rect.bottom());
                (anchor, x, vec![anchor, Point2::new(x, lane_y)])
            } else {
                // Upper card: exit horizontally out the side facing the peer (or
                // right for same-column non-adjacent peers) into the empty gutter!
                let go_right = if other.col == pos.col { true } else { other.col > pos.col };
                let anchor_x = if go_right { pos.rect.right() } else { pos.rect.x };
                let anchor_y = pos.rect.bottom() - 14.0;
                let gutter_x = if go_right { pos.rect.right() + 18.0 + stag.abs() } else { pos.rect.x - 18.0 - stag.abs() };
                let anchor = Point2::new(anchor_x, anchor_y);
                (anchor, gutter_x, vec![anchor, Point2::new(gutter_x, anchor_y), Point2::new(gutter_x, lane_y)])
            }
        };

        let (start, drop_x1, mut pts1) = exit_bottom(&talk.from, a, b, stagger);
        let (end, drop_x2, mut pts2) = exit_bottom(&talk.to, b, a, -stagger);
        pts2.reverse();
        pts1.extend(pts2);
        let points = rounded_polyline(&pts1, CORNER_R);
        bus_routes.push(BusRoute { talk_index, points, start, end, pill_pos: Point2::new((drop_x1 + drop_x2) * 0.5, lane_y) });
    }

    let total_w = PAD_X * 2.0 + num_cols as f32 * CARD_W + num_cols.saturating_sub(1) as f32 * COL_GAP;
    let total_h =
        if bus_routes.is_empty() { base_y + max_col_h + skip_band + 34.0 } else { bus_top_y + bus_routes.len() as f32 * BUS_LANE_H + 28.0 };

    let col_headers = scene
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| ColumnHeader { name: name.clone(), x: PAD_X + i as f32 * (CARD_W + COL_GAP), y: header_y, w: CARD_W })
        .collect();

    GraphLayout { positions, flow_routes, peer_talk_routes, loop_routes, bus_routes, col_headers, bus_top_y, total_w, total_h }
}

/// Convert orthogonal/piecewise waypoints into a smooth polyline with rounded
/// quadratic corners of radius `radius`.
pub fn rounded_polyline(waypoints: &[Point2], radius: f32) -> Vec<Point2> {
    // Collapse consecutive duplicate points first.
    let mut clean: Vec<Point2> = Vec::with_capacity(waypoints.len());
    for &p in waypoints {
        if clean.last().is_none_or(|prev| (prev.x - p.x).abs() > 0.25 || (prev.y - p.y).abs() > 0.25) {
            clean.push(p);
        }
    }
    if clean.len() <= 2 {
        return clean;
    }

    let mut out = Vec::with_capacity(clean.len() * 4);
    out.push(clean[0]);
    for i in 1..clean.len() - 1 {
        let prev = clean[i - 1];
        let curr = clean[i];
        let next = clean[i + 1];

        let v1x = curr.x - prev.x;
        let v1y = curr.y - prev.y;
        let len1 = (v1x * v1x + v1y * v1y).sqrt();
        let v2x = next.x - curr.x;
        let v2y = next.y - curr.y;
        let len2 = (v2x * v2x + v2y * v2y).sqrt();

        if len1 < 0.5 || len2 < 0.5 {
            out.push(curr);
            continue;
        }
        let r = radius.min(len1 * 0.45).min(len2 * 0.45);
        let p_in = Point2::new(curr.x - (v1x / len1) * r, curr.y - (v1y / len1) * r);
        let p_out = Point2::new(curr.x + (v2x / len2) * r, curr.y + (v2y / len2) * r);

        out.push(p_in);
        // Sample 4 quadratic Bezier steps for crisp GPU-friendly curves.
        for step in 1..=4 {
            let t = step as f32 / 4.0;
            let inv = 1.0 - t;
            let x = inv * inv * p_in.x + 2.0 * inv * t * curr.x + t * t * p_out.x;
            let y = inv * inv * p_in.y + 2.0 * inv * t * curr.y + t * t * p_out.y;
            out.push(Point2::new(x, y));
        }
    }
    if let Some(&last) = clean.last() {
        out.push(last);
    }
    out
}

/// Subagents belonging to `run`: for non-replayed runs, strictly those
/// recorded in `run.agents`; for replayed runs from a reopened chat (which
/// replay `FlowEvent::Node` without `FlowEvent::Copy`), restored subagents
/// whose node appeared in `run.nodes`; empty when `run` is `None`.
pub(crate) fn subagents_for_run<'a>(subagents: &'a [Subagent], run: Option<&crate::agents::RunView>) -> Vec<&'a Subagent> {
    let Some(run) = run else { return Vec::new() };
    if run.replayed {
        return subagents.iter().filter(|s| s.node.as_deref().is_some_and(|nid| run.nodes.contains_key(nid))).collect();
    }
    let allowed: HashSet<&str> = run.agents.iter().map(|(agent, _)| agent.as_ref()).collect();
    subagents.iter().filter(|s| allowed.contains(s.id.as_ref()) || allowed.contains(s.name.as_str())).collect()
}

/// Subagents belonging to `run` and assigned to flow node `nid`.
pub(crate) fn subagents_for_run_node<'a>(subagents: &'a [Subagent], run: Option<&crate::agents::RunView>, nid: &str) -> Vec<&'a Subagent> {
    let Some(run) = run else { return Vec::new() };
    if run.replayed {
        if !run.nodes.contains_key(nid) {
            return Vec::new();
        }
        return subagents.iter().filter(|s| s.node.as_deref() == Some(nid)).collect();
    }
    let allowed: HashSet<&str> = run.agents.iter().filter(|(_, node)| node.as_ref() == nid).map(|(agent, _)| agent.as_ref()).collect();
    subagents.iter().filter(|s| allowed.contains(s.id.as_ref()) || allowed.contains(s.name.as_str())).collect()
}

/// Build a live [`GraphScene`] directly from an [`AgentSession`] (supporting
/// both custom Flock flows and the default Flock team).
pub fn build_from_session(session: &AgentSession, title: &str, cx: &App) -> GraphScene {
    let custom_flow = session.flow().filter(|fv| fv.is_custom()).and_then(|fv| fv.flow.as_ref().map(|f| (fv, f)));
    if let Some((fv, flow)) = custom_flow {
        build_custom_flow_scene(session, title, fv, flow)
    } else {
        build_flock_team_scene(session, title, cx)
    }
}

/// Partition flow wires into `(dag_wires, loop_wires, can_talk_wires)` and
/// assign topological longest-path columns so cycles never stall layout and
/// forward `"no"` branches stay in the DAG while true back-edges become loops.
fn partition_flow_wires<'a>(
    visible_nodes: &[&'a Node],
    wires: &'a [dove_flow::Wire],
) -> (Vec<&'a dove_flow::Wire>, Vec<&'a dove_flow::Wire>, Vec<&'a dove_flow::Wire>, HashMap<&'a str, usize>) {
    let node_ids: Vec<&str> = visible_nodes.iter().map(|n| n.id.as_str()).collect();
    let id_set: HashSet<&str> = node_ids.iter().copied().collect();
    let mut candidate_wires: Vec<&dove_flow::Wire> = Vec::new();
    let mut loop_wires: Vec<&dove_flow::Wire> = Vec::new();
    let mut can_talk_wires: Vec<&dove_flow::Wire> = Vec::new();

    for wire in wires {
        if !id_set.contains(wire.from.node.as_str()) || !id_set.contains(wire.to.node.as_str()) {
            continue;
        }
        if matches!(wire.kind, WireKind::CanTalk) || wire.ask.is_some() {
            can_talk_wires.push(wire);
        } else if wire.retry.is_some() || wire.from.node == wire.to.node {
            loop_wires.push(wire);
        } else {
            candidate_wires.push(wire);
        }
    }

    // Refine cycle detection on candidate_wires so DAG longest-path always
    // terminates, starting DFS from trigger / root nodes first so true back
    // edges (including `"no"` retry edges) are classified as loops while
    // forward `"no"` branches stay in the DAG.
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut in_deg: HashMap<&str, usize> = node_ids.iter().map(|&id| (id, 0)).collect();
    for w in &candidate_wires {
        adj.entry(w.from.node.as_str()).or_default().push(w.to.node.as_str());
        if w.from.port.as_str() != "no" {
            *in_deg.entry(w.to.node.as_str()).or_insert(0) += 1;
        }
    }

    fn dfs<'a>(
        u: &'a str,
        adj: &HashMap<&'a str, Vec<&'a str>>,
        visited: &mut HashSet<&'a str>,
        on_stack: &mut HashSet<&'a str>,
        back_pairs: &mut HashSet<(&'a str, &'a str)>,
    ) {
        visited.insert(u);
        on_stack.insert(u);
        if let Some(nbrs) = adj.get(u) {
            for &v in nbrs {
                if on_stack.contains(v) {
                    back_pairs.insert((u, v));
                } else if !visited.contains(v) {
                    dfs(v, adj, visited, on_stack, back_pairs);
                }
            }
        }
        on_stack.remove(u);
    }

    let mut visit_order: Vec<&str> = Vec::with_capacity(node_ids.len());
    for node in visible_nodes {
        if node.kind.is_trigger() {
            visit_order.push(node.id.as_str());
        }
    }
    for &id in &node_ids {
        if in_deg.get(id).copied().unwrap_or(0) == 0 && !visit_order.contains(&id) {
            visit_order.push(id);
        }
    }
    for &id in &node_ids {
        if !visit_order.contains(&id) {
            visit_order.push(id);
        }
    }

    let mut visited: HashSet<&str> = HashSet::new();
    let mut on_stack: HashSet<&str> = HashSet::new();
    let mut back_pairs: HashSet<(&str, &str)> = HashSet::new();
    for id in visit_order {
        if !visited.contains(id) {
            dfs(id, &adj, &mut visited, &mut on_stack, &mut back_pairs);
        }
    }

    let mut dag_wires: Vec<&dove_flow::Wire> = Vec::new();
    for w in candidate_wires {
        if back_pairs.contains(&(w.from.node.as_str(), w.to.node.as_str())) {
            loop_wires.push(w);
        } else {
            dag_wires.push(w);
        }
    }

    // Longest-path topological column assignment on DAG wires.
    let mut col_of: HashMap<&str, usize> = node_ids.iter().map(|&id| (id, 0)).collect();
    for _ in 0..node_ids.len() {
        let mut changed = false;
        for w in &dag_wires {
            let ca = col_of.get(w.from.node.as_str()).copied().unwrap_or(0);
            let cb = col_of.get(w.to.node.as_str()).copied().unwrap_or(0);
            if cb <= ca {
                col_of.insert(w.to.node.as_str(), ca + 1);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    (dag_wires, loop_wires, can_talk_wires, col_of)
}

pub(crate) fn build_custom_flow_scene(session: &AgentSession, title: &str, fv: &crate::agents::FlowView, flow: &Flow) -> GraphScene {
    let run = fv.run.as_ref();
    let subagents = session.subagents();
    let messages = session.run_messages();
    let visible_nodes: Vec<&Node> = flow.graph.nodes.iter().collect();

    // 1-2. Partition wires into DAG, loop-back, and can-talk wires and assign columns.
    let (dag_wires, loop_wires, can_talk_wires, col_of) = partition_flow_wires(&visible_nodes, &flow.graph.wires);
    let max_col = col_of.values().copied().max().unwrap_or(0);
    let mut columns: Vec<String> = (0..=max_col)
        .map(|c| {
            let mut has_trigger = false;
            let mut has_check = false;
            let mut has_report = false;
            for node in &visible_nodes {
                if col_of.get(node.id.as_str()).copied().unwrap_or(0) == c {
                    if node.kind.is_trigger() {
                        has_trigger = true;
                    }
                    match &node.kind {
                        NodeKind::Branch { .. } | NodeKind::LoopUntil { .. } | NodeKind::RunTests { .. } => has_check = true,
                        NodeKind::ReportToYou(_) | NodeKind::OpenPullRequest { .. } | NodeKind::SwarmOutput { .. } => has_report = true,
                        _ => {}
                    }
                }
            }
            if has_trigger && c == 0 {
                "TRIGGER".to_owned()
            } else if has_report && c == max_col {
                "FINISH".to_owned()
            } else if has_check {
                "CHECK".to_owned()
            } else if c == 0 {
                "START".to_owned()
            } else {
                format!("STAGE {}", c + 1)
            }
        })
        .collect();

    // 3. Build GraphNodes from Flow nodes.
    let mut nodes: Vec<GraphNode> = Vec::with_capacity(visible_nodes.len());
    let mut agent_to_node: HashMap<String, String> = HashMap::new();

    for node in &visible_nodes {
        let nid = node.id.as_str();
        let nr = run.and_then(|r| r.nodes.get(nid));
        let matching_subs = subagents_for_run_node(subagents, run, nid);
        for sub in &matching_subs {
            agent_to_node.insert(sub.name.clone(), nid.to_owned());
            agent_to_node.insert(sub.id.to_string(), nid.to_owned());
        }
        if let Some(run) = run {
            for (agent, node_path) in &run.agents {
                if node_path.as_ref() == nid {
                    agent_to_node.insert(agent.to_string(), nid.to_owned());
                }
            }
        }
        let primary_sub = matching_subs
            .iter()
            .copied()
            .find(|s| matches!(s.status, Status::Working | Status::NeedsYou))
            .or_else(|| matching_subs.last().copied());

        let status = match nr.map(|r| &r.state) {
            Some(NodeState::Running) => GraphStatus::Working,
            Some(NodeState::NeedsYou) => GraphStatus::NeedsYou,
            Some(NodeState::Waiting) => GraphStatus::Waiting,
            Some(NodeState::Done) => GraphStatus::Done,
            Some(NodeState::Failed(_)) => GraphStatus::Failed,
            Some(NodeState::Queued | NodeState::Skipped) => GraphStatus::Queued,
            Some(NodeState::Idle) | None => {
                if let Some(sub) = primary_sub {
                    status_of_subagent(sub)
                } else {
                    GraphStatus::Queued
                }
            }
        };

        let spend_usd = nr.map_or(0.0, |r| r.spend_usd);
        let elapsed_ms = primary_sub.and_then(|s| s.ran_ms);
        let tldr = if let Some(sub) = primary_sub
            && let Some(act) = sub.activity.as_deref().filter(|a| !a.is_empty() && *a != "yield")
        {
            clip_line(act, 48)
        } else if let Some(detail) = nr.and_then(|r| r.detail.as_deref()).filter(|d| !d.is_empty()) {
            clip_line(detail, 48)
        } else {
            default_node_tldr(node, status)
        };
        let detail = primary_sub
            .map(|s| first_line(&s.task))
            .filter(|t| !t.is_empty())
            .or_else(|| nr.and_then(|r| r.detail.clone()))
            .unwrap_or_else(|| tldr.clone());

        let model_label =
            primary_sub.and_then(|s| s.model.as_deref()).map(short_model).unwrap_or_else(|| node_kind_label(&node.kind).to_owned());
        let meta = format_node_meta(&model_label, elapsed_ms, spend_usd, matching_subs.len());

        nodes.push(GraphNode {
            id: nid.to_owned(),
            name: dove_flow::validate::node_title(node, &flow.swarms),
            role_label: node_kind_label(&node.kind).to_owned(),
            status,
            color: GraphColor::from_node_color(super::color_of(node)),
            col: col_of.get(nid).copied().unwrap_or(0),
            tldr,
            detail,
            meta,
            talk_count: 0,
            agent_name: primary_sub.map(|s| s.name.clone()),
            elapsed_ms,
            is_lead: matches!(node.kind, NodeKind::TeamLead(_)),
        });
    }

    // 4. Forward flow edges (deduplicated per `(from, to)` pair so paired
    //    `runsNext` + `results` wires render as one clean, crisp connector).
    let node_status: HashMap<&str, GraphStatus> = nodes.iter().map(|n| (n.id.as_str(), n.status)).collect();
    let mut flow_edges: Vec<GraphFlowEdge> = Vec::new();
    let mut edge_ix_by_pair: HashMap<(&str, &str), usize> = HashMap::new();
    for w in &dag_wires {
        let from = w.from.node.as_str();
        let to = w.to.node.as_str();
        let to_st = node_status.get(to).copied().unwrap_or(GraphStatus::Queued);
        let from_st = node_status.get(from).copied().unwrap_or(GraphStatus::Queued);
        let active = matches!(to_st, GraphStatus::Working | GraphStatus::NeedsYou);
        let done =
            matches!(from_st, GraphStatus::Done) && matches!(to_st, GraphStatus::Done | GraphStatus::Working | GraphStatus::NeedsYou);
        let pulse_label =
            run.and_then(|r| r.pulses.iter().rev().find(|p| p.wire.as_ref() == w.id.as_str())).map(|p| clip_line(&p.label, 22));
        let label = pulse_label.or_else(|| match w.from.port.as_str() {
            "yes" => Some("yes".to_owned()),
            "no" => Some("no".to_owned()),
            _ => None,
        });
        if let Some(&ix) = edge_ix_by_pair.get(&(from, to)) {
            let existing = &mut flow_edges[ix];
            existing.active |= active;
            existing.done |= done;
            existing.faded &= !active && !done && matches!(to_st, GraphStatus::Queued);
            if label.is_some() {
                existing.label = label;
            }
        } else {
            let ix = flow_edges.len();
            edge_ix_by_pair.insert((from, to), ix);
            flow_edges.push(GraphFlowEdge {
                from: from.to_owned(),
                to: to.to_owned(),
                label,
                active,
                done,
                faded: !active && !done && matches!(to_st, GraphStatus::Queued),
            });
        }
    }

    // 5. Loop wires into Top Loop Corridor.
    let mut loops: Vec<GraphTalk> = Vec::new();
    for w in loop_wires {
        let from_name = nodes.iter().find(|n| n.id == w.from.node.as_str()).map_or(w.from.node.as_str(), |n| n.name.as_str());
        let to_name = nodes.iter().find(|n| n.id == w.to.node.as_str()).map_or(w.to.node.as_str(), |n| n.name.as_str());
        let retry_text = w.retry.map(|r| format!(" (max {r}×)")).unwrap_or_default();
        let pill = format!("↺ loop back{retry_text}");
        let summary = format!("{from_name} loops back to {to_name}{retry_text}");
        loops.push(GraphTalk {
            id: format!("loop-{}", w.id.as_str()),
            from: w.from.node.as_str().to_owned(),
            to: w.to.node.as_str().to_owned(),
            pill,
            summary,
            kind: MessageKind::Handoff,
            messages: Vec::new(),
            is_loop: true,
        });
    }

    // 6. Group live agent-to-agent messages into GraphTalks (plus configured can-ask wires).
    if let Some(lead_id) =
        nodes.iter().find(|n| n.is_lead).map(|n| n.id.clone()).or_else(|| dove_flow::validate::entry_agent(flow).map(|id| id.to_string()))
    {
        agent_to_node.entry("lead".to_owned()).or_insert_with(|| lead_id.clone());
        agent_to_node.entry("Lead".to_owned()).or_insert(lead_id);
    }
    let allow_name_fallback = run.is_some_and(|r| r.replayed);
    let mut talks = group_messages_into_talks(messages, &nodes, &agent_to_node, allow_name_fallback);
    for w in can_talk_wires {
        let from = w.from.node.as_str();
        let to = w.to.node.as_str();
        let already = talks.iter().any(|t| (t.from == from && t.to == to) || (t.from == to && t.to == from));
        if !already {
            let purpose = w.ask.as_ref().map(|a| a.purpose.trim()).filter(|p| !p.is_empty()).unwrap_or("can ask");
            let from_name = nodes.iter().find(|n| n.id == from).map_or(from, |n| n.name.as_str());
            let to_name = nodes.iter().find(|n| n.id == to).map_or(to, |n| n.name.as_str());
            talks.push(GraphTalk {
                id: format!("wire-talk-{}", w.id.as_str()),
                from: from.to_owned(),
                to: to.to_owned(),
                pill: format!("💬 {}", clip_line(purpose, 20)),
                summary: format!("{from_name} ↔ {to_name} · {purpose}"),
                kind: MessageKind::Question,
                messages: Vec::new(),
                is_loop: false,
            });
        }
    }

    // Update talk counts per node.
    for node in &mut nodes {
        node.talk_count = talks.iter().chain(&loops).filter(|t| t.from == node.id || t.to == node.id).count();
    }

    if columns.is_empty() {
        columns.push("FLOW".to_owned());
    }

    let elapsed_str = runs::took(session.elapsed().as_millis() as u64, false);
    let cost = crate::spending::task_cost(session).or_else(|| run.map(|r| r.spent_usd).filter(|c| *c > 0.0));
    let subtitle = match cost {
        Some(c) if c > 0.0 => format!("Custom flow · {} · {elapsed_str} · {}", fv.name, runs::money(c)),
        _ => format!("Custom flow · {} · {elapsed_str}", fv.name),
    };
    let tldr = summarize_tldr(&nodes, &talks, &loops);

    GraphScene { title: title.to_owned(), subtitle, tldr, columns, nodes, flow_edges, talks, loops }
}

fn build_flock_team_scene(session: &AgentSession, title: &str, cx: &App) -> GraphScene {
    let subagents = session.subagents();
    let messages = session.messages();
    let lead_model = session.models().0.as_deref().map(short_model).unwrap_or_else(|| "Flock".to_owned());
    let lead_cost = crate::spending::task_cost(session);
    let lead_elapsed_ms = Some(session.elapsed().as_millis() as u64);

    let has_reviewers = subagents.iter().any(is_review_agent)
        || tasks::plan_rows(session.items(), subagents)
            .iter()
            .any(|row| row.agent.is_none() && matches!(row.role, Some(Role::Reviewer | Role::Tester)));
    let has_nested = subagents.iter().any(|s| s.parent.is_some());

    let mut columns = vec!["PLAN / LEAD".to_owned()];
    if !subagents.is_empty() || has_reviewers {
        columns.push("WORKERS".to_owned());
    }
    if has_nested {
        columns.push("SUB-WORKERS".to_owned());
    }
    if has_reviewers {
        columns.push("REVIEW & TEST".to_owned());
    }
    let review_col = columns.len().saturating_sub(1);
    let worker_col = 1usize.min(columns.len().saturating_sub(1));
    let nested_col = if has_nested { 2usize.min(columns.len().saturating_sub(1)) } else { worker_col };

    let active_workers = subagents.iter().filter(|s| matches!(s.status, Status::Working | Status::Starting)).count();
    let lead_status = if session.needs_you() && !subagents.iter().any(|s| matches!(s.status, Status::NeedsYou)) {
        GraphStatus::NeedsYou
    } else if matches!(session.status(), Status::Working | Status::Starting) {
        if active_workers > 0 { GraphStatus::Waiting } else { GraphStatus::Working }
    } else if matches!(session.status(), Status::Failed(_)) {
        GraphStatus::Failed
    } else if matches!(session.status(), Status::Done | Status::Exited | Status::Idle) && !session.items().is_empty() {
        GraphStatus::Done
    } else {
        GraphStatus::Waiting
    };

    let lead_tldr = if active_workers > 0 {
        format!("Coordinating {} {}", active_workers, if active_workers == 1 { "agent" } else { "agents" })
    } else if matches!(lead_status, GraphStatus::Working) {
        session
            .items()
            .iter()
            .rev()
            .find_map(|item| match item {
                dove_agents::Item::Tool(call)
                    if matches!(call.status, dove_agents::ToolStatus::Running | dove_agents::ToolStatus::Pending) =>
                {
                    Some(clip_line(&call.title, 46))
                }
                _ => None,
            })
            .unwrap_or_else(|| "Planning & coordinating…".to_owned())
    } else if matches!(lead_status, GraphStatus::NeedsYou) {
        session.approvals().next().map(|a| clip_line(&a.title, 46)).unwrap_or_else(|| "Waiting for your input".to_owned())
    } else {
        "Finished coordinating".to_owned()
    };

    let lead_detail = session
        .items()
        .iter()
        .rev()
        .find_map(|item| match item {
            dove_agents::Item::Assistant { text, .. } if !text.trim().is_empty() => Some(clip_line(text, 160)),
            _ => None,
        })
        .unwrap_or_else(|| lead_tldr.clone());

    let mut nodes: Vec<GraphNode> = vec![GraphNode {
        id: LEAD_NODE_ID.to_owned(),
        name: "Flock Lead".to_owned(),
        role_label: "Lead".to_owned(),
        status: lead_status,
        color: GraphColor::Blue,
        col: 0,
        tldr: lead_tldr,
        detail: lead_detail,
        meta: format_node_meta(&lead_model, lead_elapsed_ms, lead_cost.unwrap_or(0.0), 0),
        talk_count: 0,
        agent_name: None,
        elapsed_ms: lead_elapsed_ms,
        is_lead: true,
    }];

    let mut agent_to_node: HashMap<String, String> = HashMap::new();
    agent_to_node.insert("lead".to_owned(), LEAD_NODE_ID.to_owned());
    agent_to_node.insert("Flock Lead".to_owned(), LEAD_NODE_ID.to_owned());

    let worker_palette = [GraphColor::Teal, GraphColor::Purple, GraphColor::Green, GraphColor::Amber, GraphColor::Orange];
    let mut worker_node_ids: Vec<String> = Vec::new();
    let mut review_node_ids: Vec<String> = Vec::new();

    for (idx, sub) in subagents.iter().enumerate() {
        let id = format!("agent-{}", sub.id);
        let role = tasks::agent_role(sub);
        let is_review = is_review_agent(sub);
        let col = if is_review {
            review_col
        } else if sub.parent.is_some() {
            nested_col
        } else {
            worker_col
        };

        let color = if is_review { GraphColor::from_role(role) } else { worker_palette[idx % worker_palette.len()] };

        let status = status_of_subagent(sub);
        let model = sub.model.as_deref().map(short_model).unwrap_or_else(|| lead_model.clone());
        let spend = sub.usage.cost_usd.unwrap_or(0.0);
        let tldr =
            sub.activity.as_deref().filter(|a| !a.is_empty() && *a != "yield").map(|a| clip_line(a, 46)).unwrap_or_else(|| match status {
                GraphStatus::Done => {
                    let files = worker_file_count(session, sub, cx);
                    if files > 0 { format!("Done · {files} {}", if files == 1 { "file" } else { "files" }) } else { "Done".to_owned() }
                }
                GraphStatus::Failed => "Stopped with error".to_owned(),
                GraphStatus::NeedsYou => "Waiting for your approval".to_owned(),
                _ => clip_line(&first_line(&sub.task), 46),
            });

        agent_to_node.insert(sub.name.clone(), id.clone());
        agent_to_node.insert(sub.id.to_string(), id.clone());

        if is_review {
            review_node_ids.push(id.clone());
        } else if sub.parent.is_none() {
            worker_node_ids.push(id.clone());
        }

        nodes.push(GraphNode {
            id,
            name: sub.name.clone(),
            role_label: role.label().to_owned(),
            status,
            color,
            col,
            tldr,
            detail: clip_line(&sub.task, 200),
            meta: format_node_meta(&model, sub.ran_ms, spend, 0),
            talk_count: 0,
            agent_name: Some(sub.name.clone()),
            elapsed_ms: sub.ran_ms,
            is_lead: false,
        });
    }

    // Add queued planned steps that don't have a spawned agent yet.
    for (ix, row) in tasks::plan_rows(session.items(), subagents).into_iter().enumerate() {
        if row.agent.is_some() || row.status == PlanStatus::Done {
            continue;
        }
        let Some(role) = row.role else { continue };
        let is_review = matches!(role, Role::Reviewer | Role::Tester);
        let id = format!("planned-{ix}");
        let col = if is_review { review_col } else { worker_col };
        if is_review {
            review_node_ids.push(id.clone());
        }
        nodes.push(GraphNode {
            id,
            name: role.label().to_owned(),
            role_label: role.label().to_owned(),
            status: GraphStatus::Queued,
            color: GraphColor::from_role(role),
            col,
            tldr: format!("Queued · {}", clip_line(&row.text, 36)),
            detail: row.text,
            meta: "waiting".to_owned(),
            talk_count: 0,
            agent_name: None,
            elapsed_ms: None,
            is_lead: false,
        });
    }

    // Build forward flow edges: Lead -> Workers -> Reviewers.
    let node_status: HashMap<&str, GraphStatus> = nodes.iter().map(|n| (n.id.as_str(), n.status)).collect();
    let mut flow_edges: Vec<GraphFlowEdge> = Vec::new();
    for sub in subagents {
        let to_id = format!("agent-{}", sub.id);
        let is_review = is_review_agent(sub);
        if is_review && !worker_node_ids.is_empty() {
            // Connect workers -> reviewer for a clear left-to-right pipeline.
            for wid in &worker_node_ids {
                let w_st = node_status.get(wid.as_str()).copied().unwrap_or(GraphStatus::Queued);
                let r_st = node_status.get(to_id.as_str()).copied().unwrap_or(GraphStatus::Queued);
                flow_edges.push(GraphFlowEdge {
                    from: wid.clone(),
                    to: to_id.clone(),
                    label: None,
                    active: matches!(r_st, GraphStatus::Working | GraphStatus::NeedsYou),
                    done: matches!(w_st, GraphStatus::Done) && matches!(r_st, GraphStatus::Done | GraphStatus::Working),
                    faded: matches!(r_st, GraphStatus::Queued),
                });
            }
        } else {
            let from_id = sub.parent.as_deref().and_then(|p| agent_to_node.get(p).cloned()).unwrap_or_else(|| LEAD_NODE_ID.to_owned());
            let to_st = node_status.get(to_id.as_str()).copied().unwrap_or(GraphStatus::Queued);
            flow_edges.push(GraphFlowEdge {
                from: from_id,
                to: to_id,
                label: matches!(to_st, GraphStatus::Done).then(|| "done".to_owned()),
                active: matches!(to_st, GraphStatus::Working | GraphStatus::NeedsYou),
                done: matches!(to_st, GraphStatus::Done),
                faded: matches!(to_st, GraphStatus::Queued),
            });
        }
    }
    // Connect workers -> planned review steps too.
    for rid in &review_node_ids {
        if !rid.starts_with("planned-") {
            continue;
        }
        if worker_node_ids.is_empty() {
            flow_edges.push(GraphFlowEdge {
                from: LEAD_NODE_ID.to_owned(),
                to: rid.clone(),
                label: None,
                active: false,
                done: false,
                faded: true,
            });
        } else {
            for wid in &worker_node_ids {
                flow_edges.push(GraphFlowEdge { from: wid.clone(), to: rid.clone(), label: None, active: false, done: false, faded: true });
            }
        }
    }

    // Group agent-to-agent messages into GraphTalks.
    let talks = group_messages_into_talks(messages, &nodes, &agent_to_node, true);
    for node in &mut nodes {
        node.talk_count = talks.iter().filter(|t| t.from == node.id || t.to == node.id).count();
    }

    let elapsed_str = runs::took(session.elapsed().as_millis() as u64, false);
    let subtitle = match lead_cost {
        Some(c) if c > 0.0 => format!("Default team (Flock) · {elapsed_str} · {}", runs::money(c)),
        _ => format!("Default team (Flock) · {elapsed_str}"),
    };
    let tldr = summarize_tldr(&nodes, &talks, &[]);

    GraphScene { title: title.to_owned(), subtitle, tldr, columns, nodes, flow_edges, talks, loops: Vec::new() }
}

/// Build parallel Gantt lanes + vertical talk markers for Timeline + Talks mode.
pub fn build_timeline(session: &AgentSession, scene: &GraphScene) -> (Vec<TimelineLane>, Vec<TimelineTalk>) {
    let total_ms = session.elapsed().as_millis().max(1_000) as f32;
    let mut lanes: Vec<TimelineLane> = Vec::with_capacity(scene.nodes.len());
    let mut node_to_lane: HashMap<&str, usize> = HashMap::new();

    for (idx, node) in scene.nodes.iter().enumerate() {
        let (start_frac, end_frac) = if node.is_lead || node.col == 0 {
            (0.0, 1.0)
        } else if matches!(node.status, GraphStatus::Queued) {
            (0.92, 1.0)
        } else {
            let dur_frac = node.elapsed_ms.map(|ms| (ms as f32 / total_ms).clamp(0.12, 0.92)).unwrap_or(0.65);
            let start = ((node.col as f32) * 0.08).min(0.35);
            let end = match node.status {
                GraphStatus::Working | GraphStatus::NeedsYou | GraphStatus::Waiting => 1.0,
                _ => (start + dur_frac).min(0.98),
            };
            (start, end.max(start + 0.08))
        };
        node_to_lane.insert(node.id.as_str(), idx);
        lanes.push(TimelineLane {
            node_id: node.id.clone(),
            name: node.name.clone(),
            color: node.color,
            status: node.status,
            start_frac,
            end_frac,
            label: node.tldr.clone(),
        });
    }

    let n_talks = scene.talks.len().max(1);
    let talks: Vec<TimelineTalk> = scene
        .talks
        .iter()
        .enumerate()
        .filter_map(|(i, talk)| {
            let from_lane = *node_to_lane.get(talk.from.as_str())?;
            let to_lane = *node_to_lane.get(talk.to.as_str())?;
            let frac = 0.22 + (i as f32 + 0.5) / (n_talks as f32) * 0.62;
            let from_name = &lanes[from_lane].name;
            let to_name = &lanes[to_lane].name;
            Some(TimelineTalk { talk_id: talk.id.clone(), label: format!("💬 {from_name} ↔ {to_name}"), frac: frac.clamp(0.12, 0.88) })
        })
        .collect();

    (lanes, talks)
}

fn group_messages_into_talks(
    messages: &[FlockMessage],
    nodes: &[GraphNode],
    agent_to_node: &HashMap<String, String>,
    allow_name_fallback: bool,
) -> Vec<GraphTalk> {
    let resolve = |raw: &str| -> Option<String> {
        let trimmed = raw.trim();
        if let Some(found) = agent_to_node.get(trimmed) {
            return Some(found.clone());
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower == "lead" || lower == "team lead" || lower == "flock lead" {
            if let Some(lead) = agent_to_node.get("lead").or_else(|| agent_to_node.get("Lead")) {
                return Some(lead.clone());
            }
            if let Some(lead) = nodes.iter().find(|n| n.is_lead) {
                return Some(lead.id.clone());
            }
            if allow_name_fallback {
                return nodes.first().map(|n| n.id.clone());
            }
            return None;
        }
        if !allow_name_fallback {
            return None;
        }
        // Fallback: case-insensitive match against node names or ids.
        nodes.iter().find(|n| n.name.to_ascii_lowercase() == lower || n.id.to_ascii_lowercase() == lower).map(|n| n.id.clone())
    };

    let mut grouped: Vec<((String, String), Vec<TalkMessage>)> = Vec::new();
    let mut index_of: HashMap<(String, String), usize> = HashMap::new();

    for msg in messages {
        let Some(from_id) = resolve(&msg.from) else { continue };
        // Recipient can be comma-separated (`"Terrain, Physics"`) or a channel (`#flock`).
        let targets: Vec<String> = msg.to.split(',').filter_map(resolve).filter(|to_id| *to_id != from_id).collect();
        for to_id in targets {
            let key = if from_id <= to_id { (from_id.clone(), to_id.clone()) } else { (to_id.clone(), from_id.clone()) };
            let from_name = nodes.iter().find(|n| n.id == from_id).map_or_else(|| msg.from.to_string(), |n| n.name.clone());
            let to_name = nodes.iter().find(|n| n.id == to_id).map_or_else(|| msg.to.to_string(), |n| n.name.clone());
            let tm = TalkMessage { from_name, to_name, kind: msg.kind, body: msg.body.clone() };
            if let Some(&ix) = index_of.get(&key) {
                grouped[ix].1.push(tm);
            } else {
                let ix = grouped.len();
                index_of.insert(key.clone(), ix);
                grouped.push((key, vec![tm]));
            }
        }
    }

    grouped
        .into_iter()
        .enumerate()
        .map(|(ix, ((from, to), msgs))| {
            let latest = msgs.last().expect("non-empty group");
            let count = msgs.len();
            let prefix = match latest.kind {
                MessageKind::Result => "↩",
                MessageKind::Handoff => "⇢",
                MessageKind::Question | MessageKind::Answer => "💬",
                MessageKind::Message => "💬",
            };
            let snippet = clip_line(&first_line(&latest.body), 20);
            let pill = if count > 1 { format!("{prefix} {snippet} ({count})") } else { format!("{prefix} {snippet}") };
            let from_name = nodes.iter().find(|n| n.id == from).map_or(from.as_str(), |n| n.name.as_str());
            let to_name = nodes.iter().find(|n| n.id == to).map_or(to.as_str(), |n| n.name.as_str());
            let summary = format!("{from_name} ↔ {to_name} · {}", clip_line(&first_line(&latest.body), 64));
            GraphTalk { id: format!("talk-{ix}"), from, to, pill, summary, kind: latest.kind, messages: msgs, is_loop: false }
        })
        .collect()
}

/// Auto-derive a concise 1-line TL;DR from live nodes, talks, and loops.
pub fn summarize_tldr(nodes: &[GraphNode], talks: &[GraphTalk], loops: &[GraphTalk]) -> String {
    let working: Vec<&GraphNode> = nodes.iter().filter(|n| n.status == GraphStatus::Working).collect();
    let needs_you: Vec<&GraphNode> = nodes.iter().filter(|n| n.status == GraphStatus::NeedsYou).collect();
    let done = nodes.iter().filter(|n| n.status == GraphStatus::Done).count();
    let failed = nodes.iter().filter(|n| n.status == GraphStatus::Failed).count();

    let mut parts: Vec<String> = Vec::new();
    if !working.is_empty() {
        if working.len() == 1 {
            parts.push(format!("{} is active ({})", working[0].name, clip_line(&working[0].tldr, 36)));
        } else {
            parts.push(format!("{} agents working in parallel", working.len()));
        }
    } else if done > 0 && done == nodes.len() {
        parts.push(format!("All {done} steps finished"));
    } else if failed > 0 {
        parts.push(format!("{failed} {} stopped with an error", if failed == 1 { "agent" } else { "agents" }));
    } else {
        parts.push(format!("{} {} in graph", nodes.len(), if nodes.len() == 1 { "agent" } else { "agents" }));
    }

    if let Some(latest_talk) = talks.last() {
        parts.push(clip_line(&latest_talk.summary, 52));
    } else if !loops.is_empty() {
        parts.push(format!("{} feedback {}", loops.len(), if loops.len() == 1 { "loop" } else { "loops" }));
    }

    if !needs_you.is_empty() {
        parts.push(format!("{} {} your input", needs_you.len(), if needs_you.len() == 1 { "needs" } else { "need" }));
    }
    parts.join(" · ")
}

fn is_review_agent(sub: &Subagent) -> bool {
    if matches!(tasks::agent_role(sub), Role::Reviewer | Role::Tester) {
        return true;
    }
    let lower = sub.name.to_ascii_lowercase();
    lower.contains("review") || lower.contains("test") || lower.contains("qa") || lower.contains("verify")
}

fn status_of_subagent(sub: &Subagent) -> GraphStatus {
    match &sub.status {
        Status::NeedsYou => GraphStatus::NeedsYou,
        Status::Working | Status::Starting => {
            if sub.activity.as_deref().is_some_and(|a| a.starts_with("wait_agents")) {
                GraphStatus::Waiting
            } else {
                GraphStatus::Working
            }
        }
        Status::Done | Status::Exited | Status::Idle => GraphStatus::Done,
        Status::Failed(_) => GraphStatus::Failed,
        Status::Interrupted => GraphStatus::NeedsYou,
    }
}

fn worker_file_count(session: &AgentSession, sub: &Subagent, _cx: &App) -> usize {
    let mut files: HashSet<&std::path::Path> = HashSet::new();
    for edit in session.worker_edits() {
        if edit.agent == sub.id || edit.agent.as_ref() == sub.name.as_str() {
            for path in &edit.call.locations {
                files.insert(path.as_path());
            }
            if let Some(diff) = &edit.call.diff {
                files.insert(diff.path.as_path());
            }
        }
    }
    files.len()
}

fn default_node_tldr(node: &Node, status: GraphStatus) -> String {
    match status {
        GraphStatus::Working => match &node.kind {
            NodeKind::RunTests { .. } => "Running tests…".to_owned(),
            NodeKind::RunCommand { .. } => "Running command…".to_owned(),
            NodeKind::Build { .. } => "Building…".to_owned(),
            NodeKind::Branch { .. } => "Evaluating condition…".to_owned(),
            _ => "Working…".to_owned(),
        },
        GraphStatus::Done => "Done".to_owned(),
        GraphStatus::NeedsYou => "Waiting on you".to_owned(),
        GraphStatus::Failed => "Failed".to_owned(),
        GraphStatus::Waiting => "Waiting for upstream".to_owned(),
        GraphStatus::Queued => "Queued".to_owned(),
    }
}

fn node_kind_label(kind: &NodeKind) -> &'static str {
    if kind.is_trigger() {
        return "Trigger";
    }
    match kind {
        NodeKind::Agent(_) => "Agent",
        NodeKind::TeamLead(_) => "Lead",
        NodeKind::Swarm { .. } => "Team",
        NodeKind::Branch { .. } => "Check",
        NodeKind::LoopUntil { .. } => "Loop",
        NodeKind::RunTests { .. } => "Tests",
        NodeKind::RunCommand { .. } => "Command",
        NodeKind::Build { .. } => "Build",
        NodeKind::AskMeFirst { .. } => "Ask me",
        NodeKind::ReportToYou(_) => "Report",
        NodeKind::OpenPullRequest { .. } => "PR",
        _ => "Step",
    }
}

fn format_node_meta(model: &str, elapsed_ms: Option<u64>, spend_usd: f64, copies: usize) -> String {
    let mut parts = vec![clip_line(model, 16)];
    if copies > 1 {
        parts.push(format!("{copies}×"));
    }
    if let Some(ms) = elapsed_ms.filter(|&ms| ms >= 500) {
        parts.push(runs::took(ms, false));
    }
    if spend_usd > 0.0005 {
        parts.push(runs::money(spend_usd));
    }
    parts.join(" · ")
}

fn short_model(selector: &str) -> String {
    selector.rsplit('/').next().unwrap_or(selector).split(':').next().unwrap_or(selector).to_owned()
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_owned()
}

fn clip_line(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let clipped: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{clipped}…") } else { clipped }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_node(id: &str, name: &str, col: usize, status: GraphStatus) -> GraphNode {
        GraphNode {
            id: id.into(),
            name: name.into(),
            role_label: "Worker".into(),
            status,
            color: GraphColor::Teal,
            col,
            tldr: "working".into(),
            detail: "working".into(),
            meta: "12s".into(),
            talk_count: 0,
            agent_name: None,
            elapsed_ms: Some(12_000),
            is_lead: col == 0,
        }
    }

    fn mk_edge(_id: &str, from: &str, to: &str) -> GraphFlowEdge {
        GraphFlowEdge { from: from.into(), to: to.into(), label: None, active: true, done: false, faded: false }
    }

    fn mk_talk(id: &str, from: &str, to: &str, is_loop: bool) -> GraphTalk {
        GraphTalk {
            id: id.into(),
            from: from.into(),
            to: to.into(),
            pill: format!("💬 {from}↔{to}"),
            summary: format!("{from} talked to {to}"),
            kind: MessageKind::Question,
            messages: Vec::new(),
            is_loop,
        }
    }

    /// Strict interior check: does axis-aligned segment (a -> b) cut through
    /// the interior of `rect` (shrunk by 1px so boundary touches at ports are allowed)?
    fn segment_cuts_rect(a: Point2, b: Point2, rect: Rect2) -> bool {
        let inset = Rect2::new(rect.x + 1.5, rect.y + 1.5, (rect.w - 3.0).max(0.0), (rect.h - 3.0).max(0.0));
        let steps = 20;
        for i in 1..steps {
            let t = i as f32 / steps as f32;
            let x = a.x + (b.x - a.x) * t;
            let y = a.y + (b.y - a.y) * t;
            if x > inset.x && x < inset.right() && y > inset.y && y < inset.bottom() {
                return true;
            }
        }
        false
    }

    fn assert_zero_overlaps(scene: &GraphScene, layout: &GraphLayout) {
        let placed: Vec<(&String, &NodePlacement)> = layout.positions.iter().collect();
        // 1. No two node cards overlap.
        for i in 0..placed.len() {
            for j in (i + 1)..placed.len() {
                assert!(
                    !placed[i].1.rect.intersects(placed[j].1.rect),
                    "cards {} and {} overlap: {:?} vs {:?}",
                    placed[i].0,
                    placed[j].0,
                    placed[i].1.rect,
                    placed[j].1.rect
                );
            }
        }

        // 2. No route polyline cuts through ANY card interior.
        let check_poly = |label: &str, pts: &[Point2]| {
            for seg in pts.windows(2) {
                for (id, p) in &placed {
                    assert!(
                        !segment_cuts_rect(seg[0], seg[1], p.rect),
                        "route {label} segment {:?}->{:?} cuts through card {id} {:?}",
                        seg[0],
                        seg[1],
                        p.rect
                    );
                }
            }
        };

        for fr in &layout.flow_routes {
            let e = &scene.flow_edges[fr.edge_index];
            check_poly(&format!("{}->{}", e.from, e.to), &fr.points);
        }
        for lr in &layout.loop_routes {
            check_poly(&scene.loops[lr.loop_index].id, &lr.points);
        }
        for br in &layout.bus_routes {
            check_poly(&scene.talks[br.talk_index].id, &br.points);
        }
        for pt in &layout.peer_talk_routes {
            let pts = [Point2::new(pt.x, pt.y1), Point2::new(pt.x, pt.y2)];
            check_poly(&scene.talks[pt.talk_index].id, &pts);
        }

        // 3. No talk/loop pill overlaps any card!
        let check_pill = |label: &str, center: Point2| {
            let pill = Rect2::new(center.x - 50.0, center.y - 11.0, 100.0, 22.0);
            for (id, p) in &placed {
                assert!(!pill.intersects(p.rect), "pill {label} {:?} overlaps card {id} {:?}", pill, p.rect);
            }
        };
        for pt in &layout.peer_talk_routes {
            check_pill(&scene.talks[pt.talk_index].id, pt.pill_pos);
        }
        for lr in &layout.loop_routes {
            check_pill(&scene.loops[lr.loop_index].id, lr.pill_pos);
        }
        for br in &layout.bus_routes {
            check_pill(&scene.talks[br.talk_index].id, br.pill_pos);
        }
    }

    #[test]
    fn flock_team_with_peer_and_cross_column_talks_has_zero_overlaps() {
        let scene = GraphScene {
            title: "Build skate game".into(),
            subtitle: "Default team".into(),
            tldr: String::new(),
            columns: vec!["PLAN / LEAD".into(), "WORKERS".into(), "REVIEW".into()],
            nodes: vec![
                mk_node("lead", "Lead", 0, GraphStatus::Waiting),
                mk_node("hud", "HUD", 1, GraphStatus::Done),
                mk_node("terrain", "Terrain", 1, GraphStatus::Working),
                mk_node("physics", "Physics", 1, GraphStatus::NeedsYou),
                mk_node("reviewer", "Reviewer", 2, GraphStatus::Queued),
            ],
            flow_edges: vec![
                mk_edge("e1", "lead", "hud"),
                mk_edge("e2", "lead", "terrain"),
                mk_edge("e3", "lead", "physics"),
                mk_edge("e4", "hud", "reviewer"),
                mk_edge("e5", "terrain", "reviewer"),
                mk_edge("e6", "physics", "reviewer"),
            ],
            talks: vec![
                mk_talk("t1", "terrain", "physics", false),
                mk_talk("t2", "lead", "physics", false),
                mk_talk("t3", "hud", "lead", false),
            ],
            loops: Vec::new(),
        };
        let layout = auto_layout(&scene);
        assert_eq!(layout.peer_talk_routes.len(), 1, "Terrain <-> Physics should sit in dedicated peer talk slot");
        assert_eq!(layout.bus_routes.len(), 2, "Cross-column talks go to bottom bus");
        assert_zero_overlaps(&scene, &layout);
    }

    #[test]
    fn custom_flow_with_loop_and_talks_has_zero_overlaps() {
        let scene = GraphScene {
            title: "Skate flow".into(),
            subtitle: "Custom flow".into(),
            tldr: String::new(),
            columns: vec!["TRIGGER".into(), "DESIGN".into(), "BUILD".into(), "CHECK".into()],
            nodes: vec![
                mk_node("t", "On prompt", 0, GraphStatus::Done),
                mk_node("d", "Designer", 1, GraphStatus::Done),
                mk_node("b", "Builder", 2, GraphStatus::Working),
                mk_node("c", "Playtester", 3, GraphStatus::Waiting),
            ],
            flow_edges: vec![mk_edge("e1", "t", "d"), mk_edge("e2", "d", "b"), mk_edge("e3", "b", "c")],
            talks: vec![mk_talk("ct1", "b", "d", false)],
            loops: vec![mk_talk("lp1", "c", "b", true)],
        };
        let layout = auto_layout(&scene);
        assert_eq!(layout.loop_routes.len(), 1);
        assert_zero_overlaps(&scene, &layout);
    }

    #[test]
    fn large_9_agent_swarm_with_skip_edges_and_many_talks_has_zero_overlaps() {
        let scene = GraphScene {
            title: "Swarm stress test".into(),
            subtitle: "8 agents".into(),
            tldr: String::new(),
            columns: vec!["LEAD".into(), "EXPLORE".into(), "BUILD".into(), "VERIFY".into()],
            nodes: vec![
                mk_node("lead", "Lead", 0, GraphStatus::Waiting),
                mk_node("e1", "Explorer A", 1, GraphStatus::Done),
                mk_node("e2", "Explorer B", 1, GraphStatus::Done),
                mk_node("b1", "Backend", 2, GraphStatus::Working),
                mk_node("b2", "Frontend", 2, GraphStatus::Working),
                mk_node("b3", "Audio", 2, GraphStatus::Done),
                mk_node("b4", "Physics", 2, GraphStatus::Working),
                mk_node("v1", "Tester", 3, GraphStatus::NeedsYou),
                mk_node("v2", "Reviewer", 3, GraphStatus::Queued),
            ],
            flow_edges: vec![
                mk_edge("f1", "lead", "e1"),
                mk_edge("f2", "lead", "e2"),
                mk_edge("f3", "lead", "b3"), // Skip-column edge!
                mk_edge("f4", "e1", "b1"),
                mk_edge("f5", "e2", "b2"),
                mk_edge("f6", "e2", "b4"),
                mk_edge("f7", "b1", "v1"),
                mk_edge("f8", "b2", "v1"),
                mk_edge("f9", "b4", "v2"),
            ],
            talks: vec![
                mk_talk("s1", "b1", "b2", false),
                mk_talk("s2", "b4", "b3", false),
                mk_talk("s3", "e1", "b1", false),
                mk_talk("s4", "b2", "v1", false),
                mk_talk("s5", "lead", "v1", false),
            ],
            loops: vec![mk_talk("l1", "v1", "b2", true)],
        };
        let layout = auto_layout(&scene);
        assert_zero_overlaps(&scene, &layout);
    }

    #[test]
    fn empty_scene_and_backward_flow_edge_do_not_panic_or_overlap() {
        let empty = GraphScene {
            title: "Empty".into(),
            subtitle: String::new(),
            tldr: String::new(),
            columns: Vec::new(),
            nodes: Vec::new(),
            flow_edges: Vec::new(),
            talks: Vec::new(),
            loops: Vec::new(),
        };
        let empty_layout = auto_layout(&empty);
        assert!(empty_layout.total_w.is_finite() && empty_layout.total_w > 0.0);
        assert!(empty_layout.total_h.is_finite() && empty_layout.total_h > 0.0);
        assert!(empty_layout.positions.is_empty());

        // Backward flow edge spanning across an intermediate column must route
        // around cards rather than cutting through the middle column.
        let backward = GraphScene {
            title: "Backward".into(),
            subtitle: String::new(),
            tldr: String::new(),
            columns: vec!["A".into(), "B".into(), "C".into()],
            nodes: vec![
                mk_node("a", "Start", 0, GraphStatus::Done),
                mk_node("b", "Middle", 1, GraphStatus::Done),
                mk_node("c", "End", 2, GraphStatus::Working),
            ],
            flow_edges: vec![mk_edge("e1", "a", "b"), mk_edge("e2", "b", "c"), mk_edge("back", "c", "a")],
            talks: Vec::new(),
            loops: Vec::new(),
        };
        let layout = auto_layout(&backward);
        assert_zero_overlaps(&backward, &layout);
    }

    #[test]
    fn partition_flow_wires_keeps_forward_no_branch_in_dag_and_loops_back_edges() {
        use dove_flow::{AfterLimit, NodeId, PortId, PortRef, Wire, WireId};

        let mk_flow_node =
            |id: &str, kind: NodeKind| Node { id: NodeId::new(id), at: [0.0, 0.0], kind, name: id.into(), color: None, off: false };
        let mk_wire = |id: &str, from: &str, from_port: &str, to: &str, retry: Option<u8>| Wire {
            id: WireId::new(id),
            kind: WireKind::RunsNext,
            from: PortRef { node: NodeId::new(from), port: PortId::new(from_port) },
            to: PortRef { node: NodeId::new(to), port: PortId::new("in") },
            via: Vec::new(),
            ask: None,
            retry,
            after_limit: AfterLimit::default(),
        };

        let nodes = [
            mk_flow_node("trig", NodeKind::OnPrompt),
            mk_flow_node("check", NodeKind::Branch { condition: dove_flow::Condition::Passed }),
            mk_flow_node("yes_step", NodeKind::RunCommand { title: "deploy".into(), command: "deploy".into(), timeout_secs: None }),
            mk_flow_node("no_step", NodeKind::RunCommand { title: "notify".into(), command: "notify".into(), timeout_secs: None }),
        ];
        let node_refs: Vec<&Node> = nodes.iter().collect();
        let wires = [
            mk_wire("w1", "trig", "out", "check", None),
            mk_wire("w2", "check", "yes", "yes_step", None),
            mk_wire("w3", "check", "no", "no_step", None),
            mk_wire("w4", "no_step", "out", "check", None),
        ];

        let (dag, loops, talks, cols) = partition_flow_wires(&node_refs, &wires);
        assert!(talks.is_empty());
        assert_eq!(cols.get("trig"), Some(&0));
        assert_eq!(cols.get("check"), Some(&1));
        assert_eq!(cols.get("yes_step"), Some(&2));
        assert_eq!(cols.get("no_step"), Some(&2), "forward 'no' branch target must sit after the branch, not in column 0");
        assert!(dag.iter().any(|w| w.id.as_str() == "w3"), "forward 'no' wire stays in DAG");
        assert_eq!(loops.len(), 1);
        assert_eq!(loops[0].id.as_str(), "w4", "true back-edge becomes a loop wire");
    }

    #[test]
    fn custom_flow_scene_scopes_subagents_and_talks_to_active_run() {
        use dove_agents::{ChosenBy, Event, FlowEvent, RunOutcome, Usage};
        use dove_flow::{AfterLimit, AgentNode, NodeId, PortId, PortRef, Wire, WireId};

        let mut flow = dove_flow::default_flow(&[], false);
        flow.id = dove_flow::FlowId::new("custom-pipeline");
        flow.name = "Build Pipeline".into();
        flow.graph.nodes = vec![
            Node { id: NodeId::new("trig"), at: [0., 0.], kind: NodeKind::OnPrompt, name: "On prompt".into(), color: None, off: false },
            Node {
                id: NodeId::new("coder"),
                at: [200., 0.],
                kind: NodeKind::Agent(AgentNode::default()),
                name: "Coder".into(),
                color: None,
                off: false,
            },
            Node {
                id: NodeId::new("reviewer"),
                at: [400., 0.],
                kind: NodeKind::Agent(AgentNode::default()),
                name: "Reviewer".into(),
                color: None,
                off: false,
            },
        ];
        flow.graph.wires = vec![
            Wire {
                id: WireId::new("w1"),
                kind: WireKind::RunsNext,
                from: PortRef { node: NodeId::new("trig"), port: PortId::new("then") },
                to: PortRef { node: NodeId::new("coder"), port: PortId::new("start") },
                via: Vec::new(),
                ask: None,
                retry: None,
                after_limit: AfterLimit::default(),
            },
            Wire {
                id: WireId::new("w2"),
                kind: WireKind::RunsNext,
                from: PortRef { node: NodeId::new("coder"), port: PortId::new("then") },
                to: PortRef { node: NodeId::new("reviewer"), port: PortId::new("start") },
                via: Vec::new(),
                ask: None,
                retry: None,
                after_limit: AfterLimit::default(),
            },
        ];
        let flow_json = dove_flow::to_json(&flow);
        let mk_sub = |name: &str, node: &str, status: Status, task: &str| Subagent {
            id: name.into(),
            name: name.to_owned(),
            task: task.to_owned(),
            status,
            usage: Usage::default(),
            role: None,
            model: Some("openai/gpt-5".into()),
            activity: Some(format!("{name} activity")),
            parent: None,
            agent: None,
            node: Some(node.into()),
            isolated: false,
            ran_ms: Some(4_000),
        };

        let mut session = crate::agents::tests::session_in("/work/demo");
        // Run #1 completes both Coder and Reviewer and exchanges a talk message.
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "custom-pipeline".into(),
                    name: "Build Pipeline".into(),
                    rev: 1,
                    chosen_by: ChosenBy::Project,
                    file: flow_json.into(),
                }),
                Event::Flow(FlowEvent::RunStarted { run: "r1".into(), trigger: "trig".into(), at: 100, budget_usd: None }),
                Event::Flow(FlowEvent::Node { run: "r1".into(), node: "trig".into(), state: NodeState::Done, detail: None }),
                Event::Flow(FlowEvent::Copy { run: "r1".into(), node: "coder".into(), agent: "Coder".into(), state: NodeState::Done }),
                Event::Flow(FlowEvent::Node { run: "r1".into(), node: "coder".into(), state: NodeState::Done, detail: None }),
                Event::Flow(FlowEvent::Copy {
                    run: "r1".into(),
                    node: "reviewer".into(),
                    agent: "Reviewer".into(),
                    state: NodeState::Done,
                }),
                Event::Flow(FlowEvent::Node { run: "r1".into(), node: "reviewer".into(), state: NodeState::Done, detail: None }),
                Event::Subagents(vec![
                    mk_sub("Coder", "coder", Status::Done, "Run 1 coder task"),
                    mk_sub("Reviewer", "reviewer", Status::Done, "Run 1 reviewer task"),
                ]),
                Event::AgentMessage {
                    id: "m1".into(),
                    from: "Coder".into(),
                    to: "Reviewer".into(),
                    body: "Run 1 question".into(),
                    at: 110,
                    kind: MessageKind::Question,
                    reply_to: None,
                },
                Event::Flow(FlowEvent::RunFinished {
                    run: "r1".into(),
                    outcome: RunOutcome::Success,
                    cost_usd: 0.12,
                    duration_ms: 4_000,
                    files: None,
                }),
            ],
        );

        let fv1 = session.flow().unwrap();
        let scene1 = build_custom_flow_scene(&session, "Task", fv1, &flow);
        assert_eq!(scene1.nodes.iter().find(|n| n.id == "coder").unwrap().status, GraphStatus::Done);
        assert_eq!(scene1.nodes.iter().find(|n| n.id == "reviewer").unwrap().status, GraphStatus::Done);
        assert_eq!(scene1.talks.len(), 1, "Run #1 shows its talk line");

        // Run #2 starts: trigger is Done, coder & reviewer have NOT started yet.
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::RunStarted { run: "r2".into(), trigger: "trig".into(), at: 500, budget_usd: None }),
                Event::Flow(FlowEvent::Node { run: "r2".into(), node: "trig".into(), state: NodeState::Done, detail: None }),
            ],
        );

        let fv2 = session.flow().unwrap();
        let scene2 = build_custom_flow_scene(&session, "Task", fv2, &flow);
        let coder2 = scene2.nodes.iter().find(|n| n.id == "coder").unwrap();
        let reviewer2 = scene2.nodes.iter().find(|n| n.id == "reviewer").unwrap();
        assert_eq!(coder2.status, GraphStatus::Queued, "unstarted Run #2 node must not inherit Run #1 Done");
        assert_eq!(coder2.agent_name, None, "unstarted Run #2 node must not inherit Run #1 subagent");
        assert_eq!(reviewer2.status, GraphStatus::Queued);
        assert!(scene2.talks.is_empty(), "Run #2 must not inherit Run #1 talk lines");

        // Run #2 spawns Coder-2 and Reviewer-2 and exchanges a Run #2 talk message.
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::Copy { run: "r2".into(), node: "coder".into(), agent: "Coder-2".into(), state: NodeState::Running }),
                Event::Flow(FlowEvent::Node { run: "r2".into(), node: "coder".into(), state: NodeState::Running, detail: None }),
                Event::Subagents(vec![
                    mk_sub("Coder", "coder", Status::Done, "Run 1 coder task"),
                    mk_sub("Reviewer", "reviewer", Status::Done, "Run 1 reviewer task"),
                    mk_sub("Coder-2", "coder", Status::Working, "Run 2 coder task"),
                ]),
                Event::Flow(FlowEvent::Copy {
                    run: "r2".into(),
                    node: "reviewer".into(),
                    agent: "Reviewer-2".into(),
                    state: NodeState::Running,
                }),
                Event::AgentMessage {
                    id: "m2".into(),
                    from: "Coder-2".into(),
                    to: "Reviewer-2".into(),
                    body: "Run 2 question".into(),
                    at: 520,
                    kind: MessageKind::Question,
                    reply_to: None,
                },
            ],
        );

        let fv2_active = session.flow().unwrap();
        let scene2_active = build_custom_flow_scene(&session, "Task", fv2_active, &flow);
        let coder2 = scene2_active.nodes.iter().find(|n| n.id == "coder").unwrap();
        assert_eq!(coder2.status, GraphStatus::Working);
        assert_eq!(coder2.agent_name.as_deref(), Some("Coder-2"));
        assert_eq!(coder2.detail, "Run 2 coder task");
        assert_eq!(scene2_active.talks.len(), 1);
        assert_eq!(scene2_active.talks[0].messages.len(), 1);
        assert_eq!(scene2_active.talks[0].messages[0].body, "Run 2 question");
    }
}
