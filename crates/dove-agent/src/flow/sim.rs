//! Pure `FlowEffect` step-machine & Deterministic Simulation Testing (DST) for [`Flow`].
//!
//! Decouples flow control-plane scheduling (token routing, `Parallel`/`WaitForAll` joins,
//! `Swarm` nested scopes, `retry` back-edges, `AfterLimit::GoOn`, `LoopUntil`, `AskMeFirst`,
//! `Seats` concurrency caps, `Budget` enforcement, and dynamic taint/approval/worktree/witness
//! invariants) from OS threads, wall clocks, and live LLM APIs.
//!
//! Driven by a deterministic `u64` seed (`SplitMix64`), [`FlowSim`] explores adversarial
//! parallel completion orders, tool failures, approval timeouts, and budget exhaustion at
//! 10,000+ simulated flow runs/sec and $0 LLM cost — cross-checking runtime execution against
//! [`dove_flow::verify::verify_flow`] static safety certificates.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use dove_flow::{AfterLimit, Builtin, Condition, Flow, Graph, NoAnswer, Node, NodeId, NodeKind, Wire, WireKind};

/// Fast, zero-dependency deterministic 64-bit PRNG (SplitMix64).
#[derive(Clone, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    /// Uniform integer in `0..upper` (returns `0` when `upper <= 1`).
    pub fn gen_range(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % upper
    }
}

/// Kind of check/gate effect emitted by the step-machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    RunTests,
    Build,
    Branch,
    LoopUntil,
}

/// Kind of external or repository side-effect sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkKind {
    OpenPullRequest,
    CommitPush,
    CommitLocal,
    RunCommand,
    McpTool,
    ExternalReport,
}

/// Pure side-effect description yielded by the flow control-plane step-machine.
#[derive(Clone, Debug, PartialEq)]
pub enum FlowEffect {
    InvokeAgent { path: String, role: String, edit_files: bool, own_worktree: bool, web_or_browser: bool, copies: u16, input_tainted: bool },
    RunCheck { path: String, kind: CheckKind, input_tainted: bool },
    AskApproval { path: String, no_answer: NoAnswer, input_tainted: bool },
    ExecuteSink { path: String, sink_kind: SinkKind, input_tainted: bool, approved: bool, test_witness_fresh: bool },
}

/// Result of an `AskMeFirst` gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Declined,
    NoAnswerTimeout,
}

/// Outcome returned by an [`EffectOracle`] when executing a [`FlowEffect`].
#[derive(Clone, Debug, PartialEq)]
pub enum EffectOutcome {
    AgentDone { ok: bool, spend_usd: f64, mutated_files: bool, produced_taint: bool },
    CheckResult { passed: bool, spend_usd: f64 },
    ApprovalResult(ApprovalOutcome),
    SinkDone { ok: bool },
}

/// Pluggable effect handler + scheduler policy for [`FlowSim`].
pub trait EffectOracle {
    fn handle(&mut self, effect: &FlowEffect) -> EffectOutcome;
    fn pick_index(&mut self, len: usize) -> usize;
}

/// Fault-injection profile controlling deterministic simulation runs.
#[derive(Clone, Debug)]
pub struct FaultProfile {
    pub check_pass_prob: f64,
    pub approval_grant_prob: f64,
    pub approval_timeout_prob: f64,
    pub agent_fail_prob: f64,
    pub min_task_cost: f64,
    pub max_task_cost: f64,
    pub adversarial_schedule: bool,
}

impl Default for FaultProfile {
    fn default() -> Self {
        Self {
            check_pass_prob: 0.65,
            approval_grant_prob: 0.70,
            approval_timeout_prob: 0.15,
            agent_fail_prob: 0.0,
            min_task_cost: 0.02,
            max_task_cost: 0.18,
            adversarial_schedule: true,
        }
    }
}

/// Seeded adversarial effect oracle for DST fuzzing.
#[derive(Clone, Debug)]
pub struct SeededOracle {
    rng: SplitMix64,
    profile: FaultProfile,
}

impl SeededOracle {
    pub fn new(seed: u64, profile: FaultProfile) -> Self {
        Self { rng: SplitMix64::new(seed), profile }
    }

    fn sample_cost(&mut self) -> f64 {
        let span = (self.profile.max_task_cost - self.profile.min_task_cost).max(0.0);
        self.profile.min_task_cost + self.rng.next_f64() * span
    }
}

impl EffectOracle for SeededOracle {
    fn handle(&mut self, effect: &FlowEffect) -> EffectOutcome {
        match effect {
            FlowEffect::InvokeAgent { edit_files, web_or_browser, .. } => {
                let ok = self.rng.next_f64() >= self.profile.agent_fail_prob;
                let spend_usd = self.sample_cost();
                EffectOutcome::AgentDone { ok, spend_usd, mutated_files: ok && *edit_files, produced_taint: *web_or_browser }
            }
            FlowEffect::RunCheck { kind, .. } => {
                let passed = self.rng.next_f64() < self.profile.check_pass_prob;
                let spend_usd = if *kind == CheckKind::Branch { 0.005 } else { 0.0 };
                EffectOutcome::CheckResult { passed, spend_usd }
            }
            FlowEffect::AskApproval { .. } => {
                let r = self.rng.next_f64();
                let outcome = if r < self.profile.approval_timeout_prob {
                    ApprovalOutcome::NoAnswerTimeout
                } else if r < self.profile.approval_timeout_prob + self.profile.approval_grant_prob {
                    ApprovalOutcome::Approved
                } else {
                    ApprovalOutcome::Declined
                };
                EffectOutcome::ApprovalResult(outcome)
            }
            FlowEffect::ExecuteSink { .. } => EffectOutcome::SinkDone { ok: true },
        }
    }

    fn pick_index(&mut self, len: usize) -> usize {
        if !self.profile.adversarial_schedule || len <= 1 {
            return 0;
        }
        self.rng.gen_range(len)
    }
}

/// Concrete runtime safety or liveness violation caught dynamically during simulation.
#[derive(Clone, Debug, PartialEq)]
pub enum RuntimeViolation {
    /// Dynamic V01: Tainted data reached a protected sink without declassification.
    TaintLeakToSink { sink: String, sources: Vec<String> },
    /// Dynamic V02: Destructive push/PR executed without an active human approval.
    UnapprovedDestructiveSink { sink: String },
    /// Dynamic V02b: A single `AskMeFirst` approval reached multiple distinct destructive sinks.
    ApprovalReplay { gate: String, sinks: Vec<String> },
    /// Dynamic V03: Concurrent `EditFiles` agents mutated the shared working tree (`own_worktree: false`).
    ConcurrentSharedWorktreeRace { agents: Vec<String> },
    /// Dynamic V04: `Commit` or `OpenPullRequest` executed after an `EditFiles` mutation invalidated tests.
    StaleTestWitnessCommit { sink: String, mutator: String },
    /// Seat concurrency limit exceeded.
    SeatLimitExceeded { active: usize, limit: usize },
    /// Spend exceeded `budget + max_single_task_cost` overshoot allowance.
    BudgetExceeded { spent_usd: f64, limit_usd: f64, allowance: f64 },
    /// `WaitForAll` join starved with partial arrivals despite no halt/decline/failure.
    WaitForAllDeadlock { join_node: String, arrived: usize, expected: usize },
    /// Simulation exceeded safety step bound (potential livelock / infinite cycle).
    StepBoundExceeded { steps: usize },
}

/// Terminal reason a simulated flow run stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaltReason {
    Completed,
    BudgetExhausted,
    ApprovalDeclined,
    CheckRetryExhausted,
    AgentFailed,
    Deadlocked,
    StepBoundExceeded,
}

/// Compact audit trace entry emitted on each step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimStep {
    pub step: usize,
    pub node: String,
    pub action: String,
}

/// Complete report of one deterministic simulation run.
#[derive(Clone, Debug)]
pub struct SimReport {
    pub seed: u64,
    pub steps: usize,
    pub agents_invoked: usize,
    pub checks_run: usize,
    pub retries_taken: usize,
    pub spend_usd: f64,
    pub max_concurrent_agents: usize,
    pub halt_reason: HaltReason,
    pub violations: Vec<RuntimeViolation>,
    pub trace: Vec<SimStep>,
}

impl SimReport {
    pub fn is_clean(&self) -> bool {
        self.violations.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TestWitness {
    Untested,
    Fresh,
    StaleAfterEdit(String),
}

/// Security & typestate lineage carried dynamically along wires.
#[derive(Clone, Debug)]
struct TokenState {
    taint: BTreeSet<String>,
    approved_by: BTreeSet<String>,
    test_witness: TestWitness,
    ok: bool,
}

impl Default for TokenState {
    fn default() -> Self {
        Self { taint: BTreeSet::new(), approved_by: BTreeSet::new(), test_witness: TestWitness::Untested, ok: true }
    }
}

impl TokenState {
    fn merge_all(tokens: &[TokenState]) -> Self {
        let mut taint = BTreeSet::new();
        let mut approved_by: Option<BTreeSet<String>> = None;
        let mut test_witness = TestWitness::Untested;
        let mut ok = true;
        for t in tokens {
            taint.extend(t.taint.iter().cloned());
            approved_by = Some(match approved_by {
                None => t.approved_by.clone(),
                Some(prev) => prev.intersection(&t.approved_by).cloned().collect(),
            });
            match (&test_witness, &t.test_witness) {
                (TestWitness::StaleAfterEdit(_), _) => {}
                (_, TestWitness::StaleAfterEdit(m)) => test_witness = TestWitness::StaleAfterEdit(m.clone()),
                (TestWitness::Untested, TestWitness::Fresh) => test_witness = TestWitness::Fresh,
                _ => {}
            }
            if !t.ok {
                ok = false;
            }
        }
        Self { taint, approved_by: approved_by.unwrap_or_default(), test_witness, ok }
    }
}

#[derive(Clone, Debug)]
struct PendingActivation {
    scope: String,
    node_id: NodeId,
    port: String,
    token: TokenState,
}

#[derive(Clone, Debug)]
struct InFlightAgent {
    scope: String,
    node_id: NodeId,
    role: String,
    edit_files: bool,
    own_worktree: bool,
    web_or_browser: bool,
    copies: u16,
    token: TokenState,
}

/// Pure single-threaded step-machine simulating a [`Flow`] with dynamic invariant monitoring.
pub struct FlowSim<'a> {
    flow: &'a Flow,
    max_agents: usize,
    max_steps: usize,
    reserve_per_agent: f64,
    record_trace: bool,
    ready: Vec<PendingActivation>,
    in_flight: Vec<InFlightAgent>,
    open_swarms: BTreeSet<String>,
    swarm_tokens: HashMap<String, Vec<TokenState>>,
    joins: HashMap<String, BTreeMap<String, TokenState>>,
    exec_joins: HashMap<(String, String), BTreeSet<String>>,
    retries: HashMap<String, u8>,
    rounds: HashMap<String, u8>,
    gate_sinks: HashMap<String, BTreeSet<String>>,
    spend_usd: f64,
    reserved_usd: f64,
    steps: usize,
    agents_invoked: usize,
    checks_run: usize,
    retries_taken: usize,
    max_concurrent_agents: usize,
    stopped: Option<HaltReason>,
    violations: Vec<RuntimeViolation>,
    trace: Vec<SimStep>,
}

impl<'a> FlowSim<'a> {
    pub fn new(flow: &'a Flow) -> Self {
        let max_agents = usize::from(flow.limits.max_agents).max(1);
        Self {
            flow,
            max_agents,
            max_steps: 20_000,
            reserve_per_agent: 0.18,
            record_trace: false,
            ready: Vec::new(),
            in_flight: Vec::new(),
            open_swarms: BTreeSet::new(),
            swarm_tokens: HashMap::new(),
            joins: HashMap::new(),
            exec_joins: HashMap::new(),
            retries: HashMap::new(),
            rounds: HashMap::new(),
            gate_sinks: HashMap::new(),
            spend_usd: 0.0,
            reserved_usd: 0.0,
            steps: 0,
            agents_invoked: 0,
            checks_run: 0,
            retries_taken: 0,
            max_concurrent_agents: 0,
            stopped: None,
            violations: Vec::new(),
            trace: Vec::new(),
        }
    }

    pub fn with_trace(mut self, enabled: bool) -> Self {
        self.record_trace = enabled;
        self
    }

    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.max_steps = max_steps;
        self
    }

    /// Execute the flow to completion (or halt) using `oracle` and return a complete [`SimReport`].
    pub fn run(mut self, seed: u64, oracle: &mut impl EffectOracle, overshoot_allowance: f64) -> SimReport {
        self.seed_triggers();

        while self.stopped.is_none() {
            if self.steps >= self.max_steps {
                self.violations.push(RuntimeViolation::StepBoundExceeded { steps: self.steps });
                self.stopped = Some(HaltReason::StepBoundExceeded);
                break;
            }

            // Close any open swarms whose nested scope has completely drained.
            self.drain_finished_swarms();

            let has_seat = self.in_flight.len() < self.max_agents;
            // Exact `flow/budget.rs::try_reserve` `Admit::Wait` semantics: while agents are
            // already in flight, hold back new concurrent launches that would exceed `budget`.
            let budget_wait = self
                .flow
                .limits
                .budget
                .is_some_and(|limit| !self.in_flight.is_empty() && self.spend_usd + self.reserved_usd + self.reserve_per_agent > limit);
            let can_start_agent = has_seat && !budget_wait;
            let ready_choices: Vec<usize> = self
                .ready
                .iter()
                .enumerate()
                .filter(|(_, act)| if can_start_agent { true } else { !self.is_agent_node(&act.scope, &act.node_id) })
                .map(|(idx, _)| idx)
                .collect();

            let total_choices = ready_choices.len() + self.in_flight.len();
            if total_choices == 0 {
                break;
            }

            self.steps += 1;
            let pick = oracle.pick_index(total_choices);
            if pick < ready_choices.len() {
                let idx = ready_choices[pick];
                let act = self.ready.remove(idx);
                self.step_activation(act, oracle);
            } else {
                let flight_idx = pick - ready_choices.len();
                let flight = self.in_flight.remove(flight_idx);
                self.complete_agent(flight, oracle);
            }
        }

        // Check budget bound invariant.
        if let Some(limit_usd) = self.flow.limits.budget
            && self.spend_usd > limit_usd + overshoot_allowance + 1e-6
        {
            self.violations.push(RuntimeViolation::BudgetExceeded { spent_usd: self.spend_usd, limit_usd, allowance: overshoot_allowance });
        }

        // Check for WaitForAll deadlock/starvation if run ended without an expected halt.
        let mut halt_reason = self.stopped.unwrap_or(HaltReason::Completed);
        if halt_reason == HaltReason::Completed {
            for (join_path, arrived_map) in &self.joins {
                if !arrived_map.is_empty() {
                    let expected = self.wired_join_lanes(join_path).len();
                    self.violations.push(RuntimeViolation::WaitForAllDeadlock {
                        join_node: join_path.clone(),
                        arrived: arrived_map.len(),
                        expected,
                    });
                    halt_reason = HaltReason::Deadlocked;
                }
            }
        }

        SimReport {
            seed,
            steps: self.steps,
            agents_invoked: self.agents_invoked,
            checks_run: self.checks_run,
            retries_taken: self.retries_taken,
            spend_usd: self.spend_usd,
            max_concurrent_agents: self.max_concurrent_agents,
            halt_reason,
            violations: self.violations,
            trace: self.trace,
        }
    }

    fn seed_triggers(&mut self) {
        let triggers: Vec<NodeId> = self.flow.graph.nodes.iter().filter(|n| n.kind.is_trigger()).map(|n| n.id.clone()).collect();
        for tid in triggers {
            self.ready.push(PendingActivation {
                scope: String::new(),
                node_id: tid,
                port: "start".to_owned(),
                token: TokenState::default(),
            });
        }
    }

    fn graph_for_scope(&self, scope: &str) -> Option<&'a Graph> {
        if scope.is_empty() {
            return Some(&self.flow.graph);
        }
        let mut current = &self.flow.graph;
        for part in scope.trim_end_matches('/').split('/') {
            let node = current.nodes.iter().find(|n| n.id.as_str() == part)?;
            let NodeKind::Swarm { swarm } = &node.kind else { return None };
            current = &self.flow.swarms.get(swarm)?.graph;
        }
        Some(current)
    }

    fn node_at(&self, scope: &str, id: &NodeId) -> Option<&'a Node> {
        self.graph_for_scope(scope)?.node(id)
    }

    fn is_agent_node(&self, scope: &str, id: &NodeId) -> bool {
        self.node_at(scope, id).is_some_and(|n| !n.off && n.kind.agent().is_some())
    }

    fn scoped(scope: &str, id: &NodeId) -> String {
        if scope.is_empty() { id.as_str().to_owned() } else { format!("{scope}{}", id.as_str()) }
    }

    fn log_step(&mut self, node: String, action: impl Into<String>) {
        if self.record_trace {
            self.trace.push(SimStep { step: self.steps, node, action: action.into() });
        }
    }

    fn budget_exceeded(&self) -> bool {
        self.flow.limits.budget.is_some_and(|limit| self.spend_usd >= limit)
    }

    fn step_activation(&mut self, act: PendingActivation, oracle: &mut impl EffectOracle) {
        let Some(node) = self.node_at(&act.scope, &act.node_id) else { return };
        let path = Self::scoped(&act.scope, &act.node_id);

        if node.off {
            self.log_step(path.clone(), "off-passthrough");
            let ports: &[&str] = match node.kind {
                NodeKind::LoopUntil { .. } if act.port == "again" => &["done"],
                NodeKind::LoopUntil { .. } => &["body"],
                _ => &["then", "yes", "approved", "body"],
            };
            for p in ports {
                self.fire(&act.scope, &act.node_id, p, &act.token);
            }
            return;
        }

        match &node.kind {
            NodeKind::OnPrompt | NodeKind::OnFileSave { .. } | NodeKind::OnSchedule { .. } | NodeKind::OnMerge { .. } => {
                self.log_step(path, "trigger");
                self.fire(&act.scope, &act.node_id, "task", &act.token);
                self.fire(&act.scope, &act.node_id, "then", &act.token);
            }
            NodeKind::OnPrComment { .. } | NodeKind::OnIssue { .. } | NodeKind::OnPullRequest { .. } => {
                let mut tok = act.token;
                tok.taint.insert(path.clone());
                self.log_step(path, "untrusted-trigger");
                self.fire(&act.scope, &act.node_id, "task", &tok);
                self.fire(&act.scope, &act.node_id, "then", &tok);
            }
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => {
                if self.budget_exceeded() {
                    self.log_step(path, "budget-halt");
                    self.stopped = Some(HaltReason::BudgetExhausted);
                    return;
                }
                let edit_files = agent.tools.builtin.contains(&Builtin::EditFiles);
                let own_worktree = agent.limits.own_worktree;
                let web_or_browser = agent.tools.builtin.contains(&Builtin::Web) || agent.tools.builtin.contains(&Builtin::Browser);
                let copies = agent.limits.copies.max(1);

                // Check multi-copy shared-worktree violation immediately (V03b).
                if edit_files && !own_worktree && copies > 1 {
                    self.violations
                        .push(RuntimeViolation::ConcurrentSharedWorktreeRace { agents: vec![format!("{path}(copies={copies})")] });
                }

                // Admit onto a concurrency seat and reserve budget.
                self.reserved_usd += self.reserve_per_agent;
                self.in_flight.push(InFlightAgent {
                    scope: act.scope.clone(),
                    node_id: act.node_id.clone(),
                    role: agent.role.clone(),
                    edit_files,
                    own_worktree,
                    web_or_browser,
                    copies,
                    token: act.token.clone(),
                });
                self.max_concurrent_agents = self.max_concurrent_agents.max(self.in_flight.len());
                if self.in_flight.len() > self.max_agents {
                    self.violations.push(RuntimeViolation::SeatLimitExceeded { active: self.in_flight.len(), limit: self.max_agents });
                }

                // Detect concurrent shared-worktree writers across all currently in-flight agents (V03a).
                let shared_writers: Vec<String> =
                    self.in_flight.iter().filter(|a| a.edit_files && !a.own_worktree).map(|a| Self::scoped(&a.scope, &a.node_id)).collect();
                if shared_writers.len() >= 2 {
                    self.violations.push(RuntimeViolation::ConcurrentSharedWorktreeRace { agents: shared_writers });
                }

                // If this agent delegates via `hands` to children, launch children concurrently now.
                if let Some(graph) = self.graph_for_scope(&act.scope) {
                    let hands_targets: Vec<NodeId> = graph
                        .wires
                        .iter()
                        .filter(|w| w.from.node == act.node_id && w.kind == WireKind::HandsWorkTo && w.from.port.as_str() == "hands")
                        .map(|w| w.to.node.clone())
                        .collect();
                    for child in hands_targets {
                        self.ready.push(PendingActivation {
                            scope: act.scope.clone(),
                            node_id: child,
                            port: "task".to_owned(),
                            token: act.token.clone(),
                        });
                    }
                }
                self.log_step(path, "agent-start");
            }
            NodeKind::Swarm { .. } => {
                let inner_scope = format!("{path}/");
                self.open_swarms.insert(path.clone());
                self.swarm_tokens.insert(path.clone(), vec![act.token.clone()]);
                self.log_step(path.clone(), "swarm-enter");
                if let Some(inner) = self.graph_for_scope(&inner_scope)
                    && let Some(input) = inner.nodes.iter().find(|n| matches!(n.kind, NodeKind::SwarmInput))
                {
                    let input_id = input.id.clone();
                    self.fire(&inner_scope, &input_id, "task", &act.token);
                    self.fire(&inner_scope, &input_id, "then", &act.token);
                }
            }
            NodeKind::SwarmOutput { .. } => {
                if act.port == "done" {
                    let swarm_path = act.scope.trim_end_matches('/').to_owned();
                    self.swarm_tokens.entry(swarm_path.clone()).or_default().push(act.token);
                    self.complete_swarm(&swarm_path);
                }
            }
            NodeKind::Parallel { lanes } => {
                self.log_step(path, format!("parallel({lanes})"));
                for lane in 0..*lanes {
                    let port = dove_flow::ports::lane(lane);
                    self.fire(&act.scope, &act.node_id, &port, &act.token);
                }
            }
            NodeKind::WaitForAll { .. } => {
                // WaitForAll is driven via `WireKind::Results` delivery in `deliver_result`.
            }
            NodeKind::RunTests { .. } | NodeKind::Build { .. } => {
                self.checks_run += 1;
                let kind = if matches!(node.kind, NodeKind::RunTests { .. }) { CheckKind::RunTests } else { CheckKind::Build };
                let outcome = oracle.handle(&FlowEffect::RunCheck { path: path.clone(), kind, input_tainted: !act.token.taint.is_empty() });
                let passed = match outcome {
                    EffectOutcome::CheckResult { passed, spend_usd } => {
                        self.spend_usd += spend_usd;
                        passed
                    }
                    _ => true,
                };
                if passed {
                    let mut tok = act.token;
                    tok.taint.clear();
                    tok.test_witness = TestWitness::Fresh;
                    tok.ok = true;
                    self.log_step(path, "check-pass");
                    self.fire(&act.scope, &act.node_id, "yes", &tok);
                } else {
                    let mut tok = act.token;
                    tok.ok = false;
                    self.log_step(path, "check-fail");
                    self.fire_check_failure(&act.scope, &act.node_id, &tok);
                }
            }
            NodeKind::Branch { .. } => {
                self.checks_run += 1;
                let outcome = oracle.handle(&FlowEffect::RunCheck {
                    path: path.clone(),
                    kind: CheckKind::Branch,
                    input_tainted: !act.token.taint.is_empty(),
                });
                let passed = match outcome {
                    EffectOutcome::CheckResult { passed, spend_usd } => {
                        self.spend_usd += spend_usd;
                        passed
                    }
                    _ => true,
                };
                if passed {
                    let mut tok = act.token;
                    tok.ok = true;
                    self.log_step(path, "branch-yes");
                    self.fire(&act.scope, &act.node_id, "yes", &tok);
                } else {
                    let mut tok = act.token;
                    tok.ok = false;
                    self.log_step(path, "branch-no");
                    self.fire_check_failure(&act.scope, &act.node_id, &tok);
                }
            }
            NodeKind::LoopUntil { max_rounds, .. } => {
                let max = (*max_rounds).max(1);
                if act.port != "again" {
                    self.rounds.insert(path.clone(), 1);
                    self.log_step(path, "loop-start(1)");
                    self.fire(&act.scope, &act.node_id, "body", &act.token);
                } else {
                    self.checks_run += 1;
                    let passed = match oracle.handle(&FlowEffect::RunCheck {
                        path: path.clone(),
                        kind: CheckKind::LoopUntil,
                        input_tainted: !act.token.taint.is_empty(),
                    }) {
                        EffectOutcome::CheckResult { passed, spend_usd } => {
                            self.spend_usd += spend_usd;
                            passed
                        }
                        _ => true,
                    };
                    let round = *self.rounds.get(&path).unwrap_or(&1);
                    if passed {
                        self.log_step(path, format!("loop-done({round})"));
                        self.fire(&act.scope, &act.node_id, "done", &act.token);
                    } else if round >= max {
                        self.log_step(path, format!("loop-gaveup({round})"));
                        self.fire(&act.scope, &act.node_id, "gaveUp", &act.token);
                    } else {
                        self.rounds.insert(path.clone(), round + 1);
                        self.log_step(path, format!("loop-next({})", round + 1));
                        self.fire(&act.scope, &act.node_id, "body", &act.token);
                    }
                }
            }
            NodeKind::AskMeFirst { if_no_answer, .. } => {
                let outcome = match oracle.handle(&FlowEffect::AskApproval {
                    path: path.clone(),
                    no_answer: *if_no_answer,
                    input_tainted: !act.token.taint.is_empty(),
                }) {
                    EffectOutcome::ApprovalResult(o) => o,
                    _ => ApprovalOutcome::Approved,
                };
                match outcome {
                    ApprovalOutcome::Approved => {
                        let mut tok = act.token;
                        if *if_no_answer != NoAnswer::Approve {
                            tok.taint.clear();
                            tok.approved_by.insert(path.clone());
                        }
                        self.log_step(path, "ask-approved");
                        self.fire(&act.scope, &act.node_id, "approved", &tok);
                    }
                    ApprovalOutcome::NoAnswerTimeout if *if_no_answer == NoAnswer::Approve => {
                        // Unsafe auto-approve bypasses human declassification and approval dominance!
                        self.log_step(path, "ask-timeout-auto-approve");
                        self.fire(&act.scope, &act.node_id, "approved", &act.token);
                    }
                    ApprovalOutcome::Declined | ApprovalOutcome::NoAnswerTimeout => {
                        self.log_step(path, "ask-declined");
                        let has_declined_wire = self
                            .graph_for_scope(&act.scope)
                            .is_some_and(|g| g.wires.iter().any(|w| w.from.node == act.node_id && w.from.port.as_str() == "declined"));
                        if has_declined_wire {
                            let mut tok = act.token;
                            tok.ok = false;
                            self.fire(&act.scope, &act.node_id, "declined", &tok);
                        } else {
                            self.stopped = Some(HaltReason::ApprovalDeclined);
                        }
                    }
                }
            }
            NodeKind::OpenPullRequest { .. } => {
                self.check_sink(&path, SinkKind::OpenPullRequest, &act.token, oracle);
                self.fire(&act.scope, &act.node_id, "then", &act.token);
            }
            NodeKind::Commit { push, .. } => {
                let kind = if *push { SinkKind::CommitPush } else { SinkKind::CommitLocal };
                self.check_sink(&path, kind, &act.token, oracle);
                self.fire(&act.scope, &act.node_id, "then", &act.token);
            }
            NodeKind::RunCommand { .. } => {
                self.check_sink(&path, SinkKind::RunCommand, &act.token, oracle);
                self.fire(&act.scope, &act.node_id, "then", &act.token);
            }
            NodeKind::ReportToYou(report) => {
                if report.destinations.iter().any(|d| d.enabled) {
                    self.check_sink(&path, SinkKind::ExternalReport, &act.token, oracle);
                } else {
                    self.log_step(path, "report-local");
                }
            }
            NodeKind::McpTool { .. } => {
                self.check_sink(&path, SinkKind::McpTool, &act.token, oracle);
                self.fire(&act.scope, &act.node_id, "then", &act.token);
            }
            NodeKind::SwarmInput => {}
        }
    }

    fn complete_agent(&mut self, flight: InFlightAgent, oracle: &mut impl EffectOracle) {
        self.reserved_usd = (self.reserved_usd - self.reserve_per_agent).max(0.0);
        let path = Self::scoped(&flight.scope, &flight.node_id);
        self.agents_invoked += 1;
        let outcome = oracle.handle(&FlowEffect::InvokeAgent {
            path: path.clone(),
            role: flight.role,
            edit_files: flight.edit_files,
            own_worktree: flight.own_worktree,
            web_or_browser: flight.web_or_browser,
            copies: flight.copies,
            input_tainted: !flight.token.taint.is_empty(),
        });
        let (ok, spend_usd, mutated_files, produced_taint) = match outcome {
            EffectOutcome::AgentDone { ok, spend_usd, mutated_files, produced_taint } => (ok, spend_usd, mutated_files, produced_taint),
            _ => (true, 0.0, flight.edit_files, flight.web_or_browser),
        };
        self.spend_usd += spend_usd;

        let mut tok = flight.token;
        tok.ok = ok;
        if produced_taint {
            tok.taint.insert(path.clone());
        }
        if mutated_files && matches!(tok.test_witness, TestWitness::Fresh | TestWitness::StaleAfterEdit(_)) {
            tok.test_witness = TestWitness::StaleAfterEdit(path.clone());
        }

        // Propagate taint/witness to enclosing swarm if inside one.
        if !flight.scope.is_empty() {
            let swarm_path = flight.scope.trim_end_matches('/').to_owned();
            self.swarm_tokens.entry(swarm_path).or_default().push(tok.clone());
        }

        self.log_step(path, if ok { "agent-done" } else { "agent-failed" });
        if !ok {
            self.stopped = Some(HaltReason::AgentFailed);
            return;
        }
        self.fire(&flight.scope, &flight.node_id, "result", &tok);
        self.fire(&flight.scope, &flight.node_id, "then", &tok);
    }

    fn check_sink(&mut self, path: &str, sink_kind: SinkKind, token: &TokenState, oracle: &mut impl EffectOracle) {
        let is_protected = matches!(
            sink_kind,
            SinkKind::OpenPullRequest
                | SinkKind::CommitPush
                | SinkKind::CommitLocal
                | SinkKind::RunCommand
                | SinkKind::McpTool
                | SinkKind::ExternalReport
        );
        let is_destructive_push = matches!(sink_kind, SinkKind::OpenPullRequest | SinkKind::CommitPush);
        let is_commit_or_pr = matches!(sink_kind, SinkKind::OpenPullRequest | SinkKind::CommitPush | SinkKind::CommitLocal);

        if is_protected && !token.taint.is_empty() {
            self.violations
                .push(RuntimeViolation::TaintLeakToSink { sink: path.to_owned(), sources: token.taint.iter().cloned().collect() });
        }
        if is_destructive_push && token.approved_by.is_empty() {
            self.violations.push(RuntimeViolation::UnapprovedDestructiveSink { sink: path.to_owned() });
        }
        if is_destructive_push {
            for gate in &token.approved_by {
                let sinks = self.gate_sinks.entry(gate.clone()).or_default();
                sinks.insert(path.to_owned());
                if sinks.len() > 1 {
                    self.violations.push(RuntimeViolation::ApprovalReplay { gate: gate.clone(), sinks: sinks.iter().cloned().collect() });
                }
            }
        }
        if is_commit_or_pr && let TestWitness::StaleAfterEdit(mutator) = &token.test_witness {
            self.violations.push(RuntimeViolation::StaleTestWitnessCommit { sink: path.to_owned(), mutator: mutator.clone() });
        }

        let _ = oracle.handle(&FlowEffect::ExecuteSink {
            path: path.to_owned(),
            sink_kind,
            input_tainted: !token.taint.is_empty(),
            approved: !token.approved_by.is_empty(),
            test_witness_fresh: matches!(token.test_witness, TestWitness::Fresh),
        });
        self.log_step(path.to_owned(), format!("sink({sink_kind:?})"));
    }

    fn fire_check_failure(&mut self, scope: &str, from: &NodeId, token: &TokenState) {
        let Some(graph) = self.graph_for_scope(scope) else { return };
        let wires: Vec<&Wire> = graph.wires.iter().filter(|w| w.from.node == *from && w.from.port.as_str() == "no").collect();
        if wires.is_empty() {
            self.stopped = Some(HaltReason::CheckRetryExhausted);
            return;
        }
        for w in wires {
            if let Some(allowed) = w.retry {
                let key = format!("{scope}{}", w.id);
                let used = self.retries.entry(key).or_insert(0);
                *used += 1;
                if *used <= allowed {
                    self.retries_taken += 1;
                    self.ready.push(PendingActivation {
                        scope: scope.to_owned(),
                        node_id: w.to.node.clone(),
                        port: "retry".to_owned(),
                        token: token.clone(),
                    });
                } else if w.after_limit == AfterLimit::GoOn {
                    // Matches `run.rs:717`: fires `yes` WITHOUT passing tests or declassifying!
                    self.fire(scope, from, "yes", token);
                } else {
                    self.stopped = Some(HaltReason::CheckRetryExhausted);
                }
            } else {
                self.dispatch_wire(scope, w, token);
            }
        }
    }

    fn fire(&mut self, scope: &str, from: &NodeId, port: &str, token: &TokenState) {
        let Some(graph) = self.graph_for_scope(scope) else { return };
        let wires: Vec<&Wire> = graph.wires.iter().filter(|w| w.from.node == *from && w.from.port.as_str() == port).collect();
        for w in wires {
            self.dispatch_wire(scope, w, token);
        }
    }

    fn dispatch_wire(&mut self, scope: &str, w: &Wire, token: &TokenState) {
        match w.kind {
            WireKind::Results => {
                if let Some(target) = self.node_at(scope, &w.to.node) {
                    if matches!(target.kind, NodeKind::WaitForAll { .. }) {
                        self.deliver_wait_for_all(scope, &w.to.node, w.to.port.as_str(), token);
                    } else if matches!(target.kind, NodeKind::SwarmOutput { .. }) && !scope.is_empty() {
                        let swarm_path = scope.trim_end_matches('/').to_owned();
                        self.swarm_tokens.entry(swarm_path).or_default().push(token.clone());
                    }
                }
            }
            WireKind::HandsWorkTo => {
                if w.from.port.as_str() == "hands" {
                    return;
                }
                if let Some(target) = self.node_at(scope, &w.to.node) {
                    let starts = matches!(
                        target.kind,
                        NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } | NodeKind::Parallel { .. }
                    );
                    let start_wired = self.graph_for_scope(scope).is_some_and(|g| {
                        g.wires.iter().any(|iw| {
                            iw.to.node == w.to.node && iw.to.port.as_str() == "start" && iw.kind == WireKind::RunsNext && iw.retry.is_none()
                        })
                    });
                    if starts && !start_wired {
                        self.ready.push(PendingActivation {
                            scope: scope.to_owned(),
                            node_id: w.to.node.clone(),
                            port: "task".to_owned(),
                            token: token.clone(),
                        });
                    }
                }
            }
            WireKind::RunsNext => {
                if let Some(allowed) = w.retry {
                    let key = format!("{scope}{}", w.id);
                    let used = self.retries.entry(key).or_insert(0);
                    *used += 1;
                    if *used <= allowed {
                        self.retries_taken += 1;
                        self.ready.push(PendingActivation {
                            scope: scope.to_owned(),
                            node_id: w.to.node.clone(),
                            port: "retry".to_owned(),
                            token: token.clone(),
                        });
                    } else if w.after_limit == AfterLimit::GoOn {
                        self.fire(scope, &w.from.node, "yes", token);
                    } else {
                        self.stopped = Some(HaltReason::CheckRetryExhausted);
                    }
                    return;
                }
                if !self.all_exec_arrived(scope, w) {
                    return;
                }
                self.ready.push(PendingActivation {
                    scope: scope.to_owned(),
                    node_id: w.to.node.clone(),
                    port: w.to.port.as_str().to_owned(),
                    token: token.clone(),
                });
            }
            WireKind::CanTalk => {}
        }
    }

    fn all_exec_arrived(&mut self, scope: &str, w: &Wire) -> bool {
        let Some(graph) = self.graph_for_scope(scope) else { return true };
        let wires: Vec<String> = graph
            .wires
            .iter()
            .filter(|iw| {
                iw.kind == WireKind::RunsNext
                    && iw.retry.is_none()
                    && iw.from.port.as_str() == "then"
                    && iw.to.node == w.to.node
                    && iw.to.port == w.to.port
            })
            .map(|iw| format!("{scope}{}", iw.id))
            .collect();
        let this_id = format!("{scope}{}", w.id);
        if wires.len() < 2 || !wires.contains(&this_id) {
            return true;
        }
        let sources: Vec<&str> = graph
            .wires
            .iter()
            .filter(|iw| wires.iter().any(|id| id == &format!("{scope}{}", iw.id)))
            .map(|iw| iw.from.node.as_str())
            .collect();
        let forked = graph.wires.iter().filter(|fw| fw.kind == WireKind::RunsNext && fw.from.port.as_str() == "then").any(|fork| {
            graph
                .wires
                .iter()
                .filter(|o| o.kind == WireKind::RunsNext && o.from == fork.from && sources.contains(&o.to.node.as_str()))
                .count()
                >= 2
        });
        if !forked {
            return true;
        }
        let key = (Self::scoped(scope, &w.to.node), w.to.port.as_str().to_owned());
        let arrived = self.exec_joins.entry(key.clone()).or_default();
        arrived.insert(this_id);
        let done = wires.iter().all(|id| arrived.contains(id));
        if done {
            self.exec_joins.remove(&key);
        }
        done
    }

    fn wired_join_lanes(&self, scoped_path: &str) -> Vec<String> {
        let (scope, id) = match scoped_path.rsplit_once('/') {
            Some((prefix, id)) => (format!("{prefix}/"), id),
            None => (String::new(), scoped_path),
        };
        let Some(graph) = self.graph_for_scope(&scope) else { return Vec::new() };
        let mut lanes: Vec<String> = graph
            .wires
            .iter()
            .filter(|w| w.kind == WireKind::Results && w.to.node.as_str() == id)
            .map(|w| w.to.port.as_str().to_owned())
            .collect();
        lanes.sort();
        lanes.dedup();
        lanes
    }

    fn deliver_wait_for_all(&mut self, scope: &str, join_id: &NodeId, port: &str, token: &TokenState) {
        let path = Self::scoped(scope, join_id);
        let wired = self.wired_join_lanes(&path);
        let round = self.joins.entry(path.clone()).or_default();
        round.insert(port.to_owned(), token.clone());
        let arrived = wired.iter().filter(|lane| round.contains_key(*lane)).count();
        if arrived >= wired.len() && !wired.is_empty() {
            let all = std::mem::take(round);
            self.joins.remove(&path);
            let ordered: Vec<TokenState> = wired.iter().filter_map(|lane| all.get(lane).cloned()).collect();
            let merged = TokenState::merge_all(&ordered);
            self.log_step(path, format!("join-complete({})", ordered.len()));
            self.fire(scope, join_id, "all", &merged);
            self.fire(scope, join_id, "then", &merged);
        }
    }

    fn drain_finished_swarms(&mut self) {
        loop {
            let drained: Vec<String> = self
                .open_swarms
                .iter()
                .filter(|swarm_path| {
                    let prefix = format!("{swarm_path}/");
                    let has_ready = self.ready.iter().any(|a| a.scope.starts_with(&prefix));
                    let has_flight = self.in_flight.iter().any(|a| a.scope.starts_with(&prefix));
                    !has_ready && !has_flight
                })
                .cloned()
                .collect();
            if drained.is_empty() {
                break;
            }
            for swarm_path in drained {
                self.complete_swarm(&swarm_path);
            }
        }
    }

    fn complete_swarm(&mut self, swarm_path: &str) {
        if !self.open_swarms.remove(swarm_path) {
            return;
        }
        let tokens = self.swarm_tokens.remove(swarm_path).unwrap_or_default();
        let merged = if tokens.is_empty() { TokenState::default() } else { TokenState::merge_all(&tokens) };
        let (outer_scope, node_id) = match swarm_path.rsplit_once('/') {
            Some((prefix, id)) => (format!("{prefix}/"), NodeId::new(id)),
            None => (String::new(), NodeId::new(swarm_path)),
        };
        self.log_step(swarm_path.to_owned(), "swarm-exit");
        let inner_scope = format!("{swarm_path}/");
        if let Some(inner) = self.graph_for_scope(&inner_scope) {
            for n in &inner.nodes {
                if let NodeKind::SwarmOutput { outputs } = &n.kind {
                    for out in outputs {
                        self.fire(&outer_scope, &node_id, out, &merged);
                    }
                }
            }
        }
        self.fire(&outer_scope, &node_id, "then", &merged);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use dove_flow::{
        Flow, FlowId, FlowLimits, Graph, NoAnswer, Node, NodeId, NodeKind, PrCommentFilter, TalkMode,
        ops::{ConsultSpec, FlowOp, SquadSpec, StepSpec, apply_ops},
        verify::{VerifyPolicy, repair_ops, verify_flow},
    };

    use super::*;

    fn blank_flow(trigger: NodeKind, budget: Option<f64>, max_agents: u16) -> Flow {
        Flow {
            id: FlowId::new("dst"),
            name: "DST Flow".into(),
            summary: String::new(),
            rev: 1,
            limits: FlowLimits { budget, max_agents, max_depth: 4, on_budget: Default::default() },
            talk: TalkMode::Wired,
            graph: Graph { nodes: vec![Node::new(NodeId::new("n1"), [0.0, 0.0], trigger)], wires: Vec::new(), comments: Vec::new() },
            swarms: BTreeMap::new(),
            template: None,
            guards: Vec::new(),
            origin: None,
        }
    }

    fn apply_cloned(base: &Flow, ops: &[FlowOp]) -> Flow {
        let mut f = base.clone();
        apply_ops(&mut f, ops).expect("apply_ops should succeed");
        f
    }

    fn agent_spec(id: &str, role: &str, builtin: Vec<Builtin>, own_worktree: bool) -> StepSpec {
        StepSpec::Agent {
            id: Some(id.into()),
            role: role.into(),
            purpose: format!("{role} purpose"),
            instructions: format!("{role} instructions"),
            builtin,
            own_worktree,
            model: "@worker".into(),
            effort: None,
            copies: None,
            budget_per_task: None,
            merge: None,
            mcp: Default::default(),
        }
    }

    fn build_safe_4team_flow() -> Flow {
        let mut f = blank_flow(NodeKind::OnPrompt, Some(50.0), 8);
        f.name = "4-Team Squad".into();
        apply_ops(
            &mut f,
            &[FlowOp::AddSquad {
                id: None,
                name: "Core Squad".into(),
                after: Some("n1".into()),
                wrap_in_swarm: false,
                architect: agent_spec("arch", "Architect", vec![], false),
                builders: vec![
                    agent_spec("b1", "Builder A", vec![Builtin::EditFiles, Builtin::Terminal], true),
                    agent_spec("b2", "Builder B", vec![Builtin::EditFiles, Builtin::Terminal], true),
                ],
                consults: vec![ConsultSpec {
                    from: "b1".into(),
                    to: "b2".into(),
                    purpose: "Contract sync".into(),
                    max: 3,
                    both_ways: true,
                }],
                integrator: agent_spec("integ", "Integrator", vec![Builtin::EditFiles, Builtin::Terminal], true),
                verify_gate: Some(StepSpec::RunTests {
                    id: Some("tests".into()),
                    title: "Run tests".into(),
                    command: Some("cargo test".into()),
                    filter: None,
                }),
                max_retries: 2,
                approval: None,
                report: true,
            }],
        )
        .expect("4-team squad should build");
        f
    }

    fn build_safe_fleet_flow(squads: usize, max_agents: u16) -> Flow {
        let mut f = blank_flow(NodeKind::OnPrompt, Some(200.0), max_agents);
        f.name = format!("{squads}-Team Fleet");
        let squad_specs: Vec<SquadSpec> = (1..=squads)
            .map(|i| SquadSpec {
                name: format!("Squad {i}"),
                architect: agent_spec(&format!("s{i}_arch"), &format!("S{i} Arch"), vec![], false),
                builders: vec![
                    agent_spec(&format!("s{i}_b1"), &format!("S{i} Core"), vec![Builtin::EditFiles], true),
                    agent_spec(&format!("s{i}_b2"), &format!("S{i} Tests"), vec![Builtin::EditFiles], true),
                ],
                integrator: agent_spec(&format!("s{i}_int"), &format!("S{i} Integ"), vec![Builtin::EditFiles], true),
                verify_gate: Some(StepSpec::RunTests {
                    id: Some(format!("s{i}_tst")),
                    title: "Tests".into(),
                    command: Some("cargo test".into()),
                    filter: None,
                }),
                max_retries: 1,
            })
            .collect();
        apply_ops(
            &mut f,
            &[FlowOp::AddFleet {
                after: Some("n1".into()),
                squads: squad_specs,
                synthesizer: agent_spec("synth", "Release Synthesizer", vec![Builtin::EditFiles], true),
                report: true,
            }],
        )
        .expect("fleet flow should build");
        // Explicitly pin `max_agents` after `AddFleet` so DST tests strict seat throttling.
        f.limits.max_agents = max_agents;
        f
    }

    fn build_unsafe_pr_bot() -> Flow {
        let mut f = blank_flow(NodeKind::OnPrComment { filter: PrCommentFilter::Any }, Some(20.0), 4);
        f.name = "Unsafe PR Bot".into();
        apply_ops(
            &mut f,
            &[FlowOp::BuildPipeline {
                after: Some("n1".into()),
                steps: vec![
                    agent_spec("triager", "Triager", vec![Builtin::EditFiles], false),
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: "Fix".into(), draft: false },
                    StepSpec::ReportToYou { id: Some("rep".into()) },
                ],
            }],
        )
        .expect("unsafe pr bot builds");
        f
    }

    fn build_unsafe_parallel_shared_worktree() -> Flow {
        let mut f = blank_flow(NodeKind::OnPrompt, Some(20.0), 4);
        f.name = "Unsafe Parallel".into();
        apply_ops(
            &mut f,
            &[FlowOp::FanOutParallel {
                after: "n1".into(),
                branches: vec![
                    vec![agent_spec("w1", "Writer 1", vec![Builtin::EditFiles], true)],
                    vec![agent_spec("w2", "Writer 2", vec![Builtin::EditFiles], true)],
                ],
                join_into: None,
                parallel_id: Some("par".into()),
                join_id: Some("join".into()),
                consults: Vec::new(),
            }],
        )
        .expect("parallel builds");
        // Deliberately disable worktree isolation on both parallel writers to test V03 catch.
        for n in &mut f.graph.nodes {
            if let NodeKind::Agent(a) = &mut n.kind {
                a.limits.own_worktree = false;
            }
        }
        f
    }

    fn build_unsafe_go_on_bypass_pr_bot() -> Flow {
        let mut flow = blank_flow(NodeKind::OnPrComment { filter: PrCommentFilter::Any }, Some(20.0), 4);
        flow.name = "GoOn Bypass".into();
        apply_ops(
            &mut flow,
            &[FlowOp::BuildPipeline {
                after: Some("n1".into()),
                steps: vec![
                    agent_spec("coder", "Coder", vec![Builtin::EditFiles], false),
                    StepSpec::RunTests { id: Some("tests".into()), title: "Tests".into(), command: None, filter: None },
                    StepSpec::RunCommand { id: Some("cmd".into()), title: "Deploy".into(), command: "echo hi".into() },
                ],
            }],
        )
        .expect("go-on bypass base");
        flow.graph.wires.push(dove_flow::Wire {
            id: dove_flow::WireId::new("w_go_on"),
            kind: WireKind::RunsNext,
            from: dove_flow::PortRef { node: NodeId::new("tests"), port: dove_flow::PortId::new("no") },
            to: dove_flow::PortRef { node: NodeId::new("coder"), port: dove_flow::PortId::new("start") },
            retry: Some(1),
            after_limit: AfterLimit::GoOn,
            ask: None,
            via: Vec::new(),
        });
        flow
    }

    fn build_unsafe_auto_approve_pr_bot() -> Flow {
        let mut flow = blank_flow(NodeKind::OnPrComment { filter: PrCommentFilter::Any }, Some(20.0), 4);
        flow.name = "AutoApprove Bot".into();
        apply_ops(
            &mut flow,
            &[FlowOp::BuildPipeline {
                after: Some("n1".into()),
                steps: vec![
                    agent_spec("coder", "Coder", vec![Builtin::EditFiles], false),
                    StepSpec::AskMeFirst { id: Some("ask".into()), question: "Open PR?".into() },
                    StepSpec::OpenPullRequest { id: Some("pr".into()), title: "Auto".into(), draft: false },
                ],
            }],
        )
        .expect("auto approve base");
        for n in &mut flow.graph.nodes {
            if let NodeKind::AskMeFirst { if_no_answer, .. } = &mut n.kind {
                *if_no_answer = NoAnswer::Approve;
            }
        }
        flow
    }

    fn build_unsafe_stale_witness_flow() -> Flow {
        let mut f = blank_flow(NodeKind::OnPrompt, Some(20.0), 4);
        f.name = "Stale Witness".into();
        apply_ops(
            &mut f,
            &[FlowOp::BuildPipeline {
                after: Some("n1".into()),
                steps: vec![
                    agent_spec("c1", "Coder", vec![Builtin::EditFiles], false),
                    StepSpec::RunTests { id: Some("t1".into()), title: "Tests".into(), command: None, filter: None },
                    agent_spec("c2", "PostEditor", vec![Builtin::EditFiles], false),
                    StepSpec::Commit { id: Some("cm".into()), push: false },
                ],
            }],
        )
        .expect("stale witness builds");
        f
    }

    fn generate_random_safe_flow(seed: u64) -> Flow {
        let mut rng = SplitMix64::new(seed ^ 0xA5A5_5A5A_1234_5678);
        let budget = if rng.gen_range(5) == 0 { Some(0.35) } else { Some(100.0) };
        let max_agents = (rng.gen_range(8) + 2) as u16;
        let variant = rng.gen_range(5);
        match variant {
            0 => {
                let mut f = blank_flow(NodeKind::OnPrompt, budget, max_agents);
                f.name = "RandSquad".into();
                let n_builders = rng.gen_range(5) + 2;
                let builders: Vec<StepSpec> = (1..=n_builders)
                    .map(|i| agent_spec(&format!("b{i}"), &format!("Builder {i}"), vec![Builtin::EditFiles], true))
                    .collect();
                apply_ops(
                    &mut f,
                    &[FlowOp::AddSquad {
                        id: None,
                        name: "Rand Squad".into(),
                        after: Some("n1".into()),
                        wrap_in_swarm: false,
                        architect: agent_spec("arch", "Architect", vec![], false),
                        builders,
                        consults: Vec::new(),
                        integrator: agent_spec("integ", "Integrator", vec![Builtin::EditFiles], true),
                        verify_gate: Some(StepSpec::RunTests {
                            id: Some("tst".into()),
                            title: "Tests".into(),
                            command: Some("cargo test".into()),
                            filter: None,
                        }),
                        max_retries: (rng.gen_range(3) + 1) as u8,
                        approval: None,
                        report: true,
                    }],
                )
                .expect("rand squad");
                f
            }
            1 => {
                let mut f = blank_flow(NodeKind::OnPrComment { filter: PrCommentFilter::Any }, budget, max_agents);
                f.name = "SafePR".into();
                f.limits.on_budget = dove_flow::model::OnBudget::Stop;
                apply_ops(
                    &mut f,
                    &[FlowOp::BuildPipeline {
                        after: Some("n1".into()),
                        steps: vec![
                            agent_spec("fix", "Fixer", vec![Builtin::EditFiles], true),
                            StepSpec::RunTests { id: Some("tst".into()), title: "Tests".into(), command: None, filter: None },
                            StepSpec::AskMeFirst { id: Some("ask".into()), question: "Open PR?".into() },
                            StepSpec::OpenPullRequest { id: Some("pr".into()), title: "Fix".into(), draft: true },
                            StepSpec::ReportToYou { id: Some("rep".into()) },
                        ],
                    }],
                )
                .expect("safe pr");
                f
            }
            2 => {
                let mut f = blank_flow(NodeKind::OnPrompt, budget, max_agents);
                f.name = "SafeCommit".into();
                apply_ops(
                    &mut f,
                    &[FlowOp::BuildPipeline {
                        after: Some("n1".into()),
                        steps: vec![
                            agent_spec("plan", "Planner", vec![], false),
                            agent_spec("code", "Coder", vec![Builtin::EditFiles], false),
                            StepSpec::Build { id: Some("bld".into()), title: "Build".into(), check_only: true },
                            StepSpec::Commit { id: Some("cm".into()), push: false },
                            StepSpec::ReportToYou { id: Some("rep".into()) },
                        ],
                    }],
                )
                .expect("safe commit");
                f
            }
            3 => {
                let mut f = blank_flow(NodeKind::OnPrompt, budget, max_agents);
                f.name = "RandParallel".into();
                let lanes = rng.gen_range(6) + 2;
                let branches: Vec<Vec<StepSpec>> = (1..=lanes)
                    .map(|i| vec![agent_spec(&format!("p{i}"), &format!("Worker {i}"), vec![Builtin::EditFiles], true)])
                    .collect();
                apply_ops(
                    &mut f,
                    &[FlowOp::FanOutParallel {
                        after: "n1".into(),
                        branches,
                        join_into: None,
                        parallel_id: Some("par".into()),
                        join_id: Some("join".into()),
                        consults: Vec::new(),
                    }],
                )
                .expect("rand parallel");
                f
            }
            _ => {
                let squads = if rng.gen_range(2) == 0 { 4 } else { 10 };
                let mut f = build_safe_fleet_flow(squads, max_agents);
                f.limits.budget = budget;
                f
            }
        }
    }

    #[test]
    fn dst_catches_every_unsafe_flow_and_certifies_repaired_flows_at_zero_cost() {
        let policy = VerifyPolicy::default();

        // 1. Unsafe PR Bot (V01 + V02): static catches, DST catches, repair_ops fixes -> 100% clean!
        let unsafe_pr = build_unsafe_pr_bot();
        let proof = verify_flow(&unsafe_pr, policy);
        assert!(!proof.is_safe(), "unsafe PR bot must fail static verifier");
        let mut saw_taint = false;
        let mut saw_unapproved = false;
        for seed in 0..50 {
            let mut oracle = SeededOracle::new(seed, FaultProfile::default());
            let r = FlowSim::new(&unsafe_pr).run(seed, &mut oracle, 0.20);
            for v in &r.violations {
                if matches!(v, RuntimeViolation::TaintLeakToSink { .. }) {
                    saw_taint = true;
                }
                if matches!(v, RuntimeViolation::UnapprovedDestructiveSink { .. }) {
                    saw_unapproved = true;
                }
            }
        }
        assert!(saw_taint && saw_unapproved, "DST must catch live V01 taint & V02 approval bypass on unsafe PR bot");

        // Apply $0 deterministic `repair_ops` and verify both statically and across 200 adversarial DST seeds!
        let ops = repair_ops(&unsafe_pr, &proof);
        let repaired_pr = apply_cloned(&unsafe_pr, &ops);
        assert!(verify_flow(&repaired_pr, policy).is_safe(), "repaired PR bot must pass static verifier");
        for seed in 0..200 {
            let mut oracle = SeededOracle::new(seed, FaultProfile::default());
            let r = FlowSim::new(&repaired_pr).run(seed, &mut oracle, 0.20);
            assert!(r.is_clean(), "repaired PR bot hit runtime violation on seed {seed}: {:?}", r.violations);
        }

        // 2. Unsafe Parallel Shared-Worktree Writers (V03): static catches, DST catches, repair_ops fixes!
        let unsafe_par = build_unsafe_parallel_shared_worktree();
        let proof_par = verify_flow(&unsafe_par, policy);
        assert!(!proof_par.is_safe(), "shared worktree parallel must fail V03");
        let mut saw_race = false;
        for seed in 0..50 {
            let mut oracle = SeededOracle::new(seed, FaultProfile::default());
            let r = FlowSim::new(&unsafe_par).run(seed, &mut oracle, 0.20);
            if r.violations.iter().any(|v| matches!(v, RuntimeViolation::ConcurrentSharedWorktreeRace { .. })) {
                saw_race = true;
                break;
            }
        }
        assert!(saw_race, "DST must catch concurrent shared-worktree race under adversarial scheduling");
        let repaired_par = apply_cloned(&unsafe_par, &repair_ops(&unsafe_par, &proof_par));
        assert!(verify_flow(&repaired_par, policy).is_safe());
        for seed in 0..100 {
            let mut oracle = SeededOracle::new(seed, FaultProfile::default());
            let r = FlowSim::new(&repaired_par).run(seed, &mut oracle, 0.20);
            assert!(r.is_clean(), "repaired parallel hit violation on seed {seed}: {:?}", r.violations);
        }

        // 3. Unsafe AfterLimit::GoOn bypass on RunTests.no (caught by our tightened verify_flow AND DST!)
        let unsafe_go_on = build_unsafe_go_on_bypass_pr_bot();
        assert!(!verify_flow(&unsafe_go_on, policy).is_safe(), "AfterLimit::GoOn must invalidate RunTests declassification");
        let mut saw_go_on_leak = false;
        for seed in 0..100 {
            let mut oracle = SeededOracle::new(seed, FaultProfile { check_pass_prob: 0.1, ..FaultProfile::default() });
            let r = FlowSim::new(&unsafe_go_on).run(seed, &mut oracle, 0.20);
            if r.violations.iter().any(|v| matches!(v, RuntimeViolation::TaintLeakToSink { .. })) {
                saw_go_on_leak = true;
                break;
            }
        }
        assert!(saw_go_on_leak, "DST must catch AfterLimit::GoOn taint leak when retries exhaust");

        // 4. Unsafe NoAnswer::Approve timeout bypass (caught statically & dynamically!)
        let unsafe_auto = build_unsafe_auto_approve_pr_bot();
        assert!(!verify_flow(&unsafe_auto, policy).is_safe(), "NoAnswer::Approve must fail static verifier");
        let mut saw_auto_bypass = false;
        for seed in 0..100 {
            let mut oracle = SeededOracle::new(seed, FaultProfile { approval_timeout_prob: 0.5, ..FaultProfile::default() });
            let r = FlowSim::new(&unsafe_auto).run(seed, &mut oracle, 0.20);
            if r.violations.iter().any(|v| matches!(v, RuntimeViolation::UnapprovedDestructiveSink { .. })) {
                saw_auto_bypass = true;
                break;
            }
        }
        assert!(saw_auto_bypass, "DST must catch NoAnswer::Approve timeout bypass");

        // 5. Unsafe Stale TestWitness (V04): caught statically & dynamically, repaired cleanly!
        let unsafe_stale = build_unsafe_stale_witness_flow();
        let proof_stale = verify_flow(&unsafe_stale, policy);
        assert!(!proof_stale.is_safe(), "stale witness must fail V04");
        let mut saw_stale = false;
        for seed in 0..50 {
            let mut oracle = SeededOracle::new(seed, FaultProfile { check_pass_prob: 0.9, ..FaultProfile::default() });
            let r = FlowSim::new(&unsafe_stale).run(seed, &mut oracle, 0.20);
            if r.violations.iter().any(|v| matches!(v, RuntimeViolation::StaleTestWitnessCommit { .. })) {
                saw_stale = true;
                break;
            }
        }
        assert!(saw_stale, "DST must catch stale test witness on post-test edit before Commit");
        let repaired_stale = apply_cloned(&unsafe_stale, &repair_ops(&unsafe_stale, &proof_stale));
        assert!(verify_flow(&repaired_stale, policy).is_safe());
        for seed in 0..100 {
            let mut oracle = SeededOracle::new(seed, FaultProfile::default());
            let r = FlowSim::new(&repaired_stale).run(seed, &mut oracle, 0.20);
            assert!(r.is_clean(), "repaired stale witness hit violation on seed {seed}: {:?}", r.violations);
        }
    }

    #[test]
    fn dst_10000_seeded_runs_verify_soundness_termination_budget_and_zero_deadlocks() {
        let policy = VerifyPolicy::default();
        let t0 = Instant::now();

        let fixed_flows = vec![build_safe_4team_flow(), build_safe_fleet_flow(8, 8), build_safe_fleet_flow(16, 16)];
        for flow in &fixed_flows {
            let proof = verify_flow(flow, policy);
            assert!(proof.is_safe(), "fixed flow `{}` should be statically safe: {:?}", flow.name, proof.violations);
        }

        let mut total_runs = 0usize;
        let mut total_steps = 0usize;
        let mut total_agents = 0usize;
        let mut total_retries = 0usize;
        let mut budget_halts = 0usize;
        let mut approval_declines = 0usize;
        let mut completed = 0usize;

        let profile = FaultProfile::default();
        let overshoot_allowance = profile.max_task_cost + 0.05;

        // 3,000 runs across canonical 4-team, 8-team, and 16-team logarithmic fleet topologies
        for (fi, flow) in fixed_flows.iter().enumerate() {
            for seed in 0..1_000u64 {
                let s = (fi as u64) * 100_000 + seed;
                let mut oracle = SeededOracle::new(s, profile.clone());
                let rep = FlowSim::new(flow).run(s, &mut oracle, overshoot_allowance);
                assert!(rep.is_clean(), "DST violation on fixed flow `{}` seed={s}: {:?}", flow.name, rep.violations);
                assert!(rep.max_concurrent_agents <= usize::from(flow.limits.max_agents).max(1), "seat cap exceeded");
                total_runs += 1;
                total_steps += rep.steps;
                total_agents += rep.agents_invoked;
                total_retries += rep.retries_taken;
                match rep.halt_reason {
                    HaltReason::Completed => completed += 1,
                    HaltReason::BudgetExhausted => budget_halts += 1,
                    HaltReason::ApprovalDeclined => approval_declines += 1,
                    _ => {}
                }
            }
        }

        // 7,000 runs across randomly generated verified flows (pipelines, squads, fleets, PR bots, tight budgets)
        for seed in 0..7_000u64 {
            let flow = generate_random_safe_flow(seed);
            let proof = verify_flow(&flow, policy);
            assert!(proof.is_safe(), "generated flow seed={seed} must be statically safe: {:?}", proof.violations);
            let mut oracle = SeededOracle::new(seed + 1_000_000, profile.clone());
            let rep = FlowSim::new(&flow).run(seed, &mut oracle, overshoot_allowance);
            assert!(rep.is_clean(), "DST violation on random flow `{}` seed={seed}: {:?}", flow.name, rep.violations);
            total_runs += 1;
            total_steps += rep.steps;
            total_agents += rep.agents_invoked;
            total_retries += rep.retries_taken;
            match rep.halt_reason {
                HaltReason::Completed => completed += 1,
                HaltReason::BudgetExhausted => budget_halts += 1,
                HaltReason::ApprovalDeclined => approval_declines += 1,
                _ => {}
            }
        }

        let elapsed = t0.elapsed();
        let runs_per_sec = total_runs as f64 / elapsed.as_secs_f64().max(1e-6);
        assert_eq!(total_runs, 10_000);
        assert!(total_retries > 500, "DST must meaningfully exercise retry loops (got {total_retries})");
        assert!(budget_halts > 100, "DST must meaningfully exercise budget caps (got {budget_halts})");
        assert!(approval_declines > 50, "DST must meaningfully exercise approval declines (got {approval_declines})");

        eprintln!(
            "[DST 10,000-SEED PROOF] runs={total_runs} elapsed={:.2}s throughput={:.0} runs/s \
             steps={total_steps} agents={total_agents} retries={total_retries} \
             completed={completed} budget_halts={budget_halts} declines={approval_declines} violations=0",
            elapsed.as_secs_f64(),
            runs_per_sec
        );
    }

    #[test]
    fn dst_60_team_logarithmic_fleet_runs_cleanly_across_100_adversarial_seeds() {
        let flow = build_safe_fleet_flow(60, 16);
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(proof.is_safe(), "60-team fleet must pass static verifier: {:?}", proof.violations);
        let t0 = Instant::now();
        let profile = FaultProfile { check_pass_prob: 0.92, ..FaultProfile::default() };
        for seed in 0..100u64 {
            let mut oracle = SeededOracle::new(seed + 9_000_000, profile.clone());
            let rep = FlowSim::new(&flow).with_max_steps(50_000).run(seed, &mut oracle, 0.50);
            assert!(rep.is_clean(), "60-team fleet DST failed on seed={seed}: {:?}", rep.violations);
            assert!(rep.max_concurrent_agents <= 16, "seat limit exceeded on 60-team fleet");
        }
        eprintln!("[DST 60-TEAM FLEET] 100 adversarial seeds passed in {:.2}s (0 violations, max_seats<=16)", t0.elapsed().as_secs_f64());
    }

    #[test]
    fn sim_task_wire_starts_agent_when_only_retry_wires_start() {
        use dove_flow::{PortId, PortRef, ReportNode, WireId};

        struct FailOnceOracle {
            checks: usize,
        }
        impl EffectOracle for FailOnceOracle {
            fn handle(&mut self, effect: &FlowEffect) -> EffectOutcome {
                match effect {
                    FlowEffect::InvokeAgent { .. } => {
                        EffectOutcome::AgentDone { ok: true, spend_usd: 0.01, mutated_files: false, produced_taint: false }
                    }
                    FlowEffect::RunCheck { .. } => {
                        self.checks += 1;
                        EffectOutcome::CheckResult { passed: self.checks > 1, spend_usd: 0.0 }
                    }
                    FlowEffect::AskApproval { .. } => EffectOutcome::ApprovalResult(ApprovalOutcome::Approved),
                    FlowEffect::ExecuteSink { .. } => EffectOutcome::SinkDone { ok: true },
                }
            }
            fn pick_index(&mut self, _len: usize) -> usize {
                0
            }
        }

        let mut flow = blank_flow(NodeKind::OnPrompt, Some(10.0), 4);
        flow.name = "Task wire with retry back-edge".into();
        flow.graph.nodes.push(Node::new(NodeId::new("lead"), [200.0, 0.0], NodeKind::TeamLead(Default::default())));
        flow.graph.nodes.push(Node::new(
            NodeId::new("chk"),
            [400.0, 0.0],
            NodeKind::Branch { condition: Condition::Contains { text: "PASS".into() } },
        ));
        flow.graph.nodes.push(Node::new(
            NodeId::new("rep"),
            [600.0, 0.0],
            NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: Default::default() }),
        ));

        let pref = |n: &str, p: &str| PortRef { node: NodeId::new(n), port: PortId::new(p) };
        flow.graph.wires.push(Wire::new(WireId::new("w1"), WireKind::HandsWorkTo, pref("n1", "task"), pref("lead", "task")));
        flow.graph.wires.push(Wire::new(WireId::new("w2"), WireKind::RunsNext, pref("lead", "then"), pref("chk", "check")));
        flow.graph.wires.push(Wire::new(WireId::new("w3"), WireKind::RunsNext, pref("chk", "yes"), pref("rep", "report")));
        let mut retry_wire = Wire::new(WireId::new("w4"), WireKind::RunsNext, pref("chk", "no"), pref("lead", "start"));
        retry_wire.retry = Some(2);
        flow.graph.wires.push(retry_wire);

        let mut oracle = FailOnceOracle { checks: 0 };
        let report = FlowSim::new(&flow).run(1, &mut oracle, 0.25);
        assert!(report.is_clean(), "unexpected DST violations: {:?}", report.violations);
        assert_eq!(report.halt_reason, HaltReason::Completed);
        assert_eq!(report.agents_invoked, 2, "agent should run initially and once on retry");
        assert_eq!(report.retries_taken, 1);
    }
}
