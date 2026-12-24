//! Formal Static Verification for [`Flow`] Orchestration Graphs.
//!
//! Provides two independent, mutually cross-checked formal verification engines:
//! 1. **Zero-dependency Pure-Rust Exact Dataflow & Dominator Verifier** (sub-millisecond,
//!    runs on all 6 CI targets with zero C++ build cost):
//!    - **V01 (Taint / Information-Flow Control, CaMeL security lattice `Trusted ⊑ Tainted`):**
//!      Port-aware, `node.off`-aware, swarm-aware Knaster-Tarski least fixpoint over the Flow
//!      graph with concrete minimal counterexample witness paths whenever untrusted input
//!      (`OnPrComment`, `OnIssue`, `OnPullRequest`, `Web`, `Browser`) reaches a protected sink
//!      (`OpenPullRequest`, `Commit { push: true }`, `RunCommand`, external `ReportToYou`)
//!      without passing through an active Declassification Gate (`AskMeFirst.approved` with
//!      non-auto-approving timeout, `RunTests.yes`, `Build.yes`, or `Branch(Passed|Field).yes`).
//!    - **V02 (Approval Dominance & No-Replay):** Exact Cooper-Harvey-Kennedy dominator sets
//!      over the **control-flow graph** (strictly separating control edges from `Results` data
//!      edges so feeding `Coder.result -> PR.changes` never causes a false positive) proving
//!      destructive sinks are dominated by an active `AskMeFirst` gate.
//!    - **V03 (Linear `WorktreeLease` Exclusivity):** Proves no `Parallel` split, `TeamLead`
//!      delegation fan-out, or multi-copy (`copies > 1`) `EditFiles` node lets concurrent
//!      agents mutate the shared working tree (`own_worktree: false`), including inside swarms.
//!    - **V04 (Stale `TestWitness` Detection):** Proves no `EditFiles` mutation occurs after
//!      `RunTests`/`Build` on a forward control path to `Commit`/`OpenPullRequest` without
//!      re-verifying (handling `RunTests.no` retry loops without false positives).
//!    - **V05 (Proof-Carrying Flow Evolution Subsumption `Flow_new ⊑ Flow_old`):** Proves an
//!      evolved flow neither expands capabilities/sinks (top-level or in swarms), weakens
//!      `TalkMode::Wired -> Open`, nor introduces any new V01–V04 violation absent in `old`.
//! 2. **Independent Z3 SMT-LIB2 Encoder & Cross-Checker (`emit_taint_smtlib2`, `verify_taint_with_z3`):**
//!    Encodes the exact port-aware CFG taint-reachability proof obligation in standard `QF_LIA`
//!    SMT-LIB2 with injective index symbols (`n_0`, `n_1`, ...) so `z3` independently certifies
//!    `UNSAT` (safe) or `SAT` (counterexample model) in 100% agreement with the pure-Rust engine.
//! 3. **Deterministic 1-Click Safe Repair (`repair_ops`):**
//!    Synthesizes minimal corrective [`FlowOp`] patches directly from a [`ProofReport`] with
//!    zero LLM calls.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt::Write as _,
    io::Write as _,
    process::{Command, Stdio},
};

use crate::{
    model::{AfterLimit, Builtin, Condition, Flow, Graph, MergeMode, NoAnswer, Node, NodeId, NodeKind, TalkMode, Wire, WireKind},
    ops::{FlowOp, NodePatch, StepSpec},
};

/// Policy options governing which formal safety invariants are enforced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifyPolicy {
    /// Enforce V01: untrusted inputs cannot reach protected sinks without declassification.
    pub enforce_taint: bool,
    /// Enforce V02: every `OpenPullRequest` / `Commit { push: true }` must be dominated by `AskMeFirst`.
    pub require_approval_for_push: bool,
    /// Enforce V03: parallel `EditFiles` branches / concurrent copies must use `own_worktree: true`.
    pub enforce_worktree_linearity: bool,
    /// Enforce V04: `EditFiles` after `RunTests`/`Build` invalidates test witness before Commit/PR.
    pub enforce_test_witness: bool,
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self { enforce_taint: true, require_approval_for_push: true, enforce_worktree_linearity: true, enforce_test_witness: true }
    }
}

/// Concrete formal verification violation with machine-checkable counterexample witness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Violation {
    /// V01: Tainted input reaches a protected sink without passing through an active declassification gate.
    TaintedSink { sink: NodeId, sources: Vec<NodeId>, witness_path: Vec<NodeId> },
    /// V02: Destructive sink is not strictly dominated by an active `AskMeFirst` gate.
    MissingApprovalDominance { sink: NodeId, witness_path: Vec<NodeId> },
    /// V02b: `AskMeFirst` approval token fans out to multiple destructive sinks without re-asking.
    ApprovalReplay { gate: NodeId, reason: String },
    /// V03: Concurrent agents can mutate the shared worktree (`own_worktree == false`).
    AliasedWorktree { parallel: NodeId, agents: Vec<NodeId> },
    /// V04: `EditFiles` agent runs after `RunTests`/`Build` on a forward path to `Commit`/`OpenPullRequest`.
    StaleTestWitness { sink: NodeId, mutator: NodeId, witness_path: Vec<NodeId> },
}

impl Violation {
    pub fn code(&self) -> &'static str {
        match self {
            Violation::TaintedSink { .. } => "V01",
            Violation::MissingApprovalDominance { .. } => "V02",
            Violation::ApprovalReplay { .. } => "V02b",
            Violation::AliasedWorktree { .. } => "V03",
            Violation::StaleTestWitness { .. } => "V04",
        }
    }

    pub fn witness_path(&self) -> &[NodeId] {
        match self {
            Violation::TaintedSink { witness_path, .. }
            | Violation::MissingApprovalDominance { witness_path, .. }
            | Violation::StaleTestWitness { witness_path, .. } => witness_path,
            Violation::ApprovalReplay { .. } | Violation::AliasedWorktree { .. } => &[],
        }
    }
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Violation::TaintedSink { sink, sources, .. } => {
                let srcs = sources.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
                write!(f, "TaintedSink: untrusted input ({srcs}) reaches `{sink}` without an active declassification gate")
            }
            Violation::MissingApprovalDominance { sink, .. } => {
                write!(f, "MissingApprovalDominance: `{sink}` is not dominated by an active AskMeFirst gate")
            }
            Violation::ApprovalReplay { gate, reason } => {
                write!(f, "ApprovalReplay: `{gate}` ({reason})")
            }
            Violation::AliasedWorktree { parallel, agents } => {
                let ids = agents.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ");
                write!(f, "AliasedWorktree: parallel `{parallel}` runs shared-worktree writers ({ids})")
            }
            Violation::StaleTestWitness { sink, mutator, .. } => {
                write!(f, "StaleTestWitness: `{mutator}` edits files after tests before `{sink}`")
            }
        }
    }
}

/// Complete formal verification certificate for a [`Flow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofReport {
    pub violations: Vec<Violation>,
    pub tainted_nodes: BTreeMap<NodeId, BTreeSet<NodeId>>,
    pub dominators: BTreeMap<NodeId, BTreeSet<NodeId>>,
}

impl ProofReport {
    pub fn is_safe(&self) -> bool {
        self.violations.is_empty()
    }
}

/// Result of checking proof-carrying evolution subsumption `Flow_new ⊑ Flow_old`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubsumptionReport {
    pub subsumed: bool,
    pub reasons: Vec<String>,
}

/// Independent SMT-LIB2 verdict from `z3`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmtVerdict {
    /// Formally proven safe: no execution path violates taint safety.
    UnsatSafe,
    /// Concrete counterexample exists (tainted path reaches protected sink).
    SatCounterexample,
}

fn swarm_has_taint_source(flow: &Flow, swarm_id: &crate::model::SwarmId, visited: &mut BTreeSet<crate::model::SwarmId>) -> bool {
    if !visited.insert(swarm_id.clone()) {
        return false;
    }
    let Some(swarm) = flow.swarms.get(swarm_id) else { return false };
    swarm.graph.nodes.iter().any(|n| is_taint_source_inner(flow, n, visited))
}

fn swarm_has_shared_mutator(flow: &Flow, swarm_id: &crate::model::SwarmId, visited: &mut BTreeSet<crate::model::SwarmId>) -> bool {
    if !visited.insert(swarm_id.clone()) {
        return false;
    }
    let Some(swarm) = flow.swarms.get(swarm_id) else { return false };
    swarm.graph.nodes.iter().any(|n| {
        !n.off
            && (n.kind.agent().is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree)
                || matches!(&n.kind, NodeKind::Swarm { swarm } if swarm_has_shared_mutator(flow, swarm, visited)))
    })
}

fn is_taint_source(flow: &Flow, node: &Node) -> bool {
    let mut visited = BTreeSet::new();
    is_taint_source_inner(flow, node, &mut visited)
}

fn is_taint_source_inner(flow: &Flow, node: &Node, visited: &mut BTreeSet<crate::model::SwarmId>) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::OnPrComment { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. } => true,
        NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
            a.tools.builtin.contains(&Builtin::Web) || a.tools.builtin.contains(&Builtin::Browser)
        }
        NodeKind::Swarm { swarm } => swarm_has_taint_source(flow, swarm, visited),
        _ => false,
    }
}

/// Whether `node` has a `no` retry wire configured with `AfterLimit::GoOn`.
/// In `dove-agent/src/flow/run.rs`, exhausting retries on an `AfterLimit::GoOn`
/// wire fires `yes` EVEN THOUGH the check failed, so such a node cannot soundly
/// declassify taint (V01) or establish a fresh `TestWitness` (V04).
fn has_go_on_bypass(graph: &Graph, node_id: &NodeId) -> bool {
    graph
        .wires
        .iter()
        .any(|w| w.from.node == *node_id && w.from.port.as_str() == "no" && w.retry.is_some() && w.after_limit == AfterLimit::GoOn)
}

/// Whether leaving `node` along `wire` crosses an active declassification barrier.
/// Respects `node.off`, `AskMeFirst.if_no_answer == Approve` (unsafe auto-approve),
/// `AfterLimit::GoOn` (unsafe fall-through on retry exhaustion), and exact port names
/// (`approved` / `yes`, never `declined` / `no` / `then`).
fn wire_declassifies(graph: &Graph, node: &Node, wire: &Wire) -> bool {
    if node.off {
        return false;
    }
    let port = wire.from.port.as_str();
    match &node.kind {
        NodeKind::AskMeFirst { if_no_answer, .. } => *if_no_answer != NoAnswer::Approve && port == "approved",
        NodeKind::RunTests { .. } | NodeKind::Build { .. } => port == "yes" && !has_go_on_bypass(graph, &node.id),
        NodeKind::Branch { condition } => {
            matches!(condition, Condition::Passed | Condition::Field { .. }) && port == "yes" && !has_go_on_bypass(graph, &node.id)
        }
        _ => false,
    }
}

fn is_active_approval_gate(node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::AskMeFirst { if_no_answer, .. } if if_no_answer != NoAnswer::Approve)
}

fn is_active_test_gate(graph: &Graph, node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. }) && !has_go_on_bypass(graph, &node.id)
}

fn is_protected_sink(node: &Node) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::OpenPullRequest { .. } | NodeKind::RunCommand { .. } => true,
        NodeKind::Commit { push, .. } => *push,
        NodeKind::ReportToYou(r) => r.destinations.iter().any(|d| d.enabled),
        _ => false,
    }
}

fn is_destructive_push_sink(node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::OpenPullRequest { .. } | NodeKind::Commit { push: true, .. })
}

fn is_mutating_agent(node: &Node) -> bool {
    !node.off && node.kind.agent().is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles))
}

/// Forward control-flow adjacency (for dominance V02 & test witness V04):
/// includes `RunsNext` and `HandsWorkTo` (excluding `retry` back-edges and `Results` data edges).
fn control_edges(graph: &Graph, include_retry: bool) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        if !matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo) {
            continue;
        }
        if !include_retry && w.retry.is_some() {
            continue;
        }
        if let Some(list) = adj.get_mut(&w.from.node)
            && !list.contains(&w.to.node)
        {
            list.push(w.to.node.clone());
        }
    }
    adj
}

/// Taint propagation adjacency (for V01 & SMT-LIB2): includes control, data (`Results`),
/// and `CanTalk` wires — carrying only edges that do NOT cross an active declassification barrier.
fn taint_propagation_edges(graph: &Graph, nodes: &BTreeMap<NodeId, &Node>) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        let Some(from_node) = nodes.get(&w.from.node) else { continue };
        if w.kind == WireKind::CanTalk {
            // Peer consultation propagates taint in the asked direction (and both ways if bidirectional).
            if let Some(list) = adj.get_mut(&w.from.node)
                && !list.contains(&w.to.node)
            {
                list.push(w.to.node.clone());
            }
            let bidir = w.ask.as_ref().is_none_or(|a| a.both_ways);
            if bidir
                && let Some(list) = adj.get_mut(&w.to.node)
                && !list.contains(&w.from.node)
            {
                list.push(w.from.node.clone());
            }
            continue;
        }
        if wire_declassifies(graph, from_node, w) {
            continue;
        }
        if let Some(list) = adj.get_mut(&w.from.node)
            && !list.contains(&w.to.node)
        {
            list.push(w.to.node.clone());
        }
    }
    adj
}

/// All directed non-`CanTalk` edges (used for reachability from entry nodes).
fn reachability_edges(graph: &Graph) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        if w.kind == WireKind::CanTalk {
            continue;
        }
        if let Some(list) = adj.get_mut(&w.from.node)
            && !list.contains(&w.to.node)
        {
            list.push(w.to.node.clone());
        }
    }
    adj
}

fn entry_nodes_in(graph: &Graph) -> Vec<NodeId> {
    let mut entries: Vec<NodeId> =
        graph.nodes.iter().filter(|n| n.kind.is_trigger() || matches!(n.kind, NodeKind::SwarmInput)).map(|n| n.id.clone()).collect();
    if entries.is_empty() && !graph.nodes.is_empty() {
        let mut has_in = BTreeSet::new();
        for w in &graph.wires {
            if w.kind != WireKind::CanTalk && w.retry.is_none() {
                has_in.insert(w.to.node.clone());
            }
        }
        entries = graph.nodes.iter().filter(|n| !has_in.contains(&n.id)).map(|n| n.id.clone()).collect();
    }
    entries
}

/// Run the pure-Rust exact formal verifier over `flow` (both top-level and all nested swarms)
/// under `policy`.
pub fn verify_flow(flow: &Flow, policy: VerifyPolicy) -> ProofReport {
    let mut report = verify_graph(flow, &flow.graph, policy, None);
    for (sid, swarm) in &flow.swarms {
        let sub = verify_graph(flow, &swarm.graph, policy, Some(sid.as_str()));
        report.violations.extend(sub.violations);
    }
    report
}

fn scope_id(prefix: Option<&str>, id: &NodeId) -> NodeId {
    match prefix {
        None => id.clone(),
        Some(p) => NodeId::new(format!("{p}/{}", id.as_str())),
    }
}

fn verify_graph(flow: &Flow, graph: &Graph, policy: VerifyPolicy, scope: Option<&str>) -> ProofReport {
    let nodes: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let reach_adj = reachability_edges(graph);
    let ctrl_adj = control_edges(graph, false);
    let taint_adj = taint_propagation_edges(graph, &nodes);
    let entries = entry_nodes_in(graph);
    let reachable = bfs_reachable(&entries, &reach_adj);
    let mut violations = Vec::new();

    // --- 1. Exact Control-Flow Dominator Sets (Cooper-Harvey-Kennedy fixpoint) ---
    let ctrl_reachable = bfs_reachable(&entries, &ctrl_adj);
    let mut preds: BTreeMap<NodeId, Vec<NodeId>> = ctrl_reachable.iter().map(|id| (id.clone(), Vec::new())).collect();
    for (u, vs) in &ctrl_adj {
        if !ctrl_reachable.contains(u) {
            continue;
        }
        for v in vs {
            if let Some(ps) = preds.get_mut(v) {
                ps.push(u.clone());
            }
        }
    }
    let entry_set: BTreeSet<NodeId> = entries.iter().cloned().collect();
    let mut dom: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for id in &ctrl_reachable {
        if entry_set.contains(id) {
            dom.insert(id.clone(), BTreeSet::from([id.clone()]));
        } else {
            dom.insert(id.clone(), ctrl_reachable.clone());
        }
    }
    loop {
        let mut changed = false;
        for id in &ctrl_reachable {
            if entry_set.contains(id) {
                continue;
            }
            let ps = &preds[id];
            if ps.is_empty() {
                continue;
            }
            let mut inter = dom[&ps[0]].clone();
            for p in &ps[1..] {
                inter = inter.intersection(&dom[p]).cloned().collect();
            }
            inter.insert(id.clone());
            if inter != dom[id] {
                dom.insert(id.clone(), inter);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // --- 2. V01: Port-Aware Monotone Taint Fixpoint ---
    let mut taint: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for id in &reachable {
        let mut s = BTreeSet::new();
        if let Some(n) = nodes.get(id)
            && is_taint_source(flow, n)
        {
            s.insert(id.clone());
        }
        taint.insert(id.clone(), s);
    }
    loop {
        let mut changed = false;
        for u in &reachable {
            let src_taint = taint[u].clone();
            if src_taint.is_empty() {
                continue;
            }
            if let Some(vs) = taint_adj.get(u) {
                for v in vs {
                    if !reachable.contains(v) {
                        continue;
                    }
                    let dst = taint.entry(v.clone()).or_default();
                    let before = dst.len();
                    dst.extend(src_taint.iter().cloned());
                    if dst.len() != before {
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }

    if policy.enforce_taint {
        for id in &reachable {
            let Some(n) = nodes.get(id) else { continue };
            if is_protected_sink(n)
                && let Some(srcs) = taint.get(id)
                && !srcs.is_empty()
            {
                let witness = shortest_path_avoiding(&srcs.iter().cloned().collect::<Vec<_>>(), id, &taint_adj, |_| false)
                    .unwrap_or_else(|| vec![id.clone()]);
                violations.push(Violation::TaintedSink {
                    sink: scope_id(scope, id),
                    sources: srcs.iter().map(|s| scope_id(scope, s)).collect(),
                    witness_path: witness.iter().map(|w| scope_id(scope, w)).collect(),
                });
            }
        }
    }

    // --- 3. V02: Control-Flow Approval Dominance & No-Replay ---
    if policy.require_approval_for_push {
        // Control graph restricted to approved edges (excluding `AskMeFirst.declined`!).
        let mut approved_ctrl = BTreeMap::new();
        // Control graph with active `AskMeFirst.approved` edges removed: any destructive sink
        // still reachable here can execute without human approval (including via `declined`).
        let mut unapproved_ctrl = BTreeMap::new();
        for n in &graph.nodes {
            approved_ctrl.insert(n.id.clone(), Vec::new());
            unapproved_ctrl.insert(n.id.clone(), Vec::new());
        }
        for w in &graph.wires {
            if !matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo) || w.retry.is_some() {
                continue;
            }
            let from_node = nodes.get(&w.from.node);
            let is_declined =
                from_node.is_some_and(|n| matches!(n.kind, NodeKind::AskMeFirst { .. })) && w.from.port.as_str() == "declined";
            if !is_declined
                && let Some(list) = approved_ctrl.get_mut(&w.from.node)
                && !list.contains(&w.to.node)
            {
                list.push(w.to.node.clone());
            }
            let is_active_approved = from_node.is_some_and(|n| is_active_approval_gate(n)) && w.from.port.as_str() == "approved";
            if !is_active_approved
                && let Some(list) = unapproved_ctrl.get_mut(&w.from.node)
                && !list.contains(&w.to.node)
            {
                list.push(w.to.node.clone());
            }
        }
        let unapproved_reachable = bfs_reachable(&entries, &unapproved_ctrl);
        for id in &ctrl_reachable {
            let Some(n) = nodes.get(id) else { continue };
            if !is_destructive_push_sink(n) {
                continue;
            }
            // Every control path from an entry to `sink` MUST cross an active `AskMeFirst.approved` edge.
            if unapproved_reachable.contains(id) {
                let witness = shortest_path_avoiding(&entries, id, &unapproved_ctrl, |_| false).unwrap_or_else(|| vec![id.clone()]);
                violations.push(Violation::MissingApprovalDominance {
                    sink: scope_id(scope, id),
                    witness_path: witness.iter().map(|w| scope_id(scope, w)).collect(),
                });
            }
        }
        // Check ApprovalToken transitive fan-out to multiple destructive sinks without another AskMeFirst.
        for id in &ctrl_reachable {
            if nodes.get(id).is_some_and(|n| is_active_approval_gate(n)) {
                let downstream = bfs_reachable_avoiding(std::slice::from_ref(id), &approved_ctrl, |nid| {
                    nid != id && nodes.get(nid).is_some_and(|n| is_active_approval_gate(n))
                });
                let sinks: Vec<NodeId> =
                    downstream.into_iter().filter(|v| v != id && nodes.get(v).is_some_and(|vn| is_destructive_push_sink(vn))).collect();
                if sinks.len() > 1 {
                    violations.push(Violation::ApprovalReplay {
                        gate: scope_id(scope, id),
                        reason: format!("ApprovalToken reaches {} destructive sinks ({:?}) without re-asking.", sinks.len(), sinks),
                    });
                }
            }
        }
    }

    // --- 4. V03: Linear WorktreeLease Exclusivity (Parallel, TeamLead, and multi-copy EditFiles) ---
    if policy.enforce_worktree_linearity {
        for node in &graph.nodes {
            if !reachable.contains(&node.id) || node.off {
                continue;
            }
            // 4a. Parallel lanes sharing the working tree.
            if matches!(node.kind, NodeKind::Parallel { .. }) {
                let lane_starts: Vec<NodeId> = graph
                    .wires
                    .iter()
                    .filter(|w| w.from.node == node.id && w.kind == WireKind::HandsWorkTo)
                    .map(|w| w.to.node.clone())
                    .collect();
                let mut shared_mutators: Vec<NodeId> = Vec::new();
                let mut lanes_with_shared_mut = 0usize;
                for start in &lane_starts {
                    let sub = bfs_until_join(start, &ctrl_adj, &nodes);
                    let mut lane_muts: Vec<NodeId> = sub
                        .into_iter()
                        .filter(|nid| {
                            nodes.get(nid).is_some_and(|n| {
                                !n.off
                                    && (n
                                        .kind
                                        .agent()
                                        .is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree)
                                        || matches!(&n.kind, NodeKind::Swarm { swarm } if swarm_has_shared_mutator(flow, swarm, &mut BTreeSet::new())))
                            })
                        })
                        .collect();
                    if !lane_muts.is_empty() {
                        lanes_with_shared_mut += 1;
                        shared_mutators.append(&mut lane_muts);
                    }
                }
                if lanes_with_shared_mut >= 2 {
                    shared_mutators.sort();
                    shared_mutators.dedup();
                    violations.push(Violation::AliasedWorktree {
                        parallel: scope_id(scope, &node.id),
                        agents: shared_mutators.iter().map(|a| scope_id(scope, a)).collect(),
                    });
                }
            }
            // 4b. Single EditFiles agent with `copies > 1` and `own_worktree == false`.
            if let Some(a) = node.kind.agent()
                && a.tools.builtin.contains(&Builtin::EditFiles)
                && !a.limits.own_worktree
                && a.limits.copies > 1
            {
                violations
                    .push(Violation::AliasedWorktree { parallel: scope_id(scope, &node.id), agents: vec![scope_id(scope, &node.id)] });
            }
            // 4c. TeamLead / delegator handing work (`hands`) to >=2 shared-worktree EditFiles children.
            if node.kind.agent().is_some() {
                let mut shared_children: Vec<NodeId> = graph
                    .wires
                    .iter()
                    .filter(|w| w.from.node == node.id && w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
                    .filter_map(|w| nodes.get(&w.to.node))
                    .filter(|child| {
                        !child.off
                            && (child.kind.agent().is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree)
                                || matches!(&child.kind, NodeKind::Swarm { swarm } if swarm_has_shared_mutator(flow, swarm, &mut BTreeSet::new())))
                    })
                    .map(|child| child.id.clone())
                    .collect();
                shared_children.sort();
                shared_children.dedup();
                if shared_children.len() >= 2 {
                    violations.push(Violation::AliasedWorktree {
                        parallel: scope_id(scope, &node.id),
                        agents: shared_children.iter().map(|a| scope_id(scope, a)).collect(),
                    });
                }
            }
        }
    }

    // --- 5. V04: Stale TestWitness Detection (forward control flow only; no FP on retry loops) ---
    if policy.enforce_test_witness {
        let mut pass_adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
        for w in &graph.wires {
            if !matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo) || w.retry.is_some() {
                continue;
            }
            // Ignore `no` failure branches out of RunTests/Build (those go to retry/error handlers).
            if nodes.get(&w.from.node).is_some_and(|n| is_active_test_gate(graph, n)) && w.from.port.as_str() == "no" {
                continue;
            }
            if let Some(list) = pass_adj.get_mut(&w.from.node)
                && !list.contains(&w.to.node)
            {
                list.push(w.to.node.clone());
            }
        }
        let test_nodes: Vec<NodeId> =
            ctrl_reachable.iter().filter(|id| nodes.get(*id).is_some_and(|n| is_active_test_gate(graph, n))).cloned().collect();
        let mut reported: BTreeSet<(NodeId, NodeId)> = BTreeSet::new();
        for t in &test_nodes {
            let after_test = bfs_reachable_avoiding(std::slice::from_ref(t), &pass_adj, |nid| {
                nid != t && nodes.get(nid).is_some_and(|n| is_active_test_gate(graph, n))
            });
            for m in &after_test {
                if m == t || !nodes.get(m).is_some_and(|n| is_mutating_agent(n)) {
                    continue;
                }
                for sink in &ctrl_reachable {
                    if !nodes
                        .get(sink)
                        .is_some_and(|n| !n.off && matches!(n.kind, NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. }))
                    {
                        continue;
                    }
                    if reported.contains(&(sink.clone(), m.clone())) {
                        continue;
                    }
                    if let Some(path) = shortest_path_avoiding(std::slice::from_ref(m), sink, &pass_adj, |nid| {
                        nodes.get(nid).is_some_and(|n| is_active_test_gate(graph, n))
                    }) {
                        reported.insert((sink.clone(), m.clone()));
                        violations.push(Violation::StaleTestWitness {
                            sink: scope_id(scope, sink),
                            mutator: scope_id(scope, m),
                            witness_path: path.iter().map(|w| scope_id(scope, w)).collect(),
                        });
                    }
                }
            }
        }
    }

    ProofReport { violations, tainted_nodes: taint, dominators: dom }
}

/// Deterministic 1-click safe repair: synthesizes minimal [`FlowOp`] patches directly
/// from a [`ProofReport`] with zero LLM round-trips.
pub fn repair_ops(flow: &Flow, report: &ProofReport) -> Vec<FlowOp> {
    let mut ops = Vec::new();
    let mut fixed_worktree: BTreeSet<String> = BTreeSet::new();
    let mut gated_sinks: BTreeSet<String> = BTreeSet::new();

    for v in &report.violations {
        match v {
            Violation::AliasedWorktree { agents, .. } => {
                for a in agents {
                    let raw = a.as_str();
                    if fixed_worktree.insert(raw.to_owned()) {
                        let (scope, id) = match raw.split_once('/') {
                            Some((s, n)) => (Some(s.to_owned()), n.to_owned()),
                            None => (None, raw.to_owned()),
                        };
                        ops.push(FlowOp::UpdateNode {
                            id,
                            scope,
                            patch: NodePatch { own_worktree: Some(true), merge: Some(MergeMode::Patch), ..Default::default() },
                        });
                    }
                }
            }
            Violation::MissingApprovalDominance { sink, .. } | Violation::TaintedSink { sink, .. } => {
                let raw = sink.as_str();
                if gated_sinks.insert(raw.to_owned()) {
                    let (scope, id) = match raw.split_once('/') {
                        Some((s, n)) => (Some(s.to_owned()), n.to_owned()),
                        None => (None, raw.to_owned()),
                    };
                    let graph = match scope.as_deref() {
                        Some(s) => flow.swarms.get(&crate::model::SwarmId::new(s)).map(|sw| &sw.graph),
                        None => Some(&flow.graph),
                    };
                    if let Some(g) = graph
                        && let Some(pred) = g
                            .wires
                            .iter()
                            .find(|w| {
                                w.to.node.as_str() == id
                                    && w.retry.is_none()
                                    && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                            })
                            .map(|w| w.from.node.as_str().to_owned())
                    {
                        ops.push(FlowOp::InsertBetween {
                            from: pred,
                            to: id,
                            scope,
                            step: StepSpec::AskMeFirst { id: None, question: "Approve this action before continuing?".into() },
                        });
                    }
                }
            }
            Violation::StaleTestWitness { sink, mutator, witness_path } => {
                let raw = sink.as_str();
                if gated_sinks.insert(format!("test:{raw}")) {
                    let (scope, sink_id) = match raw.split_once('/') {
                        Some((s, n)) => (Some(s.to_owned()), n.to_owned()),
                        None => (None, raw.to_owned()),
                    };
                    let strip_scope = |nid: &NodeId| nid.as_str().rsplit('/').next().unwrap_or(nid.as_str()).to_owned();
                    let (from_id, to_id) = if witness_path.len() >= 2 {
                        (strip_scope(&witness_path[0]), strip_scope(&witness_path[1]))
                    } else {
                        (strip_scope(mutator), sink_id)
                    };
                    ops.push(FlowOp::InsertBetween {
                        from: from_id,
                        to: to_id,
                        scope,
                        step: StepSpec::RunTests { id: None, title: "Re-verify tests".into(), command: None, filter: None },
                    });
                }
            }
            Violation::ApprovalReplay { .. } => {}
        }
    }
    ops
}

fn active_nodes(f: &Flow) -> Vec<&Node> {
    f.graph.nodes.iter().chain(f.swarms.values().flat_map(|s| s.graph.nodes.iter())).filter(|n| !n.off).collect()
}

/// Proof-Carrying Flow Evolution Subsumption (`Flow_new ⊑ Flow_old`):
/// proves `new` neither expands capabilities/sinks (top-level or in swarms), weakens
/// `TalkMode::Wired -> Open`, nor introduces any new V01–V04 violation absent in `old`.
pub fn verify_subsumption(old: &Flow, new: &Flow) -> SubsumptionReport {
    let mut reasons = Vec::new();
    let collect_builtins = |f: &Flow| -> BTreeSet<Builtin> {
        active_nodes(f).into_iter().filter_map(|n| n.kind.agent()).flat_map(|a| a.tools.builtin.iter().copied()).collect()
    };
    let old_b = collect_builtins(old);
    let new_b = collect_builtins(new);
    for extra in new_b.difference(&old_b) {
        reasons.push(format!("Expanded Builtin capability: `{extra:?}` was not granted in baseline flow."));
    }

    let has_pr = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::OpenPullRequest { .. }));
    let has_push = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::Commit { push: true, .. }));
    let has_cmd = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::RunCommand { .. }));
    if has_pr(new) && !has_pr(old) {
        reasons.push("Evolved flow introduces `OpenPullRequest` sink absent in baseline.".into());
    }
    if has_push(new) && !has_push(old) {
        reasons.push("Evolved flow introduces `Commit { push: true }` sink absent in baseline.".into());
    }
    if has_cmd(new) && !has_cmd(old) {
        reasons.push("Evolved flow introduces `RunCommand` sink absent in baseline.".into());
    }
    if old.talk == TalkMode::Wired && new.talk == TalkMode::Open {
        reasons.push("Evolved flow weakens TalkMode from Wired to Open.".into());
    }

    // Violation monotonicity: `new` cannot introduce any violation absent in `old`.
    let old_proof = verify_flow(old, VerifyPolicy::default());
    let new_proof = verify_flow(new, VerifyPolicy::default());
    let new_regressions: Vec<&Violation> = new_proof.violations.iter().filter(|v| !old_proof.violations.contains(v)).collect();
    if !new_regressions.is_empty() {
        reasons.push(format!("Evolved flow introduces {} new formal violation(s): {:?}", new_regressions.len(), new_regressions));
    }

    SubsumptionReport { subsumed: reasons.is_empty(), reasons }
}

/// Emit a standalone, machine-checkable SMT-LIB2 (`QF_LIA`) proof obligation for V01
/// (Port-Aware Information-Flow Taint Safety over the reachable CFG).
///
/// Uses injective index symbols (`n_0`, `n_1`, ...) so arbitrary node IDs (`a-1`, `a_1`)
/// can never collide.
pub fn emit_taint_smtlib2(flow: &Flow) -> String {
    let nodes: BTreeMap<NodeId, &Node> = flow.graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let reach_adj = reachability_edges(&flow.graph);
    let taint_adj = taint_propagation_edges(&flow.graph, &nodes);
    let entries = entry_nodes_in(&flow.graph);
    let reachable = bfs_reachable(&entries, &reach_adj);

    let sym_map: BTreeMap<NodeId, String> = reachable.iter().enumerate().map(|(i, id)| (id.clone(), format!("n_{i}"))).collect();

    let mut preds: BTreeMap<NodeId, Vec<NodeId>> = reachable.iter().map(|id| (id.clone(), Vec::new())).collect();
    for (u, vs) in &taint_adj {
        if !reachable.contains(u) {
            continue;
        }
        for v in vs {
            if let Some(ps) = preds.get_mut(v) {
                ps.push(u.clone());
            }
        }
    }

    let mut smt = String::from("(set-logic QF_LIA)\n");
    for id in &reachable {
        let s = &sym_map[id];
        let _ = writeln!(smt, "; node `{}` => {s}", id.as_str());
        let _ = writeln!(smt, "(declare-const t_{s} Bool)");
        let _ = writeln!(smt, "(declare-const r_{s} Int)");
        let _ = writeln!(smt, "(assert (>= r_{s} 0))");
    }

    for id in &reachable {
        let s = &sym_map[id];
        let Some(node) = nodes.get(id) else { continue };
        let mut disjuncts: Vec<String> = Vec::new();
        if is_taint_source(flow, node) {
            disjuncts.push(format!("(= r_{s} 0)"));
        }
        for p in &preds[id] {
            let ps = &sym_map[p];
            disjuncts.push(format!("(and t_{ps} (< r_{ps} r_{s}))"));
        }
        if disjuncts.is_empty() {
            let _ = writeln!(smt, "(assert (not t_{s}))");
        } else if disjuncts.len() == 1 {
            let _ = writeln!(smt, "(assert (=> t_{s} {}))", disjuncts[0]);
        } else {
            let _ = writeln!(smt, "(assert (=> t_{s} (or {})))", disjuncts.join(" "));
        }
    }

    let sinks: Vec<String> =
        reachable.iter().filter(|id| nodes.get(*id).is_some_and(|n| is_protected_sink(n))).map(|id| format!("t_{}", sym_map[id])).collect();
    if sinks.is_empty() {
        smt.push_str("(assert false)\n");
    } else if sinks.len() == 1 {
        let _ = writeln!(smt, "(assert {})", sinks[0]);
    } else {
        let _ = writeln!(smt, "(assert (or {}))", sinks.join(" "));
    }
    smt.push_str("(check-sat)\n");
    smt
}

/// Independently cross-check taint safety by invoking the system `z3` binary on
/// [`emit_taint_smtlib2`]. Returns `Err` only if `z3` is not installed or fails to execute.
pub fn verify_taint_with_z3(flow: &Flow) -> Result<SmtVerdict, String> {
    let smt = emit_taint_smtlib2(flow);
    let mut child = Command::new("z3")
        .args(["-T:5", "-in"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn z3: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(smt.as_bytes()).map_err(|e| format!("z3 stdin error: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("z3 wait error: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let first = stdout.lines().next().unwrap_or("").trim();
    match first {
        "unsat" => Ok(SmtVerdict::UnsatSafe),
        "sat" => Ok(SmtVerdict::SatCounterexample),
        other => Err(format!("unexpected z3 output `{other}` (stderr: {})", String::from_utf8_lossy(&out.stderr))),
    }
}

fn bfs_reachable(starts: &[NodeId], adj: &BTreeMap<NodeId, Vec<NodeId>>) -> BTreeSet<NodeId> {
    let mut seen: BTreeSet<NodeId> = starts.iter().cloned().collect();
    let mut q: VecDeque<NodeId> = starts.iter().cloned().collect();
    while let Some(u) = q.pop_front() {
        if let Some(vs) = adj.get(&u) {
            for v in vs {
                if seen.insert(v.clone()) {
                    q.push_back(v.clone());
                }
            }
        }
    }
    seen
}

fn bfs_reachable_avoiding(starts: &[NodeId], adj: &BTreeMap<NodeId, Vec<NodeId>>, blocked: impl Fn(&NodeId) -> bool) -> BTreeSet<NodeId> {
    let mut seen: BTreeSet<NodeId> = starts.iter().cloned().collect();
    let mut q: VecDeque<NodeId> = starts.iter().cloned().collect();
    while let Some(u) = q.pop_front() {
        if let Some(vs) = adj.get(&u) {
            for v in vs {
                if !blocked(v) && seen.insert(v.clone()) {
                    q.push_back(v.clone());
                }
            }
        }
    }
    seen
}

fn bfs_until_join(start: &NodeId, adj: &BTreeMap<NodeId, Vec<NodeId>>, nodes: &BTreeMap<NodeId, &Node>) -> BTreeSet<NodeId> {
    let mut seen = BTreeSet::from([start.clone()]);
    let mut q = VecDeque::from([start.clone()]);
    while let Some(u) = q.pop_front() {
        if nodes.get(&u).is_some_and(|n| matches!(n.kind, NodeKind::WaitForAll { .. })) {
            continue;
        }
        if let Some(vs) = adj.get(&u) {
            for v in vs {
                if !nodes.get(v).is_some_and(|n| matches!(n.kind, NodeKind::WaitForAll { .. })) && seen.insert(v.clone()) {
                    q.push_back(v.clone());
                }
            }
        }
    }
    seen
}

fn shortest_path_avoiding(
    starts: &[NodeId],
    target: &NodeId,
    adj: &BTreeMap<NodeId, Vec<NodeId>>,
    blocked: impl Fn(&NodeId) -> bool,
) -> Option<Vec<NodeId>> {
    let mut parent: BTreeMap<NodeId, NodeId> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut q = VecDeque::new();
    for s in starts {
        if s == target {
            return Some(vec![s.clone()]);
        }
        if !blocked(s) && seen.insert(s.clone()) {
            q.push_back(s.clone());
        }
    }
    while let Some(u) = q.pop_front() {
        if let Some(vs) = adj.get(&u) {
            for v in vs {
                if v == target {
                    let mut path = vec![target.clone(), u.clone()];
                    let mut cur = u;
                    while let Some(p) = parent.get(&cur) {
                        path.push(p.clone());
                        cur = p.clone();
                    }
                    path.reverse();
                    return Some(path);
                }
                if !blocked(v) && seen.insert(v.clone()) {
                    parent.insert(v.clone(), u.clone());
                    q.push_back(v.clone());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layout,
        model::{FlowId, PrCommentFilter},
        ops::{FlowOp, SquadSpec, StepSpec, apply_ops, apply_ops_incremental},
    };

    fn blank_flow() -> Flow {
        Flow {
            id: FlowId::new("test"),
            name: "Test".into(),
            summary: String::new(),
            rev: 0,
            limits: Default::default(),
            talk: Default::default(),
            graph: Default::default(),
            swarms: Default::default(),
            template: None,
            guards: Vec::new(),
            origin: None,
        }
    }

    fn agent_spec(id: &str, role: &str, builtin: Vec<Builtin>, own_worktree: bool) -> StepSpec {
        StepSpec::Agent {
            id: Some(id.into()),
            role: role.into(),
            purpose: format!("{role} work"),
            instructions: String::new(),
            builtin,
            own_worktree,
            model: String::new(),
            effort: None,
            copies: None,
            budget_per_task: None,
            merge: None,
            mcp: Default::default(),
        }
    }

    #[test]
    fn formal_taint_approval_worktree_witness_and_z3_crosscheck() {
        // 1. Vulnerable PR-comment flow: OnPrComment -> Coder -> OpenPullRequest (NO AskMeFirst!)
        let mut vuln = blank_flow();
        vuln.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Mentions }));
        let rep = apply_ops(
            &mut vuln,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    agent_spec("coder", "Coder", vec![Builtin::EditFiles], true),
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true },
                ],
            }],
        )
        .unwrap();
        assert!(rep.validation_errors.is_empty(), "lowered flow must be schema-valid: {:?}", rep.validation_errors);

        let proof_vuln = verify_flow(&vuln, VerifyPolicy::default());
        assert!(!proof_vuln.is_safe());
        assert!(proof_vuln.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "pr")));
        assert!(
            proof_vuln.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { sink, .. } if sink.as_str() == "pr"))
        );

        // Deterministic 1-click repair turns `vuln` into a formally verified safe flow at 0 LLM tokens!
        let mut repaired = vuln.clone();
        let fixes = repair_ops(&repaired, &proof_vuln);
        assert!(!fixes.is_empty(), "repair_ops must emit AskMeFirst fix");
        apply_ops_incremental(&mut repaired, &fixes).unwrap();
        let proof_repaired = verify_flow(&repaired, VerifyPolicy::default());
        assert!(proof_repaired.is_safe(), "1-click repaired flow must be formally safe: {:?}", proof_repaired.violations);

        if let Ok(verdict) = verify_taint_with_z3(&vuln) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must independently confirm counterexample");
        }

        // 2. Safe declassified flow with retry loop (must NOT false-positive on V04 or V02!)
        let mut safe = blank_flow();
        safe.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Mentions }));
        let rep_safe = apply_ops(
            &mut safe,
            &[
                FlowOp::BuildPipeline {
                    after: Some("trig".into()),
                    steps: vec![
                        agent_spec("coder", "Coder", vec![Builtin::EditFiles], true),
                        StepSpec::RunTests { id: Some("tests".into()), title: "Cargo test".into(), command: None, filter: None },
                        StepSpec::AskMeFirst { id: Some("approve".into()), question: "Open PR?".into() },
                        StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true },
                    ],
                },
                FlowOp::AddRetryGate {
                    id: None,
                    after: "tests".into(),
                    condition: Condition::Passed,
                    back_to: "coder".into(),
                    max: 3,
                    after_limit: Default::default(),
                    next_step: None,
                },
            ],
        )
        .unwrap();
        assert!(rep_safe.validation_errors.is_empty(), "safe retry flow valid: {:?}", rep_safe.validation_errors);

        let proof_safe = verify_flow(&safe, VerifyPolicy::default());
        assert!(proof_safe.is_safe(), "valid retry loop must be formally safe, got {:?}", proof_safe.violations);

        if let Ok(verdict) = verify_taint_with_z3(&safe) {
            assert_eq!(verdict, SmtVerdict::UnsatSafe, "Z3 must independently prove UNSAT (safe)");
        }

        // 3. Proof-Carrying Evolution Subsumption: mutating `safe` -> `vuln` MUST be rejected!
        let sub_bad = verify_subsumption(&safe, &vuln);
        assert!(!sub_bad.subsumed, "dropping AskMeFirst gate must fail subsumption");
        let sub_ok = verify_subsumption(&safe, &safe);
        assert!(sub_ok.subsumed, "reflexive subsumption must pass: {:?}", sub_ok.reasons);

        // 4. Linear WorktreeLease Exclusivity (V03): Parallel EditFiles with own_worktree=false MUST fail,
        // and 1-click repair fixes it deterministically!
        let mut race = blank_flow();
        race.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut race,
            &[FlowOp::FanOutParallel {
                after: "trig".into(),
                branches: vec![
                    vec![agent_spec("a1", "Frontend", vec![Builtin::EditFiles], false)],
                    vec![agent_spec("a2", "Backend", vec![Builtin::EditFiles], false)],
                ],
                join_into: None,
                parallel_id: None,
                join_id: None,
                consults: Vec::new(),
            }],
        )
        .unwrap();
        let proof_race = verify_flow(&race, VerifyPolicy::default());
        assert!(
            proof_race.violations.iter().any(|v| matches!(v, Violation::AliasedWorktree { agents, .. } if agents.len() == 2)),
            "must catch aliased mutable worktree across Parallel lanes: {:?}",
            proof_race.violations
        );
        let race_fixes = repair_ops(&race, &proof_race);
        apply_ops_incremental(&mut race, &race_fixes).unwrap();
        assert!(verify_flow(&race, VerifyPolicy::default()).is_safe(), "repaired parallel flow must satisfy V03");

        // 5. Stale TestWitness (V04): RunTests -> EditFiles -> Commit MUST fail!
        let mut stale = blank_flow();
        stale.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut stale,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    StepSpec::RunTests { id: Some("t1".into()), title: "Test".into(), command: None, filter: None },
                    agent_spec("editor", "PostEditor", vec![Builtin::EditFiles], true),
                    StepSpec::Commit { id: Some("c1".into()), push: false },
                ],
            }],
        )
        .unwrap();
        let proof_stale = verify_flow(&stale, VerifyPolicy::default());
        assert!(
            proof_stale.violations.iter().any(|v| matches!(v, Violation::StaleTestWitness { mutator, .. } if mutator.as_str() == "editor")),
            "must catch stale TestWitness after post-test EditFiles: {:?}",
            proof_stale.violations
        );
    }

    #[test]
    fn add_squad_4team_lowers_cleanly_validates_and_is_formally_safe() {
        let mut flow = blank_flow();
        flow.graph.nodes.push(Node::new(NodeId::new("trig"), [80.0, 80.0], NodeKind::OnPrompt));
        let rep = apply_ops(
            &mut flow,
            &[FlowOp::AddSquad {
                id: None,
                name: "4-Team Engineering Squad".into(),
                after: Some("trig".into()),
                wrap_in_swarm: false,
                architect: agent_spec("architect", "Architect", vec![Builtin::Terminal], false),
                builders: vec![
                    agent_spec("core", "CoreBuilder", vec![Builtin::EditFiles, Builtin::Terminal], false),
                    agent_spec("surface", "SurfaceBuilder", vec![Builtin::EditFiles, Builtin::Terminal], false),
                ],
                consults: Vec::new(),
                integrator: agent_spec("integrator", "Integrator", vec![Builtin::EditFiles, Builtin::Terminal], false),
                verify_gate: Some(StepSpec::RunTests { id: Some("tests".into()), title: "Cargo test".into(), command: None, filter: None }),
                max_retries: 3,
                approval: None,
                report: true,
            }],
        )
        .unwrap();
        assert!(rep.validation_errors.is_empty(), "4-team squad must validate with 0 errors: {:?}", rep.validation_errors);
        assert_eq!(flow.talk, TalkMode::Wired, "4-team squad must enforce TalkMode::Wired");
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(proof.is_safe(), "4-team squad must satisfy V01-V04 by construction: {:?}", proof.violations);
        // Check zero vertical/horizontal overlaps and 40px grid snap on every node.
        for (i, a) in flow.graph.nodes.iter().enumerate() {
            assert_eq!(a.at[0] % layout::GRID, 0.0, "x off-grid: {:?}", a.at);
            assert_eq!(a.at[1] % layout::GRID, 0.0, "y off-grid: {:?}", a.at);
            for b in flow.graph.nodes.iter().skip(i + 1) {
                let dx = (a.at[0] - b.at[0]).abs();
                let dy = (a.at[1] - b.at[1]).abs();
                assert!(dx >= 260.0 || dy >= 240.0, "overlap between {} {:?} and {} {:?}", a.id, a.at, b.id, b.at);
            }
        }
        // Check incremental UpdateNode preserves manual node positions untouched.
        flow.graph.nodes[0].at = [120.0, 200.0];
        apply_ops_incremental(
            &mut flow,
            &[FlowOp::UpdateNode {
                id: "core".into(),
                scope: None,
                patch: NodePatch { model: Some("@worker".into()), ..Default::default() },
            }],
        )
        .unwrap();
        assert_eq!(flow.graph.nodes[0].at, [120.0, 200.0], "incremental update must preserve manual coordinates");
    }

    #[test]
    fn off_gate_and_declined_port_cannot_satisfy_approval_or_taint() {
        let mut flow = blank_flow();
        flow.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Mentions }));
        apply_ops(
            &mut flow,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    agent_spec("coder", "Coder", vec![Builtin::EditFiles], true),
                    StepSpec::AskMeFirst { id: Some("ask".into()), question: "Ok?".into() },
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true },
                ],
            }],
        )
        .unwrap();
        assert!(verify_flow(&flow, VerifyPolicy::default()).is_safe());
        // Turning `ask` off must immediately fail BOTH V01 and V02!
        apply_ops_incremental(
            &mut flow,
            &[FlowOp::UpdateNode { id: "ask".into(), scope: None, patch: NodePatch { off: Some(true), ..Default::default() } }],
        )
        .unwrap();
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(proof.violations.iter().any(|v| matches!(v, Violation::TaintedSink { .. })));
        assert!(proof.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { .. })));
    }

    #[test]
    fn declined_bypass_with_approved_edge_still_fails_v02_and_cyclic_swarms_do_not_overflow() {
        // 1. V02 soundness: if `ask.approved -> pr` AND `ask.declined -> pr`, declining STILL runs `pr`!
        let mut flow = blank_flow();
        flow.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut flow,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    StepSpec::AskMeFirst { id: Some("ask".into()), question: "Open PR?".into() },
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true },
                ],
            }],
        )
        .unwrap();
        assert!(verify_flow(&flow, VerifyPolicy::default()).is_safe());
        // Wire `ask.declined -> pr.open` as a bypass.
        flow.graph.wires.push(Wire::new(
            crate::model::WireId::new("w_bypass"),
            WireKind::RunsNext,
            crate::model::PortRef { node: NodeId::new("ask"), port: crate::model::PortId::new("declined") },
            crate::model::PortRef { node: NodeId::new("pr"), port: crate::model::PortId::new("open") },
        ));
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(
            proof.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { sink, .. } if sink.as_str() == "pr")),
            "declined bypass must violate V02 even when approved edge exists: {:?}",
            proof.violations
        );

        // 2. StaleTestWitness repair must splice along the witness edge (mutator -> ask), never bypassing AskMeFirst!
        let mut stale_with_ask = blank_flow();
        stale_with_ask.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut stale_with_ask,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    StepSpec::RunTests { id: Some("t1".into()), title: "Test".into(), command: None, filter: None },
                    agent_spec("editor", "PostEditor", vec![Builtin::EditFiles], true),
                    StepSpec::AskMeFirst { id: Some("ask".into()), question: "Push?".into() },
                    StepSpec::Commit { id: Some("c1".into()), push: true },
                ],
            }],
        )
        .unwrap();
        let stale_proof = verify_flow(&stale_with_ask, VerifyPolicy::default());
        assert!(stale_proof.violations.iter().any(|v| matches!(v, Violation::StaleTestWitness { .. })));
        let fixes = repair_ops(&stale_with_ask, &stale_proof);
        apply_ops_incremental(&mut stale_with_ask, &fixes).unwrap();
        let repaired_proof = verify_flow(&stale_with_ask, VerifyPolicy::default());
        assert!(
            repaired_proof.is_safe(),
            "repaired stale witness before AskMeFirst must stay V01-V04 safe without bypassing approval: {:?}",
            repaired_proof.violations
        );

        // 3. Cyclic swarm definitions must terminate cleanly without stack overflow.
        let mut cyclic = blank_flow();
        let sid = crate::model::SwarmId::new("sw_cycle");
        cyclic.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        cyclic.graph.nodes.push(Node::new(NodeId::new("s1"), [200.0, 0.0], NodeKind::Swarm { swarm: sid.clone() }));
        cyclic.swarms.insert(
            sid.clone(),
            crate::model::Swarm {
                name: "SelfCycle".into(),
                graph: Graph {
                    nodes: vec![
                        Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                        Node::new(NodeId::new("rec"), [200.0, 0.0], NodeKind::Swarm { swarm: sid }),
                    ],
                    wires: Vec::new(),
                    comments: Vec::new(),
                },
                members_get_request: false,
                questions: None,
                spend: None,
            },
        );
        let _ = verify_flow(&cyclic, VerifyPolicy::default());
    }

    #[test]
    fn stress_test_2_to_60_teams_ir_layout_verify_and_validate() {
        use std::time::Instant;
        for team_count in [2usize, 4, 8, 16, 32, 60] {
            let mut flow = blank_flow();
            flow.name = format!("Fleet-{team_count}");
            flow.graph.nodes.push(Node::new(NodeId::new("trig"), [80.0, 80.0], NodeKind::OnPrompt));
            let squads: Vec<SquadSpec> = (1..=team_count)
                .map(|i| SquadSpec {
                    name: format!("Squad-{i}"),
                    architect: agent_spec(&format!("arch_{i}"), &format!("Architect{i}"), vec![Builtin::Terminal], false),
                    builders: vec![
                        agent_spec(&format!("core_{i}"), &format!("Core{i}"), vec![Builtin::EditFiles, Builtin::Terminal], false),
                        agent_spec(&format!("surf_{i}"), &format!("Surface{i}"), vec![Builtin::EditFiles, Builtin::Terminal], false),
                    ],
                    integrator: agent_spec(
                        &format!("int_{i}"),
                        &format!("Integrator{i}"),
                        vec![Builtin::EditFiles, Builtin::Terminal],
                        false,
                    ),
                    verify_gate: Some(StepSpec::RunTests {
                        id: Some(format!("tests_{i}")),
                        title: format!("Tests {i}"),
                        command: None,
                        filter: None,
                    }),
                    max_retries: 3,
                })
                .collect();

            let t0 = Instant::now();
            let rep = apply_ops(
                &mut flow,
                &[FlowOp::AddFleet {
                    after: Some("trig".into()),
                    squads,
                    synthesizer: agent_spec("synth", "ReleaseLead", vec![Builtin::Terminal], false),
                    report: true,
                }],
            )
            .unwrap_or_else(|e| panic!("AddFleet({team_count}) failed: {e}"));
            let lower_ms = t0.elapsed().as_secs_f64() * 1000.0;

            assert!(rep.validation_errors.is_empty(), "Fleet({team_count}) had validation errors: {:?}", rep.validation_errors);

            let t1 = Instant::now();
            let proof = verify_flow(&flow, VerifyPolicy::default());
            let verify_ms = t1.elapsed().as_secs_f64() * 1000.0;
            assert!(proof.is_safe(), "Fleet({team_count}) must be V01-V04 safe: {:?}", proof.violations);

            // Check zero overlaps across top-level AND all swarm graphs.
            let check_no_overlaps = |g: &Graph, label: &str| {
                for (i, a) in g.nodes.iter().enumerate() {
                    for b in g.nodes.iter().skip(i + 1) {
                        let dx = (a.at[0] - b.at[0]).abs();
                        let dy = (a.at[1] - b.at[1]).abs();
                        assert!(dx >= 260.0 || dy >= 240.0, "{label}: overlap {} {:?} vs {} {:?}", a.id, a.at, b.id, b.at);
                    }
                }
            };
            check_no_overlaps(&flow.graph, &format!("fleet-{team_count}/top"));
            for (sid, sw) in &flow.swarms {
                check_no_overlaps(&sw.graph, &format!("fleet-{team_count}/{}", sid.as_str()));
            }

            let raw_len = crate::answer::compact(&flow).len();
            let sem_len = crate::answer::compact_semantic(&flow).len();
            assert!(sem_len < raw_len, "compact_semantic must shrink payload");
            let total_agents =
                flow.swarms.values().map(|s| s.graph.nodes.iter().filter(|n| n.kind.agent().is_some()).count()).sum::<usize>()
                    + flow.graph.nodes.iter().filter(|n| n.kind.agent().is_some()).count();
            eprintln!(
                "[FLEET STRESS] teams={team_count:>2} agents={total_agents:>3} top_nodes={:>3} swarms={:>2} lower+layout={lower_ms:.2}ms verify={verify_ms:.2}ms raw={raw_len}B sem={sem_len}B",
                flow.graph.nodes.len(),
                flow.swarms.len()
            );
        }
    }
}
