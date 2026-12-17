//! A flow drawn read-only, fitted in a box (the Versions tab's "what
//! changed", 156845): the grid, each node card as the canvas draws it
//! (`node_card::render`: head, pin labels, model, tools, footer) with its
//! pins, the wires as the canvas routes them with their loop limits, and what
//! changed marked: added outlined green, changed outlined yellow with a
//! "changed" pill in its head, removed faded in a dashed red outline saying
//! "Removed in this version"; a wire that differs in its mark's colour with a
//! pill ("added: can ask for more"). The rest of a flow that changed is faded.

use dove_flow::{
    Flow,
    diff::{self, FlowDiff, Mark},
    model::{NodeId, NodeKind, Wire},
    ports,
};
use gpui_kit::assets::IconName;
use gpui_kit::*;

use super::{
    canvas::{centred_at, pill},
    geometry::{self, Rect, Viewport},
    node_card::{self, CardView},
    paint::{self, PortShape, WireShape},
};
use crate::theme::{tokens, with_alpha};

/// `flow`'s top level fitted in `w`×`h`, `changes` marking what changed
/// (an empty diff draws the flow as it is).
pub fn preview(flow: &Flow, w: f32, h: f32, changes: &FlowDiff, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let cards = geometry::cards(flow, &flow.graph, false);
    let bounds = cards.iter().map(|(node, card)| geometry::node_rect(node, card)).reduce(|a, b| a.union(&b));
    let Some(world) = bounds else { return div().w(px(w)).h(px(h)).into_any_element() };
    let view = Viewport::fit(world.inflate(16.), [w, h]);
    let z = view.zoom;
    let fade = !changes.nodes.is_empty() || !changes.wires.is_empty();
    let mark_color = |mark: Mark| match mark {
        Mark::Added => t.green,
        Mark::Changed => t.yellow,
        Mark::Removed => t.red,
    };
    let anchor = |end: &dove_flow::model::PortRef, wire: &Wire| {
        cards.iter().find(|(node, _)| node.id == end.node).and_then(|(node, card)| card.anchor(node.at, &end.port, Some(wire)))
    };
    let rect_of = |id: &NodeId| cards.iter().find(|(node, _)| &node.id == id).map(|(node, card)| geometry::node_rect(node, card));
    let f = t.flow.clone();
    let rects: Vec<Rect> = cards.iter().map(|(node, card)| geometry::node_rect(node, card)).collect();
    let mut labels: Vec<AnyElement> = Vec::new();
    let mut wires: Vec<(WireShape, Hsla)> = Vec::new();
    for wire in &flow.graph.wires {
        let path = if geometry::is_talk(wire) {
            let (Some(a), Some(b)) = (rect_of(&wire.from.node), rect_of(&wire.to.node)) else { continue };
            if wire.from.node == wire.to.node {
                geometry::talk_self_path([a.x + a.w / 2., a.y])
            } else {
                let (Some((from_node, from_card)), Some((to_node, to_card))) =
                    (cards.iter().find(|(node, _)| node.id == wire.from.node), cards.iter().find(|(node, _)| node.id == wire.to.node))
                else {
                    continue;
                };
                let (Some((from_pos, from_top)), Some((to_pos, to_top))) =
                    (from_card.talk_anchor(from_node.at, b.center()), to_card.talk_anchor(to_node.at, a.center()))
                else {
                    continue;
                };
                geometry::talk_path(from_pos, to_pos, from_top, to_top)
            }
        } else {
            let (Some(from), Some(to)) = (anchor(&wire.from, wire), anchor(&wire.to, wire)) else { continue };
            if geometry::is_ask(wire) {
                geometry::ask_path(from, to, false)
            } else if !wire.via.is_empty() {
                geometry::through(from, &wire.via, to)
            } else {
                let (Some(a), Some(b)) = (rect_of(&wire.from.node), rect_of(&wire.to.node)) else { continue };
                geometry::route(from, to, a, b, wire.retry.is_some())
            }
        };
        let look = geometry::wire_look(&flow.graph, &flow.swarms, wire);
        let mark = changes.wire(wire);
        // A removed or added node's wires go with it, unlabelled.
        let label: Option<(Option<IconName>, String, Hsla)> = match mark {
            Some(mark)
                if [&wire.from.node, &wire.to.node]
                    .iter()
                    .all(|id| !matches!(changes.nodes.get(*id), Some(Mark::Added | Mark::Removed))) =>
            {
                let icon = if geometry::is_talk(wire) {
                    Some(IconName::MessageCircle)
                } else if geometry::is_ask(wire) {
                    Some(IconName::Reply)
                } else {
                    None
                };
                Some((icon, diff::wire_label(mark, wire), with_alpha(mark_color(mark), 0x80)))
            }
            Some(_) => None,
            None => wire.retry.map(|retry| {
                let kind = flow.graph.node(&wire.from.node).map_or(NodeKind::OnPrompt, |node| node.kind.clone());
                let port = ports::find(&kind, &flow.swarms, &wire.from.port).map_or_else(|| wire.from.port.to_string(), |port| port.label);
                (None, format!("{port} · at most {retry}×"), with_alpha(paint::look_color(look, &f), 0x80))
            }),
        };
        if let Some((icon, text, border)) = label {
            // About 6 px a letter at 11 px, the padding and the icon.
            let half = (text.chars().count() as f32 * 6. + 13. + if icon.is_some() { 17. } else { 0. }) / 2.;
            let at = view.to_screen(clear_spot(&path, &rects, z, half));
            labels.push(centred_at(at, pill(icon, text.into(), border, &t)).into_any_element());
        }
        wires.push((
            WireShape {
                path,
                look,
                ai: false,
                selected: false,
                problem: None,
                faded: (fade && mark.is_none()) || mark == Some(Mark::Removed),
                alarm: mark.is_some(),
                dots: Vec::new(),
            },
            mark.map_or(t.red, mark_color),
        ));
    }
    let mut root = div().relative().w(px(w)).h(px(h)).overflow_hidden().child(
        canvas(|_, _, _| {}, {
            let f = f.clone();
            move |bounds, (), window, _| {
                paint::paint_grid(bounds, &view, &f, window);
                for (wire, color) in &wires {
                    paint::paint_wire(wire, bounds.origin, &view, &f, *color, window);
                }
            }
        })
        .absolute()
        .size_full(),
    );
    let mut ports: Vec<PortShape> = Vec::new();
    let mut removed: Vec<Rect> = Vec::new();
    for (node, card) in &cards {
        let rect = geometry::node_rect(node, card);
        let [sx, sy] = view.to_screen([rect.x, rect.y]);
        let (cw, ch) = (rect.w * z, rect.h * z);
        let faded = fade && !changes.touches(&node.id);
        ports.extend(card.ports.iter().map(|slot| PortShape {
            at: [node.at[0] + slot.at[0], node.at[1] + slot.at[1]],
            pin: slot.pin,
            lit: false,
            dimmed: faded,
        }));
        // A changed node's head holds its name and the "changed" pill, not its tag ("yes / no").
        let untagged;
        let shown = if changes.nodes.get(&node.id) == Some(&Mark::Changed) && card.tag.is_some() {
            untagged = geometry::Card { tag: None, ..card.clone() };
            &untagged
        } else {
            card
        };
        let drawn = node_card::render(
            CardView {
                node,
                card: shown,
                screen: [sx, sy],
                zoom: z,
                selected: false,
                problem: false,
                ai: false,
                run: None,
                fresh: None,
                on_model: None,
                on_fix: None,
                on_off: None,
            },
            &t,
        );
        root = if faded { root.child(div().absolute().top_0().left_0().size_full().opacity(0.5).child(drawn)) } else { root.child(drawn) };
        let at_card = || div().absolute().left(px(sx)).top(px(sy)).w(px(cw)).h(px(ch)).rounded(px(geometry::RADIUS * z));
        root = match changes.nodes.get(&node.id) {
            Some(Mark::Added) => root.child(at_card().border(px(2.)).border_color(t.green)),
            Some(Mark::Changed) => root.child(at_card().border(px(2.)).border_color(t.yellow)).child(
                // The pill at the head's right.
                div()
                    .absolute()
                    .left(px(sx))
                    .top(px(sy + (card.pins_top() - 1. - geometry::HEAD_H) * z))
                    .w(px(cw))
                    .h(px(geometry::HEAD_H * z))
                    .flex()
                    .items_center()
                    .justify_end()
                    .pr(px(8. * z))
                    // Solid, over whatever the head shows at its right.
                    .child(
                        div().rounded(px(4. * z)).bg(f.node_bg).child(
                            div()
                                .px(px(6. * z))
                                .rounded(px(4. * z))
                                .bg(with_alpha(t.yellow, 0x33))
                                .text_size(px(10. * z))
                                .text_color(t.yellow)
                                .child("changed"),
                        ),
                    ),
            ),
            Some(Mark::Removed) => {
                removed.push(rect);
                root.child(at_card().bg(with_alpha(t.panel_bg, 0x80))).child(
                    div()
                        .absolute()
                        .left(px(sx + z))
                        .top(px(sy + ch - 24. * z))
                        .w(px(cw - 2. * z))
                        .h(px(23. * z))
                        .flex()
                        .items_center()
                        .px(px(8. * z))
                        .rounded_b(px(geometry::RADIUS * z))
                        .bg(f.node_bg)
                        .text_size(px(11. * z))
                        .text_color(t.red)
                        .child("Removed in this version"),
                )
            }
            None => root,
        };
    }
    let node_bg = f.node_bg;
    let danger = t.red;
    root.child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                for rect in &removed {
                    paint::paint_dashed_outline(*rect, bounds.origin, &view, danger, window);
                }
                for port in &ports {
                    paint::paint_port(port, bounds.origin, &view, &f, node_bg, window);
                }
            },
        )
        .absolute()
        .size_full(),
    )
    .children(labels)
    .into_any_element()
}

/// Where a wire's pill goes: its middle, or the nearest spot along it that
/// keeps the pill (`half` screen px either side of its centre, about 24 tall,
/// at zoom `z`) off every node; a wire with no such spot (a short one
/// between two cards) keeps it on its middle, over the cards' edges, as the
/// design draws "212 lines".
pub(super) fn clear_spot(path: &geometry::WirePath, rects: &[Rect], z: f32, half: f32) -> [f32; 2] {
    let (dx, dy) = ((half + 4.) / z, 12. / z);
    let clear = |p: [f32; 2]| {
        rects.iter().all(|rect| !(p[0] > rect.x - dx && p[0] < rect.right() + dx && p[1] > rect.y - dy && p[1] < rect.bottom() + dy))
    };
    if clear(path.label_at) || path.segments.is_empty() {
        return path.label_at;
    }
    let n = path.segments.len() as f32;
    let along = |u: f32| {
        let i = ((u * n) as usize).min(path.segments.len() - 1);
        geometry::eval(&path.segments[i], u * n - i as f32)
    };
    (1..=18).flat_map(|k| [0.5 - k as f32 * 0.025, 0.5 + k as f32 * 0.025]).map(along).find(|p| clear(*p)).unwrap_or(path.label_at)
}
