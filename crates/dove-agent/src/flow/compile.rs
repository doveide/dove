//! A flow → what each agent node runs with (flow-design.md §3.2). Owned by
//! the agents-on-flows slice.
//!
//! Every Agent and Team lead node, swarms' included, becomes a synthesized
//! [`AgentDef`]: its role's slug names it in `task`, its purpose describes
//! it, its grants become the engine tools it may use. Hands-work-to wires
//! become each agent's children (the entries of its `task` tool), can-talk
//! wires the bus's [`TalkPolicy`]. A node based on a definition whose grants
//! are that definition's own runs the definition unchanged: that is how the
//! built-in flow stays today's Flock, byte for byte.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::Arc,
};

use dove_flow::{
    AgentNode, Builtin, Definition, Flow, FlowLimits, Graph, McpGrant, McpGrants, NodeId, NodeKind, Problem, Severity, SwarmId, TalkMode,
    Target, ToolGrants, WireKind,
    verify::{ProofReport, VerifyPolicy, Violation, ViolationTier, verify_flow},
};

use super::{NodePath, TalkPolicy};
use crate::{
    roles::Routing,
    subagent::{AgentDef, MergeMode},
};

/// How a session's prompts reach the graph (flow-design.md §3.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunMode {
    /// No flow: the session runs as a single solo agent without creating
    /// flow runs, delegating to subagents, or exposing Flock bus tools.
    Off,
    /// On prompt leads to an agent first: that agent is the session's own
    /// (the chat's lead), its turns are the runs.
    Entry,
    /// On prompt leads to flow control first: the session's agent runs no
    /// model; each prompt is a run of the graph, a follow-up after a run starts
    /// a new one with the last report as context.
    Conductor,
}

/// A flow ready to run: one per session (and again after `SetFlow`).
pub(crate) struct Compiled {
    pub flow: Arc<Flow>,
    pub mode: RunMode,
    /// The entry agent ([`RunMode::Entry`]).
    pub entry: Option<NodePath>,
    /// Every agent node, swarms' included (`swarm-node/inner-node`).
    pub agents: HashMap<NodePath, CompiledAgent>,
    pub limits: FlowLimits,
    /// `None`: messaging is open (the built-in flow), as Flock's bus always was.
    pub talk: Option<Arc<TalkPolicy>>,
    /// `(caller, asked)` pairs that exist only because a `both_ways` "can ask"
    /// wire lets `caller` ask its parent `asked` back (with no forward `hands`
    /// wire from `caller` to `asked`).
    pub ask_backs: HashSet<(NodePath, NodePath)>,
    /// Static FlowIR verification report computed when this flow was compiled.
    pub verification: ProofReport,
    /// True when compiled with `--allow-unsafe-flow` / [`CompileOptions::allow_unsafe`].
    pub allow_unsafe: bool,
}

/// Options controlling static safety verification during flow compilation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompileOptions {
    /// Allow compilation even when static FlowIR verification reports hard-blocking
    /// errors (V01 tainted sink, V03 shared-worktree writers, V06 provable deadlock).
    /// Structural validation errors still fail compilation.
    pub allow_unsafe: bool,
}

/// One agent node as the spawner runs its copies.
pub(crate) struct CompiledAgent {
    pub path: NodePath,
    /// Synthesized: `name` = the role's slug (the `task` agent id),
    /// `description` = its purpose, `tools` = the grants' engine tools,
    /// `model` = `[selector]`, `thinking` = effort, `output`, `mcp`,
    /// `isolated` = own worktree, `system_prompt` = its instructions (a
    /// definition's when it is based on one and they are blank).
    pub def: AgentDef,
    pub mcp: McpAllow,
    /// Host tools it gets (`debug` for Debugger).
    pub host_tools: Vec<&'static str>,
    /// Its hands-work-to targets (a Swarm: its inner entry agent).
    pub children: Vec<NodePath>,
    /// A Team lead: the lead's orchestration guidance and `flockThinking`.
    pub leads: bool,
    pub copies: u16,
    pub budget_per_task: Option<f64>,
    pub merge: Option<MergeMode>,
    pub parent_picks_model: bool,
    /// Its tools come from grants without Edit files: `lsp`'s renames and
    /// code actions, which write, are refused.
    pub read_only_lsp: bool,
    /// The node's own instructions (blank: none), for the entry agent's
    /// system prompt.
    pub instructions: String,
    /// The node's role as the user named it (`Summarizer`).
    pub role: String,
    /// The guards its node turns on (on top of the flow's).
    pub guards: Vec<dove_flow::GuardRef>,
    /// Project-relative file ownership globs enforced at runtime (`AgentLimits::owns`).
    pub owns: Vec<String>,
}

/// The MCP surface an agent gets: a view of the session's frozen snapshot.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum McpAllow {
    None,
    All,
    Servers(BTreeMap<String, McpGrant>),
}

impl McpAllow {
    /// Whether `tool` (the server's own name) of `server` is granted.
    pub fn allows(&self, server: &str, tool: &str) -> bool {
        match self {
            McpAllow::None => false,
            McpAllow::All => true,
            McpAllow::Servers(servers) => match servers.get(server) {
                Some(McpGrant::All) => true,
                Some(McpGrant::Only(tools)) => tools.contains(tool),
                None => false,
            },
        }
    }

    /// Whether any of `server`'s tools is granted.
    pub fn allows_server(&self, server: &str) -> bool {
        match self {
            McpAllow::None => false,
            McpAllow::All => true,
            McpAllow::Servers(servers) => servers.contains_key(server),
        }
    }

    fn of(grants: &McpGrants) -> Self {
        match grants {
            McpGrants::All => McpAllow::All,
            McpGrants::Some(servers) if servers.is_empty() => McpAllow::None,
            McpGrants::Some(servers) => McpAllow::Servers(servers.clone()),
        }
    }
}

impl Compiled {
    /// No flow: one solo agent with no graph, subagents, or bus tools.
    pub fn off() -> Self {
        Self {
            flow: Arc::new(dove_flow::off_flow()),
            mode: RunMode::Off,
            entry: None,
            agents: HashMap::new(),
            limits: FlowLimits::default(),
            talk: None,
            ask_backs: HashSet::new(),
            verification: ProofReport::default(),
            allow_unsafe: false,
        }
    }

    /// The built-in "Flock (default)".
    pub fn is_builtin(&self) -> bool {
        self.flow.id.as_str() == dove_flow::BUILTIN_ID
    }

    /// Whether flow execution is turned off for this session ("No flow").
    pub fn is_off(&self) -> bool {
        self.mode == RunMode::Off || self.flow.id.as_str() == dove_flow::OFF_ID
    }

    /// Whether this is a user or project custom flow (neither the built-in
    /// Default team nor No flow).
    pub fn is_custom(&self) -> bool {
        !self.is_builtin() && !self.is_off()
    }

    pub fn agent(&self, path: &str) -> Option<&CompiledAgent> {
        self.agents.get(path)
    }

    /// Whether steps run after `node`, other than Report to you.
    pub fn steps_follow(&self, node: &str) -> bool {
        let graph = &self.flow.graph;
        let reports = |id: &str| graph.nodes.iter().any(|node| node.id.as_str() == id && matches!(node.kind, NodeKind::ReportToYou(_)));
        let mut next = graph.wires.iter().filter(|wire| wire.kind == WireKind::RunsNext && wire.retry.is_none());
        next.any(|wire| wire.from.node.as_str() == node && !reports(wire.to.node.as_str()))
    }

    /// The agents `parent` may hand work to, in wire order (`None`: the
    /// conductor, which hands work only through the graph).
    pub fn children_of(&self, parent: Option<&NodePath>) -> Vec<&CompiledAgent> {
        let Some(parent) = parent.and_then(|parent| self.agents.get(parent)) else { return Vec::new() };
        parent.children.iter().filter_map(|child| self.agents.get(child)).collect()
    }

    /// The child of `parent` that `task` names `name`.
    pub fn child_named(&self, parent: Option<&NodePath>, name: &str) -> Option<&CompiledAgent> {
        self.children_of(parent).into_iter().find(|child| child.def.name == name)
    }

    /// How deep hands-work-to nests (the session's agent is depth 0).
    pub fn max_depth(&self) -> usize {
        usize::from(self.limits.max_depth)
    }
}

/// What the default-flow generator needs of a discovered definition.
pub(crate) fn definition(def: &AgentDef) -> Definition {
    Definition {
        name: def.name.clone(),
        description: def.description.clone(),
        role: def.role.clone(),
        tools: def.tools.clone(),
        mcp: def.mcp,
    }
}

/// Convert static FlowIR verification findings into [`Problem`] entries using the
/// tiered enforcement policy: hard-blocking violations (V01, V03, V06, V07, V08, V09) are `Error`
/// unless `allow_unsafe` is set; advisory diagnostics are always `Warning`.
pub(crate) fn verify_problems(flow: &Flow, allow_unsafe: bool) -> (ProofReport, Vec<Problem>) {
    let report = verify_flow(flow, VerifyPolicy::default());
    let problems = report
        .violations
        .iter()
        .map(|violation| {
            let blocking = violation.tier(flow) == ViolationTier::Blocking;
            let severity = if blocking && !allow_unsafe { Severity::Error } else { Severity::Warning };
            let target = |id: &NodeId| -> Target {
                if let Some((prefix, inner)) = id.as_str().rsplit_once('/') {
                    let scope = flow.swarms.contains_key(&SwarmId::new(prefix)).then(|| SwarmId::new(prefix));
                    Target::Node { scope, node: NodeId::new(inner) }
                } else {
                    Target::Node { scope: None, node: id.clone() }
                }
            };
            let at = match violation {
                Violation::TaintedSink { sink, .. }
                | Violation::MissingApprovalDominance { sink, .. }
                | Violation::StaleTestWitness { sink, .. } => vec![target(sink)],
                Violation::ApprovalReplay { gate, .. } => vec![target(gate)],
                Violation::AliasedWorktree { parallel, .. } => vec![target(parallel)],
                Violation::MutuallyExclusiveJoin { join, .. } => vec![target(join)],
                Violation::HeadlessBudgetPause { trigger, .. } => vec![target(trigger)],
                Violation::UnmergedWorktreePublish { agent, sink, .. } | Violation::UngatedWorktreePublish { agent, sink, .. } => {
                    vec![target(agent), target(sink)]
                }
                Violation::InvalidOutputSchema { node, .. } | Violation::InvalidOwnershipGlob { node, .. } => vec![target(node)],
                Violation::UnknownFieldReference { node, upstream, .. } => {
                    let mut targets = vec![target(node)];
                    for up in upstream {
                        let t = target(up);
                        if !targets.contains(&t) {
                            targets.push(t);
                        }
                    }
                    targets
                }
                Violation::OverlappingOwnership { parallel, left, right, .. } => {
                    let mut targets = vec![target(left), target(right)];
                    let p = target(parallel);
                    if !targets.contains(&p) {
                        targets.push(p);
                    }
                    targets
                }
            };
            let message = if blocking {
                let prefix = if allow_unsafe { "Flow verification override" } else { "Flow verification failed" };
                let hint = if allow_unsafe { "" } else { " Pass --allow-unsafe-flow to override." };
                format!("{prefix} [{}] ({violation}).{hint}", violation.code())
            } else {
                format!("Flow verification advisory [{}] ({violation}).", violation.code())
            };
            Problem { code: violation.code(), severity, at, message }
        })
        .collect();
    (report, problems)
}

/// Compile `flow` against the discovered agent definitions (nodes based on
/// one take its prompt, tools, schema and MCP flag when they leave them
/// blank) and the routing; the structural and hard-blocking verification
/// errors when it can't run.
#[allow(dead_code)] // Convenience default-strict entry point used by unit tests and callers.
pub(crate) fn compile(flow: &Flow, definitions: &[AgentDef], routing: Routing) -> Result<Compiled, Vec<Problem>> {
    compile_with(flow, definitions, routing, CompileOptions::default())
}

/// Compile `flow` with explicit [`CompileOptions`] (e.g. `allow_unsafe`).
pub(crate) fn compile_with(
    flow: &Flow,
    definitions: &[AgentDef],
    routing: Routing,
    options: CompileOptions,
) -> Result<Compiled, Vec<Problem>> {
    let errors: Vec<Problem> = dove_flow::validate(flow).into_iter().filter(|problem| problem.severity == Severity::Error).collect();
    if !errors.is_empty() {
        return Err(errors);
    }
    let (verification, verify_issues) = verify_problems(flow, options.allow_unsafe);
    let blocking: Vec<Problem> = verify_issues.into_iter().filter(|problem| problem.severity == Severity::Error).collect();
    if !blocking.is_empty() {
        return Err(blocking);
    }
    Ok(build(flow, definitions, routing, false, verification, options.allow_unsafe))
}

/// The built-in flow for this session's definitions, compiled: today's Flock.
pub(crate) fn builtin(definitions: &[AgentDef], routing: Routing) -> Compiled {
    let defs: Vec<Definition> = definitions.iter().map(definition).collect();
    let flow = dove_flow::default_flow(&defs, routing == Routing::Mixed);
    let verification = ProofReport { violations: Vec::new(), tainted_nodes: BTreeMap::new(), dominators: BTreeMap::new() };
    build(&flow, definitions, routing, true, verification, false)
}

/// `verbatim`: every node based on a definition runs it unchanged (the
/// built-in flow, generated from them).
fn build(
    flow: &Flow,
    definitions: &[AgentDef],
    _routing: Routing,
    verbatim: bool,
    verification: ProofReport,
    allow_unsafe: bool,
) -> Compiled {
    let mut scopes = Vec::new();
    collect_scopes(flow, &flow.graph, "", &mut scopes, 0);
    let (mode, entry) = entry_of(flow);

    // Agent nodes first: their names are deduplicated in path order.
    let mut agents: HashMap<NodePath, CompiledAgent> = HashMap::new();
    let mut names: HashSet<String> = HashSet::new();
    for (prefix, graph) in &scopes {
        for node in &graph.nodes {
            let (agent, leads) = match &node.kind {
                NodeKind::Agent(agent) => (agent, false),
                NodeKind::TeamLead(agent) => (agent, true),
                _ => continue,
            };
            let path: NodePath = format!("{prefix}{}", node.id).into();
            let is_entry = entry.as_ref() == Some(&path);
            let compiled = compile_agent(path.clone(), agent, leads, is_entry, definitions, verbatim, &mut names);
            agents.insert(path, compiled);
        }
    }
    // Hands-work-to and can-talk wires, per scope.
    let mut talk = TalkPolicy::default();
    let mut forward_hands: HashSet<(NodePath, NodePath)> = HashSet::new();
    let mut ask_backs: HashSet<(NodePath, NodePath)> = HashSet::new();
    for (prefix, graph) in &scopes {
        let resolve = |node: &dove_flow::NodeId| -> Option<NodePath> {
            let target = graph.node(node)?;
            match &target.kind {
                NodeKind::Agent(_) | NodeKind::TeamLead(_) => Some(format!("{prefix}{node}").into()),
                NodeKind::Swarm { swarm } => {
                    let inner = flow.swarms.get(swarm)?;
                    let entry = swarm_entry(&inner.graph)?;
                    Some(format!("{prefix}{node}/{entry}").into())
                }
                _ => None,
            }
        };
        for wire in &graph.wires {
            match wire.kind {
                WireKind::HandsWorkTo if wire.from.port.as_str() == "hands" => {
                    let (Some(from), Some(to)) = (resolve(&wire.from.node), resolve(&wire.to.node)) else { continue };
                    forward_hands.insert((from.clone(), to.clone()));
                    // "Both ways": the asked agent may ask back.
                    if wire.ask.as_ref().is_some_and(|ask| ask.both_ways) {
                        ask_backs.insert((to.clone(), from.clone()));
                        if let Some(asked) = agents.get_mut(&to)
                            && !asked.children.contains(&from)
                        {
                            asked.children.push(from.clone());
                        }
                    }
                    if let Some(parent) = agents.get_mut(&from)
                        && !parent.children.contains(&to)
                    {
                        parent.children.push(to);
                    }
                }
                WireKind::CanTalk => {
                    let (Some(from), Some(to)) = (resolve(&wire.from.node), resolve(&wire.to.node)) else { continue };
                    let id: Arc<str> = format!("{prefix}{}", wire.id).into();
                    talk.wires.insert((from.clone(), to.clone()), id.clone());
                    talk.wires.insert((to.clone(), from.clone()), id);
                    // "At most": per run, the asker's way round (and back when both ways).
                    if let Some(ask) = &wire.ask {
                        let max = u32::from(ask.max.max(1));
                        *talk.asks.entry((from.clone(), to.clone())).or_default() += max;
                        if ask.both_ways {
                            *talk.asks.entry((to.clone(), from.clone())).or_default() += max;
                        }
                    }
                    talk.pairs.insert((from, to));
                }
                _ => {}
            }
        }
    }
    ask_backs.retain(|pair| !forward_hands.contains(pair));
    let talk = (flow.talk == TalkMode::Wired).then(|| Arc::new(talk));
    Compiled { flow: Arc::new(flow.clone()), mode, entry, agents, limits: flow.limits.clone(), talk, ask_backs, verification, allow_unsafe }
}

/// Every graph of the flow with its path prefix (`""`, `"s1/"`, …): the top
/// level and each placed swarm, recursively.
fn collect_scopes<'a>(flow: &'a Flow, graph: &'a Graph, prefix: &str, out: &mut Vec<(String, &'a Graph)>, depth: usize) {
    out.push((prefix.to_owned(), graph));
    // A swarm placed inside itself can't be expanded forever.
    if depth > 8 {
        return;
    }
    for node in &graph.nodes {
        if let NodeKind::Swarm { swarm } = &node.kind
            && let Some(inner) = flow.swarms.get(swarm)
        {
            collect_scopes(flow, &inner.graph, &format!("{prefix}{}/", node.id), out, depth + 1);
        }
    }
}

/// A swarm's inner entry agent: the first agent its Swarm input reaches.
fn swarm_entry(graph: &Graph) -> Option<String> {
    let input = graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput))?;
    first_agents(graph, &input.id).0.into_iter().next()
}

/// The agents `start` reaches first through runs-next wires (and its own
/// work outputs), and whether a Parallel or a swarm came before any agent.
fn first_agents(graph: &Graph, start: &dove_flow::NodeId) -> (Vec<String>, bool) {
    let mut found: Vec<String> = Vec::new();
    let mut fans_out = false;
    let mut seen: HashSet<&str> = HashSet::from([start.as_str()]);
    let mut queue: VecDeque<&dove_flow::NodeId> = VecDeque::from([start]);
    while let Some(at) = queue.pop_front() {
        for wire in graph.wires.iter().filter(|wire| &wire.from.node == at) {
            let from_start = at == start;
            let follows = match wire.kind {
                WireKind::RunsNext => true,
                // The trigger's own `task` (it hands the prompt on).
                WireKind::HandsWorkTo => from_start && wire.from.port.as_str() != "hands",
                _ => false,
            };
            if !follows || wire.retry.is_some() {
                continue;
            }
            let Some(target) = graph.node(&wire.to.node) else { continue };
            match &target.kind {
                NodeKind::Agent(_) | NodeKind::TeamLead(_) => {
                    if !found.iter().any(|id| id == target.id.as_str()) {
                        found.push(target.id.to_string());
                    }
                }
                NodeKind::Parallel { .. } | NodeKind::Swarm { .. } => fans_out = true,
                _ => {
                    if seen.insert(target.id.as_str()) {
                        queue.push_back(&target.id);
                    }
                }
            }
        }
    }
    (found, fans_out)
}

/// Entry-agent mode when On prompt reaches exactly one agent first, not
/// through a fan-out (the rule validation uses too); else the conductor runs
/// the graph.
fn entry_of(flow: &Flow) -> (RunMode, Option<NodePath>) {
    match dove_flow::validate::entry_agent(flow) {
        Some(agent) => (RunMode::Entry, Some(agent.as_str().into())),
        None => (RunMode::Conductor, None),
    }
}

/// The engine tools every agent has.
const ALWAYS: [&str; 8] = ["read", "search", "files", "plan", "show_image", "lsp", "memory_recall", "memory_read"];
/// The always-on tools that read the project: dropped when a node has
/// "Project files, read only" switched off.
const PROJECT_TOOLS: [&str; 4] = ["read", "search", "files", "lsp"];

/// A grant's engine tools.
fn engine_tools(grant: Builtin) -> &'static [&'static str] {
    match grant {
        Builtin::Terminal => &["bash", "service", "build"],
        Builtin::EditFiles => &["write", "edit"],
        // A host tool (`host_tools`).
        Builtin::Debugger => &[],
        Builtin::Browser => &["browser"],
        Builtin::Computer => &["computer"],
        Builtin::Web => &["web"],
    }
}

/// How a definition's tools and MCP flag read as grants (what the built-in
/// flow's nodes carry): every built-in but Debugger when it lists none.
fn definition_grants(def: &AgentDef) -> ToolGrants {
    let builtin: BTreeSet<Builtin> = match &def.tools {
        None => [Builtin::Terminal, Builtin::EditFiles, Builtin::Browser, Builtin::Computer, Builtin::Web].into(),
        Some(tools) => {
            tools.iter().filter_map(|tool| dove_flow::default::builtin_of(tool)).filter(|grant| *grant != Builtin::Debugger).collect()
        }
    };
    ToolGrants { builtin, mcp: if def.mcp { McpGrants::All } else { McpGrants::default() } }
}

/// `IDA Agent` → `ida_agent`, `C++ Agent` → `cpp_agent`.
pub(crate) fn slug(role: &str) -> String {
    let mut out = String::new();
    for c in role.trim().chars() {
        let c = if c == '+' { 'p' } else { c };
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_owned();
    if out.is_empty() { "agent".to_owned() } else { out }
}

fn effort(effort: dove_flow::Effort) -> dove_llm::Effort {
    match effort {
        dove_flow::Effort::Low => dove_llm::Effort::Low,
        dove_flow::Effort::Medium => dove_llm::Effort::Medium,
        dove_flow::Effort::High => dove_llm::Effort::High,
        dove_flow::Effort::XHigh => dove_llm::Effort::XHigh,
        dove_flow::Effort::Max => dove_llm::Effort::Max,
    }
}

fn merge_mode(mode: dove_flow::MergeMode) -> MergeMode {
    match mode {
        dove_flow::MergeMode::Patch => MergeMode::Patch,
        dove_flow::MergeMode::Markers => MergeMode::Markers,
        dove_flow::MergeMode::Review => MergeMode::Review,
    }
}

fn compile_agent(
    path: NodePath,
    node: &AgentNode,
    leads: bool,
    is_entry: bool,
    definitions: &[AgentDef],
    verbatim: bool,
    names: &mut HashSet<String>,
) -> CompiledAgent {
    let based = node.definition.as_deref().and_then(|name| definitions.iter().find(|def| def.name == name));
    // The definition's own name when the node keeps it (so `task` still
    // names it as before), else the role's slug.
    let base = match based {
        Some(def) if node.role == def.name => def.name.clone(),
        _ => slug(&node.role),
    };
    let mut name = base.clone();
    let mut n = 2;
    while !names.insert(name.clone()) {
        name = format!("{base}_{n}");
        n += 1;
    }
    let unchanged = based.is_some_and(|def| verbatim || node.tools == definition_grants(def));
    let mut def = match based {
        Some(def) => AgentDef { name, ..def.clone() },
        None => AgentDef {
            name,
            description: String::new(),
            tools: None,
            role: None,
            model: Vec::new(),
            thinking: None,
            output: None,
            mcp: false,
            isolated: false,
            system_prompt: String::new(),
        },
    };
    let mut read_only_lsp = false;
    let mcp = if unchanged && !node.no_project_files {
        if def.mcp { McpAllow::All } else { McpAllow::None }
    } else {
        let grants = &node.tools.builtin;
        let everything = [Builtin::Terminal, Builtin::EditFiles, Builtin::Browser, Builtin::Computer, Builtin::Web]
            .iter()
            .all(|grant| grants.contains(grant));
        def.tools = (!everything || node.no_project_files).then(|| {
            let mut tools: Vec<String> = ALWAYS
                .iter()
                .filter(|tool| !node.no_project_files || !PROJECT_TOOLS.contains(tool))
                .map(|tool| (*tool).to_owned())
                .collect();
            if is_entry {
                tools.push("ask".to_owned());
            }
            for grant in grants {
                tools.extend(engine_tools(*grant).iter().map(|tool| (*tool).to_owned()));
            }
            tools
        });
        read_only_lsp = !grants.contains(&Builtin::EditFiles);
        McpAllow::of(&node.tools.mcp)
    };
    def.mcp = mcp != McpAllow::None;
    if !node.purpose.trim().is_empty() {
        def.description = node.purpose.trim().to_owned();
    }
    let selector = node.model.trim();
    let keeps_role = based.is_some_and(|def| def.role.as_deref().is_some_and(|role| selector == format!("@{role}")));
    if !selector.is_empty() && !keeps_role {
        def.model.insert(0, selector.to_owned());
        if based.is_none() {
            def.role = selector.strip_prefix('@').map(|role| role.split(':').next().unwrap_or(role).to_owned());
        }
    }
    if let Some(level) = node.effort {
        def.thinking = Some(effort(level));
    }
    if let Some(output) = &node.output {
        def.output = Some(crate::tools::yield_::normalize_schema(output.clone()));
    }
    def.isolated |= node.limits.own_worktree;
    if !node.instructions.trim().is_empty() {
        def.system_prompt = node.instructions.trim().to_owned();
    } else if based.is_none() {
        def.system_prompt = def.description.clone();
    }
    let host_tools = if node.tools.builtin.contains(&Builtin::Debugger) { vec!["debug"] } else { Vec::new() };
    CompiledAgent {
        path,
        def,
        mcp,
        host_tools,
        children: Vec::new(),
        leads,
        copies: node.limits.copies.max(1),
        budget_per_task: node.limits.budget_per_task.filter(|budget| *budget > 0.0),
        merge: node.limits.merge.map(merge_mode),
        parent_picks_model: node.parent_picks_model,
        read_only_lsp,
        instructions: node.instructions.trim().to_owned(),
        role: node.role.trim().to_owned(),
        guards: node.guards.clone(),
        owns: node.limits.owns.clone(),
    }
}

#[cfg(test)]
mod tests;
