//! Declarative task schema, permissive per-entry JSONC loading, structured
//! diagnostics, and user/project task merging.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    path::{Path, PathBuf},
};

use dove_config::jsonc::{self, ParseError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// When and how a task's terminal panel is revealed when spawned or on exit.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevealPolicy {
    /// Reveal the bottom terminal dock and focus the task terminal on spawn.
    #[default]
    Always,
    /// Never automatically reveal or focus the terminal.
    Never,
    /// Reveal the terminal dock on spawn, keeping keyboard focus in the editor.
    NoFocus,
    /// Keep the terminal hidden on spawn; reveal and focus it if the task exits non-zero.
    OnError,
}

impl RevealPolicy {
    fn parse(value: &Value) -> Result<Self, String> {
        let Some(raw) = value.as_str() else {
            return Err("`reveal` must be a string (\"always\", \"never\", \"no_focus\", or \"on_error\")".into());
        };
        match raw {
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            "no_focus" => Ok(Self::NoFocus),
            "on_error" => Ok(Self::OnError),
            other => Err(format!("unknown `reveal` policy `{other}` (expected \"always\", \"never\", \"no_focus\", or \"on_error\")")),
        }
    }
}

/// Whether a task's terminal panel is automatically closed/hidden after the
/// command exits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HidePolicy {
    /// Keep the terminal open after exit so its output stays inspectable.
    #[default]
    Never,
    /// Close/hide the terminal when the task exits with status 0.
    OnSuccess,
    /// Close/hide the terminal whenever the task exits, regardless of status.
    Always,
}

impl HidePolicy {
    fn parse(value: &Value) -> Result<Self, String> {
        let Some(raw) = value.as_str() else {
            return Err("`hide` must be a string (\"never\", \"on_success\", or \"always\")".into());
        };
        match raw {
            "never" => Ok(Self::Never),
            "on_success" => Ok(Self::OnSuccess),
            "always" => Ok(Self::Always),
            other => Err(format!("unknown `hide` policy `{other}` (expected \"never\", \"on_success\", or \"always\")")),
        }
    }
}

/// Shell used to run a declarative task.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellSpec {
    /// Use Dove's configured / system default shell.
    #[default]
    System,
    /// Run with a specific shell executable (e.g. `"bash"`, `"pwsh"`, `"/bin/zsh"`).
    Program(String),
    /// Run with a specific shell executable and explicit shell arguments (e.g. `["-lc"]`).
    WithArgs { program: String, args: Vec<String> },
}

impl ShellSpec {
    fn parse(value: &Value) -> Result<Self, String> {
        match value {
            Value::Null => Ok(Self::System),
            Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err("`shell` string must not be empty".into());
                }
                if trimmed.eq_ignore_ascii_case("system") { Ok(Self::System) } else { Ok(Self::Program(trimmed.to_owned())) }
            }
            Value::Object(obj) => {
                if let Some(inner) = obj.get("with_arguments").or_else(|| obj.get("with_args")) {
                    let Some(inner_obj) = inner.as_object() else {
                        return Err("`shell.with_arguments` must be an object with `program` and `args`".into());
                    };
                    return parse_shell_object(inner_obj);
                }
                if let Some(prog) = obj.get("program") {
                    if obj.contains_key("args") {
                        return parse_shell_object(obj);
                    }
                    let Some(s) = prog.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Err("`shell.program` must be a non-empty string".into());
                    };
                    return Ok(Self::Program(s.to_owned()));
                }
                Err("`shell` object must specify `program` (and optional `args`)".into())
            }
            _ => Err("`shell` must be \"system\", a program path string, or `{ \"program\": ..., \"args\": [...] }`".into()),
        }
    }
}

fn parse_shell_object(obj: &Map<String, Value>) -> Result<ShellSpec, String> {
    let Some(program) = obj.get("program").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("`shell.program` must be a non-empty string".into());
    };
    let args = match obj.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err("`shell.args` elements must all be strings".into());
                };
                out.push(s.to_owned());
            }
            out
        }
        Some(_) => return Err("`shell.args` must be an array of strings".into()),
    };
    Ok(ShellSpec::WithArgs { program: program.to_owned(), args })
}

/// Origin of a task definition, used for workspace trust gating and UI badges.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum TaskSource {
    /// Defined in `<config>/dove/tasks.jsonc` (or `tasks.json`).
    User(PathBuf),
    /// Defined in `<project>/.dove/tasks.jsonc` (or `.dove/tasks.json`).
    Project(PathBuf),
}

impl TaskSource {
    /// `true` when this task was loaded from a project repository's `.dove/` directory.
    pub fn is_project(&self) -> bool {
        matches!(self, Self::Project(_))
    }

    /// File path this task was loaded from.
    pub fn path(&self) -> &Path {
        match self {
            Self::User(p) | Self::Project(p) => p,
        }
    }
}

/// A declarative task loaded from `tasks.jsonc` / `tasks.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskDefinition {
    /// Human-readable task name (deserialized from `"label"` or `"name"`).
    pub label: String,
    /// Program or shell command to run.
    pub command: String,
    /// Optional command arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory template (defaults to worktree root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Additional environment variables merged on top of injected `DOVE_*` vars.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Reveal policy when spawning or on error.
    #[serde(default)]
    pub reveal: RevealPolicy,
    /// Hide/close policy after command exit.
    #[serde(default)]
    pub hide: HidePolicy,
    /// When `true`, always allocate a new terminal tab instead of reusing an idle one.
    #[serde(default)]
    pub use_new_terminal: bool,
    /// When `true`, allow spawning a second instance while the same task is still running.
    #[serde(default)]
    pub allow_concurrent_runs: bool,
    /// Shell specification for running this task.
    #[serde(default)]
    pub shell: ShellSpec,
    /// Optional language/context tags (e.g. `["rust", "test"]`).
    #[serde(default)]
    pub tags: Vec<String>,
    /// Where this definition was loaded from (User vs Project).
    pub source: TaskSource,
}

/// Structured validation problem emitted for a single invalid task entry while
/// keeping all valid entries in the same file.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskDiagnostic {
    /// 0-based index of the task entry in the JSON array.
    pub index: usize,
    /// Task label if it was readable before validation failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Human-readable reason the entry was rejected.
    pub message: String,
}

impl TaskDiagnostic {
    /// Concise summary suitable for editor banners and logs.
    pub fn summary(&self) -> String {
        match &self.label {
            Some(label) => format!("task #{} ({label}): {}", self.index + 1, self.message),
            None => format!("task #{}: {}", self.index + 1, self.message),
        }
    }
}

impl fmt::Display for TaskDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// Outcome of permissively loading a `tasks.jsonc` / `tasks.json` source.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TasksLoadResult {
    pub tasks: Vec<TaskDefinition>,
    pub diagnostics: Vec<TaskDiagnostic>,
    pub parse_error: Option<ParseError>,
}

impl TasksLoadResult {
    pub fn has_errors(&self) -> bool {
        self.parse_error.is_some() || !self.diagnostics.is_empty()
    }
}

/// Permissively parse a `tasks.jsonc` / `tasks.json` string.
///
/// Accepts either a top-level JSONC array (`[ { ... }, ... ]`) or a wrapper
/// object (`{ "tasks": [ { ... }, ... ] }`). Invalid entries emit structured
/// [`TaskDiagnostic`] records without discarding the remaining valid tasks.
pub fn parse_tasks_jsonc(source: &str, task_source: TaskSource) -> TasksLoadResult {
    if jsonc::strip_jsonc(source).trim().is_empty() {
        return TasksLoadResult::default();
    }
    let parsed = match jsonc::parse_value(source) {
        Ok(value) => value,
        Err(err) => {
            return TasksLoadResult { tasks: Vec::new(), diagnostics: Vec::new(), parse_error: Some(err) };
        }
    };

    let items = match parsed {
        Value::Array(arr) => arr,
        Value::Object(mut map) => match map.remove("tasks") {
            Some(Value::Array(arr)) => arr,
            Some(_) => {
                return TasksLoadResult {
                    tasks: Vec::new(),
                    diagnostics: vec![TaskDiagnostic { index: 0, label: None, message: "`tasks` must be an array of task objects".into() }],
                    parse_error: None,
                };
            }
            None => {
                return TasksLoadResult {
                    tasks: Vec::new(),
                    diagnostics: vec![TaskDiagnostic {
                        index: 0,
                        label: None,
                        message: "expected a top-level array `[ ... ]` or `{ \"tasks\": [ ... ] }`".into(),
                    }],
                    parse_error: None,
                };
            }
        },
        _ => {
            return TasksLoadResult {
                tasks: Vec::new(),
                diagnostics: vec![TaskDiagnostic {
                    index: 0,
                    label: None,
                    message: "expected a top-level array `[ ... ]` or `{ \"tasks\": [ ... ] }`".into(),
                }],
                parse_error: None,
            };
        }
    };

    let mut tasks = Vec::with_capacity(items.len());
    let mut diagnostics = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match parse_task_entry(index, item, &task_source) {
            Ok(task) => tasks.push(task),
            Err(diag) => diagnostics.push(diag),
        }
    }

    TasksLoadResult { tasks, diagnostics, parse_error: None }
}

fn parse_task_entry(index: usize, item: &Value, source: &TaskSource) -> Result<TaskDefinition, TaskDiagnostic> {
    let Some(obj) = item.as_object() else {
        return Err(TaskDiagnostic { index, label: None, message: "task entry must be a JSON object".into() });
    };

    // Accept both `"label"` and `"name"` so both concise and familiar schemas work seamlessly.
    let label = match obj.get("label").or_else(|| obj.get("name")) {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        Some(Value::String(_)) => {
            return Err(TaskDiagnostic { index, label: None, message: "`label` (or `name`) must not be empty".into() });
        }
        Some(_) => {
            return Err(TaskDiagnostic { index, label: None, message: "`label` (or `name`) must be a string".into() });
        }
        None => {
            return Err(TaskDiagnostic { index, label: None, message: "missing required `label` (or `name`) field".into() });
        }
    };

    let fail = |msg: String| TaskDiagnostic { index, label: Some(label.clone()), message: msg };

    let command = match obj.get("command") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(Value::String(_)) => return Err(fail("`command` must not be empty".into())),
        Some(_) => return Err(fail("`command` must be a string".into())),
        None => return Err(fail("missing required `command` field".into())),
    };

    let args = parse_string_list(obj.get("args"), "args").map_err(fail)?;
    let cwd = match obj.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Some(_) => return Err(fail("`cwd` must be a string".into())),
    };

    let env = match obj.get("env") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                let Some(s) = v.as_str() else {
                    return Err(fail(format!("`env.{k}` must be a string")));
                };
                out.insert(k.clone(), s.to_owned());
            }
            out
        }
        Some(_) => return Err(fail("`env` must be an object mapping strings to strings".into())),
    };

    let reveal = match obj.get("reveal") {
        None | Some(Value::Null) => RevealPolicy::default(),
        Some(val) => RevealPolicy::parse(val).map_err(fail)?,
    };

    let hide = match obj.get("hide") {
        None | Some(Value::Null) => HidePolicy::default(),
        Some(val) => HidePolicy::parse(val).map_err(fail)?,
    };

    let use_new_terminal = parse_bool(obj.get("use_new_terminal"), "use_new_terminal").map_err(fail)?;
    let allow_concurrent_runs = parse_bool(obj.get("allow_concurrent_runs"), "allow_concurrent_runs").map_err(fail)?;

    let shell = match obj.get("shell") {
        None | Some(Value::Null) => ShellSpec::default(),
        Some(val) => ShellSpec::parse(val).map_err(fail)?,
    };

    let tags = parse_string_list(obj.get("tags"), "tags").map_err(fail)?;

    Ok(TaskDefinition {
        label,
        command,
        args,
        cwd,
        env,
        reveal,
        hide,
        use_new_terminal,
        allow_concurrent_runs,
        shell,
        tags,
        source: source.clone(),
    })
}

fn parse_string_list(value: Option<&Value>, field: &str) -> Result<Vec<String>, String> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(format!("`{field}` elements must all be strings"));
                };
                out.push(s.to_owned());
            }
            Ok(out)
        }
        Some(_) => Err(format!("`{field}` must be an array of strings")),
    }
}

fn parse_bool(value: Option<&Value>, field: &str) -> Result<bool, String> {
    match value {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("`{field}` must be a boolean")),
    }
}

/// Read and permissively parse a tasks file from disk.
///
/// Missing files return an empty [`TasksLoadResult`] with no errors.
pub fn load_tasks_file(path: &Path, task_source: TaskSource) -> TasksLoadResult {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_tasks_jsonc(&text, task_source),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => TasksLoadResult::default(),
        Err(err) => TasksLoadResult {
            tasks: Vec::new(),
            diagnostics: vec![TaskDiagnostic { index: 0, label: None, message: format!("could not read {}: {err}", path.display()) }],
            parse_error: None,
        },
    }
}

/// Merge user-global tasks and project-local tasks.
///
/// Project tasks override user tasks with the exact same `label`
/// (case-sensitive), preserving `source: TaskSource::Project(...)` so trust
/// gating always recognizes project-supplied overrides.
pub fn merge_tasks(user: &[TaskDefinition], project: &[TaskDefinition]) -> Vec<TaskDefinition> {
    let mut merged: Vec<TaskDefinition> = Vec::with_capacity(user.len() + project.len());
    let mut positions: HashMap<String, usize> = HashMap::with_capacity(user.len() + project.len());

    for task in user.iter().chain(project.iter()) {
        if let Some(&pos) = positions.get(&task.label) {
            merged[pos] = task.clone();
        } else {
            let pos = merged.len();
            positions.insert(task.label.clone(), pos);
            merged.push(task.clone());
        }
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jsonc_with_comments_trailing_commas_and_label_or_name() {
        let raw = r#"
        // User declarative tasks
        [
          {
            "label": "build",
            "command": "cargo",
            "args": ["build", "--release",],
            "cwd": "${DOVE_WORKTREE_ROOT}",
            "env": { "RUST_LOG": "info", },
            "reveal": "no_focus",
            "hide": "on_success",
            "use_new_terminal": true,
            "allow_concurrent_runs": true,
            "shell": { "program": "bash", "args": ["-lc"] },
            "tags": ["rust", "build"],
          },
          {
            /* simple name alias */
            "name": "lazygit",
            "command": "lazygit",
            "shell": "zsh",
          },
        ]
        "#;
        let source = TaskSource::User(PathBuf::from("/cfg/dove/tasks.jsonc"));
        let res = parse_tasks_jsonc(raw, source.clone());
        assert!(res.parse_error.is_none());
        assert!(res.diagnostics.is_empty(), "diags: {:?}", res.diagnostics);
        assert_eq!(res.tasks.len(), 2);

        let build = &res.tasks[0];
        assert_eq!(build.label, "build");
        assert_eq!(build.command, "cargo");
        assert_eq!(build.args, vec!["build", "--release"]);
        assert_eq!(build.cwd.as_deref(), Some("${DOVE_WORKTREE_ROOT}"));
        assert_eq!(build.env.get("RUST_LOG").map(String::as_str), Some("info"));
        assert_eq!(build.reveal, RevealPolicy::NoFocus);
        assert_eq!(build.hide, HidePolicy::OnSuccess);
        assert!(build.use_new_terminal);
        assert!(build.allow_concurrent_runs);
        assert_eq!(build.shell, ShellSpec::WithArgs { program: "bash".into(), args: vec!["-lc".into()] });
        assert_eq!(build.tags, vec!["rust", "build"]);
        assert_eq!(build.source, source);

        let lg = &res.tasks[1];
        assert_eq!(lg.label, "lazygit");
        assert_eq!(lg.command, "lazygit");
        assert_eq!(lg.reveal, RevealPolicy::Always);
        assert_eq!(lg.hide, HidePolicy::Never);
        assert_eq!(lg.shell, ShellSpec::Program("zsh".into()));
    }

    #[test]
    fn accepts_wrapper_tasks_object() {
        let raw = r#"{ "tasks": [ { "name": "fmt", "command": "cargo fmt" } ] }"#;
        let res = parse_tasks_jsonc(raw, TaskSource::User(PathBuf::from("tasks.jsonc")));
        assert!(!res.has_errors());
        assert_eq!(res.tasks.len(), 1);
        assert_eq!(res.tasks[0].label, "fmt");
    }

    #[test]
    fn permissive_loading_keeps_valid_entries_and_emits_diagnostics_for_invalid_ones() {
        let raw = r#"[
          { "label": "ok-1", "command": "echo 1" },
          { "command": "echo missing-label" },
          { "label": "bad-reveal", "command": "echo x", "reveal": "sometimes" },
          { "label": "bad-hide", "command": "echo x", "hide": "maybe" },
          { "label": "bad-args", "command": "echo x", "args": [123] },
          { "label": "missing-cmd" },
          { "label": "bad-env", "command": "echo x", "env": { "A": 42 } },
          "not-an-object",
          { "label": "ok-2", "command": "echo 2", "reveal": "on_error", "hide": "always" }
        ]"#;
        let res = parse_tasks_jsonc(raw, TaskSource::User(PathBuf::from("tasks.jsonc")));
        assert!(res.parse_error.is_none());
        assert_eq!(res.tasks.len(), 2);
        assert_eq!(res.tasks[0].label, "ok-1");
        assert_eq!(res.tasks[1].label, "ok-2");
        assert_eq!(res.tasks[1].reveal, RevealPolicy::OnError);
        assert_eq!(res.tasks[1].hide, HidePolicy::Always);
        assert_eq!(res.diagnostics.len(), 7);
        assert_eq!(res.diagnostics[0].index, 1);
        assert_eq!(res.diagnostics[1].label.as_deref(), Some("bad-reveal"));
        assert!(res.diagnostics[1].summary().contains("bad-reveal"));
    }

    #[test]
    fn project_tasks_shadow_user_tasks_case_sensitively_and_preserve_project_source() {
        let user_src = TaskSource::User(PathBuf::from("/cfg/tasks.jsonc"));
        let proj_src = TaskSource::Project(PathBuf::from("/repo/.dove/tasks.jsonc"));
        let user = parse_tasks_jsonc(
            r#"[
              { "label": "test", "command": "cargo test" },
              { "label": "Test", "command": "echo capital" },
              { "label": "lint", "command": "cargo clippy" }
            ]"#,
            user_src.clone(),
        )
        .tasks;
        let project = parse_tasks_jsonc(
            r#"[
              { "label": "test", "command": "cargo nextest run" },
              { "label": "deploy", "command": "./deploy.sh" }
            ]"#,
            proj_src.clone(),
        )
        .tasks;

        let merged = merge_tasks(&user, &project);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].label, "test");
        assert_eq!(merged[0].command, "cargo nextest run");
        assert_eq!(merged[0].source, proj_src);
        assert!(merged[0].source.is_project());

        assert_eq!(merged[1].label, "Test");
        assert_eq!(merged[1].source, user_src);
        assert!(!merged[1].source.is_project());

        assert_eq!(merged[2].label, "lint");
        assert_eq!(merged[2].source, user_src);

        assert_eq!(merged[3].label, "deploy");
        assert_eq!(merged[3].source, proj_src);
    }
}
