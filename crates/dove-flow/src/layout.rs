//! Deterministic Sugiyama-lite layered DAG auto-layout for [`Graph`] and [`Swarm`].
//!
//! Eliminates LLM `[x, y]` coordinate guessing: assigns topological ranks
//! (ignoring `retry` back-edges and `CanTalk` arcs), runs 2-pass barycenter
//! crossing minimization per layer, aligns coordinates to Dove's 40px canvas grid
//! with safe vertical clearance (`ROW_Y_STEP = 280.0`), lays out Team/Swarm
//! graphs in Dove's canonical Lead-over-Members geometry, and supports selective
//! incremental layout that preserves manual coordinates on untouched nodes.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::model::{Graph, NodeId, NodeKind, Swarm, SwarmId, WireKind};

/// All layout constants are multiples of Dove's 40px editor grid (`GRID = 40.0`).
pub const GRID: f32 = 40.0;
pub const LAYER_X_STEP: f32 = 360.0;
pub const ROW_Y_STEP: f32 = 280.0;
pub const ORIGIN_X: f32 = 80.0;
pub const ORIGIN_Y: f32 = 80.0;

fn snap(v: f32) -> f32 {
    (v / GRID).round() * GRID
}

/// Compute deterministic non-overlapping `[x, y]` coordinates for every node in `graph`
/// (and every subflow in `swarms`).
pub fn auto_layout(graph: &mut Graph, swarms: &mut BTreeMap<SwarmId, Swarm>) {
    layout_graph(graph);
    for swarm in swarms.values_mut() {
        layout_swarm_graph(&mut swarm.graph);
    }
}

/// Selective layout: preserves manual `[x, y]` positions on every node in `pinned`
/// (and existing `wire.via` waypoints between pinned nodes) while placing newly
/// inserted nodes cleanly without colliding with pinned cards.
pub fn layout_incremental(
    graph: &mut Graph,
    swarms: &mut BTreeMap<SwarmId, Swarm>,
    pinned_top: &BTreeSet<NodeId>,
    pinned_swarms: &BTreeSet<SwarmId>,
) {
    if pinned_top.is_empty() {
        layout_graph(graph);
    } else {
        layout_graph_incremental(graph, pinned_top);
    }
    for (sid, swarm) in swarms.iter_mut() {
        if !pinned_swarms.contains(sid) {
            layout_swarm_graph(&mut swarm.graph);
        }
    }
}

/// Canonical team/swarm layout when a swarm has `SwarmInput -> TeamLead -> members`
/// and `SwarmOutput`: places `SwarmInput` left, `TeamLead` top-center, `SwarmOutput`
/// right of `TeamLead`, and delegated members in a horizontal row below `TeamLead`
/// (matching Dove's `geometry::member_slot` visual grammar). Falls back to layered
/// DAG layout for pipeline/parallel swarms.
pub fn layout_swarm_graph(graph: &mut Graph) {
    let lead_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::TeamLead(_)));
    let input_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::SwarmInput));
    let output_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::SwarmOutput { .. }));
    let Some(lead_idx) = lead_idx else {
        layout_graph(graph);
        return;
    };
    let lead_id = graph.nodes[lead_idx].id.clone();
    let member_ids: Vec<NodeId> = graph
        .wires
        .iter()
        .filter(|w| w.kind == WireKind::HandsWorkTo && w.from.node == lead_id && w.from.port.as_str() == "hands")
        .map(|w| w.to.node.clone())
        .collect();
    if member_ids.is_empty() {
        layout_graph(graph);
        return;
    }
    let member_set: BTreeSet<&NodeId> = member_ids.iter().collect();
    let mut handled: BTreeSet<usize> = BTreeSet::from([lead_idx]);
    if let Some(i) = input_idx {
        graph.nodes[i].at = [ORIGIN_X, ORIGIN_Y];
        handled.insert(i);
    }
    let lead_x = ORIGIN_X + LAYER_X_STEP;
    graph.nodes[lead_idx].at = [lead_x, ORIGIN_Y];
    let member_y = ORIGIN_Y + ROW_Y_STEP;
    let member_start_x = ORIGIN_X;
    for (col, mid) in member_ids.iter().enumerate() {
        if let Some(idx) = graph.nodes.iter().position(|n| &n.id == mid) {
            graph.nodes[idx].at = [member_start_x + (col as f32) * LAYER_X_STEP, member_y];
            handled.insert(idx);
        }
    }
    if let Some(o) = output_idx {
        let out_x = lead_x + LAYER_X_STEP.max((member_ids.len().saturating_sub(1) as f32) * LAYER_X_STEP);
        graph.nodes[o].at = [snap(out_x), ORIGIN_Y];
        handled.insert(o);
    }
    // Place any extra nodes (e.g. RunTests attached to a member) in a clean row below members.
    let mut extra_col = 0usize;
    for (idx, node) in graph.nodes.iter_mut().enumerate() {
        if !handled.contains(&idx) && !member_set.contains(&node.id) {
            node.at = [ORIGIN_X + (extra_col as f32) * LAYER_X_STEP, member_y + ROW_Y_STEP];
            extra_col += 1;
        }
    }
}

fn layout_graph_incremental(graph: &mut Graph, pinned: &BTreeSet<NodeId>) {
    let mut fresh_copy = graph.clone();
    layout_graph(&mut fresh_copy);

    let mut occupied: Vec<[f32; 2]> = graph.nodes.iter().filter(|n| pinned.contains(&n.id)).map(|n| n.at).collect();
    let pinned_pos: HashMap<NodeId, [f32; 2]> =
        graph.nodes.iter().filter(|n| pinned.contains(&n.id)).map(|n| (n.id.clone(), n.at)).collect();

    for i in 0..graph.nodes.len() {
        let id = graph.nodes[i].id.clone();
        if pinned.contains(&id) {
            continue;
        }
        // Anchor near pinned predecessor if present, else use Sugiyama-lite coordinates.
        let pred_pos = graph
            .wires
            .iter()
            .filter(|w| w.to.node == id && w.kind != WireKind::CanTalk && w.retry.is_none())
            .find_map(|w| pinned_pos.get(&w.from.node).copied());
        let mut candidate = match pred_pos {
            Some([px, py]) => [snap(px + LAYER_X_STEP), snap(py)],
            None => fresh_copy.nodes[i].at,
        };
        while occupied
            .iter()
            .any(|&[ox, oy]| (ox - candidate[0]).abs() < LAYER_X_STEP * 0.75 && (oy - candidate[1]).abs() < ROW_Y_STEP * 0.75)
        {
            candidate[1] = snap(candidate[1] + ROW_Y_STEP);
        }
        graph.nodes[i].at = candidate;
        occupied.push(candidate);
    }
    // Clear stale `via` only on wires touching newly placed nodes.
    for w in &mut graph.wires {
        if !pinned.contains(&w.from.node) || !pinned.contains(&w.to.node) {
            w.via.clear();
        }
    }
}

/// Lay out a single [`Graph`] using topological ranking + barycenter ordering,
/// snapped to Dove's 40px grid with zero card overlaps.
pub fn layout_graph(graph: &mut Graph) {
    if graph.nodes.is_empty() {
        return;
    }
    let idx_by_id: HashMap<&NodeId, usize> = graph.nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect();
    let n = graph.nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    let mut connected = vec![false; n];

    for w in &graph.wires {
        // Ignore undirected `CanTalk` edges and explicit `retry` back-edges for DAG ranking.
        if w.kind == WireKind::CanTalk || w.retry.is_some() {
            continue;
        }
        let (Some(&u), Some(&v)) = (idx_by_id.get(&w.from.node), idx_by_id.get(&w.to.node)) else {
            continue;
        };
        if u == v || adj[u].contains(&v) {
            continue;
        }
        adj[u].push(v);
        radj[v].push(u);
        indeg[v] += 1;
        connected[u] = true;
        connected[v] = true;
    }

    // Kahn's topological pass for longest-path layering (with cycle-safe fallback).
    let mut rank = vec![0usize; n];
    let mut q: VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0 && (connected[i] || graph.nodes[i].kind.is_trigger())).collect();
    let mut visited = BTreeSet::new();
    while let Some(u) = q.pop_front() {
        visited.insert(u);
        for &v in &adj[u] {
            if rank[v] < rank[u] + 1 {
                rank[v] = rank[u] + 1;
            }
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 {
                q.push_back(v);
            }
        }
    }
    // Any remaining connected nodes in an unmarked cycle get placed strictly after visited predecessors.
    for i in 0..n {
        if connected[i] && !visited.contains(&i) {
            let max_pred = radj[i].iter().filter(|p| visited.contains(p)).map(|&p| rank[p] + 1).max().unwrap_or(1);
            rank[i] = max_pred;
            visited.insert(i);
        }
    }

    let disconnected: Vec<usize> = (0..n).filter(|&i| !visited.contains(&i)).collect();
    let max_rank = visited.iter().map(|&i| rank[i]).max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for &i in &visited {
        layers[rank[i]].push(i);
    }

    // 2-pass barycenter crossing minimization (forward + backward).
    let mut pos_in_layer = vec![0.0f32; n];
    for layer in &layers {
        for (pos, &node) in layer.iter().enumerate() {
            pos_in_layer[node] = pos as f32;
        }
    }
    for _ in 0..2 {
        for layer in layers.iter_mut().skip(1) {
            layer.sort_by(|&a, &b| {
                let ba = barycenter(&radj[a], &pos_in_layer, pos_in_layer[a]);
                let bb = barycenter(&radj[b], &pos_in_layer, pos_in_layer[b]);
                ba.total_cmp(&bb).then(a.cmp(&b))
            });
            for (pos, &node) in layer.iter().enumerate() {
                pos_in_layer[node] = pos as f32;
            }
        }
        let end = layers.len().saturating_sub(1);
        for layer in layers[..end].iter_mut().rev() {
            layer.sort_by(|&a, &b| {
                let ba = barycenter(&adj[a], &pos_in_layer, pos_in_layer[a]);
                let bb = barycenter(&adj[b], &pos_in_layer, pos_in_layer[b]);
                ba.total_cmp(&bb).then(a.cmp(&b))
            });
            for (pos, &node) in layer.iter().enumerate() {
                pos_in_layer[node] = pos as f32;
            }
        }
    }

    // Assign grid-snapped, centered `[x, y]` positions per layer.
    let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1) as f32;
    let center_y = ORIGIN_Y + 0.5 * (max_rows - 1.0) * ROW_Y_STEP;
    let mut bottom_y = ORIGIN_Y;
    for (r, layer) in layers.iter().enumerate() {
        let x = snap(ORIGIN_X + (r as f32) * LAYER_X_STEP);
        let span = ((layer.len().saturating_sub(1)) as f32) * ROW_Y_STEP;
        let start_y = snap((center_y - 0.5 * span).max(ORIGIN_Y));
        for (row, &node_idx) in layer.iter().enumerate() {
            let y = snap(start_y + (row as f32) * ROW_Y_STEP);
            graph.nodes[node_idx].at = [x, y];
            if y > bottom_y {
                bottom_y = y;
            }
        }
    }

    // Place disconnected nodes neatly in a row beneath the main graph (never colliding with rank-0 triggers).
    if !disconnected.is_empty() {
        let row_y = snap(if visited.is_empty() { ORIGIN_Y } else { bottom_y + ROW_Y_STEP });
        for (col, &node_idx) in disconnected.iter().enumerate() {
            graph.nodes[node_idx].at = [snap(ORIGIN_X + (col as f32) * LAYER_X_STEP), row_y];
        }
    }
    for w in &mut graph.wires {
        w.via.clear();
    }
}

fn barycenter(neighbors: &[usize], pos: &[f32], fallback: f32) -> f32 {
    if neighbors.is_empty() {
        return fallback;
    }
    let sum: f32 = neighbors.iter().map(|&u| pos[u]).sum();
    sum / (neighbors.len() as f32)
}
