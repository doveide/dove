use super::*;
use crate::model::Condition;
use crate::{
    model::{AgentLimits, FlowId, FlowLimits, McpGrants, PortId, PortRef, ReportNode, ReportWhen, TalkMode, ToolGrants},
    parse,
    templates::{TEMPLATES, template},
};
use serde_json::Map;

const DEFAULT: &str = include_str!("../../tests/fixtures/default.dove-flow");
const REVERSE: &str = include_str!("../../tests/fixtures/reverse-engineering.dove-flow");
const RESEARCH: &str = include_str!("../../tests/fixtures/research-build.dove-flow");

// A small graph language: nodes by id and kind, wires as `node.port` pairs
// whose kind follows from their ports.

fn agent(role: &str) -> NodeKind {
    NodeKind::Agent(AgentNode { role: role.into(), purpose: format!("{role} does its part."), ..AgentNode::default() })
}

fn lead(role: &str) -> NodeKind {
    NodeKind::TeamLead(AgentNode { role: role.into(), purpose: format!("{role} leads."), ..AgentNode::default() })
}

fn with(kind: NodeKind, change: impl FnOnce(&mut AgentNode)) -> NodeKind {
    match kind {
        NodeKind::Agent(mut agent) => {
            change(&mut agent);
            NodeKind::Agent(agent)
        }
        NodeKind::TeamLead(mut agent) => {
            change(&mut agent);
            NodeKind::TeamLead(agent)
        }
        other => other,
    }
}

fn report() -> NodeKind {
    NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always })
}

fn n(id: &str, kind: NodeKind) -> Node {
    Node { name: String::new(), color: None, off: false, id: NodeId::new(id), at: [0.0, 0.0], kind }
}

fn end(text: &str) -> PortRef {
    let (node, port) = text.split_once('.').unwrap();
    PortRef { node: NodeId::new(node), port: PortId::new(port) }
}

fn graph(nodes: Vec<Node>, wires: &[(&str, &str)], swarms: &BTreeMap<SwarmId, Swarm>) -> Graph {
    let mut graph = Graph { comments: Vec::new(), nodes, wires: Vec::new() };
    for (i, (from, to)) in wires.iter().enumerate() {
        let (from, to) = (end(from), end(to));
        let port = |end: &PortRef| ports::find(&graph.node(&end.node).unwrap().kind, swarms, &end.port);
        let kind = match (port(&from), port(&to)) {
            (Some(out), Some(into)) => ports::infer(&out, &into).unwrap_or(WireKind::RunsNext),
            _ => WireKind::RunsNext,
        };
        graph.wires.push(Wire {
            after_limit: Default::default(),
            ask: None,
            via: Vec::new(),
            id: WireId::new(format!("w{}", i + 1)),
            kind,
            from,
            to,
            retry: None,
        });
    }
    graph
}

fn make(nodes: Vec<Node>, wires: &[(&str, &str)]) -> Flow {
    Flow {
        id: FlowId::new("test"),
        name: "Test".into(),
        summary: String::new(),
        rev: 0,
        limits: FlowLimits { budget: Some(10.0), max_agents: 32, max_depth: 2, on_budget: Default::default() },
        talk: TalkMode::Wired,
        graph: graph(nodes, wires, &BTreeMap::new()),
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

/// On prompt → Lead → Report: valid, no warnings.
fn base() -> Flow {
    make(
        vec![n("p", NodeKind::OnPrompt), n("lead", lead("Lead")), n("r", report())],
        &[("p.then", "lead.start"), ("p.task", "lead.task"), ("lead.then", "r.report")],
    )
}

/// `base` plus `nodes` and `wires`.
fn grow(nodes: Vec<Node>, wires: &[(&str, &str)]) -> Flow {
    let mut all = vec![n("p", NodeKind::OnPrompt), n("lead", lead("Lead")), n("r", report())];
    all.extend(nodes);
    let mut links = vec![("p.then", "lead.start"), ("p.task", "lead.task"), ("lead.then", "r.report")];
    links.extend_from_slice(wires);
    make(all, &links)
}

fn node_at(id: &str) -> Target {
    Target::Node { scope: None, node: NodeId::new(id) }
}

fn wire_at(id: &str) -> Target {
    Target::Wire { scope: None, wire: WireId::new(id) }
}

/// The one problem `code` of `flow`.
fn one(flow: &Flow, code: &str) -> Problem {
    let found: Vec<Problem> = validate(flow).into_iter().filter(|problem| problem.code == code).collect();
    assert_eq!(found.len(), 1, "{code}: {found:#?}\nall: {:#?}", validate(flow));
    found.into_iter().next().unwrap()
}

fn none(flow: &Flow, code: &str) {
    let found: Vec<Problem> = validate(flow).into_iter().filter(|problem| problem.code == code).collect();
    assert!(found.is_empty(), "{code}: {found:#?}");
}

fn assert_problem(problem: &Problem, severity: Severity, at: &[Target], message: &str) {
    assert_eq!(problem.message, message);
    assert_eq!(problem.severity, severity, "{message}");
    assert_eq!(problem.at, at, "{message}");
}

#[test]
fn the_base_flow_is_valid_without_warnings() {
    assert_eq!(validate(&base()), []);
    assert_eq!(entry_agent(&base()), Some(NodeId::new("lead")));
}

#[test]
fn f01_a_flow_needs_a_trigger() {
    let flow = make(vec![n("lead", lead("Lead")), n("r", report())], &[("lead.then", "r.report")]);
    let problem = one(&flow, "F01");
    assert_problem(&problem, Severity::Error, &[Target::Flow], "Add a trigger (On prompt, On PR comment…) so the flow can start.");
    assert_eq!(chat_problem(&flow), None, "no trigger is F01's");
}

#[test]
fn f02_trigger_only_flows_are_valid_but_cant_run_a_chat() {
    for trigger in [
        NodeKind::OnPrComment { filter: PrCommentFilter::Mentions },
        NodeKind::OnFileSave { pattern: "**/*.rs".into(), debounce_ms: 1000 },
        NodeKind::OnSchedule { schedule: Schedule::Weekdays { at: "08:30".into() } },
    ] {
        let mut flow = base();
        flow.graph.nodes[0].kind = trigger;
        assert_eq!(validate(&flow), [], "{:?}", flow.graph.nodes[0].kind);
        let problem = chat_problem(&flow).expect("the chip refuses it");
        assert_eq!(problem.code, "F02");
        assert_problem(&problem, Severity::Error, &[Target::Flow], "This flow has no On prompt, so a chat can't run it.");
    }
    assert_eq!(chat_problem(&base()), None);
    // A PR trigger beside On prompt: chats and PR comments both run it.
    let both = grow(vec![n("pr", NodeKind::OnPrComment { filter: PrCommentFilter::Any })], &[("pr.task", "lead.task")]);
    assert_eq!(chat_problem(&both), None);
    assert!(validate(&both).iter().all(|problem| problem.code != "F02"));
}

#[test]
fn f03_one_on_prompt_per_graph() {
    let flow = grow(vec![n("p2", NodeKind::OnPrompt)], &[("p2.then", "r.report")]);
    let problem = one(&flow, "F03");
    assert_problem(&problem, Severity::Error, &[node_at("p"), node_at("p2")], "Only one On prompt per flow; join paths with Parallel.");
}

#[test]
fn f04_every_node_runs() {
    let flow = grow(
        vec![n("docs", agent("Docs reader")), n("tests", NodeKind::RunTests { title: "Tests".into(), filter: None, command: None })],
        &[("docs.then", "tests.check")],
    );
    let problems: Vec<Problem> = validate(&flow).into_iter().filter(|problem| problem.code == "F04").collect();
    assert_eq!(problems.len(), 2, "{problems:#?}");
    assert_problem(&problems[0], Severity::Error, &[node_at("docs")], "‘Docs reader’ never runs: nothing starts it or hands it work.");
    assert_problem(&problems[1], Severity::Error, &[node_at("tests")], "‘Tests’ never runs: nothing starts it or hands it work.");
    // Results alone don't start an agent.
    let flow = grow(vec![n("docs", agent("Docs reader"))], &[("lead.result", "docs.inputs")]);
    assert_eq!(one(&flow, "F04").at, [node_at("docs")]);
    // But they fire Wait for all, and reach Report.
    none(&crate::parse(RESEARCH).unwrap(), "F04");
}

#[test]
fn f05_wires_fit_their_ports() {
    let mut flow = grow(vec![n("a", agent("Coder"))], &[("lead.hands", "a.task"), ("lead.result", "a.start")]);
    flow.graph.wires[4].kind = WireKind::Results;
    let problem = one(&flow, "F05");
    assert_problem(
        &problem,
        Severity::Error,
        &[wire_at("w5")],
        "A results wire can't end at ‘start’. Connect it to an input that takes results.",
    );

    // The right input, the wrong output.
    let mut flow = grow(vec![n("a", agent("Coder"))], &[("lead.hands", "a.task"), ("lead.then", "a.inputs")]);
    flow.graph.wires[4].kind = WireKind::Results;
    assert_eq!(one(&flow, "F05").message, "A results wire can't start at ‘when done’. Connect it from an output that gives results.");

    // A port the node doesn't have, a node that isn't there.
    let mut flow = base();
    flow.graph.wires[2].to.port = PortId::new("finish");
    assert_eq!(one(&flow, "F05").message, "A wire leads to ‘finish’, which ‘Report to you’ doesn't have. Remove it.");
    let mut flow = base();
    flow.graph.wires[2].to.node = NodeId::new("gone");
    assert_eq!(one(&flow, "F05").message, "A wire leads to a node that isn't there. Remove it.");

    // A data input that takes one wire.
    let branch = NodeKind::Branch { condition: Condition::Passed };
    let flow = grow(
        vec![n("a", agent("Coder")), n("b", branch)],
        &[("lead.hands", "a.task"), ("lead.result", "b.value"), ("a.result", "b.value"), ("r.report", "b.check")],
    );
    let problem = validate(&flow).into_iter().find(|problem| problem.code == "F05" && problem.message.contains("one wire")).unwrap();
    assert_problem(
        &problem,
        Severity::Error,
        &[node_at("b"), wire_at("w5"), wire_at("w6")],
        "‘value’ of ‘Check’ takes one wire; remove the others.",
    );

    // Its own results.
    let flow = grow(vec![], &[("lead.result", "lead.inputs")]);
    assert_eq!(one(&flow, "F05").message, "‘Lead’ can't take its own results.");
}

/// Builder → Tester → back to Builder.
fn builder_tester() -> Flow {
    make(
        vec![n("p", NodeKind::OnPrompt), n("b", agent("Builder")), n("t", agent("Tester")), n("r", report())],
        &[
            ("p.then", "b.start"),
            ("p.task", "b.task"),
            ("b.then", "t.start"),
            ("b.result", "t.inputs"),
            ("t.then", "b.start"),
            ("t.then", "r.report"),
        ],
    )
}

#[test]
fn f06_runs_next_circles_go_through_loop_until_or_a_retry() {
    let flow = builder_tester();
    let problem = one(&flow, "F06");
    assert_problem(
        &problem,
        Severity::Error,
        &[node_at("b"), node_at("t"), wire_at("w3"), wire_at("w5")],
        "These run each other in a circle: Builder → Tester → Builder. Route it through Loop until, or make the wire back a retry.",
    );

    let mut retried = builder_tester();
    retried.graph.wires[4].retry = Some(3);
    assert_eq!(validate(&retried), []);

    // Through Loop until: start → body → Builder → again.
    let looped = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("l", NodeKind::LoopUntil { condition: Condition::Passed, max_rounds: 5 }),
            n("b", agent("Builder")),
            n("r", report()),
        ],
        &[
            ("p.then", "l.start"),
            ("l.body", "b.start"),
            ("p.task", "b.task"),
            ("b.then", "l.again"),
            ("l.done", "r.report"),
            ("l.gaveUp", "r.report"),
        ],
    );
    assert_eq!(validate(&looped), []);

    // A node running itself.
    let mut own = base();
    own.graph.wires.push(Wire {
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
        id: WireId::new("w9"),
        kind: WireKind::RunsNext,
        from: end("lead.then"),
        to: end("lead.start"),
        retry: None,
    });
    assert_eq!(
        one(&own, "F06").message.split(':').nth(1).unwrap(),
        " Lead → Lead. Route it through Loop until, or make the wire back a retry."
    );

    // Work the flow hands on counts too: Parallel's lane back into an agent that starts it.
    let lanes = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("par", NodeKind::Parallel { lanes: 2 }),
            n("a", agent("A")),
            n("b", agent("B")),
            n("r", report()),
        ],
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "a.task"),
            ("par.b", "b.task"),
            ("a.then", "par.start"),
            ("b.then", "r.report"),
        ],
    );
    assert_eq!(
        one(&lanes, "F06").message.split(':').nth(1).unwrap(),
        " Parallel → A → Parallel. Route it through Loop until, or make the wire back a retry."
    );
}

#[test]
fn f07_counts_in_range_and_retries_only_back_into_an_agent() {
    for retry in [0, 11] {
        let mut flow = builder_tester();
        flow.graph.wires[4].retry = Some(retry);
        assert_problem(&one(&flow, "F07"), Severity::Error, &[wire_at("w5")], "A retry needs ‘up to’ (1–10 times).");
    }
    let mut flow = builder_tester();
    flow.graph.wires[4].retry = Some(10);
    none(&flow, "F07");

    // A forward wire isn't a retry.
    let mut forward = base();
    forward.graph.wires[0].retry = Some(2);
    assert_problem(&one(&forward, "F07"), Severity::Error, &[wire_at("w1")], "Only a wire back into an agent's ‘start’ can retry.");
    // Nor is one into a tool node.
    let tests = NodeKind::RunTests { title: "Tests".into(), filter: None, command: None };
    let mut tool = grow(vec![n("t", tests)], &[("lead.then", "t.check"), ("t.no", "t.check"), ("t.yes", "r.report")]);
    tool.graph.wires[4].retry = Some(1);
    assert!(validate(&tool).iter().any(|problem| problem.message == "Only a wire back into an agent's ‘start’ can retry."));

    let looped = |rounds| {
        make(
            vec![
                n("p", NodeKind::OnPrompt),
                n("l", NodeKind::LoopUntil { condition: Condition::Passed, max_rounds: rounds }),
                n("b", agent("Builder")),
                n("r", report()),
            ],
            &[
                ("p.then", "l.start"),
                ("l.body", "b.start"),
                ("p.task", "b.task"),
                ("b.then", "l.again"),
                ("l.done", "r.report"),
                ("l.gaveUp", "r.report"),
            ],
        )
    };
    assert_problem(&one(&looped(0), "F07"), Severity::Error, &[node_at("l")], "Loop until needs ‘at most’ (1–20 rounds).");
    assert_eq!(one(&looped(21), "F07").message, "Loop until needs ‘at most’ (1–20 rounds).");
    none(&looped(20), "F07");

    let mut budget = base();
    budget.limits.budget = Some(0.0);
    assert_problem(&one(&budget, "F07"), Severity::Error, &[Target::Flow], "A budget needs an amount above $0.");
    let task = grow(vec![], &[]);
    let mut task = task;
    task.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.limits.budget_per_task = Some(-1.0));
    assert_problem(&one(&task, "F07"), Severity::Error, &[node_at("lead")], "A budget needs an amount above $0.");
}

#[test]
fn f08_an_agent_gets_work() {
    // Wait for all starts the Synthesizer, but nothing hands it work or results.
    let flow = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("par", NodeKind::Parallel { lanes: 2 }),
            n("a", agent("Researcher")),
            n("b", agent("Builder")),
            n("w", NodeKind::WaitForAll { inputs: 2 }),
            n("s", agent("Synthesizer")),
            n("r", report()),
        ],
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "a.task"),
            ("par.b", "b.task"),
            ("a.result", "w.a"),
            ("b.result", "w.b"),
            ("w.then", "s.start"),
            ("s.then", "r.report"),
        ],
    );
    assert_problem(
        &one(&flow, "F08"),
        Severity::Error,
        &[node_at("s")],
        "‘Synthesizer’ gets no work: wire its task from a trigger or another agent.",
    );
    let mut fixed = flow.clone();
    let swarms = BTreeMap::new();
    fixed.graph = graph(
        fixed.graph.nodes.clone(),
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "a.task"),
            ("par.b", "b.task"),
            ("a.result", "w.a"),
            ("b.result", "w.b"),
            ("w.then", "s.start"),
            ("w.all", "s.inputs"),
            ("s.then", "r.report"),
        ],
        &swarms,
    );
    assert_eq!(validate(&fixed), []);
}

#[test]
fn f09_delegated_or_run_by_the_flow() {
    let flow = make(
        vec![n("p", NodeKind::OnPrompt), n("o", lead("Orchestrator")), n("ida", agent("IDA Agent")), n("r", report())],
        &[("p.then", "o.start"), ("p.task", "o.task"), ("o.hands", "ida.task"), ("o.then", "ida.start"), ("ida.then", "r.report")],
    );
    assert_problem(
        &one(&flow, "F09"),
        Severity::Error,
        &[node_at("ida")],
        "‘IDA Agent’ gets work from Orchestrator and from the flow. Pick one.",
    );
    // A retry back into a delegated agent doesn't count, nor does handing work to itself.
    let reverse = crate::parse(REVERSE).unwrap();
    none(&reverse, "F09");
    none(&crate::parse(DEFAULT).unwrap(), "F09");
}

#[test]
fn f10_a_delegation_target_has_a_purpose() {
    let summarizer = with(agent("Summarizer"), |agent| agent.purpose = "  ".into());
    let flow = grow(vec![n("ida", agent("IDA Agent")), n("s", summarizer)], &[("lead.hands", "ida.task"), ("ida.hands", "s.task")]);
    assert_problem(
        &one(&flow, "F10"),
        Severity::Error,
        &[node_at("s")],
        "‘Summarizer’ has no purpose. IDA Agent reads it to decide when to hand it work.",
    );
    let both = grow(
        vec![n("ida", agent("IDA Agent")), n("s", with(agent("Summarizer"), |agent| agent.purpose.clear()))],
        &[("lead.hands", "ida.task"), ("ida.hands", "s.task"), ("lead.hands", "s.task")],
    );
    assert_eq!(one(&both, "F10").message, "‘Summarizer’ has no purpose. IDA Agent and Lead read it to decide when to hand it work.");
    // The flow's own agents need none.
    let mut quiet = base();
    quiet.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.purpose.clear());
    assert_eq!(validate(&quiet), []);
}

#[test]
fn f11_names_are_unique_and_not_reserved() {
    let flow = grow(vec![n("a", agent("Worker")), n("b", agent(" worker "))], &[("lead.hands", "a.task"), ("lead.hands", "b.task")]);
    assert_problem(
        &one(&flow, "F11"),
        Severity::Error,
        &[node_at("a"), node_at("b")],
        "Two agents are called ‘Worker’. Agents address each other by name.",
    );
    let three = grow(vec![n("a", agent("Lead")), n("b", agent("LEAD"))], &[("lead.hands", "a.task"), ("lead.hands", "b.task")]);
    assert_eq!(one(&three, "F11").message, "Three agents are called ‘Lead’. Agents address each other by name.");

    let reserved = grow(vec![n("a", agent("Parent"))], &[("lead.hands", "a.task")]);
    assert_problem(
        &one(&reserved, "F11"),
        Severity::Error,
        &[node_at("a")],
        "‘Parent’ is taken: agents write @parent, @children and @all to reach each other. Pick another name.",
    );
    let flock = grow(vec![n("a", agent("Flock"))], &[("lead.hands", "a.task")]);
    assert_eq!(one(&flock, "F11").message, "Only the agent that answers you can be called ‘Flock’. Pick another name.");
    let mut entry = base();
    entry.graph.nodes[1].kind = lead("Flock");
    assert_eq!(validate(&entry), []);
    let mut nameless = base();
    nameless.graph.nodes[1].kind = lead("");
    assert_eq!(one(&nameless, "F11").message, "An agent has no name. Agents address each other by name.");
}

/// Orchestrator → IDA Agent → Summarizer → Namer.
fn chain(max_depth: u8) -> Flow {
    let mut flow = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("o", lead("Orchestrator")),
            n("ida", agent("IDA Agent")),
            n("s", agent("Summarizer")),
            n("x", agent("Namer")),
            n("r", report()),
        ],
        &[
            ("p.then", "o.start"),
            ("p.task", "o.task"),
            ("o.hands", "ida.task"),
            ("ida.hands", "s.task"),
            ("s.hands", "x.task"),
            ("o.then", "r.report"),
        ],
    );
    flow.limits.max_depth = max_depth;
    flow
}

#[test]
fn f12_delegation_fits_the_depth() {
    assert_problem(
        &one(&chain(2), "F12"),
        Severity::Error,
        &[node_at("x")],
        "Hands work 3 levels deep (Orchestrator → IDA Agent → Summarizer → Namer); this flow allows 2. Raise max nesting depth or flatten it.",
    );
    assert_eq!(one(&chain(1), "F12").at, [node_at("s"), node_at("x")]);
    none(&chain(3), "F12");

    // Handing work to more copies of itself is cut off at run time.
    let own = grow(vec![n("w", agent("Worker"))], &[("lead.hands", "w.task"), ("w.hands", "w.task")]);
    none(&own, "F12");
    // A circle between two agents counts once.
    let circle =
        grow(vec![n("a", agent("A")), n("b", agent("B"))], &[("lead.hands", "a.task"), ("a.hands", "b.task"), ("b.hands", "a.task")]);
    none(&circle, "F12");

    // Swarms nest: the flow runs the swarm (its lead at 1), whose researcher
    // hands work on to a third level.
    let mut swarms = BTreeMap::new();
    let inner = graph(
        vec![
            n("s1", NodeKind::SwarmInput),
            n("s2", lead("Research lead")),
            n("s3", agent("Researcher")),
            n("s4", agent("Note taker")),
            n("s5", NodeKind::SwarmOutput { outputs: vec!["findings".into()] }),
        ],
        &[("s1.task", "s2.task"), ("s2.hands", "s3.task"), ("s3.hands", "s4.task"), ("s2.result", "s5.findings"), ("s2.then", "s5.done")],
        &swarms,
    );
    swarms.insert(SwarmId::new("research"), Swarm { name: "Research swarm".into(), graph: inner, ..Swarm::default() });
    let mut nested = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("par", NodeKind::Parallel { lanes: 2 }),
            n("sw", NodeKind::Swarm { swarm: SwarmId::new("research") }),
            n("b", agent("Builder")),
            n("r", report()),
        ],
        &[],
    );
    nested.swarms = swarms;
    nested.graph = graph(
        nested.graph.nodes.clone(),
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "sw.task"),
            ("par.b", "b.task"),
            ("sw.then", "r.report"),
            ("b.then", "r.report"),
        ],
        &nested.swarms,
    );
    let problem = one(&nested, "F12");
    assert_eq!(
        problem.message,
        "Hands work 3 levels deep (Research lead → Researcher → Note taker); this flow allows 2. Raise max nesting depth or flatten it."
    );
    assert_eq!(problem.at, [Target::Node { scope: Some(SwarmId::new("research")), node: NodeId::new("s4") }]);
    nested.limits.max_depth = 3;
    none(&nested, "F12");
}

#[test]
fn f13_copies_fit_max_agents() {
    let summarizer = with(agent("Summarizer"), |agent| agent.limits.copies = 12);
    let mut flow = grow(vec![n("s", summarizer)], &[("lead.hands", "s.task")]);
    flow.limits.max_agents = 8;
    assert_problem(
        &one(&flow, "F13"),
        Severity::Error,
        &[node_at("s")],
        "Summarizer can run 12 copies but the flow allows 8 agents at once.",
    );
    flow.limits.max_agents = 12;
    none(&flow, "F13");
    let mut zero = base();
    zero.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.limits.copies = 0);
    assert_eq!(one(&zero, "F13").message, "‘Lead’ runs no copies; set copies at once to 1 or more.");
    let mut many = base();
    many.limits.max_agents = 100;
    many.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.limits.copies = 65);
    assert_eq!(one(&many, "F13").message, "‘Lead’ can run at most 64 copies at once.");
    let mut none_at_once = base();
    none_at_once.limits.max_agents = 0;
    assert_problem(
        &one(&none_at_once, "F13"),
        Severity::Error,
        &[Target::Flow],
        "The flow allows no agents at once; set max agents to 1 or more.",
    );
}

#[test]
fn f14_on_prompt_reaches_one_agent_first() {
    let flow = make(
        vec![n("p", NodeKind::OnPrompt), n("a", agent("Coder")), n("b", agent("Writer")), n("r", report())],
        &[("p.then", "a.start"), ("p.task", "b.task"), ("p.task", "a.task"), ("a.then", "r.report"), ("b.then", "r.report")],
    );
    assert_problem(
        &one(&flow, "F14"),
        Severity::Error,
        &[node_at("p"), node_at("a"), node_at("b")],
        "On prompt starts two agents and nothing waits for them all; only one can answer you. Start them from one then pin and wire their thens into one node.",
    );
    assert_eq!(entry_agent(&flow), None);
    // Through a tool node first is still one entry agent.
    let build = NodeKind::Build { title: "Build".into(), check_only: true };
    let pre = flow_with_build(build);
    assert_eq!(entry_agent(&pre), Some(NodeId::new("a")));
    none(&pre, "F14");
    // One then pin into both, and a Judge that waits for both (139811 "At the
    // same time"): the Judge's answer is the one.
    let both = |judged: bool| {
        let mut wires =
            vec![("p.then", "a.start"), ("p.then", "b.start"), ("p.task", "a.task"), ("p.task", "b.task"), ("a.then", "j.start")];
        if judged {
            wires.push(("b.then", "j.start"));
        }
        make(vec![n("p", NodeKind::OnPrompt), n("a", agent("Answer A")), n("b", agent("Answer B")), n("j", agent("Judge"))], &wires)
    };
    none(&both(true), "F14");
    assert_eq!(entry_agent(&both(true)), None, "the conductor runs both");
    // Only one of them goes on to the Judge: nothing waits for the other.
    one(&both(false), "F14");
}

fn flow_with_build(build: NodeKind) -> Flow {
    make(
        vec![n("p", NodeKind::OnPrompt), n("b", build), n("a", agent("Coder")), n("r", report())],
        &[("p.then", "b.check"), ("b.yes", "a.start"), ("b.no", "a.start"), ("p.task", "a.task"), ("a.then", "r.report")],
    )
}

#[test]
fn f15_a_swarm_has_one_input_and_an_output() {
    let mut flow = make(
        vec![n("p", NodeKind::OnPrompt), n("sw", NodeKind::Swarm { swarm: SwarmId::new("s") }), n("r", report())],
        &[("p.task", "sw.task"), ("sw.then", "r.report")],
    );
    flow.swarms.insert(
        SwarmId::new("s"),
        Swarm { name: "Research swarm".into(), graph: graph(vec![n("x", agent("Researcher"))], &[], &BTreeMap::new()), ..Swarm::default() },
    );
    let problems: Vec<Problem> = validate(&flow).into_iter().filter(|problem| problem.code == "F15").collect();
    let messages: Vec<&str> = problems.iter().map(|problem| problem.message.as_str()).collect();
    assert_eq!(messages, ["‘Research swarm’ has no Swarm input.", "‘Research swarm’ has no Swarm output."]);
    assert_eq!(problems[0].at, [node_at("sw")]);

    let mut missing = base();
    missing.graph.nodes.push(n("sw", NodeKind::Swarm { swarm: SwarmId::new("gone") }));
    assert_eq!(one(&missing, "F15").message, "This swarm's definition is missing from the flow. Remove it.");

    let mut outside = base();
    outside.graph.nodes.push(n("in", NodeKind::SwarmInput));
    assert_eq!(one(&outside, "F15").message, "Swarm input only works inside a swarm.");

    let mut itself = flow.clone();
    itself.swarms.get_mut(&SwarmId::new("s")).unwrap().graph.nodes.push(n("again", NodeKind::Swarm { swarm: SwarmId::new("s") }));
    assert!(validate(&itself).iter().any(|problem| problem.code == "F15" && problem.message == "‘Research swarm’ contains itself."));
}

#[test]
fn f16_triggers_are_set_up() {
    let trigger = |kind: NodeKind| {
        let mut flow = base();
        flow.graph.nodes.push(n("t", kind));
        flow.graph.wires.push(Wire {
            after_limit: Default::default(),
            ask: None,
            via: Vec::new(),
            id: WireId::new("w9"),
            kind: WireKind::RunsNext,
            from: end("t.then"),
            to: end("r.report"),
            retry: None,
        });
        flow
    };
    let save = trigger(NodeKind::OnFileSave { pattern: " ".into(), debounce_ms: 500 });
    assert_problem(&one(&save, "F16"), Severity::Error, &[node_at("t")], "On file save needs a pattern.");
    for at in ["25:00", "9", "12:5", "ab:cd", ""] {
        let schedule = trigger(NodeKind::OnSchedule { schedule: Schedule::Daily { at: at.into() } });
        assert_eq!(one(&schedule, "F16").message, "On schedule needs a time.", "{at}");
    }
    for at in ["09:30", "9:30", "23:59", "00:00"] {
        none(&trigger(NodeKind::OnSchedule { schedule: Schedule::Weekdays { at: at.into() } }), "F16");
    }
    let every = trigger(NodeKind::OnSchedule { schedule: Schedule::EveryMinutes { minutes: 0 } });
    assert_eq!(one(&every, "F16").message, "On schedule needs a number of minutes.");
    let label = trigger(NodeKind::OnPrComment { filter: PrCommentFilter::Label { label: String::new() } });
    assert_eq!(one(&label, "F16").message, "On PR comment needs a label.");
    none(&trigger(NodeKind::OnPrComment { filter: PrCommentFilter::Mentions }), "F16");
}

#[test]
fn f17_mcp_calls_have_their_arguments() {
    let args = |pairs: &[(&str, serde_json::Value)]| pairs.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect();
    let post = NodeKind::McpTool {
        title: String::new(),
        server: "slack".into(),
        tool: "post_message".into(),
        args: args(&[("channel", "".into()), ("text", "{summary}".into())]),
    };
    let flow = grow(vec![n("m", post)], &[("lead.then", "m.run"), ("m.failed", "r.report"), ("m.then", "r.report")]);
    assert_problem(&one(&flow, "F17"), Severity::Error, &[node_at("m")], "Slack · post_message needs a channel.");

    let mut destinations = base();
    let destination = |enabled| Destination {
        server: "linear".into(),
        tool: "create_issue".into(),
        args: args(&[("team", "ENG".into()), ("issue_title", serde_json::Value::Null)]),
        content: crate::model::ReportContent::Full,
        enabled,
        when: None,
    };
    destinations.graph.nodes[2].kind =
        NodeKind::ReportToYou(ReportNode { chat: true, destinations: vec![destination(true)], when: ReportWhen::Always });
    assert_problem(&one(&destinations, "F17"), Severity::Error, &[node_at("r")], "Linear · create_issue needs an issue title.");
    destinations.graph.nodes[2].kind =
        NodeKind::ReportToYou(ReportNode { chat: true, destinations: vec![destination(false)], when: ReportWhen::Always });
    none(&destinations, "F17");

    let blank = NodeKind::McpTool { title: "Post".into(), server: String::new(), tool: String::new(), args: Map::new() };
    let flow = grow(vec![n("m", blank)], &[("lead.then", "m.run"), ("m.failed", "r.report")]);
    assert_eq!(one(&flow, "F17").message, "An MCP call needs a server and a tool.");

    let command = NodeKind::RunCommand { title: "Lint".into(), command: " ".into(), timeout_secs: None };
    let flow = grow(vec![n("c", command)], &[("lead.then", "c.run"), ("c.failed", "r.report")]);
    assert_eq!(one(&flow, "F17").message, "‘Lint’ needs a command.");
}

#[test]
fn f18_wait_for_all_joins_two_paths() {
    let flow = grow(vec![n("w", NodeKind::WaitForAll { inputs: 2 })], &[("lead.result", "w.a"), ("w.then", "r.report")]);
    assert_problem(
        &one(&flow, "F18"),
        Severity::Error,
        &[node_at("w")],
        "Wait for all is waiting on one path; connect another, or remove it.",
    );
    let flow =
        grow(vec![n("w", NodeKind::WaitForAll { inputs: 2 })], &[("lead.result", "w.a"), ("lead.result", "w.b"), ("w.then", "r.report")]);
    none(&flow, "F18");
}

#[test]
fn w01_unwired_outcomes_end_the_run() {
    let tests = NodeKind::RunTests { title: "Tests pass?".into(), filter: None, command: None };
    let flow = grow(vec![n("t", tests)], &[("lead.then", "t.check"), ("t.yes", "r.report")]);
    assert_problem(&one(&flow, "W01"), Severity::Warning, &[node_at("t")], "‘no’ goes nowhere: when tests fail, the run ends there.");
    let command = NodeKind::RunCommand { title: "Deploy".into(), command: "make deploy".into(), timeout_secs: None };
    let flow = grow(vec![n("c", command)], &[("lead.then", "c.run")]);
    assert_eq!(one(&flow, "W01").message, "‘failed’ goes nowhere: when ‘Deploy’ fails, the run ends there.");
    let ask = NodeKind::ask_me_first("Ship it?");
    let flow = grow(vec![n("a", ask)], &[("lead.then", "a.ask"), ("a.approved", "r.report")]);
    assert_eq!(one(&flow, "W01").message, "‘declined’ goes nowhere: when you decline, the run ends there.");
}

#[test]
fn w02_a_conductor_flow_reports() {
    let flow = make(
        vec![n("p", NodeKind::OnPrompt), n("par", NodeKind::Parallel { lanes: 2 }), n("a", agent("A")), n("b", agent("B"))],
        &[("p.then", "par.start"), ("p.task", "par.task"), ("par.a", "a.task"), ("par.b", "b.task")],
    );
    assert_problem(
        &one(&flow, "W02"),
        Severity::Warning,
        &[Target::Flow],
        "Nothing reports back; you'll only see this run in the live view.",
    );
    // An entry agent answers in the chat.
    let mut entry = base();
    entry.graph.nodes.remove(2);
    entry.graph.wires.remove(2);
    none(&entry, "W02");
}

#[test]
fn w03_a_task_budget_within_the_run_budget() {
    let mut flow = base();
    flow.limits.budget = Some(4.0);
    flow.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.limits.budget_per_task = Some(5.0));
    assert_problem(&one(&flow, "W03"), Severity::Warning, &[node_at("lead")], "Budget per task ($5) is more than the whole run's ($4).");
    flow.graph.nodes[1].kind = with(lead("Lead"), |agent| agent.limits.budget_per_task = Some(4.0));
    none(&flow, "W03");
}

#[test]
fn w04_one_debugger_one_copy() {
    let cpp = with(agent("C++ Agent"), |agent| {
        agent.tools.builtin.insert(Builtin::Debugger);
        agent.limits.copies = 3;
    });
    let flow = grow(vec![n("c", cpp)], &[("lead.hands", "c.task")]);
    assert_problem(
        &one(&flow, "W04"),
        Severity::Warning,
        &[node_at("c")],
        "C++ Agent can run 3 copies that would share one debugger. Set copies at once to 1.",
    );
}

#[test]
fn w06_many_editing_copies_get_their_own_repo() {
    let coder = with(agent("Coder"), |agent| {
        agent.tools.builtin.insert(Builtin::EditFiles);
        agent.limits.copies = 6;
    });
    let flow = grow(vec![n("c", coder)], &[("lead.hands", "c.task")]);
    assert_problem(
        &one(&flow, "W06"),
        Severity::Warning,
        &[node_at("c")],
        "6 copies of Coder edit the same tree. Turn on their own copy of the repo.",
    );
    let mut own = flow.clone();
    own.graph.nodes[3].kind = with(own.graph.nodes[3].kind.clone(), |agent| agent.limits.own_worktree = true);
    none(&own, "W06");
}

#[test]
fn w07_a_flow_without_a_budget() {
    let mut flow = base();
    flow.limits.budget = None;
    assert_problem(&one(&flow, "W07"), Severity::Warning, &[Target::Flow], "No budget: this flow runs until it is done.");
}

#[test]
fn multi_hop_parallel_joins_and_w08_non_forked_convergence() {
    // 2-hop parallel pipeline: OnPrompt -> [E1..E4] -> [V1..V4] -> LeadVerifier -> Report.
    let mut nodes = vec![n("p", NodeKind::OnPrompt), n("lv", agent("Lead verifier")), n("r", report())];
    let mut wires: Vec<(&str, &str)> = vec![("lv.then", "r.report"), ("lv.result", "r.results")];
    let e_ids = ["e1", "e2", "e3", "e4"];
    let v_ids = ["v1", "v2", "v3", "v4"];
    for i in 0..4 {
        nodes.push(n(e_ids[i], agent(&format!("Engineer {}", i + 1))));
        nodes.push(n(v_ids[i], agent(&format!("Verifier {}", i + 1))));
    }
    wires.extend([
        ("p.then", "e1.start"),
        ("p.task", "e1.task"),
        ("p.then", "e2.start"),
        ("p.task", "e2.task"),
        ("p.then", "e3.start"),
        ("p.task", "e3.task"),
        ("p.then", "e4.start"),
        ("p.task", "e4.task"),
        ("e1.then", "v1.start"),
        ("e1.result", "v1.inputs"),
        ("e2.then", "v2.start"),
        ("e2.result", "v2.inputs"),
        ("e3.then", "v3.start"),
        ("e3.result", "v3.inputs"),
        ("e4.then", "v4.start"),
        ("e4.result", "v4.inputs"),
        ("v1.then", "lv.start"),
        ("v1.result", "lv.inputs"),
        ("v2.then", "lv.start"),
        ("v2.result", "lv.inputs"),
        ("v3.then", "lv.start"),
        ("v3.result", "lv.inputs"),
        ("v4.then", "lv.start"),
        ("v4.result", "lv.inputs"),
    ]);
    let pipeline = make(nodes, &wires);
    none(&pipeline, "F14");
    none(&pipeline, "W08");
    assert_eq!(exec_join_count(&pipeline.graph, &NodeId::new("lv")), 4);

    // Parallel node 2-hop fan-out also joins cleanly.
    let par_flow = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("par", NodeKind::Parallel { lanes: 2 }),
            n("e1", agent("Engineer 1")),
            n("e2", agent("Engineer 2")),
            n("v1", agent("Verifier 1")),
            n("v2", agent("Verifier 2")),
            n("lv", agent("Lead verifier")),
            n("r", report()),
        ],
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "e1.task"),
            ("par.b", "e2.task"),
            ("e1.then", "v1.start"),
            ("e1.result", "v1.inputs"),
            ("e2.then", "v2.start"),
            ("e2.result", "v2.inputs"),
            ("v1.then", "lv.start"),
            ("v1.result", "lv.inputs"),
            ("v2.then", "lv.start"),
            ("v2.result", "lv.inputs"),
            ("lv.then", "r.report"),
            ("lv.result", "r.results"),
        ],
    );
    none(&par_flow, "W08");
    assert_eq!(exec_join_count(&par_flow.graph, &NodeId::new("lv")), 2);

    // Fork arm with an internal Branch merges without deadlock (2 arms, not 3).
    let branched_fork = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("chk", NodeKind::Branch { condition: crate::model::Condition::Passed }),
            n("a", agent("Path A")),
            n("b", agent("Path B")),
            n("h", agent("Helper")),
            n("j", agent("Join")),
            n("r", report()),
        ],
        &[
            ("p.then", "chk.check"),
            ("p.then", "h.start"),
            ("p.task", "h.task"),
            ("chk.yes", "a.start"),
            ("p.task", "a.task"),
            ("chk.no", "b.start"),
            ("p.task", "b.task"),
            ("a.then", "j.start"),
            ("a.result", "j.inputs"),
            ("b.then", "j.start"),
            ("b.result", "j.inputs"),
            ("h.then", "j.start"),
            ("h.result", "j.inputs"),
            ("j.then", "r.report"),
        ],
    );
    assert_eq!(exec_join_count(&branched_fork.graph, &NodeId::new("j")), 2);

    // Non-forked convergence under `can ask` (not started together in parallel) triggers W08 and has join count 0.
    let delegated = grow(
        vec![
            n("e1", agent("Engineer 1")),
            n("e2", agent("Engineer 2")),
            n("v1", agent("Verifier 1")),
            n("v2", agent("Verifier 2")),
            n("lv", agent("Lead verifier")),
        ],
        &[
            ("lead.hands", "e1.task"),
            ("lead.hands", "e2.task"),
            ("e1.then", "v1.start"),
            ("e1.result", "v1.inputs"),
            ("e2.then", "v2.start"),
            ("e2.result", "v2.inputs"),
            ("v1.then", "lv.start"),
            ("v1.result", "lv.inputs"),
            ("v2.then", "lv.start"),
            ("v2.result", "lv.inputs"),
        ],
    );
    assert_eq!(exec_join_count(&delegated.graph, &NodeId::new("lv")), 0);
    assert_eq!(one(&delegated, "W08").at, vec![node_at("lv")]);
}

#[test]
fn w09_w10_w11_catch_ask_limit_lead_edit_and_dead_end_traps() {
    // W09: copies > can-ask limit.
    let eng = with(agent("Engineer"), |a| {
        a.limits.copies = 4;
        a.limits.own_worktree = true;
    });
    let mut flow = grow(vec![n("e", eng)], &[("lead.hands", "e.task")]);
    flow.graph.wires.last_mut().unwrap().ask = Some(crate::model::Ask::default()); // max: 3
    assert_eq!(one(&flow, "W09").at, vec![node_at("e")]);
    flow.graph.wires.last_mut().unwrap().ask.as_mut().unwrap().max = 4;
    none(&flow, "W09");

    // W10: custom TeamLead with EditFiles and delegated children warns; built-in does not.
    let mut custom_lead = base();
    custom_lead.graph.nodes[1].kind = with(lead("Lead"), |l| {
        l.tools.builtin.insert(Builtin::EditFiles);
    });
    custom_lead.graph.nodes.push(n("e", agent("Engineer")));
    custom_lead.graph.wires.push(Wire {
        id: WireId::new("w99"),
        kind: WireKind::HandsWorkTo,
        from: end("lead.hands"),
        to: end("e.task"),
        retry: None,
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
    });
    assert_eq!(one(&custom_lead, "W10").at, vec![node_at("lead")]);
    let mut builtin_lead = custom_lead.clone();
    builtin_lead.id = FlowId::new(BUILTIN_ID);
    none(&builtin_lead, "W10");

    // W11: flow-run node whose outputs go nowhere when Report to you exists elsewhere.
    let dead_end = grow(vec![n("orphan", agent("Orphan verifier"))], &[("lead.then", "orphan.start"), ("lead.result", "orphan.inputs")]);
    assert_eq!(one(&dead_end, "W11").at, vec![node_at("orphan")]);
}

#[test]
fn nested_fork_in_branch_loop_and_shortcut_join_clauses_are_exact() {
    // Nested fork inside a Branch arm: Parallel splits into Branch + Y;
    // Branch.yes forks X1a & X1b; Branch.no runs X2; all converge on J.
    // Exact CNF clauses: {X1a, X2}, {X1b, X2}, {Y} (3 clauses, not collapsed to 2).
    let nested = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("par", NodeKind::Parallel { lanes: 2 }),
            n("b", NodeKind::Branch { condition: Condition::Passed }),
            n("x1a", agent("X1a")),
            n("x1b", agent("X1b")),
            n("x2", agent("X2")),
            n("y", agent("Y")),
            n("j", agent("Join")),
            n("r", report()),
        ],
        &[
            ("p.then", "par.start"),
            ("p.task", "par.task"),
            ("par.a", "b.check"),
            ("par.b", "y.task"),
            ("b.yes", "x1a.start"),
            ("b.yes", "x1b.start"),
            ("b.no", "x2.start"),
            ("p.task", "x1a.task"),
            ("p.task", "x1b.task"),
            ("p.task", "x2.task"),
            ("x1a.then", "j.start"),
            ("x1b.then", "j.start"),
            ("x2.then", "j.start"),
            ("y.then", "j.start"),
            ("x1a.result", "j.inputs"),
            ("x1b.result", "j.inputs"),
            ("x2.result", "j.inputs"),
            ("y.result", "j.inputs"),
            ("j.then", "r.report"),
        ],
    );
    let y_wire = nested
        .graph
        .wires
        .iter()
        .find(|w| w.from.node.as_str() == "y" && w.to.node.as_str() == "j" && w.kind == WireKind::RunsNext)
        .unwrap();
    let clauses = exec_join_arms(&nested.graph, &NodeId::new("j"), "start", &y_wire.id);
    let mut clause_sources: Vec<Vec<&str>> = clauses
        .iter()
        .map(|arm| {
            let mut src: Vec<&str> = arm.iter().map(|w| w.from.node.as_str()).collect();
            src.sort_unstable();
            src
        })
        .collect();
    clause_sources.sort();
    assert_eq!(clause_sources, vec![vec!["x1a", "x2"], vec!["x1b", "x2"], vec!["y"]]);
    none(&nested, "W08");

    // LoopUntil.body fork + LoopUntil.again back-edge: join inside loop waits for 2;
    // LoopUntil.again does not self-block or emit W08.
    let looped = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("lp", NodeKind::LoopUntil { condition: Condition::Contains { text: "ok".into() }, max_rounds: 3 }),
            n("a", agent("A")),
            n("b", agent("B")),
            n("j", agent("Join")),
            n("r", report()),
        ],
        &[
            ("p.then", "lp.start"),
            ("lp.body", "a.start"),
            ("lp.body", "b.start"),
            ("p.task", "a.task"),
            ("p.task", "b.task"),
            ("a.then", "j.start"),
            ("b.then", "j.start"),
            ("a.result", "j.inputs"),
            ("b.result", "j.inputs"),
            ("j.then", "lp.again"),
            ("j.result", "lp.value"),
            ("lp.done", "r.report"),
        ],
    );
    assert_eq!(exec_join_count(&looped.graph, &NodeId::new("j")), 2);
    assert_eq!(exec_join_count(&looped.graph, &NodeId::new("lp")), 0);
    none(&looped, "W08");

    // Direct-from-fork shortcut: OnPrompt -> A -> J and OnPrompt -> J directly.
    let shortcut = make(
        vec![n("p", NodeKind::OnPrompt), n("a", agent("A")), n("j", agent("Join")), n("r", report())],
        &[
            ("p.then", "a.start"),
            ("p.task", "a.task"),
            ("a.then", "j.start"),
            ("p.then", "j.start"),
            ("p.task", "j.task"),
            ("j.then", "r.report"),
        ],
    );
    assert_eq!(exec_join_count(&shortcut.graph, &NodeId::new("j")), 2);
    none(&shortcut, "W08");

    // RunTests.yes fan-out joins cleanly without W08.
    let tests_fork = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("t", NodeKind::RunTests { title: "Tests".into(), filter: None, command: None }),
            n("a", agent("A")),
            n("b", agent("B")),
            n("j", agent("Join")),
            n("r", report()),
        ],
        &[
            ("p.then", "t.check"),
            ("t.yes", "a.start"),
            ("t.yes", "b.start"),
            ("p.task", "a.task"),
            ("p.task", "b.task"),
            ("a.then", "j.start"),
            ("b.then", "j.start"),
            ("a.result", "j.inputs"),
            ("b.result", "j.inputs"),
            ("j.then", "r.report"),
        ],
    );
    assert_eq!(exec_join_count(&tests_fork.graph, &NodeId::new("j")), 2);
    none(&tests_fork, "W08");
}

#[test]
fn w08_w09_w10_w11_avoid_false_positives() {
    // W08 does not warn on mutually exclusive Branch reconvergence or ReportToYou.
    let branched = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("b", NodeKind::Branch { condition: Condition::Passed }),
            n("a", agent("Yes path")),
            n("c", agent("No path")),
            n("after", agent("After")),
            n("r", report()),
        ],
        &[
            ("p.then", "b.check"),
            ("b.yes", "a.start"),
            ("b.no", "c.start"),
            ("p.task", "a.task"),
            ("p.task", "c.task"),
            ("a.then", "after.start"),
            ("c.then", "after.start"),
            ("a.result", "after.inputs"),
            ("c.result", "after.inputs"),
            ("after.then", "r.report"),
        ],
    );
    none(&branched, "W08");

    // W08 DOES warn when RunTests `then` and `yes` both fire and reconverge (they are not mutually exclusive).
    let tests_then_and_yes = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("t", NodeKind::RunTests { title: "Tests".into(), filter: None, command: None }),
            n("a", agent("Always")),
            n("b", agent("OnPass")),
            n("after", agent("After")),
            n("r", report()),
        ],
        &[
            ("p.then", "t.check"),
            ("t.then", "a.start"),
            ("t.yes", "b.start"),
            ("p.task", "a.task"),
            ("p.task", "b.task"),
            ("a.then", "after.start"),
            ("b.then", "after.start"),
            ("after.then", "r.report"),
        ],
    );
    assert_eq!(one(&tests_then_and_yes, "W08").at, vec![node_at("after")]);

    // W08 does not warn when RunTests `yes` and `no` reconverge (those are mutually exclusive).
    let tests_yes_and_no = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("t", NodeKind::RunTests { title: "Tests".into(), filter: None, command: None }),
            n("a", agent("OnPass")),
            n("b", agent("OnFail")),
            n("after", agent("After")),
            n("r", report()),
        ],
        &[
            ("p.then", "t.check"),
            ("t.yes", "a.start"),
            ("t.no", "b.start"),
            ("p.task", "a.task"),
            ("p.task", "b.task"),
            ("a.then", "after.start"),
            ("b.then", "after.start"),
            ("after.then", "r.report"),
        ],
    );
    none(&tests_yes_and_no, "W08");

    // W08 does not warn on disjoint triggers converging on a shared step.
    let multi_trigger = make(
        vec![
            n("p", NodeKind::OnPrompt),
            n("sched", NodeKind::OnSchedule { schedule: Schedule::Daily { at: "09:00".into() } }),
            n("a", agent("Interactive")),
            n("b", agent("Scheduled")),
            n("shared", agent("Shared")),
            n("r", report()),
        ],
        &[
            ("p.then", "a.start"),
            ("p.task", "a.task"),
            ("sched.then", "b.start"),
            ("sched.task", "b.task"),
            ("a.then", "shared.start"),
            ("b.then", "shared.start"),
            ("a.result", "shared.inputs"),
            ("b.result", "shared.inputs"),
            ("shared.then", "r.report"),
        ],
    );
    none(&multi_trigger, "W08");

    // W11 does not warn on a sibling verifier behind a `can ask` delegation wire.
    let mut sibling = grow(
        vec![n("eng", agent("Engineer")), n("ver", agent("Verifier"))],
        &[("lead.hands", "eng.task"), ("eng.then", "ver.start"), ("eng.result", "ver.inputs")],
    );
    sibling.graph.wires.iter_mut().find(|w| w.to.node.as_str() == "eng").unwrap().ask = Some(crate::model::Ask::default());
    none(&sibling, "W11");

    // W09 ignores CanTalk wires even if `ask` is populated on them.
    let eng = with(agent("Engineer"), |a| {
        a.limits.copies = 4;
        a.limits.own_worktree = true;
    });
    let mut talk_flow = grow(vec![n("e", eng)], &[("lead.hands", "e.task"), ("e.talk", "lead.talk")]);
    for w in &mut talk_flow.graph.wires {
        if w.kind == WireKind::HandsWorkTo {
            w.ask = Some(crate::model::Ask { max: 4, ..Default::default() });
        } else if w.kind == WireKind::CanTalk {
            w.ask = Some(crate::model::Ask { max: 1, both_ways: true, ..Default::default() });
        }
    }
    none(&talk_flow, "W09");

    // W10 does not warn on copied built-in "flock" template.
    let mut flock_copy = base();
    flock_copy.template = Some("flock".into());
    flock_copy.graph.nodes[1].kind = with(lead("Lead"), |l| {
        l.tools.builtin.insert(Builtin::EditFiles);
    });
    flock_copy.graph.nodes.push(n("e", agent("Engineer")));
    flock_copy.graph.wires.push(Wire {
        id: WireId::new("w99"),
        kind: WireKind::HandsWorkTo,
        from: end("lead.hands"),
        to: end("e.task"),
        retry: None,
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
    });
    none(&flock_copy, "W10");
}

#[test]
fn errors_come_first() {
    let mut flow = chain(2);
    flow.limits.budget = None;
    let problems = validate(&flow);
    assert_eq!(problems.iter().map(|problem| problem.code).collect::<Vec<_>>(), ["F12", "W07"]);
}

#[test]
fn the_default_flow_and_every_template_are_valid() {
    let errors =
        |flow: &Flow| -> Vec<Problem> { validate(flow).into_iter().filter(|problem| problem.severity == Severity::Error).collect() };
    let warnings = |flow: &Flow| -> Vec<&'static str> { validate(flow).into_iter().map(|problem| problem.code).collect() };
    for text in [DEFAULT, REVERSE, RESEARCH] {
        let flow = crate::parse(text).unwrap();
        assert_eq!(errors(&flow), [], "{}", flow.name);
    }
    for template in TEMPLATES {
        let flow = crate::templates::template(template.id).unwrap();
        assert_eq!(errors(&flow), [], "{}", template.id);
    }
    // What each one warns about, on purpose.
    assert_eq!(warnings(&crate::parse(DEFAULT).unwrap()), ["W06", "W07"]);
    assert_eq!(warnings(&crate::parse(REVERSE).unwrap()), ["W04"]);
    assert_eq!(warnings(&crate::parse(RESEARCH).unwrap()), Vec::<&str>::new());
    assert_eq!(warnings(&template("web-app-team").unwrap()), Vec::<&str>::new());
    assert_eq!(warnings(&template("solo-reviewer").unwrap()), Vec::<&str>::new());
    assert_eq!(warnings(&template("blank").unwrap()), ["W07"]);
    let default = crate::default_flow(&crate::default::bundled(), true);
    assert_eq!(errors(&default), []);
}

#[test]
fn entry_agents_and_modes() {
    assert_eq!(entry_agent(&crate::parse(DEFAULT).unwrap()), Some(NodeId::new("lead")));
    assert_eq!(entry_agent(&crate::parse(REVERSE).unwrap()), Some(NodeId::new("n2")));
    assert_eq!(entry_agent(&crate::parse(RESEARCH).unwrap()), None);
    assert_eq!(entry_agent(&template("solo-reviewer").unwrap()), Some(NodeId::new("n2")));
}

#[test]
fn amounts_read_like_money() {
    assert_eq!(usd(5.0), "$5");
    assert_eq!(usd(0.05), "$0.05");
    assert_eq!(usd(2.5), "$2.50");
    assert_eq!(usd(0.125), "$0.125");
    assert_eq!(usd(10.0), "$10");
}

struct Catalog;

impl ModelAvailability for Catalog {
    fn status(&self, selector: &str) -> ModelStatus {
        match selector {
            "openai/gpt-6-astra" | "openai/gpt-6-astra:xhigh" => {
                ModelStatus::Ready { model: "gpt-6-astra".into(), max_effort: Some(Effort::High) }
            }
            "anthropic/claude-opus-5-5" => ModelStatus::SignedOut { model: "claude-opus-5-5".into(), provider: "Anthropic".into() },
            "deepseek/deepseek-v4.1-flash" => ModelStatus::SignedOut { model: "deepseek-v4.1-flash".into(), provider: "DeepSeek".into() },
            "@worker" => ModelStatus::Parent,
            _ => ModelStatus::Unknown,
        }
    }
}

#[test]
fn c01_c02_c06_models_are_listed_signed_in_and_think_as_asked() {
    let model = |id: &str, model: &str, effort: Option<Effort>| {
        n(
            id,
            with(agent(&format!("Agent {id}")), |agent| {
                agent.model = model.into();
                agent.effort = effort;
            }),
        )
    };
    let flow = grow(
        vec![
            model("a", "openai/gpt-6-astra", Some(Effort::XHigh)),
            model("b", "anthropic/claude-opus-5-5", None),
            model("c", "deepseek/deepseek-v4.1-flash", None),
            model("d", "acme/gpt-6-nova:high", None),
            model("e", "@worker", None),
            model("f", "openai/gpt-6-astra:xhigh", None),
            model("g", "", Some(Effort::Max)),
        ],
        &[
            ("lead.hands", "a.task"),
            ("lead.hands", "b.task"),
            ("lead.hands", "c.task"),
            ("lead.hands", "d.task"),
            ("lead.hands", "e.task"),
            ("lead.hands", "f.task"),
            ("lead.hands", "g.task"),
        ],
    );
    let problems = check_models(&flow, &Catalog);
    let found: Vec<(&str, Severity, &str)> =
        problems.iter().map(|problem| (problem.code, problem.severity, problem.message.as_str())).collect();
    assert_eq!(
        found,
        [
            ("C06", Severity::Warning, "gpt-6-astra thinks at most ‘high’; xhigh runs as high."),
            (
                "C02",
                Severity::Error,
                "claude-opus-5-5 needs an Anthropic sign-in. Sign in under Settings › Providers, or pick another model."
            ),
            (
                "C02",
                Severity::Error,
                "deepseek-v4.1-flash needs a DeepSeek sign-in. Sign in under Settings › Providers, or pick another model."
            ),
            ("C01", Severity::Error, "‘gpt-6-nova’ isn't in the model list."),
            ("C06", Severity::Warning, "gpt-6-astra thinks at most ‘high’; xhigh runs as high."),
        ]
    );
    assert_eq!(problems[1].at, [node_at("b")]);
    // Combined with the structural rules, errors first.
    let all = validate_with(&flow, &Catalog);
    assert_eq!(all.iter().map(|problem| problem.code).collect::<Vec<_>>(), ["C01", "C02", "C02", "C06", "C06"]);
}

// Random graphs: the rules never panic, and every problem points at
// something that exists.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn random_kind(rng: &mut Rng, swarms: &[SwarmId]) -> NodeKind {
    let role = ["Lead", "Worker", "Flock", "parent", "", "Docs reader"][rng.below(6)];
    let mut node = AgentNode { role: role.into(), purpose: ["", "Does it."][rng.below(2)].into(), ..AgentNode::default() };
    node.limits = AgentLimits {
        copies: [0, 1, 3, 12, 70][rng.below(5)],
        budget_per_task: [None, Some(0.5), Some(-1.0)][rng.below(3)],
        ..AgentLimits::default()
    };
    if rng.below(2) == 0 {
        node.tools = ToolGrants { builtin: [Builtin::Debugger, Builtin::EditFiles].into(), mcp: McpGrants::All };
    }
    match rng.below(20) {
        0 | 1 => NodeKind::Agent(node),
        2 => NodeKind::TeamLead(node),
        3 if !swarms.is_empty() => NodeKind::Swarm { swarm: swarms[rng.below(swarms.len())].clone() },
        3 => NodeKind::SwarmInput,
        4 => NodeKind::SwarmOutput { outputs: vec!["findings".into(), String::new()][..rng.below(3)].to_vec() },
        5 => NodeKind::Branch { condition: Condition::Passed },
        6 => NodeKind::Parallel { lanes: rng.below(10) as u8 },
        7 => NodeKind::WaitForAll { inputs: rng.below(10) as u8 },
        8 => NodeKind::LoopUntil { condition: Condition::Contains { text: "ok".into() }, max_rounds: rng.below(25) as u8 },
        9 => NodeKind::ask_me_first("Go?"),
        10 => NodeKind::RunCommand { title: "Run".into(), command: ["", "make"][rng.below(2)].into(), timeout_secs: None },
        11 => NodeKind::RunTests { title: "Tests".into(), filter: None, command: None },
        12 => NodeKind::Build { title: String::new(), check_only: false },
        13 => NodeKind::Commit { message: crate::model::CommitMessage::Written, push: false },
        14 => NodeKind::McpTool { title: String::new(), server: "slack".into(), tool: "post".into(), args: Map::new() },
        15 | 16 => NodeKind::OnPrompt,
        17 => NodeKind::OnSchedule { schedule: Schedule::Daily { at: ["7:00", "x"][rng.below(2)].into() } },
        18 => NodeKind::OnFileSave { pattern: "*.rs".into(), debounce_ms: 100 },
        _ => report(),
    }
}

fn random_graph(rng: &mut Rng, swarms: &[SwarmId], all: &BTreeMap<SwarmId, Swarm>) -> Graph {
    let count = 1 + rng.below(9);
    let nodes: Vec<Node> = (0..count).map(|i| n(&format!("n{i}"), random_kind(rng, swarms))).collect();
    let mut graph = Graph { comments: Vec::new(), nodes, wires: Vec::new() };
    for i in 0..rng.below(16) {
        let a = &graph.nodes[rng.below(count)];
        let b = &graph.nodes[rng.below(count)];
        let out = ports::ports(&a.kind, all);
        let into = ports::ports(&b.kind, all);
        if out.is_empty() || into.is_empty() {
            continue;
        }
        let (from, to) = (&out[rng.below(out.len())], &into[rng.below(into.len())]);
        // Mostly wires that fit; now and then a damaged one.
        let kind = ports::infer(from, to).unwrap_or([WireKind::RunsNext, WireKind::Results][rng.below(2)]);
        if ports::infer(from, to).is_none() && rng.below(4) != 0 {
            continue;
        }
        let retry = [None, None, Some(0), Some(3)][rng.below(4)];
        graph.wires.push(Wire {
            after_limit: Default::default(),
            ask: None,
            via: Vec::new(),
            id: WireId::new(format!("w{i}")),
            kind,
            from: PortRef { node: a.id.clone(), port: from.id.clone() },
            to: PortRef { node: b.id.clone(), port: to.id.clone() },
            retry,
        });
    }
    graph
}

fn random_flow(seed: u64) -> Flow {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let ids: Vec<SwarmId> = (0..rng.below(3)).map(|i| SwarmId::new(format!("s{i}"))).collect();
    let mut swarms = BTreeMap::new();
    for id in &ids {
        let graph = random_graph(&mut rng, &ids, &swarms);
        swarms.insert(id.clone(), Swarm { name: format!("Swarm {id}"), graph, ..Swarm::default() });
    }
    let graph = random_graph(&mut rng, &ids, &swarms);
    Flow {
        id: FlowId::new(format!("f{seed}")),
        name: "Random".into(),
        summary: String::new(),
        rev: rng.below(5) as u32,
        limits: FlowLimits {
            budget: [None, Some(1.0), Some(0.0)][rng.below(3)],
            max_agents: [0, 1, 8, 32][rng.below(4)],
            max_depth: rng.below(4) as u8,
            on_budget: Default::default(),
        },
        talk: [TalkMode::Wired, TalkMode::Open][rng.below(2)],
        graph,
        swarms,
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

#[test]
fn random_flows_validate_without_panicking_and_problems_point_at_real_things() {
    for seed in 0..3000 {
        let flow = random_flow(seed);
        let problems = validate(&flow);
        assert_eq!(problems, validate(&flow), "deterministic, seed {seed}");
        assert!(problems.windows(2).all(|pair| pair[0].severity <= pair[1].severity), "errors first, seed {seed}");
        for problem in &problems {
            assert!(!problem.message.is_empty());
            assert!(!problem.at.is_empty(), "{problem:?}");
            for target in &problem.at {
                let graph = |scope: &Option<SwarmId>| match scope {
                    None => &flow.graph,
                    Some(id) => &flow.swarms[id].graph,
                };
                match target {
                    Target::Node { scope, node } => assert!(graph(scope).node(node).is_some(), "seed {seed}: {problem:?}"),
                    Target::Wire { scope, wire } => assert!(graph(scope).wire(wire).is_some(), "seed {seed}: {problem:?}"),
                    Target::Flow => {}
                }
            }
        }
    }
}

#[test]
fn random_flows_round_trip_byte_stable() {
    for seed in 0..3000 {
        let flow = random_flow(seed);
        let text = crate::to_json(&flow);
        let again = parse(&text).unwrap_or_else(|error| panic!("seed {seed}: {error}\n{text}"));
        assert_eq!(again, flow, "seed {seed}");
        assert_eq!(crate::to_json(&again), text, "seed {seed}");
    }
}

#[test]
fn two_nodes_or_wires_with_one_id_are_an_error() {
    let mut flow = parse(REVERSE).unwrap();
    assert!(validate(&flow).iter().all(|problem| problem.code != "F19"));
    let twin = Node { at: [0., 600.], ..flow.graph.node(&NodeId::new("n3")).unwrap().clone() };
    flow.graph.nodes.push(twin);
    let wire = flow.graph.wire(&WireId::new("w6")).unwrap().clone();
    flow.graph.wires.push(wire);
    let found: Vec<Vec<Target>> = validate(&flow).into_iter().filter(|problem| problem.code == "F19").map(|problem| problem.at).collect();
    assert_eq!(
        found,
        [vec![Target::Node { scope: None, node: NodeId::new("n3") }], vec![Target::Wire { scope: None, wire: WireId::new("w6") }]]
    );
}
