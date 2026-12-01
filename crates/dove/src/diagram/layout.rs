//! Geometry for parsed diagrams: a layered (Sugiyama-lite) flowchart layout
//! and a sequence layout, both producing a [`Scene`] of absolutely placed
//! primitives for the renderer.
//!
//! Text is measured through [`Measure`], so the layout runs (and is tested)
//! without a window. Sizes follow the diagram card of the Flock v2 frame
//! (FigCraft 29737): 12px mono labels with 10.5px captions in nodes padded
//! 7/12, 56px between ranks left to right, and edges that start 6px from a
//! node and end in a chevron about 10px before the next.

use std::collections::VecDeque;

use gpui_kit::SharedString;

use super::parse::{Direction, End, Flowchart, Head, LineStyle, NotePlacement, SeqEvent, Sequence, Shape};

/// Node padding (frame: `7 12`) and its 1px stroke.
const PAD_X: f32 = 12.;
const PAD_Y: f32 = 7.;
const STROKE: f32 = 1.;
/// Between a node's label and its first caption.
const CAPTION_GAP: f32 = 2.;
/// A line starts (and, without a head, ends) this far from its node.
const EDGE_GAP: f32 = 6.;
/// With an arrowhead the chevron's tip sits `ARROW_TIP` from the node and the
/// line stops at `ARROW_LINE`, as the frame's lucide chevron does.
const ARROW_TIP: f32 = 9.75;
const ARROW_LINE: f32 = 16.;
/// Circle and cross heads: their centre's distance from the node.
const HEAD_CENTER: f32 = 9.5;
/// Labels sit above a horizontal flow's line, beside a vertical one's.
const LABEL_RISE: f32 = 6.5;
const LABEL_SIDE: f32 = 6.;
/// Space between layers along the flow, and the thinnest link layer between
/// two ranks: 18 + 20 + 18 is the frame's 56px from node to node.
const LAYER_GAP_H: f32 = 18.;
const LINK_LAYER_H: f32 = 20.;
const LAYER_GAP_V: f32 = 16.;
const LINK_LAYER_V: f32 = 12.;
/// Space between neighbours in a rank: nodes stacked (left to right flow),
/// nodes side by side (top down), and anything next to an edge.
const NODE_GAP_H: f32 = 16.;
const NODE_GAP_V: f32 = 24.;
const DUMMY_GAP: f32 = 10.;
/// Subgraph boxes.
const CLUSTER_PAD: f32 = 12.;
const CLUSTER_TITLE_TOP: f32 = 8.;
const CLUSTER_TITLE_GAP: f32 = 6.;
/// Self loops reach this far out of their node.
const LOOP_REACH: f32 = 26.;
/// Cylinder cap radius and subroutine bar inset.
pub const CYLINDER_RY: f32 = 5.;
pub const SUBROUTINE_INSET: f32 = 6.;

/// The type of each piece of text the diagrams draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextRole {
    /// A node's first line (and a participant's name): mono 12.
    NodeTitle,
    /// A node's further lines: 10.5.
    NodeCaption,
    /// A link's label: 10.
    EdgeLabel,
    /// A subgraph's title.
    ClusterTitle,
    /// A sequence message.
    Message,
    /// A sequence note.
    Note,
    /// A sequence block's keyword (`loop`, `alt`).
    BlockTag,
    /// A sequence block's condition.
    BlockLabel,
}

impl TextRole {
    pub fn size(self) -> f32 {
        match self {
            Self::NodeTitle => 12.,
            Self::NodeCaption | Self::ClusterTitle | Self::Message | Self::Note => 10.5,
            Self::EdgeLabel | Self::BlockTag | Self::BlockLabel => 10.,
        }
    }

    pub fn line_height(self) -> f32 {
        match self {
            Self::NodeTitle => 16.,
            Self::NodeCaption | Self::ClusterTitle | Self::Message | Self::Note => 13.,
            Self::EdgeLabel | Self::BlockTag | Self::BlockLabel => 12.,
        }
    }

    pub fn mono(self) -> bool {
        self == Self::NodeTitle
    }

    pub fn medium(self) -> bool {
        self == Self::BlockTag
    }
}

/// Measures a line of text in a role's face and size.
pub trait Measure {
    fn width(&self, text: &str, role: TextRole) -> f32;
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

pub const fn pt(x: f32, y: f32) -> Pt {
    Pt { x, y }
}

impl std::ops::Add for Pt {
    type Output = Pt;
    fn add(self, o: Pt) -> Pt {
        pt(self.x + o.x, self.y + o.y)
    }
}

impl std::ops::Sub for Pt {
    type Output = Pt;
    fn sub(self, o: Pt) -> Pt {
        pt(self.x - o.x, self.y - o.y)
    }
}

impl std::ops::Mul<f32> for Pt {
    type Output = Pt;
    fn mul(self, k: f32) -> Pt {
        pt(self.x * k, self.y * k)
    }
}

impl std::ops::Neg for Pt {
    type Output = Pt;
    fn neg(self) -> Pt {
        pt(-self.x, -self.y)
    }
}

impl Pt {
    fn dot(self, o: Pt) -> f32 {
        self.x * o.x + self.y * o.y
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn around(center: Pt, w: f32, h: f32) -> Self {
        Rect { x: center.x - w / 2., y: center.y - h / 2., w, h }
    }

    pub fn center(&self) -> Pt {
        pt(self.x + self.w / 2., self.y + self.h / 2.)
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Whether the two overlap by more than a hairline.
    #[cfg(test)]
    fn overlaps(&self, o: &Rect) -> bool {
        const EPS: f32 = 0.01;
        self.x < o.right() - EPS && o.x < self.right() - EPS && self.y < o.bottom() - EPS && o.y < self.bottom() - EPS
    }

    #[cfg(test)]
    fn contains(&self, o: &Rect) -> bool {
        o.x >= self.x && o.y >= self.y && o.right() <= self.right() && o.bottom() <= self.bottom()
    }
}

/// Boxes drawn behind (clusters, blocks) or over (notes, activations) lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A flowchart subgraph.
    Cluster,
    /// A sequence `loop`/`alt`/... outline.
    Block,
    /// The keyword tab of a [`FrameKind::Block`].
    Tag,
    /// A sequence `rect` highlight.
    Area,
    Note,
    Activation,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub rect: Rect,
    pub kind: FrameKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireKind {
    /// A flowchart link.
    Edge,
    /// A sequence message.
    Message,
    Lifeline,
    /// The dashed `else` line in a sequence block.
    Divider,
}

/// A line end marker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cap {
    /// A chevron with its tip at `tip`, pointing along `dir` (a unit vector).
    Arrow { tip: Pt, dir: Pt },
    Circle { center: Pt },
    Cross { center: Pt },
}

/// A stroked path of cubic segments.
#[derive(Clone, Debug, PartialEq)]
pub struct Wire {
    pub kind: WireKind,
    pub style: LineStyle,
    pub start: Pt,
    /// `[control_a, control_b, end]` per segment.
    pub segments: Vec<[Pt; 3]>,
    pub caps: Vec<Cap>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeBox {
    pub rect: Rect,
    pub shape: Shape,
    pub highlighted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Center,
    Start,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub rect: Rect,
    pub text: SharedString,
    pub role: TextRole,
    /// Drawn in the accent (a highlighted node's captions).
    pub accent: bool,
    pub align: Align,
}

/// Everything a diagram draws, in its own coordinates from (0, 0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    pub width: f32,
    pub height: f32,
    pub frames: Vec<Frame>,
    pub wires: Vec<Wire>,
    pub nodes: Vec<NodeBox>,
    pub texts: Vec<Text>,
}

impl Scene {
    /// Move everything so the top-left extent is (0, 0) and size the scene to
    /// fit.
    fn normalize(&mut self) {
        let mut min = pt(f32::INFINITY, f32::INFINITY);
        let mut max = pt(f32::NEG_INFINITY, f32::NEG_INFINITY);
        let mut grow = |p: Pt| {
            min = pt(min.x.min(p.x), min.y.min(p.y));
            max = pt(max.x.max(p.x), max.y.max(p.y));
        };
        let rects = self
            .frames
            .iter()
            .map(|f| f.rect)
            .chain(self.nodes.iter().map(|n| n.rect))
            .chain(self.texts.iter().map(|t| t.rect));
        for r in rects {
            grow(pt(r.x, r.y));
            grow(pt(r.right(), r.bottom()));
        }
        for wire in &self.wires {
            grow(wire.start);
            for seg in &wire.segments {
                seg.iter().copied().for_each(&mut grow);
            }
            for cap in &wire.caps {
                let c = match *cap {
                    Cap::Arrow { tip, .. } => tip,
                    Cap::Circle { center } | Cap::Cross { center } => center,
                };
                grow(c - pt(4., 4.));
                grow(c + pt(4., 4.));
            }
        }
        if min.x > max.x {
            return;
        }
        let shift = -min;
        for f in &mut self.frames {
            f.rect.x += shift.x;
            f.rect.y += shift.y;
        }
        for n in &mut self.nodes {
            n.rect.x += shift.x;
            n.rect.y += shift.y;
        }
        for t in &mut self.texts {
            t.rect.x += shift.x;
            t.rect.y += shift.y;
        }
        for wire in &mut self.wires {
            wire.start = wire.start + shift;
            for seg in &mut wire.segments {
                for p in seg.iter_mut() {
                    *p = *p + shift;
                }
            }
            for cap in &mut wire.caps {
                match cap {
                    Cap::Arrow { tip, .. } => *tip = *tip + shift,
                    Cap::Circle { center } | Cap::Cross { center } => *center = *center + shift,
                }
            }
        }
        self.width = (max.x - min.x).ceil();
        self.height = (max.y - min.y).ceil();
    }
}

/// Height of a node's text: the title and its captions.
fn block_height(captions: usize) -> f32 {
    let title = TextRole::NodeTitle.line_height();
    if captions == 0 {
        title
    } else {
        title + CAPTION_GAP + captions as f32 * TextRole::NodeCaption.line_height()
    }
}

/// Outer size of a node whose text block is `tw` by `th`.
fn shape_size(shape: Shape, tw: f32, th: f32) -> (f32, f32) {
    let w = tw + 2. * (PAD_X + STROKE);
    let h = th + 2. * (PAD_Y + STROKE);
    match shape {
        Shape::Rect | Shape::Round => (w, h),
        Shape::Subroutine => (w + 2. * SUBROUTINE_INSET, h),
        Shape::Stadium => (tw + h.max(2. * PAD_X) + 2. * STROKE, h),
        Shape::Cylinder => (w, h + 2. * CYLINDER_RY),
        Shape::Circle | Shape::DoubleCircle => {
            let d = (tw * tw + th * th).sqrt() + 2. * (PAD_Y + STROKE);
            let d = if shape == Shape::DoubleCircle { d + 8. } else { d };
            (d.max(h), d.max(h))
        }
        Shape::Diamond => {
            // Half-diagonals a, b with the text box's corner on the edge.
            let (wi, hi) = (tw + 2. * PAD_X, th + 2. * PAD_Y);
            let b = hi / 2. + 18.;
            let a = (wi / 2.) / (1. - (hi / 2.) / b);
            (2. * a, 2. * b)
        }
        Shape::Hexagon => (w + h / 2., h),
        Shape::Asymmetric => (w + h / 4., h),
        Shape::Parallelogram | Shape::ParallelogramAlt | Shape::Trapezoid | Shape::TrapezoidAlt => {
            (w + 2. * slant(h), h)
        }
    }
}

/// Horizontal run of a parallelogram's or trapezoid's slanted side.
pub fn slant(h: f32) -> f32 {
    h * 0.3
}

/// The point a shape's text block centres on.
fn text_center(rect: Rect, shape: Shape) -> Pt {
    let c = rect.center();
    match shape {
        Shape::Asymmetric => pt(c.x + rect.h / 8., c.y),
        Shape::Cylinder => pt(c.x, c.y + CYLINDER_RY),
        _ => c,
    }
}

fn node_texts(texts: &mut Vec<Text>, rect: Rect, shape: Shape, title: &str, captions: &[String], accent: bool) {
    let c = text_center(rect, shape);
    let mut y = c.y - block_height(captions.len()) / 2.;
    let line = TextRole::NodeTitle.line_height();
    texts.push(Text {
        rect: Rect { x: rect.x, y, w: rect.w, h: line },
        text: title.to_string().into(),
        role: TextRole::NodeTitle,
        accent: false,
        align: Align::Center,
    });
    y += line + CAPTION_GAP;
    let line = TextRole::NodeCaption.line_height();
    for caption in captions {
        texts.push(Text {
            rect: Rect { x: rect.x, y, w: rect.w, h: line },
            text: caption.clone().into(),
            role: TextRole::NodeCaption,
            accent,
            align: Align::Center,
        });
        y += line;
    }
}

/// A unit vector along a direction's flow, in screen coordinates.
fn flow(dir: Direction) -> Pt {
    match dir {
        Direction::TopDown => pt(0., 1.),
        Direction::BottomUp => pt(0., -1.),
        Direction::LeftRight => pt(1., 0.),
        Direction::RightLeft => pt(-1., 0.),
    }
}

/// Where a line leaves `port` heading `out`, and the head drawn there.
fn cap(port: Pt, out: Pt, head: Head) -> (Pt, Option<Cap>) {
    match head {
        Head::None => (port + out * EDGE_GAP, None),
        Head::Arrow => (port + out * ARROW_LINE, Some(Cap::Arrow { tip: port + out * ARROW_TIP, dir: -out })),
        Head::Circle => (port + out * (HEAD_CENTER + 3.5), Some(Cap::Circle { center: port + out * HEAD_CENTER })),
        Head::Cross => (port + out * HEAD_CENTER, Some(Cap::Cross { center: port + out * HEAD_CENTER })),
    }
}

/// Cubic segments through `points` whose tangents all run along `f`, so a
/// path through a chain of dummies bends smoothly at each.
fn smooth(points: &[Pt], f: Pt) -> Vec<[Pt; 3]> {
    points
        .windows(2)
        .map(|w| {
            let (a, b) = (w[0], w[1]);
            let reach = (b - a).dot(f).abs().max(8.) / 2.;
            [a + f * reach, b - f * reach, b]
        })
        .collect()
}

/// An edge from `src` to `tgt` through `mids`, flowing along `f`.
fn route(src: Rect, tgt: Rect, mids: &[Pt], f: Pt, start: Head, end: Head, style: LineStyle) -> Wire {
    let half = |r: &Rect| (f.x.abs() * r.w + f.y.abs() * r.h) / 2.;
    let from = src.center() + f * half(&src);
    let to = tgt.center() - f * half(&tgt);
    let (first, head_a) = cap(from, f, start);
    let (last, head_b) = cap(to, -f, end);
    let mut points = Vec::with_capacity(mids.len() + 2);
    points.push(first);
    points.extend_from_slice(mids);
    points.push(last);
    Wire {
        kind: WireKind::Edge,
        style,
        start: first,
        segments: smooth(&points, f),
        caps: head_a.into_iter().chain(head_b).collect(),
    }
}

fn label_rect(anchor: Pt, w: f32, h: f32, horizontal: bool) -> Rect {
    if horizontal {
        Rect { x: anchor.x - w / 2., y: anchor.y - LABEL_RISE - h, w, h }
    } else {
        Rect { x: anchor.x + LABEL_SIDE, y: anchor.y - h / 2., w, h }
    }
}

fn edge_label(texts: &mut Vec<Text>, rect: Rect, label: &str) {
    texts.push(Text {
        rect,
        text: label.to_string().into(),
        role: TextRole::EdgeLabel,
        accent: false,
        align: Align::Center,
    });
}

// ---------------------------------------------------------------------------
// Layered layout of one graph level
// ---------------------------------------------------------------------------

struct LEdge {
    a: usize,
    b: usize,
    minlen: usize,
    /// Label size (w, h).
    label: Option<(f32, f32)>,
}

struct Layered {
    size: (f32, f32),
    centers: Vec<Pt>,
    /// Waypoints per edge, from its layout source to its layout target: the
    /// dummies on rank layers, and a straight run past the label.
    chains: Vec<Vec<Pt>>,
    /// Edges turned around to break cycles.
    reversed: Vec<bool>,
    labels: Vec<Option<Pt>>,
}

struct VNode {
    layer: usize,
    /// Cross-axis extent before and after the anchor.
    before: f32,
    after: f32,
    /// Extent along the flow.
    thick: f32,
    dummy: bool,
    /// A dummy of an edge spanning more than one rank.
    long: bool,
}

/// Rank, order and place `sizes` (w, h) for `edges`, flowing along `dir`.
/// `loop_extra` widens an item's cross extent for its self loops.
fn layered(sizes: &[(f32, f32)], loop_extra: &[f32], edges: &[LEdge], dir: Direction) -> Layered {
    let n = sizes.len();
    if n == 0 {
        return Layered {
            size: (0., 0.),
            centers: Vec::new(),
            chains: vec![Vec::new(); edges.len()],
            reversed: vec![false; edges.len()],
            labels: vec![None; edges.len()],
        };
    }
    let horizontal = dir.horizontal();
    let main = |s: (f32, f32)| if horizontal { s.0 } else { s.1 };
    let cross = |s: (f32, f32)| if horizontal { s.1 } else { s.0 };

    // 1. Break cycles: a DFS from the sources reverses edges that close one.
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut has_in = vec![false; n];
    for (k, e) in edges.iter().enumerate() {
        out[e.a].push(k);
        has_in[e.b] = true;
    }
    let mut reversed = vec![false; edges.len()];
    let mut state = vec![0u8; n];
    let roots = (0..n).filter(|&v| !has_in[v]).chain((0..n).filter(|&v| has_in[v]));
    for root in roots {
        if state[root] != 0 {
            continue;
        }
        state[root] = 1;
        let mut stack = vec![(root, 0usize)];
        while let Some(top) = stack.len().checked_sub(1) {
            let (v, next) = stack[top];
            if let Some(&k) = out[v].get(next) {
                stack[top].1 += 1;
                let w = edges[k].b;
                match state[w] {
                    0 => {
                        state[w] = 1;
                        stack.push((w, 0));
                    }
                    1 => reversed[k] = true,
                    _ => {}
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    // (source, target, span) along the layout direction; ranks step by two so
    // the odd layers between them can carry edge labels.
    let dag: Vec<(usize, usize, usize)> = edges
        .iter()
        .zip(&reversed)
        .map(|(e, &r)| if r { (e.b, e.a, 2 * e.minlen) } else { (e.a, e.b, 2 * e.minlen) })
        .collect();

    // 2. Longest-path ranking.
    let mut succ: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    let mut indeg = vec![0usize; n];
    for &(s, t, len) in &dag {
        succ[s].push((t, len));
        indeg[t] += 1;
    }
    let sources: Vec<bool> = indeg.iter().map(|&d| d == 0).collect();
    let mut queue: VecDeque<usize> = (0..n).filter(|&v| indeg[v] == 0).collect();
    let mut topo = Vec::with_capacity(n);
    let mut rank = vec![0usize; n];
    while let Some(v) = queue.pop_front() {
        topo.push(v);
        for &(t, len) in &succ[v] {
            rank[t] = rank[t].max(rank[v] + len);
            indeg[t] -= 1;
            if indeg[t] == 0 {
                queue.push_back(t);
            }
        }
    }
    // Pull sources down next to their nearest successor.
    for &v in topo.iter().rev() {
        if sources[v] {
            if let Some(r) = succ[v].iter().map(|&(t, len)| rank[t] - len).min() {
                rank[v] = r;
            }
        }
    }
    let low = rank.iter().copied().min().unwrap_or(0);
    rank.iter_mut().for_each(|r| *r -= low);
    let layer_count = rank.iter().copied().max().unwrap_or(0) + 1;

    // 3. The layered graph: real items, then a dummy per layer an edge crosses.
    let mut vs: Vec<VNode> = (0..n)
        .map(|v| VNode {
            layer: rank[v],
            before: cross(sizes[v]) / 2.,
            after: cross(sizes[v]) / 2. + loop_extra[v],
            thick: main(sizes[v]),
            dummy: false,
            long: false,
        })
        .collect();
    let mut up: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut down: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut chain_vs: Vec<Vec<usize>> = Vec::with_capacity(edges.len());
    let mut label_vs: Vec<Option<usize>> = Vec::with_capacity(edges.len());
    for (k, &(s, t, _)) in dag.iter().enumerate() {
        let (rs, rt) = (rank[s], rank[t]);
        let label_layer = edges[k].label.map(|_| {
            let mid = rs + (rt - rs) / 2;
            if mid % 2 == 0 { mid - 1 } else { mid }
        });
        let mut chain = Vec::new();
        let mut label_v = None;
        let mut prev = s;
        for layer in rs + 1..rt {
            let (before, after, thick) = match edges[k].label {
                Some((w, h)) if Some(layer) == label_layer => {
                    if horizontal {
                        (h + LABEL_RISE, 0., w)
                    } else {
                        (0., LABEL_SIDE + w, h)
                    }
                }
                _ => (0., 0., 0.),
            };
            let v = vs.len();
            vs.push(VNode { layer, before, after, thick, dummy: true, long: rt - rs > 2 });
            up.push(vec![prev]);
            down.push(Vec::new());
            down[prev].push(v);
            if Some(layer) == label_layer {
                label_v = Some(v);
            }
            chain.push(v);
            prev = v;
        }
        down[prev].push(t);
        up[t].push(prev);
        chain_vs.push(chain);
        label_vs.push(label_v);
    }
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for (v, node) in vs.iter().enumerate() {
        layers[node.layer].push(v);
    }

    // 4. Crossing reduction: barycenter sweeps, keeping the best order seen.
    let mut pos = vec![0usize; vs.len()];
    let index = |layers: &[Vec<usize>], pos: &mut [usize]| {
        for layer in layers {
            for (i, &v) in layer.iter().enumerate() {
                pos[v] = i;
            }
        }
    };
    index(&layers, &mut pos);
    let mut best = layers.clone();
    let mut best_crossings = crossings(&layers, &down, &pos);
    for sweep in 0..16 {
        if best_crossings == 0 {
            break;
        }
        let downward = sweep % 2 == 0;
        let order: Vec<usize> = if downward { (1..layer_count).collect() } else { (0..layer_count.saturating_sub(1)).rev().collect() };
        for l in order {
            let refs = if downward { &up } else { &down };
            let mut keyed: Vec<(f32, usize)> = layers[l]
                .iter()
                .map(|&v| {
                    let nb = &refs[v];
                    let key = if nb.is_empty() {
                        pos[v] as f32
                    } else {
                        nb.iter().map(|&u| pos[u] as f32).sum::<f32>() / nb.len() as f32
                    };
                    (key, v)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0));
            layers[l] = keyed.into_iter().map(|(_, v)| v).collect();
            for (i, &v) in layers[l].iter().enumerate() {
                pos[v] = i;
            }
        }
        let c = crossings(&layers, &down, &pos);
        if c < best_crossings {
            best_crossings = c;
            best = layers.clone();
        }
    }
    let layers = best;
    index(&layers, &mut pos);

    // 5. Cross-axis coordinates: pull each node toward its neighbours'
    // average, keeping the order and the gaps (least squares per layer).
    let node_gap = if horizontal { NODE_GAP_H } else { NODE_GAP_V };
    let sep = |a: &VNode, b: &VNode| a.after + b.before + if a.dummy || b.dummy { DUMMY_GAP } else { node_gap };
    let mut coord = vec![0f32; vs.len()];
    for layer in &layers {
        let mut prev: Option<usize> = None;
        for &v in layer {
            coord[v] = match prev {
                Some(p) => coord[p] + sep(&vs[p], &vs[v]),
                None => vs[v].before,
            };
            prev = Some(v);
        }
    }
    const PASSES: usize = 24;
    for pass in 0..PASSES {
        let both = pass >= PASSES - 6;
        let downward = pass % 2 == 0;
        let order: Vec<usize> = if downward { (0..layer_count).collect() } else { (0..layer_count).rev().collect() };
        for l in order {
            let layer = &layers[l];
            if layer.is_empty() {
                continue;
            }
            let mut desired = Vec::with_capacity(layer.len());
            let mut weight = Vec::with_capacity(layer.len());
            for &v in layer {
                let refs: Vec<usize> = if both {
                    up[v].iter().chain(&down[v]).copied().collect()
                } else if downward {
                    up[v].clone()
                } else {
                    down[v].clone()
                };
                if refs.is_empty() {
                    desired.push(coord[v]);
                    weight.push(0.5);
                } else {
                    // A node follows its short links; long ones bend around.
                    let short = refs.iter().any(|&u| !vs[u].long);
                    let pull = |u: usize| if !vs[v].dummy && short && vs[u].long { 0. } else { 1. };
                    let total: f32 = refs.iter().map(|&u| pull(u)).sum();
                    desired.push(refs.iter().map(|&u| coord[u] * pull(u)).sum::<f32>() / total);
                    // Dummies weigh more so long edges run straight.
                    weight.push(if vs[v].dummy { 2. } else { 1. });
                }
            }
            let seps: Vec<f32> = layer.windows(2).map(|w| sep(&vs[w[0]], &vs[w[1]])).collect();
            for (v, c) in layer.iter().zip(place(&desired, &weight, &seps)) {
                coord[*v] = c;
            }
        }
    }
    let low = vs.iter().zip(&coord).map(|(v, c)| c - v.before).fold(f32::INFINITY, f32::min);
    coord.iter_mut().for_each(|c| *c -= low);
    let cross_total = vs.iter().zip(&coord).map(|(v, c)| c + v.after).fold(0., f32::max);

    // 6. Along the flow: each layer as thick as its thickest member.
    let (layer_gap, link_min) = if horizontal { (LAYER_GAP_H, LINK_LAYER_H) } else { (LAYER_GAP_V, LINK_LAYER_V) };
    let thick: Vec<f32> = layers
        .iter()
        .enumerate()
        .map(|(l, layer)| {
            let t = layer.iter().map(|&v| vs[v].thick).fold(0., f32::max);
            if l % 2 == 1 { t.max(link_min) } else { t }
        })
        .collect();
    let mut mpos = vec![0f32; layer_count];
    mpos[0] = thick[0] / 2.;
    for l in 1..layer_count {
        mpos[l] = mpos[l - 1] + thick[l - 1] / 2. + layer_gap + thick[l] / 2.;
    }
    let main_total = mpos[layer_count - 1] + thick[layer_count - 1] / 2.;

    let to_xy = |m: f32, c: f32| match dir {
        Direction::TopDown => pt(c, m),
        Direction::BottomUp => pt(c, main_total - m),
        Direction::LeftRight => pt(m, c),
        Direction::RightLeft => pt(main_total - m, c),
    };
    let at = |v: usize| to_xy(mpos[vs[v].layer], coord[v]);
    Layered {
        size: if horizontal { (main_total, cross_total) } else { (cross_total, main_total) },
        centers: (0..n).map(at).collect(),
        chains: chain_vs
            .iter()
            .map(|chain| {
                let mut points = Vec::new();
                for &v in chain {
                    let node = &vs[v];
                    // Only label dummies have thickness: the line runs
                    // straight past the label so it never crosses it.
                    if node.thick > 0. {
                        let m = mpos[node.layer];
                        points.push(to_xy(m - node.thick / 2., coord[v]));
                        points.push(to_xy(m + node.thick / 2., coord[v]));
                    } else if node.layer % 2 == 0 {
                        points.push(at(v));
                    }
                }
                points
            })
            .collect(),
        reversed,
        labels: label_vs.iter().map(|v| v.map(at)).collect(),
    }
}

/// Edge crossings between each pair of adjacent layers.
fn crossings(layers: &[Vec<usize>], down: &[Vec<usize>], pos: &[usize]) -> usize {
    let mut total = 0;
    for layer in layers {
        let pairs: Vec<(usize, usize)> =
            layer.iter().flat_map(|&u| down[u].iter().map(move |&v| (pos[u], pos[v]))).collect();
        for (i, a) in pairs.iter().enumerate() {
            for b in &pairs[i + 1..] {
                if (a.0 < b.0 && a.1 > b.1) || (a.0 > b.0 && a.1 < b.1) {
                    total += 1;
                }
            }
        }
    }
    total
}

/// Positions closest (weighted least squares) to `desired` that keep each
/// neighbour at least `seps[i]` after the one before: pool adjacent
/// violators on the gap-adjusted targets.
fn place(desired: &[f32], weight: &[f32], seps: &[f32]) -> Vec<f32> {
    let n = desired.len();
    let mut offset = vec![0f32; n];
    for i in 1..n {
        offset[i] = offset[i - 1] + seps[i - 1];
    }
    // (weighted sum, total weight, members)
    let mut blocks: Vec<(f32, f32, usize)> = Vec::with_capacity(n);
    for i in 0..n {
        let w = weight[i].max(1e-3);
        blocks.push((w * (desired[i] - offset[i]), w, 1));
        while blocks.len() >= 2 {
            let b = blocks[blocks.len() - 1];
            let a = blocks[blocks.len() - 2];
            if a.0 / a.1 <= b.0 / b.1 {
                break;
            }
            blocks.pop();
            *blocks.last_mut().unwrap() = (a.0 + b.0, a.1 + b.1, a.2 + b.2);
        }
    }
    let mut out = Vec::with_capacity(n);
    for (sum, w, count) in blocks {
        let mean = sum / w;
        for _ in 0..count {
            out.push(mean + offset[out.len()]);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Flowchart
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Node(usize),
    Cluster(usize),
}

enum Placement {
    /// A self loop on the item at (level, index).
    Loop,
    /// Laid out at a level: (level, edge index there).
    Level(usize, usize),
    /// One end contains the other (a subgraph linked to its own member).
    Direct(usize),
}

pub fn flowchart(chart: &Flowchart, m: &dyn Measure) -> Scene {
    let levels = chart.subgraphs.len() + 1;
    let node_level = |n: usize| chart.nodes[n].parent.map_or(0, |s| s + 1);
    let cluster_level = |s: usize| chart.subgraphs[s].parent.map_or(0, |p| p + 1);

    // Subgraphs inherit their parent's direction (parents come first).
    let mut dirs = vec![chart.direction; levels];
    for (s, sg) in chart.subgraphs.iter().enumerate() {
        dirs[s + 1] = sg.direction.unwrap_or(dirs[cluster_level(s)]);
    }

    let mut items: Vec<Vec<Item>> = vec![Vec::new(); levels];
    let mut slot_node = vec![0usize; chart.nodes.len()];
    let mut slot_cluster = vec![0usize; chart.subgraphs.len()];
    for end in &chart.order {
        match *end {
            End::Node(n) => {
                let level = node_level(n);
                slot_node[n] = items[level].len();
                items[level].push(Item::Node(n));
            }
            End::Cluster(s) => {
                let level = cluster_level(s);
                slot_cluster[s] = items[level].len();
                items[level].push(Item::Cluster(s));
            }
        }
    }

    // Node sizes share one text block height, as the frame's row does.
    let content_h = chart.nodes.iter().map(|n| block_height(n.captions.len())).fold(0., f32::max);
    let node_size: Vec<(f32, f32)> = chart
        .nodes
        .iter()
        .map(|node| {
            let tw = std::iter::once(m.width(&node.title, TextRole::NodeTitle))
                .chain(node.captions.iter().map(|c| m.width(c, TextRole::NodeCaption)))
                .fold(0., f32::max)
                .ceil();
            shape_size(node.shape, tw, content_h)
        })
        .collect();

    // Each end's chain of (level, item) from the root down.
    let path = |end: End| -> Vec<(usize, Item)> {
        let (mut level, mut item) = match end {
            End::Node(n) => (node_level(n), Item::Node(n)),
            End::Cluster(s) => (cluster_level(s), Item::Cluster(s)),
        };
        let mut out = vec![(level, item)];
        while level > 0 {
            let s = level - 1;
            item = Item::Cluster(s);
            level = cluster_level(s);
            out.push((level, item));
        }
        out.reverse();
        out
    };
    let slot = |item: Item| match item {
        Item::Node(n) => slot_node[n],
        Item::Cluster(s) => slot_cluster[s],
    };
    let label_size = |label: &Option<String>| {
        label.as_deref().map(|l| (m.width(l, TextRole::EdgeLabel).ceil(), TextRole::EdgeLabel.line_height()))
    };

    let mut level_edges: Vec<Vec<LEdge>> = (0..levels).map(|_| Vec::new()).collect();
    let mut loop_extra: Vec<Vec<f32>> = items.iter().map(|level| vec![0.; level.len()]).collect();
    let mut placement = Vec::with_capacity(chart.edges.len());
    for edge in &chart.edges {
        if edge.from == edge.to {
            let (level, item) = *path(edge.from).last().unwrap();
            let label = label_size(&edge.label).map_or(0., |(w, h)| if dirs[level].horizontal() { h } else { w } + 4.);
            let extra = &mut loop_extra[level][slot(item)];
            *extra = extra.max(LOOP_REACH + label);
            placement.push(Placement::Loop);
            continue;
        }
        let (pa, pb) = (path(edge.from), path(edge.to));
        match pa.iter().zip(&pb).position(|(a, b)| a.1 != b.1) {
            Some(k) => {
                let level = pa[k].0;
                placement.push(Placement::Level(level, level_edges[level].len()));
                level_edges[level].push(LEdge {
                    a: slot(pa[k].1),
                    b: slot(pb[k].1),
                    minlen: edge.length.max(1),
                    label: label_size(&edge.label),
                });
            }
            None => placement.push(Placement::Direct(pa[pa.len().min(pb.len()) - 1].0)),
        }
    }

    // Lay out the deepest subgraphs first: each becomes a box in its parent.
    let mut results: Vec<Option<Layered>> = (0..levels).map(|_| None).collect();
    let mut cluster_size = vec![(0f32, 0f32); chart.subgraphs.len()];
    let mut title_band = vec![0f32; chart.subgraphs.len()];
    for level in (0..levels).rev() {
        let sizes: Vec<(f32, f32)> = items[level]
            .iter()
            .map(|item| match *item {
                Item::Node(n) => node_size[n],
                Item::Cluster(s) => cluster_size[s],
            })
            .collect();
        let result = layered(&sizes, &loop_extra[level], &level_edges[level], dirs[level]);
        if level > 0 {
            let s = level - 1;
            let title = &chart.subgraphs[s].title;
            let title_w = if title.is_empty() { 0. } else { m.width(title, TextRole::ClusterTitle).ceil() };
            title_band[s] = if title.is_empty() { 0. } else { TextRole::ClusterTitle.line_height() + CLUSTER_TITLE_GAP };
            let (w, h) = result.size;
            // Wide enough that the title stops short of the middle, where
            // links into the subgraph arrive.
            let w = w.max(2. * (title_w + 8.));
            cluster_size[s] = (w + 2. * CLUSTER_PAD, h + 2. * CLUSTER_PAD + title_band[s]);
        }
        results[level] = Some(result);
    }
    let results: Vec<Layered> = results.into_iter().map(Option::unwrap).collect();

    // Place every level inside its box, from the root down.
    let mut origin = vec![pt(0., 0.); levels];
    let mut node_rect = vec![Rect::default(); chart.nodes.len()];
    let mut cluster_rect = vec![Rect::default(); chart.subgraphs.len()];
    for level in 0..levels {
        for (i, item) in items[level].iter().enumerate() {
            let center = origin[level] + results[level].centers[i];
            match *item {
                Item::Node(n) => node_rect[n] = Rect::around(center, node_size[n].0, node_size[n].1),
                Item::Cluster(s) => {
                    let (w, h) = cluster_size[s];
                    let rect = Rect::around(center, w, h);
                    cluster_rect[s] = rect;
                    let inner = results[s + 1].size;
                    origin[s + 1] = pt(rect.x + (w - inner.0) / 2., rect.y + CLUSTER_PAD + title_band[s]);
                }
            }
        }
    }

    let mut scene = Scene::default();
    for (s, sg) in chart.subgraphs.iter().enumerate() {
        let rect = cluster_rect[s];
        scene.frames.push(Frame { rect, kind: FrameKind::Cluster });
        if !sg.title.is_empty() {
            scene.texts.push(Text {
                rect: Rect {
                    x: rect.x + CLUSTER_PAD,
                    y: rect.y + CLUSTER_TITLE_TOP,
                    w: rect.w - 2. * CLUSTER_PAD,
                    h: TextRole::ClusterTitle.line_height(),
                },
                text: sg.title.clone().into(),
                role: TextRole::ClusterTitle,
                accent: false,
                align: Align::Start,
            });
        }
    }
    for (n, node) in chart.nodes.iter().enumerate() {
        scene.nodes.push(NodeBox { rect: node_rect[n], shape: node.shape, highlighted: node.highlighted });
        node_texts(&mut scene.texts, node_rect[n], node.shape, &node.title, &node.captions, node.highlighted);
    }

    let rect_of = |end: End| match end {
        End::Node(n) => node_rect[n],
        End::Cluster(s) => cluster_rect[s],
    };
    let level_of = |end: End| match end {
        End::Node(n) => node_level(n),
        End::Cluster(s) => cluster_level(s),
    };
    for (edge, placed) in chart.edges.iter().zip(&placement) {
        let label = label_size(&edge.label);
        let (wire, label_at) = match *placed {
            Placement::Loop => {
                let level = level_of(edge.from);
                let (wire, apex) = self_loop(rect_of(edge.from), flow(dirs[level]), edge.style);
                let horizontal = dirs[level].horizontal();
                let at = label.map(|(w, h)| {
                    if horizontal {
                        Rect { x: apex.x - w / 2., y: apex.y + 4., w, h }
                    } else {
                        Rect { x: apex.x + 4., y: apex.y - h / 2., w, h }
                    }
                });
                (wire, at)
            }
            Placement::Level(level, k) => {
                let result = &results[level];
                let f = flow(dirs[level]);
                let reversed = result.reversed[k];
                let mut mids: Vec<Pt> = result.chains[k].iter().map(|&p| origin[level] + p).collect();
                if reversed {
                    mids.reverse();
                }
                let f = if reversed { -f } else { f };
                let wire = route(rect_of(edge.from), rect_of(edge.to), &mids, f, edge.start, edge.end, edge.style);
                let at = label.zip(result.labels[k]).map(|((w, h), anchor)| {
                    label_rect(origin[level] + anchor, w, h, dirs[level].horizontal())
                });
                (wire, at)
            }
            Placement::Direct(level) => {
                let f = flow(dirs[level]);
                let wire = route(rect_of(edge.from), rect_of(edge.to), &[], f, edge.start, edge.end, edge.style);
                let last = wire.segments.last().map_or(wire.start, |s| s[2]);
                let mid = (wire.start + last) * 0.5;
                let at = label.map(|(w, h)| label_rect(mid, w, h, dirs[level].horizontal()));
                (wire, at)
            }
        };
        if let (Some(rect), Some(text)) = (label_at, edge.label.as_deref()) {
            edge_label(&mut scene.texts, rect, text);
        }
        if edge.style != LineStyle::Invisible {
            scene.wires.push(wire);
        }
    }
    scene.normalize();
    scene
}

/// A loop out of and back into `rect`'s side, beside the flow `f`. Returns
/// the wire and the loop's outermost point.
fn self_loop(rect: Rect, f: Pt, style: LineStyle) -> (Wire, Pt) {
    let p = pt(f.y.abs(), f.x.abs());
    let along = pt(f.x.abs(), f.y.abs());
    let half = (p.x * rect.w + p.y * rect.h) / 2.;
    let side = rect.center() + p * half;
    let start = side - along * 8. + p * 2.;
    let tip = side + along * 8. + p * 2.;
    let end = tip + p * (ARROW_TIP - ARROW_LINE).abs();
    let wire = Wire {
        kind: WireKind::Edge,
        style,
        start,
        segments: vec![[start + p * LOOP_REACH - along * 8., end + p * LOOP_REACH + along * 8., end]],
        caps: vec![Cap::Arrow { tip, dir: -p }],
    };
    (wire, side + p * (2. + LOOP_REACH * 0.75))
}

// ---------------------------------------------------------------------------
// Sequence
// ---------------------------------------------------------------------------

/// Minimum space between participant boxes.
const PARTICIPANT_GAP: f32 = 24.;
/// Space under the boxes before the first row.
const SEQ_TOP: f32 = 18.;
/// After a message's line.
const MESSAGE_AFTER: f32 = 18.;
/// Between a message's label and its line.
const MESSAGE_LABEL_GAP: f32 = 4.;
/// A self message's reach and drop.
const SELF_REACH: f32 = 30.;
const SELF_DROP: f32 = 14.;
const NOTE_PAD_X: f32 = 10.;
const NOTE_PAD_Y: f32 = 6.;
const NOTE_OFFSET: f32 = 8.;
const NOTE_AFTER: f32 = 12.;
/// A block's keyword row, and its side padding.
const BLOCK_HEAD: f32 = 24.;
const BLOCK_PAD: f32 = 10.;
/// Activation bar width.
const ACTIVATION_W: f32 = 8.;

struct OpenBlock {
    keyword: String,
    label: String,
    y: f32,
    x0: f32,
    x1: f32,
    splits: Vec<(f32, String)>,
}

fn message_label(autonumber: bool, number: usize, text: &str) -> String {
    if autonumber { format!("{number}. {text}") } else { text.to_string() }
}

pub fn sequence(seq: &Sequence, m: &dyn Measure) -> Scene {
    let n = seq.participants.len();
    let lines_w = |text: &str, role| text.split('\n').map(|l| m.width(l, role)).fold(0., f32::max).ceil();
    let box_h = TextRole::NodeTitle.line_height() + 2. * (PAD_Y + STROKE);
    let widths: Vec<f32> = seq
        .participants
        .iter()
        .map(|p| shape_size(if p.actor { Shape::Stadium } else { Shape::Rect }, lines_w(&p.label, TextRole::NodeTitle), TextRole::NodeTitle.line_height()).0)
        .collect();

    // Columns: wide enough for the boxes, then for every label between them.
    let mut gaps: Vec<f32> = (1..n).map(|i| widths[i - 1] / 2. + widths[i] / 2. + PARTICIPANT_GAP).collect();
    let mut needs: Vec<(usize, usize, f32)> = Vec::new();
    let mut number = 0;
    for event in &seq.events {
        match event {
            SeqEvent::Message { from, to, text, .. } => {
                number += 1;
                let w = lines_w(&message_label(seq.autonumber, number, text), TextRole::Message);
                if from == to {
                    let need = w.max(SELF_REACH) + 24.;
                    if from + 1 < n {
                        needs.push((*from, from + 1, need));
                    }
                } else {
                    needs.push(((*from).min(*to), (*from).max(*to), w + 32.));
                }
            }
            SeqEvent::Note { placement, text } => {
                let w = lines_w(text, TextRole::Note) + 2. * NOTE_PAD_X;
                match *placement {
                    NotePlacement::LeftOf(a) if a > 0 => needs.push((a - 1, a, w + 2. * NOTE_OFFSET)),
                    NotePlacement::RightOf(a) if a + 1 < n => needs.push((a, a + 1, w + 2. * NOTE_OFFSET)),
                    NotePlacement::Over(a, b) if a == b => {
                        let half = w / 2. + 16.;
                        if a > 0 {
                            needs.push((a - 1, a, half));
                        }
                        if a + 1 < n {
                            needs.push((a, a + 1, half));
                        }
                    }
                    // Notes past the outer lifelines and over several
                    // participants grow the scene instead.
                    _ => {}
                }
            }
            _ => {}
        }
    }
    needs.sort_by_key(|&(a, b, _)| b - a);
    for (a, b, need) in needs {
        let have: f32 = gaps[a..b].iter().sum();
        if have < need {
            let add = (need - have) / (b - a) as f32;
            gaps[a..b].iter_mut().for_each(|g| *g += add);
        }
    }
    let mut xs = vec![widths[0] / 2.];
    for g in &gaps {
        xs.push(xs.last().unwrap() + g);
    }

    let mut scene = Scene::default();
    for (i, p) in seq.participants.iter().enumerate() {
        let rect = Rect { x: xs[i] - widths[i] / 2., y: 0., w: widths[i], h: box_h };
        let shape = if p.actor { Shape::Stadium } else { Shape::Rect };
        scene.nodes.push(NodeBox { rect, shape, highlighted: false });
        node_texts(&mut scene.texts, rect, shape, &p.label, &[], false);
    }

    let mut y = box_h + SEQ_TOP;
    let mut active: Vec<Vec<f32>> = vec![Vec::new(); n];
    let mut bars: Vec<Rect> = Vec::new();
    let mut blocks: Vec<OpenBlock> = Vec::new();
    let touch = |blocks: &mut Vec<OpenBlock>, x0: f32, x1: f32| {
        if let Some(open) = blocks.last_mut() {
            open.x0 = open.x0.min(x0);
            open.x1 = open.x1.max(x1);
        }
    };
    let lines = |text: &str, role: TextRole, x: f32, y: f32, w: f32, align: Align, texts: &mut Vec<Text>| {
        let lh = role.line_height();
        for (k, line) in text.split('\n').enumerate() {
            let rx = if align == Align::Center { x - w / 2. } else { x };
            texts.push(Text {
                rect: Rect { x: rx, y: y + k as f32 * lh, w, h: lh },
                text: line.to_string().into(),
                role,
                accent: false,
                align,
            });
        }
    };
    let bar_half = |active: &[Vec<f32>], p: usize| if active[p].is_empty() { 0. } else { ACTIVATION_W / 2. };
    let close_bar = |active: &mut [Vec<f32>], bars: &mut Vec<Rect>, p: usize, y: f32| {
        if let Some(start) = active[p].pop() {
            let depth = active[p].len() as f32;
            bars.push(Rect {
                x: xs[p] - ACTIVATION_W / 2. + depth * ACTIVATION_W / 2.,
                y: start,
                w: ACTIVATION_W,
                h: (y - start).max(ACTIVATION_W),
            });
        }
    };

    let mut number = 0;
    for event in &seq.events {
        match event {
            SeqEvent::Message { from, to, text, style, start, end, activate, deactivate } => {
                number += 1;
                let label = message_label(seq.autonumber, number, text);
                let w = lines_w(&label, TextRole::Message);
                let label_h = label.split('\n').count() as f32 * TextRole::Message.line_height();
                let (from, to) = (*from, *to);
                if from == to {
                    let x = xs[from] + bar_half(&active, from);
                    lines(&label, TextRole::Message, x + 8., y, w + 2., Align::Start, &mut scene.texts);
                    y += label_h + MESSAGE_LABEL_GAP;
                    let tip = pt(x, y + SELF_DROP);
                    let (line_end, cap_b) = message_cap(tip, pt(1., 0.), *end);
                    let (line_start, cap_a) = message_cap(pt(x, y), pt(1., 0.), *start);
                    scene.wires.push(Wire {
                        kind: WireKind::Message,
                        style: *style,
                        start: line_start,
                        segments: vec![[
                            pt(x + SELF_REACH, line_start.y),
                            pt(x + SELF_REACH, line_end.y),
                            line_end,
                        ]],
                        caps: cap_a.into_iter().chain(cap_b).collect(),
                    });
                    touch(&mut blocks, x - ACTIVATION_W, x + (8. + w).max(SELF_REACH));
                    y += SELF_DROP;
                } else {
                    let dir = if xs[to] > xs[from] { 1. } else { -1. };
                    let a = pt(xs[from] + dir * bar_half(&active, from), 0.);
                    let mid = (xs[from] + xs[to]) / 2.;
                    lines(&label, TextRole::Message, mid, y, w + 2., Align::Center, &mut scene.texts);
                    y += label_h + MESSAGE_LABEL_GAP;
                    if *activate {
                        active[to].push(y);
                    }
                    let b = pt(xs[to] - dir * bar_half(&active, to), y);
                    let a = pt(a.x, y);
                    let (line_start, cap_a) = message_cap(a, pt(dir, 0.), *start);
                    let (line_end, cap_b) = message_cap(b, pt(-dir, 0.), *end);
                    scene.wires.push(Wire {
                        kind: WireKind::Message,
                        style: *style,
                        start: line_start,
                        segments: vec![[line_start, line_end, line_end]],
                        caps: cap_a.into_iter().chain(cap_b).collect(),
                    });
                    touch(&mut blocks, xs[from].min(xs[to]).min(mid - w / 2.), xs[from].max(xs[to]).max(mid + w / 2.));
                }
                if *deactivate {
                    close_bar(&mut active, &mut bars, from, y);
                }
                y += MESSAGE_AFTER;
            }
            SeqEvent::Note { placement, text } => {
                let count = text.split('\n').count() as f32;
                let mut w = lines_w(text, TextRole::Note) + 2. * NOTE_PAD_X;
                let h = count * TextRole::Note.line_height() + 2. * NOTE_PAD_Y;
                let x = match *placement {
                    NotePlacement::LeftOf(a) => xs[a] - NOTE_OFFSET - w,
                    NotePlacement::RightOf(a) => xs[a] + NOTE_OFFSET,
                    NotePlacement::Over(a, b) => {
                        if a != b {
                            w = w.max(xs[b] - xs[a] + 2. * 16.);
                        }
                        (xs[a] + xs[b]) / 2. - w / 2.
                    }
                };
                let rect = Rect { x, y, w, h };
                scene.frames.push(Frame { rect, kind: FrameKind::Note });
                lines(text, TextRole::Note, rect.center().x, y + NOTE_PAD_Y, w, Align::Center, &mut scene.texts);
                touch(&mut blocks, rect.x, rect.right());
                y += h + NOTE_AFTER;
            }
            SeqEvent::BlockStart { keyword, label } => {
                blocks.push(OpenBlock {
                    keyword: keyword.clone(),
                    label: label.clone(),
                    y,
                    x0: f32::INFINITY,
                    x1: f32::NEG_INFINITY,
                    splits: Vec::new(),
                });
                y += if keyword == "rect" { BLOCK_PAD } else { BLOCK_HEAD };
            }
            SeqEvent::BlockSplit { label, .. } => {
                if let Some(open) = blocks.last_mut() {
                    open.splits.push((y, label.clone()));
                }
                y += BLOCK_HEAD;
            }
            SeqEvent::BlockEnd => {
                let Some(mut open) = blocks.pop() else { continue };
                y += BLOCK_PAD / 2.;
                if open.x0 > open.x1 {
                    open.x0 = xs[0] - widths[0] / 2.;
                    open.x1 = xs[n - 1] + widths[n - 1] / 2.;
                }
                let rect = Rect { x: open.x0 - BLOCK_PAD, y: open.y, w: open.x1 - open.x0 + 2. * BLOCK_PAD, h: y - open.y };
                if open.keyword == "rect" {
                    scene.frames.push(Frame { rect, kind: FrameKind::Area });
                } else {
                    scene.frames.push(Frame { rect, kind: FrameKind::Block });
                    let tag_w = m.width(&open.keyword, TextRole::BlockTag).ceil() + 2.;
                    let tag = Rect { x: rect.x, y: rect.y, w: tag_w + 16., h: 18. };
                    scene.frames.push(Frame { rect: tag, kind: FrameKind::Tag });
                    scene.texts.push(Text {
                        rect: Rect { x: tag.x, y: tag.y + 3., w: tag.w, h: TextRole::BlockTag.line_height() },
                        text: open.keyword.clone().into(),
                        role: TextRole::BlockTag,
                        accent: false,
                        align: Align::Center,
                    });
                    if !open.label.is_empty() {
                        let text = format!("[{}]", open.label);
                        let w = m.width(&text, TextRole::BlockLabel).ceil() + 2.;
                        lines(&text, TextRole::BlockLabel, tag.right() + 8., tag.y + 3., w, Align::Start, &mut scene.texts);
                    }
                    for (sy, label) in &open.splits {
                        scene.wires.push(Wire {
                            kind: WireKind::Divider,
                            style: LineStyle::Dotted,
                            start: pt(rect.x, *sy),
                            segments: vec![[pt(rect.x, *sy), pt(rect.right(), *sy), pt(rect.right(), *sy)]],
                            caps: Vec::new(),
                        });
                        if !label.is_empty() {
                            let text = format!("[{label}]");
                            let w = m.width(&text, TextRole::BlockLabel).ceil() + 2.;
                            lines(&text, TextRole::BlockLabel, rect.x + 8., sy + 6., w, Align::Start, &mut scene.texts);
                        }
                    }
                }
                touch(&mut blocks, rect.x, rect.right());
                y += BLOCK_PAD;
            }
            SeqEvent::Activate(p) => active[*p].push(y),
            SeqEvent::Deactivate(p) => close_bar(&mut active, &mut bars, *p, y),
        }
    }
    y += 8.;
    for p in 0..n {
        while !active[p].is_empty() {
            close_bar(&mut active, &mut bars, p, y);
        }
    }
    for &x in &xs {
        scene.wires.push(Wire {
            kind: WireKind::Lifeline,
            style: LineStyle::Solid,
            start: pt(x, box_h),
            segments: vec![[pt(x, box_h), pt(x, y), pt(x, y)]],
            caps: Vec::new(),
        });
    }
    scene.frames.extend(bars.into_iter().map(|rect| Frame { rect, kind: FrameKind::Activation }));
    scene.normalize();
    scene
}

/// A message line's end at `port` heading `out` (into the line).
fn message_cap(port: Pt, out: Pt, head: Head) -> (Pt, Option<Cap>) {
    match head {
        Head::None => (port, None),
        Head::Arrow => (port + out * (ARROW_LINE - ARROW_TIP), Some(Cap::Arrow { tip: port, dir: -out })),
        Head::Circle => (port + out * 7., Some(Cap::Circle { center: port + out * 3.5 })),
        Head::Cross => (port + out * 3.5, Some(Cap::Cross { center: port + out * 3.5 })),
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::{Body, parse};
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    /// Every character 7px wide (mono 12 is ~7.2), half that for small text.
    struct Fixed;

    impl Measure for Fixed {
        fn width(&self, text: &str, role: TextRole) -> f32 {
            let per = if role.mono() { 7. } else { 5. };
            text.chars().count() as f32 * per
        }
    }

    fn layout(src: &str) -> (Flowchart, Scene) {
        let Body::Flowchart(chart) = parse(src).expect("parses").body else { panic!("not a flowchart") };
        let scene = flowchart(&chart, &Fixed);
        (chart, scene)
    }

    fn rect(chart: &Flowchart, scene: &Scene, id: &str) -> Rect {
        scene.nodes[chart.nodes.iter().position(|n| n.id == id).expect("node")].rect
    }

    fn assert_no_overlap(scene: &Scene) {
        for (i, a) in scene.nodes.iter().enumerate() {
            for b in &scene.nodes[i + 1..] {
                assert!(!a.rect.overlaps(&b.rect), "{:?} overlaps {:?}", a.rect, b.rect);
            }
        }
    }

    #[test]
    fn frame_row_matches_design() {
        let (chart, scene) = layout(
            "flowchart LR\nA[\".dove/settings.toml<br/>project · 80 ms\"] -->|else| B[\"settings.json<br/>user · unset\"] -->|else| C[\"default<br/>150 ms\"] --> D[\"debounce = 80 ms<br/>used by GutterWatcher\"]\nclassDef hot fill:#f96\nclass D hot",
        );
        let (a, b, c, d) = (rect(&chart, &scene, "A"), rect(&chart, &scene, "B"), rect(&chart, &scene, "C"), rect(&chart, &scene, "D"));
        // 47px tall two-line nodes, 56px apart, on one row.
        for r in [a, b, c, d] {
            assert_eq!(r.h, 47.);
            assert_eq!(r.center().y, a.center().y);
        }
        assert_eq!(b.x - a.right(), 56.);
        assert_eq!(c.x - b.right(), 56.);
        assert_eq!(d.x - c.right(), 56.);
        assert!(scene.nodes[3].highlighted);
        // Labels sit above their line, centred between the nodes.
        let label = scene.texts.iter().find(|t| t.role == TextRole::EdgeLabel).unwrap();
        assert_eq!(label.rect.center().x, (a.right() + b.x) / 2.);
        assert!(label.rect.bottom() < a.center().y);
        // Every link has a chevron, the lines run straight.
        assert_eq!(scene.wires.len(), 3);
        for wire in &scene.wires {
            assert!(matches!(wire.caps[..], [Cap::Arrow { dir, .. }] if dir == pt(1., 0.)));
            assert!(wire.segments.iter().all(|s| s.iter().all(|p| p.y == wire.start.y)));
        }
    }

    #[test]
    fn single_line_nodes_share_the_row_height() {
        let (chart, scene) = layout("flowchart LR\nk[keystroke] --> b[\"Buffer<br/>rope\"]");
        assert_eq!(rect(&chart, &scene, "k").h, rect(&chart, &scene, "b").h);
        let (chart, scene) = layout("flowchart LR\nk[keystroke] --> b[frame]");
        assert_eq!(rect(&chart, &scene, "k").h, 32.);
        let _ = chart;
    }

    #[test]
    fn top_down_ranks() {
        let (chart, scene) = layout("flowchart TD\na --> b --> c\nb --> d");
        let (a, b, c, d) = (rect(&chart, &scene, "a"), rect(&chart, &scene, "b"), rect(&chart, &scene, "c"), rect(&chart, &scene, "d"));
        assert!(a.bottom() < b.y);
        assert!(b.bottom() < c.y);
        assert_eq!(c.y, d.y);
        assert_no_overlap(&scene);
        // b sits over its two children.
        assert!((b.center().x - (c.center().x + d.center().x) / 2.).abs() < 0.5);
    }

    #[test]
    fn left_right_and_reversed_directions() {
        let (chart, scene) = layout("flowchart LR\na --> b --> c");
        let (a, b, c) = (rect(&chart, &scene, "a"), rect(&chart, &scene, "b"), rect(&chart, &scene, "c"));
        assert!(a.right() < b.x && b.right() < c.x);
        assert_eq!(a.center().y, c.center().y);

        let (chart, scene) = layout("flowchart RL\na --> b --> c");
        assert!(rect(&chart, &scene, "a").x > rect(&chart, &scene, "b").right());
        let (chart, scene) = layout("flowchart BT\na --> b");
        assert!(rect(&chart, &scene, "a").y > rect(&chart, &scene, "b").bottom());
    }

    #[test]
    fn fan_out_spreads_a_rank() {
        let (chart, scene) = layout("flowchart TD\nroot --> a & b & c\na & b & c --> sink");
        let root = rect(&chart, &scene, "root");
        let kids: Vec<Rect> = ["a", "b", "c"].iter().map(|id| rect(&chart, &scene, id)).collect();
        assert!(kids.iter().all(|k| k.y == kids[0].y && k.y > root.bottom()));
        assert!(kids[0].right() <= kids[1].x && kids[1].right() <= kids[2].x);
        assert!(rect(&chart, &scene, "sink").y > kids[0].bottom());
        assert_no_overlap(&scene);
        assert_eq!(scene.wires.len(), 6);
    }

    #[test]
    fn long_edges_and_cycles() {
        let (chart, scene) = layout("flowchart TD\na --> b --> c --> d\na --> d\nd --> a\nc --> c");
        assert_no_overlap(&scene);
        let (a, d) = (rect(&chart, &scene, "a"), rect(&chart, &scene, "d"));
        assert!(a.bottom() < d.y);
        // The long edge bends through dummies: more than one segment.
        assert!(scene.wires[3].segments.len() > 1);
        // The back edge d --> a ends in a chevron pointing up into a.
        assert!(matches!(scene.wires[4].caps[..], [Cap::Arrow { dir, .. }] if dir == pt(0., -1.)));
        assert!(scene.width > 0. && scene.height > 0.);
    }

    #[test]
    fn longer_links_span_more_ranks() {
        let (chart, scene) = layout("flowchart TD\na --> b\na ----> c");
        assert!(rect(&chart, &scene, "c").y > rect(&chart, &scene, "b").bottom());
    }

    #[test]
    fn subgraphs_contain_their_nodes() {
        let (chart, scene) = layout(
            "flowchart LR\nin --> a\nsubgraph core [Core]\n  direction TB\n  a --> b\n  subgraph deep\n    c\n  end\n  b --> c\nend\nb --> out\ncore --> out",
        );
        assert_no_overlap(&scene);
        let clusters: Vec<Rect> = scene.frames.iter().filter(|f| f.kind == FrameKind::Cluster).map(|f| f.rect).collect();
        assert_eq!(clusters.len(), 2);
        for id in ["a", "b", "c"] {
            assert!(clusters[0].contains(&rect(&chart, &scene, id)), "{id} in core");
        }
        assert!(clusters[1].contains(&rect(&chart, &scene, "c")));
        for id in ["in", "out"] {
            assert!(!clusters[0].overlaps(&rect(&chart, &scene, id)), "{id} outside core");
        }
        // Inside, the subgraph flows top down.
        assert!(rect(&chart, &scene, "a").bottom() < rect(&chart, &scene, "b").y);
        assert!(scene.texts.iter().any(|t| t.role == TextRole::ClusterTitle && t.text.as_ref() == "Core"));
    }

    #[test]
    fn every_shape_lays_out() {
        let (_, scene) = layout(
            "flowchart TD\na[rect] --> b(round) --> c([stadium]) --> d[[sub]] --> e[(db)] --> f((circle)) --> g{decide} --> h{{hex}} --> i>flag] --> j(((dbl))) --> k[/p/] --> l[\\t/]",
        );
        assert_eq!(scene.nodes.len(), 12);
        assert_no_overlap(&scene);
        let diamond = scene.nodes[6].rect;
        assert!(diamond.w > diamond.h);
        let circle = scene.nodes[5].rect;
        assert_eq!(circle.w, circle.h);
    }

    #[test]
    fn sequence_layout() {
        let Body::Sequence(seq) = parse(
            "sequenceDiagram\nparticipant K as keystroke\nparticipant B as Buffer\nK->>+B: edit with a fairly long label\nB-->>-K: ok\nB->>B: recompute\nNote over K,B: frame\nloop each frame\nB-xK: paint\nend",
        )
        .unwrap()
        .body
        else {
            panic!()
        };
        let scene = sequence(&seq, &Fixed);
        assert_eq!(scene.nodes.len(), 2);
        let (k, b) = (scene.nodes[0].rect, scene.nodes[1].rect);
        assert!(!k.overlaps(&b));
        // The long label fits between the lifelines.
        let label = scene.texts.iter().find(|t| t.text.as_ref() == "edit with a fairly long label").unwrap();
        assert!(label.rect.x >= k.center().x && label.rect.right() <= b.center().x);
        let messages: Vec<&Wire> = scene.wires.iter().filter(|w| w.kind == WireKind::Message).collect();
        assert_eq!(messages.len(), 4);
        // Rows go down the page.
        let ys: Vec<f32> = messages.iter().map(|w| w.start.y).collect();
        assert!(ys.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(scene.wires.iter().filter(|w| w.kind == WireKind::Lifeline).count(), 2);
        assert!(scene.frames.iter().any(|f| f.kind == FrameKind::Activation));
        assert!(scene.frames.iter().any(|f| f.kind == FrameKind::Block));
        assert!(scene.frames.iter().any(|f| f.kind == FrameKind::Note));
    }

    #[test]
    fn place_keeps_order_and_gaps() {
        let out = place(&[5., 5., 5.], &[1., 1., 1.], &[10., 10.]);
        assert_eq!(out, vec![-5., 5., 15.]);
        let out = place(&[0., 100.], &[1., 1.], &[10.]);
        assert_eq!(out, vec![0., 100.]);
    }
}
