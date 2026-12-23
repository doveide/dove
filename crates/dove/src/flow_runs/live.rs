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
    Flow, Node, NodeId, NodeKind,
    runs::{self, Ev, Mark, Moment, MomentKind, RunRecord},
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
    agents::{AgentSession, RunView, clock, usd},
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

/// Human-friendly one-line live activity for a node on the canvas & left panel.
fn node_live_activity(
    node: &Node,
    path: &str,
    state: &NodeState,
    detail: Option<&str>,
    copies: &[(Arc<str>, NodeState)],
    subagents: &[Subagent],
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
            .filter(|s| s.node.as_deref() == Some(path) && matches!(s.status, Status::Working | Status::NeedsYou))
            .collect();
        if active_subs.len() > 1 {
            if let Some(act) = active_subs.iter().find_map(|s| s.activity.as_deref()).filter(|a| !a.is_empty() && *a != "yield") {
                return Some(format!("{} copies · {act}", active_subs.len()));
            }
            return Some(format!("{} copies working", active_subs.len()));
        }
        if let Some(sub) = active_subs.first().copied().or_else(|| subagents.iter().rev().find(|s| s.node.as_deref() == Some(path))) {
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

/// Build the rich live [`RunOverlay`] combining in-memory [`RunView`] state,
/// persisted [`RunRecord`] wire payloads/timings, and live [`Subagent`] activity.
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
            subagents,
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
            .and_then(|fv| fv.flow.clone())
            .or_else(|| super::record(&run_id, cx).and_then(|r| r.flow()).map(Arc::new))
            .or_else(|| fallback_flow.map(Arc::new))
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
            fed: None,
            organized: None,
            _ticker: None,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this.ensure_ticker(cx);
        this
    }

    fn is_live(&self, cx: &App) -> bool {
        self.session.read(cx).flow().and_then(|f| f.run.as_ref()).is_some_and(|run| run.live())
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
        }

        let (changes, overlay, states_map, is_live) = {
            let session = self.session.read(cx);
            let Some(fv) = session.flow() else { return };
            let Some(run) = fv.run.as_ref() else { return };
            let is_live = run.live();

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

            let session_act = live_session_activity(session);
            let needs_title = session.approvals().next().map(|a| a.title.clone());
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
            (fv.changes, overlay, states, is_live)
        };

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
        }
        cx.notify();
    }

    /// Watch the currently inspected subagent's own transcript so its tool calls and
    /// edits stream live into the inspector.
    fn sync_watched_worker(&mut self, cx: &mut Context<Self>) {
        let wanted: Option<Arc<str>> = self.selected_node.as_deref().and_then(|path| {
            let session = self.session.read(cx);
            session
                .subagents()
                .iter()
                .rev()
                .find(|s| s.node.as_deref() == Some(path) && matches!(s.status, Status::Working | Status::NeedsYou))
                .or_else(|| session.subagents().iter().rev().find(|s| s.node.as_deref() == Some(path)))
                .map(|s| Arc::<str>::from(s.name.as_str()))
        });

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
        self.session.update(cx, |session, cx| session.cancel(cx));
    }

    fn continue_budget(&self, limit: f64, cx: &mut Context<Self>) {
        let Some(run) = self.session.read(cx).flow().and_then(|f| f.run.as_ref()).map(|r| r.id.clone()) else { return };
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
        let live = session.flow().and_then(|f| f.run.as_ref()).is_some_and(RunView::live);
        let sub_state = if live {
            if session.needs_you() { "waiting on you" } else { "running live" }
        } else {
            match session.flow().and_then(|f| f.run.as_ref()).and_then(|r| r.finished.as_ref()).map(|f| &f.outcome) {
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
        let run = session.flow().and_then(|f| f.run.as_ref());
        let live = run.is_some_and(RunView::live);
        let needs_you = live && session.needs_you();
        let paused = live && run.is_some_and(|r| r.budget == BudgetState::Paused);
        let elapsed = run.map(|r| clock(r.elapsed(Instant::now()))).unwrap_or_else(|| "0s".to_owned());
        let cost = run.map(|r| r.spent_usd).unwrap_or(0.);
        let limit = run.and_then(|r| r.limit_usd);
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
            match run.and_then(|r| r.finished.as_ref()).map(|f| &f.outcome) {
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
        let run = session.flow().and_then(|f| f.run.as_ref());
        let steps = runs::steps_of(&self.flow);
        let now = Instant::now();
        let session_act = live_session_activity(session);
        let needs_title = session.approvals().next().map(|a| a.title.clone());

        let mut done_count = 0usize;
        let mut active_count = 0usize;
        let step_rows: Vec<(String, String, NodeState, Option<String>, Option<String>)> = steps
            .iter()
            .map(|id| {
                let node_run = run.and_then(|r| r.nodes.get(id.as_str()));
                let state = node_run.map(|n| n.state.clone()).unwrap_or(NodeState::Queued);
                if matches!(state, NodeState::Done) {
                    done_count += 1;
                }
                if matches!(state, NodeState::Running | NodeState::NeedsYou | NodeState::Waiting) {
                    active_count += 1;
                }
                let node = super::find(Some(&self.flow), id);
                let title = node.map(|n| dove_flow::validate::node_title(n, &self.flow.swarms)).unwrap_or_else(|| id.clone());
                let activity = node.and_then(|n| {
                    node_live_activity(
                        n,
                        id,
                        &state,
                        node_run.and_then(|nr| nr.detail.as_deref()),
                        node_run.map(|nr| nr.copies.as_slice()).unwrap_or(&[]),
                        session.subagents(),
                        session_act.as_deref(),
                        needs_title.as_deref(),
                    )
                });
                let is_active = matches!(state, NodeState::Running | NodeState::Waiting | NodeState::NeedsYou);
                let live_ms = self
                    .node_times
                    .get(id.as_str())
                    .map(|(s, e)| e.unwrap_or(now).saturating_duration_since(*s).as_millis() as u64)
                    .filter(|ms| *ms >= 500);
                let rec_ms = record
                    .and_then(|r| r.steps().into_iter().find(|s| s.node == *id))
                    .map(|s| s.to.saturating_sub(s.from))
                    .filter(|ms| *ms >= 500);
                let elapsed_ms = if is_active { live_ms.or(rec_ms) } else { rec_ms.or(live_ms) };
                let spend = node_run.map(|n| n.spend_usd).unwrap_or(0.);
                let metrics = format_metrics(elapsed_ms, spend);
                (id.clone(), title, state, activity, metrics)
            })
            .collect();

        let total = steps.len().max(1);
        let progress_label = if active_count > 1 {
            format!("{active_count} active · {done_count} of {}", steps.len())
        } else {
            format!("{done_count} of {} done", steps.len())
        };

        // Segmented step bar.
        let bar = h_flex().w_full().h(px(4.)).gap(px(2.)).children(step_rows.iter().map(|(id, _, state, _, _)| {
            let hue = node_hue(Some(&self.flow), id, t);
            let color = match state {
                NodeState::Done => t.green,
                NodeState::Running => hue,
                NodeState::NeedsYou | NodeState::Waiting => t.yellow,
                NodeState::Failed(_) => t.red,
                NodeState::Idle | NodeState::Queued | NodeState::Skipped => t.surface_active,
            };
            div().flex_1().h_full().rounded(px(2.)).bg(color)
        }));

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

        let _ = total;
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
        let run = session.flow().and_then(|f| f.run.as_ref());
        let live = run.is_some_and(RunView::live);
        let now = Instant::now();
        let elapsed_ms = run.map(|r| r.elapsed(now).as_millis() as u64).or_else(|| record.map(RunRecord::took_ms)).unwrap_or(0).max(1);
        let running_nodes: Vec<String> = run
            .map(|r| r.nodes.iter().filter(|(_, nr)| matches!(nr.state, NodeState::Running)).map(|(id, _)| id.to_string()).collect())
            .unwrap_or_default();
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
            let summary = format!("Finished in {} · {}", runs::took(elapsed_ms, false), runs::money(run.map_or(0., |r| r.spent_usd)));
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
        let run = session_ref.flow().and_then(|f| f.run.as_ref());
        let node = super::find(Some(&self.flow), &node_path);
        let title = node.map(|n| dove_flow::validate::node_title(n, &self.flow.swarms)).unwrap_or_else(|| node_path.clone());
        let color = node.map(|n| hue(geometry::node_color(n), t)).unwrap_or(t.text_muted);
        let icon = node.map(node_icon).unwrap_or(IconName::Sparkles);

        let node_run = run.and_then(|r| r.nodes.get(node_path.as_str()));
        let state = node_run.map(|n| n.state.clone()).unwrap_or(NodeState::Queued);
        let copies = node_run.map(|n| n.copies.clone()).unwrap_or_default();

        let sub = session_ref
            .subagents()
            .iter()
            .rev()
            .find(|s| s.node.as_deref() == Some(node_path.as_str()) && matches!(s.status, Status::Working | Status::NeedsYou))
            .or_else(|| session_ref.subagents().iter().rev().find(|s| s.node.as_deref() == Some(node_path.as_str())))
            .cloned();

        let selector =
            sub.as_ref().and_then(|s| s.model.as_deref().map(str::to_owned)).or_else(|| node.and_then(|n| models::node_model(&n.kind)));
        let (model_label, model_logo) = selector.as_deref().map(models::label).unwrap_or_default();

        let now = Instant::now();
        let elapsed_ms = self
            .node_times
            .get(node_path.as_str())
            .map(|(s, e)| e.unwrap_or(now).saturating_duration_since(*s).as_millis() as u64)
            .or_else(|| {
                record
                    .and_then(|r| r.steps().into_iter().find(|s| s.node == node_path))
                    .map(|s| s.to.saturating_sub(s.from))
                    .filter(|ms| *ms > 0)
            });
        let spend = node_run.map(|n| n.spend_usd).unwrap_or(0.);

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
                .or_else(|| node.is_some_and(|n| matches!(n.kind, NodeKind::TeamLead(_))).then_some(session_ref));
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
        let all_approvals: Vec<Approval> = session_ref.approvals().cloned().collect();
        let bus_messages: Vec<_> = if let Some(sub) = &sub {
            session_ref
                .messages()
                .iter()
                .filter(|m| m.kind != MessageKind::Result && (&*m.from == sub.name.as_str() || &*m.to == sub.name.as_str()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let handed_result = sub.as_ref().and_then(|sub| {
            session_ref
                .messages()
                .iter()
                .rev()
                .find(|m| m.kind == MessageKind::Result && *m.from == *sub.name)
                .map(|m| report_output(&m.body).to_owned())
        });
        let sub_activity = sub.as_ref().and_then(|s| s.activity.clone()).filter(|a| !a.is_empty() && a != "yield");
        let sub_task_excerpt = sub.as_ref().map(|s| s.task.clone());
        let sub_name = sub.as_ref().map(|s| s.name.clone());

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

        // 7. Handed-off result or latest live response / thinking.
        let output_block = handed_result
            .map(|r| ("Handed off", r))
            .or_else(|| latest_text.map(|r| (if is_running { "Writing now" } else { "Latest reply" }, r)))
            .or_else(|| latest_thinking.filter(|_| is_running).map(|r| ("Thinking", r)));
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
}
