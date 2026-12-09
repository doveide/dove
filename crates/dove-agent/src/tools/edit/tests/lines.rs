use core::prelude::v1::test;

use serde_json::json;

use super::{edit, kind, read, text, version};
use crate::tools::testing::Harness;

fn numbered(n: usize) -> String {
    (1..=n).map(|line| format!("line {line}\n")).collect()
}

#[test]
fn numbered_lines_are_replaced_inserted_and_deleted_together() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(6));
    let v = read(&h, "a.txt");
    let out = edit(
        &h,
        json!({ "kind": "lines", "path": "a.txt", "version": v, "changes": [
            { "from": 2, "to": 3, "expect": ["line 2", "line 3"], "text": "two and three" },
            { "from": 5, "to": 4, "text": "before five\n" },
            { "from": 6, "to": 6, "expect": ["line 6"], "text": "" }
        ] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "line 1\ntwo and three\nline 4\nbefore five\nline 5\n");
    assert!(text(&h, &out).contains(&version(&h, "a.txt")));
}

#[test]
fn expect_that_misses_the_file_is_refused_with_the_current_lines() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(6));
    let v = read(&h, "a.txt");
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": v, "changes": [{ "from": 3, "to": 4, "expect": ["line 4", "line 5"], "text": "x" }] }),
    );
    assert_eq!(kind(&out), "expect_mismatch");
    let message = text(&h, &out);
    assert!(message.contains("line 3 is \"line 3\", not \"line 4\" (that text is on line 4 now)"), "{message}");
    assert!(message.contains("   3 | line 3\n   4 | line 4"), "{message}");
    assert!(message.contains(&format!("version \"{v}\"")), "{message}");
    assert_eq!(h.read_file("a.txt"), numbered(6));
}

#[test]
fn expect_with_more_lines_than_the_range_is_refused_with_the_lines_there() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(6));
    let v = read(&h, "a.txt");
    // Two lines for the one-line range 3–3: an off-by-one `to`.
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": v, "changes": [{ "from": 3, "to": 3, "expect": ["line 3", "line 4"], "text": "x" }] }),
    );
    assert_eq!(kind(&out), "expect_mismatch");
    let message = text(&h, &out);
    assert!(message.contains("line 3: `expect` has two different lines but the range is one line (did you mean `to`: 4?)."), "{message}");
    assert!(message.contains("   2 | line 2\n   3 | line 3\n   4 | line 4\n   5 | line 5"), "{message}");
    // Both lines in one entry.
    let out =
        edit(&h, json!({ "path": "a.txt", "version": v, "changes": [{ "from": 3, "to": 3, "expect": ["line 3\nline 4"], "text": "x" }] }));
    let message = text(&h, &out);
    assert!(message.contains("line 3: `expect[0]` holds 2 lines, but `expect` is [first line, last line]"), "{message}");
    assert_eq!(h.read_file("a.txt"), numbered(6));
    // The same line twice is the one line.
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": v, "changes": [{ "from": 3, "to": 3, "expect": ["line 3", "line 3"], "text": "three" }] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
}

#[test]
fn a_change_that_misses_refuses_the_call_and_names_the_ones_that_would_apply() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(6));
    let v = read(&h, "a.txt");
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": v, "changes": [
        { "from": 2, "to": 2, "expect": ["line 2"], "text": "two\nmore" },
        { "from": 5, "to": 5, "expect": ["wrong"], "text": "x" }
    ] }),
    );
    assert_eq!(kind(&out), "expect_mismatch");
    assert_eq!(h.read_file("a.txt"), numbered(6));
    let message = text(&h, &out);
    assert!(
        message.starts_with(
            "Nothing was written. changes[0] (line 2) would apply to a.txt; send it again unchanged, with these corrected:\n\na.txt doesn't hold the lines this edit expects."
        ),
        "{message}"
    );
    assert!(message.contains("changes[1]: ") && message.contains("not \"wrong\""), "{message}");
    assert!(message.contains("   4 | line 4\n   5 | line 5\n   6 | line 6"), "{message}");
    assert!(message.contains(&format!("Send the change again with version \"{v}\"")), "{message}");
}

#[test]
fn expect_ignores_trailing_spaces() {
    let h = Harness::new();
    h.write_file("a.txt", "a  \nb\n");
    let v = read(&h, "a.txt");
    let out = edit(&h, json!({ "path": "a.txt", "version": v, "changes": [{ "from": 1, "to": 1, "expect": ["a"], "text": "A" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "A\nb\n");
}

#[test]
fn a_change_based_on_an_older_version_lands_when_its_lines_are_unchanged() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(10));
    let old = read(&h, "a.txt");
    // Someone else changes line 9.
    h.write_file("a.txt", &numbered(10).replace("line 9\n", "line nine\n"));
    let out =
        edit(&h, json!({ "path": "a.txt", "version": old, "changes": [{ "from": 2, "to": 2, "expect": ["line 2"], "text": "line two" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(text(&h, &out).contains("Applied to a newer version"), "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), numbered(10).replace("line 9\n", "line nine\n").replace("line 2\n", "line two\n"));
}

#[test]
fn a_change_based_on_an_older_version_is_refused_when_its_lines_changed() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(10));
    let old = read(&h, "a.txt");
    // The middle of the range changes; first and last stay.
    let changed = numbered(10).replace("line 4\n", "line four\n");
    h.write_file("a.txt", &changed);
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": old, "changes": [{ "from": 3, "to": 5, "expect": ["line 3", "line 5"], "text": "merged" }] }),
    );
    assert_eq!(kind(&out), "stale_version");
    let current = version(&h, "a.txt");
    let message = text(&h, &out);
    assert!(message.contains(&format!("changed since {old} (it is {current} now)")), "{message}");
    assert!(message.contains("line 4 changed since the version you read") && message.contains("   4 | line four"), "{message}");
    assert_eq!(h.read_file("a.txt"), changed);
    // The retry with what the refusal showed lands.
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": current, "changes": [{ "from": 3, "to": 5, "expect": ["line 3", "line 5"], "text": "merged" }] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "line 1\nline 2\nmerged\nline 6\nline 7\nline 8\nline 9\nline 10\n");
}

#[test]
fn shifted_lines_in_a_newer_version_are_refused_with_where_the_text_went() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(5));
    let old = read(&h, "a.txt");
    h.write_file("a.txt", &format!("new first\n{}", numbered(5)));
    let out =
        edit(&h, json!({ "path": "a.txt", "version": old, "changes": [{ "from": 3, "to": 3, "expect": ["line 3"], "text": "three" }] }));
    assert_eq!(kind(&out), "stale_version");
    assert!(text(&h, &out).contains("(that text is on line 4 now)"), "{}", text(&h, &out));
}

#[test]
fn an_unknown_older_version_is_checked_by_expect_alone() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(4));
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": "v000000", "changes": [{ "from": 2, "to": 2, "expect": ["line 2"], "text": "two" }] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(text(&h, &out).contains("still hold what `expect` says"), "{}", text(&h, &out));
}

#[test]
fn overlapping_changes_and_ranges_past_the_end_are_refused() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(5));
    let v = read(&h, "a.txt");
    let out = edit(
        &h,
        json!({ "path": "a.txt", "version": v, "changes": [
        { "from": 1, "to": 3, "expect": ["line 1", "line 3"], "text": "a" },
        { "from": 3, "to": 4, "expect": ["line 3", "line 4"], "text": "b" }
    ] }),
    );
    assert_eq!(kind(&out), "overlap");
    let out =
        edit(&h, json!({ "path": "a.txt", "version": v, "changes": [{ "from": 5, "to": 9, "expect": ["line 5", "x"], "text": "a" }] }));
    assert!(text(&h, &out).contains("past the end: the file has 5 lines"), "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), numbered(5));
}

#[test]
fn appending_at_the_end_of_a_file() {
    let h = Harness::new();
    h.write_file("a.txt", "a\nb\n");
    let v = read(&h, "a.txt");
    let out = edit(&h, json!({ "path": "a.txt", "version": v, "changes": [{ "from": 3, "to": 2, "expect": ["b"], "text": "c\nd" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "a\nb\nc\nd\n");
}
