//! The file explorer: a lazily loaded tree of the opened folder, with git
//! status dots and a fuzzy filter over the whole file index.
//!
//! Its right-click menus (on a file, on a folder, and on the empty area for
//! the folder itself) and its ⋯ menu hold the file operations: New file and
//! New folder open a name field in the tree where the item will appear
//! (Enter makes it, nested paths and all; Esc or a click elsewhere cancels;
//! a name that can't be used says why under the field), Rename (F2) edits
//! the name in place and open files follow it, Delete (Del) moves the item
//! to the Recycle Bin (the Trash on macOS) after asking, Duplicate copies it
//! beside itself. The tree is read again at once after each, with the new or
//! renamed item selected and in view. [`ops`] does the work without the UI.

mod ops;

pub(crate) use ops::moved;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
};

use dove_git::ChangeKind;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState, panel_handle, register_panel},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
#[cfg(automation)]
use serde_json::{Value, json};

use crate::{
    chrome::confirm::Confirm,
    fuzzy,
    panes::{HOVER_EASE, PaneDeps, SELECT_EASE, Tool, Tools, ease, ease_id, file_icon, git_color},
    project::{NoticeLevel, ProjectEvent},
    theme::{Tokens, tokens},
    workspace::notify,
};

pub const PANEL_NAME: &str = "dove.explorer";

/// The explorer's key context.
const CONTEXT: &str = "DoveExplorer";

actions!(
    explorer,
    [
        /// A new file in the selected folder (or the selected file's
        /// folder, or the project folder): a name field where it will be.
        NewFile,
        /// A new folder, placed as [`NewFile`] places a file.
        NewFolder,
        /// Rename the selected file or folder in place.
        RenameEntry,
        /// Move the selected file or folder to the Recycle Bin or the Trash, after asking.
        DeleteEntry,
    ]
);

/// The explorer's keys, and its builder for saved layouts.
pub fn register(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f2", RenameEntry, Some(CONTEXT)),
        KeyBinding::new("delete", DeleteEntry, Some(CONTEXT)),
        // A Mac's Delete key is backspace; Finder moves to the Trash with Cmd+Delete.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteEntry, Some(CONTEXT)),
    ]);
    register_panel(cx, PANEL_NAME, |_, window, cx| {
        let deps = cx.global::<PaneDeps>().clone();
        panel_handle(cx.new(|cx| ExplorerPanel::new(deps, window, cx)))
    });
}

/// Rows shown for a filter query at most.
const FILTER_LIMIT: usize = 500;
/// Height of a tree row.
const ROW_HEIGHT: Pixels = px(28.);
/// A row plus the 1px gap below it.
const ROW_PITCH: Pixels = px(29.);
/// Indent per tree level.
const INDENT: Pixels = px(16.);
/// A row's chevron column, the gap after it, the icon and the gap after
/// that: where its name starts.
const NAME_INSET: Pixels = px(12. + 8. + 15. + 8.);

/// One entry of a directory listing.
#[derive(Clone, Debug)]
pub(crate) struct DirEntry {
    pub name: SharedString,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// The entries of `path` (without `.git`), folders first, then by name
/// ignoring case. Empty when the folder can't be read.
pub(crate) fn read_dir(path: &Path) -> Vec<DirEntry> {
    // Folders on SSH hosts are listed over SFTP.
    if let Some(entries) = crate::remote::fs::read_dir(path) {
        return entries;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut entries: Vec<DirEntry> = entries
        .flatten()
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let path = entry.path();
            // The listing says what each entry is; only a link needs a look
            // at what it points to (one `stat` per file would cost seconds
            // in a folder like `target/debug/deps`).
            let is_dir = entry.file_type().is_ok_and(|kind| {
                kind.is_dir() || (kind.is_symlink() && path.is_dir())
            });
            DirEntry {
                name: entry.file_name().to_string_lossy().into_owned().into(),
                path,
                is_dir,
            }
        })
        .collect();
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    entries
}

/// What a row of the list is.
#[derive(Clone, Debug, PartialEq)]
enum RowKind {
    /// A file or folder.
    Entry,
    /// The name field of a new file or folder.
    NewName,
    /// Why the name typed in the row above can't be used.
    NameError(SharedString),
}

#[derive(Clone, Debug)]
struct Row {
    name: SharedString,
    /// Muted parent path shown in filter results.
    detail: Option<SharedString>,
    /// The entry's path; the folder a new item goes into for the other kinds.
    path: PathBuf,
    depth: usize,
    is_dir: bool,
    expanded: bool,
    kind: RowKind,
}

/// What the name field makes.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EditTarget {
    /// A new file or folder in `parent`.
    New { parent: PathBuf, folder: bool },
    /// The file or folder at `path`, renamed.
    Rename { path: PathBuf, is_dir: bool },
}

/// The open name field.
struct NameEdit {
    target: EditTarget,
    input: Entity<InputState>,
    /// Why the name last entered can't be used, shown under the field until
    /// the name changes.
    error: Option<SharedString>,
    /// The name `error` is about.
    refused: SharedString,
    _subscription: Subscription,
}

pub struct ExplorerPanel {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    filter: Entity<InputState>,
    expanded: HashSet<PathBuf>,
    children: HashMap<PathBuf, Vec<DirEntry>>,
    /// The periodic re-read of `children`, off the main thread. Dropped
    /// (cancelled) when `children` is cleared, so an older listing can't
    /// land on a newer one.
    rescan_task: Option<Task<()>>,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    /// The row under the pointer, for the eased hover.
    hovered: Option<usize>,
    /// Git status of changed files, by absolute path.
    statuses: HashMap<PathBuf, ChangeKind>,
    scroll: UniformListScrollHandle,
    tools: Tools,
    /// The name field of a new item or a rename.
    edit: Option<NameEdit>,
    _subscriptions: Vec<Subscription>,
}

impl ExplorerPanel {
    /// Refresh and collapse, for the header.
    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    pub fn new(deps: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files…"));
        let subscriptions = vec![
            cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.rebuild(cx);
                }
            }),
            cx.subscribe(&deps.project, |this, _, event: &ProjectEvent, cx| match event {
                ProjectEvent::RootChanged => {
                    this.children.clear();
                    this.rescan_task = None;
                    this.expanded.clear();
                    this.selected = None;
                    this.edit = None;
                    this.compute_git(cx);
                    this.rebuild(cx);
                }
                ProjectEvent::GitChanged => {
                    this.compute_git(cx);
                    cx.notify();
                }
                ProjectEvent::FilesChanged => this.rebuild(cx),
                ProjectEvent::Tick => this.rescan(cx),
            }),
        ];
        let weak = cx.weak_entity();
        let project = deps.project.clone();
        let tools: Tools = Rc::new([
            Tool {
                id: "explorer-refresh",
                icon: IconName::RefreshCw,
                label: "Refresh",
                run: Box::new({
                    let weak = weak.clone();
                    move |_, cx| {
                        project.update(cx, |project, cx| project.reindex(cx));
                        let _ = weak.update(cx, |this, cx| {
                            this.children.clear();
                            this.rescan_task = None;
                            this.rebuild(cx);
                        });
                    }
                }),
            },
            Tool {
                id: "explorer-collapse",
                icon: IconName::ChevronsDownUp,
                label: "Collapse folders",
                run: Box::new(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| this.collapse_all(cx));
                }),
            },
        ]);
        let mut this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            filter,
            expanded: HashSet::new(),
            children: HashMap::new(),
            rescan_task: None,
            rows: Vec::new(),
            selected: None,
            hovered: None,
            statuses: HashMap::new(),
            scroll: UniformListScrollHandle::new(),
            tools,
            edit: None,
            _subscriptions: subscriptions,
        };
        this.compute_git(cx);
        this.rebuild(cx);
        this
    }

    fn root(&self, cx: &App) -> PathBuf {
        self.deps.project.read(cx).root().to_path_buf()
    }

    /// Whether the folder is on an SSH host: its files are listed, but not
    /// created, renamed or deleted from here.
    fn read_only(&self, cx: &App) -> bool {
        crate::remote::fs::is_ssh_path(self.deps.project.read(cx).root())
    }

    fn children_of(&mut self, dir: &Path) -> Vec<DirEntry> {
        if let Some(children) = self.children.get(dir) {
            return children.clone();
        }
        let children = read_dir(dir);
        self.children.insert(dir.to_path_buf(), children.clone());
        children
    }

    /// Re-read every loaded directory in the background and rebuild if
    /// anything changed on disk.
    fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.rescan_task.is_some() {
            return;
        }
        let root = self.root(cx);
        // Collapsed directories are re-read when they are opened.
        let expanded = &self.expanded;
        self.children.retain(|dir, _| *dir == root || expanded.contains(dir));
        let dirs: Vec<PathBuf> = self.children.keys().cloned().collect();
        if dirs.is_empty() {
            return;
        }
        let read = cx.background_executor().spawn(async move {
            dirs.into_iter().map(|dir| {
                let fresh = read_dir(&dir);
                (dir, fresh)
            }).collect::<Vec<_>>()
        });
        self.rescan_task = Some(cx.spawn(async move |this, cx| {
            let read = read.await;
            let _ = this.update(cx, |this, cx| {
                this.rescan_task = None;
                let mut changed = false;
                for (dir, fresh) in read {
                    // A folder dropped meanwhile (collapsed, another root)
                    // is read again when it is shown.
                    let Some(old) = this.children.get_mut(&dir) else {
                        continue;
                    };
                    let stale = old.len() != fresh.len()
                        || old.iter().zip(&fresh).any(|(a, b)| a.path != b.path || a.is_dir != b.is_dir);
                    if stale {
                        *old = fresh;
                        changed = true;
                    }
                }
                if changed {
                    this.rebuild(cx);
                }
            });
        }));
    }

    /// Index the git status by path once, so rows look it up instead of
    /// scanning the status list every frame.
    fn compute_git(&mut self, cx: &App) {
        self.statuses.clear();
        let project = self.deps.project.read(cx);
        let (Some(git), Some(git_root)) = (project.git(), project.git_root()) else {
            return;
        };
        for file in &git.files {
            let Some(kind) = file.unstaged.or(file.staged) else {
                continue;
            };
            let path = git_root.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            self.statuses.insert(path, kind);
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        let root = self.root(cx);
        self.rows.clear();
        self.hovered = None;
        if query.trim().is_empty() {
            self.push_dir(&root, 0);
        } else {
            let files = self.deps.project.read(cx).files().clone();
            let ranked = fuzzy::rank(&query, files.iter().map(String::as_str), true, FILTER_LIMIT);
            for ix in ranked {
                let relative = &files[ix];
                let (dir, name) = match relative.rsplit_once('/') {
                    Some((dir, name)) => (Some(dir), name),
                    None => (None, relative.as_str()),
                };
                self.rows.push(Row {
                    name: SharedString::from(name.to_string()),
                    detail: dir.map(|dir| SharedString::from(dir.to_string())),
                    path: root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR)),
                    depth: 0,
                    is_dir: false,
                    expanded: false,
                    kind: RowKind::Entry,
                });
            }
        }
        // The reason a name can't be used, under its field.
        if let Some(error) = self.edit.as_ref().and_then(|edit| edit.error.clone())
            && let Some(ix) = self.field_row()
        {
            let row = &self.rows[ix];
            let error = Row {
                name: SharedString::default(),
                detail: None,
                path: row.path.clone(),
                depth: row.depth,
                is_dir: false,
                expanded: false,
                kind: RowKind::NameError(error),
            };
            self.rows.insert(ix + 1, error);
        }
        cx.notify();
    }

    fn push_dir(&mut self, dir: &Path, depth: usize) {
        // A new item's field comes first among the folder's entries.
        let new_here = self.edit.as_ref().and_then(|edit| match &edit.target {
            EditTarget::New { parent, folder } if parent == dir => Some(*folder),
            _ => None,
        });
        if let Some(folder) = new_here {
            self.rows.push(Row {
                name: SharedString::default(),
                detail: None,
                path: dir.to_path_buf(),
                depth,
                is_dir: folder,
                expanded: false,
                kind: RowKind::NewName,
            });
        }
        for entry in self.children_of(dir) {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            self.rows.push(Row {
                name: entry.name,
                detail: None,
                path: entry.path.clone(),
                depth,
                is_dir: entry.is_dir,
                expanded,
                kind: RowKind::Entry,
            });
            if expanded {
                self.push_dir(&entry.path, depth + 1);
            }
        }
    }

    /// The row showing the name field.
    fn field_row(&self) -> Option<usize> {
        let edit = self.edit.as_ref()?;
        self.rows.iter().position(|row| match &edit.target {
            EditTarget::New { .. } => row.kind == RowKind::NewName,
            EditTarget::Rename { path, .. } => row.kind == RowKind::Entry && &row.path == path,
        })
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix).filter(|row| row.kind == RowKind::Entry) else {
            return;
        };
        let (path, is_dir) = (row.path.clone(), row.is_dir);
        self.selected = Some(path.clone());
        if is_dir {
            if !self.expanded.remove(&path) {
                // Re-read on open so the folder is current.
                self.children.remove(&path);
                self.expanded.insert(path);
            }
            self.rebuild(cx);
        } else {
            let workspace = self.deps.workspace.clone();
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
            });
            cx.notify();
        }
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded.clear();
        self.rebuild(cx);
    }

    /// Expand the folders leading to `path` and select it.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.show(path, ScrollStrategy::Center, cx);
    }

    /// Expand the folders leading to `path`, select it and scroll to it.
    fn show(&mut self, path: &Path, strategy: ScrollStrategy, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let mut dir = path.parent();
        while let Some(parent) = dir {
            if parent == root || !parent.starts_with(&root) {
                break;
            }
            self.expanded.insert(parent.to_path_buf());
            dir = parent.parent();
        }
        self.selected = Some(path.to_path_buf());
        self.rebuild(cx);
        if let Some(ix) = self
            .rows
            .iter()
            .position(|row| row.kind == RowKind::Entry && row.path == path)
        {
            self.scroll.scroll_to_item(ix, strategy);
        }
    }

    /// The selected file or folder, if it is still listed.
    fn selected_entry(&self) -> Option<(PathBuf, bool)> {
        let selected = self.selected.as_ref()?;
        self.rows
            .iter()
            .find(|row| row.kind == RowKind::Entry && &row.path == selected)
            .map(|row| (row.path.clone(), row.is_dir))
    }

    // File operations.

    /// A new file or folder where the selection is ([`NewFile`], the ⋯ menu).
    fn new_at_selection(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected_entry();
        let root = self.root(cx);
        let parent = ops::target_folder(selected.as_ref().map(|(path, is_dir)| (path.as_path(), *is_dir)), &root);
        self.start_new(parent, folder, window, cx);
    }

    /// Open the name field for a new file or folder in `parent`, as the
    /// first entry of that folder (opened if it was closed).
    fn start_new(&mut self, parent: PathBuf, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        // The tree shows where the item goes; filter results don't.
        if !self.filter.read(cx).value().is_empty() {
            self.filter.update(cx, |filter, cx| filter.set_value("", window, cx));
        }
        let root = self.root(cx);
        let mut dir = Some(parent.as_path());
        while let Some(folder) = dir {
            if folder == root || !folder.starts_with(&root) {
                break;
            }
            self.expanded.insert(folder.to_path_buf());
            dir = folder.parent();
        }
        self.children.remove(&parent);
        // A path (`src/a.rs`) makes the folders on the way too.
        let placeholder = if folder { "Folder name or path" } else { "File name or path" };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        self.begin_edit(EditTarget::New { parent, folder }, input, None, window, cx);
    }

    /// Edit the name of `path` in its row, with its name up to the
    /// extension selected.
    fn start_rename(&mut self, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) || path == self.root(cx) {
            return;
        }
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let selection = 0..ops::stem_len(&name, is_dir);
        let input = cx.new(|cx| InputState::new(window, cx));
        input.update(cx, |input, cx| input.set_value(name, window, cx));
        self.selected = Some(path.clone());
        self.begin_edit(EditTarget::Rename { path, is_dir }, input, Some(selection), window, cx);
    }

    fn begin_edit(
        &mut self,
        target: EditTarget,
        input: Entity<InputState>,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => this.commit_edit(window, cx),
            // The reason goes once the name changes; the empty edit Enter
            // makes in a one-line field doesn't count.
            InputEvent::Change => {
                if let Some(edit) = &mut this.edit
                    && edit.error.is_some()
                    && edit.input.read(cx).value() != edit.refused
                {
                    edit.error = None;
                    this.rebuild(cx);
                }
            }
            // A click elsewhere cancels, as Esc does.
            InputEvent::Blur => this.cancel_edit(None, cx),
            InputEvent::Focus => {}
        });
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            if let Some(selection) = selection {
                input.set_selected_range(selection, cx);
            }
        });
        self.edit = Some(NameEdit {
            target,
            input,
            error: None,
            refused: SharedString::default(),
            _subscription: subscription,
        });
        self.rebuild(cx);
        if let Some(ix) = self.field_row() {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// Close the name field without making anything; with `window` (Esc),
    /// the explorer takes focus back.
    fn cancel_edit(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.edit.take().is_none() {
            return;
        }
        if let Some(window) = window {
            self.focus_handle.focus(window, cx);
        }
        self.rebuild(cx);
    }

    /// Make what the name field says: create the new item (and open a new
    /// file) or rename. A name that can't be used keeps the field open with
    /// the reason under it.
    fn commit_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.edit else {
            return;
        };
        let typed = edit.input.read(cx).value().to_string();
        let target = edit.target.clone();
        let done = match &target {
            EditTarget::New { parent, folder } => ops::resolve_name(&typed, parent, None).and_then(|path| {
                ops::create(&path, *folder)
                    .map(|()| path)
                    .map_err(|err| format!("Couldn't create it: {err}"))
            }),
            EditTarget::Rename { path, .. } => {
                let parent = path.parent().unwrap_or(path.as_path());
                ops::resolve_name(&typed, parent, Some(path)).and_then(|to| {
                    if &to == path {
                        return Ok(to);
                    }
                    std::fs::rename(path, &to)
                        .map(|()| to)
                        .map_err(|err| format!("Couldn't rename it: {err}"))
                })
            }
        };
        let made = match done {
            Ok(made) => made,
            Err(reason) => {
                if let Some(edit) = &mut self.edit {
                    edit.error = Some(reason.into());
                    edit.refused = typed.into();
                }
                self.rebuild(cx);
                if let Some(ix) = self.field_row() {
                    // The reason shows under the field.
                    self.scroll.scroll_to_item(ix + 1, ScrollStrategy::Nearest);
                }
                return;
            }
        };
        // Before focus moves: the field's blur finds nothing to cancel.
        self.edit = None;
        match target {
            EditTarget::New { folder, .. } => {
                self.changed(Some(&made), cx);
                if folder {
                    self.focus_handle.focus(window, cx);
                } else {
                    let workspace = self.deps.workspace.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.open_file(made, window, cx));
                    });
                }
            }
            EditTarget::Rename { path: from, .. } => {
                self.focus_handle.focus(window, cx);
                if from == made {
                    self.rebuild(cx);
                } else {
                    self.renamed(from, made, window, cx);
                }
            }
        }
    }

    /// `from` is `to` now: the tree keeps its open folders and selection,
    /// and file panes showing it (or a file in it) follow.
    fn renamed(&mut self, from: PathBuf, to: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = self
            .expanded
            .drain()
            .map(|path| ops::moved(&path, &from, &to).unwrap_or(path))
            .collect();
        self.changed(Some(&to), cx);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.follow_rename(&from, &to, window, cx));
        });
    }

    /// Ask, then move `path` to the Recycle Bin or the Trash ([`ops::BIN`])
    /// and close its file panes.
    fn delete(&mut self, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) || path == self.root(cx) {
            return;
        }
        let this = cx.weak_entity();
        let workspace = self.deps.workspace.clone();
        // After this update: the question reads the workspace's panes.
        window.defer(cx, move |window, cx| {
            let unsaved = workspace.upgrade().is_some_and(|workspace| {
                workspace
                    .read(cx)
                    .file_panels_under(&path, cx)
                    .iter()
                    .any(|panel| panel.read(cx).is_dirty())
            });
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let mut detail = if is_dir {
                format!("The folder and everything in it can be restored from {}.", ops::BIN)
            } else {
                format!("It can be restored from {}.", ops::BIN)
            };
            if unsaved {
                detail.push_str(" Unsaved changes in its open tabs are lost.");
            }
            let answer = Confirm::new(format!("Move {name} to {}?", ops::BIN))
                .detail(detail)
                .danger("Move")
                .cancel("Cancel")
                // Asked for by name, from the menu or Del: Enter moves it.
                .default_choice(0)
                .ask(window, cx);
            window
                .spawn(cx, async move |cx| {
                    if answer.await != Some(0) {
                        return;
                    }
                    let target = path.clone();
                    let moved = cx
                        .background_executor()
                        .spawn(async move { ops::recycle(&target) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| match moved {
                        Ok(()) => this.deleted(path, window, cx),
                        Err(err) => notify(
                            window,
                            cx,
                            NoticeLevel::Error,
                            format!("Could not move {name} to {}: {err}", ops::BIN),
                        ),
                    });
                })
                .detach();
        });
    }

    /// `path` went to the Recycle Bin or the Trash: the tree forgets it and its tabs close.
    fn deleted(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded.retain(|open| !open.starts_with(&path));
        if self.selected.as_ref().is_some_and(|selected| selected.starts_with(&path)) {
            self.selected = None;
        }
        self.changed(None, cx);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.close_files_under(&path, window, cx));
        });
    }

    /// Copy `path` beside itself (`name copy.ext`) and select the copy.
    fn duplicate(&mut self, path: PathBuf, is_dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) || path == self.root(cx) {
            return;
        }
        let copy = ops::copy_path(&path, is_dir, Path::exists);
        cx.spawn_in(window, async move |this, cx| {
            let target = copy.clone();
            let from = path.clone();
            let copied = cx
                .background_executor()
                .spawn(async move { ops::copy_recursive(&from, &target) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match copied {
                Ok(()) => this.changed(Some(&copy), cx),
                Err(err) => {
                    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    // A folder may be copied in part: show what is there.
                    this.changed(None, cx);
                    notify(window, cx, NoticeLevel::Error, format!("Could not duplicate {name}: {err}"));
                }
            });
        })
        .detach();
    }

    /// After a file operation: read the folders again and select `select`
    /// in view. The file index and git status catch up in the background.
    fn changed(&mut self, select: Option<&Path>, cx: &mut Context<Self>) {
        self.children.clear();
        self.rescan_task = None;
        self.deps.project.update(cx, |project, cx| {
            project.reindex(cx);
            project.refresh_git(cx);
        });
        match select {
            Some(path) => self.show(path, ScrollStrategy::Nearest, cx),
            None => self.rebuild(cx),
        }
    }

    /// Put `path` on the clipboard: absolute, or relative to the folder.
    fn copy_path(&self, path: &Path, relative: bool, cx: &mut App) {
        let text = if relative {
            match self.deps.project.read(cx).relative(path) {
                Some(relative) => relative,
                None => return,
            }
        } else {
            path.to_string_lossy().into_owned()
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// A terminal in `dir`.
    fn open_terminal(&self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.new_terminal_in(dir, window, cx));
        });
    }

    /// Open `path` in a split right of the current file.
    fn open_to_side(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_split(path, window, cx));
        });
    }

    /// The rows, selection and name field, for the automation's `state`.
    #[cfg(automation)]
    pub(crate) fn automation_state(&self, cx: &App) -> Value {
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|row| {
                let kind = match &row.kind {
                    RowKind::Entry => json!(if row.is_dir { "folder" } else { "file" }),
                    RowKind::NewName => json!("new"),
                    RowKind::NameError(reason) => json!({ "error": reason.as_ref() }),
                };
                json!({ "name": row.name.as_ref(), "path": row.path, "depth": row.depth, "kind": kind })
            })
            .collect();
        let edit = self.edit.as_ref().map(|edit| {
            let (kind, path) = match &edit.target {
                EditTarget::New { parent, folder: false } => ("new file", parent),
                EditTarget::New { parent, folder: true } => ("new folder", parent),
                EditTarget::Rename { path, .. } => ("rename", path),
            };
            let input = edit.input.read(cx);
            json!({
                "kind": kind,
                "path": path,
                "value": input.value().to_string(),
                "selection": [input.selected_range().start, input.selected_range().end],
                "error": edit.error.as_deref(),
            })
        });
        json!({ "rows": rows, "selected": self.selected, "edit": edit })
    }

    fn render_row(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let row = &self.rows[ix];
        if let RowKind::NameError(reason) = &row.kind {
            return render_error(row.depth, reason.clone(), &t);
        }
        // The name field, in place of the name.
        let field = self
            .edit
            .as_ref()
            .filter(|edit| match &edit.target {
                EditTarget::New { .. } => row.kind == RowKind::NewName,
                EditTarget::Rename { path, .. } => &row.path == path,
            })
            .map(|edit| (edit.input.clone(), edit.error.is_some()));
        // Folders carry no status of their own; only files get the dot.
        let status = if row.is_dir || row.kind != RowKind::Entry {
            None
        } else {
            self.statuses.get(&row.path).copied()
        };
        let selected = row.kind == RowKind::Entry && self.selected.as_ref() == Some(&row.path);
        let hovered = field.is_none() && self.hovered == Some(ix);
        let picked = ease(
            ease_id("explorer-row-selected", ix as u64),
            if selected { 1. } else { 0. },
            SELECT_EASE,
            window,
            cx,
        );
        let hover = ease(
            ease_id("explorer-row-hovered", ix as u64),
            if hovered && !selected { 1. } else { 0. },
            HOVER_EASE,
            window,
            cx,
        );
        let name_color = match (selected, status) {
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
        } else if row.kind == RowKind::NewName {
            // The icon of the file being named.
            let typed = field.as_ref().map(|(input, _)| input.read(cx).value().to_string()).unwrap_or_default();
            file_icon(Path::new(&typed), t.text_muted, &t)
        } else {
            file_icon(&row.path, t.text_muted, &t)
        };

        let name: AnyElement = match &field {
            Some((input, error)) => div()
                .flex_1()
                .min_w_0()
                .h(px(22.))
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .bg(t.raised_bg)
                .border_1()
                .border_color(if *error { t.danger } else { t.accent_border })
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.cancel_edit(Some(window), cx);
                        cx.stop_propagation();
                    }
                }))
                .child(
                    Input::new(input)
                        .small()
                        .appearance(false)
                        .px_0()
                        .text_size(t.ui_size),
                )
                .into_any_element(),
            None => div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(name_color)
                .when(selected, |this| this.font_weight(FontWeight::MEDIUM))
                .child(row.name.clone())
                .when_some(row.detail.clone(), |this, detail| {
                    this.child(
                        div()
                            .flex_none()
                            .ml(px(6.))
                            .text_size(t.row_size)
                            .text_color(t.text_muted)
                            .child(detail),
                    )
                })
                .into_any_element(),
        };

        let body = h_flex()
            .id(ix)
            .h(ROW_HEIGHT)
            .mx(px(6.))
            .pl(px(8.) + INDENT * row.depth as f32)
            .pr(px(8.))
            .gap(px(8.))
            .rounded(t.radius_control)
            .text_size(t.ui_size)
            .when(hover > 0.01, |this| this.bg(t.hover_bg.opacity(hover)))
            .when(picked > 0.01, |this| this.bg(t.accent_tint.opacity(picked)))
            .child(
                div().w(px(12.)).flex_none().when(row.is_dir && row.kind == RowKind::Entry, |this| {
                    this.child(
                        Icon::new(if row.expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall()
                        .text_color(t.text_muted),
                    )
                }),
            )
            .child(icon.size(px(15.)).flex_none())
            .child(name)
            .when_some(status, |this, kind| {
                this.child(
                    div()
                        .flex_none()
                        .size(px(6.))
                        .rounded_full()
                        .bg(git_color(kind, &t)),
                )
            });
        // The wrapper spans the list's width (a lone flex row would shrink to
        // its content and pull the status dot next to the name) and leaves
        // the 1px gap between rows.
        let wrapper = div().id(("explorer-row", ix)).w_full().h(ROW_PITCH).pb(px(1.));
        if field.is_some() || row.kind != RowKind::Entry {
            return wrapper.child(body).into_any_element();
        }
        let body = body
            .cursor_pointer()
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                let next = if *hovered {
                    Some(ix)
                } else if this.hovered == Some(ix) {
                    None
                } else {
                    this.hovered
                };
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            // The row a right-click menu is for shows selected, and F2 and
            // Del act on it once the menu closes.
            .on_mouse_down(MouseButton::Right, {
                let path = row.path.clone();
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    this.selected = Some(path.clone());
                    this.focus_handle.focus(window, cx);
                    cx.notify();
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus_handle.focus(window, cx);
                this.activate(ix, window, cx);
            }));
        let this = cx.weak_entity();
        let clicked = (row.path.clone(), row.is_dir);
        wrapper
            .child(body)
            .context_menu(move |menu, _, cx| entry_menu(&this, Some(clicked.clone()), menu, cx))
            .into_any_element()
    }

    /// "This folder is empty" (or no filter results), with New file and New
    /// folder for an empty folder.
    fn render_empty(&self, filtering: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let offer = !filtering && !self.read_only(cx);
        let button = |id: &'static str, icon: IconName, label: &'static str, folder: bool| {
            h_flex()
                .id(id)
                .gap(px(6.))
                .px(px(10.))
                .py(px(4.))
                .rounded(px(8.))
                .border_1()
                .border_color(t.border_strong)
                .text_size(px(12.))
                .text_color(t.text_secondary)
                .cursor_pointer()
                .hover(|style| style.bg(t.hover_bg).text_color(t.text))
                .child(Icon::new(icon).size(px(13.)))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let root = this.root(cx);
                    this.start_new(root, folder, window, cx);
                }))
        };
        v_flex()
            .px(px(16.))
            .py(px(12.))
            .gap(px(10.))
            .child(
                div()
                    .text_size(t.row_size)
                    .text_color(t.text_muted)
                    .child(if filtering {
                        "No matching files"
                    } else {
                        "This folder is empty"
                    }),
            )
            .when(offer, |this| {
                this.child(
                    h_flex()
                        .gap(px(6.))
                        .child(button("explorer-empty-new-file", IconName::FilePlus, "New file", false))
                        .child(button("explorer-empty-new-folder", IconName::FolderPlus, "New folder", true)),
                )
            })
    }
}

/// The row under a name field that says why the name can't be used.
fn render_error(depth: usize, reason: SharedString, t: &Tokens) -> AnyElement {
    div()
        .w_full()
        .h(ROW_PITCH)
        .pb(px(1.))
        .child(
            h_flex()
                .h(ROW_HEIGHT)
                .mx(px(6.))
                .ml(px(6.) + px(8.) + INDENT * depth as f32 + NAME_INSET - px(8.))
                .px(px(8.))
                .gap(px(6.))
                .rounded(t.radius_control)
                .bg(t.danger.opacity(0.12))
                .text_size(t.row_size)
                .text_color(t.danger)
                .child(Icon::new(IconName::CircleAlert).size(px(13.)).flex_none())
                .child(div().flex_1().min_w_0().truncate().child(reason)),
        )
        .into_any_element()
}

/// One item of a right-click menu that runs `run` on the explorer.
fn menu_item(
    this: &WeakEntity<ExplorerPanel>,
    label: &'static str,
    icon: IconName,
    run: impl Fn(&mut ExplorerPanel, &mut Window, &mut Context<ExplorerPanel>) + 'static,
) -> PopupMenuItem {
    let this = this.clone();
    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
        let _ = this.update(cx, |this, cx| run(this, window, cx));
    })
}

/// The right-click menu of a row (`clicked`: its path and whether it is a
/// folder) or of the empty area (`None`: the project folder). It lists only
/// what applies: Open to the side for files, Rename, Duplicate and Delete for
/// items, nothing that changes files on an SSH host.
fn entry_menu(
    this: &WeakEntity<ExplorerPanel>,
    clicked: Option<(PathBuf, bool)>,
    menu: PopupMenu,
    cx: &App,
) -> PopupMenu {
    let Some(explorer) = this.upgrade() else {
        return menu;
    };
    let explorer = explorer.read(cx);
    let root = explorer.root(cx);
    let read_only = explorer.read_only(cx);
    let relative = clicked
        .as_ref()
        .is_some_and(|(path, _)| explorer.deps.project.read(cx).relative(path).is_some());
    // Rename's F2 and Delete's Del show, and act, on the explorer.
    let mut menu = menu.action_context(explorer.focus_handle.clone());
    let (path, is_dir) = clicked.clone().unwrap_or((root.clone(), true));
    let folder = ops::target_folder(clicked.as_ref().map(|(path, is_dir)| (path.as_path(), *is_dir)), &root);

    if !is_dir {
        let path = path.clone();
        menu = menu
            .item(menu_item(this, "Open to the side", IconName::Columns2, move |this, window, cx| {
                this.open_to_side(path.clone(), window, cx)
            }))
            .separator();
    }
    if !read_only {
        let (file_folder, folder_folder) = (folder.clone(), folder.clone());
        menu = menu
            .item(menu_item(this, "New file…", IconName::FilePlus, move |this, window, cx| {
                this.start_new(file_folder.clone(), false, window, cx)
            }))
            .item(menu_item(this, "New folder…", IconName::FolderPlus, move |this, window, cx| {
                this.start_new(folder_folder.clone(), true, window, cx)
            }));
        if clicked.is_some() {
            let (rename, duplicate, delete) = (path.clone(), path.clone(), path.clone());
            menu = menu
                .separator()
                .item(
                    menu_item(this, "Rename…", IconName::PencilLine, move |this, window, cx| {
                        this.start_rename(rename.clone(), is_dir, window, cx)
                    })
                    .action(Box::new(RenameEntry)),
                )
                .item(menu_item(this, "Duplicate", IconName::CopyPlus, move |this, window, cx| {
                    this.duplicate(duplicate.clone(), is_dir, window, cx)
                }))
                .item(
                    menu_item(this, "Delete", IconName::Trash, move |this, window, cx| {
                        this.delete(delete.clone(), is_dir, window, cx)
                    })
                    .action(Box::new(DeleteEntry)),
                );
        }
        menu = menu.separator();
    }
    let absolute = path.clone();
    menu = menu.item(menu_item(this, "Copy path", IconName::Link, move |this, _, cx| {
        this.copy_path(&absolute, false, cx)
    }));
    if relative {
        let relative = path.clone();
        menu = menu.item(menu_item(this, "Copy relative path", IconName::Link2, move |this, _, cx| {
            this.copy_path(&relative, true, cx)
        }));
    }
    if !read_only {
        let shown = path.clone();
        let terminal = if is_dir { path.clone() } else { folder };
        menu = menu
            .separator()
            .item(menu_item(this, ops::REVEAL, IconName::ExternalLink, move |_, _, cx| {
                // The project folder opens; anything else is selected in
                // its folder.
                if clicked.is_some() {
                    cx.reveal_path(&shown);
                } else {
                    cx.open_with_system(&shown);
                }
            }))
            .item(menu_item(this, "Open in terminal", IconName::SquareTerminal, move |this, window, cx| {
                this.open_terminal(terminal.clone(), window, cx)
            }));
    }
    menu
}

impl EventEmitter<PanelEvent> for ExplorerPanel {}

impl Focusable for ExplorerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ExplorerPanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ExplorerPanel {
    fn tab_name(&self, cx: &App) -> Option<SharedString> {
        Some(self.deps.project.read(cx).name())
    }

    /// "Files" and the folder's name. Colour and weight come from the tab.
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(8.))
            .child("Files")
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(t.text_muted)
                    .child(self.deps.project.read(cx).name()),
            )
    }

    /// Shown while the file index is being built (the status bar's
    /// "indexing files…").
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let t = tokens(cx);
        self.deps.project.read(cx).is_indexing().then(|| {
            div()
                .text_size(t.status_size)
                .text_color(t.text_muted)
                .child("indexing…")
        })
    }

    /// New file and New folder, where the selection is.
    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        if self.read_only(cx) {
            return menu;
        }
        menu.menu_with_icon("New file…", IconName::FilePlus, Box::new(NewFile))
            .menu_with_icon("New folder…", IconName::FolderPlus, Box::new(NewFolder))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.rows.len();
        let empty = count == 0;
        let query = self.filter.read(cx).value();
        let query_empty = query.is_empty();
        let filtering = !query.trim().is_empty();
        let this = cx.weak_entity();

        v_flex()
            .id("dove-explorer")
            .key_context(CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .on_action(cx.listener(|this, _: &NewFile, window, cx| this.new_at_selection(false, window, cx)))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| this.new_at_selection(true, window, cx)))
            .on_action(cx.listener(|this, _: &RenameEntry, window, cx| {
                if this.edit.is_none()
                    && let Some((path, is_dir)) = this.selected_entry()
                {
                    this.start_rename(path, is_dir, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DeleteEntry, window, cx| {
                if this.edit.is_none()
                    && let Some((path, is_dir)) = this.selected_entry()
                {
                    this.delete(path, is_dir, window, cx);
                }
            }))
            .child(
                div().px(px(6.)).pb(px(6.)).child(
                    h_flex()
                        .h(px(32.))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(9.))
                        .bg(t.raised_bg)
                        .border_1()
                        .border_color(t.border)
                        .child(Icon::new(IconName::Search).small().text_color(t.text_muted))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.filter)
                                    .small()
                                    .appearance(false)
                                    .cleanable(true)
                                    .px_0()
                                    .text_size(t.row_size),
                            ),
                        )
                        .when(query_empty, |this| {
                            this.child(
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
                                    .child("type"),
                            )
                        }),
                ),
            )
            .child(
                // The area under the rows is the folder itself: its
                // right-click menu makes things at the top level.
                div()
                    .id("explorer-area")
                    .flex_1()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| this.focus_handle.focus(window, cx)),
                    )
                    .when(empty, |this| this.child(self.render_empty(filtering, cx)))
                    .when(!empty, |this| {
                        this.child(
                            uniform_list(
                                "explorer-rows",
                                count,
                                cx.processor(|this, range: Range<usize>, window, cx| {
                                    range
                                        .map(|ix| this.render_row(ix, window, cx))
                                        .collect::<Vec<_>>()
                                }),
                            )
                            .size_full()
                            .pb(px(4.))
                            .track_scroll(&self.scroll),
                        )
                    })
                    .context_menu(move |menu, _, cx| entry_menu(&this, None, menu, cx)),
            )
    }
}
