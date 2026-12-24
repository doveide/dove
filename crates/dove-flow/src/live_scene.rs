//! GPUI-free Live Flow IR Scene Projection, Multi-Lane Division Auto-Layout, and
//! Collapsible Fleet Clustering.
//!
//! Designed as a pure data/geometry abstraction layer (`no GPUI`, `no LLM`, `no OS`)
//! so any frontend renderer (GPUI, custom Rust/wgpu UI, web canvas, or terminal UI)
//! can render Dove's live agent graph, formal verification shields, isolation/taint
//! badges, Top Loop Corridor retries, Bottom Talk Bus contracts, and 2..=60 team
//! division layouts identically.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::{
    Flow, NodeId, NodeKind, TalkMode, WireKind,
    model::Builtin,
    verify::{VerifyPolicy, Violation, verify_flow},
};

pub const CARD_W: f32 = 224.0;
pub const CARD_H: f32 = 88.0;
pub const COL_GAP: f32 = 120.0;
pub const ROW_GAP: f32 = 24.0;
pub const SUB_COL_GAP: f32 = 28.0;
pub const PEER_TALK_GAP: f32 = 54.0;
pub const PAD_X: f32 = 28.0;
pub const TOP_LOOP_BASE: f32 = 20.0;
pub const LOOP_LANE_H: f32 = 34.0;
pub const BUS_LANE_H: f32 = 34.0;
pub const MAX_ROWS_PER_LANE: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

impl Point2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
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

    pub const fn right(&self) -> f32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn overlaps(&self, other: &Self) -> bool {
        self.x < other.right() && other.x < self.right() && self.y < other.bottom() && other.y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatus {
    Queued,
    Working,
    Waiting,
    NeedsYou,
    Done,
    Failed,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Accent {
    Blue,
    Teal,
    Purple,
    Green,
    Amber,
    Orange,
    Pink,
    Grey,
}

/// Formal IR projection attached to a live scene (computed in < 1 ms via `verify_flow`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrProjection {
    pub verified_safe: bool,
    pub violation_count: usize,
    pub talk_mode: TalkMode,
    pub summary_badge: String,
    pub isolated_nodes: HashSet<String>,
    pub aliased_nodes: HashSet<String>,
    pub tainted_nodes: HashSet<String>,
}

/// Project static IR guarantees (V01-V04 verification, talk topology, worktree isolation,
/// taint propagation) directly from any canonical [`Flow`] for live rendering.
pub fn project_ir(flow: &Flow) -> IrProjection {
    let report = verify_flow(flow, VerifyPolicy::default());
    let mut isolated_nodes = HashSet::new();
    let mut aliased_nodes = HashSet::new();
    let mut tainted_nodes = HashSet::new();

    for node in &flow.graph.nodes {
        if let Some(agent) = node.kind.agent()
            && agent.limits.own_worktree
        {
            isolated_nodes.insert(node.id.as_str().to_owned());
        }
        if let NodeKind::Swarm { swarm } = &node.kind
            && let Some(sub) = flow.swarms.get(swarm)
            && sub.graph.nodes.iter().any(|n| n.kind.agent().is_some_and(|a| a.limits.own_worktree))
        {
            isolated_nodes.insert(node.id.as_str().to_owned());
        }
    }
    for v in &report.violations {
        if let Violation::AliasedWorktree { parallel, agents } = v {
            aliased_nodes.insert(parallel.as_str().to_owned());
            for a in agents {
                aliased_nodes.insert(a.as_str().to_owned());
            }
        }
    }
    for (nid, sources) in &report.tainted_nodes {
        if !sources.is_empty() {
            tainted_nodes.insert(nid.as_str().to_owned());
        }
    }

    let talk_label = match flow.talk {
        TalkMode::Wired => "Wired",
        TalkMode::Open => "Open",
    };
    let summary_badge = if report.is_safe() {
        format!("✓ Verified · {talk_label}")
    } else {
        let n = report.violations.len();
        format!("⚠ {n} {} · {talk_label}", if n == 1 { "invariant" } else { "invariants" })
    };

    IrProjection {
        verified_safe: report.is_safe(),
        violation_count: report.violations.len(),
        talk_mode: flow.talk,
        summary_badge,
        isolated_nodes,
        aliased_nodes,
        tainted_nodes,
    }
}

/// Classify a peer message body into a canonical pill prefix (`📜` CONTRACT, `⛔` BLOCKER, `💬`).
pub fn talk_pill_prefix(body: &str) -> &'static str {
    let upper = body.trim().to_ascii_uppercase();
    if upper.starts_with("[CONTRACT") || upper.starts_with("CONTRACT ") {
        "📜"
    } else if upper.starts_with("[BLOCKER") || upper.starts_with("BLOCKER") {
        "⛔"
    } else {
        "💬"
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneNode {
    pub id: String,
    pub name: String,
    pub role_label: String,
    pub status: LiveStatus,
    pub accent: Accent,
    pub col: usize,
    pub tldr: String,
    pub meta: String,
    pub is_lead: bool,
    pub isolated: bool,
    pub aliased: bool,
    pub tainted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneTalk {
    pub id: String,
    pub from: String,
    pub to: String,
    pub pill: String,
    pub is_loop: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneGraph {
    pub title: String,
    pub ir: IrProjection,
    pub columns: Vec<String>,
    pub nodes: Vec<SceneNode>,
    pub edges: Vec<SceneEdge>,
    pub talks: Vec<SceneTalk>,
    pub loops: Vec<SceneTalk>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacedNode {
    pub rect: Rect2,
    pub col: usize,
    pub lane: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub index: usize,
    pub points: Vec<Point2>,
    pub label_pos: Point2,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnSpan {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneLayout {
    pub positions: HashMap<String, PlacedNode>,
    pub edge_routes: Vec<Route>,
    pub peer_talk_routes: Vec<Route>,
    pub loop_routes: Vec<Route>,
    pub bus_routes: Vec<Route>,
    pub columns: Vec<ColumnSpan>,
    pub total_w: f32,
    pub total_h: f32,
}

/// Framework-agnostic renderer trait: implement this for GPUI, wgpu, SVG, HTML, or TUI
/// without changing any flow layout, IR projection, or fleet collapsing logic.
pub trait SceneRenderer {
    type Output;
    fn render(&self, scene: &SceneGraph, layout: &SceneLayout) -> Self::Output;
}

/// Build a live [`SceneGraph`] directly from a canonical [`Flow`] plus live runtime node
/// statuses and active retry counts (100% framework-agnostic).
pub fn scene_from_flow(flow: &Flow, statuses: &HashMap<NodeId, LiveStatus>, retry_counts: &HashMap<String, u32>) -> SceneGraph {
    let ir = project_ir(flow);

    // Compute topological stage columns from forward non-retry control/work edges.
    let mut in_deg: BTreeMap<&str, usize> = flow.graph.nodes.iter().map(|n| (n.id.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for w in &flow.graph.wires {
        if w.retry.is_some() || w.kind == WireKind::CanTalk {
            continue;
        }
        adj.entry(w.from.node.as_str()).or_default().push(w.to.node.as_str());
        if let Some(d) = in_deg.get_mut(w.to.node.as_str()) {
            *d += 1;
        }
    }
    let mut col_of: HashMap<&str, usize> = HashMap::new();
    let mut queue: std::collections::VecDeque<&str> = in_deg.iter().filter(|&(_, &d)| d == 0).map(|(&id, _)| id).collect();
    for &id in &queue {
        col_of.insert(id, 0);
    }
    while let Some(u) = queue.pop_front() {
        let cu = col_of.get(u).copied().unwrap_or(0);
        if let Some(vs) = adj.get(u) {
            for &v in vs {
                let entry = col_of.entry(v).or_insert(0);
                if cu + 1 > *entry {
                    *entry = cu + 1;
                }
                if let Some(d) = in_deg.get_mut(v) {
                    *d = d.saturating_sub(1);
                    if *d == 0 {
                        queue.push_back(v);
                    }
                }
            }
        }
    }

    let mut max_col = 0usize;
    let mut nodes = Vec::new();
    for node in &flow.graph.nodes {
        // Hide invisible plumbing nodes (Parallel/WaitForAll) from visual cards only if desired;
        // keep triggers, agents, swarms, checks, and reports visible with semantic roles.
        if matches!(node.kind, NodeKind::Parallel { .. } | NodeKind::WaitForAll { .. }) {
            continue;
        }
        let col = col_of.get(node.id.as_str()).copied().unwrap_or(0);
        max_col = max_col.max(col);
        let id = node.id.as_str().to_owned();
        let isolated = ir.isolated_nodes.contains(&id);
        let aliased = ir.aliased_nodes.contains(&id);
        let tainted = ir.tainted_nodes.contains(&id);
        let (name, role_label, accent, is_lead) = match &node.kind {
            NodeKind::OnPrompt | NodeKind::OnPrComment { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. } => {
                (if node.name.is_empty() { "Trigger".into() } else { node.name.clone() }, "Trigger".into(), Accent::Blue, true)
            }
            NodeKind::TeamLead(a) => (a.role.clone(), "Lead".into(), Accent::Blue, true),
            NodeKind::Agent(a) => {
                let acc = if a.tools.builtin.contains(&Builtin::EditFiles) { Accent::Green } else { Accent::Purple };
                (a.role.clone(), if a.model.is_empty() { "Agent".into() } else { a.model.clone() }, acc, false)
            }
            NodeKind::Swarm { swarm } => {
                let nm = flow.swarms.get(swarm).map(|s| s.name.clone()).unwrap_or_else(|| swarm.as_str().to_owned());
                (nm, "Squad".into(), Accent::Teal, false)
            }
            NodeKind::RunTests { title, .. } | NodeKind::Build { title, .. } => (title.clone(), "Gate".into(), Accent::Amber, false),
            NodeKind::AskMeFirst { .. } => ("Approval".into(), "Gate".into(), Accent::Orange, false),
            NodeKind::ReportToYou(_) => ("Report".into(), "Output".into(), Accent::Grey, false),
            _ => (if node.name.is_empty() { id.clone() } else { node.name.clone() }, "Step".into(), Accent::Grey, false),
        };
        let mut meta_parts = Vec::new();
        if isolated {
            meta_parts.push("isolated");
        }
        if aliased {
            meta_parts.push("⚠ aliased");
        }
        if tainted {
            meta_parts.push("tainted");
        }
        let status = statuses.get(&node.id).copied().unwrap_or(LiveStatus::Queued);
        nodes.push(SceneNode {
            id,
            name,
            role_label,
            status,
            accent,
            col,
            tldr: String::new(),
            meta: meta_parts.join(" · "),
            is_lead,
            isolated,
            aliased,
            tainted,
        });
    }

    // Compact sparse column indices after omitting Parallel/WaitForAll plumbing.
    let used_cols: Vec<usize> = {
        let mut set: Vec<usize> = nodes.iter().map(|n| n.col).collect();
        set.sort_unstable();
        set.dedup();
        set
    };
    let remap_col: HashMap<usize, usize> = used_cols.iter().enumerate().map(|(i, &c)| (c, i)).collect();
    for n in &mut nodes {
        n.col = remap_col.get(&n.col).copied().unwrap_or(0);
    }
    let visible: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let columns: Vec<String> = (0..used_cols.len().max(1)).map(|i| format!("STAGE {}", i + 1)).collect();

    let mut edges = Vec::new();
    let mut talks = Vec::new();
    let mut loops = Vec::new();
    for (idx, w) in flow.graph.wires.iter().enumerate() {
        let from = w.from.node.as_str();
        let to = w.to.node.as_str();
        if !visible.contains(from) || !visible.contains(to) {
            continue;
        }
        if let Some(max_retry) = w.retry {
            let count = retry_counts.get(w.id.as_str()).copied().unwrap_or(0);
            loops.push(SceneTalk {
                id: format!("loop-{idx}"),
                from: from.to_owned(),
                to: to.to_owned(),
                pill: format!("↺ retry {count} of {max_retry}"),
                is_loop: true,
            });
        } else if w.kind == WireKind::CanTalk {
            let purpose = w.ask.as_ref().map(|a| a.purpose.as_str()).unwrap_or("Can talk");
            let prefix = talk_pill_prefix(purpose);
            talks.push(SceneTalk {
                id: format!("talk-{idx}"),
                from: from.to_owned(),
                to: to.to_owned(),
                pill: format!("{prefix} {}", purpose.chars().take(24).collect::<String>()),
                is_loop: false,
            });
        } else {
            edges.push(SceneEdge { from: from.to_owned(), to: to.to_owned(), label: None, active: false });
        }
    }

    SceneGraph { title: flow.name.clone(), ir, columns, nodes, edges, talks, loops }
}

/// Fold dense stage columns (`> max_per_division` non-lead cards) into collapsible
/// `Division N (K squads)` cards unless expanded in `expanded_divisions`.
pub fn collapse_divisions(scene: &SceneGraph, max_per_division: usize, expanded_divisions: &HashSet<usize>) -> SceneGraph {
    let chunk_sz = max_per_division.max(2);
    let num_cols = scene.columns.len().max(1);
    let mut by_col: Vec<Vec<&SceneNode>> = vec![Vec::new(); num_cols];
    for n in &scene.nodes {
        by_col[n.col.min(num_cols - 1)].push(n);
    }

    let mut nodes = Vec::new();
    let mut remap: HashMap<String, String> = HashMap::new();
    let mut div_counter = 0usize;

    for (c_idx, col_nodes) in by_col.into_iter().enumerate() {
        if col_nodes.len() <= chunk_sz || col_nodes.iter().any(|n| n.is_lead) {
            for n in col_nodes {
                remap.insert(n.id.clone(), n.id.clone());
                nodes.push(n.clone());
            }
            continue;
        }
        for chunk in col_nodes.chunks(chunk_sz) {
            let div_idx = div_counter;
            div_counter += 1;
            if expanded_divisions.contains(&div_idx) {
                for n in chunk {
                    remap.insert(n.id.clone(), n.id.clone());
                    nodes.push((*n).clone());
                }
            } else {
                let div_id = format!("division-{c_idx}-{div_idx}");
                let working = chunk.iter().filter(|n| n.status == LiveStatus::Working).count();
                let failed = chunk.iter().filter(|n| n.status == LiveStatus::Failed).count();
                let done = chunk.iter().filter(|n| n.status == LiveStatus::Done).count();
                let status = if failed > 0 {
                    LiveStatus::Failed
                } else if working > 0 {
                    LiveStatus::Working
                } else if done == chunk.len() {
                    LiveStatus::Done
                } else {
                    LiveStatus::Queued
                };
                for n in chunk {
                    remap.insert(n.id.clone(), div_id.clone());
                }
                nodes.push(SceneNode {
                    id: div_id,
                    name: format!("Division {} ({} squads)", div_idx + 1, chunk.len()),
                    role_label: "Division".into(),
                    status,
                    accent: Accent::Teal,
                    col: c_idx,
                    tldr: format!("{done}/{} done · {working} working", chunk.len()),
                    meta: format!("{} squads · click to expand", chunk.len()),
                    is_lead: false,
                    isolated: chunk.iter().all(|n| n.isolated),
                    aliased: chunk.iter().any(|n| n.aliased),
                    tainted: chunk.iter().any(|n| n.tainted),
                });
            }
        }
    }

    let mut seen_edges = HashSet::new();
    let mut edges = Vec::new();
    for e in &scene.edges {
        let from = remap.get(&e.from).cloned().unwrap_or_else(|| e.from.clone());
        let to = remap.get(&e.to).cloned().unwrap_or_else(|| e.to.clone());
        if from != to && seen_edges.insert((from.clone(), to.clone())) {
            edges.push(SceneEdge { from, to, label: e.label.clone(), active: e.active });
        }
    }

    let mut seen_talks = HashSet::new();
    let mut talks = Vec::new();
    for t in &scene.talks {
        let from = remap.get(&t.from).cloned().unwrap_or_else(|| t.from.clone());
        let to = remap.get(&t.to).cloned().unwrap_or_else(|| t.to.clone());
        if from == to {
            continue;
        }
        let key = if from <= to { (from.clone(), to.clone()) } else { (to.clone(), from.clone()) };
        if seen_talks.insert(key) {
            talks.push(SceneTalk { from, to, ..t.clone() });
        }
    }

    let mut seen_loops = HashSet::new();
    let mut loops = Vec::new();
    for lp in &scene.loops {
        let from = remap.get(&lp.from).cloned().unwrap_or_else(|| lp.from.clone());
        let to = remap.get(&lp.to).cloned().unwrap_or_else(|| lp.to.clone());
        if from != to && seen_loops.insert((from.clone(), to.clone())) {
            loops.push(SceneTalk { from, to, ..lp.clone() });
        }
    }

    SceneGraph { title: scene.title.clone(), ir: scene.ir.clone(), columns: scene.columns.clone(), nodes, edges, talks, loops }
}

/// Deterministic zero-overlap layout with automatic multi-lane division wrapping for
/// dense columns (`> MAX_ROWS_PER_LANE` cards), keeping 60-team fleets under ~1,400 px tall.
pub fn auto_layout(scene: &SceneGraph) -> SceneLayout {
    let num_cols = scene.columns.len().max(1);
    let mut cols: Vec<Vec<&SceneNode>> = vec![Vec::new(); num_cols];
    let node_col: HashMap<&str, usize> = scene.nodes.iter().map(|n| (n.id.as_str(), n.col.min(num_cols - 1))).collect();
    for node in &scene.nodes {
        cols[node.col.min(num_cols - 1)].push(node);
    }

    // 1. Place same-column talking peers adjacent.
    for (c_idx, col_nodes) in cols.iter_mut().enumerate() {
        if col_nodes.len() <= 2 {
            continue;
        }
        let pairs: Vec<(&str, &str)> = scene
            .talks
            .iter()
            .filter_map(|t| {
                let ca = node_col.get(t.from.as_str())?;
                let cb = node_col.get(t.to.as_str())?;
                (*ca == c_idx && *cb == c_idx && t.from != t.to).then_some((t.from.as_str(), t.to.as_str()))
            })
            .collect();
        if pairs.is_empty() {
            continue;
        }
        let mut ordered = Vec::with_capacity(col_nodes.len());
        let mut used = HashSet::new();
        for (a, b) in pairs {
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

    let loop_band = if scene.loops.is_empty() { 0.0 } else { scene.loops.len() as f32 * LOOP_LANE_H + 22.0 };
    let header_y = 22.0 + loop_band;
    let base_y = header_y + 28.0;

    let find_peer_talk =
        |a: &str, b: &str| -> Option<usize> { scene.talks.iter().position(|t| (t.from == a && t.to == b) || (t.from == b && t.to == a)) };

    let lane_height = |lane: &[&SceneNode]| -> f32 {
        let mut y = 0.0f32;
        for (i, curr) in lane.iter().enumerate() {
            if i > 0 {
                let prev = lane[i - 1];
                y += if find_peer_talk(&prev.id, &curr.id).is_some() { PEER_TALK_GAP } else { ROW_GAP };
            }
            y += CARD_H;
        }
        y
    };

    let col_sub_cols: Vec<usize> = cols.iter().map(|c| c.len().div_ceil(MAX_ROWS_PER_LANE).max(1)).collect();
    let col_widths: Vec<f32> = col_sub_cols.iter().map(|&sc| sc as f32 * CARD_W + sc.saturating_sub(1) as f32 * SUB_COL_GAP).collect();
    let mut col_xs = Vec::with_capacity(num_cols);
    let mut cx = PAD_X;
    for &w in &col_widths {
        col_xs.push(cx);
        cx += w + COL_GAP;
    }

    let col_heights: Vec<f32> = cols
        .iter()
        .map(
            |col_nodes| {
                if col_nodes.is_empty() { 0.0 } else { col_nodes.chunks(MAX_ROWS_PER_LANE).map(lane_height).fold(0.0f32, f32::max) }
            },
        )
        .collect();
    let max_col_h = col_heights.iter().copied().fold(CARD_H, f32::max);

    let mut positions = HashMap::with_capacity(scene.nodes.len());
    let mut peer_talk_routes = Vec::new();
    let mut placed_talks = HashSet::new();

    for (c_idx, col_nodes) in cols.iter().enumerate() {
        for (lane_idx, lane) in col_nodes.chunks(MAX_ROWS_PER_LANE).enumerate() {
            let x = col_xs[c_idx] + lane_idx as f32 * (CARD_W + SUB_COL_GAP);
            let lh = lane_height(lane);
            let mut y = base_y + ((max_col_h - lh) * 0.5).round();
            for (row, node) in lane.iter().enumerate() {
                if row > 0 {
                    let prev = lane[row - 1];
                    if let Some(talk_idx) = find_peer_talk(&prev.id, &node.id)
                        && placed_talks.insert(talk_idx)
                    {
                        let sx = x + CARD_W * 0.5;
                        let y1 = y;
                        let y2 = y + PEER_TALK_GAP;
                        peer_talk_routes.push(Route {
                            index: talk_idx,
                            points: vec![Point2::new(sx, y1), Point2::new(sx, y2)],
                            label_pos: Point2::new(sx, (y1 + y2) * 0.5),
                        });
                        y += PEER_TALK_GAP;
                    } else {
                        y += ROW_GAP;
                    }
                }
                positions.insert(node.id.clone(), PlacedNode { rect: Rect2::new(x, y, CARD_W, CARD_H), col: c_idx, lane: lane_idx });
                y += CARD_H;
            }
        }
    }

    let mut edge_routes = Vec::with_capacity(scene.edges.len());
    for (index, edge) in scene.edges.iter().enumerate() {
        if let (Some(a), Some(b)) = (positions.get(&edge.from), positions.get(&edge.to)) {
            let p1 = Point2::new(a.rect.right(), a.rect.y + a.rect.h * 0.5);
            let p2 = Point2::new(b.rect.x, b.rect.y + b.rect.h * 0.5);
            let mid_x = (p1.x + p2.x) * 0.5;
            edge_routes.push(Route {
                index,
                points: vec![p1, Point2::new(mid_x, p1.y), Point2::new(mid_x, p2.y), p2],
                label_pos: Point2::new(mid_x, (p1.y + p2.y) * 0.5 - 10.0),
            });
        }
    }

    let mut loop_routes = Vec::with_capacity(scene.loops.len());
    for (index, lp) in scene.loops.iter().enumerate() {
        if let (Some(a), Some(b)) = (positions.get(&lp.from), positions.get(&lp.to)) {
            let top_y = TOP_LOOP_BASE + index as f32 * LOOP_LANE_H;
            let x1 = a.rect.x + a.rect.w * 0.5;
            let x2 = b.rect.x + b.rect.w * 0.5;
            loop_routes.push(Route {
                index,
                points: vec![Point2::new(x1, a.rect.y), Point2::new(x1, top_y), Point2::new(x2, top_y), Point2::new(x2, b.rect.y)],
                label_pos: Point2::new((x1 + x2) * 0.5, top_y),
            });
        }
    }

    let bus_top_y = base_y + max_col_h + 28.0;
    let mut bus_routes = Vec::new();
    for (lane_idx, talk_idx) in (0..scene.talks.len()).filter(|ix| !placed_talks.contains(ix)).enumerate() {
        let talk = &scene.talks[talk_idx];
        if let (Some(a), Some(b)) = (positions.get(&talk.from), positions.get(&talk.to)) {
            let ly = bus_top_y + 18.0 + lane_idx as f32 * BUS_LANE_H;
            let x1 = a.rect.x + a.rect.w * 0.5;
            let x2 = b.rect.x + b.rect.w * 0.5;
            bus_routes.push(Route {
                index: talk_idx,
                points: vec![Point2::new(x1, a.rect.bottom()), Point2::new(x1, ly), Point2::new(x2, ly), Point2::new(x2, b.rect.bottom())],
                label_pos: Point2::new((x1 + x2) * 0.5, ly),
            });
        }
    }

    let total_w = PAD_X * 2.0 + col_widths.iter().sum::<f32>() + num_cols.saturating_sub(1) as f32 * COL_GAP;
    let total_h = if bus_routes.is_empty() { base_y + max_col_h + 34.0 } else { bus_top_y + bus_routes.len() as f32 * BUS_LANE_H + 28.0 };
    let columns = scene
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| ColumnSpan { name: name.clone(), x: col_xs[i], y: header_y, w: col_widths[i] })
        .collect();

    SceneLayout { positions, edge_routes, peer_talk_routes, loop_routes, bus_routes, columns, total_w, total_h }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::{
        FlowId, FlowLimits, Graph, Node,
        ops::{FlowOp, SquadSpec, StepSpec, apply_ops},
    };

    #[test]
    fn gpui_free_live_scene_wraps_and_collapses_2_to_60_teams_with_zero_overlaps() {
        for teams in [2usize, 4, 8, 16, 32, 60] {
            let mut flow = Flow {
                id: FlowId::new(format!("fleet-{teams}")),
                name: format!("Fleet {teams}"),
                summary: String::new(),
                template: None,
                rev: 1,
                limits: FlowLimits::default(),
                talk: TalkMode::Wired,
                guards: Default::default(),
                origin: None,
                graph: Graph {
                    nodes: vec![Node::new(NodeId::new("n1"), [0.0, 0.0], NodeKind::OnPrompt)],
                    wires: Vec::new(),
                    comments: Vec::new(),
                },
                swarms: BTreeMap::new(),
            };
            let squads: Vec<SquadSpec> = (1..=teams)
                .map(|i| SquadSpec {
                    name: format!("Squad {i}"),
                    architect: StepSpec::Agent {
                        id: Some("a".into()),
                        role: "Arch".into(),
                        purpose: "Plan".into(),
                        instructions: "Plan".into(),
                        builtin: Vec::new(),
                        own_worktree: false,
                        model: "@lead".into(),
                        effort: None,
                        copies: None,
                        budget_per_task: None,
                        merge: None,
                        mcp: Default::default(),
                    },
                    builders: vec![
                        StepSpec::Agent {
                            id: Some("b1".into()),
                            role: "Core".into(),
                            purpose: "Build".into(),
                            instructions: "Build".into(),
                            builtin: vec![Builtin::EditFiles],
                            own_worktree: true,
                            model: "@worker".into(),
                            effort: None,
                            copies: None,
                            budget_per_task: None,
                            merge: None,
                            mcp: Default::default(),
                        },
                        StepSpec::Agent {
                            id: Some("b2".into()),
                            role: "Ui".into(),
                            purpose: "Build".into(),
                            instructions: "Build".into(),
                            builtin: vec![Builtin::EditFiles],
                            own_worktree: true,
                            model: "@worker".into(),
                            effort: None,
                            copies: None,
                            budget_per_task: None,
                            merge: None,
                            mcp: Default::default(),
                        },
                    ],
                    integrator: StepSpec::Agent {
                        id: Some("int".into()),
                        role: "Int".into(),
                        purpose: "Merge".into(),
                        instructions: "Merge".into(),
                        builtin: vec![Builtin::EditFiles],
                        own_worktree: true,
                        model: "@reviewer".into(),
                        effort: None,
                        copies: None,
                        budget_per_task: None,
                        merge: None,
                        mcp: Default::default(),
                    },
                    verify_gate: None,
                    max_retries: 2,
                })
                .collect();
            let synth = StepSpec::Agent {
                id: Some("synth".into()),
                role: "Synthesizer".into(),
                purpose: "Synth".into(),
                instructions: "Synth".into(),
                builtin: Vec::new(),
                own_worktree: false,
                model: "@lead".into(),
                effort: None,
                copies: None,
                budget_per_task: None,
                merge: None,
                mcp: Default::default(),
            };
            apply_ops(&mut flow, &[FlowOp::AddFleet { after: Some("n1".into()), squads, synthesizer: synth, report: true }]).unwrap();

            // Verify every WaitForAll has fan-in <= 8 (logarithmic Division Summarizers).
            for n in &flow.graph.nodes {
                if let NodeKind::WaitForAll { inputs } = n.kind {
                    assert!(inputs <= 8, "teams={teams}: WaitForAll fan-in exceeded 8: {inputs}");
                }
            }
            let t0 = Instant::now();
            let scene = scene_from_flow(&flow, &HashMap::new(), &HashMap::new());
            assert!(scene.ir.verified_safe, "teams={teams}: IR projection must report verified_safe");
            let layout = auto_layout(&scene);
            let ms = t0.elapsed().as_secs_f64() * 1000.0;

            let rects: Vec<Rect2> = layout.positions.values().map(|p| p.rect).collect();
            for (i, a) in rects.iter().enumerate() {
                for b in rects.iter().skip(i + 1) {
                    assert!(!a.overlaps(b), "teams={teams}: overlap {a:?} vs {b:?}");
                }
            }
            assert!(layout.total_h < 1_400.0, "teams={teams}: wrapped height {}px must stay < 1400px", layout.total_h);

            let collapsed = collapse_divisions(&scene, 8, &HashSet::new());
            let cl = auto_layout(&collapsed);
            eprintln!(
                "[GPUI-FREE LIVE SCENE] teams={teams:>2} cards={:>2} wrapped={}x{} collapsed_cards={:>2} collapsed={}x{} ms={ms:.2}",
                scene.nodes.len(),
                layout.total_w as u32,
                layout.total_h as u32,
                collapsed.nodes.len(),
                cl.total_w as u32,
                cl.total_h as u32,
            );
            if teams == 60 {
                // 1 trigger + 8 division clusters + 8 division summarizers + 1 synth + 1 report = 19 cards!
                assert!(collapsed.nodes.len() <= 20, "60 teams collapsed should be <= 20 cards, got {}", collapsed.nodes.len());
                assert!(cl.total_h < 1_200.0, "60 teams collapsed height {}px should be < 1200px", cl.total_h);
            }
        }
    }
}
