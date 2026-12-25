//! The editor's changes to a flow as invertible operations: every edit the
//! canvas, the inspector and the keyboard make is an [`Edit`] applied to the
//! [`Flow`] and pushed to the undo history, which undoes it by applying its
//! [`Edit::inverse`]. Pure: no GPUI, unit-tested on random graphs.
//!
//! Also here, because they are pure graph surgery built from edits: making a
//! swarm out of a selection ([`make_swarm`]) and its inverse ([`ungroup`]),
//! and a pasted fragment's id remapping ([`Fragment`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use dove_flow::model::{
    Comment, Flow, FlowLimits, Graph, GuardRef, Node, NodeId, NodeKind, PortId, PortRef, Pos, Swarm, SwarmId, TalkMode, Wire, WireId,
    WireKind,
};
use serde::{Deserialize, Serialize};

/// Where a graph sits: `[]` is the flow's top level, `[n3]` the swarm the
/// top-level node `n3` places, `[n3, s7]` a swarm placed inside that one.
pub type ScopePath = Vec<NodeId>;

/// The swarm a scope path ends in (`None` at the top level, or when a step
/// isn't a Swarm node).
pub fn scope_swarm(flow: &Flow, scope: &[NodeId]) -> Option<SwarmId> {
    let mut graph = &flow.graph;
    let mut swarm = None;
    for id in scope {
        let NodeKind::Swarm { swarm: inner } = &graph.node(id)?.kind else { return None };
        graph = &flow.swarms.get(inner)?.graph;
        swarm = Some(inner.clone());
    }
    swarm
}

/// The graph at `scope`.
pub fn graph<'a>(flow: &'a Flow, scope: &[NodeId]) -> Option<&'a Graph> {
    match scope_swarm(flow, scope) {
        Some(swarm) => flow.swarms.get(&swarm).map(|swarm| &swarm.graph),
        None if scope.is_empty() => Some(&flow.graph),
        None => None,
    }
}

pub fn graph_mut<'a>(flow: &'a mut Flow, scope: &[NodeId]) -> Option<&'a mut Graph> {
    match scope_swarm(flow, scope) {
        Some(swarm) => flow.swarms.get_mut(&swarm).map(|swarm| &mut swarm.graph),
        None if scope.is_empty() => Some(&mut flow.graph),
        None => None,
    }
}

/// The flow's own settings, as the inspector edits them with nothing selected.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowMeta {
    pub name: String,
    pub summary: String,
    pub limits: FlowLimits,
    pub talk: TalkMode,
    /// Guards for every agent of the flow.
    pub guards: Vec<GuardRef>,
}

impl FlowMeta {
    pub fn of(flow: &Flow) -> Self {
        Self {
            name: flow.name.clone(),
            summary: flow.summary.clone(),
            limits: flow.limits.clone(),
            talk: flow.talk,
            guards: flow.guards.clone(),
        }
    }

    fn put(&self, flow: &mut Flow) {
        flow.name.clone_from(&self.name);
        flow.summary.clone_from(&self.summary);
        flow.limits = self.limits.clone();
        flow.talk = self.talk;
        flow.guards.clone_from(&self.guards);
    }
}

/// One invertible change. Node and wire lists carry their indices, so
/// removing and re-inserting keeps every list's order (and so the saved file)
/// exactly as it was.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Nodes and wires put in at these indices (ascending).
    Insert { scope: ScopePath, nodes: Vec<(usize, Node)>, wires: Vec<(usize, Wire)> },
    /// The inverse of [`Edit::Insert`]: the same items, taken out.
    Remove { scope: ScopePath, nodes: Vec<(usize, Node)>, wires: Vec<(usize, Wire)> },
    /// `(node, from, to)`.
    Move { scope: ScopePath, moves: Vec<(NodeId, Pos, Pos)> },
    /// Any inspector field of a node.
    SetNode { scope: ScopePath, node: NodeId, before: NodeKind, after: NodeKind },
    /// A whole node: its name, colour, turned off, and its kind.
    PutNode { scope: ScopePath, before: Node, after: Node },
    /// The comment boxes of a graph.
    SetComments { scope: ScopePath, before: Vec<Comment>, after: Vec<Comment> },
    /// A wire's retry count.
    SetWire { scope: ScopePath, before: Wire, after: Wire },
    /// Name, summary, limits, messaging.
    SetFlow { before: FlowMeta, after: FlowMeta },
    /// A swarm definition added (`before: None`), removed (`after: None`) or changed.
    PutSwarm { id: SwarmId, before: Option<Swarm>, after: Option<Swarm> },
    /// The whole flow, as a template replaces it.
    Replace { before: Box<Flow>, after: Box<Flow> },
    /// Several edits as one (make swarm, ungroup, paste); undone in reverse.
    Batch(Vec<Edit>),
}

impl Edit {
    /// Add `nodes` and `wires` at the ends of the graph at `scope`.
    pub fn add(flow: &Flow, scope: &[NodeId], nodes: Vec<Node>, wires: Vec<Wire>) -> Edit {
        let (node_count, wire_count) = graph(flow, scope).map_or((0, 0), |graph| (graph.nodes.len(), graph.wires.len()));
        Edit::Insert {
            scope: scope.to_vec(),
            nodes: nodes.into_iter().enumerate().map(|(ix, node)| (node_count + ix, node)).collect(),
            wires: wires.into_iter().enumerate().map(|(ix, wire)| (wire_count + ix, wire)).collect(),
        }
    }

    /// Take out `nodes` with every wire touching them, and `wires`.
    pub fn remove(flow: &Flow, scope: &[NodeId], nodes: &BTreeSet<NodeId>, wires: &BTreeSet<WireId>) -> Option<Edit> {
        let graph = graph(flow, scope)?;
        let taken_nodes: Vec<(usize, Node)> =
            graph.nodes.iter().enumerate().filter(|(_, node)| nodes.contains(&node.id)).map(|(ix, node)| (ix, node.clone())).collect();
        let taken_wires: Vec<(usize, Wire)> = graph
            .wires
            .iter()
            .enumerate()
            .filter(|(_, wire)| wires.contains(&wire.id) || nodes.contains(&wire.from.node) || nodes.contains(&wire.to.node))
            .map(|(ix, wire)| (ix, wire.clone()))
            .collect();
        (!taken_nodes.is_empty() || !taken_wires.is_empty()).then(|| Edit::Remove {
            scope: scope.to_vec(),
            nodes: taken_nodes,
            wires: taken_wires,
        })
    }

    pub fn inverse(&self) -> Edit {
        match self {
            Edit::Insert { scope, nodes, wires } => Edit::Remove { scope: scope.clone(), nodes: nodes.clone(), wires: wires.clone() },
            Edit::Remove { scope, nodes, wires } => Edit::Insert { scope: scope.clone(), nodes: nodes.clone(), wires: wires.clone() },
            Edit::Move { scope, moves } => {
                Edit::Move { scope: scope.clone(), moves: moves.iter().map(|(id, from, to)| (id.clone(), *to, *from)).collect() }
            }
            Edit::SetNode { scope, node, before, after } => {
                Edit::SetNode { scope: scope.clone(), node: node.clone(), before: after.clone(), after: before.clone() }
            }
            Edit::SetWire { scope, before, after } => Edit::SetWire { scope: scope.clone(), before: after.clone(), after: before.clone() },
            Edit::PutNode { scope, before, after } => Edit::PutNode { scope: scope.clone(), before: after.clone(), after: before.clone() },
            Edit::SetComments { scope, before, after } => {
                Edit::SetComments { scope: scope.clone(), before: after.clone(), after: before.clone() }
            }
            Edit::SetFlow { before, after } => Edit::SetFlow { before: after.clone(), after: before.clone() },
            Edit::PutSwarm { id, before, after } => Edit::PutSwarm { id: id.clone(), before: after.clone(), after: before.clone() },
            Edit::Replace { before, after } => Edit::Replace { before: after.clone(), after: before.clone() },
            Edit::Batch(edits) => Edit::Batch(edits.iter().rev().map(Edit::inverse).collect()),
        }
    }

    /// Apply to `flow`. An edit whose scope or items are gone does nothing
    /// to them (it can't happen through the history, which only replays
    /// edits in order).
    pub fn apply(&self, flow: &mut Flow) {
        match self {
            Edit::Insert { scope, nodes, wires } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                for (ix, node) in nodes {
                    graph.nodes.insert((*ix).min(graph.nodes.len()), node.clone());
                }
                for (ix, wire) in wires {
                    graph.wires.insert((*ix).min(graph.wires.len()), wire.clone());
                }
            }
            Edit::Remove { scope, nodes, wires } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                for (ix, wire) in wires.iter().rev() {
                    if graph.wires.get(*ix).is_some_and(|at| at.id == wire.id) {
                        graph.wires.remove(*ix);
                    } else {
                        graph.wires.retain(|at| at.id != wire.id);
                    }
                }
                for (ix, node) in nodes.iter().rev() {
                    if graph.nodes.get(*ix).is_some_and(|at| at.id == node.id) {
                        graph.nodes.remove(*ix);
                    } else {
                        graph.nodes.retain(|at| at.id != node.id);
                    }
                }
            }
            Edit::Move { scope, moves } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                for (id, _, to) in moves {
                    if let Some(node) = graph.nodes.iter_mut().find(|node| &node.id == id) {
                        node.at = *to;
                    }
                }
            }
            Edit::SetNode { scope, node, after, .. } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                if let Some(node) = graph.nodes.iter_mut().find(|at| &at.id == node) {
                    node.kind = after.clone();
                }
            }
            Edit::SetWire { scope, after, .. } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                if let Some(wire) = graph.wires.iter_mut().find(|wire| wire.id == after.id) {
                    *wire = after.clone();
                }
            }
            Edit::PutNode { scope, after, .. } => {
                let Some(graph) = graph_mut(flow, scope) else { return };
                if let Some(node) = graph.nodes.iter_mut().find(|at| at.id == after.id) {
                    *node = after.clone();
                }
            }
            Edit::SetComments { scope, after, .. } => {
                if let Some(graph) = graph_mut(flow, scope) {
                    graph.comments.clone_from(after);
                }
            }
            Edit::SetFlow { after, .. } => after.put(flow),
            Edit::PutSwarm { id, after, .. } => match after {
                Some(swarm) => {
                    flow.swarms.insert(id.clone(), swarm.clone());
                }
                None => {
                    flow.swarms.remove(id);
                }
            },
            Edit::Replace { after, .. } => *flow = (**after).clone(),
            Edit::Batch(edits) => {
                for edit in edits {
                    edit.apply(flow);
                }
            }
        }
    }
}

/// Fresh node, wire and swarm ids: `n<k>`, `w<k>` above every one in use
/// anywhere in the flow, so an id is never reused within an editing session.
#[derive(Clone, Debug, Default)]
pub struct Ids {
    next_node: u32,
    next_wire: u32,
}

fn numeric_suffix(id: &str) -> Option<u32> {
    let digits = id.trim_start_matches(|c: char| !c.is_ascii_digit());
    (!digits.is_empty() && digits.len() < id.len()).then(|| digits.parse().ok()).flatten()
}

impl Ids {
    pub fn for_flow(flow: &Flow) -> Self {
        let mut ids = Ids::default();
        ids.see(flow);
        ids
    }

    /// Keep above everything in `flow` (after a paste or a template).
    pub fn see(&mut self, flow: &Flow) {
        let graphs = std::iter::once(&flow.graph).chain(flow.swarms.values().map(|swarm| &swarm.graph));
        for graph in graphs {
            for node in &graph.nodes {
                if let Some(n) = numeric_suffix(node.id.as_str()) {
                    self.next_node = self.next_node.max(n + 1);
                }
            }
            for wire in &graph.wires {
                if let Some(n) = numeric_suffix(wire.id.as_str()) {
                    self.next_wire = self.next_wire.max(n + 1);
                }
            }
        }
        self.next_node = self.next_node.max(1);
        self.next_wire = self.next_wire.max(1);
    }

    pub fn node(&mut self) -> NodeId {
        let id = NodeId::new(format!("n{}", self.next_node));
        self.next_node += 1;
        id
    }

    pub fn wire(&mut self) -> WireId {
        let id = WireId::new(format!("w{}", self.next_wire));
        self.next_wire += 1;
        id
    }
}

/// A swarm id not in use: the name's slug (`research-swarm`), numbered on a clash.
pub fn swarm_id(flow: &Flow, name: &str) -> SwarmId {
    let slug: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if slug.is_empty() { "swarm".to_owned() } else { slug };
    let mut candidate = base.clone();
    let mut n = 2;
    while flow.swarms.contains_key(&SwarmId::new(candidate.clone())) {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    SwarmId::new(candidate)
}

/// A node's display name in messages: an agent's role, a tool's title, the
/// kind's name otherwise.
pub fn node_name(flow: &Flow, node: &Node) -> String {
    super::geometry::node_title(&flow.swarms, node)
}

/// Name `node` as the right panel's Name does. An agent's name is its role,
/// the name other agents address it by (and a run calls it), so it goes
/// there; any other node's is the label its card shows.
pub fn set_name(node: &mut Node, text: String) {
    match &mut node.kind {
        NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
            agent.role = text;
            node.name.clear();
        }
        _ => node.name = text,
    }
}

/// A new node's `kind` with its agent (if it is one) named apart from every
/// agent in `flow`: the second Agent dropped is "Agent 2".
pub fn with_free_role(flow: &Flow, mut kind: NodeKind) -> NodeKind {
    if let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = &mut kind
        && !agent.role.trim().is_empty()
    {
        agent.role = free_role(flow, agent.role.trim());
    }
    kind
}

/// `base` ("Lead"), numbered ("Lead 2") when an agent anywhere in the flow
/// is already called that: agents address each other by name.
pub fn free_role(flow: &Flow, base: &str) -> String {
    let taken: BTreeSet<String> = std::iter::once(&flow.graph)
        .chain(flow.swarms.values().map(|swarm| &swarm.graph))
        .flat_map(|graph| &graph.nodes)
        .filter_map(|node| node.kind.agent())
        .map(|agent| agent.role.trim().to_lowercase())
        .collect();
    let mut role = base.to_owned();
    let mut n = 2;
    while taken.contains(&role.to_lowercase()) {
        role = format!("{base} {n}");
        n += 1;
    }
    role
}

// Swarms.

/// Inner layout of a made swarm: the selection's left edge sits this far
/// right of the Swarm input, and the output this far right of the
/// rightmost node (as the fixtures lay them out).
const INNER_LEFT: f32 = 216.;
const OUTPUT_GAP: f32 = 240.;
/// A made team's new Lead (as 141904 lays it out): right of the input, its
/// pins level with the input's; the members in a row below it; the output
/// this far right of the rightmost card.
const LEAD_LEFT: f32 = 256.;
const LEAD_PIN_Y: f32 = 24.;
const MEMBERS_LEFT: f32 = 68.;
const MEMBERS_BELOW: f32 = 168.;
const LEAD_OUTPUT_GAP: f32 = 122.;

/// Why a selection can't become a swarm, as the editor says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwarmRefusal(pub String);

/// Make a swarm of `selection` (nodes of the graph at `scope`) as one edit:
/// a [`Swarm`] holding them with a Swarm input wired to their entry and a
/// Swarm output per results wire leaving them, and a Swarm node at their
/// centre wired as they were. `size` gives a node's card size (for centring).
///
/// With `new_lead` (Ctrl+G, the menu) a new Lead takes the team's work and
/// asks each selected agent; its `then` and its answer are the team's.
/// Without it (a new team, already a Lead alone) the selection's own entry
/// takes the work.
pub fn make_swarm(
    flow: &Flow,
    scope: &[NodeId],
    selection: &BTreeSet<NodeId>,
    new_lead: bool,
    ids: &mut Ids,
    size: impl Fn(&Flow, &Node) -> [f32; 2],
) -> Result<(Edit, NodeId), SwarmRefusal> {
    let refuse = |message: String| Err(SwarmRefusal(message));
    let Some(outer) = graph(flow, scope) else { return refuse("This level of the flow is gone.".into()) };
    let picked: Vec<&Node> = outer.nodes.iter().filter(|node| selection.contains(&node.id)).collect();
    if picked.is_empty() {
        return refuse("Select the nodes to put in a team first.".into());
    }
    if let Some(node) = picked.iter().find(|node| node.kind.is_trigger()) {
        return refuse(format!("‘{}’ starts the flow; triggers stay outside a team.", node_name(flow, node)));
    }
    if let Some(node) = picked.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput | NodeKind::SwarmOutput { .. })) {
        return refuse(format!("‘{}’ belongs to this team; leave it out.", node_name(flow, node)));
    }
    let inside = |id: &NodeId| selection.contains(id);
    let name_of = |id: &NodeId| outer.node(id).map_or_else(|| id.to_string(), |node| node_name(flow, node));

    let incoming: Vec<&Wire> = outer.wires.iter().filter(|wire| !inside(&wire.from.node) && inside(&wire.to.node)).collect();
    let outgoing: Vec<&Wire> = outer.wires.iter().filter(|wire| inside(&wire.from.node) && !inside(&wire.to.node)).collect();

    // The nodes that get work from outside: the swarm's entry without a
    // Lead, so there may be only one; a new Lead takes it from all of them.
    let mut entries: Vec<&NodeId> = Vec::new();
    for wire in &incoming {
        match wire.kind {
            WireKind::RunsNext | WireKind::HandsWorkTo => {
                if !entries.contains(&&wire.to.node) {
                    entries.push(&wire.to.node);
                }
            }
            WireKind::Results => {
                return refuse(format!(
                    "‘{}’ takes results from outside; a team takes only work. Leave it out or wire it inside.",
                    name_of(&wire.to.node)
                ));
            }
            WireKind::CanTalk => {}
        }
    }
    if !new_lead && entries.len() > 1 {
        return refuse(format!(
            "A team needs one way in: ‘{}’ and ‘{}’ both get work from outside.",
            name_of(entries[0]),
            name_of(entries[1])
        ));
    }
    // The node the team is named after, and without a Lead its entry: the
    // first that gets work from outside, else the first agent nothing
    // inside hands work to.
    let first = match entries.first() {
        Some(entry) => Some((*entry).clone()),
        None => picked
            .iter()
            .find(|node| {
                node.kind.agent().is_some()
                    && !outer
                        .wires
                        .iter()
                        .any(|wire| wire.to.node == node.id && inside(&wire.from.node) && wire.kind == WireKind::HandsWorkTo)
            })
            .map(|node| node.id.clone()),
    };
    let lead = new_lead.then(|| ids.node());
    let entry = match (&lead, &first) {
        (Some(lead), _) => lead.clone(),
        (None, Some(first)) => first.clone(),
        (None, None) => return refuse("A team needs an agent to start it.".into()),
    };
    for wire in incoming.iter().chain(&outgoing) {
        if wire.kind == WireKind::CanTalk {
            let end = if inside(&wire.from.node) { &wire.from.node } else { &wire.to.node };
            if *end != entry {
                return refuse(format!(
                    "Only the team's lead talks outside it: ‘{}’ has a can-talk wire leaving the selection.",
                    name_of(end)
                ));
            }
        }
    }
    // A retry goes back into one agent; a team can't be one's target. Taking
    // the wire's source in keeps the loop inside.
    if let Some(wire) = incoming.iter().find(|wire| wire.retry.is_some()) {
        return refuse(format!(
            "‘{}’ goes back to ‘{}’ to try again; put ‘{}’ in the team too, or leave ‘{}’ out.",
            name_of(&wire.from.node),
            name_of(&wire.to.node),
            name_of(&wire.from.node),
            name_of(&wire.to.node)
        ));
    }
    if let Some(wire) = outgoing.iter().find(|wire| wire.kind == WireKind::HandsWorkTo) {
        return refuse(format!(
            "‘{}’ hands work to ‘{}’ outside the selection; put both in the team or neither.",
            name_of(&wire.from.node),
            name_of(&wire.to.node)
        ));
    }

    // Results leaving the selection: one output per outside input they
    // feed, named after the first source port ("result"; editable). A Lead
    // answers under the first one's name ("answer" when none leaves).
    let mut outputs: Vec<(String, PortRef)> = Vec::new();
    let mut output_of: HashMap<PortRef, String> = HashMap::new();
    let mut output_wires: Vec<(PortRef, String)> = Vec::new();
    for leaving in outgoing.iter().filter(|wire| wire.kind == WireKind::Results) {
        let name = match output_of.get(&leaving.to) {
            Some(name) => name.clone(),
            None => {
                let base = leaving.from.port.as_str().to_owned();
                let mut name = base.clone();
                let mut n = 2;
                while outputs.iter().any(|(taken, _)| *taken == name) {
                    name = format!("{base}{n}");
                    n += 1;
                }
                outputs.push((name.clone(), leaving.to.clone()));
                output_of.insert(leaving.to.clone(), name.clone());
                name
            }
        };
        output_wires.push((leaving.from.clone(), name));
    }
    let answer = lead.as_ref().map(|lead| {
        // The first result leaving the selection, by the name its agent returns it under ("explanation").
        let said = outgoing
            .iter()
            .find(|wire| wire.kind == WireKind::Results)
            .and_then(|wire| outer.node(&wire.from.node))
            .and_then(|node| node.kind.agent())
            .and_then(|agent| agent.returns.as_ref())
            .map(|returns| returns.name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let old = outputs.first().map(|(name, _)| name.clone());
        let name = match (&old, said) {
            (Some(old), Some(said)) if !outputs.iter().any(|(name, _)| *name == said) => {
                outputs[0].0.clone_from(&said);
                for fed in output_of.values_mut().filter(|fed| **fed == *old) {
                    fed.clone_from(&said);
                }
                said
            }
            (Some(old), _) => old.clone(),
            (None, _) => "answer".to_owned(),
        };
        output_wires.retain(|(_, fed)| Some(fed) != old.as_ref() && *fed != name);
        output_wires.insert(0, (PortRef { node: lead.clone(), port: PortId::new("result") }, name.clone()));
        if outputs.is_empty() {
            outputs.push((name.clone(), PortRef { node: lead.clone(), port: PortId::new("result") }));
        }
        name
    });
    let lead_node = lead.as_ref().zip(answer.as_ref()).map(|(lead, answer)| Node {
        name: String::new(),
        color: None,
        off: false,
        id: lead.clone(),
        at: [0., 0.],
        kind: NodeKind::TeamLead(dove_flow::model::AgentNode {
            role: free_role(flow, "Lead"),
            purpose: "Splits the job, asks members, writes the answer".to_owned(),
            returns: Some(dove_flow::model::Returns { ty: dove_flow::model::PinType::Text, name: answer.clone() }),
            ..Default::default()
        }),
    });

    // The inner graph: the picked nodes moved so the input fits on their
    // left, or below a Lead.
    let min_x = picked.iter().map(|node| node.at[0]).fold(f32::INFINITY, f32::min);
    let min_y = picked.iter().map(|node| node.at[1]).fold(f32::INFINITY, f32::min);
    let lead_size = lead_node.as_ref().map(|node| size(flow, node));
    let offset = lead_size.map_or([INNER_LEFT, 0.], |[_, h]| [MEMBERS_LEFT, h + MEMBERS_BELOW]);
    let shift = |at: Pos| [at[0] - min_x + offset[0], at[1] - min_y + offset[1]];
    let mut inner_nodes: Vec<Node> = picked.iter().map(|node| Node { at: shift(node.at), ..(*node).clone() }).collect();
    let mut inner_wires: Vec<Wire> = outer.wires.iter().filter(|wire| inside(&wire.from.node) && inside(&wire.to.node)).cloned().collect();
    let wire = |kind: WireKind, from: (&NodeId, &str), to: (&NodeId, &str), ids: &mut Ids| Wire {
        after_limit: Default::default(),
        ask: None,
        via: Vec::new(),
        id: ids.wire(),
        kind,
        from: PortRef { node: from.0.clone(), port: PortId::new(from.1) },
        to: PortRef { node: to.0.clone(), port: PortId::new(to.1) },
        retry: None,
    };
    if let Some(mut node) = lead_node {
        // As the design lays a team out: the Lead right of the input, the
        // members it asks in a row below it.
        node.at = [LEAD_LEFT, 0.];
        // The members side by side in the order they stood, each as wide as
        // a card in a team (wider than outside, so keeping their old
        // places would overlap them).
        let mut order: Vec<usize> = (0..inner_nodes.len()).collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (inner_nodes[a].at, inner_nodes[b].at);
            a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1]))
        });
        let mut x = MEMBERS_LEFT;
        for ix in order {
            inner_nodes[ix].at = [x, offset[1]];
            x += size(flow, &inner_nodes[ix])[0] + super::geometry::MEMBER_GAP;
        }
        // A member the flow runs inside the team (after another, or from a
        // Parallel lane) can't also be asked: it keeps its place.
        let run_inside = |member: &NodeId| {
            inner_wires.iter().any(|wire| {
                wire.to.node == *member
                    && match wire.kind {
                        WireKind::RunsNext => wire.to.port.as_str() == "start" && wire.retry.is_none(),
                        WireKind::HandsWorkTo => wire.from.port.as_str() != "hands",
                        _ => false,
                    }
            })
        };
        let asked: Vec<NodeId> = picked
            .iter()
            .filter(|member| member.kind.agent().is_some() && !run_inside(&member.id))
            .map(|member| member.id.clone())
            .collect();
        for member in &asked {
            inner_wires
                .push(Wire { ask: Some(Default::default()), ..wire(WireKind::HandsWorkTo, (&node.id, "hands"), (member, "task"), ids) });
        }
        inner_nodes.insert(0, node);
    }
    // The input and output sit level with the entry's top pin.
    let (entry_y, output_x) = match lead_size {
        Some(_) => {
            let right = inner_nodes.iter().map(|node| node.at[0] + size(flow, node)[0]).fold(LEAD_LEFT, f32::max);
            (LEAD_PIN_Y, right + LEAD_OUTPUT_GAP)
        }
        None => {
            let max_x = inner_nodes.iter().map(|node| node.at[0]).fold(INNER_LEFT, f32::max);
            (inner_nodes.iter().find(|node| node.id == entry).map_or(0., |node| node.at[1]), max_x + OUTPUT_GAP)
        }
    };

    let input = ids.node();
    let output = ids.node();
    let starts_by_exec = incoming.iter().any(|wire| wire.kind == WireKind::RunsNext);
    if starts_by_exec || lead.is_some() {
        inner_wires.push(wire(WireKind::RunsNext, (&input, "then"), (&entry, "start"), ids));
    }
    let entry_takes_work = lead.is_some()
        || outer.node(&entry).is_some_and(|node| dove_flow::ports::find(&node.kind, &flow.swarms, &PortId::new("task")).is_some());
    if entry_takes_work {
        inner_wires.push(wire(WireKind::HandsWorkTo, (&input, "task"), (&entry, "task"), ids));
    }
    for (from, name) in &output_wires {
        inner_wires.push(wire(WireKind::Results, (&from.node, from.port.as_str()), (&output, name), ids));
    }
    // Done: a Lead's `then`; else the runs-next wires leaving the
    // selection, else the entry agent's `then`.
    let mut done_from: Vec<PortRef> = Vec::new();
    if let Some(lead) = &lead {
        done_from.push(PortRef { node: lead.clone(), port: PortId::new("then") });
    } else {
        for exit in outgoing.iter().filter(|wire| wire.kind == WireKind::RunsNext) {
            if !done_from.contains(&exit.from) {
                done_from.push(exit.from.clone());
            }
        }
        if done_from.is_empty() && picked.iter().any(|node| node.id == entry && node.kind.agent().is_some()) {
            done_from.push(PortRef { node: entry.clone(), port: PortId::new("then") });
        }
    }
    for from in &done_from {
        inner_wires.push(wire(WireKind::RunsNext, (&from.node, from.port.as_str()), (&output, "done"), ids));
    }
    inner_nodes
        .insert(0, Node { name: String::new(), color: None, off: false, id: input.clone(), at: [0., entry_y], kind: NodeKind::SwarmInput });
    inner_nodes.push(Node {
        name: String::new(),
        color: None,
        off: false,
        id: output.clone(),
        at: [output_x, entry_y],
        kind: NodeKind::SwarmOutput { outputs: outputs.iter().map(|(name, _)| name.clone()).collect() },
    });

    let entry_name =
        first.as_ref().and_then(|first| picked.iter().find(|node| node.id == *first)).map(|node| node_name(flow, node)).unwrap_or_default();
    let swarm_name = if entry_name.is_empty() { "Team".to_owned() } else { format!("{entry_name} team") };
    let swarm = swarm_id(flow, &swarm_name);
    let def = Swarm { name: swarm_name, graph: Graph { comments: Vec::new(), nodes: inner_nodes, wires: inner_wires }, ..Swarm::default() };

    // The Swarm node at the selection's centre, wired as the selection was.
    let node_id = ids.node();
    let (max_right, max_bottom) = picked.iter().fold((f32::NEG_INFINITY, f32::NEG_INFINITY), |(right, bottom), node| {
        let [w, h] = size(flow, node);
        (right.max(node.at[0] + w), bottom.max(node.at[1] + h))
    });
    let center = [(min_x + max_right) / 2., (min_y + max_bottom) / 2.];
    let mut swarm_node = Node {
        name: String::new(),
        color: None,
        off: false,
        id: node_id.clone(),
        at: [0., 0.],
        kind: NodeKind::Swarm { swarm: swarm.clone() },
    };
    let mut flow_with_def = flow.clone();
    flow_with_def.swarms.insert(swarm.clone(), def.clone());
    let [w, h] = size(&flow_with_def, &swarm_node);
    swarm_node.at = [(center[0] - w / 2.).round(), (center[1] - h / 2.).round()];

    let mut rewired: Vec<Wire> = Vec::new();
    for wire_in in &incoming {
        let port = match wire_in.kind {
            WireKind::RunsNext => "start",
            WireKind::HandsWorkTo => "task",
            WireKind::CanTalk => "talk",
            WireKind::Results => continue,
        };
        let rewire = Wire { to: PortRef { node: node_id.clone(), port: PortId::new(port) }, ..(*wire_in).clone() };
        // Several entries fed from one port became the Lead's: one wire.
        if !rewired.iter().any(|done| done.from == rewire.from && done.to == rewire.to) {
            rewired.push(rewire);
        }
    }
    for wire_out in &outgoing {
        let from = match wire_out.kind {
            WireKind::Results => output_of.get(&wire_out.to).cloned().unwrap_or_default(),
            WireKind::RunsNext => "then".to_owned(),
            WireKind::CanTalk => "talk".to_owned(),
            WireKind::HandsWorkTo => continue,
        };
        let rewire = Wire { from: PortRef { node: node_id.clone(), port: PortId::new(from) }, ..(*wire_out).clone() };
        // Several sources into one outside input became one output: one wire.
        if !rewired.iter().any(|done| done.from == rewire.from && done.to == rewire.to) {
            rewired.push(rewire);
        }
    }

    let removed = Edit::remove(flow, scope, selection, &BTreeSet::new()).unwrap_or(Edit::Batch(Vec::new()));
    let mut after_remove = flow.clone();
    removed.apply(&mut after_remove);
    let put = Edit::PutSwarm { id: swarm, before: None, after: Some(def) };
    put.apply(&mut after_remove);
    let added = Edit::add(&after_remove, scope, vec![swarm_node], rewired);
    let mut edits = vec![removed, put, added];
    // A Lead asking the members is one level deeper: raise the flow's
    // nesting limit as far as that needs, so the team runs.
    if lead.is_some() {
        let deep = |flow: &Flow| dove_flow::validate(flow).iter().any(|problem| problem.code == "F12");
        edits[2].apply(&mut after_remove);
        if deep(&after_remove) && !deep(flow) {
            let before = FlowMeta::of(&after_remove);
            let mut raised = before.clone();
            for _ in 0..3 {
                raised.limits.max_depth = raised.limits.max_depth.saturating_add(1);
                raised.put(&mut after_remove);
                if !deep(&after_remove) {
                    break;
                }
            }
            edits.push(Edit::SetFlow { before, after: raised });
        }
    }
    Ok((Edit::Batch(edits), node_id))
}

/// Put a Swarm node's inner nodes back in its place, wired as the swarm's
/// ports were; the inverse of [`make_swarm`] as one edit. The swarm's
/// definition goes too unless another Swarm node places it.
pub fn ungroup(
    flow: &Flow,
    scope: &[NodeId],
    swarm_node: &NodeId,
    ids: &mut Ids,
    size: impl Fn(&Flow, &Node) -> [f32; 2],
) -> Option<(Edit, BTreeSet<NodeId>)> {
    let outer = graph(flow, scope)?;
    let node = outer.node(swarm_node)?;
    let NodeKind::Swarm { swarm } = &node.kind else { return None };
    let def = flow.swarms.get(swarm)?;
    let input = def.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput)).map(|node| node.id.clone());
    let output = def.graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmOutput { .. })).map(|node| node.id.clone());
    let is_io = |id: &NodeId| Some(id) == input.as_ref() || Some(id) == output.as_ref();

    // Inner ids that clash with the outer graph get fresh ones.
    let taken: BTreeSet<&NodeId> = outer.nodes.iter().map(|node| &node.id).collect();
    let taken_wires: BTreeSet<&WireId> = outer.wires.iter().map(|wire| &wire.id).collect();
    let mut rename: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    for inner in def.graph.nodes.iter().filter(|inner| !is_io(&inner.id)) {
        let id = if taken.contains(&inner.id) || inner.id == *swarm_node { ids.node() } else { inner.id.clone() };
        rename.insert(inner.id.clone(), id);
    }
    let renamed = |id: &NodeId| rename.get(id).cloned().unwrap_or_else(|| id.clone());

    // Placed so their box's centre is the swarm card's centre.
    let inner_nodes: Vec<&Node> = def.graph.nodes.iter().filter(|inner| !is_io(&inner.id)).collect();
    let min_x = inner_nodes.iter().map(|node| node.at[0]).fold(f32::INFINITY, f32::min);
    let min_y = inner_nodes.iter().map(|node| node.at[1]).fold(f32::INFINITY, f32::min);
    let (right, bottom) = inner_nodes.iter().fold((f32::NEG_INFINITY, f32::NEG_INFINITY), |(right, bottom), inner| {
        let [w, h] = size(flow, inner);
        (right.max(inner.at[0] + w), bottom.max(inner.at[1] + h))
    });
    let [w, h] = size(flow, node);
    let center = [node.at[0] + w / 2., node.at[1] + h / 2.];
    let offset = [center[0] - (min_x + right) / 2., center[1] - (min_y + bottom) / 2.];
    let nodes: Vec<Node> = inner_nodes
        .iter()
        .map(|inner| Node {
            id: renamed(&inner.id),
            at: [(inner.at[0] + offset[0]).round(), (inner.at[1] + offset[1]).round()],
            ..(*inner).clone()
        })
        .collect();

    let mut used_wire_ids: BTreeSet<WireId> = taken_wires.iter().map(|id| (*id).clone()).collect();
    let mut fresh_wire = |wire: &Wire, ids: &mut Ids| {
        let id = if used_wire_ids.contains(&wire.id) { ids.wire() } else { wire.id.clone() };
        used_wire_ids.insert(id.clone());
        id
    };
    let mut wires: Vec<Wire> = Vec::new();
    for inner in def.graph.wires.iter().filter(|wire| !is_io(&wire.from.node) && !is_io(&wire.to.node)) {
        let id = fresh_wire(inner, ids);
        wires.push(Wire {
            via: inner.via.iter().map(|at| [(at[0] + offset[0]).round(), (at[1] + offset[1]).round()]).collect(),
            id,
            from: PortRef { node: renamed(&inner.from.node), port: inner.from.port.clone() },
            to: PortRef { node: renamed(&inner.to.node), port: inner.to.port.clone() },
            ..inner.clone()
        });
    }
    // The input's targets, by its port; the output's sources, by its port.
    let targets = |port: &str| -> Vec<PortRef> {
        def.graph
            .wires
            .iter()
            .filter(|wire| Some(&wire.from.node) == input.as_ref() && wire.from.port.as_str() == port)
            .map(|wire| PortRef { node: renamed(&wire.to.node), port: wire.to.port.clone() })
            .collect()
    };
    let sources = |port: &str| -> Vec<PortRef> {
        def.graph
            .wires
            .iter()
            .filter(|wire| Some(&wire.to.node) == output.as_ref() && wire.to.port.as_str() == port)
            .map(|wire| PortRef { node: renamed(&wire.from.node), port: wire.from.port.clone() })
            .collect()
    };
    // The inner entry: the input's task target, standing for the swarm's talk port.
    let entry = targets("task").into_iter().next().or_else(|| targets("then").into_iter().next());
    for outer_wire in outer.wires.iter().filter(|wire| wire.from.node == *swarm_node || wire.to.node == *swarm_node) {
        let ends: Vec<(PortRef, PortRef)> = if outer_wire.to.node == *swarm_node {
            let inner_ends = match outer_wire.to.port.as_str() {
                "start" => targets("then"),
                "task" => targets("task"),
                "talk" => entry.iter().map(|entry| PortRef { node: entry.node.clone(), port: PortId::new("talk") }).collect(),
                _ => Vec::new(),
            };
            inner_ends.into_iter().map(|to| (outer_wire.from.clone(), to)).collect()
        } else {
            let inner_ends = match outer_wire.from.port.as_str() {
                "then" => sources("done"),
                "talk" => entry.iter().map(|entry| PortRef { node: entry.node.clone(), port: PortId::new("talk") }).collect(),
                name => sources(name),
            };
            inner_ends.into_iter().map(|from| (from, outer_wire.to.clone())).collect()
        };
        for (ix, (from, to)) in ends.into_iter().enumerate() {
            let id = if ix == 0 { outer_wire.id.clone() } else { fresh_wire(outer_wire, ids) };
            wires.push(Wire { via: Vec::new(), id, from, to, ..outer_wire.clone() });
        }
    }

    let removed = Edit::remove(flow, scope, &BTreeSet::from([swarm_node.clone()]), &BTreeSet::new())?;
    let mut after = flow.clone();
    removed.apply(&mut after);
    let still_placed =
        |graph: &Graph| graph.nodes.iter().any(|node| matches!(&node.kind, NodeKind::Swarm { swarm: placed } if placed == swarm));
    let mut edits = vec![removed];
    if !still_placed(&after.graph) && !after.swarms.values().any(|other| still_placed(&other.graph)) {
        let put = Edit::PutSwarm { id: swarm.clone(), before: Some(def.clone()), after: None };
        put.apply(&mut after);
        edits.push(put);
    }
    let selection: BTreeSet<NodeId> = nodes.iter().map(|node| node.id.clone()).collect();
    edits.push(Edit::add(&after, scope, nodes, wires));
    Some((Edit::Batch(edits), selection))
}

// Copy and paste.

/// Copied nodes, as the clipboard holds them (Ctrl+C / Ctrl+V, across flows):
/// the nodes, the wires between them and the swarms they place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fragment {
    pub format: String,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub wires: Vec<Wire>,
    #[serde(default)]
    pub swarms: BTreeMap<SwarmId, Swarm>,
}

pub const FRAGMENT_FORMAT: &str = "dove-flow-fragment";

impl Fragment {
    /// The selected nodes of the graph at `scope`, the wires between them
    /// and the swarms they place (and those swarms place).
    pub fn copy(flow: &Flow, scope: &[NodeId], selection: &BTreeSet<NodeId>) -> Option<Fragment> {
        let graph = graph(flow, scope)?;
        let nodes: Vec<Node> = graph.nodes.iter().filter(|node| selection.contains(&node.id)).cloned().collect();
        if nodes.is_empty() {
            return None;
        }
        let wires =
            graph.wires.iter().filter(|wire| selection.contains(&wire.from.node) && selection.contains(&wire.to.node)).cloned().collect();
        let mut swarms = BTreeMap::new();
        let mut pending: Vec<SwarmId> = nodes
            .iter()
            .filter_map(|node| match &node.kind {
                NodeKind::Swarm { swarm } => Some(swarm.clone()),
                _ => None,
            })
            .collect();
        while let Some(id) = pending.pop() {
            if swarms.contains_key(&id) {
                continue;
            }
            let Some(swarm) = flow.swarms.get(&id) else { continue };
            pending.extend(swarm.graph.nodes.iter().filter_map(|node| match &node.kind {
                NodeKind::Swarm { swarm } => Some(swarm.clone()),
                _ => None,
            }));
            swarms.insert(id, swarm.clone());
        }
        Some(Fragment { format: FRAGMENT_FORMAT.to_owned(), nodes, wires, swarms })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Option<Fragment> {
        let fragment: Fragment = serde_json::from_str(text.trim()).ok()?;
        (fragment.format == FRAGMENT_FORMAT && !fragment.nodes.is_empty()).then_some(fragment)
    }

    /// The edit that pastes this fragment into the graph at `scope`, its
    /// top-left at `at` (world units), with fresh ids; and the new node ids.
    /// Swarms are copied (copy on insert), so editing one never changes another.
    pub fn paste(&self, flow: &Flow, scope: &[NodeId], at: Pos, ids: &mut Ids) -> (Edit, BTreeSet<NodeId>) {
        let mut edits = Vec::new();
        let mut scratch = flow.clone();
        let mut swarm_rename: BTreeMap<SwarmId, SwarmId> = BTreeMap::new();
        for (id, swarm) in &self.swarms {
            let fresh = swarm_id(&scratch, if swarm.name.is_empty() { id.as_str() } else { &swarm.name });
            scratch.swarms.insert(fresh.clone(), swarm.clone());
            swarm_rename.insert(id.clone(), fresh);
        }
        let re_swarm = |kind: &NodeKind| match kind {
            NodeKind::Swarm { swarm } => NodeKind::Swarm { swarm: swarm_rename.get(swarm).cloned().unwrap_or_else(|| swarm.clone()) },
            other => other.clone(),
        };
        for (old, fresh) in &swarm_rename {
            let mut swarm = self.swarms[old].clone();
            for node in &mut swarm.graph.nodes {
                node.kind = re_swarm(&node.kind);
            }
            edits.push(Edit::PutSwarm { id: fresh.clone(), before: None, after: Some(swarm) });
        }
        let min_x = self.nodes.iter().map(|node| node.at[0]).fold(f32::INFINITY, f32::min);
        let min_y = self.nodes.iter().map(|node| node.at[1]).fold(f32::INFINITY, f32::min);
        let mut rename: BTreeMap<NodeId, NodeId> = BTreeMap::new();
        let nodes: Vec<Node> = self
            .nodes
            .iter()
            .map(|node| {
                let id = ids.node();
                rename.insert(node.id.clone(), id.clone());
                Node { id, at: [node.at[0] - min_x + at[0], node.at[1] - min_y + at[1]], kind: re_swarm(&node.kind), ..node.clone() }
            })
            .collect();
        let wires: Vec<Wire> = self
            .wires
            .iter()
            .filter_map(|wire| {
                Some(Wire {
                    via: wire.via.iter().map(|via| [via[0] - min_x + at[0], via[1] - min_y + at[1]]).collect(),
                    id: ids.wire(),
                    from: PortRef { node: rename.get(&wire.from.node)?.clone(), port: wire.from.port.clone() },
                    to: PortRef { node: rename.get(&wire.to.node)?.clone(), port: wire.to.port.clone() },
                    ..wire.clone()
                })
            })
            .collect();
        let selection = nodes.iter().map(|node| node.id.clone()).collect();
        for edit in &edits {
            edit.apply(&mut scratch);
        }
        edits.push(Edit::add(&scratch, scope, nodes, wires));
        (Edit::Batch(edits), selection)
    }
}

#[cfg(test)]
mod tests;

// Auto-layout (Tidy).

/// Minimum horizontal and vertical gaps between tidied cards, snapped to the
/// 40px canvas grid so cards with tall bodies, helper bars, or error banners
/// never overlap.
const TIDY_GRID: f32 = dove_flow::layout::GRID;
const TIDY_H_GAP: f32 = 100.;
const TIDY_V_GAP: f32 = 64.;

fn snap_up(v: f32) -> f32 {
    (v / TIDY_GRID).ceil() * TIDY_GRID
}

fn snap_nearest(v: f32) -> f32 {
    (v / TIDY_GRID).round() * TIDY_GRID
}

/// Lay out the graph at `scope` with deterministic topological ordering (or
/// canonical Lead-over-Members layout inside a team) and height/width-aware
/// spacing from `size_of`, returning one invertible [`Edit`] (node moves +
/// cleared wire `via` waypoints), or `None` when nothing changes.
pub fn tidy(flow: &Flow, scope: &[NodeId], size_of: impl Fn(&Flow, &Node) -> [f32; 2]) -> Option<Edit> {
    let before = graph(flow, scope)?;
    if before.nodes.is_empty() {
        return None;
    }
    // Measure card sizes against `before` (before layout mutates `node.at`,
    // which `geometry::card_size` uses to locate each node in `flow`).
    let sizes: Vec<[f32; 2]> = before.nodes.iter().map(|node| size_of(flow, node)).collect();
    let mut laid = before.clone();
    let is_lead_swarm = !scope.is_empty() && has_lead_members(&laid);
    if is_lead_swarm {
        dove_flow::layout::layout_swarm_graph(&mut laid);
        space_rows_by_size(&mut laid, &sizes);
    } else {
        dove_flow::layout::layout_graph(&mut laid);
        space_columns_by_size(&mut laid, &sizes);
    }

    let moves: Vec<(NodeId, Pos, Pos)> = before
        .nodes
        .iter()
        .zip(&laid.nodes)
        .filter(|(old, new)| (old.at[0] - new.at[0]).abs() > 0.5 || (old.at[1] - new.at[1]).abs() > 0.5)
        .map(|(old, new)| (old.id.clone(), old.at, new.at))
        .collect();
    let mut edits: Vec<Edit> = Vec::new();
    if !moves.is_empty() {
        edits.push(Edit::Move { scope: scope.to_vec(), moves });
    }
    for wire in &before.wires {
        if !wire.via.is_empty() {
            let mut cleared = wire.clone();
            cleared.via.clear();
            edits.push(Edit::SetWire { scope: scope.to_vec(), before: wire.clone(), after: cleared });
        }
    }
    match edits.len() {
        0 => None,
        1 => edits.pop(),
        _ => Some(Edit::Batch(edits)),
    }
}

fn has_lead_members(graph: &Graph) -> bool {
    let Some(lead) = graph.nodes.iter().find(|n| matches!(n.kind, NodeKind::TeamLead(_))) else {
        return false;
    };
    graph.wires.iter().any(|w| w.kind == WireKind::HandsWorkTo && w.from.node == lead.id && w.from.port.as_str() == "hands")
}

/// Adjust layered DAG columns from `dove_flow::layout::layout_graph` using
/// actual card dimensions so tall or wide cards never collide.
fn space_columns_by_size(graph: &mut Graph, sizes: &[[f32; 2]]) {
    let mut cols: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        let key = (node.at[0] / TIDY_GRID).round() as i32;
        cols.entry(key).or_default().push(idx);
    }
    for indices in cols.values_mut() {
        indices.sort_by(|&a, &b| graph.nodes[a].at[1].total_cmp(&graph.nodes[b].at[1]).then(a.cmp(&b)));
    }
    // Compute each column's stacked height so shorter columns center cleanly.
    let col_heights: Vec<f32> = cols
        .values()
        .map(|indices| {
            let mut h = 0.0f32;
            for (pos, &idx) in indices.iter().enumerate() {
                if pos > 0 {
                    h = snap_up(h + TIDY_V_GAP);
                }
                h += sizes[idx][1];
            }
            h
        })
        .collect();
    let max_col_h = col_heights.iter().copied().fold(0.0f32, f32::max);

    let mut cur_x = dove_flow::layout::ORIGIN_X;
    for (indices, col_h) in cols.values().zip(col_heights) {
        let max_w = indices.iter().map(|&idx| sizes[idx][0]).fold(0.0f32, f32::max);
        let mut cur_y = snap_nearest(dove_flow::layout::ORIGIN_Y + (max_col_h - col_h) * 0.5).max(dove_flow::layout::ORIGIN_Y);
        for &idx in indices {
            graph.nodes[idx].at = [cur_x, cur_y];
            cur_y = snap_up(cur_y + sizes[idx][1] + TIDY_V_GAP);
        }
        cur_x = snap_up(cur_x + max_w + TIDY_H_GAP);
    }
}

/// Adjust row-oriented TeamLead-over-Members layout using actual card sizes.
fn space_rows_by_size(graph: &mut Graph, sizes: &[[f32; 2]]) {
    let mut rows: BTreeMap<i32, Vec<usize>> = BTreeMap::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        let key = (node.at[1] / TIDY_GRID).round() as i32;
        rows.entry(key).or_default().push(idx);
    }
    for indices in rows.values_mut() {
        indices.sort_by(|&a, &b| graph.nodes[a].at[0].total_cmp(&graph.nodes[b].at[0]).then(a.cmp(&b)));
    }
    // Preserve horizontal column slots across rows while preventing overlap.
    let mut col_max_w: BTreeMap<i32, f32> = BTreeMap::new();
    for (idx, node) in graph.nodes.iter().enumerate() {
        let col = (node.at[0] / TIDY_GRID).round() as i32;
        col_max_w.entry(col).and_modify(|w| *w = w.max(sizes[idx][0])).or_insert(sizes[idx][0]);
    }
    let mut col_x: BTreeMap<i32, f32> = BTreeMap::new();
    let mut cur_x = dove_flow::layout::ORIGIN_X;
    for (col, max_w) in col_max_w {
        col_x.insert(col, cur_x);
        cur_x = snap_up(cur_x + max_w + TIDY_H_GAP);
    }

    let mut cur_y = dove_flow::layout::ORIGIN_Y;
    for indices in rows.values() {
        let max_h = indices.iter().map(|&idx| sizes[idx][1]).fold(0.0f32, f32::max);
        let mut min_next_x = dove_flow::layout::ORIGIN_X;
        for &idx in indices {
            let col = (graph.nodes[idx].at[0] / TIDY_GRID).round() as i32;
            let x = col_x.get(&col).copied().unwrap_or(min_next_x).max(min_next_x);
            graph.nodes[idx].at = [x, cur_y];
            min_next_x = snap_up(x + sizes[idx][0] + TIDY_H_GAP);
        }
        cur_y = snap_up(cur_y + max_h + TIDY_V_GAP);
    }
}
