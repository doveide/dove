//! Formal Static Verification for [`Flow`] Orchestration Graphs.
//!
//! Provides two independent, mutually cross-checked formal verification engines:
//! 1. **Zero-dependency Pure-Rust Exact Dataflow & Dominator Verifier** (sub-millisecond,
//!    runs on all 6 CI targets with zero C++ build cost):
//!    - **V01 (Taint / Information-Flow Control, CaMeL security lattice `Trusted ⊑ Tainted`):**
//!      Port-aware, `node.off`-aware, interprocedurally swarm-aware Knaster-Tarski least fixpoint
//!      over the expanded Flow graph (including `TalkMode::Open` full-mesh messaging and
//!      bidirectional `HandsWorkTo` delegation return edges) with concrete minimal counterexample
//!      witness paths whenever untrusted input (`OnPrComment`, `OnIssue`, `OnPullRequest`, `Web`,
//!      `Browser`) reaches a protected sink (`OpenPullRequest`, `Commit` with `push: true|false`,
//!      `RunCommand`, `McpTool`, external `ReportToYou`, or high-privilege tool-bearing agents with
//!      `Terminal`, `Computer`, non-empty `McpGrants`, or unisolated `EditFiles`) without passing
//!      through an active Declassification Gate (`AskMeFirst.approved` with non-auto-approving
//!      timeout, `RunTests.yes`, or `Build.yes` without `AfterLimit::GoOn`).
//!    - **V02 (Approval Dominance & No-Replay):** Exact interprocedural control-flow reachability
//!      across `Swarm` boundaries (strictly separating control edges from passive data edges so
//!      feeding `Coder.result -> PR.changes` never causes a false positive) proving destructive
//!      sinks are dominated by an active `AskMeFirst` gate and catching V02b replay even inside
//!      or across swarms.
//!    - **V03 (Linear `WorktreeLease` Exclusivity):** Proves no `Parallel` split, `TeamLead`
//!      delegation fan-out, `then`-fork, or multi-copy (`copies > 1`) `EditFiles` node lets
//!      concurrent agents mutate the shared working tree (`own_worktree: false`), including inside
//!      swarms.
//!    - **V04 (Stale `TestWitness` Detection):** Proves no mutating step (`EditFiles`, `Terminal`,
//!      `RunCommand`, or a `Swarm` containing one) occurs after `RunTests`/`Build` on a forward
//!      control path to `Commit`/`OpenPullRequest` without re-verifying (handling `RunTests.no`
//!      retry loops without false positives).
//!    - **V05 (Proof-Carrying Flow Evolution Subsumption `Flow_new ⊑ Flow_old`):** Proves an
//!      evolved flow neither expands capabilities/sinks (top-level or in swarms), weakens
//!      `TalkMode::Wired -> Open`, nor introduces any new V01–V06 violation absent in `old`.
//!    - **V06 (Liveness & Deadlock Checks):** Provably flags `WaitForAll` joins wired to mutually
//!      exclusive branch ports (`Branch.yes`/`no`, `RunTests.yes`/`no`, `Build.yes`/`no`,
//!      `AskMeFirst.approved`/`declined`, `LoopUntil.done`/`gaveUp`, tool `then`/`failed`) as a
//!      hard error, and emits an advisory diagnostic for background/headless triggers configured
//!      with `OnBudget::Pause`.
//! 2. **Independent Z3 SMT-LIB2 Encoder & Cross-Checker (`emit_taint_smtlib2`, `verify_taint_with_z3`):**
//!    Encodes the exact interprocedural port-aware CFG taint-reachability proof obligation in
//!    standard `QF_LIA` SMT-LIB2 with injective index symbols (`n_0`, `n_1`, ...) over the exact
//!    same expanded graph as the pure-Rust engine so `z3` independently certifies `UNSAT` (safe)
//!    or `SAT` (counterexample model) in 100% agreement with the pure-Rust engine.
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
    model::{
        AfterLimit, Builtin, Flow, Graph, McpGrants, MergeMode, NoAnswer, Node, NodeId, NodeKind, OnBudget, ReportWhen, SwarmId, TalkMode,
        Wire, WireKind,
    },
    ops::{FlowOp, NodePatch, StepSpec},
};

/// Maximum nesting depth when interprocedurally expanding `Swarm` call sites.
const MAX_SWARM_EXPAND_DEPTH: usize = 8;

/// Policy options governing which formal safety invariants are enforced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifyPolicy {
    /// Enforce V01: untrusted inputs cannot reach protected sinks without declassification.
    pub enforce_taint: bool,
    /// Enforce V02: every `OpenPullRequest` / `Commit { push: true }` must be dominated by `AskMeFirst`.
    pub require_approval_for_push: bool,
    /// Enforce V03: parallel `EditFiles` branches / concurrent copies must use `own_worktree: true`.
    pub enforce_worktree_linearity: bool,
    /// Enforce V04: mutating steps after `RunTests`/`Build` invalidate test witness before Commit/PR.
    pub enforce_test_witness: bool,
    /// Enforce V06: liveness & deadlock checks (mutually exclusive `WaitForAll`, headless `OnBudget::Pause`).
    pub enforce_liveness: bool,
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self {
            enforce_taint: true,
            require_approval_for_push: true,
            enforce_worktree_linearity: true,
            enforce_test_witness: true,
            enforce_liveness: true,
        }
    }
}

/// Tiered enforcement classification for a [`Violation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViolationTier {
    /// Hard error: blocks flow compilation & execution by default unless explicitly overridden.
    Blocking,
    /// Advisory diagnostic: surfaced as a warning without blocking execution.
    Advisory,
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
    /// V04: Mutating step runs after `RunTests`/`Build` on a forward path to `Commit`/`OpenPullRequest`.
    StaleTestWitness { sink: NodeId, mutator: NodeId, witness_path: Vec<NodeId> },
    /// V06 (blocking): `WaitForAll` wired to mutually exclusive branch ports — provable deadlock.
    MutuallyExclusiveJoin { join: NodeId, branch: NodeId, ports: Vec<String>, reason: String },
    /// V06 (advisory): Background/headless trigger configured with `OnBudget::Pause`.
    HeadlessBudgetPause { trigger: NodeId, reason: String },
}

impl Violation {
    pub fn code(&self) -> &'static str {
        match self {
            Violation::TaintedSink { .. } => "V01",
            Violation::MissingApprovalDominance { .. } => "V02",
            Violation::ApprovalReplay { .. } => "V02b",
            Violation::AliasedWorktree { .. } => "V03",
            Violation::StaleTestWitness { .. } => "V04",
            Violation::MutuallyExclusiveJoin { .. } | Violation::HeadlessBudgetPause { .. } => "V06",
        }
    }

    pub fn witness_path(&self) -> &[NodeId] {
        match self {
            Violation::TaintedSink { witness_path, .. }
            | Violation::MissingApprovalDominance { witness_path, .. }
            | Violation::StaleTestWitness { witness_path, .. } => witness_path,
            Violation::ApprovalReplay { .. }
            | Violation::AliasedWorktree { .. }
            | Violation::MutuallyExclusiveJoin { .. }
            | Violation::HeadlessBudgetPause { .. } => &[],
        }
    }

    /// Whether this violation is a hard-blocking compile/runtime error or an advisory warning
    /// under the tiered enforcement policy.
    ///
    /// Blocking violations:
    /// - **V01** on deterministic/external effect sinks (`OpenPullRequest`, `Commit`, `RunCommand`,
    ///   `McpTool`, external `ReportToYou`) from any taint source, OR on privileged tool-bearing
    ///   agents (`Terminal`, `Computer`, non-empty `McpGrants`, unisolated `EditFiles`) tainted by
    ///   an untrusted external trigger (`OnPrComment`, `OnIssue`, `OnPullRequest`).
    /// - **V03** (`AliasedWorktree`) on explicit structural concurrency (`Parallel` nodes or
    ///   `RunsNext` multi-branch fan-outs launching shared-worktree writers).
    /// - **V06** (`MutuallyExclusiveJoin`: provable `WaitForAll` deadlock).
    ///
    /// Advisory diagnostics (non-blocking warnings):
    /// - **V01** on interactive `OnPrompt` flows where in-flow `Web`/`Browser` taint reaches
    ///   another privileged tool-bearing agent with no effect sink or untrusted external trigger.
    /// - **V02 / V02b** (`MissingApprovalDominance`, `ApprovalReplay`).
    /// - **V03** (`AliasedWorktree`) on lead-mediated dynamic delegation (`HandsWorkTo` / `copies > 1`
    ///   under a `TeamLead` or `Agent`, such as the built-in `Flock` and `web-app-team` templates).
    /// - **V04** (`StaleTestWitness`).
    /// - **V06** (`HeadlessBudgetPause`: background/headless trigger using `OnBudget::Pause`).
    pub fn tier(&self, flow: &Flow) -> ViolationTier {
        match self {
            Violation::TaintedSink { sink, sources, .. } => match resolve_scoped_node(flow, sink) {
                Some(node) if is_effect_sink(node) => ViolationTier::Blocking,
                Some(node) if is_privileged_agent_sink(node) => {
                    let from_untrusted_trigger = sources.iter().any(|src| resolve_scoped_node(flow, src).is_some_and(is_untrusted_trigger));
                    if from_untrusted_trigger { ViolationTier::Blocking } else { ViolationTier::Advisory }
                }
                _ => ViolationTier::Blocking,
            },
            Violation::AliasedWorktree { parallel, agents } => {
                if is_lead_delegated_v03(flow, parallel, agents) {
                    ViolationTier::Advisory
                } else {
                    ViolationTier::Blocking
                }
            }
            Violation::MutuallyExclusiveJoin { .. } => ViolationTier::Blocking,
            Violation::MissingApprovalDominance { .. }
            | Violation::ApprovalReplay { .. }
            | Violation::StaleTestWitness { .. }
            | Violation::HeadlessBudgetPause { .. } => ViolationTier::Advisory,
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
                write!(f, "StaleTestWitness: `{mutator}` mutates project state after tests before `{sink}`")
            }
            Violation::MutuallyExclusiveJoin { join, branch, reason, .. } => {
                write!(f, "MutuallyExclusiveJoin: `{join}` can never fire due to mutually exclusive branch `{branch}` ({reason})")
            }
            Violation::HeadlessBudgetPause { trigger, reason } => {
                write!(f, "HeadlessBudgetPause: `{trigger}` ({reason})")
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

    pub fn blocking_violations<'a>(&'a self, flow: &Flow) -> Vec<&'a Violation> {
        self.violations.iter().filter(|v| v.tier(flow) == ViolationTier::Blocking).collect()
    }

    pub fn advisory_violations<'a>(&'a self, flow: &Flow) -> Vec<&'a Violation> {
        self.violations.iter().filter(|v| v.tier(flow) == ViolationTier::Advisory).collect()
    }

    pub fn has_blocking_violations(&self, flow: &Flow) -> bool {
        self.violations.iter().any(|v| v.tier(flow) == ViolationTier::Blocking)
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

fn is_untrusted_trigger(node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::OnPrComment { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. })
}

fn is_background_trigger(node: &Node) -> bool {
    !node.off && node.kind.is_trigger() && !matches!(node.kind, NodeKind::OnPrompt)
}

fn is_direct_taint_source(node: &Node) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::OnPrComment { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. } => true,
        NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
            a.tools.builtin.contains(&Builtin::Web) || a.tools.builtin.contains(&Builtin::Browser)
        }
        _ => false,
    }
}

fn swarm_has_shared_mutator(flow: &Flow, swarm_id: &SwarmId, visited: &mut BTreeSet<SwarmId>) -> bool {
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

fn swarm_has_mutator(flow: &Flow, swarm_id: &SwarmId, visited: &mut BTreeSet<SwarmId>) -> bool {
    if !visited.insert(swarm_id.clone()) {
        return false;
    }
    let Some(swarm) = flow.swarms.get(swarm_id) else { return false };
    swarm.graph.nodes.iter().any(|n| is_mutating_node_inner(flow, n, visited))
}

fn is_mutating_node_inner(flow: &Flow, node: &Node, visited: &mut BTreeSet<SwarmId>) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
            a.tools.builtin.contains(&Builtin::EditFiles) || a.tools.builtin.contains(&Builtin::Terminal)
        }
        NodeKind::RunCommand { .. } => true,
        NodeKind::Swarm { swarm } => swarm_has_mutator(flow, swarm, visited),
        _ => false,
    }
}

/// Whether `node` (directly or recursively inside a `Swarm`) can mutate project files/state
/// and thus invalidate a prior `RunTests`/`Build` witness (V04).
fn is_mutating_agent(flow: &Flow, node: &Node) -> bool {
    is_mutating_node_inner(flow, node, &mut BTreeSet::new())
}

/// Concrete (non-`Swarm`) mutating node for expanded interprocedural V04 checking.
fn is_direct_mutator(node: &Node) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::Agent(a) | NodeKind::TeamLead(a) => {
            a.tools.builtin.contains(&Builtin::EditFiles) || a.tools.builtin.contains(&Builtin::Terminal)
        }
        NodeKind::RunCommand { .. } => true,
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
///
/// `Branch(Condition::Passed | Condition::Field)` is intentionally NOT a declassifier:
/// `Passed` is trivially `true` on `exit_code == 0`, and `Field` checks JSON output
/// emitted by the tainted agent itself.
fn wire_declassifies(graph: &Graph, node: &Node, wire: &Wire) -> bool {
    if node.off {
        return false;
    }
    let port = wire.from.port.as_str();
    match &node.kind {
        NodeKind::AskMeFirst { if_no_answer, .. } => *if_no_answer != NoAnswer::Approve && port == "approved",
        NodeKind::RunTests { .. } | NodeKind::Build { .. } => port == "yes" && !has_go_on_bypass(graph, &node.id),
        _ => false,
    }
}

fn is_active_approval_gate(node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::AskMeFirst { if_no_answer, .. } if if_no_answer != NoAnswer::Approve)
}

fn is_active_test_gate(graph: &Graph, node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. }) && !has_go_on_bypass(graph, &node.id)
}

/// Deterministic or external side-effect sink (always a blocking V01 sink for any taint source).
fn is_effect_sink(node: &Node) -> bool {
    if node.off {
        return false;
    }
    match &node.kind {
        NodeKind::OpenPullRequest { .. } | NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::McpTool { .. } => true,
        NodeKind::ReportToYou(r) => r.destinations.iter().any(|d| d.enabled),
        _ => false,
    }
}

/// High-privilege tool-bearing agent node (`Terminal`, `Computer`, non-empty `McpGrants`,
/// or unisolated `EditFiles` with `own_worktree == false`). Isolated `EditFiles`-only agents
/// (`own_worktree == true`) write only to an ephemeral worktree and are gated downstream at
/// `Commit`/`OpenPullRequest`/`RunCommand`.
fn is_privileged_agent_sink(node: &Node) -> bool {
    if node.off {
        return false;
    }
    node.kind.agent().is_some_and(|a| {
        a.tools.builtin.contains(&Builtin::Terminal)
            || a.tools.builtin.contains(&Builtin::Computer)
            || (a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree)
            || match &a.tools.mcp {
                McpGrants::All => true,
                McpGrants::Some(servers) => !servers.is_empty(),
            }
    })
}

fn is_edit_only_unisolated_agent(node: &Node) -> bool {
    !node.off
        && node.kind.agent().is_some_and(|a| {
            a.tools.builtin.contains(&Builtin::EditFiles)
                && !a.limits.own_worktree
                && !a.tools.builtin.contains(&Builtin::Terminal)
                && !a.tools.builtin.contains(&Builtin::Computer)
                && match &a.tools.mcp {
                    McpGrants::All => false,
                    McpGrants::Some(servers) => servers.is_empty(),
                }
        })
}

fn is_destructive_push_sink(node: &Node) -> bool {
    !node.off && matches!(node.kind, NodeKind::OpenPullRequest { .. } | NodeKind::Commit { push: true, .. })
}

/// Whether `w` transfers control within a single graph (including `Results` into `WaitForAll`,
/// which activates exclusively via its `Results` data inputs).
fn is_control_wire(w: &Wire, nodes: &BTreeMap<NodeId, &Node>) -> bool {
    matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
        || (w.kind == WireKind::Results && nodes.get(&w.to.node).is_some_and(|n| matches!(n.kind, NodeKind::WaitForAll { .. })))
}

fn control_edges(graph: &Graph, nodes: &BTreeMap<NodeId, &Node>, include_retry: bool) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        if !is_control_wire(w, nodes) {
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

fn approval_control_graphs(
    graph: &Graph,
    nodes: &BTreeMap<NodeId, &Node>,
) -> (BTreeMap<NodeId, Vec<NodeId>>, BTreeMap<NodeId, Vec<NodeId>>) {
    let mut approved_ctrl = BTreeMap::new();
    let mut unapproved_ctrl = BTreeMap::new();
    for n in &graph.nodes {
        approved_ctrl.insert(n.id.clone(), Vec::new());
        unapproved_ctrl.insert(n.id.clone(), Vec::new());
    }
    let has_start_wire = |nid: &NodeId| {
        graph.wires.iter().any(|w| w.kind == WireKind::RunsNext && w.retry.is_none() && w.to.node == *nid && w.to.port.as_str() == "start")
    };
    for w in &graph.wires {
        if !is_control_wire(w, nodes) || w.retry.is_some() {
            continue;
        }
        // Passive `task` handoff into a node whose `start` is wired cannot activate it.
        if w.kind == WireKind::HandsWorkTo && w.from.port.as_str() != "hands" && has_start_wire(&w.to.node) {
            continue;
        }
        let from_node = nodes.get(&w.from.node);
        let is_declined = from_node.is_some_and(|n| matches!(n.kind, NodeKind::AskMeFirst { .. })) && w.from.port.as_str() == "declined";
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
    (approved_ctrl, unapproved_ctrl)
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

/// Active reachable swarm IDs referenced from `flow.graph` (recursively, skipping `off` swarm nodes).
fn active_swarms(flow: &Flow) -> BTreeSet<SwarmId> {
    let mut seen: BTreeSet<SwarmId> = BTreeSet::new();
    let mut queue: VecDeque<&Graph> = VecDeque::from([&flow.graph]);
    while let Some(graph) = queue.pop_front() {
        let entries = entry_nodes_in(graph);
        let reach = bfs_reachable(&entries, &reachability_edges(graph));
        for node in &graph.nodes {
            if !node.off
                && reach.contains(&node.id)
                && let NodeKind::Swarm { swarm } = &node.kind
                && seen.insert(swarm.clone())
                && let Some(sub) = flow.swarms.get(swarm)
            {
                queue.push_back(&sub.graph);
            }
        }
    }
    seen
}

fn scope_id(prefix: Option<&str>, id: &NodeId) -> NodeId {
    match prefix {
        None => id.clone(),
        Some(p) => NodeId::new(format!("{p}/{}", id.as_str())),
    }
}

// ---------------------------------------------------------------------------
// Interprocedural Expanded Flow Graph (shared by Pure-Rust V01/V02/V04/V06 AND Z3)

/// Collision-free vertex identifier inside the interprocedurally expanded graph.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ExpId {
    /// Concrete node at call-site path (`call_path` holds enclosing `Swarm` call-site NodeIds).
    Node { call_path: Vec<NodeId>, node: NodeId },
    /// Virtual exit gateway of an expanded `Swarm` call site (separates entry from exit so
    /// incoming taint cannot short-circuit past gates inside the swarm).
    SwarmExit { call_path: Vec<NodeId>, swarm_node: NodeId },
    /// Virtual shared bus hub connecting all active reachable agents under `TalkMode::Open`.
    OpenTalkBus,
}

struct ExpNode<'a> {
    node: Option<&'a Node>,
    report_id: Option<NodeId>,
    graph: Option<&'a Graph>,
}

struct ExpEdge {
    from: ExpId,
    to: ExpId,
    from_port: String,
    to_port: String,
    is_results: bool,
    is_can_talk: bool,
    is_return_taint: bool,
    retry: bool,
    loop_again: bool,
    declassifies: bool,
    is_declined: bool,
    is_active_approved: bool,
    is_test_no: bool,
    activates_control: bool,
    passive_input: bool,
}

struct ExpandedGraph<'a> {
    nodes: BTreeMap<ExpId, ExpNode<'a>>,
    edges: Vec<ExpEdge>,
    entries: Vec<ExpId>,
    swarm_talk_targets: BTreeMap<ExpId, Vec<ExpId>>,
}

impl<'a> ExpandedGraph<'a> {
    fn build(flow: &'a Flow) -> Self {
        let mut exp = Self { nodes: BTreeMap::new(), edges: Vec::new(), entries: Vec::new(), swarm_talk_targets: BTreeMap::new() };
        let mut call_stack = Vec::new();
        exp.expand_scope(flow, &flow.graph, &[], None, &mut call_stack);
        exp.entries = entry_nodes_in(&flow.graph).into_iter().map(|node| ExpId::Node { call_path: Vec::new(), node }).collect();
        exp
    }

    fn expand_scope(
        &mut self,
        flow: &'a Flow,
        graph: &'a Graph,
        call_path: &[NodeId],
        swarm_scope: Option<&SwarmId>,
        call_stack: &mut Vec<SwarmId>,
    ) {
        let nodes_by_id: BTreeMap<&NodeId, &'a Node> = graph.nodes.iter().map(|n| (&n.id, n)).collect();
        let has_start_wire = |nid: &NodeId| {
            graph
                .wires
                .iter()
                .any(|w| w.kind == WireKind::RunsNext && w.retry.is_none() && w.to.node == *nid && w.to.port.as_str() == "start")
        };

        // 1. Register nodes and recursively expand Swarm call sites.
        for node in &graph.nodes {
            let exp_id = ExpId::Node { call_path: call_path.to_vec(), node: node.id.clone() };
            let report_id = scope_id(swarm_scope.map(SwarmId::as_str), &node.id);
            self.nodes.insert(exp_id.clone(), ExpNode { node: Some(node), report_id: Some(report_id.clone()), graph: Some(graph) });

            if let NodeKind::Swarm { swarm } = &node.kind {
                let exit_id = ExpId::SwarmExit { call_path: call_path.to_vec(), swarm_node: node.id.clone() };
                self.nodes.insert(exit_id.clone(), ExpNode { node: None, report_id: Some(report_id), graph: None });

                if node.off {
                    // Turned-off swarm passes tokens straight through.
                    self.push_internal_link(exp_id, exit_id);
                    continue;
                }
                let Some(sub) = flow.swarms.get(swarm) else { continue };
                if call_stack.contains(swarm) || call_stack.len() >= MAX_SWARM_EXPAND_DEPTH {
                    continue;
                }

                let mut inner_path = call_path.to_vec();
                inner_path.push(node.id.clone());
                call_stack.push(swarm.clone());
                self.expand_scope(flow, &sub.graph, &inner_path, Some(swarm), call_stack);
                call_stack.pop();

                // Connect Swarm entry -> inner SwarmInput(s) (or inner entry nodes if SwarmInput is absent).
                let inner_entries = entry_nodes_in(&sub.graph);
                for inp in &inner_entries {
                    let dst = ExpId::Node { call_path: inner_path.clone(), node: inp.clone() };
                    self.push_internal_link(exp_id.clone(), dst);
                }

                // Resolve talk target(s) for CanTalk wires attached to this Swarm call site
                // (matches runtime `compile.rs::swarm_entry`).
                let talk_targets = self.resolve_swarm_entry_agents(&sub.graph, &inner_path);
                if !talk_targets.is_empty() {
                    self.swarm_talk_targets.insert(exp_id.clone(), talk_targets);
                }

                // Connect inner SwarmOutput(s) -> SwarmExit.
                let outputs: Vec<&Node> = sub.graph.nodes.iter().filter(|n| matches!(n.kind, NodeKind::SwarmOutput { .. })).collect();
                let mut any_output_has_done = false;
                for out_node in &outputs {
                    let src = ExpId::Node { call_path: inner_path.clone(), node: out_node.id.clone() };
                    self.push_internal_link(src, exit_id.clone());
                    if sub.graph.wires.iter().any(|w| {
                        w.kind == WireKind::RunsNext && w.retry.is_none() && w.to.node == out_node.id && w.to.port.as_str() == "done"
                    }) {
                        any_output_has_done = true;
                    }
                }
                // In `run.rs`, a swarm also completes (`complete_swarm`) when its scope runs dry,
                // so if no SwarmOutput has an explicit `done` RunsNext wire, link terminal inner nodes to exit.
                if outputs.is_empty() || !any_output_has_done {
                    let inner_reach = bfs_reachable(&inner_entries, &reachability_edges(&sub.graph));
                    for inner_node in &sub.graph.nodes {
                        if !inner_reach.contains(&inner_node.id)
                            || matches!(inner_node.kind, NodeKind::SwarmInput | NodeKind::SwarmOutput { .. })
                        {
                            continue;
                        }
                        let has_forward_out = sub.graph.wires.iter().any(|w| {
                            w.from.node == inner_node.id
                                && w.retry.is_none()
                                && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                                && !(w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
                        });
                        if !has_forward_out {
                            let src = match inner_node.kind {
                                NodeKind::Swarm { .. } => {
                                    ExpId::SwarmExit { call_path: inner_path.clone(), swarm_node: inner_node.id.clone() }
                                }
                                _ => ExpId::Node { call_path: inner_path.clone(), node: inner_node.id.clone() },
                            };
                            self.push_internal_link(src, exit_id.clone());
                        }
                    }
                }
            }
        }

        // 2. Register wires in this scope.
        for w in &graph.wires {
            let Some(&from_node) = nodes_by_id.get(&w.from.node) else { continue };
            let Some(&to_node) = nodes_by_id.get(&w.to.node) else { continue };

            if w.kind == WireKind::CanTalk {
                let from_base = ExpId::Node { call_path: call_path.to_vec(), node: w.from.node.clone() };
                let to_base = ExpId::Node { call_path: call_path.to_vec(), node: w.to.node.clone() };
                let from_targets = self.swarm_talk_targets.get(&from_base).cloned().unwrap_or_else(|| vec![from_base]);
                let to_targets = self.swarm_talk_targets.get(&to_base).cloned().unwrap_or_else(|| vec![to_base]);
                let bidir = w.ask.as_ref().is_none_or(|a| a.both_ways);
                for f in &from_targets {
                    for t in &to_targets {
                        self.edges.push(ExpEdge {
                            from: f.clone(),
                            to: t.clone(),
                            from_port: w.from.port.as_str().to_owned(),
                            to_port: w.to.port.as_str().to_owned(),
                            is_results: false,
                            is_can_talk: true,
                            is_return_taint: false,
                            retry: false,
                            loop_again: false,
                            declassifies: false,
                            is_declined: false,
                            is_active_approved: false,
                            is_test_no: false,
                            activates_control: false,
                            passive_input: false,
                        });
                        if bidir {
                            self.edges.push(ExpEdge {
                                from: t.clone(),
                                to: f.clone(),
                                from_port: w.to.port.as_str().to_owned(),
                                to_port: w.from.port.as_str().to_owned(),
                                is_results: false,
                                is_can_talk: true,
                                is_return_taint: false,
                                retry: false,
                                loop_again: false,
                                declassifies: false,
                                is_declined: false,
                                is_active_approved: false,
                                is_test_no: false,
                                activates_control: false,
                                passive_input: false,
                            });
                        }
                    }
                }
                continue;
            }

            // Outgoing non-CanTalk wires from a Swarm call site originate from its virtual SwarmExit.
            let src = if matches!(from_node.kind, NodeKind::Swarm { .. }) {
                ExpId::SwarmExit { call_path: call_path.to_vec(), swarm_node: w.from.node.clone() }
            } else {
                ExpId::Node { call_path: call_path.to_vec(), node: w.from.node.clone() }
            };
            let dst = ExpId::Node { call_path: call_path.to_vec(), node: w.to.node.clone() };
            let declassifies = wire_declassifies(graph, from_node, w);
            let is_declined = matches!(from_node.kind, NodeKind::AskMeFirst { .. }) && w.from.port.as_str() == "declined";
            let is_active_approved = is_active_approval_gate(from_node) && w.from.port.as_str() == "approved";
            let is_test_no = is_active_test_gate(graph, from_node) && w.from.port.as_str() == "no";
            let loop_again = matches!(to_node.kind, NodeKind::LoopUntil { .. }) && w.to.port.as_str() == "again";

            let (activates_control, passive_input) = match w.kind {
                WireKind::RunsNext => (true, false),
                WireKind::HandsWorkTo => {
                    if w.from.port.as_str() == "hands" {
                        (true, false)
                    } else if has_start_wire(&w.to.node) {
                        // Trigger / Parallel `task` handoff into a node whose `start` is wired
                        // stores work passively and does not activate it on its own (`run.rs::give_work`).
                        (false, true)
                    } else {
                        (true, false)
                    }
                }
                WireKind::Results => {
                    let activates_wfa = matches!(to_node.kind, NodeKind::WaitForAll { .. });
                    let activates_swarm_out = matches!(to_node.kind, NodeKind::SwarmOutput { .. })
                        && !graph.wires.iter().any(|other| {
                            other.kind == WireKind::RunsNext
                                && other.retry.is_none()
                                && other.to.node == to_node.id
                                && other.to.port.as_str() == "done"
                        });
                    if activates_wfa || activates_swarm_out { (true, false) } else { (false, true) }
                }
                WireKind::CanTalk => (false, false),
            };

            self.edges.push(ExpEdge {
                from: src.clone(),
                to: dst.clone(),
                from_port: w.from.port.as_str().to_owned(),
                to_port: w.to.port.as_str().to_owned(),
                is_results: w.kind == WireKind::Results,
                is_can_talk: false,
                is_return_taint: false,
                retry: w.retry.is_some(),
                loop_again,
                declassifies,
                is_declined,
                is_active_approved,
                is_test_no,
                activates_control,
                passive_input,
            });

            // Synchronous delegation return edge (`child -> parent`): a parent delegating work via
            // `hands` reads the child's yielded `TaskResult` back into its prompt.
            if w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands" {
                let mut return_srcs = Vec::new();
                if matches!(to_node.kind, NodeKind::Swarm { .. }) {
                    return_srcs.push(ExpId::SwarmExit { call_path: call_path.to_vec(), swarm_node: w.to.node.clone() });
                    if let Some(entries) = self.swarm_talk_targets.get(&dst) {
                        return_srcs.extend(entries.iter().cloned());
                    }
                } else {
                    return_srcs.push(dst);
                }
                for ret_src in return_srcs {
                    self.edges.push(ExpEdge {
                        from: ret_src,
                        to: src.clone(),
                        from_port: "result".to_owned(),
                        to_port: "hands".to_owned(),
                        is_results: false,
                        is_can_talk: false,
                        is_return_taint: true,
                        retry: false,
                        loop_again: false,
                        declassifies: false,
                        is_declined: false,
                        is_active_approved: false,
                        is_test_no: false,
                        activates_control: false,
                        passive_input: false,
                    });
                }
            }
        }
    }

    fn push_internal_link(&mut self, from: ExpId, to: ExpId) {
        self.edges.push(ExpEdge {
            from,
            to,
            from_port: String::new(),
            to_port: String::new(),
            is_results: false,
            is_can_talk: false,
            is_return_taint: false,
            retry: false,
            loop_again: false,
            declassifies: false,
            is_declined: false,
            is_active_approved: false,
            is_test_no: false,
            activates_control: true,
            passive_input: false,
        });
    }

    fn resolve_swarm_entry_agents(&self, graph: &Graph, inner_path: &[NodeId]) -> Vec<ExpId> {
        let Some(input) = graph.nodes.iter().find(|n| matches!(n.kind, NodeKind::SwarmInput)) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        let mut seen = BTreeSet::from([input.id.clone()]);
        let mut queue = VecDeque::from([input.id.clone()]);
        while let Some(at) = queue.pop_front() {
            for w in graph.wires.iter().filter(|w| w.from.node == at && w.retry.is_none()) {
                let follows = match w.kind {
                    WireKind::RunsNext => true,
                    WireKind::HandsWorkTo => at == input.id && w.from.port.as_str() != "hands",
                    _ => false,
                };
                if !follows {
                    continue;
                }
                let Some(target) = graph.node(&w.to.node) else { continue };
                match &target.kind {
                    NodeKind::Agent(_) | NodeKind::TeamLead(_) => {
                        let exp = ExpId::Node { call_path: inner_path.to_vec(), node: target.id.clone() };
                        if !found.contains(&exp) {
                            found.push(exp);
                        }
                    }
                    NodeKind::Swarm { .. } => {
                        let nested = ExpId::Node { call_path: inner_path.to_vec(), node: target.id.clone() };
                        if let Some(sub_targets) = self.swarm_talk_targets.get(&nested) {
                            for t in sub_targets {
                                if !found.contains(t) {
                                    found.push(t.clone());
                                }
                            }
                        }
                    }
                    _ => {
                        if seen.insert(target.id.clone()) {
                            queue.push_back(target.id.clone());
                        }
                    }
                }
            }
        }
        found
    }
}

struct ExpandedAnalysis {
    reachable: BTreeSet<ExpId>,
    ctrl_reachable: BTreeSet<ExpId>,
    unapproved_reachable: BTreeSet<ExpId>,
    approved_ctrl: BTreeMap<ExpId, Vec<ExpId>>,
    unapproved_ctrl: BTreeMap<ExpId, Vec<ExpId>>,
    taint_adj: BTreeMap<ExpId, Vec<ExpId>>,
}

impl ExpandedAnalysis {
    fn compute(exp: &ExpandedGraph<'_>, flow: &Flow) -> Self {
        let mut reach_adj: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        let mut ctrl_adj: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        let mut approved_ctrl: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        let mut unapproved_ctrl: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();

        let push_unique = |map: &mut BTreeMap<ExpId, Vec<ExpId>>, u: &ExpId, v: &ExpId| {
            if let Some(list) = map.get_mut(u)
                && !list.contains(v)
            {
                list.push(v.clone());
            }
        };

        for e in &exp.edges {
            if !e.is_can_talk && !e.is_return_taint {
                push_unique(&mut reach_adj, &e.from, &e.to);
            }
            if e.activates_control && !e.retry {
                push_unique(&mut ctrl_adj, &e.from, &e.to);
                if !e.is_declined {
                    push_unique(&mut approved_ctrl, &e.from, &e.to);
                }
                if !e.is_active_approved {
                    push_unique(&mut unapproved_ctrl, &e.from, &e.to);
                }
            }
        }

        let mut reachable = bfs_reachable_generic(&exp.entries, &reach_adj);
        let ctrl_reachable = bfs_reachable_generic(&exp.entries, &ctrl_adj);
        let unapproved_reachable = bfs_reachable_generic(&exp.entries, &unapproved_ctrl);

        // Nodes strictly control-gated by an active `AskMeFirst.approved` barrier:
        // passive `Results` / `start`-gated `task` inputs from nodes BEFORE the gate
        // cannot fire the target unless the user approves the dominating gate.
        let mut approval_gated: BTreeSet<ExpId> = BTreeSet::new();
        for id in &ctrl_reachable {
            if unapproved_reachable.contains(id) {
                continue;
            }
            let respects_gate = match exp.nodes.get(id).and_then(|n| n.node) {
                Some(Node { kind: NodeKind::ReportToYou(r), .. }) => {
                    r.when == ReportWhen::OnSuccess
                        && r.destinations.iter().filter(|d| d.enabled).all(|d| d.when.unwrap_or(r.when) == ReportWhen::OnSuccess)
                }
                _ => true,
            };
            if respects_gate {
                approval_gated.insert(id.clone());
            }
        }

        let mut taint_adj: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        for e in &exp.edges {
            if e.declassifies {
                continue;
            }
            // A passive `Results` or `start`-gated `task` input from before an active `AskMeFirst`
            // gate into a strictly approval-gated node cannot fire without human approval.
            if e.passive_input && approval_gated.contains(&e.to) && unapproved_reachable.contains(&e.from) {
                continue;
            }
            push_unique(&mut taint_adj, &e.from, &e.to);
        }

        // TalkMode::Open: full-mesh messaging across every active reachable agent in the run.
        if flow.talk == TalkMode::Open {
            let open_agents: Vec<ExpId> = reachable
                .iter()
                .filter(|id| exp.nodes.get(*id).and_then(|n| n.node).is_some_and(|n| !n.off && n.kind.agent().is_some()))
                .cloned()
                .collect();
            if open_agents.len() >= 2 {
                reachable.insert(ExpId::OpenTalkBus);
                taint_adj.entry(ExpId::OpenTalkBus).or_default();
                for a in &open_agents {
                    push_unique(&mut taint_adj, a, &ExpId::OpenTalkBus);
                    push_unique(&mut taint_adj, &ExpId::OpenTalkBus, a);
                }
            }
        }

        Self { reachable, ctrl_reachable, unapproved_reachable, approved_ctrl, unapproved_ctrl, taint_adj }
    }
}

/// Run the pure-Rust exact formal verifier over `flow` (interprocedurally across top-level
/// and all active reachable nested swarms) under `policy`.
pub fn verify_flow(flow: &Flow, policy: VerifyPolicy) -> ProofReport {
    let exp = ExpandedGraph::build(flow);
    let analysis = ExpandedAnalysis::compute(&exp, flow);
    let mut violations = Vec::new();

    // --- 1. Exact Top-Level Control-Flow Dominator Sets (Cooper-Harvey-Kennedy fixpoint) ---
    let dom = compute_top_dominators(&flow.graph);

    // --- 2. V01: Interprocedural Port-Aware Monotone Taint Fixpoint ---
    let mut taint: BTreeMap<ExpId, BTreeSet<ExpId>> = BTreeMap::new();
    for id in &analysis.reachable {
        let mut s = BTreeSet::new();
        if exp.nodes.get(id).and_then(|n| n.node).is_some_and(is_direct_taint_source) {
            s.insert(id.clone());
        }
        taint.insert(id.clone(), s);
    }
    loop {
        let mut changed = false;
        for u in &analysis.reachable {
            let src_taint = taint[u].clone();
            if src_taint.is_empty() {
                continue;
            }
            if let Some(vs) = analysis.taint_adj.get(u) {
                for v in vs {
                    if !analysis.reachable.contains(v) {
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

    // Project taint map to canonical `NodeId`s for `ProofReport::tainted_nodes` (and live_scene).
    let mut tainted_nodes: BTreeMap<NodeId, BTreeSet<NodeId>> = BTreeMap::new();
    for (exp_id, srcs) in &taint {
        let Some(rid) = exp.nodes.get(exp_id).and_then(|n| n.report_id.as_ref()) else { continue };
        let entry = tainted_nodes.entry(rid.clone()).or_default();
        for src in srcs {
            if let Some(srid) = exp.nodes.get(src).and_then(|n| n.report_id.as_ref()) {
                entry.insert(srid.clone());
            }
        }
    }

    if policy.enforce_taint {
        // Keyed by `sink_rid`: union taint sources across all expanded call-site
        // instances of the same sink so an advisory call site (e.g. OnPrompt -> Web)
        // cannot mask a blocking untrusted-trigger taint on another call site.
        let mut by_sink: BTreeMap<NodeId, (BTreeSet<NodeId>, bool, Vec<NodeId>)> = BTreeMap::new();
        for id in &analysis.reachable {
            let Some(exp_node) = exp.nodes.get(id) else { continue };
            let Some(node) = exp_node.node else { continue };
            let Some(sink_rid) = exp_node.report_id.as_ref() else { continue };
            let is_sink = is_effect_sink(node) || is_privileged_agent_sink(node);
            if !is_sink {
                continue;
            }
            let Some(srcs) = taint.get(id) else { continue };
            let active_srcs: Vec<ExpId> = if is_effect_sink(node) {
                srcs.iter().cloned().collect()
            } else {
                // High-privilege agents are sinks only for taint arriving from ANOTHER node
                // (never self-taint from the agent's own Web/Browser grant on an interactive flow).
                srcs.iter().filter(|s| *s != id).cloned().collect()
            };
            if active_srcs.is_empty() {
                continue;
            }
            let untrusted = active_srcs.iter().any(|s| exp.nodes.get(s).and_then(|n| n.node).is_some_and(is_untrusted_trigger));
            let entry = by_sink.entry(sink_rid.clone()).or_insert_with(|| (BTreeSet::new(), false, Vec::new()));
            for s in &active_srcs {
                if let Some(srid) = exp.nodes.get(s).and_then(|n| n.report_id.clone()) {
                    entry.0.insert(srid);
                }
            }
            if entry.2.is_empty() || (untrusted && !entry.1) {
                let raw_witness =
                    shortest_path_avoiding_generic(&active_srcs, id, &analysis.taint_adj, |_| false).unwrap_or_else(|| vec![id.clone()]);
                entry.2 = project_witness(&exp, &raw_witness);
                entry.1 = untrusted;
            }
        }
        for (sink, (source_set, _, witness_path)) in by_sink {
            violations.push(Violation::TaintedSink { sink, sources: source_set.into_iter().collect(), witness_path });
        }
    }

    // --- 3. V02 & V02b: Interprocedural Control-Flow Approval Dominance & No-Replay ---
    if policy.require_approval_for_push {
        let mut seen_v02: BTreeSet<NodeId> = BTreeSet::new();
        for id in &analysis.ctrl_reachable {
            let Some(exp_node) = exp.nodes.get(id) else { continue };
            let Some(node) = exp_node.node else { continue };
            if !is_destructive_push_sink(node) {
                continue;
            }
            if analysis.unapproved_reachable.contains(id)
                && let Some(sink_rid) = exp_node.report_id.as_ref()
                && seen_v02.insert(sink_rid.clone())
            {
                let raw = shortest_path_avoiding_generic(&exp.entries, id, &analysis.unapproved_ctrl, |_| false)
                    .unwrap_or_else(|| vec![id.clone()]);
                violations.push(Violation::MissingApprovalDominance { sink: sink_rid.clone(), witness_path: project_witness(&exp, &raw) });
            }
        }
        // V02b: ApprovalToken transitive fan-out to multiple destructive sinks without another AskMeFirst.
        let mut seen_v02b: BTreeSet<NodeId> = BTreeSet::new();
        for id in &analysis.ctrl_reachable {
            let Some(exp_node) = exp.nodes.get(id) else { continue };
            if !exp_node.node.is_some_and(is_active_approval_gate) {
                continue;
            }
            let Some(gate_rid) = exp_node.report_id.as_ref() else { continue };
            let downstream = bfs_reachable_avoiding_generic(std::slice::from_ref(id), &analysis.approved_ctrl, |nid| {
                nid != id && exp.nodes.get(nid).and_then(|n| n.node).is_some_and(is_active_approval_gate)
            });
            let mut sinks: Vec<NodeId> = downstream
                .into_iter()
                .filter(|v| v != id && exp.nodes.get(v).and_then(|n| n.node).is_some_and(is_destructive_push_sink))
                .filter_map(|v| exp.nodes.get(&v).and_then(|n| n.report_id.clone()))
                .collect();
            sinks.sort();
            sinks.dedup();
            if sinks.len() > 1 && seen_v02b.insert(gate_rid.clone()) {
                let sink_names = sinks.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
                violations.push(Violation::ApprovalReplay {
                    gate: gate_rid.clone(),
                    reason: format!("reaches {} destructive steps ({sink_names}) without re-asking", sinks.len()),
                });
            }
        }
    }

    // --- 4. V03: Linear WorktreeLease Exclusivity (top-level + all active reachable swarms) ---
    if policy.enforce_worktree_linearity {
        check_v03_in_graph(flow, &flow.graph, None, &mut violations);
        let referenced = active_swarms(flow);
        for (sid, swarm) in &flow.swarms {
            if referenced.contains(sid) {
                check_v03_in_graph(flow, &swarm.graph, Some(sid.as_str()), &mut violations);
            }
        }
    }

    // --- 5. V04: Interprocedural Stale TestWitness Detection ---
    if policy.enforce_test_witness {
        let mut pass_adj: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        for e in &exp.edges {
            if !e.activates_control || e.retry || e.is_test_no {
                continue;
            }
            if let Some(list) = pass_adj.get_mut(&e.from)
                && !list.contains(&e.to)
            {
                list.push(e.to.clone());
            }
        }
        let is_exp_test_gate =
            |id: &ExpId| exp.nodes.get(id).is_some_and(|en| matches!((en.graph, en.node), (Some(g), Some(n)) if is_active_test_gate(g, n)));
        let test_nodes: Vec<ExpId> = analysis.ctrl_reachable.iter().filter(|id| is_exp_test_gate(id)).cloned().collect();
        let mut reported: BTreeSet<(NodeId, NodeId)> = BTreeSet::new();
        for t in &test_nodes {
            let after_test = bfs_reachable_avoiding_generic(std::slice::from_ref(t), &pass_adj, |nid| nid != t && is_exp_test_gate(nid));
            for m in &after_test {
                if m == t || !exp.nodes.get(m).and_then(|n| n.node).is_some_and(is_direct_mutator) {
                    continue;
                }
                let Some(mut_rid) = exp.nodes.get(m).and_then(|n| n.report_id.as_ref()) else { continue };
                for sink in &analysis.ctrl_reachable {
                    let Some(sink_en) = exp.nodes.get(sink) else { continue };
                    if !sink_en.node.is_some_and(|n| !n.off && matches!(n.kind, NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. }))
                    {
                        continue;
                    }
                    let Some(sink_rid) = sink_en.report_id.as_ref() else { continue };
                    if reported.contains(&(sink_rid.clone(), mut_rid.clone())) {
                        continue;
                    }
                    if let Some(path) =
                        shortest_path_avoiding_generic(std::slice::from_ref(m), sink, &pass_adj, |nid| is_exp_test_gate(nid))
                    {
                        reported.insert((sink_rid.clone(), mut_rid.clone()));
                        violations.push(Violation::StaleTestWitness {
                            sink: sink_rid.clone(),
                            mutator: mut_rid.clone(),
                            witness_path: project_witness(&exp, &path),
                        });
                    }
                }
            }
        }
    }

    // --- 6. V06: Liveness & Deadlock Checks ---
    if policy.enforce_liveness {
        check_v06_mutually_exclusive_joins(&exp, &analysis, &mut violations);
        check_v06_headless_budget_pause(flow, &mut violations);
    }

    // Silence unused helper warning if only used by direct callers.
    let _ = is_mutating_agent;

    ProofReport { violations, tainted_nodes, dominators: dom }
}

fn project_witness(exp: &ExpandedGraph<'_>, raw: &[ExpId]) -> Vec<NodeId> {
    let mut out: Vec<NodeId> = Vec::new();
    for id in raw {
        if let Some(rid) = exp.nodes.get(id).and_then(|n| n.report_id.as_ref())
            && out.last() != Some(rid)
        {
            out.push(rid.clone());
        }
    }
    out
}

fn compute_top_dominators(graph: &Graph) -> BTreeMap<NodeId, BTreeSet<NodeId>> {
    let nodes: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let ctrl_adj = control_edges(graph, &nodes, false);
    let entries = entry_nodes_in(graph);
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
    dom
}

fn check_v03_in_graph(flow: &Flow, graph: &Graph, scope: Option<&str>, violations: &mut Vec<Violation>) {
    let nodes: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let reach_adj = reachability_edges(graph);
    let ctrl_adj = control_edges(graph, &nodes, false);
    let entries = entry_nodes_in(graph);
    let reachable = bfs_reachable(&entries, &reach_adj);

    let is_shared_mutator_node = |nid: &NodeId| {
        nodes.get(nid).is_some_and(|n| {
            !n.off
                && (n.kind.agent().is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree)
                    || matches!(&n.kind, NodeKind::Swarm { swarm } if swarm_has_shared_mutator(flow, swarm, &mut BTreeSet::new())))
        })
    };
    let mut seen_v03: BTreeSet<(NodeId, Vec<NodeId>)> = BTreeSet::new();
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
                let sub = bfs_until_join(start, &ctrl_adj, graph, &nodes);
                let mut lane_muts: Vec<NodeId> = sub.into_iter().filter(|nid| is_shared_mutator_node(nid)).collect();
                if !lane_muts.is_empty() {
                    lanes_with_shared_mut += 1;
                    shared_mutators.append(&mut lane_muts);
                }
            }
            if lanes_with_shared_mut >= 2 {
                shared_mutators.sort();
                shared_mutators.dedup();
                let p = scope_id(scope, &node.id);
                let agents: Vec<NodeId> = shared_mutators.iter().map(|a| scope_id(scope, a)).collect();
                if seen_v03.insert((p.clone(), agents.clone())) {
                    violations.push(Violation::AliasedWorktree { parallel: p, agents });
                }
            }
        }
        // 4b. Single EditFiles agent with `copies > 1` and `own_worktree == false`.
        if let Some(a) = node.kind.agent()
            && a.tools.builtin.contains(&Builtin::EditFiles)
            && !a.limits.own_worktree
            && a.limits.copies > 1
        {
            let p = scope_id(scope, &node.id);
            let agents = vec![p.clone()];
            if seen_v03.insert((p.clone(), agents.clone())) {
                violations.push(Violation::AliasedWorktree { parallel: p, agents });
            }
        }
        // 4c. TeamLead / delegator handing work (`hands`) to >=2 shared-worktree EditFiles children.
        if node.kind.agent().is_some() {
            let mut shared_children: Vec<NodeId> = graph
                .wires
                .iter()
                .filter(|w| w.from.node == node.id && w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
                .map(|w| w.to.node.clone())
                .filter(|cid| is_shared_mutator_node(cid))
                .collect();
            shared_children.sort();
            shared_children.dedup();
            if shared_children.len() >= 2 {
                let p = scope_id(scope, &node.id);
                let agents: Vec<NodeId> = shared_children.iter().map(|a| scope_id(scope, a)).collect();
                if seen_v03.insert((p.clone(), agents.clone())) {
                    violations.push(Violation::AliasedWorktree { parallel: p, agents });
                }
            }
        }
        // 4d. Single `RunsNext` output port fanning out in parallel to >=2 branches with shared writers.
        let by_port = runs_next_targets_by_port(graph, &node.id);
        for targets in by_port.into_values() {
            if targets.len() < 2 {
                continue;
            }
            let mut shared_mutators: Vec<NodeId> = Vec::new();
            let mut branches_with_mut = 0usize;
            for start in &targets {
                let sub = bfs_until_join(start, &ctrl_adj, graph, &nodes);
                let mut branch_muts: Vec<NodeId> = sub.into_iter().filter(|nid| is_shared_mutator_node(nid)).collect();
                if !branch_muts.is_empty() {
                    branches_with_mut += 1;
                    shared_mutators.append(&mut branch_muts);
                }
            }
            if branches_with_mut >= 2 {
                shared_mutators.sort();
                shared_mutators.dedup();
                let p = scope_id(scope, &node.id);
                let agents: Vec<NodeId> = shared_mutators.iter().map(|a| scope_id(scope, a)).collect();
                if seen_v03.insert((p.clone(), agents.clone())) {
                    violations.push(Violation::AliasedWorktree { parallel: p, agents });
                }
            }
        }
    }
}

/// Mutually exclusive output port pair for a branching node kind.
fn exclusive_port_pair(node: &Node) -> Option<(&'static str, &'static str)> {
    if node.off {
        return None;
    }
    match &node.kind {
        NodeKind::Branch { .. } | NodeKind::RunTests { .. } | NodeKind::Build { .. } => Some(("yes", "no")),
        NodeKind::AskMeFirst { .. } => Some(("approved", "declined")),
        NodeKind::LoopUntil { .. } => Some(("done", "gaveUp")),
        NodeKind::RunCommand { .. } | NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. } | NodeKind::McpTool { .. } => {
            Some(("then", "failed"))
        }
        _ => None,
    }
}

/// V06 (blocking): flag any reachable `WaitForAll` whose wired input lanes depend on
/// mutually exclusive ports of the same acyclic branching node (provable starvation/deadlock).
fn check_v06_mutually_exclusive_joins(exp: &ExpandedGraph<'_>, analysis: &ExpandedAnalysis, violations: &mut Vec<Violation>) {
    // Build full control graph (including retries & LoopUntil.again) to detect nodes inside cycles.
    let mut full_ctrl: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
    for e in &exp.edges {
        if (e.activates_control || e.retry || e.loop_again)
            && let Some(list) = full_ctrl.get_mut(&e.from)
            && !list.contains(&e.to)
        {
            list.push(e.to.clone());
        }
    }
    let in_cycle = |target: &ExpId| -> bool {
        let Some(first_hops) = full_ctrl.get(target) else { return false };
        let mut seen = BTreeSet::new();
        let mut q = VecDeque::new();
        for h in first_hops {
            if h == target {
                return true;
            }
            if seen.insert(h.clone()) {
                q.push_back(h.clone());
            }
        }
        while let Some(u) = q.pop_front() {
            if let Some(vs) = full_ctrl.get(&u) {
                for v in vs {
                    if v == target {
                        return true;
                    }
                    if seen.insert(v.clone()) {
                        q.push_back(v.clone());
                    }
                }
            }
        }
        false
    };

    // Collect reachable WaitForAll joins and their wired lane input edges `(from, from_port)`.
    let mut joins: Vec<(ExpId, NodeId, BTreeMap<String, Vec<(ExpId, String)>>)> = Vec::new();
    for id in &analysis.reachable {
        let Some(en) = exp.nodes.get(id) else { continue };
        let Some(node) = en.node else { continue };
        if node.off || !matches!(node.kind, NodeKind::WaitForAll { .. }) {
            continue;
        }
        let Some(join_rid) = en.report_id.clone() else { continue };
        let mut lanes: BTreeMap<String, Vec<(ExpId, String)>> = BTreeMap::new();
        for e in &exp.edges {
            if e.to == *id && !e.retry && !e.is_can_talk && !e.is_return_taint && (e.activates_control || e.is_results) {
                lanes.entry(e.to_port.clone()).or_default().push((e.from.clone(), e.from_port.clone()));
            }
        }
        if lanes.len() >= 2 {
            joins.push((id.clone(), join_rid, lanes));
        }
    }
    if joins.is_empty() {
        return;
    }

    // Collect acyclic reachable exclusive-split nodes.
    let splits: Vec<(ExpId, NodeId, &'static str, &'static str)> = analysis
        .ctrl_reachable
        .iter()
        .filter_map(|id| {
            let en = exp.nodes.get(id)?;
            let node = en.node?;
            let (p1, p2) = exclusive_port_pair(node)?;
            let rid = en.report_id.clone()?;
            (!in_cycle(id)).then_some((id.clone(), rid, p1, p2))
        })
        .collect();

    let reach_without_port = |branch: &ExpId, skip_port: &str| -> BTreeSet<ExpId> {
        let mut adj: BTreeMap<ExpId, Vec<ExpId>> = exp.nodes.keys().map(|id| (id.clone(), Vec::new())).collect();
        for e in &exp.edges {
            if !e.activates_control || e.retry {
                continue;
            }
            if e.from == *branch && e.from_port == skip_port {
                continue;
            }
            if let Some(list) = adj.get_mut(&e.from)
                && !list.contains(&e.to)
            {
                list.push(e.to.clone());
            }
        }
        bfs_reachable_generic(&exp.entries, &adj)
    };

    let mut seen_v06: BTreeSet<(NodeId, NodeId)> = BTreeSet::new();
    for (branch_id, branch_rid, p1, p2) in &splits {
        let without_p1 = reach_without_port(branch_id, p1);
        let without_p2 = reach_without_port(branch_id, p2);
        for (_, join_rid, lanes) in &joins {
            let mut needs_p1: Vec<&str> = Vec::new();
            let mut needs_p2: Vec<&str> = Vec::new();
            for (lane, inputs) in lanes {
                let active_inputs: Vec<&(ExpId, String)> =
                    inputs.iter().filter(|(from, _)| analysis.ctrl_reachable.contains(from)).collect();
                if active_inputs.is_empty() {
                    continue;
                }
                let can_fire_without = |skip_port: &str, reach_without: &BTreeSet<ExpId>| {
                    active_inputs
                        .iter()
                        .any(|(from, from_port)| !(from == branch_id && from_port == skip_port) && reach_without.contains(from))
                };
                if !can_fire_without(p1, &without_p1) {
                    needs_p1.push(lane.as_str());
                }
                if !can_fire_without(p2, &without_p2) {
                    needs_p2.push(lane.as_str());
                }
            }
            if let (Some(&la), Some(&lb)) = (needs_p1.first(), needs_p2.first())
                && la != lb
                && seen_v06.insert((join_rid.clone(), branch_rid.clone()))
            {
                violations.push(Violation::MutuallyExclusiveJoin {
                    join: join_rid.clone(),
                    branch: branch_rid.clone(),
                    ports: vec![(*p1).to_owned(), (*p2).to_owned()],
                    reason: format!("lanes `{la}` and `{lb}` depend on mutually exclusive outputs `{p1}` and `{p2}` of `{branch_rid}`"),
                });
            }
        }
    }
}

/// V06 (advisory): warn when a background/headless trigger is configured with `OnBudget::Pause`
/// and an active budget limit.
fn check_v06_headless_budget_pause(flow: &Flow, violations: &mut Vec<Violation>) {
    if !flow.limits.budget.is_some_and(|b| b.is_finite() && b > 0.0) || flow.limits.on_budget != OnBudget::Pause {
        return;
    }
    for node in &flow.graph.nodes {
        if is_background_trigger(node) {
            violations.push(Violation::HeadlessBudgetPause {
                trigger: node.id.clone(),
                reason: "background/headless trigger uses OnBudget::Pause; set onBudget to Stop so unattended runs do not stall on budget exhaustion".into(),
            });
        }
    }
}

/// Split a scoped violation node ID (`swarm/node` or `node`) safely by checking
/// whether the prefix matches an actual swarm key in `flow`.
fn split_scoped(flow: &Flow, raw: &NodeId) -> (Option<String>, String) {
    if let Some((s, n)) = raw.as_str().split_once('/')
        && flow.swarms.contains_key(&SwarmId::new(s))
    {
        return (Some(s.to_owned()), n.to_owned());
    }
    (None, raw.as_str().to_owned())
}

fn resolve_scoped_node<'a>(flow: &'a Flow, raw: &NodeId) -> Option<&'a Node> {
    let (scope, id) = split_scoped(flow, raw);
    graph_for_scope(flow, scope.as_deref())?.node(&NodeId::new(id))
}

/// Deduplicated forward `RunsNext` target nodes per output port of `node_id`
/// (excluding retry wires and `LoopUntil.again` back-edges).
fn runs_next_targets_by_port<'a>(graph: &'a Graph, node_id: &NodeId) -> BTreeMap<&'a str, Vec<NodeId>> {
    let mut by_port: BTreeMap<&'a str, Vec<NodeId>> = BTreeMap::new();
    for w in &graph.wires {
        if w.from.node == *node_id && w.kind == WireKind::RunsNext && w.retry.is_none() {
            let loop_again =
                w.to.port.as_str() == "again" && graph.node(&w.to.node).is_some_and(|n| matches!(n.kind, NodeKind::LoopUntil { .. }));
            if !loop_again {
                let targets = by_port.entry(w.from.port.as_str()).or_default();
                if !targets.contains(&w.to.node) {
                    targets.push(w.to.node.clone());
                }
            }
        }
    }
    by_port
}

/// Returns `true` when a V03 `AliasedWorktree` diagnostic comes from lead-mediated dynamic
/// delegation (`copies > 1` on a single delegated worker or `TeamLead.hands -> shared children`)
/// rather than unconditional structural concurrency (`Parallel` node or `RunsNext` fan-out).
fn is_lead_delegated_v03(flow: &Flow, parallel: &NodeId, agents: &[NodeId]) -> bool {
    let (scope, p_id) = split_scoped(flow, parallel);
    let Some(graph) = graph_for_scope(flow, scope.as_deref()) else {
        return false;
    };
    let p_nid = NodeId::new(p_id.as_str());
    let Some(node) = graph.node(&p_nid) else {
        return false;
    };
    if node.kind.agent().is_none() {
        return false;
    }
    if runs_next_targets_by_port(graph, &p_nid).values().any(|targets| targets.len() >= 2) {
        return false;
    }
    if agents.len() == 1 && agents[0] == *parallel {
        return true;
    }
    !agents.is_empty()
        && agents.iter().all(|agent| {
            let (a_scope, a_id) = split_scoped(flow, agent);
            a_scope == scope
                && graph.wires.iter().any(|w| {
                    w.kind == WireKind::HandsWorkTo
                        && w.from.node.as_str() == p_id
                        && w.from.port.as_str() == "hands"
                        && w.to.node.as_str() == a_id
                })
        })
}

fn fresh_node_id(graph: &Graph, prefix: &str) -> String {
    let mut n = 1usize;
    loop {
        let cand = format!("{prefix}{n}");
        if !graph.nodes.iter().any(|node| node.id.as_str() == cand) {
            return cand;
        }
        n += 1;
    }
}

fn graph_for_scope<'a>(flow: &'a Flow, scope: Option<&str>) -> Option<&'a Graph> {
    match scope {
        None => Some(&flow.graph),
        Some(s) => flow.swarms.get(&SwarmId::new(s)).map(|sw| &sw.graph),
    }
}

fn collect_swarm_shared_mutators(
    flow: &Flow,
    swarm_id: &SwarmId,
    visited: &mut BTreeSet<SwarmId>,
    out: &mut Vec<(Option<String>, String)>,
) {
    if !visited.insert(swarm_id.clone()) {
        return;
    }
    let Some(swarm) = flow.swarms.get(swarm_id) else { return };
    for node in &swarm.graph.nodes {
        if node.off {
            continue;
        }
        if node.kind.agent().is_some_and(|a| a.tools.builtin.contains(&Builtin::EditFiles) && !a.limits.own_worktree) {
            out.push((Some(swarm_id.as_str().to_owned()), node.id.as_str().to_owned()));
        } else if let NodeKind::Swarm { swarm: inner } = &node.kind {
            collect_swarm_shared_mutators(flow, inner, visited, out);
        }
    }
}

/// Deterministic 1-click safe repair: synthesizes minimal, verified [`FlowOp`] patches
/// directly from a [`ProofReport`] with zero LLM round-trips.
///
/// Simulates each op on a scratch copy of `flow` so combined V06 + V03 + V04 + V01/V02 repairs
/// chain cleanly (re-verifying tests before approval), preserve `Results` wires and branch
/// polarity, resolve `Swarm` inner writers, and never emit no-op or graph-breaking ops.
pub fn repair_ops(flow: &Flow, report: &ProofReport) -> Vec<FlowOp> {
    if report.is_safe() {
        return Vec::new();
    }
    let baseline_errors: BTreeSet<String> =
        crate::validate::validate(flow).into_iter().filter(|p| p.severity == crate::validate::Severity::Error).map(|p| p.message).collect();

    let mut working = flow.clone();
    let mut ops = Vec::new();
    let mut fixed_worktree: BTreeSet<(Option<String>, String)> = BTreeSet::new();

    // Helper: apply an op to `working`, keeping it only if it succeeds and mutates `working`.
    let try_apply = |working: &mut Flow, ops: &mut Vec<FlowOp>, op: FlowOp| -> bool {
        let mut next = working.clone();
        if crate::ops::apply_one_op(&mut next, &op).is_ok() && next != *working {
            *working = next;
            ops.push(op);
            true
        } else {
            false
        }
    };

    // --- Phase 0: V06 (HeadlessBudgetPause) — switch background trigger flows to OnBudget::Stop ---
    if report.violations.iter().any(|v| matches!(v, Violation::HeadlessBudgetPause { .. })) {
        try_apply(&mut working, &mut ops, FlowOp::SetBudgetPolicy { on_budget: OnBudget::Stop });
    }

    // --- Phase 1: V03 (AliasedWorktree) — isolate shared writers (resolving Swarm inner writers) ---
    for v in &report.violations {
        if let Violation::AliasedWorktree { agents, .. } = v {
            for a in agents {
                let (scope, id) = split_scoped(&working, a);
                let mut targets: Vec<(Option<String>, String)> = Vec::new();
                if let Some(g) = graph_for_scope(&working, scope.as_deref())
                    && let Some(node) = g.node(&NodeId::new(&id))
                {
                    match &node.kind {
                        NodeKind::Agent(_) | NodeKind::TeamLead(_) => targets.push((scope.clone(), id.clone())),
                        NodeKind::Swarm { swarm } => {
                            collect_swarm_shared_mutators(&working, swarm, &mut BTreeSet::new(), &mut targets);
                        }
                        _ => {}
                    }
                }
                for (t_scope, t_id) in targets {
                    if fixed_worktree.insert((t_scope.clone(), t_id.clone())) {
                        let op = FlowOp::UpdateNode {
                            id: t_id,
                            scope: t_scope,
                            patch: NodePatch { own_worktree: Some(true), merge: Some(MergeMode::Patch), ..Default::default() },
                        };
                        try_apply(&mut working, &mut ops, op);
                    }
                }
            }
        }
    }

    // --- Phase 2: V04 (StaleTestWitness) — splice RunTests BEFORE AskMeFirst gates ---
    let mut handled_v04: BTreeSet<(Option<String>, String, String)> = BTreeSet::new();
    for v in &report.violations {
        if let Violation::StaleTestWitness { sink, mutator, witness_path } = v {
            let (scope, sink_id) = split_scoped(&working, sink);
            let (_, mut_id) = split_scoped(&working, mutator);
            if !handled_v04.insert((scope.clone(), mut_id.clone(), sink_id.clone())) {
                continue;
            }
            let Some(g) = graph_for_scope(&working, scope.as_deref()) else { continue };
            let nodes_map: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id.clone(), n)).collect();
            // Pick the first concrete non-retry RunsNext edge in `sink`'s scope along the witness path.
            let candidate_edge = witness_path
                .windows(2)
                .filter_map(|pair| {
                    let (u_scope, u) = split_scoped(&working, &pair[0]);
                    let (v_scope, v_node) = split_scoped(&working, &pair[1]);
                    if u_scope != scope || v_scope != scope {
                        return None;
                    }
                    g.wires
                        .iter()
                        .find(|w| {
                            w.from.node.as_str() == u
                                && w.to.node.as_str() == v_node
                                && w.retry.is_none()
                                && w.kind == WireKind::RunsNext
                                && !(nodes_map.get(&w.from.node).is_some_and(|n| is_active_test_gate(g, n)) && w.from.port.as_str() == "no")
                        })
                        .map(|w| (u, v_node, w.from.port.as_str().to_owned()))
                })
                .next();
            if let Some((from_id, to_id, from_port)) = candidate_edge {
                let tests_id = fresh_node_id(g, "tests");
                let op = FlowOp::InsertBetween {
                    from: from_id,
                    to: to_id,
                    from_port: Some(from_port),
                    scope,
                    step: StepSpec::RunTests { id: Some(tests_id), title: "Re-verify tests".into(), command: None, filter: None },
                };
                try_apply(&mut working, &mut ops, op);
            }
        }
    }

    // --- Phase 3: V01 / V02 (TaintedSink / MissingApprovalDominance) — re-verify working graph ---
    let mid_report = verify_flow(&working, VerifyPolicy::default());
    // 3a. Re-enable any turned-off AskMeFirst node lying on an unapproved/tainted witness path,
    // and isolate any EditFiles-only unisolated tainted agent via `own_worktree: true`.
    let mut reenabled: BTreeSet<(Option<String>, String)> = BTreeSet::new();
    let mut isolated_tainted = false;
    for v in &mid_report.violations {
        if let Violation::TaintedSink { sink, .. } = v {
            let (scope, id) = split_scoped(&working, sink);
            if let Some(g) = graph_for_scope(&working, scope.as_deref())
                && let Some(node) = g.node(&NodeId::new(&id))
                && is_edit_only_unisolated_agent(node)
                && fixed_worktree.insert((scope.clone(), id.clone()))
            {
                let op = FlowOp::UpdateNode {
                    id,
                    scope,
                    patch: NodePatch { own_worktree: Some(true), merge: Some(MergeMode::Patch), ..Default::default() },
                };
                if try_apply(&mut working, &mut ops, op) {
                    isolated_tainted = true;
                }
            }
        }
        if matches!(v, Violation::TaintedSink { .. } | Violation::MissingApprovalDominance { .. }) {
            for step in v.witness_path() {
                let (scope, id) = split_scoped(&working, step);
                if let Some(g) = graph_for_scope(&working, scope.as_deref())
                    && let Some(node) = g.node(&NodeId::new(&id))
                    && node.off
                    && matches!(node.kind, NodeKind::AskMeFirst { if_no_answer, .. } if if_no_answer != NoAnswer::Approve)
                    && reenabled.insert((scope.clone(), id.clone()))
                {
                    let op = FlowOp::UpdateNode { id, scope, patch: NodePatch { off: Some(false), ..Default::default() } };
                    try_apply(&mut working, &mut ops, op);
                }
            }
        }
    }

    // 3b. Gate remaining unapproved incoming RunsNext wires on each violating sink.
    let post_enable = if reenabled.is_empty() && !isolated_tainted { mid_report } else { verify_flow(&working, VerifyPolicy::default()) };
    // Sort sinks upstream-first (by witness path length) so gating an upstream privileged agent
    // (e.g. Fixer before PR) avoids splicing a redundant second AskMeFirst on downstream PR.
    let mut pending_sinks: Vec<(usize, NodeId)> = post_enable
        .violations
        .iter()
        .filter_map(|v| match v {
            Violation::TaintedSink { sink, witness_path, .. } | Violation::MissingApprovalDominance { sink, witness_path } => {
                Some((witness_path.len(), sink.clone()))
            }
            _ => None,
        })
        .collect();
    pending_sinks.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut gated_sinks: BTreeSet<(Option<String>, String)> = BTreeSet::new();
    for (_, sink) in pending_sinks {
        let (scope, sink_id) = split_scoped(&working, &sink);
        if !gated_sinks.insert((scope.clone(), sink_id.clone())) {
            continue;
        }
        let cur = verify_flow(&working, VerifyPolicy::default());
        let still_v01 = cur.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink: s, .. } if s == &sink));
        let still_v02 = cur.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { sink: s, .. } if s == &sink));
        if !still_v01 && !still_v02 {
            continue;
        }
        let sink_nid = NodeId::new(&sink_id);
        let unapproved_edges: Vec<(String, String)> = {
            let Some(g) = graph_for_scope(&working, scope.as_deref()) else { continue };
            let nodes_map: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id.clone(), n)).collect();
            let entries = entry_nodes_in(g);
            let ctrl_adj = control_edges(g, &nodes_map, false);
            let ctrl_reachable = bfs_reachable(&entries, &ctrl_adj);
            if !ctrl_reachable.contains(&sink_nid) {
                continue;
            }
            let (_, unapproved_ctrl) = approval_control_graphs(g, &nodes_map);
            let unapproved_reachable = bfs_reachable(&entries, &unapproved_ctrl);
            let is_tainted_id = |nid: &NodeId| {
                let scoped = scope_id(scope.as_deref(), nid);
                cur.tainted_nodes.get(&scoped).is_some_and(|s| !s.is_empty())
            };
            let has_tainted_passive_input = g.wires.iter().any(|w| {
                w.to.node == sink_nid
                    && w.retry.is_none()
                    && (w.kind == WireKind::Results || (w.kind == WireKind::HandsWorkTo && w.from.port.as_str() != "hands"))
                    && is_tainted_id(&w.from.node)
            });
            // For V02 or a sink receiving tainted passive Results/task data, every unapproved
            // incoming RunsNext must be gated so the sink becomes strictly approval-gated.
            // For a pure V01 sink with no tainted passive inputs (e.g. an agent tainted only
            // via HandsWorkTo return or CanTalk), only gate incoming RunsNext wires that
            // actually carry taint — never insert a useless gate after an untainted OnPrompt.
            let require_all_unapproved = still_v02 || has_tainted_passive_input;
            let mut edges: Vec<(String, String)> = Vec::new();
            for w in &g.wires {
                if w.to.node == sink_nid && w.retry.is_none() && w.kind == WireKind::RunsNext {
                    let from_is_gate = nodes_map.get(&w.from.node).is_some_and(|n| is_active_approval_gate(n));
                    if from_is_gate && matches!(w.from.port.as_str(), "approved" | "declined") {
                        continue;
                    }
                    let should_gate =
                        if require_all_unapproved { unapproved_reachable.contains(&w.from.node) } else { is_tainted_id(&w.from.node) };
                    if should_gate {
                        let pair = (w.from.node.as_str().to_owned(), w.from.port.as_str().to_owned());
                        if !edges.contains(&pair) {
                            edges.push(pair);
                        }
                    }
                }
            }
            edges
        };
        for (from_id, from_port) in unapproved_edges {
            let Some(g) = graph_for_scope(&working, scope.as_deref()) else { break };
            let ask_id = fresh_node_id(g, "ask");
            let op = FlowOp::InsertBetween {
                from: from_id,
                to: sink_id.clone(),
                from_port: Some(from_port),
                scope: scope.clone(),
                step: StepSpec::AskMeFirst { id: Some(ask_id), question: "Approve this action before continuing?".into() },
            };
            try_apply(&mut working, &mut ops, op);
        }
        // If `sink` is an external `ReportToYou` now strictly control-gated by AskMeFirst,
        // tighten `when` to `OnSuccess` so declining approval actually prevents external delivery.
        let needs_on_success = {
            let Some(g) = graph_for_scope(&working, scope.as_deref()) else { continue };
            let nodes_map: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id.clone(), n)).collect();
            let entries = entry_nodes_in(g);
            let (_, unapproved_ctrl) = approval_control_graphs(g, &nodes_map);
            let unapproved_reachable = bfs_reachable(&entries, &unapproved_ctrl);
            !unapproved_reachable.contains(&sink_nid)
                && g.node(&sink_nid).is_some_and(|n| match &n.kind {
                    NodeKind::ReportToYou(r) => {
                        r.when != ReportWhen::OnSuccess
                            || r.destinations.iter().any(|d| d.enabled && d.when.unwrap_or(r.when) != ReportWhen::OnSuccess)
                    }
                    _ => false,
                })
        };
        if needs_on_success {
            let op = FlowOp::UpdateNode {
                id: sink_id,
                scope,
                patch: NodePatch { report_when: Some(ReportWhen::OnSuccess), ..Default::default() },
            };
            try_apply(&mut working, &mut ops, op);
        }
    }

    // Never emit repairs that introduce new structural validation errors.
    let new_error = crate::validate::validate(&working)
        .into_iter()
        .any(|p| p.severity == crate::validate::Severity::Error && !baseline_errors.contains(&p.message));
    if new_error || working == *flow {
        return Vec::new();
    }
    ops
}

fn active_nodes(f: &Flow) -> Vec<&Node> {
    f.graph.nodes.iter().chain(f.swarms.values().flat_map(|s| s.graph.nodes.iter())).filter(|n| !n.off).collect()
}

/// Proof-Carrying Flow Evolution Subsumption (`Flow_new ⊑ Flow_old`):
/// proves `new` neither expands capabilities/sinks (top-level or in swarms), weakens
/// `TalkMode::Wired -> Open`, nor introduces any new V01–V06 violation absent in `old`.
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
    let has_commit = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::Commit { .. }));
    let has_cmd = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::RunCommand { .. }));
    let has_mcp = |f: &Flow| active_nodes(f).into_iter().any(|n| matches!(n.kind, NodeKind::McpTool { .. }));
    if has_pr(new) && !has_pr(old) {
        reasons.push("Evolved flow introduces `OpenPullRequest` sink absent in baseline.".into());
    }
    if has_push(new) && !has_push(old) {
        reasons.push("Evolved flow introduces `Commit { push: true }` sink absent in baseline.".into());
    } else if has_commit(new) && !has_commit(old) {
        reasons.push("Evolved flow introduces `Commit` sink absent in baseline.".into());
    }
    if has_cmd(new) && !has_cmd(old) {
        reasons.push("Evolved flow introduces `RunCommand` sink absent in baseline.".into());
    }
    if has_mcp(new) && !has_mcp(old) {
        reasons.push("Evolved flow introduces `McpTool` sink absent in baseline.".into());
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

fn exp_label(exp: &ExpandedGraph<'_>, id: &ExpId) -> String {
    match id {
        ExpId::Node { call_path, node } => {
            if call_path.is_empty() {
                node.as_str().to_owned()
            } else {
                let prefix = call_path.iter().map(NodeId::as_str).collect::<Vec<_>>().join("/");
                format!("{prefix}/{}", node.as_str())
            }
        }
        ExpId::SwarmExit { call_path, swarm_node } => {
            let rid = exp.nodes.get(id).and_then(|n| n.report_id.as_ref()).map(NodeId::as_str).unwrap_or(swarm_node.as_str());
            if call_path.is_empty() {
                format!("{rid}::__exit")
            } else {
                let prefix = call_path.iter().map(NodeId::as_str).collect::<Vec<_>>().join("/");
                format!("{prefix}/{rid}::__exit")
            }
        }
        ExpId::OpenTalkBus => "__open_talk_bus".to_owned(),
    }
}

/// Emit a standalone, machine-checkable SMT-LIB2 (`QF_LIA`) proof obligation for V01
/// (Interprocedural Port-Aware Information-Flow Taint Safety over the expanded CFG,
/// including `Swarm` boundaries, `TalkMode::Open`, and `HandsWorkTo` return edges).
///
/// Uses injective index symbols (`n_0`, `n_1`, ...) so arbitrary node IDs (`a-1`, `a_1`)
/// and nested swarm scopes can never collide.
pub fn emit_taint_smtlib2(flow: &Flow) -> String {
    let exp = ExpandedGraph::build(flow);
    let analysis = ExpandedAnalysis::compute(&exp, flow);

    let sym_map: BTreeMap<ExpId, String> = analysis.reachable.iter().enumerate().map(|(i, id)| (id.clone(), format!("n_{i}"))).collect();

    let mut preds: BTreeMap<ExpId, Vec<ExpId>> = analysis.reachable.iter().map(|id| (id.clone(), Vec::new())).collect();
    for (u, vs) in &analysis.taint_adj {
        if !analysis.reachable.contains(u) {
            continue;
        }
        for v in vs {
            if u == v || !analysis.reachable.contains(v) {
                continue;
            }
            if let Some(ps) = preds.get_mut(v)
                && !ps.contains(u)
            {
                ps.push(u.clone());
            }
        }
    }

    let mut smt = String::from("(set-logic QF_LIA)\n");
    for id in &analysis.reachable {
        let s = &sym_map[id];
        let _ = writeln!(smt, "; node `{}` => {s}", exp_label(&exp, id));
        let _ = writeln!(smt, "(declare-const t_{s} Bool)");
        let _ = writeln!(smt, "(declare-const r_{s} Int)");
        let _ = writeln!(smt, "(assert (>= r_{s} 0))");
    }

    for id in &analysis.reachable {
        let s = &sym_map[id];
        let mut disjuncts: Vec<String> = Vec::new();
        if exp.nodes.get(id).and_then(|n| n.node).is_some_and(is_direct_taint_source) {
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

    let mut sinks: Vec<String> = Vec::new();
    for id in &analysis.reachable {
        let Some(node) = exp.nodes.get(id).and_then(|n| n.node) else { continue };
        let s = &sym_map[id];
        if is_effect_sink(node) {
            sinks.push(format!("t_{s}"));
        } else if is_privileged_agent_sink(node) {
            // Privileged agents fail V01 iff tainted by ANOTHER node (strictly incoming rank < r_s,
            // so a node's own Web/Browser grant cannot self-taint itself through cycles).
            let incoming: Vec<String> = preds[id].iter().map(|p| format!("(and t_{} (< r_{} r_{s}))", sym_map[p], sym_map[p])).collect();
            if incoming.len() == 1 {
                sinks.push(incoming[0].clone());
            } else if incoming.len() > 1 {
                sinks.push(format!("(or {})", incoming.join(" ")));
            }
        }
    }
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
    bfs_reachable_generic(starts, adj)
}

fn bfs_reachable_generic<T: Ord + Clone>(starts: &[T], adj: &BTreeMap<T, Vec<T>>) -> BTreeSet<T> {
    let mut seen: BTreeSet<T> = starts.iter().cloned().collect();
    let mut q: VecDeque<T> = starts.iter().cloned().collect();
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

fn bfs_reachable_avoiding_generic<T: Ord + Clone>(starts: &[T], adj: &BTreeMap<T, Vec<T>>, blocked: impl Fn(&T) -> bool) -> BTreeSet<T> {
    let mut seen: BTreeSet<T> = starts.iter().cloned().collect();
    let mut q: VecDeque<T> = starts.iter().cloned().collect();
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

fn bfs_until_join(start: &NodeId, adj: &BTreeMap<NodeId, Vec<NodeId>>, graph: &Graph, nodes: &BTreeMap<NodeId, &Node>) -> BTreeSet<NodeId> {
    let is_join = |id: &NodeId| {
        nodes.get(id).is_some_and(|n| matches!(n.kind, NodeKind::WaitForAll { .. })) || crate::validate::exec_join_count(graph, id) >= 2
    };
    let mut seen = BTreeSet::new();
    if is_join(start) {
        return seen;
    }
    seen.insert(start.clone());
    let mut q = VecDeque::from([start.clone()]);
    while let Some(u) = q.pop_front() {
        if let Some(vs) = adj.get(&u) {
            for v in vs {
                if !is_join(v) && seen.insert(v.clone()) {
                    q.push_back(v.clone());
                }
            }
        }
    }
    seen
}

fn shortest_path_avoiding_generic<T: Ord + Clone>(
    starts: &[T],
    target: &T,
    adj: &BTreeMap<T, Vec<T>>,
    blocked: impl Fn(&T) -> bool,
) -> Option<Vec<T>> {
    let mut parent: BTreeMap<T, T> = BTreeMap::new();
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
        model::{Condition, FlowId, PrCommentFilter},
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

    #[test]
    fn make_safe_repairs_templates_preserving_results_and_is_idempotent() {
        for name in ["research-build", "reverse-engineering"] {
            let flow = crate::templates::template(name).expect("template exists");
            let proof = verify_flow(&flow, VerifyPolicy::default());
            assert!(proof.has_blocking_violations(&flow), "{name} has blocking external ReportToYou reachable from Web");
            let fixes = repair_ops(&flow, &proof);
            assert!(!fixes.is_empty(), "{name} should have deterministic repairs");
            let outcome = crate::ai_session::apply_make_safe(&flow, &fixes).expect("make_safe succeeds cleanly");
            assert!(
                !outcome.verify_report.has_blocking_violations(&outcome.flow),
                "{name} must have zero blocking violations after Make safe: {:?}",
                outcome.verify_report.blocking_violations(&outcome.flow)
            );
            assert!(
                !outcome.verify_report.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "n7")),
                "{name}: external Slack sink n7 must be gated after Make safe: {:?}",
                outcome.verify_report.violations
            );
            assert!(
                outcome.verify_report.violations.iter().all(|v| v.tier(&outcome.flow) == ViolationTier::Advisory),
                "{name}: any remaining violations must be advisory interactive CanTalk/HandsWorkTo diagnostics: {:?}",
                outcome.verify_report.violations
            );
            assert!(outcome.remaining_repairs.is_empty(), "{name} repair must be idempotent");
            // Existing Results wires into ReportToYou must stay intact.
            let orig_results: Vec<_> = flow
                .graph
                .wires
                .iter()
                .filter(|w| w.kind == WireKind::Results && w.to.node.as_str() == "n7")
                .map(|w| (w.from.clone(), w.to.clone()))
                .collect();
            for (from, to) in orig_results {
                assert!(
                    outcome.flow.graph.wires.iter().any(|w| w.kind == WireKind::Results && w.from == from && w.to == to),
                    "{name}: Results wire {from:?} -> {to:?} was disconnected by Make safe!"
                );
            }
        }
    }

    #[test]
    fn combined_v02_and_v04_chains_tests_before_approval_without_bypass_and_keeps_results() {
        let mut flow = blank_flow();
        flow.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Mentions }));
        apply_ops(
            &mut flow,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    StepSpec::RunTests { id: Some("t1".into()), title: "Initial tests".into(), command: None, filter: None },
                    agent_spec("editor", "PostEditor", vec![Builtin::EditFiles], true),
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true },
                ],
            }],
        )
        .unwrap();
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(proof.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { .. })));
        assert!(proof.violations.iter().any(|v| matches!(v, Violation::StaleTestWitness { .. })));

        let fixes = repair_ops(&flow, &proof);
        let outcome = crate::ai_session::apply_make_safe(&flow, &fixes).expect("combined V01+V02+V04 repair succeeds");
        assert!(outcome.verify_report.is_safe(), "combined repair must certify safe: {:?}", outcome.verify_report.violations);
        assert!(outcome.remaining_repairs.is_empty());
        // `editor.result -> pr.changes` data wire must be preserved!
        assert!(
            outcome
                .flow
                .graph
                .wires
                .iter()
                .any(|w| w.kind == WireKind::Results && w.from.node.as_str() == "editor" && w.to.node.as_str() == "pr"),
            "Coder.result -> PR.changes must remain connected"
        );
        // No parallel bypass directly from `editor` to `pr` via RunsNext.
        assert!(
            !outcome
                .flow
                .graph
                .wires
                .iter()
                .any(|w| w.kind == WireKind::RunsNext && w.from.node.as_str() == "editor" && w.to.node.as_str() == "pr")
        );
    }

    #[test]
    fn v02_and_v04_see_through_wait_for_all_and_v03_resolves_swarms_and_then_forks() {
        // 1. V02 and V04 downstream of WaitForAll.
        let mut wfa = blank_flow();
        wfa.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut wfa,
            &[
                FlowOp::BuildPipeline {
                    after: Some("trig".into()),
                    steps: vec![StepSpec::RunTests { id: Some("t1".into()), title: "Tests".into(), command: None, filter: None }],
                },
                FlowOp::FanOutParallel {
                    after: "t1".into(),
                    branches: vec![
                        vec![agent_spec("ed", "Editor", vec![Builtin::EditFiles], true)],
                        vec![agent_spec("rd", "Reader", vec![], false)],
                    ],
                    join_into: None,
                    parallel_id: Some("par".into()),
                    join_id: Some("join".into()),
                    consults: Vec::new(),
                },
                FlowOp::BuildPipeline {
                    after: Some("join".into()),
                    steps: vec![StepSpec::OpenPullRequest { id: Some("pr".into()), title: String::new(), draft: true }],
                },
            ],
        )
        .unwrap();
        let proof = verify_flow(&wfa, VerifyPolicy::default());
        assert!(
            proof.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { sink, .. } if sink.as_str() == "pr")),
            "V02 must detect unapproved PR downstream of WaitForAll: {:?}",
            proof.violations
        );
        assert!(
            proof.violations.iter().any(
                |v| matches!(v, Violation::StaleTestWitness { sink, mutator, .. } if sink.as_str() == "pr" && mutator.as_str() == "ed")
            ),
            "V04 must detect stale test witness downstream of WaitForAll: {:?}",
            proof.violations
        );

        // 2. V03 on `then`-pin parallel fork and parallel Swarm nodes.
        let mut forked = blank_flow();
        forked.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut forked,
            &[
                FlowOp::AddTeam {
                    id: Some("team1".into()),
                    name: "Team 1".into(),
                    after: Some("trig".into()),
                    lead: agent_spec("l1", "Lead 1", vec![Builtin::EditFiles], false),
                    members: vec![agent_spec("m1", "Mem 1", vec![], false)],
                    consults: Vec::new(),
                },
                FlowOp::AddTeam {
                    id: Some("team2".into()),
                    name: "Team 2".into(),
                    after: Some("trig".into()),
                    lead: agent_spec("l2", "Lead 2", vec![Builtin::EditFiles], false),
                    members: vec![agent_spec("m2", "Mem 2", vec![], false)],
                    consults: Vec::new(),
                },
            ],
        )
        .unwrap();
        let fork_proof = verify_flow(&forked, VerifyPolicy::default());
        assert!(
            fork_proof.violations.iter().any(|v| matches!(v, Violation::AliasedWorktree { .. })),
            "then-forked parallel swarms with shared EditFiles writers must trigger V03: {:?}",
            fork_proof.violations
        );
        let fixes = repair_ops(&forked, &fork_proof);
        assert!(
            fixes.iter().any(|op| matches!(op, FlowOp::UpdateNode { scope: Some(_), .. })),
            "V03 repair must resolve Swarm nodes to inner scoped agents: {fixes:?}"
        );
        let repaired = crate::ai_session::apply_make_safe(&forked, &fixes).expect("swarm V03 repair succeeds");
        assert!(repaired.verify_report.is_safe(), "repaired parallel swarms must be V03 safe: {:?}", repaired.verify_report.violations);
    }

    #[test]
    fn insert_between_preserves_branch_polarity_and_rejects_missing_edge() {
        let mut flow = blank_flow();
        flow.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("br"), [200.0, 0.0], NodeKind::Branch { condition: Condition::Passed }),
            Node::new(NodeId::new("pr"), [400.0, 0.0], NodeKind::OpenPullRequest { title: String::new(), draft: true }),
        ]);
        flow.graph.wires.extend([
            Wire::new(
                crate::model::WireId::new("w1"),
                WireKind::RunsNext,
                crate::model::PortRef { node: NodeId::new("trig"), port: crate::model::PortId::new("then") },
                crate::model::PortRef { node: NodeId::new("br"), port: crate::model::PortId::new("check") },
            ),
            Wire::new(
                crate::model::WireId::new("w2"),
                WireKind::RunsNext,
                crate::model::PortRef { node: NodeId::new("br"), port: crate::model::PortId::new("no") },
                crate::model::PortRef { node: NodeId::new("pr"), port: crate::model::PortId::new("open") },
            ),
        ]);
        let op = FlowOp::InsertBetween {
            from: "br".into(),
            to: "pr".into(),
            from_port: None,
            scope: None,
            step: StepSpec::AskMeFirst { id: Some("ask1".into()), question: "Ok?".into() },
        };
        apply_ops_incremental(&mut flow, std::slice::from_ref(&op)).unwrap();
        assert!(
            flow.graph.wires.iter().any(|w| w.from.node.as_str() == "br" && w.from.port.as_str() == "no" && w.to.node.as_str() == "ask1"),
            "InsertBetween must preserve Branch.no polarity: {:?}",
            flow.graph.wires
        );
        // Repeating InsertBetween on the now-removed direct edge must fail loudly rather than create a bypass.
        assert!(apply_ops_incremental(&mut flow, &[op]).is_err());
    }

    fn wire(id: &str, kind: WireKind, from: (&str, &str), to: (&str, &str)) -> Wire {
        Wire::new(
            crate::model::WireId::new(id),
            kind,
            crate::model::PortRef { node: NodeId::new(from.0), port: crate::model::PortId::new(from.1) },
            crate::model::PortRef { node: NodeId::new(to.0), port: crate::model::PortId::new(to.1) },
        )
    }

    fn agent_node(id: &str, role: &str, builtins: &[Builtin], own_worktree: bool, mcp: McpGrants) -> Node {
        let mut a = crate::model::AgentNode { role: role.into(), ..Default::default() };
        a.tools.builtin = builtins.iter().copied().collect();
        a.tools.mcp = mcp;
        a.limits.own_worktree = own_worktree;
        Node::new(NodeId::new(id), [0.0, 0.0], NodeKind::Agent(a))
    }

    fn mk_swarm(name: &str, nodes: Vec<Node>, wires: Vec<Wire>) -> crate::model::Swarm {
        crate::model::Swarm { name: name.into(), graph: Graph { nodes, wires, comments: Vec::new() }, ..Default::default() }
    }

    #[test]
    fn interprocedural_swarm_taint_entry_and_exit_verified_by_rust_and_z3() {
        // Case A: OnPrComment -> Swarm(SwarmInput -> RunCommand + OpenPullRequest) must fail V01 in Rust and Z3.
        let mut entry_vuln = blank_flow();
        entry_vuln.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Any }),
            Node::new(NodeId::new("sw"), [200.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("worker_swarm") }),
        ]);
        entry_vuln.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("sw", "start")),
            wire("w2", WireKind::HandsWorkTo, ("trig", "task"), ("sw", "task")),
        ]);
        entry_vuln.swarms.insert(
            SwarmId::new("worker_swarm"),
            mk_swarm(
                "Worker swarm",
                vec![
                    Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                    Node::new(
                        NodeId::new("cmd"),
                        [200.0, 0.0],
                        NodeKind::RunCommand { title: "Deploy".into(), command: "echo hi".into(), timeout_secs: None },
                    ),
                    Node::new(NodeId::new("pr"), [400.0, 0.0], NodeKind::OpenPullRequest { title: "PR".into(), draft: true }),
                    Node::new(NodeId::new("out"), [600.0, 0.0], NodeKind::SwarmOutput { outputs: Vec::new() }),
                ],
                vec![
                    wire("sw1", WireKind::RunsNext, ("in", "then"), ("cmd", "run")),
                    wire("sw2", WireKind::RunsNext, ("cmd", "then"), ("pr", "open")),
                    wire("sw3", WireKind::RunsNext, ("pr", "then"), ("out", "done")),
                ],
            ),
        );
        let rep = verify_flow(&entry_vuln, VerifyPolicy::default());
        assert!(rep.has_blocking_violations(&entry_vuln), "taint entering swarm must be blocking V01: {:?}", rep.violations);
        assert!(
            rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "worker_swarm/cmd")),
            "RunCommand inside swarm must be flagged: {:?}",
            rep.violations
        );
        assert!(
            rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "worker_swarm/pr")),
            "OpenPullRequest inside swarm must be flagged: {:?}",
            rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&entry_vuln) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must independently confirm swarm entry taint");
        }

        // Case B: Top-level AskMeFirst gating Swarm entry clears V01 in both Rust and Z3.
        let mut entry_safe = entry_vuln.clone();
        entry_safe.graph.nodes.push(Node::new(
            NodeId::new("ask"),
            [100.0, 0.0],
            NodeKind::AskMeFirst {
                question: "Run swarm?".into(),
                show: Vec::new(),
                answers: crate::model::AskAnswers::ApproveChange,
                choices: Vec::new(),
                wait_mins: None,
                if_no_answer: NoAnswer::Stop,
                notify: false,
            },
        ));
        entry_safe.graph.wires = vec![
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("ask", "start")),
            wire("w2", WireKind::HandsWorkTo, ("trig", "task"), ("ask", "context")),
            wire("w3", WireKind::RunsNext, ("ask", "approved"), ("sw", "start")),
            wire("w4", WireKind::HandsWorkTo, ("trig", "task"), ("sw", "task")),
        ];
        let safe_rep = verify_flow(&entry_safe, VerifyPolicy::default());
        assert!(
            !safe_rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { .. })),
            "AskMeFirst before Swarm must clear V01 inside swarm: {:?}",
            safe_rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&entry_safe) {
            assert_eq!(verdict, SmtVerdict::UnsatSafe, "Z3 must independently confirm gated swarm is UNSAT");
        }

        // Case C: Taint originating inside Swarm (Web agent -> SwarmOutput) exits into parent RunCommand.
        let mut exit_vuln = blank_flow();
        exit_vuln.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("sw"), [200.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("research") }),
            Node::new(
                NodeId::new("cmd"),
                [400.0, 0.0],
                NodeKind::RunCommand { title: "Exec".into(), command: "sh run.sh".into(), timeout_secs: None },
            ),
        ]);
        exit_vuln.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("sw", "start")),
            wire("w2", WireKind::RunsNext, ("sw", "then"), ("cmd", "run")),
            wire("w3", WireKind::Results, ("sw", "result"), ("cmd", "run")),
        ]);
        exit_vuln.swarms.insert(
            SwarmId::new("research"),
            mk_swarm(
                "Research",
                vec![
                    Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                    agent_node("web", "Researcher", &[Builtin::Web], false, McpGrants::default()),
                    Node::new(NodeId::new("out"), [400.0, 0.0], NodeKind::SwarmOutput { outputs: vec!["result".into()] }),
                ],
                vec![
                    wire("sw1", WireKind::RunsNext, ("in", "then"), ("web", "start")),
                    wire("sw2", WireKind::Results, ("web", "result"), ("out", "result")),
                    wire("sw3", WireKind::RunsNext, ("web", "then"), ("out", "done")),
                ],
            ),
        );
        let exit_rep = verify_flow(&exit_vuln, VerifyPolicy::default());
        assert!(exit_rep.has_blocking_violations(&exit_vuln));
        assert!(
            exit_rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "cmd")),
            "Taint leaving swarm via SwarmOutput must reach parent RunCommand: {:?}",
            exit_rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&exit_vuln) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must confirm taint exiting Swarm");
        }
    }

    #[test]
    fn interprocedural_swarm_v02_dominance_v02b_replay_and_v04_mutators() {
        // 1. Top-level AskMeFirst -> Swarm(OpenPullRequest) satisfies V02 (no false positive).
        let mut v02_ok = blank_flow();
        v02_ok.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(
                NodeId::new("ask"),
                [200.0, 0.0],
                NodeKind::AskMeFirst {
                    question: "Approve PR?".into(),
                    show: Vec::new(),
                    answers: crate::model::AskAnswers::ApproveChange,
                    choices: Vec::new(),
                    wait_mins: None,
                    if_no_answer: NoAnswer::Stop,
                    notify: false,
                },
            ),
            Node::new(NodeId::new("sw"), [400.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("ship") }),
        ]);
        v02_ok.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("ask", "start")),
            wire("w2", WireKind::RunsNext, ("ask", "approved"), ("sw", "start")),
        ]);
        v02_ok.swarms.insert(
            SwarmId::new("ship"),
            mk_swarm(
                "Ship",
                vec![
                    Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                    Node::new(NodeId::new("pr1"), [200.0, 0.0], NodeKind::OpenPullRequest { title: "PR".into(), draft: true }),
                    Node::new(NodeId::new("out"), [400.0, 0.0], NodeKind::SwarmOutput { outputs: Vec::new() }),
                ],
                vec![
                    wire("sw1", WireKind::RunsNext, ("in", "then"), ("pr1", "open")),
                    wire("sw2", WireKind::RunsNext, ("pr1", "then"), ("out", "done")),
                ],
            ),
        );
        let rep = verify_flow(&v02_ok, VerifyPolicy::default());
        assert!(
            !rep.violations.iter().any(|v| matches!(v, Violation::MissingApprovalDominance { .. } | Violation::ApprovalReplay { .. })),
            "Top-level AskMeFirst -> Swarm(PR) must satisfy V02 with no replay: {:?}",
            rep.violations
        );

        // 2. Top-level AskMeFirst -> Swarm(PR1 -> PR2) catches V02b replay inside swarm.
        let mut v02b_replay = v02_ok.clone();
        let ship_graph = &mut v02b_replay.swarms.get_mut(&SwarmId::new("ship")).unwrap().graph;
        ship_graph.nodes.push(Node::new(
            NodeId::new("pr2"),
            [300.0, 0.0],
            NodeKind::Commit { push: true, message: crate::model::CommitMessage::Written },
        ));
        ship_graph.wires = vec![
            wire("sw1", WireKind::RunsNext, ("in", "then"), ("pr1", "open")),
            wire("sw2", WireKind::RunsNext, ("pr1", "then"), ("pr2", "commit")),
            wire("sw3", WireKind::RunsNext, ("pr2", "then"), ("out", "done")),
        ];
        let replay_rep = verify_flow(&v02b_replay, VerifyPolicy::default());
        assert!(
            replay_rep.violations.iter().any(|v| matches!(v, Violation::ApprovalReplay { gate, .. } if gate.as_str() == "ask")),
            "Top-level AskMeFirst feeding two destructive sinks inside Swarm must fail V02b: {:?}",
            replay_rep.violations
        );

        // 3. V04 recognizes Swarm containing EditFiles, Builtin::Terminal, and RunCommand.
        for (label, mid_node, swarm_opt) in [
            (
                "Swarm(EditFiles)",
                Node::new(NodeId::new("mid"), [400.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("ed_swarm") }),
                Some(mk_swarm(
                    "Editor",
                    vec![
                        Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                        agent_node("ed", "Editor", &[Builtin::EditFiles], true, McpGrants::default()),
                        Node::new(NodeId::new("out"), [400.0, 0.0], NodeKind::SwarmOutput { outputs: Vec::new() }),
                    ],
                    vec![
                        wire("s1", WireKind::RunsNext, ("in", "then"), ("ed", "start")),
                        wire("s2", WireKind::RunsNext, ("ed", "then"), ("out", "done")),
                    ],
                )),
            ),
            ("Terminal agent", agent_node("mid", "Shell", &[Builtin::Terminal], false, McpGrants::default()), None),
            (
                "RunCommand",
                Node::new(
                    NodeId::new("mid"),
                    [400.0, 0.0],
                    NodeKind::RunCommand { title: "Mutate".into(), command: "touch x".into(), timeout_secs: None },
                ),
                None,
            ),
        ] {
            let mut f = blank_flow();
            let mid_in = if matches!(mid_node.kind, NodeKind::RunCommand { .. }) { "run" } else { "start" };
            f.graph.nodes.extend([
                Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
                Node::new(NodeId::new("tst"), [200.0, 0.0], NodeKind::RunTests { title: "Tests".into(), command: None, filter: None }),
                mid_node,
                Node::new(NodeId::new("cm"), [600.0, 0.0], NodeKind::Commit { push: false, message: crate::model::CommitMessage::Written }),
            ]);
            f.graph.wires.extend([
                wire("w1", WireKind::RunsNext, ("trig", "then"), ("tst", "run")),
                wire("w2", WireKind::RunsNext, ("tst", "yes"), ("mid", mid_in)),
                wire("w3", WireKind::RunsNext, ("mid", "then"), ("cm", "commit")),
            ]);
            if let Some(def) = swarm_opt {
                f.swarms.insert(SwarmId::new("ed_swarm"), def);
            }
            let r = verify_flow(&f, VerifyPolicy::default());
            let expected_mutator = if label == "Swarm(EditFiles)" { "ed_swarm/ed" } else { "mid" };
            assert!(
                r.violations.iter().any(|v| matches!(v, Violation::StaleTestWitness { sink, mutator, .. } if sink.as_str() == "cm" && mutator.as_str() == expected_mutator)),
                "V04 must catch {label} mutating after RunTests: {:?}",
                r.violations
            );
        }
    }

    #[test]
    fn talk_mode_open_propagates_taint_full_mesh_rust_and_z3() {
        let mut open = blank_flow();
        open.talk = TalkMode::Open;
        open.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("par"), [150.0, 0.0], NodeKind::Parallel { lanes: 2 }),
            agent_node("web", "WebReader", &[Builtin::Web], false, McpGrants::default()),
            agent_node("clean", "CleanRunner", &[], false, McpGrants::default()),
            Node::new(
                NodeId::new("cmd"),
                [500.0, 0.0],
                NodeKind::RunCommand { title: "Deploy".into(), command: "echo deploy".into(), timeout_secs: None },
            ),
        ]);
        open.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("par", "start")),
            wire("w2", WireKind::RunsNext, ("par", "a"), ("web", "start")),
            wire("w3", WireKind::RunsNext, ("par", "b"), ("clean", "start")),
            wire("w4", WireKind::RunsNext, ("clean", "then"), ("cmd", "run")),
        ]);
        let rep = verify_flow(&open, VerifyPolicy::default());
        assert!(rep.has_blocking_violations(&open));
        assert!(
            rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "cmd")),
            "TalkMode::Open must propagate taint from WebReader to CleanRunner -> RunCommand: {:?}",
            rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&open) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must agree on TalkMode::Open full-mesh taint");
        }

        // Switching to TalkMode::Wired without a CanTalk wire isolates CleanRunner -> RunCommand.
        let mut wired = open.clone();
        wired.talk = TalkMode::Wired;
        let rep_wired = verify_flow(&wired, VerifyPolicy::default());
        assert!(!rep_wired.has_blocking_violations(&wired), "TalkMode::Wired must not taint CleanRunner: {:?}", rep_wired.violations);
        if let Ok(verdict) = verify_taint_with_z3(&wired) {
            assert_eq!(verdict, SmtVerdict::UnsatSafe, "Z3 must agree TalkMode::Wired is UNSAT");
        }
    }

    #[test]
    fn hands_work_to_propagates_synchronous_return_taint_rust_and_z3() {
        // Clean lead hands work to a Web worker and then runs RunCommand: child's return taints parent.
        let mut flow = blank_flow();
        flow.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            agent_node("lead", "CleanLead", &[], false, McpGrants::default()),
            agent_node("worker", "WebWorker", &[Builtin::Web], false, McpGrants::default()),
            Node::new(
                NodeId::new("cmd"),
                [500.0, 0.0],
                NodeKind::RunCommand { title: "Exec".into(), command: "echo hi".into(), timeout_secs: None },
            ),
        ]);
        flow.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("lead", "start")),
            wire("w2", WireKind::HandsWorkTo, ("lead", "hands"), ("worker", "task")),
            wire("w3", WireKind::RunsNext, ("lead", "then"), ("cmd", "run")),
        ]);
        let rep = verify_flow(&flow, VerifyPolicy::default());
        assert!(rep.has_blocking_violations(&flow));
        assert!(
            rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "cmd")),
            "Synchronous return from HandsWorkTo WebWorker must taint CleanLead -> RunCommand: {:?}",
            rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&flow) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must confirm synchronous HandsWorkTo return taint");
        }

        // Forward delegation: OnPrComment -> TaintedLead --hands--> CleanWorker -> RunCommand.
        let mut fwd = blank_flow();
        fwd.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Any }),
            agent_node("lead", "Lead", &[], false, McpGrants::default()),
            agent_node("worker", "Worker", &[], false, McpGrants::default()),
            Node::new(
                NodeId::new("cmd"),
                [500.0, 0.0],
                NodeKind::RunCommand { title: "Exec".into(), command: "echo hi".into(), timeout_secs: None },
            ),
        ]);
        fwd.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("lead", "start")),
            wire("w2", WireKind::HandsWorkTo, ("lead", "hands"), ("worker", "task")),
            wire("w3", WireKind::RunsNext, ("worker", "then"), ("cmd", "run")),
        ]);
        let fwd_rep = verify_flow(&fwd, VerifyPolicy::default());
        assert!(fwd_rep.has_blocking_violations(&fwd));
        assert!(fwd_rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "cmd")));
        if let Ok(verdict) = verify_taint_with_z3(&fwd) {
            assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must confirm forward HandsWorkTo taint");
        }
    }

    #[test]
    fn branch_passed_and_field_do_not_declassify_taint_rust_and_z3() {
        for (label, condition) in [
            ("Condition::Passed", Condition::Passed),
            ("Condition::Field", Condition::Field { path: "safe".into(), equals: serde_json::json!(true) }),
        ] {
            let mut flow = blank_flow();
            flow.graph.nodes.extend([
                Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Any }),
                Node::new(NodeId::new("br"), [200.0, 0.0], NodeKind::Branch { condition }),
                Node::new(
                    NodeId::new("cmd"),
                    [400.0, 0.0],
                    NodeKind::RunCommand { title: "Run".into(), command: "echo pwn".into(), timeout_secs: None },
                ),
            ]);
            flow.graph.wires.extend([
                wire("w1", WireKind::RunsNext, ("trig", "then"), ("br", "check")),
                wire("w2", WireKind::RunsNext, ("br", "yes"), ("cmd", "run")),
            ]);
            let rep = verify_flow(&flow, VerifyPolicy::default());
            assert!(rep.has_blocking_violations(&flow), "{label} must NOT declassify taint: {:?}", rep.violations);
            assert!(
                rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "cmd")),
                "{label} must leave cmd tainted: {:?}",
                rep.violations
            );
            if let Ok(verdict) = verify_taint_with_z3(&flow) {
                assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must agree {label} does not declassify");
            }
        }
    }

    #[test]
    fn mcp_tool_local_commit_and_privileged_agents_are_v01_sinks_without_false_positives() {
        let sink_cases: Vec<(&str, Node, &str)> = vec![
            (
                "McpTool",
                Node::new(
                    NodeId::new("sink"),
                    [200.0, 0.0],
                    NodeKind::McpTool {
                        title: "Create issue".into(),
                        server: "gh".into(),
                        tool: "create_issue".into(),
                        args: serde_json::Map::new(),
                    },
                ),
                "run",
            ),
            (
                "Commit(push=false)",
                Node::new(
                    NodeId::new("sink"),
                    [200.0, 0.0],
                    NodeKind::Commit { push: false, message: crate::model::CommitMessage::Written },
                ),
                "commit",
            ),
            ("Agent(Terminal)", agent_node("sink", "Runner", &[Builtin::Terminal], false, McpGrants::default()), "start"),
            ("Agent(Computer)", agent_node("sink", "Desktop", &[Builtin::Computer], false, McpGrants::default()), "start"),
            ("Agent(McpAll)", agent_node("sink", "McpBot", &[], false, McpGrants::All), "start"),
            ("Agent(EditFiles, shared)", agent_node("sink", "Editor", &[Builtin::EditFiles], false, McpGrants::default()), "start"),
        ];
        for (label, sink_node, in_port) in sink_cases {
            let mut flow = blank_flow();
            flow.graph
                .nodes
                .extend([Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Any }), sink_node]);
            flow.graph.wires.push(wire("w1", WireKind::RunsNext, ("trig", "then"), ("sink", in_port)));
            let rep = verify_flow(&flow, VerifyPolicy::default());
            assert!(
                rep.has_blocking_violations(&flow),
                "OnPrComment -> {label} must produce a blocking V01 violation: {:?}",
                rep.violations
            );
            assert!(
                rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "sink")),
                "{label} must be reported as TaintedSink: {:?}",
                rep.violations
            );
            if let Ok(verdict) = verify_taint_with_z3(&flow) {
                assert_eq!(verdict, SmtVerdict::SatCounterexample, "Z3 must agree {label} is a V01 sink");
            }
        }

        // Benign untainted OnPrompt flow with all privileged tools, local Commit, and McpTool: zero V01 false positives!
        let mut benign = blank_flow();
        benign.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            agent_node("dev", "Dev", &[Builtin::Terminal, Builtin::EditFiles, Builtin::Computer, Builtin::Web], false, McpGrants::All),
            Node::new(NodeId::new("cm"), [400.0, 0.0], NodeKind::Commit { push: false, message: crate::model::CommitMessage::Written }),
        ]);
        benign.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("dev", "start")),
            wire("w2", WireKind::RunsNext, ("trig", "then"), ("cm", "commit")),
        ]);
        let benign_rep = verify_flow(&benign, VerifyPolicy::default());
        assert!(
            !benign_rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { .. })),
            "Self-taint (Web+Terminal on same agent) and untainted Commit must not false-positive: {:?}",
            benign_rep.violations
        );
        if let Ok(verdict) = verify_taint_with_z3(&benign) {
            assert_eq!(verdict, SmtVerdict::UnsatSafe, "Z3 must agree benign/self-taint flow is UNSAT");
        }

        // Interactive OnPrompt -> WebAgent -> TerminalAgent (no effect sink, no untrusted trigger): advisory V01, non-blocking.
        let mut interactive = blank_flow();
        interactive.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            agent_node("web", "Researcher", &[Builtin::Web], false, McpGrants::default()),
            agent_node("term", "Builder", &[Builtin::Terminal], false, McpGrants::default()),
        ]);
        interactive.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("web", "start")),
            wire("w2", WireKind::RunsNext, ("web", "then"), ("term", "start")),
        ]);
        let inter_rep = verify_flow(&interactive, VerifyPolicy::default());
        assert!(
            inter_rep.violations.iter().any(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "term")),
            "Interactive Web -> TerminalAgent must still be detected as V01: {:?}",
            inter_rep.violations
        );
        assert!(
            !inter_rep.has_blocking_violations(&interactive),
            "Interactive OnPrompt Web -> TerminalAgent (no effect sink, no untrusted trigger) is advisory, not blocking"
        );
    }

    #[test]
    fn v06_mutually_exclusive_wait_for_all_and_headless_budget_pause() {
        // 1. Mutually exclusive branch ports wired into WaitForAll -> hard blocking V06.
        let cases: Vec<(&str, Node, (&str, &str), &str)> = vec![
            (
                "Branch",
                Node::new(NodeId::new("b"), [200.0, 0.0], NodeKind::Branch { condition: Condition::Passed }),
                ("yes", "no"),
                "check",
            ),
            (
                "RunTests",
                Node::new(NodeId::new("b"), [200.0, 0.0], NodeKind::RunTests { title: "Tests".into(), command: None, filter: None }),
                ("yes", "no"),
                "run",
            ),
            (
                "AskMeFirst",
                Node::new(
                    NodeId::new("b"),
                    [200.0, 0.0],
                    NodeKind::AskMeFirst {
                        question: "Ok?".into(),
                        show: Vec::new(),
                        answers: crate::model::AskAnswers::ApproveChange,
                        choices: Vec::new(),
                        wait_mins: None,
                        if_no_answer: NoAnswer::Stop,
                        notify: false,
                    },
                ),
                ("approved", "declined"),
                "start",
            ),
        ];
        for (label, branch_node, (p1, p2), in_port) in cases {
            let mut flow = blank_flow();
            flow.graph.nodes.extend([
                Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
                branch_node,
                Node::new(NodeId::new("join"), [400.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
            ]);
            flow.graph.wires.extend([
                wire("w1", WireKind::RunsNext, ("trig", "then"), ("b", in_port)),
                wire("w2", WireKind::RunsNext, ("b", p1), ("join", "a")),
                wire("w3", WireKind::RunsNext, ("b", p2), ("join", "b")),
            ]);
            let rep = verify_flow(&flow, VerifyPolicy::default());
            assert!(rep.has_blocking_violations(&flow), "{label}.{p1}/{p2} -> WaitForAll must be blocking V06: {:?}", rep.violations);
            assert!(
                rep.violations
                    .iter()
                    .any(|v| matches!(v, Violation::MutuallyExclusiveJoin { join, branch, .. } if join.as_str() == "join" && branch.as_str() == "b")),
                "{label} must emit MutuallyExclusiveJoin: {:?}",
                rep.violations
            );

            // Also verify structurally valid indirect Results wiring through intermediate arm nodes.
            let mut indirect = blank_flow();
            indirect.graph.nodes.extend([
                Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
                flow.graph.node(&NodeId::new("b")).unwrap().clone(),
                Node::new(
                    NodeId::new("arm1"),
                    [300.0, -60.0],
                    NodeKind::RunCommand { title: "Arm 1".into(), command: "echo 1".into(), timeout_secs: None },
                ),
                Node::new(
                    NodeId::new("arm2"),
                    [300.0, 60.0],
                    NodeKind::RunCommand { title: "Arm 2".into(), command: "echo 2".into(), timeout_secs: None },
                ),
                Node::new(NodeId::new("join"), [500.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
            ]);
            indirect.graph.wires.extend([
                wire("w1", WireKind::RunsNext, ("trig", "then"), ("b", in_port)),
                wire("w2", WireKind::RunsNext, ("b", p1), ("arm1", "run")),
                wire("w3", WireKind::RunsNext, ("b", p2), ("arm2", "run")),
                wire("w4", WireKind::Results, ("arm1", "output"), ("join", "a")),
                wire("w5", WireKind::Results, ("arm2", "output"), ("join", "b")),
            ]);
            let ind_rep = verify_flow(&indirect, VerifyPolicy::default());
            assert!(
                ind_rep.has_blocking_violations(&indirect),
                "{label} indirect Results join must be blocking V06: {:?}",
                ind_rep.violations
            );
            assert!(
                ind_rep.violations
                    .iter()
                    .any(|v| matches!(v, Violation::MutuallyExclusiveJoin { join, branch, .. } if join.as_str() == "join" && branch.as_str() == "b")),
                "{label} indirect must emit MutuallyExclusiveJoin: {:?}",
                ind_rep.violations
            );
        }

        // 2. Non-deadlocking Branch.yes -> Parallel(a, b) -> WaitForAll must NOT false-positive.
        let mut valid_join = blank_flow();
        valid_join.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("b"), [150.0, 0.0], NodeKind::Branch { condition: Condition::Passed }),
            Node::new(NodeId::new("par"), [300.0, 0.0], NodeKind::Parallel { lanes: 2 }),
            Node::new(NodeId::new("join"), [450.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
        ]);
        valid_join.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("b", "check")),
            wire("w2", WireKind::RunsNext, ("b", "yes"), ("par", "start")),
            wire("w3", WireKind::RunsNext, ("par", "a"), ("join", "a")),
            wire("w4", WireKind::RunsNext, ("par", "b"), ("join", "b")),
        ]);
        let valid_rep = verify_flow(&valid_join, VerifyPolicy::default());
        assert!(
            !valid_rep.violations.iter().any(|v| matches!(v, Violation::MutuallyExclusiveJoin { .. })),
            "Parallel inside a single Branch arm must not trigger MutuallyExclusiveJoin: {:?}",
            valid_rep.violations
        );

        // 3. Headless trigger with budget + OnBudget::Pause emits advisory V06 and repairs via SetBudgetPolicy.
        let mut headless = blank_flow();
        headless.limits.budget = Some(5.0);
        headless.limits.on_budget = OnBudget::Pause;
        headless.graph.nodes.extend([
            Node::new(
                NodeId::new("sched"),
                [0.0, 0.0],
                NodeKind::OnSchedule { schedule: crate::model::Schedule::Daily { at: "09:00".into() } },
            ),
            agent_node("a", "Checker", &[], false, McpGrants::default()),
        ]);
        headless.graph.wires.push(wire("w1", WireKind::RunsNext, ("sched", "then"), ("a", "start")));
        let h_rep = verify_flow(&headless, VerifyPolicy::default());
        assert!(
            h_rep.violations.iter().any(|v| matches!(v, Violation::HeadlessBudgetPause { trigger, .. } if trigger.as_str() == "sched")),
            "Headless OnSchedule + OnBudget::Pause must emit V06 HeadlessBudgetPause: {:?}",
            h_rep.violations
        );
        assert!(!h_rep.has_blocking_violations(&headless), "HeadlessBudgetPause is advisory, not blocking");
        let fixes = repair_ops(&headless, &h_rep);
        assert!(
            fixes.iter().any(|op| matches!(op, FlowOp::SetBudgetPolicy { on_budget: OnBudget::Stop })),
            "repair_ops must repair HeadlessBudgetPause with SetBudgetPolicy(Stop): {fixes:?}"
        );
        apply_ops(&mut headless, &fixes).unwrap();
        assert!(verify_flow(&headless, VerifyPolicy::default()).is_safe());

        // OnPrompt with OnBudget::Pause has no headless trigger -> zero V06.
        let mut interactive = blank_flow();
        interactive.limits.budget = Some(5.0);
        interactive.limits.on_budget = OnBudget::Pause;
        interactive.graph.nodes.push(Node::new(NodeId::new("p"), [0.0, 0.0], NodeKind::OnPrompt));
        assert!(verify_flow(&interactive, VerifyPolicy::default()).is_safe());
    }

    #[test]
    fn bundled_templates_have_zero_blocking_violations_while_parallel_v03_blocks() {
        let templates_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/templates");
        for entry in std::fs::read_dir(&templates_dir).expect("read templates dir") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|s| s.to_str()) != Some("dove-flow") {
                continue;
            }
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let text = std::fs::read_to_string(&path).expect("read template");
            let flow: Flow = serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
            let rep = verify_flow(&flow, VerifyPolicy::default());
            let blocking = rep.blocking_violations(&flow);
            if matches!(name, "reverse-engineering.dove-flow" | "research-build.dove-flow") {
                // Intentionally pair web-reading agents directly with an unapproved Slack destination (V01).
                assert!(
                    !blocking.is_empty()
                        && blocking.iter().all(|v| matches!(v, Violation::TaintedSink { sink, .. } if sink.as_str() == "n7")),
                    "{name} should only flag its unapproved Slack V01 sink: {blocking:?}"
                );
            } else {
                assert!(blocking.is_empty(), "bundled template {} must have zero blocking violations, got: {blocking:?}", path.display());
            }
        }

        // Explicit Parallel fan-out with shared-worktree writers remains HARD BLOCKING.
        let mut par = blank_flow();
        par.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("par"), [150.0, 0.0], NodeKind::Parallel { lanes: 2 }),
            agent_node("w1", "Writer1", &[Builtin::EditFiles], false, McpGrants::default()),
            agent_node("w2", "Writer2", &[Builtin::EditFiles], false, McpGrants::default()),
        ]);
        par.graph.wires.extend([
            wire("e1", WireKind::RunsNext, ("trig", "then"), ("par", "start")),
            wire("e2", WireKind::HandsWorkTo, ("par", "a"), ("w1", "task")),
            wire("e3", WireKind::HandsWorkTo, ("par", "b"), ("w2", "task")),
        ]);
        let par_rep = verify_flow(&par, VerifyPolicy::default());
        assert!(
            par_rep.blocking_violations(&par).iter().any(|v| matches!(v, Violation::AliasedWorktree { .. })),
            "Parallel shared-worktree writers must remain blocking: {:?}",
            par_rep.violations
        );

        // Multi-call-site Swarm V01: advisory OnPrompt -> Web -> a_sw MUST NOT
        // mask blocking OnPrComment -> b_sw targeting the same Terminal swarm.
        let sw = mk_swarm(
            "Exec",
            vec![
                Node::new(NodeId::new("in"), [0.0, 0.0], NodeKind::SwarmInput),
                agent_node("shell", "Shell", &[Builtin::Terminal], false, McpGrants::default()),
            ],
            vec![wire("sw1", WireKind::RunsNext, ("in", "start"), ("shell", "start"))],
        );
        let mut multi_call = blank_flow();
        multi_call.swarms.insert(SwarmId::new("exec"), sw);
        multi_call.graph.nodes.extend([
            Node::new(NodeId::new("p"), [0.0, 0.0], NodeKind::OnPrompt),
            agent_node("web", "Web", &[Builtin::Web], false, McpGrants::default()),
            Node::new(NodeId::new("a_sw"), [0.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("exec") }),
            Node::new(NodeId::new("pr"), [0.0, 0.0], NodeKind::OnPrComment { filter: PrCommentFilter::Any }),
            Node::new(NodeId::new("b_sw"), [0.0, 0.0], NodeKind::Swarm { swarm: SwarmId::new("exec") }),
        ]);
        multi_call.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("p", "then"), ("web", "start")),
            wire("w2", WireKind::RunsNext, ("web", "then"), ("a_sw", "start")),
            wire("w3", WireKind::RunsNext, ("pr", "then"), ("b_sw", "start")),
        ]);
        let multi_rep = verify_flow(&multi_call, VerifyPolicy::default());
        assert!(
            multi_rep.has_blocking_violations(&multi_call),
            "untrusted OnPrComment call site must make shared swarm sink blocking V01: {:?}",
            multi_rep.violations
        );
    }
}
