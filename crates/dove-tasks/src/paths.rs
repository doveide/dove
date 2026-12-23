//! Declarative task file discovery (`tasks.jsonc` / `tasks.json`) and
//! starter template creation.
//!
//! Dove discovers tasks from two layers:
//! - User-global: `<config>/dove/tasks.jsonc` (falling back to `tasks.json`)
//! - Project-local: `<project>/.dove/tasks.jsonc` (falling back to `.dove/tasks.json`)
//!
//! Project-local tasks override user-global tasks with the exact same `label`,
//! and are tagged with `TaskSource::Project` so workspace trust gating requires
//! explicit approval before running commands from an untrusted repository.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::Result;
use dove_config::paths;

/// Preferred tasks filename (JSON with comments and trailing commas).
pub const TASKS_JSONC: &str = "tasks.jsonc";

/// Alternate tasks filename, supported seamlessly when already present.
pub const TASKS_JSON: &str = "tasks.json";

/// Friendly starter template written when creating a fresh `tasks.jsonc`.
pub const STARTER_TASKS_JSONC: &str = r#"// Dove declarative tasks — comments and trailing commas are supported.
// Changes apply automatically when saved.
//
// Each task runs in a Dove terminal with editor & workspace context env vars:
//   DOVE_FILE           - Absolute path of the active file
//   DOVE_RELATIVE_FILE  - Active file path relative to the project root
//   DOVE_ROW            - 1-based cursor line number
//   DOVE_COLUMN         - 1-based cursor column number
//   DOVE_SYMBOL         - Symbol under the cursor
//   DOVE_SELECTED_TEXT  - Active selection (capped at 16 KiB)
//   DOVE_WORKTREE_ROOT  - Active project root directory
//
// Interpolate variables inside `command`, `args`, `cwd`, and `env` with
// `${DOVE_FILE}` or `${DOVE_SYMBOL:default_value}`.
//
// Bind any task to a shortcut in `keymap.jsonc`:
//   "space t": ["task::Spawn", { "name": "test" }]
//   "space r": "task::Rerun"
//
// Example:
// [
//   {
//     "label": "inspect current line",
//     "command": "echo",
//     "args": ["${DOVE_RELATIVE_FILE}:${DOVE_ROW} (${DOVE_SYMBOL:none})"],
//     "reveal": "always",       // "always" | "never" | "no_focus" | "on_error"
//     "hide": "never",          // "never" | "on_success" | "always"
//     "use_new_terminal": false,
//     "allow_concurrent_runs": false,
//     "tags": ["example"],
//   },
// ]
[
]
"#;

static TASKS_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the process-wide lock serializing writes to `tasks.jsonc`.
pub fn lock_tasks_write() -> MutexGuard<'static, ()> {
    TASKS_WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `name` is one of Dove's task filenames (`tasks.jsonc` or `tasks.json`).
pub fn is_tasks_filename(name: &OsStr) -> bool {
    name == TASKS_JSONC || name == TASKS_JSON
}

/// Resolve the tasks file inside `dir`:
/// 1. `dir/tasks.jsonc` if it exists (or if neither exists yet).
/// 2. `dir/tasks.json` if only `tasks.json` exists.
pub fn resolve_tasks_file(dir: &Path) -> PathBuf {
    let jsonc = dir.join(TASKS_JSONC);
    if jsonc.exists() {
        return jsonc;
    }
    let json = dir.join(TASKS_JSON);
    if json.exists() {
        return json;
    }
    jsonc
}

/// Resolve the user-global tasks file (`<config>/dove/tasks.jsonc`, falling
/// back to `<config>/dove/tasks.json` if only that file exists).
pub fn user_tasks_file() -> PathBuf {
    resolve_tasks_file(&paths::user_config_dir())
}

/// Resolve a project-local tasks file (`<project>/.dove/tasks.jsonc`, falling
/// back to `<project>/.dove/tasks.json` if only that file exists).
pub fn project_tasks_file(project_root: &Path) -> PathBuf {
    resolve_tasks_file(&project_root.join(".dove"))
}

/// Ensure a tasks file exists at `path`, writing [`STARTER_TASKS_JSONC`]
/// atomically if missing.
pub fn ensure_tasks_file(path: &Path) -> Result<()> {
    let _guard = lock_tasks_write();
    if path.exists() {
        return Ok(());
    }
    paths::write_text_atomic(path, STARTER_TASKS_JSONC)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_jsonc_first_and_falls_back_to_json() {
        let dir = std::env::temp_dir().join(format!("dove-tasks-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(resolve_tasks_file(&dir), dir.join(TASKS_JSONC));
        assert!(is_tasks_filename(OsStr::new("tasks.jsonc")));
        assert!(is_tasks_filename(OsStr::new("tasks.json")));
        assert!(!is_tasks_filename(OsStr::new("settings.jsonc")));

        std::fs::write(dir.join(TASKS_JSON), "[]").unwrap();
        assert_eq!(resolve_tasks_file(&dir), dir.join(TASKS_JSON));

        std::fs::write(dir.join(TASKS_JSONC), "[]").unwrap();
        assert_eq!(resolve_tasks_file(&dir), dir.join(TASKS_JSONC));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn starter_template_parses_cleanly() {
        let res = crate::model::parse_tasks_jsonc(STARTER_TASKS_JSONC, crate::model::TaskSource::User(PathBuf::from("tasks.jsonc")));
        assert!(res.parse_error.is_none(), "starter parse error: {:?}", res.parse_error);
        assert!(res.diagnostics.is_empty(), "starter diagnostics: {:?}", res.diagnostics);
        assert!(res.tasks.is_empty());
    }
}
