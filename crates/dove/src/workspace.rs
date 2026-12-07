//! The workspace window: the top strip, the dock of panes, the floating
//! flight bar with its agent stack and the overlays above them (flight
//! sheet, dock menu, path popover, agents popover, nest overview, settings
//! sheet, agents manager); the commands that rearrange the dock, layout
//! persistence, and the project's views (crate::views): the code layout
//! and the full-window Git, Flow, Profiler and Orchestration layouts, each
//! a dock area of its own.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_agents::AgentInfo;
use dove_build::{Job, RunCommand};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Placement, TitleBar, WindowExt as _,
    dock::{
        BasePanelView, DockArea, DockAreaState, DockEvent, DockLayout, DockPlacement, DockSkin,
        InsertTarget, NodeId, PaneRef, PanelHandle, PanelId, panel_handle,
    },
    notification::{Notification, NotificationType},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use dove_flow::{model::FlowId, store::FlowStore};
use crate::{
    actions::*,
    agents::{AgentSession, AgentSessionEvent, AgentStore, AgentStoreEvent},
    chrome::{
        agent_stack::{AgentStack, AgentStackEvent, activity_label, is_flock, session_color},
        agents_manager::{AgentsManager, AgentsManagerEvent},
        agents_popover::{AgentsPopover, AgentsPopoverEvent},
        dock_menu::{DockMenu, DockMenuEvent, DockMenuItem},
        flight_bar::{BlockChip, ChipClick, ChipIcon, FlightBar},
        nest::{NestCard, NestEvent, NestKind, NestView},
        path_popover::{PathPopover, PathPopoverEvent},
        top_strip::{self, Crumb, TopStrip, TopStripInfo, crumbs_for},
        workers,
    },
    first_run::{FirstRun, FirstRunEvent},
    history::History,
    motion,
    palette::{Palette, PaletteEvent, PaletteMode},
    panes::{
        PaneDeps,
        agent::{AgentPanel, Reopen},
        build::{self, BuildPanel, BuildsEvent},
        changes_view::{ChangesView, OpenChanges},
        explorer::ExplorerPanel,
        file::FilePanel,
        flow::{FlowCardPanel, FlowPanel, FlowState},
        git::GitPanel,
        git_graph,
        home_relative,
        problems::{self, ProblemsPanel},
        pull_requests::PullRequestsPanel,
        terminal::TerminalPanel,
        tool_output::{self, ToolOutputPanel},
        tests::{self as test_panes, detail::TestDetailPanel, explorer::TestsPanel, store::Request as TestRequest},
        watch::{self, WatchPanel},
        welcome::WelcomePanel,
    },
    project::{NoticeLevel, Project, ProjectEvent},
    settings::{self, Material, NestMode, Settings},
    settings_sheet::{SettingsPage, SettingsSheet, SettingsSheetEvent},
    flow_editor::{FlowEditor, FlowEditorEvent},
    theme::{self, ThemeId, tokens},
    views::{self, Emptied, ViewKind, Views},
    win_icon,
};

/// Bumped when the default layout changes incompatibly; older saved layouts
/// are then replaced by the default.
const LAYOUT_VERSION: usize = 1;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(800);
/// Recently opened files kept for the dock menu.
const MAX_RECENT: usize = 10;
/// The cross-fade between two views.
const VIEW_FADE: Duration = Duration::from_millis(200);
/// The panes of the tool views at their frames' sizes (a 1440 × 900
/// window). Every slot of a split gets its frame size, so the split keeps
/// the frame's proportions in any window (a slot left unsized would start
/// at the dock's minimum).
/// Git graph (frame 12326): History beside the Changes and Stack column.
const GIT_HISTORY_WIDTH: Pixels = px(760.);
const GIT_SIDE_WIDTH: Pixels = px(652.);
const GIT_CHANGES_HEIGHT: Pixels = px(470.);
const GIT_STACK_HEIGHT: Pixels = px(296.);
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
/// The share of the window's width (height, for the bottom dock) a dock
/// takes while the user hasn't dragged it, held between its theme's
/// minimum and design size (see [`DockRule`]).
const LEFT_DOCK_SHARE: f32 = 0.18;
const RIGHT_DOCK_SHARE: f32 = 0.26;
const BOTTOM_DOCK_SHARE: f32 = 0.28;
/// The narrowest the code view's centre gets before a side dock closes to
/// make room ([`fit_sides`]); wider with a watch view in it, whose columns
/// need it.
const CENTRE_FLOOR: Pixels = px(480.);
const WATCH_CENTRE_FLOOR: Pixels = px(640.);
/// The side docks, which close to keep the centre's floor.
const SIDES: [DockPlacement; 2] = [DockPlacement::Left, DockPlacement::Right];
/// The docks sized against the window.
const DOCKS: [DockPlacement; 3] = [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom];
/// A crumb click this soon after its popover closed (the press outside the
/// popover closed it) closes rather than reopens it.
const REOPEN_GUARD: Duration = Duration::from_millis(300);
/// Gap between the flight sheet and the flight bar.
const SHEET_GAP: Pixels = px(8.);
/// The empty window's one line, while no project is open.
const NO_PROJECT: &str = concat!("No project open. Open a folder with + or ", crate::actions::secondary_name!(), "+O.");
/// Where the path popover's card sits relative to the crumb pill: 14px further
/// left (so the rows line up with the pill text) and 8px below, as in the design.
const POPOVER_INSET: Pixels = px(14.);
const POPOVER_GAP: Pixels = px(8.);
/// Regions in the order their blocks appear in the flight bar.
const BAR_ORDER: [DockPlacement; 4] = [
    DockPlacement::Left,
    DockPlacement::Center,
    DockPlacement::Right,
    DockPlacement::Bottom,
];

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

/// One tab group of the dock: a chip in the flight bar and a card in the nest.
struct Block {
    node: NodeId,
    /// Its tabs, in order.
    panels: Vec<PanelId>,
    /// The displayed tab.
    active: PanelId,
}

/// The id a block's chip carries. Tab groups are identified by their layout
/// node, which survives every edit, so the chip keeps its identity (and the
/// bar its slide animation) when tabs move or switch.
fn chip_id(node: NodeId) -> EntityId {
    EntityId::from(node.as_u64())
}

/// A design frame's `size` in a window `width` across: scaled down with a
/// window narrower than the frame. A split whose every slot has its frame
/// size rescales by itself; a slot beside one left to flex needs this.
fn frame_size(size: Pixels, width: Pixels) -> Pixels {
    size * (width / FRAME_WIDTH).min(1.)
}

/// How a dock is sized against the window while the user hasn't dragged
/// it: `share` of the window's width (height, for the bottom dock), held
/// between `min` and `max` (the design frame's size).
#[derive(Clone, Copy, Debug, PartialEq)]
struct DockRule {
    min: Pixels,
    share: f32,
    max: Pixels,
}

impl DockRule {
    fn of(placement: DockPlacement, t: &theme::Tokens) -> Option<Self> {
        let (min, share, max) = match placement {
            DockPlacement::Left => (t.left_dock_min_width, LEFT_DOCK_SHARE, t.left_dock_width),
            DockPlacement::Right => (t.right_dock_min_width, RIGHT_DOCK_SHARE, t.right_dock_width),
            DockPlacement::Bottom => (t.bottom_dock_min_height, BOTTOM_DOCK_SHARE, t.bottom_dock_height),
            DockPlacement::Center => return None,
        };
        Some(Self { min, share, max })
    }

    /// The dock's size in a window `extent` along its axis: the share the
    /// user `dragged` it to, or the rule's.
    fn size(self, extent: Pixels, dragged: Option<f32>) -> Pixels {
        match dragged {
            Some(share) => extent * share,
            None => (extent * self.share).max(self.min).min(self.max),
        }
    }

    /// Whether the rule could have given `size`. A restored dock at such a
    /// size follows the window; one outside the range was dragged there.
    fn fits(self, size: Pixels) -> bool {
        size >= self.min - px(0.5) && size <= self.max + px(0.5)
    }
}

/// The window's extent along a dock's axis: its height for the bottom dock,
/// its width for the others.
fn extent(placement: DockPlacement, window: Size<Pixels>) -> Pixels {
    match placement {
        DockPlacement::Bottom => window.height,
        _ => window.width,
    }
}

/// A side dock as [`fit_sides`] weighs it.
#[derive(Clone, Copy, Debug)]
struct SideDock {
    placement: DockPlacement,
    size: Pixels,
    open: bool,
    /// Closed by [`fit_sides`] rather than by the user: it comes back when
    /// there is room.
    collapsed: bool,
    /// When it was last used, as a count: higher is later.
    used: u64,
}

/// The side docks to close (`false`) or reopen (`true`) so the centre keeps
/// at least `floor` of `width`, the dock area's width. The dock used least
/// recently closes first (the right, the wider, when neither was used), and
/// the next only when that is not enough; a dock that still fits once the
/// other closed stays open. The one used most recently comes back first,
/// once the centre keeps its floor with it. A dock the user closed stays
/// closed.
fn fit_sides(width: Pixels, floor: Pixels, sides: &[SideDock]) -> Vec<(DockPlacement, bool)> {
    let mut centre = sides
        .iter()
        .filter(|side| side.open)
        .fold(width, |centre, side| centre - side.size);
    let mut by_use: Vec<&SideDock> = sides.iter().collect();
    by_use.sort_by_key(|side| (side.used, side.placement == DockPlacement::Left));
    let mut changes = Vec::new();
    if centre < floor {
        let mut closing = Vec::new();
        for side in by_use.into_iter().filter(|side| side.open) {
            if centre >= floor {
                break;
            }
            centre += side.size;
            closing.push(side);
        }
        // Closing the second may have been enough on its own.
        let mut kept = Vec::new();
        for side in closing.iter().rev() {
            if centre - side.size >= floor {
                centre -= side.size;
                kept.push(side.placement);
            }
        }
        changes.extend(
            closing
                .into_iter()
                .filter(|side| !kept.contains(&side.placement))
                .map(|side| (side.placement, false)),
        );
    } else {
        for side in by_use.into_iter().rev().filter(|side| !side.open && side.collapsed) {
            if centre - side.size >= floor {
                centre -= side.size;
                changes.push((side.placement, true));
            }
        }
    }
    changes
}

/// The narrowest `dock`'s centre should get: [`WATCH_CENTRE_FLOOR`] with a
/// watch view in it.
fn centre_floor(dock: &DockArea) -> Pixels {
    let watching = dock.layout(DockPlacement::Center).is_some_and(|tree| {
        tree.panels().any(|id| {
            dock.panel(id)
                .is_some_and(|panel| panel.view().entity_type() == std::any::TypeId::of::<WatchPanel>())
        })
    });
    if watching { WATCH_CENTRE_FLOOR } else { CENTRE_FLOOR }
}

/// How the code view's docks follow the window (see
/// [`Workspace::fit_docks`]).
#[derive(Default)]
struct DockFit {
    /// The window size the docks were last fitted to; none before the
    /// first fit.
    window: Option<Size<Pixels>>,
    /// The share of the window the user dragged a dock to, kept as the
    /// window changes; the other docks follow their [`DockRule`].
    dragged: HashMap<DockPlacement, f32>,
    /// The size each dock was last given: one found at another was dragged.
    applied: HashMap<DockPlacement, Pixels>,
    /// Side docks closed to keep the centre's floor, which reopen when the
    /// window has room again.
    collapsed: Vec<DockPlacement>,
    /// When each side dock was last used (focused or opened).
    used: HashMap<DockPlacement, u64>,
    clock: u64,
    /// The side docks open at the last look.
    open: Vec<DockPlacement>,
    /// The centre's floor at the last fit.
    floor: Pixels,
}

impl DockFit {
    fn touch(&mut self, placement: DockPlacement) {
        self.clock += 1;
        self.used.insert(placement, self.clock);
    }
}

/// The tab a block shows in place of `panel`: the displayed tab of the
/// block (given as its tabs and displayed tab) that holds `panel`, when
/// that is another one.
fn shown_instead<'a>(blocks: impl IntoIterator<Item = (&'a [PanelId], PanelId)>, panel: PanelId) -> Option<PanelId> {
    blocks
        .into_iter()
        .find(|(panels, _)| panels.contains(&panel))
        .map(|(_, active)| active)
        .filter(|active| *active != panel)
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

/// Load the saved code layout `json` into `dock` exactly as it was saved:
/// an empty layout stays empty, nothing is put in it. `None` for a layout
/// that does not parse or is of another version.
fn load_layout(
    dock: &mut DockArea,
    json: &str,
    window: &mut Window,
    cx: &mut Context<DockArea>,
) -> anyhow::Result<Option<DockAreaState>> {
    let Some(state) = serde_json::from_str::<DockAreaState>(json)
        .ok()
        .filter(|state| state.version == Some(LAYOUT_VERSION))
    else {
        return Ok(None);
    };
    dock.load(state.clone(), window, cx)?;
    Ok(Some(state))
}

/// What a pane shows, for chips, the dock menu and nest cards.
struct PanelSummary {
    kind: NestKind,
    icon: ChipIcon,
    label: SharedString,
    path: Option<PathBuf>,
    dirty: bool,
    /// An agent block's running workers: the chip's dots (see
    /// [`BlockChip::workers`]).
    workers: Vec<bool>,
    /// What the chip's tooltip names: an agent block's agent and title.
    tooltip: Option<SharedString>,
}

fn summarize(panel: &Arc<dyn BasePanelView>, cx: &App) -> PanelSummary {
    let view = panel.view();
    let simple = |kind: NestKind, icon: IconName, label: &'static str| PanelSummary {
        kind,
        icon: ChipIcon::Lucide(icon),
        label: SharedString::new_static(label),
        path: None,
        dirty: false,
        workers: Vec::new(),
        tooltip: None,
    };
    if let Ok(file) = view.clone().downcast::<FilePanel>() {
        let file = file.read(cx);
        let path = file.path().to_path_buf();
        let label = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        let kind = if file.is_markdown() {
            NestKind::Markdown(path.clone())
        } else {
            NestKind::File(path.clone())
        };
        return PanelSummary {
            kind,
            icon: ChipIcon::File(path.clone()),
            label,
            path: Some(path),
            dirty: file.is_dirty(),
            workers: Vec::new(),
            tooltip: None,
        };
    }
    if let Ok(terminal) = view.clone().downcast::<TerminalPanel>() {
        let label = terminal
            .read(cx)
            .shell_name(cx)
            .unwrap_or_else(|| SharedString::new_static("Terminal"));
        return PanelSummary {
            label,
            ..simple(NestKind::Terminal, IconName::SquareTerminal, "")
        };
    }
    if view.clone().downcast::<GitPanel>().is_ok() {
        return simple(NestKind::Git, IconName::GitBranch, "Git");
    }
    if view.clone().downcast::<git_graph::HistoryPanel>().is_ok() {
        return simple(NestKind::Git, IconName::GitBranch, "Git");
    }
    if let Ok(changes) = view.clone().downcast::<git_graph::ChangesPanel>() {
        return match changes.read(cx).file_path(cx) {
            Some(path) => PanelSummary {
                kind: NestKind::File(path.clone()),
                icon: ChipIcon::File(path.clone()),
                label: path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
                path: Some(path),
                ..simple(NestKind::Welcome, IconName::FileDiff, "")
            },
            None => simple(NestKind::Welcome, IconName::FileDiff, "Changes"),
        };
    }
    if view.clone().downcast::<git_graph::StackPanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::Workflow, "Stack");
    }
    if view.clone().downcast::<ExplorerPanel>().is_ok() {
        return simple(NestKind::Explorer, IconName::FolderTree, "Files");
    }
    if view.clone().downcast::<WelcomePanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::House, "Welcome");
    }
    if view.clone().downcast::<ProblemsPanel>().is_ok() {
        return simple(NestKind::Problems, IconName::CircleAlert, "Problems");
    }
    if view.clone().downcast::<crate::live_share::panel::TeamPanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::Users, "Team");
    }
    if view.clone().downcast::<PullRequestsPanel>().is_ok() {
        return simple(NestKind::Git, IconName::GitPullRequest, "Pull requests");
    }
    if view.clone().downcast::<crate::panes::profiler::flame::ProfilePanel>().is_ok() {
        return simple(NestKind::Build, IconName::Flame, "Profile");
    }
    if view.clone().downcast::<crate::panes::profiler::top::TopFunctionsPanel>().is_ok() {
        return simple(NestKind::Build, IconName::ListChecks, "Top functions");
    }
    if let Ok(source) = view.clone().downcast::<crate::panes::profiler::source::HotSourcePanel>() {
        let label = gpui_kit::component::dock::Panel::tab_name(source.read(cx), cx).unwrap_or_else(|| SharedString::new_static("Source"));
        return PanelSummary {
            label,
            ..simple(NestKind::Build, IconName::FileCode, "")
        };
    }
    // The frame's chips: "asm", and the loop analysis's gauge.
    if view.clone().downcast::<crate::panes::disasm::asm::AsmPanel>().is_ok() {
        return simple(NestKind::Build, IconName::Binary, "asm");
    }
    if view.clone().downcast::<crate::panes::disasm::loops::LoopPanel>().is_ok() {
        return simple(NestKind::Build, IconName::Gauge, "Loop analysis");
    }
    // The debugger's chip says what the program does ("paused", "running").
    if view.clone().downcast::<crate::panes::debug::panel::DebugPanel>().is_ok() {
        let label = crate::panes::debug::activity(cx).unwrap_or_else(|| SharedString::new_static("Debug"));
        return PanelSummary {
            label,
            ..simple(NestKind::Terminal, IconName::Bug, "")
        };
    }
    if view.clone().downcast::<crate::panes::debug::console::ConsolePanel>().is_ok() {
        return simple(NestKind::Terminal, IconName::MessageSquare, "Debug console");
    }
    if view.clone().downcast::<TestsPanel>().is_ok() {
        // The chip counts the tests while they run ("37/142").
        let label = match test_panes::store::read_store(cx).and_then(|store| store.progress()) {
            Some((done, planned)) if planned > 0 => format!("{done}/{planned}").into(),
            _ => SharedString::new_static("Tests"),
        };
        return PanelSummary {
            label,
            ..simple(NestKind::Tests, IconName::FlaskConical, "")
        };
    }
    if view.clone().downcast::<TestDetailPanel>().is_ok() {
        return simple(NestKind::Tests, IconName::FlaskConical, "Test result");
    }
    if view.clone().downcast::<BuildPanel>().is_ok() {
        // The chip counts the steps while a build runs ("142/388").
        let label = match build::progress(cx) {
            Some((done, Some(100))) => format!("{done}%").into(),
            Some((done, Some(total))) => format!("{done}/{total}").into(),
            Some((done, None)) if done > 0 => format!("{done} done").into(),
            _ => SharedString::new_static("Build"),
        };
        return PanelSummary {
            label,
            ..simple(NestKind::Build, IconName::Hammer, "")
        };
    }
    if view.clone().downcast::<ChangesView>().is_ok() {
        return simple(NestKind::Welcome, IconName::GitCompare, "Changes");
    }
    if let Ok(output) = view.clone().downcast::<ToolOutputPanel>() {
        return PanelSummary {
            label: output.read(cx).label(),
            ..simple(NestKind::Terminal, IconName::SquareTerminal, "")
        };
    }
    if let Ok(watch) = view.clone().downcast::<WatchPanel>() {
        let session = watch.read(cx).session().map(|session| session.read(cx));
        let label = session.map_or_else(|| SharedString::new_static("Watching"), |session| session.title());
        return PanelSummary {
            kind: NestKind::Agent,
            icon: session.map_or(ChipIcon::Lucide(IconName::Eye), |session| {
                if is_flock(session.info()) { ChipIcon::Flock } else { ChipIcon::Lucide(IconName::Sparkles) }
            }),
            tooltip: Some(format!("Watching {label}").into()),
            label,
            path: None,
            dirty: false,
            workers: Vec::new(),
        };
    }
    if let Ok(agent) = view.clone().downcast::<AgentPanel>() {
        let agent = agent.read(cx);
        let name = SharedString::new_static(dove_agents::native::NAME);
        let (label, workers) = match agent.session() {
            Some(session) => {
                let session = session.read(cx);
                (session.title(), workers::dots(session.subagents()))
            }
            None => (name.clone(), Vec::new()),
        };
        return PanelSummary {
            kind: NestKind::Agent,
            icon: ChipIcon::Flock,
            tooltip: Some(agent_tooltip(&name, &label)),
            label,
            path: None,
            dirty: false,
            workers,
        };
    }
    // The orchestration view's chips, as frame 16520's flight bar names them.
    if view.clone().downcast::<crate::panes::orchestration::lead::LeadPanel>().is_ok() {
        return PanelSummary { icon: ChipIcon::Flock, ..simple(NestKind::Welcome, IconName::Sparkles, "orchestrator") };
    }
    if view.clone().downcast::<crate::panes::orchestration::workers::WorkersPanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::Workflow, "Workers");
    }
    if view.clone().downcast::<crate::panes::orchestration::needs::NeedsPanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::ListChecks, "Needs you");
    }
    if view.clone().downcast::<crate::flow_editor::run_view::FlowRunPanel>().is_ok() {
        return simple(NestKind::Welcome, IconName::Workflow, "Flock flow");
    }
    if view.clone().downcast::<FlowPanel>().is_ok() {
        return simple(NestKind::Git, IconName::Workflow, "Flow");
    }
    if let Ok(card) = view.clone().downcast::<FlowCardPanel>() {
        let label = card.read(cx).label(cx);
        return PanelSummary {
            label,
            ..simple(NestKind::Git, IconName::SquareKanban, "")
        };
    }
    // A pane from a saved layout this build cannot restore.
    simple(NestKind::Welcome, IconName::File, panel.panel_name(cx))
}

/// An agent chip's tooltip: "Flock", or "Flock · <the session's title>".
fn agent_tooltip(name: &str, title: &str) -> SharedString {
    if title.is_empty() || title == name {
        SharedString::from(name.to_string())
    } else {
        format!("{name} · {title}").into()
    }
}

/// Number the labels and tooltips of agent chips that would read the same
/// ("Flock", "Flock 2"), so no two agent chips are indistinguishable.
fn number_alike(chips: &mut [(bool, SharedString, Option<SharedString>)]) {
    for ix in 0..chips.len() {
        if !chips[ix].0 {
            continue;
        }
        let earlier = chips[..ix]
            .iter()
            .filter(|(agent, label, _)| *agent && label.split(" #").next() == Some(chips[ix].1.as_ref()))
            .count();
        if earlier > 0 {
            let n = earlier + 1;
            let chip = &mut chips[ix];
            chip.1 = format!("{} #{n}", chip.1).into();
            chip.2 = chip.2.as_ref().map(|tooltip| format!("{tooltip} #{n}").into());
        }
    }
}

/// The open path popover and the crumb it belongs to.
struct PopoverOverlay {
    entity: Entity<PathPopover>,
    /// The crumb's folder (drawn selected while the popover is open).
    dir: PathBuf,
    restore_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

/// The open dock menu and the chip it rose from.
struct MenuOverlay {
    entity: Entity<DockMenu>,
    chip: EntityId,
    /// The block's tabs and active tab the menu last showed.
    panels: Vec<PanelId>,
    active: PanelId,
    _subscription: Subscription,
}

/// The open agents popover over the dock's agent stack.
struct AgentsPopoverOverlay {
    entity: Entity<AgentsPopover>,
    _subscription: Subscription,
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
    nest: Entity<NestView>,
    settings_sheet: Entity<SettingsSheet>,
    first_run: Entity<FirstRun>,
    agent_stack: Entity<AgentStack>,
    agents_popover: Option<AgentsPopoverOverlay>,
    agents_manager: Entity<AgentsManager>,
    /// The Flock flow editor, over everything while open.
    flow_editor: Entity<FlowEditor>,
    path_popover: Option<PopoverOverlay>,
    /// The folder whose popover just closed, and when.
    popover_closed: Option<(PathBuf, Instant)>,
    dock_menu: Option<MenuOverlay>,
    settings: Settings,
    /// The dock's tab groups in bar order, rebuilt when the layout changes.
    blocks: Vec<Block>,
    /// The flight bar's chips, rebuilt with the blocks, on focus moving to
    /// another block, and when the git badge changes.
    chips: Rc<[BlockChip]>,
    /// The block that last held focus (kept while an overlay has focus).
    focused_block: Option<NodeId>,
    /// The focus the chips were last checked against.
    last_focus: Option<FocusHandle>,
    git_changes: usize,
    /// The running build's progress, the problem counts and the tests' state
    /// (running, failed, progress, watching) the chips and strip were last
    /// built with.
    chip_signals: (bool, Option<(u32, Option<u32>)>, (usize, usize), test_panes::Signals),
    /// Each agent session, followed for its workers, and the dots its chip
    /// last showed.
    agent_workers: HashMap<EntityId, (Subscription, Vec<bool>)>,
    /// Whether the dock had a problems block at the last layout change.
    problems_present: bool,
    /// The build run during which the user closed the problems block: its
    /// failure doesn't open it again.
    problems_closed_run: Option<u64>,
    /// The top strip's path, rebuilt when the active file or folder changes.
    crumbs: Vec<Crumb>,
    /// Recently opened files, most recent first.
    recent: VecDeque<PathBuf>,
    /// The nest was opened by holding Ctrl: releasing it opens the selection.
    nest_held: bool,
    /// The session whose agent was just clicked where its click opened
    /// something over it (the dock's stack, a popover row, a nest card): a
    /// second click of a double-click opens its watch view.
    watch_armed: Option<WeakEntity<AgentSession>>,
    /// Watch views popped out into windows of their own.
    watch_windows: Vec<(WeakEntity<AgentSession>, AnyWindowHandle, WeakEntity<WatchPanel>)>,
    on_bell: Rc<dyn Fn(&mut App)>,
    on_clear: Rc<dyn Fn(&mut App)>,
    on_crumb: Rc<dyn Fn(usize, Bounds<Pixels>, &mut Window, &mut App)>,
    active_file: Option<WeakEntity<FilePanel>>,
    active_terminal: Option<WeakEntity<TerminalPanel>>,
    /// The terminal Run last ran the target in, used again while open.
    run_terminal: Option<WeakEntity<TerminalPanel>>,
    /// The build Run started, whose success runs the target.
    pending_run: Option<u64>,
    /// The run controls' [`build::run_generation`] the strip last drew.
    run_generation: u64,
    last_saved: Option<DockAreaState>,
    save_task: Option<Task<()>>,
    /// No project open (crate::projects): the window's empty state. No
    /// dock, no layout saved, only what works without a folder.
    blank: bool,
    /// The files that were in front, for Back and Forward.
    history: History,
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
        cx.set_global(PaneDeps {
            project: project.clone(),
            workspace: cx.weak_entity(),
        });

        let code = Self::view_slot(ViewKind::Code, window, cx);
        let dock_area = code.dock.clone();
        let weak = cx.weak_entity();
        let palette = cx.new(|cx| Palette::new(weak.clone(), window, cx));
        let nest = cx.new(NestView::new);
        let settings_chips = binding_chips(&cx.key_bindings().borrow(), &OpenSettings);
        let settings_sheet = cx.new(|cx| {
            let mut sheet = SettingsSheet::new(window, cx);
            sheet.set_shortcut(settings_chips, cx);
            sheet
        });
        let first_run = cx.new(|cx| FirstRun::new(window, cx));
        let agent_stack = cx.new(AgentStack::new);
        let agents_manager = cx.new(AgentsManager::new);
        let flow_editor = cx.new(|cx| FlowEditor::new(window, cx));
        let agent_store = AgentStore::global(cx);
        let builds = build::builds(cx);
        let problem_store = problems::store(cx);
        let test_store = test_panes::store(cx);
        let debug_store = crate::panes::debug::store(cx);
        let service_tabs = crate::tool_watch::service_tabs(cx);

        let subscriptions = vec![
            cx.observe(&project, |_, _, cx| cx.notify()),
            cx.subscribe(&project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::GitChanged => this.git_changed(cx),
                ProjectEvent::RootChanged => {
                    this.refresh_crumbs(cx);
                    // The run pill shows the shown project's targets only.
                    if crate::projects::is_shown(this.weak.entity_id(), cx) {
                        build::load_targets(this.root(cx), cx);
                    }
                }
                ProjectEvent::FilesChanged => {
                    if let Some(popover) = &this.path_popover {
                        let files = this.project.read(cx).files().clone();
                        popover.entity.update(cx, |popover, cx| popover.set_index(files, cx));
                    }
                }
                ProjectEvent::Tick => {}
            }),
            // The bar draws the sheet's input while it is open.
            cx.observe(&palette, |_, _, cx| cx.notify()),
            cx.subscribe(&palette, |_, _, event: &PaletteEvent, cx| match event {
                PaletteEvent::Dismissed => cx.notify(),
            }),
            cx.subscribe_in(&nest, window, |this, nest, event: &NestEvent, window, cx| {
                this.nest_held = false;
                nest.update(cx, |nest, cx| nest.hide(cx));
                if let NestEvent::Open(id) = event {
                    this.focus_panel(PanelId::from(*id), window, cx);
                    let session = this.session_of_panel(PanelId::from(*id), cx);
                    this.arm_watch(session);
                }
            }),
            cx.subscribe_in(
                &settings_sheet,
                window,
                |this, _, event: &SettingsSheetEvent, window, cx| match event {
                    SettingsSheetEvent::Changed => this.settings_changed(window, cx),
                    SettingsSheetEvent::Dismissed => cx.notify(),
                    SettingsSheetEvent::OpenFile(path) => this.open_file(path.clone(), window, cx),
                    SettingsSheetEvent::EditFlow(id) => this.open_flow_editor(id.clone(), true, window, cx),
                },
            ),
            cx.subscribe_in(&first_run, window, |this, _, event: &FirstRunEvent, window, cx| match event {
                FirstRunEvent::Changed => this.settings_changed(window, cx),
                FirstRunEvent::OpenFolder(path) => {
                    // A new project of the window (crate::projects), opened
                    // outside this update: the window's shell updates us.
                    let path = path.clone();
                    window.defer(cx, move |window, cx| crate::projects::open_project(path, window, cx));
                }
                FirstRunEvent::OpenSettings(page) => this.open_settings(*page, window, cx),
                FirstRunEvent::ConnectHost => crate::remote::toggle_switcher(window, cx),
            }),
            cx.subscribe_in(&agent_stack, window, |this, _, event: &AgentStackEvent, window, cx| match event {
                AgentStackEvent::Open { bounds, logo } => {
                    this.open_agents_popover(bounds.center().x, window, cx);
                    let session = logo.and_then(|logo| {
                        AgentStore::read_global(cx)
                            .sessions()
                            .iter()
                            .find(|session| session.entity_id() == logo)
                            .cloned()
                    });
                    this.arm_watch(session);
                }
                AgentStackEvent::Moved(bounds) => {
                    if let Some(popover) = &this.agents_popover {
                        let x = bounds.center().x;
                        popover.entity.update(cx, |popover, cx| popover.set_anchor_x(x, cx));
                    }
                }
            }),
            cx.subscribe_in(
                &agents_manager,
                window,
                |this, _, event: &AgentsManagerEvent, window, cx| match event {
                    AgentsManagerEvent::OpenSession(session) => this.open_session(session.clone(), window, cx),
                    AgentsManagerEvent::WatchSession(session) => this.open_watch(session.clone(), window, cx),
                    AgentsManagerEvent::NewAgent => this.new_agent(window, cx),
                    AgentsManagerEvent::Dismissed => cx.notify(),
                },
            ),
            cx.subscribe_in(&flow_editor, window, |this, _, event: &FlowEditorEvent, window, cx| match event {
                FlowEditorEvent::Closed { back_to_settings } => {
                    if *back_to_settings {
                        this.open_settings(SettingsPage::Models, window, cx);
                    }
                    cx.notify();
                }
                FlowEditorEvent::TestRun { flow, post } => this.test_run_flow(flow.clone(), *post, window, cx),
                FlowEditorEvent::OpenMcpSettings => this.open_settings(SettingsPage::Mcp, window, cx),
            }),
            // Agent chips show the session's title and the agent's name and
            // logo, which arrive with the catalog and the first turns, and
            // dots for its running workers.
            cx.subscribe(&agent_store, |this, _, _: &AgentStoreEvent, cx| {
                this.watch_agent_workers(cx);
                this.rebuild_chips(cx);
                cx.notify();
            }),
            // The build chip shows the build's progress and the problems
            // chip the error count.
            cx.observe(&builds, |this, _, cx| {
                this.refresh_build_chips(cx);
                this.refresh_run_controls(cx);
            }),
            cx.observe(&problem_store, |this, _, cx| this.refresh_build_chips(cx)),
            // The Tests chip shows the run's progress and the failed count.
            cx.observe(&test_store, |this, _, cx| this.refresh_build_chips(cx)),
            cx.subscribe_in(&builds, window, |this, _, event: &BuildsEvent, window, cx| {
                this.build_finished(*event, window, cx)
            }),
            // An agent's service shows in a terminal tab of the folder it runs in.
            cx.subscribe_in(&service_tabs, window, |this, _, event: &crate::tool_watch::ServiceStarted, window, cx| {
                this.open_service(event.0.clone(), window, cx)
            }),
            // The debugger's state shows in Run's place and on its chip.
            cx.subscribe(&debug_store, |this, _, event: &crate::panes::debug::store::DebugEvent, cx| {
                if matches!(event, crate::panes::debug::store::DebugEvent::Activity) {
                    this.rebuild_chips(cx);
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
        ];

        let on_bell: Rc<dyn Fn(&mut App)> = {
            let project = project.clone();
            Rc::new(move |cx| project.update(cx, |project, cx| project.mark_read(cx)))
        };
        let on_clear: Rc<dyn Fn(&mut App)> = {
            let project = project.clone();
            Rc::new(move |cx| project.update(cx, |project, cx| project.clear_notices(cx)))
        };
        let on_crumb: Rc<dyn Fn(usize, Bounds<Pixels>, &mut Window, &mut App)> = {
            let weak = weak.clone();
            Rc::new(move |ix, bounds, window, cx| {
                let _ = weak.update(cx, |this, cx| this.crumb_clicked(ix, bounds, window, cx));
            })
        };

        let mut this = Self {
            focus_handle: cx.focus_handle(),
            weak,
            project,
            dock_area,
            views: Views::new(code),
            view_fade: None,
            palette,
            nest,
            settings_sheet,
            first_run,
            agent_stack,
            agents_popover: None,
            agents_manager,
            flow_editor,
            path_popover: None,
            popover_closed: None,
            dock_menu: None,
            settings: Settings::load(),
            blocks: Vec::new(),
            chips: Rc::from([]),
            focused_block: None,
            last_focus: None,
            git_changes: 0,
            chip_signals: (false, None, (0, 0), test_panes::Signals::default()),
            agent_workers: HashMap::new(),
            problems_present: false,
            problems_closed_run: None,
            crumbs: Vec::new(),
            recent: VecDeque::with_capacity(MAX_RECENT),
            nest_held: false,
            watch_armed: None,
            watch_windows: Vec::new(),
            on_bell,
            on_clear,
            on_crumb,
            active_file: None,
            active_terminal: None,
            run_terminal: None,
            pending_run: None,
            run_generation: 0,
            last_saved: None,
            save_task: None,
            blank,
            history: History::default(),
            dock_fit: DockFit::default(),
            _subscriptions: subscriptions,
        };
        if !blank {
            this.restore_layout(window, cx);
        }
        // The very first launch opens on the welcome (over the shown
        // project, not one restored in the background).
        if !this.settings.first_run_done && !crate::projects::opening_in_background(cx) {
            let focus = this.focus_handle.clone();
            this.first_run.update(cx, |first_run, cx| first_run.show(focus, window, cx));
        }
        this.watch_agent_workers(cx);
        if !blank {
            build::load_targets(this.root(cx), cx);
        }
        this
    }

    fn deps(&self) -> PaneDeps {
        PaneDeps {
            project: self.project.clone(),
            workspace: self.weak.clone(),
        }
    }

    /// The project this workspace shows.
    pub(crate) fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// This project became the one its window shows (crate::projects sets
    /// `PaneDeps` first): catch up on settings, run targets and git that
    /// changed while it was in the background, and take the focus back.
    pub(crate) fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = Settings::load();
        if self.blank {
            self.focus_handle.focus(window, cx);
            cx.notify();
            return;
        }
        build::load_targets(self.root(cx), cx);
        self.git_changed(cx);
        self.refresh_crumbs(cx);
        self.rebuild_chips(cx);
        if self.blocks.is_empty() {
            self.focus_handle.focus(window, cx);
        } else {
            self.refocus(window, cx);
        }
        cx.notify();
    }

    fn root(&self, cx: &App) -> PathBuf {
        self.project.read(cx).root().to_path_buf()
    }

    // Views.

    /// A new view's slot: its dock area, followed for layout changes, whose
    /// panes close through [`Self::close_panel`].
    fn view_slot(kind: ViewKind, window: &mut Window, cx: &mut Context<Self>) -> ViewSlot {
        let workspace = cx.weak_entity();
        let close: crate::panes::skin::CloseHandler = Rc::new(move |panel, window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.close_panel(panel, window, cx));
        });
        let (dock, skin) = crate::panes::skin::dock_area(kind.dock_id(), Some(LAYOUT_VERSION), close, window, cx);
        let subscription = cx.subscribe_in(&dock, window, |this, dock, event: &DockEvent, window, cx| {
            if matches!(event, DockEvent::LayoutChanged) {
                this.dock_changed(dock, window, cx);
            }
        });
        ViewSlot {
            dock,
            focused_block: None,
            session: None,
            _skin: skin,
            _subscription: subscription,
        }
    }

    /// A view's dock changed shape, tabs or active tabs: the chrome follows
    /// the shown one, and the code layout is saved.
    fn dock_changed(&mut self, dock: &Entity<DockArea>, window: &mut Window, cx: &mut Context<Self>) {
        if *dock == self.dock_area {
            self.layout_changed(window, cx);
        }
        if *dock == self.views.code().dock {
            self.code_docks_changed(window, cx);
            self.schedule_save(window, cx);
        }
    }

    // Fitting the docks to the window.

    /// The size a dock of the shown view starts at in this window: the share
    /// the user dragged it to, or its [`DockRule`]'s.
    fn dock_start_size(&self, placement: DockPlacement, window: &Window, cx: &App) -> Option<Pixels> {
        let rule = DockRule::of(placement, &tokens(cx))?;
        let dragged = self.dock_fit.dragged.get(&placement).copied();
        Some(rule.size(extent(placement, window.viewport_size()), dragged))
    }

    /// Take a restored layout's dock sizes as the user's: a size its
    /// [`DockRule`] could have given follows the window from now on, one
    /// outside the rule's range was dragged there and is kept as that share
    /// of this window.
    fn adopt_dock_sizes(&mut self, window: &Window, cx: &App) {
        let t = tokens(cx);
        let viewport = window.viewport_size();
        let dock = self.views.code().dock.read(cx);
        self.dock_fit.dragged.clear();
        self.dock_fit.applied.clear();
        for placement in DOCKS {
            if let (Some(rule), Some(size)) = (DockRule::of(placement, &t), dock.dock_size(placement))
                && !rule.fits(size)
            {
                self.dock_fit.dragged.insert(placement, size / extent(placement, viewport));
            }
        }
    }

    /// Fit the code view's docks to the window: each to its size in it
    /// ([`Self::dock_start_size`], after keeping the share of a dock the
    /// user dragged since the last fit), then close the least recently used
    /// side dock while the centre is under its floor, or reopen one closed
    /// that way once there is room again ([`fit_sides`]). A closed side dock
    /// stays a chip in the flight bar, which opens it.
    fn fit_docks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blank {
            return;
        }
        let viewport = window.viewport_size();
        let gap = tokens(cx).pane_gap;
        let dock = self.views.code().dock.clone();
        // A drag happened in the window of the last fit.
        if let Some(before) = self.dock_fit.window {
            let area = dock.read(cx);
            for placement in DOCKS {
                if let (Some(applied), Some(size)) =
                    (self.dock_fit.applied.get(&placement).copied(), area.dock_size(placement))
                    && (size - applied).abs() > px(0.5)
                {
                    self.dock_fit.dragged.insert(placement, size / extent(placement, before));
                }
            }
        }
        let sizes: Vec<(DockPlacement, Pixels)> = DOCKS
            .into_iter()
            .filter_map(|placement| Some((placement, self.dock_start_size(placement, window, cx)?)))
            .collect();
        let floor = centre_floor(dock.read(cx));
        let fit = &mut self.dock_fit;
        dock.update(cx, |area, cx| {
            for (placement, size) in sizes {
                area.set_dock_size(placement, size, window, cx);
                // gpui-kit holds a dock at its minimum.
                if let Some(size) = area.dock_size(placement) {
                    fit.applied.insert(placement, size);
                }
            }
            // A dock reopened by the user, or gone, is theirs again.
            fit.collapsed
                .retain(|placement| area.has_dock(*placement) && !area.is_dock_open(*placement));
            let sides: Vec<SideDock> = SIDES
                .into_iter()
                .filter(|placement| area.has_dock(*placement) && !area.is_empty(*placement, cx))
                .filter_map(|placement| {
                    Some(SideDock {
                        placement,
                        size: area.dock_size(placement)?,
                        open: area.is_dock_open(placement),
                        collapsed: fit.collapsed.contains(&placement),
                        used: fit.used.get(&placement).copied().unwrap_or(0),
                    })
                })
                .collect();
            // The dock area sits inside half a pane gap on either side.
            for (placement, open) in fit_sides(viewport.width - gap, floor, &sides) {
                area.toggle_dock(placement, window, cx);
                if open {
                    fit.collapsed.retain(|side| *side != placement);
                } else {
                    fit.collapsed.push(placement);
                }
            }
            fit.open = SIDES.into_iter().filter(|placement| area.is_dock_open(*placement)).collect();
        });
        self.dock_fit.window = Some(viewport);
        self.dock_fit.floor = floor;
    }

    /// The code view's layout changed: a side dock that opened counts as
    /// used, and the docks are fitted again when one opened (another may
    /// have to make room) or the centre's floor changed (a watch view came
    /// or went).
    fn code_docks_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Not fitted yet: the layout is still being restored.
        if self.dock_fit.window.is_none() {
            return;
        }
        let area = self.views.code().dock.read(cx);
        let open: Vec<DockPlacement> = SIDES.into_iter().filter(|placement| area.is_dock_open(*placement)).collect();
        let opened: Vec<DockPlacement> = open
            .iter()
            .copied()
            .filter(|placement| !self.dock_fit.open.contains(placement))
            .collect();
        let floor = centre_floor(area);
        self.dock_fit.open = open;
        // A dock made again starts at its own size, not a drag of the last.
        self.dock_fit.applied.retain(|placement, _| area.has_dock(*placement));
        if opened.is_empty() && floor == self.dock_fit.floor {
            return;
        }
        for placement in opened {
            self.dock_fit.touch(placement);
        }
        self.fit_docks(window, cx);
    }

    /// The shown view, for the automation harness's `state`.
    #[cfg(automation)]
    pub(crate) fn view(&self) -> ViewKind {
        self.views.current()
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
        if self.nest.read(cx).is_visible() {
            self.nest_held = false;
            self.nest.update(cx, |nest, cx| nest.hide(cx));
        }
        let shown = self.views.shown();
        let previous = std::mem::replace(&mut self.dock_area, shown.dock.clone());
        self.focused_block = shown.focused_block;
        let duration = motion::duration(VIEW_FADE, cx);
        self.view_fade = (!duration.is_zero()).then(|| ViewFade {
            from: Some(previous),
            started: Instant::now(),
            duration,
        });
        self.layout_changed(window, cx);
        self.refresh_crumbs(cx);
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
        self.rebuild_chips(cx);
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
        slot.focused_block = slot
            .dock
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.find_panel_node(primary));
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
            ViewKind::Git => self.open_git_graph(window, cx),
            ViewKind::Flow => self.open_flow(window, cx),
            ViewKind::Profiler => self.open_profiler(window, cx),
            ViewKind::Orchestration => self.open_latest_orchestration(window, cx),
            // Opened from an agent (it has no shortcut of its own).
            ViewKind::Watch => {
                self.show_view(ViewKind::Watch, window, cx);
            }
        }
    }

    /// Reset layout: the code layout's default panes, or the shown tool
    /// view built again in its frame's arrangement.
    fn reset_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.views.current();
        let session = self
            .views
            .shown()
            .session
            .as_ref()
            .and_then(WeakEntity::upgrade);
        match kind {
            ViewKind::Code => self.reset_layout(window, cx),
            ViewKind::Git => {
                self.close_view(kind, window, cx);
                self.open_git_graph(window, cx);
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
            ViewKind::Watch => {
                self.close_view(kind, window, cx);
                if let Some(session) = session {
                    self.open_watch(session, window, cx);
                }
            }
        }
    }

    /// Esc in a tool view's pane goes back to Code, when the pane had no
    /// use for it (it reaches here only then) and nothing floats over it.
    fn escape_view(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape"
            || event.keystroke.modifiers.modified()
            || self.views.current() == ViewKind::Code
            || self.overlay_open(window, cx)
            || self.focused_panel(window, cx).is_none()
        {
            return;
        }
        cx.stop_propagation();
        self.enter_code(window, cx);
    }

    /// Whether anything floats over the panes: a sheet, a popover, the dock
    /// menu, the nest, or the Projects sheet or host switcher.
    pub(crate) fn overlay_open(&self, window: &Window, cx: &App) -> bool {
        self.palette.read(cx).is_open()
            || self.settings_sheet.read(cx).is_visible()
            || self.nest.read(cx).is_visible()
            || self.agents_manager.read(cx).is_visible()
            || self.flow_editor.read(cx).is_visible()
            || self.agents_popover.is_some()
            || self.path_popover.is_some()
            || self.dock_menu.is_some()
            || crate::projects::bar_input(window, cx).is_some()
            || crate::remote::overlay(cx).is_some()
            || crate::live_share::overlay(cx).is_some()
    }

    /// Follow every agent session's workers, so its chip's dots change as
    /// they start, wait and finish.
    fn watch_agent_workers(&mut self, cx: &mut Context<Self>) {
        let sessions: Vec<Entity<AgentSession>> = AgentStore::read_global(cx).sessions().to_vec();
        self.agent_workers
            .retain(|id, _| sessions.iter().any(|session| session.entity_id() == *id));
        for session in sessions {
            if self.agent_workers.contains_key(&session.entity_id()) {
                continue;
            }
            let subscription = cx.subscribe(&session, |this, session, event: &AgentSessionEvent, cx| {
                if !matches!(event, AgentSessionEvent::FlockChanged | AgentSessionEvent::StatusChanged) {
                    return;
                }
                let dots = workers::dots(session.read(cx).subagents());
                if let Some((_, last)) = this.agent_workers.get_mut(&session.entity_id())
                    && *last != dots
                {
                    *last = dots;
                    this.rebuild_chips(cx);
                    cx.notify();
                }
            });
            let dots = workers::dots(session.read(cx).subagents());
            self.agent_workers.insert(session.entity_id(), (subscription, dots));
        }
    }

    // Layout persistence. Only the code view's layout is saved; tool views
    // are built again in their frame's arrangement when they next open.

    /// Load the root's saved layout into the code view, or make the default
    /// one when there is none. A restored layout comes back as it was saved,
    /// an empty one empty; it is brought in line with the files drawer
    /// setting without adding an explorer the user closed, and loses the
    /// tool panes saved in it before views had them (their views build them).
    fn restore_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = settings::layout_path(&self.root(cx));
        let loaded = std::fs::read_to_string(&path).ok().and_then(|json| {
            self.dock_area
                .update(cx, |dock, cx| load_layout(dock, &json, window, cx))
                .map_err(|err| log::warn!("could not restore layout {}: {err:#}", path.display()))
                .ok()
                .flatten()
        });
        match loaded {
            Some(state) => {
                self.last_saved = Some(state);
                self.adopt_dock_sizes(window, cx);
                self.drop_tool_panes(window, cx);
                self.apply_files_drawer_setting(window, cx);
            }
            // The default layout already docks the explorer when pinned.
            None => self.reset_layout(window, cx),
        }
        self.dock_area.update(cx, |dock, cx| {
            for placement in [DockPlacement::Left, DockPlacement::Right, DockPlacement::Bottom] {
                dock.set_dock_collapsible(placement, true, window, cx);
            }
        });
        self.fit_docks(window, cx);
        // Also takes away docks a layout was saved with empty.
        self.layout_changed(window, cx);
    }

    /// Replace every pane of the code view with the default arrangement,
    /// its docks at their [`DockRule`] sizes for the window. The explorer is
    /// docked on the left only while the files drawer is pinned.
    pub fn reset_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let deps = self.deps();
        let root = self.root(cx);

        let starter = STARTER_FILES
            .iter()
            .map(|relative| root.join(relative))
            .find(|path| path.is_file());
        let center_panel = match &starter {
            Some(path) => {
                panel_handle(cx.new(|cx| FilePanel::new(deps.clone(), path.clone(), false, window, cx)))
            }
            None => panel_handle(cx.new(|cx| WelcomePanel::new(deps.clone(), cx))),
        };
        let explorer = self
            .settings
            .files_drawer_pinned
            .then(|| panel_handle(cx.new(|cx| ExplorerPanel::new(deps.clone(), window, cx))));
        let git = panel_handle(cx.new(|cx| GitPanel::new(deps.clone(), window, cx)));
        let terminal = panel_handle(cx.new(|cx| TerminalPanel::new(deps.clone(), root.clone(), window, cx)));
        let readme = ["README.md", "readme.md", "Readme.md"]
            .iter()
            .map(|name| root.join(name))
            .find(|path| path.is_file());

        let mut right = DockLayout::v_split().child(DockLayout::tabs().panel_view(git, cx), None);
        if let Some(readme) = readme {
            let markdown = panel_handle(cx.new(|cx| FilePanel::new(deps.clone(), readme, true, window, cx)));
            right = right.child(DockLayout::tabs().panel_view(markdown, cx), None);
        }

        self.dock_area.update(cx, |dock, cx| {
            dock.set_center(
                DockLayout::v_split().child(DockLayout::tabs().panel_view(center_panel, cx), None),
                window,
                cx,
            );
            match explorer {
                Some(explorer) => dock.set_dock(
                    DockPlacement::Left,
                    DockLayout::v_split().child(DockLayout::tabs().panel_view(explorer, cx), None),
                    window,
                    cx,
                ),
                None => dock.remove_dock(DockPlacement::Left, window, cx),
            }
            dock.set_dock(DockPlacement::Right, right, window, cx);
            dock.set_dock(
                DockPlacement::Bottom,
                DockLayout::v_split().child(DockLayout::tabs().panel_view(terminal, cx), None),
                window,
                cx,
            );
        });
        // Dragged sizes go with the layout; the docks closed for room stay
        // closed until there is some.
        self.dock_fit.dragged.clear();
        self.dock_fit.applied.clear();
        self.fit_docks(window, cx);
        self.save_layout_now(cx);
        self.layout_changed(window, cx);
    }

    /// Bring a restored layout in line with the "pin the files drawer"
    /// setting: pinned opens the dock holding the explorer, unpinned removes
    /// explorers. An explorer the user closed stays closed.
    fn apply_files_drawer_setting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let explorers = self.panels_of::<ExplorerPanel>(cx);
        if self.settings.files_drawer_pinned {
            let Some(explorer) = explorers.into_iter().next() else {
                return;
            };
            if let Some((placement, _)) = self.locate(PanelId::from(explorer.entity_id()), cx) {
                self.dock_area.update(cx, |dock, cx| {
                    if placement != DockPlacement::Center && !dock.is_dock_open(placement) {
                        dock.toggle_dock(placement, window, cx);
                    }
                });
            }
        } else {
            self.dock_area.update(cx, |dock, cx| {
                for explorer in explorers {
                    dock.remove_panel(explorer, window, cx);
                }
            });
        }
    }

    /// Take the tool panes out of a restored code layout (it was saved
    /// before their views had them): the views build their own.
    fn drop_tool_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panes::{
            flow::{FlowCardPanel, FlowPanel},
            git_graph::{ChangesPanel, HistoryPanel, StackPanel},
            orchestration::{lead::LeadPanel, needs::NeedsPanel, workers::WorkersPanel},
            profiler::{flame::ProfilePanel, source::HotSourcePanel, top::TopFunctionsPanel},
        };
        fn remove<P: gpui_kit::component::dock::Panel>(
            dock: &mut DockArea,
            view: &AnyView,
            window: &mut Window,
            cx: &mut Context<DockArea>,
        ) -> bool {
            match view.clone().downcast::<P>() {
                Ok(panel) => {
                    dock.remove_panel(panel, window, cx);
                    true
                }
                Err(_) => false,
            }
        }
        let strays: Vec<AnyView> = self
            .all_panels(cx)
            .into_iter()
            .map(|panel| panel.view())
            .filter(|view| views::home_of(view.entity_type()) != ViewKind::Code)
            .collect();
        if strays.is_empty() {
            return;
        }
        self.dock_area.update(cx, |dock, cx| {
            for view in &strays {
                let _ = remove::<HistoryPanel>(dock, view, window, cx)
                    || remove::<ChangesPanel>(dock, view, window, cx)
                    || remove::<StackPanel>(dock, view, window, cx)
                    || remove::<FlowPanel>(dock, view, window, cx)
                    || remove::<FlowCardPanel>(dock, view, window, cx)
                    || remove::<ProfilePanel>(dock, view, window, cx)
                    || remove::<TopFunctionsPanel>(dock, view, window, cx)
                    || remove::<HotSourcePanel>(dock, view, window, cx)
                    || remove::<LeadPanel>(dock, view, window, cx)
                    || remove::<WorkersPanel>(dock, view, window, cx)
                    || remove::<NeedsPanel>(dock, view, window, cx);
            }
        });
    }

    fn schedule_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.save_layout_now(cx));
        }));
    }

    /// A pane's saved state changed while the layout didn't (an agent
    /// block's chat got its id): save the layout soon.
    pub(crate) fn pane_state_changed(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| this.save_layout_now(cx));
        }));
    }

    fn save_layout_now(&mut self, cx: &mut App) {
        // No project, no layout of its own.
        if self.blank {
            return;
        }
        let state = self.views.code().dock.read(cx).dump(cx);
        if self.last_saved.as_ref() == Some(&state) {
            return;
        }
        let path = settings::layout_path(self.project.read(cx).root());
        match settings::write_json(&path, &state) {
            Ok(()) => self.last_saved = Some(state),
            Err(err) => log::error!("could not save layout: {err:#}"),
        }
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
                        self.refresh_crumbs(cx);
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
            let terminal_id = self
                .active_terminal
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .map(|terminal| terminal.entity_id());
            if !self.in_dock(terminal_id, cx) {
                self.active_terminal = self.panels_of::<TerminalPanel>(cx).first().map(Entity::downgrade);
            }
        }
        self.last_focus = window.focused(cx);
        self.note_focus(window, cx);
        if self
            .focused_block
            .is_some_and(|node| !self.blocks.iter().any(|block| block.node == node))
        {
            self.focused_block = None;
        }
        self.rebuild_chips(cx);
        self.sync_dock_menu(window, cx);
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
                let live: Vec<PanelId> = panels
                    .iter()
                    .copied()
                    .filter(|panel| dock.panel(*panel).is_some())
                    .collect();
                let active = panels
                    .get(active_ix)
                    .copied()
                    .filter(|panel| live.contains(panel))
                    .or_else(|| live.first().copied());
                if let Some(active) = active {
                    blocks.push(Block {
                        node: node.id(),
                        panels: live,
                        active,
                    });
                }
            });
        }
        self.blocks = blocks;
    }

    fn rebuild_chips(&mut self, cx: &App) {
        let t = tokens(cx);
        let dock = self.dock_area.read(cx);
        let changes = self.git_changes;
        let problem_badge = match problems::counts(cx) {
            (0, 0) => None,
            (0, warnings) => Some((warnings, t.warning)),
            (errors, _) => Some((errors, t.danger)),
        };
        // The count goes on the problems chip; on the build chip while no
        // chip shows the problems block.
        let problems_chip = self.blocks.iter().any(|block| {
            dock.panel(block.active)
                .is_some_and(|panel| panel.view().downcast::<ProblemsPanel>().is_ok())
        });
        let building = build::is_running(cx);
        let testing = test_panes::is_running(cx);
        let failed_tests = test_panes::failed_count(cx);
        let mut agent_chips = Vec::new();
        let mut chips: Vec<BlockChip> = self
            .blocks
            .iter()
            .filter_map(|block| {
                let summary = summarize(dock.panel(block.active)?, cx);
                agent_chips.push(matches!(summary.kind, NestKind::Agent));
                let badge = match summary.kind {
                    NestKind::Git => (changes > 0).then_some((changes, t.accent)),
                    NestKind::Problems => problem_badge,
                    NestKind::Tests => (failed_tests > 0).then_some((failed_tests, t.danger)),
                    NestKind::Build if !problems_chip => problem_badge,
                    _ => None,
                };
                Some(BlockChip {
                    id: chip_id(block.node),
                    icon: summary.icon,
                    label: summary.label,
                    tooltip: summary.tooltip,
                    active: self.focused_block == Some(block.node),
                    badge,
                    // The design's build chip: "142/388" and a clay hammer
                    // while it runs, whichever block is focused; an agent
                    // chip lights with a dot per running worker.
                    live: building && matches!(summary.kind, NestKind::Build)
                        || testing && matches!(summary.kind, NestKind::Tests)
                        || !summary.workers.is_empty(),
                    workers: summary.workers,
                })
            })
            .collect();
        let mut named: Vec<(bool, SharedString, Option<SharedString>)> = chips
            .iter()
            .zip(&agent_chips)
            .map(|(chip, agent)| (*agent, chip.label.clone(), chip.tooltip.clone()))
            .collect();
        number_alike(&mut named);
        for (chip, (_, label, tooltip)) in chips.iter_mut().zip(named) {
            chip.label = label;
            chip.tooltip = tooltip;
        }
        self.chips = chips.into();
    }

    /// Rebuild the chips when the build's progress or the problem counts
    /// changed (the build notifies every tick while it runs).
    fn refresh_build_chips(&mut self, cx: &mut Context<Self>) {
        let tests = test_panes::signals(cx);
        let signals = (build::is_running(cx), build::progress(cx), problems::counts(cx), tests);
        if signals != self.chip_signals {
            self.chip_signals = signals;
            self.rebuild_chips(cx);
            cx.notify();
        }
    }

    /// Redraw the top strip when what the project can run changed (its run
    /// configuration pill, Run and Test).
    fn refresh_run_controls(&mut self, cx: &mut Context<Self>) {
        let generation = build::run_generation(cx);
        if generation != self.run_generation {
            self.run_generation = generation;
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
                panel
                    .focus_handle(cx)
                    .contains_focused(window, cx)
                    .then(|| (block.node, block.active, panel.view()))
            })
        };
        let Some((node, active, view)) = hit else {
            return false;
        };
        // A side dock in use is the last to close for room.
        if self.dock_area == self.views.code().dock
            && let Some((placement, _)) = self.locate(active, cx)
            && SIDES.contains(&placement)
        {
            self.dock_fit.touch(placement);
        }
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
            self.rebuild_chips(cx);
        }
        if let Some(popover) = &self.path_popover {
            popover.entity.update(cx, |popover, cx| popover.set_git(git, cx));
        }
    }

    fn set_active_file(&mut self, file: &Entity<FilePanel>, cx: &mut Context<Self>) {
        if self
            .active_file
            .as_ref()
            .is_some_and(|active| active.entity_id() == file.entity_id())
        {
            return;
        }
        self.active_file = Some(file.downgrade());
        self.history.visit(file.read(cx).path());
        self.push_recent(file.read(cx).path().to_path_buf(), cx);
        self.refresh_crumbs(cx);
    }

    /// The file pane in front, if any.
    pub fn active_file(&self) -> Option<Entity<FilePanel>> {
        self.active_file.as_ref().and_then(WeakEntity::upgrade)
    }

    fn push_recent(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.recent.retain(|recent| !same_path(recent, &path));
        self.recent.push_front(path);
        self.recent.truncate(MAX_RECENT);
        if let Some(menu) = &self.dock_menu {
            let recent = self.recent.iter().cloned().collect();
            menu.entity.update(cx, |menu, cx| menu.set_recent(recent, cx));
        }
    }

    fn refresh_crumbs(&mut self, cx: &App) {
        let file = self.active_file.as_ref().and_then(WeakEntity::upgrade);
        self.crumbs = crumbs_for(
            self.project.read(cx).root(),
            file.as_ref().map(|file| file.read(cx).path()),
        );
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

    /// Focus the block of the `ix`th chip (Alt+1..9).
    fn focus_block(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self
            .chips
            .get(ix)
            .and_then(|chip| self.blocks.iter().find(|block| chip_id(block.node) == chip.id))
            .map(|block| block.active)
        else {
            return;
        };
        self.close_transient(window, cx);
        self.focus_panel(active, window, cx);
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

    fn chip_clicked(
        &mut self,
        id: EntityId,
        click: ChipClick,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.blocks.iter().position(|block| chip_id(block.node) == id) else {
            return;
        };
        let block = &self.blocks[ix];
        if click == ChipClick::Primary && self.focused_block != Some(block.node) {
            let active = block.active;
            self.close_transient(window, cx);
            self.focus_panel(active, window, cx);
        } else {
            self.open_dock_menu(ix, bounds.center().x, window, cx);
        }
    }

    /// A chip moved or resized: keep the open menu's caret on its chip.
    /// Runs during the bar's prepaint; the menu redraws on the next frame.
    fn chip_laid_out(&mut self, id: EntityId, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        if let Some(menu) = self.dock_menu.as_ref().filter(|menu| menu.chip == id) {
            menu.entity.update(cx, |menu, cx| menu.set_anchor_x(bounds.center().x, cx));
        }
    }

    // Overlays.

    /// Close the path popover, the dock menu and the agents popover, giving
    /// focus back.
    fn close_transient(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popover) = self.path_popover.take() {
            if let Some(focus) = popover.restore_focus {
                focus.focus(window, cx);
            }
            cx.notify();
        }
        if let Some(menu) = &self.dock_menu {
            menu.entity.update(cx, |menu, cx| menu.dismiss(window, cx));
        }
        if let Some(popover) = &self.agents_popover {
            popover.entity.update(cx, |popover, cx| popover.dismiss(window, cx));
        }
    }

    /// Close everything floating, before a sheet or the nest takes over.
    pub(crate) fn close_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        self.palette.update(cx, |palette, cx| palette.close(window, cx));
        self.agents_manager.update(cx, |manager, cx| manager.hide(cx));
        if self.nest.read(cx).is_visible() {
            self.nest_held = false;
            self.nest.update(cx, |nest, cx| nest.hide(cx));
            self.refocus(window, cx);
        }
    }

    /// The dock menu's "Open in this block" rows for `block`.
    fn menu_group(&self, block: &Block, cx: &App) -> Vec<DockMenuItem> {
        let dock = self.dock_area.read(cx);
        block
            .panels
            .iter()
            .filter_map(|id| {
                let panel = dock.panel(*id)?;
                let summary = summarize(panel, cx);
                Some(DockMenuItem {
                    panel: panel.view().entity_id(),
                    path: summary.path,
                    label: summary.label,
                    dirty: summary.dirty,
                    active: *id == block.active,
                })
            })
            .collect()
    }

    /// Keep an open dock menu in step with its block after the dock changed:
    /// show its new tabs, or dismiss the menu when the block is gone.
    fn sync_dock_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &self.dock_menu else {
            return;
        };
        let Some(block) = self.blocks.iter().find(|block| chip_id(block.node) == menu.chip) else {
            menu.entity.update(cx, |menu, cx| menu.dismiss(window, cx));
            return;
        };
        if block.active == menu.active && block.panels == menu.panels {
            return;
        }
        let (panels, active) = (block.panels.clone(), block.active);
        let group = self.menu_group(block, cx);
        menu.entity.update(cx, |menu, cx| menu.set_group(group, cx));
        if let Some(menu) = &mut self.dock_menu {
            menu.panels = panels;
            menu.active = active;
        }
    }

    /// Open the menu of block `ix`, its caret at `anchor_x` (the chip's
    /// centre, in window coordinates).
    fn open_dock_menu(&mut self, ix: usize, anchor_x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let block = &self.blocks[ix];
        let chip = chip_id(block.node);
        let Some(chip_data) = self.chips.iter().find(|candidate| candidate.id == chip).cloned() else {
            return;
        };
        let group = self.menu_group(block, cx);
        let (panels, active) = (block.panels.clone(), block.active);
        let digit = (ix < 9).then(|| ix as u8 + 1);
        let recent: Vec<PathBuf> = self.recent.iter().cloned().collect();
        let root = self.root(cx);
        let git = self.project.read(cx).git().cloned();

        self.close_transient(window, cx);
        let menu = cx.new(|cx| {
            let mut menu = DockMenu::new(chip_data.label, chip_data.icon, group, recent, anchor_x, window, cx);
            menu.set_root(Some(root), cx);
            if let Some(git) = &git {
                menu.set_git_status(
                    git.files.iter().filter_map(|file| {
                        Some((git.root.join(&file.path), file.unstaged.or(file.staged)?))
                    }),
                    cx,
                );
            }
            menu.set_shortcut(digit, cx);
            menu
        });
        let subscription = cx.subscribe_in(&menu, window, |this, menu, event: &DockMenuEvent, window, cx| {
            if this.dock_menu.as_ref().is_some_and(|open| open.entity == *menu) {
                this.dock_menu = None;
                cx.notify();
            }
            this.dock_menu_event(event, window, cx);
        });
        self.dock_menu = Some(MenuOverlay {
            entity: menu,
            chip,
            panels,
            active,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn dock_menu_event(&mut self, event: &DockMenuEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            DockMenuEvent::ActivatePanel(id) => self.focus_panel(PanelId::from(*id), window, cx),
            DockMenuEvent::OpenPath(path) => self.open_file(path.clone(), window, cx),
            DockMenuEvent::ClosePanel(id) => {
                let panel = PanelId::from(*id);
                // Close it from focus so the dock hands focus to its neighbour.
                self.focus_panel(panel, window, cx);
                self.close_panel(panel, window, cx);
            }
            DockMenuEvent::Split(id) => {
                self.split_beside(Some(PanelId::from(*id)), Placement::Right, window, cx)
            }
            DockMenuEvent::Focus(id) => {
                let panel = PanelId::from(*id);
                if let Some((_, node)) = self.locate(panel, cx) {
                    self.dock_area.update(cx, |dock, cx| {
                        if dock.zoomed_group() == Some(node) {
                            dock.set_zoomed_out(window, cx);
                        } else {
                            dock.set_zoomed_in(node, window, cx);
                        }
                    });
                }
                self.focus_panel(panel, window, cx);
            }
            DockMenuEvent::CloseBlock(id) => {
                let panel = PanelId::from(*id);
                let Some(panels) = self
                    .blocks
                    .iter()
                    .find(|block| block.panels.contains(&panel))
                    .map(|block| block.panels.clone())
                else {
                    return;
                };
                self.focus_panel(panel, window, cx);
                for panel in panels {
                    self.close_panel(panel, window, cx);
                }
            }
            DockMenuEvent::Dismissed => {}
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
        if may_close(&view, window, cx) {
            self.remove_panel_id(panel, window, cx);
        }
    }

    fn crumb_clicked(&mut self, ix: usize, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        // A tool view's crumbs ("kestrel › Git"): the project's goes back
        // to Code (the others aren't buttons).
        if self.views.current() != ViewKind::Code {
            self.enter_code(window, cx);
            return;
        }
        if !self.settings.folder_popovers {
            return;
        }
        let Some(dir) = self.crumbs.get(ix).filter(|crumb| crumb.is_dir).map(|crumb| crumb.path.clone()) else {
            return;
        };
        if self
            .popover_closed
            .take()
            .is_some_and(|(closed, at)| closed == dir && at.elapsed() < REOPEN_GUARD)
        {
            return;
        }
        let restore_focus = match self.path_popover.take() {
            Some(open) => open.restore_focus,
            None => window.focused(cx),
        };
        if let Some(menu) = &self.dock_menu {
            menu.entity.update(cx, |menu, cx| menu.dismiss(window, cx));
        }

        let (root, git, files) = {
            let project = self.project.read(cx);
            (project.root().to_path_buf(), project.git().cloned(), project.files().clone())
        };
        let current = self
            .active_file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|file| file.read(cx).path().to_path_buf());
        let anchor = point(bounds.left() - POPOVER_INSET, bounds.bottom() + POPOVER_GAP);
        let popover = cx.new(|cx| {
            let mut popover = PathPopover::new(dir.clone(), root, current, git, window, cx);
            popover.set_anchor(anchor);
            popover.set_index(files, cx);
            popover
        });
        let subscription = cx.subscribe_in(&popover, window, |this, popover, event: &PathPopoverEvent, window, cx| {
            if !this.path_popover.as_ref().is_some_and(|open| open.entity == *popover) {
                return;
            }
            let Some(open) = this.path_popover.take() else {
                return;
            };
            cx.notify();
            match event {
                PathPopoverEvent::Open(path) => this.open_file(path.clone(), window, cx),
                PathPopoverEvent::OpenSplit(path) => this.open_file_split(path.clone(), window, cx),
                PathPopoverEvent::PinAsFilesBlock(dir) => this.pin_files(dir, window, cx),
                PathPopoverEvent::Dismissed => {
                    this.popover_closed = Some((open.dir, Instant::now()));
                    if let Some(focus) = open.restore_focus {
                        focus.focus(window, cx);
                    }
                }
            }
        });
        self.path_popover = Some(PopoverOverlay {
            entity: popover,
            dir,
            restore_focus,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn open_settings(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        self.settings_sheet.update(cx, |sheet, cx| sheet.show(page, window, cx));
    }

    // Agents.

    /// Open the agents popover with its caret at `anchor_x` (the stack's
    /// centre, in window coordinates), replacing one still fading out.
    fn open_agents_popover(&mut self, anchor_x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.agents_popover = None;
        self.close_transient(window, cx);
        let popover = cx.new(|cx| AgentsPopover::new(anchor_x, window, cx));
        let subscription = cx.subscribe_in(&popover, window, |this, popover, event: &AgentsPopoverEvent, window, cx| {
            if !this.agents_popover.as_ref().is_some_and(|open| open.entity == *popover) {
                return;
            }
            this.agents_popover = None;
            this.agent_stack.update(cx, |stack, cx| stack.set_pressed(false, cx));
            cx.notify();
            match event {
                AgentsPopoverEvent::OpenSession(session) => {
                    this.open_session(session.clone(), window, cx);
                    this.arm_watch(Some(session.clone()));
                }
                // The worker's own tab of its lead's watch view.
                AgentsPopoverEvent::OpenWorker { session, worker } => {
                    this.open_watch_on(session.clone(), Some(worker.clone()), window, cx);
                }
                AgentsPopoverEvent::NewAgent => this.new_agent(window, cx),
                AgentsPopoverEvent::OpenManager => this.show_agents_manager(window, cx),
                AgentsPopoverEvent::Dismissed => {}
            }
        });
        self.agent_stack.update(cx, |stack, cx| stack.set_pressed(true, cx));
        self.agents_popover = Some(AgentsPopoverOverlay {
            entity: popover,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Alt+A: open the agents popover over the stack, or close it.
    fn toggle_agents_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popover) = &self.agents_popover {
            popover.entity.update(cx, |popover, cx| popover.dismiss(window, cx));
            return;
        }
        let anchor_x = self
            .agent_stack
            .read(cx)
            .bounds()
            .map_or_else(|| window.viewport_size().width / 2., |bounds| bounds.center().x);
        self.open_agents_popover(anchor_x, window, cx);
    }

    fn show_agents_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays(window, cx);
        self.agents_manager.update(cx, |manager, cx| manager.show(window, cx));
    }

    // The Flock flow editor.

    /// Open the editor on the saved flow `id`; Done goes back to Settings
    /// when `from_settings`.
    pub fn open_flow_editor(&mut self, id: FlowId, from_settings: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else {
            notify(window, cx, NoticeLevel::Error, "The Flock flow can't open: no configuration folder");
            return;
        };
        let store = Arc::new(FlowStore::open(&agent_dir));
        match store.load(&id) {
            Ok(flow) => {
                self.close_overlays(window, cx);
                let cwd = (!self.blank).then(|| self.root(cx));
                self.flow_editor.update(cx, |editor, cx| editor.open(flow, Some(store), cwd, from_settings, window, cx));
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("The Flock flow can't open: {err}")),
        }
    }

    /// "Edit Flock flow…": the flow this project uses; with none of its own,
    /// a new one from the Flock (default) template (Settings maps it).
    fn edit_flock_flow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent_dir) = dove_agents::native::agent_dir() else { return };
        let store = FlowStore::open(&agent_dir);
        let root = self.root(cx);
        let id = match store.resolve(&root).0.filter(|id| id.as_str() != dove_flow::BUILTIN_ID) {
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
        self.open_flow_editor(id, false, window, cx);
    }

    /// The editor's Test run: a new Flock chat on the flow. A flow without
    /// On prompt fires its first trigger with a sample payload.
    fn test_run_flow(&mut self, id: FlowId, post: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = self.startable_flock(window, cx) else { return };
        let trigger = dove_agents::native::agent_dir()
            .map(|dir| FlowStore::open(&dir))
            .and_then(|store| store.load(&id).ok())
            .and_then(|flow| {
                let prompt = flow.graph.nodes.iter().any(|node| matches!(node.kind, dove_flow::model::NodeKind::OnPrompt));
                (!prompt).then(|| flow.graph.nodes.iter().find(|node| node.kind.is_trigger()).map(|node| node.id.clone())).flatten()
            });
        self.flow_editor.update(cx, |editor, cx| editor.close(window, cx));
        let root = self.root(cx);
        let choice = dove_agents::FlowChoice::TestRun { flow: id.as_str().into(), post };
        let session = AgentStore::global(cx).update(cx, |store, cx| store.start_with_flow(&flock, root, choice, cx));
        if let Some(trigger) = trigger {
            let payload = dove_agents::TriggerPayload { text: "A test run of this flow.".to_owned(), ..Default::default() };
            session.update(cx, |session, cx| session.fire(trigger.as_str().into(), payload, cx));
        }
        self.open_session(session, window, cx);
    }

    /// Focus the agent block showing `session`, or open one in the centre.
    pub(crate) fn open_session(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let existing = self
            .panels_of::<AgentPanel>(cx)
            .into_iter()
            .find(|panel| panel.read(cx).session() == Some(&session));
        if let Some(existing) = existing {
            self.focus_panel(PanelId::from(existing.entity_id()), window, cx);
            return;
        }
        let panel = cx.new(|cx| AgentPanel::new(self.deps(), session, window, cx));
        self.add_to_center(panel_handle(panel), window, cx);
    }

    /// The whole output of tool call `call` of `session`, read-only, in the
    /// centre: a chat step's Show all. Focuses the pane already showing it.
    pub(crate) fn open_tool_output(
        &mut self,
        session: Entity<AgentSession>,
        call: dove_agents::ItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_code(window, cx);
        let existing = self
            .panels_of::<ToolOutputPanel>(cx)
            .into_iter()
            .find(|panel| panel.read(cx).shows(&session, &call));
        if let Some(existing) = existing {
            self.focus_panel(PanelId::from(existing.entity_id()), window, cx);
            return;
        }
        let panel = cx.new(|cx| ToolOutputPanel::new(self.deps(), session, call, window, cx));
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
            .or_else(|| {
                self.active_file
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .map(|file| PanelId::from(file.entity_id()))
            })
            .and_then(|panel| self.locate(panel, cx))
            .filter(|(placement, _)| *placement == DockPlacement::Center)
            .map(|(_, node)| InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            });
        self.add_panel(panel, DockPlacement::Center, target, window, cx);
        for welcome in self.panels_of::<WelcomePanel>(cx) {
            if PanelId::from(welcome.entity_id()) != id {
                self.dock_area
                    .update(cx, |dock, cx| dock.remove_panel(welcome, window, cx));
            }
        }
    }

    /// Remember `session` for the second click of a double-click: its first
    /// click opened something over where it was clicked (the popover over
    /// the stack, a block over a popover row or a nest card), so the second
    /// lands elsewhere and [`Self::capture_double_click`] takes it.
    fn arm_watch(&mut self, session: Option<Entity<AgentSession>>) {
        self.watch_armed = session.map(|session| session.downgrade());
    }

    /// The second press of a double-click on an agent whose first click
    /// armed it opens the agent's watch view; any other press disarms.
    fn capture_double_click(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.button != MouseButton::Left {
            return;
        }
        let armed = self.watch_armed.take().and_then(|session| session.upgrade());
        if event.click_count >= 2
            && let Some(session) = armed
        {
            cx.stop_propagation();
            window.prevent_default();
            self.open_watch(session, window, cx);
        }
    }

    /// The session of the agent block or watch view `panel`.
    fn session_of_panel(&self, panel: PanelId, cx: &App) -> Option<Entity<AgentSession>> {
        let view = self.dock_area.read(cx).panel(panel)?.view();
        if let Ok(agent) = view.clone().downcast::<AgentPanel>() {
            return agent.read(cx).session().cloned();
        }
        view.downcast::<WatchPanel>().ok()?.read(cx).session().cloned()
    }

    /// Show what `session` is working on: the view watching it where it is
    /// (a window of its own, or a tab it was minimized to), else its page.
    pub fn open_watch(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.open_watch_on(session, None, window, cx);
    }

    /// [`Self::open_watch`] on `agent`'s tab: a Flock worker by name, or
    /// the lead for `None`.
    pub fn open_watch_on(
        &mut self,
        session: Entity<AgentSession>,
        agent: Option<Arc<str>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.watch_armed = None;
        self.close_transient(window, cx);
        if self.nest.read(cx).is_visible() {
            self.nest_held = false;
            self.nest.update(cx, |nest, cx| nest.hide(cx));
        }
        let id = session.entity_id();
        let mut popped = None;
        self.watch_windows.retain(|(watched, handle, panel)| {
            let alive = watched.upgrade().is_some() && handle.update(cx, |_, _, _| ()).is_ok();
            if alive && watched.entity_id() == id {
                popped = Some((*handle, panel.clone()));
            }
            alive
        });
        if let Some((handle, panel)) = popped {
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                let _ = panel.update(cx, |panel, cx| panel.select_agent(agent, window, cx));
            });
            return;
        }
        // Minimized to a tab of the code view: that tab.
        let tab = self
            .with_code(window, cx, |this, _, cx| this.panels_of::<WatchPanel>(cx))
            .into_iter()
            .find(|panel| panel.read(cx).session() == Some(&session));
        if let Some(tab) = tab {
            self.enter_code(window, cx);
            tab.update(cx, |panel, cx| panel.select_agent(agent, window, cx));
            self.focus_panel(PanelId::from(tab.entity_id()), window, cx);
            return;
        }
        if let Some(page) = self.watch_page(&session, window, cx) {
            self.show_view(ViewKind::Watch, window, cx);
            page.update(cx, |panel, cx| panel.select_agent(agent, window, cx));
            return;
        }
        let panel = cx.new(|cx| WatchPanel::new(self.deps(), session.clone(), agent, window, cx));
        self.show_watch_page(&session, panel, window, cx);
    }

    /// The view on `session`'s watch page, when its page is open.
    fn watch_page(&mut self, session: &Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) -> Option<Entity<WatchPanel>> {
        let open = self.views.get(ViewKind::Watch)?.session.as_ref()?.entity_id() == session.entity_id();
        if !open {
            return None;
        }
        self.with_view(ViewKind::Watch, window, cx, |this, _, cx| this.panels_of::<WatchPanel>(cx))?
            .into_iter()
            .next()
    }

    /// Show `panel` as `session`'s watch page: a page of its own over the
    /// window, as the Git graph is. One run has a page at a time: another
    /// run's gives way.
    fn show_watch_page(&mut self, session: &Entity<AgentSession>, panel: Entity<WatchPanel>, window: &mut Window, cx: &mut Context<Self>) {
        panel.update(cx, |panel, cx| panel.set_paged(true, cx));
        let primary = PanelId::from(panel.entity_id());
        let layout = DockLayout::h_split().child(DockLayout::tabs().panel_view(panel_handle(panel), cx), None);
        self.build_view(ViewKind::Watch, layout, primary, Some(session.downgrade()), window, cx);
        self.show_view(ViewKind::Watch, window, cx);
    }

    /// Minimize the watch page to a tab of the code view; the view goes on
    /// there as it was.
    pub(crate) fn minimize_watch(&mut self, panel: Entity<WatchPanel>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = panel.read(cx).session().cloned() else {
            return;
        };
        let state = panel.read(cx).state();
        let tab = cx.new(|cx| WatchPanel::restore(self.deps(), session, state, None, window, cx));
        self.close_view(ViewKind::Watch, window, cx);
        self.enter_code(window, cx);
        self.add_to_center(panel_handle(tab), window, cx);
    }

    /// Open a watch tab as its run's page again, going on as it was.
    pub(crate) fn page_watch(&mut self, panel: Entity<WatchPanel>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = panel.read(cx).session().cloned() else {
            return;
        };
        let state = panel.read(cx).state();
        let page = cx.new(|cx| WatchPanel::restore(self.deps(), session.clone(), state, None, window, cx));
        self.remove_panel(panel, window, cx);
        self.show_watch_page(&session, page, window, cx);
    }

    /// From the watch page back to the code layout, on `session`'s chat
    /// when it has a block there (else on the block that last had focus).
    /// The page stays open behind it.
    pub(crate) fn leave_watch(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let chat = self
            .panels_of::<AgentPanel>(cx)
            .into_iter()
            .find(|chat| chat.read(cx).session() == Some(&session));
        if let Some(chat) = chat {
            self.focus_panel(PanelId::from(chat.entity_id()), window, cx);
        }
    }

    /// The multi-agent orchestration view of `session` (a Flock
    /// run): the lead's block in the centre, Workers beside it and Needs
    /// you under Workers. A session on a Flock flow of the user's opens
    /// with the flow's live run in the centre (Lead in a tab beside it) and
    /// Needs you on the right. One already open is focused instead.
    pub fn open_orchestration(&mut self, session: Entity<AgentSession>, window: &mut Window, cx: &mut Context<Self>) {
        use crate::panes::orchestration::{
            Orchestration, lead::LeadPanel, needs::NeedsPanel, workers::WorkersPanel,
        };
        self.close_transient(window, cx);
        let open = self.views.get(ViewKind::Orchestration).is_some_and(|slot| {
            slot.session
                .as_ref()
                .is_some_and(|open| open.entity_id() == session.entity_id())
        });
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
        let own_flow = session.read(cx).flow().is_some_and(|flow| !flow.is_builtin());
        let layout = if own_flow {
            let run = cx.new(|cx| crate::flow_editor::run_view::FlowRunPanel::new(deps, Some(orchestration), window, cx));
            DockLayout::h_split()
                .child(
                    DockLayout::tabs()
                        .panel_view(panel_handle(run), cx)
                        .panel_view(panel_handle(lead.clone()), cx)
                        .active_index(0),
                    None,
                )
                .child(
                    DockLayout::tabs().panel_view(panel_handle(needs), cx),
                    Some(frame_size(ORCHESTRATION_FLOW_NEEDS_WIDTH, window.viewport_size().width) + gap),
                )
        } else {
            let workers = cx.new(|cx| WorkersPanel::new(deps, Some(orchestration), cx));
            DockLayout::h_split()
                .child(
                    DockLayout::tabs().panel_view(panel_handle(lead.clone()), cx),
                    Some(ORCHESTRATION_LEAD_WIDTH + gap),
                )
                .child(
                    DockLayout::v_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(workers), cx),
                            Some(ORCHESTRATION_WORKERS_HEIGHT + gap),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(needs), cx),
                            Some(ORCHESTRATION_NEEDS_HEIGHT + gap),
                        ),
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

    /// "Orchestration view": the latest run with workers (else the latest
    /// Flock session); the open view when there is no run.
    fn open_latest_orchestration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match crate::panes::orchestration::run_session(cx) {
            Some(session) => self.open_orchestration(session, window, cx),
            None if self.views.is_open(ViewKind::Orchestration) => {
                self.show_view(ViewKind::Orchestration, window, cx);
            }
            None => notify(window, cx, NoticeLevel::Info, "No Flock run to orchestrate: start one first"),
        }
    }

    /// Pop out: move `panel`'s view into a window of its own, titled
    /// "Watching <agent>", and take it out of the dock.
    pub(crate) fn pop_out_watch(&mut self, panel: Entity<WatchPanel>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = panel.read(cx).session().cloned() else {
            return;
        };
        let state = panel.read(cx).state();
        let home = window.window_handle();
        match watch::open_window(self.deps(), session.clone(), state, home, self.settings.material, cx) {
            Ok((handle, watching)) => {
                self.watch_windows.push((session.downgrade(), handle, watching));
                self.remove_panel(panel, window, cx);
            }
            Err(err) => notify(window, cx, NoticeLevel::Error, format!("Could not open a window: {err:#}")),
        }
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
                "Flock is still loading"
            } else {
                "Flock can't start yet: sign in or add an API key in Settings > Providers"
            };
            notify(window, cx, NoticeLevel::Info, text);
        }
        flock
    }

    /// Ctrl+Shift+A: a new Flock session.
    fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_flock(None, window, cx);
    }

    /// The palette's "Chat history": over the focused agent block, else the
    /// first one, else a new Flock block.
    fn show_chat_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        self.enter_code(window, cx);
        let dock = self.dock_area.read(cx);
        let focused = self
            .focused_block
            .and_then(|node| self.blocks.iter().find(|block| block.node == node))
            .and_then(|block| dock.panel(block.active))
            .and_then(|panel| panel.view().downcast::<AgentPanel>().ok());
        let panel = match focused.or_else(|| self.panels_of::<AgentPanel>(cx).into_iter().next()) {
            Some(panel) => {
                self.focus_panel(PanelId::from(panel.entity_id()), window, cx);
                panel
            }
            None => {
                let root = self.root(cx);
                let deps = self.deps();
                let panel = cx.new(|cx| AgentPanel::restore(deps, root, Reopen::Nothing, window, cx));
                self.add_to_center(panel_handle(panel.clone()), window, cx);
                panel
            }
        };
        panel.update(cx, |panel, cx| panel.show_history(window, cx));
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
    fn address_review(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(flock) = self.startable_flock(window, cx) else {
            return;
        };
        let root: PathBuf = self.project.read(cx).git_root().map_or_else(|| self.root(cx), Into::into);
        notify(window, cx, NoticeLevel::Info, format!("Getting #{number} ready for Flock\u{2026}"));
        let work = cx.background_executor().spawn({
            let root = root.clone();
            async move { crate::pr_flock::run::prepare(&root, number) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = work.await;
            let _ = this.update_in(cx, |this, window, cx| match prepared {
                Ok(prepared) => {
                    let (tree, brief) = (prepared.tree.clone(), prepared.brief.clone());
                    let prompt = crate::pr_flock::jobs::prompt(&prepared.pr);
                    let session = AgentStore::global(cx).update(cx, |store, cx| store.start(&flock, tree, cx));
                    session.update(cx, |session, cx| session.rename(format!("Address review on #{number}").into(), cx));
                    crate::pr_flock::run::ReviewRun::register(root, prepared, &session, cx);
                    session.update(cx, |session, cx| session.prompt(prompt, vec![dove_agents::Attachment::from_path(brief)], cx));
                    this.open_session(session, window, cx);
                }
                Err(err) => notify(window, cx, NoticeLevel::Error, format!("Can't ask Flock about #{number}: {err:#}")),
            });
        })
        .detach();
    }

    fn settings_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = Settings::load();
        self.settings.apply_motion(cx);
        if !self.settings.nest_enabled && self.nest.read(cx).is_visible() {
            self.nest_held = false;
            self.nest.update(cx, |nest, cx| nest.hide(cx));
        }
        if !self.settings.folder_popovers && self.path_popover.is_some() {
            self.close_transient(window, cx);
        }
        // Theme switches change chip badge colours.
        self.rebuild_chips(cx);
        cx.notify();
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
                    NestKind::Build => (
                        home_relative(project.root()),
                        build::is_running(cx).then(|| (SharedString::new_static("building"), t.accent)),
                    ),
                    NestKind::Problems => {
                        let (errors, warnings) = problems::counts(cx);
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
                    NestKind::Agent => {
                        let session = self.session_of_panel(block.active, cx);
                        match session {
                            Some(session) => {
                                let session = session.read(cx);
                                (
                                    home_relative(session.cwd()),
                                    Some((
                                        SharedString::new_static(activity_label(session)),
                                        session_color(session, &t),
                                    )),
                                )
                            }
                            None => (home_relative(project.root()), None),
                        }
                    }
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

    /// Ctrl+Tab. Held (hold mode): the first press shows the nest on the next
    /// block, further presses step on, and releasing Ctrl opens the
    /// selection. Toggle mode, or from the palette: show or hide it.
    fn nest_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings.nest_enabled
            || self.settings_sheet.read(cx).is_visible()
            || self.agents_manager.read(cx).is_visible()
            || self.flow_editor.read(cx).is_visible()
        {
            return;
        }
        let visible = self.nest.read(cx).is_visible();
        let held = self.settings.nest_opens_as == NestMode::Hold && window.modifiers().control;
        if held {
            self.nest_held = true;
            if !visible {
                self.show_nest(window, cx);
            }
            self.nest.update(cx, |nest, cx| nest.select_next(cx));
        } else if visible {
            self.nest_held = false;
            self.nest.update(cx, |nest, cx| nest.hide(cx));
            self.refocus(window, cx);
        } else {
            self.show_nest(window, cx);
        }
    }

    fn show_nest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        self.palette.update(cx, |palette, cx| palette.close(window, cx));
        let cards = self.nest_cards(cx);
        let name = self.project.read(cx).name();
        self.nest.update(cx, |nest, cx| {
            nest.set_workspace(name, cx);
            nest.set_cards(cards, cx);
            nest.show(window, cx);
        });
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

    fn panels_of<T: 'static>(&self, cx: &App) -> Vec<Entity<T>> {
        self.all_panels(cx)
            .into_iter()
            .filter_map(|panel| panel.view().downcast::<T>().ok())
            .collect()
    }

    fn focused_panel(&self, window: &Window, cx: &App) -> Option<Arc<dyn BasePanelView>> {
        self.all_panels(cx)
            .into_iter()
            .find(|panel| panel.focus_handle(cx).contains_focused(window, cx))
    }

    /// Whether the panel entity `id` is still somewhere in the dock.
    fn in_dock(&self, id: Option<EntityId>, cx: &App) -> bool {
        id.is_some_and(|id| self.locate(PanelId::from(id), cx).is_some())
    }

    /// Where a panel lives: its region and its tab group.
    fn locate(&self, panel: PanelId, cx: &App) -> Option<(DockPlacement, NodeId)> {
        let dock = self.dock_area.read(cx);
        BAR_ORDER.into_iter().find_map(|placement| {
            dock.layout(placement)
                .and_then(|tree| tree.find_panel_node(panel))
                .map(|node| (placement, node))
        })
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
        // Seeds a dock the panel creates; one already there keeps its size.
        let size = self.dock_start_size(placement, window, cx);
        let focus = panel.focus_handle(cx);
        self.dock_area.update(cx, |dock, cx| {
            dock.add_panel_view(panel, placement, size, window, cx);
            if let Some(target) = target {
                dock.move_panel(id, target, window, cx);
            }
            if placement != DockPlacement::Center {
                dock.set_dock_collapsible(placement, true, window, cx);
                if !dock.is_dock_open(placement) {
                    dock.toggle_dock(placement, window, cx);
                }
            }
            dock.select_panel(id, window, cx);
        });
        focus.focus(window, cx);
    }

    /// Take `panel` out of the view holding it. A tool view left without
    /// panes closes; the code view may be left empty.
    pub fn remove_panel<P: gpui_kit::component::dock::Panel>(
        &mut self,
        panel: Entity<P>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remove_panel_id(PanelId::from(panel.entity_id()), window, cx);
    }

    /// [`Self::remove_panel`] by id, for any kind of pane: out of whichever
    /// view and dock hold it, with any side dock it leaves empty, however
    /// alone it was there. Nothing takes its place.
    pub(crate) fn remove_panel_id(&mut self, panel: PanelId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self
            .views
            .find(|slot| slot.dock.read(cx).panel(panel).is_some())
        else {
            return;
        };
        let Some(dock) = self.views.get(kind).map(|slot| slot.dock.clone()) else {
            return;
        };
        dock.update(cx, |dock, cx| remove_from_dock(dock, panel, window, cx));
        if views::emptied(kind, panels_in(dock.read(cx)).len()) == Emptied::Close {
            self.close_view(kind, window, cx);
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
        self.refresh_crumbs(cx);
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

    /// Open `path` in the centre of the code view, or focus it if it is
    /// already open. From a tool view, Code shows first.
    pub fn open_file(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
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
            .map(|(_, node)| InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            });
        self.open_new_file(path, target, window, cx);
    }

    /// Open `path` in a new split right of the current file (or focus it
    /// where it is already open).
    pub(crate) fn open_file_split(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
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
            .map(|(_, node)| InsertTarget::Split {
                node,
                placement: Placement::Right,
                size: None,
            });
        self.open_new_file(path, target, window, cx);
    }

    fn open_new_file(
        &mut self,
        path: PathBuf,
        target: Option<InsertTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.new(|cx| FilePanel::new(self.deps(), path.clone(), false, window, cx));
        let id = PanelId::from(panel.entity_id());
        self.add_panel(panel_handle(panel.clone()), DockPlacement::Center, target, window, cx);
        self.set_active_file(&panel, cx);

        // The welcome screen gives way to the first file.
        for welcome in self.panels_of::<WelcomePanel>(cx) {
            if PanelId::from(welcome.entity_id()) != id {
                self.dock_area
                    .update(cx, |dock, cx| dock.remove_panel(welcome, window, cx));
            }
        }
        self.reveal_in_explorer(&path, cx);
        // The disassembly's colour bands, if this is its function's source.
        crate::panes::disasm::relink_later(cx);
    }

    fn reveal_in_explorer(&self, path: &Path, cx: &mut Context<Self>) {
        for explorer in self.panels_of::<ExplorerPanel>(cx) {
            explorer.update(cx, |explorer, cx| explorer.reveal(path, cx));
        }
    }

    /// Dock the files block on the left (if it is not there yet), showing
    /// `path` (a folder, or a file: a file pane's Reveal in Files) selected
    /// in it.
    pub(crate) fn pin_files(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        match self.panels_of::<ExplorerPanel>(cx).into_iter().next() {
            Some(explorer) => self.focus_panel(PanelId::from(explorer.entity_id()), window, cx),
            None => {
                let explorer = cx.new(|cx| ExplorerPanel::new(self.deps(), window, cx));
                self.add_panel(panel_handle(explorer), DockPlacement::Left, None, window, cx);
            }
        }
        self.reveal_in_explorer(path, cx);
    }

    fn new_terminal_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> Entity<TerminalPanel> {
        let cwd = self.root(cx);
        cx.new(|cx| TerminalPanel::new(self.deps(), cwd, window, cx))
    }

    /// Open a terminal tab in the bottom dock.
    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.root(cx);
        self.new_terminal_in(cwd, window, cx);
    }

    /// Open a terminal tab in `cwd`, in the code view's bottom dock: a file
    /// pane's Open in terminal here, Run's terminal, a Flow card's command.
    pub fn new_terminal_in(
        &mut self,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPanel> {
        self.enter_code(window, cx);
        let terminal = cx.new(|cx| TerminalPanel::new(self.deps(), cwd, window, cx));
        let target = self
            .active_terminal
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|terminal| self.locate(PanelId::from(terminal.entity_id()), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Bottom)
            .map(|(_, node)| InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            });
        self.active_terminal = Some(terminal.downgrade());
        self.add_panel(panel_handle(terminal.clone()), DockPlacement::Bottom, target, window, cx);
        terminal
    }

    /// A terminal tab in the code view's bottom dock showing an agent's
    /// service, when the service runs in this workspace's folder.
    fn open_service(
        &mut self,
        feed: dove_agent::tools::service::ServiceFeed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blank {
            return;
        }
        let root = self.root(cx);
        if !(feed.cwd().starts_with(&root) || same_path(feed.cwd(), &root)) {
            return;
        }
        let terminal = cx.new(|cx| TerminalPanel::service(self.deps(), feed, cx));
        let target = self
            .active_terminal
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|terminal| self.locate(PanelId::from(terminal.entity_id()), cx))
            .filter(|(placement, _)| *placement == DockPlacement::Bottom)
            .map(|(_, node)| InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            });
        // The user may be typing to the agent: the tab shows, focus stays.
        let focused = window.focused(cx);
        self.add_panel(panel_handle(terminal), DockPlacement::Bottom, target, window, cx);
        if let Some(focused) = focused {
            focused.focus(window, cx);
        }
    }

    /// Show the terminal tab of the agent service with process id `pid`,
    /// opening it again when it was closed.
    pub(crate) fn show_service(&mut self, pid: u32, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .panels_of::<TerminalPanel>(cx)
            .into_iter()
            .find(|terminal| terminal.read(cx).service_pid() == Some(pid));
        if let Some(terminal) = shown {
            self.enter_code(window, cx);
            self.focus_panel(PanelId::from(terminal.entity_id()), window, cx);
            return;
        }
        let feed = crate::tool_watch::service_tabs(cx).read(cx).find(pid);
        if let Some(feed) = feed {
            self.enter_code(window, cx);
            self.open_service(feed, window, cx);
        }
    }

    /// Open a terminal tab in the same group as the panel `beside`.
    pub fn new_terminal_tab_beside(&mut self, beside: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some((placement, node)) = self.locate(PanelId::from(beside), cx) else {
            self.new_terminal(window, cx);
            return;
        };
        let terminal = self.new_terminal_panel(window, cx);
        self.active_terminal = Some(terminal.downgrade());
        self.add_panel(
            panel_handle(terminal),
            placement,
            Some(InsertTarget::Tabs {
                node,
                ix: None,
                activate: true,
            }),
            window,
            cx,
        );
    }

    /// Split the focused pane with a new terminal.
    fn split(&mut self, side: Placement, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self
            .focused_panel(window, cx)
            .map(|panel| panel.panel_id(cx))
            .or_else(|| {
                self.active_file
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .map(|file| PanelId::from(file.entity_id()))
            });
        self.split_beside(anchor, side, window, cx);
    }

    /// Split the block holding `anchor` with a new terminal.
    fn split_beside(&mut self, anchor: Option<PanelId>, side: Placement, window: &mut Window, cx: &mut Context<Self>) {
        let located = anchor.and_then(|anchor| self.locate(anchor, cx));
        let terminal = self.new_terminal_panel(window, cx);
        self.active_terminal = Some(terminal.downgrade());
        match located {
            Some((placement, node)) => self.add_panel(
                panel_handle(terminal),
                placement,
                Some(InsertTarget::Split {
                    node,
                    placement: side,
                    size: None,
                }),
                window,
                cx,
            ),
            None => self.add_panel(panel_handle(terminal), DockPlacement::Center, None, window, cx),
        }
    }

    /// Ctrl+B. From a tool view it shows the code view's explorer rather
    /// than taking it away.
    fn toggle_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from_view = self.enter_code(window, cx);
        if let Some(explorer) = self.panels_of::<ExplorerPanel>(cx).into_iter().next() {
            let id = PanelId::from(explorer.entity_id());
            let hidden = self
                .locate(id, cx)
                .is_some_and(|(placement, _)| {
                    placement != DockPlacement::Center && !self.dock_area.read(cx).is_dock_open(placement)
                });
            if hidden || from_view {
                self.focus_panel(id, window, cx);
            } else {
                self.remove_panel(explorer, window, cx);
            }
        } else {
            let explorer = cx.new(|cx| ExplorerPanel::new(self.deps(), window, cx));
            self.add_panel(panel_handle(explorer), DockPlacement::Left, None, window, cx);
        }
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

    /// Show or hide the dock at `side`; with nothing in it, open what
    /// belongs there (the explorer on the left, the git panel on the right).
    fn toggle_side(&mut self, side: DockPlacement, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        if !self.dock_area.read(cx).is_empty(side, cx) {
            self.dock_area.update(cx, |dock, cx| dock.toggle_dock(side, window, cx));
        } else if side == DockPlacement::Left {
            self.toggle_explorer(window, cx);
        } else if self.panels_of::<GitPanel>(cx).is_empty() {
            let git = cx.new(|cx| GitPanel::new(self.deps(), window, cx));
            self.add_panel(panel_handle(git), side, None, window, cx);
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
            let target = InsertTarget::Split {
                node,
                placement: Placement::Right,
                size: Some(width),
            };
            this.add_panel(panel_handle(card), placement, Some(target), window, cx);
            // The board keeps focus; the card pane only shows.
            if let Some(focus) = focus {
                focus.focus(window, cx);
            }
        });
    }

    /// The Git view (frame 12326): the history, its changes beside it and
    /// the stack under those.
    fn open_git_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.views.is_open(ViewKind::Git) {
            let gap = tokens(cx).pane_gap;
            let history = cx.new(|cx| git_graph::HistoryPanel::new(self.deps(), window, cx));
            let changes = cx.new(|cx| git_graph::ChangesPanel::new(self.deps(), window, cx));
            let stack = cx.new(|cx| git_graph::StackPanel::new(self.deps(), window, cx));
            let primary = PanelId::from(history.entity_id());
            let layout = DockLayout::h_split()
                .child(DockLayout::tabs().panel_view(panel_handle(history), cx), Some(GIT_HISTORY_WIDTH + gap))
                .child(
                    DockLayout::v_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(changes), cx),
                            Some(GIT_CHANGES_HEIGHT + gap),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(stack), cx),
                            Some(GIT_STACK_HEIGHT + gap),
                        ),
                    Some(GIT_SIDE_WIDTH + gap),
                );
            self.build_view(ViewKind::Git, layout, primary, None, window, cx);
        }
        self.show_view(ViewKind::Git, window, cx);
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
                .child(
                    DockLayout::tabs().panel_view(panel_handle(profile), cx),
                    Some(PROFILER_PROFILE_HEIGHT + gap),
                )
                .child(
                    DockLayout::h_split()
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(top), cx),
                            Some(PROFILER_TOP_WIDTH + gap),
                        )
                        .child(
                            DockLayout::tabs().panel_view(panel_handle(source), cx),
                            Some(PROFILER_SOURCE_WIDTH + gap),
                        ),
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
                    self.dock_area
                        .update(cx, |dock, cx| dock.toggle_dock(placement, window, cx));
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
            .map(|(_, node)| InsertTarget::Split {
                node,
                placement: Placement::Right,
                size: None,
            });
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

    /// Show pull request `number` in the Changes pane; `review`: with the
    /// Submit review popover up once it is read.
    pub fn open_pull_request(&mut self, number: u64, review: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_changes(OpenChanges { source: crate::panes::changes_view::Source::PullRequest { number }, root: None }, window, cx);
        if review && let Some(pane) = self.panels_of::<ChangesView>(cx).into_iter().next() {
            pane.update(cx, |pane, cx| pane.open_pr_submit(window, cx));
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
        // change until there are workers, with the review the watch view
        // writes in.
        let whole = who == crate::changes::Who::Everyone && span == crate::changes::Span::Session;
        let mut pending = Some((session, who));
        let pane = self.show_pane(
            DockPlacement::Center,
            |deps, window, cx| {
                let (session, who) = pending.take().expect("the pane is built once");
                if whole { ChangesView::session(deps, session, window, cx) } else { ChangesView::agent(deps, session, who, span, window, cx) }
            },
            window,
            cx,
        );
        // A pane that was there already shows the agent's change.
        if let Some((session, who)) = pending {
            pane.update(cx, |pane, cx| if whole { pane.show_session(session, window, cx) } else { pane.show_agent(session, who, span, window, cx) });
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

    /// Run (F5): build the selected run target in the selected
    /// configuration, then run it in the run terminal once it built.
    fn run_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match build::build_for_run(self.root(cx), cx) {
            Ok(run) => {
                self.pending_run = Some(run);
                self.show_build_block(window, cx);
            }
            Err(message) => notify(window, cx, NoticeLevel::Info, message),
        }
    }

    /// The build Run started ended: when it succeeded, run the target.
    fn launch_pending_run(&mut self, event: BuildsEvent, window: &mut Window, cx: &mut Context<Self>) {
        let BuildsEvent::Finished { run, success, .. } = event;
        if self.pending_run != Some(run) {
            return;
        }
        self.pending_run = None;
        if !success {
            return;
        }
        match build::run_command(cx) {
            Ok(command) => self.run_in_terminal(&command, window, cx),
            Err(message) => notify(window, cx, NoticeLevel::Error, message),
        }
    }

    /// Type `command` into the run terminal: the one Run opened before
    /// (focused, with whatever still runs in it interrupted), else a new
    /// terminal tab in the command's folder.
    fn run_in_terminal(&mut self, command: &RunCommand, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_code(window, cx);
        let open = self
            .run_terminal
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .filter(|terminal| self.locate(PanelId::from(terminal.entity_id()), cx).is_some());
        let (terminal, interrupt) = match open {
            Some(terminal) => {
                self.focus_panel(PanelId::from(terminal.entity_id()), window, cx);
                (terminal, true)
            }
            None => {
                let terminal = self.new_terminal_in(command.cwd.clone(), window, cx);
                self.run_terminal = Some(terminal.downgrade());
                (terminal, false)
            }
        };
        let Some(view) = terminal.read(cx).terminal().cloned() else {
            return;
        };
        let view = view.read(cx);
        let cwd = view.working_directory().cloned().unwrap_or_else(|| command.cwd.clone());
        let mut line = shell_line(&view.shell_name(), command, &cwd);
        if interrupt {
            line.insert(0, '\u{3}');
        }
        view.write(line.into_bytes());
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
    /// chat step's Run in terminal.
    pub(crate) fn type_unrun_in_new_terminal(&mut self, cwd: PathBuf, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = self.new_terminal_in(cwd, window, cx);
        if let Some(view) = terminal.read(cx).terminal().cloned() {
            view.read(cx).write(tool_output::typed_command(command).into_bytes());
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
    fn show_tests(&mut self, keep_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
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
    pub fn debug_test(
        &mut self,
        command: Result<dove_tests::Command, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let run = RunCommand {
            program: command.program,
            args: command.args,
            cwd: command.cwd.clone(),
        };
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
        self.launch_pending_run(event, window, cx);
        // Another project's build (crate::projects) isn't this one's to show.
        if !build::run_status(cx).is_some_and(|run| same_path(&run.root, &self.root(cx))) {
            return;
        }
        let BuildsEvent::Finished {
            run,
            success,
            diagnostics,
        } = event;
        if success
            || diagnostics == 0
            || !self.settings.open_problems_on_failure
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
        let target = problems::store(cx)
            .read(cx)
            .next(from.as_ref().map(|(path, (line, col))| (path.as_path(), *line, *col)), forward);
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
                self.dock_area
                    .update(cx, |dock, cx| dock.toggle_dock(DockPlacement::Bottom, window, cx));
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
        let file = self
            .active_file
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .filter(|file| file.read(cx).is_markdown());
        match file {
            Some(file) => {
                let id = PanelId::from(file.entity_id());
                self.dock_area
                    .update(cx, |dock, cx| dock.select_panel(id, window, cx));
                file.update(cx, |file, cx| file.show_rendered(window, cx));
            }
            None => notify(
                window,
                cx,
                NoticeLevel::Info,
                "Open a markdown file to preview it",
            ),
        }
    }

    fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open folder".into()),
        });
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
        let mut stored = Settings::load();
        stored.last_folder = Some(root);
        if let Err(err) = stored.save() {
            log::warn!("could not save settings: {err:#}");
        }
        self.active_file = None;
        self.history = History::default();
        self.active_terminal = None;
        self.focused_block = None;
        self.recent.clear();
        self.last_saved = None;
        self.restore_layout(window, cx);
        cx.notify();
    }

    fn select_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(id) = ThemeId::from_name(name) else {
            return;
        };
        theme::apply(id, cx);
        win_icon::set_light(id == ThemeId::Ivory);
        let mut stored = Settings::load();
        stored.theme = Some(id.name().to_string());
        if let Err(err) = stored.save() {
            log::warn!("could not save settings: {err:#}");
        }
        self.rebuild_chips(cx);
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

    fn open_palette(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        self.close_transient(window, cx);
        let shell = self
            .active_terminal
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|terminal| terminal.read(cx).shell_name(cx))
            .map(|shell| format!("{shell} in {}", home_relative(&self.root(cx))))
            .unwrap_or_else(|| format!("in {}", home_relative(&self.root(cx))));
        let nest = self.settings.nest_enabled;
        let (files, root) = {
            let project = self.project.read(cx);
            (project.files().clone(), project.root().to_path_buf())
        };
        // Flock works in a project's folder: with none open, no Ask row.
        let ask_agent = AgentStore::read_global(cx)
            .startable()
            .filter(|_| !self.blank)
            .map(|info| SharedString::from(info.name.clone()));
        let project = !self.blank;
        // The Symbols tab lists the file that is (or was last) in front.
        let symbol_doc = self.active_file().and_then(|file| file.read(cx).language_server());
        self.palette.update(cx, |palette, cx| {
            palette.open(mode, &shell, nest, project, ask_agent, symbol_doc, files, root, window, cx)
        });
    }

    fn top_strip_info(&self, cx: &App) -> TopStripInfo {
        let project = self.project.read(cx);
        // No project: no path, no run controls, no split buttons; the bell
        // stays.
        if self.blank {
            return TopStripInfo {
                crumbs: Vec::new(),
                notices: project.notices().to_vec(),
                unread: project.unread(),
                on_bell: self.on_bell.clone(),
                on_clear: self.on_clear.clone(),
                on_crumb: self.on_crumb.clone(),
                layout_buttons: false,
                right: Vec::new(),
            };
        }
        let (crumbs, mut right, mut layout_buttons) = match self.views.current() {
            ViewKind::Code => {
                let selected = self.path_popover.as_ref().map(|popover| popover.dir.as_path());
                let crumbs = self
                    .crumbs
                    .iter()
                    .map(|crumb| Crumb {
                        selected: crumb.is_dir && selected == Some(crumb.path.as_path()),
                        ..crumb.clone()
                    })
                    .collect();
                let mut right = top_strip::run_controls(
                    build::run_labels(cx).as_deref(),
                    build::has_build_system(cx),
                    crate::panes::debug::top_strip_state(cx),
                    &tokens(cx),
                );
                // The run controls stand in for the split buttons, as in
                // the frames.
                let layout_buttons = right.is_empty();
                // Watch mode's runners ("cargo test · go test · ctest"), first.
                if let Some(pill) = test_panes::watch_pill(&tokens(cx), cx) {
                    right.insert(0, pill);
                }
                (crumbs, right, layout_buttons)
            }
            // A tool view: "project › Git" and the view's own controls (the
            // Git view's stack chip), no split buttons (frames 12326, 9791,
            // 12720, 16520).
            kind => {
                let right = match kind {
                    ViewKind::Git => git_graph::stack::stack_chip(&self.project, cx).into_iter().collect(),
                    _ => Vec::new(),
                };
                (self.view_crumbs(kind, cx), right, false)
            }
        };
        // While a Live Share session is on, its pill, before the host's.
        if let Some(pill) = crate::live_share::pill(cx) {
            right.push(pill);
        }
        // On a remote host, the host switcher pill sits before the bell and
        // stands in for the split buttons (frame 13047).
        if let Some(pill) = crate::remote::host_pill(project.root(), cx) {
            right.push(pill);
            layout_buttons = false;
        }
        TopStripInfo {
            crumbs,
            notices: project.notices().to_vec(),
            unread: project.unread(),
            on_bell: self.on_bell.clone(),
            on_clear: self.on_clear.clone(),
            on_crumb: self.on_crumb.clone(),
            layout_buttons,
            right,
        }
    }

    /// A tool view's breadcrumb: the project (a button back to Code), then
    /// what the view's frame names: "kestrel › Git", "kestrel › Flow ›
    /// sprint 14", "orders › Profile › cpu-30s.pb.gz", "kestrel ›
    /// feat/144-bench › orchestrator".
    fn view_crumbs(&self, kind: ViewKind, cx: &App) -> Vec<Crumb> {
        let project = self.project.read(cx);
        let root = project.root();
        // The host (on a remote one) and the project.
        let mut crumbs = crumbs_for(root, None);
        let mut push = |label: SharedString| {
            crumbs.push(Crumb {
                label,
                path: root.to_path_buf(),
                is_dir: false,
                selected: false,
            })
        };
        if kind == ViewKind::Orchestration
            && let Some(git) = project.git()
        {
            push(git.branch.name.clone().into());
        }
        if let Some(label) = kind.crumb() {
            push(label.into());
        }
        match kind {
            ViewKind::Flow => {
                if let Some(sprint) = crate::panes::flow::sprint(&self.project, cx) {
                    push(sprint.into());
                }
            }
            ViewKind::Profiler => {
                if let Some(file) = crate::panes::profiler::loaded_file(cx) {
                    push(file.into());
                }
            }
            ViewKind::Watch => {
                let watched = self.views.get(ViewKind::Watch).and_then(|slot| slot.session.as_ref()?.upgrade());
                if let Some(session) = watched {
                    push(session.read(cx).title());
                }
            }
            _ => {}
        }
        crumbs
    }
}

/// How dove opens a window of `size`, centred: its own title bar (with
/// macOS's window buttons centred in the top strip), and the
/// blurred desktop behind the translucent `window_bg` the window paints when
/// the material is Glass or Clear (opaque for Solid, and for any `material`
/// on Windows 10 or under the lean look, `crate::lean::material`).
pub fn window_options(size: Size<Pixels>, material: Material, cx: &App) -> WindowOptions {
    let material = crate::lean::material(material, cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        window_min_size: Some(gpui_kit::size(px(720.), px(480.))),
        app_id: Some("dove".into()),
        window_background: if material.is_translucent() {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        },
        titlebar: Some(TitlebarOptions {
            traffic_light_position: Some(top_strip::TRAFFIC_LIGHTS),
            ..TitleBar::title_bar_options()
        }),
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
            let separator = if cfg!(windows) { '\\' } else { '/' };
            format!(".{separator}{}", relative.to_string_lossy())
        }
        _ => command.program.to_string_lossy().into_owned(),
    };
    // sh and its kin (Git Bash, MSYS) take `/` on Windows too.
    let program = if posix { program.replace('\\', "/") } else { program };
    let quote = |text: &str| -> String {
        let plain = !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./:=+,@%".contains(c) || (c == '\\' && !posix));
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

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Flock's `screenshot` tool captures this window.
        AgentStore::read_global(cx).capture_target().set_window(window);
        // Chips follow focus; check only when focus actually moved.
        let focused = window.focused(cx);
        if focused != self.last_focus {
            self.last_focus = focused;
            if self.note_focus(window, cx) {
                self.rebuild_chips(cx);
            }
        }
        let t = tokens(cx);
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
            .children(
                fade.as_ref()
                    .and_then(|(progress, from)| Some(view_layer(from.clone()?, 1. - progress))),
            )
            .child(view_layer(self.dock_area.clone(), fade.as_ref().map_or(1., |(progress, _)| *progress)));
        // No project open: the window's colour and one quiet line, like the
        // empty layout's.
        let canvas: AnyElement = if self.blank {
            div()
                .id("dove-no-project")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(div().text_size(t.row_size).text_color(t.text_muted).child(NO_PROJECT))
                .into_any_element()
        } else {
            view_layers.into_any_element()
        };

        let flight_bar = {
            let palette = self.palette.read(cx);
            let on_chip = self.weak.clone();
            let on_input = self.weak.clone();
            let bar = FlightBar::new(self.chips.clone())
                .labels(self.settings.dock_labels)
                .pressed(self.dock_menu.as_ref().map(|menu| menu.chip))
                .input(
                    palette
                        .is_open()
                        .then(|| palette.input_element())
                        .or_else(|| crate::projects::bar_input(window, cx)),
                )
                // Agents run in a project: none open, no stack.
                .agents((!self.blank).then(|| self.agent_stack.clone().into_any_element()))
                .on_chip(move |id, click, bounds, window, cx| {
                    let _ = on_chip.update(cx, |this, cx| this.chip_clicked(id, click, bounds, window, cx));
                })
                .on_input(move |window, cx| {
                    let _ = on_input.update(cx, |this, cx| this.open_palette(PaletteMode::All, window, cx));
                });
            // Only an open menu follows its chip.
            if self.dock_menu.is_some() {
                let on_layout = self.weak.clone();
                bar.on_chip_layout(move |id, bounds, _, cx| {
                    let _ = on_layout.update(cx, |this, cx| this.chip_laid_out(id, bounds, cx));
                })
            } else {
                bar
            }
        };
        let bar_top = t.dock_bar_bottom + t.dock_bar_height;

        div()
            .id("dove-workspace")
            .key_context("DoveWorkspace")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(t.window_bg)
            .text_color(t.text)
            .font_family(t.ui_font.clone())
            // The designs use the font's own line height (~1.21 for Inter), not GPUI's 1.618.
            .line_height(relative(1.21))
            .capture_any_mouse_down(cx.listener(Self::capture_double_click))
            // Bubbles here only when the focused pane had no use for it.
            .on_key_down(cx.listener(Self::escape_view))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                // Hold mode: letting go of Ctrl opens the selected block.
                if this.nest_held && !event.modifiers.control {
                    this.nest_held = false;
                    this.nest.update(cx, |nest, cx| {
                        if nest.is_visible() {
                            nest.commit(cx);
                        }
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| {
                this.open_palette(PaletteMode::All, window, cx)
            }))
            .on_action(cx.listener(|this, _: &CommandList, window, cx| {
                this.open_palette(PaletteMode::Commands, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FileFinder, window, cx| {
                this.open_palette(PaletteMode::Files, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToSymbol, window, cx| {
                this.open_palette(PaletteMode::Symbols, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToProjectSymbol, window, cx| {
                this.open_palette(PaletteMode::ProjectSymbols, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(SettingsPage::Appearance, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenMcpSettings, window, cx| {
                this.open_settings(SettingsPage::Mcp, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenGuardsSettings, window, cx| {
                this.open_settings(SettingsPage::Guards, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenToolchainsSettings, window, cx| {
                this.open_settings(SettingsPage::Toolchains, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowFirstRun, window, cx| {
                this.close_overlays(window, cx);
                let focus = this.focus_handle.clone();
                this.first_run.update(cx, |first_run, cx| first_run.show(focus, window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenFolder, window, cx| this.open_folder(window, cx)))
            .on_action(cx.listener(|this, action: &SelectTheme, _, cx| this.select_theme(&action.0, cx)))
            // Everything else works in a project: with none open these
            // aren't handled (the palette lists them disabled).
            .when(!self.blank, |el| el
            .on_action(cx.listener(|this, _: &NestOverview, window, cx| this.nest_overview(window, cx)))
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
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split(Placement::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split(Placement::Bottom, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleExplorer, window, cx| this.toggle_explorer(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleGitPanel, window, cx| this.toggle_git_panel(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleLeftDock, window, cx| this.toggle_side(DockPlacement::Left, window, cx)))
            .on_action(cx.listener(|this, _: &ToggleRightDock, window, cx| this.toggle_side(DockPlacement::Right, window, cx)))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| this.go(true, window, cx)))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| this.go(false, window, cx)))
            .on_action(cx.listener(|this, _: &OpenFlowBoard, window, cx| this.toggle_view(ViewKind::Flow, window, cx)))
            .on_action(cx.listener(|this, _: &OpenGitGraph, window, cx| this.toggle_view(ViewKind::Git, window, cx)))
            .on_action(cx.listener(|this, open: &OpenChanges, window, cx| this.open_changes(open.clone(), window, cx)))
            .on_action(cx.listener(|this, _: &OpenPullRequests, window, cx| this.show_pull_requests(window, cx)))
            .on_action(cx.listener(|this, open: &crate::github::OpenPullRequest, window, cx| this.open_pull_request(open.number, open.review, window, cx)))
            .on_action(cx.listener(|this, _: &ShowCodeView, window, cx| {
                if !this.enter_code(window, cx) {
                    this.refocus(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminalDock, window, cx| {
                this.toggle_terminal_dock(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenMarkdownPreview, window, cx| {
                this.open_markdown_preview(window, cx)
            }))
            .on_action(|_: &crate::remote::SwitchHost, window, cx| crate::remote::toggle_switcher(window, cx))
            .on_action(cx.listener(|this, _: &ResetLayout, window, cx| this.reset_view(window, cx)))
            .on_action(cx.listener(|this, _: &CommitStaged, window, cx| this.commit_staged(window, cx)))
            .on_action(cx.listener(|this, _: &NewAgent, window, cx| this.new_agent(window, cx)))
            .on_action(cx.listener(|this, _: &ShowChatHistory, window, cx| this.show_chat_history(window, cx)))
            .on_action(cx.listener(|this, _: &ShowAgents, window, cx| this.toggle_agents_popover(window, cx)))
            .on_action(cx.listener(|this, _: &OrchestrationView, window, cx| {
                this.toggle_view(ViewKind::Orchestration, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenAgentsManager, window, cx| {
                this.show_agents_manager(window, cx)
            }))
            .on_action(cx.listener(|this, _: &EditFlockFlow, window, cx| this.edit_flock_flow(window, cx)))
            .on_action(cx.listener(|this, _: &crate::github::NewPullRequest, window, cx| this.new_pull_request(window, cx)))
            .on_action(cx.listener(|this, action: &crate::github::AskFlock, window, cx| {
                this.address_review(action.number, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| {
                // Reached only when no file pane has focus: save the last active one.
                if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                    file.update(cx, |file, cx| file.save(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &CloseFile, window, cx| {
                if let Some(file) = this.active_file.as_ref().and_then(WeakEntity::upgrade) {
                    file.update(cx, |file, cx| file.close(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &BuildProject, window, cx| this.run_job(Job::Build, window, cx)))
            .on_action(cx.listener(|this, _: &CheckProject, window, cx| this.run_job(Job::Check, window, cx)))
            .on_action(cx.listener(|this, _: &TestProject, window, cx| this.run_tests(TestRequest::All, window, cx)))
            .on_action(cx.listener(|this, _: &RerunFailedTests, window, cx| {
                this.run_tests(TestRequest::Failed, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ShowTests, window, cx| this.show_tests(false, window, cx)))
            .on_action(cx.listener(|this, _: &RunProject, window, cx| this.run_project(window, cx)))
            .on_action(cx.listener(|this, _: &ShowProfiler, window, cx| {
                this.toggle_view(ViewKind::Profiler, window, cx)
            }))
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
            .on_action(cx.listener(|this, _: &PreviousProblem, window, cx| this.next_problem(false, window, cx))))
            .child(
                v_flex()
                    .size_full()
                    .child(TopStrip::new(self.top_strip_info(cx)).leading(crate::projects::strip_pills(window, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .px(t.pane_gap / 2.)
                            // Room for the floating bar, so it never covers a pane.
                            .pb(bar_top + t.pane_gap)
                            .child(canvas),
                    ),
            )
            // Agents' live browsers float over the panes, under the bar and sheets.
            .children(crate::browser_live::overlay(t.top_strip_height, bar_top + t.pane_gap, cx))
            // The Projects sheet's scrim, under the flight bar.
            .children(crate::projects::overlays(true, window, cx))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(t.dock_bar_bottom)
                    .flex()
                    .justify_center()
                    .child(flight_bar),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(bar_top + SHEET_GAP)
                    .flex()
                    .justify_center()
                    .child(self.palette.clone()),
            )
            .children(self.dock_menu.as_ref().map(|menu| menu.entity.clone()))
            .children(self.path_popover.as_ref().map(|popover| popover.entity.clone()))
            .children(self.agents_popover.as_ref().map(|popover| popover.entity.clone()))
            .children(crate::remote::overlay(cx))
            .children(crate::live_share::overlay(cx))
            .children(crate::projects::overlays(false, window, cx))
            .child(self.nest.clone())
            .child(self.first_run.clone())
            .child(self.settings_sheet.clone())
            .child(self.agents_manager.clone())
            .child(self.flow_editor.clone())
    }
}

#[cfg(automation)]
impl Workspace {
    /// The folder, dock blocks, active file and open overlays, for the
    /// automation harness's `state` (src/automation).
    pub(crate) fn automation_state(&self, cx: &App) -> serde_json::Value {
        let blocks: Vec<_> = self
            .chips
            .iter()
            .map(|chip| serde_json::json!({ "label": chip.label.as_ref(), "focused": chip.active }))
            .collect();
        serde_json::json!({
            // `null` while no project is open (the empty window).
            "root": (!self.blank).then(|| self.project.read(cx).root()),
            // The shown view ("code", "git", "flow", "profiler",
            // "orchestration") and the tool views open behind it.
            "view": self.views.current().name(),
            "open_views": self.views.iter().map(|(kind, _)| kind.name()).collect::<Vec<_>>(),
            "blocks": blocks,
            "active_file": self.active_file.as_ref().and_then(WeakEntity::upgrade).map(|file| file.read(cx).path().to_path_buf()),
            // The files block's rows, selection and name field.
            "explorer": self.panels_of::<ExplorerPanel>(cx).first().map(|explorer| explorer.read(cx).automation_state(cx)),
            "overlays": {
                "palette": self.palette.read(cx).is_open(),
                "settings": self.settings_sheet.read(cx).is_visible(),
                "nest": self.nest.read(cx).is_visible(),
                "agents_manager": self.agents_manager.read(cx).is_visible(),
                "flow_editor": self.flow_editor.read(cx).is_visible(),
                "agents_popover": self.agents_popover.is_some(),
                "path_popover": self.path_popover.as_ref().map(|popover| popover.dir.clone()),
                "dock_menu": self.dock_menu.is_some(),
            },
            // The Flock flow editor: its graph, selection, problems, and
            // its ports' window positions (for scripted drags).
            "flowEditor": self.flow_editor.read(cx).automation_state(cx),
            "flowEditorPorts": self.flow_editor.read(cx).port_positions(cx),
            // The settings sheet's page and, on Guards, its click targets.
            "settingsSheet": self.settings_sheet.read(cx).automation_state(cx),
            // The chat's guard chips and pause buttons, by name.
            "guardChips": crate::panes::agent::guard_targets(),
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
        let gh = |program: &str| RunCommand {
            program: program.into(),
            args: vec!["auth".into(), "login".into()],
            cwd: "/work/app".into(),
        };
        let line = |shell: &str, program: &str| shell_line(shell, &gh(program), Path::new("/work/app"));
        // `&` is PowerShell's call operator: zsh and bash would start a job with it.
        assert_eq!(line("zsh", "/opt/homebrew/bin/gh"), "/opt/homebrew/bin/gh auth login\r");
        assert_eq!(line("bash", "/Apps/GitHub CLI/gh"), "'/Apps/GitHub CLI/gh' auth login\r");
        assert_eq!(
            line("pwsh", r"C:\Program Files\GitHub CLI\gh.exe"),
            "& 'C:\\Program Files\\GitHub CLI\\gh.exe' auth login\r"
        );
        assert_eq!(
            line("cmd.exe", r"C:\Program Files\GitHub CLI\gh.exe"),
            "\"C:\\Program Files\\GitHub CLI\\gh.exe\" auth login\r"
        );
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
    fn agent_chips_never_read_the_same() {
        let mut chips = vec![
            (true, SharedString::from("Flock"), Some(SharedString::from("Flock"))),
            (false, SharedString::from("Flock"), None),
            (true, SharedString::from("Fix the queue"), Some(SharedString::from("Fix the queue"))),
            (true, SharedString::from("Flock"), Some(SharedString::from("Flock"))),
            (true, SharedString::from("Flock"), Some(SharedString::from("Flock"))),
        ];
        number_alike(&mut chips);
        let labels: Vec<&str> = chips.iter().map(|(_, label, _)| label.as_ref()).collect();
        assert_eq!(labels, ["Flock", "Flock", "Fix the queue", "Flock #2", "Flock #3"]);
        assert_eq!(chips[3].2.as_deref(), Some("Flock #2"));
        assert_eq!(agent_tooltip("Flock", "Fix the queue").as_ref(), "Flock · Fix the queue");
        assert_eq!(agent_tooltip("Flock", "Flock").as_ref(), "Flock");
    }

    #[test]
    fn docks_take_a_share_of_the_window_between_their_bounds() {
        let t = theme::Tokens::dusk();
        let left = DockRule::of(DockPlacement::Left, &t).unwrap();
        let right = DockRule::of(DockPlacement::Right, &t).unwrap();
        let bottom = DockRule::of(DockPlacement::Bottom, &t).unwrap();
        assert_eq!(DockRule::of(DockPlacement::Center, &t), None);
        // The 14" MacBook of #145: 1392 × 904.
        assert!((left.size(px(1392.), None) - px(250.56)).abs() < px(0.01));
        assert!((right.size(px(1392.), None) - px(361.92)).abs() < px(0.01));
        assert!((bottom.size(px(904.), None) - px(253.12)).abs() < px(0.01));
        // Never under the minimum, never over the design size.
        assert_eq!(left.size(px(720.), None), px(200.));
        assert_eq!(right.size(px(720.), None), px(280.));
        assert_eq!(bottom.size(px(480.), None), px(160.));
        assert_eq!(left.size(px(2560.), None), px(256.));
        assert_eq!(right.size(px(2560.), None), px(400.));
        assert_eq!(bottom.size(px(1440.), None), px(300.));
        // A dragged dock keeps its share of the window, past the bounds.
        assert_eq!(left.size(px(2000.), Some(0.25)), px(500.));
        assert_eq!(left.size(px(1000.), Some(0.25)), px(250.));
        // A restored size the rule could have given follows the window.
        assert!(left.fits(px(256.)) && right.fits(px(400.)) && bottom.fits(px(300.)));
        assert!(!left.fits(px(320.)) && !right.fits(px(240.)));
    }

    #[test]
    fn the_least_recently_used_side_dock_closes_for_the_centre() {
        let side = |placement, size: f32, open, collapsed, used| SideDock {
            placement,
            size: px(size),
            open,
            collapsed,
            used,
        };
        let (left, right) = (DockPlacement::Left, DockPlacement::Right);
        // Room for both: nothing changes.
        let both = [side(left, 250., true, false, 0), side(right, 360., true, false, 0)];
        assert!(fit_sides(px(1376.), WATCH_CENTRE_FLOOR, &both).is_empty());
        // Neither used: the right, the wider, goes.
        assert_eq!(fit_sides(px(1000.), WATCH_CENTRE_FLOOR, &both), [(right, false)]);
        // The right used last: the left goes, and then the right too when
        // that is not enough.
        let used = [side(left, 200., true, false, 1), side(right, 280., true, false, 2)];
        assert_eq!(fit_sides(px(1000.), WATCH_CENTRE_FLOOR, &used), [(left, false)]);
        assert_eq!(fit_sides(px(600.), CENTRE_FLOOR, &used), [(left, false), (right, false)]);
        // The right's closing is enough on its own: the left stays.
        assert_eq!(fit_sides(px(704.), CENTRE_FLOOR, &used), [(right, false)]);
        // Growing back, the one used last returns first, each only once the
        // centre keeps its floor with it.
        let closed = [side(left, 200., false, true, 1), side(right, 280., false, true, 2)];
        assert!(fit_sides(px(600.), CENTRE_FLOOR, &closed).is_empty());
        assert_eq!(fit_sides(px(800.), CENTRE_FLOOR, &closed), [(right, true)]);
        assert_eq!(fit_sides(px(704.), CENTRE_FLOOR, &closed), [(left, true)]);
        assert_eq!(fit_sides(px(1000.), CENTRE_FLOOR, &closed), [(right, true), (left, true)]);
        // A dock the user closed stays closed.
        let theirs = [side(left, 200., false, false, 1), side(right, 280., true, false, 2)];
        assert!(fit_sides(px(1600.), CENTRE_FLOOR, &theirs).is_empty());
        // What closed at a width does not reopen at the same width.
        let after = [side(left, 200., false, true, 1), side(right, 280., true, false, 2)];
        assert!(fit_sides(px(1000.), WATCH_CENTRE_FLOOR, &after).is_empty());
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
            Empty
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
        let pane = cx.new(|cx| Pane {
            focus: cx.focus_handle(),
            asks,
        });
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
                    for placement in [
                        DockPlacement::Center,
                        DockPlacement::Center,
                        DockPlacement::Left,
                        DockPlacement::Right,
                        DockPlacement::Bottom,
                    ] {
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
            let here: Vec<&str> = text
                .lines()
                .filter_map(|line| line.trim_start().strip_prefix(pane_impl))
                .map(|rest| rest.trim_end_matches(" {"))
                .collect();
            if here.is_empty() {
                continue;
            }
            assert!(
                !text.contains(concat!("fn ", "closable(")),
                "{} overrides `closable`: every pane must close",
                path.display()
            );
            panes.extend(here);
        }
        // The panes of the code view and of the tool views.
        for name in ["FilePanel", "AgentPanel", "TerminalPanel", "DebugPanel", "WelcomePanel", "FlowPanel", "LeadPanel"] {
            assert!(panes.contains(&name), "{name} was found: {panes:?}");
        }
        assert!(panes.len() >= 27, "{panes:?}");
    }
}
