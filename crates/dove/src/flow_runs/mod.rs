//! Flow runs in the UI: a flow's Runs tab (the list, a run's detail and its
//! replay, frames 152337 / 153489 / sheet 154744), what a flow asks you in
//! the middle of a run (150201 / 150820) and a run that can't go on and
//! waits, its work kept (151255 / 151912).
//!
//! Every run of a user's flow is kept by the runtime (`dove_flow::runs`,
//! `dove_agent::flow::record`); this module reads those files. A run that
//! goes on now is one of an open session's ([`live_runs`]).

pub mod ask;
pub mod graph_layout;
pub mod graph_view;
pub mod live;
pub mod notices;
pub mod paused;
pub mod replay;
pub mod runs_view;
pub mod task;
pub mod trouble;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use dove_agents::Approval;
use dove_flow::{
    FlowId, Node, NodeColor,
    runs::{RunRecord, RunStore},
};
use gpui_kit::*;

#[allow(unused_imports)] // why: the flow editor and Ctrl K reach them here as they land
pub use runs_view::{RunsView, open_live_run, open_run};

use crate::{
    agents::{AgentSession, AgentStore, RunView},
    tasks,
    theme::Tokens,
};

/// The runs' store, under dove's agent directory.
pub fn store() -> Option<RunStore> {
    dove_agents::native::agent_dir().map(|dir| RunStore::open(&dir))
}

/// Drop every flow's runs past [`dove_flow::runs::KEEP_DAYS`], also of
/// flows no longer listed (once, when dove starts; off the UI thread).
pub fn prune(cx: &mut App) {
    let Some(store) = store() else { return };
    let now = chrono::Utc::now().timestamp_millis();
    cx.background_executor().spawn(async move { store.prune(now) }).detach();
}

pub fn agent_dir() -> Option<PathBuf> {
    dove_agents::native::agent_dir()
}

/// The runs going on in this dove (their ids), with the session running each.
pub fn live_runs(cx: &App) -> HashMap<String, Entity<AgentSession>> {
    let mut live = HashMap::new();
    for session in AgentStore::read_global(cx).sessions() {
        if let Some((_, run)) = live_run(session.read(cx)) {
            live.insert(run.id.to_string(), session.clone());
        }
    }
    live
}

/// Whether `session` is still in a state where an in-flight flow run can be
/// considered live (excludes exited, failed, and interrupted sessions).
pub(crate) fn session_can_run(session: &AgentSession) -> bool {
    !matches!(session.status(), dove_agents::Status::Exited | dove_agents::Status::Failed(_) | dove_agents::Status::Interrupted)
}

/// Whether `run` on `session` is currently live.
pub(crate) fn is_run_live(session: &AgentSession, run: &RunView) -> bool {
    run.live() && session_can_run(session)
}

/// The run `session` goes on with now, and the id of its flow.
fn live_run(session: &AgentSession) -> Option<(&Arc<str>, &RunView)> {
    if !session.has_live_flow_run() {
        return None;
    }
    let flow = session.flow()?;
    flow.run.as_ref().filter(|run| is_run_live(session, run)).map(|run| (&flow.id, run))
}

/// A run of flow `id` going on in this dove: the editor's Watch live.
pub fn live_run_of(id: &str, cx: &App) -> Option<String> {
    AgentStore::read_global(cx).sessions().iter().find_map(|session| {
        let (flow, run) = live_run(session.read(cx))?;
        (**flow == *id).then(|| run.id.to_string())
    })
}

/// The id of the flow `session` counts as a running task of, on the Flows
/// page of the project at `root` (none: every project's): it goes on with a
/// run, at work or waiting on you (including post-entry steps after the entry
/// agent finished), in the project or one of its task worktrees. A `/btw`
/// side thread is no task, and a session that failed or closed runs nothing,
/// whatever its run last said.
pub fn running_flow<'a>(session: &'a AgentSession, root: Option<&Path>) -> Option<&'a Arc<str>> {
    let (flow, _) = live_run(session)?;
    let ours = || root.is_none_or(|root| tasks::in_project(root)(session.cwd()));
    (!session.is_unpromoted_side_thread() && ours()).then_some(flow)
}

/// The open session whose chat is `id` (a run's task).
pub fn session_of(id: &str, cx: &App) -> Option<Entity<AgentSession>> {
    AgentStore::global(cx).read(cx).session_of_chat(id, cx)
}

/// "today 14:02", "yesterday 18:12", "Mon 11:20", "12 Nov 09:47".
pub fn when(started_at_ms: i64) -> String {
    use chrono::{Datelike as _, Local, TimeZone as _};
    let Some(at) = Local.timestamp_millis_opt(started_at_ms).single() else { return String::new() };
    let today = Local::now().date_naive();
    let day = at.date_naive();
    let time = at.format("%H:%M");
    match (today - day).num_days() {
        0 => format!("today {time}"),
        1 => format!("yesterday {time}"),
        2..=6 => format!("{} {time}", at.format("%a")),
        _ if day.year() == today.year() => format!("{} {time}", at.format("%-d %b")),
        _ => format!("{} {time}", at.format("%-d %b %Y")),
    }
}

/// A node's colour as the design draws its dot and header.
pub fn hue(color: NodeColor, t: &Tokens) -> Hsla {
    match color {
        NodeColor::Teal => t.teal,
        NodeColor::Indigo => t.indigo,
        NodeColor::Pink => t.pink,
        NodeColor::Orange => t.orange,
        NodeColor::Blue => t.blue,
        NodeColor::Grey => t.text_muted,
        NodeColor::Green => t.green,
        NodeColor::Yellow => t.yellow,
    }
}

/// The colour of node `path` of `flow` (a swarm's inner node by its own).
pub fn node_hue(flow: Option<&dove_flow::Flow>, path: &str, t: &Tokens) -> Hsla {
    find(flow, path).map_or(t.text_muted, |node| hue(color_of(node), t))
}

/// The colour a node wears: its own, else its kind's (agents teal, checks
/// orange, asks and reports yellow, triggers green, tools grey).
pub fn color_of(node: &Node) -> NodeColor {
    use dove_flow::NodeKind;
    node.color.unwrap_or(match &node.kind {
        NodeKind::Agent(_) | NodeKind::TeamLead(_) => NodeColor::Teal,
        NodeKind::Swarm { .. } => NodeColor::Blue,
        NodeKind::Branch { .. } | NodeKind::LoopUntil { .. } => NodeColor::Orange,
        NodeKind::AskMeFirst { .. } | NodeKind::ReportToYou(_) | NodeKind::SwarmOutput { .. } | NodeKind::OpenPullRequest { .. } => {
            NodeColor::Yellow
        }
        kind if kind.is_trigger() || matches!(kind, NodeKind::SwarmInput) => NodeColor::Green,
        _ => NodeColor::Grey,
    })
}

/// Node `path` (`swarm/inner`) of `flow`.
pub fn find<'a>(flow: Option<&'a dove_flow::Flow>, path: &str) -> Option<&'a Node> {
    let flow = flow?;
    let mut graph = &flow.graph;
    let mut parts = path.split('/').peekable();
    while let Some(id) = parts.next() {
        let node = graph.nodes.iter().find(|node| node.id.as_str() == id)?;
        if parts.peek().is_none() {
            return Some(node);
        }
        let dove_flow::NodeKind::Swarm { swarm } = &node.kind else { return None };
        graph = &flow.swarms.get(swarm)?.graph;
    }
    None
}

/// A model selector as the design names it ("Opus 5.5", "DeepSeek V4").
pub fn model_name(selector: &str) -> String {
    if selector.trim().is_empty() {
        return String::new();
    }
    crate::panes::agents_panel::pretty_model(selector)
}

/// Whether an approval is one of this module's: an Ask me question, a
/// pause, or a run's spend limit.
pub fn is_mine(approval: &Approval) -> bool {
    ask::is_ask(&approval.id) || paused::is_pause(&approval.id) || trouble::is_budget(&approval.id)
}

/// Run records read once per change of their file (by id: its file, and
/// its length; a run's file grows while it goes, so a new length reads it
/// again).
#[derive(Default)]
struct Records(HashMap<String, (std::path::PathBuf, u64, Arc<RunRecord>)>);

impl Global for Records {}

/// Run `id`'s record, cached while its file doesn't change.
pub fn record(id: &str, cx: &mut App) -> Option<Arc<RunRecord>> {
    let cached = cx.default_global::<Records>().0.get(id).cloned();
    // Drawn every frame of a live run: a file found before is only looked
    // at, not looked for.
    let (path, len) = match cached.as_ref().and_then(|(path, ..)| Some((path.clone(), std::fs::metadata(path).ok()?.len()))) {
        Some(found) => found,
        None => {
            let dir = agent_dir()?.join("flow-runs");
            let file = format!("{id}.jsonl");
            // The flow's folder isn't known here: look in each (a handful),
            // and at the top, where runs of flows without an id were kept.
            let path = std::iter::once(dir.join(&file))
                .chain(std::fs::read_dir(&dir).ok()?.flatten().map(|entry| entry.path().join(&file)))
                .find(|path| path.is_file())?;
            let len = std::fs::metadata(&path).ok()?.len();
            (path, len)
        }
    };
    if let Some((seen_path, seen, record)) = &cached
        && *seen_path == path
        && *seen == len
    {
        return Some(record.clone());
    }
    let record = Arc::new(RunRecord::parse(&std::fs::read_to_string(&path).ok()?)?);
    cx.default_global::<Records>().0.insert(id.to_owned(), (path, len, record.clone()));
    Some(record)
}

/// The ids of every pending approval of `session` this module draws.
pub fn mine(session: &Entity<AgentSession>, cx: &App) -> Vec<Approval> {
    session.read(cx).approvals().filter(|approval| is_mine(approval)).cloned().collect()
}

/// Every session whose pending approvals include a pause.
pub fn paused_sessions(cx: &App) -> Vec<(Entity<AgentSession>, Approval)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for session in AgentStore::read_global(cx).sessions() {
        if let Some(approval) = session.read(cx).approvals().find(|approval| paused::is_pause(&approval.id))
            && seen.insert(session.entity_id())
        {
            out.push((session.clone(), approval.clone()));
        }
    }
    out
}

/// Open the editor on the flow a run ran (Open flow ↗): flow `id` where it
/// is now, else `ran`, the flow as the run kept it (never saved, or deleted).
pub fn open_flow(id: FlowId, ran: Option<dove_flow::Flow>, window: &mut Window, cx: &mut App) {
    let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_run_flow(id, ran, window, cx));
    });
}

/// Show a task on the Agents board, open in its right column.
pub fn open_task(session: Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    crate::pages::agents::open_task(session, window, cx);
}

#[cfg(test)]
pub(crate) mod tests {
    use std::prelude::rust_2024::test;

    use dove_agents::{ChosenBy, Event, FlowEvent, RunOutcome, SideThread, Status};

    use super::*;
    use crate::agents::tests::{apply, session_in};

    pub(crate) fn loaded(flow: &str) -> Event {
        Event::Flow(FlowEvent::Loaded { flow: flow.into(), name: flow.into(), rev: 1, chosen_by: ChosenBy::Project, file: "".into() })
    }

    pub(crate) fn started(run: &str) -> Event {
        Event::Flow(FlowEvent::RunStarted { run: run.into(), trigger: "n1".into(), at: 0, budget_usd: None })
    }

    pub(crate) fn ended(run: &str) -> Event {
        Event::Flow(FlowEvent::RunFinished { run: run.into(), outcome: RunOutcome::Success, cost_usd: 0., duration_ms: 1, files: None })
    }

    #[test]
    fn a_task_counts_for_its_flow_from_its_runs_start_to_its_end() {
        let root = Path::new("/work/demo");
        for flow in [dove_flow::BUILTIN_ID, "port-a-file"] {
            let mut task = session_in("/work/demo/crates");
            let of = |task: &AgentSession| running_flow(task, Some(root)).map(ToString::to_string);
            apply(&mut task, vec![loaded(flow)]);
            assert_eq!(of(&task), None, "nothing asked of it yet");
            apply(&mut task, vec![Event::Status(Status::Working), started("r1")]);
            assert_eq!(of(&task).as_deref(), Some(flow), "at work");
            apply(&mut task, vec![Event::Status(Status::NeedsYou)]);
            assert_eq!(of(&task).as_deref(), Some(flow), "waiting on you");
            apply(&mut task, vec![ended("r1"), Event::Status(Status::Done)]);
            assert_eq!(of(&task), None, "finished");
        }
    }

    #[test]
    fn a_task_counts_only_in_its_own_project() {
        let root = Path::new("/work/demo");
        let running = |cwd: &str| {
            let mut task = session_in(cwd);
            apply(&mut task, vec![loaded("f"), Event::Status(Status::Working), started("r1")]);
            task
        };
        let elsewhere = running("/work/other");
        assert!(running_flow(&elsewhere, Some(root)).is_none());
        assert!(running_flow(&elsewhere, None).is_some(), "with no project open every task is listed");
        let tree = crate::shell::branches::task_trees(root).join("fix-tests");
        assert!(running_flow(&running(&tree.to_string_lossy()), Some(root)).is_some(), "a task on a branch of its own");
    }

    #[test]
    fn what_failed_was_replayed_or_is_a_side_thread_runs_no_flow() {
        let mut failed = session_in("/work/demo");
        apply(&mut failed, vec![loaded("f"), Event::Status(Status::Working), started("r1")]);
        apply(&mut failed, vec![Event::Exited { code: Some(1), error: None }]);
        assert!(running_flow(&failed, None).is_none(), "its backend is gone");

        let mut resumed = session_in("/work/demo");
        let node = FlowEvent::Node { run: "r1".into(), node: "n2".into(), state: dove_agents::NodeState::Running, detail: None };
        apply(&mut resumed, vec![loaded("f"), Event::Flow(node), Event::Status(Status::Working)]);
        assert!(running_flow(&resumed, None).is_none(), "its last run, drawn again");

        let mut side = session_in("/work/demo");
        let thread = SideThread { root_session_id: Some("root".into()), forked_items: 0, forked_messages: 0, promoted: false };
        apply(&mut side, vec![Event::SideThread(thread), loaded("f"), Event::Status(Status::Working), started("r1")]);
        assert!(running_flow(&side, None).is_none());

        let mut closed = session_in("/work/demo");
        apply(&mut closed, vec![loaded("f"), Event::Status(Status::Working), started("r1")]);
        apply(&mut closed, vec![Event::Exited { code: None, error: None }]);
        assert!(running_flow(&closed, None).is_none(), "a closed session runs no flow");
    }

    #[test]
    fn an_entry_flow_stays_running_while_post_entry_steps_run_after_done() {
        let root = Path::new("/work/demo");
        let mut task = session_in("/work/demo");
        let of = |task: &AgentSession| running_flow(task, Some(root)).map(ToString::to_string);
        apply(&mut task, vec![loaded("post-entry"), Event::Status(Status::Working), started("r1")]);
        assert_eq!(of(&task).as_deref(), Some("post-entry"));
        // Entry agent finished and emitted Done, while post-entry steps still run.
        apply(&mut task, vec![Event::Status(Status::Done)]);
        assert_eq!(of(&task).as_deref(), Some("post-entry"), "post-entry run must stay listed until RunFinished");
        // Once the run finishes, it drops from running flows.
        apply(&mut task, vec![ended("r1")]);
        assert_eq!(of(&task), None);
    }

    #[test]
    fn live_run_clears_when_session_exits_fails_or_is_interrupted() {
        let mut exited = session_in("/work/demo");
        apply(&mut exited, vec![loaded("f"), Event::Status(Status::Working), started("r1")]);
        assert_eq!(live_run(&exited).map(|(_, run)| run.id.as_ref()), Some("r1"));
        apply(&mut exited, vec![Event::Exited { code: Some(1), error: None }]);
        assert!(live_run(&exited).is_none(), "exited session must not stay Running live");
        assert!(exited.flow().unwrap().run.as_ref().unwrap().finished.is_some(), "Event::Exited finalizes flow.run");

        for dead_status in [Status::Exited, Status::Failed("boom".into()), Status::Interrupted] {
            let mut s = session_in("/work/demo");
            apply(&mut s, vec![loaded("f"), started("r2"), Event::Status(dead_status)]);
            assert!(live_run(&s).is_none(), "non-live status must not report a live run");
        }
    }
}
