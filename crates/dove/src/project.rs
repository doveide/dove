//! The opened folder: its file index, its git state, and the notices listed
//! under the top strip's bell. Panes observe the [`Project`] entity instead of each polling
//! the disk on their own.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dove_git::RepoState;
use gpui_kit::*;

/// How often git status and the explorer's directories are re-read.
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Files indexed for the finder at most.
const MAX_INDEXED_FILES: usize = 200_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeLevel {
    Info,
    Success,
    Error,
}

#[derive(Clone, Debug)]
pub struct Notice {
    pub level: NoticeLevel,
    pub text: SharedString,
}

#[derive(Clone, Debug)]
pub enum ProjectEvent {
    /// A different folder was opened.
    RootChanged,
    /// Branch or file status changed.
    GitChanged,
    /// The file index was rebuilt.
    FilesChanged,
    /// The periodic poll ran; listeners can re-check what they show.
    Tick,
}

pub struct Project {
    root: PathBuf,
    git_root: Option<PathBuf>,
    git: Option<Arc<RepoState>>,
    git_error: Option<SharedString>,
    files: Arc<Vec<String>>,
    indexing: bool,
    /// Files the running index walk has found so far (the sidebar's
    /// "Reading 12,431 files").
    read_so_far: Arc<std::sync::atomic::AtomicUsize>,
    notices: Vec<Notice>,
    unread: usize,
    git_task: Option<Task<()>>,
    index_task: Option<Task<()>>,
    _poll: Task<()>,
    /// No folder: the window has no project open (crate::projects). The
    /// root is the home folder; nothing is indexed, watched or polled.
    none: bool,
}

impl EventEmitter<ProjectEvent> for Project {}

impl Project {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let alive = this.update(cx, |this, cx| {
                    this.refresh_git(cx);
                    cx.emit(ProjectEvent::Tick);
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            git_root: dove_git::discover_root(&root),
            root,
            git: None,
            git_error: None,
            files: Arc::default(),
            indexing: false,
            read_so_far: Arc::default(),
            notices: Vec::new(),
            unread: 0,
            git_task: None,
            index_task: None,
            _poll: poll,
            none: false,
        };
        this.refresh_git(cx);
        this.reindex(cx);
        this
    }

    /// The project of a window with no project open: no folder of its own
    /// (its root is the home folder, for what needs one), no git, no files.
    pub fn none(_: &mut Context<Self>) -> Self {
        Self {
            root: dove_home::home_dir().unwrap_or_default(),
            git_root: None,
            git: None,
            git_error: None,
            files: Arc::default(),
            indexing: false,
            read_so_far: Arc::default(),
            notices: Vec::new(),
            unread: 0,
            git_task: None,
            index_task: None,
            _poll: Task::ready(()),
            none: true,
        }
    }

    /// Whether this is the no-project placeholder ([`Self::none`]).
    pub fn is_none(&self) -> bool {
        self.none
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder's display name ("dove" with no project open).
    pub fn name(&self) -> SharedString {
        if self.none {
            return SharedString::new_static("dove");
        }
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.to_string_lossy().into_owned())
            .into()
    }

    pub fn git_root(&self) -> Option<&Path> {
        self.git_root.as_deref()
    }

    pub fn git(&self) -> Option<&Arc<RepoState>> {
        self.git.as_ref()
    }

    pub fn git_error(&self) -> Option<&SharedString> {
        self.git_error.as_ref()
    }

    /// Files under the root, relative with `/` separators, honouring `.gitignore`.
    pub fn files(&self) -> &Arc<Vec<String>> {
        &self.files
    }

    pub fn is_indexing(&self) -> bool {
        self.indexing
    }

    /// While indexing: files found so far, and how many the last index had
    /// (`None` the first time), to say how far along it is.
    pub fn index_progress(&self) -> (usize, Option<usize>) {
        let read = self.read_so_far.load(std::sync::atomic::Ordering::Relaxed);
        (read, (!self.files.is_empty()).then_some(self.files.len()))
    }

    /// `path` relative to the root with `/` separators.
    pub fn relative(&self, path: &Path) -> Option<String> {
        dove_git::relative_path(&self.root, path)
    }

    /// `path` relative to the git root, as git names it.
    pub fn git_relative(&self, path: &Path) -> Option<String> {
        dove_git::relative_path(self.git_root.as_deref()?, path)
    }

    /// Open a different folder.
    pub fn set_root(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if root == self.root {
            return;
        }
        self.git_root = dove_git::discover_root(&root);
        self.root = root;
        self.git = None;
        self.git_error = None;
        self.files = Arc::default();
        cx.emit(ProjectEvent::RootChanged);
        self.refresh_git(cx);
        self.reindex(cx);
        cx.notify();
    }

    /// Re-read git status in the background.
    pub fn refresh_git(&mut self, cx: &mut Context<Self>) {
        if self.git_task.is_some() || self.none {
            return;
        }
        if self.git_root.is_none() {
            // `git init` from the terminal turns the folder into a repository.
            self.git_root = dove_git::discover_root(&self.root);
        }
        let Some(root) = self.git_root.clone() else {
            if self.git.take().is_some() {
                cx.emit(ProjectEvent::GitChanged);
                cx.notify();
            }
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { dove_git::read_state(&root) });
        self.git_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                this.git_task = None;
                match result {
                    Ok(state) => {
                        this.git_error = None;
                        if this.git.as_deref() != Some(&state) {
                            this.git = Some(Arc::new(state));
                            cx.emit(ProjectEvent::GitChanged);
                            cx.notify();
                        }
                    }
                    Err(err) => {
                        let message: SharedString = format!("{err:#}").into();
                        if this.git_error.as_ref() != Some(&message) {
                            this.git_error = Some(message);
                            cx.notify();
                        }
                    }
                }
            });
        }));
    }

    /// Rebuild the file index in the background.
    pub fn reindex(&mut self, cx: &mut Context<Self>) {
        if self.none {
            return;
        }
        let root = self.root.clone();
        self.indexing = true;
        let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        self.read_so_far = read.clone();
        let walk = cx
            .background_executor()
            .spawn(async move { index_files(&root, &read) });
        self.index_task = Some(cx.spawn(async move |this, cx| {
            let files = walk.await;
            let _ = this.update(cx, |this, cx| {
                this.indexing = false;
                this.index_task = None;
                this.files = Arc::new(files);
                cx.emit(ProjectEvent::FilesChanged);
                cx.notify();
            });
        }));
    }

    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    pub fn unread(&self) -> usize {
        self.unread
    }

    pub fn mark_read(&mut self, cx: &mut Context<Self>) {
        if self.unread != 0 {
            self.unread = 0;
            cx.notify();
        }
    }

    pub fn clear_notices(&mut self, cx: &mut Context<Self>) {
        self.notices.clear();
        self.unread = 0;
        cx.notify();
    }

    /// Record a notice for the bell menu.
    pub fn push_notice(&mut self, level: NoticeLevel, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notices.push(Notice {
            level,
            text: text.into(),
        });
        if self.notices.len() > 100 {
            self.notices.remove(0);
        }
        self.unread += 1;
        cx.notify();
    }
}

fn index_files(root: &Path, read: &std::sync::atomic::AtomicUsize) -> Vec<String> {
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut files = Vec::new();
    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if let Some(relative) = dove_git::relative_path(root, entry.path()) {
            files.push(relative);
            read.store(files.len(), std::sync::atomic::Ordering::Relaxed);
        }
        if files.len() >= MAX_INDEXED_FILES {
            break;
        }
    }
    files.sort();
    files
}
