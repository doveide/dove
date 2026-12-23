//! A flow drawn small (the Flows page's cards, the templates, Add a flow's
//! preview): each node a 30-tall box with its kind's colour on a header
//! strip, its name and the model or tool under it; the wires between them.
//! Nodes keep their order on the canvas, packed into columns and rows so
//! any flow fits the box. "At once" and "Wait for all" aren't drawn: their
//! wires go straight through, and the node after a wait says "waits".

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use dove_flow::{
    Flow,
    diff::{Mark, node_title},
    model::{Node, NodeId, NodeKind, Wire, WireKind},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::data::{Hue, Models};
use crate::theme::{Tokens, tokens, with_alpha};

/// A node box's height, and its narrowest (the design's usual box) and widest.
const NODE_H: f32 = 30.;
const MIN_W: f32 = 66.;
const MAX_W: f32 = 90.;
/// Space kept around the drawing.
const PAD: f32 = 8.;
/// World units apart that still count as one column or row.
const SAME: f32 = 60.;

/// One node as drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub id: NodeId,
    /// Top-left in the box.
    pub at: [f32; 2],
    pub width: f32,
    pub title: String,
    pub sub: String,
    pub hue: Hue,
    pub copies: u16,
    /// Its model can't run here: the box is ringed red, its model red.
    pub blocked: bool,
    pub mark: Option<Mark>,
    /// A "Wait for all" before it (not drawn): its head says "waits".
    pub waits: bool,
}

/// A line between two placed nodes.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub from: [f32; 2],
    pub to: [f32; 2],
    pub style: LineStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineStyle {
    Solid,
    /// Can ask, hands work to.
    Dashed,
    /// Can ask between two nodes side by side: dashed, sagging under them
    /// from bottom to bottom.
    Under,
    /// Runs again: a loop back, from bottom to bottom under the nodes.
    Back,
    /// Runs again where something sits under the two nodes (another node,
    /// a "can ask" sagging under them): from top to top over them.
    Over,
    /// The work going on to a row below that starts further left: out of
    /// one's right side, down between the rows, into the other's left. A
    /// check's yes is drawn green.
    Wrap {
        yes: bool,
    },
}

/// How far a node with copies draws its stack above its box.
const LIFT: f32 = 6.;

fn lift(copies: u16) -> f32 {
    if copies > 1 { LIFT } else { 0. }
}

/// A node's box width for its title (about 5.6 px a letter at 9 px
/// semibold, `extra` for its tags) and what's under it (4.8 at 8.5 px).
fn width_for(title: &str, sub: &str, extra: f32) -> f32 {
    (title.chars().count() as f32 * 5.6 + 12. + extra).max(sub.chars().count() as f32 * 4.8 + 12.).clamp(MIN_W, MAX_W)
}

/// How far an [`LineStyle::Under`] line sags, and a [`LineStyle::Back`]
/// line runs, below the lower of its nodes.
const SAG: f32 = 9.;

/// Positions packed into indices: values within [`SAME`] of the previous
/// share one.
fn ranks(values: &[f32]) -> Vec<usize> {
    let mut sorted: Vec<f32> = values.to_vec();
    sorted.sort_by(f32::total_cmp);
    let mut steps: Vec<f32> = Vec::new();
    for value in sorted {
        if steps.last().is_none_or(|last| value - last > SAME) {
            steps.push(value);
        }
    }
    values.iter().map(|value| steps.iter().rposition(|step| *value >= *step).unwrap_or(0)).collect()
}

/// The hue of a node's header.
pub fn hue(node: &Node) -> Hue {
    use dove_flow::model::NodeColor;
    if let Some(color) = node.color {
        return match color {
            NodeColor::Teal => Hue::Teal,
            NodeColor::Indigo => Hue::Indigo,
            NodeColor::Pink => Hue::Pink,
            NodeColor::Orange => Hue::Orange,
            NodeColor::Blue => Hue::Blue,
            NodeColor::Grey => Hue::Grey,
            NodeColor::Green => Hue::Green,
            NodeColor::Yellow => Hue::Yellow,
        };
    }
    match &node.kind {
        kind if kind.is_trigger() => Hue::Green,
        NodeKind::ReportToYou(_) | NodeKind::AskMeFirst { .. } => Hue::Yellow,
        NodeKind::Branch { .. } | NodeKind::WaitForAll { .. } | NodeKind::LoopUntil { .. } | NodeKind::Parallel { .. } => Hue::Orange,
        NodeKind::TeamLead(_) => Hue::Blue,
        NodeKind::Agent(agent) => match agent.role.trim().to_lowercase().as_str() {
            "worker" | "coder" | "fixer" | "porter" | "writer" => Hue::Pink,
            "reviewer" | "reader" | "analyst" => Hue::Teal,
            "tester" | "runner" | "planner" | "reverser" => Hue::Indigo,
            "lead" => Hue::Blue,
            role => [Hue::Teal, Hue::Indigo, Hue::Blue, Hue::Pink][role.bytes().map(usize::from).sum::<usize>() % 4],
        },
        NodeKind::Swarm { .. } => Hue::Blue,
        _ => Hue::Grey,
    }
}

/// What a node shows under its name: its model, a tool's program, "you".
fn sub(node: &Node, models: &Models) -> String {
    match &node.kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => models.name(&agent.model),
        NodeKind::Branch { condition: dove_flow::Condition::Judge { model, .. } } => {
            if model.is_empty() {
                String::new()
            } else {
                models.name(model)
            }
        }
        NodeKind::RunCommand { command, .. } => command.split_whitespace().next().unwrap_or_default().to_owned(),
        NodeKind::RunTests { .. } | NodeKind::Build { .. } => "cargo".into(),
        NodeKind::Commit { .. } => "git".into(),
        NodeKind::OpenPullRequest { .. } => "GitHub".into(),
        NodeKind::McpTool { server, .. } => dove_agent::mcp::server_title(server),
        NodeKind::AskMeFirst { .. } => "you".into(),
        _ => String::new(),
    }
}

/// Helpers: agents joined only by dashed wires (can ask, hands work to) to
/// one other node, their hub, a lead handing parts to roles. They are drawn
/// side by side in a row under it, as the design draws a team.
fn helpers(flow: &Flow) -> Vec<Option<usize>> {
    let nodes = &flow.graph.nodes;
    let index: BTreeMap<&NodeId, usize> = nodes.iter().enumerate().map(|(ix, node)| (&node.id, ix)).collect();
    let dashed = |kind: WireKind| matches!(kind, WireKind::CanTalk | WireKind::HandsWorkTo);
    let candidate: Vec<bool> = nodes
        .iter()
        .map(|node| {
            let mut touching = flow.graph.wires.iter().filter(|wire| wire.from.node == node.id || wire.to.node == node.id).peekable();
            matches!(node.kind, NodeKind::Agent(_)) && touching.peek().is_some() && touching.all(|wire| dashed(wire.kind))
        })
        .collect();
    nodes
        .iter()
        .enumerate()
        .map(|(ix, node)| {
            if !candidate[ix] {
                return None;
            }
            let mut hubs = flow.graph.wires.iter().filter_map(|wire| {
                let other = if wire.from.node == node.id {
                    &wire.to.node
                } else if wire.to.node == node.id {
                    &wire.from.node
                } else {
                    return None;
                };
                index.get(other).copied().filter(|&other| !candidate[other])
            });
            let hub = hubs.next().filter(|&hub| matches!(nodes[hub].kind, NodeKind::TeamLead(_)))?;
            hubs.all(|other| other == hub).then_some(hub)
        })
        .collect()
}

/// Space between the graph and its helpers' row, and between two helpers.
const HELPER_GAP: f32 = 10.;
const HELPER_SPACE: f32 = 6.;
/// The least space between two columns' boxes.
const COLUMN_GAP: f32 = 8.;

/// What a thumbnail draws of `flow`: "At once" and "Wait for all" left
/// out, their wires joined straight through (with the nodes after a wait),
/// and without `report`, Report to you left out too (the templates).
fn drawn(flow: &Flow, report: bool) -> (Cow<'_, Flow>, BTreeSet<NodeId>) {
    let skip = |node: &Node| {
        matches!(node.kind, NodeKind::Parallel { .. } | NodeKind::WaitForAll { .. })
            || (!report && matches!(node.kind, NodeKind::ReportToYou(_)))
    };
    if !flow.graph.nodes.iter().any(skip) {
        return (Cow::Borrowed(flow), BTreeSet::new());
    }
    let mut out = flow.clone();
    let mut waits = BTreeSet::new();
    while let Some(ix) = out.graph.nodes.iter().position(skip) {
        let gone = out.graph.nodes.remove(ix);
        let (touching, kept): (Vec<Wire>, Vec<Wire>) =
            out.graph.wires.drain(..).partition(|wire| wire.from.node == gone.id || wire.to.node == gone.id);
        out.graph.wires = kept;
        if matches!(gone.kind, NodeKind::ReportToYou(_)) {
            continue;
        }
        let wait = matches!(gone.kind, NodeKind::WaitForAll { .. });
        for into in touching.iter().filter(|wire| wire.to.node == gone.id && wire.from.node != gone.id) {
            for from in
                touching.iter().filter(|wire| wire.from.node == gone.id && wire.to.node != gone.id && wire.to.node != into.from.node)
            {
                if wait {
                    waits.insert(from.to.node.clone());
                }
                // Drawn as one solid line: the work goes on to it.
                out.graph.wires.push(Wire { from: into.from.clone(), kind: WireKind::RunsNext, retry: None, ask: None, ..from.clone() });
            }
        }
    }
    (Cow::Owned(out), waits)
}

/// A node's name in a thumbnail ("Report" for Report to you, "Open PR").
fn title(node: &Node) -> String {
    match node.kind {
        NodeKind::ReportToYou(_) if node.name.trim().is_empty() => "Report".into(),
        NodeKind::OpenPullRequest { .. } if node.name.trim().is_empty() => "Open PR".into(),
        _ => node_title(node),
    }
}

/// `flow` laid out in a `w`×`h` box; `report`: Report to you drawn.
pub fn layout(flow: &Flow, w: f32, h: f32, models: &Models, marks: &BTreeMap<NodeId, Mark>, report: bool) -> (Vec<Placed>, Vec<Line>) {
    let (drawn, waits) = drawn(flow, report);
    let flow = &*drawn;
    let nodes = &flow.graph.nodes;
    if nodes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let helper_of = helpers(flow);
    let has_helpers = helper_of.iter().any(Option::is_some);
    // The graph without its helpers, packed into columns and rows above their row.
    let main: Vec<usize> = (0..nodes.len()).filter(|&ix| helper_of[ix].is_none()).collect();
    let main_cols = ranks(&main.iter().map(|&ix| nodes[ix].at[0]).collect::<Vec<_>>());
    let main_rows = ranks(&main.iter().map(|&ix| nodes[ix].at[1]).collect::<Vec<_>>());
    let (mut cols, mut rows) = (vec![0; nodes.len()], vec![0; nodes.len()]);
    for (k, &ix) in main.iter().enumerate() {
        (cols[ix], rows[ix]) = (main_cols[k], main_rows[k]);
    }
    let (ncols, nrows) = (main_cols.iter().max().map_or(1, |max| max + 1), main_rows.iter().max().map_or(1, |max| max + 1));
    // Columns never overlap: a box is at most as wide as its column leaves room for.
    let fit = if ncols > 1 { ((w - 2. * PAD - COLUMN_GAP * (ncols - 1) as f32) / ncols as f32).max(30.) } else { w - 2. * PAD };
    let mut widths: Vec<f32> = nodes
        .iter()
        .map(|node| {
            let copies = super::data::copies(flow, node);
            let tag = (if copies > 1 { 14. } else { 0. }) + (if waits.contains(&node.id) { 26. } else { 0. });
            width_for(&title(node), &sub(node, models), tag).min(fit)
        })
        .collect();
    let widest = main.iter().map(|&ix| widths[ix]).fold(MIN_W.min(fit), f32::max);
    let graph_h = if has_helpers { h - NODE_H - HELPER_GAP } else { h };
    // Rows may overlap where columns keep their boxes apart: only two
    // boxes of one column need a box's height (and the lower one's stack)
    // between them.
    let lifts: Vec<f32> = nodes.iter().map(|node| lift(super::data::copies(flow, node))).collect();
    let right_lift = main.iter().filter(|&&ix| cols[ix] + 1 == ncols).map(|&ix| lifts[ix]).fold(0., f32::max);
    let column_w = if ncols > 1 { (w - 2. * PAD - widest - right_lift).max(0.) / (ncols - 1) as f32 } else { 0. };
    let mut least_row = 0f32;
    for (k, &a) in main.iter().enumerate() {
        for &b in &main[k + 1..] {
            if cols[a] == cols[b] && rows[a] != rows[b] {
                let lower = if rows[a] > rows[b] { a } else { b };
                least_row = least_row.max((NODE_H + 2. + lifts[lower]) / rows[a].abs_diff(rows[b]) as f32);
            }
        }
    }
    // The top row's stacks stay inside the box.
    let top = main.iter().filter(|&&ix| rows[ix] == 0).map(|&ix| lifts[ix]).fold(0., f32::max);
    let row_h = if nrows > 1 { ((graph_h - PAD - NODE_H - top) / (nrows - 1) as f32).clamp(least_row, NODE_H * 2.) } else { 0. };
    let used_w = column_w * (ncols - 1) as f32 + widest;
    let used_h = top + row_h * (nrows - 1) as f32 + NODE_H + if has_helpers { HELPER_GAP + NODE_H } else { 0. };
    let (x0, y0) = (((w - used_w - right_lift) / 2.).max(PAD), ((h - used_h) / 2.).max(PAD / 2.) + top);
    let mut at: Vec<[f32; 2]> = (0..nodes.len()).map(|ix| [x0 + cols[ix] as f32 * column_w, y0 + rows[ix] as f32 * row_h]).collect();
    // Each hub's helpers, side by side under its centre, kept inside the box.
    let helper_y = y0 + row_h * (nrows - 1) as f32 + NODE_H + HELPER_GAP;
    for &hub in main.iter() {
        let mine: Vec<usize> = (0..nodes.len()).filter(|&ix| helper_of[ix] == Some(hub)).collect();
        if mine.is_empty() {
            continue;
        }
        // A helper with copies draws its stack up to `LIFT` px past its right edge.
        let stack_right = mine.last().map_or(0., |&ix| lifts[ix]);
        let max_total = (w - 2. * PAD - stack_right).max(30.);
        let raw_total = mine.iter().map(|&ix| widths[ix]).sum::<f32>() + HELPER_SPACE * (mine.len() - 1) as f32;
        if raw_total > max_total {
            let avail = (max_total - HELPER_SPACE * (mine.len() - 1) as f32).max(30.);
            let sum: f32 = mine.iter().map(|&ix| widths[ix]).sum();
            if sum > 0. {
                let scale = avail / sum;
                for &ix in &mine {
                    widths[ix] *= scale;
                }
            }
        }
        let total = mine.iter().map(|&ix| widths[ix]).sum::<f32>() + HELPER_SPACE * (mine.len() - 1) as f32;
        let mut x = (at[hub][0] + widths[hub] / 2. - total / 2.).clamp(PAD, (w - PAD - stack_right - total).max(PAD));
        for ix in mine {
            at[ix] = [x, helper_y];
            x += widths[ix] + HELPER_SPACE;
        }
    }
    let placed: Vec<Placed> = nodes
        .iter()
        .enumerate()
        .map(|(ix, node)| {
            let agent = node.kind.agent();
            Placed {
                id: node.id.clone(),
                at: at[ix],
                width: widths[ix],
                title: title(node),
                sub: sub(node, models),
                hue: hue(node),
                copies: super::data::copies(flow, node),
                blocked: agent.is_some_and(|agent| !models.runs(&agent.model)) && !models.connected.is_empty(),
                mark: marks.get(&node.id).copied(),
                waits: waits.contains(&node.id),
            }
        })
        .collect();
    let index: BTreeMap<&NodeId, usize> = nodes.iter().enumerate().map(|(ix, node)| (&node.id, ix)).collect();
    let mut lines: Vec<Line> = Vec::new();
    // Each loop back's two nodes, to route it over them if it's blocked under.
    let mut loops: Vec<(usize, usize, usize)> = Vec::new();
    for wire in &flow.graph.wires {
        let (Some(&from), Some(&to)) = (index.get(&wire.from.node), index.get(&wire.to.node)) else { continue };
        // A trigger handing over the task goes the way its "then" draws; a
        // result into a node something runs goes the way the work does.
        let ordered = |node: &NodeId| flow.graph.wires.iter().any(|other| other.kind == WireKind::RunsNext && other.to.node == *node);
        if from == to
            || (wire.kind == WireKind::HandsWorkTo && nodes[from].kind.is_trigger())
            || (wire.kind == WireKind::Results && ordered(&wire.to.node))
        {
            continue;
        }
        let (a, b) = (&placed[from], &placed[to]);
        let style = match wire.kind {
            WireKind::CanTalk | WireKind::HandsWorkTo => LineStyle::Dashed,
            _ if wire.retry.is_none() && b.at[0] < a.at[0] && b.at[1] - lifts[to] > a.at[1] + NODE_H => {
                LineStyle::Wrap { yes: matches!(wire.from.port.as_str(), "yes" | "approved" | "passed") }
            }
            _ if wire.retry.is_some() || b.at[0] < a.at[0] => LineStyle::Back,
            _ => LineStyle::Solid,
        };
        let mid = |p: &Placed| p.at[1] + NODE_H / 2.;
        let bottom = |p: &Placed| [p.at[0] + p.width / 2., p.at[1] + NODE_H];
        let helper = helper_of[from].is_some() || helper_of[to].is_some();
        let line = if matches!(style, LineStyle::Wrap { .. }) {
            Line { from: [a.at[0] + a.width, mid(a)], to: [b.at[0], mid(b)], style }
        } else if !helper && style == LineStyle::Back {
            Line { from: bottom(a), to: bottom(b), style }
        } else if !helper && style == LineStyle::Dashed && (a.at[1] - b.at[1]).abs() < 1. {
            Line { from: bottom(a), to: bottom(b), style: LineStyle::Under }
        } else if helper {
            // A hub and a helper under it (or two helpers): bottom to top, or side to side.
            let (upper, lower) = if a.at[1] <= b.at[1] { (a, b) } else { (b, a) };
            if (upper.at[1] - lower.at[1]).abs() < 1. {
                let (left, right) = if a.at[0] < b.at[0] { (a, b) } else { (b, a) };
                Line { from: [left.at[0] + left.width, mid(left)], to: [right.at[0], mid(right)], style }
            } else {
                Line {
                    from: [upper.at[0] + upper.width / 2., upper.at[1] + NODE_H],
                    to: [lower.at[0] + lower.width / 2., lower.at[1]],
                    style,
                }
            }
        } else if b.at[0] > a.at[0] + 1. {
            Line { from: [a.at[0] + a.width, mid(a)], to: [b.at[0], mid(b)], style }
        } else if b.at[0] + 1. < a.at[0] {
            Line { from: [a.at[0], mid(a)], to: [b.at[0] + b.width, mid(b)], style }
        } else {
            // One column: bottom to top.
            let (upper, lower) = if a.at[1] < b.at[1] { (a, b) } else { (b, a) };
            Line { from: [upper.at[0] + upper.width / 2., upper.at[1] + NODE_H], to: [lower.at[0] + lower.width / 2., lower.at[1]], style }
        };
        if !lines.iter().any(|known| known.from == line.from && known.to == line.to) {
            if line.style == LineStyle::Back {
                loops.push((lines.len(), from, to));
            }
            lines.push(line);
        }
    }
    // A loop back goes over the top where a node or a "can ask" sits under
    // its two nodes, if there's room above them.
    for (k, from, to) in loops {
        let (a, b) = (&placed[from], &placed[to]);
        let line = &lines[k];
        let (left, right) = (line.from[0].min(line.to[0]), line.from[0].max(line.to[0]));
        let (upper, low) = (line.from[1].min(line.to[1]), line.from[1].max(line.to[1]) + SAG + 1.);
        let node_under = placed.iter().enumerate().any(|(ix, p)| {
            ix != from && ix != to && p.at[0] < right && p.at[0] + p.width > left && p.at[1] - lifts[ix] < low && p.at[1] + NODE_H > upper
        });
        let ask_under = lines.iter().any(|other| {
            other.style == LineStyle::Under && other.from[0].min(other.to[0]) < right && other.from[0].max(other.to[0]) > left
        });
        let top_of = |p: &Placed, ix: usize| [p.at[0] + p.width / 2., p.at[1] - lifts[ix]];
        let (from_top, to_top) = (top_of(a, from), top_of(b, to));
        if (node_under || ask_under) && from_top[1].min(to_top[1]) >= OVER_RISE + 2. {
            lines[k] = Line { from: from_top, to: to_top, style: LineStyle::Over };
        }
    }
    (placed, lines)
}

/// How far a [`LineStyle::Over`] line runs above the higher of its nodes.
const OVER_RISE: f32 = 4.;

/// The thumbnail: a dark box with the flow drawn in it, `w`×`h`.
pub fn thumbnail(flow: &Flow, w: f32, h: f32, models: &Models, marks: &BTreeMap<NodeId, Mark>, report: bool, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let (placed, lines) = layout(flow, w, h, models, marks, report);
    let lines = Arc::new(lines);
    let (solid, back, yes) = (t.code_text, t.red, t.green);
    let wires = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let at = |p: [f32; 2]| point(bounds.origin.x + px(p[0]), bounds.origin.y + px(p[1]));
            for line in lines.iter() {
                let color = match line.style {
                    LineStyle::Back | LineStyle::Over => back,
                    LineStyle::Wrap { yes: true } => yes,
                    _ => solid,
                };
                if matches!(line.style, LineStyle::Dashed | LineStyle::Under) {
                    // Dashes along the line: straight, or sagging under its nodes.
                    let points: Vec<[f32; 2]> = if line.style == LineStyle::Under {
                        let low = line.from[1].max(line.to[1]) + SAG * 4. / 3.;
                        (0..=16)
                            .map(|k| {
                                let s = k as f32 / 16.;
                                let x = line.from[0] + (line.to[0] - line.from[0]) * s;
                                let base = line.from[1] + (line.to[1] - line.from[1]) * s;
                                [x, base + (low - base) * 4. * s * (1. - s) * 0.75]
                            })
                            .collect()
                    } else {
                        vec![line.from, line.to]
                    };
                    let mut carry = 0.;
                    for pair in points.windows(2) {
                        let (dx, dy) = (pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]);
                        let length = (dx * dx + dy * dy).sqrt();
                        let mut s = carry;
                        while s < length {
                            let e = (s + 3.).min(length);
                            let mut path = PathBuilder::stroke(px(1.));
                            path.move_to(at([pair[0][0] + dx * s / length, pair[0][1] + dy * s / length]));
                            path.line_to(at([pair[0][0] + dx * e / length, pair[0][1] + dy * e / length]));
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color);
                            }
                            s += 6.;
                        }
                        carry = s - length;
                    }
                    continue;
                }
                let mut path = PathBuilder::stroke(px(1.5));
                path.move_to(at(line.from));
                if matches!(line.style, LineStyle::Back | LineStyle::Over) {
                    // Down from one's bottom, along under both, up into the
                    // other's; or up from one's top, along over both, down.
                    let level = if line.style == LineStyle::Back {
                        line.from[1].max(line.to[1]) + SAG
                    } else {
                        line.from[1].min(line.to[1]) - OVER_RISE
                    };
                    path.line_to(at([line.from[0], level]));
                    path.line_to(at([line.to[0], level]));
                    path.line_to(at(line.to));
                } else if let LineStyle::Wrap { .. } = line.style {
                    // Out to the right, down between the rows, along, and into its left side.
                    let between = (line.from[1] + line.to[1]) / 2.;
                    path.line_to(at([line.from[0] + SAG / 1.5, line.from[1]]));
                    path.line_to(at([line.from[0] + SAG / 1.5, between]));
                    path.line_to(at([line.to[0] - SAG / 1.5, between]));
                    path.line_to(at([line.to[0] - SAG / 1.5, line.to[1]]));
                    path.line_to(at(line.to));
                } else {
                    let bend = ((line.to[0] - line.from[0]) / 2.).max(4.);
                    path.cubic_bezier_to(at(line.to), at([line.from[0] + bend, line.from[1]]), at([line.to[0] - bend, line.to[1]]));
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            }
        },
    )
    .absolute()
    .size_full();
    div()
        .relative()
        .flex_none()
        .w(px(w))
        .max_w_full()
        .h(px(h))
        .rounded(px(8.))
        .bg(t.shade(0x38))
        .border_1()
        .border_color(t.border_subtle)
        .overflow_hidden()
        .child(wires)
        .children(placed.iter().map(|node| node_box(node, &t)))
        .into_any_element()
}

fn node_box(node: &Placed, t: &Tokens) -> AnyElement {
    let (border, width) = match (node.mark, node.blocked) {
        (Some(Mark::Added), _) => (t.green, 1.5),
        (Some(Mark::Changed), _) => (t.yellow, 1.5),
        (Some(Mark::Removed), _) | (None, true) => (t.red, 1.5),
        (None, false) => (t.border_default, 1.),
    };
    let stack = |offset: f32, alpha: u8| {
        div()
            .absolute()
            .left(px(node.at[0] + offset))
            .top(px(node.at[1] - offset))
            .w(px(node.width))
            .h(px(NODE_H))
            .rounded(px(5.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.surface_step(f32::from(alpha) / 255.0))
    };
    let mut out = div().absolute().left_0().top_0().size_full();
    if node.copies > 1 {
        out = out.child(stack(6., 0x14)).child(stack(3., 0x1a));
    }
    out.child(
        div()
            .absolute()
            .left(px(node.at[0]))
            .top(px(node.at[1]))
            .w(px(node.width))
            .h(px(NODE_H))
            .rounded(px(5.))
            .bg(t.raised_bg)
            .border(px(width))
            .border_color(border)
            .when(node.mark == Some(Mark::Removed), |this| this.opacity(0.6))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(14.))
                    .px(px(5.))
                    .bg(with_alpha(node.hue.color(t), 0x4d))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(9.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.text)
                            .child(node.title.clone()),
                    )
                    .when(node.waits, |this| {
                        this.child(div().flex_none().ml(px(3.)).text_size(px(8.5)).text_color(t.text_secondary).child("waits"))
                    })
                    .when(node.copies > 1, |this| {
                        this.child(
                            div().flex_none().ml(px(3.)).text_size(px(8.5)).text_color(t.text_secondary).child(format!("×{}", node.copies)),
                        )
                    }),
            )
            .child(div().flex().items_center().h(px(16.)).px(px(5.)).child(
                div().truncate().text_size(px(8.5)).text_color(if node.blocked { t.red } else { t.text_muted }).child(node.sub.clone()),
            )),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    /// Nodes keep their order, columns and rows packed to fit the box; a
    /// loop back is drawn as one.
    #[test]
    fn a_flow_fits_its_box_in_order() {
        let flow = dove_flow::gallery::gallery("fix-failing-tests").unwrap();
        let (placed, lines) = layout(&flow, 418., 108., &Models::default(), &BTreeMap::new(), true);
        assert_eq!(placed.len(), 5);
        let xs: Vec<f32> = placed.iter().map(|node| node.at[0]).collect();
        assert!(xs.windows(2).all(|pair| pair[0] < pair[1]), "{xs:?}");
        assert!(placed.iter().all(|node| node.at[0] >= 0. && node.at[0] + node.width <= 418. && node.at[1] + NODE_H <= 108.));
        assert_eq!(placed[1].title, "Tester");
        assert!(lines.iter().any(|line| line.style == LineStyle::Back));
    }

    #[test]
    fn close_positions_share_a_column() {
        assert_eq!(ranks(&[0., 30., 200., 500., 520.]), [0, 0, 1, 2, 2]);
    }

    /// The Default team: the lead's roles sit in a row under it, inside the box.
    #[test]
    fn a_leads_roles_sit_in_a_row_under_it() {
        let flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
        for width in [418., 320., 260.] {
            let (placed, _) = layout(&flow, width, 108., &Models::default(), &BTreeMap::new(), true);
            let lead = placed.iter().find(|node| node.title == "Lead").unwrap();
            let roles: Vec<&Placed> = placed.iter().filter(|node| node.at[1] > lead.at[1] + NODE_H).collect();
            assert!(roles.len() >= 2, "width={width}: {placed:?}");
            assert!(roles.windows(2).all(|pair| pair[0].at[1] == pair[1].at[1]));
            assert!(
                placed.iter().all(|node| node.at[0] >= 0.
                    && node.at[0] + node.width + lift(node.copies) <= width + 0.5
                    && node.at[1] + NODE_H <= 108.),
                "width={width}: {placed:?}"
            );
        }
    }

    /// Helpers with copy stacks (like Flock's ×32 roles) stay inside narrow boxes.
    #[test]
    fn stacked_helpers_fit_inside_narrow_thumbnails() {
        let mut flow = dove_flow::default_flow(&dove_flow::default::bundled(), false);
        for node in &mut flow.graph.nodes {
            if let NodeKind::Agent(agent) = &mut node.kind {
                agent.limits.copies = 32;
            }
        }
        for width in [418., 310., 250.] {
            let (placed, _) = layout(&flow, width, 108., &Models::default(), &BTreeMap::new(), true);
            assert!(
                placed.iter().all(|node| node.at[0] >= PAD - 0.5 && node.at[0] + node.width + lift(node.copies) <= width - PAD + 0.5),
                "width={width}: {placed:?}"
            );
        }
    }

    /// "At once" and "Wait for all" aren't drawn: the answers hang off the
    /// trigger and lead into the judge, which waits; the templates leave out
    /// Report to you, the cards call it Report.
    #[test]
    fn fan_out_and_in_are_drawn_straight_through() {
        let flow = dove_flow::gallery::gallery("second-opinion").unwrap();
        let titles = |report| {
            layout(&flow, 418., 108., &Models::default(), &BTreeMap::new(), report)
                .0
                .into_iter()
                .map(|node| (node.title, node.waits))
                .collect::<Vec<_>>()
        };
        let template = titles(false);
        assert_eq!(template.iter().map(|(title, _)| title.as_str()).collect::<Vec<_>>(), ["On task", "Answer A", "Answer B", "Judge"]);
        assert_eq!(template.iter().filter(|(_, waits)| *waits).map(|(title, _)| title.as_str()).collect::<Vec<_>>(), ["Judge"]);
        assert_eq!(titles(true).last().map(|(title, _)| title.as_str()), Some("Report"));
        let (placed, lines) = layout(&flow, 418., 108., &Models::default(), &BTreeMap::new(), false);
        let judge = placed.iter().find(|node| node.title == "Judge").unwrap();
        let into_judge = lines.iter().filter(|line| line.to == [judge.at[0], judge.at[1] + NODE_H / 2.]).count();
        assert_eq!(into_judge, 2, "{lines:?}");
        assert!(lines.iter().all(|line| line.style == LineStyle::Solid), "{lines:?}");
    }

    /// Answers A and B share a column two rows apart, so the rows close up
    /// past a box's height and the template's short box holds all three.
    #[test]
    fn rows_close_up_where_columns_keep_boxes_apart() {
        let flow = dove_flow::gallery::gallery("second-opinion").unwrap();
        let (placed, _) = layout(&flow, 330., 88., &Models::default(), &BTreeMap::new(), false);
        assert!(placed.iter().all(|node| node.at[1] >= 0. && node.at[1] + NODE_H <= 88.), "{placed:?}");
        let (a, b) =
            (placed.iter().find(|node| node.title == "Answer A").unwrap(), placed.iter().find(|node| node.title == "Answer B").unwrap());
        assert!(b.at[1] - a.at[1] >= NODE_H, "{placed:?}");
    }

    /// Reverse a function as the Flows page draws it: the send-back loop
    /// goes over the top (Analyst and Reverser's "can ask" sags under
    /// them), the approval wraps down to Coder on the row below, green, and
    /// Reverser's explanation into Coder isn't a line of its own.
    #[test]
    fn a_loop_goes_over_what_sags_under_and_the_next_row_wraps() {
        let flow = dove_flow::parse(
            r#"{"format":"dove-flow","version":1,"id":"reverse","name":"Reverse a function","graph":{"nodes":[
                {"id":"t","at":[0,80],"kind":"onPrompt"},
                {"id":"a","at":[220,60],"kind":"agent","role":"Analyst"},
                {"id":"r","at":[440,60],"kind":"agent","role":"Reverser"},
                {"id":"q","at":[660,60],"kind":"askMeFirst","question":"Right?"},
                {"id":"c","at":[220,380],"kind":"agent","role":"Coder"},
                {"id":"p","at":[660,380],"kind":"reportToYou","chat":true,"destinations":[],"when":"always"}],
              "wires":[
                {"id":"w1","kind":"runsNext","from":{"node":"t","port":"then"},"to":{"node":"a","port":"start"}},
                {"id":"w2","kind":"runsNext","from":{"node":"a","port":"then"},"to":{"node":"r","port":"start"}},
                {"id":"w3","kind":"canTalk","from":{"node":"r","port":"talk"},"to":{"node":"a","port":"talk"}},
                {"id":"w4","kind":"runsNext","from":{"node":"r","port":"then"},"to":{"node":"q","port":"ask"}},
                {"id":"w5","kind":"runsNext","from":{"node":"q","port":"changed"},"to":{"node":"a","port":"start"},"retry":2},
                {"id":"w6","kind":"runsNext","from":{"node":"q","port":"approved"},"to":{"node":"c","port":"start"}},
                {"id":"w7","kind":"runsNext","from":{"node":"c","port":"then"},"to":{"node":"p","port":"report"}},
                {"id":"w8","kind":"results","from":{"node":"r","port":"result"},"to":{"node":"c","port":"inputs"}}]}}"#,
        )
        .unwrap();
        let (placed, lines) = layout(&flow, 418., 108., &Models::default(), &BTreeMap::new(), true);
        let at = |title: &str| placed.iter().find(|node| node.title == title).unwrap().clone();
        let (analyst, coder) = (at("Analyst"), at("Coder"));
        let over = lines.iter().find(|line| line.style == LineStyle::Over).expect("the send-back goes over the top");
        assert!(over.from[1].min(over.to[1]) - OVER_RISE >= 0., "{over:?}");
        assert!(lines.iter().all(|line| line.style != LineStyle::Back), "{lines:?}");
        let wrap = lines.iter().find(|line| line.style == LineStyle::Wrap { yes: true }).expect("approved wraps down to Coder");
        assert_eq!(wrap.to, [coder.at[0], coder.at[1] + NODE_H / 2.]);
        assert_eq!(lines.iter().filter(|line| line.to == wrap.to).count(), 1, "{lines:?}");
        assert!(coder.at[1] > analyst.at[1] + NODE_H);
    }

    /// The engine flow: a lead's agents with copies stacked behind them keep
    /// their stacks apart and inside the box, and a node only a lead's
    /// helper hands work to keeps its own place.
    #[test]
    fn stacks_stay_apart_and_inside_the_box() {
        let flow = dove_flow::parse(include_str!("../../../../dove-flow/tests/fixtures/reverse-engineering.dove-flow")).unwrap();
        let (placed, _) = layout(&flow, 418., 108., &Models::default(), &BTreeMap::new(), true);
        assert!(placed.iter().any(|node| node.copies > 1), "{placed:?}");
        for node in &placed {
            assert!(node.at[1] - lift(node.copies) >= 0. && node.at[1] + NODE_H <= 108., "{node:?}");
        }
        for (k, a) in placed.iter().enumerate() {
            for b in &placed[k + 1..] {
                let side_by_side = a.at[0] + a.width + lift(a.copies) <= b.at[0] || b.at[0] + b.width + lift(b.copies) <= a.at[0];
                let (upper, lower) = if a.at[1] <= b.at[1] { (a, b) } else { (b, a) };
                assert!(side_by_side || upper.at[1] + NODE_H <= lower.at[1] - lift(lower.copies), "{a:?} {b:?}");
            }
        }
    }
}
