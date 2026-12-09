//! Tests of `edit`: each format, version-tolerant apply and refusals,
//! multi-file all-or-nothing, and file operations.

mod blocks;
mod files;
mod lines;
mod replace;

use core::prelude::v1::test;

use dove_llm::Json;
use serde_json::json;

use super::{EditMode, EditTool, Lead, file_version};
use crate::tools::{Tool, ToolOutput, read::ReadTool, testing::Harness};

pub(super) fn edit(h: &Harness, args: Json) -> ToolOutput {
    h.run(&EditTool::default(), args)
}

pub(super) fn text(h: &Harness, output: &ToolOutput) -> String {
    h.text(output)
}

/// A file's current version.
pub(super) fn version(h: &Harness, path: &str) -> String {
    file_version(&std::fs::read(h.path(path)).unwrap())
}

/// Read `path` through the tool (so the session has seen that version) and
/// return its version from the footer.
pub(super) fn read(h: &Harness, path: &str) -> String {
    let out = h.run(&ReadTool, json!({ "path": path }));
    assert!(!out.is_error, "{}", h.text(&out));
    let body = h.text(&out);
    let footer = body.lines().last().unwrap().to_owned();
    let version = footer.split(" · ").find(|part| part.starts_with('v')).unwrap_or_else(|| panic!("a version in {footer}"));
    version.to_owned()
}

/// The error kind a refusal reported.
pub(super) fn kind(output: &ToolOutput) -> &'static str {
    assert!(output.is_error, "expected a refusal");
    output.details.error_kind.unwrap_or("none")
}

#[test]
fn the_description_leads_with_the_mode_and_auto_follows_the_model() {
    let replace = EditTool::new(Lead::Replace).spec().description;
    let lines = EditTool::new(Lead::Lines).spec().description;
    assert!(replace.find("replace:").unwrap() < replace.find("lines:").unwrap(), "{replace}");
    assert!(lines.find("lines:").unwrap() < lines.find("replace:").unwrap(), "{lines}");
    for description in [&replace, &lines] {
        for kind in ["replace:", "lines:", "diff:", "block:", "file:"] {
            assert!(description.contains(kind), "{kind} missing");
        }
        assert!(description.contains("Most common mistake"));
    }
    assert_eq!(EditMode::Auto.lead_for(Some("claude-opus-4-1")), Lead::Lines);
    assert_eq!(EditMode::Auto.lead_for(Some("gpt-5")), Lead::Lines);
    assert_eq!(EditMode::Auto.lead_for(Some("deepseek-chat")), Lead::Replace);
    assert_eq!(EditMode::Auto.lead_for(Some("kimi-k2")), Lead::Replace);
    assert_eq!(EditMode::Auto.lead_for(Some("claude-haiku-4-5")), Lead::Replace);
    assert_eq!(EditMode::Auto.lead_for(Some("gpt-5-mini")), Lead::Replace);
    assert_eq!(EditMode::Auto.lead_for(None), Lead::Replace);
    assert_eq!(EditMode::Lines.lead_for(Some("qwen3-coder")), Lead::Lines);
    assert_eq!(EditMode::Replace.lead_for(Some("claude-opus-4-1")), Lead::Replace);
    assert_eq!(EditMode::parse("Lines"), Some(EditMode::Lines));
    assert_eq!(EditMode::parse("anchored"), None);
}

#[test]
fn text_with_read_row_numbers_is_refused() {
    let h = Harness::new();
    h.write_file("a.txt", "one\ntwo\n");
    let out =
        edit(&h, json!({ "kind": "replace", "path": "a.txt", "edits": [{ "old": "one\ntwo\n", "new": "   1 | uno\n   2 | dos\n" }] }));
    assert_eq!(kind(&out), "numbered_text");
    assert_eq!(h.read_file("a.txt"), "one\ntwo\n");
}

#[test]
fn bom_and_crlf_survive_an_edit() {
    let h = Harness::new();
    h.write_bytes("w.txt", b"\xEF\xBB\xBFone\r\ntwo\r\nthree\r\n");
    let out = edit(&h, json!({ "path": "w.txt", "edits": [{ "old": "two", "new": "TWO\nand more" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(std::fs::read(h.path("w.txt")).unwrap(), b"\xEF\xBB\xBFone\r\nTWO\r\nand more\r\nthree\r\n");
}

#[test]
fn a_result_shows_the_change_and_the_new_version() {
    let h = Harness::new();
    h.write_file("a.rs", "fn a() {}\nfn b() -> u8 { 0 }\nfn c() {}\n");
    let before = version(&h, "a.rs");
    let out = edit(&h, json!({ "kind": "replace", "path": "a.rs", "edits": [{ "old": "{ 0 }", "new": "{ 1 }" }] }));
    let body = text(&h, &out);
    let after = version(&h, "a.rs");
    assert_eq!(body, format!("a.rs · {before} → {after} · changed 2\n   1 | fn a() {{}}\n   2 | fn b() -> u8 {{ 1 }}\n   3 | fn c() {{}}"));
    let diff = out.details.diff.as_ref().unwrap();
    assert_eq!(diff.new_text, "fn a() {}\nfn b() -> u8 { 1 }\nfn c() {}\n");
}

#[test]
fn arguments_that_describe_no_change_say_what_to_send() {
    let h = Harness::new();
    h.write_file("a.txt", "x\n");
    let out = edit(&h, json!({ "path": "a.txt" }));
    assert!(text(&h, &out).contains("`kind` is required"), "{}", text(&h, &out));
    let out = edit(&h, json!({ "kind": "lines", "path": "a.txt", "changes": [{ "from": 1, "to": 1, "expect": ["x"], "text": "y" }] }));
    assert_eq!(kind(&out), "no_version");
    let out = edit(
        &h,
        json!({ "kind": "lines", "path": "a.txt", "version": version(&h, "a.txt"), "changes": [{ "from": 1, "to": 1, "text": "y" }] }),
    );
    assert_eq!(kind(&out), "no_expect");
    let out = edit(&h, json!({ "kind": "replace", "path": "nope.txt", "edits": [{ "old": "x", "new": "y" }] }));
    assert_eq!(kind(&out), "file_not_found");
    assert!(text(&h, &out).contains("write"));
}

#[test]
fn a_replacement_that_changes_nothing_succeeds_with_a_note() {
    let h = Harness::new();
    h.write_file("a.txt", "x\ny\n");
    let out = edit(&h, json!({ "kind": "replace", "path": "a.txt", "edits": [{ "old": "x", "new": "x" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(text(&h, &out), "Nothing changed: `old` and `new` are the same, so the file is as it was.");
    // Beside a real change: that one lands, the other is noted.
    let out = edit(&h, json!({ "path": "a.txt", "edits": [{ "old": "x", "new": "x" }, { "old": "y", "new": "z" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(text(&h, &out).ends_with("\nNote: one replacement had the same `old` and `new`, so it changed nothing."), "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "x\nz\n");
    // A change that leaves the file as it is: the same.
    let out = edit(
        &h,
        json!({ "kind": "lines", "path": "a.txt", "version": version(&h, "a.txt"), "changes": [{ "from": 1, "to": 1, "expect": ["x"], "text": "x" }] }),
    );
    assert!(!out.is_error && text(&h, &out).starts_with("Nothing changed: "), "{}", text(&h, &out));
}
