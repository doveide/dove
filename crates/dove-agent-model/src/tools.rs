//! How Flock's tool names map onto [`ToolKind`]
//! and a short title.

use serde_json::Value;

use crate::ToolKind;

/// The tool that runs dove's on-demand tools by name.
pub const GATEWAY: &str = "tool";

/// The tool a gateway call (`tool` with `name`) runs, and its arguments:
/// `args` (or `arguments`, `input`) as an object or a JSON string of one,
/// else every other key of the call. `None`: not a gateway call, or no
/// `name`.
pub fn gateway_call<'a>(name: &str, args: &'a Value) -> Option<(&'a str, Value)> {
    if name != GATEWAY {
        return None;
    }
    let target = str_arg(args, "name")?.trim();
    let inner = ["args", "arguments", "input"].iter().find_map(|key| args.get(*key)).filter(|inner| !inner.is_null());
    let inner = match inner {
        Some(Value::String(text)) if text.trim().is_empty() => Value::Object(Default::default()),
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.clone())),
        Some(other) => other.clone(),
        None => match args {
            Value::Object(map) => Value::Object(map.iter().filter(|(key, _)| *key != "name").map(|(k, v)| (k.clone(), v.clone())).collect()),
            _ => Value::Object(Default::default()),
        },
    };
    Some((target, inner))
}

/// The kind of a tool call.
pub fn tool_kind(name: &str, args: &Value) -> ToolKind {
    if let Some((target, inner)) = gateway_call(name, args) {
        return tool_kind(target, &inner);
    }
    match name {
        // A device write (`xd://` tool dispatch, `proc://` control) runs something.
        "write" if str_arg(args, "path").is_some_and(is_internal_url) => ToolKind::Execute,
        "read" => ToolKind::Read,
        "write" | "edit" | "ast_edit" | "notebook" => ToolKind::Edit,
        // dove's `lsp`: a rename or an applied code action writes files.
        "lsp" if str_arg(args, "op") == Some("rename")
            || (str_arg(args, "op").is_some_and(|op| op.starts_with("code_action")) && args.get("apply").is_some_and(|apply| !apply.is_null())) =>
        {
            ToolKind::Edit
        }
        "delete" => ToolKind::Delete,
        "move" | "rename" => ToolKind::Move,
        "bash" | "shell" | "exec" | "eval" | "python" | "debug" | "service" | "build" => ToolKind::Execute,
        // `grep` and `glob`: the names `search` and `files` had in older sessions.
        "search" | "files" | "grep" | "glob" | "find" | "ast_grep" | "lsp" => ToolKind::Search,
        "fetch" | "web_search" | "web" | "browser" | "github" => ToolKind::Fetch,
        "task" | "agent" => ToolKind::Task,
        // `todo`: what stored calls from before `plan` are named.
        "plan" | "todo" | "think" => ToolKind::Think,
        _ => ToolKind::Other,
    }
}

/// `$ command` for shells, else the call's intent, else `tool: subject`
/// (an edit's: its file, or its first of several).
pub fn tool_title(name: &str, args: &Value, intent: Option<&str>) -> String {
    if let Some((target, inner)) = gateway_call(name, args) {
        return tool_title(target, &inner, intent);
    }
    if matches!(name, "bash" | "shell" | "exec")
        && let Some(command) = str_arg(args, "command")
    {
        return format!("$ {}", first_line(command));
    }
    // `service start web`, `build test parser`.
    if matches!(name, "service" | "build")
        && let Some(op) = str_arg(args, "op")
    {
        let subject = ["name", "filter", "command"].iter().find_map(|key| str_arg(args, key)).map(first_line);
        return match subject {
            Some(subject) => format!("{name} {op} {subject}"),
            None => format!("{name} {op}"),
        };
    }
    if name == "computer"
        && let Some(op) = str_arg(args, "op")
    {
        let window = args.get("window").and_then(|window| match window {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Number(id) => Some(id.to_string()),
            _ => None,
        });
        let subject = [str_arg(args, "element").map(str::to_owned), window].into_iter().flatten().collect::<Vec<_>>();
        return match subject.as_slice() {
            [] => format!("computer: {op}"),
            parts => format!("computer: {op} {}", parts.join(" in ")),
        };
    }
    if let Some(intent) = intent.map(str::trim).filter(|intent| !intent.is_empty()) {
        return intent.to_owned();
    }
    // `edit: a.rs +2 more`; a multi-file `write` likewise.
    if (name == "edit" || (name == "write" && args.get("files").is_some()))
        && let Some(subject) = edit_subject(args)
    {
        return format!("{name}: {subject}");
    }
    // `search: "fn main" in src`: what was looked for first, then where.
    if name == "search"
        && let Some(query) = str_arg(args, "query")
    {
        return format!("search: {:?}{}", first_line(query), places(args, "paths"));
    }
    // `files: *.rs, docs/` and the folders looked in.
    if name == "files"
        && let Some(patterns) = list(args, "patterns")
    {
        return format!("files: {patterns}{}", places(args, "paths"));
    }
    // Calls stored by older sessions, under the tools' old names.
    if matches!(name, "grep" | "glob")
        && let Some(pattern) = str_arg(args, "pattern")
    {
        return format!("{name}: {}{}", first_line(pattern), places(args, "path"));
    }
    let subject = ["path", "command", "pattern", "query", "url"]
        .iter()
        .find_map(|key| str_arg(args, key));
    match subject {
        Some(subject) if is_internal_url(subject) => first_line(subject).to_owned(),
        Some(subject) => format!("{name}: {}", first_line(subject)),
        None => name.to_owned(),
    }
}

/// The file an edit call names: `path`, the first of `files` with how many
/// more, else a stored patch's first header (`[path#TAG]`, `+++ b/path`).
fn edit_subject(args: &Value) -> Option<String> {
    if let Some(files) = args.get("files").and_then(Value::as_array)
        && let Some(first) = files.first().and_then(edit_subject)
    {
        return Some(match files.len() {
            1 => first,
            n => format!("{first} +{} more", n - 1),
        });
    }
    if let Some(path) = str_arg(args, "path") {
        return Some(first_line(path).to_owned());
    }
    ["input", "diff"].iter().find_map(|key| str_arg(args, key)).and_then(patch_path).map(str::to_owned)
}

/// The first file a patch text names: a `[path#TAG]` section header, or a
/// unified diff's new side (its old side when the file was deleted).
fn patch_path(patch: &str) -> Option<&str> {
    // `+++ b/src/a.rs\t2024-01-01 …`: the path, without its date.
    fn side<'a>(line: &'a str, mark: &str) -> Option<&'a str> {
        line.strip_prefix(mark).map(|rest| rest.split('\t').next().unwrap_or(rest).trim())
    }
    let mut old = None;
    for line in patch.lines().map(str::trim_end) {
        if let Some(inner) = line.trim_start().strip_prefix('[').and_then(|rest| rest.strip_suffix(']'))
            && let Some((path, _tag)) = inner.rsplit_once('#')
            && !path.trim().is_empty()
        {
            return Some(path.trim());
        }
        if let Some(path) = side(line, "--- ") {
            old = Some(path.strip_prefix("a/").unwrap_or(path));
        } else if let Some(path) = side(line, "+++ ") {
            if path != "/dev/null" {
                return Some(path.strip_prefix("b/").unwrap_or(path));
            }
            if let Some(old) = old.filter(|old| *old != "/dev/null") {
                return Some(old);
            }
        }
    }
    None
}

/// The first line of `text`, trimmed.
pub fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

/// A string or string-array argument, comma-joined; `None` when empty.
fn list(args: &Value, key: &str) -> Option<String> {
    let items: Vec<&str> = match args.get(key)? {
        Value::String(one) => vec![first_line(one)],
        Value::Array(many) => many.iter().filter_map(Value::as_str).map(first_line).collect(),
        _ => return None,
    };
    let items: Vec<&str> = items.into_iter().filter(|item| !item.is_empty()).collect();
    (!items.is_empty()).then(|| items.join(", "))
}

/// ` in src, tests` for a call's `key` places; empty when it names none.
fn places(args: &Value, key: &str) -> String {
    list(args, key).map_or_else(String::new, |places| format!(" in {places}"))
}

/// A non-empty string argument.
pub fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
}

/// `xd://…`, `local://…`, `skill://…`: internal resources, not files.
pub fn is_internal_url(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() > 1 && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_gateway_call_is_titled_and_kinded_as_the_tool_it_runs() {
        let nested = json!({ "name": "service", "args": { "op": "start", "name": "web" } });
        assert_eq!(tool_title("tool", &nested, None), "service start web");
        assert_eq!(tool_kind("tool", &nested), ToolKind::Execute);
        // Arguments given flat, or as a JSON string, read the same.
        let flat = json!({ "name": "browser", "url": "http://localhost:5173" });
        assert_eq!(gateway_call("tool", &flat), Some(("browser", json!({ "url": "http://localhost:5173" }))));
        assert_eq!(tool_kind("tool", &flat), ToolKind::Fetch);
        let text = json!({ "name": "web", "args": "{\"query\": \"rust\"}" });
        assert_eq!(gateway_call("tool", &text), Some(("web", json!({ "query": "rust" }))));
        assert_eq!(gateway_call("tool", &json!({ "args": {} })), None, "no name: the call is the gateway's own");
        assert_eq!(gateway_call("bash", &nested), None);
    }

    #[test]
    fn kinds_and_titles_follow_tool_names() {
        assert_eq!(tool_kind("write", &json!({ "path": "xd://ida" })), ToolKind::Execute);
        assert_eq!(tool_kind("write", &json!({ "path": "src/a.rs" })), ToolKind::Edit);
        assert_eq!(tool_kind("task", &json!({})), ToolKind::Task);
        assert_eq!(tool_title("bash", &json!({ "command": "cargo test\nmore" }), None), "$ cargo test");
        assert_eq!(tool_title("read", &json!({ "path": "a.rs" }), Some(" Reading a ")), "Reading a");
        assert_eq!(tool_title("read", &json!({ "path": "a.rs" }), None), "read: a.rs");
        assert_eq!(tool_title("read", &json!({ "path": "skill://x" }), None), "skill://x");
        assert_eq!(tool_title("todo", &json!({}), None), "todo");
        assert_eq!(tool_kind("service", &json!({})), ToolKind::Execute);
        assert_eq!(tool_title("service", &json!({ "op": "start", "name": "web", "command": "npm run dev" }), None), "service start web");
        assert_eq!(tool_title("build", &json!({ "op": "test" }), None), "build test");
        assert_eq!(tool_title("computer", &json!({ "op": "windows" }), None), "computer: windows");
        assert_eq!(
            tool_title("computer", &json!({ "op": "click", "element": "e4", "window": 6612 }), None),
            "computer: click e4 in 6612"
        );
        assert_eq!(tool_kind("lsp", &json!({ "op": "rename", "new_name": "b" })), ToolKind::Edit);
        assert_eq!(tool_kind("lsp", &json!({ "op": "code_actions", "apply": "2" })), ToolKind::Edit);
        assert_eq!(tool_kind("lsp", &json!({ "op": "references" })), ToolKind::Search);
        assert!(!is_internal_url("C:/a"));
    }

    #[test]
    fn plan_and_the_older_todo_are_thinking() {
        assert_eq!(tool_kind("plan", &json!({ "items": [] })), ToolKind::Think);
        assert_eq!(tool_kind("todo", &json!({})), ToolKind::Think);
    }

    #[test]
    fn an_edit_is_titled_by_its_file() {
        let replace = json!({ "kind": "replace", "path": "src/a.rs", "edits": [{ "old": "a", "new": "b" }] });
        assert_eq!(tool_title("edit", &replace, None), "edit: src/a.rs");
        assert_eq!(tool_kind("edit", &replace), ToolKind::Edit);
        let files = json!({ "files": [
            { "path": "src/a.rs", "edits": [] },
            { "path": "src/b.rs", "op": "delete" },
            { "diff": "--- a/c.rs\n+++ b/c.rs\n" },
        ] });
        assert_eq!(tool_title("edit", &files, None), "edit: src/a.rs +2 more");
        let one = json!({ "files": [{ "path": "src/a.rs", "op": "move", "to": "src/b.rs" }] });
        assert_eq!(tool_title("edit", &one, None), "edit: src/a.rs");
        let written = json!({ "files": [{ "path": "src/a.rs", "content": "" }, { "path": "src/b.rs", "content": "" }] });
        assert_eq!(tool_title("write", &written, None), "write: src/a.rs +1 more");
        let diff = json!({ "diff": "--- a/src/old.rs\t2026-01-01\n+++ b/src/new.rs\t2026-01-02\n@@ -1 +1 @@\n-a\n+b\n" });
        assert_eq!(tool_title("edit", &diff, None), "edit: src/new.rs");
        let deleted = json!({ "diff": "--- a/src/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-a\n" });
        assert_eq!(tool_title("edit", &deleted, None), "edit: src/gone.rs");
        assert_eq!(tool_title("edit", &replace, Some("Counting items")), "Counting items");
    }

    #[test]
    fn a_stored_edit_in_an_older_format_is_titled_by_its_file() {
        let tagged = json!({ "input": "[src/a.rs#K3F9Q]\nREPLACE 2\n+    let total = items.len();" });
        assert_eq!(tool_title("edit", &tagged, None), "edit: src/a.rs");
        let unified = json!({ "input": "--- a/src/b.rs\n+++ b/src/b.rs\n@@ -3 +3 @@\n-x\n+y\n" });
        assert_eq!(tool_title("edit", &unified, None), "edit: src/b.rs");
        let strings = json!({ "path": "src/c.rs", "old_string": "a", "new_string": "b" });
        assert_eq!(tool_title("edit", &strings, None), "edit: src/c.rs");
        assert_eq!(tool_title("edit", &json!({ "input": "nothing to name" }), None), "edit");
    }

    #[test]
    fn search_titles_name_what_was_looked_for_then_where() {
        assert_eq!(tool_title("search", &json!({ "query": "fn main", "paths": ["src", "tests"] }), None), "search: \"fn main\" in src, tests");
        assert_eq!(tool_title("search", &json!({ "query": "todo!" }), None), "search: \"todo!\"");
        assert_eq!(tool_title("search", &json!({ "query": "x", "paths": ["src"] }), Some("Finding x")), "Finding x");
        assert_eq!(tool_title("files", &json!({ "patterns": ["*.rs", "docs/"], "paths": "crates" }), None), "files: *.rs, docs/ in crates");
        assert_eq!(tool_kind("search", &json!({})), ToolKind::Search);
        assert_eq!(tool_kind("files", &json!({})), ToolKind::Search);
        // Stored calls of the tools' old names still read.
        assert_eq!(tool_title("grep", &json!({ "pattern": "fn main", "path": "src" }), None), "grep: fn main in src");
        assert_eq!(tool_title("glob", &json!({ "pattern": "*.rs" }), None), "glob: *.rs");
        assert_eq!(tool_kind("glob", &json!({})), ToolKind::Search);
    }
}
