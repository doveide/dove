//! Ephemeral application and session state (`<data>/dove/state.json`),
//! separated from human-edited user preferences (`settings.json`).
//!
//! Runtime state — open/recent projects, last folder, recent agent models,
//! per-project build/test selections, Changes pane split/width, floating
//! browser geometry, desktop dock monitor positions, first-run completion, and
//! last-seen build — changes frequently as the user works. Keeping it in
//! `state.json` under the platform data directory keeps `settings.json` sparse,
//! portable, and safe to track in a dotfiles repository.
//!
//! Reads come from an in-memory cache (loaded once on first access, with a
//! one-time migration from legacy keys in `settings.json` when `state.json`
//! does not exist yet). Mutations update the in-memory state immediately and
//! schedule a debounced, atomic background write so UI interactions never block
//! on disk I/O. Call [`flush`] on shutdown (and in tests) to wait for any
//! pending write to finish.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Condvar, LazyLock, Mutex, Once, PoisonError},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long rapid state mutations coalesce before hitting disk.
const DEBOUNCE: Duration = Duration::from_millis(150);

/// Maximum time continuous mutations (e.g., dragging a splitter) wait before a
/// checkpoint write is flushed anyway.
const MAX_DEBOUNCE: Duration = Duration::from_millis(500);

/// Where the desktop dock was last placed on each monitor (ephemeral geometry,
/// separate from user preferences such as opacity and auto-show).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockPlacementState {
    /// The monitor the dock was last on, by [`crate::desktop_dock::snap::Monitor::id`].
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub monitor: Option<String>,
    /// Where the dock was left on each monitor, by id.
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "BTreeMap::is_empty")]
    pub positions: BTreeMap<String, crate::desktop_dock::snap::Placement>,
}

impl DockPlacementState {
    pub fn is_empty(&self) -> bool {
        self.monitor.is_none() && self.positions.is_empty()
    }
}

/// Ephemeral application and session state persisted in `<data>/dove/state.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppState {
    /// Open projects, active project, recent projects, pinned projects, and
    /// All-projects layout.
    #[serde(deserialize_with = "super::lenient")]
    pub projects: crate::projects::ProjectsSettings,
    /// Last opened folder (used for migration and fallback).
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub last_folder: Option<PathBuf>,
    /// Model ids last picked in the agent composer's model picker, newest
    /// first, at most five.
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Vec::is_empty")]
    pub recent_models: Vec<String>,
    /// Run target and configuration last picked for each project, by
    /// [`super::project_key`].
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "BTreeMap::is_empty")]
    pub run_configs: BTreeMap<String, dove_build::Selection>,
    /// Custom test command set up for projects without a built-in test runner,
    /// by [`super::project_key`].
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "BTreeMap::is_empty")]
    pub test_commands: BTreeMap<String, dove_tests::CustomConfig>,
    /// Whether the first-run welcome was finished or skipped.
    #[serde(deserialize_with = "super::lenient")]
    pub first_run_done: bool,
    /// Whether the Changes pane shows diffs side by side.
    #[serde(deserialize_with = "super::lenient")]
    pub changes_split: bool,
    /// Width of the Changes pane's file tree (`None` until dragged).
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub changes_tree_width: Option<f32>,
    /// Whether the Changes pane's file tree is hidden.
    #[serde(deserialize_with = "super::lenient")]
    pub changes_tree_hidden: bool,
    /// Width of the Agents board's open task column (`None` until dragged).
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub agents_task_width: Option<f32>,
    /// Width of the flow editor's left panel (`None` until dragged).
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub flow_left_width: Option<f32>,
    /// Floating browser live view position and size (`None` until moved/resized).
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub browser_view: Option<crate::browser_live::Place>,
    /// The Dove build (`version+commit`) last launched, for "What's new" notices.
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "Option::is_none")]
    pub last_seen_build: Option<String>,
    /// Whether the flow canvas's hint on how to move and zoom was dismissed,
    /// or the canvas moved by hand.
    #[serde(deserialize_with = "super::lenient")]
    pub flow_canvas_hint_done: bool,
    /// Desktop dock monitor placement geometry.
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "DockPlacementState::is_empty")]
    pub desktop_dock: DockPlacementState,
    /// Per-project line bookmarks, keyed by [`super::project_key`].
    #[serde(deserialize_with = "super::lenient", skip_serializing_if = "BTreeMap::is_empty")]
    pub bookmarks: BTreeMap<String, Vec<crate::bookmarks::Bookmark>>,
}

impl AppState {
    /// Extract ephemeral state from a legacy `settings.json` JSON value during
    /// one-time migration into `state.json`.
    pub fn from_legacy_settings(raw: &Value) -> Self {
        let mut state: Self = serde_json::from_value(raw.clone()).unwrap_or_default();
        state.first_run_done = crate::first_run::first_run_done(raw);
        if let Some(dock) = raw.get("desktop_dock") {
            let monitor = dock.get("monitor").and_then(|v| serde_json::from_value::<Option<String>>(v.clone()).ok()).flatten();
            let positions = dock
                .get("positions")
                .and_then(|v| serde_json::from_value::<BTreeMap<String, crate::desktop_dock::snap::Placement>>(v.clone()).ok())
                .unwrap_or_default();
            state.desktop_dock = DockPlacementState { monitor, positions };
        }
        state
    }
}

/// Path to `state.json` under the platform data directory (`<data>/dove/state.json`).
pub fn path() -> PathBuf {
    super::data_dir().join("state.json")
}

struct StateStore {
    state: Mutex<Inner>,
    wakeup: Condvar,
}

#[derive(Default)]
struct Inner {
    loaded: Option<AppState>,
    dirty_gen: u64,
    written_gen: u64,
    flush_now: bool,
}

static STORE: LazyLock<StateStore> = LazyLock::new(|| StateStore { state: Mutex::new(Inner::default()), wakeup: Condvar::new() });
static WRITER: Once = Once::new();

fn ensure_writer() {
    WRITER.call_once(|| {
        let _ = std::thread::Builder::new().name("dove-state-writer".into()).spawn(writer_loop);
    });
}

fn writer_loop() {
    loop {
        let (snapshot, target_gen) = {
            let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
            while inner.written_gen >= inner.dirty_gen {
                inner = STORE.wakeup.wait(inner).unwrap_or_else(PoisonError::into_inner);
            }
            if !inner.flush_now {
                let first_dirty = Instant::now();
                let mut observed_gen = inner.dirty_gen;
                let mut deadline = first_dirty + DEBOUNCE;
                let max_deadline = first_dirty + MAX_DEBOUNCE;
                loop {
                    if inner.flush_now {
                        break;
                    }
                    let now = Instant::now();
                    if now >= deadline || now >= max_deadline {
                        break;
                    }
                    let wait = deadline.min(max_deadline).saturating_duration_since(now);
                    let (next, _) = STORE.wakeup.wait_timeout(inner, wait).unwrap_or_else(PoisonError::into_inner);
                    inner = next;
                    if inner.dirty_gen != observed_gen {
                        observed_gen = inner.dirty_gen;
                        deadline = Instant::now() + DEBOUNCE;
                    }
                }
            }
            inner.flush_now = false;
            let snapshot = inner.loaded.clone().unwrap_or_default();
            let target_gen = inner.dirty_gen;
            (snapshot, target_gen)
        };

        let target_path = path();
        if let Err(err) = super::write_json(&target_path, &snapshot) {
            log::warn!("could not save {}: {err:#}", target_path.display());
        }

        let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
        inner.written_gen = inner.written_gen.max(target_gen);
        STORE.wakeup.notify_all();
    }
}

/// Load `state.json` from disk, migrating once from `settings.json` when
/// `state.json` does not exist yet.
fn load_from_disk(state_file: &Path) -> (AppState, bool) {
    match super::read_settings_file(state_file) {
        Ok(Some(raw)) => {
            let state: AppState = serde_json::from_value(raw).unwrap_or_default();
            (state, false)
        }
        Ok(None) => {
            if state_file.exists() {
                return (AppState::default(), false);
            }
            // One-time migration from legacy keys in settings.json without modifying settings.json.
            match super::read_user_file() {
                Ok(Some(raw)) => {
                    let migrated = AppState::from_legacy_settings(&raw);
                    let has_data = migrated != AppState::default();
                    (migrated, has_data)
                }
                Ok(None) => (AppState::default(), false),
                Err(_) => {
                    // Whoever already has a (broken) settings.json has used dove before.
                    (AppState { first_run_done: true, ..AppState::default() }, false)
                }
            }
        }
        Err(why) => {
            log::warn!("ignoring unreadable {}: {why}", state_file.display());
            (AppState { first_run_done: true, ..AppState::default() }, false)
        }
    }
}

fn ensure_loaded(inner: &mut Inner) -> &mut AppState {
    if inner.loaded.is_none() {
        let (state, should_persist) = load_from_disk(&path());
        inner.loaded = Some(state);
        if should_persist {
            ensure_writer();
            inner.dirty_gen = inner.dirty_gen.saturating_add(1);
            STORE.wakeup.notify_all();
        }
    }
    inner.loaded.as_mut().expect("loaded just set")
}

/// Read the current ephemeral application state from memory (loading once from
/// disk on first access).
pub fn read<R>(f: impl FnOnce(&AppState) -> R) -> R {
    let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
    let state = ensure_loaded(&mut inner);
    f(state)
}

/// Read the current ephemeral application state from memory without spawning
/// the background writer or persisting a legacy migration to `state.json`.
/// Used by isolated (`--new-instance` / automation) launches.
pub fn read_without_persist<R>(f: impl FnOnce(&AppState) -> R) -> R {
    let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
    if inner.loaded.is_none() {
        let (state, _should_persist) = load_from_disk(&path());
        inner.loaded = Some(state);
    }
    f(inner.loaded.as_ref().expect("loaded just set"))
}

/// Mutate the ephemeral application state in memory and schedule a debounced
/// background write to `state.json`.
pub fn update<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    ensure_writer();
    let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
    let state = ensure_loaded(&mut inner);
    let out = f(state);
    inner.dirty_gen = inner.dirty_gen.saturating_add(1);
    STORE.wakeup.notify_all();
    out
}

/// Mutate the ephemeral application state and flush it to disk immediately
/// (still through the serialized background writer).
pub fn update_and_flush<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    let out = update(f);
    flush();
    out
}

/// Wait until all pending `state.json` mutations have been written atomically
/// to disk. Safe to call on app shutdown and in tests.
pub fn flush() {
    let mut inner = STORE.state.lock().unwrap_or_else(PoisonError::into_inner);
    if inner.written_gen >= inner.dirty_gen {
        return;
    }
    ensure_writer();
    inner.flush_now = true;
    STORE.wakeup.notify_all();
    let target = inner.dirty_gen;
    while inner.written_gen < target {
        inner = STORE.wakeup.wait(inner).unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_dock::snap::{Placement, SnapPoint};
    use serde_json::json;
    use std::prelude::rust_2024::test;

    #[test]
    fn legacy_settings_migrate_ephemeral_fields_without_losing_dock_positions() {
        let legacy = json!({
            "theme": "Light",
            "last_folder": "/work/app",
            "recent_models": ["openai/gpt-5"],
            "first_run_done": true,
            "changes_split": true,
            "changes_tree_width": 280.0,
            "changes_tree_hidden": true,
            "last_seen_build": "0.1.3+abc123",
            "projects": {
                "open": ["/work/app"],
                "active": "/work/app",
                "seeded": true
            },
            "desktop_dock": {
                "show": "Always",
                "opacity": 90,
                "monitor": "DISPLAY1",
                "positions": {
                    "DISPLAY1": {"Snapped": "Right"}
                }
            }
        });
        let migrated = AppState::from_legacy_settings(&legacy);
        assert_eq!(migrated.last_folder, Some(PathBuf::from("/work/app")));
        assert_eq!(migrated.recent_models, vec!["openai/gpt-5"]);
        assert!(migrated.first_run_done);
        assert!(migrated.changes_split);
        assert_eq!(migrated.changes_tree_width, Some(280.0));
        assert!(migrated.changes_tree_hidden);
        assert_eq!(migrated.last_seen_build.as_deref(), Some("0.1.3+abc123"));
        assert_eq!(migrated.projects.open, vec![PathBuf::from("/work/app")]);
        assert_eq!(migrated.desktop_dock.monitor.as_deref(), Some("DISPLAY1"));
        assert_eq!(migrated.desktop_dock.positions.get("DISPLAY1"), Some(&Placement::Snapped(SnapPoint::Right)));
    }

    #[test]
    fn legacy_settings_with_last_folder_marks_first_run_done() {
        let legacy = json!({"theme": "Dark", "last_folder": "/work/repo"});
        let migrated = AppState::from_legacy_settings(&legacy);
        assert!(migrated.first_run_done);
    }

    #[test]
    fn unreadable_state_json_preserves_first_run_done() {
        let dir = std::env::temp_dir().join(format!("dove-corrupt-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state_file = dir.join("state.json");
        std::fs::write(&state_file, "{not valid json").unwrap();

        let (state, should_persist) = load_from_disk(&state_file);
        assert!(state.first_run_done);
        assert!(!should_persist);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const SCRATCH_HOME: &str = "DOVE_STATE_TEST_HOME";

    #[test]
    fn one_time_migration_populates_state_json_without_touching_settings_json() {
        const NAME: &str = "settings::state::tests::one_time_migration_populates_state_json_without_touching_settings_json";
        let Some(home) = std::env::var_os(SCRATCH_HOME).map(PathBuf::from) else {
            let home = std::env::temp_dir().join(format!("dove-state-migrate-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(SCRATCH_HOME, &home)
                .env(dove_home::OVERRIDE, &home)
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success());
            return;
        };
        assert!(path().starts_with(&home));
        std::fs::create_dir_all(super::super::config_dir()).unwrap();
        let original = r#"{"theme": "Light", "last_folder": "/code/shop", "first_run_done": true, "recent_models": ["venice/deepseek"]}"#;
        std::fs::write(super::super::settings_path(), original).unwrap();

        let (done, recent) = read(|s| (s.first_run_done, s.recent_models.clone()));
        assert!(done);
        assert_eq!(recent, vec!["venice/deepseek"]);
        flush();

        // state.json was created with migrated values; settings.json was never modified.
        assert!(path().exists(), "state.json should be persisted after migration");
        assert_eq!(std::fs::read_to_string(super::super::settings_path()).unwrap(), original);

        // Updating state writes only to state.json, never to settings.json.
        update(|s| {
            s.changes_split = true;
            s.changes_tree_width = Some(312.0);
            s.agents_task_width = Some(520.0);
        });
        flush();
        let saved_state: Value = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
        assert_eq!(saved_state["changes_split"], json!(true));
        assert_eq!(saved_state["changes_tree_width"], json!(312.0));
        assert_eq!(saved_state["agents_task_width"], json!(520.0));
        assert_eq!(std::fs::read_to_string(super::super::settings_path()).unwrap(), original);

        // Clearing agents_task_width back to default omits it from state.json.
        update(|s| s.agents_task_width = None);
        flush();
        let cleared_state: Value = serde_json::from_str(&std::fs::read_to_string(path()).unwrap()).unwrap();
        assert!(cleared_state.get("agents_task_width").is_none());
    }
}
