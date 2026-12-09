use core::prelude::v1::test;
use std::time::Duration;

use serde_json::json;

use super::*;
use crate::tools::testing::Harness;

fn ok(h: &Harness, args: Json) -> String {
    let output = h.run(&SearchTool::default(), args);
    let text = h.text(&output);
    assert!(!output.is_error, "{text}");
    text
}

fn failed(h: &Harness, args: Json) -> String {
    let output = h.run(&SearchTool::default(), args);
    let text = h.text(&output);
    assert!(output.is_error, "{text}");
    text
}

/// The files a result lists, in order.
fn files_of(text: &str) -> Vec<&str> {
    text.lines().filter_map(|line| line.split_once(" — ").map(|(path, _)| path)).collect()
}

/// The line numbers of the match rows.
fn match_rows(text: &str) -> Vec<u32> {
    text.lines()
        .filter_map(|line| line.trim_start().split_once(" |").or_else(|| line.trim_start().strip_suffix(" |").map(|n| (n, ""))))
        .filter_map(|(number, _)| number.parse().ok())
        .collect()
}

/// The page's cursor, from its footer.
fn cursor_of(text: &str) -> Option<String> {
    let footer = text.lines().last()?;
    let (_, rest) = footer.split_once("more: cursor \"")?;
    Some(rest.trim_end_matches('"').to_owned())
}

/// Everything but the footer and the blank line before it.
fn body_of(text: &str) -> &str {
    text.rsplit_once("\n\n").map_or(text, |(body, _)| body)
}

#[test]
fn the_query_is_literal_text_unless_regex_is_set() {
    let h = Harness::new();
    h.write_file("a.txt", "call(x)\ncallxx\n");
    assert_eq!(ok(&h, json!({ "query": "call(x)" })), "a.txt — 1 match\n   1 | call(x)\n\n1 match in 1 file");
    assert_eq!(ok(&h, json!({ "query": "call(x)", "regex": true })), "a.txt — 1 match\n   2 | callxx\n\n1 match in 1 file");
    assert_eq!(ok(&h, json!({ "query": "l+" })), "No matches for \"l+\" in the project.");
}

#[test]
fn case_is_ignored_until_the_query_has_a_capital() {
    let h = Harness::new();
    h.write_file("a.txt", "Hello\nhello\nHELLO\n");
    assert_eq!(match_rows(&ok(&h, json!({ "query": "hello" }))), [1, 2, 3]);
    assert_eq!(match_rows(&ok(&h, json!({ "query": "Hello" }))), [1]);
    assert_eq!(match_rows(&ok(&h, json!({ "query": "hello", "case": "exact" }))), [2]);
    assert_eq!(match_rows(&ok(&h, json!({ "query": "Hello", "case": "ignore" }))), [1, 2, 3]);
    // In a regex, escapes such as `\B` and `\S` are not capitals; a class's letters are.
    assert_eq!(match_rows(&ok(&h, json!({ "query": r"\Bello\S*", "regex": true }))), [1, 2, 3]);
    assert_eq!(match_rows(&ok(&h, json!({ "query": "[H]ello", "regex": true }))), [1]);
    assert!(failed(&h, json!({ "query": "hello", "case": "loud" })).contains("\"smart\", \"exact\" or \"ignore\""));
}

#[test]
fn include_and_exclude_take_project_globs() {
    let h = Harness::new();
    for path in ["top.rs", "src/a.rs", "src/gen/b.rs", "docs/c.md"] {
        h.write_file(path, "needle\n");
    }
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle" }))), ["docs/c.md", "src/a.rs", "src/gen/b.rs", "top.rs"]);
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle", "include": ["*.rs"] }))), ["src/a.rs", "src/gen/b.rs", "top.rs"]);
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle", "include": "src/" }))), ["src/a.rs", "src/gen/b.rs"]);
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle", "exclude": ["gen/"] }))), ["docs/c.md", "src/a.rs", "top.rs"]);
    assert_eq!(
        files_of(&ok(&h, json!({ "query": "needle", "include": ["*.rs"], "exclude": ["src/gen/**"] }))),
        ["src/a.rs", "top.rs"]
    );
    // `/` in a pattern anchors it at the project root.
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle", "include": ["gen/*.rs"] }))), Vec::<&str>::new());
    assert_eq!(files_of(&ok(&h, json!({ "query": "needle", "paths": ["src"], "exclude": ["b.rs"] }))), ["src/a.rs"]);
}

#[test]
fn context_rows_use_a_colon_and_gaps_a_dotted_bar() {
    let h = Harness::new();
    h.write_file("a.txt", "one\ntwo\nneedle\n\nfive\nsix\nseven\nneedle again\nnine\n");
    assert_eq!(
        ok(&h, json!({ "query": "needle", "around": 1 })),
        "a.txt — 2 matches\n   2 : two\n   3 | needle\n   4 :\n   … ┆\n   7 : seven\n   8 | needle again\n   9 : nine\n\n2 matches in 1 file"
    );
    // Windows that touch become one run.
    let joined = ok(&h, json!({ "query": "needle", "around": 2 }));
    assert!(!joined.contains('┆') && joined.contains("   1 : one\n") && joined.contains("   9 : nine\n"), "{joined}");
    // An empty matching line has no trailing space; `around` stops at 10.
    assert_eq!(ok(&h, json!({ "query": "^$", "regex": true })), "a.txt — 1 match\n   4 |\n\n1 match in 1 file");
    let wide = ok(&h, json!({ "query": "five", "around": 99 }));
    assert!(wide.contains("   1 : one\n") && wide.contains("   9 : nine\n"), "{wide}");
}

#[test]
fn widths_grow_with_the_largest_line_number() {
    let h = Harness::new();
    let mut text: String = (1..=12_345).map(|n| format!("line {n}\n")).collect();
    text.push_str("needle\n");
    h.write_file("long.txt", &text);
    assert_eq!(ok(&h, json!({ "query": "needle" })), "long.txt — 1 match\n12346 | needle\n\n1 match in 1 file");
}

#[test]
fn a_cursor_resumes_exactly_where_the_page_stopped() {
    let h = Harness::new();
    h.write_file("a.txt", "x1\nx2\n");
    h.write_file("b.txt", "x1\nx2\nx3\n");
    h.write_file("c.txt", "x1\nx2\n");
    let whole = ok(&h, json!({ "query": "x" }));
    assert!(whole.ends_with("\n\n7 matches in 3 files"), "{whole}");

    // Pages end between files: b's three don't fit beside a's two.
    let first = ok(&h, json!({ "query": "x", "limit": 4 }));
    let cursor = cursor_of(&first).expect("a cursor");
    assert!(first.ends_with(&format!("\n\n7 matches in 3 files · showing 1–2 · more: cursor \"{cursor}\"")), "{first}");
    let second = ok(&h, json!({ "query": "x", "limit": 4, "cursor": cursor }));
    assert!(second.contains("· showing 3–5 ·"), "{second}");
    let third = ok(&h, json!({ "query": "x", "limit": 4, "cursor": cursor_of(&second).unwrap() }));
    assert!(third.ends_with("\n\n7 matches in 3 files · showing 6–7"), "{third}");
    assert_eq!(cursor_of(&third), None);
    assert_eq!([body_of(&first), body_of(&second), body_of(&third)].join("\n\n"), body_of(&whole));

    // A file bigger than a page goes on over several, resuming at its next match.
    let h = Harness::new();
    h.write_file("big.txt", "x1\nx2\nx3\nx4\nx5\nx6\nx7\n");
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut args = json!({ "query": "x", "limit": 3 });
        if let Some(cursor) = &cursor {
            args["cursor"] = json!(cursor);
        }
        let page = ok(&h, args);
        cursor = cursor_of(&page);
        pages.push(page);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(pages.len(), 3);
    assert!(pages[0].starts_with("big.txt — 7 matches · showing 1–3\n"), "{}", pages[0]);
    assert!(pages[2].starts_with("big.txt — 7 matches · showing 7–7\n   7 | x7"), "{}", pages[2]);
    assert_eq!(pages.iter().flat_map(|page| match_rows(page)).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7]);

    // A cursor only continues its own search.
    let other = failed(&h, json!({ "query": "y", "cursor": cursor_of(&pages[0]).unwrap() }));
    assert!(other.contains("different `search` call"), "{other}");
    assert!(failed(&h, json!({ "query": "x", "cursor": "not-a-cursor" })).contains("not one `search` returned"));
}

#[test]
fn binary_files_with_matches_are_listed_not_shown() {
    let h = Harness::new();
    h.write_bytes("bin.dat", b"abc needle\0def\nneedle\n");
    h.write_file("text.txt", "needle\n");
    assert_eq!(
        ok(&h, json!({ "query": "needle" })),
        "bin.dat — binary, 2 matches (not shown)\n\ntext.txt — 1 match\n   1 | needle\n\n1 match in 1 file · 1 binary file"
    );
}

#[test]
fn an_invalid_regex_names_the_spot_and_the_literal_way_out() {
    let h = Harness::new();
    h.write_file("a.txt", "a(b\n");
    assert_eq!(
        failed(&h, json!({ "query": "a(b", "regex": true })),
        "`query` is not a valid regex: unclosed group, at character 2.\n  a(b\n   ^\nTo search for this text as written, use `regex: false` (the default)."
    );
    assert_eq!(match_rows(&ok(&h, json!({ "query": "a(b" }))), [1]);
}

#[test]
fn a_walk_out_of_time_says_the_results_are_partial() {
    let h = Harness::new();
    h.write_file("a.txt", "needle\n");
    let output = h.run(&SearchTool::with_budget(Duration::ZERO), json!({ "query": "needle" }));
    let text = h.text(&output);
    assert!(!output.is_error, "{text}");
    assert!(text.contains("Partial results: the search stopped after 0 s") && text.contains("Narrow `paths` or `include`"), "{text}");
}

#[test]
fn long_lines_are_cut_around_the_match() {
    let h = Harness::new();
    h.write_file("min.js", &format!("{}needle{}\n", "a".repeat(3000), "b".repeat(3000)));
    let text = ok(&h, json!({ "query": "needle" }));
    let row = text.lines().nth(1).unwrap();
    let shown = row.split_once(" | ").unwrap().1;
    assert!(shown.starts_with('…') && shown.ends_with('…') && shown.contains("needle"), "{row}");
    assert!(shown.len() <= MAX_ROW_BYTES + 2 * '…'.len_utf8(), "{}", shown.len());
}

#[test]
fn missing_paths_are_named() {
    let h = Harness::new();
    h.write_file("src/a.txt", "needle\n");
    let text = ok(&h, json!({ "query": "needle", "paths": ["src", "nope"] }));
    assert!(text.contains("\nNot found: nope.\n"), "{text}");
    assert!(failed(&h, json!({ "query": "needle", "paths": ["nope"] })).contains("nope not found"));
    assert!(failed(&h, json!({ "query": "" })).contains("`query` is required"));
}

#[test]
fn never_send_files_named_as_places_to_look_are_skipped() {
    let h = Harness::new();
    h.write_file(".env", "TOKEN=needle\n");
    h.write_file("secrets/key.txt", "KEY=needle\n");
    h.write_file("a.txt", "needle\n");
    for paths in [json!([".env"]), json!(["secrets"]), json!(["secrets/key.txt"]), json!([".env", "a.txt"])] {
        let text = ok(&h, json!({ "query": "needle", "paths": paths }));
        assert!(!text.contains("TOKEN") && !text.contains("KEY"), "{paths}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_never_send_file_is_skipped() {
    let h = Harness::new();
    let outside = crate::session::testing::TempDir::new();
    outside.write(".env", "TOKEN=needle\n");
    h.write_file("a.txt", "needle\n");
    std::os::unix::fs::symlink(outside.path().join(".env"), h.path("notes.txt")).unwrap();
    let text = ok(&h, json!({ "query": "needle" }));
    assert!(!text.contains("TOKEN"), "{text}");
    let text = ok(&h, json!({ "query": "needle", "paths": ["notes.txt"] }));
    assert!(!text.contains("TOKEN"), "{text}");
}
