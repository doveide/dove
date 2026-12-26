//! The top bar's and the status bar's popups (frames "Top bar · Ctrl K,
//! branch and settings", "Dove IDE · Project picker open", "Status bar ·
//! popups"): the project picker, the branch menu and the settings gear's
//! popover ([`gear`]) hang under the top bar; the status bar's branch,
//! problems, agents, go to line, indentation and language popups open
//! upward from the item clicked. Ctrl K's dropdown is the palette's
//! ([`crate::palette`]).
//!
//! One entity per workspace holds which popup is open, where its item sat
//! (the bars record their items' bounds into [`Anchors`]) and the
//! selection the keys move: ↑/↓ move, Enter runs, → and ← open and close a
//! submenu, Esc closes. A click outside closes it; a click on its own item
//! closes it too (the item toggles).

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::DockPlacement,
    input::{Escape, Input, InputEvent, InputState, MoveDown, MoveUp, RopeExt as _},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    branches::{self, Branches, Remote},
    indent::{self, Indent},
    status_bar, top_bar, updates,
};
use crate::{
    actions::{
        self, AgentsPanelInEditor, AgentsPanelLeft, AgentsPanelRight, BottomPanelBelow, BottomPanelRight, OpenDocs, OpenMcpSettings,
        ResetLayout, ShowAgentsView, ShowProblems, ToggleAgentsPanel, ToggleBottomPanel, ToggleSidebar, ToggleStatusBar,
    },
    agents::AgentSession,
    app_menu,
    kit::{self, Role},
    panes::{file::FilePanel, file_icon, problems},
    project::NoticeLevel,
    projects::picker,
    tasks::{self, Column},
    theme::{Tokens, tokens, with_alpha},
    workspace::{Workspace, notify},
};

mod gear;

/// Where a bar's item was laid out, for its popup to hang from.
pub type Slot = Rc<Cell<Option<Bounds<Pixels>>>>;

/// Records the bounds its parent (which must be `relative`) was laid out
/// at into `slot`.
pub fn probe(slot: Slot) -> impl IntoElement {
    canvas(move |bounds, _, _| slot.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// The bars' items that open a popup.
#[derive(Default)]
pub struct Anchors {
    pub project: Slot,
    pub branch: Slot,
    pub settings: Slot,
    pub status_branch: Slot,
    pub problems: Slot,
    pub agents: Slot,
    pub cursor: Slot,
    pub indent: Slot,
    pub language: Slot,
    /// The top bar's bell, and the status bar's "$3.12 today".
    pub bell: Slot,
    pub spend: Slot,
    /// The status bar's "✦ Suggestions".
    pub suggestions: Slot,
    /// The status bar's "2 servers running".
    pub servers: Slot,
}

/// The popups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    ProjectPicker,
    Branches,
    Settings,
    StatusBranch,
    Problems,
    Agents,
    GoToLine,
    Indent,
    Language,
    /// The bell's notifications ([`crate::notify::centre`]).
    Notifications,
    /// The status bar's spend today ([`crate::spending::popover`]).
    Spend,
    /// The status bar's suggestions as you type ([`crate::shell::suggestions`]).
    Suggestions,
    /// The status bar's servers agents left running ([`crate::servers`]).
    Servers,
}

impl Popup {
    /// Whether the keys go to a text field in it.
    fn has_field(self) -> bool {
        matches!(self, Popup::ProjectPicker | Popup::GoToLine | Popup::Language)
    }
}

/// The gear popover's submenus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sub {
    Layout,
}

/// What a row runs.
#[derive(Clone)]
enum Target {
    Action(Rc<dyn Action>),
    Sub(Sub),
    /// Open the model picker for new tasks' model.
    PickModel,
    Url(&'static str),
    CheckUpdates,
    Switch(String),
    StashSwitch(String),
    Worktree(PathBuf),
    NameBranch,
    Remote(Remote),
    Indent(Indent),
    ConvertIndent {
        to_spaces: bool,
    },
    DetectIndent,
    Language(Option<&'static str>),
    Pick(picker::Pick),
    Allow(Entity<AgentSession>, Arc<str>),
    OpenTask(Entity<AgentSession>),
    PauseAll,
    ResumeAll,
    OpenAgents,
    Problem(PathBuf, u32, u32),
    FixAll,
    OpenProblems,
}

impl Target {
    fn action(action: impl Action) -> Self {
        Target::Action(Rc::new(action))
    }
}

/// A row's mark.
#[derive(Clone, Copy)]
enum Glyph {
    /// No mark and no room for one (the Layout and indentation menus).
    None,
    /// Room for a mark, empty: rows line up with those that have one.
    Blank,
    Icon(IconName, f32),
    Role(Role),
    /// A file-type icon, for a file named like this.
    File(&'static str),
    /// A bundled SVG mark (a provider's, GitHub's), at a size.
    Logo(&'static str, f32),
}

/// How a row shows it is the chosen one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Check {
    None,
    /// "✓" in mono.
    Mark,
    /// Lucide's check.
    Icon,
    /// Lucide's check in blue: the Layout submenu's (69306).
    Accent,
}

/// One row of a menu.
#[derive(Clone)]
struct Row {
    glyph: Glyph,
    label: SharedString,
    detail: Option<SharedString>,
    keys: Option<SharedString>,
    check: Check,
    chevron: bool,
    /// Listed, faint, not selectable.
    faint: bool,
    /// What's right of the label in green ("Auto-detect … on").
    trailing: Option<(SharedString, bool)>,
    target: Option<Target>,
    /// An external link's arrow at the right.
    external: bool,
    /// Optional semantic accent color (e.g. an available or ready update CTA).
    accent: Option<updates::UpdatePillTone>,
}

impl Row {
    fn new(glyph: Glyph, label: impl Into<SharedString>, target: Target) -> Self {
        Self {
            glyph,
            label: label.into(),
            detail: None,
            keys: None,
            check: Check::None,
            chevron: false,
            faint: false,
            trailing: None,
            target: Some(target),
            external: false,
            accent: None,
        }
    }

    fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn keys(mut self, keys: Option<SharedString>) -> Self {
        self.keys = keys;
        self
    }

    fn checked(mut self, checked: bool, check: Check) -> Self {
        if checked {
            self.check = check;
        }
        self
    }

    fn sub(mut self) -> Self {
        self.chevron = true;
        self
    }

    fn faint(mut self, faint: bool) -> Self {
        self.faint = faint;
        self
    }

    fn external(mut self) -> Self {
        self.external = true;
        self
    }

    fn accent(mut self, accent: Option<updates::UpdatePillTone>) -> Self {
        self.accent = accent;
        self
    }
}

/// A menu's lines.
#[derive(Clone)]
enum Line {
    Section(SharedString),
    Separator,
    Row(Row),
}

impl Line {
    fn selectable(&self) -> bool {
        matches!(self, Line::Row(row) if !row.faint && row.target.is_some())
    }
}

/// The rows of a menu the keys move through, by line index.
fn selectable(lines: &[Line]) -> Vec<usize> {
    lines.iter().enumerate().filter(|(_, line)| line.selectable()).map(|(ix, _)| ix).collect()
}

/// The space between a bar and its popup.
const GAP_UNDER_TOP_BAR: f32 = -4.;
const GAP_OVER_STATUS_BAR: f32 = 6.;
/// How close to the window's edge a popup may come.
const EDGE: f32 = 8.;
/// How tall a popup under the top bar may be in a window `window` high whose
/// popup layer starts at `layer_top`: it ends above the status bar.
fn room_under_top_bar(window: f32, layer_top: f32) -> f32 {
    let top = f32::from(top_bar::HEIGHT) + GAP_UNDER_TOP_BAR;
    let bottom = f32::from(status_bar::HEIGHT) + GAP_OVER_STATUS_BAR;
    (window - layer_top - top - bottom).max(0.)
}

/// The selection before a key moves it: nothing picked.
const NONE: usize = usize::MAX;
/// The agents popup draws at most this many agent rows.
const AGENT_ROWS: usize = 8;

/// The shell's popups of one workspace.
pub struct ShellPopups {
    this: WeakEntity<Self>,
    workspace: WeakEntity<Workspace>,
    open: Option<Popup>,
    /// Incremented each time a popup opens or switches so its entrance
    /// animation plays once per open.
    open_generation: u64,
    anchors: Rc<Anchors>,
    /// The layer the popups are placed in, for window → layer coordinates.
    layer: Slot,
    focus: FocusHandle,
    /// What had focus before a popup took it.
    restore: Option<FocusHandle>,
    /// Index of the selected row among the selectable ones.
    selected: usize,
    /// The open submenu and its selection.
    sub: Option<(Sub, usize)>,
    /// Where the open submenu was laid out: it hangs outside the popup's
    /// own bounds, and a press there is the submenu's, not one outside.
    sub_bounds: Slot,
    /// The field of the picker, go to line, the language picker and the
    /// shortcuts sheet.
    input: Entity<InputState>,
    /// The project picker's list, and whether the next draw scrolls the
    /// selected row into view (it was opened, or a key moved the selection;
    /// not the mouse, whose row is in view).
    picker_scroll: ScrollHandle,
    picker_reveal: bool,
    /// The branch menu and branch popup's data, once read.
    branches: Option<Branches>,
    branches_task: Task<()>,
    /// The branch a switch was refused for because of local changes: the
    /// menu's stash row then switches to it.
    blocked: Option<String>,
    /// The branch menu asks for a new branch's name.
    naming: bool,
    /// A git command running ("Pushing…"), and its task.
    busy: Option<&'static str>,
    git_task: Task<()>,
    /// The problems, and when they last changed.
    problems: Entity<problems::Problems>,
    problems_changed: Instant,
    /// Redraws the picker's ages and the agents' activity while open.
    _tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ShellPopups {
    pub fn new(workspace: WeakEntity<Workspace>, root: &std::path::Path, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let store = problems::store_for(root, cx);
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            cx.observe(&store, |this, _, cx| {
                this.problems_changed = Instant::now();
                if this.open == Some(Popup::Problems) {
                    cx.notify();
                }
            }),
        ];
        Self {
            this: cx.weak_entity(),
            workspace,
            open: None,
            open_generation: 0,
            anchors: Rc::default(),
            layer: Rc::default(),
            focus: cx.focus_handle(),
            restore: None,
            selected: 0,
            sub: None,
            sub_bounds: Rc::default(),
            input,
            picker_scroll: ScrollHandle::new(),
            picker_reveal: false,
            branches: None,
            branches_task: Task::ready(()),
            blocked: None,
            naming: false,
            busy: None,
            git_task: Task::ready(()),
            problems: store,
            problems_changed: Instant::now(),
            _tick: None,
            _subscriptions: subscriptions,
        }
    }

    /// The bars' item bounds, for them to record into.
    pub fn anchors(&self) -> Rc<Anchors> {
        self.anchors.clone()
    }

    pub fn is_open(&self, popup: Popup) -> bool {
        self.open == Some(popup)
    }

    pub fn open_popup(&self) -> Option<Popup> {
        self.open
    }

    /// Ctrl Shift B: the branch menu, asking for the new branch's name.
    pub fn new_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Popup::Branches, window, cx);
        self.run(Target::NameBranch, window, cx);
    }

    /// Open `popup`, or close it when it is the one open.
    pub fn toggle(&mut self, popup: Popup, window: &mut Window, cx: &mut Context<Self>) {
        if self.open == Some(popup) {
            self.close(window, cx);
        } else {
            self.show(popup, window, cx);
        }
    }

    /// Open `popup` (closing another one, and Ctrl K's dropdown).
    pub fn show(&mut self, popup: Popup, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.is_none() {
            self.restore = window.focused(cx).filter(|focus| *focus != self.focus);
        }
        if let Some(workspace) = self.workspace.upgrade() {
            workspace.update(cx, |workspace, cx| workspace.close_palette(window, cx));
        }
        if self.open != Some(popup) {
            self.open_generation = self.open_generation.wrapping_add(1);
        }
        self.open = Some(popup);
        self.sub = None;
        self.naming = false;
        self.blocked = None;
        self.selected = 0;
        let placeholder = match popup {
            Popup::ProjectPicker => "Find a project".to_string(),
            // "Go to line" is the field's label, written before what you type.
            Popup::GoToLine => String::new(),
            Popup::Language => match self.active_file(cx) {
                Some(file) => format!("Language for {}", file_name(file.read(cx).path())),
                None => "Language".to_string(),
            },
            _ => String::new(),
        };
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(placeholder, window, cx);
        });
        match popup {
            Popup::Branches => {
                self.selected = self.first_other_branch();
                self.load_branches(cx);
            }
            Popup::StatusBranch => {
                self.selected = NONE;
                self.load_branches(cx);
            }
            // Nothing picked until a key moves: the mouse is the usual way in.
            Popup::Agents | Popup::Problems => self.selected = NONE,
            Popup::Language => {
                // Start on the language in use.
                if let Some(file) = self.active_file(cx) {
                    let current = indent::language_of(file.read(cx), cx).id;
                    self.selected = self.language_ids("", cx).iter().position(|id| *id == current).unwrap_or(0);
                }
            }
            Popup::Indent => {
                if let Some(file) = self.active_file(cx) {
                    indent::apply_indent(&file, cx);
                    // Start on the size in use.
                    let size = indent::indent_of(file.read(cx), cx).size.to_string();
                    let lines = self.indent_lines(cx);
                    self.selected = selectable(&lines)
                        .iter()
                        .position(|ix| matches!(&lines[*ix], Line::Row(row) if row.label.as_ref() == size))
                        .unwrap_or(0);
                }
            }
            Popup::ProjectPicker => {
                // Start on the project shown.
                self.picker_scroll = ScrollHandle::new();
                self.picker_reveal = true;
                let listing = picker::listing("", window, cx);
                self.selected = listing
                    .picks()
                    .iter()
                    .position(|pick| matches!(pick, picker::Pick::Project { root, .. } if listing.open.iter().any(|entry| entry.shown && entry.root == *root)))
                    .unwrap_or(0);
            }
            Popup::Settings => self.gear_opened(cx),
            _ => {}
        }
        self._tick = matches!(popup, Popup::ProjectPicker | Popup::Agents | Popup::StatusBranch).then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
        if popup.has_field() {
            self.input.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Close whatever is open and give focus back.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(was) = self.open.take() else {
            return;
        };
        crate::notify::centre::closed(cx);
        if was == Popup::Suggestions {
            crate::shell::suggestions::closed(cx);
        }
        if crate::ai::picker::is_open(gear::MODEL_KEY, cx) {
            crate::ai::picker::close(false, cx);
        }
        self.sub = None;
        self.naming = false;
        self._tick = None;
        match self.restore.take() {
            Some(focus) => focus.focus(window, cx),
            None => {
                if let Some(workspace) = self.workspace.upgrade() {
                    workspace.focus_handle(cx).focus(window, cx);
                }
            }
        }
        cx.notify();
    }

    fn active_file(&self, cx: &App) -> Option<Entity<FilePanel>> {
        self.workspace.upgrade()?.read(cx).active_file()
    }

    fn root(&self, cx: &App) -> Option<PathBuf> {
        let workspace = self.workspace.upgrade()?;
        let project = workspace.read(cx).project().read(cx);
        Some(project.git_root().map_or_else(|| project.root().to_path_buf(), Into::into))
    }

    fn project_name(&self, cx: &App) -> SharedString {
        self.workspace.upgrade().map(|workspace| workspace.read(cx).project().read(cx).name()).unwrap_or_default()
    }

    fn on_input_event(&mut self, _: &Entity<InputState>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                // Typing in the model picker's search picks its first model.
                if let Some((_, selected)) = &mut self.sub {
                    *selected = 0;
                } else if self.open != Some(Popup::GoToLine) {
                    self.selected = 0;
                    self.picker_reveal = true;
                }
                cx.notify();
            }
            InputEvent::PressEnter { secondary, .. } => self.confirm(*secondary, window, cx),
            _ => {}
        }
    }

    // What each popup lists.

    fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().trim().to_string()
    }

    /// The open popup's lines (menus) and what each selectable row runs.
    fn targets(&self, window: &Window, cx: &App) -> Vec<Target> {
        match self.open {
            Some(Popup::Branches) => self.branch_lines(cx).into_iter().filter_map(line_target).collect(),
            Some(Popup::Settings) => self.gear_lines(cx).into_iter().filter_map(line_target).collect(),
            Some(Popup::Indent) => self.indent_lines(cx).into_iter().filter_map(line_target).collect(),
            Some(Popup::Language) => {
                let mut targets: Vec<Target> =
                    self.language_ids(&self.query(cx), cx).into_iter().map(|id| Target::Language(Some(id))).collect();
                targets.push(Target::Language(None));
                targets
            }
            Some(Popup::ProjectPicker) => picker::listing(&self.query(cx), window, cx).picks().into_iter().map(Target::Pick).collect(),
            // With a request waiting it shows the requests' popover, whose
            // buttons answer them: no row here for the keys to pick.
            Some(Popup::Agents) if tasks::counts(cx).needs > 0 => Vec::new(),
            Some(Popup::Agents) => self.agent_targets(cx),
            Some(Popup::Problems) => {
                let mut targets: Vec<Target> =
                    self.problem_rows(cx).into_iter().map(|row| Target::Problem(row.path, row.line, row.col)).collect();
                targets.extend([Target::FixAll, Target::OpenProblems]);
                targets
            }
            Some(Popup::StatusBranch) => [Remote::Pull, Remote::Sync, Remote::Push].into_iter().map(Target::Remote).collect(),
            // The bell's and the spend chip's popovers are drawn by their own
            // modules and handle their own clicks.
            Some(Popup::GoToLine | Popup::Notifications | Popup::Spend | Popup::Suggestions | Popup::Servers) | None => Vec::new(),
        }
    }

    fn sub_lines(&self, sub: Sub, cx: &App) -> Vec<Line> {
        match sub {
            Sub::Layout => {
                let layout = self.workspace.upgrade().map(|workspace| workspace.read(cx).code_layout()).unwrap_or_default();
                let keys = |action: &dyn Action| binding(action, cx);
                vec![
                    Line::Section("Show".into()),
                    Line::Row(
                        Row::new(Glyph::None, "Sidebar", Target::action(ToggleSidebar))
                            .checked(layout.sidebar, Check::Accent)
                            .keys(keys(&ToggleSidebar)),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "Bottom panel", Target::action(ToggleBottomPanel))
                            .checked(layout.bottom_panel, Check::Accent)
                            .keys(keys(&ToggleBottomPanel)),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "Agents panel", Target::action(ToggleAgentsPanel))
                            .checked(layout.agents_panel, Check::Accent)
                            .keys(keys(&ToggleAgentsPanel)),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "Status bar", Target::action(ToggleStatusBar))
                            .checked(layout.status_bar, Check::Accent)
                            .keys(keys(&ToggleStatusBar)),
                    ),
                    Line::Separator,
                    Line::Section("Bottom panel sits".into()),
                    Line::Row(
                        Row::new(Glyph::None, "Below the editor", Target::action(BottomPanelBelow))
                            .checked(!layout.bottom_right, Check::Accent),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "Right of the editor", Target::action(BottomPanelRight))
                            .checked(layout.bottom_right, Check::Accent),
                    ),
                    Line::Separator,
                    Line::Section("Agents panel sits".into()),
                    Line::Row(
                        Row::new(Glyph::None, "On the right", Target::action(AgentsPanelRight))
                            .checked(layout.agents_place() == DockPlacement::Right, Check::Accent),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "On the left", Target::action(AgentsPanelLeft))
                            .checked(layout.agents_place() == DockPlacement::Left, Check::Accent),
                    ),
                    Line::Row(
                        Row::new(Glyph::None, "In the editor area", Target::action(AgentsPanelInEditor))
                            .checked(layout.agents_place() == DockPlacement::Center, Check::Accent),
                    ),
                    Line::Separator,
                    Line::Row(Row::new(Glyph::None, "Reset layout", Target::action(ResetLayout)).keys(keys(&ResetLayout))),
                ]
            }
        }
    }

    fn branch_lines(&self, cx: &App) -> Vec<Line> {
        let Some(branches) = &self.branches else {
            return vec![Line::Section("Reading branches…".into())];
        };
        let mut lines = Vec::new();
        if let Some(current) = &branches.current {
            lines.push(Line::Section("Current".into()));
            let mut row = Row::new(Glyph::Icon(IconName::GitBranch, 14.), current.name.clone(), Target::Switch(current.name.clone()))
                .checked(true, Check::Mark);
            if current.ahead > 0 {
                row = row.detail(format!("↑{}", current.ahead));
            }
            lines.push(Line::Row(row));
            lines.push(Line::Separator);
        }
        let sessions = agent_worktrees(cx);
        let session_of = |branch: &&branches::Branch| {
            let tree = branch.worktree.as_ref()?;
            sessions.iter().position(|(cwd, _, _)| dove_os::paths::within(tree, cwd))
        };
        let (mut agents, mine): (Vec<_>, Vec<_>) = branches.others.iter().partition(|branch| session_of(branch).is_some());
        // The latest task's branch first.
        agents.sort_by_key(|branch| session_of(branch));
        if !mine.is_empty() {
            lines.push(Line::Section("Branches".into()));
            for branch in mine.iter().take(8) {
                let target = match &branch.worktree {
                    Some(tree) => Target::Worktree(tree.clone()),
                    None => Target::Switch(branch.name.clone()),
                };
                let mut row = Row::new(Glyph::Icon(IconName::GitBranch, 14.), branch.name.clone(), target);
                if let Some(detail) = branch_detail(branch) {
                    row = row.detail(detail);
                }
                lines.push(Line::Row(row));
            }
            lines.push(Line::Separator);
        }
        if !agents.is_empty() {
            lines.push(Line::Section("Agent branches".into()));
            for branch in agents {
                let tree = branch.worktree.clone().unwrap_or_default();
                let (role, task) = sessions
                    .iter()
                    .find(|(cwd, _, _)| dove_os::paths::within(&tree, cwd))
                    .map(|(_, role, title)| (*role, title.clone()))
                    .unwrap_or((Role::Worker, SharedString::default()));
                // The task's title only when the row shows it whole (25417:
                // "Worker · tabs remember scroll", then just "Reviewer"): the
                // 320px menu's row has 290px inside, less the icon, the label
                // and the three gaps around the detail and the spacer after it.
                let full = format!("{} · {task}", role.label());
                let room = 290. - 14. - 9. - text_width(&branch.name, 12.5, cx) - 9. - 9.;
                let detail = if task.is_empty() || text_width(&full, 11.5, cx) > room { role.label().to_string() } else { full };
                lines.push(Line::Row(Row::new(Glyph::Role(role), branch.name.clone(), Target::Worktree(tree)).detail(detail)));
            }
            lines.push(Line::Separator);
        }
        lines.push(Line::Row(
            Row::new(Glyph::Icon(IconName::Plus, 15.), "New branch…", Target::NameBranch).keys(binding(&actions::NewBranch, cx)),
        ));
        if branches.dirty > 0 {
            let label = format!("Stash {} and switch", plural(branches.dirty, "change", "changes"));
            let target = self.blocked.clone().map(Target::StashSwitch);
            let faint = target.is_none();
            let mut row = Row::new(Glyph::Blank, label, Target::NameBranch).faint(faint);
            row.target = target;
            lines.push(Line::Row(row));
        }
        lines
    }

    fn indent_lines(&self, cx: &App) -> Vec<Line> {
        let Some(file) = self.active_file(cx) else {
            return Vec::new();
        };
        let current = indent::indent_of(file.read(cx), cx);
        let mut lines = vec![
            Line::Section("Indent with".into()),
            Line::Row(
                Row::new(Glyph::None, "Spaces", Target::Indent(Indent { tabs: false, ..current })).checked(!current.tabs, Check::Mark),
            ),
            Line::Row(Row::new(Glyph::None, "Tabs", Target::Indent(Indent { tabs: true, ..current })).checked(current.tabs, Check::Mark)),
            Line::Separator,
            Line::Section("Size".into()),
        ];
        for size in indent::SIZES {
            lines.push(Line::Row(
                Row::new(Glyph::None, size.to_string(), Target::Indent(Indent { size, ..current }))
                    .checked(current.size == size, Check::Mark),
            ));
        }
        lines.push(Line::Separator);
        let to_spaces = !current.tabs;
        lines.push(Line::Row(Row::new(
            Glyph::None,
            if to_spaces { "Convert file to spaces" } else { "Convert file to tabs" },
            Target::ConvertIndent { to_spaces },
        )));
        lines.push(Line::Row(Row::new(Glyph::None, "Detect from file", Target::DetectIndent)));
        lines
    }

    /// The languages the picker lists for `query`.
    fn language_ids(&self, query: &str, cx: &App) -> Vec<&'static str> {
        let Some(file) = self.active_file(cx) else {
            return Vec::new();
        };
        let detected = crate::panes::language_for(file.read(cx).path());
        if query.is_empty() {
            let files = self.workspace.upgrade().map(|workspace| workspace.read(cx).project().read(cx).files().clone());
            return indent::suggested(detected, files.as_deref().map_or(&[][..], Vec::as_slice));
        }
        let labels: Vec<&'static str> = indent::LANGUAGES.iter().map(|id| indent::language(id).label).collect();
        crate::fuzzy::rank_labeled(query, labels.iter().zip(indent::LANGUAGES.iter()).map(|(label, id)| (*label, *id)), usize::MAX)
            .into_iter()
            .map(|hit| indent::LANGUAGES[hit.ix])
            .collect()
    }

    fn agent_targets(&self, cx: &App) -> Vec<Target> {
        let (needs, lines) = self.agent_rows(cx);
        let mut targets: Vec<Target> = needs.iter().map(NeedRow::target).collect();
        targets.extend(lines.iter().take(AGENT_ROWS).map(|line| Target::OpenTask(line.session.clone())));
        targets.extend([Self::pause_target(cx), Target::OpenAgents]);
        targets
    }

    /// The footer's Pause all; Resume all once every task at work is paused
    /// (#349), as the plan card's.
    fn pause_target(cx: &App) -> Target {
        let pauses: Vec<(Column, tasks::Pause)> =
            tasks::tasks(cx).iter().map(|task| (task.column, tasks::paused(&task.session, cx))).collect();
        if tasks::all_paused(pauses.iter().map(|(column, pause)| (*column, pause))) { Target::ResumeAll } else { Target::PauseAll }
    }

    /// The project's tasks: their requests, and each of their agents.
    fn agent_rows(&self, cx: &App) -> (Vec<NeedRow>, Vec<AgentRow>) {
        let tasks = tasks::tasks(cx);
        let mut needs = Vec::new();
        let mut lines = Vec::new();
        for task in &tasks {
            if let Some(request) = &task.request {
                let role = task.agents.iter().find(|agent| agent.activity.as_ref() == "needs you").map_or(Role::Ai, |agent| agent.role);
                let title = request.paused().unwrap_or_else(|| crate::palette::request_label(role, request)).into();
                let allows = request.waits == tasks::Waits::Permission && tasks::fits_a_line(request);
                needs.push(NeedRow { session: task.session.clone(), id: request.id.clone(), role, title, allows });
            }
            if matches!(task.column, Column::NeedsYou | Column::Working) {
                // What you paused says so, not what it was doing (#349).
                let held = |name: &str| tasks::held(&task.session, name, cx);
                // The lead at work alone: no agents, or all of theirs done
                // (as the status bar counts it).
                let lead_alone =
                    task.column == Column::Working && !task.queued && !task.agents.iter().any(|agent| agent.working || agent.waiting);
                if task.agents.is_empty() || lead_alone {
                    let paused = task.column == Column::Working && held("");
                    lines.push(AgentRow {
                        session: task.session.clone(),
                        role: Role::Ai,
                        name: "AI".into(),
                        activity: match task.column {
                            Column::NeedsYou => "needs you".into(),
                            _ if paused => "paused".into(),
                            // Waiting for a free slot, nothing at work on it
                            // yet: the status bar's "1 waiting" (#350).
                            _ if task.queued => "waiting".into(),
                            _ => "working".into(),
                        },
                        paused,
                        task: task.title.clone(),
                    });
                }
                // One waiting on you is the request row above (29131).
                for agent in task.agents.iter().filter(|agent| !(agent.needs_you && task.request.is_some())) {
                    let paused = (agent.working || agent.waiting) && !agent.needs_you && held(&agent.name);
                    lines.push(AgentRow {
                        session: task.session.clone(),
                        role: agent.role,
                        name: agent.role.label().into(),
                        activity: if paused { "paused".into() } else { agent.activity.clone() },
                        paused,
                        task: task.title.clone(),
                    });
                }
            }
        }
        (needs, lines)
    }

    /// What the agents popup's header says it cost today.
    fn cost_today(&self, cx: &App) -> f64 {
        let since_midnight = {
            use chrono::Timelike as _;
            let now = chrono::Local::now();
            Duration::from_secs(u64::from(now.num_seconds_from_midnight()))
        };
        tasks::tasks(cx).iter().filter(|task| task.started.elapsed() <= since_midnight).filter_map(|task| task.cost).sum()
    }

    fn problem_rows(&self, cx: &App) -> Vec<ProblemRow> {
        let store = self.problems.read(cx);
        let mut rows: Vec<ProblemRow> = store
            .files()
            .iter()
            .flat_map(|file| {
                file.problems.iter().filter_map(move |problem| {
                    let path = file.path.clone()?;
                    let diagnostic = &problem.diagnostic;
                    Some(ProblemRow {
                        error: diagnostic.severity == dove_build::Severity::Error,
                        message: problem.message.clone(),
                        place: format!("{}:{}", file.name, diagnostic.line).into(),
                        path,
                        line: diagnostic.line,
                        col: diagnostic.col,
                    })
                })
            })
            .collect();
        // Errors first; each kind in file order.
        rows.sort_by_key(|row| !row.error);
        rows.truncate(6);
        rows
    }

    // Running a row.

    fn select_by(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if let Some((sub, selected)) = self.sub {
            let count = selectable(&self.sub_lines(sub, cx)).len();
            if count > 0 {
                self.sub = Some((sub, next_selection(selected, delta, count)));
            }
        } else {
            let count = self.targets(window, cx).len();
            if count > 0 {
                self.selected = next_selection(self.selected, delta, count);
                self.picker_reveal = true;
            }
        }
        cx.notify();
    }

    /// Where the branch menu starts: on the first branch you might switch to
    /// (the current one is the row above it), else the first row.
    fn first_other_branch(&self) -> usize {
        self.branches.as_ref().map_or(0, |branches| usize::from(branches.current.is_some() && !branches.others.is_empty()))
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.open {
            Some(Popup::GoToLine) => return self.go_to_line(window, cx),
            Some(Popup::Branches) if self.naming => return self.create_branch(window, cx),
            _ => {}
        }
        let target = if let Some((sub, selected)) = self.sub {
            let lines = self.sub_lines(sub, cx);
            selectable(&lines).get(selected).and_then(|ix| match &lines[*ix] {
                Line::Row(row) => row.target.clone(),
                _ => None,
            })
        } else {
            self.targets(window, cx).get(self.selected).cloned()
        };
        if let Some(target) = target {
            let target = match target {
                Target::Pick(picker::Pick::Project { root, .. }) if secondary => Target::Pick(picker::Pick::NewWindow(root)),
                target => target,
            };
            self.run(target, window, cx);
        }
    }

    fn run(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        match target {
            Target::Sub(sub) => self.set_sub(Some(sub), 0, window, cx),
            Target::PickModel => self.pick_model(window, cx),
            // The row says what the check found; the popover stays while
            // checking. Once an update is staged it applies directly; when an
            // update is available, downloading, or failed it opens the modal.
            Target::CheckUpdates => {
                match updates::install_state(cx) {
                    updates::InstallState::Ready(_) => {
                        self.close(window, cx);
                        updates::apply_staged(cx);
                    }
                    updates::InstallState::Downloading { .. }
                    | updates::InstallState::Applying { .. }
                    | updates::InstallState::Failed { .. } => {
                        self.close(window, cx);
                        updates::open_available_update(window, cx);
                    }
                    updates::InstallState::Idle => {
                        if matches!(updates::state(cx), updates::UpdateState::Newer { .. }) {
                            self.close(window, cx);
                            updates::open_available_update(window, cx);
                        } else {
                            updates::check_now(cx);
                        }
                    }
                }
                cx.notify();
            }
            Target::NameBranch => {
                self.naming = true;
                self.input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                    input.set_placeholder("New branch name", window, cx);
                });
                self.input.read(cx).focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            Target::Switch(branch) => {
                if self.branches.as_ref().and_then(|branches| branches.current.as_ref()).is_some_and(|current| current.name == branch) {
                    return self.close(window, cx);
                }
                self.git(format!("Switched to {branch}"), window, cx, {
                    let branch = branch.clone();
                    move |root| branches::switch(&root, &branch)
                });
            }
            Target::StashSwitch(branch) => {
                let from = self.branches.as_ref().and_then(|branches| branches.current.as_ref()).map(|current| current.name.clone());
                self.git(format!("Stashed your changes and switched to {branch}"), window, cx, move |root| {
                    branches::stash_and_switch(&root, from.as_deref(), &branch)
                });
            }
            Target::FixAll => {
                let prompt = fix_all_prompt(self.problems.read(cx));
                self.close(window, cx);
                window.defer(cx, move |window, cx| {
                    let _ = workspace.update(cx, |workspace, cx| workspace.ask_agent(prompt, window, cx));
                });
            }
            Target::Remote(op) => {
                let Some(current) = self.branches.as_ref().and_then(|branches| branches.current.clone()) else {
                    return;
                };
                let Some(root) = self.root(cx) else { return };
                // Both sides moved: Changes asks how to bring them together,
                // as its own Pull does.
                if branches::asks_first(op, &current, crate::pages::settings::git::pull_asks(&root)) {
                    self.close(window, cx);
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| {
                            if let Some(page) = workspace.show_changes_page(window, cx) {
                                page.update(cx, |page, cx| page.ask_pull(op == Remote::Sync, window, cx));
                            }
                        });
                    });
                    return;
                }
                let mode = crate::pages::settings::git::pull_mode(&root);
                self.busy = Some(op.progress());
                cx.notify();
                let done = format!("{} {}", op.done(), current.name);
                self.git(done, window, cx, move |root| branches::remote(&root, &current.name, current.upstream.is_some(), op, mode));
            }
            // The picker stays open, to close several; it goes with the
            // project shown, or when closing one asks something.
            Target::Pick(pick @ picker::Pick::Close(_)) => window.defer(cx, move |window, cx| picker::run(pick, window, cx)),
            other => {
                self.close(window, cx);
                window.defer(cx, move |window, cx| run_closed(other, workspace, window, cx));
            }
        }
    }

    /// Run a git `op` off the UI thread, then close and say `done` (or why
    /// it failed; a switch refused for local changes offers the stash).
    fn git(
        &mut self,
        done: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl FnOnce(PathBuf) -> anyhow::Result<()> + Send + 'static,
    ) {
        let Some(root) = self.root(cx) else { return };
        let switching_to = match self.targets(window, cx).get(self.selected) {
            Some(Target::Switch(branch)) => Some(branch.clone()),
            _ => None,
        };
        let work = cx.background_executor().spawn(async move { op(root) });
        self.git_task = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(()) => {
                        this.close(window, cx);
                        notify(window, cx, NoticeLevel::Success, done);
                    }
                    Err(err) => {
                        let text = err.to_string();
                        if let Some(branch) = switching_to.filter(|_| branches::is_blocked_by_changes(&text)) {
                            notify(window, cx, NoticeLevel::Error, branches::blocked_message(&text, &branch));
                            // The menu stays: its stash row switches now.
                            this.blocked = Some(branch);
                            let lines = this.branch_lines(cx);
                            let rows = selectable(&lines);
                            this.selected = rows.len().saturating_sub(1);
                        } else {
                            notify(window, cx, NoticeLevel::Error, text);
                        }
                        cx.notify();
                    }
                }
            });
        });
    }

    fn create_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.query(cx);
        if name.is_empty() {
            return;
        }
        self.git(format!("Started {name}"), window, cx, move |root| branches::create(&root, &name));
    }

    fn go_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.active_file(cx) else { return };
        let lines = file.read(cx).editor().read(cx).text().lines_len() as u32;
        let Some((line, col)) = parse_line(&self.query(cx), lines) else {
            return;
        };
        self.close(window, cx);
        file.update(cx, |file, cx| file.goto(line, col, window, cx));
        file.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn load_branches(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.root(cx) else { return };
        let work = cx.background_executor().spawn(async move {
            let branches = branches::load(&root).ok()?;
            Some((root, branches))
        });
        self.branches_task = cx.spawn(async move |this, cx| {
            let Some((root, branches)) = work.await else { return };
            let _ = this.update(cx, |this, cx| {
                let first = this.branches.is_none();
                this.branches = Some(branches.clone());
                if first && this.open == Some(Popup::Branches) && !this.naming {
                    this.selected = this.first_other_branch();
                }
                cx.notify();
            });
            // Their pull requests come later (gh asks GitHub).
            let mut with_prs = branches;
            let work = cx.background_executor().spawn(async move {
                branches::add_pull_requests(&root, &mut with_prs);
                with_prs
            });
            let with_prs = work.await;
            let _ = this.update(cx, |this, cx| {
                this.branches = Some(with_prs);
                cx.notify();
            });
        });
    }

    // Keys.

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let plain = !event.keystroke.modifiers.modified();
        // The suggestions popover's model picker takes its own keys; Esc
        // closes it first.
        if self.open == Some(Popup::Suggestions) {
            if key == "escape" {
                if !crate::ai::picker::close(true, cx) {
                    self.close(window, cx);
                }
                cx.stop_propagation();
            }
            return;
        }
        match key {
            "up" if plain => self.select_by(-1, window, cx),
            "down" if plain => self.select_by(1, window, cx),
            "enter" => self.confirm(
                {
                    let m = &event.keystroke.modifiers;
                    m.control || m.platform
                },
                window,
                cx,
            ),
            "escape" => self.back(window, cx),
            "right" if plain && self.open == Some(Popup::Settings) && self.sub.is_none() => {
                match self.targets(window, cx).get(self.selected).cloned() {
                    Some(Target::Sub(sub)) => self.set_sub(Some(sub), 0, window, cx),
                    Some(Target::PickModel) => self.pick_model(window, cx),
                    _ => {}
                }
            }
            "left" if plain && self.sub.is_some() => self.set_sub(None, NONE, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Esc: out of a submenu or the branch name, else close.
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sub.is_some() {
            self.set_sub(None, NONE, window, cx);
        } else if self.naming {
            self.naming = false;
            self.focus.focus(window, cx);
            cx.notify();
        } else {
            self.close(window, cx);
        }
    }

    /// The field, carrying the popup's keys.
    fn field(&self, size: f32, cx: &App) -> AnyElement {
        let (up, down, escape) = (self.this.clone(), self.this.clone(), self.this.clone());
        div()
            .flex_1()
            .min_w_0()
            .capture_action(move |_: &MoveUp, window, cx| {
                cx.stop_propagation();
                let _ = up.update(cx, |this, cx| this.select_by(-1, window, cx));
            })
            .capture_action(move |_: &MoveDown, window, cx| {
                cx.stop_propagation();
                let _ = down.update(cx, |this, cx| this.select_by(1, window, cx));
            })
            .on_action(move |_: &Escape, window, cx| {
                let _ = escape.update(cx, |this, cx| this.back(window, cx));
            })
            // The card's padding places the text: none of the input's own.
            .child(Input::new(&self.input).appearance(false).px_0().text_size(px(size)))
            .text_color(tokens(cx).text)
            .into_any_element()
    }
}

/// A request the agents popup offers to allow; a pause or a question, to
/// open ([`tasks::offers`]).
struct NeedRow {
    session: Entity<AgentSession>,
    id: Arc<str>,
    role: Role,
    title: SharedString,
    allows: bool,
}

impl NeedRow {
    fn target(&self) -> Target {
        if self.allows { Target::Allow(self.session.clone(), self.id.clone()) } else { Target::OpenTask(self.session.clone()) }
    }

    fn answer(&self) -> &'static str {
        if self.allows { "Allow" } else { "Open" }
    }
}

/// An agent the agents popup lists.
struct AgentRow {
    session: Entity<AgentSession>,
    role: Role,
    name: SharedString,
    activity: SharedString,
    /// You paused it: a pause mark, "paused".
    paused: bool,
    task: SharedString,
}

/// A problem the problems popup lists.
struct ProblemRow {
    error: bool,
    message: SharedString,
    place: SharedString,
    path: PathBuf,
    line: u32,
    col: u32,
}

fn line_target(line: Line) -> Option<Target> {
    match line {
        Line::Row(row) if !row.faint => row.target,
        _ => None,
    }
}

/// The keys bound to `action`, as menus print them ("Ctrl Shift B",
/// "Ctrl K Ctrl F").
fn binding(action: &dyn Action, cx: &App) -> Option<SharedString> {
    crate::palette::keys_for(action, cx)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The agents popup's footer: it pauses (or resumes) the tasks of the
/// project it lists, not every project's (the tray's Pause all agents
/// does), and says which: "Pause all in tetris-wasm".
fn pause_label(resume: bool, project: &str) -> String {
    let what = if resume { "Resume all" } else { "Pause all" };
    if project.is_empty() { what.to_owned() } else { format!("{what} in {project}") }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "PR #45 · draft", "merged": what the menu says after a branch.
fn branch_detail(branch: &branches::Branch) -> Option<String> {
    branch.pull_request.clone().or_else(|| branch.merged.then(|| "merged".to_string()))
}

/// Where each agent session works, with its role and task, the latest
/// started first: the worktrees of agent branches.
fn agent_worktrees(cx: &App) -> Vec<(PathBuf, Role, SharedString)> {
    let mut tasks = tasks::tasks(cx);
    tasks.sort_by_key(|task| std::cmp::Reverse(task.started));
    tasks
        .into_iter()
        .map(|task| {
            let role = task.agents.first().map_or(Role::Worker, |agent| agent.role);
            (task.session.read(cx).cwd().to_path_buf(), role, task.title)
        })
        .collect()
}

/// "61" or "61:8" (or "61,8"), within `lines`: the 1-based line and column
/// (0: keep the column).
fn parse_line(text: &str, lines: u32) -> Option<(u32, u32)> {
    let mut parts = text.trim().splitn(2, [':', ',']);
    let line: u32 = parts.next()?.trim().parse().ok()?;
    let col: u32 = match parts.next() {
        Some(col) => col.trim().parse().ok()?,
        None => 0,
    };
    (line >= 1).then_some((line.min(lines.max(1)), col))
}

/// The selection after a key moves it by `delta` among `count` rows,
/// round the ends; from nothing picked, ↓ picks the first and ↑ the last.
fn next_selection(selected: usize, delta: isize, count: usize) -> usize {
    if selected >= count {
        return if delta > 0 { 0 } else { count - 1 };
    }
    (selected as isize + delta).rem_euclid(count as isize) as usize
}

/// Run what a closed popup's row picked.
fn run_closed(target: Target, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    let file = || workspace.upgrade().and_then(|workspace| workspace.read(cx).active_file());
    match target {
        Target::Action(action) => window.dispatch_action(action.boxed_clone(), cx),
        Target::Url(url) => cx.open_url(url),
        Target::Worktree(tree) => crate::projects::open_project(tree, window, cx),
        Target::Indent(indent) => {
            if let Some(file) = file() {
                indent::set_indent(&file, Some(indent), cx);
            }
        }
        Target::ConvertIndent { to_spaces } => {
            if let Some(file) = file() {
                indent::convert_file(&file, to_spaces, window, cx);
            }
        }
        Target::DetectIndent => {
            if let Some(file) = file() {
                indent::set_indent(&file, None, cx);
            }
        }
        Target::Language(language) => {
            if let Some(file) = file() {
                indent::set_language(&file, language, cx);
            }
        }
        Target::Pick(pick) => picker::run(pick, window, cx),
        Target::Allow(session, approval) => {
            tasks::answer(&session, &approval, tasks::Answer::Allow, cx);
        }
        Target::OpenTask(session) => crate::panes::agents_panel::open_task(session, window, cx),
        // The resumable pause the tray, the board and the task view give:
        // every agent stops before its next step, until Resume.
        Target::PauseAll => {
            for task in tasks::tasks(cx) {
                if matches!(task.column, Column::Working | Column::NeedsYou) {
                    tasks::pause(&task.session, None, cx);
                }
            }
        }
        // Every task you paused goes on from where it stopped.
        Target::ResumeAll => {
            for task in tasks::tasks(cx) {
                if matches!(task.column, Column::Working | Column::NeedsYou) && !tasks::paused(&task.session, cx).is_empty() {
                    tasks::resume(&task.session, None, cx);
                }
            }
        }
        Target::OpenAgents => window.dispatch_action(Box::new(ShowAgentsView), cx),
        Target::Problem(path, line, col) => {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(path, line, col, window, cx));
        }
        Target::OpenProblems => window.dispatch_action(Box::new(ShowProblems), cx),
        Target::Sub(_)
        | Target::PickModel
        | Target::CheckUpdates
        | Target::NameBranch
        | Target::Switch(_)
        | Target::StashSwitch(_)
        | Target::Remote(_)
        | Target::FixAll => {}
    }
}

/// What "Fix all with AI" asks: every problem, where it is.
fn fix_all_prompt(store: &problems::Problems) -> String {
    let mut prompt = String::from("Fix these problems:\n");
    for file in store.files() {
        let place = file.path.as_ref().map_or_else(|| file.name.to_string(), |path| path.display().to_string());
        for problem in &file.problems {
            prompt.push_str(&format!("- {place}:{}: {}\n", problem.diagnostic.line, problem.message));
        }
    }
    prompt
}

// Drawing.

impl ShellPopups {
    /// A menu's card, `width` wide, with its lines; `selected` is the
    /// selected row's index among the selectable ones.
    fn menu(&self, id: &'static str, lines: &[Line], width: f32, selected: Option<usize>, sub: bool, t: &Tokens) -> Stateful<Div> {
        let rows = selectable(lines);
        let selected_line = selected.and_then(|selected| rows.get(selected).copied());
        div()
            .id(id)
            .flex()
            .flex_col()
            .w(px(width))
            .p(px(5.))
            .gap(px(1.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(t, 14., 36., 0xb0)])
            .children(lines.iter().enumerate().map(|(ix, line)| {
                let slot = rows.iter().position(|row| *row == ix);
                self.line(ix, line, selected_line == Some(ix), slot, sub, t)
            }))
    }

    fn line(&self, ix: usize, line: &Line, selected: bool, slot: Option<usize>, sub: bool, t: &Tokens) -> AnyElement {
        match line {
            Line::Section(label) => div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(23.))
                .pt(px(7.))
                .pb(px(3.))
                .px(px(9.))
                .child(kit::section_label(label.clone(), t.text_muted))
                .into_any_element(),
            Line::Separator => div().flex_none().py(px(4.)).px(px(6.)).child(div().h(px(1.)).bg(t.surface_active)).into_any_element(),
            Line::Row(row) => {
                let this = self.this.clone();
                let hover = self.this.clone();
                let target = row.target.clone();
                let text = if row.faint { t.text_faint } else { t.text };
                div()
                    .id(("shell-menu-row", ix + if sub { 1000 } else { 0 }))
                    .role(accesskit::Role::MenuItem)
                    .aria_label(row.label.clone())
                    .aria_selected(selected)
                    .when(row.faint, |this| this.aria_disabled(true))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(9.))
                    .h(px(26.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .when(selected, |this| this.bg(t.surface_active))
                    .when(!row.faint, |this| this.cursor_pointer())
                    .when_some(slot, |this, slot| {
                        // Hovering a submenu's row opens it; another row
                        // puts it away.
                        let opens = match &row.target {
                            Some(Target::Sub(sub)) => Some(*sub),
                            _ => None,
                        };
                        this.on_mouse_move(move |_, _, cx| {
                            let _ = hover.update(cx, |this, cx| {
                                if sub {
                                    if let Some((_, selected)) = &mut this.sub
                                        && *selected != slot
                                    {
                                        *selected = slot;
                                        cx.notify();
                                    }
                                    return;
                                }
                                let sub_now = match (opens, this.sub) {
                                    (Some(open), Some((shown, selected))) if open == shown => Some((shown, selected)),
                                    (Some(open), _) => Some((open, 0)),
                                    (None, _) => None,
                                };
                                if this.selected != slot || this.sub != sub_now {
                                    this.selected = slot;
                                    this.sub = sub_now;
                                    cx.notify();
                                }
                            });
                        })
                    })
                    .when_some(target.filter(|_| !row.faint), |this_row, target| {
                        this_row.on_click(move |_, window, cx| {
                            let target = target.clone();
                            let _ = this.update(cx, |this, cx| this.run(target, window, cx));
                        })
                    })
                    .map(|this| match row.glyph {
                        Glyph::None => this,
                        Glyph::Blank => this.child(div().flex_none().w(px(14.))),
                        Glyph::Icon(icon, size) => this.child(Icon::new(icon).size(px(size)).text_color(t.text_secondary)),
                        Glyph::Role(role) => this.child(kit::role_icon(role, 14., t)),
                        Glyph::File(name) => this.child(file_icon(std::path::Path::new(name), t.text_secondary, t).size(px(14.))),
                        Glyph::Logo(path, size) => this.child(Icon::default().path(path).size(px(size)).text_color(t.text_secondary)),
                    })
                    .child(div().flex_none().text_size(px(12.5)).text_color(text).whitespace_nowrap().child(row.label.clone()))
                    .when_some(row.detail.clone(), |this, detail| {
                        this.child(div().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_muted).child(detail))
                    })
                    .child(div().flex_1())
                    .when_some(row.trailing.clone(), |this, (text, good)| {
                        this.child(div().flex_none().text_size(px(11.5)).text_color(if good { t.green } else { t.text_muted }).child(text))
                    })
                    .when(row.check == Check::Mark, |this| this.child(kit::keys("✓", None, t)))
                    .when(row.check == Check::Icon, |this| {
                        this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.text_secondary))
                    })
                    .when(row.check == Check::Accent, |this| this.child(Icon::new(IconName::Check).size(px(14.)).text_color(t.blue)))
                    .when(row.check == Check::None && row.keys.is_some() && row.glyph_is_none(), |this| {
                        this.child(div().flex_none().w(px(14.)))
                    })
                    .when_some(row.keys.clone(), |this, keys| this.child(kit::keys(keys, None, t)))
                    .when(row.chevron, |this| this.child(Icon::new(IconName::ChevronRight).size(px(12.)).text_color(t.text_muted)))
                    .into_any_element()
            }
        }
    }

    fn render_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let listing = picker::listing(&self.query(cx), window, cx);
        if self.picker_reveal {
            match listing.list_row(self.selected) {
                // Just opened: the list scrolls only once it was laid out.
                Some(_) if self.picker_scroll.bounds() == Bounds::default() => cx.on_next_frame(window, |_, _, cx| cx.notify()),
                row => {
                    self.picker_reveal = false;
                    if let Some(row) = row {
                        self.picker_scroll.scroll_to_item(row);
                    }
                }
            }
        }
        let layer_top = self.layer.get().map_or(0., |layer| f32::from(layer.top()));
        let room = room_under_top_bar(f32::from(window.viewport_size().height), layer_top);
        let (pick, hover) = (self.this.clone(), self.this.clone());
        let on_pick: Rc<dyn Fn(picker::Pick, &mut Window, &mut App)> = Rc::new(move |pick_target, window, cx| {
            let _ = pick.update(cx, |this, cx| this.run(Target::Pick(pick_target), window, cx));
        });
        let on_hover: Rc<dyn Fn(usize, &mut Window, &mut App)> = Rc::new(move |ix, _, cx| {
            let _ = hover.update(cx, |this, cx| {
                if this.selected != ix {
                    this.selected = ix;
                    cx.notify();
                }
            });
        });
        picker::render(&listing, self.field(12.5, cx), self.selected, &self.picker_scroll, on_pick, on_hover, cx)
            .max_h(px(room))
            .key_context(picker::KEY_CONTEXT)
            .into_any_element()
    }

    fn render_agents(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let (needs, lines) = self.agent_rows(cx);
        let cost = self.cost_today(cx);
        let selected = self.selected;
        let mut slot = 0usize;
        let mut card = popup_card(340., &t).child(header(
            format!("Agents in {}", self.project_name(cx)),
            (cost > 0.).then(|| format!("${cost:.2} today")),
            &t,
        ));
        if !needs.is_empty() {
            let mut block = div().flex().flex_col().gap(px(6.)).pt(px(8.)).pb(px(9.)).px(px(12.)).bg(with_alpha(t.yellow, 0x0f));
            for need in needs {
                let ix = slot;
                slot += 1;
                let (allow, open) = (self.this.clone(), self.this.clone());
                let (target, answer) = (need.target(), need.answer());
                // A row with Allow names its whole command: it wraps, not cut.
                let whole = need.allows;
                let open_target = Target::OpenTask(need.session.clone());
                block = block.child(
                    div()
                        .id(("agents-popup-need", ix))
                        .role(accesskit::Role::ListItem)
                        .aria_label(format!("{}, needs you", need.title))
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .cursor_pointer()
                        .on_click(move |_, window, cx| {
                            let _ = open.update(cx, |this, cx| this.run(open_target.clone(), window, cx));
                        })
                        .child(kit::role_icon(need.role, 15., &t))
                        .child(div().min_w_0().when(!whole, |this| this.truncate()).text_size(px(12.)).text_color(t.text).child(need.title))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id(("agents-popup-allow", ix))
                                .role(accesskit::Role::Button)
                                .aria_label(answer)
                                .aria_selected(selected == ix)
                                .flex_none()
                                .py(px(3.))
                                .px(px(9.))
                                .rounded(px(6.))
                                .bg(t.primary)
                                .when(selected == ix, |this| this.border_1().border_color(t.blue).py(px(2.)).px(px(8.)))
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(t.on_primary)
                                .cursor_pointer()
                                .hover(|this| this.opacity(0.88))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    let _ = allow.update(cx, |this, cx| this.run(target.clone(), window, cx));
                                })
                                .child(answer),
                        ),
                );
            }
            card = card.child(block);
        }
        let mut list = div().flex().flex_col().gap(px(6.)).pt(px(9.)).pb(px(9.)).px(px(12.));
        if lines.is_empty() && slot == 0 {
            list = list.child(div().text_size(px(12.)).text_color(t.text_muted).child("No agents at work"));
        }
        for line in lines.into_iter().take(AGENT_ROWS) {
            let ix = slot;
            slot += 1;
            let open = self.this.clone();
            let target = Target::OpenTask(line.session.clone());
            list = list.child(
                div()
                    .id(("agents-popup-agent", ix))
                    .role(accesskit::Role::ListItem)
                    .aria_label(format!("{}, {}, {}", line.name, line.activity, line.task))
                    .aria_selected(selected == ix)
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .mx(px(-4.))
                    .px(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .when(selected == ix, |this| this.bg(t.surface_active))
                    .hover(|this| this.bg(t.surface_hover))
                    .on_click(move |_, window, cx| {
                        let _ = open.update(cx, |this, cx| this.run(target.clone(), window, cx));
                    })
                    .child(kit::role_icon(line.role, if line.role == Role::Worker { 13. } else { 15. }, &t))
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text).child(line.name))
                    // Paused: a pause mark and "paused" that the task's title
                    // doesn't squeeze out.
                    .when(line.paused, |this| this.child(Icon::new(IconName::Pause).size(px(12.)).text_color(t.text_secondary)))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .when(line.paused, |this| this.flex_none())
                            .text_size(px(12.))
                            .text_color(if line.paused { t.text_secondary } else { t.text_muted })
                            .child(line.activity),
                    )
                    .child(div().flex_1())
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child(line.task)),
            );
        }
        let (pause, open) = (self.this.clone(), self.this.clone());
        let pause_target = Self::pause_target(cx);
        let resume = matches!(pause_target, Target::ResumeAll);
        let icon = if resume { IconName::Play } else { IconName::Pause };
        // It pauses the shown project's tasks, and says so (#350).
        let label = pause_label(resume, &self.project_name(cx));
        let footer = footer(&t)
            .child(
                div()
                    .min_w_0()
                    .id("agents-popup-pause")
                    .role(accesskit::Role::Button)
                    .aria_label(label.clone())
                    .aria_selected(selected == slot)
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .when(selected == slot, |this| this.text_color(t.text))
                    .on_click(move |_, window, cx| {
                        let _ = pause.update(cx, |this, cx| this.run(pause_target.clone(), window, cx));
                    })
                    .child(Icon::new(icon).flex_none().size(px(14.)).text_color(t.text_secondary))
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text_secondary).child(label)),
            )
            .child(div().flex_1())
            .child(link("agents-popup-open", "Open Agents", selected == slot + 1, t.blue, move |window, cx| {
                let _ = open.update(cx, |this, cx| this.run(Target::OpenAgents, window, cx));
            }));
        card.child(list).child(footer).into_any_element()
    }

    fn render_problems(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let rows = self.problem_rows(cx);
        // The rows the keys walk (`targets`): a problem without a file has
        // none, so the footer's links come after the rows drawn.
        let count = rows.len();
        let (errors, warnings) = {
            let store = self.problems.read(cx);
            (store.errors(), store.warnings())
        };
        let total = errors + warnings;
        let sources = self.problems.read(cx).sources().join(", ");
        let age = crate::tasks::age(self.problems_changed.elapsed(), false);
        let when = if age == "now" { "just now".to_string() } else { format!("{age} ago") };
        let meta = if sources.is_empty() { None } else { Some(format!("{sources} · {when}")) };
        let title = if total == 0 {
            format!("No problems in {}", self.project_name(cx))
        } else {
            format!("{} in {}", plural(total, "problem", "problems"), self.project_name(cx))
        };
        let working = working_agents(cx);
        let selected = self.selected;
        let mut list = div().flex().flex_col().gap(px(5.)).pt(px(8.)).pb(px(9.)).px(px(12.));
        for (ix, row) in rows.into_iter().enumerate() {
            let open = self.this.clone();
            let target = Target::Problem(row.path.clone(), row.line, row.col);
            let file_name = file_name(&row.path);
            let on_it = working.iter().find(|(_, activity)| activity.contains(&file_name));
            list =
                list.child(
                    div()
                        .id(("problems-popup-row", ix))
                        .role(accesskit::Role::ListItem)
                        .aria_label(format!("{}, {}", row.message, row.place))
                        .aria_selected(selected == ix)
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .mx(px(-4.))
                        .px(px(4.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .when(selected == ix, |this| this.bg(t.surface_active))
                        .hover(|this| this.bg(t.surface_hover))
                        .on_click(move |_, window, cx| {
                            let _ = open.update(cx, |this, cx| this.run(target.clone(), window, cx));
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .child(if row.error {
                                    Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red)
                                } else {
                                    Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.yellow)
                                })
                                .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.text).child(row.message))
                                .child(div().flex_1())
                                .child(kit::keys(row.place, None, &t)),
                        )
                        .when_some(on_it, |this, (role, activity)| {
                            this.child(
                                div().flex().items_center().gap(px(6.)).pl(px(21.)).child(kit::role_icon(*role, 13., &t)).child(
                                    div().text_size(px(11.5)).text_color(t.text_muted).child(format!("{} is {activity}", role.label())),
                                ),
                            )
                        }),
                );
        }
        let (fix, open) = (self.this.clone(), self.this.clone());
        let footer = footer(&t)
            .child(
                div()
                    .id("problems-popup-fix")
                    .role(accesskit::Role::Button)
                    .aria_label("Fix all with AI")
                    .aria_selected(selected == count)
                    .when(total == 0, |this| this.aria_disabled(true))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .when(total == 0, |this| this.opacity(0.4))
                    .when(total > 0, |this| {
                        this.on_click(move |_, window, cx| {
                            let _ = fix.update(cx, |this, cx| this.run(Target::FixAll, window, cx));
                        })
                    })
                    .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.purple))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(t.purple)
                            .when(selected == count, |this| this.underline())
                            .child("Fix all with AI"),
                    ),
            )
            .child(div().flex_1())
            .child(link("problems-popup-open", "Open Problems", selected == count + 1, t.blue, move |window, cx| {
                let _ = open.update(cx, |this, cx| this.run(Target::OpenProblems, window, cx));
            }));
        popup_card(400., &t).child(header(title, meta, &t)).when(total > 0, |this| this.child(list)).child(footer).into_any_element()
    }

    fn render_status_branch(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let Some(current) = self.branches.as_ref().and_then(|branches| branches.current.clone()) else {
            let text = if self.branches.is_some() { "Not on a branch" } else { "Reading the branch…" };
            return popup_card(320., &t)
                .child(div().py(px(10.)).px(px(12.)).text_size(px(12.)).text_color(t.text_muted).child(text))
                .into_any_element();
        };
        let fetched = self.branches.as_ref().and_then(|branches| branches.fetched);
        let summary = branches::summary(&current, fetched, SystemTime::now());
        let selected = self.selected;
        let button = |ix: usize, op: Remote| {
            let this = self.this.clone();
            let primary = op == Remote::Push;
            div()
                .id(("status-branch-button", ix))
                .role(accesskit::Role::Button)
                .aria_label(op.label())
                .aria_selected(selected == ix)
                .flex_none()
                .py(px(3.))
                .px(px(9.))
                .rounded(px(6.))
                .text_size(px(12.))
                .cursor_pointer()
                .map(|this| {
                    if primary {
                        this.bg(t.primary).text_color(t.on_primary).font_weight(FontWeight::SEMIBOLD).hover(|this| this.opacity(0.88))
                    } else {
                        this.border_1().border_color(t.border_strong).text_color(t.text).hover(|this| this.bg(t.surface_hover))
                    }
                })
                .when(selected == ix, |this| this.border_1().border_color(t.blue))
                .when(self.busy.is_some(), |this| this.opacity(0.5))
                .when(self.busy.is_none(), |el| {
                    el.on_click(move |_, window, cx| {
                        let _ = this.update(cx, |this, cx| this.run(Target::Remote(op), window, cx));
                    })
                })
                .child(op.label())
        };
        popup_card(320., &t)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .py(px(10.))
                    .px(px(12.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_secondary))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(t.text)
                                    .child(current.name.clone()),
                            ),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(self.busy.map_or(summary, str::to_string))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .pt(px(4.))
                    .pb(px(10.))
                    .px(px(12.))
                    .child(button(0, Remote::Pull))
                    .child(button(1, Remote::Sync))
                    .child(div().flex_1())
                    .child(button(2, Remote::Push)),
            )
            .into_any_element()
    }

    fn render_go_to_line(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let lines = self.active_file(cx).map(|file| file.read(cx).editor().read(cx).text().lines_len()).unwrap_or(0);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .w(px(300.))
            .p(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 12., 32., 0xb0)])
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(with_alpha(t.blue, 0xcc))
                    .child(div().flex_none().text_size(px(12.)).text_color(t.text_muted).child("Go to line"))
                    .child(self.field(12.5, cx)),
            )
            .child(div().px(px(1.)).text_size(px(11.5)).text_color(t.text_muted).child(format!("Lines 1–{lines} · type 61:8 for a column")))
            .into_any_element()
    }

    fn render_language(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let Some(file) = self.active_file(cx) else {
            return Empty.into_any_element();
        };
        let current = indent::language_of(file.read(cx), cx).id;
        let auto = indent::language_detected(file.read(cx), cx);
        let detected = crate::panes::language_for(file.read(cx).path());
        let ids = self.language_ids(&self.query(cx), cx);
        let selected = self.selected;
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .w(px(280.))
            .p(px(6.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 12., 32., 0xb0)])
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .child(Icon::new(IconName::Search).size(px(14.)).text_color(t.text_muted))
                    .child(self.field(12., cx)),
            );
        let count = ids.len();
        for (ix, id) in ids.into_iter().enumerate() {
            let language = indent::language(id);
            let mut row = Row::new(
                if indent::sample_name(id).is_empty() { Glyph::Blank } else { Glyph::File(indent::sample_name(id)) },
                language.label,
                Target::Language(Some(id)),
            )
            .checked(id == current, Check::Icon);
            if id == detected {
                row = row.detail("detected");
            }
            card = card.child(self.list_row(ix, row, selected == ix, &t));
        }
        let mut auto_row = Row::new(Glyph::Blank, "Auto-detect", Target::Language(None));
        auto_row.trailing = Some((if auto { "on" } else { "off" }.into(), auto));
        card.child(div().flex_none().py(px(4.)).px(px(6.)).child(div().h(px(1.)).bg(t.surface_active)))
            .child(self.list_row(count, auto_row, selected == count, &t))
            .into_any_element()
    }

    /// A row of a list that isn't a menu (the language picker): the menu's
    /// row, its selection by `ix`.
    fn list_row(&self, ix: usize, row: Row, selected: bool, t: &Tokens) -> AnyElement {
        let (click, hover) = (self.this.clone(), self.this.clone());
        let target = row.target.clone();
        let line = Line::Row(Row { target: None, ..row });
        div()
            .id(("shell-list-row", ix))
            .on_mouse_move(move |_, _, cx| {
                let _ = hover.update(cx, |this, cx| {
                    if this.selected != ix {
                        this.selected = ix;
                        cx.notify();
                    }
                });
            })
            .when_some(target, |this, target| {
                this.on_click(move |_, window, cx| {
                    let target = target.clone();
                    let _ = click.update(cx, |this, cx| this.run(target, window, cx));
                })
            })
            .child(self.line(ix, &line, selected, None, false, t))
            .into_any_element()
    }

    /// Where the open popup goes, in the layer's coordinates.
    fn place(&self, popup: Popup, width: f32, window: &Window) -> Div {
        let layer = self.layer.get().unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), window.viewport_size()));
        let size = layer.size;
        let anchor = |slot: &Slot| slot.get().map(|bounds| Bounds { origin: bounds.origin - layer.origin, size: bounds.size });
        let clamp_left = |left: f32| left.clamp(EDGE, (f32::from(size.width) - width - EDGE).max(EDGE));
        let place = div().absolute();
        let top = f32::from(top_bar::HEIGHT) + GAP_UNDER_TOP_BAR;
        let bottom = f32::from(status_bar::HEIGHT) + GAP_OVER_STATUS_BAR;
        // The status bar's items are padded 6px each side (their pressed
        // fill); the popups line up with what they show.
        let inset = 6.;
        match popup {
            Popup::ProjectPicker => {
                let left = anchor(&self.anchors.project).map_or(44., |bounds| f32::from(bounds.left()));
                place.top(px(top)).left(px(clamp_left(left)))
            }
            Popup::Branches => {
                let right = anchor(&self.anchors.branch).map_or(f32::from(size.width) - 208., |bounds| f32::from(bounds.right()));
                place.top(px(top)).left(px(clamp_left(right - width)))
            }
            Popup::Settings => {
                // 3px under the gear, its right edge 8px past the gear's.
                let right = anchor(&self.anchors.settings).map_or(f32::from(size.width) - 160., |bounds| f32::from(bounds.right()) + 8.);
                place.top(px(f32::from(top_bar::HEIGHT) - 1.)).left(px(clamp_left(right - width)))
            }
            Popup::StatusBranch | Popup::Problems | Popup::Agents | Popup::Servers => {
                let slot = match popup {
                    Popup::StatusBranch => &self.anchors.status_branch,
                    Popup::Problems => &self.anchors.problems,
                    Popup::Servers => &self.anchors.servers,
                    _ => &self.anchors.agents,
                };
                let left = anchor(slot).map_or(14., |bounds| f32::from(bounds.left()) + inset);
                place.bottom(px(bottom)).left(px(clamp_left(left)))
            }
            Popup::Notifications => {
                // Under the bell, its right edge on the bell's.
                let right = anchor(&self.anchors.bell).map_or(f32::from(size.width) - 200., |bounds| f32::from(bounds.right()));
                place.top(px(f32::from(top_bar::HEIGHT) - 1.)).left(px(clamp_left(right - width)))
            }
            Popup::Spend | Popup::Suggestions => {
                let slot = if popup == Popup::Spend { &self.anchors.spend } else { &self.anchors.suggestions };
                let right = anchor(slot).map_or(f32::from(size.width) - EDGE, |bounds| f32::from(bounds.right()) - inset);
                place.bottom(px(bottom)).left(px(clamp_left(right - width)))
            }
            Popup::GoToLine | Popup::Indent | Popup::Language => {
                let slot = match popup {
                    Popup::GoToLine => &self.anchors.cursor,
                    Popup::Indent => &self.anchors.indent,
                    _ => &self.anchors.language,
                };
                // The last item (the language) is at the window's edge: its
                // popup takes the edge's inset instead.
                let right = match anchor(slot) {
                    Some(bounds) if popup != Popup::Language => f32::from(bounds.right()) - inset,
                    _ => f32::from(size.width) - EDGE,
                };
                place.bottom(px(bottom)).left(px(clamp_left(right - width)))
            }
        }
    }

    /// The anchor of `popup`'s item, in window coordinates.
    fn anchor_of(&self, popup: Popup) -> Option<Bounds<Pixels>> {
        let slot = match popup {
            Popup::ProjectPicker => &self.anchors.project,
            Popup::Branches => &self.anchors.branch,
            Popup::Settings => &self.anchors.settings,
            Popup::StatusBranch => &self.anchors.status_branch,
            Popup::Problems => &self.anchors.problems,
            Popup::Agents => &self.anchors.agents,
            Popup::GoToLine => &self.anchors.cursor,
            Popup::Indent => &self.anchors.indent,
            Popup::Language => &self.anchors.language,
            Popup::Notifications => &self.anchors.bell,
            Popup::Spend => &self.anchors.spend,
            Popup::Suggestions => &self.anchors.suggestions,
            Popup::Servers => &self.anchors.servers,
        };
        slot.get()
    }
}

fn working_agents(cx: &App) -> Vec<(Role, SharedString)> {
    tasks::tasks(cx)
        .into_iter()
        .flat_map(|task| task.agents.into_iter().filter(|agent| agent.working).map(|agent| (agent.role, agent.activity)))
        .collect()
}

/// A status bar popup's card.
fn popup_card(width: f32, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_col()
        .w(px(width))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_default)
        .rounded(px(10.))
        .shadow(vec![Tokens::drop_shadow(t, 12., 32., 0xb0)])
        .overflow_hidden()
}

/// A popup's header: its title and, right, what it says about it.
fn header(title: impl Into<SharedString>, meta: Option<String>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.))
        .pt(px(9.))
        .pb(px(7.))
        .px(px(12.))
        .child(div().min_w_0().truncate().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(t.text).child(title.into()))
        .child(div().flex_1())
        .children(meta.map(|meta| div().flex_none().text_size(px(11.5)).text_color(t.text_muted).child(meta)))
}

/// A popup's footer strip.
fn footer(t: &Tokens) -> Div {
    div().flex().flex_none().items_center().gap(px(12.)).pt(px(7.)).pb(px(8.)).px(px(12.)).bg(t.shade(0x26))
}

fn link(
    id: &'static str,
    label: &'static str,
    selected: bool,
    color: Hsla,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(accesskit::Role::Link)
        .aria_label(label)
        .aria_selected(selected)
        .flex_none()
        .text_size(px(12.))
        .text_color(color)
        .cursor_pointer()
        .when(selected, |this| this.underline())
        .hover(|this| this.underline())
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
}

impl Row {
    fn glyph_is_none(&self) -> bool {
        matches!(self.glyph, Glyph::None)
    }
}

impl Focusable for ShellPopups {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for ShellPopups {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let layer = div().absolute().top_0().left_0().size_full().child(probe(self.layer.clone()));
        let Some(popup) = self.open else {
            return layer.into_any_element();
        };
        let t = tokens(cx);
        let (width, body): (f32, AnyElement) = match popup {
            Popup::ProjectPicker => (f32::from(picker::WIDTH), self.render_picker(window, cx)),
            Popup::Branches if self.naming => (320., self.render_naming(cx)),
            Popup::Branches => {
                (320., self.menu("branch-menu", &self.branch_lines(cx), 320., Some(self.selected), false, &t).into_any_element())
            }
            Popup::Settings => (gear::WIDTH, self.render_gear(cx)),
            Popup::Indent => {
                (240., self.menu("indent-menu", &self.indent_lines(cx), 240., Some(self.selected), false, &t).into_any_element())
            }
            Popup::StatusBranch => (320., self.render_status_branch(cx)),
            Popup::Problems => (400., self.render_problems(cx)),
            // Requests waiting gather here, to answer from anywhere (sheet
            // 149755 "Several requests waiting"): a row for each the status
            // bar counts.
            Popup::Agents => {
                if tasks::counts(cx).needs == 0 {
                    (340., self.render_agents(cx))
                } else {
                    (380., crate::approvals::render_needs(cx))
                }
            }
            Popup::GoToLine => (300., self.render_go_to_line(cx)),
            Popup::Language => (280., self.render_language(cx)),
            Popup::Notifications => (crate::notify::centre::WIDTH, crate::notify::centre::render(self.this.clone(), window, cx)),
            Popup::Spend => (crate::spending::popover::WIDTH, crate::spending::popover::render_today(self.this.clone(), cx)),
            Popup::Suggestions => (crate::shell::suggestions::WIDTH, crate::shell::suggestions::render(self.this.clone(), window, cx)),
            Popup::Servers => (crate::servers::WIDTH, crate::servers::render_list(window, cx)),
        };
        let anchor = self.anchor_of(popup);
        let this = self.this.clone();
        let submenu = self.sub.map(|_| self.sub_bounds.clone());
        let placed = self.place(popup, width, window);
        let content = div()
            .id("shell-popup")
            .relative()
            .occlude()
            .key_context(if popup == Popup::ProjectPicker { picker::KEY_CONTEXT } else { "DoveShellPopup" })
            .when(!popup.has_field() && !self.naming, |this| this.track_focus(&self.focus))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .on_mouse_down_out(move |event: &MouseDownEvent, window, cx| {
                // A press on the popup's own item: its click toggles it. A
                // press in the gear's submenu (drawn beside the popover,
                // outside its bounds) is the submenu's; one in a menu the
                // bell's list opened is the menu's, and one in the
                // suggestions' model picker the picker's.
                if anchor.is_some_and(|anchor| anchor.contains(&event.position))
                    || submenu.as_ref().and_then(|slot| slot.get()).is_some_and(|bounds| bounds.contains(&event.position))
                    || crate::notify::centre::menu_open(cx)
                    || crate::ai::picker::holds(event.position, cx)
                {
                    return;
                }
                let _ = this.update(cx, |this, cx| this.close(window, cx));
            })
            .child(body);
        let offset_y = match popup {
            Popup::ProjectPicker | Popup::Branches | Popup::Settings | Popup::Notifications => -6.,
            _ => 6.,
        };
        let animated = crate::motion::pop_in(ElementId::NamedInteger("shell-popup-in".into(), self.open_generation), content, offset_y, cx);
        layer.child(placed.child(animated)).into_any_element()
    }
}

impl ShellPopups {
    /// The branch menu asking for a new branch's name.
    fn render_naming(&self, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let base = self
            .branches
            .as_ref()
            .and_then(|branches| branches.current.as_ref())
            .map_or_else(|| "HEAD".to_string(), |current| current.name.clone());
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .w(px(320.))
            .p(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border_default)
            .rounded(px(10.))
            .shadow(vec![Tokens::drop_shadow(&t, 14., 36., 0xb0)])
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .h(px(28.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .border_1()
                    .border_color(with_alpha(t.blue, 0xcc))
                    .child(Icon::new(IconName::GitBranch).size(px(14.)).text_color(t.text_muted))
                    .child(self.field(12.5, cx)),
            )
            .child(
                div()
                    .px(px(1.))
                    .text_size(px(11.5))
                    .text_color(t.text_muted)
                    .child(format!("From {base}, taking your changes along · Enter starts it")),
            )
            .into_any_element()
    }
}

/// How wide `text` draws in the UI font at `size`, from its glyphs' advances.
fn text_width(text: &str, size: f32, cx: &App) -> f32 {
    let system = cx.text_system();
    let font_id = system.resolve_font(&font(crate::theme::tokens(cx).ui_font.clone()));
    text.chars().map(|ch| system.advance(font_id, px(size), ch).map_or(size * 0.6, |advance| f32::from(advance.width))).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    /// #350: the popup's Pause all names the project it pauses, the one
    /// its title lists.
    #[test]
    fn pause_all_names_the_project_it_pauses() {
        assert_eq!(pause_label(false, "tetris-wasm"), "Pause all in tetris-wasm");
        assert_eq!(pause_label(true, "tetris-wasm"), "Resume all in tetris-wasm");
        assert_eq!(pause_label(false, ""), "Pause all", "no project open: every task");
    }

    #[test]
    fn a_popup_under_the_top_bar_ends_above_the_status_bar() {
        // dove's smallest window: 40 from the top, 34 left at the bottom.
        assert_eq!(room_under_top_bar(480., 0.), 406.);
        assert_eq!(room_under_top_bar(480., 10.), 396.);
        assert_eq!(room_under_top_bar(50., 0.), 0.);
    }

    #[test]
    fn keys_move_round_the_ends_and_start_from_nothing_picked() {
        assert_eq!(next_selection(NONE, 1, 4), 0);
        assert_eq!(next_selection(NONE, -1, 4), 3);
        assert_eq!(next_selection(3, 1, 4), 0);
        assert_eq!(next_selection(0, -1, 4), 3);
        assert_eq!(next_selection(1, 1, 4), 2);
    }

    #[test]
    fn go_to_line_takes_a_line_and_an_optional_column() {
        assert_eq!(parse_line("61", 132), Some((61, 0)));
        assert_eq!(parse_line(" 61:8 ", 132), Some((61, 8)));
        assert_eq!(parse_line("61,8", 132), Some((61, 8)));
        // Past the end: the last line.
        assert_eq!(parse_line("500", 132), Some((132, 0)));
        assert_eq!(parse_line("0", 132), None);
        assert_eq!(parse_line("x", 132), None);
        assert_eq!(parse_line("4:y", 132), None);
    }

    #[test]
    fn keys_skip_sections_separators_and_faint_rows() {
        let row = |faint| Line::Row(Row::new(Glyph::None, "a", Target::DetectIndent).faint(faint));
        let lines = vec![Line::Section("S".into()), row(false), Line::Separator, row(true), row(false)];
        assert_eq!(selectable(&lines), [1, 4]);
    }
}
