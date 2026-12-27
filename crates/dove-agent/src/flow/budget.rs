//! A run's money and seats (flow-design.md §3.8): the budget, which pauses
//! the run when spent and asks the user whether to go on up to a higher
//! amount (a warning at 80 % first), and the gates for copies at once and
//! agents at once. Owned by the agents-on-flows slice.
//!
//! Caps are checked between requests, never mid-stream: one request may
//! overshoot either. The question goes through the session's [`Desk`], so it
//! shows in the chat, Needs you and the project pill like any approval; the
//! user's answer (or `Command::SetRunBudget`) releases the waiting agents.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use dove_agent_model::{
    Approval, ApprovalKind, ApprovalOption, BudgetState, Command, Event, FlowEvent, Item, NoticeLevel, parse_ask_reply,
};
use dove_llm::{AbortSignal, Model};

use super::{Compiled, NodePath, RunId};
use crate::{
    agent_loop::{Emit, Inbox},
    subagent::registry::Desk,
};

/// How often a waiting agent looks at its abort signal.
const POLL: Duration = Duration::from_millis(50);
/// The share of the budget that warns.
const WARN_AT: f64 = 0.8;
/// "Allow $0.20 more, this run only".
pub(crate) const ALLOW_MORE: &str = "flow-budget-allow";
/// "Raise the flow's limit": the reply's text is the new limit (USD), which
/// the UI saved to the flow.
pub(crate) const RAISE_LIMIT: &str = "flow-budget-raise";
pub(crate) const STOP_RUN: &str = "flow-budget-stop";
const TASK_CONTINUE: &str = "flow-task-budget-continue";
const TASK_RAISE: &str = "flow-task-budget-raise";
const TASK_STOP: &str = "flow-task-budget-stop";

/// One run's budget. Every agent charges its usage deltas; every agent waits
/// in [`Budget::wait`] before each request while the run is paused.
pub(crate) struct Budget(Arc<Meter>);

struct Meter {
    run: RunId,
    /// The flow's name, for the question.
    flow: String,
    emit: Emit,
    desk: Option<Arc<Desk>>,
    spent_micros: AtomicU64,
    state: Mutex<MeterState>,
    changed: Condvar,
}

#[derive(Default)]
struct MeterState {
    limit_usd: Option<f64>,
    /// The 80 % warning went out for the current limit.
    warned: bool,
    /// The share of the budget (spent and reserved, in %) the warning saw.
    warned_pct: u32,
    /// Bumped by every warning: agents remind themselves once per warning.
    warnings: u64,
    paused: bool,
    /// The run stops: the user chose "Stop the run" at its limit, the flow
    /// stops at its limit, or (`by_you`) the user stopped it.
    stopped: bool,
    /// Stopped by the user's Stop, not at its budget.
    by_you: bool,
    /// The flow says "When it's reached: stop": no question, the run stops.
    stop_at_limit: bool,
    /// Stopped automatically because the run hit its budget with `OnBudget::Pause`
    /// while running headless (`desk == None`), where nobody can answer a pause prompt.
    headless_stop: bool,
    /// The question on the desk while paused.
    asking: Option<Arc<str>>,
    /// The node that charged last: the one at work when the limit was reached.
    node: Option<NodePath>,
    /// What the request held back by the limit was expected to cost (USD micros).
    wanted: u64,
    /// "Raise it for every copy": a node's raised budget per task.
    task_limits: HashMap<NodePath, f64>,
    /// What the requests going out now are expected to cost (USD micros):
    /// admitted against the limit before they start.
    reserved: u64,
    /// Unpriced model selectors (`provider/id`) already warned about in this budgeted run.
    unpriced_warned: HashSet<String>,
}

/// Whether a request may go out now ([`Budget::try_reserve`]).
pub(crate) enum Admit {
    /// Yes: what it is expected to cost stays reserved until the guard drops
    /// (once its real cost was charged).
    Go(Reservation),
    /// Not yet: the run is paused, or what's spent and reserved leaves no
    /// room until other requests finish.
    Wait,
    /// Never: the run stopped at its budget; why, for the agent's failure.
    Stop(String),
    /// Never: the user stopped the run; the agent's turn is cut off.
    Aborted,
}

/// A request's expected cost, held against the run's budget while it runs.
pub(crate) struct Reservation {
    meter: Arc<Meter>,
    micros: u64,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut state = self.meter.lock();
        state.reserved = state.reserved.saturating_sub(self.micros);
        drop(state);
        self.meter.changed.notify_all();
    }
}

/// The user's answer when a copy reached its budget per task.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TaskBudget {
    /// Go on up to this much.
    Continue(f64),
    Stop,
}

/// `$15`, `$0.10`, `$12.50`.
pub(crate) fn usd(amount: f64) -> String {
    if amount >= 1.0 && (amount - amount.round()).abs() < 1e-9 { format!("${}", amount.round() as i64) } else { format!("${amount:.2}") }
}

fn micros(usd: f64) -> u64 {
    (usd.max(0.0) * 1e6).round() as u64
}

impl Budget {
    /// The budget of run `run` of flow `flow_name`: `limit_usd` (`None`:
    /// none), its events on `emit`, its questions on `desk` (`None`: nobody
    /// to ask; a paused run waits for `Command::SetRunBudget`).
    pub fn new(run: RunId, flow_name: String, limit_usd: Option<f64>, emit: Emit, desk: Option<Arc<Desk>>) -> Self {
        let state = MeterState { limit_usd: limit_usd.filter(|limit| *limit > 0.0), ..MeterState::default() };
        Self(Arc::new(Meter {
            run,
            flow: flow_name,
            emit,
            desk,
            spent_micros: AtomicU64::new(0),
            state: Mutex::new(state),
            changed: Condvar::new(),
        }))
    }

    /// Add `delta_usd` spent by `node` (`None`: the run's own requests, a
    /// Branch judge, a report summary); the state after it. Crossing 80 %
    /// warns once; reaching the limit pauses the run and raises the question.
    pub fn charge(&self, node: Option<&NodePath>, delta_usd: f64) -> BudgetState {
        let meter = &self.0;
        if let Some(node) = node {
            meter.lock().node = Some(node.clone());
        }
        if delta_usd > 0.0 {
            meter.spent_micros.fetch_add(micros(delta_usd), Ordering::SeqCst);
        }
        let spent = self.spent();
        let mut state = meter.lock();
        let Some(limit) = state.limit_usd else { return BudgetState::Ok };
        if state.stopped || state.paused {
            return if state.paused { BudgetState::Paused } else { BudgetState::Ok };
        }
        if spent >= limit {
            if state.stop_at_limit || meter.desk.is_none() {
                state.stopped = true;
                if !state.stop_at_limit && meter.desk.is_none() {
                    state.headless_stop = true;
                }
                meter.event(spent, limit, BudgetState::Paused);
                drop(state);
                meter.changed.notify_all();
                return BudgetState::Paused;
            }
            state.paused = true;
            meter.event(spent, limit, BudgetState::Paused);
            let ask = meter.desk.is_some() && state.asking.is_none();
            if ask {
                let id: Arc<str> = format!("flow-budget-{}-{}", meter.run, uuid::Uuid::now_v7()).into();
                state.asking = Some(id.clone());
                drop(state);
                Meter::ask_run(&self.0, id, spent, limit);
            }
            return BudgetState::Paused;
        }
        let reserved = state.reserved as f64 / 1e6;
        if spent + reserved >= limit * WARN_AT {
            if !state.warned {
                state.warned = true;
                state.warned_pct = ((spent + reserved) / limit * 100.0).floor().min(100.0) as u32;
                state.warnings += 1;
                meter.event(spent, limit, BudgetState::Warning);
            }
            return BudgetState::Warning;
        }
        BudgetState::Ok
    }

    /// Admit a request expected to cost `estimate_usd` (its prompt at the
    /// input price plus an output estimate): while what's spent plus what
    /// requests in flight reserved plus this one stays within the limit, or
    /// when nothing else is in flight and some budget is left (so one
    /// request may overshoot the limit, by at most its own cost). Crossing
    /// 80 % with it warns; nothing left pauses the run.
    pub fn try_reserve(&self, estimate_usd: f64) -> Admit {
        let meter = &self.0;
        let state = meter.lock();
        // Read under the lock: a request charges before it releases its
        // reservation (which takes the lock), so every released one is in
        // this. Read before it, a request that finished meanwhile would be
        // in neither and let more through.
        let spent = self.spent();
        if state.stopped {
            return if state.by_you { Admit::Aborted } else { Admit::Stop(budget_stop(&state)) };
        }
        if state.paused {
            return Admit::Wait;
        }
        let estimate = micros(estimate_usd);
        let Some(limit) = state.limit_usd else {
            return Admit::Go(self.hold(state, estimate));
        };
        if spent >= limit {
            let mut state = state;
            state.wanted = estimate;
            drop(state);
            self.charge(None, 0.0);
            let state = meter.lock();
            if state.stopped {
                return if state.by_you { Admit::Aborted } else { Admit::Stop(budget_stop(&state)) };
            }
            return Admit::Wait;
        }
        let committed = spent + (state.reserved + estimate) as f64 / 1e6;
        if committed > limit && state.reserved > 0 {
            return Admit::Wait;
        }
        let mut state = state;
        state.wanted = estimate;
        let reservation = self.hold(state, estimate);
        self.charge(None, 0.0);
        Admit::Go(reservation)
    }

    fn hold(&self, mut state: MutexGuard<'_, MeterState>, micros: u64) -> Reservation {
        state.reserved += micros;
        Reservation { meter: self.0.clone(), micros }
    }

    /// What requests in flight reserved (USD).
    pub fn reserved(&self) -> f64 {
        self.0.lock().reserved as f64 / 1e6
    }

    /// Block while the run is paused, until the user raises the limit
    /// ([`Self::set_limit`]), stops (`abort`), or there is no pause; `Err`
    /// says why the agent must stop.
    pub fn wait(&self, abort: &AbortSignal) -> Result<(), String> {
        let meter = &self.0;
        let mut state = meter.lock();
        loop {
            if state.stopped {
                return Err(if state.by_you { "Aborted.".to_owned() } else { budget_stop(&state) });
            }
            if state.paused && meter.desk.is_none() {
                state.paused = false;
                state.stopped = true;
                state.headless_stop = !state.stop_at_limit;
                let msg = budget_stop(&state);
                drop(state);
                meter.changed.notify_all();
                return Err(msg);
            }
            if !state.paused {
                return Ok(());
            }
            if abort.is_aborted() {
                return Err("Aborted.".to_owned());
            }
            state = meter.changed.wait_timeout(state, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Reaching the limit stops the run instead of pausing it to ask.
    pub fn stop_at_limit(&self) {
        self.0.lock().stop_at_limit = true;
    }

    /// `Command::SetRunBudget`: the new limit (`None`: none); paused agents go on.
    pub fn set_limit(&self, limit_usd: Option<f64>) {
        let meter = &self.0;
        let spent = self.spent();
        let limit_usd = limit_usd.filter(|limit| *limit > 0.0);
        // Shown before the agents it frees go on, so nothing they do lands
        // ahead of it.
        if let Some(limit) = limit_usd {
            let state = if spent >= limit * WARN_AT { BudgetState::Warning } else { BudgetState::Ok };
            meter.event(spent, limit, state);
        }
        let mut state = meter.lock();
        state.limit_usd = limit_usd;
        state.warned = limit_usd.is_some_and(|limit| spent >= limit * WARN_AT);
        let asking = state.asking.take();
        state.paused = false;
        drop(state);
        if let (Some(id), Some(desk)) = (asking, &meter.desk) {
            desk.withdraw(&id);
        }
        meter.changed.notify_all();
        // Lowered below what was spent: paused again at once.
        self.charge(None, 0.0);
    }

    /// The user stopped the run (`Command::Cancel`): every agent of it
    /// stops at its next request, cut off rather than failed.
    pub fn stop(&self) {
        self.halt(true);
    }

    /// "Stop and keep what's done" at the run's limit: every agent of it
    /// stops at its next request, failed on its budget.
    fn stop_at_budget(&self) {
        self.halt(false);
    }

    fn halt(&self, by_you: bool) {
        let meter = &self.0;
        let asking = {
            let mut state = meter.lock();
            state.paused = false;
            state.stopped = true;
            state.by_you |= by_you;
            state.asking.take()
        };
        if let (Some(id), Some(desk)) = (asking, &meter.desk) {
            desk.withdraw(&id);
        }
        meter.changed.notify_all();
    }

    /// The run stops (at its budget or by the user's Stop): it finishes `Stopped`.
    pub fn stopped(&self) -> bool {
        self.0.lock().stopped
    }

    /// The user's Stop stopped the run, not its budget.
    pub fn stopped_by_you(&self) -> bool {
        self.0.lock().by_you
    }

    pub fn paused(&self) -> bool {
        self.0.lock().paused
    }

    pub fn spent(&self) -> f64 {
        self.0.spent_micros.load(Ordering::SeqCst) as f64 / 1e6
    }

    pub fn limit(&self) -> Option<f64> {
        self.0.lock().limit_usd
    }

    /// Warn once per unpriced model when a flow run (or step) has an active USD
    /// budget, since `$0.00` token pricing prevents USD limits from firing.
    pub fn note_unpriced(&self, model: &Model, task_budget: Option<f64>) {
        let rates = &model.pricing;
        if rates.input > 0.0 || rates.output > 0.0 || rates.cache_read > 0.0 || rates.cache_write > 0.0 {
            return;
        }
        let run_limit = self.limit();
        let step_limit = task_budget.filter(|limit| limit.is_finite() && *limit > 0.0);
        if run_limit.is_none() && step_limit.is_none() {
            return;
        }
        let selector = format!("{}/{}", model.provider, model.id);
        let first = self.0.lock().unpriced_warned.insert(selector.clone());
        if !first {
            return;
        }
        let scope = match (run_limit, step_limit) {
            (Some(limit), _) => format!("this flow's {} budget", usd(limit)),
            (None, Some(limit)) => format!("this step's {} task budget", usd(limit)),
            (None, None) => return,
        };
        let text = format!("Model ‘{selector}’ has no pricing configured: spend reports $0.00 and {scope} cannot be enforced for it.");
        (self.0.emit)(Event::ItemAdded(Item::Notice {
            id: format!("flow-unpriced-{}-{}", self.0.run, uuid::Uuid::now_v7()).into(),
            level: NoticeLevel::Warning,
            text,
        }));
    }

    /// The warnings so far, and the reminder agents get once per warning.
    pub fn warning(&self) -> (u64, Option<String>) {
        let state = self.0.lock();
        let text = state.limit_usd.filter(|_| state.warned).map(|limit| {
            format!(
                "<system-reminder>\nThe run has used {} % of its {} budget; finish what you're doing and report.\n</system-reminder>",
                state.warned_pct.max(((self.spent() / limit) * 100.0).floor().min(100.0) as u32),
                usd(limit)
            )
        });
        (state.warnings, text)
    }

    /// A copy of `node`'s budget per task: the node's own (`budget`), or
    /// what the user raised it to for every copy in this run.
    pub fn task_limit(&self, node: &NodePath, budget: f64) -> f64 {
        self.0.lock().task_limits.get(node).copied().unwrap_or(budget).max(budget)
    }

    /// `copy` (an agent of `node`, `role` its role's name) has spent its
    /// budget per task, `limit`: ask the user, blocking until they answer
    /// or `abort` fires (then [`TaskBudget::Stop`]). Without a desk nobody
    /// can answer: the copy stops.
    pub fn ask_task(&self, node: &NodePath, copy: &str, role: &str, limit: f64, abort: &AbortSignal) -> TaskBudget {
        let meter = &self.0;
        let Some(desk) = &meter.desk else { return TaskBudget::Stop };
        let more = limit * 2.0;
        let option = |id: &str, label: String, kind| ApprovalOption { id: id.into(), label, kind };
        let id: Arc<str> = format!("flow-task-budget-{}-{}", meter.run, uuid::Uuid::now_v7()).into();
        let approval = Approval {
            id: id.clone(),
            request: None,
            expires_at: None,
            title: format!("{copy} reached its {} task budget. Continue?", usd_exact(limit)),
            detail: Some(format!("Flock flow ‘{}’: the other agents of the run go on meanwhile.", meter.flow)),
            tool: None,
            options: vec![
                option(TASK_CONTINUE, format!("Continue up to {}", usd(more)), ApprovalKind::Choice),
                option(TASK_RAISE, format!("Raise it for every {role} copy in this run"), ApprovalKind::Choice),
                option(TASK_STOP, "Stop this copy".to_owned(), ApprovalKind::RejectOnce),
            ],
        };
        let (reply, answers) = mpsc::channel();
        desk.request(approval, reply);
        loop {
            match answers.recv_timeout(POLL) {
                Ok(Inbox::Ui(Command::Respond { option, .. })) => {
                    return match &*option {
                        TASK_CONTINUE => TaskBudget::Continue(more),
                        TASK_RAISE => {
                            meter.lock().task_limits.insert(node.clone(), more);
                            meter.changed.notify_all();
                            TaskBudget::Continue(more)
                        }
                        _ => TaskBudget::Stop,
                    };
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) if !abort.is_aborted() => {}
                Err(_) => {
                    desk.withdraw(&id);
                    return TaskBudget::Stop;
                }
            }
        }
    }
}

/// `$10.00`, `$0.05`.
fn usd_exact(amount: f64) -> String {
    format!("${amount:.2}")
}

impl Meter {
    fn lock(&self) -> MutexGuard<'_, MeterState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn event(&self, spent: f64, limit: f64, state: BudgetState) {
        (self.emit)(Event::Flow(FlowEvent::Budget { run: self.run.clone(), total_usd: spent, limit_usd: limit, state }));
    }

    /// Raise "Reached this run's limit" on the desk (sheet 151912) and act
    /// on the answer on a thread of its own (charging never blocks): allow
    /// a little more for this run only, a new limit (the UI saved it to the
    /// flow), or stop and keep what's done.
    fn ask_run(meter: &Arc<Self>, id: Arc<str>, spent: f64, limit: f64) {
        let Some(desk) = &meter.desk else { return };
        let option = |id: &str, label: String, kind| ApprovalOption { id: id.into(), label, kind };
        let (node, wanted) = {
            let state = meter.lock();
            (state.node.clone(), state.wanted as f64 / 1e6)
        };
        let allow = allowance(spent, limit, wanted);
        let card = crate::agent_loop::pausing::facts(&[
            ("kind", "budget".into()),
            ("node", node.map(|node| node.to_string()).unwrap_or_default()),
            ("flow", meter.flow.clone()),
            ("spent", format!("{spent:.2}")),
            ("limit", format!("{limit:.2}")),
            ("need", if wanted > 0.0 { format!("{wanted:.2}") } else { String::new() }),
            ("allow", format!("{allow:.2}")),
        ]);
        let approval = Approval {
            id,
            request: None,
            expires_at: None,
            title: format!("‘{}’ reached its {} limit for a run.", meter.flow, usd_exact(limit)),
            detail: Some(format!(
                "The run has spent {} of {}. Its agents wait before their next request until you answer.\n\n{card}",
                usd_exact(spent),
                usd_exact(limit)
            )),
            tool: None,
            options: vec![
                option(ALLOW_MORE, format!("Allow {} more, this run only", usd_exact(allow)), ApprovalKind::Choice),
                option(RAISE_LIMIT, "Raise the flow's limit".to_owned(), ApprovalKind::Typed),
                option(STOP_RUN, "Stop and keep what's done".to_owned(), ApprovalKind::RejectOnce),
            ],
        };
        let (reply, answers) = mpsc::channel();
        desk.request(approval, reply);
        let budget = Budget(meter.clone());
        let spawned = thread::Builder::new().name("dove-flow-budget".into()).spawn(move || {
            // Withdrawn (SetRunBudget, stop, the session ended): the sender goes, and so does this.
            while let Ok(answer) = answers.recv() {
                let Inbox::Ui(Command::Respond { option, .. }) = answer else { continue };
                {
                    let mut state = budget.0.lock();
                    state.asking = None;
                }
                let (picked, typed) = parse_ask_reply(&option);
                let raised =
                    typed.and_then(|typed| typed.trim().trim_start_matches('$').parse::<f64>().ok()).filter(|raised| *raised > 0.0);
                match (picked.first().copied(), raised) {
                    (Some(ALLOW_MORE), _) => budget.set_limit(Some(limit + allow)),
                    (Some(RAISE_LIMIT), Some(raised)) => budget.set_limit(Some(raised)),
                    _ => budget.stop_at_budget(),
                }
                return;
            }
        });
        if let Err(error) = spawned {
            log::error!("can't wait for the budget answer: {error}");
        }
    }
}

/// Why an agent stops at a run stopped at its budget: "Stopped: the run
/// spent its $1 budget and you chose to stop it." (no choice when the flow
/// stops at its limit by itself).
fn budget_stop(state: &MeterState) -> String {
    let limit = state.limit_usd.map(usd).unwrap_or_default();
    if state.stop_at_limit {
        format!("Stopped: the run spent its {limit} budget.")
    } else if state.headless_stop {
        format!("Stopped: the run spent its {limit} budget (no interactive UI available to approve pausing).")
    } else {
        format!("Stopped: the run spent its {limit} budget and you chose to stop it.")
    }
}

/// "Allow $0.20 more": enough for what was spent past the limit and what
/// the next request needs (a quarter of the limit when that isn't known),
/// rounded up to a round step.
pub(crate) fn allowance(spent: f64, limit: f64, wanted: f64) -> f64 {
    let need = (spent - limit).max(0.0) + if wanted > 0.0 { wanted } else { limit * 0.25 };
    let step = if need < 1.0 {
        0.1
    } else if need < 10.0 {
        1.0
    } else {
        5.0
    };
    ((need / step - 1e-9).ceil().max(1.0) * step * 100.0).round() / 100.0
}

/// Seats: copies at once per node, agents at once per run.
pub(crate) struct Gates(Arc<Seats>);

struct Seats {
    /// Copies at once by node.
    copies: HashMap<NodePath, usize>,
    max_agents: usize,
    taken: Mutex<SeatsTaken>,
    freed: Condvar,
}

#[derive(Default)]
struct SeatsTaken {
    next_id: u64,
    total: usize,
    by_node: HashMap<NodePath, usize>,
    /// Live admissions by id: whether each currently counts against `total`
    /// and `by_node`, and how many concurrent yields are parked on it.
    entries: HashMap<u64, SeatEntry>,
}

struct SeatEntry {
    held: bool,
    parked: usize,
}

impl Default for Gates {
    /// No limits worth the name (a run of no flow).
    fn default() -> Self {
        Self(Arc::new(Seats { copies: HashMap::new(), max_agents: usize::MAX, taken: Mutex::default(), freed: Condvar::new() }))
    }
}

impl Gates {
    /// The gates of a run of `compiled`: each agent node's copies at once
    /// and the flow's agents at once.
    pub fn new(compiled: &Compiled) -> Self {
        let copies = compiled.agents.iter().map(|(path, agent)| (path.clone(), usize::from(agent.copies.max(1)))).collect();
        let max_agents = usize::from(compiled.limits.max_agents.max(1));
        Self(Arc::new(Seats { copies, max_agents, taken: Mutex::default(), freed: Condvar::new() }))
    }

    /// Wait for a seat for a copy of `node` (its `copies` and the run's
    /// `max_agents`); `None` when `abort` fired first.
    pub fn admit(&self, node: &NodePath, abort: &AbortSignal) -> Option<Admission> {
        let seats = &self.0;
        let copies = seats.copies.get(node).copied().unwrap_or(usize::MAX);
        let mut taken = seats.taken.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let of_node = taken.by_node.get(node).copied().unwrap_or(0);
            if of_node < copies && taken.total < seats.max_agents {
                taken.next_id += 1;
                let id = taken.next_id;
                taken.total += 1;
                *taken.by_node.entry(node.clone()).or_default() += 1;
                taken.entries.insert(id, SeatEntry { held: true, parked: 0 });
                return Some(Admission { seats: self.0.clone(), node: node.clone(), id, abort: abort.clone() });
            }
            if abort.is_aborted() {
                return None;
            }
            taken = seats.freed.wait_timeout(taken, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Copies of `node` running now, and agents of the run.
    pub fn running(&self, node: &NodePath) -> (usize, usize) {
        let taken = self.0.taken.lock().unwrap_or_else(PoisonError::into_inner);
        (taken.by_node.get(node).copied().unwrap_or(0), taken.total)
    }
}

/// A held seat; dropping it frees it.
pub(crate) struct Admission {
    seats: Arc<Seats>,
    node: NodePath,
    id: u64,
    abort: AbortSignal,
}

impl Admission {
    /// A cloneable handle that can temporarily yield this seat while the
    /// owning agent is parked waiting on children or peers, without extending
    /// the admission's lifetime.
    pub fn handle(&self) -> SeatHandle {
        SeatHandle { seats: self.seats.clone(), node: self.node.clone(), id: self.id, agent_abort: self.abort.clone() }
    }

    /// Yield this seat for the lifetime of the returned guard: releases both
    /// the global `max_agents` seat and the node's `copies` seat immediately,
    /// then re-acquires them (honoring `abort`) when the guard drops.
    pub fn yield_seat(&self, abort: &AbortSignal) -> SeatYield {
        self.handle().yield_seat(abort)
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        let mut taken = self.seats.taken.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = taken.entries.remove(&self.id) {
            if entry.held {
                taken.total = taken.total.saturating_sub(1);
                if let Some(count) = taken.by_node.get_mut(&self.node) {
                    *count = count.saturating_sub(1);
                }
            }
            drop(taken);
            self.seats.freed.notify_all();
        }
    }
}

/// Cloneable handle to a live [`Admission`] for yielding its seat while
/// parked waiting on nested tasks, `wait_agents`, `ask_agent`, or `inbox`.
/// Dropping a handle never frees the admission, and holding one never delays
/// [`Admission::drop`].
#[derive(Clone)]
pub(crate) struct SeatHandle {
    seats: Arc<Seats>,
    node: NodePath,
    id: u64,
    agent_abort: AbortSignal,
}

impl SeatHandle {
    /// Temporarily release the seat while parked waiting on children or peers.
    /// Nested/concurrent parks on the same admission are ref-counted so the
    /// underlying seat is released once and cannot underflow.
    pub fn park(&self) {
        let mut taken = self.seats.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = taken.entries.get_mut(&self.id) else { return };
        entry.parked += 1;
        let wake = entry.held || entry.parked == 1;
        if entry.held {
            entry.held = false;
            taken.total = taken.total.saturating_sub(1);
            if let Some(count) = taken.by_node.get_mut(&self.node) {
                *count = count.saturating_sub(1);
            }
        }
        drop(taken);
        if wake {
            self.seats.freed.notify_all();
        }
    }

    /// Re-acquire the seat after [`Self::park`], once no other concurrent
    /// yield on the same admission is still parked. Honors both the call's
    /// `abort` and the admission's own abort signal.
    pub fn unpark(&self, abort: &AbortSignal) -> bool {
        let mut taken = self.seats.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = taken.entries.get_mut(&self.id) else { return false };
        entry.parked = entry.parked.saturating_sub(1);
        if entry.parked > 0 || entry.held {
            return true;
        }
        self.acquire_locked(taken, abort)
    }

    /// Ensure the seat is held if the admission is still alive and unparked
    /// (e.g. after a single cancelled tool call returned without re-acquiring
    /// while the owning agent continues).
    pub fn ensure_held(&self, abort: &AbortSignal) -> bool {
        let taken = self.seats.taken.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = taken.entries.get(&self.id) else { return false };
        if entry.parked > 0 || entry.held {
            return true;
        }
        self.acquire_locked(taken, abort)
    }

    fn acquire_locked(&self, mut taken: MutexGuard<'_, SeatsTaken>, abort: &AbortSignal) -> bool {
        let copies = self.seats.copies.get(&self.node).copied().unwrap_or(usize::MAX);
        loop {
            let Some(entry) = taken.entries.get(&self.id) else { return false };
            if entry.parked > 0 || entry.held {
                return true;
            }
            let of_node = taken.by_node.get(&self.node).copied().unwrap_or(0);
            if of_node < copies && taken.total < self.seats.max_agents {
                taken.total += 1;
                *taken.by_node.entry(self.node.clone()).or_default() += 1;
                if let Some(entry) = taken.entries.get_mut(&self.id) {
                    entry.held = true;
                }
                return true;
            }
            if abort.is_aborted() || self.agent_abort.is_aborted() {
                return false;
            }
            taken = self.seats.freed.wait_timeout(taken, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Yield the seat for the lifetime of the returned RAII guard.
    pub fn yield_seat(&self, abort: &AbortSignal) -> SeatYield {
        self.park();
        SeatYield { handle: self.clone(), abort: abort.clone() }
    }
}

/// RAII guard returned by [`Admission::yield_seat`] / [`SeatHandle::yield_seat`]:
/// keeps the seat yielded until dropped, then re-acquires it (panic-safe).
pub(crate) struct SeatYield {
    handle: SeatHandle,
    abort: AbortSignal,
}

impl Drop for SeatYield {
    fn drop(&mut self) {
        self.handle.unpark(&self.abort);
    }
}

#[cfg(test)]
mod tests;
