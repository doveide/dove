//! A session's Flock flow as the UI draws it (flow-design.md §3.11): the flow
//! it runs, from the runtime's `Loaded` snapshot (parsed once, so the live
//! view never draws a newer edit than what runs), and its current or last
//! run, built from the `Event::Flow`s in order.
//!
//! Pure: no GPUI. The composer's flow chip reads [`FlowView::name`] and
//! [`FlowView::chosen_by`]; the Orchestration view's run panel reads
//! [`FlowView::run`].

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{BudgetState, ChosenBy, FlowEvent, NodePath, NodeState, Pulse, RunId, RunOutcome};
use dove_flow::model::Flow;

/// How long a wire's pill stays after something travelled it.
pub const PULSE_LIFE: Duration = Duration::from_secs(4);

/// The flow a session runs, and its run.
#[derive(Clone, Debug)]
pub struct FlowView {
    /// Its id (`flock` for the built-in).
    pub id: Arc<str>,
    pub name: String,
    pub rev: u32,
    pub chosen_by: ChosenBy,
    /// The snapshot as it runs; `None` when it didn't parse (`error` says why).
    pub flow: Option<Arc<Flow>>,
    pub error: Option<String>,
    /// The run going on, or the last one.
    pub run: Option<RunView>,
    /// Non-replayed custom-flow run ids that finished with a failure on this
    /// session, newest last (bounded). Preserved across subsequent `RunStarted`
    /// and `Loaded` events so fast failures overwritten by a queued run still
    /// surface a bell notice.
    pub failed_runs: Vec<RunId>,
    /// Bumped on every change, so views redraw only when it moved.
    pub changes: u64,
}

/// One firing of a trigger through the graph.
#[derive(Clone, Debug)]
pub struct RunView {
    pub id: RunId,
    /// Read only by the automation harness's `state`.
    #[cfg(automation)]
    pub trigger: NodePath,
    /// When it started here (for the header's clock).
    pub started: Instant,
    /// The budget's limit (`None`: no budget), raised when the user continues.
    pub limit_usd: Option<f64>,
    pub spent_usd: f64,
    pub budget: BudgetState,
    pub nodes: HashMap<NodePath, NodeRun>,
    /// Every agent copy started in the run → its node, in start order.
    pub agents: Vec<(Arc<str>, NodePath)>,
    /// What travelled the wires lately (newest last); older than
    /// [`PULSE_LIFE`] are dropped.
    pub pulses: Vec<WirePulse>,
    /// Report to you's destinations, as they were delivered (or previewed).
    pub reports: Vec<Reported>,
    pub finished: Option<Finished>,
    /// Rebuilt from a resumed chat's saved node states (no `RunStarted`):
    /// what ran last time, not something running now.
    pub replayed: bool,
}

/// A node's state in a run.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRun {
    pub state: NodeState,
    /// "1 of 2 arrived", "round 2 of 5".
    pub detail: Option<String>,
    /// An agent node's copies (agent id, state), in start order.
    pub copies: Vec<(Arc<str>, NodeState)>,
    /// `(done, total)` on a swarm or a many-copy node.
    pub progress: Option<(u32, u32)>,
    /// What it has spent in this run.
    pub spend_usd: f64,
}

impl Default for NodeRun {
    fn default() -> Self {
        Self { state: NodeState::Idle, detail: None, copies: Vec::new(), progress: None, spend_usd: 0. }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WirePulse {
    /// Scope path + wire id (`w3`, `n9/w2`).
    pub wire: Arc<str>,
    pub pulse: Pulse,
    pub label: String,
    pub at: Instant,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reported {
    pub destination: String,
    pub ok: bool,
    pub preview: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub outcome: RunOutcome,
    pub cost_usd: f64,
    pub duration: Duration,
    /// What the run changed in the project, across resumes (the built-in
    /// flow's, measured from where it began).
    pub files: Option<usize>,
}

impl FlowView {
    /// The flow a `Loaded` event names; `file` is its `.dove-flow` JSON.
    pub fn loaded(id: Arc<str>, name: String, rev: u32, chosen_by: ChosenBy, file: &str) -> Self {
        let (flow, error) = match dove_flow::parse(file) {
            Ok(flow) => (Some(Arc::new(flow)), None),
            Err(err) => (None, Some(err.to_string())),
        };
        Self { id, name, rev, chosen_by, flow, error, run: None, failed_runs: Vec::new(), changes: 0 }
    }

    /// Whether this is the built-in "Flock (default)".
    pub fn is_builtin(&self) -> bool {
        &*self.id == dove_flow::BUILTIN_ID
    }

    /// Whether flow execution is turned off ("No flow": single solo agent).
    pub fn is_off(&self) -> bool {
        &*self.id == dove_flow::OFF_ID
    }

    /// Whether this is a user or project custom flow (neither the built-in
    /// Default team nor No flow).
    pub fn is_custom(&self) -> bool {
        !self.is_builtin() && !self.is_off()
    }

    /// A run is going on.
    pub fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.live())
    }

    /// Record a non-replayed custom-flow failure so notifications still catch
    /// it even if a queued run immediately replaces `self.run`.
    fn record_failure(&mut self, id: RunId) {
        if !self.is_custom() || self.failed_runs.iter().any(|known| known == &id) {
            return;
        }
        const MAX_FAILED_RUNS: usize = 32;
        if self.failed_runs.len() >= MAX_FAILED_RUNS {
            self.failed_runs.remove(0);
        }
        self.failed_runs.push(id);
    }

    /// Finalize any in-flight live run when the session's backend exits
    /// unexpectedly (or closes) without emitting `FlowEvent::RunFinished`.
    /// Returns whether anything changed.
    pub fn finalize_on_exit(&mut self, failure: Option<&str>, now: Instant) -> bool {
        let Some(run) = self.run.as_mut().filter(|run| run.live()) else {
            return false;
        };
        let run_id = run.id.clone();
        let outcome = match failure {
            Some(why) => RunOutcome::Failure(why.into()),
            None => RunOutcome::Stopped,
        };
        let settle = |state: &mut NodeState| {
            if matches!(state, NodeState::Running | NodeState::Waiting | NodeState::NeedsYou) {
                *state = match failure {
                    Some(why) => NodeState::Failed(why.into()),
                    None => NodeState::Idle,
                };
            }
        };
        for node in run.nodes.values_mut() {
            settle(&mut node.state);
            for (_, copy_state) in &mut node.copies {
                settle(copy_state);
            }
        }
        run.pulses.clear();
        run.finished = Some(Finished { outcome, cost_usd: run.spent_usd, duration: run.elapsed(now), files: None });
        if failure.is_some() {
            self.record_failure(run_id);
        }
        self.changes += 1;
        true
    }

    /// Fold `event` in. `this` is the session's view (`None` before the
    /// first `Loaded`); events of a run arriving before any `Loaded` start a
    /// view without a flow. Returns whether anything changed.
    pub fn apply(this: &mut Option<FlowView>, event: FlowEvent, now: Instant) -> bool {
        if let FlowEvent::Loaded { flow, name, rev, chosen_by, file } = event {
            let old = this.take();
            let changes = old.as_ref().map_or(0, |old| old.changes + 1);
            let failed_runs = old.as_ref().map_or_else(Vec::new, |old| old.failed_runs.clone());
            // The same snapshot again (a resume replay) keeps the run drawn.
            let run = old.filter(|old| old.id == flow && old.rev == rev).and_then(|old| old.run);
            let mut view = FlowView::loaded(flow, name, rev, chosen_by, &file);
            view.run = run;
            view.failed_runs = failed_runs;
            view.changes = changes;
            *this = Some(view);
            return true;
        }
        let view = this.get_or_insert_with(|| FlowView {
            id: dove_flow::BUILTIN_ID.into(),
            name: String::new(),
            rev: 0,
            chosen_by: ChosenBy::Builtin,
            flow: None,
            error: None,
            run: None,
            failed_runs: Vec::new(),
            changes: 0,
        });
        let changed = view.apply_run(event, now);
        if changed {
            view.changes += 1;
        }
        changed
    }

    fn apply_run(&mut self, event: FlowEvent, now: Instant) -> bool {
        let fresh = |id: RunId, limit_usd: Option<f64>, replayed: bool| RunView {
            id,
            // A replayed run's trigger isn't known; `RunStarted` sets it.
            #[cfg(automation)]
            trigger: NodePath::from(""),
            started: now,
            limit_usd,
            spent_usd: 0.,
            budget: BudgetState::Ok,
            nodes: HashMap::new(),
            agents: Vec::new(),
            pulses: Vec::new(),
            reports: Vec::new(),
            finished: None,
            replayed,
        };
        if let FlowEvent::RunStarted {
            run,
            #[cfg(automation)]
            trigger,
            #[cfg(not(automation))]
                trigger: _,
            at: _,
            budget_usd,
        } = event
        {
            self.run = Some(RunView {
                #[cfg(automation)]
                trigger,
                ..fresh(run, budget_usd, false)
            });
            return true;
        }
        // A resumed chat replays its last run's node states, then how it
        // ended, without a `RunStarted`: they draw what ran.
        if let FlowEvent::Node { run, .. } | FlowEvent::RunFinished { run, .. } = &event
            && self.run.as_ref().is_none_or(|current| current.id != *run && (current.finished.is_some() || current.replayed))
        {
            self.run = Some(fresh(run.clone(), None, true));
        }
        let Some(current) = self.run.as_mut() else { return false };
        // Another run's straggler (none should come after RunFinished).
        if event_run(&event).is_some_and(|run| *run != current.id) {
            return false;
        }
        match event {
            FlowEvent::Loaded { .. } | FlowEvent::RunStarted { .. } => unreachable!("handled above"),
            FlowEvent::Node { node, state, detail, .. } => {
                let entry = current.nodes.entry(node).or_default();
                entry.state = state;
                entry.detail = detail;
            }
            FlowEvent::Copy { node, agent, state, .. } => {
                if !current.agents.iter().any(|(known, _)| *known == agent) {
                    current.agents.push((agent.clone(), node.clone()));
                }
                let entry = current.nodes.entry(node).or_default();
                match entry.copies.iter_mut().find(|(known, _)| *known == agent) {
                    Some(copy) => copy.1 = state,
                    None => entry.copies.push((agent, state)),
                }
            }
            FlowEvent::Progress { node, done, total, .. } => {
                current.nodes.entry(node).or_default().progress = Some((done, total));
            }
            FlowEvent::Wire { wire, pulse, label, .. } => {
                current.pulses.retain(|old| old.wire != wire && now.duration_since(old.at) < PULSE_LIFE);
                current.pulses.push(WirePulse { wire, pulse, label, at: now });
            }
            FlowEvent::Spend { node, node_usd, total_usd, .. } => {
                if let Some(node) = node {
                    current.nodes.entry(node).or_default().spend_usd = node_usd;
                }
                current.spent_usd = total_usd;
            }
            FlowEvent::Budget { total_usd, limit_usd, state, .. } => {
                current.spent_usd = total_usd;
                current.limit_usd = Some(limit_usd);
                current.budget = state;
            }
            FlowEvent::Reported { destination, ok, preview, detail, .. } => {
                current.reports.push(Reported { destination, ok, preview, detail });
            }
            FlowEvent::RunFinished { outcome, cost_usd, duration_ms, files, .. } => {
                let failed_id = (!current.replayed && matches!(outcome, RunOutcome::Failure(_))).then(|| current.id.clone());
                current.spent_usd = cost_usd;
                current.finished = Some(Finished { outcome, cost_usd, duration: Duration::from_millis(duration_ms), files });
                // Nothing animates once it is over.
                current.pulses.clear();
                if let Some(id) = failed_id {
                    self.record_failure(id);
                }
            }
        }
        true
    }
}

impl RunView {
    /// Going on now: started here and not finished (a replayed last run isn't).
    pub fn live(&self) -> bool {
        self.finished.is_none() && !self.replayed
    }

    /// How long it ran, or has been running at `now`.
    pub fn elapsed(&self, now: Instant) -> Duration {
        match &self.finished {
            Some(finished) => finished.duration,
            None => now.saturating_duration_since(self.started),
        }
    }

    /// The pulses still showing at `now`.
    pub fn live_pulses(&self, now: Instant) -> impl Iterator<Item = &WirePulse> {
        self.pulses.iter().filter(move |pulse| now.saturating_duration_since(pulse.at) < PULSE_LIFE)
    }

    /// The node waiting on the user, if any (an Ask me first, a paused budget).
    pub fn needs_you(&self) -> bool {
        self.live() && (self.budget == BudgetState::Paused || self.nodes.values().any(|node| node.state == NodeState::NeedsYou))
    }
}

/// The run an event belongs to (`None` for `Loaded`).
fn event_run(event: &FlowEvent) -> Option<&RunId> {
    match event {
        FlowEvent::Loaded { .. } => None,
        FlowEvent::RunStarted { run, .. }
        | FlowEvent::Node { run, .. }
        | FlowEvent::Copy { run, .. }
        | FlowEvent::Progress { run, .. }
        | FlowEvent::Wire { run, .. }
        | FlowEvent::Spend { run, .. }
        | FlowEvent::Budget { run, .. }
        | FlowEvent::Reported { run, .. }
        | FlowEvent::RunFinished { run, .. } => Some(run),
    }
}

/// "1m 12s", "48s", "1h 03m".
pub fn clock(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

/// `$0.84`, `$10`, `$12.50`, `$0.003`.
pub fn usd(amount: f64) -> String {
    if amount >= 1. && (amount - amount.round()).abs() < 0.005 {
        format!("${}", amount.round() as i64)
    } else if amount > 0. && amount < 0.01 {
        format!("${amount:.3}")
    } else {
        format!("${amount:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn file() -> String {
        include_str!("../../../dove-flow/tests/fixtures/research-build.dove-flow").to_owned()
    }

    fn loaded(rev: u32) -> FlowEvent {
        FlowEvent::Loaded { flow: "rb".into(), name: "Research + build".into(), rev, chosen_by: ChosenBy::Project, file: file().into() }
    }

    fn run(id: &str) -> Arc<str> {
        id.into()
    }

    #[test]
    fn a_run_folds_into_node_states_copies_pulses_and_spend() {
        let now = Instant::now();
        let mut view = None;
        assert!(FlowView::apply(&mut view, loaded(3), now));
        let flow = view.as_ref().unwrap();
        assert!(flow.flow.is_some(), "the fixture parses: {:?}", flow.error);
        assert_eq!((flow.name.as_str(), flow.rev, flow.chosen_by), ("Research + build", 3, ChosenBy::Project));
        assert!(!flow.running());

        let r = run("r1");
        let events = [
            FlowEvent::RunStarted { run: r.clone(), trigger: "n1".into(), at: 0, budget_usd: Some(10.) },
            FlowEvent::Node { run: r.clone(), node: "n1".into(), state: NodeState::Done, detail: None },
            FlowEvent::Node { run: r.clone(), node: "n3".into(), state: NodeState::Running, detail: None },
            FlowEvent::Copy { run: r.clone(), node: "n3/n2".into(), agent: "Researcher".into(), state: NodeState::Running },
            FlowEvent::Copy { run: r.clone(), node: "n3/n2".into(), agent: "Researcher2".into(), state: NodeState::Queued },
            FlowEvent::Copy { run: r.clone(), node: "n3/n2".into(), agent: "Researcher".into(), state: NodeState::Done },
            FlowEvent::Progress { run: r.clone(), node: "n3".into(), done: 9, total: 12 },
            FlowEvent::Node { run: r.clone(), node: "n5".into(), state: NodeState::Waiting, detail: Some("1 of 2 arrived".into()) },
            FlowEvent::Wire { run: r.clone(), wire: "w4".into(), pulse: Pulse::Result, label: "findings · 3 docs".into() },
            FlowEvent::Spend { run: r.clone(), node: Some("n3".into()), node_usd: 0.31, total_usd: 0.84 },
        ];
        for event in events {
            assert!(FlowView::apply(&mut view, event, now));
        }
        let flow = view.as_ref().unwrap();
        let current = flow.run.as_ref().unwrap();
        assert!(flow.running());
        assert_eq!(current.nodes["n3"].progress, Some((9, 12)));
        assert_eq!(current.nodes["n3"].spend_usd, 0.31);
        assert_eq!(current.nodes["n5"].detail.as_deref(), Some("1 of 2 arrived"));
        assert_eq!(
            current.nodes["n3/n2"].copies,
            vec![(Arc::from("Researcher"), NodeState::Done), (Arc::from("Researcher2"), NodeState::Queued)]
        );
        assert!(current.agents.iter().any(|(agent, node)| &**agent == "Researcher2" && &**node == "n3/n2"));
        assert_eq!(current.agents.len(), 2);
        assert_eq!(current.spent_usd, 0.84);
        assert_eq!(current.live_pulses(now).count(), 1);
        assert_eq!(current.live_pulses(now + PULSE_LIFE).count(), 0, "pills fade after 4 s");

        // A paused budget needs the user; continuing clears it.
        let paused = FlowEvent::Budget { run: r.clone(), total_usd: 10.02, limit_usd: 10., state: BudgetState::Paused };
        FlowView::apply(&mut view, paused, now);
        assert!(view.as_ref().unwrap().run.as_ref().unwrap().needs_you());
        let raised = FlowEvent::Budget { run: r.clone(), total_usd: 10.02, limit_usd: 15., state: BudgetState::Ok };
        FlowView::apply(&mut view, raised, now);
        let current = view.as_ref().unwrap().run.as_ref().unwrap();
        assert!(!current.needs_you());
        assert_eq!(current.limit_usd, Some(15.));

        // Another run's event is ignored; the finish stops everything.
        assert!(!FlowView::apply(
            &mut view,
            FlowEvent::Node { run: run("old"), node: "n1".into(), state: NodeState::Failed("x".into()), detail: None },
            now
        ));
        let finished = FlowEvent::RunFinished { run: r, outcome: RunOutcome::Success, cost_usd: 10.4, duration_ms: 72_000, files: None };
        FlowView::apply(&mut view, finished, now);
        let flow = view.as_ref().unwrap();
        let current = flow.run.as_ref().unwrap();
        assert!(!flow.running());
        assert_eq!(current.elapsed(now + Duration::from_secs(500)), Duration::from_secs(72));
        assert_eq!(current.spent_usd, 10.4);
        assert!(current.pulses.is_empty());
    }

    #[test]
    fn a_replayed_snapshot_keeps_the_run_and_a_new_flow_drops_it() {
        let now = Instant::now();
        let mut view = None;
        FlowView::apply(&mut view, loaded(3), now);
        FlowView::apply(&mut view, FlowEvent::RunStarted { run: run("r1"), trigger: "n1".into(), at: 0, budget_usd: None }, now);
        FlowView::apply(&mut view, loaded(3), now);
        assert!(view.as_ref().unwrap().run.is_some());
        FlowView::apply(&mut view, loaded(4), now);
        assert!(view.as_ref().unwrap().run.is_none(), "another rev: its nodes may differ");
    }

    #[test]
    fn a_bad_snapshot_says_why_and_run_events_before_loaded_still_count() {
        let mut view = FlowView::loaded("x".into(), "X".into(), 1, ChosenBy::Chat, "{}");
        assert!(view.flow.is_none());
        assert!(view.error.is_some());
        view.run = None;

        let now = Instant::now();
        let mut early = None;
        FlowView::apply(&mut early, FlowEvent::RunStarted { run: run("r"), trigger: "n1".into(), at: 0, budget_usd: None }, now);
        let early = early.unwrap();
        assert!(early.is_builtin());
        assert!(early.running());
    }

    #[test]
    fn a_resumed_chat_draws_its_last_run_without_running_it() {
        let now = Instant::now();
        let mut view = None;
        FlowView::apply(&mut view, loaded(3), now);
        let replay = |node: &str, state: NodeState| FlowEvent::Node { run: run("last"), node: node.into(), state, detail: None };
        assert!(FlowView::apply(&mut view, replay("n1", NodeState::Done), now));
        assert!(FlowView::apply(&mut view, replay("n3", NodeState::Running), now));
        let flow = view.as_ref().unwrap();
        let last = flow.run.as_ref().unwrap();
        assert!(last.replayed);
        assert_eq!(last.nodes.len(), 2);
        assert!(!flow.running(), "a replay isn't a run going on");
        // A new run replaces it.
        FlowView::apply(&mut view, FlowEvent::RunStarted { run: run("next"), trigger: "n1".into(), at: 0, budget_usd: None }, now);
        assert!(view.as_ref().unwrap().running());
    }

    /// A run that was stopped reads stopped after dove opens the chat again.
    #[test]
    fn a_resumed_chat_keeps_how_its_last_run_ended() {
        let now = Instant::now();
        let mut view = None;
        FlowView::apply(&mut view, loaded(3), now);
        let replay = FlowEvent::Node { run: run("last"), node: "lead".into(), state: NodeState::Failed("Aborted.".into()), detail: None };
        FlowView::apply(&mut view, replay, now);
        // What the run changed comes back with how it ended.
        let ended =
            FlowEvent::RunFinished { run: run("last"), outcome: RunOutcome::Stopped, cost_usd: 0.04, duration_ms: 30_000, files: Some(10) };
        assert!(FlowView::apply(&mut view, ended, now));
        let flow = view.as_ref().unwrap();
        let last = flow.run.as_ref().unwrap();
        assert!(last.replayed && !flow.running());
        assert_eq!(last.finished.as_ref().map(|finished| (&finished.outcome, finished.files)), Some((&RunOutcome::Stopped, Some(10))));
        assert_eq!(last.nodes.len(), 1, "the same run, not another");

        // A run saved with no node states still says how it ended.
        let mut bare = None;
        FlowView::apply(&mut bare, loaded(3), now);
        FlowView::apply(
            &mut bare,
            FlowEvent::RunFinished { run: run("bare"), outcome: RunOutcome::Stopped, cost_usd: 0., duration_ms: 0, files: None },
            now,
        );
        let last = bare.as_ref().unwrap().run.as_ref().unwrap();
        assert!(last.replayed);
        assert_eq!(last.finished.as_ref().map(|finished| &finished.outcome), Some(&RunOutcome::Stopped));
    }

    #[test]
    fn numbers_read_as_the_design() {
        assert_eq!(clock(Duration::from_secs(72)), "1m 12s");
        assert_eq!(clock(Duration::from_secs(48)), "48s");
        assert_eq!(clock(Duration::from_secs(3780)), "1h 03m");
        assert_eq!(usd(0.84), "$0.84");
        assert_eq!(usd(10.), "$10");
        assert_eq!(usd(12.5), "$12.50");
        assert_eq!(usd(0.0031), "$0.003");
        assert_eq!(usd(0.), "$0.00");
    }

    #[test]
    fn flow_view_distinguishes_builtin_off_and_custom() {
        let builtin = FlowView::loaded(
            dove_flow::BUILTIN_ID.into(),
            "Flock (default)".into(),
            0,
            ChosenBy::Builtin,
            &dove_flow::to_json(&dove_flow::default_flow(&[], false)),
        );
        assert!(builtin.is_builtin());
        assert!(!builtin.is_off());
        assert!(!builtin.is_custom());

        let off =
            FlowView::loaded(dove_flow::OFF_ID.into(), "No flow".into(), 0, ChosenBy::Chat, &dove_flow::to_json(&dove_flow::off_flow()));
        assert!(!off.is_builtin());
        assert!(off.is_off());
        assert!(!off.is_custom());
        assert!(off.flow.is_some());

        let custom =
            FlowView::loaded("f1".into(), "Review".into(), 1, ChosenBy::Chat, &dove_flow::to_json(&dove_flow::default_flow(&[], false)));
        assert!(!custom.is_builtin());
        assert!(!custom.is_off());
        assert!(custom.is_custom());
    }

    #[test]
    fn finalize_on_exit_settles_live_run_and_records_failure() {
        let now = Instant::now();
        let mut view = None;
        FlowView::apply(&mut view, loaded(1), now);
        FlowView::apply(&mut view, FlowEvent::RunStarted { run: run("r-crash"), trigger: "n1".into(), at: 100, budget_usd: None }, now);
        FlowView::apply(
            &mut view,
            FlowEvent::Node { run: run("r-crash"), node: "n2".into(), state: NodeState::Running, detail: None },
            now,
        );
        FlowView::apply(
            &mut view,
            FlowEvent::Copy { run: run("r-crash"), node: "n2".into(), agent: "Coder".into(), state: NodeState::Running },
            now,
        );
        FlowView::apply(
            &mut view,
            FlowEvent::Wire { run: run("r-crash"), wire: "w1".into(), pulse: Pulse::Result, label: "go".into() },
            now,
        );
        let flow = view.as_mut().unwrap();
        assert!(flow.running());
        assert!(flow.finalize_on_exit(Some("exited with code 1"), now + Duration::from_secs(3)));
        assert!(!flow.running());
        let current = flow.run.as_ref().unwrap();
        assert!(matches!(
            current.finished.as_ref().map(|f| &f.outcome),
            Some(RunOutcome::Failure(why)) if why.as_ref() == "exited with code 1"
        ));
        assert!(matches!(current.nodes["n2"].state, NodeState::Failed(_)));
        assert!(matches!(current.nodes["n2"].copies[0].1, NodeState::Failed(_)));
        assert!(current.pulses.is_empty());
        assert_eq!(flow.failed_runs, vec![run("r-crash")]);
        // Calling again on an already-finished run is a no-op.
        assert!(!flow.finalize_on_exit(None, now + Duration::from_secs(4)));
    }

    #[test]
    fn failed_runs_survive_quick_replacement_and_ignore_replayed_runs() {
        let now = Instant::now();
        let mut view = None;
        FlowView::apply(&mut view, loaded(1), now);
        // Replayed failure must NOT be recorded in failed_runs.
        FlowView::apply(
            &mut view,
            FlowEvent::RunFinished {
                run: run("old-replayed"),
                outcome: RunOutcome::Failure("boom".into()),
                cost_usd: 0.,
                duration_ms: 10,
                files: None,
            },
            now,
        );
        assert!(view.as_ref().unwrap().failed_runs.is_empty());

        // Fast live failure immediately replaced by Run #2 stays in failed_runs.
        FlowView::apply(&mut view, FlowEvent::RunStarted { run: run("fast-1"), trigger: "n1".into(), at: 10, budget_usd: None }, now);
        FlowView::apply(
            &mut view,
            FlowEvent::RunFinished {
                run: run("fast-1"),
                outcome: RunOutcome::Failure("bad cmd".into()),
                cost_usd: 0.,
                duration_ms: 50,
                files: None,
            },
            now,
        );
        FlowView::apply(&mut view, FlowEvent::RunStarted { run: run("fast-2"), trigger: "n1".into(), at: 70, budget_usd: None }, now);
        assert_eq!(view.as_ref().unwrap().failed_runs, vec![run("fast-1")]);
        // Even switching flow rev preserves recorded failures until notices consumes them.
        FlowView::apply(&mut view, loaded(2), now);
        assert_eq!(view.as_ref().unwrap().failed_runs, vec![run("fast-1")]);

        // No-flow ("off") failures are not custom-flow failures and must not be recorded.
        let mut off_view = None;
        FlowView::apply(
            &mut off_view,
            FlowEvent::Loaded {
                flow: dove_flow::OFF_ID.into(),
                name: "No flow".into(),
                rev: 0,
                chosen_by: ChosenBy::Chat,
                file: dove_flow::to_json(&dove_flow::off_flow()).into(),
            },
            now,
        );
        FlowView::apply(&mut off_view, FlowEvent::RunStarted { run: run("off-1"), trigger: "n1".into(), at: 10, budget_usd: None }, now);
        FlowView::apply(
            &mut off_view,
            FlowEvent::RunFinished {
                run: run("off-1"),
                outcome: RunOutcome::Failure("solo fail".into()),
                cost_usd: 0.,
                duration_ms: 50,
                files: None,
            },
            now,
        );
        assert!(off_view.as_ref().unwrap().failed_runs.is_empty());
    }
}
