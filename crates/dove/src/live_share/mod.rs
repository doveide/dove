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
};

use self::{health::LinkState, join::JoinOverlay, link::ShareLink};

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

/// What the host's teammate does with the link, and what happens then.
const TEAMMATE_STEPS: &str = "Send the link to your teammate. They open their own clone of this repository in dove, run Join Live Share \
     and paste the link. Then you let them in.";

/// The Live Share session, if any, and the join overlay.
pub(crate) struct LiveShare {
    /// This dove's key, once read.
    identity: Option<Arc<Identity>>,
    state: State,
    /// Bumped by every session started or ended: what an earlier one still
    /// sends is dropped.
    generation: u64,
    join: Option<(Entity<JoinOverlay>, Subscription)>,
}

pub(crate) enum State {
    Off,
    /// Binding (host) or setting out to reach the host (guest).
    Starting {
        role: Role,
        root: PathBuf,
    },
    On(Box<Live>),
    /// The last session is over, and why.
    Ended(SharedString),
}

/// A session under way.
pub(crate) struct Live {
    session: Session,
    generation: u64,
    /// The shared repository.
    root: PathBuf,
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
    pub link: Option<LinkState>,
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
    /// The events stopped without an `Ended`.
    Closed,
}

/// The connection, as the status bar item's dot.
#[derive(Clone, Copy, PartialEq, Eq)]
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
}

pub(crate) fn service(cx: &App) -> Option<Entity<LiveShare>> {
    cx.try_global::<LiveShareGlobal>().map(|global| global.0.clone())
}

/// Whether a session is on, or starting.
pub(crate) fn is_on(cx: &App) -> bool {
    service(cx).is_some_and(|service| matches!(service.read(cx).state, State::Starting { .. } | State::On(_)))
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

/// The project window to ask or tell something in: the active one, else
/// the first.
fn project_window(cx: &App) -> Option<AnyWindowHandle> {
    let projects = crate::projects::project_windows(cx);
    cx.active_window().filter(|window| projects.contains(window)).or_else(|| projects.first().copied())
}

/// A toast in a project window, also listed under the bell.
fn notify(level: NoticeLevel, text: impl Into<String>, cx: &mut App) {
    let text = text.into();
    let Some(window) = project_window(cx) else {
        log::info!("live share: {text}");
        return;
    };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| crate::workspace::notify(window, cx, level, text));
    });
}

/// The shown project's git repository, or why it can't be shared (told).
fn shared_repo(cx: &mut App) -> Option<(PathBuf, WeakEntity<Project>)> {
    let deps = cx.try_global::<PaneDeps>()?.clone();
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
        Ok(root) => Some((root, deps.project.downgrade())),
        Err(text) => {
            notify(NoticeLevel::Error, text, cx);
            None
        }
    }
}

/// Start a session this dove hosts, or (`link`) join a teammate's.
pub(crate) fn start(link: Option<String>, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    if matches!(service.read(cx).state, State::Starting { .. } | State::On(_)) {
        notify(NoticeLevel::Info, "A Live Share session is already on: stop it first.", cx);
        show_team(cx);
        return;
    }
    let Some((root, project)) = shared_repo(cx) else { return };
    service.update(cx, |this, cx| this.begin(root, project, link, cx));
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

/// The Team block, on the right (added the first time).
pub(crate) fn show_team(cx: &mut App) {
    if !crate::panes::project_open(cx) {
        return;
    }
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    let Some(window) = project_window(cx) else { return };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.show_pane(DockPlacement::Right, panel::TeamPanel::new, window, cx);
            });
        });
    });
}

/// Open the join overlay in the active project window.
pub(crate) fn open_join(cx: &mut App) {
    let Some(window) = project_window(cx) else { return };
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| toggle_join(window, cx));
    });
}

/// Open the join overlay, or close it when open.
pub(crate) fn toggle_join(window: &mut Window, cx: &mut App) {
    let Some(service) = service(cx) else { return };
    if service.read(cx).join.is_some() {
        close_join(cx);
        return;
    }
    if matches!(service.read(cx).state, State::Starting { .. } | State::On(_)) {
        notify(NoticeLevel::Info, "A Live Share session is already on: stop it first.", cx);
        show_team(cx);
        return;
    }
    let overlay = cx.new(|cx| JoinOverlay::new(window, cx));
    let subscription = cx.subscribe(&overlay, |_, event: &join::Done, cx| {
        let link = event.0.clone();
        close_join(cx);
        if let Some(link) = link {
            start(Some(link), cx);
        }
    });
    service.update(cx, |this, cx| {
        this.join = Some((overlay.clone(), subscription));
        cx.notify();
    });
    overlay.update(cx, |overlay, cx| overlay.focus(window, cx));
    window.refresh();
}

fn close_join(cx: &mut App) {
    let Some(service) = service(cx) else { return };
    service.update(cx, |this, cx| {
        this.join = None;
        cx.notify();
    });
    cx.refresh_windows();
}

/// The open join overlay, drawn over the workspace.
pub(crate) fn overlay(cx: &App) -> Option<AnyElement> {
    let service = service(cx)?;
    let (overlay, _) = service.read(cx).join.as_ref()?;
    Some(overlay.clone().into_any_element())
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
            .on_click(|_, _, cx| show_team(cx))
            .into_any_element(),
    )
}

impl LiveShare {
    pub(crate) fn state(&self) -> &State {
        &self.state
    }

    /// Bind as host, or (`link`) set out to join, on the background
    /// executor.
    fn begin(&mut self, root: PathBuf, project: WeakEntity<Project>, link: Option<String>, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        let role = if link.is_some() { Role::Guest } else { Role::Host };
        self.state = State::Starting { role, root: root.clone() };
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
            let _ = this.update(cx, |this, cx| this.began(generation, project, result, cx));
        })
        .detach();
    }

    fn began(
        &mut self,
        generation: u64,
        project: WeakEntity<Project>,
        result: anyhow::Result<(Arc<Identity>, Session)>,
        cx: &mut Context<Self>,
    ) {
        let current = generation == self.generation && matches!(self.state, State::Starting { .. });
        let (identity, session) = match result {
            Ok(started) => started,
            Err(err) => {
                if current {
                    let role = match self.state {
                        State::Starting { role, .. } => role,
                        _ => Role::Host,
                    };
                    let what = if role == Role::Host { "start" } else { "join" };
                    let reason = format!("Couldn't {what} Live Share: {err:#}");
                    self.state = State::Ended(reason.clone().into());
                    notify(NoticeLevel::Error, reason, cx);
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
        let State::Starting { root, .. } = std::mem::replace(&mut self.state, State::Off) else { return };
        let host = session.role() == Role::Host;
        let mut live = Live::new(session, generation, root, project, cx);
        listen(&live.session, generation, cx);
        if host {
            live.open_team();
            live.collect(cx);
            if let Some(link) = live.session.link() {
                cx.write_to_clipboard(ClipboardItem::new_string(link));
            }
            notify(NoticeLevel::Success, format!("Live Share started, link copied. {TEAMMATE_STEPS}"), cx);
        }
        self.state = State::On(Box::new(live));
        show_team(cx);
        cx.notify();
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
        if let State::On(mut live) = std::mem::replace(&mut self.state, State::Ended(reason.clone().into())) {
            live.close(cx);
        }
        notify(level, format!("Live Share: {reason}"), cx);
        cx.notify();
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

    fn project_event(&mut self, event: &ProjectEvent, cx: &mut Context<Self>) {
        let State::On(live) = &mut self.state else { return };
        match event {
            ProjectEvent::GitChanged | ProjectEvent::FilesChanged => live.collect(cx),
            ProjectEvent::Tick if live.last_collected.is_none_or(|at| at.elapsed() >= WORK_FALLBACK_POLL) => live.collect(cx),
            _ => {}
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
/// `work` snapshot.
fn listen(session: &Session, generation: u64, cx: &mut Context<LiveShare>) {
    let events = session.events();
    let (work_tx, work_rx) = smol::channel::unbounded::<(PeerId, serde_json::Value)>();
    cx.spawn(async move |this, cx| {
        while let Ok((from, payload)) = work_rx.recv().await {
            match cx.background_spawn(async move { serde_json::from_value::<TeamPayload>(payload) }).await {
                Ok(payload) => {
                    if this.update(cx, |this, cx| this.on_event(generation, Incoming::Payload(from, payload), cx)).is_err() {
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
                        let _ = work_tx.try_send((from, payload));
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

impl Live {
    fn new(session: Session, generation: u64, root: PathBuf, project: WeakEntity<Project>, cx: &mut Context<LiveShare>) -> Self {
        let subscription = project
            .upgrade()
            .map(|project| cx.subscribe(&project, |this: &mut LiveShare, _, event: &ProjectEvent, cx| this.project_event(event, cx)));
        let admitted = session.role() == Role::Host;
        let my_handle = handles::assign(&[(session.me().id.as_str(), session.me().name.as_str())]).remove(0);
        Live {
            session,
            generation,
            root,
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
            work_publisher: Arc::new(Mutex::new(work::WorkPublisher::seeded())),
            collecting: false,
            collect_again: false,
            last_collected: None,
            work_error: None,
            conflicts: Vec::new(),
            refreshing: false,
            seen_version: 0,
            reached: HashMap::new(),
            checked_at: None,
            checking: false,
            check_again: false,
            joined: Vec::new(),
            check_timer: None,
            _project: subscription,
        }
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
        if !self.admitted || self.persons.is_empty() {
            return Tone::Waiting;
        }
        let links: Vec<Option<&LinkState>> = self.persons.keys().map(|id| self.links.get(id)).collect();
        if links.iter().flatten().any(|link| !link.direct) {
            Tone::Relayed
        } else if links.iter().all(Option::is_some) {
            Tone::Direct
        } else {
            Tone::Waiting
        }
    }

    /// Everyone else in the session, by name.
    pub(crate) fn mates(&self) -> Vec<Mate> {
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
                    link: self.links.get(&person.id).copied(),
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
                    notify(NoticeLevel::Info, text, cx);
                }
            }
            ShareEvent::Link { peer, rtt_ms, direct } => {
                self.links.insert(peer.to_string(), LinkState { rtt_ms, direct });
            }
            ShareEvent::Payload { .. } | ShareEvent::Denied(_) | ShareEvent::Ended(_) => {}
        }
    }

    /// `id` is no longer in the session: off the team and the bus.
    fn forget(&mut self, id: &str) -> Option<PeerInfo> {
        let info = self.people.remove(id)?;
        self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).peer_left(id);
        self.persons.remove(id);
        self.links.remove(id);
        self.reached.remove(id);
        self.early_work.remove(id);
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
                team.set_work(&person.id, work);
            }
            self.persons.insert(person.id.clone(), person);
        }
    }

    fn on_payload(&mut self, from: &str, payload: TeamPayload, cx: &mut Context<LiveShare>) {
        match payload {
            TeamPayload::Work(work) => {
                if work.supports_delta {
                    self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                }
                match &self.team {
                    Some(team) if self.persons.contains_key(from) => team.set_work(from, work),
                    // Work goes on a stream of its own and can overtake the
                    // news of who sent it.
                    _ => store_early_work(&mut self.early_work, from, work),
                }
            }
            TeamPayload::WorkDelta(delta) => {
                self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                match &self.team {
                    Some(team) if self.persons.contains_key(from) => {
                        if let DeltaOutcome::Gap { expected_seq } = team.apply_work_delta(from, delta) {
                            self.session.send(Some(&PeerId::from(from)), work::work_resync_value(&WorkResyncRequest { expected_seq }));
                        }
                    }
                    _ => {
                        self.session.send(Some(&PeerId::from(from)), work::work_resync_value(&WorkResyncRequest { expected_seq: 0 }));
                    }
                }
            }
            TeamPayload::WorkResync(_) => {
                self.work_publisher.lock().unwrap_or_else(PoisonError::into_inner).mark_delta_capable(from);
                self.resend_work(Some(PeerId::from(from)), cx);
            }
            payload => {
                if matches!(payload, TeamPayload::IntentClaim(_) | TeamPayload::IntentRelease(_)) {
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
            return;
        }
        self.refreshing = true;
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
        let Some(window) = project_window(cx) else { return };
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
            notify(level, health::toast(&joined, both, self.conflicts.len()), cx);
            self.joined.clear();
        }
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
mod tests {
    use dove_agent::team::wire::RepoIdentity;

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

    #[test]
    fn early_work_keeps_newest_snapshot() {
        let mut early = HashMap::new();
        store_early_work(&mut early, "peer-a", snapshot(2, 2000, "v2"));
        store_early_work(&mut early, "peer-a", snapshot(1, 1000, "v1"));
        assert_eq!(early["peer-a"].head, "v2");

        store_early_work(&mut early, "peer-a", snapshot(3, 1500, "v3"));
        assert_eq!(early["peer-a"].head, "v3");
    }
}
