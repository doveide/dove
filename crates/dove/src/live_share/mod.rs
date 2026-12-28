//! Live Share: teammates working on one repository, each in their own dove,
//! connected peer to peer (`dove-share`). The host's dove makes a link,
//! teammates join with it and the host lets each one in. From then on every
//! dove shares its work in the repository (branch, changed files with both
//! versions), every dove's agents are on every other dove's Flock bus as
//! `@<handle>/<name>` (`dove_agent::team::bridge`), and an agent's edit that
//! would conflict with a teammate's change is stopped until it has
//! coordinated with the teammate's agent (the team guard).
//!
//! This is the app's side: one session at a time ([`LiveShare`], an app
//! global), tied to the shown project's git repository. It turns the
//! session's events into the team (`dove_agent::team::state`) and the
//! bridge, publishes this dove's work as it changes ([`work`]), runs the
//! health check ([`health`]), asks the host to let people in, and draws the
//! status bar's item, the join overlay ([`join`]) and the Team block
//! ([`panel`]). Networking calls, git and the checks run on the background
//! executor.

mod handles;
mod health;
mod join;
mod link;
pub(crate) mod panel;
#[cfg(test)]
mod sync_tests;
mod work;

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use dove_agent::team::{
    bridge::Bridge,
    state::{DeltaOutcome, Overlap, Person, Team, registry},
    wire::{AgentInfo, TeamPayload, WorkResyncRequest, WorkState},
};
use dove_share::{Identity, PeerId, PeerInfo, Role, Session, ShareEvent};
use gpui_kit::component::{dock::DockPlacement, tooltip::Tooltip};
use gpui_kit::*;

use crate::{
    actions::{CopyLiveShareLink, JoinLiveShare, ShowTeam, StartLiveShare, StopLiveShare},
    chrome::confirm::Confirm,
    panes::PaneDeps,
    project::{NoticeLevel, Project, ProjectEvent},
    settings::{self, LiveShareSettings},
    theme::tokens,
    workspace::Workspace,
};

use self::{
    health::{LinkState, PeerLink},
    join::JoinOverlay,
    link::ShareLink,
};

/// Agents' edits come in bursts: collect once they settle.
const LOCAL_DEBOUNCE: Duration = Duration::from_millis(300);
/// People come in bursts too (a reconnect re-announces everyone).
const CHECK_DEBOUNCE: Duration = Duration::from_secs(1);
/// How long teammates' agents have to answer the health check.
const AGENTS_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the team is looked at for changes to redraw and recheck.
const TICK: Duration = Duration::from_secs(1);
/// Calm fallback interval for re-collecting local `WorkState` on periodic
/// `ProjectEvent::Tick` when no git/file/agent change event fired.
const WORK_FALLBACK_POLL: Duration = Duration::from_secs(15);
/// Maximum time app quit waits for `Frame::Bye` to flush over QUIC. Kept
/// below GPUI's 200 ms `SHUTDOWN_TIMEOUT` so slow or offline peers never stall
/// exit or trigger a quit-timeout error.
const QUIT_FLUSH_TIMEOUT: Duration = Duration::from_millis(160);

/// What the host's teammate does with the link, and what happens then.
const TEAMMATE_STEPS: &str = "Send the link to your teammate. They open their own clone of this repository in dove, run Join Live Share \
     and paste the link. Then you let them in.";
/// Why Live Share stops when the watched workspace moves to another folder.
pub(crate) const FOLDER_SWITCHED_REASON: &str = "The session ended because the folder switched.";

/// The open join overlay, scoped to the window that opened it.
struct OpenJoin {
    window: AnyWindowHandle,
    overlay: Entity<JoinOverlay>,
    _subscription: Subscription,
}

/// The Live Share session, if any, and the join overlay.
pub(crate) struct LiveShare {
    /// This dove's key, once read.
    identity: Option<Arc<Identity>>,
    state: State,
    /// Bumped by every session started or ended: what an earlier one still
    /// sends is dropped.
    generation: u64,
    join: Option<OpenJoin>,
}

pub(crate) enum State {
    Off,
    /// Binding (host) or setting out to reach the host (guest).
    Starting {
        role: Role,
        root: PathBuf,
        workspace: WeakEntity<Workspace>,
        window: Option<AnyWindowHandle>,
        project: Option<WeakEntity<Project>>,
        _project: Option<Subscription>,
    },
    On(Box<Live>),
    /// The last session is over, and why.
    Ended(SharedString),
}

/// The repository, workspace, and window a session is started from.
struct ShareTarget {
    root: PathBuf,
    project: WeakEntity<Project>,
    workspace: WeakEntity<Workspace>,
    window: Option<AnyWindowHandle>,
}

/// A session under way.
pub(crate) struct Live {
    session: Session,
    generation: u64,
    /// The shared repository.
    root: PathBuf,
    /// The window that started or joined this session.
    window: Option<AnyWindowHandle>,
    /// Let in: the host from the start, a guest once admitted.
    admitted: bool,
    /// Guest: the host, once admitted.
    host: Option<PeerInfo>,
    /// Everyone else in the session, by id.
    people: BTreeMap<String, PeerInfo>,
    /// Everyone else as the team and the bridge have them (with handles).
    persons: BTreeMap<String, Person>,
    my_handle: String,
    links: HashMap<String, LinkState>,
    team: Option<Arc<Team>>,
    bridge: Option<Arc<Bridge>>,
    /// Host: people asking to join, the one being asked about first.
    requests: VecDeque<PeerInfo>,
    asking: Option<Asking>,
    /// Work that came before its sender was announced.
    early_work: HashMap<String, WorkState>,
    /// Per-peer departure epoch incremented whenever a peer leaves (or is
    /// dropped on reconnect), so in-flight async `Work`/`WorkDelta`/
    /// `WorkResync` payloads enqueued before `PeerLeft` are discarded on
    /// arrival instead of leaking into `early_work` or `delta_peers`.
    peer_epochs: HashMap<String, u64>,
    /// Tracks `work_seq`, cached snapshot JSON, and peer delta capabilities so
    /// local edits broadcast compact deltas when every peer supports them.
    work_publisher: Arc<Mutex<work::WorkPublisher>>,
    collecting: bool,
    collect_again: bool,
    /// When local work was last collected (throttles idle `ProjectEvent::Tick`
    /// fallback scans).
    last_collected: Option<Instant>,
    /// Why this dove's work can't be collected.
    work_error: Option<SharedString>,
    /// Files whose versions would conflict with a teammate's, as of the
    /// team's version `seen_version`.
    conflicts: Vec<Overlap>,
    refreshing: bool,
    /// The team changed while a conflict refresh ran: refresh again when it finishes.
    refresh_again: bool,
    seen_version: u64,
    /// The last check's round trip to each teammate's agents.
    reached: HashMap<String, Option<Duration>>,
    checked_at: Option<Instant>,
    checking: bool,
    /// People changed while a check ran: check again when it's back.
    check_again: bool,
    /// Who joined since the last check, for its toast.
    joined: Vec<String>,
    check_timer: Option<Task<()>>,
    /// The `Project` whose file and git events drive [`Self::collect`].
    project: Option<WeakEntity<Project>>,
    _project: Option<Subscription>,
}

/// The approval card open for a join request.
struct Asking {
    id: PeerId,
    title: String,
    window: AnyWindowHandle,
}

/// A teammate as the Team block and the checks see them.
pub(crate) struct Mate {
    pub person: Person,
    pub version: String,
    pub work: Option<Arc<WorkState>>,
    pub agents: Vec<AgentInfo>,
    pub link: PeerLink,
    pub reached: Option<Option<Duration>>,
    /// Files whose versions would conflict with theirs.
    pub conflicts: usize,
}

impl Mate {
    fn facts(&self) -> health::Facts<'_> {
        health::Facts {
            name: &self.person.name,
            handle: &self.person.handle,
            version: &self.version,
            work: self.work.as_deref(),
            link: self.link,
            agents: self.agents.len(),
            reached: self.reached,
            conflicts: self.conflicts,
        }
    }
}

/// What the session's event loop hands the service.
enum Incoming {
    Event(ShareEvent),
    Payload(PeerId, TeamPayload),
    /// A work-sync payload (`Work`, `WorkDelta`, `WorkResync`) tagged with the
    /// sender's departure epoch when it was queued for background decode.
    WorkPayload {
        from: PeerId,
        epoch: u64,
        payload: TeamPayload,
    },
    /// The events stopped without an `Ended`.
    Closed,
}

/// The connection, as the status bar item's dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Waiting,
    Direct,
    Relayed,
}

struct LiveShareGlobal(Entity<LiveShare>);

impl Global for LiveShareGlobal {}

/// Set up the service, its actions, and the agents' edits feed.
pub fn init(cx: &mut App) {
    let service = cx.new(|_| LiveShare { identity: None, state: State::Off, generation: 0, join: None });
    cx.set_global(LiveShareGlobal(service.clone()));
    // The status bar's item shows what's here.
    cx.observe(&service, |_, cx| cx.refresh_windows()).detach();

    // An agent changed a file in a shared repository: publish soon. The
    // listener runs on agent threads, so it only queues.
    let (sender, changes) = smol::channel::unbounded::<PathBuf>();
    registry().on_local_change(Arc::new(move |root: &Path| {
        let _ = sender.try_send(root.to_path_buf());
    }));
    let weak = service.downgrade();
    cx.spawn(async move |cx| {
        while let Ok(root) = changes.recv().await {
            cx.background_executor().timer(LOCAL_DEBOUNCE).await;
            let mut roots = vec![root];
            while let Ok(root) = changes.try_recv() {
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            if weak.update(cx, |this, cx| this.local_changed(&roots, cx)).is_err() {
                break;
            }
        }
    })
    .detach();

    cx.on_action(|_: &StartLiveShare, cx| start(None, cx));
    cx.on_action(|_: &JoinLiveShare, cx| open_join(cx));
    cx.on_action(|_: &StopLiveShare, cx| stop(cx));
    cx.on_action(|_: &ShowTeam, cx| show_team(cx));
    cx.on_action(|_: &CopyLiveShareLink, cx| copy_link(cx));

    let weak_closed = service.downgrade();
    cx.on_window_closed(move |cx, closed| {
        if let Some(service) = weak_closed.upgrade() {
            service.update(cx, |this, cx| this.on_window_closed(closed, cx));
        }
    })
    .detach();

    let weak_quit = service.downgrade();
    cx.on_app_quit(move |cx| {
        let session = weak_quit.upgrade().and_then(|service| service.update(cx, |this, cx| this.shutdown_for_quit(cx)));
        async move {
            if let Some(session) = session
                && !session.end_and_wait(QUIT_FLUSH_TIMEOUT).await
            {
                log::debug!("live share: timed out flushing Frame::Bye on app quit");
            }
        }
    })
    .detach();
}

pub(crate) fn service(cx: &App) -> Option<Entity<LiveShare>> {
    cx.try_global::<LiveShareGlobal>().map(|global| global.0.clone())
}

/// Whether a session is on, or starting.
pub(crate) fn is_on(cx: &App) -> bool {
    service(cx).is_some_and(|service| matches!(service.read(cx).state, State::Starting { .. } | State::On(_)))
}

/// Whether a session is active (or starting) for `project`.
pub(crate) fn is_active_for(project: &Entity<Project>, cx: &App) -> bool {
    service(cx).is_some_and(|service| service.read(cx).is_active_for(project, cx))
}

/// Re-attach an active (or starting) session's project watcher to `project`
/// when it matches the shared repository and has no live matching subscription
/// (for example after rehydration or reopening).
pub(crate) fn attach_project(project: &Entity<Project>, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    service.update(cx, |this, cx| this.attach_project(project, cx));
}

/// Whether `a` and `b` refer to the same folder, resolving symlinks and
/// case-insensitive volumes when their spellings differ.
fn same_dir(a: &Path, b: &Path) -> bool {
    dove_os::paths::same_path(a, b)
        || dove_os::paths::same_path(&crate::workspace::dunce_canonical(a), &crate::workspace::dunce_canonical(b))
}

/// Whether `project` belongs to the local git repository rooted at `repo_root`.
fn project_matches_repo(project: &Project, repo_root: &Path) -> bool {
    if project.is_none() || crate::remote::is_remote(project.root()) {
        return false;
    }
    match project.git_root() {
        Some(git_root) => same_dir(git_root, repo_root),
        None => same_dir(project.root(), repo_root),
    }
}

fn subscribe_project(project: &Entity<Project>, cx: &mut Context<LiveShare>) -> Subscription {
    cx.subscribe(project, |this: &mut LiveShare, project, event: &ProjectEvent, cx| this.project_event(&project, event, cx))
}

/// Where this dove's Live Share key is kept.
fn identity_path() -> PathBuf {
    settings::config_dir().join("live-share").join("identity.key")
}

/// The name teammates see: the setting, else git's `user.name`, else the
/// system's user name.
fn my_name(settings: &LiveShareSettings, root: &Path) -> String {
    settings
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| dove_git::workstate::user_name(root))
        .or_else(|| ["USERNAME", "USER"].iter().find_map(|key| std::env::var(key).ok().filter(|name| !name.trim().is_empty())))
        .unwrap_or_else(|| "dove".to_owned())
}

/// Picks the project window to target: `preferred` (when still open), else the
/// `active` window, else the `front` project window (last worked in), else the
/// first open project window.
fn pick_project_window<W: Copy + PartialEq>(preferred: Option<W>, active: Option<W>, front: Option<W>, projects: &[W]) -> Option<W> {
    preferred
        .filter(|window| projects.contains(window))
        .or_else(|| active.filter(|window| projects.contains(window)))
        .or_else(|| front.filter(|window| projects.contains(window)))
        .or_else(|| projects.first().copied())
}

/// The project window to ask or tell something in: `preferred` (when still
/// open), else the active one, else the front project window (last worked in),
/// else the first.
fn project_window_for(preferred: Option<AnyWindowHandle>, cx: &App) -> Option<AnyWindowHandle> {
    let projects = crate::projects::project_windows(cx);
    pick_project_window(preferred, cx.active_window(), crate::projects::front_window(cx), &projects)
}

/// The project window to ask or tell something in: the active one, else the
/// front project window (last worked in), else the first.
fn project_window(cx: &App) -> Option<AnyWindowHandle> {
    project_window_for(None, cx)
}

/// A toast in a project window, also listed under the bell.
fn notify_in(preferred: Option<AnyWindowHandle>, level: NoticeLevel, text: impl Into<String>, cx: &mut App) {
    let text = text.into();
    let Some(window) = project_window_for(preferred, cx) else {
        log::info!("live share: {text}");
        return;
    };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| crate::workspace::notify(window, cx, level, text));
    });
}

/// A toast in a project window, also listed under the bell.
fn notify(level: NoticeLevel, text: impl Into<String>, cx: &mut App) {
    notify_in(None, level, text, cx);
}

/// The shown project's git repository, or why it can't be shared (told).
fn shared_repo(preferred: Option<AnyWindowHandle>, cx: &mut App) -> Option<ShareTarget> {
    let deps = cx.try_global::<PaneDeps>()?.clone();
    let window = crate::projects::window_of(deps.workspace.entity_id(), cx).or(preferred);
    let project = deps.project.read(cx);
    let refusal = if project.is_none() {
        Err("Open a repository first: Live Share shares the project's git repository.".to_owned())
    } else if crate::remote::is_remote(project.root()) {
        Err("Live Share needs the repository on this PC, not on a remote host.".to_owned())
    } else {
        project.git_root().map(Path::to_path_buf).ok_or_else(|| {
            let name =
                project.root().file_name().map_or_else(|| project.root().display().to_string(), |name| name.to_string_lossy().into_owned());
            format!("Live Share works on a git repository, and {name} isn't in one.")
        })
    };
    match refusal {
        Ok(root) => Some(ShareTarget { root, project: deps.project.downgrade(), workspace: deps.workspace, window }),
        Err(text) => {
            notify_in(window, NoticeLevel::Error, text, cx);
            None
        }
    }
}

/// Start a session this dove hosts, or (`link`) join a teammate's.
pub(crate) fn start(link: Option<String>, cx: &mut App) {
    start_in(link, None, cx);
}

fn start_in(link: Option<String>, preferred: Option<AnyWindowHandle>, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    if matches!(service.read(cx).state, State::Starting { .. } | State::On(_)) {
        notify_in(preferred, NoticeLevel::Info, "A Live Share session is already on: stop it first.", cx);
        show_team(cx);
        return;
    }
    let Some(target) = shared_repo(preferred, cx) else { return };
    service.update(cx, |this, cx| this.begin(target, link, cx));
}

/// End the session (host) or leave it (guest).
pub(crate) fn stop(cx: &mut App) {
    if let Some(service) = service(cx) {
        service.update(cx, |this, cx| this.stop(cx));
    }
}

/// Copy the hosted session's link.
pub(crate) fn copy_link(cx: &mut App) {
    let link = service(cx).and_then(|service| match &service.read(cx).state {
        State::On(live) => live.session.link(),
        _ => None,
    });
    match link {
        Some(link) => {
            cx.write_to_clipboard(ClipboardItem::new_string(link));
            notify(NoticeLevel::Success, "Live Share link copied.", cx);
        }
        None => notify(NoticeLevel::Info, "There's no link to copy: you aren't hosting a Live Share session.", cx),
    }
}

/// Show the Team block inside `workspace` using the exact window that owns it.
fn show_team_in_workspace(workspace: WeakEntity<Workspace>, cx: &mut App) -> bool {
    let Some(window) = crate::projects::window_of(workspace.entity_id(), cx) else {
        return false;
    };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.show_pane(DockPlacement::Right, panel::TeamPanel::new, window, cx);
            });
        });
    });
    true
}

/// The Team block, on the right (added the first time).
pub(crate) fn show_team(cx: &mut App) {
    if !crate::panes::project_open(cx) {
        return;
    }
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    show_team_in_workspace(workspace, cx);
}

/// Open the join overlay in the active project window.
pub(crate) fn open_join(cx: &mut App) {
    let Some(window) = project_window(cx) else { return };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| toggle_join(window, cx));
    });
}

/// Open the join overlay in `window`, or close it when already open there.
pub(crate) fn toggle_join(window: &mut Window, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    let here = window.window_handle();
    if let Some(open) = service.read(cx).join.as_ref() {
        let same_window = open.window == here;
        close_join(cx);
        if same_window {
            return;
        }
    }
    if matches!(service.read(cx).state, State::Starting { .. } | State::On(_)) {
        notify_in(Some(here), NoticeLevel::Info, "A Live Share session is already on: stop it first.", cx);
        if let Some(workspace) = crate::projects::window_workspace(window, cx) {
            if !show_team_in_workspace(workspace.downgrade(), cx) {
                show_team(cx);
            }
        } else {
            show_team(cx);
        }
        return;
    }
    let overlay = cx.new(|cx| JoinOverlay::new(window, cx));
    let subscription = cx.subscribe(&overlay, move |_, event: &join::Done, cx| {
        let link = event.0.clone();
        close_join(cx);
        if let Some(link) = link {
            start_in(Some(link), Some(here), cx);
        }
    });
    service.update(cx, |this, cx| {
        this.join = Some(OpenJoin { window: here, overlay: overlay.clone(), _subscription: subscription });
        cx.notify();
    });
    overlay.update(cx, |overlay, cx| overlay.focus(window, cx));
    window.refresh();
}

fn close_join(cx: &mut App) {
    let Some(service) = service(cx) else { return };
    if service.read(cx).join.is_none() {
        return;
    }
    service.update(cx, |this, cx| {
        this.join = None;
        cx.notify();
    });
    cx.refresh_windows();
}

/// Close the join overlay if it is open over `window`.
pub(crate) fn close_overlay(window: &Window, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    let here = window.window_handle();
    if !service.read(cx).join.as_ref().is_some_and(|join| join.window == here) {
        return;
    }
    close_join(cx);
}

/// The open join overlay, drawn over the window that opened it.
pub(crate) fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let service = service(cx)?;
    let join = service.read(cx).join.as_ref().filter(|join| join.window == window.window_handle())?;
    Some(join.overlay.clone().into_any_element())
}

/// The status bar's item while a session is on: the connection's dot and
/// "Live Share · N" (people, this dove too). It opens the Team block.
pub(crate) fn status_item(cx: &App) -> Option<AnyElement> {
    let service = service(cx)?;
    let (count, tone) = match &service.read(cx).state {
        State::Starting { .. } => (1, Tone::Waiting),
        State::On(live) => (live.persons.len() + 1, live.tone()),
        State::Off | State::Ended(_) => return None,
    };
    let t = tokens(cx);
    let (dot, tip) = match tone {
        Tone::Waiting => (t.text_faint, "Live Share: waiting for teammates"),
        Tone::Direct => (t.green, "Live Share: connected directly"),
        Tone::Relayed => (t.yellow, "Live Share: connected through a relay"),
    };
    Some(
        crate::kit::status_item("status-live-share", &t)
            .tooltip(move |window, cx| Tooltip::new(tip).action(&ShowTeam, None).build(window, cx))
            .child(crate::kit::dot(dot))
            .child(format!("Live Share · {count}"))
            .on_click(|_, window, cx| {
                if let Some(workspace) = crate::projects::window_workspace(window, cx) {
                    if !show_team_in_workspace(workspace.downgrade(), cx) {
                        show_team(cx);
                    }
                } else {
                    show_team(cx);
                }
            })
            .into_any_element(),
    )
}

impl LiveShare {
    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    fn is_active_for(&self, project: &Entity<Project>, cx: &App) -> bool {
        match &self.state {
            State::Starting { root, project: watched, .. } => {
                watched.as_ref().is_some_and(|watched| watched.entity_id() == project.entity_id())
                    || project_matches_repo(project.read(cx), root)
            }
            State::On(live) => {
                live.project.as_ref().is_some_and(|watched| watched.entity_id() == project.entity_id())
                    || project_matches_repo(project.read(cx), &live.root)
            }
            State::Off | State::Ended(_) => false,
        }
    }

    fn attach_project(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        match &mut self.state {
            State::Starting { root, project: watched, _project, .. } => {
                if !project_matches_repo(project.read(cx), root) {
                    return;
                }
                let alive = _project.is_some()
                    && watched.as_ref().and_then(WeakEntity::upgrade).is_some_and(|current| project_matches_repo(current.read(cx), root));
                if !alive {
                    *watched = Some(project.downgrade());
                    *_project = Some(subscribe_project(project, cx));
                }
            }
            State::On(live) => {
                if !project_matches_repo(project.read(cx), &live.root) {
                    return;
                }
                let alive = live._project.is_some()
                    && live
                        .project
                        .as_ref()
                        .and_then(WeakEntity::upgrade)
                        .is_some_and(|current| project_matches_repo(current.read(cx), &live.root));
                if !alive {
                    live.watch_project(project, cx);
                    live.collect(cx);
                }
            }
            State::Off | State::Ended(_) => {}
        }
    }

    /// Bind as host, or (`link`) set out to join, on the background
    /// executor.
    fn begin(&mut self, target: ShareTarget, link: Option<String>, cx: &mut Context<Self>) {
        self.join = None;
        self.generation += 1;
        let generation = self.generation;
        let role = if link.is_some() { Role::Guest } else { Role::Host };
        let root = target.root;
        let project = target.project;
        let subscription = project.upgrade().map(|project| subscribe_project(&project, cx));
        self.state = State::Starting {
            role,
            root: root.clone(),
            workspace: target.workspace,
            window: target.window,
            project: Some(project),
            _project: subscription,
        };
        cx.notify();
        let identity = self.identity.clone();
        let settings = crate::pages::settings::general::live_share();
        let task = cx.background_spawn(async move {
            let identity = match identity {
                Some(identity) => identity,
                None => Arc::new(Identity::load_or_create(&identity_path())?),
            };
            let me = PeerInfo { id: identity.id(), name: my_name(&settings, &root), version: crate::crash::VERSION.to_owned() };
            let network = settings.network.into();
            let session = match &link {
                Some(link) => Session::join(&identity, link, me, network)?,
                None => Session::host(&identity, me, network)?,
            };
            anyhow::Ok((identity, session))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| this.began(generation, result, cx));
        })
        .detach();
    }

    fn began(&mut self, generation: u64, result: anyhow::Result<(Arc<Identity>, Session)>, cx: &mut Context<Self>) {
        let current = generation == self.generation && matches!(self.state, State::Starting { .. });
        let (identity, session) = match result {
            Ok(started) => started,
            Err(err) => {
                if current {
                    let (role, window) = match self.state {
                        State::Starting { role, window, .. } => (role, window),
                        _ => (Role::Host, None),
                    };
                    let what = if role == Role::Host { "start" } else { "join" };
                    let reason = format!("Couldn't {what} Live Share: {err:#}");
                    self.state = State::Ended(reason.clone().into());
                    notify_in(window, NoticeLevel::Error, reason, cx);
                    cx.notify();
                }
                return;
            }
        };
        self.identity = Some(identity);
        if !current {
            // Stopped while starting.
            session.end();
            return;
        }
        let watched = {
            let State::Starting { root, project, .. } = &self.state else { return };
            match project.as_ref().and_then(WeakEntity::upgrade) {
                Some(current) if project_matches_repo(current.read(cx), root) => Some(current),
                Some(switched) => match crate::projects::find_hydrated_project(
                    Some(switched.entity_id()),
                    |candidate| project_matches_repo(candidate, root),
                    cx,
                ) {
                    Some(other) => Some(other),
                    None => {
                        session.end();
                        self.finish(FOLDER_SWITCHED_REASON, NoticeLevel::Info, cx);
                        return;
                    }
                },
                None => crate::projects::find_hydrated_project(None, |candidate| project_matches_repo(candidate, root), cx),
            }
        };
        let State::Starting { root, workspace, window, .. } = std::mem::replace(&mut self.state, State::Off) else { return };
        let host = session.role() == Role::Host;
        let mut live = Live::new(session, generation, root, window, watched, cx);
        listen(&live.session, generation, cx);
        if host {
            live.open_team();
            live.collect(cx);
            if let Some(link) = live.session.link() {
                cx.write_to_clipboard(ClipboardItem::new_string(link));
            }
            notify_in(live.window, NoticeLevel::Success, format!("Live Share started, link copied. {TEAMMATE_STEPS}"), cx);
        }
        self.state = State::On(Box::new(live));
        if !show_team_in_workspace(workspace, cx) {
            show_team(cx);
        }
        cx.notify();
    }

    fn on_window_closed(&mut self, closed: WindowId, cx: &mut Context<Self>) {
        if self.join.as_ref().is_some_and(|join| join.window.window_id() == closed) {
            self.join = None;
            cx.notify();
        }
        match &mut self.state {
            State::Starting { window, .. } if window.is_some_and(|w| w.window_id() == closed) => *window = None,
            State::On(live) if live.window.is_some_and(|w| w.window_id() == closed) => live.window = None,
            _ => {}
        }
    }

    /// Ends any active session cleanly during app quit and returns it so the
    /// quit hook can wait briefly for `Frame::Bye` to flush before exit.
    fn shutdown_for_quit(&mut self, cx: &mut Context<Self>) -> Option<Session> {
        self.join = None;
        match std::mem::replace(&mut self.state, State::Off) {
            State::On(mut live) => {
                self.generation += 1;
                let session = live.session.clone();
                session.end();
                live.close(cx);
                Some(session)
            }
            State::Starting { .. } => {
                self.generation += 1;
                None
            }
            State::Off | State::Ended(_) => None,
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        match &self.state {
            State::On(live) => {
                live.session.end();
                let reason = match (live.session.role(), live.admitted) {
                    (Role::Host, _) => "You ended the session.",
                    (Role::Guest, true) => "You left the session.",
                    (Role::Guest, false) => "You stopped waiting to be let in.",
                };
                self.finish(reason, NoticeLevel::Info, cx);
            }
            State::Starting { .. } => {
                self.generation += 1;
                self.state = State::Off;
                cx.notify();
            }
            State::Off | State::Ended(_) => notify(NoticeLevel::Info, "No Live Share session is on.", cx),
        }
    }

    /// The session is over: take the teammates off and say why.
    fn finish(&mut self, reason: impl Into<String>, level: NoticeLevel, cx: &mut Context<Self>) {
        let reason = reason.into();
        self.generation += 1;
        let window = match std::mem::replace(&mut self.state, State::Ended(reason.clone().into())) {
            State::On(mut live) => {
                let window = live.window;
                live.close(cx);
                window
            }
            State::Starting { window, .. } => window,
            State::Off | State::Ended(_) => None,
        };
        notify_in(window, level, format!("Live Share: {reason}"), cx);
        cx.notify();
    }

    fn peer_epoch(&self, generation: u64, peer: &str) -> Option<u64> {
        if generation != self.generation {
            return None;
        }
        let State::On(live) = &self.state else { return None };
        Some(live.peer_epoch(peer))
    }

    fn on_event(&mut self, generation: u64, incoming: Incoming, cx: &mut Context<Self>) {
        if generation != self.generation {
            return;
        }
        let State::On(live) = &mut self.state else { return };
        match incoming {
            Incoming::Event(ShareEvent::Denied(reason)) => self.finish(reason, NoticeLevel::Error, cx),
            Incoming::Event(ShareEvent::Ended(reason)) => self.finish(reason, NoticeLevel::Info, cx),
            Incoming::Closed => self.finish("The session ended.", NoticeLevel::Info, cx),
            Incoming::Event(event) => live.on_event(event, cx),
            Incoming::Payload(from, payload) => live.on_payload(from.as_str(), payload, cx),
            Incoming::WorkPayload { from, epoch, payload } => {
                if epoch != live.peer_epoch(from.as_str()) {
                    return;
                }
                live.on_payload(from.as_str(), payload, cx);
            }
        }
        cx.notify();
    }

    /// Once a second: redraw and recount conflicts when the team changed;
    /// ask about a join request that found no window. Whether the session
    /// is still the one the tick belongs to.
    fn tick(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.generation {
            return false;
        }
        let State::On(live) = &mut self.state else { return false };
        if let Some(team) = &live.team {
            let version = team.version();
            if version != live.seen_version {
                live.seen_version = version;
                live.refresh_conflicts(cx);
                cx.notify();
            }
        }
        live.ask_next(cx);
        true
    }

    fn project_event(&mut self, project: &Entity<Project>, event: &ProjectEvent, cx: &mut Context<Self>) {
        if matches!(event, ProjectEvent::RootChanged) {
            self.project_root_changed(project, cx);
            return;
        }
        let State::On(live) = &mut self.state else { return };
        if !project_matches_repo(project.read(cx), &live.root) {
            return;
        }
        match event {
            ProjectEvent::GitChanged | ProjectEvent::FilesChanged => live.collect(cx),
            ProjectEvent::Tick if live.last_collected.is_none_or(|at| at.elapsed() >= WORK_FALLBACK_POLL) => live.collect(cx),
            _ => {}
        }
    }

    fn project_root_changed(&mut self, project: &Entity<Project>, cx: &mut Context<Self>) {
        let switched_id = project.entity_id();
        match &mut self.state {
            State::Starting { root, project: watched, _project, .. } => {
                if watched.as_ref().is_some_and(|watched| watched.entity_id() != switched_id) {
                    return;
                }
                if project_matches_repo(project.read(cx), root) {
                    return;
                }
                if let Some(other) =
                    crate::projects::find_hydrated_project(Some(switched_id), |candidate| project_matches_repo(candidate, root), cx)
                {
                    *watched = Some(other.downgrade());
                    *_project = Some(subscribe_project(&other, cx));
                    return;
                }
                self.finish(FOLDER_SWITCHED_REASON, NoticeLevel::Info, cx);
            }
            State::On(live) => {
                if live.project.as_ref().is_some_and(|watched| watched.entity_id() != switched_id) {
                    return;
                }
                if project_matches_repo(project.read(cx), &live.root) {
                    return;
                }
                let root = live.root.clone();
                if let Some(other) =
                    crate::projects::find_hydrated_project(Some(switched_id), |candidate| project_matches_repo(candidate, &root), cx)
                {
                    live.watch_project(&other, cx);
                    live.collect(cx);
                    return;
                }
                live.session.end();
                self.finish(FOLDER_SWITCHED_REASON, NoticeLevel::Info, cx);
            }
            State::Off | State::Ended(_) => {}
        }
    }

    /// Agents changed files under `roots`: publish when one is shared here.
    fn local_changed(&mut self, roots: &[PathBuf], cx: &mut Context<Self>) {
        if let State::On(live) = &mut self.state
            && live.team.as_ref().is_some_and(|team| roots.iter().any(|root| root == team.root()))
        {
            live.collect(cx);
        }
    }

    fn collected(&mut self, generation: u64, result: anyhow::Result<()>, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        if live.generation != generation {
            return;
        }
        live.collecting = false;
        live.last_collected = Some(Instant::now());
        let error = result.err().map(|err| SharedString::from(format!("{err:#}")));
        if error.is_some() && error != live.work_error {
            log::warn!("live share: can't collect the work in {}: {}", live.root.display(), error.as_deref().unwrap_or_default());
        }
        if error != live.work_error {
            live.work_error = error;
            cx.notify();
        }
        if live.collect_again {
            live.collect(cx);
        }
    }

    fn refreshed(&mut self, generation: u64, conflicts: Vec<Overlap>, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        if live.generation != generation {
            return;
        }
        live.refreshing = false;
        live.conflicts = conflicts;
        if std::mem::take(&mut live.refresh_again) {
            live.refresh_conflicts(cx);
        }
        cx.notify();
    }

    fn answered(&mut self, generation: u64, id: &PeerId, allow: bool, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        if live.generation != generation {
            return;
        }
        if live.asking.as_ref().is_some_and(|asking| asking.id == *id) {
            live.asking = None;
        }
        live.respond(id, allow);
        live.ask_next(cx);
        cx.notify();
    }

    /// The Team block's Allow and Deny: answer `id`'s request (and take
    /// the card back if it's the one asking).
    pub(crate) fn respond(&mut self, id: &PeerId, allow: bool, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        live.respond(id, allow);
        live.withdraw(id, cx);
        cx.notify();
    }

    /// Run the health check now (the Team block's Check again).
    pub(crate) fn check_now(&mut self, cx: &mut Context<Self>) {
        if let State::On(live) = &mut self.state {
            live.check_timer = None;
            live.check(cx);
            cx.notify();
        }
    }

    fn checked(&mut self, generation: u64, reached: Vec<(Person, Option<Duration>)>, conflicts: Vec<Overlap>, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        if live.generation != generation {
            return;
        }
        live.checked(reached, conflicts, cx);
        cx.notify();
    }
}

/// Feed `session`'s events to the service, decoding payloads on the
/// background executor, and tick once a second, until the session ends.
/// Work-sync payloads (`work`, `work_delta`, `work_resync`) decode on an
/// independent ordered channel so small `mail`, `agents`, `intent_*`, and
/// `ping`/`pong` messages never head-of-line block behind a multi-megabyte
/// `WorkState` JSON parse, while `work_delta` can never overtake its base
/// `work` snapshot. Each work-sync item is stamped with the sender's current
/// departure epoch so `PeerLeft` cleanly invalidates any in-flight decode.
fn listen(session: &Session, generation: u64, cx: &mut Context<LiveShare>) {
    listen_events(session.events(), generation, cx);
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(TICK).await;
            if !this.update(cx, |this, cx| this.tick(generation, cx)).unwrap_or(false) {
                break;
            }
        }
    })
    .detach();
}

fn listen_events(events: smol::channel::Receiver<ShareEvent>, generation: u64, cx: &mut Context<LiveShare>) {
    let (work_tx, work_rx) = smol::channel::unbounded::<(PeerId, u64, serde_json::Value)>();
    cx.spawn(async move |this, cx| {
        while let Ok((from, epoch, payload)) = work_rx.recv().await {
            let Ok(Some(current_epoch)) = this.read_with(cx, |this, _| this.peer_epoch(generation, from.as_str())) else {
                return;
            };
            if current_epoch != epoch {
                continue;
            }
            match cx.background_spawn(async move { serde_json::from_value::<TeamPayload>(payload) }).await {
                Ok(payload) => {
                    if this.update(cx, |this, cx| this.on_event(generation, Incoming::WorkPayload { from, epoch, payload }, cx)).is_err() {
                        return;
                    }
                }
                Err(err) => {
                    log::warn!("live share: a work payload from {from} isn't one this dove reads: {err}");
                }
            }
        }
    })
    .detach();
    cx.spawn(async move |this, cx| {
        while let Ok(event) = events.recv().await {
            let incoming = match event {
                ShareEvent::Payload { from, payload } => {
                    if matches!(payload.get("t").and_then(serde_json::Value::as_str), Some("work" | "work_delta" | "work_resync")) {
                        let Ok(Some(epoch)) = this.read_with(cx, |this, _| this.peer_epoch(generation, from.as_str())) else {
                            return;
                        };
                        let _ = work_tx.try_send((from, epoch, payload));
                        continue;
                    }
                    match cx.background_spawn(async move { serde_json::from_value::<TeamPayload>(payload) }).await {
                        Ok(payload) => Incoming::Payload(from, payload),
                        Err(err) => {
                            log::warn!("live share: a payload from {from} isn't one this dove reads: {err}");
                            continue;
                        }
                    }
                }
                event => Incoming::Event(event),
            };
            if this.update(cx, |this, cx| this.on_event(generation, incoming, cx)).is_err() {
                return;
            }
        }
        drop(work_tx);
        let _ = this.update(cx, |this, cx| this.on_event(generation, Incoming::Closed, cx));
    })
    .detach();
}

impl Live {
    fn new(
        session: Session,
        generation: u64,
        root: PathBuf,
        window: Option<AnyWindowHandle>,
        project: Option<Entity<Project>>,
        cx: &mut Context<LiveShare>,
    ) -> Self {
        let admitted = session.role() == Role::Host;
        let my_handle = handles::assign(&[(session.me().id.as_str(), session.me().name.as_str())]).remove(0);
        let mut live = Live {
            session,
            generation,
            root,
            window,
            admitted,
            host: None,
            people: BTreeMap::new(),
            persons: BTreeMap::new(),
            my_handle,
            links: HashMap::new(),
            team: None,
            bridge: None,
            requests: VecDeque::new(),
            asking: None,
            early_work: HashMap::new(),
            peer_epochs: HashMap::new(),
            work_publisher: Arc::new(Mutex::new(work::WorkPublisher::seeded())),
            collecting: false,
            collect_again: false,
            last_collected: None,
            work_error: None,
            conflicts: Vec::new(),
            refreshing: false,
            refresh_again: false,
            seen_version: 0,
            reached: HashMap::new(),
            checked_at: None,
            checking: false,
            check_again: false,
            joined: Vec::new(),
            check_timer: None,
            project: None,
            _project: None,
        };
        if let Some(project) = project {
            live.watch_project(&project, cx);
        }
        live
    }

    /// Bind this session's local file and git watcher to `project`.
    fn watch_project(&mut self, project: &Entity<Project>, cx: &mut Context<LiveShare>) {
        self.project = Some(project.downgrade());
        self._project = Some(subscribe_project(project, cx));
    }

    /// Share the repository: its team, and teammates' agents on the bus.
    fn open_team(&mut self) {
        let team = registry().open(&self.root);
        team.set_me(self.session.me().id.as_str());
        self.bridge = Some(Arc::new(Bridge::start(team.clone(), Arc::new(ShareLink(self.session.clone())))));
        self.team = Some(team);
    }

    /// Stop sharing: teammates' agents leave the bus (on the background
    /// executor: the bridge waits for its publisher) and the guard stops
    /// checking.
    fn close(&mut self, cx: &mut App) {
        if let Some(asking) = self.asking.take() {
            let Asking { title, window, .. } = asking;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| Confirm::withdraw(&title, window, cx));
            });
        }
        if let Some(bridge) = self.bridge.take() {
            cx.background_spawn(async move { drop(bridge) }).detach();
        }
        if self.team.take().is_some() {
            registry().close(&self.root);
        }
    }

    pub(crate) fn role(&self) -> Role {
        self.session.role()
    }

    pub(crate) fn link(&self) -> Option<String> {
        self.session.link()
    }

    fn tone(&self) -> Tone {
        connection_tone(
            self.role(),
            self.admitted,
            self.host.as_ref().map(|host| host.id.as_str()),
            self.persons.keys().map(String::as_str),
            &self.links,
        )
    }

    /// Everyone else in the session, by name.
    pub(crate) fn mates(&self) -> Vec<Mate> {
        let host_id = self.host.as_ref().map(|host| host.id.as_str());
        let mut teammates: HashMap<String, _> = self
            .team
            .as_ref()
            .map(|team| team.teammates().into_iter().map(|teammate| (teammate.person.id.clone(), teammate)).collect())
            .unwrap_or_default();
        let mut mates: Vec<Mate> = self
            .persons
            .values()
            .map(|person| {
                let teammate = teammates.remove(&person.id);
                Mate {
                    person: person.clone(),
                    version: self.people.get(&person.id).map(|info| info.version.clone()).unwrap_or_default(),
                    work: teammate.as_ref().and_then(|teammate| teammate.work.clone()),
                    agents: teammate.map(|teammate| teammate.agents).unwrap_or_default(),
                    link: peer_link(self.role(), host_id, &person.id, &self.links),
                    reached: self.reached.get(&person.id).copied(),
                    conflicts: self.conflicts.iter().filter(|overlap| overlap.person.id == person.id).count(),
                }
            })
            .collect();
        mates.sort_by_key(|mate| mate.person.name.to_lowercase());
        mates
    }

    fn on_event(&mut self, event: ShareEvent, cx: &mut Context<LiveShare>) {
        let me = self.session.me().id.clone();
        match event {
            ShareEvent::JoinRequest(info) => {
                if !self.requests.iter().any(|request| request.id == info.id) {
                    self.requests.push_back(info);
                }
                self.ask_next(cx);
            }
            ShareEvent::Admitted { host, peers } => {
                self.admitted = true;
                if self.team.is_none() {
                    self.open_team();
                }
                // Everyone in the session now (again after a reconnect).
                let now: BTreeMap<String, PeerInfo> = std::iter::once(host.clone())
                    .chain(peers)
                    .filter(|info| info.id != me)
                    .map(|info| (info.id.to_string(), info))
                    .collect();
                let gone: Vec<String> = self.people.keys().filter(|id| !now.contains_key(*id)).cloned().collect();
                for id in gone {
                    self.forget(&id);
                }
                for info in now.values() {
                    if !self.people.contains_key(info.id.as_str()) {
                        self.joined.push(info.name.clone());
                    }
                }
                self.people = now;
                self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).sync_peers(self.people.keys().map(String::as_str));
                self.host = Some(host);
                self.sync_people(|_| true);
                self.resend_work(None, cx);
                self.collect(cx);
                self.schedule_check(cx);
            }
            ShareEvent::PeerJoined(info) => {
                if info.id == me {
                    return;
                }
                let id = info.id.clone();
                if self.people.insert(id.to_string(), info.clone()).is_none() {
                    self.joined.push(info.name);
                }
                self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).peer_joined(id.as_str());
                self.sync_people(|person| person == id.as_str());
                self.resend_work(Some(id), cx);
                self.collect(cx);
                self.schedule_check(cx);
            }
            ShareEvent::PeerLeft { peer, reason } => {
                if let Some(ix) = self.requests.iter().position(|request| request.id == peer) {
                    self.requests.remove(ix);
                    self.withdraw(&peer, cx);
                }
                if let Some(info) = self.forget(peer.as_str()) {
                    self.sync_people(|_| false);
                    let reason = reason.trim();
                    let text = if reason.is_empty() {
                        format!("Live Share: {} left.", info.name)
                    } else {
                        format!("Live Share: {} · {reason}", info.name)
                    };
                    notify_in(self.window, NoticeLevel::Info, text, cx);
                }
            }
            ShareEvent::Link { peer, rtt_ms, direct } => {
                self.links.insert(peer.to_string(), LinkState { rtt_ms, direct });
            }
            ShareEvent::Payload { .. } | ShareEvent::Denied(_) | ShareEvent::Ended(_) => {}
        }
    }

    fn peer_epoch(&self, id: &str) -> u64 {
        self.peer_epochs.get(id).copied().unwrap_or(0)
    }

    fn bump_peer_epoch(&mut self, id: &str) {
        let entry = self.peer_epochs.entry(id.to_owned()).or_insert(0);
        *entry = entry.wrapping_add(1);
    }

    /// `id` is no longer in the session: off the team and the bus.
    fn forget(&mut self, id: &str) -> Option<PeerInfo> {
        self.bump_peer_epoch(id);
        self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).peer_left(id);
        self.early_work.remove(id);
        self.links.remove(id);
        self.reached.remove(id);
        let info = self.people.remove(id)?;
        self.persons.remove(id);
        match (&self.bridge, &self.team) {
            (Some(bridge), _) => bridge.person_left(id),
            (None, Some(team)) => team.remove_person(id),
            (None, None) => {}
        }
        Some(info)
    }

    /// Work out everyone's handle again and tell the team and the bridge
    /// about whoever's changed, or `force` asks for (someone reconnected:
    /// they get this dove's agents again).
    fn sync_people(&mut self, force: impl Fn(&str) -> bool) {
        let me = self.session.me();
        let mut list = Vec::with_capacity(self.people.len() + 1);
        list.push((me.id.as_str(), me.name.as_str()));
        list.extend(self.people.values().map(|info| (info.id.as_str(), info.name.as_str())));
        let mut handles = handles::assign(&list).into_iter();
        self.my_handle = handles.next().unwrap_or_default();
        let changed: Vec<Person> = self
            .people
            .values()
            .zip(handles)
            .map(|(info, handle)| Person { id: info.id.to_string(), name: info.name.clone(), handle })
            .filter(|person| force(&person.id) || self.persons.get(&person.id) != Some(person))
            .collect();
        for person in changed {
            match (&self.bridge, &self.team) {
                (Some(bridge), _) => bridge.person_joined(&person),
                (None, Some(team)) => team.upsert_person(person.clone()),
                (None, None) => {}
            }
            if let (Some(team), Some(work)) = (&self.team, self.early_work.remove(&person.id)) {
                if work.supports_delta {
                    self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(&person.id);
                }
                team.set_work(&person.id, work);
            }
            self.persons.insert(person.id.clone(), person);
        }
    }

    fn on_payload(&mut self, from: &str, payload: TeamPayload, cx: &mut Context<LiveShare>) {
        match payload {
            TeamPayload::Work(work) => match &self.team {
                Some(team) if self.persons.contains_key(from) => {
                    if work.supports_delta {
                        self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                    }
                    team.set_work(from, work);
                }
                // Work goes on a stream of its own and can overtake the
                // news of who sent it.
                _ => store_early_work(&mut self.early_work, from, work),
            },
            TeamPayload::WorkDelta(delta) => match &self.team {
                Some(team) if self.persons.contains_key(from) => {
                    self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                    if let DeltaOutcome::Gap { expected_seq } = team.apply_work_delta(from, delta) {
                        self.session.send(Some(&PeerId::from(from)), work::work_resync_value(&WorkResyncRequest { expected_seq }));
                    }
                }
                _ => {
                    self.session.send(Some(&PeerId::from(from)), work::work_resync_value(&WorkResyncRequest { expected_seq: 0 }));
                }
            },
            TeamPayload::WorkResync(_) => {
                if self.persons.contains_key(from) {
                    self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                    self.resend_work(Some(PeerId::from(from)), cx);
                }
            }
            payload => {
                if self.persons.contains_key(from) && matches!(payload, TeamPayload::IntentClaim(_) | TeamPayload::IntentRelease(_)) {
                    self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                }
                if let Some(bridge) = &self.bridge {
                    bridge.receive(from, payload);
                }
            }
        }
    }

    /// Send this dove's last collected work to `to` (everyone: `None`),
    /// reusing the cached JSON bytes when unchanged so peer joins never
    /// re-encode megabytes of `WorkState`.
    fn resend_work(&self, to: Option<PeerId>, cx: &mut Context<LiveShare>) {
        if let Some(raw) = self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).cached_json() {
            self.session.send_bulk_raw(to.as_ref(), raw);
            return;
        }
        let Some(mine) = self.team.as_ref().and_then(|team| team.mine()) else { return };
        let (session, publisher) = (self.session.clone(), self.work_publisher.clone());
        cx.background_spawn(async move {
            if let Some(raw) = work::work_json(&mine) {
                publisher.lock().unwrap_or_else(PoisonError::into_inner).cache_json(mine.seq, raw.clone());
                session.send_bulk_raw(to.as_ref(), raw);
            }
        })
        .detach();
    }

    /// Collect this dove's work on the background executor; when it changed,
    /// update the team and broadcast (as a compact delta when every joined
    /// peer supports deltas, or a full snapshot on bulk stream otherwise).
    fn collect(&mut self, cx: &mut Context<LiveShare>) {
        let Some(team) = self.team.clone() else { return };
        if self.collecting {
            self.collect_again = true;
            return;
        }
        self.collecting = true;
        self.collect_again = false;
        let (root, session, publisher, generation) =
            (self.root.clone(), self.session.clone(), self.work_publisher.clone(), self.generation);
        let task = cx.background_spawn(async move {
            let state = work::collect(&root)?;
            work::publish(&session, &team, &publisher, state);
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| this.collected(generation, result, cx));
        })
        .detach();
    }

    /// Recount the conflicts with teammates on the background executor.
    fn refresh_conflicts(&mut self, cx: &mut Context<LiveShare>) {
        let Some(team) = self.team.clone() else { return };
        if self.refreshing {
            self.refresh_again = true;
            return;
        }
        self.refreshing = true;
        self.refresh_again = false;
        let generation = self.generation;
        let task = cx.background_spawn(async move { team.conflicts() });
        cx.spawn(async move |this, cx| {
            let conflicts = task.await;
            let _ = this.update(cx, |this, cx| this.refreshed(generation, conflicts, cx));
        })
        .detach();
    }

    /// Ask about the first join request, unless a card is already open.
    fn ask_next(&mut self, cx: &mut Context<LiveShare>) {
        if self.asking.is_some() {
            return;
        }
        let Some(info) = self.requests.front().cloned() else { return };
        let Some(window) = project_window_for(self.window, cx) else { return };
        let title = format!("{} wants to join Live Share", info.name);
        let detail = format!("Key {}. They'll see your changes in this repository, and their agents can message yours.", info.id.short());
        self.asking = Some(Asking { id: info.id.clone(), title: title.clone(), window });
        let generation = self.generation;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            let answer =
                window.update(cx, |_, window, cx| Confirm::new(title).detail(detail).choice("Allow").cancel("Deny").ask(window, cx));
            cx.spawn(async move |cx| {
                let allow = match answer {
                    Ok(answer) => answer.await == Some(0),
                    Err(_) => false,
                };
                let _ = this.update(cx, |this, cx| this.answered(generation, &info.id, allow, cx));
            })
            .detach();
        });
    }

    /// Let `id` in or turn them away, if they're still asking.
    fn respond(&mut self, id: &PeerId, allow: bool) {
        if let Some(ix) = self.requests.iter().position(|request| request.id == *id) {
            self.requests.remove(ix);
            self.session.admit(id, allow);
        }
    }

    /// Take back the card asking about `id`, if one is open.
    fn withdraw(&mut self, id: &PeerId, cx: &mut App) {
        let Some(Asking { title, window, .. }) = self.asking.take_if(|asking| asking.id == *id) else { return };
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| Confirm::withdraw(&title, window, cx));
        });
    }

    fn schedule_check(&mut self, cx: &mut Context<LiveShare>) {
        let generation = self.generation;
        self.check_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                if let State::On(live) = &mut this.state
                    && live.generation == generation
                {
                    live.check(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// Ping teammates' agents through the bridge and recount the conflicts,
    /// on the background executor.
    fn check(&mut self, cx: &mut Context<LiveShare>) {
        let (Some(team), Some(bridge)) = (self.team.clone(), self.bridge.clone()) else { return };
        if self.checking {
            self.check_again = true;
            return;
        }
        self.checking = true;
        let generation = self.generation;
        let task = cx.background_spawn(async move {
            let reached = bridge.check(AGENTS_TIMEOUT);
            (reached, team.conflicts())
        });
        cx.spawn(async move |this, cx| {
            let (reached, conflicts) = task.await;
            let _ = this.update(cx, |this, cx| this.checked(generation, reached, conflicts, cx));
        })
        .detach();
    }

    /// A check came back: keep it, tell local leads, and toast who joined.
    fn checked(&mut self, reached: Vec<(Person, Option<Duration>)>, conflicts: Vec<Overlap>, cx: &mut Context<LiveShare>) {
        self.checking = false;
        self.checked_at = Some(Instant::now());
        self.reached = reached.into_iter().map(|(person, rtt)| (person.id, rtt)).collect();
        self.conflicts = conflicts;
        if std::mem::take(&mut self.check_again) {
            // Someone came or went while it ran: check everyone before
            // telling anyone.
            self.check(cx);
            return;
        }
        let mine = self.team.as_ref().and_then(|team| team.mine());
        let mates = self.mates();
        let facts: Vec<health::Facts> = mates.iter().map(Mate::facts).collect();
        if let Some(bridge) = &self.bridge {
            bridge.notice(&health::notice(mine.as_deref(), &facts, &self.conflicts));
        }
        if !self.joined.is_empty() {
            let joined: Vec<&str> = self.joined.iter().map(String::as_str).collect();
            let both: usize = facts.iter().map(|facts| health::both_changed(mine.as_deref(), facts.work)).sum();
            let level = if self.conflicts.is_empty() { NoticeLevel::Success } else { NoticeLevel::Info };
            notify_in(self.window, level, health::toast(&joined, both, self.conflicts.len()), cx);
            self.joined.clear();
        }
    }
}

/// Overall status-bar tone for the session. In `dove-share`'s star topology, a
/// host connects directly to every guest, whereas a guest connects only to the
/// host (sibling guests route through the host and never emit `ShareEvent::Link`).
fn connection_tone<'a>(
    role: Role,
    admitted: bool,
    host_id: Option<&str>,
    mut person_ids: impl Iterator<Item = &'a str>,
    links: &HashMap<String, LinkState>,
) -> Tone {
    if !admitted {
        return Tone::Waiting;
    }
    match role {
        Role::Host => {
            let mut any = false;
            let mut all_measured = true;
            for id in person_ids {
                any = true;
                match links.get(id) {
                    Some(link) if !link.direct => return Tone::Relayed,
                    Some(_) => {}
                    None => all_measured = false,
                }
            }
            if any && all_measured { Tone::Direct } else { Tone::Waiting }
        }
        Role::Guest => {
            if person_ids.next().is_none() {
                return Tone::Waiting;
            }
            match host_id.and_then(|id| links.get(id)) {
                Some(link) if link.direct => Tone::Direct,
                Some(_) => Tone::Relayed,
                None => Tone::Waiting,
            }
        }
    }
}

/// Connection representation for a single teammate in `TeamPanel` and `health`.
fn peer_link(role: Role, host_id: Option<&str>, peer_id: &str, links: &HashMap<String, LinkState>) -> PeerLink {
    if role == Role::Guest && host_id != Some(peer_id) {
        PeerLink::ViaHost(host_id.and_then(|id| links.get(id)).copied())
    } else {
        links.get(peer_id).copied().map_or(PeerLink::Connecting, PeerLink::Measured)
    }
}

/// Buffers a `WorkState` that arrived before `PeerJoined`, keeping the newest
/// snapshot when bulk frames arrive out of order.
fn store_early_work(early: &mut HashMap<String, WorkState>, from: &str, work: WorkState) {
    if early.get(from).is_some_and(|current| work.is_older_than(current)) {
        return;
    }
    early.insert(from.to_owned(), work);
}

#[cfg(test)]
pub(crate) fn install_test_starting(root: PathBuf, project: &Entity<Project>, role: Role, cx: &mut App) {
    let service = service(cx).expect("live_share::init must be called before install_test_starting");
    service.update(cx, |this, cx| {
        this.generation += 1;
        this.state = State::Starting {
            role,
            root,
            workspace: WeakEntity::new_invalid(),
            window: None,
            project: Some(project.downgrade()),
            _project: Some(subscribe_project(project, cx)),
        };
        cx.notify();
    });
}

#[cfg(test)]
pub(crate) fn install_test_live(root: PathBuf, project: &Entity<Project>, cx: &mut App) -> Session {
    let identity = Identity::generate();
    let me = PeerInfo { id: identity.id(), name: "TestHost".into(), version: "test".into() };
    let session = Session::host(&identity, me, dove_share::Network::Local).expect("start localhost Live Share host");
    let service = service(cx).expect("live_share::init must be called before install_test_live");
    service.update(cx, |this, cx| {
        this.generation += 1;
        let generation = this.generation;
        let mut live = Live::new(session.clone(), generation, root, None, Some(project.clone()), cx);
        live.open_team();
        this.state = State::On(Box::new(live));
        cx.notify();
    });
    session
}

#[cfg(test)]
pub(crate) fn watched_project_id(cx: &App) -> Option<EntityId> {
    let service = service(cx)?;
    match &service.read(cx).state {
        State::Starting { project, _project: Some(_), .. } => project.as_ref().map(|project| project.entity_id()),
        State::On(live) if live._project.is_some() => live.project.as_ref().map(|project| project.entity_id()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dove_agent::team::wire::{ChangeKind, FileChange, FileText, RepoIdentity, WorkDelta};
    use dove_share::Network;
    use gpui_test::TestAppContext;

    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are plain tests.
    use std::prelude::rust_2024::test;

    fn snapshot(seq: u64, at_ms: u64, head: &str) -> WorkState {
        WorkState {
            repo: RepoIdentity::default(),
            branch: None,
            head: head.into(),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files: Vec::new(),
            truncated: false,
            at_ms,
            seq,
            supports_delta: false,
        }
    }

    fn peer_info(name: &str) -> PeerInfo {
        PeerInfo { id: PeerId::from(""), name: name.into(), version: "0.4.0".into() }
    }

    fn init_git_repo(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            let output = std::process::Command::new("git").current_dir(dir).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.name", "Dove Test"]);
        run(&["config", "user.email", "dove@example.com"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        run(&["add", "-A"]);
        run(&["commit", "-q", "-m", "initial"]);
    }

    fn next_non_link_event(session: &Session, timeout: Duration) -> ShareEvent {
        let events = session.events();
        smol::block_on(smol::future::or(
            async {
                loop {
                    match events.recv().await {
                        Ok(ShareEvent::Link { .. }) => {}
                        Ok(event) => return event,
                        Err(_) => panic!("{}: session ended unexpectedly", session.me().name),
                    }
                }
            },
            async {
                smol::Timer::after(timeout).await;
                panic!("{}: timed out after {timeout:?} waiting for ShareEvent", session.me().name)
            },
        ))
    }

    fn join_local(host: &Session, name: &str, others: &[&Session]) -> Session {
        let guest = Session::join(&Identity::generate(), &host.link().expect("host link"), peer_info(name), Network::Local)
            .expect("join localhost session");
        match next_non_link_event(host, Duration::from_secs(10)) {
            ShareEvent::JoinRequest(who) => {
                assert_eq!(who.id, guest.me().id);
                host.admit(&who.id, true);
            }
            other => panic!("expected JoinRequest, got {other:?}"),
        }
        assert!(matches!(next_non_link_event(&guest, Duration::from_secs(10)), ShareEvent::Admitted { .. }));
        for peer in std::iter::once(host).chain(others.iter().copied()) {
            assert_eq!(next_non_link_event(peer, Duration::from_secs(10)), ShareEvent::PeerJoined(guest.me().clone()));
        }
        guest
    }

    fn work_with_file(remote: &str, path: &str, base: &str, current: &str, seq: u64) -> WorkState {
        WorkState {
            repo: RepoIdentity { remotes: vec![remote.into()], root: Some("r00t".into()) },
            branch: Some("main".into()),
            head: format!("head-{seq}"),
            default_ref: None,
            base: None,
            ahead: 0,
            behind: 0,
            files: vec![FileChange {
                path: path.into(),
                old_path: None,
                kind: ChangeKind::Modified,
                base: Some(FileText::new(base.as_bytes())),
                current: Some(FileText::new(current.as_bytes())),
            }],
            truncated: false,
            at_ms: seq * 1000,
            seq,
            supports_delta: true,
        }
    }

    fn test_live_share(tag: &str, cx: &TestAppContext) -> (Entity<LiveShare>, Arc<Team>, PathBuf, Session) {
        static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("dove-live-share-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp dir");

        let host_info = PeerInfo { id: PeerId::from(""), name: "Host".into(), version: "test".into() };
        let session = Session::host(&Identity::generate(), host_info, Network::Local).expect("localhost host session");
        let team = registry().open(&root);
        team.set_me(session.me().id.as_str());

        let service = cx.update(|cx| {
            cx.new(|cx| {
                let mut live = Live::new(session.clone(), 1, root.clone(), None, None, cx);
                live.team = Some(team.clone());
                LiveShare { identity: None, state: State::On(Box::new(live)), generation: 1, join: None }
            })
        });
        (service, team, root, session)
    }

    fn cleanup_live_share(service: &Entity<LiveShare>, root: &Path, session: &Session, cx: &TestAppContext) {
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                if let State::On(mut live) = std::mem::replace(&mut this.state, State::Off) {
                    live.close(cx);
                }
            });
        });
        session.end();
        registry().close(root);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn early_work_keeps_newest_snapshot() {
        let mut early = HashMap::new();
        store_early_work(&mut early, "peer-a", snapshot(2, 2000, "v2"));
        store_early_work(&mut early, "peer-a", snapshot(1, 1000, "v1"));
        assert_eq!(early["peer-a"].head, "v2");

        store_early_work(&mut early, "peer-a", snapshot(3, 1500, "v3"));
        assert_eq!(early["peer-a"].head, "v3");
    }

    #[test]
    fn three_person_guest_uses_host_link_and_marks_siblings_via_host() {
        let peers = ["host", "sibling"];
        let mut links = HashMap::new();

        // Before host ping arrives, guest waits and sibling reports ViaHost(None).
        assert_eq!(connection_tone(Role::Guest, true, Some("host"), peers.iter().copied(), &links), Tone::Waiting);
        assert_eq!(peer_link(Role::Guest, Some("host"), "host", &links), PeerLink::Connecting);
        assert_eq!(peer_link(Role::Guest, Some("host"), "sibling", &links), PeerLink::ViaHost(None));

        // Once the host link is measured direct, tone reaches Direct even though sibling has no direct link.
        let direct_host = LinkState { rtt_ms: 12, direct: true };
        links.insert("host".into(), direct_host);
        assert_eq!(connection_tone(Role::Guest, true, Some("host"), peers.iter().copied(), &links), Tone::Direct);
        assert_eq!(peer_link(Role::Guest, Some("host"), "host", &links), PeerLink::Measured(direct_host));
        assert_eq!(peer_link(Role::Guest, Some("host"), "sibling", &links), PeerLink::ViaHost(Some(direct_host)));

        // If the host link is relayed, guest tone is Relayed and sibling carries the relayed host link.
        let relayed_host = LinkState { rtt_ms: 85, direct: false };
        links.insert("host".into(), relayed_host);
        assert_eq!(connection_tone(Role::Guest, true, Some("host"), peers.iter().copied(), &links), Tone::Relayed);
        assert_eq!(peer_link(Role::Guest, Some("host"), "sibling", &links), PeerLink::ViaHost(Some(relayed_host)));

        // On a host, every guest has its own direct/relayed link measurement.
        let guests = ["ann", "bo"];
        let mut host_links = HashMap::new();
        host_links.insert("ann".into(), LinkState { rtt_ms: 10, direct: true });
        assert_eq!(connection_tone(Role::Host, true, None, guests.iter().copied(), &host_links), Tone::Waiting);
        assert_eq!(peer_link(Role::Host, None, "bo", &host_links), PeerLink::Connecting);
        host_links.insert("bo".into(), LinkState { rtt_ms: 15, direct: true });
        assert_eq!(connection_tone(Role::Host, true, None, guests.iter().copied(), &host_links), Tone::Direct);
        host_links.insert("bo".into(), LinkState { rtt_ms: 90, direct: false });
        assert_eq!(connection_tone(Role::Host, true, None, guests.iter().copied(), &host_links), Tone::Relayed);
    }

    #[test]
    fn guest_three_peer_live_state_and_health_checks() {
        let host = Session::host(&Identity::generate(), peer_info("Host"), Network::Local).expect("host");
        let guest1 = join_local(&host, "Ann", &[]);
        let guest2 = join_local(&host, "Bo", &[&guest1]);
        let host_info = host.me().clone();
        let sibling_info = guest2.me().clone();

        let root = std::env::temp_dir().join(format!("dove-ls-3peer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            init(cx);
            let service = service(cx).expect("service");
            service.update(cx, |this, cx| {
                let mut live = Live::new(guest1.clone(), 1, root.clone(), None, None, cx);
                live.on_event(ShareEvent::Admitted { host: host_info.clone(), peers: vec![sibling_info.clone()] }, cx);
                assert_eq!(live.tone(), Tone::Waiting);

                live.on_event(ShareEvent::Link { peer: host_info.id.clone(), rtt_ms: 14, direct: true }, cx);
                assert_eq!(live.tone(), Tone::Direct, "guest with direct host link must not stay Waiting for sibling guests");

                let mates = live.mates();
                let host_mate = mates.iter().find(|mate| mate.person.id == host_info.id.as_str()).expect("host mate");
                let sibling_mate = mates.iter().find(|mate| mate.person.id == sibling_info.id.as_str()).expect("sibling mate");
                assert_eq!(host_mate.link, PeerLink::Measured(LinkState { rtt_ms: 14, direct: true }));
                assert_eq!(sibling_mate.link, PeerLink::ViaHost(Some(LinkState { rtt_ms: 14, direct: true })));

                let sibling_checks = health::checks("0.4.0", None, &sibling_mate.facts());
                assert!(
                    sibling_checks.iter().any(|check| check.mark == health::Mark::Ok && check.text == "Connected via host"),
                    "sibling guest should report healthy via-host connection: {sibling_checks:?}"
                );
                assert!(
                    sibling_checks.iter().all(|check| check.text != "Measuring the connection…"),
                    "sibling guest must not stay stuck measuring a direct connection: {sibling_checks:?}"
                );

                live.close(cx);
                this.state = State::Off;
            });
        });

        let _ = smol::block_on(guest2.end_and_wait(Duration::from_secs(2)));
        let _ = smol::block_on(guest1.end_and_wait(Duration::from_secs(2)));
        let _ = smol::block_on(host.end_and_wait(Duration::from_secs(2)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pick_project_window_prefers_target_active_then_front_over_first() {
        let projects = [10u32, 20u32];
        assert_eq!(pick_project_window(Some(20), Some(10), Some(10), &projects), Some(20), "preferred open window wins");
        assert_eq!(pick_project_window(Some(99), Some(20), Some(10), &projects), Some(20), "closed preferred falls back to active");
        assert_eq!(pick_project_window(None, None, Some(20), &projects), Some(20), "unfocused falls back to front_window, not first");
        assert_eq!(pick_project_window(None, None, Some(99), &projects), Some(10), "closed front_window falls back to first");
        assert_eq!(pick_project_window(None, None, None, &projects), Some(10), "no active or front falls back to first");
        assert_eq!(pick_project_window(Some(10), Some(10), Some(10), &[]), None, "no open project windows returns None");
    }

    #[test]
    fn join_overlay_window_scoping_close_overlays_and_unfocused_window_resolution() {
        const CHILD: &str = "DOVE_LIVE_SHARE_MULTI_WINDOW_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-ls-multi-window-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "live_share::tests::join_overlay_window_scoping_close_overlays_and_unfocused_window_resolution",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child multi-window test failed");
            return;
        };

        let root_a = PathBuf::from(&home).join("project-a");
        let root_b = PathBuf::from(&home).join("project-b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();

        let cx = gpui_test::TestAppContext::single();
        let (first, second) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::chrome::confirm::init(cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            init(cx);
            let first = crate::projects::open_window(
                crate::projects::model::OpenSet::new(root_a),
                false,
                size(px(1200.), px(800.)),
                cx,
                |_, _| {},
                |_, _, _| {},
            )
            .expect("open window 1");
            let second = crate::projects::open_window(
                crate::projects::model::OpenSet::new(root_b),
                false,
                size(px(1200.), px(800.)),
                cx,
                |_, _| {},
                |_, _, _| {},
            )
            .expect("open window 2");
            (first, second)
        });
        cx.run_until_parked();

        // 1. Unfocused window resolution: PaneDeps points to Window 2 (last opened), active_window is None.
        cx.update(|cx| {
            assert_eq!(crate::projects::front_window(cx), Some(second));
            assert_eq!(project_window(cx), Some(second), "must prefer front_window over projects.first()");
            assert_eq!(project_window_for(Some(first), cx), Some(first), "explicit preferred window wins");
        });

        // 2. JoinOverlay is scoped only to the window that opened it and is dismissed by Workspace::close_overlays.
        cx.update(|cx| {
            first.update(cx, |_, window, cx| toggle_join(window, cx)).expect("open join in window 1");
            let in_first = first.update(cx, |_, window, cx| {
                let ws = crate::projects::window_workspace(window, cx).expect("ws 1");
                (overlay(window, cx).is_some(), ws.read(cx).overlay_open(window, cx))
            });
            let in_second = second.update(cx, |_, window, cx| {
                let ws = crate::projects::window_workspace(window, cx).expect("ws 2");
                (overlay(window, cx).is_some(), ws.read(cx).overlay_open(window, cx))
            });
            assert_eq!(in_first.unwrap(), (true, true), "window 1 should render JoinOverlay");
            assert_eq!(in_second.unwrap(), (false, false), "window 2 must not render window 1's JoinOverlay");

            // Closing overlays in Window 2 must not dismiss Window 1's JoinOverlay.
            second
                .update(cx, |_, window, cx| {
                    let ws = crate::projects::window_workspace(window, cx).expect("ws 2");
                    ws.update(cx, |ws, cx| ws.close_overlays(window, cx));
                })
                .expect("close overlays in window 2");
            assert!(first.update(cx, |_, window, cx| overlay(window, cx).is_some()).unwrap());

            // Closing overlays in Window 1 must dismiss Window 1's JoinOverlay.
            first
                .update(cx, |_, window, cx| {
                    let ws = crate::projects::window_workspace(window, cx).expect("ws 1");
                    ws.update(cx, |ws, cx| ws.close_overlays(window, cx));
                })
                .expect("close overlays in window 1");
            assert!(!first.update(cx, |_, window, cx| overlay(window, cx).is_some()).unwrap());

            // Opening JoinOverlay in Window 1 and toggling in Window 2 moves it to Window 2.
            first.update(cx, |_, window, cx| toggle_join(window, cx)).expect("reopen join in window 1");
            second.update(cx, |_, window, cx| toggle_join(window, cx)).expect("move join to window 2");
            assert!(!first.update(cx, |_, window, cx| overlay(window, cx).is_some()).unwrap());
            assert!(second.update(cx, |_, window, cx| overlay(window, cx).is_some()).unwrap());
            second.update(cx, |_, window, cx| toggle_join(window, cx)).expect("close join in window 2");
            assert!(!second.update(cx, |_, window, cx| overlay(window, cx).is_some()).unwrap());
        });

        // 3. show_team pairs PaneDeps.workspace (Window 2) with Window 2's own window handle.
        cx.update(show_team);
        cx.run_until_parked();
        cx.update(|cx| {
            let team_in_first = first
                .update(cx, |_, window, cx| {
                    let ws = crate::projects::window_workspace(window, cx).expect("ws 1");
                    !ws.read(cx).panels_of::<panel::TeamPanel>(cx).is_empty()
                })
                .unwrap();
            let team_in_second = second
                .update(cx, |_, window, cx| {
                    let ws = crate::projects::window_workspace(window, cx).expect("ws 2");
                    !ws.read(cx).panels_of::<panel::TeamPanel>(cx).is_empty()
                })
                .unwrap();
            assert!(!team_in_first, "show_team must not open TeamPanel in window 1");
            assert!(team_in_second, "show_team must open TeamPanel in window 2 (owning PaneDeps.workspace)");
        });
    }

    #[test]
    fn app_quit_hook_flushes_frame_bye_to_remote_peer() {
        // Host quits: guest immediately receives Ended instead of waiting 60s.
        let host = Session::host(&Identity::generate(), peer_info("Host"), Network::Local).expect("host");
        let guest = join_local(&host, "Ann", &[]);
        let root = std::env::temp_dir().join(format!("dove-ls-quit-host-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            init(cx);
            let service = service(cx).expect("service");
            service.update(cx, |this, cx| {
                let live = Live::new(host.clone(), 1, root.clone(), None, None, cx);
                this.state = State::On(Box::new(live));
            });
        });
        cx.quit();
        match next_non_link_event(&guest, Duration::from_secs(3)) {
            ShareEvent::Ended(reason) => assert!(reason.contains("Host ended the session"), "unexpected end reason: {reason}"),
            other => panic!("expected immediate Ended on host app quit, got {other:?}"),
        }
        let _ = smol::block_on(guest.end_and_wait(Duration::from_secs(2)));
        let _ = std::fs::remove_dir_all(&root);

        // Guest quits: host immediately receives PeerLeft instead of waiting 65s.
        let host2 = Session::host(&Identity::generate(), peer_info("Host2"), Network::Local).expect("host2");
        let guest2 = join_local(&host2, "Bo", &[]);
        let guest2_id = guest2.me().id.clone();
        let root2 = std::env::temp_dir().join(format!("dove-ls-quit-guest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root2);
        std::fs::create_dir_all(&root2).unwrap();

        let cx2 = gpui_test::TestAppContext::single();
        cx2.update(|cx| {
            init(cx);
            let service = service(cx).expect("service");
            service.update(cx, |this, cx| {
                let live = Live::new(guest2.clone(), 1, root2.clone(), None, None, cx);
                this.state = State::On(Box::new(live));
            });
        });
        cx2.quit();
        match next_non_link_event(&host2, Duration::from_secs(3)) {
            ShareEvent::PeerLeft { peer, .. } => assert_eq!(peer, guest2_id),
            other => panic!("expected immediate PeerLeft on guest app quit, got {other:?}"),
        }
        let _ = smol::block_on(host2.end_and_wait(Duration::from_secs(2)));
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn root_changed_to_different_folder_ends_live_share_and_notifies_peers() {
        let base = std::env::temp_dir().join(format!("dove-ls-root-switch-{}", std::process::id()));
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        init_git_repo(&repo_a);
        init_git_repo(&repo_b);
        let canonical_a = crate::workspace::dunce_canonical(&repo_a);
        let canonical_b = crate::workspace::dunce_canonical(&repo_b);

        let cx = TestAppContext::single();
        let (project, host_session) = cx.update(|cx| {
            init(cx);
            let project = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            let session = install_test_live(canonical_a.clone(), &project, cx);
            (project, session)
        });
        cx.run_until_parked();

        // Connect a real localhost guest so we verify `session.end()` sends Bye cleanly.
        let guest_id = Identity::generate();
        let guest_me = PeerInfo { id: guest_id.id(), name: "Guest".into(), version: "test".into() };
        let guest = Session::join(&guest_id, &host_session.link().expect("host link"), guest_me, dove_share::Network::Local)
            .expect("join localhost Live Share");
        match next_non_link_event(&host_session, Duration::from_secs(10)) {
            ShareEvent::JoinRequest(who) => host_session.admit(&who.id, true),
            other => panic!("expected JoinRequest, got {other:?}"),
        }
        assert!(matches!(next_non_link_event(&guest, Duration::from_secs(10)), ShareEvent::Admitted { .. }));
        assert_eq!(cx.update(|cx| watched_project_id(cx)), Some(project.entity_id()));

        // Switch project root from Repo A to Repo B: emits ProjectEvent::RootChanged.
        cx.update(|cx| project.update(cx, |project, cx| project.set_root(canonical_b.clone(), cx)));
        cx.run_until_parked();

        cx.update(|cx| {
            assert!(!is_on(cx), "Live Share must stop when the watched folder switches away");
            assert_eq!(watched_project_id(cx), None);
            let service = service(cx).unwrap();
            assert!(
                matches!(service.read(cx).state(), State::Ended(reason) if reason.as_ref() == FOLDER_SWITCHED_REASON),
                "ended state must explain the folder switch"
            );
        });

        // The guest must receive `Ended` cleanly rather than hanging on a dead folder.
        assert!(matches!(next_non_link_event(&guest, Duration::from_secs(10)), ShareEvent::Ended(_)));
        guest.end();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn root_changed_to_same_canonical_root_keeps_live_share_running() {
        let base = std::env::temp_dir().join(format!("dove-ls-root-same-{}", std::process::id()));
        let repo_a = base.join("repo-a");
        let link_a = base.join("repo-a-link");
        init_git_repo(&repo_a);
        std::os::unix::fs::symlink(&repo_a, &link_a).unwrap();
        let canonical_a = crate::workspace::dunce_canonical(&repo_a);

        let cx = TestAppContext::single();
        let project = cx.update(|cx| {
            init(cx);
            let project = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            let _session = install_test_live(canonical_a.clone(), &project, cx);
            project
        });
        cx.run_until_parked();

        // Pointing at a symlink to the exact same canonical folder emits RootChanged
        // because the spelling differs, yet Live Share must remain active untouched.
        cx.update(|cx| project.update(cx, |project, cx| project.set_root(link_a.clone(), cx)));
        cx.run_until_parked();

        cx.update(|cx| {
            assert!(is_on(cx), "Live Share must stay active for an equivalent canonical root");
            assert_eq!(watched_project_id(cx), Some(project.entity_id()));
            stop(cx);
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn root_changed_while_starting_cancels_startup_cleanly() {
        let base = std::env::temp_dir().join(format!("dove-ls-starting-switch-{}", std::process::id()));
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        init_git_repo(&repo_a);
        init_git_repo(&repo_b);
        let canonical_a = crate::workspace::dunce_canonical(&repo_a);
        let canonical_b = crate::workspace::dunce_canonical(&repo_b);

        let cx = TestAppContext::single();
        let (project, stale_generation) = cx.update(|cx| {
            init(cx);
            let project = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            install_test_starting(canonical_a.clone(), &project, Role::Host, cx);
            let generation = service(cx).unwrap().read(cx).generation;
            (project, generation)
        });
        cx.run_until_parked();

        cx.update(|cx| project.update(cx, |project, cx| project.set_root(canonical_b.clone(), cx)));
        cx.run_until_parked();

        // Even if the in-flight background host/join task finishes late, `began`
        // sees the bumped generation and ends the stale session cleanly.
        let identity = Arc::new(Identity::generate());
        let me = PeerInfo { id: identity.id(), name: "LateHost".into(), version: "test".into() };
        let late_session = Session::host(&identity, me, dove_share::Network::Local).expect("late host");
        cx.update(|cx| {
            let service = service(cx).unwrap();
            service.update(cx, |this, cx| this.began(stale_generation, Ok((identity, late_session.clone())), cx));
            assert!(!is_on(cx));
            assert!(matches!(service.read(cx).state(), State::Ended(reason) if reason.as_ref() == FOLDER_SWITCHED_REASON));
        });
        late_session.end();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn attach_project_rebinds_live_share_after_original_project_is_dropped() {
        let base = std::env::temp_dir().join(format!("dove-ls-reattach-{}", std::process::id()));
        let repo_a = base.join("repo-a");
        init_git_repo(&repo_a);
        let canonical_a = crate::workspace::dunce_canonical(&repo_a);

        let cx = TestAppContext::single();
        let project_1 = cx.update(|cx| {
            init(cx);
            let project = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            let _session = install_test_live(canonical_a.clone(), &project, cx);
            project
        });
        cx.run_until_parked();
        let id_1 = project_1.entity_id();
        assert_eq!(cx.update(|cx| watched_project_id(cx)), Some(id_1));

        // Drop the original `Project` entity so Live Share's weak reference expires.
        drop(project_1);
        cx.run_until_parked();

        // Rehydrating a new `Project` for the same repo re-attaches Live Share's watcher.
        let project_2 = cx.update(|cx| {
            let project = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            attach_project(&project, cx);
            project
        });
        cx.run_until_parked();
        assert_ne!(project_2.entity_id(), id_1);
        assert_eq!(cx.update(|cx| watched_project_id(cx)), Some(project_2.entity_id()));

        cx.update(stop);
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn project_matches_repo_handles_subdirectories_nested_repos_and_plain_dirs() {
        let base = std::env::temp_dir().join(format!("dove-ls-match-repo-{}", std::process::id()));
        let repo_a = base.join("repo-a");
        let sub_a = repo_a.join("crates").join("sub");
        let nested_repo = repo_a.join("vendor").join("nested");
        let repo_b = base.join("repo-b");
        let plain_dir = base.join("plain");
        init_git_repo(&repo_a);
        std::fs::create_dir_all(&sub_a).unwrap();
        init_git_repo(&nested_repo);
        init_git_repo(&repo_b);
        std::fs::create_dir_all(&plain_dir).unwrap();
        let canonical_a = crate::workspace::dunce_canonical(&repo_a);

        let cx = TestAppContext::single();
        cx.update(|cx| {
            let p_root = cx.new(|cx| Project::new(canonical_a.clone(), cx));
            let p_sub = cx.new(|cx| Project::new(crate::workspace::dunce_canonical(&sub_a), cx));
            let p_nested = cx.new(|cx| Project::new(crate::workspace::dunce_canonical(&nested_repo), cx));
            let p_other = cx.new(|cx| Project::new(crate::workspace::dunce_canonical(&repo_b), cx));
            let p_plain = cx.new(|cx| Project::new(crate::workspace::dunce_canonical(&plain_dir), cx));
            let p_none = cx.new(Project::none);

            assert!(project_matches_repo(p_root.read(cx), &canonical_a));
            assert!(project_matches_repo(p_sub.read(cx), &canonical_a), "subdirectory of the shared git repo matches");
            assert!(!project_matches_repo(p_nested.read(cx), &canonical_a), "nested separate git repo must not match");
            assert!(!project_matches_repo(p_other.read(cx), &canonical_a));
            assert!(!project_matches_repo(p_plain.read(cx), &canonical_a));
            assert!(!project_matches_repo(p_none.read(cx), &canonical_a));
        });
        cx.run_until_parked();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn refresh_conflicts_retriggers_when_team_changes_mid_refresh() {
        let cx = gpui_test::TestAppContext::single();
        let (service, team, root, session) = test_live_share("refresh-again", &cx);

        // Initial team state has no conflicts.
        let base = "line0\nline1\nline2\n";
        team.set_mine(work_with_file("github.com/doveide/dove", "src/api.rs", base, "mine0\nline1\nline2\n", 1));
        team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });
        team.set_work("peer-alice", work_with_file("github.com/doveide/dove", "src/api.rs", base, "line0\nline1\nalice2\n", 1));
        let v1 = team.version();

        // Simulate an in-flight conflict refresh started at `v1`.
        cx.update(|cx| {
            service.update(cx, |this, _| {
                let State::On(live) = &mut this.state else { panic!("expected On") };
                live.seen_version = v1;
                live.refreshing = true;
            });
        });

        // While the first refresh is still running, Alice changes line 0, creating a conflict (`v2`).
        team.set_work("peer-alice", work_with_file("github.com/doveide/dove", "src/api.rs", base, "alice0\nline1\nline2\n", 2));
        let v2 = team.version();
        assert_ne!(v1, v2);

        // `tick()` advances `seen_version` and records `refresh_again` instead of dropping the update.
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                assert!(this.tick(1, cx));
                let State::On(live) = &this.state else { panic!("expected On") };
                assert_eq!(live.seen_version, v2);
                assert!(live.refreshing);
                assert!(live.refresh_again);
            });
        });

        // The first (stale) refresh returns empty conflicts; `refreshed()` immediately schedules a second refresh.
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                this.refreshed(1, Vec::new(), cx);
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(live.refreshing, "follow-up refresh must start immediately");
                assert!(!live.refresh_again, "refresh_again flag must be cleared when starting follow-up");
            });
        });

        cx.run_until_parked();

        // The follow-up refresh completed with the fresh conflict and left the service idle.
        cx.update(|cx| {
            let State::On(live) = &service.read(cx).state else { panic!("expected On") };
            assert!(!live.refreshing);
            assert!(!live.refresh_again);
            assert_eq!(live.conflicts.len(), 1, "stale conflicts must be replaced by follow-up refresh");
            assert_eq!(live.conflicts[0].path, "src/api.rs");
            assert_eq!(live.conflicts[0].person.id, "peer-alice");
        });

        // A subsequent tick with no team changes does not spuriously refresh again.
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                assert!(this.tick(1, cx));
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(!live.refreshing);
                assert!(!live.refresh_again);
            });
        });

        cleanup_live_share(&service, &root, &session, &cx);
    }

    #[test]
    fn peer_left_drops_in_flight_work_without_leaking_early_work_or_delta_peers() {
        let cx = gpui_test::TestAppContext::single();
        let (service, team, root, session) = test_live_share("peer-left-work", &cx);

        let peer_a = PeerInfo { id: PeerId::from("peer-a"), name: "Alice".into(), version: "test".into() };
        let peer_b = PeerInfo { id: PeerId::from("peer-b"), name: "Bob".into(), version: "test".into() };
        let peer_c = PeerInfo { id: PeerId::from("peer-c"), name: "Carol".into(), version: "test".into() };

        // 1. Genuine pre-`PeerJoined` early work for an active peer still works and propagates
        //    delta capability only once the peer actually joins.
        let mut work_a = snapshot(1, 1000, "alice-v1");
        work_a.supports_delta = true;
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                let epoch = this.peer_epoch(1, "peer-a").unwrap();
                assert_eq!(epoch, 0);
                this.on_event(1, Incoming::WorkPayload { from: peer_a.id.clone(), epoch, payload: TeamPayload::Work(work_a.clone()) }, cx);
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(live.early_work.contains_key("peer-a"));
                assert!(!live.work_publisher.lock().unwrap().has_delta_peer("peer-a"));

                this.on_event(1, Incoming::Event(ShareEvent::PeerJoined(peer_a.clone())), cx);
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(!live.early_work.contains_key("peer-a"));
                assert!(live.work_publisher.lock().unwrap().has_delta_peer("peer-a"));
            });
        });
        assert_eq!(
            team.teammates().into_iter().find(|t| t.person.id == "peer-a").and_then(|t| t.work).map(|w| w.head.clone()),
            Some("alice-v1".to_owned())
        );

        // 2. Peer B joins, enqueues a Work payload at epoch 0, then leaves before async decode finishes.
        let mut work_b_old = snapshot(10, 5000, "bob-pre-leave");
        work_b_old.supports_delta = true;
        let delta_b_old = WorkDelta {
            seq: 11,
            base_seq: 10,
            at_ms: 5100,
            repo: RepoIdentity::default(),
            head: "bob-pre-leave".into(),
            upserted: Vec::new(),
            removed: Vec::new(),
        };
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                this.on_event(1, Incoming::Event(ShareEvent::PeerJoined(peer_b.clone())), cx);
                let epoch_before_leave = this.peer_epoch(1, "peer-b").unwrap();
                assert_eq!(epoch_before_leave, 0);

                // PeerLeft arrives while Bob's Work/WorkDelta/WorkResync are still decoding.
                this.on_event(1, Incoming::Event(ShareEvent::PeerLeft { peer: peer_b.id.clone(), reason: "left".into() }), cx);
                assert_eq!(this.peer_epoch(1, "peer-b"), Some(1));

                for stale in [
                    TeamPayload::Work(work_b_old.clone()),
                    TeamPayload::WorkDelta(delta_b_old.clone()),
                    TeamPayload::WorkResync(WorkResyncRequest { expected_seq: 10 }),
                ] {
                    this.on_event(1, Incoming::WorkPayload { from: peer_b.id.clone(), epoch: epoch_before_leave, payload: stale }, cx);
                }
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(!live.early_work.contains_key("peer-b"), "departed peer must never leak into early_work");
                assert!(!live.work_publisher.lock().unwrap().has_delta_peer("peer-b"), "departed peer must never leak into delta_peers");
                assert!(!live.people.contains_key("peer-b"));
            });
        });
        assert!(team.teammates().into_iter().all(|t| t.person.id != "peer-b"));

        // 3. If Peer B rejoins later, fresh epoch-1 early work applies cleanly, while a still-stale
        //    epoch-0 snapshot (even with a higher seq) is rejected and cannot overwrite it.
        let mut work_b_new = snapshot(1, 6000, "bob-rejoined");
        work_b_new.supports_delta = true;
        let mut work_b_very_stale = snapshot(999, 999_000, "bob-stale-epoch-0");
        work_b_very_stale.supports_delta = true;
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                let rejoin_epoch = this.peer_epoch(1, "peer-b").unwrap();
                assert_eq!(rejoin_epoch, 1);
                this.on_event(
                    1,
                    Incoming::WorkPayload { from: peer_b.id.clone(), epoch: rejoin_epoch, payload: TeamPayload::Work(work_b_new.clone()) },
                    cx,
                );
                this.on_event(1, Incoming::Event(ShareEvent::PeerJoined(peer_b.clone())), cx);
                this.on_event(
                    1,
                    Incoming::WorkPayload { from: peer_b.id.clone(), epoch: 0, payload: TeamPayload::Work(work_b_very_stale) },
                    cx,
                );
            });
        });
        assert_eq!(
            team.teammates().into_iter().find(|t| t.person.id == "peer-b").and_then(|t| t.work).map(|w| w.head.clone()),
            Some("bob-rejoined".to_owned())
        );

        // 4. Pre-join early work followed by PeerLeft before PeerJoined is also cleaned up completely.
        let mut work_c = snapshot(1, 2000, "carol-early");
        work_c.supports_delta = true;
        cx.update(|cx| {
            service.update(cx, |this, cx| {
                let epoch = this.peer_epoch(1, "peer-c").unwrap();
                this.on_event(1, Incoming::WorkPayload { from: peer_c.id.clone(), epoch, payload: TeamPayload::Work(work_c) }, cx);
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(live.early_work.contains_key("peer-c"));

                this.on_event(1, Incoming::Event(ShareEvent::PeerLeft { peer: peer_c.id.clone(), reason: "aborted".into() }), cx);
                let State::On(live) = &this.state else { panic!("expected On") };
                assert!(!live.early_work.contains_key("peer-c"));
                assert!(!live.work_publisher.lock().unwrap().has_delta_peer("peer-c"));
                assert_eq!(live.peer_epoch("peer-c"), 1);
            });
        });

        cleanup_live_share(&service, &root, &session, &cx);
    }

    #[test]
    fn listen_events_channel_drops_queued_work_after_peer_left_and_keeps_active_early_work() {
        let cx = gpui_test::TestAppContext::single();
        let (service, team, root, session) = test_live_share("listen-peer-left", &cx);

        let (tx, rx) = smol::channel::unbounded::<ShareEvent>();
        cx.update(|cx| {
            service.update(cx, |_, cx| {
                listen_events(rx, 1, cx);
            });
        });

        let peer_a = PeerInfo { id: PeerId::from("peer-a"), name: "Alice".into(), version: "test".into() };
        let peer_b = PeerInfo { id: PeerId::from("peer-b"), name: "Bob".into(), version: "test".into() };

        // Peer B joins, sends a Work payload, and immediately leaves while Work is queued on `work_tx`.
        let mut work_b = snapshot(1, 1000, "bob-work");
        work_b.supports_delta = true;
        tx.try_send(ShareEvent::PeerJoined(peer_b.clone())).unwrap();
        tx.try_send(ShareEvent::Payload { from: peer_b.id.clone(), payload: work::work_value(&work_b) }).unwrap();
        tx.try_send(ShareEvent::PeerLeft { peer: peer_b.id.clone(), reason: "left".into() }).unwrap();

        // Peer A sends Work before PeerJoined (genuine early work for an active peer).
        let mut work_a = snapshot(1, 2000, "alice-early-work");
        work_a.supports_delta = true;
        tx.try_send(ShareEvent::Payload { from: peer_a.id.clone(), payload: work::work_value(&work_a) }).unwrap();
        tx.try_send(ShareEvent::PeerJoined(peer_a.clone())).unwrap();

        cx.run_until_parked();

        cx.update(|cx| {
            let State::On(live) = &service.read(cx).state else { panic!("expected On") };
            assert!(!live.early_work.contains_key("peer-b"), "Bob's queued Work must not leak into early_work");
            assert!(!live.work_publisher.lock().unwrap().has_delta_peer("peer-b"), "Bob must not leak into delta_peers");
            assert!(!live.people.contains_key("peer-b"));

            assert!(!live.early_work.contains_key("peer-a"), "Alice's early Work must be drained on PeerJoined");
            assert!(live.work_publisher.lock().unwrap().has_delta_peer("peer-a"));
            assert!(live.people.contains_key("peer-a"));
        });
        assert!(team.teammates().into_iter().all(|t| t.person.id != "peer-b"));
        assert_eq!(
            team.teammates().into_iter().find(|t| t.person.id == "peer-a").and_then(|t| t.work).map(|w| w.head.clone()),
            Some("alice-early-work".to_owned())
        );

        drop(tx);
        cleanup_live_share(&service, &root, &session, &cx);
    }
}
