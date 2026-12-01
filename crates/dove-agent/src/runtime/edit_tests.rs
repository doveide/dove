//! `edit` end to end: a scripted model reads and edits real files through
//! the real read, write and edit tools.

use core::prelude::v1::test;

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use dove_agent_model::{Command, Status};
use dove_llm::{Context, Model, StopReason};
use serde_json::json;

use super::{Harness, Setup, call, model, reply, results, text, title_reply};
use crate::tools::{
    Tool,
    edit::{EditTool, Lead},
    read::ReadTool,
    write::WriteTool,
};

fn file_tools() -> Option<Box<dyn Fn() -> Vec<Arc<dyn Tool>> + Send + Sync>> {
    Some(Box::new(|| vec![Arc::new(ReadTool) as Arc<dyn Tool>, Arc::new(WriteTool), Arc::new(EditTool::new(Lead::Lines))]))
}

/// The version a read result or a refusal ends with or names last.
fn last_version(text: &str) -> String {
    text.match_indices(" v")
        .chain(text.match_indices("\"v"))
        .filter_map(|(at, _)| text.get(at + 1..at + 8))
        .filter(|candidate| candidate.starts_with('v') && candidate[1..].chars().all(|c| c.is_ascii_alphanumeric() && !c.is_ascii_lowercase()))
        .last()
        .map(str::to_owned)
        .expect("a version")
}

fn prompt(h: &mut Harness, text: &str) {
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: text.into(), attachments: Vec::new() });
    h.until_status(Status::Done);
}

/// The edit results the model was sent, in order.
fn edit_results(ctx: &Context) -> Vec<(String, bool)> {
    results(ctx).into_iter().filter(|(tool, _, _)| tool == "edit").map(|(_, text, error)| (text, error)).collect()
}

#[test]
fn a_deepseek_style_replace_lands_the_first_time() {
    let source = "class Cart:\n    def total(self):\n        return sum(i.price for i in self.items)\n";
    let mut setup = Setup::new(|ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if edit_results(ctx).is_empty() {
            // The edit tool leads with `replace` for this model.
            let names: Vec<&str> = ctx.tools.iter().map(|tool| tool.name.as_str()).collect();
            let edit = ctx.tools.iter().find(|tool| tool.name == "edit").unwrap_or_else(|| panic!("an edit tool among {names:?}"));
            assert!(edit.description.find("replace:").unwrap() < edit.description.find("lines:").unwrap(), "{}", edit.description);
            // No read first, indentation lost when copying `old`: the way
            // such models often write it.
            let args = json!({ "kind": "replace", "path": "cart.py", "edits": [{
                "old": "def total(self):\n    return sum(i.price for i in self.items)",
                "new": "def total(self):\n    return sum(i.price * i.qty for i in self.items)"
            }] });
            reply(sink, vec![call("e1", "edit", args)], StopReason::ToolUse);
        } else {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        }
    });
    setup.models = vec![Model { id: "deepseek-chat".into(), ..model() }];
    // The edit tool as configured with `tools.editMode: auto`.
    setup.tools = Some(Box::new(|| vec![Arc::new(ReadTool) as Arc<dyn Tool>, Arc::new(WriteTool), Arc::new(EditTool::default())]));
    let mut h = Harness::start_with_files(setup, &[("cart.py", source)]);
    prompt(&mut h, "Totals should count quantities.");
    assert_eq!(
        std::fs::read_to_string(h.cwd.join("cart.py")).unwrap(),
        "class Cart:\n    def total(self):\n        return sum(i.price * i.qty for i in self.items)\n"
    );
    let last = h.requests().pop().unwrap();
    let edits = edit_results(&last);
    assert_eq!(edits.len(), 1);
    assert!(!edits[0].1, "{}", edits[0].0);
}

#[test]
fn a_stale_lines_edit_is_refused_and_the_retry_lands() {
    let cwd: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let shared = cwd.clone();
    let original: String = (1..=10).map(|n| format!("line {n}\n")).collect();
    let changed = original.replace("line 5\n", "line five\n");
    let on_disk = changed.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let done = results(ctx);
        let edits = edit_results(ctx);
        let change = |version: &str| {
            json!({ "kind": "lines", "path": "a.txt", "version": version, "changes": [{ "from": 5, "to": 5, "expect": ["line 5"], "text": "line 5 edited" }] })
        };
        match (done.len(), edits.last()) {
            (0, _) => reply(sink, vec![call("r1", "read", json!({ "path": "a.txt" }))], StopReason::ToolUse),
            (1, None) => {
                // Someone else changes line 5 between the read and the edit.
                let dir = shared.lock().unwrap().clone().unwrap();
                std::fs::write(dir.join("a.txt"), &on_disk).unwrap();
                reply(sink, vec![call("e1", "edit", change(&last_version(&done[0].1)))], StopReason::ToolUse);
            }
            (_, Some((message, true))) => {
                // The refusal shows the line as it is now and the version:
                // the model takes both.
                let mut retry = change(&last_version(message));
                retry["changes"][0]["expect"] = json!(["line five"]);
                reply(sink, vec![call("e2", "edit", retry)], StopReason::ToolUse);
            }
            _ => reply(sink, vec![text("Done.")], StopReason::Stop),
        }
    });
    setup.tools = file_tools();
    let mut h = Harness::start_with_files(setup, &[("a.txt", &original)]);
    *cwd.lock().unwrap() = Some(h.cwd.clone());
    prompt(&mut h, "Fix line 5.");
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), changed.replace("line five\n", "line 5 edited\n"));
    let last = h.requests().pop().unwrap();
    let edits = edit_results(&last);
    assert_eq!(edits.len(), 2);
    assert!(edits[0].1 && edits[0].0.contains("   5 | line five") && edits[0].0.contains("changed since"), "{}", edits[0].0);
    assert!(!edits[1].1, "{}", edits[1].0);
}

#[test]
fn a_two_file_edit_that_fails_midway_leaves_both_files_as_they_were() {
    let mut setup = Setup::new(|ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if edit_results(ctx).is_empty() {
            let args = json!({ "files": [
                { "kind": "replace", "path": "a.txt", "edits": [{ "old": "a", "new": "A" }] },
                { "kind": "replace", "path": "b.txt", "edits": [{ "old": "b", "new": "B" }] }
            ] });
            reply(sink, vec![call("e1", "edit", args)], StopReason::ToolUse);
        } else {
            reply(sink, vec![text("The edit failed.")], StopReason::Stop);
        }
    });
    setup.tools = file_tools();
    let mut h = Harness::start_with_files(setup, &[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let b = h.cwd.join("b.txt");
    crate::tools::edit::fail_writes_to(&b, true);
    prompt(&mut h, "Capitalize both files.");
    crate::tools::edit::fail_writes_to(&b, false);
    assert_eq!(std::fs::read_to_string(h.cwd.join("a.txt")).unwrap(), "a\n");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "b\n");
    let last = h.requests().pop().unwrap();
    let edits = edit_results(&last);
    assert_eq!(edits.len(), 1);
    assert!(edits[0].1, "the edit reported failure");
    assert!(edits[0].0.contains("put back"), "{}", edits[0].0);
}

#[test]
fn a_unified_diff_from_a_weaker_model_applies_by_context() {
    let source = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn sub(a: i32, b: i32) -> i32 {\n    a - b\n}\n";
    let mut setup = Setup::new(|ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if edit_results(ctx).is_empty() {
            // No read first, hunk numbers off, a context line with trailing spaces.
            let diff = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -10,3 +10,4 @@\n pub fn sub(a: i32, b: i32) -> i32 {   \n-    a - b\n+    // Subtracts.\n+    a.wrapping_sub(b)\n }\n";
            reply(sink, vec![call("e1", "edit", json!({ "kind": "diff", "diff": diff }))], StopReason::ToolUse);
        } else {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        }
    });
    setup.tools = file_tools();
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", source)]);
    prompt(&mut h, "Make sub wrap.");
    assert_eq!(
        std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(),
        source.replace("    a - b\n", "    // Subtracts.\n    a.wrapping_sub(b)\n")
    );
    let last = h.requests().pop().unwrap();
    let edits = edit_results(&last);
    assert!(!edits[0].1 && edits[0].0.contains("changed 6–7"), "{}", edits[0].0);
}

#[test]
fn tools_edit_mode_picks_the_format_edit_leads_with() {
    use crate::{runtime::Settings, tools::edit::EditMode};
    assert_eq!(Settings::from_json(&json!({})).edit_mode, EditMode::Auto);
    assert_eq!(Settings::from_json(&json!({ "tools": { "editMode": "replace" } })).edit_mode, EditMode::Replace);
    assert_eq!(Settings::from_json(&json!({ "tools": { "editMode": "lines" } })).edit_mode, EditMode::Lines);
    assert_eq!(Settings::from_json(&json!({ "tools": { "editMode": "nonsense" } })).edit_mode, EditMode::Auto);
}
