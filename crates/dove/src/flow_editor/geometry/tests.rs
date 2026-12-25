use dove_flow::model::{AgentNode, FlowId, Graph, McpGrant, NodeId, PortRef, Returns, ToolGrants, Wire, WireId};

use super::*;
use core::prelude::v1::test;

fn agent(role: &str, returns: Option<(&str, PinType)>) -> NodeKind {
    NodeKind::Agent(AgentNode {
        role: role.into(),
        returns: returns.map(|(name, ty)| Returns { ty, name: name.into() }),
        ..AgentNode::default()
    })
}

fn node(id: &str, at: Pos, kind: NodeKind) -> Node {
    Node::new(NodeId::new(id), at, kind)
}

fn wire(id: &str, kind: WireKind, from: (&str, &str), to: (&str, &str)) -> Wire {
    let end = |(node, port): (&str, &str)| PortRef { node: NodeId::new(node), port: PortId::new(port) };
    Wire::new(WireId::new(id), kind, end(from), end(to))
}

fn flow(nodes: Vec<Node>, wires: Vec<Wire>) -> Flow {
    Flow {
        id: FlowId::new("f"),
        name: "Reverse a function".into(),
        summary: String::new(),
        rev: 0,
        limits: Default::default(),
        talk: Default::default(),
        graph: Graph { nodes, wires, comments: Vec::new() },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

fn laid(flow: &Flow, id: &str, reveal: bool) -> Card {
    let node = flow.graph.node(&NodeId::new(id)).unwrap();
    card(&CardCx { flow, graph: &flow.graph, in_team: false, reveal, connecting: false, talking: false, lifted: None }, node)
}

/// The design's first row: On task → Analyst (IDA · 3) → Reverser, which
/// can ask Analyst for more.
fn reverse() -> Flow {
    let mut analyst = AgentNode { role: "Analyst".into(), model: "deepseek/deepseek-v4".into(), ..AgentNode::default() };
    analyst.returns = Some(Returns { ty: PinType::Text, name: "pseudocode".into() });
    analyst.tools = ToolGrants {
        mcp: McpGrants::Some(BTreeMap::from([("ida".to_owned(), McpGrant::Only(["a", "b", "c"].iter().map(|t| t.to_string()).collect()))])),
        ..ToolGrants::default()
    };
    flow(
        vec![
            node("task", [24., 70.], NodeKind::OnPrompt),
            node("analyst", [212., 56.], NodeKind::Agent(analyst)),
            node("reverser", [438., 56.], agent("Reverser", Some(("explanation", PinType::Text)))),
        ],
        vec![
            wire("w1", WireKind::RunsNext, ("task", "then"), ("analyst", "start")),
            wire("w2", WireKind::HandsWorkTo, ("task", "task"), ("analyst", "task")),
            wire("w3", WireKind::RunsNext, ("analyst", "then"), ("reverser", "start")),
            wire("w4", WireKind::Results, ("analyst", "result"), ("reverser", "inputs")),
            Wire { ask: Some(Default::default()), ..wire("w5", WireKind::HandsWorkTo, ("reverser", "hands"), ("analyst", "task")) },
        ],
    )
}

#[test]
fn cards_take_the_designs_sizes() {
    let flow = reverse();
    // On task: head, then + request, "When you pick this flow".
    assert_eq!(laid(&flow, "task", false).size, [150., 107.]);
    // Analyst: start/then, request/pseudocode, the model, IDA · 3, "can be asked".
    let analyst = laid(&flow, "analyst", false);
    assert_eq!(analyst.size, [190., 163.]);
    assert_eq!(analyst.helper.as_ref().map(|helper| helper.label.as_str()), Some("can be asked"));
    assert_eq!(analyst.lines[1], Line::Tools(vec![ToolChip::Server("ida".into(), Some(3))]));
    assert_eq!(ToolChip::Server("ida".into(), Some(3)).label(), "IDA · 3");
}

#[test]
fn a_data_input_takes_a_row_per_wire_named_after_what_it_carries() {
    let flow = reverse();
    let reverser = laid(&flow, "reverser", false);
    let labels: Vec<&str> = reverser.ports.iter().filter(|slot| slot.side == Side::Left).map(|slot| slot.label.as_str()).collect();
    assert_eq!(labels, ["", "pseudocode"], "no request (unwired), the plugged input by its name");
    // Hovered: still no "+ input" or request; those wait for a wire being dragged.
    let open = laid(&flow, "reverser", true);
    let labels: Vec<&str> = open.ports.iter().filter(|slot| slot.side == Side::Left).map(|slot| slot.label.as_str()).collect();
    assert_eq!(labels, ["", "pseudocode"]);
    // A wire being dragged: the request is offered too.
    let node = flow.graph.node(&NodeId::new("reverser")).unwrap();
    let dragging = card(
        &CardCx { flow: &flow, graph: &flow.graph, in_team: false, reveal: true, connecting: true, talking: false, lifted: None },
        node,
    );
    let labels: Vec<&str> = dragging.ports.iter().filter(|slot| slot.side == Side::Left).map(|slot| slot.label.as_str()).collect();
    assert_eq!(labels, ["", "request", "pseudocode", "+ input"]);
    // The wire into it meets its own row, not the port's first.
    let w4 = flow.graph.wire(&WireId::new("w4")).unwrap();
    let at = open.anchor([0., 0.], &PortId::new("inputs"), Some(w4)).unwrap();
    assert_eq!(at, [PIN_INSET, open.pins_top() + PINS_TOP + ROW_H + ROW_H / 2.]);
    // A can-ask wire meets the footers, at the bottom of both cards.
    let w5 = flow.graph.wire(&WireId::new("w5")).unwrap();
    let analyst = laid(&flow, "analyst", false);
    let asked = analyst.anchor([0., 0.], &PortId::new("task"), Some(w5)).unwrap();
    assert!(asked[1] > analyst.size[1] - HELPER_H, "{asked:?}");
}

#[test]
fn two_inputs_that_read_the_same_take_their_sources_last_word() {
    let flow = flow(
        vec![
            node("a", [0., 0.], agent("Answer A", Some(("answer", PinType::Text)))),
            node("b", [0., 200.], agent("Answer B", Some(("answer", PinType::Text)))),
            node("judge", [300., 100.], agent("Judge", None)),
        ],
        vec![
            wire("w1", WireKind::Results, ("a", "result"), ("judge", "inputs")),
            wire("w2", WireKind::Results, ("b", "result"), ("judge", "inputs")),
            wire("w3", WireKind::RunsNext, ("a", "then"), ("judge", "start")),
            wire("w4", WireKind::RunsNext, ("b", "then"), ("judge", "start")),
        ],
    );
    let judge = laid(&flow, "judge", false);
    let labels: Vec<&str> = judge.ports.iter().filter(|slot| slot.wire.is_some()).map(|slot| slot.label.as_str()).collect();
    assert_eq!(labels, ["answer A", "answer B"]);
    assert_eq!(judge.tag.as_deref(), Some("waits for both"));
}

#[test]
fn three_answers_dropped_on_one_agent_are_three_inputs_and_it_waits_for_all_3() {
    let mut flow = flow(
        vec![
            node("a", [0., 0.], agent("Worker A", Some(("answer", PinType::Text)))),
            node("b", [0., 200.], agent("Worker B", Some(("answer", PinType::Text)))),
            node("c", [0., 400.], agent("Worker C", Some(("answer", PinType::Text)))),
            node("review", [300., 200.], agent("Reviewer", None)),
            node("check", [600., 200.], NodeKind::Branch { condition: Condition::Passed }),
        ],
        Vec::new(),
    );
    let inputs = PortRef { node: NodeId::new("review"), port: PortId::new("inputs") };
    for (id, from) in [("w1", "a"), ("w2", "b"), ("w3", "c")] {
        // Dropping another answer on Reviewer's inputs replaces none of them.
        assert_eq!(replaced_by_drop(&flow.graph, &flow.swarms, &inputs), None);
        flow.graph.wires.push(wire(id, WireKind::Results, (from, "result"), ("review", "inputs")));
        flow.graph.wires.push(wire(&format!("{id}t"), WireKind::RunsNext, (from, "then"), ("review", "start")));
    }
    let review = laid(&flow, "review", false);
    let labels: Vec<&str> = review.ports.iter().filter(|slot| slot.wire.is_some()).map(|slot| slot.label.as_str()).collect();
    assert_eq!(labels, ["answer A", "answer B", "answer C"]);
    assert_eq!(review.tag.as_deref(), Some("waits for all 3"));
    // A Check's single question still takes the new wire in its place.
    flow.graph.wires.push(wire("q", WireKind::Results, ("a", "result"), ("check", "value")));
    let value = PortRef { node: NodeId::new("check"), port: PortId::new("value") };
    assert_eq!(replaced_by_drop(&flow.graph, &flow.swarms, &value), Some(WireId::new("q")));
}

#[test]
fn wires_going_back_run_along_a_lane_and_loops_go_over_the_top() {
    let upper = Rect { x: 600., y: 60., w: 170., h: 150. };
    let lower = Rect { x: 200., y: 440., w: 190., h: 160. };
    // Enough?'s yes back down to Coder: out right, along the gap between the rows, in from the left.
    let path = route([758., 116.], [212., 486.], upper, lower, false);
    assert_eq!(path.label_at[1], (upper.bottom() + lower.y) / 2.);
    let ends = (path.segments[0][0], path.segments.last().unwrap()[3]);
    assert_eq!(ends, ([758., 116.], [212., 486.]));
    // A loop back to a node on the same row: above both.
    let left = Rect { x: 200., y: 56., w: 190., h: 160. };
    let loop_back = route([758., 138.], [212., 102.], upper, left, true);
    assert_eq!(loop_back.label_at[1], 56. - LOOP_RISE);
    // Data going back on the same row: under both, clear of the loop.
    let back = route([758., 160.], [212., 150.], upper, left, false);
    assert_eq!(back.label_at[1], left.bottom() + LOOP_RISE);
    // Forward: one S-curve.
    assert_eq!(route([100., 10.], [300., 50.], left, upper, false).segments.len(), 1);
}

#[test]
fn a_wire_that_doesnt_fit_says_why_and_where_it_could_go() {
    let rows = [("changes".to_owned(), PinType::Files), ("tests passed".to_owned(), PinType::YesNo)];
    let [why, instead] = refusal("passed", PinType::YesNo, "changes", PinType::Files, &rows).unwrap();
    assert_eq!(why, "changes takes files. passed is yes or no.");
    assert_eq!(instead, "Plug it into tests passed, or use a Check to choose a path.");
    assert_eq!(refusal("passed", PinType::YesNo, "tests passed", PinType::YesNo, &rows), None);
}

#[test]
fn text_wraps_by_words() {
    // A check's question as its card quotes it wraps as the design does
    // (27 characters fit; the quotes make 29).
    assert_eq!(wrap_lines("“Complete enough to rewrite?”", 152., 5.6), 2);
    assert_eq!(wrap_lines("Complete enough to rewrite?", 152., 5.6), 1);
    assert_eq!(wrap_lines("short", 152., 5.6), 1);
    assert_eq!(wrap_lines("", 152., 5.6), 1);
}

#[test]
fn rounded_corners_keep_the_path_joined() {
    let segments = rounded(&[[0., 0.], [40., 0.], [40., 40.], [0., 40.]], 12.);
    for pair in segments.windows(2) {
        assert_eq!(pair[0][3], pair[1][0]);
    }
    assert_eq!(segments.last().unwrap()[3], [0., 40.]);
}

#[test]
fn a_node_whose_server_isnt_installed_says_so_and_offers_one_that_is() {
    let kind = NodeKind::McpTool {
        title: "Decompiler".into(),
        server: "ghidra".into(),
        tool: "decompile_function".into(),
        args: Default::default(),
    };
    assert_eq!(missing_server(&kind, &["ida".to_owned()]), Some("ghidra"));
    assert_eq!(missing_server(&kind, &["ghidra".to_owned()]), None);
    let analyst = reverse().graph.node(&NodeId::new("analyst")).unwrap().kind.clone();
    assert_eq!(missing_server(&analyst, &[]), Some("ida"));
    assert_eq!(missing_server(&analyst, &["ida".to_owned()]), None);

    // A tool of the same name wins; else one starting with the same word.
    let ida = |tools: &[&str]| ("ida".to_owned(), tools.iter().map(|tool| (*tool).to_owned()).collect::<Vec<_>>());
    let tools = vec![("ghidra".to_owned(), vec!["decompile_function".to_owned()]), ida(&["list_funcs", "decompile"])];
    assert_eq!(instead(&kind, &tools), Some(("ida".to_owned(), "decompile".to_owned())));
    let exact = vec![ida(&["decompile"]), ("r2".to_owned(), vec!["decompile_function".to_owned()])];
    assert_eq!(instead(&kind, &exact), Some(("r2".to_owned(), "decompile_function".to_owned())));
    assert_eq!(instead(&kind, &[ida(&["list_funcs"])]), None);
    // An agent with every Ghidra tool is offered IDA for what its purpose says ("decompiles").
    let decompiler = NodeKind::Agent(AgentNode {
        role: "Decompiler".into(),
        purpose: "Decompiles in Ghidra and returns pseudocode".into(),
        tools: ToolGrants { mcp: McpGrants::Some(BTreeMap::from([("ghidra".to_owned(), McpGrant::All)])), ..ToolGrants::default() },
        ..AgentNode::default()
    });
    assert_eq!(instead(&decompiler, &tools[1..]), Some(("ida".to_owned(), String::new())));
    assert_eq!(instead(&decompiler, &[ida(&["list_funcs"])]), None);

    // A turned-off node's body is only the note and its buttons.
    let flow = flow(vec![node("dec", [0., 0.], kind)], Vec::new());
    let mut card = laid(&flow, "dec", false);
    add_turned_off(&mut card, "ghidra", Some("ida"));
    let line = Line::TurnedOff { text: "Turned off: the Ghidra MCP server isn't installed.".into(), instead: Some("IDA".into()) };
    let inner = card.size[0] - 2. * BODY_X;
    // (+1, as `card` sizes every card.)
    assert_eq!(card.size[1], card.body_top() + BODY_TOP + line.height(inner) + BODY_BOTTOM + 1.);
    assert_eq!(card.lines, vec![line]);
}

#[test]
fn can_talk_diamonds_and_can_ask_footer_work_for_agents_and_teams() {
    let mut f = reverse();
    // Resting analyst with incoming ask: "can be asked", no talk diamonds yet.
    let resting = laid(&f, "analyst", false);
    assert_eq!(resting.helper.as_ref().map(|h| h.label.as_str()), Some("can be asked"));
    assert!(resting.ports.iter().all(|slot| slot.side != Side::Talk));

    // Resting analyst during a normal (non-talk) wire drag must NOT expose unwired talk diamonds;
    // a talk drag (`talking: true`) does.
    let analyst_node = f.graph.node(&NodeId::new("analyst")).unwrap();
    let normal_drag = card(
        &CardCx { flow: &f, graph: &f.graph, in_team: false, reveal: false, connecting: true, talking: false, lifted: None },
        analyst_node,
    );
    assert!(normal_drag.ports.iter().all(|slot| slot.side != Side::Talk));
    let talk_drag = card(
        &CardCx { flow: &f, graph: &f.graph, in_team: false, reveal: false, connecting: true, talking: true, lifted: None },
        analyst_node,
    );
    assert_eq!(talk_drag.ports.iter().filter(|slot| slot.side == Side::Talk).count(), 2);

    // Revealed analyst: switches footer to outgoing "can ask" and exposes top/bottom talk diamonds.
    let revealed = laid(&f, "analyst", true);
    assert_eq!(revealed.helper.as_ref().map(|h| h.label.as_str()), Some("can ask"));
    let helper_slot = revealed.ports.iter().find(|slot| slot.side == Side::Helper).unwrap();
    assert_eq!(helper_slot.port.id.as_str(), "hands");
    assert_eq!(helper_slot.port.dir, PortDir::Out);
    let talks: Vec<&PortSlot> = revealed.ports.iter().filter(|slot| slot.side == Side::Talk).collect();
    assert_eq!(talks.len(), 2);
    assert_eq!(talks[0].at[1], 0.);
    assert_eq!(talks[1].at[1], revealed.size[1]);

    // Wiring CanTalk keeps talk diamonds visible even when resting, and talk_anchor picks the facing diamond.
    let talk_wire = wire("wt", WireKind::CanTalk, ("analyst", "talk"), ("reverser", "talk"));
    f.graph.wires.push(talk_wire.clone());
    assert!(is_talk(&talk_wire) && !is_ask(&talk_wire));
    assert_eq!(wire_look(&f.graph, &f.swarms, &talk_wire), WireLook::Talk);
    let wired_rest = laid(&f, "analyst", false);
    assert_eq!(wired_rest.ports.iter().filter(|slot| slot.side == Side::Talk).count(), 2);
    assert!(wired_rest.talk_anchor([0., 0.], [100., -50.]).unwrap().1);
    assert!(!wired_rest.talk_anchor([0., 0.], [100., 500.]).unwrap().1);

    // A Team (Swarm) node revealed gets talk diamonds (and no broken "can ask" footer without a `hands` port),
    // and shows "can be asked" when another agent asks it.
    let swarm_id = SwarmId::new("team");
    f.swarms.insert(swarm_id.clone(), Swarm { name: "Build".into(), ..Swarm::default() });
    f.graph.nodes.push(node("team_node", [0., 300.], NodeKind::Swarm { swarm: swarm_id }));
    let team_card = laid(&f, "team_node", true);
    assert!(team_card.helper.is_none());
    assert_eq!(team_card.ports.iter().filter(|slot| slot.side == Side::Talk).count(), 2);
    f.graph.wires.push(Wire {
        ask: Some(Default::default()),
        ..wire("w_team_ask", WireKind::HandsWorkTo, ("reverser", "hands"), ("team_node", "task"))
    });
    let asked_team = laid(&f, "team_node", true);
    assert_eq!(asked_team.helper.as_ref().map(|h| h.label.as_str()), Some("can be asked"));
    assert!(asked_team.ports.iter().any(|slot| slot.side == Side::Helper && slot.port.id.as_str() == "task"));
}

#[test]
fn waits_for_badge_only_shows_for_real_parallel_fork_joins() {
    let agent = |role: &str| NodeKind::Agent(AgentNode { role: role.into(), purpose: format!("{role} work."), ..AgentNode::default() });
    // Real 2-hop parallel pipeline: OnPrompt -> E1..E4 -> V1..V4 -> LV => "waits for all 4".
    let mut f = Flow {
        id: FlowId::new("join-test"),
        name: "Join".into(),
        summary: String::new(),
        rev: 1,
        limits: dove_flow::FlowLimits::default(),
        talk: dove_flow::TalkMode::Wired,
        graph: Graph {
            comments: Vec::new(),
            nodes: vec![
                node("p", [0., 0.], NodeKind::OnPrompt),
                node("e1", [200., 0.], agent("Engineer 1")),
                node("e2", [200., 200.], agent("Engineer 2")),
                node("e3", [200., 400.], agent("Engineer 3")),
                node("e4", [200., 600.], agent("Engineer 4")),
                node("v1", [400., 0.], agent("Verifier 1")),
                node("v2", [400., 200.], agent("Verifier 2")),
                node("v3", [400., 400.], agent("Verifier 3")),
                node("v4", [400., 600.], agent("Verifier 4")),
                node("lv", [600., 300.], agent("Lead verifier")),
            ],
            wires: vec![
                wire("w1", WireKind::RunsNext, ("p", "then"), ("e1", "start")),
                wire("w2", WireKind::RunsNext, ("p", "then"), ("e2", "start")),
                wire("w3", WireKind::RunsNext, ("p", "then"), ("e3", "start")),
                wire("w4", WireKind::RunsNext, ("p", "then"), ("e4", "start")),
                wire("w5", WireKind::RunsNext, ("e1", "then"), ("v1", "start")),
                wire("w6", WireKind::RunsNext, ("e2", "then"), ("v2", "start")),
                wire("w7", WireKind::RunsNext, ("e3", "then"), ("v3", "start")),
                wire("w8", WireKind::RunsNext, ("e4", "then"), ("v4", "start")),
                wire("w9", WireKind::RunsNext, ("v1", "then"), ("lv", "start")),
                wire("w10", WireKind::RunsNext, ("v2", "then"), ("lv", "start")),
                wire("w11", WireKind::RunsNext, ("v3", "then"), ("lv", "start")),
                wire("w12", WireKind::RunsNext, ("v4", "then"), ("lv", "start")),
            ],
        },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    };
    assert_eq!(laid(&f, "lv", false).tag.as_deref(), Some("waits for all 4"));

    // Replace the parallel fork with `can ask` delegation: LV will NOT wait for all 4,
    // so the card must not show a misleading "waits for all 4" badge.
    f.graph.nodes.push(node("lead", [100., 0.], NodeKind::TeamLead(AgentNode { role: "Lead".into(), ..AgentNode::default() })));
    f.graph.wires.retain(|w| !["w1", "w2", "w3", "w4"].contains(&w.id.as_str()));
    f.graph.wires.extend([
        wire("w1", WireKind::RunsNext, ("p", "then"), ("lead", "start")),
        wire("wa1", WireKind::HandsWorkTo, ("lead", "hands"), ("e1", "task")),
        wire("wa2", WireKind::HandsWorkTo, ("lead", "hands"), ("e2", "task")),
        wire("wa3", WireKind::HandsWorkTo, ("lead", "hands"), ("e3", "task")),
        wire("wa4", WireKind::HandsWorkTo, ("lead", "hands"), ("e4", "task")),
    ]);
    assert_eq!(laid(&f, "lv", false).tag, None);
}

#[test]
fn waits_for_badge_omits_report_and_swarm_branch_reconvergence() {
    let agent = |role: &str| NodeKind::Agent(AgentNode { role: role.into(), purpose: format!("{role} work."), ..AgentNode::default() });
    let swarm_id = SwarmId::new("team");
    let swarm_graph = Graph {
        comments: Vec::new(),
        nodes: vec![
            node("si", [0., 0.], NodeKind::SwarmInput),
            node("br", [150., 0.], NodeKind::Branch { condition: dove_flow::Condition::Passed }),
            node("a", [300., 0.], agent("A")),
            node("b", [300., 200.], agent("B")),
            node("j", [500., 100.], agent("Join")),
        ],
        wires: vec![
            wire("s1", WireKind::RunsNext, ("si", "then"), ("br", "check")),
            wire("s2", WireKind::RunsNext, ("br", "yes"), ("a", "start")),
            wire("s3", WireKind::RunsNext, ("br", "no"), ("b", "start")),
            wire("s4", WireKind::RunsNext, ("a", "then"), ("j", "start")),
            wire("s5", WireKind::RunsNext, ("b", "then"), ("j", "start")),
        ],
    };
    let mut swarms = BTreeMap::new();
    swarms.insert(swarm_id.clone(), Swarm { name: "Team".into(), graph: swarm_graph, ..Swarm::default() });
    let flow = Flow {
        id: FlowId::new("report-swarm"),
        name: "Report and swarm".into(),
        summary: String::new(),
        rev: 1,
        limits: dove_flow::FlowLimits::default(),
        talk: dove_flow::TalkMode::Wired,
        graph: Graph {
            comments: Vec::new(),
            nodes: vec![
                node("p", [0., 0.], NodeKind::OnPrompt),
                node("e1", [200., 0.], agent("E1")),
                node("e2", [200., 200.], agent("E2")),
                node(
                    "r",
                    [400., 100.],
                    NodeKind::ReportToYou(dove_flow::ReportNode {
                        chat: true,
                        destinations: Vec::new(),
                        when: dove_flow::ReportWhen::Always,
                    }),
                ),
            ],
            wires: vec![
                wire("w1", WireKind::RunsNext, ("p", "then"), ("e1", "start")),
                wire("w2", WireKind::RunsNext, ("p", "then"), ("e2", "start")),
                wire("w3", WireKind::RunsNext, ("e1", "then"), ("r", "report")),
                wire("w4", WireKind::RunsNext, ("e2", "then"), ("r", "report")),
            ],
        },
        swarms,
        template: None,
        guards: Vec::new(),
        origin: None,
    };
    // ReportToYou never shows "waits for both".
    assert_eq!(laid(&flow, "r", false).tag, None);
    // Inside a Swarm (rooted at SwarmInput), mutually exclusive Branch reconvergence never shows "waits for both".
    let sg = &flow.swarms[&swarm_id].graph;
    let j_node = sg.node(&NodeId::new("j")).unwrap();
    let j_card =
        card(&CardCx { flow: &flow, graph: sg, in_team: true, reveal: false, connecting: false, talking: false, lifted: None }, j_node);
    assert_eq!(j_card.tag, None);
}
