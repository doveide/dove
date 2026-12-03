//! Projects: several projects open in one window (frames 21023, 21594 and
//! 20644).
//!
//! A window's root view is a [`ProjectShell`]. It keeps one live
//! [`Workspace`] per open project — its dock layout, terminals, builds and
//! agent blocks — and draws the shown one; the others stay alive in the
//! background, so switching is instant and nothing they run stops. Agents
//! live in the app-wide [`AgentStore`] and keep running whichever project is
//! shown. The shell also owns what spans projects:
//!
//! - the project pills at the start of the top strip ([`pills`]), with their
//!   hover peek, and the toast when an agent in another project finishes or
//!   needs you;
//! - the Projects flight sheet, Ctrl+Shift+Space ([`sheet`]): open and recent
//!   projects with their live status, fuzzy search, open a folder, clone a
//!   repository;
//! - All projects (live) ([`dashboard`]): every project's agents, approvals,
//!   builds and tests at once.
//!
//! The shown workspace draws the pills, the sheet's input in its flight bar
//! and the sheet itself through [`strip_pills`], [`bar_input`] and
//! [`overlays`], so they sit in its layers (under the flight bar, over the
//! dock). [`PaneDeps`] always names the shown project, so panes and stores
//! that follow it follow switches.
//!
//! The open projects, the shown one and the recent ones are kept in
//! settings (`projects`) and restored on launch; each project's layout is
//! its own `layouts/` file as before.
//!
//! The last project closes too: the window then shows an empty workspace
//! ([`Workspace::blank`]: the top strip with `+`, Ctrl+K with what works
//! without a folder, the settings sheet) until a folder opens, and a main
//! window left that way opens with no project next launch.

pub(crate) mod avatar;
mod clone;
mod dashboard;
pub mod instance;
pub mod model;
mod pills;
mod sheet;
mod status;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::component::dock::ClosePanel;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub use model::ProjectsSettings;
use model::{DashboardView, OpenSet, RecentProject};
use status::{AgentState, ProjectStatus};
pub(crate) use status::git_dir;

use crate::{
    actions::{CloseWindow, CommandList, CommandPalette, FileFinder, OpenSettings, secondary},
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    chrome::confirm::Confirm,
    panes::{PaneDeps, build, tests as test_panes},
    project::{NoticeLevel, Project, ProjectEvent},
    settings::Settings,
    theme::{self, ThemeId},
    workspace::{self, Workspace, notify},
};

actions!(
    dove,
    [
        /// The Projects flight sheet: open and recent projects (Ctrl+Shift+Space).
        ProjectSwitcher,
        /// All projects (live): every open project's agents, builds and tests.
        AllProjects,
        /// Close the shown project (its blocks; its agents keep running).
        /// The last one too: the window is then left with no project.
        CloseProject,
        /// A new window with no project open.
        NewWindow,
        /// Show the Nth open project (Alt+N in the Projects sheet).
        ProjectSlot1,
        ProjectSlot2,
        ProjectSlot3,
        ProjectSlot4,
        ProjectSlot5,
        ProjectSlot6,
        ProjectSlot7,
        ProjectSlot8,
        ProjectSlot9,
    ]
);

/// How long a burst of store events waits before the statuses are read again.
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(120);
/// How often the statuses are read while agents work or a projects view is
/// open (ages and costs move without events).
const TICK: Duration = Duration::from_secs(1);
/// How long a cross-project toast stays.
const TOAST_LIFE: Duration = Duration::from_secs(7);

/// Bind the projects' keys. Call once at startup, after `actions::bind_keys`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("shift-space"), ProjectSwitcher, None),
        KeyBinding::new("alt-1", ProjectSlot1, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-2", ProjectSlot2, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-3", ProjectSlot3, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-4", ProjectSlot4, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-5", ProjectSlot5, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-6", ProjectSlot6, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-7", ProjectSlot7, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-8", ProjectSlot8, Some(sheet::KEY_CONTEXT)),
        KeyBinding::new("alt-9", ProjectSlot9, Some(sheet::KEY_CONTEXT)),
    ]);
}

/// Every window's shell, so a workspace can find the one it is shown in.
#[derive(Default)]
struct Shells(Vec<(AnyWindowHandle, WeakEntity<ProjectShell>)>);

impl Global for Shells {}

/// Set while a background project's workspace is built at launch: it must
/// not open the first run's welcome over a project nobody looks at.
struct BuildingInBackground;

impl Global for BuildingInBackground {}

/// Whether the workspace being built belongs to a project restored in the
/// background (see [`Workspace::new`]).
pub fn opening_in_background(cx: &App) -> bool {
    cx.has_global::<BuildingInBackground>()
}

fn shell_of(window: &Window, cx: &App) -> Option<Entity<ProjectShell>> {
    let handle = window.window_handle();
    cx.try_global::<Shells>()?
        .0
        .iter()
        .find(|(window, _)| *window == handle)
        .and_then(|(_, shell)| shell.upgrade())
}

/// The open project windows (not the desktop dock or another helper window).
/// Their roots are the UI kit's `Root`, so a downcast to [`ProjectShell`]
/// doesn't find them; the shells registry does.
pub fn project_windows(cx: &App) -> Vec<AnyWindowHandle> {
    let Some(shells) = cx.try_global::<Shells>() else {
        return Vec::new();
    };
    shells.0.iter().filter(|(_, shell)| shell.upgrade().is_some()).map(|(window, _)| *window).collect()
}

/// Whether `workspace` is the one its window shows (not a background
/// project, and not under All projects). True for a workspace no shell
/// knows of.
pub fn is_shown(workspace: EntityId, cx: &App) -> bool {
    let Some(shells) = cx.try_global::<Shells>() else {
        return true;
    };
    let mut known = false;
    for (_, shell) in &shells.0 {
        let Some(shell) = shell.upgrade() else { continue };
        let shell = shell.read(cx);
        if let Some(ix) = shell.index_of(workspace) {
            if ix == shell.set.active() && !shell.dashboard_shown {
                return true;
            }
            known = true;
        }
    }
    !known
}

/// The folders of every window's open projects (Flock flow triggers run for
/// these only).
pub fn open_roots(cx: &App) -> Vec<PathBuf> {
    let Some(shells) = cx.try_global::<Shells>() else {
        return cx.try_global::<PaneDeps>().map(|deps| vec![deps.project.read(cx).root().to_path_buf()]).unwrap_or_default();
    };
    let mut roots: Vec<PathBuf> = Vec::new();
    for (_, shell) in &shells.0 {
        let Some(shell) = shell.upgrade() else { continue };
        for root in shell.read(cx).set.roots() {
            if !roots.iter().any(|known| model::same_path(known, root)) {
                roots.push(root.clone());
            }
        }
    }
    roots
}

/// The project pills for the top strip of `window`.
pub fn strip_pills(window: &Window, cx: &App) -> Option<AnyElement> {
    let shell = shell_of(window, cx)?;
    Some(pills::render(&shell, cx))
}

/// The Projects sheet's input, for the flight bar while the sheet is open.
pub fn bar_input(window: &Window, cx: &App) -> Option<AnyElement> {
    let shell = shell_of(window, cx)?;
    let sheet = shell.read(cx).sheet.read(cx);
    sheet.is_open().then(|| sheet.input_element())
}

/// What the projects draw over the shown workspace: the sheet's scrim
/// (`under_bar`: under the flight bar), then (`!under_bar`) the sheet, the
/// pill peek and the toasts.
pub fn overlays(under_bar: bool, window: &Window, cx: &App) -> Vec<AnyElement> {
    let Some(shell) = shell_of(window, cx) else {
        return Vec::new();
    };
    if under_bar {
        return sheet::scrim(&shell.read(cx).sheet, cx).into_iter().collect();
    }
    let mut out = vec![sheet::placed(&shell.read(cx).sheet, cx)];
    out.extend(pills::peek(&shell, cx));
    out.extend(pills::toasts(&shell, cx));
    out
}

/// Open `path` as a project of the window (or show it when it is open).
pub fn open_project(path: PathBuf, window: &mut Window, cx: &mut App) {
    match shell_of(window, cx) {
        Some(shell) => shell.update(cx, |shell, cx| shell.open(path, window, cx)),
        None => {
            if let Some(workspace) = cx.try_global::<PaneDeps>().and_then(|deps| deps.workspace.upgrade()) {
                workspace.update(cx, |workspace, cx| workspace.switch_folder(path, window, cx));
            }
        }
    }
}

/// The open projects and the shown one at launch: the stored ones, the
/// folder given on the command line (`explicit`), and settings from before
/// projects existed migrated (once, the recent projects are seeded from the
/// layout files of the folders opened before).
pub fn launch_set(settings: &mut Settings, explicit: Option<PathBuf>, fallback: PathBuf) -> OpenSet {
    let now = status::now_secs();
    let last = settings.last_folder.clone();
    model::migrate(&mut settings.projects, last.as_deref(), now, || {
        let aliases = dove_remote::ssh_config::SshConfig::load_default().aliases();
        model::seed_from_layouts(
            &crate::settings::config_dir().join("layouts"),
            crate::settings::layout_path,
            |root| reachable(root, &aliases),
        )
    });
    let set = OpenSet::restore(&settings.projects, last.as_deref(), explicit, fallback, |root| {
        root.is_dir() || crate::remote::is_remote(root)
    });
    set.store(&mut settings.projects);
    if let Some(root) = set.active_root() {
        model::touch_recent(&mut settings.projects.recent, root, now);
        settings.last_folder = Some(root.to_path_buf());
    }
    set
}

/// Whether the folder `root` can still be opened: a local (or WSL) folder
/// that exists, or a folder on an SSH host still in `~/.ssh/config`
/// (`aliases`; reaching it would mean connecting).
fn reachable(root: &Path, aliases: &[String]) -> bool {
    match dove_remote::host::split_ssh_path(root) {
        Some((alias, _)) => aliases.iter().any(|known| known.eq_ignore_ascii_case(&alias)),
        None => root.is_dir(),
    }
}

/// Open a dove window on `set`. `persist`: the window whose projects are
/// restored on the next launch (the main one). `opened` runs with the new
/// window (the automation pipe); `extra` once the shown workspace exists
/// (the desktop dock). The window's root is the [`ProjectShell`].
pub fn open_window(
    set: OpenSet,
    persist: bool,
    window_size: Size<Pixels>,
    cx: &mut App,
    opened: impl FnOnce(&mut Window, &mut App) + 'static,
    extra: impl FnOnce(&mut Window, &Entity<Workspace>, &mut App) + 'static,
) -> anyhow::Result<AnyWindowHandle> {
    let material = Settings::load().material;
    let options = workspace::window_options(window_size, material, cx);
    let light_icon = theme::active_theme(cx) == ThemeId::Ivory;
    let (handle, _) = gpui_kit::open_window(options, cx, move |window, cx| {
        crate::win_icon::attach(window, light_icon);
        crate::first_run::theme_choice::follow_system(window);
        // Until the projects name it.
        window.set_window_title("dove");
        opened(window, cx);
        let shell = cx.new(|cx| ProjectShell::new(set, persist, window, cx));
        let shown = shell.read(cx).shown_workspace().clone();
        extra(window, &shown, cx);
        let focus = shown.focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        shell
    })?;
    Ok(handle)
}

/// One open project of a window.
struct OpenProject {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    _subscriptions: Vec<Subscription>,
}

/// An agent in another project finished or needs you.
struct Toast {
    root: PathBuf,
    session: WeakEntity<crate::agents::AgentSession>,
    title: SharedString,
    detail: SharedString,
    born: Instant,
}

/// A window's projects: one live workspace each, the one shown, and the
/// views that span them.
pub struct ProjectShell {
    weak: WeakEntity<Self>,
    set: OpenSet,
    projects: Vec<OpenProject>,
    /// The empty window's workspace, while no project is open (`projects`
    /// is empty).
    blank: Option<OpenProject>,
    /// Whether this window's projects are restored on the next launch.
    persist: bool,
    recent: Vec<RecentProject>,
    view: DashboardView,
    sheet: Entity<sheet::ProjectSheet>,
    dashboard: Entity<dashboard::Dashboard>,
    dashboard_shown: bool,
    /// The open projects in pill order, then the recent ones not open.
    statuses: Rc<[ProjectStatus]>,
    /// Each session's state at the last refresh, to see it change.
    agent_states: HashMap<EntityId, AgentState>,
    /// Finished agents not looked at, by project key.
    unseen: HashMap<String, usize>,
    toasts: Vec<Toast>,
    clones: Vec<clone::CloneJob>,
    peek: pills::PeekState,
    /// The pills' menu keeping the peek away (one menu is open at a time).
    menu_hold: crate::chrome::menu_hold::MenuHold,
    refresh_task: Option<Task<()>>,
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectShell {
    fn new(set: OpenSet, persist: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let stored = Settings::load().projects;
        // The shown project first, so the panes it restores find their
        // `PaneDeps`; the others are built behind it.
        let shown_ix = set.active();
        let mut built: Vec<Option<OpenProject>> = (0..set.len()).map(|_| None).collect();
        if let Some(root) = set.active_root() {
            built[shown_ix] = Some(Self::build(root.to_path_buf(), window, cx));
        }
        cx.set_global(BuildingInBackground);
        for (ix, root) in set.roots().iter().enumerate() {
            if ix != shown_ix {
                built[ix] = Some(Self::build(root.clone(), window, cx));
            }
        }
        cx.remove_global::<BuildingInBackground>();
        let projects: Vec<OpenProject> = built.into_iter().flatten().collect();
        // No project open: the empty window.
        let blank = set.is_empty().then(|| Self::build_blank(window, cx));

        let sheet = cx.new(|cx| sheet::ProjectSheet::new(weak.clone(), window, cx));
        let dashboard = cx.new(|cx| dashboard::Dashboard::new(weak.clone(), window, cx));
        let store = AgentStore::global(cx);
        let builds = build::builds(cx);
        let tests = test_panes::store(cx);
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, _: &AgentStoreEvent, cx| this.schedule_refresh(cx)),
            cx.observe(&builds, |this, _, cx| this.schedule_refresh(cx)),
            cx.observe(&tests, |this, _, cx| this.schedule_refresh(cx)),
            // `PaneDeps` names the shown project of the window in front.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.install_deps(cx);
                }
            }),
            cx.on_app_quit(|this, cx| {
                this.save(cx);
                async {}
            }),
            cx.on_release(|this, cx| {
                if cx.has_global::<Shells>() {
                    let id = this.weak.entity_id();
                    cx.global_mut::<Shells>().0.retain(|(_, shell)| shell.entity_id() != id);
                }
            }),
        ];
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |this, cx| {
                    let before = this.toasts.len();
                    this.toasts.retain(|toast| toast.born.elapsed() < TOAST_LIFE);
                    let watching = this.dashboard_shown || this.sheet.read(cx).is_open();
                    let running = this.statuses.iter().any(|status| status.running > 0);
                    // The sheet and All projects read "idle · 2m ago":
                    // redrawn every tick while shown.
                    if watching || before != this.toasts.len() {
                        this.refresh(cx);
                    } else if running {
                        this.refresh_changed(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let handle = window.window_handle();
        cx.default_global::<Shells>().0.push((handle, weak.clone()));
        let mut this = Self {
            weak,
            set,
            projects,
            blank,
            persist,
            recent: stored.recent,
            view: stored.view,
            sheet,
            dashboard,
            dashboard_shown: false,
            statuses: Rc::from([]),
            agent_states: HashMap::new(),
            unseen: HashMap::new(),
            toasts: Vec::new(),
            clones: Vec::new(),
            peek: pills::PeekState::default(),
            menu_hold: Default::default(),
            refresh_task: None,
            _tick: tick,
            _subscriptions: subscriptions,
        };
        this.install_deps(cx);
        // Each workspace read its own run targets as it was built; the run
        // pill and Build/Run follow the shown one.
        if let Some(root) = this.set.active_root() {
            build::load_targets(root.to_path_buf(), cx);
        }
        this.set_title(window, cx);
        this.refresh(cx);
        this.save(cx);
        this
    }

    /// A workspace for `root`, followed for its folder and git state.
    fn build(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> OpenProject {
        let workspace = cx.new(|cx| Workspace::new(root, window, cx));
        let project = workspace.read(cx).project().clone();
        let subscriptions = vec![
            cx.observe(&project, |this, _, cx| this.schedule_refresh(cx)),
            cx.subscribe_in(&project, window, |this, project, event: &ProjectEvent, window, cx| {
                // The host switcher moved the project to another folder.
                if matches!(event, ProjectEvent::RootChanged)
                    && let Some(ix) = this.projects.iter().position(|open| open.project == *project)
                {
                    let root = project.read(cx).root().to_path_buf();
                    this.set.set_root(ix, root);
                    this.set_title(window, cx);
                    this.save(cx);
                    this.refresh(cx);
                }
            }),
        ];
        OpenProject {
            workspace,
            project,
            _subscriptions: subscriptions,
        }
    }

    /// The empty window's workspace, shown while no project is open.
    fn build_blank(window: &mut Window, cx: &mut Context<Self>) -> OpenProject {
        let workspace = cx.new(|cx| Workspace::blank(window, cx));
        let project = workspace.read(cx).project().clone();
        OpenProject {
            workspace,
            project,
            _subscriptions: Vec::new(),
        }
    }

    fn index_of(&self, workspace: EntityId) -> Option<usize> {
        self.projects.iter().position(|open| open.workspace.entity_id() == workspace)
    }

    /// The shown project, or the empty window's workspace while none is
    /// open.
    fn current(&self) -> &OpenProject {
        self.projects
            .get(self.set.active())
            .or(self.blank.as_ref())
            .expect("a window shows a project or its empty workspace")
    }

    fn shown_workspace(&self) -> &Entity<Workspace> {
        &self.current().workspace
    }

    fn shown_project(&self) -> &Entity<Project> {
        &self.current().project
    }

    fn install_deps(&self, cx: &mut App) {
        cx.set_global(PaneDeps {
            project: self.shown_project().clone(),
            workspace: self.shown_workspace().downgrade(),
        });
    }

    fn set_title(&self, window: &mut Window, cx: &App) {
        if self.projects.is_empty() {
            window.set_window_title("dove");
            return;
        }
        let name = self.shown_project().read(cx).name();
        window.set_window_title(&format!("dove — {name}"));
    }

    /// Keep the open projects (main window, none open too) and the recent
    /// ones.
    fn save(&self, _: &App) {
        let mut stored = Settings::load();
        if self.persist {
            self.set.store(&mut stored.projects);
            if let Some(root) = self.set.active_root() {
                stored.last_folder = Some(root.to_path_buf());
            }
        }
        stored.projects.recent = merge_recent(&stored.projects.recent, &self.recent);
        stored.projects.view = self.view;
        if let Err(err) = stored.save() {
            log::warn!("could not save settings: {err:#}");
        }
    }

    fn touch(&mut self, root: &Path) {
        model::touch_recent(&mut self.recent, root, status::now_secs());
    }

    // Statuses.

    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        if self.refresh_task.is_some() {
            return;
        }
        self.refresh_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REFRESH_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                this.refresh_task = None;
                this.refresh_changed(cx);
            });
        }));
    }

    /// Read every project's status again, note agents that finished or
    /// started waiting on you in a project not shown, and redraw what shows
    /// them.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.read_statuses(cx);
        self.redraw_statuses(cx);
    }

    /// [`Self::refresh`], redrawing only when a status changed: what an
    /// agent's session, a build or a project reports, and the statuses read
    /// every second while an agent works or waits on you.
    fn refresh_changed(&mut self, cx: &mut Context<Self>) {
        if self.read_statuses(cx) {
            self.redraw_statuses(cx);
        }
    }

    /// Read every project's status again and note agents that finished or
    /// started waiting on you in a project not shown; whether a status
    /// changed.
    fn read_statuses(&mut self, cx: &mut Context<Self>) -> bool {
        let candidates = model::candidates(self.set.roots(), &self.recent);
        let sources: Vec<status::Source> = candidates
            .iter()
            .map(|(root, open, _)| status::Source {
                root,
                project: open.map(|ix| &self.projects[ix].project),
                open: *open,
                unseen: self.unseen.get(&key(root)).copied().unwrap_or(0),
            })
            .collect();
        let statuses = status::collect(&sources, cx);
        drop(sources);
        self.note_transitions(&statuses);
        // Unseen counts may have changed: they are part of the statuses.
        let statuses: Vec<ProjectStatus> = statuses
            .into_iter()
            .map(|mut status| {
                status.unseen = self.unseen.get(&key(&status.root)).copied().unwrap_or(0);
                status
            })
            .collect();
        let changed = *self.statuses != *statuses;
        self.statuses = Rc::from(statuses);
        changed
    }

    fn redraw_statuses(&mut self, cx: &mut Context<Self>) {
        self.shown_workspace().update(cx, |_, cx| cx.notify());
        self.sync_sheet(cx);
        if self.dashboard_shown {
            self.dashboard.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    /// Hand the sheet what it lists (it never reads the shell while the
    /// shell is being updated).
    fn sync_sheet(&mut self, cx: &mut Context<Self>) {
        let data = sheet::SheetData {
            statuses: self.statuses.clone(),
            shown: (!self.dashboard_shown && !self.projects.is_empty()).then(|| self.set.active()),
            clones: self.clones.iter().map(clone::CloneJob::view).collect(),
        };
        self.sheet.update(cx, |sheet, cx| sheet.set_data(data, cx));
    }

    fn note_transitions(&mut self, statuses: &[ProjectStatus]) {
        let shown = (!self.dashboard_shown)
            .then(|| self.set.active_root().map(Path::to_path_buf))
            .flatten();
        let mut seen = HashMap::with_capacity(self.agent_states.len());
        for status in statuses {
            let in_view = shown.as_deref().is_some_and(|root| model::same_path(root, &status.root));
            for agent in &status.agents {
                let id = agent.session.entity_id();
                seen.insert(id, agent.state);
                let Some(before) = self.agent_states.get(&id).copied() else {
                    continue;
                };
                if before == agent.state || in_view {
                    continue;
                }
                let ended = before.is_running() && matches!(agent.state, AgentState::Done | AgentState::Failed);
                let asks = agent.state == AgentState::NeedsYou;
                if ended {
                    *self.unseen.entry(key(&status.root)).or_default() += 1;
                }
                if ended || asks {
                    let verb = match agent.state {
                        AgentState::Done => "finished",
                        AgentState::Failed => "failed",
                        _ => "needs you",
                    };
                    let (files, added, removed) = agent.changes;
                    let detail = if asks {
                        agent.activity.clone()
                    } else if files > 0 {
                        SharedString::from(format!("{} · +{added} −{removed}", agent.name))
                    } else {
                        agent.name.clone()
                    };
                    self.toasts.retain(|toast| toast.session.entity_id() != id);
                    self.toasts.push(Toast {
                        root: status.root.clone(),
                        session: agent.session.downgrade(),
                        title: format!("{} · {} {verb}", status.name, agent.info.name).into(),
                        detail,
                        born: Instant::now(),
                    });
                }
            }
        }
        self.agent_states = seen;
    }

    // Switching, opening and closing.

    /// Show open project `ix` (leaving All projects).
    pub fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.projects.len() || (ix == self.set.active() && !self.dashboard_shown) {
            return;
        }
        self.shown_workspace()
            .clone()
            .update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        self.set.activate(ix);
        self.shown(window, cx);
    }

    /// The shown project changed, or All projects gave way to it: bring it
    /// up to date and give it focus.
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dashboard_shown = false;
        self.peek = pills::PeekState::default();
        let Some(root) = self.set.active_root().map(Path::to_path_buf) else {
            return;
        };
        self.unseen.remove(&key(&root));
        self.toasts.retain(|toast| !model::same_path(&toast.root, &root));
        self.touch(&root);
        self.install_deps(cx);
        self.shown_workspace()
            .clone()
            .update(cx, |workspace, cx| workspace.activate(window, cx));
        self.set_title(window, cx);
        self.save(cx);
        self.refresh(cx);
    }

    /// Open `path` as a project and show it, or show it when it is open.
    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let root = if crate::remote::is_remote(&path) {
            path
        } else {
            let path = if path.is_file() {
                path.parent().map(Path::to_path_buf).unwrap_or(path)
            } else {
                path
            };
            if !path.is_dir() {
                notify(window, cx, NoticeLevel::Error, format!("{} is not a folder", path.display()));
                return;
            }
            workspace::dunce_canonical(&path)
        };
        if let Some(ix) = self.set.position(&root) {
            self.activate(ix, window, cx);
            return;
        }
        self.shown_workspace()
            .clone()
            .update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        let open = Self::build(root.clone(), window, cx);
        self.projects.push(open);
        self.set.open(root);
        // The empty window gives way to its first project.
        self.blank = None;
        self.shown(window, cx);
    }

    /// Close open project `ix`: its blocks go (its layout is saved); its
    /// agents keep running. Closing the last one leaves the window with no
    /// project; while agents work in it, it asks first and stops them.
    pub fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.projects.len() {
            return;
        }
        if self.projects.len() == 1 {
            let root = self.set.roots()[ix].clone();
            let running = running_agents(&root, cx);
            if !running.is_empty() {
                self.confirm_close_last(root, running, window, cx);
                return;
            }
        }
        self.close_now(ix, window, cx);
    }

    /// The last project has agents at work: Stop and Close stops them,
    /// then closes it.
    fn confirm_close_last(
        &mut self,
        root: PathBuf,
        running: Vec<Entity<AgentSession>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = self.shown_project().read(cx).name();
        let (title, detail) = match running.as_slice() {
            [one] => (
                format!("Stop {} and close {name}?", one.read(cx).info().name),
                "It is still working. With no project open, nothing in this window shows it.",
            ),
            many => (
                format!("Stop {} agents and close {name}?", many.len()),
                "They are still working. With no project open, nothing in this window shows them.",
            ),
        };
        let answer = Confirm::new(title)
            .detail(detail)
            .danger("Stop and Close")
            .cancel("Cancel")
            .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Some(0) {
                return;
            }
            let _ = this.update_in(cx, |this, window, cx| {
                for session in &running {
                    session.update(cx, |session, cx| session.cancel(cx));
                }
                if let Some(ix) = this.set.position(&root) {
                    this.close_now(ix, window, cx);
                }
            });
        })
        .detach();
    }

    fn close_now(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closing_shown = ix == self.set.active();
        let closed = self.projects.remove(ix);
        self.set.close(ix);
        closed
            .workspace
            .update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        drop(closed);
        if self.projects.is_empty() {
            // No project left: the empty window.
            self.dashboard_shown = false;
            self.peek = pills::PeekState::default();
            self.blank = Some(Self::build_blank(window, cx));
            self.install_deps(cx);
            self.shown_workspace()
                .clone()
                .update(cx, |workspace, cx| workspace.activate(window, cx));
            self.set_title(window, cx);
            self.save(cx);
            self.refresh(cx);
        } else if closing_shown && !self.dashboard_shown {
            self.shown(window, cx);
        } else {
            self.install_deps(cx);
            if let Some(root) = self.set.active_root() {
                build::load_targets(root.to_path_buf(), cx);
            }
            self.set_title(window, cx);
            self.peek = pills::PeekState::default();
            self.save(cx);
            self.refresh(cx);
        }
    }

    /// Open `root` in a window of its own (taking it out of this one when
    /// it is open here).
    pub fn open_in_new_window(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.set.position(&root) {
            if self.projects.len() == 1 {
                notify(window, cx, NoticeLevel::Info, "This is the window's only project");
                return;
            }
            self.close(ix, window, cx);
        }
        let size = window.bounds().size;
        cx.defer(move |cx| {
            if let Err(err) = open_window(OpenSet::new(root), false, size, cx, |_, _| {}, |_, _, _| {}) {
                log::error!("could not open a window: {err:#}");
            }
        });
    }

    /// A new window with no project open.
    fn new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let size = window.bounds().size;
        cx.defer(move |cx| {
            if let Err(err) = open_window(OpenSet::empty(), false, size, cx, |_, _| {}, |_, _, _| {}) {
                log::error!("could not open a window: {err:#}");
            }
        });
    }

    /// Ask for a folder and open it as a project.
    pub fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.open(path, window, cx));
        })
        .detach();
    }

    /// Take `root` out of the recent projects.
    pub fn forget(&mut self, root: &Path, cx: &mut Context<Self>) {
        if model::forget_recent(&mut self.recent, root) {
            let mut stored = Settings::load();
            model::forget_recent(&mut stored.projects.recent, root);
            stored.projects.recent = merge_recent(&stored.projects.recent, &self.recent);
            if let Err(err) = stored.save() {
                log::warn!("could not save settings: {err:#}");
            }
            self.refresh(cx);
        }
    }

    // The projects views.

    /// Ctrl+Shift+Space: open the Projects sheet, or close it.
    pub fn toggle_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sheet.read(cx).is_open() {
            self.sheet.update(cx, |sheet, cx| sheet.close(window, cx));
            return;
        }
        if !self.dashboard_shown {
            self.shown_workspace()
                .clone()
                .update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        }
        self.refresh(cx);
        self.sheet.update(cx, |sheet, cx| sheet.open(window, cx));
    }

    /// Show All projects, or go back to the shown project.
    pub fn toggle_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard_shown {
            let ix = self.set.active();
            self.activate(ix, window, cx);
            return;
        }
        self.show_dashboard(window, cx);
    }

    pub fn show_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Nothing to show live with no project open.
        if self.projects.is_empty() {
            return;
        }
        self.sheet.update(cx, |sheet, cx| sheet.close(window, cx));
        self.shown_workspace()
            .clone()
            .update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        self.dashboard_shown = true;
        self.peek = pills::PeekState::default();
        self.refresh(cx);
        let focus = self.dashboard.focus_handle(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    pub fn set_view(&mut self, view: DashboardView, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.save(cx);
            cx.notify();
            self.dashboard.update(cx, |_, cx| cx.notify());
        }
    }

    /// Run `action` in the shown project once it draws (from All projects,
    /// whose own views don't take workspace actions).
    fn run_in_project(&mut self, action: Box<dyn Action>, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.set.active();
        self.activate(ix, window, cx);
        window.on_next_frame(move |window, cx| window.dispatch_action(action, cx));
    }

    /// Clone `url` into a folder the user picks, then open it.
    pub fn clone_repository(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = model::repo_name(&url) else {
            notify(window, cx, NoticeLevel::Error, format!("Can't tell the repository's name from {url}"));
            return;
        };
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Clone {name} into").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(parent) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                let dest = parent.join(&name);
                if dest.exists() && std::fs::read_dir(&dest).is_ok_and(|mut entries| entries.next().is_some()) {
                    notify(window, cx, NoticeLevel::Error, format!("{} already exists and isn't empty", dest.display()));
                    return;
                }
                let job = clone::CloneJob::start(url, dest, window, cx);
                this.clones.push(job);
                cx.notify();
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// A clone ended: open it, or say why it failed.
    fn clone_finished(&mut self, id: u64, result: Result<PathBuf, String>, window: &mut Window, cx: &mut Context<Self>) {
        self.clones.retain(|job| job.id != id);
        match result {
            Ok(dest) => {
                notify(window, cx, NoticeLevel::Success, format!("Cloned into {}", dest.display()));
                self.open(dest, window, cx);
            }
            Err(error) => notify(window, cx, NoticeLevel::Error, error),
        }
        self.refresh(cx);
    }

    fn slot(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if slot < self.projects.len() {
            self.sheet.update(cx, |sheet, cx| sheet.close(window, cx));
            self.activate(slot, window, cx);
        }
    }
}

/// The agent sessions at work in `root`: a turn running, or waiting on you.
fn running_agents(root: &Path, cx: &App) -> Vec<Entity<AgentSession>> {
    AgentStore::read_global(cx)
        .sessions()
        .iter()
        .filter(|session| {
            let session = session.read(cx);
            model::contains(root, session.cwd()) && AgentState::of(session).is_running()
        })
        .cloned()
        .collect()
}

/// How settings key a project.
fn key(root: &Path) -> String {
    crate::settings::project_key(root)
}

/// The recent projects of this window over those stored (another window's
/// may be newer): newest first, without repeats.
fn merge_recent(stored: &[RecentProject], ours: &[RecentProject]) -> Vec<RecentProject> {
    let mut all: Vec<RecentProject> = ours.iter().chain(stored).cloned().collect();
    all.sort_by_key(|project| std::cmp::Reverse(project.opened));
    let mut out: Vec<RecentProject> = Vec::with_capacity(all.len());
    for project in all {
        if !out.iter().any(|kept| model::same_path(&kept.path, &project.path)) {
            out.push(project);
        }
    }
    out.truncate(model::MAX_RECENT);
    out
}

impl Render for ProjectShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown: AnyElement = if self.dashboard_shown {
            self.dashboard.clone().into_any_element()
        } else {
            self.shown_workspace().clone().into_any_element()
        };
        div()
            .id("dove-projects")
            .relative()
            .size_full()
            .on_action(cx.listener(|this, _: &ProjectSwitcher, window, cx| this.toggle_sheet(window, cx)))
            .on_action(cx.listener(|this, _: &AllProjects, window, cx| this.toggle_dashboard(window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| this.new_window(window, cx)))
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            // Close reaches the window only when no pane group took it: no
            // pane has focus. With no pane left, Cmd+W closes the window on
            // macOS, as in other Mac apps.
            .on_action(cx.listener(|this, _: &ClosePanel, window, cx| {
                if cfg!(target_os = "macos") && !this.shown_workspace().read(cx).has_panes(cx) {
                    window.remove_window();
                }
            }))
            .on_action(cx.listener(|this, _: &CloseProject, window, cx| {
                let ix = this.set.active();
                this.close(ix, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ProjectSlot1, window, cx| this.slot(0, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot2, window, cx| this.slot(1, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot3, window, cx| this.slot(2, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot4, window, cx| this.slot(3, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot5, window, cx| this.slot(4, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot6, window, cx| this.slot(5, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot7, window, cx| this.slot(6, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot8, window, cx| this.slot(7, window, cx)))
            .on_action(cx.listener(|this, _: &ProjectSlot9, window, cx| this.slot(8, window, cx)))
            // All projects has no palette or settings of its own: they open
            // over the shown project.
            .when(self.dashboard_shown, |el| {
                el.on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                    this.run_in_project(Box::new(CommandPalette), window, cx)
                }))
                .on_action(cx.listener(|this, _: &CommandList, window, cx| {
                    this.run_in_project(Box::new(CommandList), window, cx)
                }))
                .on_action(cx.listener(|this, _: &FileFinder, window, cx| {
                    this.run_in_project(Box::new(FileFinder), window, cx)
                }))
                .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                    this.run_in_project(Box::new(OpenSettings), window, cx)
                }))
            })
            .child(shown)
    }
}
