use dove_flow::model::{Flow, NodeId, PortId};

use super::*;
use core::prelude::v1::test;

const REVERSE: &str = include_str!("../../../../dove-flow/tests/fixtures/reverse-engineering.dove-flow");
const RESEARCH: &str = include_str!("../../../../dove-flow/tests/fixtures/research-build.dove-flow");

/// Every node of a graph laid out, in drawing order, with which ports are wired.
fn cards(flow: &Flow, graph: &dove_flow::model::Graph, reveal: &dyn Fn(&Node) -> bool) -> Vec<Card> {
    graph
        .nodes
        .iter()
        .map(|node| {
            let wired = |port: &PortId| {
                graph.wires.iter().any(|wire| {
                    (wire.from.node == node.id && &wire.from.port == port) || (wire.to.node == node.id && &wire.to.port == port)
                })
            };
            card(&flow.swarms, node, &wired, reveal(node), &[])
        })
        .collect()
}

/// The bounding box of a path's control polygon (covers the curve).
fn path_bounds(path: &WirePath) -> Rect {
    let mut rect: Option<Rect> = None;
    for segment in &path.segments {
        for point in segment {
            let one = Rect { x: point[0], y: point[1], w: 0., h: 0. };
            rect = Some(rect.map_or(one, |rect| rect.union(&one)));
        }
    }
    rect.unwrap_or_default()
}

fn laid_out(flow: &Flow) -> Vec<Card> {
    cards(flow, &flow.graph, &|_| false)
}

fn close(a: Pos, b: Pos) -> bool {
    (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3
}

#[test]
fn an_agent_card_is_header_lines_then_port_rows() {
    let flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let cards = laid_out(&flow);
    // C++ Agent (n3): model chip, effort · purpose, tools; then start|then
    // (the retry runs into start) and task|result.
    let cpp = &cards[2];
    assert_eq!(cpp.title, "C++ Agent");
    assert_eq!(cpp.lines[0], Line::Chip("gpt-6-astra".into()));
    assert_eq!(cpp.lines[1], Line::Muted("high · writes and fixes the engine's C++ code; builds and debugs it.".into()));
    assert_eq!(cpp.lines[2], Line::Dim("terminal · edit files · debugger".into()));
    assert_eq!(cpp.rows.len(), 2);
    let names: Vec<&str> = cpp.ports.iter().map(|slot| slot.port.id.as_str()).collect();
    assert_eq!(names, ["start", "then", "task", "result", "talk"]);
    assert_eq!(cpp.size, [NODE_W, HEADER_H + 2. * BODY_PAD + CHIP_ROW_H + 2. * ROW_H + 2. * ROW_H]);

    let origin = flow.graph.node(&NodeId::new("n3")).unwrap().at;
    let first_row = HEADER_H + BODY_PAD + CHIP_ROW_H + 2. * ROW_H + ROW_H / 2.;
    assert!(close(cpp.anchor(origin, &PortId::new("then"), None).unwrap(), [origin[0] + NODE_W, origin[1] + first_row]));
    assert!(close(cpp.anchor(origin, &PortId::new("task"), None).unwrap(), [origin[0], origin[1] + first_row + ROW_H]));
    // The talk diamond faces the other end: IDA Agent is below.
    let below = [origin[0], origin[1] + 400.];
    assert!(close(cpp.anchor(origin, &PortId::new("talk"), Some(below)).unwrap(), [origin[0] + NODE_W / 2., origin[1] + cpp.size[1]]));
    assert!(close(cpp.anchor(origin, &PortId::new("talk"), Some([0., 0.])).unwrap(), [origin[0] + NODE_W / 2., origin[1]]));
}

#[test]
fn optional_ports_show_while_wired_or_revealed() {
    let flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let summarizer = flow.graph.node(&NodeId::new("n6")).unwrap();
    let wired = |port: &PortId| port.as_str() == "task";
    let quiet = card(&flow.swarms, summarizer, &wired, false, &[]);
    let ids: Vec<&str> = quiet.ports.iter().map(|slot| slot.port.id.as_str()).collect();
    // Its `result` is optional and unwired; `then` shows only when wired.
    assert_eq!(ids, ["task"]);
    let revealed = card(&flow.swarms, summarizer, &wired, true, &[]);
    let ids: Vec<&str> = revealed.ports.iter().map(|slot| slot.port.id.as_str()).collect();
    assert_eq!(ids, ["task", "hands", "start", "then", "inputs", "result", "talk"]);
    assert!(revealed.size[1] > quiet.size[1]);
    // A trigger's ports are required.
    let prompt = card(&flow.swarms, flow.graph.node(&NodeId::new("n1")).unwrap(), &|_| false, false, &[]);
    assert_eq!(prompt.rows.len(), 2);
    assert_eq!(prompt.lines, vec![Line::Muted("Your message to Flock".into())]);
}

#[test]
fn a_swarm_card_reads_its_lead_and_members() {
    let flow: Flow = dove_flow::parse(RESEARCH).unwrap();
    let cards = laid_out(&flow);
    let research = &cards[2];
    assert_eq!(research.title, "Research swarm");
    assert_eq!(research.lines[0], Line::Chip("lead · claude-opus-5-5 · xhigh".into()));
    assert_eq!(research.lines[1], Line::Muted("×8 researchers · ×4 docs readers".into()));
    assert_eq!(research.lines[2], Line::Hint("Double-click to open".into()));
    // Its output port is named by its Swarm output.
    assert!(research.port(&PortId::new("findings")).is_some());
}

#[test]
fn every_kind_lays_out_with_its_ports_inside_the_card() {
    for text in [REVERSE, RESEARCH] {
        let flow: Flow = dove_flow::parse(text).unwrap();
        let graphs = std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph));
        for graph in graphs {
            for (node, card) in graph.nodes.iter().zip(cards(&flow, graph, &|_| true)) {
                assert!(card.size[1] >= HEADER_H, "{}", node.id);
                for slot in &card.ports {
                    assert!(slot.at[1] >= 0. && slot.at[1] <= card.size[1], "{} {}", node.id, slot.port.id);
                }
                // Every wire's ends have anchors.
                for wire in graph.wires.iter().filter(|wire| wire.from.node == node.id) {
                    assert!(card.port(&wire.from.port).is_some(), "{} {}", node.id, wire.from.port);
                }
            }
        }
    }
}

#[test]
fn wires_are_hit_near_their_curve_and_labelled_at_the_middle() {
    let path = wire_path(dove_flow::model::WireKind::Results, [0., 0.], [200., 100.], None);
    assert!(close(path.label_at, [100., 50.]));
    assert!(distance(&path, [100., 50.]) < 0.5);
    assert!(distance(&path, [0., 0.]) < 0.5);
    assert!(distance(&path, [200., 100.]) < 0.5);
    assert!(distance(&path, [100., 80.]) > WIRE_HIT);
    // A backwards wire loops out of its output first.
    let back = s_curve([300., 0.], [0., 0.]);
    assert!(back[1][0] > 300. && back[2][0] < 0.);
    // A can-talk wire between aligned diamonds is straight.
    let talk = wire_path(dove_flow::model::WireKind::CanTalk, [50., 0.], [50., 300.], None);
    assert!(distance(&talk, [50., 150.]) < 1e-3);
    assert!(close(talk.label_at, [50., 150.]));
}

#[test]
fn a_retry_arcs_above_both_nodes_with_its_pill_at_the_apex() {
    // Tests' `no` (right) back into C++ Agent's `start` (left).
    let from = [778., 240.];
    let to = [412., 210.];
    let path = wire_path(dove_flow::model::WireKind::RunsNext, from, to, Some(148.));
    assert!(close(path.segments[0][0], from));
    assert!(close(path.segments.last().unwrap()[3], to));
    let apex = 148. - RETRY_RISE;
    assert!(close(path.label_at, [(412. - RETRY_OUT + 778. + RETRY_OUT) / 2., apex]));
    let bounds = path_bounds(&path);
    assert!((bounds.y - apex).abs() < 1e-3, "nothing above the apex");
    assert!(bounds.x <= 412. - RETRY_OUT && bounds.right() >= 778. + RETRY_OUT);
    // Continuous: each segment starts where the last ended.
    for pair in path.segments.windows(2) {
        assert!(close(pair[0][3], pair[1][0]));
    }
}

#[test]
fn levels_of_detail_follow_the_zoom() {
    assert_eq!(lod(1.), Lod::Full);
    assert_eq!(lod(LOD_PORTS), Lod::Full);
    // A fitted large flow (about 50 %) still shows every card's content.
    assert_eq!(lod(0.5), Lod::Full);
    assert_eq!(lod(0.25), Lod::Ports);
    assert_eq!(lod(LOD_HEADER), Lod::Ports);
    assert_eq!(lod(0.15), Lod::Header);
}

#[test]
fn zooming_keeps_the_point_under_the_pointer() {
    let view = Viewport { pan: [40., -30.], zoom: 0.75 };
    let anchor = [612., 377.];
    let under = view.to_world(anchor);
    for zoom in [0.25, 0.5, 1., 1.5, 2.] {
        let zoomed = view.zoom_about(zoom, anchor);
        assert!(close(zoomed.to_world(anchor), under), "{zoom}");
        assert!(close(zoomed.to_screen(under), anchor), "{zoom}");
    }
    // Clamped to 25 %–200 %.
    assert_eq!(view.zoom_about(9., anchor).zoom, MAX_ZOOM);
    assert_eq!(view.zoom_about(0.01, anchor).zoom, MIN_ZOOM);
    assert_eq!(view.step(true, anchor).zoom, 0.9);
    assert_eq!(view.step(false, anchor).zoom, 0.67);
}

#[test]
fn fitting_centres_the_graph_and_never_zooms_past_100() {
    let world = Rect { x: 100., y: 50., w: 400., h: 200. };
    let fit = Viewport::fit(world, [1000., 800.]);
    assert_eq!(fit.zoom, 1.);
    assert!(close(fit.to_screen(world.center()), [500., 400.]));
    let big = Rect { x: 0., y: 0., w: 3000., h: 1000. };
    let fit = Viewport::fit(big, [1000., 800.]);
    assert!((fit.zoom - (1000. - 2. * FIT_MARGIN) / 3000.).abs() < 1e-4);
    let visible = fit.visible([1000., 800.]);
    assert!(visible.x <= 0. && visible.right() >= 3000.);
    // Never below 25 %.
    assert_eq!(Viewport::fit(Rect { w: 9000., ..big }, [1000., 800.]).zoom, MIN_ZOOM);
}

#[test]
fn model_labels_drop_provider_and_effort() {
    assert_eq!(model_label("anthropic/claude-opus-5-5"), "claude-opus-5-5");
    assert_eq!(model_label("openai/gpt-6-astra:high"), "gpt-6-astra");
    assert_eq!(model_label("@worker"), "@worker");
    assert_eq!(model_label("@lead:xhigh"), "@lead");
    assert_eq!(model_label(""), "parent's model");
    assert_eq!(model_label("ollama/qwen3:30b"), "qwen3:30b");
}

#[test]
fn snapping_rounds_to_the_move_grid() {
    assert_eq!(snap([13., 3.]), [16., 0.]);
    assert_eq!(snap([-5., 4.1]), [-8., 8.]);
}
