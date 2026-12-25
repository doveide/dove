use std::collections::{BTreeMap, BTreeSet};

use dove_flow::model::{
    AgentNode, Condition, Flow, Graph, Node, NodeId, NodeKind, PortId, PortRef, ReportNode, SwarmId, Wire, WireId, WireKind,
};
use dove_flow::ports::{self, PortDir};

use super::*;
use core::prelude::v1::test;

const RESEARCH: &str = include_str!("../../../../dove-flow/tests/fixtures/research-build.dove-flow");
const REVERSE: &str = include_str!("../../../../dove-flow/tests/fixtures/reverse-engineering.dove-flow");

fn size(_: &Flow, _: &Node) -> [f32; 2] {
    [168., 100.]
}

/// xorshift64*: deterministic, so a failing seed reproduces.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next() % n as u64) as usize }
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn agent(role: &str) -> AgentNode {
    AgentNode { role: role.to_owned(), purpose: format!("{role} things"), ..AgentNode::default() }
}

fn random_kind(rng: &mut Rng, n: usize) -> NodeKind {
    match rng.below(9) {
        0 => NodeKind::Agent(agent(&format!("Agent {n}"))),
        1 => NodeKind::TeamLead(agent(&format!("Lead {n}"))),
        2 => NodeKind::Branch { condition: Condition::Passed },
        3 => NodeKind::Parallel { lanes: 2 + rng.below(2) as u8 },
        4 => NodeKind::WaitForAll { inputs: 2 },
        5 => NodeKind::RunTests { title: format!("Tests {n}"), filter: None, command: None },
        6 => NodeKind::RunCommand { title: format!("Run {n}"), command: "make".into(), timeout_secs: None },
        7 => NodeKind::OnPrompt,
        _ => NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
    }
}

/// Wires between random compatible ports of `graph`'s nodes.
fn random_wires(rng: &mut Rng, flow: &Flow, graph: &mut Graph, count: usize, ids: &mut Ids) {
    for _ in 0..count * 4 {
        if graph.wires.len() >= count || graph.nodes.len() < 2 {
            break;
        }
        let from = &graph.nodes[rng.below(graph.nodes.len())];
        let to = &graph.nodes[rng.below(graph.nodes.len())];
        let outs: Vec<_> = ports::ports(&from.kind, &flow.swarms).into_iter().filter(|p| p.dir != PortDir::In).collect();
        let ins: Vec<_> = ports::ports(&to.kind, &flow.swarms).into_iter().filter(|p| p.dir != PortDir::Out).collect();
        if outs.is_empty() || ins.is_empty() {
            continue;
        }
        let from = PortRef { node: from.id.clone(), port: outs[rng.below(outs.len())].id.clone() };
        let to = PortRef { node: to.id.clone(), port: ins[rng.below(ins.len())].id.clone() };
        if let Ok(kind) = ports::connect(graph, &flow.swarms, &from, &to) {
            graph.wires.push(Wire {
                after_limit: Default::default(),
                ask: None,
                via: Vec::new(),
                id: ids.wire(),
                kind,
                from,
                to,
                retry: None,
            });
        }
    }
}

fn random_flow(rng: &mut Rng) -> Flow {
    let mut flow: Flow = dove_flow::parse(RESEARCH).unwrap();
    flow.graph = Graph::default();
    let mut ids = Ids::for_flow(&flow);
    let count = 3 + rng.below(8);
    let mut graph = Graph::default();
    for n in 0..count {
        graph.nodes.push(Node {
            name: String::new(),
            color: None,
            off: false,
            id: ids.node(),
            at: [rng.below(900) as f32, rng.below(700) as f32],
            kind: random_kind(rng, n),
        });
    }
    // Sometimes a swarm placed at the top level.
    if rng.chance(50) {
        graph.nodes.push(Node {
            name: String::new(),
            color: None,
            off: false,
            id: ids.node(),
            at: [400., 400.],
            kind: NodeKind::Swarm { swarm: SwarmId::new("research") },
        });
    }
    let extra = rng.below(count);
    random_wires(rng, &flow, &mut graph, count + extra, &mut ids);
    flow.graph = graph;
    flow
}

fn random_subset(rng: &mut Rng, graph: &Graph) -> BTreeSet<NodeId> {
    graph.nodes.iter().filter(|_| rng.chance(40)).map(|node| node.id.clone()).collect()
}

fn random_edit(rng: &mut Rng, flow: &Flow, ids: &mut Ids) -> Option<Edit> {
    let scope: Vec<NodeId> = Vec::new();
    let graph = &flow.graph;
    Some(match rng.below(10) {
        0 => {
            let node = Node { name: String::new(), color: None, off: false, id: ids.node(), at: [10., 20.], kind: random_kind(rng, 99) };
            let mut scratch = flow.clone();
            scratch.graph.nodes.push(node.clone());
            let mut grown = scratch.graph.clone();
            let before = grown.wires.len();
            random_wires(rng, &scratch, &mut grown, before + 2, ids);
            let wires = grown.wires[before..].to_vec();
            Edit::add(flow, &scope, vec![node], wires)
        }
        1 => {
            let wires: BTreeSet<WireId> = graph.wires.iter().filter(|_| rng.chance(30)).map(|wire| wire.id.clone()).collect();
            Edit::remove(flow, &scope, &random_subset(rng, graph), &wires)?
        }
        2 => Edit::Move {
            scope,
            moves: graph
                .nodes
                .iter()
                .filter(|_| rng.chance(50))
                .map(|node| (node.id.clone(), node.at, [node.at[0] + 8., node.at[1] - 16.]))
                .collect(),
        },
        3 => {
            let node = graph.nodes.get(rng.below(graph.nodes.len()))?;
            Edit::SetNode { scope, node: node.id.clone(), before: node.kind.clone(), after: random_kind(rng, 7) }
        }
        4 => {
            let wire = graph.wires.get(rng.below(graph.wires.len()))?;
            Edit::SetWire { scope, before: wire.clone(), after: Wire { retry: Some(3), ..wire.clone() } }
        }
        5 => {
            let before = FlowMeta::of(flow);
            let mut after = before.clone();
            after.name = "Renamed".into();
            after.limits.max_agents = 7;
            Edit::SetFlow { before, after }
        }
        6 => make_swarm(flow, &scope, &random_subset(rng, graph), rng.chance(50), ids, size).ok()?.0,
        7 => {
            let swarm = graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::Swarm { .. }))?;
            ungroup(flow, &scope, &swarm.id, ids, size)?.0
        }
        8 => {
            let fragment = Fragment::copy(flow, &scope, &random_subset(rng, graph))?;
            fragment.paste(flow, &scope, [500., 500.], ids).0
        }
        _ => {
            let first = random_edit(rng, flow, ids)?;
            let mut after_first = flow.clone();
            first.apply(&mut after_first);
            let id = SwarmId::new("extra");
            let put =
                Edit::PutSwarm { before: after_first.swarms.get(&id).cloned(), after: after_first.swarms.values().next().cloned(), id };
            Edit::Batch(vec![first, put])
        }
    })
}

#[test]
fn every_edit_is_undone_by_its_inverse() {
    let mut tried = 0;
    for seed in 1..=400u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let start = random_flow(&mut rng);
        let mut flow = start.clone();
        let mut ids = Ids::for_flow(&flow);
        // A short random history, then every step undone in reverse.
        let mut applied = Vec::new();
        for _ in 0..6 {
            let Some(edit) = random_edit(&mut rng, &flow, &mut ids) else { continue };
            let before = flow.clone();
            edit.apply(&mut flow);
            let after = flow.clone();
            edit.inverse().apply(&mut flow);
            assert_eq!(flow, before, "seed {seed}: inverse of {edit:#?}");
            edit.apply(&mut flow);
            assert_eq!(flow, after, "seed {seed}: redo of {edit:#?}");
            applied.push(edit);
            tried += 1;
        }
        for edit in applied.iter().rev() {
            edit.inverse().apply(&mut flow);
        }
        assert_eq!(flow, start, "seed {seed}: undoing the whole history");
    }
    assert!(tried > 1000, "only {tried} edits were tried");
}

/// A graph with ids replaced by positions, so two graphs made with
/// different ids compare by shape.
fn shape(graph: &Graph, rename_port: &BTreeMap<&str, &str>) -> (BTreeSet<String>, BTreeSet<String>) {
    let at = |id: &NodeId| graph.node(id).map(|node| format!("{:?}", node.at)).unwrap_or_default();
    let port = |port: &str| rename_port.get(port).copied().unwrap_or(port).to_owned();
    let nodes = graph
        .nodes
        .iter()
        .map(|node| {
            let mut kind = node.kind.clone();
            if let NodeKind::SwarmOutput { outputs } = &mut kind {
                for output in outputs.iter_mut() {
                    *output = port(output);
                }
            }
            format!("{:?} {}", node.at, serde_json::to_string(&kind).unwrap())
        })
        .collect();
    let wires = graph
        .wires
        .iter()
        .map(|wire| {
            format!(
                "{:?} {}.{} -> {}.{}",
                wire.kind,
                at(&wire.from.node),
                port(wire.from.port.as_str()),
                at(&wire.to.node),
                port(wire.to.port.as_str())
            )
        })
        .collect();
    (nodes, wires)
}

#[test]
fn making_a_swarm_of_an_ungrouped_swarm_gives_back_the_fixture_form() {
    let fixture: Flow = dove_flow::parse(RESEARCH).unwrap();
    for (swarm_node, swarm, output) in [("n3", "research", "findings"), ("n4", "build", "result")] {
        let mut flow = fixture.clone();
        let mut ids = Ids::for_flow(&flow);
        let (ungrouped, inner) = ungroup(&flow, &[], &NodeId::new(swarm_node), &mut ids, size).unwrap();
        ungrouped.apply(&mut flow);
        assert!(!flow.swarms.contains_key(&SwarmId::new(swarm)), "{swarm}: its definition went with its only node");
        assert_eq!(inner.len(), 3);

        // Without a new Lead (as a new team is made) it's the fixture's form.
        let (made, node) = make_swarm(&flow, &[], &inner, false, &mut ids, size).unwrap();
        made.apply(&mut flow);
        let NodeKind::Swarm { swarm: made_id } = &flow.graph.node(&node).unwrap().kind else { panic!("not a swarm node") };
        let made_def = &flow.swarms[made_id];
        let saved = &fixture.swarms[&SwarmId::new(swarm)];
        // The output is named after its source port; the fixture's user renamed it.
        let rename = BTreeMap::from([(output, "result")]);
        assert_eq!(shape(&made_def.graph, &BTreeMap::new()), shape(&saved.graph, &rename), "{swarm}");

        // Outside, the swarm node is wired as the original was.
        let outside = |flow: &Flow, node: &str| -> BTreeSet<String> {
            flow.graph
                .wires
                .iter()
                .filter(|wire| wire.from.node.as_str() == node || wire.to.node.as_str() == node)
                .map(|wire| {
                    let end = |end: &PortRef| {
                        if end.node.as_str() == node {
                            format!("SWARM.{}", rename.get(end.port.as_str()).copied().unwrap_or(end.port.as_str()))
                        } else {
                            format!("{}.{}", end.node, end.port)
                        }
                    };
                    format!("{:?} {} -> {}", wire.kind, end(&wire.from), end(&wire.to))
                })
                .collect()
        };
        assert_eq!(outside(&flow, node.as_str()), outside(&fixture, swarm_node), "{swarm}");

        // And all of it undoes.
        made.inverse().apply(&mut flow);
        ungrouped.inverse().apply(&mut flow);
        assert_eq!(flow, fixture);
    }
}

#[test]
fn a_new_lead_takes_the_teams_work_and_asks_its_agents() {
    let flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let mut ids = Ids::for_flow(&flow);
    let pick = |ids: &[&str]| ids.iter().map(|id| NodeId::new(*id)).collect::<BTreeSet<_>>();
    // C++ Agent, Run tests, IDA Agent and its Summarizer: two get work from the Orchestrator.
    let team = pick(&["n3", "n4", "n5", "n6"]);
    // Without a Lead that's two ways in.
    let refusal = make_swarm(&flow, &[], &team, false, &mut ids, size).unwrap_err();
    assert_eq!(refusal.0, "A team needs one way in: ‘C++ Agent’ and ‘IDA Agent’ both get work from outside.");
    // Triggers stay outside.
    assert!(make_swarm(&flow, &[], &pick(&["n1", "n2"]), true, &mut ids, size).unwrap_err().0.contains("triggers stay outside"));
    // IDA Agent's can-talk wire with C++ Agent would leave the team.
    assert!(
        make_swarm(&flow, &[], &pick(&["n5", "n6"]), true, &mut ids, size).unwrap_err().0.contains("Only the team's lead talks outside it")
    );

    let (edit, node) = make_swarm(&flow, &[], &team, true, &mut ids, size).unwrap();
    let mut made = flow.clone();
    edit.apply(&mut made);
    let NodeKind::Swarm { swarm } = &made.graph.node(&node).unwrap().kind else { panic!("not a swarm node") };
    let def = &made.swarms[swarm];
    assert_eq!(def.name, "C++ Agent team");
    let leads: Vec<&Node> = def.graph.nodes.iter().filter(|node| matches!(node.kind, NodeKind::TeamLead(_))).collect();
    assert_eq!(leads.len(), 1);
    let lead = leads[0];
    let NodeKind::TeamLead(agent) = &lead.kind else { unreachable!() };
    assert_eq!(agent.role, "Lead");
    assert_eq!(agent.returns.as_ref().map(|returns| returns.name.as_str()), Some("result"));
    let id_of = |kind: fn(&NodeKind) -> bool| def.graph.nodes.iter().find(|node| kind(&node.kind)).unwrap().id.clone();
    let (input, output) = (id_of(|kind| matches!(kind, NodeKind::SwarmInput)), id_of(|kind| matches!(kind, NodeKind::SwarmOutput { .. })));
    let wires: BTreeSet<String> = def
        .graph
        .wires
        .iter()
        .filter(|wire| wire.from.node == lead.id || wire.to.node == lead.id || wire.to.node == output)
        .map(|wire| {
            let end = |end: &PortRef| {
                let name = if end.node == lead.id {
                    "LEAD"
                } else if end.node == input {
                    "IN"
                } else if end.node == output {
                    "OUT"
                } else {
                    end.node.as_str()
                };
                format!("{name}.{}", end.port)
            };
            format!("{:?}{} {} -> {}", wire.kind, if wire.ask.is_some() { " ask" } else { "" }, end(&wire.from), end(&wire.to))
        })
        .collect();
    let expected: BTreeSet<String> = [
        "RunsNext IN.then -> LEAD.start",
        "HandsWorkTo IN.task -> LEAD.task",
        "HandsWorkTo ask LEAD.hands -> n3.task",
        "HandsWorkTo ask LEAD.hands -> n5.task",
        "HandsWorkTo ask LEAD.hands -> n6.task",
        "RunsNext LEAD.then -> OUT.done",
        "Results LEAD.result -> OUT.result",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(wires, expected);
    // Outside: the Orchestrator hands the team its work once; the answer goes to Report.
    let into_team: Vec<&Wire> = made.graph.wires.iter().filter(|wire| wire.to.node == node).collect();
    assert_eq!(into_team.len(), 1, "{into_team:#?}");
    assert_eq!((into_team[0].from.node.as_str(), into_team[0].to.port.as_str()), ("n2", "task"));
    assert!(
        made.graph
            .wires
            .iter()
            .any(|wire| wire.from == PortRef { node: node.clone(), port: PortId::new("result") } && wire.to.node.as_str() == "n7")
    );
    // And it runs as the fixture did: no error the fixture didn't have.
    let errors = |flow: &Flow| -> Vec<String> {
        dove_flow::validate(flow)
            .into_iter()
            .filter(|problem| problem.severity == dove_flow::Severity::Error)
            .map(|problem| problem.message)
            .collect()
    };
    let before = errors(&flow);
    let new: Vec<String> = errors(&made).into_iter().filter(|message| !before.contains(message)).collect();
    assert!(new.is_empty(), "{new:#?}");
    // A second team's Lead gets its own name.
    assert_eq!(free_role(&made, "Lead"), "Lead 2");
}

#[test]
fn pasted_nodes_get_fresh_ids_and_keep_their_wires() {
    let flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let mut ids = Ids::for_flow(&flow);
    let picked = BTreeSet::from([NodeId::new("n3"), NodeId::new("n4")]);
    let fragment = Fragment::copy(&flow, &[], &picked).unwrap();
    // Through the clipboard's text.
    let fragment = Fragment::parse(&fragment.to_json()).unwrap();
    assert_eq!(fragment.nodes.len(), 2);
    // C++ → Tests and the retry back.
    assert_eq!(fragment.wires.len(), 2);
    let (edit, pasted) = fragment.paste(&flow, &[], [100., 900.], &mut ids);
    let mut after = flow.clone();
    edit.apply(&mut after);
    assert_eq!(after.graph.nodes.len(), flow.graph.nodes.len() + 2);
    assert_eq!(after.graph.wires.len(), flow.graph.wires.len() + 2);
    assert!(pasted.iter().all(|id| flow.graph.node(id).is_none()), "fresh ids");
    let mut placed: Vec<_> = pasted.iter().map(|id| after.graph.node(id).unwrap().at).collect();
    placed.sort_by(|a, b| a[0].total_cmp(&b[0]));
    assert_eq!(placed, vec![[100., 900.], [298., 900.]]);
    // A retry survives the copy.
    assert!(after.graph.wires.iter().any(|wire| wire.retry == Some(3) && pasted.contains(&wire.to.node)));
    assert!(Fragment::parse("{\"format\":\"something-else\",\"nodes\":[]}").is_none());
}

#[test]
fn ids_are_never_reused() {
    let flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let mut ids = Ids::for_flow(&flow);
    assert_eq!(ids.node().as_str(), "n8");
    assert_eq!(ids.node().as_str(), "n9");
    assert_eq!(ids.wire().as_str(), "w13");
    let research: Flow = dove_flow::parse(RESEARCH).unwrap();
    // Swarms' inner ids count too (`s5`, `b5`, `v6`).
    let mut ids = Ids::for_flow(&research);
    assert_eq!(ids.node().as_str(), "n8");
    assert_eq!(ids.wire().as_str(), "w12");
    assert_eq!(swarm_id(&research, "Research").as_str(), "research-2");
    assert_eq!(swarm_id(&research, "Docs  reader!").as_str(), "docs-reader");
}

#[test]
fn scopes_reach_into_swarms() {
    let flow: Flow = dove_flow::parse(RESEARCH).unwrap();
    assert_eq!(graph(&flow, &[]).unwrap().nodes.len(), 7);
    let inner = graph(&flow, &[NodeId::new("n3")]).unwrap();
    assert_eq!(inner.nodes.len(), 5);
    assert_eq!(scope_swarm(&flow, &[NodeId::new("n4")]).unwrap().as_str(), "build");
    assert!(graph(&flow, &[NodeId::new("n2")]).is_none(), "Parallel places no swarm");
    let mut flow = flow;
    let edit = Edit::Move { scope: vec![NodeId::new("n3")], moves: vec![(NodeId::new("s2"), [216., 80.], [0., 0.])] };
    edit.apply(&mut flow);
    assert_eq!(flow.swarms[&SwarmId::new("research")].graph.node(&NodeId::new("s2")).unwrap().at, [0., 0.]);
}

#[test]
fn a_team_keeps_a_retry_inside_or_isnt_made() {
    // The design's "Reverse a function" with its Enough? check between
    // Reverser and Coder, whose "no" sends Analyst back to try again.
    let mut flow = dove_flow::gallery::gallery("reverse-a-function").unwrap();
    let end = |node: &str, port: &str| PortRef { node: NodeId::new(node), port: PortId::new(port) };
    let condition = Condition::Judge { question: "Complete enough to rewrite?".into(), model: String::new() };
    flow.graph
        .nodes
        .push(Node { name: "Enough?".into(), ..Node::new(NodeId::new("enough"), [600., 120.], NodeKind::Branch { condition }) });
    flow.graph.wires.retain(|wire| !(wire.from.node.as_str() == "reverser" && wire.from.port.as_str() == "then"));
    flow.graph.wires.extend([
        Wire::new(WireId::new("e1"), WireKind::RunsNext, end("reverser", "then"), end("enough", "check")),
        Wire::new(WireId::new("e2"), WireKind::Results, end("reverser", "result"), end("enough", "value")),
        Wire::new(WireId::new("e3"), WireKind::RunsNext, end("enough", "yes"), end("coder", "start")),
        Wire { retry: Some(2), ..Wire::new(WireId::new("e4"), WireKind::RunsNext, end("enough", "no"), end("analyst", "start")) },
    ]);
    let mut ids = Ids::for_flow(&flow);
    let pick = |ids: &[&str]| ids.iter().map(|id| NodeId::new(*id)).collect::<BTreeSet<_>>();
    // Enough?'s "no" goes back to Analyst to try again: without Enough? the
    // team would be that retry's target, which no flow can run.
    let refusal = make_swarm(&flow, &[], &pick(&["analyst", "reverser"]), true, &mut ids, size).unwrap_err();
    assert_eq!(refusal.0, "‘Enough?’ goes back to ‘Analyst’ to try again; put ‘Enough?’ in the team too, or leave ‘Analyst’ out.");
    // With it, the loop is inside and the flow stays valid.
    let (edit, _) = make_swarm(&flow, &[], &pick(&["analyst", "reverser", "enough"]), true, &mut ids, size).unwrap();
    let mut made = flow.clone();
    edit.apply(&mut made);
    let errors: Vec<_> = dove_flow::validate(&made).into_iter().filter(|problem| problem.severity == dove_flow::Severity::Error).collect();
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn copies_and_taking_apart_keep_every_setting() {
    use dove_flow::model::{AfterLimit, Ask, NodeColor};
    let mut flow: Flow = dove_flow::parse(REVERSE).unwrap();
    let coder = flow.graph.nodes.iter_mut().find(|node| node.id.as_str() == "n3").unwrap();
    coder.name = "Safe?".into();
    coder.color = Some(NodeColor::Pink);
    coder.off = true;
    let back = flow.graph.wires.iter_mut().find(|wire| wire.id.as_str() == "w7").unwrap();
    back.after_limit = AfterLimit::GoOn;
    back.via = vec![[500., 300.]];
    let picked = BTreeSet::from([NodeId::new("n3"), NodeId::new("n4")]);
    let fragment = Fragment::copy(&flow, &[], &picked).unwrap();
    let (edit, pasted) = fragment.paste(&flow, &[], [412., 448.], &mut Ids::for_flow(&flow));
    let mut after = flow.clone();
    edit.apply(&mut after);
    let copy = pasted.iter().filter_map(|id| after.graph.node(id)).find(|node| node.name == "Safe?").expect("the name is copied");
    assert_eq!((copy.color, copy.off), (Some(NodeColor::Pink), true));
    let wire = after.graph.wires.iter().find(|wire| wire.retry == Some(3) && pasted.contains(&wire.to.node)).unwrap();
    assert_eq!(wire.after_limit, AfterLimit::GoOn);
    // Its bend moved with the nodes, 300 down.
    assert_eq!(wire.via, vec![[500., 600.]]);

    let mut research: Flow = dove_flow::parse(RESEARCH).unwrap();
    let team = research.swarms.get_mut(&SwarmId::new("research")).unwrap();
    let member = team.graph.nodes.iter_mut().find(|node| node.id.as_str() == "s3").unwrap();
    member.name = "Scout".into();
    member.off = true;
    team.graph.wires.iter_mut().find(|wire| wire.id.as_str() == "v2").unwrap().ask =
        Some(Ask { purpose: "Check".into(), max: 2, both_ways: true });
    let (edit, _) = ungroup(&research, &[], &NodeId::new("n3"), &mut Ids::for_flow(&research), size).unwrap();
    edit.apply(&mut research);
    let member = research.graph.node(&NodeId::new("s3")).unwrap();
    assert_eq!((member.name.as_str(), member.off), ("Scout", true));
    let asks = research
        .graph
        .wires
        .iter()
        .find(|wire| wire.from.node.as_str() == "s2" && wire.to.node.as_str() == "s3")
        .and_then(|wire| wire.ask.clone());
    assert_eq!(asks, Some(Ask { purpose: "Check".into(), max: 2, both_ways: true }));
}

#[test]
fn dropped_agents_get_names_of_their_own_and_the_name_field_renames_them() {
    const BLANK: &str = include_str!("../../../../dove-flow/tests/fixtures/templates/blank.dove-flow");
    let mut flow: Flow = dove_flow::parse(BLANK).unwrap();
    let names = |flow: &Flow| -> Vec<String> {
        dove_flow::validate(flow).into_iter().filter(|problem| problem.code == "F11").map(|problem| problem.message).collect()
    };
    assert!(names(&flow).is_empty(), "{:#?}", names(&flow));
    // Three Agents dropped from Nodes.
    let mut ids = Ids::for_flow(&flow);
    let mut dropped = Vec::new();
    for _ in 0..3 {
        let kind = with_free_role(&flow, super::super::palette::new_kind("agent").unwrap());
        let id = ids.node();
        flow.graph.nodes.push(Node::new(id.clone(), [0., 0.], kind));
        dropped.push(id);
    }
    let roles =
        |flow: &Flow| -> Vec<String> { dropped.iter().map(|id| flow.graph.node(id).unwrap().kind.agent().unwrap().role.clone()).collect() };
    assert_eq!(roles(&flow), ["Agent", "Agent 2", "Agent 3"]);
    assert!(names(&flow).is_empty(), "{:#?}", names(&flow));

    // Agents all called "Agent" (as a flow saved before could have them):
    // naming them in the right panel names who they are.
    for id in &dropped {
        set_name(flow.graph.nodes.iter_mut().find(|node| node.id == *id).unwrap(), "Agent".into());
    }
    assert_eq!(names(&flow), ["Three agents are called ‘Agent’. Agents address each other by name."]);
    for (id, name) in dropped.iter().zip(["Planner", "Worker A", "Reviewer"]) {
        set_name(flow.graph.nodes.iter_mut().find(|node| node.id == *id).unwrap(), name.into());
    }
    assert!(names(&flow).is_empty(), "{:#?}", names(&flow));
    assert_eq!(roles(&flow), ["Planner", "Worker A", "Reviewer"]);
    // Saved and run as that name: the role, with no second name beside it.
    let saved = dove_flow::parse(&dove_flow::to_json(&flow)).unwrap();
    for (id, name) in dropped.iter().zip(["Planner", "Worker A", "Reviewer"]) {
        let node = saved.graph.node(id).unwrap();
        assert_eq!((node.name.as_str(), node.kind.agent().unwrap().role.as_str()), ("", name));
    }

    // Any other node's name stays its label.
    let mut command = Node::new(ids.node(), [0., 0.], super::super::palette::new_kind("command").unwrap());
    set_name(&mut command, "Lint".into());
    assert_eq!(command.name, "Lint");
}

#[test]
fn tidy_arranges_overlapping_tall_cards_and_undoes_in_one_step() {
    use super::super::geometry;
    let mut flow: Flow = dove_flow::parse(REVERSE).unwrap();
    // Pile every node on top of the origin and add a bent wire dot.
    for node in &mut flow.graph.nodes {
        node.at = [12., 12.];
    }
    flow.graph.wires[0].via = vec![[120., 40.], [240., 80.]];
    let messy = flow.clone();

    let edit = tidy(&flow, &[], geometry::card_size).expect("messy graph should tidy");
    edit.apply(&mut flow);

    // Every wire's manual bend was cleared and no two cards overlap.
    assert!(flow.graph.wires.iter().all(|wire| wire.via.is_empty()));
    let rects: Vec<geometry::Rect> = flow
        .graph
        .nodes
        .iter()
        .map(|node| {
            let [w, h] = geometry::card_size(&flow, node);
            geometry::Rect { x: node.at[0], y: node.at[1], w, h }
        })
        .collect();
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            assert!(!rects[i].intersects(&rects[j]), "cards {i} and {j} overlap: {:?} vs {:?}", rects[i], rects[j]);
        }
    }

    // Running tidy a second time is a no-op (doesn't add an empty undo step).
    assert!(tidy(&flow, &[], geometry::card_size).is_none());

    // One undo restores every node position and manual wire waypoint identically.
    edit.inverse().apply(&mut flow);
    assert_eq!(flow, messy);
}

#[test]
fn tidy_inside_a_team_lays_out_lead_and_members_without_overlap() {
    use super::super::geometry;
    let mut flow: Flow = dove_flow::parse(RESEARCH).unwrap();
    let scope = vec![NodeId::new("n3")];
    let team_id = scope_swarm(&flow, &scope).unwrap();
    for node in &mut flow.swarms.get_mut(&team_id).unwrap().graph.nodes {
        node.at = [0., 0.];
    }
    let messy = flow.clone();

    let edit = tidy(&flow, &scope, geometry::card_size).expect("messy team should tidy");
    edit.apply(&mut flow);

    let team_graph = &flow.swarms[&team_id].graph;
    let rects: Vec<geometry::Rect> = team_graph
        .nodes
        .iter()
        .map(|node| {
            let [w, h] = geometry::card_size(&flow, node);
            geometry::Rect { x: node.at[0], y: node.at[1], w, h }
        })
        .collect();
    for i in 0..rects.len() {
        for j in (i + 1)..rects.len() {
            assert!(!rects[i].intersects(&rects[j]), "team cards {i} and {j} overlap: {:?} vs {:?}", rects[i], rects[j]);
        }
    }
    assert!(tidy(&flow, &scope, geometry::card_size).is_none());

    edit.inverse().apply(&mut flow);
    assert_eq!(flow, messy);
}
