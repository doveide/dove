//! Hot-reload OS file watcher (`notify`) for user `<config>/dove/tasks.jsonc`
//! and project `<project>/.dove/tasks.jsonc` files.
//!
//! Features:
//! - 80ms trailing-edge debounce (capped at 300ms)
//! - Symlink-target watching (safe for dotfiles repos)
//! - Torn-read retry for non-atomic external editors
//! - Deferred `.dove/` directory creation detection when `watch_project` is
//!   called on a repo that does not have `.dove/` yet
//! - Non-destructive rollback on broken JSONC syntax: keeps the previous valid
//!   tasks while surfacing `parse_error` and diagnostics to the UI

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use dove_config::paths as config_paths;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::{
    model::{TaskDefinition, TaskSource, TasksLoadResult, merge_tasks, parse_tasks_jsonc},
    paths::{TASKS_JSON, TASKS_JSONC, is_tasks_filename, resolve_tasks_file},
};

/// Snapshot of a single project's `.dove/tasks.jsonc` load state.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjectTasksSnapshot {
    pub path: PathBuf,
    pub result: TasksLoadResult,
    pub kept_previous: bool,
}

/// Change notification emitted whenever any tracked user or project tasks file
/// changes on disk.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TasksChanged {
    /// Monotonically increasing revision counter.
    pub revision: u64,
    /// Paths whose raw content changed in this batch.
    pub paths: Vec<PathBuf>,
    /// Effective user-global tasks load result (retaining previous valid tasks
    /// when `user_kept_previous` is `true`).
    pub user: TasksLoadResult,
    /// Active user tasks file path.
    pub user_path: PathBuf,
    /// `true` when the user tasks file currently has a JSONC syntax error and
    /// previous valid user tasks were preserved.
    pub user_kept_previous: bool,
    /// Effective project-local tasks snapshots keyed by project root.
    pub projects: BTreeMap<PathBuf, ProjectTasksSnapshot>,
}

impl TasksChanged {
    /// Merged tasks visible for `project_root` (user tasks overridden by
    /// project tasks with the same exact `label`).
    pub fn merged_for(&self, project_root: Option<&Path>) -> Vec<TaskDefinition> {
        match project_root.and_then(|root| self.projects.get(root)) {
            Some(proj) => merge_tasks(&self.user.tasks, &proj.result.tasks),
            None => self.user.tasks.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct DirSnapshot {
    dir: PathBuf,
    active_path: PathBuf,
    raw_text: Option<String>,
    last_valid: TasksLoadResult,
    current: TasksLoadResult,
    kept_previous: bool,
}

impl DirSnapshot {
    fn new(dir: PathBuf, is_project: bool) -> Self {
        let (path, raw_text, parsed) = Self::read(&dir, is_project);
        let kept_previous = parsed.parse_error.is_some();
        let last_valid = if kept_previous { TasksLoadResult::default() } else { parsed.clone() };
        Self { dir, active_path: path, raw_text, last_valid, current: parsed, kept_previous }
    }

    fn read(dir: &Path, is_project: bool) -> (PathBuf, Option<String>, TasksLoadResult) {
        let path = resolve_tasks_file(dir);
        let source = if is_project { TaskSource::Project(path.clone()) } else { TaskSource::User(path.clone()) };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let parsed = parse_tasks_jsonc(&text, source);
                (path, Some(text), parsed)
            }
            Err(_) => (path, None, TasksLoadResult::default()),
        }
    }

    fn is_potentially_torn(&self, raw_text: &Option<String>, parsed: &TasksLoadResult) -> bool {
        let had_content = self.raw_text.as_deref().is_some_and(|t| !t.is_empty());
        had_content && (raw_text.as_deref().is_none_or(str::is_empty) || parsed.parse_error.is_some())
    }

    fn apply(&mut self, path: PathBuf, raw_text: Option<String>, parsed: TasksLoadResult) {
        self.active_path = path;
        self.raw_text = raw_text;
        self.kept_previous = parsed.parse_error.is_some();
        if self.kept_previous {
            self.current =
                TasksLoadResult { tasks: self.last_valid.tasks.clone(), diagnostics: parsed.diagnostics, parse_error: parsed.parse_error };
        } else {
            self.last_valid = parsed.clone();
            self.current = parsed;
        }
    }
}

struct WatcherState {
    user: DirSnapshot,
    projects: BTreeMap<PathBuf, DirSnapshot>,
}

impl WatcherState {
    fn build_event(&self, revision: u64, paths: Vec<PathBuf>) -> TasksChanged {
        let projects = self
            .projects
            .iter()
            .map(|(root, snap)| {
                (
                    root.clone(),
                    ProjectTasksSnapshot {
                        path: snap.active_path.clone(),
                        result: snap.current.clone(),
                        kept_previous: snap.kept_previous,
                    },
                )
            })
            .collect();
        TasksChanged {
            revision,
            paths,
            user: self.user.current.clone(),
            user_path: self.user.active_path.clone(),
            user_kept_previous: self.user.kept_previous,
            projects,
        }
    }
}

/// Global OS file watcher for user `<config>/dove/tasks.jsonc` and project
/// `<project>/.dove/tasks.jsonc` files.
pub struct TasksWatcher {
    watcher: Arc<Mutex<RecommendedWatcher>>,
    watched_dirs: Arc<Mutex<HashMap<PathBuf, usize>>>,
    tracked_targets: Arc<Mutex<HashSet<PathBuf>>>,
    pending_projects: Arc<Mutex<HashSet<PathBuf>>>,
    state: Arc<Mutex<WatcherState>>,
    stop: mpsc::Sender<()>,
}

impl TasksWatcher {
    /// Start watching `user_config_dir` (and any symlink target directory for
    /// its tasks file). Calls `on_change` on a background thread whenever any
    /// tracked user or project tasks file changes on disk.
    pub fn start(user_config_dir: PathBuf, on_change: impl Fn(TasksChanged) + Send + Sync + 'static) -> anyhow::Result<Self> {
        let (fs_tx, fs_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let watched_dirs: Arc<Mutex<HashMap<PathBuf, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let tracked_targets: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        let pending_projects: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        let state =
            Arc::new(Mutex::new(WatcherState { user: DirSnapshot::new(user_config_dir.clone(), false), projects: BTreeMap::new() }));

        let notify_tx = fs_tx.clone();
        let filter_targets = tracked_targets.clone();
        let filter_pending = pending_projects.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            let Ok(event) = res else {
                let _ = notify_tx.send(());
                return;
            };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let relevant = event.paths.is_empty()
                || event.paths.iter().any(|p| {
                    if p.file_name().is_some_and(is_tasks_filename) {
                        return true;
                    }
                    if p.file_name().is_some_and(|n| n == ".dove")
                        && !filter_pending.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
                    {
                        return true;
                    }
                    let targets = filter_targets.lock().unwrap_or_else(PoisonError::into_inner);
                    if targets.contains(p) {
                        return true;
                    }
                    std::fs::canonicalize(p).ok().is_some_and(|canon| targets.contains(&canon))
                });
            if relevant {
                let _ = notify_tx.send(());
            }
        })?;
        let watcher = Arc::new(Mutex::new(watcher));

        for candidate in [user_config_dir.join(TASKS_JSONC), user_config_dir.join(TASKS_JSON)] {
            track_path(&watcher, &watched_dirs, &tracked_targets, &candidate);
        }
        watch_dir_shared(&watcher, &watched_dirs, &user_config_dir);

        let revision = Arc::new(AtomicU64::new(0));
        let on_change = Arc::new(on_change);
        let thread_watcher = watcher.clone();
        let thread_watched_dirs = watched_dirs.clone();
        let thread_targets = tracked_targets.clone();
        let thread_pending = pending_projects.clone();
        let thread_state = state.clone();

        let _ = std::thread::Builder::new().name("dove-tasks-watcher".into()).spawn(move || {
            const DEBOUNCE: Duration = Duration::from_millis(80);
            const MAX_DEBOUNCE: Duration = Duration::from_millis(300);
            const MAX_TORN_RETRIES: u8 = 5;
            const TORN_RETRY_DELAY: Duration = Duration::from_millis(20);

            loop {
                match fs_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(()) => {
                        let first = Instant::now();
                        let max_deadline = first + MAX_DEBOUNCE;
                        let mut quiet_deadline = (first + DEBOUNCE).min(max_deadline);
                        while let Some(rem) = quiet_deadline.checked_duration_since(Instant::now()) {
                            match fs_rx.recv_timeout(rem) {
                                Ok(()) => {
                                    quiet_deadline = (Instant::now() + DEBOUNCE).min(max_deadline);
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if stop_rx.try_recv().is_ok() {
                            break;
                        }
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                if stop_rx.try_recv().is_ok() {
                    break;
                }

                // Upgrade pending projects whose `.dove/` directory has now appeared.
                let ready_dirs: Vec<PathBuf> = {
                    let mut pending = thread_pending.lock().unwrap_or_else(PoisonError::into_inner);
                    let ready: Vec<PathBuf> = pending.iter().filter(|d| d.is_dir()).cloned().collect();
                    for dir in &ready {
                        pending.remove(dir);
                    }
                    ready
                };
                for dove_dir in ready_dirs {
                    for candidate in [dove_dir.join(TASKS_JSONC), dove_dir.join(TASKS_JSON)] {
                        track_path(&thread_watcher, &thread_watched_dirs, &thread_targets, &candidate);
                    }
                    watch_dir_shared(&thread_watcher, &thread_watched_dirs, &dove_dir);
                }

                let mut torn_retries = 0u8;
                let maybe_event = loop {
                    // Collect directories to read outside the state lock.
                    let (user_dir, project_entries): (PathBuf, Vec<(PathBuf, PathBuf)>) = {
                        let guard = thread_state.lock().unwrap_or_else(PoisonError::into_inner);
                        (guard.user.dir.clone(), guard.projects.iter().map(|(root, snap)| (root.clone(), snap.dir.clone())).collect())
                    };

                    let user_read = DirSnapshot::read(&user_dir, false);
                    let project_reads: Vec<(PathBuf, (PathBuf, Option<String>, TasksLoadResult))> =
                        project_entries.into_iter().map(|(root, dir)| (root, DirSnapshot::read(&dir, true))).collect();

                    let outcome = {
                        let mut guard = thread_state.lock().unwrap_or_else(PoisonError::into_inner);
                        let mut needs_retry = false;
                        let mut changed_paths = Vec::new();

                        let user_changed = user_read.0 != guard.user.active_path || user_read.1 != guard.user.raw_text;
                        if user_changed && torn_retries < MAX_TORN_RETRIES && guard.user.is_potentially_torn(&user_read.1, &user_read.2) {
                            needs_retry = true;
                        }

                        if !needs_retry {
                            for (root, (path, raw, parsed)) in &project_reads {
                                if let Some(snap) = guard.projects.get(root) {
                                    let changed = *path != snap.active_path || *raw != snap.raw_text;
                                    if changed && torn_retries < MAX_TORN_RETRIES && snap.is_potentially_torn(raw, parsed) {
                                        needs_retry = true;
                                        break;
                                    }
                                }
                            }
                        }

                        if needs_retry {
                            Err(())
                        } else {
                            if user_changed {
                                changed_paths.push(user_read.0.clone());
                                guard.user.apply(user_read.0, user_read.1, user_read.2);
                            }
                            for (root, (path, raw, parsed)) in project_reads {
                                if let Some(snap) = guard.projects.get_mut(&root) {
                                    let changed = path != snap.active_path || raw != snap.raw_text;
                                    if changed {
                                        changed_paths.push(path.clone());
                                        snap.apply(path, raw, parsed);
                                    }
                                }
                            }
                            if changed_paths.is_empty() {
                                Ok(None)
                            } else {
                                let rev = revision.fetch_add(1, Ordering::Relaxed) + 1;
                                Ok(Some(guard.build_event(rev, changed_paths)))
                            }
                        }
                    };

                    match outcome {
                        Ok(ev) => break ev,
                        Err(()) => {
                            torn_retries += 1;
                            if stop_rx.recv_timeout(TORN_RETRY_DELAY) != Err(mpsc::RecvTimeoutError::Timeout) {
                                return;
                            }
                        }
                    }
                };

                if let Some(event) = maybe_event {
                    on_change(event);
                }
            }
        });

        Ok(Self { watcher, watched_dirs, tracked_targets, pending_projects, state, stop: stop_tx })
    }

    /// Register a project's `.dove/` directory for live hot-reload (including
    /// deferred `.dove/` directory creation). Returns the project's initial
    /// loaded snapshot.
    pub fn watch_project(&self, project_root: &Path) -> ProjectTasksSnapshot {
        let dove_dir = project_root.join(".dove");
        for candidate in [dove_dir.join(TASKS_JSONC), dove_dir.join(TASKS_JSON)] {
            track_path(&self.watcher, &self.watched_dirs, &self.tracked_targets, &candidate);
        }
        if dove_dir.is_dir() {
            watch_dir_shared(&self.watcher, &self.watched_dirs, &dove_dir);
        } else if project_root.is_dir() {
            self.pending_projects.lock().unwrap_or_else(PoisonError::into_inner).insert(dove_dir.clone());
            watch_dir_shared(&self.watcher, &self.watched_dirs, project_root);
        }

        let snap = DirSnapshot::new(dove_dir, true);
        let out = ProjectTasksSnapshot { path: snap.active_path.clone(), result: snap.current.clone(), kept_previous: snap.kept_previous };
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.projects.insert(project_root.to_path_buf(), snap);
        out
    }

    /// Current snapshot of all watched user and project tasks.
    pub fn snapshot(&self) -> TasksChanged {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.build_event(0, Vec::new())
    }
}

fn track_path(
    watcher: &Arc<Mutex<RecommendedWatcher>>,
    watched_dirs: &Arc<Mutex<HashMap<PathBuf, usize>>>,
    tracked_targets: &Arc<Mutex<HashSet<PathBuf>>>,
    path: &Path,
) {
    {
        let mut targets = tracked_targets.lock().unwrap_or_else(PoisonError::into_inner);
        targets.insert(path.to_path_buf());
        if let Ok(canon) = std::fs::canonicalize(path) {
            targets.insert(canon);
        }
    }
    if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        let resolved = config_paths::resolve_write_target(path);
        {
            let mut targets = tracked_targets.lock().unwrap_or_else(PoisonError::into_inner);
            targets.insert(resolved.clone());
            if let Ok(canon) = std::fs::canonicalize(&resolved) {
                targets.insert(canon);
            }
        }
        if let Some(target_dir) = resolved.parent() {
            watch_dir_shared(watcher, watched_dirs, target_dir);
        }
    }
}

fn watch_dir_shared(watcher: &Arc<Mutex<RecommendedWatcher>>, watched_dirs: &Arc<Mutex<HashMap<PathBuf, usize>>>, dir: &Path) {
    if !dir.exists() && std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let mut dirs = watched_dirs.lock().unwrap_or_else(PoisonError::into_inner);
    let count = dirs.entry(dir.to_path_buf()).or_insert(0);
    if *count == 0 {
        let mut w = watcher.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(err) = w.watch(dir, RecursiveMode::NonRecursive) {
            log::debug!("dove-tasks watcher could not watch {}: {err}", dir.display());
            return;
        }
    }
    *count += 1;
}

impl Drop for TasksWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_watcher_hot_reloads_keeps_previous_on_syntax_error_and_handles_deferred_project_dir() {
        let root = std::env::temp_dir().join(format!("dove-tasks-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg_dir = root.join("config");
        let project_dir = root.join("project");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();

        let user_file = cfg_dir.join("tasks.jsonc");
        std::fs::write(&user_file, r#"[ { "label": "hello", "command": "echo hi" } ]"#).unwrap();

        let (tx, rx) = mpsc::channel();
        let watcher = TasksWatcher::start(cfg_dir.clone(), move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();
        watcher.watch_project(&project_dir);

        // Initial snapshot has user task and no project tasks.
        let init = watcher.snapshot();
        assert_eq!(init.user.tasks.len(), 1);
        assert_eq!(init.user.tasks[0].label, "hello");

        std::thread::sleep(Duration::from_millis(120));

        // 1. Valid edit to user tasks.jsonc hot-reloads immediately.
        std::fs::write(
            &user_file,
            r#"[
              // updated
              { "label": "test", "command": "cargo", "args": ["test"], },
            ]"#,
        )
        .unwrap();
        let ev1 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on valid edit");
        assert!(!ev1.user_kept_previous);
        assert!(ev1.user.parse_error.is_none());
        assert_eq!(ev1.user.tasks.len(), 1);
        assert_eq!(ev1.user.tasks[0].label, "test");

        // 2. Broken JSONC edit keeps previous valid tasks and reports parse_error.
        std::fs::write(&user_file, "[ { \"label\": \"broken\"").unwrap();
        let ev2 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on syntax error");
        assert!(ev2.user_kept_previous);
        assert!(ev2.user.parse_error.is_some());
        assert_eq!(ev2.user.tasks.len(), 1);
        assert_eq!(ev2.user.tasks[0].label, "test");

        // 3. Recovery clears parse_error and loads new task.
        std::fs::write(&user_file, r#"[ { "label": "fmt", "command": "cargo fmt" } ]"#).unwrap();
        let ev3 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on recovery");
        assert!(!ev3.user_kept_previous);
        assert!(ev3.user.parse_error.is_none());
        assert_eq!(ev3.user.tasks.len(), 1);
        assert_eq!(ev3.user.tasks[0].label, "fmt");

        // 4. Deferred `.dove/tasks.jsonc` creation in project root is noticed and merged.
        std::fs::create_dir_all(project_dir.join(".dove")).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(project_dir.join(".dove").join("tasks.jsonc"), r#"[ { "label": "proj-check", "command": "cargo check" } ]"#)
            .unwrap();
        let ev4 = rx.recv_timeout(Duration::from_secs(5)).expect("deferred .dove/tasks.jsonc should fire");
        let merged = ev4.merged_for(Some(&project_dir));
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].label, "fmt");
        assert!(!merged[0].source.is_project());
        assert_eq!(merged[1].label, "proj-check");
        assert!(merged[1].source.is_project());

        let _ = std::fs::remove_dir_all(&root);
    }
}
