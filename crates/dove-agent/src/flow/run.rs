//! A run of the graph (flow-design.md §3.1, §3.3, §3.9, §3.11): tokens along
//! runs-next wires from a trigger, work handed on, results joined, swarms as
//! nested scopes, the continuation after a delegated agent (tests, retries),
//! Report to you once the run settles, and the `FlowEvent` stream. Owned by
//! the interpreter slice; the spawner (agents-on-flows slice) calls
//! [`FlowRun::admit`], [`FlowRun::charge`], [`FlowRun::wait_budget`],
//! [`FlowRun::copy_state`] and [`FlowRun::continuation`].
//!
//! Every activation of a node runs on a thread of its own, because tools and
//! agents block. A continuation runs on its copy's thread: tool and control
//! nodes inline, in the copy's directory, and a retry back-edge revives the
//! same copy. The run settles when nothing runs and no entry turn is open.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use dove_agent_model::{BudgetState, Event, FlowEvent, NodeState, Pulse, RunOutcome};
use dove_flow::{Graph, Node, NodeKind, WireKind};
use dove_llm::{AbortSignal, Json, Model};

use super::{Admission, Budget, Compiled, Gates, NodePath, RunId, RunMode, SeatHandle, control, report, tool_nodes};
use crate::{
    agent_loop::{Emit, now_ms},
    approval::ApprovalPolicy,
    runtime::Shared,
    subagent::{
        TaskResult,
        isolation::{LaneMergeOutcome, LaneMergeStatus, LaneMergeTicket, OrderedMergeGroup},
        registry::{Desk, Spawner},
    },
    tools::{EditStore, Scratch, yield_},
};

/// How often `Spend` may go out per run (≤ 4/s).
const SPEND_EVERY: Duration = Duration::from_millis(250);

/// What travels a wire: a trigger's work, an agent's result, a tool's output.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Payload {
    pub from: Option<NodePath>,
    pub text: String,
    pub data: Option<Json>,
    pub files: Vec<String>,
    /// How the node it comes from ended (a tool passed, an agent finished):
    /// what a Branch on `passed` reads.
    pub ok: Option<bool>,
    /// Canonical isolated-worktree merge outcome for this lane, if it ran isolated.
    pub merge: Option<LaneMergeOutcome>,
    /// True when this payload carries a deterministic merge conflict summary.
    pub conflict: bool,
}

impl Payload {
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }

    fn from_result(node: &NodePath, result: &TaskResult) -> Self {
        let mut files = result.files.clone();
        files.sort();
        files.dedup();
        Self {
            from: Some(node.clone()),
            text: result.output.clone(),
            data: result.structured_output.clone(),
            files,
            ok: Some(result.exit_code == 0),
            merge: None,
            conflict: false,
        }
    }

    fn with_merge(mut self, merge: Option<LaneMergeOutcome>) -> Self {
        if let Some(outcome) = merge {
            match &outcome.status {
                LaneMergeStatus::Clean { files, .. } | LaneMergeStatus::Held { files, .. } | LaneMergeStatus::Conflict { files, .. } => {
                    for file in files {
                        if !self.files.contains(file) {
                            self.files.push(file.clone());
                        }
                    }
                    self.files.sort();
                    self.files.dedup();
                }
                _ => {}
            }
            if outcome.status.is_conflict_or_blocking() {
                self.ok = Some(false);
            }
            self.merge = Some(outcome);
        }
        self
    }
}

/// How the entry agent's turn ended (its `then` / "when done").
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EntryOutcome {
    pub ok: bool,
    /// Its final answer: the report's summary in entry mode.
    pub answer: String,
}

/// What a run needs of its session.
#[derive(Clone)]
pub(crate) struct RunCx {
    pub shared: Arc<Shared>,
    /// The session's UI.
    pub emit: Emit,
    /// The session's approval desk (Ask me first, tool approvals, budget asks).
    pub desk: Option<Arc<Desk>>,
    /// MCP report destinations really post (`false`: a Test run previews them).
    pub post: bool,
    /// The session's project folder.
    pub cwd: PathBuf,
    /// The session's live approval policy (mode and grants), used by tool
    /// nodes and report delivery even when `max_depth: 0` leaves no spawner.
    pub policy: ApprovalPolicy,
    /// The session's current model, anchoring light-model requests.
    pub model: Option<Model>,
    /// The session's edit snapshots store for tool nodes.
    pub snapshots: Arc<EditStore>,
    /// The session's artifacts directory for tool nodes.
    pub artifacts_dir: PathBuf,
    /// The session's scratch directory for tool nodes.
    pub scratch: Arc<Scratch>,
    /// Tells the session's agent loop that the run moved on (the entry was
    /// reached, the run finished).
    pub wake: Arc<dyn Fn() + Send + Sync>,
    /// The chat so far, when the run started (agents with "The task's
    /// conversation" switched on read it).
    pub conversation: Arc<str>,
}

/// A delegated copy whose result its parent is about to read
/// ([`FlowRun::continuation`]).
pub(crate) struct CopyRun<'a> {
    pub node: &'a NodePath,
    /// The copy's id (registry and bus name).
    pub agent: &'a str,
    /// Where it worked: its own worktree when isolated.
    pub cwd: &'a Path,
    /// Whether this copy ran inside an isolated ephemeral worktree (`ownWorktree: true`).
    pub isolated: bool,
    pub abort: &'a AbortSignal,
    /// Started directly by the flow (`run_node`), not delegated via `task`.
    pub flow_copy: bool,
    /// Asked back over a `both_ways` "can ask" wire by a delegated child.
    pub ask_back: bool,
    /// Handle to the copy's held flow seat, yielded while waiting on a sibling.
    pub seat: Option<&'a SeatHandle>,
    /// Run the same copy again on its seat, its transcript kept, with this
    /// instruction (no continuation, merge or finish); its new result.
    pub rerun: &'a dyn Fn(&str) -> TaskResult,
}

/// Merge outcome passed from [`Spawner`] into [`DeferredActivations::finish`]
/// after `isolation.finish()` completes (or `Clean` when not isolated).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MergeGate {
    /// No isolation, or isolated changes merged cleanly (`Merged::Clean` / `Merged::Nothing`).
    Clean,
    /// Isolated worktree did not merge cleanly (`Conflict` in patch or markers mode,
    /// `Held` for review, `Failed`, or `Unmerged`). Downstream nodes must not run on
    /// stale or conflict-marked working trees.
    Blocked(String),
}

/// Where the entry agent's run stands, for the agent loop.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EntryWait {
    /// Nodes before it still run.
    Pending,
    /// Its token arrived: the inputs block for its prompt (empty: none).
    Arrived(String),
    /// The run ended without reaching it (a declined Ask me first).
    Ended,
}

/// What the run reported when it settled.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RunReport {
    pub outcome: RunOutcome,
    /// The chat's answer (conductor mode) and `{summary}`.
    pub summary: String,
    /// Every result, the change summary and the cost (`{report}`).
    pub full: String,
}

/// One run: one firing of a trigger through the graph.
pub(crate) struct FlowRun {
    pub id: RunId,
    pub compiled: Arc<Compiled>,
    pub trigger: NodePath,
    pub(super) payload: Payload,
    pub(super) cx: RunCx,
    emit: Emit,
    budget: Budget,
    gates: Gates,
    pub(super) spawner: OnceLock<Spawner>,
    pub(super) abort: AbortSignal,
    started: Instant,
    /// When it started (Unix ms), as `flow_runs` keeps it.
    started_at: i64,
    me: Weak<FlowRun>,
    items: AtomicU64,
    state: Mutex<State>,
    changed: Condvar,
    /// What the Runs tab keeps of it (`flow::record`).
    record: OnceLock<Arc<super::record::Recorder>>,
    /// Models a "run again from a step" picked for its step, this run only.
    overrides: OnceLock<HashMap<NodePath, String>>,
    /// The project as the run began (`subagent::policy::Base`), or as the
    /// run a resume takes up began: what the run changed, its report and
    /// the built-in flow's review are measured against it
    /// ([`Self::measure_from`]). `None` outside a repository.
    base: OnceLock<Option<crate::subagent::policy::Base>>,
    /// Git repository context captured as the run began: working-tree root,
    /// common git dir, starting branch, and starting `HEAD` commit.
    git_origin: OnceLock<Option<GitOrigin>>,
}

/// Repository metadata captured when a [`FlowRun`] begins, used to prevent
/// concurrent branch hijacking and cross-flow staging contamination.
#[derive(Clone, Debug)]
pub(super) struct GitOrigin {
    pub repo_root: PathBuf,
    pub common_dir: PathBuf,
    pub start_branch: Option<String>,
    pub start_head: Option<String>,
}

impl GitOrigin {
    fn take(cwd: &Path) -> Option<Self> {
        let top_raw = crate::subagent::isolation::git(cwd, &["rev-parse", "--show-toplevel"]).ok()?;
        let repo_root = crate::tools::util::canonical_key(Path::new(top_raw.trim()));
        let common_dir = crate::subagent::isolation::git(&repo_root, &["rev-parse", "--git-common-dir"])
            .ok()
            .map(|raw| {
                let p = Path::new(raw.trim());
                if p.is_absolute() { crate::tools::util::canonical_key(p) } else { crate::tools::util::canonical_key(&repo_root.join(p)) }
            })
            .unwrap_or_else(|| repo_root.clone());
        let start_branch = crate::subagent::isolation::git(&repo_root, &["symbolic-ref", "--short", "HEAD"])
            .ok()
            .map(|branch| branch.trim().to_owned())
            .filter(|branch| !branch.is_empty())
            .or_else(|| {
                crate::subagent::isolation::git(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])
                    .ok()
                    .map(|branch| branch.trim().to_owned())
                    .filter(|branch| !branch.is_empty())
            });
        let start_head = crate::subagent::isolation::git(&repo_root, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .ok()
            .map(|sha| sha.trim().to_owned())
            .filter(|sha| !sha.is_empty());
        Some(Self { repo_root, common_dir, start_branch, start_head })
    }
}

/// Tracks active overlapping flow runs per working tree so concurrent flows in
/// the same repository do not stage and commit each other's unrelated edits.
#[derive(Default)]
struct RepoScope {
    active: HashSet<RunId>,
    touched: HashMap<RunId, HashSet<String>>,
    overlapped: HashSet<RunId>,
}

static ACTIVE_REPO_RUNS: LazyLock<Mutex<HashMap<PathBuf, RepoScope>>> = LazyLock::new(Mutex::default);
static REPO_GIT_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = LazyLock::new(Mutex::default);
static FLOW_BRANCH_BASES: LazyLock<Mutex<HashMap<(PathBuf, String), String>>> = LazyLock::new(Mutex::default);

fn register_active_run(repo_root: &Path, run_id: &RunId) {
    let mut map = ACTIVE_REPO_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let scope = map.entry(repo_root.to_path_buf()).or_default();
    if scope.active.iter().any(|existing| existing != run_id) {
        scope.overlapped.insert(run_id.clone());
        let existing: Vec<RunId> = scope.active.iter().cloned().collect();
        for other in existing {
            if other != *run_id {
                scope.overlapped.insert(other);
            }
        }
    }
    scope.active.insert(run_id.clone());
    scope.touched.entry(run_id.clone()).or_default();
}

fn unregister_active_run(repo_root: &Path, run_id: &RunId) {
    let mut map = ACTIVE_REPO_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(scope) = map.get_mut(repo_root) else { return };
    scope.active.remove(run_id);
    // Keep `touched` while sibling overlapping runs are still active so a run
    // finishing early cannot have its uncommitted edits swept by another run.
    if scope.active.is_empty() {
        map.remove(repo_root);
    }
}

fn record_touched_in_repo(repo_root: &Path, run_id: &RunId, folded_paths: &[String]) {
    let mut map = ACTIVE_REPO_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(scope) = map.get_mut(repo_root) {
        let entry = scope.touched.entry(run_id.clone()).or_default();
        entry.extend(folded_paths.iter().cloned());
    }
}

fn snapshot_repo_overlap(repo_root: &Path, run_id: &RunId) -> (bool, HashSet<String>, HashSet<String>) {
    let map = ACTIVE_REPO_RUNS.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(scope) = map.get(repo_root) else {
        return (false, HashSet::new(), HashSet::new());
    };
    let overlapped = scope.overlapped.contains(run_id) || scope.active.iter().any(|id| id != run_id);
    let mine = scope.touched.get(run_id).cloned().unwrap_or_default();
    let mut others = HashSet::new();
    for (other_id, paths) in &scope.touched {
        if other_id != run_id {
            others.extend(paths.iter().cloned());
        }
    }
    (overlapped, mine, others)
}

/// Process-wide per-repository lock serializing git branch, index, commit, and
/// push mutations across concurrent flows sharing a repository.
pub(super) fn repo_git_lock(common_dir: &Path) -> Arc<Mutex<()>> {
    let key = crate::tools::util::canonical_key(common_dir);
    let mut map = REPO_GIT_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    map.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

/// Record the base commit a `flow/*` PR branch was branched from so a subsequent
/// run started while `HEAD` is still on that branch can branch cleanly from the
/// same base even when `origin/HEAD` is unset.
pub(super) fn remember_flow_branch_base(common_dir: &Path, branch: &str, base_sha: String) {
    let key = (crate::tools::util::canonical_key(common_dir), branch.to_owned());
    let mut map = FLOW_BRANCH_BASES.lock().unwrap_or_else(PoisonError::into_inner);
    map.insert(key, base_sha);
}

/// Look up the base commit previously recorded for `branch` in `common_dir`.
pub(super) fn flow_branch_base(common_dir: &Path, branch: &str) -> Option<String> {
    let key = (crate::tools::util::canonical_key(common_dir), branch.to_owned());
    let map = FLOW_BRANCH_BASES.lock().unwrap_or_else(PoisonError::into_inner);
    map.get(&key).cloned()
}

/// Normalize `path` to a `/`-separated path relative to `repo_root`, or `None`
/// if `path` lies outside `repo_root` or names `repo_root` itself.
fn rel_to_repo(repo_root: &Path, path: &Path) -> Option<String> {
    let root = crate::tools::util::canonical_key(repo_root);
    let target =
        if path.is_absolute() { crate::tools::util::canonical_key(path) } else { crate::tools::util::canonical_key(&root.join(path)) };
    let full = crate::tools::util::slash(&target);
    let base = crate::tools::util::slash(&root);
    let base = base.trim_end_matches('/');
    if full.len() > base.len()
        && full.is_char_boundary(base.len())
        && dove_os::paths::same_text_for(&root, &full[..base.len()], base)
        && let Some(rest) = full[base.len()..].strip_prefix('/')
        && !rest.is_empty()
    {
        return Some(rest.to_owned());
    }
    None
}

#[derive(Default)]
struct State {
    /// Activations running (their threads) and continuations under way.
    active: usize,
    /// Activations running inside each swarm scope (`n3/`).
    scopes: HashMap<String, usize>,
    /// Lifecycle and pending activations per swarm node path.
    swarms: HashMap<NodePath, SwarmState>,
    /// The entry agent's token arrived and its turn hasn't ended.
    entry_busy: bool,
    entry: Option<Payload>,
    entry_answer: Option<String>,
    /// A retry back-edge into the entry agent: its next instruction, for
    /// the agent loop to run as a turn of this run.
    entry_retry: Option<String>,
    /// The latest work handed to each node's `task`.
    work: HashMap<NodePath, Payload>,
    /// Everything that reached each data input, in order.
    data: HashMap<(NodePath, String), Vec<Payload>>,
    /// Wait for all: arrivals keyed strictly by canonical lane index (`0..N-1`)
    /// matching the node's declared input port order (`a`, `b`, `c`, ...).
    joins: HashMap<NodePath, JoinRound>,
    /// Loop until: the round each loop is in.
    rounds: HashMap<NodePath, u8>,
    /// Loop until: cumulative total executions per loop node across outer re-entries.
    loop_totals: HashMap<NodePath, u32>,
    /// Retries taken on back-edges outside a continuation.
    retries: HashMap<Arc<str>, u8>,
    /// Steps whose paused copy you sent back to the step before it ("Have
    /// Analyst send less"): that copy's end is dropped, not a failure.
    sent_back: HashSet<NodePath>,
    /// Nodes this run activated.
    reached: HashSet<NodePath>,
    /// Why the built-in flow's reviewer didn't start on the lead's change,
    /// as the lead's last turn ended ([`FlowRun::note_unreviewed`]).
    unreviewed: Option<String>,
    /// Files the run changed, as the lead's last turn measured them
    /// ([`FlowRun::note_changed`]).
    files_changed: Option<usize>,
    /// Agent nodes the flow itself started (not delegated by a parent).
    flow_started: HashSet<NodePath>,
    /// Times each node was asked this run.
    asked: HashMap<NodePath, u32>,
    /// A node with several parallel `RunsNext` wires into one input waits for
    /// all arms: arrival counts per wire this round, by node and input.
    exec_joins: HashMap<(NodePath, String), HashMap<Arc<str>, usize>>,
    /// Parallel `RunsNext` join inputs halted because an upstream isolated worker
    /// ended in `Merged::Conflict`, `Merged::Held`, or `Merged::Failed`.
    exec_join_blocked: HashMap<(NodePath, String), String>,
    /// Isolated lane merge outcomes arriving into each parallel `exec_join`.
    exec_join_merges: HashMap<(NodePath, String), Vec<LaneMergeOutcome>>,
    /// Copies whose continuation ran.
    continued: HashSet<String>,
    /// Copies per node: started, finished, failed; and who runs now.
    copies: HashMap<NodePath, Copies>,
    running: HashMap<Arc<str>, NodePath>,
    /// The last state per node, as sent.
    nodes: BTreeMap<NodePath, NodeState>,
    reported: bool,
    /// Steps that had nothing to do, which ended their branch.
    idle: Vec<IdleStep>,
    /// Activations that failed with nothing wired to take the failure.
    failures: Vec<String>,
    spend: HashMap<Option<NodePath>, f64>,
    /// Tokens (in, out) per node, every copy's.
    tokens: HashMap<NodePath, (u64, u64)>,
    spend_sent: Option<Instant>,
    spend_dirty: bool,
    settling: bool,
    finished: bool,
    report: Option<RunReport>,
    /// The session it is saved with, and its end once it finished.
    session: Option<String>,
    saved_end: Option<(i64, String, f64)>,
    /// Pre-merge base file snapshots and isolated worker patches captured for
    /// zero-token `p-ddmin` fault localization when a downstream `RunTests` fails.
    patch_base: BTreeMap<String, Vec<u8>>,
    worker_patches: BTreeMap<String, crate::tools::graph::patch::Patch>,
    /// Case-folded repo-relative paths explicitly written/edited/deleted/merged
    /// by this run (used to isolate staging when concurrent flows share a repo).
    touched_paths: HashSet<String>,
    /// True if this run executed a shell/external command in the shared working
    /// tree whose file mutations aren't individually enumerated by edit tools.
    untracked_mutation: bool,
    /// `flow/*` PR branch created by this run's `OpenPullRequest` node, if any.
    pr_branch: Option<String>,
}

/// Lifecycle phase of one swarm node path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SwarmPhase {
    #[default]
    Idle,
    /// A queued activation was popped and its worker thread is starting.
    Launching,
    /// An activation is currently running inside the swarm scope.
    Open,
    /// `complete_swarm` is firing outputs and `then` for the finished activation.
    Completing,
}

/// Per-swarm runtime lifecycle and serialized queue for concurrent entries.
#[derive(Default)]
struct SwarmState {
    phase: SwarmPhase,
    queued: VecDeque<Payload>,
}

/// One round of arrivals on a `WaitForAll` node, keyed by canonical lane index
/// (`0..N-1`) matching its declared input ports (`a`, `b`, `c`, ...).
#[derive(Clone, Debug, Default)]
struct JoinRound {
    slots: BTreeMap<usize, Payload>,
}

/// A step that had nothing to do ([`FlowRun::ends_idle`]).
#[derive(Clone, Debug)]
pub(super) struct IdleStep {
    pub node: NodePath,
    /// `Nothing to do: …`.
    pub said: String,
    /// The steps after it, left out for it.
    after: HashSet<String>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Copies {
    started: u32,
    done: u32,
    failed: u32,
}

/// One wire leaving a port, resolved: its scoped id, kind and far end.
#[derive(Clone, Debug)]
pub(super) struct Hop {
    pub wire: Arc<str>,
    pub kind: WireKind,
    pub to: NodePath,
    pub port: String,
    pub retry: Option<u8>,
}

/// Result of checking whether a `RunsNext` hop satisfies a parallel exec join.
#[derive(Clone, Debug, PartialEq)]
enum JoinCheck {
    NotAJoin,
    Waiting,
    Ready(Vec<LaneMergeOutcome>),
    Blocked,
}

/// A continuation under way on a copy's thread.
struct Cont<'a, 'b> {
    copy: &'a CopyRun<'b>,
    spawner: &'a Spawner,
    /// The copy was started by the flow (not by a parent agent): agents its
    /// continuation reaches run as the flow's, not as siblings.
    flow_run: bool,
    result: TaskResult,
    notes: Vec<String>,
    retries: HashMap<Arc<str>, u8>,
    /// Results delivered by this copy's continuation chain so concurrent copies
    /// of the same node don't clobber each other's sibling inputs.
    local_data: HashMap<(NodePath, String), Vec<Payload>>,
    /// Siblings it ran (a delegated copy's continuation reaching an agent).
    siblings: Vec<TaskResult>,
    /// Downstream flow actions kept until the worker's isolated worktree
    /// finishes merging into `cwd`, while `active` stays entered across the merge.
    deferred: Vec<DeferredAction>,
}

/// One downstream flow action deferred until after `isolation.finish()`.
/// Every variant holds one [`FlowRun::enter`] on [`Self::entered_path`].
enum DeferredAction {
    /// A `RunsNext` hop deferred until post-merge (evaluated for joins, gated on clean merge).
    RunsNext { from: NodePath, port: String, hop: Hop, payload: Payload, sync_tool: bool },
    /// A `WireKind::Results` hop deferred until post-merge (e.g. `WaitForAll`, isolated targets).
    DeliverResult { from: NodePath, hop: Hop, payload: Payload },
    /// A `WireKind::HandsWorkTo` hop deferred until post-merge.
    GiveWork { from: NodePath, hop: Hop, payload: Payload },
    /// A pre-entered direct activation (used for non-isolated flow_run deferral).
    Activate { from: NodePath, node: NodePath, port: String, payload: Payload },
}

impl DeferredAction {
    fn entered_path(&self) -> &NodePath {
        match self {
            Self::RunsNext { hop, .. } | Self::DeliverResult { hop, .. } | Self::GiveWork { hop, .. } => &hop.to,
            Self::Activate { node, .. } => node,
        }
    }

    fn with_merge(mut self, merge: Option<LaneMergeOutcome>) -> Self {
        match &mut self {
            Self::RunsNext { payload, .. }
            | Self::DeliverResult { payload, .. }
            | Self::GiveWork { payload, .. }
            | Self::Activate { payload, .. } => {
                let taken = std::mem::take(payload);
                *payload = taken.with_merge(merge);
            }
        }
        self
    }
}

/// Downstream flow activations entered during [`FlowRun::continuation`] and
/// executed (or halted on merge conflict/hold/failure) only after the copy's
/// isolated worktree finishes merging into `cwd`.
pub(crate) struct DeferredActivations {
    run: Arc<FlowRun>,
    items: Vec<DeferredAction>,
}

impl DeferredActivations {
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Execute deferred downstream actions after a clean merge, or halt them
    /// cleanly when `isolation.finish()` returned `Conflict`, `Held`, `Failed`,
    /// or `Unmerged`.
    pub(crate) fn finish(mut self, gate: MergeGate, merge: Option<LaneMergeOutcome>) {
        let items = std::mem::take(&mut self.items);
        // Deliver results (including `WaitForAll` arrivals) before running
        // execution hops so downstream nodes see finalized post-merge data.
        let (results, rest): (Vec<_>, Vec<_>) =
            items.into_iter().partition(|action| matches!(action, DeferredAction::DeliverResult { .. }));
        match gate {
            MergeGate::Clean => {
                let mut iter = results.into_iter().chain(rest);
                while let Some(action) = iter.next() {
                    if self.run.run_deferred_clean(action.with_merge(merge.clone())) {
                        for skipped in iter {
                            self.run.leave(skipped.entered_path());
                        }
                        break;
                    }
                }
            }
            MergeGate::Blocked(reason) => {
                let has_wait_for_all_or_exec = !rest.is_empty()
                    || results.iter().any(|action| match action {
                        DeferredAction::DeliverResult { hop, .. } => {
                            self.run.node(&hop.to).is_some_and(|n| matches!(n.kind, NodeKind::WaitForAll { .. }))
                        }
                        _ => false,
                    });
                let effective_merge = match merge {
                    Some(outcome) if outcome.status.is_conflict_or_blocking() => Some(outcome),
                    Some(mut outcome) => {
                        outcome.status = LaneMergeStatus::Failed(reason.clone());
                        Some(outcome)
                    }
                    None => {
                        Some(LaneMergeOutcome { lane_index: 0, worker: String::new(), status: LaneMergeStatus::Failed(reason.clone()) })
                    }
                };
                let mut failed_sources: HashSet<NodePath> = HashSet::new();
                for action in results.into_iter().chain(rest) {
                    self.run.halt_deferred_blocked(action, &reason, &effective_merge, has_wait_for_all_or_exec, &mut failed_sources);
                }
            }
        }
    }
}

impl Drop for DeferredActivations {
    fn drop(&mut self) {
        for action in self.items.drain(..) {
            self.run.leave(action.entered_path());
        }
    }
}

/// `"n3/s2"` → `("n3/", "s2")`.
pub(crate) fn split(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(at) => (&path[..=at], &path[at + 1..]),
        None => ("", path),
    }
}

/// The swarm scopes `path` is inside, outermost first (`n3/x/s2` → `n3/`, `n3/x/`).
fn scopes_of(path: &str) -> Vec<String> {
    path.match_indices('/').map(|(at, _)| path[..=at].to_owned()).collect()
}

/// The graph a scope prefix (`""`, `n3/`) names.
fn graph_at<'a>(flow: &'a dove_flow::Flow, prefix: &str) -> Option<&'a Graph> {
    let mut graph = &flow.graph;
    for id in prefix.split('/').filter(|id| !id.is_empty()) {
        let node = graph.nodes.iter().find(|node| node.id.as_str() == id)?;
        let NodeKind::Swarm { swarm } = &node.kind else { return None };
        graph = &flow.swarms.get(swarm)?.graph;
    }
    Some(graph)
}

/// Nodes (in `loop_path`'s graph), nested swarm prefixes, and retry wires
/// reachable from `loop_path`'s `body` output without crossing back through
/// `loop_path` (into `done` / `gaveUp`) or `ReportToYou`.
fn loop_body_scope(flow: &dove_flow::Flow, loop_path: &str) -> (HashSet<NodePath>, Vec<String>, HashSet<Arc<str>>) {
    let (prefix, loop_id) = split(loop_path);
    let Some(graph) = graph_at(flow, prefix) else {
        return (HashSet::new(), Vec::new(), HashSet::new());
    };
    let mut local_nodes: HashSet<&str> = HashSet::new();
    let mut queue: VecDeque<&str> = VecDeque::new();
    for wire in &graph.wires {
        if wire.from.node.as_str() == loop_id
            && wire.from.port.as_str() == "body"
            && wire.to.node.as_str() != loop_id
            && !graph.node(&wire.to.node).is_some_and(|node| matches!(node.kind, NodeKind::ReportToYou(_)))
            && local_nodes.insert(wire.to.node.as_str())
        {
            queue.push_back(wire.to.node.as_str());
        }
    }
    while let Some(cur) = queue.pop_front() {
        for wire in &graph.wires {
            if wire.from.node.as_str() != cur || wire.to.node.as_str() == loop_id {
                continue;
            }
            let to_node = graph.node(&wire.to.node);
            if to_node.is_some_and(|node| matches!(node.kind, NodeKind::ReportToYou(_))) {
                continue;
            }
            let follows = match wire.kind {
                WireKind::RunsNext | WireKind::HandsWorkTo => true,
                WireKind::Results => to_node.is_some_and(|node| matches!(node.kind, NodeKind::WaitForAll { .. })),
                WireKind::CanTalk => false,
            };
            if follows && local_nodes.insert(wire.to.node.as_str()) {
                queue.push_back(wire.to.node.as_str());
            }
        }
    }
    let mut node_paths: HashSet<NodePath> = HashSet::with_capacity(local_nodes.len());
    let mut swarm_prefixes: Vec<String> = Vec::new();
    for id in &local_nodes {
        let full: NodePath = format!("{prefix}{id}").into();
        if graph.node(&dove_flow::NodeId::new(*id)).is_some_and(|node| matches!(node.kind, NodeKind::Swarm { .. })) {
            swarm_prefixes.push(format!("{full}/"));
        }
        node_paths.insert(full);
    }
    let retry_wires: HashSet<Arc<str>> = graph
        .wires
        .iter()
        .filter(|wire| {
            wire.retry.is_some() && (local_nodes.contains(wire.from.node.as_str()) || local_nodes.contains(wire.to.node.as_str()))
        })
        .map(|wire| format!("{prefix}{}", wire.id).into())
        .collect();
    (node_paths, swarm_prefixes, retry_wires)
}

/// The last `max` characters of `text`, on a character boundary.
pub(super) fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut at = text.len() - max;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}

impl FlowRun {
    /// A run of `compiled` from `trigger` with its `payload`; nothing moves
    /// until [`Self::start`].
    pub fn new(compiled: Arc<Compiled>, trigger: NodePath, payload: Payload, cx: RunCx) -> Arc<Self> {
        let id: RunId = uuid::Uuid::now_v7().to_string().into();
        let budget = Budget::new(id.clone(), compiled.flow.name.clone(), compiled.limits.budget, cx.emit.clone(), cx.desk.clone());
        if compiled.limits.on_budget == dove_flow::model::OnBudget::Stop {
            budget.stop_at_limit();
        }
        let gates = Gates::new(&compiled);
        Arc::new_cyclic(|me| Self {
            id,
            trigger,
            payload,
            emit: cx.emit.clone(),
            cx,
            budget,
            gates,
            spawner: OnceLock::new(),
            abort: AbortSignal::default(),
            started: Instant::now(),
            started_at: now_ms(),
            me: me.clone(),
            items: AtomicU64::new(0),
            state: Mutex::default(),
            changed: Condvar::new(),
            record: OnceLock::new(),
            overrides: OnceLock::new(),
            base: OnceLock::new(),
            git_origin: OnceLock::new(),
            compiled,
        })
    }

    fn arc(&self) -> Arc<Self> {
        self.me.upgrade().expect("a run is alive while it runs")
    }

    /// A question to an agent of this run that already finished brings it
    /// back, through the run's spawner, to answer.
    fn connect_reviver(self: &Arc<Self>) {
        let Some(flock) = self.spawner.get().and_then(|spawner| spawner.flock.clone()) else { return };
        let run = Arc::downgrade(self);
        flock.set_reviver(Some(Arc::new(move |revive| {
            if let Some(run) = run.upgrade()
                && let Some(spawner) = run.spawner.get()
            {
                spawner.answer_finished(revive);
            }
        })));
    }

    /// Emit `FlowEvent::RunStarted` and move the first tokens; `spawner`
    /// starts the agents the flow itself runs (`None` when nesting depth
    /// forbids starting nested agents, e.g. `max_depth: 0`).
    pub fn start(self: &Arc<Self>, spawner: Option<Spawner>) {
        if let Some(spawner) = spawner {
            let _ = self.spawner.set(spawner);
        }
        if self.base.get().is_none() {
            self.measure_from(None);
        }
        self.connect_reviver();
        self.begin_record();
        crate::flow::trace::emit_flow_header(&self.compiled.flow, &self.id, &self.payload.text);
        self.event(FlowEvent::RunStarted {
            run: self.id.clone(),
            trigger: self.trigger.clone(),
            at: now_ms(),
            budget_usd: self.budget.limit(),
        });
        let trigger = self.trigger.clone();
        if let Some(reason) = self.verification_block_reason() {
            self.enter(&trigger);
            self.lock().reached.insert(trigger.clone());
            self.set_node(&trigger, NodeState::Failed(reason.as_str().into()), None);
            self.fail(reason);
            self.leave(&trigger);
            return;
        }
        self.enter(&trigger);
        self.lock().reached.insert(trigger.clone());
        self.set_node(&trigger, NodeState::Done, None);
        if let Some(again) = self.payload.data.as_ref().and_then(|data| data.get("againFrom")).cloned()
            && self.start_again(&again)
        {
            self.leave(&trigger);
            return;
        }
        let payload = Payload { from: Some(trigger.clone()), ..self.payload.clone() };
        self.fire(&trigger, "task", &payload);
        self.fire(&trigger, "then", &payload);
        self.leave(&trigger);
    }

    /// "Run again from a step" (`payload.data.againFrom`: `run`, `node`,
    /// and `model`, a selector for that step this run only): the steps that
    /// finished before it in that run are kept, not run again (their
    /// results reach their inputs as they did), and the run starts at it.
    /// `false`: that run or step isn't there, so it runs from the start.
    fn start_again(&self, again: &Json) -> bool {
        let (Some(run), Some(node)) = (again.get("run").and_then(Json::as_str), again.get("node").and_then(Json::as_str)) else {
            return false;
        };
        let Some(record) = dove_flow::runs::RunStore::open(&self.cx.shared.agent_dir).find(run) else { return false };
        if !record.steps().iter().any(|step| step.node == node) {
            return false;
        }
        let Some(start_idx) = record
            .events
            .iter()
            .position(|stamped| {
                matches!(
                    &stamped.ev,
                    dove_flow::runs::Ev::Node { node: at, mark, .. }
                        if at == node
                            && !matches!(
                                mark,
                                dove_flow::runs::Mark::Queued | dove_flow::runs::Mark::Skipped | dove_flow::runs::Mark::Waiting
                            )
                )
            })
            .or_else(|| {
                record.events.iter().position(|stamped| {
                    matches!(
                        &stamped.ev,
                        dove_flow::runs::Ev::Node { node: at, mark, .. }
                            if at == node && !matches!(mark, dove_flow::runs::Mark::Queued | dove_flow::runs::Mark::Skipped)
                    )
                })
            })
        else {
            return false;
        };
        if self.node(node).is_none() {
            return false;
        }
        if let Some(model) = again.get("model").and_then(Json::as_str).filter(|model| !model.is_empty()) {
            let _ = self.overrides.set(HashMap::from([(NodePath::from(node), model.to_owned())]));
        }
        let enclosing_swarms: Vec<NodePath> = scopes_of(node)
            .into_iter()
            .map(|scope| NodePath::from(scope.trim_end_matches('/')))
            .filter(|swarm| self.is_swarm(swarm))
            .collect();
        let kept = format!("kept from #{}", record.head.number);
        for step in dove_flow::runs::kept_before(&record, node) {
            let path = NodePath::from(step.node.as_str());
            if enclosing_swarms.contains(&path) {
                continue;
            }
            self.lock().reached.insert(path.clone());
            self.set_node(&path, NodeState::Done, Some(kept.clone()));
        }
        let flow = &self.compiled.flow;
        for stamped in &record.events[..start_idx] {
            if let dove_flow::runs::Ev::Wire { wire, text, files, .. } = &stamped.ev
                && !text.is_empty()
                && let (Some(to), Some(port)) = (dove_flow::runs::wire_to(flow, wire), dove_flow::runs::wire_port(flow, wire))
            {
                let from = dove_flow::runs::wire_from(flow, wire).map(NodePath::from);
                let payload = Payload { from, text: text.clone(), data: None, files: files.clone(), ok: Some(true), ..Payload::default() };
                self.lock().data.entry((NodePath::from(to), port)).or_default().push(payload);
            }
        }
        for swarm in &enclosing_swarms {
            {
                let mut state = self.lock();
                state.swarms.entry(swarm.clone()).or_default().phase = SwarmPhase::Open;
                state.reached.insert(swarm.clone());
                state.work.entry(swarm.clone()).or_insert_with(|| self.payload.clone());
            }
            self.set_node(swarm, NodeState::Running, None);
        }
        self.activate(NodePath::from(node), "start".to_owned(), self.payload.clone());
        true
    }

    /// The model a "run again" picked for `node`, this run only.
    pub fn model_override(&self, node: &NodePath) -> Option<String> {
        self.overrides.get()?.get(node).cloned()
    }

    /// [`Self::start`] for a run that goes on after dove's closing cut it
    /// off (entry mode): it starts at the entry agent. The trigger and the
    /// nodes between it and the agent ran when the prompt was sent (their
    /// results are in the agent's transcript) and don't run again.
    pub fn start_at_entry(self: &Arc<Self>, spawner: Option<Spawner>) {
        if let Some(spawner) = spawner {
            let _ = self.spawner.set(spawner);
        }
        if self.base.get().is_none() {
            self.measure_from(None);
        }
        self.connect_reviver();
        self.begin_record();
        self.event(FlowEvent::RunStarted {
            run: self.id.clone(),
            trigger: self.trigger.clone(),
            at: now_ms(),
            budget_usd: self.budget.limit(),
        });
        let trigger = self.trigger.clone();
        self.enter(&trigger);
        self.lock().reached.insert(trigger.clone());
        self.set_node(&trigger, NodeState::Done, None);
        if let Some(entry) = self.compiled.entry.clone() {
            self.entry_arrive(&entry, Payload { from: Some(trigger.clone()), ..self.payload.clone() });
        }
        self.leave(&trigger);
    }

    // ===== the entry agent =====

    /// Where the entry agent's run stands (entry mode).
    pub fn entry_wait(&self) -> EntryWait {
        let state = self.lock();
        match (&state.entry, state.finished) {
            (Some(entry_payload), _) if state.entry_busy => {
                let mut inputs = self.inputs_block(&state, self.compiled.entry.as_ref());
                if entry_payload.conflict && !inputs.contains("# Merge conflict") && !entry_payload.text.trim().is_empty() {
                    if !inputs.is_empty() {
                        inputs.push_str("\n\n");
                    }
                    inputs.push_str(&format!("# Conflict context\n\n{}", entry_payload.text.trim()));
                }
                EntryWait::Arrived(inputs)
            }
            (_, true) => EntryWait::Ended,
            _ => EntryWait::Pending,
        }
    }

    /// The entry agent's turn ended with no agents of it still running: its
    /// result goes on, its `then` fires.
    pub fn entry_done(&self, outcome: EntryOutcome) {
        let Some(entry) = self.compiled.entry.clone() else { return };
        {
            let mut state = self.lock();
            if !state.entry_busy {
                return;
            }
            state.entry_answer = Some(outcome.answer.clone());
        }
        self.enter(&entry);
        {
            self.lock().entry_busy = false;
        }
        if outcome.ok {
            self.set_node(&entry, NodeState::Done, None);
            let payload = Payload { from: Some(entry.clone()), text: outcome.answer, ok: Some(true), ..Payload::default() };
            if !(yield_::said_nothing_to_do(&payload.text) && self.ends_idle(&entry, &payload, true)) {
                self.fire(&entry, "result", &payload);
                self.fire(&entry, "then", &payload);
            }
        } else {
            let reason = first_line(&outcome.answer, "The agent stopped before it finished.");
            self.set_node(&entry, NodeState::Failed(reason.as_str().into()), None);
            self.fail(format!("{}: {reason}", self.title(&entry)));
        }
        self.leave(&entry);
    }

    fn entry_arrive(&self, entry: &NodePath, payload: Payload) {
        {
            let mut state = self.lock();
            if state.entry_busy {
                return;
            }
            state.entry = Some(payload);
            state.entry_busy = true;
            state.reached.insert(entry.clone());
        }
        self.set_node(entry, NodeState::Running, None);
        (self.cx.wake)();
    }

    /// `# Inputs`: the latest result each source sent `node`'s `inputs` in
    /// this run, in the order the sources first sent one.
    fn inputs_block(&self, state: &State, node: Option<&NodePath>) -> String {
        self.inputs_block_with(state, node, None)
    }

    fn inputs_block_with(
        &self,
        state: &State,
        node: Option<&NodePath>,
        local_data: Option<&HashMap<(NodePath, String), Vec<Payload>>>,
    ) -> String {
        let Some(node) = node else { return String::new() };
        let key = (node.clone(), "inputs".to_owned());
        let shared = state.data.get(&key).map(Vec::as_slice).unwrap_or(&[]);
        let local = local_data.and_then(|map| map.get(&key)).map(Vec::as_slice).unwrap_or(&[]);
        if shared.is_empty() && local.is_empty() {
            return String::new();
        }
        let mut latest: Vec<&Payload> = Vec::new();
        for payload in shared.iter().chain(local.iter()) {
            match latest.iter_mut().find(|known| known.from.is_some() && known.from == payload.from) {
                Some(known) => *known = payload,
                None => latest.push(payload),
            }
        }
        // Assemble multi-wire inputs strictly in declared FlowIR wire order
        // rather than wall-clock completion order.
        latest.sort_by_key(|payload| self.result_wire_order(node, "inputs", payload.from.as_ref()));
        let mut out = String::from("# Inputs\n");
        for payload in latest {
            let from = payload.from.as_ref().map_or_else(|| "input".to_owned(), |from| self.input_name(from));
            out.push_str(&format!("\n## {from}\n{}\n", payload.text.trim()));
        }
        out
    }

    /// Declared wire index in `graph.wires` for a `Results` wire from `from`
    /// into `(to, port)`, or `usize::MAX` if no matching wire is present.
    fn result_wire_order(&self, to: &NodePath, port: &str, from: Option<&NodePath>) -> usize {
        let Some(from) = from else { return usize::MAX };
        let (prefix, to_id) = split(to);
        let (from_prefix, from_id) = split(from);
        if prefix != from_prefix {
            return usize::MAX;
        }
        let Some(graph) = graph_at(&self.compiled.flow, prefix) else { return usize::MAX };
        graph
            .wires
            .iter()
            .position(|wire| {
                wire.kind == WireKind::Results
                    && wire.from.node.as_str() == from_id
                    && wire.to.node.as_str() == to_id
                    && wire.to.port.as_str() == port
            })
            .unwrap_or(usize::MAX)
    }

    /// An input's heading: the source's output name and the source
    /// ("pseudocode · from Analyst"), or just the source's title.
    fn input_name(&self, from: &NodePath) -> String {
        let named = self.node(from).and_then(|node| node.kind.agent()).and_then(|agent| agent.returns.as_ref());
        match named.map(|returns| returns.name.trim()).filter(|name| !name.is_empty()) {
            Some(name) => format!("{name} · from {}", self.title(from)),
            None => self.title(from),
        }
    }

    /// Whether another agent may ask `node` (a "can ask" wire into it), and
    /// how many times a run in all.
    fn ask_limit(&self, node: &NodePath) -> Option<u32> {
        let (prefix, id) = split(node);
        let graph = graph_at(&self.compiled.flow, prefix)?;
        let asks: Vec<u32> = graph
            .wires
            .iter()
            .filter_map(|wire| {
                let ask = wire.ask.as_ref()?;
                let delegates = wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() == "hands";
                let into = delegates && wire.to.node.as_str() == id;
                let back = delegates && ask.both_ways && wire.from.node.as_str() == id;
                (into || back).then_some(u32::from(ask.max.max(1)))
            })
            .collect();
        (!asks.is_empty()).then(|| asks.iter().sum())
    }

    /// Whether the flow itself runs `node` (a non-retry `RunsNext` into `start`,
    /// or work handed from a trigger or `Parallel` into `task`).
    fn is_flow_run(&self, node: &NodePath) -> bool {
        let (prefix, id) = split(node);
        let Some(graph) = graph_at(&self.compiled.flow, prefix) else { return false };
        graph.wires.iter().any(|wire| {
            wire.to.node.as_str() == id
                && ((wire.kind == WireKind::RunsNext && wire.to.port.as_str() == "start" && wire.retry.is_none())
                    || (wire.kind == WireKind::HandsWorkTo && wire.to.port.as_str() == "task" && wire.from.port.as_str() != "hands"))
        })
    }

    // ===== continuations =====

    /// After a copy of `copy.node` yielded: its result goes on, then its exec
    /// continuation runs on this thread (tests, retries through
    /// `copy.rerun`, a sibling agent through `spawner`); the one result its
    /// parent reads.
    pub fn continuation(&self, copy: CopyRun<'_>, result: TaskResult, spawner: &Spawner) -> (TaskResult, DeferredActivations) {
        let empty = || DeferredActivations { run: self.arc(), items: Vec::new() };
        let node = copy.node.clone();
        let (flow_run, flow_copy) = {
            let mut state = self.lock();
            state.continued.insert(result.id.clone());
            (state.flow_started.contains(&node), copy.flow_copy)
        };
        // An ask-back copy (or an agent the flow itself runs when asked back
        // by another agent) answers its caller without re-triggering its
        // downstream flow steps.
        if copy.ask_back || (!flow_copy && (flow_run || self.is_flow_run(&node)) && self.ask_limit(&node).is_some()) {
            return (result, empty());
        }
        if self.lock().sent_back.remove(&node) {
            return (result, empty());
        }
        if result.exit_code != 0 {
            if flow_run {
                self.fail(format!("{}: {}", self.title(&node), first_line(&result.output, "failed")));
            }
            return (result, empty());
        }
        if result.nothing_to_do && self.ends_idle(&node, &Payload::from_result(&node, &result), flow_run) {
            return (result, empty());
        }
        self.enter(&node);
        let mut cont = Cont {
            copy: &copy,
            spawner,
            flow_run,
            result,
            notes: Vec::new(),
            retries: HashMap::new(),
            local_data: HashMap::new(),
            siblings: Vec::new(),
            deferred: Vec::new(),
        };
        let payload = Payload::from_result(&node, &cont.result);
        self.cont_after(&mut cont, &node, &payload);
        self.leave(&node);
        let Cont { mut result, notes, siblings, deferred, .. } = cont;
        if !notes.is_empty() {
            result.output = format!("{}\n\n{}", result.output.trim_end(), notes.join("\n"));
        }
        for sibling in siblings {
            result.output.push_str(&format!("\n\n# {} ({})\n{}", sibling.agent, sibling.id, sibling.output.trim()));
            add_usage(&mut result.usage, &sibling.usage);
        }
        let deferred = DeferredActivations { run: self.arc(), items: deferred };
        if result.exit_code != 0 {
            drop(deferred);
            return (result, empty());
        }
        (result, deferred)
    }

    /// A copy of `node` had nothing to do: the steps after it would have
    /// nothing to go on either, so its branch of the run ends here and only
    /// Report to you gets its result. `false` where something waits for it
    /// (a join, a loop, the chat's agent, a check that sent it back, the
    /// team it is in): its result goes on as any other.
    fn ends_idle(&self, node: &NodePath, result: &Payload, flow_run: bool) -> bool {
        let Some(after) = self.after(node) else { return false };
        self.settle_step(node);
        for hop in self.hops(node, "result") {
            if self.node(&hop.to).is_some_and(|to| matches!(to.kind, NodeKind::ReportToYou(_))) {
                self.deliver(&hop, result);
            }
        }
        if flow_run {
            self.lock().idle.push(IdleStep { node: node.clone(), said: result.text.clone(), after });
        }
        true
    }

    /// The steps that run after `node`, by node id; `None` when one of them
    /// waits for it, or a check sent it back.
    fn after(&self, node: &NodePath) -> Option<HashSet<String>> {
        if !split(node).0.is_empty() {
            return None;
        }
        let graph = &self.compiled.flow.graph;
        let runs_next = || graph.wires.iter().filter(|wire| wire.kind == WireKind::RunsNext);
        let sent_back = {
            let state = self.lock();
            runs_next().any(|wire| wire.to.node.as_str() == &**node && state.retries.contains_key(wire.id.as_str()))
        };
        if sent_back {
            return None;
        }
        let joins = |id: &str| dove_flow::validate::exec_join_count(graph, &dove_flow::NodeId::new(id)) >= 2;
        let mut after: HashSet<String> = HashSet::new();
        let mut next = vec![node.to_string()];
        while let Some(from) = next.pop() {
            let wires = graph.wires.iter().filter(|wire| {
                matches!(wire.kind, WireKind::RunsNext | WireKind::Results)
                    || (wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() != "hands")
            });
            for wire in wires.filter(|wire| wire.retry.is_none() && wire.from.node.as_str() == from) {
                let to = wire.to.node.as_str();
                let kind = graph.nodes.iter().find(|node| node.id.as_str() == to).map(|node| &node.kind);
                let waits = match kind {
                    Some(NodeKind::WaitForAll { .. }) => true,
                    // It is in the loop's body.
                    Some(NodeKind::LoopUntil { .. }) => wire.to.port.as_str() == "again" && !after.contains(to),
                    _ => joins(to) || self.compiled.entry.as_deref() == Some(to),
                };
                if waits {
                    return None;
                }
                if after.insert(to.to_owned()) {
                    next.push(to.to_owned());
                }
            }
        }
        Some(after)
    }

    /// The steps that had nothing to do and ended their branch.
    pub(super) fn idle_steps(&self) -> Vec<IdleStep> {
        self.lock().idle.clone()
    }

    /// A copy's result goes out on its `result` wires, then its `then` fires.
    /// The copy reads as done first: what its result starts runs after it,
    /// on a thread of its own, and may finish before this continuation
    /// does (a retry through a back-edge shows it running again).
    fn cont_deliver(&self, cont: &mut Cont, from: &NodePath, hop: &Hop, payload: &Payload) {
        cont.local_data.entry((hop.to.clone(), hop.port.clone())).or_default().push(payload.clone());
        let is_wait_for_all = self.node(&hop.to).is_some_and(|node| matches!(node.kind, NodeKind::WaitForAll { .. }));
        if (cont.flow_run && self.should_defer_result(hop, cont.copy.isolated)) || (cont.copy.isolated && is_wait_for_all) {
            // Defer WaitForAll / post-merge result delivery until this copy's
            // worktree finishes merging so downstream joins see the real merge outcome.
            self.defer_deliver(&mut cont.deferred, from.clone(), hop.clone(), payload.clone());
            return;
        }
        self.deliver(hop, payload);
    }

    /// Whether delivering a `Results` wire `hop` from a flow-run copy must wait
    /// until the copy's continuation and isolated worktree merge have finished.
    fn should_defer_result(&self, hop: &Hop, isolated: bool) -> bool {
        let Some(target) = self.node(&hop.to) else { return false };
        if matches!(target.kind, NodeKind::WaitForAll { .. }) {
            return true;
        }
        if !isolated {
            return false;
        }
        if matches!(target.kind, NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } | NodeKind::ReportToYou(_)) {
            return true;
        }
        let (prefix, id) = split(&hop.to);
        graph_at(&self.compiled.flow, prefix)
            .is_some_and(|graph| dove_flow::validate::exec_join_count(graph, &dove_flow::NodeId::new(id)) >= 2)
    }

    fn cont_after(&self, cont: &mut Cont, node: &NodePath, payload: &Payload) {
        self.settle_step(node);
        for hop in self.hops(node, "result") {
            self.cont_deliver(cont, node, &hop, payload);
        }
        self.cont_fire(cont, node, "then", payload);
    }

    /// Whether `start` can reach a retry back-edge into `copy_node` within the
    /// same scope without crossing another agent, swarm, join, or repo-level
    /// publish node (`Commit` / `OpenPullRequest`). Checks that can trigger
    /// [`Self::cont_retry`] run inside the isolated copy's worktree before merge
    /// so `copy.rerun` can revive the same copy.
    fn can_retry_copy(&self, start: &NodePath, copy_node: &NodePath) -> bool {
        let (copy_prefix, copy_local) = split(copy_node);
        let (start_prefix, start_local) = split(start);
        if copy_prefix != start_prefix {
            return false;
        }
        let Some(graph) = graph_at(&self.compiled.flow, copy_prefix) else { return false };
        let mut seen: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&str> = vec![start_local];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur) {
                continue;
            }
            let Some(node) = graph.nodes.iter().find(|n| n.id.as_str() == cur) else { continue };
            if matches!(
                node.kind,
                NodeKind::Commit { .. }
                    | NodeKind::OpenPullRequest { .. }
                    | NodeKind::Agent(_)
                    | NodeKind::TeamLead(_)
                    | NodeKind::Swarm { .. }
                    | NodeKind::WaitForAll { .. }
                    | NodeKind::LoopUntil { .. }
                    | NodeKind::ReportToYou(_)
            ) {
                continue;
            }
            for wire in &graph.wires {
                if wire.kind == WireKind::RunsNext && wire.from.node.as_str() == cur {
                    if wire.to.node.as_str() == copy_local {
                        return true;
                    }
                    stack.push(wire.to.node.as_str());
                }
            }
        }
        false
    }

    /// [`Self::fire`] inside a continuation: worktree-local retry checks and
    /// delegated siblings run here; for isolated copies, repo-level tool nodes
    /// (`Commit`, `OpenPullRequest`, `RunCommand`, `RunTests`, `Build`, …),
    /// joins, and downstream nodes are deferred until after `isolation.finish()`
    /// merges into the main repository. Returns `true` when a retry back-edge
    /// actually executed so enclosing loops unwind without firing remaining
    /// hops or output ports for the superseded attempt.
    fn cont_fire(&self, cont: &mut Cont, from: &NodePath, port: &str, payload: &Payload) -> bool {
        for hop in self.ordered(self.hops(from, port)) {
            match hop.kind {
                WireKind::Results => self.cont_deliver(cont, from, &hop, payload),
                WireKind::HandsWorkTo => {
                    if cont.copy.isolated {
                        self.enter(&hop.to);
                        cont.deferred.push(DeferredAction::GiveWork { from: from.clone(), hop: hop.clone(), payload: payload.clone() });
                    } else {
                        self.give_work(&hop, payload);
                    }
                }
                WireKind::CanTalk => {}
                WireKind::RunsNext => {
                    if hop.to == *cont.copy.node {
                        self.pulse(&hop, Pulse::Token, self.token_label(from, port, payload), payload);
                        if self.cont_retry(cont, from, &hop, payload) {
                            return true;
                        }
                        continue;
                    }
                    let Some(node) = self.node(&hop.to) else { continue };
                    if cont.copy.isolated {
                        // A single-input delegated sibling agent inspects the worker's
                        // worktree and returns its result alongside the worker's.
                        if matches!(node.kind, NodeKind::Agent(_) | NodeKind::TeamLead(_))
                            && !cont.flow_run
                            && hop.retry.is_none()
                            && Some(&hop.to) != self.compiled.entry.as_ref()
                            && !self.is_exec_join(&hop)
                        {
                            self.pulse(&hop, Pulse::Token, self.token_label(from, port, payload), payload);
                            self.run_delegated_sibling(cont, &hop, payload);
                            continue;
                        }
                        // Worktree-local checks that can loop back to revive this exact copy
                        // (e.g. `C++ Agent -> RunTests -> no(retry) -> C++ Agent`) must run
                        // inside the worktree before merge; everything else — especially
                        // Commit, OpenPullRequest, RunCommand, RunTests/Build without retry,
                        // joins, and downstream steps — is deferred until after `isolation.finish()`.
                        if !self.is_exec_join(&hop) && self.can_retry_copy(&hop.to, cont.copy.node) {
                            self.pulse(&hop, Pulse::Token, self.token_label(from, port, payload), payload);
                            let fires = self.exec(&hop.to, &hop.port, payload, cont.copy.cwd, cont.copy.abort);
                            for (out, payload) in fires {
                                if self.cont_fire(cont, &hop.to, &out, &payload) {
                                    return true;
                                }
                            }
                            continue;
                        }
                        self.enter(&hop.to);
                        cont.deferred.push(DeferredAction::RunsNext {
                            from: from.clone(),
                            port: port.to_owned(),
                            hop: hop.clone(),
                            payload: payload.clone(),
                            sync_tool: is_sync_post_merge_tool(&node.kind),
                        });
                        continue;
                    }
                    self.pulse(&hop, Pulse::Token, self.token_label(from, port, payload), payload);
                    match &node.kind {
                        NodeKind::Agent(_) | NodeKind::TeamLead(_)
                            if !cont.flow_run && hop.retry.is_none() && Some(&hop.to) != self.compiled.entry.as_ref() =>
                        {
                            if !self.all_arrived(&hop, payload) {
                                continue;
                            }
                            self.run_delegated_sibling(cont, &hop, payload);
                        }
                        NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } => {
                            if self.next_with(&hop, payload, Some((from, &mut cont.deferred)), None) {
                                return true;
                            }
                        }
                        _ => match self.check_join_status(&hop, payload) {
                            JoinCheck::Waiting | JoinCheck::Blocked => continue,
                            JoinCheck::Ready(merges) if cont.flow_run => {
                                if let Some(routed) = self.route_exec_join_conflicts(&hop.to, &merges, payload) {
                                    self.defer_activate(&mut cont.deferred, from.clone(), hop.to.clone(), hop.port.clone(), routed);
                                }
                            }
                            JoinCheck::NotAJoin => {
                                let fires = self.exec(&hop.to, &hop.port, payload, cont.copy.cwd, cont.copy.abort);
                                for (out, payload) in fires {
                                    if self.cont_fire(cont, &hop.to, &out, &payload) {
                                        return true;
                                    }
                                }
                            }
                            JoinCheck::Ready(merges) => {
                                let Some(routed) = self.route_exec_join_conflicts(&hop.to, &merges, payload) else {
                                    continue;
                                };
                                let fires = self.exec(&hop.to, &hop.port, &routed, cont.copy.cwd, cont.copy.abort);
                                for (out, payload) in fires {
                                    if self.cont_fire(cont, &hop.to, &out, &payload) {
                                        return true;
                                    }
                                }
                            }
                        },
                    }
                }
            }
        }
        false
    }

    /// Run a delegated sibling agent under the same parent (in the copy's cwd
    /// when isolated), yielding the copy's flow seat while waiting.
    fn run_delegated_sibling(&self, cont: &mut Cont, hop: &Hop, payload: &Payload) {
        let task = self.agent_task_with(&hop.to, payload, Some(&cont.local_data));
        self.lock().reached.insert(hop.to.clone());
        let mut spawner = cont.spawner.clone();
        if cont.copy.cwd != cont.spawner.cwd {
            spawner.policy = cont.spawner.policy.in_copy_of(&cont.spawner.cwd);
            spawner.cwd = cont.copy.cwd.to_path_buf();
        }
        let _yielded = cont.copy.seat.map(|seat| seat.yield_seat(cont.copy.abort));
        let result = spawner.run_node(&hop.to, task, "", cont.copy.abort);
        cont.siblings.push(result);
    }

    /// A runs-next wire back into the copy's own `start`: revive it with the
    /// failure as its instruction, up to the wire's `retry`. Returns `true`
    /// when a retry actually executed (so the caller unwinds the superseded
    /// attempt without firing any remaining hops or ports), or `false` when
    /// the retry budget was already exhausted.
    fn cont_retry(&self, cont: &mut Cont, from: &NodePath, hop: &Hop, payload: &Payload) -> bool {
        let allowed = hop.retry.unwrap_or(0);
        let title = self.title(from);
        let used = *cont.retries.get(&hop.wire).unwrap_or(&0);
        if used >= allowed {
            let note = if allowed == 0 {
                format!("{title}: no")
            } else {
                format!("{title}: no ×{} — gave up after {allowed} {}", used + 1, if allowed == 1 { "retry" } else { "retries" })
            };
            cont.notes.push(note.clone());
            self.fail(format!("{}: {note}", self.title(cont.copy.node)));
            return false;
        }
        // Discard any deferred downstream actions and local deliveries recorded
        // earlier in the superseded attempt; the revived attempt will run
        // `cont_after` fresh.
        for action in cont.deferred.drain(..) {
            self.leave(action.entered_path());
        }
        cont.local_data.clear();
        cont.retries.insert(hop.wire.clone(), used + 1);
        let node = cont.copy.node.clone();
        self.set_node(&node, NodeState::Running, Some(format!("retry {} of {allowed}", used + 1)));
        let instruction = retry_instruction(&title, payload);
        let again = (cont.copy.rerun)(&instruction);
        cont.notes.push(format!("{title}: no — retry {} of {allowed}", used + 1));
        let mut usage = cont.result.usage.clone();
        add_usage(&mut usage, &again.usage);
        cont.result = TaskResult { usage, ..again };
        if cont.result.exit_code != 0 {
            if cont.flow_run {
                self.fail(format!("{}: {}", self.title(&node), first_line(&cont.result.output, "failed")));
            }
            return true;
        }
        let payload = Payload::from_result(&node, &cont.result);
        self.cont_after(cont, &node, &payload);
        true
    }

    // ===== tokens =====

    /// `from`'s output `port` fires with `payload`: results first, then
    /// work, then runs-next (each on a thread of its own). Returns `true`
    /// when a retry back-edge actually executed so callers stop firing any
    /// remaining hops or output ports for this attempt.
    pub(super) fn fire(&self, from: &NodePath, port: &str, payload: &Payload) -> bool {
        let hops = self.ordered(self.hops(from, port));
        // When a single port fans out directly into >= 2 isolated agents via
        // `RunsNext` (e.g. `OnPrompt.then -> e1, e2`), coordinate their merges
        // strictly in declared wire order `0..k-1`.
        let activates_isolated_exec = |hop: &Hop| {
            hop.kind == WireKind::RunsNext
                && hop.retry.is_none()
                && self.is_isolated_agent(&hop.to)
                && Some(&hop.to) != self.compiled.entry.as_ref()
        };
        let isolated_exec_count = hops.iter().filter(|hop| activates_isolated_exec(hop)).count();
        let mut exec_tickets: VecDeque<LaneMergeTicket> =
            if isolated_exec_count >= 2 { OrderedMergeGroup::new(isolated_exec_count).1.into() } else { VecDeque::new() };
        for hop in hops {
            match hop.kind {
                WireKind::Results => self.deliver(&hop, payload),
                WireKind::HandsWorkTo => self.give_work(&hop, payload),
                WireKind::RunsNext => {
                    self.pulse(&hop, Pulse::Token, self.token_label(from, port, payload), payload);
                    let ticket = if activates_isolated_exec(&hop) { exec_tickets.pop_front() } else { None };
                    if self.next_with(&hop, payload, None, ticket) {
                        return true;
                    }
                }
                WireKind::CanTalk => {}
            }
        }
        false
    }

    /// Fan out a `Parallel { lanes }` node in canonical lane order `0..lanes-1`,
    /// attaching an [`OrderedMergeGroup`] only for isolated-agent hops that
    /// `fire_parallel` activates immediately so every allocated ticket is
    /// linearly owned by an active execution thread and can never deadlock.
    fn fire_parallel(&self, path: &NodePath, lanes: u8, work: &Payload) {
        let count = usize::from(lanes);
        let lane_hops: Vec<(usize, Vec<Hop>)> =
            (0..count).map(|idx| (idx, self.ordered(self.hops(path, &dove_flow::ports::lane(idx as u8))))).collect();
        let activates_isolated_immediately = |hop: &Hop| -> bool {
            if Some(&hop.to) == self.compiled.entry.as_ref() || !self.is_isolated_agent(&hop.to) {
                return false;
            }
            match hop.kind {
                WireKind::HandsWorkTo => !self.start_wired(&hop.to),
                WireKind::RunsNext => hop.retry.is_none(),
                WireKind::Results | WireKind::CanTalk => false,
            }
        };
        let mut isolated_lanes: Vec<usize> = Vec::new();
        for (idx, hops) in &lane_hops {
            for hop in hops {
                if activates_isolated_immediately(hop) {
                    isolated_lanes.push(*idx);
                }
            }
        }
        let mut tickets: VecDeque<LaneMergeTicket> =
            if !isolated_lanes.is_empty() { OrderedMergeGroup::with_lane_indices(&isolated_lanes).1.into() } else { VecDeque::new() };
        for (idx, hops) in lane_hops {
            let port = dove_flow::ports::lane(idx as u8);
            for hop in hops {
                match hop.kind {
                    WireKind::Results => self.deliver(&hop, work),
                    WireKind::HandsWorkTo => {
                        let ticket = if activates_isolated_immediately(&hop) { tickets.pop_front() } else { None };
                        self.give_work_with_ticket(&hop, work, ticket);
                    }
                    WireKind::RunsNext => {
                        self.pulse(&hop, Pulse::Token, self.token_label(path, &port, work), work);
                        let ticket = if activates_isolated_immediately(&hop) { tickets.pop_front() } else { None };
                        self.next_with(&hop, work, None, ticket);
                    }
                    WireKind::CanTalk => {}
                }
            }
        }
    }

    fn is_isolated_agent(&self, path: &NodePath) -> bool {
        self.compiled.agent(path).is_some_and(|agent| agent.def.isolated)
    }

    /// A runs-next token reaches `hop.to`. Returns `true` when a retry
    /// back-edge actually executed.
    fn next(&self, hop: &Hop, payload: &Payload) -> bool {
        self.next_with(hop, payload, None, None)
    }

    fn next_with(
        &self,
        hop: &Hop,
        payload: &Payload,
        deferred: Option<(&NodePath, &mut Vec<DeferredAction>)>,
        ticket: Option<LaneMergeTicket>,
    ) -> bool {
        if Some(&hop.to) == self.compiled.entry.as_ref() {
            if hop.retry.is_some() && self.lock().entry.is_some() {
                if self.entry_retry(hop, payload) {
                    if let Some((_, deferred)) = deferred {
                        for action in deferred.drain(..) {
                            self.leave(action.entered_path());
                        }
                    }
                    return true;
                }
                return false;
            }
            let work = self.lock().work.get(&hop.to).cloned();
            let arrived = if payload.conflict { payload.clone() } else { work.unwrap_or_else(|| payload.clone()) };
            self.entry_arrive(&hop.to, arrived);
            return false;
        }
        if hop.retry.is_some() {
            // A back-edge outside its copy's continuation: the node runs
            // again with the failure, up to the wire's `retry`.
            let allowed = hop.retry.unwrap_or(0);
            let used = {
                let mut state = self.lock();
                let used = state.retries.entry(hop.wire.clone()).or_insert(0);
                *used += 1;
                *used
            };
            if used > allowed {
                if self.goes_on(hop)
                    && let Some(from) = payload.from.clone()
                {
                    // "After that: go on": the check's other way out, as if it passed.
                    return self.fire(&from, "yes", payload);
                }
                let from = payload.from.as_ref().map_or_else(String::new, |from| self.title(from));
                self.fail(format!("{}: {from} no — gave up after {allowed} retries", self.title(&hop.to)));
                return false;
            }
            let from = payload.from.as_ref().map_or_else(|| "a check".to_owned(), |from| self.title(from));
            let retry = Payload { text: retry_instruction(&from, payload), ..payload.clone() };
            match deferred {
                Some((src, deferred)) => {
                    for action in deferred.drain(..) {
                        self.leave(action.entered_path());
                    }
                    self.defer_activate(deferred, src.clone(), hop.to.clone(), "retry".to_owned(), retry);
                }
                None => self.activate_with_ticket(hop.to.clone(), "retry".to_owned(), retry, ticket),
            }
            return true;
        }
        let payload = match self.check_join_status(hop, payload) {
            JoinCheck::Waiting | JoinCheck::Blocked => return false,
            JoinCheck::NotAJoin => payload.clone(),
            JoinCheck::Ready(merges) => {
                let Some(routed) = self.route_exec_join_conflicts(&hop.to, &merges, payload) else {
                    return false;
                };
                if self.node(&hop.to).is_some_and(|n| matches!(n.kind, NodeKind::Branch { .. })) {
                    self.lock().data.entry((hop.to.clone(), "value".to_owned())).or_default().push(routed.clone());
                }
                routed
            }
        };
        match deferred {
            Some((src, deferred)) => self.defer_activate(deferred, src.clone(), hop.to.clone(), hop.port.clone(), payload),
            None => self.activate_with_ticket(hop.to.clone(), hop.port.clone(), payload, ticket),
        }
        false
    }

    /// Whether `hop` is a non-retry `RunsNext` wire entering a parallel join
    /// with at least two reached arms.
    fn is_exec_join(&self, hop: &Hop) -> bool {
        if hop.retry.is_some() {
            return false;
        }
        let (prefix, id) = split(&hop.to);
        let Some(graph) = graph_at(&self.compiled.flow, prefix) else { return false };
        let (_, wire_local) = split(&hop.wire);
        let state = self.lock();
        let reached_local: HashSet<dove_flow::NodeId> = state
            .reached
            .iter()
            .filter_map(|path| {
                let (p, local) = split(path);
                (p == prefix).then(|| dove_flow::NodeId::new(local))
            })
            .collect();
        let reached_refs: HashSet<&dove_flow::NodeId> = reached_local.iter().collect();
        dove_flow::validate::exec_join_arms_for_reached(
            graph,
            &dove_flow::NodeId::new(id),
            &hop.port,
            &dove_flow::WireId::new(wire_local),
            Some(&reached_refs),
        )
        .len()
            >= 2
    }

    /// Whether a back-edge goes on (fires its check's `yes`) once its limit is reached.
    fn goes_on(&self, hop: &Hop) -> bool {
        let (prefix, id) = split(&hop.wire);
        graph_at(&self.compiled.flow, prefix)
            .and_then(|graph| graph.wires.iter().find(|wire| wire.id.as_str() == id))
            .is_some_and(|wire| wire.after_limit == dove_flow::AfterLimit::GoOn)
    }

    /// A node with several parallel `RunsNext` wires (no loops back) into one
    /// input runs once all parallel arms fired: "waits for both" / "waits for
    /// all N". Each arm that arrives is counted until the round completes.
    fn all_arrived(&self, hop: &Hop, payload: &Payload) -> bool {
        matches!(self.check_join_status(hop, payload), JoinCheck::NotAJoin | JoinCheck::Ready(_))
    }

    /// Check whether `hop` is part of a parallel execution join and whether all
    /// required arms have arrived cleanly (or whether another arm was blocked by
    /// a merge conflict/hold/failure).
    fn check_join_status(&self, hop: &Hop, payload: &Payload) -> JoinCheck {
        let (prefix, id) = split(&hop.to);
        let Some(graph) = graph_at(&self.compiled.flow, prefix) else { return JoinCheck::NotAJoin };
        let (_, wire_local) = split(&hop.wire);
        let key = (hop.to.clone(), hop.port.clone());
        let mut state = self.lock();
        let reached_local: HashSet<dove_flow::NodeId> = state
            .reached
            .iter()
            .filter_map(|path| {
                let (p, local) = split(path);
                (p == prefix).then(|| dove_flow::NodeId::new(local))
            })
            .collect();
        let reached_refs: HashSet<&dove_flow::NodeId> = reached_local.iter().collect();
        let arms = dove_flow::validate::exec_join_arms_for_reached(
            graph,
            &dove_flow::NodeId::new(id),
            &hop.port,
            &dove_flow::WireId::new(wire_local),
            Some(&reached_refs),
        );
        if arms.len() < 2 {
            return JoinCheck::NotAJoin;
        }
        if state.exec_join_blocked.contains_key(&key) {
            return JoinCheck::Blocked;
        }
        let arm_wires: Vec<Vec<String>> =
            arms.into_iter().map(|arm| arm.into_iter().map(|wire| format!("{prefix}{}", wire.id)).collect()).collect();
        if let Some(merge) = &payload.merge {
            state.exec_join_merges.entry(key.clone()).or_default().push(merge.clone());
        }
        let arrived = state.exec_joins.entry(key.clone()).or_default();
        *arrived.entry(hop.wire.clone()).or_insert(0) += 1;
        let satisfied = arm_wires.iter().filter(|arm| arm.iter().any(|wire| arrived.get(wire.as_str()).copied().unwrap_or(0) > 0)).count();
        let done = satisfied >= arm_wires.len();
        if done {
            let mut consumed: HashSet<&str> = HashSet::new();
            for arm in &arm_wires {
                if let Some(wire) = arm.iter().find(|wire| arrived.get(wire.as_str()).copied().unwrap_or(0) > 0) {
                    consumed.insert(wire.as_str());
                }
            }
            for wire in consumed {
                if let Some(count) = arrived.get_mut(wire) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        arrived.remove(wire);
                    }
                }
            }
            if arrived.is_empty() {
                state.exec_joins.remove(&key);
            }
            let mut merges = state.exec_join_merges.remove(&key).unwrap_or_default();
            merges.sort_by_key(|outcome| outcome.lane_index);
            JoinCheck::Ready(merges)
        } else {
            drop(state);
            self.set_node(&hop.to, NodeState::Waiting, Some(format!("{satisfied} of {} arrived", arm_wires.len())));
            JoinCheck::Waiting
        }
    }

    /// Mark a `RunsNext` join target as halted because an upstream isolated worker
    /// ended in `Merged::Conflict`, `Merged::Held`, or `Merged::Failed`.
    fn block_exec_join(&self, hop: &Hop, from: &NodePath, reason: &str) {
        if !self.is_exec_join(hop) {
            return;
        }
        let msg = format!("{}: {reason}", self.title(from));
        let key = (hop.to.clone(), hop.port.clone());
        let was_waiting = {
            let mut state = self.lock();
            state.exec_join_blocked.entry(key.clone()).or_insert_with(|| msg.clone());
            state.exec_joins.remove(&key);
            state.nodes.get(&hop.to) == Some(&NodeState::Waiting)
        };
        if was_waiting {
            self.set_node(&hop.to, NodeState::Skipped, Some(format!("Halted: {msg}")));
        }
    }

    /// Whether `target` is a conflict-handling node (`Branch(Passed)`,
    /// `Branch(Field("status"))`, or `ReportToYou`).
    fn is_conflict_handler(&self, target: &NodePath) -> bool {
        self.node(target).is_some_and(|node| match &node.kind {
            NodeKind::Branch { condition: dove_flow::Condition::Passed } => true,
            NodeKind::Branch { condition: dove_flow::Condition::Field { path, .. } } => path == "status",
            NodeKind::ReportToYou(_) => true,
            _ => false,
        })
    }

    /// Guard a completed parallel `exec_join` when any isolated arm conflicted:
    /// route structured conflict payload into a `Branch(Condition::Passed)` (or
    /// `Field("status")`), or halt unsafe mutating/publish nodes cleanly.
    fn route_exec_join_conflicts(&self, target: &NodePath, merges: &[LaneMergeOutcome], fallback: &Payload) -> Option<Payload> {
        if !merges.iter().any(|outcome| outcome.status.is_conflict_or_blocking()) {
            return Some(fallback.clone());
        }
        let (conflict_payload, reason) = self.conflict_payload_from_merges(target, merges, fallback);
        let kind = self.node(target).map(|node| &node.kind);
        match kind {
            Some(NodeKind::Branch { condition: dove_flow::Condition::Passed }) => {
                if self.hops(target, "no").is_empty() {
                    self.fail(format!("{}: {reason}", self.title(target)));
                }
                Some(conflict_payload)
            }
            Some(NodeKind::Branch { condition: dove_flow::Condition::Field { path, .. } }) if path == "status" => Some(conflict_payload),
            Some(NodeKind::ReportToYou(_)) => Some(conflict_payload),
            _ => {
                self.set_node(target, NodeState::Failed(reason.as_str().into()), None);
                self.fail(format!("{}: {reason}", self.title(target)));
                None
            }
        }
    }

    /// A back-edge into the entry agent after its turn: the chat's agent
    /// takes another turn of this run with the check's output, up to the
    /// wire's `retry`. Returns `true` when a retry was actually scheduled.
    fn entry_retry(&self, hop: &Hop, payload: &Payload) -> bool {
        let allowed = hop.retry.unwrap_or(0);
        let from = payload.from.as_ref().map_or_else(|| "a check".to_owned(), |from| self.title(from));
        let used = {
            let mut state = self.lock();
            let used = state.retries.entry(hop.wire.clone()).or_insert(0);
            *used += 1;
            *used
        };
        if used > allowed {
            self.fail(format!(
                "{}: {from} no — gave up after {allowed} {}",
                self.title(&hop.to),
                if allowed == 1 { "retry" } else { "retries" }
            ));
            return false;
        }
        {
            let mut state = self.lock();
            if state.entry_busy {
                return false;
            }
            state.entry_busy = true;
            state.entry_retry = Some(retry_instruction(&from, payload));
        }
        self.set_node(&hop.to, NodeState::Running, Some(format!("retry {used} of {allowed}")));
        (self.cx.wake)();
        true
    }

    /// Record a cleanly merged isolated worker's changes (`Some(bytes)` for
    /// created/modified files, `None` for deleted files) and first-seen base bytes
    /// so a downstream `RunTests`/`Build` failure can run zero-token `p-ddmin` localization.
    pub(crate) fn record_worker_patch(&self, worker_id: &str, base: BTreeMap<String, Vec<u8>>, files: BTreeMap<String, Option<Vec<u8>>>) {
        if files.is_empty() {
            return;
        }
        let mut state = self.lock();
        for (rel, bytes) in base {
            state.patch_base.entry(rel).or_insert(bytes);
        }
        state
            .worker_patches
            .insert(worker_id.to_owned(), crate::tools::graph::patch::Patch { id: worker_id.to_owned(), deps: Default::default(), files });
    }

    /// Reset per-round state before starting a new `LoopUntil` round: clears
    /// worker patches for `p-ddmin` localization plus any retry counts,
    /// parallel join blocks/progress, and partial `WaitForAll` rounds belonging
    /// to nodes inside `loop_path`'s body (without touching sibling branches
    /// outside the loop or the loop's own `rounds` / `loop_totals` counters).
    pub(super) fn reset_loop_round(&self, loop_path: &NodePath) {
        let (body_nodes, swarm_prefixes, retry_wires) = loop_body_scope(&self.compiled.flow, loop_path);
        let in_body = |path: &NodePath| body_nodes.contains(path) || swarm_prefixes.iter().any(|prefix| path.starts_with(prefix.as_str()));
        let mut state = self.lock();
        state.patch_base.clear();
        state.worker_patches.clear();
        state
            .retries
            .retain(|wire, _| !retry_wires.contains(wire) && !swarm_prefixes.iter().any(|prefix| wire.starts_with(prefix.as_str())));
        state.exec_join_blocked.retain(|(node, _), _| !in_body(node));
        state.exec_joins.retain(|(node, _), _| !in_body(node));
        state.exec_join_merges.retain(|(node, _), _| !in_body(node));
        state.joins.retain(|node, _| !in_body(node));
    }

    /// Run zero-token `p-ddmin` localization over merged parallel worker patches when
    /// a `RunTests` or `Build` node fails after >= 2 isolated workers merged.
    pub(crate) fn localize_test_failure(&self, node: &NodePath, cwd: &Path, kind: &NodeKind, abort: &AbortSignal) -> Option<String> {
        if !super::localize::pddmin_enabled() || abort.is_aborted() || self.abort.is_aborted() {
            return None;
        }
        let (base, patches) = {
            let state = self.lock();
            if state.worker_patches.len() < 2 {
                return None;
            }
            (state.patch_base.clone(), state.worker_patches.values().cloned().collect::<Vec<_>>())
        };
        let command = match kind {
            NodeKind::RunTests { command: Some(cmd), .. } if !cmd.trim().is_empty() => cmd.trim().to_owned(),
            NodeKind::RunTests { filter, .. } if cwd.join("Cargo.toml").exists() => match filter.as_deref().map(str::trim) {
                Some(f) if !f.is_empty() => format!("cargo test {f}"),
                _ => "cargo test".to_owned(),
            },
            NodeKind::Build { check_only, .. } if cwd.join("Cargo.toml").exists() => {
                if *check_only {
                    "cargo check".to_owned()
                } else {
                    "cargo build".to_owned()
                }
            }
            _ => return None,
        };
        let res =
            super::localize::localize_in_temp_workspace(cwd, base, patches, &command, 12, super::localize::DEFAULT_PROBE_TIMEOUT, abort)?;
        super::trace::emit_pddmin(Some(node), &res.culprits, res.probes, res.total_workers, res.elapsed_ms);
        Some(res.diagnostic_block)
    }

    /// The entry agent's next instruction from a retry back-edge, once.
    pub fn take_entry_retry(&self) -> Option<String> {
        self.lock().entry_retry.take()
    }

    /// Work reaches `hop.to`'s `task`: kept, and it starts the node when its
    /// `start` has no forward (non-retry) wire.
    fn give_work(&self, hop: &Hop, payload: &Payload) {
        self.give_work_with_ticket(hop, payload, None);
    }

    fn give_work_with_ticket(&self, hop: &Hop, payload: &Payload, ticket: Option<LaneMergeTicket>) {
        self.pulse(hop, Pulse::Token, "task".to_owned(), payload);
        self.lock().work.insert(hop.to.clone(), payload.clone());
        let Some(node) = self.node(&hop.to) else { return };
        let starts = matches!(node.kind, NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } | NodeKind::Parallel { .. });
        if !starts || self.start_wired(&hop.to) {
            return;
        }
        if Some(&hop.to) == self.compiled.entry.as_ref() {
            self.entry_arrive(&hop.to, payload.clone());
        } else {
            self.activate_with_ticket(hop.to.clone(), "task".to_owned(), payload.clone(), ticket);
        }
    }

    /// A result reaches a data input.
    fn deliver(&self, hop: &Hop, payload: &Payload) {
        self.pulse(hop, Pulse::Result, self.result_label(payload), payload);
        self.lock().data.entry((hop.to.clone(), hop.port.clone())).or_default().push(payload.clone());
        let Some(node) = self.node(&hop.to) else { return };
        if let NodeKind::WaitForAll { .. } = node.kind {
            self.join(&hop.to, &hop.port, payload);
        }
    }

    /// Wait for all: one more input arrived this round, stored strictly by its
    /// canonical lane index (`0..N-1` matching declared port order `a`, `b`, ...).
    fn join(&self, node: &NodePath, port: &str, payload: &Payload) {
        let wired = self.wired_lanes(node);
        let Some(slot_idx) = wired.iter().position(|lane| lane == port) else {
            return;
        };
        let complete = {
            let mut state = self.lock();
            state.reached.insert(node.clone());
            let round = state.joins.entry(node.clone()).or_default();
            round.slots.insert(slot_idx, payload.clone());
            let arrived = (0..wired.len()).filter(|idx| round.slots.contains_key(idx)).count();
            if arrived >= wired.len() {
                let mut taken = std::mem::take(round);
                let all: Vec<Payload> = (0..wired.len()).filter_map(|idx| taken.slots.remove(&idx)).collect();
                Ok(all)
            } else {
                Err(arrived)
            }
        };
        match complete {
            Ok(all) => self.finish_wait_for_all(node, &wired, &all),
            Err(arrived) => self.set_node(node, NodeState::Waiting, Some(format!("{arrived} of {} arrived", wired.len()))),
        }
    }

    /// Assemble the canonical `WaitForAll` output once all `0..N-1` lanes have
    /// arrived, routing isolated merge conflicts deterministically when present.
    fn finish_wait_for_all(&self, node: &NodePath, wired: &[String], all: &[Payload]) {
        let has_merge_conflict = all.iter().any(|payload| payload.merge.as_ref().is_some_and(|m| m.status.is_conflict_or_blocking()));
        if !has_merge_conflict {
            let joined = self.joined(node, all);
            self.set_node(node, NodeState::Done, Some(format!("{} of {} arrived", all.len(), wired.len())));
            self.fire(node, "all", &joined);
            self.fire(node, "then", &joined);
            return;
        }
        let (conflict_payload, reason) = self.conflict_payload_for_join(node, wired, all);
        // 1. Explicit `WaitForAll.conflict` port wired: route conflict payload
        //    there and do NOT fire the happy-path `then` port.
        if !self.hops(node, "conflict").is_empty() {
            self.set_node(node, NodeState::Done, Some(format!("{} of {} arrived · conflict", all.len(), wired.len())));
            self.fire(node, "all", &conflict_payload);
            self.fire(node, "conflict", &conflict_payload);
            return;
        }
        // 2. Downstream `Branch(Condition::Passed)` (or `Field("status")`) wired
        //    on `then`: pass `ok = Some(false)` so `Branch.no` handles it cleanly.
        let then_hops = self.ordered(self.hops(node, "then"));
        let is_conflict_branch = |hop: &Hop| -> bool {
            hop.kind == WireKind::RunsNext
                && self.is_conflict_handler(&hop.to)
                && !self.node(&hop.to).is_some_and(|t| matches!(t.kind, NodeKind::ReportToYou(_)))
        };
        if then_hops.iter().any(is_conflict_branch) {
            let has_branch_handler =
                then_hops.iter().filter(|hop| is_conflict_branch(hop)).any(|hop| match self.node(&hop.to).map(|target| &target.kind) {
                    Some(NodeKind::Branch { condition: dove_flow::Condition::Passed }) => !self.hops(&hop.to, "no").is_empty(),
                    Some(NodeKind::Branch { .. }) => !self.hops(&hop.to, "yes").is_empty() || !self.hops(&hop.to, "no").is_empty(),
                    _ => false,
                });
            self.set_node(node, NodeState::Done, Some(format!("{} of {} arrived · conflict", all.len(), wired.len())));
            self.fire(node, "all", &conflict_payload);
            for hop in then_hops {
                if is_conflict_branch(&hop) || self.node(&hop.to).is_some_and(|target| matches!(target.kind, NodeKind::ReportToYou(_))) {
                    self.pulse(&hop, Pulse::Token, self.token_label(node, "then", &conflict_payload), &conflict_payload);
                    self.next(&hop, &conflict_payload);
                }
            }
            if !has_branch_handler {
                self.fail(format!("{}: {reason}", self.title(node)));
            }
            return;
        }
        // 3. No conflict handler wired: halt unsafe downstream mutating/publish
        //    nodes cleanly instead of running them on conflicted repository state.
        self.set_node(node, NodeState::Failed(reason.as_str().into()), None);
        self.fail(format!("{}: {reason}", self.title(node)));
        for hop in self.hops(node, "all") {
            if self.node(&hop.to).is_some_and(|target| matches!(target.kind, NodeKind::ReportToYou(_))) {
                self.deliver(&hop, &conflict_payload);
            }
        }
    }

    /// Results joined strictly in canonical lane order `0..N-1`: their texts
    /// under their sources, their structured data as an array, and deduplicated
    /// files in canonical lane order.
    fn joined(&self, node: &NodePath, all: &[Payload]) -> Payload {
        let mut text = String::new();
        for payload in all {
            let from = payload.from.as_ref().map_or_else(|| "result".to_owned(), |from| self.title(from));
            text.push_str(&format!("## {from}\n{}\n\n", payload.text.trim()));
        }
        let data = all.iter().map(|payload| payload.data.clone().unwrap_or_else(|| Json::String(payload.text.clone()))).collect();
        Payload {
            from: Some(node.clone()),
            text: text.trim_end().to_owned(),
            data: Some(Json::Array(data)),
            files: canonical_files(all),
            ok: Some(all.iter().all(|payload| payload.ok != Some(false))),
            merge: None,
            conflict: false,
        }
    }

    /// Build a deterministic structured conflict payload in canonical lane order
    /// `0..N-1` for a `WaitForAll` join whose isolated lanes hit a conflict/held/failed merge.
    fn conflict_payload_for_join(&self, node: &NodePath, wired: &[String], all: &[Payload]) -> (Payload, String) {
        let joined = self.joined(node, all);
        let mut entries: Vec<(usize, String, LaneMergeOutcome)> = Vec::new();
        for (slot_idx, (port, payload)) in wired.iter().zip(all.iter()).enumerate() {
            if let Some(outcome) = &payload.merge {
                entries.push((slot_idx, port.clone(), outcome.clone()));
            }
        }
        entries.sort_by_key(|(slot_idx, _, outcome)| (outcome.lane_index, *slot_idx));
        let results_json = match joined.data {
            Some(Json::Array(items)) => items,
            _ => Vec::new(),
        };
        let (data, summary, reason) = build_conflict_json_and_summary(&entries, Some(&results_json));
        let text = if joined.text.is_empty() { summary } else { format!("{summary}\n\n{}", joined.text) };
        let payload =
            Payload { from: Some(node.clone()), text, data: Some(data), files: joined.files, ok: Some(false), merge: None, conflict: true };
        (payload, reason)
    }

    fn conflict_payload_from_merges(&self, node: &NodePath, merges: &[LaneMergeOutcome], fallback: &Payload) -> (Payload, String) {
        let mut entries: Vec<(usize, String, LaneMergeOutcome)> = merges
            .iter()
            .enumerate()
            .map(|(i, outcome)| (i, dove_flow::ports::lane(outcome.lane_index.min(25) as u8), outcome.clone()))
            .collect();
        entries.sort_by_key(|(i, _, outcome)| (outcome.lane_index, *i));
        let (data, summary, reason) = build_conflict_json_and_summary(&entries, None);
        let text = if fallback.text.trim().is_empty() { summary } else { format!("{summary}\n\n{}", fallback.text.trim()) };
        let payload = Payload {
            from: Some(node.clone()),
            text,
            data: Some(data),
            files: fallback.files.clone(),
            ok: Some(false),
            merge: None,
            conflict: true,
        };
        (payload, reason)
    }

    /// Run `node` from its input `port` on a thread of its own; its outputs
    /// fire when it ends.
    fn activate(&self, node: NodePath, port: String, payload: Payload) {
        self.activate_with_ticket(node, port, payload, None);
    }

    fn activate_with_ticket(&self, node: NodePath, port: String, payload: Payload, ticket: Option<LaneMergeTicket>) {
        self.enter(&node);
        self.spawn_entered_with_ticket(node, port, payload, ticket);
    }

    fn defer_activate(&self, deferred: &mut Vec<DeferredAction>, from: NodePath, node: NodePath, port: String, payload: Payload) {
        self.enter(&node);
        deferred.push(DeferredAction::Activate { from, node, port, payload });
    }

    fn defer_deliver(&self, deferred: &mut Vec<DeferredAction>, from: NodePath, hop: Hop, payload: Payload) {
        if let Some(existing) = deferred.iter_mut().find_map(|action| match action {
            DeferredAction::DeliverResult { hop: old, payload: old_payload, .. } if old.wire == hop.wire => Some(old_payload),
            _ => None,
        }) {
            *existing = payload;
            return;
        }
        self.enter(&hop.to);
        deferred.push(DeferredAction::DeliverResult { from, hop, payload });
    }

    /// Execute one deferred post-merge action after a clean merge. Returns
    /// `true` when the action took a retry back-edge so callers skip any
    /// remaining deferred actions from the superseded attempt.
    fn run_deferred_clean(&self, action: DeferredAction) -> bool {
        match action {
            DeferredAction::DeliverResult { hop, payload, .. } => {
                self.deliver(&hop, &payload);
                self.leave(&hop.to);
                false
            }
            DeferredAction::GiveWork { hop, payload, .. } => {
                self.give_work(&hop, &payload);
                self.leave(&hop.to);
                false
            }
            DeferredAction::Activate { node, port, payload, .. } => {
                self.spawn_entered_with_ticket(node, port, payload, None);
                false
            }
            DeferredAction::RunsNext { from, port, hop, payload, sync_tool } => {
                let is_entry = Some(&hop.to) == self.compiled.entry.as_ref();
                if is_entry || hop.retry.is_some() {
                    self.pulse(&hop, Pulse::Token, self.token_label(&from, &port, &payload), &payload);
                    let retried = self.next(&hop, &payload);
                    self.leave(&hop.to);
                    return retried;
                }
                match self.check_join_status(&hop, &payload) {
                    JoinCheck::Blocked => {
                        self.leave(&hop.to);
                        false
                    }
                    JoinCheck::Waiting => {
                        self.pulse(&hop, Pulse::Token, self.token_label(&from, &port, &payload), &payload);
                        self.leave(&hop.to);
                        false
                    }
                    JoinCheck::NotAJoin => self.run_deferred_runs_next(&from, &port, hop, payload, sync_tool),
                    JoinCheck::Ready(merges) => {
                        let Some(routed) = self.route_exec_join_conflicts(&hop.to, &merges, &payload) else {
                            self.leave(&hop.to);
                            return false;
                        };
                        if self.node(&hop.to).is_some_and(|n| matches!(n.kind, NodeKind::Branch { .. })) {
                            self.lock().data.entry((hop.to.clone(), "value".to_owned())).or_default().push(routed.clone());
                        }
                        self.run_deferred_runs_next(&from, &port, hop, routed, sync_tool)
                    }
                }
            }
        }
    }

    fn run_deferred_runs_next(&self, from: &NodePath, port: &str, hop: Hop, payload: Payload, sync_tool: bool) -> bool {
        self.pulse(&hop, Pulse::Token, self.token_label(from, port, &payload), &payload);
        if sync_tool {
            let cwd = self.cx.cwd.clone();
            let ran = catch_unwind(AssertUnwindSafe(|| {
                for (out, payload) in self.exec(&hop.to, &hop.port, &payload, &cwd, &self.abort) {
                    if self.fire(&hop.to, &out, &payload) {
                        return true;
                    }
                }
                false
            }));
            let retried = match ran {
                Ok(retried) => retried,
                Err(_) => {
                    self.set_node(&hop.to, NodeState::Failed("crashed".into()), None);
                    self.fail(format!("{} crashed", self.title(&hop.to)));
                    false
                }
            };
            self.leave(&hop.to);
            retried
        } else {
            self.spawn_entered_with_ticket(hop.to, hop.port, payload, None);
            false
        }
    }

    /// Halt one deferred post-merge action because the upstream isolated worker
    /// did not merge cleanly (`Conflict`, `Held`, `Failed`, or `Unmerged`).
    fn halt_deferred_blocked(
        &self,
        action: DeferredAction,
        reason: &str,
        effective_merge: &Option<LaneMergeOutcome>,
        has_wait_for_all_or_exec: bool,
        failed_sources: &mut HashSet<NodePath>,
    ) {
        match action {
            DeferredAction::DeliverResult { from, hop, payload } => {
                let payload = payload.with_merge(effective_merge.clone());
                self.deliver(&hop, &payload);
                if !has_wait_for_all_or_exec && failed_sources.insert(from.clone()) {
                    self.fail(format!("{}: {reason}", self.title(&from)));
                }
                self.leave(&hop.to);
            }
            DeferredAction::RunsNext { from, port, hop, payload, .. } => {
                let payload_with_merge = payload.with_merge(effective_merge.clone());
                if self.is_conflict_handler(&hop.to) {
                    if !self.is_exec_join(&hop) {
                        let merges: Vec<LaneMergeOutcome> = effective_merge.iter().cloned().collect();
                        let (conflict_payload, _) = self.conflict_payload_from_merges(&hop.to, &merges, &payload_with_merge);
                        if self.node(&hop.to).is_some_and(|n| matches!(n.kind, NodeKind::Branch { .. })) {
                            self.lock().data.entry((hop.to.clone(), "value".to_owned())).or_default().push(conflict_payload.clone());
                        }
                        self.pulse(&hop, Pulse::Token, self.token_label(&from, &port, &conflict_payload), &conflict_payload);
                        self.spawn_entered_with_ticket(hop.to, hop.port, conflict_payload, None);
                        return;
                    }
                    match self.check_join_status(&hop, &payload_with_merge) {
                        JoinCheck::Waiting => {
                            self.pulse(&hop, Pulse::Token, self.token_label(&from, &port, &payload_with_merge), &payload_with_merge);
                            self.leave(&hop.to);
                        }
                        JoinCheck::Ready(merges) => {
                            if let Some(routed) = self.route_exec_join_conflicts(&hop.to, &merges, &payload_with_merge) {
                                if self.node(&hop.to).is_some_and(|n| matches!(n.kind, NodeKind::Branch { .. })) {
                                    self.lock().data.entry((hop.to.clone(), "value".to_owned())).or_default().push(routed.clone());
                                }
                                self.pulse(&hop, Pulse::Token, self.token_label(&from, &port, &routed), &routed);
                                self.spawn_entered_with_ticket(hop.to, hop.port, routed, None);
                            } else {
                                self.leave(&hop.to);
                            }
                        }
                        JoinCheck::NotAJoin | JoinCheck::Blocked => {
                            self.leave(&hop.to);
                        }
                    }
                    return;
                }
                self.block_exec_join(&hop, &from, reason);
                if failed_sources.insert(from.clone()) {
                    self.fail(format!("{}: {reason}", self.title(&from)));
                }
                self.leave(&hop.to);
            }
            DeferredAction::GiveWork { from, hop, .. } => {
                if failed_sources.insert(from.clone()) {
                    self.fail(format!("{}: {reason}", self.title(&from)));
                }
                self.leave(&hop.to);
            }
            DeferredAction::Activate { from, node, .. } => {
                if failed_sources.insert(from.clone()) {
                    self.fail(format!("{}: {reason}", self.title(&from)));
                }
                self.leave(&node);
            }
        }
    }

    fn spawn_entered_with_ticket(&self, node: NodePath, port: String, payload: Payload, ticket: Option<LaneMergeTicket>) {
        let run = self.arc();
        let at = node.clone();
        let is_queued_swarm = port == "queued";
        let spawned = thread::Builder::new().name("dove-flow-node".into()).spawn(move || {
            let cwd = run.cx.cwd.clone();
            let ran = catch_unwind(AssertUnwindSafe(|| {
                for (out, payload) in run.exec_with_ticket(&node, &port, &payload, &cwd, &run.abort, ticket) {
                    if run.fire(&node, &out, &payload) {
                        break;
                    }
                }
            }));
            if ran.is_err() {
                run.set_node(&node, NodeState::Failed("crashed".into()), None);
                run.fail(format!("{} crashed", run.title(&node)));
            }
            run.leave(&node);
        });
        if let Err(error) = spawned {
            if is_queued_swarm {
                let mut state = self.lock();
                if let Some(sw) = state.swarms.get_mut(&at)
                    && sw.phase == SwarmPhase::Launching
                {
                    sw.phase = SwarmPhase::Idle;
                }
            }
            self.fail(format!("can't run {}: {error}", self.title(&at)));
            self.leave(&at);
        }
    }

    /// Run one node from its input `port` (in `cwd`), returning the outputs
    /// that fire.
    pub(super) fn exec(&self, path: &NodePath, port: &str, payload: &Payload, cwd: &Path, abort: &AbortSignal) -> Vec<(String, Payload)> {
        self.exec_with_ticket(path, port, payload, cwd, abort, None)
    }

    fn exec_with_ticket(
        &self,
        path: &NodePath,
        port: &str,
        payload: &Payload,
        cwd: &Path,
        abort: &AbortSignal,
        ticket: Option<LaneMergeTicket>,
    ) -> Vec<(String, Payload)> {
        let Some(node) = self.node(path) else { return Vec::new() };
        self.lock().reached.insert(path.clone());
        if node.off {
            // Turned off: what came in goes straight on, nothing else happens.
            // A loop runs its body once: `body` on the way in, `done` when
            // it comes back.
            self.set_node(path, NodeState::Done, Some("turned off".into()));
            let through = Payload { from: Some(path.clone()), ..payload.clone() };
            let ports: &[&str] = match node.kind {
                NodeKind::LoopUntil { .. } if port == "again" => &["done"],
                NodeKind::LoopUntil { .. } => &["body"],
                _ => &["then", "yes", "approved", "body"],
            };
            return ports.iter().map(|port| ((*port).to_owned(), through.clone())).collect();
        }
        match &node.kind {
            NodeKind::Agent(_) | NodeKind::TeamLead(_) => {
                if Some(path) == self.compiled.entry.as_ref() {
                    self.entry_arrive(path, payload.clone());
                } else {
                    self.run_agent(path, port, payload, ticket);
                }
                Vec::new()
            }
            NodeKind::Swarm { .. } => {
                self.start_swarm(path, port, payload);
                Vec::new()
            }
            NodeKind::SwarmOutput { .. } => {
                if port == "done" {
                    let (prefix, _) = split(path);
                    self.complete_swarm(&prefix.trim_end_matches('/').into());
                }
                Vec::new()
            }
            NodeKind::Parallel { lanes } => {
                let work = self.lock().work.get(path).cloned().unwrap_or_else(|| payload.clone());
                self.set_node(path, NodeState::Done, None);
                let work = Payload { from: Some(path.clone()), ..work };
                self.fire_parallel(path, *lanes, &work);
                Vec::new()
            }
            NodeKind::Branch { condition } => control::branch(self, path, condition, payload, abort),
            NodeKind::LoopUntil { condition, max_rounds } => control::loop_until(self, path, port, condition, *max_rounds, payload, abort),
            NodeKind::AskMeFirst { .. } => control::ask_me_first(self, path, &node.kind, payload, abort),
            NodeKind::RunCommand { .. }
            | NodeKind::RunTests { .. }
            | NodeKind::Build { .. }
            | NodeKind::OpenPullRequest { .. }
            | NodeKind::Commit { .. }
            | NodeKind::McpTool { .. } => tool_nodes::run(self, path, &node.kind, payload, cwd, abort),
            NodeKind::ReportToYou(_) => {
                self.lock().reported = true;
                self.set_node(path, NodeState::Waiting, Some("reports when the run ends".into()));
                Vec::new()
            }
            NodeKind::WaitForAll { .. }
            | NodeKind::SwarmInput
            | NodeKind::OnPrompt
            | NodeKind::OnPrComment { .. }
            | NodeKind::OnFileSave { .. }
            | NodeKind::OnSchedule { .. }
            | NodeKind::OnMerge { .. }
            | NodeKind::OnIssue { .. }
            | NodeKind::OnPullRequest { .. } => Vec::new(),
        }
    }

    /// An agent node the flow runs (not one a parent delegates to): one copy
    /// through the run's spawner, its continuation included.
    fn run_agent(&self, path: &NodePath, port: &str, payload: &Payload, ticket: Option<LaneMergeTicket>) {
        let Some(spawner) = self.spawner.get() else {
            let reason = if self.compiled.max_depth() == 0 {
                "max nesting depth is 0, so this flow can't start nested agents"
            } else {
                "the run has no spawner"
            };
            self.set_node(path, NodeState::Failed(reason.into()), None);
            self.fail(format!("{}: {reason}", self.title(path)));
            return;
        };
        let mut task = self.agent_task(path, payload);
        if port == "retry" {
            task = format!("{task}\n\n{}", payload.text);
        }
        self.lock().flow_started.insert(path.clone());
        let result = spawner.run_node_with_merge(path, task, "", &self.abort, ticket);
        let continued = self.lock().continued.remove(&result.id);
        if continued || self.lock().sent_back.remove(path) {
            return;
        }
        // It never got as far as its continuation (it couldn't start, or it
        // failed): its result goes on here.
        if result.exit_code == 0 {
            let payload = Payload::from_result(path, &result);
            self.fire(path, "result", &payload);
            self.fire(path, "then", &payload);
        } else {
            self.set_node(path, NodeState::Failed(first_line(&result.output, "failed").as_str().into()), None);
            self.fail(format!("{}: {}", self.title(path), first_line(&result.output, "failed")));
        }
    }

    /// What a copy of `path` is asked to do: the latest work handed to it
    /// (else the run's), then what reached its `inputs`.
    pub(super) fn agent_task(&self, path: &NodePath, payload: &Payload) -> String {
        self.agent_task_with(path, payload, None)
    }

    fn agent_task_with(
        &self,
        path: &NodePath,
        payload: &Payload,
        local_data: Option<&HashMap<(NodePath, String), Vec<Payload>>>,
    ) -> String {
        let state = self.lock();
        let work = state.work.get(path).map(|work| work.text.clone());
        let work = work.unwrap_or_else(|| {
            // Started by a token: the run's work, unless the token carries a
            // trigger's or a Parallel's own.
            match payload.from.as_ref().and_then(|from| self.node(from)) {
                Some(Node { kind: NodeKind::Parallel { .. } | NodeKind::SwarmInput, .. }) => payload.text.clone(),
                _ => self.payload.text.clone(),
            }
        });
        let inputs = self.inputs_block_with(&state, Some(path), local_data);
        let inputs_has_conflict =
            state.data.get(&(path.clone(), "inputs".to_owned())).is_some_and(|list| list.iter().any(|item| item.conflict))
                || local_data
                    .and_then(|map| map.get(&(path.clone(), "inputs".to_owned())))
                    .is_some_and(|list| list.iter().any(|item| item.conflict));
        let sees = self.node(path).and_then(|node| node.kind.agent()).is_some_and(|agent| agent.sees_conversation);
        let work = if sees && !self.cx.conversation.trim().is_empty() {
            format!("# The conversation so far\n\n{}\n\n# Your task\n\n{work}", self.cx.conversation.trim())
        } else {
            work
        };
        // "Members get: Also the request": a member reads what the team node got.
        let work = match self.team_of(path) {
            Some((team, swarm)) if swarm.members_get_request && self.is_member(path) => match state.work.get(&team) {
                Some(request) => format!("# The request the team got\n\n{}\n\n# Your task\n\n{work}", request.text.trim()),
                None => work,
            },
            _ => work,
        };
        let mut out = if inputs.is_empty() { work } else { format!("{work}\n\n{inputs}") };
        // If triggered via a conflict route (`WaitForAll.conflict` or `Branch.no`)
        // without `WaitForAll.all` already wired into `inputs`, include the
        // structured conflict context directly so conflict resolvers always see it.
        if payload.conflict && !inputs_has_conflict && !payload.text.trim().is_empty() {
            out.push_str(&format!("\n\n# Conflict context\n\n{}", payload.text.trim()));
        }
        out
    }

    /// The team `path` is in: its team node's path and definition.
    fn team_of(&self, path: &str) -> Option<(NodePath, &dove_flow::Swarm)> {
        let (prefix, _) = split(path);
        let team = prefix.trim_end_matches('/');
        if team.is_empty() {
            return None;
        }
        let NodeKind::Swarm { swarm } = &self.node(team)?.kind else { return None };
        Some((team.into(), self.compiled.flow.swarms.get(swarm)?))
    }

    /// A team member: an agent inside a team that another one (the Lead) asks.
    fn is_member(&self, path: &str) -> bool {
        let (prefix, id) = split(path);
        graph_at(&self.compiled.flow, prefix)
            .is_some_and(|graph| graph.wires.iter().any(|wire| wire.to.node.as_str() == id && wire.from.port.as_str() == "hands"))
    }

    // ===== swarms =====

    /// Clear per-activation state for nodes and wires inside a swarm scope
    /// (`prefix` ends with `/`) right before a new activation begins on an idle
    /// swarm, without touching cumulative run counters (`copies`, `spend`,
    /// `tokens`, `asked`, `loop_totals`, `reached`).
    fn reset_swarm_scope_locked(state: &mut State, prefix: &str) {
        state.data.retain(|(node, _), _| !node.starts_with(prefix));
        state.work.retain(|node, _| !node.starts_with(prefix));
        state.joins.retain(|node, _| !node.starts_with(prefix));
        state.rounds.retain(|node, _| !node.starts_with(prefix));
        state.retries.retain(|wire, _| !wire.starts_with(prefix));
        state.sent_back.retain(|node| !node.starts_with(prefix));
        state.exec_joins.retain(|(node, _), _| !node.starts_with(prefix));
        state.exec_join_blocked.retain(|(node, _), _| !node.starts_with(prefix));
        state.exec_join_merges.retain(|(node, _), _| !node.starts_with(prefix));
    }

    /// A swarm starts: its Swarm input hands the work on inside its scope.
    /// Concurrent activations targeting the same swarm are serialized in FIFO
    /// order so inner scope state and completion tokens never collide or drop.
    fn start_swarm(&self, path: &NodePath, port: &str, payload: &Payload) {
        let prefix = format!("{path}/");
        let work = {
            let mut state = self.lock();
            let work = match port {
                "task" | "queued" => payload.clone(),
                _ => state.work.get(path).cloned().unwrap_or_else(|| payload.clone()),
            };
            let scope_active = state.scopes.get(&prefix).copied().unwrap_or(0) > 0;
            let phase = state.swarms.get(path).map_or(SwarmPhase::Idle, |sw| sw.phase);
            if port == "queued" {
                if phase != SwarmPhase::Launching || scope_active {
                    state.swarms.entry(path.clone()).or_default().queued.push_front(work);
                    return;
                }
            } else if phase != SwarmPhase::Idle || scope_active {
                state.swarms.entry(path.clone()).or_default().queued.push_back(work);
                return;
            }
            state.swarms.entry(path.clone()).or_default().phase = SwarmPhase::Open;
            state.work.insert(path.clone(), work.clone());
            Self::reset_swarm_scope_locked(&mut state, &prefix);
            work
        };
        self.set_node(path, NodeState::Running, None);
        let input = graph_at(&self.compiled.flow, &prefix)
            .and_then(|graph| graph.nodes.iter().find(|node| matches!(node.kind, NodeKind::SwarmInput)))
            .map(|node| NodePath::from(format!("{prefix}{}", node.id)));
        let Some(input) = input else {
            self.fail(format!("{} has no Swarm input", self.title(path)));
            self.complete_swarm(path);
            return;
        };
        self.enter(&input);
        self.lock().reached.insert(input.clone());
        self.set_node(&input, NodeState::Done, None);
        let work = Payload { from: Some(input.clone()), ..work };
        self.fire(&input, "task", &work);
        self.fire(&input, "then", &work);
        self.leave(&input);
    }

    /// Start the next queued activation for `path` once its scope is idle.
    fn maybe_start_queued_swarm(&self, path: &NodePath) {
        let next = {
            let prefix = format!("{path}/");
            let mut state = self.lock();
            if self.abort.is_aborted() || self.budget.stopped() {
                if let Some(sw) = state.swarms.get_mut(path) {
                    sw.queued.clear();
                }
                return;
            }
            let scope_idle = state.scopes.get(&prefix).copied().unwrap_or(0) == 0;
            let Some(sw) = state.swarms.get_mut(path) else { return };
            if scope_idle && sw.phase == SwarmPhase::Idle {
                let work = sw.queued.pop_front();
                if work.is_some() {
                    sw.phase = SwarmPhase::Launching;
                }
                work
            } else {
                None
            }
        };
        if let Some(work) = next {
            self.activate(path.clone(), "queued".to_owned(), work);
        }
    }

    /// The swarm is done (its Swarm output's `done`, or its scope ran dry):
    /// its outputs are consumed and sent out, then its `then`, then any queued
    /// concurrent activation starts once the scope is idle.
    fn complete_swarm(&self, path: &NodePath) {
        let prefix = format!("{path}/");
        let output_specs: Vec<(NodePath, Vec<String>)> = graph_at(&self.compiled.flow, &prefix)
            .map(|graph| {
                graph
                    .nodes
                    .iter()
                    .filter_map(|node| match &node.kind {
                        NodeKind::SwarmOutput { outputs } => Some((format!("{prefix}{}", node.id).into(), outputs.clone())),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (detail, taken_outputs) = {
            let mut state = self.lock();
            let Some(sw) = state.swarms.get_mut(path) else { return };
            if sw.phase != SwarmPhase::Open {
                return;
            }
            sw.phase = SwarmPhase::Completing;
            let detail = Self::swarm_detail_locked(&state, &prefix);
            let mut taken = Vec::with_capacity(output_specs.len());
            for (output, names) in output_specs {
                let mut ports = Vec::with_capacity(names.len());
                for name in names {
                    let mut arrived = state.data.remove(&(output.clone(), name.clone())).unwrap_or_default();
                    arrived.sort_by_key(|payload| self.result_wire_order(&output, &name, payload.from.as_ref()));
                    ports.push((name, arrived));
                }
                taken.push((output, ports));
            }
            (detail, taken)
        };
        struct FinishSwarm<'a> {
            run: &'a FlowRun,
            path: &'a NodePath,
        }
        impl Drop for FinishSwarm<'_> {
            fn drop(&mut self) {
                {
                    let mut state = self.run.lock();
                    if let Some(sw) = state.swarms.get_mut(self.path)
                        && sw.phase == SwarmPhase::Completing
                    {
                        sw.phase = SwarmPhase::Idle;
                    }
                }
                if !std::thread::panicking() {
                    self.run.maybe_start_queued_swarm(self.path);
                }
            }
        }
        let _finish = FinishSwarm { run: self, path };

        self.set_node(path, NodeState::Done, detail);
        let mut last = Payload { from: Some(path.clone()), ok: Some(true), ..Payload::default() };
        for (output, ports) in taken_outputs {
            self.set_node(&output, NodeState::Done, None);
            for (name, arrived) in ports {
                let mut joined = self.joined(path, &arrived);
                joined.from = Some(path.clone());
                self.fire(path, &name, &joined);
                last = joined;
            }
        }
        self.fire(path, "then", &last);
    }

    /// "9 of 12 done · $0.31" for a swarm.
    fn swarm_detail_locked(state: &State, prefix: &str) -> Option<String> {
        let (done, total) = state
            .copies
            .iter()
            .filter(|(node, _)| node.starts_with(prefix))
            .fold((0, 0), |(done, total), (_, copies)| (done + copies.done + copies.failed, total + copies.started));
        let spent: f64 =
            state.spend.iter().filter(|(node, _)| node.as_ref().is_some_and(|node| node.starts_with(prefix))).map(|(_, usd)| usd).sum();
        (total > 0).then(|| format!("{done} of {total} done · {}", super::budget::usd(spent)))
    }

    // ===== bookkeeping =====

    /// An activation (or a continuation) begins at `path`.
    fn enter(&self, path: &str) {
        let mut state = self.lock();
        state.active += 1;
        for scope in scopes_of(path) {
            *state.scopes.entry(scope).or_default() += 1;
        }
    }

    /// It ended: release enclosing swarm scopes innermost-first so completing
    /// an inner swarm can spawn work in its parent swarm before the parent
    /// scope's refcount is released; then settle once nothing runs.
    fn leave(&self, path: &str) {
        for scope in scopes_of(path).into_iter().rev() {
            let drained = {
                let mut state = self.lock();
                let count = state.scopes.entry(scope.clone()).or_default();
                *count = count.saturating_sub(1);
                *count == 0
            };
            if drained {
                let swarm = NodePath::from(scope.trim_end_matches('/'));
                self.complete_swarm(&swarm);
                self.maybe_start_queued_swarm(&swarm);
            }
        }
        {
            let mut state = self.lock();
            state.active = state.active.saturating_sub(1);
        }
        self.maybe_settle();
    }

    fn maybe_settle(&self) {
        let settle = {
            let mut state = self.lock();
            let settle = state.active == 0 && !state.entry_busy && !state.settling && !state.finished;
            if settle {
                state.settling = true;
            }
            settle
        };
        if settle {
            self.settle();
        }
    }

    /// Nothing runs any more: Report to you, then `RunFinished`.
    fn settle(&self) {
        let outcome = self.outcome();
        let report = report::report(self, &outcome);
        // Nodes the run never reached.
        let unreached: Vec<NodePath> = {
            let state = self.lock();
            let mut scopes = vec![String::new()];
            scopes.extend(
                state
                    .reached
                    .iter()
                    .filter(|path| state.swarms.get(*path).is_some_and(|sw| sw.phase == SwarmPhase::Open) || self.is_swarm(path))
                    .map(|path| format!("{path}/")),
            );
            scopes
                .iter()
                .filter_map(|prefix| graph_at(&self.compiled.flow, prefix).map(|graph| (prefix, graph)))
                .flat_map(|(prefix, graph)| {
                    graph
                        .nodes
                        .iter()
                        .filter(|node| !node.kind.is_trigger() && !matches!(node.kind, NodeKind::SwarmInput))
                        .map(move |node| NodePath::from(format!("{prefix}{}", node.id)))
                })
                .filter(|path| !state.reached.contains(path) && !state.nodes.contains_key(path))
                .collect()
        };
        for path in unreached {
            let why = self
                .idle_steps()
                .into_iter()
                .find(|step| step.after.contains(&*path))
                .map(|step| format!("{} had nothing to do", self.title(&step.node)))
                .or_else(|| self.not_handed_work(&path));
            self.set_node(&path, NodeState::Skipped, why);
        }
        self.flush_spend(true);
        let cost = self.budget.spent();
        let saved = (now_ms(), outcome_name(&outcome), cost);
        let session = {
            let mut state = self.lock();
            state.report = Some(report);
            state.saved_end = Some(saved.clone());
            state.session.clone()
        };
        if session.is_some() {
            self.save_end(&saved);
        }
        if self.base.get().is_some()
            && let Some(change) = self.measure().change()
        {
            self.note_changed(change.files);
        }
        let files = self.lock().files_changed;
        self.event(FlowEvent::RunFinished {
            run: self.id.clone(),
            outcome,
            cost_usd: cost,
            duration_ms: self.started.elapsed().as_millis() as u64,
            files,
        });
        // Mark settled only after RunFinished is emitted so callers polling
        // `settled()` (e.g. deferred flow switches) cannot observe a finished
        // run or load the next flow before the first run's RunFinished goes out.
        self.lock().finished = true;
        self.unregister_repo_run();
        self.changed.notify_all();
        (self.cx.wake)();
    }

    /// Why the node at `path` never ran: in the built-in flow, its lead works
    /// alone by default and hands work out only when it pays (`subagent::policy`);
    /// in custom flows, whether a parent never delegated to it, an upstream
    /// branch took another path, or an upstream step never ran.
    fn not_handed_work(&self, path: &NodePath) -> Option<String> {
        use crate::subagent::policy;
        if self.compiled.is_builtin() {
            let node = self.compiled.flow.graph.nodes.iter().find(|node| node.id.as_str() == &**path)?;
            let NodeKind::Agent(agent) = &node.kind else { return None };
            let noted = policy::is_reviewer(&agent.role).then(|| self.lock().unreviewed.clone()).flatten();
            return Some(noted.unwrap_or_else(|| policy::not_handed_work(&agent.role)));
        }
        let (prefix, id) = split(path);
        let graph = graph_at(&self.compiled.flow, prefix)?;
        let target_node = graph.node(&dove_flow::NodeId::new(id))?;
        let title = self.title(path);
        let state = self.lock();
        let reached = |node_id: &str| state.reached.contains(&*format!("{prefix}{node_id}"));
        let failed = |node_id: &str| matches!(state.nodes.get(&*format!("{prefix}{node_id}")), Some(NodeState::Failed(_)));
        let mut delegators: Vec<String> = Vec::new();
        let mut ran_delegators: Vec<String> = Vec::new();
        let mut failed_delegators: Vec<String> = Vec::new();
        for wire in &graph.wires {
            if wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() == "hands" && wire.to.node.as_str() == id {
                let parent_path = format!("{prefix}{}", wire.from.node);
                let parent_title = self.title(&parent_path);
                if reached(wire.from.node.as_str()) {
                    if failed(wire.from.node.as_str()) {
                        if !failed_delegators.contains(&parent_title) {
                            failed_delegators.push(parent_title);
                        }
                    } else if !ran_delegators.contains(&parent_title) {
                        ran_delegators.push(parent_title);
                    }
                } else if !delegators.contains(&parent_title) {
                    delegators.push(parent_title);
                }
            }
        }
        if !ran_delegators.is_empty() {
            return Some(format!("{} finished without delegating to ‘{title}’.", ran_delegators.join(", ")));
        }
        if !failed_delegators.is_empty() {
            return Some(format!("Skipped because {} failed.", failed_delegators.join(", ")));
        }
        if !delegators.is_empty() {
            return Some(format!("Skipped because {} never ran.", delegators.join(", ")));
        }
        let incoming: Vec<&dove_flow::Wire> = graph
            .wires
            .iter()
            .filter(|wire| {
                wire.to.node.as_str() == id
                    && wire.retry.is_none()
                    && dove_flow::validate::activates(&target_node.kind, wire.to.port.as_str())
                    && (matches!(wire.kind, WireKind::RunsNext | WireKind::Results)
                        || (wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() != "hands"))
            })
            .collect();
        if let Some(branch) = incoming.iter().find(|wire| {
            wire.kind == WireKind::RunsNext
                && reached(wire.from.node.as_str())
                && graph.node(&wire.from.node).is_some_and(|node| {
                    if matches!(node.kind, NodeKind::WaitForAll { .. }) {
                        return !failed(wire.from.node.as_str())
                            && graph.wires.iter().any(|other| {
                                other.from.node == wire.from.node
                                    && other.kind == WireKind::RunsNext
                                    && other.from.port.as_str() == "conflict"
                            });
                    }
                    let is_branch = matches!(
                        node.kind,
                        NodeKind::Branch { .. }
                            | NodeKind::RunTests { .. }
                            | NodeKind::Build { .. }
                            | NodeKind::AskMeFirst { .. }
                            | NodeKind::LoopUntil { .. }
                            | NodeKind::RunCommand { .. }
                            | NodeKind::Commit { .. }
                            | NodeKind::OpenPullRequest { .. }
                            | NodeKind::McpTool { .. }
                    );
                    if !is_branch {
                        return false;
                    }
                    if !failed(wire.from.node.as_str()) {
                        return true;
                    }
                    // If the branching tool node failed, only call it "took another path"
                    // when its failure branch (`no` / `failed`) is actually wired.
                    let fail_port = if matches!(node.kind, NodeKind::RunTests { .. } | NodeKind::Build { .. }) { "no" } else { "failed" };
                    graph.wires.iter().any(|other| {
                        other.from.node == wire.from.node && other.kind == WireKind::RunsNext && other.from.port.as_str() == fail_port
                    })
                })
        }) {
            let from = self.title(&format!("{prefix}{}", branch.from.node));
            return Some(format!("Skipped because ‘{from}’ took another path."));
        }
        let mut failed_upstreams: Vec<String> = Vec::new();
        let mut unreached_upstreams: Vec<String> = Vec::new();
        for wire in &incoming {
            let name = self.title(&format!("{prefix}{}", wire.from.node));
            if failed(wire.from.node.as_str()) {
                if !failed_upstreams.contains(&name) {
                    failed_upstreams.push(name);
                }
            } else if !reached(wire.from.node.as_str()) && !unreached_upstreams.contains(&name) {
                unreached_upstreams.push(name);
            }
        }
        if !failed_upstreams.is_empty() {
            return Some(format!("Skipped because {} failed.", failed_upstreams.join(", ")));
        }
        if !unreached_upstreams.is_empty() {
            return Some(format!("Skipped because {} never ran.", unreached_upstreams.join(", ")));
        }
        if self.abort.is_aborted() || self.budget.stopped() {
            return Some("Skipped because the run was stopped.".to_owned());
        }
        if !incoming.is_empty() {
            return Some("Skipped because not all upstream steps arrived.".to_owned());
        }
        None
    }

    /// Why the reviewer didn't start on the lead's change, for its node as
    /// the run ends (`subagent::policy::not_reviewed`); whether it says
    /// something new (a lead's later turn may find the same).
    pub(crate) fn note_unreviewed(&self, why: String) -> bool {
        let mut state = self.lock();
        let new = state.unreviewed.as_deref() != Some(why.as_str());
        state.unreviewed = Some(why);
        new
    }

    /// The run measures what it changes from `base` (what the run a resume
    /// takes up began with, as `flow_run_bases` keeps it), else from the
    /// project as it is now; set once, before the run starts.
    pub(crate) fn measure_from(&self, base: Option<String>) {
        use crate::subagent::policy::Base;
        let _ = self.git_origin();
        let _ = self.base.set(base.as_deref().and_then(Base::from_text).or_else(|| Base::take(&self.cx.cwd)));
    }

    /// Repository context captured when this run began (initialized once and
    /// registered in the active-runs tracker while the run is live).
    pub(super) fn git_origin(&self) -> Option<&GitOrigin> {
        self.git_origin
            .get_or_init(|| {
                let origin = GitOrigin::take(&self.cx.cwd)?;
                if !self.settled() {
                    register_active_run(&origin.repo_root, &self.id);
                }
                Some(origin)
            })
            .as_ref()
    }

    fn unregister_repo_run(&self) {
        if let Some(Some(origin)) = self.git_origin.get() {
            unregister_active_run(&origin.repo_root, &self.id);
        }
    }

    /// Record files directly created, modified, deleted, or moved by this flow
    /// run in the shared working tree.
    pub(crate) fn record_touched_paths(&self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let Some(origin) = self.git_origin() else { return };
        let rels: Vec<String> = paths.iter().filter_map(|p| rel_to_repo(&origin.repo_root, p)).collect();
        self.record_touched_normalized(&origin.repo_root, &rels);
    }

    /// Record repository-relative file paths merged into `root` from an isolated
    /// worker belonging to this flow run.
    pub(crate) fn record_touched_rel_paths(&self, root: &Path, files: &[String]) {
        if files.is_empty() {
            return;
        }
        let Some(origin) = self.git_origin() else { return };
        let rels: Vec<String> = files.iter().filter_map(|f| rel_to_repo(&origin.repo_root, &root.join(f))).collect();
        self.record_touched_normalized(&origin.repo_root, &rels);
    }

    fn record_touched_normalized(&self, repo_root: &Path, rels: &[String]) {
        if rels.is_empty() {
            return;
        }
        let folded: Vec<String> = rels.iter().map(|rel| dove_os::paths::fold_case_for(repo_root, rel)).collect();
        {
            let mut state = self.lock();
            state.touched_paths.extend(folded.iter().cloned());
        }
        record_touched_in_repo(repo_root, &self.id, &folded);
    }

    /// Mark that this flow run executed a shell/external command in the shared
    /// working tree whose file mutations aren't individually enumerated by edit tools.
    pub(crate) fn mark_untracked_mutation(&self) {
        self.lock().untracked_mutation = true;
    }

    /// Whether `cwd` lies inside this run's main working tree (as opposed to an
    /// isolated ephemeral worktree copy).
    pub(super) fn is_in_main_repo(&self, cwd: &Path) -> bool {
        let Some(origin) = self.git_origin() else { return true };
        let cwd_key = crate::tools::util::canonical_key(cwd);
        dove_os::paths::within(&origin.repo_root, &cwd_key)
    }

    /// The PR branch created by this flow run's `OpenPullRequest` node, if any.
    pub(super) fn pr_branch(&self) -> Option<String> {
        self.lock().pr_branch.clone()
    }

    /// Record the PR branch created by this flow run's `OpenPullRequest` node.
    pub(super) fn set_pr_branch(&self, branch: String) {
        self.lock().pr_branch = Some(branch);
    }

    /// What the project changed since the run began: its own work, new
    /// files included, not what was uncommitted before.
    pub(crate) fn measure(&self) -> crate::subagent::policy::Measure {
        crate::subagent::policy::Measure::since(&self.cx.cwd, self.base.get().and_then(Option::as_ref))
    }

    /// Paths (relative to the repository root) created, modified, or deleted by
    /// this flow run since its baseline snapshot — never pre-existing untracked
    /// or dirty files, and never unrelated edits made by concurrently active
    /// flow runs sharing the same working tree. Used by `Commit` and
    /// `OpenPullRequest` instead of blind `git add -A`.
    pub(crate) fn flow_changed_paths(&self, repo_root: &Path) -> Result<Vec<String>, String> {
        use crate::subagent::policy::{Measure, UNTRACKED_MAX};
        if self.base.get().is_none() {
            self.measure_from(None);
        }
        let paths = match Measure::since(repo_root, self.base.get().and_then(Option::as_ref)) {
            Measure::Change(change) => change.paths,
            Measure::TooManyUntracked(untracked) => {
                return Err(format!(
                    "Cannot safely stage flow changes: the repository has {untracked} untracked files (over {UNTRACKED_MAX}), \
                     too many to diff against the run baseline. Add generated directories to .gitignore."
                ));
            }
            Measure::Unmeasured => {
                return Err("Cannot determine flow changes: no git repository baseline is available.".to_owned());
            }
        };
        let Some(origin) = self.git_origin() else {
            return Ok(paths);
        };
        let (overlapped, repo_mine, others) = snapshot_repo_overlap(&origin.repo_root, &self.id);
        if !overlapped {
            return Ok(paths);
        }
        let (state_mine, untracked_mutation) = {
            let state = self.lock();
            (state.touched_paths.clone(), state.untracked_mutation)
        };
        let mut mine = repo_mine;
        mine.extend(state_mine);
        let filtered = paths
            .into_iter()
            .filter(|rel| {
                let key = dove_os::paths::fold_case_for(&origin.repo_root, rel);
                if !untracked_mutation { mine.contains(&key) } else { mine.contains(&key) || !others.contains(&key) }
            })
            .collect();
        Ok(filtered)
    }

    /// The run has changed `files` so far (`Self::measure`'s count), what
    /// its end reports and the chat keeps.
    pub(crate) fn note_changed(&self, files: usize) {
        let session = {
            let mut state = self.lock();
            state.files_changed = Some(files);
            state.session.is_some()
        };
        if session && let Err(error) = self.cx.shared.sessions.flow_run_changed(&self.id, files) {
            log::warn!("can't save what flow run {} changed: {error:#}", self.id);
        }
    }

    /// The definition of the built-in flow's reviewer when it hasn't run in
    /// this run (the lead didn't hand it work); `None` for another flow or
    /// a reviewer that ran.
    pub(crate) fn unused_reviewer(&self) -> Option<String> {
        if !self.compiled.is_builtin() || self.mode() != RunMode::Entry {
            return None;
        }
        let (id, agent) = self.compiled.flow.graph.nodes.iter().find_map(|node| match &node.kind {
            NodeKind::Agent(agent) if crate::subagent::policy::is_reviewer(&agent.role) => Some((node.id.as_str(), agent)),
            _ => None,
        })?;
        let state = self.lock();
        let ran = state.reached.contains(id) || state.nodes.contains_key(id) || state.copies.contains_key(id);
        (!ran).then(|| agent.definition.clone().unwrap_or_else(|| agent.role.clone()))
    }

    /// A resumed run takes up what the run dove's closing cut off had done:
    /// `agents` of that run that ended before it (name, definition, how
    /// each ended) count as copies of their nodes, and the other nodes it
    /// had finished (`nodes`, its saved states, as `flow_runs` keeps them)
    /// read as they ended. So a node isn't skipped, nor its review run
    /// twice, for work done before the relaunch.
    pub(crate) fn carry(&self, nodes: &str, agents: &[(String, String, NodeState)]) {
        for (name, definition, end) in agents {
            let Some(node) = self.compiled.flow.graph.nodes.iter().find_map(|node| match &node.kind {
                NodeKind::Agent(agent) if agent.definition.as_deref() == Some(definition.as_str()) || agent.role == *definition => {
                    Some(NodePath::from(node.id.as_str()))
                }
                _ => None,
            }) else {
                continue;
            };
            self.copy_state(&node, name, NodeState::Running);
            self.copy_state(&node, name, end.clone());
        }
        for (path, state) in saved_nodes(nodes) {
            let ended = matches!(state, NodeState::Done | NodeState::Failed(_));
            if ended && !self.lock().nodes.contains_key(&path) {
                self.set_node(&path, state, None);
            }
        }
    }

    /// The session ID bound to this run, if already bound.
    pub(super) fn session(&self) -> Option<String> {
        self.lock().session.clone()
    }

    /// The run is saved with session `id` from now on (`flow_runs`: its
    /// row, its nodes' last states, its end), so a resumed chat draws it.
    pub fn bind_session(&self, id: &str) {
        let (nodes, end) = {
            let mut state = self.lock();
            if state.session.is_some() {
                return;
            }
            state.session = Some(id.to_owned());
            (nodes_json(&state.nodes), state.saved_end.clone())
        };
        self.record(dove_flow::runs::Ev::Session { id: id.to_owned() });
        let store = &self.cx.shared.sessions;
        if let Err(error) = store.flow_run_started(id, &self.id, &self.trigger, self.started_at) {
            log::warn!("can't save flow run {}: {error:#}", self.id);
            return;
        }
        if let Err(error) = store.flow_run_nodes(&self.id, &nodes) {
            log::warn!("can't save flow run {}'s nodes: {error:#}", self.id);
        }
        if let Some(Some(base)) = self.base.get()
            && let Err(error) = store.flow_run_base(&self.id, &base.to_text())
        {
            log::warn!("can't save flow run {}'s starting tree: {error:#}", self.id);
        }
        let files = self.lock().files_changed;
        if let Some(files) = files
            && let Err(error) = store.flow_run_changed(&self.id, files)
        {
            log::warn!("can't save what flow run {} changed: {error:#}", self.id);
        }
        match end {
            Some(end) => self.save_end(&end),
            // What it spent before it had a chat to be saved with.
            None => self.save_spent(self.budget.spent()),
        }
    }

    fn save_end(&self, (at, outcome, cost): &(i64, String, f64)) {
        if let Err(error) = self.cx.shared.sessions.flow_run_finished(&self.id, *at, outcome, *cost) {
            log::warn!("can't save flow run {}'s end: {error:#}", self.id);
        }
    }

    fn outcome(&self) -> RunOutcome {
        if self.abort.is_aborted() || self.budget.stopped() {
            return RunOutcome::Stopped;
        }
        let state = self.lock();
        if let Some(failure) = state.failures.first() {
            return RunOutcome::Failure(failure.as_str().into());
        }
        let has_report = self.report_nodes().next().is_some();
        if has_report && !state.reported && state.idle.is_empty() {
            return RunOutcome::Failure("The run ended before it reached Report to you.".into());
        }
        RunOutcome::Success
    }

    /// Every Report to you node, swarms' included.
    pub(super) fn report_nodes(&self) -> impl Iterator<Item = (NodePath, &dove_flow::ReportNode)> {
        let flow = &self.compiled.flow;
        let top = flow.graph.nodes.iter().map(|node| (NodePath::from(node.id.as_str()), node));
        top.filter_map(|(path, node)| match &node.kind {
            NodeKind::ReportToYou(report) => Some((path, report)),
            _ => None,
        })
    }

    /// The run's report, once it settled.
    pub fn report(&self) -> Option<RunReport> {
        self.lock().report.clone()
    }

    /// The entry agent's final answer (entry mode), for the report.
    pub(super) fn entry_answer(&self) -> Option<String> {
        self.lock().entry_answer.clone()
    }

    /// Everything that reached `node`'s data input `port`, in declared FlowIR wire order.
    pub(super) fn arrived(&self, node: &NodePath, port: &str) -> Vec<Payload> {
        let mut out = self.lock().data.get(&(node.clone(), port.to_owned())).cloned().unwrap_or_default();
        out.sort_by_key(|payload| self.result_wire_order(node, port, payload.from.as_ref()));
        out
    }

    /// The latest payload at `node`'s data input `port`.
    pub(super) fn latest(&self, node: &NodePath, port: &str) -> Option<Payload> {
        self.lock().data.get(&(node.clone(), port.to_owned())).and_then(|all| all.last().cloned())
    }

    /// Loop until: the round `node` is in, set or read.
    pub(super) fn round(&self, node: &NodePath, set: Option<u8>) -> u8 {
        let mut state = self.lock();
        let round = state.rounds.entry(node.clone()).or_insert(0);
        if let Some(set) = set {
            *round = set;
        }
        *round
    }

    /// Loop until: increment and return cumulative total executions of `node`
    /// across nested outer loop re-entries.
    pub(super) fn bump_loop_total(&self, node: &NodePath) -> u32 {
        let mut state = self.lock();
        let total = state.loop_totals.entry(node.clone()).or_insert(0);
        *total = total.saturating_add(1);
        *total
    }

    /// Defense-in-depth runtime check: if a compiled non-builtin flow still carries
    /// hard-blocking static verification violations without `allow_unsafe`, refuse
    /// to fire its trigger tokens.
    fn verification_block_reason(&self) -> Option<String> {
        if !self.compiled.is_custom() || self.compiled.allow_unsafe {
            return None;
        }
        if !self.compiled.verification.has_blocking_violations(&self.compiled.flow) {
            return None;
        }
        let (_, problems) = super::compile::verify_problems(&self.compiled.flow, false);
        let msg =
            problems.iter().filter(|p| p.severity == dove_flow::Severity::Error).map(|p| p.message.as_str()).collect::<Vec<_>>().join(" ");
        Some(if msg.is_empty() { "Flow verification failed: blocking safety violation detected.".to_owned() } else { msg })
    }

    /// An activation failed with nothing wired to take the failure.
    pub(crate) fn fail(&self, reason: String) {
        log::info!("flow run {}: {reason}", self.id);
        self.lock().failures.push(reason);
    }

    /// The run was stopped (`Command::Cancel`, "Stop the run").
    pub fn stop(&self) {
        self.abort.abort();
        self.budget.stop();
    }

    /// The run finished: Report to you ran and `RunFinished` went out.
    pub fn settled(&self) -> bool {
        self.lock().finished
    }

    /// Whether the entry agent's turn for this run is currently open.
    pub fn is_entry_busy(&self) -> bool {
        self.lock().entry_busy
    }

    /// Copies the flow started that run now: a follow-up while the run runs
    /// goes to them.
    pub fn steer_targets(&self) -> Vec<Arc<str>> {
        let state = self.lock();
        let mut out: Vec<Arc<str>> =
            state.running.iter().filter(|(_, node)| state.flow_started.contains(*node)).map(|(agent, _)| agent.clone()).collect();
        out.sort();
        out
    }

    /// A copy of `node` changed state: queued (registered), running
    /// (admitted), done or failed (after its continuation).
    pub fn copy_state(&self, node: &NodePath, agent: &str, state: NodeState) {
        let agent: Arc<str> = agent.into();
        self.event(FlowEvent::Copy { run: self.id.clone(), node: node.clone(), agent: agent.clone(), state: state.clone() });
        let (node_state, progress) = {
            let mut st = self.lock();
            st.reached.insert(node.clone());
            let copies = st.copies.entry(node.clone()).or_default();
            match &state {
                NodeState::Running => copies.started += 1,
                NodeState::Done => copies.done += 1,
                NodeState::Failed(_) => copies.failed += 1,
                _ => {}
            }
            let copies = *copies;
            match &state {
                NodeState::Running => {
                    st.running.insert(agent.clone(), node.clone());
                }
                NodeState::Done | NodeState::Failed(_) | NodeState::Skipped => {
                    st.running.remove(&agent);
                }
                _ => {}
            }
            let running = st.running.values().filter(|running| *running == node).count();
            let node_state = match &state {
                NodeState::Running => Some(NodeState::Running),
                NodeState::Queued if running == 0 => Some(NodeState::Queued),
                NodeState::Done | NodeState::Failed(_) if running == 0 => Some(state.clone()),
                _ => None,
            };
            // Progress for a node that runs many copies, and for every swarm it is in.
            let mut progress = Vec::new();
            let many = self.compiled.agent(node).is_some_and(|agent| agent.copies > 1);
            if many {
                progress.push((node.clone(), copies.done + copies.failed, copies.started));
            }
            for scope in scopes_of(node) {
                let (done, total) = st
                    .copies
                    .iter()
                    .filter(|(path, _)| path.starts_with(&scope))
                    .fold((0, 0), |(done, total), (_, c)| (done + c.done + c.failed, total + c.started));
                progress.push((scope.trim_end_matches('/').into(), done, total));
            }
            (node_state.map(|node_state| (node_state, running)), progress)
        };
        if let Some((node_state, running)) = node_state {
            let detail = (running > 1).then(|| format!("×{running}"));
            self.set_node(node, node_state, detail);
        }
        if matches!(state, NodeState::Running | NodeState::Done | NodeState::Failed(_)) {
            for (node, done, total) in progress {
                self.event(FlowEvent::Progress { run: self.id.clone(), node, done, total });
            }
        }
    }

    /// A node's state for the live view (sent when it changes).
    pub(super) fn set_node(&self, node: &NodePath, state: NodeState, detail: Option<String>) {
        let saved = {
            let mut st = self.lock();
            if detail.is_none() && st.nodes.get(node) == Some(&state) {
                return;
            }
            st.nodes.insert(node.clone(), state.clone());
            st.session.is_some().then(|| nodes_json(&st.nodes))
        };
        if let Some(nodes) = saved
            && let Err(error) = self.cx.shared.sessions.flow_run_nodes(&self.id, &nodes)
        {
            log::warn!("can't save flow run {}'s nodes: {error:#}", self.id);
        }
        self.event(FlowEvent::Node { run: self.id.clone(), node: node.clone(), state, detail });
    }

    /// `node` finished its own work while what it started goes on (an Ask
    /// me waits for you, the steps after it run in its continuation):
    /// running reads as done, unless another copy of it still runs.
    pub(super) fn settle_step(&self, node: &NodePath) {
        let running = {
            let state = self.lock();
            state.nodes.get(node) == Some(&NodeState::Running) && state.running.values().filter(|running| *running == node).count() <= 1
        };
        if running {
            self.set_node(node, NodeState::Done, None);
        }
    }

    fn pulse(&self, hop: &Hop, pulse: Pulse, label: String, payload: &Payload) {
        if let Some(record) = self.record.get() {
            record.wire(&hop.wire, &label, payload, pulse == Pulse::Result);
        }
        self.event(FlowEvent::Wire { run: self.id.clone(), wire: hop.wire.clone(), pulse, label });
    }

    /// Keep `ev` in the run's record (`dove_flow::runs`), when it keeps one.
    pub(crate) fn record(&self, ev: dove_flow::runs::Ev) {
        if let Some(record) = self.record.get() {
            record.write(ev);
        }
    }

    /// When it started (Unix ms).
    pub(super) fn started_at(&self) -> i64 {
        self.started_at
    }

    /// The work that started it.
    pub(super) fn payload(&self) -> &Payload {
        &self.payload
    }

    /// `#21`: its number in its flow's runs (0: not kept).
    pub fn number(&self) -> u32 {
        self.record.get().map_or(0, |record| record.number())
    }

    /// What reached each of `node`'s data inputs last, by port name.
    pub(super) fn inputs_of(&self, node: &NodePath) -> Vec<(String, Payload)> {
        let state = self.lock();
        let mut out: Vec<(String, Payload)> = state
            .data
            .iter()
            .filter(|((at, _), arrived)| at == node && !arrived.is_empty())
            .filter_map(|((_, port), arrived)| Some((port.clone(), arrived.last()?.clone())))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The agent nodes this run reached so far, in the graph's order (the
    /// steps an Ask me node can send back).
    pub(super) fn reached_agents(&self) -> Vec<NodePath> {
        let state = self.lock();
        let mut out: Vec<NodePath> = Vec::new();
        let mut scopes = vec![(String::new(), &self.compiled.flow.graph)];
        while let Some((prefix, graph)) = scopes.pop() {
            for node in &graph.nodes {
                let path: NodePath = format!("{prefix}{}", node.id).into();
                if let NodeKind::Swarm { swarm } = &node.kind
                    && let Some(swarm) = self.compiled.flow.swarms.get(swarm)
                {
                    scopes.push((format!("{path}/"), &swarm.graph));
                }
                if node.kind.agent().is_some() && state.reached.contains(&path) {
                    out.push(path);
                }
            }
        }
        out
    }

    /// Run `node` again with `payload` added to its work (a send-back
    /// from Ask me): its outputs go on as they did before. The chat's own
    /// agent takes `payload` as its next turn.
    pub(super) fn again(&self, node: NodePath, payload: Payload) {
        if Some(&node) == self.compiled.entry.as_ref() {
            self.entry_again(&node, payload.text, None);
            return;
        }
        self.activate(node, "retry".to_owned(), payload);
    }

    /// The entry agent's next turn is `instruction`, as a retry back-edge's
    /// would be (unless it is busy with one).
    fn entry_again(&self, entry: &NodePath, instruction: String, detail: Option<String>) {
        {
            let mut state = self.lock();
            if state.entry_busy {
                return;
            }
            state.entry_busy = true;
            state.entry_retry = Some(instruction);
        }
        self.set_node(entry, NodeState::Running, detail);
        (self.cx.wake)();
    }

    /// The largest input that reached `node` from another agent's step:
    /// that step, its title and the input's name ("pseudocode", else the
    /// port's): the step "Have Analyst send less" sends back.
    pub(crate) fn largest_from_agent(&self, node: &NodePath) -> Option<(NodePath, String, String)> {
        let (port, payload) = self
            .inputs_of(node)
            .into_iter()
            .filter(|(_, payload)| payload.from.as_ref().and_then(|from| self.node(from)).is_some_and(|from| from.kind.agent().is_some()))
            .max_by_key(|(_, payload)| payload.text.len())?;
        let from = payload.from?;
        let named = self
            .node(&from)
            .and_then(|node| node.kind.agent())
            .and_then(|agent| agent.returns.as_ref())
            .map(|returns| returns.name.trim().to_owned());
        let name = named.filter(|name| !name.is_empty()).unwrap_or(port);
        Some((from.clone(), self.title(&from), name))
    }

    /// You asked `to` to send `stopped` less (its input was too much for
    /// its model): `stopped`'s paused copy ends without failing the run,
    /// and `to` runs again with `note`; its result reaches `stopped` again
    /// as before.
    pub(crate) fn send_back(&self, stopped: &NodePath, to: NodePath, how: &str, note: &str) {
        self.record(dove_flow::runs::Ev::Resumed { node: stopped.to_string(), how: how.to_owned() });
        self.lock().sent_back.insert(stopped.clone());
        self.set_node(stopped, NodeState::Waiting, Some(format!("waits for {}", self.title(&to))));
        let instruction = your_note(note);
        if Some(&to) == self.compiled.entry.as_ref() {
            self.entry_again(&to, instruction, Some(format!("sends {} less", self.title(stopped))));
            return;
        }
        self.again(to, Payload { from: Some(stopped.clone()), ..Payload::text(instruction) });
    }

    /// An agent of `node` can't go on (`agent_loop::pausing`): it waits
    /// for you, its work kept.
    pub(crate) fn paused(&self, node: &NodePath, reason: &str, detail: &str) {
        self.record(dove_flow::runs::Ev::Paused { node: node.to_string(), reason: reason.to_owned(), detail: detail.to_owned() });
        self.set_node(node, NodeState::NeedsYou, Some(format!("Paused: {reason}")));
    }

    /// It went on (`how`: "You switched Reverser to Opus 5.5 via OpenRouter").
    pub(crate) fn resumed(&self, node: &NodePath, how: &str) {
        self.record(dove_flow::runs::Ev::Resumed { node: node.to_string(), how: how.to_owned() });
        self.set_node(node, NodeState::Running, None);
    }

    /// An agent of `node` used `input` and `output` more tokens: the
    /// record keeps the node's totals.
    pub(crate) fn count_tokens(&self, node: &NodePath, input: u64, output: u64) {
        let (input, output) = {
            let mut state = self.lock();
            let total = state.tokens.entry(node.clone()).or_default();
            total.0 += input;
            total.1 += output;
            *total
        };
        self.record(dove_flow::runs::Ev::Tokens { node: node.to_string(), input, output });
    }

    /// Start keeping the run, once, before its first event.
    fn begin_record(&self) {
        let try_run = matches!(self.cx.shared.flow_choice(), dove_agent_model::FlowChoice::TestRun { .. });
        if self.record.get().is_none()
            && let Some(record) = super::record::Recorder::begin(self, try_run)
        {
            let _ = self.record.set(record);
        }
    }

    /// What a token on a wire says: the port it left ("no", "approved").
    fn token_label(&self, _from: &NodePath, port: &str, _payload: &Payload) -> String {
        match port {
            "then" | "start" => String::new(),
            "gaveUp" => "gave up".to_owned(),
            other => other.to_owned(),
        }
    }

    /// "findings · 3 results"; text, how long it is ("212 lines", as 138643's
    /// pill and the run's record say it); else "result".
    fn result_label(&self, payload: &Payload) -> String {
        match &payload.data {
            Some(Json::Array(items)) => format!(
                "{} · {} {}",
                payload.from.as_ref().map_or("results".to_owned(), |from| self.port_name(from)),
                items.len(),
                if items.len() == 1 { "result" } else { "results" }
            ),
            _ if !payload.text.is_empty() => dove_flow::runs::lines(&payload.text),
            _ => "result".to_owned(),
        }
    }

    fn port_name(&self, node: &NodePath) -> String {
        match self.node(node).map(|node| &node.kind) {
            Some(NodeKind::Swarm { .. }) => self.swarm_outputs(node).first().cloned().unwrap_or_else(|| "results".to_owned()),
            Some(NodeKind::WaitForAll { .. }) => "all".to_owned(),
            _ => "results".to_owned(),
        }
    }

    fn swarm_outputs(&self, node: &NodePath) -> Vec<String> {
        match self.node(node).map(|node| &node.kind) {
            Some(NodeKind::Swarm { swarm }) => {
                self.compiled.flow.swarms.get(swarm).map(dove_flow::ports::swarm_outputs).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// Usage spent by an agent of `node` (or by the run itself): the budget,
    /// the run's row (so a run dove's closing cuts off still counts what it
    /// spent), and `Spend` (at most four a second).
    pub fn charge(&self, node: Option<&NodePath>, delta_usd: f64) -> BudgetState {
        let state = self.budget.charge(node, delta_usd);
        if delta_usd > 0.0 {
            let saved = {
                let mut st = self.lock();
                *st.spend.entry(node.cloned()).or_default() += delta_usd;
                st.spend_dirty = true;
                st.session.is_some()
            };
            if saved {
                self.save_spent(self.budget.spent());
            }
            self.flush_spend(false);
        }
        state
    }

    /// Send the spend if it changed and the last went out long enough ago
    /// (`force`: the run is finishing).
    fn flush_spend(&self, force: bool) {
        let events: Vec<FlowEvent> = {
            let mut st = self.lock();
            let due = st.spend_sent.is_none_or(|sent| sent.elapsed() >= SPEND_EVERY);
            if !st.spend_dirty || !(force || due) {
                return;
            }
            st.spend_dirty = false;
            st.spend_sent = Some(Instant::now());
            let total = self.budget.spent();
            let mut nodes: Vec<(Option<NodePath>, f64)> = st.spend.iter().map(|(node, usd)| (node.clone(), *usd)).collect();
            nodes.sort_by(|a, b| a.0.cmp(&b.0));
            nodes.into_iter().map(|(node, node_usd)| FlowEvent::Spend { run: self.id.clone(), node, node_usd, total_usd: total }).collect()
        };
        for event in events {
            self.event(event);
        }
    }

    fn save_spent(&self, total: f64) {
        if let Err(error) = self.cx.shared.sessions.flow_run_spent(&self.id, total) {
            log::warn!("can't save flow run {}'s spend: {error:#}", self.id);
        }
    }

    /// A seat for a copy of `node` (the spawner, before it starts one):
    /// `Ok(None)` when the run stopped first, `Err(why)` when a limit (a
    /// team's, a "can ask" wire's) refuses another copy.
    pub fn admit(&self, node: &NodePath, flow_copy: bool, abort: &AbortSignal) -> Result<Option<Admission>, String> {
        // A team's limits: questions to members and spend, a run.
        if self.is_member(node)
            && let Some((team, swarm)) = self.team_of(node)
        {
            let prefix = format!("{team}/");
            let mut state = self.lock();
            if let Some(limit) = swarm.spend {
                let spent: f64 =
                    state.spend.iter().filter(|(at, _)| at.as_ref().is_some_and(|at| at.starts_with(&prefix))).map(|(_, usd)| usd).sum();
                if spent >= limit {
                    drop(state);
                    let why = format!("{} spent its ${limit:.2} for this run: no more of its members start.", self.title(&team));
                    log::info!("flow: {why}");
                    return Err(why);
                }
            }
            if let Some(limit) = swarm.questions {
                let asked = state.asked.entry(format!("{prefix}*").into()).or_default();
                if *asked >= u32::from(limit) {
                    drop(state);
                    let why = format!("{} asked its members {limit} times already, its limit for this run.", self.title(&team));
                    log::info!("flow: {why}");
                    return Err(why);
                }
                *asked += 1;
            }
        }
        // Asked by another agent: at most as often as its "can ask" wires say.
        if !flow_copy && let Some(limit) = self.ask_limit(node) {
            let mut state = self.lock();
            let asked = state.asked.entry(node.clone()).or_default();
            if *asked >= limit {
                drop(state);
                let why = format!("{} was asked {limit} times already, its limit for this run.", self.title(node));
                log::info!("flow: {why}");
                return Err(why);
            }
            *asked += 1;
        }
        Ok(self.gates.admit(node, abort))
    }

    /// Before each request of any agent of the run: blocks while the budget is paused.
    pub fn wait_budget(&self, abort: &AbortSignal) -> Result<(), String> {
        self.budget.wait(abort)
    }

    /// `Command::SetRunBudget`.
    pub fn set_budget(&self, limit_usd: Option<f64>) {
        self.budget.set_limit(limit_usd)
    }

    /// The run's budget (per-task asks live there too).
    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    /// How long the run has run.
    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    /// Whether a token reached the Report to you node `path`.
    pub(super) fn reached_report(&self, path: &NodePath) -> bool {
        self.lock().reached.contains(path)
    }

    /// The run's mode.
    pub fn mode(&self) -> RunMode {
        self.compiled.mode
    }

    /// A fresh transcript item id for the run's own tool calls.
    pub(super) fn item_id(&self) -> Arc<str> {
        let n = self.items.fetch_add(1, Ordering::SeqCst) + 1;
        format!("dove-flow-{}-{n}", tail(&self.id, 8)).into()
    }

    pub(super) fn event(&self, event: FlowEvent) {
        if let Some(record) = self.record.get() {
            record.flow_event(&event);
        }
        (self.emit)(Event::Flow(event));
    }

    pub(super) fn ui(&self, event: Event) {
        (self.emit)(event);
    }

    // ===== the graph =====

    pub(super) fn node(&self, path: &str) -> Option<&Node> {
        let (prefix, id) = split(path);
        graph_at(&self.compiled.flow, prefix)?.nodes.iter().find(|node| node.id.as_str() == id)
    }

    fn is_swarm(&self, path: &str) -> bool {
        self.node(path).is_some_and(|node| matches!(node.kind, NodeKind::Swarm { .. }))
    }

    /// The wires leaving `path`'s `port`.
    pub(super) fn hops(&self, path: &str, port: &str) -> Vec<Hop> {
        let (prefix, id) = split(path);
        let Some(graph) = graph_at(&self.compiled.flow, prefix) else { return Vec::new() };
        graph
            .wires
            .iter()
            .filter(|wire| wire.from.node.as_str() == id && wire.from.port.as_str() == port)
            .map(|wire| Hop {
                wire: format!("{prefix}{}", wire.id).into(),
                kind: wire.kind,
                to: format!("{prefix}{}", wire.to.node).into(),
                port: wire.to.port.to_string(),
                retry: wire.retry,
            })
            .collect()
    }

    /// Results first, then work, then runs-next (retry back-edges before
    /// non-retry wires on the same port): a node a token starts reads what
    /// came with it, and a retry preempts sibling fallback wires.
    fn ordered(&self, mut hops: Vec<Hop>) -> Vec<Hop> {
        let rank = |hop: &Hop| match hop.kind {
            WireKind::Results => 0,
            WireKind::HandsWorkTo => 1,
            WireKind::RunsNext if hop.retry.is_some() => 2,
            WireKind::RunsNext => 3,
            WireKind::CanTalk => 4,
        };
        hops.sort_by_key(rank);
        hops
    }

    /// Whether anything is wired into `path`'s `port`.
    pub(super) fn wired_in(&self, path: &str, port: &str) -> bool {
        let (prefix, id) = split(path);
        graph_at(&self.compiled.flow, prefix)
            .is_some_and(|graph| graph.wires.iter().any(|wire| wire.to.node.as_str() == id && wire.to.port.as_str() == port))
    }

    /// Whether a forward (non-retry) `RunsNext` wire is wired into `path`'s `start`.
    fn start_wired(&self, path: &str) -> bool {
        let (prefix, id) = split(path);
        graph_at(&self.compiled.flow, prefix).is_some_and(|graph| {
            graph.wires.iter().any(|wire| {
                wire.kind == WireKind::RunsNext && wire.retry.is_none() && wire.to.node.as_str() == id && wire.to.port.as_str() == "start"
            })
        })
    }

    /// Wait for all's inputs that have a wire, in order.
    fn wired_lanes(&self, path: &NodePath) -> Vec<String> {
        let Some(NodeKind::WaitForAll { inputs }) = self.node(path).map(|node| &node.kind) else { return Vec::new() };
        (0..*inputs).map(dove_flow::ports::lane).filter(|lane| self.wired_in(path, lane)).collect()
    }

    /// What the live view and the chat call a node: its role or title.
    pub(crate) fn title(&self, path: &str) -> String {
        let Some(node) = self.node(path) else { return path.to_owned() };
        match &node.kind {
            NodeKind::Agent(agent) | NodeKind::TeamLead(agent) => agent.role.clone(),
            NodeKind::Swarm { swarm } => self.compiled.flow.swarms.get(swarm).map_or_else(|| "Swarm".to_owned(), |s| s.name.clone()),
            NodeKind::RunCommand { title, .. }
            | NodeKind::RunTests { title, .. }
            | NodeKind::Build { title, .. }
            | NodeKind::McpTool { title, .. }
                if !title.trim().is_empty() =>
            {
                title.clone()
            }
            NodeKind::RunCommand { .. } => "Run command".to_owned(),
            NodeKind::RunTests { .. } => "Run tests".to_owned(),
            NodeKind::Build { .. } => "Build".to_owned(),
            NodeKind::McpTool { server, tool, .. } => format!("{server} · {tool}"),
            NodeKind::Commit { .. } => "Commit".to_owned(),
            NodeKind::Branch { .. } => "Check".to_owned(),
            NodeKind::Parallel { .. } => "Parallel".to_owned(),
            NodeKind::WaitForAll { .. } => "Wait for all".to_owned(),
            NodeKind::LoopUntil { .. } => "Loop until".to_owned(),
            NodeKind::AskMeFirst { .. } => "Ask me first".to_owned(),
            NodeKind::ReportToYou(_) => "Report to you".to_owned(),
            NodeKind::SwarmInput => "Swarm input".to_owned(),
            NodeKind::SwarmOutput { .. } => "Swarm output".to_owned(),
            NodeKind::OnPrompt => "On prompt".to_owned(),
            NodeKind::OnPrComment { .. } => "On PR comment".to_owned(),
            NodeKind::OnFileSave { .. } => "On file save".to_owned(),
            NodeKind::OnSchedule { .. } => "On schedule".to_owned(),
            NodeKind::OnMerge { .. } => "On merge".to_owned(),
            NodeKind::OnIssue { .. } => "On issue".to_owned(),
            NodeKind::OnPullRequest { .. } => "On PR".to_owned(),
            NodeKind::OpenPullRequest { .. } => "Open a pull request".to_owned(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for FlowRun {
    fn drop(&mut self) {
        self.unregister_repo_run();
    }
}

/// Tool nodes executed synchronously in the main repo root right after
/// `isolation.finish()` so blocking `task` callers and `RunMode::Entry` turns
/// observe completed repo side-effects (e.g. a commit on `HEAD`) before returning.
fn is_sync_post_merge_tool(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Commit { .. }
            | NodeKind::OpenPullRequest { .. }
            | NodeKind::RunCommand { .. }
            | NodeKind::RunTests { .. }
            | NodeKind::Build { .. }
            | NodeKind::McpTool { .. }
    )
}

/// The nodes' last states as `flow_runs.nodes` keeps them:
/// `{"n3": "Running", "n4": {"Failed": "2 failing"}}`.
fn nodes_json(nodes: &BTreeMap<NodePath, NodeState>) -> String {
    serde_json::to_string(nodes).unwrap_or_else(|_| "{}".to_owned())
}

/// [`nodes_json`] read back (a resumed chat's last run).
pub(crate) fn saved_nodes(json: &str) -> Vec<(NodePath, NodeState)> {
    let Ok(Json::Object(nodes)) = serde_json::from_str::<Json>(json) else { return Vec::new() };
    nodes
        .into_iter()
        .filter_map(|(node, state)| {
            let state = match state {
                Json::String(name) => match name.as_str() {
                    "Idle" => NodeState::Idle,
                    "Queued" => NodeState::Queued,
                    "Running" => NodeState::Running,
                    "Waiting" => NodeState::Waiting,
                    "NeedsYou" => NodeState::NeedsYou,
                    "Done" => NodeState::Done,
                    "Skipped" => NodeState::Skipped,
                    _ => return None,
                },
                Json::Object(tagged) => match tagged.get("Failed") {
                    Some(Json::String(reason)) => NodeState::Failed(reason.as_str().into()),
                    _ => return None,
                },
                _ => return None,
            };
            Some((NodePath::from(node), state))
        })
        .collect()
}

/// How `flow_runs.outcome` names an outcome.
fn outcome_name(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Success => "success".to_owned(),
        RunOutcome::Failure(reason) => format!("failure: {reason}"),
        RunOutcome::Stopped => "stopped".to_owned(),
    }
}

/// [`outcome_name`] read back (a resumed chat's last run).
pub(crate) fn saved_outcome(name: &str) -> Option<RunOutcome> {
    match name {
        "success" => Some(RunOutcome::Success),
        "stopped" => Some(RunOutcome::Stopped),
        _ => name.strip_prefix("failure: ").map(|reason| RunOutcome::Failure(reason.into())),
    }
}

/// What a revived copy is told after a check said no.
fn retry_instruction(check: &str, payload: &Payload) -> String {
    let output = tail(payload.text.trim(), 6000);
    format!("‘{check}’ said no after your change:\n\n{output}\n\nFix it, then yield your result again.")
}

/// What a step you sent back with a note is told.
pub(super) fn your_note(note: &str) -> String {
    format!("# Your note\n{}\n\nRedo your work with this in mind; what you did before is in your transcript.", note.trim())
}

/// The first non-empty line of `text`, else `fallback`; past
/// [`FIRST_LINE_CHARS`] it ends at a word, with "…".
pub(super) fn first_line(text: &str, fallback: &str) -> String {
    let line = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or(fallback);
    let Some((cut, _)) = line.char_indices().nth(FIRST_LINE_CHARS) else { return line.to_owned() };
    let head = &line[..cut];
    let head = head.rfind(char::is_whitespace).filter(|space| *space > cut / 2).map_or(head, |space| &head[..space]);
    format!("{}…", head.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':')))
}

/// How much of a line [`first_line`] keeps.
const FIRST_LINE_CHARS: usize = 200;

/// Deduplicate files across canonical lanes `0..N-1` without reordering lanes.
fn canonical_files(all: &[Payload]) -> Vec<String> {
    let mut out = Vec::new();
    for payload in all {
        let mut lane_files = payload.files.clone();
        lane_files.sort();
        lane_files.dedup();
        for file in lane_files {
            if !out.contains(&file) {
                out.push(file);
            }
        }
    }
    out
}

/// Build the deterministic structured conflict JSON, human/LLM-readable
/// markdown summary, and concise single-line failure reason in canonical lane order.
fn build_conflict_json_and_summary(entries: &[(usize, String, LaneMergeOutcome)], results: Option<&[Json]>) -> (Json, String, String) {
    let mut conflicts = Vec::new();
    let mut merged = Vec::new();
    let mut conflict_lines = Vec::new();
    let mut merged_lines = Vec::new();
    let mut reason_parts = Vec::new();

    for (_, port, outcome) in entries {
        let lane = outcome.lane_index;
        let worker = &outcome.worker;
        match &outcome.status {
            LaneMergeStatus::Conflict { files, patch, copy, markers, .. } => {
                let patch_str = patch.to_string_lossy().into_owned();
                let copy_str = copy.to_string_lossy().into_owned();
                conflicts.push(serde_json::json!({
                    "lane": lane,
                    "port": port,
                    "worker": worker,
                    "kind": "conflict",
                    "files": files,
                    "patch": patch_str,
                    "copy": copy_str,
                    "markers": markers,
                }));
                let file_list = if files.is_empty() { "(unknown)".to_owned() } else { files.join(", ") };
                conflict_lines
                    .push(format!("- Lane {lane} ({port} · {worker}): conflict in {file_list} (patch: {patch_str}, markers: {markers})"));
                reason_parts.push(format!("lane {lane} ({worker}): {file_list}"));
            }
            LaneMergeStatus::Held { files, patch, .. } => {
                let patch_str = patch.to_string_lossy().into_owned();
                conflicts.push(serde_json::json!({
                    "lane": lane,
                    "port": port,
                    "worker": worker,
                    "kind": "held",
                    "files": files,
                    "patch": patch_str,
                    "markers": false,
                }));
                let file_list = if files.is_empty() { "(none)".to_owned() } else { files.join(", ") };
                conflict_lines.push(format!("- Lane {lane} ({port} · {worker}): held for review in {file_list} (patch: {patch_str})"));
                reason_parts.push(format!("lane {lane} ({worker}) held: {file_list}"));
            }
            LaneMergeStatus::Failed(error) => {
                conflicts.push(serde_json::json!({
                    "lane": lane,
                    "port": port,
                    "worker": worker,
                    "kind": "failed",
                    "files": [],
                    "patch": Json::Null,
                    "markers": false,
                    "error": error,
                }));
                conflict_lines.push(format!("- Lane {lane} ({port} · {worker}): merge failed ({error})"));
                reason_parts.push(format!("lane {lane} ({worker}) failed: {error}"));
            }
            LaneMergeStatus::Clean { files, .. } => {
                merged.push(serde_json::json!({
                    "lane": lane,
                    "port": port,
                    "worker": worker,
                    "kind": "clean",
                    "files": files,
                }));
                let file_list = if files.is_empty() { "(none)".to_owned() } else { files.join(", ") };
                merged_lines.push(format!("- Lane {lane} ({port} · {worker}): merged cleanly ({file_list})"));
            }
            LaneMergeStatus::Nothing => {
                merged.push(serde_json::json!({
                    "lane": lane,
                    "port": port,
                    "worker": worker,
                    "kind": "nothing",
                    "files": [],
                }));
                merged_lines.push(format!("- Lane {lane} ({port} · {worker}): no file changes"));
            }
            LaneMergeStatus::Unmerged { .. } | LaneMergeStatus::Skipped { .. } => {}
        }
    }

    let mut data_map = serde_json::Map::new();
    data_map.insert("status".to_owned(), Json::String("conflict".to_owned()));
    data_map.insert("conflicts".to_owned(), Json::Array(conflicts));
    data_map.insert("merged".to_owned(), Json::Array(merged));
    if let Some(results) = results {
        data_map.insert("results".to_owned(), Json::Array(results.to_vec()));
    }
    let data = Json::Object(data_map);
    let json_pretty = serde_json::to_string_pretty(&data).unwrap_or_else(|_| data.to_string());

    let mut summary = String::from("# Merge conflict\n\n");
    summary.push_str(&format!(
        "{} {} did not merge cleanly (merged in canonical lane order):\n{}\n",
        conflict_lines.len(),
        if conflict_lines.len() == 1 { "lane" } else { "lanes" },
        conflict_lines.join("\n")
    ));
    if !merged_lines.is_empty() {
        summary.push_str(&format!("\nMerged cleanly:\n{}\n", merged_lines.join("\n")));
    }
    summary.push_str(&format!("\n```json\n{json_pretty}\n```"));

    let reason = if reason_parts.is_empty() {
        "Merge conflict across isolated parallel lanes".to_owned()
    } else {
        format!("Merge conflict in {}", reason_parts.join("; "))
    };
    (data, summary, reason)
}

fn add_usage(total: &mut dove_llm::Usage, more: &dove_llm::Usage) {
    total.input += more.input;
    total.output += more.output;
    total.cache_read += more.cache_read;
    total.cache_write += more.cache_write;
    total.cache_write_1h += more.cache_write_1h;
    total.cost.input += more.cost.input;
    total.cost.output += more.cost.output;
    total.cost.cache_read += more.cost.cache_read;
    total.cost.cache_write += more.cost.cache_write;
    total.cost.total += more.cost.total;
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod e2e;
