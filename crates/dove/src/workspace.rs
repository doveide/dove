//! The workspace window: the top strip, the dock of panes, the floating
//! flight bar with its agent stack and the overlays above them (flight
//! sheet, dock menu, path popover, agents popover, nest overview, settings
//! sheet, agents manager); the commands that rearrange the dock, layout
//! persistence, and the project's views (crate::views): the code layout
//! and the full-window Git, Flow, Profiler and Orchestration layouts, each
//! a dock area of its own.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::AgentInfo;
use dove_build::{Job, RunCommand};
use dove_os::paths::same_path;
use gpui_kit::component::{
    Placement, TitleBar, WindowExt as _,
    dock::{
        BasePanelView, DockArea, DockAreaState, DockArrangement, DockEvent, DockLayout, DockPlacement, DockSkin, DockState, InsertTarget,
        NodeId, PaneRef, PanelHandle, PanelId, PanelInfo, PanelState, panel_handle,
    },
    notification::{Notification, NotificationType},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::*,
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    chrome::{
        agents_manager::{AgentsManager, AgentsManagerEvent},
        nest::{NestCard, NestEvent, NestKind, NestView},
    },
    flow_editor::{FlowEditor, FlowEditorEvent},
    history::History,
    motion,
    pages::{agents::AgentsPage, run::RunPage},
    palette::{Palette, PaletteEvent, PaletteMode},
    panes::{
        PaneDeps,
        build::{self, BuildPanel, BuildsEvent},
        changes_view::{ChangesView, OpenChanges},
        file::FilePanel,
        flow::{FlowCardPanel, FlowPanel, FlowState},
        git::GitPanel,
        home_relative,
        problems::{self, ProblemsPanel},
        pull_requests::PullRequestsPanel,
        sidebar::{SidebarPanel, SidebarTab},
        skin,
        terminal::TerminalPanel,
        tests::{self as test_panes, detail::TestDetailPanel, explorer::TestsPanel, store::Request as TestRequest},
        thought_view::ThoughtPanel,
        tool_output::ToolOutputPanel,
        welcome::WelcomePanel,
    },
    project::{NoticeLevel, Project, ProjectEvent},
    settings::{self, CodeLayout, NestMode},
    shell::{Popup, ShellPopups, StatusBar, StatusInfo, TopBar, TopBarInfo, ViewTab, window_chrome},
    tasks,
    theme::{self, tokens},
    views::{self, Emptied, ViewKind, Views},
};
use dove_flow::{model::FlowId, store::FlowStore};

mod code_layout;
mod keyboard;

/// Bumped when the default layout changes incompatibly; older saved layouts
/// are then replaced by the default, kept beside it, and their files open
/// again.
const LAYOUT_VERSION: usize = 2;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(800);
/// Recently opened files kept for the dock menu.
const MAX_RECENT: usize = 10;
/// The cross-fade between two views.
const VIEW_FADE: Duration = Duration::from_millis(200);
/// dove's documentation, and where feedback goes: a new issue.
const DOCS_URL: &str = "https://github.com/doveide/dove/tree/main/docs";
const FEEDBACK_URL: &str = "https://github.com/doveide/dove/issues/new";
/// The panes of the tool views at their frames' sizes (a 1440 × 900
/// window). Every slot of a split gets its frame size, so the split keeps
/// the frame's proportions in any window (a slot left unsized would start
/// at the dock's minimum).
/// Flow board (frame 9791): the board and the card pane.
const FLOW_BOARD_WIDTH: Pixels = px(960.);
const FLOW_CARD_WIDTH: Pixels = px(452.);
/// Profiler (frame 12720): the profile over the row of Top functions and
/// Source.
const PROFILER_PROFILE_HEIGHT: Pixels = px(420.);
const PROFILER_ROW_HEIGHT: Pixels = px(346.);
const PROFILER_TOP_WIDTH: Pixels = px(700.);
const PROFILER_SOURCE_WIDTH: Pixels = px(712.);
/// Orchestration (frame 16520): the lead beside Workers over Needs you.
const ORCHESTRATION_LEAD_WIDTH: Pixels = px(520.);
const ORCHESTRATION_SIDE_WIDTH: Pixels = px(892.);
const ORCHESTRATION_WORKERS_HEIGHT: Pixels = px(500.);
const ORCHESTRATION_NEEDS_HEIGHT: Pixels = px(266.);
/// Needs you beside a Flock flow's live run: the canvas takes the rest.
const ORCHESTRATION_FLOW_NEEDS_WIDTH: Pixels = px(340.);
/// The design frames' window width, which the sizes above are for.
const FRAME_WIDTH: Pixels = px(1440.);
/// The docks sized against the window.
const DOCKS: [DockPlacement; 3] = [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom];
/// Regions in the order their blocks appear in the flight bar.
const BAR_ORDER: [DockPlacement; 4] = [DockPlacement::Left, DockPlacement::Center, DockPlacement::Right, DockPlacement::Bottom];

/// Whether a split may add a block in `placement`: the editor area and the
/// bottom panel, never a side panel (its column keeps the sidebar's width,
/// so the blocks there squeeze into slivers).
fn splits_in(placement: DockPlacement) -> bool {
    matches!(placement, DockPlacement::Center | DockPlacement::Bottom)
}

/// Files opened in the centre of a fresh layout, first match wins.
const STARTER_FILES: &[&str] = &[
    "src/main.rs",
    "src/lib.rs",
    "crates/dove/src/main.rs",
    "main.py",
    "src/index.ts",
    "src/main.ts",
    "index.js",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
];

/// Show `text` as a toast and record it under the bell.
pub fn notify(window: &mut Window, cx: &mut App, level: NoticeLevel, text: impl Into<SharedString>) {
    let text = text.into();
    let kind = match level {
        NoticeLevel::Info => NotificationType::Info,
        NoticeLevel::Success => NotificationType::Success,
        NoticeLevel::Error => NotificationType::Error,
    };
    window.push_notification(Notification::new().message(text.clone()).with_type(kind), cx);
    if let Some(deps) = cx.try_global::<PaneDeps>() {
        let project = deps.project.clone();
        project.update(cx, |project, cx| project.push_notice(level, text, cx));
    }
}

/// An undo of an agent's changes removed `paths`: once the current update is
/// done, their tabs close ([`Workspace::close_removed_files`]).
pub(crate) fn close_removed(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let Some(workspace) = cx.try_global::<PaneDeps>().map(|deps| deps.workspace.clone()) else { return };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| workspace.close_removed_files(&paths, window, cx)).ok();
    });
}

/// One tab group of the dock: a chip in the flight bar and a card in the nest.
struct Block {
    node: NodeId,
    /// Its tabs, in order.
    panels: Vec<PanelId>,
    /// The displayed tab.
    active: PanelId,
}

/// A design frame's `size` in a window `width` across: scaled down with a
/// window narrower than the frame. A split whose every slot has its frame
/// size rescales by itself; a slot beside one left to flex needs this.
fn frame_size(size: Pixels, width: Pixels) -> Pixels {
    size * (width / FRAME_WIDTH).min(1.)
}

/// The window's extent along a dock's axis: its height for the bottom dock
/// under the editor, its width for the others (and for the bottom dock
/// beside the editor).
fn extent(placement: DockPlacement, arrangement: DockArrangement, window: Size<Pixels>) -> Pixels {
    if placement == DockPlacement::Bottom && !arrangement.bottom_beside { window.height } else { window.width }
}

/// How the code view's docks follow the window (see
/// [`Workspace::fit_docks`]).
#[derive(Default)]
struct DockFit {
    /// The window size the docks were last fitted to; none before the
    /// first fit.
    window: Option<Size<Pixels>>,
    /// The share of the window the user dragged a dock to, kept as the
    /// window changes; the other docks take their default size for the
    /// window (`skin::default_dock_size`).
    dragged: HashMap<DockPlacement, f32>,
    /// The size each dock was last given: one found at another was dragged.
    applied: HashMap<DockPlacement, Pixels>,
    /// The widths the hidden sidebar and agents panel come back at.
    hidden: code_layout::HiddenWidths,
}

/// The tab a block shows in place of `panel`: the displayed tab of the
/// block (given as its tabs and displayed tab) that holds `panel`, when
/// that is another one.
fn shown_instead<'a>(blocks: impl IntoIterator<Item = (&'a [PanelId], PanelId)>, panel: PanelId) -> Option<PanelId> {
    blocks.into_iter().find(|(panels, _)| panels.contains(&panel)).map(|(_, active)| active).filter(|active| *active != panel)
}

/// Every pane of `dock`, region by region in bar order.
fn panels_in(dock: &DockArea) -> Vec<Arc<dyn BasePanelView>> {
    BAR_ORDER
        .into_iter()
        .filter_map(|placement| dock.layout(placement))
        .flat_map(|tree| tree.panels().collect::<Vec<_>>())
        .filter_map(|id| dock.panel(id).cloned())
        .collect()
}

/// The pane each tab group under `node` shows, into `shown`.
fn shown_panels(node: &gpui_kit::component::dock::PaneNode, shown: &mut Vec<PanelId>) {
    use gpui_kit::component::dock::PaneRef;
    match node.kind() {
        PaneRef::Split { children, .. } => children.iter().for_each(|child| shown_panels(child, shown)),
        PaneRef::Tabs { panels, active_ix } => shown.extend(panels.get(active_ix).copied()),
    }
}

/// Whether `panel` lets itself close now ([`Panel::confirm_close`]); one that
/// asks first closes itself once answered.
///
/// [`Panel::confirm_close`]: gpui_kit::component::dock::Panel::confirm_close
fn may_close(panel: &Arc<dyn BasePanelView>, window: &mut Window, cx: &mut App) -> bool {
    PanelHandle::of(panel).is_none_or(|handle| handle.confirm_close(window, cx))
}

/// Take `panel` out of `dock`, with every side dock that leaves without a
/// panel. However alone the pane was (a dock's last, the centre's last),
/// it goes and nothing takes its place.
fn remove_from_dock(dock: &mut DockArea, panel: PanelId, window: &mut Window, cx: &mut Context<DockArea>) {
    dock.remove_panel_id(panel, window, cx);
    remove_empty_docks(dock, window, cx);
}

/// Take away every side dock of `dock` holding no visible panel. Whether
/// one went.
fn remove_empty_docks(dock: &mut DockArea, window: &mut Window, cx: &mut Context<DockArea>) -> bool {
    let mut removed = false;
    for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
        if dock.has_dock(placement) && dock.is_empty(placement, cx) {
            dock.remove_dock(placement, window, cx);
            removed = true;
        }
    }
    removed
}

/// Restore the current Code layout without constructing obsolete tool panes.
/// Return the original state for save deduplication: if we removed anything,
/// the next save must replace the old layout on disk.
fn load_layout(dock: &mut DockArea, json: &str, window: &mut Window, cx: &mut Context<DockArea>) -> anyhow::Result<Option<DockAreaState>> {
    let Some(state) = serde_json::from_str::<DockAreaState>(json).ok().filter(|state| state.version == Some(LAYOUT_VERSION)) else {
        return Ok(None);
    };
    let mut filtered = state.clone();
    filter_disposable_panes(&mut filtered);
    dock.load(filtered, window, cx)?;
    Ok(Some(state))
}

fn filter_disposable_panes(state: &mut DockAreaState) {
    use crate::panes::{flow, orchestration, profiler};

    // Match DockArea's flattened tab order, including the nested groups
    // older layout writers produced. A nested group's own active index is
    // not used by the loader when it is inside another tab group.
    fn retain_tabs(children: &mut Vec<PanelState>, active: usize, seen: &mut usize, kept: &mut usize, before: &mut usize) {
        children.retain_mut(|child| {
            if matches!(child.info, PanelInfo::Tabs { .. }) {
                retain_tabs(&mut child.children, active, seen, kept, before);
                return !child.children.is_empty();
            }
            if matches!(child.info, PanelInfo::Panel(_)) && matches!(child.panel_name.as_str(), "TabPanel" | "StackPanel") {
                return false;
            }
            // A non-tab container nested inside tabs is itself a leaf to the loader.
            let keep = matches!(child.info, PanelInfo::Stack { .. }) || retain_panel(child);
            if keep {
                *kept += 1;
                *before += usize::from(*seen < active);
            }
            *seen += 1;
            keep
        });
    }

    // Keep all Code panes and unfamiliar names, but do not build panes
    // belonging to separately opened tool views from an old Code layout.
    fn retain_panel(panel: &mut PanelState) -> bool {
        match &mut panel.info {
            PanelInfo::Panel(_) => {
                return !matches!(
                    panel.panel_name.as_str(),
                    flow::PANEL_NAME
                        | flow::CARD_PANEL_NAME
                        | orchestration::LEAD_PANEL
                        | orchestration::WORKERS_PANEL
                        | orchestration::NEEDS_PANEL
                        | crate::flow_editor::run_view::FLOW_PANEL
                        | profiler::flame::PANEL_NAME
                        | profiler::top::PANEL_NAME
                        | profiler::source::PANEL_NAME
                        // Older dock writers emitted empty containers as leaves.
                        | "TabPanel"
                        | "StackPanel"
                );
            }
            PanelInfo::Tabs { active_index } => {
                let (mut seen, mut kept, mut before) = (0, 0, 0);
                retain_tabs(&mut panel.children, *active_index, &mut seen, &mut kept, &mut before);
                // The same rank selects the old active tab or the first
                // survivor to its right; clamp to the nearest left otherwise.
                *active_index = before.min(kept.saturating_sub(1));
            }
            PanelInfo::Stack { sizes, .. } => {
                let mut old_index = 0;
                let mut kept_sizes = 0;
                panel.children.retain_mut(|child| {
                    let keep = retain_panel(child);
                    if keep && let Some(size) = sizes.get(old_index).copied() {
                        sizes[kept_sizes] = size;
                        kept_sizes += 1;
                    }
                    old_index += 1;
                    keep
                });
                sizes.truncate(kept_sizes);
            }
        }
        !panel.children.is_empty()
    }

    if !retain_panel(&mut state.center) && !matches!(state.center.info, PanelInfo::Stack { .. }) {
        state.center =
            PanelState { panel_name: "StackPanel".into(), children: Vec::new(), info: PanelInfo::stack(Vec::new(), Axis::Horizontal) };
    }
    for slot in [&mut state.left_dock, &mut state.right_dock, &mut state.bottom_dock] {
        let Some(dock) = slot.take() else { continue };
        let mut panel = dock.panel().clone();
        if retain_panel(&mut panel) {
            *slot = Some(DockState::new(panel, dock.placement(), dock.size(), dock.open()));
        }
    }
}

/// What the layout file keeps beside the dock area's own state: the share
/// of the window each dock the user dragged was given (a dock not listed
/// takes its default size for the window), and the widths of the hidden
/// sidebar and agents panel, which are in no dock, and a maximized agents
/// panel, which the dock area's state leaves out.
#[derive(serde::Serialize)]
struct LayoutFile<'a> {
    #[serde(flatten)]
    state: &'a DockAreaState,
    dragged: &'a HashMap<DockPlacement, f32>,
    hidden_widths: code_layout::HiddenWidths,
    /// Whether the agents panel takes the whole Code view.
    agents_maximized: bool,
}

/// Whether a saved dock share (`size / extent`) is usable.
fn valid_share(share: &f32) -> bool {
    share.is_finite() && *share > 0. && *share < 1.
}

/// The dragged docks a layout file keeps ([`LayoutFile`]); `None` for a
/// file saved before it kept them.
fn saved_drags(json: &str) -> Option<HashMap<DockPlacement, f32>> {
    #[derive(serde::Deserialize)]
    struct Drags {
        dragged: HashMap<DockPlacement, Option<f32>>,
    }
    let drags = serde_json::from_str::<Drags>(json).ok()?;
    Some(drags.dragged.into_iter().filter_map(|(placement, share)| share.filter(valid_share).map(|s| (placement, s))).collect())
}

/// The hidden panels' widths a layout file keeps ([`LayoutFile`]); none for
/// a file saved before it kept them.
fn saved_hidden_widths(json: &str) -> code_layout::HiddenWidths {
    #[derive(serde::Deserialize)]
    struct Widths {
        hidden_widths: code_layout::HiddenWidths,
    }
    serde_json::from_str::<Widths>(json).map(|widths| widths.hidden_widths.sanitized()).unwrap_or_default()
}

/// Whether a layout file was saved with the agents panel maximized
/// ([`LayoutFile`]).
fn saved_maximized(json: &str) -> bool {
    #[derive(serde::Deserialize)]
    struct Maximized {
        agents_maximized: bool,
    }
    serde_json::from_str::<Maximized>(json).is_ok_and(|saved| saved.agents_maximized)
}

/// A layout an older dove saved (`json`, of another version): its version
/// and the files it had open, in order. `None` for this version's layout
/// or what isn't one.
fn older_layout(json: &str) -> Option<(u64, Vec<PathBuf>)> {
    dove_layout::extract_older_layout_files(json, LAYOUT_VERSION as u32)
}

/// The theme preference (`appearance.theme`) that picks `key`.
#[cfg(test)]
fn theme_preference(key: &theme::ThemeKey) -> theme::ThemePreference {
    match key.appearance {
        theme::Appearance::Dark => theme::ThemePreference::Dark,
        theme::Appearance::Light => theme::ThemePreference::Light,
    }
}

/// What a pane shows, for nest cards and the automation state.
struct PanelSummary {
    kind: NestKind,
    label: SharedString,
    dirty: bool,
}

fn summarize(panel: &Arc<dyn BasePanelView>, cx: &App) -> PanelSummary {
    let view = panel.view();
    let simple = |kind: NestKind, label: &'static str| PanelSummary { kind, label: SharedString::new_static(label), dirty: false };
    if let Ok(file) = view.clone().downcast::<FilePanel>() {
        let file = file.read(cx);
        let path = file.path().to_path_buf();
        let label = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let kind = if file.is_markdown() { NestKind::Markdown(path.clone()) } else { NestKind::File(path.clone()) };
        return PanelSummary { kind, label, dirty: file.is_dirty() };
    }
    if let Ok(terminal) = view.clone().downcast::<TerminalPanel>() {
        let label = terminal.read(cx).shell_name(cx).unwrap_or_else(|| SharedString::new_static("Terminal"));
        return PanelSummary { label, ..simple(NestKind::Terminal, "") };
    }
    if view.clone().downcast::<GitPanel>().is_ok() {
        return simple(NestKind::Git, "Git");
    }
    if view.clone().downcast::<SidebarPanel>().is_ok() {
        return simple(NestKind::Explorer, "Files");
    }
    if view.clone().downcast::<WelcomePanel>().is_ok() {
        return simple(NestKind::Welcome, "Welcome");
    }
    if view.clone().downcast::<ProblemsPanel>().is_ok() {
        return simple(NestKind::Problems, "Problems");
    }
    if view.clone().downcast::<crate::live_share::panel::TeamPanel>().is_ok() {
        return simple(NestKind::Welcome, "Team");
    }
    if view.clone().downcast::<PullRequestsPanel>().is_ok() {
        return simple(NestKind::Git, "Pull requests");
    }
    if view.clone().downcast::<crate::panes::profiler::flame::ProfilePanel>().is_ok() {
        return simple(NestKind::Build, "Profile");
    }
    if view.clone().downcast::<crate::panes::profiler::top::TopFunctionsPanel>().is_ok() {
        return simple(NestKind::Build, "Top functions");
    }
    if let Ok(source) = view.clone().downcast::<crate::panes::profiler::source::HotSourcePanel>() {
        let label = gpui_kit::component::dock::Panel::tab_name(source.read(cx), cx).unwrap_or_else(|| SharedString::new_static("Source"));
        return PanelSummary { label, ..simple(NestKind::Build, "") };
    }
    // The frame's chips: "asm", and the loop analysis's gauge.
    if view.clone().downcast::<crate::panes::disasm::asm::AsmPanel>().is_ok() {
        return simple(NestKind::Build, "asm");
    }
    if view.clone().downcast::<crate::panes::disasm::loops::LoopPanel>().is_ok() {
        return simple(NestKind::Build, "Loop analysis");
    }
    // The debugger's chip says what the program does ("paused", "running").
    if view.clone().downcast::<crate::panes::debug::panel::DebugPanel>().is_ok() {
        let label = crate::panes::debug::activity(cx).unwrap_or_else(|| SharedString::new_static("Debug"));
        return PanelSummary { label, ..simple(NestKind::Terminal, "") };
    }
    if view.clone().downcast::<crate::panes::debug::console::ConsolePanel>().is_ok() {
        return simple(NestKind::Terminal, "Debug console");
    }
    if view.clone().downcast::<TestsPanel>().is_ok() {
        // The chip counts the tests while they run ("37/142").
        let label = match test_panes::store::read_store(cx).and_then(|store| store.progress()) {
            Some((done, planned)) if planned > 0 => format!("{done}/{planned}").into(),
            _ => SharedString::new_static("Tests"),
        };
        return PanelSummary { label, ..simple(NestKind::Tests, "") };
    }
    if view.clone().downcast::<TestDetailPanel>().is_ok() {
        return simple(NestKind::Tests, "Test result");
    }
    if view.clone().downcast::<BuildPanel>().is_ok() {
        // The chip counts the steps while a build runs ("142/388").
        let label = match build::progress(cx) {
            Some((done, Some(100))) => format!("{done}%").into(),
            Some((done, Some(total))) => format!("{done}/{total}").into(),
            Some((done, None)) if done > 0 => format!("{done} done").into(),
            _ => SharedString::new_static("Build"),
        };
        return PanelSummary { label, ..simple(NestKind::Build, "") };
    }
    if view.clone().downcast::<ChangesView>().is_ok() {
        return simple(NestKind::Welcome, "Changes");
    }
    if let Ok(output) = view.clone().downcast::<ToolOutputPanel>() {
        return PanelSummary { label: output.read(cx).label(), ..simple(NestKind::Terminal, "") };
    }
    if let Ok(thought) = view.clone().downcast::<ThoughtPanel>() {
        return PanelSummary { label: thought.read(cx).label(), ..simple(NestKind::Welcome, "") };
    }
    // The orchestration view's chips, as frame 16520's flight bar names them.
    if view.clone().downcast::<crate::panes::orchestration::lead::LeadPanel>().is_ok() {
        return simple(NestKind::Welcome, "orchestrator");
    }
    if view.clone().downcast::<crate::panes::orchestration::workers::WorkersPanel>().is_ok() {
        return simple(NestKind::Welcome, "Workers");
    }
    if view.clone().downcast::<crate::panes::orchestration::needs::NeedsPanel>().is_ok() {
        return simple(NestKind::Welcome, "Needs you");
    }
    if view.clone().downcast::<crate::flow_editor::run_view::FlowRunPanel>().is_ok() {
        return simple(NestKind::Welcome, "Flock flow");
    }
    if view.clone().downcast::<FlowPanel>().is_ok() {
        return simple(NestKind::Git, "Flow");
    }
    if let Ok(card) = view.clone().downcast::<FlowCardPanel>() {
        let label = card.read(cx).label(cx);
        return PanelSummary { label, ..simple(NestKind::Git, "") };
    }
    // The agents panel, the Output tab and the views' pages, by name.
    match panel.panel_name(cx) {
        crate::panes::agents_panel::PANEL_NAME | crate::pages::agents::PANEL_NAME => simple(NestKind::Agent, "Agents"),
        crate::panes::output::PANEL_NAME => simple(NestKind::Build, "Output"),
        crate::pages::changes::PANEL_NAME => simple(NestKind::Git, "Changes"),
        crate::pages::run::PANEL_NAME => simple(NestKind::Build, "Run"),
        // A pane from a saved layout this build cannot restore.
        name => simple(NestKind::Welcome, name),
    }
}

/// What an open view keeps: its own dock area, live while another view
/// shows, and the block that held focus in it.
struct ViewSlot {
    dock: Entity<DockArea>,
    focused_block: Option<NodeId>,
    /// The run an orchestration view shows.
    session: Option<WeakEntity<AgentSession>>,
    _skin: Rc<DockSkin>,
    _subscription: Subscription,
}

/// The view shown before the last switch, fading out under the new one.
struct ViewFade {
    from: Option<Entity<DockArea>>,
    started: Instant,
    duration: Duration,
}

pub struct Workspace {
    focus_handle: FocusHandle,
    weak: WeakEntity<Workspace>,
    project: Entity<Project>,
    /// The shown view's dock area (`views.shown().dock`).
    dock_area: Entity<DockArea>,
    /// Code and the tool views open beside it, each with its dock area.
    views: Views<ViewSlot>,
    /// The cross-fade of the last view switch, while it runs.
    view_fade: Option<ViewFade>,
    palette: Entity<Palette>,
    nest: Option<Entity<NestView>>,
    /// The top bar's and status bar's popups.
    shell_popups: Entity<ShellPopups>,
    agents_manager: Option<Entity<AgentsManager>>,
    /// The Sessions import/backup sheet, over everything while open.
    sessions_dialog: Option<Entity<crate::pages::settings::sessions::SessionsDialog>>,
    /// The Flock flow editor, over everything while open.
    flow_editor: Entity<FlowEditor>,
    code_layout: CodeLayout,
    /// The dock's tab groups in bar order, rebuilt when the layout changes.
    blocks: Vec<Block>,
    /// The block that last held focus (kept while an overlay has focus).
    focused_block: Option<NodeId>,
    /// The focus the chips were last checked against.
    last_focus: Option<FocusHandle>,
    git_changes: usize,
    /// The running build's progress, the problem counts and the tests' state
    /// (running, failed, progress, watching) the status bar was last drawn
    /// with.
    bar_signals: (bool, Option<(u32, Option<u32>)>, (usize, usize), test_panes::Signals),
    /// Whether the dock had a problems block at the last layout change.
    problems_present: bool,
    /// The build run during which the user closed the problems block: its
    /// failure doesn't open it again.
    problems_closed_run: Option<u64>,
    /// Recently opened files, most recent first.
    recent: VecDeque<PathBuf>,
    /// The nest was opened by holding Ctrl: releasing it opens the selection.
    nest_held: bool,
    /// Where the top bar's command field was laid out: the palette hangs
    /// under it.
    field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    active_file: Option<WeakEntity<FilePanel>>,
    active_terminal: Option<WeakEntity<TerminalPanel>>,
    /// Declarative task terminals keyed by task `label` for reuse & concurrency checks.
    task_terminals: HashMap<String, WeakEntity<TerminalPanel>>,
    /// Label of the last spawned declarative task (for `task::Rerun`).
    last_task: Option<String>,
    /// The Code layout as last saved, and whether the agents panel was
    /// maximized in it.
    last_saved: Option<(DockAreaState, bool)>,
    save_task: Option<Task<()>>,
    /// No project open (crate::projects): the window's empty state. No
    /// dock, no layout saved, only what works without a folder.
    blank: bool,
    /// The files that were in front, for Back and Forward.
    history: History,
    /// Per-project line bookmarks (persisted in `state.json`).
    bookmarks: crate::bookmarks::BookmarkStore,
    /// The Code view's arrangement: hidden panels, closed tabs.
    code: code_layout::State,
    /// F6's areas, the keys overlay, the jump to what needs you, the
    /// read-out (`keyboard`).
    keys: keyboard::State,
    /// How the code view's docks follow the window.
    dock_fit: DockFit,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = cx.new(|cx| Project::new(root, cx));
        Self::with_project(project, window, cx)
    }

    /// The workspace of a window with no project open: the top strip, the
    /// bar's Ctrl+K and the sheets, over an empty canvas.
    pub fn blank(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = cx.new(Project::none);
        Self::with_project(project, window, cx)
    }

    fn with_project(project: Entity<Project>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let blank = project.read(cx).is_none();
        cx.set_global(PaneDeps { project: project.clone(), workspace: cx.weak_entity() });

        let code = Self::view_slot(ViewKind::Code, window, cx);
        let dock_area = code.dock.clone();
        let weak = cx.weak_entity();
        let project_root = project.read(cx).root().to_path_buf();
        let palette = cx.new(|cx| Palette::new(weak.clone(), window, cx));
        let shell_popups = cx.new(|cx| ShellPopups::new(weak.clone(), &project_root, window, cx));
        let flow_editor = cx.new(|cx| FlowEditor::new(window, cx));
        let agent_store = AgentStore::global(cx);
        let builds = build::builds(cx);
        let problem_store = problems::store_for(&project_root, cx);
        let test_store = test_panes::store(cx);
        let debug_store = crate::panes::debug::store(cx);
        let service_tabs = crate::tool_watch::service_tabs(cx);
        // Run › Background lists agents' services from the start, also those
        // started before Run first shows (Settings › Terminal › Show agents'
        // terminals: Only under Run).
        let background = crate::pages::run::background::background(cx);
        // Agents' servers are written down as they start; ones a dove that
        // closed unexpectedly left running are read back now, to stop.
        crate::servers::ledger(cx);

        let subscriptions = vec![
            cx.observe(&project, |_, _, cx| cx.notify()),
            // The status bar's "2 servers running" follows them.
            cx.subscribe(&background, |_, _, _: &crate::pages::run::background::ServersChanged, cx| cx.notify()),
            cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::GitChanged => this.git_changed(cx),
                ProjectEvent::RootChanged => {
                    // The run pill shows the shown project's targets only.
                    if crate::projects::is_shown(this.weak.entity_id(), cx) {
                        build::load_targets(this.root(cx), cx);
                    }
                }
                ProjectEvent::FilesChanged | ProjectEvent::Tick => {}
            }),
            // The bar draws the sheet's input while it is open.
            cx.observe(&palette, |_, _, cx| cx.notify()),
            cx.subscribe(&palette, |_, _, event: &PaletteEvent, cx| match event {
                PaletteEvent::Dismissed => cx.notify(),
            }),
            // The bars press the item whose popup is open.
            cx.observe(&shell_popups, |_, _, cx| cx.notify()),
            cx.subscribe_in(&flow_editor, window, |this, _, event: &FlowEditorEvent, window, cx| match event {
                FlowEditorEvent::Closed { back_to_settings } => {
                    if *back_to_settings {
                        this.open_settings_page(crate::settings::registry::Page::Ai, window, cx);
                    }
                    cx.notify();
                }
                FlowEditorEvent::OpenProviders => this.open_settings_page(crate::settings::registry::Page::Ai, window, cx),
                FlowEditorEvent::OpenMcpSettings => this.open_settings_page(crate::settings::registry::Page::Tools, window, cx),
            }),
            // The top bar and the status bar count the agents' tasks.
            cx.subscribe(&agent_store, |_, _, _: &AgentStoreEvent, cx| cx.notify()),
            // The status bar shows the build's progress, the problem counts
            // and the tests' state.
            cx.observe(&builds, |this, _, cx| this.refresh_bar_signals(cx)),
            cx.observe(&problem_store, |this, _, cx| this.refresh_bar_signals(cx)),
            cx.observe(&test_store, |this, _, cx| this.refresh_bar_signals(cx)),
            cx.subscribe_in(&builds, window, |this, _, event: &BuildsEvent, window, cx| this.build_finished(*event, window, cx)),
            // An agent's service shows in a terminal tab of the folder it runs in.
            cx.subscribe_in(&service_tabs, window, |this, _, event: &crate::tool_watch::ServiceStarted, window, cx| {
                this.open_service(event.0.clone(), window, cx)
            }),
            // The debugger's state shows in the status bar.
            cx.subscribe(&debug_store, |_, _, event: &crate::panes::debug::store::DebugEvent, cx| {
                if matches!(event, crate::panes::debug::store::DebugEvent::Activity) {
                    cx.notify();
                }
            }),
            cx.on_app_quit(|this, cx| {
                this.save_layout_now(cx);
                async {}
            }),
            cx.on_release(|this, cx| this.save_layout_now(cx)),
            // When the focused element leaves the tree (a closed pane, a
            // dismissed overlay with nothing to give focus back to), GPUI
            // dispatches keys from the window root, above the workspace, so
            // none of its actions (Alt+A, Ctrl+K...) fire. Take focus back.
            // A background project (crate::projects) leaves the focus to the
            // one shown.
            cx.on_focus_lost(window, |this, window, cx| {
                if crate::projects::is_shown(this.weak.entity_id(), cx) {
                    this.focus_handle.focus(window, cx)
                }
            }),
            // The docks follow the window's size (not its position).
            cx.observe_window_bounds(window, |this, window, cx| {
                if this.dock_fit.window.is_some_and(|size| size != window.viewport_size()) {
                    this.fit_docks(window, cx);
                }
            }),
            // Re-render top-bar update badge, corner banner, and What's new modal immediately.
            cx.observe_global::<crate::shell::updates::Updates>(|_, cx| cx.notify()),
            // Re-render `tasks.jsonc` banners immediately on hot-reload.
            cx.observe_global::<crate::task_runner::Changed>(|_, cx| cx.notify()),
        ];

        let bookmarks = if blank {
            crate::bookmarks::BookmarkStore::new()
        } else {
            let key = settings::project_key(&project_root);
            let saved = settings::state::read(|state| state.bookmarks.get(&key).cloned().unwrap_or_default());
            crate::bookmarks::BookmarkStore::from_bookmarks(saved)
        };

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            weak,
            project,
            dock_area,
            views: Views::new(code),
            view_fade: None,
            palette,
            nest: None,
            shell_popups,
            agents_manager: None,
            sessions_dialog: None,
            flow_editor,
            code_layout: settings::code_layout(),
            blocks: Vec::new(),
            focused_block: None,
            last_focus: None,
            git_changes: 0,
            bar_signals: (false, None, (0, 0), test_panes::Signals::default()),
            problems_present: false,
            problems_closed_run: None,
            recent: VecDeque::with_capacity(MAX_RECENT),
            nest_held: false,
            field_bounds: Rc::default(),
            active_file: None,
            active_terminal: None,
            task_terminals: HashMap::new(),
            last_task: None,
            last_saved: None,
            save_task: None,
            blank,
            history: History::default(),
            bookmarks,
            code: code_layout::State::default(),
            keys: keyboard::State::default(),
            dock_fit: DockFit::default(),
            _subscriptions: subscriptions,
        };
        if !blank {
            this.restore_layout(window, cx);
        }
        if !blank {
            let root = this.root(cx);
            crate::task_runner::watch_project(&root);
            build::load_targets(root, cx);
        }
        this
    }

    fn deps(&self) -> PaneDeps {
        PaneDeps { project: self.project.clone(), workspace: self.weak.clone() }
    }

    /// The project this workspace shows.
    pub(crate) fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// The top bar's and status bar's popups.
    pub(crate) fn shell_popups(&self) -> &Entity<ShellPopups> {
        &self.shell_popups
    }

    /// Close Ctrl K's dropdown (a popup of the bars opens instead).
    pub(crate) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette.update(cx, |palette, cx| palette.close(window, cx));
    }

    /// Where the top bar's command field was laid out.
    pub(crate) fn command_field_bounds(&self) -> Option<Bounds<Pixels>> {
        self.field_bounds.get()
    }

    /// This project became the one its window shows (crate::projects sets
    /// `PaneDeps` first): catch up on settings, run targets and git that
    /// changed while it was in the background, and take the focus back.
    pub(crate) fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.follow_settings(cx);
        if self.blank {
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        build::load_targets(self.root(cx), cx);
        // The app's debugger and test list follow the project shown.
        if let Some(page) = self.run_page(cx) {
            page.update(cx, |page, cx| page.project_shown(cx));
        }
        self.git_changed(cx);
        if self.blocks.is_empty() {
            self.focus_handle.focus(window, cx);
        } else {
            self.refocus(window, cx);
        }
        cx.notify();
    }

    /// Whether the status bar shows (Settings › Appearance).
    pub(crate) fn status_bar_shown(&self) -> bool {
        self.code_layout.status_bar
    }

    pub(crate) fn root(&self, cx: &App) -> PathBuf {
        self.project.read(cx).root().to_path_buf()
    }

    // Views.

    /// A new view's slot: its dock area, followed for layout changes, whose
    /// panes close through [`Self::close_panel`].
    fn view_slot(kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) -> ViewSlot {
        let (dock, skin) = crate::panes::skin::dock_area(kind.dock_id(), Some(LAYOUT_VERSION), cx.weak_entity(), window, cx);
        let subscription = cx.subscribe_in(&dock, window, |this, dock, event: &DockEvent, window, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                this.dock_changed(dock, window, cx);
            }
        });
        ViewSlot { dock, focused_block: None, session: None, _skin: skin, _subscription: subscription }
    }

    /// A view's dock changed shape, tabs or active tabs: the chrome follows
    /// the shown one, and the code layout is saved.
    fn dock_changed(&mut self, dock: &Entity<DockArea>, window: &mut Window, cx: &mut Context<Self>) {
        if *dock == self.dock_area {
            self.layout_changed(window, cx);
        }
        if *dock == self.views.code().dock {
            self.schedule_save(window, cx);
        }
    }

    // Fitting the docks to the window.

    /// The code view's `placement` dock's size in a window `window` big:
    /// the share of the window the user dragged it to, or its default size
    /// for the window and what it holds (`skin::default_dock_size`).
    fn dock_size_in(&self, placement: DockPlacement, area: &DockArea, window: Size<Pixels>, cx: &App) -> Pixels {
        match self.dock_fit.dragged.get(&placement) {
            Some(share) => extent(placement, area.arrangement(), window) * *share,
            None => skin::default_dock_size(placement, area.arrangement(), skin::holds(area, placement, cx), window, &tokens(cx)),
        }
    }

    /// Take a restored layout's dock sizes as the user's: the docks the
    /// file says were dragged keep their share of the window. A file from
    /// before it said so: a size the window could have given the dock (from
    /// its minimum up to its design size) follows the window from now on,
    /// one outside that range was dragged there and is kept as that share
    /// of this window.
    fn adopt_dock_sizes(&mut self, saved: Option<HashMap<DockPlacement, f32>>, window: &Window, cx: &App) {
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let area = self.views.code().dock.read(cx);
        self.dock_fit.dragged.clear();
        self.dock_fit.applied.clear();
        if let Some(saved) = saved {
            self.dock_fit.dragged =
                saved.into_iter().filter(|(placement, share)| area.has_dock(*placement) && valid_share(share)).collect();
            return;
        }
        let extent_ok = |placement| extent(placement, area.arrangement(), viewport);
        for placement in DOCKS {
            let Some(size) = area.dock_size(placement).filter(|_| area.has_dock(placement)) else {
                continue;
            };
            let holds = skin::holds(area, placement, cx);
            let smallest = skin::default_dock_size(placement, area.arrangement(), holds, Size::default(), &t);
            let largest = skin::default_dock_size(placement, area.arrangement(), holds, skin::DESIGN_FRAME, &t);
            let ext = extent_ok(placement);
            if ext > px(0.) && (size < smallest - px(0.5) || size > largest + px(0.5)) {
                self.dock_fit.dragged.insert(placement, size / ext);
            }
        }
    }

    /// Fit the code view's docks to the window: each to its size in it
    /// ([`Self::dock_size_in`]), after keeping the share of a dock the user
    /// dragged since the last fit. In a narrow window the sidebar and the
    /// agents panel leave their docks for rails (`code_layout::fit_width`),
    /// which keeps the editor its room.
    fn fit_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blank {
            return;
        }
        self.note_dragged_docks(cx);
        let viewport = window.viewport_size();
        let dock = self.views.code().dock.clone();
        let sizes: Vec<(DockPlacement, Pixels)> = {
            let area = dock.read(cx);
            DOCKS
                .into_iter()
                .filter(|placement| area.has_dock(*placement))
                .map(|placement| (placement, self.dock_size_in(placement, area, viewport, cx)))
                .collect()
        };
        let applied = &mut self.dock_fit.applied;
        dock.update(cx, |area, cx| {
            for (placement, size) in sizes {
                area.set_dock_size(placement, size, window, cx);
                // gpui-kit holds a dock at its minimum.
                if let Some(size) = area.dock_size(placement) {
                    applied.insert(placement, size);
                }
            }
        });
        self.dock_fit.window = Some(viewport);
    }

    /// Keep the share of a dock the user dragged since the last fit: one
    /// away from the size that fit gave it was dragged in that fit's
    /// window; one back at its default size there follows the window again.
    fn note_dragged_docks(&mut self, cx: &App) {
        let Some(before) = self.dock_fit.window else {
            return;
        };
        let area = self.views.code().dock.read(cx);
        for placement in DOCKS {
            let (Some(applied), Some(size)) = (self.dock_fit.applied.get(&placement).copied(), area.dock_size(placement)) else {
                continue;
            };
            if (size - applied).abs() <= px(0.5) {
                continue;
            }
            let holds = skin::holds(area, placement, cx);
            let default = skin::default_dock_size(placement, area.arrangement(), holds, before, &tokens(cx));
            if (size - default).abs() <= px(0.5) {
                self.dock_fit.dragged.remove(&placement);
            } else {
                let ext = extent(placement, area.arrangement(), before);
                if ext > px(0.) {
                    self.dock_fit.dragged.insert(placement, size / ext);
                }
            }
        }
    }

    /// Take `placement`'s size as it is now for what the user wants there (a
    /// panel left the dock or came back to it): at its default size for the
    /// window it follows the window, at another it keeps that share of it.
    fn keep_dock_size(&mut self, placement: DockPlacement, window: &Window, cx: &App) {
        let viewport = window.viewport_size();
        let area = self.views.code().dock.read(cx);
        self.dock_fit.dragged.remove(&placement);
        self.dock_fit.applied.remove(&placement);
        let Some(size) = area.dock_size(placement) else {
            return;
        };
        let default = skin::default_dock_size(placement, area.arrangement(), skin::holds(area, placement, cx), viewport, &tokens(cx));
        let ext = extent(placement, area.arrangement(), viewport);
        if ext > px(0.) && (size - default).abs() > px(0.5) {
            self.dock_fit.dragged.insert(placement, size / ext);
        }
        self.dock_fit.applied.insert(placement, size);
    }

    /// The shown view, for the automation harness's `state`.
    #[cfg(automation)]
    pub(crate) fn view(&self) -> ViewKind {
        self.views.current()
    }

    /// The view in front (the Run view shows debugger stops in its own
    /// editor while it is).
    pub(crate) fn shown_view(&self) -> ViewKind {
        self.views.current()
    }

    /// The Run view, opened the first time (Run from anywhere).
    pub(crate) fn show_run_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page_view(ViewKind::Run, window, cx);
    }

    /// Show the open view `kind`: its dock area cross-fades in over the
    /// one shown, the bar's blocks become its blocks and the block that
    /// last held focus in it takes focus. False when it already shows or
    /// isn't open.
    fn show_view(&mut self, kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // Inside `with_view` (another view's dock lent to `dock_area`) the
        // shown view stays.
        if self.dock_area != self.views.shown().dock {
            return false;
        }
        let from = self.views.current();
        if !self.views.switch(kind) {
            return false;
        }
        if let Some(slot) = self.views.get_mut(from) {
            slot.focused_block = self.focused_block;
        }
        self.close_transient(window, cx);
        self.hide_nest(cx);
        let shown = self.views.shown();
        let previous = std::mem::replace(&mut self.dock_area, shown.dock.clone());
        self.focused_block = shown.focused_block;
        let duration = motion::duration(VIEW_FADE, cx);
        self.view_fade = (!duration.is_zero()).then(|| ViewFade { from: Some(previous), started: Instant::now(), duration });
        self.layout_changed(window, cx);
        if self.blocks.is_empty() {
            self.focus_handle.focus(window, cx);
        } else {
            self.refocus(window, cx);
        }
        cx.notify();
        true
    }

    /// Back to the code view, for what lives there (files, terminals,
    /// agents, the debugger). Whether it switched.
    fn enter_code(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.show_view(ViewKind::Code, window, cx)
    }

    /// Run `f` on view `kind`'s dock without showing it (a build failing
    /// while a tool view shows adds the problems block to the code layout).
    /// The bar keeps the shown view's blocks. None when `kind` isn't open.
    fn with_view<R>(
        &mut self,
        kind: ViewKind,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    ) -> Option<R> {
        let dock = self.views.get(kind)?.dock.clone();
        if dock == self.dock_area {
            return Some(f(self, window, cx));
        }
        let shown = std::mem::replace(&mut self.dock_area, dock);
        let blocks = std::mem::take(&mut self.blocks);
        let focused_block = self.focused_block.take();
        let result = f(self, window, cx);
        self.dock_area = shown;
        self.blocks = blocks;
        self.focused_block = focused_block;
        Some(result)
    }

    /// [`Self::with_view`] on the code view, which is always open.
    fn with_code<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    ) -> R {
        match self.with_view(ViewKind::Code, window, cx, f) {
            Some(result) => result,
            None => unreachable!("the code view is always open"),
        }
    }

    /// Close tool view `kind`, Code showing if it was shown; the panes
    /// still in it leave its dock (and are told so).
    fn close_view(&mut self, kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        if kind == ViewKind::Code || !self.views.is_open(kind) {
            return;
        }
        if self.views.current() == kind {
            self.enter_code(window, cx);
        }
        if let Some(slot) = self.views.close(kind) {
            self.discard_view(slot, window, cx);
        }
    }

    fn discard_view(&mut self, slot: ViewSlot, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fade) = &mut self.view_fade
            && fade.from.as_ref() == Some(&slot.dock)
        {
            fade.from = None;
        }
        slot.dock.update(cx, |dock, cx| {
            dock.set_center(DockLayout::v_split(), window, cx);
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                dock.remove_dock(placement, window, cx);
            }
        });
    }

    /// Open tool view `kind` with `layout` (its frame's arrangement, no side
    /// docks), `primary` taking focus when it shows. One already open is
    /// replaced.
    fn build_view(
        &mut self,
        kind: ViewKind,
        layout: DockLayout,
        primary: PanelId,
        session: Option<WeakEntity<AgentSession>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_view(kind, window, cx);
        let mut slot = Self::view_slot(kind, window, cx);
        slot.dock.update(cx, |dock, cx| dock.set_center(layout, window, cx));
        slot.focused_block = slot.dock.read(cx).layout(DockPlacement::Center).and_then(|tree| tree.find_panel_node(primary));
        slot.session = session;
        self.views.open(kind, slot);
    }

    /// The shortcut or command of tool view `kind`: back to Code from the
    /// view itself, else the view (built the first time).
    fn toggle_view(&mut self, kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        match self.views.toggle_target(kind) {
            ViewKind::Code => {
                self.enter_code(window, cx);
            }
            kind @ (ViewKind::Agents | ViewKind::Run | ViewKind::Changes) => self.open_page_view(kind, window, cx),
            ViewKind::Flow => self.open_flow(window, cx),
            ViewKind::Profiler => self.open_profiler(window, cx),
            ViewKind::Orchestration => self.open_latest_orchestration(window, cx),
            ViewKind::Settings => self.open_settings_page(crate::settings::registry::Page::General, window, cx),
        }
    }

    /// Reset layout: the code layout's default arrangement (its panes
    /// kept), or the shown tool view built again in its frame's arrangement.
    fn reset_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.views.current();
        let session = self.views.shown().session.as_ref().and_then(WeakEntity::upgrade);
        match kind {
            ViewKind::Code => self.reset_code_arrangement(window, cx),
            ViewKind::Agents | ViewKind::Run | ViewKind::Changes | ViewKind::Settings => {
                self.close_view(kind, window, cx);
                self.open_page_view(kind, window, cx);
            }
            ViewKind::Flow => {
                self.close_view(kind, window, cx);
                self.open_flow(window, cx);
            }
            ViewKind::Profiler => {
                self.close_view(kind, window, cx);
                self.open_profiler(window, cx);
            }
            ViewKind::Orchestration => {
                self.close_view(kind, window, cx);
                if let Some(session) = session {
                    self.open_orchestration(session, window, cx);
                }
            }
        }
    }

    /// Esc in a tool view's pane goes back to Code, when the pane had no
    /// use for it (it reaches here only then) and nothing floats over it.
    fn escape_view(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() && crate::shell::updates::dialog_open(window, cx) {
            cx.stop_propagation();
            crate::shell::updates::close_dialog(cx);
            return;
        }
        if event.keystroke.key != "escape" || event.keystroke.modifiers.modified() || self.overlay_open(window, cx) {
            return;
        }
        if crate::projects::dashboard_shown(self.weak.entity_id(), cx) {
            cx.stop_propagation();
            crate::projects::back_from_dashboard(window, cx);
        } else if self.views.current() != ViewKind::Code && self.focused_panel(window, cx).is_some() {
            cx.stop_propagation();
            self.enter_code(window, cx);
        }
    }

    /// Whether anything floats over the panes: a sheet, a popup, the nest,
    /// the Projects sheet or host switcher, or a provider or server dialog.
    pub(crate) fn overlay_open(&self, window: &Window, cx: &App) -> bool {
        self.palette.read(cx).is_open()
            || self.visible_nest(cx).is_some()
            || self.agents_manager_visible(cx)
            || self.sessions_dialog.is_some()
            || (self.flow_editor.read(cx).is_visible() && !crate::projects::dashboard_shown(self.weak.entity_id(), cx))
            || self.shell_popups.read(cx).open_popup().is_some()
            || crate::remote::overlay(cx).is_some()
            || crate::live_share::overlay(window, cx).is_some()
            || crate::ai::overlay(window, cx).is_some()
            || crate::pages::flows::dialog_open(window, cx)
            || crate::shell::updates::dialog_open(window, cx)
    }

    // Layout persistence. Only the code view's layout is saved; tool views
    // are built again in their frame's arrangement when they next open.

    /// Load the root's saved layout into the code view, or make the default
    /// one when there is none. A restored layout comes back as it was saved,
    /// an empty one empty; it is brought in line with Settings › Layout
    /// (what is hidden, where the bottom panel sits), and loses the tool
    /// panes saved in it before views had them (their views build them).
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = settings::layout_path(&self.root(cx));
        let json = std::fs::read_to_string(&path).ok();
        let loaded = json.as_deref().and_then(|json| {
            self.dock_area
                .update(cx, |dock, cx| load_layout(dock, json, window, cx))
                .map_err(|err| log::warn!("could not restore layout {}: {err:#}", path.display()))
                .ok()
                .flatten()
        });
        match loaded {
            Some(state) => {
                let maximized = json.as_deref().is_some_and(saved_maximized);
                self.last_saved = Some((state, maximized));
                self.adopt_dock_sizes(json.as_deref().and_then(saved_drags), window, cx);
                self.dock_fit.hidden = json.as_deref().map(saved_hidden_widths).unwrap_or_default();
                // In this window's sizes before Settings › Layout hides or
                // moves a panel, which measures it.
                self.fit_docks(window, cx);
                self.dock_area.update(cx, |dock, cx| {
                    for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                        dock.set_dock_collapsible(placement, true, window, cx);
                    }
                });
                self.restore_agents_maximized(maximized, window, cx);
                self.apply_code_layout(window, cx);
            }
            None => {
                // An older dove's layout is kept beside the new one
                // (`<name>.v1.json`), and the files it had open open again.
                let files = json.as_deref().and_then(older_layout).map_or_else(Vec::new, |(version, files)| {
                    let kept = path.with_extension(format!("v{version}.json"));
                    if let Err(err) = std::fs::copy(&path, &kept) {
                        log::warn!("could not keep the older layout as {}: {err}", kept.display());
                    }
                    files
                });
                self.reset_layout(window, cx);
                for file in files.into_iter().filter(|file| file.is_file() || crate::remote::is_remote(file)) {
                    self.open_file(file, window, cx);
                }
            }
        }
        self.fit_docks(window, cx);
        // Also takes away docks a layout was saved with empty.
        self.layout_changed(window, cx);
    }

    /// Replace every pane of the code view with the default arrangement
    /// (see `code_layout`), shown as Settings › Layout says, its docks at
    /// their default sizes for the window.
    pub fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        self.reset_code_layout(window, cx);
        // Dragged sizes go with the layout.
        self.dock_fit.dragged.clear();
        self.dock_fit.hidden = Default::default();
        self.fit_docks(window, cx);
        self.save_layout_now(cx);
        self.layout_changed(window, cx);
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.save_layout_now(cx));
        }));
    }

    pub(crate) fn save_layout_now(&mut self, cx: &mut App) {
        // No project, no layout of its own.
        if self.blank {
            return;
        }
        let state = self.views.code().dock.read(cx).dump(cx);
        let agents_maximized = self.agents_kept_maximized(cx);
        if self.last_saved.as_ref().is_some_and(|(saved, maximized)| *saved == state && *maximized == agents_maximized) {
            return;
        }
        // A dock dragged since the last fit is saved as dragged.
        self.note_dragged_docks(cx);
        let path = settings::layout_path(self.project.read(cx).root());
        let file = LayoutFile { state: &state, dragged: &self.dock_fit.dragged, hidden_widths: self.dock_fit.hidden, agents_maximized };
        match settings::write_json(&path, &file) {
            Ok(()) => self.last_saved = Some((state, agents_maximized)),
            Err(err) => log::error!("could not save layout: {err:#}"),
        }
    }

    /// Project the live Code view `DockArea` into the GPUI-free [`dove_layout::LayoutTree`] model.
    // Exposed for layout inspection and incremental migration off DockArea (#485).
    #[allow(dead_code)]
    pub(crate) fn layout_tree(&self, cx: &App) -> dove_layout::LayoutTree {
        let dock = self.views.code().dock.read(cx);
        let state = dock.dump(cx);
        crate::layout_compat::from_dock_area_state(&state, Some(&self.dock_fit.dragged), Some(dock.arrangement()))
    }

    /// Whether this workspace can be dehydrated safely while hidden in the
    /// background: no unsaved editor buffers, no build running for its
    /// project, and no Live Share session active for its repository.
    pub(crate) fn can_dehydrate(&self, cx: &App) -> bool {
        if self.blank || !self.unsaved_files(cx).is_empty() {
            return false;
        }
        let root = self.project.read(cx).root();
        if build::run_status(cx).is_some_and(|run| same_path(&run.root, root)) {
            return false;
        }
        !crate::live_share::is_active_for(&self.project, cx)
    }

    // Blocks, chips and focus.

    /// The shown dock changed shape, tabs or active tabs: rebuild what the
    /// chrome shows from it. A tool view whose last pane closed closes, and
    /// Code shows.
    fn layout_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.views.current();
        if view != ViewKind::Code && views::emptied(view, self.all_panels(cx).len()) == Emptied::Close {
            self.close_view(view, window, cx);
            return;
        }
        self.remove_empty_docks(window, cx);
        self.agents_give_way(window, cx);
        self.rebuild_blocks(cx);
        // The bookkeeping of what lives in the code view.
        if self.dock_area == self.views.code().dock {
            // Closing the problems block while a build runs keeps that
            // build's failure from opening it again.
            let problems_present = !self.panels_of::<ProblemsPanel>(cx).is_empty();
            if self.problems_present && !problems_present {
                self.problems_closed_run = build::running_id(cx);
            }
            self.problems_present = problems_present;
            // Commands that act on "the current file or terminal" fall back
            // to the first one still in the dock.
            let file_id = self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| file.entity_id());
            if !self.in_dock(file_id, cx) {
                match self.panels_of::<FilePanel>(cx).into_iter().next() {
                    Some(file) => self.set_active_file(&file, cx),
                    None => {
                        self.active_file = None;
                    }
                }
            }
            // The block holding the active file now shows another file in
            // front (a tab click, Ctrl+Tab): that one is active. Focus can't
            // say yet, since the pane brought forward has not drawn.
            if let Some(file_id) = self.active_file.as_ref().map(|file| PanelId::from(file.entity_id()))
                && let Some(front) = shown_instead(self.blocks.iter().map(|block| (&block.panels[..], block.active)), file_id)
                && let Some(front) = self.dock_area.read(cx).panel(front).and_then(|panel| panel.view().downcast::<FilePanel>().ok())
            {
                self.set_active_file(&front, cx);
            }
            let terminal_id = self.active_terminal.as_ref().and_then(WeakEntity::upgrade).map(|terminal| terminal.entity_id());
            if !self.in_dock(terminal_id, cx) {
                self.active_terminal = self.panels_of::<TerminalPanel>(cx).first().map(Entity::downgrade);
            }
        }
        self.last_focus = window.focused(cx);
        self.note_focus(window, cx);
        if self.focused_block.is_some_and(|node| !self.blocks.iter().any(|block| block.node == node)) {
            self.focused_block = None;
        }
        cx.notify();
    }

    fn rebuild_blocks(&mut self, cx: &App) {
        let dock = self.dock_area.read(cx);
        let mut blocks = Vec::with_capacity(self.blocks.len().max(4));
        for placement in BAR_ORDER {
            let Some(tree) = dock.layout(placement) else {
                continue;
            };
            tree.root().walk(&mut |node| {
                let PaneRef::Tabs { panels, active_ix } = node.kind() else {
                    return;
                };
                let live: Vec<PanelId> = panels.iter().copied().filter(|panel| dock.panel(*panel).is_some()).collect();
                let active = panels.get(active_ix).copied().filter(|panel| live.contains(panel)).or_else(|| live.first().copied());
                if let Some(active) = active {
                    blocks.push(Block { node: node.id(), panels: live, active });
                }
            });
        }
        self.blocks = blocks;
    }

    /// Redraw the status bar when the build's progress, the problem counts
    /// or the tests' state changed (the build notifies every tick while it
    /// runs).
    fn refresh_bar_signals(&mut self, cx: &mut Context<Self>) {
        let tests = test_panes::signals(cx);
        let signals = (build::is_running(cx), build::progress(cx), problems::counts_for(self.project.read(cx).root(), cx), tests);
        if signals != self.bar_signals {
            self.bar_signals = signals;
            cx.notify();
        }
    }

    /// Find the block holding focus; remember it and the file or terminal in
    /// it. Returns whether the focused block changed. Focus in an overlay
    /// (palette, menus, nest) keeps the last block.
    fn note_focus(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.last_focus.is_none() {
            return false;
        }
        let hit = {
            let dock = self.dock_area.read(cx);
            self.blocks.iter().find_map(|block| {
                let panel = dock.panel(block.active)?;
                panel.focus_handle(cx).contains_focused(window, cx).then(|| (block.node, block.active, panel.view()))
            })
        };
        let Some((node, _, view)) = hit else {
            return false;
        };
        if let Ok(file) = view.clone().downcast::<FilePanel>() {
            self.set_active_file(&file, cx);
        } else if let Ok(terminal) = view.downcast::<TerminalPanel>() {
            self.active_terminal = Some(terminal.downgrade());
        }
        let changed = self.focused_block != Some(node);
        self.focused_block = Some(node);
        changed
    }

    fn git_changed(&mut self, cx: &mut Context<Self>) {
        let git = self.project.read(cx).git().cloned();
        let changes = git.as_ref().map_or(0, |git| git.files.len());
        if changes != self.git_changes {
            self.git_changes = changes;
        }
    }

    fn set_active_file(&mut self, file: &Entity<FilePanel>, cx: &mut Context<Self>) {
        if self.active_file.as_ref().is_some_and(|active| active.entity_id() == file.entity_id()) {
            return;
        }
        self.active_file = Some(file.downgrade());
        self.history.visit(file.read(cx).path());
        self.push_recent(file.read(cx).path().to_path_buf());
    }

    /// The file pane in front, if any.
    pub fn active_file(&self) -> Option<Entity<FilePanel>> {
        self.active_file.as_ref().and_then(WeakEntity::upgrade)
    }

    /// The files open in editor tabs (the agents panel's "+ Context ›
    /// Open tabs").
    pub fn open_file_paths(&self, cx: &App) -> Vec<PathBuf> {
        self.panels_of::<FilePanel>(cx).iter().map(|file| file.read(cx).path().to_path_buf()).collect()
    }

    /// The terminal's last output for the agents panel's "+ Context ›
    /// Terminal output": what ran and its lines, from the terminal last
    /// used, else the first that has output.
    pub fn terminal_output(&self, cx: &App) -> Option<(SharedString, String)> {
        let active = self.active_terminal.as_ref().and_then(WeakEntity::upgrade);
        active
            .and_then(|terminal| terminal.read(cx).chat_output(cx))
            .or_else(|| self.panels_of::<TerminalPanel>(cx).iter().find_map(|terminal| terminal.read(cx).chat_output(cx)))
    }

    fn push_recent(&mut self, path: PathBuf) {
        self.recent.retain(|recent| !same_path(recent, &path));
        self.recent.push_front(path);
        self.recent.truncate(MAX_RECENT);
    }

    /// Select `panel` in its block and focus it, opening its dock and
    /// leaving another block's zoom first.
    fn focus_panel(&mut self, panel: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((placement, node)) = self.locate(panel, cx) else {
            return;
        };
        let Some(view) = self.dock_area.read(cx).panel(panel).cloned() else {
            return;
        };
        self.dock_area.update(cx, |dock, cx| {
            if dock.zoomed_group().is_some_and(|zoomed| zoomed != node) {
                dock.set_zoomed_out(window, cx);
            }
            if placement != DockPlacement::Center && !dock.is_dock_open(placement) {
                dock.toggle_dock(placement, window, cx);
            }
            dock.select_panel(panel, window, cx);
        });
        view.focus_handle(cx).focus(window, cx);
    }

    /// Bring the `ix`th tab of the editor group last focused (or the first
    /// one) forward and focus it (Alt+1..9).
    fn focus_block(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.run_from_dashboard(window, cx, move |workspace, window, cx| workspace.focus_block(ix, window, cx)) {
            return;
        }
        let panel = {
            let dock = self.dock_area.read(cx);
            let in_centre = |node: NodeId| dock.layout(DockPlacement::Center).is_some_and(|tree| tree.find_node(node).is_some());
            self.focused_block
                .filter(|node| in_centre(*node))
                .and_then(|node| self.blocks.iter().find(|block| block.node == node))
                .or_else(|| self.blocks.iter().find(|block| in_centre(block.node)))
                .and_then(|block| block.panels.get(ix).copied())
        };
        let Some(panel) = panel else {
            return;
        };
        self.close_transient(window, cx);
        self.focus_panel(panel, window, cx);
    }

    /// Currently focused live panel id (or last focused block's active panel).
    fn focused_panel_id(&self, window: &Window, cx: &App) -> Option<PanelId> {
        let dock = self.dock_area.read(cx);
        self.blocks
            .iter()
            .find(|block| dock.panel(block.active).is_some_and(|panel| panel.focus_handle(cx).contains_focused(window, cx)))
            .map(|block| block.active)
            .or_else(|| self.focused_block.and_then(|node| self.blocks.iter().find(|block| block.node == node)).map(|block| block.active))
            .or_else(|| self.active_file().map(|file| PanelId::from(file.entity_id())))
    }

    /// `dove::FocusPaneLeft/Right/Up/Down`: move keyboard focus spatially to
    /// the nearest visible pane in `direction` across splits and open docks.
    fn focus_pane_direction(&mut self, direction: dove_layout::Direction, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        if matches!(direction, dove_layout::Direction::Right)
            && self.sidebar_railed()
            && self.code_part_focus(true, cx).is_some_and(|f| f.contains_focused(window, cx))
        {
            self.close_over(window, cx);
            return;
        }
        if matches!(direction, dove_layout::Direction::Left)
            && self.agents_railed()
            && self.code_part_focus(false, cx).is_some_and(|f| f.contains_focused(window, cx))
        {
            self.close_over(window, cx);
            return;
        }
        let focused = self.focused_panel_id(window, cx);
        let mut tree = crate::layout_compat::from_live_dock_area(self.dock_area.read(cx), focused, cx);
        if let Some(target) = tree.focus_direction(direction) {
            self.focus_panel(PanelId::from_u64(target.0), window, cx);
        }
    }

    /// `dove::NextTab` / `dove::PreviousTab`: cycle to the next or previous tab
    /// (wrapping around) inside the currently focused pane group.
    fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        let focused = self.focused_panel_id(window, cx);
        // When the focused panel is the standalone Sidebar, cycle its internal tabs.
        if let Some(panel_id) = focused
            && let Some(block) = self.blocks.iter().find(|block| block.active == panel_id)
            && block.panels.len() == 1
            && let Some(sidebar) = self.dock_area.read(cx).panel(panel_id).and_then(|panel| panel.view().downcast::<SidebarPanel>().ok())
        {
            sidebar.update(cx, |sidebar, cx| {
                let all = SidebarTab::ALL;
                let ix = all.iter().position(|tab| *tab == sidebar.tab()).unwrap_or(0);
                let next = if forward { (ix + 1) % all.len() } else { (ix + all.len() - 1) % all.len() };
                sidebar.show_tab(all[next], window, cx);
            });
            return;
        }
        let mut tree = crate::layout_compat::from_live_dock_area(self.dock_area.read(cx), focused, cx);
        let target = if forward { tree.next_tab() } else { tree.prev_tab() };
        if let Some(target) = target {
            self.focus_panel(PanelId::from_u64(target.0), window, cx);
        }
    }

    /// `dove::FocusExplorer`: open (if hidden) and focus the Files sidebar
    /// without closing it when already open.
    fn focus_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(sidebar) = self.reveal_sidebar(SidebarTab::Files, window, cx) {
            sidebar.update(cx, |sidebar, cx| sidebar.show_tab(SidebarTab::Files, window, cx));
        }
    }

    /// `dove::ToggleOutline`: open and focus the sidebar's Outline tab, or
    /// return focus to the active editor when Outline is already focused.
    fn toggle_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let already_focused = self.code_layout.sidebar
            && self.panels_of::<SidebarPanel>(cx).into_iter().next().is_some_and(|sidebar| {
                let read = sidebar.read(cx);
                read.tab() == SidebarTab::Outline && read.focus_handle(cx).contains_focused(window, cx)
            });
        if already_focused {
            if self.sidebar_railed() {
                self.close_over(window, cx);
            } else if let Some(file) = self.active_file() {
                file.read(cx).focus_handle(cx).focus(window, cx);
            }
            return;
        }
        if let Some(sidebar) = self.reveal_sidebar(SidebarTab::Outline, window, cx) {
            sidebar.update(cx, |sidebar, cx| sidebar.show_tab(SidebarTab::Outline, window, cx));
        }
    }

    /// 0-based bookmarked lines in `path`.
    pub(crate) fn bookmark_lines_for(&self, path: &Path) -> Vec<usize> {
        self.bookmarks.lines_for_file(path)
    }

    fn persist_bookmarks(&self, cx: &App) {
        if self.blank {
            return;
        }
        let key = settings::project_key(&self.root(cx));
        let list = self.bookmarks.all().to_vec();
        settings::state::update(move |state| {
            if list.is_empty() {
                state.bookmarks.remove(&key);
            } else {
                state.bookmarks.insert(key, list);
            }
        });
    }

    fn sync_file_bookmarks(&self, path: &Path, cx: &mut Context<Self>) {
        let lines = self.bookmarks.lines_for_file(path);
        for file in self.panels_of::<FilePanel>(cx) {
            if same_path(file.read(cx).path(), path) {
                file.update(cx, |file, cx| file.set_bookmarks(&lines, cx));
            }
        }
    }

    /// Adjust bookmark line numbers when lines are inserted or deleted in `path`.
    pub(crate) fn adjust_bookmarks_for_edit(&mut self, path: &Path, edit_line: usize, line_delta: isize, cx: &mut Context<Self>) {
        if self.bookmarks.adjust_for_edit(path, edit_line, line_delta) {
            self.persist_bookmarks(cx);
            self.sync_file_bookmarks(path, cx);
        }
    }

    /// `dove::ToggleBookmark`: toggle a bookmark on the active file's current line.
    fn toggle_bookmark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.active_file() else {
            notify(window, cx, NoticeLevel::Info, "Open a file to toggle a bookmark");
            return;
        };
        let (path, line, preview) = {
            let read = file.read(cx);
            let line = read.cursor_line(cx);
            let preview = read.line_text(line, cx).map(|s| s.trim().chars().take(80).collect::<String>());
            (read.path().to_path_buf(), line, preview)
        };
        let added = self.bookmarks.toggle(path.clone(), line, preview);
        self.persist_bookmarks(cx);
        self.sync_file_bookmarks(&path, cx);
        let root = self.root(cx);
        let loc = crate::bookmarks::format_file_location(&path, Some(&root), line);
        let msg = if added { format!("Bookmark added at {loc}") } else { format!("Bookmark removed at {loc}") };
        notify(window, cx, NoticeLevel::Info, msg);
    }

    /// `dove::NextBookmark` / `dove::PreviousBookmark`: jump across project bookmarks.
    fn jump_bookmark(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_file().map(|file| {
            let read = file.read(cx);
            (read.path().to_path_buf(), read.cursor_line(cx))
        });
        let target = if forward {
            self.bookmarks.next_after(active.as_ref().map(|(p, _)| p.as_path()), active.as_ref().map_or(0, |(_, l)| *l))
        } else {
            self.bookmarks.prev_before(active.as_ref().map(|(p, _)| p.as_path()), active.as_ref().map_or(0, |(_, l)| *l))
        }
        .cloned();
        let Some(bookmark) = target else {
            notify(window, cx, NoticeLevel::Info, "No bookmarks set");
            return;
        };
        self.open_file_at(bookmark.path, bookmark.line as u32 + 1, 0, window, cx);
    }

    /// `dove::ListBookmarks`: open the Command Palette in Bookmarks mode.
    fn list_bookmarks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(PaletteMode::Bookmarks, window, cx);
    }

    /// Build enriched bookmark rows with live line previews for the Command Palette.
    fn bookmark_palette_items(&self, cx: &App) -> Vec<crate::palette::BookmarkItem> {
        let root = self.root(cx);
        let open_files = self.panels_of::<FilePanel>(cx);
        self.bookmarks
            .all()
            .iter()
            .map(|bm| {
                let live_preview = open_files
                    .iter()
                    .find(|file| same_path(file.read(cx).path(), &bm.path))
                    .and_then(|file| file.read(cx).line_text(bm.line, cx))
                    .map(|line| line.trim().chars().take(100).collect::<String>())
                    .filter(|s| !s.is_empty());
                let preview = live_preview.or_else(|| bm.label.clone());
                crate::palette::BookmarkItem {
                    path: bm.path.clone(),
                    display_path: crate::bookmarks::display_path(&bm.path, Some(&root)),
                    line: bm.line,
                    preview,
                }
            })
            .collect()
    }

    /// Give focus back to the last focused block.
    fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .focused_block
            .and_then(|node| self.blocks.iter().find(|block| block.node == node))
            .or_else(|| self.blocks.first())
            .map(|block| block.active);
        if let Some(active) = active {
            self.focus_panel(active, window, cx);
        }
    }

    // Overlays.

    /// Close the top bar's and status bar's popups.
    fn close_transient(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let popups = self.shell_popups.clone();
        popups.update(cx, |popups, cx| popups.close(window, cx));
    }

    /// Close everything floating, before a sheet or the nest takes over.
    pub(crate) fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        self.palette.update(cx, |palette, cx| palette.close(window, cx));
        if let Some(manager) = self.agents_manager.as_ref().filter(|manager| manager.read(cx).is_visible()) {
            manager.update(cx, |manager, cx| manager.hide(cx));
        }
        self.sessions_dialog = None;
        crate::live_share::close_overlay(window, cx);
        if self.hide_nest(cx) {
            self.refocus(window, cx);
        }
    }

    /// Close `panel` for the user: the one way every close affordance closes
    /// a pane (its tab's ✕ and the header's, the ⋯ menu's Close, the bottom
    /// bar's block menu, Close file, Close pane). The pane's own step comes
    /// first ([`Panel::confirm_close`]: a file with unsaved changes asks to
    /// save, a working agent asks to stop; either closes itself once
    /// answered), then [`Self::remove_panel_id`]: never refused for being
    /// the last pane of its group, its dock or the centre.
    ///
    /// [`Panel::confirm_close`]: gpui_kit::component::dock::Panel::confirm_close
    pub(crate) fn close_panel(&mut self, panel: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        let view = self
            .views
            .find(|slot| slot.dock.read(cx).panel(panel).is_some())
            .and_then(|kind| self.views.get(kind))
            .and_then(|slot| slot.dock.read(cx).panel(panel).cloned());
        let Some(view) = view else {
            return;
        };
        // The agents panel (its tab's ✕ in the editor area) is put away as
        // Ctrl L does: the same key brings its chats back.
        if view.panel_name(cx) == skin::AGENTS_PANEL {
            self.hide_agents_panel(window, cx);
            return;
        }
        if may_close(&view, window, cx) {
            self.note_closed(&view, cx);
            self.remove_panel_id(panel, window, cx);
        }
    }

    /// Show the Settings page at `page`, built the first time; "‹" and Esc
    /// go back to the view shown now.
    pub(crate) fn open_settings_page(&mut self, page: crate::settings::registry::Page, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_at(page, None, window, cx);
    }

    /// [`Self::open_settings_page`], scrolled to the section of the setting
    /// `at` (its registry id).
    pub(crate) fn open_settings_at(
        &mut self,
        page: crate::settings::registry::Page,
        at: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.run_from_dashboard(window, cx, move |workspace, window, cx| workspace.open_settings_at(page, at, window, cx)) {
            return;
        }
        self.close_overlays(window, cx);
        // Tab size's row shows what the `.editorconfig` says now, also when it
        // was written outside dove.
        crate::panes::file::prefs::forget_editorconfig();
        let back = self.views.current();
        self.open_page_view(ViewKind::Settings, window, cx);
        if let Some(view) = self.panels_of::<crate::pages::settings::SettingsView>(cx).into_iter().next() {
            view.update(cx, |view, cx| view.show(page, at, back, window, cx));
        }
        // Opened over the start screen: Settings shows in its place.
        crate::projects::settings_opened(self.weak.entity_id(), cx);
    }

    /// Leave the Settings page for view `back`.
    pub(crate) fn leave_settings(&mut self, back: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        match back {
            ViewKind::Agents | ViewKind::Changes | ViewKind::Run => self.open_page_view(back, window, cx),
            _ if back != ViewKind::Settings && self.views.is_open(back) => {
                self.show_view(back, window, cx);
            }
            _ => {
                self.enter_code(window, cx);
            }
        }
    }

    /// Open or focus the in-app Component Preview panel in the centre dock.
    pub(crate) fn open_component_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.run_from_dashboard(window, cx, Self::open_component_preview) {
            return;
        }
        self.close_overlays(window, cx);
        if self.dock_area != self.views.code().dock {
            self.enter_code(window, cx);
        }
        match self.panels_of::<crate::kit::preview::ComponentPreviewPanel>(cx).into_iter().next() {
            Some(existing) => self.focus_panel(PanelId::from(existing.entity_id()), window, cx),
            None => {
                let panel = cx.new(|cx| crate::kit::preview::ComponentPreviewPanel::new(window, cx));
                self.add_to_center(panel_handle(panel), window, cx);
            }
        }
    }

    // Agents.

    fn agents_manager_visible(&self, cx: &App) -> bool {
        self.agents_manager.as_ref().is_some_and(|manager| manager.read(cx).is_visible())
    }

    fn ensure_agents_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<AgentsManager> {
        self.agents_manager
            .get_or_insert_with(|| {
                let manager = cx.new(AgentsManager::new);
                self._subscriptions.push(cx.subscribe_in(
                    &manager,
                    window,
                    |this, _, event: &AgentsManagerEvent, window, cx| match event {
                        AgentsManagerEvent::OpenSession(session) => this.open_session(session.clone(), window, cx),
                        AgentsManagerEvent::OpenAgent(session, agent) => this.open_agent_chat(session.clone(), agent.clone(), window, cx),
                        AgentsManagerEvent::NewAgent => this.new_agent(window, cx),
                        AgentsManagerEvent::Dismissed => cx.notify(),
                    },
                ));
                // The new entity isn't in the workspace's render tree yet.
                cx.notify();
                manager
            })
            .clone()
    }

    fn show_agents_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        self.ensure_agents_manager(window, cx).update(cx, |manager, cx| manager.show(window, cx));
    }

    fn open_sessions_dialog(&mut self, tab: crate::pages::settings::sessions::SessionsTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        let root = (!self.blank).then(|| self.root(cx));
        let dialog = cx.new(|cx| crate::pages::settings::sessions::SessionsDialog::new(tab, root, window, cx));
        self._subscriptions.push(cx.subscribe(&dialog, |this, _, _: &crate::pages::settings::sessions::SessionsDialogDone, cx| {
            this.sessions_dialog = None;
            cx.notify();
        }));
        self.sessions_dialog = Some(dialog);
        cx.notify();
    }

    // The Flock flow editor.

    /// Open the editor on the saved flow `id`.
    pub fn open_flow_editor(&mut self, id: FlowId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            notify(window, cx, NoticeLevel::Error, "The Flock flow can't open: no configuration folder");
            return;
        };
        let store = Arc::new(FlowStore::open(&agent_dir));
        match store.load(&id) {
            Ok(flow) => {
                self.close_overlays(window, cx);
                let cwd = (!self.blank).then(|| self.root(cx));
                self.flow_editor.update(cx, |editor, cx| editor.open(flow, Some(store), cwd, window, cx));
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("The Flock flow can't open: {err}")),
        }
    }

    /// Open the editor on the flow a run ran (a task's Open flow ↗, a run's
    /// Replay): yours or the project's that has `id`; else `ran`, the flow as
    /// the run kept it, not saved: a new flow tried before its first save
    /// (the one in the editor when it's still open there), or a flow deleted
    /// since, which Restore flow brings back.
    pub fn open_run_flow(&mut self, id: FlowId, ran: Option<dove_flow::Flow>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            notify(window, cx, NoticeLevel::Error, "The Flock flow can't open: no configuration folder");
            return;
        };
        let root = (!self.blank).then(|| self.root(cx));
        // `Some(from the project)` for a deleted flow.
        let deleted = match FlowStore::open(&agent_dir).locate(root.as_deref(), &id) {
            dove_flow::store::Whereabouts::User => return self.open_flow_editor(id, window, cx),
            dove_flow::store::Whereabouts::Project(path) => return self.open_project_flow(path, window, cx),
            dove_flow::store::Whereabouts::Deleted { project } => Some(project),
            dove_flow::store::Whereabouts::Unsaved => None,
        };
        self.close_overlays(window, cx);
        if deleted.is_none() && self.flow_editor.update(cx, |editor, cx| editor.reveal_unsaved(&id, window, cx)) {
            return;
        }
        let Some(flow) = ran else {
            notify(window, cx, NoticeLevel::Error, "The Flock flow can't open: it was never saved and the run didn't keep it");
            return;
        };
        self.flow_editor.update(cx, |editor, cx| editor.open_ran(flow, deleted, root, window, cx));
    }

    /// Open the editor on the project flow file at `path` (`.dove/flows/<slug>.json`).
    pub fn open_project_flow(&mut self, path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match dove_flow::project::read(&path) {
            Ok(flow) => {
                self.close_overlays(window, cx);
                let cwd = (!self.blank).then(|| self.root(cx));
                self.flow_editor.update(cx, |editor, cx| {
                    editor.open_at(flow, Some(crate::flow_editor::doc::Place::Project(path)), None, cwd, window, cx)
                });
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("The flow can't open: {err}")),
        }
    }

    /// [`Self::open_project_flow`] on its Versions tab ("See what changed" of a pulled flow).
    pub fn open_project_flow_versions(&mut self, path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project_flow(path, window, cx);
        self.flow_editor.update(cx, |editor, cx| editor.show_versions(window, cx));
    }

    /// Open the editor on `flow`, not saved until Save flow (a new flow, a
    /// template's copy: `template` names it in the header).
    pub fn open_unsaved_flow(&mut self, flow: dove_flow::Flow, template: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        let cwd = (!self.blank).then(|| self.root(cx));
        self.flow_editor.update(cx, |editor, cx| editor.open_at(flow, None, Some(template.unwrap_or_default()), cwd, window, cx));
    }

    /// The Flows page's "Describe a flow…": a new flow Build with AI makes from `prompt`.
    pub fn build_flow_with_ai(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        let cwd = (!self.blank).then(|| self.root(cx));
        self.flow_editor.update(cx, |editor, cx| editor.build_with_ai(prompt, cwd, window, cx));
    }

    /// "Edit Flock flow…": the flow this project uses; with none of its own,
    /// a new one from the Flock (default) template (Settings maps it).
    fn edit_flock_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let store = FlowStore::open(&agent_dir);
        let root = self.root(cx);
        let id = match store.resolve(&root).0.filter(|id| id.as_str() != dove_flow::BUILTIN_ID && id.as_str() != dove_flow::OFF_ID) {
            Some(id) => id,
            None => {
                let Some(mut flow) = dove_flow::templates::template("flock") else { return };
                flow.name = "My Flock flow".to_owned();
                match store.create(flow) {
                    Ok(flow) => {
                        crate::flow_triggers::FlowLibrary::refresh_global(cx);
                        flow.id
                    }
                    Err(err) => {
                        notify(window, cx, NoticeLevel::Error, format!("A new Flock flow couldn't be saved: {err}"));
                        return;
                    }
                }
            }
        };
        self.open_flow_editor(id, window, cx);
    }

    /// Show `session`'s task in the Code view's agents panel.
    pub(crate) fn open_session(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.reveal_agents_panel(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.open(session, window, cx);
            });
        }
    }

    /// Show `session`'s task in the Code view's agents panel on `agent`'s
    /// own chat (a Flock worker by name), or on the task's chat for `None`:
    /// what clicking an agent in the task's team card or plan shows.
    pub(crate) fn open_agent_chat(
        &mut self,
        session: Entity<AgentSession>,
        agent: Option<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.reveal_agents_panel(window, cx) {
            panel.update(cx, |panel, cx| {
                panel.open_agent(session, agent, window, cx);
            });
        }
    }

    /// The whole output of tool call `call` of `session`, read-only, in the
    /// centre: a command's Show full output in the chat. Focuses the pane
    /// already showing it.
    pub(crate) fn open_tool_output(
        &mut self,
        session: Entity<AgentSession>,
        call: dove_agents::ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_code(window, cx);
        let existing = self.panels_of::<ToolOutputPanel>(cx).into_iter().find(|panel| panel.read(cx).shows(&session, &call));
        if let Some(existing) = existing {
            self.focus_panel(PanelId::from(existing.entity_id()), window, cx);
            return;
        }
        let panel = cx.new(|cx| ToolOutputPanel::new(self.deps(), session, call, window, cx));
        self.add_to_center(panel_handle(panel), window, cx);
    }

    /// A thought's full reasoning, formatted as Markdown with a Raw toggle and
    /// Copy, in the centre workspace. Focuses the pane already showing it.
    pub(crate) fn open_thought(
        &mut self,
        session: Entity<AgentSession>,
        item: dove_agents::ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_code(window, cx);
        let existing = self.panels_of::<ThoughtPanel>(cx).into_iter().find(|panel| panel.read(cx).shows(&session, &item));
        if let Some(existing) = existing {
            self.focus_panel(PanelId::from(existing.entity_id()), window, cx);
            return;
        }
        let panel = cx.new(|cx| ThoughtPanel::new(self.deps(), session, item, window, cx));
        self.add_to_center(panel_handle(panel), window, cx);
    }

    /// Add `panel` as a new tab of the focused centre block, else of the
    /// active file's; the welcome screen gives way to it.
    fn add_to_center(&mut self, panel: Arc<dyn BasePanelView>, window: &mut Window, cx: &mut Context<Self>) {
        let id = panel.panel_id(cx);
        let target = self
            .focused_block
            .and_then(|node| self.blocks.iter().find(|block| block.node == node))
            .map(|block| block.active)
            .or_else(|| self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| PanelId::from(file.entity_id())))
            .and_then(|panel| self.locate(panel, cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Tabs { node, ix: None, activate: true });
        self.add_panel(panel, DockPlacement::Center, target, window, cx);
        for welcome in self.panels_of::<WelcomePanel>(cx) {
            if PanelId::from(welcome.entity_id()) != id {
                self.dock_area.update(cx, |dock, cx| dock.remove_panel(welcome, window, cx));
            }
        }
    }

    /// The multi-agent orchestration view of `session` (a Flock
    /// run): the lead's block in the centre, Workers beside it and Needs
    /// you under Workers. A session on a Flock flow of the user's opens
    /// with the flow's live run in the centre (Lead in a tab beside it) and
    /// Needs you on the right. One already open is focused instead.
    pub fn open_orchestration(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panes::orchestration::{Orchestration, lead::LeadPanel, needs::NeedsPanel, workers::WorkersPanel};
        self.close_transient(window, cx);
        let open = self
            .views
            .get(ViewKind::Orchestration)
            .is_some_and(|slot| slot.session.as_ref().is_some_and(|open| open.entity_id() == session.entity_id()));
        if open {
            self.show_view(ViewKind::Orchestration, window, cx);
            return;
        }
        // One view, of the latest run asked for: another run's view goes.
        let gap = tokens(cx).pane_gap;
        let orchestration = cx.new(|cx| Orchestration::new(session.clone(), cx));
        let deps = self.deps();
        let lead = cx.new(|cx| LeadPanel::new(deps.clone(), Some(orchestration.clone()), window, cx));
        let needs = cx.new(|cx| NeedsPanel::new(deps.clone(), Some(orchestration.clone()), window, cx));
        let own_flow = session.read(cx).flow().is_some_and(|flow| flow.is_custom());
        let layout = if own_flow {
            let run = cx.new(|cx| crate::flow_editor::run_view::FlowRunPanel::new(deps, Some(orchestration), window, cx));
            DockLayout::h_split()
                .child(
                    DockLayout::tabs().panel_view(panel_handle(run), cx).panel_view(panel_handle(lead.clone()), cx).active_index(0),
                    None,
                )
                .child(
                    DockLayout::tabs().panel_view(panel_handle(needs), cx),
                    Some(frame_size(ORCHESTRATION_FLOW_NEEDS_WIDTH, window.viewport_size().width) + gap),
                )
        } else {
            let workers = cx.new(|cx| WorkersPanel::new(deps, Some(orchestration), cx));
            DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(panel_handle(lead.clone()), cx), Some(ORCHESTRATION_LEAD_WIDTH + gap))
                .child(
                    DockLayout::v_split()
                        .child(DockLayout::tabs().panel_view(panel_handle(workers), cx), Some(ORCHESTRATION_WORKERS_HEIGHT + gap))
                        .child(DockLayout::tabs().panel_view(panel_handle(needs), cx), Some(ORCHESTRATION_NEEDS_HEIGHT + gap)),
                    Some(ORCHESTRATION_SIDE_WIDTH + gap),
                )
        };
        let primary = PanelId::from(lead.entity_id());
        self.build_view(ViewKind::Orchestration, layout, primary, Some(session.downgrade()), window, cx);
        self.show_view(ViewKind::Orchestration, window, cx);
        if !own_flow {
            lead.update(cx, |lead, cx| lead.focus_input(window, cx));
        }
    }

    /// "Orchestration view": the project's latest run with workers (else
    /// its latest Flock session); an empty view when the project has none.
    fn open_latest_orchestration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        if let Some(session) = crate::panes::orchestration::run_session(&root, cx) {
            self.open_orchestration(session, window, cx);
            return;
        }
        let empty = self.views.get(ViewKind::Orchestration).is_some_and(|slot| slot.session.is_none());
        if !empty {
            // Another project's run, or none: the view shows no run.
            self.close_view(ViewKind::Orchestration, window, cx);
            let lead = cx.new(|cx| crate::panes::orchestration::lead::LeadPanel::empty(self.deps(), window, cx));
            let primary = PanelId::from(lead.entity_id());
            let layout = DockLayout::tabs().panel_view(panel_handle(lead), cx);
            self.build_view(ViewKind::Orchestration, layout, primary, None, window, cx);
        }
        self.show_view(ViewKind::Orchestration, window, cx);
    }

    /// Start Flock in the workspace folder, send `prompt` as its first
    /// message when given, and open its block with the composer focused.
    fn start_flock(&mut self, prompt: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = self.startable_flock(window, cx) else {
            return;
        };
        self.close_transient(window, cx);
        let root = self.root(cx);
        let session = AgentStore::global(cx).update(cx, |store, cx| store.start(&flock, root, cx));
        if let Some(prompt) = prompt {
            session.update(cx, |session, cx| session.prompt(prompt, Vec::new(), cx));
        }
        self.open_session(session, window, cx);
    }

    /// Flock when it can start now, or a notice saying why not.
    fn startable_flock(&self, window: &mut Window, cx: &mut App) -> Option<AgentInfo> {
        let store = AgentStore::read_global(cx);
        let flock = store.startable().cloned();
        if flock.is_none() {
            let text = if store.flock().is_none() {
                "Agents are still loading"
            } else {
                "Agents can't start yet: sign in or add an API key in Settings > Providers"
            };
            notify(window, cx, NoticeLevel::Info, text);
        }
        flock
    }

    /// Ctrl+Shift+A: a new Flock session.
    fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_flock(None, window, cx);
    }

    /// The palette's "Chat history": over the agents panel.
    fn show_chat_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        crate::panes::agents_panel::show_history(window, cx);
    }

    /// `prompt` to a new Flock session (the flight sheet's Ask row, the
    /// editor's hover card, Ask agent buttons).
    pub fn ask_agent(&mut self, prompt: String, window: &mut Window, cx: &mut Context<Self>) {
        self.start_flock(Some(prompt), window, cx);
    }

    /// "Open pull request" (the Git panel, the inbox's New, the palette):
    /// the sheet for the checked-out branch.
    fn new_pull_request(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        let root = self.project.read(cx).git_root().map_or_else(|| self.root(cx), Into::into);
        crate::pr_flock::sheet::open(root, None, window, cx);
    }

    /// Ask Flock to address PR `number`'s unresolved review (the inbox's F,
    /// the PR header's button): its threads become the jobs of a Flock run
    /// in a worktree of the PR's branch (the user's checkout stays as it
    /// is), whose block opens.
    pub(crate) fn address_review(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = self.startable_flock(window, cx) else {
            return;
        };
        let root: PathBuf = self.project.read(cx).git_root().map_or_else(|| self.root(cx), Into::into);
        notify(window, cx, NoticeLevel::Info, format!("Getting #{number} ready for a task\u{2026}"));
        let work = cx.background_executor().spawn({
            let root = root.clone();
            async move { crate::pr_flock::run::prepare(&root, number) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = work.await;
            let _ = this.update_in(cx, |workspace, window, cx| match prepared {
                Ok(prepared) => {
                    let (tree, brief) = (prepared.tree.clone(), prepared.brief.clone());
                    let prompt = crate::pr_flock::jobs::prompt(&prepared.pr);
                    let session = AgentStore::global(cx).update(cx, |store, cx| store.start(&flock, tree, cx));
                    session.update(cx, |session, cx| session.rename(format!("Address review on #{number}").into(), cx));
                    crate::pr_flock::run::ReviewRun::register(root, prepared, &session, cx);
                    session.update(cx, |session, cx| session.prompt(prompt, vec![dove_agents::Attachment::from_path(brief)], cx));
                    // The run shows in the pull request's Conversation (its
                    // card has Open task), where its replies land.
                    let visible = crate::projects::is_shown(workspace.weak.entity_id(), cx);
                    workspace.open_pull_conversation(number, visible, window, cx);
                }
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("Can't start a task for #{number}: {err:#}")),
            });
        })
        .detach();
    }

    fn nest_cards(&self, cx: &App) -> Vec<NestCard> {
        let t = tokens(cx);
        let dock = self.dock_area.read(cx);
        let project = self.project.read(cx);
        let changes = self.git_changes;
        self.blocks
            .iter()
            .filter_map(|block| {
                let panel = dock.panel(block.active)?;
                let summary = summarize(panel, cx);
                let (subtitle, status): (SharedString, _) = match &summary.kind {
                    NestKind::File(path) | NestKind::Markdown(path) => (
                        path.parent()
                            .and_then(|parent| project.relative(parent))
                            .filter(|folder| !folder.is_empty())
                            .map(SharedString::from)
                            .unwrap_or_else(|| project.name()),
                        summary.dirty.then(|| (SharedString::new_static("edited"), t.warning)),
                    ),
                    NestKind::Git => (
                        project
                            .git()
                            .map(|git| SharedString::from(git.branch.name.clone()))
                            .unwrap_or_else(|| SharedString::new_static("no repository")),
                        (changes > 0).then(|| (SharedString::from(format!("{changes} changed")), t.git_modified)),
                    ),
                    NestKind::Explorer => (project.name(), None),
                    NestKind::Terminal | NestKind::Welcome => (home_relative(project.root()), None),
                    NestKind::Build => {
                        (home_relative(project.root()), build::is_running(cx).then(|| (SharedString::new_static("building"), t.accent)))
                    }
                    NestKind::Problems => {
                        let (errors, warnings) = problems::counts_for(project.root(), cx);
                        (
                            project.name(),
                            match (errors, warnings) {
                                (0, 0) => None,
                                (0, warnings) => Some((SharedString::from(format!("{warnings} warnings")), t.warning)),
                                (errors, _) => Some((SharedString::from(format!("{errors} errors")), t.danger)),
                            },
                        )
                    }
                    NestKind::Tests => {
                        let failed = test_panes::failed_count(cx);
                        (
                            project.name(),
                            if test_panes::is_running(cx) {
                                Some((SharedString::new_static("testing"), t.accent))
                            } else {
                                (failed > 0).then(|| (SharedString::from(format!("{failed} failed")), t.danger))
                            },
                        )
                    }
                    NestKind::Agent => (home_relative(project.root()), None),
                };
                Some(NestCard {
                    id: panel.view().entity_id(),
                    kind: summary.kind,
                    title: summary.label,
                    subtitle,
                    status,
                    active: self.focused_block == Some(block.node),
                })
            })
            .collect()
    }

    fn visible_nest(&self, cx: &App) -> Option<&Entity<NestView>> {
        self.nest.as_ref().filter(|nest| nest.read(cx).is_visible())
    }

    fn hide_nest(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(nest) = self.visible_nest(cx) else { return false };
        nest.update(cx, |nest, cx| nest.hide(cx));
        self.nest_held = false;
        true
    }

    fn ensure_nest(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<NestView> {
        self.nest
            .get_or_insert_with(|| {
                let nest = cx.new(NestView::new);
                self._subscriptions.push(cx.subscribe_in(&nest, window, |this, nest, event: &NestEvent, window, cx| {
                    this.nest_held = false;
                    nest.update(cx, |nest, cx| nest.hide(cx));
                    if let NestEvent::Open(id) = event {
                        this.focus_panel(PanelId::from(*id), window, cx);
                    }
                }));
                cx.notify();
                nest
            })
            .clone()
    }

    /// Ctrl+Tab. Held (hold mode): the first press shows the nest on the next
    /// block, further presses step on, and releasing Ctrl opens the
    /// selection. Toggle mode, or from the palette: show or hide it.
    fn nest_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !settings::store::get::<bool>("appearance.panes_overview", None)
            || self.agents_manager_visible(cx)
            || self.sessions_dialog.is_some()
            || self.flow_editor.read(cx).is_visible()
        {
            return;
        }
        let held =
            settings::store::get::<NestMode>("appearance.panes_overview_opens", None) == NestMode::Hold && window.modifiers().control;
        if held {
            self.nest_held = true;
            let nest = match self.visible_nest(cx) {
                Some(nest) => nest.clone(),
                None => self.show_nest(window, cx),
            };
            nest.update(cx, |nest, cx| nest.select_next(cx));
        } else if self.hide_nest(cx) {
            self.refocus(window, cx);
        } else {
            self.show_nest(window, cx);
        }
    }

    fn show_nest(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<NestView> {
        self.close_transient(window, cx);
        self.palette.update(cx, |palette, cx| palette.close(window, cx));
        let cards = self.nest_cards(cx);
        let name = self.project.read(cx).name();
        let nest = self.ensure_nest(window, cx);
        nest.update(cx, |nest, cx| {
            nest.set_workspace(name, cx);
            nest.set_cards(cards, cx);
            nest.show(window, cx);
        });
        nest
    }

    // Finding panes.

    /// The shown view's panes.
    fn all_panels(&self, cx: &App) -> Vec<Arc<dyn BasePanelView>> {
        panels_in(self.dock_area.read(cx))
    }

    /// Whether the shown view has any pane left to close.
    pub(crate) fn has_panes(&self, cx: &App) -> bool {
        !self.all_panels(cx).is_empty()
    }

    /// The file panes with unsaved changes, in every open view.
    pub(crate) fn unsaved_files(&self, cx: &App) -> Vec<Entity<FilePanel>> {
        self.views
            .iter()
            .flat_map(|(_, slot)| panels_in(slot.dock.read(cx)))
            .filter_map(|panel| panel.view().downcast::<FilePanel>().ok())
            .filter(|file| file.read(cx).is_dirty())
            .collect()
    }

    pub(crate) fn panels_of<T: 'static>(&self, cx: &App) -> Vec<Entity<T>> {
        self.all_panels(cx).into_iter().filter_map(|panel| panel.view().downcast::<T>().ok()).collect()
    }

    /// This project's Run page, once the Run view was opened.
    pub(crate) fn run_page(&self, cx: &App) -> Option<Entity<RunPage>> {
        self.panels_of::<RunPage>(cx).into_iter().next()
    }

    fn focused_panel(&self, window: &Window, cx: &App) -> Option<Arc<dyn BasePanelView>> {
        self.all_panels(cx).into_iter().find(|panel| panel.focus_handle(cx).contains_focused(window, cx))
    }

    /// Whether the panel entity `id` is still somewhere in the dock.
    fn in_dock(&self, id: Option<EntityId>, cx: &App) -> bool {
        id.is_some_and(|id| self.locate(PanelId::from(id), cx).is_some())
    }

    /// Where a panel lives: its region and its tab group.
    fn locate(&self, panel: PanelId, cx: &App) -> Option<(DockPlacement, NodeId)> {
        let dock = self.dock_area.read(cx);
        BAR_ORDER
            .into_iter()
            .find_map(|placement| dock.layout(placement).and_then(|tree| tree.find_panel_node(panel)).map(|node| (placement, node)))
    }

    fn add_panel(
        &mut self,
        panel: Arc<dyn BasePanelView>,
        placement: DockPlacement,
        target: Option<InsertTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The empty window has no dock: whatever wanted a pane needs a
        // project.
        if self.blank {
            notify(window, cx, NoticeLevel::Info, "Open a project first: no project is open");
            return;
        }
        let id = panel.panel_id(cx);
        // A pane for a side dock never joins the sidebar's or the agents
        // panel's group, where it would cover them.
        let target = target.or_else(|| self.side_target(placement, cx));
        let size = match placement {
            DockPlacement::Left => Some(tokens(cx).left_dock_width),
            DockPlacement::Right => Some(tokens(cx).right_dock_width),
            DockPlacement::Bottom => Some(tokens(cx).bottom_dock_height),
            DockPlacement::Center => None,
        };
        let focus = panel.focus_handle(cx);
        self.dock_area.update(cx, |dock, cx| {
            // Adding shows the pane in the region's first tab group before it
            // moves to `target`; the group it leaves would then show its last
            // tab rather than the one it showed. Each group shows it again.
            let mut shown = Vec::new();
            if target.is_some()
                && let Some(tree) = dock.layout(placement)
            {
                shown_panels(tree.root(), &mut shown);
            }
            dock.add_panel_view(panel, placement, size, window, cx);
            if let Some(target) = target {
                dock.move_panel(id, target, window, cx);
            }
            for panel in shown {
                dock.select_panel(panel, window, cx);
            }
            if placement != DockPlacement::Center {
                dock.set_dock_collapsible(placement, true, window, cx);
                if !dock.is_dock_open(placement) {
                    dock.toggle_dock(placement, window, cx);
                }
            }
            dock.select_panel(id, window, cx);
            // Out from under a maximized block.
            if dock.zoomed_group().is_some_and(|zoomed| dock.layout(placement).and_then(|tree| tree.find_panel_node(id)) != Some(zoomed)) {
                dock.set_zoomed_out(window, cx);
            }
        });
        focus.focus(window, cx);
    }

    /// Take `panel` out of the view holding it. A tool view left without
    /// panes closes; the code view may be left empty.
    pub fn remove_panel<P: gpui_kit::component::dock::Panel>(&mut self, panel: Entity<P>, window: &mut Window, cx: &mut Context<Self>) {
        self.remove_panel_id(PanelId::from(panel.entity_id()), window, cx);
    }

    /// [`Self::remove_panel`] by id, for any kind of pane: out of whichever
    /// view and dock hold it, with any side dock it leaves empty, however
    /// alone it was there. Nothing takes its place; the keys it had go to
    /// the tab shown in its place, or the first pane left.
    pub(crate) fn remove_panel_id(&mut self, panel: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.views.find(|slot| slot.dock.read(cx).panel(panel).is_some()) else {
            return;
        };
        let Some(dock) = self.views.get(kind).map(|slot| slot.dock.clone()) else {
            return;
        };
        let had_focus = dock.read(cx).panel(panel).is_some_and(|view| view.focus_handle(cx).contains_focused(window, cx));
        dock.update(cx, |dock, cx| remove_from_dock(dock, panel, window, cx));
        if views::emptied(kind, panels_in(dock.read(cx)).len()) == Emptied::Close {
            self.close_view(kind, window, cx);
        } else if had_focus && dock == self.dock_area {
            self.rebuild_blocks(cx);
            self.refocus(window, cx);
        }
    }

    /// Take away every side dock left with no panel (closed, emptied or
    /// dragged out), so the centre gets its space instead of an empty island,
    /// and save the layout if one went. Closing would not do: a closed bottom
    /// dock keeps a strip for its tab bar under the centre only, which left
    /// the centre's bottom edge above the side docks'. [`Self::add_panel`]
    /// creates the dock again when a panel goes back into it.
    fn remove_empty_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_area.update(cx, |dock, cx| remove_empty_docks(dock, window, cx)) {
            self.save_layout_now(cx);
        }
    }

    // Commands.

    /// The file pane showing `path` in the code view, where files live.
    pub(crate) fn open_file_panel(&self, path: &Path, cx: &App) -> Option<Entity<FilePanel>> {
        panels_in(self.views.code().dock.read(cx))
            .into_iter()
            .filter_map(|panel| panel.view().downcast::<FilePanel>().ok())
            .find(|panel| same_path(panel.read(cx).path(), path))
    }

    /// The open file pane showing `path`, if any.
    pub(crate) fn file_panel(&self, path: &Path, cx: &App) -> Option<Entity<FilePanel>> {
        self.open_file_panel(path, cx)
    }

    /// The file panes showing `path`, or a file inside it when it is a
    /// folder: the ones a rename or delete in the files block moves or
    /// closes.
    pub(crate) fn file_panels_under(&self, path: &Path, cx: &App) -> Vec<Entity<FilePanel>> {
        panels_in(self.views.code().dock.read(cx))
            .into_iter()
            .filter_map(|panel| panel.view().downcast::<FilePanel>().ok())
            .filter(|panel| panel.read(cx).path().starts_with(path))
            .collect()
    }

    /// The files block renamed `from` to `to`: the file panes showing it, or
    /// a file in it, show the new path with their tabs and buffers as they
    /// were, and the recent files and the top strip's path follow.
    pub(crate) fn follow_rename(&mut self, from: &Path, to: &Path, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panes::explorer::moved;
        for panel in self.file_panels_under(from, cx) {
            if let Some(path) = moved(panel.read(cx).path(), from, to) {
                panel.update(cx, |panel, cx| panel.set_path(path, window, cx));
            }
        }
        for recent in &mut self.recent {
            if let Some(path) = moved(recent, from, to) {
                *recent = path;
            }
        }
        cx.notify();
    }

    /// The files block moved `path` to the Recycle Bin or the Trash: its file panes (and
    /// those of the files in it) close, unsaved or not.
    pub(crate) fn close_files_under(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        for panel in self.file_panels_under(path, cx) {
            self.remove_panel(panel, window, cx);
        }
        self.recent.retain(|recent| !recent.starts_with(path));
    }

    /// An undo of an agent's changes removed `paths` (files it made): their
    /// file panes close as a delete in the files block closes them, except
    /// one holding unsaved edits, which stays with them.
    pub(crate) fn close_removed_files(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        for path in paths.iter().filter(|path| !path.exists()) {
            for panel in self.file_panels_under(path, cx) {
                if !panel.read(cx).is_dirty() {
                    self.remove_panel(panel, window, cx);
                }
            }
            self.recent.retain(|recent| recent != path);
        }
    }

    /// Open `path` in the centre of the code view, or focus it if it is
    /// already open. From a tool view, Code shows first.
    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // Over All projects too: the file shows.
        crate::projects::leave_start(self.weak.entity_id(), cx);
        self.enter_code(window, cx);
        if let Some(existing) = self.open_file_panel(&path, cx) {
            self.focus_panel(PanelId::from(existing.entity_id()), window, cx);
            self.set_active_file(&existing, cx);
            self.reveal_in_explorer(&path, cx);
            return;
        }
        // Open beside the current file, so splits keep their own tabs.
        let target = self
            .active_file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|file| self.locate(PanelId::from(file.entity_id()), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Tabs { node, ix: None, activate: true });
        self.open_new_file(path, target, window, cx);
    }

    /// Open `path` in a new split right of the current file (or focus it
    /// where it is already open).
    pub(crate) fn open_file_split(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        crate::projects::leave_start(self.weak.entity_id(), cx);
        self.enter_code(window, cx);
        if self.open_file_panel(&path, cx).is_some() {
            self.open_file(path, window, cx);
            return;
        }
        let target = self
            .active_file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|file| self.locate(PanelId::from(file.entity_id()), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Split { node, placement: Placement::Right, size: None });
        self.open_new_file(path, target, window, cx);
    }

    fn open_new_file(&mut self, path: PathBuf, target: Option<InsertTarget>, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.new(|cx| FilePanel::new(self.deps(), path.clone(), false, window, cx));
        let id = PanelId::from(panel.entity_id());
        self.add_panel(panel_handle(panel.clone()), DockPlacement::Center, target, window, cx);
        self.set_active_file(&panel, cx);

        // The welcome screen gives way to the first file.
        for welcome in self.panels_of::<WelcomePanel>(cx) {
            if PanelId::from(welcome.entity_id()) != id {
                self.dock_area.update(cx, |dock, cx| dock.remove_panel(welcome, window, cx));
            }
        }
        self.reveal_in_explorer(&path, cx);
        // The disassembly's colour bands, if this is its function's source.
        crate::panes::disasm::relink_later(cx);
    }

    fn reveal_in_explorer(&self, path: &Path, cx: &mut Context<Self>) {
        for sidebar in self.panels_of::<SidebarPanel>(cx) {
            sidebar.update(cx, |sidebar, cx| sidebar.reveal(path, cx));
        }
    }

    /// Show the sidebar's Files tab (the sidebar there is: docked, railed
    /// or hidden, or a new one docked on the left when there is none), with
    /// `path` (a folder, or a file: a file pane's Reveal in Files) selected
    /// in it.
    pub(crate) fn pin_files(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<SidebarPanel>> {
        let sidebar = self.reveal_sidebar(SidebarTab::Files, window, cx)?;
        sidebar.update(cx, |sidebar, cx| {
            sidebar.show_tab(SidebarTab::Files, window, cx);
            sidebar.reveal(path, cx);
        });
        Some(sidebar)
    }

    /// Show the sidebar's Files tab with folder `path` expanded and selected
    /// so its contents can be browsed immediately.
    pub(crate) fn reveal_folder(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<SidebarPanel>> {
        crate::projects::leave_start(self.weak.entity_id(), cx);
        let sidebar = self.reveal_sidebar(SidebarTab::Files, window, cx)?;
        sidebar.update(cx, |sidebar, cx| {
            sidebar.show_tab(SidebarTab::Files, window, cx);
            sidebar.reveal_folder(path, cx);
        });
        Some(sidebar)
    }

    fn new_terminal_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TerminalPanel> {
        let cwd = self.terminal_cwd(cx);
        cx.new(|cx| TerminalPanel::new(self.deps(), cwd, window, cx))
    }

    /// Where a new terminal starts (Settings › Terminal › Start in): the
    /// project folder, the open file's folder, or home.
    pub(crate) fn terminal_cwd(&self, cx: &App) -> PathBuf {
        let open_file = self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| file.read(cx).path().to_path_buf());
        crate::panes::terminal::prefs::start_in(&self.root(cx), open_file.as_deref())
    }

    /// Open a terminal tab in the bottom dock.
    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_cwd(cx);
        self.new_terminal_in(cwd, window, cx);
    }

    /// Open a terminal tab in `cwd`, in the code view's bottom dock: a file
    /// pane's Open in terminal here, Run's terminal, a Flow card's command.
    pub fn new_terminal_in(&mut self, cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Entity<TerminalPanel> {
        self.new_terminal_in_with_shell(cwd, None, window, cx)
    }

    /// Open a terminal tab in `cwd` running `shell` when given (else the
    /// default shell or remote host shell), in the code view's bottom dock.
    pub(crate) fn new_terminal_in_with_shell(
        &mut self,
        cwd: PathBuf,
        shell: Option<crate::panes::terminal::Shell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPanel> {
        self.enter_code(window, cx);
        let terminal = match shell {
            Some(shell) => cx.new(|cx| TerminalPanel::with_shell(self.deps(), cwd, shell, window, cx)),
            None => cx.new(|cx| TerminalPanel::new(self.deps(), cwd, window, cx)),
        };
        let target = self.new_terminal_target(cx);
        self.active_terminal = Some(terminal.downgrade());
        self.add_panel(panel_handle(terminal.clone()), DockPlacement::Bottom, target, window, cx);
        terminal
    }

    /// Where a new terminal tab goes: in the bottom tab group of the last
    /// active terminal (or the first one holding a terminal), right after
    /// its last terminal, so terminals stay together before Problems and
    /// Output. None (the bottom dock's own place) when none is there.
    pub(crate) fn new_terminal_target(&self, cx: &App) -> Option<InsertTarget> {
        let dock = self.dock_area.read(cx);
        let is_terminal = |panel: &PanelId| dock.panel(*panel).is_some_and(|view| view.view().downcast::<TerminalPanel>().is_ok());
        let active = self.active_terminal.as_ref().and_then(WeakEntity::upgrade).map(|terminal| PanelId::from(terminal.entity_id()));
        let mut groups = Vec::new();
        dock.layout(DockPlacement::Bottom)?.root().walk(&mut |node| {
            if let PaneRef::Tabs { panels, .. } = node.kind()
                && let Some(last) = panels.iter().rposition(&is_terminal)
            {
                groups.push((node.id(), last, active.is_some_and(|active| panels.contains(&active))));
            }
        });
        let (node, last, _) = groups.iter().find(|(_, _, active)| *active).or(groups.first()).copied()?;
        Some(InsertTarget::Tabs { node, ix: Some(last + 1), activate: true })
    }

    /// A terminal tab in the code view's bottom dock showing an agent's
    /// service, when the service runs in this workspace's folder. It goes
    /// to the Code view whichever view shows (a task is often started from
    /// Agents), and the shown view and focus stay.
    fn open_service(&mut self, feed: dove_agent::tools::service::ServiceFeed, window: &mut Window, cx: &mut Context<Self>) {
        // Settings › Terminal › Show agents' terminals: "Only under Run"
        // leaves them to Run › Background.
        if self.blank || !crate::panes::terminal::prefs::agents_as_tabs() {
            return;
        }
        let root = self.root(cx);
        if !(feed.cwd().starts_with(&root) || same_path(feed.cwd(), &root)) {
            return;
        }
        let terminal = cx.new(|cx| TerminalPanel::service(self.deps(), feed, cx));
        let focused = window.focused(cx);
        self.add_to_code_bottom(panel_handle(terminal), window, cx);
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
    }

    /// The terminal tab of an agent's command ("Open in Terminal →" under
    /// it in the chat) in the code view's bottom dock, focused: the tab
    /// showing it already, else a new one.
    pub(crate) fn show_agent_command(&mut self, feed: crate::panes::terminal::CommandFeed, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let shown = self.panels_of::<TerminalPanel>(cx).into_iter().find(|terminal| terminal.read(cx).shows_command(&feed));
        let terminal = match shown {
            Some(terminal) => terminal,
            None => {
                let terminal = cx.new(|cx| TerminalPanel::command(self.deps(), feed, cx));
                self.add_to_code_bottom(panel_handle(terminal.clone()), window, cx);
                terminal
            }
        };
        self.focus_panel(PanelId::from(terminal.entity_id()), window, cx);
    }

    /// The terminal tab of an agent's service ("Logs" on its card in the
    /// chat) in the code view's bottom dock, focused: the tab showing it
    /// already, else a new one.
    pub(crate) fn show_service(&mut self, feed: dove_agent::tools::service::ServiceFeed, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let shown = self.panels_of::<TerminalPanel>(cx).into_iter().find(|terminal| terminal.read(cx).service_pid() == Some(feed.pid()));
        let terminal = match shown {
            Some(terminal) => terminal,
            None => {
                let terminal = cx.new(|cx| TerminalPanel::service(self.deps(), feed, cx));
                self.add_to_code_bottom(panel_handle(terminal.clone()), window, cx);
                terminal
            }
        };
        self.focus_panel(PanelId::from(terminal.entity_id()), window, cx);
    }

    /// Spawn a declarative task by `name` from user `<config>/dove/tasks.jsonc`
    /// or project `<project>/.dove/tasks.jsonc`.
    ///
    /// Tasks originating from a project repository (`TaskSource::Project`) are
    /// workspace-trust gated: untrusted workspaces prompt with an explicit
    /// confirmation modal showing the exact command, arguments, and file path
    /// before executing anything.
    pub(crate) fn spawn_declarative_task(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let project_root = (!self.blank).then(|| self.root(cx));
        let Some(def) = crate::task_runner::find_task(name, project_root.as_deref()) else {
            notify(window, cx, NoticeLevel::Error, format!("Task \"{name}\" was not found in tasks.jsonc."));
            return;
        };

        let agent_dir = dove_agents::native::agent_dir();
        match crate::task_runner::evaluate_task_trust(&def.source, project_root.as_deref(), agent_dir.as_deref()) {
            crate::task_runner::TrustDecision::Allow => self.run_trusted_declarative_task(def, window, cx),
            crate::task_runner::TrustDecision::NeedsConfirmation => {
                let Some(root) = project_root else {
                    notify(window, cx, NoticeLevel::Error, format!("Cannot run project task \"{}\" without an open project.", def.label));
                    return;
                };
                let project_name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
                let cmd_preview = if def.args.is_empty() { def.command.clone() } else { format!("{} {}", def.command, def.args.join(" ")) };
                let detail = format!(
                    "Command: {cmd_preview}\nSource: {}\n\nTrusting {project_name} lets its .dove/tasks.jsonc tasks run without asking again. You can change this later in Settings \u{203a} Projects.",
                    def.source.path().display()
                );
                let answer = crate::chrome::confirm::Confirm::new(format!("Trust {project_name} and run \"{}\"?", def.label))
                    .detail(detail)
                    .choice("Trust project & run")
                    .cancel("Cancel")
                    .ask(window, cx);
                let workspace = self.weak.clone();
                window
                    .spawn(cx, async move |cx| {
                        if answer.await == Some(0) {
                            let _ = cx.update(|window, cx| {
                                crate::pages::flows::project_trust::answer(&root, true, cx);
                                let _ = workspace.update(cx, |workspace, cx| workspace.run_trusted_declarative_task(def, window, cx));
                            });
                        }
                    })
                    .detach();
            }
        }
    }

    /// Execute a declarative task that has already passed trust gating.
    fn run_trusted_declarative_task(&mut self, def: dove_tasks::TaskDefinition, window: &mut Window, cx: &mut Context<Self>) {
        self.last_task = Some(def.label.clone());
        let ctx = crate::task_runner::capture_context(self, cx);
        let resolved = dove_tasks::resolve_task(&def, &ctx);
        let fallback_cwd = if self.blank { std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")) } else { self.root(cx) };
        let (program, args, cwd, env) = crate::task_runner::build_spawn_spec(&resolved, &fallback_cwd);
        let meta = crate::panes::terminal::TaskTerminalMeta {
            label: resolved.label.clone().into(),
            reveal: resolved.reveal,
            hide: resolved.hide,
            program,
            args,
            env,
        };

        // Check whether a terminal tab for this task label is still alive in the dock.
        let existing = self.task_terminals.get(&resolved.label).and_then(WeakEntity::upgrade).filter(|panel| {
            let id = PanelId::from(panel.entity_id());
            self.views.code().dock.read(cx).panel(id).is_some()
        });
        let existing_state = existing.as_ref().map(|panel| {
            if panel.read(cx).is_running(cx) { dove_tasks::ExistingTerminalState::Running } else { dove_tasks::ExistingTerminalState::Idle }
        });

        let spawn_ui = dove_tasks::evaluate_spawn_ui(resolved.reveal);
        match dove_tasks::evaluate_terminal_reuse(resolved.use_new_terminal, resolved.allow_concurrent_runs, existing_state) {
            dove_tasks::ReuseOrNewAction::SkipAlreadyRunning => {
                notify(window, cx, NoticeLevel::Info, format!("Task \"{}\" is already running.", resolved.label));
                if let Some(panel) = existing
                    && (spawn_ui.show_dock || spawn_ui.focus_terminal)
                {
                    self.reveal_task_terminal(PanelId::from(panel.entity_id()), spawn_ui.focus_terminal, window, cx);
                }
            }
            dove_tasks::ReuseOrNewAction::ReuseExisting => {
                let Some(panel) = existing else { return };
                panel.update(cx, |panel, cx| panel.rerun_task(cwd, meta, cx));
                if spawn_ui.show_dock || spawn_ui.focus_terminal {
                    self.reveal_task_terminal(PanelId::from(panel.entity_id()), spawn_ui.focus_terminal, window, cx);
                }
            }
            dove_tasks::ReuseOrNewAction::SpawnNew => {
                let terminal = cx.new(|cx| TerminalPanel::for_task(self.deps(), cwd, meta, cx));
                self.task_terminals.insert(resolved.label.clone(), terminal.downgrade());
                self.active_terminal = Some(terminal.downgrade());
                self.add_task_terminal_to_bottom(panel_handle(terminal), spawn_ui.show_dock, spawn_ui.focus_terminal, window, cx);
            }
        }
    }

    /// Rerun the most recently spawned declarative task (`task::Rerun`).
    pub(crate) fn rerun_last_declarative_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self.last_task.clone() else {
            notify(window, cx, NoticeLevel::Info, "No declarative task has been run yet.");
            return;
        };
        self.spawn_declarative_task(&label, window, cx);
    }

    /// Place a newly spawned task terminal into the Code view's bottom dock,
    /// honouring `show_dock` and `focus_terminal` from `RevealPolicy`.
    fn add_task_terminal_to_bottom(
        &mut self,
        panel: Arc<dyn BasePanelView>,
        show_dock: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev_focus = window.focused(cx);
        let id = panel.panel_id(cx);
        if show_dock {
            self.enter_code(window, cx);
        }
        let dock = self.views.code().dock.clone();
        let was_open = dock.read(cx).is_dock_open(DockPlacement::Bottom);
        let terminal = self.active_terminal.as_ref().and_then(WeakEntity::upgrade).map(|t| PanelId::from(t.entity_id()));
        let target = dock
            .read(cx)
            .layout(DockPlacement::Bottom)
            .and_then(|tree| {
                let anchor = terminal.filter(|t| *t != id && tree.find_panel_node(*t).is_some()).or_else(|| tree.panels().next())?;
                tree.find_panel_node(anchor)
            })
            .map(|node| InsertTarget::Tabs { node, ix: None, activate: show_dock });
        dock.update(cx, |dock, cx| {
            dock.add_panel_view(panel, DockPlacement::Bottom, Some(px(260.)), window, cx);
            if let Some(target) = target {
                dock.move_panel(id, target, window, cx);
            }
            dock.set_dock_collapsible(DockPlacement::Bottom, true, window, cx);
            if show_dock {
                if !dock.is_dock_open(DockPlacement::Bottom) {
                    dock.toggle_dock(DockPlacement::Bottom, window, cx);
                }
                dock.select_panel(id, window, cx);
            } else if !was_open && dock.is_dock_open(DockPlacement::Bottom) {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
        });
        if show_dock {
            self.code_layout.bottom_panel = true;
        }
        self.layout_changed(window, cx);
        if focus {
            self.focus_panel(id, window, cx);
        } else if let Some(prev) = prev_focus {
            prev.focus(window, cx);
        }
    }

    /// Reveal an existing task terminal tab in the bottom dock (e.g. on
    /// `reveal: on_error` failure or reused task), optionally focusing it.
    pub(crate) fn reveal_task_terminal(&mut self, id: PanelId, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let prev_focus = window.focused(cx);
        self.enter_code(window, cx);
        let dock = self.views.code().dock.clone();
        dock.update(cx, |dock, cx| {
            if !dock.is_dock_open(DockPlacement::Bottom) {
                dock.toggle_dock(DockPlacement::Bottom, window, cx);
            }
            dock.select_panel(id, window, cx);
        });
        self.code_layout.bottom_panel = true;
        self.layout_changed(window, cx);
        if focus {
            self.focus_panel(id, window, cx);
        } else if let Some(prev) = prev_focus {
            prev.focus(window, cx);
        }
    }

    /// Split the focused pane: a file opens again beside its group, another
    /// editor tab splits off its group; anything else gets a new terminal
    /// beside it. The side panels (Files, Agents) are never split: from
    /// them a new terminal opens beside the current file's group.
    fn split(&mut self, side: Placement, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self
            .focused_panel(window, cx)
            .map(|panel| panel.panel_id(cx))
            .or_else(|| self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| PanelId::from(file.entity_id())));
        if let Some(anchor) = anchor
            && self.can_split(anchor, cx)
        {
            self.split_tab(anchor, side, window, cx);
            return;
        }
        self.split_beside(anchor, side, window, cx);
    }

    /// Split the block holding `anchor` with a new terminal. Only the
    /// editor area and the bottom panel split: with `anchor` elsewhere (a
    /// side panel) or none, the current file's group does, else the
    /// terminal opens as an editor tab.
    pub(crate) fn split_beside(&mut self, anchor: Option<PanelId>, side: Placement, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| PanelId::from(file.entity_id()));
        let located =
            [anchor, file].into_iter().flatten().filter_map(|panel| self.locate(panel, cx)).find(|(placement, _)| splits_in(*placement));
        let terminal = self.new_terminal_panel(window, cx);
        self.active_terminal = Some(terminal.downgrade());
        match located {
            Some((placement, node)) => self.add_panel(
                panel_handle(terminal),
                placement,
                Some(InsertTarget::Split { node, placement: side, size: None }),
                window,
                cx,
            ),
            None => self.add_panel(panel_handle(terminal), DockPlacement::Center, None, window, cx),
        }
    }

    /// The palette's Toggle explorer: the sidebar, as Ctrl B.
    fn toggle_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sidebar(window, cx);
    }

    /// Ctrl+Shift+G. From a tool view it shows the code view's git block
    /// rather than taking it away.
    fn toggle_git_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from_view = self.enter_code(window, cx);
        if let Some(git) = self.panels_of::<GitPanel>(cx).into_iter().next() {
            if from_view {
                self.focus_panel(PanelId::from(git.entity_id()), window, cx);
                return;
            }
            self.remove_panel(git, window, cx);
        } else {
            let git = cx.new(|cx| GitPanel::new(self.deps(), window, cx));
            self.add_panel(panel_handle(git), DockPlacement::Right, None, window, cx);
        }
    }

    /// Show or hide the left (the sidebar) or right (the agents panel) side
    /// of the Code view.
    fn toggle_side(&mut self, side: DockPlacement, window: &mut Window, cx: &mut Context<Self>) {
        match side {
            DockPlacement::Left => self.toggle_sidebar(window, cx),
            _ => self.toggle_agents_panel(window, cx),
        }
    }

    /// Bring the file before (or after) this one in the history to the front.
    fn go(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let file = if back { self.history.back() } else { self.history.forward() };
        if let Some(path) = file.map(Path::to_path_buf) {
            self.open_file(path, window, cx);
        }
    }

    /// The Flow view (frame 9791): the board, and the card pane beside it.
    fn open_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.is_open(ViewKind::Flow) {
            let gap = tokens(cx).pane_gap;
            let board = cx.new(|cx| FlowPanel::new(self.deps(), FlowState::default(), window, cx));
            let card = cx.new(|cx| FlowCardPanel::new(self.deps(), None, window, cx));
            let primary = PanelId::from(board.entity_id());
            let layout = DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(panel_handle(board), cx), Some(FLOW_BOARD_WIDTH + gap))
                .child(DockLayout::tabs().panel_view(panel_handle(card), cx), Some(FLOW_CARD_WIDTH + gap));
            self.build_view(ViewKind::Flow, layout, primary, None, window, cx);
        }
        self.show_view(ViewKind::Flow, window, cx);
    }

    /// Show the Flow board's selected card in the card pane: the open one,
    /// or (after it was closed) a new one split off to the right of the
    /// board `beside`, in the Flow view.
    pub fn open_flow_card(&mut self, beside: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let width = frame_size(FLOW_CARD_WIDTH, window.viewport_size().width) + tokens(cx).pane_gap;
        self.with_view(ViewKind::Flow, window, cx, |this, window, cx| {
            if !this.panels_of::<FlowCardPanel>(cx).is_empty() {
                return;
            }
            let Some((placement, node)) = this.locate(PanelId::from(beside), cx) else {
                return;
            };
            let card = cx.new(|cx| FlowCardPanel::new(this.deps(), None, window, cx));
            let focus = window.focused(cx);
            let target = InsertTarget::Split { node, placement: Placement::Right, size: Some(width) };
            this.add_panel(panel_handle(card), placement, Some(target), window, cx);
            // The board keeps focus; the card pane only shows.
            if let Some(focus) = focus {
                focus.focus(window, cx);
            }
        });
    }

    /// The Profiler view (frame 12720): the profile across the top, the
    /// top functions and the hot source under it.
    fn open_profiler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panes::profiler::{flame::ProfilePanel, source::HotSourcePanel, top::TopFunctionsPanel};
        if !self.views.is_open(ViewKind::Profiler) {
            let gap = tokens(cx).pane_gap;
            let profile = cx.new(|cx| ProfilePanel::new(self.deps(), window, cx));
            let top = cx.new(|cx| TopFunctionsPanel::new(self.deps(), window, cx));
            let source = cx.new(|cx| HotSourcePanel::new(self.deps(), window, cx));
            let primary = PanelId::from(profile.entity_id());
            let layout = DockLayout::v_split()
                .child(DockLayout::tabs().panel_view(panel_handle(profile), cx), Some(PROFILER_PROFILE_HEIGHT + gap))
                .child(
                    DockLayout::h_split()
                        .child(DockLayout::tabs().panel_view(panel_handle(top), cx), Some(PROFILER_TOP_WIDTH + gap))
                        .child(DockLayout::tabs().panel_view(panel_handle(source), cx), Some(PROFILER_SOURCE_WIDTH + gap)),
                    Some(PROFILER_ROW_HEIGHT + gap),
                );
            self.build_view(ViewKind::Profiler, layout, primary, None, window, cx);
        }
        self.show_view(ViewKind::Profiler, window, cx);
    }

    /// Open `path` and put the cursor on 1-based `line`:`col` (0: unknown).
    pub fn open_file_at(&mut self, path: PathBuf, line: u32, col: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(path.clone(), window, cx);
        if line > 0
            && let Some(file) = self.open_file_panel(&path, cx)
        {
            file.update(cx, |file, cx| file.goto(line, col, window, cx));
        }
    }

    /// Open `path`, select and highlight 1-based inclusive lines
    /// `start_line..=end_line`, and frame that section in the editor viewport.
    pub fn open_file_range(&mut self, path: PathBuf, start_line: u32, end_line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(path.clone(), window, cx);
        if start_line > 0
            && let Some(file) = self.open_file_panel(&path, cx)
        {
            file.update(cx, |file, cx| file.select_lines(start_line, end_line.max(start_line), window, cx));
        }
    }

    /// Build, check or test the project, with the build block in the
    /// bottom dock (added the first time, keeping focus where it was).
    fn run_job(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        build::start(job, self.root(cx), cx);
        self.show_build_block(window, cx);
    }

    /// The build block in the bottom dock: its dock brought back when
    /// closed, or the block added the first time, keeping focus where it was.
    /// Builds start from a command (Build, Run, Debug): from a tool view,
    /// the code view shows to say so.
    pub(crate) fn show_build_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        match self.panels_of::<BuildPanel>(cx).into_iter().next() {
            Some(panel) => {
                if let Some((placement, _)) = self.locate(PanelId::from(panel.entity_id()), cx)
                    && placement != DockPlacement::Center
                    && !self.dock_area.read(cx).is_dock_open(placement)
                {
                    self.dock_area.update(cx, |dock, cx| dock.toggle_dock(placement, window, cx));
                }
            }
            None => {
                let focused = window.focused(cx);
                let panel = cx.new(|cx| BuildPanel::new(self.deps(), window, cx));
                self.add_panel(panel_handle(panel), DockPlacement::Bottom, None, window, cx);
                if let Some(focused) = focused {
                    focused.focus(window, cx);
                }
            }
        }
    }

    /// The first pane of type `T` brought to the front of its group (its
    /// dock reopened when closed), or the one `make` builds added at
    /// `placement` the first time; focus stays where it was. The debugger
    /// shows its panes this way, in the code view.
    pub(crate) fn show_pane<T: gpui_kit::component::dock::Panel>(
        &mut self,
        placement: DockPlacement,
        make: impl FnOnce(PaneDeps, &mut Window, &mut Context<T>) -> T,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<T> {
        self.enter_code(window, cx);
        let focused = window.focused(cx);
        let pane = match self.panels_of::<T>(cx).into_iter().next() {
            Some(pane) => {
                let id = PanelId::from(pane.entity_id());
                if let Some((placement, _)) = self.locate(id, cx) {
                    self.dock_area.update(cx, |dock, cx| {
                        if placement != DockPlacement::Center && !dock.is_dock_open(placement) {
                            dock.toggle_dock(placement, window, cx);
                        }
                        dock.select_panel(id, window, cx);
                    });
                }
                pane
            }
            None => {
                let deps = self.deps();
                let pane = cx.new(|cx| make(deps, window, cx));
                self.add_panel(panel_handle(pane.clone()), placement, None, window, cx);
                pane
            }
        };
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
        pane
    }

    /// Like [`Self::show_pane`], but the first time in a split right of the
    /// centre pane `beside` (else in the centre). The disassembly shows its
    /// assembly pane this way.
    pub(crate) fn show_pane_beside<T: gpui_kit::component::dock::Panel>(
        &mut self,
        beside: Option<EntityId>,
        make: impl FnOnce(PaneDeps, &mut Window, &mut Context<T>) -> T,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<T> {
        self.enter_code(window, cx);
        if !self.panels_of::<T>(cx).is_empty() {
            return self.show_pane(DockPlacement::Center, make, window, cx);
        }
        let focused = window.focused(cx);
        let target = beside
            .and_then(|id| self.locate(PanelId::from(id), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Split { node, placement: Placement::Right, size: None });
        let deps = self.deps();
        let pane = cx.new(|cx| make(deps, window, cx));
        self.add_panel(panel_handle(pane.clone()), DockPlacement::Center, target, window, cx);
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
        pane
    }

    /// Show a git change in the Changes pane (the one that is open, or a
    /// new one in the centre) and focus it.
    pub fn open_changes(&mut self, open: OpenChanges, window: &mut Window, cx: &mut Context<Self>) {
        let mut pending = Some(open);
        let pane = self.show_pane(
            DockPlacement::Center,
            |deps, window, cx| ChangesView::git(deps, pending.take().expect("the pane is built once"), window, cx),
            window,
            cx,
        );
        // A pane that was there already shows the new change.
        if let Some(open) = pending {
            pane.update(cx, |pane, cx| pane.open(open, window, cx));
        }
        self.focus_panel(PanelId::from(pane.entity_id()), window, cx);
    }

    /// Focus the Pull requests block, adding it in the centre first.
    fn show_pull_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.show_pane(DockPlacement::Center, PullRequestsPanel::new, window, cx);
        self.focus_panel(PanelId::from(pane.entity_id()), window, cx);
    }

    /// Show pull request `number`: its Conversation in the Changes view;
    /// `review`: in the Changes pane with the Submit review popover up once
    /// it is read.
    pub fn open_pull_request(&mut self, number: u64, review: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !review {
            self.open_pull_conversation(number, true, window, cx);
            return;
        }
        self.open_changes(OpenChanges { source: crate::panes::changes_view::Source::PullRequest { number }, root: None }, window, cx);
        if review && let Some(pane) = self.panels_of::<ChangesView>(cx).into_iter().next() {
            pane.update(cx, |pane, cx| pane.open_pr_submit(window, cx));
        }
    }

    fn open_pull_conversation(&mut self, number: u64, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_page_view(ViewKind::Changes, window, cx);
        if focus {
            self.show_view(ViewKind::Changes, window, cx);
        }
        if let Some(slot) = self.views.get(ViewKind::Changes)
            && let Some(page) =
                panels_in(slot.dock.read(cx)).into_iter().find_map(|pane| pane.view().downcast::<crate::pages::changes::ChangesPage>().ok())
        {
            page.update(cx, |page, cx| page.open_pull(number, cx));
        }
    }

    /// Show the edits `span` of `who`'s change in `session` in the Changes
    /// pane (the one that is open, or a new one in the centre) and focus it:
    /// the change with its review, where comments go to the agent that made
    /// it.
    pub fn open_agent_changes(
        &mut self,
        session: Entity<AgentSession>,
        who: crate::changes::Who,
        span: crate::changes::Span,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Everyone's whole change is "what the session did": its lead's
        // change until there are workers, with the review comments are
        // written in.
        let whole = who == crate::changes::Who::Everyone && span == crate::changes::Span::Session;
        let mut pending = Some((session, who));
        let pane = self.show_pane(
            DockPlacement::Center,
            |deps, window, cx| {
                let (session, who) = pending.take().expect("the pane is built once");
                if whole {
                    ChangesView::session(deps, session, window, cx)
                } else {
                    ChangesView::agent(deps, session, who, span, window, cx)
                }
            },
            window,
            cx,
        );
        // A pane that was there already shows the agent's change.
        if let Some((session, who)) = pending {
            pane.update(
                cx,
                |pane, cx| if whole { pane.show_session(session, window, cx) } else { pane.show_agent(session, who, span, window, cx) },
            );
        }
        self.focus_panel(PanelId::from(pane.entity_id()), window, cx);
    }

    /// Show `set`, a change no git source names (an isolated worker's held
    /// change), in the Changes pane (the one that is open, or a new one in
    /// the centre) and focus it.
    pub fn open_change_set(&mut self, set: Entity<crate::changes::ChangeSet>, window: &mut Window, cx: &mut Context<Self>) {
        let mut pending = Some(set);
        let pane = self.show_pane(
            DockPlacement::Center,
            |deps, window, cx| ChangesView::new(deps, pending.take().expect("the pane is built once"), None, window, cx),
            window,
            cx,
        );
        if let Some(set) = pending {
            pane.update(cx, |pane, cx| pane.show(set, None, window, cx));
        }
        self.focus_panel(PanelId::from(pane.entity_id()), window, cx);
    }

    /// Run (Ctrl+F5): the Run view builds the selected run target in the
    /// selected configuration and runs it, with its output, input and what
    /// it uses.
    fn run_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::pages::run::run_from_anywhere(self, window, cx);
    }

    /// Type `command` into a new terminal tab in its folder, as that
    /// terminal's shell takes it.
    pub(crate) fn type_in_new_terminal(&mut self, command: &RunCommand, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = self.new_terminal_in(command.cwd.clone(), window, cx);
        if let Some(view) = terminal.read(cx).terminal().cloned() {
            let view = view.read(cx);
            view.write(shell_line(&view.shell_name(), command, &command.cwd).into_bytes());
        }
    }

    /// Type `command` into a new terminal tab in `cwd` without running it: a
    /// chat step's Run in terminal. Picks an interactive shell compatible with
    /// the agent's shell when the local default shell is not, and waits until
    /// the shell is ready before pasting so multiline commands stay intact and
    /// unrun.
    pub(crate) fn type_unrun_in_new_terminal(&mut self, cwd: PathBuf, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let shell = (!crate::remote::is_remote(&cwd)).then(crate::panes::terminal::shell_for_agent).flatten();
        let terminal = self.new_terminal_in_with_shell(cwd, shell, window, cx);
        if let Some(view) = terminal.read(cx).terminal().cloned() {
            let command = command.to_owned();
            view.update(cx, |view, cx| view.type_unrun_when_ready(command, cx));
        }
    }

    /// Focus the problems block, adding it on the right first.
    fn show_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        self.show_problems_block(window, cx);
    }

    /// [`Self::show_problems`] in the dock in `dock_area`.
    fn show_problems_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.panels_of::<ProblemsPanel>(cx).into_iter().next() {
            Some(problems) => self.focus_panel(PanelId::from(problems.entity_id()), window, cx),
            None => {
                let problems = cx.new(|cx| ProblemsPanel::new(self.deps(), window, cx));
                self.add_panel(panel_handle(problems), DockPlacement::Right, None, window, cx);
            }
        }
    }

    /// Focus the test explorer, adding it on the left first (keeping focus
    /// where it was when `keep_focus`), in the code view.
    pub(crate) fn show_tests(&mut self, keep_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        match self.panels_of::<TestsPanel>(cx).into_iter().next() {
            Some(tests) if !keep_focus => self.focus_panel(PanelId::from(tests.entity_id()), window, cx),
            Some(_) => {}
            None => {
                let focused = window.focused(cx);
                let tests = cx.new(|cx| TestsPanel::new(self.deps(), window, cx));
                self.add_panel(panel_handle(tests), DockPlacement::Left, None, window, cx);
                if keep_focus && let Some(focused) = focused {
                    focused.focus(window, cx);
                }
            }
        }
    }

    /// Test (Ctrl+Shift+T): run `request` in the test explorer, which shows
    /// the results (added the first time, keeping focus where it was).
    pub(crate) fn run_tests(&mut self, request: TestRequest, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tests(true, window, cx);
        let root = self.root(cx);
        test_panes::store(cx).update(cx, |store, cx| {
            store.ensure_root(&root, cx);
            store.run(request, cx);
        });
    }

    /// Show the test result pane (in the centre, added the first time),
    /// keeping focus where it was.
    pub fn show_test_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_area != self.views.code().dock {
            return self.with_code(window, cx, Self::show_test_detail);
        }
        let focused = window.focused(cx);
        match self.panels_of::<TestDetailPanel>(cx).into_iter().next() {
            Some(detail) => self.focus_panel(PanelId::from(detail.entity_id()), window, cx),
            None => {
                let detail = cx.new(|cx| TestDetailPanel::new(self.deps(), window, cx));
                self.add_to_center(panel_handle(detail), window, cx);
            }
        }
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
    }

    /// Run one test under a debugger in a new terminal tab (or say why it
    /// can't be).
    pub fn debug_test(&mut self, command: Result<dove_tests::Command, String>, window: &mut Window, cx: &mut Context<Self>) {
        let command = match command {
            Ok(command) => command,
            Err(message) => return notify(window, cx, NoticeLevel::Info, message),
        };
        let terminal = self.new_terminal_in(command.cwd.clone(), window, cx);
        let Some(view) = terminal.read(cx).terminal().cloned() else {
            return;
        };
        let view = view.read(cx);
        let shell = view.shell_name();
        let run = RunCommand { program: command.program, args: command.args, cwd: command.cwd.clone() };
        let cwd = view.working_directory().cloned().unwrap_or(command.cwd);
        let mut line = env_prefix(&shell, &command.env);
        line.push_str(&shell_line(&shell, &run, &cwd));
        view.write(line.into_bytes());
    }

    /// A build, check or test ended: when it failed with problems, show the
    /// problems block at the first error, leaving focus where it was (and a
    /// tool view shown). Not when the user closed the block during that
    /// run, or turned this off.
    fn build_finished(&mut self, event: BuildsEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.blank {
            return;
        }
        // Another project's build (crate::projects) isn't this one's to show.
        if !build::run_status(cx).is_some_and(|run| same_path(&run.root, &self.root(cx))) {
            return;
        }
        let BuildsEvent::Finished { run, success, diagnostics } = event;
        if success
            || diagnostics == 0
            || !settings::store::get::<bool>("editor.open_problems_on_failure", None)
            || self.problems_closed_run == Some(run)
        {
            return;
        }
        let focused = window.focused(cx);
        self.with_code(window, cx, |this, window, cx| {
            this.show_problems_block(window, cx);
            if let Some(problems) = this.panels_of::<ProblemsPanel>(cx).into_iter().next() {
                problems.update(cx, |problems, cx| problems.select_first_error(cx));
            }
        });
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
    }

    /// Jump to the problem after (or before) the cursor of the active file.
    fn next_problem(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| {
            let file = file.read(cx);
            (file.path().to_path_buf(), file.cursor(cx))
        });
        let root = self.project.read(cx).root().to_path_buf();
        let target =
            problems::store_for(&root, cx).read(cx).next(from.as_ref().map(|(path, (line, col))| (path.as_path(), *line, *col)), forward);
        if let Some((path, line, col)) = target {
            self.open_file_at(path, line, col, window, cx);
        }
    }

    /// Ctrl+`. From a tool view it shows the code view's terminals rather
    /// than putting them away.
    fn toggle_terminal_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from_view = self.enter_code(window, cx);
        let has_terminals = !self.dock_area.read(cx).is_empty(DockPlacement::Bottom, cx);
        if has_terminals {
            let open = self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom);
            if !(open && from_view) {
                self.toggle_bottom_panel(window, cx);
            }
            if self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom)
                && let Some(terminal) = self.active_terminal.as_ref().and_then(WeakEntity::upgrade)
            {
                terminal.read(cx).focus_handle(cx).focus(window, cx);
            }
        } else {
            self.new_terminal(window, cx);
        }
    }

    fn open_markdown_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let file = self.active_file.as_ref().and_then(WeakEntity::upgrade).filter(|file| file.read(cx).is_markdown());
        match file {
            Some(file) => {
                let id = PanelId::from(file.entity_id());
                self.dock_area.update(cx, |dock, cx| dock.select_panel(id, window, cx));
                file.update(cx, |file, cx| file.show_rendered(window, cx));
            }
            None => notify(window, cx, NoticeLevel::Info, "Open a markdown file to preview it"),
        }
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Open folder".into()) });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            // A new project of the window (crate::projects).
            let _ = cx.update(|window, cx| crate::projects::open_project(path, window, cx));
        })
        .detach();
    }

    /// One-click Zed `keymap.json` import: detects `%APPDATA%\Zed\keymap.json`
    /// (Windows) or `~/.config/zed/keymap.json` (macOS/Linux) when present, or opens
    /// a file picker, then merges converted bindings into `<config>/dove/keymap.jsonc`.
    fn import_zed_keymap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detected = crate::vim::settings::default_zed_keymap_path().filter(|p| p.is_file());
        if let Some(default_path) = detected {
            let prompt = window.prompt(
                PromptLevel::Info,
                "Import Zed keymap",
                Some(&format!("Merge {} into dove's keymap.jsonc? Existing keymap.jsonc is backed up first.", default_path.display())),
                &["Import detected keymap", "Choose another file\u{2026}", "Cancel"],
                cx,
            );
            cx.spawn_in(window, async move |this, cx| match prompt.await {
                Ok(0) => {
                    let _ = cx.update(|window, cx| Self::finish_zed_keymap_import(&default_path, window, cx));
                }
                Ok(1) => {
                    let _ = this.update_in(cx, |this, window, cx| this.pick_and_import_zed_keymap(window, cx));
                }
                _ => {}
            })
            .detach();
            return;
        }
        self.pick_and_import_zed_keymap(window, cx);
    }

    fn pick_and_import_zed_keymap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select Zed keymap.json".into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update(|window, cx| Self::finish_zed_keymap_import(&path, window, cx));
        })
        .detach();
    }

    fn finish_zed_keymap_import(path: &Path, window: &mut Window, cx: &mut App) {
        match crate::vim::settings::import_zed_keymap_from_path(path, cx) {
            Ok(report) if report.imported_bindings + report.imported_unbinds > 0 => {
                let mut msg = format!("Imported {} bindings", report.imported_bindings);
                if report.imported_unbinds > 0 {
                    msg.push_str(&format!(" and {} unbinds", report.imported_unbinds));
                }
                if report.skipped > 0 {
                    msg.push_str(&format!(" ({} unmapped skipped)", report.skipped));
                }
                msg.push_str(" into keymap.jsonc");
                notify(window, cx, NoticeLevel::Success, msg);
            }
            Ok(_) => {
                notify(window, cx, NoticeLevel::Info, format!("No compatible bindings found in {}", path.display()));
            }
            Err(err) => {
                notify(window, cx, NoticeLevel::Error, format!("Could not import Zed keymap: {err:#}"));
            }
        }
    }

    /// Make `root` the workspace folder, with its own saved layout. The
    /// tool views of the old folder close.
    pub fn switch_folder(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        // With no project open, the folder opens as the window's project.
        if self.blank {
            window.defer(cx, move |window, cx| crate::projects::open_project(root, window, cx));
            return;
        }
        let root = dunce_canonical(&root);
        if root == self.root(cx) {
            return;
        }
        self.close_transient(window, cx);
        self.enter_code(window, cx);
        for slot in self.views.close_all() {
            self.discard_view(slot, window, cx);
        }
        self.save_layout_now(cx);
        self.project.update(cx, |project, cx| project.set_root(root.clone(), cx));
        crate::task_runner::watch_project(&root);
        settings::state::update(|stored| stored.last_folder = Some(root));
        self.active_file = None;
        self.history = History::default();
        self.active_terminal = None;
        self.task_terminals.clear();
        self.last_task = None;
        self.focused_block = None;
        self.recent.clear();
        self.last_saved = None;
        self.restore_layout(window, cx);
        cx.notify();
    }

    /// "Theme: …" commits the selected theme into `appearance.theme` so
    /// Settings › Appearance and the Command Palette stay in sync.
    fn select_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        theme::select_theme_by_id(name, cx);
        cx.notify();
    }

    fn commit_staged(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        match self.panels_of::<GitPanel>(cx).into_iter().next() {
            Some(git) => git.update(cx, |git, cx| git.commit(window, cx)),
            None => {
                self.toggle_git_panel(window, cx);
                notify(window, cx, NoticeLevel::Info, "Write a commit message in the git panel");
            }
        }
    }

    /// Restore the real dock and its last focused pane before a pane action.
    fn run_from_dashboard(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        if !crate::projects::dashboard_shown(self.weak.entity_id(), cx) {
            return false;
        }
        crate::projects::with_shown_workspace(window, cx, run);
        true
    }

    fn open_palette(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.run_from_dashboard(window, cx, move |workspace, window, cx| workspace.open_palette(mode, window, cx)) {
            return;
        }
        self.close_transient(window, cx);
        let shell = self
            .active_terminal
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|terminal| terminal.read(cx).shell_name(cx))
            .map(|shell| format!("{shell} in {}", home_relative(&self.root(cx))))
            .unwrap_or_else(|| format!("in {}", home_relative(&self.root(cx))));
        let project = self.project.read(cx);
        let new_files = project
            .git()
            .map(|git| {
                git.files
                    .iter()
                    .filter(|file| {
                        matches!(file.unstaged, Some(dove_git::ChangeKind::Untracked))
                            || matches!(file.staged, Some(dove_git::ChangeKind::Added))
                    })
                    .map(|file| file.path.clone())
                    .collect()
            })
            .unwrap_or_default();
        let context = crate::palette::PaletteContext {
            shell,
            nest: settings::store::get("appearance.panes_overview", None),
            project: !self.blank,
            project_name: project.name(),
            // `@` lists the file that is (or was last) in front.
            symbol_doc: self.active_file().and_then(|file| file.read(cx).language_server()),
            files: project.files().clone(),
            trigrams: project.trigrams(),
            root: project.root().to_path_buf(),
            recent: self.history.recent(3),
            new_files,
            branch: project.git().map(|git| SharedString::from(git.branch.name.clone())),
            active: self.active_file().map(|file| file.read(cx).path().to_path_buf()),
            bookmarks: self.bookmark_palette_items(cx),
        };
        self.palette.update(cx, |palette, cx| palette.open(mode, context, window, cx));
    }

    /// The top bar: the project, the shown view, what waits in the Agents
    /// and Changes views, the branch, and the palette's input while Ctrl K
    /// is open.
    fn top_bar_info(&self, dashboard: bool, cx: &App) -> TopBarInfo {
        let mut info = self.top_bar_base(cx);
        if dashboard {
            info.view = None;
            info.settings_page = false;
            return info;
        }
        // The first launch and the start screen: the views wait for a
        // project, and the chip names the one the first launch picked.
        if let Some(bar) = crate::projects::bar_state(self.weak.entity_id(), cx) {
            info.views_off = bar.views_off;
            info.view = None;
            if let Some(name) = bar.project {
                info.project = Some(crate::projects::chip(name, cx));
            }
        }
        info
    }

    fn top_bar_base(&self, cx: &App) -> TopBarInfo {
        let palette = self.palette.read(cx);
        let input = palette.is_open().then(|| palette.input_element(cx));
        let popups = self.shell_popups.read(cx);
        let (anchors, open) = (popups.anchors(), popups.open_popup());
        if self.blank {
            return TopBarInfo {
                project: None,
                view: None,
                needs_you: 0,
                changes: 0,
                branch: None,
                input,
                field_bounds: self.field_bounds.clone(),
                popups: self.shell_popups.downgrade(),
                anchors,
                open,
                settings_page: self.views.current() == ViewKind::Settings,
                views_off: false,
            };
        }
        let project = self.project.read(cx);
        let name = project.name();
        let letter: SharedString = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into();
        let t = tokens(cx);
        let color = t.avatars[crate::projects::model::hue(&name, t.avatars.len())];
        let view = match self.views.current() {
            ViewKind::Code => Some(ViewTab::Code),
            ViewKind::Agents | ViewKind::Orchestration => Some(ViewTab::Agents),
            ViewKind::Changes => Some(ViewTab::Changes),
            ViewKind::Run => Some(ViewTab::Run),
            ViewKind::Flow | ViewKind::Profiler | ViewKind::Settings => None,
        };
        let needs_you = tasks::counts_of(Some(project.root()), cx).needs;
        let branch = project.git().map(|git| SharedString::from(git.branch.name.clone()));
        TopBarInfo {
            project: Some((name, letter, color)),
            view,
            needs_you,
            changes: crate::pages::changes::tab_count(self.git_changes, project.root(), cx),
            branch,
            input,
            field_bounds: self.field_bounds.clone(),
            popups: self.shell_popups.downgrade(),
            anchors,
            open,
            settings_page: self.views.current() == ViewKind::Settings,
            views_off: false,
        }
    }

    /// The status bar: the branch, problems, agents, and the active file's
    /// caret, indentation, encoding and language.
    fn status_info(&self, cx: &App) -> StatusInfo {
        let mut info = self.status_base(cx);
        // "No project open", or the first launch's clone.
        if let Some(note) = crate::projects::bar_state(self.weak.entity_id(), cx).and_then(|bar| bar.note) {
            let t = tokens(cx);
            info.extras.insert(0, div().text_size(px(11.5)).text_color(t.text_muted).child(note).into_any_element());
        }
        info
    }

    fn status_base(&self, cx: &App) -> StatusInfo {
        let popups = self.shell_popups.read(cx);
        let (anchors, open) = (popups.anchors(), popups.open_popup());
        if self.blank {
            return StatusInfo::empty(self.shell_popups.downgrade(), anchors, open);
        }
        let project = self.project.read(cx);
        let branch = project.git().map(|git| (SharedString::from(git.branch.name.clone()), git.branch.ahead, git.branch.behind));
        let tasks::Counts { working, paused, needs: needs_you } = tasks::counts_of(Some(project.root()), cx);
        // The file's items show in the views with an editor (the Code and
        // Changes views, as the design has it), not over Settings or Flows.
        let editor_shown = matches!(self.views.current(), ViewKind::Code | ViewKind::Changes);
        let file = self.active_file.as_ref().and_then(WeakEntity::upgrade).filter(|_| editor_shown);
        let (cursor, indent, encoding, language) = match file {
            Some(file) => {
                let indent = crate::shell::indent::indent_of(file.read(cx), cx);
                let language = crate::shell::indent::language_of(file.read(cx), cx);
                let file = file.read(cx);
                let (line, column) = file.cursor(cx);
                (
                    Some(SharedString::from(format!("Ln {line}, Col {column}"))),
                    Some(SharedString::from(indent.label())),
                    Some(SharedString::new_static("UTF-8")),
                    Some(SharedString::new_static(language.label)),
                )
            }
            None => (None, None, None, None),
        };
        StatusInfo {
            branch,
            problems: Some(problems::counts_for(project.root(), cx)),
            working,
            paused,
            waiting: tasks::waiting_of(Some(project.root()), cx),
            needs_you,
            needs_elsewhere: tasks::needs_elsewhere(project.root(), cx),
            working_elsewhere: tasks::working_elsewhere(project.root(), cx),
            cursor,
            indent,
            encoding,
            language,
            // The Run view says what the debugger is doing in the caret's place.
            debug: (self.views.current() == ViewKind::Run).then(|| crate::pages::run::debug_status(cx)).flatten(),
            extras: crate::live_share::status_item(cx).into_iter().chain(crate::remote::status_item(project.root(), cx)).collect(),
            popups: self.shell_popups.downgrade(),
            anchors,
            open,
        }
    }

    /// Show the top bar's `tab`, opening its view the first time.
    fn show_tab(&mut self, tab: ViewTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.run_from_dashboard(window, cx, move |workspace, window, cx| workspace.show_tab(tab, window, cx)) {
            return;
        }
        crate::projects::leave_start(self.weak.entity_id(), cx);
        match tab {
            ViewTab::Code => {
                if !self.enter_code(window, cx) {
                    self.refocus(window, cx);
                }
            }
            ViewTab::Agents => {
                crate::pages::flows::entering(self.views.current() == ViewKind::Agents, cx);
                self.open_page_view(ViewKind::Agents, window, cx);
            }
            ViewTab::Changes => self.open_page_view(ViewKind::Changes, window, cx),
            ViewTab::Run => self.open_page_view(ViewKind::Run, window, cx),
        }
    }

    /// Open `kind` (Agents or Run): one page filling the view, built the
    /// first time.
    fn open_page_view(&mut self, kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_page_view(kind, window, cx);
        self.show_view(kind, window, cx);
    }

    fn ensure_page_view(&mut self, kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.is_open(kind) {
            let (page, primary) = match kind {
                ViewKind::Agents => {
                    let page = cx.new(|cx| AgentsPage::new(self.deps(), window, cx));
                    let primary = PanelId::from(page.entity_id());
                    (panel_handle(page), primary)
                }
                ViewKind::Run => {
                    let page = cx.new(|cx| RunPage::new(self.deps(), window, cx));
                    let primary = PanelId::from(page.entity_id());
                    (panel_handle(page), primary)
                }
                ViewKind::Changes => {
                    let page = cx.new(|cx| crate::pages::changes::ChangesPage::new(self.deps(), window, cx));
                    let primary = PanelId::from(page.entity_id());
                    (panel_handle(page), primary)
                }
                ViewKind::Settings => {
                    let page = cx.new(|cx| crate::pages::settings::SettingsView::new(self.deps(), window, cx));
                    let primary = PanelId::from(page.entity_id());
                    (panel_handle(page), primary)
                }
                _ => return,
            };
            let layout = DockLayout::v_split().child(DockLayout::tabs().panel_view(page, cx), None);
            self.build_view(kind, layout, primary, None, window, cx);
        }
    }

    /// Show the Changes view and its page (built the first time).
    pub(crate) fn show_changes_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::pages::changes::ChangesPage>> {
        self.open_page_view(ViewKind::Changes, window, cx);
        self.panels_of::<crate::pages::changes::ChangesPage>(cx).into_iter().next()
    }
}

/// How dove opens a window of `size`, centred: its own title bar (with
/// macOS's window buttons centred in the top strip), opaque.
pub fn window_options(size: Size<Pixels>, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        window_min_size: Some(gpui_kit::size(px(720.), px(480.))),
        app_id: Some("dove".into()),
        window_background: WindowBackgroundAppearance::Opaque,
        titlebar: Some(TitlebarOptions { traffic_light_position: Some(window_chrome::TRAFFIC_LIGHTS), ..TitleBar::title_bar_options() }),
        ..TitleBar::window_options()
    }
}

/// `command` as a line for `shell` (its program name: `pwsh`, `cmd`,
/// `bash`) to run, with the Enter that runs it. A program inside `cwd` is
/// named relative to it (`.\build\debug\kestrel.exe`).
fn shell_line(shell: &str, command: &RunCommand, cwd: &Path) -> String {
    let shell = shell.to_ascii_lowercase();
    let powershell = shell.contains("pwsh") || shell.contains("powershell");
    let cmd = shell == "cmd" || shell.starts_with("cmd.");
    let posix = !powershell && !cmd;
    let program = match command.program.strip_prefix(cwd) {
        Ok(relative) if command.program.is_absolute() => {
            format!(".{}{}", std::path::MAIN_SEPARATOR, relative.to_string_lossy())
        }
        _ => command.program.to_string_lossy().into_owned(),
    };
    // sh and its kin (Git Bash, MSYS) take `/` on Windows too.
    let program = if posix { program.replace('\\', "/") } else { program };
    let quote = |text: &str| -> String {
        let plain =
            !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@%".contains(c) || (c == '\\' && !posix));
        if plain {
            text.to_owned()
        } else if powershell {
            format!("'{}'", text.replace('\'', "''"))
        } else if cmd {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            format!("'{}'", text.replace('\'', r"'\''"))
        }
    };
    // PowerShell runs a quoted path only through `&`.
    let mut line = if powershell { String::from("& ") } else { String::new() };
    line.push_str(&quote(&program));
    for arg in &command.args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line.push('\r');
    line
}

/// What sets `env` for the next command typed into `shell` (`$env:K='v'; `
/// in PowerShell, `set "K=v" && ` in cmd, `K='v' ` in sh), or nothing.
fn env_prefix(shell: &str, env: &[(String, String)]) -> String {
    let shell = shell.to_ascii_lowercase();
    let powershell = shell.contains("pwsh") || shell.contains("powershell");
    let cmd = shell == "cmd" || shell.starts_with("cmd.");
    env.iter()
        .map(|(key, value)| {
            if powershell {
                format!("$env:{key}='{}'; ", value.replace('\'', "''"))
            } else if cmd {
                format!("set \"{key}={value}\" && ")
            } else {
                format!("{key}='{}' ", value.replace('\'', r"'\''"))
            }
        })
        .collect()
}

/// Canonicalize without the `\\?\` prefix Windows adds.
pub fn dunce_canonical(path: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = canonical.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => canonical,
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Flock's `screenshot` tool captures this window for the agents of
        // the project it shows.
        let root = (!self.blank).then(|| self.project.read(cx).root());
        let front = cx.try_global::<crate::panes::PaneDeps>().is_some_and(|deps| deps.workspace.entity_id() == cx.entity_id());
        AgentStore::read_global(cx).capture_target().set_window(window, root, front);
        // The focused block follows focus; check only when focus actually
        // moved.
        let focused = window.focused(cx);
        if focused != self.last_focus {
            self.last_focus = focused;
            self.note_focus(window, cx);
        }
        let t = tokens(cx);
        // A narrow window: the panes that became rails, and what is open
        // over the editor (`crate::narrow`).
        let dashboard = crate::projects::dashboard_shown(self.weak.entity_id(), cx);
        let narrow = if dashboard {
            code_layout::NarrowLayers { left: None, right: None, over: None }
        } else {
            self.fit_width(window, cx);
            self.narrow_layers(window, cx)
        };
        // A view switch cross-fades: the view shown before fades out under
        // the new one fading in (no fade under reduced motion: see
        // `show_view`).
        let fade = self.view_fade.as_ref().and_then(|fade| {
            let progress = fade.started.elapsed().as_secs_f32() / fade.duration.as_secs_f32();
            (progress < 1.).then(|| (ease_out_quint()(progress), fade.from.clone()))
        });
        if fade.is_some() {
            window.request_animation_frame();
        } else {
            self.view_fade = None;
        }
        let view_layer = |dock: Entity<DockArea>, opacity: f32| {
            div()
                .id(ElementId::NamedInteger("dove-view".into(), dock.entity_id().as_u64()))
                .absolute()
                .inset_0()
                .opacity(opacity)
                .child(dock)
        };
        let view_layers = div()
            .relative()
            .size_full()
            .children(fade.as_ref().and_then(|(progress, from)| Some(view_layer(from.clone()?, 1. - progress))))
            .child(view_layer(self.dock_area.clone(), fade.as_ref().map_or(1., |(progress, _)| *progress)));
        // The first launch, or with no project open the start screen
        // (crate::projects), in the views' place; Settings opened from the
        // start screen in its.
        let settings = self.views.current() == ViewKind::Settings;
        let canvas: AnyElement = match crate::projects::canvas(self.weak.entity_id(), settings, cx) {
            Some(canvas) => canvas,
            None => view_layers.into_any_element(),
        };

        let top_bar = self.top_bar_region(TopBar::new(self.top_bar_info(dashboard, cx)), cx);
        let status_bar = self.code_layout.status_bar.then(|| StatusBar::new(self.status_info(cx)));
        // Ctrl K's dropdown hangs centred under the command field.
        let field = self.field_bounds.get();

        div()
            .id("dove-workspace")
            .key_context("DoveWorkspace Workspace")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            // The window's own colour shows between its regions as 1px lines.
            .bg(t.hairline)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            // The designs use the font's own line height (~1.21 for Inter), not GPUI's 1.618.
            .line_height(relative(1.21))
            // Close the What's new dialog before focused panes consume Escape.
            .capture_key_down(|event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape"
                    && !event.keystroke.modifiers.modified()
                    && crate::shell::updates::dialog_open(window, cx)
                {
                    cx.stop_propagation();
                    crate::shell::updates::close_dialog(cx);
                }
            })
            // Bubbles here only when the focused pane had no use for it.
            .on_key_down(cx.listener(Self::escape_view))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                // Hold mode: letting go of Ctrl opens the selected block.
                if !event.modifiers.control
                    && std::mem::take(&mut this.nest_held)
                    && let Some(nest) = this.visible_nest(cx)
                {
                    nest.update(cx, |nest, cx| nest.commit(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| this.open_palette(PaletteMode::All, window, cx)))
            .on_action(cx.listener(|this, _: &CommandList, window, cx| this.open_palette(PaletteMode::Commands, window, cx)))
            .on_action(cx.listener(|this, _: &FileFinder, window, cx| this.open_palette(PaletteMode::Files, window, cx)))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| this.open_palette(PaletteMode::Symbols, window, cx)))
            .on_action(cx.listener(|this, _: &GoToProjectSymbol, window, cx| this.open_palette(PaletteMode::ProjectSymbols, window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::General, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenComponentPreview, window, cx| this.open_component_preview(window, cx)))
            .on_action(cx.listener(|this, _: &crate::actions::OpenKeyboardShortcuts, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::Keys, window, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::actions::ImportZedKeymap, window, cx| this.import_zed_keymap(window, cx)))
            .on_action(cx.listener(|this, _: &OpenMcpSettings, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::Tools, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenGuardsSettings, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::Agents, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenToolchainsSettings, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::Editor, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenProvidersSettings, window, cx| {
                this.open_settings_page(crate::settings::registry::Page::Ai, window, cx)
            }))
            // Settings › Git and GitHub › Sign in: gh's browser sign-in, in
            // a terminal.
            .on_action(cx.listener(|this, _: &crate::actions::SignInToGitHub, window, cx| {
                if let Some((program, args)) = crate::github::login_command() {
                    let cwd = this.root(cx);
                    this.type_in_new_terminal(&dove_build::RunCommand { program, args, cwd }, window, cx);
                }
            }))
            .on_action(|_: &OpenDocs, _, cx| cx.open_url(DOCS_URL))
            .on_action(|_: &CheckForUpdates, window, cx| crate::shell::updates::check_now_interactive(window, cx))
            .on_action(|_: &WhatsNew, window, cx| crate::shell::updates::open_whats_new(window, cx))
            .on_action(|_: &SendFeedback, _, cx| cx.open_url(FEEDBACK_URL))
            .on_action(cx.listener(|this, _: &OpenFolder, window, cx| this.open_folder(window, cx)))
            .on_action(cx.listener(|this, _: &ShowKeys, window, cx| this.show_keys(window, cx)))
            .on_action(cx.listener(|this, _: &NextArea, window, cx| this.move_area(true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousArea, window, cx| this.move_area(false, window, cx)))
            .on_action(cx.listener(|this, action: &SelectTheme, _, cx| this.select_theme(&action.0, cx)))
            .on_action(|_: &ImportTheme, window, cx| theme::prompt_import_theme(window, cx))
            .on_action(cx.listener(|this, action: &crate::actions::Spawn, window, cx| {
                this.spawn_declarative_task(action.0.as_ref(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::actions::Rerun, window, cx| {
                this.rerun_last_declarative_task(window, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::actions::EditTasks, window, cx| {
                let path = crate::task_runner::ensure_user_tasks_file().unwrap_or_else(|err| {
                    let fallback = crate::task_runner::user_tasks_path();
                    log::warn!("could not make {}: {err:#}", fallback.display());
                    fallback
                });
                this.open_file(path, window, cx);
            }))
            .on_action(|action: &crate::actions::DispatchParameterizedCommand, window, cx| {
                let invocation = action.to_invocation();
                if let Err(err) = crate::commands::dispatch_invocation(&invocation, window, cx) {
                    log::debug!("parameterized keymap command `{}` could not run: {err:#}", invocation.id);
                }
            })
            // Everything else works in a project: with none open these
            // aren't handled (the palette lists them disabled).
            .when(!self.blank, |el| {
                el.on_action(cx.listener(|this, _: &NestOverview, window, cx| this.nest_overview(window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock1, window, cx| this.focus_block(0, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock2, window, cx| this.focus_block(1, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock3, window, cx| this.focus_block(2, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock4, window, cx| this.focus_block(3, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock5, window, cx| this.focus_block(4, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock6, window, cx| this.focus_block(5, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock7, window, cx| this.focus_block(6, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock8, window, cx| this.focus_block(7, window, cx)))
                    .on_action(cx.listener(|this, _: &FocusBlock9, window, cx| this.focus_block(8, window, cx)))
                    .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.new_terminal(window, cx)))
                    .on_action(cx.listener(|this, _: &crate::actions::EditProjectTasks, window, cx| {
                        let root = this.root(cx);
                        let path = crate::task_runner::ensure_project_tasks_file(&root).unwrap_or_else(|err| {
                            let fallback = dove_tasks::project_tasks_file(&root);
                            log::warn!("could not make {}: {err:#}", fallback.display());
                            fallback
                        });
                        this.open_file(path, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SplitRight, window, cx| this.split(Placement::Right, window, cx)))
                    .on_action(cx.listener(|this, _: &SplitDown, window, cx| this.split(Placement::Bottom, window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleExplorer, window, cx| this.toggle_explorer(window, cx)))
                    .on_action(cx.listener(|this, _: &FocusExplorer, window, cx| this.focus_explorer(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleOutline, window, cx| this.toggle_outline(window, cx)))
                    .on_action(cx.listener(|this, _: &FocusPaneLeft, window, cx| {
                        this.focus_pane_direction(dove_layout::Direction::Left, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneRight, window, cx| {
                        this.focus_pane_direction(dove_layout::Direction::Right, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneUp, window, cx| {
                        this.focus_pane_direction(dove_layout::Direction::Up, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FocusPaneDown, window, cx| {
                        this.focus_pane_direction(dove_layout::Direction::Down, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(true, window, cx)))
                    .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.cycle_tab(false, window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleBookmark, window, cx| this.toggle_bookmark(window, cx)))
                    .on_action(cx.listener(|this, _: &NextBookmark, window, cx| this.jump_bookmark(true, window, cx)))
                    .on_action(cx.listener(|this, _: &PreviousBookmark, window, cx| this.jump_bookmark(false, window, cx)))
                    .on_action(cx.listener(|this, _: &ListBookmarks, window, cx| this.list_bookmarks(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleGitPanel, window, cx| this.toggle_git_panel(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleLeftDock, window, cx| this.toggle_side(DockPlacement::Left, window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleRightDock, window, cx| this.toggle_side(DockPlacement::Right, window, cx)))
                    .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go(true, window, cx)))
                    .on_action(cx.listener(|this, _: &GoForward, window, cx| this.go(false, window, cx)))
                    .on_action(cx.listener(|this, _: &OpenFlowBoard, window, cx| this.toggle_view(ViewKind::Flow, window, cx)))
                    .on_action(cx.listener(|this, open: &OpenChanges, window, cx| this.open_changes(open.clone(), window, cx)))
                    .on_action(cx.listener(|this, _: &OpenPullRequests, window, cx| this.show_pull_requests(window, cx)))
                    .on_action(cx.listener(|this, open: &crate::github::OpenPullRequest, window, cx| {
                        this.open_pull_request(open.number, open.review, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ShowCodeView, window, cx| this.show_tab(ViewTab::Code, window, cx)))
                    .on_action(cx.listener(|this, _: &ShowAgentsView, window, cx| this.show_tab(ViewTab::Agents, window, cx)))
                    .on_action(cx.listener(|this, _: &ShowChangesView, window, cx| this.show_tab(ViewTab::Changes, window, cx)))
                    .on_action(cx.listener(|this, _: &ShowRunView, window, cx| this.show_tab(ViewTab::Run, window, cx)))
                    .on_action(cx.listener(|this, _: &JumpToNeedsYou, window, cx| this.jump_to_needs_you(window, cx)))
                    .on_action(cx.listener(|this, _: &crate::actions::FindInFiles, window, cx| this.search_files_for("", window, cx)))
                    .on_action(cx.listener(|this, _: &AllowRequest, _, cx| this.answer_request(tasks::Answer::Allow, cx)))
                    .on_action(cx.listener(|this, _: &DenyRequest, _, cx| this.answer_request(tasks::Answer::Deny, cx)))
                    .on_action(cx.listener(|this, _: &AlwaysAllowRequest, window, cx| this.always_allow_request(window, cx)))
                    .on_action(cx.listener(|this, _: &ShowBranches, window, cx| {
                        let popups = this.shell_popups.clone();
                        window.defer(cx, move |window, cx| popups.update(cx, |popups, cx| popups.toggle(Popup::Branches, window, cx)));
                    }))
                    .on_action(cx.listener(|this, _: &NewBranch, window, cx| {
                        let popups = this.shell_popups.clone();
                        window.defer(cx, move |window, cx| popups.update(cx, |popups, cx| popups.new_branch(window, cx)));
                    }))
                    .on_action(|_: &NewTask, window, cx| crate::panes::agents_panel::new_task_with(Vec::new(), window, cx))
                    .on_action(cx.listener(|this, _: &GoToLine, window, cx| {
                        let popups = this.shell_popups.clone();
                        window.defer(cx, move |window, cx| popups.update(cx, |popups, cx| popups.toggle(Popup::GoToLine, window, cx)));
                    }))
                    .on_action(cx.listener(|this, _: &ToggleTerminalDock, window, cx| this.toggle_terminal_dock(window, cx)))
                    .on_action(cx.listener(|this, _: &OpenMarkdownPreview, window, cx| this.open_markdown_preview(window, cx)))
                    .on_action(|_: &crate::remote::SwitchHost, window, cx| crate::remote::toggle_switcher(window, cx))
                    .on_action(cx.listener(|this, _: &crate::browser_live::ShowBrowser, window, cx| {
                        let root = this.root(cx);
                        crate::browser_live::show_all(&root, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &ResetLayout, window, cx| this.reset_view(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleBottomPanel, window, cx| this.toggle_bottom_panel(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleAgentsPanel, window, cx| this.toggle_agents_panel(window, cx)))
                    .on_action(cx.listener(|this, _: &ToggleStatusBar, _, cx| this.toggle_status_bar(cx)))
                    .on_action(cx.listener(|this, _: &BottomPanelBelow, window, cx| this.set_bottom_right(false, window, cx)))
                    .on_action(cx.listener(|this, _: &BottomPanelRight, window, cx| this.set_bottom_right(true, window, cx)))
                    .on_action(
                        cx.listener(|this, _: &AgentsPanelRight, window, cx| this.set_agents_place(DockPlacement::Right, window, cx)),
                    )
                    .on_action(cx.listener(|this, _: &AgentsPanelLeft, window, cx| this.set_agents_place(DockPlacement::Left, window, cx)))
                    .on_action(
                        cx.listener(|this, _: &AgentsPanelInEditor, window, cx| this.set_agents_place(DockPlacement::Center, window, cx)),
                    )
                    .on_action(cx.listener(|this, _: &MaximizeAgentsPanel, window, cx| this.toggle_agents_maximized(window, cx)))
                    .on_action(cx.listener(|this, _: &MaximizeBottomPanel, window, cx| this.toggle_bottom_maximized(window, cx)))
                    .on_action(cx.listener(|this, _: &CommitStaged, window, cx| this.commit_staged(window, cx)))
                    .on_action(cx.listener(|this, _: &NewAgent, window, cx| this.new_agent(window, cx)))
                    .on_action(cx.listener(|this, _: &ShowChatHistory, window, cx| this.show_chat_history(window, cx)))
                    .on_action(cx.listener(|this, _: &ImportSessions, window, cx| {
                        this.open_sessions_dialog(crate::pages::settings::sessions::SessionsTab::Import, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &BackupSessions, window, cx| {
                        this.open_sessions_dialog(crate::pages::settings::sessions::SessionsTab::Backup, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ShowAgents, window, cx| {
                        let popups = this.shell_popups.clone();
                        window.defer(cx, move |window, cx| popups.update(cx, |popups, cx| popups.toggle(Popup::Agents, window, cx)));
                    }))
                    .on_action(cx.listener(|this, _: &OrchestrationView, window, cx| this.toggle_view(ViewKind::Orchestration, window, cx)))
                    .on_action(cx.listener(|this, _: &OpenAgentsManager, window, cx| this.show_agents_manager(window, cx)))
                    .on_action(cx.listener(|this, _: &EditFlockFlow, window, cx| this.edit_flock_flow(window, cx)))
                    .on_action(cx.listener(|this, _: &crate::github::NewPullRequest, window, cx| this.new_pull_request(window, cx)))
                    .on_action(
                        cx.listener(|this, action: &crate::github::AskFlock, window, cx| this.address_review(action.number, window, cx)),
                    )
                    .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
                        // Reached only when no file pane has focus: save the last active one.
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.save(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &SaveAll, window, cx| {
                        let dirty: Vec<Entity<FilePanel>> = panels_in(this.views.code().dock.read(cx))
                            .into_iter()
                            .filter_map(|panel| panel.view().downcast::<FilePanel>().ok())
                            .filter(|file| file.read(cx).is_dirty())
                            .collect();
                        for file in dirty {
                            file.update(cx, |file, cx| file.save(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &RevertFile, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.revert(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ReloadFromDisk, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.reload_from_disk(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &CloseFile, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.close(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ToggleComments, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.toggle_comments(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &StageHunk, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.stage_hunk(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ResetHunk, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.reset_hunk(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &PreviewHunk, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.toggle_preview_hunk(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &CopyFileLocation, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.copy_file_location(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &SelectAll, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.select_all(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &FindInFile, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.open_find_bar(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &AcceptInlineSuggestion, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.accept_inline_suggestion(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &AcceptInlineSuggestionWord, window, cx| {
                        if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                            file.update(cx, |file, cx| file.accept_inline_suggestion_word(window, cx));
                        }
                    }))
                    .on_action(cx.listener(|this, _: &BuildProject, window, cx| this.run_job(Job::Build, window, cx)))
                    .on_action(cx.listener(|this, _: &CheckProject, window, cx| this.run_job(Job::Check, window, cx)))
                    .on_action(cx.listener(|this, _: &TestProject, window, cx| this.run_tests(TestRequest::All, window, cx)))
                    .on_action(cx.listener(|this, _: &RerunFailedTests, window, cx| this.run_tests(TestRequest::Failed, window, cx)))
                    .on_action(cx.listener(|this, _: &ShowTests, window, cx| this.show_tests(false, window, cx)))
                    .on_action(cx.listener(|this, _: &RunProject, window, cx| this.run_project(window, cx)))
                    .on_action(cx.listener(|this, _: &ShowProfiler, window, cx| this.toggle_view(ViewKind::Profiler, window, cx)))
                    .on_action(cx.listener(|this, _: &ShowDisassembly, window, cx| {
                        // Its frames show it in the code layout.
                        this.enter_code(window, cx);
                        match this.active_file() {
                            Some(file) => crate::panes::disasm::show_for_file(&file, window, cx),
                            None => crate::panes::disasm::open_panes(this, None, window, cx),
                        }
                    }))
                    .on_action(cx.listener(|this, _: &ProfileProject, window, cx| {
                        this.open_profiler(window, cx);
                        crate::panes::profiler::profile_run(this.root(cx), cx);
                    }))
                    .on_action(cx.listener(|this, _: &ProfileTests, window, cx| {
                        this.open_profiler(window, cx);
                        // Go profiles a package: the active file's, else the root's.
                        let root = this.root(cx);
                        let dir = this
                            .active_file
                            .as_ref()
                            .and_then(WeakEntity::upgrade)
                            .and_then(|file| file.read(cx).path().parent().map(Path::to_path_buf))
                            .filter(|dir| dir.starts_with(&root))
                            .unwrap_or_else(|| root.clone());
                        crate::panes::profiler::profile_tests(root, dir, cx);
                    }))
                    .on_action(cx.listener(|this, _: &AttachProfiler, window, cx| {
                        this.open_profiler(window, cx);
                        crate::panes::profiler::pick_process(this.root(cx), cx);
                    }))
                    .on_action(cx.listener(|this, _: &OpenProfile, window, cx| {
                        this.open_profiler(window, cx);
                        let picked = cx.prompt_for_paths(PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Open profile".into()),
                        });
                        cx.spawn(async move |_, cx| {
                            if let Ok(Ok(Some(paths))) = picked.await
                                && let Some(path) = paths.into_iter().next()
                            {
                                cx.update(|cx| crate::panes::profiler::open_profile(path, cx));
                            }
                        })
                        .detach();
                    }))
                    .on_action(cx.listener(|_, _: &StopBuild, _, cx| build::stop(cx)))
                    .on_action(cx.listener(|this, _: &ShowProblems, window, cx| this.show_problems(window, cx)))
                    .on_action(cx.listener(|this, _: &NextProblem, window, cx| this.next_problem(true, window, cx)))
                    .on_action(cx.listener(|this, _: &PreviousProblem, window, cx| this.next_problem(false, window, cx)))
            })
            .child(
                v_flex()
                    .size_full()
                    .gap(px(1.))
                    .child(top_bar)
                    .child(
                        div()
                            .flex()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .gap(px(1.))
                            .children(narrow.left)
                            .child(div().flex_1().min_w_0().h_full().child(canvas))
                            .children(narrow.right)
                            .children(narrow.over)
                            .children(self.agents_side_drops(window, cx)),
                    )
                    .children(status_bar),
            )
            // The flow editor: the Agents view's page for one flow, under the sheets.
            .children((!dashboard && self.views.current() == ViewKind::Agents).then(|| self.flow_editor.clone()))
            // Agents' live browsers float over the panes, under the sheets.
            .children(
                (!dashboard)
                    .then(|| {
                        crate::browser_live::overlay(
                            &self.root(cx),
                            crate::shell::top_bar::HEIGHT + px(1.),
                            crate::shell::status_bar::HEIGHT + px(1.),
                            cx,
                        )
                    })
                    .flatten(),
            )
            // A task that needs you, while you are in another view (but not
            // the one the open agents panel shows, with its own Allow).
            .children(
                (!dashboard)
                    .then(|| {
                        let agents_in_sight = self.views.current() == ViewKind::Code && self.agents_panel_in_sight(cx);
                        crate::pages::agents::needs_you_notice(
                            &self.root(cx),
                            self.views.current() != ViewKind::Agents && !(agents_in_sight && crate::panes::agents_panel::lists_tasks(cx)),
                            agents_in_sight
                                .then(|| crate::panes::agents_panel::shown_task(cx))
                                .flatten()
                                .map(|task| task.session.entity_id()),
                            self.agents_right_extent(cx),
                            cx,
                        )
                    })
                    .flatten(),
            )
            // The Projects sheet's scrim.
            .children(crate::projects::overlays(true, window, cx))
            .child(
                div()
                    .absolute()
                    .top(crate::shell::top_bar::HEIGHT - px(4.))
                    .map(|this| match field {
                        Some(field) => this.left(crate::palette::left_in(field.center().x, window.viewport_size().width)),
                        None => this.left_0().right_0().flex().justify_center(),
                    })
                    .child(self.palette.clone()),
            )
            // One-time "Updated" corner banner, below shell popups and hidden while a
            // shell popup or notification banner is open.
            .children(
                self.shell_popups.read(cx).open_popup().is_none().then(|| crate::shell::updates::banner_overlay(window, cx)).flatten(),
            )
            .child(self.shell_popups.clone())
            // A notification while Dove is in front (crate::notify::banner).
            .children(crate::notify::banner::overlay(window, cx))
            // "This task may cost about $2.40" (crate::spending::estimate).
            .children(crate::spending::estimate::overlay(window, cx))
            .children(crate::remote::overlay(cx))
            .children(crate::live_share::overlay(window, cx))
            .children(crate::projects::overlays(false, window, cx))
            .children(self.nest.clone())
            .children(self.agents_manager.clone())
            .children(self.sessions_dialog.clone())
            // F6's ring, Ctrl /, Ctrl Shift N and the read-out.
            .children(self.keyboard_layers(window, cx))
            // The Flows dialogs (Add a flow, Restore, a merge, a shared flow's first run).
            .children(crate::pages::flows::overlay(window, cx))
            // Add a provider and the MCP server dialog, over the window
            // whichever pane or page opened them: drawn here only, so each
            // shows once a frame.
            .children(crate::ai::overlay(window, cx))
            // What's new / Update available modal.
            .children(crate::shell::updates::dialog_overlay(window, cx))
            // The model picker, whichever control opened it.
            .children(crate::ai::picker::overlay(window, cx))
    }
}

#[cfg(automation)]
impl Workspace {
    /// The folder, dock blocks, active file and open overlays, for the
    /// automation harness's `state` (src/automation).
    pub(crate) fn automation_state(&self, cx: &App) -> serde_json::Value {
        let dock = self.dock_area.read(cx);
        let blocks: Vec<_> = self
            .blocks
            .iter()
            .filter_map(|block| {
                let label = summarize(dock.panel(block.active)?, cx).label;
                Some(serde_json::json!({ "label": label.as_ref(), "focused": self.focused_block == Some(block.node) }))
            })
            .collect();
        let default_team = {
            let root = (!self.blank).then(|| self.project.read(cx).root().to_path_buf());
            let (index, own, flows) = crate::pages::flows::default_team::library_snapshot(root.as_deref(), cx);
            let key = root.as_deref().map(dove_flow::store::project_key);
            let effective = index.effective_for(key.as_deref());
            let global = index.effective_default();
            let project_override = key.as_deref().and_then(|k| index.project_override(k));
            serde_json::json!({
                "globalDefault": global.as_str(),
                "projectOverride": project_override.map(|id| id.as_str()),
                "effective": effective.as_str(),
                "effectiveName": crate::pages::flows::default_team::resolve_name(&effective, &own, &flows, root.as_deref()),
                "globalName": crate::pages::flows::default_team::resolve_name(&global, &own, &flows, root.as_deref()),
            })
        };
        serde_json::json!({
            // `null` while no project is open (the empty window).
            "root": (!self.blank).then(|| self.project.read(cx).root()),
            // The shown view ("code", "git", "flow", "profiler",
            // "orchestration") and the tool views open behind it.
            "view": self.views.current().name(),
            "open_views": self.views.iter().map(|(kind, _)| kind.name()).collect::<Vec<_>>(),
            "blocks": blocks,
            "active_file": self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| file.read(cx).path().to_path_buf()),
            "active_file_cursor": self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| {
                let (line, col) = file.read(cx).cursor(cx);
                serde_json::json!({ "line": line, "col": col })
            }),
            "active_file_selection": self
                .active_file
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|file| file.read(cx).selection_ref(cx))
                .and_then(|code| code.lines)
                .map(|(start, end)| serde_json::json!({ "start": start, "end": end })),
            "active_file_visible_lines": self
                .active_file
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|file| file.read(cx).visible_lines(cx))
                .map(|(start, end)| serde_json::json!({ "start": start, "end": end })),
            // The sidebar: its tab, the tree's rows, selection and name
            // field, the search and the outline.
            "sidebar": self.panels_of::<SidebarPanel>(cx).first().map(|sidebar| sidebar.read(cx).automation_state(cx)),
            "overlays": {
                "palette": self.palette.read(cx).is_open(),
                "settings": self.views.current() == ViewKind::Settings,
                "nest": self.visible_nest(cx).is_some(),
                "agents_manager": self.agents_manager_visible(cx),
                "sessions_dialog": self.sessions_dialog.is_some(),
                "flow_editor": self.flow_editor.read(cx).is_visible(),
                "shell_popup": self.shell_popups.read(cx).open_popup().map(|popup| format!("{popup:?}")),
                "whats_new": crate::shell::updates::any_dialog_open(cx),
            },
            "updates": crate::shell::updates::automation_state(cx),
            // The Flock flow editor: its graph, selection, problems, and
            // its ports' window positions (for scripted drags).
            "flowEditor": self.flow_editor.read(cx).automation_state(cx),
            "flowEditorPorts": self.flow_editor.read(cx).port_positions(cx),
            // Current default team for new tasks (global, project override, effective).
            "defaultTeam": default_team,
            // Settings › Agents' guards: the editor and its click targets.
            "guards": crate::ai::embedded::guards_state(cx),
            // The chat's guard chips and pause buttons, by name.
            "guardChips": crate::panes::agent::guard_targets(),
            // The open task chat's scroll position and "Latest" jump button.
            "chat": self.panels_of::<crate::panes::agents_panel::AgentsPanel>(cx).first().and_then(|panel| panel.read(cx).automation_state(cx)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use std::prelude::rust_2024::test;

    fn panel(n: u64) -> PanelId {
        PanelId::from(EntityId::from(n))
    }

    #[test]
    fn a_program_is_typed_as_its_shell_runs_it() {
        let gh = |program: &str| RunCommand { program: program.into(), args: vec!["auth".into(), "login".into()], cwd: "/work/app".into() };
        let line = |shell: &str, program: &str| shell_line(shell, &gh(program), Path::new("/work/app"));
        // `&` is PowerShell's call operator: zsh and bash would start a job with it.
        assert_eq!(line("zsh", "/opt/homebrew/bin/gh"), "/opt/homebrew/bin/gh auth login\r");
        assert_eq!(line("bash", "/Apps/GitHub CLI/gh"), "'/Apps/GitHub CLI/gh' auth login\r");
        assert_eq!(line("pwsh", r"C:\Program Files\GitHub CLI\gh.exe"), "& 'C:\\Program Files\\GitHub CLI\\gh.exe' auth login\r");
        assert_eq!(line("cmd.exe", r"C:\Program Files\GitHub CLI\gh.exe"), "\"C:\\Program Files\\GitHub CLI\\gh.exe\" auth login\r");
    }

    #[test]
    fn a_tab_brought_forward_replaces_the_active_file() {
        // Editor block: main.cpp (1), queue.cpp (2) in front; agent block (3).
        let editor = [panel(1), panel(2)];
        let agent = [panel(3)];
        let blocks = || [(&editor[..], panel(2)), (&agent[..], panel(3))];
        assert_eq!(shown_instead(blocks(), panel(1)), Some(panel(2)), "main.cpp gave way to queue.cpp");
        assert_eq!(shown_instead(blocks(), panel(2)), None, "already in front");
        assert_eq!(shown_instead(blocks(), panel(9)), None, "not in any block");
    }

    #[test]
    fn frame_sizes_shrink_with_a_narrower_window() {
        assert_eq!(frame_size(px(452.), px(1440.)), px(452.));
        assert_eq!(frame_size(px(452.), px(2880.)), px(452.));
        assert_eq!(frame_size(px(340.), px(720.)), px(170.));
    }

    use gpui_kit::component::dock::{BasePanel, Panel, PanelEvent};

    /// A pane that asks before it closes when `asks`.
    struct Pane {
        focus: FocusHandle,
        asks: bool,
    }

    impl EventEmitter<PanelEvent> for Pane {}

    impl Focusable for Pane {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for Pane {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus)
        }
    }

    impl BasePanel for Pane {
        fn panel_name(&self) -> &'static str {
            "dove.test-pane"
        }
    }

    impl Panel for Pane {
        fn confirm_close(&mut self, _: &mut Window, _: &mut Context<Self>) -> bool {
            !self.asks
        }
    }

    fn pane(asks: bool, cx: &mut App) -> (PanelId, Arc<dyn BasePanelView>) {
        let pane = cx.new(|cx| Pane { focus: cx.focus_handle(), asks });
        (PanelId::from(pane.entity_id()), panel_handle(pane))
    }

    /// A window showing a code-view dock area.
    fn dock_window(cx: &mut App) -> WindowHandle<DockArea> {
        cx.open_window(WindowOptions::default(), |window, cx| {
            cx.new(|cx| DockArea::new("dove-test-dock", Some(LAYOUT_VERSION), window, cx))
        })
        .expect("the test platform opens windows")
    }

    fn docks(dock: &DockArea) -> Vec<DockPlacement> {
        [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom]
            .into_iter()
            .filter(|placement| dock.has_dock(*placement))
            .collect()
    }

    /// Debug alone on the right: closing it takes the right dock away too
    /// (it was refused before, as a dock's last pane).
    #[test]
    fn closing_the_last_pane_of_a_side_dock_removes_the_dock() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let (file, file_view) = pane(false, cx);
                    let (debug, debug_view) = pane(false, cx);
                    dock.add_panel_view(file_view, DockPlacement::Center, None, window, cx);
                    dock.add_panel_view(debug_view, DockPlacement::Right, None, window, cx);
                    assert_eq!(docks(dock), [DockPlacement::Right]);

                    remove_from_dock(dock, debug, window, cx);
                    assert!(dock.panel(debug).is_none(), "the pane is gone");
                    assert!(docks(dock).is_empty(), "and its dock with it");
                    assert!(dock.panel(file).is_some(), "the centre keeps its pane");
                })
                .unwrap();
        });
    }

    /// Every pane closes, the centre's last one too, down to an empty
    /// window: nothing is put back (the welcome screen used to be).
    #[test]
    fn closing_every_pane_leaves_an_empty_workspace() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let mut panes = Vec::new();
                    for placement in
                        [DockPlacement::Center, DockPlacement::Center, DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom]
                    {
                        let (id, view) = pane(false, cx);
                        dock.add_panel_view(view, placement, None, window, cx);
                        panes.push(id);
                    }
                    assert_eq!(panels_in(dock).len(), 5);

                    // Side docks first, then the centre down to its last pane.
                    for id in panes.into_iter().rev() {
                        remove_from_dock(dock, id, window, cx);
                    }
                    assert!(panels_in(dock).is_empty(), "no pane was added back");
                    assert!(dock.is_empty(DockPlacement::Center, cx));
                    assert!(docks(dock).is_empty(), "the emptied docks collapsed to nothing");
                })
                .unwrap();
        });
        assert_eq!(views::emptied(ViewKind::Code, 0), Emptied::No, "the code view stays, empty");
    }

    /// A workspace loads settings, agents and (for restored PR panes) runs
    /// `gh`. Keep both the home and the command isolated in a child.
    fn in_scratch_home(test: &str, run: impl FnOnce(&Path)) {
        const CHILD: &str = "DOVE_WORKSPACE_DEMAND_TEST_CHILD";
        if let Some(home) = std::env::var_os(CHILD) {
            run(Path::new(&home));
            return;
        }
        let home = std::env::temp_dir().join(format!("dove-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let gh = home.join("gh");
            std::fs::write(&gh, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(home.join("gh.cmd"), "@exit /b 1\r\n").unwrap();
        let path =
            std::env::join_paths(std::iter::once(home.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())))
                .unwrap();
        // libtest lists module paths without the crate's name.
        let (_, module) = module_path!().split_once("::").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{module}::{test}"), "--nocapture"])
            .env(CHILD, &home)
            .env(dove_home::OVERRIDE, &home)
            .env("DOVE_AUTOMATION", "1")
            .env("GH_CONFIG_DIR", &home)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .env("PATH", path)
            .output()
            .unwrap();
        std::fs::remove_dir_all(&home).unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn mixed_code_layout_round_trips_without_building_disposable_panes() {
        use gpui_kit::component::dock::{DockState, PanelInfo, PanelState, register_panel};

        in_scratch_home("mixed_code_layout_round_trips_without_building_disposable_panes", |home| {
            let tabs = |active_index, children| PanelState { panel_name: "TabPanel".into(), children, info: PanelInfo::tabs(active_index) };
            let stack =
                |axis, sizes, children| PanelState { panel_name: "StackPanel".into(), children, info: PanelInfo::stack(sizes, axis) };
            let leaf = PanelState::new;
            let worktree = home.join("task-worktree");
            std::fs::create_dir(&worktree).unwrap();
            let changes = crate::panes::panel_state("dove.changes", &serde_json::json!({"compare": "staged", "root": &worktree}));
            let working_tree = crate::panes::panel_state("dove.changes", &serde_json::json!({"compare": "working_tree", "root": null}));
            let agents = crate::panes::panel_state(
                "dove.agents-panel",
                &serde_json::json!({"tasks": ["chat-a"], "shown": "chat-a", "chats": {"chat-a": {"folder": worktree}}}),
            );
            let unknown = crate::panes::panel_state(
                "dove.orchestration.extension",
                &serde_json::json!({"opaque": [true, null, {"rev": 7}], "text": "unchanged"}),
            );
            let left = |p| Some(DockState::new(p, DockPlacement::Left, px(287.), false));
            let bottom = |p| Some(DockState::new(p, DockPlacement::Bottom, px(242.), true));
            let state = DockAreaState {
                version: Some(LAYOUT_VERSION),
                center: stack(
                    Axis::Horizontal,
                    vec![px(370.), px(290.), px(420.)],
                    vec![
                        // The dock applies this index after flattening old nested tab groups.
                        tabs(3, vec![tabs(0, vec![leaf("dove.flow"), leaf("dove.git"), unknown.clone()]), leaf("dove.pull_requests")]),
                        tabs(0, vec![leaf("dove.profile"), leaf("dove.profile.top"), leaf("dove.profile.source")]),
                        stack(
                            Axis::Vertical,
                            vec![px(210.), px(180.), px(310.)],
                            vec![
                                tabs(1, vec![changes.clone(), leaf("dove.orchestration.flow"), unknown.clone()]),
                                tabs(0, vec![leaf("dove.orchestration.lead"), leaf("dove.orchestration.workers")]),
                                tabs(0, vec![leaf("dove.changes")]), // was a session comparison with no saved payload
                            ],
                        ),
                    ],
                ),
                left_dock: left(tabs(1, vec![agents.clone(), leaf("dove.orchestration.needs")])),
                bottom_dock: bottom(tabs(1, vec![leaf("dove.flow.card"), unknown.clone()])),
                right_dock: Some(DockState::new(tabs(0, vec![]), DockPlacement::Right, px(333.), true)),
            };
            let expected = DockAreaState {
                version: Some(LAYOUT_VERSION),
                center: stack(
                    Axis::Horizontal,
                    vec![px(370.), px(420.)],
                    vec![
                        tabs(2, vec![leaf("dove.git"), unknown.clone(), leaf("dove.pull_requests")]),
                        stack(
                            Axis::Vertical,
                            vec![px(210.), px(310.)],
                            vec![tabs(1, vec![changes, unknown.clone()]), tabs(0, vec![working_tree])],
                        ),
                    ],
                ),
                left_dock: left(tabs(0, vec![agents])),
                bottom_dock: bottom(tabs(0, vec![unknown])),
                right_dock: None,
            };
            let dragged = HashMap::from([(DockPlacement::Left, 0.18), (DockPlacement::Bottom, 0.31)]);
            let cx = gpui_test::TestAppContext::single();
            let mut json = serde_json::to_string(&LayoutFile {
                state: &state,
                dragged: &dragged,
                hidden_widths: Default::default(),
                agents_maximized: false,
            })
            .unwrap();
            cx.update(|cx| {
                gpui_kit::init(cx);
                theme::init(theme::ThemeKey::dark(), cx);
                crate::agents::tests::install_store(cx);
                crate::panes::register(cx);
                let project = cx.new(Project::none);
                cx.set_global(PaneDeps { project, workspace: WeakEntity::new_invalid() });
                for name in [
                    "dove.flow",
                    "dove.flow.card",
                    "dove.profile",
                    "dove.profile.top",
                    "dove.profile.source",
                    "dove.orchestration.flow",
                    "dove.orchestration.lead",
                    "dove.orchestration.workers",
                    "dove.orchestration.needs",
                ] {
                    register_panel(cx, name, move |_, _, _| panic!("discarded pane {name} reached its registered builder"));
                }
                for _ in 0..2 {
                    dock_window(cx)
                        .update(cx, |dock, window, cx| {
                            assert!(load_layout(dock, &json, window, cx).unwrap().is_some());
                            let panes = panels_in(dock);
                            assert!(panes.iter().any(|p| p.view().downcast::<GitPanel>().is_ok()));
                            assert!(panes.iter().any(|p| p.view().downcast::<PullRequestsPanel>().is_ok()));
                            assert!(panes.iter().any(|p| p.view().downcast::<crate::panes::agents_panel::AgentsPanel>().is_ok()));
                            let state = dock.dump(cx);
                            assert_eq!(state, expected);
                            let dragged = saved_drags(&json).unwrap();
                            json = serde_json::to_string(&LayoutFile {
                                state: &state,
                                dragged: &dragged,
                                hidden_widths: saved_hidden_widths(&json),
                                agents_maximized: saved_maximized(&json),
                            })
                            .unwrap();
                        })
                        .unwrap();
                    assert_eq!(saved_drags(&json).as_ref(), Some(&dragged));
                }
            });
        });
    }

    #[test]
    fn a_layout_with_only_disposable_panes_restores_an_empty_center() {
        use gpui_kit::component::dock::{DockState, PanelInfo, PanelState, register_panel};

        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            register_panel(cx, "dove.orchestration.flow", |_, _, _| panic!("a saved run with no session reached its builder"));
            let pane = PanelState::new("dove.orchestration.flow");
            let state = DockAreaState {
                version: Some(LAYOUT_VERSION),
                center: PanelState { panel_name: "TabPanel".into(), children: vec![pane.clone()], info: PanelInfo::tabs(0) },
                bottom_dock: Some(DockState::new(pane, DockPlacement::Bottom, px(242.), false)),
                ..DockAreaState::default()
            };
            let json = serde_json::to_string(&state).unwrap();
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    assert!(load_layout(dock, &json, window, cx).unwrap().is_some());
                    assert!(dock.is_empty(DockPlacement::Center, cx));
                    assert!(docks(dock).is_empty());
                    assert_eq!(dock.dump(cx).version, Some(LAYOUT_VERSION));
                })
                .unwrap();
        });
    }

    #[test]
    fn retained_overlays_open_on_demand_and_reopen_without_extra_subscriptions() {
        in_scratch_home("retained_overlays_open_on_demand_and_reopen_without_extra_subscriptions", |_| {
            let cx = gpui_test::TestAppContext::single();
            let (a, b) = cx.update(|cx| {
                gpui_kit::init(cx);
                theme::init(theme::ThemeKey::dark(), cx);
                crate::agents::tests::install_store(cx);
                let mut workspace_window =
                    || cx.open_window(WindowOptions::default(), |window, cx| cx.new(|cx| Workspace::blank(window, cx))).unwrap();
                (workspace_window(), workspace_window())
            });
            let (nest, target, events, _subscription) = cx.update(|cx| {
                a.update(cx, |workspace, window, cx| {
                    assert!(!workspace.overlay_open(window, cx));
                    workspace.close_overlays(window, cx);
                    assert!(workspace.nest.is_none() && workspace.agents_manager.is_none());

                    workspace.show_agents_manager(window, cx);
                    let manager = workspace.agents_manager.clone().unwrap();
                    assert!(workspace.agents_manager_visible(cx));
                    assert!(workspace.nest.is_none());
                    let subscribed = workspace._subscriptions.len();
                    workspace.close_overlays(window, cx);
                    assert!(!workspace.agents_manager_visible(cx));
                    workspace.show_agents_manager(window, cx);
                    assert_eq!(workspace.agents_manager.as_ref(), Some(&manager));
                    assert_eq!(workspace._subscriptions.len(), subscribed, "reopening must not subscribe to the manager again");
                    workspace.close_overlays(window, cx);

                    let (_, first) = pane(false, cx);
                    let (target, second) = pane(false, cx);
                    let focus = second.focus_handle(cx);
                    let layout = DockLayout::h_split()
                        .child(DockLayout::tabs().panel_view(first, cx), None)
                        .child(DockLayout::tabs().panel_view(second, cx), None);
                    workspace.dock_area.update(cx, |dock, cx| dock.set_center(layout, window, cx));
                    workspace.rebuild_blocks(cx);
                    workspace.focused_block = None;
                    let nest = workspace.show_nest(window, cx);
                    workspace.close_overlays(window, cx);
                    assert!(workspace.visible_nest(cx).is_none());
                    let subscribed = workspace._subscriptions.len();
                    assert_eq!(workspace.show_nest(window, cx), nest);
                    assert_eq!(workspace._subscriptions.len(), subscribed, "reopening must not subscribe to Nest again");

                    let events = Rc::new(Cell::new(0));
                    let subscription = cx.subscribe(&nest, {
                        let events = events.clone();
                        move |_, _, _: &NestEvent, _| events.set(events.get() + 1)
                    });
                    assert_ne!(nest.read(cx).selected_id().map(PanelId::from), Some(target));
                    (nest, focus, events, subscription)
                })
                .unwrap()
            });
            cx.update(|cx| {
                b.update(cx, |workspace, window, cx| {
                    workspace.close_overlays(window, cx);
                    assert!(!workspace.overlay_open(window, cx));
                    assert!(workspace.nest.is_none() && workspace.agents_manager.is_none());
                    assert_ne!(workspace.show_nest(window, cx), nest);
                })
                .unwrap();
                cx.update_window(a.into(), |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(
                        PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                            modifiers: Modifiers { control: true, ..Modifiers::default() },
                            capslock: Capslock { on: false },
                        }),
                        cx,
                    );
                })
                .unwrap();
                a.update(cx, |workspace, window, cx| {
                    workspace.nest_overview(window, cx);
                    assert!(workspace.nest_held);
                })
                .unwrap();
                cx.update_window(a.into(), |_, window, cx| {
                    window.dispatch_event(
                        PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                            modifiers: Modifiers::default(),
                            capslock: Capslock { on: false },
                        }),
                        cx,
                    );
                })
                .unwrap();
            });
            cx.update(|cx| {
                a.update(cx, |workspace, window, cx| {
                    assert!(!workspace.nest_held);
                    assert!(workspace.visible_nest(cx).is_none());
                    assert_eq!(window.focused(cx), Some(target), "Ctrl release opens the selected block");
                    assert_eq!(events.get(), 1);
                })
                .unwrap();
                b.update(cx, |workspace, _, cx| assert!(workspace.visible_nest(cx).is_some())).unwrap();
            });
        });
    }

    #[test]
    fn opening_orchestration_builds_the_requested_custom_flow_view() {
        use crate::{agents::tests as agents, flow_editor::run_view::FlowRunPanel, panes::orchestration::lead::LeadPanel};
        use dove_agents::{ChosenBy, Event, FlowEvent};

        in_scratch_home("opening_orchestration_builds_the_requested_custom_flow_view", |home| {
            let cx = gpui_test::TestAppContext::single();
            cx.update(|cx| {
                gpui_kit::init(cx);
                theme::init(theme::ThemeKey::dark(), cx);
                let mut session = |id: &str| {
                    let folder = home.join(id);
                    std::fs::create_dir(&folder).unwrap();
                    let session = cx.new(|_| agents::session_in(folder.to_str().unwrap()));
                    let mut flow = dove_flow::default_flow(&[], false);
                    flow.id = FlowId::new(id);
                    agents::feed(
                        &session,
                        vec![Event::Flow(FlowEvent::Loaded {
                            flow: id.into(),
                            name: id.into(),
                            rev: 1,
                            chosen_by: ChosenBy::Project,
                            file: dove_flow::to_json(&flow).into(),
                        })],
                        cx,
                    );
                    session
                };
                let (chosen, other) = (session("chosen"), session("other"));
                agents::install_store_with(vec![other.clone(), chosen.clone()], cx);
                cx.open_window(WindowOptions::default(), |window, cx| cx.new(|cx| Workspace::blank(window, cx)))
                    .unwrap()
                    .update(cx, |workspace, window, cx| {
                        assert!(!workspace.views.is_open(ViewKind::Orchestration));
                        workspace.open_orchestration(chosen.clone(), window, cx);
                        assert_eq!(workspace.views.current(), ViewKind::Orchestration);
                        let run = workspace.panels_of::<FlowRunPanel>(cx).pop().expect("the custom run pane is present");
                        let lead = workspace.panels_of::<LeadPanel>(cx).pop().unwrap();
                        assert_eq!(lead.read(cx).session(cx), Some(&chosen));

                        workspace.open_orchestration(chosen, window, cx);
                        assert_eq!(workspace.panels_of::<FlowRunPanel>(cx), std::slice::from_ref(&run));
                        workspace.open_orchestration(other.clone(), window, cx);
                        assert_ne!(workspace.panels_of::<FlowRunPanel>(cx), [run]);
                        assert_eq!(workspace.panels_of::<LeadPanel>(cx)[0].read(cx).session(cx), Some(&other));
                    })
                    .unwrap();
            });
        });
    }

    /// An empty layout saved is an empty layout restored: loading it
    /// replaces whatever was there and adds nothing.
    #[test]
    fn a_saved_empty_layout_restores_empty() {
        let cx = gpui_test::TestAppContext::single();
        let json = cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let (id, view) = pane(false, cx);
                    dock.add_panel_view(view, DockPlacement::Center, None, window, cx);
                    remove_from_dock(dock, id, window, cx);
                    serde_json::to_string(&dock.dump(cx)).expect("a layout serializes")
                })
                .unwrap()
        });
        cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let (_, view) = pane(false, cx);
                    dock.add_panel_view(view, DockPlacement::Center, None, window, cx);
                    let (_, view) = pane(false, cx);
                    dock.add_panel_view(view, DockPlacement::Bottom, None, window, cx);

                    let state = load_layout(dock, &json, window, cx).expect("the dock loads it");
                    assert!(state.is_some(), "this build's version");
                    assert!(panels_in(dock).is_empty(), "nothing in it, nothing added");
                    assert!(dock.is_empty(DockPlacement::Center, cx));
                    assert!(docks(dock).is_empty());
                    assert!(!remove_empty_docks(dock, window, cx), "no empty dock to take away");
                })
                .unwrap();
        });
    }

    /// A pane's own step before closing (unsaved changes, a running turn)
    /// is asked first; the rest close at once.
    #[test]
    fn a_pane_may_ask_before_it_closes() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            dock_window(cx)
                .update(cx, |_, window, cx| {
                    let (_, quiet) = pane(false, cx);
                    let (_, asking) = pane(true, cx);
                    assert!(may_close(&quiet, window, cx));
                    assert!(!may_close(&asking, window, cx));
                })
                .unwrap();
        });
    }

    /// Every pane type closes through the one path: none refuses with
    /// `closable` (which hides its ✕ and Close), so each closes by id
    /// through [`Workspace::close_panel`], whatever its kind.
    #[test]
    fn every_pane_type_is_closable() {
        fn walk(dir: &Path, files: &mut Vec<(PathBuf, String)>) {
            for entry in std::fs::read_dir(dir).expect("the source folder").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, files);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let text = std::fs::read_to_string(&path).expect("a source file");
                    files.push((path, text));
                }
            }
        }
        let mut files = Vec::new();
        walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
        let pane_impl = concat!("impl ", "BasePanel for ");
        let mut panes = Vec::new();
        for (path, text) in &files {
            let here: Vec<&str> =
                text.lines().filter_map(|line| line.trim_start().strip_prefix(pane_impl)).map(|rest| rest.trim_end_matches(" {")).collect();
            if here.is_empty() {
                continue;
            }
            assert!(!text.contains(concat!("fn ", "closable(")), "{} overrides `closable`: every pane must close", path.display());
            panes.extend(here);
        }
        // The panes of the code view and of the tool views.
        for name in ["FilePanel", "AgentsPanel", "TerminalPanel", "DebugPanel", "WelcomePanel", "FlowPanel", "LeadPanel"] {
            assert!(panes.contains(&name), "{name} was found: {panes:?}");
        }
        assert!(panes.len() >= 27, "{panes:?}");
    }

    /// A dock dragged narrower than its default (the sidebar from 264 to
    /// 220) is saved as dragged, and the layout still loads.
    #[test]
    fn a_layout_keeps_the_docks_dragged_in_it() {
        let cx = gpui_test::TestAppContext::single();
        let dragged = HashMap::from([(DockPlacement::Left, 220. / 1500.)]);
        let (json, old) = cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let (_, view) = pane(false, cx);
                    dock.add_panel_view(view, DockPlacement::Center, None, window, cx);
                    let (_, view) = pane(false, cx);
                    dock.add_panel_view(view, DockPlacement::Left, Some(px(220.)), window, cx);
                    let state = dock.dump(cx);
                    let file = LayoutFile { state: &state, dragged: &dragged, hidden_widths: Default::default(), agents_maximized: false };
                    let json = serde_json::to_string(&file).expect("a layout serializes");
                    (json, serde_json::to_string(&state).expect("a layout serializes"))
                })
                .unwrap()
        });
        assert_eq!(saved_drags(&json), Some(dragged));
        assert_eq!(saved_drags(&old), None, "a file from before keeps no drags");
        cx.update(|cx| {
            dock_window(cx)
                .update(cx, |dock, window, cx| {
                    let state = load_layout(dock, &json, window, cx).expect("the dock loads it");
                    assert!(state.is_some(), "this build's version");
                    assert_eq!(docks(dock), [DockPlacement::Left]);
                })
                .unwrap();
        });
    }

    #[test]
    fn an_older_doves_layout_gives_back_its_open_files() {
        // A layout as dove 0.1.2 saved it: two files in a split, a terminal.
        let old = r#"{"version": 1,
            "center": {"panel_name": "StackPanel", "info": {"stack": {"sizes": [700.0, 700.0], "axis": 0}}, "children": [
                {"panel_name": "TabPanel", "info": {"tabs": {"active_index": 0}}, "children": [
                    {"panel_name": "dove.file", "children": [], "info": {"panel": {"path": "/code/shop/src/main.rs", "rendered": false}}},
                    {"panel_name": "dove.file", "children": [], "info": {"panel": {"path": "/code/shop/README.md", "rendered": true}}}]},
                {"panel_name": "TabPanel", "info": {"tabs": {"active_index": 0}}, "children": [
                    {"panel_name": "dove.file", "children": [], "info": {"panel": {"path": "/code/shop/src/main.rs"}}}]}]},
            "bottom_dock": {"panel": {"panel_name": "dove.terminal", "children": [], "info": {"panel": {"cwd": "/code/shop"}}},
                "placement": "bottom", "size": 240.0, "open": true}}"#;
        assert_eq!(older_layout(old), Some((1, vec![PathBuf::from("/code/shop/src/main.rs"), PathBuf::from("/code/shop/README.md")])));
        let current = old.replacen("\"version\": 1", &format!("\"version\": {LAYOUT_VERSION}"), 1);
        assert_eq!(older_layout(&current), None, "this version's layout loads as it is");
        assert_eq!(older_layout("{\"version\": 1"), None);
        assert_eq!(older_layout("{\"theme\": \"Dark\"}"), None, "not a layout");
    }

    #[test]
    fn corrupt_dock_shares_are_ignored() {
        let json = r#"{"dragged":{"left":null,"right":1.5,"bottom":0.25},"hidden_widths":{"sidebar":0.0,"agents":null}}"#;
        assert_eq!(saved_drags(json), Some(HashMap::from([(DockPlacement::Bottom, 0.25)])));
        assert_eq!(saved_hidden_widths(json), code_layout::HiddenWidths::default());
    }

    #[test]
    fn the_palettes_theme_is_the_one_settings_shows() {
        assert!(matches!(theme_preference(&theme::ThemeKey::dark()), theme::ThemePreference::Dark));
        assert!(matches!(theme_preference(&theme::ThemeKey::light()), theme::ThemePreference::Light));
        // The older `theme` key counts only while `appearance.theme` is
        // absent: the palette must write the newer one to win.
        let setting = crate::settings::registry::find("appearance.theme").unwrap();
        let user = serde_json::json!({"appearance.theme": "light", "theme": "Dark"});
        assert_eq!(crate::settings::store::resolve(setting, user.as_object().unwrap(), None), serde_json::json!("light"));
    }
}
