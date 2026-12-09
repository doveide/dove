use core::prelude::v1::test;

use dove_llm::Content;
use serde_json::json;

use super::{MAX_BYTES, ReadTool, artifact_path};
use crate::tools::{edit::version::file_version, testing::Harness};

fn read(h: &Harness, args: serde_json::Value) -> (String, bool) {
    let out = h.run(&ReadTool, args);
    (h.text(&out), out.is_error)
}

fn numbered(n: usize) -> String {
    (1..=n).map(|line| format!("line {line}\n")).collect()
}

#[test]
fn an_artifact_id_copied_with_extra_text_still_reads_and_a_bad_one_says_what_ids_look_like() {
    let h = Harness::new();
    std::fs::write(artifact_path(&h.artifacts, "bash-7"), numbered(3)).unwrap();
    for path in ["artifact://bash-7;", "artifact://bash-7.log", "artifact://bash-7:2-3", "artifact://bash-7/"] {
        let (body, error) = read(&h, json!({ "path": path }));
        assert!(!error && body.starts_with("   1 | line 1"), "{path}: {body}");
    }
    let (body, error) = read(&h, json!({ "path": "artifact://bash 7" }));
    assert!(error && body.contains("e.g. artifact://bash-3") && body.ends_with("Saved here, newest first: artifact://bash-7."), "{body}");
    let (body, error) = read(&h, json!({ "path": "artifact://bash-9" }));
    assert!(error && body.contains("doesn't exist") && body.contains("artifact://bash-7"), "{body}");
}

#[test]
fn a_small_file_is_shown_whole_with_its_version() {
    let h = Harness::new();
    let text = "fn main() {\n    println!(\"hi\");\n}\n";
    h.write_file("src/main.rs", text);
    let (body, error) = read(&h, json!({ "path": "src/main.rs" }));
    assert!(!error);
    assert_eq!(
        body,
        format!("   1 | fn main() {{\n   2 |     println!(\"hi\");\n   3 | }}\nlines 1–3 of 3 · {}", file_version(text.as_bytes()))
    );
}

#[test]
fn the_default_page_is_400_lines_and_the_footer_says_where_next() {
    let h = Harness::new();
    let text = numbered(2310);
    h.write_file("big.txt", &text);
    let (body, _) = read(&h, json!({ "path": "big.txt" }));
    let footer = body.lines().last().unwrap();
    assert_eq!(footer, format!("lines 1–400 of 2,310 · {} · next: offset 401", file_version(text.as_bytes())));
    assert_eq!(body.lines().count(), 401);
    let (body, _) = read(&h, json!({ "path": "big.txt", "offset": 2300, "limit": 50 }));
    assert!(body.starts_with("2300 | line 2300\n"), "{body}");
    assert!(body.ends_with(&format!("lines 2,300–2,310 of 2,310 · {}", file_version(text.as_bytes()))), "{body}");
}

#[test]
fn ranges_and_raw() {
    let h = Harness::new();
    h.write_file("a.txt", &numbered(50));
    let (body, _) = read(&h, json!({ "path": "a.txt", "ranges": [[2, 3], [40, 41], [70, 80]] }));
    assert!(body.starts_with("   2 | line 2\n   3 | line 3\n   … ┆\n  40 | line 40\n  41 | line 41\nlines 2–3, 40–41 of 50"), "{body}");
    assert!(body.ends_with("past the end: 70–80"), "{body}");
    let (body, _) = read(&h, json!({ "path": "a.txt", "offset": 5, "limit": 2, "raw": true }));
    assert!(body.starts_with("line 5\nline 6\nlines 5–6 of 50"), "{body}");
    let (message, error) = read(&h, json!({ "path": "a.txt", "offset": 60 }));
    assert!(error && message.contains("past the end"), "{message}");
    let (message, error) = read(&h, json!({ "path": "a.txt", "offset": 1, "ranges": [[1, 2]] }));
    assert!(error && message.contains("not both"), "{message}");
}

#[test]
fn wide_lines_are_cut_and_the_page_stops_at_the_byte_budget() {
    let h = Harness::new();
    let wide = "x".repeat(3000);
    h.write_file("w.txt", &format!("short\n{wide}\nshort\n"));
    let (body, _) = read(&h, json!({ "path": "w.txt" }));
    assert!(body.contains("line 2 cut at 1,000 characters (raw: true shows it whole)"), "{body}");
    let (raw, _) = read(&h, json!({ "path": "w.txt", "raw": true }));
    assert!(raw.contains(&wide));
    let row = "y".repeat(900);
    h.write_file("rows.txt", &(0..200).map(|_| format!("{row}\n")).collect::<String>());
    let (body, _) = read(&h, json!({ "path": "rows.txt" }));
    assert!(body.len() <= MAX_BYTES + 200, "{}", body.len());
    let footer = body.lines().last().unwrap();
    assert!(footer.contains("next: offset ") && footer.contains("page stopped at 40 KB"), "{footer}");
}

#[test]
fn an_empty_file_says_so() {
    let h = Harness::new();
    h.write_file("e.txt", "");
    let (body, _) = read(&h, json!({ "path": "e.txt" }));
    assert_eq!(body, format!("empty file · {}", file_version(b"")));
}

#[test]
fn a_large_file_is_read_in_pieces_with_the_same_version() {
    let h = Harness::new();
    let line = format!("{}\n", "z".repeat(99));
    let text = line.repeat(30_000);
    h.write_file("huge.log", &text);
    let (body, _) = read(&h, json!({ "path": "huge.log", "offset": 29_999 }));
    let footer = body.lines().last().unwrap();
    assert!(footer.starts_with(&format!("lines 29,999–30,000 of 30,000 · {}", file_version(text.as_bytes()))), "{footer}");
    assert!(footer.contains("large file"), "{footer}");
}

#[test]
fn directories_list_two_levels_and_fold_heavy_folders() {
    let h = Harness::new();
    h.write_file("src/main.rs", "fn main() {}\n");
    h.write_file("src/deep/inner.rs", "x\n");
    h.write_file("target/debug/app", "bin");
    h.write_file("node_modules/a/index.js", "x");
    h.write_file("node_modules/b/index.js", "x");
    h.write_file(".gitignore", "secret.txt\n");
    h.write_file("secret.txt", "s\n");
    h.write_file("README.md", "# hi\n");
    let (body, _) = read(&h, json!({ "path": "." }));
    assert!(body.contains("  src/\n    deep/  1 entry\n    main.rs  13B"), "{body}");
    assert!(body.contains("  target/  build output, 1 entry, not listed"), "{body}");
    assert!(body.contains("  node_modules/  dependencies, 2 entries, not listed"), "{body}");
    assert!(!body.contains("inner.rs"), "two levels only");
    assert!(!body.contains("secret.txt"), "gitignored entries are left out");
    assert!(body.ends_with("1 gitignored entry not listed (hidden: true lists them)"), "{body}");
    let (body, _) = read(&h, json!({ "path": ".", "hidden": true }));
    assert!(body.contains("secret.txt"), "{body}");
}

#[test]
fn images_come_back_as_images_and_other_binaries_by_type() {
    let h = Harness::new();
    // A 1×1 PNG.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\rIDATx\x9cc\xf8\x0f\x00\x00\x01\x01\x00\x05\x18\xd8N\x00\x00\x00\x00IEND\xaeB`\x82";
    h.write_bytes("dot.png", png);
    let out = h.run(&ReadTool, json!({ "path": "dot.png" }));
    assert!(!out.is_error, "{}", h.text(&out));
    assert!(out.content.iter().any(|content| matches!(content, Content::Image { mime_type, .. } if mime_type == "image/png")));
    h.write_bytes("doc.pdf", b"%PDF-1.7\n...");
    let (body, _) = read(&h, json!({ "path": "doc.pdf" }));
    assert!(body.contains("is a PDF") && body.contains("pdftotext"), "{body}");
    h.write_bytes("app.zip", b"PK\x03\x04rest");
    let (body, _) = read(&h, json!({ "path": "app.zip" }));
    assert!(body.contains("ZIP archive"), "{body}");
}

#[test]
fn saved_output_reads_by_artifact_id() {
    let h = Harness::new();
    std::fs::write(artifact_path(&h.artifacts, "bash-1"), numbered(500)).unwrap();
    let (body, _) = read(&h, json!({ "path": "artifact://bash-1", "offset": 499 }));
    assert_eq!(body, " 499 | line 499\n 500 | line 500\nlines 499–500 of 500");
    let (page, _) = read(&h, json!({ "path": "artifact://bash-1" }));
    assert!(page.ends_with("lines 1–400 of 500 · next: offset 401"), "{page}");
    assert!(read(&h, json!({ "path": "artifact://../etc" })).1);
}

#[test]
fn a_missing_path_names_similar_files() {
    let h = Harness::new();
    h.write_file("src/config.rs", "x\n");
    let (message, error) = read(&h, json!({ "path": "src/config.ts" }));
    assert!(error && message.contains("Similar: src/config.rs"), "{message}");
}

#[test]
fn reading_remembers_the_version_for_edits() {
    let h = Harness::new();
    h.write_file("a.txt", "a\n");
    read(&h, json!({ "path": "a.txt" }));
    let key = crate::tools::util::canonical_key(&h.path("a.txt"));
    assert_eq!(h.store.text_of(&key, &file_version(b"a\n")).as_deref(), Some("a\n"));
}

#[test]
fn a_stored_read_names_its_plain_paths() {
    use super::paths_of;
    assert_eq!(paths_of(&json!({ "path": "src/a.rs", "offset": 10 })), ["src/a.rs"]);
    assert_eq!(paths_of(&json!({ "path": "src/a.rs:10-20" })), ["src/a.rs"]);
    assert_eq!(paths_of(&json!({ "path": "src/a.rs:5:raw" })), ["src/a.rs"]);
    assert_eq!(paths_of(&json!({ "path": "C:/work/a.rs:1+5" })), ["C:/work/a.rs"]);
    assert_eq!(paths_of(&json!({ "path": "C:" })), ["C:"]);
    assert!(paths_of(&json!({})).is_empty());
    // A `paths` read names every file it shows.
    assert_eq!(
        paths_of(&json!({ "path": "a.rs", "paths": [{ "path": "b.rs", "offset": 3 }, "c.rs", { "limit": 2 }] })),
        ["a.rs", "b.rs", "c.rs"]
    );
}

#[test]
fn several_files_read_in_one_call_each_under_its_header() {
    let h = Harness::new();
    h.write_file("a.txt", "alpha\n");
    h.write_file("src/b.txt", &numbered(10));
    let (body, error) = read(&h, json!({ "path": "a.txt", "paths": [{ "path": "src/b.txt", "offset": 9 }, "missing.txt"] }));
    assert!(!error, "{body}");
    let b = format!("   9 | line 9\n  10 | line 10\nlines 9–10 of 10 · {}", file_version(numbered(10).as_bytes()));
    assert!(
        body.starts_with(&format!(
            "== a.txt ==\n   1 | alpha\nlines 1 of 1 · {}\n\n== src/b.txt ==\n{b}\n\n== missing.txt ==\n",
            file_version(b"alpha\n")
        )),
        "{body}"
    );
    assert!(body.ends_with("== missing.txt ==\nmissing.txt: not found."), "{body}");
    let (body, error) = read(&h, json!({ "paths": ["nope.txt", { "offset": 2 }] }));
    assert!(error && body.contains("== paths[1] ==\n`path` is required"), "{body}");
    let (body, error) = read(&h, json!({ "paths": [] }));
    assert!(error && body.starts_with("`paths` is a list of files"), "{body}");
}

#[test]
fn files_read_together_share_one_result_size() {
    let h = Harness::new();
    let wide: String = (1..=250).map(|line| format!("{line:>4} {}\n", "x".repeat(95))).collect();
    for name in ["a.txt", "b.txt", "c.txt"] {
        h.write_file(name, &wide);
    }
    let (body, error) = read(&h, json!({ "paths": [{ "path": "a.txt" }, { "path": "b.txt" }, { "path": "c.txt" }] }));
    assert!(!error, "{body}");
    assert!(body.contains("lines 1–250 of 250"), "the first is whole: {body}");
    assert!(body.contains("(page stopped at 40 KB)"), "the second stops at what is left: {body}");
    assert!(body.ends_with("Not shown, this read's 40 KB are used: c.txt. Read them in another call."), "{body}");
    assert!(body.len() <= MAX_BYTES + 1_000, "{}", body.len());
}
