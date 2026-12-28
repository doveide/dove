//! Live subagents of a session: ids, roles, models, status, activity and
//! usage for `Event::Subagents`, and the [`Spawner`] the `task` tool runs
//! batches through: in the background by default (the call returns at once
//! and each result reaches the parent as a Flock bus message), or blocking.
//! A background item can start while its call still streams
//! ([`Spawner::start_early`]); the finished call adopts it (what it finished
//! with meanwhile reaches its parent then), and one whose call never runs
//! leaves without a trace ([`Spawner::settle`]).
//!
//! Each subagent is an in-memory [`Agent`] on its own thread. Its
//! definition, the batch `context` and Flock's subagent preamble frame it;
//! it runs headless (a call that would need the user is refused) and ends
//! with `yield`. Its model comes from the task item (`model`, then `role`),
//! then its definition (`model`, then `role`), then its parent, with roles
//! anchored on the parent's model so a flock stays on one family. A
//! background agent stops when its parent cancels or ends.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use dove_agent_model::{
    Approval, Command, Event, Item, NodeState, NoticeLevel, Status, Subagent, ToolCall, ToolKind, ToolStatus, Usage as UiUsage,
};
use dove_llm::{AbortSignal, Effort, Json, Model, Usage};

use super::{
    AgentDef, DEFAULT_AGENT, Started, SubagentSpawner, TaskResult, TaskSpec,
    bus::{End, Member, Revive, SavedAgent},
    isolation::{Isolation, LaneMergeOutcome, LaneMergeStatus, LaneMergeTicket, MergeMode, Merged, PathMap},
    policy,
    watch::Watch,
};
use crate::{
    agent_loop::{Agent, ChildOutcome, ChildSetup, Emit, Inbox, auto_effort::AutoEffort, clamp_effort, effort_name, model_id, resuming},
    approval::ApprovalPolicy,
    flow::{Admission, Compiled, FlowRun, McpAllow, NodePath, SeatHandle, run::CopyRun},
    runtime::Shared,
    session::Entry,
    tools::{
        EditStore, Hosted, Scratch, Tool,
        task::{is_read_only, missing_files, result_envelope, roster_agent},
        yield_::YieldTool,
    },
};

/// How many agents of one `task` call run at once outside a flow run (a
/// run's gates hold its copies at once and agents at once instead).
pub(crate) const MAX_CONCURRENCY: usize = 32;
/// How often an agent waiting for a slot looks at its abort signal.
const POLL: Duration = Duration::from_millis(50);

/// Aborts its signal on drop so any linked cancellation observers notice
/// worker exit even if the worker thread panics.
struct AbortOnDrop(AbortSignal);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Subagents' approval requests, relayed to the session's UI (the IDE's
/// approval card, the CLI's prompt) one at a time, first come first
/// served; the others wait their turn.
pub(crate) struct Desk {
    /// The session's UI.
    emit: Emit,
    queue: Mutex<DeskQueue>,
}

#[derive(Default)]
struct DeskQueue {
    /// The request on screen.
    shown: Option<Ticket>,
    waiting: VecDeque<Ticket>,
}

struct Ticket {
    approval: Approval,
    /// The asking agent's inbox: the answer goes there as a `Respond`.
    reply: mpsc::Sender<Inbox>,
}

impl Desk {
    pub fn new(emit: Emit) -> Arc<Self> {
        Arc::new(Self { emit, queue: Mutex::default() })
    }

    fn queue(&self) -> std::sync::MutexGuard<'_, DeskQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queue `approval` for the UI; the answer comes back through `reply`.
    pub fn request(&self, approval: Approval, reply: mpsc::Sender<Inbox>) {
        let mut queue = self.queue();
        queue.waiting.push_back(Ticket { approval, reply });
        self.show_next(&mut queue);
    }

    /// The UI answered `id` (the shown request, or one still queued, from
    /// the worker's own chat): hand it to its agent. False when `id`
    /// isn't a relayed request (the lead's own dialogs).
    pub fn answer(&self, id: &str, option: &str) -> bool {
        self.relay(id, |approval| Command::Respond { approval, option: option.into() })
    }

    /// [`Self::answer`] for a guard's pause ([`Command::GuardAnswer`]).
    pub fn answer_guard(&self, id: &str, answer: &dove_agent_model::GuardAnswer) -> bool {
        self.relay(id, |approval| Command::GuardAnswer { approval, answer: answer.clone() })
    }

    fn relay(&self, id: &str, command: impl FnOnce(Arc<str>) -> Command) -> bool {
        let mut queue = self.queue();
        let ticket = if queue.shown.as_ref().is_some_and(|ticket| &*ticket.approval.id == id) {
            let ticket = queue.shown.take();
            (self.emit)(Event::ApprovalResolved { id: id.into() });
            ticket
        } else if let Some(at) = queue.waiting.iter().position(|ticket| &*ticket.approval.id == id) {
            queue.waiting.remove(at)
        } else {
            return false;
        };
        if let Some(ticket) = ticket {
            let _ = ticket.reply.send(Inbox::Ui(command(ticket.approval.id)));
        }
        self.show_next(&mut queue);
        true
    }

    /// The asking agent stopped (abort, end): take its request back.
    pub fn withdraw(&self, id: &str) {
        let mut queue = self.queue();
        queue.waiting.retain(|ticket| &*ticket.approval.id != id);
        if queue.shown.as_ref().is_some_and(|ticket| &*ticket.approval.id == id) {
            queue.shown = None;
            (self.emit)(Event::ApprovalResolved { id: id.into() });
            self.show_next(&mut queue);
        }
    }

    /// The session's approval mode changed: tell every agent whose request
    /// waits here, so one the new mode lets run stops waiting.
    pub fn mode_changed(&self, mode: Option<&str>) {
        let queue = self.queue();
        for ticket in queue.shown.iter().chain(&queue.waiting) {
            let _ = ticket.reply.send(Inbox::Ui(Command::SetApprovalMode { mode: mode.map(Arc::from) }));
        }
    }

    fn show_next(&self, queue: &mut DeskQueue) {
        if queue.shown.is_none()
            && let Some(ticket) = queue.waiting.pop_front()
        {
            (self.emit)(Event::ApprovalRequested(ticket.approval.clone()));
            queue.shown = Some(ticket);
        }
    }
}

/// A user `Command::Message` queued while a worker is stopping so it runs via
/// [`Spawner::send_on`] as soon as the worker finishes unwinding and leaves its
/// bus seat.
pub(crate) struct PendingSendOn {
    spawner: Arc<Spawner>,
    node: Option<NodePath>,
    body: String,
}

#[derive(Default)]
struct RunControl {
    /// Running workers' inboxes (keyed by canonical id).
    inboxes: HashMap<Arc<str>, mpsc::Sender<Inbox>>,
    /// Workers told to stop via [`Command::StopWorker`] whose `run_one` has not
    /// yet finished cleanup. Holds any user message that arrived meanwhile.
    stopping: HashMap<Arc<str>, Option<PendingSendOn>>,
    /// Stop reasons for workers stopped while still [`Status::Starting`], before
    /// they registered an inbox in `inboxes`.
    early_stops: HashMap<Arc<str>, String>,
}

/// Every subagent the session started, for `Event::Subagents`, and the
/// inboxes of those running (to stop one's turn).
pub(crate) struct Registry {
    emit: Emit,
    list: Mutex<Vec<Subagent>>,
    control: Mutex<RunControl>,
    /// Effective `(primary, narrow)` ownership scopes of currently active
    /// non-isolated workers, keyed by worker id, so later `task` calls
    /// overlapping a running worker auto-isolate too.
    active_owns: Mutex<HashMap<Arc<str>, (Vec<String>, Vec<String>)>>,
}

impl Registry {
    pub fn new(emit: Emit) -> Arc<Self> {
        Arc::new(Self { emit, list: Mutex::new(Vec::new()), control: Mutex::default(), active_owns: Mutex::default() })
    }

    fn set_active_owns(&self, id: &Arc<str>, primary: Vec<String>, narrow: Vec<String>) {
        if primary.is_empty() && narrow.is_empty() {
            return;
        }
        self.active_owns.lock().unwrap_or_else(PoisonError::into_inner).insert(id.clone(), (primary, narrow));
    }

    fn clear_active_owns(&self, id: &str) {
        self.active_owns.lock().unwrap_or_else(PoisonError::into_inner).remove(id);
    }

    fn active_owns_except(&self, exclude: &[Arc<str>]) -> Vec<(Vec<String>, Vec<String>)> {
        let active = self.active_owns.lock().unwrap_or_else(PoisonError::into_inner);
        active.iter().filter(|(id, _)| !exclude.iter().any(|skip| skip == *id)).map(|(_, scope)| scope.clone()).collect()
    }

    /// Register `id`'s live inbox once its child loop begins. Delivers any
    /// [`Command::StopWorker`] that arrived while `id` was still starting.
    fn register_running(&self, id: Arc<str>, inbox: mpsc::Sender<Inbox>) {
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(reason) = control.early_stops.remove(&id) {
            let _ = inbox.send(Inbox::Ui(Command::StopWorker { name: id.clone(), reason }));
        }
        control.inboxes.insert(id, inbox);
    }

    fn unregister_running(&self, id: &str) {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).inboxes.remove(id);
    }

    /// The user stops running agent `id`'s turn ([`Command::StopWorker`]),
    /// `reason` being its result. False when no such agent is active.
    pub fn stop_turn(&self, id: &str, reason: String) -> bool {
        let bare = id.trim_start_matches('@');
        let known = self.get(bare);
        let canonical = known.as_ref().map_or_else(|| Arc::<str>::from(bare), |agent| agent.id.clone());
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(inbox) = control.inboxes.get(&canonical)
            && inbox.send(Inbox::Ui(Command::StopWorker { name: canonical.clone(), reason: reason.clone() })).is_ok()
        {
            control.stopping.entry(canonical).or_insert(None);
            return true;
        }
        if known.is_some_and(|agent| matches!(agent.status, Status::Starting)) {
            control.early_stops.insert(canonical.clone(), reason);
            control.stopping.entry(canonical).or_insert(None);
            return true;
        }
        false
    }

    /// Whether `id` was told to stop and has not yet finished unwinding.
    pub fn is_stopping(&self, id: &str) -> bool {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).stopping.contains_key(id)
    }

    /// Queue `send_on` for `id` while it finishes stopping. Returns `Err(body)`
    /// if `id` already finished stopping before the lock was acquired.
    pub fn defer_after_stop(&self, id: &str, spawner: Arc<Spawner>, node: Option<NodePath>, body: String) -> Result<(), String> {
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = control.stopping.get_mut(id) else {
            return Err(body);
        };
        match slot {
            Some(prev) => {
                if prev.body != body {
                    prev.body = format!("{}\n\n{body}", prev.body);
                }
                prev.spawner = spawner;
                prev.node = node;
            }
            None => *slot = Some(PendingSendOn { spawner, node, body }),
        }
        Ok(())
    }

    fn has_pending_after_stop(&self, id: &str) -> bool {
        self.control.lock().unwrap_or_else(PoisonError::into_inner).stopping.get(id).is_some_and(Option::is_some)
    }

    fn finish_stopping(&self, id: &str) -> Option<PendingSendOn> {
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        control.early_stops.remove(id);
        control.stopping.remove(id).flatten()
    }

    fn clear_stopping(&self, id: &str) {
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        control.early_stops.remove(id);
        control.stopping.remove(id);
    }

    /// Nesting depth of `id` under the root session (1 for a direct child, 2
    /// for a grandchild, ...).
    fn depth_of(&self, id: &str) -> usize {
        let list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let mut depth = 1usize;
        let mut cursor = list
            .iter()
            .find(|agent| agent.id.eq_ignore_ascii_case(id) || agent.name.eq_ignore_ascii_case(id))
            .and_then(|agent| agent.parent.as_deref());
        while let Some(parent) = cursor {
            if depth >= 64 {
                break;
            }
            depth += 1;
            cursor = list
                .iter()
                .find(|agent| agent.id.eq_ignore_ascii_case(parent) || agent.name.eq_ignore_ascii_case(parent))
                .and_then(|agent| agent.parent.as_deref());
        }
        depth
    }

    /// A resumed session's earlier agents, as the bus saved them, listed
    /// again (finished, failed, stopped, or interrupted by dove's closing)
    /// with what each spent and how long it ran (`spent`), and published
    /// once.
    pub fn restore(&self, saved: Vec<SavedAgent>, spent: impl Fn(&str) -> (UiUsage, Option<u64>)) {
        if saved.is_empty() {
            return;
        }
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        for agent in saved {
            if list.iter().any(|known| known.id.eq_ignore_ascii_case(&agent.name)) {
                continue;
            }
            let (usage, ran_ms) = spent(&agent.name);
            list.push(Subagent { usage, ran_ms, ..restored(agent) });
        }
        (self.emit)(Event::Subagents(list.clone()));
    }

    /// The agents dove's closing cut off that nothing brings back (the
    /// user went on without them, or their parent isn't coming back) are
    /// stopped: nothing offers to resume them any more.
    pub fn settle_interrupted(&self) {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        for agent in list.iter_mut().filter(|agent| agent.status == Status::Interrupted) {
            agent.status = Status::Idle;
            changed = true;
        }
        if changed {
            (self.emit)(Event::Subagents(list.clone()));
        }
    }

    /// Register `name` (made unique case-insensitively), running definition
    /// `agent` (a copy of flow node `node`), under `parent`, and publish.
    #[allow(clippy::too_many_arguments)] // Mirrors `Subagent` fields initialized on registration.
    fn add(
        &self,
        name: &str,
        agent: &str,
        task: &str,
        role: Option<&str>,
        model: Option<&Model>,
        parent: Option<&Arc<str>>,
        node: Option<&NodePath>,
    ) -> Arc<str> {
        self.add_avoiding(name, &HashSet::new(), agent, task, role, model, parent, node)
    }

    /// Register `name` (made unique case-insensitively against both listed
    /// agents and lowercased `reserved` names), running definition `agent` (a
    /// copy of flow node `node`), under `parent`, and publish.
    #[allow(clippy::too_many_arguments)] // Mirrors `Subagent` fields initialized on registration.
    fn add_avoiding(
        &self,
        name: &str,
        reserved: &HashSet<String>,
        agent: &str,
        task: &str,
        role: Option<&str>,
        model: Option<&Model>,
        parent: Option<&Arc<str>>,
        node: Option<&NodePath>,
    ) -> Arc<str> {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let mut id = name.to_owned();
        let mut n = 2;
        while list.iter().any(|known| known.id.eq_ignore_ascii_case(&id)) || reserved.contains(&id.to_ascii_lowercase()) {
            id = format!("{name}-{n}");
            n += 1;
        }
        let id: Arc<str> = id.into();
        list.push(Subagent {
            id: id.clone(),
            name: id.to_string(),
            task: task.to_owned(),
            status: Status::Starting,
            usage: UiUsage::default(),
            role: role.map(Into::into),
            model: model.map(model_id),
            activity: None,
            parent: parent.cloned(),
            agent: Some(agent.into()),
            node: node.cloned(),
            isolated: false,
            ran_ms: None,
        });
        (self.emit)(Event::Subagents(list.clone()));
        id
    }

    /// Reconcile a freshly registered entry's id with the bus's canonical seat
    /// name if `join_child` had to deduplicate concurrently.
    fn rename(&self, old_id: &str, new_name: &str) -> Arc<str> {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let new_id: Arc<str> = new_name.into();
        if let Some(subagent) = list.iter_mut().find(|subagent| &*subagent.id == old_id) {
            subagent.id = new_id.clone();
            subagent.name = new_name.to_owned();
            (self.emit)(Event::Subagents(list.clone()));
        }
        new_id
    }

    /// An earlier agent of the session (finished or stopped) comes back
    /// under its name (listed again if this session hadn't listed it yet).
    fn revive(
        &self,
        name: &str,
        agent: &str,
        task: &str,
        role: Option<&str>,
        model: Option<&Model>,
        parent: Option<&Arc<str>>,
        node: Option<&NodePath>,
    ) -> Arc<str> {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(known) = list.iter_mut().find(|known| known.id.eq_ignore_ascii_case(name)) else {
            drop(list);
            return self.add(name, agent, task, role, model, parent, node);
        };
        known.task = task.to_owned();
        known.status = Status::Starting;
        known.role = role.map(Into::into);
        known.model = model.map(model_id);
        known.activity = None;
        known.isolated = false;
        known.ran_ms = None;
        known.parent = parent.cloned();
        known.agent = Some(agent.into());
        known.node = node.cloned();
        let id = known.id.clone();
        (self.emit)(Event::Subagents(list.clone()));
        id
    }

    /// Apply `change` and publish, unless it changed nothing.
    fn update(&self, id: &str, change: impl FnOnce(&mut Subagent)) {
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(subagent) = list.iter_mut().find(|subagent| &*subagent.id == id) {
            let before = subagent.clone();
            change(subagent);
            if *subagent != before {
                (self.emit)(Event::Subagents(list.clone()));
            }
        }
    }

    /// Forget `id` (an agent that leaves no trace) and publish.
    fn remove(&self, id: &str) {
        self.clear_active_owns(id);
        self.clear_stopping(id);
        let mut list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|subagent| &*subagent.id != id);
        (self.emit)(Event::Subagents(list.clone()));
    }

    /// What `id` has used so far: nothing for an agent that just started,
    /// its earlier life's total for one that was sent on.
    fn usage_of(&self, id: &str) -> UiUsage {
        let list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        list.iter().find(|subagent| &*subagent.id == id).map(|subagent| subagent.usage.clone()).unwrap_or_default()
    }

    /// Agent matching `id` (or name, case-insensitively) as listed.
    pub fn get(&self, id: &str) -> Option<Subagent> {
        let list = self.list.lock().unwrap_or_else(PoisonError::into_inner);
        list.iter().find(|subagent| subagent.id.eq_ignore_ascii_case(id) || subagent.name.eq_ignore_ascii_case(id)).cloned()
    }

    /// Pass an event to the session's UI.
    fn forward(&self, event: Event) {
        (self.emit)(event);
    }
}

/// A saved agent as `Event::Subagents` lists it.
fn restored(agent: SavedAgent) -> Subagent {
    let status = match agent.status.as_str() {
        "done" => Status::Done,
        "failed" => Status::Failed("failed".into()),
        // Stopped on purpose: by the user, its lead, or its parent's end.
        "stopped" => Status::Idle,
        // Another dove process has the session open: it runs there (here
        // the bus marks a `running` one `interrupted` on resume).
        "running" => Status::Working,
        _ => Status::Interrupted,
    };
    Subagent {
        id: agent.name.as_str().into(),
        name: agent.name,
        task: agent.task,
        status,
        usage: UiUsage::default(),
        role: agent.role.map(Into::into),
        model: None,
        activity: agent.activity,
        parent: agent.parent.map(Into::into),
        agent: Some(agent.agent.into()),
        node: agent.node,
        isolated: agent.spec.as_deref().and_then(|spec| serde_json::from_str::<StartedAs>(spec).ok()).is_some_and(|how| how.isolated),
        ran_ms: None,
    }
}

/// What a task item runs as, worked out before the batch starts.
struct Plan {
    def: AgentDef,
    model: Model,
    effort: Option<Effort>,
    /// Its own Auto ([`Spawner::auto`]).
    auto: Option<AutoEffort>,
    role: Option<String>,
    /// The flow node it is a copy of, in the flow the batch started on.
    node: NodePath,
    flow: Arc<Compiled>,
    /// True when a child asked its parent back over a `both_ways` "can ask" wire.
    ask_back: bool,
}

/// One task item, ready to run: its id, spec, plan and seat on the bus.
struct Job {
    id: Arc<str>,
    spec: TaskSpec,
    plan: Result<Plan, String>,
    seat: Option<Arc<Member>>,
    /// Nesting depth under the root session (1 for a direct child, 2 for a
    /// grandchild, ...).
    depth: usize,
    /// What a revived agent continues from.
    revival: Option<Revival>,
    /// Brought back to answer this question (its id): no continuation, and
    /// its result answers it.
    answers: Option<i64>,
    /// Started directly by the flow (`run_node`), not delegated via `task`.
    flow_copy: bool,
    /// Optional canonical lane-order merge ticket from a `Parallel` fan-out.
    merge_ticket: Mutex<Option<LaneMergeTicket>>,
    /// RAII guard removing this worker's entry from `Registry::active_owns`
    /// when it finishes, is refused, aborts, or drops.
    owns_guard: Mutex<Option<ActiveOwnsGuard>>,
}

/// Clears a non-isolated worker's active `owns` entry on drop so panics,
/// aborts, or thread-spawn failures can never leave stale ownership scopes.
struct ActiveOwnsGuard {
    registry: Arc<Registry>,
    id: Arc<str>,
}

impl Drop for ActiveOwnsGuard {
    fn drop(&mut self) {
        self.registry.clear_active_owns(&self.id);
    }
}

/// Combine a flow node's static `owns` with the lead's per-task `spec.owns`.
///
/// - When only one is non-empty, it becomes the primary `owns` list.
/// - When both are non-empty and differ, both are kept so runtime checks
///   require every mutated path to satisfy BOTH allow-lists (intersection:
///   neither layer can broaden the other).
pub(crate) fn combine_owns(node_owns: &[String], spec_owns: &[String]) -> (Vec<String>, Vec<String>) {
    match (node_owns.is_empty(), spec_owns.is_empty()) {
        (true, true) => (Vec::new(), Vec::new()),
        (false, true) => (node_owns.to_vec(), Vec::new()),
        (true, false) => (spec_owns.to_vec(), Vec::new()),
        (false, false) if node_owns == spec_owns => (node_owns.to_vec(), Vec::new()),
        (false, false) => (node_owns.to_vec(), spec_owns.to_vec()),
    }
}

/// Held concurrency seat (flow gate or batch slot), dropped once the agent
/// finishes its turns and continuation so waiting on an ordered merge barrier
/// can never starve earlier lanes of a concurrency seat.
struct SeatGuard {
    _flow: Option<crate::flow::Admission>,
    _call: Option<Slot>,
}

impl SeatGuard {
    fn flow(seat: Option<crate::flow::Admission>) -> Self {
        Self { _flow: seat, _call: None }
    }

    fn call(slot: Option<Slot>) -> Self {
        Self { _flow: None, _call: slot }
    }

    fn flow_seat(&self) -> Option<crate::flow::SeatHandle> {
        self._flow.as_ref().map(Admission::handle)
    }
}

/// What the session saved of an agent that `resume` brings back.
struct Revival {
    /// Its transcript.
    history: Vec<Entry>,
    /// The preamble it ran with; `None` when it was saved before preambles
    /// were kept.
    preamble: Option<String>,
    /// It had yielded, rather than been stopped.
    finished: bool,
    /// dove's closing cut it off and `Command::Resume` brings it back
    /// ([`Spawner::resume`]), with the cut-off agents under it, which it
    /// brings back in turn.
    cut_off: Option<Vec<SavedAgent>>,
    /// The user wrote to it after it ended ([`Spawner::send_on`]): their
    /// message is its next instruction.
    by_user: bool,
}

/// How an agent was started, as its row keeps it (`flock_agents.spec`): a
/// revival starts it the same way, unless its `task` item says otherwise.
#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct StartedAs {
    /// The item's `model`, as written.
    model: Option<String>,
    effort: Option<Effort>,
    output_schema: Option<Json>,
    /// It got a copy of the project of its own: its item asked for one, or
    /// its definition gives its agents one.
    isolated: bool,
    /// How its change goes back, as fixed when it started ([`MergeMode::name`]).
    merge: Option<String>,
    /// Project-relative ownership globs passed on its `task` item.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    owns: Vec<String>,
}

impl StartedAs {
    fn of(spec: &TaskSpec, def_isolated: bool, merge: MergeMode) -> Self {
        Self {
            model: spec.model.clone(),
            effort: spec.effort,
            output_schema: spec.output_schema.clone(),
            isolated: spec.isolated || def_isolated,
            merge: Some(merge.name().to_owned()),
            owns: spec.owns.clone(),
        }
    }

    /// `spec`, a revival's item, with what it doesn't say itself.
    fn fill(self, spec: &mut TaskSpec) {
        spec.model = spec.model.take().or(self.model);
        spec.effort = spec.effort.or(self.effort);
        spec.output_schema = spec.output_schema.take().or(self.output_schema);
        spec.isolated |= self.isolated;
        spec.merge = spec.merge.or_else(|| self.merge.as_deref().and_then(MergeMode::parse));
        if spec.owns.is_empty() {
            spec.owns = self.owns;
        }
    }
}

/// Room for [`MAX_CONCURRENCY`] running agents of one `task` call.
#[derive(Default)]
struct Slots {
    taken: Mutex<usize>,
    freed: Condvar,
}

/// A taken slot, given back when dropped.
struct Slot(Arc<Slots>);

impl Slots {
    /// Wait for a free slot; `None` when `abort` fires first.
    fn take(self: &Arc<Self>, abort: &AbortSignal) -> Option<Slot> {
        let mut taken = self.taken.lock().unwrap_or_else(PoisonError::into_inner);
        while *taken >= MAX_CONCURRENCY {
            if abort.is_aborted() {
                return None;
            }
            taken = self.freed.wait_timeout(taken, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
        *taken += 1;
        Some(Slot(self.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *self.0.taken.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.freed.notify_one();
    }
}

/// The `task` calls of one response: the slots each call's agents share,
/// and the agents started while their call streamed.
#[derive(Default)]
pub(crate) struct Calls {
    calls: Mutex<HashMap<String, CallAgents>>,
    /// What dropped agents used, until the agent loop counts it.
    dropped: Mutex<Vec<Usage>>,
}

impl Calls {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, CallAgents>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Default)]
struct CallAgents {
    slots: Arc<Slots>,
    /// The `context` its early agents started with.
    context: String,
    early: Vec<Early>,
    /// How many early agents it adopted edit the lead's tree.
    editing: usize,
}

/// An agent started while its call streamed, until the call adopts it.
struct Early {
    /// Its item's index in the call, and the item.
    index: usize,
    spec: TaskSpec,
    started: Started,
    id: Arc<str>,
    seat: Option<Arc<Member>>,
    edits: bool,
    /// Stops it alone; its parent's cancel and end fire it too.
    abort: AbortSignal,
    thread: thread::JoinHandle<TaskResult>,
}

/// Spawns the children of one agent, from a snapshot of its state when the
/// batch started.
#[derive(Clone)]
pub(crate) struct Spawner {
    pub shared: Arc<Shared>,
    pub cwd: PathBuf,
    /// The parent's model and effort: the anchor for roles and the
    /// fallback for children.
    pub model: Option<Model>,
    pub effort: Option<Effort>,
    /// The parent runs Auto: its helpers start at its level and run Auto
    /// too (this is theirs to start from), unless something pins theirs.
    pub auto: Option<AutoEffort>,
    /// The parent's policies, without its session grants.
    pub policy: ApprovalPolicy,
    pub depth: usize,
    pub registry: Arc<Registry>,
    pub snapshots: Arc<EditStore>,
    pub artifacts_dir: PathBuf,
    /// The session's scratch folder, shared with its workers.
    pub scratch: Arc<Scratch>,
    /// The parent's seat on the Flock bus; its workers join under it.
    pub flock: Option<Arc<Member>>,
    /// Stops the parent's background agents (its cancel, its end).
    pub background_abort: AbortSignal,
    /// The session's approval desk: children's requests reach its UI.
    pub desk: Option<Arc<Desk>>,
    /// The parent's name; `None` for the lead.
    pub parent: Option<Arc<str>>,
    /// The session's id (or a stand-in): isolated agents' copies live in
    /// `agent_dir/worktrees/<session>`.
    pub session: String,
    /// The `task` calls it ran or is about to run.
    pub calls: Arc<Calls>,
    /// The flow node whose children it spawns (`None`: the conductor,
    /// which runs nodes by path, [`Self::run_node`]).
    pub node: Option<NodePath>,
    /// The flow run its agents belong to: its gates, budget and events.
    pub run: Option<Arc<FlowRun>>,
    /// The parent agent's own flow seat handle (if seated in a flow run),
    /// yielded while parked inside a blocking [`SubagentSpawner::run_batch`].
    pub seat: Option<SeatHandle>,
    /// The parent's static system block: its children send it byte for
    /// byte, so their first request reads the cache the lead wrote.
    pub static_block: Option<String>,
    /// The parent was asked for a review (by the user, or in its own
    /// assignment): review agents start whatever the change.
    pub review_asked: bool,
    /// The user asked the lead to work alone without a team or subagents:
    /// every `task` call is declined.
    pub solo_asked: bool,
}

impl SubagentSpawner for Spawner {
    fn run_batch(&self, call: &str, context: &str, tasks: Vec<TaskSpec>, abort: &AbortSignal) -> Vec<TaskResult> {
        let jobs = self.prepare(tasks);
        let (slots, _) = self.call_slots(call);
        // Release the parent's flow seat while parked waiting on children so
        // nested tasks cannot deadlock on `max_agents` or `copies`.
        let _yielded = self.seat.as_ref().map(|seat| seat.yield_seat(abort));
        // The tool call returns the results; the bus copy is history.
        self.run_jobs(&jobs, context, &slots, 0, abort, true)
    }

    fn spawn_batch(&self, call: &str, context: &str, tasks: Vec<TaskSpec>) -> Vec<Started> {
        self.spawn_batch_with(call, context, tasks, |run| thread::Builder::new().name("dove-flock-batch".into()).spawn(run))
    }

    fn adopt(&self, call: &str, context: &str, tasks: &[TaskSpec]) -> Vec<Option<Started>> {
        let mut adopted = vec![None; tasks.len()];
        let (seats, dropped) = {
            let mut calls = self.calls.lock();
            let Some(entry) = calls.get_mut(call) else { return adopted };
            let early = std::mem::take(&mut entry.early);
            let (kept, dropped): (Vec<Early>, Vec<Early>) =
                early.into_iter().partition(|early| entry.context == context && tasks.get(early.index) == Some(&early.spec));
            let mut seats = Vec::new();
            for early in kept {
                entry.editing += usize::from(early.edits);
                adopted[early.index] = Some(early.started);
                seats.extend(early.seat);
            }
            (seats, dropped)
        };
        for seat in seats {
            seat.adopt();
        }
        // Before the rest start: their names are free again.
        self.drop_early(dropped);
        adopted
    }

    fn declined(&self, tasks: &[TaskSpec]) -> Option<String> {
        if !self.shared.flow().is_builtin() {
            return None;
        }
        if let Some(note) = policy::solo_declined(tasks, self.solo_asked) {
            return Some(note);
        }
        // The run's own change: what was uncommitted before it isn't its.
        policy::review_declined(tasks, self.review_asked, || self.run.as_ref().and_then(|run| run.measure().into_change()))
    }

    fn active_owns(&self, call: &str) -> Vec<(Vec<String>, Vec<String>)> {
        let exclude: Vec<Arc<str>> = {
            let calls = self.calls.lock();
            calls.get(call).map(|entry| entry.early.iter().map(|early| early.id.clone()).collect()).unwrap_or_default()
        };
        self.registry.active_owns_except(&exclude)
    }
}

/// What `spawn_batch` reports of `job`.
fn started_of(job: &Job) -> Started {
    Started {
        id: job.id.to_string(),
        agent: job.spec.agent.clone().unwrap_or_else(|| DEFAULT_AGENT.to_owned()),
        model: job.plan.as_ref().ok().map(|plan| match plan.effort {
            Some(effort) => format!("{}:{}", model_id(&plan.model), effort_name(effort)),
            None => model_id(&plan.model).to_string(),
        }),
        error: job.plan.as_ref().err().cloned(),
    }
}

impl Spawner {
    /// Start `spec`, item `index` of `call`, while the call still streams:
    /// as the finished call would start it, but on its own, so that it can
    /// be dropped ([`Self::settle`]) or adopted ([`SubagentSpawner::adopt`]).
    /// Until then, however it ends, it tells nobody ([`Member::hold`]).
    /// Whether another agent of the call will edit the lead's tree too
    /// isn't known yet, so one that edits it is told it shares it.
    pub fn start_early(&self, call: &str, context: &str, index: usize, spec: TaskSpec) {
        self.start_early_with(call, context, index, spec, |run| thread::Builder::new().name("dove-flock-early".into()).spawn(run));
    }

    fn start_early_with(
        &self,
        call: &str,
        context: &str,
        index: usize,
        mut spec: TaskSpec,
        spawn: impl FnOnce(Box<dyn FnOnce() -> TaskResult + Send>) -> std::io::Result<thread::JoinHandle<TaskResult>>,
    ) {
        // One the call will refuse (not an agent this one hands work to, or
        // a review it declines) never starts.
        if self.agent_name(&self.shared.flow(), index, &spec).is_err() || self.declined(std::slice::from_ref(&spec)).is_some() {
            return;
        }
        if !spec.isolated && !spec.owns.is_empty() {
            let active = self.registry.active_owns_except(&[]);
            if active.iter().any(|(primary, narrow)| crate::tools::task::owns_overlaps_scope(&spec.owns, primary, narrow)) {
                spec.isolated = true;
            }
        }
        let Some(job) = self.prepare(vec![spec.clone()]).pop() else { return };
        if job.plan.is_err() {
            self.registry.remove(&job.id);
            return;
        }
        let (started, edits, id, seat) = (started_of(&job), edits_lead_tree(&job), job.id.clone(), job.seat.clone());
        if let Some(seat) = &seat {
            seat.hold();
        }
        let slots = {
            let mut calls = self.calls.lock();
            let entry = calls.entry(call.to_owned()).or_default();
            if entry.early.is_empty() {
                entry.context = context.to_owned();
            }
            entry.slots.clone()
        };
        let abort = self.background_abort.linked();
        let (spawner, own, context) = (self.clone(), abort.clone(), context.to_owned());
        let job = Arc::new(job);
        let run_job = Arc::clone(&job);
        let spawned = spawn(Box::new(move || {
            let _abort_on_drop = AbortOnDrop(own.clone());
            spawner.run_seated(&run_job, &context, &slots, true, &own, false)
        }));
        let thread = match spawned {
            Ok(thread) => thread,
            Err(error) => {
                log::error!("can't start {id} early: {error}");
                self.discard_unspawned(&job, &format!("could not start thread: {error}"));
                return;
            }
        };
        let early = Early { index, spec, started, id, seat, edits, abort, thread };
        self.calls.lock().entry(call.to_owned()).or_default().early.push(early);
    }

    fn spawn_batch_with(
        &self,
        call: &str,
        context: &str,
        tasks: Vec<TaskSpec>,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> Vec<Started> {
        let jobs = Arc::new(self.prepare(tasks));
        let mut started: Vec<Started> = jobs.iter().map(started_of).collect();
        let (slots, editing) = self.call_slots(call);
        let spawner = self.clone();
        let context = context.to_owned();
        let run_jobs = Arc::clone(&jobs);
        let spawned = spawn(Box::new(move || {
            let abort = spawner.background_abort.clone();
            spawner.run_jobs(&run_jobs, &context, &slots, editing, &abort, false);
        }));
        if let Err(error) = spawned {
            log::error!("can't start the background batch: {error}");
            self.fail_unspawned(&jobs, &mut started, &error);
        }
        started
    }

    /// Clean up an early job whose OS thread could not be started: leave no
    /// ghost entry in the registry or live seat on the bus so the finished
    /// `task` call tries normally (or drops cleanly if the call never runs).
    fn discard_unspawned(&self, job: &Job, reason: &str) {
        self.registry.remove(&job.id);
        if let Some(ticket) = job.merge_ticket.lock().unwrap_or_else(PoisonError::into_inner).take() {
            ticket.skip(job.id.to_string(), reason.to_owned());
        }
        if let Some(seat) = &job.seat {
            seat.discard();
        }
    }

    /// Clean up prepared jobs whose background OS thread failed to spawn so
    /// neither `Registry` nor the Flock bus is left with a permanent
    /// `Status::Starting` ghost seat, and reflect the error in `started`.
    fn fail_unspawned(&self, jobs: &[Job], started: &mut [Started], error: &std::io::Error) {
        let reason = format!("could not start thread: {error}");
        for (job, entry) in jobs.iter().zip(started.iter_mut()) {
            if job.plan.is_err() {
                continue;
            }
            if entry.error.is_none() {
                entry.error = Some(reason.clone());
            }
            self.registry.update(&job.id, |subagent| subagent.status = Status::Failed(reason.as_str().into()));
            if let (Some(run), Ok(plan)) = (&self.run, &job.plan) {
                run.copy_state(&plan.node, &job.id, NodeState::Failed(reason.as_str().into()));
            }
            if let Some(ticket) = job.merge_ticket.lock().unwrap_or_else(PoisonError::into_inner).take() {
                ticket.skip(job.id.to_string(), reason.clone());
            }
            if let Some(seat) = &job.seat {
                seat.fail();
            }
        }
    }

    /// The call's id changed (it was made unique) after its agents started.
    pub fn rename_call(&self, from: &str, to: &str) {
        let mut calls = self.calls.lock();
        if let Some(call) = calls.remove(from) {
            calls.insert(to.to_owned(), call);
        }
    }

    /// Drop every agent started early that no call adopted, and forget the
    /// calls. Returns what the agents dropped since the last time used.
    pub fn settle(&self) -> Vec<Usage> {
        let early: Vec<Early> = self.calls.lock().drain().flat_map(|(_, call)| call.early).collect();
        self.drop_early(early);
        std::mem::take(&mut *self.calls.dropped.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Stop `agents` without a trace: they tell nobody and leave the
    /// registry, the bus and the saved agents; what they used is kept.
    fn drop_early(&self, agents: Vec<Early>) {
        for agent in &agents {
            self.registry.remove(&agent.id);
            if let Some(seat) = &agent.seat {
                seat.discard();
            }
            agent.abort.abort();
        }
        let used: Vec<Usage> = agents.into_iter().filter_map(|agent| agent.thread.join().ok()).map(|result| result.usage).collect();
        self.calls.dropped.lock().unwrap_or_else(PoisonError::into_inner).extend(used);
    }

    /// `call`'s slots, and how many agents it adopted edit the lead's tree.
    fn call_slots(&self, call: &str) -> (Arc<Slots>, usize) {
        let mut calls = self.calls.lock();
        let entry = calls.entry(call.to_owned()).or_default();
        (entry.slots.clone(), entry.editing)
    }

    /// Register every item (so `Event::Subagents` lists it) and seat it on
    /// the bus before any starts, so peers can reach each other from their
    /// first step.
    fn prepare(&self, tasks: Vec<TaskSpec>) -> Vec<Job> {
        self.prepare_with(tasks, None)
    }

    /// [`Self::prepare`]; `fixed`: every item runs that node, whoever its
    /// parent may hand work to (the conductor, a continuation's sibling).
    fn prepare_with(&self, tasks: Vec<TaskSpec>, fixed: Option<&NodePath>) -> Vec<Job> {
        self.prepare_items(tasks.into_iter().map(|spec| (spec, None)).collect(), fixed)
    }

    /// [`Self::prepare_with`], each item with the cut-off agents under it
    /// when `Command::Resume` brings it back ([`Revival::cut_off`]).
    fn prepare_items(&self, tasks: Vec<(TaskSpec, Option<Vec<SavedAgent>>)>, fixed: Option<&NodePath>) -> Vec<Job> {
        let flow = self.shared.flow();
        // Names the session's earlier or currently live agents use stay theirs
        // (any finished one can be revived under its own; fresh names are
        // deduplicated case-insensitively so Registry, Bus, SQLite, and
        // APFS/NTFS worktrees never diverge or collide).
        let mut taken: HashSet<String> = self
            .flock
            .as_ref()
            .map(|parent| parent.saved_names().into_iter().chain(parent.live_names()).map(|name| name.to_ascii_lowercase()).collect())
            .unwrap_or_default();
        tasks
            .into_iter()
            .enumerate()
            .map(|(index, (mut spec, cut_off))| {
                let mut revival = None;
                let mut revived_parent: Option<Arc<str>> = None;
                let mut peers = None;
                let mut failure = None;
                if let Some(name) = spec.resume.clone() {
                    match self.flock.as_ref().map(|parent| parent.saved(&name)) {
                        Some(Ok((saved, history))) => {
                            spec.agent.get_or_insert(saved.agent);
                            if spec.role.is_none() {
                                spec.role = saved.role;
                            }
                            spec.name = Some(saved.name);
                            revived_parent =
                                saved.parent.map(Into::into).or_else(|| self.registry.get(&name).and_then(|agent| agent.parent));
                            match saved.spec.as_deref().map(serde_json::from_str::<StartedAs>) {
                                Some(Ok(how)) => how.fill(&mut spec),
                                Some(Err(error)) => log::warn!("flock: how @{name} was started is unreadable: {error}"),
                                None => {}
                            }
                            peers = saved.peers;
                            revival = Some(Revival {
                                history,
                                preamble: saved.preamble,
                                finished: saved.status == "done",
                                cut_off,
                                by_user: false,
                            });
                        }
                        Some(Err(error)) => failure = Some(error),
                        None => failure = Some("Resuming an agent needs the Flock bus.".to_owned()),
                    }
                }
                let resolved = match fixed {
                    Some(node) => {
                        flow.agent(node).map(|agent| agent.def.name.clone()).ok_or_else(|| format!("No agent node `{node}` in this flow."))
                    }
                    None => self.agent_name(&flow, index, &spec),
                };
                let agent = match &resolved {
                    Ok(agent) => agent.clone(),
                    Err(_) => spec.agent.clone().unwrap_or_else(|| DEFAULT_AGENT.to_owned()),
                };
                spec.agent = Some(agent.clone());
                let name = spec
                    .name
                    .clone()
                    .or_else(|| spec.resume.as_deref().map(|resume| resume.trim_start_matches('@').to_owned()))
                    .unwrap_or_else(|| default_name(&agent, index));
                if let Err(reason) = crate::tools::util::validate_agent_name(&name) {
                    failure = failure.or_else(|| Some(format!("Invalid agent name `{}`: {reason}", name.escape_debug())));
                }
                let mut plan = match (failure, resolved) {
                    (Some(error), _) | (None, Err(error)) => Err(error),
                    (None, Ok(agent)) => self.plan(&flow, fixed, &agent, &spec),
                };
                let effective_parent = revived_parent.as_ref().or(self.parent.as_ref());
                let under = revived_parent.as_deref().filter(|_| revived_parent.as_deref() != self.parent.as_deref());
                let depth = match under {
                    Some(parent_name) => self.registry.depth_of(parent_name) + 1,
                    None => self.depth + 1,
                };
                let (id, seat) = if spec.resume.is_some() {
                    // Never mutate the Registry when a resume fails (live
                    // workers would be clobbered, typos would add phantoms).
                    match (&self.flock, &plan) {
                        (Some(parent), Ok(planned)) => {
                            let bus_role = planned.role.as_deref().or(planned.def.role.as_deref()).unwrap_or(&planned.def.name);
                            match parent.try_join_revived_under(
                                under,
                                &name,
                                bus_role,
                                &model_id(&planned.model),
                                Some(planned.node.clone()),
                            ) {
                                Ok(seat) => {
                                    let id = self.registry.revive(
                                        seat.name(),
                                        &agent,
                                        &spec.task,
                                        planned.role.as_deref(),
                                        Some(&planned.model),
                                        effective_parent,
                                        Some(&planned.node),
                                    );
                                    (id, Some(seat))
                                }
                                Err(error) => {
                                    plan = Err(error);
                                    (Arc::from(name.as_str()), None)
                                }
                            }
                        }
                        _ => (Arc::from(name.as_str()), None),
                    }
                } else {
                    let (role, model, node) = match &plan {
                        Ok(planned) => (planned.role.as_deref(), Some(&planned.model), Some(&planned.node)),
                        Err(_) => (None, None, None),
                    };
                    let mut id = self.registry.add_avoiding(&name, &taken, &agent, &spec.task, role, model, self.parent.as_ref(), node);
                    if let Err(error) = &plan {
                        self.registry.update(&id, |subagent| subagent.status = Status::Failed(error.as_str().into()));
                    }
                    let seat = match (&self.flock, &plan) {
                        (Some(parent), Ok(planned)) => {
                            let bus_role = planned.role.as_deref().or(planned.def.role.as_deref()).unwrap_or(&planned.def.name);
                            let seat = parent.join_child(&id, bus_role, &model_id(&planned.model), Some(planned.node.clone()));
                            if seat.name() != &*id {
                                id = self.registry.rename(&id, seat.name());
                            }
                            Some(seat)
                        }
                        _ => None,
                    };
                    (id, seat)
                };
                if plan.is_ok() || spec.resume.is_none() {
                    taken.insert(id.to_ascii_lowercase());
                }
                if let (Some(run), Ok(planned)) = (&self.run, &plan) {
                    run.copy_state(&planned.node, &id, NodeState::Queued);
                }
                if let (Some(seat), Ok(planned)) = (&seat, &plan) {
                    if let Some(peers) = &peers {
                        seat.revive_prompt_block(peers);
                    }
                    if revival.is_some() {
                        seat.goes_on();
                    }
                    match under {
                        Some(parent_name) => {
                            seat.record_start_under(&planned.def.name, planned.role.as_deref(), &spec.task, Some(parent_name))
                        }
                        None => seat.record_start(&planned.def.name, planned.role.as_deref(), &spec.task),
                    }
                    match serde_json::to_string(&StartedAs::of(&spec, planned.def.isolated, self.merge_mode(&spec, planned))) {
                        Ok(how) => seat.record_spec(&how),
                        Err(error) => log::warn!("flock: can't save how @{id} was started: {error}"),
                    }
                    // The tasks it held when dove closed are its own again.
                    if revival.as_ref().is_some_and(|revival| revival.cut_off.is_some()) {
                        seat.reclaim();
                    }
                }
                let owns_guard = match &plan {
                    Ok(plan) if !(spec.isolated || plan.def.isolated) => {
                        let node_owns = plan.flow.agent(&plan.node).map_or(&[][..], |n| n.owns.as_slice());
                        let (primary, narrow) = combine_owns(node_owns, &spec.owns);
                        if !primary.is_empty() || !narrow.is_empty() {
                            self.registry.set_active_owns(&id, primary, narrow);
                            Some(ActiveOwnsGuard { registry: self.registry.clone(), id: id.clone() })
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                Job {
                    id,
                    spec,
                    plan,
                    seat,
                    depth,
                    revival,
                    answers: None,
                    flow_copy: false,
                    merge_ticket: Mutex::new(None),
                    owns_guard: Mutex::new(owns_guard),
                }
            })
            .collect()
    }

    /// `Command::Resume`: the agents of `cut` (what dove's closing cut off
    /// under this spawner's agent) that it had started itself go on in the
    /// background, each from its own transcript with the assignment it had,
    /// and each bringing back the ones it had started in turn. The rest
    /// (their parent isn't coming back) stay stopped.
    pub fn resume(&self, cut: Vec<SavedAgent>) -> Vec<Started> {
        self.resume_with(cut, |run| thread::Builder::new().name("dove-flock-resume".into()).spawn(run))
    }

    fn resume_with(
        &self,
        cut: Vec<SavedAgent>,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> Vec<Started> {
        let (own, _) = resuming::split(cut, self.parent.as_deref());
        if own.is_empty() {
            return Vec::new();
        }
        let tasks = own
            .into_iter()
            .map(|(agent, below)| {
                // The rest of how it was started comes from its saved row.
                let spec = TaskSpec { task: agent.task, resume: Some(agent.name), ..TaskSpec::default() };
                (spec, Some(below))
            })
            .collect();
        let jobs = Arc::new(self.prepare_items(tasks, None));
        let mut started: Vec<Started> = jobs.iter().map(started_of).collect();
        let (slots, editing) = self.call_slots(&format!("resume-{}", uuid::Uuid::now_v7()));
        let spawner = self.clone();
        let run_jobs = Arc::clone(&jobs);
        let spawned = spawn(Box::new(move || {
            let abort = spawner.background_abort.clone();
            spawner.run_jobs(&run_jobs, "", &slots, editing, &abort, false);
        }));
        if let Err(error) = spawned {
            log::error!("can't start the resumed agents: {error}");
            self.fail_unspawned(&jobs, &mut started, &error);
        }
        started
    }

    /// The user writes `text` to `name`, an agent this spawner's agent
    /// started that finished or was stopped (`node`: its flow node), so
    /// nothing would read a message ([`Command::Message`]): it goes on
    /// from its own transcript in the background with `text` as its next
    /// instruction, its result going to its parent as before.
    pub fn send_on(&self, name: &str, node: Option<&NodePath>, text: String) -> Started {
        self.send_on_with(name, node, text, |run| thread::Builder::new().name("dove-flock-send-on".into()).spawn(run))
    }

    fn send_on_with(
        &self,
        name: &str,
        node: Option<&NodePath>,
        text: String,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<thread::JoinHandle<()>>,
    ) -> Started {
        // Ad-hoc user revivals run outside any flow run so a stopped, settled,
        // or capped run never aborts them, blocks them on ask limits, or
        // re-triggers downstream flow continuations.
        let spawner = Self { run: None, ..self.clone() };
        let name = name.trim_start_matches('@');
        // Its list row keeps the assignment it was started with.
        let assignment = spawner.registry.get(name).map(|agent| agent.task);
        let spec = TaskSpec { task: text, resume: Some(name.to_owned()), ..TaskSpec::default() };
        let mut jobs = spawner.prepare_items(vec![(spec, None)], node);
        for job in &mut jobs {
            if job.plan.is_err() {
                continue;
            }
            if let Some(revival) = &mut job.revival {
                revival.by_user = true;
            }
            if let Some(task) = assignment.clone() {
                spawner.registry.update(&job.id, |subagent| subagent.task = task);
            }
        }
        let jobs = Arc::new(jobs);
        let mut started: Vec<Started> = jobs.iter().map(started_of).collect();
        if started.first().is_some_and(|first| first.error.is_some()) {
            return started.into_iter().next().unwrap();
        }
        let (slots, editing) = spawner.call_slots(&format!("message-{}", uuid::Uuid::now_v7()));
        let spawn_spawner = spawner.clone();
        let run_jobs = Arc::clone(&jobs);
        let spawned = spawn(Box::new(move || {
            let abort = spawn_spawner.background_abort.clone();
            spawn_spawner.run_jobs(&run_jobs, "", &slots, editing, &abort, false);
        }));
        if let Err(error) = spawned {
            log::error!("can't start @{name} again: {error}");
            spawner.fail_unspawned(&jobs, &mut started, &error);
        }
        started.into_iter().next().unwrap_or_else(|| Started {
            id: name.to_owned(),
            agent: DEFAULT_AGENT.to_owned(),
            model: None,
            error: Some("It could not be started again.".to_owned()),
        })
    }

    /// The agent `spec` (item `index`) names among this spawner's node's
    /// children: in the built-in flow `worker` when it names none, as
    /// Flock always did; in a user's flow the only child when there is one.
    fn agent_name(&self, flow: &Compiled, index: usize, spec: &TaskSpec) -> Result<String, String> {
        if flow.is_builtin() {
            return Ok(spec.agent.clone().unwrap_or_else(|| DEFAULT_AGENT.to_owned()));
        }
        let roster: Vec<String> = flow.children_of(self.node.as_ref()).iter().map(|child| child.def.name.clone()).collect();
        roster_agent(index, spec.agent.as_deref(), &roster)
    }

    /// Run `jobs` to completion, each once it has a seat (its run's, else
    /// a slot of its call); results in job order. `editing`: the call's
    /// agents already running that edit the lead's tree.
    fn run_jobs(
        &self,
        jobs: &[Job],
        context: &str,
        slots: &Arc<Slots>,
        editing: usize,
        abort: &AbortSignal,
        quiet: bool,
    ) -> Vec<TaskResult> {
        // Two or more of them editing the lead's tree at once: each is told.
        let shared_tree = editing + jobs.iter().filter(|job| edits_lead_tree(job)).count() >= 2;
        let results: Vec<Mutex<Option<TaskResult>>> = jobs.iter().map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        // A run's gates queue its copies (each listed as queued meanwhile).
        let workers = if self.run.is_some() { jobs.len() } else { jobs.len().min(MAX_CONCURRENCY) };
        let run_worker = || {
            loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(job) = jobs.get(index) else { return };
                let result = self.run_seated(job, context, slots, shared_tree, abort, quiet);
                *results[index].lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            }
        };
        if workers <= 1 {
            run_worker();
        } else {
            thread::scope(|scope| {
                for _ in 1..workers {
                    if let Err(error) = thread::Builder::new().name("dove-flock-worker".into()).spawn_scoped(scope, run_worker) {
                        log::error!("can't start a flock worker thread (continuing on remaining threads): {error}");
                        break;
                    }
                }
                run_worker();
            });
        }
        results.into_iter().map(|result| result.into_inner().unwrap_or_else(PoisonError::into_inner).expect("every task ran")).collect()
    }

    /// Run `job` once it has a seat: its run's (copies at once of its node,
    /// agents at once of the run), else a slot of its call. Stopped while
    /// it waited, it ends as stopped all the same; refused by a limit of its
    /// run (a team's, a "can ask" wire's), it ends failed with why.
    fn run_seated(&self, job: &Job, context: &str, slots: &Arc<Slots>, shared_tree: bool, abort: &AbortSignal, quiet: bool) -> TaskResult {
        match (&self.run, &job.plan) {
            (Some(run), Ok(plan)) => match run.admit(&plan.node, job.flow_copy, abort) {
                Ok(seat) => self.run_one(job, context, shared_tree, abort, quiet, SeatGuard::flow(seat)),
                Err(why) => {
                    // Release any ordered-merge lane slot immediately so later lanes never block.
                    if let Some(ticket) = job.merge_ticket.lock().unwrap_or_else(PoisonError::into_inner).take() {
                        ticket.skip(job.id.to_string(), format!("refused: {why}"));
                    }
                    drop(job.owns_guard.lock().unwrap_or_else(PoisonError::into_inner).take());
                    self.refused(job, plan, why, quiet)
                }
            },
            _ => {
                let slot = slots.take(abort);
                self.run_one(job, context, shared_tree, abort, quiet, SeatGuard::call(slot))
            }
        }
    }

    /// A copy its run won't start: it ends failed with `why`, without
    /// asking the model.
    fn refused(&self, job: &Job, plan: &Plan, why: String, quiet: bool) -> TaskResult {
        let result = TaskResult {
            id: job.id.to_string(),
            agent: job.spec.agent.as_deref().unwrap_or(DEFAULT_AGENT).to_owned(),
            model: Some(model_id(&plan.model).to_string()),
            exit_code: 1,
            stopped: false,
            nothing_to_do: false,
            declined: false,
            open: Vec::new(),
            output: why,
            structured_output: None,
            files: Vec::new(),
            usage: Usage::default(),
            duration: Duration::ZERO,
        };
        self.registry.clear_stopping(&job.id);
        self.registry.update(&job.id, |subagent| subagent.status = Status::Failed(result.output.as_str().into()));
        if let Some(run) = &self.run {
            run.copy_state(&plan.node, &job.id, NodeState::Failed(result.output.as_str().into()));
        }
        if let Some(seat) = &job.seat {
            seat.finish(&result_envelope(&result), quiet, End::Failed);
        }
        result
    }

    /// Run one copy of flow node `node` to its end on this thread, as a
    /// child of this spawner's agent: registered, seated, admitted, its
    /// continuation run, finished. For the agents the flow itself starts
    /// (the conductor's, a continuation's sibling).
    pub fn run_node(&self, node: &NodePath, task: String, context: &str, abort: &AbortSignal) -> TaskResult {
        self.run_node_with_merge(node, task, context, abort, None)
    }

    /// [`Self::run_node`] with an optional [`LaneMergeTicket`] coordinating
    /// canonical lane-ordered worktree merges across a `Parallel` fan-out.
    pub fn run_node_with_merge(
        &self,
        node: &NodePath,
        task: String,
        context: &str,
        abort: &AbortSignal,
        merge_ticket: Option<LaneMergeTicket>,
    ) -> TaskResult {
        let spec = TaskSpec {
            task,
            // A "run again from a step" may pick this step's model, this run only.
            model: self.run.as_ref().and_then(|run| run.model_override(node)),
            ..TaskSpec::default()
        };
        let mut jobs = self.prepare_with(vec![spec], Some(node));
        if let Some(job) = jobs.first_mut() {
            job.flow_copy = true;
            *job.merge_ticket.lock().unwrap_or_else(PoisonError::into_inner) = merge_ticket;
        }
        self.run_jobs(&jobs, context, &Arc::default(), 0, abort, true).pop().expect("one job ran")
    }

    /// `revive.name`, a finished agent (of flow node `revive.node`), comes
    /// back from its own transcript to answer `revive.question`: it answers
    /// on the bus (or its result does), its result goes to nobody else and
    /// nothing after its node runs again. Blocking.
    pub fn answer_finished(&self, revive: Revive) {
        let spec = TaskSpec { task: answer_prompt(&revive), resume: Some(revive.name.to_string()), ..TaskSpec::default() };
        let Some(mut job) = self.prepare_items(vec![(spec, None)], revive.node.as_ref()).pop() else { return };
        job.answers = Some(revive.question);
        let abort = self.background_abort.clone();
        self.run_seated(&job, "", &Arc::default(), false, &abort, true);
    }

    /// The definition and model an item running `agent` (a child of this
    /// spawner's node, or `fixed`) runs with.
    fn plan(&self, flow: &Arc<Compiled>, fixed: Option<&NodePath>, agent: &str, spec: &TaskSpec) -> Result<Plan, String> {
        let child = match fixed {
            Some(node) => flow.agent(node),
            None => flow.child_named(self.node.as_ref(), agent),
        };
        let Some(child) = child else {
            let known: Vec<&str> = flow.children_of(self.node.as_ref()).iter().map(|child| child.def.name.as_str()).collect();
            return Err(format!("Unknown agent `{agent}`. Available: {}.", known.join(", ")));
        };
        // The parent picks a model per task where the flow lets it (and in
        // the built-in flow, where an explicit one was always honoured).
        let picks = child.parent_picks_model || flow.is_builtin() || (fixed.is_some() && spec.model.is_some());
        let (model, effort, auto, role) = self.child_model(spec, &child.def, picks).ok_or("No model is available for the agent.")?;
        let ask_back =
            fixed.is_none() && self.node.as_ref().is_some_and(|caller| flow.ask_backs.contains(&(caller.clone(), child.path.clone())));
        Ok(Plan { def: child.def.clone(), model, effort, auto, role, node: child.path.clone(), flow: flow.clone(), ask_back })
    }

    /// How an isolated item's change goes back: its own `merge`, its flow
    /// node's, else the setting.
    fn merge_mode(&self, spec: &TaskSpec, plan: &Plan) -> MergeMode {
        spec.merge
            .or_else(|| plan.flow.agent(&plan.node).and_then(|node| node.merge))
            .unwrap_or_else(|| self.shared.live_settings().isolation_merge)
    }

    /// Run one job (`shared_tree`: its batch has several agents editing the
    /// lead's tree); its result also goes to the parent over the bus
    /// (`quiet`: already read, for a blocking batch). In a flow run, the
    /// copy's continuation (tests, retries, a sibling) runs before its
    /// parent reads the result.
    fn run_one(&self, job: &Job, context: &str, shared_tree: bool, abort: &AbortSignal, quiet: bool, seat_guard: SeatGuard) -> TaskResult {
        let Job { id, spec, plan, seat, depth, revival, answers, flow_copy, merge_ticket, owns_guard } = job;
        // Take ownership of the lane merge ticket and active-owns guard on the
        // stack so any early return, abort, error, or panic releases them.
        let mut merge_ticket = merge_ticket.lock().unwrap_or_else(PoisonError::into_inner).take();
        let owns_guard = owns_guard.lock().unwrap_or_else(PoisonError::into_inner).take();
        let flow_seat = seat_guard.flow_seat();
        let started = Instant::now();
        let agent_name = spec.agent.as_deref().unwrap_or(DEFAULT_AGENT).to_owned();
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.registry.clear_stopping(id);
                return TaskResult {
                    id: id.to_string(),
                    agent: agent_name,
                    model: None,
                    exit_code: 1,
                    stopped: false,
                    nothing_to_do: false,
                    declined: false,
                    open: Vec::new(),
                    output: error.clone(),
                    structured_output: None,
                    files: Vec::new(),
                    usage: Usage::default(),
                    duration: started.elapsed(),
                };
            }
        };
        let copy_ended = |result: &TaskResult| {
            if let Some(run) = &self.run {
                let state = if result.exit_code == 0 { NodeState::Done } else { NodeState::Failed(result.output.as_str().into()) };
                run.copy_state(&plan.node, id, state);
            }
        };
        // Stopped before it began (its call was dropped, or its parent
        // cancelled while it waited for a slot): ended as the agent would
        // have, without asking the model first.
        if abort.is_aborted() {
            let result = TaskResult {
                id: id.to_string(),
                agent: agent_name,
                model: Some(model_id(&plan.model).to_string()),
                exit_code: 1,
                stopped: false,
                nothing_to_do: false,
                declined: false,
                open: Vec::new(),
                output: "Aborted.".to_owned(),
                structured_output: None,
                files: Vec::new(),
                usage: Usage::default(),
                duration: started.elapsed(),
            };
            self.registry.clear_stopping(id);
            self.registry.update(id, |subagent| subagent.status = Status::Failed(result.output.as_str().into()));
            copy_ended(&result);
            if let Some(seat) = seat {
                seat.finish(&result_envelope(&result), true, End::Stopped);
            }
            return result;
        }
        let def = &plan.def;
        let node = plan.flow.agent(&plan.node);
        let schema = spec.output_schema.clone().or_else(|| def.output.clone());
        let tools = self.child_tools(plan, schema.clone(), *depth);
        // A revived agent runs with the preamble it had: its system prompt
        // is unchanged, so the provider's cache still holds its transcript.
        let role = match revival.as_ref().and_then(|revival| revival.preamble.as_deref()) {
            Some(saved) => saved.to_owned(),
            None => {
                let role = role_block(def, context, shared_tree && edits_lead_tree(job), schema.as_ref());
                if let Some(seat) = seat {
                    seat.record_preamble(&role);
                }
                role
            }
        };
        let isolation = if spec.isolated || def.isolated {
            let (copy, failure) = if !crate::tools::util::is_safe_session_id(&self.session) {
                (
                    Err(format!("invalid session id `{}`", self.session.escape_debug())),
                    format!("Couldn't give {id} its own copy of the project"),
                )
            } else {
                let dir = self.shared.agent_dir.join("worktrees").join(&self.session);
                // A revived agent goes on in the copy it had: its work so far
                // is there, and nowhere else until it merges.
                match revival {
                    Some(_) => (Isolation::reopen(&self.cwd, &dir, id), format!("@{id} can't go on in its own copy of the project")),
                    None => (Isolation::create(&self.cwd, &dir, id), format!("Couldn't give {id} its own copy of the project")),
                }
            };
            match copy {
                Ok(isolation) => Some(isolation),
                Err(error) => {
                    let result = TaskResult {
                        id: id.to_string(),
                        agent: agent_name,
                        model: Some(model_id(&plan.model).to_string()),
                        exit_code: 1,
                        stopped: false,
                        nothing_to_do: false,
                        declined: false,
                        open: Vec::new(),
                        output: format!("{failure}: {error}"),
                        structured_output: None,
                        files: Vec::new(),
                        usage: Usage::default(),
                        duration: started.elapsed(),
                    };
                    if revival.is_some() {
                        // Not started again: the user reads where its work is.
                        self.registry.forward(Event::ItemAdded(Item::Notice {
                            id: format!("notice-{}", uuid::Uuid::now_v7()).into(),
                            level: NoticeLevel::Warning,
                            text: result.output.clone(),
                        }));
                    }
                    self.registry.clear_stopping(id);
                    self.registry.update(id, |subagent| subagent.status = Status::Failed(result.output.as_str().into()));
                    copy_ended(&result);
                    if let Some(seat) = seat {
                        seat.finish(&result_envelope(&result), quiet, End::Failed);
                    }
                    return result;
                }
            }
        } else {
            None
        };
        if isolation.is_some() {
            self.registry.update(id, |subagent| subagent.isolated = true);
        } else if let Some(ticket) = merge_ticket.take() {
            // Non-isolated lanes never need to block subsequent isolated lanes.
            ticket.skip(id.to_string(), "not isolated");
        }
        let paths = isolation.as_ref().map(Isolation::map);
        // How its change goes back, fixed when it starts: with `review` its
        // edits wait in its copy for the user and are none of the lead's
        // tree until merged.
        let merge = self.merge_mode(spec, plan);
        let held = isolation.is_some() && merge == MergeMode::Review;

        let registry = self.registry.clone();
        let child_id = id.clone();
        let recorder = seat.clone();
        let last_activity = Mutex::new(String::new());
        let touched_files: Arc<Mutex<std::collections::BTreeSet<String>>> = Arc::default();
        let touched_record = touched_files.clone();
        let trace_node_str = plan.node.to_string();
        let trace_agent_str = id.to_string();
        // A revived or retried agent counts from nothing again: what it used
        // in earlier runs stays in its total.
        let earlier = Arc::new(Mutex::new(self.registry.usage_of(id)));
        let earlier_emit = earlier.clone();
        let emit_paths = paths.clone();
        // Its own transcript, for watching it.
        let forward = self.registry.clone();
        let watch = Watch::start(id.clone(), Arc::new(move |event| forward.forward(event)));
        let watcher = watch.clone();
        let emit: Emit = Arc::new(move |event| {
            // An isolated agent's paths, as the lead's tree has them, and
            // cumulative usage across revivals and continuation retries.
            let event = match (&emit_paths, event) {
                (Some(map), Event::ItemAdded(Item::Tool(call))) => Event::ItemAdded(Item::Tool(in_main_tree(map, call))),
                (Some(map), Event::ItemUpdated(Item::Tool(call))) => Event::ItemUpdated(Item::Tool(in_main_tree(map, call))),
                (_, Event::Usage(usage)) => {
                    let base = earlier_emit.lock().unwrap_or_else(PoisonError::into_inner);
                    Event::Usage(on_top_of(&base, usage))
                }
                (_, event) => event,
            };
            let watched = matches!(
                event,
                Event::ItemAdded(_)
                    | Event::ItemUpdated(_)
                    | Event::TextDelta { .. }
                    | Event::Status(_)
                    | Event::Usage(_)
                    | Event::ApprovalRequested(_)
                    | Event::ApprovalResolved { .. }
            )
            .then(|| event.clone());
            match event {
                Event::Usage(usage) => registry.update(&child_id, |subagent| subagent.usage = usage),
                Event::ItemAdded(Item::Tool(call)) | Event::ItemUpdated(Item::Tool(call)) => {
                    // What it is doing and what it changed, for a revival
                    // after a restart (which may cut a call off before it
                    // even runs).
                    let fresh = {
                        let mut last = last_activity.lock().unwrap_or_else(PoisonError::into_inner);
                        let fresh = *last != call.title || call.status == ToolStatus::Done;
                        last.clone_from(&call.title);
                        fresh
                    };
                    if fresh && let Some(seat) = &recorder {
                        let files: Vec<String> = match (call.status, call.kind) {
                            (ToolStatus::Done, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => {
                                call.locations.iter().map(|path| path.to_string_lossy().replace('\\', "/")).collect()
                            }
                            _ => Vec::new(),
                        };
                        if !files.is_empty() {
                            let mut set = touched_record.lock().unwrap_or_else(PoisonError::into_inner);
                            set.extend(files.iter().cloned());
                        }
                        if matches!(call.status, ToolStatus::Done | ToolStatus::Failed) {
                            crate::flow::trace::emit_tool_call(
                                Some(&trace_node_str),
                                Some(&trace_agent_str),
                                &call.title,
                                call.status == ToolStatus::Failed,
                                call.duration.map_or(0, |d| d.as_millis() as u64),
                                &files,
                            );
                        }
                        seat.record_activity(&call.title, &files);
                        // In a copy of its own it changes nobody's files
                        // until they are merged.
                        if !files.is_empty() && emit_paths.is_none() {
                            seat.changed(&call.locations);
                        }
                    }
                    // A worker's file changes join the session's changes
                    // (`held` ones once the user merges them).
                    if matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) {
                        registry.forward(Event::WorkerTool { agent: child_id.clone(), call: call.clone(), held });
                    }
                    registry.update(&child_id, |subagent| subagent.activity = Some(call.title))
                }
                // Waiting for an approval, and back to work.
                Event::Status(status @ (Status::NeedsYou | Status::Working)) => {
                    registry.update(&child_id, |subagent| subagent.status = status)
                }
                _ => {}
            }
            if let Some(event) = watched {
                watcher.event(event);
            }
        });
        if let Some(run) = &self.run {
            run.copy_state(&plan.node, id, NodeState::Running);
        }
        self.registry.update(id, |subagent| subagent.status = Status::Working);
        let cwd = isolation.as_ref().map_or_else(|| self.cwd.clone(), |isolation| isolation.cwd().to_path_buf());
        let mcp = match node {
            Some(node) => node.mcp.clone(),
            None if def.mcp => McpAllow::All,
            None => McpAllow::None,
        };
        let (owns, owns_narrow) = combine_owns(node.map_or(&[], |node| node.owns.as_slice()), &spec.owns);
        // The copy, from `history` (its own transcript when it goes on),
        // run with `prompt` to its end.
        let run_copy = |history: Vec<Entry>, prompt: String, below: Vec<SavedAgent>| {
            let child = Agent::child(
                self.shared.clone(),
                ChildSetup {
                    cwd: cwd.clone(),
                    model: plan.model.clone(),
                    effort: plan.effort,
                    auto: plan.auto.clone(),
                    tools: tools.clone(),
                    role: role.clone(),
                    // A worker in its own copy reads the project's rules where its lead does.
                    policy: if isolation.is_some() { self.policy.in_copy_of(&self.cwd) } else { self.policy.clone() },
                    depth: *depth,
                    abort: abort.clone(),
                    parent_abort: self.background_abort.clone(),
                    emit: emit.clone(),
                    registry: self.registry.clone(),
                    snapshots: self.snapshots.clone(),
                    artifacts_dir: self.artifacts_dir.clone(),
                    flock: seat.clone(),
                    mcp: mcp.clone(),
                    desk: self.desk.clone(),
                    name: id.clone(),
                    history,
                    env: isolation.as_ref().map(Isolation::env).unwrap_or_default(),
                    scratch: self.scratch.clone(),
                    paths: paths.clone(),
                    session: self.session.clone(),
                    node: Some(plan.node.clone()),
                    flow_run: self.run.clone(),
                    seat: flow_seat.clone(),
                    budget_per_task: node.and_then(|node| node.budget_per_task),
                    leads: node.is_some_and(|node| node.leads),
                    static_block: self.static_block.clone(),
                    owns: owns.clone(),
                    owns_narrow: owns_narrow.clone(),
                },
            );
            self.registry.register_running(id.clone(), child.inbox());
            let outcome = child.run_child(prompt, below);
            self.registry.unregister_running(id);
            outcome
        };
        // The cut-off agents under it, which it brings back as it goes on.
        let below = revival.as_ref().and_then(|revival| revival.cut_off.clone());
        let prompt = match (revival, &below) {
            // Brought back to answer: the question is its instruction.
            (Some(_), _) if answers.is_some() => spec.task.clone(),
            (Some(revival), _) if revival.by_user => format!("{USER_WROTE}{}", spec.task),
            (Some(_), Some(below)) => {
                let (own, _) = resuming::split(below.clone(), Some(&**id));
                let names: Vec<String> = own.into_iter().map(|(agent, _)| agent.name).collect();
                resuming::agent_prompt(&spec.task, &names)
            }
            // Its saved preamble has the context of its first batch; this
            // batch's comes with the instruction.
            (Some(revival), None) => {
                let mut prompt = revive_prompt(revival.finished, &spec.task, if revival.preamble.is_some() { context } else { "" });
                if let Some(findings) = seat.as_ref().and_then(|seat| seat.take_findings()) {
                    prompt.push_str(&format!("\n\n{findings}"));
                }
                prompt
            }
            (None, _) => {
                let mut base = user_prompt(&spec.task);
                // Inject compact deterministic `<code-graph-ir>` context into Turn-0 user message
                // (never into `role_block` so sibling system prompts keep 100% shared KV-cache prefix).
                let mut hints = spec.files.clone();
                hints.extend(spec.owns.iter().cloned());
                let pack_t0 = Instant::now();
                if let Some(pack) = crate::tools::graph::pack::pack_task_context(&cwd, context, &spec.task, &hints) {
                    crate::flow::trace::emit_context_pack(
                        Some(&plan.node),
                        Some(id),
                        pack.len(),
                        hints.len(),
                        pack_t0.elapsed().as_millis() as u64,
                    );
                    base = format!("{pack}\n\n{base}");
                }
                let missing = missing_files(&cwd, &spec.files);
                if !missing.is_empty() {
                    base.push_str(&format!(
                        "\n\nNot in the project: {}. Your parent listed them for you: unless you are to create them, tell it \
                         instead of guessing what they hold.",
                        missing.join(", ")
                    ));
                }
                base
            }
        };
        let collect_files = || -> Vec<String> { touched_files.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect() };
        let result_of = |outcome: &ChildOutcome| TaskResult {
            id: id.to_string(),
            agent: agent_name.clone(),
            model: Some(model_id(&plan.model).to_string()),
            exit_code: outcome.exit_code,
            stopped: outcome.stopped_by_user,
            nothing_to_do: outcome.nothing_to_do,
            declined: outcome.declined,
            open: outcome.open.clone(),
            output: outcome.output.clone(),
            structured_output: outcome.structured.clone(),
            files: collect_files(),
            usage: outcome.usage.clone(),
            duration: started.elapsed(),
        };
        let history = revival.as_ref().map(|revival| revival.history.clone()).unwrap_or_default();
        let outcome = run_copy(history, prompt, below.unwrap_or_default());
        let mut result = result_of(&outcome);
        let stopped_by_user = std::cell::Cell::new(outcome.stopped_by_user);
        let mut deferred_activations: Option<crate::flow::DeferredActivations> = None;
        if let Some(run) = self.run.as_ref().filter(|_| answers.is_none()) {
            let transcript = Mutex::new(outcome.history);
            // The same copy goes on from its transcript (the continuation's
            // retry, with the failing tests as the instruction).
            let rerun = |instruction: &str| {
                let history = std::mem::take(&mut *transcript.lock().unwrap_or_else(PoisonError::into_inner));
                // Carry forward cumulative usage from earlier attempts before
                // the fresh child starts counting from zero again.
                let used = self.registry.usage_of(id);
                *earlier.lock().unwrap_or_else(PoisonError::into_inner) = used;
                self.registry.update(id, |subagent| subagent.status = Status::Working);
                let outcome = run_copy(history, revive_prompt(true, instruction, ""), Vec::new());
                stopped_by_user.set(outcome.stopped_by_user);
                let result = result_of(&outcome);
                *transcript.lock().unwrap_or_else(PoisonError::into_inner) = outcome.history;
                result
            };
            let copy = CopyRun {
                node: &plan.node,
                agent: id,
                cwd: &cwd,
                isolated: isolation.is_some(),
                abort,
                flow_copy: *flow_copy,
                ask_back: !*flow_copy && plan.ask_back,
                seat: flow_seat.as_ref(),
                rerun: &rerun,
            };
            let (next_result, deferred) = run.continuation(copy, result, self);
            result = next_result;
            deferred_activations = Some(deferred);
        }
        // Brought back to answer: its result is the answer unless it gave one.
        if let (Some(question), Some(seat)) = (answers, seat)
            && result.exit_code == 0
        {
            seat.answer_unless_answered(*question, &result.output);
        }
        let stopped_by_user = stopped_by_user.get();
        let status = match result.exit_code {
            0 => Status::Done,
            // Stopped by the user: it waits, for its parent to set it going
            // again or not; nothing of it failed.
            _ if stopped_by_user => Status::Idle,
            _ => Status::Failed(result.output.as_str().into()),
        };
        watch.event(Event::Status(status.clone()));
        watch.stop();
        self.registry.update(id, |subagent| {
            subagent.status = status;
            subagent.activity = None;
        });
        // Release the flow/batch concurrency seat and active ownership entry
        // before blocking on any canonical ordered-merge barrier so earlier
        // lanes can never starve and completed workers stop triggering isolation.
        drop(owns_guard);
        drop(seat_guard);
        // Its parent stopped it or the session ended ([`ChildSetup::parent_abort`]).
        let mut aborted = abort.is_aborted() || self.background_abort.is_aborted();
        let mut merge_gate = crate::flow::MergeGate::Clean;
        let mut merge_failed_reason: Option<String> = None;
        let mut merge_outcome: Option<LaneMergeOutcome> = None;
        if let Some(isolation) = isolation {
            // dove closing under it (nobody told it to stop): its copy stays
            // as it is, for it to go on in.
            let cut = aborted && !stopped_by_user && seat.as_ref().is_some_and(|seat| !seat.told_to_stop());
            let report = if cut {
                merge_gate = crate::flow::MergeGate::Blocked("worker was cut off before merging".to_owned());
                if let Some(ticket) = merge_ticket.take() {
                    ticket.skip(id.to_string(), "interrupted");
                }
                isolation.left()
            } else {
                let finished = result.exit_code == 0 && !aborted;
                let capture_snapshot = finished && self.run.is_some();
                let (merged, outcome, loc_snapshot) = match merge_ticket.take() {
                    Some(ticket) => ticket.finish_with_snapshot(id.to_string(), isolation, merge, finished, capture_snapshot, || {
                        abort.is_aborted() || self.background_abort.is_aborted()
                    }),
                    None => {
                        let snapshot = if capture_snapshot { isolation.snapshot_for_localization() } else { None };
                        let merged = isolation.finish(merge, finished);
                        let outcome =
                            LaneMergeOutcome { lane_index: 0, worker: id.to_string(), status: LaneMergeStatus::from_merged(&merged) };
                        (merged, outcome, snapshot)
                    }
                };
                // Re-check abort signals after blocking in `OrderedMergeGroup::wait_turn`
                // so a run cancelled while queued never spawns deferred downstream nodes.
                aborted = aborted || abort.is_aborted() || self.background_abort.is_aborted();
                merge_outcome = Some(outcome);
                if let (Some(run), Some((base, worker_files))) = (self.run.as_ref(), loc_snapshot)
                    && matches!(merged, Merged::Clean { .. })
                {
                    run.record_worker_patch(id, base, worker_files);
                }
                match &merged {
                    Merged::Nothing | Merged::Clean { .. } => {}
                    Merged::Conflict { files, markers: true, .. } => {
                        let reason = format!("merge conflict (conflict markers written) in {}", files.join(", "));
                        merge_failed_reason = Some(reason.clone());
                        merge_gate = crate::flow::MergeGate::Blocked(reason);
                    }
                    Merged::Conflict { files, markers: false, .. } => {
                        let reason = format!("merge conflict in {}", files.join(", "));
                        merge_failed_reason = Some(reason.clone());
                        merge_gate = crate::flow::MergeGate::Blocked(reason);
                    }
                    Merged::Held { files, .. } => {
                        let reason = format!("changes to {} are held for review and not merged", files.join(", "));
                        merge_gate = crate::flow::MergeGate::Blocked(reason);
                    }
                    Merged::Failed(error) => {
                        let reason = format!("merge failed: {error}");
                        merge_failed_reason = Some(reason.clone());
                        merge_gate = crate::flow::MergeGate::Blocked(reason);
                    }
                    Merged::Unmerged { .. } => {
                        merge_gate = crate::flow::MergeGate::Blocked("worker changes were not merged".to_owned());
                    }
                }
                match &merged {
                    Merged::Clean { files, .. } | Merged::Held { files, .. } | Merged::Conflict { files, .. } => {
                        for f in files {
                            if !result.files.contains(f) {
                                result.files.push(f.clone());
                            }
                        }
                    }
                    _ => {}
                }
                if let Merged::Clean { root, files } | Merged::Conflict { root, files, markers: true, .. } = &merged {
                    if let Some(run) = &self.run {
                        run.record_touched_rel_paths(root, files);
                    }
                    if let Some(seat) = &seat {
                        seat.changed(&files.iter().map(|file| root.join(file)).collect::<Vec<_>>());
                    }
                }
                let in_tree = matches!(merged, Merged::Nothing | Merged::Clean { .. } | Merged::Conflict { markers: true, .. });
                if !in_tree {
                    self.registry.forward(Event::WorkerUnmerged { agent: id.clone() });
                }
                merged.report()
            };
            result.output = if result.output.trim().is_empty() { report } else { format!("{}\n\n{report}", result.output) };
        }
        let has_deferred = deferred_activations.as_ref().is_some_and(|d| !d.is_empty());
        if let Some(run) = &self.run {
            let state = if let Some(reason) = merge_failed_reason.as_deref() {
                NodeState::Failed(reason.into())
            } else if !aborted
                && has_deferred
                && let crate::flow::MergeGate::Blocked(reason) = &merge_gate
            {
                NodeState::Failed(reason.as_str().into())
            } else if result.exit_code == 0 {
                NodeState::Done
            } else {
                NodeState::Failed(result.output.as_str().into())
            };
            run.copy_state(&plan.node, id, state);
        }
        if let Some(deferred) = deferred_activations.take()
            && !aborted
            && !stopped_by_user
        {
            deferred.finish(merge_gate, merge_outcome);
        }
        if !has_deferred
            && *flow_copy
            && !aborted
            && !stopped_by_user
            && let (Some(run), Some(reason)) = (&self.run, merge_failed_reason.as_deref())
        {
            run.fail(format!("{}: {reason}", run.title(&plan.node)));
        }
        result.duration = started.elapsed();
        // A review's findings go to the agents whose changes they are about.
        if let (0, None, Some(seat), Some(review)) = (result.exit_code, answers, seat, &result.structured_output)
            && let Some(note) = seat.share_findings(review)
        {
            result.output = format!("{}\n\n{note}", result.output.trim_end());
        }
        // Its loose ends go on the board, where a later agent finds them.
        if let (None, Some(seat)) = (answers, seat)
            && let Some(note) = seat.leave_open(&result.open)
        {
            result.output = format!("{}\n\n{note}", result.output.trim_end());
        }
        let restarting = self.registry.has_pending_after_stop(id);
        if let Some(seat) = seat {
            let end = if stopped_by_user { End::Stopped } else { outcome_end(result.exit_code, aborted) };
            if stopped_by_user {
                seat.stopping();
            }
            // An agent stopped by its parent's cancel tells nobody to wake;
            // one the user stopped tells its parent, unless a user restart
            // message is already queued right behind it.
            seat.finish(&result_envelope(&result), quiet || restarting || (end == End::Stopped && !stopped_by_user), end);
        }
        if let Some(pending) = self.registry.finish_stopping(id)
            && !self.background_abort.is_aborted()
            && !abort.is_aborted()
            && let Some(error) = pending.spawner.send_on(id, pending.node.as_ref(), pending.body).error
        {
            self.registry.forward(Event::ItemAdded(Item::Notice {
                id: format!("notice-{}", uuid::Uuid::now_v7()).into(),
                level: NoticeLevel::Warning,
                text: format!("@{id} could not be started again: {error}"),
            }));
        }
        result
    }

    /// The item's `model` and `role` (when the parent may pick: `picks`),
    /// the definition's `model` list, the definition's `role`, else the
    /// parent's model; roles are anchored on the parent's model. The
    /// effort: the item's `effort`, else a selector suffix, else the
    /// definition's `thinking`, else the parent's. Under Auto an explicit
    /// effort (`effort`, a selector suffix, or the definition's/flow node's
    /// `thinking`) holds; when none is specified, the child runs its own
    /// Auto starting from the parent's level. Also returns the role that
    /// picked the model, if one did.
    fn child_model(
        &self,
        spec: &TaskSpec,
        def: &AgentDef,
        picks: bool,
    ) -> Option<(Model, Option<Effort>, Option<AutoEffort>, Option<String>)> {
        let as_role = |role: &String| format!("@{role}");
        let picked_by_parent = || spec.model.iter().cloned().chain(spec.role.iter().map(as_role));
        let candidates =
            picks.then(picked_by_parent).into_iter().flatten().chain(def.model.iter().cloned()).chain(def.role.iter().map(as_role));
        let anchor = self.model.as_ref();
        let picked = candidates.into_iter().find_map(|selector| {
            let (model, suffix) = self.shared.resolve_model_for(&selector, anchor)?;
            let role = selector.strip_prefix('@').map(|role| role.split(':').next().unwrap_or(role).to_owned());
            Some((model, suffix, role))
        });
        let (model, suffix, role) = match picked {
            Some(found) => found,
            None => (self.model.clone()?, None, None),
        };
        // `Some(None)`: off.
        let explicit = spec.effort.map(Some).or(suffix).or_else(|| def.thinking.map(Some));
        let (effort, auto) = match (&self.auto, explicit) {
            (_, Some(explicit)) => (clamp_effort(&model, explicit), None),
            (Some(auto), None) => (auto.level(&model), Some(auto.clone())),
            (None, None) => (clamp_effort(&model, self.effort), None),
        };
        Some((model, effort, auto, role))
    }

    /// What its flow node grants (every tool when its definition lists
    /// none), `task` listing its own children unless it is as deep as the
    /// flow goes, its host tools (`debug`), plus `yield`. MCP tools come
    /// from its view of the session's frozen set.
    fn child_tools(&self, plan: &Plan, schema: Option<Json>, depth: usize) -> Vec<Arc<dyn Tool>> {
        let mut tools = self.shared.agent_tools(&plan.flow, Some(&plan.node), depth);
        if let Some(node) = plan.flow.agent(&plan.node) {
            let hosted = self.shared.host_tools.iter().filter(|tool| node.host_tools.contains(&tool.name()));
            tools.extend(hosted.map(|tool| Arc::new(Hosted(tool.clone())) as Arc<dyn Tool>));
        }
        tools.push(Arc::new(YieldTool::new(schema)));
        tools
    }
}

/// `Worker1`, `Runner2`, ...
pub(crate) fn default_name(agent: &str, index: usize) -> String {
    let mut chars = agent.chars();
    let head: String = chars.next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    format!("{head}{}{}", chars.as_str(), index + 1)
}

/// The first user message of a subagent.
fn user_prompt(assignment: &str) -> String {
    format!("Your assignment:\n\n{assignment}")
}

/// What a finished agent brought back to answer a question reads.
fn answer_prompt(revive: &Revive) -> String {
    format!(
        "You finished your assignment. @{asker} asks you (question #{id}):\n\n{body}\n\nYour work so far is above: \
         answer from it, looking again only for what it doesn't cover, and don't redo your task. Reply with `answer` \
         (question {id}), or `yield` the answer.",
        asker = revive.asker,
        id = revive.question,
        body = revive.body.trim(),
    )
}

/// What opens the instruction of an agent the user wrote to after it
/// ended ([`Spawner::send_on`]); the chat shows only what follows.
pub const USER_WROTE: &str = "The user wrote to you after your turn ended. Your work so far is above.\n\n";

/// The message a revived agent continues with, after its saved transcript:
/// it had `finished` (yielded), or was stopped. `context` is the new
/// batch's, for an agent whose preamble has its first batch's.
fn revive_prompt(finished: bool, instruction: &str, context: &str) -> String {
    let mut out = if finished {
        format!("Your lead read your result and has more for you. Your work so far is above.\n\n{instruction}")
    } else {
        format!(
            "You were stopped before you finished (dove restarted, or your lead or the user stopped you). Your work so far is above; \
             check what is already done before redoing anything. Continue with this:\n\n{instruction}"
        )
    };
    if !context.trim().is_empty() {
        out.push_str(&format!("\n\nEvery agent in this batch got this context:\n\n{}", context.trim()));
    }
    out
}

/// Whether `job`'s agent edits the lead's own tree: it starts, can edit and
/// has no copy of the project to itself.
fn edits_lead_tree(job: &Job) -> bool {
    job.plan.as_ref().is_ok_and(|plan| !is_read_only(&plan.def) && !(job.spec.isolated || plan.def.isolated))
}

/// How an agent with `exit_code` ended; `aborted` when its parent stopped it.
fn outcome_end(exit_code: i32, aborted: bool) -> End {
    match (exit_code, aborted) {
        (_, true) => End::Stopped,
        (0, false) => End::Done,
        _ => End::Failed,
    }
}

/// `now`, an agent's usage since it last started, on top of what it had
/// used `earlier`: tokens and cost add up, the context is today's.
fn on_top_of(earlier: &UiUsage, now: UiUsage) -> UiUsage {
    UiUsage {
        input_tokens: earlier.input_tokens + now.input_tokens,
        output_tokens: earlier.output_tokens + now.output_tokens,
        cache_read_tokens: earlier.cache_read_tokens + now.cache_read_tokens,
        cost_usd: match (earlier.cost_usd, now.cost_usd) {
            (None, None) => None,
            (earlier, now) => Some(earlier.unwrap_or(0.) + now.unwrap_or(0.)),
        },
        ..now
    }
}

/// `call` with its locations, diff and card in the lead's tree.
fn in_main_tree(map: &PathMap, mut call: ToolCall) -> ToolCall {
    for location in &mut call.locations {
        *location = map.to_main(location);
    }
    if let Some(diff) = &mut call.diff {
        diff.path = map.to_main(&diff.path);
    }
    if let Some(card) = &mut call.card {
        card.paths_mut(|path| *path = map.to_main(path));
    }
    call
}

/// The heading the role block opens with, over a definition's body or a
/// flow node's instructions.
pub(crate) const ROLE_HEADING: &str = "# Your role";

/// `body` under [`ROLE_HEADING`].
pub(crate) fn role_text(body: &str) -> String {
    format!("{ROLE_HEADING}\n{}", body.trim())
}

/// A subagent's role block, after the project block: its definition, the
/// batch context, the shared-tree rule when other agents of the batch edit
/// the same tree (`sharing`), and how to work for its parent and hand the
/// result in. What comes before it is its lead's, byte for byte. A pure
/// function of its inputs, so every agent of one batch and definition sends
/// the same bytes and they share one cached prompt.
fn role_block(def: &AgentDef, context: &str, sharing: bool, schema: Option<&Json>) -> String {
    let mut out = role_text(&def.system_prompt);
    out.push_str("\n\n");
    if !context.trim().is_empty() {
        out.push_str(&format!("# Batch context\nYour parent wrote this for every agent it started with you:\n\n{}\n\n", context.trim()));
    }
    if sharing {
        out.push_str(
            "# Shared working tree\n\
             Other agents of your batch are editing this same tree right now. Don't build, type-check or run tests: \
             their half-made changes would fail your run, and your build would get in their way. Check your work by \
             reading it. Your parent builds and tests once everyone has handed in, and sends each failure back to \
             the agent that owns it. Edit only the files your assignment gives you; if you need a change elsewhere, \
             ask the agent that owns the file, or your parent.\n\n",
        );
    }
    out.push_str(
        "# Working for your parent\n\
         Another agent of this run, your parent, started you for this one assignment. You don't see its \
         conversation or the user's: what you need is in your role, the batch context and your assignment. The \
         guidance before the project block is the same for every agent of the run: where it names tools, use the \
         ones you have; where it speaks of the user, your parent and your result take their place.\n\
         Your parent sees what you hand in, nothing else. It will check your work, and it may send it back to you \
         with a follow-up instruction; you then continue where you left off. If you are stuck on a decision only it \
         can make, ask it (`ask_agent` to `@parent`) when you can reach it, and keep working on what the question \
         doesn't block; otherwise take the conservative option and say so in your result.\n\n\
         # Handing in\n\
         `yield` hands your result to your parent and ends your run. A reply without a tool call doesn't hand \
         anything in. Your parent reads your result, not your steps, and decides from it what to do next: lead \
         with the outcome, then say what you changed (files), what you checked and how it came out. What someone \
         should still pick up (work left undone or unchecked, a problem outside your assignment) goes in `open`, \
         one line each: it stays on the team's board, where prose in a result gets lost. Keep what you ran and saw \
         apart from what you only expect, and label the second as unchecked.\n",
    );
    // The schema itself is the `result` parameter of `yield`, not repeated here.
    out.push_str(match schema {
        Some(_) => {
            "Your result must match the schema of `result`. Put the object itself in `result`: not a JSON string, \
             and none of its fields beside `result`. `yield` checks it and tells you what to fix.\n"
        }
        None => {
            "Put your result in `result` (text or any JSON):\n\
             - Without `part` the call is final. Leave out `result` and your last reply's text becomes the result, \
             so you can write the report as a reply and then yield.\n\
             - `part: [\"section\"]` (a list) hands in one part of a long result and keeps you running; the parts \
             are kept in order until your final `yield`.\n"
        }
    });
    out.push_str(
        "If you can't do the assignment, `yield` with `failed` instead of `result`: say what stands in the way and \
         quote what you saw that proves it, so your parent can decide without redoing your search.",
    );
    out
}

/// What the last reminder adds: there is no further one.
const FINAL_REMINDER: &str = "\nThis was the last reminder. Reply once more without calling a tool and dove closes your \
                              run, keeping that reply's text as what you hand in.";

/// Added when a subagent's turn ends with neither a tool call nor a
/// finished `yield`; the same text for the same `(count, max)`. Its first
/// line labels the step in the worklog.
pub(crate) fn yield_reminder(count: u32, max: u32) -> String {
    let last = if count >= max { FINAL_REMINDER } else { "" };
    format!(
        "<system-reminder>\nReminder {count} of {max}: your reply had no tool call, so nothing was handed in.\n\
         Only `yield` hands your work to your parent. Done: call `yield` with your result now. Not done: go on with \
         your next tool call. Can't finish: `yield` with `failed` and say what stops you.{last}\n</system-reminder>"
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_restored_agent_remembers_its_own_copy() {
        let saved = |spec: Option<String>| SavedAgent {
            name: "Search".into(),
            agent: "worker".into(),
            role: None,
            task: "t".into(),
            status: "stopped".into(),
            activity: None,
            files: Vec::new(),
            preamble: None,
            peers: None,
            parent: None,
            spec,
            node: Some("wrk".into()),
            updated_at: 0,
        };
        let spec = TaskSpec { task: "t".into(), ..TaskSpec::default() };
        // A definition that gives its agents a copy counts, not only the item.
        let how = serde_json::to_string(&StartedAs::of(&spec, true, MergeMode::Patch)).unwrap();
        let copy = restored(saved(Some(how)));
        assert!(copy.isolated);
        assert_eq!(copy.node.as_deref(), Some("wrk"));
        let how = serde_json::to_string(&StartedAs::of(&spec, false, MergeMode::Patch)).unwrap();
        assert!(!restored(saved(Some(how))).isolated);
        assert!(!restored(saved(None)).isolated);
    }

    #[test]
    fn combine_owns_intersects_node_and_spec_without_broadening_and_persists_on_resume() {
        assert_eq!(combine_owns(&[], &[]), (Vec::new(), Vec::new()));
        assert_eq!(combine_owns(&["src/auth/**".into()], &[]), (vec!["src/auth/**".into()], Vec::new()));
        assert_eq!(combine_owns(&[], &["src/auth/".into()]), (vec!["src/auth/".into()], Vec::new()));
        assert_eq!(combine_owns(&["src/auth/**".into()], &["src/auth/**".into()]), (vec!["src/auth/**".into()], Vec::new()));
        assert_eq!(
            combine_owns(&["src/auth/**".into()], &["src/auth/login.rs".into()]),
            (vec!["src/auth/**".into()], vec!["src/auth/login.rs".into()])
        );
        assert_eq!(combine_owns(&["src/auth/**".into()], &["src/**".into()]), (vec!["src/auth/**".into()], vec!["src/**".into()]));

        // `StartedAs` preserves `spec.owns` across revivals while staying backwards-compatible
        // with legacy serialized rows that had no `owns` field.
        let original = TaskSpec { task: "t".into(), owns: vec!["src/auth/".into()], ..TaskSpec::default() };
        let saved_json = serde_json::to_string(&StartedAs::of(&original, false, MergeMode::Patch)).unwrap();
        let restored_how: StartedAs = serde_json::from_str(&saved_json).unwrap();
        let mut revived = TaskSpec { task: "follow-up".into(), ..TaskSpec::default() };
        restored_how.fill(&mut revived);
        assert_eq!(revived.owns, vec!["src/auth/"]);

        let legacy: StartedAs = serde_json::from_str(r#"{"isolated":false}"#).unwrap();
        assert!(legacy.owns.is_empty());
    }

    #[test]
    fn names_and_prompts() {
        assert_eq!(default_name("runner", 0), "Runner1");
        assert!(user_prompt("Fix it").ends_with("\n\nFix it"));
        let def = AgentDef {
            name: "runner".into(),
            description: "d".into(),
            tools: None,
            role: Some("runner".into()),
            model: Vec::new(),
            thinking: None,
            output: None,
            mcp: true,
            isolated: false,
            system_prompt: "Look around.".into(),
        };
        let block = role_block(&def, "shared context", false, None);
        let order = |block: &str, parts: &[&str]| {
            let at: Vec<usize> = parts.iter().map(|part| block.find(part).unwrap_or_else(|| panic!("{part}: {block}"))).collect();
            assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{parts:?} in order: {block}");
        };
        order(&block, &[ROLE_HEADING, "Look around.", "# Batch context", "shared context", "# Working for your parent", "# Handing in"]);
        assert!(!block.contains("# Shared working tree") && !block.contains("```json"));
        assert!(block.contains("`part`"), "without a schema, the part option is explained");
        // Agents that share the tree are told so after the context, before the rest.
        let sharing = role_block(&def, "shared context", true, None);
        order(&sharing, &["shared context", "# Shared working tree", "# Working for your parent"]);
        assert_eq!(sharing, role_block(&def, "shared context", true, None), "one batch, one text");
        let schema = serde_json::json!({"properties": {"summary": {"type": "string"}}});
        let structured = role_block(&def, " ", false, Some(&schema));
        assert!(!structured.contains("# Batch context"), "a blank context is left out");
        // The output schema lives in `yield`'s `result` parameter, not in the prompt.
        assert!(structured.contains("the schema of `result`") && !structured.contains("summary"), "{structured}");
        assert_eq!(role_text(" Look around.\n"), format!("{ROLE_HEADING}\nLook around."));
        // A finished agent isn't told it was stopped; the new batch's context follows the instruction.
        assert_eq!(
            revive_prompt(true, "fix the test", " "),
            "Your lead read your result and has more for you. Your work so far is above.\n\nfix the test"
        );
        let stopped = revive_prompt(false, "fix the test", "The build is green.\n");
        assert!(
            stopped.starts_with("You were stopped before you finished (dove restarted, or your lead or the user stopped you)."),
            "{stopped}"
        );
        assert!(
            stopped.ends_with("Continue with this:\n\nfix the test\n\nEvery agent in this batch got this context:\n\nThe build is green."),
            "{stopped}"
        );
        let reminder = yield_reminder(2, 3);
        assert!(reminder.starts_with("<system-reminder>") && reminder.contains("2 of 3") && reminder == yield_reminder(2, 3));
        assert!(!reminder.contains(FINAL_REMINDER) && yield_reminder(3, 3).contains(FINAL_REMINDER));

        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let registry = Registry::new(Arc::new(move |event| sink.lock().unwrap().push(event)));
        let first = registry.add("Runner1", "runner", "a", Some("runner"), None, None, Some(&"runner".into()));
        let lead_of_second: Arc<str> = "Runner1".into();
        let second = registry.add("Runner1", "reviewer", "b", None, None, Some(&lead_of_second), None);
        assert_eq!((&*first, &*second), ("Runner1", "Runner1-2"));
        registry.update(&second, |subagent| subagent.status = Status::Done);
        let published = events.lock().unwrap().len();
        registry.update(&second, |subagent| subagent.status = Status::Done);
        let events = events.lock().unwrap();
        assert_eq!(events.len(), published, "an update that changes nothing isn't published");
        assert!(matches!(events.last(), Some(Event::Subagents(list))
            if list[1].status == Status::Done && list[0].role.as_deref() == Some("runner")
                && list[0].parent.is_none() && list[1].parent.as_deref() == Some("Runner1")
                && list[0].agent.as_deref() == Some("runner") && list[1].agent.as_deref() == Some("reviewer")));
    }

    #[test]
    fn abort_on_drop_aborts_signal_on_normal_drop_and_panic() {
        // Normal drop aborts `own` and any signal linked to it, without aborting `parent`.
        let parent = AbortSignal::default();
        let own = parent.linked();
        let nested = own.linked();
        {
            let _guard = AbortOnDrop(own.clone());
            assert!(!own.is_aborted() && !nested.is_aborted() && !parent.is_aborted());
        }
        assert!(own.is_aborted(), "normal drop must abort signal");
        assert!(nested.is_aborted(), "signal linked to own must observe abort");
        assert!(!parent.is_aborted(), "dropping child guard must not abort parent");

        // Parent abort propagates directly through `linked()` without needing a relay thread.
        let parent2 = AbortSignal::default();
        let linked = parent2.linked();
        assert!(!linked.is_aborted());
        parent2.abort();
        assert!(linked.is_aborted());

        // Panic unwind still runs `AbortOnDrop::drop` so observers never hang.
        let panic_sig = AbortSignal::default();
        let observer = panic_sig.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = AbortOnDrop(panic_sig);
            panic!("simulated worker panic");
        }));
        assert!(panicked.is_err());
        assert!(observer.is_aborted(), "panic unwind must fire AbortOnDrop");
    }

    struct DummyCreds;

    impl dove_llm::CredentialSource for DummyCreds {
        fn resolve(&self, _provider: &str) -> anyhow::Result<Option<dove_llm::ResolvedAuth>> {
            Ok(None)
        }

        fn report_failure(&self, _credential_id: i64, _class: dove_llm::ErrorClass) {}
    }

    fn test_spawner(name: &str) -> (PathBuf, Spawner, Arc<Member>) {
        use std::sync::atomic::AtomicUsize;
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("dove-spawner-{name}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        let cwd = dir.join("project");
        let agent_dir = dir.join("agent");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&agent_dir).unwrap();
        let model = Model {
            provider: "fake".into(),
            id: "m1".into(),
            name: "Fake".into(),
            api: dove_llm::Api::AnthropicMessages,
            base_url: "http://fake.invalid".into(),
            context_window: 100_000,
            max_tokens: 4096,
            images: false,
            thinking: None,
            pricing: dove_llm::Pricing { input: 1.0, output: 1.0, cache_read: 0.1, cache_write: 1.0 },
            compat: dove_llm::Compat::default(),
            headers: Vec::new(),
        };
        let sessions = Arc::new(crate::session::SessionStore::open(&agent_dir).unwrap());
        let deps = crate::runtime::RuntimeDeps {
            providers: Arc::new(dove_llm::Providers::default()),
            catalog: Arc::new(dove_llm::Catalog::from_models(vec![model.clone()])),
            creds: Arc::new(DummyCreds),
            sessions: sessions.clone(),
            mcp: None,
            agent_dir: agent_dir.clone(),
            overrides: crate::runtime::Overrides::default(),
        };
        let options = dove_agent_model::StartOptions { cwd: cwd.clone(), model: None, resume: None, flow: None };
        let shared = crate::runtime::test_prepare(deps, &options).unwrap();
        let emit: Emit = Arc::new(|_| {});
        let hub = super::super::bus::Hub::new();
        let lead = hub.join_root(Some(sessions), Some("sess-spawn-fail"), emit.clone());
        let spawner = Spawner {
            shared,
            cwd,
            model: Some(model),
            effort: None,
            auto: None,
            policy: ApprovalPolicy::new(crate::approval::ApprovalMode::Yolo),
            depth: 0,
            registry: Registry::new(emit),
            snapshots: Arc::new(EditStore::default()),
            artifacts_dir: dir.join("artifacts"),
            scratch: Arc::new(Scratch::new(&dir, "sess-spawn-fail")),
            flock: Some(lead.clone()),
            background_abort: AbortSignal::default(),
            desk: None,
            parent: None,
            session: "sess-spawn-fail".into(),
            calls: Arc::default(),
            node: Some("lead".into()),
            run: None,
            seat: None,
            static_block: None,
            review_asked: false,
            solo_asked: false,
        };
        (dir, spawner, lead)
    }

    #[test]
    fn thread_spawn_failures_clean_up_registry_and_bus_without_ghost_agents() {
        let (dir, spawner, lead) = test_spawner("cleanup");
        let spawn_err = || std::io::Error::new(std::io::ErrorKind::WouldBlock, "thread limit reached");

        // 1. `spawn_batch_with` failure marks Registry as Failed, releases the bus seat so
        //    `wait_agents` returns immediately, and surfaces the error in `Started.error`.
        let batch_spec = TaskSpec { name: Some("BatchWorker".into()), task: "do work".into(), ..TaskSpec::default() };
        let started = spawner.spawn_batch_with("call-batch", "ctx", vec![batch_spec], |_| Err(spawn_err()));
        assert_eq!(started.len(), 1);
        assert!(
            started[0].error.as_deref().is_some_and(|e| e.contains("could not start thread")),
            "expected thread spawn error in Started: {:?}",
            started[0]
        );
        let entry = spawner.registry.get(&started[0].id).expect("failed batch worker remains visible as Failed");
        assert!(matches!(entry.status, Status::Failed(ref msg) if msg.contains("could not start thread")), "{:?}", entry.status);
        assert_eq!(lead.running_descendants(), 0, "failed batch worker must not leave a live bus seat");
        let waited = lead.wait_agents(&[], Duration::from_secs(5), &AbortSignal::default()).unwrap();
        assert!(!waited.timed_out && waited.running.is_empty(), "wait_agents must not hang on failed spawn");

        // 2. `start_early_with` failure removes the transient Registry entry + bus seat and
        //    never registers a threadless Early handle for adoption.
        let early_spec = TaskSpec { name: Some("EarlyWorker".into()), task: "do early work".into(), ..TaskSpec::default() };
        spawner.start_early_with("call-early", "ctx", 0, early_spec.clone(), |_| Err(spawn_err()));
        assert!(spawner.registry.get("EarlyWorker").is_none(), "failed early worker must leave no Registry ghost");
        assert_eq!(lead.running_descendants(), 0, "failed early worker must leave no live bus seat");
        let adopted = spawner.adopt("call-early", "ctx", &[early_spec]);
        assert_eq!(adopted, vec![None], "failed early worker must not be adopted");

        // 3. `send_on_with` failure on a previously finished saved agent marks Registry as Failed,
        //    releases its live seat, returns Started.error, and preserves its saved transcript.
        let saved_seat = lead.join_child("SavedWorker", "worker", "fake/m1", Some("worker".into()));
        saved_seat.record_start("worker", None, "original task");
        saved_seat.save_entry(&Entry {
            id: "e1".into(),
            parent_id: None,
            seq: 1,
            created_at: 1,
            body: crate::session::EntryBody::Message {
                message: dove_llm::Message::User(dove_llm::UserMessage {
                    content: vec![dove_llm::Content::Text { text: "hi".into(), text_signature: None }],
                    timestamp: 1,
                }),
            },
        });
        saved_seat.finish("done", true, End::Done);
        assert_eq!(lead.running_descendants(), 0);

        let send_started = spawner.send_on_with("SavedWorker", Some(&"worker".into()), "follow up".into(), |_| Err(spawn_err()));
        assert!(
            send_started.error.as_deref().is_some_and(|e| e.contains("could not start thread")),
            "expected thread spawn error in send_on Started: {send_started:?}"
        );
        let entry = spawner.registry.get("SavedWorker").expect("SavedWorker in registry");
        assert!(matches!(entry.status, Status::Failed(ref msg) if msg.contains("could not start thread")), "{:?}", entry.status);
        assert_eq!(lead.running_descendants(), 0, "failed send_on must not leave a live bus seat");
        let (saved_meta, saved_entries) = lead.saved("SavedWorker").expect("saved transcript must be preserved on send_on spawn failure");
        assert_eq!(saved_meta.name, "SavedWorker");
        assert_eq!(saved_entries.len(), 1, "existing saved entries must not be deleted");

        // 4. `resume_with` failure behaves identically: Failed in Registry, no live seat,
        //    Started.error populated, and saved history intact.
        let resumed = spawner.resume_with(vec![saved_meta], |_| Err(spawn_err()));
        assert_eq!(resumed.len(), 1);
        assert!(
            resumed[0].error.as_deref().is_some_and(|e| e.contains("could not start thread")),
            "expected thread spawn error in resume Started: {:?}",
            resumed[0]
        );
        let entry = spawner.registry.get("SavedWorker").expect("SavedWorker in registry after resume fail");
        assert!(matches!(entry.status, Status::Failed(ref msg) if msg.contains("could not start thread")), "{:?}", entry.status);
        assert_eq!(lead.running_descendants(), 0, "failed resume must not leave a live bus seat");
        assert!(lead.saved("SavedWorker").is_ok(), "saved history preserved on resume spawn failure");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_deduplicates_names_case_insensitively() {
        let registry = Registry::new(Arc::new(|_| {}));
        let first = registry.add("Fix", "worker", "a", None, None, None, None);
        let second = registry.add("fix", "worker", "b", None, None, None, None);
        let third = registry.add("FIX", "worker", "c", None, None, None, None);
        assert_eq!((&*first, &*second, &*third), ("Fix", "fix-2", "FIX-3"));

        // `add_avoiding` respects both listed entries and reserved names case-insensitively.
        let reserved: HashSet<String> = ["alpha", "alpha-2"].into_iter().map(str::to_owned).collect();
        let fourth = registry.add_avoiding("Alpha", &reserved, "worker", "d", None, None, None, None);
        assert_eq!(&*fourth, "Alpha-3");

        // `restore` skips agents whose name already exists under different casing.
        registry.restore(
            vec![SavedAgent {
                name: "FIX".into(),
                agent: "worker".into(),
                role: None,
                task: "restored".into(),
                status: "done".into(),
                activity: None,
                files: Vec::new(),
                preamble: None,
                peers: None,
                parent: None,
                spec: None,
                node: None,
                updated_at: 0,
            }],
            |_| (UiUsage::default(), None),
        );
        let list = registry.list.lock().unwrap();
        assert_eq!(list.len(), 4, "restore must not duplicate case-colliding agent: {list:?}");
    }
}
