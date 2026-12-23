//! Safe, debounced, symlink-aware OS file watcher for `<config>/dove/themes/`.
//!
//! When a user edits a theme file on disk:
//! - Valid edits update the shared [`ThemeRegistry`] and emit [`ThemeReloadEvent::Updated`].
//! - Broken JSON or invalid color values keep the **previous valid theme active**
//!   and emit [`ThemeReloadEvent::Error`] so the UI can show a non-destructive toast.
//! - Fixing the file recovers cleanly and emits [`ThemeReloadEvent::Updated`].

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

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::{
    registry::{ThemeRegistry, is_theme_filename},
    types::ThemeKey,
};

/// Event emitted by [`ThemeWatcher`] whenever user theme files change on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeReloadEvent {
    /// One or more user theme files were added, updated, or removed cleanly.
    Updated { changed_paths: Vec<PathBuf>, themes: Vec<ThemeKey>, revision: u64 },
    /// A theme file failed to parse or validate; the previous valid theme remains active.
    Error { path: PathBuf, message: String },
}

/// Snapshot of a user theme file's last observed raw text and error state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FileState {
    raw_text: Option<String>,
    last_error: Option<String>,
}

/// OS watcher monitoring `<config>/dove/themes/` (and any symlink targets) with
/// 100 ms trailing-edge debounce.
pub struct ThemeWatcher {
    _watcher: Arc<Mutex<RecommendedWatcher>>,
    stop: mpsc::Sender<()>,
}

impl ThemeWatcher {
    /// Start watching `themes_dir`, updating `registry` safely on valid changes
    /// and invoking `on_event` on a background thread.
    ///
    /// If `themes_dir` does not exist yet, watches its nearest existing ancestor
    /// directory and attaches to `themes_dir` automatically once created.
    pub fn start(
        themes_dir: PathBuf,
        registry: Arc<Mutex<ThemeRegistry>>,
        on_event: impl Fn(ThemeReloadEvent) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let (fs_tx, fs_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let watched_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        let tracked_targets: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

        let notify_tx = fs_tx.clone();
        let filter_targets = tracked_targets.clone();
        let watch_dir_name = themes_dir.file_name().map(std::ffi::OsStr::to_os_string);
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
                    if is_theme_filename(p) {
                        return true;
                    }
                    if let Some(ref name) = watch_dir_name
                        && p.file_name() == Some(name.as_os_str())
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

        // Watch `themes_dir` if it exists (plus symlink target if symlinked), or its parent otherwise.
        attach_watches(&watcher, &watched_dirs, &tracked_targets, &themes_dir);

        // Seed initial file snapshots from disk so only subsequent changes fire events.
        let mut initial_states: HashMap<PathBuf, FileState> = HashMap::new();
        for path in list_theme_files(&themes_dir) {
            let raw = std::fs::read_to_string(&path).ok();
            initial_states.insert(path, FileState { raw_text: raw, last_error: None });
        }

        let revision = Arc::new(AtomicU64::new(0));
        let on_event = Arc::new(on_event);
        let worker_watcher = watcher.clone();
        let worker_watched = watched_dirs.clone();
        let worker_targets = tracked_targets.clone();

        let _ = std::thread::Builder::new().name("dove-theme-watcher".into()).spawn(move || {
            const DEBOUNCE: Duration = Duration::from_millis(100);
            const MAX_DEBOUNCE: Duration = Duration::from_millis(300);
            const MAX_TORN_RETRIES: u8 = 4;
            const TORN_RETRY_DELAY: Duration = Duration::from_millis(25);

            let mut states = initial_states;

            loop {
                match fs_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(()) => {
                        let first = Instant::now();
                        let max_deadline = first + MAX_DEBOUNCE;
                        let mut quiet_deadline = (first + DEBOUNCE).min(max_deadline);

                        loop {
                            let now = Instant::now();
                            if now >= quiet_deadline {
                                break;
                            }
                            let remaining = quiet_deadline.saturating_duration_since(now);
                            match fs_rx.recv_timeout(remaining) {
                                Ok(()) => {
                                    quiet_deadline = (Instant::now() + DEBOUNCE).min(max_deadline);
                                }
                                Err(mpsc::RecvTimeoutError::Timeout) => break,
                                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                            }
                            if stop_rx.try_recv().is_ok() {
                                return;
                            }
                        }

                        if stop_rx.try_recv().is_ok() {
                            return;
                        }

                        // Re-attach watches in case `themes_dir` or new symlink targets appeared.
                        attach_watches(&worker_watcher, &worker_watched, &worker_targets, &themes_dir);

                        let events = scan_and_apply(&themes_dir, &registry, &mut states, &revision, MAX_TORN_RETRIES, || {
                            match stop_rx.recv_timeout(TORN_RETRY_DELAY) {
                                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => false,
                                Err(mpsc::RecvTimeoutError::Timeout) => true,
                            }
                        });

                        for event in events {
                            on_event(event);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if stop_rx.try_recv().is_ok() {
                            return;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });

        Ok(Self { _watcher: watcher, stop: stop_tx })
    }
}

impl Drop for ThemeWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

fn list_theme_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_theme_filename(p)).collect();
    paths.sort();
    paths
}

fn watch_one_dir(watcher: &Arc<Mutex<RecommendedWatcher>>, watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>, dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut guard = watched_dirs.lock().unwrap_or_else(PoisonError::into_inner);
    if !guard.insert(key) {
        return;
    }
    drop(guard);
    if let Ok(mut w) = watcher.lock()
        && let Err(err) = w.watch(dir, RecursiveMode::NonRecursive)
    {
        log::debug!("dove-theme watcher could not watch {}: {err}", dir.display());
    }
}

fn attach_watches(
    watcher: &Arc<Mutex<RecommendedWatcher>>,
    watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
    tracked_targets: &Arc<Mutex<HashSet<PathBuf>>>,
    themes_dir: &Path,
) {
    let resolved_dir = dove_config::paths::resolve_write_target(themes_dir);
    if themes_dir.is_dir() {
        watch_one_dir(watcher, watched_dirs, themes_dir);
        if resolved_dir != themes_dir && resolved_dir.is_dir() {
            watch_one_dir(watcher, watched_dirs, &resolved_dir);
        }
        // Watch symlink target parent directories for individual symlinked theme files.
        for file in list_theme_files(themes_dir) {
            let target = dove_config::paths::resolve_write_target(&file);
            if target != file {
                let mut tguard = tracked_targets.lock().unwrap_or_else(PoisonError::into_inner);
                tguard.insert(target.clone());
                if let Ok(canon) = std::fs::canonicalize(&target) {
                    tguard.insert(canon);
                }
                drop(tguard);
                if let Some(parent) = target.parent() {
                    watch_one_dir(watcher, watched_dirs, parent);
                }
            }
        }
    } else if let Some(parent) = themes_dir.parent() {
        // Watch parent so creating `<config>/dove/themes` later attaches automatically.
        watch_one_dir(watcher, watched_dirs, parent);
    }
}

fn scan_and_apply(
    themes_dir: &Path,
    registry: &Arc<Mutex<ThemeRegistry>>,
    states: &mut HashMap<PathBuf, FileState>,
    revision: &AtomicU64,
    max_torn_retries: u8,
    mut wait_for_retry: impl FnMut() -> bool,
) -> Vec<ThemeReloadEvent> {
    let mut retries = 0u8;
    let current_files: BTreeMap<PathBuf, String> = loop {
        let paths = list_theme_files(themes_dir);
        let mut map = BTreeMap::new();
        let mut torn = false;

        for path in paths {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            // A previously non-empty file transiently empty during O_TRUNC + write: wait briefly.
            if text.is_empty()
                && retries < max_torn_retries
                && states.get(&path).and_then(|s| s.raw_text.as_deref()).is_some_and(|prev| !prev.is_empty())
            {
                torn = true;
                break;
            }
            map.insert(path, text);
        }

        if !torn {
            break map;
        }
        retries += 1;
        if !wait_for_retry() {
            return Vec::new();
        }
    };

    let mut events = Vec::new();
    let mut updated_paths = Vec::new();
    let mut updated_keys = Vec::new();

    // 1. Handle removed files.
    let removed: Vec<PathBuf> = states.keys().filter(|p| !current_files.contains_key(*p)).cloned().collect();
    if !removed.is_empty() {
        let mut reg = registry.lock().unwrap_or_else(PoisonError::into_inner);
        for path in removed {
            states.remove(&path);
            let keys = reg.remove_user_file(&path);
            updated_paths.push(path);
            updated_keys.extend(keys);
        }
    }

    // 2. Handle added or modified files.
    for (path, text) in current_files {
        let prev = states.get(&path).cloned().unwrap_or_default();
        if prev.raw_text.as_deref() == Some(text.as_str()) {
            continue;
        }

        let mut reg = registry.lock().unwrap_or_else(PoisonError::into_inner);
        match reg.reload_user_file(&path) {
            Ok(keys) => {
                states.insert(path.clone(), FileState { raw_text: Some(text), last_error: None });
                updated_paths.push(path);
                updated_keys.extend(keys);
            }
            Err(diag) => {
                // Keep the previous valid theme active in `registry`!
                let changed_err = prev.last_error.as_deref() != Some(diag.message.as_str());
                states.insert(path.clone(), FileState { raw_text: Some(text), last_error: Some(diag.message.clone()) });
                if changed_err {
                    events.push(ThemeReloadEvent::Error { path, message: diag.message });
                }
            }
        }
    }

    if !updated_paths.is_empty() {
        let rev = revision.fetch_add(1, Ordering::Relaxed) + 1;
        events.push(ThemeReloadEvent::Updated { changed_paths: updated_paths, themes: updated_keys, revision: rev });
    }

    events
}
