//! The path popover: a glass card that opens under a breadcrumb folder and
//! lists that folder as a small tree. Folders expand in place, files show
//! their file-type icon and git status, the current file is highlighted, and a
//! filter fuzzy-matches everything below the folder.
//!
//! Keyboard: ↑/↓ move, → expands (or opens a file), ← collapses or goes up a
//! level, ↵ opens, Ctrl+↵ opens in a split, Ctrl+B pins the folder as a Files
//! block, Esc dismisses. Directories are read on the background executor with
//! the explorer's reader, and the rows live in a `uniform_list`.

use std::{
    collections::{HashMap, HashSet},
    f32::consts::FRAC_PI_2,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use dove_git::{ChangeKind, RepoState};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    actions::ToggleExplorer,
    fuzzy, motion,
    panes::{
        explorer::{DirEntry, read_dir},
        file_icon, git_color,
    },
    theme::{Tokens, tokens},
};

const WIDTH: Pixels = px(330.);
const ROW_HEIGHT: Pixels = px(28.);
const ROW_RADIUS: Pixels = px(8.);
/// Space between a row's chevron, icon, label and trailing marks. The
/// window's rem is the UI font size, so spacing is spelled in pixels.
const ROW_GAP: Pixels = px(8.);
/// Space between the "up one level" row and the pinned row.
const PIN_SPACER: Pixels = px(18.);
/// A row plus the 1px gap below it.
const ROW_PITCH: Pixels = px(29.);
/// Rows visible before the list scrolls.
const MAX_VISIBLE_ROWS: usize = 11;
/// Indent per tree level.
const INDENT: Pixels = px(16.);
/// Filter results shown at most.
const FILTER_LIMIT: usize = 200;

/// Base durations, scaled by the pace in `motion::duration`.
const ROW_IN: Duration = Duration::from_millis(180);
const SELECT_FADE: Duration = Duration::from_millis(120);
const CHEVRON_TURN: Duration = Duration::from_millis(160);

#[derive(Clone, Debug)]
pub enum PathPopoverEvent {
    /// Open the file in the focused pane.
    Open(PathBuf),
    /// Open the file in a new split.
    OpenSplit(PathBuf),
    /// Pin the folder as a docked Files block.
    PinAsFilesBlock(PathBuf),
    /// Escape, a click outside, or nothing left to do.
    Dismissed,
}

struct Row {
    name: SharedString,
    /// Parent folder (relative to the popover's folder) of a filter result.
    detail: Option<SharedString>,
    path: PathBuf,
    depth: usize,
    is_dir: bool,
    expanded: bool,
    status: Option<ChangeKind>,
    current: bool,
}

/// Rows under `under` fade in, staggered, once their folder is loaded.
struct Appear {
    under: PathBuf,
    /// Set when the folder's entries arrive.
    started: Option<Instant>,
    /// Index of the first appearing row.
    first_row: usize,
}

/// A folder's chevron turning after it was expanded or collapsed.
struct Turn {
    path: PathBuf,
    expanded: bool,
    started: Instant,
}

pub struct PathPopover {
    dir: PathBuf,
    root: PathBuf,
    current: Option<PathBuf>,
    git: Option<Arc<RepoState>>,
    /// The project's file index (relative to `root`, `/` separators), used by
    /// the filter when the workspace provides it.
    index: Option<Arc<Vec<String>>>,
    anchor: Point<Pixels>,
    filter: Entity<InputState>,
    children: HashMap<PathBuf, Arc<[DirEntry]>>,
    loading: HashSet<PathBuf>,
    expanded: HashSet<PathBuf>,
    rows: Vec<Row>,
    filtering: bool,
    selected: usize,
    /// The previously selected row and when the selection moved, for the fade.
    selection_moved: Option<(usize, Instant)>,
    /// Select this path once it shows up in the rows.
    reveal: Option<PathBuf>,
    appear: Option<Appear>,
    turn: Option<Turn>,
    scroll: UniformListScrollHandle,
    // Precomputed labels.
    up_label: Option<SharedString>,
    pin_label: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PathPopoverEvent> for PathPopover {}

impl Focusable for PathPopover {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        Focusable::focus_handle(self.filter.read(cx), cx)
    }
}

fn ease_out(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// Progress of a timeline that began at `started` and lasts `total`.
fn progress(started: Instant, total: Duration) -> f32 {
    if total.is_zero() {
        return 1.;
    }
    (started.elapsed().as_secs_f32() / total.as_secs_f32()).min(1.)
}

fn status_of(git: Option<&RepoState>, path: &Path) -> Option<ChangeKind> {
    let git = git?;
    git.status_of(&dove_git::relative_path(&git.root, path)?)
}

/// `path` relative to `root` with `/` separators; empty for `root` itself.
fn slash_relative(root: &Path, path: &Path) -> String {
    dove_git::relative_path(root, path).unwrap_or_default()
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn kbd(label: &'static str, t: &Tokens) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(5.))
        .bg(t.raised_bg)
        .border_1()
        .border_color(t.border_strong)
        .font_family(t.mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(14.))
        .text_color(t.text_secondary)
        .child(label)
}

impl PathPopover {
    pub fn new(
        dir: PathBuf,
        root: PathBuf,
        current: Option<PathBuf>,
        git: Option<Arc<RepoState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx));
        filter.update(cx, |state, cx| state.focus(window, cx));
        let subscriptions = vec![cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild(cx);
            }
        })];

        // Unfold the folders down to the current file so it shows selected.
        let mut expanded = HashSet::new();
        let reveal = current.clone().filter(|file| file.starts_with(&dir) && *file != dir);
        if let Some(file) = &reveal {
            let mut parent = file.parent();
            while let Some(folder) = parent {
                if folder == dir || !folder.starts_with(&dir) {
                    break;
                }
                expanded.insert(folder.to_path_buf());
                parent = folder.parent();
            }
        }

        let mut this = Self {
            dir: PathBuf::new(),
            root,
            current,
            git,
            index: None,
            anchor: Point::default(),
            filter,
            children: HashMap::new(),
            loading: HashSet::new(),
            expanded,
            rows: Vec::new(),
            filtering: false,
            selected: 0,
            selection_moved: None,
            reveal,
            appear: None,
            turn: None,
            scroll: UniformListScrollHandle::new(),
            up_label: None,
            pin_label: SharedString::default(),
            _subscriptions: subscriptions,
        };
        this.enter_dir(dir, window, cx);
        this
    }

    /// Where the card's top-left corner sits, in window coordinates
    /// (typically the bottom-left of the clicked crumb).
    pub fn set_anchor(&mut self, origin: Point<Pixels>) {
        self.anchor = origin;
    }

    /// Fresh git status, for the status dots.
    pub fn set_git(&mut self, git: Option<Arc<RepoState>>, cx: &mut Context<Self>) {
        self.git = git;
        self.rebuild(cx);
    }

    /// The project's file index (`Project::files`), so the filter can match
    /// files in folders that were never expanded. Without it the filter
    /// matches the folders loaded so far.
    pub fn set_index(&mut self, files: Arc<Vec<String>>, cx: &mut Context<Self>) {
        self.index = Some(files);
        if self.filtering {
            self.rebuild(cx);
        }
    }

    /// Show `dir`, keeping expansions below it.
    fn enter_dir(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let name = display_name(&dir);
        self.filter.update(cx, |state, cx| {
            state.set_placeholder(format!("Filter in {name}…"), window, cx)
        });
        self.pin_label = format!("Open {name} as a Files block").into();
        self.up_label = dir
            .parent()
            .filter(|parent| dir != self.root && parent.starts_with(&self.root))
            .map(|parent| {
                let relative = slash_relative(&self.root, parent);
                if relative.is_empty() {
                    display_name(parent).into()
                } else {
                    relative.into()
                }
            });
        self.start_appear(dir.clone());
        self.dir = dir;
        self.selected = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.rebuild(cx);
    }

    fn start_appear(&mut self, under: PathBuf) {
        let started = self.children.contains_key(&under).then(Instant::now);
        self.appear = Some(Appear {
            under,
            started,
            first_row: 0,
        });
    }

    /// Read `dir` in the background (again, if it was read before; the old
    /// entries stay on screen until the fresh ones arrive).
    fn load(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.loading.insert(dir.clone()) {
            return;
        }
        let read = cx.background_executor().spawn({
            let dir = dir.clone();
            async move { read_dir(&dir) }
        });
        cx.spawn(async move |this, cx| {
            let entries = read.await;
            let _ = this.update(cx, |this, cx| {
                this.loading.remove(&dir);
                if let Some(appear) = &mut this.appear
                    && appear.under == dir
                    && appear.started.is_none()
                {
                    appear.started = Some(Instant::now());
                }
                let unchanged = this.children.get(&dir).is_some_and(|old| {
                    old.len() == entries.len()
                        && old
                            .iter()
                            .zip(&entries)
                            .all(|(a, b)| a.path == b.path && a.is_dir == b.is_dir)
                });
                if !unchanged {
                    this.children.insert(dir, entries.into());
                    this.rebuild(cx);
                }
            });
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let keep = self.rows.get(self.selected).map(|row| row.path.clone());
        let query = self.filter.read(cx).value();
        let query = query.trim();
        self.rows.clear();
        self.filtering = !query.is_empty();
        if self.filtering {
            self.push_matches(query);
        } else {
            let dir = self.dir.clone();
            self.push_dir(&dir, 0, cx);
        }

        if let Some(appear) = &mut self.appear {
            appear.first_row = if appear.under == self.dir {
                0
            } else {
                self.rows
                    .iter()
                    .position(|row| row.path == appear.under)
                    .map_or(0, |ix| ix + 1)
            };
        }

        let revealed = self
            .reveal
            .as_ref()
            .and_then(|path| self.rows.iter().position(|row| &row.path == path));
        let kept = keep.and_then(|path| self.rows.iter().position(|row| row.path == path));
        let previous = self.selected;
        self.selected = if let Some(ix) = revealed {
            self.reveal = None;
            self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
            ix
        } else if self.filtering {
            0
        } else {
            kept.unwrap_or(0)
        }
        .min(self.rows.len().saturating_sub(1));
        if self.selected != previous {
            self.selection_moved = Some((previous, Instant::now()));
        }
        cx.notify();
    }

    fn push_dir(&mut self, dir: &Path, depth: usize, cx: &mut Context<Self>) {
        let Some(entries) = self.children.get(dir).cloned() else {
            self.load(dir.to_path_buf(), cx);
            return;
        };
        for entry in entries.iter() {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            self.rows.push(Row {
                name: entry.name.clone(),
                detail: None,
                path: entry.path.clone(),
                depth,
                is_dir: entry.is_dir,
                expanded,
                status: if entry.is_dir {
                    None
                } else {
                    status_of(self.git.as_deref(), &entry.path)
                },
                current: self.current.as_ref() == Some(&entry.path),
            });
            if expanded {
                self.push_dir(&entry.path, depth + 1, cx);
            }
        }
    }

    fn push_matches(&mut self, query: &str) {
        // Candidates are paths relative to the popover's folder.
        let mut owned: Vec<String> = Vec::new();
        let index = self.index.clone();
        let candidates: Vec<&str> = if let Some(index) = &index {
            let mut prefix = slash_relative(&self.root, &self.dir);
            if !prefix.is_empty() {
                prefix.push('/');
            }
            index
                .iter()
                .filter_map(|file| file.strip_prefix(prefix.as_str()))
                .collect()
        } else {
            for (folder, entries) in &self.children {
                if !folder.starts_with(&self.dir) {
                    continue;
                }
                owned.extend(
                    entries
                        .iter()
                        .filter(|entry| !entry.is_dir)
                        .map(|entry| slash_relative(&self.dir, &entry.path)),
                );
            }
            owned.sort_unstable();
            owned.iter().map(String::as_str).collect()
        };

        for ix in fuzzy::rank(query, candidates.iter().copied(), true, FILTER_LIMIT) {
            let relative = candidates[ix];
            let (detail, name) = match relative.rsplit_once('/') {
                Some((folder, name)) => (Some(folder), name),
                None => (None, relative),
            };
            let path = self
                .dir
                .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
            self.rows.push(Row {
                name: SharedString::from(name.to_string()),
                detail: detail.map(|folder| SharedString::from(folder.to_string())),
                status: status_of(self.git.as_deref(), &path),
                current: self.current.as_ref() == Some(&path),
                path,
                depth: 0,
                is_dir: false,
                expanded: false,
            });
        }
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix == self.selected || ix >= self.rows.len() {
            return;
        }
        self.selection_moved = Some((self.selected, Instant::now()));
        self.selected = ix;
        self.scroll.scroll_to_item(ix, ScrollStrategy::Top);
        cx.notify();
    }

    fn set_expanded(&mut self, path: PathBuf, expanded: bool, cx: &mut Context<Self>) {
        let changed = if expanded {
            self.expanded.insert(path.clone())
        } else {
            self.expanded.remove(&path)
        };
        if !changed {
            return;
        }
        self.turn = Some(Turn {
            path: path.clone(),
            expanded,
            started: Instant::now(),
        });
        if expanded {
            self.start_appear(path.clone());
            // Re-read on open so the folder is current.
            self.load(path, cx);
        }
        self.rebuild(cx);
    }

    /// Click or ↵ on a row: folders toggle, files open.
    fn activate(&mut self, ix: usize, split: bool, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix) else {
            return;
        };
        let path = row.path.clone();
        if row.is_dir {
            let expanded = row.expanded;
            self.set_expanded(path, !expanded, cx);
        } else if split {
            cx.emit(PathPopoverEvent::OpenSplit(path));
        } else {
            cx.emit(PathPopoverEvent::Open(path));
        }
    }

    fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(parent) = self
            .dir
            .parent()
            .filter(|parent| self.dir != self.root && parent.starts_with(&self.root))
            .map(Path::to_path_buf)
        else {
            return;
        };
        // Land on the folder we came from, unfolded.
        let from = self.dir.clone();
        self.expanded.insert(from.clone());
        self.reveal = Some(from);
        self.enter_dir(parent, window, cx);
    }

    // These run in the capture phase, ahead of the filter input's own
    // bindings; a handled key stops there, an unhandled one reaches the input.

    fn move_up(&mut self, _: &MoveUp, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if !self.rows.is_empty() {
            self.select(self.selected.saturating_sub(1), cx);
        }
    }

    fn move_down(&mut self, _: &MoveDown, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if !self.rows.is_empty() {
            self.select((self.selected + 1).min(self.rows.len() - 1), cx);
        }
    }

    fn move_right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        // While filtering, the arrows move the caret.
        if self.filtering {
            return;
        }
        cx.stop_propagation();
        let Some(row) = self.rows.get(self.selected) else {
            return;
        };
        let path = row.path.clone();
        let depth = row.depth;
        match (row.is_dir, row.expanded) {
            (true, false) => self.set_expanded(path, true, cx),
            (true, true) => {
                if self.rows.get(self.selected + 1).is_some_and(|next| next.depth > depth) {
                    self.select(self.selected + 1, cx);
                }
            }
            (false, _) => cx.emit(PathPopoverEvent::Open(path)),
        }
    }

    fn move_left(&mut self, _: &MoveLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.filtering {
            return;
        }
        cx.stop_propagation();
        let Some(row) = self.rows.get(self.selected) else {
            self.go_up(window, cx);
            return;
        };
        let depth = row.depth;
        if row.is_dir && row.expanded {
            let path = row.path.clone();
            self.set_expanded(path, false, cx);
        } else if depth > 0
            && let Some(parent) = self.rows[..self.selected]
                .iter()
                .rposition(|candidate| candidate.depth < depth)
        {
            self.select(parent, cx);
        } else if depth == 0 {
            self.go_up(window, cx);
        }
    }

    fn confirm(&mut self, action: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        self.activate(self.selected, action.secondary, cx);
    }

    fn dismiss(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(PathPopoverEvent::Dismissed);
    }

    /// Ctrl+B (bound to `ToggleExplorer`) pins the folder instead while the
    /// popover has focus.
    fn pin(&mut self, _: &ToggleExplorer, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(PathPopoverEvent::PinAsFilesBlock(self.dir.clone()));
    }

    fn render_row(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let row = &self.rows[ix];

        // Selection fades in on the new row and out on the old one.
        let fade = motion::duration(SELECT_FADE, cx);
        let selection = match self.selection_moved {
            Some((previous, moved)) => {
                let p = ease_out(progress(moved, fade));
                if p < 1. {
                    window.request_animation_frame();
                }
                if ix == self.selected {
                    p
                } else if ix == previous {
                    1. - p
                } else {
                    0.
                }
            }
            None => (ix == self.selected) as u8 as f32,
        };

        // Staggered entrance of freshly listed rows.
        let entrance = self.appear.as_ref().and_then(|appear| {
            let started = appear.started?;
            if ix < appear.first_row || !row.path.starts_with(&appear.under) {
                return None;
            }
            let delay = motion::stagger(ix - appear.first_row, cx);
            let total = delay + motion::duration(ROW_IN, cx);
            let shown = ease_out(motion::delayed(progress(started, total), delay, total));
            if shown < 1. {
                window.request_animation_frame();
            }
            Some(shown)
        });

        let chevron_angle = if row.is_dir {
            let target = if row.expanded { 1. } else { 0. };
            let value = match &self.turn {
                Some(turn) if turn.path == row.path => {
                    let p = ease_out(progress(turn.started, motion::duration(CHEVRON_TURN, cx)));
                    if p < 1. {
                        window.request_animation_frame();
                    }
                    if turn.expanded { p } else { 1. - p }
                }
                _ => target,
            };
            Some(value * FRAC_PI_2)
        } else {
            None
        };

        let name_color = match (row.current, row.status) {
            (false, Some(kind)) => git_color(kind, &t),
            _ => t.text,
        };
        let icon = if row.is_dir {
            Icon::new(if row.expanded {
                IconName::FolderOpen
            } else {
                IconName::Folder
            })
            .text_color(t.text_secondary)
        } else {
            file_icon(&row.path, t.text_secondary, &t)
        };
        let selected = ix == self.selected;

        let body = h_flex()
            .id(ix)
            .relative()
            .h(ROW_HEIGHT)
            .pl(px(8.) + INDENT * row.depth as f32)
            .pr(px(8.))
            .gap(ROW_GAP)
            .rounded(ROW_RADIUS)
            .text_size(t.ui_size)
            .cursor_pointer()
            .map(|this| {
                if row.current {
                    this.bg(t.accent_tint)
                } else {
                    this.bg(t.hover_bg.opacity(selection))
                }
            })
            .map(|this| match chevron_angle {
                Some(angle) => this.child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(12.))
                        .rotate(radians(angle))
                        .text_color(t.text_muted),
                ),
                None => this.child(div().w(px(12.)).flex_none()),
            })
            .child(icon.size(px(15.)))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(name_color)
                    .when(row.current, |this| this.font_weight(FontWeight::MEDIUM))
                    .child(row.name.clone()),
            )
            .when(row.current, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child("open"),
                )
            })
            .when_some(row.detail.clone(), |this, detail| {
                this.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .child(detail),
                )
            })
            .child(div().flex_1())
            .when(selected && !self.filtering, |this| this.child(kbd("→", &t)))
            .when_some(row.status, |this, kind| {
                this.child(
                    div()
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(git_color(kind, &t)),
                )
            })
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.select(ix, cx);
                }
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let split = event.modifiers().secondary(cx);
                this.activate(ix, split, cx);
            }));

        let body = match entrance {
            Some(shown) if shown < 1. => body.opacity(shown).top(px((1. - shown) * -4.)),
            _ => body,
        };
        div().h(ROW_PITCH).pb(px(1.)).child(body).into_any_element()
    }

    fn render_list(&self, t: &Tokens, cx: &mut Context<Self>) -> AnyElement {
        let count = self.rows.len();
        if count == 0 {
            let loading = !self.filtering && self.loading.contains(&self.dir);
            return div()
                .h(ROW_PITCH)
                .flex()
                .items_center()
                .px(px(8.))
                .text_size(t.row_size)
                .text_color(t.text_muted)
                .when(!loading, |this| {
                    this.child(if self.filtering {
                        "No matching files"
                    } else {
                        "This folder is empty"
                    })
                })
                .into_any_element();
        }
        let height = ROW_PITCH * count.min(MAX_VISIBLE_ROWS) as f32;
        div()
            .w_full()
            .overflow_hidden()
            .child(
                uniform_list(
                    "path-popover-rows",
                    count,
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        range.map(|ix| this.render_row(ix, window, cx)).collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
            .with_spring(
                "path-popover-list-height",
                SpringAnimation::new(motion::spring_move()).to(height),
                |list, height| list.h(height),
            )
            .into_any_element()
    }
}

impl Render for PathPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let query_empty = !self.filtering && self.filter.read(cx).value().is_empty();

        // Drop finished timelines so steady frames do no animation work.
        if let Some((_, moved)) = self.selection_moved
            && progress(moved, motion::duration(SELECT_FADE, cx)) >= 1.
        {
            self.selection_moved = None;
        }
        if let Some(turn) = &self.turn
            && progress(turn.started, motion::duration(CHEVRON_TURN, cx)) >= 1.
        {
            self.turn = None;
        }
        if let Some(Appear {
            started: Some(started),
            ..
        }) = self.appear
        {
            let total = motion::stagger(usize::MAX, cx) + motion::duration(ROW_IN, cx);
            if progress(started, total) >= 1. {
                self.appear = None;
            }
        }

        let filter = h_flex()
            .w_full()
            .h(px(32.))
            .px(px(8.))
            .gap(ROW_GAP)
            .flex_none()
            .rounded(px(9.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.border)
            .text_size(t.row_size)
            .child(
                Icon::new(IconName::Search)
                    .size(px(14.))
                    .text_color(t.text_muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        Input::new(&self.filter)
                            .appearance(false)
                            .px_0()
                            .py_0()
                            .text_size(t.row_size),
                    ),
            )
            .when(query_empty, |this| this.child(kbd("type", &t)));

        let up_row = self.up_label.clone().map(|label| {
            h_flex()
                .id("path-popover-up")
                .w_full()
                .h(ROW_HEIGHT)
                .px(px(8.))
                .gap(ROW_GAP)
                .flex_none()
                .rounded(ROW_RADIUS)
                .text_size(t.ui_size)
                .cursor_pointer()
                .hover(|style| style.bg(t.hover_bg))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size(px(12.))
                        .text_color(t.text_muted),
                )
                .child(
                    Icon::new(IconName::Folder)
                        .size(px(15.))
                        .text_color(t.text_secondary),
                )
                .child(div().text_color(t.text).whitespace_nowrap().child(label))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(t.text_muted)
                        .whitespace_nowrap()
                        .child("up one level"),
                )
                .on_click(cx.listener(|this, _, window, cx| this.go_up(window, cx)))
        });

        let pin_row = h_flex()
            .id("path-popover-pin")
            .w_full()
            .h(px(32.))
            .px(px(10.))
            .gap(ROW_GAP)
            .flex_none()
            .rounded(ROW_RADIUS)
            .bg(t.raised_bg)
            .text_size(t.row_size)
            .cursor_pointer()
            .hover(|style| style.bg(t.hover_bg))
            .child(
                Icon::new(IconName::PanelLeft)
                    .size(px(14.))
                    .text_color(t.text_secondary),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_color(t.text)
                    .child(self.pin_label.clone()),
            )
            .child(kbd(crate::actions::secondary_name!(), &t))
            .child(kbd("B", &t))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.emit(PathPopoverEvent::PinAsFilesBlock(this.dir.clone()))
            }));

        let hint = |label: &'static str| {
            div()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(label)
        };
        let footer = h_flex()
            .w_full()
            .h(px(30.))
            .px(px(8.))
            .gap(px(6.))
            .flex_none()
            .child(kbd("↵", &t))
            .child(hint("open"))
            .child(kbd(concat!(crate::actions::secondary_name!(), " ↵"), &t))
            .child(hint("split"))
            .child(kbd("←", &t))
            .child(hint("up"));

        let card = v_flex()
            .id(("path-popover", cx.entity_id().as_u64()))
            .relative()
            .w(WIDTH)
            .p(px(6.))
            .gap(px(1.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .occlude()
            .capture_action(cx.listener(Self::move_up))
            .capture_action(cx.listener(Self::move_down))
            .capture_action(cx.listener(Self::move_left))
            .capture_action(cx.listener(Self::move_right))
            .capture_action(cx.listener(Self::confirm))
            .capture_action(cx.listener(Self::dismiss))
            .capture_action(cx.listener(Self::pin))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(PathPopoverEvent::Dismissed)))
            .child(filter)
            .child(div().h(px(2.)).flex_none())
            .child(self.render_list(&t, cx))
            .child(div().w_full().flex_none().p(px(4.)).child(div().h(px(1.)).bg(t.border)))
            .children(up_row)
            .child(div().h(PIN_SPACER).flex_none())
            .child(pin_row)
            .child(footer)
            // Rise from the crumb: fade in, drop into place and widen from
            // the anchor with a slight overshoot.
            .with_spring(
                ("path-popover-in", cx.entity_id().as_u64()),
                SpringAnimation::new(motion::spring_pop()).to(1f32).from(0f32),
                |card, p| {
                    card.opacity(p.clamp(0., 1.))
                        .top(px((1. - p) * -8.))
                        .w(WIDTH * (0.96 + 0.04 * p))
                },
            );

        deferred(
            anchored()
                .position(self.anchor)
                .snap_to_window_with_margin(px(8.))
                .child(card),
        )
        .with_priority(1)
    }
}
