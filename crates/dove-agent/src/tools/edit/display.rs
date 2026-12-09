//! What an edit call says about itself, from its arguments alone, without
//! reading or running anything: the paths it touches, the text it brings
//! in (guards match on that), and a card for reopened chats.
//!
//! Calls stored by earlier versions of dove (a patch in `input` with
//! `[path#TAG]` sections, or `old_string`/`new_string` pairs) are parsed
//! here for display only: dove no longer runs them.

use dove_agent_model::{EditCard, EditCardFile, EditHunk, ToolCard};
use dove_llm::Json;

use super::{
    args::{self, BlockOp, Kind},
    udiff::{self, HunkLine},
};
use crate::tools::{numbered, util};

/// Every path the call would create, change, delete or move (both ends of a
/// move), as written; empty when the arguments say none.
pub fn touched_paths(arguments: &Json) -> Vec<String> {
    let mut out = Vec::new();
    for file in files(arguments) {
        for path in std::iter::once(file.path).chain(file.also) {
            if !path.is_empty() && !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

/// The text the call would bring into each file: new text of replacements,
/// line changes and blocks, the `+` lines of diffs.
pub fn introduced_text(arguments: &Json) -> Vec<(String, String)> {
    files(arguments)
        .into_iter()
        .filter_map(|file| {
            let added: Vec<String> = file.hunks.iter().flat_map(|hunk| hunk.added.iter().cloned()).collect();
            (!added.is_empty()).then(|| (file.path, added.join("\n")))
        })
        .collect()
}

/// The text the call says it takes out of each file (`old` of
/// replacements, `expect` lines, a diff's `-` lines), where it says any.
pub fn replaced_text(arguments: &Json) -> Vec<(String, String)> {
    files(arguments)
        .into_iter()
        .filter_map(|file| {
            let removed: Vec<String> = file.hunks.iter().flat_map(|hunk| hunk.removed.iter().cloned()).collect();
            (!removed.is_empty()).then(|| (file.path, removed.join("\n")))
        })
        .collect()
}

/// A card showing what the call changes, for a chat reopened from storage.
pub fn card_from_args(arguments: &Json) -> Option<ToolCard> {
    let legacy = is_legacy(arguments);
    let files: Vec<EditCardFile> = files(arguments)
        .into_iter()
        .map(|file| EditCardFile {
            path: file.path,
            action: file.action,
            hunks: file.hunks.into_iter().map(|hunk| EditHunk { removed: hunk.removed, added: hunk.added }).collect(),
        })
        .collect();
    (!files.is_empty()).then_some(ToolCard::Edit(EditCard { files, legacy }))
}

struct Hunk {
    removed: Vec<String>,
    added: Vec<String>,
}

struct File {
    path: String,
    /// Other paths it touches (a move's target).
    also: Vec<String>,
    action: String,
    hunks: Vec<Hunk>,
}

fn lines(text: &str) -> Vec<String> {
    util::split_lines(&util::normalize_to_lf(text)).into_iter().map(str::to_owned).collect()
}

fn is_legacy(arguments: &Json) -> bool {
    ["input", "old_string", "new_string", "oldText", "newText", "old_str", "new_str"].iter().any(|key| arguments.get(*key).is_some())
        || arguments
            .get("edits")
            .and_then(Json::as_array)
            .is_some_and(|edits| edits.iter().any(|edit| edit.get("old_string").is_some() || edit.get("new_string").is_some()))
}

fn files(arguments: &Json) -> Vec<File> {
    if is_legacy(arguments) {
        return legacy(arguments);
    }
    match args::parse(arguments) {
        Ok(entries) => entries.iter().flat_map(entry_files).collect(),
        // A refused call still names its paths.
        Err(_) => {
            let list = match arguments.get("files").and_then(Json::as_array) {
                Some(list) => list.iter().collect(),
                None => vec![arguments],
            };
            list.into_iter()
                .filter_map(|value| util::str_arg(value, "path"))
                .map(|path| File { path: path.to_owned(), also: Vec::new(), action: "edit".into(), hunks: Vec::new() })
                .collect()
        }
    }
}

fn entry_files(entry: &args::Entry) -> Vec<File> {
    let path = entry.path.clone().unwrap_or_default();
    let one = |action: String, hunks: Vec<Hunk>| vec![File { path: path.clone(), also: Vec::new(), action, hunks }];
    match &entry.kind {
        Kind::Replace(pairs) => {
            one("replace".into(), pairs.iter().map(|pair| Hunk { removed: lines(&pair.old), added: lines(&pair.new) }).collect())
        }
        Kind::Lines { changes, .. } => {
            let spans: Vec<String> =
                changes
                    .iter()
                    .map(|change| {
                        if change.to < change.from { format!("insert at {}", change.from) } else { numbered::span(change.from, change.to) }
                    })
                    .collect();
            let hunks = changes
                .iter()
                .map(|change| {
                    let mut removed = Vec::new();
                    if change.to >= change.from {
                        removed.extend(change.expect.first().cloned());
                        if change.to > change.from + 1 {
                            removed.push("…".into());
                        }
                        if change.to > change.from {
                            removed.extend(change.expect.get(1).cloned());
                        }
                    }
                    Hunk { removed, added: lines(&change.text) }
                })
                .collect();
            one(format!("lines {}", spans.join(", ")), hunks)
        }
        Kind::Block { symbol, op, text, .. } => {
            let added = if *op == BlockOp::Delete { Vec::new() } else { lines(text) };
            one(format!("block {symbol}: {}", op.word()), vec![Hunk { removed: Vec::new(), added }])
        }
        Kind::Delete => one("delete".into(), Vec::new()),
        Kind::Move { to } => vec![File { path: path.clone(), also: vec![to.clone()], action: format!("move → {to}"), hunks: Vec::new() }],
        Kind::Diff(text) => match udiff::parse(text, entry.path.as_deref()) {
            Ok(files) => files.into_iter().map(diff_file).collect(),
            Err(_) => one("diff".into(), Vec::new()),
        },
    }
}

fn diff_file(file: udiff::DiffFile) -> File {
    let (path, also, action) = match (&file.old_path, &file.new_path) {
        (None, Some(new)) => (new.clone(), Vec::new(), "create".to_owned()),
        (Some(old), None) => (old.clone(), Vec::new(), "delete".to_owned()),
        (Some(old), Some(new)) if old != new => (old.clone(), vec![new.clone()], format!("diff, move → {new}")),
        (Some(old), _) => (old.clone(), Vec::new(), "diff".to_owned()),
        (None, None) => (String::new(), Vec::new(), "diff".to_owned()),
    };
    let hunks = file
        .hunks
        .iter()
        .map(|hunk| {
            let mut out = Hunk { removed: Vec::new(), added: Vec::new() };
            for line in &hunk.lines {
                match line {
                    HunkLine::Removed(text) => out.removed.push(text.clone()),
                    HunkLine::Added(text) => out.added.push(text.clone()),
                    HunkLine::Context(_) => {}
                }
            }
            out
        })
        .collect();
    File { path, also, action, hunks }
}

// ------------------------------------------------------------------ legacy

/// `[path#TAG]` or `[path]` opening a section of a stored patch.
fn legacy_header(line: &str) -> Option<&str> {
    let inner = line.trim().strip_prefix('[')?.strip_suffix(']')?.trim();
    match inner.rsplit_once('#') {
        Some((path, tag)) if !path.trim().is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric()) => Some(path.trim()),
        Some(_) => None,
        None => (!inner.is_empty() && (!inner.contains(' ') || inner.contains(['/', '\\', '.']))).then_some(inner),
    }
}

/// A stored `path` argument, without a `[…#TAG]` wrapper.
fn legacy_path(raw: &str) -> String {
    legacy_header(raw).unwrap_or(raw).trim().to_owned()
}

fn legacy(arguments: &Json) -> Vec<File> {
    let path = util::str_arg(arguments, "path").map(legacy_path).unwrap_or_default();
    let mut out = Vec::new();
    for (old, new) in [("old_string", "new_string"), ("oldText", "newText"), ("old_str", "new_str")] {
        if arguments.get(old).is_some() || arguments.get(new).is_some() {
            let text = |key| util::str_arg(arguments, key).map(lines).unwrap_or_default();
            out.push(File {
                path: path.clone(),
                also: Vec::new(),
                action: "replace".into(),
                hunks: vec![Hunk { removed: text(old), added: text(new) }],
            });
        }
    }
    if let Some(edits) = arguments.get("edits").and_then(Json::as_array) {
        let hunks: Vec<Hunk> = edits
            .iter()
            .map(|edit| {
                let text = |key| util::str_arg(edit, key).map(lines).unwrap_or_default();
                Hunk { removed: text("old_string"), added: text("new_string") }
            })
            .collect();
        out.push(File { path: path.clone(), also: Vec::new(), action: "replace".into(), hunks });
    }
    if let Some(input) = util::str_arg(arguments, "input") {
        out.extend(legacy_patch(input));
    }
    out
}

/// The sections of a stored patch: `[path#TAG]` headers with operation
/// lines (`REPLACE 12-14`, `MOVE TO x`, …) and `+` body lines, or unified
/// diff headers with their hunks.
fn legacy_patch(input: &str) -> Vec<File> {
    let lines: Vec<&str> = input.lines().collect();
    let mut files: Vec<File> = Vec::new();
    let mut diff = false;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at].trim_end_matches('\r');
        if let Some(path) = legacy_header(line) {
            files.push(File { path: path.to_owned(), also: Vec::new(), action: String::new(), hunks: Vec::new() });
            diff = false;
        } else if let (Some(old), Some(new)) = (line.strip_prefix("--- "), lines.get(at + 1).and_then(|next| next.strip_prefix("+++ "))) {
            let clean = |raw: &str, side: &str| {
                let raw = raw.split('\t').next().unwrap_or(raw).trim();
                (raw != "/dev/null").then(|| raw.strip_prefix(side).unwrap_or(raw).to_owned())
            };
            let (old, new) = (clean(old, "a/"), clean(new, "b/"));
            let path = old.clone().or_else(|| new.clone()).unwrap_or_default();
            let also = new.filter(|new| Some(new) != old.as_ref()).into_iter().collect();
            files.push(File { path, also, action: "diff".into(), hunks: Vec::new() });
            diff = true;
            at += 2;
            continue;
        } else if let Some(file) = files.last_mut() {
            let trimmed = line.trim();
            if diff {
                if line.starts_with("@@") {
                    file.hunks.push(Hunk { removed: Vec::new(), added: Vec::new() });
                } else if let Some(hunk) = file.hunks.last_mut() {
                    if let Some(text) = line.strip_prefix('+') {
                        hunk.added.push(text.to_owned());
                    } else if let Some(text) = line.strip_prefix('-') {
                        hunk.removed.push(text.to_owned());
                    }
                }
            } else if let Some(text) = line.strip_prefix('+') {
                if file.hunks.is_empty() {
                    file.hunks.push(Hunk { removed: Vec::new(), added: Vec::new() });
                }
                file.hunks.last_mut().expect("a hunk").added.push(text.to_owned());
            } else if !trimmed.is_empty() {
                if let Some(dest) = trimmed.strip_prefix("MOVE TO ") {
                    file.also.push(dest.trim().to_owned());
                }
                if !file.action.is_empty() {
                    file.action.push_str(", ");
                }
                file.action.push_str(trimmed);
                file.hunks.push(Hunk { removed: Vec::new(), added: Vec::new() });
            }
        }
        at += 1;
    }
    for file in &mut files {
        file.hunks.retain(|hunk| !hunk.removed.is_empty() || !hunk.added.is_empty());
        if file.action.is_empty() {
            file.action = "patch".into();
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn touched_paths_cover_every_format_without_reading_files() {
        assert_eq!(touched_paths(&json!({ "kind": "replace", "path": "src/a.rs", "edits": [{ "old": "a", "new": "b" }] })), ["src/a.rs"]);
        assert_eq!(
            touched_paths(&json!({ "files": [
                { "kind": "lines", "path": "a.rs", "version": "v000000", "changes": [{ "from": 1, "to": 1, "expect": ["x"], "text": "y" }] },
                { "kind": "file", "path": "old.rs", "op": "move", "to": "new.rs" },
                { "kind": "diff", "diff": "--- a/d.rs\n+++ b/d.rs\n@@ -1 +1 @@\n-x\n+y\n" }
            ] })),
            ["a.rs", "old.rs", "new.rs", "d.rs"]
        );
        let patch = "[src/a.rs#K3F9Q]\nREPLACE 1\n+x\n[docs/my notes.md#ABCDE]\nMOVE TO docs/moved.md\n--- a/old.txt\n+++ b/new.txt\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(touched_paths(&json!({ "input": patch })), ["src/a.rs", "docs/my notes.md", "docs/moved.md", "old.txt", "new.txt"]);
        assert_eq!(touched_paths(&json!({ "path": "[src/lib.rs#ABCDE]", "old_string": "a", "new_string": "b" })), ["src/lib.rs"]);
        assert!(touched_paths(&json!({ "input": "no header here" })).is_empty());
        assert!(touched_paths(&json!({})).is_empty());
    }

    #[test]
    fn introduced_text_is_what_each_format_adds() {
        let args = json!({ "files": [
            { "path": "a.rs", "edits": [{ "old": "x", "new": "x.unwrap()" }] },
            { "path": "b.rs", "version": "v000000", "changes": [{ "from": 2, "to": 1, "text": "let y = 2;" }] },
            { "path": "c.rs", "version": "v000000", "symbol": "f", "op": "replace", "text": "fn f() {}" },
            { "diff": "--- a/d.rs\n+++ b/d.rs\n@@ -1,2 +1,2 @@\n keep\n-old\n+new\n" }
        ] });
        assert_eq!(
            introduced_text(&args),
            [
                ("a.rs".to_owned(), "x.unwrap()".to_owned()),
                ("b.rs".into(), "let y = 2;".into()),
                ("c.rs".into(), "fn f() {}".into()),
                ("d.rs".into(), "new".into())
            ]
        );
        let stored = json!({ "input": "[x.rs#ABCDE]\nINSERT AFTER 3\n+Box::leak(b)\n" });
        assert_eq!(introduced_text(&stored), [("x.rs".to_owned(), "Box::leak(b)".to_owned())]);
        let stored =
            json!({ "path": "y.rs", "edits": [{ "old_string": "a", "new_string": "b1" }, { "old_string": "c", "new_string": "b2" }] });
        assert_eq!(introduced_text(&stored), [("y.rs".to_owned(), "b1\nb2".to_owned())]);
    }

    #[test]
    fn cards_show_new_calls_and_stored_ones() {
        let Some(ToolCard::Edit(card)) =
            card_from_args(&json!({ "kind": "replace", "path": "a.py", "edits": [{ "old": "x = 1", "new": "x = 2" }] }))
        else {
            panic!("a card")
        };
        assert!(!card.legacy);
        assert_eq!(card.files[0].action, "replace");
        assert_eq!(card.files[0].hunks[0].removed, ["x = 1"]);
        assert_eq!(card.files[0].hunks[0].added, ["x = 2"]);

        let Some(ToolCard::Edit(card)) = card_from_args(&json!({ "input": "[src/a.rs#K3F9Q]\nREPLACE 2\n+    let total = items.len();" }))
        else {
            panic!("a card")
        };
        assert!(card.legacy);
        assert_eq!(card.files[0].path, "src/a.rs");
        assert_eq!(card.files[0].action, "REPLACE 2");
        assert_eq!(card.files[0].hunks[0].added, ["    let total = items.len();"]);

        let Some(ToolCard::Edit(card)) = card_from_args(&json!({ "path": "b.rs", "old_string": "a", "new_string": "b" })) else {
            panic!("a card")
        };
        assert!(card.legacy);
        assert_eq!(card.files[0].hunks[0].removed, ["a"]);
        assert!(card_from_args(&json!({})).is_none());
    }
}
