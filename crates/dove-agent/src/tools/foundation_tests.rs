//! Tests of the pieces read, write and edit share: file versions and
//! the store of versions shown, the line diff, and bracket structure.

use core::prelude::v1::test;
use std::{collections::BTreeSet, path::Path};

use super::{
    edit::{
        diff::{line_runs, old_to_new},
        version::{EditStore, VersionHasher, file_version, parse_version},
    },
    view,
};

#[test]
fn a_version_names_the_exact_bytes() {
    let version = file_version(b"a\nb\n");
    assert!(version.starts_with('v') && version.len() == 7, "{version}");
    assert_ne!(file_version(b"a\nb\n"), file_version(b"a\r\nb\r\n"), "line endings count");
    assert_ne!(file_version(b"a\nb\n"), file_version(b"a\nb"), "the final newline counts");
    assert_ne!(file_version(b"a \n"), file_version(b"a\n"), "trailing spaces count");
    let mut hasher = VersionHasher::default();
    hasher.update(b"a\n");
    hasher.update(b"b\n");
    assert_eq!(hasher.finish(), version, "piece by piece is the same version");
}

#[test]
fn versions_parse_loosely() {
    let version = file_version(b"x");
    assert_eq!(parse_version(&version).as_deref(), Some(version.as_str()));
    assert_eq!(parse_version(&version[1..].to_lowercase()).as_deref(), Some(version.as_str()));
    assert_eq!(parse_version("vO1L2I3").as_deref(), Some("v011213"));
    assert_eq!(parse_version("v12#456"), None);
    assert_eq!(parse_version("v12345"), None);
}

#[test]
fn the_store_keeps_shown_versions_within_its_limits() {
    let store = EditStore::new();
    let path = Path::new("/w/a.rs");
    let version = store.seen(path, b"one\r\ntwo\r\n");
    assert_eq!(version, file_version(b"one\r\ntwo\r\n"));
    assert_eq!(store.text_of(path, &version).as_deref(), Some("one\ntwo\n"), "kept as LF text");
    for n in 0..10 {
        store.seen(path, format!("v{n}\n").as_bytes());
    }
    assert!(store.text_of(path, &version).is_none(), "old versions give way to new ones");
    assert!(store.text_of(path, &file_version(b"v9\n")).is_some());
    let binary = store.seen(Path::new("/w/b.bin"), b"\xff\xfe\x00");
    assert!(store.text_of(Path::new("/w/b.bin"), &binary).is_none(), "non-UTF-8 is versioned, not kept");
}

#[test]
fn store_keys_fold_case_on_case_insensitive_volumes() {
    let store = EditStore::new();
    if cfg!(windows) {
        let version = store.seen(Path::new("C:/Work/New.rs"), b"x\n");
        assert!(store.text_of(Path::new(r"c:/work/new.rs"), &version).is_some());
    } else {
        let path = Path::new("/Work/New.rs");
        let version = store.seen(path, b"x\n");
        assert_eq!(store.text_of(Path::new("/work/new.rs"), &version).is_some(), dove_os::paths::is_case_insensitive(path));
    }
}

#[test]
fn the_line_diff_maps_unchanged_lines() {
    let old = "a\nb\nc\nd\n";
    let new = "a\nX\nb\nC\nd\n";
    assert_eq!(old_to_new(old, new), vec![Some(1), Some(3), None, Some(5)]);
    let runs = line_runs(old, new);
    let removed: u32 = runs.iter().filter(|run| run.removed).map(|run| run.count).sum();
    let added: u32 = runs.iter().filter(|run| run.added).map(|run| run.count).sum();
    assert_eq!((removed, added), (1, 2));
    assert!(!line_runs("x\n", "x").iter().all(|run| run.is_kept()), "a missing final newline is a change");
    let big_old: String = (0..5000).map(|n| format!("{n}\n")).collect();
    let big_new: String = (0..5000).map(|n| format!("{}\n", n * 7 % 5003)).collect();
    let runs = line_runs(&big_old, &big_new);
    assert!(runs.iter().all(|run| run.count > 0));
}

#[test]
fn removals_come_before_additions_within_a_change() {
    let runs = line_runs("a\nb\nc\n", "a\nB\nc\n");
    assert!(runs[1].removed && runs[2].added, "{runs:?}");
}

#[test]
fn bracket_pairs_skip_strings_and_comments() {
    let lines = ["fn a() {", "    let s = \"}\"; // }", "    /* { */ let c = '}';", "    x(|v: &'a str| v)", "}"];
    assert_eq!(view::bracket_pairs(&lines), vec![(1, 5)]);
    let python = ["def f(", "    a,  # (", "):", "    pass"];
    assert_eq!(view::bracket_pairs(&python), vec![(1, 3)]);
}

#[test]
fn block_context_names_the_enclosing_blocks_and_far_ends() {
    let lines = ["impl A {", "    fn b() {", "        one();", "        two();", "    }", "}", "tail"];
    assert_eq!(view::block_context(&lines, &BTreeSet::from([3])), vec![1, 2]);
    assert_eq!(view::block_context(&lines, &BTreeSet::from([2, 3])), vec![1, 5]);
    assert!(view::block_context(&lines, &(1..=7).collect()).is_empty());
}
