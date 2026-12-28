//! The multi-agent orchestration view (`design/dove-orchestration-dusk.png`,
//! frame 16520) of a Flock run: three blocks over one
//! [`Orchestration`], which follows the lead's [`AgentSession`].
//!
//! - [`lead::LeadPanel`], left: the lead's block. The prompt that started
//!   the run and the lead's answer, the plan as numbered rows (the Flock
//!   board, else the lead's todo list, else the workers' tasks) with a
//!   status icon each, a compact worker list (progress, cost, time) and a
//!   steer input that reaches every agent, or one with `@worker`.
//! - [`workers::WorkersPanel`], right top: the workers as a List (the
//!   default), a Graph (Plan → workers → Judge → Merge) or a Timeline (a
//!   Gantt of their spans). Cards show the task, the worktree of isolated
//!   workers, progress, files read and edited, and cost.
//! - [`needs::NeedsPanel`], right bottom: what waits on the user. Approvals
//!   (relayed from the workers by the lead's desk), isolated workers'
//!   changes held for review (Review diff opens the stored patch, Merge
//!   applies it) and questions workers asked the lead with `ask_agent`
//!   (Answer replies as the lead).
//!
//! Held changes come from `dove_agent::isolation`: an isolated worker whose
//! task says `merge: "review"` (or every one, with the "Hold isolated
//! changes for review" setting the Needs you menu toggles) keeps its
//! worktree and patch until merged or discarded here. The view opens from
//! the Flock card's Watch and from the "Orchestration view" command.

pub mod lead;
pub(crate) mod model;
pub mod needs;
pub mod workers;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agent::isolation::{self, HeldMerge, MergeMode};
use dove_agents::{Attachment, Command, Status, Subagent};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{PanelState, panel_handle, register_panel},
    h_flex,
};
use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentSessionEvent, AgentStore, is_running},
    chrome::agent_stack::flock_logo,
    panes::{PaneDeps, Tool, Tools},
    project::NoticeLevel,
    theme::Tokens,
    workspace::notify,
};

use model::{Held, Phase, Steered};

pub const LEAD_PANEL: &str = "dove.orchestration.lead";
pub const WORKERS_PANEL: &str = "dove.orchestration.workers";
pub const NEEDS_PANEL: &str = "dove.orchestration.needs";
/// The live run of the session's Flock flow (`flow_editor::run_view`).
pub const FLOW_PANEL: &str = "dove.orchestration.flow";

/// Clocks and live bars redraw this often while anything runs.
const TICK: Duration = Duration::from_secs(1);
/// Held changes and worktrees are looked at again this soon after the run
/// changed, and at least this often while the view is open.
const REFRESH_SOON: Duration = Duration::from_secs(2);
const REFRESH_EVERY: Duration = Duration::from_secs(20);

/// Which way the Workers block shows the workers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerView {
    /// Cards in a column (the default: the user prefers simple).
    #[default]
    List,
    /// Plan → workers → Judge → Merge.
    Graph,
    /// A Gantt of the workers' spans.
    Timeline,
}

/// What the three blocks share: the lead's session, the chosen worker view,
/// and what is read from disk in the background (held changes, which
/// workers have worktrees, the branch merges land on, the judge's model).
pub struct Orchestration {
    session: Entity<AgentSession>,
    view: WorkerView,
    held: Vec<HeldMerge>,
    /// Workers whose held change is being merged or discarded.
    busy: HashSet<String>,
    /// Workers with a copy of the project (isolated).
    isolated: HashSet<String>,
    branch: Option<SharedString>,
    /// The reviewer role's model, for the Judge node.
    judge: Option<SharedString>,
    /// Whether isolated changes wait for review by default; `None` until
    /// read.
    hold_review: Option<bool>,
    /// Held changes and worktrees are due a fresh look: a worker started
    /// or finished, or the lead's turn ended.
    dirty: bool,
    /// How many workers there were, and how many had finished, at the
    /// last look: the run's edits stream in, but only these move held
    /// changes.
    seen: (usize, usize),
    /// Last `AgentSession::held_merges_revision()` observed, so merging or
    /// discarding in `TaskView` or `ChangesView` syncs here immediately.
    seen_held_rev: u64,
    last_refresh: Option<Instant>,
    /// What the user sent from the steer box, oldest first.
    steered: Vec<Steered>,
    /// Restored workers whose saved transcripts were asked for, so their
    /// cards count what they read and edited before dove reopened.
    replayed: HashSet<Arc<str>>,
    _load_steered: Option<Task<()>>,
    refreshing: Option<Task<()>>,
    _ticker: Task<()>,
    _subscription: Subscription,
}

impl Orchestration {
    pub fn new(session: Entity<AgentSession>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&session, |this, session, event: &AgentSessionEvent, cx| match event {
            AgentSessionEvent::FlockChanged | AgentSessionEvent::StatusChanged => {
                this.mark_delivered(cx);
                this.replay_restored(cx);
                let session_ref = session.read(cx);
                let subagents = session_ref.subagents();
                let seen = (subagents.len(), subagents.iter().filter(|agent| finished(&agent.status)).count());
                if seen != this.seen || matches!(event, AgentSessionEvent::StatusChanged) {
                    this.seen = seen;
                    this.dirty = true;
                }
                let held_rev = session_ref.held_merges_revision();
                if held_rev != this.seen_held_rev {
                    this.seen_held_rev = held_rev;
                    this.held = session_ref.held_merges().to_vec();
                }
                cx.notify();
            }
            AgentSessionEvent::Activity | AgentSessionEvent::NeedsYouChanged | AgentSessionEvent::Message(_) => {
                this.mark_delivered(cx);
                cx.notify()
            }
            _ => {}
        });
        let ticker = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |this, cx| {
                    let due = this.last_refresh.is_none_or(|last| {
                        let since = last.elapsed();
                        (this.dirty && since >= REFRESH_SOON) || since >= REFRESH_EVERY
                    });
                    if due && this.refreshing.is_none() {
                        this.refresh(cx);
                    }
                    if this.any_running(cx) {
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let seen_held_rev = session.read(cx).held_merges_revision();
        let mut this = Self {
            session,
            view: WorkerView::default(),
            held: Vec::new(),
            busy: HashSet::new(),
            isolated: HashSet::new(),
            branch: None,
            judge: None,
            hold_review: None,
            dirty: true,
            seen: (0, 0),
            seen_held_rev,
            last_refresh: None,
            steered: Vec::new(),
            replayed: HashSet::new(),
            _load_steered: None,
            refreshing: None,
            _ticker: ticker,
            _subscription: subscription,
        };
        this.refresh(cx);
        this.replay_restored(cx);
        this.load_steered(cx);
        this
    }

    pub fn session(&self) -> &Entity<AgentSession> {
        &self.session
    }

    pub fn view(&self) -> WorkerView {
        self.view
    }

    pub fn set_view(&mut self, view: WorkerView, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            cx.notify();
        }
    }

    /// Held changes, by worker.
    pub fn held(&self) -> &[HeldMerge] {
        &self.held
    }

    pub fn held_of(&self, worker: &str) -> Option<&HeldMerge> {
        self.held.iter().find(|held| held.worker == worker)
    }

    /// The held changes as the queue counts them.
    pub(crate) fn held_summary(&self) -> Vec<Held> {
        self.held.iter().map(|held| Held { worker: held.worker.as_str().into(), clean: held.clean }).collect()
    }

    pub fn is_busy(&self, worker: &str) -> bool {
        self.busy.contains(worker)
    }

    pub fn is_isolated(&self, worker: &str) -> bool {
        self.isolated.contains(worker)
    }

    pub fn branch(&self) -> Option<&SharedString> {
        self.branch.as_ref()
    }

    pub fn judge(&self) -> Option<&SharedString> {
        self.judge.as_ref()
    }

    pub fn hold_review(&self) -> Option<bool> {
        self.hold_review
    }

    /// Whether the lead or any worker still runs.
    fn any_running(&self, cx: &App) -> bool {
        let session = self.session.read(cx);
        session.is_working() || session.subagents().iter().any(|agent| is_running(&agent.status))
    }

    /// Read the held changes, the workers' copies, the branch and the
    /// judge's model again, in the background.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.dirty = false;
        self.last_refresh = Some(Instant::now());
        let session = self.session.read(cx);
        let cwd = session.cwd().to_path_buf();
        let session_id = session.session_id().cloned();
        let want_judge = self.judge.is_none();
        let job = cx.background_executor().spawn(async move { read_disk(cwd, session_id, want_judge) });
        self.refreshing = Some(cx.spawn(async move |this, cx| {
            let read = job.await;
            let _ = this.update(cx, |this, cx| {
                this.refreshing = None;
                this.held = read.held;
                this.isolated = read.isolated;
                this.branch = read.branch.map(SharedString::from);
                this.hold_review = read.hold_review;
                if read.judge.is_some() {
                    this.judge = read.judge.map(SharedString::from);
                }
                cx.notify();
            });
        }));
    }

    /// Apply `worker`'s held patch to the lead's tree.
    pub fn merge(&mut self, worker: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(worker, true, window, cx);
    }

    /// Throw `worker`'s held change away, with its copy.
    pub fn discard(&mut self, worker: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(worker, false, window, cx);
    }

    fn settle(&mut self, worker: &str, merge: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session_id) = self.session.read(cx).session_id().cloned() else {
            return;
        };
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            notify(window, cx, NoticeLevel::Error, "No configuration folder for Flock's held changes");
            return;
        };
        if !self.busy.insert(worker.to_string()) {
            return;
        }
        cx.notify();
        let name = worker.to_string();
        let job = cx.background_executor().spawn({
            let name = name.clone();
            async move {
                if merge {
                    isolation::merge_held(&agent_dir, &session_id, &name)
                } else {
                    isolation::discard_held(&agent_dir, &session_id, &name).map(|()| Vec::new())
                }
            }
        });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&name);
                let (level, text) = match (&result, merge) {
                    (Ok(files), true) => (NoticeLevel::Success, format!("Merged {name}'s change: {}", files_label(files.len()))),
                    (Ok(_), false) => (NoticeLevel::Info, format!("Discarded {name}'s change")),
                    (Err(error), true) => (NoticeLevel::Error, format!("Couldn't merge {name}'s change: {error}")),
                    (Err(error), false) => (NoticeLevel::Error, format!("Couldn't discard {name}'s change: {error}")),
                };
                if result.is_ok() {
                    this.held.retain(|held| held.worker != name);
                    // Merged: the worker's edits are the session's change now;
                    // discarded: clear its held entry and held edits everywhere.
                    if merge {
                        this.session.update(cx, |session, cx| session.worker_merged(&name, cx));
                    } else {
                        this.session.update(cx, |session, cx| session.worker_discarded(&name, cx));
                    }
                    this.seen_held_rev = this.session.read(cx).held_merges_revision();
                }
                this.refresh(cx);
                let _ = window_handle.update(cx, |_, window, cx| notify(window, cx, level, text));
            });
        })
        .detach();
    }

    /// Turn holding isolated workers' changes for review on or off (Flock's
    /// `isolation.merge` setting).
    pub fn set_hold_review(&mut self, hold: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            return;
        };
        self.hold_review = Some(hold);
        cx.notify();
        let mode = if hold { MergeMode::Review } else { MergeMode::Patch };
        let job = cx.background_executor().spawn(async move { isolation::set_default_merge(&agent_dir, mode) });
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            if let Err(error) = job.await {
                let _ = this.update(cx, |this, cx| {
                    this.refresh(cx);
                    let text = format!("Couldn't save the review setting: {error:#}");
                    let _ = window_handle.update(cx, |_, window, cx| notify(window, cx, NoticeLevel::Error, text));
                });
            }
        })
        .detach();
    }

    /// Send `text` and `attachments` to every agent of the run, or to
    /// `worker` alone, posted on the bus as the lead (a worker sees it at its
    /// next step, the attachments as paths it reads). With no worker
    /// running, a message to everyone steers the lead.
    pub fn steer(&mut self, worker: Option<Arc<str>>, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        let session = self.session.read(cx);
        let workers_running = session.subagents().iter().any(|agent| is_running(&agent.status));
        // A message on the bus is kept to show under the lead; one to the
        // lead itself is its chat's.
        let to = worker.clone().or_else(|| workers_running.then(|| Arc::from("#flock")));
        if let Some(to) = to {
            let revives = session.subagents().iter().any(|agent| *agent.name == *to && !is_running(&agent.status));
            let since = session.messages().len();
            self.steered.push(Steered { to, text: text.trim().to_string(), since, revives, delivered: false });
            self.save_steered(cx);
            cx.notify();
        }
        self.session.update(cx, |session, cx| match worker {
            Some(worker) => {
                session.command(Command::Message { to: worker, text, attachments }, cx);
            }
            None if workers_running => {
                session.command(Command::Message { to: "#flock".into(), text, attachments }, cx);
            }
            None => session.steer(text, attachments, cx),
        });
    }

    /// What the user sent from the steer box, oldest first.
    pub(crate) fn steered(&self) -> &[Steered] {
        &self.steered
    }

    /// Mark the steer messages that reached their worker since the last
    /// look (once delivered, they stay so).
    fn mark_delivered(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let mut changed = false;
        for steered in self.steered.iter_mut().filter(|steered| !steered.delivered) {
            let running = session.subagents().iter().any(|agent| *agent.name == *steered.to && is_running(&agent.status));
            steered.delivered = model::delivered(steered, session.messages(), running);
            changed |= steered.delivered;
        }
        if changed {
            self.save_steered(cx);
        }
    }

    /// Where this run's steer messages are kept, once its session is saved.
    fn steered_path(&self, cx: &App) -> Option<PathBuf> {
        let session_id = self.session.read(cx).session_id()?.clone();
        Some(steered_path(&dove_agents::native::agent_dir()?, &session_id))
    }

    /// The steer messages a session sent before dove reopened, put before
    /// any sent since.
    fn load_steered(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.steered_path(cx) else { return };
        let job = cx.background_executor().spawn(async move { load_steered(&path) });
        self._load_steered = Some(cx.spawn(async move |this, cx| {
            let saved = job.await;
            let _ = this.update(cx, |this, cx| {
                if !saved.is_empty() {
                    this.steered.splice(0..0, saved);
                    cx.notify();
                }
            });
        }));
    }

    /// Keep the steer messages with the run, in the background.
    fn save_steered(&self, cx: &mut Context<Self>) {
        let Some(path) = self.steered_path(cx) else { return };
        let steered = self.steered.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = save_steered(&path, &steered) {
                    log::warn!("could not keep the steer messages: {err:#}");
                }
            })
            .detach();
    }

    /// Ask for the saved transcript of each worker a resumed session listed
    /// again: its work before dove reopened (files read and edited) is
    /// there, not in what arrives live.
    fn replay_restored(&mut self, cx: &mut Context<Self>) {
        let names: Vec<Arc<str>> = self
            .session
            .read(cx)
            .subagents()
            .iter()
            .filter(|agent| agent.ran_ms.is_some() && !self.replayed.contains(agent.name.as_str()))
            .map(|agent| Arc::from(agent.name.as_str()))
            .collect();
        for name in names {
            self.session.update(cx, |session, cx| {
                session.watch_worker(&name, cx);
            });
            self.replayed.insert(name);
        }
    }

    /// Answer question `id` (a worker's `ask_agent`) as the lead.
    pub fn answer(&mut self, id: Arc<str>, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        self.session.update(cx, |session, cx| {
            session.command(Command::Answer { question: id, text, attachments }, cx);
        });
    }
}

/// A steer message as kept on disk.
#[derive(serde::Serialize, serde::Deserialize)]
struct SavedSteer {
    to: String,
    text: String,
    delivered: bool,
}

/// `<agent dir>/steered/<session>.json`.
fn steered_path(agent_dir: &Path, session_id: &str) -> PathBuf {
    agent_dir.join("steered").join(format!("{session_id}.json"))
}

/// The steer messages kept at `path`; none when there are none (or they
/// can't be read).
fn load_steered(path: &Path) -> Vec<Steered> {
    let saved: Vec<SavedSteer> = match std::fs::read_to_string(path) {
        Ok(json) => serde_json::from_str(&json).unwrap_or_else(|err| {
            log::warn!("{}: {err}", path.display());
            Vec::new()
        }),
        Err(_) => Vec::new(),
    };
    saved
        .into_iter()
        // What arrived before dove reopened is not in this session's
        // messages: one not delivered then is matched from the start.
        .map(|saved| Steered { to: saved.to.into(), text: saved.text, since: 0, revives: false, delivered: saved.delivered })
        .collect()
}

fn save_steered(path: &Path, steered: &[Steered]) -> std::io::Result<()> {
    let saved: Vec<SavedSteer> = steered
        .iter()
        .map(|steered| SavedSteer { to: steered.to.to_string(), text: steered.text.clone(), delivered: steered.delivered })
        .collect();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let part = path.with_extension("part");
    std::fs::write(&part, serde_json::to_vec(&saved).map_err(std::io::Error::other)?)?;
    std::fs::rename(&part, path)
}

/// What a refresh reads from disk.
struct DiskState {
    held: Vec<HeldMerge>,
    isolated: HashSet<String>,
    branch: Option<String>,
    hold_review: Option<bool>,
    judge: Option<String>,
}

/// Blocking: git and the file system.
fn read_disk(cwd: PathBuf, session_id: Option<Arc<str>>, want_judge: bool) -> DiskState {
    let branch = dove_git::discover_root(&cwd)
        .and_then(|root| dove_git::read_state(&root).ok())
        .map(|state| state.branch.name)
        .filter(|name| !name.is_empty());
    let agent_dir = dove_agents::native::agent_dir();
    let (held, isolated, hold_review) = match (&agent_dir, &session_id) {
        (Some(agent_dir), Some(session_id)) => {
            let held = isolation::held_merges(agent_dir, session_id);
            let isolated = std::fs::read_dir(agent_dir.join("worktrees").join(&**session_id))
                .map(|entries| {
                    entries
                        .filter_map(Result::ok)
                        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                        .map(|entry| entry.file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            (held, isolated, Some(isolation::default_merge(agent_dir) == MergeMode::Review))
        }
        (Some(agent_dir), None) => (Vec::new(), HashSet::new(), Some(isolation::default_merge(agent_dir) == MergeMode::Review)),
        _ => (Vec::new(), HashSet::new(), None),
    };
    let judge = want_judge
        .then(|| dove_agents::native::roles().ok())
        .flatten()
        .and_then(|roles| roles.into_iter().find(|role| role.role == "reviewer"))
        .and_then(|role| role.model)
        .map(|model| crate::panes::agent::flock::short_model(&model.id));
    DiskState { held, isolated, branch, hold_review, judge }
}

/// `1 file`, `3 files`.
pub(crate) fn files_label(count: usize) -> String {
    if count == 1 { "1 file".into() } else { format!("{count} files") }
}

/// The session the "Orchestration view" command opens in the project at
/// `root`: the task the agents panel shows, else the project's task
/// that was active last (one with no workers too). Another project's runs
/// are never picked.
pub fn run_session(root: &Path, cx: &App) -> Option<Entity<AgentSession>> {
    let in_project = crate::tasks::in_project(root);
    let in_project = |session: &Entity<AgentSession>| in_project(session.read(cx).cwd());
    let shown = crate::panes::agents_panel::shown_session(cx);
    pick_run(AgentStore::read_global(cx).sessions(), shown.as_ref(), in_project, |session| session.read(cx).last_activity()).cloned()
}

/// [`run_session`]'s choice among `sessions`: `shown` when it is the
/// project's, else the project's with the latest `active`.
fn pick_run<'a, S, T: Ord>(
    sessions: &'a [S],
    shown: Option<&'a S>,
    in_project: impl Fn(&S) -> bool,
    active: impl Fn(&S) -> T,
) -> Option<&'a S> {
    shown
        .filter(|shown| in_project(shown))
        .or_else(|| sessions.iter().filter(|session| in_project(session)).max_by_key(|session| active(session)))
}

/// Register the blocks' builders: sessions don't outlive dove, so a block
/// restored from a saved layout removes itself.
pub fn register(cx: &mut App) {
    register_panel(cx, LEAD_PANEL, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| lead::LeadPanel::new(deps, None, window, cx)))
    });
    register_panel(cx, WORKERS_PANEL, |_, _, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| workers::WorkersPanel::new(deps, None, cx)))
    });
    register_panel(cx, NEEDS_PANEL, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| needs::NeedsPanel::new(deps, None, window, cx)))
    });
    register_panel(cx, FLOW_PANEL, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| crate::flow_editor::run_view::FlowRunPanel::new(deps, None, window, cx)))
    });
}

/// A block's saved state: only its kind (it removes itself when restored).
pub(crate) fn dump(name: &'static str) -> PanelState {
    PanelState::new(name)
}

/// Remove `panel` from the dock once the current update is through.
pub(crate) fn remove_later<P: gpui_kit::component::dock::Panel>(deps: &PaneDeps, panel: Entity<P>, window: &mut Window, cx: &mut App) {
    let workspace = deps.workspace.clone();
    window.defer(cx, move |window, cx| {
        let _ = workspace.update(cx, |workspace, cx| workspace.remove_panel(panel, window, cx));
    });
}

/// The colour a worker's phase is drawn in: clay at work, amber when it
/// needs you (a Resume too) or runs tests, muted while waiting, green done,
/// red failed.
pub(crate) fn phase_color(phase: Phase, t: &Tokens) -> Hsla {
    match phase {
        Phase::Working | Phase::Starting => t.accent,
        Phase::NeedsYou | Phase::Tests | Phase::Interrupted => t.warning,
        Phase::Waiting => t.text_muted,
        Phase::Done => t.status_done,
        Phase::Failed => t.danger,
    }
}

/// The avatar of the worker named `name` in `subagents` (Flock's logo, as
/// every Flock worker's), or nothing when there is no such worker.
pub(crate) fn avatar_of(subagents: &[Subagent], name: &str, size: f32, t: &Tokens) -> Option<AnyElement> {
    subagents.iter().any(|agent| agent.name == name).then(|| flock_logo(px(size), t))
}

/// A block header's icon tile (`tile-workflow`): a 22px raised square.
pub(crate) fn header_tile(icon: IconName, t: &Tokens) -> Div {
    div()
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(t.raised_bg)
        .child(Icon::new(icon).size(px(14.)).text_color(t.text_secondary))
}

/// A block header's title: the tile, the name and its muted meta line.
pub(crate) fn header_title(icon: IconName, name: &'static str, meta: Option<SharedString>, t: &Tokens) -> Div {
    h_flex()
        .gap(px(8.))
        .min_w_0()
        .overflow_hidden()
        .child(header_tile(icon, t))
        .child(div().flex_none().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(name))
        .children(meta.map(|meta| {
            div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().text_size(px(12.)).text_color(t.text_muted).child(meta)
        }))
}

/// The queue's and cards' buttons: raised (`b-deny`), or filled clay for
/// the one that settles it (`b-allow-once`, `b-merge`).
pub(crate) fn action_button(id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool, t: &Tokens) -> Stateful<Div> {
    let (bg, fg) = if primary { (t.primary, t.on_primary) } else { (t.raised_bg, t.text) };
    let hover = if primary { t.primary.opacity(0.88) } else { t.hover_bg };
    h_flex()
        .id(id)
        .flex_none()
        .px(px(11.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(bg)
        .text_size(px(12.))
        .font_weight(if primary { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .whitespace_nowrap()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
}

/// Whether `status` is a finished one (done, idle, exited).
/// The switch for Flock's `isolation.merge` setting.
pub(crate) const HOLD_REVIEW: &str = "Hold isolated changes for review";

/// Whether isolated workers' changes wait for review (`isolation.merge:
/// review` in the agents' `config.json`).
pub(crate) fn holding_for_review() -> bool {
    dove_agents::native::agent_dir().is_some_and(|dir| isolation::default_merge(&dir) == MergeMode::Review)
}

/// Save whether isolated workers' changes wait for review, saying so when
/// it can't be saved.
pub(crate) fn save_hold_review(hold: bool, window: &mut Window, cx: &mut App) {
    let Some(agent_dir) = dove_agents::native::agent_dir() else {
        notify(window, cx, NoticeLevel::Error, "No configuration folder for Flock's review setting");
        return;
    };
    let mode = if hold { MergeMode::Review } else { MergeMode::Patch };
    if let Err(error) = isolation::set_default_merge(&agent_dir, mode) {
        notify(window, cx, NoticeLevel::Error, format!("Couldn't save the review setting: {error:#}"));
    }
}

/// The view's tools at the top of each block's ⋯ menu, run or no run:
/// "Hold isolated changes for review".
pub(crate) fn tools(orchestration: Option<&Entity<Orchestration>>) -> Tools {
    let orchestration = orchestration.map(Entity::downgrade);
    Rc::new([Tool {
        icon: IconName::GitMerge,
        label: HOLD_REVIEW,
        checked: Some(holding_for_review),
        run: Box::new(move |window, cx| {
            let hold = !holding_for_review();
            match orchestration.as_ref().and_then(WeakEntity::upgrade) {
                Some(orchestration) => orchestration.update(cx, |orchestration, cx| orchestration.set_hold_review(hold, window, cx)),
                None => save_hold_review(hold, window, cx),
            }
        }),
    }])
}

pub(crate) fn finished(status: &Status) -> bool {
    matches!(status, Status::Done | Status::Idle | Status::Exited)
}

#[cfg(test)]
mod tests {
    use super::pick_run;

    #[test]
    fn the_review_switch_is_a_tool_with_no_run_open() {
        let tools = super::tools(None);
        let hold = tools.iter().find(|tool| tool.label == super::HOLD_REVIEW).expect("the review switch is in the ⋯ menu");
        assert!(hold.checked.is_some(), "it shows whether it is on");
    }

    #[test]
    fn steer_messages_are_kept_with_the_run_and_read_back() {
        use super::{Steered, load_steered, save_steered, steered_path};
        let dir = std::env::temp_dir().join(format!("dove-steered-{}", std::process::id()));
        let path = steered_path(&dir, "session-1");
        assert!(load_steered(&path).is_empty(), "none kept yet");
        let sent = [
            Steered { to: "Reviewer".into(), text: "focus on the parser".into(), since: 4, revives: false, delivered: true },
            Steered { to: "#flock".into(), text: "wrap up".into(), since: 9, revives: true, delivered: false },
        ];
        save_steered(&path, &sent).unwrap();
        let back = load_steered(&path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(back.len(), 2);
        assert_eq!((&*back[0].to, back[0].text.as_str(), back[0].delivered), ("Reviewer", "focus on the parser", true));
        // Not delivered before: matched against the reopened run's messages.
        assert_eq!((&*back[1].to, back[1].since, back[1].revives, back[1].delivered), ("#flock", 0, false, false));
    }

    #[test]
    fn the_run_is_the_shown_task_else_the_projects_last_active_never_anothers() {
        // (project, last active): other projects' runs are more recent.
        let sessions = [("gfx-lib", 9), ("static-site", 8), ("shell", 3), ("shell", 5), ("minecraft", 1)];
        let pick = |project: &str, shown: Option<usize>| {
            pick_run(&sessions, shown.map(|ix| &sessions[ix]), |s| s.0 == project, |s| s.1).map(std::ptr::from_ref)
        };
        // The latest active of the project, not its first listed.
        assert_eq!(pick("shell", None), Some(std::ptr::from_ref(&sessions[3])));
        // The task the agents panel shows wins, older or not.
        assert_eq!(pick("shell", Some(2)), Some(std::ptr::from_ref(&sessions[2])));
        // A shown task of another project is not this project's run.
        assert_eq!(pick("shell", Some(0)), Some(std::ptr::from_ref(&sessions[3])));
        assert_eq!(pick("minecraft", None), Some(std::ptr::from_ref(&sessions[4])));
        assert_eq!(pick("lean-copycat", Some(0)), None);
    }
}
