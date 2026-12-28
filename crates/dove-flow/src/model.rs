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
    /// A flow's id: a uuid v7, [`crate::BUILTIN_ID`] for the built-in default,
    /// or [`crate::OFF_ID`] for "No flow".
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
    /// Where a flow added from somewhere else came from (the link it was
    /// added from, "pasted"); `None` for flows made here. Its first run asks
    /// first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Swarm {
    pub name: String,
    pub graph: Graph,
    /// Members also get the request the team node got ("Members get: Also
    /// the request"); otherwise only what the Lead sends them.
    #[serde(default, skip_serializing_if = "crate::model::is_false")]
    pub members_get_request: bool,
    /// At most this many questions to members a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<u16>,
    /// At most this much (USD) spent by the team a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub wires: Vec<Wire>,
    /// Titled boxes drawn behind nodes ("Pull it out of IDA and understand it").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<Comment>,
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
    /// What the node is called on the canvas ("Enough?", "Safe?"); blank:
    /// its agent's role, its tool's title or its kind's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// The colour its header and tile take; `None`: its kind's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<NodeColor>,
    /// Turned off: a run passes through it as if it weren't there (its
    /// `then` fires with what came in), and nothing it would do happens.
    #[serde(default, skip_serializing_if = "is_false")]
    pub off: bool,
}

impl Node {
    pub fn new(id: NodeId, at: Pos, kind: NodeKind) -> Self {
        Self { id, at, kind, name: String::new(), color: None, off: false }
    }
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

/// The swatches a node's details offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeColor {
    Teal,
    Indigo,
    Pink,
    Orange,
    Blue,
    Grey,
    Green,
    Yellow,
}

impl NodeColor {
    /// The six a node's details offer, in order.
    pub const SWATCHES: [NodeColor; 6] =
        [NodeColor::Teal, NodeColor::Indigo, NodeColor::Pink, NodeColor::Orange, NodeColor::Blue, NodeColor::Grey];
}

/// A comment box on the canvas: a title over the nodes it frames.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    /// Unique in its graph (`c2`).
    pub id: String,
    pub at: Pos,
    pub size: [f32; 2],
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<NodeColor>,
}

/// What a pin carries: the colour of its dot and what plugs into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinType {
    #[default]
    Text,
    Files,
    YesNo,
    List,
}

impl PinType {
    pub const ALL: [PinType; 4] = [PinType::Text, PinType::Files, PinType::YesNo, PinType::List];

    /// "text", "files", "yes or no", "list".
    pub fn word(self) -> &'static str {
        match self {
            PinType::Text => "text",
            PinType::Files => "files",
            PinType::YesNo => "yes or no",
            PinType::List => "list",
        }
    }
}

/// What an agent returns: its output pin's type and name ("Text as explanation").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Returns {
    #[serde(default)]
    pub ty: PinType,
    pub name: String,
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
    Swarm {
        swarm: SwarmId,
    },
    /// Inside a swarm: where the swarm's work comes in.
    SwarmInput,
    /// Inside a swarm: its named result ports (`findings`).
    SwarmOutput {
        outputs: Vec<String>,
    },
    // Flow control
    Branch {
        condition: Condition,
    },
    /// Hands the task to `lanes` outputs at once (2..=8).
    Parallel {
        lanes: u8,
    },
    /// Joins `inputs` results (2..=8).
    WaitForAll {
        inputs: u8,
    },
    LoopUntil {
        condition: Condition,
        max_rounds: u8,
    },
    /// An approval gate: the run waits for your answer ("Ask you").
    AskMeFirst {
        question: String,
        /// The input pins shown with the question; empty: all of them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        show: Vec<String>,
        #[serde(default)]
        answers: AskAnswers,
        /// Choices' answers, or a typed answer's suggestions.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
        /// How long it waits for an answer; `None`: as long as it takes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_mins: Option<u32>,
        #[serde(default)]
        if_no_answer: NoAnswer,
        /// A system notification when it asks.
        #[serde(default = "yes")]
        notify: bool,
    },
    // Tools
    RunCommand {
        title: String,
        command: String,
        #[serde(default)]
        timeout_secs: Option<u32>,
    },
    RunTests {
        title: String,
        #[serde(default)]
        filter: Option<String>,
        /// The command that runs the tests; `None`: the one dove detects
        /// (cargo test, pytest, npm test, …).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    Build {
        title: String,
        #[serde(default)]
        check_only: bool,
    },
    Commit {
        message: CommitMessage,
        #[serde(default)]
        push: bool,
    },
    /// Commits what the run changed on a new branch, pushes it and opens a
    /// pull request (`gh pr create`); `title` blank: written from the changes.
    OpenPullRequest {
        #[serde(default)]
        title: String,
        #[serde(default)]
        draft: bool,
    },
    /// One MCP tool call; string arguments are templates (`{summary}`).
    McpTool {
        title: String,
        server: String,
        tool: String,
        #[serde(default)]
        args: Map<String, Json>,
    },
    // Triggers
    OnPrompt,
    OnPrComment {
        filter: PrCommentFilter,
    },
    OnFileSave {
        pattern: String,
        #[serde(default = "default_debounce")]
        debounce_ms: u32,
    },
    OnSchedule {
        schedule: Schedule,
    },
    /// A pull request merged into `branch` (`None`: the repository's default branch).
    OnMerge {
        #[serde(default)]
        branch: Option<String>,
    },
    /// A new GitHub issue (with `label`, when set).
    OnIssue {
        #[serde(default)]
        label: Option<String>,
    },
    /// A pull request opened against `branch` (`None`: any).
    OnPullRequest {
        #[serde(default)]
        branch: Option<String>,
    },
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
        matches!(
            self,
            NodeKind::OnPrompt
                | NodeKind::OnPrComment { .. }
                | NodeKind::OnFileSave { .. }
                | NodeKind::OnSchedule { .. }
                | NodeKind::OnMerge { .. }
                | NodeKind::OnIssue { .. }
                | NodeKind::OnPullRequest { .. }
        )
    }

    /// An Ask me node asking `question`, answered with Approve / Change….
    pub fn ask_me_first(question: impl Into<String>) -> Self {
        NodeKind::AskMeFirst {
            question: question.into(),
            show: Vec::new(),
            answers: AskAnswers::default(),
            choices: Vec::new(),
            wait_mins: None,
            if_no_answer: NoAnswer::default(),
            notify: true,
        }
    }
}

/// How an Ask me node is answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AskAnswers {
    /// Approve, or Change…: send it back to a step with a note.
    #[default]
    ApproveChange,
    /// One of its `choices`.
    Choices,
    /// Words of your own (its `choices` are suggestions).
    Typed,
}

/// What an Ask me node does when nobody answers in time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoAnswer {
    /// "Stop the run": nothing is lost and it can be answered and resumed later.
    #[default]
    Stop,
    /// Go on as if approved.
    Approve,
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
    /// Its output pin: type and name; `None`: text called `result`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<Returns>,
    /// The task's conversation so far is sent along ("What it gets").
    #[serde(default, skip_serializing_if = "is_false")]
    pub sees_conversation: bool,
    /// Without the project's files: no read, search or lsp tools, only what
    /// is plugged in ("Project files, read only" switched off).
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_project_files: bool,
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

impl Builtin {
    pub const ALL: [Builtin; 6] =
        [Builtin::Terminal, Builtin::EditFiles, Builtin::Debugger, Builtin::Browser, Builtin::Computer, Builtin::Web];

    /// What it gives an agent, in a few words (Build with AI's model reads them).
    pub fn gives(self) -> &'static str {
        match self {
            Builtin::Terminal => "a terminal: bash, services, builds",
            Builtin::EditFiles => "writing and editing the project's files",
            Builtin::Debugger => "dove's debugger",
            Builtin::Browser => "a web browser it drives",
            Builtin::Computer => "the computer's screen, mouse and keys",
            Builtin::Web => "web search and fetching pages",
        }
    }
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
    /// Project-relative file ownership globs (`src/auth/**`, `tests/*.rs`).
    /// Empty means unrestricted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<String>,
}

fn one() -> u16 {
    1
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self { copies: 1, budget_per_task: None, own_worktree: false, merge: None, owns: Vec::new() }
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
    /// What happens when a run reaches `budget`.
    #[serde(default, skip_serializing_if = "OnBudget::is_pause")]
    pub on_budget: OnBudget,
}

/// A run that reached its flow's limit: paused until you say, or stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OnBudget {
    #[default]
    Pause,
    Stop,
}

impl OnBudget {
    fn is_pause(&self) -> bool {
        *self == OnBudget::Pause
    }
}

fn max_agents() -> u16 {
    32
}

fn max_depth() -> u8 {
    2
}

impl Default for FlowLimits {
    fn default() -> Self {
        Self { budget: None, max_agents: max_agents(), max_depth: max_depth(), on_budget: OnBudget::Pause }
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
    /// A back-edge's limit reached: what happens next.
    #[serde(default, skip_serializing_if = "AfterLimit::is_default")]
    pub after_limit: AfterLimit,
    /// An agent's `hands` into another's `task` drawn as "can ask": what
    /// for, how often, and whether the other may ask back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<Ask>,
    /// Reroute dots the wire bends through, in order (world units).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub via: Vec<Pos>,
}

impl Wire {
    pub fn new(id: WireId, kind: WireKind, from: PortRef, to: PortRef) -> Self {
        Self { id, kind, from, to, retry: None, after_limit: AfterLimit::default(), ask: None, via: Vec::new() }
    }
}

/// What a loop does once its back-edge has gone round `retry` times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AfterLimit {
    /// The run stops and says why.
    #[default]
    StopAndTell,
    /// The check's other way out (its `yes`) fires as if it had passed.
    GoOn,
}

impl AfterLimit {
    fn is_default(&self) -> bool {
        *self == AfterLimit::default()
    }
}

/// "Reverser can ask Coder": what for, at most how many times a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    #[serde(default)]
    pub purpose: String,
    #[serde(default = "three")]
    pub max: u8,
    /// The asked agent may ask back.
    #[serde(default)]
    pub both_ways: bool,
}

impl Default for Ask {
    fn default() -> Self {
        Self { purpose: String::new(), max: three(), both_ways: false }
    }
}

fn three() -> u8 {
    3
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
    /// The light model (or `model`, a selector) answers yes or no from the
    /// value, and says why on the Check's `reason`.
    Judge {
        question: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        model: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum CommitMessage {
    /// Written by the light model from the staged diff and the run's results.
    Written,
    Template {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum PrCommentFilter {
    /// Comments that mention `@flock`.
    Mentions,
    Any,
    /// Comments on pull requests with this label.
    Label {
        label: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Schedule {
    EveryMinutes {
        minutes: u32,
    },
    /// `at` is local `HH:MM`.
    Daily {
        at: String,
    },
    Weekdays {
        at: String,
    },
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
