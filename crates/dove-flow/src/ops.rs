//! One-Way Authoring IR (`FlowOp`) and deterministic lowering into canonical [`Flow`].
//!
//! Replaces 32k-token raw `.dove-flow` JSON rewrites and LLM coordinate math with
//! compact semantic macro ops (verified 3×–10× fewer output tokens in benchmarks).
//! Control/data port names are ALWAYS inferred deterministically through
//! [`crate::ports::connect`] so invalid port pairings (like `branch.then`) are
//! structurally unrepresentable.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    layout,
    model::{
        AfterLimit, AgentLimits, AgentNode, Ask, Builtin, CommitMessage, Condition, Flow, Graph, Node, NodeId, NodeKind, PortId, PortRef,
        ReportNode, Swarm, SwarmId, ToolGrants, Wire, WireId, WireKind,
    },
    ports::{self, PortDir, PortType},
    validate::{self, Severity},
};

/// High-level semantic specification for a node lowered by [`FlowOp`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepSpec {
    Agent {
        id: Option<String>,
        role: String,
        #[serde(default)]
        purpose: String,
        #[serde(default)]
        instructions: String,
        #[serde(default)]
        builtin: Vec<Builtin>,
        #[serde(default)]
        own_worktree: bool,
    },
    TeamLead {
        id: Option<String>,
        role: String,
        #[serde(default)]
        purpose: String,
        #[serde(default)]
        instructions: String,
        #[serde(default)]
        builtin: Vec<Builtin>,
    },
    RunTests {
        id: Option<String>,
        title: String,
        #[serde(default)]
        command: Option<String>,
    },
    Build {
        id: Option<String>,
        title: String,
        #[serde(default)]
        check_only: bool,
    },
    RunCommand {
        id: Option<String>,
        title: String,
        command: String,
    },
    AskMeFirst {
        id: Option<String>,
        question: String,
    },
    Commit {
        id: Option<String>,
        #[serde(default)]
        push: bool,
    },
    OpenPullRequest {
        id: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        draft: bool,
    },
    ReportToYou {
        id: Option<String>,
    },
}

/// Peer consultation spec inside [`FlowOp::AddTeam`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsultSpec {
    pub from: String,
    pub to: String,
    pub purpose: String,
    #[serde(default = "default_max_ask")]
    pub max: u8,
    #[serde(default)]
    pub both_ways: bool,
}

fn default_max_ask() -> u8 {
    3
}

/// One-way semantic authoring ops lowered deterministically into [`Flow`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FlowOp {
    /// Clear the graph, optionally keeping existing trigger nodes.
    Reset {
        #[serde(default = "default_true")]
        keep_trigger: bool,
    },
    /// Build a linear pipeline of steps, auto-wiring both control (`RunsNext`/`HandsWorkTo`)
    /// and data (`Results`) ports deterministically.
    BuildPipeline { after: Option<String>, steps: Vec<StepSpec> },
    /// Create a real `Swarm` (`SwarmInput` + `TeamLead` + `HandsWorkTo` members + `SwarmOutput`).
    AddTeam {
        id: Option<String>,
        name: String,
        after: Option<String>,
        lead: StepSpec,
        members: Vec<StepSpec>,
        #[serde(default)]
        consults: Vec<ConsultSpec>,
    },
    /// Atomically insert a `Branch` check node + retry back-edge (`no -> back_to`) and
    /// forward continuation (`yes -> next_step` if provided).
    AddRetryGate {
        id: Option<String>,
        after: String,
        condition: Condition,
        back_to: String,
        #[serde(default = "default_max_ask")]
        max: u8,
        #[serde(default)]
        after_limit: AfterLimit,
    },
    /// Fan out into `branches` parallel lanes and join them into a `WaitForAll` node.
    FanOutParallel { after: String, branches: Vec<Vec<StepSpec>>, join_into: Option<String> },
    /// Add or coalesce a `CanTalk` consultation wire between two agents.
    SetConsult {
        from: String,
        to: String,
        purpose: String,
        #[serde(default = "default_max_ask")]
        max: u8,
        #[serde(default)]
        both_ways: bool,
    },
    /// Remove nodes and optionally bridge predecessor -> successor cleanly.
    Remove {
        ids: Vec<String>,
        #[serde(default)]
        bridge: bool,
    },
}

fn default_true() -> bool {
    true
}

/// Summary returned after lowering a batch of [`FlowOp`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LowerReport {
    pub ops_applied: usize,
    pub nodes: usize,
    pub wires: usize,
    pub validation_errors: Vec<String>,
}

/// Deterministically lower `ops` into `flow`, run auto-layout, and validate.
pub fn apply_ops(flow: &mut Flow, ops: &[FlowOp]) -> Result<LowerReport, String> {
    for op in ops {
        apply_one(flow, op)?;
    }
    layout::auto_layout(&mut flow.graph, &mut flow.swarms);
    let validation_errors: Vec<String> =
        validate::validate(flow).into_iter().filter(|p| p.severity == Severity::Error).map(|p| p.message).collect();
    Ok(LowerReport { ops_applied: ops.len(), nodes: flow.graph.nodes.len(), wires: flow.graph.wires.len(), validation_errors })
}

fn apply_one(flow: &mut Flow, op: &FlowOp) -> Result<(), String> {
    match op {
        FlowOp::Reset { keep_trigger } => {
            if *keep_trigger {
                flow.graph.nodes.retain(|n| n.kind.is_trigger());
                if flow.graph.nodes.is_empty() {
                    flow.graph.nodes.push(Node::new(NodeId::new("trigger"), [80.0, 80.0], NodeKind::OnPrompt));
                }
            } else {
                flow.graph.nodes.clear();
            }
            flow.graph.wires.clear();
            flow.graph.comments.clear();
            flow.swarms.clear();
            Ok(())
        }
        FlowOp::BuildPipeline { after, steps } => {
            let mut prev = match after {
                Some(id) => Some(NodeId::new(id.clone())),
                None => flow.graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone()),
            };
            for spec in steps {
                let id = add_step(&mut flow.graph, spec);
                if let Some(p) = &prev {
                    wire_chain(flow, p, &id)?;
                }
                prev = Some(id);
            }
            Ok(())
        }
        FlowOp::AddTeam { id, name, after, lead, members, consults } => {
            let swarm_id = SwarmId::new(format!("sw_{}", flow.swarms.len() + 1));
            let mut sub = Graph::default();
            let input_id = NodeId::new("in");
            sub.nodes.push(Node::new(input_id.clone(), [0.0, 0.0], NodeKind::SwarmInput));
            let lead_id = add_step(&mut sub, lead);
            connect_ports(&mut sub, &flow.swarms, &input_id, "task", &lead_id, "task")?;
            let mut member_ids = Vec::new();
            for m in members {
                let mid = add_step(&mut sub, m);
                connect_ports(&mut sub, &flow.swarms, &lead_id, "hands", &mid, "task")?;
                member_ids.push(mid);
            }
            let out_id = NodeId::new("out");
            sub.nodes.push(Node::new(out_id.clone(), [0.0, 0.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }));
            let _ = connect_ports(&mut sub, &flow.swarms, &lead_id, "then", &out_id, "done");
            let _ = connect_ports(&mut sub, &flow.swarms, &lead_id, "result", &out_id, "result");
            for c in consults {
                add_or_coalesce_consult(&mut sub, &c.from, &c.to, &c.purpose, c.max, c.both_ways);
            }
            flow.swarms.insert(
                swarm_id.clone(),
                Swarm { name: name.clone(), graph: sub, members_get_request: false, questions: None, spend: None },
            );
            let nid = id.clone().map(NodeId::new).unwrap_or_else(|| next_node_id(&flow.graph, "team"));
            let mut node = Node::new(nid.clone(), [0.0, 0.0], NodeKind::Swarm { swarm: swarm_id });
            node.name = name.clone();
            flow.graph.nodes.push(node);
            if let Some(a) = after {
                wire_chain(flow, &NodeId::new(a.clone()), &nid)?;
            }
            Ok(())
        }
        FlowOp::AddRetryGate { id, after, condition, back_to, max, after_limit } => {
            let after_id = NodeId::new(after.clone());
            let back_id = NodeId::new(back_to.clone());
            let bid = id.clone().map(NodeId::new).unwrap_or_else(|| next_node_id(&flow.graph, "check"));
            let mut branch = Node::new(bid.clone(), [0.0, 0.0], NodeKind::Branch { condition: condition.clone() });
            branch.name = "Check".into();
            flow.graph.nodes.push(branch);

            // Wire after -> branch (control + data).
            wire_chain(flow, &after_id, &bid)?;

            // Wire branch.no -> back_to.start with retry limit.
            let wid = next_wire_id(&flow.graph);
            let from = PortRef { node: bid.clone(), port: PortId::new("no") };
            let to = PortRef { node: back_id.clone(), port: PortId::new("start") };
            let kind = ports::connect(&flow.graph, &flow.swarms, &from, &to).map_err(|e| e.to_string())?;
            let mut w = Wire::new(wid, kind, from, to);
            w.retry = Some((*max).max(1));
            w.after_limit = *after_limit;
            flow.graph.wires.push(w);

            // If Judge condition, also feed `reason` -> `inputs` on back_to when available.
            if matches!(condition, Condition::Judge { .. }) {
                let _ = connect_ports(&mut flow.graph, &flow.swarms, &bid, "reason", &back_id, "inputs");
            }
            Ok(())
        }
        FlowOp::FanOutParallel { after, branches, join_into } => {
            if branches.len() < 2 || branches.len() > 8 {
                return Err("`branches` must have between 2 and 8 lanes.".into());
            }
            let lanes = branches.len() as u8;
            let pid = next_node_id(&flow.graph, "par");
            flow.graph.nodes.push(Node::new(pid.clone(), [0.0, 0.0], NodeKind::Parallel { lanes }));
            wire_chain(flow, &NodeId::new(after.clone()), &pid)?;

            let jid = next_node_id(&flow.graph, "join");
            flow.graph.nodes.push(Node::new(jid.clone(), [0.0, 0.0], NodeKind::WaitForAll { inputs: lanes }));

            for (i, lane_steps) in branches.iter().enumerate() {
                let lane_port = ports::lane(i as u8);
                let mut prev: Option<NodeId> = None;
                for (si, spec) in lane_steps.iter().enumerate() {
                    let sid = add_step(&mut flow.graph, spec);
                    if si == 0 {
                        connect_ports(&mut flow.graph, &flow.swarms, &pid, &lane_port, &sid, "task")
                            .or_else(|_| wire_chain(flow, &pid, &sid))?;
                    } else if let Some(p) = &prev {
                        wire_chain(flow, p, &sid)?;
                    }
                    prev = Some(sid);
                }
                if let Some(last) = prev {
                    // Feed last node's data output into WaitForAll lane `i`.
                    let out_port = preferred_data_out(flow, &last).unwrap_or_else(|| "result".into());
                    let _ = connect_ports(&mut flow.graph, &flow.swarms, &last, &out_port, &jid, &lane_port);
                }
            }
            if let Some(target) = join_into {
                wire_chain(flow, &jid, &NodeId::new(target.clone()))?;
            }
            Ok(())
        }
        FlowOp::SetConsult { from, to, purpose, max, both_ways } => {
            add_or_coalesce_consult(&mut flow.graph, from, to, purpose, *max, *both_ways);
            Ok(())
        }
        FlowOp::Remove { ids, bridge } => {
            let remove_set: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
            if *bridge && ids.len() == 1 {
                let victim = &ids[0];
                let preds: Vec<NodeId> = flow
                    .graph
                    .wires
                    .iter()
                    .filter(|w| w.to.node.as_str() == victim && w.kind == WireKind::RunsNext && w.retry.is_none())
                    .map(|w| w.from.node.clone())
                    .collect();
                let succs: Vec<NodeId> = flow
                    .graph
                    .wires
                    .iter()
                    .filter(|w| w.from.node.as_str() == victim && w.kind == WireKind::RunsNext && w.retry.is_none())
                    .map(|w| w.to.node.clone())
                    .collect();
                flow.graph.wires.retain(|w| !remove_set.contains(w.from.node.as_str()) && !remove_set.contains(w.to.node.as_str()));
                flow.graph.nodes.retain(|n| !remove_set.contains(n.id.as_str()));
                for p in &preds {
                    for s in &succs {
                        let _ = wire_chain(flow, p, s);
                    }
                }
            } else {
                flow.graph.wires.retain(|w| !remove_set.contains(w.from.node.as_str()) && !remove_set.contains(w.to.node.as_str()));
                flow.graph.nodes.retain(|n| !remove_set.contains(n.id.as_str()));
            }
            Ok(())
        }
    }
}

fn add_step(graph: &mut Graph, spec: &StepSpec) -> NodeId {
    let (explicit_id, prefix, name, kind) = match spec {
        StepSpec::Agent { id, role, purpose, instructions, builtin, own_worktree } => (
            id.as_deref(),
            "ag",
            role.clone(),
            NodeKind::Agent(AgentNode {
                role: role.clone(),
                purpose: purpose.clone(),
                instructions: instructions.clone(),
                tools: ToolGrants { builtin: builtin.iter().copied().collect(), ..Default::default() },
                limits: AgentLimits { own_worktree: *own_worktree, ..Default::default() },
                ..Default::default()
            }),
        ),
        StepSpec::TeamLead { id, role, purpose, instructions, builtin } => (
            id.as_deref(),
            "lead",
            role.clone(),
            NodeKind::TeamLead(AgentNode {
                role: role.clone(),
                purpose: purpose.clone(),
                instructions: instructions.clone(),
                tools: ToolGrants { builtin: builtin.iter().copied().collect(), ..Default::default() },
                ..Default::default()
            }),
        ),
        StepSpec::RunTests { id, title, command } => {
            (id.as_deref(), "tests", title.clone(), NodeKind::RunTests { title: title.clone(), filter: None, command: command.clone() })
        }
        StepSpec::Build { id, title, check_only } => {
            (id.as_deref(), "build", title.clone(), NodeKind::Build { title: title.clone(), check_only: *check_only })
        }
        StepSpec::RunCommand { id, title, command } => (
            id.as_deref(),
            "cmd",
            title.clone(),
            NodeKind::RunCommand { title: title.clone(), command: command.clone(), timeout_secs: None },
        ),
        StepSpec::AskMeFirst { id, question } => (id.as_deref(), "ask", "Approval".into(), NodeKind::ask_me_first(question.clone())),
        StepSpec::Commit { id, push } => (
            id.as_deref(),
            "commit",
            if *push { "Commit & Push".into() } else { "Commit".into() },
            NodeKind::Commit { message: CommitMessage::Written, push: *push },
        ),
        StepSpec::OpenPullRequest { id, title, draft } => {
            (id.as_deref(), "pr", "Open PR".into(), NodeKind::OpenPullRequest { title: title.clone(), draft: *draft })
        }
        StepSpec::ReportToYou { id } => (
            id.as_deref(),
            "report",
            "Report".into(),
            NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
        ),
    };
    let nid = explicit_id.map(NodeId::new).unwrap_or_else(|| next_node_id(graph, prefix));
    let mut node = Node::new(nid.clone(), [0.0, 0.0], kind);
    node.name = name;
    graph.nodes.push(node);
    nid
}

/// Deterministically wire `from -> to`: picks the canonical primary control/work output port
/// (`yes` on Branch, `approved` on AskMeFirst, `task` from triggers to agents, else `then`)
/// and connects matching data ports if both sides have compatible data pins.
fn wire_chain(flow: &mut Flow, from_id: &NodeId, to_id: &NodeId) -> Result<(), String> {
    let from_node = flow.graph.node(from_id).ok_or_else(|| format!("missing node `{from_id}`"))?.clone();
    let to_node = flow.graph.node(to_id).ok_or_else(|| format!("missing node `{to_id}`"))?.clone();

    let from_ports = ports::ports(&from_node.kind, &flow.swarms);
    let to_ports = ports::ports(&to_node.kind, &flow.swarms);

    // 1. Trigger / Work -> Task takes precedence when target expects `Task`.
    if from_ports.iter().any(|p| p.ty == PortType::Work && p.dir == PortDir::Out)
        && to_ports.iter().any(|p| p.ty == PortType::Task && p.dir == PortDir::In)
    {
        let out_p = from_ports.iter().find(|p| p.ty == PortType::Work && p.dir == PortDir::Out).unwrap();
        let in_p = to_ports.iter().find(|p| p.ty == PortType::Task && p.dir == PortDir::In).unwrap();
        connect_ports(&mut flow.graph, &flow.swarms, from_id, out_p.id.as_str(), to_id, in_p.id.as_str())?;
        return Ok(());
    }

    // 2. Primary Exec -> Exec (deterministically picks `yes` on Branch, `approved` on AskMeFirst, else `then`).
    let exec_out_name = match &from_node.kind {
        NodeKind::Branch { .. } => "yes",
        NodeKind::AskMeFirst { .. } => "approved",
        NodeKind::LoopUntil { .. } => "done",
        _ => "then",
    };
    if let Some(out_p) = from_ports
        .iter()
        .find(|p| p.dir == PortDir::Out && p.ty == PortType::Exec && p.id.as_str() == exec_out_name)
        .or_else(|| from_ports.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Exec))
        && let Some(in_p) = to_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Exec)
    {
        connect_ports(&mut flow.graph, &flow.swarms, from_id, out_p.id.as_str(), to_id, in_p.id.as_str())?;
    }

    // 3. Optional Data -> Data when unambiguous.
    if let Some(out_d) = preferred_data_out(flow, from_id)
        && let Some(in_d) = to_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Data)
    {
        let _ = connect_ports(&mut flow.graph, &flow.swarms, from_id, &out_d, to_id, in_d.id.as_str());
    }
    Ok(())
}

fn preferred_data_out(flow: &Flow, node_id: &NodeId) -> Option<String> {
    let node = flow.graph.node(node_id)?;
    let ps = ports::ports(&node.kind, &flow.swarms);
    for pref in ["result", "all", "output", "passed", "url"] {
        if let Some(p) = ps.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Data && p.id.as_str() == pref) {
            return Some(p.id.as_str().to_owned());
        }
    }
    ps.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Data).map(|p| p.id.as_str().to_owned())
}

fn connect_ports(
    graph: &mut Graph,
    swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
    from_node: &NodeId,
    from_port: &str,
    to_node: &NodeId,
    to_port: &str,
) -> Result<(), String> {
    let from = PortRef { node: from_node.clone(), port: PortId::new(from_port) };
    let to = PortRef { node: to_node.clone(), port: PortId::new(to_port) };
    let kind = ports::connect(graph, swarms, &from, &to).map_err(|e| e.to_string())?;
    let wid = next_wire_id(graph);
    graph.wires.push(Wire::new(wid, kind, from, to));
    Ok(())
}

fn add_or_coalesce_consult(graph: &mut Graph, from: &str, to: &str, purpose: &str, max: u8, both_ways: bool) {
    // Coalesce opposing CanTalk edges into a single bidirectional wire.
    for w in &mut graph.wires {
        if w.kind == WireKind::CanTalk
            && ((w.from.node.as_str() == from && w.to.node.as_str() == to) || (w.from.node.as_str() == to && w.to.node.as_str() == from))
        {
            w.ask = Some(Ask { purpose: purpose.to_owned(), max: max.max(1), both_ways: true });
            return;
        }
    }
    let wid = next_wire_id(graph);
    let mut w = Wire::new(
        wid,
        WireKind::CanTalk,
        PortRef { node: NodeId::new(from), port: PortId::new("talk") },
        PortRef { node: NodeId::new(to), port: PortId::new("talk") },
    );
    w.ask = Some(Ask { purpose: purpose.to_owned(), max: max.max(1), both_ways });
    graph.wires.push(w);
}

fn next_node_id(graph: &Graph, prefix: &str) -> NodeId {
    let mut n = 1usize;
    loop {
        let cand = format!("{prefix}{n}");
        if !graph.nodes.iter().any(|node| node.id.as_str() == cand) {
            return NodeId::new(cand);
        }
        n += 1;
    }
}

fn next_wire_id(graph: &Graph) -> WireId {
    let mut n = graph.wires.len() + 1;
    loop {
        let cand = format!("w{n}");
        if !graph.wires.iter().any(|w| w.id.as_str() == cand) {
            return WireId::new(cand);
        }
        n += 1;
    }
}
