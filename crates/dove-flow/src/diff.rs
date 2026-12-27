//! What changed between two versions of a flow, change by change, in the
//! words the Versions tab and a teammate's change show ("Reverser can ask
//! Analyst", "Removed Tell me what it does", "Enough? uses Haiku 5 · was
//! Sonnet 5"), and which nodes and wires were added, changed or removed (the
//! graph marks them). Positions, ids and revs aren't changes.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as Json;

use crate::model::{AgentNode, Builtin, Condition, Flow, Node, NodeId, NodeKind, Wire, WireId, WireKind};

/// How a node or a change differs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Added,
    Changed,
    Removed,
}

/// One change, as a line of "What changed".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub mark: Mark,
    /// "Enough? uses Haiku 5".
    pub title: String,
    /// "was Sonnet 5"; may be empty.
    pub detail: String,
}

impl Change {
    fn new(mark: Mark, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { mark, title: title.into(), detail: detail.into() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowDiff {
    /// Every node that differs; the rest are the same.
    pub nodes: BTreeMap<NodeId, Mark>,
    /// Every wire that differs, by [`wire_key`], those of added and removed
    /// nodes included; the rest are the same.
    pub wires: BTreeMap<String, Mark>,
    /// The nodes at the ends of those wires.
    pub rewired: BTreeSet<NodeId>,
    pub changes: Vec<Change>,
}

impl FlowDiff {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// How `wire` differs, if it does.
    pub fn wire(&self, wire: &Wire) -> Option<Mark> {
        self.wires.get(&wire_key(wire)).copied()
    }

    /// Whether a node is part of a change: marked itself, or at an end of a
    /// marked wire (what the graph doesn't fade).
    pub fn touches(&self, id: &NodeId) -> bool {
        self.nodes.contains_key(id) || self.rewired.contains(id)
    }
}

/// What tells a wire apart from one version to the next (ids may be numbered
/// again): its kind and its two ends.
pub fn wire_key(wire: &Wire) -> String {
    format!("{:?} {}.{} {}.{}", wire.kind, wire.from.node, wire.from.port, wire.to.node, wire.to.port)
}

/// What a marked wire's pill says on the graph: "added: can ask for more",
/// "added: can talk", "removed: explanation", "changed: at most 2×".
pub fn wire_label(mark: Mark, wire: &Wire) -> String {
    let what = match wire.kind {
        WireKind::CanTalk if wire.from.node == wire.to.node => "copies can talk".to_owned(),
        WireKind::CanTalk => "can talk".to_owned(),
        WireKind::Results => port_words(wire.from.port.as_str()),
        WireKind::HandsWorkTo if wire.from.port.as_str() == "hands" => {
            if wire.ask.as_ref().is_some_and(|ask| ask.max > 1) {
                "can ask for more".to_owned()
            } else {
                "can ask".to_owned()
            }
        }
        WireKind::HandsWorkTo => "hands work".to_owned(),
        WireKind::RunsNext => wire.retry.map_or_else(|| "then".to_owned(), |times| format!("at most {times}×")),
    };
    let mark = match mark {
        Mark::Added => "added",
        Mark::Changed => "changed",
        Mark::Removed => "removed",
    };
    format!("{mark}: {what}")
}

/// Whether two flows are the same flow, ids and revs aside.
pub fn same(a: &Flow, b: &Flow) -> bool {
    strip(a) == strip(b) && graph_json(a) == graph_json(b)
}

/// The graph as JSON without where nodes sit and how wires bend.
fn graph_json(flow: &Flow) -> Json {
    let mut value = serde_json::to_value(&flow.graph).unwrap_or(Json::Null);
    for (list, field) in [("nodes", "at"), ("wires", "via")] {
        if let Some(items) = value.get_mut(list).and_then(Json::as_array_mut) {
            for item in items.iter_mut().filter_map(Json::as_object_mut) {
                item.remove(field);
            }
        }
    }
    value
}

/// The flow with what [`same`] ignores (and the graph, compared apart) blanked.
fn strip(flow: &Flow) -> Flow {
    Flow { id: Default::default(), rev: 0, graph: Default::default(), ..flow.clone() }
}

/// What a model selector is called when nothing better is known:
/// `anthropic/claude-opus-5-5` → "Opus 5.5", `deepseek/deepseek-v4` →
/// "DeepSeek V4", `@worker` → "Worker's model", empty → "the lead's model".
pub fn model_label(selector: &str) -> String {
    let selector = selector.split(':').next().unwrap_or(selector).trim();
    if selector.is_empty() {
        return "the lead's model".into();
    }
    if let Some(role) = selector.strip_prefix('@') {
        return format!("{}'s model", role_title(role));
    }
    let id = selector.rsplit('/').next().unwrap_or(selector);
    let id = id.strip_prefix("claude-").unwrap_or(id);
    let mut words: Vec<String> = Vec::new();
    for part in id.split(['-', '_']).filter(|part| !part.is_empty()) {
        let numeric = part.chars().all(|c| c.is_ascii_digit() || c == '.');
        match words.last_mut() {
            Some(last) if numeric && last.chars().last().is_some_and(|c| c.is_ascii_digit()) => {
                last.push('.');
                last.push_str(part);
            }
            _ => words.push(word(part)),
        }
    }
    words.join(" ")
}

fn word(part: &str) -> String {
    match part {
        "gpt" => "GPT".into(),
        "deepseek" => "DeepSeek".into(),
        "glm" => "GLM".into(),
        _ => {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
        }
    }
}

/// A role as people say it: the bundled `runner` is the Tester.
pub fn role_title(role: &str) -> String {
    match role.trim() {
        "" => "Agent".into(),
        "lead" | "Flock" | "flock" => "Lead".into(),
        "worker" => "Worker".into(),
        "reviewer" => "Reviewer".into(),
        "runner" => "Tester".into(),
        role => role.into(),
    }
}

/// The name a node shows on the graph and in "What changed".
pub fn node_title(node: &Node) -> String {
    if !node.name.trim().is_empty() {
        return node.name.trim().to_owned();
    }
    let titled = |title: &str, fallback: &str| if title.trim().is_empty() { fallback.to_owned() } else { title.trim().to_owned() };
    match &node.kind {
        NodeKind::Agent(agent) => role_title(&agent.role),
        NodeKind::TeamLead(agent) if agent.role.trim().is_empty() => "Lead".into(),
        NodeKind::TeamLead(agent) => role_title(&agent.role),
        NodeKind::RunCommand { title, .. } => titled(title, "Command"),
        NodeKind::RunTests { title, .. } => titled(title, "Run tests"),
        NodeKind::Build { title, .. } => titled(title, "Build"),
        NodeKind::McpTool { title, .. } => titled(title, "MCP tool"),
        _ => kind_title(&node.kind),
    }
}

/// A node kind's own name ("On task", "Ask me"), from its tag, so kinds
/// added later still read.
fn kind_title(kind: &NodeKind) -> String {
    let tag =
        serde_json::to_value(kind).ok().and_then(|value| value.get("kind").and_then(Json::as_str).map(str::to_owned)).unwrap_or_default();
    match tag.as_str() {
        "onPrompt" => "On task".into(),
        "onPrComment" => "On PR comment".into(),
        "onFileSave" => "On file save".into(),
        "onSchedule" => "On schedule".into(),
        "onMerge" => "On merge".into(),
        "onIssue" => "On issue".into(),
        "onPullRequest" => "On PR".into(),
        "runCommand" => "Command".into(),
        "mcpTool" => "MCP tool".into(),
        "askMeFirst" => "Ask me".into(),
        "branch" => "Check".into(),
        "parallel" => "At once".into(),
        "waitForAll" => "Wait for all".into(),
        "loopUntil" => "Loop".into(),
        "swarm" => "Team".into(),
        "swarmInput" => "From the flow".into(),
        "swarmOutput" => "Back to the flow".into(),
        "reportToYou" => "Report to you".into(),
        "openPullRequest" => "Open a pull request".into(),
        "commit" => "Commit".into(),
        other => humanize(other),
    }
}

/// `waitForAll` → "Wait for all".
fn humanize(tag: &str) -> String {
    let mut out = String::new();
    for c in tag.chars() {
        if c.is_uppercase() {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    word(&out)
}

/// What a node does, in a few words (an agent's purpose, a command): a
/// removed or added node's second line.
fn what_it_does(node: &Node) -> String {
    match &node.kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => sentence_case_off(&agent.purpose),
        NodeKind::RunCommand { command, .. } => format!("ran {command}"),
        NodeKind::RunTests { command: Some(command), .. } => format!("ran {command}"),
        NodeKind::RunTests { filter: Some(filter), .. } => format!("ran the tests matching {filter}"),
        NodeKind::RunTests { .. } => "ran the tests".into(),
        NodeKind::AskMeFirst { question, .. } => format!("asked “{question}”"),
        NodeKind::Branch { condition: Condition::Judge { question, .. } } => format!("asked “{question}”"),
        _ => String::new(),
    }
}

/// "Shows you the explanation." → "shows you the explanation": a clause.
fn sentence_case_off(text: &str) -> String {
    let text = text.trim().trim_end_matches('.');
    let mut chars = text.chars();
    let Some(first) = chars.next() else { return String::new() };
    // Keep names ("IDA pulls…") and acronyms as they are.
    if chars.clone().next().is_some_and(char::is_uppercase) {
        return text.to_owned();
    }
    first.to_lowercase().chain(chars).collect()
}

fn tool_words(tool: Builtin) -> &'static str {
    match tool {
        Builtin::Terminal => "use the terminal",
        Builtin::EditFiles => "edit files",
        Builtin::Debugger => "debug",
        Builtin::Browser => "use the browser",
        Builtin::Computer => "use the computer",
        Builtin::Web => "search the web",
    }
}

/// `old` → `new`, every change. `model_name` names a model selector (the
/// caller knows the catalog; [`model_label`] when it doesn't).
pub fn diff(old: &Flow, new: &Flow, model_name: &dyn Fn(&str) -> String) -> FlowDiff {
    let mut out = FlowDiff::default();
    let old_nodes: BTreeMap<&NodeId, &Node> = old.graph.nodes.iter().map(|node| (&node.id, node)).collect();
    let new_nodes: BTreeMap<&NodeId, &Node> = new.graph.nodes.iter().map(|node| (&node.id, node)).collect();
    let name_in = |nodes: &BTreeMap<&NodeId, &Node>, id: &NodeId| nodes.get(id).map_or_else(|| id.to_string(), |node| node_title(node));
    let carried_in = |nodes: &BTreeMap<&NodeId, &Node>, wire: &Wire| carried(nodes.get(&wire.from.node).copied(), wire.from.port.as_str());

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    for node in &new.graph.nodes {
        match old_nodes.get(&node.id) {
            None => {
                out.nodes.insert(node.id.clone(), Mark::Added);
                added.push(Change::new(Mark::Added, format!("Added {}", node_title(node)), what_it_does(node)));
            }
            Some(before) => {
                let lines = node_changes(before, node, model_name);
                if !lines.is_empty() {
                    out.nodes.insert(node.id.clone(), Mark::Changed);
                    changed.extend(lines);
                }
            }
        }
    }
    for node in &old.graph.nodes {
        if !new_nodes.contains_key(&node.id) {
            out.nodes.insert(node.id.clone(), Mark::Removed);
            let does = what_it_does(node);
            removed.push(Change::new(
                Mark::Removed,
                format!("Removed {}", node_title(node)),
                if does.is_empty() { does } else { format!("it {does}") },
            ));
        }
    }

    // Wires by their ends (ids may be numbered again); those of added or
    // removed nodes go with the node in words, and are marked with it.
    let old_wires: BTreeMap<_, &Wire> = old.graph.wires.iter().map(|wire| (wire_key(wire), wire)).collect();
    let new_wires: BTreeMap<_, &Wire> = new.graph.wires.iter().map(|wire| (wire_key(wire), wire)).collect();
    let node_mark = |wire: &Wire| {
        [&wire.from.node, &wire.to.node].iter().find_map(|id| out.nodes.get(*id).copied().filter(|mark| *mark != Mark::Changed))
    };
    let mut wire_added = Vec::new();
    let mut wire_removed = Vec::new();
    let mut wire_changed = Vec::new();
    let mut wires = BTreeMap::new();
    for (key, wire) in &new_wires {
        if let Some(mark) = node_mark(wire) {
            wires.insert(key.clone(), mark);
            continue;
        }
        let (from, to) = (name_in(&new_nodes, &wire.from.node), name_in(&new_nodes, &wire.to.node));
        match old_wires.get(key) {
            None => {
                wires.insert(key.clone(), Mark::Added);
                wire_added.push(wire_change(Mark::Added, wire, &from, &to, &carried_in(&new_nodes, wire)));
            }
            Some(before) if wire_json(before) != wire_json(wire) => {
                wires.insert(key.clone(), Mark::Changed);
                let mut line = wire_change(Mark::Changed, wire, &from, &to, &carried_in(&new_nodes, wire));
                let was = wire_change(Mark::Changed, before, &from, &to, &carried_in(&old_nodes, before)).detail;
                line.detail = match (line.detail.is_empty(), was.is_empty()) {
                    (false, false) => format!("{} · was {}", line.detail, was),
                    (true, false) => format!("was {was}"),
                    _ => line.detail,
                };
                wire_changed.push(line);
            }
            Some(_) => {}
        }
    }
    for (key, wire) in &old_wires {
        if new_wires.contains_key(key) {
            continue;
        }
        wires.insert(key.clone(), Mark::Removed);
        if node_mark(wire).is_none() {
            let (from, to) = (name_in(&old_nodes, &wire.from.node), name_in(&old_nodes, &wire.to.node));
            wire_removed.push(wire_gone(wire, &from, &to, &carried_in(&old_nodes, wire)));
        }
    }
    out.rewired = old_wires
        .iter()
        .chain(&new_wires)
        .filter(|(key, _)| wires.contains_key(*key))
        .flat_map(|(_, wire)| [wire.from.node.clone(), wire.to.node.clone()])
        .collect();
    out.wires = wires;

    out.changes.extend(added);
    out.changes.extend(wire_added);
    out.changes.extend(removed);
    out.changes.extend(wire_removed);
    out.changes.extend(changed);
    out.changes.extend(wire_changed);
    out.changes.extend(flow_changes(old, new));
    out
}

/// A wire as JSON without its id (what makes two wires with the same ends differ).
fn wire_json(wire: &Wire) -> Json {
    let mut value = serde_json::to_value(wire).unwrap_or(Json::Null);
    if let Some(object) = value.as_object_mut() {
        object.remove("id");
        object.remove("via");
    }
    value
}

/// "up to 5 times, to decompile more": what a can-talk wire's ask says.
fn ask_words(wire: &Wire) -> String {
    let value = serde_json::to_value(wire).unwrap_or(Json::Null);
    let ask = value.get("ask");
    let max = ask.and_then(|ask| ask.get("max")).and_then(Json::as_u64);
    let purpose = ask.and_then(|ask| ask.get("purpose")).and_then(Json::as_str).map(str::trim).filter(|purpose| !purpose.is_empty());
    match (max, purpose) {
        (Some(max), Some(purpose)) => format!("up to {max} times, {}", to_clause(purpose)),
        (Some(max), None) => format!("up to {max} times"),
        (None, Some(purpose)) => to_clause(purpose),
        (None, None) => String::new(),
    }
}

fn to_clause(purpose: &str) -> String {
    let purpose = sentence_case_off(purpose);
    if purpose.starts_with("to ") { purpose } else { format!("to {purpose}") }
}

fn port_words(port: &str) -> String {
    match port {
        "result" | "output" | "all" => "result".into(),
        port => humanize(port).to_lowercase(),
    }
}

/// What a wire from `node`'s `port` carries: an agent's result by the name
/// it returns ("explanation"), else the port in words.
fn carried(node: Option<&Node>, port: &str) -> String {
    let returns = node
        .and_then(|node| node.kind.agent())
        .and_then(|agent| agent.returns.as_ref())
        .map(|returns| returns.name.trim())
        .filter(|name| !name.is_empty());
    match returns {
        Some(name) if port == "result" => name.to_owned(),
        _ => port_words(port),
    }
}

fn wire_change(mark: Mark, wire: &Wire, from: &str, to: &str, what: &str) -> Change {
    match wire.kind {
        WireKind::CanTalk if wire.from.node == wire.to.node => Change::new(mark, format!("{from} copies can talk"), String::new()),
        WireKind::CanTalk => Change::new(mark, format!("{from} and {to} can talk"), String::new()),
        WireKind::Results => Change::new(mark, format!("{to} gets the {what}"), format!("from {from}")),
        WireKind::HandsWorkTo if wire.from.port.as_str() == "hands" => Change::new(mark, format!("{from} can ask {to}"), ask_words(wire)),
        WireKind::HandsWorkTo => Change::new(mark, format!("{from} hands work to {to}"), String::new()),
        WireKind::RunsNext => match wire.retry {
            Some(times) => Change::new(mark, format!("{to} runs again after {from}"), format!("at most {times}×")),
            None => Change::new(mark, format!("{to} runs after {from}"), String::new()),
        },
    }
}

fn wire_gone(wire: &Wire, from: &str, to: &str, what: &str) -> Change {
    let title = match wire.kind {
        WireKind::CanTalk if wire.from.node == wire.to.node => format!("{from} copies can't talk any more"),
        WireKind::CanTalk => format!("{from} and {to} can't talk any more"),
        WireKind::Results => format!("{to} no longer gets the {what}"),
        WireKind::HandsWorkTo if wire.from.port.as_str() == "hands" => format!("{from} can't ask {to} any more"),
        WireKind::HandsWorkTo => format!("{from} no longer hands work to {to}"),
        WireKind::RunsNext => format!("{to} no longer runs after {from}"),
    };
    Change::new(Mark::Removed, title, String::new())
}

/// A node as JSON without where it sits.
fn node_json(node: &Node) -> Json {
    let mut value = serde_json::to_value(node).unwrap_or(Json::Null);
    if let Some(object) = value.as_object_mut() {
        object.remove("at");
    }
    value
}

fn node_changes(old: &Node, new: &Node, model_name: &dyn Fn(&str) -> String) -> Vec<Change> {
    if node_json(old) == node_json(new) {
        return Vec::new();
    }
    let name = node_title(new);
    let changed = |title: String, detail: String| Change::new(Mark::Changed, title, detail);
    let mut out = Vec::new();
    match (&old.kind, &new.kind) {
        (NodeKind::Agent(a) | NodeKind::TeamLead(a), NodeKind::Agent(b) | NodeKind::TeamLead(b)) => {
            out.extend(agent_changes(&node_title(old), &name, a, b, model_name));
        }
        (NodeKind::RunCommand { command: a, .. }, NodeKind::RunCommand { command: b, .. }) if a != b => {
            out.push(changed(format!("{name} runs {b}"), format!("was {a}")));
        }
        (NodeKind::RunTests { filter: fa, command: ca, .. }, NodeKind::RunTests { filter: fb, command: cb, .. })
            if (fa, ca) != (fb, cb) =>
        {
            if fa != fb {
                let says = |filter: &Option<String>| {
                    filter.as_deref().map_or_else(|| "every test".to_owned(), |filter| format!("tests matching {filter}"))
                };
                out.push(changed(format!("{name} runs {}", says(fb)), format!("was {}", says(fa))));
            }
            if ca != cb {
                let says = |command: &Option<String>| command.clone().unwrap_or_else(|| "the detected test command".to_owned());
                out.push(changed(format!("{name} runs {}", says(cb)), format!("was {}", says(ca))));
            }
        }
        (
            NodeKind::Branch { condition: Condition::Judge { question: qa, model: ma } },
            NodeKind::Branch { condition: Condition::Judge { question: qb, model: mb } },
        ) => {
            if qa != qb {
                out.push(changed(format!("{name} asks “{qb}”"), format!("was “{qa}”")));
            }
            if ma != mb {
                // A blank judge runs on the light model, the Tester's.
                let says = |model: &str| model_name(if model.trim().is_empty() { "@runner" } else { model });
                out.push(changed(format!("{name} uses {}", says(mb)), format!("was {}", says(ma))));
            }
        }
        (NodeKind::AskMeFirst { question: a, .. }, NodeKind::AskMeFirst { question: b, .. }) if a != b => {
            out.push(changed(format!("{name} asks “{b}”"), format!("was “{a}”")));
        }
        _ => {}
    }
    // Anything else (a title, a field a later kind adds) still shows.
    if out.is_empty() {
        let before = node_title(old);
        if before != name {
            out.push(changed(format!("{before} is now {name}"), "renamed".into()));
        } else {
            out.push(changed(format!("{name} changed"), String::new()));
        }
    }
    out
}

fn agent_changes(before: &str, name: &str, a: &AgentNode, b: &AgentNode, model_name: &dyn Fn(&str) -> String) -> Vec<Change> {
    let changed = |title: String, detail: String| Change::new(Mark::Changed, title, detail);
    let mut out = Vec::new();
    if before != name {
        out.push(changed(format!("{before} is now {name}"), "renamed".into()));
    }
    if a.model != b.model {
        out.push(changed(format!("{name} uses {}", model_name(&b.model)), format!("was {}", model_name(&a.model))));
    }
    if a.effort != b.effort {
        let effort = |effort: Option<crate::model::Effort>| {
            effort.map_or_else(|| "its model's usual".to_owned(), |effort| format!("{effort:?}").to_lowercase())
        };
        out.push(changed(format!("{name} thinks at {}", effort(b.effort)), format!("was {}", effort(a.effort))));
    }
    let gained: Vec<&str> = b.tools.builtin.difference(&a.tools.builtin).map(|tool| tool_words(*tool)).collect();
    let lost: Vec<&str> = a.tools.builtin.difference(&b.tools.builtin).map(|tool| tool_words(*tool)).collect();
    if !gained.is_empty() {
        out.push(changed(format!("{name} can {}", and_list(&gained)), "couldn't before".into()));
    }
    if !lost.is_empty() {
        out.push(changed(format!("{name} can't {} any more", and_list(&lost)), "could before".into()));
    }
    if a.tools.mcp != b.tools.mcp {
        out.push(changed(format!("{name}'s tool servers changed"), String::new()));
    }
    if a.limits.copies != b.limits.copies {
        out.push(changed(format!("{name} runs ×{}", b.limits.copies), format!("was ×{}", a.limits.copies)));
    }
    if a.limits.owns != b.limits.owns {
        let fmt_owns = |owns: &[String]| if owns.is_empty() { "any file".to_owned() } else { owns.join(", ") };
        out.push(changed(format!("{name} owns {}", fmt_owns(&b.limits.owns)), format!("was {}", fmt_owns(&a.limits.owns))));
    }
    if a.instructions != b.instructions {
        out.push(changed(format!("{name}'s instructions changed"), short(&b.instructions)));
    }
    if a.purpose != b.purpose {
        out.push(changed(format!("{name}'s job changed"), short(&b.purpose)));
    }
    let rest = |agent: &AgentNode| AgentNode {
        role: String::new(),
        model: String::new(),
        effort: None,
        tools: Default::default(),
        instructions: String::new(),
        purpose: String::new(),
        limits: crate::model::AgentLimits { copies: 1, owns: Vec::new(), ..agent.limits.clone() },
        ..agent.clone()
    };
    if rest(a) != rest(b) {
        out.push(changed(format!("{name}'s settings changed"), String::new()));
    }
    out
}

fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The first 60 characters of a long text, on one line.
fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= 60 { line } else { format!("{}…", line.chars().take(59).collect::<String>()) }
}

fn flow_changes(old: &Flow, new: &Flow) -> Vec<Change> {
    let changed = |title: String, detail: String| Change::new(Mark::Changed, title, detail);
    let mut out = Vec::new();
    if old.name != new.name {
        out.push(changed(format!("Renamed to “{}”", new.name), format!("was “{}”", old.name)));
    }
    if old.summary != new.summary {
        out.push(changed("Its description changed".into(), short(&new.summary)));
    }
    if old.limits.budget != new.limits.budget {
        let says = |budget: Option<f64>| budget.map_or_else(|| "no limit".to_owned(), |budget| format!("${budget:.2} a run"));
        out.push(changed(format!("Limit: {}", says(new.limits.budget)), format!("was {}", says(old.limits.budget))));
    }
    if old.talk != new.talk || old.limits.max_agents != new.limits.max_agents || old.limits.max_depth != new.limits.max_depth {
        out.push(changed("Who may talk to whom, or how many at once, changed".into(), String::new()));
    }
    if old.guards != new.guards {
        out.push(changed("Its guards changed".into(), String::new()));
    }
    if old.swarms != new.swarms {
        out.push(changed("A team inside it changed".into(), String::new()));
    }
    let extra = |flow: &Flow| {
        let mut value = serde_json::to_value(&flow.graph).unwrap_or(Json::Null);
        if let Some(object) = value.as_object_mut() {
            object.remove("nodes");
            object.remove("wires");
        }
        value
    };
    if extra(old) != extra(new) {
        out.push(changed("Its notes on the graph changed".into(), String::new()));
    }
    out
}

/// A version's one line: its first change, or its first two ("Reverser can
/// ask Analyst; removed Tell me what it does"), "and N more" past that. A
/// lone model change says what it replaced ("Enough? uses Haiku 5 instead
/// of Sonnet 5").
pub fn summary(changes: &[Change]) -> String {
    let lower = |title: &str| {
        let verb = ["Added ", "Removed ", "Renamed ", "Its ", "Limit: ", "A team ", "Who "].iter().any(|verb| title.starts_with(verb));
        if verb {
            let mut chars = title.chars();
            chars.next().map(|first| first.to_lowercase().chain(chars).collect()).unwrap_or_default()
        } else {
            title.to_owned()
        }
    };
    match changes {
        [] => "No changes".into(),
        [one] => match one.detail.strip_prefix("was ") {
            Some(was) if one.title.contains(" uses ") => format!("{} instead of {was}", one.title),
            _ => one.title.clone(),
        },
        [a, b] => format!("{}; {}", a.title, lower(&b.title)),
        [a, b, rest @ ..] => format!("{}; {} and {} more", a.title, lower(&b.title), rest.len()),
    }
}

/// `new` with what `old` had and `new` doesn't (nodes and wires) put back, so
/// a graph can draw it marked removed where it was. A put-back wire whose id
/// `new` uses again gets one of its own.
pub fn shown(old: &Flow, new: &Flow) -> Flow {
    let mut flow = new.clone();
    let kept: BTreeSet<&NodeId> = new.graph.nodes.iter().map(|node| &node.id).collect();
    flow.graph.nodes.extend(old.graph.nodes.iter().filter(|node| !kept.contains(&node.id)).cloned());
    let keys: BTreeSet<String> = new.graph.wires.iter().map(wire_key).collect();
    let mut ids: BTreeSet<WireId> = new.graph.wires.iter().map(|wire| wire.id.clone()).collect();
    for wire in old.graph.wires.iter().filter(|wire| !keys.contains(&wire_key(wire))) {
        let mut wire = wire.clone();
        let mut n = 0;
        while ids.contains(&wire.id) {
            n += 1;
            wire.id = WireId::new(format!("{}-was{n}", wire.id));
        }
        ids.insert(wire.id.clone());
        flow.graph.wires.push(wire);
    }
    flow
}

#[cfg(test)]
mod tests;
