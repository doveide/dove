//! Deterministic Sugiyama-lite layered DAG auto-layout for [`Graph`] and [`Swarm`].
//!
//! Eliminates LLM `[x, y]` coordinate guessing: assigns topological ranks
//! (ignoring `retry` back-edges and `CanTalk` arcs), runs 2-pass barycenter
//! crossing minimization per layer, estimates real card widths and heights
//! (accounting for pin rows, `"the Lead can ask"` headers, body lines, and
//! live status headroom) so cards never overlap, aligns coordinates to Dove's
//! 40px canvas grid, lays out Team/Swarm graphs in Dove's canonical
//! Lead-over-Members geometry, and supports selective incremental layout that
//! preserves manual coordinates on untouched nodes.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::{
    model::{Condition, Graph, Node, NodeId, NodeKind, Swarm, SwarmId, WireKind},
    ports::{self, PortDir, PortType},
};

/// All layout constants are multiples of Dove's 40px editor grid (`GRID = 40.0`).
pub const GRID: f32 = 40.0;
pub const LAYER_X_STEP: f32 = 360.0;
pub const ROW_Y_STEP: f32 = 280.0;
/// Minimum horizontal clearance between adjacent card columns for wires and labels.
pub const HORIZ_GAP: f32 = 120.0;
/// Minimum vertical clearance between stacked cards (leaves room for talk diamonds,
/// ask arcs, and `"the Lead can ask"` headers).
pub const VERT_GAP: f32 = 80.0;
pub const ORIGIN_X: f32 = 80.0;
pub const ORIGIN_Y: f32 = 80.0;

/// Extra vertical headroom reserved per card for live run status / problem banners.
const LIVE_STATUS_HEADROOM: f32 = 32.0;

fn snap(v: f32) -> f32 {
    (v / GRID).round() * GRID
}

fn snap_up(v: f32) -> f32 {
    (v / GRID).ceil() * GRID
}

fn wrap_lines(text: &str, width: f32, char_w: f32) -> usize {
    let per_line = (width / char_w).floor().max(1.0) as usize;
    let mut lines = 1usize;
    let mut used = 0usize;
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

/// Conservative `[width, height]` estimate for `node` in `graph` (world px at 100%),
/// mirroring Dove's card geometry (head, `"the Lead can ask"` / `"can ask"` helper,
/// dynamic multi-input pin rows, body lines, title widening up to 320px, and live
/// status headroom) so layout guarantees zero card overlaps in both edit and run views.
pub fn estimated_card_size(graph: &Graph, node: &Node, in_team: bool) -> [f32; 2] {
    estimated_card_size_in(graph, &BTreeMap::new(), node, in_team)
}

/// Swarm-aware variant of [`estimated_card_size`] that resolves `NodeKind::Swarm`
/// titles and output ports from `swarms`.
pub fn estimated_card_size_in(graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>, node: &Node, in_team: bool) -> [f32; 2] {
    let base_w: f32 = match &node.kind {
        k if k.is_trigger() => 150.0,
        NodeKind::Agent(_) if in_team => 220.0,
        NodeKind::Agent(_) => 190.0,
        NodeKind::TeamLead(_) => 230.0,
        NodeKind::Swarm { .. } => 220.0,
        NodeKind::SwarmInput => 160.0,
        NodeKind::SwarmOutput { .. } => 180.0,
        NodeKind::Branch { .. } if in_team => 180.0,
        _ => 170.0,
    };
    let title = if !node.name.trim().is_empty() {
        node.name.trim()
    } else {
        match &node.kind {
            NodeKind::Agent(a) | NodeKind::TeamLead(a) if !a.role.trim().is_empty() => a.role.trim(),
            NodeKind::Swarm { swarm } => swarms.get(swarm).map_or("", |s| s.name.trim()),
            NodeKind::RunCommand { title, .. }
            | NodeKind::RunTests { title, .. }
            | NodeKind::Build { title, .. }
            | NodeKind::McpTool { title, .. }
                if !title.trim().is_empty() =>
            {
                title.trim()
            }
            _ => "",
        }
    };
    let tag_chars = match &node.kind {
        NodeKind::Branch { .. } => 8,
        NodeKind::Swarm { .. } => 4,
        NodeKind::Agent(a) if a.limits.copies > 1 => 16,
        _ if crate::validate::exec_join_count(graph, &node.id) >= 2 => 16,
        _ => 0,
    };
    let tag_w = if tag_chars > 0 { 7.0 + tag_chars as f32 * 5.6 + 12.0 } else { 0.0 };
    let title_w = 8.0 + 15.0 + 7.0 + title.chars().count() as f32 * 7.1 + tag_w + 8.0;
    let width = base_w.max(title_w.min(320.0)).ceil();

    let is_ask = |w: &crate::model::Wire| w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands";
    let wires_in: Vec<_> = graph.wires.iter().filter(|w| w.to.node == node.id).collect();
    let wires_out: Vec<_> = graph.wires.iter().filter(|w| w.from.node == node.id).collect();
    let wired = |port: &crate::model::PortId| {
        wires_in.iter().any(|w| &w.to.port == port && !is_ask(w)) || wires_out.iter().any(|w| &w.from.port == port && !is_ask(w))
    };

    let mut left_rows = 0usize;
    let mut right_rows = 0usize;
    for port in ports::ports(&node.kind, swarms) {
        match port.dir {
            PortDir::Side => {}
            PortDir::In if port.ty == PortType::Data && port.multi => {
                let plugged = wires_in.iter().filter(|w| w.to.port == port.id).count();
                left_rows += plugged;
                if matches!(node.kind, NodeKind::SwarmOutput { .. }) && plugged == 0 {
                    left_rows += 1;
                }
            }
            PortDir::In => {
                let id = port.id.as_str();
                let show = match (&node.kind, port.ty) {
                    (NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }, PortType::Exec) => true,
                    (NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }, PortType::Task) => wired(&port.id),
                    (_, PortType::Delegate | PortType::Talk) => false,
                    (NodeKind::Branch { .. }, _) if id == "value" => true,
                    _ => !port.optional || wired(&port.id),
                };
                if show {
                    left_rows += 1;
                }
            }
            PortDir::Out => {
                let id = port.id.as_str();
                let show = match (&node.kind, port.ty) {
                    (NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. }, PortType::Exec) => true,
                    (NodeKind::Agent(_) | NodeKind::TeamLead(_), PortType::Data) if id == "result" => true,
                    (_, PortType::Delegate | PortType::Talk) => false,
                    (NodeKind::RunTests { .. } | NodeKind::Build { .. }, _) if matches!(id, "then" | "passed") => true,
                    (NodeKind::RunTests { .. } | NodeKind::Build { .. }, _) if matches!(id, "yes" | "no") => wired(&port.id),
                    _ => !port.optional || wired(&port.id),
                };
                if show {
                    right_rows += 1;
                }
            }
        }
    }
    let rows_n = left_rows.max(right_rows);
    let pins_h = if rows_n == 0 { 0.0 } else { 4.0 + 22.0 * rows_n as f32 + 2.0 };

    // Match Dove's `geometry::card`: wrapped body text uses `base_w` before title widening.
    let inner = (base_w - 16.0).max(40.0);
    let body_line_heights: Vec<f32> = match &node.kind {
        NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
            let mut hs = vec![21.0, 21.0]; // model + tools/muted
            if in_team && !a.purpose.trim().is_empty() {
                hs.push(15.0 * wrap_lines(a.purpose.trim(), inner, 6.1) as f32);
            }
            hs
        }
        NodeKind::Swarm { .. } => vec![21.0, 17.0, 13.0],
        NodeKind::Branch { condition: Condition::Judge { question, .. } } => {
            let mut hs = vec![21.0];
            if !question.trim().is_empty() {
                hs.push(14.0 * wrap_lines(question.trim(), inner, 5.6).min(3) as f32);
            }
            hs
        }
        NodeKind::AskMeFirst { question, .. } => {
            let q = if question.trim().is_empty() { "Ask before going on" } else { question.trim() };
            vec![14.0 * wrap_lines(q, inner, 5.6).min(3) as f32]
        }
        NodeKind::RunCommand { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. } | NodeKind::McpTool { .. } => vec![20.0],
        _ => vec![13.0],
    };
    let body_h = if body_line_heights.is_empty() {
        0.0
    } else {
        4.0 + body_line_heights.iter().sum::<f32>() + 5.0 * (body_line_heights.len().saturating_sub(1)) as f32 + 8.0
    };

    let has_helper = wires_in.iter().any(|w| is_ask(w)) || wires_out.iter().any(|w| is_ask(w));
    let helper_h = if has_helper { 22.0 } else { 0.0 };

    let height = (30.0 + 1.0 + helper_h + pins_h + body_h + 1.0 + LIVE_STATUS_HEADROOM).max(32.0);
    [width, height]
}

/// Compute deterministic non-overlapping `[x, y]` coordinates for every node in `graph`
/// (and every subflow in `swarms`).
pub fn auto_layout(graph: &mut Graph, swarms: &mut BTreeMap<SwarmId, Swarm>) {
    let swarms_snap = swarms.clone();
    layout_graph_in(graph, &swarms_snap, false);
    for swarm in swarms.values_mut() {
        layout_swarm_graph_in(&mut swarm.graph, &swarms_snap);
    }
}

/// Selective layout: preserves manual `[x, y]` positions on every pinned node
/// (both top-level and inside existing swarms) while placing newly inserted nodes
/// cleanly without colliding with pinned cards.
pub fn layout_incremental(
    graph: &mut Graph,
    swarms: &mut BTreeMap<SwarmId, Swarm>,
    pinned_top: &BTreeSet<NodeId>,
    pinned_swarms: &BTreeMap<SwarmId, BTreeSet<NodeId>>,
) {
    let swarms_snap = swarms.clone();
    if pinned_top.is_empty() {
        layout_graph_in(graph, &swarms_snap, false);
    } else {
        layout_graph_incremental_in(graph, &swarms_snap, pinned_top, false);
    }
    for (sid, swarm) in swarms.iter_mut() {
        match pinned_swarms.get(sid) {
            None => layout_swarm_graph_in(&mut swarm.graph, &swarms_snap),
            Some(pinned) if pinned.is_empty() => layout_swarm_graph_in(&mut swarm.graph, &swarms_snap),
            Some(pinned) if swarm.graph.nodes.iter().any(|n| !pinned.contains(&n.id)) => {
                layout_graph_incremental_in(&mut swarm.graph, &swarms_snap, pinned, true);
            }
            Some(_) => {}
        }
    }
}

/// Canonical team/swarm layout when a swarm has `SwarmInput -> TeamLead -> members`
/// and `SwarmOutput`: places `SwarmInput` left, `TeamLead` top-center, `SwarmOutput`
/// right of `TeamLead`, and delegated members in a horizontal row below `TeamLead`
/// (matching Dove's `geometry::member_slot` visual grammar). Falls back to layered
/// DAG layout for pipeline/parallel swarms.
pub fn layout_swarm_graph(graph: &mut Graph) {
    layout_swarm_graph_in(graph, &BTreeMap::new());
}

fn layout_swarm_graph_in(graph: &mut Graph, swarms: &BTreeMap<SwarmId, Swarm>) {
    let lead_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::TeamLead(_)));
    let input_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::SwarmInput));
    let output_idx = graph.nodes.iter().position(|n| matches!(n.kind, NodeKind::SwarmOutput { .. }));
    let Some(lead_idx) = lead_idx else {
        layout_graph_in(graph, swarms, true);
        return;
    };
    let lead_id = graph.nodes[lead_idx].id.clone();
    let mut member_ids: Vec<NodeId> = Vec::new();
    for w in &graph.wires {
        if w.kind == WireKind::HandsWorkTo
            && w.from.node == lead_id
            && w.from.port.as_str() == "hands"
            && w.to.node != lead_id
            && !member_ids.contains(&w.to.node)
        {
            member_ids.push(w.to.node.clone());
        }
    }
    if member_ids.is_empty() {
        layout_graph_in(graph, swarms, true);
        return;
    }
    let sizes: Vec<[f32; 2]> = graph.nodes.iter().map(|n| estimated_card_size_in(graph, swarms, n, true)).collect();
    let member_set: BTreeSet<&NodeId> = member_ids.iter().collect();
    let mut handled: BTreeSet<usize> = BTreeSet::from([lead_idx]);
    let input_step = input_idx.map_or(LAYER_X_STEP, |i| snap_up((sizes[i][0] + HORIZ_GAP).max(LAYER_X_STEP)));
    if let Some(i) = input_idx {
        graph.nodes[i].at = [ORIGIN_X, ORIGIN_Y];
        handled.insert(i);
    }
    let lead_x = snap(ORIGIN_X + input_step);
    graph.nodes[lead_idx].at = [lead_x, ORIGIN_Y];
    let top_row_h = sizes[lead_idx][1].max(input_idx.map_or(0.0, |i| sizes[i][1])).max(output_idx.map_or(0.0, |o| sizes[o][1]));
    let member_y = snap_up((ORIGIN_Y + top_row_h + VERT_GAP).max(ORIGIN_Y + ROW_Y_STEP));
    let mut cur_x = ORIGIN_X;
    let mut max_member_h = 0.0f32;
    let mut last_member_right = lead_x;
    for mid in &member_ids {
        if let Some(idx) = graph.nodes.iter().position(|n| &n.id == mid) {
            graph.nodes[idx].at = [cur_x, member_y];
            handled.insert(idx);
            let [mw, mh] = sizes[idx];
            max_member_h = max_member_h.max(mh);
            last_member_right = cur_x + mw;
            cur_x = snap_up(cur_x + (mw + HORIZ_GAP).max(LAYER_X_STEP));
        }
    }
    if let Some(o) = output_idx {
        let min_after_lead = snap_up(lead_x + (sizes[lead_idx][0] + HORIZ_GAP).max(LAYER_X_STEP));
        let out_x = min_after_lead.max(snap_up(last_member_right + HORIZ_GAP - sizes[o][0]).max(min_after_lead));
        graph.nodes[o].at = [snap(out_x), ORIGIN_Y];
        handled.insert(o);
    }
    // Place any extra nodes (e.g. RunTests attached to a member) in a clean row below members.
    let extra_y = snap_up((member_y + max_member_h + VERT_GAP).max(member_y + ROW_Y_STEP));
    let mut extra_x = ORIGIN_X;
    for (idx, node) in graph.nodes.iter_mut().enumerate() {
        if !handled.contains(&idx) && !member_set.contains(&node.id) {
            node.at = [extra_x, extra_y];
            extra_x = snap_up(extra_x + (sizes[idx][0] + HORIZ_GAP).max(LAYER_X_STEP));
        }
    }
    for w in &mut graph.wires {
        w.via.clear();
    }
}

fn boxes_collide(a_at: [f32; 2], a_sz: [f32; 2], b_at: [f32; 2], b_sz: [f32; 2]) -> bool {
    let pad_x = HORIZ_GAP * 0.5;
    let pad_y = VERT_GAP * 0.5;
    let horiz = a_at[0] < b_at[0] + b_sz[0] + pad_x && b_at[0] < a_at[0] + a_sz[0] + pad_x;
    let vert = a_at[1] < b_at[1] + b_sz[1] + pad_y && b_at[1] < a_at[1] + a_sz[1] + pad_y;
    horiz && vert
}

#[cfg(test)]
fn layout_graph_incremental(graph: &mut Graph, pinned: &BTreeSet<NodeId>) {
    layout_graph_incremental_in(graph, &BTreeMap::new(), pinned, false);
}

fn layout_graph_incremental_in(graph: &mut Graph, swarms: &BTreeMap<SwarmId, Swarm>, pinned: &BTreeSet<NodeId>, in_team: bool) {
    let mut fresh_copy = graph.clone();
    layout_graph_in(&mut fresh_copy, swarms, in_team);
    let sizes: Vec<[f32; 2]> = graph.nodes.iter().map(|n| estimated_card_size_in(graph, swarms, n, in_team)).collect();

    let mut occupied: Vec<([f32; 2], [f32; 2])> =
        graph.nodes.iter().enumerate().filter(|(_, n)| pinned.contains(&n.id)).map(|(i, n)| (n.at, sizes[i])).collect();
    let mut placed_pos: HashMap<NodeId, ([f32; 2], [f32; 2])> =
        graph.nodes.iter().enumerate().filter(|(_, n)| pinned.contains(&n.id)).map(|(i, n)| (n.id.clone(), (n.at, sizes[i]))).collect();

    // Place unpinned nodes in topological order so chains of newly added nodes
    // anchor cleanly off their freshly placed predecessors left-to-right.
    let n = graph.nodes.len();
    let idx_by_id: HashMap<&NodeId, usize> = graph.nodes.iter().enumerate().map(|(i, node)| (&node.id, i)).collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for w in &graph.wires {
        if w.kind == WireKind::CanTalk || w.retry.is_some() {
            continue;
        }
        if let (Some(&u), Some(&v)) = (idx_by_id.get(&w.from.node), idx_by_id.get(&w.to.node))
            && u != v
            && !pinned.contains(&graph.nodes[u].id)
            && !pinned.contains(&graph.nodes[v].id)
            && !adj[u].contains(&v)
        {
            adj[u].push(v);
            indeg[v] += 1;
        }
    }
    let mut order: Vec<usize> = Vec::new();
    let mut q: VecDeque<usize> = (0..n).filter(|&i| !pinned.contains(&graph.nodes[i].id) && indeg[i] == 0).collect();
    let mut queued: BTreeSet<usize> = q.iter().copied().collect();
    while let Some(u) = q.pop_front() {
        order.push(u);
        for &v in &adj[u] {
            indeg[v] = indeg[v].saturating_sub(1);
            if indeg[v] == 0 && queued.insert(v) {
                q.push_back(v);
            }
        }
    }
    for (i, node) in graph.nodes.iter().enumerate() {
        if !pinned.contains(&node.id) && queued.insert(i) {
            order.push(i);
        }
    }

    for i in order {
        let sz = sizes[i];
        let id = graph.nodes[i].id.clone();
        // Anchor near rightmost placed predecessor if present, else use Sugiyama-lite coordinates.
        let pred_box = graph
            .wires
            .iter()
            .filter(|w| w.to.node == id && w.kind != WireKind::CanTalk && w.retry.is_none())
            .filter_map(|w| placed_pos.get(&w.from.node).copied())
            .max_by(|a, b| a.0[0].total_cmp(&b.0[0]));
        let mut candidate = match pred_box {
            Some(([px, py], [pw, _])) => [snap_up(px + (pw + HORIZ_GAP).max(LAYER_X_STEP)), snap(py)],
            None => fresh_copy.nodes[i].at,
        };
        while let Some((o_at, o_sz)) = occupied.iter().find(|&&(o_at, o_sz)| boxes_collide(candidate, sz, o_at, o_sz)).copied() {
            let next_y = snap_up((o_at[1] + o_sz[1] + VERT_GAP).max(candidate[1] + ROW_Y_STEP));
            candidate[1] = next_y;
        }
        graph.nodes[i].at = candidate;
        occupied.push((candidate, sz));
        placed_pos.insert(id, (candidate, sz));
    }
    // Clear stale `via` only on wires touching newly placed nodes.
    for w in &mut graph.wires {
        if !pinned.contains(&w.from.node) || !pinned.contains(&w.to.node) {
            w.via.clear();
        }
    }
}

/// Lay out a single [`Graph`] using topological ranking + barycenter ordering
/// and card-size-aware spacing, snapped to Dove's 40px grid with zero card overlaps.
pub fn layout_graph(graph: &mut Graph) {
    layout_graph_in(graph, &BTreeMap::new(), false);
}

fn layout_graph_in(graph: &mut Graph, swarms: &BTreeMap<SwarmId, Swarm>, in_team: bool) {
    if graph.nodes.is_empty() {
        return;
    }
    let sizes: Vec<[f32; 2]> = graph.nodes.iter().map(|n| estimated_card_size_in(graph, swarms, n, in_team)).collect();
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

    // Compute per-layer column x coordinates from actual max card width in each column.
    let mut layer_x = vec![ORIGIN_X; layers.len()];
    for r in 1..layers.len() {
        let prev_max_w = layers[r - 1].iter().map(|&idx| sizes[idx][0]).fold(0.0f32, f32::max);
        let step_x = snap_up((prev_max_w + HORIZ_GAP).max(LAYER_X_STEP));
        layer_x[r] = snap(layer_x[r - 1] + step_x);
    }

    // Compute per-layer stacked vertical offsets so tall cards (multi-input joins,
    // "the Lead can ask" cards, live status strips) never collide vertically.
    let layer_offsets: Vec<(Vec<f32>, f32)> = layers
        .iter()
        .map(|layer| {
            let mut offsets = Vec::with_capacity(layer.len());
            let mut cur_y = 0.0f32;
            for (row, &node_idx) in layer.iter().enumerate() {
                offsets.push(cur_y);
                let h = sizes[node_idx][1];
                if row + 1 < layer.len() {
                    cur_y += snap_up((h + VERT_GAP).max(ROW_Y_STEP));
                } else {
                    cur_y += h;
                }
            }
            (offsets, cur_y)
        })
        .collect();

    let max_span = layer_offsets.iter().map(|(_, span)| *span).fold(0.0f32, f32::max);
    let center_y = ORIGIN_Y + 0.5 * max_span;
    let mut bottom_edge = ORIGIN_Y;
    for (r, layer) in layers.iter().enumerate() {
        let x = layer_x[r];
        let (offsets, span) = &layer_offsets[r];
        let start_y = snap((center_y - 0.5 * span).max(ORIGIN_Y));
        for (row, &node_idx) in layer.iter().enumerate() {
            let y = snap(start_y + offsets[row]);
            graph.nodes[node_idx].at = [x, y];
            bottom_edge = bottom_edge.max(y + sizes[node_idx][1]);
        }
    }

    // Place disconnected nodes neatly in a row beneath the main graph (never colliding with rank-0 triggers).
    if !disconnected.is_empty() {
        let row_y = snap_up(if visited.is_empty() { ORIGIN_Y } else { bottom_edge + VERT_GAP });
        let mut cur_x = ORIGIN_X;
        for &node_idx in &disconnected {
            graph.nodes[node_idx].at = [cur_x, row_y];
            cur_x = snap_up(cur_x + (sizes[node_idx][0] + HORIZ_GAP).max(LAYER_X_STEP));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentNode, Ask, Builtin, PortId, PortRef, ReportNode, ToolGrants, Wire, WireId};

    fn assert_zero_overlaps(graph: &Graph, in_team: bool) {
        let sizes: Vec<[f32; 2]> = graph.nodes.iter().map(|n| estimated_card_size(graph, n, in_team)).collect();
        for (i, a) in graph.nodes.iter().enumerate() {
            assert_eq!(a.at[0] % GRID, 0.0, "node {} x off-grid: {:?}", a.id, a.at);
            assert_eq!(a.at[1] % GRID, 0.0, "node {} y off-grid: {:?}", a.id, a.at);
            let [aw, ah] = sizes[i];
            for (j, b) in graph.nodes.iter().enumerate().skip(i + 1) {
                let [bw, bh] = sizes[j];
                let horiz_overlap = a.at[0] < b.at[0] + bw && b.at[0] < a.at[0] + aw;
                let vert_overlap = a.at[1] < b.at[1] + bh && b.at[1] < a.at[1] + ah;
                assert!(
                    !(horiz_overlap && vert_overlap),
                    "card overlap between {} ({:?}, {:?}) and {} ({:?}, {:?})",
                    a.id,
                    a.at,
                    sizes[i],
                    b.id,
                    b.at,
                    sizes[j],
                );
            }
        }
    }

    #[test]
    fn four_by_four_engineer_verifier_lead_graph_has_zero_overlaps() {
        let mut graph = Graph::default();
        let make_agent = |id: &str, role: &str, lead: bool| {
            let mut agent = AgentNode {
                role: role.into(),
                model: "venice/deepseek-v4.1-flash-1214-uncensored".into(),
                tools: ToolGrants { builtin: BTreeSet::from([Builtin::EditFiles, Builtin::Terminal]), ..Default::default() },
                ..Default::default()
            };
            if lead {
                agent.purpose = "Coordinates engineers and verifiers".into();
            }
            Node::new(NodeId::new(id), [0.0, 0.0], if lead { NodeKind::TeamLead(agent) } else { NodeKind::Agent(agent) })
        };
        graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        graph.nodes.push(make_agent("lead", "Lead engineer", true));
        graph.nodes.push(Node::new(
            NodeId::new("report"),
            [0.0, 0.0],
            NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
        ));
        graph.nodes.push(make_agent("lead_ver", "Lead verification engineer", false));
        let mut wid = 1usize;
        let mut wire = |kind: WireKind, f: &str, fp: &str, t: &str, tp: &str, ask: bool| {
            let mut w = Wire::new(
                WireId::new(format!("w{wid}")),
                kind,
                PortRef { node: NodeId::new(f), port: PortId::new(fp) },
                PortRef { node: NodeId::new(t), port: PortId::new(tp) },
            );
            wid += 1;
            if ask {
                w.ask = Some(Ask::default());
            }
            w
        };
        graph.wires.push(wire(WireKind::RunsNext, "trig", "then", "lead", "start", false));
        graph.wires.push(wire(WireKind::RunsNext, "lead", "then", "report", "report", false));
        for i in 1..=4 {
            let eng = format!("eng{i}");
            let ver = format!("ver{i}");
            graph.nodes.push(make_agent(&eng, &format!("Engineer {i}"), false));
            graph.nodes.push(make_agent(&ver, &format!("Verification engineer {i}"), false));
            graph.wires.push(wire(WireKind::HandsWorkTo, "lead", "hands", &eng, "task", true));
            graph.wires.push(wire(WireKind::RunsNext, &eng, "then", &ver, "start", false));
            graph.wires.push(wire(WireKind::Results, &eng, "result", &ver, "inputs", false));
            graph.wires.push(wire(WireKind::RunsNext, &ver, "then", "lead_ver", "start", false));
            graph.wires.push(wire(WireKind::Results, &ver, "result", "lead_ver", "inputs", false));
        }

        layout_graph(&mut graph);
        assert_zero_overlaps(&graph, false);
        // Lead verification engineer has 4 inputs + widened title: ensure it sits cleanly right of verifiers.
        let lead_ver = graph.node(&NodeId::new("lead_ver")).unwrap();
        let ver1 = graph.node(&NodeId::new("ver1")).unwrap();
        let ver1_w = estimated_card_size(&graph, ver1, false)[0];
        assert!(lead_ver.at[0] >= ver1.at[0] + ver1_w + HORIZ_GAP - 0.1);
    }

    #[test]
    fn tall_eight_input_join_and_sibling_card_never_overlap() {
        let mut graph = Graph::default();
        graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        graph.nodes.push(Node::new(
            NodeId::new("join"),
            [0.0, 0.0],
            NodeKind::Agent(AgentNode { role: "Lead synthesizer".into(), ..Default::default() }),
        ));
        graph.nodes.push(Node::new(
            NodeId::new("sibling"),
            [0.0, 0.0],
            NodeKind::Agent(AgentNode { role: "Auditor".into(), ..Default::default() }),
        ));
        let mut wid = 1usize;
        for i in 1..=8 {
            let worker = format!("w{i}");
            graph.nodes.push(Node::new(
                NodeId::new(&worker),
                [0.0, 0.0],
                NodeKind::Agent(AgentNode { role: format!("Worker {i}"), ..Default::default() }),
            ));
            graph.wires.push(Wire::new(
                WireId::new(format!("e{wid}")),
                WireKind::RunsNext,
                PortRef { node: NodeId::new("trig"), port: PortId::new("then") },
                PortRef { node: NodeId::new(&worker), port: PortId::new("start") },
            ));
            wid += 1;
            graph.wires.push(Wire::new(
                WireId::new(format!("e{wid}")),
                WireKind::RunsNext,
                PortRef { node: NodeId::new(&worker), port: PortId::new("then") },
                PortRef { node: NodeId::new("join"), port: PortId::new("start") },
            ));
            wid += 1;
            graph.wires.push(Wire::new(
                WireId::new(format!("e{wid}")),
                WireKind::Results,
                PortRef { node: NodeId::new(&worker), port: PortId::new("result") },
                PortRef { node: NodeId::new("join"), port: PortId::new("inputs") },
            ));
            wid += 1;
        }
        // Put `sibling` in the same rank as `join`.
        graph.wires.push(Wire::new(
            WireId::new(format!("e{wid}")),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("w1"), port: PortId::new("then") },
            PortRef { node: NodeId::new("sibling"), port: PortId::new("start") },
        ));

        layout_graph(&mut graph);
        assert_zero_overlaps(&graph, false);
        let join = graph.node(&NodeId::new("join")).unwrap();
        let sib = graph.node(&NodeId::new("sibling")).unwrap();
        let join_h = estimated_card_size(&graph, join, false)[1];
        assert!(join_h > 300.0, "8-input join card should be estimated > 300px tall, got {join_h}");
        assert!((join.at[1] - sib.at[1]).abs() >= join_h + VERT_GAP - 0.1 || (join.at[1] - sib.at[1]).abs() >= ROW_Y_STEP);
    }

    #[test]
    fn incremental_layout_avoids_tall_pinned_cards_and_keeps_pins() {
        let mut graph = Graph::default();
        graph.nodes.push(Node::new(NodeId::new("a"), [80.0, 80.0], NodeKind::OnPrompt));
        graph.nodes.push(Node::new(
            NodeId::new("b"),
            [440.0, 80.0],
            NodeKind::Agent(AgentNode { role: "Pinned".into(), ..Default::default() }),
        ));
        graph.nodes.push(Node::new(
            NodeId::new("c"),
            [440.0, 80.0],
            NodeKind::Agent(AgentNode { role: "Added".into(), ..Default::default() }),
        ));
        graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("a"), port: PortId::new("then") },
            PortRef { node: NodeId::new("b"), port: PortId::new("start") },
        ));
        graph.wires.push(Wire::new(
            WireId::new("w2"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("a"), port: PortId::new("then") },
            PortRef { node: NodeId::new("c"), port: PortId::new("start") },
        ));
        let pinned = BTreeSet::from([NodeId::new("a"), NodeId::new("b")]);
        layout_graph_incremental(&mut graph, &pinned);
        assert_eq!(graph.node(&NodeId::new("a")).unwrap().at, [80.0, 80.0]);
        assert_eq!(graph.node(&NodeId::new("b")).unwrap().at, [440.0, 80.0]);
        assert_zero_overlaps(&graph, false);
    }

    #[test]
    fn incremental_layout_places_new_nodes_inside_existing_swarms_without_overlap() {
        let sid = SwarmId::new("sw1");
        let mut sw_graph = Graph::default();
        sw_graph.nodes.push(Node::new(NodeId::new("in"), [80.0, 80.0], NodeKind::SwarmInput));
        sw_graph.nodes.push(Node::new(
            NodeId::new("lead"),
            [440.0, 80.0],
            NodeKind::TeamLead(AgentNode { role: "Lead".into(), ..Default::default() }),
        ));
        sw_graph.nodes.push(Node::new(
            NodeId::new("new_member"),
            [0.0, 0.0],
            NodeKind::Agent(AgentNode { role: "New Member".into(), purpose: "Helps.".into(), ..Default::default() }),
        ));
        sw_graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::HandsWorkTo,
            PortRef { node: NodeId::new("in"), port: PortId::new("task") },
            PortRef { node: NodeId::new("lead"), port: PortId::new("task") },
        ));
        sw_graph.wires.push(Wire::new(
            WireId::new("w2"),
            WireKind::HandsWorkTo,
            PortRef { node: NodeId::new("lead"), port: PortId::new("hands") },
            PortRef { node: NodeId::new("new_member"), port: PortId::new("task") },
        ));
        let mut top = Graph::default();
        top.nodes.push(Node::new(NodeId::new("t"), [80.0, 80.0], NodeKind::Swarm { swarm: sid.clone() }));
        let mut swarms = BTreeMap::from([(sid.clone(), Swarm { name: "Team".into(), graph: sw_graph, ..Default::default() })]);
        let pinned_top = BTreeSet::from([NodeId::new("t")]);
        let pinned_swarms = BTreeMap::from([(sid.clone(), BTreeSet::from([NodeId::new("in"), NodeId::new("lead")]))]);

        layout_incremental(&mut top, &mut swarms, &pinned_top, &pinned_swarms);
        let sg = &swarms[&sid].graph;
        assert_eq!(sg.node(&NodeId::new("in")).unwrap().at, [80.0, 80.0]);
        assert_eq!(sg.node(&NodeId::new("lead")).unwrap().at, [440.0, 80.0]);
        assert_ne!(sg.node(&NodeId::new("new_member")).unwrap().at, [0.0, 0.0]);
        assert_zero_overlaps(sg, true);
    }
}
