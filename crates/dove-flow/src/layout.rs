//! Deterministic Sugiyama-lite layered DAG auto-layout for [`Graph`] and [`Swarm`].
//!
//! Eliminates LLM `[x, y]` coordinate guessing: assigns topological ranks
//! (ignoring `retry` back-edges and `CanTalk` arcs), runs 2-pass barycenter
//! crossing minimization per layer, and spaces nodes cleanly with zero overlaps.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use crate::model::{Graph, NodeId, Swarm, SwarmId, WireKind};

const LAYER_X_STEP: f32 = 340.0;
const ROW_Y_STEP: f32 = 210.0;
const ORIGIN_X: f32 = 80.0;
const ORIGIN_Y: f32 = 80.0;

/// Compute deterministic non-overlapping `[x, y]` coordinates for every node in `graph`
/// (and optionally every subflow in `swarms`).
pub fn auto_layout(graph: &mut Graph, swarms: &mut BTreeMap<SwarmId, Swarm>) {
    layout_graph(graph);
    for swarm in swarms.values_mut() {
        layout_graph(&mut swarm.graph);
    }
}

/// Lay out a single [`Graph`] using topological ranking + barycenter ordering.
pub fn layout_graph(graph: &mut Graph) {
    if graph.nodes.is_empty() {
        return;
    }
    let idx_by_id: HashMap<&NodeId, usize> = graph.nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect();
    let n = graph.nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];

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
    }

    // Kahn's topological pass for longest-path layering (with cycle-safe fallback).
    let mut rank = vec![0usize; n];
    let mut q: VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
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
    // Any remaining nodes in an unmarked cycle get placed one column past their visited predecessors.
    for i in 0..n {
        if !visited.contains(&i) {
            let max_pred = radj[i].iter().map(|&p| rank[p] + 1).max().unwrap_or(0);
            rank[i] = max_pred;
        }
    }

    let max_rank = rank.iter().copied().max().unwrap_or(0);
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in rank.iter().enumerate() {
        layers[r].push(i);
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
                let ba = barycenter(&radj[a], &pos_in_layer);
                let bb = barycenter(&radj[b], &pos_in_layer);
                ba.total_cmp(&bb).then(a.cmp(&b))
            });
            for (pos, &node) in layer.iter().enumerate() {
                pos_in_layer[node] = pos as f32;
            }
        }
        let end = layers.len().saturating_sub(1);
        for layer in layers[..end].iter_mut().rev() {
            layer.sort_by(|&a, &b| {
                let ba = barycenter(&adj[a], &pos_in_layer);
                let bb = barycenter(&adj[b], &pos_in_layer);
                ba.total_cmp(&bb).then(a.cmp(&b))
            });
            for (pos, &node) in layer.iter().enumerate() {
                pos_in_layer[node] = pos as f32;
            }
        }
    }

    // Assign centered `[x, y]` positions per layer.
    let max_rows = layers.iter().map(Vec::len).max().unwrap_or(1) as f32;
    let center_y = ORIGIN_Y + 0.5 * (max_rows - 1.0) * ROW_Y_STEP;
    for (r, layer) in layers.iter().enumerate() {
        let x = ORIGIN_X + (r as f32) * LAYER_X_STEP;
        let span = ((layer.len().saturating_sub(1)) as f32) * ROW_Y_STEP;
        let start_y = (center_y - 0.5 * span).max(ORIGIN_Y);
        for (row, &node_idx) in layer.iter().enumerate() {
            graph.nodes[node_idx].at = [x, start_y + (row as f32) * ROW_Y_STEP];
        }
    }
}

fn barycenter(neighbors: &[usize], pos: &[f32]) -> f32 {
    if neighbors.is_empty() {
        return 0.0;
    }
    let sum: f32 = neighbors.iter().map(|&u| pos[u]).sum();
    sum / (neighbors.len() as f32)
}
