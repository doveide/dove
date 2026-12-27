//! The "Start a flow" picker's templates. Every node of a template stays
//! editable; using one copies it into a new flow with a new id
//! ([`crate::FlowStore::create`]).

use std::collections::BTreeMap;

use serde_json::{Map, Value as Json, json};

use crate::model::{
    AgentLimits, AgentNode, Builtin, Condition, Destination, Effort, Flow, FlowId, FlowLimits, Graph, McpGrant, McpGrants, MergeMode, Node,
    NodeId, NodeKind, PortId, PortRef, ReportContent, ReportNode, ReportWhen, Swarm, SwarmId, TalkMode, ToolGrants, Wire, WireId, WireKind,
};

/// A template as the picker shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Template {
    /// `reverse-engineering`; recorded in [`Flow::template`].
    pub id: &'static str,
    pub name: &'static str,
    pub blurb: &'static str,
}

/// In the picker's order. "Flock (default)" is the built-in flow for the
/// bundled agent definitions; "Blank" is just On prompt → Orchestrator → Report.
pub const TEMPLATES: &[Template] = &[
    Template { id: "flock", name: "Flock (default)", blurb: "Lead + workers, a runner and a reviewer. What the basic view runs." },
    Template {
        id: "research-build",
        name: "Research + build",
        blurb: "Two swarms: researchers feed a build team; a synthesizer merges both.",
    },
    Template {
        id: "reverse-engineering",
        name: "Reverse engineering",
        blurb: "IDA agent with a bulk summarizer, C++ agent with a test loop.",
    },
    Template { id: "web-app-team", name: "Web app team", blurb: "Server, web and tests agents, browser checks before review." },
    Template { id: "solo-reviewer", name: "Solo + reviewer", blurb: "One agent does the work, a second model reviews every change." },
    Template { id: "blank", name: "Blank", blurb: "Just the Orchestrator. Build it your way." },
];

/// The template `id` as a flow (id and rev left for the store to set), or
/// `None` for an unknown id. `tests/fixtures/{reverse-engineering,research-build}.dove-flow`
/// are what those two produce; the others' are `tests/fixtures/templates/<id>.dove-flow`.
pub fn template(id: &str) -> Option<Flow> {
    let mut flow = match id {
        "flock" => flock(),
        "research-build" => research_build(),
        "reverse-engineering" => reverse_engineering(),
        "web-app-team" => web_app_team(),
        "solo-reviewer" => solo_reviewer(),
        "blank" => blank(),
        _ => return None,
    };
    flow.id = FlowId::default();
    flow.rev = 0;
    flow.template = Some(id.to_owned());
    Some(flow)
}

/// The built-in flow for the bundled definitions, as the user's own: it keeps
/// their `@role` models and "based on" definitions, so it follows the Basic
/// roles card until the user pins models, and talks as Flock always did.
fn flock() -> Flow {
    Flow { name: "Flock".into(), ..crate::default_flow(&crate::default::bundled(), false) }
}

fn reverse_engineering() -> Flow {
    let nodes = vec![
        node("n1", [16.0, 412.0], NodeKind::OnPrompt),
        node(
            "n2",
            [214.0, 382.0],
            NodeKind::TeamLead(AgentNode {
                effort: Some(Effort::High),
                tools: tools(&[Builtin::Terminal, Builtin::Web], McpGrants::default()),
                ..agent("Orchestrator", "anthropic/claude-opus-5-5", "Plans the work and hands it to the agents that can do it.")
            }),
        ),
        node(
            "n3",
            [412.0, 148.0],
            NodeKind::Agent(AgentNode {
                effort: Some(Effort::High),
                instructions: "Keep the engine's coding style. Build before you report.".into(),
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles, Builtin::Debugger], McpGrants::default()),
                limits: AgentLimits {
                    copies: 3,
                    budget_per_task: Some(3.0),
                    own_worktree: true,
                    merge: Some(MergeMode::Patch),
                    ..AgentLimits::default()
                },
                ..agent("C++ Agent", "openai/gpt-6-astra", "Writes and fixes the engine's C++ code; builds and debugs it.")
            }),
        ),
        node("n4", [610.0, 148.0], NodeKind::RunTests { title: "Tests pass?".into(), filter: None, command: None }),
        node(
            "n5",
            [412.0, 550.0],
            NodeKind::Agent(AgentNode {
                effort: Some(Effort::XHigh),
                instructions: "Name functions as you go. Never patch the binary.".into(),
                tools: tools(&[Builtin::Terminal, Builtin::Web], McpGrants::Some(BTreeMap::from([("ida".into(), McpGrant::All)]))),
                limits: AgentLimits { copies: 2, budget_per_task: Some(5.0), own_worktree: true, merge: None, ..AgentLimits::default() },
                ..agent(
                    "IDA Agent",
                    "anthropic/claude-opus-5-5",
                    "Reverses the target binary in IDA: finds the functions that matter and explains them.",
                )
            }),
        ),
        node(
            "n6",
            [610.0, 698.0],
            NodeKind::Agent(AgentNode {
                effort: Some(Effort::Low),
                instructions: "Answer with the name and one sentence.".into(),
                tools: tools(
                    &[],
                    McpGrants::Some(BTreeMap::from([(
                        "ida".into(),
                        McpGrant::Only(["decompile".to_owned(), "get_function".to_owned()].into()),
                    )])),
                ),
                limits: AgentLimits { copies: 12, budget_per_task: Some(0.05), own_worktree: false, merge: None, ..AgentLimits::default() },
                output: Some(json!({ "properties": { "name": { "type": "string" }, "note": { "type": "string" } } })),
                ..agent(
                    "Summarizer",
                    "deepseek/deepseek-v4.1-flash",
                    "Names one function from its decompiled code and a short note of what it does.",
                )
            }),
        ),
        node(
            "n7",
            [808.0, 392.0],
            report(vec![destination(
                "slack",
                "post_message",
                &[("channel", "#eng-builds"), ("text", "{summary}")],
                ReportContent::Summary,
                true,
                None,
            )]),
        ),
    ];
    let mut wires = Wires::new('w');
    wires.add(WireKind::RunsNext, "n1.then", "n2.start");
    wires.add(WireKind::HandsWorkTo, "n1.task", "n2.task");
    wires.add(WireKind::HandsWorkTo, "n2.hands", "n3.task");
    wires.add(WireKind::HandsWorkTo, "n2.hands", "n5.task");
    wires.add(WireKind::HandsWorkTo, "n5.hands", "n6.task");
    wires.add(WireKind::RunsNext, "n3.then", "n4.check");
    wires.retry(WireKind::RunsNext, "n4.no", "n3.start", 3);
    wires.add(WireKind::RunsNext, "n4.yes", "n7.report");
    wires.add(WireKind::RunsNext, "n2.then", "n7.report");
    wires.add(WireKind::Results, "n3.result", "n7.results");
    wires.add(WireKind::Results, "n5.result", "n7.results");
    wires.add(WireKind::CanTalk, "n3.talk", "n5.talk");
    Flow {
        id: FlowId::default(),
        name: "Reverse engineering".into(),
        summary: "IDA agent + summarizer swarm, C++ agent with a test loop".into(),
        rev: 0,
        limits: FlowLimits { budget: Some(10.0), max_agents: 16, max_depth: 2, on_budget: Default::default() },
        talk: TalkMode::Wired,
        graph: Graph { comments: Vec::new(), nodes, wires: wires.0 },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

fn research_build() -> Flow {
    let nodes = vec![
        node("n1", [0.0, 400.0], NodeKind::OnPrompt),
        node("n2", [216.0, 400.0], NodeKind::Parallel { lanes: 2 }),
        node("n3", [432.0, 160.0], NodeKind::Swarm { swarm: SwarmId::new("research") }),
        node("n4", [432.0, 600.0], NodeKind::Swarm { swarm: SwarmId::new("build") }),
        node("n5", [776.0, 400.0], NodeKind::WaitForAll { inputs: 2 }),
        node(
            "n6",
            [1000.0, 400.0],
            NodeKind::Agent(AgentNode {
                effort: Some(Effort::High),
                instructions: "Say what was built, what the research changed, and what is left.".into(),
                ..agent(
                    "Synthesizer",
                    "anthropic/claude-opus-5-5",
                    "Merges the research findings and the build team's result into one answer.",
                )
            }),
        ),
        node(
            "n7",
            [1272.0, 410.0],
            report(vec![
                destination("slack", "post_message", &[("channel", "#eng"), ("text", "{summary}")], ReportContent::Summary, true, None),
                destination(
                    "linear",
                    "create_issue",
                    &[("team", "ENG"), ("title", "{flow} failed"), ("description", "{report}")],
                    ReportContent::Full,
                    false,
                    Some(ReportWhen::OnFailure),
                ),
            ]),
        ),
    ];
    let mut wires = Wires::new('w');
    wires.add(WireKind::RunsNext, "n1.then", "n2.start");
    wires.add(WireKind::HandsWorkTo, "n1.task", "n2.task");
    wires.add(WireKind::HandsWorkTo, "n2.a", "n3.task");
    wires.add(WireKind::HandsWorkTo, "n2.b", "n4.task");
    wires.add(WireKind::Results, "n3.findings", "n5.a");
    wires.add(WireKind::Results, "n4.result", "n5.b");
    wires.add(WireKind::RunsNext, "n5.then", "n6.start");
    wires.add(WireKind::Results, "n5.all", "n6.inputs");
    wires.add(WireKind::RunsNext, "n6.then", "n7.report");
    wires.add(WireKind::Results, "n6.result", "n7.results");
    wires.add(WireKind::CanTalk, "n3.talk", "n4.talk");

    let research = {
        let nodes = vec![
            node("s1", [0.0, 80.0], NodeKind::SwarmInput),
            node(
                "s2",
                [216.0, 80.0],
                NodeKind::TeamLead(AgentNode {
                    effort: Some(Effort::XHigh),
                    tools: tools(&[Builtin::Web], McpGrants::default()),
                    ..agent(
                        "Research lead",
                        "anthropic/claude-opus-5-5",
                        "Leads the research: splits the question, hands it to researchers and docs readers, merges what they find.",
                    )
                }),
            ),
            node(
                "s3",
                [472.0, 0.0],
                NodeKind::Agent(AgentNode {
                    limits: AgentLimits { copies: 8, budget_per_task: Some(0.1), ..AgentLimits::default() },
                    ..agent(
                        "Researcher",
                        "deepseek/deepseek-v4.1-flash",
                        "Answers one narrow question about the codebase with paths and line ranges.",
                    )
                }),
            ),
            node(
                "s4",
                [472.0, 160.0],
                NodeKind::Agent(AgentNode {
                    tools: tools(&[Builtin::Web], McpGrants::default()),
                    limits: AgentLimits { copies: 4, budget_per_task: Some(0.1), ..AgentLimits::default() },
                    ..agent(
                        "Docs reader",
                        "openai/gpt-6-mini",
                        "Reads external docs and changelogs on the web and reports what matters for the task.",
                    )
                }),
            ),
            node("s5", [712.0, 80.0], NodeKind::SwarmOutput { outputs: vec!["findings".into()] }),
        ];
        let mut wires = Wires::new('v');
        wires.add(WireKind::HandsWorkTo, "s1.task", "s2.task");
        wires.add(WireKind::HandsWorkTo, "s2.hands", "s3.task");
        wires.add(WireKind::HandsWorkTo, "s2.hands", "s4.task");
        wires.add(WireKind::Results, "s3.result", "s5.findings");
        wires.add(WireKind::Results, "s4.result", "s5.findings");
        wires.add(WireKind::RunsNext, "s2.then", "s5.done");
        Swarm { name: "Research swarm".into(), graph: Graph { comments: Vec::new(), nodes, wires: wires.0 }, ..Swarm::default() }
    };
    let build = {
        let nodes = vec![
            node("b1", [0.0, 80.0], NodeKind::SwarmInput),
            node(
                "b2",
                [216.0, 80.0],
                NodeKind::TeamLead(AgentNode {
                    effort: Some(Effort::High),
                    tools: tools(&[Builtin::Terminal], McpGrants::default()),
                    ..agent(
                        "Build lead",
                        "openai/gpt-6-astra",
                        "Leads the build: plans the change, hands it to C++ coders and the tests agent, checks the result.",
                    )
                }),
            ),
            node(
                "b3",
                [472.0, 0.0],
                NodeKind::Agent(AgentNode {
                    effort: Some(Effort::Medium),
                    tools: tools(&[Builtin::Terminal, Builtin::EditFiles], McpGrants::default()),
                    limits: AgentLimits {
                        copies: 3,
                        budget_per_task: Some(1.0),
                        own_worktree: true,
                        merge: None,
                        ..AgentLimits::default()
                    },
                    ..agent("C++ coder", "openai/gpt-6-astra", "Implements one slice of the C++ change it is handed.")
                }),
            ),
            node(
                "b4",
                [472.0, 160.0],
                NodeKind::Agent(AgentNode {
                    effort: Some(Effort::Medium),
                    tools: tools(&[Builtin::Terminal, Builtin::EditFiles], McpGrants::default()),
                    limits: AgentLimits { copies: 1, budget_per_task: Some(1.0), ..AgentLimits::default() },
                    ..agent("Tests agent", "openai/gpt-6-astra", "Writes and runs the tests for the change and reports what fails.")
                }),
            ),
            node("b5", [712.0, 80.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }),
        ];
        let mut wires = Wires::new('v');
        wires.add(WireKind::HandsWorkTo, "b1.task", "b2.task");
        wires.add(WireKind::HandsWorkTo, "b2.hands", "b3.task");
        wires.add(WireKind::HandsWorkTo, "b2.hands", "b4.task");
        wires.add(WireKind::Results, "b2.result", "b5.result");
        wires.add(WireKind::RunsNext, "b2.then", "b5.done");
        Swarm { name: "Build swarm".into(), graph: Graph { comments: Vec::new(), nodes, wires: wires.0 }, ..Swarm::default() }
    };
    Flow {
        id: FlowId::default(),
        name: "Research + build".into(),
        summary: "Two swarms: researchers feed a build team; a synthesizer merges both.".into(),
        rev: 0,
        limits: FlowLimits { budget: Some(10.0), max_agents: 16, max_depth: 2, on_budget: Default::default() },
        talk: TalkMode::Wired,
        graph: Graph { comments: Vec::new(), nodes, wires: wires.0 },
        swarms: BTreeMap::from([(SwarmId::new("research"), research), (SwarmId::new("build"), build)]),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

/// A lead hands the feature to server, web and tests agents (server and web
/// agree on the API by talking); when they are done a reviewer reads the
/// change and the tests agent's browser checks, then Report.
fn web_app_team() -> Flow {
    let nodes = vec![
        node("n1", [0.0, 240.0], NodeKind::OnPrompt),
        node(
            "n2",
            [216.0, 210.0],
            NodeKind::TeamLead(AgentNode {
                effort: Some(Effort::High),
                instructions: "Agree the API first, then hand the server, web and tests parts out at once. Check the tests agent's browser report before you finish.".into(),
                tools: tools(&[Builtin::Terminal], McpGrants::default()),
                ..agent("Lead", "@lead", "Plans the feature, splits it between the server, web and tests agents and checks their work.")
            }),
        ),
        node(
            "n3",
            [496.0, 0.0],
            NodeKind::Agent(AgentNode {
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles], McpGrants::default()),
                limits: AgentLimits { copies: 2, ..AgentLimits::default() },
                ..agent("Server agent", "@worker", "Builds the server side: API endpoints, data and their unit tests.")
            }),
        ),
        node(
            "n4",
            [496.0, 210.0],
            NodeKind::Agent(AgentNode {
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles, Builtin::Browser], McpGrants::default()),
                limits: AgentLimits { copies: 2, ..AgentLimits::default() },
                ..agent("Web agent", "@worker", "Builds the web UI: pages, components and styles, against the server's API.")
            }),
        ),
        node(
            "n5",
            [496.0, 420.0],
            NodeKind::Agent(AgentNode {
                instructions: "Run the app, go through the feature in the browser like a user would, and report what breaks with screenshots.".into(),
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles, Builtin::Browser], McpGrants::default()),
                ..agent(
                    "Tests agent",
                    "@worker",
                    "Writes end-to-end tests and checks the running app in a browser before review.",
                )
            }),
        ),
        node(
            "n6",
            [776.0, 210.0],
            NodeKind::Agent(AgentNode {
                instructions: "Read the diff and the browser checks. Approve, or list what must change with file and line.".into(),
                tools: tools(&[Builtin::Terminal], McpGrants::default()),
                output: Some(verdict()),
                ..agent("Reviewer", "@reviewer", "Reviews the whole change and the browser checks before it reaches you.")
            }),
        ),
        node("n7", [1040.0, 230.0], report(Vec::new())),
    ];
    let mut wires = Wires::new('w');
    wires.add(WireKind::RunsNext, "n1.then", "n2.start");
    wires.add(WireKind::HandsWorkTo, "n1.task", "n2.task");
    wires.add(WireKind::HandsWorkTo, "n2.hands", "n3.task");
    wires.add(WireKind::HandsWorkTo, "n2.hands", "n4.task");
    wires.add(WireKind::HandsWorkTo, "n2.hands", "n5.task");
    wires.add(WireKind::CanTalk, "n3.talk", "n4.talk");
    wires.add(WireKind::RunsNext, "n2.then", "n6.start");
    wires.add(WireKind::Results, "n2.result", "n6.inputs");
    wires.add(WireKind::RunsNext, "n6.then", "n7.report");
    wires.add(WireKind::Results, "n2.result", "n7.results");
    wires.add(WireKind::Results, "n6.result", "n7.results");
    Flow {
        id: FlowId::default(),
        name: "Web app team".into(),
        summary: "Lead → server, web and tests agents → reviewer".into(),
        rev: 0,
        limits: FlowLimits { budget: Some(10.0), max_agents: 16, max_depth: 2, on_budget: Default::default() },
        talk: TalkMode::Wired,
        graph: Graph { comments: Vec::new(), nodes, wires: wires.0 },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

/// One agent does the work; a reviewer on another model checks it, and a
/// verdict of `changes` sends the review back to it (up to twice).
fn solo_reviewer() -> Flow {
    let nodes = vec![
        node("n1", [0.0, 120.0], NodeKind::OnPrompt),
        node(
            "n2",
            [216.0, 90.0],
            NodeKind::Agent(AgentNode {
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles, Builtin::Browser, Builtin::Computer, Builtin::Web], McpGrants::All),
                ..agent("Solo", "@lead", "Does the whole task: reads, plans, edits, builds and tests.")
            }),
        ),
        node(
            "n3",
            [496.0, 90.0],
            NodeKind::Agent(AgentNode {
                instructions: "Review what Solo changed (git diff). Approve, or list what must change with file and line.".into(),
                tools: tools(&[Builtin::Terminal], McpGrants::default()),
                output: Some(verdict()),
                ..agent("Reviewer", "@reviewer", "Reviews every change Solo makes, on a second model.")
            }),
        ),
        node(
            "n4",
            [760.0, 110.0],
            NodeKind::Branch { condition: Condition::Field { path: "verdict".into(), equals: Json::from("approve") } },
        ),
        node("n5", [992.0, 120.0], report(Vec::new())),
    ];
    let mut wires = Wires::new('w');
    wires.add(WireKind::RunsNext, "n1.then", "n2.start");
    wires.add(WireKind::HandsWorkTo, "n1.task", "n2.task");
    wires.add(WireKind::RunsNext, "n2.then", "n3.start");
    wires.add(WireKind::Results, "n2.result", "n3.inputs");
    wires.add(WireKind::RunsNext, "n3.then", "n4.check");
    wires.add(WireKind::Results, "n3.result", "n4.value");
    wires.add(WireKind::RunsNext, "n4.yes", "n5.report");
    wires.retry(WireKind::RunsNext, "n4.no", "n2.start", 2);
    wires.add(WireKind::Results, "n3.result", "n5.results");
    Flow {
        id: FlowId::default(),
        name: "Solo + reviewer".into(),
        summary: "One agent, a second model reviews every change".into(),
        rev: 0,
        limits: FlowLimits { budget: Some(5.0), max_agents: 2, max_depth: 1, on_budget: Default::default() },
        talk: TalkMode::Wired,
        graph: Graph { comments: Vec::new(), nodes, wires: wires.0 },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

fn blank() -> Flow {
    let nodes = vec![
        node("n1", [0.0, 30.0], NodeKind::OnPrompt),
        node(
            "n2",
            [216.0, 0.0],
            NodeKind::TeamLead(AgentNode {
                tools: tools(&[Builtin::Terminal, Builtin::EditFiles, Builtin::Web], McpGrants::All),
                ..agent("Orchestrator", "@lead", "Plans the work and hands it to the agents you add.")
            }),
        ),
        node("n3", [496.0, 30.0], report(Vec::new())),
    ];
    let mut wires = Wires::new('w');
    wires.add(WireKind::RunsNext, "n1.then", "n2.start");
    wires.add(WireKind::HandsWorkTo, "n1.task", "n2.task");
    wires.add(WireKind::RunsNext, "n2.then", "n3.report");
    wires.add(WireKind::Results, "n2.result", "n3.results");
    Flow {
        id: FlowId::default(),
        name: "Blank".into(),
        summary: String::new(),
        rev: 0,
        limits: FlowLimits::default(),
        talk: TalkMode::Wired,
        graph: Graph { comments: Vec::new(), nodes, wires: wires.0 },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

// Building blocks.

fn node(id: &str, at: [f32; 2], kind: NodeKind) -> Node {
    Node { name: String::new(), color: None, off: false, id: NodeId::new(id), at, kind }
}

/// An agent with no tools beyond the always-on ones, one copy.
fn agent(role: &str, model: &str, purpose: &str) -> AgentNode {
    AgentNode { role: role.into(), model: model.into(), purpose: purpose.into(), ..AgentNode::default() }
}

fn tools(builtin: &[Builtin], mcp: McpGrants) -> ToolGrants {
    ToolGrants { builtin: builtin.iter().copied().collect(), mcp }
}

fn report(destinations: Vec<Destination>) -> NodeKind {
    NodeKind::ReportToYou(ReportNode { chat: true, destinations, when: ReportWhen::Always })
}

fn destination(
    server: &str,
    tool: &str,
    args: &[(&str, &str)],
    content: ReportContent,
    enabled: bool,
    when: Option<ReportWhen>,
) -> Destination {
    let args: Map<String, Json> = args.iter().map(|(key, value)| ((*key).to_owned(), Json::from(*value))).collect();
    Destination { server: server.into(), tool: tool.into(), args, content, enabled, when }
}

/// A reviewer's structured result (JTD, as the bundled reviewer's).
fn verdict() -> Json {
    json!({
        "properties": {
            "verdict": { "enum": ["approve", "changes"] },
            "summary": { "type": "string" }
        }
    })
}

/// Wires numbered in order (`w1`, `w2`… or `v1`… inside a swarm).
struct Wires(Vec<Wire>, char);

impl Wires {
    fn new(prefix: char) -> Self {
        Wires(Vec::new(), prefix)
    }

    fn add(&mut self, kind: WireKind, from: &str, to: &str) {
        self.push(kind, from, to, None);
    }

    fn retry(&mut self, kind: WireKind, from: &str, to: &str, times: u8) {
        self.push(kind, from, to, Some(times));
    }

    fn push(&mut self, kind: WireKind, from: &str, to: &str, retry: Option<u8>) {
        let id = WireId::new(format!("{}{}", self.1, self.0.len() + 1));
        self.0.push(Wire { after_limit: Default::default(), ask: None, via: Vec::new(), id, kind, from: port(from), to: port(to), retry });
    }
}

/// `n4.no` → node `n4`, port `no`.
fn port(end: &str) -> PortRef {
    let (node, port) = end.split_once('.').expect("node.port");
    PortRef { node: NodeId::new(node), port: PortId::new(port) }
}

#[cfg(test)]
mod tests;
