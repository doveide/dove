//! Structural rules (F01–F19, W01–W04, W06, W07 of the design): pure and fast, run on
//! every edit. The models' rules (C01, C02, C06: a node's model is in the
//! list, signed in, thinks as hard as asked) run against an injected
//! [`ModelAvailability`] ([`check_models`], [`validate_with`]); the MCP
//! servers' rules (C03–C05) are `dove_agent::flow::check`'s.
//!
//! The rules read the graph the way the runtime runs it:
//! - a node *runs* when a wire reaches one of the inputs that activate it
//!   ([`activates`]) from a node that runs, starting at the triggers (and a
//!   swarm's Swarm input);
//! - an agent (or a swarm) is *run by the flow* when a runs-next wire that
//!   isn't a retry reaches its `start`, or the flow hands its `task` work (a
//!   trigger's or a Parallel lane's `task`); it is *delegated* when another
//!   agent's `hands` reach its `task`;
//! - the *entry agent* ([`entry_agent`]) is the one agent On prompt reaches
//!   before any other agent, not through a Parallel: it answers the chat at
//!   depth 0. Every other agent the flow runs is depth 1, a delegated one its
//!   parent's depth + 1, and a swarm's agents count from the swarm's depth.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use crate::{
    BUILTIN_ID,
    model::{
        AgentNode, Builtin, Destination, Effort, Flow, Graph, Node, NodeId, NodeKind, PortRef, PrCommentFilter, Schedule, Swarm, SwarmId,
        Wire, WireId, WireKind,
    },
    ports::{self, Port, PortType},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Blocks Test run and choosing the flow for a project; never saving.
    Error,
    Warning,
}

/// What a problem points at; the editor selects and frames it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A node, inside the swarm `scope` when there is one.
    Node {
        scope: Option<SwarmId>,
        node: NodeId,
    },
    Wire {
        scope: Option<SwarmId>,
        wire: WireId,
    },
    /// The flow's own settings (limits, messaging).
    Flow,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    /// `F06`, `W01`, `C02`…
    pub code: &'static str,
    pub severity: Severity,
    pub at: Vec<Target>,
    /// As the editor shows it: "‘Docs reader’ never runs: nothing starts it or hands it work."
    pub message: String,
}

/// Every structural problem of `flow`, errors first, then by code.
///
/// A flow with triggers but no On prompt (On PR comment → agents → Report)
/// is valid: its triggers start it. Whether a *chat* can run it is
/// [`chat_problem`]'s question, asked where a flow is picked for a chat.
pub fn validate(flow: &Flow) -> Vec<Problem> {
    let mut problems = Vec::new();
    let top = Scope::new(flow, None, &flow.graph);
    flow_rules(flow, &top, &mut problems);
    graph_rules(&top, &mut problems);
    for (id, swarm) in &flow.swarms {
        graph_rules(&Scope::new(flow, Some(id), &swarm.graph), &mut problems);
    }
    swarm_rules(flow, &mut problems);
    agent_rules(flow, &mut problems);
    depth_rule(flow, &mut problems);
    sort(&mut problems);
    problems
}

/// F02, for the composer's flow chip only: a chat can switch to a flow only
/// when it has an On prompt. A trigger-only flow (On PR comment, On file
/// save, On schedule) may still be mapped to a project or be the default
/// for other projects, so its triggers fire; chats there run the default
/// flow when it has an On prompt, else the built-in, with a one-time notice.
/// `None` when the flow has an On prompt, or has no trigger at all (that is
/// [`validate`]'s F01).
pub fn chat_problem(flow: &Flow) -> Option<Problem> {
    let triggers = flow.graph.nodes.iter().filter(|node| node.kind.is_trigger());
    let mut triggers = triggers.peekable();
    triggers.peek()?;
    if triggers.any(|node| matches!(node.kind, NodeKind::OnPrompt)) {
        return None;
    }
    Some(error("F02", vec![Target::Flow], "This flow has no On prompt, so a chat can't run it.".into()))
}

/// [`validate`] plus the models' rules ([`check_models`]).
pub fn validate_with(flow: &Flow, models: &dyn ModelAvailability) -> Vec<Problem> {
    let mut problems = validate(flow);
    problems.extend(check_models(flow, models));
    sort(&mut problems);
    problems
}

fn sort(problems: &mut [Problem]) {
    problems.sort_by(|a, b| a.severity.cmp(&b.severity).then_with(|| a.code.cmp(b.code)));
}

// ---------------------------------------------------------------------------
// Models (C01, C02, C06)

/// What the session's catalog and sign-ins say about a model selector
/// (`provider/id[:effort]` or `@role`); `dove_agent` implements it over
/// `Resolver`, the catalog and the credentials.
pub trait ModelAvailability {
    fn status(&self, selector: &str) -> ModelStatus;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelStatus {
    /// It runs on `model` (its id, `claude-opus-5-5`), which thinks at most
    /// `max_effort` (`None`: as hard as asked).
    Ready { model: String, max_effort: Option<Effort> },
    /// It resolves to nothing (a role set to inherit): the parent's model.
    Parent,
    /// Not in the model list.
    Unknown,
    /// In the list, but its provider has no sign-in (`provider`: "Anthropic").
    SignedOut { model: String, provider: String },
}

/// C01 (not in the model list), C02 (no sign-in for its provider) and C06
/// (asks for more effort than the model has) for every agent node. A blank
/// model is the parent's and isn't checked.
pub fn check_models(flow: &Flow, models: &dyn ModelAvailability) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (scope, node, agent) in agents(flow) {
        let selector = agent.model.trim();
        if selector.is_empty() {
            continue;
        }
        let at = vec![Target::Node { scope: scope.cloned(), node: node.id.clone() }];
        match models.status(selector) {
            ModelStatus::Unknown => problems.push(error("C01", at, format!("‘{}’ isn't in the model list.", model_name(selector)))),
            ModelStatus::SignedOut { model, provider } => problems.push(error(
                "C02",
                at,
                format!(
                    "{model} needs {} {provider} sign-in. Sign in under Settings › Providers, or pick another model.",
                    article(&provider)
                ),
            )),
            ModelStatus::Ready { model, max_effort: Some(max) } => {
                let asked = agent.effort.or_else(|| selector_effort(selector));
                if let Some(asked) = asked.filter(|asked| *asked > max) {
                    let (asked, max) = (effort_name(asked), effort_name(max));
                    problems.push(warning("C06", at, format!("{model} thinks at most ‘{max}’; {asked} runs as {max}.")));
                }
            }
            ModelStatus::Ready { .. } | ModelStatus::Parent => {}
        }
    }
    problems
}

/// `anthropic/claude-opus-5-5:high` → `claude-opus-5-5`.
fn model_name(selector: &str) -> &str {
    let id = selector.rsplit('/').next().unwrap_or(selector);
    id.split(':').next().unwrap_or(id)
}

/// The `:effort` suffix of a selector.
fn selector_effort(selector: &str) -> Option<Effort> {
    let (_, suffix) = selector.rsplit_once(':')?;
    serde_json::from_value(serde_json::Value::String(suffix.to_lowercase())).ok()
}

fn effort_name(effort: Effort) -> &'static str {
    match effort {
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

fn article(word: &str) -> &'static str {
    if word.chars().next().is_some_and(|c| "AEIOUaeiou".contains(c)) { "an" } else { "a" }
}

// ---------------------------------------------------------------------------
// The graph as the rules read it

/// A wire whose ends exist and make the kind it says.
struct Link<'a> {
    wire: &'a Wire,
    from: &'a Node,
    to: &'a Node,
    out: Port,
    into: Port,
}

impl Link<'_> {
    fn kind(&self) -> WireKind {
        self.wire.kind
    }

    /// The flow moves on along it: runs next (a retry too), or work the flow
    /// hands on (a trigger's or a Parallel lane's `task`).
    fn flows(&self) -> bool {
        match self.kind() {
            WireKind::RunsNext => true,
            WireKind::HandsWorkTo => self.out.ty == PortType::Work,
            _ => false,
        }
    }

    fn delegates(&self) -> bool {
        self.kind() == WireKind::HandsWorkTo && self.out.ty == PortType::Delegate
    }
}

/// One graph (the top level, or a swarm's) with its valid wires.
struct Scope<'a> {
    flow: &'a Flow,
    id: Option<&'a SwarmId>,
    graph: &'a Graph,
    links: Vec<Link<'a>>,
    /// F05: wires that don't fit their ports.
    broken: Vec<Problem>,
}

impl<'a> Scope<'a> {
    fn new(flow: &'a Flow, id: Option<&'a SwarmId>, graph: &'a Graph) -> Self {
        let mut scope = Scope { flow, id, graph, links: Vec::new(), broken: Vec::new() };
        for wire in &graph.wires {
            match scope.link(wire) {
                Ok(link) => scope.links.push(link),
                Err(message) => {
                    let at = vec![scope.wire_target(&wire.id)];
                    scope.broken.push(error("F05", at, message));
                }
            }
        }
        // Inputs that take one results wire.
        let mut counts: HashMap<(&NodeId, &str), Vec<&WireId>> = HashMap::new();
        for link in &scope.links {
            if !link.into.multi && link.into.ty == PortType::Data {
                counts.entry((&link.to.id, link.into.id.as_str())).or_default().push(&link.wire.id);
            }
        }
        let mut taken: Vec<_> = counts.into_iter().filter(|(_, wires)| wires.len() > 1).collect();
        taken.sort_by_key(|((node, port), _)| (scope.index(node), *port));
        for ((node, _), wires) in taken {
            let link = scope.links.iter().find(|link| link.wire.id == *wires[0]).expect("a counted link");
            let message = format!("‘{}’ of ‘{}’ takes one wire; remove the others.", link.into.label, scope.label(node));
            let mut at: Vec<Target> = wires.iter().map(|wire| scope.wire_target(wire)).collect();
            at.insert(0, scope.node_target(node));
            scope.broken.push(error("F05", at, message));
        }
        scope
    }

    fn link(&self, wire: &'a Wire) -> Result<Link<'a>, String> {
        let end = |end: &crate::model::PortRef| -> Result<(&'a Node, Port), String> {
            let node = self.graph.node(&end.node).ok_or_else(|| "A wire leads to a node that isn't there. Remove it.".to_owned())?;
            let port = ports::find(&node.kind, &self.flow.swarms, &end.port)
                .ok_or_else(|| format!("A wire leads to ‘{}’, which ‘{}’ doesn't have. Remove it.", end.port, self.label(&node.id)))?;
            Ok((node, port))
        };
        let (from, out) = end(&wire.from)?;
        let (to, into) = end(&wire.to)?;
        let kind = wire_name(wire.kind);
        if ports::infer(&out, &into) != Some(wire.kind) {
            return Err(if takes(&into) == Some(wire.kind) {
                format!("A {kind} wire can't start at ‘{}’. Connect it from an output that {}.", out.label, gives(wire.kind))
            } else {
                format!("A {kind} wire can't end at ‘{}’. Connect it to an input that {}.", into.label, takes_what(wire.kind))
            });
        }
        if from.id == to.id && wire.kind == WireKind::Results {
            return Err(format!("‘{}’ can't take its own results.", self.label(&from.id)));
        }
        Ok(Link { wire, from, to, out, into })
    }

    fn index(&self, id: &NodeId) -> usize {
        self.graph.nodes.iter().position(|node| &node.id == id).unwrap_or(usize::MAX)
    }

    fn label(&self, id: &NodeId) -> String {
        self.graph.node(id).map_or_else(|| id.to_string(), |node| node_label(&node.kind, &self.flow.swarms))
    }

    fn node_target(&self, id: &NodeId) -> Target {
        Target::Node { scope: self.id.cloned(), node: id.clone() }
    }

    fn wire_target(&self, id: &WireId) -> Target {
        Target::Wire { scope: self.id.cloned(), wire: id.clone() }
    }

    fn incoming<'s>(&'s self, node: &'s NodeId) -> impl Iterator<Item = &'s Link<'a>> + 's {
        self.links.iter().filter(move |link| &link.to.id == node)
    }

    fn outgoing<'s>(&'s self, node: &'s NodeId, port: &'s str) -> impl Iterator<Item = &'s Link<'a>> + 's {
        self.links.iter().filter(move |link| &link.from.id == node && link.out.id.as_str() == port)
    }

    /// Run by the flow: runs next into `start` (not a retry), or work the flow hands on.
    fn flow_run(&self, node: &NodeId) -> bool {
        self.incoming(node).any(|link| {
            (link.kind() == WireKind::RunsNext && link.into.id.as_str() == "start" && link.wire.retry.is_none())
                || (link.kind() == WireKind::HandsWorkTo && link.out.ty == PortType::Work)
        })
    }

    /// The agents whose `hands` reach `node`'s `task`, in wire order, once each.
    fn delegators(&self, node: &NodeId) -> Vec<&'a Node> {
        let mut parents: Vec<&Node> = Vec::new();
        for link in self.incoming(node).filter(|link| link.delegates()) {
            if !parents.iter().any(|parent| parent.id == link.from.id) {
                parents.push(link.from);
            }
        }
        parents
    }

    /// The nodes that run, from the triggers and Swarm inputs, leaving out
    /// the wires from `skip` (a node's output port).
    fn reach(&self, skip: Option<(&NodeId, &str)>) -> HashSet<&'a NodeId> {
        let mut reached: HashSet<&NodeId> = HashSet::new();
        let mut stack: Vec<&NodeId> = Vec::new();
        for node in &self.graph.nodes {
            if node.kind.is_trigger() || matches!(node.kind, NodeKind::SwarmInput) {
                reached.insert(&node.id);
                stack.push(&node.id);
            }
        }
        while let Some(id) = stack.pop() {
            for link in self.links.iter().filter(|link| &link.from.id == id) {
                if skip.is_some_and(|(node, port)| &link.from.id == node && link.out.id.as_str() == port) {
                    continue;
                }
                if activates(&link.to.kind, link.into.id.as_str()) && reached.insert(&link.to.id) {
                    stack.push(&link.to.id);
                }
            }
        }
        reached
    }

    /// The nodes that run from triggers / Swarm inputs without crossing
    /// on-demand `can ask` (`hands -> task`) delegation wires.
    fn flow_reached(&self) -> HashSet<&'a NodeId> {
        let mut reached: HashSet<&NodeId> = HashSet::new();
        let mut stack: Vec<&NodeId> = Vec::new();
        for node in &self.graph.nodes {
            if node.kind.is_trigger() || matches!(node.kind, NodeKind::SwarmInput) {
                reached.insert(&node.id);
                stack.push(&node.id);
            }
        }
        while let Some(id) = stack.pop() {
            for link in self.links.iter().filter(|link| &link.from.id == id && !link.delegates()) {
                if activates(&link.to.kind, link.into.id.as_str()) && reached.insert(&link.to.id) {
                    stack.push(&link.to.id);
                }
            }
        }
        reached
    }
}

/// Whether a wire into `port` makes a node of `kind` run. Data inputs only
/// read what arrived, except Wait for all's and Swarm output's (they fire on
/// results) and Report's (it reports once the run settles).
pub fn activates(kind: &NodeKind, port: &str) -> bool {
    match kind {
        NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } | NodeKind::Parallel { .. } => {
            matches!(port, "start" | "task")
        }
        NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. } => port == "check",
        NodeKind::LoopUntil { .. } => port == "start",
        NodeKind::AskMeFirst { .. } => port == "ask",
        NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::McpTool { .. } => port == "run",
        NodeKind::OpenPullRequest { .. } => port == "open",
        NodeKind::WaitForAll { .. } | NodeKind::SwarmOutput { .. } | NodeKind::ReportToYou(_) => true,
        NodeKind::SwarmInput
        | NodeKind::OnPrompt
        | NodeKind::OnPrComment { .. }
        | NodeKind::OnFileSave { .. }
        | NodeKind::OnSchedule { .. }
        | NodeKind::OnMerge { .. }
        | NodeKind::OnIssue { .. }
        | NodeKind::OnPullRequest { .. } => false,
    }
}

fn wire_name(kind: WireKind) -> &'static str {
    match kind {
        WireKind::RunsNext => "runs-next",
        WireKind::HandsWorkTo => "hands-work-to",
        WireKind::Results => "results",
        WireKind::CanTalk => "can-talk",
    }
}

/// The wire an input takes.
fn takes(port: &Port) -> Option<WireKind> {
    match (port.dir, port.ty) {
        (ports::PortDir::In, PortType::Exec) => Some(WireKind::RunsNext),
        (ports::PortDir::In, PortType::Task) => Some(WireKind::HandsWorkTo),
        (ports::PortDir::In, PortType::Data) => Some(WireKind::Results),
        (ports::PortDir::Side, PortType::Talk) => Some(WireKind::CanTalk),
        _ => None,
    }
}

fn takes_what(kind: WireKind) -> &'static str {
    match kind {
        WireKind::RunsNext => "starts a node",
        WireKind::HandsWorkTo => "takes work (‘task’)",
        WireKind::Results => "takes results",
        WireKind::CanTalk => "can talk",
    }
}

fn gives(kind: WireKind) -> &'static str {
    match kind {
        WireKind::RunsNext => "runs next",
        WireKind::HandsWorkTo => "hands work on",
        WireKind::Results => "gives results",
        WireKind::CanTalk => "can talk",
    }
}

/// A node as the problems name it: an agent's role, a tool's title, a
/// swarm's name, else its kind.
/// What a node is called: its own name when it has one, else [`node_label`].
pub fn node_title(node: &Node, swarms: &BTreeMap<SwarmId, Swarm>) -> String {
    if node.name.trim().is_empty() { node_label(&node.kind, swarms) } else { node.name.trim().to_owned() }
}

pub fn node_label(kind: &NodeKind, swarms: &BTreeMap<SwarmId, Swarm>) -> String {
    let or = |text: &str, fallback: &str| if text.trim().is_empty() { fallback.to_owned() } else { text.trim().to_owned() };
    match kind {
        NodeKind::Agent(agent) => or(&agent.role, "Agent"),
        NodeKind::TeamLead(agent) => or(&agent.role, "Team lead"),
        NodeKind::Swarm { swarm } => swarms.get(swarm).map_or_else(|| "Swarm".to_owned(), |swarm| or(&swarm.name, "Swarm")),
        NodeKind::SwarmInput => "Swarm input".to_owned(),
        NodeKind::SwarmOutput { .. } => "Swarm output".to_owned(),
        NodeKind::Branch { .. } => "Check".to_owned(),
        NodeKind::Parallel { .. } => "Parallel".to_owned(),
        NodeKind::WaitForAll { .. } => "Wait for all".to_owned(),
        NodeKind::LoopUntil { .. } => "Loop until".to_owned(),
        NodeKind::AskMeFirst { .. } => "Ask me first".to_owned(),
        NodeKind::RunCommand { title, .. } => or(title, "Run command"),
        NodeKind::RunTests { title, .. } => or(title, "Run tests"),
        NodeKind::Build { title, .. } => or(title, "Build"),
        NodeKind::Commit { .. } => "Commit".to_owned(),
        NodeKind::OpenPullRequest { .. } => "Open a pull request".to_owned(),
        NodeKind::McpTool { title, server, tool, .. } => {
            if title.trim().is_empty() && !server.trim().is_empty() {
                format!("{} · {}", server_name(server), tool.trim())
            } else {
                or(title, "MCP tool")
            }
        }
        NodeKind::OnPrompt => "On prompt".to_owned(),
        NodeKind::OnPrComment { .. } => "On PR comment".to_owned(),
        NodeKind::OnFileSave { .. } => "On file save".to_owned(),
        NodeKind::OnSchedule { .. } => "On schedule".to_owned(),
        NodeKind::OnMerge { .. } => "On merge".to_owned(),
        NodeKind::OnIssue { .. } => "On issue".to_owned(),
        NodeKind::OnPullRequest { .. } => "On PR".to_owned(),
        NodeKind::ReportToYou(_) => "Report to you".to_owned(),
    }
}

/// `slack` → `Slack`.
fn server_name(server: &str) -> String {
    let server = server.trim();
    let mut chars = server.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

fn is_unit(kind: &NodeKind) -> bool {
    matches!(kind, NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. })
}

/// Every agent node with its swarm (top level first, then each swarm in id order).
fn agents(flow: &Flow) -> impl Iterator<Item = (Option<&SwarmId>, &Node, &AgentNode)> {
    std::iter::once((None, &flow.graph))
        .chain(flow.swarms.iter().map(|(id, swarm)| (Some(id), &swarm.graph)))
        .flat_map(|(scope, graph)| graph.nodes.iter().filter_map(move |node| Some((scope, node, node.kind.agent()?))))
}

/// The agents (and swarms) `from` reaches before any other agent, along the
/// wires the flow moves on and not through a Parallel, in the order found.
fn front<'a>(scope: &Scope<'a>, from: &'a NodeId) -> Vec<&'a Node> {
    let mut found: Vec<&Node> = Vec::new();
    let mut seen: HashSet<&NodeId> = HashSet::from([from]);
    let mut stack = vec![from];
    while let Some(id) = stack.pop() {
        for link in scope.links.iter().filter(|link| &link.from.id == id && link.flows()) {
            if !seen.insert(&link.to.id) {
                continue;
            }
            match link.to.kind {
                ref kind if is_unit(kind) => found.push(link.to),
                NodeKind::Parallel { .. } => {}
                _ => stack.push(&link.to.id),
            }
        }
    }
    found
}

/// The agent that answers the chat: the one agent the (first) On prompt
/// reaches before any other agent, not through a Parallel. `None`: the flow
/// runs in conductor mode.
pub fn entry_agent(flow: &Flow) -> Option<NodeId> {
    let scope = Scope::new(flow, None, &flow.graph);
    let prompt = flow.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::OnPrompt))?;
    match front(&scope, &prompt.id).as_slice() {
        [agent] if agent.kind.agent().is_some() => Some(agent.id.clone()),
        _ => None,
    }
}

/// A swarm's lead: the agent its Swarm input reaches first.
fn swarm_lead<'a>(flow: &'a Flow, swarm: &SwarmId) -> Option<&'a AgentNode> {
    let (id, definition) = flow.swarms.get_key_value(swarm)?;
    let graph = &definition.graph;
    let scope = Scope::new(flow, Some(id), graph);
    let input = graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput))?;
    front(&scope, &input.id).first()?.kind.agent()
}

fn error(code: &'static str, at: Vec<Target>, message: String) -> Problem {
    Problem { code, severity: Severity::Error, at, message }
}

fn warning(code: &'static str, at: Vec<Target>, message: String) -> Problem {
    Problem { code, severity: Severity::Warning, at, message }
}

/// "two", "three"… (capitalized at a sentence's start by the caller).
fn count(n: usize) -> String {
    const WORDS: [&str; 11] = ["no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];
    WORDS.get(n).map_or_else(|| n.to_string(), |word| (*word).to_owned())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// `$5`, `$0.05`, `$2.50`.
pub fn usd(amount: f64) -> String {
    if amount.fract() == 0.0 && amount.abs() < 1e15 {
        format!("${amount:.0}")
    } else if ((amount * 100.0).round() - amount * 100.0).abs() < 1e-9 {
        format!("${amount:.2}")
    } else {
        let text = format!("{amount:.4}");
        format!("${}", text.trim_end_matches('0'))
    }
}

// ---------------------------------------------------------------------------
// The flow: triggers, mode, budget (F01, F03 at the top, F14, W02, W07)

fn flow_rules(flow: &Flow, top: &Scope, problems: &mut Vec<Problem>) {
    let triggers: Vec<&Node> = flow.graph.nodes.iter().filter(|node| node.kind.is_trigger()).collect();
    let prompts: Vec<&Node> = triggers.iter().copied().filter(|node| matches!(node.kind, NodeKind::OnPrompt)).collect();
    if triggers.is_empty() {
        problems.push(error("F01", vec![Target::Flow], "Add a trigger (On prompt, On PR comment…) so the flow can start.".into()));
    }
    if let Some(prompt) = prompts.first() {
        let front = front(top, &prompt.id);
        if front.len() > 1 && !waits_for_all(top, &front) {
            let mut at = vec![top.node_target(&prompt.id)];
            at.extend(front.iter().map(|node| top.node_target(&node.id)));
            let message = format!(
                "On prompt starts {} agents and nothing waits for them all; only one can answer you. Start them from one then pin and wire their thens into one node.",
                count(front.len())
            );
            problems.push(error("F14", at, message));
        }
    }
    let reports = flow.graph.nodes.iter().any(|node| matches!(node.kind, NodeKind::ReportToYou(_)));
    if !triggers.is_empty() && !reports && entry_agent(flow).is_none() {
        problems.push(warning("W02", vec![Target::Flow], "Nothing reports back; you'll only see this run in the live view.".into()));
    }
    match flow.limits.budget {
        None => problems.push(warning("W07", vec![Target::Flow], "No budget: this flow runs until it is done.".into())),
        Some(budget) if !(budget.is_finite() && budget > 0.0) => {
            problems.push(error("F07", vec![Target::Flow], "A budget needs an amount above $0.".into()));
        }
        Some(_) => {}
    }
    if flow.limits.max_agents == 0 {
        problems.push(error("F13", vec![Target::Flow], "The flow allows no agents at once; set max agents to 1 or more.".into()));
    }
}

/// The agents `front` all start from one pin ("At the same time")
/// and one downstream node's input joins all of their branches (directly or
/// across multi-hop pipelines) via [`exec_join_arms`], so one answer comes back.
fn waits_for_all(scope: &Scope, front: &[&Node]) -> bool {
    let then = |link: &&Link| link.kind() == WireKind::RunsNext && link.wire.retry.is_none() && link.wire.from.port.as_str() == "then";
    let all_from = |pin: &PortRef| {
        front.iter().all(|node| scope.links.iter().filter(then).any(|link| link.wire.from == *pin && link.to.id == node.id))
    };
    if !scope.links.iter().filter(then).any(|link| all_from(&link.wire.from)) {
        return false;
    }
    let graph = scope.graph;
    for node in &graph.nodes {
        if matches!(node.kind, NodeKind::ReportToYou(_)) {
            let incoming: Vec<&Wire> = graph
                .wires
                .iter()
                .filter(|wire| wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.to.node == node.id)
                .collect();
            let covers_front = !incoming.is_empty()
                && front.iter().all(|start| {
                    let reached = forward_flow_reach(graph, &start.id, &node.id);
                    incoming.iter().any(|wire| reached.contains(&wire.from.node))
                });
            if covers_front {
                return true;
            }
            continue;
        }
        let mut ports: Vec<&str> = graph
            .wires
            .iter()
            .filter(|wire| wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.to.node == node.id)
            .map(|wire| wire.to.port.as_str())
            .collect();
        ports.sort_unstable();
        ports.dedup();
        for port in ports {
            let candidates = graph.wires.iter().filter(|wire| {
                wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.to.node == node.id && wire.to.port.as_str() == port
            });
            for sample in candidates {
                let arms = exec_join_arms(graph, &node.id, port, &sample.id);
                if arms.len() < front.len() {
                    continue;
                }
                let covers_front = front.iter().all(|start| {
                    let reached = forward_flow_reach(graph, &start.id, &node.id);
                    arms.iter().any(|arm| arm.iter().any(|wire| reached.contains(&wire.from.node)))
                });
                if covers_front {
                    return true;
                }
            }
        }
    }
    false
}

/// Forward nodes reachable from `start` along non-retry flow edges (`RunsNext`,
/// trigger/Parallel `HandsWorkTo`, and `Results` into `WaitForAll`), stopping
/// before stepping through `stop_at` and never crossing `hands -> task`
/// delegation or `LoopUntil.again` loop back-edges.
fn forward_flow_reach<'a>(graph: &'a Graph, start: &'a NodeId, stop_at: &NodeId) -> HashSet<&'a NodeId> {
    let mut seen: HashSet<&'a NodeId> = HashSet::new();
    if start == stop_at {
        return seen;
    }
    seen.insert(start);
    let mut queue = VecDeque::from([start]);
    while let Some(cur) = queue.pop_front() {
        for wire in &graph.wires {
            if &wire.from.node != cur || wire.retry.is_some() {
                continue;
            }
            let loop_again = wire.to.port.as_str() == "again"
                && graph.node(&wire.to.node).is_some_and(|node| matches!(node.kind, NodeKind::LoopUntil { .. }));
            if loop_again {
                continue;
            }
            let follows = match wire.kind {
                WireKind::RunsNext => true,
                WireKind::HandsWorkTo => wire.from.port.as_str() != "hands",
                WireKind::Results => graph.node(&wire.to.node).is_some_and(|node| matches!(node.kind, NodeKind::WaitForAll { .. })),
                WireKind::CanTalk => false,
            };
            if !follows || &wire.to.node == stop_at {
                continue;
            }
            if seen.insert(&wire.to.node) {
                queue.push_back(&wire.to.node);
            }
        }
    }
    seen
}

/// One arm of a parallel fork: either wire(s) landing directly on `(to_node, to_port)`
/// or the set of nodes forward-reachable from the arm's start before `to_node`.
struct ForkArm<'a> {
    direct: Vec<&'a WireId>,
    reach: HashSet<&'a NodeId>,
}

impl<'a> ForkArm<'a> {
    fn contains_wire(&self, wire: &Wire) -> bool {
        self.direct.contains(&&wire.id) || self.reach.contains(&wire.from.node)
    }
}

/// Compute the symmetric `separated` matrix among `incoming` non-retry `RunsNext`
/// wires arriving at `(to_node, to_port)` from parallel forks in `graph`
/// (optionally restricted to fork nodes present in `active_forks`).
fn parallel_separation_matrix<'a>(
    graph: &'a Graph,
    to_node: &NodeId,
    to_port: &str,
    incoming: &[&'a Wire],
    active_forks: Option<&HashSet<&NodeId>>,
) -> Vec<Vec<bool>> {
    let n = incoming.len();
    let mut separated = vec![vec![false; n]; n];
    if n < 2 {
        return separated;
    }

    // Collect every parallel fork in `graph`:
    // 1) any `(node, port)` with >= 2 non-retry `RunsNext` wires (excluding `LoopUntil.again`);
    // 2) any `Parallel` node with >= 2 non-retry lane wires;
    // 3) any trigger / `SwarmInput` `task` pin with >= 2 `HandsWorkTo` wires targeting nodes with unwired `start`.
    let mut exec_forks: BTreeMap<(&'a NodeId, &'a str), Vec<&'a Wire>> = BTreeMap::new();
    let mut parallel_forks: BTreeMap<&'a NodeId, Vec<&'a Wire>> = BTreeMap::new();
    let mut task_forks: BTreeMap<&'a NodeId, Vec<&'a Wire>> = BTreeMap::new();
    let has_start_wire = |node_id: &NodeId| {
        graph
            .wires
            .iter()
            .any(|w| w.kind == WireKind::RunsNext && w.retry.is_none() && w.to.node == *node_id && w.to.port.as_str() == "start")
    };

    for wire in &graph.wires {
        if wire.retry.is_some() {
            continue;
        }
        if active_forks.is_some_and(|active| !active.contains(&wire.from.node)) {
            continue;
        }
        let loop_again = wire.to.port.as_str() == "again"
            && graph.node(&wire.to.node).is_some_and(|node| matches!(node.kind, NodeKind::LoopUntil { .. }));
        if loop_again {
            continue;
        }
        let from_node = graph.node(&wire.from.node);
        if from_node.is_some_and(|node| matches!(node.kind, NodeKind::Parallel { .. }))
            && matches!(wire.kind, WireKind::HandsWorkTo | WireKind::RunsNext)
            && wire.from.port.as_str() != "hands"
        {
            parallel_forks.entry(&wire.from.node).or_default().push(wire);
        } else if wire.kind == WireKind::RunsNext {
            exec_forks.entry((&wire.from.node, wire.from.port.as_str())).or_default().push(wire);
        } else if wire.kind == WireKind::HandsWorkTo
            && wire.from.port.as_str() == "task"
            && from_node.is_some_and(|node| node.kind.is_trigger() || matches!(node.kind, NodeKind::SwarmInput))
            && !has_start_wire(&wire.to.node)
        {
            task_forks.entry(&wire.from.node).or_default().push(wire);
        }
    }

    let mut forks: Vec<Vec<ForkArm<'a>>> = Vec::new();
    for wires in exec_forks.into_values().chain(parallel_forks.into_values()).chain(task_forks.into_values()) {
        if wires.len() < 2 {
            continue;
        }
        let arms: Vec<ForkArm<'a>> = wires
            .into_iter()
            .map(|w| {
                if &w.to.node == to_node && w.to.port.as_str() == to_port {
                    ForkArm { direct: vec![&w.id], reach: HashSet::new() }
                } else {
                    ForkArm { direct: Vec::new(), reach: forward_flow_reach(graph, &w.to.node, to_node) }
                }
            })
            .collect();
        forks.push(arms);
    }
    if forks.is_empty() {
        return separated;
    }

    // Precompute arm membership per (fork, incoming_wire) to keep complexity O(F * n * (A + n)).
    for arms in &forks {
        let hits: Vec<Vec<usize>> = incoming
            .iter()
            .map(|wire| arms.iter().enumerate().filter_map(|(ai, arm)| arm.contains_wire(wire).then_some(ai)).collect())
            .collect();
        for i in 0..n {
            if hits[i].is_empty() {
                continue;
            }
            for j in (i + 1)..n {
                if separated[i][j] || hits[j].is_empty() {
                    continue;
                }
                if incoming[i].from.node == incoming[j].from.node && incoming[i].id != incoming[j].id {
                    // Two wires from different ports of the same node (e.g. Branch yes/no)
                    // are mutually exclusive, unless they are literally parallel copies from one port.
                    if incoming[i].from.port != incoming[j].from.port {
                        continue;
                    }
                }
                let i_only = hits[i].iter().any(|a| !hits[j].contains(a));
                let j_only = hits[j].iter().any(|b| !hits[i].contains(b));
                if i_only && j_only {
                    separated[i][j] = true;
                    separated[j][i] = true;
                }
            }
        }
    }
    separated
}

/// Bron-Kerbosch maximal clique enumeration over the compatibility (`!separated`)
/// graph on `active_nodes`, producing exact CNF join clauses (AND of OR-sets).
fn maximal_compat_cliques(active_nodes: &[usize], separated: &[Vec<bool>]) -> Vec<Vec<usize>> {
    // Fast path: check if `!separated` on `active_nodes` is transitive (a cluster graph).
    let mut is_cluster = true;
    'check: for &u in active_nodes {
        for &v in active_nodes {
            if u >= v || separated[u][v] {
                continue;
            }
            for &w in active_nodes {
                if w != u && w != v && separated[u][w] != separated[v][w] {
                    is_cluster = false;
                    break 'check;
                }
            }
        }
    }
    if is_cluster {
        let mut assigned = vec![false; separated.len()];
        let mut cliques = Vec::new();
        for &i in active_nodes {
            if assigned[i] {
                continue;
            }
            let mut group = Vec::new();
            for &j in active_nodes {
                if !assigned[j] && !separated[i][j] {
                    assigned[j] = true;
                    group.push(j);
                }
            }
            cliques.push(group);
        }
        return cliques;
    }

    fn bk(r: &mut Vec<usize>, mut p: Vec<usize>, mut x: Vec<usize>, separated: &[Vec<bool>], out: &mut Vec<Vec<usize>>) {
        if out.len() >= 128 {
            return;
        }
        if p.is_empty() && x.is_empty() {
            out.push(r.clone());
            return;
        }
        // Choose pivot u in P ∪ X maximizing neighbors in P.
        let pivot =
            p.iter().chain(x.iter()).copied().max_by_key(|&u| p.iter().filter(|&&v| v != u && !separated[u][v]).count()).unwrap_or(0);
        let candidates: Vec<usize> = p.iter().copied().filter(|&v| v == pivot || separated[pivot][v]).collect();
        for v in candidates {
            r.push(v);
            let next_p: Vec<usize> = p.iter().copied().filter(|&w| w != v && !separated[v][w]).collect();
            let next_x: Vec<usize> = x.iter().copied().filter(|&w| w != v && !separated[v][w]).collect();
            bk(r, next_p, next_x, separated, out);
            r.pop();
            p.retain(|&w| w != v);
            x.push(v);
        }
    }

    let mut cliques = Vec::new();
    let mut r = Vec::new();
    bk(&mut r, active_nodes.to_vec(), Vec::new(), separated, &mut cliques);
    cliques
}

/// Parallel execution join clauses at `(to_node, to_port)` for an arriving
/// non-retry `RunsNext` wire `wire_id`.
///
/// Each returned inner `Vec` is one clause (usually a single wire, or mutually
/// exclusive alternatives); the node fires once every clause has an arrived wire.
/// Returns empty when `wire_id` is not part of a parallel fork join.
pub fn exec_join_arms<'a>(graph: &'a Graph, to_node: &NodeId, to_port: &str, wire_id: &WireId) -> Vec<Vec<&'a Wire>> {
    exec_join_arms_for_reached(graph, to_node, to_port, wire_id, None)
}

/// Same as [`exec_join_arms`], optionally restricting considered forks to nodes
/// that were actually reached in the active run (`active_forks`).
pub fn exec_join_arms_for_reached<'a>(
    graph: &'a Graph,
    to_node: &NodeId,
    to_port: &str,
    wire_id: &WireId,
    active_forks: Option<&HashSet<&NodeId>>,
) -> Vec<Vec<&'a Wire>> {
    if graph.node(to_node).is_some_and(|node| {
        matches!(node.kind, NodeKind::ReportToYou(_)) || (matches!(node.kind, NodeKind::LoopUntil { .. }) && to_port == "again")
    }) {
        return Vec::new();
    }
    let incoming: Vec<&'a Wire> = graph
        .wires
        .iter()
        .filter(|wire| wire.kind == WireKind::RunsNext && wire.retry.is_none())
        .filter(|wire| &wire.to.node == to_node && wire.to.port.as_str() == to_port)
        .collect();
    if incoming.len() < 2 {
        return Vec::new();
    }
    let Some(target_idx) = incoming.iter().position(|wire| &wire.id == wire_id) else {
        return Vec::new();
    };

    let separated = parallel_separation_matrix(graph, to_node, to_port, &incoming, active_forks);
    let n = incoming.len();
    if !(0..n).any(|j| separated[target_idx][j]) {
        return Vec::new();
    }

    // Keep only incoming wires connected to `target_idx` in the fork-separation graph.
    let mut active = vec![false; n];
    let mut queue = VecDeque::from([target_idx]);
    active[target_idx] = true;
    while let Some(u) = queue.pop_front() {
        for v in 0..n {
            if separated[u][v] && !active[v] {
                active[v] = true;
                queue.push_back(v);
            }
        }
    }
    let active_nodes: Vec<usize> = (0..n).filter(|&i| active[i]).collect();
    let cliques = maximal_compat_cliques(&active_nodes, &separated);
    let arms: Vec<Vec<&'a Wire>> = cliques.into_iter().map(|c| c.into_iter().map(|idx| incoming[idx]).collect()).collect();
    if arms.len() < 2 { Vec::new() } else { arms }
}

/// How many concurrent parallel arms `to_node` waits for on its busiest
/// `RunsNext` join input (`0` when it doesn't wait for parallel branches).
pub fn exec_join_count(graph: &Graph, to_node: &NodeId) -> usize {
    if graph.node(to_node).is_some_and(|node| matches!(node.kind, NodeKind::ReportToYou(_))) {
        return 0;
    }
    let mut by_port: BTreeMap<&str, Vec<&Wire>> = BTreeMap::new();
    for wire in &graph.wires {
        if wire.kind == WireKind::RunsNext && wire.retry.is_none() && &wire.to.node == to_node {
            by_port.entry(wire.to.port.as_str()).or_default().push(wire);
        }
    }
    let mut best = 0usize;
    for (port, incoming) in by_port {
        if incoming.len() < 2
            || (port == "again" && graph.node(to_node).is_some_and(|node| matches!(node.kind, NodeKind::LoopUntil { .. })))
        {
            continue;
        }
        let separated = parallel_separation_matrix(graph, to_node, port, &incoming, None);
        let n = incoming.len();
        let mut visited = vec![false; n];
        for start in 0..n {
            if visited[start] || !(0..n).any(|j| separated[start][j]) {
                continue;
            }
            let mut comp = Vec::new();
            let mut q = VecDeque::from([start]);
            visited[start] = true;
            while let Some(u) = q.pop_front() {
                comp.push(u);
                for v in 0..n {
                    if separated[u][v] && !visited[v] {
                        visited[v] = true;
                        q.push_back(v);
                    }
                }
            }
            comp.sort_unstable();
            let count = maximal_compat_cliques(&comp, &separated).len();
            if count >= 2 {
                best = best.max(count);
            }
        }
    }
    best
}

// ---------------------------------------------------------------------------
// One graph (F03, F04–F10, F16–F18, W01)

fn graph_rules(scope: &Scope, problems: &mut Vec<Problem>) {
    problems.extend(scope.broken.iter().cloned());
    let graph = scope.graph;

    let prompts: Vec<&Node> = graph.nodes.iter().filter(|node| matches!(node.kind, NodeKind::OnPrompt)).collect();
    if prompts.len() > 1 {
        let at = prompts.iter().map(|node| scope.node_target(&node.id)).collect();
        problems.push(error("F03", at, "Only one On prompt per flow; join paths with Parallel.".into()));
    }

    // F19: two nodes or two wires under one id (a hand edit, a model's
    // answer) can't be told apart: an edit goes to the first, a delete
    // takes both.
    let mut ids = HashSet::new();
    for node in graph.nodes.iter().filter(|node| !ids.insert(&node.id)) {
        problems.push(error(
            "F19",
            vec![scope.node_target(&node.id)],
            format!("Two nodes have the id ‘{}’; give one of them another.", node.id),
        ));
    }
    let mut ids = HashSet::new();
    for wire in graph.wires.iter().filter(|wire| !ids.insert(&wire.id)) {
        problems.push(error(
            "F19",
            vec![scope.wire_target(&wire.id)],
            format!("Two wires have the id ‘{}’; give one of them another.", wire.id),
        ));
    }

    let reached = scope.reach(None);
    let flow_reached = scope.flow_reached();
    for node in &graph.nodes {
        let root = node.kind.is_trigger() || matches!(node.kind, NodeKind::SwarmInput);
        if !root && !reached.contains(&node.id) {
            let message = format!("‘{}’ never runs: nothing starts it or hands it work.", scope.label(&node.id));
            problems.push(error("F04", vec![scope.node_target(&node.id)], message));
        }
    }

    cycles(scope, problems);
    numbers(scope, problems);

    for node in graph.nodes.iter().filter(|node| is_unit(&node.kind)) {
        work_rules(scope, node, problems);
    }
    for node in &graph.nodes {
        config_rules(scope, node, problems);
        if reached.contains(&node.id) {
            dead_ends(scope, node, &flow_reached, problems);
            join_rules(scope, node, problems);
        }
    }
}

/// Whether `(kind, port)` is one of a node's mutually exclusive outgoing
/// `RunsNext` ports (e.g. `yes`/`no`, `approved`/`declined`, `done`/`gaveUp`,
/// `then`/`failed`). Notably, `RunTests`/`Build` `then` and `LoopUntil` `body`
/// fire alongside other outcomes and are not mutually exclusive.
fn is_exclusive_exec_port(kind: &NodeKind, port: &str) -> bool {
    match kind {
        NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. } => {
            matches!(port, "yes" | "no")
        }
        NodeKind::AskMeFirst { .. } => matches!(port, "approved" | "declined"),
        NodeKind::LoopUntil { .. } => matches!(port, "done" | "gaveUp"),
        NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. } | NodeKind::McpTool { .. } => {
            matches!(port, "then" | "failed")
        }
        NodeKind::WaitForAll { .. } => matches!(port, "then" | "conflict"),
        _ => false,
    }
}

/// W08: multiple `RunsNext` wires converge on one input without being forked
/// together in parallel or coming from mutually exclusive paths, so the node
/// runs once per incoming branch instead of waiting for all.
fn join_rules(scope: &Scope, node: &Node, problems: &mut Vec<Problem>) {
    if matches!(node.kind, NodeKind::ReportToYou(_)) {
        return;
    }
    let graph = scope.graph;
    let mut by_port: BTreeMap<&str, Vec<&Wire>> = BTreeMap::new();
    for wire in &graph.wires {
        if wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.to.node == node.id {
            by_port.entry(wire.to.port.as_str()).or_default().push(wire);
        }
    }
    for (port, wires) in by_port {
        if wires.len() < 2 || (matches!(node.kind, NodeKind::LoopUntil { .. }) && port == "again") {
            continue;
        }
        let separated = parallel_separation_matrix(graph, &node.id, port, &wires, None);
        let n = wires.len();

        // Mutually exclusive branching splitters (disjoint exclusive ports of Branch / check / approval / loop / tool).
        let mut branch_arms: Vec<Vec<ForkArm<'_>>> = Vec::new();
        for other in &graph.nodes {
            let mut by_out: BTreeMap<&str, Vec<&Wire>> = BTreeMap::new();
            for w in &graph.wires {
                if w.from.node == other.id
                    && w.kind == WireKind::RunsNext
                    && w.retry.is_none()
                    && is_exclusive_exec_port(&other.kind, w.from.port.as_str())
                {
                    let loop_again = w.to.port.as_str() == "again"
                        && graph.node(&w.to.node).is_some_and(|n| matches!(n.kind, NodeKind::LoopUntil { .. }));
                    if !loop_again {
                        by_out.entry(w.from.port.as_str()).or_default().push(w);
                    }
                }
            }
            if by_out.len() < 2 {
                continue;
            }
            let mut arms = Vec::new();
            for port_wires in by_out.into_values() {
                let mut reach = HashSet::new();
                let mut direct = Vec::new();
                for w in port_wires {
                    if w.to.node == node.id && w.to.port.as_str() == port {
                        direct.push(&w.id);
                    } else {
                        reach.extend(forward_flow_reach(graph, &w.to.node, &node.id));
                    }
                }
                arms.push(ForkArm { direct, reach });
            }
            branch_arms.push(arms);
        }

        // Trigger exclusivity: wires reachable ONLY from disjoint trigger / SwarmInput roots.
        let root_reaches: Vec<HashSet<&NodeId>> = graph
            .nodes
            .iter()
            .filter(|n| n.kind.is_trigger() || matches!(n.kind, NodeKind::SwarmInput))
            .map(|root| forward_flow_reach(graph, &root.id, &node.id))
            .collect();
        let wire_roots: Vec<Vec<usize>> = wires
            .iter()
            .map(|w| root_reaches.iter().enumerate().filter_map(|(ri, r)| r.contains(&w.from.node).then_some(ri)).collect())
            .collect();

        let branch_hits: Vec<Vec<Vec<usize>>> = branch_arms
            .iter()
            .map(|arms| {
                wires.iter().map(|w| arms.iter().enumerate().filter_map(|(ai, arm)| arm.contains_wire(w).then_some(ai)).collect()).collect()
            })
            .collect();

        let mut unjoined = false;
        'pairs: for i in 0..n {
            for j in (i + 1)..n {
                if separated[i][j] {
                    continue;
                }
                if wires[i].from.node == wires[j].from.node
                    && wires[i].from.port != wires[j].from.port
                    && graph.node(&wires[i].from.node).is_some_and(|n| {
                        is_exclusive_exec_port(&n.kind, wires[i].from.port.as_str())
                            && is_exclusive_exec_port(&n.kind, wires[j].from.port.as_str())
                    })
                {
                    continue;
                }
                let mutually_exclusive_branch = branch_hits.iter().any(|hits| {
                    !hits[i].is_empty()
                        && !hits[j].is_empty()
                        && hits[i].iter().all(|a| !hits[j].contains(a))
                        && hits[j].iter().all(|b| !hits[i].contains(b))
                });
                if mutually_exclusive_branch {
                    continue;
                }
                let disjoint_triggers =
                    !wire_roots[i].is_empty() && !wire_roots[j].is_empty() && wire_roots[i].iter().all(|r| !wire_roots[j].contains(r));
                if disjoint_triggers {
                    continue;
                }
                unjoined = true;
                break 'pairs;
            }
        }
        if unjoined {
            let name = scope.label(&node.id);
            let message = format!(
                "‘{name}’ has {n} incoming branches into one input, but they aren't started together in parallel — it runs once per incoming branch instead of waiting for all {n}."
            );
            problems.push(warning("W08", vec![scope.node_target(&node.id)], message));
        }
    }
}

/// F06: runs-next circles that don't go through Loop until or a retry.
fn cycles(scope: &Scope, problems: &mut Vec<Problem>) {
    let nodes = &scope.graph.nodes;
    let index: HashMap<&NodeId, usize> = nodes.iter().enumerate().map(|(i, node)| (&node.id, i)).collect();
    let mut edges: Vec<Vec<(usize, &WireId)>> = vec![Vec::new(); nodes.len()];
    for link in &scope.links {
        let again = matches!(link.to.kind, NodeKind::LoopUntil { .. }) && link.into.id.as_str() == "again";
        if link.flows() && link.wire.retry.is_none() && !again {
            edges[index[&link.from.id]].push((index[&link.to.id], &link.wire.id));
        }
    }
    let plain: Vec<Vec<usize>> = edges.iter().map(|out| out.iter().map(|(to, _)| *to).collect()).collect();
    let mut found: Vec<Vec<usize>> = sccs(&plain)
        .into_iter()
        .filter(|scc| scc.len() > 1 || plain[scc[0]].contains(&scc[0]))
        .map(|mut scc| {
            scc.sort_unstable();
            scc
        })
        .collect();
    found.sort();
    for scc in found {
        // A circle through the SCC's first node: breadth first back to it.
        let start = scc[0];
        let inside: HashSet<usize> = scc.iter().copied().collect();
        let mut came: HashMap<usize, (usize, &WireId)> = HashMap::new();
        let mut queue = std::collections::VecDeque::from([start]);
        let mut closing: Option<(usize, &WireId)> = None;
        'search: while let Some(at) = queue.pop_front() {
            for (to, wire) in &edges[at] {
                if *to == start {
                    closing = Some((at, *wire));
                    break 'search;
                }
                if inside.contains(to) && !came.contains_key(to) {
                    came.insert(*to, (at, *wire));
                    queue.push_back(*to);
                }
            }
        }
        let Some((mut at, last)) = closing else { continue };
        let mut path = vec![at];
        let mut wires = vec![last];
        while at != start {
            let (prev, wire) = came[&at];
            wires.push(wire);
            path.push(prev);
            at = prev;
        }
        path.reverse();
        wires.reverse();
        let mut names: Vec<String> = path.iter().map(|i| scope.label(&nodes[*i].id)).collect();
        names.push(names[0].clone());
        let message =
            format!("These run each other in a circle: {}. Route it through Loop until, or make the wire back a retry.", names.join(" → "));
        let mut at: Vec<Target> = path.iter().map(|i| scope.node_target(&nodes[*i].id)).collect();
        at.extend(wires.into_iter().map(|wire| scope.wire_target(wire)));
        problems.push(error("F06", at, message));
    }
}

/// Strongly connected components (Tarjan), each SCC after every SCC it reaches.
fn sccs(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    struct Tarjan<'e> {
        edges: &'e [Vec<usize>],
        next: usize,
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        stack: Vec<usize>,
        on_stack: Vec<bool>,
        out: Vec<Vec<usize>>,
    }
    impl Tarjan<'_> {
        fn visit(&mut self, v: usize) {
            self.index[v] = Some(self.next);
            self.low[v] = self.next;
            self.next += 1;
            self.stack.push(v);
            self.on_stack[v] = true;
            for &w in &self.edges[v] {
                match self.index[w] {
                    None => {
                        self.visit(w);
                        self.low[v] = self.low[v].min(self.low[w]);
                    }
                    Some(index) if self.on_stack[w] => self.low[v] = self.low[v].min(index),
                    Some(_) => {}
                }
            }
            if Some(self.low[v]) == self.index[v] {
                let mut scc = Vec::new();
                loop {
                    let w = self.stack.pop().expect("v is on the stack");
                    self.on_stack[w] = false;
                    scc.push(w);
                    if w == v {
                        break;
                    }
                }
                self.out.push(scc);
            }
        }
    }
    let n = edges.len();
    let mut tarjan =
        Tarjan { edges, next: 0, index: vec![None; n], low: vec![0; n], stack: Vec::new(), on_stack: vec![false; n], out: Vec::new() };
    for v in 0..n {
        if tarjan.index[v].is_none() {
            tarjan.visit(v);
        }
    }
    tarjan.out
}

/// F07: counts in range (retries, Loop until's rounds, lanes, inputs) and
/// retries only on wires back into an agent's `start`.
fn numbers(scope: &Scope, problems: &mut Vec<Problem>) {
    for wire in &scope.graph.wires {
        let Some(retry) = wire.retry else { continue };
        let at = vec![scope.wire_target(&wire.id)];
        let link = scope.links.iter().find(|link| link.wire.id == wire.id);
        let back = link.is_some_and(|link| {
            link.kind() == WireKind::RunsNext
                && link.into.id.as_str() == "start"
                && link.to.kind.agent().is_some()
                && leads_to(scope, &link.to.id, &link.from.id)
        });
        if !back {
            problems.push(error("F07", at, "Only a wire back into an agent's ‘start’ can retry.".into()));
        } else if !(1..=10).contains(&retry) {
            problems.push(error("F07", at, "A retry needs ‘up to’ (1–10 times).".into()));
        }
    }
    for node in &scope.graph.nodes {
        let at = || vec![scope.node_target(&node.id)];
        match &node.kind {
            NodeKind::LoopUntil { max_rounds, .. } if !(1..=20).contains(max_rounds) => {
                problems.push(error("F07", at(), "Loop until needs ‘at most’ (1–20 rounds).".into()));
            }
            NodeKind::Parallel { lanes } if !(2..=8).contains(lanes) => {
                problems.push(error("F07", at(), "Parallel needs 2 to 8 lanes.".into()));
            }
            NodeKind::WaitForAll { inputs } if !(2..=8).contains(inputs) => {
                problems.push(error("F07", at(), "Wait for all takes 2 to 8 inputs.".into()));
            }
            _ => {}
        }
    }
}

/// Whether the flow moves on from `from` to `to` (retries included).
fn leads_to(scope: &Scope, from: &NodeId, to: &NodeId) -> bool {
    let mut seen: HashSet<&NodeId> = HashSet::from([from]);
    let mut stack = vec![from];
    while let Some(id) = stack.pop() {
        for link in scope.links.iter().filter(|link| &link.from.id == id && link.flows()) {
            if &link.to.id == to {
                return true;
            }
            if seen.insert(&link.to.id) {
                stack.push(&link.to.id);
            }
        }
    }
    false
}

/// F08 (work to do), F09 (delegated or run by the flow), F10 (a purpose
/// to be delegated by) for an agent or swarm node.
fn work_rules(scope: &Scope, node: &Node, problems: &mut Vec<Problem>) {
    let name = scope.label(&node.id);
    let at = || vec![scope.node_target(&node.id)];
    let into = |port: &str| scope.incoming(&node.id).any(|link| link.into.id.as_str() == port);
    if into("start") && !into("task") && !into("inputs") {
        problems.push(error("F08", at(), format!("‘{name}’ gets no work: wire its task from a trigger or another agent.")));
    }
    let delegators = scope.delegators(&node.id);
    let parents: Vec<String> = delegators.iter().filter(|parent| parent.id != node.id).map(|parent| scope.label(&parent.id)).collect();
    if !parents.is_empty() && scope.flow_run(&node.id) {
        let message = format!("‘{name}’ gets work from {} and from the flow. Pick one.", and_list(&parents));
        problems.push(error("F09", at(), message));
    }
    if !delegators.is_empty() {
        let purpose = match &node.kind {
            NodeKind::Swarm { swarm } => swarm_lead(scope.flow, swarm).map(|lead| lead.purpose.as_str()),
            kind => kind.agent().map(|agent| agent.purpose.as_str()),
        };
        if purpose.is_none_or(|purpose| purpose.trim().is_empty()) {
            let readers: Vec<String> = delegators.iter().map(|parent| scope.label(&parent.id)).collect();
            let verb = if readers.len() == 1 { "reads" } else { "read" };
            let message = format!("‘{name}’ has no purpose. {} {verb} it to decide when to hand it work.", and_list(&readers));
            problems.push(error("F10", at(), message));
        }
        // W09: copies at once exceeds the summed `can ask` wire call limit.
        if let Some(agent) = node.kind.agent()
            && agent.limits.copies > 1
        {
            let asks: Vec<u32> = scope
                .graph
                .wires
                .iter()
                .filter_map(|wire| {
                    if wire.kind != WireKind::HandsWorkTo || wire.from.port.as_str() != "hands" {
                        return None;
                    }
                    let ask = wire.ask.as_ref()?;
                    let into = wire.to.node == node.id;
                    let back = ask.both_ways && wire.from.node == node.id;
                    (into || back).then_some(u32::from(ask.max.max(1)))
                })
                .collect();
            if !asks.is_empty() {
                let limit: u32 = asks.iter().sum();
                if u32::from(agent.limits.copies) > limit {
                    let copies = agent.limits.copies;
                    let message = format!(
                        "‘{name}’ allows {copies} copies at once, but its ‘can ask’ wires allow at most {limit} calls a run. Raise the wire limit or lower copies."
                    );
                    problems.push(warning("W09", at(), message));
                }
            }
        }
    }
    // W10: custom TeamLead with Edit files AND delegated children may work alone.
    if scope.flow.id.as_str() != BUILTIN_ID
        && scope.flow.template.as_deref() != Some("flock")
        && let NodeKind::TeamLead(lead) = &node.kind
        && lead.tools.builtin.contains(&Builtin::EditFiles)
        && scope.links.iter().any(|link| link.from.id == node.id && link.delegates())
    {
        let message = format!(
            "‘{name}’ has Edit files enabled as well as agents it can ask, so it may do the work itself instead of delegating. Remove Edit files if you want it to coordinate only."
        );
        problems.push(warning("W10", at(), message));
    }
}

/// F16 (triggers set up), F17 (tool nodes and report destinations have
/// what they need), F18 (Wait for all joins two paths).
fn config_rules(scope: &Scope, node: &Node, problems: &mut Vec<Problem>) {
    let at = || vec![scope.node_target(&node.id)];
    match &node.kind {
        NodeKind::OnFileSave { pattern, .. } if pattern.trim().is_empty() => {
            problems.push(error("F16", at(), "On file save needs a pattern.".into()));
        }
        NodeKind::OnSchedule { schedule } => {
            let message = match schedule {
                Schedule::EveryMinutes { minutes: 0 } => Some("On schedule needs a number of minutes."),
                Schedule::Daily { at } | Schedule::Weekdays { at } if !clock_time(at) => Some("On schedule needs a time."),
                _ => None,
            };
            if let Some(message) = message {
                problems.push(error("F16", at(), message.into()));
            }
        }
        NodeKind::OnPrComment { filter: PrCommentFilter::Label { label } } if label.trim().is_empty() => {
            problems.push(error("F16", at(), "On PR comment needs a label.".into()));
        }
        NodeKind::RunCommand { command, .. } if command.trim().is_empty() => {
            problems.push(error("F17", at(), format!("‘{}’ needs a command.", scope.label(&node.id))));
        }
        NodeKind::McpTool { server, tool, args, .. } => {
            if let Some(message) = mcp_missing(server, tool, args) {
                problems.push(error("F17", at(), message));
            }
        }
        NodeKind::ReportToYou(report) => {
            for Destination { server, tool, args, .. } in report.destinations.iter().filter(|destination| destination.enabled) {
                if let Some(message) = mcp_missing(server, tool, args) {
                    problems.push(error("F17", at(), message));
                }
            }
        }
        NodeKind::WaitForAll { .. } => {
            let mut wired: Vec<&str> = scope.incoming(&node.id).map(|link| link.into.id.as_str()).collect();
            wired.sort_unstable();
            wired.dedup();
            let message = match wired.len() {
                0 => Some("Wait for all is waiting on nothing; connect two paths, or remove it."),
                1 => Some("Wait for all is waiting on one path; connect another, or remove it."),
                _ => None,
            };
            if let Some(message) = message {
                problems.push(error("F18", at(), message.into()));
            }
        }
        _ => {}
    }
}

/// `HH:MM`, 24-hour.
fn clock_time(text: &str) -> bool {
    let Some((hours, minutes)) = text.trim().split_once(':') else { return false };
    let number = |part: &str, max: u32| {
        (1..=2).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()) && part.parse::<u32>().is_ok_and(|n| n <= max)
    };
    number(hours, 23) && minutes.len() == 2 && number(minutes, 59)
}

/// What an MCP call lacks: its server or tool, else the first blank
/// argument ("Slack · post_message needs a channel.").
fn mcp_missing(server: &str, tool: &str, args: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    if server.trim().is_empty() || tool.trim().is_empty() {
        return Some("An MCP call needs a server and a tool.".into());
    }
    let (name, _) = args.iter().find(|(_, value)| value.as_str().is_some_and(|text| text.trim().is_empty()) || value.is_null())?;
    let name = name.replace('_', " ");
    Some(format!("{} · {} needs {} {name}.", server_name(server), tool.trim(), article(&name)))
}

/// W01: an unwired yes / no / failed / declined ends the run there.
/// W11: a top-level flow-run agent or team goes nowhere while Report to you exists.
fn dead_ends(scope: &Scope, node: &Node, flow_reached: &HashSet<&NodeId>, problems: &mut Vec<Problem>) {
    let title = scope.label(&node.id);
    let ends: Vec<(&str, String)> = match &node.kind {
        // A test or build node whose `then` is wired goes on either way.
        NodeKind::RunTests { .. } | NodeKind::Build { .. } if scope.outgoing(&node.id, "then").next().is_some() => Vec::new(),
        NodeKind::RunTests { .. } => vec![("yes", "when tests pass".into()), ("no", "when tests fail".into())],
        NodeKind::Build { .. } => vec![("yes", "when the build passes".into()), ("no", "when the build fails".into())],
        NodeKind::Branch { .. } => vec![("yes", "when the check says yes".into()), ("no", "when the check says no".into())],
        NodeKind::Commit { .. } => vec![("failed", "when the commit fails".into())],
        NodeKind::RunCommand { .. } | NodeKind::McpTool { .. } => vec![("failed", format!("when ‘{title}’ fails"))],
        NodeKind::AskMeFirst { .. } => vec![("declined", "when you decline".into())],
        _ => Vec::new(),
    };
    for (port, when) in ends {
        if scope.outgoing(&node.id, port).next().is_none() {
            let message = format!("‘{port}’ goes nowhere: {when}, the run ends there.");
            problems.push(warning("W01", vec![scope.node_target(&node.id)], message));
        }
    }
    // W11: a flow-run agent or team in a top-level flow with Report to you whose
    // outputs don't connect to any next step or report (excluding sibling steps
    // reached only behind `can ask` delegation, whose results return to their caller).
    if scope.id.is_none()
        && is_unit(&node.kind)
        && flow_reached.contains(&node.id)
        && scope.delegators(&node.id).is_empty()
        && entry_agent(scope.flow).as_ref() != Some(&node.id)
        && scope.graph.nodes.iter().any(|other| matches!(other.kind, NodeKind::ReportToYou(_)))
    {
        let has_outgoing =
            scope.links.iter().any(|link| link.from.id == node.id && matches!(link.kind(), WireKind::RunsNext | WireKind::Results));
        if !has_outgoing {
            let message = format!("‘{title}’ goes nowhere: its result never reaches Report to you or a next step.");
            problems.push(warning("W11", vec![scope.node_target(&node.id)], message));
        }
    }
}

// ---------------------------------------------------------------------------
// Swarm definitions (F15)

fn swarm_rules(flow: &Flow, problems: &mut Vec<Problem>) {
    // Where each definition is placed.
    let mut placed: BTreeMap<&SwarmId, Vec<Target>> = BTreeMap::new();
    let graphs = std::iter::once((None, &flow.graph)).chain(flow.swarms.iter().map(|(id, swarm)| (Some(id), &swarm.graph)));
    for (scope, graph) in graphs.clone() {
        for node in &graph.nodes {
            let at = Target::Node { scope: scope.cloned(), node: node.id.clone() };
            match &node.kind {
                NodeKind::Swarm { swarm } if flow.swarms.contains_key(swarm) => placed.entry(swarm).or_default().push(at),
                NodeKind::Swarm { .. } => {
                    problems.push(error("F15", vec![at], "This swarm's definition is missing from the flow. Remove it.".into()));
                }
                NodeKind::SwarmInput | NodeKind::SwarmOutput { .. } if scope.is_none() => {
                    let what = node_label(&node.kind, &flow.swarms);
                    problems.push(error("F15", vec![at], format!("{what} only works inside a swarm.")));
                }
                _ => {}
            }
        }
    }
    for (id, swarm) in &flow.swarms {
        let name = node_label(&NodeKind::Swarm { swarm: id.clone() }, &flow.swarms);
        let placements = placed.get(id).cloned().unwrap_or_else(|| vec![Target::Flow]);
        let inside = |node: &Node| Target::Node { scope: Some(id.clone()), node: node.id.clone() };
        let inputs: Vec<&Node> = swarm.graph.nodes.iter().filter(|node| matches!(node.kind, NodeKind::SwarmInput)).collect();
        let outputs: Vec<&Node> = swarm.graph.nodes.iter().filter(|node| matches!(node.kind, NodeKind::SwarmOutput { .. })).collect();
        match inputs.len() {
            0 => problems.push(error("F15", placements.clone(), format!("‘{name}’ has no Swarm input."))),
            1 => {}
            _ => problems.push(error(
                "F15",
                inputs.iter().map(|node| inside(node)).collect(),
                format!("‘{name}’ has more than one Swarm input."),
            )),
        }
        if outputs.is_empty() {
            problems.push(error("F15", placements.clone(), format!("‘{name}’ has no Swarm output.")));
        }
        for node in outputs {
            if let NodeKind::SwarmOutput { outputs } = &node.kind
                && outputs.iter().any(|output| output.trim().is_empty())
            {
                problems.push(error("F15", vec![inside(node)], format!("‘{name}’ has a result without a name.")));
            }
        }
        if contains(flow, id, &mut Vec::new()) {
            problems.push(error("F15", placements, format!("‘{name}’ contains itself.")));
        }
    }
}

/// Whether swarm `id` places itself, directly or through other swarms.
fn contains<'a>(flow: &'a Flow, id: &SwarmId, path: &mut Vec<&'a SwarmId>) -> bool {
    let Some((key, swarm)) = flow.swarms.get_key_value(id) else { return false };
    if path.contains(&key) {
        return false;
    }
    path.push(key);
    let found = swarm.graph.nodes.iter().any(|node| match &node.kind {
        NodeKind::Swarm { swarm } => swarm == path[0] || contains(flow, swarm, path),
        _ => false,
    });
    path.pop();
    found
}

// ---------------------------------------------------------------------------
// Agents across the flow (F07 budgets, F11, F13, W03, W04, W06)

const RESERVED: [&str; 3] = ["parent", "children", "all"];
/// The entry agent's bus seat; nobody else may take it.
const ROOT_SEAT: &str = "flock";
const MAX_COPIES: u16 = 64;

fn agent_rules(flow: &Flow, problems: &mut Vec<Problem>) {
    let entry = entry_agent(flow);
    let mut names: Vec<(String, String, Vec<Target>)> = Vec::new();
    for (scope, node, agent) in agents(flow) {
        let at = || vec![Target::Node { scope: scope.cloned(), node: node.id.clone() }];
        let role = agent.role.trim();
        let name = node_label(&node.kind, &flow.swarms);
        let key = role.to_lowercase();
        if role.is_empty() {
            problems.push(error("F11", at(), "An agent has no name. Agents address each other by name.".into()));
        } else if RESERVED.contains(&key.as_str()) {
            let message = format!("‘{role}’ is taken: agents write @parent, @children and @all to reach each other. Pick another name.");
            problems.push(error("F11", at(), message));
        } else if key == ROOT_SEAT && !(scope.is_none() && entry.as_ref() == Some(&node.id)) {
            let message = format!("Only the agent that answers you can be called ‘{role}’. Pick another name.");
            problems.push(error("F11", at(), message));
        } else {
            match names.iter_mut().find(|(known, _, _)| *known == key) {
                Some((_, _, targets)) => targets.extend(at()),
                None => names.push((key, role.to_owned(), at())),
            }
        }

        let copies = agent.limits.copies;
        if copies == 0 {
            problems.push(error("F13", at(), format!("‘{name}’ runs no copies; set copies at once to 1 or more.")));
        } else if copies > MAX_COPIES {
            problems.push(error("F13", at(), format!("‘{name}’ can run at most {MAX_COPIES} copies at once.")));
        } else if flow.limits.max_agents > 0 && copies > flow.limits.max_agents {
            let message = format!("{name} can run {copies} copies but the flow allows {} agents at once.", flow.limits.max_agents);
            problems.push(error("F13", at(), message));
        }

        match (agent.limits.budget_per_task, flow.limits.budget) {
            (Some(task), _) if !(task.is_finite() && task > 0.0) => {
                problems.push(error("F07", at(), "A budget needs an amount above $0.".into()));
            }
            (Some(task), Some(run)) if run.is_finite() && run > 0.0 && task > run => {
                let message = format!("Budget per task ({}) is more than the whole run's ({}).", usd(task), usd(run));
                problems.push(warning("W03", at(), message));
            }
            _ => {}
        }

        if agent.tools.builtin.contains(&Builtin::Debugger) && copies > 1 {
            let message = format!("{name} can run {copies} copies that would share one debugger. Set copies at once to 1.");
            problems.push(warning("W04", at(), message));
        }
        if agent.tools.builtin.contains(&Builtin::EditFiles) && copies >= 4 && !agent.limits.own_worktree {
            let message = format!("{copies} copies of {name} edit the same tree. Turn on their own copy of the repo.");
            problems.push(warning("W06", at(), message));
        }
    }
    for (_, role, at) in names.into_iter().filter(|(_, _, at)| at.len() > 1) {
        let message = format!("{} agents are called ‘{role}’. Agents address each other by name.", capitalized(&count(at.len())));
        problems.push(error("F11", at, message));
    }
}

// ---------------------------------------------------------------------------
// Delegation depth (F12)

/// An agent or swarm node in one placement, with the depth it runs at.
struct Unit {
    scope: Option<SwarmId>,
    node: NodeId,
    name: String,
    swarm: bool,
    depth: usize,
    /// The unit it got its depth from (its parent, or the swarm it is in).
    from: Option<usize>,
}

fn depth_rule(flow: &Flow, problems: &mut Vec<Problem>) {
    let mut units = Vec::new();
    let entry = entry_agent(flow);
    place(flow, None, &flow.graph, 1, entry.as_ref(), None, &mut Vec::new(), &mut units);
    let max = usize::from(flow.limits.max_depth);
    let deep: Vec<usize> = (0..units.len()).filter(|i| !units[*i].swarm && units[*i].depth > max).collect();
    let Some(&deepest) = deep.iter().max_by_key(|i| (units[**i].depth, std::cmp::Reverse(**i))) else { return };
    let mut chain = Vec::new();
    let mut at = Some(deepest);
    while let Some(i) = at {
        if !units[i].swarm {
            chain.push(units[i].name.clone());
        }
        at = units[i].from;
    }
    chain.reverse();
    let depth = units[deepest].depth;
    let levels = if depth == 1 { "level" } else { "levels" };
    let message =
        format!("Hands work {depth} {levels} deep ({}); this flow allows {max}. Raise max nesting depth or flatten it.", chain.join(" → "));
    let mut targets: Vec<Target> = Vec::new();
    for i in deep {
        let target = Target::Node { scope: units[i].scope.clone(), node: units[i].node.clone() };
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    problems.push(error("F12", targets, message));
}

/// The units of one graph placement: those the flow runs at `base` (the
/// entry agent at 0), delegated ones at their deepest parent's depth + 1
/// (a circle of delegation counts once: it is cut off at run time), and a
/// swarm's own units from the swarm's depth.
#[allow(clippy::too_many_arguments)]
fn place<'a>(
    flow: &'a Flow,
    id: Option<&'a SwarmId>,
    graph: &'a Graph,
    base: usize,
    entry: Option<&NodeId>,
    from: Option<usize>,
    path: &mut Vec<&'a SwarmId>,
    units: &mut Vec<Unit>,
) {
    let scope = Scope::new(flow, id, graph);
    let reached = scope.reach(None);
    let local: Vec<&Node> = graph.nodes.iter().filter(|node| is_unit(&node.kind) && reached.contains(&node.id)).collect();
    let index: HashMap<&NodeId, usize> = local.iter().enumerate().map(|(i, node)| (&node.id, i)).collect();
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); local.len()];
    for link in scope.links.iter().filter(|link| link.delegates()) {
        if let (Some(&a), Some(&b)) = (index.get(&link.from.id), index.get(&link.to.id)) {
            edges[a].push(b);
        }
    }
    let seed = |node: &Node| -> Option<usize> { if entry == Some(&node.id) { Some(0) } else { scope.flow_run(&node.id).then_some(base) } };
    let mut depth: Vec<Option<(usize, Option<usize>)>> = vec![None; local.len()];
    let components = sccs(&edges);
    let mut component = vec![0; local.len()];
    for (c, members) in components.iter().enumerate() {
        for &m in members {
            component[m] = c;
        }
    }
    // Tarjan lists an SCC after those it reaches: walk them in reverse.
    for members in components.iter().rev() {
        let mut best: Option<(usize, Option<usize>)> = None;
        for &m in members {
            if let Some(d) = seed(local[m])
                && best.is_none_or(|(b, _)| d > b)
            {
                best = Some((d, None));
            }
        }
        for (parent, children) in edges.iter().enumerate() {
            if component[parent] == component[members[0]] {
                continue;
            }
            if let Some((d, _)) = depth[parent]
                && children.iter().any(|child| members.contains(child))
                && best.is_none_or(|(b, _)| d + 1 > b)
            {
                best = Some((d + 1, Some(parent)));
            }
        }
        for &m in members {
            depth[m] = best;
        }
    }
    // Each local unit's index in `units` (unplaced ones have none).
    let mut global: Vec<Option<usize>> = vec![None; local.len()];
    for (i, node) in local.iter().enumerate() {
        let Some((d, _)) = depth[i] else { continue };
        global[i] = Some(units.len());
        units.push(Unit {
            scope: id.cloned(),
            node: node.id.clone(),
            name: node_label(&node.kind, &flow.swarms),
            swarm: matches!(node.kind, NodeKind::Swarm { .. }),
            depth: d,
            from,
        });
    }
    for (at, placed) in global.iter().zip(&depth) {
        if let (Some(at), Some((_, Some(parent)))) = (at, placed) {
            units[*at].from = global[*parent];
        }
    }
    for (node, at) in local.iter().zip(&global) {
        let (NodeKind::Swarm { swarm }, Some(at)) = (&node.kind, *at) else { continue };
        let Some((key, definition)) = flow.swarms.get_key_value(swarm) else { continue };
        if path.contains(&key) {
            continue;
        }
        path.push(key);
        place(flow, Some(key), &definition.graph, units[at].depth, None, Some(at), path, units);
        path.pop();
    }
}

#[cfg(test)]
mod tests;
