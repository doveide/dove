//! The flow as it is saved: a graph of nodes and wires, the swarms (subflows)
//! its Swarm nodes place, and the flow-wide limits. JSON field names are
//! camelCase; [`crate::FlowFile`] wraps a flow with its format and version.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value as Json};

macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

id!(
    /// A flow's id: a uuid v7, or [`crate::BUILTIN_ID`] for the built-in default.
    FlowId
);
id!(
    /// A node's id, unique in its graph and never reused (`n7`).
    NodeId
);
id!(
    /// A wire's id, unique in its graph (`w3`).
    WireId
);
id!(
    /// A swarm definition's id in [`Flow::swarms`].
    SwarmId
);
id!(
    /// A port of a node: `start`, `task`, `then`, `a`, a swarm output's name…
    /// (the tables are in [`crate::ports`]).
    PortId
);

/// A position in world units (px at 100 % zoom): a node's top-left.
pub type Pos = [f32; 2];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flow {
    pub id: FlowId,
    pub name: String,
    /// The list's second line; generated from the graph when empty.
    #[serde(default)]
    pub summary: String,
    /// Bumped on every save; a chat's snapshot records it.
    #[serde(default)]
    pub rev: u32,
    #[serde(default)]
    pub limits: FlowLimits,
    /// Who may message whom besides parent and children.
    #[serde(default)]
    pub talk: TalkMode,
    /// The top level.
    pub graph: Graph,
    /// Subflows placed by Swarm nodes (copied in on insert, never linked).
    #[serde(default)]
    pub swarms: BTreeMap<SwarmId, Swarm>,
    /// The template it started from (`reverse-engineering`).
    #[serde(default)]
    pub template: Option<String>,
    /// Guards for every agent of the flow, on top of the session's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<GuardRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Swarm {
    pub name: String,
    pub graph: Graph,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub wires: Vec<Wire>,
}

impl Graph {
    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.nodes.iter().find(|node| &node.id == id)
    }

    pub fn wire(&self, id: &WireId) -> Option<&Wire> {
        self.wires.iter().find(|wire| &wire.id == id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: NodeId,
    pub at: Pos,
    #[serde(flatten)]
    pub kind: NodeKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum NodeKind {
    // Agents
    Agent(AgentNode),
    /// An agent that leads its own team: it gets the lead's orchestration
    /// guidance and `flockThinking`.
    TeamLead(AgentNode),
    /// A collapsed subflow; its ports come from its Swarm input and output.
    Swarm { swarm: SwarmId },
    /// Inside a swarm: where the swarm's work comes in.
    SwarmInput,
    /// Inside a swarm: its named result ports (`findings`).
    SwarmOutput { outputs: Vec<String> },
    // Flow control
    Branch { condition: Condition },
    /// Hands the task to `lanes` outputs at once (2..=8).
    Parallel { lanes: u8 },
    /// Joins `inputs` results (2..=8).
    WaitForAll { inputs: u8 },
    LoopUntil { condition: Condition, max_rounds: u8 },
    /// An approval gate.
    AskMeFirst { question: String },
    // Tools
    RunCommand { title: String, command: String, #[serde(default)] timeout_secs: Option<u32> },
    RunTests { title: String, #[serde(default)] filter: Option<String> },
    Build { title: String, #[serde(default)] check_only: bool },
    Commit { message: CommitMessage, #[serde(default)] push: bool },
    /// One MCP tool call; string arguments are templates (`{summary}`).
    McpTool { title: String, server: String, tool: String, #[serde(default)] args: Map<String, Json> },
    // Triggers
    OnPrompt,
    OnPrComment { filter: PrCommentFilter },
    OnFileSave { pattern: String, #[serde(default = "default_debounce")] debounce_ms: u32 },
    OnSchedule { schedule: Schedule },
    // Output
    ReportToYou(ReportNode),
}

fn default_debounce() -> u32 {
    1000
}

impl NodeKind {
    /// The agent configuration of an Agent or Team lead.
    pub fn agent(&self) -> Option<&AgentNode> {
        match self {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => Some(agent),
            _ => None,
        }
    }

    pub fn is_trigger(&self) -> bool {
        matches!(self, NodeKind::OnPrompt | NodeKind::OnPrComment { .. } | NodeKind::OnFileSave { .. } | NodeKind::OnSchedule { .. })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentNode {
    /// "IDA Agent": unique in the flow; its slug is the `task` agent id.
    pub role: String,
    /// A model selector (`anthropic/claude-opus-5-5`, `@worker`, with an
    /// optional `:effort`); empty: the parent's model.
    #[serde(default)]
    pub model: String,
    /// `None`: the selector's suffix, else the parent's.
    #[serde(default)]
    pub effort: Option<Effort>,
    /// What a parent reads to decide when to hand it work.
    #[serde(default)]
    pub purpose: String,
    /// Its own part of the system prompt.
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub tools: ToolGrants,
    #[serde(default)]
    pub limits: AgentLimits,
    /// The result's schema (JSON Schema or JTD, as an agent definition's `output`).
    #[serde(default)]
    pub output: Option<Json>,
    /// Based on an agent definition (`.flock/agents/<name>.md`, the user's or
    /// a bundled one): blank fields and default grants fall back to it.
    #[serde(default)]
    pub definition: Option<String>,
    /// The parent may pick this agent's model per task (`routing: mixed`).
    #[serde(default)]
    pub parent_picks_model: bool,
    /// Guards for this agent only (its copies too), on top of the flow's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<GuardRef>,
}

/// A guard a flow or an agent node turns on: one the user has (by id), or
/// one written into the flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GuardRef {
    /// A guard id (`builtin/same-call`, a file guard's stem).
    Id(String),
    /// A guard written into the flow: `name` is its id, `text` a guard file
    /// (frontmatter, then the message), as `.dove/guards/<name>.md` holds.
    Inline { name: String, text: String },
}

/// Reasoning effort; the names are `dove_llm::Effort`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolGrants {
    /// Besides what every agent has (read, search, files, todo, show_image, lsp reads).
    #[serde(default)]
    pub builtin: BTreeSet<Builtin>,
    #[serde(default)]
    pub mcp: McpGrants,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Builtin {
    /// bash, service, build.
    Terminal,
    /// write, edit, lsp's write operations.
    EditFiles,
    /// dove's `debug` (the Debug panel's debugger).
    Debugger,
    Browser,
    Computer,
    Web,
}

/// Which MCP servers an agent gets: `"all"` (every server, including ones
/// added later) or per server.
#[derive(Clone, Debug, PartialEq)]
pub enum McpGrants {
    All,
    Some(BTreeMap<String, McpGrant>),
}

impl Default for McpGrants {
    fn default() -> Self {
        McpGrants::Some(BTreeMap::new())
    }
}

/// One server's grant: `"all"` its tools, or the listed ones ("2 of 12").
#[derive(Clone, Debug, PartialEq)]
pub enum McpGrant {
    All,
    Only(BTreeSet<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLimits {
    /// Copies at once (1..=64).
    #[serde(default = "one")]
    pub copies: u16,
    /// USD per copy per task.
    #[serde(default)]
    pub budget_per_task: Option<f64>,
    /// Runs in its own copy of the project (isolated).
    #[serde(default)]
    pub own_worktree: bool,
    /// What its finished changes do; `None`: `isolation.merge`.
    #[serde(default)]
    pub merge: Option<MergeMode>,
}

fn one() -> u16 {
    1
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self { copies: 1, budget_per_task: None, own_worktree: false, merge: None }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeMode {
    Patch,
    Markers,
    Review,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowLimits {
    /// USD per run; reaching it pauses the run and asks to continue.
    #[serde(default)]
    pub budget: Option<f64>,
    /// Agents running at once, the whole run.
    #[serde(default = "max_agents")]
    pub max_agents: u16,
    /// How deep hands-work-to nests, swarms included (the conductor or entry agent is 0).
    #[serde(default = "max_depth")]
    pub max_depth: u8,
}

fn max_agents() -> u16 {
    32
}

fn max_depth() -> u8 {
    2
}

impl Default for FlowLimits {
    fn default() -> Self {
        Self { budget: None, max_agents: max_agents(), max_depth: max_depth() }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TalkMode {
    /// Parent and children, plus can-talk wires (copies of one node only
    /// through a can-talk loop on it).
    #[default]
    Wired,
    /// Anyone in the run (the built-in default flow: today's Flock).
    Open,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wire {
    pub id: WireId,
    /// Stored for readability; always [`crate::ports::infer`] of its ends.
    pub kind: WireKind,
    pub from: PortRef,
    pub to: PortRef,
    /// A runs-next back-edge into an agent's `start`: at most this many retries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WireKind {
    RunsNext,
    HandsWorkTo,
    Results,
    CanTalk,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortRef {
    pub node: NodeId,
    pub port: PortId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Condition {
    /// The upstream tool node succeeded.
    Passed,
    /// The value's text contains `text`.
    Contains { text: String },
    /// A structured result's field (`verdict`) equals a value.
    Field { path: String, equals: Json },
    /// The light model answers yes or no from the value.
    Judge { question: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum CommitMessage {
    /// Written by the light model from the staged diff and the run's results.
    Written,
    Template { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PrCommentFilter {
    /// Comments that mention `@flock`.
    Mentions,
    Any,
    /// Comments on pull requests with this label.
    Label { label: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Schedule {
    EveryMinutes { minutes: u32 },
    /// `at` is local `HH:MM`.
    Daily { at: String },
    Weekdays { at: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportNode {
    /// The chat always gets the report (v1: always true).
    #[serde(default = "yes")]
    pub chat: bool,
    #[serde(default)]
    pub destinations: Vec<Destination>,
    #[serde(default)]
    pub when: ReportWhen,
}

fn yes() -> bool {
    true
}

/// Any MCP tool that can post: Slack `post_message`, Linear `create_issue`…
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Destination {
    pub server: String,
    pub tool: String,
    /// String values are templates (`{summary}`, `{report}`, `{status}`…).
    #[serde(default)]
    pub args: Map<String, Json>,
    #[serde(default)]
    pub content: ReportContent,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Its own condition (Linear: only on failure); `None`: the node's.
    #[serde(default)]
    pub when: Option<ReportWhen>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReportWhen {
    #[default]
    Always,
    OnFailure,
    OnSuccess,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReportContent {
    #[default]
    Summary,
    Full,
}

// `"all"` or a map / a list.

#[derive(Deserialize)]
#[serde(untagged)]
enum AllOr<T> {
    Word(String),
    Items(T),
}

fn all_word<E: serde::de::Error>(word: &str) -> Result<(), E> {
    if word == "all" { Ok(()) } else { Err(E::custom(format!("expected \"all\", got \"{word}\""))) }
}

impl Serialize for McpGrants {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            McpGrants::All => serializer.serialize_str("all"),
            McpGrants::Some(servers) => servers.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for McpGrants {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match AllOr::<BTreeMap<String, McpGrant>>::deserialize(deserializer)? {
            AllOr::Word(word) => all_word(&word).map(|()| McpGrants::All),
            AllOr::Items(servers) => Ok(McpGrants::Some(servers)),
        }
    }
}

impl Serialize for McpGrant {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            McpGrant::All => serializer.serialize_str("all"),
            McpGrant::Only(tools) => tools.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for McpGrant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match AllOr::<BTreeSet<String>>::deserialize(deserializer)? {
            AllOr::Word(word) => all_word(&word).map(|()| McpGrant::All),
            AllOr::Items(tools) => Ok(McpGrant::Only(tools)),
        }
    }
}
