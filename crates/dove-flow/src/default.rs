//! The built-in "Flock (default)": today's Flock as a flow. It is generated
//! for each session from the agent definitions the session discovers (bundled
//! worker, runner and reviewer, then the user's and the project's), never
//! stored, so the Basic roles card stays its source of truth.

use std::collections::{BTreeMap, BTreeSet};

use crate::{
    BUILTIN_ID, OFF_ID,
    model::{
        AgentLimits, AgentNode, Builtin, Flow, FlowId, FlowLimits, Graph, McpGrants, Node, NodeId, NodeKind, PortId, PortRef, ReportNode,
        ReportWhen, TalkMode, ToolGrants, Wire, WireId, WireKind,
    },
};

/// What the generator needs of an agent definition (`dove_agent::AgentDef`),
/// in discovery order.
#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub name: String,
    pub description: String,
    /// The role whose model it runs on (`worker`), without `@`.
    pub role: Option<String>,
    /// Its engine tool allow-list (`read, search, files, bash`); `None`: every tool.
    pub tools: Option<Vec<String>>,
    /// Whether it gets the session's MCP servers (frontmatter `mcp: false` drops them).
    pub mcp: bool,
}

/// The bundled worker, runner and reviewer (`dove_agent`'s
/// `subagent/agents/*.md`) as [`Definition`]s, for the "Flock (default)"
/// template, which shows the flow those three make. `dove_agent` tests that
/// they match what it discovers.
pub fn bundled() -> Vec<Definition> {
    let list = |tools: &[&str]| Some(tools.iter().map(|tool| (*tool).to_owned()).collect());
    [
        (
            "worker",
            "Makes changes in the project: implements features, fixes bugs, refactors, writes tests. Reads, edits, builds and tests; the default agent.",
            list(&["read", "write", "edit", "bash", "search", "files", "graph", "lsp", "build", "service", "web"]),
            true,
        ),
        (
            "runner",
            "Reads the code to answer a question about it: where something is, how it works, what uses it. Read-only and quick.",
            list(&["read", "search", "files", "graph"]),
            false,
        ),
        (
            "reviewer",
            "Reviews a diff, a set of files or a worker's report and returns a verdict with concrete issues, each with its location and fix.",
            list(&["read", "search", "files", "graph", "bash"]),
            false,
        ),
    ]
    .into_iter()
    .map(|(name, description, tools, mcp)| Definition {
        name: name.into(),
        description: description.into(),
        role: Some(name.into()),
        tools,
        mcp,
    })
    .collect()
}

/// The built-in flow's name.
pub const NAME: &str = "Flock (default)";
/// The "No flow" mode's name.
pub const OFF_NAME: &str = "No flow";
/// The lead's role: the session's own agent, whose bus seat is `Flock`.
pub const LEAD_ROLE: &str = "Flock";
const LEAD_PURPOSE: &str = "Orchestrates, plans and makes the hard calls; the session's own agent";
const SUMMARY: &str = "Lead + workers, a runner and a reviewer.";
const OFF_SUMMARY: &str = "Single agent, no flow.";
/// Copies at once of each definition's node: Flock's `MAX_CONCURRENCY`.
const COPIES: u16 = 32;
// Layout: the definitions in a column, the rest centred on it.
const ROW: f32 = 160.0;

/// The built-in flow for `definitions`: On prompt → the lead (Team lead
/// `Flock`, `@lead`, every tool and MCP server, Debugger) handing work to one
/// node per definition (based on it, `@<role>`, 32 copies); a definition
/// with every tool or `task` listed (none of the bundled three: their agents
/// don't delegate) may hand work to all of them, as `child_tools` allows at
/// depth 1; the lead's `then` → Report
/// to you (chat); limits 32 agents, depth 2; messaging open.
/// `parent_picks_model` (`routing: mixed`) is set on the definitions' nodes:
/// their parent may pick their model per task.
///
/// For the three bundled definitions this is exactly
/// `tests/fixtures/default.dove-flow`.
pub fn default_flow(definitions: &[Definition], parent_picks_model: bool) -> Flow {
    let middle = definitions.len().saturating_sub(1) as f32 * ROW / 2.0;
    let mut nodes = vec![
        Node {
            name: String::new(),
            color: None,
            off: false,
            id: NodeId::new("prompt"),
            at: [0.0, middle - 40.0],
            kind: NodeKind::OnPrompt,
        },
        Node {
            name: String::new(),
            color: None,
            off: false,
            id: NodeId::new("lead"),
            at: [240.0, middle - 64.0],
            kind: NodeKind::TeamLead(AgentNode {
                role: LEAD_ROLE.to_owned(),
                model: "@lead".to_owned(),
                purpose: LEAD_PURPOSE.to_owned(),
                tools: ToolGrants { builtin: every_builtin(), mcp: McpGrants::All },
                limits: AgentLimits::default(),
                parent_picks_model: false,
                ..AgentNode::default()
            }),
        },
    ];
    let mut ids: Vec<NodeId> = Vec::with_capacity(definitions.len());
    for (index, definition) in definitions.iter().enumerate() {
        let id = free_id(&definition.name, &nodes);
        ids.push(id.clone());
        nodes.push(Node {
            name: String::new(),
            color: None,
            off: false,
            id,
            at: [560.0, index as f32 * ROW],
            kind: NodeKind::Agent(AgentNode {
                role: definition.name.clone(),
                model: definition.role.as_deref().map(|role| format!("@{role}")).unwrap_or_default(),
                purpose: definition.description.clone(),
                tools: grants(definition),
                limits: AgentLimits { copies: COPIES, ..AgentLimits::default() },
                definition: Some(definition.name.clone()),
                parent_picks_model,
                ..AgentNode::default()
            }),
        });
    }
    let report = NodeId::new("report");
    nodes.push(Node {
        name: String::new(),
        color: None,
        off: false,
        id: report.clone(),
        at: [880.0, middle - 40.0],
        kind: NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always }),
    });

    let mut wires = Vec::new();
    let mut wire = |kind: WireKind, from: (&NodeId, &str), to: (&NodeId, &str)| {
        wires.push(Wire {
            after_limit: Default::default(),
            ask: None,
            via: Vec::new(),
            id: WireId::new(format!("w{}", wires.len() + 1)),
            kind,
            from: PortRef { node: from.0.clone(), port: PortId::new(from.1) },
            to: PortRef { node: to.0.clone(), port: PortId::new(to.1) },
            retry: None,
        });
    };
    let (prompt, lead) = (NodeId::new("prompt"), NodeId::new("lead"));
    wire(WireKind::RunsNext, (&prompt, "then"), (&lead, "start"));
    wire(WireKind::HandsWorkTo, (&prompt, "task"), (&lead, "task"));
    for id in &ids {
        wire(WireKind::HandsWorkTo, (&lead, "hands"), (id, "task"));
    }
    for (definition, parent) in definitions.iter().zip(&ids) {
        if delegates(definition) {
            for id in &ids {
                wire(WireKind::HandsWorkTo, (parent, "hands"), (id, "task"));
            }
        }
    }
    wire(WireKind::RunsNext, (&lead, "then"), (&report, "report"));

    Flow {
        id: FlowId::new(BUILTIN_ID),
        name: NAME.to_owned(),
        summary: SUMMARY.to_owned(),
        rev: 0,
        limits: FlowLimits::default(),
        talk: TalkMode::Open,
        graph: Graph { comments: Vec::new(), nodes, wires },
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

/// The "No flow" placeholder: valid v1 `.dove-flow` JSON with an empty graph
/// so session persistence (`session_flows`) and `FlowEvent::Loaded` need no
/// wire or schema changes.
pub fn off_flow() -> Flow {
    Flow {
        id: FlowId::new(OFF_ID),
        name: OFF_NAME.to_owned(),
        summary: OFF_SUMMARY.to_owned(),
        rev: 0,
        limits: FlowLimits::default(),
        talk: TalkMode::Open,
        graph: Graph::default(),
        swarms: BTreeMap::new(),
        template: None,
        guards: Vec::new(),
        origin: None,
    }
}

/// Whether a definition's agents get `task` (every tool, or `task` listed).
fn delegates(definition: &Definition) -> bool {
    definition.tools.as_ref().is_none_or(|tools| tools.iter().any(|tool| tool == "task"))
}

fn every_builtin() -> BTreeSet<Builtin> {
    Builtin::ALL.into()
}

/// How the inspector shows a definition's tools: its allow-list as built-in
/// grants (Debugger stays the lead's: today only the lead gets host tools),
/// and its MCP flag as every server or none.
fn grants(definition: &Definition) -> ToolGrants {
    let builtin = match &definition.tools {
        None => every_builtin().into_iter().filter(|tool| *tool != Builtin::Debugger).collect(),
        Some(tools) => tools.iter().filter_map(|tool| builtin_of(tool)).filter(|tool| *tool != Builtin::Debugger).collect(),
    };
    let mcp = if definition.mcp { McpGrants::All } else { McpGrants::default() };
    ToolGrants { builtin, mcp }
}

/// The grant an engine tool belongs to; `None` for what every agent has.
pub fn builtin_of(tool: &str) -> Option<Builtin> {
    Some(match tool {
        "bash" | "service" | "build" => Builtin::Terminal,
        "write" | "edit" => Builtin::EditFiles,
        "debug" => Builtin::Debugger,
        "browser" => Builtin::Browser,
        "computer" => Builtin::Computer,
        "web" => Builtin::Web,
        _ => return None,
    })
}

/// A node id from a definition's name: lowercase letters, digits and `-`,
/// unique among `nodes` (`-2`, `-3`… on a clash).
fn free_id(name: &str, nodes: &[Node]) -> NodeId {
    let mut base: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if base.is_empty() || base == "report" {
        base = format!("agent-{base}").trim_end_matches('-').to_owned();
    }
    let taken = |id: &str| id == "report" || nodes.iter().any(|node| node.id.as_str() == id);
    if !taken(&base) {
        return NodeId::new(base);
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).map(NodeId::new).expect("a free id")
}
