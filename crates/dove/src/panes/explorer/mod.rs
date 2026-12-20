//! The sidebar's Files tab: a lazily loaded tree of the opened folder
//! ("Dove IDE · Code view", "File tree · interactions"). Rows are 24px,
//! folders open with a chevron, files wear their type's icon, git's letter
//! (M, A, U, D, R) and the mark of an agent in them ("✎ Worker"); a closed
//! folder says how many files in it changed and which agent is inside.
//!
//! What it does: click selects and opens (Ctrl+click and Shift+click pick
//! several), the arrow keys move and open folders, typing jumps to a name.
//! New file and New folder open a name field where the item will be, with a
//! hint under it (Enter makes it, nested paths and all; Esc or a click
//! elsewhere cancels). Rename (F2) edits the name in place with the
//! extension left out of the selection, and open files follow it. Delete
//! (Del) moves to the Recycle Bin (the Trash on macOS and Linux) after asking.
//! Dragging rows onto a folder moves them there (the folder lights up and
//! a hint says where they go; Esc cancels), files dropped from the system
//! are copied in. Ctrl+X or Ctrl+C and then Ctrl+V move or copy the
//! selected items into the selected folder (a cut item shows dimmed until
//! it is pasted; Esc forgets the cut). Right-click menus hold the file and
//! folder actions, then AI and agents, then Git. Hovering an agent's label
//! shows what it is doing there, with Keep, Review and Open chat. A folder
//! that can't be read says why on its row, with Retry. [`ops`] does the
//! file work without the UI.

mod card;
mod menus;
mod ops;
mod render;

pub(crate) use ops::moved;

use std::{
    collections::{HashMap, HashSet},
    io,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use dove_git::ChangeKind;
use dove_os::trash;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
#[cfg(automation)]
use serde_json::{Value, json};

use crate::{
    chrome::confirm::Confirm,
    kit::{Menu, MenuEvent, MenuItem, Role},
    lsp::file_renames::{self, FileMove, RenameEdits},
    panes::PaneDeps,
    project::{NoticeLevel, ProjectEvent},
    tasks::{self, FileMark},
    workspace::notify,
};

/// The tree's key context.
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
        /// Move the selected files and folders to the Recycle Bin or the Trash, after asking.
        DeleteEntry,
        /// Open the selected file in a split beside the current one.
        OpenToSide,
        /// Copy the selected items' absolute paths.
        CopyPath,
        /// Cut the selected items: Paste moves them.
        CutEntries,
        /// Copy the selected items: Paste copies them.
        CopyEntries,
        /// Move or copy what was cut or copied into the selected folder (or
        /// the selected file's folder).
        PasteEntries,
        /// Search the selected folder (or the selected file's folder).
        SearchInFolder,
        /// Move the selection up or down a row; with Shift, widen it.
        SelectPrevious,
        SelectNext,
        ExtendPrevious,
        ExtendNext,
        /// Close the selected folder, or go to the folder of the selection.
        CollapseOrParent,
        /// Open the selected folder, or go into it.
        ExpandOrChild,
        /// Open the selected file, or open or close the selected folder.
        OpenSelected,
        /// Stop a drag, close a menu or a card.
        CancelTree,
    ]
);

/// The tree's keys.
pub fn register(cx: &mut App) {
    let context = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("f2", RenameEntry, context),
        KeyBinding::new("delete", DeleteEntry, context),
        // A Mac's Delete key is backspace; Finder moves to the Trash with Cmd+Delete.
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-backspace", DeleteEntry, context),
        KeyBinding::new("ctrl-enter", OpenToSide, context),
        KeyBinding::new("shift-alt-c", CopyPath, context),
        KeyBinding::new("ctrl-alt-n", NewFile, context),
        KeyBinding::new("shift-alt-f", SearchInFolder, context),
        KeyBinding::new("ctrl-x", CutEntries, context),
        KeyBinding::new("ctrl-c", CopyEntries, context),
        KeyBinding::new("ctrl-v", PasteEntries, context),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-x", CutEntries, context),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", CopyEntries, context),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", PasteEntries, context),
        KeyBinding::new("up", SelectPrevious, context),
        KeyBinding::new("down", SelectNext, context),
        KeyBinding::new("shift-up", ExtendPrevious, context),
        KeyBinding::new("shift-down", ExtendNext, context),
        KeyBinding::new("left", CollapseOrParent, context),
        KeyBinding::new("right", ExpandOrChild, context),
        KeyBinding::new("enter", OpenSelected, context),
        KeyBinding::new("escape", CancelTree, context),
    ]);
}

/// The gap under a row.
const ROW_GAP: f32 = 1.;
/// Indent per level.
const INDENT: f32 = 14.;
/// A row's left padding at the top level.
const ROW_PAD: f32 = 8.;
/// How long typed letters keep adding to a jump ("gu" finds gutter.rs).
const TYPE_AHEAD: Duration = Duration::from_millis(800);

/// One entry of a directory listing.
#[derive(Clone, Debug)]
pub(crate) struct DirEntry {
    pub name: SharedString,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Why a folder can't be listed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReadError {
    pub kind: io::ErrorKind,
    /// The system's words ("Access is denied. (os error 5)").
    pub text: String,
}

impl ReadError {
    /// What the error row says: the problem in plain words.
    pub fn sentence(&self) -> String {
        match self.kind {
            io::ErrorKind::PermissionDenied => {
                let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
                if user.is_empty() {
                    "Permission denied: dove isn't allowed to open this folder.".into()
                } else {
                    format!("Permission denied. Dove runs as {user}, who isn't allowed to open this folder.")
                }
            }
            io::ErrorKind::NotFound => "It isn't there any more.".into(),
            _ => {
                let mut text = self.text.clone();
                if let Some(first) = text.get(..1) {
                    let upper = first.to_uppercase();
                    text.replace_range(..1, &upper);
                }
                text
            }
        }
    }
}

/// The entries of `path` (without `.git`), folders first, then by name
/// ignoring case. Empty when the folder can't be read.
pub(crate) fn read_dir(path: &Path) -> Vec<DirEntry> {
    list_dir(path).unwrap_or_default()
}

/// The entries of `path` (without `.git`), folders first, then by name
/// ignoring case; or why it can't be read.
pub(crate) fn list_dir(path: &Path) -> Result<Vec<DirEntry>, ReadError> {
    // Folders on SSH hosts are listed over SFTP.
    if let Some(entries) = crate::remote::fs::read_dir(path) {
        return Ok(entries);
    }
    let entries = std::fs::read_dir(path).map_err(|err| ReadError { kind: err.kind(), text: err.to_string() })?;
    let mut entries: Vec<DirEntry> = entries
        .flatten()
        .filter(|entry| entry.file_name() != ".git")
        .map(|entry| {
            let path = entry.path();
            // The listing says what each entry is; only a link needs a look
            // at what it points to (one `stat` per file would cost seconds
            // in a folder like `target/debug/deps`).
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir() || (kind.is_symlink() && path.is_dir()));
            DirEntry { name: entry.file_name().to_string_lossy().into_owned().into(), path, is_dir }
        })
        .collect();
    entries.sort_by_cached_key(|entry| (!entry.is_dir, entry.name.to_lowercase()));
    Ok(entries)
}

/// The folders among `entries` (the root's) that the root's `.gitignore`
/// or `.git/info/exclude` leave out, which reading the project skips.
fn ignored_folders(root: &Path, entries: &[DirEntry]) -> Vec<SharedString> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    // A file that isn't there adds nothing.
    let _ = builder.add(root.join(".gitignore"));
    let _ = builder.add(root.join(".git").join("info").join("exclude"));
    let Ok(ignore) = builder.build() else { return Vec::new() };
    entries
        .iter()
        .filter(|entry| entry.is_dir && entry.name != ".git" && ignore.matched(&entry.path, true).is_ignore())
        .map(|entry| entry.name.clone())
        .collect()
}

/// "node_modules and target", "a, b and 3 more".
fn and_list(names: &[SharedString]) -> String {
    match names {
        [] => String::new(),
        [one] => one.to_string(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} more", rest.len()),
    }
}

/// `listing` without what Settings › General › Hide these from Files hides
/// (`hidden`: the project root and what matches paths relative to it).
fn shown(listing: Listing, hidden: Option<&(PathBuf, globset::GlobSet)>) -> Listing {
    let Some((root, hidden)) = hidden else {
        return listing;
    };
    listing.map(|mut entries| {
        entries.retain(|entry| !dove_git::relative_path(root, &entry.path).is_some_and(|relative| hidden.is_match(&relative)));
        entries
    })
}

type Listing = Result<Vec<DirEntry>, ReadError>;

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
    /// What the language servers would update for the name typed (asked
    /// while it is typed, for the hint and for Enter): the name, the edits.
    imports: Option<(SharedString, RenameEdits)>,
    imports_task: Option<Task<()>>,
    _subscription: Subscription,
}

/// The items cut or copied in the tree, for Paste.
#[derive(Clone, Debug)]
struct Clipped {
    paths: Vec<PathBuf>,
    /// Cut: Paste moves them (once); else it copies them.
    cut: bool,
}

/// The agent mark a row shows: the agent's role, and which of
/// [`FileTree::marks`] it is (for the hover card).
#[derive(Clone, Copy, Debug, PartialEq)]
struct RowMark {
    role: Role,
    mark: usize,
}

/// What the tree tells the sidebar.
pub enum TreeEvent {
    /// Search in this folder (the folder menu's Search in folder).
    SearchIn(PathBuf),
}

/// The dragged rows.
#[derive(Clone)]
pub(crate) struct DraggedEntries {
    paths: Rc<[PathBuf]>,
    tree: WeakEntity<FileTree>,
}

impl DraggedEntries {
    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Clear the source tree's drag dimming when dropped outside the tree
    /// (for example onto the chat panel).
    pub(crate) fn clear_tree(&self, cx: &mut App) {
        let _ = self.tree.update(cx, |tree, cx| {
            tree.dragging.clear();
            tree.drop_target = None;
            cx.notify();
        });
    }
}

pub struct FileTree {
    deps: PaneDeps,
    focus_handle: FocusHandle,
    expanded: HashSet<PathBuf>,
    /// Whether a folder was opened by hand (not by revealing the file in
    /// front): until then a project still being read shows its reading rows.
    opened_by_hand: bool,
    children: HashMap<PathBuf, Listing>,
    /// Settings › General › Hide these from Files for this project, as set
    /// and as matched (with the project's root).
    hidden_names: Vec<String>,
    hidden: Option<(PathBuf, globset::GlobSet)>,
    /// The periodic re-read of `children`, off the main thread. Dropped
    /// (cancelled) when `children` is cleared, so an older listing can't
    /// land on a newer one.
    rescan_task: Option<Task<()>>,
    rows: Vec<Row>,
    list: ListState,
    /// The selected items, in the order picked; the last is the one the
    /// keys move from.
    selection: Vec<PathBuf>,
    /// Where Shift+click widens the selection from.
    anchor: Option<PathBuf>,
    /// The row under the pointer.
    hovered: Option<usize>,
    /// Git status of changed files, by absolute path.
    statuses: HashMap<PathBuf, ChangeKind>,
    /// Files with staged changes (the Git menu's Stage or Unstage).
    staged: HashSet<PathBuf>,
    /// Changed files under each folder.
    changed_in: HashMap<PathBuf, usize>,
    /// The agents in files, and the mark each file and folder shows.
    marks: Vec<FileMark>,
    file_marks: HashMap<PathBuf, RowMark>,
    folder_marks: HashMap<PathBuf, RowMark>,
    marks_task: Option<Task<()>>,
    /// The name field of a new item or a rename.
    edit: Option<NameEdit>,
    /// Where the name field is drawn, to put its hint under it.
    field_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// What Ctrl+X or Ctrl+C took, for Ctrl+V.
    clipped: Option<Clipped>,
    /// The open right-click menu.
    menu: Option<(Entity<Menu>, Subscription)>,
    /// The agent card: which file's mark, and where the pointer was.
    card: Option<(usize, Point<Pixels>)>,
    /// The pointer is on the card or on the label it is for.
    card_hovered: bool,
    label_hovered: bool,
    card_task: Option<Task<()>>,
    /// The rows being dragged, and the folder they would land in.
    dragging: Vec<PathBuf>,
    drop_target: Option<PathBuf>,
    /// What the language servers would update for a drop on that folder.
    drop_imports: Option<(PathBuf, RenameEdits)>,
    drop_imports_task: Option<Task<()>>,
    /// The row a drag is over, if any (off every row, it lands in the
    /// project folder).
    drag_row: Option<usize>,
    /// Folders whose error row shows the system's own words.
    details: HashSet<PathBuf>,
    /// Letters typed to jump to a name, and when the last came.
    typed: (String, Instant),
    /// The top-level folders git ignores, which reading the project skips
    /// ("node_modules", "target"), for the root they were worked out for.
    skipped: std::cell::RefCell<Option<(PathBuf, Vec<SharedString>)>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TreeEvent> for FileTree {}

impl Focusable for FileTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl FileTree {
    pub fn new(deps: PaneDeps, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.subscribe(&deps.project, |this, _, event: &ProjectEvent, cx| match event {
            ProjectEvent::RootChanged => {
                this.children.clear();
                this.rescan_task = None;
                this.expanded.clear();
                this.opened_by_hand = false;
                this.selection.clear();
                this.anchor = None;
                this.edit = None;
                this.compute_git(cx);
                this.read_hidden(cx);
                this.rebuild(cx);
            }
            ProjectEvent::GitChanged => {
                this.compute_git(cx);
                cx.notify();
            }
            // The index was read again (a merge brought files in): the
            // folders shown are read again too.
            ProjectEvent::FilesChanged => {
                this.rescan(cx);
                this.rebuild(cx);
            }
            ProjectEvent::Tick => {
                this.rescan(cx);
                this.refresh_marks(cx);
                // The index's progress line counts up while it reads.
                if this.deps.project.read(cx).is_indexing() {
                    cx.notify();
                }
            }
        })];
        let store = crate::agents::AgentStore::global(cx);
        subscriptions.push(cx.observe(&store, |this, _, cx| this.refresh_marks(cx)));
        // Hide these from Files changed: the tree is read again.
        subscriptions.push(cx.observe_global::<crate::settings::store::Changed>(|this, cx| {
            if this.read_hidden(cx) {
                this.children.clear();
                this.rescan_task = None;
                this.rebuild(cx);
            }
        }));
        let mut this = Self {
            deps,
            focus_handle: cx.focus_handle(),
            expanded: HashSet::new(),
            opened_by_hand: false,
            children: HashMap::new(),
            hidden_names: Vec::new(),
            hidden: None,
            rescan_task: None,
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            selection: Vec::new(),
            anchor: None,
            hovered: None,
            statuses: HashMap::new(),
            staged: HashSet::new(),
            changed_in: HashMap::new(),
            marks: Vec::new(),
            file_marks: HashMap::new(),
            folder_marks: HashMap::new(),
            marks_task: None,
            edit: None,
            field_bounds: Rc::default(),
            clipped: None,
            menu: None,
            card: None,
            card_hovered: false,
            label_hovered: false,
            card_task: None,
            dragging: Vec::new(),
            drop_target: None,
            drop_imports: None,
            drop_imports_task: None,
            drag_row: None,
            details: HashSet::new(),
            typed: (String::new(), Instant::now()),
            skipped: std::cell::RefCell::default(),
            _subscriptions: subscriptions,
        };
        this.read_hidden(cx);
        this.compute_git(cx);
        this.compute_marks(cx);
        this.rebuild(cx);
        this
    }

    fn root(&self, cx: &App) -> PathBuf {
        self.deps.project.read(cx).root().to_path_buf()
    }

    /// The top-level folders git ignores ([`ignored_folders`]), once the
    /// root is listed.
    fn skipped(&self, cx: &App) -> Vec<SharedString> {
        let root = self.root(cx);
        let mut cache = self.skipped.borrow_mut();
        if let Some((known, names)) = cache.as_ref()
            && *known == root
        {
            return names.clone();
        }
        let Some(Ok(entries)) = self.children.get(&root) else { return Vec::new() };
        let names = ignored_folders(&root, entries);
        *cache = Some((root, names.clone()));
        names
    }

    /// Read Hide these from Files again; whether it changed.
    fn read_hidden(&mut self, cx: &App) -> bool {
        use crate::pages::settings::general;
        let root = self.root(cx);
        let names: Vec<String> = crate::settings::store::get(general::HIDE, Some(&root));
        let unchanged = names == self.hidden_names && self.hidden.as_ref().is_none_or(|(hidden_root, _)| *hidden_root == root);
        if unchanged {
            return false;
        }
        self.hidden = general::hidden(Some(&root)).map(|hidden| (root, hidden));
        self.hidden_names = names;
        true
    }

    /// Whether the folder is on an SSH host: its files are listed, but not
    /// created, renamed or deleted from here.
    fn read_only(&self, cx: &App) -> bool {
        crate::remote::fs::is_ssh_path(self.deps.project.read(cx).root())
    }

    fn listing(&mut self, dir: &Path) -> Listing {
        if let Some(listing) = self.children.get(dir) {
            return listing.clone();
        }
        let listing = shown(list_dir(dir), self.hidden.as_ref());
        self.children.insert(dir.to_path_buf(), listing.clone());
        listing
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
        let hidden = self.hidden.clone();
        let read = cx.background_executor().spawn(async move {
            dirs.into_iter()
                .map(|dir| {
                    let fresh = shown(list_dir(&dir), hidden.as_ref());
                    (dir, fresh)
                })
                .collect::<Vec<_>>()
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
                    let stale = match (&*old, &fresh) {
                        (Ok(old), Ok(fresh)) => {
                            old.len() != fresh.len() || old.iter().zip(fresh).any(|(a, b)| a.path != b.path || a.is_dir != b.is_dir)
                        }
                        (Err(old), Err(fresh)) => old != fresh,
                        _ => true,
                    };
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
    /// scanning the status list every frame; and count the changed files
    /// under each folder for closed folders' "1 changed".
    fn compute_git(&mut self, cx: &App) {
        self.statuses.clear();
        self.staged.clear();
        let project = self.deps.project.read(cx);
        let root = project.root().to_path_buf();
        let (Some(git), Some(git_root)) = (project.git(), project.git_root()) else {
            self.changed_in.clear();
            return;
        };
        for file in &git.files {
            let Some(kind) = file.unstaged.or(file.staged) else {
                continue;
            };
            let path = git_root.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
            if file.staged.is_some() && file.unstaged.is_none() {
                self.staged.insert(path.clone());
            }
            self.statuses.insert(path, kind);
        }
        self.changed_in = changed_in_folders(&root, self.statuses.keys().map(PathBuf::as_path));
    }

    /// Read the agents' marks again, a moment after they change (an agent
    /// edits in bursts).
    fn refresh_marks(&mut self, cx: &mut Context<Self>) {
        if self.marks_task.is_some() {
            return;
        }
        self.marks_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let _ = this.update(cx, |this, cx| {
                this.marks_task = None;
                if this.compute_marks(cx) {
                    cx.notify();
                }
            });
        }));
    }

    fn compute_marks(&mut self, cx: &mut Context<Self>) -> bool {
        let marks = tasks::file_marks(cx);
        let root = self.root(cx);
        let ranked = |mark: &FileMark| (mark.working, mark.changed);
        let mut file_marks: HashMap<PathBuf, RowMark> = HashMap::new();
        for (ix, mark) in marks.iter().enumerate() {
            let better = file_marks.get(&mark.path).is_none_or(|shown| ranked(mark) > ranked(&marks[shown.mark]));
            if better {
                file_marks.insert(mark.path.clone(), RowMark { role: mark.role, mark: ix });
            }
        }
        let mut folder_marks: HashMap<PathBuf, RowMark> = HashMap::new();
        for (path, shown) in &file_marks {
            let mut dir = path.parent();
            while let Some(folder) = dir {
                if !folder.starts_with(&root) || folder == root {
                    break;
                }
                let better = folder_marks.get(folder).is_none_or(|held| ranked(&marks[shown.mark]) > ranked(&marks[held.mark]));
                if better {
                    folder_marks.insert(folder.to_path_buf(), *shown);
                }
                dir = folder.parent();
            }
        }
        let card_cleared = self.card.is_some_and(|(ix, _)| ix >= marks.len());
        let changed = card_cleared || self.marks != marks || self.file_marks != file_marks || self.folder_marks != folder_marks;
        if changed {
            self.marks = marks;
            self.file_marks = file_marks;
            self.folder_marks = folder_marks;
            if card_cleared {
                self.card = None;
            }
        }
        changed
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let root = self.root(cx);
        self.rows.clear();
        self.hovered = None;
        self.push_dir(&root, 0);
        // The reason a name can't be used, under its field.
        if let Some(error) = self.edit.as_ref().and_then(|edit| edit.error.clone())
            && let Some(ix) = self.field_row()
        {
            let row = &self.rows[ix];
            let error = Row {
                name: SharedString::default(),
                path: row.path.clone(),
                depth: row.depth,
                is_dir: false,
                expanded: false,
                kind: RowKind::NameError(error),
            };
            self.rows.insert(ix + 1, error);
        }
        let top = self.list.logical_scroll_top();
        self.list.reset(self.rows.len());
        if top.item_ix < self.rows.len() {
            self.list.scroll_to(top);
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
                path: dir.to_path_buf(),
                depth,
                is_dir: folder,
                expanded: false,
                kind: RowKind::NewName,
            });
        }
        let Ok(entries) = self.listing(dir) else {
            return;
        };
        for entry in entries {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            self.rows.push(Row { name: entry.name, path: entry.path.clone(), depth, is_dir: entry.is_dir, expanded, kind: RowKind::Entry });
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

    fn row_of(&self, path: &Path) -> Option<usize> {
        self.rows.iter().position(|row| row.kind == RowKind::Entry && row.path == path)
    }

    /// The item the keys act on: the last one picked, if it is still listed.
    fn current(&self) -> Option<(PathBuf, bool)> {
        let path = self.selection.last()?;
        self.row_of(path).map(|ix| (self.rows[ix].path.clone(), self.rows[ix].is_dir))
    }

    /// The selected items still listed, in tree order.
    fn selected_entries(&self) -> Vec<(PathBuf, bool)> {
        self.rows
            .iter()
            .filter(|row| row.kind == RowKind::Entry && self.selection.contains(&row.path))
            .map(|row| (row.path.clone(), row.is_dir))
            .collect()
    }

    fn select_only(&mut self, path: PathBuf) {
        self.anchor = Some(path.clone());
        self.selection = vec![path];
    }

    /// A click on row `ix`: Ctrl adds or takes it away, Shift widens from
    /// the anchor, a plain click selects it alone and opens it. A single
    /// click leaves the keys with the tree (F2, Del and the arrows act on the
    /// row just clicked); a double click hands them to the opened file.
    fn click_row(&mut self, ix: usize, modifiers: Modifiers, clicks: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix).filter(|row| row.kind == RowKind::Entry) else {
            return;
        };
        let path = row.path.clone();
        if modifiers.control || modifiers.platform {
            if let Some(at) = self.selection.iter().position(|picked| *picked == path) {
                self.selection.remove(at);
            } else {
                self.selection.push(path.clone());
            }
            self.anchor = Some(path);
            cx.notify();
            return;
        }
        if modifiers.shift
            && let Some(from) = self.anchor.as_ref().and_then(|anchor| self.row_of(anchor))
        {
            self.selection = self.range(from, ix);
            cx.notify();
            return;
        }
        self.select_only(path);
        self.activate(ix, clicks < 2, window, cx);
    }

    /// The entries from row `from` to row `to`, `to` last.
    fn range(&self, from: usize, to: usize) -> Vec<PathBuf> {
        let mut picked: Vec<PathBuf> = if from <= to {
            self.rows[from..=to].iter().filter(|row| row.kind == RowKind::Entry).map(|row| row.path.clone()).collect()
        } else {
            self.rows[to..=from].iter().rev().filter(|row| row.kind == RowKind::Entry).map(|row| row.path.clone()).collect()
        };
        picked.dedup();
        picked
    }

    /// Open a file, or open or close a folder. `keep_focus`: the tree keeps
    /// the keys once the file is open, rather than the file's editor.
    fn activate(&mut self, ix: usize, keep_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(ix).filter(|row| row.kind == RowKind::Entry) else {
            return;
        };
        let (path, is_dir) = (row.path.clone(), row.is_dir);
        if is_dir {
            self.toggle(&path, cx);
        } else {
            let workspace = self.deps.workspace.clone();
            let tree = self.focus_handle.clone();
            window.defer(cx, move |window, cx| {
                let _ = workspace.update(cx, |workspace, cx| workspace.open_file(path, window, cx));
                // After the new pane's own focus, which the dock defers too.
                if keep_focus {
                    window.defer(cx, move |window, cx| tree.focus(window, cx));
                }
            });
            cx.notify();
        }
    }

    /// Open or close the folder at `path`.
    fn toggle(&mut self, path: &Path, cx: &mut Context<Self>) {
        if !self.expanded.remove(path) {
            self.opened_by_hand = true;
            // Re-read on open so the folder is current.
            self.children.remove(path);
            self.expanded.insert(path.to_path_buf());
        }
        self.rebuild(cx);
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded.clear();
        self.rebuild(cx);
    }

    /// Expand the folders leading to `path` and select it.
    pub fn reveal(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.show(path, cx);
    }

    /// Expand the folders leading to `path`, expand `path` itself so its
    /// contents are ready to browse, select it and scroll to it.
    pub fn reveal_folder(&mut self, path: &Path, cx: &mut Context<Self>) {
        let root = self.root(cx);
        if path != root && path.starts_with(&root) {
            self.expanded.insert(path.to_path_buf());
        }
        self.show(path, cx);
    }

    /// Expand the folders leading to `path`, select it and scroll to it.
    fn show(&mut self, path: &Path, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let mut dir = path.parent();
        while let Some(parent) = dir {
            if parent == root || !parent.starts_with(&root) {
                break;
            }
            self.expanded.insert(parent.to_path_buf());
            dir = parent.parent();
        }
        self.select_only(path.to_path_buf());
        self.rebuild(cx);
        if let Some(ix) = self.row_of(path) {
            self.list.scroll_to_reveal_item(ix);
        }
    }

    /// Move the selection `step` rows; with `extend`, widen it instead.
    fn step(&mut self, step: isize, extend: bool, cx: &mut Context<Self>) {
        let entries: Vec<usize> = self.rows.iter().enumerate().filter(|(_, row)| row.kind == RowKind::Entry).map(|(ix, _)| ix).collect();
        if entries.is_empty() {
            return;
        }
        let at = self.selection.last().and_then(|path| self.row_of(path)).and_then(|ix| entries.iter().position(|&entry| entry == ix));
        let next = match at {
            Some(at) => (at as isize + step).clamp(0, entries.len() as isize - 1) as usize,
            None if step > 0 => 0,
            None => entries.len() - 1,
        };
        let ix = entries[next];
        if extend && let Some(from) = self.anchor.as_ref().and_then(|anchor| self.row_of(anchor)) {
            self.selection = self.range(from, ix);
        } else {
            self.select_only(self.rows[ix].path.clone());
        }
        self.list.scroll_to_reveal_item(ix);
        cx.notify();
    }

    /// ←: close the selected folder, else go to its folder.
    fn collapse_or_parent(&mut self, cx: &mut Context<Self>) {
        let Some((path, is_dir)) = self.current() else {
            return;
        };
        if is_dir && self.expanded.contains(&path) {
            self.toggle(&path, cx);
            return;
        }
        let root = self.root(cx);
        if let Some(parent) = path.parent().filter(|parent| *parent != root && parent.starts_with(&root)) {
            let parent = parent.to_path_buf();
            if let Some(ix) = self.row_of(&parent) {
                self.list.scroll_to_reveal_item(ix);
            }
            self.select_only(parent);
            cx.notify();
        }
    }

    /// →: open the selected folder, else go to its first item.
    fn expand_or_child(&mut self, cx: &mut Context<Self>) {
        let Some((path, true)) = self.current() else {
            return;
        };
        if !self.expanded.contains(&path) {
            self.toggle(&path, cx);
        } else {
            self.step(1, false, cx);
        }
    }

    /// Letters typed on the tree jump to the next name starting with them.
    fn type_ahead(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let mut chars = key.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return false;
        };
        if ch.is_control() || ch.is_whitespace() {
            return false;
        }
        if self.typed.1.elapsed() > TYPE_AHEAD {
            self.typed.0.clear();
        }
        self.typed = (format!("{}{}", self.typed.0, ch.to_lowercase()), Instant::now());
        let prefix = self.typed.0.clone();
        let start = self.selection.last().and_then(|path| self.row_of(path)).unwrap_or(0);
        // A new first letter moves on from the current row; more letters
        // narrow from it.
        let skip = usize::from(prefix.chars().count() == 1);
        let count = self.rows.len();
        let found = (0..count).map(|offset| (start + skip + offset) % count).find(|&ix| {
            let row = &self.rows[ix];
            row.kind == RowKind::Entry && row.name.to_lowercase().starts_with(&prefix)
        });
        if let Some(ix) = found {
            self.select_only(self.rows[ix].path.clone());
            self.list.scroll_to_reveal_item(ix);
            cx.notify();
        }
        true
    }

    // File operations.

    /// The folder a new item goes in for the current selection.
    fn target_folder(&self, cx: &App) -> PathBuf {
        let current = self.current();
        ops::target_folder(current.as_ref().map(|(path, is_dir)| (path.as_path(), *is_dir)), &self.root(cx))
    }

    /// A new file or folder where the selection is ([`NewFile`], the + button).
    pub fn new_at_selection(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.target_folder(cx);
        self.start_new(parent, folder, window, cx);
    }

    /// Open the name field for a new file or folder in `parent`, as the
    /// first entry of that folder (opened if it was closed).
    fn start_new(&mut self, parent: PathBuf, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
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
        let input = cx.new(|cx| InputState::new(window, cx));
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
        self.select_only(path.clone());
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
                } else {
                    // The new file's icon follows its name.
                    cx.notify();
                }
                this.ask_rename_imports(cx);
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
            imports: None,
            imports_task: None,
            _subscription: subscription,
        });
        self.field_bounds.set(None);
        self.rebuild(cx);
        if let Some(ix) = self.field_row() {
            self.list.scroll_to_reveal_item(ix);
        }
    }

    /// Close the name field without making anything; with `window` (Esc),
    /// the tree takes focus back.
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
        // A language server wants to update imports first: the rename
        // waits for its edits.
        let mut deferred = false;
        let done = match &target {
            EditTarget::New { parent, folder } => ops::resolve_name(&typed, parent, None)
                .and_then(|path| ops::create(&path, *folder).map(|()| path).map_err(|err| format!("Couldn't create it: {err}"))),
            EditTarget::Rename { path, is_dir } => {
                let parent = path.parent().unwrap_or(path.as_path());
                ops::resolve_name(&typed, parent, Some(path)).and_then(|to| {
                    if &to == path {
                        return Ok(to);
                    }
                    let moves = [FileMove { from: path.clone(), to: to.clone(), is_dir: *is_dir }];
                    if file_renames::wanted(&moves, cx) {
                        deferred = true;
                        return Ok(to);
                    }
                    std::fs::rename(path, &to).map(|()| to).map_err(|err| format!("Couldn't rename it: {err}"))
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
                    self.list.scroll_to_reveal_item(ix + 1);
                }
                return;
            }
        };
        // Before focus moves: the field's blur finds nothing to cancel.
        let edit = self.edit.take();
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
                } else if deferred {
                    let known = edit.and_then(|edit| edit.imports).filter(|(name, _)| &**name == typed.as_str()).map(|(_, edits)| edits);
                    self.move_with_imports(vec![(from, made)], known, None, window, cx);
                } else {
                    self.renamed(vec![(from, made.clone())], window, cx);
                    self.show(&made, cx);
                }
            }
        }
    }

    /// While a rename's name is typed: ask the language servers what
    /// renaming to it would update (the hint's "updates 3 imports").
    fn ask_rename_imports(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.edit else {
            return;
        };
        let EditTarget::Rename { path, is_dir } = edit.target.clone() else {
            return;
        };
        let typed = edit.input.read(cx).value();
        let parent = path.parent().unwrap_or(path.as_path()).to_path_buf();
        let moves = match ops::resolve_name(&typed, &parent, Some(&path)) {
            Ok(to) if to != path => vec![FileMove { from: path, to, is_dir }],
            _ => Vec::new(),
        };
        if moves.is_empty() || !file_renames::wanted(&moves, cx) {
            edit.imports = None;
            edit.imports_task = None;
            return;
        }
        edit.imports_task = Some(cx.spawn(async move |this, cx| {
            // Typing rests first.
            cx.background_executor().timer(Duration::from_millis(250)).await;
            while this.update(cx, |_, cx| file_renames::loading(&moves, cx)).unwrap_or(false) {
                cx.background_executor().timer(Duration::from_millis(300)).await;
            }
            let Ok(ask) = this.update(cx, |_, cx| file_renames::will_rename(&moves, cx)) else {
                return;
            };
            let edits = ask.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(edit) = &mut this.edit {
                    edit.imports = Some((typed, edits));
                    edit.imports_task = None;
                    cx.notify();
                }
            });
        }));
    }

    /// While rows are dragged over a folder: ask the language servers what
    /// moving them there would update (the drop hint's "updates 2 imports").
    fn ask_drop_imports(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.drop_target.clone() else {
            self.drop_imports = None;
            self.drop_imports_task = None;
            return;
        };
        if self.drop_imports.as_ref().is_some_and(|(folder, _)| *folder == target) {
            return;
        }
        self.drop_imports = None;
        let moves: Vec<FileMove> = match ops::move_plan(&self.dragging, &target, Path::exists) {
            Ok(plan) => plan.into_iter().map(|(from, to)| FileMove { is_dir: from.is_dir(), from, to }).collect(),
            Err(_) => Vec::new(),
        };
        if moves.is_empty() || !file_renames::wanted(&moves, cx) {
            self.drop_imports_task = None;
            return;
        }
        self.drop_imports_task = Some(cx.spawn(async move |this, cx| {
            // The pointer rests on the folder first.
            cx.background_executor().timer(Duration::from_millis(150)).await;
            while this.update(cx, |_, cx| file_renames::loading(&moves, cx)).unwrap_or(false) {
                cx.background_executor().timer(Duration::from_millis(300)).await;
            }
            let Ok(ask) = this.update(cx, |_, cx| file_renames::will_rename(&moves, cx)) else {
                return;
            };
            let edits = ask.await;
            let _ = this.update(cx, |this, cx| {
                if this.drop_target.as_ref() == Some(&target) {
                    this.drop_imports = Some((target, edits));
                    cx.notify();
                }
                this.drop_imports_task = None;
            });
        }));
    }

    /// Move each `(from, to)` after applying what the language servers
    /// update for it (`known` when already asked), then open `into` and
    /// follow the moves.
    fn move_with_imports(
        &mut self,
        plan: Vec<(PathBuf, PathBuf)>,
        known: Option<RenameEdits>,
        into: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let moves: Vec<FileMove> =
            plan.iter().map(|(from, to)| FileMove { from: from.clone(), to: to.clone(), is_dir: from.is_dir() }).collect();
        let ask = match known {
            Some(edits) => Task::ready(edits),
            None => file_renames::will_rename(&moves, cx),
        };
        cx.spawn_in(window, async move |this, cx| {
            let edits = ask.await;
            // Outside the window's update: the edits change open editors.
            let applied = gpui_kit::AsyncApp::update(cx, |cx| edits.apply(cx));
            let _ = this.update_in(cx, |this, window, cx| {
                if let Err(err) = applied {
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't update the imports: {err}"));
                }
                this.move_now(plan, into, window, cx);
            });
        })
        .detach();
    }

    /// Rename each `(from, to)` on disk, saying which couldn't be; the tree
    /// and the open files follow those that moved, `into` opened.
    fn move_now(&mut self, plan: Vec<(PathBuf, PathBuf)>, into: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let mut moved = Vec::new();
        for (from, to) in plan {
            match std::fs::rename(&from, &to) {
                Ok(()) => moved.push((from, to)),
                Err(err) => {
                    let name = from.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    notify(window, cx, NoticeLevel::Error, format!("Couldn't move {name}: {err}"));
                }
            }
        }
        if moved.is_empty() {
            return;
        }
        if let Some(folder) = into {
            self.expanded.insert(folder);
        }
        let shown = (moved.len() == 1).then(|| moved[0].1.clone());
        self.renamed(moved, window, cx);
        if let Some(path) = shown {
            self.show(&path, cx);
        }
    }

    /// Each `from` is its `to` now: the tree keeps its open folders and
    /// selection, and file panes showing one (or a file in it) follow.
    fn renamed(&mut self, moves: Vec<(PathBuf, PathBuf)>, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded =
            self.expanded.drain().map(|path| moves.iter().find_map(|(from, to)| ops::moved(&path, from, to)).unwrap_or(path)).collect();
        self.selection = moves.iter().map(|(_, to)| to.clone()).collect();
        self.anchor = self.selection.last().cloned();
        self.changed(None, cx);
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                for (from, to) in &moves {
                    workspace.follow_rename(from, to, window, cx);
                }
            });
        });
    }

    /// Ask, then move `paths` to the Recycle Bin or the Trash ([`trash::NAME`])
    /// and close their file panes.
    fn delete(&mut self, paths: Vec<(PathBuf, bool)>, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let all: Vec<PathBuf> = paths.iter().map(|(path, _)| path.clone()).collect();
        let paths: Vec<(PathBuf, bool)> =
            paths.into_iter().filter(|(path, _)| *path != root && !ops::inside_another(path, all.iter().map(PathBuf::as_path))).collect();
        if self.read_only(cx) || paths.is_empty() {
            return;
        }
        let this = cx.weak_entity();
        let workspace = self.deps.workspace.clone();
        // After this update: the question reads the workspace's panes.
        window.defer(cx, move |window, cx| {
            let unsaved = workspace.upgrade().is_some_and(|workspace| {
                paths.iter().any(|(path, _)| workspace.read(cx).file_panels_under(path, cx).iter().any(|panel| panel.read(cx).is_dirty()))
            });
            let name = |path: &Path| path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let (title, mut detail) = match paths.as_slice() {
                [(path, is_dir)] => (
                    format!("Move {} to {}?", name(path), trash::NAME),
                    if *is_dir {
                        format!("The folder and everything in it can be restored from {}.", trash::NAME)
                    } else {
                        format!("It can be restored from {}.", trash::NAME)
                    },
                ),
                many => (format!("Move {} items to {}?", many.len(), trash::NAME), format!("They can be restored from {}.", trash::NAME)),
            };
            if unsaved {
                detail.push_str(" Unsaved changes in their open tabs are lost.");
            }
            let answer = Confirm::new(title)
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
                    let targets: Vec<PathBuf> = paths.iter().map(|(path, _)| path.clone()).collect();
                    let results = cx
                        .background_executor()
                        .spawn(async move {
                            targets
                                .into_iter()
                                .map(|path| {
                                    let result = trash::trash(&path, trash::Otherwise::Ask);
                                    (path, result)
                                })
                                .collect::<Vec<_>>()
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        for (path, result) in results {
                            match result {
                                Ok(()) => this.deleted(path, window, cx),
                                Err(err) => notify(
                                    window,
                                    cx,
                                    NoticeLevel::Error,
                                    format!("Could not move {} to {}: {err}", name(&path), trash::NAME),
                                ),
                            }
                        }
                    });
                })
                .detach();
        });
    }

    /// `path` went to the Recycle Bin or the Trash: the tree forgets it and its tabs close.
    fn deleted(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded.retain(|open| !open.starts_with(&path));
        self.selection.retain(|picked| !picked.starts_with(&path));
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
            let copied = cx.background_executor().spawn(async move { ops::copy_recursive(&from, &target) }).await;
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

    /// Move `paths` into `folder`, or say why not. Whether anything moves.
    fn move_into(&mut self, paths: &[PathBuf], folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.read_only(cx) {
            return false;
        }
        let plan = match ops::move_plan(paths, &folder, Path::exists) {
            Ok(plan) if plan.is_empty() => return false,
            Ok(plan) => plan,
            Err(reason) => {
                notify(window, cx, NoticeLevel::Error, reason);
                return false;
            }
        };
        let moves: Vec<FileMove> =
            plan.iter().map(|(from, to)| FileMove { from: from.clone(), to: to.clone(), is_dir: from.is_dir() }).collect();
        if file_renames::wanted(&moves, cx) {
            let known = self.drop_imports.take().filter(|(target, _)| *target == folder).map(|(_, edits)| edits);
            self.move_with_imports(plan, known, Some(folder), window, cx);
        } else {
            self.move_now(plan, Some(folder), window, cx);
        }
        true
    }

    /// Copy `paths` (dropped from the system, or copied in the tree) into
    /// `folder`; a name it has already gets `name copy`.
    fn copy_in(&mut self, paths: Vec<PathBuf>, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only(cx) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let into = folder.clone();
            let results = cx
                .background_executor()
                .spawn(async move {
                    ops::copy_plan(&paths, &into, Path::exists)
                        .into_iter()
                        .map(|(from, to)| {
                            to.and_then(|to| {
                                ops::copy_recursive(&from, &to)
                                    .map(|()| to)
                                    .map_err(|err| format!("Couldn't copy {}: {err}", from.display()))
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let mut last = None;
                for result in results {
                    match result {
                        Ok(to) => last = Some(to),
                        Err(reason) => notify(window, cx, NoticeLevel::Error, reason),
                    }
                }
                this.expanded.insert(folder);
                this.changed(last.as_deref(), cx);
            });
        })
        .detach();
    }

    /// Cut (`cut`) or copy `paths` for Paste. A cut item shows dimmed until
    /// it is pasted.
    fn clip(&mut self, paths: Vec<PathBuf>, cut: bool, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let paths: Vec<PathBuf> = paths.into_iter().filter(|path| *path != root).collect();
        if paths.is_empty() || (cut && self.read_only(cx)) {
            return;
        }
        self.clipped = Some(Clipped { paths, cut });
        cx.notify();
    }

    /// Whether Paste has something to paste.
    fn can_paste(&self, cx: &App) -> bool {
        self.clipped.is_some() && !self.read_only(cx)
    }

    /// Move what was cut, or copy what was copied, into `folder`. What went
    /// away since is left out; a cut is pasted once. A paste on a folder
    /// that was copied itself goes beside it (`src copy`), not into it.
    fn paste_into(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clipped) = self.clipped.clone() else {
            return;
        };
        let folder = match folder.parent() {
            Some(parent) if clipped.paths.contains(&folder) => parent.to_path_buf(),
            _ => folder,
        };
        let paths: Vec<PathBuf> = clipped.paths.into_iter().filter(|path| path.exists()).collect();
        if clipped.cut {
            if self.move_into(&paths, folder, window, cx) {
                self.clipped = None;
            }
        } else {
            self.copy_in(paths, folder, window, cx);
        }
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
            Some(path) => self.show(path, cx),
            None => self.rebuild(cx),
        }
    }

    /// Read the folder at `path` again (an error row's Retry).
    fn retry(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.children.remove(path);
        self.details.remove(path);
        self.rebuild(cx);
    }

    /// Put the paths on the clipboard, one a line: absolute, or relative to
    /// the folder.
    fn copy_paths(&self, paths: &[PathBuf], relative: bool, cx: &mut App) {
        let project = self.deps.project.read(cx);
        let lines: Vec<String> = paths
            .iter()
            .filter_map(|path| if relative { project.relative(path) } else { Some(path.to_string_lossy().into_owned()) })
            .collect();
        if !lines.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
        }
    }

    /// A terminal in `dir`.
    fn open_terminal(&self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| {
                workspace.new_terminal_in(dir, window, cx);
            });
        });
    }

    /// Open `path` in a split right of the current file.
    fn open_to_side(&self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.deps.workspace.clone();
        window.defer(cx, move |window, cx| {
            let _ = workspace.update(cx, |workspace, cx| workspace.open_file_split(path, window, cx));
        });
    }

    /// Open the right-click menu of `items` at `position`.
    fn open_menu(&mut self, items: Vec<MenuItem>, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let menu = cx.new(|cx| Menu::new(items, position, Anchor::TopLeft, window, cx).width(270.));
        let subscription = cx.subscribe_in(&menu, window, |this, _, event: &MenuEvent, window, cx| {
            if matches!(event, MenuEvent::Dismissed) {
                this.menu = None;
                // Keys go back to the tree (unless a name field took them).
                if this.edit.is_none() {
                    this.focus_handle.focus(window, cx);
                }
                cx.notify();
            }
        });
        self.menu = Some((menu, subscription));
        self.card = None;
        cx.notify();
    }

    /// Esc: close the name field, else stop a drag, else close the card.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The tree's Esc binding is matched before the field's own keys:
        // an open name field closes first.
        if self.edit.is_some() {
            self.cancel_edit(Some(window), cx);
            return;
        }
        if cx.has_active_drag() {
            cx.stop_active_drag(window);
            self.dragging.clear();
            self.drop_target = None;
            self.drop_imports = None;
        }
        self.card = None;
        // Esc forgets a cut, as Explorer and VS Code do.
        if self.clipped.as_ref().is_some_and(|clipped| clipped.cut) {
            self.clipped = None;
        }
        cx.notify();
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
                let mark = if row.is_dir && !row.expanded {
                    self.folder_marks.get(&row.path)
                } else if row.is_dir {
                    None
                } else {
                    self.file_marks.get(&row.path)
                };
                json!({
                    "name": row.name.as_ref(),
                    "path": row.path,
                    "depth": row.depth,
                    "kind": kind,
                    "mark": mark.map(|mark| mark.role.label()),
                    "markAgent": mark.and_then(|mark| self.marks.get(mark.mark)).map(|mark| mark.name.as_ref()),
                    "unreadable": self.children.get(&row.path).and_then(|listing| listing.as_ref().err()).map(|err| err.text.clone()),
                })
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
                // What the servers said renaming to the typed name updates
                // (null until they answer).
                "imports": edit.imports.as_ref().filter(|(name, _)| *name == input.value()).map(|(_, edits)| edits.places()),
            })
        });
        json!({
            "rows": rows,
            "reading": self.deps.project.read(cx).is_indexing(),
            "selected": self.selection.last(),
            "selection": self.selection,
            "edit": edit,
            "menu": self.menu.is_some(),
            "card": self.card.map(|(ix, _)| self.marks.get(ix).map(|mark| mark.path.clone())),
            "drop": self.drop_hint().map(|(into, updates)| json!({ "into": into, "updates": updates })),
        })
    }
}

/// How many changed files are under each folder of `root` (`changed` are
/// absolute paths); folders outside `root` and `root` itself aren't counted.
fn changed_in_folders<'a>(root: &Path, changed: impl Iterator<Item = &'a Path>) -> HashMap<PathBuf, usize> {
    let mut counts: HashMap<PathBuf, usize> = HashMap::new();
    for path in changed {
        let mut dir = path.parent();
        while let Some(folder) = dir {
            if folder == root || !folder.starts_with(root) {
                break;
            }
            *counts.entry(folder.to_path_buf()).or_default() += 1;
            dir = folder.parent();
        }
    }
    counts
}

/// Git's letter for a change, as the tree shows it.
fn git_letter(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "A",
        ChangeKind::Untracked => "U",
        ChangeKind::Modified | ChangeKind::TypeChange => "M",
        ChangeKind::Renamed => "R",
        ChangeKind::Deleted => "D",
        ChangeKind::Conflicted => "C",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn reading_skips_the_folders_gitignore_leaves_out() {
        let root = std::env::temp_dir().join(format!("dove-skipped-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for folder in ["node_modules", "target", "src", ".git"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join(".gitignore"), "node_modules/\n/target\n*.log\n").unwrap();
        let entries = read_dir(&root);
        let mut skipped = ignored_folders(&root, &entries);
        skipped.sort();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(skipped, vec![SharedString::from("node_modules"), SharedString::from("target")]);
        assert_eq!(and_list(&skipped), "node_modules and target");
        let many: Vec<SharedString> = ["a", "b", "c", "d"].into_iter().map(SharedString::from).collect();
        assert_eq!(and_list(&many), "a, b and 2 more");
    }

    #[test]
    fn changed_files_count_in_every_folder_above_them() {
        let root = Path::new(r"C:\code\dove");
        let a = root.join("crates").join("dove").join("src").join("a.rs");
        let b = root.join("crates").join("dove-git").join("b.rs");
        let top = root.join("Cargo.toml");
        let outside = Path::new(r"C:\elsewhere\x.rs");
        let counts = changed_in_folders(root, [a.as_path(), b.as_path(), top.as_path(), outside].into_iter());
        assert_eq!(counts.get(&root.join("crates")), Some(&2));
        assert_eq!(counts.get(&root.join("crates").join("dove")), Some(&1));
        assert_eq!(counts.get(&root.join("crates").join("dove").join("src")), Some(&1));
        assert_eq!(counts.get(root), None);
        assert_eq!(counts.len(), 4);
    }

    #[test]
    fn an_unreadable_folder_says_why_in_plain_words() {
        let denied = ReadError { kind: io::ErrorKind::PermissionDenied, text: "Access is denied. (os error 5)".into() };
        assert!(denied.sentence().starts_with("Permission denied"));
        let other = ReadError { kind: io::ErrorKind::Other, text: "the network name is gone".into() };
        assert_eq!(other.sentence(), "The network name is gone");
    }

    #[test]
    fn a_folder_that_cant_be_read_is_an_error_not_an_empty_listing() {
        let missing = std::env::temp_dir().join(format!("dove-tree-missing-{}", std::process::id()));
        assert_eq!(list_dir(&missing).unwrap_err().kind, io::ErrorKind::NotFound);
        assert!(read_dir(&missing).is_empty());
    }
}
