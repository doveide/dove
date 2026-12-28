//! Live view of a running Flock flow in FigCraft: watches an [`AgentSession`]'s
//! flow run as it goes, inside the Flow editor's Runs tab under the same 52px
//! header and 3-column layout as [`super::replay::Replay`].
//!
//! - Left (`268px`): live progress bar, ordered step list (each step's status,
//!   live activity, elapsed time and cost), chronological live event feed, and
//!   live Cost by step breakdown.
//! - Centre: read-only [`FlowCanvas`] with per-card live status strips,
//!   animated moving dots into active nodes, persistent pills on wires that
//!   carried data, faded untaken paths, click-to-inspect wire popovers, and a
//!   floating bottom live timeline (growing Gantt spans) + steer/budget bar.
//! - Right (`336px`): live node inspector (auto-following the active node until
//!   the user clicks one): inline Ask-me / permission / pause / budget cards,
//!   live tool calls & touched files from the agent's transcript, copies/team
//!   drill-in, received inputs, agent-to-agent talks, and handed-off output.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::{Approval, ApprovalKind, BudgetState, Item, MessageKind, NodeState, RunOutcome, Status, Subagent, ToolKind, ToolStatus};
use dove_flow::{
    Flow, Node, NodeId, NodeKind, WireKind,
    model::{CommitMessage, ReportWhen},
    runs::{self, Ev, Mark, Moment, MomentKind, Outcome, RunRecord},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{ask, node_hue, paused, trouble};
use crate::{
    agents::{AgentSession, RunView, usd},
    display_fmt::format_spaced_elapsed,
    flow_editor::{
        canvas::{CanvasEvent, FlowCanvas, RunOverlay},
        doc::{FlowDoc, Selection},
        geometry, models,
        node_card::{hue, model_glyph, node_icon},
        run_view,
    },
    kit::{Btn, dot},
    theme::{Tokens, tokens, with_alpha},
};

/// How often the live clock and timeline tick while the run goes.
const TICK: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub enum LiveRunEvent {
    /// Transition to static Replay once the run has finished (or anytime).
    OpenReplay(Arc<RunRecord>),
}

/// Wire popover opened by clicking a wire on the live canvas.
#[derive(Clone, Debug)]
struct WirePopover {
    wire: String,
    at: Point<Pixels>,
    full: bool,
}

/// Compact summary of one tool call for the live node inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LiveToolRow {
    pub kind: ToolKind,
    pub title: String,
    pub status: ToolStatus,
    pub detail: Option<String>,
    pub file: Option<PathBuf>,
}

/// Pure summary of recent tool calls and touched files from an agent's items.
pub(crate) fn summarize_tools(items: &[Item], max_rows: usize) -> (Vec<LiveToolRow>, Vec<PathBuf>) {
    let mut rows = Vec::new();
    let mut files = Vec::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    for item in items {
        let Item::Tool(call) = item else { continue };
        for path in &call.locations {
            if matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) && seen_files.insert(path.clone()) {
                files.push(path.clone());
            }
        }
        if let Some(diff) = &call.diff
            && seen_files.insert(diff.path.clone())
        {
            files.push(diff.path.clone());
        }
        let detail = if let Some(diff) = &call.diff {
            let (added, removed) = diff_counts(diff.old_text.as_deref(), &diff.new_text);
            Some(format!("+{added} −{removed}"))
        } else {
            call.duration.filter(|d| d.as_secs() > 0).map(|d| runs::took(d.as_millis() as u64, false))
        };
        let file = call.diff.as_ref().map(|d| d.path.clone()).or_else(|| call.locations.first().cloned());
        rows.push(LiveToolRow { kind: call.kind, title: call.title.clone(), status: call.status, detail, file });
    }
    if rows.len() > max_rows {
        rows.drain(0..rows.len() - max_rows);
    }
    (rows, files)
}

fn diff_counts(old: Option<&str>, new: &str) -> (usize, usize) {
    let new_lines = new.lines().count();
    let Some(old) = old else { return (new_lines, 0) };
    let old_lines = old.lines().count();
    let common = old.lines().zip(new.lines()).take_while(|(a, b)| a == b).count();
    (new_lines.saturating_sub(common), old_lines.saturating_sub(common))
}

/// Format compact right-side telemetry for a node card (`"18s · $0.02"`).
pub(crate) fn format_metrics(elapsed_ms: Option<u64>, spend_usd: f64) -> Option<String> {
    let time = elapsed_ms.filter(|&ms| ms >= 500).map(|ms| runs::took(ms, false));
    let money = (spend_usd > 0.).then(|| runs::money(spend_usd));
    match (time, money) {
        (Some(t), Some(m)) => Some(format!("{t} · {m}")),
        (Some(t), None) => Some(t),
        (None, Some(m)) => Some(m),
        (None, None) => None,
    }
}

/// Pick the best node to auto-follow: NeedsYou first, then Running, then
/// Failed, then the latest Done step, else the first step.
pub(crate) fn pick_active_node(steps: &[String], states: &HashMap<String, NodeState>) -> Option<String> {
    for target in [
        |s: &NodeState| matches!(s, NodeState::NeedsYou),
        |s: &NodeState| matches!(s, NodeState::Running),
        |s: &NodeState| matches!(s, NodeState::Waiting),
        |s: &NodeState| matches!(s, NodeState::Failed(_)),
    ] {
        if let Some(node) = steps.iter().find(|id| states.get(id.as_str()).is_some_and(target)) {
            return Some(node.clone());
        }
    }
    if let Some(node) = steps.iter().rev().find(|id| matches!(states.get(id.as_str()), Some(NodeState::Done))) {
        return Some(node.clone());
    }
    steps.first().cloned()
}

/// Compute growing Gantt segments for the live bottom timeline bar.
/// Completed spans use their recorded start/end; still-running nodes extend to `now_ms`.
pub(crate) fn live_segments(record: Option<&RunRecord>, running_nodes: &[String], now_ms: u64) -> Vec<(String, u64, u64)> {
    let mut open: HashMap<String, u64> = HashMap::new();
    let mut out = Vec::new();
    if let Some(record) = record {
        for stamped in &record.events {
            if let Ev::Node { node, mark, .. } = &stamped.ev {
                match mark {
                    Mark::Running => {
                        open.entry(node.clone()).or_insert(stamped.t);
                    }
                    Mark::Done | Mark::Failed | Mark::Paused | Mark::Skipped => {
                        if let Some(from) = open.remove(node) {
                            out.push((node.clone(), from, stamped.t.max(from + 200)));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let end = now_ms.max(1);
    for (node, from) in open {
        out.push((node, from, end.max(from + 200)));
    }
    for node in running_nodes {
        if !out.iter().any(|(n, _, to)| n == node && *to >= end.saturating_sub(250)) {
            out.push((node.clone(), end.saturating_sub(1_000), end));
        }
    }
    out.sort_by_key(|(_, from, _)| *from);
    out
}

/// Breakdown of a flow's steps between required pipeline steps (reachable from
/// triggers without crossing an on-demand `can ask` delegation wire) and
/// on-demand team steps (only reachable behind `can ask`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StepProgress {
    pub main_ids: HashSet<String>,
    pub main_done: usize,
    pub main_total: usize,
    pub team_done: usize,
    pub team_total: usize,
    pub active: usize,
}

impl StepProgress {
    /// Header label for the left `Steps` pane:
    /// - `"2 of 2 done"` when there are no on-demand team steps,
    /// - `"2 of 2 done · 0 of 9 team"` when on-demand team members exist.
    pub fn label(&self) -> String {
        if self.team_total == 0 {
            if self.active > 1 {
                format!("{} active · {} of {}", self.active, self.main_done, self.main_total)
            } else {
                format!("{} of {} done", self.main_done, self.main_total)
            }
        } else if self.active > 1 {
            format!("{} active · {}/{} · {}/{} team", self.active, self.main_done, self.main_total, self.team_done, self.team_total)
        } else {
            format!("{} of {} done · {} of {} team", self.main_done, self.main_total, self.team_done, self.team_total)
        }
    }
}

/// Nodes reachable from `flow`'s triggers along activating wires without
/// crossing an on-demand `can ask` (`HandsWorkTo` from `hands`) delegation
/// wire, plus every top-level `ReportToYou` node (which always runs on settle).
pub(crate) fn main_pipeline_nodes(flow: &Flow) -> HashSet<String> {
    let graph = &flow.graph;
    let mut seen: Vec<&NodeId> = graph
        .nodes
        .iter()
        .filter(|node| node.kind.is_trigger() || matches!(node.kind, NodeKind::ReportToYou(_)))
        .map(|node| &node.id)
        .collect();
    let mut at = 0;
    while at < seen.len() {
        let from = seen[at];
        at += 1;
        for wire in &graph.wires {
            let is_ask = wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() == "hands";
            let activates_to = graph.node(&wire.to.node).is_some_and(|to| dove_flow::validate::activates(&to.kind, wire.to.port.as_str()));
            if &wire.from.node == from
                && wire.retry.is_none()
                && wire.kind != WireKind::CanTalk
                && !is_ask
                && activates_to
                && !seen.contains(&&wire.to.node)
            {
                seen.push(&wire.to.node);
            }
        }
    }
    seen.into_iter().map(|id| id.as_str().to_owned()).collect()
}

/// Whether `node_path` (top-level or inside a swarm) is an on-demand agent
/// only reachable in its own scope graph across a `hands` delegation wire.
fn is_on_demand_agent(flow: &Flow, node_path: &str, node: &Node) -> bool {
    if node.kind.agent().is_none() {
        return false;
    }
    let (prefix, local_id) = match node_path.rfind('/') {
        Some(at) => (&node_path[..at], &node_path[at + 1..]),
        None => ("", node_path),
    };
    let mut graph = &flow.graph;
    if !prefix.is_empty() {
        for step in prefix.split('/') {
            let Some(sw_node) = graph.node(&NodeId::new(step)) else { return false };
            let NodeKind::Swarm { swarm } = &sw_node.kind else { return false };
            let Some(sub) = flow.swarms.get(swarm) else { return false };
            graph = &sub.graph;
        }
    }
    let mut seen: Vec<&NodeId> = graph
        .nodes
        .iter()
        .filter(|n| n.kind.is_trigger() || matches!(n.kind, NodeKind::SwarmInput | NodeKind::ReportToYou(_)))
        .map(|n| &n.id)
        .collect();
    let mut at = 0;
    while at < seen.len() {
        let from = seen[at];
        at += 1;
        for wire in &graph.wires {
            let is_ask = wire.kind == WireKind::HandsWorkTo && wire.from.port.as_str() == "hands";
            let activates_to = graph.node(&wire.to.node).is_some_and(|to| dove_flow::validate::activates(&to.kind, wire.to.port.as_str()));
            if &wire.from.node == from
                && wire.retry.is_none()
                && wire.kind != WireKind::CanTalk
                && !is_ask
                && activates_to
                && !seen.contains(&&wire.to.node)
            {
                seen.push(&wire.to.node);
            }
        }
    }
    !seen.iter().any(|id| id.as_str() == local_id)
}

/// Compute step completion counts separating required pipeline steps from
/// on-demand `can ask` team steps.
pub(crate) fn step_progress(flow: &Flow, steps: &[String], states: &HashMap<String, NodeState>) -> StepProgress {
    let main_ids = main_pipeline_nodes(flow);
    let mut main_done = 0;
    let mut main_total = 0;
    let mut team_done = 0;
    let mut team_total = 0;
    let mut active = 0;

    for id in steps {
        let state = states.get(id.as_str());
        let is_done = matches!(state, Some(NodeState::Done));
        let is_active = matches!(state, Some(NodeState::Running | NodeState::NeedsYou | NodeState::Waiting));
        if is_active {
            active += 1;
        }
        if main_ids.contains(id.as_str()) {
            main_total += 1;
            if is_done {
                main_done += 1;
            }
        } else {
            team_total += 1;
            if is_done {
                team_done += 1;
            }
        }
    }
    StepProgress { main_ids, main_done, main_total, team_done, team_total, active }
}

/// One label/value row inside a non-agent node's live inspector summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DetailRow {
    pub label: String,
    pub value: String,
}

/// Pure, GPUI-free inspector content for skipped nodes and non-agent nodes
/// (`ReportToYou`, `Branch`, tools, joins, loops, approvals), plus fallback
/// wire output for completed nodes without a live transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NodeInspectorDetails {
    pub skip_reason: Option<String>,
    pub summary_heading: Option<String>,
    pub rows: Vec<DetailRow>,
    /// `(destination, ok, preview, detail)` delivery records for `ReportToYou`.
    pub deliveries: Vec<(String, bool, bool, String)>,
    pub output_heading: Option<String>,
    pub output_text: Option<String>,
}

fn find_wire<'a>(flow: &'a Flow, path: &str) -> Option<&'a dove_flow::Wire> {
    let mut parts = path.split('/');
    let id = parts.next_back()?;
    let mut graph = &flow.graph;
    for step in parts {
        let node = graph.node(&NodeId::new(step))?;
        let NodeKind::Swarm { swarm } = &node.kind else { return None };
        graph = &flow.swarms.get(swarm)?.graph;
    }
    graph.wire(&dove_flow::WireId::new(id))
}

fn latest_outgoing_wire_text_on(flow: &Flow, record: &RunRecord, node_path: &str, allow_port: impl Fn(&str) -> bool) -> Option<String> {
    record.events.iter().rev().find_map(|stamped| match &stamped.ev {
        Ev::Wire { wire, text, .. } if !text.trim().is_empty() && runs::wire_from(flow, wire).as_deref() == Some(node_path) => {
            let port_ok = find_wire(flow, wire).is_none_or(|w| allow_port(w.from.port.as_str()));
            port_ok.then(|| text.trim().to_owned())
        }
        _ => None,
    })
}

fn latest_outgoing_wire_text(flow: &Flow, record: &RunRecord, node_path: &str) -> Option<String> {
    latest_outgoing_wire_text_on(flow, record, node_path, |_| true)
}

fn latest_incoming_wire_text(flow: &Flow, record: &RunRecord, node_path: &str) -> Option<String> {
    record.events.iter().rev().find_map(|stamped| match &stamped.ev {
        Ev::Wire { wire, text, .. } if !text.trim().is_empty() && runs::wire_to(flow, wire).as_deref() == Some(node_path) => {
            Some(text.trim().to_owned())
        }
        _ => None,
    })
}

fn mark_matches_state(mark: Mark, state: &NodeState) -> bool {
    matches!(
        (mark, state),
        (Mark::Running, NodeState::Running)
            | (Mark::Waiting, NodeState::Waiting)
            | (Mark::NeedsYou, NodeState::NeedsYou)
            | (Mark::Done, NodeState::Done)
            | (Mark::Failed, NodeState::Failed(_))
            | (Mark::Skipped, NodeState::Skipped)
    )
}

fn resolved_node_detail(state: &NodeState, live_detail: Option<&str>, rec_mark: Option<&(Mark, Option<String>)>) -> Option<String> {
    let rec_detail = rec_mark
        .filter(|(m, _)| mark_matches_state(*m, state))
        .and_then(|(_, d)| d.as_deref())
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned);
    let live_clean = live_detail.map(str::trim).filter(|d| !d.is_empty());
    // Prefer `rec_detail` when it matches the live state and carries a richer explanation
    // (e.g. Judge Branch `"no: missing test"` over brief live `"no"`).
    match (live_clean, rec_detail) {
        (Some(live), Some(rec)) if rec.len() > live.len() && rec.starts_with(live) => Some(rec),
        (Some(live), _) => Some(live.to_owned()),
        (None, rec) => rec,
    }
}

/// Inputs for [`inspect_node_details`] gathered from the live run state and record.
pub(crate) struct InspectContext<'a> {
    pub state: &'a NodeState,
    pub live_detail: Option<&'a str>,
    pub record: Option<&'a RunRecord>,
    pub deliveries: &'a [(String, bool, bool, String)],
    pub lead_reply: Option<&'a str>,
    pub run_outcome: Option<&'a RunOutcome>,
}

/// Build structured inspector details for any flow node from the live run state
/// and persisted [`RunRecord`] so non-agent and skipped nodes always explain
/// what happened instead of showing a blank panel.
pub(crate) fn inspect_node_details(flow: &Flow, node_path: &str, node: &Node, cx: &InspectContext<'_>) -> NodeInspectorDetails {
    let InspectContext { state, live_detail, record, deliveries, lead_reply, run_outcome } = *cx;
    let mut out = NodeInspectorDetails::default();
    let rec_mark = record.and_then(|r| r.marks().get(node_path).cloned());
    let detail = resolved_node_detail(state, live_detail, rec_mark.as_ref());

    let is_skipped = matches!(state, NodeState::Skipped);
    if is_skipped {
        let on_demand = is_on_demand_agent(flow, node_path, node);
        out.skip_reason = Some(detail.clone().unwrap_or_else(|| {
            if on_demand {
                "This on-demand team member was not called during this run.".to_owned()
            } else {
                "This step was skipped during this run.".to_owned()
            }
        }));
    }
    let duplicate_failure = matches!(state, NodeState::Failed(why) if detail.as_deref() == Some(why.as_ref()));
    let active_detail = (!is_skipped && !duplicate_failure).then_some(detail.as_deref()).flatten();
    let finished_record = matches!(state, NodeState::Done | NodeState::Failed(_)).then_some(record).flatten();

    let push = |rows: &mut Vec<DetailRow>, label: &str, value: String| {
        if !value.trim().is_empty() {
            rows.push(DetailRow { label: label.to_owned(), value });
        }
    };

    match &node.kind {
        NodeKind::ReportToYou(report) => {
            out.summary_heading = Some(if matches!(state, NodeState::Done) { "Report delivered" } else { "Report" }.to_owned());
            let mut places = Vec::new();
            if report.chat {
                places.push("In the task's chat".to_owned());
            }
            for dest in report.destinations.iter().filter(|d| d.enabled) {
                places.push(geometry::title_case(&dest.server));
            }
            if places.is_empty() {
                places.push("No destination enabled".to_owned());
            }
            push(&mut out.rows, "Where", places.join(" · "));
            let when = match report.when {
                ReportWhen::Always => "Always",
                ReportWhen::OnSuccess => "Only on success",
                ReportWhen::OnFailure => "Only on failure",
            };
            push(&mut out.rows, "When", when.to_owned());
            let outcome_label = record
                .and_then(|rec| {
                    rec.events.iter().rev().find_map(|s| match &s.ev {
                        Ev::End { outcome, .. } => Some(match outcome {
                            Outcome::Success => "Finished".to_owned(),
                            Outcome::Failure { why } if !why.trim().is_empty() => format!("Failed · {why}"),
                            Outcome::Failure { .. } => "Failed".to_owned(),
                            Outcome::Stopped => "Stopped".to_owned(),
                        }),
                        _ => None,
                    })
                })
                .or_else(|| {
                    run_outcome.map(|outcome| match outcome {
                        RunOutcome::Success => "Finished".to_owned(),
                        RunOutcome::Failure(why) if !why.trim().is_empty() => format!("Failed · {why}"),
                        RunOutcome::Failure(_) => "Failed".to_owned(),
                        RunOutcome::Stopped => "Stopped".to_owned(),
                    })
                });
            if let Some(label) = outcome_label {
                push(&mut out.rows, "Run outcome", label);
            }
            if let Some(d) = active_detail {
                push(&mut out.rows, "Status", d.to_owned());
            }
            if matches!(state, NodeState::Done | NodeState::Running) {
                if report.destinations.iter().any(|d| d.enabled) {
                    out.deliveries = deliveries.to_vec();
                }
                let text = record.and_then(|r| latest_incoming_wire_text(flow, r, node_path)).or_else(|| {
                    matches!(state, NodeState::Done)
                        .then_some(lead_reply)
                        .flatten()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                });
                if let Some(text) = text {
                    out.output_heading = Some("Reported summary".to_owned());
                    out.output_text = Some(text);
                }
            }
        }
        NodeKind::Branch { condition } => {
            out.summary_heading = Some("Condition check".to_owned());
            push(&mut out.rows, "Condition", geometry::condition_text(condition));
            if let Some(d) = active_detail {
                push(&mut out.rows, "Outcome", d.to_owned());
            } else if let Some(rec) = finished_record
                && let Some(branch) = rec.events.iter().rev().find_map(|s| match &s.ev {
                    Ev::Wire { wire, .. } if runs::wire_from(flow, wire).as_deref() == Some(node_path) => {
                        find_wire(flow, wire).and_then(|w| {
                            let port = w.from.port.as_str();
                            matches!(port, "yes" | "no").then(|| port.to_owned())
                        })
                    }
                    _ => None,
                })
            {
                push(&mut out.rows, "Outcome", branch);
            }
        }
        NodeKind::RunTests { command, filter, .. } => {
            out.summary_heading = Some("Test run".to_owned());
            let cmd = command.as_deref().map(str::trim).filter(|c| !c.is_empty()).unwrap_or("Auto-detected test runner");
            push(&mut out.rows, "Command", cmd.to_owned());
            if let Some(f) = filter.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
                push(&mut out.rows, "Filter", f.to_owned());
            }
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| latest_outgoing_wire_text_on(flow, r, node_path, |p| p != "passed")) {
                out.output_heading = Some("Test output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::RunCommand { command, timeout_secs, .. } => {
            out.summary_heading = Some("Command".to_owned());
            let cmd = if command.trim().is_empty() { "(no command set)" } else { command.trim() };
            push(&mut out.rows, "Command", cmd.to_owned());
            if let Some(secs) = timeout_secs {
                push(&mut out.rows, "Timeout", format!("{secs}s"));
            }
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| latest_outgoing_wire_text(flow, r, node_path)) {
                out.output_heading = Some("Command output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::Build { check_only, .. } => {
            out.summary_heading = Some("Build".to_owned());
            push(&mut out.rows, "Mode", if *check_only { "Check only" } else { "Full build" }.to_owned());
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| latest_outgoing_wire_text_on(flow, r, node_path, |p| p != "passed")) {
                out.output_heading = Some("Build output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::Commit { message, push: do_push } => {
            out.summary_heading = Some("Git commit".to_owned());
            let msg = match message {
                CommitMessage::Written => "Written from changes".to_owned(),
                CommitMessage::Template { text } => text.clone(),
            };
            push(&mut out.rows, "Message", msg);
            push(&mut out.rows, "Push", if *do_push { "Yes" } else { "No" }.to_owned());
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| latest_outgoing_wire_text(flow, r, node_path)) {
                out.output_heading = Some("Commit output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::OpenPullRequest { title, draft } => {
            out.summary_heading = Some("Pull request".to_owned());
            let title_text = if title.trim().is_empty() { "Title from changes" } else { title.trim() };
            push(&mut out.rows, "Title", title_text.to_owned());
            push(&mut out.rows, "Draft", if *draft { "Yes" } else { "No" }.to_owned());
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| {
                latest_outgoing_wire_text_on(flow, r, node_path, |p| p == "url").or_else(|| latest_outgoing_wire_text(flow, r, node_path))
            }) {
                out.output_heading = Some("Pull request output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::McpTool { server, tool, .. } => {
            out.summary_heading = Some("MCP tool".to_owned());
            if !server.trim().is_empty() {
                push(&mut out.rows, "Server", geometry::title_case(server));
            }
            if !tool.trim().is_empty() {
                push(&mut out.rows, "Tool", tool.clone());
            }
            if let Some(d) = active_detail {
                push(&mut out.rows, "Result", d.to_owned());
            }
            if let Some(text) = finished_record.and_then(|r| latest_outgoing_wire_text(flow, r, node_path)) {
                out.output_heading = Some("Tool output".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::AskMeFirst { question, .. } => {
            out.summary_heading = Some("Approval gate".to_owned());
            let q = if question.trim().is_empty() { "Ask before going on" } else { question.trim() };
            push(&mut out.rows, "Question", q.to_owned());
            // When currently waiting on the user (`NeedsYou`) or a newer `AskedYou` occurred after
            // an earlier round's `Answered` (e.g. after "Change…"), don't show the stale answer.
            let latest_answer = (!matches!(state, NodeState::NeedsYou)).then_some(record).flatten().and_then(|rec| {
                for s in rec.events.iter().rev() {
                    match &s.ev {
                        Ev::AskedYou { node, .. } if node == node_path => return None,
                        Ev::Answered { node, answer, note } if node == node_path => return Some((answer.clone(), note.clone())),
                        _ => {}
                    }
                }
                None
            });
            if let Some((answer, note)) = latest_answer {
                push(&mut out.rows, "Your answer", answer);
                if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
                    push(&mut out.rows, "Note", note);
                }
            } else if matches!(state, NodeState::NeedsYou) {
                push(&mut out.rows, "Status", active_detail.unwrap_or("Waiting for your answer").to_owned());
            } else if let Some(d) = active_detail {
                push(&mut out.rows, "Status", d.to_owned());
            }
        }
        NodeKind::WaitForAll { inputs } => {
            out.summary_heading = Some("Join".to_owned());
            push(&mut out.rows, "Waiting for", format!("{inputs} branches"));
            if let Some(d) = active_detail {
                push(&mut out.rows, "Progress", d.to_owned());
            }
        }
        NodeKind::Parallel { lanes } => {
            out.summary_heading = Some("Parallel fan-out".to_owned());
            push(&mut out.rows, "Lanes", format!("{lanes} at once"));
            if let Some(d) = active_detail {
                push(&mut out.rows, "Status", d.to_owned());
            }
        }
        NodeKind::LoopUntil { condition, max_rounds } => {
            out.summary_heading = Some("Loop".to_owned());
            push(&mut out.rows, "Until", geometry::condition_text(condition));
            push(&mut out.rows, "Max rounds", max_rounds.to_string());
            if let Some(d) = active_detail {
                push(&mut out.rows, "Progress", d.to_owned());
            }
        }
        NodeKind::Agent(_) | NodeKind::TeamLead(_) | NodeKind::Swarm { .. } => {
            if let Some(d) = active_detail {
                out.summary_heading = Some("Status".to_owned());
                push(&mut out.rows, "Status", d.to_owned());
            }
            if matches!(state, NodeState::Done)
                && let Some(text) = record.and_then(|r| latest_outgoing_wire_text(flow, r, node_path))
            {
                out.output_heading = Some("Handed off".to_owned());
                out.output_text = Some(text);
            }
        }
        NodeKind::SwarmInput => {
            out.summary_heading = Some("Team input".to_owned());
            push(&mut out.rows, "Status", active_detail.unwrap_or("Hands work into the team").to_owned());
        }
        NodeKind::SwarmOutput { outputs } => {
            out.summary_heading = Some("Team output".to_owned());
            if !outputs.is_empty() {
                push(&mut out.rows, "Outputs", outputs.join(", "));
            }
            if let Some(d) = active_detail {
                push(&mut out.rows, "Status", d.to_owned());
            }
            if matches!(state, NodeState::Done)
                && let Some(text) = record.and_then(|r| latest_incoming_wire_text(flow, r, node_path))
            {
                out.output_heading = Some("Collected output".to_owned());
                out.output_text = Some(text);
            }
        }
        k if k.is_trigger() => {
            out.summary_heading = Some("Trigger".to_owned());
            push(&mut out.rows, "Kind", geometry::node_title(&flow.swarms, node));
            if let Some(d) = active_detail {
                push(&mut out.rows, "Status", d.to_owned());
            }
            if let Some(asked) = record.map(|r| r.head.asked.trim()).filter(|s| !s.is_empty()) {
                out.output_heading = Some("Request".to_owned());
                out.output_text = Some(asked.to_owned());
            }
        }
        _ => {
            if let Some(d) = active_detail {
                out.summary_heading = Some("Status".to_owned());
                push(&mut out.rows, "Detail", d.to_owned());
            }
        }
    }

    out
}

/// Human-friendly one-line live activity for a node on the canvas & left panel.
#[allow(clippy::too_many_arguments)] // why: pure helper grouping live run node inputs without coupling to GPUI view state
fn node_live_activity(
    node: &Node,
    path: &str,
    state: &NodeState,
    detail: Option<&str>,
    copies: &[(Arc<str>, NodeState)],
    subagents: &[&Subagent],
    session_live_activity: Option<&str>,
    needs_you_title: Option<&str>,
) -> Option<String> {
    if matches!(state, NodeState::NeedsYou) {
        return Some(needs_you_title.map(|t| format!("Needs you · {t}")).unwrap_or_else(|| "Needs you".to_owned()));
    }
    if let NodeState::Failed(why) = state {
        return Some(if why.is_empty() { "Failed".to_owned() } else { why.to_string() });
    }
    if matches!(state, NodeState::Running) {
        // Prefer the active subagent copy's real-time activity.
        let active_subs: Vec<&Subagent> = subagents
            .iter()
            .copied()
            .filter(|s| s.node.as_deref() == Some(path) && matches!(s.status, Status::Working | Status::NeedsYou))
            .collect();
        if active_subs.len() > 1 {
            if let Some(act) = active_subs.iter().find_map(|s| s.activity.as_deref()).filter(|a| !a.is_empty() && *a != "yield") {
                return Some(format!("{} copies · {act}", active_subs.len()));
            }
            return Some(format!("{} copies working", active_subs.len()));
        }
        if let Some(sub) =
            active_subs.first().copied().or_else(|| subagents.iter().rev().copied().find(|s| s.node.as_deref() == Some(path)))
        {
            if let Some(act) = sub.activity.as_deref().filter(|a| !a.is_empty() && *a != "yield") {
                return Some(act.to_owned());
            }
            if sub.activity.as_deref() == Some("yield") {
                return Some("Handing off result…".to_owned());
            }
        }
        if matches!(node.kind, NodeKind::TeamLead(_))
            && let Some(act) = session_live_activity
        {
            return Some(act.to_owned());
        }
        if let Some(detail) = detail.filter(|d| !d.is_empty()) {
            return Some(detail.to_owned());
        }
        return Some(match &node.kind {
            NodeKind::RunTests { .. } => "Running tests…".to_owned(),
            NodeKind::RunCommand { .. } => "Running command…".to_owned(),
            NodeKind::Build { .. } => "Building…".to_owned(),
            NodeKind::Branch { .. } => "Checking condition…".to_owned(),
            NodeKind::Swarm { .. } => "Team working…".to_owned(),
            _ => "Thinking…".to_owned(),
        });
    }
    if matches!(state, NodeState::Done) {
        if copies.len() > 1 {
            return Some(format!("{} copies done", copies.len()));
        }
        if let Some(detail) = detail.filter(|d| !d.is_empty()) {
            return Some(detail.to_owned());
        }
        return Some("Done".to_owned());
    }
    detail.filter(|d| !d.is_empty()).map(str::to_owned)
}

/// The session's [`RunView`] only when its id matches `run_id`.
pub(crate) fn matching_run<'a>(session: &'a AgentSession, run_id: &str) -> Option<&'a RunView> {
    session.flow().and_then(|f| f.run.as_ref()).filter(|run| run.id.as_ref() == run_id)
}

/// The session's [`RunView`] only when its id matches `run_id` AND the run is
/// still live on a live (non-exited/non-failed/non-interrupted) session.
pub(crate) fn matching_live_run<'a>(session: &'a AgentSession, run_id: &str) -> Option<&'a RunView> {
    matching_run(session, run_id).filter(|run| super::is_run_live(session, run))
}

/// Which subagent name (if any) [`LiveRun`] should watch for `selected_node`,
/// strictly scoped to `run_id` and its `RunView`.
pub(crate) fn watched_worker_for(session: &AgentSession, run_id: &str, selected_node: Option<&str>) -> Option<Arc<str>> {
    let path = selected_node?;
    let run = matching_run(session, run_id)?;
    let subs = super::graph_layout::subagents_for_run_node(session.subagents(), Some(run), path);
    subs.iter()
        .rev()
        .find(|s| matches!(s.status, Status::Working | Status::NeedsYou))
        .or_else(|| subs.last())
        .map(|s| Arc::<str>::from(s.name.as_str()))
}

fn record_outcome(record: &RunRecord) -> Option<RunOutcome> {
    record.events.iter().rev().find_map(|stamped| match &stamped.ev {
        Ev::End { outcome: Outcome::Success, .. } => Some(RunOutcome::Success),
        Ev::End { outcome: Outcome::Failure { why }, .. } => Some(RunOutcome::Failure(why.as_str().into())),
        Ev::End { outcome: Outcome::Stopped, .. } => Some(RunOutcome::Stopped),
        _ => None,
    })
}

fn record_node_state(mark: Mark, detail: Option<&str>, finished_outcome: Option<&RunOutcome>) -> NodeState {
    match mark {
        Mark::Queued => NodeState::Queued,
        Mark::Running => match finished_outcome {
            Some(RunOutcome::Failure(why)) => NodeState::Failed(why.clone()),
            _ => NodeState::Idle,
        },
        Mark::Waiting => NodeState::Waiting,
        Mark::NeedsYou | Mark::Paused => NodeState::NeedsYou,
        Mark::Done => NodeState::Done,
        Mark::Failed => NodeState::Failed(detail.unwrap_or("failed").into()),
        Mark::Skipped => NodeState::Skipped,
    }
}

/// Pure snapshot of a [`LiveRun`]'s header state (status, elapsed, cost, limit,
/// outcome), strictly scoped to `run_id` so subsequent runs on the same session
/// never bleed into an earlier run's header.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeaderSnapshot {
    pub live: bool,
    pub needs_you: bool,
    pub paused: bool,
    pub elapsed: Duration,
    pub cost_usd: f64,
    pub limit_usd: Option<f64>,
    pub outcome: Option<RunOutcome>,
}

pub(crate) fn header_snapshot(
    session: &AgentSession,
    run_id: &str,
    last_finished: Option<&(RunOutcome, Duration, f64)>,
    record: Option<&RunRecord>,
    now: Instant,
) -> HeaderSnapshot {
    let run = matching_run(session, run_id);
    let live = matching_live_run(session, run_id).is_some();
    if live && let Some(run) = run {
        return HeaderSnapshot {
            live: true,
            needs_you: session.needs_you(),
            paused: run.budget == BudgetState::Paused,
            elapsed: run.elapsed(now),
            cost_usd: run.spent_usd,
            limit_usd: run.limit_usd,
            outcome: None,
        };
    }
    let finished = run.and_then(|r| r.finished.as_ref());
    let outcome =
        finished.map(|f| f.outcome.clone()).or_else(|| last_finished.map(|(o, ..)| o.clone())).or_else(|| record.and_then(record_outcome));
    let elapsed = run
        .map(|r| r.elapsed(now))
        .or_else(|| last_finished.map(|(_, d, _)| *d))
        .or_else(|| record.map(|rec| Duration::from_millis(rec.took_ms())))
        .unwrap_or(Duration::ZERO);
    let cost_usd = run
        .map(|r| r.spent_usd)
        .filter(|c| *c > 0.)
        .or_else(|| last_finished.map(|(_, _, c)| *c).filter(|c| *c > 0.))
        .or_else(|| record.map(RunRecord::cost))
        .unwrap_or(0.);
    let limit_usd = run.and_then(|r| r.limit_usd);
    HeaderSnapshot { live: false, needs_you: false, paused: false, elapsed, cost_usd, limit_usd, outcome }
}

/// Build the finished [`RunOverlay`] purely from a persisted [`RunRecord`] once
/// the session has moved on to a different run or flow.
fn build_record_overlay(record: &RunRecord, flow: &Flow) -> RunOverlay {
    let mut overlay = super::replay::overlay_at(record, Some(flow), u64::MAX);
    let outcome = record_outcome(record);
    let step_stats: HashMap<String, (u64, f64)> =
        record.steps().into_iter().map(|s| (s.node, (s.to.saturating_sub(s.from), s.cost))).collect();
    for (path, node_run) in overlay.nodes.iter_mut() {
        if matches!(node_run.state, NodeState::Running) {
            node_run.state = match &outcome {
                Some(RunOutcome::Failure(why)) => NodeState::Failed(why.clone()),
                _ => NodeState::Idle,
            };
        }
        let Some(node) = super::find(Some(flow), path) else { continue };
        if node.kind.is_trigger() {
            continue;
        }
        let (rec_ms, rec_cost) = step_stats.get(path.as_ref()).copied().unwrap_or((0, 0.));
        let spend = node_run.spend.unwrap_or(rec_cost);
        node_run.activity = node_live_activity(node, path, &node_run.state, node_run.detail.as_deref(), &node_run.copies, &[], None, None);
        node_run.metrics = format_metrics((rec_ms >= 500).then_some(rec_ms), spend);
    }
    let mut seen_wires: HashMap<String, String> = HashMap::new();
    for stamped in &record.events {
        if let Ev::Wire { wire, label, .. } = &stamped.ev
            && !label.is_empty()
        {
            seen_wires.insert(wire.clone(), label.clone());
        }
    }
    overlay.lit = seen_wires.into_iter().map(|(w, l)| (Arc::from(w), l)).collect();
    if let Some((wire, reason)) = record.frame(u64::MAX).back {
        overlay.back = Some((Arc::from(wire.as_str()), reason));
    }
    overlay
}

/// Build the rich live [`RunOverlay`] combining in-memory [`RunView`] state,
/// persisted [`RunRecord`] wire payloads/timings, and live [`Subagent`] activity.
#[allow(clippy::too_many_arguments)] // why: pure overlay builder taking explicit immutable inputs for testing
fn build_live_overlay(
    run: &RunView,
    flow: &Flow,
    record: Option<&RunRecord>,
    subagents: &[Subagent],
    node_times: &HashMap<String, (Instant, Option<Instant>)>,
    session_live_activity: Option<&str>,
    needs_you_title: Option<&str>,
    now: Instant,
) -> RunOverlay {
    let mut overlay = run_view::overlay(run, Some(&flow.graph), now);
    let scoped_subagents = super::graph_layout::subagents_for_run(subagents, Some(run));

    // Enrich each node with live activity, elapsed duration, and spend metrics.
    let step_stats: HashMap<String, (u64, f64)> =
        record.map(|rec| rec.steps().into_iter().map(|s| (s.node, (s.to.saturating_sub(s.from), s.cost))).collect()).unwrap_or_default();

    // Paused node from record, if any.
    let paused_map: HashMap<String, String> = record
        .map(|rec| {
            rec.marks()
                .into_iter()
                .filter_map(|(node, (mark, detail))| {
                    (mark == Mark::Paused || (mark == Mark::NeedsYou && detail.as_deref().is_some_and(|d| d.starts_with("Paused"))))
                        .then(|| (node, detail.unwrap_or_else(|| "Paused".to_owned())))
                })
                .collect()
        })
        .unwrap_or_default();

    for (path, node_run) in overlay.nodes.iter_mut() {
        let Some(node) = super::find(Some(flow), path) else { continue };
        if node.kind.is_trigger() {
            continue;
        }
        if let Some(why) = paused_map.get(path.as_ref()) {
            node_run.fix = Some(why.clone());
        }
        let is_active = matches!(node_run.state, NodeState::Running | NodeState::Waiting | NodeState::NeedsYou);
        let live_ms = node_times
            .get(path.as_ref())
            .map(|(start, end)| end.unwrap_or(now).saturating_duration_since(*start).as_millis() as u64)
            .filter(|ms| *ms >= 500);
        let rec_ms = step_stats.get(path.as_ref()).map(|(ms, _)| *ms).filter(|ms| *ms >= 500);
        let elapsed_ms = if is_active { live_ms.or(rec_ms) } else { rec_ms.or(live_ms) };
        let spend = node_run.spend.unwrap_or_else(|| step_stats.get(path.as_ref()).map_or(0., |(_, c)| *c));
        node_run.activity = node_live_activity(
            node,
            path,
            &node_run.state,
            node_run.detail.as_deref(),
            &node_run.copies,
            &scoped_subagents,
            session_live_activity,
            needs_you_title,
        );
        node_run.metrics = format_metrics(elapsed_ms, spend);
    }

    // Keep traversed wires persistently lit with their compact payload pill!
    if let Some(rec) = record {
        let mut seen_wires: HashMap<String, String> = HashMap::new();
        for stamped in &rec.events {
            if let Ev::Wire { wire, label, .. } = &stamped.ev
                && !label.is_empty()
            {
                seen_wires.insert(wire.clone(), label.clone());
            }
        }
        overlay.lit = seen_wires.into_iter().map(|(w, l)| (Arc::from(w), l)).collect();

        // Highlight the latest loop-back wire if one fired.
        if let Some((wire, reason)) = rec.frame(u64::MAX).back {
            overlay.back = Some((Arc::from(wire.as_str()), reason));
        }
    }

    overlay
}

fn live_session_activity(session: &AgentSession) -> Option<String> {
    session.items().iter().rev().find_map(|item| match item {
        Item::Tool(call) if matches!(call.status, ToolStatus::Running | ToolStatus::Pending) => Some(call.title.clone()),
        _ => None,
    })
}

fn report_output(report: &str) -> &str {
    match report.split_once("<output>\n").and_then(|(_, rest)| rest.rsplit_once("\n</output>")) {
        Some((output, _)) => output.trim(),
        None => report.trim(),
    }
}

pub struct LiveRun {
    me: WeakEntity<Self>,
    session: Entity<AgentSession>,
    run_id: String,
    flow: Arc<Flow>,
    doc: Entity<FlowDoc>,
    canvas: Entity<FlowCanvas>,
    selected_node: Option<String>,
    pinned_selection: bool,
    follow_camera: bool,
    last_focused: Option<String>,
    popover: Option<WirePopover>,
    node_times: HashMap<String, (Instant, Option<Instant>)>,
    watched_worker: Option<(Arc<str>, Entity<AgentSession>, Subscription)>,
    steer: Entity<InputState>,
    run_number: Option<u32>,
    asked: Option<String>,
    /// Last disk record observed for `self.run_id`, kept so `&App` header
    /// methods still render Run #1's outcome/cost/duration after Run #2 starts.
    last_record: Option<Arc<RunRecord>>,
    /// Cached finished summary captured when `self.run_id` finished while active.
    last_finished: Option<(RunOutcome, Duration, f64)>,
    /// Event count of `last_record` last pushed onto the canvas after detaching
    /// from a session that moved on to a different run or flow.
    detached_record_events: Option<usize>,
    fed: Option<u64>,
    /// Optional Auto-Organized Live Agent Graph view toggled inside LiveRun.
    organized: Option<(Entity<super::graph_view::AgentGraphView>, Subscription)>,
    _ticker: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LiveRunEvent> for LiveRun {}

impl LiveRun {
    pub fn new(
        session: Entity<AgentSession>,
        run_id: String,
        fallback_flow: Option<Flow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let flow = session
            .read(cx)
            .flow()
            .filter(|fv| fv.run.as_ref().is_some_and(|r| r.id.as_ref() == run_id.as_str()))
            .and_then(|fv| fv.flow.clone())
            .or_else(|| super::record(&run_id, cx).and_then(|r| r.flow()).map(Arc::new))
            .or_else(|| fallback_flow.map(Arc::new))
            .or_else(|| session.read(cx).flow().and_then(|fv| fv.flow.clone()))
            .unwrap_or_else(|| Arc::new(dove_flow::default_flow(&[], false)));

        let doc = cx.new(|_| FlowDoc::new((*flow).clone(), None));
        let canvas = cx.new(|cx| {
            let mut canvas = FlowCanvas::run_view(doc.clone(), cx);
            canvas.set_replaying(true, cx);
            canvas
        });
        let steer = cx.new(|cx| InputState::new(window, cx).placeholder("Steer the running flow…"));

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe(&session, |this: &mut Self, _, cx| this.sync(cx)));
        subscriptions.push(cx.subscribe(&canvas, |this: &mut Self, _, event: &CanvasEvent, cx| match event {
            CanvasEvent::RunNode { node, .. } => {
                this.select_node(node.to_string(), true, false, cx);
            }
            CanvasEvent::RunWire { wire, screen } => {
                this.popover = Some(WirePopover { wire: wire.to_string(), at: *screen, full: false });
                cx.notify();
            }
            CanvasEvent::OpenCopy { agent } => {
                this.open_agent_chat(Some(agent.clone()), cx);
            }
            CanvasEvent::UserPanned if this.follow_camera => {
                this.follow_camera = false;
                cx.notify();
            }
            _ => {}
        }));
        subscriptions.push(cx.subscribe(&steer, |this: &mut Self, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.send_steer(cx);
            }
        }));

        let mut this = Self {
            me: cx.weak_entity(),
            session,
            run_id,
            flow,
            doc,
            canvas,
            selected_node: None,
            pinned_selection: false,
            follow_camera: true,
            last_focused: None,
            popover: None,
            node_times: HashMap::new(),
            watched_worker: None,
            steer,
            run_number: None,
            asked: None,
            last_record: None,
            last_finished: None,
            detached_record_events: None,
            fed: None,
            organized: None,
            _ticker: None,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this.ensure_ticker(cx);
        this
    }

    fn matching_run<'a>(&self, session: &'a AgentSession) -> Option<&'a RunView> {
        matching_run(session, &self.run_id)
    }

    fn matching_live_run<'a>(&self, cx: &'a App) -> Option<&'a RunView> {
        matching_live_run(self.session.read(cx), &self.run_id)
    }

    fn is_live(&self, cx: &App) -> bool {
        self.matching_live_run(cx).is_some()
    }

    fn ensure_ticker(&mut self, cx: &mut Context<Self>) {
        if !self.is_live(cx) {
            self._ticker = None;
            return;
        }
        if self._ticker.is_some() {
            return;
        }
        self._ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        this.sync(cx);
                        let live = this.is_live(cx);
                        if !live {
                            this._ticker = None;
                        }
                        live
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        }));
    }

    /// Sync live session & run record state onto the canvas, auto-follow selection, and worker transcript watch.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let record = super::record(&self.run_id, cx);
        if let Some(rec) = &record {
            if rec.head.number > 0 {
                self.run_number = Some(rec.head.number);
            }
            if !rec.head.asked.is_empty() {
                self.asked = Some(rec.head.asked.clone());
            }
            self.last_record = Some(rec.clone());
        }

        let live_state = {
            let session = self.session.read(cx);
            let fv = session.flow();
            self.matching_run(session).map(|run| {
                let is_live = super::is_run_live(session, run);
                if let Some(finished) = &run.finished {
                    self.last_finished = Some((finished.outcome.clone(), finished.duration, finished.cost_usd));
                }

                // Track local node start/end instants for crisp live clocks.
                for (path, node) in &run.nodes {
                    let key = path.to_string();
                    match &node.state {
                        NodeState::Running | NodeState::Waiting | NodeState::NeedsYou => {
                            self.node_times.entry(key).or_insert((now, None));
                        }
                        NodeState::Done | NodeState::Failed(_) | NodeState::Skipped => {
                            if let Some(entry) = self.node_times.get_mut(&key) {
                                entry.1.get_or_insert(now);
                            }
                        }
                        NodeState::Idle | NodeState::Queued => {}
                    }
                }

                let session_act = is_live.then(|| live_session_activity(session)).flatten();
                let needs_title = is_live.then(|| session.approvals().next().map(|a| a.title.clone())).flatten();
                let overlay = build_live_overlay(
                    run,
                    &self.flow,
                    record.as_deref(),
                    session.subagents(),
                    &self.node_times,
                    session_act.as_deref(),
                    needs_title.as_deref(),
                    now,
                );
                let states: HashMap<String, NodeState> = run.nodes.iter().map(|(k, v)| (k.to_string(), v.state.clone())).collect();
                (fv.map_or(0, |f| f.changes), overlay, states, is_live)
            })
        };

        let Some((changes, overlay, states_map, is_live)) = live_state else {
            // The session moved on to a different run or flow: detach cleanly
            // and display this run's persisted disk record instead of mixing in
            // the newer run's live state.
            let rec_events = record.as_ref().map(|r| r.events.len());
            let already_detached =
                self.fed.is_none() && self._ticker.is_none() && self.watched_worker.is_none() && self.detached_record_events == rec_events;
            if already_detached {
                return;
            }
            self.fed = None;
            self._ticker = None;
            self.watched_worker = None;
            self.detached_record_events = rec_events;
            if let Some(rec) = record.as_deref() {
                let overlay = build_record_overlay(rec, &self.flow);
                self.canvas.update(cx, |canvas, cx| canvas.set_run(overlay, cx));
            }
            cx.notify();
            return;
        };

        self.detached_record_events = None;
        self.fed = Some(changes);
        self.canvas.update(cx, |canvas, cx| canvas.set_run(overlay, cx));

        let steps = runs::steps_of(&self.flow);
        let active = pick_active_node(&steps, &states_map);

        if !self.pinned_selection
            && let Some(active_id) = active.clone()
            && self.selected_node.as_deref() != Some(active_id.as_str())
        {
            self.selected_node = Some(active_id.clone());
            if !active_id.contains('/') {
                let node_id = NodeId::new(active_id.as_str());
                self.doc.update(cx, |doc, cx| doc.select(Selection::node(node_id), cx));
            }
        }

        if self.follow_camera
            && is_live
            && let Some(active_id) = active
            && !active_id.contains('/')
            && self.last_focused.as_deref() != Some(active_id.as_str())
        {
            self.last_focused = Some(active_id.clone());
            let node_id = NodeId::new(active_id.as_str());
            self.canvas.update(cx, |canvas, cx| canvas.focus_node(&node_id, cx));
        }

        self.sync_watched_worker(cx);
        if is_live {
            self.ensure_ticker(cx);
        } else {
            self._ticker = None;
        }
        cx.notify();
    }

    /// Watch the currently inspected subagent's own transcript so its tool calls and
    /// edits stream live into the inspector.
    fn sync_watched_worker(&mut self, cx: &mut Context<Self>) {
        let wanted = watched_worker_for(self.session.read(cx), &self.run_id, self.selected_node.as_deref());

        match (wanted, self.watched_worker.as_ref().map(|(n, ..)| n.clone())) {
            (Some(name), Some(current)) if name == current => {}
            (Some(name), _) => {
                let worker = self.session.update(cx, |session, cx| session.watch_worker(&name, cx));
                let sub = cx.observe(&worker, |_this: &mut Self, _, cx| cx.notify());
                self.watched_worker = Some((name, worker, sub));
            }
            (None, _) => {
                self.watched_worker = None;
            }
        }
    }

    fn select_node(&mut self, path: String, pinned: bool, center: bool, cx: &mut Context<Self>) {
        self.selected_node = Some(path.clone());
        self.pinned_selection = pinned;
        self.popover = None;
        if !path.contains('/') {
            let id = NodeId::new(path.as_str());
            self.doc.update(cx, |doc, cx| doc.select(Selection::node(id.clone()), cx));
            if center {
                self.canvas.update(cx, |canvas, cx| canvas.focus_node(&id, cx));
            }
        }
        self.sync_watched_worker(cx);
        cx.notify();
    }

    fn resume_follow(&mut self, cx: &mut Context<Self>) {
        self.pinned_selection = false;
        self.follow_camera = true;
        self.last_focused = None;
        self.sync(cx);
    }

    fn send_steer(&mut self, cx: &mut Context<Self>) {
        if !self.is_live(cx) {
            return;
        }
        let text = self.steer.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.session.update(cx, |session, cx| {
            if session.is_busy() {
                session.steer(text, Vec::new(), cx);
            } else {
                session.prompt(text, Vec::new(), cx);
            }
        });
        if let Some(window) = cx.active_window() {
            let steer = self.steer.clone();
            let _ = window.update(cx, |_, window, cx| {
                steer.update(cx, |input, cx| input.set_value("", window, cx));
            });
        }
        cx.notify();
    }

    fn stop_run(&self, cx: &mut Context<Self>) {
        if !self.is_live(cx) {
            return;
        }
        self.session.update(cx, |session, cx| session.cancel(cx));
    }

    fn continue_budget(&self, limit: f64, cx: &mut Context<Self>) {
        let Some(run) = self.matching_live_run(cx).map(|r| r.id.clone()) else { return };
        self.session.update(cx, |session, cx| session.set_run_budget(run, Some(limit), cx));
    }

    fn open_agent_chat(&self, agent: Option<Arc<str>>, cx: &mut Context<Self>) {
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
        let session = self.session.clone();
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.open_agent_chat(session, agent, window, cx));
                });
            }
        });
    }

    fn open_file(&self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(workspace) = cx.try_global::<crate::panes::PaneDeps>().and_then(|deps| deps.workspace.upgrade()) else { return };
        let full = if path.is_absolute() { path } else { self.session.read(cx).cwd().join(path) };
        cx.defer(move |cx| {
            if let Some(window) = cx.active_window() {
                let _ = window.update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.open_file(full, window, cx));
                });
            }
        });
    }

    fn open_replay(&self, cx: &mut Context<Self>) {
        if let Some(record) = super::record(&self.run_id, cx) {
            cx.emit(LiveRunEvent::OpenReplay(record));
        }
    }

    /// Title rendered inside the Flow editor's 52px header.
    pub fn header_title(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let run_label = self.run_number.map(|n| format!("Run #{n}")).unwrap_or_else(|| "Live run".to_owned());
        let session = self.session.read(cx);
        let asked = self
            .asked
            .clone()
            .or_else(|| session.initial_prompt_preview().map(str::to_owned))
            .unwrap_or_else(|| session.title().to_string());
        let snap = header_snapshot(session, &self.run_id, self.last_finished.as_ref(), self.last_record.as_deref(), Instant::now());
        let sub_state = if snap.live {
            if snap.needs_you { "waiting on you" } else { "running live" }
        } else {
            match snap.outcome {
                Some(RunOutcome::Success) => "finished",
                Some(RunOutcome::Failure(_)) => "failed",
                Some(RunOutcome::Stopped) => "stopped",
                None => "finished",
            }
        };
        v_flex()
            .min_w_0()
            .gap(px(1.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(div().text_size(px(14.)).text_color(t.text_secondary).child(self.flow.name.clone()))
                    .child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(run_label)),
            )
            .child(div().truncate().text_size(px(11.5)).text_color(t.text_muted).child(format!("{asked} · {sub_state}")))
            .into_any_element()
    }

    /// Right-side live status pill and controls in the Flow editor's 52px header.
    pub fn header_right(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let session = self.session.read(cx);
        let snap = header_snapshot(session, &self.run_id, self.last_finished.as_ref(), self.last_record.as_deref(), Instant::now());
        let live = snap.live;
        let needs_you = snap.needs_you;
        let paused = snap.paused;
        let elapsed = format_spaced_elapsed(snap.elapsed);
        let cost = snap.cost_usd;
        let limit = snap.limit_usd;
        let spend = match limit {
            Some(lim) => format!("{} of {}", usd(cost), usd(lim)),
            None if cost > 0. => usd(cost),
            None => String::new(),
        };
        let (pill_bg, dot_color, label) = if paused {
            (with_alpha(t.yellow, 0x24), t.yellow, format!("Paused · {elapsed}"))
        } else if needs_you {
            (with_alpha(t.yellow, 0x24), t.yellow, format!("Needs you · {elapsed}"))
        } else if live {
            (with_alpha(t.blue, 0x24), t.blue, format!("Live · {elapsed}"))
        } else {
            match snap.outcome {
                Some(RunOutcome::Failure(_)) => (with_alpha(t.red, 0x22), t.red, format!("Failed · {elapsed}")),
                Some(RunOutcome::Stopped) => (t.surface_active, t.text_muted, format!("Stopped · {elapsed}")),
                _ => (with_alpha(t.green, 0x1c), t.green, format!("Done · {elapsed}")),
            }
        };
        let label = if spend.is_empty() { label } else { format!("{label} · {spend}") };

        let me_follow = self.me.clone();
        let me_stop = self.me.clone();
        let me_replay = self.me.clone();
        let session_open = self.session.clone();
        let follow = self.follow_camera;

        h_flex()
            .gap(px(8.))
            .child(
                h_flex()
                    .h(px(24.))
                    .px(px(9.))
                    .gap(px(6.))
                    .rounded(px(6.))
                    .bg(pill_bg)
                    .child(if live && !needs_you && !paused {
                        crate::kit::spinner(11., dot_color).into_any_element()
                    } else {
                        dot(dot_color).size(px(6.)).into_any_element()
                    })
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(label)),
            )
            .when(live, |row| {
                row.child(
                    h_flex()
                        .id("live-follow-toggle")
                        .h(px(24.))
                        .px(px(8.))
                        .gap(px(5.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(if follow { with_alpha(t.blue, 0x66) } else { t.border_strong })
                        .bg(if follow { with_alpha(t.blue, 0x1a) } else { t.surface_subtle })
                        .cursor_pointer()
                        .child(Icon::new(IconName::Crosshair).size(px(12.)).text_color(if follow { t.blue } else { t.text_muted }))
                        .child(div().text_size(px(11.5)).text_color(if follow { t.text } else { t.text_secondary }).child(if follow {
                            "Following"
                        } else {
                            "Follow"
                        }))
                        .on_click(move |_, _, cx| {
                            let _ = me_follow.update(cx, |this, cx| {
                                if this.follow_camera {
                                    this.follow_camera = false;
                                    cx.notify();
                                } else {
                                    this.resume_follow(cx);
                                }
                            });
                        }),
                )
            })
            .child(Btn::new("live-open-task", "Open task").small().on_click(move |_, window, cx| {
                super::open_task(session_open.clone(), window, cx);
            }))
            .when(live, |row| {
                row.child(
                    h_flex()
                        .id("live-stop")
                        .h(px(24.))
                        .px(px(9.))
                        .gap(px(5.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(with_alpha(t.red, 0x80))
                        .cursor_pointer()
                        .hover({
                            let bg = with_alpha(t.red, 0x1a);
                            move |s| s.bg(bg)
                        })
                        .child(Icon::new(IconName::Square).size(px(11.)).text_color(t.red))
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.red).child("Stop"))
                        .on_click(move |_, _, cx| {
                            let _ = me_stop.update(cx, |this, cx| this.stop_run(cx));
                        }),
                )
            })
            .when(!live, |row| {
                row.child(Btn::new("live-open-replay", "Replay").icon(IconName::Play).primary().small().on_click(move |_, _, cx| {
                    let _ = me_replay.update(cx, |this, cx| this.open_replay(cx));
                }))
            })
            .into_any_element()
    }

    fn render_left(&self, record: Option<&RunRecord>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let run = self.matching_run(session);
        let live = self.matching_live_run(cx).is_some();
        let scoped_subagents = super::graph_layout::subagents_for_run(session.subagents(), run);
        let steps = runs::steps_of(&self.flow);
        let now = Instant::now();
        let session_act = live.then(|| live_session_activity(session)).flatten();
        let needs_title = live.then(|| session.approvals().next().map(|a| a.title.clone())).flatten();

        let rec_marks = record.map(RunRecord::marks).unwrap_or_default();
        let rec_outcome = record.and_then(record_outcome);
        let rec_steps: HashMap<String, (u64, f64)> =
            record.map(|r| r.steps().into_iter().map(|s| (s.node, (s.to.saturating_sub(s.from), s.cost))).collect()).unwrap_or_default();
        let mut state_map: HashMap<String, NodeState> = HashMap::with_capacity(steps.len());
        let step_rows: Vec<(String, String, NodeState, Option<String>, Option<String>)> = steps
            .iter()
            .map(|id| {
                let node_run = run.and_then(|r| r.nodes.get(id.as_str()));
                let state = node_run
                    .map(|n| n.state.clone())
                    .or_else(|| rec_marks.get(id.as_str()).map(|(m, d)| record_node_state(*m, d.as_deref(), rec_outcome.as_ref())))
                    .unwrap_or(NodeState::Queued);
                state_map.insert(id.clone(), state.clone());
                let detail = resolved_node_detail(&state, node_run.and_then(|nr| nr.detail.as_deref()), rec_marks.get(id.as_str()));
                let node = super::find(Some(&self.flow), id);
                let title = node.map(|n| dove_flow::validate::node_title(n, &self.flow.swarms)).unwrap_or_else(|| id.clone());
                let mut activity = node.and_then(|n| {
                    node_live_activity(
                        n,
                        id,
                        &state,
                        detail.as_deref(),
                        node_run.map(|nr| nr.copies.as_slice()).unwrap_or(&[]),
                        &scoped_subagents,
                        session_act.as_deref(),
                        needs_title.as_deref(),
                    )
                });
                if activity.is_none() && matches!(state, NodeState::Skipped) {
                    activity = Some("Skipped".to_owned());
                }
                let is_active = matches!(state, NodeState::Running | NodeState::Waiting | NodeState::NeedsYou);
                let live_ms = self
                    .node_times
                    .get(id.as_str())
                    .map(|(s, e)| e.unwrap_or(now).saturating_duration_since(*s).as_millis() as u64)
                    .filter(|ms| *ms >= 500);
                let rec_ms = rec_steps.get(id.as_str()).map(|(ms, _)| *ms).filter(|ms| *ms >= 500);
                let elapsed_ms = if is_active { live_ms.or(rec_ms) } else { rec_ms.or(live_ms) };
                let spend = node_run.map(|n| n.spend_usd).or_else(|| rec_steps.get(id.as_str()).map(|(_, c)| *c)).unwrap_or(0.);
                let metrics = format_metrics(elapsed_ms, spend);
                (id.clone(), title, state, activity, metrics)
            })
            .collect();

        let progress = step_progress(&self.flow, &steps, &state_map);
        let progress_label = progress.label();

        // Segmented step bar (separates required pipeline steps from on-demand team steps when both exist).
        let bar_seg = |(id, _, state, _, _): &(String, String, NodeState, Option<String>, Option<String>)| {
            let hue = node_hue(Some(&self.flow), id, t);
            let color = match state {
                NodeState::Done => t.green,
                NodeState::Running => hue,
                NodeState::NeedsYou | NodeState::Waiting => t.yellow,
                NodeState::Failed(_) => t.red,
                NodeState::Idle | NodeState::Queued | NodeState::Skipped => t.surface_active,
            };
            div().flex_1().h_full().rounded(px(2.)).bg(color)
        };
        let main_bar: Vec<_> = step_rows.iter().filter(|(id, ..)| progress.main_ids.contains(id.as_str())).map(bar_seg).collect();
        let team_bar: Vec<_> = step_rows.iter().filter(|(id, ..)| !progress.main_ids.contains(id.as_str())).map(bar_seg).collect();
        let bar = h_flex()
            .w_full()
            .h(px(4.))
            .gap(px(2.))
            .children(main_bar)
            .when(progress.main_total > 0 && progress.team_total > 0, |row| row.child(div().w(px(4.)).flex_none()))
            .children(team_bar);

        let steps_list = v_flex().w_full().gap(px(2.)).py(px(6.)).px(px(6.)).children(step_rows.into_iter().enumerate().map(
            |(ix, (id, title, state, activity, metrics))| {
                let selected = self.selected_node.as_deref() == Some(id.as_str());
                let hue = node_hue(Some(&self.flow), &id, t);
                let icon: AnyElement = match &state {
                    NodeState::Done => Icon::new(IconName::Check).size(px(13.)).text_color(t.green).into_any_element(),
                    NodeState::Running => crate::kit::spinner(12., t.blue).into_any_element(),
                    NodeState::NeedsYou | NodeState::Waiting => dot(t.yellow).size(px(7.)).into_any_element(),
                    NodeState::Failed(_) => Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(),
                    NodeState::Idle | NodeState::Queued | NodeState::Skipped => dot(t.text_faint).size(px(5.)).into_any_element(),
                };
                let dimmed = matches!(state, NodeState::Idle | NodeState::Queued | NodeState::Skipped);
                let id_click = id.clone();
                h_flex()
                    .id(("live-step", ix))
                    .w_full()
                    .items_start()
                    .gap(px(7.))
                    .py(px(6.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(selected, |el| el.bg(with_alpha(t.blue, 0x24)))
                    .when(!selected, |el| el.hover(|s| s.bg(t.surface_hover)))
                    .when(dimmed && !selected, |el| el.opacity(0.6))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_node(id_click.clone(), true, true, cx)))
                    .child(div().w(px(14.)).pt(px(2.)).flex().justify_center().child(icon))
                    .child(div().pt(px(5.)).child(dot(hue).size(px(6.))))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(12.))
                                            .font_weight(if selected || matches!(state, NodeState::Running) {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(t.text)
                                            .child(title),
                                    )
                                    .children(metrics.map(|m| {
                                        div()
                                            .flex_none()
                                            .font_family(crate::theme::MONO_FONT)
                                            .text_size(px(10.5))
                                            .text_color(t.text_muted)
                                            .child(m)
                                    })),
                            )
                            .children(activity.map(|act| {
                                let color = match state {
                                    NodeState::Failed(_) => t.red,
                                    NodeState::NeedsYou => t.yellow,
                                    NodeState::Running => t.text_secondary,
                                    _ => t.text_muted,
                                };
                                div().w_full().truncate().text_size(px(11.)).text_color(color).child(act)
                            })),
                    )
            },
        ));

        // Chronological live feed from the growing run record (newest on top so live updates are immediately visible).
        let moments: Vec<Moment> = record.map(RunRecord::moments).unwrap_or_default();
        let feed = v_flex()
            .id("live-feed")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(px(1.))
            .py(px(6.))
            .px(px(6.))
            .overflow_y_scroll()
            .children(moments.iter().enumerate().rev().take(40).map(|(ix, moment)| {
                let (icon, color) = moment_icon(moment, Some(&self.flow), t);
                let target_node = moment.node.clone();
                h_flex()
                    .id(("live-moment", ix))
                    .w_full()
                    .items_start()
                    .gap(px(7.))
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .when(target_node.is_some(), |el| el.cursor_pointer().hover(|s| s.bg(t.surface_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(node) = &target_node {
                            this.select_node(node.clone(), true, true, cx);
                        }
                    }))
                    .child(
                        div()
                            .w(px(30.))
                            .flex_none()
                            .font_family(crate::theme::MONO_FONT)
                            .text_size(px(10.5))
                            .text_color(t.text_muted)
                            .child(runs::clock(moment.t)),
                    )
                    .child(div().pt(px(2.)).child(Icon::new(icon).size(px(12.)).text_color(color)))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(div().w_full().text_size(px(11.5)).line_height(px(15.)).text_color(t.text).child(moment.title.clone()))
                            .children(moment.sub.clone().map(|sub| {
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(10.5))
                                    .text_color(if moment.tone == runs::Tone::Bad { t.red } else { t.text_muted })
                                    .child(sub)
                            })),
                    )
            }))
            .when(moments.is_empty(), |el| {
                el.child(div().p(px(10.)).text_size(px(11.5)).text_color(t.text_muted).child("Waiting for flow events…"))
            });

        // Live cost breakdown by step.
        let costs: Vec<(String, String, f64)> = record.map(RunRecord::cost_by_step).filter(|c| !c.is_empty()).unwrap_or_else(|| {
            run.map(|r| {
                let mut list: Vec<_> = r
                    .nodes
                    .iter()
                    .filter(|(_, nr)| nr.spend_usd > 0.)
                    .map(|(id, nr)| {
                        let name = super::find(Some(&self.flow), id)
                            .map(|n| dove_flow::validate::node_title(n, &self.flow.swarms))
                            .unwrap_or_else(|| id.to_string());
                        (id.to_string(), name, nr.spend_usd)
                    })
                    .collect();
                list.sort_by(|a, b| b.2.total_cmp(&a.2));
                list
            })
            .unwrap_or_default()
        });
        let total_cost = run.map(|r| r.spent_usd).filter(|c| *c > 0.).or_else(|| record.map(RunRecord::cost)).unwrap_or(0.);
        let cost_footer = (total_cost > 0. || !costs.is_empty()).then(|| {
            v_flex()
                .w_full()
                .gap(px(5.))
                .pt(px(10.))
                .px(px(12.))
                .pb(px(12.))
                .border_t_1()
                .border_color(t.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .child(
                            div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Spend by step"),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .font_family(crate::theme::MONO_FONT)
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(runs::money(total_cost)),
                        ),
                )
                .children(costs.into_iter().take(5).map(|(node, name, spend)| {
                    let share = if total_cost > 0. { (spend / total_cost).clamp(0., 1.) as f32 } else { 0. };
                    let hue = node_hue(Some(&self.flow), &node, t);
                    h_flex()
                        .w_full()
                        .gap(px(7.))
                        .child(div().w(px(86.)).flex_none().truncate().text_size(px(11.5)).text_color(t.text_secondary).child(name))
                        .child(
                            div()
                                .w(px(74.))
                                .h(px(4.))
                                .flex_none()
                                .rounded(px(2.))
                                .bg(t.surface_active)
                                .child(div().h_full().w(px(74. * share)).rounded(px(2.)).bg(hue)),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .font_family(crate::theme::MONO_FONT)
                                .text_size(px(11.))
                                .text_color(t.text_secondary)
                                .child(runs::money(spend)),
                        )
                }))
        });

        v_flex()
            .w(px(268.))
            .h_full()
            .flex_none()
            .bg(t.chrome_bg)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(7.))
                    .px(px(12.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(
                        h_flex()
                            .w_full()
                            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Steps"))
                            .child(div().flex_1())
                            .child(div().text_size(px(11.)).text_color(t.text_muted).child(progress_label)),
                    )
                    .child(bar),
            )
            .child(
                div()
                    .id("live-steps-scroll")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(steps_list),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(34.))
                    .flex_none()
                    .px(px(12.))
                    .border_b_1()
                    .border_color(t.border_subtle)
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child("Live activity"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("{} events", moments.len()))),
            )
            .child(feed)
            .children(cost_footer)
    }

    /// Floating bottom bar over the canvas: growing Gantt timeline + steer / budget / replay controls.
    fn open_organized(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.organized.is_some() {
            return;
        }
        let session = self.session.clone();
        let deps = cx.try_global::<crate::panes::PaneDeps>().cloned();
        let view = cx.new(|cx| super::graph_view::AgentGraphView::new(session.clone(), "Flow canvas", deps, window, cx));
        let sub = cx.subscribe_in(&view, window, move |this, _, event: &super::graph_view::AgentGraphEvent, window, cx| match event {
            super::graph_view::AgentGraphEvent::Back => {
                this.organized = None;
                cx.notify();
            }
            super::graph_view::AgentGraphEvent::OpenChat => {
                super::open_task(session.clone(), window, cx);
            }
        });
        self.organized = Some((view, sub));
        cx.notify();
    }

    fn render_bottom_bar(&self, record: Option<&RunRecord>, t: &Tokens, cx: &mut Context<Self>) -> Div {
        let session = self.session.read(cx);
        let run = self.matching_run(session);
        let live = self.matching_live_run(cx).is_some();
        let now = Instant::now();
        let elapsed_ms = run
            .map(|r| r.elapsed(now).as_millis() as u64)
            .or_else(|| self.last_finished.as_ref().map(|(_, d, _)| d.as_millis() as u64))
            .or_else(|| record.map(RunRecord::took_ms))
            .unwrap_or(0)
            .max(1);
        let running_nodes: Vec<String> = if live {
            run.map(|r| r.nodes.iter().filter(|(_, nr)| matches!(nr.state, NodeState::Running)).map(|(id, _)| id.to_string()).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let segments = live_segments(record, &running_nodes, elapsed_ms);
        let moments = record.map(RunRecord::moments).unwrap_or_default();
        let x_of = |t_ms: u64| (t_ms as f32 / elapsed_ms as f32).clamp(0., 1.);
        let markers: Vec<(f32, IconName, Hsla)> = moments
            .iter()
            .filter_map(|m| match m.kind {
                MomentKind::Asked => Some((x_of(m.t), IconName::Reply, t.text_secondary)),
                MomentKind::Decided if m.tone == runs::Tone::Bad => Some((x_of(m.t), IconName::X, t.red)),
                MomentKind::Failed | MomentKind::Paused => Some((x_of(m.t), IconName::TriangleAlert, t.red)),
                MomentKind::AskedYou => Some((x_of(m.t), IconName::Eye, t.yellow)),
                MomentKind::Back => Some((x_of(m.t), IconName::Repeat, t.orange)),
                _ => None,
            })
            .collect();

        let track = div()
            .id("live-timeline-track")
            .relative()
            .w_full()
            .h(px(28.))
            .child(div().absolute().top(px(14.)).left_0().right_0().h(px(6.)).rounded(px(3.)).bg(t.surface_active))
            .children(segments.into_iter().map(|(node, from, to)| {
                let hue = node_hue(Some(&self.flow), &node, t);
                let is_running = running_nodes.contains(&node);
                div()
                    .absolute()
                    .top(px(12.))
                    .h(px(10.))
                    .left(relative(x_of(from)))
                    .w(relative((x_of(to) - x_of(from)).max(0.008)))
                    .rounded(px(2.))
                    .bg(with_alpha(hue, if is_running { 0xff } else { 0xd4 }))
            }))
            .children(markers.into_iter().map(|(x, icon, color)| {
                div()
                    .absolute()
                    .top_0()
                    .left(relative(x))
                    .ml(px(-6.))
                    .size(px(12.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(11.)).text_color(color))
            }))
            .when(live, |el| el.child(div().absolute().top(px(9.)).right_0().w(px(2.)).h(px(16.)).rounded(px(1.)).bg(t.blue)));

        let budget_paused = live && run.is_some_and(|r| r.budget == BudgetState::Paused);
        let budget_limit = run.and_then(|r| r.limit_usd).unwrap_or_else(|| run.map_or(0., |r| r.spent_usd));
        let budget_spent = run.map_or(0., |r| r.spent_usd);

        let bottom_controls: AnyElement = if budget_paused {
            let mut row = h_flex().w_full().gap(px(8.)).child(dot(t.yellow).size(px(7.))).child(
                div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.yellow).child(format!(
                    "Budget paused · spent {} of {}",
                    usd(budget_spent),
                    usd(budget_limit)
                )),
            );
            for (ix, amount) in run_view::continue_options(budget_limit).into_iter().enumerate() {
                let btn = Btn::new(("live-continue-budget", ix), format!("Continue up to {}", usd(amount))).small();
                let btn = if ix == 0 { btn.primary() } else { btn };
                row = row.child(btn.on_click(cx.listener(move |this, _, _, cx| this.continue_budget(amount, cx))));
            }
            row.child(Btn::new("live-budget-stop", "Stop").small().on_click(cx.listener(|this, _, _, cx| this.stop_run(cx))))
                .into_any_element()
        } else if live {
            let canvas_fit = self.canvas.clone();
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .h(px(28.))
                        .px(px(10.))
                        .gap(px(7.))
                        .rounded(px(7.))
                        .bg(t.input_bg)
                        .border_1()
                        .border_color(t.border_default)
                        .child(Icon::new(IconName::Send).size(px(12.)).text_color(t.text_muted))
                        .child(div().flex_1().min_w_0().child(Input::new(&self.steer).appearance(false).px_0().py_0().text_size(px(12.)))),
                )
                .child(Btn::new("live-steer-send", "Steer").small().on_click(cx.listener(|this, _, _, cx| this.send_steer(cx))))
                .child(
                    Btn::new("live-organized", "Organized")
                        .icon(IconName::LayoutGrid)
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.open_organized(window, cx))),
                )
                .child(Btn::new("live-fit", "Fit").small().on_click(move |_, _, cx| {
                    canvas_fit.update(cx, |canvas, cx| canvas.fit(cx));
                }))
                .into_any_element()
        } else {
            let done_cost = run
                .map(|r| r.spent_usd)
                .filter(|c| *c > 0.)
                .or_else(|| self.last_finished.as_ref().map(|(_, _, c)| *c).filter(|c| *c > 0.))
                .or_else(|| record.map(RunRecord::cost))
                .unwrap_or(0.);
            let summary = format!("Finished in {} · {}", runs::took(elapsed_ms, false), runs::money(done_cost));
            let canvas_fit = self.canvas.clone();
            let session_open = self.session.clone();
            h_flex()
                .w_full()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(summary))
                .child(
                    Btn::new("live-done-organized", "Organized")
                        .icon(IconName::LayoutGrid)
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| this.open_organized(window, cx))),
                )
                .child(Btn::new("live-done-fit", "Fit").small().on_click(move |_, _, cx| {
                    canvas_fit.update(cx, |canvas, cx| canvas.fit(cx));
                }))
                .child(Btn::new("live-done-task", "Open task").small().on_click(move |_, window, cx| {
                    super::open_task(session_open.clone(), window, cx);
                }))
                .child(
                    Btn::new("live-done-replay", "Replay run")
                        .icon(IconName::Play)
                        .primary()
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.open_replay(cx))),
                )
                .into_any_element()
        };

        v_flex()
            .occlude()
            .w_full()
            .gap(px(8.))
            .pt(px(8.))
            .px(px(14.))
            .pb(px(10.))
            .rounded(px(10.))
            .bg(t.chrome_bg.opacity(0.96))
            .border_1()
            .border_color(t.border_default)
            .shadow(vec![t.drop_shadow(8., 24., 0x80)])
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(div().font_family(crate::theme::MONO_FONT).text_size(px(11.)).text_color(t.text_muted).child("0:00"))
                    .child(div().flex_1().child(track))
                    .child(
                        div()
                            .font_family(crate::theme::MONO_FONT)
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if live { t.blue } else { t.text_secondary })
                            .child(runs::clock(elapsed_ms)),
                    ),
            )
            .child(bottom_controls)
    }

    /// Right-hand live node inspector (`336px`).
    fn render_inspector(&self, record: Option<&RunRecord>, t: &Tokens, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(node_path) = self.selected_node.clone() else {
            return v_flex().w(px(336.)).h_full().flex_none().bg(t.chrome_bg).items_center().justify_center().p(px(20.)).child(
                div()
                    .text_center()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child("Click any node on the graph to inspect its live work, inputs, and output."),
            );
        };

        let session_ref = self.session.read(cx);
        let run = self.matching_run(session_ref);
        let live = self.matching_live_run(cx).is_some();
        let node = super::find(Some(&self.flow), &node_path);
        let title = node.map(|n| dove_flow::validate::node_title(n, &self.flow.swarms)).unwrap_or_else(|| node_path.clone());
        let color = node.map(|n| hue(geometry::node_color(n), t)).unwrap_or(t.text_muted);
        let icon = node.map(node_icon).unwrap_or(IconName::Sparkles);

        let rec_marks = record.map(RunRecord::marks).unwrap_or_default();
        let rec_outcome = record.and_then(record_outcome);
        let node_run = run.and_then(|r| r.nodes.get(node_path.as_str()));
        let state = node_run
            .map(|n| n.state.clone())
            .or_else(|| rec_marks.get(node_path.as_str()).map(|(m, d)| record_node_state(*m, d.as_deref(), rec_outcome.as_ref())))
            .unwrap_or(NodeState::Queued);
        let copies = node_run.map(|n| n.copies.clone()).unwrap_or_default();

        let matching_subs = super::graph_layout::subagents_for_run_node(session_ref.subagents(), run, &node_path);
        let sub = matching_subs
            .iter()
            .rev()
            .copied()
            .find(|s| matches!(s.status, Status::Working | Status::NeedsYou))
            .or_else(|| matching_subs.last().copied())
            .cloned();

        let selector =
            sub.as_ref().and_then(|s| s.model.as_deref().map(str::to_owned)).or_else(|| node.and_then(|n| models::node_model(&n.kind)));
        let (model_label, model_logo) = selector.as_deref().map(models::label).unwrap_or_default();

        let now = Instant::now();
        let rec_step = record.and_then(|r| r.steps().into_iter().find(|s| s.node == node_path));
        let elapsed_ms = self
            .node_times
            .get(node_path.as_str())
            .map(|(s, e)| e.unwrap_or(now).saturating_duration_since(*s).as_millis() as u64)
            .or_else(|| rec_step.as_ref().map(|s| s.to.saturating_sub(s.from)).filter(|ms| *ms > 0));
        let spend = node_run.map(|n| n.spend_usd).or_else(|| rec_step.as_ref().map(|s| s.cost)).unwrap_or(0.);

        let state_word = match &state {
            NodeState::Running => "Running",
            NodeState::Waiting => "Waiting for inputs",
            NodeState::NeedsYou => "Needs you",
            NodeState::Done => "Done",
            NodeState::Failed(_) => "Failed",
            NodeState::Skipped => "Skipped",
            NodeState::Idle | NodeState::Queued => "Queued",
        };
        let state_color = match &state {
            NodeState::Running => t.blue,
            NodeState::Done => t.green,
            NodeState::NeedsYou | NodeState::Waiting => t.yellow,
            NodeState::Failed(_) => t.red,
            _ => t.text_muted,
        };

        let mut meta_parts = Vec::new();
        if !model_label.is_empty() {
            meta_parts.push(model_label);
        }
        meta_parts.push(state_word.to_owned());
        if let Some(m) = format_metrics(elapsed_ms, spend) {
            meta_parts.push(m);
        }

        // Gather live items from watched worker transcript OR lead session.
        let (tool_rows, touched_files, latest_text, latest_thinking) = {
            let source_session = self
                .watched_worker
                .as_ref()
                .filter(|(name, ..)| sub.as_ref().is_some_and(|s| s.name.as_str() == name.as_ref()))
                .map(|(_, worker, _)| worker.read(cx))
                .or_else(|| {
                    (run.is_some()
                        && !node_path.contains('/')
                        && !matches!(state, NodeState::Idle | NodeState::Queued | NodeState::Skipped)
                        && dove_flow::validate::entry_agent(&self.flow).as_ref().map(|id| id.as_str()) == Some(node_path.as_str()))
                    .then_some(session_ref)
                });
            if let Some(src) = source_session {
                let items = src.items();
                let (tools, files) = summarize_tools(items, 8);
                let text = items.iter().rev().find_map(|item| match item {
                    Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.trim().to_owned()),
                    _ => None,
                });
                let thinking = items.iter().rev().find_map(|item| match item {
                    Item::Thinking { text, .. } if !text.trim().is_empty() => Some(text.trim().to_owned()),
                    _ => None,
                });
                (tools, files, text, thinking)
            } else {
                (Vec::new(), Vec::new(), None, None)
            }
        };

        // Pending approvals / Ask-me / Pauses on the session so the user can unblock right here!
        let all_approvals: Vec<Approval> = if live { session_ref.approvals().cloned().collect() } else { Vec::new() };
        let run_messages = if run.is_some() { session_ref.run_messages() } else { &[] };
        let bus_messages: Vec<_> = if let Some(sub) = &sub {
            run_messages
                .iter()
                .filter(|m| m.kind != MessageKind::Result && (&*m.from == sub.name.as_str() || &*m.to == sub.name.as_str()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let handed_result = sub.as_ref().and_then(|sub| {
            run_messages
                .iter()
                .rev()
                .find(|m| m.kind == MessageKind::Result && *m.from == *sub.name)
                .map(|m| report_output(&m.body).to_owned())
        });
        let sub_activity = sub.as_ref().and_then(|s| s.activity.clone()).filter(|a| !a.is_empty() && a != "yield");
        let sub_task_excerpt = sub.as_ref().map(|s| s.task.clone());
        let sub_name = sub.as_ref().map(|s| s.name.clone());
        let entry_done = run.is_some()
            && dove_flow::validate::entry_agent(&self.flow)
                .is_some_and(|entry| run.and_then(|r| r.nodes.get(entry.as_str())).is_some_and(|nr| matches!(nr.state, NodeState::Done)));
        let lead_reply = entry_done
            .then(|| {
                let items = session_ref.items();
                let turn_start = items.iter().rposition(|item| matches!(item, Item::User { .. })).map_or(0, |i| i + 1);
                items[turn_start..].iter().rev().find_map(|item| match item {
                    Item::Assistant { text, .. } if !text.trim().is_empty() => Some(text.trim().to_owned()),
                    _ => None,
                })
            })
            .flatten();
        let deliveries: Vec<(String, bool, bool, String)> = run
            .map(|r| r.reports.iter().map(|rep| (rep.destination.clone(), rep.ok, rep.preview, rep.detail.clone())).collect())
            .unwrap_or_default();
        let resolved_outcome = run.and_then(|r| r.finished.as_ref()).map(|f| f.outcome.clone()).or(rec_outcome);
        let node_details = node.map(|n| {
            inspect_node_details(
                &self.flow,
                &node_path,
                n,
                &InspectContext {
                    state: &state,
                    live_detail: node_run.and_then(|nr| nr.detail.as_deref()),
                    record,
                    deliveries: &deliveries,
                    lead_reply: lead_reply.as_deref(),
                    run_outcome: resolved_outcome.as_ref(),
                },
            )
        });

        // Drop immutable read before rendering interactive approval cards that need `&mut App`.
        let _ = session_ref;

        // Build body sections.
        let mut body = v_flex().id("live-inspector-body").flex_1().min_h_0().w_full().overflow_y_scroll();

        // 1. Inline Needs-You cards (Ask me, Pause, Budget, Tool Permission).
        if !all_approvals.is_empty() {
            let mut approvals_sec = v_flex()
                .w_full()
                .gap(px(10.))
                .p(px(12.))
                .bg(with_alpha(t.yellow, 0x10))
                .border_b_1()
                .border_color(with_alpha(t.yellow, 0x33))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .child(dot(t.yellow).size(px(6.)))
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.yellow).child("Waiting on you")),
                );
            for approval in &all_approvals {
                if ask::is_ask(&approval.id) {
                    if let Some(card) = ask::card(&self.session, approval, window, cx) {
                        approvals_sec = approvals_sec.child(card);
                    }
                } else if paused::is_pause(&approval.id) || trouble::is_budget(&approval.id) {
                    let card =
                        trouble::card(&self.session, approval, window, cx).unwrap_or_else(|| paused::card(&self.session, approval, cx));
                    approvals_sec = approvals_sec.child(card);
                } else {
                    approvals_sec = approvals_sec.child(self.render_tool_approval(approval, t));
                }
            }
            body = body.child(approvals_sec);
        }

        // 2. Failure banner if failed.
        if let NodeState::Failed(why) = &state {
            body = body.child(
                v_flex()
                    .w_full()
                    .gap(px(4.))
                    .p(px(12.))
                    .bg(with_alpha(t.red, 0x16))
                    .border_b_1()
                    .border_color(with_alpha(t.red, 0x33))
                    .child(
                        h_flex()
                            .gap(px(6.))
                            .child(Icon::new(IconName::TriangleAlert).size(px(13.)).text_color(t.red))
                            .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.red).child("Step failed")),
                    )
                    .when(!why.is_empty(), |el| {
                        el.child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text).child(why.to_string()))
                    }),
            );
        }

        // 2b. Skipped explanation banner.
        if let Some(reason) = node_details.as_ref().and_then(|d| d.skip_reason.as_ref()) {
            body =
                body.child(
                    v_flex()
                        .w_full()
                        .gap(px(5.))
                        .p(px(12.))
                        .bg(t.surface_subtle)
                        .border_b_1()
                        .border_color(t.border_subtle)
                        .child(h_flex().gap(px(6.)).child(dot(t.text_muted).size(px(6.))).child(
                            div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(t.text_secondary).child("Skipped"),
                        ))
                        .child(div().text_size(px(11.5)).line_height(px(16.)).text_color(t.text).child(reason.clone())),
                );
        }

        // 2c. Structured details for non-agent nodes (Report to you, Branch, RunTests, Build, Command, Commit, PR, MCP, Ask me, Parallel/Join/Loop).
        if let Some(details) = &node_details
            && (!details.rows.is_empty() || !details.deliveries.is_empty())
        {
            let heading = details.summary_heading.clone().unwrap_or_else(|| "Details".to_owned());
            let mut sec = v_flex()
                .w_full()
                .gap(px(7.))
                .p(px(12.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(heading));
            for row in &details.rows {
                sec = sec.child(
                    v_flex()
                        .w_full()
                        .gap(px(2.))
                        .child(div().text_size(px(10.5)).text_color(t.text_muted).child(row.label.clone()))
                        .child(div().w_full().text_size(px(12.)).line_height(px(16.)).text_color(t.text).child(row.value.clone())),
                );
            }
            if !details.deliveries.is_empty() {
                let mut deliv =
                    v_flex().w_full().gap(px(4.)).pt(px(2.)).child(div().text_size(px(10.5)).text_color(t.text_muted).child("Deliveries"));
                for (dest, ok, preview, detail_text) in &details.deliveries {
                    let (icon, color) = if *ok { (IconName::Check, t.green) } else { (IconName::TriangleAlert, t.red) };
                    let suffix = if *preview { " (preview)" } else { "" };
                    let line =
                        if detail_text.trim().is_empty() { format!("{dest}{suffix}") } else { format!("{dest}{suffix} · {detail_text}") };
                    deliv = deliv.child(
                        h_flex()
                            .w_full()
                            .items_start()
                            .gap(px(6.))
                            .child(div().pt(px(2.)).child(Icon::new(icon).size(px(11.)).text_color(color)))
                            .child(div().flex_1().min_w_0().text_size(px(11.5)).line_height(px(15.)).text_color(t.text).child(line)),
                    );
                }
                sec = sec.child(deliv);
            }
            body = body.child(sec);
        }

        // 3. Live activity & recent tool calls.
        let is_running = matches!(state, NodeState::Running);
        if is_running || !tool_rows.is_empty() || !touched_files.is_empty() {
            let mut work = v_flex().w_full().gap(px(8.)).p(px(12.)).border_b_1().border_color(t.border_subtle).child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(if is_running {
                        "Working right now"
                    } else {
                        "Work done"
                    }))
                    .child(div().flex_1())
                    .when(is_running, |row| row.child(crate::kit::spinner(12., t.blue))),
            );

            if is_running {
                let current_line = sub_activity
                    .or_else(|| {
                        tool_rows
                            .iter()
                            .rev()
                            .find(|r| matches!(r.status, ToolStatus::Running | ToolStatus::Pending))
                            .map(|r| r.title.clone())
                    })
                    .unwrap_or_else(|| "Thinking…".to_owned());
                work = work.child(
                    h_flex()
                        .w_full()
                        .gap(px(7.))
                        .py(px(6.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .bg(with_alpha(t.blue, 0x16))
                        .child(dot(t.blue).size(px(6.)))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(current_line)),
                );
            }

            if !tool_rows.is_empty() {
                work = work.child(v_flex().w_full().gap(px(3.)).children(tool_rows.iter().enumerate().map(|(ix, row)| {
                    let status_icon: AnyElement = match row.status {
                        ToolStatus::Running | ToolStatus::Pending => crate::kit::spinner(11., t.blue).into_any_element(),
                        ToolStatus::Done => Icon::new(IconName::Check).size(px(11.)).text_color(t.green).into_any_element(),
                        ToolStatus::Failed => Icon::new(IconName::TriangleAlert).size(px(11.)).text_color(t.red).into_any_element(),
                    };
                    let file_click = row.file.clone();
                    h_flex()
                        .id(("live-tool", ix))
                        .w_full()
                        .gap(px(6.))
                        .py(px(3.))
                        .px(px(5.))
                        .rounded(px(5.))
                        .when(file_click.is_some(), |el| el.cursor_pointer().hover(|s| s.bg(t.surface_hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(path) = &file_click {
                                this.open_file(path.clone(), cx);
                            }
                        }))
                        .child(status_icon)
                        .child(Icon::new(tool_icon(row.kind)).size(px(12.)).text_color(t.text_muted))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text).child(row.title.clone()))
                        .children(row.detail.clone().map(|d| {
                            div().flex_none().font_family(crate::theme::MONO_FONT).text_size(px(10.5)).text_color(t.text_muted).child(d)
                        }))
                })));
            }

            if !touched_files.is_empty() {
                work = work.child(
                    v_flex()
                        .w_full()
                        .gap(px(4.))
                        .pt(px(2.))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("Files touched ({})", touched_files.len())))
                        .child(h_flex().w_full().flex_wrap().gap(px(4.)).children(touched_files.iter().enumerate().take(8).map(
                            |(ix, path)| {
                                let label = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_owned();
                                let open_path = path.clone();
                                h_flex()
                                    .id(("live-file-chip", ix))
                                    .gap(px(4.))
                                    .py(px(2.))
                                    .px(px(6.))
                                    .rounded(px(5.))
                                    .bg(t.surface_subtle)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.surface_active))
                                    .on_click(cx.listener(move |this, _, _, cx| this.open_file(open_path.clone(), cx)))
                                    .child(Icon::new(IconName::FileText).size(px(11.)).text_color(t.blue))
                                    .child(div().text_size(px(11.)).text_color(t.text).child(label))
                            },
                        ))),
                );
            }

            body = body.child(work);
        }

        // 4. Multiple copies or Team drill-in.
        if copies.len() > 1 || node.is_some_and(|n| matches!(n.kind, NodeKind::Swarm { .. })) {
            let is_swarm = node.is_some_and(|n| matches!(n.kind, NodeKind::Swarm { .. }));
            let swarm_id = node.map(|n| n.id.clone());
            let mut copies_sec = v_flex()
                .w_full()
                .gap(px(6.))
                .p(px(12.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(
                    h_flex()
                        .w_full()
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(if is_swarm {
                            "Team"
                        } else {
                            "Agent copies"
                        }))
                        .child(div().flex_1())
                        .when_some(swarm_id.filter(|_| is_swarm), |row, id| {
                            let doc = self.doc.clone();
                            row.child(Btn::new("live-enter-team", "Enter team →").small().on_click(move |_, _, cx| {
                                doc.update(cx, |doc, cx| {
                                    doc.enter(&id, cx);
                                });
                            }))
                        }),
                )
                .children(copies.iter().enumerate().map(|(ix, (agent, st))| {
                    let agent_click = agent.clone();
                    let mark: AnyElement = match st {
                        NodeState::Done => Icon::new(IconName::Check).size(px(12.)).text_color(t.green).into_any_element(),
                        NodeState::Running => crate::kit::spinner(11., t.blue).into_any_element(),
                        NodeState::Failed(_) => Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red).into_any_element(),
                        _ => dot(t.text_muted).size(px(6.)).into_any_element(),
                    };
                    h_flex()
                        .id(("live-copy", ix))
                        .w_full()
                        .gap(px(7.))
                        .py(px(4.))
                        .px(px(7.))
                        .rounded(px(6.))
                        .bg(t.surface_subtle)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.surface_active))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_agent_chat(Some(agent_click.clone()), cx)))
                        .child(mark)
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(agent.to_string()))
                        .child(div().text_size(px(11.)).text_color(t.blue).child("Chat ↗"))
                }));
            if copies.is_empty() && is_swarm {
                copies_sec = copies_sec.child(
                    div().text_size(px(11.5)).text_color(t.text_muted).child("Double-click the team on the canvas to watch its members."),
                );
            }
            body = body.child(copies_sec);
        }

        // 5. Inputs received over wires.
        let inputs = record.map(|r| r.inputs_by(&node_path, u64::MAX)).unwrap_or_default();
        if !inputs.is_empty() || sub_task_excerpt.is_some() {
            let mut in_sec = v_flex()
                .w_full()
                .gap(px(6.))
                .p(px(12.))
                .border_b_1()
                .border_color(t.border_subtle)
                .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Inputs received"));
            for (port, from) in &inputs {
                in_sec = in_sec.child(
                    h_flex()
                        .gap(px(6.))
                        .child(dot(t.flow.pin_text).size(px(6.)))
                        .child(div().text_size(px(12.)).text_color(t.text).child(port.clone()))
                        .child(div().text_size(px(11.)).text_color(t.text_muted).child(from.clone())),
                );
            }
            if let Some(task) = sub_task_excerpt {
                let shown = task.split_once("# Inputs").map_or(task.as_str(), |(_, rest)| rest).trim();
                if !shown.is_empty() {
                    in_sec = in_sec.child(
                        div()
                            .w_full()
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(t.input_bg)
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(t.text_secondary)
                            .child(runs::excerpt(shown, 240)),
                    );
                }
            }
            body = body.child(in_sec);
        }

        // 6. Agent-to-agent talks.
        if !bus_messages.is_empty() {
            let mut talk_sec = v_flex().w_full().gap(px(6.)).p(px(12.)).border_b_1().border_color(t.border_subtle).child(
                h_flex()
                    .w_full()
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child("Agent talks"))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.)).text_color(t.text_muted).child(format!("{}", bus_messages.len()))),
            );
            for msg in bus_messages.iter().rev().take(6).rev() {
                talk_sec = talk_sec.child(
                    v_flex()
                        .w_full()
                        .gap(px(2.))
                        .p(px(7.))
                        .rounded(px(6.))
                        .bg(t.surface_subtle)
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(format!("{} → {}", msg.from, msg.to)),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .line_height(px(16.))
                                .text_color(t.text_secondary)
                                .child(runs::excerpt(&msg.body, 220)),
                        ),
                );
            }
            body = body.child(talk_sec);
        }

        // 7. Handed-off result, latest live response / thinking, or non-agent output.
        let detail_output = node_details.as_ref().and_then(|d| {
            d.output_text.as_ref().map(|text| (d.output_heading.clone().unwrap_or_else(|| "Output".to_owned()), text.clone()))
        });
        let output_block = handed_result
            .map(|r| ("Handed off".to_owned(), r))
            .or_else(|| latest_text.map(|r| (if is_running { "Writing now" } else { "Latest reply" }.to_owned(), r)))
            .or_else(|| latest_thinking.filter(|_| is_running).map(|r| ("Thinking".to_owned(), r)))
            .or(detail_output);
        if let Some((heading, text)) = output_block {
            body = body.child(
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .p(px(12.))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text_secondary).child(heading))
                    .child(
                        div()
                            .w_full()
                            .p(px(8.))
                            .rounded(px(6.))
                            .bg(t.input_bg)
                            .text_size(px(11.5))
                            .line_height(px(16.))
                            .text_color(t.text)
                            .child(runs::excerpt(&text, 600)),
                    ),
            );
        } else if matches!(state, NodeState::Idle | NodeState::Queued) {
            body = body.child(
                div()
                    .p(px(14.))
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(t.text_muted)
                    .child("This step hasn't started yet. It will activate automatically once its upstream steps finish."),
            );
        }

        // Header & Footer.
        let pinned = self.pinned_selection;
        let head = h_flex()
            .w_full()
            .gap(px(10.))
            .py(px(11.))
            .px(px(12.))
            .border_b_1()
            .border_color(t.border_subtle)
            .child(
                div()
                    .size(px(28.))
                    .flex_none()
                    .rounded(px(8.))
                    .bg(with_alpha(color, 0x2a))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(icon).size(px(14.)).text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .w_full()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(title),
                            )
                            .when(pinned && self.is_live(cx), |row| {
                                row.child(
                                    div()
                                        .id("live-unpin")
                                        .text_size(px(10.5))
                                        .text_color(t.blue)
                                        .cursor_pointer()
                                        .child("Follow active")
                                        .on_click(cx.listener(|this, _, _, cx| this.resume_follow(cx))),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(px(5.))
                            .when(model_logo.is_some(), |row| row.child(model_glyph(model_logo, 11., state_color)))
                            .child(div().truncate().text_size(px(11.)).text_color(state_color).child(meta_parts.join(" · "))),
                    ),
            );

        let chat_target: Option<Arc<str>> = sub_name.as_deref().map(Arc::from);
        let chat_label = if sub_name.is_some() { "Open agent chat ↗" } else { "Open task chat ↗" };
        let footer = h_flex()
            .w_full()
            .gap(px(8.))
            .py(px(10.))
            .px(px(12.))
            .border_t_1()
            .border_color(t.border_subtle)
            .child(Btn::new("live-inspector-chat", chat_label).small().on_click(cx.listener(move |this, _, _, cx| {
                this.open_agent_chat(chat_target.clone(), cx);
            })))
            .child(div().flex_1());

        v_flex().w(px(336.)).h_full().flex_none().bg(t.chrome_bg).child(head).child(body).child(footer)
    }

    /// Compact inline permission card for tool approvals (Allow / Always allow / Deny).
    fn render_tool_approval(&self, approval: &Approval, t: &Tokens) -> Div {
        let subject = approval.request.as_ref().map(|r| r.subject.clone()).or_else(|| approval.detail.clone());
        let session = self.session.clone();
        let id = approval.id.clone();
        v_flex()
            .w_full()
            .gap(px(7.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(with_alpha(t.yellow, 0x44))
            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(approval.title.clone()))
            .children(subject.filter(|s| !s.is_empty()).map(|s| {
                div()
                    .w_full()
                    .p(px(6.))
                    .rounded(px(5.))
                    .bg(t.input_bg)
                    .font_family(crate::theme::MONO_FONT)
                    .text_size(px(10.5))
                    .text_color(t.code_text)
                    .child(runs::excerpt(&s, 180))
            }))
            .child(h_flex().w_full().flex_wrap().gap(px(6.)).children(approval.options.iter().enumerate().map(|(ix, opt)| {
                let session = session.clone();
                let app_id = id.clone();
                let opt_id = opt.id.clone();
                let mut btn = Btn::new(("live-app-opt", ix), opt.label.clone()).small();
                if matches!(opt.kind, ApprovalKind::AllowOnce) {
                    btn = btn.primary();
                }
                btn.on_click(move |_, _, cx| {
                    session.update(cx, |s, cx| s.respond(app_id.clone(), opt_id.clone(), cx));
                })
            })))
    }

    /// Floating wire payload popover when clicking any traversed wire on the live canvas.
    fn render_popover(&self, record: Option<&RunRecord>, t: &Tokens, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pop = self.popover.as_ref()?;
        let rec = record?;
        let (when_ms, label, text, files) = rec.wire_at(&pop.wire, u64::MAX)?;
        let from = runs::wire_from(&self.flow, &pop.wire).map(|n| rec.name(&rec.names(), &n)).unwrap_or_default();
        let to = runs::wire_to(&self.flow, &pop.wire).map(|n| rec.name(&rec.names(), &n)).unwrap_or_default();
        let port = runs::wire_port(&self.flow, &pop.wire).unwrap_or_else(|| label.clone());
        let shown = if pop.full { text.clone() } else { text.lines().take(10).collect::<Vec<_>>().join("\n") };
        let tokens_est = text.len() / 4;
        let copy = text.clone();
        let card = v_flex()
            .w(px(280.))
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(9.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(dot(t.flow.pin_text).size(px(6.)))
                    .child(div().text_size(px(11.5)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(port))
                    .child(div().text_size(px(10.5)).text_color(t.text_muted).child(format!("{from} → {to} · {}", runs::clock(when_ms))))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("live-wire-copy")
                            .cursor_pointer()
                            .child(Icon::new(IconName::Copy).size(px(11.)).text_color(t.text_muted))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                    ),
            )
            .child(
                div()
                    .id("live-wire-text")
                    .w_full()
                    .max_h(px(if pop.full { 320. } else { 150. }))
                    .overflow_y_scroll()
                    .p(px(7.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .font_family(crate::theme::MONO_FONT)
                    .text_size(px(10.5))
                    .line_height(px(14.))
                    .text_color(t.code_text)
                    .child(if shown.is_empty() {
                        format!("{label}{}", if files.is_empty() { String::new() } else { format!(" · {}", files.join(", ")) })
                    } else {
                        shown
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .child(div().text_size(px(10.5)).text_color(t.text_muted).child(format!(
                        "{} · ~{} tokens",
                        runs::lines(&text),
                        if tokens_est >= 1000 { format!("{:.1}K", tokens_est as f32 / 1000.) } else { tokens_est.to_string() }
                    )))
                    .child(div().flex_1())
                    .when(!pop.full && text.lines().count() > 10, |row| {
                        row.child(
                            div()
                                .id("live-wire-full")
                                .text_size(px(10.5))
                                .text_color(t.blue)
                                .cursor_pointer()
                                .child("Open in full")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(p) = &mut this.popover {
                                        p.full = true;
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            );
        Some(
            deferred(
                anchored().position(pop.at + point(px(8.), px(8.))).snap_to_window().child(
                    div()
                        .occlude()
                        .shadow(vec![t.drop_shadow(10., 28., 0xa0)])
                        .rounded(px(9.))
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.popover = None;
                            cx.notify();
                        }))
                        .child(card),
                ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}

impl Render for LiveRun {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((organized, _)) = &self.organized {
            return div().id("flow-live-organized").size_full().child(organized.clone()).into_any_element();
        }
        let t = tokens(cx);
        let record = super::record(&self.run_id, cx);
        if let Some(rec) = &record {
            self.last_record = Some(rec.clone());
        }
        let left = self.render_left(record.as_deref(), &t, cx);
        let bar = self.render_bottom_bar(record.as_deref(), &t, cx);
        let right = self.render_inspector(record.as_deref(), &t, window, cx);
        let popover = self.render_popover(record.as_deref(), &t, cx);

        let centre = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(t.panel_bg)
            .child(self.canvas.clone())
            .child(div().absolute().left(px(14.)).right(px(14.)).bottom(px(16.)).child(bar));

        h_flex()
            .id("flow-live-run")
            .size_full()
            .gap(px(1.))
            .bg(t.hairline)
            .child(left)
            .child(centre)
            .child(right)
            .children(popover)
            .into_any_element()
    }
}

fn tool_icon(kind: ToolKind) -> IconName {
    match kind {
        ToolKind::Read => IconName::FileText,
        ToolKind::Edit | ToolKind::Move => IconName::Pencil,
        ToolKind::Delete => IconName::Trash,
        ToolKind::Search => IconName::Search,
        ToolKind::Execute => IconName::SquareTerminal,
        ToolKind::Fetch => IconName::Globe,
        ToolKind::Think => IconName::Lightbulb,
        ToolKind::Task => IconName::Bot,
        ToolKind::Other => IconName::Wrench,
    }
}

fn moment_icon(moment: &Moment, flow: Option<&Flow>, t: &Tokens) -> (IconName, Hsla) {
    let node = moment.node.as_deref().and_then(|node| super::find(flow, node));
    let hue = moment.node.as_deref().map_or(t.text_secondary, |node| node_hue(flow, node, t));
    match moment.kind {
        MomentKind::Started => (IconName::Play, t.green),
        MomentKind::Asked | MomentKind::Said => (IconName::Reply, t.text_secondary),
        MomentKind::Decided => (IconName::GitFork, if moment.tone == runs::Tone::Bad { t.red } else { t.green }),
        MomentKind::Failed | MomentKind::Paused => (IconName::TriangleAlert, t.red),
        MomentKind::AskedYou | MomentKind::Answered => (IconName::Eye, t.yellow),
        MomentKind::Resumed => (IconName::Play, t.green),
        MomentKind::Reported => (IconName::Send, t.yellow),
        MomentKind::Ended => (IconName::Square, t.text_muted),
        MomentKind::Back => (IconName::Repeat, t.orange),
        MomentKind::StepStarted | MomentKind::StepDone => match node.map(|node| &node.kind) {
            Some(NodeKind::RunTests { .. } | NodeKind::RunCommand { .. } | NodeKind::Build { .. }) => (IconName::SquareTerminal, hue),
            Some(kind) => (crate::flow_editor::node_card::kind_icon(kind), hue),
            None => (IconName::Braces, hue),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_agents::{Diff, ToolCall};
    use dove_flow::runs::{RunHead, Stamped, StartedBy};

    use super::*;

    fn test_record(events: Vec<Stamped>) -> RunRecord {
        RunRecord {
            head: RunHead {
                id: "run-live-1".into(),
                flow: dove_flow::FlowId::new("flow-1"),
                flow_name: "Skate Builder".into(),
                number: 1,
                asked: "create a skate game".into(),
                by: StartedBy::Task,
                try_run: false,
                session: None,
                started_at: 0,
                flow_file: String::new(),
                again_from: None,
            },
            events,
        }
    }

    #[test]
    fn format_metrics_combines_duration_and_spend() {
        assert_eq!(format_metrics(Some(18_000), 0.02), Some("18s · $0.02".to_owned()));
        assert_eq!(format_metrics(Some(18_000), 0.), Some("18s".to_owned()));
        assert_eq!(format_metrics(Some(100), 0.05), Some("$0.05".to_owned()));
        assert_eq!(format_metrics(None, 0.), None);
    }

    #[test]
    fn pick_active_node_prioritizes_needs_you_then_running_then_failed() {
        let steps = vec!["plan".into(), "code".into(), "test".into()];
        let mut states = HashMap::new();
        states.insert("plan".into(), NodeState::Done);
        states.insert("code".into(), NodeState::Running);
        assert_eq!(pick_active_node(&steps, &states).as_deref(), Some("code"));

        states.insert("test".into(), NodeState::NeedsYou);
        assert_eq!(pick_active_node(&steps, &states).as_deref(), Some("test"));

        states.clear();
        states.insert("plan".into(), NodeState::Done);
        states.insert("code".into(), NodeState::Failed("boom".into()));
        assert_eq!(pick_active_node(&steps, &states).as_deref(), Some("code"));
    }

    #[test]
    fn live_segments_extends_open_nodes_to_now() {
        let rec = test_record(vec![
            Stamped { t: 0, ev: Ev::Node { node: "plan".into(), mark: Mark::Running, detail: None } },
            Stamped { t: 4_000, ev: Ev::Node { node: "plan".into(), mark: Mark::Done, detail: None } },
            Stamped { t: 4_100, ev: Ev::Node { node: "code".into(), mark: Mark::Running, detail: None } },
        ]);
        let segs = live_segments(Some(&rec), &["code".into()], 10_000);
        assert_eq!(segs, vec![("plan".into(), 0, 4_000), ("code".into(), 4_100, 10_000)]);
    }

    #[test]
    fn summarize_tools_tracks_recent_calls_and_unique_edited_files() {
        let items = vec![
            Item::Tool(ToolCall {
                id: "1".into(),
                kind: ToolKind::Read,
                title: "Read index.html".into(),
                status: ToolStatus::Done,
                output: String::new(),
                locations: vec![PathBuf::from("index.html")],
                diff: None,
                duration: None,
                card: None,
                input: None,
                exit: None,
            }),
            Item::Tool(ToolCall {
                id: "2".into(),
                kind: ToolKind::Edit,
                title: "Edit src/physics.js".into(),
                status: ToolStatus::Done,
                output: String::new(),
                locations: vec![PathBuf::from("src/physics.js")],
                diff: Some(Diff { path: PathBuf::from("src/physics.js"), old_text: Some("a\n".into()), new_text: "a\nb\nc\n".into() }),
                duration: None,
                card: None,
                input: None,
                exit: None,
            }),
        ];
        let (rows, files) = summarize_tools(&items, 8);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].detail.as_deref(), Some("+2 −0"));
        assert_eq!(files, vec![PathBuf::from("src/physics.js")]);
    }

    fn empty_trigger_flow() -> (Flow, NodeId) {
        let mut flow = dove_flow::templates::template("blank").expect("blank template");
        let trig = flow.graph.nodes[0].id.clone();
        flow.graph.nodes.truncate(1);
        flow.graph.wires.clear();
        flow.swarms.clear();
        (flow, trig)
    }

    #[test]
    fn step_progress_separates_required_pipeline_from_on_demand_team_steps() {
        use dove_flow::model::{AgentNode, Ask, PortId, PortRef, ReportNode, Wire, WireId};
        let (mut flow, trig) = empty_trigger_flow();
        flow.graph.nodes.push(Node::new(
            NodeId::new("lead"),
            [200., 80.],
            NodeKind::TeamLead(AgentNode { role: "Lead engineer".into(), ..Default::default() }),
        ));
        flow.graph.nodes.push(Node::new(
            NodeId::new("report"),
            [560., 80.],
            NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always }),
        ));
        flow.graph.nodes.push(Node::new(
            NodeId::new("lead_ver"),
            [920., 360.],
            NodeKind::Agent(AgentNode { role: "Lead verifier".into(), ..Default::default() }),
        ));
        flow.graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig, port: PortId::new("then") },
            PortRef { node: NodeId::new("lead"), port: PortId::new("start") },
        ));
        flow.graph.wires.push(Wire::new(
            WireId::new("w2"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("lead"), port: PortId::new("then") },
            PortRef { node: NodeId::new("report"), port: PortId::new("report") },
        ));
        let mut wid = 3usize;
        for i in 1..=4 {
            let eng = format!("eng{i}");
            let ver = format!("ver{i}");
            flow.graph.nodes.push(Node::new(
                NodeId::new(&eng),
                [200., 280. * i as f32],
                NodeKind::Agent(AgentNode { role: format!("Engineer {i}"), ..Default::default() }),
            ));
            flow.graph.nodes.push(Node::new(
                NodeId::new(&ver),
                [560., 280. * i as f32],
                NodeKind::Agent(AgentNode { role: format!("Verifier {i}"), ..Default::default() }),
            ));
            let mut ask_w = Wire::new(
                WireId::new(format!("w{wid}")),
                WireKind::HandsWorkTo,
                PortRef { node: NodeId::new("lead"), port: PortId::new("hands") },
                PortRef { node: NodeId::new(&eng), port: PortId::new("task") },
            );
            ask_w.ask = Some(Ask::default());
            wid += 1;
            flow.graph.wires.push(ask_w);
            flow.graph.wires.push(Wire::new(
                WireId::new(format!("w{wid}")),
                WireKind::RunsNext,
                PortRef { node: NodeId::new(&eng), port: PortId::new("then") },
                PortRef { node: NodeId::new(&ver), port: PortId::new("start") },
            ));
            wid += 1;
            flow.graph.wires.push(Wire::new(
                WireId::new(format!("w{wid}")),
                WireKind::RunsNext,
                PortRef { node: NodeId::new(&ver), port: PortId::new("then") },
                PortRef { node: NodeId::new("lead_ver"), port: PortId::new("start") },
            ));
            wid += 1;
        }

        let steps = runs::steps_of(&flow);
        assert_eq!(steps.len(), 11);
        let mut states = HashMap::new();
        states.insert("lead".into(), NodeState::Done);
        states.insert("report".into(), NodeState::Done);
        for id in &steps {
            states.entry(id.clone()).or_insert(NodeState::Skipped);
        }
        let progress = step_progress(&flow, &steps, &states);
        assert_eq!(progress.main_total, 2);
        assert_eq!(progress.main_done, 2);
        assert_eq!(progress.team_total, 9);
        assert_eq!(progress.team_done, 0);
        assert_eq!(progress.label(), "2 of 2 done · 0 of 9 team");
    }

    #[test]
    fn step_progress_keeps_simple_format_when_no_on_demand_team_exists() {
        use dove_flow::model::{AgentNode, PortId, PortRef, ReportNode, Wire, WireId};
        let (mut flow, trig) = empty_trigger_flow();
        flow.graph.nodes.push(Node::new(
            NodeId::new("coder"),
            [200., 80.],
            NodeKind::Agent(AgentNode { role: "Coder".into(), ..Default::default() }),
        ));
        flow.graph.nodes.push(Node::new(
            NodeId::new("report"),
            [560., 80.],
            NodeKind::ReportToYou(ReportNode { chat: true, destinations: Vec::new(), when: ReportWhen::Always }),
        ));
        flow.graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig, port: PortId::new("then") },
            PortRef { node: NodeId::new("coder"), port: PortId::new("start") },
        ));
        flow.graph.wires.push(Wire::new(
            WireId::new("w2"),
            WireKind::RunsNext,
            PortRef { node: NodeId::new("coder"), port: PortId::new("then") },
            PortRef { node: NodeId::new("report"), port: PortId::new("report") },
        ));
        let steps = runs::steps_of(&flow);
        let states = HashMap::from([("coder".into(), NodeState::Done), ("report".into(), NodeState::Done)]);
        let progress = step_progress(&flow, &steps, &states);
        assert_eq!(progress.label(), "2 of 2 done");
    }

    #[test]
    fn inspect_node_details_covers_report_branch_tools_control_and_skipped_nodes() {
        use dove_flow::model::{AgentNode, Ask, Condition, Destination, PortId, PortRef, ReportContent, ReportNode, Wire, WireId};
        let (mut flow, trig) = empty_trigger_flow();
        let report_node = Node::new(
            NodeId::new("report"),
            [560., 80.],
            NodeKind::ReportToYou(ReportNode {
                chat: true,
                destinations: vec![Destination {
                    server: "slack".into(),
                    tool: "post".into(),
                    args: Default::default(),
                    content: ReportContent::default(),
                    enabled: true,
                    when: None,
                }],
                when: ReportWhen::Always,
            }),
        );
        let eng_node =
            Node::new(NodeId::new("eng"), [200., 360.], NodeKind::Agent(AgentNode { role: "Engineer".into(), ..Default::default() }));
        let branch_node = Node::new(NodeId::new("chk"), [360., 80.], NodeKind::Branch { condition: Condition::Passed });
        let test_node = Node::new(
            NodeId::new("tests"),
            [200., 80.],
            NodeKind::RunTests { title: "Tests".into(), filter: Some("flow".into()), command: Some("cargo test".into()) },
        );
        let wait_node = Node::new(NodeId::new("join"), [720., 80.], NodeKind::WaitForAll { inputs: 4 });
        let ask_node = Node::new(NodeId::new("ask"), [880., 80.], NodeKind::ask_me_first("Ship it?"));
        flow.graph.nodes.extend([
            report_node.clone(),
            eng_node.clone(),
            branch_node.clone(),
            test_node.clone(),
            wait_node.clone(),
            ask_node.clone(),
        ]);
        flow.graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig, port: PortId::new("then") },
            PortRef { node: NodeId::new("tests"), port: PortId::new("start") },
        ));
        flow.graph.wires.push(Wire::new(
            WireId::new("w2"),
            WireKind::Results,
            PortRef { node: NodeId::new("tests"), port: PortId::new("output") },
            PortRef { node: NodeId::new("report"), port: PortId::new("summary") },
        ));
        let mut ask_w = Wire::new(
            WireId::new("w3"),
            WireKind::HandsWorkTo,
            PortRef { node: NodeId::new("tests"), port: PortId::new("hands") },
            PortRef { node: NodeId::new("eng"), port: PortId::new("task") },
        );
        ask_w.ask = Some(Ask::default());
        flow.graph.wires.push(ask_w);

        let rec = test_record(vec![
            Stamped {
                t: 100,
                ev: Ev::Wire { wire: "w2".into(), label: "output".into(), text: "42 tests passed".into(), files: Vec::new() },
            },
            Stamped { t: 200, ev: Ev::Answered { node: "ask".into(), answer: "approved".into(), note: Some("looks good".into()) } },
            Stamped { t: 300, ev: Ev::End { outcome: Outcome::Success, cost: 0.12 } },
        ]);

        // 1. ReportToYou shows destinations, outcome, deliveries, and reported summary.
        let deliveries = vec![("Slack".into(), true, false, "posted to #builds".into())];
        let rep = inspect_node_details(
            &flow,
            "report",
            &report_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: Some(&rec),
                deliveries: &deliveries,
                lead_reply: Some("Final summary"),
                run_outcome: None,
            },
        );
        assert_eq!(rep.summary_heading.as_deref(), Some("Report delivered"));
        assert!(rep.rows.iter().any(|r| r.label == "Where" && r.value.contains("In the task's chat") && r.value.contains("Slack")));
        assert!(rep.rows.iter().any(|r| r.label == "Run outcome" && r.value == "Finished"));
        assert_eq!(rep.deliveries.len(), 1);
        assert_eq!(rep.output_text.as_deref(), Some("42 tests passed"));

        // 2. ReportToYou without incoming wire text falls back to lead's final reply.
        let rep_fallback = inspect_node_details(
            &flow,
            "report",
            &report_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: None,
                deliveries: &[],
                lead_reply: Some("Lead final answer"),
                run_outcome: Some(&RunOutcome::Success),
            },
        );
        assert_eq!(rep_fallback.output_text.as_deref(), Some("Lead final answer"));
        assert!(rep_fallback.rows.iter().any(|r| r.label == "Run outcome" && r.value == "Finished"));

        // 3. Skipped agent explains why it was skipped (explicit detail AND on-demand fallback).
        let skip_explicit = inspect_node_details(
            &flow,
            "eng",
            &eng_node,
            &InspectContext {
                state: &NodeState::Skipped,
                live_detail: Some("Lead engineer finished without delegating to ‘Engineer’."),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert_eq!(skip_explicit.skip_reason.as_deref(), Some("Lead engineer finished without delegating to ‘Engineer’."));
        let skip_fallback = inspect_node_details(
            &flow,
            "eng",
            &eng_node,
            &InspectContext {
                state: &NodeState::Skipped,
                live_detail: None,
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(skip_fallback.skip_reason.as_deref().unwrap_or_default().contains("on-demand"));

        // 4. Branch, RunTests, WaitForAll, AskMeFirst all produce structured rows.
        let br = inspect_node_details(
            &flow,
            "chk",
            &branch_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: Some("yes: all checks passed"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(br.rows.iter().any(|r| r.label == "Condition" && r.value == "passed"));
        assert!(br.rows.iter().any(|r| r.label == "Outcome" && r.value == "yes: all checks passed"));

        let tr = inspect_node_details(
            &flow,
            "tests",
            &test_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: Some("42 passed"),
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(tr.rows.iter().any(|r| r.label == "Command" && r.value == "cargo test"));
        assert!(tr.rows.iter().any(|r| r.label == "Filter" && r.value == "flow"));
        assert_eq!(tr.output_text.as_deref(), Some("42 tests passed"));

        let jr = inspect_node_details(
            &flow,
            "join",
            &wait_node,
            &InspectContext {
                state: &NodeState::Waiting,
                live_detail: Some("2 of 4 arrived"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(jr.rows.iter().any(|r| r.label == "Waiting for" && r.value == "4 branches"));
        assert!(jr.rows.iter().any(|r| r.label == "Progress" && r.value == "2 of 4 arrived"));

        let ar = inspect_node_details(
            &flow,
            "ask",
            &ask_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(ar.rows.iter().any(|r| r.label == "Question" && r.value == "Ship it?"));
        assert!(ar.rows.iter().any(|r| r.label == "Your answer" && r.value == "approved"));
        assert!(ar.rows.iter().any(|r| r.label == "Note" && r.value == "looks good"));
    }

    #[test]
    fn inspect_node_details_handles_passed_wire_judge_reason_stale_ask_skipped_report_and_waiting_agents() {
        use dove_flow::model::{AgentNode, Condition, Destination, PortId, PortRef, ReportContent, ReportNode, Wire, WireId};
        let (mut flow, trig) = empty_trigger_flow();
        let test_node =
            Node::new(NodeId::new("tests"), [200., 80.], NodeKind::RunTests { title: "Tests".into(), filter: None, command: None });
        let branch_node = Node::new(
            NodeId::new("chk"),
            [360., 80.],
            NodeKind::Branch { condition: Condition::Judge { question: "Ready?".into(), model: String::new() } },
        );
        let ask_node = Node::new(NodeId::new("ask"), [520., 80.], NodeKind::ask_me_first("Deploy?"));
        let report_node = Node::new(
            NodeId::new("report"),
            [680., 80.],
            NodeKind::ReportToYou(ReportNode {
                chat: true,
                destinations: vec![Destination {
                    server: "slack".into(),
                    tool: "post".into(),
                    args: Default::default(),
                    content: ReportContent::default(),
                    enabled: true,
                    when: None,
                }],
                when: ReportWhen::OnSuccess,
            }),
        );
        let join_agent = Node::new(
            NodeId::new("join_ag"),
            [680., 280.],
            NodeKind::Agent(AgentNode { role: "Lead verifier".into(), ..Default::default() }),
        );
        let commit_node = Node::new(NodeId::new("commit"), [680., 440.], NodeKind::Commit { message: CommitMessage::Written, push: false });
        flow.graph.nodes.extend([
            test_node.clone(),
            branch_node.clone(),
            ask_node.clone(),
            report_node.clone(),
            join_agent.clone(),
            commit_node.clone(),
        ]);
        flow.graph.wires.extend([
            Wire::new(
                WireId::new("w_out"),
                WireKind::Results,
                PortRef { node: NodeId::new("tests"), port: PortId::new("output") },
                PortRef { node: NodeId::new("report"), port: PortId::new("results") },
            ),
            Wire::new(
                WireId::new("w_pass"),
                WireKind::Results,
                PortRef { node: NodeId::new("tests"), port: PortId::new("passed") },
                PortRef { node: NodeId::new("chk"), port: PortId::new("value") },
            ),
            Wire::new(
                WireId::new("w_commit"),
                WireKind::Results,
                PortRef { node: NodeId::new("commit"), port: PortId::new("output") },
                PortRef { node: NodeId::new("report"), port: PortId::new("results") },
            ),
            Wire::new(
                WireId::new("w_res_ask"),
                WireKind::Results,
                PortRef { node: trig.clone(), port: PortId::new("task") },
                PortRef { node: NodeId::new("join_ag"), port: PortId::new("inputs") },
            ),
        ]);

        let rec = test_record(vec![
            Stamped {
                t: 10,
                ev: Ev::Wire { wire: "w_out".into(), label: "output".into(), text: "14 tests pass".into(), files: Vec::new() },
            },
            Stamped { t: 20, ev: Ev::Wire { wire: "w_pass".into(), label: "passed".into(), text: "yes".into(), files: Vec::new() } },
            Stamped { t: 30, ev: Ev::Node { node: "chk".into(), mark: Mark::Done, detail: Some("no: missing docs".into()) } },
            Stamped { t: 40, ev: Ev::Answered { node: "ask".into(), answer: "change".into(), note: Some("add tests".into()) } },
            Stamped {
                t: 50,
                ev: Ev::AskedYou {
                    node: "ask".into(),
                    question: "Deploy?".into(),
                    approval: String::new(),
                    shows: Vec::new(),
                    back_to: Vec::new(),
                    next: None,
                    answers: Default::default(),
                    choices: Vec::new(),
                    wait_mins: None,
                },
            },
            Stamped {
                t: 60,
                ev: Ev::Wire { wire: "w_commit".into(), label: "output".into(), text: "abc1234 feat: ship".into(), files: Vec::new() },
            },
        ]);

        // 1. RunTests must show `output` ("14 tests pass"), NOT the later `passed` wire ("yes").
        let tr = inspect_node_details(
            &flow,
            "tests",
            &test_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert_eq!(tr.output_text.as_deref(), Some("14 tests pass"));

        // 2. Branch (Judge) preserves richer record reason over brief live `"no"`.
        let br = inspect_node_details(
            &flow,
            "chk",
            &branch_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: Some("no"),
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(br.rows.iter().any(|r| r.label == "Outcome" && r.value == "no: missing docs"));

        // 3. AskMeFirst in NeedsYou after "Change…" must NOT display the previous round's answer.
        let ask = inspect_node_details(
            &flow,
            "ask",
            &ask_node,
            &InspectContext {
                state: &NodeState::NeedsYou,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(ask.rows.iter().all(|r| r.label != "Your answer"));
        assert!(ask.rows.iter().any(|r| r.label == "Status"));

        // 4. Skipped ReportToYou must NOT leak deliveries or Reported summary or duplicate skip_reason into Status.
        let deliveries = vec![("Slack".into(), true, false, "posted".into())];
        let sk_rep = inspect_node_details(
            &flow,
            "report",
            &report_node,
            &InspectContext {
                state: &NodeState::Skipped,
                live_detail: Some("not reported: the run failed"),
                record: Some(&rec),
                deliveries: &deliveries,
                lead_reply: Some("Lead text"),
                run_outcome: None,
            },
        );
        assert!(sk_rep.deliveries.is_empty());
        assert!(sk_rep.output_text.is_none());
        assert!(sk_rep.rows.iter().all(|r| r.label != "Status"));
        assert_eq!(sk_rep.skip_reason.as_deref(), Some("not reported: the run failed"));

        // 5. Waiting agent surfaces its arrival detail, Commit surfaces output, Trigger shows request.
        let wait_ag = inspect_node_details(
            &flow,
            "join_ag",
            &join_agent,
            &InspectContext {
                state: &NodeState::Waiting,
                live_detail: Some("2 of 4 arrived"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(wait_ag.rows.iter().any(|r| r.label == "Status" && r.value == "2 of 4 arrived"));

        let cm = inspect_node_details(
            &flow,
            "commit",
            &commit_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert_eq!(cm.output_text.as_deref(), Some("abc1234 feat: ship"));

        let trig_details = inspect_node_details(
            &flow,
            trig.as_str(),
            &flow.graph.nodes[0],
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert_eq!(trig_details.summary_heading.as_deref(), Some("Trigger"));
        assert_eq!(trig_details.output_text.as_deref(), Some("create a skate game"));

        // 6. main_pipeline_nodes excludes non-activating Results targets and always includes top-level ReportToYou.
        let main = main_pipeline_nodes(&flow);
        assert!(main.contains("report"), "top-level ReportToYou always belongs to main pipeline");
        assert!(!main.contains("join_ag"), "non-activating Results wire must not pull agent into main pipeline");

        // 7. Re-running Branch while Running in loop round 2 must not leak round 1's wire outcome.
        let br_running = inspect_node_details(
            &flow,
            "chk",
            &branch_node,
            &InspectContext {
                state: &NodeState::Running,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(
            br_running.rows.iter().all(|r| r.label != "Outcome"),
            "running Branch must not show prior round outcome: {:?}",
            br_running.rows
        );

        // 8. Re-running tool nodes while Running in loop round 2 must not leak round 1's wire output.
        let cm_running = inspect_node_details(
            &flow,
            "commit",
            &commit_node,
            &InspectContext {
                state: &NodeState::Running,
                live_detail: None,
                record: Some(&rec),
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(cm_running.output_text.is_none(), "running Commit must not show prior round output: {:?}", cm_running.output_text);

        // 9. ReportToYou with chat=false and disabled destinations neither claims chat nor attaches deliveries.
        let quiet_report = Node::new(
            NodeId::new("quiet_rep"),
            [0., 0.],
            NodeKind::ReportToYou(ReportNode {
                chat: false,
                destinations: vec![Destination {
                    server: "slack".into(),
                    tool: "post".into(),
                    args: Default::default(),
                    content: ReportContent::Summary,
                    enabled: false,
                    when: None,
                }],
                when: ReportWhen::Always,
            }),
        );
        let sample_delivery = ("slack".to_owned(), true, false, "sent".to_owned());
        let quiet_details = inspect_node_details(
            &flow,
            "quiet_rep",
            &quiet_report,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: None,
                deliveries: &[sample_delivery],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(quiet_details.rows.iter().any(|r| r.label == "Where" && r.value == "No destination enabled"));
        assert!(quiet_details.deliveries.is_empty());
    }

    #[test]
    fn step_progress_active_label_and_swarm_on_demand_and_extra_non_agent_details() {
        use dove_flow::model::{AgentNode, Ask, Condition, Graph, PortId, PortRef, Swarm, SwarmId, Wire, WireId};

        // StepProgress::label when active > 1 and team_total > 0.
        let p = StepProgress { main_ids: HashSet::new(), main_done: 1, main_total: 2, team_done: 1, team_total: 9, active: 2 };
        assert_eq!(p.label(), "2 active · 1/2 · 1/9 team");

        // is_on_demand_agent traverses into swarm subgraphs (`swarm/member`).
        let (mut flow, _trig) = empty_trigger_flow();
        let lead = Node::new(NodeId::new("lead"), [80., 80.], NodeKind::TeamLead(AgentNode { role: "Lead".into(), ..Default::default() }));
        let helper =
            Node::new(NodeId::new("helper"), [320., 80.], NodeKind::Agent(AgentNode { role: "Helper".into(), ..Default::default() }));
        let swarm_in = Node::new(NodeId::new("sin"), [0., 80.], NodeKind::SwarmInput);
        let mut ask = Wire::new(
            WireId::new("sw_ask"),
            WireKind::HandsWorkTo,
            PortRef { node: NodeId::new("lead"), port: PortId::new("hands") },
            PortRef { node: NodeId::new("helper"), port: PortId::new("task") },
        );
        ask.ask = Some(Ask::default());
        let sw_graph = Graph {
            nodes: vec![swarm_in, lead.clone(), helper.clone()],
            wires: vec![
                Wire::new(
                    WireId::new("sw_start"),
                    WireKind::RunsNext,
                    PortRef { node: NodeId::new("sin"), port: PortId::new("then") },
                    PortRef { node: NodeId::new("lead"), port: PortId::new("start") },
                ),
                ask,
            ],
            comments: Vec::new(),
        };
        flow.swarms.insert(
            SwarmId::new("team"),
            Swarm { name: "Team".into(), graph: sw_graph, members_get_request: false, questions: None, spend: None },
        );
        flow.graph.nodes.push(Node::new(NodeId::new("sw"), [200., 80.], NodeKind::Swarm { swarm: SwarmId::new("team") }));
        assert!(!is_on_demand_agent(&flow, "sw/lead", &lead));
        assert!(is_on_demand_agent(&flow, "sw/helper", &helper));

        // Non-agent inspector details for RunCommand, Build, OpenPullRequest, McpTool, Parallel, LoopUntil.
        let cmd_node = Node::new(
            NodeId::new("cmd"),
            [0., 0.],
            NodeKind::RunCommand { title: "Cmd".into(), command: "cargo check".into(), timeout_secs: Some(30) },
        );
        let build_node = Node::new(NodeId::new("bld"), [0., 0.], NodeKind::Build { title: "Build".into(), check_only: true });
        let pr_node = Node::new(NodeId::new("pr"), [0., 0.], NodeKind::OpenPullRequest { title: String::new(), draft: true });
        let mcp_node = Node::new(
            NodeId::new("mcp"),
            [0., 0.],
            NodeKind::McpTool { title: "MCP".into(), server: "github".into(), tool: "list_issues".into(), args: Default::default() },
        );
        let par_node = Node::new(NodeId::new("par"), [0., 0.], NodeKind::Parallel { lanes: 3 });
        let loop_node = Node::new(
            NodeId::new("lp"),
            [0., 0.],
            NodeKind::LoopUntil { condition: Condition::Contains { text: "PASS".into() }, max_rounds: 3 },
        );

        let cmd_d = inspect_node_details(
            &flow,
            "cmd",
            &cmd_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: Some("ok"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(cmd_d.rows.iter().any(|r| r.label == "Command" && r.value == "cargo check"));
        assert!(cmd_d.rows.iter().any(|r| r.label == "Timeout" && r.value == "30s"));

        let bld_d = inspect_node_details(
            &flow,
            "bld",
            &build_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(bld_d.rows.iter().any(|r| r.label == "Mode" && r.value == "Check only"));

        let pr_d = inspect_node_details(
            &flow,
            "pr",
            &pr_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(pr_d.rows.iter().any(|r| r.label == "Title" && r.value == "Title from changes"));
        assert!(pr_d.rows.iter().any(|r| r.label == "Draft" && r.value == "Yes"));

        let mcp_d = inspect_node_details(
            &flow,
            "mcp",
            &mcp_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: None,
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(mcp_d.rows.iter().any(|r| r.label == "Server" && r.value == "GitHub"));
        assert!(mcp_d.rows.iter().any(|r| r.label == "Tool" && r.value == "list_issues"));

        let par_d = inspect_node_details(
            &flow,
            "par",
            &par_node,
            &InspectContext {
                state: &NodeState::Done,
                live_detail: Some("3 started"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(par_d.rows.iter().any(|r| r.label == "Lanes" && r.value == "3 at once"));

        let lp_d = inspect_node_details(
            &flow,
            "lp",
            &loop_node,
            &InspectContext {
                state: &NodeState::Running,
                live_detail: Some("round 2 of 3"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(lp_d.rows.iter().any(|r| r.label == "Max rounds" && r.value == "3"));
        assert!(lp_d.rows.iter().any(|r| r.label == "Progress" && r.value == "round 2 of 3"));

        // Failed node with matching detail must not duplicate the failure banner message in a Status/Result row.
        let failed_cmd = inspect_node_details(
            &flow,
            "cmd",
            &cmd_node,
            &InspectContext {
                state: &NodeState::Failed("exit code 1".into()),
                live_detail: Some("exit code 1"),
                record: None,
                deliveries: &[],
                lead_reply: None,
                run_outcome: None,
            },
        );
        assert!(
            !failed_cmd.rows.iter().any(|r| r.label == "Result" && r.value == "exit code 1"),
            "failed tool node must not duplicate banner text in Result row: {:?}",
            failed_cmd.rows
        );
    }

    #[test]
    fn live_run_ignores_different_run_id_on_same_session_and_flow_switch() {
        use dove_agents::{ChosenBy, Event, FlowEvent, Usage};

        let mut session = crate::agents::tests::session_in("/work/demo");
        let mk_sub = |name: &str, node: &str, status: Status| Subagent {
            id: name.into(),
            name: name.to_owned(),
            task: format!("{name} work"),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: Some(format!("{name} busy")),
            parent: None,
            agent: None,
            node: Some(node.into()),
            isolated: false,
            ran_ms: None,
        };

        // Run #1 runs and finishes cleanly.
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "flow-1".into(),
                    name: "Skate Builder".into(),
                    rev: 1,
                    chosen_by: ChosenBy::Project,
                    file: "".into(),
                }),
                Event::Status(Status::Working),
                Event::Flow(FlowEvent::RunStarted { run: "run-1".into(), trigger: "trig".into(), at: 100, budget_usd: None }),
                Event::Flow(FlowEvent::Copy {
                    run: "run-1".into(),
                    node: "coder".into(),
                    agent: "Coder".into(),
                    state: NodeState::Running,
                }),
                Event::Subagents(vec![mk_sub("Coder", "coder", Status::Working)]),
            ],
        );
        assert!(matching_live_run(&session, "run-1").is_some());
        assert_eq!(watched_worker_for(&session, "run-1", Some("coder")).as_deref(), Some("Coder"));

        // Run #1 finishes; Run #2 starts on the SAME session with budget pause & a new worker.
        let rec1 = test_record(vec![
            Stamped { t: 0, ev: Ev::Node { node: "coder".into(), mark: Mark::Running, detail: None } },
            Stamped { t: 12_000, ev: Ev::Node { node: "coder".into(), mark: Mark::Done, detail: None } },
            Stamped { t: 12_000, ev: Ev::End { outcome: Outcome::Success, cost: 0.25 } },
        ]);
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::RunFinished {
                    run: "run-1".into(),
                    outcome: RunOutcome::Success,
                    cost_usd: 0.25,
                    duration_ms: 12_000,
                    files: None,
                }),
                Event::Flow(FlowEvent::RunStarted { run: "run-2".into(), trigger: "trig".into(), at: 200, budget_usd: Some(2.0) }),
                Event::Flow(FlowEvent::Copy {
                    run: "run-2".into(),
                    node: "coder".into(),
                    agent: "Coder-2".into(),
                    state: NodeState::Running,
                }),
                Event::Flow(FlowEvent::Budget { run: "run-2".into(), total_usd: 2.10, limit_usd: 2.0, state: BudgetState::Paused }),
                Event::Subagents(vec![mk_sub("Coder", "coder", Status::Done), mk_sub("Coder-2", "coder", Status::Working)]),
            ],
        );

        // LiveRun opened for Run #1 must NOT match Run #2 or attach to Run #2's worker!
        assert!(matching_run(&session, "run-1").is_none());
        assert!(matching_live_run(&session, "run-1").is_none());
        assert_eq!(watched_worker_for(&session, "run-1", Some("coder")), None);

        // Header snapshot for Run #1 falls back cleanly to Run #1's finished record, NOT Run #2's live pause/spend.
        let snap = header_snapshot(&session, "run-1", None, Some(&rec1), Instant::now());
        assert!(!snap.live);
        assert!(!snap.paused);
        assert!(!snap.needs_you);
        assert_eq!(snap.outcome, Some(RunOutcome::Success));
        assert_eq!(snap.elapsed, Duration::from_secs(12));
        assert!((snap.cost_usd - 0.25).abs() < 1e-6);

        // LiveRun opened for Run #2 DOES match Run #2 and ONLY watches Run #2's Coder-2.
        assert!(matching_live_run(&session, "run-2").is_some());
        assert_eq!(watched_worker_for(&session, "run-2", Some("coder")).as_deref(), Some("Coder-2"));

        // Switching flows via SetFlow (Loaded rev 2 / different flow) also detaches Run #2 cleanly.
        crate::agents::tests::apply(
            &mut session,
            vec![Event::Flow(FlowEvent::Loaded {
                flow: "flow-other".into(),
                name: "Other".into(),
                rev: 1,
                chosen_by: ChosenBy::Chat,
                file: "".into(),
            })],
        );
        assert!(matching_run(&session, "run-2").is_none());
        assert!(matching_live_run(&session, "run-2").is_none());
        assert_eq!(watched_worker_for(&session, "run-2", Some("coder")), None);
    }

    #[test]
    fn build_live_overlay_does_not_leak_prior_run_subagent_activity() {
        use dove_agents::{ChosenBy, Event, FlowEvent, Usage};

        let (mut flow, trig) = empty_trigger_flow();
        let coder = NodeId::new("coder");
        flow.graph.nodes.push(Node {
            id: coder.clone(),
            at: [200., 0.],
            kind: NodeKind::Agent(dove_flow::AgentNode::default()),
            name: "Coder".into(),
            color: None,
            off: false,
        });
        let _ = trig;

        let mut session = crate::agents::tests::session_in("/work/demo");
        crate::agents::tests::apply(
            &mut session,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "f".into(),
                    name: "F".into(),
                    rev: 1,
                    chosen_by: ChosenBy::Project,
                    file: "".into(),
                }),
                Event::Flow(FlowEvent::RunStarted { run: "r2".into(), trigger: "trig".into(), at: 200, budget_usd: None }),
                Event::Flow(FlowEvent::Node { run: "r2".into(), node: "coder".into(), state: NodeState::Running, detail: None }),
                // Prior Run #1 subagent on node "coder" is NOT in run r2's `agents`.
                Event::Subagents(vec![Subagent {
                    id: "Coder-old".into(),
                    name: "Coder-old".into(),
                    task: "old task".into(),
                    status: Status::Done,
                    usage: Usage::default(),
                    role: None,
                    model: None,
                    activity: Some("Stale Run 1 activity".into()),
                    parent: None,
                    agent: None,
                    node: Some("coder".into()),
                    isolated: false,
                    ran_ms: None,
                }]),
            ],
        );
        let run2 = session.flow().unwrap().run.as_ref().unwrap();
        let overlay = build_live_overlay(run2, &flow, None, session.subagents(), &HashMap::new(), None, None, Instant::now());
        assert_ne!(
            overlay.nodes.get("coder").and_then(|n| n.activity.as_deref()),
            Some("Stale Run 1 activity"),
            "Run #2 overlay must not display Run #1 subagent activity"
        );
    }

    #[test]
    fn live_run_entity_detaches_when_session_starts_second_run() {
        use dove_agents::{ChosenBy, Event, FlowEvent, Usage};
        use dove_flow::model::{PortId, PortRef, Wire, WireId};

        let (mut flow, trig) = empty_trigger_flow();
        flow.id = dove_flow::FlowId::new("flow-live-test");
        flow.graph.nodes.push(Node {
            id: NodeId::new("coder"),
            at: [200., 0.],
            kind: NodeKind::Agent(dove_flow::AgentNode::default()),
            name: "Coder".into(),
            color: None,
            off: false,
        });
        flow.graph.wires.push(Wire::new(
            WireId::new("w1"),
            WireKind::RunsNext,
            PortRef { node: trig.clone(), port: PortId::new("then") },
            PortRef { node: NodeId::new("coder"), port: PortId::new("start") },
        ));
        let flow_json = dove_flow::to_json(&flow);
        let mk_sub = |name: &str, status: Status| Subagent {
            id: name.into(),
            name: name.to_owned(),
            task: "code".into(),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: None,
            node: Some("coder".into()),
            isolated: false,
            ran_ms: None,
        };

        let cx = gpui_test::TestAppContext::single();
        let (handle, session, live_view) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            let session = cx.new(|_| crate::agents::tests::session_in("/work/demo"));
            crate::agents::tests::install_store_with(vec![session.clone()], cx);
            crate::agents::tests::feed(
                &session,
                vec![
                    Event::Flow(FlowEvent::Loaded {
                        flow: "flow-live-test".into(),
                        name: "Test".into(),
                        rev: 1,
                        chosen_by: ChosenBy::Project,
                        file: flow_json.into(),
                    }),
                    Event::Status(Status::Working),
                    Event::Flow(FlowEvent::RunStarted { run: "run-1".into(), trigger: trig.as_str().into(), at: 100, budget_usd: None }),
                    Event::Flow(FlowEvent::Copy {
                        run: "run-1".into(),
                        node: "coder".into(),
                        agent: "Coder-1".into(),
                        state: NodeState::Running,
                    }),
                    Event::Flow(FlowEvent::Node { run: "run-1".into(), node: "coder".into(), state: NodeState::Running, detail: None }),
                    Event::Subagents(vec![mk_sub("Coder-1", Status::Working)]),
                ],
                cx,
            );
            let mut view = None;
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(1200.), px(800.))))),
                ..Default::default()
            };
            let handle = cx
                .open_window(options, |window, cx| {
                    let lv = cx.new(|cx| LiveRun::new(session.clone(), "run-1".to_owned(), Some(flow.clone()), window, cx));
                    view = Some(lv.clone());
                    cx.new(|cx| gpui_kit::component::Root::new(lv, window, cx))
                })
                .expect("test window opens");
            (handle, session, view.expect("LiveRun created"))
        });

        let mut vcx = gpui_test::VisualTestContext::from_window(handle.into(), &cx);
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            assert!(live_view.read(cx).is_live(cx));
            assert_eq!(live_view.read(cx).watched_worker.as_ref().map(|(n, ..)| n.as_ref()), Some("Coder-1"));

            // Session finishes Run #1 and immediately starts Run #2 with a new worker.
            crate::agents::tests::feed(
                &session,
                vec![
                    Event::Flow(FlowEvent::RunFinished {
                        run: "run-1".into(),
                        outcome: RunOutcome::Success,
                        cost_usd: 0.15,
                        duration_ms: 5_000,
                        files: None,
                    }),
                    Event::Flow(FlowEvent::RunStarted { run: "run-2".into(), trigger: trig.as_str().into(), at: 200, budget_usd: None }),
                    Event::Flow(FlowEvent::Copy {
                        run: "run-2".into(),
                        node: "coder".into(),
                        agent: "Coder-2".into(),
                        state: NodeState::Running,
                    }),
                    Event::Flow(FlowEvent::Node { run: "run-2".into(), node: "coder".into(), state: NodeState::Running, detail: None }),
                    Event::Subagents(vec![mk_sub("Coder-1", Status::Done), mk_sub("Coder-2", Status::Working)]),
                ],
                cx,
            );
        });
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let _ = window.draw(cx);
            let lv = live_view.read(cx);
            assert!(!lv.is_live(cx), "Run #1 LiveRun must not treat Run #2 as live");
            assert!(lv.watched_worker.is_none(), "Run #1 LiveRun must not watch Run #2's worker");
            assert!(lv._ticker.is_none(), "detached LiveRun must stop ticking");
        });
    }
}
