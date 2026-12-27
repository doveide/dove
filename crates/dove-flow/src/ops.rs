//! One-Way Authoring IR (`FlowOp`) and deterministic lowering into canonical [`Flow`].
//!
//! Replaces 32k-token raw `.dove-flow` JSON rewrites and LLM coordinate math with
//! compact semantic macro ops (verified 3×–10× fewer output tokens in benchmarks).
//! Control/data port names are ALWAYS inferred deterministically through
//! [`crate::ports::connect`] so invalid port pairings (like `branch.then`) are
//! structurally unrepresentable.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    layout,
    model::{
        AfterLimit, AgentLimits, AgentNode, Ask, Builtin, CommitMessage, Condition, Effort, Flow, Graph, McpGrants, MergeMode, Node,
        NodeId, NodeKind, OnBudget, PortId, PortRef, ReportNode, ReportWhen, Swarm, SwarmId, TalkMode, ToolGrants, Wire, WireId, WireKind,
    },
    ports::{self, PortDir, PortType},
    validate::{self, Severity},
};

/// High-level semantic specification for a node lowered by [`FlowOp`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepSpec {
    Agent {
        #[serde(default)]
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
        #[serde(default)]
        model: String,
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        copies: Option<u16>,
        #[serde(default)]
        budget_per_task: Option<f64>,
        #[serde(default)]
        merge: Option<MergeMode>,
        #[serde(default)]
        mcp: McpGrants,
    },
    TeamLead {
        #[serde(default)]
        id: Option<String>,
        role: String,
        #[serde(default)]
        purpose: String,
        #[serde(default)]
        instructions: String,
        #[serde(default)]
        builtin: Vec<Builtin>,
        #[serde(default)]
        model: String,
        #[serde(default)]
        effort: Option<Effort>,
        #[serde(default)]
        mcp: McpGrants,
    },
    RunTests {
        #[serde(default)]
        id: Option<String>,
        title: String,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        filter: Option<String>,
    },
    Build {
        #[serde(default)]
        id: Option<String>,
        title: String,
        #[serde(default)]
        check_only: bool,
    },
    RunCommand {
        #[serde(default)]
        id: Option<String>,
        title: String,
        command: String,
    },
    AskMeFirst {
        #[serde(default)]
        id: Option<String>,
        question: String,
    },
    Commit {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        push: bool,
    },
    OpenPullRequest {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        title: String,
        #[serde(default)]
        draft: bool,
    },
    ReportToYou {
        #[serde(default)]
        id: Option<String>,
    },
}

/// Surgical patch fields for [`FlowOp::UpdateNode`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodePatch {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub purpose: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub builtin: Option<Vec<Builtin>>,
    #[serde(default)]
    pub own_worktree: Option<bool>,
    #[serde(default)]
    pub copies: Option<u16>,
    #[serde(default)]
    pub budget_per_task: Option<f64>,
    #[serde(default)]
    pub merge: Option<MergeMode>,
    #[serde(default)]
    pub owns: Option<Vec<String>>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub off: Option<bool>,
    #[serde(default)]
    pub push: Option<bool>,
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub report_when: Option<ReportWhen>,
}

/// Peer consultation spec inside [`FlowOp::AddTeam`], [`FlowOp::AddSquad`], or [`FlowOp::FanOutParallel`].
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
    BuildPipeline {
        #[serde(default)]
        after: Option<String>,
        steps: Vec<StepSpec>,
    },
    /// Create a real `Swarm` (`SwarmInput` + `TeamLead` + `HandsWorkTo` members + `SwarmOutput`).
    AddTeam {
        #[serde(default)]
        id: Option<String>,
        name: String,
        #[serde(default)]
        after: Option<String>,
        lead: StepSpec,
        members: Vec<StepSpec>,
        #[serde(default)]
        consults: Vec<ConsultSpec>,
    },
    /// Build a cohesive small engineering squad (e.g. 4-team: Architect + 2..=8 isolated
    /// Builders with wired `CanTalk` contracts + `WaitForAll` + Integrator + deterministic
    /// `RunTests` retry loop + optional `AskMeFirst` / `ReportToYou`).
    ///
    /// Enforces `own_worktree: true` + `MergeMode::Patch` on every parallel builder so the
    /// resulting flow is statically V03-safe and V04-safe by construction.
    AddSquad {
        #[serde(default)]
        id: Option<String>,
        name: String,
        #[serde(default)]
        after: Option<String>,
        #[serde(default)]
        wrap_in_swarm: bool,
        architect: StepSpec,
        builders: Vec<StepSpec>,
        #[serde(default)]
        consults: Vec<ConsultSpec>,
        integrator: StepSpec,
        #[serde(default)]
        verify_gate: Option<StepSpec>,
        #[serde(default = "default_max_ask")]
        max_retries: u8,
        #[serde(default)]
        approval: Option<StepSpec>,
        #[serde(default = "default_true")]
        report: bool,
    },
    /// Atomically attach a retry gate after `after` looping failures back to `back_to.start`.
    /// When `after` is already `RunTests`/`Build`, wires `after.no -> back_to.start` directly
    /// without inserting a redundant `Branch` node.
    AddRetryGate {
        #[serde(default)]
        id: Option<String>,
        after: String,
        condition: Condition,
        back_to: String,
        #[serde(default = "default_max_ask")]
        max: u8,
        #[serde(default)]
        after_limit: AfterLimit,
        #[serde(default)]
        next_step: Option<String>,
    },
    /// Fan out into `branches` parallel lanes (2..=8) and join them into a `WaitForAll` node.
    FanOutParallel {
        after: String,
        branches: Vec<Vec<StepSpec>>,
        #[serde(default)]
        join_into: Option<String>,
        #[serde(default)]
        parallel_id: Option<String>,
        #[serde(default)]
        join_id: Option<String>,
        #[serde(default)]
        consults: Vec<ConsultSpec>,
    },
    /// Surgically patch an existing node (top-level or inside `scope` swarm) without touching layout.
    UpdateNode {
        id: String,
        #[serde(default)]
        scope: Option<String>,
        patch: NodePatch,
    },
    /// Surgically splice `step` onto an existing edge `from -> to` (top-level or inside `scope`).
    InsertBetween {
        from: String,
        to: String,
        #[serde(default)]
        from_port: Option<String>,
        #[serde(default)]
        scope: Option<String>,
        step: StepSpec,
    },
    /// Add or coalesce a validated `CanTalk` consultation wire between two agents.
    SetConsult {
        from: String,
        to: String,
        #[serde(default)]
        scope: Option<String>,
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
    /// Compose `teams` (2..=64) cohesive squads into a balanced 8-way hierarchical
    /// `Parallel` / `WaitForAll` tree converging into a final `synthesizer` + `ReportToYou`.
    /// Each squad runs as an isolated `Swarm` with `own_worktree: true` on all mutating builders.
    AddFleet {
        #[serde(default)]
        after: Option<String>,
        squads: Vec<SquadSpec>,
        synthesizer: StepSpec,
        #[serde(default = "default_true")]
        report: bool,
    },
    /// Update the flow's budget-exhaustion policy (`OnBudget::Pause` vs `OnBudget::Stop`).
    SetBudgetPolicy { on_budget: OnBudget },
}

/// Compact specification for one squad inside [`FlowOp::AddFleet`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SquadSpec {
    pub name: String,
    pub architect: StepSpec,
    pub builders: Vec<StepSpec>,
    pub integrator: StepSpec,
    #[serde(default)]
    pub verify_gate: Option<StepSpec>,
    #[serde(default = "default_max_ask")]
    pub max_retries: u8,
}

/// Pick the natural continuation anchor when `BuildPipeline` omits `after`:
/// prefer a dangling `WaitForAll` (e.g. immediately after `FanOutParallel`),
/// else a unique dangling non-trigger/non-report leaf, else the trigger.
fn default_pipeline_anchor(graph: &Graph) -> Option<NodeId> {
    let has_outgoing =
        |id: &NodeId| graph.wires.iter().any(|w| w.from.node == *id && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo));
    if let Some(join) = graph.nodes.iter().rev().find(|n| matches!(n.kind, NodeKind::WaitForAll { .. }) && !has_outgoing(&n.id)) {
        return Some(join.id.clone());
    }
    let dangling: Vec<&Node> = graph
        .nodes
        .iter()
        .filter(|n| !n.kind.is_trigger() && !matches!(n.kind, NodeKind::ReportToYou(_)) && !has_outgoing(&n.id))
        .collect();
    if dangling.len() == 1 {
        return Some(dangling[0].id.clone());
    }
    graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone())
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

/// Atomically lower `ops` into `flow` with full auto-layout and validation.
/// On error, `flow` is left completely untouched.
pub fn apply_ops(flow: &mut Flow, ops: &[FlowOp]) -> Result<LowerReport, String> {
    let mut scratch = flow.clone();
    for op in ops {
        apply_one(&mut scratch, op)?;
    }
    layout::auto_layout(&mut scratch.graph, &mut scratch.swarms);
    let validation_errors = collect_errors(&scratch);
    let report =
        LowerReport { ops_applied: ops.len(), nodes: scratch.graph.nodes.len(), wires: scratch.graph.wires.len(), validation_errors };
    *flow = scratch;
    Ok(report)
}

/// Atomically lower `ops` into `flow` using **selective incremental layout**:
/// preserves manual `[x, y]` positions and `wire.via` on untouched nodes (including
/// inside existing swarms) unless a [`FlowOp::Reset`] op appears in the batch.
pub fn apply_ops_incremental(flow: &mut Flow, ops: &[FlowOp]) -> Result<LowerReport, String> {
    let has_reset = ops.iter().any(|op| matches!(op, FlowOp::Reset { .. }));
    let pinned_top: BTreeSet<NodeId> = if has_reset { BTreeSet::new() } else { flow.graph.nodes.iter().map(|n| n.id.clone()).collect() };
    let pinned_swarms: BTreeMap<SwarmId, BTreeSet<NodeId>> = if has_reset {
        BTreeMap::new()
    } else {
        flow.swarms.iter().map(|(sid, sw)| (sid.clone(), sw.graph.nodes.iter().map(|n| n.id.clone()).collect())).collect()
    };

    let mut scratch = flow.clone();
    for op in ops {
        apply_one(&mut scratch, op)?;
    }
    if has_reset {
        layout::auto_layout(&mut scratch.graph, &mut scratch.swarms);
    } else {
        layout::layout_incremental(&mut scratch.graph, &mut scratch.swarms, &pinned_top, &pinned_swarms);
    }
    let validation_errors = collect_errors(&scratch);
    let report =
        LowerReport { ops_applied: ops.len(), nodes: scratch.graph.nodes.len(), wires: scratch.graph.wires.len(), validation_errors };
    *flow = scratch;
    Ok(report)
}

pub(crate) fn apply_one_op(flow: &mut Flow, op: &FlowOp) -> Result<(), String> {
    apply_one(flow, op)
}

fn collect_errors(flow: &Flow) -> Vec<String> {
    validate::validate(flow).into_iter().filter(|p| p.severity == Severity::Error).map(|p| p.message).collect()
}

fn apply_one(flow: &mut Flow, op: &FlowOp) -> Result<(), String> {
    match op {
        FlowOp::Reset { keep_trigger } => {
            if *keep_trigger {
                flow.graph.nodes.retain(|n| n.kind.is_trigger());
                if flow.graph.nodes.is_empty() {
                    flow.graph.nodes.push(Node::new(NodeId::new("trigger"), [layout::ORIGIN_X, layout::ORIGIN_Y], NodeKind::OnPrompt));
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
                None => default_pipeline_anchor(&flow.graph),
            };
            for spec in steps {
                let id = add_step(&mut flow.graph, spec)?;
                if let Some(p) = &prev {
                    wire_chain_in(&mut flow.graph, &flow.swarms, p, &id)?;
                }
                prev = Some(id);
            }
            Ok(())
        }
        FlowOp::AddTeam { id, name, after, lead, members, consults } => {
            let swarm_id = next_swarm_id(flow, "sw");
            let mut sub = Graph::default();
            let input_id = NodeId::new("in");
            sub.nodes.push(Node::new(input_id.clone(), [0.0, 0.0], NodeKind::SwarmInput));
            let lead_id = add_step(&mut sub, lead)?;
            connect_ports(&mut sub, &flow.swarms, &input_id, "task", &lead_id, "task")?;
            let _ = connect_ports(&mut sub, &flow.swarms, &input_id, "then", &lead_id, "start");
            for m in members {
                let mid = add_step(&mut sub, m)?;
                // Delegated members require a non-empty `purpose` (F10).
                if let Some(node) = sub.nodes.iter_mut().find(|n| n.id == mid)
                    && let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = &mut node.kind
                    && agent.purpose.trim().is_empty()
                {
                    agent.purpose = format!("Handles {} tasks.", agent.role);
                }
                connect_ports(&mut sub, &flow.swarms, &lead_id, "hands", &mid, "task")?;
            }
            let out_id = NodeId::new("out");
            sub.nodes.push(Node::new(out_id.clone(), [0.0, 0.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }));
            connect_ports(&mut sub, &flow.swarms, &lead_id, "then", &out_id, "done")?;
            connect_ports(&mut sub, &flow.swarms, &lead_id, "result", &out_id, "result")?;
            for c in consults {
                add_or_coalesce_consult(&mut sub, &flow.swarms, &c.from, &c.to, &c.purpose, c.max, c.both_ways)?;
            }
            flow.swarms.insert(
                swarm_id.clone(),
                Swarm { name: name.clone(), graph: sub, members_get_request: false, questions: None, spend: None },
            );
            let nid = match id {
                Some(explicit) => ensure_unique_id(&flow.graph, explicit)?,
                None => next_node_id(&flow.graph, "team"),
            };
            let mut node = Node::new(nid.clone(), [0.0, 0.0], NodeKind::Swarm { swarm: swarm_id });
            node.name = name.clone();
            flow.graph.nodes.push(node);
            let pred = match after {
                Some(a) => Some(NodeId::new(a.clone())),
                None => flow.graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone()),
            };
            if let Some(p) = pred {
                wire_chain_in(&mut flow.graph, &flow.swarms, &p, &nid)?;
            }
            Ok(())
        }
        FlowOp::AddSquad {
            id,
            name,
            after,
            wrap_in_swarm,
            architect,
            builders,
            consults,
            integrator,
            verify_gate,
            max_retries,
            approval,
            report,
        } => {
            if builders.len() < 2 || builders.len() > 8 {
                return Err("`AddSquad.builders` must have between 2 and 8 parallel builders.".into());
            }
            flow.talk = TalkMode::Wired;
            let build_squad_graph = |target: &mut Graph,
                                     swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
                                     entry_pred: Option<NodeId>,
                                     output_node: Option<NodeId>,
                                     add_report: bool|
             -> Result<(), String> {
                let arch_id = add_step(target, architect)?;
                if let Some(p) = &entry_pred {
                    wire_chain_in(target, swarms, p, &arch_id)?;
                }
                let lanes = builders.len() as u8;
                let par_id = next_node_id(target, "par");
                target.nodes.push(Node::new(par_id.clone(), [0.0, 0.0], NodeKind::Parallel { lanes }));
                wire_chain_in(target, swarms, &arch_id, &par_id)?;

                let join_id = next_node_id(target, "join");
                target.nodes.push(Node::new(join_id.clone(), [0.0, 0.0], NodeKind::WaitForAll { inputs: lanes }));

                let mut builder_ids = Vec::with_capacity(builders.len());
                for (i, bspec) in builders.iter().enumerate() {
                    let bid = add_step(target, bspec)?;
                    // Structurally guarantee V03 worktree linearity on every parallel builder.
                    if let Some(node) = target.nodes.iter_mut().find(|n| n.id == bid)
                        && let NodeKind::Agent(agent) | NodeKind::TeamLead(agent) = &mut node.kind
                    {
                        if agent.tools.builtin.contains(&Builtin::EditFiles) {
                            agent.limits.own_worktree = true;
                            if agent.limits.merge.is_none() {
                                agent.limits.merge = Some(MergeMode::Patch);
                            }
                        }
                        if agent.purpose.trim().is_empty() {
                            agent.purpose = format!("Implements {} subsystem in an isolated worktree.", agent.role);
                        }
                    }
                    let lane_port = ports::lane(i as u8);
                    connect_ports(target, swarms, &par_id, &lane_port, &bid, "task")?;
                    let out_port = preferred_data_out_in(target, swarms, &bid, None).unwrap_or_else(|| "result".into());
                    connect_ports(target, swarms, &bid, &out_port, &join_id, &lane_port)?;
                    builder_ids.push(bid);
                }

                // Wire explicit consults; if none given, wire peer contract exchange across builders.
                if consults.is_empty() {
                    for i in 0..builder_ids.len() {
                        for j in (i + 1)..builder_ids.len() {
                            add_or_coalesce_consult(
                                target,
                                swarms,
                                builder_ids[i].as_str(),
                                builder_ids[j].as_str(),
                                "Share finalized interface contracts and blockers (Zero-Ack).",
                                4,
                                true,
                            )?;
                        }
                    }
                } else {
                    for c in consults {
                        add_or_coalesce_consult(target, swarms, &c.from, &c.to, &c.purpose, c.max, c.both_ways)?;
                    }
                }

                let int_id = add_step(target, integrator)?;
                wire_chain_in(target, swarms, &join_id, &int_id)?;

                let mut tail = int_id.clone();
                if let Some(gate) = verify_gate {
                    let gid = add_step(target, gate)?;
                    wire_chain_in(target, swarms, &tail, &gid)?;
                    let retry_max = (*max_retries).clamp(1, 10);
                    let is_native_check =
                        target.node(&gid).is_some_and(|n| matches!(n.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. }));
                    if is_native_check {
                        let from = PortRef { node: gid.clone(), port: PortId::new("no") };
                        let to = PortRef { node: int_id.clone(), port: PortId::new("start") };
                        let kind = ports::connect(target, swarms, &from, &to).map_err(|e| e.to_string())?;
                        let mut w = Wire::new(next_wire_id(target), kind, from, to);
                        w.retry = Some(retry_max);
                        target.wires.push(w);
                        let _ = connect_ports(target, swarms, &gid, "output", &int_id, "inputs");
                    }
                    tail = gid;
                }

                if let Some(ask) = approval {
                    let aid = add_step(target, ask)?;
                    wire_chain_in(target, swarms, &tail, &aid)?;
                    tail = aid;
                }

                if let Some(out_id) = output_node {
                    let exec_out = primary_exec_out_in(target, swarms, &tail);
                    if let Some(ep) = exec_out {
                        connect_ports(target, swarms, &tail, &ep, &out_id, "done")?;
                    }
                    let _ = connect_ports(target, swarms, &int_id, "result", &out_id, "result");
                } else if add_report {
                    let rid = add_step(target, &StepSpec::ReportToYou { id: None })?;
                    wire_chain_in(target, swarms, &tail, &rid)?;
                    if tail != int_id {
                        let _ = connect_ports(target, swarms, &int_id, "result", &rid, "results");
                    }
                }
                Ok(())
            };

            if *wrap_in_swarm {
                let swarm_id = next_swarm_id(flow, "squad");
                let mut sub = Graph::default();
                let in_id = NodeId::new("in");
                let out_id = NodeId::new("out");
                sub.nodes.push(Node::new(in_id.clone(), [0.0, 0.0], NodeKind::SwarmInput));
                sub.nodes.push(Node::new(out_id.clone(), [0.0, 0.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }));
                build_squad_graph(&mut sub, &flow.swarms, Some(in_id), Some(out_id), false)?;
                flow.swarms.insert(
                    swarm_id.clone(),
                    Swarm { name: name.clone(), graph: sub, members_get_request: false, questions: None, spend: None },
                );
                let nid = match id {
                    Some(explicit) => ensure_unique_id(&flow.graph, explicit)?,
                    None => next_node_id(&flow.graph, "squad"),
                };
                let mut node = Node::new(nid.clone(), [0.0, 0.0], NodeKind::Swarm { swarm: swarm_id });
                node.name = name.clone();
                flow.graph.nodes.push(node);
                let pred = match after {
                    Some(a) => Some(NodeId::new(a.clone())),
                    None => flow.graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone()),
                };
                if let Some(p) = pred {
                    wire_chain_in(&mut flow.graph, &flow.swarms, &p, &nid)?;
                }
                if *report {
                    let rid = add_step(&mut flow.graph, &StepSpec::ReportToYou { id: None })?;
                    wire_chain_in(&mut flow.graph, &flow.swarms, &nid, &rid)?;
                }
            } else {
                let pred = match after {
                    Some(a) => Some(NodeId::new(a.clone())),
                    None => flow.graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone()),
                };
                build_squad_graph(&mut flow.graph, &flow.swarms, pred, None, *report)?;
            }
            Ok(())
        }
        FlowOp::AddRetryGate { id, after, condition, back_to, max, after_limit, next_step } => {
            let after_id = NodeId::new(after.clone());
            let back_id = NodeId::new(back_to.clone());
            let clamped_max = (*max).clamp(1, 10);
            let Some(back_node) = flow.graph.node(&back_id) else {
                return Err(format!("`AddRetryGate`: missing `back_to` node `{back_to}`."));
            };
            if back_node.kind.agent().is_none() {
                return Err(format!("`AddRetryGate`: `back_to` node `{back_to}` must be an Agent or TeamLead (F07)."));
            }
            let after_is_native_check =
                flow.graph.node(&after_id).is_some_and(|n| matches!(n.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. }));

            let gate_id = if after_is_native_check && matches!(condition, Condition::Passed) {
                after_id.clone()
            } else {
                let bid = match id {
                    Some(explicit) => ensure_unique_id(&flow.graph, explicit)?,
                    None => next_node_id(&flow.graph, "check"),
                };
                let mut branch = Node::new(bid.clone(), [0.0, 0.0], NodeKind::Branch { condition: condition.clone() });
                branch.name = "Check".into();
                flow.graph.nodes.push(branch);
                wire_chain_in(&mut flow.graph, &flow.swarms, &after_id, &bid)?;
                bid
            };

            let from = PortRef { node: gate_id.clone(), port: PortId::new("no") };
            let to = PortRef { node: back_id.clone(), port: PortId::new("start") };
            let kind = ports::connect(&flow.graph, &flow.swarms, &from, &to).map_err(|e| e.to_string())?;
            let mut w = Wire::new(next_wire_id(&flow.graph), kind, from, to);
            w.retry = Some(clamped_max);
            w.after_limit = *after_limit;
            flow.graph.wires.push(w);

            if matches!(condition, Condition::Judge { .. }) {
                let _ = connect_ports(&mut flow.graph, &flow.swarms, &gate_id, "reason", &back_id, "inputs");
            } else if after_is_native_check {
                let _ = connect_ports(&mut flow.graph, &flow.swarms, &gate_id, "output", &back_id, "inputs");
            }

            if let Some(next) = next_step {
                let next_id = NodeId::new(next.clone());
                // Replace any pre-existing direct `after -> next` wire to avoid forking.
                if gate_id != after_id {
                    flow.graph.wires.retain(|w| !(w.from.node == after_id && w.to.node == next_id && w.kind == WireKind::RunsNext));
                }
                wire_chain_in(&mut flow.graph, &flow.swarms, &gate_id, &next_id)?;
            }
            Ok(())
        }
        FlowOp::FanOutParallel { after, branches, join_into, parallel_id, join_id, consults } => {
            if branches.len() < 2 || branches.len() > 8 {
                return Err("`branches` must have between 2 and 8 lanes.".into());
            }
            if branches.iter().any(Vec::is_empty) {
                return Err("`FanOutParallel`: every lane must contain at least one step.".into());
            }
            let lanes = branches.len() as u8;
            let pid = match parallel_id {
                Some(explicit) => ensure_unique_id(&flow.graph, explicit)?,
                None => next_node_id(&flow.graph, "par"),
            };
            flow.graph.nodes.push(Node::new(pid.clone(), [0.0, 0.0], NodeKind::Parallel { lanes }));
            wire_chain_in(&mut flow.graph, &flow.swarms, &NodeId::new(after.clone()), &pid)?;

            let jid = match join_id {
                Some(explicit) => ensure_unique_id(&flow.graph, explicit)?,
                None => next_node_id(&flow.graph, "join"),
            };
            flow.graph.nodes.push(Node::new(jid.clone(), [0.0, 0.0], NodeKind::WaitForAll { inputs: lanes }));

            for (i, lane_steps) in branches.iter().enumerate() {
                let lane_port = ports::lane(i as u8);
                let mut prev: Option<NodeId> = None;
                for (si, spec) in lane_steps.iter().enumerate() {
                    let sid = add_step(&mut flow.graph, spec)?;
                    if si == 0 {
                        connect_ports(&mut flow.graph, &flow.swarms, &pid, &lane_port, &sid, "task").map_err(|e| {
                            format!(
                                "`FanOutParallel` lane {} must start with a node accepting `task` (Agent, TeamLead, or Swarm): {e}",
                                i + 1
                            )
                        })?;
                    } else if let Some(p) = &prev {
                        wire_chain_in(&mut flow.graph, &flow.swarms, p, &sid)?;
                    }
                    prev = Some(sid);
                }
                if let Some(last) = prev {
                    let out_port = preferred_data_out_in(&flow.graph, &flow.swarms, &last, None).unwrap_or_else(|| "result".into());
                    connect_ports(&mut flow.graph, &flow.swarms, &last, &out_port, &jid, &lane_port)?;
                }
            }
            for c in consults {
                add_or_coalesce_consult(&mut flow.graph, &flow.swarms, &c.from, &c.to, &c.purpose, c.max, c.both_ways)?;
            }
            if let Some(target) = join_into {
                wire_chain_in(&mut flow.graph, &flow.swarms, &jid, &NodeId::new(target.clone()))?;
            }
            Ok(())
        }
        FlowOp::UpdateNode { id, scope, patch } => {
            let graph = target_graph_mut(flow, scope.as_deref())?;
            let node = graph.nodes.iter_mut().find(|n| n.id.as_str() == id).ok_or_else(|| format!("missing node `{id}`"))?;
            if let Some(off) = patch.off {
                node.off = off;
            }
            match &mut node.kind {
                NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
                    if let Some(role) = &patch.role {
                        a.role = role.clone();
                    }
                    if let Some(model) = &patch.model {
                        a.model = model.clone();
                    }
                    if let Some(effort) = patch.effort {
                        a.effort = Some(effort);
                    }
                    if let Some(purpose) = &patch.purpose {
                        a.purpose = purpose.clone();
                    }
                    if let Some(instructions) = &patch.instructions {
                        a.instructions = instructions.clone();
                    }
                    if let Some(builtin) = &patch.builtin {
                        a.tools.builtin = builtin.iter().copied().collect();
                    }
                    if let Some(own_worktree) = patch.own_worktree {
                        a.limits.own_worktree = own_worktree;
                    }
                    if let Some(copies) = patch.copies {
                        a.limits.copies = copies.max(1);
                    }
                    if let Some(budget) = patch.budget_per_task {
                        a.limits.budget_per_task = Some(budget);
                    }
                    if let Some(merge) = patch.merge {
                        a.limits.merge = Some(merge);
                    }
                    if let Some(owns) = &patch.owns {
                        a.limits.owns = owns.clone();
                    }
                }
                NodeKind::RunTests { command, .. } => {
                    if let Some(cmd) = &patch.command {
                        *command = Some(cmd.clone());
                    }
                }
                NodeKind::RunCommand { command, .. } => {
                    if let Some(cmd) = &patch.command {
                        *command = cmd.clone();
                    }
                }
                NodeKind::AskMeFirst { question, .. } => {
                    if let Some(q) = &patch.question {
                        *question = q.clone();
                    }
                }
                NodeKind::Commit { push, .. } => {
                    if let Some(p) = patch.push {
                        *push = p;
                    }
                }
                NodeKind::OpenPullRequest { draft, .. } => {
                    if let Some(d) = patch.draft {
                        *draft = d;
                    }
                }
                NodeKind::ReportToYou(report) => {
                    if let Some(when) = patch.report_when {
                        report.when = when;
                        if when == ReportWhen::OnSuccess {
                            for dest in &mut report.destinations {
                                if dest.enabled && dest.when.is_some_and(|w| w != ReportWhen::OnSuccess) {
                                    dest.when = Some(ReportWhen::OnSuccess);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        }
        FlowOp::InsertBetween { from, to, from_port, scope, step } => {
            let swarms_snap = flow.swarms.clone();
            let graph = target_graph_mut(flow, scope.as_deref())?;
            let from_id = NodeId::new(from.clone());
            let to_id = NodeId::new(to.clone());
            if graph.node(&from_id).is_none() {
                return Err(format!("`InsertBetween`: missing `from` node `{from}`."));
            }
            if graph.node(&to_id).is_none() {
                return Err(format!("`InsertBetween`: missing `to` node `{to}`."));
            }
            let matching_exec: Vec<(PortId, PortId)> = graph
                .wires
                .iter()
                .filter(|w| {
                    w.from.node == from_id
                        && w.to.node == to_id
                        && w.retry.is_none()
                        && w.kind == WireKind::RunsNext
                        && from_port.as_deref().is_none_or(|p| w.from.port.as_str() == p)
                })
                .map(|w| (w.from.port.clone(), w.to.port.clone()))
                .collect();
            let matching_work: Vec<(PortId, PortId)> = graph
                .wires
                .iter()
                .filter(|w| {
                    w.from.node == from_id
                        && w.to.node == to_id
                        && w.retry.is_none()
                        && w.kind == WireKind::HandsWorkTo
                        && from_port.as_deref().is_none_or(|p| w.from.port.as_str() == p)
                })
                .map(|w| (w.from.port.clone(), w.to.port.clone()))
                .collect();
            let matching_results: Vec<(PortId, PortId)> = graph
                .wires
                .iter()
                .filter(|w| w.from.node == from_id && w.to.node == to_id && w.retry.is_none() && w.kind == WireKind::Results)
                .map(|w| (w.from.port.clone(), w.to.port.clone()))
                .collect();

            if matching_exec.is_empty() && matching_work.is_empty() {
                return Err(format!("`InsertBetween`: no forward control wire from `{from}` to `{to}`."));
            }

            let mid = add_step(graph, step)?;
            let mid_kind = graph.node(&mid).expect("just added").kind.clone();
            let mid_ports = ports::ports(&mid_kind, &swarms_snap);
            let mid_exec_in = mid_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Exec).map(|p| p.id.as_str().to_owned());
            let mid_exec_out = primary_exec_out_in(graph, &swarms_snap, &mid);
            let mid_task_in = mid_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Task).map(|p| p.id.as_str().to_owned());
            let mid_is_agent = matches!(mid_kind, NodeKind::Agent(_) | NodeKind::TeamLead(_));

            if !matching_exec.is_empty() {
                let (Some(in_e), Some(out_e)) = (&mid_exec_in, &mid_exec_out) else {
                    return Err(format!("`InsertBetween`: `{mid}` cannot splice a RunsNext wire from `{from}` to `{to}`."));
                };
                // Remove ONLY the matched `RunsNext` wires (preserving exact branch polarity and keeping
                // unrelated `HandsWorkTo` task wires and pass-through `Results` wires intact).
                graph.wires.retain(|w| {
                    !(w.from.node == from_id
                        && w.to.node == to_id
                        && w.retry.is_none()
                        && w.kind == WireKind::RunsNext
                        && from_port.as_deref().is_none_or(|p| w.from.port.as_str() == p))
                });
                for (orig_from_port, orig_to_port) in &matching_exec {
                    connect_ports(graph, &swarms_snap, &from_id, orig_from_port.as_str(), &mid, in_e)?;
                    connect_ports(graph, &swarms_snap, &mid, out_e, &to_id, orig_to_port.as_str())?;
                }
                if mid_is_agent {
                    // An inserted Agent transforms `Results` (e.g. reviewer/formatter between two steps),
                    // and if `from` handed `task` work directly to `to`, also pass `task` work to `mid`.
                    if let Some(task_in) = &mid_task_in {
                        for (wf, _) in &matching_work {
                            let _ = connect_ports(graph, &swarms_snap, &from_id, wf.as_str(), &mid, task_in);
                        }
                    }
                    if !matching_results.is_empty() {
                        graph.wires.retain(|w| {
                            !(w.from.node == from_id && w.to.node == to_id && w.retry.is_none() && w.kind == WireKind::Results)
                        });
                        for (rf, rt) in &matching_results {
                            let _ = connect_ports(graph, &swarms_snap, &from_id, rf.as_str(), &mid, "inputs");
                            let _ = connect_ports(graph, &swarms_snap, &mid, "result", &to_id, rt.as_str());
                        }
                    }
                } else if matches!(mid_kind, NodeKind::AskMeFirst { .. }) {
                    // Feed context to AskMeFirst without disconnecting `from -> to` Results wires
                    // (e.g. `Coder.result -> PR.changes` or `Synthesizer.result -> ReportToYou.results`).
                    if let Some(data_out) = preferred_data_out_in(graph, &swarms_snap, &from_id, Some(&mid_kind)) {
                        let _ = connect_ports(graph, &swarms_snap, &from_id, &data_out, &mid, "context");
                    }
                }
            } else {
                // Only `HandsWorkTo` existed (e.g. trigger/Parallel lane -> Agent without `start` wired).
                let (Some(task_in), Some(out_e)) = (&mid_task_in, &mid_exec_out) else {
                    return Err(format!("`InsertBetween`: `{mid}` cannot splice a HandsWorkTo wire from `{from}` to `{to}`."));
                };
                let to_exec_in = graph
                    .node(&to_id)
                    .and_then(|n| {
                        ports::ports(&n.kind, &swarms_snap)
                            .into_iter()
                            .find(|p| p.dir == PortDir::In && p.ty == PortType::Exec)
                            .map(|p| p.id.as_str().to_owned())
                    })
                    .ok_or_else(|| format!("`InsertBetween`: `{to}` has no Exec input to continue after `{mid}`."))?;
                graph.wires.retain(|w| {
                    !(w.from.node == from_id
                        && w.to.node == to_id
                        && w.retry.is_none()
                        && w.kind == WireKind::HandsWorkTo
                        && from_port.as_deref().is_none_or(|p| w.from.port.as_str() == p))
                });
                for (orig_from_port, _) in &matching_work {
                    connect_ports(graph, &swarms_snap, &from_id, orig_from_port.as_str(), &mid, task_in)?;
                }
                connect_ports(graph, &swarms_snap, &mid, out_e, &to_id, &to_exec_in)?;
                if mid_is_agent {
                    let _ = connect_ports(graph, &swarms_snap, &mid, "result", &to_id, "inputs");
                }
            }
            Ok(())
        }
        FlowOp::SetConsult { from, to, scope, purpose, max, both_ways } => {
            let swarms_snap = flow.swarms.clone();
            let graph = target_graph_mut(flow, scope.as_deref())?;
            add_or_coalesce_consult(graph, &swarms_snap, from, to, purpose, *max, *both_ways)
        }
        FlowOp::Remove { ids, bridge } => {
            let remove_set: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
            let removed_swarms: Vec<SwarmId> = flow
                .graph
                .nodes
                .iter()
                .filter(|n| remove_set.contains(n.id.as_str()))
                .filter_map(|n| match &n.kind {
                    NodeKind::Swarm { swarm } => Some(swarm.clone()),
                    _ => None,
                })
                .collect();
            if *bridge && ids.len() == 1 {
                let victim = &ids[0];
                let preds: Vec<NodeId> = flow
                    .graph
                    .wires
                    .iter()
                    .filter(|w| {
                        w.to.node.as_str() == victim && w.retry.is_none() && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                    })
                    .map(|w| w.from.node.clone())
                    .collect();
                let succs: Vec<NodeId> = flow
                    .graph
                    .wires
                    .iter()
                    .filter(|w| {
                        w.from.node.as_str() == victim && w.retry.is_none() && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                    })
                    .map(|w| w.to.node.clone())
                    .collect();
                flow.graph.wires.retain(|w| !remove_set.contains(w.from.node.as_str()) && !remove_set.contains(w.to.node.as_str()));
                flow.graph.nodes.retain(|n| !remove_set.contains(n.id.as_str()));
                let mut bridged = BTreeSet::new();
                for p in &preds {
                    for s in &succs {
                        if bridged.insert((p.clone(), s.clone())) {
                            let _ = wire_chain_in(&mut flow.graph, &flow.swarms, p, s);
                        }
                    }
                }
            } else {
                flow.graph.wires.retain(|w| !remove_set.contains(w.from.node.as_str()) && !remove_set.contains(w.to.node.as_str()));
                flow.graph.nodes.retain(|n| !remove_set.contains(n.id.as_str()));
            }
            for sid in removed_swarms {
                let still_used = flow.graph.nodes.iter().any(|n| matches!(&n.kind, NodeKind::Swarm { swarm } if swarm == &sid));
                if !still_used {
                    flow.swarms.remove(&sid);
                }
            }
            Ok(())
        }
        FlowOp::AddFleet { after, squads, synthesizer, report } => {
            if squads.len() < 2 || squads.len() > 64 {
                return Err("`AddFleet.squads` must have between 2 and 64 squads.".into());
            }
            flow.talk = TalkMode::Wired;
            // Create each squad as an isolated Swarm node (not yet wired to trigger).
            let mut squad_nodes = Vec::with_capacity(squads.len());
            for (idx, sq) in squads.iter().enumerate() {
                let nid = next_node_id(&flow.graph, &format!("sq{}_", idx + 1));
                let swarm_id = next_swarm_id(flow, "squad");
                let mut sub = Graph::default();
                let in_id = NodeId::new("in");
                let out_id = NodeId::new("out");
                sub.nodes.push(Node::new(in_id.clone(), [0.0, 0.0], NodeKind::SwarmInput));
                sub.nodes.push(Node::new(out_id.clone(), [0.0, 0.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }));
                // Populate inner squad graph via a temporary Flow to reuse exact lowering.
                let mut tmp = Flow {
                    id: flow.id.clone(),
                    name: sq.name.clone(),
                    summary: String::new(),
                    rev: 0,
                    limits: flow.limits.clone(),
                    talk: TalkMode::Wired,
                    graph: sub,
                    swarms: Default::default(),
                    template: None,
                    guards: Vec::new(),
                    origin: None,
                };
                let mut squad_integrator = sq.integrator.clone();
                // Inside a parallel fleet, each squad's Integrator runs concurrently with other squads,
                // so it MUST also use an isolated worktree to satisfy V03 worktree linearity!
                if let StepSpec::Agent { builtin, own_worktree, merge, .. } = &mut squad_integrator
                    && builtin.contains(&Builtin::EditFiles)
                {
                    *own_worktree = true;
                    if merge.is_none() {
                        *merge = Some(MergeMode::Patch);
                    }
                }
                apply_one(
                    &mut tmp,
                    &FlowOp::AddSquad {
                        id: None,
                        name: sq.name.clone(),
                        after: Some("in".into()),
                        wrap_in_swarm: false,
                        architect: sq.architect.clone(),
                        builders: sq.builders.clone(),
                        consults: Vec::new(),
                        integrator: squad_integrator,
                        verify_gate: sq.verify_gate.clone(),
                        max_retries: sq.max_retries,
                        approval: None,
                        report: false,
                    },
                )?;
                // Wire the inner tail (`verify_gate` if present else `integrator`) into SwarmOutput `out`.
                let inner_tail = tmp.graph.nodes.last().map(|n| n.id.clone()).ok_or("empty squad")?;
                let exec_out = primary_exec_out_in(&tmp.graph, &tmp.swarms, &inner_tail);
                if let Some(ep) = exec_out {
                    connect_ports(&mut tmp.graph, &tmp.swarms, &inner_tail, &ep, &out_id, "done")?;
                }
                if let Some(data_src) = tmp.graph.nodes.iter().rev().find(|n| n.kind.agent().is_some()).map(|n| n.id.clone()) {
                    let _ = connect_ports(&mut tmp.graph, &tmp.swarms, &data_src, "result", &out_id, "result");
                }
                flow.swarms.insert(
                    swarm_id.clone(),
                    Swarm { name: sq.name.clone(), graph: tmp.graph, members_get_request: false, questions: None, spend: None },
                );
                let mut node = Node::new(nid.clone(), [0.0, 0.0], NodeKind::Swarm { swarm: swarm_id });
                node.name = sq.name.clone();
                flow.graph.nodes.push(node);
                squad_nodes.push(nid);
            }

            // Build a balanced 8-way Parallel/WaitForAll fan-out tree over `squad_nodes`,
            // inserting read-only Division Summarizers above 8 squads so every join/synthesizer
            // has strictly O(log_8 T) bounded fan-in (<= 8 inputs even at 60 teams).
            let pred = match after {
                Some(a) => Some(NodeId::new(a.clone())),
                None => flow.graph.nodes.iter().find(|n| n.kind.is_trigger()).map(|n| n.id.clone()),
            };
            let synth_model = match synthesizer {
                StepSpec::Agent { model, .. } | StepSpec::TeamLead { model, .. } if !model.trim().is_empty() => model.clone(),
                _ => "@lead".into(),
            };
            let mut div_summarizers = 0usize;
            let (tree_in, tree_out) =
                wire_balanced_parallel_tree(&mut flow.graph, &flow.swarms, &squad_nodes, &synth_model, &mut div_summarizers)?;
            if let Some(p) = pred {
                wire_chain_in(&mut flow.graph, &flow.swarms, &p, &tree_in)?;
            }
            let synth_id = add_step(&mut flow.graph, synthesizer)?;
            wire_chain_in(&mut flow.graph, &flow.swarms, &tree_out, &synth_id)?;
            if *report {
                let rid = add_step(&mut flow.graph, &StepSpec::ReportToYou { id: None })?;
                wire_chain_in(&mut flow.graph, &flow.swarms, &synth_id, &rid)?;
            }
            // Scale `max_agents` cleanly if needed for large fleets.
            let needed = (squads.len() * 4 + div_summarizers + 2).min(u16::MAX as usize) as u16;
            if flow.limits.max_agents < needed {
                flow.limits.max_agents = needed;
            }
            Ok(())
        }
        FlowOp::SetBudgetPolicy { on_budget } => {
            flow.limits.on_budget = *on_budget;
            Ok(())
        }
    }
}

/// Wire `leaves` (len >= 2) through a balanced 2..=8-way `Parallel` / `WaitForAll` tree,
/// inserting read-only Division Summarizer agents whenever `leaves.len() > 8` so fan-in at
/// every downstream join and synthesizer stays strictly <= 8 (O(log_8 T) context scaling).
fn wire_balanced_parallel_tree(
    graph: &mut Graph,
    swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
    leaves: &[NodeId],
    summarizer_model: &str,
    div_summarizers: &mut usize,
) -> Result<(NodeId, NodeId), String> {
    if leaves.len() <= 8 {
        let lanes = leaves.len() as u8;
        let pid = next_node_id(graph, "par");
        let jid = next_node_id(graph, "join");
        graph.nodes.push(Node::new(pid.clone(), [0.0, 0.0], NodeKind::Parallel { lanes }));
        graph.nodes.push(Node::new(jid.clone(), [0.0, 0.0], NodeKind::WaitForAll { inputs: lanes }));
        for (i, leaf) in leaves.iter().enumerate() {
            let lp = ports::lane(i as u8);
            connect_ports(graph, swarms, &pid, &lp, leaf, "task")?;
            let out_p = preferred_data_out_in(graph, swarms, leaf, None).unwrap_or_else(|| "result".into());
            connect_ports(graph, swarms, leaf, &out_p, &jid, &lp)?;
        }
        return Ok((pid, jid));
    }
    // Split into up to 8 balanced divisions (each recursively <= 8 leaves), summarizing each
    // division through a read-only Division Summarizer so the outer synthesizer never ingests
    // 60 raw squad transcripts at once.
    let group_count = leaves.len().div_ceil(8).clamp(2, 8);
    let chunk_size = leaves.len().div_ceil(group_count);
    let mut subtrees: Vec<(NodeId, NodeId, bool)> = Vec::new();
    for (div_ix, chunk) in leaves.chunks(chunk_size).enumerate() {
        if chunk.len() == 1 {
            subtrees.push((chunk[0].clone(), chunk[0].clone(), true));
        } else {
            let (s_in, s_out) = wire_balanced_parallel_tree(graph, swarms, chunk, summarizer_model, div_summarizers)?;
            *div_summarizers += 1;
            let div_num = div_ix + 1;
            let sum_step = StepSpec::Agent {
                id: None,
                role: format!("Division {div_num} Summarizer"),
                purpose: format!("Distill Division {div_num} ({} squads) into a concise structured brief", chunk.len()),
                instructions: format!(
                    "Summarize the results of Division {div_num}'s {} squads concisely (contracts, files changed, blockers, test status) for final synthesis.",
                    chunk.len()
                ),
                builtin: Vec::new(),
                own_worktree: false,
                model: summarizer_model.to_owned(),
                effort: None,
                copies: None,
                budget_per_task: None,
                merge: None,
                mcp: McpGrants::default(),
            };
            let sum_id = add_step(graph, &sum_step)?;
            wire_chain_in(graph, swarms, &s_out, &sum_id)?;
            subtrees.push((s_in, sum_id, false));
        }
    }
    let lanes = subtrees.len() as u8;
    let pid = next_node_id(graph, "par");
    let jid = next_node_id(graph, "join");
    graph.nodes.push(Node::new(pid.clone(), [0.0, 0.0], NodeKind::Parallel { lanes }));
    graph.nodes.push(Node::new(jid.clone(), [0.0, 0.0], NodeKind::WaitForAll { inputs: lanes }));
    for (i, (s_in, s_out, is_leaf)) in subtrees.iter().enumerate() {
        let lp = ports::lane(i as u8);
        if *is_leaf {
            connect_ports(graph, swarms, &pid, &lp, s_in, "task")?;
            let out_p = preferred_data_out_in(graph, swarms, s_out, None).unwrap_or_else(|| "result".into());
            connect_ports(graph, swarms, s_out, &out_p, &jid, &lp)?;
        } else {
            connect_ports(graph, swarms, &pid, &lp, s_in, "task").or_else(|_| connect_ports(graph, swarms, &pid, &lp, s_in, "start"))?;
            let out_p = preferred_data_out_in(graph, swarms, s_out, None).unwrap_or_else(|| "result".into());
            connect_ports(graph, swarms, s_out, &out_p, &jid, &lp)?;
        }
    }
    Ok((pid, jid))
}

fn target_graph_mut<'a>(flow: &'a mut Flow, scope: Option<&str>) -> Result<&'a mut Graph, String> {
    match scope {
        None => Ok(&mut flow.graph),
        Some(sid) => flow.swarms.get_mut(&SwarmId::new(sid)).map(|s| &mut s.graph).ok_or_else(|| format!("missing swarm `{sid}`")),
    }
}

fn ensure_unique_id(graph: &Graph, id: &str) -> Result<NodeId, String> {
    if id.trim().is_empty() {
        return Err("node `id` cannot be empty.".into());
    }
    if graph.nodes.iter().any(|n| n.id.as_str() == id) {
        return Err(format!("duplicate node id `{id}`."));
    }
    Ok(NodeId::new(id))
}

fn add_step(graph: &mut Graph, spec: &StepSpec) -> Result<NodeId, String> {
    let (explicit_id, prefix, name, kind) = match spec {
        StepSpec::Agent { id, role, purpose, instructions, builtin, own_worktree, model, effort, copies, budget_per_task, merge, mcp } => {
            if role.trim().is_empty() {
                return Err("agent `role` cannot be empty.".into());
            }
            (
                id.as_deref(),
                "ag",
                String::new(), // leave `node.name` blank so role edits update card title
                NodeKind::Agent(AgentNode {
                    role: role.clone(),
                    model: model.clone(),
                    effort: *effort,
                    purpose: purpose.clone(),
                    instructions: instructions.clone(),
                    tools: ToolGrants { builtin: builtin.iter().copied().collect(), mcp: mcp.clone() },
                    limits: AgentLimits {
                        copies: copies.unwrap_or(1).max(1),
                        budget_per_task: *budget_per_task,
                        own_worktree: *own_worktree,
                        merge: *merge,
                        owns: Vec::new(),
                    },
                    ..Default::default()
                }),
            )
        }
        StepSpec::TeamLead { id, role, purpose, instructions, builtin, model, effort, mcp } => {
            if role.trim().is_empty() {
                return Err("team lead `role` cannot be empty.".into());
            }
            (
                id.as_deref(),
                "lead",
                String::new(),
                NodeKind::TeamLead(AgentNode {
                    role: role.clone(),
                    model: model.clone(),
                    effort: *effort,
                    purpose: purpose.clone(),
                    instructions: instructions.clone(),
                    tools: ToolGrants { builtin: builtin.iter().copied().collect(), mcp: mcp.clone() },
                    ..Default::default()
                }),
            )
        }
        StepSpec::RunTests { id, title, command, filter } => (
            id.as_deref(),
            "tests",
            title.clone(),
            NodeKind::RunTests { title: title.clone(), filter: filter.clone(), command: command.clone() },
        ),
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
    let nid = match explicit_id {
        Some(explicit) => ensure_unique_id(graph, explicit)?,
        None => next_node_id(graph, prefix),
    };
    let mut node = Node::new(nid.clone(), [0.0, 0.0], kind);
    node.name = name;
    graph.nodes.push(node);
    Ok(nid)
}

fn primary_exec_out_in(graph: &Graph, swarms: &std::collections::BTreeMap<SwarmId, Swarm>, from_id: &NodeId) -> Option<String> {
    let from_node = graph.node(from_id)?;
    let from_ports = ports::ports(&from_node.kind, swarms);
    let preferred = match &from_node.kind {
        // `RunTests`/`Build` fire `then` even on failure; default forward continuation is `yes`.
        NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. } => "yes",
        NodeKind::AskMeFirst { .. } => "approved",
        NodeKind::LoopUntil { .. } => "done",
        _ => "then",
    };
    from_ports
        .iter()
        .find(|p| p.dir == PortDir::Out && p.ty == PortType::Exec && p.id.as_str() == preferred)
        .or_else(|| from_ports.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Exec))
        .map(|p| p.id.as_str().to_owned())
}

/// Deterministically wire `from -> to`:
/// - For triggers/`SwarmInput` -> `Agent`/`TeamLead`/`Swarm`, wires BOTH `then -> start`
///   AND `task -> task` (avoiding startup deadlock when a retry wire also targets `start`).
/// - For `RunTests`/`Build`/`Branch`, uses `yes` (never `then`, which fires on failure).
/// - For `AskMeFirst`, uses `approved`.
/// - Connects compatible data ports when unambiguous.
fn wire_chain_in(
    graph: &mut Graph,
    swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
    from_id: &NodeId,
    to_id: &NodeId,
) -> Result<(), String> {
    let from_node = graph.node(from_id).ok_or_else(|| format!("missing node `{from_id}`"))?.clone();
    let to_node = graph.node(to_id).ok_or_else(|| format!("missing node `{to_id}`"))?.clone();

    let from_ports = ports::ports(&from_node.kind, swarms);
    let to_ports = ports::ports(&to_node.kind, swarms);

    // 1. Trigger / SwarmInput -> Agent / TeamLead / Swarm: wire BOTH `then -> start` and `task -> task`.
    if let (Some(out_w), Some(in_t)) = (
        from_ports.iter().find(|p| p.ty == PortType::Work && p.dir == PortDir::Out),
        to_ports.iter().find(|p| p.ty == PortType::Task && p.dir == PortDir::In),
    ) {
        if let (Some(out_e), Some(in_e)) = (
            from_ports.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Exec),
            to_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Exec),
        ) {
            let _ = connect_ports(graph, swarms, from_id, out_e.id.as_str(), to_id, in_e.id.as_str());
        }
        connect_ports(graph, swarms, from_id, out_w.id.as_str(), to_id, in_t.id.as_str())?;
        return Ok(());
    }

    // 2. Primary Exec -> Exec (`yes` on Branch/RunTests/Build, `approved` on AskMeFirst, `done` on LoopUntil, else `then`).
    if let Some(exec_out) = primary_exec_out_in(graph, swarms, from_id)
        && let Some(in_p) = to_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Exec)
    {
        connect_ports(graph, swarms, from_id, &exec_out, to_id, in_p.id.as_str())?;
    }

    // 3. Optional Data -> Data when unambiguous.
    if let Some(out_d) = preferred_data_out_in(graph, swarms, from_id, Some(&to_node.kind))
        && let Some(in_d) = to_ports.iter().find(|p| p.dir == PortDir::In && p.ty == PortType::Data)
    {
        let _ = connect_ports(graph, swarms, from_id, &out_d, to_id, in_d.id.as_str());
    }
    Ok(())
}

fn preferred_data_out_in(
    graph: &Graph,
    swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
    node_id: &NodeId,
    target_kind: Option<&NodeKind>,
) -> Option<String> {
    let node = graph.node(node_id)?;
    let ps = ports::ports(&node.kind, swarms);
    let prefs: &[&str] = match target_kind {
        Some(NodeKind::Branch { condition: Condition::Passed }) => &["passed", "result", "all", "output", "url"],
        _ => &["result", "all", "output", "passed", "url"],
    };
    for pref in prefs {
        if let Some(p) = ps.iter().find(|p| p.dir == PortDir::Out && p.ty == PortType::Data && p.id.as_str() == *pref) {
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
    if graph.wires.iter().any(|w| w.from == from && w.to == to) {
        return Ok(());
    }
    let kind = ports::connect(graph, swarms, &from, &to).map_err(|e| e.to_string())?;
    let wid = next_wire_id(graph);
    graph.wires.push(Wire::new(wid, kind, from, to));
    Ok(())
}

fn add_or_coalesce_consult(
    graph: &mut Graph,
    swarms: &std::collections::BTreeMap<SwarmId, Swarm>,
    from: &str,
    to: &str,
    purpose: &str,
    max: u8,
    both_ways: bool,
) -> Result<(), String> {
    let from_ref = PortRef { node: NodeId::new(from), port: PortId::new("talk") };
    let to_ref = PortRef { node: NodeId::new(to), port: PortId::new("talk") };
    // Always validate through `ports::connect` so typos or non-talkable nodes fail cleanly.
    let kind = ports::connect(graph, swarms, &from_ref, &to_ref).map_err(|e| e.to_string())?;
    if kind != WireKind::CanTalk {
        return Err(format!("`SetConsult`: `{from}` -> `{to}` is not a CanTalk wire."));
    }
    for w in &mut graph.wires {
        if w.kind == WireKind::CanTalk {
            if w.from.node.as_str() == from && w.to.node.as_str() == to {
                w.ask = Some(Ask { purpose: purpose.to_owned(), max: max.max(1), both_ways });
                return Ok(());
            }
            if w.from.node.as_str() == to && w.to.node.as_str() == from {
                w.ask = Some(Ask { purpose: purpose.to_owned(), max: max.max(1), both_ways: true });
                return Ok(());
            }
        }
    }
    let wid = next_wire_id(graph);
    let mut w = Wire::new(wid, WireKind::CanTalk, from_ref, to_ref);
    w.ask = Some(Ask { purpose: purpose.to_owned(), max: max.max(1), both_ways });
    graph.wires.push(w);
    Ok(())
}

fn next_swarm_id(flow: &Flow, prefix: &str) -> SwarmId {
    let mut n = 1usize;
    loop {
        let cand = SwarmId::new(format!("{prefix}_{n}"));
        if !flow.swarms.contains_key(&cand) {
            return cand;
        }
        n += 1;
    }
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

/// System prompt for AI Flow Authoring using `FlowOp` JSONL instead of raw `.dove-flow` JSON.
pub fn ops_system_prompt(known: &crate::answer::Known) -> String {
    format!(
        "You edit Dove flows using compact semantic FlowOp IR commands (JSONL), never raw coordinates or wire IDs.\n\
Answer with 1-2 plain sentences naming nodes by their role/name (never IDs), followed by a single ```jsonl block containing one JSON object per FlowOp (nothing after the fence).\n\
Every wire, port name, and canvas coordinate is derived automatically and verified statically.\n\n\
Available FlowOp objects (tagged by \"op\"):\n\
1. {{\"op\":\"reset\",\"keep_trigger\":true}}\n\
2. {{\"op\":\"build_pipeline\",\"after\":\"<optional node id>\",\"steps\":[<StepSpec>,...]}}\n\
3. {{\"op\":\"add_squad\",\"name\":\"<Squad Name>\",\"after\":\"<optional node id>\",\"wrap_in_swarm\":false,\"architect\":<StepSpec>,\"builders\":[<StepSpec>,...],\"consults\":[{{\"from\":\"<id>\",\"to\":\"<id>\",\"purpose\":\"...\",\"max\":3,\"both_ways\":true}}],\"integrator\":<StepSpec>,\"verify_gate\":<optional StepSpec>,\"max_retries\":3,\"approval\":<optional StepSpec>,\"report\":true}}\n\
   (Use add_squad for cohesive small teams like a 4-team engineering squad: builders automatically get isolated worktrees + patch merge + wired contracts + WaitForAll + retry loop.)\n\
4. {{\"op\":\"add_team\",\"name\":\"<Team Name>\",\"after\":\"<optional node id>\",\"lead\":<StepSpec>,\"members\":[<StepSpec>,...],\"consults\":[...]}}\n\
5. {{\"op\":\"add_fleet\",\"after\":\"<optional node id>\",\"squads\":[{{\"name\":\"...\",\"architect\":<StepSpec>,\"builders\":[...],\"integrator\":<StepSpec>,\"verify_gate\":<optional StepSpec>,\"max_retries\":2}}],\"synthesizer\":<StepSpec>,\"report\":true}}\n\
   (Composes 2..=64 isolated squads in a balanced parallel tree.)\n\
6. {{\"op\":\"fan_out_parallel\",\"after\":\"<node id>\",\"branches\":[[<StepSpec>,...],[<StepSpec>,...]],\"join_into\":\"<optional existing node id>\",\"consults\":[...]}}\n\
7. {{\"op\":\"add_retry_gate\",\"after\":\"<node id>\",\"condition\":{{\"kind\":\"passed\"}}|{{\"kind\":\"askModel\",\"question\":\"...\",\"model\":\"\"}}|{{\"kind\":\"field\",\"path\":\"...\",\"equals\":\"...\"}},\"back_to\":\"<node id>\",\"max\":3,\"next_step\":\"<optional node id>\"}}\n\
8. {{\"op\":\"update_node\",\"id\":\"<node id>\",\"scope\":null,\"patch\":{{\"role\":...,\"purpose\":...,\"instructions\":...,\"model\":...,\"effort\":...,\"builtin\":[...],\"own_worktree\":...,\"copies\":...,\"budget_per_task\":...,\"command\":...,\"question\":...,\"off\":...,\"push\":...,\"draft\":...}}}}\n\
9. {{\"op\":\"insert_between\",\"from\":\"<node id>\",\"to\":\"<node id>\",\"scope\":null,\"step\":<StepSpec>}}\n\
10. {{\"op\":\"set_consult\",\"from\":\"<node id>\",\"to\":\"<node id>\",\"scope\":null,\"purpose\":\"...\",\"max\":3,\"both_ways\":true}}\n\
11. {{\"op\":\"remove\",\"ids\":[\"<node id>\"],\"bridge\":true}}\n\n\
StepSpec variants (tagged by \"type\"):\n\
- {{\"type\":\"agent\",\"id\":\"<optional>\",\"role\":\"<Name>\",\"purpose\":\"<short purpose>\",\"instructions\":\"<concrete task>\",\"builtin\":[\"editFiles\",\"terminal\"],\"own_worktree\":true,\"copies\":1,\"model\":\"@worker\"}}\n\
- {{\"type\":\"team_lead\",\"id\":\"<optional>\",\"role\":\"<Name>\",\"instructions\":\"...\",\"builtin\":[],\"model\":\"@lead\"}}\n\
- {{\"type\":\"run_tests\",\"id\":\"<optional>\",\"title\":\"Run tests\",\"command\":\"cargo test\"}}\n\
- {{\"type\":\"build\",\"id\":\"<optional>\",\"title\":\"Build\",\"check_only\":false}}\n\
- {{\"type\":\"run_command\",\"id\":\"<optional>\",\"title\":\"Run shell\",\"command\":\"...\"}}\n\
- {{\"type\":\"ask_me_first\",\"id\":\"<optional>\",\"question\":\"Approve before proceeding?\"}}\n\
- {{\"type\":\"open_pull_request\",\"id\":\"<optional>\",\"title\":\"\",\"draft\":true}}\n\
- {{\"type\":\"commit\",\"id\":\"<optional>\",\"push\":false}}\n\
- {{\"type\":\"report_to_you\",\"id\":\"<optional>\"}}\n\n\
Rules: never invent coordinates or port names; use surgical ops (update_node, insert_between, set_consult, remove) when editing an existing flow; prefer \"copies\": N with \"own_worktree\": true on one agent over duplicating N identical workers; omit \"editFiles\" on a coordinating team_lead that delegates coding to child agents; give mutating agents builtin [\"editFiles\",\"terminal\"] and read-only planners/reviewers [].\n\n{}",
        known.describe()
    )
}

/// Layout-free user prompt for AI Flow Authoring using [`crate::answer::compact_semantic`].
pub fn ops_user_prompt(flow: &Flow, selected: &[String], request: &str) -> String {
    let mut prompt = format!("Current flow (layout-free semantic view):\n```json\n{}\n```\n", crate::answer::compact_semantic(flow));
    if !selected.is_empty() {
        prompt.push_str(&format!("\nSelected nodes: {}.\n", selected.join(", ")));
    }
    prompt.push_str(&format!("\nUser request: {request}"));
    prompt
}

/// Parse a model response containing prose + JSONL (or JSON array / pretty-printed
/// JSON objects) of [`FlowOp`]s.
pub fn parse_ops_response(raw: &str) -> Result<(String, Vec<FlowOp>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty response".into());
    }
    // Scan all fenced code blocks; prefer the last valid `jsonl`/`json` (or untagged) fence
    // so an earlier prose code fence doesn't shadow the actual FlowOps block.
    let fences = extract_fences(trimmed);
    if !fences.is_empty() {
        let mut last_err: Option<String> = None;
        // Prefer tagged `jsonl`/`json` blocks from last to first, then untagged blocks.
        let ordered = fences
            .iter()
            .rev()
            .filter(|f| matches!(f.lang.as_str(), "jsonl" | "json" | "ndjson"))
            .chain(fences.iter().rev().filter(|f| f.lang.is_empty()));
        for fence in ordered {
            match parse_ops_payload(trimmed[..fence.start].trim().to_owned(), fence.body) {
                Ok((prose, ops)) if !ops.is_empty() => return Ok((prose, ops)),
                Ok(_) => {}
                Err(err) => {
                    if last_err.is_none() {
                        last_err = Some(err);
                    }
                }
            }
        }
        if let Some(err) = last_err {
            return Err(err);
        }
        // Only non-JSON prose fences (or an empty JSONL fence) were present.
        if let Some(empty_json) = fences
            .iter()
            .rev()
            .find(|f| matches!(f.lang.as_str(), "jsonl" | "json" | "ndjson"))
            .or_else(|| fences.iter().rev().find(|f| f.lang.is_empty()))
        {
            return Ok((trimmed[..empty_json.start].trim().to_owned(), Vec::new()));
        }
        return Ok((trimmed.to_owned(), Vec::new()));
    }

    if let Some(first_json) = trimmed.lines().position(|l| l.trim_start().starts_with('{') || l.trim_start().starts_with('[')) {
        let lines: Vec<&str> = trimmed.lines().collect();
        let before = lines[..first_json].join("\n").trim().to_owned();
        let body = lines[first_json..].join("\n");
        return parse_ops_payload(before, &body);
    }
    Ok((trimmed.to_owned(), Vec::new()))
}

struct Fence<'a> {
    start: usize,
    lang: String,
    body: &'a str,
    closed: bool,
}

fn extract_fences(text: &str) -> Vec<Fence<'_>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while let Some(rel) = text[offset..].find("```") {
        let start = offset + rel;
        let after = &text[start + 3..];
        let header_end = after.find('\n').unwrap_or(after.len());
        let lang = after[..header_end].trim().to_ascii_lowercase();
        let body_start = start + 3 + (header_end + usize::from(header_end < after.len()));
        let rest = &text[body_start..];
        match rest.find("```") {
            Some(close_rel) => {
                out.push(Fence { start, lang, body: rest[..close_rel].trim(), closed: true });
                offset = body_start + close_rel + 3;
            }
            None => {
                out.push(Fence { start, lang, body: rest.trim(), closed: false });
                break;
            }
        }
    }
    out
}

fn ops_may_be_truncated(raw: &str) -> bool {
    let trimmed = raw.trim();
    let fences = extract_fences(trimmed);
    if !fences.is_empty() {
        let selected = fences
            .iter()
            .rev()
            .find(|f| matches!(f.lang.as_str(), "jsonl" | "json" | "ndjson"))
            .or_else(|| fences.iter().rev().find(|f| f.lang.is_empty()));
        return selected.is_none_or(|f| !f.closed);
    }
    true
}

fn parse_ops_payload(prose: String, payload: &str) -> Result<(String, Vec<FlowOp>), String> {
    // Strip full-line `//` comments while preserving multi-line pretty-printed JSON objects.
    let cleaned: String = payload.lines().filter(|line| !line.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let p = cleaned.trim();
    if p.is_empty() {
        return Ok((prose, Vec::new()));
    }
    if p.starts_with('[') {
        let mut stream = serde_json::Deserializer::from_str(p).into_iter::<Vec<FlowOp>>();
        let ops = match stream.next() {
            Some(Ok(ops)) => ops,
            Some(Err(e)) => return Err(format!("invalid FlowOp JSON array: {e}")),
            None => Vec::new(),
        };
        let tail = p[stream.byte_offset()..].trim_start();
        if tail.starts_with('{') || tail.starts_with('[') {
            return Err(format!("FlowOp #{} invalid: unexpected trailing JSON after array", ops.len() + 1));
        }
        return Ok((prose, ops));
    }
    // Stream-deserialize one or more JSON objects (supports single-line JSONL AND pretty-printed
    // multi-line objects, and tolerates trailing plain-text prose after valid ops).
    let mut stream = serde_json::Deserializer::from_str(p).into_iter::<FlowOp>();
    let mut ops = Vec::new();
    loop {
        let start_offset = stream.byte_offset();
        let Some(item) = stream.next() else { break };
        match item {
            Ok(op) => ops.push(op),
            Err(err) => {
                let tail = p[start_offset..].trim_start();
                if !ops.is_empty() && !tail.starts_with('{') && !tail.starts_with('[') {
                    break;
                }
                return Err(format!("FlowOp #{} invalid: {err}", ops.len() + 1));
            }
        }
    }
    Ok((prose, ops))
}

/// Multi-turn `FlowOp` build loop mirroring [`crate::answer::build`] with model/MCP
/// validation and repair.
pub fn build_ops<E>(
    prompt: String,
    before: &Flow,
    known: &crate::answer::Known,
    ask: impl FnMut(&[String]) -> Result<(String, bool), E>,
) -> Result<crate::answer::Answer, E> {
    build_ops_with_tries(prompt, before, known, crate::answer::TRIES, ask)
}

/// Same as [`build_ops`] with an explicit attempt cap (used when a fallback path follows).
pub fn build_ops_with_tries<E>(
    prompt: String,
    before: &Flow,
    known: &crate::answer::Known,
    max_tries: usize,
    mut ask: impl FnMut(&[String]) -> Result<(String, bool), E>,
) -> Result<crate::answer::Answer, E> {
    let max_tries = max_tries.max(1);
    let mut turns = vec![prompt];
    let mut best: Option<crate::answer::Answer> = None;
    for attempt in 0..max_tries {
        let (reply, cut_off) = ask(&turns)?;
        let parsed = parse_ops_response(&reply);
        match parsed {
            Ok((text, ops)) => {
                if ops.is_empty() {
                    let clean_text = crate::answer::without_ids(&text, &[before]);
                    if !cut_off {
                        return Ok(crate::answer::Answer { text: clean_text, flow: None, faults: Vec::new() });
                    }
                    let fault = crate::answer::cut();
                    let detail = fault.detail.clone();
                    if best.as_ref().is_none_or(|b| b.flow.is_none()) {
                        best = Some(crate::answer::Answer { text: clean_text, flow: None, faults: vec![fault] });
                    }
                    if attempt + 1 < max_tries {
                        turns.push(reply);
                        turns.push(format!("{detail} Output compact ```jsonl FlowOps (one JSON object per line)."));
                    }
                    continue;
                }
                if cut_off && ops_may_be_truncated(&reply) {
                    let clean_text = crate::answer::without_ids(&text, &[before]);
                    let fault = crate::answer::cut();
                    let detail = fault.detail.clone();
                    if best.as_ref().is_none_or(|b| b.flow.is_none()) {
                        best = Some(crate::answer::Answer { text: clean_text, flow: None, faults: vec![fault] });
                    }
                    if attempt + 1 < max_tries {
                        turns.push(reply);
                        turns.push(format!("{detail} Output compact ```jsonl FlowOps (one JSON object per line)."));
                    }
                    continue;
                }
                let mut candidate = before.clone();
                match apply_ops_incremental(&mut candidate, &ops) {
                    Ok(_) => {
                        let mut faults = crate::answer::check_models(&mut candidate, before, known);
                        faults.extend(crate::answer::check_servers(&mut candidate, before, known));
                        faults.extend(crate::answer::new_problems(before, &candidate));
                        let clean_text = crate::answer::without_ids(&text, &[before, &candidate]);
                        if faults.is_empty() {
                            return Ok(crate::answer::Answer { text: clean_text, flow: Some(candidate), faults: Vec::new() });
                        }
                        let msg = faults.iter().map(|f| f.detail.as_str()).collect::<Vec<_>>().join("; ");
                        best = Some(crate::answer::Answer { text: clean_text, flow: Some(candidate), faults });
                        if attempt + 1 < max_tries {
                            turns.push(reply);
                            turns.push(format!("Those FlowOps produced issues: {msg}. Output corrected ```jsonl FlowOps."));
                        }
                    }
                    Err(err) => {
                        let clean_text = crate::answer::without_ids(&text, &[before]);
                        if best.as_ref().is_none_or(|b| b.flow.is_none()) {
                            best = Some(crate::answer::Answer {
                                text: clean_text,
                                flow: None,
                                faults: vec![crate::answer::Fault { says: err.clone(), detail: err.clone() }],
                            });
                        }
                        if attempt + 1 < max_tries {
                            turns.push(reply);
                            turns.push(format!("FlowOp lowering failed: {err}. Output corrected ```jsonl FlowOps."));
                        }
                    }
                }
            }
            Err(err) => {
                let fault = if cut_off { crate::answer::cut() } else { crate::answer::Fault { says: err.clone(), detail: err.clone() } };
                let detail = fault.detail.clone();
                if best.as_ref().is_none_or(|b| b.flow.is_none()) {
                    best = Some(crate::answer::Answer { text: String::new(), flow: None, faults: vec![fault] });
                }
                if attempt + 1 < max_tries {
                    turns.push(reply);
                    turns
                        .push(format!("Could not parse FlowOp JSONL: {detail}. Output valid ```jsonl FlowOps (one JSON object per line)."));
                }
            }
        }
    }
    Ok(best.expect("asked at least once"))
}

#[cfg(test)]
mod ops_chain_tests {
    use super::*;
    use crate::model::FlowId;

    #[test]
    fn build_pipeline_without_after_chains_onto_dangling_wait_for_all() {
        let mut flow = Flow {
            id: FlowId::new("chain"),
            name: "Chain".into(),
            summary: String::new(),
            rev: 1,
            limits: Default::default(),
            talk: TalkMode::Wired,
            graph: Graph {
                nodes: vec![Node::new(NodeId::new("n1"), [0.0, 0.0], NodeKind::OnPrompt)],
                wires: Vec::new(),
                comments: Vec::new(),
            },
            swarms: Default::default(),
            template: None,
            guards: Vec::new(),
            origin: None,
        };
        let agent = |id: &str, role: &str, own_worktree: bool| StepSpec::Agent {
            id: Some(id.into()),
            role: role.into(),
            purpose: role.into(),
            instructions: role.into(),
            builtin: if own_worktree { vec![Builtin::EditFiles] } else { vec![] },
            own_worktree,
            model: "@worker".into(),
            effort: None,
            copies: None,
            budget_per_task: None,
            merge: None,
            mcp: Default::default(),
        };
        let report = apply_ops(
            &mut flow,
            &[
                FlowOp::BuildPipeline { after: Some("n1".into()), steps: vec![agent("planner", "Planner", false)] },
                FlowOp::FanOutParallel {
                    after: "planner".into(),
                    branches: vec![
                        vec![agent("b1", "Backend", true)],
                        vec![agent("b2", "Frontend", true)],
                        vec![agent("b3", "Docs", true)],
                    ],
                    join_into: None,
                    parallel_id: Some("par1".into()),
                    join_id: Some("join1".into()),
                    consults: vec![ConsultSpec {
                        from: "b1".into(),
                        to: "b2".into(),
                        purpose: "API contract".into(),
                        max: 3,
                        both_ways: true,
                    }],
                },
                // Omitting `after` MUST attach onto `join1`, NOT fork from `n1` (F14)!
                FlowOp::BuildPipeline {
                    after: None,
                    steps: vec![agent("rev", "Reviewer", false), StepSpec::ReportToYou { id: Some("rep".into()) }],
                },
            ],
        )
        .expect("chained ops lower cleanly");
        assert!(report.validation_errors.is_empty(), "expected 0 validation errors, got: {:?}", report.validation_errors);
        assert!(
            flow.graph.wires.iter().any(|w| w.from.node.as_str() == "join1" && w.to.node.as_str() == "rev"),
            "Reviewer must chain from dangling join1"
        );

        // FanOutParallel must reject lanes starting with a non-Task step instead of silently leaving them unwired.
        let mut bad = flow.clone();
        let err = apply_ops(
            &mut bad,
            &[
                FlowOp::Reset { keep_trigger: true },
                FlowOp::FanOutParallel {
                    after: "n1".into(),
                    branches: vec![
                        vec![StepSpec::RunCommand { id: Some("c1".into()), title: "Cmd1".into(), command: "echo 1".into() }],
                        vec![agent("b2", "Worker", true)],
                    ],
                    join_into: None,
                    parallel_id: None,
                    join_id: None,
                    consults: Vec::new(),
                },
            ],
        );
        assert!(err.is_err(), "FanOutParallel must fail loudly when lane 1 has no `task` port");
    }

    #[test]
    fn parse_ops_response_handles_multiline_prose_fences_and_build_ops_checks_known_and_cutoff() {
        // Earlier prose fence + pretty-printed multi-line JSONL objects in final jsonl fence.
        let reply = "Run ```bash\ncargo test\n``` after the step.\n```jsonl\n{\n  \"op\": \"update_node\",\n  \"id\": \"n1\",\n  \"patch\": { \"off\": false }\n}\n{\n  \"op\": \"remove\",\n  \"ids\": [\"x\"],\n  \"bridge\": false\n}\n```";
        let (prose, ops) = parse_ops_response(reply).expect("parses multi-line jsonl after prose fence");
        assert_eq!(ops.len(), 2);
        assert!(prose.contains("cargo test"));

        // Truncated reply with empty ops must fail rather than return `flow: Some(before)`.
        let blank = crate::templates::template("blank").expect("blank template");
        let known = crate::answer::Known {
            models: vec![crate::answer::KnownModel {
                selector: "anthropic/claude-opus-5-5".into(),
                name: "Opus 5.5".into(),
                provider: "Anthropic".into(),
            }],
            roles: vec![("worker".into(), "anthropic/claude-opus-5-5".into())],
            servers: Some(vec![("github".into(), vec!["create_pr".into()])]),
        };
        let cut_ans =
            build_ops_with_tries("add coder".into(), &blank, &known, 1, |_| Ok::<_, String>(("Adding a coder...\n".to_owned(), true)))
                .unwrap();
        assert!(cut_ans.flow.is_none(), "cut-off empty reply must not masquerade as valid flow");
        assert!(!cut_ans.faults.is_empty(), "cut-off empty reply must record a fault");

        // Unknown model in FlowOp must be caught via `Known`.
        let trig = blank.graph.nodes[0].id.as_str().to_owned();
        let bad_model = format!(
            "Added coder.\n```jsonl\n{{\"op\":\"build_pipeline\",\"after\":\"{trig}\",\"steps\":[{{\"type\":\"agent\",\"id\":\"c1\",\"role\":\"Coder\",\"instructions\":\"Code\",\"model\":\"bogus/no-such-model\"}}]}}\n```"
        );
        let bad_ans = build_ops_with_tries("add coder".into(), &blank, &known, 1, |_| Ok::<_, String>((bad_model.clone(), false))).unwrap();
        assert!(
            bad_ans.faults.iter().any(|f| f.detail.contains("bogus/no-such-model")),
            "build_ops must reject unknown models via Known: {:?}",
            bad_ans.faults
        );

        // Prose fence followed by an empty jsonl fence trims at the empty jsonl fence.
        let empty_after_prose = "Run ```bash\ncargo test\n``` first.\n```jsonl\n```";
        let (prose, ops) = parse_ops_response(empty_after_prose).expect("empty jsonl after prose fence");
        assert!(ops.is_empty());
        assert_eq!(prose, "Run ```bash\ncargo test\n``` first.");

        // Malformed, unknown, or truncated FlowOp #2+ MUST fail rather than silently dropping ops.
        let bad_second = "Editing.\n```jsonl\n{\"op\":\"remove\",\"ids\":[\"x\"],\"bridge\":false}\n{\"op\":\"bogus_op\"}\n```";
        assert!(parse_ops_response(bad_second).is_err(), "unknown FlowOp #2 must return Err");

        let truncated_second = "Editing.\n```jsonl\n{\"op\":\"remove\",\"ids\":[\"x\"],\"bridge\":false}\n{\"op\":\"remove\",\"ids\":";
        assert!(parse_ops_response(truncated_second).is_err(), "truncated FlowOp #2 must return Err");

        let trailing_array = "Editing.\n```json\n[{\"op\":\"remove\",\"ids\":[\"x\"],\"bridge\":false}]\n[{\"op\":\"remove\",\"ids\":[\"y\"],\"bridge\":false}]\n```";
        assert!(parse_ops_response(trailing_array).is_err(), "trailing array after JSON array must return Err");

        // Trailing non-JSON prose after valid ops still succeeds.
        let trailing_prose = "Editing.\n```jsonl\n{\"op\":\"remove\",\"ids\":[\"x\"],\"bridge\":false}\nDone!\n```";
        let (_, ops) = parse_ops_response(trailing_prose).expect("trailing prose after valid op");
        assert_eq!(ops.len(), 1);

        // `cut_off: true` inside an unclosed fence after a complete op #1 must be rejected/retried.
        let cut_between_lines = "Editing.\n```jsonl\n{\"op\":\"remove\",\"ids\":[\"x\"],\"bridge\":false}\n";
        let cut_multi =
            build_ops_with_tries("edit".into(), &blank, &known, 1, |_| Ok::<_, String>((cut_between_lines.to_owned(), true))).unwrap();
        assert!(cut_multi.flow.is_none(), "cut-off unclosed fence must not apply partial ops");
        assert!(!cut_multi.faults.is_empty(), "cut-off unclosed fence must record cut fault");
    }

    #[test]
    fn insert_between_respects_from_port_disambiguation() {
        let mut flow = Flow {
            id: FlowId::new("branch-insert"),
            name: "Branch insert".into(),
            summary: String::new(),
            rev: 1,
            limits: Default::default(),
            talk: TalkMode::Wired,
            graph: Graph {
                nodes: vec![
                    Node::new(NodeId::new("p"), [0.0, 0.0], NodeKind::OnPrompt),
                    Node::new(NodeId::new("chk"), [0.0, 0.0], NodeKind::Branch { condition: Condition::Passed }),
                    Node::new(
                        NodeId::new("rep"),
                        [0.0, 0.0],
                        NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always }),
                    ),
                ],
                wires: vec![
                    Wire::new(
                        WireId::new("w1"),
                        WireKind::RunsNext,
                        PortRef { node: NodeId::new("p"), port: PortId::new("then") },
                        PortRef { node: NodeId::new("chk"), port: PortId::new("check") },
                    ),
                    Wire::new(
                        WireId::new("w_yes"),
                        WireKind::RunsNext,
                        PortRef { node: NodeId::new("chk"), port: PortId::new("yes") },
                        PortRef { node: NodeId::new("rep"), port: PortId::new("report") },
                    ),
                    Wire::new(
                        WireId::new("w_no"),
                        WireKind::RunsNext,
                        PortRef { node: NodeId::new("chk"), port: PortId::new("no") },
                        PortRef { node: NodeId::new("rep"), port: PortId::new("report") },
                    ),
                ],
                comments: Vec::new(),
            },
            swarms: Default::default(),
            template: None,
            guards: Vec::new(),
            origin: None,
        };
        apply_ops(
            &mut flow,
            &[FlowOp::InsertBetween {
                from: "chk".into(),
                to: "rep".into(),
                from_port: Some("no".into()),
                scope: None,
                step: StepSpec::RunCommand { id: Some("notify".into()), title: "Notify".into(), command: "echo fail".into() },
            }],
        )
        .expect("InsertBetween with from_port succeeds");

        // `chk.yes -> rep` stays intact, while `chk.no` now routes through `notify`.
        assert!(
            flow.graph.wires.iter().any(|w| w.from.node.as_str() == "chk" && w.from.port.as_str() == "yes" && w.to.node.as_str() == "rep"),
            "yes wire must remain untouched"
        );
        assert!(
            flow.graph
                .wires
                .iter()
                .any(|w| w.from.node.as_str() == "chk" && w.from.port.as_str() == "no" && w.to.node.as_str() == "notify"),
            "no wire must route into inserted step"
        );
        assert!(
            !flow.graph.wires.iter().any(|w| w.from.node.as_str() == "chk" && w.from.port.as_str() == "no" && w.to.node.as_str() == "rep"),
            "direct chk.no -> rep wire must be replaced"
        );
    }
}
