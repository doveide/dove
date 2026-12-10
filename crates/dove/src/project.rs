//! The opened folder: its file index, its git state, and the notices listed
//! under the top strip's bell. Panes observe the [`Project`] entity instead of each polling
//! the disk on their own. The index follows the disk: files an agent, the terminal or git
//! adds or removes are listed a moment later ([`disk`]).

mod disk;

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
/// How long after a file appears or goes on disk the index is checked: an
/// agent or a checkout writes many at once, and they are taken together.
const SETTLE: Duration = Duration::from_millis(200);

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
    /// Files came or went while the index was read: read it again after.
    stale: bool,
    /// Watches the root for files that come and go ([`disk::watch`]).
    _watcher: Option<notify::RecommendedWatcher>,
    watch_task: Option<Task<()>>,
    /// Where the watcher sends what it sees, to [`Self::listen`].
    seen: smol::channel::Sender<disk::Seen>,
    _listen: Task<()>,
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
        let (seen, heard) = smol::channel::unbounded();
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
            stale: false,
            _watcher: None,
            watch_task: None,
            seen,
            _listen: Self::listen(heard, cx),
            _poll: poll,
            none: false,
        };
        this.refresh_git(cx);
        this.reindex(cx);
        this.watch(cx);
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
            stale: false,
            _watcher: None,
            watch_task: None,
            seen: smol::channel::unbounded().0,
            _listen: Task::ready(()),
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
        self.watch(cx);
        cx.notify();
    }

    /// Watch the root for files that come and go, from the background:
    /// watching a big folder on Linux reads all of it.
    fn watch(&mut self, cx: &mut Context<Self>) {
        self._watcher = None;
        if crate::remote::fs::is_ssh_path(&self.root) {
            self.watch_task = None;
            return;
        }
        let (root, git_root, seen) = (self.root.clone(), self.git_root.clone(), self.seen.clone());
        let start = cx.background_executor().spawn(async move { disk::watch(root, git_root, seen) });
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            let watcher = start.await;
            let _ = this.update(cx, |this, _| {
                this._watcher = watcher;
                this.watch_task = None;
            });
        }));
    }

    /// Take what the watcher sees a moment at a time, and read the index
    /// again when any of it is a file the index doesn't list or a listed
    /// one that is gone.
    fn listen(heard: smol::channel::Receiver<disk::Seen>, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            while let Ok(first) = heard.recv().await {
                cx.background_executor().timer(SETTLE).await;
                let mut paths = Vec::new();
                let mut everything = false;
                for seen in std::iter::once(first).chain(std::iter::from_fn(|| heard.try_recv().ok())) {
                    match seen {
                        Some(path) => paths.push(path),
                        None => everything = true,
                    }
                }
                let Ok((root, files)) = this.read_with(cx, |this, _| (this.root.clone(), this.files.clone())) else {
                    break;
                };
                let moved = everything
                    || cx
                        .background_executor()
                        .spawn(async move { paths.iter().any(|path| disk::changes_listing(&root, &files, path)) })
                        .await;
                if moved && this.update(cx, |this, cx| this.files_moved(cx)).is_err() {
                    break;
                }
            }
        })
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
        let read = cx.background_executor().spawn(async move { dove_git::read_state(&root) });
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

    /// Rebuild the file index in the background, saying how far it got
    /// ([`Self::is_indexing`]).
    pub fn reindex(&mut self, cx: &mut Context<Self>) {
        if self.none {
            return;
        }
        self.indexing = true;
        let read = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        self.read_so_far = read.clone();
        self.walk(read, cx);
    }

    /// Files came or went on disk: read the index again, keeping the one it
    /// has until the new one is read.
    fn files_moved(&mut self, cx: &mut Context<Self>) {
        if self.none {
            return;
        }
        if self.index_task.is_some() {
            self.stale = true;
            return;
        }
        self.walk(Arc::default(), cx);
    }

    fn walk(&mut self, read: Arc<std::sync::atomic::AtomicUsize>, cx: &mut Context<Self>) {
        self.stale = false;
        let root = self.root.clone();
        let old = self.files.clone();
        // Compared off the UI thread: most walks find the same files.
        let walk = cx.background_executor().spawn(async move {
            let files = index_files(&root, &read);
            (files != *old).then_some(files)
        });
        self.index_task = Some(cx.spawn(async move |this, cx| {
            let files = walk.await;
            let _ = this.update(cx, |this, cx| {
                let was_indexing = std::mem::replace(&mut this.indexing, false);
                this.index_task = None;
                let changed = files.is_some();
                if let Some(files) = files {
                    this.files = Arc::new(files);
                }
                if changed || was_indexing {
                    cx.emit(ProjectEvent::FilesChanged);
                    cx.notify();
                }
                if this.stale {
                    this.files_moved(cx);
                }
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
        self.notices.push(Notice { level, text: text.into() });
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

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use gpui_test::TestAppContext;

    use super::*;

    fn files(project: &Entity<Project>, cx: &TestAppContext) -> Arc<Vec<String>> {
        project.read_with(cx, |project, _| project.files().clone())
    }

    /// What the watcher sends when it sees `path`, and what follows it.
    fn seen(project: &Entity<Project>, path: &str, cx: &TestAppContext) {
        project.read_with(cx, |project, _| project.seen.try_send(Some(path.to_owned())).unwrap());
        cx.executor().advance_clock(SETTLE * 2);
        cx.run_until_parked();
    }

    #[test]
    fn files_made_or_removed_after_the_index_was_read_follow_it() {
        let root = std::env::temp_dir().join(format!("dove-project-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("README.md"), "").unwrap();
        let cx = TestAppContext::single();
        let project = cx.update(|cx| cx.new(|cx| Project::new(root.clone(), cx)));
        cx.run_until_parked();
        assert_eq!(*files(&project, &cx), ["README.md"]);

        // The terminal makes a file.
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src").join("newfile.rs"), "").unwrap();
        seen(&project, "src/newfile.rs", &cx);
        assert_eq!(*files(&project, &cx), ["README.md", "src/newfile.rs"]);
        assert!(!project.read_with(&cx, |project, _| project.is_indexing()), "read again without saying so");

        // Saving a listed file keeps the index it has.
        let before = files(&project, &cx);
        std::fs::write(root.join("README.md"), "# Hello").unwrap();
        seen(&project, "README.md", &cx);
        assert!(Arc::ptr_eq(&before, &files(&project, &cx)));

        std::fs::remove_dir_all(root.join("src")).unwrap();
        seen(&project, "src", &cx);
        assert_eq!(*files(&project, &cx), ["README.md"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
