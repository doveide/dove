//! The agent store: Flock's readiness, the running sessions and the MCP
//! servers configured for the project.
//!
//! [`AgentStore`] is a global entity ([`AgentStore::global`]). Flock's entry
//! and the MCP servers load on the background executor at
//! [`AgentStore::init`].
//!
//! Each [`AgentSession`] owns a [`dove_agents::Session`] and a foreground task
//! that applies the backend's events to the transcript: deltas are appended
//! in place and items are replaced by id through an id → index map, so a
//! streamed token costs no scan of the transcript. Sessions are ordered as
//! `design/NOTES.md` asks: "needs you" first, then by last activity, newest
//! first. An activity (a tool starting or ending, an approval, a turn ending)
//! moves a session to the front and emits [`AgentStoreEvent::Activity`].
//! A Flock lead keeps each worker's own transcript as a session of its own,
//! fed by the same reducer from `Event::Worker` (or from the saved session
//! on first view), for each agent's own chat. A session running a
//! Flock flow keeps its [`FlowView`] (the flow and its run) from the
//! backend's `Event::Flow`s.

mod delivery;
mod flow_view;
pub(crate) mod workers;

pub use delivery::Route;
#[cfg(test)]
pub use delivery::{Delivery, Sent};
#[cfg(test)]
pub use flow_view::Finished;
pub use flow_view::{FlowView, RunView, usd};

use delivery::Deliveries;

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use dove_agents::{
    AgentInfo, Approval, Attachment, BoardTask, Command, CompactionEvent, Diff, EffortInfo, Event, FlowChoice, FlowEvent, GuardAnswer,
    GuardFiring, InstallState, Item, ItemId, MessageKind, ModelInfo, NoticeLevel as ItemNoticeLevel, RunId, RunOutcome, SideThread,
    StartOptions, Status, Subagent, ToolCall, ToolKind, ToolStatus, TriggerPayload, Usage,
    auto_resume::AutoResumed,
    mcp::{self, McpServer},
};
use gpui_kit::*;

use crate::{
    capture::{self, CaptureTarget},
    changes::edits,
    panes::{PaneDeps, agent::composer::QueuedPrompt},
    project::{Project, ProjectEvent},
    theme::Tokens,
};

/// Events applied in one update at most, so a flood of deltas still yields
/// to rendering between batches.
const MAX_BATCH: usize = 512;

/// Frame-budget coalescing window for pure streaming deltas (`TextDelta` /
/// `Usage`), capping redraw storms to ~40 Hz while flushing structural events
/// immediately (#498).
const STREAM_COALESCE: Duration = Duration::from_millis(24);

fn is_stream_delta(event: &Event) -> bool {
    match event {
        Event::TextDelta { .. } | Event::Usage(_) => true,
        Event::Worker { event, .. } => is_stream_delta(event),
        _ => false,
    }
}
/// A pane that has not reported its bounds for this long is gone (every
/// visible pane reports in every frame).
const PANE_STALE: Duration = Duration::from_millis(250);

/// A pane's place in its window, as the dock skin last drew it.
struct PaneRecord {
    window: WindowId,
    node: u64,
    title: SharedString,
    bounds: Bounds<Pixels>,
    seen: Instant,
}

struct GlobalAgentStore(Entity<AgentStore>);

impl Global for GlobalAgentStore {}

#[derive(Clone, Debug)]
pub enum AgentStoreEvent {
    /// Flock's entry, the session list or its order, or the MCP servers
    /// changed.
    Changed,
    /// A session did something worth surfacing (a tool started or ended, it
    /// asked for approval, a turn ended). It is now first in its group.
    Activity,
    /// A saved chat was deleted from the chat history (its open session,
    /// if any, closed with it): lists of chats read them again.
    ChatDeleted,
}

pub struct AgentStore {
    /// Flock's entry; `None` until the first load finishes.
    flock: Option<AgentInfo>,
    /// External ACP CLI agents discovered on this machine (e.g. `agy acp`).
    acp_agents: Vec<dove_agents::acp::AcpAgent>,
    /// True until the first load (Flock's entry and the MCP servers) finishes.
    loading: bool,
    sessions: Vec<Entity<AgentSession>>,
    session_subscriptions: HashMap<EntityId, Subscription>,
    mcp_servers: Vec<McpServer>,
    /// The project MCP servers are read for, and the subscription that
    /// rescans them when it opens another folder.
    project: Option<(WeakEntity<Project>, Subscription)>,
    mcp_task: Option<Task<()>>,
    /// What Flock's `screenshot` host tool captures: dove's window and its
    /// panes, kept current by the workspace and the dock skin.
    capture: CaptureTarget,
    /// The panes' bounds, by tab group, for [`Self::capture`].
    panes: RefCell<Vec<PaneRecord>>,
    _load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AgentStoreEvent> for AgentStore {}

impl AgentStore {
    /// Install the global store and start loading Flock's entry.
    pub fn init(cx: &mut App) {
        let store = cx.new(Self::new);
        cx.set_global(GlobalAgentStore(store));
    }

    pub fn global(cx: &App) -> Entity<AgentStore> {
        cx.global::<GlobalAgentStore>().0.clone()
    }

    /// The global store, borrowed (no entity handle to hold).
    pub fn read_global(cx: &App) -> &AgentStore {
        cx.global::<GlobalAgentStore>().0.read(cx)
    }

    /// The global store, borrowed when initialized.
    pub fn try_read_global(cx: &App) -> Option<&AgentStore> {
        cx.try_global::<GlobalAgentStore>().map(|store| store.0.read(cx))
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let load = cx.spawn(async move |this, cx| {
            let (flock, acp_agents) =
                cx.background_executor().spawn(async { (dove_agents::native::info(), dove_agents::acp::discover()) }).await;
            let Ok(root) = this.update(cx, |this, cx| {
                this.flock = Some(flock);
                this.acp_agents = acp_agents;
                this.watch_project(cx);
                this.project_root(cx)
            }) else {
                return;
            };
            let servers = match root {
                Some(root) => cx.background_executor().spawn(async move { mcp::scan(&root) }).await,
                None => Vec::new(),
            };
            let _ = this.update(cx, |this, cx| {
                // A rescan that started meanwhile (the project changed)
                // has the newer answer.
                if this.mcp_task.is_none() {
                    this.mcp_servers = servers;
                }
                this.loading = false;
                cx.emit(AgentStoreEvent::Changed);
                cx.notify();
            });
        });
        // The workspace installs `PaneDeps` (and replaces it per window), so
        // follow it to know which project's MCP servers to read.
        let capture = CaptureTarget::new();
        let closed = capture.clone();
        let subscriptions = vec![
            // A closed window's screenshots end with it.
            cx.on_window_closed(move |_, window| closed.forget(window)),
            cx.observe_global::<PaneDeps>(|this, cx| {
                if !this.loading {
                    this.watch_project(cx);
                    this.rescan_mcp(cx);
                }
            }),
            // A rewind not made final goes with dove: the files it put back
            // hold what the agents left in them again, as their context says.
            cx.on_app_quit(|this, cx| {
                for session in &this.sessions {
                    session.update(cx, |session, _| session.undo_pending_rewind());
                }
                async {}
            }),
        ];
        Self {
            flock: None,
            acp_agents: Vec::new(),
            loading: true,
            sessions: Vec::new(),
            session_subscriptions: HashMap::new(),
            mcp_servers: Vec::new(),
            project: None,
            mcp_task: None,
            capture,
            panes: RefCell::new(Vec::new()),
            _load: load,
            _subscriptions: subscriptions,
        }
    }

    /// Flock's entry; `None` until the first load finishes
    /// ([`Self::loading`]).
    pub fn flock(&self) -> Option<&AgentInfo> {
        self.flock.as_ref()
    }

    /// Flock's entry when it can start now.
    pub fn startable(&self) -> Option<&AgentInfo> {
        self.flock.as_ref().filter(|info| can_start(info))
    }

    /// Look up a discovered ACP CLI agent by id (e.g. `"antigravity"`).
    pub fn acp_agent(&self, id: &str) -> Option<&dove_agents::acp::AcpAgent> {
        self.acp_agents.iter().find(|agent| agent.id.as_ref() == id)
    }

    /// Start an external ACP CLI agent session (such as `agy acp`) in `cwd`.
    pub fn start_acp(
        &mut self,
        agent: &dove_agents::acp::AcpAgent,
        cwd: PathBuf,
        model: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let session = cx.new(|cx| AgentSession::new_acp(agent.clone(), cwd, model, cx));
        let subscription = cx.subscribe(&session, |this, _, event: &AgentSessionEvent, cx| {
            if matches!(event, AgentSessionEvent::Activity | AgentSessionEvent::NeedsYouChanged | AgentSessionEvent::StatusChanged) {
                this.sort_sessions(cx);
                cx.emit(AgentStoreEvent::Activity);
                cx.notify();
            }
        });
        let id = session.entity_id();
        self.sessions.push(session.clone());
        self.session_subscriptions.insert(id, subscription);
        self.sort_sessions(cx);
        cx.emit(AgentStoreEvent::Changed);
        cx.notify();
        session
    }

    /// True until the first load (Flock's entry and the MCP servers) finishes.
    pub fn loading(&self) -> bool {
        self.loading
    }

    /// Running sessions: "needs you" first, then by last activity, newest first.
    pub fn sessions(&self) -> &[Entity<AgentSession>] {
        &self.sessions
    }

    /// The running session of the saved session `id` (Flock's id in
    /// `dove.db`), if one is open: a chat is never opened twice.
    pub fn session_of_chat(&self, id: &str, cx: &App) -> Option<Entity<AgentSession>> {
        self.sessions.iter().find(|session| session.read(cx).session_id().is_some_and(|known| &**known == id)).cloned()
    }

    /// MCP servers configured for the project in other tools' configs.
    pub fn mcp_servers(&self) -> &[McpServer] {
        &self.mcp_servers
    }

    /// Running cost of every session and its workers, in USD, where agents
    /// report it.
    pub fn total_cost(&self, cx: &App) -> f64 {
        self.sessions
            .iter()
            .map(|session| {
                let session = session.read(cx);
                let workers: f64 = session.subagents().iter().filter_map(|agent| agent.usage.cost_usd).sum();
                session.usage().cost_usd.unwrap_or(0.) + workers
            })
            .sum()
    }

    /// What the `screenshot` host tool of Flock sessions captures. The
    /// workspace feeds it the window and its panes' bounds.
    pub fn capture_target(&self) -> &CaptureTarget {
        &self.capture
    }

    /// The dock skin, each frame: tab group `node` of `window` shows the
    /// pane `title` at `bounds` (window coordinates). The capture target
    /// hears of it only when something changed.
    pub fn record_pane(&self, window: WindowId, node: u64, title: &SharedString, bounds: Bounds<Pixels>) {
        let now = Instant::now();
        let mut panes = self.panes.borrow_mut();
        let before = panes.len();
        // A window behind another draws nothing: its panes stay.
        panes.retain(|pane| pane.window != window || pane.node == node || now.duration_since(pane.seen) < PANE_STALE);
        let mut changed = panes.len() != before;
        match panes.iter_mut().find(|pane| pane.window == window && pane.node == node) {
            Some(pane) => {
                pane.seen = now;
                if pane.title != *title || pane.bounds != bounds {
                    pane.title = title.clone();
                    pane.bounds = bounds;
                    changed = true;
                }
            }
            None => {
                panes.push(PaneRecord { window, node, title: title.clone(), bounds, seen: now });
                changed = true;
            }
        }
        if changed {
            let ours = panes.iter().filter(|pane| pane.window == window);
            self.capture.set_panes(window, ours.map(|pane| (pane.title.to_string(), pane.bounds)).collect());
        }
    }

    /// Start a Flock session in `cwd`. The session exists at once; one
    /// that can't start shows as `Status::Failed` with a notice.
    pub fn start(&mut self, agent: &AgentInfo, cwd: PathBuf, cx: &mut Context<Self>) -> Entity<AgentSession> {
        self.start_session(agent, cwd, None, None, false, cx)
    }

    /// [`Self::start`], reopening the saved session `resume` (Flock's, by
    /// its id in `dove.db`): its transcript replays before it goes idle.
    pub fn start_resumed(
        &mut self,
        agent: &AgentInfo,
        cwd: PathBuf,
        resume: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        self.start_session(agent, cwd, resume, None, false, cx)
    }

    /// [`Self::start_resumed`] for a block dove reopens by itself (the chat
    /// its saved layout names): with Settings › Models & roles › Resume
    /// interrupted agents on, what dove's closing cut off goes on without
    /// being asked.
    pub fn start_restored(
        &mut self,
        agent: &AgentInfo,
        cwd: PathBuf,
        resume: Option<Arc<str>>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let resumes_itself = resume.is_some() && crate::ai::resumes_interrupted();
        self.start_session(agent, cwd, resume, None, resumes_itself, cx)
    }

    /// [`Self::start`] on the Flock flow `flow` rather than the one the
    /// project resolves to (a trigger's flow, the editor's Test run).
    pub fn start_with_flow(&mut self, agent: &AgentInfo, cwd: PathBuf, flow: FlowChoice, cx: &mut Context<Self>) -> Entity<AgentSession> {
        self.start_session(agent, cwd, None, Some(flow), false, cx)
    }

    /// Start a freshly forked `/btw` side thread. `initial_side` marks the
    /// session as a side thread immediately (before backend replay finishes)
    /// so task lists and queues isolate it from frame 0;
    /// `initial_prompt` (if any) is sent as soon as `Event::SideThread` lands
    /// after the inherited transcript has replayed.
    pub fn start_side_thread(
        &mut self,
        agent: &AgentInfo,
        cwd: PathBuf,
        session_id: Arc<str>,
        initial_side: SideThread,
        initial_prompt: Option<(String, Vec<Attachment>)>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let session = self.start_session(agent, cwd, Some(session_id), None, false, cx);
        session.update(cx, |session, _| {
            session.side_thread = Some(initial_side);
            session.pending_initial_prompt = initial_prompt;
        });
        cx.emit(AgentStoreEvent::Changed);
        cx.notify();
        session
    }

    /// Active (unpromoted) `/btw` side threads currently open in the store
    /// anchored to `root_session_id`, newest activity first.
    pub fn side_threads_of(&self, root_session_id: &str, cx: &App) -> Vec<Entity<AgentSession>> {
        let mut threads: Vec<Entity<AgentSession>> = self
            .sessions
            .iter()
            .filter(|session| session.read(cx).side_thread_root().is_some_and(|root| &**root == root_session_id))
            .cloned()
            .collect();
        threads.sort_by_key(|session| Reverse(session.read(cx).last_activity()));
        threads
    }

    /// Graduate an open `/btw` side thread into a standalone task in place:
    /// marks it promoted in SQLite, detaches its parent tether, and enables
    /// idle keep-warm and memory consolidation on the live backend without
    /// interrupting any running turn, services, or subagents.
    pub fn promote_side_thread(&mut self, session: &Entity<AgentSession>, cx: &mut Context<Self>) -> anyhow::Result<Entity<AgentSession>> {
        let id = {
            let s = session.read(cx);
            let Some(id) = s.session_id().cloned() else {
                anyhow::bail!("side thread has no saved session id yet");
            };
            id
        };
        dove_agents::native::promote_side_thread(&id)?;
        session.update(cx, |session, cx| session.promote_side_thread(cx));
        self.sort_sessions(cx);
        cx.emit(AgentStoreEvent::Changed);
        cx.notify();
        Ok(session.clone())
    }

    fn start_session(
        &mut self,
        agent: &AgentInfo,
        cwd: PathBuf,
        resume: Option<Arc<str>>,
        flow: Option<FlowChoice>,
        resumes_itself: bool,
        cx: &mut Context<Self>,
    ) -> Entity<AgentSession> {
        let capture = self.capture.clone();
        let session = cx.new(|cx| {
            let mut session = AgentSession::new(agent.clone(), cwd, resume, flow, capture, cx);
            session.resumes_itself = resumes_itself;
            session
        });
        let subscription = cx.subscribe(&session, |this, _, event: &AgentSessionEvent, cx| {
            match event {
                AgentSessionEvent::Activity => {
                    this.sort_sessions(cx);
                    cx.emit(AgentStoreEvent::Activity);
                    cx.notify();
                }
                AgentSessionEvent::NeedsYouChanged => {
                    this.sort_sessions(cx);
                    cx.emit(AgentStoreEvent::Changed);
                    cx.notify();
                }
                AgentSessionEvent::ItemsAdded(_)
                | AgentSessionEvent::ItemsRemoved(_)
                | AgentSessionEvent::ItemChanged(_)
                | AgentSessionEvent::TextAppended(_)
                | AgentSessionEvent::QueueChanged
                | AgentSessionEvent::CompactionChanged
                | AgentSessionEvent::FlockChanged
                | AgentSessionEvent::FlowChanged
                | AgentSessionEvent::Message(_) => {}
                // Whoever announces a finish (the desktop dock, system
                // notifications) has to have seen the session working: a
                // turn without a tool reports nothing else on the way.
                AgentSessionEvent::StatusChanged => cx.notify(),
                // Settings › Guards lists the open chats' latest firings.
                AgentSessionEvent::GuardsChanged => cx.notify(),
                // Its task's permission hears it ([`crate::tasks`]).
                AgentSessionEvent::ApprovalModeKept => {}
            }
        });
        self.session_subscriptions.insert(session.entity_id(), subscription);
        self.sessions.push(session.clone());
        self.sort_sessions(cx);
        cx.emit(AgentStoreEvent::Changed);
        cx.notify();
        session
    }

    /// End `session` on purpose and drop it from the list: its backend
    /// stops what runs, then closes (so nothing reopens as interrupted).
    pub fn close(&mut self, session: &Entity<AgentSession>, cx: &mut Context<Self>) {
        let id = session.entity_id();
        let before = self.sessions.len();
        self.sessions.retain(|candidate| candidate.entity_id() != id);
        self.session_subscriptions.remove(&id);
        session.update(cx, |session, cx| session.shut_down(cx));
        if self.sessions.len() != before {
            cx.emit(AgentStoreEvent::Changed);
            cx.notify();
        }
    }

    /// The saved chat `id` was deleted: its running session (if one is
    /// open) ends, and listeners hear of it ([`AgentStoreEvent::ChatDeleted`]).
    pub fn chat_deleted(&mut self, id: Arc<str>, cx: &mut Context<Self>) {
        if let Some(open) = self.session_of_chat(&id, cx) {
            self.close(&open, cx);
        }
        cx.emit(AgentStoreEvent::ChatDeleted);
    }

    /// Read Flock's entry again after a sign-in, sign-out or key change:
    /// whether it can start depends on the credentials.
    pub fn refresh_flock(&mut self, cx: &mut Context<Self>) {
        let loaded = cx.background_executor().spawn(async { (dove_agents::native::info(), dove_agents::acp::discover()) });
        cx.spawn(async move |this, cx| {
            let (info, acp_agents) = loaded.await;
            let _ = this.update(cx, |this, cx| {
                this.flock = Some(info);
                this.acp_agents = acp_agents;
                cx.emit(AgentStoreEvent::Changed);
                cx.notify();
            });
        })
        .detach();
    }

    fn sort_sessions(&mut self, cx: &App) {
        self.sessions.sort_by_cached_key(|session| {
            let session = session.read(cx);
            (!session.needs_you(), Reverse(session.last_activity()))
        });
    }

    fn project_root(&self, cx: &App) -> Option<PathBuf> {
        let (project, _) = self.project.as_ref()?;
        Some(project.upgrade()?.read(cx).root().to_path_buf())
    }

    /// Follow the workspace's project, rescanning MCP servers when it opens
    /// another folder.
    fn watch_project(&mut self, cx: &mut Context<Self>) {
        let Some(project) = cx.try_global::<PaneDeps>().map(|deps| deps.project.clone()) else {
            return;
        };
        if self.project.as_ref().is_some_and(|(current, _)| current.entity_id() == project.entity_id()) {
            return;
        }
        let subscription = cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| {
            if matches!(event, ProjectEvent::RootChanged) {
                this.rescan_mcp(cx);
            }
        });
        self.project = Some((project.downgrade(), subscription));
    }

    fn rescan_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project_root(cx) else {
            return;
        };
        let scan = cx.background_executor().spawn(async move { mcp::scan(&root) });
        self.mcp_task = Some(cx.spawn(async move |this, cx| {
            let servers = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.mcp_task = None;
                this.mcp_servers = servers;
                cx.emit(AgentStoreEvent::Changed);
                cx.notify();
            });
        }));
    }
}

/// Whether Flock can start right away (signed in, or a local model).
pub fn can_start(info: &AgentInfo) -> bool {
    info.install == InstallState::Installed
}

/// The sessions for the automation harness's `state`: each one's title,
/// folder, status, and the Flock flow it runs with its run (node states,
/// copies, spend, budget, outcome).
#[cfg(automation)]
pub(crate) fn automation_state(cx: &App) -> serde_json::Value {
    let sessions: Vec<serde_json::Value> = AgentStore::read_global(cx)
        .sessions()
        .iter()
        .map(|entity| {
            let session = entity.read(cx);
            let flow = session.flow().map(|flow| {
                let run = flow.run.as_ref().map(|run| {
                    let nodes: serde_json::Map<String, serde_json::Value> = run
                        .nodes
                        .iter()
                        .map(|(path, node)| {
                            (
                                path.to_string(),
                                serde_json::json!({
                                    "state": format!("{:?}", node.state),
                                    "detail": node.detail,
                                    "progress": node.progress,
                                    "copies": node.copies.iter().map(|(agent, state)| serde_json::json!([agent.as_ref(), format!("{state:?}")])).collect::<Vec<_>>(),
                                }),
                            )
                        })
                        .collect();
                    serde_json::json!({
                        "id": run.id.as_ref(),
                        "trigger": run.trigger.as_ref(),
                        "running": run.live(),
                        "outcome": run.finished.as_ref().map(|finished| format!("{:?}", finished.outcome)),
                        "spent": run.spent_usd,
                        "limit": run.limit_usd,
                        "budget": format!("{:?}", run.budget),
                        "agents": run.agents.len(),
                        "pulses": run.pulses.len(),
                        "nodes": nodes,
                    })
                });
                serde_json::json!({
                    "id": flow.id.as_ref(),
                    "name": flow.name,
                    "rev": flow.rev,
                    "chosen_by": format!("{:?}", flow.chosen_by),
                    "error": flow.error,
                    "run": run,
                })
            });
            serde_json::json!({
                "title": crate::tasks::title_of(entity, cx).as_ref(),
                "cwd": session.cwd(),
                "status": format!("{:?}", session.status()),
                "busy": session.is_busy(),
                "subagents": session
                    .subagents()
                    .iter()
                    .map(|agent| serde_json::json!([agent.name, format!("{:?}", agent.status)]))
                    .collect::<Vec<_>>(),
                "flow": flow,
            })
        })
        .collect();
    serde_json::Value::Array(sessions)
}

/// What an [`AgentSession`] reports besides `cx.notify()`. Delivered after
/// the update that applied the backend's events, in this order: changes to
/// existing items, then the items appended. A rewind's removal comes first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentSessionEvent {
    /// Items `range` were appended to [`AgentSession::items`].
    ItemsAdded(Range<usize>),
    /// Items `range` (a rewound user message and everything after it, to
    /// the old end) were removed from [`AgentSession::items`]; items added in
    /// the same batch follow as `ItemsAdded` from `range.start`.
    ItemsRemoved(Range<usize>),
    /// Item `ix` was replaced.
    ItemChanged(usize),
    /// Text was appended to item `ix` (an `Assistant` or `Thinking` item);
    /// nothing else about it changed.
    TextAppended(usize),
    /// [`AgentSession::status`] changed.
    StatusChanged,
    /// A tool started or ended, an approval arrived or a turn ended.
    Activity,
    /// The session started or stopped needing the user.
    NeedsYouChanged,
    /// [`AgentSession::queue`] changed, or where a message sent while the
    /// agent worked stands ([`AgentSession::deliveries`]).
    QueueChanged,
    /// A compaction started, finished or failed ([`AgentSession::compacting`],
    /// [`AgentSession::compactions`]).
    CompactionChanged,
    /// The subagents, the task board or the workers' edits changed.
    FlockChanged,
    /// The Flock flow it runs, or its run, changed ([`AgentSession::flow`]).
    FlowChanged,
    /// Flock agent message `ix` of [`AgentSession::messages`] arrived.
    Message(usize),
    /// A guard fired, or a firing changed (its pause answered, marked a
    /// false alarm): [`AgentSession::guards`].
    GuardsChanged,
    /// A reopened chat's runtime said which approval mode it kept and runs
    /// on ([`AgentSession::kept_approval_mode`]).
    ApprovalModeKept,
}

/// A compaction that finished: the turns before item [`Compaction::at`] were
/// summarized into [`Compaction::summary`].
#[derive(Clone, Debug, PartialEq)]
pub struct Compaction {
    /// Index in [`AgentSession::items`] of the first kept turn's prompt (or
    /// the end of the items when none was kept): where the divider shows.
    pub at: usize,
    /// The turns summarized.
    pub turns: usize,
    pub before: u64,
    pub after: u64,
    pub kept_turns: usize,
    /// The markdown the model kept.
    pub summary: String,
}

/// A compaction in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Compacting {
    /// Where the divider shows, as [`Compaction::at`].
    pub at: usize,
    /// The turns being summarized.
    pub turns: usize,
    pub started: Instant,
    /// The messages the notes condense, once the runtime said.
    pub messages: usize,
    /// Tokens of notes written so far, of about `expected` in all.
    pub written: u64,
    pub expected: u64,
    /// When the notes began to stream, and how much was written then: the
    /// rate the time left is reckoned from.
    pub writing_since: Option<(Instant, u64)>,
}

/// One Flock agent-to-agent message.
#[derive(Clone, Debug)]
pub struct FlockMessage {
    pub id: Arc<str>,
    pub from: Arc<str>,
    /// A channel (`#flock`) or the recipients' names joined by `, `.
    pub to: Arc<str>,
    pub body: String,
    pub kind: MessageKind,
    /// The question an answer answers.
    pub reply_to: Option<Arc<str>>,
}

/// A worker's saved transcript, read back for a reopened chat's changes.
struct SavedWorkerEdits {
    agent: Arc<str>,
    /// Its items, each with when it was saved (ms since the epoch).
    items: Vec<(Item, i64)>,
    /// Its change waits for your review, or didn't merge.
    held: bool,
}

/// A worker's edit, delete or move, as the backend forwards it.
#[derive(Clone, Debug)]
pub struct WorkerEdit {
    pub agent: Arc<str>,
    pub call: ToolCall,
    /// [`AgentSession::items`]'s length when it first arrived: the turn it
    /// belongs to is the one running then. For a held edit the user merged,
    /// the length when it was merged: it reached the tree then.
    pub after_item: usize,
    /// Made in an isolated worker's copy and not in the lead's tree: held
    /// for the user's review, or its merge didn't happen. No part of the
    /// session's change (its held change's view shows it) until merged.
    pub held: bool,
    /// Which life/run of `agent` produced this edit: incremented when a
    /// finished or stopped worker restarts (revives), so `Event::WorkerUnmerged`
    /// only holds the current unmerged run's edits and leaves prior
    /// cleanly-merged lives intact.
    pub generation: u64,
}

/// An in-flight merge or discard of an isolated worker's held change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldMergeAction {
    Merging,
    Discarding,
}

/// A Flock worker's own transcript, kept as a session of its own (no
/// backend) so its own chat draws it like the lead's: built from the
/// lead's `Event::Worker`s, or from the saved session on first view.
struct Worker {
    name: Arc<str>,
    session: Entity<AgentSession>,
    /// The saved transcript was asked for (once, on first view).
    asked: bool,
    /// It arrived and replaced an empty transcript: its tool calls carry
    /// no diffs and replay ids, so live `WorkerTool`s are not merged in.
    replayed: bool,
    /// Loading the saved transcript.
    _load: Option<Task<()>>,
}

/// A rewind done in the chat and not yet made final: the items from `item`
/// on hide and the files it put back wait for Undo, until the next message
/// makes it final. Kept on the session, so leaving the task doesn't lose it.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRewind {
    /// The message rewound to, by item.
    pub item: usize,
    /// Its place among the transcript's user items ([`AgentSession::rewind`]).
    pub user: usize,
    /// Files put back, with what they held before (for Undo).
    pub restored: Vec<(PathBuf, Option<String>)>,
    /// Every file the dropped work changed is as it was before it.
    pub files_undone: bool,
}

/// Put the files a rewind restored back as the agents left them (`None`:
/// there was no file). What couldn't be, with why.
pub fn put_back(restored: &[(PathBuf, Option<String>)]) -> Vec<String> {
    restored
        .iter()
        .filter_map(|(path, text)| {
            let result = match text {
                Some(text) => std::fs::write(path, text),
                None => std::fs::remove_file(path),
            };
            result.err().map(|err| format!("Couldn't put back {}: {err}", path.display()))
        })
        .collect()
}

pub struct AgentSession {
    info: AgentInfo,
    cwd: PathBuf,
    session: Option<dove_agents::Session>,
    /// Backend startup (`start_watched`) is still running on the background
    /// executor so the UI thread never blocks on SQLite or MCP startup.
    starting: bool,
    /// Commands issued while [`Self::starting`] is true, flushed once the
    /// backend attaches.
    pending_commands: Vec<Command>,
    title: Option<SharedString>,
    /// The user named it ([`Self::rename`]): the agent's titles don't
    /// replace that name.
    renamed: bool,
    status: Status,
    usage: Usage,
    items: Vec<Item>,
    index: HashMap<ItemId, usize>,
    /// Questions the agent is blocked on, oldest first; the front one shows.
    approvals: VecDeque<Approval>,
    model: Option<Arc<str>>,
    models: Vec<ModelInfo>,
    /// How hard the agent thinks, once it said.
    effort: Option<EffortInfo>,
    subagents: Vec<Subagent>,
    started_at: Instant,
    /// Elapsed time already recorded across replayed items before this session
    /// was reopened (for example after a crash / `kill -9`).
    prior_elapsed: Duration,
    last_activity: Instant,
    /// When the running turn started.
    turn_started: Option<Instant>,
    /// When each tool call was first seen, for a live duration while it runs.
    tool_started: HashMap<ItemId, Instant>,
    /// Number of user items dove added, for their ids.
    user_items: usize,
    /// Prompts waiting for the running turn (or compaction) to end, oldest
    /// first; the first is sent when the session goes idle.
    queue: Vec<QueuedPrompt>,
    /// Messages handed to the agent while it worked, until it goes on from
    /// them: steers in its loop, prompts out of the queue.
    deliveries: Deliveries,
    /// A prompt was sent and the backend has not reported a status since:
    /// the next queued prompt waits for that turn.
    prompt_pending: bool,
    /// The backend's lead holds for its agents ([`Event::Held`]).
    held: bool,
    compactions: Vec<Compaction>,
    compacting: Option<Compacting>,
    /// Flock agent messages, oldest first.
    messages: Vec<FlockMessage>,
    /// Index in `messages` where the current non-replayed flow run began.
    run_messages_start: usize,
    /// The run's shared task board.
    board: Vec<BoardTask>,
    /// Workers' file edits, by first arrival.
    worker_edits: Vec<WorkerEdit>,
    /// Current life/run generation of each worker, bumped when a finished or
    /// stopped worker starts running again.
    worker_generations: HashMap<Arc<str>, u64>,
    /// Isolated workers' changes currently held on disk for this session
    /// (`merge: "review"` or merge conflicts), refreshed off the UI thread.
    held_merges: Vec<dove_agent::isolation::HeldMerge>,
    /// Monotonically bumped whenever [`Self::held_merges`] changes.
    held_merges_revision: u64,
    /// A refresh of [`Self::held_merges`] should run once the batch finishes.
    held_merges_wanted: bool,
    /// Another refresh was requested while one was already in flight, with
    /// the agent directory to scan next.
    held_merges_dirty: Option<PathBuf>,
    /// Background refresh of [`Self::held_merges`].
    held_merges_refresh: Option<Task<()>>,
    /// Workers whose held change is currently being merged or discarded.
    held_merges_busy: HashMap<String, HeldMergeAction>,
    /// Some worker's held change was merged into the tree: the task's
    /// changes are "Merged", not just kept.
    merged_held: bool,
    /// The id of the backend's saved session, once it has one (Native).
    session_id: Option<Arc<str>>,
    /// Side-thread metadata when this session was forked via `/btw`.
    side_thread: Option<SideThread>,
    /// Initial `/btw` prompt held until `Event::SideThread` lands after the
    /// inherited parent transcript finishes replaying.
    pending_initial_prompt: Option<(String, Vec<Attachment>)>,
    /// The approval mode a reopened chat kept (`yolo`, `write`, `ask`) and
    /// runs on, once its runtime said: `Some(None)` when it kept none.
    kept_approval_mode: Option<Option<Arc<str>>>,
    /// Workers' own transcripts, by first event.
    workers: Vec<Worker>,
    /// Workers' events of the batch being applied, for their transcripts.
    worker_inbox: Vec<(Arc<str>, Event)>,
    /// When each subagent first appeared, and when it last finished.
    subagent_spans: HashMap<Arc<str>, (Instant, Option<Instant>)>,
    /// Items changed by the batch being applied, in first-change order, and
    /// whether each was replaced (rather than only appended to).
    changed: Vec<(usize, bool)>,
    /// Events of the batch just applied, waiting to be emitted.
    outbox: Vec<AgentSessionEvent>,
    /// When each item was added, parallel to `items`.
    times: Vec<SystemTime>,
    /// When each thinking item got its last words: its thought ends there,
    /// not when the next item comes (after a stop that is your next message).
    thought_ends: HashMap<ItemId, SystemTime>,
    /// When a working/waiting turn ended (idle, done, failed, stopped), keyed
    /// by the last item in the transcript at that moment so stopped turns that
    /// waited on approvals count their full wall time.
    turn_ends: HashMap<ItemId, SystemTime>,
    /// When each call that waited (for your answer, or behind one asking
    /// you) started running: its live time counts from there.
    ran_from: HashMap<ItemId, SystemTime>,
    /// A rewound message's text, for the composer to take.
    pending_composer_text: Option<String>,
    /// A rewind done in the chat and not yet made final.
    pending_rewind: Option<PendingRewind>,
    /// What the tool calls did to files, and the activity feed, kept in
    /// step with [`Self::items`].
    work: SessionWork,
    /// The Flock flow it runs and its run, once the backend names it.
    flow: Option<FlowView>,
    /// The flow it was given (at start or by the chip since); `None`: the
    /// one the project resolves to.
    flow_choice: Option<FlowChoice>,
    /// A Flock flow switch queued for after the current turn, until
    /// `FlowEvent::Loaded` confirms it.
    pending_flow: Option<FlowChoice>,
    /// Guard firings, in the order they first fired; a firing sent again
    /// (its pause answered) replaces itself.
    guards: Vec<GuardFiring>,
    /// dove reopened this chat by itself and the user has interrupted
    /// sessions resume by themselves: once it reports
    /// [`Status::Interrupted`], it is resumed (once), unless the last time
    /// it went on by itself was cut off too ([`Self::reopened`]).
    resumes_itself: bool,
    /// The user pressed Resume on the chat before it was open (a cut-off
    /// task on the board): once it reports [`Status::Interrupted`], it goes
    /// on ([`Self::resume_once_reopened`]).
    resume_asked: bool,
    /// A reopened chat's workers' edits from before dove closed are read
    /// back from their saved transcripts ([`Self::read_saved_worker_edits`]):
    /// the backend doesn't send them again.
    worker_edits_wanted: bool,
    /// Where sessions dove resumed by itself are marked; `None` without an
    /// agent directory.
    auto_resume: Option<AutoResumed>,
    /// This session is marked as resumed by itself: the end of its turn
    /// clears that.
    auto_resumed: bool,
    events_task: Option<Task<()>>,
    /// A worker's transcript ([`Self::watch_worker`]): the session it is
    /// a worker of, whose backend answers its requests.
    lead: Option<WeakEntity<AgentSession>>,
}

impl EventEmitter<AgentSessionEvent> for AgentSession {}

/// What one applied event amounts to.
#[derive(Default)]
struct Applied {
    activity: bool,
    status: bool,
    queue: bool,
    compaction: bool,
    flock: bool,
    flow: bool,
    guards: bool,
}

impl AgentSession {
    fn new(
        info: AgentInfo,
        cwd: PathBuf,
        resume: Option<Arc<str>>,
        flow: Option<FlowChoice>,
        capture: CaptureTarget,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::blank(info, cwd.clone());
        // Known before the backend says so: the block's saved layout names it.
        this.session_id = resume.clone();
        this.auto_resume = dove_agents::native::agent_dir().map(|dir| AutoResumed::new(&dir));
        // `None` runs the flow the project resolves to (flow-design.md §2.4);
        // the chat's chip switches it later with `Command::SetFlow`.
        this.flow_choice = flow.clone();
        let options = StartOptions { cwd, model: None, resume, flow };
        // Flock can look at dove itself: its `screenshot` tool captures the
        // window or a pane; `debug` drives the Debug panel's debugger, its
        // services and builds show in terminal tabs and the Build pane, and
        // its `lsp` tool asks the editor's language servers.
        crate::lsp::serve_agents(cx);
        // The screenshot tool only where this OS can capture a window (not
        // under Wayland).
        let mut tools = vec![crate::panes::debug::agent::agent_tool(cx)];
        if dove_os::window::supported(dove_os::window::Op::Capture) {
            tools.insert(0, capture::screenshot_tool(capture));
        }
        let owner = crate::browser_live::Owner { session: cx.entity_id(), cwd: this.cwd.clone() };
        let watch = crate::tool_watch::watch(owner, cx);
        // Start Flock on the background executor so SQLite session loading
        // (which can contend with startup history/spending queries on a large
        // `dove.db`) and MCP server spawns never freeze the UI thread.
        let start_job = cx.background_executor().spawn(async move { dove_agents::native::start_watched(options, tools, watch) });
        this.attach_backend(start_job, cx);
        this
    }

    /// Start a session backed by an external ACP CLI agent (e.g. `agy acp`).
    fn new_acp(agent: dove_agents::acp::AcpAgent, cwd: PathBuf, model: Option<Arc<str>>, cx: &mut Context<Self>) -> Self {
        let mut this = Self::blank(agent.info(), cwd.clone());
        this.model = model.clone().or_else(|| Some(agent.model_selector()));
        this.push_item(Item::Notice {
            id: "acp-policy".into(),
            level: ItemNoticeLevel::Info,
            text: format!(
                "{} is an external ACP CLI agent: it enforces its own tool policy and doesn't run Dove's Guards or Hold.",
                agent.name
            ),
        });
        let options = StartOptions { cwd, model, resume: None, flow: None };
        let start_job = cx.background_executor().spawn(async move { dove_agents::acp::start(&agent, options) });
        this.attach_backend(start_job, cx);
        this
    }

    fn attach_backend(&mut self, start_job: Task<anyhow::Result<dove_agents::Session>>, cx: &mut Context<Self>) {
        self.starting = true;
        self.events_task = Some(cx.spawn(async move |this, cx| {
            let started = start_job.await;
            let events = match started {
                Ok(session) => {
                    let events = session.events();
                    let attached = this.update(cx, |this, cx| {
                        if !this.starting {
                            let _ = session.send(Command::Cancel);
                            return false;
                        }
                        this.starting = false;
                        this.session = Some(session);
                        let queued = std::mem::take(&mut this.pending_commands);
                        for command in queued {
                            this.send_core(command);
                        }
                        this.flush(cx);
                        true
                    });
                    match attached {
                        Ok(true) => events,
                        Ok(false) | Err(_) => return,
                    }
                }
                Err(err) => {
                    let message = format!("{err:#}");
                    log::error!("starting agent failed: {message}");
                    let _ = this.update(cx, |this, cx| {
                        if !this.starting {
                            return;
                        }
                        this.starting = false;
                        this.pending_commands.clear();
                        let ix = this.push_item(Item::Notice {
                            id: "start-error".into(),
                            level: ItemNoticeLevel::Error,
                            text: format!("{} could not be started: {message}", this.info.name),
                        });
                        this.status = Status::Failed(message.into());
                        this.outbox.push(AgentSessionEvent::ItemsAdded(ix..ix + 1));
                        this.outbox.push(AgentSessionEvent::StatusChanged);
                        this.flush(cx);
                    });
                    return;
                }
            };
            let mut batch = Vec::new();
            while let Ok(first) = events.recv().await {
                batch.push(first);
                while batch.len() < MAX_BATCH
                    && let Ok(next) = events.try_recv()
                {
                    batch.push(next);
                }
                // Coalesce pure streaming deltas (`TextDelta` / `Usage`) into a
                // single ~24 ms timer window so token bursts don't trigger
                // thousands of redundant GPUI redraws, while structural events
                // flush immediately.
                if batch.len() < MAX_BATCH && batch.iter().all(is_stream_delta) {
                    let mut timer = std::pin::pin!(cx.background_executor().timer(STREAM_COALESCE));
                    let mut hit_structural = false;
                    while batch.len() < MAX_BATCH && !hit_structural {
                        let next = smol::future::or(async { Some(events.recv().await) }, async {
                            (&mut timer).await;
                            None
                        })
                        .await;
                        match next {
                            Some(Ok(event)) => {
                                if !is_stream_delta(&event) {
                                    hit_structural = true;
                                }
                                batch.push(event);
                                while batch.len() < MAX_BATCH
                                    && !hit_structural
                                    && let Ok(queued) = events.try_recv()
                                {
                                    if !is_stream_delta(&queued) {
                                        hit_structural = true;
                                    }
                                    batch.push(queued);
                                }
                            }
                            Some(Err(_)) | None => break,
                        }
                    }
                }
                if this.update(cx, |this, cx| this.apply_batch(&mut batch, cx)).is_err() {
                    return;
                }
            }
            // The backend dropped its end without saying it exited.
            let _ = this.update(cx, |this, cx| {
                if !matches!(this.status, Status::Exited | Status::Failed(_)) {
                    let mut batch = vec![Event::Exited { code: None, error: None }];
                    this.apply_batch(&mut batch, cx);
                }
            });
        }));
    }

    /// A session in `Starting` with no backend attached.
    fn blank(info: AgentInfo, cwd: PathBuf) -> Self {
        let now = Instant::now();
        Self {
            info,
            cwd,
            session: None,
            starting: false,
            pending_commands: Vec::new(),
            title: None,
            renamed: false,
            status: Status::Starting,
            usage: Usage::default(),
            items: Vec::new(),
            index: HashMap::new(),
            approvals: VecDeque::new(),
            model: None,
            models: Vec::new(),
            effort: None,
            subagents: Vec::new(),
            started_at: now,
            prior_elapsed: Duration::ZERO,
            last_activity: now,
            turn_started: None,
            tool_started: HashMap::new(),
            user_items: 0,
            queue: Vec::new(),
            deliveries: Deliveries::default(),
            prompt_pending: false,
            held: false,
            compactions: Vec::new(),
            compacting: None,
            messages: Vec::new(),
            run_messages_start: 0,
            board: Vec::new(),
            worker_edits: Vec::new(),
            worker_generations: HashMap::new(),
            held_merges: Vec::new(),
            held_merges_revision: 0,
            held_merges_wanted: false,
            held_merges_dirty: None,
            held_merges_refresh: None,
            held_merges_busy: HashMap::new(),
            merged_held: false,
            session_id: None,
            side_thread: None,
            pending_initial_prompt: None,
            kept_approval_mode: None,
            workers: Vec::new(),
            worker_inbox: Vec::new(),
            subagent_spans: HashMap::new(),
            changed: Vec::new(),
            outbox: Vec::new(),
            times: Vec::new(),
            thought_ends: HashMap::new(),
            turn_ends: HashMap::new(),
            ran_from: HashMap::new(),
            pending_composer_text: None,
            pending_rewind: None,
            work: SessionWork::default(),
            flow: None,
            flow_choice: None,
            pending_flow: None,
            guards: Vec::new(),
            resumes_itself: false,
            resume_asked: false,
            worker_edits_wanted: false,
            auto_resume: None,
            auto_resumed: false,
            events_task: None,
            lead: None,
        }
    }

    pub fn info(&self) -> &AgentInfo {
        &self.info
    }

    /// The folder the agent works in.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The agent's title for the session, or the agent's name.
    pub fn title(&self) -> SharedString {
        self.title.clone().unwrap_or_else(|| SharedString::from(self.info.name.clone()))
    }

    /// The user renamed the chat (from the chat history or the board, which
    /// save it): the agent's next title doesn't replace it.
    pub fn rename(&mut self, title: SharedString, cx: &mut Context<Self>) {
        self.title = Some(title);
        self.renamed = true;
        cx.notify();
    }

    /// Whether the agent has given the session a title of its own.
    pub fn has_title(&self) -> bool {
        self.title.is_some()
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn usage(&self) -> &Usage {
        &self.usage
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Index of the item with `id`.
    pub fn item_index(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }

    /// The question the agent is blocked on, oldest first.
    pub fn approval(&self) -> Option<&Approval> {
        self.approvals.front()
    }

    /// Every question the agent is blocked on, oldest first.
    pub fn approvals(&self) -> impl Iterator<Item = &Approval> {
        self.approvals.iter()
    }

    /// Guard firings, oldest first.
    pub fn guards(&self) -> &[GuardFiring] {
        &self.guards
    }

    /// The guard firing whose pause is approval `approval`.
    pub fn guard_pause(&self, approval: &str) -> Option<&GuardFiring> {
        self.guards.iter().find(|firing| firing.pause.as_deref() == Some(approval))
    }

    /// The selected model and the ones the agent offers.
    pub fn models(&self) -> (&Option<Arc<str>>, &[ModelInfo]) {
        (&self.model, &self.models)
    }

    /// How hard the agent thinks (an Auto session's level and escalation).
    pub fn effort(&self) -> Option<&EffortInfo> {
        self.effort.as_ref()
    }

    pub fn subagents(&self) -> &[Subagent] {
        &self.subagents
    }

    /// Prompts waiting for the running turn to end, oldest first.
    pub fn queue(&self) -> &[QueuedPrompt] {
        &self.queue
    }

    /// Messages sent while the agent worked that its loop has not taken yet,
    /// or took and has not answered yet, oldest first.
    #[cfg(test)]
    pub fn deliveries(&self) -> &[Sent] {
        self.deliveries.list()
    }

    /// A steer waits for a tool call that runs (else for the reply being
    /// written): the loop takes it when its step ends.
    #[cfg(test)]
    pub fn steer_waits_for_tool(&self) -> bool {
        self.deliveries.list().iter().any(|sent| sent.state == Delivery::Steering)
            && self.tool_started.keys().any(|id| {
                let item = self.index.get(id).map(|&ix| &self.items[ix]);
                matches!(item, Some(Item::Tool(call)) if call.status == ToolStatus::Running)
            })
    }

    /// Finished compactions, oldest first.
    pub fn compactions(&self) -> &[Compaction] {
        &self.compactions
    }

    /// The compaction in progress.
    pub fn compacting(&self) -> Option<&Compacting> {
        self.compacting.as_ref()
    }

    /// Flock agent messages, oldest first.
    pub fn messages(&self) -> &[FlockMessage] {
        &self.messages
    }

    /// Flock agent messages belonging to the session's active flow run (for
    /// non-replayed runs, only messages received since `FlowEvent::RunStarted`;
    /// for replayed runs, all session messages; empty when a flow has no run yet).
    pub fn run_messages(&self) -> &[FlockMessage] {
        match self.flow.as_ref().and_then(|flow| flow.run.as_ref()) {
            Some(run) if run.replayed => &self.messages,
            Some(_) => &self.messages[self.run_messages_start.min(self.messages.len())..],
            None if self.flow.is_some() => &[],
            None => &self.messages,
        }
    }

    /// The run's shared task board.
    pub fn board(&self) -> &[BoardTask] {
        &self.board
    }

    /// Workers' file edits, by first arrival (held ones the user merged
    /// moved to the end).
    pub fn worker_edits(&self) -> &[WorkerEdit] {
        &self.worker_edits
    }

    /// Isolated workers' changes waiting on disk for the user to review,
    /// merge, or discard (`merge: "review"` or merge conflicts).
    pub fn held_merges(&self) -> &[dove_agent::isolation::HeldMerge] {
        &self.held_merges
    }

    /// The held change of `worker`, if one is waiting.
    pub fn held_merge(&self, worker: &str) -> Option<&dove_agent::isolation::HeldMerge> {
        self.held_merges.iter().find(|held| held.worker == worker)
    }

    /// Revision counter bumped whenever [`Self::held_merges`] changes.
    pub fn held_merges_revision(&self) -> u64 {
        self.held_merges_revision
    }

    /// Whether `worker`'s held change is currently being merged or discarded.
    pub fn held_merge_action(&self, worker: &str) -> Option<HeldMergeAction> {
        self.held_merges_busy.get(worker).copied()
    }

    /// Re-read this session's held isolated worker changes off the UI thread.
    pub fn refresh_held_merges(&mut self, cx: &mut Context<Self>) {
        if self.lead.is_some() {
            return;
        }
        if let Some(agent_dir) = dove_agents::native::agent_dir() {
            self.refresh_held_merges_in(agent_dir, cx);
        }
    }

    /// Re-read this session's held isolated worker changes under `agent_dir`
    /// off the UI thread, coalescing overlapping requests.
    pub(crate) fn refresh_held_merges_in(&mut self, agent_dir: PathBuf, cx: &mut Context<Self>) {
        if self.lead.is_some() {
            return;
        }
        let Some(session_id) = self.session_id.clone() else {
            if !self.held_merges.is_empty() {
                self.held_merges.clear();
                self.held_merges_revision += 1;
                cx.emit(AgentSessionEvent::FlockChanged);
                cx.notify();
            }
            return;
        };
        if self.held_merges_refresh.is_some() {
            self.held_merges_dirty = Some(agent_dir);
            return;
        }
        self.held_merges_dirty = None;
        let job = cx.background_executor().spawn({
            let session_id = session_id.clone();
            async move { dove_agent::isolation::held_merges(&agent_dir, &session_id) }
        });
        self.held_merges_refresh = Some(cx.spawn(async move |this, cx| {
            let held = job.await;
            let _ = this.update(cx, |this, cx| {
                this.held_merges_refresh = None;
                if this.set_held_merges_if_same(&session_id, held) {
                    cx.emit(AgentSessionEvent::FlockChanged);
                    cx.notify();
                }
                if let Some(next_dir) = this.held_merges_dirty.take() {
                    this.refresh_held_merges_in(next_dir, cx);
                }
            });
        }));
    }

    fn set_held_merges_if_same(&mut self, session_id: &str, held: Vec<dove_agent::isolation::HeldMerge>) -> bool {
        if self.session_id.as_deref() != Some(session_id) || self.held_merges == held {
            return false;
        }
        self.held_merges = held;
        self.held_merges_revision += 1;
        true
    }

    #[cfg(test)]
    pub(crate) fn set_held_merges_for_test(&mut self, held: Vec<dove_agent::isolation::HeldMerge>, cx: &mut Context<Self>) {
        self.held_merges = held;
        self.held_merges_revision += 1;
        cx.emit(AgentSessionEvent::FlockChanged);
        cx.notify();
    }

    /// Whether a worker's held change was merged into the tree.
    pub fn merged_held(&self) -> bool {
        self.merged_held
    }

    /// The user merged `worker`'s held change into the tree: its edits join
    /// the session's change now, after every edit before (an edit's place
    /// among the session's is its number for good).
    pub fn worker_merged(&mut self, worker: &str, cx: &mut Context<Self>) {
        self.apply_worker_merged(worker, dove_agents::native::agent_dir(), cx);
    }

    /// The user discarded `worker`'s held change: drop its held edits and
    /// clear its held entry so the UI updates immediately.
    pub fn worker_discarded(&mut self, worker: &str, cx: &mut Context<Self>) {
        self.apply_worker_discarded(worker, dove_agents::native::agent_dir(), cx);
    }

    fn apply_worker_merged(&mut self, worker: &str, agent_dir: Option<PathBuf>, cx: &mut Context<Self>) {
        let edits_moved = self.merge_worker_edits(worker);
        let before = self.held_merges.len();
        self.held_merges.retain(|held| held.worker != worker);
        let had_held = self.held_merges.len() != before;
        if had_held {
            self.held_merges_revision += 1;
            self.merged_held = true;
        }
        if edits_moved || had_held {
            cx.emit(AgentSessionEvent::FlockChanged);
            cx.notify();
        }
        // Merging one worker can turn another held worker's clean status into a conflict.
        if !self.held_merges.is_empty()
            && let Some(agent_dir) = agent_dir
        {
            self.refresh_held_merges_in(agent_dir, cx);
        }
    }

    fn apply_worker_discarded(&mut self, worker: &str, agent_dir: Option<PathBuf>, cx: &mut Context<Self>) {
        let edits_removed = self.discard_worker_edits(worker);
        let before = self.held_merges.len();
        self.held_merges.retain(|held| held.worker != worker);
        let had_held = self.held_merges.len() != before;
        if had_held {
            self.held_merges_revision += 1;
        }
        if edits_removed || had_held {
            cx.emit(AgentSessionEvent::FlockChanged);
            cx.notify();
        }
        if !self.held_merges.is_empty()
            && let Some(agent_dir) = agent_dir
        {
            self.refresh_held_merges_in(agent_dir, cx);
        }
    }

    /// Merge (`merge == true`) or discard (`merge == false`) `worker`'s held
    /// isolated change on the background executor, updating session state and
    /// showing a notice in `window`.
    pub fn settle_held_merge(&mut self, worker: &str, merge: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            crate::workspace::notify(window, cx, crate::project::NoticeLevel::Error, "No configuration folder for held changes");
            return;
        };
        let window_handle = window.window_handle();
        let name = worker.to_string();
        self.settle_held_merge_in(agent_dir, worker, merge, cx, move |result, cx| {
            let (level, text) = match (&result, merge) {
                (Ok(files), true) => (
                    crate::project::NoticeLevel::Success,
                    format!(
                        "Merged {name}'s change: {}",
                        if files.len() == 1 { "1 file".into() } else { format!("{} files", files.len()) }
                    ),
                ),
                (Ok(_), false) => (crate::project::NoticeLevel::Info, format!("Discarded {name}'s change")),
                (Err(error), true) => (crate::project::NoticeLevel::Error, format!("Couldn't merge {name}'s change: {error}")),
                (Err(error), false) => (crate::project::NoticeLevel::Error, format!("Couldn't discard {name}'s change: {error}")),
            };
            if result.is_ok()
                && merge
                && let Some(project) = cx.try_global::<PaneDeps>().map(|deps| deps.project.clone())
            {
                project.update(cx, |project, cx| {
                    project.reindex(cx);
                    project.refresh_git(cx);
                });
            }
            let _ = window_handle.update(cx, |_, window, cx| crate::workspace::notify(window, cx, level, text));
        });
    }

    /// Background-executor merge or discard of `worker`'s held change under
    /// `agent_dir`, invoking `on_done` once finished on the foreground thread.
    pub(crate) fn settle_held_merge_in(
        &mut self,
        agent_dir: PathBuf,
        worker: &str,
        merge: bool,
        cx: &mut Context<Self>,
        on_done: impl FnOnce(Result<Vec<String>, String>, &mut App) + 'static,
    ) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        let name = worker.to_string();
        if self.held_merges_busy.contains_key(&name) {
            return;
        }
        let action = if merge { HeldMergeAction::Merging } else { HeldMergeAction::Discarding };
        self.held_merges_busy.insert(name.clone(), action);
        cx.notify();
        let job = cx.background_executor().spawn({
            let name = name.clone();
            let agent_dir = agent_dir.clone();
            async move {
                if merge {
                    dove_agent::isolation::merge_held(&agent_dir, &session_id, &name)
                } else {
                    dove_agent::isolation::discard_held(&agent_dir, &session_id, &name).map(|()| Vec::new())
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.held_merges_busy.remove(&name);
                if result.is_ok() {
                    if merge {
                        this.apply_worker_merged(&name, Some(agent_dir), cx);
                    } else {
                        this.apply_worker_discarded(&name, Some(agent_dir), cx);
                    }
                } else {
                    this.refresh_held_merges_in(agent_dir, cx);
                    cx.notify();
                }
                on_done(result, cx);
            });
        })
        .detach();
    }

    /// [`Self::worker_merged`]'s bookkeeping; whether any edit moved.
    fn merge_worker_edits(&mut self, worker: &str) -> bool {
        let (mut merged, rest): (Vec<WorkerEdit>, Vec<WorkerEdit>) =
            std::mem::take(&mut self.worker_edits).into_iter().partition(|edit| edit.held && &*edit.agent == worker);
        self.worker_edits = rest;
        for edit in &mut merged {
            edit.held = false;
            edit.after_item = self.items.len();
        }
        let moved = !merged.is_empty();
        self.merged_held |= moved;
        self.worker_edits.extend(merged);
        moved
    }

    /// [`Self::worker_discarded`]'s bookkeeping: drop `worker`'s held edits so
    /// a later revival and merge never resurrects discarded edits.
    fn discard_worker_edits(&mut self, worker: &str) -> bool {
        let before = self.worker_edits.len();
        self.worker_edits.retain(|edit| !(edit.held && &*edit.agent == worker));
        self.worker_edits.len() != before
    }

    /// The id of the backend's saved session, once it has one (Native).
    pub fn session_id(&self) -> Option<&Arc<str>> {
        self.session_id.as_ref()
    }

    /// Side-thread metadata when this session was forked via `/btw`.
    pub fn side_thread(&self) -> Option<&SideThread> {
        self.side_thread.as_ref()
    }

    /// Active 1-hop parent session id while this session is an unpromoted
    /// `/btw` side thread; `None` for normal or promoted standalone tasks.
    pub fn side_thread_root(&self) -> Option<&Arc<str>> {
        self.side_thread.as_ref().and_then(SideThread::active_root)
    }

    /// True while this session is an unpromoted `/btw` side thread.
    pub fn is_unpromoted_side_thread(&self) -> bool {
        self.side_thread.as_ref().is_some_and(|side| !side.promoted)
    }

    /// Initial `/btw` prompt waiting for backend replay, if any.
    pub fn initial_prompt_preview(&self) -> Option<&str> {
        self.pending_initial_prompt.as_ref().map(|(text, _)| text.as_str())
    }

    /// The approval mode a reopened chat kept and runs on (`yolo`, `write`,
    /// `ask`): `None` until its runtime says, `Some(None)` when it kept none.
    pub fn kept_approval_mode(&self) -> Option<Option<&str>> {
        self.kept_approval_mode.as_ref().map(Option::as_deref)
    }

    /// When subagent `id` first appeared in `Event::Subagents`, and when it
    /// last reported a finished status (cleared when it works again);
    /// `None` for an unknown id.
    pub fn subagent_span(&self, id: &str) -> Option<(Instant, Option<Instant>)> {
        self.subagent_spans.get(id).copied()
    }

    /// Worker `name`'s transcript, when any of it arrived or was asked for.
    pub fn worker_session(&self, name: &str) -> Option<&Entity<AgentSession>> {
        self.workers.iter().find(|worker| &*worker.name == name).map(|worker| &worker.session)
    }

    /// Whether worker `name`'s saved transcript is still being loaded for
    /// watching ([`Self::watch_worker`]): until it is, its items are not
    /// where they will be.
    pub fn worker_loading(&self, name: &str) -> bool {
        self.workers.iter().any(|worker| &*worker.name == name && worker._load.is_some())
    }

    /// Worker `name`'s transcript for watching. The first time it is
    /// watched, its saved transcript is loaded in the background and put
    /// before what arrived live: all of it when nothing did (it finished or
    /// was interrupted before this session saw it), else the part before
    /// the prompt the live part opens with (it was revived after dove
    /// reopened, and only its work since shows live).
    pub fn watch_worker(&mut self, name: &Arc<str>, cx: &mut Context<Self>) -> Entity<AgentSession> {
        let ix = self.worker_index(name, cx);
        let session_id = self.session_id.clone();
        let worker = &mut self.workers[ix];
        let session = worker.session.clone();
        if !worker.asked
            && let Some(session_id) = session_id
        {
            worker.asked = true;
            let agent = name.clone();
            let load = cx.background_executor().spawn(async move { dove_agents::native::worker_transcript(&session_id, &agent) });
            let target = session.downgrade();
            let agent = name.clone();
            worker._load = Some(cx.spawn(async move |this, cx| {
                let result = load.await;
                let _ = this.update(cx, |this, cx| {
                    let replayed = target.update(cx, |worker, cx| worker.load_replay(result, cx)).unwrap_or(false);
                    if let Some(worker) = this.workers.iter_mut().find(|worker| worker.name == agent) {
                        worker.replayed = replayed;
                        worker._load = None;
                    }
                    // The task's chat draws its agents' work from it.
                    this.outbox.push(AgentSessionEvent::FlockChanged);
                    this.flush(cx);
                });
            }));
        }
        session
    }

    /// Index of worker `name` in [`Self::workers`], made (empty) if new.
    fn worker_index(&mut self, name: &Arc<str>, cx: &mut Context<Self>) -> usize {
        if let Some(ix) = self.workers.iter().position(|worker| worker.name == *name) {
            return ix;
        }
        let (info, cwd) = (self.info.clone(), self.cwd.clone());
        let title = SharedString::from(name.to_string());
        let lead = cx.weak_entity();
        let session = cx.new(|_| {
            let mut worker = AgentSession::blank(info, cwd);
            worker.title = Some(title);
            worker.lead = Some(lead);
            worker
        });
        self.workers.push(Worker { name: name.clone(), session, asked: false, replayed: false, _load: None });
        self.workers.len() - 1
    }

    /// The workers' events of the batch just applied, grouped by worker in
    /// the order each first appeared, each worker's in arrival order.
    fn take_worker_events(&mut self) -> Vec<(Arc<str>, Vec<Event>)> {
        let mut grouped: Vec<(Arc<str>, Vec<Event>)> = Vec::new();
        for (agent, event) in self.worker_inbox.drain(..) {
            match grouped.iter_mut().find(|(name, _)| *name == agent) {
                Some((_, events)) => events.push(event),
                None => grouped.push((agent, vec![event])),
            }
        }
        grouped
    }

    /// Apply the workers' events of the batch to their transcripts.
    fn deliver_to_workers(&mut self, cx: &mut Context<Self>) {
        for (agent, mut events) in self.take_worker_events() {
            let ix = self.worker_index(&agent, cx);
            self.workers[ix].session.update(cx, |worker, cx| worker.apply_batch(&mut events, cx));
        }
    }

    /// A worker's saved transcript arrived: put what of it isn't live
    /// ([`saved_before_live`]) before whatever arrived live. True when it
    /// was all of the transcript (nothing had arrived live).
    fn load_replay(&mut self, result: anyhow::Result<Vec<(Item, i64)>>, cx: &mut Context<Self>) -> bool {
        let (items, replayed) = match result {
            Ok(saved) => {
                let saved: Vec<(Item, SystemTime)> = saved
                    .into_iter()
                    .map(|(item, at_ms)| (item, std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).unwrap_or_default())))
                    .collect();
                let live = !self.items.is_empty();
                let items = saved_before_live(saved, &self.items);
                if items.is_empty() {
                    return false;
                }
                (items, !live)
            }
            Err(err) => {
                log::warn!("loading {}'s transcript failed: {err:#}", self.title());
                let notice = Item::Notice {
                    id: "replay-error".into(),
                    level: ItemNoticeLevel::Warning,
                    text: format!("Couldn't load {}'s saved transcript: {err:#}", self.title()),
                };
                (vec![(notice, SystemTime::now())], false)
            }
        };
        self.prepend_items(items);
        self.flush(cx);
        replayed
    }

    /// Put `items` (each with when it was added) before the transcript,
    /// reported as everything removed and added again.
    fn prepend_items(&mut self, items: Vec<(Item, SystemTime)>) {
        let live = std::mem::take(&mut self.items);
        let times = std::mem::take(&mut self.times);
        let old_len = live.len();
        self.index.clear();
        self.work.clear();
        for (item, time) in items.into_iter().chain(live.into_iter().zip(times)) {
            self.push_item_at(item, time);
        }
        if old_len > 0 {
            self.outbox.push(AgentSessionEvent::ItemsRemoved(0..old_len));
        }
        self.outbox.push(AgentSessionEvent::ItemsAdded(0..self.items.len()));
    }

    /// When each item was added, parallel to [`Self::items`].
    pub fn times(&self) -> &[SystemTime] {
        &self.times
    }

    /// When thinking item `id` streamed its last words, live.
    pub fn thought_end(&self, id: &ItemId) -> Option<SystemTime> {
        self.thought_ends.get(id).copied()
    }

    /// When a turn ended right after item `id`, live.
    pub fn turn_end(&self, id: &ItemId) -> Option<SystemTime> {
        self.turn_ends.get(id).copied()
    }

    /// When call `id` started running after it waited, live.
    pub fn ran_from(&self, id: &ItemId) -> Option<SystemTime> {
        self.ran_from.get(id).copied()
    }

    /// How long call `id` has run: since it started running after it
    /// waited, else since it was first seen; `None` for a call not seen
    /// running.
    pub fn running_for(&self, id: &ItemId) -> Option<Duration> {
        let ran = self.ran_from.get(id).and_then(|from| from.elapsed().ok());
        ran.or_else(|| self.tool_started.get(id).map(Instant::elapsed))
    }

    /// The files the agent changed and read, where it is editing and what
    /// it did, derived from its tool calls as they arrive.
    pub fn work(&self) -> &SessionWork {
        &self.work
    }

    pub fn last_activity(&self) -> Instant {
        self.last_activity
    }

    pub fn started_at(&self) -> Instant {
        self.started_at
    }

    /// How long the task has run, including the span recorded across its
    /// replayed items when reopened after a restart or crash.
    pub fn elapsed(&self) -> Duration {
        self.elapsed_at(Instant::now())
    }

    pub fn elapsed_at(&self, now: Instant) -> Duration {
        self.prior_elapsed.saturating_add(now.saturating_duration_since(self.started_at))
    }

    /// When the running turn started, while one runs.
    pub fn turn_started(&self) -> Option<Instant> {
        self.turn_started
    }

    /// Waiting on the user: the backend says so or an approval is pending
    /// (a busy provider's "Waiting on …" goes on by itself: not one).
    pub fn needs_you(&self) -> bool {
        self.status == Status::NeedsYou || self.approvals.iter().any(|approval| !crate::flow_runs::trouble::waits_by_itself(&approval.id))
    }

    /// True while a turn runs (or the user is being asked something in one).
    pub fn is_working(&self) -> bool {
        matches!(self.status, Status::Working | Status::NeedsYou)
    }

    /// Whether this session's Flock flow has a live (unsettled) run.
    pub fn has_live_flow_run(&self) -> bool {
        !matches!(self.status, Status::Failed(_) | Status::Exited | Status::Interrupted)
            && self.flow.as_ref().is_some_and(FlowView::running)
    }

    /// A new prompt would wait: a turn runs, a flow run is still active
    /// (such as post-entry steps running after the entry agent finished),
    /// the context is being compacted, or a prompt was just sent and its
    /// turn has not started. A lead held for its agents ([`Self::is_held`])
    /// takes it at once.
    pub fn is_busy(&self) -> bool {
        ((self.is_working() || self.has_live_flow_run()) && !self.held) || self.compacting.is_some() || self.prompt_pending
    }

    /// Its own turn is over and it holds for the agents it started: still
    /// working (the task, the board, the counts say so), but a message
    /// starts its next turn now rather than waiting in the queue.
    pub fn is_held(&self) -> bool {
        self.held && self.is_working()
    }

    /// Whether the backend is still there to take commands.
    pub fn is_live(&self) -> bool {
        self.session.is_some() || self.starting
    }

    /// Send `text` with `attachments` as a new prompt, or queue it while
    /// the session is busy; the queue sends it when the session goes idle.
    pub fn prompt(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.submit_core(text, attachments);
        self.flush(cx);
    }

    /// Send `text` now: it steers the running turn (delivered at its next
    /// step), or starts one when the session is idle.
    pub fn steer(&mut self, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        self.steer_core(text, attachments);
        self.flush(cx);
    }

    /// Queued prompt `ix`, sent now as a steer (its "Send now").
    pub fn send_queued_now(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.queue.len() {
            let queued = self.queue.remove(ix);
            self.outbox.push(AgentSessionEvent::QueueChanged);
            self.steer_core(queued.text, queued.attachments);
        }
        self.flush(cx);
    }

    /// Take queued prompt `ix` out of the queue (its remove).
    pub fn take_queued(&mut self, ix: usize, cx: &mut Context<Self>) -> Option<QueuedPrompt> {
        if ix >= self.queue.len() {
            return None;
        }
        let queued = self.queue.remove(ix);
        self.outbox.push(AgentSessionEvent::QueueChanged);
        self.flush(cx);
        Some(queued)
    }

    /// Compact the context now.
    pub fn compact(&mut self, cx: &mut Context<Self>) {
        self.send_core(Command::Compact);
        self.flush(cx);
    }

    /// Stop what runs. A stop ends what you paused of the task and its
    /// wait for a free slot too: its queued prompt is never sent, and its
    /// next prompt isn't held.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.send_core(Command::Cancel);
        let id = cx.entity_id();
        if crate::tasks::forget_pause(id, cx) {
            self.send_core(Command::Hold { agent: None, held: false });
        }
        crate::ai::queue::forget(id, cx);
        self.flush(cx);
    }

    /// Send `command` as it is; false when the backend is gone (a notice
    /// says so in the transcript).
    pub fn command(&mut self, command: Command, cx: &mut Context<Self>) -> bool {
        let sent = self.send_core(command);
        self.flush(cx);
        sent
    }

    /// Answer the approval `approval` with `option`. A worker's transcript
    /// has no backend: its lead answers (once this update is over, as the
    /// lead resolves the request here too).
    pub fn respond(&mut self, approval: Arc<str>, option: Arc<str>, cx: &mut Context<Self>) {
        if self.session.is_none()
            && let Some(lead) = self.lead.clone()
        {
            cx.defer(move |cx| {
                let _ = lead.update(cx, |lead, cx| lead.respond(approval, option, cx));
            });
            return;
        }
        let sent = self.send_core(Command::Respond { approval: approval.clone(), option });
        if !sent {
            self.flush(cx);
            return;
        }
        let mut batch = vec![Event::ApprovalResolved { id: approval.clone() }];
        self.apply_batch(&mut batch, cx);
        // A worker's request shows in its own transcript too.
        for worker in &self.workers {
            if worker.session.read(cx).approvals.iter().any(|pending| pending.id == approval) {
                let mut batch = vec![Event::ApprovalResolved { id: approval.clone() }];
                worker.session.update(cx, |worker, cx| worker.apply_batch(&mut batch, cx));
            }
        }
    }

    /// Answer a guard's pause (approval `approval`): go on, change approach
    /// with the user's direction, or stop the turn.
    pub fn answer_guard(&mut self, approval: Arc<str>, answer: GuardAnswer, cx: &mut Context<Self>) {
        if !self.send_core(Command::GuardAnswer { approval: approval.clone(), answer }) {
            self.flush(cx);
            return;
        }
        let mut batch = vec![Event::ApprovalResolved { id: approval.clone() }];
        self.apply_batch(&mut batch, cx);
        for worker in &self.workers {
            if worker.session.read(cx).approvals.iter().any(|pending| pending.id == approval) {
                let mut batch = vec![Event::ApprovalResolved { id: approval.clone() }];
                worker.session.update(cx, |worker, cx| worker.apply_batch(&mut batch, cx));
            }
        }
    }

    /// The Flock flow it runs and its current or last run; `None` until the
    /// backend names it (or for an agent without flows).
    pub fn flow(&self) -> Option<&FlowView> {
        self.flow.as_ref()
    }

    /// The flow it was given; `None`: the one the project resolves to.
    pub fn flow_choice(&self) -> Option<&FlowChoice> {
        self.flow_choice.as_ref()
    }

    /// A Flock flow switch queued for after the current turn, if one hasn't
    /// loaded yet.
    pub fn pending_flow(&self) -> Option<&FlowChoice> {
        self.pending_flow.as_ref()
    }

    /// Run the task on `flow` from its next prompt, keeping the history
    /// (the task's + › Flow). While a turn runs, the backend queues the
    /// switch and installs it once the turn settles.
    pub fn set_flow(&mut self, flow: FlowChoice, cx: &mut Context<Self>) {
        if self.send_core(Command::SetFlow { flow: flow.clone() }) {
            self.flow_choice = Some(flow.clone());
            if self.flow.is_some() || self.starting {
                self.pending_flow = Some(flow);
            }
            self.outbox.push(AgentSessionEvent::FlowChanged);
        }
        self.flush(cx);
    }

    /// A trigger other than the prompt fired: run the flow from `trigger`.
    pub fn fire(&mut self, trigger: Arc<str>, payload: TriggerPayload, cx: &mut Context<Self>) {
        self.send_core(Command::Fire { trigger, payload });
        self.flush(cx);
    }

    /// Change a run's budget (`None`: no limit); a paused run goes on.
    pub fn set_run_budget(&mut self, run: RunId, limit_usd: Option<f64>, cx: &mut Context<Self>) {
        self.send_core(Command::SetRunBudget { run, limit_usd });
        self.flush(cx);
    }

    pub fn set_model(&mut self, model: Arc<str>, cx: &mut Context<Self>) {
        if self.model.as_ref() == Some(&model) {
            return;
        }
        if self.send_core(Command::SetModel { model: model.clone() }) {
            self.model = Some(model);
        }
        self.flush(cx);
    }

    /// Rewind to just before the `user_index`th user message (0-based among
    /// the `Item::User`s in [`Self::items`]). When the agent confirms, that
    /// message and everything after it go (`ItemsRemoved`) and its text waits
    /// in [`Self::take_composer_text`]; otherwise a warning notice arrives.
    /// `files_undone`: the files that part changed were put back, so the
    /// agent isn't told they stay changed.
    pub fn rewind(&mut self, user_index: usize, files_undone: bool, cx: &mut Context<Self>) {
        self.pending_rewind = None;
        self.send_core(Command::Rewind { user_index, files_undone });
        self.flush(cx);
    }

    /// The text a rewind handed back for the composer, once.
    pub fn take_composer_text(&mut self) -> Option<String> {
        self.pending_composer_text.take()
    }

    /// The rewind done in the chat and not yet made final.
    pub fn pending_rewind(&self) -> Option<&PendingRewind> {
        self.pending_rewind.as_ref()
    }

    /// Hold `rewind` until the next message makes it final or it is undone;
    /// returns the one it replaces.
    pub fn set_pending_rewind(&mut self, rewind: Option<PendingRewind>, cx: &mut Context<Self>) -> Option<PendingRewind> {
        let before = std::mem::replace(&mut self.pending_rewind, rewind);
        cx.notify();
        before
    }

    /// The session goes away with a rewind not made final (closed, or dove
    /// quitting): undo it, so the files are as the agent's context says.
    fn undo_pending_rewind(&mut self) {
        if let Some(rewind) = self.pending_rewind.take() {
            for error in put_back(&rewind.restored) {
                log::error!("undoing a rewind not made final: {error}");
            }
        }
    }

    /// What dove's closing cut off, while the session waits to be resumed;
    /// `None` once it goes on.
    pub fn interruption(&self) -> Option<Interruption> {
        (self.status == Status::Interrupted && !self.prompt_pending && self.is_live())
            .then(|| Interruption { agents: self.subagents.iter().filter(|agent| agent.status == Status::Interrupted).count() })
    }

    /// "Retry now": a turn waiting out a provider error (an outage, a rate
    /// limit) retries at once instead of at the end of its wait.
    pub fn retry_now(&mut self, cx: &mut Context<Self>) {
        if self.is_working() {
            self.send_core(Command::Resume);
        }
        self.flush(cx);
    }

    /// Go on from where dove's closing stopped the session, its own turn and
    /// every agent under it: at once when it already waits for it, else as
    /// soon as a chat being reopened reports that dove's closing cut it off
    /// (a chat that turns out not to have been cut off just opens).
    pub fn resume_once_reopened(&mut self, cx: &mut Context<Self>) {
        self.resume_once_reopened_core();
        self.flush(cx);
    }

    fn resume_once_reopened_core(&mut self) {
        if self.status == Status::Starting {
            self.resume_asked = true;
        } else {
            self.resume_core();
        }
    }

    fn resume_core(&mut self) {
        if self.interruption().is_some() && self.send_core(Command::Resume) {
            // Until the backend answers, as after a prompt.
            self.prompt_pending = true;
            self.outbox.push(AgentSessionEvent::StatusChanged);
        }
    }

    /// The first status of a reopened chat. With Resume interrupted agents
    /// on, dove reopened it by itself and it is interrupted: it goes on by
    /// itself, marked until a turn of it ends. Interrupted with that mark
    /// still set, it was cut off again while it went on by itself, and
    /// what it ran may be why: it waits for the user and says so, so a
    /// crash doesn't repeat on every start.
    fn reopened(&mut self) {
        // A reopened chat whose run had agents: their edits come back too.
        self.worker_edits_wanted = self.lead.is_none() && self.session_id.is_some() && !self.subagents.is_empty();
        let resumes_itself = std::mem::take(&mut self.resumes_itself);
        let resume_asked = std::mem::take(&mut self.resume_asked);
        if self.status != Status::Interrupted {
            return;
        }
        // (Whoever resumes it, the turn's end clears the mark.)
        self.auto_resumed = match (&self.auto_resume, &self.session_id) {
            (Some(marks), Some(id)) => marks.marked(id),
            _ => false,
        };
        // The user asked for it: no mark to hold it back.
        if resume_asked {
            self.resume_core();
            return;
        }
        if !resumes_itself {
            return;
        }
        if self.auto_resumed {
            self.push_item(Item::Notice {
                id: "auto-resume-held".into(),
                level: ItemNoticeLevel::Warning,
                text: "Not resumed by itself: dove closed again while this chat last went on by itself, and what it \
                       ran may be why. Resume when you're ready."
                    .into(),
            });
            return;
        }
        // Without its mark, nothing would stop a crash from repeating.
        let (Some(marks), Some(id)) = (&self.auto_resume, &self.session_id) else { return };
        if let Err(error) = marks.mark(id) {
            log::warn!("can't mark session {id} as resumed by itself, so it isn't: {error}");
            return;
        }
        self.auto_resumed = true;
        self.resume_core();
    }

    /// A turn of the session ended: it is no longer going on by itself.
    fn unmark_auto_resumed(&mut self) {
        self.auto_resumed = false;
        if let (Some(marks), Some(id)) = (&self.auto_resume, &self.session_id) {
            marks.clear(id);
        }
    }

    /// Graduate this `/btw` side thread into a standalone task in place,
    /// without restarting or interrupting its running backend.
    pub(crate) fn promote_side_thread(&mut self, cx: &mut Context<Self>) {
        if let Some(side) = &mut self.side_thread {
            side.root_session_id = None;
            side.promoted = true;
        }
        if self.is_live() {
            self.send_core(Command::PromoteSideThread);
        }
        self.outbox.push(AgentSessionEvent::StatusChanged);
        self.flush(cx);
    }

    /// Close the backend and stop listening to it; a rewind not made final
    /// is undone.
    fn shut_down(&mut self, cx: &mut Context<Self>) {
        self.undo_pending_rewind();
        self.events_task = None;
        self.close_core();
        self.flush(cx);
    }

    /// The backend is ended on purpose ([`Self::end_core`]): nothing it had
    /// will come back, so nothing waits for it (a block that stays open on
    /// the closed session must not show a prompt as queued or a steer as on
    /// its way).
    fn close_core(&mut self) {
        if !self.end_core() {
            return;
        }
        let waited = self.deliveries.clear();
        if waited || !self.queue.is_empty() {
            self.queue.clear();
            self.outbox.push(AgentSessionEvent::QueueChanged);
        }
        if !matches!(self.status, Status::Failed(_)) {
            self.status = Status::Exited;
            self.outbox.push(AgentSessionEvent::StatusChanged);
        }
        if self.flow.as_mut().is_some_and(|flow| flow.finalize_on_exit(None, Instant::now())) {
            self.outbox.push(AgentSessionEvent::FlowChanged);
        }
    }

    /// End the backend on purpose: what runs is stopped first, so it is not
    /// taken for work dove's closing cut off (dropping the session alone is
    /// what dove quitting does). False when there was none.
    fn end_core(&mut self) -> bool {
        self.pending_commands.clear();
        if let Some(session) = self.session.take() {
            self.starting = false;
            let _ = session.send(Command::Cancel);
            return true;
        }
        std::mem::take(&mut self.starting)
    }

    /// Emit what the outbox holds and redraw.
    fn flush(&mut self, cx: &mut Context<Self>) {
        for event in self.outbox.drain(..) {
            cx.emit(event);
        }
        cx.notify();
    }

    /// Enter: queue while busy, else send.
    fn submit_core(&mut self, text: String, attachments: Vec<Attachment>) {
        let text = text.trim_end().to_string();
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        self.pending_rewind = None;
        if self.is_busy() && self.is_live() {
            self.queue.push(QueuedPrompt { text, attachments });
            self.outbox.push(AgentSessionEvent::QueueChanged);
        } else {
            self.dispatch(text, attachments, Route::Prompt);
        }
    }

    /// Ctrl+Enter / Send now: steer a running turn, else start one. During
    /// a compaction with no turn running it waits at the front of the queue.
    fn steer_core(&mut self, text: String, attachments: Vec<Attachment>) {
        let text = text.trim_end().to_string();
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        self.pending_rewind = None;
        if self.is_working() && !self.held {
            self.dispatch(text, attachments, Route::Steer);
        } else if self.is_busy() && self.is_live() {
            self.queue.insert(0, QueuedPrompt { text, attachments });
            self.outbox.push(AgentSessionEvent::QueueChanged);
        } else {
            self.dispatch(text, attachments, Route::Prompt);
        }
    }

    /// Send the first queued prompt once the session is idle.
    fn pump_queue(&mut self) {
        if self.queue.is_empty() || self.is_busy() || !self.is_live() {
            return;
        }
        let next = self.queue.remove(0);
        self.outbox.push(AgentSessionEvent::QueueChanged);
        self.dispatch(next.text, next.attachments, Route::Queue);
    }

    /// Send a prompt (or a steer) by `route` and show it as a user item.
    fn dispatch(&mut self, text: String, attachments: Vec<Attachment>, route: Route) -> bool {
        let steer = route == Route::Steer;
        let command = if steer {
            Command::Steer { text: text.clone(), attachments: attachments.clone() }
        } else {
            Command::Prompt { text: text.clone(), attachments: attachments.clone() }
        };
        if !self.send_core(command) {
            return false;
        }
        if !steer {
            self.prompt_pending = true;
        }
        self.user_items += 1;
        let id: ItemId = format!("user-{}", self.user_items).into();
        self.deliveries.sent(route, id.clone(), &text, attachments.len());
        if steer {
            self.outbox.push(AgentSessionEvent::QueueChanged);
        }
        let ix = self.push_item(Item::User { id, text, attachments });
        self.outbox.push(AgentSessionEvent::ItemsAdded(ix..ix + 1));
        true
    }

    /// Queue `command`; when the backend is gone, say so in the transcript
    /// (reported through the outbox).
    fn send_core(&mut self, command: Command) -> bool {
        if self.session.is_none() && self.starting {
            self.pending_commands.push(command);
            return true;
        }
        let result = match &self.session {
            Some(session) => session.send(command),
            None => Err(anyhow::anyhow!("agent session has ended")),
        };
        match result {
            Ok(()) => true,
            Err(err) => {
                let ix = self.push_item(Item::Notice {
                    id: format!("send-error-{}", self.items.len()).into(),
                    level: ItemNoticeLevel::Error,
                    text: format!("{err:#}"),
                });
                self.outbox.push(AgentSessionEvent::ItemsAdded(ix..ix + 1));
                false
            }
        }
    }

    fn push_item(&mut self, item: Item) -> usize {
        self.push_item_at(item, SystemTime::now())
    }

    fn push_item_at(&mut self, item: Item, time: SystemTime) -> usize {
        let ix = self.items.len();
        self.index.insert(item.id().clone(), ix);
        self.items.push(item);
        self.times.push(time);
        self.observe_work(ix);
        ix
    }

    /// Bring [`Self::work`] up to date with item `ix`, just added or replaced.
    fn observe_work(&mut self, ix: usize) {
        let Self { work, items, times, cwd, .. } = self;
        work.observe(ix, items, times[ix], cwd);
    }

    /// Drop item `ix` and everything after it.
    fn truncate_items(&mut self, ix: usize) {
        self.pending_rewind = None;
        self.items.truncate(ix);
        self.times.truncate(ix);
        // Echo aliases point into the dropped range too.
        self.index.retain(|_, item| *item < ix);
        let index = &self.index;
        self.tool_started.retain(|id, _| index.contains_key(id));
        self.ran_from.retain(|id, _| index.contains_key(id));
        self.deliveries.retain(|sent| index.contains_key(&sent.item));
        // Compactions and workers' edits of the dropped turns go with them.
        self.compactions.retain(|compaction| compaction.at < ix);
        if let Some(compacting) = &mut self.compacting {
            compacting.at = compacting.at.min(ix);
        }
        self.worker_edits.retain(|edit| edit.after_item <= ix);
        // The work refers to items by index: derive it again from those left.
        self.work.clear();
        for ix in 0..self.items.len() {
            self.observe_work(ix);
        }
    }

    /// Index of the `turn`th user item (0-based), or the end of the items
    /// when there are not that many.
    fn turn_start(&self, turn: usize) -> usize {
        self.items.iter().enumerate().filter(|(_, item)| matches!(item, Item::User { .. })).nth(turn).map_or(self.items.len(), |(ix, _)| ix)
    }

    fn user_turns(&self) -> usize {
        self.items.iter().filter(|item| matches!(item, Item::User { .. })).count()
    }

    /// Note that item `ix` changed in this batch: `replaced` when the item was
    /// replaced, otherwise text was only appended to it.
    fn mark_changed(&mut self, ix: usize, replaced: bool) {
        // Deltas for one item arrive in runs, so the last entry catches
        // nearly every repeat; the batch's list is short otherwise.
        match self.changed.last_mut() {
            Some(last) if last.0 == ix => last.1 |= replaced,
            _ => match self.changed.iter_mut().find(|(changed, _)| *changed == ix) {
                Some(entry) => entry.1 |= replaced,
                None => self.changed.push((ix, replaced)),
            },
        }
    }

    fn apply_batch(&mut self, batch: &mut Vec<Event>, cx: &mut Context<Self>) {
        self.apply_events(batch);
        self.pump_queue();
        self.deliver_to_workers(cx);
        if std::mem::take(&mut self.worker_edits_wanted) {
            self.held_merges_wanted = false;
            self.read_saved_worker_edits(cx);
        } else if std::mem::take(&mut self.held_merges_wanted) {
            self.refresh_held_merges(cx);
        }
        self.flush(cx);
    }

    /// Read back, off the UI thread, the file changes the workers of this
    /// reopened chat made before dove closed, from their saved transcripts,
    /// so the task's changes ("From agents", Review, Undo) have them as
    /// they had while it ran: the backend's replay holds only the lead's
    /// own. One whose change waits for your review (or didn't merge) is
    /// held, as it was.
    fn read_saved_worker_edits(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.session_id.clone() else { return };
        let agents: Vec<Arc<str>> = self.subagents.iter().map(|agent| agent.id.clone()).collect();
        // What a worker brought back to work saves from now on arrives live.
        let before = SystemTime::now();
        let rev = self.held_merges_revision;
        let read_session_id = session_id.clone();
        let read = cx.background_spawn(async move {
            let held_merges =
                dove_agents::native::agent_dir().map(|dir| dove_agent::isolation::held_merges(&dir, &read_session_id)).unwrap_or_default();
            let saved = agents
                .into_iter()
                .filter_map(|agent| {
                    let items = dove_agents::native::worker_transcript(&read_session_id, &agent).ok()?;
                    let held = held_merges.iter().any(|merge| *merge.worker == *agent);
                    Some(SavedWorkerEdits { agent, items, held })
                })
                .collect::<Vec<_>>();
            (held_merges, saved)
        });
        cx.spawn(async move |this, cx| {
            let (held_merges, saved) = read.await;
            let _ = this.update(cx, |this, cx| {
                let held_changed = this.held_merges_revision == rev
                    && this.held_merges_refresh.is_none()
                    && this.set_held_merges_if_same(&session_id, held_merges);
                let edits_changed = this.restore_worker_edits(saved, before);
                if held_changed || edits_changed {
                    this.outbox.push(AgentSessionEvent::FlockChanged);
                    this.flush(cx);
                }
            });
        })
        .detach();
    }

    /// Put `saved`'s finished edits from before `before` among the workers'
    /// edits, each in the turn that ran when it was made, ahead of those
    /// that arrived live; one already there is left alone. Whether any came
    /// back.
    fn restore_worker_edits(&mut self, saved: Vec<SavedWorkerEdits>, before: SystemTime) -> bool {
        let mut restored: Vec<(SystemTime, WorkerEdit)> = Vec::new();
        for SavedWorkerEdits { agent, items, held } in saved {
            let generation = self.worker_generations.get(&agent).copied().unwrap_or(0);
            for (item, at_ms) in items {
                let Item::Tool(call) = item else { continue };
                let at = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).unwrap_or_default());
                let edit = matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move);
                if !edit || call.status != ToolStatus::Done || at > before {
                    continue;
                }
                if self.worker_edits.iter().any(|known| known.agent == agent && known.call.id == call.id) {
                    continue;
                }
                let after_item = self.times.iter().filter(|time| **time <= at).count();
                restored.push((at, WorkerEdit { agent: agent.clone(), call, after_item, held, generation }));
            }
        }
        if restored.is_empty() {
            return false;
        }
        restored.sort_by_key(|(at, edit)| (edit.after_item, *at));
        let live = std::mem::take(&mut self.worker_edits);
        self.worker_edits = restored.into_iter().map(|(_, edit)| edit).chain(live).collect();
        true
    }

    /// Apply `batch` (draining it) and queue what it amounts to in
    /// [`Self::outbox`]: changes to existing items, the items appended, a
    /// status change, then an activity or a change of "needs you".
    fn apply_events(&mut self, batch: &mut Vec<Event>) {
        let start_len = self.items.len();
        // Items from here on are reported as added; a rewind lowers it.
        let mut added_from = start_len;
        let needed_you = self.needs_you();
        let mut total = Applied::default();
        let first_message = self.messages.len();
        for event in batch.drain(..) {
            let shown = self.items.len();
            let mut applied = self.apply(event, added_from);
            // An item of the agent's own work (not a notice, which the
            // loop adds for a failed compaction or request, say): it goes
            // on from what was delivered.
            if self.items.len() > shown && matches!(self.items.last(), Some(Item::Assistant { .. } | Item::Thinking { .. } | Item::Tool(_)))
            {
                applied.queue |= self.deliveries.agent_went_on();
            }
            added_from = added_from.min(self.items.len());
            total.activity |= applied.activity;
            total.status |= applied.status;
            total.queue |= applied.queue;
            total.compaction |= applied.compaction;
            total.flock |= applied.flock;
            total.flow |= applied.flow;
            total.guards |= applied.guards;
        }
        if added_from < start_len {
            self.changed.retain(|&(ix, _)| ix < added_from);
            self.outbox.push(AgentSessionEvent::ItemsRemoved(added_from..start_len));
        }
        for (ix, replaced) in self.changed.drain(..) {
            self.outbox.push(if replaced { AgentSessionEvent::ItemChanged(ix) } else { AgentSessionEvent::TextAppended(ix) });
        }
        if self.items.len() > added_from {
            self.outbox.push(AgentSessionEvent::ItemsAdded(added_from..self.items.len()));
        }
        if total.status {
            self.outbox.push(AgentSessionEvent::StatusChanged);
        }
        if total.queue {
            self.outbox.push(AgentSessionEvent::QueueChanged);
        }
        if total.compaction {
            self.outbox.push(AgentSessionEvent::CompactionChanged);
        }
        if total.flock {
            self.outbox.push(AgentSessionEvent::FlockChanged);
        }
        if total.flow {
            self.outbox.push(AgentSessionEvent::FlowChanged);
        }
        if total.guards {
            self.outbox.push(AgentSessionEvent::GuardsChanged);
        }
        for ix in first_message..self.messages.len() {
            self.outbox.push(AgentSessionEvent::Message(ix));
        }
        if total.activity {
            self.last_activity = Instant::now();
            self.outbox.push(AgentSessionEvent::Activity);
        } else if needed_you != self.needs_you() {
            self.outbox.push(AgentSessionEvent::NeedsYouChanged);
        }
    }

    /// Apply one event. Items at `added_from` and beyond were appended in
    /// this batch and are reported as added, not changed.
    fn apply(&mut self, event: Event, added_from: usize) -> Applied {
        let mut applied = Applied::default();
        match event {
            Event::Status(status) => {
                let reopening = self.status == Status::Starting;
                applied = self.set_status(status);
                if reopening && self.status != Status::Starting {
                    self.reopened();
                } else if self.auto_resumed && matches!(self.status, Status::Idle | Status::Done | Status::Failed(_)) {
                    // A turn of it ended: what it ran didn't take dove down.
                    self.unmark_auto_resumed();
                }
            }
            Event::ItemAdded(item) => {
                if is_live_turn_item(&item) && self.ensure_turn_started() {
                    applied.status = true;
                }
                if let Some(&ix) = self.index.get(item.id()) {
                    applied.activity = self.replace_item(ix, item, added_from);
                } else {
                    let echoed = match &item {
                        Item::User { text, .. } => {
                            let (shown, changed) = self.echoed_user_item(text);
                            applied.queue = changed;
                            shown
                        }
                        _ => None,
                    };
                    match echoed {
                        // The backend echoed a prompt dove already shows:
                        // its loop put the message into the conversation.
                        Some(ix) => {
                            self.index.insert(item.id().clone(), ix);
                        }
                        None => {
                            if let Item::Tool(call) = &item {
                                self.tool_started.insert(call.id.clone(), Instant::now());
                                applied.activity = true;
                            }
                            self.push_item(item);
                        }
                    }
                }
            }
            Event::TextDelta { id, delta } => {
                if self.ensure_turn_started() {
                    applied.status = true;
                }
                match self.index.get(&id) {
                    Some(&ix) => match &mut self.items[ix] {
                        Item::Assistant { text, .. } | Item::Thinking { text, .. } => {
                            text.push_str(&delta);
                            if let Item::Thinking { id, .. } = &self.items[ix] {
                                self.thought_ends.insert(id.clone(), SystemTime::now());
                            }
                            if ix < added_from {
                                self.mark_changed(ix, false);
                            }
                        }
                        other => log::warn!("text delta for non-text item {:?}", other.id()),
                    },
                    // A delta before its item: start an assistant message.
                    None => {
                        self.push_item(Item::Assistant { id, text: delta });
                    }
                }
            }
            Event::ItemUpdated(item) => {
                if is_live_turn_item(&item) && self.ensure_turn_started() {
                    applied.status = true;
                }
                match self.index.get(item.id()) {
                    Some(&ix) => applied.activity = self.replace_item(ix, item, added_from),
                    None => {
                        if let Item::Tool(call) = &item {
                            self.tool_started.insert(call.id.clone(), Instant::now());
                            applied.activity = true;
                        }
                        self.push_item(item);
                    }
                }
            }
            Event::ApprovalRequested(approval) => {
                // A wait that retries by itself (rate limited, sheet 151912)
                // asks nothing of you: the task stays Working.
                let asks = !crate::flow_runs::trouble::waits_by_itself(&approval.id);
                match self.approvals.iter_mut().find(|pending| pending.id == approval.id) {
                    Some(pending) => *pending = approval,
                    None => self.approvals.push_back(approval),
                }
                if asks && self.status != Status::NeedsYou {
                    self.status = Status::NeedsYou;
                    applied.status = true;
                }
                applied.activity = true;
            }
            Event::ApprovalResolved { id } => {
                self.approvals.retain(|pending| pending.id != id);
                let still_asks = self.approvals.iter().any(|pending| !crate::flow_runs::trouble::waits_by_itself(&pending.id));
                if !still_asks && self.status == Status::NeedsYou {
                    // The agent carries on with the turn; its next status
                    // event corrects this if not.
                    self.status = Status::Working;
                    applied.status = true;
                }
            }
            Event::Usage(usage) => self.usage = usage,
            Event::Models { current, available } => {
                self.model = current;
                self.models = available;
            }
            Event::Effort(effort) => self.effort = Some(effort),
            Event::Subagents(subagents) => {
                if self.subagents != subagents {
                    let now = Instant::now();
                    let mut topology_or_phase_changed = self.subagents.len() != subagents.len();
                    for agent in &subagents {
                        let prev = self.subagents.iter().find(|known| known.id == agent.id);
                        match prev {
                            Some(known) => {
                                if std::mem::discriminant(&known.status) != std::mem::discriminant(&agent.status) {
                                    topology_or_phase_changed = true;
                                }
                                // A finished or stopped worker restarting is a new run/life:
                                // advance its generation so a future `WorkerUnmerged` does not
                                // retroactively hide earlier cleanly-merged edits. Resuming an
                                // `Interrupted` worker stays in the same unmerged run.
                                if !is_running(&known.status) && known.status != Status::Interrupted && is_running(&agent.status) {
                                    *self.worker_generations.entry(agent.id.clone()).or_insert(0) += 1;
                                }
                            }
                            None => topology_or_phase_changed = true,
                        }
                        // One a resumed session lists again ran before.
                        let ran = Duration::from_millis(agent.ran_ms.unwrap_or_default());
                        let started = now.checked_sub(ran).unwrap_or(now);
                        let span = self.subagent_spans.entry(agent.id.clone()).or_insert((started, None));
                        if is_running(&agent.status) {
                            if let Some(ended) = span.1.take() {
                                // Resumed after finishing: keep prior active time
                                // without counting the idle gap in between.
                                let prior = ended.saturating_duration_since(span.0);
                                span.0 = now.checked_sub(prior).unwrap_or(now);
                            }
                        } else if span.1.is_none() {
                            span.1 = Some(now);
                        }
                    }
                    if topology_or_phase_changed {
                        self.held_merges_wanted = true;
                    }
                    self.subagents = subagents;
                    applied.flock = true;
                }
            }
            Event::AgentMessage { id, from, to, body, kind, reply_to, .. } => {
                self.messages.push(FlockMessage { id, from, to, body, kind, reply_to });
                applied.activity = true;
            }
            Event::TaskBoard { tasks } => {
                self.board = tasks;
                applied.flock = true;
            }
            // A worker's own transcript (its approvals also reach this
            // session's approval desk, relayed): applied to the worker's
            // session once the batch is through.
            Event::Worker { agent, event } => {
                // An agent this one started goes on: a message passed on to
                // them (a steer during a flow's run) has arrived.
                if matches!(&*event, Event::ItemAdded(item) if !matches!(item, Item::User { .. })) {
                    applied.queue = self.deliveries.a_worker_went_on();
                }
                self.worker_inbox.push((agent, *event));
            }
            Event::Deferred(deferred) => applied.queue = self.deliveries.deferred(&deferred),
            Event::WorkerTool { agent, call, held } => {
                // The worker's transcript has the same call; this keeps its
                // diff there even when the item arrives later. A replayed
                // transcript has other ids, so the call would show twice.
                if !self.workers.iter().any(|worker| worker.name == agent && worker.replayed) {
                    self.worker_inbox.push((agent.clone(), Event::ItemUpdated(Item::Tool(call.clone()))));
                }
                let generation = self.worker_generations.get(&agent).copied().unwrap_or(0);
                // Item ids are each agent's own (`dove-tool-3` in every
                // worker): the same call is the same agent's same life and id.
                match self
                    .worker_edits
                    .iter_mut()
                    .find(|edit| edit.agent == agent && edit.generation == generation && edit.call.id == call.id)
                {
                    Some(edit) => edit.call = call,
                    None => self.worker_edits.push(WorkerEdit { agent, call, after_item: self.items.len(), held, generation }),
                }
                applied.flock = true;
            }
            // Its current run stayed out of the tree: hold only edits from that run,
            // leaving earlier cleanly-merged lives intact.
            Event::WorkerUnmerged { agent } => {
                let generation = self.worker_generations.get(&agent).copied().unwrap_or(0);
                for edit in self.worker_edits.iter_mut().filter(|edit| edit.agent == agent && edit.generation == generation) {
                    edit.held = true;
                }
                self.held_merges_wanted = true;
                applied.flock = true;
            }
            Event::SessionId(id) => {
                if self.session_id.as_ref() != Some(&id) {
                    self.session_id = Some(id);
                    self.held_merges_wanted = true;
                }
            }
            Event::SideThread(mut side) => {
                if self.side_thread.as_ref().is_some_and(|current| current.promoted) {
                    side.promoted = true;
                    side.root_session_id = None;
                }
                self.side_thread = Some(side);
                if let Some((text, attachments)) = self.pending_initial_prompt.take() {
                    self.submit_core(text, attachments);
                }
                self.outbox.push(AgentSessionEvent::StatusChanged);
            }
            Event::ApprovalMode(mode) => {
                self.kept_approval_mode = Some(mode);
                self.outbox.push(AgentSessionEvent::ApprovalModeKept);
            }
            Event::ItemTimes(times) => {
                let mut bounds: Option<(i64, i64)> = None;
                for (id, at_ms) in times {
                    bounds = Some(match bounds {
                        Some((min, max)) => (min.min(at_ms), max.max(at_ms)),
                        None => (at_ms, at_ms),
                    });
                    if let Some(&ix) = self.index.get(&id)
                        && let Some(time) = self.times.get_mut(ix)
                    {
                        *time = std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(at_ms).unwrap_or_default());
                    }
                }
                if let Some((first, last)) = bounds {
                    self.prior_elapsed = Duration::from_millis(u64::try_from(last.saturating_sub(first)).unwrap_or_default());
                }
            }
            Event::Compaction(event) => {
                // Progress redraws the card (every batch does); the chat's
                // divider doesn't show it, so it isn't a compaction change.
                applied.compaction |= !matches!(event, CompactionEvent::Progress { .. });
                match event {
                    CompactionEvent::Started { turns } => {
                        self.compacting = Some(Compacting {
                            at: self.turn_start(turns),
                            turns,
                            started: Instant::now(),
                            messages: 0,
                            written: 0,
                            expected: 0,
                            writing_since: None,
                        });
                    }
                    CompactionEvent::Progress { messages, written, expected } => {
                        if let Some(compacting) = &mut self.compacting {
                            compacting.messages = messages;
                            compacting.expected = expected;
                            if written > 0 && compacting.writing_since.is_none() {
                                compacting.writing_since = Some((Instant::now(), written));
                            }
                            compacting.written = written;
                        }
                    }
                    CompactionEvent::Done { before, after, kept_turns, summary } => {
                        self.compacting = None;
                        let turns = self.user_turns().saturating_sub(kept_turns);
                        self.compactions.push(Compaction { at: self.turn_start(turns), turns, before, after, kept_turns, summary });
                    }
                    CompactionEvent::Failed { error } => {
                        self.compacting = None;
                        self.push_item(Item::Notice {
                            id: format!("compaction-failed-{}", self.items.len()).into(),
                            level: ItemNoticeLevel::Warning,
                            text: format!("Compaction failed: {error}"),
                        });
                    }
                }
            }
            Event::Title(title) if !self.renamed => {
                let title = title.trim();
                self.title = (!title.is_empty()).then(|| SharedString::from(title.to_string()));
            }
            Event::Title(_) => {}
            Event::Rewound { user_index, text } => {
                let ix =
                    self.items.iter().enumerate().filter(|(_, item)| matches!(item, Item::User { .. })).nth(user_index).map(|(ix, _)| ix);
                if let Some(ix) = ix {
                    self.truncate_items(ix);
                }
                self.pending_composer_text = Some(text);
            }
            // A Flock flow's snapshot and its run's live state (flow-design.md §3.11).
            Event::Flow(event) => {
                let started_run = matches!(event, FlowEvent::RunStarted { .. });
                let finished_outcome = match &event {
                    FlowEvent::RunFinished { outcome, .. } => Some(outcome.clone()),
                    _ => None,
                };
                let cleared_pending = matches!(event, FlowEvent::Loaded { .. }) && self.pending_flow.take().is_some();
                let needed_you = self.flow.as_ref().and_then(|flow| flow.run.as_ref()).is_some_and(RunView::needs_you);
                applied.flow = FlowView::apply(&mut self.flow, event, Instant::now()) || cleared_pending;
                if started_run {
                    self.run_messages_start = self.messages.len();
                }
                let needs_you = self.flow.as_ref().and_then(|flow| flow.run.as_ref()).is_some_and(RunView::needs_you);
                // A paused budget or an Ask me first is something to look at.
                applied.activity |= needs_you != needed_you;
                // After an entry agent's turn ends (`turn_started == None`), resolving
                // a downstream flow approval optimistically sets `Status::Working`. If
                // the run then finishes without waking the entry agent again, the
                // backend's status never changes to emit a fresh `Event::Status`, so
                // settle from the run outcome rather than leaving the task stuck Working.
                let replayed = self.flow.as_ref().and_then(|flow| flow.run.as_ref()).is_some_and(|run| run.replayed);
                if let Some(outcome) = finished_outcome
                    && applied.flow
                    && !replayed
                    && self.status == Status::Working
                    && !self.held
                    && self.turn_started.is_none()
                {
                    let status = match outcome {
                        RunOutcome::Success => Status::Done,
                        RunOutcome::Stopped => Status::Idle,
                        RunOutcome::Failure(reason) => Status::Failed(reason),
                    };
                    let settled = self.set_status(status);
                    applied.status |= settled.status;
                    applied.activity |= settled.activity;
                    applied.queue |= settled.queue;
                }
            }
            Event::Guard(firing) => {
                match self.guards.iter_mut().find(|known| known.id == firing.id) {
                    Some(known) => *known = firing,
                    None => self.guards.push(firing),
                }
                applied.guards = true;
            }
            // Settings › Guards reads the catalog's problems and the
            // suggested guards itself.
            Event::GuardSuggestion(_) | Event::GuardProblems(_) => {}
            // The lead's turn ended with its agents still at work (`true`),
            // or its next turn started (`false`): either answers a prompt
            // just sent, and the status (Working) doesn't change to say so.
            Event::Held(held) => {
                self.held = held;
                self.prompt_pending = false;
                self.turn_started = (!held && self.is_working()).then(Instant::now);
                applied.status = true;
                applied.activity = held;
            }
            Event::Exited { code, error } => {
                self.held = false;
                self.session = None;
                self.pending_flow = None;
                self.approvals.clear();
                // Workers end with the lead: their transcripts stop running.
                for agent in self.subagents.iter().filter(|agent| is_running(&agent.status)) {
                    self.worker_inbox.push((agent.name.as_str().into(), Event::Exited { code: None, error: None }));
                }
                self.turn_started = None;
                self.compacting = None;
                self.prompt_pending = false;
                if !self.queue.is_empty() {
                    self.queue.clear();
                    applied.queue = true;
                }
                applied.queue |= self.deliveries.clear();
                let failure = error.or_else(|| code.filter(|code| *code != 0).map(|code| format!("exited with code {code}")));
                if self.flow.as_mut().is_some_and(|flow| flow.finalize_on_exit(failure.as_deref(), Instant::now())) {
                    applied.flow = true;
                }
                let status = match failure {
                    Some(message) => {
                        self.push_item(Item::Notice {
                            id: "exited".into(),
                            level: ItemNoticeLevel::Error,
                            text: format!("{} stopped: {message}", self.info.name),
                        });
                        applied.activity = true;
                        Status::Failed(message.into())
                    }
                    None => Status::Exited,
                };
                if self.status != status {
                    self.status = status;
                    applied.status = true;
                }
            }
        }
        applied
    }

    /// The loop put a user message saying `text` into the conversation.
    /// The item dove already shows it as, when it does: the oldest message
    /// on its way that says so (delivered, or not read, with this), else
    /// the latest user item when it says so. And whether what the composer
    /// shows of the messages on their way changed.
    fn echoed_user_item(&mut self, text: &str) -> (Option<usize>, bool) {
        let (item, changed) = self.deliveries.echoed(text);
        let shown = item.and_then(|item| self.index.get(item).copied()).or_else(|| {
            self.items
                .iter()
                .rposition(|item| matches!(item, Item::User { .. }))
                .filter(|&ix| matches!(&self.items[ix], Item::User { text: shown, .. } if shown.trim_end() == text.trim_end()))
        });
        (shown, changed)
    }

    /// Replace item `ix`; true when a tool started or ended.
    fn replace_item(&mut self, ix: usize, item: Item, added_from: usize) -> bool {
        let mut activity = false;
        if let (Item::Tool(old), Item::Tool(new)) = (&self.items[ix], &item) {
            let running = |status| matches!(status, ToolStatus::Pending | ToolStatus::Running);
            activity = old.status != new.status && (new.status == ToolStatus::Running || !running(new.status));
            if old.status == ToolStatus::Pending && new.status == ToolStatus::Running {
                self.ran_from.insert(new.id.clone(), SystemTime::now());
            }
            if !running(new.status) {
                self.tool_started.remove(&new.id);
            }
        }
        // An item's id never changes, so the index stays valid.
        self.items[ix] = item;
        self.observe_work(ix);
        if ix < added_from {
            self.mark_changed(ix, true);
        }
        activity
    }

    /// Start the turn clock when the session is already `Status::Working` and
    /// not held for subagents (for example after `Event::ApprovalResolved`
    /// optimistically moved `NeedsYou` to `Working` before a new turn began).
    fn ensure_turn_started(&mut self) -> bool {
        if self.status == Status::Working && !self.held && self.turn_started.is_none() {
            self.turn_started = Some(Instant::now());
            true
        } else {
            false
        }
    }

    fn set_status(&mut self, status: Status) -> Applied {
        let mut applied = Applied::default();
        // The backend answered the prompt sent last: its turn started (or
        // ended or failed already).
        let answered = std::mem::take(&mut self.prompt_pending);
        if self.status == status {
            // `Event::ApprovalResolved` moves `NeedsYou` to `Working` before
            // the backend reports the turn that follows (e.g. a flow resuming
            // its entry agent after an approval gate). Start the turn clock
            // when the backend's own `Status::Working` arrives so `turn_runs`
            // tracks the live turn.
            let started_turn = status == Status::Working && self.ensure_turn_started();
            // Said again (a Resume the backend couldn't start): what waited
            // on its answer shows again.
            applied.status = answered || started_turn;
            return applied;
        }
        let was_working = self.is_working();
        match &status {
            Status::Working if !self.held && self.turn_started.is_none() => self.turn_started = Some(Instant::now()),
            Status::Working | Status::NeedsYou => {}
            _ => {
                self.turn_started = None;
                self.held = false;
            }
        }
        // A turn ending (done, failed) or the agent asking is an activity.
        applied.activity = (was_working && matches!(status, Status::Done | Status::Idle | Status::Failed(_))) || status == Status::NeedsYou;
        self.status = status;
        applied.status = true;
        // The turn is over (or never started): what the loop did not say
        // it keeps is not on its way any more, and what a stopped or
        // failed turn took but never answered was not read.
        if !self.is_working() {
            if was_working && let Some(last) = self.items.last() {
                self.turn_ends.insert(last.id().clone(), SystemTime::now());
            }
            applied.queue = self.deliveries.turn_ended(matches!(self.status, Status::Idle | Status::Failed(_)));
        }
        applied
    }
}

/// Whether `item` is live work from an active turn of this agent (never a
/// replayed item or a conductor's final answer).
fn is_live_turn_item(item: &Item) -> bool {
    matches!(item, Item::Thinking { .. } | Item::Tool(ToolCall { status: ToolStatus::Pending | ToolStatus::Running, .. }))
}

/// Whether an agent with `status` is still at it: starting, working or
/// waiting on you.
pub fn is_running(status: &Status) -> bool {
    matches!(status, Status::Starting | Status::Working | Status::NeedsYou)
}

/// The colour `design/NOTES.md` gives a status: clay while working, amber
/// when it needs you (an interrupted one waits for your Resume), green when
/// done, red when failed.
pub fn status_color(status: &Status, t: &Tokens) -> Hsla {
    match status {
        Status::Starting | Status::Working => t.accent,
        Status::NeedsYou | Status::Interrupted => t.warning,
        Status::Done => t.status_done,
        Status::Failed(_) => t.danger,
        Status::Idle | Status::Exited => t.text_muted,
    }
}

/// What dove's closing cut off in a session that waits to be resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interruption {
    /// How many of its agents were cut off with it.
    pub agents: usize,
}

impl Interruption {
    /// What happened, for the line that offers Resume.
    pub fn line(self) -> String {
        match self.agents {
            0 => "Interrupted when dove closed".into(),
            1 => "Interrupted when dove closed, with 1 agent at work".into(),
            count => format!("Interrupted when dove closed, with {count} agents at work"),
        }
    }

    /// What Resume does: one action for the session and its agents.
    pub fn hint(self) -> String {
        match self.agents {
            0 => "Go on from where it stopped".into(),
            1 => "Go on from where it stopped, with its agent".into(),
            count => format!("Go on from where it stopped, with its {count} agents"),
        }
    }
}

// What a session did: the files its tools changed and read, and its
// activity, derived from the transcript as items arrive and change.

/// How a changed file differs from before the agent touched it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileChange {
    Modified,
    /// The agent created it (its first edit had no old text).
    Added,
    /// The agent's latest change to it deleted it.
    Deleted,
}

/// One edit or delete tool call on a file.
#[derive(Debug)]
struct FileEdit {
    /// The tool call's index in [`AgentSession::items`].
    item: usize,
    /// A hash of the call's diff, so an update that leaves it alone (status,
    /// output) costs no realignment.
    fingerprint: Option<u64>,
    added: usize,
    removed: usize,
    /// 1-based line of the diff's new text where the edit ended.
    line: Option<u32>,
    deleted: bool,
}

/// A file the session's tools changed.
#[derive(Debug)]
pub struct ChangedFile {
    pub path: PathBuf,
    pub change: FileChange,
    /// Lines added and removed since the agent first touched the file when
    /// its edits chain (each starts from the text the last one left), else
    /// summed over the edits.
    pub added: usize,
    pub removed: usize,
    /// Changes whenever the counts or the edits' diffs do.
    pub revision: u64,
    chained: bool,
    edits: Vec<FileEdit>,
}

impl ChangedFile {
    /// Re-derive the change, the chaining and the counts from the edits.
    fn aggregate(&mut self, items: &[Item]) {
        let diffs: Vec<Option<&Diff>> = self.edits.iter().map(|edit| tool_diff(items, edit.item)).collect();
        self.chained = !diffs.is_empty()
            && diffs.iter().all(Option::is_some)
            && diffs.windows(2).all(|pair| match (pair[0], pair[1]) {
                (Some(before), Some(after)) => after.old_text.as_deref() == Some(before.new_text.as_str()),
                _ => false,
            });
        let created = diffs.iter().flatten().next().is_some_and(|diff| diff.old_text.is_none());
        self.change = if self.edits.last().is_some_and(|edit| edit.deleted) {
            FileChange::Deleted
        } else if created {
            FileChange::Added
        } else {
            FileChange::Modified
        };
        (self.added, self.removed) = match (self.chained, diffs.first(), diffs.last()) {
            (true, Some(Some(first)), Some(Some(last))) if self.edits.len() > 1 => {
                edits::line_counts(first.old_text.as_deref(), &last.new_text)
            }
            _ => self.edits.iter().fold((0, 0), |(added, removed), edit| (added + edit.added, removed + edit.removed)),
        };
    }
}

/// A file the session's tools read.
#[derive(Debug)]
pub struct ReadFile {
    pub path: PathBuf,
}

/// Where the agent is editing: the file and line of its most recent running
/// or finished edit.
#[derive(Clone, Debug, PartialEq)]
pub struct EditLocation {
    pub path: PathBuf,
    /// 1-based line in the file as the edit left it, once the edit carries
    /// a diff.
    pub line: Option<u32>,
    /// The edit's index in [`AgentSession::items`].
    pub item: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Command,
    Fetch,
    Task,
    Tool,
}

/// One row of a session's activity feed.
#[derive(Clone, Debug)]
pub struct Activity {
    /// "Read src/main.rs", "Edit main.rs", the command; for a message, its text.
    pub title: SharedString,
    /// The tool's status; `None` for a message.
    pub status: Option<ToolStatus>,
    /// When the item arrived.
    pub time: SystemTime,
}

/// What a session's tool calls did to files, where it is editing and its
/// activity feed. Updated item by item as the transcript changes (see
/// [`AgentSession::work`]), so reading it costs nothing per frame.
#[derive(Debug, Default)]
pub struct SessionWork {
    /// Changed files in the order the agent first touched them.
    files: Vec<ChangedFile>,
    /// Read files in the order first read.
    reads: Vec<ReadFile>,
    activity: Vec<Activity>,
    /// The activity row of each item index.
    rows: HashMap<usize, usize>,
    current: Option<EditLocation>,
    totals: (usize, usize),
    /// Bumped on every change; never goes back, even across a rewind.
    revision: u64,
}

impl SessionWork {
    pub fn files(&self) -> &[ChangedFile] {
        &self.files
    }

    pub fn reads(&self) -> &[ReadFile] {
        &self.reads
    }

    /// Oldest first.
    pub fn activity(&self) -> &[Activity] {
        &self.activity
    }

    pub fn current(&self) -> Option<&EditLocation> {
        self.current.as_ref()
    }

    /// Lines added and removed over every changed file.
    pub fn totals(&self) -> (usize, usize) {
        self.totals
    }

    /// Forget everything but the revision, before deriving it again.
    fn clear(&mut self) {
        *self = Self { revision: self.revision + 1, ..Self::default() };
    }

    /// Take item `ix` (just added or replaced) into account.
    fn observe(&mut self, ix: usize, items: &[Item], time: SystemTime, cwd: &Path) {
        let row = match &items[ix] {
            Item::User { text, .. } => Activity { title: clip(text, MESSAGE_CHARS), status: None, time },
            Item::Tool(call) => match self.observe_tool(ix, call, items, time, cwd) {
                Some(row) => row,
                None => return,
            },
            _ => return,
        };
        self.revision += 1;
        match self.rows.get(&ix) {
            Some(&row_ix) => self.activity[row_ix] = row,
            None => {
                self.rows.insert(ix, self.activity.len());
                self.activity.push(row);
            }
        }
    }

    /// Record what tool call `ix` read or changed, and describe it.
    fn observe_tool(&mut self, ix: usize, call: &ToolCall, items: &[Item], time: SystemTime, cwd: &Path) -> Option<Activity> {
        let kind = match call.kind {
            ToolKind::Read => ActivityKind::Read,
            ToolKind::Edit => ActivityKind::Edit,
            ToolKind::Delete => ActivityKind::Delete,
            ToolKind::Move => ActivityKind::Move,
            ToolKind::Search => ActivityKind::Search,
            ToolKind::Execute => ActivityKind::Command,
            ToolKind::Fetch => ActivityKind::Fetch,
            ToolKind::Task => ActivityKind::Task,
            ToolKind::Other => ActivityKind::Tool,
            // Todo lists and thinking are no work on files.
            ToolKind::Think => return None,
        };
        let path = call.diff.as_ref().map(|diff| diff.path.clone()).or_else(|| call.locations.first().cloned());
        match kind {
            ActivityKind::Read => {
                for location in &call.locations {
                    if !self.reads.iter().any(|read| read.path == *location) {
                        self.reads.push(ReadFile { path: location.clone() });
                    }
                }
            }
            ActivityKind::Edit | ActivityKind::Delete => {
                if let Some(path) = &path {
                    self.observe_edit(ix, call, path, items);
                }
            }
            _ => {}
        }
        Some(Activity { title: title_of(kind, call, path.as_deref(), cwd), status: Some(call.status), time })
    }

    /// Record edit `ix` of `path`.
    fn observe_edit(&mut self, ix: usize, call: &ToolCall, path: &Path, items: &[Item]) {
        let fingerprint = call.diff.as_ref().map(|diff| {
            let mut hasher = DefaultHasher::new();
            diff.old_text.hash(&mut hasher);
            diff.new_text.hash(&mut hasher);
            hasher.finish()
        });
        let deleted = call.kind == ToolKind::Delete;
        let file_ix = match self.files.iter().position(|file| file.path == path) {
            Some(file_ix) => file_ix,
            None => {
                self.files.push(ChangedFile {
                    path: path.to_path_buf(),
                    change: FileChange::Modified,
                    added: 0,
                    removed: 0,
                    revision: 0,
                    chained: false,
                    edits: Vec::new(),
                });
                self.files.len() - 1
            }
        };
        let file = &mut self.files[file_ix];
        let edit_ix = file.edits.iter().position(|edit| edit.item == ix);
        let unchanged = edit_ix.is_some_and(|edit_ix| {
            let edit = &file.edits[edit_ix];
            edit.fingerprint == fingerprint && edit.deleted == deleted
        });
        if !unchanged {
            let (added, removed, line) = match &call.diff {
                Some(diff) => {
                    let (added, removed, line) = edits::edit_counts(diff.old_text.as_deref(), &diff.new_text);
                    (added, removed, line.map(|line| line as u32 + 1))
                }
                None => (0, 0, None),
            };
            let edit = FileEdit { item: ix, fingerprint, added, removed, line, deleted };
            match edit_ix {
                Some(edit_ix) => file.edits[edit_ix] = edit,
                None => {
                    // Items are observed in order, except when one is replaced.
                    let at = file.edits.partition_point(|other| other.item < ix);
                    file.edits.insert(at, edit);
                }
            }
            file.aggregate(items);
            self.revision += 1;
            file.revision = self.revision;
            self.totals = self.files.iter().fold((0, 0), |(added, removed), file| (added + file.added, removed + file.removed));
        }
        let line = self.files[file_ix].edits.iter().find(|edit| edit.item == ix).and_then(|edit| edit.line);

        match call.status {
            ToolStatus::Running | ToolStatus::Done => {
                if self.current.as_ref().is_none_or(|current| current.item <= ix) {
                    self.current = Some(EditLocation { path: path.to_path_buf(), line, item: ix });
                }
            }
            ToolStatus::Pending => {}
            ToolStatus::Failed => {
                if self.current.as_ref().is_some_and(|current| current.item == ix) {
                    self.current = self.latest_location(items);
                }
            }
        }
    }

    /// The most recent running or finished edit, found by scanning.
    fn latest_location(&self, items: &[Item]) -> Option<EditLocation> {
        self.files
            .iter()
            .flat_map(|file| file.edits.iter().map(move |edit| (file, edit)))
            .filter(|(_, edit)| {
                matches!(
                    items.get(edit.item),
                    Some(Item::Tool(call)) if matches!(call.status, ToolStatus::Running | ToolStatus::Done)
                )
            })
            .max_by_key(|(_, edit)| edit.item)
            .map(|(file, edit)| EditLocation { path: file.path.clone(), line: edit.line, item: edit.item })
    }
}

/// A message's text kept for the feed, at most this many characters.
const MESSAGE_CHARS: usize = 400;
/// A tool's title kept for the feed.
const LINE_CHARS: usize = 120;

/// What of a worker's saved transcript goes before the items that arrived
/// live: all of it when none did. A worker started or revived while this
/// session watched opens its live items with the prompt it got (its
/// assignment, or "dove closed while you were working…"), which was saved
/// before it was sent: the saved items before the last such prompt. None
/// when the live items open with anything else (which part is live is
/// unknown).
fn saved_before_live(mut saved: Vec<(Item, SystemTime)>, live: &[Item]) -> Vec<(Item, SystemTime)> {
    let Some(first) = live.first() else { return saved };
    let Item::User { text: prompt, .. } = first else { return Vec::new() };
    let cut = saved.iter().rposition(|(item, _)| matches!(item, Item::User { text, .. } if text == prompt)).unwrap_or(0);
    saved.truncate(cut);
    saved
}

/// The diff of the tool call at `ix`, if it is one and has one.
fn tool_diff(items: &[Item], ix: usize) -> Option<&Diff> {
    match items.get(ix)? {
        Item::Tool(call) => call.diff.as_ref(),
        _ => None,
    }
}

/// `text` trimmed and cut to `max` characters.
fn clip(text: &str, max: usize) -> SharedString {
    let text = text.trim();
    let text = text.char_indices().nth(max).map_or(text, |(end, _)| &text[..end]);
    SharedString::from(text.to_string())
}

/// `path` relative to `cwd`, with `/` separators.
fn display_path(path: &Path, cwd: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

/// An activity row's title.
fn title_of(kind: ActivityKind, call: &ToolCall, path: Option<&Path>, cwd: &Path) -> SharedString {
    let title = clip(dove_agents::first_line(&call.title), LINE_CHARS);
    match kind {
        ActivityKind::Read => match path {
            Some(path) => format!("Read {}", display_path(path, cwd)).into(),
            None => title,
        },
        ActivityKind::Edit | ActivityKind::Delete => {
            let verb = if kind == ActivityKind::Edit { "Edit" } else { "Delete" };
            match path.and_then(Path::file_name) {
                Some(name) => format!("{verb} {}", name.to_string_lossy()).into(),
                None => title,
            }
        }
        ActivityKind::Command => title.strip_prefix("$ ").map_or_else(|| title.clone(), |command| command.to_string().into()),
        _ => title,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use dove_agents::{ApprovalKind, ApprovalOption, Deferred, InstallState, ToolCall, ToolKind};

    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    pub(crate) fn session() -> AgentSession {
        session_in(".")
    }

    /// A blank session working in `cwd`.
    pub(crate) fn session_in(cwd: &str) -> AgentSession {
        AgentSession::blank(
            AgentInfo { name: "Test".into(), description: "".into(), version: None, install: InstallState::Installed, signed_in: None },
            PathBuf::from(cwd),
        )
    }

    /// Install a store that knows no agent and reads nothing from disk,
    /// for what looks the global one up.
    pub(crate) fn install_store(cx: &mut App) {
        install_store_with(Vec::new(), cx);
    }

    /// [`install_store`] holding `sessions`, latest first.
    pub(crate) fn install_store_with(sessions: Vec<Entity<AgentSession>>, cx: &mut App) {
        let store = cx.new(|_| AgentStore {
            flock: None,
            acp_agents: Vec::new(),
            loading: false,
            sessions,
            session_subscriptions: HashMap::new(),
            mcp_servers: Vec::new(),
            project: None,
            mcp_task: None,
            capture: CaptureTarget::new(),
            panes: RefCell::new(Vec::new()),
            _load: Task::ready(()),
            _subscriptions: Vec::new(),
        });
        cx.set_global(GlobalAgentStore(store));
    }

    /// Apply `events` to the entity as the backend's batch: what it emits
    /// reaches its subscribers.
    pub(crate) fn feed(session: &Entity<AgentSession>, events: Vec<Event>, cx: &mut App) {
        let mut batch = events;
        session.update(cx, |session, cx| session.apply_batch(&mut batch, cx));
    }

    /// Apply `events` as one batch and return what it would emit.
    pub(crate) fn apply(session: &mut AgentSession, events: Vec<Event>) -> Vec<AgentSessionEvent> {
        let mut batch = events;
        session.apply_events(&mut batch);
        std::mem::take(&mut session.outbox)
    }

    fn assistant(id: &str, text: &str) -> Item {
        Item::Assistant { id: id.into(), text: text.into() }
    }

    fn tool(id: &str, status: ToolStatus) -> Item {
        Item::Tool(ToolCall {
            id: id.into(),
            kind: ToolKind::Execute,
            title: "cargo test".into(),
            status,
            output: String::new(),
            locations: Vec::new(),
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        })
    }

    fn text_of(item: &Item) -> &str {
        match item {
            Item::Assistant { text, .. } | Item::Thinking { text, .. } | Item::User { text, .. } => text,
            _ => panic!("not a text item: {item:?}"),
        }
    }

    #[test]
    fn a_replayed_transcript_takes_the_times_its_items_happened() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(user("u", "earlier")), Event::ItemAdded(assistant("a", "answer"))]);
        apply(&mut session, vec![Event::ItemTimes(vec![("u".into(), 1_000), ("a".into(), 61_000), ("gone".into(), 5)])]);
        let at = |ms| std::time::UNIX_EPOCH + Duration::from_millis(ms);
        assert_eq!(session.times(), [at(1_000), at(61_000)]);
    }

    #[test]
    fn deltas_append_in_place_and_report_appended_text() {
        let mut session = session();
        let events = apply(&mut session, vec![Event::ItemAdded(assistant("a", "Hel"))]);
        assert_eq!(events, vec![AgentSessionEvent::ItemsAdded(0..1)]);

        let events = apply(
            &mut session,
            vec![Event::TextDelta { id: "a".into(), delta: "lo".into() }, Event::TextDelta { id: "a".into(), delta: ", world".into() }],
        );
        assert_eq!(text_of(&session.items()[0]), "Hello, world");
        // Two deltas to one item are one change.
        assert_eq!(events, vec![AgentSessionEvent::TextAppended(0)]);
    }

    #[test]
    fn deltas_to_an_item_added_in_the_same_batch_only_report_the_add() {
        let mut session = session();
        let events =
            apply(&mut session, vec![Event::ItemAdded(assistant("a", "a")), Event::TextDelta { id: "a".into(), delta: "b".into() }]);
        assert_eq!(text_of(&session.items()[0]), "ab");
        assert_eq!(events, vec![AgentSessionEvent::ItemsAdded(0..1)]);
    }

    #[test]
    fn a_delta_before_its_item_starts_an_assistant_message() {
        let mut session = session();
        apply(&mut session, vec![Event::TextDelta { id: "x".into(), delta: "hi".into() }]);
        assert_eq!(session.items(), &[assistant("x", "hi")]);
        assert_eq!(session.item_index("x"), Some(0));
    }

    #[test]
    fn updates_replace_items_by_id() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(assistant("a", "one")), Event::ItemAdded(tool("t", ToolStatus::Running))]);
        let events = apply(&mut session, vec![Event::ItemUpdated(assistant("a", "final"))]);
        assert_eq!(text_of(&session.items()[0]), "final");
        assert_eq!(session.items().len(), 2);
        assert_eq!(events, vec![AgentSessionEvent::ItemChanged(0)]);
    }

    #[test]
    fn a_replacement_after_deltas_reports_the_item_replaced() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(assistant("a", "x"))]);
        let events =
            apply(&mut session, vec![Event::TextDelta { id: "a".into(), delta: "y".into() }, Event::ItemUpdated(assistant("a", "z"))]);
        assert_eq!(events, vec![AgentSessionEvent::ItemChanged(0)]);
    }

    #[test]
    fn tools_starting_and_ending_are_activity() {
        let mut session = session();
        let events = apply(&mut session, vec![Event::ItemAdded(tool("t", ToolStatus::Pending))]);
        assert!(events.contains(&AgentSessionEvent::Activity));
        assert!(session.tool_started.contains_key("t"));

        // Output arriving while it runs is no activity.
        let events = apply(&mut session, vec![Event::ItemUpdated(tool("t", ToolStatus::Pending))]);
        assert!(!events.contains(&AgentSessionEvent::Activity));

        let events = apply(&mut session, vec![Event::ItemUpdated(tool("t", ToolStatus::Done))]);
        assert!(events.contains(&AgentSessionEvent::Activity));
        assert!(session.tool_started.is_empty());
    }

    #[test]
    fn a_call_that_waited_runs_from_when_it_started() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(tool("t", ToolStatus::Pending))]);
        assert!(session.ran_from(&"t".into()).is_none());
        let before = SystemTime::now();
        apply(&mut session, vec![Event::ItemUpdated(tool("t", ToolStatus::Running))]);
        assert!(session.ran_from(&"t".into()).is_some_and(|ran| ran >= before));
    }

    #[test]
    fn a_turn_ending_is_activity_and_clears_the_turn_clock() {
        let mut session = session();
        let events = apply(&mut session, vec![Event::Status(Status::Working)]);
        assert_eq!(events, vec![AgentSessionEvent::StatusChanged]);
        assert!(session.turn_started().is_some());
        assert!(session.is_working());

        let events = apply(&mut session, vec![Event::Status(Status::Done)]);
        assert_eq!(events, vec![AgentSessionEvent::StatusChanged, AgentSessionEvent::Activity]);
        assert!(session.turn_started().is_none());
    }

    #[test]
    fn approvals_need_you_until_resolved() {
        let mut session = session();
        apply(&mut session, vec![Event::Status(Status::Working)]);
        let approval = Approval {
            id: "q".into(),
            request: None,
            expires_at: None,
            title: "Run cargo test?".into(),
            detail: None,
            tool: Some("t".into()),
            options: vec![ApprovalOption { id: "allow".into(), label: "Allow".into(), kind: ApprovalKind::AllowOnce }],
        };
        let events = apply(&mut session, vec![Event::ApprovalRequested(approval)]);
        assert!(events.contains(&AgentSessionEvent::Activity));
        assert!(session.needs_you());
        assert_eq!(session.status(), &Status::NeedsYou);
        assert_eq!(session.approval().map(|approval| &*approval.id), Some("q"));

        let events = apply(&mut session, vec![Event::ApprovalResolved { id: "q".into() }]);
        assert!(!session.needs_you());
        assert_eq!(session.status(), &Status::Working);
        assert_eq!(events, vec![AgentSessionEvent::StatusChanged, AgentSessionEvent::NeedsYouChanged]);
    }

    #[test]
    fn a_wait_that_retries_by_itself_leaves_the_task_working() {
        let mut session = session();
        apply(&mut session, vec![Event::Status(Status::Working)]);
        let approval = |id: &str| Approval {
            id: id.into(),
            request: None,
            expires_at: None,
            title: "Rate limited".into(),
            detail: None,
            tool: None,
            options: Vec::new(),
        };
        apply(&mut session, vec![Event::ApprovalRequested(approval("Reverser-pause-wait-1"))]);
        assert!(!session.needs_you());
        assert_eq!(session.status(), &Status::Working);
        // One that asks, then answered: back to Working with the wait still on.
        apply(&mut session, vec![Event::ApprovalRequested(approval("q"))]);
        assert_eq!(session.status(), &Status::NeedsYou);
        apply(&mut session, vec![Event::ApprovalResolved { id: "q".into() }]);
        assert_eq!(session.status(), &Status::Working);
        assert!(!session.needs_you());
    }

    #[test]
    fn an_echoed_prompt_is_not_shown_twice() {
        let mut session = session();
        session.push_item(user("user-1", "fix the gutter"));
        let events = apply(&mut session, vec![Event::ItemAdded(user("backend-7", "fix the gutter\n"))]);
        assert!(events.is_empty());
        assert_eq!(session.items().len(), 1);
        assert_eq!(session.item_index("backend-7"), Some(0));
    }

    #[test]
    fn exiting_with_an_error_fails_with_a_notice() {
        let mut session = session();
        apply(&mut session, vec![Event::Status(Status::Working)]);
        let events = apply(&mut session, vec![Event::Exited { code: Some(1), error: None }]);
        assert_eq!(session.status(), &Status::Failed("exited with code 1".into()));
        assert!(matches!(session.items().last(), Some(Item::Notice { level: ItemNoticeLevel::Error, .. })));
        assert!(events.contains(&AgentSessionEvent::Activity));
        assert!(!session.is_live());
    }

    #[test]
    fn a_clean_exit_is_exited() {
        let mut session = session();
        apply(&mut session, vec![Event::Exited { code: Some(0), error: None }]);
        assert_eq!(session.status(), &Status::Exited);
        assert!(session.items().is_empty());
    }

    #[test]
    fn titles_fall_back_to_the_agent_name() {
        let mut session = session();
        assert_eq!(session.title().as_ref(), "Test");
        apply(&mut session, vec![Event::Title("  gutter debounce ".into())]);
        assert_eq!(session.title().as_ref(), "gutter debounce");
        assert!(session.has_title());
        apply(&mut session, vec![Event::Title(" ".into())]);
        assert!(!session.has_title());
    }

    fn user(id: &str, text: &str) -> Item {
        Item::User { id: id.into(), text: text.into(), attachments: Vec::new() }
    }

    /// A session wired to a fake backend: the commands it sends come out
    /// of the returned receiver.
    pub(crate) fn live_session() -> (AgentSession, smol::channel::Receiver<Command>) {
        let mut session = session();
        let (commands, sent) = smol::channel::unbounded();
        let (_, events) = smol::channel::unbounded();
        session.session = Some(dove_agents::Session::new(commands, events));
        (session, sent)
    }

    pub(crate) fn live_session_with_flow(flow: FlowChoice) -> (AgentSession, smol::channel::Receiver<Command>) {
        let (mut session, sent) = live_session();
        session.flow_choice = Some(flow);
        (session, sent)
    }

    /// End `session`'s backend as closing its agent block does.
    pub(crate) fn end(session: &Entity<AgentSession>, cx: &mut App) {
        session.update(cx, |session, cx| session.shut_down(cx));
    }

    fn sent_texts(sent: &smol::channel::Receiver<Command>) -> Vec<String> {
        std::iter::from_fn(|| sent.try_recv().ok())
            .map(|command| match command {
                Command::Prompt { text, .. } => format!("prompt {text}"),
                Command::Steer { text, .. } => format!("steer {text}"),
                other => format!("{other:?}"),
            })
            .collect()
    }

    /// Apply `events` as the backend would deliver them, queue pump included.
    fn deliver(session: &mut AgentSession, events: Vec<Event>) -> Vec<AgentSessionEvent> {
        let mut batch = events;
        session.apply_events(&mut batch);
        session.pump_queue();
        std::mem::take(&mut session.outbox)
    }

    #[test]
    fn a_lead_held_for_its_agents_takes_a_message_at_once_and_still_works() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Idle)]);
        session.submit_core("go".into(), Vec::new());
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        sent_texts(&sent);
        // Its turn ends, its agents work on: still working, not busy.
        deliver(&mut session, vec![Event::Held(true)]);
        assert!(session.is_working() && session.is_held() && !session.is_busy());
        assert_eq!(*session.status(), Status::Working);
        assert!(session.turn_started().is_none());
        // A message goes now, as a prompt, not into the queue.
        session.submit_core("how is it going?".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["prompt how is it going?"]);
        assert!(session.queue().is_empty());
        // Its turn starts (the status says nothing new): a turn runs again,
        // and the next message waits for it.
        deliver(&mut session, vec![Event::Held(false)]);
        assert!(session.is_busy() && session.turn_started().is_some());
        session.submit_core("and then?".into(), Vec::new());
        assert!(sent_texts(&sent).is_empty());
        assert_eq!(session.queue().len(), 1);
        // Held again: the queued message goes.
        deliver(&mut session, vec![Event::Held(true)]);
        assert_eq!(sent_texts(&sent), ["prompt and then?"]);
    }

    #[test]
    fn prompts_while_busy_queue_and_send_one_by_one_on_idle() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Idle)]);
        session.submit_core("first".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["prompt first"]);
        // Sent but its turn has not started: the next one waits.
        session.submit_core("second".into(), Vec::new());
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        session.submit_core("third".into(), Vec::new());
        let queued: Vec<&str> = session.queue().iter().map(|queued| queued.text.as_str()).collect();
        assert_eq!(queued, ["second", "third"]);
        assert!(sent_texts(&sent).is_empty());
        assert!(std::mem::take(&mut session.outbox).contains(&AgentSessionEvent::QueueChanged));

        // The turn ends: only the first queued prompt goes, as a prompt.
        let events = deliver(&mut session, vec![Event::Status(Status::Done)]);
        assert_eq!(sent_texts(&sent), ["prompt second"]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(session.queue().len(), 1);
        // Unrelated events before the next turn starts send nothing more.
        deliver(&mut session, vec![Event::Usage(Usage::default())]);
        assert!(sent_texts(&sent).is_empty());
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        deliver(&mut session, vec![Event::Status(Status::Done)]);
        assert_eq!(sent_texts(&sent), ["prompt third"]);
        assert!(session.queue().is_empty());
        let shown: Vec<&str> = session
            .items()
            .iter()
            .filter_map(|item| match item {
                Item::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(shown, ["first", "second", "third"]);
    }

    fn worker(name: &str, status: Status) -> Subagent {
        Subagent {
            id: name.into(),
            name: name.into(),
            task: "t".into(),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: None,
            node: None,
            isolated: false,
            ran_ms: None,
        }
    }

    #[test]
    fn an_interrupted_session_waits_for_one_resume() {
        let (mut session, sent) = live_session();
        let workers = vec![worker("W1", Status::Interrupted), worker("W2", Status::Interrupted), worker("Old", Status::Done)];
        deliver(&mut session, vec![Event::Subagents(workers), Event::Status(Status::Interrupted)]);
        // Off (the default): nothing goes on until the user says so.
        assert!(sent_texts(&sent).is_empty());
        let cut = session.interruption().expect("it offers to resume");
        assert_eq!(cut, Interruption { agents: 2 });
        assert_eq!(cut.line(), "Interrupted when dove closed, with 2 agents at work");
        assert_eq!(cut.hint(), "Go on from where it stopped, with its 2 agents");
        assert!(!session.is_working(), "interrupted is not at work, nor failed");

        // One command for the session and its workers; asked twice, it goes once.
        session.resume_core();
        session.resume_core();
        assert_eq!(sent_texts(&sent), ["Resume"]);
        assert_eq!(session.interruption(), None, "the offer is taken");
        // A prompt typed before the backend answers waits its turn.
        session.submit_core("and then this".into(), Vec::new());
        assert!(sent_texts(&sent).is_empty());
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        assert_eq!(session.interruption(), None);

        // Nothing to resume in a session that is not interrupted.
        let (mut idle, sent) = live_session();
        deliver(&mut idle, vec![Event::Status(Status::Idle)]);
        idle.resume_core();
        assert!(sent_texts(&sent).is_empty());
        assert_eq!(Interruption { agents: 0 }.line(), "Interrupted when dove closed");
        assert_eq!(Interruption { agents: 1 }.hint(), "Go on from where it stopped, with its agent");
    }

    #[test]
    fn resume_pressed_before_the_chat_reopened_goes_on_once_it_is_cut_off() {
        let (mut session, sent) = live_session();
        session.resume_once_reopened_core();
        assert!(sent_texts(&sent).is_empty(), "nothing to resume before it says it was cut off");
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert_eq!(sent_texts(&sent), ["Resume"], "without the user pressing again");

        // A chat that wasn't cut off just opens.
        let (mut idle, sent) = live_session();
        idle.resume_once_reopened_core();
        deliver(&mut idle, vec![Event::Status(Status::Idle)]);
        deliver(&mut idle, vec![Event::Status(Status::Interrupted)]);
        assert!(sent_texts(&sent).is_empty());

        // Open and waiting already: at once.
        let (mut open, sent) = live_session();
        deliver(&mut open, vec![Event::Status(Status::Interrupted)]);
        open.resume_once_reopened_core();
        assert_eq!(sent_texts(&sent), ["Resume"]);
    }

    #[test]
    fn a_reopened_chat_says_which_approval_mode_it_kept() {
        let (mut session, _sent) = live_session();
        assert_eq!(session.kept_approval_mode(), None, "not said yet");
        let emitted = deliver(&mut session, vec![Event::ApprovalMode(Some("yolo".into()))]);
        assert!(emitted.contains(&AgentSessionEvent::ApprovalModeKept), "its task's permission hears it");
        assert_eq!(session.kept_approval_mode(), Some(Some("yolo")));
        deliver(&mut session, vec![Event::ApprovalMode(None)]);
        assert_eq!(session.kept_approval_mode(), Some(None), "it kept none");
    }

    #[test]
    fn a_resume_the_backend_cannot_start_is_offered_again() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        session.resume_core();
        assert_eq!(sent_texts(&sent), ["Resume"]);
        assert!(session.is_busy() && session.interruption().is_none(), "it waits for the backend's answer");
        session.outbox.clear();
        // No model to run on: the backend says the session is interrupted still.
        let emitted = deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert!(emitted.contains(&AgentSessionEvent::StatusChanged), "the chat draws the offer again");
        assert!(!session.is_busy(), "prompts don't queue behind a Resume that never started");
        assert_eq!(session.interruption(), Some(Interruption { agents: 0 }));
        session.resume_core();
        assert_eq!(sent_texts(&sent), ["Resume"], "and Resume asks again");

        // Set to resume by itself: it tried once, as the chat reopened, and
        // then waits for the user like any other.
        let marks = scratch_marks("refused");
        let (mut session, sent) = reopened_by_dove(&marks);
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert_eq!(sent_texts(&sent), ["Resume"]);
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert!(sent_texts(&sent).is_empty(), "no second try by itself");
        assert!(session.interruption().is_some());
        let _ = std::fs::remove_dir_all(marks);
    }

    /// Marks of sessions dove resumed by itself, in a folder of the test's.
    fn scratch_marks(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-auto-resume-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Chat `s1` as dove reopens it by itself with Resume interrupted
    /// agents on, its marks in `marks`.
    fn reopened_by_dove(marks: &Path) -> (AgentSession, smol::channel::Receiver<Command>) {
        let (mut session, sent) = live_session();
        session.session_id = Some("s1".into());
        session.auto_resume = Some(AutoResumed::new(marks));
        session.resumes_itself = true;
        (session, sent)
    }

    #[test]
    fn a_chat_dove_reopened_resumes_by_itself_only_when_set_and_only_once() {
        // Set: as soon as the reopened chat says it was interrupted.
        let marks = scratch_marks("once");
        let (mut session, sent) = reopened_by_dove(&marks);
        deliver(&mut session, vec![Event::Status(Status::Starting)]);
        assert!(sent_texts(&sent).is_empty());
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert_eq!(sent_texts(&sent), ["Resume"]);
        assert_eq!(session.interruption(), None);

        // A chat that reopened idle has nothing to go on with; what happens
        // to it later is not dove's reopening any more.
        let (mut session, sent) = reopened_by_dove(&marks);
        session.session_id = Some("s2".into());
        deliver(&mut session, vec![Event::Status(Status::Idle)]);
        deliver(&mut session, vec![Event::Status(Status::Interrupted)]);
        assert!(sent_texts(&sent).is_empty());
        assert!(session.interruption().is_some(), "it waits for the user instead");
        let _ = std::fs::remove_dir_all(marks);
    }

    /// What a chat ran when it went on by itself may be what took dove
    /// down. Cut off again before a turn of it ended, it doesn't go on by
    /// itself on the next start: it waits for the user, and says why. Once
    /// a turn of it ends, it does again.
    #[test]
    fn a_chat_cut_off_while_it_went_on_by_itself_waits_for_the_user_next_time() {
        let marks = scratch_marks("crash");
        let (mut first, sent) = reopened_by_dove(&marks);
        deliver(&mut first, vec![Event::Status(Status::Interrupted)]);
        assert_eq!(sent_texts(&sent), ["Resume"]);
        deliver(&mut first, vec![Event::Status(Status::Working)]);
        // dove crashes mid-turn: nothing more arrives.
        drop(first);

        let (mut second, sent) = reopened_by_dove(&marks);
        let emitted = deliver(&mut second, vec![Event::Status(Status::Interrupted)]);
        assert!(sent_texts(&sent).is_empty(), "not resumed by itself again");
        assert!(second.interruption().is_some(), "Resume is offered");
        let said = second.items().iter().any(
            |item| matches!(item, Item::Notice { level: ItemNoticeLevel::Warning, text, .. } if text.starts_with("Not resumed by itself")),
        );
        assert!(said, "the chat says why: {:?}", second.items());
        assert!(emitted.iter().any(|event| matches!(event, AgentSessionEvent::ItemsAdded(_))));
        // The user resumes it, and this time its turn ends.
        second.resume_core();
        assert_eq!(sent_texts(&sent), ["Resume"]);
        deliver(&mut second, vec![Event::Status(Status::Working), Event::Status(Status::Done)]);
        drop(second);

        let (mut third, sent) = reopened_by_dove(&marks);
        deliver(&mut third, vec![Event::Status(Status::Interrupted)]);
        assert_eq!(sent_texts(&sent), ["Resume"], "a turn of it ended since: it goes on by itself again");
        let _ = std::fs::remove_dir_all(marks);
    }

    #[test]
    fn ending_a_session_on_purpose_stops_it_before_it_closes() {
        let (mut session, sent) = live_session();
        assert!(session.end_core());
        // Close alone is dove going away: what ran would reopen interrupted.
        assert_eq!(sent_texts(&sent), ["Cancel", "Close"]);
        assert!(!session.end_core(), "nothing left to end");
    }

    #[test]
    fn send_now_steers_a_running_turn_and_edits_take_prompts_back() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        session.submit_core("later".into(), vec![Attachment::from_path("mock.png")]);
        session.submit_core("drop me".into(), Vec::new());
        assert!(sent_texts(&sent).is_empty());

        // Send now: out of the queue, delivered as a steer with its files.
        let queued = session.queue.remove(0);
        session.steer_core(queued.text, queued.attachments);
        let commands: Vec<Command> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        assert!(matches!(
            commands.as_slice(),
            [Command::Steer { text, attachments }] if text == "later" && attachments.len() == 1
        ));
        assert!(matches!(session.items().last(), Some(Item::User { attachments, .. }) if attachments.len() == 1));

        // Ctrl+Enter while working steers at once.
        session.steer_core("now".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["steer now"]);

        // Removing the last queued prompt leaves nothing to send at the end.
        session.queue.clear();
        deliver(&mut session, vec![Event::Status(Status::Done)]);
        assert!(sent_texts(&sent).is_empty());

        // Idle Ctrl+Enter is a plain prompt.
        session.steer_core("idle".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["prompt idle"]);
    }

    fn deliveries(session: &AgentSession) -> Vec<(&str, Delivery)> {
        session.deliveries().iter().map(|sent| (sent.text.as_str(), sent.state)).collect()
    }

    fn user_texts(session: &AgentSession) -> Vec<&str> {
        let user = |item: &Item| matches!(item, Item::User { .. });
        session.items().iter().filter(|item| user(item)).map(text_of).collect()
    }

    #[test]
    fn a_steer_is_steering_until_the_loop_takes_it_and_delivered_until_the_agent_goes_on() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        session.steer_core("use pnpm".into(), Vec::new());
        session.steer_core("and skip the tests".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["steer use pnpm", "steer and skip the tests"]);
        assert!(std::mem::take(&mut session.outbox).contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Steering), ("and skip the tests", Delivery::Steering)]);
        assert!(session.steer_waits_for_tool());

        // The call's output, another call starting: both still wait.
        let events = deliver(
            &mut session,
            vec![Event::ItemUpdated(tool("t1", ToolStatus::Running)), Event::ItemAdded(tool("t2", ToolStatus::Done))],
        );
        assert!(!events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session).len(), 2);

        // The call ends and the loop takes the first steer: its echo.
        let events =
            deliver(&mut session, vec![Event::ItemUpdated(tool("t1", ToolStatus::Done)), Event::ItemAdded(user("u2", "use pnpm"))]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Delivered), ("and skip the tests", Delivery::Steering)]);
        assert!(!session.steer_waits_for_tool());
        // Each steer shows once, though the echo was not of the latest.
        assert_eq!(user_texts(&session), ["use pnpm", "and skip the tests"]);
        assert_eq!(session.item_index("u2"), session.item_index("user-1"));

        // The agent's next item: it goes on from the delivered one.
        let events = deliver(&mut session, vec![Event::ItemAdded(assistant("a1", "pnpm it is"))]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("and skip the tests", Delivery::Steering)]);

        // The second is taken as the turn ends: nothing is on its way.
        deliver(&mut session, vec![Event::ItemAdded(user("u3", "and skip the tests")), Event::Status(Status::Done)]);
        assert!(session.deliveries().is_empty());
        assert_eq!(user_texts(&session), ["use pnpm", "and skip the tests"]);
    }

    #[test]
    fn a_queued_prompt_is_delivered_when_its_turn_takes_it_and_send_now_makes_it_a_steer() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        session.submit_core("then the tests".into(), Vec::new());
        session.submit_core("no, the lints".into(), Vec::new());
        // In the queue: nothing was handed to the agent.
        assert!(session.deliveries().is_empty());

        // Send now on the second: it is a steer in the running turn.
        let queued = session.queue.remove(1);
        session.steer_core(queued.text, queued.attachments);
        assert_eq!(deliveries(&session), [("no, the lints", Delivery::Steering)]);
        deliver(&mut session, vec![Event::ItemAdded(user("u1", "no, the lints"))]);
        assert_eq!(deliveries(&session), [("no, the lints", Delivery::Delivered)]);

        // The turn ends: the queued prompt goes, queued still until the
        // loop has it.
        deliver(&mut session, vec![Event::Status(Status::Done)]);
        assert_eq!(sent_texts(&sent), ["steer no, the lints", "prompt then the tests"]);
        assert_eq!(deliveries(&session), [("then the tests", Delivery::Queued)]);
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(user("u2", "then the tests"))]);
        assert_eq!(deliveries(&session), [("then the tests", Delivery::Delivered)]);
        deliver(&mut session, vec![Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        assert!(session.deliveries().is_empty());
        assert_eq!(user_texts(&session), ["no, the lints", "then the tests"]);

        // A session that ends takes what was on its way with it.
        session.steer_core("still there?".into(), Vec::new());
        assert_eq!(deliveries(&session), [("still there?", Delivery::Steering)]);
        deliver(&mut session, vec![Event::Exited { code: Some(0), error: None }]);
        assert!(session.deliveries().is_empty());
    }

    #[test]
    fn closing_a_session_leaves_nothing_queued_or_on_its_way() {
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        session.submit_core("later".into(), Vec::new());
        session.steer_core("use pnpm".into(), Vec::new());
        session.outbox.clear();
        assert_eq!((session.queue().len(), deliveries(&session)), (1, vec![("use pnpm", Delivery::Steering)]));
        assert!(session.steer_waits_for_tool());

        // Ended from the Agents manager while its block stays open: no
        // event of the backend's comes after this.
        session.close_core();
        assert!(session.queue().is_empty(), "nothing will send it");
        assert!(session.deliveries().is_empty(), "nothing will take it");
        assert!(!session.steer_waits_for_tool());
        assert_eq!(session.status(), &Status::Exited);
        assert_eq!(std::mem::take(&mut session.outbox), [AgentSessionEvent::QueueChanged, AgentSessionEvent::StatusChanged]);
        // Closed already: nothing more to say.
        session.close_core();
        assert!(session.outbox.is_empty());
    }

    #[test]
    fn a_steer_the_stopped_turn_never_took_is_not_read_until_the_next_turn() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        session.steer_core("use pnpm".into(), Vec::new());
        session.send_core(Command::Cancel);
        assert_eq!(sent_texts(&sent), ["steer use pnpm", "Cancel"]);

        // The loop stops the call, says it did not read what waited, and
        // keeps it in the conversation (its echo).
        let events = deliver(
            &mut session,
            vec![
                Event::ItemUpdated(tool("t1", ToolStatus::Failed)),
                Event::Deferred(Deferred::Unread { messages: 1 }),
                Event::ItemAdded(user("u2", "use pnpm")),
            ],
        );
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);
        // A worker it left winding down, then the turn's end: it still
        // says so, and shows once.
        deliver(&mut session, vec![worker_event("Worker", Event::ItemAdded(assistant("w1", "Stopping.")))]);
        let events = deliver(&mut session, vec![Event::Status(Status::Idle)]);
        assert!(!events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);
        assert_eq!(user_texts(&session), ["use pnpm"]);

        // The next message starts a turn, which reads both.
        session.submit_core("go on".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["prompt go on"]);
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);
        let events = deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(user("u3", "go on"))]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert!(session.deliveries().is_empty());
        assert_eq!(user_texts(&session), ["use pnpm", "go on"]);
    }

    #[test]
    fn a_steer_waiting_when_the_turn_fails_is_not_read_even_while_workers_keep_it_working() {
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        session.steer_core("use pnpm".into(), Vec::new());
        session.steer_core("and skip the tests".into(), Vec::new());
        let failure = Item::Notice { id: "n1".into(), level: ItemNoticeLevel::Error, text: "The provider refused the request.".into() };
        // The turn failed with both waiting; its workers still run, so the
        // loop reports no status yet.
        deliver(
            &mut session,
            vec![
                Event::ItemAdded(failure),
                Event::Deferred(Deferred::Unread { messages: 2 }),
                Event::ItemAdded(user("u1", "use pnpm")),
                Event::ItemAdded(user("u2", "and skip the tests")),
            ],
        );
        assert!(session.is_working());
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread), ("and skip the tests", Delivery::Unread)]);
        // The workers end, and the loop reports the failure.
        deliver(&mut session, vec![Event::Status(Status::Failed("The provider refused the request.".into()))]);
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread), ("and skip the tests", Delivery::Unread)]);
        assert_eq!(user_texts(&session), ["use pnpm", "and skip the tests"]);
    }

    #[test]
    fn a_notice_does_not_read_a_message_for_the_agent() {
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        session.steer_core("use pnpm".into(), Vec::new());
        session.send_core(Command::Cancel);
        deliver(
            &mut session,
            vec![
                Event::ItemUpdated(tool("t1", ToolStatus::Failed)),
                Event::Deferred(Deferred::Unread { messages: 1 }),
                Event::ItemAdded(user("u2", "use pnpm")),
                Event::Status(Status::Idle),
            ],
        );
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);
        // Compact now, and it fails: the loop's notice is no turn.
        deliver(&mut session, vec![Event::Compaction(CompactionEvent::Failed { error: "the provider refused".into() })]);
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);
    }

    #[test]
    fn a_steer_the_loop_took_is_not_read_when_the_turn_fails_or_stops_before_answering() {
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        // The loop takes the steer at the call's end, then the next request
        // fails.
        session.steer_core("use pnpm".into(), Vec::new());
        deliver(&mut session, vec![Event::ItemUpdated(tool("t1", ToolStatus::Done)), Event::ItemAdded(user("u2", "use pnpm"))]);
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Delivered)]);
        let failure = "The provider refused the request.";
        deliver(
            &mut session,
            vec![
                Event::ItemAdded(Item::Notice { id: "n1".into(), level: ItemNoticeLevel::Error, text: failure.into() }),
                Event::Status(Status::Failed(failure.into())),
            ],
        );
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);

        // Stopped after the loop took it, before the agent's first item.
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        session.steer_core("use pnpm".into(), Vec::new());
        deliver(&mut session, vec![Event::ItemUpdated(tool("t1", ToolStatus::Done)), Event::ItemAdded(user("u2", "use pnpm"))]);
        session.send_core(Command::Cancel);
        deliver(&mut session, vec![Event::Status(Status::Idle)]);
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Unread)]);

        // A turn that ends on its own answered it.
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        session.steer_core("use pnpm".into(), Vec::new());
        deliver(&mut session, vec![Event::ItemAdded(user("u2", "use pnpm")), Event::Status(Status::Done)]);
        assert!(session.deliveries().is_empty());
    }

    #[test]
    fn a_steer_during_a_flow_run_goes_to_its_agents_or_waits_for_the_next_run() {
        let (mut session, sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working)]);
        // Agents of the run are running: the loop passes the steer on to
        // them and echoes it at once. It adds nothing of its own until the
        // run's report; the first of them to do something goes on from it.
        session.steer_core("use tokens that expire".into(), Vec::new());
        deliver(&mut session, vec![Event::ItemAdded(user("u1", "use tokens that expire"))]);
        assert_eq!(deliveries(&session), [("use tokens that expire", Delivery::Delivered)]);
        deliver(&mut session, vec![worker_event("Build_lead1", Event::ItemUpdated(tool("t0", ToolStatus::Running)))]);
        assert_eq!(deliveries(&session).len(), 1, "an item of theirs that changes says nothing");
        let events = deliver(&mut session, vec![worker_event("Build_lead1", Event::ItemAdded(tool("t1", ToolStatus::Running)))]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert!(session.deliveries().is_empty());

        // None of them is left to steer: the loop holds the next one for
        // the next run, and says so. It is queued, not steering.
        session.steer_core("and add a changelog".into(), Vec::new());
        assert_eq!(deliveries(&session), [("and add a changelog", Delivery::Steering)]);
        let events = deliver(&mut session, vec![Event::Deferred(Deferred::NextRun { text: "and add a changelog".into() })]);
        assert!(events.contains(&AgentSessionEvent::QueueChanged));
        assert_eq!(deliveries(&session), [("and add a changelog", Delivery::Queued)]);
        assert_eq!(session.deliveries()[0].route, Route::Steer);
        // The run's report and its end leave it waiting.
        deliver(&mut session, vec![Event::ItemAdded(assistant("a1", "Both swarms are done.")), Event::Status(Status::Done)]);
        assert_eq!(deliveries(&session), [("and add a changelog", Delivery::Queued)]);
        // The next run starts with it.
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(user("u2", "and add a changelog"))]);
        assert_eq!(deliveries(&session), [("and add a changelog", Delivery::Delivered)]);
        assert_eq!(sent_texts(&sent), ["steer use tokens that expire", "steer and add a changelog"]);
        assert_eq!(user_texts(&session), ["use tokens that expire", "and add a changelog"]);
    }

    #[test]
    fn a_rewind_takes_the_rows_of_the_messages_it_takes_back() {
        let (mut session, _sent) = live_session();
        deliver(
            &mut session,
            vec![
                Event::Status(Status::Idle),
                Event::ItemAdded(user("u1", "one")),
                Event::ItemAdded(assistant("a1", "1")),
                Event::Status(Status::Working),
            ],
        );
        // Two steers the stopped turn never took: both show as not read.
        session.steer_core("two".into(), Vec::new());
        session.steer_core("three".into(), Vec::new());
        deliver(
            &mut session,
            vec![
                Event::Deferred(Deferred::Unread { messages: 2 }),
                Event::ItemAdded(user("u2", "two")),
                Event::ItemAdded(user("u3", "three")),
                Event::Status(Status::Idle),
            ],
        );
        assert_eq!(deliveries(&session), [("two", Delivery::Unread), ("three", Delivery::Unread)]);

        // Back to before "three": its row goes with it, the other stays.
        deliver(&mut session, vec![Event::Rewound { user_index: 2, text: "three".into() }]);
        assert_eq!(user_texts(&session), ["one", "two"]);
        assert_eq!(deliveries(&session), [("two", Delivery::Unread)]);
        // Back to before "two": nothing is left to show.
        deliver(&mut session, vec![Event::Rewound { user_index: 1, text: "two".into() }]);
        assert_eq!(user_texts(&session), ["one"]);
        assert!(session.deliveries().is_empty());
    }

    #[test]
    fn a_steer_waits_for_a_tool_call_only_while_one_runs() {
        let (mut session, _sent) = live_session();
        // A call runs and nothing is on its way: nothing waits for it.
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        assert!(!session.steer_waits_for_tool());
        session.steer_core("use pnpm".into(), Vec::new());
        assert!(session.steer_waits_for_tool());
        // The call ends and the next has not started (the steer skips it):
        // what the steer waits for is the loop's step, not a call.
        deliver(&mut session, vec![Event::ItemUpdated(tool("t1", ToolStatus::Done)), Event::ItemAdded(tool("t2", ToolStatus::Pending))]);
        assert!(!session.steer_waits_for_tool());
        deliver(&mut session, vec![Event::ItemUpdated(tool("t2", ToolStatus::Running))]);
        assert!(session.steer_waits_for_tool());
        // Taken: nothing waits any more, though the call still runs.
        deliver(&mut session, vec![Event::ItemAdded(user("u1", "use pnpm"))]);
        assert!(!session.steer_waits_for_tool());

        // With no call at all (the reply is being written) it waits for
        // the step as well.
        let (mut session, _sent) = live_session();
        deliver(&mut session, vec![Event::Status(Status::Working), Event::ItemAdded(assistant("a1", "Thinking about"))]);
        session.steer_core("use pnpm".into(), Vec::new());
        assert_eq!(deliveries(&session), [("use pnpm", Delivery::Steering)]);
        assert!(!session.steer_waits_for_tool());
    }

    #[test]
    fn prompts_wait_for_a_compaction_and_its_divider_sits_before_the_kept_turns() {
        let (mut session, sent) = live_session();
        deliver(
            &mut session,
            vec![
                Event::Status(Status::Idle),
                Event::ItemAdded(user("u1", "one")),
                Event::ItemAdded(assistant("a1", "1")),
                Event::ItemAdded(user("u2", "two")),
                Event::ItemAdded(assistant("a2", "2")),
                Event::ItemAdded(user("u3", "three")),
            ],
        );
        let events = deliver(&mut session, vec![Event::Compaction(CompactionEvent::Started { turns: 2 })]);
        assert!(events.contains(&AgentSessionEvent::CompactionChanged));
        assert_eq!(session.compacting().map(|compacting| (compacting.at, compacting.turns)), Some((4, 2)));
        session.submit_core("after".into(), Vec::new());
        assert!(sent_texts(&sent).is_empty(), "queued while compacting");

        deliver(
            &mut session,
            vec![Event::Compaction(CompactionEvent::Done { before: 812_000, after: 41_000, kept_turns: 1, summary: "## Goal\nx".into() })],
        );
        assert!(session.compacting().is_none());
        let [compaction] = session.compactions() else { panic!("one compaction") };
        assert_eq!((compaction.at, compaction.turns, compaction.kept_turns), (4, 2, 1));
        assert_eq!(sent_texts(&sent), ["prompt after"]);

        // A rewind into the summarized turns drops the compaction.
        deliver(&mut session, vec![Event::Rewound { user_index: 1, text: "two".into() }]);
        assert!(session.compactions().is_empty());
    }

    /// Reopened after a relaunch, a task's workers' edits come back from
    /// their saved transcripts, each in the turn it was made in and held
    /// as it was, ahead of the edits that arrived live since.
    #[test]
    fn a_reopened_chats_worker_edits_come_back_from_their_saved_transcripts() {
        let ms = |ms: u64| std::time::UNIX_EPOCH + Duration::from_millis(ms);
        let call = |item: Item| match item {
            Item::Tool(call) => call,
            _ => unreachable!(),
        };
        let mut session = session();
        apply(
            &mut session,
            vec![
                Event::ItemAdded(edit("l1", ToolStatus::Done, Some("a\n"), "b\n")),
                Event::ItemAdded(edit("l2", ToolStatus::Done, Some("b\n"), "c\n")),
                Event::ItemTimes(vec![("l1".into(), 1_000), ("l2".into(), 3_000)]),
                Event::WorkerTool { agent: "Worker1".into(), call: call(edit("w9", ToolStatus::Done, None, "new\n")), held: false },
            ],
        );
        let saved = vec![
            SavedWorkerEdits {
                agent: "Worker1".into(),
                items: vec![
                    (edit("w1", ToolStatus::Done, None, "x\n"), 2_000),
                    (edit("w2", ToolStatus::Running, None, "y\n"), 2_500),
                    (edit("w9", ToolStatus::Done, None, "new\n"), 2_600),
                    (edit("w3", ToolStatus::Done, None, "z\n"), 20_000),
                ],
                held: false,
            },
            SavedWorkerEdits { agent: "Reviewer".into(), items: vec![(edit("r1", ToolStatus::Done, None, "r\n"), 4_000)], held: true },
        ];
        assert!(session.restore_worker_edits(saved, ms(10_000)));
        let back: Vec<(&str, &str, usize, bool)> =
            session.worker_edits().iter().map(|edit| (&*edit.agent, &*edit.call.id, edit.after_item, edit.held)).collect();
        assert_eq!(
            back,
            [("Worker1", "w1", 1, false), ("Reviewer", "r1", 2, true), ("Worker1", "w9", 2, false)],
            "finished edits from before it reopened, in their turns, ahead of the live one (not twice)"
        );
        assert!(!session.restore_worker_edits(Vec::new(), ms(10_000)), "nothing new");
    }

    #[test]
    fn only_a_reopened_chat_with_agents_reads_their_edits_back() {
        let (mut reopened, _sent) = live_session();
        reopened.session_id = Some("s-1".into());
        deliver(&mut reopened, vec![Event::Subagents(vec![worker("Worker1", Status::Interrupted)]), Event::Status(Status::Interrupted)]);
        assert!(reopened.worker_edits_wanted);
        let (mut fresh, _sent) = live_session();
        deliver(&mut fresh, vec![Event::Subagents(vec![worker("Worker1", Status::Working)]), Event::Status(Status::Idle)]);
        assert!(!fresh.worker_edits_wanted, "a new chat's edits arrive live");
    }

    #[test]
    fn flock_messages_board_and_worker_edits_are_kept() {
        let mut session = session();
        let events = apply(
            &mut session,
            vec![
                Event::AgentMessage {
                    id: "m1".into(),
                    from: "Worker".into(),
                    to: "Reviewer".into(),
                    body: "ready".into(),
                    at: 0,
                    kind: MessageKind::Message,
                    reply_to: None,
                },
                Event::WorkerTool {
                    agent: "Worker".into(),
                    call: match edit("w1", ToolStatus::Running, Some("a\n"), "b\n") {
                        Item::Tool(call) => call,
                        _ => unreachable!(),
                    },
                    held: false,
                },
            ],
        );
        assert!(session.items().is_empty(), "messages stay out of the transcript");
        assert_eq!(session.messages().len(), 1);
        assert!(events.contains(&AgentSessionEvent::Message(0)));
        assert!(events.contains(&AgentSessionEvent::FlockChanged));
        let Item::Tool(done) = edit("w1", ToolStatus::Done, Some("a\n"), "b\n") else { unreachable!() };
        apply(&mut session, vec![Event::WorkerTool { agent: "Worker".into(), call: done, held: false }]);
        assert_eq!(session.worker_edits().len(), 1);
        assert_eq!(session.worker_edits()[0].call.status, ToolStatus::Done);
    }

    #[test]
    fn a_held_workers_edits_join_the_change_at_the_end_once_merged() {
        let mut session = session();
        let tool = |id: &str| match edit(id, ToolStatus::Done, Some("a\n"), "b\n") {
            Item::Tool(call) => call,
            _ => unreachable!(),
        };
        apply(
            &mut session,
            vec![
                Event::WorkerTool { agent: "Held".into(), call: tool("h1"), held: true },
                Event::WorkerTool { agent: "Patch".into(), call: tool("p1"), held: false },
                Event::WorkerTool { agent: "Patch".into(), call: tool("p2"), held: false },
                Event::WorkerTool { agent: "Live".into(), call: tool("l1"), held: false },
            ],
        );
        // A worker whose merge didn't happen: its edits are held too.
        apply(&mut session, vec![Event::WorkerUnmerged { agent: "Patch".into() }]);
        let held = |session: &AgentSession| -> Vec<(String, bool)> {
            session.worker_edits().iter().map(|edit| (edit.call.id.to_string(), edit.held)).collect()
        };
        let pairs = |list: &[(&str, bool)]| -> Vec<(String, bool)> { list.iter().map(|(id, held)| (id.to_string(), *held)).collect() };
        assert_eq!(held(&session), pairs(&[("h1", true), ("p1", true), ("p2", true), ("l1", false)]));
        apply(&mut session, vec![Event::ItemAdded(assistant("a", "later"))]);
        // Merged: after every edit before, in their order, at the
        // transcript's length then.
        assert!(session.merge_worker_edits("Patch"));
        assert_eq!(held(&session), pairs(&[("h1", true), ("l1", false), ("p1", false), ("p2", false)]));
        assert!(session.worker_edits()[2..].iter().all(|edit| edit.after_item == 1));
        assert!(!session.merge_worker_edits("Patch"), "once");
    }

    #[test]
    fn worker_unmerged_after_revival_preserves_prior_cleanly_merged_edits() {
        let mut session = session();
        let edit_file = |id: &str, path: &str, old: Option<&str>, new: &str| ToolCall {
            id: id.into(),
            kind: ToolKind::Edit,
            title: format!("Edit {path}"),
            status: ToolStatus::Done,
            output: String::new(),
            locations: vec![PathBuf::from(path)],
            diff: Some(Diff { path: PathBuf::from(path), old_text: old.map(str::to_owned), new_text: new.to_owned() }),
            duration: None,
            card: None,
            input: None,
            exit: None,
        };

        // Life #1: isolated worker edits a.rs and b.rs, then finishes cleanly (merged into tree).
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Patch", Status::Working)]),
                Event::WorkerTool { agent: "Patch".into(), call: edit_file("t1", "a.rs", Some("1\n"), "2\n"), held: false },
                Event::WorkerTool { agent: "Patch".into(), call: edit_file("t2", "b.rs", Some("x\n"), "y\n"), held: false },
                Event::Subagents(vec![worker("Patch", Status::Done)]),
            ],
        );
        assert!(session.worker_edits().iter().all(|e| !e.held), "life #1 edits are cleanly merged");

        // Life #2 (revival): worker restarts, edits c.rs and even reuses tool id "t1" on d.rs,
        // then hits a merge conflict (`WorkerUnmerged`).
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Patch", Status::Starting)]),
                Event::Subagents(vec![worker("Patch", Status::Working)]),
                Event::WorkerTool { agent: "Patch".into(), call: edit_file("t3", "c.rs", Some("m\n"), "n\n"), held: false },
                Event::WorkerTool { agent: "Patch".into(), call: edit_file("t1", "d.rs", None, "new\n"), held: false },
                Event::Subagents(vec![worker("Patch", Status::Done)]),
                Event::WorkerUnmerged { agent: "Patch".into() },
            ],
        );

        let states: Vec<(String, String, bool, u64)> = session
            .worker_edits()
            .iter()
            .map(|e| {
                let path = e.call.diff.as_ref().map(|d| d.path.to_string_lossy().into_owned()).unwrap_or_default();
                (e.call.id.to_string(), path, e.held, e.generation)
            })
            .collect();
        assert_eq!(
            states,
            vec![
                ("t1".into(), "a.rs".into(), false, 0),
                ("t2".into(), "b.rs".into(), false, 0),
                ("t3".into(), "c.rs".into(), true, 1),
                ("t1".into(), "d.rs".into(), true, 1),
            ],
            "WorkerUnmerged must hold ONLY life #2 edits and keep life #1 cleanly-merged edits visible"
        );
        assert!(session.held_merges_wanted, "WorkerUnmerged schedules a background held-merges refresh");

        // Once the user merges life #2's held change, life #2's edits unmark `held = false`.
        assert!(session.merge_worker_edits("Patch"));
        assert!(session.worker_edits().iter().all(|e| !e.held));
        assert_eq!(session.worker_edits().len(), 4);
    }

    #[test]
    fn worker_unmerged_after_crash_resume_holds_pre_crash_unmerged_edits() {
        let mut session = session();
        let tool = |id: &str| match edit(id, ToolStatus::Done, Some("a\n"), "b\n") {
            Item::Tool(call) => call,
            _ => unreachable!(),
        };
        // Reopened session with an interrupted worker whose pre-crash edits were never merged.
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Crash", Status::Interrupted)]),
                Event::WorkerTool { agent: "Crash".into(), call: tool("before-crash"), held: false },
            ],
        );
        // Resuming an Interrupted worker continues the same unmerged run (generation does not bump).
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Crash", Status::Starting)]),
                Event::Subagents(vec![worker("Crash", Status::Working)]),
                Event::WorkerTool { agent: "Crash".into(), call: tool("after-resume"), held: false },
                Event::Subagents(vec![worker("Crash", Status::Done)]),
                Event::WorkerUnmerged { agent: "Crash".into() },
            ],
        );
        assert!(
            session.worker_edits().iter().all(|e| e.held),
            "pre-crash unmerged edits stay in the same generation and are held on WorkerUnmerged"
        );
    }

    #[test]
    fn discard_worker_edits_drops_held_edits_so_future_revival_does_not_resurrect_them() {
        let mut session = session();
        let tool = |id: &str| match edit(id, ToolStatus::Done, Some("a\n"), "b\n") {
            Item::Tool(call) => call,
            _ => unreachable!(),
        };
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Patch", Status::Working)]),
                Event::WorkerTool { agent: "Patch".into(), call: tool("discarded-1"), held: true },
                Event::Subagents(vec![worker("Patch", Status::Done)]),
            ],
        );
        assert!(session.discard_worker_edits("Patch"));
        assert!(session.worker_edits().is_empty());

        // Later revival produces a new held edit and user merges it: discarded-1 must stay gone.
        apply(
            &mut session,
            vec![
                Event::Subagents(vec![worker("Patch", Status::Starting)]),
                Event::Subagents(vec![worker("Patch", Status::Working)]),
                Event::WorkerTool { agent: "Patch".into(), call: tool("kept-2"), held: true },
                Event::Subagents(vec![worker("Patch", Status::Done)]),
            ],
        );
        assert!(session.merge_worker_edits("Patch"));
        let ids: Vec<(&str, bool)> = session.worker_edits().iter().map(|e| (&*e.call.id, e.held)).collect();
        assert_eq!(ids, [("kept-2", false)]);
    }

    #[test]
    fn held_merges_refresh_merge_and_discard_round_trip() {
        use std::sync::{Arc as StdArc, Mutex};

        let root = std::env::temp_dir().join(format!("dove-held-merge-roundtrip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main = root.join("repo");
        let agent_dir = root.join("agent");
        let session_id = "sess-held-1";
        let worktrees = agent_dir.join("worktrees").join(session_id);
        std::fs::create_dir_all(&main).unwrap();
        std::fs::create_dir_all(&worktrees).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .output()
                .expect("git runs");
            assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        git(&main, &["init", "-q"]);
        std::fs::write(main.join("review.txt"), "base\n").unwrap();
        std::fs::write(main.join("conflict.txt"), "base\n").unwrap();
        std::fs::write(main.join("discard.txt"), "base\n").unwrap();
        git(&main, &["add", "-A"]);
        git(&main, &["commit", "-q", "-m", "init"]);

        let clean = |p: &Path| {
            let canon = std::fs::canonicalize(p).unwrap();
            canon.to_str().and_then(|s| s.strip_prefix(r"\\?\")).map(PathBuf::from).unwrap_or(canon)
        };
        let main_canon = clean(&main);
        let wt_canon = clean(&worktrees);
        let make_held = |name: &str, file: &str, content: &str| {
            let copy = wt_canon.join(name);
            dove_git::worktree::add_detached(&main_canon, &copy, "HEAD", true).unwrap();
            let base = git(&copy, &["rev-parse", "HEAD"]);
            std::fs::write(copy.join(file), content).unwrap();
            let patch_path = wt_canon.join(format!("{name}.patch"));
            let sidecar = wt_canon.join(format!("{name}.json"));
            let json = serde_json::json!({
                "map": { "main": main_canon, "copy": copy },
                "cwd": copy,
                "patch_path": patch_path,
                "kind": { "Git": { "base": base } },
                "name": name,
            });
            std::fs::write(&sidecar, serde_json::to_vec(&json).unwrap()).unwrap();
        };

        make_held("ReviewWorker", "review.txt", "from review worker\n");
        make_held("ConflictWorker", "conflict.txt", "from conflict worker\n");
        make_held("DiscardWorker", "discard.txt", "from discard worker\n");
        // Modify conflict.txt in main so ConflictWorker's held change conflicts.
        std::fs::write(main_canon.join("conflict.txt"), "local main edit\n").unwrap();

        let cx = gpui_test::TestAppContext::single();
        let tool = |id: &str, file: &str, new: &str| ToolCall {
            id: id.into(),
            kind: ToolKind::Edit,
            title: format!("Edit {file}"),
            status: ToolStatus::Done,
            output: String::new(),
            locations: vec![main_canon.join(file)],
            diff: Some(Diff { path: main_canon.join(file), old_text: Some("base\n".into()), new_text: new.into() }),
            duration: None,
            card: None,
            input: None,
            exit: None,
        };
        let sess = cx.update(|cx| cx.new(|_| session()));
        cx.update(|cx| {
            feed(
                &sess,
                vec![
                    Event::SessionId(session_id.into()),
                    Event::WorkerTool { agent: "ReviewWorker".into(), call: tool("r1", "review.txt", "from review worker\n"), held: true },
                    Event::WorkerTool {
                        agent: "ConflictWorker".into(),
                        call: tool("c1", "conflict.txt", "from conflict worker\n"),
                        held: true,
                    },
                    Event::WorkerTool {
                        agent: "DiscardWorker".into(),
                        call: tool("d1", "discard.txt", "from discard worker\n"),
                        held: true,
                    },
                ],
                cx,
            );
            sess.update(cx, |s, cx| s.refresh_held_merges_in(agent_dir.clone(), cx));
        });
        cx.run_until_parked();

        // Background refresh populated all three held merges with accurate clean/conflict status.
        let summary: Vec<(String, bool)> =
            cx.update(|cx| sess.read(cx).held_merges().iter().map(|h| (h.worker.clone(), h.clean)).collect());
        assert_eq!(summary, vec![("ConflictWorker".into(), false), ("DiscardWorker".into(), true), ("ReviewWorker".into(), true),]);

        // 1. Merging ReviewWorker succeeds off the UI thread, lands file, removes held entry, unmarks held edit.
        let outcome: StdArc<Mutex<Option<Result<Vec<String>, String>>>> = StdArc::default();
        cx.update(|cx| {
            let outcome = outcome.clone();
            sess.update(cx, |s, cx| {
                s.settle_held_merge_in(agent_dir.clone(), "ReviewWorker", true, cx, move |res, _| {
                    *outcome.lock().unwrap() = Some(res);
                });
            });
        });
        cx.run_until_parked();
        assert_eq!(outcome.lock().unwrap().take().unwrap().unwrap(), vec!["review.txt"]);
        assert_eq!(std::fs::read_to_string(main_canon.join("review.txt")).unwrap().replace("\r\n", "\n"), "from review worker\n");
        cx.update(|cx| {
            let s = sess.read(cx);
            assert!(s.held_merge("ReviewWorker").is_none());
            assert!(s.merged_held());
            let edit = s.worker_edits().iter().find(|e| &*e.agent == "ReviewWorker").expect("ReviewWorker edit kept");
            assert!(!edit.held, "merged worker's edit is unmarked held so it appears in Changes");
        });

        // 2. Attempting to merge ConflictWorker fails cleanly, keeps held entry and leaves main tree untouched.
        cx.update(|cx| {
            let outcome = outcome.clone();
            sess.update(cx, |s, cx| {
                s.settle_held_merge_in(agent_dir.clone(), "ConflictWorker", true, cx, move |res, _| {
                    *outcome.lock().unwrap() = Some(res);
                });
            });
        });
        cx.run_until_parked();
        assert!(outcome.lock().unwrap().take().unwrap().is_err(), "conflicting merge must fail");
        assert_eq!(std::fs::read_to_string(main_canon.join("conflict.txt")).unwrap().replace("\r\n", "\n"), "local main edit\n");
        cx.update(|cx| {
            let s = sess.read(cx);
            assert_eq!(s.held_merge("ConflictWorker").map(|h| h.clean), Some(false));
            assert!(s.worker_edits().iter().find(|e| &*e.agent == "ConflictWorker").unwrap().held);
        });

        // 3. Discarding DiscardWorker succeeds, removes held entry, drops its held edit, leaves main untouched.
        cx.update(|cx| {
            let outcome = outcome.clone();
            sess.update(cx, |s, cx| {
                s.settle_held_merge_in(agent_dir.clone(), "DiscardWorker", false, cx, move |res, _| {
                    *outcome.lock().unwrap() = Some(res);
                });
            });
        });
        cx.run_until_parked();
        assert!(outcome.lock().unwrap().take().unwrap().is_ok());
        assert_eq!(std::fs::read_to_string(main_canon.join("discard.txt")).unwrap().replace("\r\n", "\n"), "base\n");
        cx.update(|cx| {
            let s = sess.read(cx);
            assert!(s.held_merge("DiscardWorker").is_none());
            assert!(s.worker_edits().iter().all(|e| &*e.agent != "DiscardWorker"), "discarded held edit dropped");
        });

        // Clean up remaining worktree before deleting scratch directory.
        let _ = dove_agent::isolation::discard_held(&agent_dir, session_id, "ConflictWorker");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn worker_event(agent: &str, event: Event) -> Event {
        Event::Worker { agent: agent.into(), event: Box::new(event) }
    }

    #[test]
    fn worker_events_are_grouped_by_worker_in_arrival_order() {
        let mut lead = session();
        let Item::Tool(call) = edit("w1", ToolStatus::Running, Some("a\n"), "b\n") else { unreachable!() };
        let events = apply(
            &mut lead,
            vec![
                worker_event("Csv", Event::ItemAdded(assistant("a", "Hel"))),
                worker_event("Json", Event::Status(Status::Working)),
                worker_event("Csv", Event::TextDelta { id: "a".into(), delta: "lo".into() }),
                Event::WorkerTool { agent: "Json".into(), call: call.clone(), held: false },
                Event::SessionId("s-1".into()),
            ],
        );
        assert!(lead.items().is_empty(), "workers' items stay out of the lead's transcript");
        assert!(!events.iter().any(|event| matches!(event, AgentSessionEvent::ItemsAdded(_))));
        assert_eq!(lead.session_id().map(|id| &**id), Some("s-1"));
        let grouped = lead.take_worker_events();
        let names: Vec<&str> = grouped.iter().map(|(name, _)| &**name).collect();
        assert_eq!(names, ["Csv", "Json"]);
        assert!(matches!(grouped[0].1.as_slice(), [Event::ItemAdded(_), Event::TextDelta { .. }]));
        assert!(matches!(
            grouped[1].1.as_slice(),
            [Event::Status(Status::Working), Event::ItemUpdated(Item::Tool(tool))] if *tool == call
        ));
        assert!(lead.take_worker_events().is_empty(), "taken once");
    }

    #[test]
    fn a_worker_transcript_takes_deltas_updates_and_approvals() {
        // A worker's session runs the lead's reducer on its own events.
        let mut worker = session();
        apply(
            &mut worker,
            vec![
                Event::Status(Status::Working),
                Event::ItemAdded(user("task", "Write the csv parser")),
                Event::ItemAdded(assistant("a", "Read")),
            ],
        );
        let events = apply(
            &mut worker,
            vec![
                Event::TextDelta { id: "a".into(), delta: "ing".into() },
                Event::ItemAdded(edit("e", ToolStatus::Running, Some("a\n"), "b\n")),
            ],
        );
        assert_eq!(text_of(&worker.items()[1]), "Reading");
        assert_eq!(events[0], AgentSessionEvent::TextAppended(1));
        assert!(events.contains(&AgentSessionEvent::ItemsAdded(2..3)));

        let events = apply(&mut worker, vec![Event::ItemUpdated(edit("e", ToolStatus::Done, Some("a\n"), "c\n"))]);
        assert_eq!(events[0], AgentSessionEvent::ItemChanged(2));
        assert_eq!(worker.work().files().len(), 1, "its edits are its own work");

        let approval = Approval {
            id: "Csv-approval-1".into(),
            request: None,
            expires_at: None,
            title: "Run cargo test?".into(),
            detail: None,
            tool: Some("e".into()),
            options: vec![ApprovalOption { id: "allow".into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce }],
        };
        apply(&mut worker, vec![Event::ApprovalRequested(approval)]);
        assert!(worker.needs_you());
        assert_eq!(worker.status(), &Status::NeedsYou);
        apply(&mut worker, vec![Event::ApprovalResolved { id: "Csv-approval-1".into() }]);
        assert!(!worker.needs_you());
        assert_eq!(worker.status(), &Status::Working);
    }

    #[test]
    fn a_replayed_transcript_goes_before_what_arrived_live() {
        let mut worker = session();
        apply(&mut worker, vec![Event::ItemAdded(assistant("live", "now"))]);
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        worker.prepend_items(vec![(user("dove-user-0", "task"), at), (assistant("dove-assistant-1", "before"), at)]);
        let events = std::mem::take(&mut worker.outbox);
        assert_eq!(events, vec![AgentSessionEvent::ItemsRemoved(0..1), AgentSessionEvent::ItemsAdded(0..3)]);
        assert_eq!(worker.item_index("live"), Some(2));
        assert_eq!(text_of(&worker.items()[0]), "task");
        // Deltas still find the live item.
        apply(&mut worker, vec![Event::TextDelta { id: "live".into(), delta: "!".into() }]);
        assert_eq!(text_of(&worker.items()[2]), "now!");
    }

    #[test]
    fn a_revived_workers_saved_work_goes_before_its_live_part() {
        let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        let revived = "dove closed while you were working, and has reopened";
        let saved = vec![
            (user("dove-u-1", "assignment"), at(1)),
            (assistant("dove-a-2", "wrote a.rs"), at(2)),
            (user("dove-u-3", revived), at(3)),
            (assistant("dove-a-4", "wrote b.rs"), at(4)),
            (user("dove-u-5", revived), at(5)),
            (assistant("dove-a-6", "writing c.rs"), at(6)),
        ];
        // Nothing live yet: all of it, with its times.
        assert_eq!(saved_before_live(saved.clone(), &[]), saved);
        // Revived again: what came before the prompt the live part opens with.
        let live = [user("dove-u-6.1", revived), assistant("dove-a-6.2", "writing c.rs")];
        assert_eq!(saved_before_live(saved.clone(), &live), saved[..4]);
        // Started in this session: all of it is live.
        assert!(saved_before_live(saved.clone(), &[user("dove-u-1", "assignment")]).is_empty());
        // Live items that don't open with a prompt: which part is live is unknown.
        assert!(saved_before_live(saved, &[assistant("x", "now")]).is_empty());
    }

    #[test]
    fn subagent_spans_start_once_and_end_when_finished() {
        let mut lead = session();
        let agent = |status| Subagent {
            id: "Csv".into(),
            name: "Csv".into(),
            task: "t".into(),
            status,
            usage: Usage::default(),
            role: None,
            model: None,
            activity: None,
            parent: None,
            agent: None,
            node: None,
            isolated: false,
            ran_ms: None,
        };
        apply(&mut lead, vec![Event::Subagents(vec![agent(Status::Working)])]);
        let (start, end) = lead.subagent_span("Csv").expect("known");
        assert_eq!(end, None);
        apply(&mut lead, vec![Event::Subagents(vec![agent(Status::Done)])]);
        let (again, end) = lead.subagent_span("Csv").expect("known");
        assert_eq!(again, start);
        assert!(end.is_some());
        apply(&mut lead, vec![Event::Subagents(vec![agent(Status::Working)])]);
        let (restarted, end) = lead.subagent_span("Csv").unwrap();
        assert_eq!(end, None, "working again");
        assert!(restarted >= start, "restarted span shifts forward to exclude idle gap");
        assert_eq!(lead.subagent_span("Nobody"), None);

        // One a resumed session lists again keeps how long it had run.
        let restored = Subagent { id: "Parser".into(), name: "Parser".into(), ran_ms: Some(120_000), ..agent(Status::Done) };
        apply(&mut lead, vec![Event::Subagents(vec![agent(Status::Working), restored])]);
        let (start, end) = lead.subagent_span("Parser").expect("known");
        assert_eq!(end.expect("finished").duration_since(start), Duration::from_secs(120));

        // The lead exiting stops the workers still running.
        apply(&mut lead, vec![Event::Exited { code: None, error: None }]);
        let grouped = lead.take_worker_events();
        assert!(matches!(grouped.as_slice(), [(name, events)] if &**name == "Csv" && matches!(events.as_slice(), [Event::Exited { .. }])));
    }

    #[test]
    fn a_rewind_drops_the_user_message_and_everything_after_it() {
        let mut session = session();
        apply(
            &mut session,
            vec![
                Event::ItemAdded(user("u1", "fix the gutter")),
                Event::ItemAdded(assistant("a1", "done")),
                Event::ItemAdded(user("u2", "now the tests")),
                Event::ItemAdded(tool("t", ToolStatus::Running)),
                Event::ItemAdded(assistant("a2", "running")),
            ],
        );
        let first_time = session.times()[0];
        // An echo alias into the range that goes.
        session.index.insert("backend-u2".into(), 2);

        let events = apply(&mut session, vec![Event::Rewound { user_index: 1, text: "now the tests".into() }]);
        assert_eq!(events, vec![AgentSessionEvent::ItemsRemoved(2..5)]);
        assert_eq!(session.items(), &[user("u1", "fix the gutter"), assistant("a1", "done")]);
        assert_eq!(session.item_index("u2"), None);
        assert_eq!(session.item_index("backend-u2"), None);
        assert_eq!(session.item_index("a1"), Some(1));
        assert!(session.tool_started.is_empty());
        assert_eq!(session.times()[0], first_time);
        assert_eq!(session.times().len(), 2);
        assert_eq!(session.take_composer_text().as_deref(), Some("now the tests"));
        assert_eq!(session.take_composer_text(), None, "taken once");

        // Later items are appended at the new end.
        let events = apply(&mut session, vec![Event::ItemAdded(assistant("a3", "again"))]);
        assert_eq!(events, vec![AgentSessionEvent::ItemsAdded(2..3)]);
        assert_eq!(session.item_index("a3"), Some(2));
    }

    #[test]
    fn a_rewind_and_new_items_in_one_batch() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(user("u1", "one")), Event::ItemAdded(assistant("a1", "x"))]);
        let events = apply(
            &mut session,
            vec![
                Event::TextDelta { id: "a1".into(), delta: "y".into() },
                Event::Rewound { user_index: 0, text: "one".into() },
                Event::ItemAdded(Item::Notice { id: "n".into(), level: ItemNoticeLevel::Info, text: "rewound".into() }),
            ],
        );
        // The change to a removed item is not reported.
        assert_eq!(events, vec![AgentSessionEvent::ItemsRemoved(0..2), AgentSessionEvent::ItemsAdded(0..1)]);
        assert_eq!(session.items().len(), 1);
        assert_eq!(session.item_index("n"), Some(0));
    }

    #[test]
    fn a_rewind_past_the_end_only_hands_back_the_text() {
        let mut session = session();
        apply(&mut session, vec![Event::ItemAdded(user("u1", "one"))]);
        let events = apply(&mut session, vec![Event::Rewound { user_index: 3, text: "lost".into() }]);
        assert!(events.is_empty());
        assert_eq!(session.items().len(), 1);
        assert_eq!(session.take_composer_text().as_deref(), Some("lost"));
    }

    fn edit(id: &str, status: ToolStatus, old: Option<&str>, new: &str) -> Item {
        Item::Tool(ToolCall {
            id: id.into(),
            kind: ToolKind::Edit,
            title: "Flush at the batch limit".into(),
            status,
            output: String::new(),
            locations: vec![PathBuf::from("./src/queue.rs")],
            diff: Some(Diff { path: PathBuf::from("./src/queue.rs"), old_text: old.map(str::to_owned), new_text: new.into() }),
            duration: None,
            card: None,
            input: None,
            exit: None,
        })
    }

    #[test]
    fn chained_edits_count_from_before_the_first() {
        let mut session = session();
        apply(
            &mut session,
            vec![
                Event::ItemAdded(edit("e1", ToolStatus::Done, Some("a\nb\nc\n"), "a\nB\nc\n")),
                Event::ItemAdded(edit("e2", ToolStatus::Running, Some("a\nB\nc\n"), "a\nB\nc\nd\n")),
            ],
        );
        let work = session.work();
        let [file] = work.files() else { panic!("one changed file") };
        assert_eq!((file.added, file.removed), (2, 1));
        assert_eq!(file.change, FileChange::Modified);
        let current = work.current().expect("editing");
        assert_eq!((current.item, current.line), (1, Some(4)));
        assert_eq!(work.activity()[0].title.as_ref(), "Edit queue.rs");

        // A status change alone keeps the counts and the revision of the file.
        let revision = work.files()[0].revision;
        apply(&mut session, vec![Event::ItemUpdated(edit("e2", ToolStatus::Done, Some("a\nB\nc\n"), "a\nB\nc\nd\n"))]);
        assert_eq!(session.work().files()[0].revision, revision);

        // A failed latest edit hands the caret back to the one before.
        apply(&mut session, vec![Event::ItemUpdated(edit("e2", ToolStatus::Failed, Some("a\nB\nc\n"), "a\nB\nc\nd\n"))]);
        assert_eq!(session.work().current().map(|current| current.item), Some(0));
    }

    #[test]
    fn unchained_edits_sum_and_reads_and_prompts_are_listed() {
        let mut session = session();
        let read = Item::Tool(ToolCall {
            id: "r".into(),
            kind: ToolKind::Read,
            title: "read: src/lib.rs".into(),
            status: ToolStatus::Done,
            output: "one\ntwo\n".into(),
            locations: vec![PathBuf::from("./src/lib.rs")],
            diff: None,
            duration: None,
            card: None,
            input: None,
            exit: None,
        });
        apply(
            &mut session,
            vec![
                Event::ItemAdded(user("u", "flush per frame")),
                Event::ItemAdded(read),
                Event::ItemAdded(edit("e1", ToolStatus::Done, None, "x\n")),
                Event::ItemAdded(edit("e2", ToolStatus::Done, Some("y\n"), "z\n")),
            ],
        );
        let work = session.work();
        assert_eq!(work.files()[0].change, FileChange::Added);
        assert_eq!((work.files()[0].added, work.files()[0].removed), (2, 1));
        assert_eq!(work.totals(), (2, 1));
        assert_eq!(work.reads().len(), 1);
        let titles: Vec<&str> = work.activity().iter().map(|row| row.title.as_ref()).collect();
        assert_eq!(titles, ["flush per frame", "Read src/lib.rs", "Edit queue.rs", "Edit queue.rs"]);

        // A rewind derives the work again from what is left.
        apply(&mut session, vec![Event::Rewound { user_index: 0, text: "flush per frame".into() }]);
        assert!(session.work().files().is_empty());
        assert!(session.work().activity().is_empty());
    }

    #[test]
    fn a_workers_request_is_answered_through_its_lead() {
        let cx = gpui_test::TestAppContext::single();
        let (lead, worker) = cx.update(|cx| {
            let lead = cx.new(|_| session());
            let worker = lead.update(cx, |lead, cx| lead.watch_worker(&Arc::from("Worker1"), cx));
            worker.update(cx, |worker, cx| worker.respond("a1".into(), "allow".into(), cx));
            (lead, worker)
        });
        cx.run_until_parked();
        cx.update(|cx| {
            // No backend in a test: the lead says so, not the worker's
            // transcript ("agent session has ended" there before).
            assert!(worker.read(cx).items().is_empty(), "{:?}", worker.read(cx).items());
            assert!(matches!(lead.read(cx).items(), [Item::Notice { text, .. }] if text.contains("session has ended")));
        });
    }

    #[test]
    fn a_task_you_renamed_keeps_its_name() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let session = cx.new(|_| session());
            session.update(cx, |session, cx| session.rename("gutter debounce".into(), cx));
            feed(&session, vec![Event::Title("Fix the flaky watcher".into())], cx);
            assert_eq!(session.read(cx).title().as_ref(), "gutter debounce", "the agent's title doesn't replace yours");
        });
    }

    #[test]
    fn a_rewind_not_made_final_stays_with_the_task_and_is_undone_when_it_closes() {
        let dir = std::env::temp_dir().join(format!("dove-pending-rewind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Rewound with "Undo them too": the agent's edit was taken back, and
        // the file it deleted was written again.
        let (edited, deleted) = (dir.join("gutter.rs"), dir.join("old.rs"));
        std::fs::write(&edited, "fn before() {}").unwrap();
        std::fs::write(&deleted, "fn old() {}").unwrap();
        let rewind = PendingRewind {
            item: 2,
            user: 1,
            restored: vec![(edited.clone(), Some("fn after() {}".into())), (deleted.clone(), None)],
            files_undone: true,
        };
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            install_store(cx);
            let task = cx.new(|_| session());
            task.update(cx, |task, cx| task.set_pending_rewind(Some(rewind.clone()), cx));
            // The session holds it, whatever view shows the task (or none).
            assert_eq!(task.read(cx).pending_rewind(), Some(&rewind));
            AgentStore::global(cx).update(cx, |store, cx| store.close(&task, cx));
            assert_eq!(task.read(cx).pending_rewind(), None);
        });
        // The files are as the agent's context says again.
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "fn after() {}");
        assert!(!deleted.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rewinding_or_truncating_drops_an_earlier_pending_rewind() {
        let rewind = PendingRewind { item: 2, user: 1, restored: Vec::new(), files_undone: false };
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let task = cx.new(|_| session());
            // Retry (which calls `rewind`) drops any pending rewind left from
            // an earlier "Rewind to here".
            task.update(cx, |task, cx| {
                task.set_pending_rewind(Some(rewind.clone()), cx);
                task.rewind(0, true, cx);
            });
            assert_eq!(task.read(cx).pending_rewind(), None);

            // A backend rewind event truncating the transcript drops it too.
            feed(
                &task,
                vec![
                    Event::ItemAdded(Item::User { id: "u1".into(), text: "first".into(), attachments: Vec::new() }),
                    Event::ItemAdded(Item::Assistant { id: "a1".into(), text: "reply".into() }),
                    Event::ItemAdded(Item::User { id: "u2".into(), text: "second".into(), attachments: Vec::new() }),
                ],
                cx,
            );
            task.update(cx, |task, cx| task.set_pending_rewind(Some(rewind.clone()), cx));
            feed(&task, vec![Event::Rewound { user_index: 0, text: "first".into() }], cx);
            assert_eq!(task.read(cx).pending_rewind(), None);
        });
    }

    #[test]
    fn reopened_session_preserves_prior_elapsed_time_from_item_times() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let task = cx.new(|_| session());
            let start_ms: i64 = 1_700_000_000_000;
            let ten_min_ms: i64 = 10 * 60 * 1_000;
            feed(
                &task,
                vec![
                    Event::ItemAdded(Item::User { id: "u1".into(), text: "build it".into(), attachments: Vec::new() }),
                    Event::ItemAdded(Item::Assistant { id: "a1".into(), text: "working".into() }),
                    Event::ItemTimes(vec![("u1".into(), start_ms), ("a1".into(), start_ms + ten_min_ms)]),
                ],
                cx,
            );
            let elapsed = task.read(cx).elapsed();
            assert!(elapsed >= Duration::from_secs(600), "expected >= 10m, got {elapsed:?}");
            assert_eq!(crate::tasks::spent(elapsed, Some(0.29)), "10m · $0.29");
        });
    }

    #[test]
    fn a_starting_session_is_live_queues_commands_and_closes_cleanly() {
        let mut s = session();
        s.starting = true;
        assert!(s.is_live(), "a session starting on the background executor accepts commands");
        assert!(s.send_core(Command::Cancel));
        assert_eq!(s.pending_commands.len(), 1);
        assert!(s.end_core(), "closing before startup finishes stops it cleanly");
        assert!(!s.is_live());
        assert!(s.pending_commands.is_empty());
    }

    #[test]
    fn stream_delta_classifier_coalesces_only_text_and_usage_deltas() {
        assert!(is_stream_delta(&Event::TextDelta { id: "a1".into(), delta: "hi".into() }));
        assert!(is_stream_delta(&Event::Usage(Usage::default())));
        assert!(is_stream_delta(&Event::Worker {
            agent: "worker".into(),
            event: Box::new(Event::TextDelta { id: "w1".into(), delta: "tok".into() }),
        }));
        assert!(!is_stream_delta(&Event::Status(Status::Done)));
        assert!(!is_stream_delta(&Event::Exited { code: Some(0), error: None }));
        assert!(!is_stream_delta(&Event::Worker { agent: "worker".into(), event: Box::new(Event::Status(Status::NeedsYou)) }));
    }

    #[test]
    fn promoted_side_thread_detaches_root_and_owns_its_own_btw_threads() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let task1 = cx.new(|_| session());
            feed(&task1, vec![Event::SessionId("task1".into())], cx);

            let task2 = cx.new(|_| session());
            feed(
                &task2,
                vec![
                    Event::SessionId("task2".into()),
                    Event::SideThread(SideThread {
                        root_session_id: Some("task1".into()),
                        forked_items: 2,
                        forked_messages: 2,
                        promoted: true,
                    }),
                ],
                cx,
            );
            assert!(!task2.read(cx).is_unpromoted_side_thread());
            assert_eq!(task2.read(cx).side_thread_root(), None, "promoted task must have no active parent tether");
            assert_eq!(task2.read(cx).side_thread().map(|s| s.forked_messages), Some(2), "fork provenance kept");

            let btw_of_task2 = cx.new(|_| session());
            feed(
                &btw_of_task2,
                vec![
                    Event::SessionId("btw2".into()),
                    Event::SideThread(SideThread {
                        root_session_id: Some("task2".into()),
                        forked_items: 4,
                        forked_messages: 4,
                        promoted: false,
                    }),
                ],
                cx,
            );
            assert!(btw_of_task2.read(cx).is_unpromoted_side_thread());
            assert_eq!(btw_of_task2.read(cx).side_thread_root().map(Arc::as_ref), Some("task2"));

            let store = cx.new(|_| AgentStore {
                flock: None,
                acp_agents: Vec::new(),
                loading: false,
                sessions: vec![task1, task2, btw_of_task2.clone()],
                session_subscriptions: HashMap::new(),
                mcp_servers: Vec::new(),
                project: None,
                mcp_task: None,
                capture: CaptureTarget::new(),
                panes: RefCell::new(Vec::new()),
                _load: Task::ready(()),
                _subscriptions: Vec::new(),
            });
            assert!(store.read(cx).side_threads_of("task1", cx).is_empty());
            let task2_sides = store.read(cx).side_threads_of("task2", cx);
            assert_eq!(task2_sides.len(), 1);
            assert_eq!(task2_sides[0], btw_of_task2);
        });
    }

    #[test]
    fn promote_side_thread_in_place_keeps_running_session_alive() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let (mut s, cmd_rx) = live_session();
            s.session_id = Some("btw1".into());
            s.status = Status::Working;
            s.side_thread = Some(SideThread { root_session_id: Some("root".into()), forked_items: 3, forked_messages: 2, promoted: false });
            let s = cx.new(|_| s);

            s.update(cx, |s, cx| s.promote_side_thread(cx));

            let read = s.read(cx);
            assert_eq!(read.status(), &Status::Working, "in-place promote must not stop or interrupt a working session");
            assert!(read.is_live(), "live backend handle must stay attached");
            assert!(!read.is_unpromoted_side_thread());
            assert_eq!(read.side_thread_root(), None);
            assert_eq!(read.side_thread().map(|side| (side.forked_items, side.forked_messages)), Some((3, 2)));

            assert!(matches!(cmd_rx.try_recv(), Ok(Command::PromoteSideThread)));
            assert!(cmd_rx.try_recv().is_err(), "promote must not send Cancel or Close");

            // A stale startup Event::SideThread(promoted: false) arriving out of
            // order must not regress promoted back to false while still keeping
            // refreshed fork counts.
            feed(
                &s,
                vec![Event::SideThread(SideThread {
                    root_session_id: Some("root".into()),
                    forked_items: 5,
                    forked_messages: 4,
                    promoted: false,
                })],
                cx,
            );
            let read = s.read(cx);
            assert!(!read.is_unpromoted_side_thread());
            assert_eq!(read.side_thread_root(), None);
            assert_eq!(read.side_thread().map(|side| (side.forked_items, side.forked_messages)), Some((5, 4)));

            // Promoting an exited/non-live side thread still detaches it cleanly
            // without injecting a spurious "agent session has ended" error notice.
            let mut exited = session();
            exited.session_id = Some("btw-exited".into());
            exited.status = Status::Exited;
            exited.side_thread =
                Some(SideThread { root_session_id: Some("root".into()), forked_items: 2, forked_messages: 1, promoted: false });
            let exited = cx.new(|_| exited);
            exited.update(cx, |s, cx| s.promote_side_thread(cx));
            let read = exited.read(cx);
            assert!(!read.is_live());
            assert!(!read.is_unpromoted_side_thread());
            assert_eq!(read.side_thread_root(), None);
            assert!(read.items().is_empty(), "promoting an exited side thread must not append a send-error notice");
        });
    }

    #[test]
    fn set_flow_tracks_pending_flow_until_loaded_and_ignores_exited_sessions() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let (mut s, cmd_rx) = live_session();
            s.status = Status::Working;
            let s = cx.new(|_| s);
            let builtin = dove_flow::to_json(&dove_flow::default_flow(&[], false));
            feed(
                &s,
                vec![Event::Flow(FlowEvent::Loaded {
                    flow: dove_flow::BUILTIN_ID.into(),
                    name: "Default team".into(),
                    rev: 1,
                    chosen_by: dove_agents::ChosenBy::Builtin,
                    file: builtin.into(),
                })],
                cx,
            );
            assert_eq!(s.read(cx).pending_flow(), None);

            let target = FlowChoice::Saved("review".into());
            s.update(cx, |s, cx| s.set_flow(target.clone(), cx));
            assert_eq!(s.read(cx).flow_choice(), Some(&target));
            assert_eq!(s.read(cx).pending_flow(), Some(&target));
            assert!(matches!(cmd_rx.try_recv(), Ok(Command::SetFlow { flow }) if flow == target));

            let mut review_flow = dove_flow::default_flow(&[], false);
            review_flow.id = dove_flow::model::FlowId::new("review");
            review_flow.name = "Review first".into();
            feed(
                &s,
                vec![Event::Flow(FlowEvent::Loaded {
                    flow: "review".into(),
                    name: "Review first".into(),
                    rev: 2,
                    chosen_by: dove_agents::ChosenBy::Chat,
                    file: dove_flow::to_json(&review_flow).into(),
                })],
                cx,
            );
            assert_eq!(s.read(cx).pending_flow(), None);
            assert_eq!(s.read(cx).flow().map(|flow| &*flow.id), Some("review"));

            // Exited session: failed send must not overwrite flow_choice or pending_flow.
            let mut exited = session();
            exited.status = Status::Exited;
            let exited = cx.new(|_| exited);
            exited.update(cx, |s, cx| s.set_flow(target, cx));
            assert_eq!(exited.read(cx).flow_choice(), None);
            assert_eq!(exited.read(cx).pending_flow(), None);
        });
    }

    #[test]
    fn a_turn_started_after_an_approval_resolves_starts_the_turn_clock() {
        let mut s = session();
        // Turn 1 ends, clearing turn_started.
        apply(&mut s, vec![Event::Status(Status::Working)]);
        assert!(s.turn_started().is_some());
        apply(&mut s, vec![Event::Status(Status::Done)]);
        assert!(s.turn_started().is_none());

        // A downstream flow approval asks, then the user approves: status
        // moves optimistically to Working while turn_started stays None.
        let approval = Approval {
            id: "flow-ask-1".into(),
            request: None,
            expires_at: None,
            title: "Approve plan?".into(),
            detail: None,
            tool: None,
            options: vec![ApprovalOption { id: "approve".into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce }],
        };
        apply(&mut s, vec![Event::ApprovalRequested(approval)]);
        assert_eq!(s.status(), &Status::NeedsYou);
        assert!(s.turn_started().is_none());

        apply(&mut s, vec![Event::ApprovalResolved { id: "flow-ask-1".into() }]);
        assert_eq!(s.status(), &Status::Working);
        assert!(s.turn_started().is_none());

        // The entry agent starts Turn 2: backend Status::Working must start
        // the turn clock even though ApprovalResolved already set Working.
        let events = apply(&mut s, vec![Event::Status(Status::Working)]);
        let started = s.turn_started().expect("turn_started must be set when the new turn starts");
        assert!(events.contains(&AgentSessionEvent::StatusChanged));

        // A duplicate Status::Working while the turn is already clocked keeps
        // the original turn start without emitting a spurious status change.
        let dup = apply(&mut s, vec![Event::Status(Status::Working)]);
        assert_eq!(s.turn_started(), Some(started));
        assert!(!dup.contains(&AgentSessionEvent::StatusChanged));
    }

    #[test]
    fn live_turn_items_after_approval_start_turn_clock_unless_held() {
        let approval = || Approval {
            id: "flow-ask-2".into(),
            request: None,
            expires_at: None,
            title: "Continue?".into(),
            detail: None,
            tool: None,
            options: vec![ApprovalOption { id: "approve".into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce }],
        };

        // Tool running arriving without a fresh Status::Working still clocks the turn.
        let mut s = session();
        apply(
            &mut s,
            vec![Event::Status(Status::Done), Event::ApprovalRequested(approval()), Event::ApprovalResolved { id: "flow-ask-2".into() }],
        );
        assert_eq!(s.status(), &Status::Working);
        assert!(s.turn_started().is_none());
        let events = apply(&mut s, vec![Event::ItemAdded(tool("t1", ToolStatus::Running))]);
        assert!(s.turn_started().is_some());
        assert!(events.contains(&AgentSessionEvent::StatusChanged));

        // Streaming text delta arriving without a fresh Status::Working also clocks the turn.
        let mut streaming = session();
        apply(
            &mut streaming,
            vec![Event::Status(Status::Done), Event::ApprovalRequested(approval()), Event::ApprovalResolved { id: "flow-ask-2".into() }],
        );
        let events = apply(&mut streaming, vec![Event::TextDelta { id: "a1".into(), delta: "working".into() }]);
        assert!(streaming.turn_started().is_some());
        assert!(events.contains(&AgentSessionEvent::StatusChanged));

        // While held for subagents, Status::Working must not start the lead's turn clock.
        let mut held = session();
        apply(&mut held, vec![Event::Status(Status::Working), Event::Held(true)]);
        assert!(held.is_held() && held.turn_started().is_none());
        apply(&mut held, vec![Event::ApprovalRequested(approval()), Event::ApprovalResolved { id: "flow-ask-2".into() }]);
        let events = apply(&mut held, vec![Event::Status(Status::Working)]);
        assert!(held.is_held());
        assert!(held.turn_started().is_none());
        assert!(!events.contains(&AgentSessionEvent::StatusChanged));
    }

    #[test]
    fn a_non_working_status_clears_held_for_the_next_turn() {
        let mut s = session();
        apply(&mut s, vec![Event::Status(Status::Working), Event::Held(true)]);
        assert!(s.is_held());
        // Settling to Idle without an explicit Held(false) must clear held.
        apply(&mut s, vec![Event::Status(Status::Idle)]);
        assert!(!s.is_held());
        apply(&mut s, vec![Event::Status(Status::Working)]);
        assert!(!s.is_held(), "a new turn after Idle must not inherit stale held state");
        assert!(s.turn_started().is_some());
    }

    #[test]
    fn a_finished_flow_settles_optimistic_working_status_after_approval() {
        let run_start = |id: &str| Event::Flow(FlowEvent::RunStarted { run: id.into(), trigger: "prompt".into(), at: 0, budget_usd: None });
        let run_end = |id: &str, outcome: RunOutcome| {
            Event::Flow(FlowEvent::RunFinished { run: id.into(), outcome, cost_usd: 0., duration_ms: 10, files: None })
        };
        let approval = |id: &str| Approval {
            id: id.into(),
            request: None,
            expires_at: None,
            title: "Proceed?".into(),
            detail: None,
            tool: None,
            options: vec![ApprovalOption { id: "approve".into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce }],
        };

        for (outcome, expected) in [
            (RunOutcome::Success, Status::Done),
            (RunOutcome::Stopped, Status::Idle),
            (RunOutcome::Failure("check failed".into()), Status::Failed("check failed".into())),
        ] {
            let mut s = session();
            apply(
                &mut s,
                vec![
                    Event::Status(Status::Done),
                    run_start("r1"),
                    Event::ApprovalRequested(approval("a1")),
                    Event::ApprovalResolved { id: "a1".into() },
                ],
            );
            assert_eq!(s.status(), &Status::Working);
            assert!(s.turn_started().is_none());
            let events = apply(&mut s, vec![run_end("r1", outcome)]);
            assert_eq!(s.status(), &expected);
            assert!(events.contains(&AgentSessionEvent::StatusChanged));
        }

        // While the agent's own turn is running (turn_started is Some), RunFinished
        // leaves status to the backend's own Status event.
        let mut active = session();
        apply(&mut active, vec![Event::Status(Status::Working), run_start("r2")]);
        assert!(active.turn_started().is_some());
        apply(&mut active, vec![run_end("r2", RunOutcome::Success)]);
        assert_eq!(active.status(), &Status::Working);
    }

    #[test]
    fn exiting_finalizes_an_active_flow_run() {
        let mut crashed = session();
        apply(
            &mut crashed,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "custom".into(),
                    name: "Custom".into(),
                    rev: 1,
                    chosen_by: dove_agents::ChosenBy::Chat,
                    file: "".into(),
                }),
                Event::Status(Status::Working),
                Event::Flow(FlowEvent::RunStarted { run: "r1".into(), trigger: "t".into(), at: 10, budget_usd: None }),
                Event::Flow(FlowEvent::Node {
                    run: "r1".into(),
                    node: "coder".into(),
                    state: dove_agents::NodeState::Running,
                    detail: None,
                }),
            ],
        );
        assert!(crashed.flow().unwrap().running());
        let events = apply(&mut crashed, vec![Event::Exited { code: Some(1), error: None }]);
        assert!(events.contains(&AgentSessionEvent::FlowChanged));
        let flow = crashed.flow().unwrap();
        assert!(!flow.running());
        let run = flow.run.as_ref().unwrap();
        assert!(matches!(
            run.finished.as_ref().map(|f| &f.outcome),
            Some(dove_agents::RunOutcome::Failure(why)) if why.as_ref() == "exited with code 1"
        ));
        assert!(matches!(run.nodes["coder"].state, dove_agents::NodeState::Failed(_)));

        let mut clean = session();
        apply(
            &mut clean,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "custom".into(),
                    name: "Custom".into(),
                    rev: 1,
                    chosen_by: dove_agents::ChosenBy::Chat,
                    file: "".into(),
                }),
                Event::Status(Status::Working),
                Event::Flow(FlowEvent::RunStarted { run: "r2".into(), trigger: "t".into(), at: 10, budget_usd: None }),
            ],
        );
        let events = apply(&mut clean, vec![Event::Exited { code: Some(0), error: None }]);
        assert!(events.contains(&AgentSessionEvent::FlowChanged));
        assert!(!clean.flow().unwrap().running());
        assert_eq!(
            clean.flow().unwrap().run.as_ref().and_then(|r| r.finished.as_ref()).map(|f| &f.outcome),
            Some(&dove_agents::RunOutcome::Stopped)
        );
    }

    #[test]
    fn run_messages_scopes_messages_to_current_flow_run() {
        let mut s = session();
        apply(
            &mut s,
            vec![
                Event::Flow(FlowEvent::Loaded {
                    flow: "custom".into(),
                    name: "Custom".into(),
                    rev: 1,
                    chosen_by: dove_agents::ChosenBy::Chat,
                    file: "".into(),
                }),
                Event::Flow(FlowEvent::RunStarted { run: "r1".into(), trigger: "t".into(), at: 10, budget_usd: None }),
                Event::AgentMessage {
                    id: "m1".into(),
                    from: "Coder".into(),
                    to: "Reviewer".into(),
                    body: "run 1 message".into(),
                    at: 11,
                    kind: MessageKind::Question,
                    reply_to: None,
                },
            ],
        );
        assert_eq!(s.run_messages().len(), 1);
        assert_eq!(s.run_messages()[0].body, "run 1 message");

        // Starting Run #2 clears the active run's message slice while keeping full session history.
        apply(&mut s, vec![Event::Flow(FlowEvent::RunStarted { run: "r2".into(), trigger: "t".into(), at: 20, budget_usd: None })]);
        assert!(s.run_messages().is_empty());
        assert_eq!(s.messages().len(), 1);

        apply(
            &mut s,
            vec![Event::AgentMessage {
                id: "m2".into(),
                from: "Coder-2".into(),
                to: "Reviewer-2".into(),
                body: "run 2 message".into(),
                at: 21,
                kind: MessageKind::Question,
                reply_to: None,
            }],
        );
        assert_eq!(s.run_messages().len(), 1);
        assert_eq!(s.run_messages()[0].body, "run 2 message");
    }

    #[test]
    fn a_live_post_entry_flow_keeps_session_busy_and_pumps_queue_on_run_finished() {
        let (mut session, sent) = live_session();
        let loaded = Event::Flow(FlowEvent::Loaded {
            flow: "entry-post".into(),
            name: "Entry post".into(),
            rev: 1,
            chosen_by: dove_agents::ChosenBy::Project,
            file: "".into(),
        });
        let started = |run: &str| Event::Flow(FlowEvent::RunStarted { run: run.into(), trigger: "p".into(), at: 0, budget_usd: None });
        let finished = |run: &str, outcome: dove_agents::RunOutcome| {
            Event::Flow(FlowEvent::RunFinished { run: run.into(), outcome, cost_usd: 0.0, duration_ms: 10, files: None })
        };

        deliver(&mut session, vec![loaded, Event::Status(Status::Idle)]);
        session.submit_core("first".into(), Vec::new());
        assert_eq!(sent_texts(&sent), ["prompt first"]);
        deliver(&mut session, vec![Event::Status(Status::Working), started("r1")]);

        // Held for subagents still allows immediate chat messages.
        deliver(&mut session, vec![Event::Held(true)]);
        assert!(session.is_held() && session.has_live_flow_run() && !session.is_busy());
        deliver(&mut session, vec![Event::Held(false)]);

        // Entry agent finishes (`Status::Done`) while post-entry steps keep `r1` live.
        deliver(&mut session, vec![Event::Status(Status::Done)]);
        assert!(!session.is_working());
        assert!(session.has_live_flow_run());
        assert!(session.is_busy(), "live post-entry flow run must keep session busy");

        // New prompts and steers queue while post-entry steps run.
        session.submit_core("second".into(), Vec::new());
        session.steer_core("urgent".into(), Vec::new());
        assert!(sent_texts(&sent).is_empty(), "prompts must wait for the live flow run to finish");
        let queued: Vec<&str> = session.queue().iter().map(|q| q.text.as_str()).collect();
        assert_eq!(queued, ["urgent", "second"]);

        // Once RunFinished arrives, the session stops being busy and pumps the front prompt.
        deliver(&mut session, vec![finished("r1", dove_agents::RunOutcome::Success)]);
        assert!(!session.has_live_flow_run());
        assert_eq!(sent_texts(&sent), ["prompt urgent"]);
        assert_eq!(session.queue().len(), 1);

        // Post-entry AskMeFirst approval resolved optimistically sets `Working`
        // without a turn; `RunFinished` settles status back to `Done`.
        deliver(&mut session, vec![Event::Status(Status::Working), started("r2"), Event::Status(Status::Done)]);
        deliver(
            &mut session,
            vec![Event::ApprovalRequested(Approval {
                id: "ask-1".into(),
                request: None,
                expires_at: None,
                title: "Deploy?".into(),
                detail: None,
                tool: None,
                options: vec![ApprovalOption { id: "approve".into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce }],
            })],
        );
        assert_eq!(session.status(), &Status::NeedsYou);
        deliver(&mut session, vec![Event::ApprovalResolved { id: "ask-1".into() }]);
        assert_eq!(session.status(), &Status::Working);
        deliver(&mut session, vec![finished("r2", dove_agents::RunOutcome::Success)]);
        assert_eq!(session.status(), &Status::Done, "post-entry RunFinished must settle optimistic Working status");
        assert_eq!(sent_texts(&sent), ["prompt second"]);
        assert!(session.queue().is_empty());
    }
}
