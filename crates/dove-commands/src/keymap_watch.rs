//! Hot-reload OS file watcher (`notify`) for `keymap.jsonc` / `keymap.json`.
//!
//! Mirrors `dove_config::ConfigWatcher`: 80ms trailing-edge debounce,
//! symlink-target watching, torn-read retry, and non-destructive rollback on
//! broken JSONC syntax (retaining the last valid entries while surfacing
//! `parse_error` and diagnostics to the UI).
//!
//! 100% GPUI-free.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use dove_config::paths;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::{
    keymap::BindingSource,
    keymap_file::{KEYMAP_JSON, KEYMAP_JSONC, KeymapLoadResult, is_keymap_filename, parse_keymap_jsonc, resolve_keymap_file},
    registry::CommandRegistry,
};

/// Change notification emitted whenever the active `keymap.jsonc` / `keymap.json`
/// changes on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct KeymapChanged {
    /// Path of the active keymap file that changed.
    pub path: PathBuf,
    /// Monotonically increasing revision counter.
    pub revision: u64,
    /// Latest load result. When `kept_previous` is `true` (broken JSONC syntax),
    /// `result.entries` and `result.sections` retain the last valid snapshot
    /// while `result.parse_error` carries the syntax error.
    pub result: KeymapLoadResult,
    /// `true` when the file currently has broken JSONC syntax and previous valid
    /// entries were preserved.
    pub kept_previous: bool,
}

#[derive(Clone, Debug, Default)]
struct KeymapSnapshot {
    active_path: PathBuf,
    raw_text: Option<String>,
    last_valid: KeymapLoadResult,
    has_parse_error: bool,
}

impl KeymapSnapshot {
    fn read(dir: &Path, registry: Option<&CommandRegistry>) -> (PathBuf, Option<String>, KeymapLoadResult) {
        let path = resolve_keymap_file(dir);
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let parsed = parse_keymap_jsonc(&text, BindingSource::User, registry);
                (path, Some(text), parsed)
            }
            Err(_) => (path, None, KeymapLoadResult::default()),
        }
    }
}

fn is_potentially_torn(prev: &KeymapSnapshot, raw_text: &Option<String>, parsed: &KeymapLoadResult) -> bool {
    let had_content = prev.raw_text.as_deref().is_some_and(|t| !t.is_empty());
    had_content && (raw_text.as_deref().is_none_or(str::is_empty) || parsed.parse_error.is_some())
}

/// Global OS file watcher for `<config>/dove/keymap.jsonc` (and `keymap.json`).
pub struct KeymapWatcher {
    _watcher: Arc<Mutex<RecommendedWatcher>>,
    snapshot: Arc<Mutex<KeymapSnapshot>>,
    config_dir: PathBuf,
    registry: Option<Arc<CommandRegistry>>,
    stop: mpsc::Sender<()>,
}

impl KeymapWatcher {
    /// Start watching `config_dir` (and any symlink target directory for
    /// `keymap.jsonc` / `keymap.json`). Calls `on_change` on a background thread
    /// whenever the keymap file changes on disk.
    pub fn start(
        config_dir: PathBuf,
        registry: Option<Arc<CommandRegistry>>,
        on_change: impl Fn(KeymapChanged) + Send + Sync + 'static,
    ) -> anyhow::Result<Self> {
        let (fs_tx, fs_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let tracked_targets: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        let watched_dirs: Arc<Mutex<HashMap<PathBuf, usize>>> = Arc::new(Mutex::new(HashMap::new()));

        let (initial_path, initial_raw, initial_parsed) = KeymapSnapshot::read(&config_dir, registry.as_deref());
        let initial_has_err = initial_parsed.parse_error.is_some();
        let snapshot = Arc::new(Mutex::new(KeymapSnapshot {
            active_path: initial_path,
            raw_text: initial_raw,
            last_valid: if initial_has_err { KeymapLoadResult::default() } else { initial_parsed },
            has_parse_error: initial_has_err,
        }));

        let notify_tx = fs_tx.clone();
        let filter_targets = tracked_targets.clone();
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
                    if p.file_name().is_some_and(is_keymap_filename) {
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

        for candidate in [config_dir.join(KEYMAP_JSONC), config_dir.join(KEYMAP_JSON)] {
            track_keymap_path(&watcher, &watched_dirs, &tracked_targets, &candidate);
        }
        watch_dir_shared(&watcher, &watched_dirs, &config_dir);

        let revision = Arc::new(AtomicU64::new(0));
        let on_change = Arc::new(on_change);
        let thread_snapshot = snapshot.clone();
        let thread_dir = config_dir.clone();
        let thread_registry = registry.clone();

        let _ = std::thread::Builder::new().name("dove-keymap-watcher".into()).spawn(move || {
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

                let mut torn_retries = 0u8;
                let event = loop {
                    let (path, raw_text, parsed) = KeymapSnapshot::read(&thread_dir, thread_registry.as_deref());
                    let outcome = {
                        let mut snap = thread_snapshot.lock().unwrap_or_else(PoisonError::into_inner);
                        if path == snap.active_path && raw_text == snap.raw_text {
                            Ok(None)
                        } else if torn_retries < MAX_TORN_RETRIES && is_potentially_torn(&snap, &raw_text, &parsed) {
                            Err(())
                        } else {
                            snap.active_path = path.clone();
                            snap.raw_text = raw_text;
                            let kept_previous = parsed.parse_error.is_some();
                            snap.has_parse_error = kept_previous;
                            let effective = if kept_previous {
                                KeymapLoadResult {
                                    entries: snap.last_valid.entries.clone(),
                                    sections: snap.last_valid.sections.clone(),
                                    diagnostics: parsed.diagnostics,
                                    parse_error: parsed.parse_error,
                                }
                            } else {
                                snap.last_valid = parsed.clone();
                                parsed
                            };
                            Ok(Some((path, effective, kept_previous)))
                        }
                    };

                    match outcome {
                        Ok(maybe_change) => break maybe_change,
                        Err(()) => {
                            torn_retries += 1;
                            if stop_rx.recv_timeout(TORN_RETRY_DELAY) != Err(mpsc::RecvTimeoutError::Timeout) {
                                return;
                            }
                        }
                    }
                };

                if let Some((path, result, kept_previous)) = event {
                    let rev = revision.fetch_add(1, Ordering::Relaxed) + 1;
                    on_change(KeymapChanged { path, revision: rev, result, kept_previous });
                }
            }
        });

        Ok(Self { _watcher: watcher, snapshot, config_dir, registry, stop: stop_tx })
    }

    /// Record a write performed by Dove itself so the watcher does not emit a
    /// redundant external-change notification for our own UI save.
    pub fn record_internal_write(&self, _path: &Path) {
        let (active_path, raw_text, parsed) = KeymapSnapshot::read(&self.config_dir, self.registry.as_deref());
        let mut snap = self.snapshot.lock().unwrap_or_else(PoisonError::into_inner);
        snap.active_path = active_path;
        snap.raw_text = raw_text;
        snap.has_parse_error = parsed.parse_error.is_some();
        if !snap.has_parse_error {
            snap.last_valid = parsed;
        }
    }
}

fn track_keymap_path(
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
        let resolved = paths::resolve_write_target(path);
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
            log::debug!("dove-commands keymap watcher could not watch {}: {err}", dir.display());
            return;
        }
    }
    *count += 1;
}

impl Drop for KeymapWatcher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::CommandInvocation;

    #[test]
    fn keymap_watcher_hot_reloads_and_preserves_valid_entries_on_broken_json() {
        let dir = std::env::temp_dir().join(format!("dove-keymap-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("keymap.jsonc");
        std::fs::write(
            &file,
            r#"[
  {
    "context": "Editor",
    "bindings": {
      "ctrl-k ctrl-s": "dove::SaveFile"
    }
  }
]"#,
        )
        .unwrap();

        let (tx, rx) = mpsc::channel();
        let _watcher = KeymapWatcher::start(dir.clone(), None, move |changed| {
            let _ = tx.send(changed);
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(120));

        // Valid external edit -> hot-reloads new binding.
        std::fs::write(
            &file,
            r#"[
  {
    // updated chord
    "context": "Editor",
    "bindings": {
      "space f f": "dove::FileFinder",
    }
  }
]"#,
        )
        .unwrap();

        let ev1 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on valid edit");
        assert!(!ev1.kept_previous);
        assert!(ev1.result.parse_error.is_none());
        assert_eq!(ev1.result.entries.len(), 1);
        assert_eq!(ev1.result.entries[0].command, Some(CommandInvocation::new("dove::FileFinder")));

        // Broken JSONC edit -> emits parse_error while preserving last valid entries!
        std::fs::write(&file, "[ { \"context\": \"Editor\", broken").unwrap();

        let ev2 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire on broken JSONC");
        assert!(ev2.kept_previous);
        assert!(ev2.result.parse_error.is_some());
        assert_eq!(ev2.result.entries.len(), 1);
        assert_eq!(ev2.result.entries[0].command, Some(CommandInvocation::new("dove::FileFinder")));

        // Fixing the JSONC clears parse_error and loads the new binding.
        std::fs::write(
            &file,
            r#"[
  {
    "context": "Workspace",
    "bindings": {
      "alt-p": "dove::CommandPalette"
    }
  }
]"#,
        )
        .unwrap();

        let ev3 = rx.recv_timeout(Duration::from_secs(5)).expect("watcher should fire after recovery");
        assert!(!ev3.kept_previous);
        assert!(ev3.result.parse_error.is_none());
        assert_eq!(ev3.result.entries.len(), 1);
        assert_eq!(ev3.result.entries[0].command, Some(CommandInvocation::new("dove::CommandPalette")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
