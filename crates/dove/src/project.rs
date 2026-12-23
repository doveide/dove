//! The opened folder: its file index, its git state, and the notices listed
//! under the top strip's bell. Panes observe the [`Project`] entity instead of each polling
//! the disk on their own. The index follows the disk: files an agent, the terminal or git
//! adds or removes are listed a moment later ([`disk`]).

mod disk;
pub mod trigram;

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use dove_git::RepoState;
use gpui_kit::*;

/// How often an active project checks whether disk changes require a git
/// refresh and emits [`ProjectEvent::Tick`].
const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Calm fallback git status refresh interval for an active project when the
/// filesystem watcher has reported no git-relevant changes.
const IDLE_GIT_POLL_INTERVAL: Duration = Duration::from_secs(30);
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
    /// Live trigram inverted index for instant project-wide text search, kept
    /// fresh by [`Self::_watcher`].
    trigrams: Arc<trigram::TrigramTracker>,
    trigram_task: Option<Task<()>>,
    trigram_cancel: Arc<AtomicBool>,
    /// Set by the filesystem watcher whenever `.git` refs/index/HEAD or a
    /// non-ignored worktree file changes, so active polling only runs
    /// `dove_git::read_state` when needed (with a calm fallback interval).
    git_dirty: Arc<AtomicBool>,
    /// When [`Self::refresh_git`] last started, for [`IDLE_GIT_POLL_INTERVAL`].
    last_git_poll: Instant,
    /// Whether this project is currently shown in its window. Background
    /// projects pause their poll loop until switched back into view.
    active: bool,
    _listen: Task<()>,
    _poll: Task<()>,
    /// No folder: the window has no project open (crate::projects). The
    /// root is the home folder; nothing is indexed, watched or polled.
    none: bool,
}

impl EventEmitter<ProjectEvent> for Project {}

impl Drop for Project {
    fn drop(&mut self) {
        self.trigram_cancel.store(true, Ordering::Relaxed);
    }
}

impl Project {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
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
            trigrams: Arc::new(trigram::TrigramTracker::new()),
            trigram_task: None,
            trigram_cancel: Arc::new(AtomicBool::new(false)),
            git_dirty: Arc::new(AtomicBool::new(false)),
            last_git_poll: Instant::now(),
            active: true,
            _listen: Self::listen(heard, cx),
            _poll: Self::spawn_poll(cx),
            none: false,
        };
        this.refresh_git(cx);
        this.reindex(cx);
        this.watch(cx);
        this
    }

    fn spawn_poll(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let alive = this.update(cx, |this, cx| {
                    if !this.active || this.none {
                        return;
                    }
                    let dirty = this.git_dirty.swap(false, Ordering::AcqRel);
                    if dirty || this.last_git_poll.elapsed() >= IDLE_GIT_POLL_INTERVAL {
                        this.refresh_git(cx);
                    }
                    if this.trigrams.needs_rebuild() {
                        this.maybe_rebuild_trigrams(cx);
                    }
                    cx.emit(ProjectEvent::Tick);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
    }

    /// Pause or resume background polling for this project. Inactive projects
    /// in a multi-project window stop ticking until switched back into view,
    /// where they refresh git state immediately.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.none || self.active == active {
            return;
        }
        self.active = active;
        if active {
            self._poll = Self::spawn_poll(cx);
            self.git_dirty.store(false, Ordering::Release);
            self.refresh_git(cx);
            cx.emit(ProjectEvent::Tick);
        } else {
            self._poll = Task::ready(());
        }
    }

    /// Whether periodic polling is active (false for hidden background projects).
    #[cfg(test)]
    pub fn is_active(&self) -> bool {
        self.active && !self.none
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
            trigrams: Arc::new(trigram::TrigramTracker::new()),
            trigram_task: None,
            trigram_cancel: Arc::new(AtomicBool::new(false)),
            git_dirty: Arc::new(AtomicBool::new(false)),
            last_git_poll: Instant::now(),
            active: false,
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

    /// Snapshot of the live trigram index for fast project search, available
    /// once the filesystem watcher is active and the background build finishes.
    pub fn trigrams(&self) -> Option<trigram::TrigramSnapshot> {
        self._watcher.is_some().then(|| self.trigrams.snapshot()).flatten()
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
        self.cancel_trigrams();
        self.trigrams.clear();
        cx.emit(ProjectEvent::RootChanged);
        self.refresh_git(cx);
        self.reindex(cx);
        self.watch(cx);
        cx.notify();
    }

    fn cancel_trigrams(&mut self) {
        self.trigram_cancel.store(true, Ordering::Relaxed);
        self.trigram_cancel = Arc::new(AtomicBool::new(false));
        self.trigram_task = None;
    }

    /// Build or refresh the trigram inverted index in the background once the
    /// live filesystem watcher is installed and the file list is ready.
    fn maybe_rebuild_trigrams(&mut self, cx: &mut Context<Self>) {
        if self.none || self.indexing || self.files.is_empty() || self._watcher.is_none() || crate::remote::fs::is_ssh_path(&self.root) {
            return;
        }
        self.cancel_trigrams();
        let generation = self.trigrams.begin_build();
        let root = self.root.clone();
        let files = self.files.clone();
        let cancel = self.trigram_cancel.clone();
        let tracker = self.trigrams.clone();
        let build = cx.background_executor().spawn(async move {
            match trigram::TrigramIndex::build(&root, files, &cancel) {
                Some(index) => tracker.finish_build(generation, Arc::new(index)),
                None => tracker.abort_build(generation),
            }
        });
        self.trigram_task = Some(cx.spawn(async move |this, cx| {
            build.await;
            let _ = this.update(cx, |this, _| {
                this.trigram_task = None;
            });
        }));
    }

    /// Watch the root for files that come and go, from the background:
    /// watching a big folder on Linux reads all of it.
    fn watch(&mut self, cx: &mut Context<Self>) {
        self._watcher = None;
        if crate::remote::fs::is_ssh_path(&self.root) {
            self.watch_task = None;
            return;
        }
        let (root, git_root, seen, git_dirty, trigrams) =
            (self.root.clone(), self.git_root.clone(), self.seen.clone(), self.git_dirty.clone(), self.trigrams.clone());
        let start = cx.background_executor().spawn(async move { disk::watch(root, git_root, seen, git_dirty, trigrams) });
        self.watch_task = Some(cx.spawn(async move |this, cx| {
            let watcher = start.await;
            let _ = this.update(cx, |this, cx| {
                this._watcher = watcher;
                this.watch_task = None;
                if this._watcher.is_some() && this.trigrams.needs_rebuild() {
                    this.maybe_rebuild_trigrams(cx);
                }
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
        self.last_git_poll = Instant::now();
        self.git_dirty.store(false, Ordering::Release);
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
                if changed || this.trigrams.needs_rebuild() {
                    this.maybe_rebuild_trigrams(cx);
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

fn index_files(root: &Path, read: &AtomicUsize) -> Vec<String> {
    struct Flush<'a> {
        local: Vec<String>,
        target: &'a Mutex<Vec<String>>,
    }
    impl Drop for Flush<'_> {
        fn drop(&mut self) {
            if !self.local.is_empty() {
                self.target.lock().unwrap_or_else(std::sync::PoisonError::into_inner).append(&mut self.local);
            }
        }
    }
    let collected: Mutex<Vec<String>> = Mutex::new(Vec::new());
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build_parallel()
        .run(|| {
            let mut batch = Flush { local: Vec::with_capacity(256), target: &collected };
            Box::new(move |entry| {
                if read.load(Ordering::Relaxed) >= MAX_INDEXED_FILES {
                    return ignore::WalkState::Quit;
                }
                let Ok(entry) = entry else { return ignore::WalkState::Continue };
                if !entry.file_type().is_some_and(|kind| kind.is_file()) {
                    return ignore::WalkState::Continue;
                }
                if let Some(relative) = dove_git::relative_path(root, entry.path()) {
                    let count = read.fetch_add(1, Ordering::Relaxed) + 1;
                    batch.local.push(relative);
                    if batch.local.len() >= 256 {
                        batch.target.lock().unwrap_or_else(std::sync::PoisonError::into_inner).append(&mut batch.local);
                    }
                    if count >= MAX_INDEXED_FILES {
                        return ignore::WalkState::Quit;
                    }
                }
                ignore::WalkState::Continue
            })
        });
    let mut files = collected.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    files.sort_unstable();
    if files.len() > MAX_INDEXED_FILES {
        files.truncate(MAX_INDEXED_FILES);
    }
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

    #[test]
    fn inactive_project_pauses_tick_polling_until_reactivated() {
        use std::sync::atomic::AtomicUsize;

        let root = std::env::temp_dir().join(format!("dove-project-pause-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let cx = TestAppContext::single();
        let ticks = Arc::new(AtomicUsize::new(0));
        let ticks_seen = ticks.clone();
        let project = cx.update(|cx| {
            let project = cx.new(|cx| Project::new(root.clone(), cx));
            cx.subscribe(&project, move |_, event: &ProjectEvent, _| {
                if matches!(event, ProjectEvent::Tick) {
                    ticks_seen.fetch_add(1, Ordering::Relaxed);
                }
            })
            .detach();
            project
        });
        cx.run_until_parked();

        // Pause polling (as when switching away to another project).
        cx.update(|cx| project.update(cx, |project, cx| project.set_active(false, cx)));
        assert!(!project.read_with(&cx, |project, _| project.is_active()));
        let before = ticks.load(Ordering::Relaxed);
        cx.executor().advance_clock(POLL_INTERVAL * 5);
        cx.run_until_parked();
        assert_eq!(ticks.load(Ordering::Relaxed), before, "paused project must not emit periodic ticks");

        // Reactivating immediately emits a catch-up tick and resumes polling.
        cx.update(|cx| project.update(cx, |project, cx| project.set_active(true, cx)));
        cx.run_until_parked();
        let after_resume = ticks.load(Ordering::Relaxed);
        assert!(after_resume > before, "reactivating project emits an immediate catch-up tick");

        cx.executor().advance_clock(POLL_INTERVAL * 2);
        cx.run_until_parked();
        assert!(ticks.load(Ordering::Relaxed) > after_resume, "reactivated project resumes periodic polling");
        let _ = std::fs::remove_dir_all(&root);
    }
}
