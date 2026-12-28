//! "Run #21 failed at Run tests": a run of a user's flow that fails while
//! dove watches it tells through the bell (`crate::notify`, kind Failed),
//! with Replay. Runs that had already ended when dove started say nothing.

use std::collections::{HashMap, HashSet};

use dove_agents::RunOutcome;
use dove_flow::runs::{Ev, Outcome, RunRecord};
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentSessionEvent, AgentStore, AgentStoreEvent},
    notify::{self, Kind, Notice},
};

/// How often the runs are looked at in addition to live `FlowChanged` events.
const POLL: std::time::Duration = std::time::Duration::from_secs(2);
/// Number of consecutive scans without a disk record before giving up on a failed run id.
const MAX_RECORD_MISSES: u8 = 3;

/// Tracks failed non-replayed custom-flow run ids so fast (<2s) failures and
/// failures immediately overwritten by a queued run still surface a bell notice
/// once, while historical/pre-existing runs at startup say nothing.
#[derive(Default)]
struct FailureTracker {
    /// Runs already known when dove started, already told, or skipped after
    /// repeated missing-record checks.
    told: HashSet<String>,
    /// Whether the startup baseline scan has completed.
    started: bool,
    /// Consecutive scans where a failed run's disk record was not found yet.
    misses: HashMap<String, u8>,
}

impl FailureTracker {
    /// Given all non-replayed custom-flow failed run ids currently observed on
    /// open sessions, return the newly failed ones to notify (empty on the
    /// initial startup baseline scan).
    fn take_new(&mut self, failed: Vec<String>) -> Vec<String> {
        if !self.started {
            self.started = true;
            self.told.extend(failed);
            return Vec::new();
        }
        failed.into_iter().filter(|id| !self.told.contains(id)).collect()
    }

    fn mark_told(&mut self, id: String) {
        self.misses.remove(&id);
        self.told.insert(id);
    }

    fn note_missing_record(&mut self, id: String) {
        let count = self.misses.entry(id.clone()).or_insert(0);
        *count = count.saturating_add(1);
        if *count >= MAX_RECORD_MISSES {
            self.misses.remove(&id);
            self.told.insert(id);
        }
    }
}

/// Collect non-replayed custom-flow failed run ids from `sessions`, including
/// fast failures already overwritten in `flow.run` by a queued subsequent run.
fn failed_run_ids(sessions: &[&AgentSession]) -> Vec<String> {
    let mut failed = Vec::new();
    for session in sessions {
        let Some(flow) = session.flow() else { continue };
        for id in &flow.failed_runs {
            let id = id.to_string();
            if !failed.contains(&id) {
                failed.push(id);
            }
        }
        if flow.is_custom()
            && let Some(run) = flow.run.as_ref().filter(|run| !run.replayed)
            && let Some(finished) = &run.finished
            && matches!(finished.outcome, RunOutcome::Failure(_))
        {
            let id = run.id.to_string();
            if !failed.contains(&id) {
                failed.push(id);
            }
        }
    }
    failed
}

#[derive(Default)]
struct Watch {
    tracker: FailureTracker,
    /// A deferred look is already scheduled for the end of this update.
    queued: bool,
    /// Per-session subscriptions watching `AgentSessionEvent::FlowChanged`.
    sessions: HashMap<EntityId, Subscription>,
    _store: Option<Subscription>,
    _poll: Option<Task<()>>,
}

impl Global for Watch {}

/// Start watching (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Watch>() {
        return;
    }
    cx.set_global(Watch::default());
    // Establish the startup baseline right away so pre-existing finished runs
    // say nothing, while every failure starting afterward is caught even if it
    // finishes in <2s without ever being observed mid-flight.
    look(cx);
    let store = AgentStore::global(cx);
    let store_sub = cx.subscribe(&store, |_, event: &AgentStoreEvent, cx| {
        if matches!(event, AgentStoreEvent::Changed | AgentStoreEvent::Activity(_)) {
            schedule_look(cx);
        }
    });
    let poll = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            cx.update(look);
        }
    });
    let watch = cx.global_mut::<Watch>();
    watch._store = Some(store_sub);
    watch._poll = Some(poll);
}

fn schedule_look(cx: &mut App) {
    if !cx.has_global::<Watch>() {
        return;
    }
    let watch = cx.global_mut::<Watch>();
    if watch.queued {
        return;
    }
    watch.queued = true;
    cx.defer(|cx| {
        if cx.has_global::<Watch>() {
            cx.global_mut::<Watch>().queued = false;
            look(cx);
        }
    });
}

fn look(cx: &mut App) {
    let sessions = AgentStore::read_global(cx).sessions().to_vec();
    let live_ids: HashSet<EntityId> = sessions.iter().map(Entity::entity_id).collect();
    cx.global_mut::<Watch>().sessions.retain(|id, _| live_ids.contains(id));
    for session in &sessions {
        let id = session.entity_id();
        if !cx.global::<Watch>().sessions.contains_key(&id) {
            let sub = cx.subscribe(session, |_, event: &AgentSessionEvent, cx| {
                if matches!(event, AgentSessionEvent::FlowChanged) {
                    schedule_look(cx);
                }
            });
            cx.global_mut::<Watch>().sessions.insert(id, sub);
        }
    }

    let failed = {
        let refs: Vec<&AgentSession> = sessions.iter().map(|session| session.read(cx)).collect();
        failed_run_ids(&refs)
    };
    let tell = cx.global_mut::<Watch>().tracker.take_new(failed);
    for id in tell {
        // The record has its number and where it failed.
        let Some(record) = super::record(&id, cx) else {
            cx.global_mut::<Watch>().tracker.note_missing_record(id);
            continue;
        };
        cx.global_mut::<Watch>().tracker.mark_told(id.clone());
        let (title, detail) = words(&record);
        let (flow, run) = (record.head.flow.clone(), id.clone());
        let replay = move |window: &mut Window, cx: &mut App| super::runs_view::open_run(flow.clone(), run.clone(), true, window, cx);
        notify::post(
            Notice::new(Kind::Failed, format!("flow-run-failed:{id}"), title)
                .detail(detail)
                .source(format!("flow:{}", record.head.flow), record.head.flow_name.clone())
                .open(replay.clone())
                .action("Replay", replay),
            cx,
        );
    }
}

/// "Run #21 failed at Run tests", "Reverse a function · 2 of 14 failed".
pub fn words(run: &RunRecord) -> (String, String) {
    let names = run.names();
    let at = run.at_node();
    let title = match &at {
        Some(node) => format!("Run #{} failed at {}", run.head.number, run.name(&names, node)),
        None => format!("Run #{} failed", run.head.number),
    };
    let why = at.and_then(|node| run.marks().get(&node).and_then(|(_, detail)| detail.clone())).or_else(|| {
        run.events.iter().rev().find_map(|stamped| match &stamped.ev {
            Ev::End { outcome: Outcome::Failure { why }, .. } => Some(why.clone()),
            _ => None,
        })
    });
    let detail = match why.filter(|why| !why.is_empty()) {
        Some(why) => format!("{} · {why}", run.head.flow_name),
        None => run.head.flow_name.clone(),
    };
    (title, detail)
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_agents::{Event, FlowEvent, RunOutcome};

    use super::*;
    use crate::{
        agents::tests::{apply, session_in},
        flow_runs::tests::{loaded, started},
    };

    fn failed(run: &str, why: &str) -> Event {
        Event::Flow(FlowEvent::RunFinished {
            run: run.into(),
            outcome: RunOutcome::Failure(why.into()),
            cost_usd: 0.,
            duration_ms: 50,
            files: None,
        })
    }

    #[test]
    fn fast_failures_and_overwritten_failures_notify_once_without_notifying_old_runs() {
        let mut tracker = FailureTracker::default();

        // Pre-existing failed run before dove started watching must not notify.
        let mut pre_existing = session_in("/work/demo");
        apply(&mut pre_existing, vec![loaded("custom"), started("r-before"), failed("r-before", "old error")]);
        assert!(tracker.take_new(failed_run_ids(&[&pre_existing])).is_empty(), "startup baseline says nothing");

        // Reopened chat replaying an old failed run (no RunStarted -> replayed = true) must not notify.
        let mut replayed = session_in("/work/demo");
        apply(&mut replayed, vec![loaded("custom"), failed("r-replayed", "from yesterday")]);
        assert!(tracker.take_new(failed_run_ids(&[&pre_existing, &replayed])).is_empty(), "replayed failure says nothing");

        // Built-in Flock flow and No-flow failures must not notify here (handled by task failure notices).
        let mut builtin = session_in("/work/demo");
        apply(&mut builtin, vec![loaded(dove_flow::BUILTIN_ID), started("r-builtin"), failed("r-builtin", "nope")]);
        let mut off = session_in("/work/demo");
        apply(&mut off, vec![loaded(dove_flow::OFF_ID), started("r-off"), failed("r-off", "nope")]);
        assert!(tracker.take_new(failed_run_ids(&[&builtin, &off])).is_empty());

        // Fast (<2s) custom-flow failure that completes before any poll sees it live MUST notify!
        let mut fast = session_in("/work/demo");
        apply(&mut fast, vec![loaded("custom"), started("r-fast"), failed("r-fast", "command failed")]);
        let new_ids = tracker.take_new(failed_run_ids(&[&pre_existing, &replayed, &builtin, &fast]));
        assert_eq!(new_ids, vec!["r-fast".to_owned()]);
        for id in new_ids {
            tracker.mark_told(id);
        }
        // Polling again must NOT duplicate-notify.
        assert!(tracker.take_new(failed_run_ids(&[&pre_existing, &replayed, &builtin, &fast])).is_empty());

        // Fast failure immediately replaced by a queued Run #2 BEFORE polling STILL notifies!
        apply(&mut fast, vec![started("r-fast-2"), failed("r-fast-2", "lint failed"), started("r-queued-3")]);
        let new_ids = tracker.take_new(failed_run_ids(&[&fast]));
        assert_eq!(new_ids, vec!["r-fast-2".to_owned()]);
        for id in new_ids {
            tracker.mark_told(id);
        }
        assert!(tracker.take_new(failed_run_ids(&[&fast])).is_empty());
    }

    #[test]
    fn missing_record_retries_before_giving_up() {
        let mut tracker = FailureTracker::default();
        assert!(tracker.take_new(Vec::new()).is_empty());

        let mut s = session_in("/work/demo");
        apply(&mut s, vec![loaded("custom"), started("r-delayed"), failed("r-delayed", "boom")]);

        // First two misses keep the run eligible for retry on the next poll.
        assert_eq!(tracker.take_new(failed_run_ids(&[&s])), vec!["r-delayed".to_owned()]);
        tracker.note_missing_record("r-delayed".into());
        assert_eq!(tracker.take_new(failed_run_ids(&[&s])), vec!["r-delayed".to_owned()]);
        tracker.note_missing_record("r-delayed".into());
        assert_eq!(tracker.take_new(failed_run_ids(&[&s])), vec!["r-delayed".to_owned()]);
        // Third miss retires the missing record so we don't poll forever.
        tracker.note_missing_record("r-delayed".into());
        assert!(tracker.take_new(failed_run_ids(&[&s])).is_empty());
    }

    #[test]
    fn init_watches_flow_changed_and_catches_sub_2s_failure_without_polling() {
        let cx = gpui_test::TestAppContext::single();
        let session = cx.update(|cx| {
            let session = cx.new(|_| session_in("/work/demo"));
            crate::agents::tests::install_store_with(vec![session.clone()], cx);
            init(cx);
            assert!(cx.global::<Watch>().tracker.started);
            assert!(cx.global::<Watch>().sessions.contains_key(&session.entity_id()));
            session
        });

        // Fast custom-flow failure finishes in a single batch (never polled while live)
        // and is immediately replaced by Run #2 before any timer ticks.
        cx.update(|cx| {
            crate::agents::tests::feed(
                &session,
                vec![loaded("custom"), started("r-instant-fail"), failed("r-instant-fail", "bad step"), started("r-next")],
                cx,
            );
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let watch = cx.global::<Watch>();
            // Without waiting 2s for POLL, `FlowChanged` immediately ran `look`
            // and picked up `r-instant-fail` (landing in `misses` or `told`).
            let observed = watch.tracker.misses.contains_key("r-instant-fail") || watch.tracker.told.contains("r-instant-fail");
            assert!(observed, "FlowChanged subscription must catch instant failure before the 2s poll");
        });
    }
}
