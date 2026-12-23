//! Live Draft 2019-09 JSON Schema generation for `tasks.jsonc` / `.dove/tasks.jsonc`.

use serde_json::{Value, json};

/// Generate the Draft 2019-09 JSON Schema describing Dove's declarative tasks
/// file (`tasks.jsonc`, `tasks.json`, `.dove/tasks.jsonc`, `.dove/tasks.json`).
pub fn generate_tasks_schema() -> Value {
    let shell_object = json!({
        "type": "object",
        "required": ["program"],
        "additionalProperties": false,
        "properties": {
            "program": { "type": "string", "minLength": 1 },
            "args": {
                "type": "array",
                "items": { "type": "string" },
                "default": []
            }
        }
    });

    let shell_schema = json!({
        "description": "Shell used to run the task: \"system\" (default), a shell executable string (e.g. \"bash\", \"pwsh\"), or an object `{ \"program\": \"bash\", \"args\": [\"-lc\"] }`.",
        "default": "system",
        "oneOf": [
            { "const": "system" },
            { "type": "string", "minLength": 1 },
            shell_object,
            {
                "type": "object",
                "required": ["with_arguments"],
                "additionalProperties": false,
                "properties": {
                    "with_arguments": shell_object
                }
            }
        ]
    });

    let task_schema = json!({
        "type": "object",
        "required": ["command"],
        "anyOf": [
            { "required": ["label"] },
            { "required": ["name"] }
        ],
        "additionalProperties": false,
        "properties": {
            "label": {
                "type": "string",
                "minLength": 1,
                "description": "Unique task name shown in Ctrl+K (#) and referenced by [\"task::Spawn\", { \"name\": \"...\" }]."
            },
            "name": {
                "type": "string",
                "minLength": 1,
                "description": "Alias for `label`: unique task name shown in Ctrl+K (#) and referenced by task::Spawn."
            },
            "command": {
                "type": "string",
                "minLength": 1,
                "description": "Program or shell command to execute. Supports ${DOVE_FILE}, ${DOVE_RELATIVE_FILE}, ${DOVE_ROW}, ${DOVE_COLUMN}, ${DOVE_SYMBOL}, ${DOVE_SELECTED_TEXT}, ${DOVE_WORKTREE_ROOT}, and ${DOVE_*:default} placeholders."
            },
            "args": {
                "type": "array",
                "description": "Arguments passed to `command`. Supports ${DOVE_*} interpolation.",
                "items": { "type": "string" },
                "default": []
            },
            "cwd": {
                "type": "string",
                "description": "Working directory for the task (defaults to the active project root). Relative paths resolve from DOVE_WORKTREE_ROOT; supports ${DOVE_*} interpolation."
            },
            "env": {
                "type": "object",
                "description": "Additional environment variables merged on top of injected DOVE_* context variables. Values support ${DOVE_*} interpolation.",
                "additionalProperties": { "type": "string" },
                "default": {}
            },
            "reveal": {
                "type": "string",
                "enum": ["always", "never", "no_focus", "on_error"],
                "default": "always",
                "description": "Controls terminal visibility when spawning or failing: `always` shows and focuses, `no_focus` shows without stealing editor focus, `never` stays hidden, `on_error` stays hidden until non-zero exit."
            },
            "hide": {
                "type": "string",
                "enum": ["never", "on_success", "always"],
                "default": "never",
                "description": "Controls closing/hiding the task terminal on exit: `never` keeps it open, `on_success` closes on exit 0, `always` closes on any exit."
            },
            "use_new_terminal": {
                "type": "boolean",
                "default": false,
                "description": "When true, always open a new terminal tab instead of reusing an idle terminal tab for the same task label."
            },
            "allow_concurrent_runs": {
                "type": "boolean",
                "default": false,
                "description": "When true, allow spawning another instance while the same task is already running."
            },
            "shell": shell_schema,
            "tags": {
                "type": "array",
                "description": "Optional language or workflow tags (e.g. [\"rust\", \"test\"]) used for filtering in Ctrl+K.",
                "items": { "type": "string" },
                "default": []
            }
        }
    });

    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "title": "Dove Tasks",
        "description": "Declarative tasks for Dove (comments and trailing commas supported). Tasks receive DOVE_FILE, DOVE_RELATIVE_FILE, DOVE_ROW, DOVE_COLUMN, DOVE_SYMBOL, DOVE_SELECTED_TEXT, and DOVE_WORKTREE_ROOT environment variables and interpolate ${DOVE_*} placeholders.",
        "oneOf": [
            {
                "type": "array",
                "items": { "$ref": "#/$defs/task" }
            },
            {
                "type": "object",
                "required": ["tasks"],
                "additionalProperties": false,
                "properties": {
                    "tasks": {
                        "type": "array",
                        "description": "List of declarative task definitions.",
                        "items": { "$ref": "#/$defs/task" }
                    }
                }
            }
        ],
        "$defs": {
            "task": task_schema
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_is_draft_2019_09_and_describes_all_task_fields_and_enums() {
        let schema = generate_tasks_schema();
        assert_eq!(schema["$schema"], "https://json-schema.org/draft/2019-09/schema");
        let props = schema["$defs"]["task"]["properties"].as_object().unwrap();
        for field in [
            "label",
            "name",
            "command",
            "args",
            "cwd",
            "env",
            "reveal",
            "hide",
            "use_new_terminal",
            "allow_concurrent_runs",
            "shell",
            "tags",
        ] {
            assert!(props.contains_key(field), "missing schema field {field}");
        }
        assert_eq!(props["reveal"]["enum"], json!(["always", "never", "no_focus", "on_error"]));
        assert_eq!(props["hide"]["enum"], json!(["never", "on_success", "always"]));
    }
}
