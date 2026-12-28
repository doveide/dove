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
//!      `TalkMode::Wired -> Open`, nor introduces any new V01–V09 violation absent in `old`.
//!    - **V06 (Liveness & Deadlock Checks):** Provably flags `WaitForAll` joins wired to mutually
//!      exclusive branch ports (`Branch.yes`/`no`, `RunTests.yes`/`no`, `Build.yes`/`no`,
//!      `AskMeFirst.approved`/`declined`, `LoopUntil.done`/`gaveUp`, tool `then`/`failed`) as a
//!      hard error, and emits an advisory diagnostic for background/headless triggers configured
//!      with `OnBudget::Pause`.
//!    - **V07 (Static Worktree Lifecycle & Conflict Gating):** Proves isolated agents
//!      (`own_worktree: true`) with `merge: Some(MergeMode::Review)` never feed into
//!      `Commit`/`OpenPullRequest` (blocking), and advises when isolated merging agents publish
//!      without an intermediate verification/approval/branch gate (with deterministic 1-click
//!      `repair_ops`).
//!    - **V08 (Static Output-Schema ↔ `Condition::Field` Verification):** Validates every
//!      agent's JSON Schema / JTD `output` schema and verifies dot-separated `Condition::Field`
//!      references on `Branch`/`LoopUntil` exist in upstream declared schemas.
//!    - **V09 (Static Ownership Partitioning `owns`):** Validates project-relative ownership
//!      globs, rejects overlapping `owns` across concurrent writers, and proves write-disjoint
//!      shared-worktree writers safe under V03.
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

use serde_json::Value as Json;

use crate::{
    model::{
        AfterLimit, AgentNode, Builtin, Condition, Flow, Graph, McpGrants, MergeMode, NoAnswer, Node, NodeId, NodeKind, OnBudget,
        ReportWhen, SwarmId, TalkMode, Wire, WireKind,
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
    /// Enforce V03: parallel `EditFiles` branches / concurrent copies must use `own_worktree: true`
    /// unless provably ownership-disjoint under V09.
    pub enforce_worktree_linearity: bool,
    /// Enforce V04: mutating steps after `RunTests`/`Build` invalidate test witness before Commit/PR.
    pub enforce_test_witness: bool,
    /// Enforce V06: liveness & deadlock checks (mutually exclusive `WaitForAll`, headless `OnBudget::Pause`).
    pub enforce_liveness: bool,
    /// Enforce V07: isolated worktree merge lifecycle and publish gating.
    pub enforce_worktree_lifecycle: bool,
    /// Enforce V08: agent `output` schemas and `Branch`/`LoopUntil` `Condition::Field` paths.
    pub enforce_output_schema: bool,
    /// Enforce V09: agent `owns` globs and concurrent ownership partitioning.
    pub enforce_ownership_partition: bool,
}

impl Default for VerifyPolicy {
    fn default() -> Self {
        Self {
            enforce_taint: true,
            require_approval_for_push: true,
            enforce_worktree_linearity: true,
            enforce_test_witness: true,
            enforce_liveness: true,
            enforce_worktree_lifecycle: true,
            enforce_output_schema: true,
            enforce_ownership_partition: true,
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
    /// V07 (blocking): Isolated agent (`own_worktree: true`) has `merge: Some(MergeMode::Review)`
    /// (changes are held for manual review and not merged) yet feeds `Commit`/`OpenPullRequest`.
    UnmergedWorktreePublish { agent: NodeId, sink: NodeId, reason: String },
    /// V07 (advisory): Isolated merging agent feeds `Commit`/`OpenPullRequest` without an intermediate gate.
    UngatedWorktreePublish { agent: NodeId, sink: NodeId, reason: String },
    /// V08 (blocking): Agent declares a malformed or empty `output` schema.
    InvalidOutputSchema { node: NodeId, reason: String },
    /// V08 (blocking): `Branch`/`LoopUntil` `Condition::Field` references a field absent from upstream schemas.
    UnknownFieldReference { node: NodeId, field: String, available: Vec<String>, upstream: Vec<NodeId> },
    /// V09 (blocking): Agent declares an invalid or unsafe `owns` glob pattern.
    InvalidOwnershipGlob { node: NodeId, pattern: String, reason: String },
    /// V09 (blocking): Concurrent agents declare overlapping `owns` globs.
    OverlappingOwnership { parallel: NodeId, left: NodeId, right: NodeId, left_glob: String, right_glob: String },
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
            Violation::UnmergedWorktreePublish { .. } | Violation::UngatedWorktreePublish { .. } => "V07",
            Violation::InvalidOutputSchema { .. } | Violation::UnknownFieldReference { .. } => "V08",
            Violation::InvalidOwnershipGlob { .. } | Violation::OverlappingOwnership { .. } => "V09",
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
            | Violation::HeadlessBudgetPause { .. }
            | Violation::UnmergedWorktreePublish { .. }
            | Violation::UngatedWorktreePublish { .. }
            | Violation::InvalidOutputSchema { .. }
            | Violation::UnknownFieldReference { .. }
            | Violation::InvalidOwnershipGlob { .. }
            | Violation::OverlappingOwnership { .. } => &[],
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
    /// - **V07** (`UnmergedWorktreePublish`: isolated agent with `merge: Review` feeding publish).
    /// - **V08** (`InvalidOutputSchema`, `UnknownFieldReference`).
    /// - **V09** (`InvalidOwnershipGlob`, `OverlappingOwnership`).
    ///
    /// Advisory diagnostics (non-blocking warnings):
    /// - **V01** on interactive `OnPrompt` flows where in-flow `Web`/`Browser` taint reaches
    ///   another privileged tool-bearing agent with no effect sink or untrusted external trigger.
    /// - **V02 / V02b** (`MissingApprovalDominance`, `ApprovalReplay`).
    /// - **V03** (`AliasedWorktree`) on lead-mediated dynamic delegation (`HandsWorkTo` / `copies > 1`
    ///   under a `TeamLead` or `Agent`, such as the built-in `Flock` and `web-app-team` templates).
    /// - **V04** (`StaleTestWitness`).
    /// - **V06** (`HeadlessBudgetPause`: background/headless trigger using `OnBudget::Pause`).
    /// - **V07** (`UngatedWorktreePublish`: isolated merging agent feeding publish without a gate).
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
            Violation::MutuallyExclusiveJoin { .. }
            | Violation::UnmergedWorktreePublish { .. }
            | Violation::InvalidOutputSchema { .. }
            | Violation::UnknownFieldReference { .. }
            | Violation::InvalidOwnershipGlob { .. }
            | Violation::OverlappingOwnership { .. } => ViolationTier::Blocking,
            Violation::MissingApprovalDominance { .. }
            | Violation::ApprovalReplay { .. }
            | Violation::StaleTestWitness { .. }
            | Violation::HeadlessBudgetPause { .. }
            | Violation::UngatedWorktreePublish { .. } => ViolationTier::Advisory,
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
            Violation::UnmergedWorktreePublish { agent, sink, reason } => {
                write!(f, "UnmergedWorktreePublish: isolated `{agent}` feeds `{sink}` without merge ({reason})")
            }
            Violation::UngatedWorktreePublish { agent, sink, reason } => {
                write!(f, "UngatedWorktreePublish: isolated `{agent}` feeds `{sink}` without an intermediate gate ({reason})")
            }
            Violation::InvalidOutputSchema { node, reason } => {
                write!(f, "InvalidOutputSchema: `{node}` has an invalid output schema ({reason})")
            }
            Violation::UnknownFieldReference { node, field, available, upstream } => {
                let avail = if available.is_empty() { "none".to_owned() } else { available.join(", ") };
                let ups = upstream.iter().map(|u| u.as_str()).collect::<Vec<_>>().join(", ");
                write!(f, "UnknownFieldReference: `{node}` references `{field}` not in upstream [{ups}] schema (available: {avail})")
            }
            Violation::InvalidOwnershipGlob { node, pattern, reason } => {
                write!(f, "InvalidOwnershipGlob: `{node}` has invalid owns pattern `{pattern}` ({reason})")
            }
            Violation::OverlappingOwnership { parallel, left, right, left_glob, right_glob } => {
                write!(
                    f,
                    "OverlappingOwnership: concurrent `{left}` (`{left_glob}`) and `{right}` (`{right_glob}`) overlap under `{parallel}`"
                )
            }
        }
    }
}

/// Complete formal verification certificate for a [`Flow`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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

    let referenced = active_swarms(flow);

    // --- 4. V03 & V09: Linear WorktreeLease Exclusivity & Ownership Partitioning (top-level + active swarms) ---
    if policy.enforce_worktree_linearity || policy.enforce_ownership_partition {
        check_v03_v09_in_graph(flow, &flow.graph, None, policy, &mut violations);
        for (sid, swarm) in &flow.swarms {
            if referenced.contains(sid) {
                check_v03_v09_in_graph(flow, &swarm.graph, Some(sid.as_str()), policy, &mut violations);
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

    // --- 7. V07: Static Worktree Lifecycle & Conflict Gating ---
    if policy.enforce_worktree_lifecycle {
        check_v07_in_graph(flow, &flow.graph, None, &mut violations);
        for (sid, swarm) in &flow.swarms {
            if referenced.contains(sid) {
                check_v07_in_graph(flow, &swarm.graph, Some(sid.as_str()), &mut violations);
            }
        }
    }

    // --- 8. V08: Static Output-Schema & Condition::Field Verification ---
    if policy.enforce_output_schema {
        check_v08_in_graph(flow, &flow.graph, None, &mut violations);
        for (sid, swarm) in &flow.swarms {
            if referenced.contains(sid) {
                check_v08_in_graph(flow, &swarm.graph, Some(sid.as_str()), &mut violations);
            }
        }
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

fn check_v03_v09_in_graph(flow: &Flow, graph: &Graph, scope: Option<&str>, policy: VerifyPolicy, violations: &mut Vec<Violation>) {
    let nodes: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let reach_adj = reachability_edges(graph);
    let ctrl_adj = control_edges(graph, &nodes, false);
    let entries = entry_nodes_in(graph);
    let reachable = bfs_reachable(&entries, &reach_adj);

    if policy.enforce_ownership_partition {
        for node in &graph.nodes {
            if node.off {
                continue;
            }
            if let Some(a) = node.kind.agent() {
                for pattern in &a.limits.owns {
                    if let Err(reason) = validate_ownership_glob(pattern) {
                        violations.push(Violation::InvalidOwnershipGlob {
                            node: scope_id(scope, &node.id),
                            pattern: pattern.clone(),
                            reason,
                        });
                    }
                }
            }
        }
    }

    let mut seen_v03: BTreeSet<(NodeId, Vec<NodeId>)> = BTreeSet::new();
    let mut seen_v09: BTreeSet<(NodeId, NodeId, NodeId)> = BTreeSet::new();
    let mut ctx = ConcurrencyCheck { flow, scope, nodes: &nodes, policy, seen_v03: &mut seen_v03, seen_v09: &mut seen_v09, violations };
    for node in &graph.nodes {
        if !reachable.contains(&node.id) || node.off {
            continue;
        }
        // 4a. Parallel lanes sharing the working tree or overlapping `owns`.
        if matches!(node.kind, NodeKind::Parallel { .. }) {
            let lane_starts: Vec<NodeId> = graph
                .wires
                .iter()
                .filter(|w| w.from.node == node.id && w.kind == WireKind::HandsWorkTo)
                .map(|w| w.to.node.clone())
                .collect();
            let groups: Vec<Vec<NodeId>> =
                lane_starts.iter().map(|start| bfs_until_join(start, &ctrl_adj, graph, &nodes).into_iter().collect()).collect();
            ctx.check_groups(&node.id, &groups);
        }
        // 4b. Single EditFiles agent with `copies > 1` and `own_worktree == false`.
        if policy.enforce_worktree_linearity
            && let Some(a) = node.kind.agent()
            && a.tools.builtin.contains(&Builtin::EditFiles)
            && !a.limits.own_worktree
            && a.limits.copies > 1
        {
            let p = scope_id(scope, &node.id);
            let agents = vec![p.clone()];
            if ctx.seen_v03.insert((p.clone(), agents.clone())) {
                ctx.violations.push(Violation::AliasedWorktree { parallel: p, agents });
            }
        }
        // 4c. TeamLead / delegator handing work (`hands`) to >=2 children.
        if node.kind.agent().is_some() {
            let mut children: Vec<NodeId> = graph
                .wires
                .iter()
                .filter(|w| w.from.node == node.id && w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
                .map(|w| w.to.node.clone())
                .collect();
            children.sort();
            children.dedup();
            if children.len() >= 2 {
                let groups: Vec<Vec<NodeId>> = children.into_iter().map(|c| vec![c]).collect();
                ctx.check_groups(&node.id, &groups);
            }
        }
        // 4d. Single `RunsNext` output port fanning out in parallel to >=2 branches.
        let by_port = runs_next_targets_by_port(graph, &node.id);
        for targets in by_port.into_values() {
            if targets.len() < 2 {
                continue;
            }
            let groups: Vec<Vec<NodeId>> =
                targets.iter().map(|start| bfs_until_join(start, &ctrl_adj, graph, &nodes).into_iter().collect()).collect();
            ctx.check_groups(&node.id, &groups);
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
        NodeKind::WaitForAll { .. } => Some(("then", "conflict")),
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

/// V07: Static Worktree Lifecycle & Conflict Gating.
///
/// In Dove, `AgentLimits::merge == None` inherits `isolation.merge` (default `MergeMode::Patch`,
/// which merges). Only `Some(MergeMode::Review)` holds changes in the worktree without merging.
fn check_v07_in_graph(flow: &Flow, graph: &Graph, scope: Option<&str>, violations: &mut Vec<Violation>) {
    let nodes: BTreeMap<NodeId, &Node> = graph.nodes.iter().map(|n| (n.id.clone(), n)).collect();
    let reach_adj = reachability_edges(graph);
    let entries = entry_nodes_in(graph);
    let reachable = bfs_reachable(&entries, &reach_adj);

    let publish_sinks: Vec<NodeId> = reachable
        .iter()
        .filter(|id| nodes.get(*id).is_some_and(|n| !n.off && matches!(n.kind, NodeKind::Commit { .. } | NodeKind::OpenPullRequest { .. })))
        .cloned()
        .collect();
    if publish_sinks.is_empty() {
        return;
    }

    let fwd_all = forward_non_retry_edges(graph);
    let ungated_ctrl = ungated_publish_control_edges(graph, &nodes);
    let mut seen_unmerged: BTreeSet<(NodeId, NodeId)> = BTreeSet::new();
    let mut seen_ungated: BTreeSet<(NodeId, NodeId)> = BTreeSet::new();

    for node in &graph.nodes {
        if !reachable.contains(&node.id) || node.off {
            continue;
        }
        if let Some(agent) = node.kind.agent()
            && agent.limits.own_worktree
        {
            if agent.limits.merge == Some(MergeMode::Review) {
                let reach_from = bfs_reachable(std::slice::from_ref(&node.id), &fwd_all);
                for sink in &publish_sinks {
                    if sink != &node.id && reach_from.contains(sink) {
                        let a_id = scope_id(scope, &node.id);
                        let s_id = scope_id(scope, sink);
                        if seen_unmerged.insert((a_id.clone(), s_id.clone())) {
                            violations.push(Violation::UnmergedWorktreePublish {
                                agent: a_id,
                                sink: s_id,
                                reason:
                                    "isolated worktree has merge: Review (changes are held for manual review and not merged before publish)"
                                        .into(),
                            });
                        }
                    }
                }
            } else {
                let ungated_reach = bfs_reachable(std::slice::from_ref(&node.id), &ungated_ctrl);
                for sink in &publish_sinks {
                    if sink != &node.id && ungated_reach.contains(sink) {
                        let a_id = scope_id(scope, &node.id);
                        let s_id = scope_id(scope, sink);
                        if seen_ungated.insert((a_id.clone(), s_id.clone())) {
                            violations.push(Violation::UngatedWorktreePublish {
                                agent: a_id,
                                sink: s_id,
                                reason: "feeds publish sink directly without an intermediate RunTests, Build, Branch, or AskMeFirst gate"
                                    .into(),
                            });
                        }
                    }
                }
            }
        } else if let NodeKind::Swarm { swarm } = &node.kind {
            let reach_from = bfs_reachable(std::slice::from_ref(&node.id), &fwd_all);
            let mut inner_unmerged = Vec::new();
            collect_swarm_unmerged_isolated(flow, swarm, &mut BTreeSet::new(), &mut inner_unmerged);
            for inner_agent in inner_unmerged {
                for sink in &publish_sinks {
                    if reach_from.contains(sink) {
                        let s_id = scope_id(scope, sink);
                        if seen_unmerged.insert((inner_agent.clone(), s_id.clone())) {
                            violations.push(Violation::UnmergedWorktreePublish {
                                agent: inner_agent.clone(),
                                sink: s_id,
                                reason: "isolated swarm worktree has merge: Review (changes are held for manual review and not merged before publish)".into(),
                            });
                        }
                    }
                }
            }
        }
    }
}

/// V08: Static Output-Schema & `Condition::Field` Verification.
fn check_v08_in_graph(flow: &Flow, graph: &Graph, scope: Option<&str>, violations: &mut Vec<Violation>) {
    let reach_adj = reachability_edges(graph);
    let entries = entry_nodes_in(graph);
    let reachable = bfs_reachable(&entries, &reach_adj);

    let mut invalid_schema_nodes: BTreeSet<NodeId> = BTreeSet::new();
    for node in &graph.nodes {
        if node.off {
            continue;
        }
        if let Some(agent) = node.kind.agent()
            && let Some(schema) = &agent.output
            && let Err(reason) = validate_output_schema(schema)
        {
            let nid = scope_id(scope, &node.id);
            invalid_schema_nodes.insert(nid.clone());
            violations.push(Violation::InvalidOutputSchema { node: nid, reason });
        }
    }
    for node in &graph.nodes {
        if !reachable.contains(&node.id) || node.off {
            continue;
        }
        let (path, is_loop) = match &node.kind {
            NodeKind::Branch { condition: Condition::Field { path, .. } } => (path, false),
            NodeKind::LoopUntil { condition: Condition::Field { path, .. }, .. } => (path, true),
            _ => continue,
        };
        let traced = trace_field_producers(flow, graph, scope, &node.id, is_loop);
        if traced.has_untyped_producer || traced.agents.is_empty() {
            continue;
        }
        // Only enforce when ALL upstream feeding agents declare a valid `output` schema.
        if traced.agents.iter().any(|(_, agent)| agent.output.is_none()) {
            continue;
        }
        if traced.agents.iter().any(|(aid, agent)| {
            invalid_schema_nodes.contains(aid) || agent.output.as_ref().is_some_and(|s| validate_output_schema(s).is_err())
        }) {
            continue;
        }
        let segments = parse_field_segments(path);
        let matched = segments.as_ref().is_some_and(|segs| {
            traced.agents.iter().any(|(_, agent)| {
                agent
                    .output
                    .as_ref()
                    .is_some_and(|schema| matches!(resolve_schema_path(schema, segs, 0), PathMatch::Declared | PathMatch::DynamicAllowed))
            })
        });
        if !matched {
            let mut available_set = BTreeSet::new();
            for (_, agent) in &traced.agents {
                if let Some(schema) = &agent.output {
                    collect_schema_fields(schema, "", 0, &mut available_set);
                }
            }
            let mut upstream: Vec<NodeId> = traced.agents.into_iter().map(|(id, _)| id).collect();
            upstream.sort();
            upstream.dedup();
            violations.push(Violation::UnknownFieldReference {
                node: scope_id(scope, &node.id),
                field: path.clone(),
                available: available_set.into_iter().collect(),
                upstream,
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

    // --- Phase 1: V03 (AliasedWorktree) & V07 blocking (UnmergedWorktreePublish) ---
    for v in &report.violations {
        match v {
            Violation::AliasedWorktree { agents, .. } => {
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
            Violation::UnmergedWorktreePublish { agent, .. } => {
                let (scope, id) = split_scoped(&working, agent);
                if fixed_worktree.insert((scope.clone(), id.clone())) {
                    let op = FlowOp::UpdateNode { id, scope, patch: NodePatch { merge: Some(MergeMode::Patch), ..Default::default() } };
                    try_apply(&mut working, &mut ops, op);
                }
            }
            _ => {}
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

    // --- Phase 4: V07 advisory (UngatedWorktreePublish) — splice RunTests before ungated publish sinks ---
    let post_v02 = verify_flow(&working, VerifyPolicy::default());
    let mut gated_publish_edges: BTreeSet<(Option<String>, String, String, String)> = BTreeSet::new();
    for v in &post_v02.violations {
        if let Violation::UngatedWorktreePublish { agent, sink, .. } = v {
            let (agent_scope, agent_id) = split_scoped(&working, agent);
            let (sink_scope, sink_id) = split_scoped(&working, sink);
            if agent_scope != sink_scope {
                continue;
            }
            let edge = {
                let Some(g) = graph_for_scope(&working, sink_scope.as_deref()) else { continue };
                let nodes_map: BTreeMap<NodeId, &Node> = g.nodes.iter().map(|n| (n.id.clone(), n)).collect();
                let ungated_ctrl = ungated_publish_control_edges(g, &nodes_map);
                let agent_nid = NodeId::new(&agent_id);
                let sink_nid = NodeId::new(&sink_id);
                shortest_path_avoiding_generic(std::slice::from_ref(&agent_nid), &sink_nid, &ungated_ctrl, |_| false).and_then(|path| {
                    path.windows(2).rev().find_map(|pair| {
                        g.wires
                            .iter()
                            .find(|w| w.from.node == pair[0] && w.to.node == pair[1] && w.retry.is_none() && w.kind == WireKind::RunsNext)
                            .map(|w| (pair[0].as_str().to_owned(), pair[1].as_str().to_owned(), w.from.port.as_str().to_owned()))
                    })
                })
            };
            if let Some((from_id, to_id, from_port)) = edge
                && gated_publish_edges.insert((sink_scope.clone(), from_id.clone(), to_id.clone(), from_port.clone()))
            {
                let Some(g) = graph_for_scope(&working, sink_scope.as_deref()) else { continue };
                let tests_id = fresh_node_id(g, "tests");
                let op = FlowOp::InsertBetween {
                    from: from_id,
                    to: to_id,
                    from_port: Some(from_port),
                    scope: sink_scope,
                    step: StepSpec::RunTests { id: Some(tests_id), title: "Verify worktree changes".into(), command: None, filter: None },
                };
                try_apply(&mut working, &mut ops, op);
            }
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

// ===========================================================================
// V07: Worktree lifecycle & conflict gating helpers
// ===========================================================================

/// All forward non-retry control and data wires (excluding `CanTalk`).
fn forward_non_retry_edges(graph: &Graph) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        if w.kind == WireKind::CanTalk || w.retry.is_some() {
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

/// Whether leaving `from_node` along `wire` crosses an intermediate verification,
/// approval, or branch gate before publishing isolated worktree changes.
fn is_publish_gate_edge(graph: &Graph, from_node: &Node, wire: &Wire) -> bool {
    if from_node.off {
        return false;
    }
    let port = wire.from.port.as_str();
    match &from_node.kind {
        NodeKind::RunTests { .. } | NodeKind::Build { .. } => port == "yes" && !has_go_on_bypass(graph, &from_node.id),
        NodeKind::Branch { .. } => matches!(port, "yes" | "no") && !has_go_on_bypass(graph, &from_node.id),
        NodeKind::AskMeFirst { if_no_answer, .. } => *if_no_answer != NoAnswer::Approve && port == "approved",
        _ => false,
    }
}

/// Forward control edges omitting edges that pass through an active publish gate
/// (`RunTests.yes`, `Build.yes`, `Branch.yes|no`, `AskMeFirst.approved`).
fn ungated_publish_control_edges(graph: &Graph, nodes: &BTreeMap<NodeId, &Node>) -> BTreeMap<NodeId, Vec<NodeId>> {
    let mut adj: BTreeMap<NodeId, Vec<NodeId>> = graph.nodes.iter().map(|n| (n.id.clone(), Vec::new())).collect();
    for w in &graph.wires {
        if !is_control_wire(w, nodes) || w.retry.is_some() {
            continue;
        }
        if nodes.get(&w.from.node).is_some_and(|n| is_publish_gate_edge(graph, n, w)) {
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

fn collect_swarm_unmerged_isolated(flow: &Flow, swarm_id: &SwarmId, visited: &mut BTreeSet<SwarmId>, out: &mut Vec<NodeId>) {
    if !visited.insert(swarm_id.clone()) {
        return;
    }
    let Some(swarm) = flow.swarms.get(swarm_id) else { return };
    for node in &swarm.graph.nodes {
        if node.off {
            continue;
        }
        if let Some(a) = node.kind.agent()
            && a.limits.own_worktree
            && a.limits.merge == Some(MergeMode::Review)
        {
            out.push(scope_id(Some(swarm_id.as_str()), &node.id));
        } else if let NodeKind::Swarm { swarm: inner } = &node.kind {
            collect_swarm_unmerged_isolated(flow, inner, visited, out);
        }
    }
}

// ===========================================================================
// V08: Output-Schema validation & Condition::Field resolution
// ===========================================================================

const MAX_SCHEMA_DEPTH: usize = 32;

const JSON_SCHEMA_TYPES: &[&str] = &["string", "number", "integer", "boolean", "object", "array", "null"];
const JTD_TYPES: &[&str] = &["boolean", "string", "timestamp", "float32", "float64", "int8", "uint8", "int16", "uint16", "int32", "uint32"];
const STRUCTURAL_SCHEMA_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "optionalProperties",
    "elements",
    "items",
    "prefixItems",
    "values",
    "enum",
    "const",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "discriminator",
    "additionalProperties",
    "patternProperties",
    "$ref",
    "ref",
];
const ALL_RECOGNIZED_SCHEMA_KEYWORDS: &[&str] = &[
    "type",
    "properties",
    "optionalProperties",
    "additionalProperties",
    "required",
    "items",
    "prefixItems",
    "elements",
    "values",
    "enum",
    "const",
    "anyOf",
    "oneOf",
    "allOf",
    "not",
    "if",
    "then",
    "else",
    "discriminator",
    "mapping",
    "nullable",
    "definitions",
    "$defs",
    "$ref",
    "ref",
    "$schema",
    "$id",
    "title",
    "description",
    "default",
    "examples",
    "metadata",
    "minItems",
    "maxItems",
    "uniqueItems",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minProperties",
    "maxProperties",
    "patternProperties",
    "dependentRequired",
];

/// Validate an agent's declared `output` schema (supporting both JSON Schema and RFC 8927 JTD).
pub fn validate_output_schema(schema: &Json) -> Result<(), String> {
    validate_schema_node(schema, "output", 0, true)
}

fn is_valid_schema_type(ty: &str) -> bool {
    JSON_SCHEMA_TYPES.contains(&ty) || JTD_TYPES.contains(&ty)
}

fn validate_schema_node(schema: &Json, path: &str, depth: usize, is_root: bool) -> Result<(), String> {
    if depth > MAX_SCHEMA_DEPTH {
        return Err(format!("{path}: schema exceeds maximum nesting depth ({MAX_SCHEMA_DEPTH})"));
    }
    let Some(obj) = schema.as_object() else {
        return Err(format!("{path}: schema must be a JSON object"));
    };
    if obj.is_empty() {
        return if is_root {
            Err("output schema cannot be an empty object; declare `properties`, `optionalProperties`, `type`, `elements`, `values`, or `enum`".into())
        } else {
            Ok(())
        };
    }
    if is_root && !obj.keys().any(|k| STRUCTURAL_SCHEMA_KEYWORDS.contains(&k.as_str())) {
        return Err(format!(
            "{path}: schema has no recognized JSON Schema or JTD structural keywords (`properties`, `optionalProperties`, `type`, `elements`, `items`, `values`, `enum`, ...)"
        ));
    }
    if !is_root && !obj.keys().any(|k| ALL_RECOGNIZED_SCHEMA_KEYWORDS.contains(&k.as_str())) {
        return Err(format!("{path}: subschema has no recognized JSON Schema or JTD keywords"));
    }

    if let Some(ty) = obj.get("type") {
        match ty {
            Json::String(s) => {
                if !is_valid_schema_type(s) {
                    return Err(format!("{path}.type: unknown schema type `{s}`"));
                }
            }
            Json::Array(arr) => {
                if arr.is_empty() {
                    return Err(format!("{path}.type: type array cannot be empty"));
                }
                for item in arr {
                    match item.as_str() {
                        Some(s) if is_valid_schema_type(s) => {}
                        Some(s) => return Err(format!("{path}.type: unknown schema type `{s}`")),
                        None => return Err(format!("{path}.type: entries must be type name strings")),
                    }
                }
            }
            _ => return Err(format!("{path}.type: must be a type string or non-empty array of type strings")),
        }
    }

    if let Some(en) = obj.get("enum") {
        let Some(arr) = en.as_array() else {
            return Err(format!("{path}.enum: must be a non-empty array"));
        };
        if arr.is_empty() {
            return Err(format!("{path}.enum: cannot be empty"));
        }
    }

    let mut prop_keys: BTreeSet<&str> = BTreeSet::new();
    let mut has_properties_key = false;
    let mut prop_count = 0usize;
    if let Some(props) = obj.get("properties") {
        has_properties_key = true;
        let Some(map) = props.as_object() else {
            return Err(format!("{path}.properties: must be a JSON object"));
        };
        for (k, v) in map {
            if k.trim().is_empty() {
                return Err(format!("{path}.properties: field name cannot be empty"));
            }
            prop_keys.insert(k.as_str());
            prop_count += 1;
            validate_schema_node(v, &format!("{path}.properties.{k}"), depth + 1, false)?;
        }
    }

    let mut opt_prop_count = 0usize;
    if let Some(opt_props) = obj.get("optionalProperties") {
        let Some(map) = opt_props.as_object() else {
            return Err(format!("{path}.optionalProperties: must be a JSON object"));
        };
        for (k, v) in map {
            if k.trim().is_empty() {
                return Err(format!("{path}.optionalProperties: field name cannot be empty"));
            }
            if prop_keys.contains(k.as_str()) {
                return Err(format!("{path}: field `{k}` cannot appear in both `properties` and `optionalProperties`"));
            }
            opt_prop_count += 1;
            validate_schema_node(v, &format!("{path}.optionalProperties.{k}"), depth + 1, false)?;
        }
    }

    let allows_extra = match obj.get("additionalProperties") {
        None => false,
        Some(Json::Bool(b)) => *b,
        Some(sub @ Json::Object(_)) => {
            validate_schema_node(sub, &format!("{path}.additionalProperties"), depth + 1, false)?;
            true
        }
        Some(_) => return Err(format!("{path}.additionalProperties: must be a boolean or schema object")),
    };

    if has_properties_key && prop_count == 0 && opt_prop_count == 0 && !allows_extra && !obj.contains_key("patternProperties") {
        return Err(format!("{path}.properties: cannot be empty unless `optionalProperties` or `additionalProperties` is declared"));
    }
    if obj.contains_key("optionalProperties")
        && prop_count == 0
        && opt_prop_count == 0
        && !allows_extra
        && !obj.contains_key("patternProperties")
    {
        return Err(format!("{path}.optionalProperties: cannot be empty"));
    }

    if let Some(req) = obj.get("required") {
        let Some(arr) = req.as_array() else {
            return Err(format!("{path}.required: must be an array of field names"));
        };
        for item in arr {
            let Some(name) = item.as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(format!("{path}.required: entries must be non-empty field name strings"));
            };
            if has_properties_key && !allows_extra && !prop_keys.contains(name) {
                return Err(format!("{path}.required: field `{name}` is not declared in `properties`"));
            }
        }
    }

    if let Some(items) = obj.get("items") {
        match items {
            Json::Object(_) => validate_schema_node(items, &format!("{path}.items"), depth + 1, false)?,
            Json::Array(arr) => {
                if arr.is_empty() {
                    return Err(format!("{path}.items: tuple schema array cannot be empty"));
                }
                for (ix, item) in arr.iter().enumerate() {
                    validate_schema_node(item, &format!("{path}.items[{ix}]"), depth + 1, false)?;
                }
            }
            _ => return Err(format!("{path}.items: must be a schema object")),
        }
    }
    if let Some(elements) = obj.get("elements") {
        validate_schema_node(elements, &format!("{path}.elements"), depth + 1, false)?;
    }
    if let Some(values) = obj.get("values") {
        validate_schema_node(values, &format!("{path}.values"), depth + 1, false)?;
    }
    for kw in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = obj.get(kw) {
            let Some(arr) = branches.as_array() else {
                return Err(format!("{path}.{kw}: must be a non-empty array of schema objects"));
            };
            if arr.is_empty() {
                return Err(format!("{path}.{kw}: cannot be empty"));
            }
            for (ix, br) in arr.iter().enumerate() {
                validate_schema_node(br, &format!("{path}.{kw}[{ix}]"), depth + 1, false)?;
            }
        }
    }
    if let Some(disc) = obj.get("discriminator") {
        if disc.as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(format!("{path}.discriminator: must be a non-empty string"));
        }
        let Some(mapping) = obj.get("mapping").and_then(Json::as_object) else {
            return Err(format!("{path}.mapping: required object when `discriminator` is set"));
        };
        if mapping.is_empty() {
            return Err(format!("{path}.mapping: cannot be empty"));
        }
        for (k, v) in mapping {
            validate_schema_node(v, &format!("{path}.mapping.{k}"), depth + 1, false)?;
        }
    }
    if let Some(defs) = obj.get("definitions").or_else(|| obj.get("$defs")) {
        let Some(map) = defs.as_object() else {
            return Err(format!("{path}: `definitions`/`$defs` must be a JSON object"));
        };
        for (k, v) in map {
            validate_schema_node(v, &format!("{path}.$defs.{k}"), depth + 1, false)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathMatch {
    Declared,
    DynamicAllowed,
    Unknown,
}

fn parse_field_segments(path: &str) -> Option<Vec<&str>> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return None;
    }
    let segs: Vec<&str> = trimmed.split('.').collect();
    if segs.iter().any(|s| s.trim().is_empty()) { None } else { Some(segs) }
}

fn combine_match(a: PathMatch, b: PathMatch) -> PathMatch {
    match (a, b) {
        (PathMatch::Declared, _) | (_, PathMatch::Declared) => PathMatch::Declared,
        (PathMatch::DynamicAllowed, _) | (_, PathMatch::DynamicAllowed) => PathMatch::DynamicAllowed,
        _ => PathMatch::Unknown,
    }
}

fn resolve_schema_path(schema: &Json, segments: &[&str], depth: usize) -> PathMatch {
    if depth > MAX_SCHEMA_DEPTH {
        return PathMatch::DynamicAllowed;
    }
    let Some((first, rest)) = segments.split_first() else {
        return PathMatch::Declared;
    };
    let Some(obj) = schema.as_object() else {
        return PathMatch::Unknown;
    };
    // Empty `{}` subschema or `$ref`/`ref` allows arbitrary nested fields conservatively.
    if obj.is_empty() || obj.contains_key("$ref") || obj.contains_key("ref") {
        return PathMatch::DynamicAllowed;
    }
    // Check combinators (`anyOf`/`oneOf`/`allOf`).
    let mut best = PathMatch::Unknown;
    for kw in ["anyOf", "oneOf", "allOf"] {
        if let Some(arr) = obj.get(kw).and_then(Json::as_array) {
            for br in arr {
                best = combine_match(best, resolve_schema_path(br, segments, depth + 1));
            }
        }
    }
    if best == PathMatch::Declared {
        return PathMatch::Declared;
    }
    // Check JTD `discriminator` + `mapping`.
    if let Some(disc) = obj.get("discriminator").and_then(Json::as_str) {
        if *first == disc && rest.is_empty() {
            return PathMatch::Declared;
        }
        if let Some(mapping) = obj.get("mapping").and_then(Json::as_object) {
            for variant in mapping.values() {
                best = combine_match(best, resolve_schema_path(variant, segments, depth + 1));
            }
        }
        if best == PathMatch::Declared {
            return PathMatch::Declared;
        }
    }
    // Numeric segment indexing into array (`items` or JTD `elements`).
    if first.parse::<usize>().is_ok() {
        if let Some(elem) = obj.get("elements").or_else(|| obj.get("items")) {
            if elem.is_object() {
                best = combine_match(best, resolve_schema_path(elem, rest, depth + 1));
            } else if let Some(arr) = elem.as_array()
                && let Ok(ix) = first.parse::<usize>()
                && let Some(item_schema) = arr.get(ix)
            {
                best = combine_match(best, resolve_schema_path(item_schema, rest, depth + 1));
            }
        }
        if best != PathMatch::Unknown {
            return best;
        }
    }
    // Explicit `properties` or JTD `optionalProperties`.
    let props = obj.get("properties").and_then(Json::as_object);
    let opt_props = obj.get("optionalProperties").and_then(Json::as_object);
    if let Some(sub) = props.and_then(|m| m.get(*first)).or_else(|| opt_props.and_then(|m| m.get(*first))) {
        return if rest.is_empty() { PathMatch::Declared } else { resolve_schema_path(sub, rest, depth + 1) };
    }
    // JTD `values` map schema.
    if let Some(values) = obj.get("values") {
        let sub_match = if rest.is_empty() { PathMatch::DynamicAllowed } else { resolve_schema_path(values, rest, depth + 1) };
        if sub_match != PathMatch::Unknown {
            return combine_match(best, PathMatch::DynamicAllowed);
        }
    }
    // JSON Schema `additionalProperties: true` or schema object.
    match obj.get("additionalProperties") {
        Some(Json::Bool(true)) => return combine_match(best, PathMatch::DynamicAllowed),
        Some(sub @ Json::Object(_)) => {
            let sub_match = if rest.is_empty() { PathMatch::DynamicAllowed } else { resolve_schema_path(sub, rest, depth + 1) };
            if sub_match != PathMatch::Unknown {
                return combine_match(best, PathMatch::DynamicAllowed);
            }
        }
        _ => {}
    }
    if obj.contains_key("patternProperties") {
        return combine_match(best, PathMatch::DynamicAllowed);
    }
    // Open `type: "object"` with NO declared `properties`/`optionalProperties` and not `additionalProperties: false`.
    let is_open_object = props.is_none()
        && opt_props.is_none()
        && obj.get("additionalProperties") != Some(&Json::Bool(false))
        && match obj.get("type") {
            Some(Json::String(t)) => t == "object",
            Some(Json::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("object")),
            _ => false,
        };
    if is_open_object {
        return combine_match(best, PathMatch::DynamicAllowed);
    }
    best
}

fn collect_schema_fields(schema: &Json, prefix: &str, depth: usize, out: &mut BTreeSet<String>) {
    if depth > MAX_SCHEMA_DEPTH {
        return;
    }
    let Some(obj) = schema.as_object() else { return };
    for map_key in ["properties", "optionalProperties"] {
        if let Some(map) = obj.get(map_key).and_then(Json::as_object) {
            for (k, v) in map {
                let full = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                out.insert(full.clone());
                collect_schema_fields(v, &full, depth + 1, out);
            }
        }
    }
    if let Some(elem) = obj.get("elements").or_else(|| obj.get("items"))
        && elem.is_object()
    {
        let arr_prefix = if prefix.is_empty() { "0".to_owned() } else { format!("{prefix}.0") };
        collect_schema_fields(elem, &arr_prefix, depth + 1, out);
    }
    if let Some(disc) = obj.get("discriminator").and_then(Json::as_str) {
        let full = if prefix.is_empty() { disc.to_owned() } else { format!("{prefix}.{disc}") };
        out.insert(full);
        if let Some(mapping) = obj.get("mapping").and_then(Json::as_object) {
            for variant in mapping.values() {
                collect_schema_fields(variant, prefix, depth + 1, out);
            }
        }
    }
    for kw in ["anyOf", "oneOf", "allOf"] {
        if let Some(arr) = obj.get(kw).and_then(Json::as_array) {
            for br in arr {
                collect_schema_fields(br, prefix, depth + 1, out);
            }
        }
    }
}

struct TracedProducers<'a> {
    agents: Vec<(NodeId, &'a AgentNode)>,
    has_untyped_producer: bool,
}

/// Trace upstream agent producers feeding a `Branch` or `LoopUntil` `Condition::Field` node.
/// Prefers explicit `Results` wires into `value`; otherwise traces backwards along incoming
/// control/data activation edges (`RunsNext`, `HandsWorkTo`, `WaitForAll`, `Swarm`).
fn trace_field_producers<'a>(flow: &'a Flow, graph: &'a Graph, scope: Option<&str>, target: &NodeId, is_loop: bool) -> TracedProducers<'a> {
    let mut out = TracedProducers { agents: Vec::new(), has_untyped_producer: false };
    // Queue entries: (scope_opt, node_id, requested_output_port_opt)
    let mut queue: VecDeque<(Option<String>, NodeId, Option<String>)> = VecDeque::new();
    let mut seen: BTreeSet<(Option<String>, NodeId, Option<String>)> = BTreeSet::new();
    let mut seen_agents: BTreeSet<NodeId> = BTreeSet::new();
    let scope_owned = scope.map(str::to_owned);

    // 1. Explicit `Results` wire(s) into `target.value`.
    let value_wires: Vec<&Wire> =
        graph.wires.iter().filter(|w| w.kind == WireKind::Results && w.to.node == *target && w.to.port.as_str() == "value").collect();
    if !value_wires.is_empty() {
        for w in value_wires {
            let item = (scope_owned.clone(), w.from.node.clone(), Some(w.from.port.as_str().to_owned()));
            if seen.insert(item.clone()) {
                queue.push_back(item);
            }
        }
    } else {
        // 2. Fallback to control token (`check` for Branch; `again` else `start` for LoopUntil).
        let primary_port = if is_loop { "again" } else { "check" };
        let mut ctrl_in: Vec<&Wire> = graph
            .wires
            .iter()
            .filter(|w| {
                w.retry.is_none()
                    && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                    && w.to.node == *target
                    && w.to.port.as_str() == primary_port
            })
            .collect();
        if ctrl_in.is_empty() && is_loop {
            ctrl_in = graph
                .wires
                .iter()
                .filter(|w| {
                    w.retry.is_none()
                        && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                        && w.to.node == *target
                        && w.to.port.as_str() == "start"
                })
                .collect();
        }
        for w in ctrl_in {
            let item = (scope_owned.clone(), w.from.node.clone(), None);
            if seen.insert(item.clone()) {
                queue.push_back(item);
            }
        }
    }

    while let Some((cur_scope, nid, out_port)) = queue.pop_front() {
        let Some(g) = graph_for_scope(flow, cur_scope.as_deref()) else { continue };
        let Some(node) = g.node(&nid) else { continue };

        if !node.off {
            match &node.kind {
                NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                    let full_id = scope_id(cur_scope.as_deref(), &node.id);
                    if seen_agents.insert(full_id.clone()) {
                        out.agents.push((full_id, agent));
                    }
                    continue;
                }
                NodeKind::Swarm { swarm } => {
                    if let Some(sw) = flow.swarms.get(swarm) {
                        for sw_out in sw.graph.nodes.iter().filter(|n| matches!(n.kind, NodeKind::SwarmOutput { .. })) {
                            let matched_results: Vec<&Wire> = sw
                                .graph
                                .wires
                                .iter()
                                .filter(|w| {
                                    w.kind == WireKind::Results
                                        && w.to.node == sw_out.id
                                        && out_port.as_deref().is_none_or(|p| w.to.port.as_str() == p)
                                })
                                .collect();
                            if !matched_results.is_empty() {
                                for w in matched_results {
                                    let item =
                                        (Some(swarm.as_str().to_owned()), w.from.node.clone(), Some(w.from.port.as_str().to_owned()));
                                    if seen.insert(item.clone()) {
                                        queue.push_back(item);
                                    }
                                }
                            } else {
                                for w in sw.graph.wires.iter().filter(|w| {
                                    w.retry.is_none()
                                        && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo)
                                        && w.to.node == sw_out.id
                                }) {
                                    let item = (Some(swarm.as_str().to_owned()), w.from.node.clone(), None);
                                    if seen.insert(item.clone()) {
                                        queue.push_back(item);
                                    }
                                }
                            }
                        }
                    }
                    continue;
                }
                // WaitForAll wraps lane results into a JSON array (`[lane0, lane1, ...]`),
                // so downstream `Condition::Field` checks index by numeric lane (e.g. `0.verdict`)
                // rather than flat upstream object properties. Mark untyped so valid lane-indexed
                // checks are never falsely blocked.
                NodeKind::WaitForAll { .. }
                | NodeKind::RunCommand { .. }
                | NodeKind::RunTests { .. }
                | NodeKind::Build { .. }
                | NodeKind::McpTool { .. }
                | NodeKind::Commit { .. }
                | NodeKind::OpenPullRequest { .. }
                | NodeKind::OnPrompt
                | NodeKind::OnPrComment { .. }
                | NodeKind::OnFileSave { .. }
                | NodeKind::OnSchedule { .. }
                | NodeKind::OnMerge { .. }
                | NodeKind::OnIssue { .. }
                | NodeKind::OnPullRequest { .. } => {
                    out.has_untyped_producer = true;
                    continue;
                }
                // Pass-through control nodes: keep walking backwards.
                NodeKind::Parallel { .. }
                | NodeKind::Branch { .. }
                | NodeKind::AskMeFirst { .. }
                | NodeKind::LoopUntil { .. }
                | NodeKind::SwarmInput
                | NodeKind::SwarmOutput { .. }
                | NodeKind::ReportToYou(_) => {}
            }
        }

        // Step backwards through incoming wires of a pass-through or turned-off node.
        let mut pushed_any = false;
        // Prefer `Results` wires for `value` on `Branch`/`LoopUntil`, or `context` on `AskMeFirst`.
        let prefer_results = matches!(node.kind, NodeKind::Branch { .. } | NodeKind::LoopUntil { .. } | NodeKind::AskMeFirst { .. });
        if prefer_results {
            for w in &g.wires {
                if w.kind == WireKind::Results && w.to.node == nid {
                    let item = (cur_scope.clone(), w.from.node.clone(), Some(w.from.port.as_str().to_owned()));
                    if seen.insert(item.clone()) {
                        queue.push_back(item);
                    }
                    pushed_any = true;
                }
            }
        }
        if !pushed_any {
            for w in &g.wires {
                if w.retry.is_none() && matches!(w.kind, WireKind::RunsNext | WireKind::HandsWorkTo) && w.to.node == nid {
                    let item = (cur_scope.clone(), w.from.node.clone(), None);
                    if seen.insert(item.clone()) {
                        queue.push_back(item);
                    }
                }
            }
        }
    }

    out
}

// ===========================================================================
// V09: Ownership globs — validation, matching & sound overlap analysis
// ===========================================================================

const MAX_BRACE_EXPANSIONS: usize = 64;
const MAX_DP_CELLS: usize = 4096;

/// Validate a project-relative ownership glob pattern (e.g. `src/auth/**`, `tests/*.rs`).
/// Rejects empty patterns, NUL/control chars, absolute paths, `..` traversal segments,
/// and invalid glob metacharacter syntax (`[`, `{`, `}`, reversed ranges, `***`).
pub fn validate_ownership_glob(pattern: &str) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("ownership glob cannot be empty".into());
    }
    if pattern != pattern.trim() {
        return Err("ownership glob cannot have leading or trailing whitespace".into());
    }
    if pattern.chars().any(char::is_control) {
        return Err("ownership glob cannot contain control characters".into());
    }
    if pattern.starts_with('/') || pattern.starts_with('\\') {
        return Err("ownership glob must be project-relative, not an absolute path".into());
    }
    let bytes = pattern.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("ownership glob must be project-relative, not a drive-qualified path".into());
    }
    if pattern == "~" || pattern.starts_with("~/") || pattern.starts_with("~\\") {
        return Err("ownership glob must be project-relative, not home-relative".into());
    }

    validate_glob_syntax(pattern)?;

    // Check segments across brace expansions (or raw pattern if huge) for `..` traversal and empty segments.
    let norm = pattern.replace('\\', "/");
    let trimmed = norm.strip_prefix("./").unwrap_or(&norm);
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    for seg in trimmed.split('/') {
        if seg == ".." {
            return Err("ownership glob cannot contain `..` path traversal segments".into());
        }
        if seg.is_empty() && !trimmed.is_empty() {
            return Err("ownership glob cannot contain empty path segments (`//`)".into());
        }
        if seg.contains("***") {
            return Err(format!("invalid glob wildcard `***` in segment `{seg}`"));
        }
    }
    if let Some(expanded) = expand_braces(&norm, MAX_BRACE_EXPANSIONS) {
        for alt in expanded {
            let alt = alt.strip_prefix("./").unwrap_or(&alt);
            let alt = alt.strip_suffix('/').unwrap_or(alt);
            if alt.starts_with('/') {
                return Err("ownership glob expansion produces an absolute path".into());
            }
            for seg in alt.split('/') {
                if seg == ".." {
                    return Err("ownership glob cannot contain `..` path traversal segments".into());
                }
                if seg.contains("***") {
                    return Err(format!("invalid glob wildcard `***` in segment `{seg}`"));
                }
            }
        }
    }
    Ok(())
}

fn validate_glob_syntax(pattern: &str) -> Result<(), String> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    let mut brace_depth = 0usize;
    while i < chars.len() {
        match chars[i] {
            '[' => {
                i += 1;
                if i < chars.len() && matches!(chars[i], '!' | '^') {
                    i += 1;
                }
                let start = i;
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == ']' {
                        if i == start {
                            return Err("invalid glob syntax: empty character class `[]`".into());
                        }
                        closed = true;
                        break;
                    }
                    if chars[i] == '/' || chars[i] == '\\' {
                        return Err("invalid glob syntax: path separator inside `[...]`".into());
                    }
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        let lo = chars[i];
                        let hi = chars[i + 2];
                        if hi == '/' || hi == '\\' {
                            return Err("invalid glob syntax: path separator inside `[...]`".into());
                        }
                        if lo > hi {
                            return Err(format!("invalid glob syntax: reversed character range `{lo}-{hi}`"));
                        }
                        i += 3;
                        continue;
                    }
                    i += 1;
                }
                if !closed {
                    return Err("invalid glob syntax: unclosed `[` character class".into());
                }
            }
            '{' => {
                brace_depth += 1;
                if i + 1 < chars.len() && chars[i + 1] == '}' {
                    return Err("invalid glob syntax: empty brace group `{}`".into());
                }
            }
            '}' => {
                if brace_depth == 0 {
                    return Err("invalid glob syntax: unmatched `}`".into());
                }
                brace_depth -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    if brace_depth > 0 {
        return Err("invalid glob syntax: unclosed `{` brace group".into());
    }
    Ok(())
}

/// Normalize a valid glob into `/`-separated segments (`.` / `./` -> `["**"]`,
/// trailing `/` -> trailing `"**"`).
fn glob_to_segments(pattern: &str) -> Vec<String> {
    let norm = pattern.replace('\\', "/");
    let mut s = norm.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty() || s == "." {
        return vec!["**".to_owned()];
    }
    let trailing_slash = s.ends_with('/');
    let trimmed = s.trim_end_matches('/');
    let mut segs: Vec<String> = trimmed.split('/').filter(|seg| !seg.is_empty() && *seg != ".").map(str::to_owned).collect();
    if (trailing_slash || segs.is_empty()) && segs.last().map(String::as_str) != Some("**") {
        segs.push("**".to_owned());
    }
    segs
}

/// Expand `{a,b}` brace alternatives up to `limit`; returns `None` if braces are
/// unbalanced or expansion would exceed `limit`.
pub fn expand_braces(pattern: &str, limit: usize) -> Option<Vec<String>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut in_class = false;
    let mut open_idx = None;
    for (i, &c) in chars.iter().enumerate() {
        if in_class {
            if c == ']' {
                in_class = false;
            }
            continue;
        }
        match c {
            '[' => in_class = true,
            '{' => {
                open_idx = Some(i);
                break;
            }
            '}' => return None,
            _ => {}
        }
    }
    let Some(open) = open_idx else {
        return Some(vec![pattern.to_owned()]);
    };
    let mut depth = 0usize;
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut close = None;
    in_class = false;
    for (i, &c) in chars.iter().enumerate().skip(open + 1) {
        if in_class {
            cur.push(c);
            if c == ']' {
                in_class = false;
            }
            continue;
        }
        match c {
            '[' => {
                in_class = true;
                cur.push(c);
            }
            '{' => {
                depth += 1;
                cur.push(c);
            }
            '}' => {
                if depth == 0 {
                    parts.push(cur);
                    close = Some(i);
                    break;
                }
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(cur);
                cur = String::new();
            }
            _ => cur.push(c),
        }
    }
    let close = close?;
    let prefix: String = chars[..open].iter().collect();
    let suffix: String = chars[close + 1..].iter().collect();
    let mut out = Vec::new();
    for part in parts {
        let combined = format!("{prefix}{part}{suffix}");
        let expanded = expand_braces(&combined, limit.saturating_sub(out.len()))?;
        if out.len() + expanded.len() > limit {
            return None;
        }
        out.extend(expanded);
    }
    Some(out)
}

#[derive(Clone, Debug)]
enum SegTok {
    Literal(char),
    AnyChar,
    Star,
    Class { negated: bool, ranges: Vec<(char, char)> },
}

fn parse_segment_tokens(seg: &str) -> Option<Vec<SegTok>> {
    let chars: Vec<char> = seg.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                // Collapse consecutive `*` within a single segment.
                if !matches!(toks.last(), Some(SegTok::Star)) {
                    toks.push(SegTok::Star);
                }
                i += 1;
            }
            '?' => {
                toks.push(SegTok::AnyChar);
                i += 1;
            }
            '[' => {
                i += 1;
                let negated = if i < chars.len() && matches!(chars[i], '!' | '^') {
                    i += 1;
                    true
                } else {
                    false
                };
                let mut ranges = Vec::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == ']' {
                        closed = true;
                        i += 1;
                        break;
                    }
                    if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
                        ranges.push((chars[i], chars[i + 2]));
                        i += 3;
                    } else {
                        ranges.push((chars[i], chars[i]));
                        i += 1;
                    }
                }
                if !closed || ranges.is_empty() {
                    return None;
                }
                toks.push(SegTok::Class { negated, ranges });
            }
            c => {
                toks.push(SegTok::Literal(c));
                i += 1;
            }
        }
    }
    Some(toks)
}

fn class_matches(negated: bool, ranges: &[(char, char)], ch: char) -> bool {
    let in_range = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
    if negated { !in_range } else { in_range }
}

fn token_pair_may_match_same_char(a: &SegTok, b: &SegTok) -> bool {
    match (a, b) {
        (SegTok::AnyChar, _) | (_, SegTok::AnyChar) => true,
        (SegTok::Literal(x), SegTok::Literal(y)) => x == y,
        (SegTok::Literal(c), SegTok::Class { negated, ranges }) | (SegTok::Class { negated, ranges }, SegTok::Literal(c)) => {
            class_matches(*negated, ranges, *c)
        }
        (SegTok::Class { negated: neg_a, ranges: ra }, SegTok::Class { negated: neg_b, ranges: rb }) => {
            if *neg_a && *neg_b {
                return true;
            }
            // Check intersection over printable ASCII + endpoints of declared ranges.
            let mut candidates: Vec<char> = (' '..='~').filter(|&c| c != '/').collect();
            for &(lo, hi) in ra.iter().chain(rb.iter()) {
                candidates.push(lo);
                candidates.push(hi);
            }
            candidates.into_iter().any(|c| class_matches(*neg_a, ra, c) && class_matches(*neg_b, rb, c))
        }
        (SegTok::Star, _) | (_, SegTok::Star) => true,
    }
}

fn segment_matches_text(pat: &str, text: &str) -> bool {
    let Some(toks) = parse_segment_tokens(pat) else {
        return false;
    };
    let chars: Vec<char> = text.chars().collect();
    let m = toks.len();
    let n = chars.len();
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for tok in &toks {
        let mut next = vec![false; n + 1];
        match tok {
            SegTok::Star => {
                let mut seen_true = false;
                for j in 0..=n {
                    if dp[j] {
                        seen_true = true;
                    }
                    next[j] = seen_true;
                }
            }
            SegTok::AnyChar => {
                for j in 0..n {
                    if dp[j] {
                        next[j + 1] = true;
                    }
                }
            }
            SegTok::Literal(c) => {
                for j in 0..n {
                    if dp[j] && chars[j] == *c {
                        next[j + 1] = true;
                    }
                }
            }
            SegTok::Class { negated, ranges } => {
                for j in 0..n {
                    if dp[j] && class_matches(*negated, ranges, chars[j]) {
                        next[j + 1] = true;
                    }
                }
            }
        }
        dp = next;
    }
    let _ = m;
    dp[n]
}

fn single_segment_may_overlap(a: &str, b: &str) -> bool {
    // Conservatively treat mixed `**` inside a segment (e.g. `a**b`) as possibly overlapping.
    if (a.contains("**") && a != "**") || (b.contains("**") && b != "**") {
        return true;
    }
    let (Some(ta), Some(tb)) = (parse_segment_tokens(a), parse_segment_tokens(b)) else {
        return true;
    };
    let (m, n) = (ta.len(), tb.len());
    if (m + 1) * (n + 1) > MAX_DP_CELLS {
        return true;
    }
    let mut memo: Vec<Vec<Option<bool>>> = vec![vec![None; n + 1]; m + 1];
    fn solve(ta: &[SegTok], tb: &[SegTok], i: usize, j: usize, memo: &mut [Vec<Option<bool>>]) -> bool {
        if let Some(cached) = memo[i][j] {
            return cached;
        }
        let ans = if i == ta.len() && j == tb.len() {
            true
        } else {
            let mut ok = false;
            if i < ta.len()
                && matches!(ta[i], SegTok::Star)
                && (solve(ta, tb, i + 1, j, memo) || (j < tb.len() && solve(ta, tb, i, j + 1, memo)))
            {
                ok = true;
            }
            if !ok
                && j < tb.len()
                && matches!(tb[j], SegTok::Star)
                && (solve(ta, tb, i, j + 1, memo) || (i < ta.len() && solve(ta, tb, i + 1, j, memo)))
            {
                ok = true;
            }
            if !ok
                && i < ta.len()
                && j < tb.len()
                && !matches!(ta[i], SegTok::Star)
                && !matches!(tb[j], SegTok::Star)
                && token_pair_may_match_same_char(&ta[i], &tb[j])
            {
                ok = solve(ta, tb, i + 1, j + 1, memo);
            }
            ok
        };
        memo[i][j] = Some(ans);
        ans
    }
    solve(&ta, &tb, 0, 0, &mut memo)
}

fn segments_may_overlap(pa: &[String], pb: &[String]) -> bool {
    let (m, n) = (pa.len(), pb.len());
    if (m + 1) * (n + 1) > MAX_DP_CELLS {
        return true;
    }
    let mut memo: Vec<Vec<Option<bool>>> = vec![vec![None; n + 1]; m + 1];
    fn solve(pa: &[String], pb: &[String], i: usize, j: usize, memo: &mut [Vec<Option<bool>>]) -> bool {
        if let Some(cached) = memo[i][j] {
            return cached;
        }
        let ans = if i == pa.len() && j == pb.len() {
            true
        } else {
            let mut ok = false;
            if i < pa.len() && pa[i] == "**" && (solve(pa, pb, i + 1, j, memo) || (j < pb.len() && solve(pa, pb, i, j + 1, memo))) {
                ok = true;
            }
            if !ok && j < pb.len() && pb[j] == "**" && (solve(pa, pb, i, j + 1, memo) || (i < pa.len() && solve(pa, pb, i + 1, j, memo))) {
                ok = true;
            }
            if !ok && i < pa.len() && j < pb.len() && pa[i] != "**" && pb[j] != "**" && single_segment_may_overlap(&pa[i], &pb[j]) {
                ok = solve(pa, pb, i + 1, j + 1, memo);
            }
            ok
        };
        memo[i][j] = Some(ans);
        ans
    }
    solve(pa, pb, 0, 0, &mut memo)
}

/// Sound, conservative static overlap analyzer for two project-relative ownership globs.
/// Returns `false` ONLY when `a` and `b` are provably disjoint (no relative path can match both).
/// Returns `true` whenever an overlap exists or conservatively when uncertain / invalid.
pub fn globs_may_overlap(a: &str, b: &str) -> bool {
    if validate_ownership_glob(a).is_err() || validate_ownership_glob(b).is_err() {
        return true;
    }
    let (Some(exp_a), Some(exp_b)) = (expand_braces(a, MAX_BRACE_EXPANSIONS), expand_braces(b, MAX_BRACE_EXPANSIONS)) else {
        return true;
    };
    for alt_a in &exp_a {
        let segs_a = glob_to_segments(alt_a);
        for alt_b in &exp_b {
            let segs_b = glob_to_segments(alt_b);
            if segments_may_overlap(&segs_a, &segs_b) {
                return true;
            }
        }
    }
    false
}

/// Match a normalized project-relative path (e.g. `src/auth/login.rs`) against an ownership glob.
pub fn glob_matches_path(pattern: &str, rel_path: &str) -> bool {
    if validate_ownership_glob(pattern).is_err() {
        return false;
    }
    let path_norm = rel_path.replace('\\', "/");
    let mut p = path_norm.as_str();
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    let p = p.trim_end_matches('/');
    if p.is_empty() || p == "." {
        return false;
    }
    let path_segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    if path_segs.is_empty() || path_segs.contains(&"..") {
        return false;
    }
    let Some(alts) = expand_braces(pattern, MAX_BRACE_EXPANSIONS) else {
        return false;
    };
    for alt in alts {
        let pat_segs = glob_to_segments(&alt);
        if segments_match_path(&pat_segs, &path_segs) {
            return true;
        }
    }
    false
}

fn segments_match_path(pat: &[String], path: &[&str]) -> bool {
    let (m, n) = (pat.len(), path.len());
    let mut dp = vec![false; n + 1];
    dp[0] = true;
    for pseg in pat {
        let mut next = vec![false; n + 1];
        if pseg == "**" {
            let mut seen_true = false;
            for j in 0..=n {
                if dp[j] {
                    seen_true = true;
                }
                next[j] = seen_true;
            }
        } else {
            for j in 0..n {
                if dp[j] && segment_matches_text(pseg, path[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }
    let _ = m;
    dp[n]
}

fn has_valid_non_empty_owns(agent: &AgentNode) -> bool {
    !agent.limits.owns.is_empty() && agent.limits.owns.iter().all(|g| validate_ownership_glob(g).is_ok())
}

fn agents_provably_disjoint(a: &AgentNode, b: &AgentNode) -> bool {
    has_valid_non_empty_owns(a)
        && has_valid_non_empty_owns(b)
        && a.limits.owns.iter().all(|ga| b.limits.owns.iter().all(|gb| !globs_may_overlap(ga, gb)))
}

struct GroupAgent<'a> {
    /// ID reported for V09 (`OverlappingOwnership`): scoped inner agent ID if inside a Swarm.
    v09_id: NodeId,
    /// ID reported for V03 (`AliasedWorktree`): preserves top-level `Swarm` node ID for `repair_ops`.
    v03_id: NodeId,
    agent: &'a AgentNode,
}

fn expand_node_agents<'a>(
    flow: &'a Flow,
    scope: Option<&str>,
    node: &'a Node,
    top_v03_id: &NodeId,
    visited_swarms: &mut BTreeSet<SwarmId>,
    out: &mut Vec<GroupAgent<'a>>,
) {
    if node.off {
        return;
    }
    if let Some(agent) = node.kind.agent() {
        out.push(GroupAgent { v09_id: scope_id(scope, &node.id), v03_id: top_v03_id.clone(), agent });
    } else if let NodeKind::Swarm { swarm } = &node.kind
        && visited_swarms.insert(swarm.clone())
        && let Some(sub) = flow.swarms.get(swarm)
    {
        for inner in &sub.graph.nodes {
            expand_node_agents(flow, Some(swarm.as_str()), inner, top_v03_id, visited_swarms, out);
        }
    }
}

struct ConcurrencyCheck<'a> {
    flow: &'a Flow,
    scope: Option<&'a str>,
    nodes: &'a BTreeMap<NodeId, &'a Node>,
    policy: VerifyPolicy,
    seen_v03: &'a mut BTreeSet<(NodeId, Vec<NodeId>)>,
    seen_v09: &'a mut BTreeSet<(NodeId, NodeId, NodeId)>,
    violations: &'a mut Vec<Violation>,
}

impl ConcurrencyCheck<'_> {
    fn check_groups(&mut self, parallel_node: &NodeId, groups: &[Vec<NodeId>]) {
        if groups.len() < 2 {
            return;
        }
        let expanded: Vec<Vec<GroupAgent<'_>>> = groups
            .iter()
            .map(|g| {
                let mut list = Vec::new();
                for nid in g {
                    if let Some(node) = self.nodes.get(nid) {
                        let v03_id = scope_id(self.scope, &node.id);
                        expand_node_agents(self.flow, self.scope, node, &v03_id, &mut BTreeSet::new(), &mut list);
                    }
                }
                list
            })
            .collect();

        let par_scoped = scope_id(self.scope, parallel_node);

        // 1. V09: overlapping `owns` globs across concurrent branches/lanes/delegations.
        if self.policy.enforce_ownership_partition {
            for gi in 0..expanded.len() {
                for gj in (gi + 1)..expanded.len() {
                    for left in &expanded[gi] {
                        if !has_valid_non_empty_owns(left.agent) {
                            continue;
                        }
                        for right in &expanded[gj] {
                            if left.v09_id == right.v09_id || !has_valid_non_empty_owns(right.agent) {
                                continue;
                            }
                            if let Some((lg, rg)) = left
                                .agent
                                .limits
                                .owns
                                .iter()
                                .find_map(|a| right.agent.limits.owns.iter().find(|b| globs_may_overlap(a, b)).map(|b| (a, b)))
                            {
                                let key = (par_scoped.clone(), left.v09_id.clone(), right.v09_id.clone());
                                if self.seen_v09.insert(key) {
                                    self.violations.push(Violation::OverlappingOwnership {
                                        parallel: par_scoped.clone(),
                                        left: left.v09_id.clone(),
                                        right: right.v09_id.clone(),
                                        left_glob: lg.clone(),
                                        right_glob: rg.clone(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. V03: concurrent shared-worktree (`own_worktree: false`) `EditFiles` writers,
        //    exempting pairs whose valid non-empty `owns` globs are provably disjoint.
        if self.policy.enforce_worktree_linearity {
            let is_shared_writer =
                |ga: &GroupAgent<'_>| ga.agent.tools.builtin.contains(&Builtin::EditFiles) && !ga.agent.limits.own_worktree;
            let mut conflicting: Vec<NodeId> = Vec::new();
            for gi in 0..expanded.len() {
                for gj in (gi + 1)..expanded.len() {
                    for left in expanded[gi].iter().filter(|ga| is_shared_writer(ga)) {
                        for right in expanded[gj].iter().filter(|ga| is_shared_writer(ga)) {
                            if !agents_provably_disjoint(left.agent, right.agent) {
                                conflicting.push(left.v03_id.clone());
                                conflicting.push(right.v03_id.clone());
                            }
                        }
                    }
                }
            }
            if !conflicting.is_empty() {
                conflicting.sort();
                conflicting.dedup();
                if self.seen_v03.insert((par_scoped.clone(), conflicting.clone())) {
                    self.violations.push(Violation::AliasedWorktree { parallel: par_scoped, agents: conflicting });
                }
            }
        }
    }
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

    #[test]
    fn v07_review_mode_worktree_publish_is_blocking_and_default_merge_none_is_merging() {
        // 1. Blocking V07: own_worktree=true, merge=Some(MergeMode::Review) -> Commit (local, push=false)
        let mut unmerged = blank_flow();
        unmerged.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut unmerged,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    StepSpec::Agent {
                        id: Some("coder".into()),
                        role: "Coder".into(),
                        purpose: "Edits code".into(),
                        instructions: String::new(),
                        builtin: vec![Builtin::EditFiles],
                        own_worktree: true,
                        model: String::new(),
                        effort: None,
                        copies: None,
                        budget_per_task: None,
                        merge: Some(MergeMode::Review),
                        mcp: Default::default(),
                    },
                    StepSpec::Commit { id: Some("cm".into()), push: false },
                ],
            }],
        )
        .unwrap();

        let proof = verify_flow(&unmerged, VerifyPolicy::default());
        assert!(!proof.is_safe());
        assert!(proof.has_blocking_violations(&unmerged), "UnmergedWorktreePublish must block compile: {:?}", proof.violations);
        assert!(proof.violations.iter().any(|v| {
            v.code() == "V07"
                && v.tier(&unmerged) == ViolationTier::Blocking
                && matches!(v, Violation::UnmergedWorktreePublish { agent, sink, .. } if agent.as_str() == "coder" && sink.as_str() == "cm")
        }));

        // repair_ops fixes BOTH merge: Patch AND inserts RunTests gate so flow becomes fully safe!
        let fixes = repair_ops(&unmerged, &proof);
        assert!(!fixes.is_empty());
        let repaired = crate::ai_session::apply_make_safe(&unmerged, &fixes).expect("V07 repair succeeds");
        assert!(repaired.verify_report.is_safe(), "repaired V07 flow must be safe: {:?}", repaired.verify_report.violations);
        assert!(repaired.remaining_repairs.is_empty());

        // 2. Advisory V07: own_worktree=true, merge=None (inherits isolation.merge = Patch) -> Commit directly without gate
        let mut ungated = blank_flow();
        ungated.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut ungated,
            &[FlowOp::BuildPipeline {
                after: Some("trig".into()),
                steps: vec![
                    agent_spec("coder", "Coder", vec![Builtin::EditFiles], true),
                    StepSpec::Commit { id: Some("cm".into()), push: false },
                ],
            }],
        )
        .unwrap();
        let proof_ungated = verify_flow(&ungated, VerifyPolicy::default());
        assert!(!proof_ungated.is_safe());
        assert!(
            !proof_ungated.has_blocking_violations(&ungated),
            "merge: None (inherits Patch) without gate must be advisory UngatedWorktreePublish, not blocking: {:?}",
            proof_ungated.violations
        );
        assert!(proof_ungated.violations.iter().any(|v| {
            v.code() == "V07"
                && v.tier(&ungated) == ViolationTier::Advisory
                && matches!(v, Violation::UngatedWorktreePublish { agent, sink, .. } if agent.as_str() == "coder" && sink.as_str() == "cm")
        }));
        let fixes_ungated = repair_ops(&ungated, &proof_ungated);
        let repaired_ungated = crate::ai_session::apply_make_safe(&ungated, &fixes_ungated).expect("advisory V07 repair succeeds");
        assert!(
            repaired_ungated.verify_report.is_safe(),
            "repaired advisory V07 must be safe: {:?}",
            repaired_ungated.verify_report.violations
        );

        // 3. Intermediate gates (RunTests, Build, AskMeFirst) all satisfy V07 with merge: None even with direct Results wire!
        for gate in [
            StepSpec::RunTests { id: Some("gate".into()), title: "Tests".into(), command: None, filter: None },
            StepSpec::Build { id: Some("gate".into()), title: "Build".into(), check_only: true },
            StepSpec::AskMeFirst { id: Some("gate".into()), question: "Commit?".into() },
        ] {
            let mut gated = blank_flow();
            gated.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
            apply_ops(
                &mut gated,
                &[FlowOp::BuildPipeline {
                    after: Some("trig".into()),
                    steps: vec![
                        agent_spec("coder", "Coder", vec![Builtin::EditFiles], true),
                        gate,
                        StepSpec::Commit { id: Some("cm".into()), push: false },
                    ],
                }],
            )
            .unwrap();
            // Add passive direct `coder.result -> cm.changes` wire: must NOT trigger false-positive UngatedWorktreePublish.
            gated.graph.wires.push(Wire::new(
                crate::model::WireId::new("w_pass_res"),
                WireKind::Results,
                crate::model::PortRef { node: NodeId::new("coder"), port: crate::model::PortId::new("result") },
                crate::model::PortRef { node: NodeId::new("cm"), port: crate::model::PortId::new("changes") },
            ));
            let p = verify_flow(&gated, VerifyPolicy::default());
            assert!(p.is_safe(), "gated isolated publish with merge: None must satisfy V07: {:?}", p.violations);
        }
    }

    #[test]
    fn v08_validates_json_schema_and_jtd_and_catches_branch_and_loop_field_typos() {
        use serde_json::json;

        // 1. Schema validation matrix (valid JSON Schema + JTD vs malformed)
        assert!(validate_output_schema(&json!({
            "type": "object",
            "properties": { "verdict": { "type": "string", "enum": ["approve", "changes"] }, "meta": { "type": "object", "properties": { "ok": { "type": "boolean" } }, "required": ["ok"] } },
            "required": ["verdict"]
        })).is_ok());
        assert!(validate_output_schema(&json!({
            "properties": { "summary": { "type": "string" }, "issues": { "elements": { "properties": { "severity": { "enum": ["blocker", "minor"] } } } } },
            "optionalProperties": { "details": { "type": "string" } }
        })).is_ok());
        assert!(validate_output_schema(&json!({ "values": { "type": "string" } })).is_ok());

        for bad in [
            json!("string"),
            json!(123),
            json!([]),
            json!({}),
            json!({ "verdict": "string" }),
            json!({ "properties": {} }),
            json!({ "properties": "not-an-object" }),
            json!({ "properties": { "": { "type": "string" } } }),
            json!({ "properties": { "verdict": "string" } }),
            json!({ "type": "not_a_real_type" }),
            json!({ "enum": [] }),
            json!({ "properties": { "a": { "type": "string" } }, "optionalProperties": { "a": { "type": "string" } } }),
            json!({ "properties": { "verdict": { "type": "string" } }, "required": ["typo"] }),
        ] {
            assert!(validate_output_schema(&bad).is_err(), "expected malformed schema to fail: {bad}");
        }

        // 2. Helper to build OnPrompt -> Agent(output) -> Branch(Condition::Field) -> Report
        let make_branch_flow = |output: Option<Json>, field_path: &str| -> Flow {
            let mut f = blank_flow();
            let mut reviewer = Node::new(
                NodeId::new("rev"),
                [200.0, 0.0],
                NodeKind::Agent(AgentNode { role: "Reviewer".into(), output, ..Default::default() }),
            );
            reviewer.name = "Reviewer".into();
            f.graph.nodes.extend([
                Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
                reviewer,
                Node::new(
                    NodeId::new("br"),
                    [400.0, 0.0],
                    NodeKind::Branch { condition: Condition::Field { path: field_path.into(), equals: json!("approve") } },
                ),
            ]);
            f.graph.wires.extend([
                wire("w1", WireKind::RunsNext, ("trig", "then"), ("rev", "start")),
                wire("w2", WireKind::RunsNext, ("rev", "then"), ("br", "check")),
                wire("w3", WireKind::Results, ("rev", "result"), ("br", "value")),
            ]);
            f
        };

        let nested_schema = json!({
            "type": "object",
            "properties": {
                "verdict": { "enum": ["approve", "changes"] },
                "meta": { "type": "object", "properties": { "ok": { "type": "boolean" } } }
            },
            "optionalProperties": {
                "notes": { "type": "string" }
            }
        });

        // Valid top-level, nested, and optionalProperties references pass!
        for valid_field in ["verdict", "meta.ok", "notes"] {
            let f = make_branch_flow(Some(nested_schema.clone()), valid_field);
            let p = verify_flow(&f, VerifyPolicy::default());
            assert!(p.is_safe(), "valid field `{valid_field}` must pass V08: {:?}", p.violations);
        }

        // Typo'd field -> blocking V08 UnknownFieldReference listing available fields!
        let bad_branch = make_branch_flow(Some(nested_schema.clone()), "verdcit");
        let p_bad = verify_flow(&bad_branch, VerifyPolicy::default());
        assert!(p_bad.has_blocking_violations(&bad_branch));
        assert!(
            p_bad.violations.iter().any(|v| matches!(
                v,
                Violation::UnknownFieldReference { node, field, available, upstream }
                    if node.as_str() == "br"
                        && field == "verdcit"
                        && available.contains(&"verdict".to_owned())
                        && available.contains(&"meta.ok".to_owned())
                        && upstream == &[NodeId::new("rev")]
            )),
            "expected UnknownFieldReference: {:?}",
            p_bad.violations
        );

        // additionalProperties: true or JTD values permits arbitrary fields without false positive.
        let open_schema = json!({ "type": "object", "properties": { "verdict": { "type": "string" } }, "additionalProperties": true });
        assert!(verify_flow(&make_branch_flow(Some(open_schema), "anything_else"), VerifyPolicy::default()).is_safe());
        let values_schema = json!({ "values": { "type": "string" } });
        assert!(verify_flow(&make_branch_flow(Some(values_schema), "dynamic_key"), VerifyPolicy::default()).is_safe());

        // Schema-less upstream agent (output: None) never false-positives.
        assert!(verify_flow(&make_branch_flow(None, "verdict"), VerifyPolicy::default()).is_safe());

        // Malformed output schema emits blocking InvalidOutputSchema.
        let bad_schema_flow = make_branch_flow(Some(json!({ "verdict": "string" })), "verdict");
        let p_malformed = verify_flow(&bad_schema_flow, VerifyPolicy::default());
        assert!(p_malformed.has_blocking_violations(&bad_schema_flow));
        assert!(p_malformed.violations.iter().any(|v| matches!(v, Violation::InvalidOutputSchema { node, .. } if node.as_str() == "rev")));

        // LoopUntil(Condition::Field) typo caught via V08!
        let mut loop_flow = blank_flow();
        loop_flow.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(
                NodeId::new("lp"),
                [200.0, 0.0],
                NodeKind::LoopUntil { condition: Condition::Field { path: "meta.typo".into(), equals: json!(true) }, max_rounds: 3 },
            ),
            Node::new(
                NodeId::new("worker"),
                [400.0, 0.0],
                NodeKind::Agent(AgentNode { role: "Worker".into(), output: Some(nested_schema.clone()), ..Default::default() }),
            ),
        ]);
        loop_flow.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("lp", "start")),
            wire("w2", WireKind::RunsNext, ("lp", "body"), ("worker", "start")),
            wire("w3", WireKind::RunsNext, ("worker", "then"), ("lp", "again")),
            wire("w4", WireKind::Results, ("worker", "result"), ("lp", "value")),
        ]);
        let p_loop = verify_flow(&loop_flow, VerifyPolicy::default());
        assert!(p_loop.has_blocking_violations(&loop_flow));
        assert!(
            p_loop.violations.iter().any(|v| matches!(
                v,
                Violation::UnknownFieldReference { node, field, .. } if node.as_str() == "lp" && field == "meta.typo"
            )),
            "LoopUntil typo must trigger V08: {:?}",
            p_loop.violations
        );

        // WaitForAll wraps its lane results into a JSON array `[lane0, lane1]`, so
        // `WaitForAll -> Branch(Condition::Field { path: "0.verdict" })` must pass cleanly!
        let mut join_branch = blank_flow();
        join_branch.graph.nodes.extend([
            Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt),
            Node::new(NodeId::new("par"), [150.0, 0.0], NodeKind::Parallel { lanes: 2 }),
            Node::new(
                NodeId::new("rev_a"),
                [300.0, -80.0],
                NodeKind::Agent(AgentNode { role: "ReviewerA".into(), output: Some(nested_schema.clone()), ..Default::default() }),
            ),
            Node::new(
                NodeId::new("rev_b"),
                [300.0, 80.0],
                NodeKind::Agent(AgentNode { role: "ReviewerB".into(), output: Some(nested_schema), ..Default::default() }),
            ),
            Node::new(NodeId::new("join"), [480.0, 0.0], NodeKind::WaitForAll { inputs: 2 }),
            Node::new(
                NodeId::new("br"),
                [640.0, 0.0],
                NodeKind::Branch { condition: Condition::Field { path: "0.verdict".into(), equals: json!("approve") } },
            ),
        ]);
        join_branch.graph.wires.extend([
            wire("w1", WireKind::RunsNext, ("trig", "then"), ("par", "start")),
            wire("w2", WireKind::HandsWorkTo, ("par", "a"), ("rev_a", "task")),
            wire("w3", WireKind::HandsWorkTo, ("par", "b"), ("rev_b", "task")),
            wire("w4", WireKind::Results, ("rev_a", "result"), ("join", "a")),
            wire("w5", WireKind::Results, ("rev_b", "result"), ("join", "b")),
            wire("w6", WireKind::RunsNext, ("join", "then"), ("br", "check")),
            wire("w7", WireKind::Results, ("join", "all"), ("br", "value")),
        ]);
        let p_join = verify_flow(&join_branch, VerifyPolicy::default());
        assert!(p_join.is_safe(), "WaitForAll -> Branch(Field \"0.verdict\") must pass V08 cleanly: {:?}", p_join.violations);
    }

    #[test]
    fn v09_glob_overlap_matrix_invalid_globs_and_disjoint_shared_worktree_exemption() {
        // 1. Invalid glob rejection matrix
        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "\\windows\\system32",
            "C:/secret.txt",
            "~/secret.txt",
            "../outside.rs",
            "src/../secret.rs",
            "src//double.rs",
            "src/[unclosed.rs",
            "src/[].rs",
            "src/[z-a].rs",
            "src/{a,b",
            "src/a,b}",
            "src/{}.rs",
            "src/***/*.rs",
        ] {
            assert!(validate_ownership_glob(bad).is_err(), "expected invalid glob `{bad}` to be rejected");
            assert!(globs_may_overlap(bad, "src/lib.rs"), "invalid glob `{bad}` must fall back conservatively to true");
        }

        // 2. Disjoint pairs (must return false)
        for (a, b) in [
            ("src/auth/**", "src/billing/**"),
            ("src/auth/", "src/billing/"),
            ("src/*.rs", "src/*.py"),
            ("src/**/*.rs", "src/**/*.py"),
            ("src/a.rs", "src/b.rs"),
            ("crates/{auth,core}/**", "crates/billing/**"),
            ("src/foo*.rs", "src/bar*.rs"),
            ("src/a/b.rs", "src/a/c/b.rs"),
        ] {
            assert!(!globs_may_overlap(a, b), "expected `{a}` and `{b}` to be provably disjoint");
            assert!(!globs_may_overlap(b, a), "disjointness must be symmetric for `{b}` and `{a}`");
        }

        // 3. Overlapping pairs (must return true)
        for (a, b) in [
            ("src/**", "src/auth/**"),
            ("src/**/*.rs", "src/auth/**"),
            ("src/auth/**", "src/auth/login.rs"),
            ("src/auth/", "src/auth/login.rs"),
            ("src/lib.rs", "src/lib.rs"),
            ("src/*.rs", "src/lib.rs"),
            ("src/foo*.rs", "src/*bar.rs"),
            ("crates/{auth,billing}/**", "crates/billing/*.rs"),
            ("**", "tests/e2e.rs"),
        ] {
            assert!(globs_may_overlap(a, b), "expected `{a}` and `{b}` to overlap");
            assert!(globs_may_overlap(b, a), "overlap must be symmetric for `{b}` and `{a}`");
        }

        // 4. Path matching sanity
        assert!(glob_matches_path("src/auth/**", "src/auth/login.rs"));
        assert!(glob_matches_path("src/auth/**", "src/auth/sub/jwt.rs"));
        assert!(glob_matches_path("src/auth/", "src/auth/login.rs"));
        assert!(!glob_matches_path("src/auth/**", "src/auth2/login.rs"));
        assert!(!glob_matches_path("src/auth/**", "src/billing/charge.rs"));
        assert!(glob_matches_path("src/**/*.rs", "src/lib.rs"));
        assert!(glob_matches_path("src/**/*.rs", "src/a/b/c.rs"));
        assert!(!glob_matches_path("src/*.rs", "src/a/b.rs"));
        assert!(glob_matches_path("crates/{auth,core}/*.rs", "crates/core/lib.rs"));
        assert!(!glob_matches_path("src/auth/**", "../outside.rs"));

        // 5. Parallel shared-worktree (`own_worktree: false`) writers with PROVABLY DISJOINT `owns`
        //    satisfy BOTH V09 AND V03 (no AliasedWorktree false positive!).
        let mut disjoint_par = blank_flow();
        disjoint_par.graph.nodes.push(Node::new(NodeId::new("trig"), [0.0, 0.0], NodeKind::OnPrompt));
        apply_ops(
            &mut disjoint_par,
            &[
                FlowOp::FanOutParallel {
                    after: "trig".into(),
                    branches: vec![
                        vec![agent_spec("a1", "Auth", vec![Builtin::EditFiles], false)],
                        vec![agent_spec("a2", "Billing", vec![Builtin::EditFiles], false)],
                    ],
                    join_into: None,
                    parallel_id: Some("par".into()),
                    join_id: Some("join".into()),
                    consults: Vec::new(),
                },
                FlowOp::UpdateNode {
                    id: "a1".into(),
                    scope: None,
                    patch: NodePatch { owns: Some(vec!["src/auth/**".into()]), ..Default::default() },
                },
                FlowOp::UpdateNode {
                    id: "a2".into(),
                    scope: None,
                    patch: NodePatch { owns: Some(vec!["src/billing/**".into()]), ..Default::default() },
                },
            ],
        )
        .unwrap();
        let proof_disjoint = verify_flow(&disjoint_par, VerifyPolicy::default());
        assert!(
            proof_disjoint.is_safe(),
            "provably disjoint shared-worktree writers must satisfy V03 and V09: {:?}",
            proof_disjoint.violations
        );

        // 6. Overlapping `owns` across parallel lanes emits blocking V09 OverlappingOwnership!
        let mut overlap_par = disjoint_par.clone();
        apply_ops_incremental(
            &mut overlap_par,
            &[FlowOp::UpdateNode {
                id: "a2".into(),
                scope: None,
                patch: NodePatch { owns: Some(vec!["src/**/*.rs".into()]), ..Default::default() },
            }],
        )
        .unwrap();
        let proof_overlap = verify_flow(&overlap_par, VerifyPolicy::default());
        assert!(proof_overlap.has_blocking_violations(&overlap_par));
        assert!(
            proof_overlap.violations.iter().any(|v| matches!(
                v,
                Violation::OverlappingOwnership { parallel, left, right, left_glob, right_glob }
                    if parallel.as_str() == "par"
                        && left.as_str() == "a1"
                        && right.as_str() == "a2"
                        && left_glob == "src/auth/**"
                        && right_glob == "src/**/*.rs"
            )),
            "expected OverlappingOwnership: {:?}",
            proof_overlap.violations
        );

        // 7. Invalid `owns` traversal glob emits blocking InvalidOwnershipGlob AND does NOT exempt V03.
        let mut invalid_owns = disjoint_par.clone();
        apply_ops_incremental(
            &mut invalid_owns,
            &[FlowOp::UpdateNode {
                id: "a1".into(),
                scope: None,
                patch: NodePatch { owns: Some(vec!["../escape/**".into()]), ..Default::default() },
            }],
        )
        .unwrap();
        let proof_invalid = verify_flow(&invalid_owns, VerifyPolicy::default());
        assert!(proof_invalid.has_blocking_violations(&invalid_owns));
        assert!(proof_invalid.violations.iter().any(|v| matches!(
            v,
            Violation::InvalidOwnershipGlob { node, pattern, .. } if node.as_str() == "a1" && pattern == "../escape/**"
        )));
        assert!(
            proof_invalid.violations.iter().any(|v| matches!(v, Violation::AliasedWorktree { .. })),
            "invalid owns must not exempt shared-worktree V03"
        );
    }

    #[test]
    fn all_bundled_and_gallery_templates_pass_blocking_v07_v08_v09_checks() {
        for listed in crate::templates::TEMPLATES {
            let flow = crate::templates::template(listed.id).expect("template exists");
            let proof = verify_flow(&flow, VerifyPolicy::default());
            let blocking: Vec<_> =
                proof.blocking_violations(&flow).into_iter().filter(|v| matches!(v.code(), "V07" | "V08" | "V09")).collect();
            assert!(blocking.is_empty(), "bundled template `{}` has blocking V07-V09 violations: {blocking:?}", listed.id);
        }
        for entry in crate::gallery::GALLERY {
            let flow = crate::gallery::gallery(entry.id).expect("gallery exists");
            let proof = verify_flow(&flow, VerifyPolicy::default());
            let blocking: Vec<_> =
                proof.blocking_violations(&flow).into_iter().filter(|v| matches!(v.code(), "V07" | "V08" | "V09")).collect();
            assert!(blocking.is_empty(), "gallery template `{}` has blocking V07-V09 violations: {blocking:?}", entry.id);
        }
    }
}
