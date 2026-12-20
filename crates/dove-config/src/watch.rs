//! Global OS file watcher (`notify`) with debouncing, symlink-target
//! watching, and fine-grained key diffs.
//!
//! Watching runs globally for the lifetime of the application (not only while
//! the Settings tab is open) and emits [`ConfigChanged`] containing the exact
//! set of keys whose values changed so only affected subscribers react.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use serde_json::{Map, Value};

use crate::{diagnostics, jsonc, paths};

/// Fine-grained change notification emitted when a watched settings file
/// changes on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigChanged {
    /// Settings keys whose parsed value changed (added, modified, or removed).
    pub changed_keys: BTreeSet<String>,
    /// True when any watched file transitioned into or out of a JSONC syntax error.
    pub parse_error_changed: bool,
    /// Monotonically increasing revision counter.
    pub revision: u64,
    /// Config files whose content changed in this batch.
    pub paths: Vec<PathBuf>,
}

/// Compute the symmetric key diff between two parsed settings objects,
/// recursing into `os.*` and `[language]` override blocks so inner setting IDs
/// are surfaced directly.
pub fn diff_keys(old: &Map<String, Value>, new: &Map<String, Value>) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    let all_keys: BTreeSet<&str> = old.keys().chain(new.keys()).map(String::as_str).collect();
    for k in all_keys {
        let old_v = old.get(k);
        let new_v = new.get(k);
        if old_v == new_v {
            continue;
        }
        if diagnostics::is_os_block(k) || diagnostics::is_language_block(k) {
            let empty = Map::new();
            let old_obj = old_v.and_then(Value::as_object);
            let new_obj = new_v.and_then(Value::as_object);
            if old_obj.is_some() || new_obj.is_some() {
                changed.extend(diff_keys(old_obj.unwrap_or(&empty), new_obj.unwrap_or(&empty)));
                continue;
            }
        }
        changed.insert(k.to_owned());
    }
    changed
}

/// Snapshot of a watched settings file's last known raw text, parsed map, and
/// syntax-error state.
#[derive(Clone, Debug, Default)]
struct FileSnapshot {
    raw_text: Option<String>,
    parsed: Map<String, Value>,
    parse_error: bool,
}

impl FileSnapshot {
    fn from_text(text: String) -> Self {
        match jsonc::parse_object(&text) {
            Ok(parsed) => Self { raw_text: Some(text), parsed: parsed.unwrap_or_default(), parse_error: false },
            Err(_) => Self { raw_text: Some(text), parsed: Map::new(), parse_error: true },
        }
    }

    fn read(path: &Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_text(text)
    }
}

/// Returns `true` when a file that previously held non-empty content suddenly
/// reads as missing, empty (`""`), or syntactically invalid — the transient
/// states observed while an external writer is mid-save (`open(O_TRUNC)` +
/// `write()` or `unlink` + `rename`).
fn is_potentially_torn_transition(prev: &FileSnapshot, current: &FileSnapshot) -> bool {
    let had_content = prev.raw_text.as_deref().is_some_and(|t| !t.is_empty());
    had_content && (current.raw_text.as_deref().is_none_or(str::is_empty) || current.parse_error)
}

/// Re-read all tracked files and compute their fine-grained key diff.
///
/// If a previously non-empty file transiently reads as empty, missing, or
/// broken JSONC, retries up to `max_torn_retries` times (releasing the
/// `tracked_files` lock while `wait_for_retry` pauses) so concurrent
/// non-atomic saves finish before any snapshot change is committed.
///
/// Returns `None` if `wait_for_retry` signals that the watcher should stop.
fn scan_tracked_files<R, W>(
    tracked_files: &Mutex<HashMap<PathBuf, FileSnapshot>>,
    max_torn_retries: u8,
    mut read_snapshot: R,
    mut wait_for_retry: W,
) -> Option<(BTreeSet<String>, Vec<PathBuf>, bool)>
where
    R: FnMut(&Path) -> FileSnapshot,
    W: FnMut() -> bool,
{
    let mut torn_retries = 0u8;
    loop {
        let mut changed_keys = BTreeSet::new();
        let mut changed_paths = Vec::new();
        let mut parse_error_changed = false;
        let mut needs_retry = false;

        {
            let mut files = tracked_files.lock().unwrap_or_else(PoisonError::into_inner);
            let mut updates: Vec<(PathBuf, FileSnapshot)> = Vec::new();
            for (path, snap) in files.iter() {
                let current = read_snapshot(path);
                if current.raw_text == snap.raw_text {
                    continue;
                }
                if torn_retries < max_torn_retries && is_potentially_torn_transition(snap, &current) {
                    needs_retry = true;
                    break;
                }
                if current.parse_error != snap.parse_error {
                    parse_error_changed = true;
                }
                changed_keys.extend(diff_keys(&snap.parsed, &current.parsed));
                changed_paths.push(path.clone());
                updates.push((path.clone(), current));
            }
            if !needs_retry {
                for (path, current) in updates {
                    files.insert(path, current);
                }
            }
        }

        if !needs_retry {
            return Some((changed_keys, changed_paths, parse_error_changed));
        }
        torn_retries += 1;
        if !wait_for_retry() {
            return None;
        }
    }
}

/// Global OS file watcher for user and project settings files.
pub struct ConfigWatcher {
    watcher: Arc<Mutex<RecommendedWatcher>>,
    watched_dirs: Arc<Mutex<HashMap<PathBuf, usize>>>,
    tracked_files: Arc<Mutex<HashMap<PathBuf, FileSnapshot>>>,
    tracked_targets: Arc<Mutex<HashSet<PathBuf>>>,
    pending_projects: Arc<Mutex<HashSet<PathBuf>>>,
    stop: mpsc::Sender<()>,
}

impl ConfigWatcher {
    /// Start watching `user_config_dir` (and any symlink target directory for
    /// its settings file). Calls `on_change` on a background thread whenever
    /// any tracked settings file changes on disk.
    pub fn start(user_config_dir: PathBuf, on_change: impl Fn(ConfigChanged) + Send + Sync + 'static) -> anyhow::Result<Self> {
        let (fs_tx, fs_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let watched_dirs: Arc<Mutex<HashMap<PathBuf, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let tracked_files: Arc<Mutex<HashMap<PathBuf, FileSnapshot>>> = Arc::new(Mutex::new(HashMap::new()));
        let tracked_targets: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        let pending_projects: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));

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
                    if p.file_name().is_some_and(paths::is_settings_filename) {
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

        let this = Self {
            watcher: watcher.clone(),
            watched_dirs: watched_dirs.clone(),
            tracked_files: tracked_files.clone(),
            tracked_targets: tracked_targets.clone(),
            pending_projects: pending_projects.clone(),
            stop: stop_tx,
        };

        let user_file = paths::resolve_settings_file(&user_config_dir);
        this.track_file(&user_file);
        // Also track sibling legacy/jsonc path so creating settings.jsonc next
        // to settings.json (or vice versa) is picked up immediately.
        this.track_file(&user_config_dir.join(paths::SETTINGS_JSONC));
        this.track_file(&user_config_dir.join(paths::SETTINGS_JSON));
        this.watch_dir(&user_config_dir);

        let revision = Arc::new(AtomicU64::new(0));
        let on_change = Arc::new(on_change);

        let _ = std::thread::Builder::new().name("dove-config-watcher".into()).spawn(move || {
            const DEBOUNCE: Duration = Duration::from_millis(80);
            const MAX_DEBOUNCE: Duration = Duration::from_millis(300);
            const MAX_TORN_RETRIES: u8 = 5;
            const TORN_RETRY_DELAY: Duration = Duration::from_millis(20);

            loop {
                // Wait for a filesystem signal or stop.
                match fs_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(()) => {
                        // Trailing-edge debounce: wait until events stay quiet
                        // for `DEBOUNCE`, capped at `MAX_DEBOUNCE` so a steady
                        // stream of events cannot starve delivery.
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
                    let mut pending = pending_projects.lock().unwrap_or_else(PoisonError::into_inner);
                    let ready: Vec<PathBuf> = pending.iter().filter(|d| d.is_dir()).cloned().collect();
                    for dir in &ready {
                        pending.remove(dir);
                    }
                    ready
                };
                for dove_dir in ready_dirs {
                    watch_dir_shared(&watcher, &watched_dirs, &dove_dir);
                }

                let Some((changed_keys, changed_paths, parse_error_changed)) =
                    scan_tracked_files(&tracked_files, MAX_TORN_RETRIES, FileSnapshot::read, || {
                        stop_rx.recv_timeout(TORN_RETRY_DELAY) == Err(mpsc::RecvTimeoutError::Timeout)
                    })
                else {
                    break;
                };
                if !changed_paths.is_empty() {
                    let rev = revision.fetch_add(1, Ordering::Relaxed) + 1;
                    on_change(ConfigChanged { changed_keys, parse_error_changed, revision: rev, paths: changed_paths });
                }
            }
        });

        Ok(this)
    }

    /// Register a project's `.dove/` directory for live hot-reload.
    pub fn watch_project(&self, project_root: &Path) {
        let dove_dir = project_root.join(".dove");
        self.track_file(&dove_dir.join(paths::SETTINGS_JSONC));
        self.track_file(&dove_dir.join(paths::SETTINGS_JSON));
        if dove_dir.is_dir() {
            self.watch_dir(&dove_dir);
        } else if project_root.is_dir() {
            // Watch project root non-recursively so creating `.dove/` later is noticed
            // and automatically upgraded to watching `.dove/`.
            self.pending_projects.lock().unwrap_or_else(PoisonError::into_inner).insert(dove_dir);
            self.watch_dir(project_root);
        }
    }

    /// Record a write performed by Dove itself so the watcher does not emit a
    /// redundant external-change notification for our own save.
    pub fn record_internal_write(&self, path: &Path) {
        let mut files = self.tracked_files.lock().unwrap_or_else(PoisonError::into_inner);
        files.insert(path.to_path_buf(), FileSnapshot::read(path));
    }

    fn track_file(&self, path: &Path) {
        {
            let mut targets = self.tracked_targets.lock().unwrap_or_else(PoisonError::into_inner);
            targets.insert(path.to_path_buf());
            if let Ok(canon) = std::fs::canonicalize(path) {
                targets.insert(canon);
            }
        }
        // If `path` is a symlink into a dotfiles repo (possibly with a custom
        // filename like `~/dotfiles/dove.jsonc`), watch the target's parent
        // directory and record the target path in `tracked_targets`.
        if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            let resolved = paths::resolve_write_target(path);
            {
                let mut targets = self.tracked_targets.lock().unwrap_or_else(PoisonError::into_inner);
                targets.insert(resolved.clone());
                if let Ok(canon) = std::fs::canonicalize(&resolved) {
                    targets.insert(canon);
                }
            }
            if let Some(target_dir) = resolved.parent() {
                self.watch_dir(target_dir);
            }
        }
        let mut files = self.tracked_files.lock().unwrap_or_else(PoisonError::into_inner);
        files.entry(path.to_path_buf()).or_insert_with(|| FileSnapshot::read(path));
    }

    fn watch_dir(&self, dir: &Path) {
        watch_dir_shared(&self.watcher, &self.watched_dirs, dir);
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
            log::debug!("dove-config watcher could not watch {}: {err}", dir.display());
            return;
        }
    }
    *count += 1;
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn diff_keys_reports_only_added_removed_and_modified_keys() {
        let old: Map<String, Value> = serde_json::from_value(json!({
            "appearance.theme": "dark",
            "editor.tab_size": 4,
            "editor.word_wrap": true
        }))
        .unwrap();
        let new: Map<String, Value> = serde_json::from_value(json!({
            "appearance.theme": "dark",
            "editor.tab_size": 2,
            "files.auto_save": false
        }))
        .unwrap();
        let diff = diff_keys(&old, &new);
        assert_eq!(diff, BTreeSet::from(["editor.tab_size".into(), "editor.word_wrap".into(), "files.auto_save".into()]));
    }

    #[test]
    fn diff_keys_recurses_into_os_and_language_blocks() {
        let old: Map<String, Value> = serde_json::from_value(json!({
            "os.macos": { "editor.tab_size": 2, "appearance.theme": "dark" },
            "[rust]": { "editor.format_on_save": false }
        }))
        .unwrap();
        let new: Map<String, Value> = serde_json::from_value(json!({
            "os.macos": { "editor.tab_size": 4, "appearance.theme": "dark" },
            "[rust]": { "editor.format_on_save": true }
        }))
        .unwrap();
        let diff = diff_keys(&old, &new);
        assert_eq!(diff, BTreeSet::from(["editor.tab_size".into(), "editor.format_on_save".into()]));
    }

    #[test]
    fn os_watcher_detects_external_jsonc_edits_with_fine_grained_keys() {
        let dir = std::env::temp_dir().join(format!("dove-config-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.jsonc");
        std::fs::write(&file, "{\n  \"editor.tab_size\": 4,\n  \"appearance.theme\": \"dark\"\n}\n").unwrap();

        let (tx, rx) = mpsc::channel();
        let _watcher = ConfigWatcher::start(dir.clone(), move |changed| {
            let _ = tx.send(changed);
        })
        .unwrap();

        // Small pause so the OS FSEvents/inotify stream is armed.
        std::thread::sleep(Duration::from_millis(120));
        std::fs::write(&file, "{\n  // changed externally\n  \"editor.tab_size\": 2,\n  \"appearance.theme\": \"dark\"\n}\n").unwrap();

        let event = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on external edit");
        assert!(event.changed_keys.contains("editor.tab_size"), "changed keys: {:?}", event.changed_keys);
        assert!(
            !event.changed_keys.contains("appearance.theme"),
            "unchanged key should not be reported; changed keys: {:?}",
            event.changed_keys
        );
        assert!(!event.parse_error_changed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_retries_transient_torn_reads_until_write_settles() {
        let path = PathBuf::from("settings.jsonc");
        let initial = FileSnapshot::from_text("{\n  \"editor.tab_size\": 4,\n  \"appearance.theme\": \"dark\"\n}\n".into());
        let updated =
            FileSnapshot::from_text("{\n  // changed externally\n  \"editor.tab_size\": 2,\n  \"appearance.theme\": \"dark\"\n}\n".into());

        // Simulate reading mid-save: first truncated to empty (`O_TRUNC`),
        // then half-written invalid JSONC, then missing (`unlink` + `rename`),
        // before the final valid write lands.
        let mut sequence = [
            FileSnapshot::from_text(String::new()),
            FileSnapshot::from_text("{\n  \"editor.tab_size\":".into()),
            FileSnapshot::default(),
            updated.clone(),
        ]
        .into_iter();

        let tracked = Mutex::new(HashMap::from([(path.clone(), initial)]));
        let mut retries = 0u8;
        let (changed_keys, changed_paths, parse_error_changed) = scan_tracked_files(
            &tracked,
            5,
            |_| sequence.next().unwrap_or_else(|| updated.clone()),
            || {
                retries += 1;
                true
            },
        )
        .expect("scan should complete once write settles");

        assert_eq!(retries, 3);
        assert_eq!(changed_keys, BTreeSet::from(["editor.tab_size".to_owned()]));
        assert_eq!(changed_paths, vec![path]);
        assert!(!parse_error_changed);
    }

    #[test]
    fn scan_reports_persistent_truncation_and_syntax_errors_after_retries() {
        let path = PathBuf::from("settings.jsonc");
        let initial = FileSnapshot::from_text("{\n  \"editor.tab_size\": 4,\n  \"appearance.theme\": \"dark\"\n}\n".into());

        // Genuinely clearing the file to empty is still reported once retries exhaust.
        let tracked_empty = Mutex::new(HashMap::from([(path.clone(), initial.clone())]));
        let mut empty_retries = 0u8;
        let (keys, paths, parse_err) = scan_tracked_files(
            &tracked_empty,
            2,
            |_| FileSnapshot::from_text(String::new()),
            || {
                empty_retries += 1;
                true
            },
        )
        .expect("persistent empty file should be reported");
        assert_eq!(empty_retries, 2);
        assert_eq!(keys, BTreeSet::from(["appearance.theme".to_owned(), "editor.tab_size".to_owned()]));
        assert_eq!(paths, vec![path.clone()]);
        assert!(!parse_err);

        // Genuinely saving broken JSONC still flips `parse_error_changed`.
        let tracked_broken = Mutex::new(HashMap::from([(path.clone(), initial)]));
        let mut broken_retries = 0u8;
        let (_keys, paths, parse_err) = scan_tracked_files(
            &tracked_broken,
            2,
            |_| FileSnapshot::from_text("{ broken".into()),
            || {
                broken_retries += 1;
                true
            },
        )
        .expect("persistent syntax error should be reported");
        assert_eq!(broken_retries, 2);
        assert_eq!(paths, vec![path]);
        assert!(parse_err);
    }

    #[test]
    fn scan_aborts_cleanly_when_stopped_during_torn_retry() {
        let path = PathBuf::from("settings.jsonc");
        let initial = FileSnapshot::from_text("{\"editor.tab_size\": 4}\n".into());
        let tracked = Mutex::new(HashMap::from([(path.clone(), initial.clone())]));

        let result = scan_tracked_files(&tracked, 3, |_| FileSnapshot::from_text(String::new()), || false);
        assert!(result.is_none());
        assert_eq!(tracked.lock().unwrap().get(&path).unwrap().raw_text, initial.raw_text);
    }

    #[cfg(unix)]
    #[test]
    fn os_watcher_detects_custom_named_symlink_dotfiles_and_deferred_project_dove_dir() {
        let root = std::env::temp_dir().join(format!("dove-config-watch-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg_dir = root.join("config");
        let dotfiles_dir = root.join("dotfiles");
        let project_dir = root.join("project");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&dotfiles_dir).unwrap();
        std::fs::create_dir_all(&project_dir).unwrap();

        let target_file = dotfiles_dir.join("my-dove.jsonc");
        std::fs::write(&target_file, "{\"editor.tab_size\": 4}\n").unwrap();
        std::os::unix::fs::symlink(&target_file, cfg_dir.join("settings.jsonc")).unwrap();

        let (tx, rx) = mpsc::channel();
        let watcher = ConfigWatcher::start(cfg_dir.clone(), move |changed| {
            let _ = tx.send(changed);
        })
        .unwrap();
        watcher.watch_project(&project_dir);

        std::thread::sleep(Duration::from_millis(120));
        std::fs::write(&target_file, "{\"editor.tab_size\": 2}\n").unwrap();
        let event = rx.recv_timeout(Duration::from_secs(5)).expect("symlink target with custom name should fire");
        assert!(event.changed_keys.contains("editor.tab_size"));

        // Create `.dove/settings.jsonc` after `watch_project` was already called.
        std::fs::create_dir_all(project_dir.join(".dove")).unwrap();
        std::thread::sleep(Duration::from_millis(150));
        std::fs::write(project_dir.join(".dove").join("settings.jsonc"), "{\"editor.word_wrap\": false}\n").unwrap();
        let proj_event = rx.recv_timeout(Duration::from_secs(5)).expect("deferred .dove/settings.jsonc should fire");
        assert!(proj_event.changed_keys.contains("editor.word_wrap"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
