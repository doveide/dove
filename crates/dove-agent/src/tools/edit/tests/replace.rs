use core::prelude::v1::test;

use serde_json::json;

use super::{edit, kind, text};
use crate::tools::testing::Harness;

#[test]
fn an_exact_match_is_replaced() {
    let h = Harness::new();
    h.write_file("app.py", "def load(path):\n    retries = 3\n    return open(path)\n");
    let out =
        edit(&h, json!({ "kind": "replace", "path": "app.py", "edits": [{ "old": "    retries = 3\n", "new": "    retries = 5\n" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("app.py"), "def load(path):\n    retries = 5\n    return open(path)\n");
}

#[test]
fn indentation_differences_are_forgiven_and_new_is_reindented() {
    let h = Harness::new();
    h.write_file("app.py", "class A:\n    def load(self):\n        x = 1\n        return x\n");
    // A weaker model drops the indentation of what it copies.
    let out = edit(&h, json!({ "path": "app.py", "edits": [{ "old": "x = 1\nreturn x", "new": "x = 2\nif x:\n    return x" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("app.py"), "class A:\n    def load(self):\n        x = 2\n        if x:\n            return x\n");
    assert!(text(&h, &out).contains("re-indented"), "{}", text(&h, &out));
}

#[test]
fn trailing_spaces_in_the_file_are_forgiven() {
    let h = Harness::new();
    h.write_file("a.txt", "keep\nold line   \nkeep\n");
    let out = edit(&h, json!({ "path": "a.txt", "edits": [{ "old": "old line\n", "new": "new line\n" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "keep\nnew line\nkeep\n");
}

#[test]
fn an_ambiguous_old_is_refused_with_its_places_unless_all() {
    let h = Harness::new();
    h.write_file("a.rs", "let a = 1;\nlet b = 2;\nlet a = 1;\n");
    let out = edit(&h, json!({ "path": "a.rs", "edits": [{ "old": "let a = 1;", "new": "let a = 9;" }] }));
    assert_eq!(kind(&out), "ambiguous_match");
    let message = text(&h, &out);
    assert!(message.contains("appears 2 times") && message.contains("   3 | let a = 1;"), "{message}");
    let out = edit(&h, json!({ "path": "a.rs", "edits": [{ "old": "let a = 1;", "new": "let a = 9;", "all": true }] }));
    assert!(!out.is_error);
    assert_eq!(h.read_file("a.rs"), "let a = 9;\nlet b = 2;\nlet a = 9;\n");
}

#[test]
fn a_missing_old_shows_the_closest_text_and_the_first_difference() {
    let h = Harness::new();
    h.write_file("a.rs", "fn total(items: &[u32]) -> u32 {\n    items.iter().sum()\n}\n");
    let out = edit(&h, json!({ "path": "a.rs", "edits": [{ "old": "fn total(items: &[u64]) -> u32 {", "new": "fn total() {" }] }));
    assert_eq!(kind(&out), "no_match");
    let message = text(&h, &out);
    assert!(message.contains("closest text is lines 1") && message.contains("old:") && message.contains("file:"), "{message}");
}

#[test]
fn several_pairs_land_together_or_not_at_all() {
    let h = Harness::new();
    let source = "import re\nfrom dataclasses import replace\n\nfrom .errors import X\nLIMIT_TEXT = 1\n\ndef f():\n    return LIMIT_TEXT\n";
    h.write_file("a.py", source);
    let out = edit(
        &h,
        json!({ "path": "a.py", "edits": [
            { "old": "import re\nfrom dataclasses import replace\n", "new": "import re\n" },
            { "old": "def f():", "new": "def g():" },
            { "old": "LIMIT_TEXT", "new": "LIMIT" }
        ] }),
    );
    assert_eq!(kind(&out), "ambiguous_match");
    assert_eq!(h.read_file("a.py"), source, "the pairs that apply were not written either");
    let body = text(&h, &out);
    assert!(
        body.starts_with(
            "Nothing was written. edits[0] (line 2) and edits[1] (line 7) would apply to a.py; send them again unchanged, with these corrected:\n\nedits[2]: `old` appears 2 times in a.py."
        ),
        "{body}"
    );
    // The places it lists are in the file's numbering.
    assert!(body.contains("   5 | LIMIT_TEXT = 1") && body.contains("   8 |     return LIMIT_TEXT"), "{body}");
    // None applies: every reason, nothing named as applying.
    let out = edit(&h, json!({ "path": "a.py", "edits": [{ "old": "missing", "new": "x" }, { "old": "LIMIT_TEXT", "new": "x" }] }));
    assert_eq!(kind(&out), "no_match");
    let body = text(&h, &out);
    assert!(body.starts_with("edits[0]: `old` is not in a.py.") && body.contains("\n\nedits[1]: `old` appears 2 times"), "{body}");
    let out =
        edit(&h, json!({ "path": "a.py", "edits": [{ "old": "import re\n", "new": "import os\n" }, { "old": "def f", "new": "def h" }] }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(
        h.read_file("a.py"),
        "import os\nfrom dataclasses import replace\n\nfrom .errors import X\nLIMIT_TEXT = 1\n\ndef h():\n    return LIMIT_TEXT\n"
    );
}

#[test]
fn one_pair_may_be_written_inline() {
    let h = Harness::new();
    h.write_file("a.txt", "x = 1\n");
    let out = edit(&h, json!({ "path": "a.txt", "old": "x = 1", "new": "x = 2" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.txt"), "x = 2\n");
}
