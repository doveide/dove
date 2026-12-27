//! Every node's ports, and which wire two ports make. Wire kinds are never
//! chosen: they follow from the ports they join ([`infer`]).
//!
//! | out → in | wire |
//! |---|---|
//! | `Exec` → `Exec` | runs next |
//! | `Work` (the flow hands work: a trigger's `task`, Parallel's lanes) or `Delegate` (an agent's `hands`, decided at run time) → `Task` | hands work to |
//! | `Data` → `Data` | results |
//! | `Talk` ↔ `Talk` | can talk |
//!
//! A node whose `task` receives work and whose `start` is unwired starts when
//! the work arrives; with `start` wired it waits for it and takes the latest work.

use std::collections::BTreeMap;

use crate::model::{Graph, NodeKind, PinType, PortId, PortRef, Swarm, SwarmId, WireKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortType {
    Exec,
    /// The flow hands work on deterministically (trigger `task`, Parallel lanes, Swarm input `task`).
    Work,
    /// An agent's `hands`: its `task` tool lists the targets; it decides when and how many.
    Delegate,
    /// Takes work (from `Work` or `Delegate`).
    Task,
    Data,
    /// The diamonds on top and bottom of agents and swarms.
    Talk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PortDir {
    In,
    Out,
    /// Can-talk ports: undirected.
    Side,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub id: PortId,
    pub dir: PortDir,
    pub ty: PortType,
    /// What the canvas writes beside it ("hands work to", "when done").
    pub label: String,
    /// Accepts several wires (`results`, `inputs`); outputs always fan out.
    pub multi: bool,
    /// Drawn only while wired, hovered, selected or during a connect drag.
    pub optional: bool,
    /// A data port's type (its dot's colour); `None`: it takes or gives any.
    pub pin: Option<PinType>,
}

fn port(id: &str, dir: PortDir, ty: PortType, label: &str) -> Port {
    let pin = (ty == PortType::Data && dir == PortDir::Out).then_some(PinType::Text);
    Port { id: PortId::new(id), dir, ty, label: label.to_owned(), multi: false, optional: false, pin }
}

fn input(id: &str, ty: PortType) -> Port {
    port(id, PortDir::In, ty, id)
}

fn output(id: &str, ty: PortType) -> Port {
    port(id, PortDir::Out, ty, id)
}

fn typed(port: Port, pin: PinType) -> Port {
    Port { pin: Some(pin), ..port }
}

fn talk() -> Port {
    Port { optional: true, ..port("talk", PortDir::Side, PortType::Talk, "can talk") }
}

fn multi(port: Port) -> Port {
    Port { multi: true, ..port }
}

fn optional(port: Port) -> Port {
    Port { optional: true, ..port }
}

fn labelled(port: Port, label: &str) -> Port {
    Port { label: label.to_owned(), ..port }
}

/// `a`, `b`, … for Parallel lanes and Wait for all inputs.
pub fn lane(index: u8) -> String {
    char::from(b'a' + index.min(25)).to_string()
}

/// The ports of a node of `kind`, inputs first. Swarm nodes read their
/// definition in `swarms` (its Swarm output's names).
pub fn ports(kind: &NodeKind, swarms: &BTreeMap<SwarmId, Swarm>) -> Vec<Port> {
    use PortType::*;
    match kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
            let done = if matches!(kind, NodeKind::TeamLead(_)) { "when done" } else { "then" };
            let returns = agent.returns.clone().unwrap_or_default();
            let result = match returns.name.trim() {
                "" => output("result", Data),
                name => labelled(output("result", Data), name),
            };
            vec![
                optional(input("start", Exec)),
                input("task", Task),
                optional(multi(input("inputs", Data))),
                talk(),
                labelled(output("then", Exec), done),
                optional(labelled(output("hands", Delegate), "hands work to")),
                optional(typed(result, returns.ty)),
            ]
        }
        NodeKind::Swarm { swarm } => {
            let mut ports = vec![optional(input("start", Exec)), input("task", Task), talk(), optional(output("then", Exec))];
            let outputs = swarms.get(swarm).map(swarm_outputs).unwrap_or_default();
            ports.extend(outputs.iter().map(|name| output(name, Data)));
            ports
        }
        NodeKind::SwarmInput => vec![optional(output("then", Exec)), output("task", Work)],
        NodeKind::SwarmOutput { outputs } => {
            let mut ports = vec![optional(input("done", Exec))];
            ports.extend(outputs.iter().map(|name| multi(input(name, Data))));
            ports
        }
        NodeKind::Branch { condition } => {
            let mut ports = vec![input("check", Exec), optional(input("value", Data)), output("yes", Exec), output("no", Exec)];
            if matches!(condition, crate::model::Condition::Judge { .. }) {
                ports.push(optional(output("reason", Data)));
            }
            ports
        }
        NodeKind::Parallel { lanes } => {
            let mut ports = vec![input("start", Exec), input("task", Task)];
            ports.extend((0..*lanes).map(|index| output(&lane(index), Work)));
            ports
        }
        NodeKind::WaitForAll { inputs } => {
            let mut ports: Vec<Port> = (0..*inputs).map(|index| input(&lane(index), Data)).collect();
            ports.push(output("then", Exec));
            ports.push(optional(output("conflict", Exec)));
            ports.push(output("all", Data));
            ports
        }
        NodeKind::LoopUntil { .. } => vec![
            input("start", Exec),
            input("again", Exec),
            optional(input("value", Data)),
            output("body", Exec),
            output("done", Exec),
            labelled(output("gaveUp", Exec), "gave up"),
        ],
        NodeKind::AskMeFirst { .. } => {
            vec![input("ask", Exec), optional(input("context", Data)), output("approved", Exec), output("declined", Exec)]
        }
        NodeKind::RunTests { .. } | NodeKind::Build { .. } => vec![
            input("check", Exec),
            optional(input("input", Data)),
            optional(output("then", Exec)),
            optional(typed(output("passed", Data), PinType::YesNo)),
            optional(output("yes", Exec)),
            optional(output("no", Exec)),
            optional(output("output", Data)),
        ],
        NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::McpTool { .. } => vec![
            input("run", Exec),
            optional(input("input", Data)),
            output("then", Exec),
            optional(output("failed", Exec)),
            optional(output("output", Data)),
        ],
        NodeKind::OpenPullRequest { .. } => vec![
            input("open", Exec),
            optional(typed(input("changes", Data), PinType::Files)),
            output("then", Exec),
            optional(output("failed", Exec)),
            optional(output("url", Data)),
        ],
        NodeKind::OnPrompt
        | NodeKind::OnPrComment { .. }
        | NodeKind::OnFileSave { .. }
        | NodeKind::OnSchedule { .. }
        | NodeKind::OnMerge { .. }
        | NodeKind::OnIssue { .. }
        | NodeKind::OnPullRequest { .. } => {
            vec![output("then", Exec), output("task", Work)]
        }
        NodeKind::ReportToYou(_) => vec![input("report", Exec), multi(input("results", Data))],
    }
}

/// The result ports a swarm shows: its Swarm output nodes' names, in order.
pub fn swarm_outputs(swarm: &Swarm) -> Vec<String> {
    swarm
        .graph
        .nodes
        .iter()
        .filter_map(|node| match &node.kind {
            NodeKind::SwarmOutput { outputs } => Some(outputs.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The port `id` of a node of `kind`.
pub fn find(kind: &NodeKind, swarms: &BTreeMap<SwarmId, Swarm>, id: &PortId) -> Option<Port> {
    ports(kind, swarms).into_iter().find(|port| &port.id == id)
}

/// The wire `from` → `to` makes, if they connect.
pub fn infer(from: &Port, to: &Port) -> Option<WireKind> {
    use PortType::*;
    match (from.dir, from.ty, to.dir, to.ty) {
        (PortDir::Side, Talk, PortDir::Side, Talk) => Some(WireKind::CanTalk),
        (PortDir::Out, Exec, PortDir::In, Exec) => Some(WireKind::RunsNext),
        (PortDir::Out, Work | Delegate, PortDir::In, Task) => Some(WireKind::HandsWorkTo),
        (PortDir::Out, Data, PortDir::In, Data) => Some(WireKind::Results),
        _ => None,
    }
}

/// Why two ports can't be wired; the canvas says it while dragging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    MissingNode(String),
    MissingPort {
        node: String,
        port: String,
    },
    Mismatch {
        from: String,
        to: String,
    },
    /// An input that takes one wire already has one.
    Taken {
        port: String,
    },
    SelfWire,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::MissingNode(node) => write!(f, "There is no node `{node}`."),
            Refusal::MissingPort { node, port } => write!(f, "`{node}` has no port `{port}`."),
            Refusal::Mismatch { from, to } => write!(f, "‘{from}’ can't connect to ‘{to}’."),
            Refusal::Taken { port } => write!(f, "‘{port}’ already has a wire; remove it first."),
            Refusal::SelfWire => f.write_str("A node can't run itself; use a retry or Loop until."),
        }
    }
}

/// Whether a new wire `from` → `to` may join `graph` (with the swarms its
/// Swarm nodes place), and its kind. Loops on one node are allowed for can
/// talk (its copies may talk to each other) and hands work to (its copies may
/// hand work to further copies, as Flock's workers do, cut off by the depth
/// limit); runs next back into a node goes through a retry or Loop until.
pub fn connect(graph: &Graph, swarms: &BTreeMap<SwarmId, Swarm>, from: &PortRef, to: &PortRef) -> Result<WireKind, Refusal> {
    let lookup = |end: &PortRef| -> Result<Port, Refusal> {
        let node = graph.node(&end.node).ok_or_else(|| Refusal::MissingNode(end.node.0.clone()))?;
        find(&node.kind, swarms, &end.port).ok_or_else(|| Refusal::MissingPort { node: end.node.0.clone(), port: end.port.0.clone() })
    };
    let (out, into) = (lookup(from)?, lookup(to)?);
    let kind = infer(&out, &into).ok_or_else(|| Refusal::Mismatch { from: out.label.clone(), to: into.label.clone() })?;
    if from.node == to.node && !matches!(kind, WireKind::CanTalk | WireKind::HandsWorkTo) {
        return Err(Refusal::SelfWire);
    }
    let taken = !into.multi
        && into.dir == PortDir::In
        && into.ty != PortType::Task
        && into.ty != PortType::Exec
        && graph.wires.iter().any(|wire| &wire.to == to);
    if taken {
        return Err(Refusal::Taken { port: into.label });
    }
    Ok(kind)
}
