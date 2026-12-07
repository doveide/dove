//! A flow's thumbnail (`flock-flow-basic-templates.png`): its top level
//! drawn as small squares joined by clay S-curves on a dark tile, triggers
//! filled clay. One `canvas()` paint, no live elements; the layout is pure
//! ([`layout`]) and tested.

use std::sync::Arc;

use dove_flow::model::{Graph, NodeKind, WireKind};
use gpui_kit::*;

use crate::theme::Tokens;

/// A node's middle from its top-left `at`, in world units: cards are about
/// 176 wide and the first rows sit about 30 down.
const NODE_MID: [f32; 2] = [88., 30.];

/// A thumbnail's size class.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThumbStyle {
    /// A node's square, px.
    pub node: f32,
    /// Its corner.
    pub radius: f32,
    /// Wires' stroke, px.
    pub stroke: f32,
    /// Space kept clear inside the tile's edges, px.
    pub inset: [f32; 2],
    /// Fit each axis on its own (fills a wide, short tile), rather than one
    /// scale for both.
    pub stretch: bool,
}

impl ThumbStyle {
    /// The Advanced card's rows (96 × 54).
    pub const ROW: ThumbStyle = ThumbStyle { node: 6.5, radius: 1.5, stroke: 1., inset: [7., 8.], stretch: true };
    /// The template picker's cards (about 198 × 130).
    pub const CARD: ThumbStyle = ThumbStyle { node: 12., radius: 2.5, stroke: 1.5, inset: [14., 20.], stretch: false };
}

/// A thumbnail's tile: the window's ground, opaque, so it reads the same on
/// a tinted (selected) card.
pub fn tile_color(t: &Tokens) -> Hsla {
    Hsla { a: 1., ..t.window_bg }
}

/// What [`layout`] places: squares (centre, trigger?) and curves (from, to).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub nodes: Vec<([f32; 2], bool)>,
    pub wires: Vec<([f32; 2], [f32; 2])>,
}

/// `graph`'s squares and curves in a `size` tile (px, origin top-left):
/// node middles fitted into the tile less `style.inset` (one scale for both
/// axes, centred; each axis on its own with `style.stretch`), wires from a
/// square's right edge to the next one's left. Can-talk and results wires,
/// self-loops and wires between squares in one column are left out: at
/// this size they only add noise (results mostly run beside runs-next).
pub fn layout(graph: &Graph, size: [f32; 2], style: ThumbStyle) -> Layout {
    let mids: Vec<[f32; 2]> = graph.nodes.iter().map(|node| [node.at[0] + NODE_MID[0], node.at[1] + NODE_MID[1]]).collect();
    if mids.is_empty() {
        return Layout::default();
    }
    let (mut min, mut max) = ([f32::MAX; 2], [f32::MIN; 2]);
    for mid in &mids {
        for axis in 0..2 {
            min[axis] = min[axis].min(mid[axis]);
            max[axis] = max[axis].max(mid[axis]);
        }
    }
    let room = [
        (size[0] - 2. * style.inset[0] - style.node).max(1.),
        (size[1] - 2. * style.inset[1] - style.node).max(1.),
    ];
    let span = [max[0] - min[0], max[1] - min[1]];
    let fit = |axis: usize| (span[axis] > 0.).then(|| room[axis] / span[axis]);
    let scale = match (style.stretch, fit(0), fit(1)) {
        // Each axis on its own, but neither more than 2.5× the other: a
        // node a few units off the line stays a few pixels off it.
        (true, Some(x), Some(y)) => [x.min(y * 2.5), y.min(x * 2.5)],
        (true, x, y) => [x.unwrap_or(0.), y.unwrap_or(0.)],
        (false, Some(x), Some(y)) => [x.min(y); 2],
        (false, x, y) => [x.or(y).unwrap_or(0.); 2],
    };
    let offset = [(size[0] - span[0] * scale[0]) / 2., (size[1] - span[1] * scale[1]) / 2.];
    let place = |mid: [f32; 2]| [offset[0] + (mid[0] - min[0]) * scale[0], offset[1] + (mid[1] - min[1]) * scale[1]];
    let placed: Vec<[f32; 2]> = mids.iter().copied().map(place).collect();
    let nodes = graph.nodes.iter().zip(&placed).map(|(node, at)| (*at, node.kind.is_trigger())).collect();
    let index = |id| graph.nodes.iter().position(|node| &node.id == id);
    let half = style.node / 2.;
    let mut wires: Vec<([f32; 2], [f32; 2])> = Vec::new();
    let joined = |wire: &dove_flow::model::Wire| {
        graph.wires.iter().any(|other| {
            other.kind != WireKind::Results && other.kind != WireKind::CanTalk && other.from.node == wire.from.node && other.to.node == wire.to.node
        })
    };
    for wire in &graph.wires {
        // A results wire beside a runs-next one between the same nodes is
        // one curve; alone (a swarm's findings into Wait for all) it is the
        // only link and is drawn.
        if wire.kind == WireKind::CanTalk || (wire.kind == WireKind::Results && joined(wire)) {
            continue;
        }
        let (Some(from), Some(to)) = (index(&wire.from.node), index(&wire.to.node)) else { continue };
        let (a, b) = (placed[from], placed[to]);
        if from == to || (b[0] - a[0]).abs() < style.node {
            continue;
        }
        let (start, end) = if b[0] > a[0] { ([a[0] + half, a[1]], [b[0] - half, b[1]]) } else { ([a[0] - half, a[1]], [b[0] + half, b[1]]) };
        // Two ports of one pair (then + task) draw one curve.
        if !wires.contains(&(start, end)) {
            wires.push((start, end));
        }
    }
    Layout { nodes, wires }
}

/// The thumbnail element: fills its parent (give the parent a size).
pub fn thumbnail(graph: Arc<Graph>, style: ThumbStyle, t: &Tokens) -> impl IntoElement + use<> {
    let wire = t.accent.opacity(0.8);
    let trigger = t.accent;
    let node_fill = t.raised_bg;
    let node_border = t.border_strong;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let dims = [f32::from(bounds.size.width), f32::from(bounds.size.height)];
            let shapes = layout(&graph, dims, style);
            let at = |p: [f32; 2]| point(bounds.origin.x + px(p[0]), bounds.origin.y + px(p[1]));
            for (from, to) in &shapes.wires {
                let bend = ((to[0] - from[0]).abs() / 2.).max(4.) * (to[0] - from[0]).signum();
                let mut path = PathBuilder::stroke(px(style.stroke));
                path.move_to(at(*from));
                path.cubic_bezier_to(at(*to), at([from[0] + bend, from[1]]), at([to[0] - bend, to[1]]));
                if let Ok(path) = path.build() {
                    window.paint_path(path, wire);
                }
            }
            let half = style.node / 2.;
            for (mid, is_trigger) in &shapes.nodes {
                let square = Bounds::new(at([mid[0] - half, mid[1] - half]), size(px(style.node), px(style.node)));
                let quad = if *is_trigger {
                    fill(square, trigger)
                } else {
                    fill(square, node_fill).border_widths(px(1.)).border_color(node_border)
                };
                window.paint_quad(quad.corner_radii(px(style.radius)));
            }
        },
    )
    .size_full()
}

/// Whether a flow has triggers other than the prompt (it runs on its own,
/// while dove is open), as the card says it: "PR comments", "file saves",
/// "a schedule".
pub fn trigger_words(graph: &Graph) -> Vec<&'static str> {
    let mut words = Vec::new();
    for node in &graph.nodes {
        let word = match node.kind {
            NodeKind::OnPrComment { .. } => "PR comments",
            NodeKind::OnFileSave { .. } => "file saves",
            NodeKind::OnSchedule { .. } => "a schedule",
            _ => continue,
        };
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_flow::model::{Node, NodeId, PortId, PortRef, Wire, WireId};

    fn node(id: &str, at: [f32; 2], kind: NodeKind) -> Node {
        Node { id: NodeId::new(id), at, kind }
    }

    fn wire(id: &str, kind: WireKind, from: (&str, &str), to: (&str, &str)) -> Wire {
        Wire {
            id: WireId::new(id),
            kind,
            from: PortRef { node: NodeId::new(from.0), port: PortId::new(from.1) },
            to: PortRef { node: NodeId::new(to.0), port: PortId::new(to.1) },
            retry: None,
        }
    }

    fn report() -> NodeKind {
        NodeKind::ReportToYou(dove_flow::model::ReportNode { chat: true, destinations: Vec::new(), when: Default::default() })
    }

    #[test]
    fn a_line_of_three_sits_centred_and_joins_edge_to_edge() {
        let graph = Graph {
            nodes: vec![
                node("a", [0., 0.], NodeKind::OnPrompt),
                node("b", [200., 0.], NodeKind::Parallel { lanes: 2 }),
                node("c", [400., 0.], report()),
            ],
            wires: vec![
                wire("w1", WireKind::RunsNext, ("a", "then"), ("b", "start")),
                wire("w2", WireKind::HandsWorkTo, ("a", "task"), ("b", "task")),
                wire("w3", WireKind::RunsNext, ("b", "a"), ("c", "report")),
            ],
        };
        let style = ThumbStyle { node: 10., radius: 2., stroke: 1., inset: [10., 10.], stretch: false };
        let shapes = layout(&graph, [200., 100.], style);
        // Room: 200 - 20 - 10 = 170 across a 400 span.
        assert_eq!(shapes.nodes, vec![([15., 50.], true), ([100., 50.], false), ([185., 50.], false)]);
        assert_eq!(shapes.wires, vec![([20., 50.], [95., 50.]), ([105., 50.], [180., 50.])], "then + task draw one curve");
    }

    #[test]
    fn talk_self_loops_and_same_column_wires_are_left_out() {
        let graph = Graph {
            nodes: vec![
                node("a", [0., 0.], NodeKind::OnPrompt),
                node("b", [300., 0.], NodeKind::Parallel { lanes: 2 }),
                node("c", [300., 200.], NodeKind::Parallel { lanes: 2 }),
            ],
            wires: vec![
                wire("w1", WireKind::HandsWorkTo, ("a", "task"), ("b", "task")),
                wire("w2", WireKind::HandsWorkTo, ("b", "hands"), ("c", "task")),
                wire("w3", WireKind::CanTalk, ("a", "talk"), ("c", "talk")),
                wire("w4", WireKind::HandsWorkTo, ("b", "hands"), ("b", "task")),
            ],
        };
        let shapes = layout(&graph, [96., 54.], ThumbStyle::ROW);
        assert_eq!(shapes.nodes.len(), 3);
        assert_eq!(shapes.wires.len(), 1);
        for (mid, _) in &shapes.nodes {
            assert!(mid[0] >= ThumbStyle::ROW.inset[0] && mid[0] <= 96. - ThumbStyle::ROW.inset[0], "{mid:?} inside");
            assert!(mid[1] >= ThumbStyle::ROW.inset[1] && mid[1] <= 54. - ThumbStyle::ROW.inset[1], "{mid:?} inside");
        }
    }

    #[test]
    fn the_fixtures_lay_out_and_name_their_triggers() {
        for text in [
            include_str!("../../../../../dove-flow/tests/fixtures/research-build.dove-flow"),
            include_str!("../../../../../dove-flow/tests/fixtures/reverse-engineering.dove-flow"),
            include_str!("../../../../../dove-flow/tests/fixtures/default.dove-flow"),
        ] {
            let flow = dove_flow::parse(text).unwrap();
            let shapes = layout(&flow.graph, [198., 130.], ThumbStyle::CARD);
            assert_eq!(shapes.nodes.len(), flow.graph.nodes.len());
            assert!(!shapes.wires.is_empty());
            assert!(trigger_words(&flow.graph).is_empty());
        }
        let graph = Graph {
            nodes: vec![
                node("a", [0., 0.], NodeKind::OnSchedule { schedule: dove_flow::model::Schedule::Daily { at: "09:00".into() } }),
                node("b", [0., 0.], NodeKind::OnPrComment { filter: dove_flow::model::PrCommentFilter::Mentions }),
            ],
            wires: Vec::new(),
        };
        assert_eq!(trigger_words(&graph), vec!["a schedule", "PR comments"]);
        assert_eq!(layout(&graph, [96., 54.], ThumbStyle::ROW).nodes[0].0, [48., 27.], "one point sits in the middle");
    }
}
