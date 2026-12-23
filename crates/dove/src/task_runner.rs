//! Live declarative tasks store, hot-reload watcher, workspace trust gating,
//! and editor/workspace [`TaskContext`] capture for `tasks.jsonc` and
//! `.dove/tasks.jsonc`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use anyhow::Result;
use dove_tasks::{
    ProjectTasksSnapshot, ResolvedTask, TaskContext, TaskDefinition, TaskDiagnostic, TaskSource, TasksChanged, TasksLoadResult,
    TasksWatcher, build_shell_invocation, ensure_tasks_file, load_tasks_file, merge_tasks, project_tasks_file, resolve_tasks_file,
};
use gpui_kit::component::input::{Rope, RopeExt as _};
use gpui_kit::*;

use crate::workspace::Workspace;

/// GPUI global notified whenever user or project `tasks.jsonc` changes on disk.
#[derive(Default)]
pub struct Changed;

impl Global for Changed {}

struct GlobalTasksWatcher {
    _watcher: Arc<TasksWatcher>,
}

impl Global for GlobalTasksWatcher {}

#[derive(Default)]
struct TaskCache {
    user_path: PathBuf,
    user: TasksLoadResult,
    user_kept_previous: bool,
    user_loaded: bool,
    projects: HashMap<PathBuf, ProjectTasksSnapshot>,
    watcher: Option<Arc<TasksWatcher>>,
}

static CACHE: LazyLock<Mutex<TaskCache>> = LazyLock::new(|| Mutex::new(TaskCache::default()));

/// Resolve the active user-global tasks file (`<config>/dove/tasks.jsonc`,
/// falling back to `tasks.json` when only that exists).
pub fn user_tasks_path() -> PathBuf {
    resolve_tasks_file(&crate::settings::config_dir())
}

/// Ensure the user-global `tasks.jsonc` exists (writing `STARTER_TASKS_JSONC`
/// if missing) and return its path.
pub fn ensure_user_tasks_file() -> Result<PathBuf> {
    let path = user_tasks_path();
    ensure_tasks_file(&path)?;
    Ok(path)
}

/// Resolve a project-local tasks file (`<project>/.dove/tasks.jsonc`, falling
/// back to `.dove/tasks.json` when only that exists).
pub fn project_tasks_path(project_root: &Path) -> PathBuf {
    project_tasks_file(project_root)
}

/// Ensure `<project>/.dove/tasks.jsonc` exists (writing `STARTER_TASKS_JSONC`
/// if missing) and return its path.
pub fn ensure_project_tasks_file(project_root: &Path) -> Result<PathBuf> {
    let path = project_tasks_path(project_root);
    ensure_tasks_file(&path)?;
    Ok(path)
}

/// Initialize the declarative tasks cache and start the global OS file watcher
/// (`notify`) on `<config>/dove/` and any already-registered project roots.
pub fn init(cx: &mut App) {
    if !cx.has_global::<Changed>() {
        cx.set_global(Changed);
    }
    if cx.has_global::<GlobalTasksWatcher>() {
        return;
    }

    let config_dir = crate::settings::config_dir();
    let (tx, rx) = smol::channel::unbounded::<TasksChanged>();
    let watcher = match TasksWatcher::start(config_dir, move |event| {
        let _ = tx.try_send(event);
    }) {
        Ok(w) => Arc::new(w),
        Err(err) => {
            log::warn!("could not start tasks.jsonc watcher: {err:#}");
            ensure_user_loaded();
            return;
        }
    };

    let initial = watcher.snapshot();
    let existing_roots: Vec<PathBuf> = {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.user_path = initial.user_path;
        cache.user = initial.user;
        cache.user_kept_previous = initial.user_kept_previous;
        cache.user_loaded = true;
        cache.watcher = Some(watcher.clone());
        cache.projects.keys().cloned().collect()
    };

    for root in existing_roots {
        let snap = watcher.watch_project(&root);
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.projects.insert(root, snap);
    }

    cx.set_global(GlobalTasksWatcher { _watcher: watcher });
    cx.spawn(async move |cx| {
        while let Ok(event) = rx.recv().await {
            cx.update(|cx| apply_watcher_event(event, cx));
        }
    })
    .detach();
}

fn apply_watcher_event(event: TasksChanged, cx: &mut App) {
    {
        let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.user_path = event.user_path;
        cache.user = event.user;
        cache.user_kept_previous = event.user_kept_previous;
        cache.user_loaded = true;
        for (root, snap) in event.projects {
            cache.projects.insert(root, snap);
        }
    }
    cx.set_global(Changed);
}

fn ensure_user_loaded() {
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.user_loaded {
        return;
    }
    let path = user_tasks_path();
    let loaded = load_tasks_file(&path, TaskSource::User(path.clone()));
    cache.user_path = path;
    cache.user_kept_previous = loaded.parse_error.is_some();
    cache.user = loaded;
    cache.user_loaded = true;
}

/// Register `project_root` for live `.dove/tasks.jsonc` hot-reload (including
/// deferred `.dove/` directory creation) and load its current tasks.
pub fn watch_project(project_root: &Path) {
    if project_root.as_os_str().is_empty() {
        return;
    }
    let watcher = {
        let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        cache.watcher.clone()
    };
    let snap = match watcher {
        Some(w) => w.watch_project(project_root),
        None => {
            let path = project_tasks_path(project_root);
            let result = load_tasks_file(&path, TaskSource::Project(path.clone()));
            let kept_previous = result.parse_error.is_some();
            ProjectTasksSnapshot { path, result, kept_previous }
        }
    };
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.projects.insert(project_root.to_path_buf(), snap);
}

/// Return all merged declarative tasks visible in `project_root` (user-global
/// tasks overridden by project-local tasks with the exact same `label`).
pub fn tasks_for_project(project_root: Option<&Path>) -> Vec<TaskDefinition> {
    ensure_user_loaded();
    if let Some(root) = project_root {
        let missing = {
            let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            !cache.projects.contains_key(root)
        };
        if missing {
            watch_project(root);
        }
    }
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    match project_root.and_then(|root| cache.projects.get(root)) {
        Some(proj) => merge_tasks(&cache.user.tasks, &proj.result.tasks),
        None => cache.user.tasks.clone(),
    }
}

/// Find a declarative task by exact `label` in the merged user + project list.
pub fn find_task(name: &str, project_root: Option<&Path>) -> Option<TaskDefinition> {
    tasks_for_project(project_root).into_iter().find(|task| task.label == name)
}

/// Current JSONC syntax error in `<config>/dove/tasks.jsonc`, if any.
pub fn user_error() -> Option<String> {
    ensure_user_loaded();
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.user.parse_error.as_ref().map(ToString::to_string)
}

/// Current per-entry validation diagnostics in `<config>/dove/tasks.jsonc`.
pub fn user_diagnostics() -> Vec<TaskDiagnostic> {
    ensure_user_loaded();
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.user.diagnostics.clone()
}

/// Current JSONC syntax error in `<project>/.dove/tasks.jsonc`, if any.
pub fn project_error(project_root: &Path) -> Option<String> {
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.projects.get(project_root)?.result.parse_error.as_ref().map(ToString::to_string)
}

/// Current per-entry validation diagnostics in `<project>/.dove/tasks.jsonc`.
pub fn project_diagnostics(project_root: &Path) -> Vec<TaskDiagnostic> {
    let cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    cache.projects.get(project_root).map(|s| s.result.diagnostics.clone()).unwrap_or_default()
}

/// Workspace trust gate result for a declarative task.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrustDecision {
    /// Task may execute immediately without prompting.
    Allow,
    /// Task comes from a project repository's `.dove/tasks.jsonc` and the
    /// project is not yet trusted: show an explicit confirmation modal first.
    NeedsConfirmation,
}

/// Evaluate whether a task from `source` may run immediately or must prompt
/// for explicit workspace trust approval first.
///
/// - `TaskSource::User(_)` always returns [`TrustDecision::Allow`].
/// - `TaskSource::Project(_)` returns [`TrustDecision::Allow`] only when
///   `dove_agent::permissions::trust::trusted(agent_dir, project_root)` is `true`;
///   otherwise it returns [`TrustDecision::NeedsConfirmation`].
pub fn evaluate_task_trust(source: &TaskSource, project_root: Option<&Path>, agent_dir: Option<&Path>) -> TrustDecision {
    match source {
        TaskSource::User(_) => TrustDecision::Allow,
        TaskSource::Project(_) => {
            if let Some(root) = project_root
                && dove_agent::permissions::trust::trusted(agent_dir, root)
            {
                TrustDecision::Allow
            } else {
                TrustDecision::NeedsConfirmation
            }
        }
    }
}

/// Capture live editor and workspace [`TaskContext`] from `workspace` right
/// before resolving and spawning a declarative task.
pub fn capture_context(workspace: &Workspace, cx: &App) -> TaskContext {
    let root = workspace.project_root(cx);
    let worktree_root = (!root.as_os_str().is_empty()).then_some(root);

    let Some(file_panel) = workspace.active_file() else {
        return TaskContext { worktree_root, ..TaskContext::default() };
    };

    let file = file_panel.read(cx);
    let path = file.path().to_path_buf();
    let relative_file =
        worktree_root.as_deref().and_then(|root| path.strip_prefix(root).ok()).map(|rel| rel.to_string_lossy().replace('\\', "/"));

    let editor = file.editor().read(cx);
    let cursor = editor.cursor();
    let rope = editor.text();
    let point = rope.offset_to_point(cursor);
    let row = Some(point.row + 1);
    let column = Some(cursor_char_column(rope, cursor, point.row));
    let symbol = editor.symbol_at(cursor).map(|s| s.to_string()).or_else(|| file.symbol_at_cursor(cx).map(|s| s.to_string()));
    let selected = editor.selected_text().to_string();
    let selected_text = (!selected.is_empty()).then_some(selected);

    TaskContext { file: Some(path), relative_file, row, column, symbol, selected_text, worktree_root }
}

/// Compute the 1-based Unicode scalar (character) column for `cursor` on `row`,
/// rather than the raw UTF-8 byte offset within the line.
fn cursor_char_column(rope: &Rope, cursor: usize, row: usize) -> usize {
    let line_start = rope.line_start_offset(row);
    let mut end = cursor.min(rope.len()).max(line_start);
    while end > line_start && !rope.is_char_boundary(end) {
        end -= 1;
    }
    rope.slice(line_start..end).chars().count() + 1
}

/// Format the concrete `(program, args, cwd, env)` to spawn inside a Dove
/// [`crate::panes::TerminalPanel`] for `resolved`.
pub fn build_spawn_spec(resolved: &ResolvedTask, fallback_cwd: &Path) -> (String, Vec<String>, PathBuf, HashMap<String, String>) {
    let (default_program, default_args) = crate::panes::terminal::default_command();
    let (program, args) = build_shell_invocation(resolved, (&default_program, &default_args));
    let cwd = resolved.cwd.clone().unwrap_or_else(|| fallback_cwd.to_path_buf());

    let mut env = crate::panes::terminal::prefs::env();
    for (k, v) in &resolved.env {
        env.insert(k.clone(), v.clone());
    }
    (program, args, cwd, env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn trust_gating_allows_user_tasks_blocks_untrusted_project_and_allows_trusted_project() {
        let base = std::env::temp_dir().join(format!("dove-task-trust-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let agent_dir = base.join("agent");
        let project = base.join("repo");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&project).unwrap();

        let user_src = TaskSource::User(base.join("config/tasks.jsonc"));
        let proj_src = TaskSource::Project(project.join(".dove/tasks.jsonc"));

        // 1. User tasks are always allowed immediately, even without trust or project root.
        assert_eq!(evaluate_task_trust(&user_src, Some(&project), Some(&agent_dir)), TrustDecision::Allow);
        assert_eq!(evaluate_task_trust(&user_src, None, None), TrustDecision::Allow);

        // 2. Project tasks in an untrusted workspace MUST require confirmation.
        assert_eq!(evaluate_task_trust(&proj_src, Some(&project), Some(&agent_dir)), TrustDecision::NeedsConfirmation);
        assert_eq!(evaluate_task_trust(&proj_src, Some(&project), None), TrustDecision::NeedsConfirmation);
        assert_eq!(evaluate_task_trust(&proj_src, None, Some(&agent_dir)), TrustDecision::NeedsConfirmation);

        // 3. Explicit deny still requires confirmation (never silently runs).
        dove_agent::permissions::trust::set(&agent_dir, &project, false).unwrap();
        assert_eq!(evaluate_task_trust(&proj_src, Some(&project), Some(&agent_dir)), TrustDecision::NeedsConfirmation);

        // 4. Explicit trust approval unlocks project tasks.
        dove_agent::permissions::trust::set(&agent_dir, &project, true).unwrap();
        assert_eq!(evaluate_task_trust(&proj_src, Some(&project), Some(&agent_dir)), TrustDecision::Allow);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn cursor_char_column_counts_characters_not_utf8_bytes() {
        let rope = Rope::from("日本語abc\n🦀x");
        // Line 0: "日本語" is 9 UTF-8 bytes, 3 chars -> cursor at 'a' (byte 9) is 1-based column 4.
        assert_eq!(cursor_char_column(&rope, 0, 0), 1);
        assert_eq!(cursor_char_column(&rope, 9, 0), 4);
        assert_eq!(cursor_char_column(&rope, 10, 0), 5);
        // Line 1 starts at byte 13 ("日本語abc\n"); "🦀" is 4 bytes -> cursor at 'x' (byte 17) is column 2.
        assert_eq!(cursor_char_column(&rope, 13, 1), 1);
        assert_eq!(cursor_char_column(&rope, 17, 1), 2);
    }
}
