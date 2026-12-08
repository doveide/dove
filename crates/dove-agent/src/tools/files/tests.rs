use core::prelude::v1::test;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::tools::testing::Harness;

fn ok(h: &Harness, args: Json) -> String {
    let output = h.run(&FilesTool::default(), args);
    let text = h.text(&output);
    assert!(!output.is_error, "{text}");
    text
}

fn cursor_of(text: &str) -> Option<String> {
    let (_, rest) = text.lines().last()?.split_once("more: cursor \"")?;
    Some(rest.trim_end_matches('"').to_owned())
}

#[test]
fn matches_are_a_sorted_tree_with_folders_ending_in_a_slash() {
    let h = Harness::new();
    for path in ["b.rs", "a/z.rs", "a/b/c.rs", "a.rs", "src/main.rs", "readme.md"] {
        h.write_file(path, "");
    }
    assert_eq!(
        ok(&h, json!({ "patterns": ["*"] })),
        "a/\n  b/\n    c.rs\n  z.rs\na.rs\nb.rs\nreadme.md\nsrc/\n  main.rs\n\n6 files"
    );
    assert_eq!(ok(&h, json!({ "patterns": ["*.md"] })), "readme.md\n\n1 file");
}

#[test]
fn patterns_follow_gitignore_rules() {
    let h = Harness::new();
    for path in ["src/a.rs", "src/x/b.rs", "docs/guide.md", "docs/private.md", "docs/img/logo.png"] {
        h.write_file(path, "");
    }
    // A `/` anchors at the project root; `*` stays within one folder.
    assert_eq!(ok(&h, json!({ "patterns": ["src/*.rs"] })), "src/\n  a.rs\n\n1 file");
    assert_eq!(ok(&h, json!({ "patterns": ["src/**/*.rs"] })), "src/\n  a.rs\n  x/\n    b.rs\n\n2 files");
    // A folder pattern takes everything in it; `!` takes a match back.
    assert_eq!(
        ok(&h, json!({ "patterns": ["docs/", "!docs/private.md"] })),
        "docs/\n  guide.md\n  img/\n    logo.png\n\n2 files"
    );
    // Patterns stay project-relative when `paths` narrows the walk.
    assert_eq!(ok(&h, json!({ "patterns": ["*.rs"], "paths": ["src/x"] })), "src/\n  x/\n    b.rs\n\n1 file");
    assert_eq!(ok(&h, json!({ "patterns": "*.toml" })), "No files match *.toml in the project.");
    let missing = h.run(&FilesTool::default(), json!({}));
    assert!(missing.is_error && h.text(&missing).contains("`patterns` is required"));
}

#[test]
fn case_follows_the_platform() {
    let h = Harness::new();
    h.write_file("Src/Main.RS", "");
    h.write_file("a.rs", "");
    h.write_file("B.rs", "");
    let found = ok(&h, json!({ "patterns": ["src/*.rs"] }));
    let order = ok(&h, json!({ "patterns": ["/*.rs"] }));
    if dove_os::paths::CASE_INSENSITIVE {
        assert_eq!(found, "Src/\n  Main.RS\n\n1 file");
        assert_eq!(order, "a.rs\nB.rs\n\n2 files");
    } else {
        assert_eq!(found, "No files match src/*.rs in the project.");
        assert_eq!(order, "B.rs\na.rs\n\n2 files");
    }
}

#[test]
fn hidden_and_ignored_files_only_when_asked() {
    let h = Harness::new();
    h.write_file(".gitignore", "target/\n*.log\n");
    for path in ["src/a.rs", "target/x.rs", "app.log", ".envrc", ".config/a.rs", ".git/config"] {
        h.write_file(path, "");
    }
    assert_eq!(ok(&h, json!({ "patterns": ["*"] })), "src/\n  a.rs\n\n1 file");
    assert_eq!(
        ok(&h, json!({ "patterns": ["*"], "hidden": true })),
        ".config/\n  a.rs\n.envrc\n.gitignore\nsrc/\n  a.rs\n\n4 files"
    );
    assert_eq!(ok(&h, json!({ "patterns": ["*"], "ignored": true })), "app.log\nsrc/\n  a.rs\ntarget/\n  x.rs\n\n3 files");
}

#[test]
fn a_cursor_continues_the_listing_where_it_stopped() {
    let h = Harness::new();
    for path in ["a/1.txt", "a/2.txt", "a/3.txt", "b/4.txt", "c.txt"] {
        h.write_file(path, "");
    }
    let first = ok(&h, json!({ "patterns": ["*.txt"], "limit": 2 }));
    let cursor = cursor_of(&first).expect("a cursor");
    assert_eq!(first, format!("a/\n  1.txt\n  2.txt\n\n5 files · showing 1–2 · more: cursor \"{cursor}\""));
    // The next page names the folder it starts in again.
    let second = ok(&h, json!({ "patterns": ["*.txt"], "limit": 2, "cursor": cursor }));
    let cursor = cursor_of(&second).expect("a cursor");
    assert_eq!(second, format!("a/\n  3.txt\nb/\n  4.txt\n\n5 files · showing 3–4 · more: cursor \"{cursor}\""));
    assert_eq!(ok(&h, json!({ "patterns": ["*.txt"], "limit": 2, "cursor": cursor })), "c.txt\n\n5 files · showing 5–5");

    let other = h.run(&FilesTool::default(), json!({ "patterns": ["*.md"], "cursor": cursor_of(&first).unwrap() }));
    assert!(other.is_error && h.text(&other).contains("different `files` call"));
}

#[test]
fn a_walk_out_of_time_says_the_listing_is_partial() {
    let h = Harness::new();
    h.write_file("a.txt", "");
    let output = h.run(&FilesTool::with_budget(Duration::ZERO), json!({ "patterns": ["*"] }));
    let text = h.text(&output);
    assert!(!output.is_error, "{text}");
    assert!(
        text.contains("Partial listing: the walk stopped after 0 s") && text.contains("Narrow `paths` to the folders that matter."),
        "{text}"
    );
}
