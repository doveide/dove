//! GPUI-free declarative task engine for Dove (`tasks.jsonc` and `.dove/tasks.jsonc`).
//!
//! - [`paths`]: user-global and project-local `tasks.jsonc` discovery (with
//!   `tasks.json` fallback) and starter template creation.
//! - [`model`]: declarative task schema (`RevealPolicy`, `HidePolicy`,
//!   `ShellSpec`, `TaskSource`, `TaskDefinition`), permissive per-entry JSONC
//!   loading with structured [`TaskDiagnostic`] reporting, and user/project merging.
//! - [`context`]: injected `DOVE_*` editor/workspace environment variables
//!   (with UTF-8-safe 16 KiB capping of `DOVE_SELECTED_TEXT`), `${DOVE_*}`
//!   template interpolation, [`resolve_task`], and shell command formatting.
//! - [`lifecycle`]: pure deterministic terminal UI policy state machine
//!   (`evaluate_spawn_ui`, `evaluate_exit_ui`, `evaluate_terminal_reuse`).
//! - [`watch`]: symlink-safe `notify` OS file watcher with 80ms debounce,
//!   deferred `.dove/` creation detection, and rollback on broken JSONC syntax.
//! - [`schema`]: live Draft 2019-09 JSON Schema generation for `tasks.jsonc`.

pub mod context;
pub mod lifecycle;
pub mod model;
pub mod paths;
pub mod schema;
pub mod watch;

pub use context::{
    ENV_COLUMN, ENV_FILE, ENV_RELATIVE_FILE, ENV_ROW, ENV_SELECTED_TEXT, ENV_SYMBOL, ENV_WORKTREE_ROOT, MAX_SELECTED_TEXT_BYTES,
    ResolvedTask, TaskContext, build_shell_invocation, interpolate_vars, resolve_task, truncate_utf8_bytes,
};
pub use lifecycle::{
    ExistingTerminalState, ExitUiAction, ReuseOrNewAction, SpawnUiAction, evaluate_exit_ui, evaluate_spawn_ui, evaluate_terminal_reuse,
};
pub use model::{
    HidePolicy, RevealPolicy, ShellSpec, TaskDefinition, TaskDiagnostic, TaskSource, TasksLoadResult, load_tasks_file, merge_tasks,
    parse_tasks_jsonc,
};
pub use paths::{
    STARTER_TASKS_JSONC, TASKS_JSON, TASKS_JSONC, ensure_tasks_file, is_tasks_filename, lock_tasks_write, project_tasks_file,
    resolve_tasks_file, user_tasks_file,
};
pub use schema::generate_tasks_schema;
pub use watch::{ProjectTasksSnapshot, TasksChanged, TasksWatcher};

#[cfg(test)]
mod stress_tests {
    use std::{path::PathBuf, time::Instant};

    use super::*;

    #[test]
    fn stress_parse_and_resolve_500_declarative_tasks_under_50ms() {
        let mut raw = String::from("[\n");
        for i in 0..500 {
            raw.push_str(&format!(
                r#"  {{
    // task {i}
    "label": "task-{i}",
    "command": "cargo",
    "args": ["test", "${{DOVE_SYMBOL:all}}", "--file", "${{DOVE_RELATIVE_FILE}}:${{DOVE_ROW}}:${{DOVE_COLUMN}}"],
    "cwd": "${{DOVE_WORKTREE_ROOT}}",
    "env": {{ "TASK_INDEX": "{i}", "ACTIVE": "${{DOVE_FILE}}" }},
    "reveal": "on_error",
    "hide": "on_success",
    "tags": ["rust", "batch-{i}"],
  }},
"#
            ));
        }
        raw.push_str("]\n");

        let ctx = TaskContext {
            file: Some(PathBuf::from("/workspace/src/engine.rs")),
            relative_file: Some("src/engine.rs".into()),
            row: Some(128),
            column: Some(17),
            symbol: Some("dispatch_batch".into()),
            selected_text: Some("let batch = 500;".into()),
            worktree_root: Some(PathBuf::from("/workspace")),
        };

        let start = Instant::now();
        let parsed = parse_tasks_jsonc(&raw, TaskSource::User(PathBuf::from("tasks.jsonc")));
        assert!(parsed.parse_error.is_none());
        assert!(parsed.diagnostics.is_empty());
        assert_eq!(parsed.tasks.len(), 500);

        let resolved: Vec<ResolvedTask> = parsed.tasks.iter().map(|t| resolve_task(t, &ctx)).collect();
        let elapsed = start.elapsed();

        assert_eq!(resolved.len(), 500);
        assert_eq!(resolved[499].args, vec!["test", "dispatch_batch", "--file", "src/engine.rs:128:17"]);
        assert_eq!(resolved[499].env.get("TASK_INDEX").map(String::as_str), Some("499"));
        #[cfg(not(debug_assertions))]
        let ceiling_ms = 50;
        #[cfg(debug_assertions)]
        let ceiling_ms = 500;
        assert!(elapsed.as_millis() < ceiling_ms, "expected parsing + resolving 500 tasks to take < {ceiling_ms}ms, took {:?}", elapsed);
    }
}
