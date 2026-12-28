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
//! - the toast when an agent in another project finishes or needs you, and
//!   how a clone comes along ([`toasts`]);
//! - the project picker under the top bar's project chip, Ctrl+Shift+Space
//!   ([`picker`]): open and recent projects with what their agents need,
//!   search, open a folder, clone a repository, a new window;
//! - All projects (live) ([`dashboard`]): every project's agents, approvals,
//!   builds and tests at once.
//!
//! The shown workspace draws the picker among its shell popups, and the
//! toasts through [`overlays`], so they sit in its layers.
//! [`PaneDeps`] always names the shown project, so panes and stores that
//! follow it follow switches.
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
mod clone_dialog;
pub(crate) mod close_agents;
mod dashboard;
pub mod instance;
pub mod model;
mod new_project;
pub(crate) mod ownership;
pub(crate) mod picker;
pub(crate) mod start;
pub(crate) mod status;
mod toasts;
pub(crate) mod ui;
pub(crate) mod unopened;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::component::dock::ClosePanel;
use gpui_kit::*;

pub use model::ProjectsSettings;
use model::{DashboardView, OpenSet, RecentProject};
pub(crate) use status::git_dir;
use status::{AgentState, ProjectStatus};

use crate::{
    actions::ShowFirstRun,
    first_run::{BringDialog, BringEvent, FirstRun, FirstRunEvent},
    theme::{tokens, with_alpha},
};
use crate::{
    actions::{CloseWindow, secondary},
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    chrome::confirm::Confirm,
    panes::{PaneDeps, build, file::FilePanel, tests as test_panes},
    project::{NoticeLevel, Project, ProjectEvent},
    settings::state::{self, AppState},
    tasks, theme,
    workspace::{self, Workspace, notify},
};
use clone_dialog::{CloneDialog, CloneDialogEvent};
use close_agents::{CloseAgentsDialog, CloseAgentsEvent, Closing, OnClose, Working};
use new_project::{NewProjectDialog, NewProjectEvent};
use start::{StartEvent, StartScreen};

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
        /// Close the dialog the window shows (Clone from GitHub, New
        /// project, Bring my settings).
        CloseDialog,
        /// New project: a name, a place and a starter (Ctrl+Alt+N).
        NewProject,
        /// Clone from GitHub: a link, then the clone's progress.
        CloneFromGitHub,
        /// Show the Nth open project (Alt+N in the project picker).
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
        KeyBinding::new(secondary!("alt-n"), NewProject, None),
        KeyBinding::new("alt-1", ProjectSlot1, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-2", ProjectSlot2, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-3", ProjectSlot3, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-4", ProjectSlot4, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-5", ProjectSlot5, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-6", ProjectSlot6, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-7", ProjectSlot7, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-8", ProjectSlot8, Some(picker::KEY_CONTEXT)),
        KeyBinding::new("alt-9", ProjectSlot9, Some(picker::KEY_CONTEXT)),
    ]);
}

/// Every window's shell, so a workspace can find the one it is shown in.
#[derive(Default)]
struct Shells(Vec<(AnyWindowHandle, WeakEntity<ProjectShell>)>);

impl Global for Shells {}

fn shell_of(window: &Window, cx: &App) -> Option<Entity<ProjectShell>> {
    let handle = window.window_handle();
    cx.try_global::<Shells>()?.0.iter().find(|(window, _)| *window == handle).and_then(|(_, shell)| shell.upgrade())
}

/// Whether `window` names its shown project in `PaneDeps`
/// ([`model::takes_deps`]).
fn in_front(window: &Window, cx: &App) -> bool {
    model::takes_deps(window.is_window_active(), cx.active_window(), window.window_handle())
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

/// The project window where `path` (a folder, or a file in it) is open.
fn window_holding(path: &Path, cx: &App) -> Option<AnyWindowHandle> {
    // The folder `ProjectShell::open` would open.
    let root = project_root(if path.is_file() { path.parent().unwrap_or(path) } else { path });
    cx.try_global::<Shells>()?.0.iter().find_map(|(handle, shell)| shell.upgrade()?.read(cx).set.position(&root).map(|_| *handle))
}

/// How a project at `path` is opened, kept and compared: the folder itself,
/// not a symlink to it (`/tmp/x` and `/private/tmp/x` are one project); a
/// remote folder as it is spelled.
fn project_root(path: &Path) -> PathBuf {
    if crate::remote::is_remote(path) { path.to_path_buf() } else { workspace::dunce_canonical(path) }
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

/// The project window `workspace` is open in, shown or not.
pub fn window_of(workspace: EntityId, cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<Shells>()?.0.iter().find_map(|(handle, shell)| shell.upgrade()?.read(cx).index_of(workspace).map(|_| *handle))
}

/// The folder of the project `window` shows (the empty window's project
/// with none open): the project of whatever is done in that window (a
/// task its composer starts), in front or not. `None` for a window that is
/// no project window.
pub fn window_root(window: &Window, cx: &App) -> Option<PathBuf> {
    let shell = shell_of(window, cx)?;
    Some(shell.read(cx).current().project.read(cx).root().to_path_buf())
}

/// The folders of every project open in `window`.
pub fn window_roots(window: &Window, cx: &App) -> Vec<PathBuf> {
    let Some(shell) = shell_of(window, cx) else {
        return Vec::new();
    };
    shell.read(cx).set.roots().to_vec()
}

/// The workspace `window` shows (the empty window's with no project
/// open); `None` for a window that is no project window.
pub fn window_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    Some(shell_of(window, cx)?.read(cx).shown_workspace().clone())
}

/// The agents' close question open over `window`, for the automation's
/// `state.confirm` (a confirm card's shape); `None` when none is.
#[cfg(automation)]
pub fn automation_confirm(window: &Window, cx: &App) -> Option<serde_json::Value> {
    match &shell_of(window, cx)?.read(cx).modal {
        Some((Modal::CloseAgents(dialog), _)) => Some(dialog.read(cx).automation_state()),
        _ => None,
    }
}

/// The project window in front: the one whose shown project `PaneDeps`
/// names (the window last worked in, while dove is behind another app
/// too).
pub fn front_window(cx: &App) -> Option<AnyWindowHandle> {
    let workspace = cx.try_global::<PaneDeps>()?.workspace.entity_id();
    window_of(workspace, cx)
}

/// [`project_windows`], each with the folder of the project it shows
/// (`None`: the empty window).
pub fn shown_roots(cx: &App) -> Vec<(AnyWindowHandle, Option<PathBuf>)> {
    let Some(shells) = cx.try_global::<Shells>() else {
        return Vec::new();
    };
    shells
        .0
        .iter()
        .filter_map(|(window, shell)| Some((*window, shell.upgrade()?.read(cx).set.active_root().map(Path::to_path_buf))))
        .collect()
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
        let shell = shell.read(cx);
        for root in shell.set.roots() {
            if !roots.iter().any(|known| dove_os::paths::same_path(known, root)) {
                roots.push(root.clone());
            }
        }
    }
    roots
}

/// Another hydrated [`Project`] entity open in any project window that
/// satisfies `matches` (excluding `except`, if given).
pub(crate) fn find_hydrated_project(
    except: Option<EntityId>,
    mut matches: impl FnMut(&Project) -> bool,
    cx: &App,
) -> Option<Entity<Project>> {
    let shells = cx.try_global::<Shells>()?;
    for (_, shell) in &shells.0 {
        let Some(shell) = shell.upgrade() else { continue };
        for open in shell.read(cx).projects.iter().flatten() {
            if except.is_some_and(|id| open.project.entity_id() == id) {
                continue;
            }
            if matches(open.project.read(cx)) {
                return Some(open.project.clone());
            }
        }
    }
    None
}

/// What the projects draw over the shown workspace: the toasts (nothing
/// `under_bar`).
pub fn overlays(under_bar: bool, window: &Window, cx: &App) -> Vec<AnyElement> {
    let Some(shell) = shell_of(window, cx) else {
        return Vec::new();
    };
    if under_bar {
        return Vec::new();
    }
    toasts::toasts(&shell, cx).into_iter().collect()
}

/// The shell showing `workspace` as its current one (its shown project, or
/// its empty workspace).
fn shell_showing(workspace: EntityId, cx: &App) -> Option<Entity<ProjectShell>> {
    cx.try_global::<Shells>()?
        .0
        .iter()
        .filter_map(|(_, shell)| shell.upgrade())
        .find(|shell| shell.read(cx).current().workspace.entity_id() == workspace)
}

/// What the window shows in `workspace`'s place, when not its views: the
/// first launch, or with no project open (or All projects picked) the
/// start screen. With no project open, Settings (`settings`: the empty
/// workspace shows it) takes the start screen's place until it is left.
pub fn canvas(workspace: EntityId, settings: bool, cx: &App) -> Option<AnyElement> {
    let shell = shell_showing(workspace, cx)?;
    let shell = shell.read(cx);
    if shell.dashboard_shown {
        return Some(shell.dashboard.clone().into_any_element());
    }
    if let Some((first_run, _)) = &shell.first_run {
        return Some(first_run.clone().into_any_element());
    }
    ((shell.projects.is_empty() && !settings) || shell.start_shown).then(|| shell.start.clone().into_any_element())
}

/// `workspace` opened Settings: All projects' start screen, when it shows
/// over it, gives way (with no project open, [`canvas`] already does).
pub fn settings_opened(workspace: EntityId, cx: &mut App) {
    leave_start(workspace, cx);
}

pub(crate) fn dashboard_shown(workspace: EntityId, cx: &App) -> bool {
    shell_showing(workspace, cx).is_some_and(|shell| shell.read(cx).dashboard_shown)
}

/// Escape goes back to the project after the workspace's key handler has returned.
pub(crate) fn back_from_dashboard(window: &mut Window, cx: &mut App) {
    let Some(shell) = shell_of(window, cx) else { return };
    window.defer(cx, move |window, cx| {
        shell.update(cx, |shell, cx| {
            if shell.dashboard_shown {
                shell.toggle_dashboard(window, cx);
            }
        });
    });
}

/// A project view or its settings replaces the start screen or dashboard.
pub fn leave_start(workspace: EntityId, cx: &mut App) {
    // Later: the shell may be the one that asked the workspace, and can't
    // be read while it does.
    cx.defer(move |cx| {
        let Some(shell) = shell_showing(workspace, cx) else {
            return;
        };
        shell.update(cx, |shell, cx| {
            let dashboard = std::mem::take(&mut shell.dashboard_shown);
            let start = std::mem::take(&mut shell.start_shown);
            if dashboard || start {
                shell.redraw_bars(cx);
            }
        })
    });
}

/// What the bars show over `workspace` while the first launch or the start
/// screen is up.
pub struct BarState {
    /// The first launch's project, named on the project chip.
    pub project: Option<SharedString>,
    /// The four views can't be used yet.
    pub views_off: bool,
    /// The status bar's words ("No project open", "Cloning dove · 62%").
    pub note: Option<SharedString>,
}

pub fn bar_state(workspace: EntityId, cx: &App) -> Option<BarState> {
    let shell = shell_showing(workspace, cx)?;
    let shell = shell.read(cx);
    let first_run = shell.first_run.as_ref().map(|(first_run, _)| first_run.read(cx));
    let blank = shell.projects.is_empty();
    if first_run.is_none() && !blank {
        return None;
    }
    let project = first_run.and_then(|first_run| first_run.pending()).map(|pending| SharedString::from(start::name_of(&pending.root)));
    let note = first_run.and_then(|first_run| first_run.status_note(cx)).or_else(|| {
        shell
            .clones
            .first()
            .map(|job| format!("Cloning {} in the background · {}%", job.name, job.lines().1))
            .or_else(|| blank.then(|| "No project open".to_string()))
    });
    Some(BarState { project, views_off: true, note: note.map(SharedString::from) })
}

/// The project chip of a project named `name`: its name, letter and tile.
pub fn chip(name: SharedString, cx: &App) -> (SharedString, SharedString, Hsla) {
    let t = tokens(cx);
    let letter: SharedString = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into();
    let color = t.avatars[model::hue(&name, t.avatars.len())];
    (name, letter, color)
}

/// What the clone `id` shows: its title, phase, percent, sizes and time
/// left.
pub fn clone_lines(id: u64, cx: &App) -> Option<(SharedString, &'static str, u32, Option<String>, Option<String>)> {
    cx.try_global::<Shells>()?.0.iter().filter_map(|(_, shell)| shell.upgrade()).find_map(|shell| {
        let job = shell.read(cx).clones.iter().find(|job| job.id == id)?;
        let (phase, percent, amounts, left) = job.lines();
        Some((job.title.clone(), phase, percent, amounts, left))
    })
}

/// A dialog the window shows over its content. The shell holds it with
/// the subscription to its events (dropping that unsubscribes).
enum Modal {
    Clone(Entity<CloneDialog>),
    NewProject(Entity<NewProjectDialog>),
    Bring(Entity<BringDialog>),
    CloseAgents(Entity<CloseAgentsDialog>),
}

/// Set in a dove run apart from the running one (`--new-instance`, the
/// automation harness): it leaves the open projects, the recent and pinned
/// ones and All projects' view in settings as the running dove keeps them.
pub struct Isolated;

impl Global for Isolated {}

/// Each window's projects as it last saved them, by its shell, in the
/// order the windows first saved: what a save keeps of the other windows.
#[derive(Default)]
struct WindowSets(Vec<(EntityId, bool, model::WindowProjects)>);

impl Global for WindowSets {}

/// What a save keeps of the windows in `sets` (by any key, each with
/// whether it is the main window): every other window with a project open.
fn windows_to_keep<K>(sets: &[(K, bool, model::WindowProjects)]) -> Vec<model::WindowProjects> {
    sets.iter().filter(|(_, main, window)| !main && !window.open.is_empty()).map(|(.., window)| window.clone()).collect()
}

/// Window `id` closed: it is in no later save.
fn forget_window<K: PartialEq>(sets: &mut Vec<(K, bool, model::WindowProjects)>, id: &K) {
    sets.retain(|(known, ..)| known != id);
}

/// The other windows open at the last quit, each opened again on its
/// projects, `window_size` each (the main window's projects come back with
/// it). A project gone, or open in a window already, isn't opened again; a
/// window with none left isn't either.
pub fn restore_windows(window_size: Size<Pixels>, cx: &mut App) {
    if cx.has_global::<Isolated>() {
        return;
    }
    let mut stored = state::read(|stored| stored.projects.clone());
    model::canonicalize(&mut stored, project_root);
    let mut taken = open_roots(cx);
    for kept in &stored.windows {
        let set = OpenSet::of_window(kept, &taken, |root| root.is_dir() || crate::remote::is_remote(root));
        if set.is_empty() {
            continue;
        }
        taken.extend(set.roots().iter().cloned());
        if let Err(err) = open_window(set, false, window_size, cx, |_, _| {}, |_, _, _| {}) {
            log::warn!("could not open a window again: {err:#}");
        }
    }
}

/// Agents paused by closing their project's window (or the project), by
/// project: they go on when it opens again.
#[derive(Default)]
struct PausedOnClose(Vec<(PathBuf, WeakEntity<AgentSession>)>);

impl Global for PausedOnClose {}

/// A toast at the bottom of the window.
enum Notice {
    /// "Removed sp-site from recent. The folder is still there." and Undo.
    Removed { removed: model::Removed, born: Instant },
    /// The folder is open in another window: Stay here or Switch to it.
    OpenElsewhere { root: PathBuf, window: AnyWindowHandle },
}

/// How long "Removed from recent" offers Undo.
const UNDO_LIFE: Duration = Duration::from_secs(8);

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

/// Reveal a project, then open content in its live workspace (possibly in another
/// window). A missing folder never falls back to the currently shown project.
pub(crate) fn open_project_content(
    root: PathBuf,
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let Some(shell) = shell_of(window, cx) else { return };
    window.defer(cx, move |window, cx| {
        shell.update(cx, |shell, cx| shell.open_content(root, window, cx, run));
    });
}

/// Run a window-local operation (including with no project open), independent
/// of which window last installed the global pane dependencies.
pub(crate) fn with_shown_workspace(
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let Some(shell) = shell_of(window, cx) else { return };
    window.defer(cx, move |window, cx| {
        let workspace = shell.update(cx, |shell, cx| {
            if shell.dashboard_shown {
                shell.activate(shell.set.active(), window, cx);
            }
            shell.shown_workspace().clone()
        });
        workspace.update(cx, |workspace, cx| run(workspace, window, cx));
    });
}

/// The open projects and the shown one at launch: the stored ones, the
/// folder given on the command line (`explicit`), and settings from before
/// projects existed migrated (once, the recent projects are seeded from the
/// layout files of the folders opened before). The very first launch opens
/// no project (the first launch picks one) unless one is given.
pub fn launch_set(state: &mut AppState, explicit: Option<PathBuf>, fallback: PathBuf) -> OpenSet {
    if !state.first_run_done && explicit.is_none() {
        return OpenSet::empty();
    }
    let now = status::now_secs();
    let last = state.last_folder.as_deref().map(project_root);
    model::migrate(&mut state.projects, last.as_deref(), now, || {
        let aliases = dove_remote::ssh_config::SshConfig::load_default().aliases();
        model::seed_from_layouts(&crate::settings::config_dir().join("layouts"), crate::settings::layout_path, |root| {
            reachable(root, &aliases)
        })
    });
    // Settings may name a folder through a symlink (written by hand, seeded
    // from a layout, kept by an older dove).
    model::canonicalize(&mut state.projects, project_root);
    let set = OpenSet::restore(&on_open(&state.projects, last.as_deref()), last.as_deref(), explicit, fallback, |root| {
        root.is_dir() || crate::remote::is_remote(root)
    });
    set.store(&mut state.projects);
    if let Some(root) = set.active_root() {
        model::touch_recent(&mut state.projects.recent, root, now);
        state.last_folder = Some(root.to_path_buf());
    }
    set
}

/// The stored projects as Settings › General › "When Dove opens" asks for
/// them: every one ("reopen"), only the one shown last ("last"), or none.
fn on_open(stored: &ProjectsSettings, last_folder: Option<&Path>) -> ProjectsSettings {
    let choice: String = crate::settings::store::get(crate::pages::settings::general::ON_OPEN, None);
    match choice.as_str() {
        "none" => ProjectsSettings { open: Vec::new(), active: None, none_open: true, ..stored.clone() },
        "last" => {
            let shown = stored.active.clone().or_else(|| last_folder.map(Path::to_path_buf));
            ProjectsSettings { open: shown.iter().cloned().collect(), active: shown, ..stored.clone() }
        }
        _ => stored.clone(),
    }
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
    let options = workspace::window_options(window_size, cx);
    let light_icon = theme::active_theme(cx).is_light();
    let (handle, _) = gpui_kit::open_window(options, cx, move |window, cx| {
        crate::win_icon::attach(window, light_icon);
        crate::first_run::theme_choice::follow_system(window);
        // Until the projects name it.
        window.set_window_title("dove");
        opened(window, cx);
        // Coming back from System Settings, macOS's permissions are checked again.
        crate::system_permissions::Permissions::attach(window, cx);
        let shell = cx.new(|cx| ProjectShell::new(set, persist, window, cx));
        let shown = shell.read(cx).shown_workspace().clone();
        extra(window, &shown, cx);
        let focus = shown.focus_handle(cx);
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        shell
    })?;
    // Whatever opened it (a later launch, the Dock, the tray), Dove is out
    // of the tray: the next last-window close decides afresh.
    crate::notify::tray::hide(cx);
    Ok(handle)
}

/// Maximum number of hydrated project workspaces kept resident in a window
/// (the shown project plus the 2 most-recently-used background projects).
/// Older clean background projects save their layouts and dehydrate so their
/// editors, dock trees, and watchers do not accumulate indefinitely in RAM.
const MAX_HYDRATED_PROJECTS: usize = 3;

/// One open project of a window.
struct OpenProject {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    last_shown: Instant,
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

/// A window's projects: one slot per open project (hydrated lazily on first
/// activation so inactive saved projects consume no workspace or LSP memory at
/// startup), the one shown, and the views that span them.
pub struct ProjectShell {
    weak: WeakEntity<Self>,
    set: OpenSet,
    projects: Vec<Option<OpenProject>>,
    /// The empty window's workspace, while no project is open (`projects`
    /// is empty).
    blank: Option<OpenProject>,
    /// Whether this window's projects are restored on the next launch.
    persist: bool,
    recent: Vec<RecentProject>,
    view: DashboardView,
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
    /// The first launch, while it shows.
    first_run: Option<(Entity<FirstRun>, Subscription)>,
    /// The start screen: with no project open, or All projects picked.
    start: Entity<StartScreen>,
    start_shown: bool,
    modal: Option<(Modal, Subscription)>,
    /// The close asked about the agents and was answered: the window goes.
    close_answered: bool,
    notice: Option<Notice>,
    /// Projects pinned to the top of the start screen.
    pinned: Vec<PathBuf>,
    /// The folder being dragged over the window.
    drop_target: Option<PathBuf>,
    refresh_task: Option<Task<()>>,
    _tick: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectShell {
    fn new(set: OpenSet, persist: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let weak = cx.weak_entity();
        let mut stored = state::read(|stored| stored.projects.clone());
        model::canonicalize(&mut stored, project_root);
        // Build only the active project at startup; inactive saved projects
        // stay dormant (no workspace, editors, or language servers) until the
        // user activates them (#646).
        let shown_ix = set.active();
        let projects: Vec<Option<OpenProject>> =
            set.roots().iter().enumerate().map(|(ix, root)| (ix == shown_ix).then(|| Self::build(root.clone(), window, cx))).collect();
        // What waits on you in the projects not opened yet, counted as dove
        // starts.
        unopened::init(set.roots(), cx);
        // No project open: the empty window.
        let blank = set.is_empty().then(|| Self::build_blank(window, cx));

        let dashboard = cx.new(|cx| dashboard::Dashboard::new(weak.clone(), cx));
        let start = cx.new(|cx| StartScreen::new(window, cx));
        let store = AgentStore::global(cx);
        let builds = build::builds(cx);
        let tests = test_panes::store(cx);
        let subscriptions = vec![
            cx.subscribe(&store, |this, _, _: &AgentStoreEvent, cx| this.schedule_refresh(cx)),
            cx.observe(&builds, |this, _, cx| this.schedule_refresh(cx)),
            cx.observe(&tests, |this, _, cx| this.schedule_refresh(cx)),
            // `PaneDeps` names the shown project of the window in front, and
            // its Settings › Layout is the one another window may have
            // changed meanwhile.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.install_deps(cx);
                    this.shown_workspace().clone().update(cx, |workspace, cx| workspace.follow_settings(cx));
                }
            }),
            cx.on_app_quit(|this, cx| {
                this.save(cx);
                async {}
            }),
            cx.on_release(|this, cx| {
                let id = this.weak.entity_id();
                if cx.has_global::<Shells>() {
                    cx.global_mut::<Shells>().0.retain(|(_, shell)| shell.entity_id() != id);
                }
                // A window closed is no window of the next save.
                if cx.has_global::<WindowSets>() {
                    forget_window(&mut cx.global_mut::<WindowSets>().0, &id);
                }
            }),
            cx.subscribe_in(&start, window, |this, _, event: &StartEvent, window, cx| this.start_event(event, window, cx)),
        ];
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |this, cx| {
                    let before = this.toasts.len();
                    this.toasts.retain(|toast| toast.born.elapsed() < TOAST_LIFE);
                    if matches!(&this.notice, Some(Notice::Removed { born, .. }) if born.elapsed() >= UNDO_LIFE) {
                        this.notice = None;
                        cx.notify();
                    }
                    let watching = this.dashboard_shown || this.picker_shown(cx);
                    let running = this.statuses.iter().any(|status| status.running > 0);
                    // The picker and All projects read "closed 2d ago":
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
        // The first window dove opens shows the first launch until it is done.
        let first_window = cx.try_global::<Shells>().is_none_or(|shells| shells.0.iter().all(|(_, shell)| shell.upgrade().is_none()));
        cx.default_global::<Shells>().0.push((handle, weak.clone()));
        let mut this = Self {
            weak,
            set,
            projects,
            blank,
            persist,
            recent: stored.recent,
            view: stored.view,
            dashboard,
            dashboard_shown: false,
            statuses: Rc::from([]),
            agent_states: HashMap::new(),
            unseen: HashMap::new(),
            toasts: Vec::new(),
            clones: Vec::new(),
            first_run: None,
            start,
            start_shown: false,
            modal: None,
            close_answered: false,
            notice: None,
            pinned: stored.pinned,
            drop_target: None,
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
        this.refresh_start(cx);
        // The very first launch opens on the welcome.
        if first_window && !state::read(|stored| stored.first_run_done) {
            this.show_first_run(window, cx);
            if let Some(root) = this.set.active_root().map(Path::to_path_buf) {
                this.open(root, window, cx);
            }
        }
        this.save(cx);
        // Load project flows (.dove/flows) once the shell and its projects are live.
        window.defer(cx, |_, cx| crate::flow_triggers::FlowLibrary::refresh_global(cx));
        // The window's ×, Alt+F4, the taskbar: agents at work ask first.
        let shell = this.weak.clone();
        window.on_window_should_close(cx, move |window, cx| {
            shell
                .update(cx, |this, cx| {
                    let close = this.may_close(window, cx);
                    if close {
                        this.closing_window(cx);
                    }
                    close
                })
                .unwrap_or(true)
        });
        this
    }

    /// A workspace for `root`, followed for its folder and git state.
    fn build(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> OpenProject {
        resume_paused(&root, cx);
        unopened::opened(&root, cx);
        // What dove's closing cut off in it waits in Needs you again.
        crate::pages::agents::reopen_cut_off(root.clone(), cx);
        // The tasks a quit left waiting for a free slot wait again.
        crate::ai::queue::restore(&root, cx);
        let front = cx.try_global::<PaneDeps>().cloned();
        let workspace = cx.new(|cx| Workspace::new(root, window, cx));
        // The new workspace names itself in `PaneDeps` while its panes are
        // built; a window behind another gives it back to the one in front.
        if let Some(front) = front.filter(|_| !in_front(window, cx)) {
            cx.set_global(front);
        }
        let project = workspace.read(cx).project().clone();
        crate::live_share::attach_project(&project, cx);
        let subscriptions = vec![
            cx.observe(&project, |this, _, cx| this.schedule_refresh(cx)),
            cx.subscribe_in(&project, window, |this, project, event: &ProjectEvent, window, cx| {
                // The host switcher moved the project to another folder.
                if matches!(event, ProjectEvent::RootChanged)
                    && let Some(ix) = this.projects.iter().position(|slot| slot.as_ref().is_some_and(|open| open.project == *project))
                {
                    let root = project.read(cx).root().to_path_buf();
                    this.set.set_root(ix, root);
                    this.set_title(window, cx);
                    this.save(cx);
                    this.refresh(cx);
                }
            }),
        ];
        OpenProject { workspace, project, last_shown: Instant::now(), _subscriptions: subscriptions }
    }

    /// The empty window's workspace, shown while no project is open.
    fn build_blank(window: &mut Window, cx: &mut Context<Self>) -> OpenProject {
        let front = cx.try_global::<PaneDeps>().cloned();
        let workspace = cx.new(|cx| Workspace::blank(window, cx));
        if let Some(front) = front.filter(|_| !in_front(window, cx)) {
            cx.set_global(front);
        }
        let project = workspace.read(cx).project().clone();
        OpenProject { workspace, project, last_shown: Instant::now(), _subscriptions: Vec::new() }
    }

    fn index_of(&self, workspace: EntityId) -> Option<usize> {
        self.projects.iter().position(|slot| slot.as_ref().is_some_and(|open| open.workspace.entity_id() == workspace))
    }

    /// Build the live workspace for dormant project slot `ix` if it has not
    /// been hydrated yet.
    fn ensure_hydrated(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.projects.get(ix).is_some_and(Option::is_some) {
            return;
        }
        let Some(root) = self.set.roots().get(ix).cloned() else {
            return;
        };
        if ix < self.projects.len() {
            self.projects[ix] = Some(Self::build(root, window, cx));
        }
    }

    /// Dehydrate the least-recently-shown clean background projects whenever
    /// more than [`MAX_HYDRATED_PROJECTS`] workspaces are live in this window.
    fn dehydrate_lru(&mut self, cx: &mut Context<Self>) {
        let active = self.set.active();
        loop {
            let hydrated = self.projects.iter().filter(|slot| slot.is_some()).count();
            if hydrated <= MAX_HYDRATED_PROJECTS {
                break;
            }
            let victim = self
                .projects
                .iter()
                .enumerate()
                .filter_map(|(ix, slot)| {
                    if ix == active {
                        return None;
                    }
                    let open = slot.as_ref()?;
                    open.workspace.read(cx).can_dehydrate(cx).then_some((ix, open.last_shown))
                })
                .min_by_key(|&(_, last_shown)| last_shown)
                .map(|(ix, _)| ix);
            let Some(victim) = victim else {
                break;
            };
            if let Some(open) = self.projects[victim].take() {
                open.workspace.update(cx, |workspace, cx| workspace.save_layout_now(cx));
            }
        }
    }

    /// The shown project, or the empty window's workspace while none is
    /// open.
    fn current(&self) -> &OpenProject {
        self.projects
            .get(self.set.active())
            .and_then(Option::as_ref)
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
        cx.set_global(PaneDeps { project: self.shown_project().clone(), workspace: self.shown_workspace().downgrade() });
    }

    /// [`Self::install_deps`] unless a window in front of this one names
    /// its own project there ([`model::takes_deps`]).
    fn install_deps_in_front(&self, window: &Window, cx: &mut App) {
        if in_front(window, cx) {
            self.install_deps(cx);
        }
    }

    fn set_title(&self, window: &mut Window, cx: &App) {
        if self.projects.is_empty() {
            window.set_window_title("dove");
            return;
        }
        let name = self.shown_project().read(cx).name();
        window.set_window_title(&format!("dove — {name}"));
    }

    /// Keep the open projects (main window, none open too; the other
    /// windows' for the next launch to open again) and the recent ones. A
    /// dove run apart ([`Isolated`]) keeps none.
    fn save(&self, cx: &mut App) {
        if cx.has_global::<Isolated>() {
            return;
        }
        let me = self.weak.entity_id();
        let windows = cx.default_global::<WindowSets>();
        match windows.0.iter_mut().find(|(id, ..)| *id == me) {
            Some(kept) => *kept = (me, self.persist, self.set.window()),
            None => windows.0.push((me, self.persist, self.set.window())),
        }
        let kept_windows = windows_to_keep(&windows.0);
        let persist = self.persist;
        let pinned = self.pinned.clone();
        // Its open projects are open until now: left open at a quit, the
        // next launch's picker reads "closed" from then.
        let mut recent = self.recent.clone();
        model::mark_open(&mut recent, self.set.roots(), status::now_secs());
        let view = self.view;
        let effective = self.set.clone();
        state::update(|stored| {
            if persist {
                effective.store(&mut stored.projects);
                if let Some(root) = effective.active_root() {
                    stored.last_folder = Some(root.to_path_buf());
                }
            }
            stored.projects.windows = kept_windows;
            stored.projects.pinned = pinned;
            stored.projects.recent = merge_recent(&stored.projects.recent, &recent);
            stored.projects.view = view;
        });
    }

    /// The window closes (dove goes on): keep the other windows as they are
    /// now, so the next launch doesn't open this one again, even when dove
    /// then quits with no window open and saves nothing more (macOS).
    fn closing_window(&self, cx: &mut App) {
        let Some(kept) = kept_after_close(self.weak.entity_id(), cx) else { return };
        if cx.has_global::<Isolated>() {
            return;
        }
        state::update_and_flush(|stored| {
            if stored.projects.windows != kept {
                stored.projects.windows = kept;
            }
        });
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
        let elsewhere = self.open_in_other_windows(cx);
        let candidates = model::candidates(self.set.roots(), &elsewhere, &self.recent);
        let sources: Vec<status::Source> = candidates
            .iter()
            .map(|(root, open, _)| status::Source {
                root,
                project: open.and_then(|ix| self.projects[ix].as_ref()).map(|open| &open.project),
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
        if self.dashboard_shown {
            self.dashboard.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn note_transitions(&mut self, statuses: &[ProjectStatus]) {
        let shown = (!self.dashboard_shown).then(|| self.set.active_root().map(Path::to_path_buf)).flatten();
        let mut seen = HashMap::with_capacity(self.agent_states.len());
        for status in statuses {
            let in_view = shown.as_deref().is_some_and(|root| dove_os::paths::same_path(root, &status.root));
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
        if ix >= self.set.len() || (ix == self.set.active() && !self.dashboard_shown && !self.start_shown) {
            return;
        }
        self.shown_workspace().clone().update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        self.set.activate(ix);
        self.ensure_hydrated(ix, window, cx);
        self.shown(window, cx);
    }

    /// Keep polling active only on the shown project; hydrated background
    /// projects pause their git/tick loops until switched back into view.
    fn sync_active_projects(&self, cx: &mut App) {
        let active_ix = self.set.active();
        for (ix, slot) in self.projects.iter().enumerate() {
            if let Some(open) = slot {
                open.project.update(cx, |project, cx| project.set_active(ix == active_ix, cx));
            }
        }
    }

    /// The shown project changed, or All projects gave way to it: bring it
    /// up to date and give it focus.
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dashboard_shown = false;
        self.start_shown = false;
        self.sync_active_projects(cx);
        let Some(root) = self.set.active_root().map(Path::to_path_buf) else {
            return;
        };
        if let Some(Some(open)) = self.projects.get_mut(self.set.active()) {
            open.last_shown = Instant::now();
        }
        self.dehydrate_lru(cx);
        self.unseen.remove(&key(&root));
        self.toasts.retain(|toast| !dove_os::paths::same_path(&toast.root, &root));
        self.touch(&root);
        self.refresh_start(cx);
        self.install_deps_in_front(window, cx);
        // Defer so the `ProjectShell` mutable lease is released before
        // `refresh_visibility` queries `projects::is_shown`, and so any
        // workspaces dehydrated above are dropped first.
        cx.defer(crate::lsp::refresh_visibility);
        self.shown_workspace().clone().update(cx, |workspace, cx| workspace.activate(window, cx));
        self.set_title(window, cx);
        self.save(cx);
        self.refresh(cx);
    }

    /// Open `path` as a project and show it, or show it when it is open.
    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let root = if crate::remote::is_remote(&path) {
            path
        } else {
            let path = if path.is_file() { path.parent().map(Path::to_path_buf).unwrap_or(path) } else { path };
            if !path.is_dir() {
                notify(window, cx, NoticeLevel::Error, format!("{} is not a folder", path.display()));
                return;
            }
            workspace::dunce_canonical(&path)
        };
        // During the first launch, a folder is its project, opened at the end.
        if let Some((first_run, _)) = &self.first_run {
            first_run.update(cx, |first_run, cx| first_run.chose(root, None, cx));
            return;
        }
        if let Some(ix) = self.set.position(&root) {
            self.activate(ix, window, cx);
            return;
        }
        if let Some(elsewhere) = self.open_elsewhere(&root, window, cx) {
            self.notice = Some(Notice::OpenElsewhere { root, window: elsewhere });
            cx.notify();
            return;
        }
        self.shown_workspace().clone().update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        let open = Self::build(root.clone(), window, cx);
        self.projects.push(Some(open));
        self.set.open(root);
        // The empty window gives way to its first project.
        self.blank = None;
        self.shown(window, cx);
        // Load the newly opened project's .dove/flows into FlowLibrary immediately.
        window.defer(cx, |_, cx| crate::flow_triggers::FlowLibrary::refresh_global(cx));
    }

    /// Close open project `ix`: its blocks go (its layout is saved); its
    /// agents keep running. Files with unsaved changes in it ask first
    /// whether to save them. Closing the last one leaves the window with no
    /// project; while agents work in it, it asks first what they do.
    pub fn close(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.close_checked(ix, false, window, cx);
    }

    /// The project picker's X: close `root` in the window it is open in,
    /// this one or another. Another window comes to the front when closing
    /// there asks something first.
    pub fn close_listed(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.set.position(&root) {
            self.close(ix, window, cx);
            return;
        }
        let Some(handle) = self.open_elsewhere(&root, window, cx) else {
            return;
        };
        let this = self.weak.clone();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let Some(shell) = shell_of(window, cx) else { return };
                shell.update(cx, |shell, cx| {
                    let Some(ix) = shell.set.position(&root) else { return };
                    shell.close(ix, window, cx);
                    if shell.set.position(&root).is_some() {
                        window.activate_window();
                    }
                });
            });
            let _ = this.update(cx, |this, cx| this.refresh(cx));
        });
    }

    /// [`Self::close`]; `unsaved_asked`: its unsaved files were answered for.
    fn close_checked(&mut self, ix: usize, unsaved_asked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.projects.len() {
            return;
        }
        let root = self.set.roots()[ix].clone();
        let unsaved = if unsaved_asked {
            Vec::new()
        } else {
            self.projects[ix].as_ref().map(|open| open.workspace.read(cx).unsaved_files(cx)).unwrap_or_default()
        };
        let at_work = if self.projects.len() == 1 { at_work(std::slice::from_ref(&root), cx) } else { Vec::new() };
        let ask = close_ask(unsaved.len(), at_work.len());
        if !matches!(ask, CloseAsk::Nothing) {
            // The project picker its X was clicked in gives way to the question.
            self.shown_workspace().clone().update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        }
        match ask {
            CloseAsk::Unsaved => self.ask_unsaved(unsaved, Then::Project(root), window, cx),
            CloseAsk::Agents if !self.ask_close(Closing::Project, Some(root), at_work, Vec::new(), window, cx) => {}
            CloseAsk::Agents | CloseAsk::Nothing => self.close_now(ix, window, cx),
        }
    }

    /// Whether the window may close now. Files with unsaved changes ask
    /// first whether to save them; the last window closing while agents
    /// work in its projects asks what they do (unless an answer was kept).
    /// Either closes the window once answered.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.may_close_with(false, false, window, cx)
    }

    /// [`Self::may_close`]; `unsaved_asked`: its unsaved files were answered
    /// for; `quitting`: Dove quits, so only its unsaved files ask here (the
    /// agents of every window ask once after, in [`continue_quit`]).
    fn may_close_with(&mut self, unsaved_asked: bool, quitting: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let id = cx.entity_id();
        if quitting && cx.try_global::<Quitting>().is_some_and(|quit| quit.answered.contains(&id)) {
            return true;
        }
        if !quitting && self.close_answered {
            return true;
        }
        let unsaved = if unsaved_asked { Vec::new() } else { self.unsaved_files(cx) };
        // Another window keeps Dove, and so the agents, running.
        let here = window.window_handle();
        let kept = quitting
            || cx
                .try_global::<Shells>()
                .is_some_and(|shells| shells.0.iter().any(|(handle, shell)| *handle != here && shell.upgrade().is_some()));
        let at_work = if kept { Vec::new() } else { at_work(self.set.roots(), cx) };
        match close_ask(unsaved.len(), at_work.len()) {
            CloseAsk::Unsaved => {
                self.ask_unsaved(unsaved, if quitting { Then::Quit } else { Then::Window }, window, cx);
                false
            }
            CloseAsk::Agents => self.ask_close(Closing::Window, None, at_work, Vec::new(), window, cx),
            CloseAsk::Nothing => true,
        }
    }

    /// The window's file panes with unsaved changes, in every open project.
    fn unsaved_files(&self, cx: &App) -> Vec<Entity<FilePanel>> {
        self.projects.iter().flatten().chain(&self.blank).flat_map(|open| open.workspace.read(cx).unsaved_files(cx)).collect()
    }

    /// Ask once whether to save `files` (Save / Don't Save / Cancel), then
    /// go on with the close `then` once they are saved or discarded.
    fn ask_unsaved(&mut self, files: Vec<Entity<FilePanel>>, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        let names: Vec<String> = files
            .iter()
            .map(|file| file.read(cx).path().file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned()))
            .collect();
        let answer = Confirm::new(unsaved_title(&names))
            .detail("Your changes will be lost if you don't save them.")
            .choice(if names.len() == 1 { "Save" } else { "Save All" })
            .danger("Don't Save")
            .cancel("Cancel")
            // Saving loses nothing: Enter saves.
            .default_choice(0)
            .ask(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let go_on = match answer.await {
                Some(0) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        for file in &files {
                            file.update(cx, |file, cx| file.save(window, cx));
                        }
                    });
                    // A save formatted first finishes later; one that failed
                    // leaves the file unsaved and the close stops.
                    let started = Instant::now();
                    loop {
                        let left = this.update(cx, |_, cx| files.iter().any(|file| file.read(cx).is_dirty())).unwrap_or(true);
                        if !left || started.elapsed() > UNSAVED_SAVE_WAIT {
                            break !left;
                        }
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                    }
                }
                Some(1) => true,
                _ => false,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if !go_on {
                    if matches!(then, Then::Quit) {
                        quit_cancelled(cx);
                    }
                    return;
                }
                match then {
                    Then::Project(root) => {
                        if let Some(ix) = this.set.position(&root) {
                            this.close_checked(ix, true, window, cx);
                        }
                    }
                    Then::NewWindow(root) => {
                        if let Some(ix) = this.set.position(&root) {
                            this.close_now(ix, window, cx);
                        }
                        this.open_in_new_window(root, window, cx);
                    }
                    Then::Window => {
                        if this.may_close_with(true, false, window, cx) {
                            this.close_answered = true;
                            this.closing_window(cx);
                            window.remove_window();
                        }
                    }
                    Then::Quit => {
                        if this.may_close_with(true, true, window, cx) {
                            quit_answered(cx.entity_id(), cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Agents work in what is `closing` (the project `root`, the window, or
    /// Dove; a quit names the tasks `waiting` for a free slot too): the kept
    /// answer applies at once (`true`: close now), or the dialog asks
    /// (`false`), closing once answered. It runs inside this shell's update:
    /// what it says is read before, as nothing here may read the shells.
    fn ask_close(
        &mut self,
        closing: Closing,
        root: Option<PathBuf>,
        at_work: Vec<AtWork>,
        waiting: Vec<(String, usize)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Closing a project leaves the window: agents may always go on.
        // Quitting leaves nothing for them to go on in.
        let keep_possible = match closing {
            Closing::Project => true,
            Closing::Window => (dove_os::tray::lives_in_dock() && self.persist) || crate::notify::tray::possible(self.persist),
            Closing::Quit => false,
        };
        if let Some(answer) = OnClose::remembered().filter(|answer| *answer != OnClose::Keep || keep_possible) {
            agents_on_close(answer, closing, &at_work, cx);
            return true;
        }
        let projects = working(&at_work, cx);
        let resumes = crate::ai::resumes_interrupted();
        let dialog = cx.new(|cx| CloseAgentsDialog::new(projects, closing, keep_possible, cx).with_waiting(waiting, resumes));
        let events = cx.subscribe_in(&dialog, window, move |this, _, event: &CloseAgentsEvent, window, cx| match event {
            CloseAgentsEvent::Cancel => {
                this.close_modal(window, cx);
                if closing == Closing::Quit {
                    quit_cancelled(cx);
                }
            }
            CloseAgentsEvent::Close(answer) => {
                this.close_modal(window, cx);
                agents_on_close(*answer, closing, &at_work, cx);
                match closing {
                    Closing::Project => {
                        if let Some(ix) = root.as_ref().and_then(|root| this.set.position(root)) {
                            this.close_now(ix, window, cx);
                        }
                    }
                    Closing::Quit => quit_answered(cx.entity_id(), cx),
                    Closing::Window => {
                        this.close_answered = true;
                        this.closing_window(cx);
                        window.remove_window();
                    }
                }
            }
        });
        // Enter, Esc and Tab reach it, not what is under it.
        dialog.focus_handle(cx).focus(window, cx);
        self.modal = Some((Modal::CloseAgents(dialog), events));
        cx.notify();
        false
    }

    /// Put the dialog away unanswered; the agents' question so answers a
    /// quit with Cancel.
    fn dismiss_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.modal, Some((Modal::CloseAgents(_), _))) {
            quit_cancelled(cx);
        }
        self.close_modal(window, cx);
    }

    fn close_now(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let closing_shown = ix == self.set.active();
        let closed_root = self.set.roots().get(ix).cloned();
        // It was open until now: the picker reads "closed" from here.
        if let Some(root) = closed_root.as_ref() {
            model::mark_open(&mut self.recent, std::slice::from_ref(root), status::now_secs());
        }
        let closed = self.projects.remove(ix);
        self.set.close(ix);
        if let Some(closed) = closed {
            closed.workspace.update(cx, |workspace, cx| workspace.close_overlays(window, cx));
            drop(closed);
        }
        if let Some(root) = closed_root {
            cx.defer(move |cx| crate::lsp::shutdown_project(&root, cx));
        }
        if self.projects.is_empty() {
            // No project left: the empty window.
            self.dashboard_shown = false;
            self.blank = Some(Self::build_blank(window, cx));
            self.install_deps_in_front(window, cx);
            self.shown_workspace().clone().update(cx, |workspace, cx| workspace.activate(window, cx));
            self.set_title(window, cx);
            self.save(cx);
            self.refresh(cx);
            self.refresh_start(cx);
        } else {
            self.ensure_hydrated(self.set.active(), window, cx);
            if closing_shown && !self.dashboard_shown {
                self.shown(window, cx);
            } else {
                self.sync_active_projects(cx);
                self.install_deps_in_front(window, cx);
                cx.defer(crate::lsp::refresh_visibility);
                if let Some(root) = self.set.active_root() {
                    build::load_targets(root.to_path_buf(), cx);
                }
                self.set_title(window, cx);
                self.save(cx);
                self.refresh(cx);
            }
        }
    }

    /// Open `root` in a window of its own (taking it out of this one when
    /// it is open here).
    pub fn open_in_new_window(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let root = project_root(&root);
        // Open in a window already: that window comes up instead.
        if let Some(elsewhere) = self.open_elsewhere(&root, window, cx) {
            self.switch_to(root, elsewhere, cx);
            return;
        }
        if let Some(ix) = self.set.position(&root) {
            if self.projects.len() == 1 {
                notify(window, cx, NoticeLevel::Info, "This is the window's only project");
                return;
            }
            let unsaved = self.projects[ix].as_ref().map(|open| open.workspace.read(cx).unsaved_files(cx)).unwrap_or_default();
            if !unsaved.is_empty() {
                self.ask_unsaved(unsaved, Then::NewWindow(root), window, cx);
                return;
            }
            self.close_now(ix, window, cx);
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
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Open folder".into()) });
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

    // The projects views.

    /// Whether the shown workspace has the project picker open.
    fn picker_shown(&self, cx: &App) -> bool {
        !self.dashboard_shown && self.shown_workspace().read(cx).shell_popups().read(cx).is_open(crate::shell::Popup::ProjectPicker)
    }

    /// Ctrl+Shift+Space (and the top bar's project chip): open the project
    /// picker under the chip, or close it.
    pub fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard_shown {
            let ix = self.set.active();
            self.activate(ix, window, cx);
        }
        self.refresh(cx);
        // Deferred: the picker lists the projects by reading this shell.
        let popups = self.shown_workspace().read(cx).shell_popups().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = popups.update(cx, |popups, cx| popups.toggle(crate::shell::Popup::ProjectPicker, window, cx));
        });
    }

    /// Show All projects, or go back to the shown project.
    pub fn toggle_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard_shown {
            let ix = self.set.active();
            self.activate(ix, window, cx);
            if let Some((first_run, _)) = &self.first_run {
                first_run.focus_handle(cx).focus(window, cx);
            }
            return;
        }
        self.show_dashboard(window, cx);
    }

    pub fn show_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Nothing to show live with no project open.
        if self.projects.is_empty() {
            return;
        }
        self.shown_workspace().clone().update(cx, |workspace, cx| workspace.close_overlays(window, cx));
        self.dashboard_shown = true;
        self.refresh(cx);
        let focus = self.dashboard.focus_handle(cx);
        focus.focus(window, cx);
        self.redraw_bars(cx);
    }

    pub fn set_view(&mut self, view: DashboardView, cx: &mut Context<Self>) {
        if self.view != view {
            self.view = view;
            self.save(cx);
            cx.notify();
            self.dashboard.update(cx, |_, cx| cx.notify());
        }
    }

    fn open_content(
        &mut self,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        if !crate::remote::is_remote(&root) && !root.is_dir() {
            notify(window, cx, NoticeLevel::Error, format!("{} is not a folder", root.display()));
            return;
        }
        if let Some(ix) = self.set.position(&root) {
            self.activate(ix, window, cx);
        } else if let Some(handle) = self.open_elsewhere(&root, window, cx) {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    let Some(shell) = shell_of(window, cx) else { return };
                    shell.update(cx, |shell, cx| {
                        let Some(ix) = shell.set.position(&root) else { return };
                        window.activate_window();
                        shell.activate(ix, window, cx);
                        shell.run_in_shown_workspace(window, cx, run);
                    });
                });
            });
            return;
        } else {
            self.open(root.clone(), window, cx);
            if self.set.position(&root) != Some(self.set.active()) {
                return;
            }
        }
        self.run_in_shown_workspace(window, cx, run);
    }

    fn run_in_shown_workspace(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.shown_workspace().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| run(workspace, window, cx));
        });
    }

    /// The window where `root` is open, when it isn't this one.
    fn open_elsewhere(&self, root: &Path, window: &Window, cx: &App) -> Option<AnyWindowHandle> {
        let here = window.window_handle();
        let this = self.weak.entity_id();
        cx.try_global::<Shells>()?.0.iter().filter(|(handle, shell)| *handle != here && shell.entity_id() != this).find_map(
            |(handle, shell)| {
                let shell = shell.upgrade()?;
                shell.read(cx).set.position(root).map(|_| *handle)
            },
        )
    }

    /// The projects open in dove's other windows, in window order.
    fn open_in_other_windows(&self, cx: &App) -> Vec<PathBuf> {
        let here = self.weak.entity_id();
        let Some(shells) = cx.try_global::<Shells>() else {
            return Vec::new();
        };
        shells
            .0
            .iter()
            .filter(|(_, shell)| shell.entity_id() != here)
            .filter_map(|(_, shell)| shell.upgrade())
            .flat_map(|shell| shell.read(cx).set.roots().to_vec())
            .collect()
    }

    /// The switcher's row of a project open in another window: that window
    /// comes to the front, showing it; here when no window has it any more.
    pub fn show_elsewhere(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match self.open_elsewhere(&root, window, cx) {
            Some(handle) => self.switch_to(root, handle, cx),
            None => self.open(root, window, cx),
        }
    }

    /// Bring the window where `root` is open to the front, showing it.
    fn switch_to(&mut self, root: PathBuf, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
        cx.defer(move |cx| {
            let shell = cx
                .try_global::<Shells>()
                .and_then(|shells| shells.0.iter().find(|(known, _)| *known == handle).and_then(|(_, shell)| shell.upgrade()));
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                if let Some(shell) = shell {
                    shell.update(cx, |shell, cx| {
                        if let Some(ix) = shell.set.position(&root) {
                            shell.activate(ix, window, cx);
                        }
                    });
                }
            });
        });
    }

    // The first launch, the start screen and the dialogs.

    /// Show the first launch (the very first one, or Help › Welcome).
    pub fn show_first_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.first_run.is_some() {
            return;
        }
        let first_run = cx.new(|cx| FirstRun::new(window, cx));
        let events = cx.subscribe_in(&first_run, window, |this, _, event: &FirstRunEvent, window, cx| match event {
            FirstRunEvent::PickFolder => this.pick_folder(window, cx),
            FirstRunEvent::Clone => this.show_clone(None, window, cx),
            FirstRunEvent::NewProject => this.show_new_project(window, cx),
            FirstRunEvent::Bring => this.show_bring(window, cx),
            FirstRunEvent::Finish { open } => this.finish_first_run(*open, window, cx),
        });
        let focus = first_run.focus_handle(cx);
        self.first_run = Some((first_run, events));
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        self.redraw_bars(cx);
    }

    /// The first launch ended: it doesn't show again; its project opens
    /// (with its README), or opens when its clone is done.
    fn finish_first_run(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((first_run, _)) = self.first_run.take() else { return };
        state::update(|stored| stored.first_run_done = true);
        let pending = first_run.read(cx).pending().cloned().filter(|_| open);
        if let Some(pending) = pending {
            // Its Agents panel greets with what was set up.
            crate::panes::agents_panel::first_chat::welcome(workspace::dunce_canonical(&pending.root), cx);
            match pending.clone.and_then(|id| self.clones.iter_mut().find(|job| job.id == id)) {
                Some(job) => job.open_when_done = true,
                None => {
                    self.open(pending.root.clone(), window, cx);
                    self.open_readme(&pending.root, window, cx);
                }
            }
        }
        self.shown_workspace().clone().update(cx, |workspace, cx| workspace.activate(window, cx));
        self.redraw_bars(cx);
    }

    /// Open the project's README in its Code view, as the first launch
    /// lands.
    fn open_readme(&mut self, root: &Path, window: &mut Window, _: &mut Context<Self>) {
        let readme = std::fs::read_dir(root).ok().and_then(|entries| {
            entries.flatten().map(|entry| entry.path()).find(|path| {
                path.is_file() && path.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("readme"))
            })
        });
        if let Some(readme) = readme {
            let workspace = self.shown_workspace().clone();
            window.on_next_frame(move |window, cx| workspace.update(cx, |workspace, cx| workspace.open_file(readme, window, cx)));
        }
    }

    fn redraw_bars(&mut self, cx: &mut Context<Self>) {
        self.shown_workspace().update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    /// The start screen's list, from the recent projects and the pins.
    fn refresh_start(&mut self, cx: &mut Context<Self>) {
        let rows = model::start_rows(&self.recent, &self.pinned);
        self.start.update(cx, |start, cx| start.set_rows(rows, cx));
    }

    /// All projects: the start screen in the shown project's place.
    pub fn show_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard_shown {
            let ix = self.set.active();
            self.activate(ix, window, cx);
        }
        self.start_shown = true;
        self.refresh_start(cx);
        let focus = self.start.focus_handle(cx);
        focus.focus(window, cx);
        self.redraw_bars(cx);
    }

    fn start_event(&mut self, event: &StartEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            StartEvent::Open(path) => self.open(path.clone(), window, cx),
            StartEvent::NewWindow(path) => self.open_in_new_window(path.clone(), window, cx),
            StartEvent::Locate(path) => self.locate(path.clone(), window, cx),
            StartEvent::Remove(path) => self.remove_recent(path, cx),
            StartEvent::TogglePin(path) => {
                model::toggle_pin(&mut self.pinned, path);
                self.save(cx);
                self.refresh_start(cx);
            }
            StartEvent::PickFolder => self.pick_folder(window, cx),
            StartEvent::Clone => self.show_clone(None, window, cx),
            StartEvent::NewProject => self.show_new_project(window, cx),
            StartEvent::Bring => self.show_bring(window, cx),
            StartEvent::Settings(page) => {
                let page = *page;
                self.shown_workspace().clone().update(cx, |workspace, cx| workspace.open_settings_page(page, window, cx));
            }
            StartEvent::Back => {
                if self.start_shown && !self.projects.is_empty() {
                    let ix = self.set.active();
                    self.activate(ix, window, cx);
                }
            }
        }
    }

    /// Remove from recent (the folder stays); Undo for a few seconds.
    fn remove_recent(&mut self, path: &Path, cx: &mut Context<Self>) {
        let mut ours = ProjectsSettings {
            recent: std::mem::take(&mut self.recent),
            pinned: std::mem::take(&mut self.pinned),
            ..ProjectsSettings::default()
        };
        let removed = model::remove_recent(&mut ours, path);
        (self.recent, self.pinned) = (ours.recent, ours.pinned);
        // Settings keep every window's recent projects: take it out there
        // too, or the next save brings it back.
        state::update(|stored| {
            model::remove_recent(&mut stored.projects, path);
        });
        self.notice = Some(Notice::Removed { removed, born: Instant::now() });
        self.refresh_start(cx);
        self.refresh(cx);
    }

    fn undo_remove(&mut self, cx: &mut Context<Self>) {
        let Some(Notice::Removed { removed, .. }) = self.notice.take() else { return };
        let mut ours = ProjectsSettings {
            recent: std::mem::take(&mut self.recent),
            pinned: std::mem::take(&mut self.pinned),
            ..ProjectsSettings::default()
        };
        model::restore_recent(&mut ours, &removed);
        (self.recent, self.pinned) = (ours.recent, ours.pinned);
        self.save(cx);
        self.refresh_start(cx);
        self.refresh(cx);
    }

    /// A recent project's folder moved: pick where it is now; it takes the
    /// old one's place (and pin).
    fn locate(&mut self, old: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Where is {} now?", start::name_of(&old)).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(new) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                let new = workspace::dunce_canonical(&new);
                if let Some(project) = this.recent.iter_mut().find(|project| dove_os::paths::same_path(&project.path, &old)) {
                    project.path = new.clone();
                }
                if let Some(pin) = this.pinned.iter_mut().find(|pin| dove_os::paths::same_path(pin, &old)) {
                    *pin = new;
                }
                state::update(|stored| {
                    model::remove_recent(&mut stored.projects, &old);
                });
                this.save(cx);
                this.refresh_start(cx);
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Clone from GitHub, its link filled in when given.
    pub fn show_clone(&mut self, url: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let first_launch = self.first_run.as_ref().is_some_and(|(first_run, _)| first_run.read(cx).pending().is_none());
        let dialog = cx.new(|cx| CloneDialog::new(url, first_launch, window, cx));
        let events = cx.subscribe_in(&dialog, window, |this, dialog, event: &CloneDialogEvent, window, cx| match event {
            CloneDialogEvent::Clone { url, dest, full } => {
                let mut job = clone::CloneJob::start(url.clone(), dest.clone(), *full, window, cx);
                let id = job.id;
                if let Some((first_run, _)) = &this.first_run {
                    job.open_when_done = false;
                    let dest = dest.clone();
                    first_run.update(cx, |first_run, cx| first_run.chose(dest, Some(id), cx));
                }
                this.clones.push(job);
                dialog.update(cx, |dialog, cx| {
                    dialog.job = Some(id);
                    cx.notify();
                });
                this.refresh(cx);
            }
            CloneDialogEvent::Cancel(id) => {
                if let Some(job) = this.clones.iter().find(|job| job.id == *id) {
                    job.cancel();
                }
            }
            CloneDialogEvent::Close => this.close_modal(window, cx),
            CloneDialogEvent::SignIn => this.sign_in_github(window, cx),
        });
        self.modal = Some((Modal::Clone(dialog), events));
        cx.notify();
    }

    /// "Sign git in with gh auth login": a terminal running it, in the shown
    /// project's Terminal, or a terminal window with no project open.
    fn sign_in_github(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects.is_empty() {
            window.dispatch_action(Box::new(crate::actions::SignInToGitHub), cx);
            return;
        }
        let Some((program, args)) = crate::github::login_command() else { return };
        if let Err(err) = dove_os::open::start_in_terminal("GitHub sign-in", &program, &args) {
            notify(window, cx, NoticeLevel::Error, format!("Couldn't open a terminal: {err}"));
        }
    }

    pub fn show_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| NewProjectDialog::new(window, cx));
        let events = cx.subscribe_in(&dialog, window, |this, dialog, event: &NewProjectEvent, window, cx| match event {
            NewProjectEvent::Close => this.close_modal(window, cx),
            NewProjectEvent::Create { name, parent, starter, git } => {
                let (name, parent, starter, git) = (name.clone(), parent.clone(), *starter, *git);
                let made = cx.background_executor().spawn(async move { new_project::create(&name, &parent, starter, git) });
                let dialog = dialog.downgrade();
                cx.spawn_in(window, async move |this, cx| {
                    let made = made.await;
                    let _ = this.update_in(cx, |this, window, cx| match made {
                        Ok(root) => {
                            this.close_modal(window, cx);
                            this.open(root, window, cx);
                        }
                        Err(problem) => {
                            let _ = dialog.update(cx, |dialog, cx| {
                                dialog.busy = false;
                                dialog.problem = Some(problem);
                                cx.notify();
                            });
                        }
                    });
                })
                .detach();
            }
        });
        self.modal = Some((Modal::NewProject(dialog), events));
        cx.notify();
    }

    pub fn show_bring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|_| BringDialog::new());
        let events = cx.subscribe_in(&dialog, window, |this, _, event: &BringEvent, window, cx| match event {
            BringEvent::Close => this.close_modal(window, cx),
        });
        self.modal = Some((Modal::Bring(dialog), events));
        cx.notify();
    }

    fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal = None;
        let focus = if self.dashboard_shown {
            self.dashboard.focus_handle(cx)
        } else if let Some((first_run, _)) = &self.first_run {
            first_run.focus_handle(cx)
        } else {
            self.shown_workspace().focus_handle(cx)
        };
        focus.focus(window, cx);
        cx.notify();
    }

    /// A clone moved on: redraw what shows it.
    fn redraw_clone(&mut self, cx: &mut Context<Self>) {
        if let Some((Modal::Clone(dialog), _)) = &self.modal {
            dialog.update(cx, |_, cx| cx.notify());
        }
        if let Some((first_run, _)) = &self.first_run {
            first_run.update(cx, |_, cx| cx.notify());
        }
        self.redraw_bars(cx);
    }

    /// A clone ended: open it (or hand it to the first launch), or show
    /// what git said in its dialog.
    fn clone_finished(&mut self, id: u64, result: Result<PathBuf, clone::CloneError>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.clones.iter().position(|job| job.id == id) else { return };
        let job = self.clones.remove(ix);
        if let Some((first_run, _)) = &self.first_run {
            first_run.update(cx, |first_run, cx| first_run.clone_ended(id, result.is_ok(), cx));
        }
        let dialog = match &self.modal {
            Some((Modal::Clone(dialog), _)) if dialog.read(cx).job == Some(id) => Some(dialog.clone()),
            _ => None,
        };
        match result {
            Ok(dest) => {
                if dialog.is_some() {
                    self.close_modal(window, cx);
                }
                if job.open_when_done {
                    notify(window, cx, NoticeLevel::Success, format!("Cloned into {}", dest.display()));
                    self.open(dest.clone(), window, cx);
                    self.open_readme(&dest, window, cx);
                }
            }
            // Cancelled: git said nothing.
            Err(error) if error.said.is_empty() => {
                if let Some(dialog) = dialog {
                    dialog.update(cx, |dialog, cx| {
                        dialog.job = None;
                        cx.notify();
                    });
                }
            }
            Err(error) => match dialog {
                Some(dialog) => dialog.update(cx, |dialog, cx| dialog.failed(error, cx)),
                None => {
                    // The dialog was put away: bring it back with what git said.
                    self.show_clone(Some(job.url.clone()), window, cx);
                    if let Some((Modal::Clone(dialog), _)) = &self.modal {
                        dialog.update(cx, |dialog, cx| dialog.failed(error, cx));
                    }
                }
            },
        }
        self.refresh(cx);
        self.redraw_bars(cx);
    }

    /// A folder dropped on the window opens (or becomes the first launch's
    /// project). Files are left to what they were dropped on.
    fn dropped(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_target = None;
        if let Some(folder) = paths.paths().iter().find(|path| path.is_dir()).cloned() {
            self.open(folder, window, cx);
        }
        cx.notify();
    }

    fn render_drop(&self, cx: &App) -> Option<AnyElement> {
        let folder = self.drop_target.as_ref().filter(|_| cx.has_active_drag())?;
        let t = tokens(cx);
        let name = start::name_of(folder);
        let git = if status::git_dir(folder).is_some() { "has git" } else { "no git yet" };
        Some(
            div()
                .absolute()
                .inset_0()
                .p(px(16.))
                .bg(t.panel_bg.opacity(0.92))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .rounded(px(12.))
                        .bg(with_alpha(t.blue, 0x0f))
                        .border(px(1.5))
                        .border_dashed()
                        .border_color(t.blue)
                        .child(ui::tile(
                            44.,
                            8.,
                            with_alpha(t.blue, 0x2e),
                            gpui_kit::component::Icon::new(gpui_kit::assets::IconName::FolderOpen).size(px(14.)).text_color(t.blue),
                        ))
                        .child(
                            div()
                                .text_size(px(16.))
                                .line_height(px(19.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.text)
                                .child(format!("Drop to open {name}")),
                        )
                        .child(div().text_size(px(12.5)).text_color(t.text_muted).child(format!("{} · {git}", folder.display()))),
                )
                .into_any_element(),
        )
    }

    fn render_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = tokens(cx);
        let toast = match self.notice.as_ref()? {
            Notice::Removed { removed, .. } => ui::toast(
                "projects-removed",
                gpui_kit::assets::IconName::Check,
                t.green,
                format!("Removed {} from recent. The folder is still there.", start::name_of(&removed.path)),
                None,
                &t,
            )
            .child(ui::outline_btn("projects-undo", "Undo", None, &t).on_click(cx.listener(|this, _, _, cx| this.undo_remove(cx)))),
            Notice::OpenElsewhere { root, window } => {
                let (root, handle) = (root.clone(), *window);
                ui::toast(
                    "projects-elsewhere",
                    gpui_kit::assets::IconName::Columns2,
                    t.text_secondary,
                    format!("{} is already open in another window", start::name_of(&root)),
                    Some("Opening it twice would let two windows edit the same files.".into()),
                    &t,
                )
                .pt(px(10.))
                .pb(px(10.))
                .child(div().w(px(20.)))
                .child(ui::outline_btn("projects-stay", "Stay here", None, &t).on_click(cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                })))
                .child(
                    ui::light_btn("projects-switch", "Switch to it", None, &t)
                        .on_click(cx.listener(move |this, _, _, cx| this.switch_to(root.clone(), handle, cx))),
                )
            }
        };
        Some(div().absolute().left_0().right_0().bottom(px(48.)).flex().justify_center().child(toast).into_any_element())
    }

    fn slot(&mut self, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        if slot < self.projects.len() {
            let popups = self.shown_workspace().read(cx).shell_popups().clone();
            popups.update(cx, |popups, cx| popups.close(window, cx));
            self.activate(slot, window, cx);
        }
    }
}

/// `root` opens again: the agents its close paused go on.
fn resume_paused(root: &Path, cx: &mut App) {
    let Some(paused) = cx.try_global::<PausedOnClose>().filter(|paused| !paused.0.is_empty()) else { return };
    let (now, later): (Vec<_>, Vec<_>) = paused.0.iter().cloned().partition(|(known, _)| dove_os::paths::same_path(known, root));
    cx.global_mut::<PausedOnClose>().0 = later;
    for session in now.into_iter().filter_map(|(_, session)| session.upgrade()) {
        tasks::resume(&session, None, cx);
    }
}

/// The agent sessions at work in `root` (or its task worktrees): a turn
/// running, or waiting on you.
fn running_agents(root: &Path, cx: &App) -> Vec<Entity<AgentSession>> {
    let ours = tasks::in_project(root);
    AgentStore::read_global(cx)
        .sessions()
        .iter()
        .filter(|session| {
            let session = session.read(cx);
            ours(session.cwd()) && AgentState::of(session).is_running()
        })
        .cloned()
        .collect()
}

/// The agents at work in one open project, for the close question.
struct AtWork {
    root: PathBuf,
    sessions: Vec<Entity<AgentSession>>,
}

/// The agents at work in each of `roots`, each project's under its own name.
fn at_work(roots: &[PathBuf], cx: &App) -> Vec<AtWork> {
    by_project(roots, |root| running_agents(root, cx), Entity::entity_id)
        .into_iter()
        .map(|(root, sessions)| AtWork { root, sessions })
        .collect()
}

/// What `of` finds at work in each of `roots` (`key` tells them apart),
/// kept by project: a project open twice and a task found in two of them
/// count once; a project with nothing at work is left out.
fn by_project<S, K: PartialEq>(roots: &[PathBuf], of: impl Fn(&Path) -> Vec<S>, key: impl Fn(&S) -> K) -> Vec<(PathBuf, Vec<S>)> {
    let mut seen: Vec<K> = Vec::new();
    let mut out: Vec<(PathBuf, Vec<S>)> = Vec::new();
    for root in roots {
        if out.iter().any(|(known, _)| dove_os::paths::same_path(known, root)) {
            continue;
        }
        let found: Vec<S> = of(root)
            .into_iter()
            .filter(|item| {
                let key = key(item);
                let new = !seen.contains(&key);
                if new {
                    seen.push(key);
                }
                new
            })
            .collect();
        if !found.is_empty() {
            out.push((root.clone(), found));
        }
    }
    out
}

/// How the question names `at_work`: each project with its agents at work
/// (a team's each count) and where they work.
fn working(at_work: &[AtWork], cx: &App) -> Vec<Working> {
    at_work
        .iter()
        .map(|work| {
            let mut working = Working::new(start::name_of(&work.root));
            for session in &work.sessions {
                // Outside the project's folder: in its task worktree.
                let own_branch = !dove_os::paths::within(&work.root, session.read(cx).cwd());
                working.add(tasks::summarize(session, cx).agents_on_it().max(1), own_branch);
            }
            working
        })
        .collect()
}

/// The tasks waiting for a free slot in each of `roots`, by project name,
/// each counted once; projects with none are left out.
fn waiting_by_project(roots: &[PathBuf], cx: &App) -> Vec<(String, usize)> {
    let held = crate::ai::queue::held_sessions(cx);
    let of = |root: &Path| {
        let ours = tasks::in_project(root);
        held.iter().filter(|session| ours(session.read(cx).cwd())).cloned().collect()
    };
    by_project(roots, of, Entity::entity_id).into_iter().map(|(root, sessions)| (start::name_of(&root), sessions.len())).collect()
}

/// Whether closing a window should mark the tray to keep Dove running: only
/// when this is the last open project window, so closing a secondary window
/// does not leave stale tray flags behind for a later close.
fn should_keep_tray_on_close(answer: OnClose, closing: Closing, open_project_windows: usize) -> bool {
    closing == Closing::Window && matches!(answer, OnClose::Keep | OnClose::Pause) && open_project_windows <= 1
}

/// Do with the agents `at_work` what the close was told.
fn agents_on_close(answer: OnClose, closing: Closing, at_work: &[AtWork], cx: &mut App) {
    if should_keep_tray_on_close(answer, closing, project_windows(cx).len()) {
        crate::notify::tray::keep_on_close(answer == OnClose::Pause, cx);
    }
    for work in at_work {
        for session in &work.sessions {
            match answer {
                OnClose::Keep => {}
                OnClose::Pause => {
                    tasks::pause(session, None, cx);
                    cx.default_global::<PausedOnClose>().0.push((work.root.clone(), session.downgrade()));
                }
                OnClose::Stop => session.update(cx, |session, cx| session.cancel(cx)),
            }
        }
    }
}

/// What a close asks before anything goes: files with unsaved changes
/// first, then agents still at work.
#[derive(Debug, PartialEq, Eq)]
enum CloseAsk {
    Unsaved,
    Agents,
    Nothing,
}

/// What a close with `unsaved` changed files and `running` agents asks
/// first.
fn close_ask(unsaved: usize, running: usize) -> CloseAsk {
    if unsaved > 0 {
        CloseAsk::Unsaved
    } else if running > 0 {
        CloseAsk::Agents
    } else {
        CloseAsk::Nothing
    }
}

/// The close the unsaved files' question holds up.
enum Then {
    Project(PathBuf),
    /// The project moves to a window of its own.
    NewWindow(PathBuf),
    Window,
    Quit,
}

/// The unsaved files' question, for the files `names`.
fn unsaved_title(names: &[String]) -> String {
    match names {
        [one] => format!("Save changes to {one}?"),
        _ => format!("Save changes to {} files?", names.len()),
    }
}

/// How long Save All waits for the files to be written (a save formats
/// first for up to 3 s) before the close stops.
const UNSAVED_SAVE_WAIT: Duration = Duration::from_secs(5);

/// A quit (or restart) under way: what it does once every window has
/// answered, and the shells that have.
struct Quitting {
    then: Option<Box<dyn FnOnce(&mut App)>>,
    answered: Vec<EntityId>,
    /// The agents of every window were asked about (once, for all).
    agents_asked: bool,
}

impl Global for Quitting {}

/// Quit Dove, or do `then` in its place (a restart): every window asks
/// first about its unsaved files, then one question asks about the agents
/// at work in all of them, and Cancel in any stops it.
pub fn quit_then(then: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    begin_quit(then, continue_quit, cx);
}

/// Start a quit that does `then` once every window has answered, asking
/// them with `ask`. Not at once: Quit comes from a key or the menu while
/// GPUI holds the window it reached, which can't be asked until it is back.
fn begin_quit(then: impl FnOnce(&mut App) + 'static, ask: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    // A question of this quit is already open.
    if cx.has_global::<Quitting>() {
        return;
    }
    cx.set_global(Quitting { then: Some(Box::new(then)), answered: Vec::new(), agents_asked: false });
    cx.defer(ask);
}

/// Ask the next window that has unsaved files; once none has, ask once
/// about the agents at work in every window; once answered, quit.
fn continue_quit(cx: &mut App) {
    if !cx.has_global::<Quitting>() {
        return;
    }
    let shells: Vec<(AnyWindowHandle, Entity<ProjectShell>)> = cx
        .try_global::<Shells>()
        .map(|shells| shells.0.iter().filter_map(|(handle, shell)| Some((*handle, shell.upgrade()?))).collect())
        .unwrap_or_default();
    if ask_windows(shells.clone(), |this, window, cx| this.may_close_with(false, true, window, cx), cx) {
        return;
    }
    if !std::mem::replace(&mut cx.global_mut::<Quitting>().agents_asked, true) && ask_quit_agents(&shells, cx) {
        return;
    }
    finish_quit(cx);
}

/// Ask once, in the window in front, about the agents at work in every
/// window's projects: `true` while the question is open.
fn ask_quit_agents(shells: &[(AnyWindowHandle, Entity<ProjectShell>)], cx: &mut App) -> bool {
    let roots: Vec<PathBuf> = shells.iter().flat_map(|(_, shell)| shell.read(cx).set.roots().to_vec()).collect();
    let at_work = at_work(&roots, cx);
    if at_work.is_empty() {
        return false;
    }
    // Read here, not in the shell's update below: reading the shells there
    // would read the one being updated.
    let waiting = waiting_by_project(&roots, cx);
    let front = front_window(cx);
    let Some((handle, shell)) = shells.iter().find(|(handle, _)| Some(*handle) == front).or(shells.first()).cloned() else {
        return false;
    };
    handle
        .update(cx, |_, window, cx| {
            let asking = !shell.update(cx, |this, cx| this.ask_close(Closing::Quit, None, at_work, waiting, window, cx));
            if asking {
                window.activate_window();
            }
            asking
        })
        // The window went: nothing is left to ask in.
        .unwrap_or(false)
}

/// Ask `windows` in turn whether they may close (`ready`); the first that
/// can't yet (a question is open in it) comes to the front: `true`.
fn ask_windows<T: 'static>(
    windows: Vec<(AnyWindowHandle, Entity<T>)>,
    ready: impl Fn(&mut T, &mut Window, &mut Context<T>) -> bool,
    cx: &mut App,
) -> bool {
    windows.into_iter().any(|(handle, view)| {
        handle
            .update(cx, |_, window, cx| {
                let ready = view.update(cx, |this, cx| ready(this, window, cx));
                if !ready {
                    window.activate_window();
                }
                !ready
            })
            // A window gone has nothing to ask.
            .unwrap_or(false)
    })
}

/// Every window answered: do what the quit does.
fn finish_quit(cx: &mut App) {
    let then = cx.remove_global::<Quitting>().then;
    // From here windows go with dove: the quit's own save keeps them.
    cx.set_global(QuitUnderway);
    if let Some(then) = then {
        then(cx);
    }
}

/// Every window answered and dove quits (or restarts): windows closing
/// from here are no window closed by hand.
struct QuitUnderway;

impl Global for QuitUnderway {}

/// Whether dove is quitting: a quit's questions are open, or answered.
fn quitting(cx: &App) -> bool {
    cx.has_global::<Quitting>() || cx.has_global::<QuitUnderway>()
}

/// What the other windows are once window `id` closed by hand, for the
/// next launch to open again; `None` while dove quits, when the quit's own
/// save (every window, this one too) keeps them and nothing changes here.
fn kept_after_close(id: EntityId, cx: &mut App) -> Option<Vec<model::WindowProjects>> {
    if quitting(cx) {
        return None;
    }
    let windows = cx.default_global::<WindowSets>();
    forget_window(&mut windows.0, &id);
    Some(windows_to_keep(&windows.0))
}

/// The shell `id` answered for the quit: go on with it.
fn quit_answered(id: EntityId, cx: &mut App) {
    if cx.has_global::<Quitting>() {
        cx.global_mut::<Quitting>().answered.push(id);
    }
    // Out of the shell's update, which asking the next window needs.
    cx.defer(continue_quit);
}

/// Cancel answered a question of the quit: Dove stays.
fn quit_cancelled(cx: &mut App) {
    if cx.has_global::<Quitting>() {
        cx.remove_global::<Quitting>();
    }
}

/// Undo a quit whose final action failed (for example, an in-app update that
/// couldn't apply) so Dove stays open and manual window closes persist again.
pub fn abort_quit(cx: &mut App) {
    if cx.has_global::<QuitUnderway>() {
        cx.remove_global::<QuitUnderway>();
    }
    if cx.has_global::<Quitting>() {
        cx.remove_global::<Quitting>();
    }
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
        if !out.iter().any(|kept| dove_os::paths::same_path(&kept.path, &project.path)) {
            out.push(project);
        }
    }
    out.truncate(model::MAX_RECENT);
    out
}

impl Render for ProjectShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.shown_workspace().clone();
        if self.drop_target.is_some() && !cx.has_active_drag() {
            self.drop_target = None;
        }
        let status_bar = self.shown_workspace().read(cx).status_bar_shown();
        let content_layer = |child: AnyElement| {
            div()
                .absolute()
                .top(crate::shell::top_bar::HEIGHT + px(1.))
                .bottom(if status_bar { crate::shell::status_bar::HEIGHT + px(1.) } else { px(0.) })
                .left_0()
                .right_0()
                .child(child)
        };
        let modal = self.modal.as_ref().map(|(modal, _)| {
            let view: AnyElement = match modal {
                Modal::Clone(dialog) => dialog.clone().into_any_element(),
                Modal::NewProject(dialog) => dialog.clone().into_any_element(),
                Modal::Bring(dialog) => dialog.clone().into_any_element(),
                Modal::CloseAgents(dialog) => dialog.clone().into_any_element(),
            };
            let this = cx.entity().downgrade();
            content_layer(
                ui::scrim("projects-scrim", view, &tokens(cx), move |window, cx| {
                    let _ = this.update(cx, |this, cx| this.dismiss_modal(window, cx));
                })
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                        cx.stop_propagation();
                        this.dismiss_modal(window, cx);
                    }
                }))
                .into_any_element(),
            )
        });
        let drop = self.render_drop(cx).map(content_layer);
        crate::image_cache::element(cx).size_full().child(
            div()
                .id("dove-projects")
                .relative()
                .size_full()
                .on_action(cx.listener(|this, _: &ProjectSwitcher, window, cx| this.toggle_picker(window, cx)))
                .on_action(cx.listener(|this, _: &AllProjects, window, cx| this.toggle_dashboard(window, cx)))
                .on_action(cx.listener(|this, _: &NewWindow, window, cx| this.new_window(window, cx)))
                .on_action(cx.listener(|this, _: &CloseDialog, window, cx| this.dismiss_modal(window, cx)))
                .on_action(cx.listener(|this, _: &NewProject, window, cx| this.show_new_project(window, cx)))
                .on_action(cx.listener(|this, _: &CloneFromGitHub, window, cx| this.show_clone(None, window, cx)))
                .on_action(cx.listener(|this, _: &ShowFirstRun, window, cx| this.show_first_run(window, cx)))
                .on_action(cx.listener(|this, _: &CloseWindow, window, cx| {
                    if this.may_close(window, cx) {
                        this.closing_window(cx);
                        window.remove_window();
                    }
                }))
                .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let folder = event.drag(cx).paths().iter().find(|path| path.is_dir()).cloned();
                    if this.drop_target != folder {
                        this.drop_target = folder;
                        cx.notify();
                    }
                }))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| this.dropped(paths, window, cx)))
                // Close reaches the window only when no pane group took it: no
                // pane has focus. With no pane left, Cmd+W closes the window on
                // macOS, as in other Mac apps.
                .on_action(cx.listener(|this, _: &ClosePanel, window, cx| {
                    if cfg!(target_os = "macos") && !this.shown_workspace().read(cx).has_panes(cx) && this.may_close(window, cx) {
                        this.closing_window(cx);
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
                .child(shown)
                .children(drop)
                .children(modal)
                .children(self.render_notice(cx)),
        )
    }
}

#[cfg(test)]
mod close_tests {
    use super::{
        CloseAsk, Closing, OnClose, agents_on_close, ask_windows, begin_quit, close_ask, finish_quit, should_keep_tray_on_close,
        unsaved_title,
    };

    /// The quit's agents question opens inside the shell's update (as
    /// `ask_quit_agents` opens it): nothing it does may read the shells,
    /// which would read the one being updated and panic.
    #[test]
    fn the_quit_question_opens_inside_the_shells_update() {
        use gpui_kit::{px, size};
        const CHILD: &str = "DOVE_QUIT_QUESTION_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-quit-question-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "projects::close_tests::the_quit_question_opens_inside_the_shells_update", "--nocapture"])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let root = std::path::PathBuf::from(home).join("project");
        std::fs::create_dir_all(&root).unwrap();
        let cx = gpui_test::TestAppContext::single();
        let handle = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::chrome::confirm::init(cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            super::open_window(super::OpenSet::new(root), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell = cx
            .update(|cx| cx.global::<super::Shells>().0.iter().find(|(known, _)| *known == handle).and_then(|(_, shell)| shell.upgrade()))
            .expect("the window is a project window");
        let asked = cx.update(|cx| {
            handle
                .update(cx, |_, window, cx| {
                    let waiting = vec![("project".to_string(), 2)];
                    !shell.update(cx, |this, cx| this.ask_close(super::Closing::Quit, None, Vec::new(), waiting, window, cx))
                })
                .expect("the window is open")
        });
        cx.run_until_parked();
        assert!(asked, "the question opened");
        assert!(cx.update(|cx| matches!(shell.read(cx).modal, Some((super::Modal::CloseAgents(_), _)))), "the shell shows it");
    }

    #[test]
    fn unsaved_files_ask_before_agents() {
        assert_eq!(close_ask(2, 3), CloseAsk::Unsaved, "unsaved files ask first, agents after");
        assert_eq!(close_ask(1, 0), CloseAsk::Unsaved);
        assert_eq!(close_ask(0, 1), CloseAsk::Agents);
        assert_eq!(close_ask(0, 0), CloseAsk::Nothing, "nothing to lose: it closes at once");
    }

    #[test]
    fn tray_keep_on_close_only_applies_to_last_project_window() {
        assert!(should_keep_tray_on_close(OnClose::Keep, Closing::Window, 1));
        assert!(should_keep_tray_on_close(OnClose::Pause, Closing::Window, 1));
        assert!(!should_keep_tray_on_close(OnClose::Stop, Closing::Window, 1));
        assert!(!should_keep_tray_on_close(OnClose::Keep, Closing::Window, 2));
        assert!(!should_keep_tray_on_close(OnClose::Pause, Closing::Window, 2));
        assert!(!should_keep_tray_on_close(OnClose::Keep, Closing::Project, 1));
        assert!(!should_keep_tray_on_close(OnClose::Pause, Closing::Quit, 1));
    }

    #[test]
    fn agents_on_close_skips_tray_keep_flags_when_another_project_window_is_open() {
        use gpui_kit::{px, size};
        const CHILD: &str = "DOVE_TRAY_KEEP_MULTI_WINDOW_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-tray-keep-multi-window-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "projects::close_tests::agents_on_close_skips_tray_keep_flags_when_another_project_window_is_open",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let root_a = std::path::PathBuf::from(&home).join("project-a");
        let root_b = std::path::PathBuf::from(home).join("project-b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        let cx = gpui_test::TestAppContext::single();
        let (first, _second) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::chrome::confirm::init(cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            let first = super::open_window(super::OpenSet::new(root_a), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows");
            let second = super::open_window(super::OpenSet::new(root_b), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows");
            (first, second)
        });
        cx.run_until_parked();

        // With two project windows open, closing one with Keep or Pause must not set tray keep flags.
        cx.update(|cx| {
            assert_eq!(super::project_windows(cx).len(), 2);
            agents_on_close(OnClose::Keep, Closing::Window, &[], cx);
            assert_eq!(crate::notify::tray::keep_flags(cx), (false, false));
            agents_on_close(OnClose::Pause, Closing::Window, &[], cx);
            assert_eq!(crate::notify::tray::keep_flags(cx), (false, false));
            let _ = first.update(cx, |_, window, _| window.remove_window());
        });
        cx.run_until_parked();

        // Once only the last project window remains, Keep/Pause sets the tray flags.
        cx.update(|cx| {
            assert_eq!(super::project_windows(cx).len(), 1);
            agents_on_close(OnClose::Keep, Closing::Window, &[], cx);
            assert_eq!(crate::notify::tray::keep_flags(cx), (true, false));
            agents_on_close(OnClose::Pause, Closing::Window, &[], cx);
            assert_eq!(crate::notify::tray::keep_flags(cx), (true, true));
        });
    }

    /// Window 1 holds minecraft-clone (1 task) and chip8-emu (a team's
    /// task); window 2 wasm-interp: each counts its own, once.
    #[test]
    fn agents_count_in_their_own_project() {
        use std::path::{Path, PathBuf};
        let roots: Vec<PathBuf> =
            ["/p/minecraft-clone", "/p/chip8-emu", "/p/idle", "/p/wasm-interp", "/p/chip8-emu"].iter().map(PathBuf::from).collect();
        let of = |root: &Path| -> Vec<&'static str> {
            match root.file_name().and_then(|name| name.to_str()) {
                Some("minecraft-clone") => vec!["mc-task"],
                Some("chip8-emu") => vec!["chip8-team"],
                Some("wasm-interp") => vec!["wasm-task", "mc-task"],
                _ => Vec::new(),
            }
        };
        let found = super::by_project(&roots, of, |task| *task);
        let found: Vec<(&str, Vec<&str>)> = found
            .iter()
            .map(|(root, tasks)| (root.file_name().and_then(|name| name.to_str()).unwrap_or_default(), tasks.clone()))
            .collect();
        assert_eq!(
            found,
            [("minecraft-clone", vec!["mc-task"]), ("chip8-emu", vec!["chip8-team"]), ("wasm-interp", vec!["wasm-task"])],
            "a project open twice and a task seen twice count once; an idle project is left out"
        );
    }

    #[test]
    fn the_unsaved_question_names_one_file_or_counts_them() {
        assert_eq!(unsaved_title(&["main.rs".into()]), "Save changes to main.rs?");
        assert_eq!(unsaved_title(&["a.rs".into(), "b.rs".into()]), "Save changes to 2 files?");
    }

    /// Cmd+Q reaches Quit while GPUI holds the window it was pressed in:
    /// that window still asks, and its open question holds the quit.
    #[test]
    fn a_quit_from_inside_a_window_asks_that_window() {
        use gpui_kit::{AnyWindowHandle, AppContext as _, EmptyView, WindowOptions};
        use std::{cell::Cell, rc::Rc};
        let cx = gpui_test::TestAppContext::single();
        let window: AnyWindowHandle = cx
            .update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| EmptyView)))
            .expect("the test platform opens windows")
            .into();
        let asked = cx.update(|cx| cx.new(|_| false));
        let quit = Rc::new(Cell::new(false));
        cx.update(|cx| {
            window
                .update(cx, |_, _, cx| {
                    let (asked, quit) = (asked.clone(), quit.clone());
                    let ask = move |cx: &mut gpui_kit::App| {
                        let windows = vec![(window, asked)];
                        if !ask_windows(windows, |asked, _, _| std::mem::replace(asked, true), cx) {
                            finish_quit(cx);
                        }
                    };
                    begin_quit(move |_| quit.set(true), ask, cx);
                })
                .expect("the window is open")
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| *asked.read(cx)), "the window the quit came from was asked");
        assert!(!quit.get(), "its open question holds the quit");
    }

    #[test]
    fn open_elsewhere_never_double_leases_self_across_windows() {
        use gpui_kit::{px, size};
        const CHILD: &str = "DOVE_OPEN_ELSEWHERE_DOUBLE_LEASE_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-open-elsewhere-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "projects::close_tests::open_elsewhere_never_double_leases_self_across_windows", "--nocapture"])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let root_a = std::path::PathBuf::from(&home).join("project-a");
        let root_b = std::path::PathBuf::from(&home).join("project-b");
        let root_c = std::path::PathBuf::from(&home).join("project-c");
        for root in [&root_a, &root_b, &root_c] {
            std::fs::create_dir_all(root).unwrap();
        }
        let cx = gpui_test::TestAppContext::single();
        let (first, second) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::chrome::confirm::init(cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            let mut set_a = super::OpenSet::new(root_a.clone());
            set_a.open(root_c.clone());
            set_a.activate(0);
            let first = super::open_window(set_a, false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows");
            let second =
                super::open_window(super::OpenSet::new(root_b.clone()), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                    .expect("the test platform opens windows");
            (first, second)
        });
        cx.run_until_parked();
        cx.background_executor.advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        let shell_a = cx
            .update(|cx| cx.global::<super::Shells>().0.iter().find(|(known, _)| *known == first).and_then(|(_, shell)| shell.upgrade()))
            .expect("first window has a shell");
        // Even if `open_elsewhere` is invoked while updating `shell_a` with another window's handle,
        // it must skip `shell_a` by entity ID rather than trying to read itself and panicking.
        let found = cx.update(|cx| {
            second
                .update(cx, |_, window_b, cx| shell_a.update(cx, |this, cx| this.open_elsewhere(&root_a, window_b, cx)))
                .expect("second window is open")
        });
        assert_eq!(found, None, "a shell must never read itself as another window");
        assert!(
            cx.update(|cx| shell_a.read(cx).set.position(&root_c).is_some()),
            "inactive saved project should remain registered in the owning window"
        );
        assert!(
            cx.update(|cx| shell_a.read(cx).projects[0].is_some() && shell_a.read(cx).projects[1].is_none()),
            "inactive saved project stays dormant until activated"
        );
        use std::{cell::RefCell, rc::Rc};
        let opened = Rc::new(RefCell::new(Vec::new()));
        for root in [root_a.clone(), root_b.clone(), root_c.clone(), root_a.join("missing")] {
            let opened = opened.clone();
            cx.update(|cx| {
                first
                    .update(cx, |_, window, cx| {
                        shell_a.update(cx, |shell, cx| shell.show_dashboard(window, cx));
                        super::open_project_content(root, window, cx, move |workspace, window, cx| {
                            opened.borrow_mut().push((workspace.root(cx), window.window_handle()));
                        });
                    })
                    .expect("first window is open");
            });
            cx.run_until_parked();
        }
        assert_eq!(*opened.borrow(), [(root_a.clone(), first), (root_b.clone(), second), (root_c.clone(), first)]);
        cx.update(|cx| {
            let shell = shell_a.read(cx);
            assert!(shell.projects[1].is_some(), "a content destination hydrates its dormant workspace");
            assert_eq!(shell.set.active_root(), Some(root_c.as_path()));
            assert!(shell.dashboard_shown, "an unavailable destination leaves All Projects in place");
        });
        // Closing the active project while another dormant project remains
        // hydrates the newly active project cleanly.
        let root_d = std::path::PathBuf::from(&home).join("project-d");
        std::fs::create_dir_all(&root_d).unwrap();
        let third = cx.update(|cx| {
            let mut set_d = super::OpenSet::new(root_d.clone());
            set_d.open(root_c.clone());
            set_d.activate(0);
            super::open_window(set_d, false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell_d = cx
            .update(|cx| cx.global::<super::Shells>().0.iter().find(|(known, _)| *known == third).and_then(|(_, shell)| shell.upgrade()))
            .expect("third window has a shell");
        assert!(cx.update(|cx| shell_d.read(cx).projects[0].is_some() && shell_d.read(cx).projects[1].is_none()));
        cx.update(|cx| {
            third.update(cx, |_, window, cx| shell_d.update(cx, |this, cx| this.close_now(0, window, cx))).expect("third window is open");
        });
        cx.run_until_parked();
        assert!(
            cx.update(|cx| shell_d.read(cx).projects.len() == 1 && shell_d.read(cx).projects[0].is_some()),
            "closing the active project hydrates the newly active dormant project"
        );
    }

    /// #820: the project picker's X closes a project of this window, or of
    /// another one, and the picker stays open for the next.
    #[test]
    fn the_pickers_x_closes_a_project_in_the_window_that_has_it() {
        use gpui_kit::{px, size};
        const CHILD: &str = "DOVE_PICKER_CLOSE_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-picker-close-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "projects::close_tests::the_pickers_x_closes_a_project_in_the_window_that_has_it", "--nocapture"])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let [shown, behind, there, theirs] = ["shown", "behind", "there", "theirs"].map(|name| {
            let root = std::path::PathBuf::from(&home).join(name);
            std::fs::create_dir_all(&root).unwrap();
            root
        });
        let cx = gpui_test::TestAppContext::single();
        let (here, other) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::chrome::confirm::init(cx);
            crate::agents::AgentStore::init(cx);
            crate::panes::register(cx);
            let mut open = |first: &std::path::PathBuf, second: &std::path::PathBuf| {
                let mut set = super::OpenSet::new(first.clone());
                set.open(second.clone());
                set.activate(0);
                super::open_window(set, false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                    .expect("the test platform opens windows")
            };
            (open(&shown, &behind), open(&theirs, &there))
        });
        cx.run_until_parked();
        let shell = |handle| {
            cx.update(|cx| cx.global::<super::Shells>().0.iter().find(|(known, _)| *known == handle).and_then(|(_, shell)| shell.upgrade()))
                .expect("the window is a project window")
        };
        let (shell_here, shell_other) = (shell(here), shell(other));
        let on_here = |run: &dyn Fn(&mut super::ProjectShell, &mut gpui_kit::Window, &mut gpui_kit::Context<super::ProjectShell>)| {
            cx.update(|cx| {
                here.update(cx, |_, window, cx| shell_here.update(cx, |this, cx| run(this, window, cx))).expect("the window is open")
            });
            cx.run_until_parked();
        };
        on_here(&|this, window, cx| this.toggle_picker(window, cx));
        assert!(cx.update(|cx| shell_here.read(cx).picker_shown(cx)), "the picker opened");

        on_here(&|this, window, cx| this.close_listed(behind.clone(), window, cx));
        assert_eq!(cx.update(|cx| shell_here.read(cx).set.roots().to_vec()), std::slice::from_ref(&shown));
        on_here(&|this, window, cx| this.close_listed(there.clone(), window, cx));
        assert_eq!(cx.update(|cx| shell_other.read(cx).set.roots().to_vec()), std::slice::from_ref(&theirs));
        assert_eq!(cx.update(|cx| shell_here.read(cx).set.roots().to_vec()), [shown], "this window keeps its own");
        assert!(cx.update(|cx| shell_here.read(cx).picker_shown(cx)), "the picker stays open");
    }
}

#[cfg(all(test, unix))]
mod root_tests {
    use super::{forget_window, model::WindowProjects, project_root, windows_to_keep};

    /// A window closed before a quit with no window left open (macOS) is
    /// left out of what the next launch opens again; the main window's
    /// projects and an empty window are never among them.
    #[test]
    fn a_window_closed_before_the_quit_doesnt_come_back() {
        let window = |root: &str| WindowProjects { open: vec![root.into()], active: Some(root.into()) };
        let mut sets =
            vec![(1, true, window("/main")), (2, false, window("/a")), (3, false, window("/b")), (4, false, WindowProjects::default())];
        assert_eq!(windows_to_keep(&sets), [window("/a"), window("/b")]);
        forget_window(&mut sets, &2);
        assert_eq!(windows_to_keep(&sets), [window("/b")]);
        forget_window(&mut sets, &3);
        assert!(windows_to_keep(&sets).is_empty(), "the last other window closed: none comes back");
    }

    /// A window closed by hand leaves the others to come back; one closing
    /// while dove quits changes nothing: the quit's own save keeps every
    /// window, whatever the platform does with them as it quits.
    #[test]
    fn a_window_closing_while_dove_quits_leaves_the_kept_windows_alone() {
        use gpui_kit::AppContext as _;
        let window = |root: &str| WindowProjects { open: vec![root.into()], active: Some(root.into()) };
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let (a, b) = (cx.new(|_| ()).entity_id(), cx.new(|_| ()).entity_id());
            cx.set_global(super::WindowSets(vec![(a, false, window("/a")), (b, false, window("/b"))]));
            assert_eq!(super::kept_after_close(a, cx), Some(vec![window("/b")]), "closed by hand");
            super::begin_quit(|_| {}, |_| {}, cx);
            assert_eq!(super::kept_after_close(b, cx), None, "a quit's questions are open");
            super::finish_quit(cx);
            assert_eq!(super::kept_after_close(b, cx), None, "the quit goes on");
            assert_eq!(super::windows_to_keep(&cx.global::<super::WindowSets>().0), [window("/b")], "still kept for the quit's save");
        });
    }

    #[test]
    fn a_folder_reached_through_a_symlink_opens_as_the_folder() {
        let dir = std::env::temp_dir().join(format!("dove-project-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = dir.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let root = project_root(&real);
        assert_eq!(project_root(&link), root, "the symlink is the folder it leads to");
        assert!(!root.is_symlink());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod live_share_tests {
    use std::path::{Path, PathBuf};

    use gpui_kit::{px, size};

    fn init_git_repo(dir: &Path) -> PathBuf {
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
        crate::workspace::dunce_canonical(dir)
    }

    fn init_test_app(cx: &mut gpui_kit::App) {
        crate::settings::state::update(|stored| stored.first_run_done = true);
        gpui_kit::init(cx);
        crate::theme::init(crate::theme::ThemeKey::dark(), cx);
        crate::chrome::confirm::init(cx);
        crate::agents::AgentStore::init(cx);
        crate::panes::register(cx);
        crate::live_share::init(cx);
    }

    fn shell_for(handle: gpui_kit::AnyWindowHandle, cx: &gpui_test::TestAppContext) -> gpui_kit::Entity<super::ProjectShell> {
        cx.update(|cx| cx.global::<super::Shells>().0.iter().find(|(known, _)| *known == handle).and_then(|(_, shell)| shell.upgrade()))
            .expect("the window is a project window")
    }

    /// Issue #950: Live Share prevents dehydration of its shared project (both
    /// while starting and while active), lets unrelated projects dehydrate
    /// normally via LRU across 4 open projects, and re-allows dehydration once
    /// Live Share ends.
    #[test]
    fn live_share_prevents_dehydration_while_unrelated_projects_dehydrate() {
        const CHILD: &str = "DOVE_LIVE_SHARE_DEHYDRATE_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-ls-dehydrate-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "projects::live_share_tests::live_share_prevents_dehydration_while_unrelated_projects_dehydrate",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let home = PathBuf::from(home);
        let [repo_0, repo_1, repo_2, repo_3] = ["repo-0", "repo-1", "repo-2", "repo-3"].map(|name| init_git_repo(&home.join(name)));

        let cx = gpui_test::TestAppContext::single();
        let handle = cx.update(|cx| {
            init_test_app(cx);
            super::open_window(super::OpenSet::new(repo_0.clone()), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell = shell_for(handle, &cx);

        // Open repo_1 so we can check shared vs unrelated projects side by side.
        cx.update(|cx| {
            handle.update(cx, |_, window, cx| shell.update(cx, |this, cx| this.open(repo_1.clone(), window, cx))).unwrap();
        });
        cx.run_until_parked();

        let (ws_0, proj_0, ws_1) = cx.update(|cx| {
            let shell = shell.read(cx);
            let p0 = shell.projects[0].as_ref().unwrap();
            let p1 = shell.projects[1].as_ref().unwrap();
            (p0.workspace.clone(), p0.project.clone(), p1.workspace.clone())
        });
        let orig_proj_0_id = proj_0.entity_id();

        // With Live Share off, both clean workspaces can dehydrate.
        cx.update(|cx| {
            assert!(ws_0.read(cx).can_dehydrate(cx), "clean project can dehydrate when Live Share is off");
            assert!(ws_1.read(cx).can_dehydrate(cx));
        });

        // While Live Share is starting on repo_0, repo_0 cannot dehydrate while repo_1 still can.
        cx.update(|cx| {
            crate::live_share::install_test_starting(repo_0.clone(), &proj_0, dove_share::Role::Guest, cx);
            assert!(!ws_0.read(cx).can_dehydrate(cx), "project must not dehydrate while Live Share is starting");
            assert!(ws_1.read(cx).can_dehydrate(cx), "unrelated project can still dehydrate while Live Share is starting");
        });

        // While Live Share is active on repo_0, repo_0 cannot dehydrate while repo_1 still can.
        let _session = cx.update(|cx| {
            let session = crate::live_share::install_test_live(repo_0.clone(), &proj_0, cx);
            assert!(!ws_0.read(cx).can_dehydrate(cx), "project must not dehydrate while Live Share is active");
            assert!(ws_1.read(cx).can_dehydrate(cx), "unrelated project can still dehydrate while Live Share is active");
            session
        });
        cx.run_until_parked();

        // Opening repo_2 and repo_3 reaches 4 projects (> MAX_HYDRATED_PROJECTS = 3):
        // repo_0 (shared) MUST stay hydrated while repo_1 (oldest non-shared idle project) dehydrates.
        for repo in [&repo_2, &repo_3] {
            cx.update(|cx| {
                handle.update(cx, |_, window, cx| shell.update(cx, |this, cx| this.open(repo.clone(), window, cx))).unwrap();
            });
            cx.run_until_parked();
        }
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert_eq!(shell.projects.iter().filter(|slot| slot.is_some()).count(), super::MAX_HYDRATED_PROJECTS);
            assert!(shell.projects[0].is_some(), "Live Share project must stay hydrated during LRU dehydration");
            assert!(shell.projects[1].is_none(), "oldest non-shared idle project should dehydrate instead");
            assert!(shell.projects[2].is_some());
            assert!(shell.projects[3].is_some());
            assert_eq!(
                crate::live_share::watched_project_id(cx),
                Some(orig_proj_0_id),
                "Live Share must still watch Project 0's original entity"
            );
        });

        // Once Live Share ends, repo_0 can dehydrate again when repo_1 rehydrates.
        cx.update(|cx| {
            crate::live_share::stop(cx);
            assert!(ws_0.read(cx).can_dehydrate(cx), "project can dehydrate again once Live Share ends");
        });
        cx.run_until_parked();
        drop(ws_0);
        drop(proj_0);
        drop(ws_1);

        cx.update(|cx| {
            handle.update(cx, |_, window, cx| shell.update(cx, |this, cx| this.activate(1, window, cx))).unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let shell = shell.read(cx);
            assert!(shell.projects[0].is_none(), "Project 0 dehydrates via LRU once Live Share has ended");
            assert!(shell.projects[1].is_some());
        });
    }

    /// Issue #950: a workspace opened on a subdirectory of the shared git repo
    /// is protected from dehydration, and rehydrating a project via
    /// `ensure_hydrated` automatically re-attaches Live Share's watcher as
    /// defense-in-depth.
    #[test]
    fn rehydration_reattaches_live_share_and_subdirectory_repo_is_protected() {
        const CHILD: &str = "DOVE_LIVE_SHARE_REHYDRATE_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-ls-rehydrate-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "projects::live_share_tests::rehydration_reattaches_live_share_and_subdirectory_repo_is_protected",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let home = PathBuf::from(home);
        let repo_0 = init_git_repo(&home.join("repo-0"));
        let sub_0 = repo_0.join("subdir");
        std::fs::create_dir_all(&sub_0).unwrap();
        let repo_1 = init_git_repo(&home.join("repo-1"));

        let cx = gpui_test::TestAppContext::single();
        let handle = cx.update(|cx| {
            init_test_app(cx);
            super::open_window(super::OpenSet::new(sub_0.clone()), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell = shell_for(handle, &cx);

        let (orig_proj_id, _session) = cx.update(|cx| {
            let (ws, proj) = {
                let open = shell.read(cx).projects[0].as_ref().unwrap();
                (open.workspace.clone(), open.project.clone())
            };
            let session = crate::live_share::install_test_live(repo_0.clone(), &proj, cx);
            assert!(!ws.read(cx).can_dehydrate(cx), "subdirectory workspace of the shared repo must not dehydrate");
            (proj.entity_id(), session)
        });
        cx.run_until_parked();

        // Switch away to repo_1 so PaneDeps no longer holds slot 0's Project,
        // force-drop slot 0, and rehydrate via `ensure_hydrated`.
        cx.update(|cx| {
            handle.update(cx, |_, window, cx| shell.update(cx, |this, cx| this.open(repo_1.clone(), window, cx))).unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            shell.update(cx, |this, _| {
                this.projects[0] = None;
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            handle.update(cx, |_, window, cx| shell.update(cx, |this, cx| this.ensure_hydrated(0, window, cx))).unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let hydrated_id = shell.read(cx).projects[0].as_ref().unwrap().project.entity_id();
            assert_ne!(hydrated_id, orig_proj_id, "rehydration builds a new Project entity");
            assert_eq!(
                crate::live_share::watched_project_id(cx),
                Some(hydrated_id),
                "rehydration re-attaches Live Share's watcher to the new Project entity"
            );
            crate::live_share::stop(cx);
        });
        cx.run_until_parked();
    }

    /// Issue #950: `Workspace::switch_folder` cleanly stops Live Share with a
    /// user notice when no other open project holds the shared repo, or rebinds
    /// Live Share's watcher to another open hydrated project that still holds it.
    #[test]
    fn switch_folder_ends_live_share_with_notice_or_rebinds_to_another_open_project() {
        const CHILD: &str = "DOVE_LIVE_SHARE_SWITCH_FOLDER_TEST_CHILD";
        let Some(home) = std::env::var_os(CHILD) else {
            let home = std::env::temp_dir().join(format!("dove-ls-switch-folder-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "projects::live_share_tests::switch_folder_ends_live_share_with_notice_or_rebinds_to_another_open_project",
                    "--nocapture",
                ])
                .env(CHILD, &home)
                .env(dove_home::OVERRIDE, &home)
                .env("DOVE_AUTOMATION", "1")
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success(), "the child test failed");
            return;
        };
        let home = PathBuf::from(home);
        let repo_a = init_git_repo(&home.join("repo-a"));
        let repo_b = init_git_repo(&home.join("repo-b"));
        let sub_a = repo_a.join("sub");
        std::fs::create_dir_all(&sub_a).unwrap();

        let cx = gpui_test::TestAppContext::single();
        let win_1 = cx.update(|cx| {
            init_test_app(cx);
            super::open_window(super::OpenSet::new(repo_a.clone()), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell_1 = shell_for(win_1, &cx);

        // 1. Single window holding Repo A: switching folder to Repo B ends Live Share
        //    and delivers a clear notice to the user.
        let (ws_1, proj_1) = cx.update(|cx| {
            let open = shell_1.read(cx).projects[0].as_ref().unwrap();
            (open.workspace.clone(), open.project.clone())
        });
        let _session_1 = cx.update(|cx| crate::live_share::install_test_live(repo_a.clone(), &proj_1, cx));
        cx.run_until_parked();

        cx.update(|cx| {
            win_1.update(cx, |_, window, cx| ws_1.update(cx, |ws, cx| ws.switch_folder(repo_b.clone(), window, cx))).unwrap();
        });
        cx.run_until_parked();

        cx.update(|cx| {
            assert!(!crate::live_share::is_on(cx), "switch_folder must end Live Share when no other project holds the old repo");
            assert_eq!(crate::live_share::watched_project_id(cx), None);
            let service = crate::live_share::service(cx).unwrap();
            assert!(matches!(
                service.read(cx).state(),
                crate::live_share::State::Ended(reason) if reason.as_ref() == crate::live_share::FOLDER_SWITCHED_REASON
            ));
            let expected_notice = format!("Live Share: {}", crate::live_share::FOLDER_SWITCHED_REASON);
            assert!(
                proj_1.read(cx).notices().iter().any(|notice| notice.text.as_ref() == expected_notice),
                "expected user notice `{expected_notice}`, got {:?}",
                proj_1.read(cx).notices()
            );
        });

        // 2. Two windows holding Repo A (win_1 at repo_a, win_2 at repo_a/sub):
        //    switching win_1 away to Repo B rebinds Live Share cleanly to win_2 instead
        //    of watching Repo B or dropping the session.
        cx.update(|cx| {
            win_1.update(cx, |_, window, cx| ws_1.update(cx, |ws, cx| ws.switch_folder(repo_a.clone(), window, cx))).unwrap();
        });
        cx.run_until_parked();
        let win_2 = cx.update(|cx| {
            super::open_window(super::OpenSet::new(sub_a.clone()), false, size(px(1200.), px(800.)), cx, |_, _| {}, |_, _, _| {})
                .expect("the test platform opens windows")
        });
        cx.run_until_parked();
        let shell_2 = shell_for(win_2, &cx);
        let proj_2_id = cx.update(|cx| shell_2.read(cx).projects[0].as_ref().unwrap().project.entity_id());

        let _session_2 = cx.update(|cx| crate::live_share::install_test_live(repo_a.clone(), &proj_1, cx));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| crate::live_share::watched_project_id(cx)), Some(proj_1.entity_id()));

        cx.update(|cx| {
            win_1.update(cx, |_, window, cx| ws_1.update(cx, |ws, cx| ws.switch_folder(repo_b.clone(), window, cx))).unwrap();
        });
        cx.run_until_parked();

        cx.update(|cx| {
            assert!(crate::live_share::is_on(cx), "Live Share stays active when another hydrated project holds the repo");
            assert_eq!(
                crate::live_share::watched_project_id(cx),
                Some(proj_2_id),
                "Live Share must rebind its watcher to the other project still holding Repo A"
            );
            crate::live_share::stop(cx);
        });
        cx.run_until_parked();
    }
}
