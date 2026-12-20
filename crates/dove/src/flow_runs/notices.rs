//! "Run #21 failed at Run tests": a run of a user's flow that fails while
//! dove watches it tells through the bell (`crate::notify`, kind Failed),
//! with Replay. Runs that had already ended when dove started say nothing.

use std::collections::HashSet;

use dove_agents::RunOutcome;
use dove_flow::runs::{Ev, Outcome, RunRecord};
use gpui_kit::*;

use crate::{
    agents::AgentStore,
    notify::{self, Kind, Notice},
};

/// How often the runs are looked at.
const POLL: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default)]
struct Watch {
    /// Runs seen going on.
    going: HashSet<String>,
    /// Runs told about.
    told: HashSet<String>,
    _poll: Option<Task<()>>,
}

impl Global for Watch {}

/// Start watching (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Watch>() {
        return;
    }
    cx.set_global(Watch::default());
    let poll = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            cx.update(look);
        }
    });
    cx.global_mut::<Watch>()._poll = Some(poll);
}

fn look(cx: &mut App) {
    let sessions = AgentStore::read_global(cx).sessions();
    if sessions.is_empty() {
        return;
    }
    let mut failed = Vec::new();
    let mut going = Vec::new();
    for session in sessions {
        let Some(flow) = session.read(cx).flow() else { continue };
        let Some(run) = flow.run.as_ref().filter(|run| !run.replayed) else { continue };
        if flow.is_builtin() {
            continue;
        }
        match &run.finished {
            None => going.push(run.id.to_string()),
            Some(finished) if matches!(finished.outcome, RunOutcome::Failure(_)) => failed.push(run.id.to_string()),
            Some(_) => {}
        }
    }
    let watch = cx.global_mut::<Watch>();
    watch.going.extend(going);
    let tell: Vec<String> = failed.into_iter().filter(|id| watch.going.contains(id) && watch.told.insert(id.clone())).collect();
    for id in tell {
        // The record has its number and where it failed.
        let Some(record) = super::record(&id, cx) else { continue };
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
