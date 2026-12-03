//! The Projects flight sheet, Ctrl+Shift+Space (frame 21594): the flight
//! sheet on its Projects tab. Open and recent projects grouped as Needs you,
//! Active and Idle, each with its live status (what its agents do, their
//! progress rings, its branch, changes and build), fuzzy-filtered by the
//! flight bar's input. Enter (or a click) switches to a project, Ctrl+Enter
//! (or Ctrl+click) opens it in a window of its own, Alt+1..9 jumps to an
//! open project. A folder path typed or pasted into the input (`C:\…`,
//! `~/…`, `\\wsl$\…`, an SSH host's) offers Open once it is found to be a
//! folder (checked off the UI thread), a git URL offers Clone (with git's
//! progress); below the projects: open a folder, and All projects.

use std::{
    cell::Cell,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, OutdentInline},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    ProjectShell, avatar, clone::CloneView, model, status::ProjectStatus,
};
use crate::{
    actions::{CommandList, CommandPalette, FileFinder},
    chrome::flight_bar::{bounds_probe, key_chip},
    motion::{self, Pace},
    theme::{Tokens, tokens},
};

/// Key context of the flight bar's input while the sheet is open.
pub const KEY_CONTEXT: &str = "DoveProjectsSheet";
/// How far below its resting place the sheet starts rising from.
const RISE: Pixels = px(16.);
/// Gap between the sheet and the flight bar.
const SHEET_GAP: Pixels = px(8.);
const SPRING_EPSILON: f32 = 0.01;
/// The rows' height and the sheet's 2px gap under each.
const ROW: f32 = 44.;
const ROW_GAP: f32 = 2.;
const ROW_FADE: Duration = Duration::from_millis(180);

/// What the shell hands the sheet.
#[derive(Clone, Default)]
pub struct SheetData {
    /// Open projects in pill order, then recent ones.
    pub statuses: Rc<[ProjectStatus]>,
    /// The shown project's pill index (none under All projects).
    pub shown: Option<usize>,
    pub clones: Vec<CloneView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Closed,
    Open,
    Closing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    All,
    Files,
    Commands,
    Projects,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::All, Tab::Files, Tab::Commands, Tab::Projects];

    fn label(self) -> &'static str {
        match self {
            Tab::All => "All",
            Tab::Files => "Files",
            Tab::Commands => "Commands",
            Tab::Projects => "Projects",
        }
    }

    /// The flight sheet tab this one hands over to.
    fn action(self) -> Option<Box<dyn Action>> {
        match self {
            Tab::All => Some(Box::new(CommandPalette)),
            Tab::Files => Some(Box::new(FileFinder)),
            Tab::Commands => Some(Box::new(CommandList)),
            Tab::Projects => None,
        }
    }
}

/// What a selectable row does.
#[derive(Clone)]
enum Target {
    /// Index into the statuses.
    Project(usize),
    Clone(String),
    /// A folder typed or pasted into the input.
    OpenPath(PathBuf),
    OpenFolder,
    AllProjects,
}

enum Row {
    Header(&'static str),
    Item { target: Target, slot: usize },
    /// A clone in progress (index into the clones).
    Cloning(usize),
}

pub struct ProjectSheet {
    this: WeakEntity<Self>,
    shell: WeakEntity<ProjectShell>,
    input: Entity<InputState>,
    phase: Phase,
    generation: u64,
    data: SheetData,
    rows: Vec<Row>,
    /// Row index of each selectable row.
    selectable: Vec<usize>,
    selected: usize,
    scroll: ScrollHandle,
    hovered_tab: Option<usize>,
    input_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    restore_focus: Option<FocusHandle>,
    reveal: u64,
    revealed_at: Instant,
    close_task: Option<Task<()>>,
    /// The query the rows were last built for.
    query: String,
    /// A path-like query and the folder it resolved to, checked off the
    /// UI thread (`None` while unchecked, or not a folder).
    path_check: Option<(String, Option<PathBuf>)>,
    path_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectSheet {
    pub fn new(shell: WeakEntity<ProjectShell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search projects, or paste a git URL to clone…"));
        let focus = input.read(cx).focus_handle(cx);
        let subscriptions = vec![
            cx.subscribe_in(&input, window, Self::on_input_event),
            // Another sheet or a pane took the keys: this one goes.
            cx.on_blur(&focus, window, |this, window, cx| {
                if this.phase == Phase::Open {
                    this.restore_focus = None;
                    this.close(window, cx);
                }
            }),
        ];
        Self {
            this: cx.weak_entity(),
            shell,
            input,
            phase: Phase::Closed,
            generation: 0,
            data: SheetData::default(),
            rows: Vec::new(),
            selectable: Vec::new(),
            selected: 0,
            scroll: ScrollHandle::new(),
            hovered_tab: None,
            input_bounds: Rc::default(),
            restore_focus: None,
            reveal: 0,
            revealed_at: Instant::now(),
            close_task: None,
            query: String::new(),
            path_check: None,
            path_task: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn is_open(&self) -> bool {
        self.phase == Phase::Open
    }

    /// New statuses (or clones): rebuild the rows, keeping the selection on
    /// the same project.
    pub fn set_data(&mut self, data: SheetData, cx: &mut Context<Self>) {
        self.data = data;
        if self.phase != Phase::Closed {
            let keep = self.selected_target();
            let query = self.input.read(cx).value();
            self.rebuild(&query);
            if let Some(Target::Project(ix)) = keep
                && let Some(root) = self.data.statuses.get(ix).map(|status| status.root.clone())
            {
                self.select_project(&root);
            }
            cx.notify();
        }
    }

    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        self.rebuild("");
        // Start on the shown project, as the frame does.
        let shown_slot = self
            .selectable
            .iter()
            .position(|row| matches!(&self.rows[*row], Row::Item { target: Target::Project(ix), .. } if Some(*ix) == self.data.shown));
        self.selected = shown_slot.unwrap_or(0);
        self.reveal = self.reveal.wrapping_add(1);
        self.revealed_at = Instant::now();
        if self.phase != Phase::Open {
            if self.phase == Phase::Closed {
                self.generation = self.generation.wrapping_add(1);
            }
            self.phase = Phase::Open;
            self.close_task = None;
            self.restore_focus = window.focused(cx);
        }
        self.input.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase != Phase::Open {
            return;
        }
        self.phase = Phase::Closing;
        self.hovered_tab = None;
        if let Some(focus) = self.restore_focus.take() {
            focus.focus(window, cx);
        }
        let settle = if cx.reduce_motion() {
            Duration::ZERO
        } else {
            let start = SpringState {
                position: 1.,
                velocity: 0.,
            };
            motion::duration(motion::spring_pop().settle_time(start, 0., SPRING_EPSILON), cx)
        };
        self.close_task = Some(cx.spawn(async move |this, cx| {
            if !settle.is_zero() {
                cx.background_executor().timer(settle).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.phase == Phase::Closing {
                    this.phase = Phase::Closed;
                    this.close_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn on_input_event(&mut self, _: &Entity<InputState>, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => {
                let query = self.input.read(cx).value();
                // Clearing the input on open isn't a new query.
                if query.as_ref() == self.query {
                    return;
                }
                self.rebuild(&query);
                self.selected = 0;
                self.check_path(&query, cx);
                cx.notify();
            }
            InputEvent::PressEnter { secondary, .. } => self.confirm(*secondary, window, cx),
            _ => {}
        }
    }

    fn selected_target(&self) -> Option<Target> {
        let row = *self.selectable.get(self.selected)?;
        match &self.rows[row] {
            Row::Item { target, .. } => Some(target.clone()),
            _ => None,
        }
    }

    fn select_project(&mut self, root: &std::path::Path) {
        if let Some(slot) = self.selectable.iter().position(|row| {
            matches!(&self.rows[*row], Row::Item { target: Target::Project(ix), .. }
                if self.data.statuses.get(*ix).is_some_and(|status| model::same_path(&status.root, root)))
        }) {
            self.selected = slot;
        }
    }

    fn rebuild(&mut self, query: &str) {
        self.query = query.to_string();
        let statuses = &self.data.statuses;
        let facts: Vec<model::Facts> = statuses
            .iter()
            .map(|status| model::Facts {
                name: status.name.to_string(),
                path: status.root.clone(),
                open: status.open,
                shown: status.open.is_some() && status.open == self.data.shown,
                needs_you: status.needs_you > 0,
                busy: status.busy(),
                opened: 0,
            })
            .collect();
        let mut rows = Vec::new();
        let mut selectable = Vec::new();
        let mut push = |rows: &mut Vec<Row>, target: Target| {
            selectable.push(rows.len());
            let slot = selectable.len() - 1;
            rows.push(Row::Item { target, slot });
        };
        // A git URL leads: cloning it is what Enter does; a folder's path
        // opens it.
        if model::is_git_url(query) {
            push(&mut rows, Target::Clone(model::clone_url(query)));
        }
        if let Some((checked, Some(path))) = &self.path_check
            && checked.trim() == query.trim()
        {
            push(&mut rows, Target::OpenPath(path.clone()));
        }
        let mut group = None;
        for (in_group, ix) in model::sheet_order(&facts, query) {
            if group != Some(in_group) {
                group = Some(in_group);
                rows.push(Row::Header(in_group.label()));
            }
            push(&mut rows, Target::Project(ix));
        }
        rows.push(Row::Header("More"));
        for ix in 0..self.data.clones.len() {
            rows.push(Row::Cloning(ix));
        }
        push(&mut rows, Target::OpenFolder);
        // Nothing to show live with no project open.
        if self.data.statuses.iter().any(|status| status.open.is_some()) {
            push(&mut rows, Target::AllProjects);
        }
        self.rows = rows;
        self.selectable = selectable;
        self.selected = self.selected.min(self.selectable.len().saturating_sub(1));
    }

    /// Whether a path-like query names a folder, looked up off the UI
    /// thread (a network or WSL path can take a while); the Open row shows
    /// once it does.
    fn check_path(&mut self, query: &str, cx: &mut Context<Self>) {
        let query = query.trim().to_string();
        if !model::looks_like_path(&query) {
            self.path_check = None;
            self.path_task = None;
            return;
        }
        if self.path_check.as_ref().is_some_and(|(checked, _)| *checked == query) {
            return;
        }
        self.path_check = None;
        let home = dove_home::home_dir();
        let checking = query.clone();
        let resolve = cx
            .background_executor()
            .spawn(async move { resolve_folder(&checking, home.as_deref()) });
        self.path_task = Some(cx.spawn(async move |this, cx| {
            let folder = resolve.await;
            let _ = this.update(cx, |this, cx| {
                this.path_task = None;
                if this.query.trim() != query {
                    return;
                }
                let found = folder.is_some();
                this.path_check = Some((query, folder));
                if found {
                    let current = this.query.clone();
                    this.rebuild(&current);
                    this.selected = 0;
                    cx.notify();
                }
            });
        }));
    }

    fn select_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.selectable.is_empty() {
            return;
        }
        let count = self.selectable.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
        self.scroll.scroll_to_item(self.selectable[self.selected]);
        cx.notify();
    }

    /// Run the selected row (`secondary`: Ctrl, a window of its own).
    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_target() else { return };
        let root = match &target {
            Target::Project(ix) => self.data.statuses.get(*ix).map(|status| (status.root.clone(), status.open)),
            _ => None,
        };
        self.close(window, cx);
        let shell = self.shell.clone();
        // The shell updates this sheet: never from inside this update.
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| match target {
                Target::Project(_) => {
                    let Some((root, open)) = root else { return };
                    match (secondary, open) {
                        (true, _) => shell.open_in_new_window(root, window, cx),
                        (false, Some(ix)) => shell.activate(ix, window, cx),
                        (false, None) => shell.open(root, window, cx),
                    }
                }
                Target::Clone(url) => shell.clone_repository(url, window, cx),
                Target::OpenPath(path) if secondary => shell.open_in_new_window(path, window, cx),
                Target::OpenPath(path) => shell.open(path, window, cx),
                Target::OpenFolder => shell.pick_folder(window, cx),
                Target::AllProjects => shell.show_dashboard(window, cx),
            });
        });
    }

    /// Close an open project, or forget a recent one.
    fn dismiss(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(status) = self.data.statuses.get(ix) else { return };
        let (root, open): (PathBuf, Option<usize>) = (status.root.clone(), status.open);
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| match open {
                Some(open) => shell.close(open, window, cx),
                None => shell.forget(&root, cx),
            });
        });
    }

    fn switch_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(action) = tab.action() else { return };
        self.close(window, cx);
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| shell.run_in_project(action, window, cx));
        });
    }

    /// The input, for the flight bar while the sheet is open: ↑/↓ move, Tab
    /// and Shift+Tab switch the flight sheet's tab, Enter opens, Esc closes.
    pub fn input_element(&self) -> AnyElement {
        let up = self.this.clone();
        let down = self.this.clone();
        let next_tab = self.this.clone();
        let previous_tab = self.this.clone();
        let escape = self.this.clone();
        div()
            .id("dove-projects-sheet-input")
            .key_context(KEY_CONTEXT)
            .relative()
            .flex_1()
            .min_w_0()
            .text_size(px(14.))
            .capture_action(move |_: &MoveUp, _, cx| {
                if let Some(sheet) = up.upgrade() {
                    cx.stop_propagation();
                    sheet.update(cx, |sheet, cx| sheet.select_by(-1, cx));
                }
            })
            .capture_action(move |_: &MoveDown, _, cx| {
                if let Some(sheet) = down.upgrade() {
                    cx.stop_propagation();
                    sheet.update(cx, |sheet, cx| sheet.select_by(1, cx));
                }
            })
            .capture_action(move |_: &IndentInline, window, cx| {
                if let Some(sheet) = next_tab.upgrade() {
                    cx.stop_propagation();
                    sheet.update(cx, |sheet, cx| sheet.switch_tab(Tab::All, window, cx));
                }
            })
            .capture_action(move |_: &OutdentInline, window, cx| {
                if let Some(sheet) = previous_tab.upgrade() {
                    cx.stop_propagation();
                    sheet.update(cx, |sheet, cx| sheet.switch_tab(Tab::Commands, window, cx));
                }
            })
            .on_action(move |_: &Escape, window, cx| {
                let _ = escape.update(cx, |sheet, cx| sheet.close(window, cx));
            })
            .child(Input::new(&self.input).appearance(false).text_size(px(14.)))
            .child(bounds_probe(self.input_bounds.clone()))
            .into_any_element()
    }

    fn render_tabs(&self, open: bool, t: &Rc<Tokens>, cx: &mut Context<Self>) -> impl IntoElement {
        let needs_you = self.data.statuses.iter().any(|status| status.needs_you > 0);
        let count = self.data.statuses.len();
        let hover_bg = t.hover_bg;
        h_flex()
            .relative()
            .flex_none()
            .w_full()
            .h(px(36.))
            .px(px(4.))
            .gap(px(4.))
            .children(Tab::ALL.into_iter().enumerate().map(|(ix, tab)| {
                let active = tab == Tab::Projects;
                let hovered = !active && self.hovered_tab == Some(ix);
                h_flex()
                    .id(("dove-projects-tab", ix))
                    .flex_none()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(9.))
                    .text_size(px(13.))
                    .line_height(px(16.))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { t.text } else { t.text_secondary })
                    .when(active, |tab| {
                        tab.bg(t.panel_bg).shadow(vec![
                            BoxShadow::new(px(0.), px(1.), t.shadow.opacity(0.4)).blur_radius(px(3.)),
                        ])
                    })
                    .child(tab.label())
                    .when(active && needs_you, |tab| {
                        tab.child(div().flex_none().size(px(6.)).rounded_full().bg(t.warning))
                    })
                    .when(open && !active, |el| {
                        el.cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| this.switch_tab(tab, window, cx)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                let next = if *hovered {
                                    Some(ix)
                                } else if this.hovered_tab == Some(ix) {
                                    None
                                } else {
                                    this.hovered_tab
                                };
                                if next != this.hovered_tab {
                                    this.hovered_tab = next;
                                    cx.notify();
                                }
                            }))
                    })
                    .with_spring(
                        ("dove-projects-tab-hover", ix),
                        SpringAnimation::new(motion::spring_move()).to(if hovered { 1f32 } else { 0f32 }),
                        move |tab, amount| {
                            if amount > 0.001 {
                                tab.bg(hover_bg.opacity(amount.clamp(0., 1.)))
                            } else {
                                tab
                            }
                        },
                    )
            }))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(t.text_muted)
                    .child(match count {
                        1 => "1 project".to_string(),
                        n => format!("{n} projects"),
                    }),
            )
    }

    fn render_footer(&self, t: &Tokens) -> impl IntoElement {
        let hint = |label: &'static str| div().flex_none().text_size(px(12.)).text_color(t.text_muted).child(label);
        let key_icon = |name: IconName| key_chip(Icon::new(name).size(px(11.)).text_color(t.text_secondary), t);
        h_flex()
            .flex_none()
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .gap(px(8.))
            .child(key_icon(IconName::ArrowUp))
            .child(key_icon(IconName::ArrowDown))
            .child(hint("move"))
            .child(div().flex_none().w(px(6.)))
            .child(key_icon(IconName::CornerDownLeft))
            .child(hint("switch"))
            .child(div().flex_none().w(px(6.)))
            .child(key_chip(concat!(crate::actions::secondary_name!(), " ↵"), t))
            .child(hint("new window"))
            .child(div().flex_1())
            .child(key_chip("Esc", t))
            .child(hint("close"))
    }

    fn render_row(&self, row_ix: usize, open: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let row = match &self.rows[row_ix] {
            Row::Header(label) => {
                return div()
                    .flex_none()
                    .w_full()
                    .h(px(28. + ROW_GAP))
                    .pt(px(10.))
                    .px(px(12.))
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.text_muted)
                    .child(*label)
                    .into_any_element();
            }
            Row::Cloning(ix) => {
                let Some(job) = self.data.clones.get(*ix) else {
                    return Empty.into_any_element();
                };
                h_flex()
                    .id(("dove-projects-cloning", *ix))
                    .w_full()
                    .h(px(ROW))
                    .px(px(10.))
                    .gap(px(12.))
                    .child(action_tile(IconName::GitBranch, &t))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(14.))
                            .text_color(t.text)
                            .child(format!("Cloning {}", job.name)),
                    )
                    .child(div().text_size(px(12.)).text_color(t.text_muted).child(job.phase.clone()))
                    .child(div().flex_1())
                    .child(progress_bar(job.progress, t.accent, 160., &t))
                    .child(
                        div()
                            .w(px(36.))
                            .text_right()
                            .font_family(t.mono_font.clone())
                            .text_size(px(11.))
                            .text_color(t.text_secondary)
                            .child(format!("{}%", (job.progress * 100.).round() as u32)),
                    )
                    .into_any_element()
            }
            Row::Item { target, slot } => {
                let selected = *slot == self.selected;
                let slot = *slot;
                let item = match target {
                    Target::Project(ix) => self.project_row(*ix, selected, &t, cx),
                    Target::OpenPath(path) => simple_row(
                        action_tile(IconName::FolderOpen, &t),
                        format!(
                            "Open {}",
                            path.file_name().map_or_else(|| path.to_string_lossy(), |name| name.to_string_lossy())
                        ),
                        path.to_string_lossy().into_owned(),
                        &t,
                    ),
                    Target::Clone(url) => simple_row(
                        action_tile(IconName::Download, &t),
                        format!("Clone {}", model::repo_name(url).unwrap_or_default()),
                        url.clone(),
                        &t,
                    ),
                    Target::OpenFolder => simple_row(
                        action_tile(IconName::FolderOpen, &t),
                        "Open folder…".into(),
                        "add a project from disk".into(),
                        &t,
                    ),
                    Target::AllProjects => simple_row(
                        action_tile(IconName::LayoutGrid, &t),
                        "All projects".into(),
                        "every open project, live".into(),
                        &t,
                    ),
                };
                // Selected rows take the accent tint; a project that needs you
                // keeps its amber wash underneath.
                let tint = t.accent.opacity(0.12);
                let rest = match target {
                    Target::Project(ix) if self.data.statuses.get(*ix).is_some_and(|status| status.needs_you > 0) => {
                        t.warning.opacity(0.08)
                    }
                    _ => tint.opacity(0.),
                };
                item.id(("dove-projects-row", row_ix))
                    .when(open, |row| {
                        let hover = self.this.clone();
                        let click = self.this.clone();
                        row.cursor_pointer()
                            .on_mouse_move(move |_, _, cx| {
                                let _ = hover.update(cx, |sheet, cx| {
                                    if sheet.selected != slot {
                                        sheet.selected = slot;
                                        cx.notify();
                                    }
                                });
                            })
                            .on_click(move |event, window, cx| {
                                let secondary = event.modifiers().secondary(cx);
                                let _ = click.update(cx, |sheet, cx| {
                                    sheet.selected = slot;
                                    sheet.confirm(secondary, window, cx);
                                });
                            })
                    })
                    .with_spring(
                        ("dove-projects-row-selected", row_ix),
                        SpringAnimation::new(motion::spring_move()).to(if selected { 1f32 } else { 0f32 }),
                        move |row, amount| row.bg(crate::panes::mix(rest, tint, amount.clamp(0., 1.))),
                    )
                    .into_any_element()
            }
        };
        let row = div().flex_none().w_full().pb(px(ROW_GAP)).child(row);
        // Rows stagger in when the sheet opens.
        let fade = motion::duration(ROW_FADE, cx);
        let total_window = motion::stagger(usize::MAX, cx) + fade;
        if self.revealed_at.elapsed() >= total_window {
            return row.into_any_element();
        }
        let delay = motion::stagger(row_ix, cx);
        let total = delay + fade;
        row.relative()
            .with_animation(
                ("dove-projects-row-in", (self.reveal << 16) ^ row_ix as u64),
                Animation::new(total).with_easing(ease_out_quint()),
                move |row, progress| {
                    let shown = motion::delayed(progress, delay, total);
                    row.opacity(shown).top(px(4.) * (1. - shown))
                },
            )
            .into_any_element()
    }

    /// One project: its tile and badge, name and what it is up to, its
    /// branch, changes and build, its agents' rings, Alt+N, and the close
    /// (open) or forget (recent) button on the selected row.
    fn project_row(&self, ix: usize, selected: bool, t: &Rc<Tokens>, cx: &mut Context<Self>) -> Div {
        let status = &self.data.statuses[ix];
        let shown = status.open.is_some() && status.open == self.data.shown;
        let group = if status.needs_you > 0 {
            model::Group::NeedsYou
        } else if status.busy() || shown {
            model::Group::Active
        } else {
            model::Group::Idle
        };
        let (detail, detail_color) = detail(status, shown, t);
        let mut row = h_flex()
            .w_full()
            .h(px(ROW))
            .px(px(10.))
            .gap(px(12.))
            .rounded(px(10.))
            .child(avatar::tile_with_badge(status, 28., 18., t.panel_bg, t))
            .child(
                div()
                    .flex_none()
                    .max_w(px(260.))
                    .truncate()
                    .text_size(px(14.))
                    .line_height(px(17.))
                    .text_color(t.text)
                    .when(shown, |name| name.font_weight(FontWeight::MEDIUM))
                    .child(status.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .line_height(px(15.))
                    .text_color(detail_color)
                    .child(detail),
            )
            .children(meta(status, t))
            .when(!status.agents.is_empty(), |row| {
                row.child(avatar::ring_row(&status.agents, 26., 18., cx, t))
            });
        if let Some(open) = status.open.filter(|open| *open < model::SLOTS) {
            row = row
                .child(key_chip("Alt", t))
                .child(key_chip(SharedString::from((open + 1).to_string()), t));
        }
        if selected {
            let tooltip = if status.open.is_some() { "Close project" } else { "Remove from recents" };
            let this = self.this.clone();
            row = row.child(
                div()
                    .id(("dove-projects-dismiss", ix))
                    .flex_none()
                    .size(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_color(t.text_muted)
                    .hover(|style| style.bg(t.hover_bg))
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let _ = this.update(cx, |sheet, cx| sheet.dismiss(ix, window, cx));
                    })
                    .child(Icon::new(IconName::X).size(px(14.))),
            );
        }
        if group == model::Group::Idle {
            row = row.opacity(0.7);
        }
        row
    }
}

/// What a project is up to, and its colour: what needs you, what its agents
/// do, what finished, else how long it has been idle.
fn detail(status: &ProjectStatus, shown: bool, t: &Tokens) -> (SharedString, Hsla) {
    use super::status::AgentState;
    if let Some(agent) = status.agents.iter().find(|agent| agent.state == AgentState::NeedsYou) {
        let ask = agent
            .approval
            .as_ref()
            .map(|approval| SharedString::from(approval.title.clone()))
            .unwrap_or_else(|| agent.activity.clone());
        return (format!("{} · {ask}", agent.info.name).into(), t.warning);
    }
    if let Some(agent) = status.agents.iter().find(|agent| agent.state == AgentState::Working) {
        let text = match agent.workers {
            0 => format!("{} · {}", agent.info.name, agent.activity),
            1 => format!("{} · {}, 1 worker running", agent.info.name, agent.activity),
            n => format!("{} · {}, {n} workers running", agent.info.name, agent.activity),
        };
        return (text.into(), t.text_muted);
    }
    if status.unseen > 0
        && let Some(agent) = status
            .agents
            .iter()
            .find(|agent| matches!(agent.state, AgentState::Done | AgentState::Failed))
    {
        let verb = if agent.state == AgentState::Failed { "failed" } else { "finished" };
        return (format!("{} {verb}: {}", agent.info.name, agent.name).into(), t.text_muted);
    }
    if shown {
        return ("this window".into(), t.text_muted);
    }
    if !status.has_layout {
        return ("no blocks yet".into(), t.text_muted);
    }
    let text = match status.last_change {
        Some(when) => format!("idle · last change {}", model::ago(when, super::status::now_secs())),
        None => "idle".into(),
    };
    (text.into(), t.text_muted)
}

/// The branch, changed files and build of a project, in mono.
fn meta(status: &ProjectStatus, t: &Tokens) -> Option<Div> {
    let mut parts = h_flex().flex_none().gap(px(8.)).font_family(t.mono_font.clone()).text_size(px(11.));
    let mut any = false;
    if let Some(build) = &status.build {
        any = true;
        let (icon, color, text) = match (build.success, build.progress) {
            (None, Some((done, Some(total)))) => (IconName::Hammer, t.accent, format!("{done}/{total}")),
            (None, _) => (IconName::Hammer, t.accent, build.job.label().to_lowercase()),
            (Some(true), _) => (IconName::CircleCheck, t.git_added, "built".into()),
            (Some(false), _) => (IconName::CircleX, t.danger, "failed".into()),
        };
        parts = parts.child(
            h_flex()
                .gap(px(4.))
                .text_color(color)
                .child(Icon::new(icon).size(px(11.)))
                .child(text),
        );
    }
    if let Some(tests) = status.tests.filter(|tests| tests.running || tests.failed > 0) {
        any = true;
        let (color, text) = if tests.running {
            (t.accent, "testing".to_string())
        } else {
            (t.danger, format!("{} failed", tests.failed))
        };
        parts = parts.child(
            h_flex()
                .gap(px(4.))
                .text_color(color)
                .child(Icon::new(IconName::FlaskConical).size(px(11.)))
                .child(text),
        );
    }
    if let Some(branch) = &status.branch {
        any = true;
        parts = parts.child(
            h_flex()
                .gap(px(4.))
                .text_color(t.text_muted)
                .child(Icon::new(IconName::GitBranch).size(px(11.)))
                .child(div().max_w(px(140.)).truncate().child(branch.clone()))
                .when_some(status.dirty.filter(|dirty| *dirty > 0), |el, dirty| {
                    el.child(div().text_color(t.git_modified).child(format!("±{dirty}")))
                }),
        );
    }
    any.then_some(parts)
}

/// The folder `text` names, when it is one: a local or WSL folder that
/// exists, or a folder on an SSH host in `~/.ssh/config` (the remote layer
/// connects when it opens). Blocking: run it off the UI thread.
fn resolve_folder(text: &str, home: Option<&std::path::Path>) -> Option<PathBuf> {
    let path = model::expand_path(text, home);
    if let Some((alias, _)) = dove_remote::host::split_ssh_path(&path) {
        let known = dove_remote::ssh_config::SshConfig::load_default()
            .aliases()
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&alias));
        return known.then_some(path);
    }
    path.is_dir().then_some(path)
}

/// The neutral tile of the sheet's action rows.
fn action_tile(icon: IconName, t: &Tokens) -> Div {
    div()
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.4))
        .bg(t.panel_bg)
        .border_1()
        .border_color(t.border_strong)
        .child(Icon::new(icon).size(px(15.)).text_color(t.text_secondary))
}

fn simple_row(tile: Div, label: String, detail: String, t: &Tokens) -> Div {
    h_flex()
        .w_full()
        .h(px(ROW))
        .px(px(10.))
        .gap(px(12.))
        .rounded(px(10.))
        .child(tile)
        .child(div().flex_none().text_size(px(14.)).text_color(t.text).child(label))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child(detail),
        )
}

/// A 4px progress bar `width` across.
pub fn progress_bar(fraction: f32, color: Hsla, width: f32, t: &Tokens) -> Div {
    div()
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(4.))
        .rounded(px(2.))
        .bg(t.border)
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h_full()
                .w(px(width * fraction.clamp(0., 1.)))
                .rounded(px(2.))
                .bg(color),
        )
}

impl Render for ProjectSheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.phase == Phase::Closed {
            return Empty.into_any_element();
        }
        let t = tokens(cx);
        let open = self.phase == Phase::Open;
        let playback = if motion::pace(cx) == Pace::Fast {
            SpringPlayback::Completed
        } else {
            SpringPlayback::Running
        };
        let rows: Vec<AnyElement> = (0..self.rows.len()).map(|ix| self.render_row(ix, open, cx)).collect();
        let sheet = v_flex()
            .id("dove-projects-sheet")
            .relative()
            .w(t.sheet_width)
            .h(t.sheet_max_height)
            .pt(px(10.))
            .px(px(10.))
            .pb(px(8.))
            .gap(px(2.))
            .rounded(t.radius_sheet)
            .backdrop_blur(t.glass_blur)
            .bg(t.glass_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(vec![BoxShadow::new(px(0.), px(20.), t.shadow).blur_radius(px(50.))])
            .font_family(t.ui_font.clone())
            .child(self.render_tabs(open, &t, cx))
            .child(
                v_flex()
                    .id("dove-projects-rows")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
            .child(self.render_footer(&t))
            .when(open, |sheet| {
                sheet.occlude().on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let in_input = this.input_bounds.get().is_some_and(|bounds| bounds.contains(&event.position));
                    if !in_input {
                        this.close(window, cx);
                    }
                }))
            });
        div()
            .child(sheet.with_spring(
                ("dove-projects-sheet-rise", self.generation),
                SpringAnimation::new(motion::spring_pop())
                    .to(if open { 1f32 } else { 0f32 })
                    .from(0f32)
                    .with_epsilon(SPRING_EPSILON)
                    .playback(playback),
                |sheet, shown| sheet.top(RISE * (1. - shown)).opacity(shown.clamp(0., 1.)),
            ))
            .into_any_element()
    }
}

/// The sheet placed over the flight bar, centred.
pub fn placed(sheet: &Entity<ProjectSheet>, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let bar_top = t.dock_bar_bottom + t.dock_bar_height;
    div()
        .absolute()
        .left_0()
        .right_0()
        .bottom(bar_top + SHEET_GAP)
        .flex()
        .justify_center()
        .child(sheet.clone())
        .into_any_element()
}

/// The blurred dimming over the workspace while the sheet is up (frame
/// 21594's scrim), under the flight bar.
pub fn scrim(sheet: &Entity<ProjectSheet>, cx: &App) -> Option<AnyElement> {
    let state = sheet.read(cx);
    if state.phase == Phase::Closed {
        return None;
    }
    let t = tokens(cx);
    let open = state.phase == Phase::Open;
    Some(
        div()
            .id("dove-projects-scrim")
            .absolute()
            .inset_0()
            .backdrop_blur(t.scrim_blur)
            .bg(t.scrim)
            .when(open, |scrim| scrim.occlude())
            .with_spring(
                ("dove-projects-scrim", state.generation),
                SpringAnimation::new(motion::spring_pop())
                    .to(if open { 1f32 } else { 0f32 })
                    .from(0f32)
                    .with_epsilon(SPRING_EPSILON),
                |scrim, shown| scrim.opacity(shown.clamp(0., 1.)),
            )
            .into_any_element(),
    )
}
