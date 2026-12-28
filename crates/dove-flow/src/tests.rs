use std::collections::BTreeMap;

use super::*;
use crate::ports::{find, infer};

const DEFAULT: &str = include_str!("../tests/fixtures/default.dove-flow");
const REVERSE: &str = include_str!("../tests/fixtures/reverse-engineering.dove-flow");
const RESEARCH: &str = include_str!("../tests/fixtures/research-build.dove-flow");

fn fixtures() -> [(&'static str, Flow); 3] {
    [DEFAULT, REVERSE, RESEARCH].map(|text| {
        let flow = parse(text).unwrap_or_else(|error| panic!("fixture doesn't parse: {error}"));
        (text, flow)
    })
}

/// Each wire's stored kind is the one its ports make, in its own graph.
fn check_wires(graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>, flow: &str) {
    for wire in &graph.wires {
        let end = |end: &PortRef| {
            let node = graph.node(&end.node).unwrap_or_else(|| panic!("{flow}: {} has no node {}", wire.id, end.node));
            find(&node.kind, swarms, &end.port).unwrap_or_else(|| panic!("{flow}: {} has no port {}.{}", wire.id, end.node, end.port))
        };
        assert_eq!(infer(&end(&wire.from), &end(&wire.to)), Some(wire.kind), "{flow}: {}", wire.id);
    }
}

#[test]
fn fixtures_parse_and_round_trip() {
    for (_, flow) in fixtures() {
        let again = parse(&to_json(&flow)).unwrap();
        assert_eq!(again, flow, "{}", flow.name);
    }
}

#[test]
fn fixture_wires_match_their_ports() {
    for (_, flow) in fixtures() {
        check_wires(&flow.graph, &flow.swarms, &flow.name);
        for swarm in flow.swarms.values() {
            check_wires(&swarm.graph, &flow.swarms, &swarm.name);
        }
    }
}

#[test]
fn fixtures_hold_what_the_slices_test_against() {
    let [(_, default), (_, reverse), (_, research)] = fixtures();
    assert_eq!(default.id.as_str(), BUILTIN_ID);
    assert_eq!(default.talk, TalkMode::Open);
    let lead = default.graph.node(&NodeId::new("lead")).unwrap();
    assert!(matches!(&lead.kind, NodeKind::TeamLead(agent) if agent.tools.mcp == McpGrants::All));

    let summarizer = reverse.graph.node(&NodeId::new("n6")).unwrap().kind.agent().unwrap();
    let only = BTreeMap::from([("ida".to_owned(), McpGrant::Only(["decompile".to_owned(), "get_function".to_owned()].into()))]);
    assert_eq!(summarizer.tools.mcp, McpGrants::Some(only));
    assert_eq!(summarizer.effort, Some(Effort::Low));
    let retry = reverse.graph.wire(&WireId::new("w7")).unwrap();
    assert_eq!((retry.kind, retry.retry), (WireKind::RunsNext, Some(3)));

    let swarm = research.graph.node(&NodeId::new("n3")).unwrap();
    let ports: Vec<String> = ports::ports(&swarm.kind, &research.swarms).into_iter().map(|port| port.id.0).collect();
    assert_eq!(ports, ["start", "task", "talk", "then", "findings"]);
}

#[test]
fn newer_and_foreign_files_are_refused() {
    let newer = DEFAULT.replacen("\"version\": 1", "\"version\": 3", 1);
    assert_eq!(parse(&newer), Err(LoadError::Newer { version: 3 }));
    assert_eq!(LoadError::Newer { version: 3 }.to_string(), "This flow was made by a newer dove (format 3). Update dove to open it.");
    assert_eq!(parse(r#"{"format":"something","version":1}"#), Err(LoadError::NotAFlow));
    assert!(matches!(parse("not json"), Err(LoadError::Json(_))));
}

#[test]
fn ports_connect_by_type() {
    let graph: Graph = parse(REVERSE).unwrap().graph;
    let swarms = BTreeMap::new();
    let at = |node: &str, port: &str| PortRef { node: NodeId::new(node), port: PortId::new(port) };
    // Results can't start an agent; a can-talk loop on one node is allowed.
    assert!(matches!(ports::connect(&graph, &swarms, &at("n3", "result"), &at("n2", "start")), Err(ports::Refusal::Mismatch { .. })));
    assert_eq!(ports::connect(&graph, &swarms, &at("n6", "talk"), &at("n6", "talk")), Ok(WireKind::CanTalk));
    assert_eq!(ports::connect(&graph, &swarms, &at("n6", "hands"), &at("n6", "task")), Ok(WireKind::HandsWorkTo));
    assert_eq!(ports::connect(&graph, &swarms, &at("n3", "then"), &at("n3", "start")), Err(ports::Refusal::SelfWire));
}

#[test]
fn the_default_flow_for_the_bundled_definitions_is_the_fixture() {
    assert_eq!(default_flow(&bundled_definitions(), false), parse(DEFAULT).unwrap());
    assert_eq!(default::bundled(), bundled_definitions());
}

#[test]
fn off_flow_round_trips_as_v1_json_with_empty_graph() {
    let off = off_flow();
    assert_eq!(off.id.as_str(), OFF_ID);
    assert_eq!(off.name, default::OFF_NAME);
    assert_eq!(off.rev, 0);
    assert!(off.graph.nodes.is_empty());
    assert!(off.graph.wires.is_empty());
    assert_eq!(version_of(&off), 1);
    let json = to_json(&off);
    assert!(json.contains("\"version\": 1,"));
    assert_eq!(parse(&json), Ok(off));
}

/// The bundled worker, runner and reviewer as `dove_agent` discovers them.
fn bundled_definitions() -> Vec<Definition> {
    let list = |tools: &[&str]| Some(tools.iter().map(|tool| (*tool).to_owned()).collect());
    [
        (
            "worker",
            "Makes changes in the project: implements features, fixes bugs, refactors, writes tests. Reads, edits, builds and tests; the default agent.",
            list(&["read", "write", "edit", "bash", "search", "files", "graph", "lsp", "build", "service", "web"]),
            true,
        ),
        ("runner", "Reads the code to answer a question about it: where something is, how it works, what uses it. Read-only and quick.", list(&["read", "search", "files", "graph"]), false),
        ("reviewer", "Reviews a diff, a set of files or a worker's report and returns a verdict with concrete issues, each with its location and fix.", list(&["read", "search", "files", "graph", "bash"]), false),
    ]
    .map(|(name, description, tools, mcp)| Definition {
        name: name.into(),
        description: description.into(),
        role: Some(name.into()),
        tools,
        mcp,
    })
    .into()
}

#[test]
fn the_default_flow_adds_a_node_and_wires_per_user_definition() {
    let mut definitions = bundled_definitions();
    definitions.push(Definition {
        name: "ida helper".into(),
        description: "Reads IDA databases.".into(),
        role: None,
        tools: Some(vec!["read".into(), "bash".into(), "debug".into(), "task".into()]),
        mcp: true,
    });
    // A definition named like one of the fixed nodes gets its own id.
    definitions.push(Definition {
        name: "Lead".into(),
        description: "Second opinion.".into(),
        role: Some("lead".into()),
        tools: None,
        mcp: false,
    });
    let flow = default_flow(&definitions, true);
    let ids: Vec<&str> = flow.graph.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["prompt", "lead", "worker", "runner", "reviewer", "ida-helper", "lead-2", "report"]);

    let helper = flow.graph.node(&NodeId::new("ida-helper")).unwrap();
    let NodeKind::Agent(agent) = &helper.kind else { panic!("an agent node") };
    assert_eq!(agent.model, "", "no role: the parent's model");
    assert_eq!(agent.definition.as_deref(), Some("ida helper"));
    assert_eq!(agent.tools.builtin, [Builtin::Terminal].into(), "debug stays the lead's");
    assert_eq!(agent.tools.mcp, McpGrants::All);
    assert!(agent.parent_picks_model);
    let lead = flow.graph.node(&NodeId::new("lead")).unwrap().kind.agent().unwrap();
    assert!(!lead.parent_picks_model, "the lead has no parent");
    let second = flow.graph.node(&NodeId::new("lead-2")).unwrap().kind.agent().unwrap();
    assert_eq!((second.model.as_str(), second.tools.mcp.clone()), ("@lead", McpGrants::default()));

    // The lead hands work to all five; the helper (`task` listed) and the
    // second lead (every tool) hand work on to all five too.
    let hands = |from: &str| -> Vec<&str> {
        flow.graph
            .wires
            .iter()
            .filter(|wire| wire.from.node.as_str() == from && wire.from.port.as_str() == "hands")
            .map(|wire| wire.to.node.as_str())
            .collect()
    };
    let all = ["worker", "runner", "reviewer", "ida-helper", "lead-2"];
    assert_eq!(hands("lead"), all);
    assert!(hands("worker").is_empty(), "the bundled worker has the core tools, no `task`");
    assert_eq!(hands("ida-helper"), all);
    assert_eq!(hands("lead-2"), all, "no tool list: every tool, `task` too");
    assert!(hands("runner").is_empty());
    let errors: Vec<_> = validate(&flow).into_iter().filter(|problem| problem.severity == Severity::Error).collect();
    assert_eq!(errors, []);
    // Laid out as a column with the rest centred on it.
    assert_eq!(flow.graph.node(&NodeId::new("lead-2")).unwrap().at, [560.0, 640.0]);
    assert_eq!(flow.graph.node(&NodeId::new("prompt")).unwrap().at, [0.0, 280.0]);
}

#[test]
fn templates_produce_the_fixtures() {
    for (id, text) in [("reverse-engineering", REVERSE), ("research-build", RESEARCH)] {
        let mut made = templates::template(id).unwrap();
        let fixture = parse(text).unwrap();
        (made.id, made.rev) = (fixture.id.clone(), fixture.rev);
        assert_eq!(made, fixture, "{id}");
    }
}

#[test]
fn unknown_fields_are_ignored_and_a_missing_format_is_refused() {
    let extra = REVERSE.replacen("\"talk\": \"wired\",", "\"talk\": \"wired\", \"futureSetting\": { \"x\": 1 },", 1);
    assert_ne!(extra, REVERSE);
    assert_eq!(parse(&extra).unwrap(), parse(REVERSE).unwrap());
    let unformatted = REVERSE.replacen("\"format\": \"dove-flow\",", "", 1);
    assert_eq!(parse(&unformatted), Err(LoadError::NotAFlow));
    let unversioned = REVERSE.replacen("\"version\": 1,", "", 1);
    assert_eq!(parse(&unversioned), Err(LoadError::NotAFlow));
}

#[test]
fn fixtures_write_byte_stable() {
    for (_, flow) in fixtures() {
        let text = to_json(&flow);
        assert_eq!(to_json(&parse(&text).unwrap()), text, "{}", flow.name);
    }
}

/// One node of every kind (a Swarm placing a swarm with a `findings` result).
fn every_kind() -> (Vec<Node>, BTreeMap<SwarmId, Swarm>) {
    let swarm = Swarm {
        name: "S".into(),
        graph: Graph {
            comments: Vec::new(),
            nodes: vec![Node {
                name: String::new(),
                color: None,
                off: false,
                id: NodeId::new("o"),
                at: [0.0, 0.0],
                kind: NodeKind::SwarmOutput { outputs: vec!["findings".into()] },
            }],
            wires: Vec::new(),
        },
        ..Swarm::default()
    };
    let swarms = BTreeMap::from([(SwarmId::new("s"), swarm)]);
    let agent = AgentNode { role: "A".into(), ..AgentNode::default() };
    let kinds = vec![
        NodeKind::Agent(agent.clone()),
        NodeKind::TeamLead(agent),
        NodeKind::Swarm { swarm: SwarmId::new("s") },
        NodeKind::SwarmInput,
        NodeKind::SwarmOutput { outputs: vec!["findings".into(), "notes".into()] },
        NodeKind::Branch { condition: Condition::Passed },
        NodeKind::Parallel { lanes: 3 },
        NodeKind::WaitForAll { inputs: 2 },
        NodeKind::LoopUntil { condition: Condition::Passed, max_rounds: 3 },
        NodeKind::ask_me_first("Go?"),
        NodeKind::RunCommand { title: "Run".into(), command: "make".into(), timeout_secs: None },
        NodeKind::RunTests { title: "Tests".into(), filter: None, command: None },
        NodeKind::Build { title: "Build".into(), check_only: false },
        NodeKind::Commit { message: CommitMessage::Written, push: false },
        NodeKind::McpTool { title: "Post".into(), server: "slack".into(), tool: "post_message".into(), args: Default::default() },
        NodeKind::OnPrompt,
        NodeKind::OnPrComment { filter: PrCommentFilter::Mentions },
        NodeKind::OnFileSave { pattern: "*.rs".into(), debounce_ms: 1000 },
        NodeKind::OnSchedule { schedule: Schedule::Daily { at: "09:00".into() } },
        NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always }),
        NodeKind::OpenPullRequest { title: String::new(), draft: false },
        NodeKind::OnMerge { branch: None },
        NodeKind::OnIssue { label: Some("bug".into()) },
        NodeKind::Branch { condition: Condition::Judge { question: "Safe?".into(), model: String::new() } },
    ];
    let nodes = kinds
        .into_iter()
        .enumerate()
        .map(|(i, kind)| Node { name: String::new(), color: None, off: false, id: NodeId::new(format!("k{i}")), at: [0.0, 0.0], kind })
        .collect();
    (nodes, swarms)
}

#[test]
fn every_kind_has_the_designed_ports() {
    use ports::PortDir::{In, Out, Side};
    let (nodes, swarms) = every_kind();
    let table: Vec<Vec<(&str, ports::PortDir)>> = vec![
        vec![("start", In), ("task", In), ("inputs", In), ("talk", Side), ("then", Out), ("hands", Out), ("result", Out)],
        vec![("start", In), ("task", In), ("inputs", In), ("talk", Side), ("then", Out), ("hands", Out), ("result", Out)],
        vec![("start", In), ("task", In), ("talk", Side), ("then", Out), ("findings", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("done", In), ("findings", In), ("notes", In)],
        vec![("check", In), ("value", In), ("yes", Out), ("no", Out)],
        vec![("start", In), ("task", In), ("a", Out), ("b", Out), ("c", Out)],
        vec![("a", In), ("b", In), ("then", Out), ("conflict", Out), ("all", Out)],
        vec![("start", In), ("again", In), ("value", In), ("body", Out), ("done", Out), ("gaveUp", Out)],
        vec![("ask", In), ("context", In), ("approved", Out), ("declined", Out)],
        vec![("run", In), ("input", In), ("then", Out), ("failed", Out), ("output", Out)],
        vec![("check", In), ("input", In), ("then", Out), ("passed", Out), ("yes", Out), ("no", Out), ("output", Out)],
        vec![("check", In), ("input", In), ("then", Out), ("passed", Out), ("yes", Out), ("no", Out), ("output", Out)],
        vec![("run", In), ("input", In), ("then", Out), ("failed", Out), ("output", Out)],
        vec![("run", In), ("input", In), ("then", Out), ("failed", Out), ("output", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("report", In), ("results", In)],
        vec![("open", In), ("changes", In), ("then", Out), ("failed", Out), ("url", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("then", Out), ("task", Out)],
        vec![("check", In), ("value", In), ("yes", Out), ("no", Out), ("reason", Out)],
    ];
    assert_eq!(nodes.len(), table.len());
    for (node, expected) in nodes.iter().zip(table) {
        let found: Vec<(String, ports::PortDir)> =
            ports::ports(&node.kind, &swarms).into_iter().map(|port| (port.id.0, port.dir)).collect();
        let expected: Vec<(String, ports::PortDir)> = expected.into_iter().map(|(id, dir)| (id.to_owned(), dir)).collect();
        assert_eq!(found, expected, "{:?}", node.kind);
    }
}

/// What joining an output of type `out` to an input of type `into` makes,
/// as the design's table says.
fn designed(out: ports::PortType, into: ports::PortType) -> Option<WireKind> {
    use ports::PortType::*;
    match (out, into) {
        (Exec, Exec) => Some(WireKind::RunsNext),
        (Work | Delegate, Task) => Some(WireKind::HandsWorkTo),
        (Data, Data) => Some(WireKind::Results),
        (Talk, Talk) => Some(WireKind::CanTalk),
        _ => None,
    }
}

#[test]
fn the_full_connect_matrix() {
    use ports::{PortDir, Refusal};
    let (nodes, swarms) = every_kind();
    let graph = Graph { comments: Vec::new(), nodes: nodes.clone(), wires: Vec::new() };
    let mut checked = 0;
    for a in &nodes {
        for b in &nodes {
            for out in ports::ports(&a.kind, &swarms).into_iter().filter(|port| port.dir != PortDir::In) {
                for into in ports::ports(&b.kind, &swarms).into_iter().filter(|port| port.dir != PortDir::Out) {
                    let from = PortRef { node: a.id.clone(), port: out.id.clone() };
                    let to = PortRef { node: b.id.clone(), port: into.id.clone() };
                    let got = ports::connect(&graph, &swarms, &from, &to);
                    let sides = (out.dir == PortDir::Side) == (into.dir == PortDir::Side);
                    let expected = match designed(out.ty, into.ty).filter(|_| sides) {
                        None => Err(Refusal::Mismatch { from: out.label.clone(), to: into.label.clone() }),
                        Some(kind) if a.id == b.id && !matches!(kind, WireKind::CanTalk | WireKind::HandsWorkTo) => Err(Refusal::SelfWire),
                        Some(kind) => Ok(kind),
                    };
                    assert_eq!(got, expected, "{}.{} → {}.{}", a.id, out.id, b.id, into.id);
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 2583, "every out × in pair of every kind");

    // One-wire inputs refuse a second wire; multi inputs, task and exec inputs take more.
    let mut wired = graph.clone();
    let at = |node: &str, port: &str| PortRef { node: NodeId::new(node), port: PortId::new(port) };
    wired.wires.push(Wire {
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
        id: WireId::new("w1"),
        kind: WireKind::Results,
        from: at("k0", "result"),
        to: at("k5", "value"),
        retry: None,
    });
    assert_eq!(ports::connect(&wired, &swarms, &at("k1", "result"), &at("k5", "value")), Err(Refusal::Taken { port: "value".into() }));
    wired.wires.push(Wire {
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
        id: WireId::new("w2"),
        kind: WireKind::Results,
        from: at("k0", "result"),
        to: at("k19", "results"),
        retry: None,
    });
    assert_eq!(ports::connect(&wired, &swarms, &at("k1", "result"), &at("k19", "results")), Ok(WireKind::Results));
    wired.wires.push(Wire {
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
        id: WireId::new("w3"),
        kind: WireKind::RunsNext,
        from: at("k15", "then"),
        to: at("k0", "start"),
        retry: None,
    });
    assert_eq!(ports::connect(&wired, &swarms, &at("k16", "then"), &at("k0", "start")), Ok(WireKind::RunsNext));
    assert_eq!(
        ports::connect(&wired, &swarms, &at("k9", "nope"), &at("k0", "start")),
        Err(Refusal::MissingPort { node: "k9".into(), port: "nope".into() })
    );
    assert_eq!(ports::connect(&wired, &swarms, &at("zz", "then"), &at("k0", "start")), Err(Refusal::MissingNode("zz".into())));
}

#[test]
fn only_a_flow_with_a_newer_node_is_written_as_newer() {
    let mut flow = parse(DEFAULT).unwrap();
    assert_eq!(version_of(&flow), 1, "dove 0.1.2 still opens it");
    assert!(to_json(&flow).contains("\"version\": 1,"));
    flow.graph.nodes.push(Node::new(NodeId::new("merged"), [0., 0.], NodeKind::OnMerge { branch: None }));
    let text = to_json(&flow);
    assert!(text.contains("\"version\": 2,"), "dove 0.1.2 says it's newer, not damaged");
    assert_eq!(parse(&text), Ok(flow));
    // In a team's graph too.
    let (_, mut research) = fixtures().into_iter().find(|(_, flow)| !flow.swarms.is_empty()).unwrap();
    assert_eq!(version_of(&research), 1);
    let team = research.swarms.values_mut().next().unwrap();
    team.graph.nodes.push(Node::new(NodeId::new("pr"), [0., 0.], NodeKind::OpenPullRequest { title: String::new(), draft: false }));
    assert_eq!(version_of(&research), 2);
}

#[test]
fn wait_for_all_conflict_port_is_optional_and_backwards_compatible() {
    let wait_ports = ports::ports(&NodeKind::WaitForAll { inputs: 2 }, &BTreeMap::new());
    let conflict = wait_ports.iter().find(|port| port.id.as_str() == "conflict").expect("WaitForAll has conflict port");
    assert_eq!(conflict.dir, ports::PortDir::Out);
    assert_eq!(conflict.ty, ports::PortType::Exec);
    assert!(conflict.optional, "conflict output must be optional for backwards compatibility");

    // Existing fixture using WaitForAll without `conflict` wired validates cleanly with zero errors/W01.
    let research = parse(RESEARCH).unwrap();
    let problems = validate(&research);
    assert!(
        problems.iter().all(|problem| problem.severity != Severity::Error && problem.code != "W01"),
        "existing WaitForAll flow must remain valid without conflict port wired: {problems:#?}"
    );

    // Wiring `WaitForAll.conflict -> resolver.start` validates cleanly as `RunsNext`.
    let raw = serde_json::json!({
        "format": "dove-flow",
        "version": 1,
        "id": "0193c2e4-0000-7000-8000-000000000897",
        "name": "Conflict route",
        "limits": { "budget": 5.0, "maxAgents": 4, "maxDepth": 2 },
        "talk": "wired",
        "graph": {
            "nodes": [
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
                { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "limits": { "ownWorktree": true } },
                { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "limits": { "ownWorktree": true } },
                { "id": "w", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
                { "id": "res", "at": [0, 0], "kind": "agent", "role": "Resolver" },
                { "id": "ok", "at": [0, 0], "kind": "agent", "role": "Finalizer" },
                { "id": "r", "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" }
            ],
            "wires": [
                { "id": "w1", "kind": "runsNext", "from": { "node": "p", "port": "then" }, "to": { "node": "par", "port": "start" } },
                { "id": "w2", "kind": "handsWorkTo", "from": { "node": "p", "port": "task" }, "to": { "node": "par", "port": "task" } },
                { "id": "w3", "kind": "handsWorkTo", "from": { "node": "par", "port": "a" }, "to": { "node": "a", "port": "task" } },
                { "id": "w4", "kind": "handsWorkTo", "from": { "node": "par", "port": "b" }, "to": { "node": "b", "port": "task" } },
                { "id": "w5", "kind": "results", "from": { "node": "a", "port": "result" }, "to": { "node": "w", "port": "a" } },
                { "id": "w6", "kind": "results", "from": { "node": "b", "port": "result" }, "to": { "node": "w", "port": "b" } },
                { "id": "w7", "kind": "runsNext", "from": { "node": "w", "port": "then" }, "to": { "node": "ok", "port": "start" } },
                { "id": "w8", "kind": "results", "from": { "node": "w", "port": "all" }, "to": { "node": "ok", "port": "inputs" } },
                { "id": "w9", "kind": "runsNext", "from": { "node": "w", "port": "conflict" }, "to": { "node": "res", "port": "start" } },
                { "id": "w10", "kind": "results", "from": { "node": "w", "port": "all" }, "to": { "node": "res", "port": "inputs" } },
                { "id": "w11", "kind": "runsNext", "from": { "node": "ok", "port": "then" }, "to": { "node": "r", "port": "report" } },
                { "id": "w12", "kind": "runsNext", "from": { "node": "res", "port": "then" }, "to": { "node": "r", "port": "report" } }
            ]
        }
    });
    let flow = parse(&raw.to_string()).unwrap();
    let problems = validate(&flow);
    assert!(problems.is_empty(), "WaitForAll.conflict flow should validate with zero errors/warnings: {problems:#?}");
}

#[test]
fn wait_for_all_then_and_conflict_are_mutually_exclusive_for_reconvergence_and_v06() {
    // 1. Reconverging `WaitForAll.then` and `WaitForAll.conflict` on a downstream
    //    `RunsNext` target (`post.start`) must not emit a false `W08` warning.
    let mut flow = parse(
        &serde_json::json!({
            "format": "dove-flow",
            "version": 1,
            "id": "0193c2e4-0000-7000-8000-000000000898",
            "name": "Exclusive conflict reconverge",
            "limits": { "budget": 5.0, "maxAgents": 4, "maxDepth": 2 },
            "talk": "wired",
            "graph": {
                "nodes": [
                    { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                    { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
                    { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "limits": { "ownWorktree": true } },
                    { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "limits": { "ownWorktree": true } },
                    { "id": "w", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
                    { "id": "ok", "at": [0, 0], "kind": "agent", "role": "Finalizer" },
                    { "id": "res", "at": [0, 0], "kind": "agent", "role": "Resolver" },
                    { "id": "post", "at": [0, 0], "kind": "agent", "role": "Auditor" },
                    { "id": "r", "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" }
                ],
                "wires": [
                    { "id": "w1", "kind": "runsNext", "from": { "node": "p", "port": "then" }, "to": { "node": "par", "port": "start" } },
                    { "id": "w2", "kind": "handsWorkTo", "from": { "node": "p", "port": "task" }, "to": { "node": "par", "port": "task" } },
                    { "id": "w3", "kind": "handsWorkTo", "from": { "node": "par", "port": "a" }, "to": { "node": "a", "port": "task" } },
                    { "id": "w4", "kind": "handsWorkTo", "from": { "node": "par", "port": "b" }, "to": { "node": "b", "port": "task" } },
                    { "id": "w5", "kind": "results", "from": { "node": "a", "port": "result" }, "to": { "node": "w", "port": "a" } },
                    { "id": "w6", "kind": "results", "from": { "node": "b", "port": "result" }, "to": { "node": "w", "port": "b" } },
                    { "id": "w7", "kind": "runsNext", "from": { "node": "w", "port": "then" }, "to": { "node": "ok", "port": "start" } },
                    { "id": "w7d", "kind": "results", "from": { "node": "w", "port": "all" }, "to": { "node": "ok", "port": "inputs" } },
                    { "id": "w8", "kind": "runsNext", "from": { "node": "w", "port": "conflict" }, "to": { "node": "res", "port": "start" } },
                    { "id": "w8d", "kind": "results", "from": { "node": "w", "port": "all" }, "to": { "node": "res", "port": "inputs" } },
                    { "id": "w9", "kind": "runsNext", "from": { "node": "ok", "port": "then" }, "to": { "node": "post", "port": "start" } },
                    { "id": "w10", "kind": "runsNext", "from": { "node": "res", "port": "then" }, "to": { "node": "post", "port": "start" } },
                    { "id": "w10d", "kind": "results", "from": { "node": "w", "port": "all" }, "to": { "node": "post", "port": "inputs" } },
                    { "id": "w11", "kind": "runsNext", "from": { "node": "post", "port": "then" }, "to": { "node": "r", "port": "report" } }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let problems = validate(&flow);
    assert!(problems.is_empty(), "mutually exclusive WaitForAll.then/conflict reconverging must have zero problems: {problems:#?}");

    // 2. Feeding both `WaitForAll.then` and `WaitForAll.conflict` into a downstream
    //    `WaitForAll` (`w2`) is a provable deadlock and must trigger blocking V06.
    flow.graph.nodes.retain(|n| n.id.as_str() != "post");
    flow.graph.nodes.push(Node::new(NodeId::new("w2"), [0.0, 0.0], NodeKind::WaitForAll { inputs: 2 }));
    flow.graph.wires.retain(|w| !matches!(w.id.as_str(), "w9" | "w10" | "w10d" | "w11"));
    flow.graph.wires.push(Wire::new(
        WireId::new("w9"),
        WireKind::Results,
        PortRef { node: NodeId::new("ok"), port: PortId::new("result") },
        PortRef { node: NodeId::new("w2"), port: PortId::new("a") },
    ));
    flow.graph.wires.push(Wire::new(
        WireId::new("w10"),
        WireKind::Results,
        PortRef { node: NodeId::new("res"), port: PortId::new("result") },
        PortRef { node: NodeId::new("w2"), port: PortId::new("b") },
    ));
    flow.graph.wires.push(Wire::new(
        WireId::new("w11"),
        WireKind::RunsNext,
        PortRef { node: NodeId::new("w2"), port: PortId::new("then") },
        PortRef { node: NodeId::new("r"), port: PortId::new("report") },
    ));
    let report = crate::verify::verify_flow(&flow, crate::verify::VerifyPolicy::default());
    assert!(
        report.has_blocking_violations(&flow),
        "WaitForAll.then and WaitForAll.conflict feeding downstream WaitForAll must trigger V06: {:?}",
        report.violations
    );
}
