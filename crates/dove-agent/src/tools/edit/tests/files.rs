use core::prelude::v1::test;

use serde_json::json;

use super::{edit, kind, read, text};
use crate::tools::{edit::fail_writes_to, testing::Harness};

#[test]
fn a_diff_lands_by_its_context_whatever_its_numbers_say() {
    let h = Harness::new();
    h.write_file("app.py", "import os\n\ndef load(path):\n    return open(path)\n");
    let diff = "--- a/app.py\n+++ b/app.py\n@@ -40,2 +40,2 @@\n def load(path):\n-    return open(path)\n+    return open(path, encoding='utf-8')\n";
    let out = edit(&h, json!({ "kind": "diff", "diff": diff }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("app.py"), "import os\n\ndef load(path):\n    return open(path, encoding='utf-8')\n");
}

#[test]
fn diff_context_tolerates_whitespace_and_a_bare_path() {
    let h = Harness::new();
    h.write_file("a.txt", "alpha\n  beta  \ngamma\n");
    let out = edit(&h, json!({ "path": "a.txt", "diff": "@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA\n gamma\n" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "alpha\nBETA\ngamma\n");
    assert!(text(&h, &out).contains("whitespace ignored"));
}

#[test]
fn a_diff_creates_and_deletes_files_and_refuses_missing_context() {
    let h = Harness::new();
    h.write_file("old.txt", "bye\n");
    let out = edit(
        &h,
        json!({ "diff": "--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1,2 @@\n+hello\n+world\n--- a/old.txt\n+++ /dev/null\n@@ -1 +0,0 @@\n-bye\n" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("new.txt"), "hello\nworld\n");
    assert!(!h.exists("old.txt"));
    let out = edit(&h, json!({ "diff": "--- a/new.txt\n+++ b/new.txt\n@@\n-goodbye\n+x\n" }));
    assert_eq!(kind(&out), "no_match");
    assert!(text(&h, &out).contains("aren't in the file"));
}

#[test]
fn files_are_deleted_and_moved_and_a_move_never_overwrites() {
    let h = Harness::new();
    h.write_file("a.txt", "a\n");
    h.write_file("b.txt", "b\n");
    h.write_bytes("logo.bin", b"\x00\x01\x02");
    let out = edit(&h, json!({ "kind": "file", "path": "a.txt", "op": "move", "to": "b.txt" }));
    assert_eq!(kind(&out), "file_exists");
    assert!(text(&h, &out).contains("never replaces"));
    assert_eq!((h.read_file("a.txt"), h.read_file("b.txt")), ("a\n".into(), "b\n".into()));
    let out = edit(&h, json!({ "kind": "file", "path": "a.txt", "op": "move", "to": "sub/dir/c.txt" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(!h.exists("a.txt"));
    assert_eq!(h.read_file("sub/dir/c.txt"), "a\n");
    let out = edit(&h, json!({ "kind": "file", "path": "logo.bin", "op": "move", "to": "img/logo.bin" }));
    assert!(!out.is_error, "binary files move too: {}", text(&h, &out));
    assert_eq!(std::fs::read(h.path("img/logo.bin")).unwrap(), b"\x00\x01\x02");
    let out = edit(&h, json!({ "op": "delete", "path": "b.txt" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(!h.exists("b.txt"));
}

#[test]
fn move_concurrency_includes_destination_path() {
    use crate::tools::{Concurrency, Tool, edit::EditTool};

    let tool = EditTool::default();
    let mv = tool.concurrency(&json!({ "kind": "file", "path": "src/a.rs", "op": "move", "to": "src/b.rs" }));
    let edit_dest = tool.concurrency(&json!({ "kind": "replace", "path": "src/b.rs", "edits": [{ "old": "x", "new": "y" }] }));
    let edit_other = tool.concurrency(&json!({ "kind": "replace", "path": "src/c.rs", "edits": [{ "old": "x", "new": "y" }] }));

    assert_eq!(mv, Concurrency::Files(vec!["src/a.rs".into(), "src/b.rs".into()]));
    let Concurrency::Files(mv_paths) = mv else { unreachable!() };
    let Concurrency::Files(dest_paths) = edit_dest else { unreachable!() };
    let Concurrency::Files(other_paths) = edit_other else { unreachable!() };
    assert!(Concurrency::overlaps(&mv_paths, &dest_paths), "move to b.rs must serialize with edit of b.rs");
    assert!(!Concurrency::overlaps(&mv_paths, &other_paths), "move a.rs -> b.rs stays parallel with edit of c.rs");

    // Inline lines edit with numeric `to` must not mistake the line number for a file path.
    let inline_lines = tool.concurrency(&json!({ "path": "src/a.rs", "version": "v123456", "from": 1, "to": "5", "text": "x" }));
    assert_eq!(inline_lines, Concurrency::Files(vec!["src/a.rs".into()]));
}

#[test]
fn a_multi_file_call_that_fails_validation_changes_nothing() {
    let h = Harness::new();
    h.write_file("a.txt", "a\n");
    h.write_file("b.txt", "b\n");
    let out = edit(
        &h,
        json!({ "files": [
        { "kind": "replace", "path": "a.txt", "edits": [{ "old": "a", "new": "A" }] },
        { "kind": "replace", "path": "b.txt", "edits": [{ "old": "missing", "new": "B" }] }
    ] }),
    );
    assert_eq!(kind(&out), "no_match");
    let message = text(&h, &out);
    assert!(
        message.starts_with(
            "No file was changed. files[0] (a.txt) would apply; send it again unchanged, with these corrected:\n\nfiles[1]: `old` is not in b.txt."
        ),
        "{message}"
    );
    assert_eq!((h.read_file("a.txt"), h.read_file("b.txt")), ("a\n".into(), "b\n".into()));
    // When none applies, every reason is given.
    let out = edit(
        &h,
        json!({ "files": [
        { "path": "a.txt", "edits": [{ "old": "gone", "new": "x" }] },
        { "path": "b.txt", "edits": [{ "old": "missing", "new": "B" }] }
    ] }),
    );
    assert_eq!(kind(&out), "no_match");
    let message = text(&h, &out);
    assert!(message.starts_with("No file was changed. files[0]: ") && message.contains("\n\nfiles[1]: "), "{message}");
}

#[test]
fn a_failed_write_midway_puts_every_file_back() {
    let h = Harness::new();
    h.write_file("a.txt", "a\n");
    h.write_file("b.txt", "b\n");
    h.write_file("c.txt", "c\n");
    let b = h.path("b.txt");
    fail_writes_to(&b, true);
    let out = edit(
        &h,
        json!({ "files": [
        { "path": "a.txt", "edits": [{ "old": "a", "new": "A" }] },
        { "path": "c.txt", "op": "move", "to": "moved/c.txt" },
        { "path": "b.txt", "edits": [{ "old": "b", "new": "B" }] }
    ] }),
    );
    fail_writes_to(&b, false);
    assert_eq!(kind(&out), "write_failed");
    assert!(text(&h, &out).contains("put back"), "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "a\n");
    assert_eq!(h.read_file("b.txt"), "b\n");
    assert_eq!(h.read_file("c.txt"), "c\n");
    assert!(!h.exists("moved/c.txt"));
}

#[test]
fn a_file_changed_twice_in_one_call_combines_its_changes() {
    let h = Harness::new();
    h.write_file("a.txt", "one\ntwo\nthree\n");
    let v = read(&h, "a.txt");
    let out = edit(
        &h,
        json!({ "files": [
        { "kind": "lines", "path": "a.txt", "version": v, "changes": [{ "from": 1, "to": 1, "expect": ["one"], "text": "1" }] },
        { "kind": "replace", "path": "a.txt", "edits": [{ "old": "three", "new": "3" }] }
    ] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "1\ntwo\n3\n");
}

struct FailWriteGuard(std::path::PathBuf);

impl FailWriteGuard {
    fn new(path: std::path::PathBuf) -> Self {
        fail_writes_to(&path, true);
        Self(path)
    }
}

impl Drop for FailWriteGuard {
    fn drop(&mut self) {
        fail_writes_to(&self.0, false);
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig { cases: 32, failure_persistence: None, ..proptest::prelude::ProptestConfig::default() })]

    /// Phase-2 commit rollback invariant: if committing a multi-file edit fails
    /// mid-commit after earlier writes and moves already landed on disk, every
    /// modified or moved file is restored byte-identically and the move
    /// destination is removed.
    #[test]
    fn phase2_commit_failure_restores_all_files_byte_identically(
        a_body in "[a-zA-Z0-9_ ]{3,40}\n",
        b_body in "[a-zA-Z0-9_ ]{3,40}\n",
        c_body in "[a-zA-Z0-9_ ]{3,40}\n",
    ) {
        let h = Harness::new();
        let a_initial = format!("header_a\n{a_body}footer_a\n");
        let b_initial = format!("header_b\n{b_body}footer_b\n");
        let c_initial = format!("header_c\n{c_body}footer_c\n");
        h.write_file("a.txt", &a_initial);
        h.write_file("b.txt", &b_initial);
        h.write_file("c.txt", &c_initial);

        let _guard = FailWriteGuard::new(h.path("b.txt"));
        let out = edit(
            &h,
            json!({
                "files": [
                    { "path": "a.txt", "old": "header_a", "new": "CHANGED_A" },
                    { "path": "c.txt", "op": "move", "to": "moved/c.txt" },
                    { "path": "b.txt", "old": "header_b", "new": "CHANGED_B" }
                ]
            }),
        );
        drop(_guard);

        proptest::prop_assert!(out.is_error);
        proptest::prop_assert_eq!(out.details.error_kind, Some("write_failed"));
        proptest::prop_assert_eq!(h.read_file("a.txt"), a_initial);
        proptest::prop_assert_eq!(h.read_file("b.txt"), b_initial);
        proptest::prop_assert_eq!(h.read_file("c.txt"), c_initial);
        proptest::prop_assert!(!h.exists("moved/c.txt"));
    }
}
