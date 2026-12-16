//! A layered layout of a function's graph (frame A5), in layout units
//! (logical px at 100%). Computed once per graph and deterministic: the
//! same blocks give the same picture.
//!
//! - Back edges come from a depth-first walk from the entry that takes the
//!   fall-through first, so every other edge runs down and the not-taken
//!   path reads straight down the left, the jumps off to the right.
//! - A card's rank is its longest path from the entry over the forward
//!   edges.
//! - An edge longer than one rank passes through edge points (zero-width
//!   nodes) so it runs between the cards, never through them.
//! - Barycentre sweeps order each rank to reduce crossings; an
//!   order-keeping least-squares pass centres cards over their neighbours.
//! - Edges are orthogonal: down from the source (or out of its side at the
//!   branch row when the fall-through takes the bottom), across in the gap
//!   under a rank, and down into the target's top. Back edges run up on
//!   the left.
//!
//! Ported in outline from Zword's own client (`gui/src/views/graph/
//! layout.rs`, Apache-2.0; see `crates/dove-binary/THIRD_PARTY.md`).

use dove_binary::wire::graph::EdgeKind;

/// Space between ranks: room for the bends and an arrowhead.
pub const RANK_GAP: f32 = 36.;
/// Space between two cards of a rank.
pub const CARD_GAP: f32 = 50.;
/// Space between an edge point and a card.
const POINT_GAP: f32 = 22.;
/// Space between two edge points.
const LANE_GAP: f32 = 12.;
/// How far an edge keeps from a card's corner.
const PORT_MARGIN: f32 = 12.;
/// Ports spread over a card's top at most this far apart.
const PORT_SPREAD: f32 = 30.;
/// The first bend under a rank, and the step between bends that share
/// the gap.
const BEND_FIRST: f32 = 12.;
const BEND_STEP: f32 = 6.;
const BEND_LEVELS: usize = 3;
/// Back edges run up this far left of the cards they pass, one lane each.
const BACK_LANE: f32 = 18.;
const BACK_STEP: f32 = 8.;
/// Edge points allowed in one layout; longer edges past this bend once.
const MAX_EDGE_POINTS: usize = 100_000;
const SWEEPS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

const fn pt(x: f32, y: f32) -> Point {
    Point { x, y }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn center_x(&self) -> f32 {
        self.x + self.w / 2.
    }

    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.x && point.x <= self.right() && point.y >= self.y && point.y <= self.bottom()
    }

    fn union(self, other: Rect) -> Rect {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Rect { x, y, w: self.right().max(other.right()) - x, h: self.bottom().max(other.bottom()) - y }
    }
}

/// A card to place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub width: f32,
    pub height: f32,
    /// The middle of its last (branch) row, from its top: where a jump
    /// leaves its side.
    pub branch_y: f32,
}

/// An edge to route, between two cards' indexes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
}

/// A routed edge: orthogonal points from the source to the top of the
/// target (the arrowhead's tip).
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
    /// It closes a loop.
    pub back: bool,
    pub points: Vec<Point>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// Per card, in the order given.
    pub cards: Vec<Rect>,
    pub ranks: Vec<usize>,
    /// Per rank: its top and its bottom (its tallest card's).
    pub rank_top: Vec<f32>,
    pub rank_bottom: Vec<f32>,
    pub routes: Vec<Route>,
    pub bounds: Rect,
}

impl Layout {
    /// The card under `point`.
    pub fn hit(&self, point: Point) -> Option<usize> {
        self.cards.iter().position(|card| card.contains(point))
    }
}

/// Lay out `cards` joined by `links`, `entry` first.
pub fn layout(cards: &[Card], links: &[Link], entry: usize) -> Layout {
    let n = cards.len();
    if n == 0 {
        return Layout::default();
    }
    // Out-edges per card, the fall-through first so the walk takes it.
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (index, link) in links.iter().enumerate() {
        out[link.from].push(index);
    }
    for edges in &mut out {
        edges.sort_by_key(|&edge| (walk_order(links[edge].kind), edge));
    }
    let (back, preorder) = depth_first(n, links, &out, entry.min(n - 1));
    let ranks = longest_path_ranks(n, links, &back, &preorder);
    let rank_count = ranks.iter().max().map_or(0, |max| max + 1);

    // Nodes: the cards, then edge points of forward edges over many ranks.
    let mut node_rank = ranks.clone();
    let mut node_width: Vec<f32> = cards.iter().map(|card| card.width).collect();
    let mut node_key: Vec<usize> = preorder.clone();
    let mut up: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut chains: Vec<Vec<usize>> = Vec::with_capacity(links.len());
    let mut points_left = MAX_EDGE_POINTS;
    for (index, link) in links.iter().enumerate() {
        if back[index] {
            chains.push(vec![link.from, link.to]);
            continue;
        }
        let span = ranks[link.to] - ranks[link.from];
        let mut chain = vec![link.from];
        let mut previous = link.from;
        if span > 1 && span - 1 <= points_left {
            points_left -= span - 1;
            for rank in ranks[link.from] + 1..ranks[link.to] {
                let node = node_rank.len();
                node_rank.push(rank);
                node_width.push(0.);
                // Where its target is in the walk: a jump's points sit right
                // of the fall-through it passes.
                node_key.push(preorder[link.to]);
                up.push(vec![previous]);
                down.push(Vec::new());
                down[previous].push(node);
                chain.push(node);
                previous = node;
            }
        }
        if span >= 1 && (span == 1 || chain.len() > 1) {
            down[previous].push(link.to);
            up[link.to].push(previous);
        }
        chain.push(link.to);
        chains.push(chain);
    }
    let nodes = node_rank.len();

    // Order within ranks: by the walk, then barycentre sweeps.
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); rank_count];
    for node in 0..nodes {
        layers[node_rank[node]].push(node);
    }
    for layer in &mut layers {
        layer.sort_by_key(|&node| (node_key[node], node));
    }
    let mut position = vec![0usize; nodes];
    for layer in &layers {
        for (index, &node) in layer.iter().enumerate() {
            position[node] = index;
        }
    }
    for _ in 0..SWEEPS {
        for layer in layers.iter_mut().skip(1) {
            reorder(layer, &up, &mut position);
        }
        for layer in layers.iter_mut().rev().skip(1) {
            reorder(layer, &down, &mut position);
        }
    }

    // Horizontal placement.
    let gap = |a: usize, b: usize| match (node_width[a] == 0., node_width[b] == 0.) {
        (true, true) => LANE_GAP,
        (true, false) | (false, true) => POINT_GAP,
        (false, false) => CARD_GAP,
    };
    let mut left = vec![0f32; nodes];
    for layer in &layers {
        let mut x = 0.;
        for (index, &node) in layer.iter().enumerate() {
            if index > 0 {
                x += gap(layer[index - 1], node);
            }
            left[node] = x;
            x += node_width[node];
        }
    }
    for (downward, pull) in [(true, 1.), (false, 0.5), (true, 0.5)] {
        let order: Vec<usize> = if downward { (1..rank_count).collect() } else { (0..rank_count.saturating_sub(1)).rev().collect() };
        for rank in order {
            let layer = &layers[rank];
            let neighbours = if downward { &up } else { &down };
            let mut targets = Vec::with_capacity(layer.len());
            let mut weights = Vec::with_capacity(layer.len());
            let mut separations = Vec::with_capacity(layer.len());
            for (index, &node) in layer.iter().enumerate() {
                let current = left[node] + node_width[node] / 2.;
                let linked = &neighbours[node];
                let centre = if linked.is_empty() {
                    weights.push(0.05);
                    current
                } else {
                    weights.push(1.);
                    let mean = linked.iter().map(|&other| left[other] + node_width[other] / 2.).sum::<f32>() / linked.len() as f32;
                    current + (mean - current) * pull
                };
                targets.push(centre - node_width[node] / 2.);
                if index + 1 < layer.len() {
                    separations.push(node_width[node] + gap(node, layer[index + 1]));
                }
            }
            for (&node, x) in layer.iter().zip(place_in_order(&targets, &weights, &separations)) {
                left[node] = x;
            }
        }
    }

    // Vertical placement: a rank's cards share their top.
    let mut rank_h = vec![0f32; rank_count];
    for index in 0..n {
        rank_h[ranks[index]] = rank_h[ranks[index]].max(cards[index].height);
    }
    let mut rank_top = vec![0f32; rank_count];
    for rank in 1..rank_count {
        rank_top[rank] = rank_top[rank - 1] + rank_h[rank - 1] + RANK_GAP;
    }
    let rank_bottom: Vec<f32> = (0..rank_count).map(|rank| rank_top[rank] + rank_h[rank]).collect();
    let min_left = left.iter().copied().fold(f32::INFINITY, f32::min);
    for x in &mut left {
        *x -= min_left;
    }
    let boxes: Vec<Rect> =
        (0..n).map(|index| Rect { x: left[index], y: rank_top[ranks[index]], w: cards[index].width, h: cards[index].height }).collect();
    let centre = |node: usize| left[node] + node_width[node] / 2.;

    // The first node after each edge's source, and the last before its target.
    let hop = |edge: usize| chains[edge][1];
    let origin = |edge: usize| chains[edge][chains[edge].len() - 2];

    // Ports on the targets' tops: incoming edges in the order they come from.
    let mut end_x = vec![0f32; links.len()];
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (edge, link) in links.iter().enumerate() {
        incoming[link.to].push(edge);
    }
    for (target, edges) in incoming.iter_mut().enumerate() {
        let from_x = |edge: usize| if back[edge] { f32::NEG_INFINITY } else { centre(origin(edge)) };
        edges.sort_by(|&a, &b| from_x(a).total_cmp(&from_x(b)).then(a.cmp(&b)));
        let card = boxes[target];
        let inner = (card.w - 2. * PORT_MARGIN).max(0.);
        let count = edges.len();
        let spread = if count > 1 { (inner / (count - 1) as f32).min(PORT_SPREAD) } else { 0. };
        for (slot, &edge) in edges.iter().enumerate() {
            let straight = from_x(edge);
            end_x[edge] = if count == 1 && straight >= card.x + PORT_MARGIN && straight <= card.right() - PORT_MARGIN {
                straight
            } else {
                card.center_x() + (slot as f32 - (count - 1) as f32 / 2.) * spread
            };
        }
    }
    // Where each edge heads first.
    let hop_x = |edge: usize, end_x: &[f32]| if chains[edge].len() == 2 { end_x[edge] } else { centre(hop(edge)) };
    let inside = |card: Rect, x: f32| x >= card.x + PORT_MARGIN && x <= card.right() - PORT_MARGIN;

    // Bends: each edge crossing a gap gets the next of its levels.
    let mut gap_use = vec![0usize; rank_count];
    let mut bend = |rank: usize| {
        let level = gap_use[rank] % BEND_LEVELS;
        gap_use[rank] += 1;
        rank_bottom[rank] + BEND_FIRST + BEND_STEP * level as f32
    };

    let mut routes = Vec::with_capacity(links.len());
    let mut back_lane = 0usize;
    for source in 0..n {
        let card = boxes[source];
        let forward: Vec<usize> = out[source].iter().copied().filter(|&edge| !back[edge]).collect();
        let straight = |edge: usize| inside(card, hop_x(edge, &end_x));
        // Bottom ports for the edges that don't drop straight down.
        let mut spread: Vec<usize> = forward.iter().copied().filter(|&edge| !straight(edge)).collect();
        spread.sort_by(|&a, &b| hop_x(a, &end_x).total_cmp(&hop_x(b, &end_x)).then(a.cmp(&b)));
        let any_straight = forward.iter().any(|&edge| straight(edge));
        for &edge in &out[source] {
            let link = links[edge];
            let mut points = Vec::new();
            if back[edge] {
                // Down, left to a lane past every card it passes, up, and in.
                let (low, high) = (ranks[link.to], ranks[source]);
                let lane_x = boxes
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| (low..=high).contains(&ranks[*index]))
                    .map(|(_, rect)| rect.x)
                    .fold(f32::INFINITY, f32::min)
                    - BACK_LANE
                    - BACK_STEP * back_lane as f32;
                back_lane += 1;
                let sx = card.x + PORT_MARGIN;
                let below = bend(high);
                let above = rank_top[low] - BEND_FIRST;
                points.extend([pt(sx, card.bottom()), pt(sx, below), pt(lane_x, below), pt(lane_x, above), pt(end_x[edge], above)]);
            } else {
                let first = hop_x(edge, &end_x);
                let mut x;
                if straight(edge) {
                    x = first;
                    points.push(pt(x, card.bottom()));
                } else if any_straight && link.kind == EdgeKind::Taken {
                    // The fall-through drops from the bottom: the jump leaves
                    // the side at its branch row.
                    let row = card.y + cards[source].branch_y;
                    let (side, lane) =
                        if first >= card.center_x() { (card.right(), card.right() + PORT_MARGIN) } else { (card.x, card.x - PORT_MARGIN) };
                    x = lane;
                    points.extend([pt(side, row), pt(lane, row)]);
                } else {
                    let slot = spread.iter().position(|&other| other == edge).unwrap_or_default();
                    x = card.x + card.w * (slot + 1) as f32 / (spread.len() + 1) as f32;
                    points.push(pt(x, card.bottom()));
                }
                let chain = &chains[edge];
                for pair in chain.windows(2) {
                    let next_x = if pair[1] == link.to { end_x[edge] } else { centre(pair[1]) };
                    if next_x != x {
                        let y = bend(node_rank[pair[0]]);
                        points.extend([pt(x, y), pt(next_x, y)]);
                        x = next_x;
                    }
                }
            }
            points.push(pt(end_x[edge], boxes[link.to].y));
            simplify(&mut points);
            routes.push(Route { from: source, to: link.to, kind: link.kind, back: back[edge], points });
        }
    }
    routes.sort_by_key(|route| (route.from, route.to));

    let mut bounds = boxes.iter().copied().reduce(Rect::union).unwrap_or_default();
    for point in routes.iter().flat_map(|route| route.points.iter()) {
        bounds = bounds.union(Rect { x: point.x, y: point.y, w: 0., h: 0. });
    }
    Layout { cards: boxes, ranks, rank_top, rank_bottom, routes, bounds }
}

/// The walk takes the fall-through first, then jumps, then cases.
fn walk_order(kind: EdgeKind) -> u8 {
    match kind {
        EdgeKind::NotTaken | EdgeKind::Always => 0,
        EdgeKind::Taken => 1,
        EdgeKind::Switch => 2,
    }
}

/// Which edges close a loop, and the depth-first preorder: from `entry`,
/// then from every card not yet reached.
fn depth_first(n: usize, links: &[Link], out: &[Vec<usize>], entry: usize) -> (Vec<bool>, Vec<usize>) {
    let mut back = vec![false; links.len()];
    // 0 unseen, 1 on the path, 2 done.
    let mut state = vec![0u8; n];
    let mut preorder = vec![usize::MAX; n];
    let mut counter = 0;
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for root in std::iter::once(entry).chain(0..n) {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        preorder[root] = counter;
        counter += 1;
        stack.push((root, 0));
        while let Some((node, next)) = stack.last_mut() {
            let node = *node;
            match out[node].get(*next) {
                Some(&edge) => {
                    *next += 1;
                    let target = links[edge].to;
                    match state[target] {
                        0 => {
                            state[target] = 1;
                            preorder[target] = counter;
                            counter += 1;
                            stack.push((target, 0));
                        }
                        1 => back[edge] = true,
                        _ => {}
                    }
                }
                None => {
                    state[node] = 2;
                    stack.pop();
                }
            }
        }
    }
    (back, preorder)
}

/// A card's rank: its longest forward path from a source.
fn longest_path_ranks(n: usize, links: &[Link], back: &[bool], preorder: &[usize]) -> Vec<usize> {
    let mut indegree = vec![0usize; n];
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (edge, link) in links.iter().enumerate() {
        if !back[edge] {
            indegree[link.to] += 1;
            out[link.from].push(link.to);
        }
    }
    let mut ready: Vec<usize> = (0..n).filter(|&node| indegree[node] == 0).collect();
    ready.sort_by_key(|&node| std::cmp::Reverse(preorder[node]));
    let mut rank = vec![0usize; n];
    while let Some(node) = ready.pop() {
        for &to in &out[node] {
            rank[to] = rank[to].max(rank[node] + 1);
            indegree[to] -= 1;
            if indegree[to] == 0 {
                ready.push(to);
            }
        }
    }
    rank
}

/// One barycentre step: order `layer` by the mean position of each node's
/// neighbours in the rank before (nodes without any keep their place).
fn reorder(layer: &mut [usize], neighbours: &[Vec<usize>], position: &mut [usize]) {
    let mut keyed: Vec<(f32, usize)> = layer
        .iter()
        .map(|&node| {
            let linked = &neighbours[node];
            let key = if linked.is_empty() {
                position[node] as f32
            } else {
                linked.iter().map(|&other| position[other] as f32).sum::<f32>() / linked.len() as f32
            };
            (key, node)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(position[a.1].cmp(&position[b.1])));
    for (index, (_, node)) in keyed.into_iter().enumerate() {
        layer[index] = node;
        position[node] = index;
    }
}

/// Left edges as close to `targets` as possible (weighted least squares)
/// keeping the order and `separations[i]` between node `i` and `i + 1`:
/// isotonic regression by pooling adjacent violators.
fn place_in_order(targets: &[f32], weights: &[f32], separations: &[f32]) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(targets.len());
    let mut offset = 0.;
    for index in 0..targets.len() {
        offsets.push(offset);
        if let Some(separation) = separations.get(index) {
            offset += separation;
        }
    }
    // Pools of (weighted sum, weight, count).
    let mut pools: Vec<(f32, f32, usize)> = Vec::new();
    for index in 0..targets.len() {
        let y = targets[index] - offsets[index];
        pools.push((weights[index] * y, weights[index], 1));
        while let [.., previous, last] = pools[..] {
            if previous.0 / previous.1 <= last.0 / last.1 {
                break;
            }
            pools.pop();
            if let Some(merged) = pools.last_mut() {
                *merged = (merged.0 + last.0, merged.1 + last.1, merged.2 + last.2);
            }
        }
    }
    let mut placed = Vec::with_capacity(targets.len());
    for (sum, weight, count) in pools {
        let y = sum / weight;
        for _ in 0..count {
            placed.push(y + offsets[placed.len()]);
        }
    }
    placed
}

/// Drop repeated points and the middle of three in a line.
fn simplify(points: &mut Vec<Point>) {
    points.dedup();
    let mut index = 1;
    while index + 1 < points.len() {
        let (a, b, c) = (points[index - 1], points[index], points[index + 1]);
        if (a.x == b.x && b.x == c.x) || (a.y == b.y && b.y == c.y) {
            points.remove(index);
        } else {
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EdgeKind::*;
    use std::prelude::rust_2024::test;

    fn card(height: f32) -> Card {
        Card { width: 250., height, branch_y: height - 14. }
    }

    fn link(from: usize, to: usize, kind: EdgeKind) -> Link {
        Link { from, to, kind }
    }

    /// Every segment is horizontal or vertical, and the last runs down
    /// into the target's top.
    fn assert_orthogonal(layout: &Layout) {
        for route in &layout.routes {
            for pair in route.points.windows(2) {
                assert!(pair[0].x == pair[1].x || pair[0].y == pair[1].y, "{route:?}");
            }
            let [.., before, tip] = route.points[..] else { panic!("{route:?}") };
            assert_eq!(tip.y, layout.cards[route.to].y, "{route:?}");
            assert!(before.x == tip.x && before.y < tip.y, "ends going down: {route:?}");
        }
    }

    fn assert_apart(layout: &Layout) {
        for (a, first) in layout.cards.iter().enumerate() {
            for second in &layout.cards[a + 1..] {
                let apart =
                    first.right() <= second.x || second.right() <= first.x || first.bottom() <= second.y || second.bottom() <= first.y;
                assert!(apart, "{first:?} overlaps {second:?}");
            }
        }
    }

    #[test]
    fn an_if_else_reads_down_with_the_fall_through_on_the_left() {
        // 0: je 2 (else 1); 1 and 2 join at 3.
        let cards = [card(68.), card(84.), card(68.), card(52.)];
        let links = [link(0, 2, Taken), link(0, 1, NotTaken), link(1, 3, Always), link(2, 3, Always)];
        let layout = layout(&cards, &links, 0);
        assert_eq!(layout.ranks, vec![0, 1, 1, 2]);
        assert!(layout.cards[1].x < layout.cards[2].x, "not taken left, taken right: {:?}", layout.cards);
        assert_eq!(layout.cards[1].y, 68. + RANK_GAP);
        assert_eq!(layout.cards[3].y, 68. + RANK_GAP + 84. + RANK_GAP, "a rank is as tall as its tallest card");
        assert_eq!(layout.cards[1].x + 250. + CARD_GAP, layout.cards[2].x);
        // The join sits between its two predecessors.
        let join = layout.cards[3].center_x();
        assert!(join > layout.cards[1].center_x() && join < layout.cards[2].center_x());
        assert!(layout.routes.iter().all(|route| !route.back));
        assert_orthogonal(&layout);
        assert_apart(&layout);
        assert_eq!(
            layout.routes.iter().map(|route| (route.from, route.to, route.kind)).collect::<Vec<_>>(),
            vec![(0, 1, NotTaken), (0, 2, Taken), (1, 3, Always), (2, 3, Always)]
        );
    }

    #[test]
    fn a_jump_past_the_fall_through_runs_between_the_cards() {
        // 0: je 3 (else 1 → 2 → 3): the jump spans two ranks.
        let cards = [card(68.), card(68.), card(68.), card(68.)];
        let links = [link(0, 3, Taken), link(0, 1, NotTaken), link(1, 2, Always), link(2, 3, Always)];
        let narrow = layout(&cards, &links, 0);
        assert_eq!(narrow.ranks, vec![0, 1, 2, 3]);
        // Its first edge point sits right of the fall-through, under the
        // source's right half: the jump drops from the bottom.
        let jump = narrow.routes.iter().find(|route| route.kind == Taken).unwrap();
        let source = narrow.cards[0];
        assert_eq!(jump.points[0].y, source.bottom());
        assert!(jump.points[0].x > source.center_x() && jump.points[0].x > narrow.cards[1].right(), "{jump:?}");
        assert_no_crossing(&narrow, jump);
        assert_orthogonal(&narrow);
        assert_apart(&narrow);
        // Under a wide fall-through it leaves the side at the branch row.
        let mut wide = cards;
        wide[1].width = 500.;
        let layout = layout(&wide, &links, 0);
        let jump = layout.routes.iter().find(|route| route.kind == Taken).unwrap();
        let source = layout.cards[0];
        assert_eq!(jump.points[0], pt(source.right(), source.y + 54.), "out of the side at the branch row: {jump:?}");
        assert_no_crossing(&layout, jump);
        assert_orthogonal(&layout);
        assert_apart(&layout);
    }

    /// No segment of `route` crosses a card it doesn't start or end at.
    fn assert_no_crossing(layout: &Layout, route: &Route) {
        for pair in route.points.windows(2) {
            for (index, rect) in layout.cards.iter().enumerate() {
                if index == route.from || index == route.to {
                    continue;
                }
                let (lo_x, hi_x) = (pair[0].x.min(pair[1].x), pair[0].x.max(pair[1].x));
                let (lo_y, hi_y) = (pair[0].y.min(pair[1].y), pair[0].y.max(pair[1].y));
                let crosses = hi_x > rect.x && lo_x < rect.right() && hi_y > rect.y && lo_y < rect.bottom();
                assert!(!crosses, "{pair:?} crosses card {index} {rect:?}");
            }
        }
    }

    #[test]
    fn a_loop_runs_back_up_on_the_left() {
        // 0 → 1; 1: jne 1 (back to itself through 2) ; 2 → 1 closes the loop; 1 → 3 exits.
        let cards = [card(52.), card(68.), card(52.), card(52.)];
        let links = [link(0, 1, Always), link(1, 3, Taken), link(1, 2, NotTaken), link(2, 1, Always)];
        let layout = layout(&cards, &links, 0);
        let back: Vec<_> = layout.routes.iter().filter(|route| route.back).collect();
        assert_eq!(back.len(), 1);
        assert_eq!((back[0].from, back[0].to), (2, 1));
        let lane = back[0].points.iter().map(|point| point.x).fold(f32::INFINITY, f32::min);
        assert!(lane < layout.cards.iter().map(|card| card.x).fold(f32::INFINITY, f32::min), "{back:?}");
        assert!(layout.ranks[2] > layout.ranks[1] && layout.ranks[3] > layout.ranks[1]);
        assert_orthogonal(&layout);
        assert_apart(&layout);
    }

    #[test]
    fn the_same_graph_lays_out_the_same() {
        let cards: Vec<Card> = (0..9).map(|index| card(52. + 16. * (index % 3) as f32)).collect();
        let links = [
            link(0, 1, NotTaken),
            link(0, 5, Taken),
            link(1, 2, NotTaken),
            link(1, 6, Taken),
            link(2, 3, Always),
            link(3, 8, Always),
            link(5, 6, Always),
            link(6, 7, Switch),
            link(6, 8, Switch),
            link(6, 3, Switch),
            link(7, 8, Always),
            link(4, 8, Always),
        ];
        let first = layout(&cards, &links, 0);
        assert_eq!(first, layout(&cards, &links, 0));
        assert_eq!(first.ranks[4], 0, "a card nothing reaches starts a rank of its own");
        assert_orthogonal(&first);
        assert_apart(&first);
        assert!(first.bounds.x <= 0. && first.bounds.right() >= first.cards.iter().map(Rect::right).fold(0., f32::max));
    }

    #[test]
    fn the_switch_fixture_lays_out_clean() {
        let graph = super::super::switch_graph();
        let cards: Vec<Card> = graph.blocks.iter().map(|block| card(36. + 16. * block.instructions.len().min(6) as f32)).collect();
        let mut links = Vec::new();
        for (from, block) in graph.blocks.iter().enumerate() {
            for (to, kind) in block.exits() {
                links.push(link(from, graph.block_starting(to).unwrap(), kind));
            }
        }
        let first = layout(&cards, &links, 0);
        assert_eq!(first, layout(&cards, &links, 0));
        // Entry, the dispatch beside the default, the cases, the join.
        let rank = |address: u64| first.ranks[graph.block_starting(address).unwrap()];
        assert_eq!((rank(0x180001000), rank(0x18000101e), rank(0x180001096)), (0, 1, 1));
        assert!(
            [0x180001032, 0x18000103f, 0x18000104a, 0x180001057, 0x180001066, 0x180001075, 0x180001089].iter().all(|&case| rank(case) == 2)
        );
        assert_eq!(rank(0x1800010a1), 3, "the join is last");
        assert_eq!(first.routes.iter().filter(|route| route.kind == Switch).count(), 7);
        assert!(first.routes.iter().all(|route| !route.back), "no loops in it");
        assert_eq!(first.routes.len(), links.len());
        for route in &first.routes {
            assert_no_crossing(&first, route);
        }
        assert_orthogonal(&first);
        assert_apart(&first);
    }

    #[test]
    fn pooled_placement_keeps_order_and_spacing() {
        assert_eq!(place_in_order(&[0., 0.], &[1., 1.], &[10.]), vec![-5., 5.]);
        assert_eq!(place_in_order(&[0., 100.], &[1., 1.], &[10.]), vec![0., 100.]);
        assert_eq!(layout(&[], &[], 0), Layout::default());
    }
}
