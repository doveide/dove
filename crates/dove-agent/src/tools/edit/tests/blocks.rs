use core::prelude::v1::test;

use serde_json::json;

use super::{edit, kind, read, text, version};
use crate::tools::testing::Harness;

const RUST: &str = "\
use std::fmt;

/// Adds.
#[inline]
fn add(a: u32, b: u32) -> u32 {
    a + b
}

struct Parser;

impl Parser {
    fn parse(&self) -> u32 {
        1
    }
}

fn parse() -> u32 {
    2
}
";

#[test]
fn a_function_is_replaced_by_name_keeping_its_doc_comment() {
    let h = Harness::new();
    h.write_file("lib.rs", RUST);
    let v = read(&h, "lib.rs");
    let out = edit(
        &h,
        json!({ "kind": "block", "path": "lib.rs", "version": v, "symbol": "add", "op": "replace", "text": "#[inline]\nfn add(a: u32, b: u32) -> u32 {\n    a.wrapping_add(b)\n}\n" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(
        h.read_file("lib.rs").contains("/// Adds.\n#[inline]\nfn add(a: u32, b: u32) -> u32 {\n    a.wrapping_add(b)\n}\n\nstruct Parser;"),
        "{}",
        h.read_file("lib.rs")
    );
}

#[test]
fn an_ambiguous_name_lists_its_candidates_with_lines() {
    let h = Harness::new();
    h.write_file("lib.rs", RUST);
    let v = read(&h, "lib.rs");
    let out = edit(&h, json!({ "path": "lib.rs", "version": v, "symbol": "parse", "op": "delete" }));
    assert_eq!(kind(&out), "ambiguous_symbol");
    let message = text(&h, &out);
    assert!(message.contains("`Parser::parse` (fn, line 12)") && message.contains("`parse` (fn, line 17)"), "{message}");
    // Qualified, or by line, it is one.
    let out = edit(
        &h,
        json!({ "path": "lib.rs", "version": v, "symbol": "Parser::parse", "op": "replace", "text": "fn parse(&self) -> u32 {\n        3\n    }" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(h.read_file("lib.rs").contains("        3\n"));
    let v = read(&h, "lib.rs");
    let out = edit(&h, json!({ "path": "lib.rs", "version": v, "symbol": "parse", "line": 17, "op": "delete" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(!h.read_file("lib.rs").contains("fn parse() -> u32"));
}

#[test]
fn delete_takes_docs_and_attributes_and_one_blank_line() {
    let h = Harness::new();
    h.write_file("lib.rs", RUST);
    let v = read(&h, "lib.rs");
    let out = edit(&h, json!({ "path": "lib.rs", "version": v, "symbol": "add", "op": "delete" }));
    assert!(!out.is_error, "{}", text(&h, &out));
    assert!(h.read_file("lib.rs").starts_with("use std::fmt;\n\nstruct Parser;\n"), "{}", h.read_file("lib.rs"));
}

#[test]
fn an_unknown_name_lists_the_blocks_there() {
    let h = Harness::new();
    h.write_file("lib.rs", RUST);
    let v = read(&h, "lib.rs");
    let out = edit(&h, json!({ "path": "lib.rs", "version": v, "symbol": "missing", "op": "delete" }));
    assert_eq!(kind(&out), "no_symbol");
    assert!(text(&h, &out).contains("add, Parser, Parser::parse, parse"), "{}", text(&h, &out));
}

#[test]
fn python_methods_and_insert_after() {
    let h = Harness::new();
    h.write_file("app.py", "class Store:\n    @property\n    def size(self):\n        return 1\n\n    def load(self):\n        pass\n");
    let v = read(&h, "app.py");
    let out = edit(
        &h,
        json!({ "path": "app.py", "version": v, "symbol": "Store.size", "op": "insert_after", "text": "\n    def empty(self):\n        return self.size == 0" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(
        h.read_file("app.py"),
        "class Store:\n    @property\n    def size(self):\n        return 1\n\n    def empty(self):\n        return self.size == 0\n\n    def load(self):\n        pass\n"
    );
}

#[test]
fn files_without_a_grammar_use_brackets() {
    let h = Harness::new();
    h.write_file("Main.java", "class Main {\n    public static void run(String[] args) {\n        go();\n    }\n}\n");
    let v = read(&h, "Main.java");
    let out = edit(
        &h,
        json!({ "path": "Main.java", "version": v, "symbol": "run", "op": "replace", "text": "    public static void run(String[] args) {\n        stop();\n    }" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("Main.java"), "class Main {\n    public static void run(String[] args) {\n        stop();\n    }\n}\n");
}

#[test]
fn an_older_version_applies_when_the_block_is_unchanged_and_is_refused_otherwise() {
    let h = Harness::new();
    h.write_file("lib.rs", RUST);
    let old = read(&h, "lib.rs");
    h.write_file("lib.rs", &RUST.replace("    2\n", "    22\n"));
    let out = edit(
        &h,
        json!({ "path": "lib.rs", "version": old, "symbol": "add", "op": "replace", "text": "fn add(a: u32, b: u32) -> u32 {\n    b + a\n}" }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    let out = edit(
        &h,
        json!({ "path": "lib.rs", "version": old, "symbol": "parse", "line": 17, "op": "replace", "text": "fn parse() -> u32 {\n    0\n}" }),
    );
    assert_eq!(kind(&out), "stale_version");
    let message = text(&h, &out);
    assert!(message.contains("    22") && message.contains(&format!("version \"{}\"", version(&h, "lib.rs"))), "{message}");
}

#[test]
fn moving_a_function_between_files_is_one_call() {
    let h = Harness::new();
    h.write_file("a.rs", "fn keep() {}\n\nfn helper() -> u8 {\n    7\n}\n");
    h.write_file("b.rs", "fn main() {}\n");
    let (va, vb) = (read(&h, "a.rs"), read(&h, "b.rs"));
    let out = edit(
        &h,
        json!({ "files": [
        { "kind": "block", "path": "a.rs", "version": va, "symbol": "helper", "op": "delete" },
        { "kind": "block", "path": "b.rs", "version": vb, "symbol": "main", "op": "insert_after", "text": "\nfn helper() -> u8 {\n    7\n}" }
    ] }),
    );
    assert!(!out.is_error, "{}", text(&h, &out));
    assert_eq!(h.read_file("a.rs"), "fn keep() {}\n");
    assert_eq!(h.read_file("b.rs"), "fn main() {}\n\nfn helper() -> u8 {\n    7\n}\n");
}
