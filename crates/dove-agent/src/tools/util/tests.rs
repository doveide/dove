use core::prelude::v1::test;
use std::path::Path;

use super::*;

#[test]
fn text_files_round_trip_their_conventions() {
    let file = TextFile::decode("\u{feff}one\r\ntwo\r\n".to_owned());
    assert!(file.bom && file.crlf && !file.mixed);
    assert_eq!(file.text, "one\ntwo\n");
    assert_eq!(file.persist("one\nTWO\nthree\n"), "\u{feff}one\r\nTWO\r\nthree\r\n");
    let plain = TextFile::decode("a\nb".to_owned());
    assert_eq!(plain.persist("a\nc"), "a\nc");
}

#[test]
fn mixed_line_endings_survive_on_untouched_lines() {
    let file = TextFile::decode("a\r\nb\nc\r\nd\n".to_owned());
    assert!(file.mixed && file.crlf);
    assert_eq!(file.text, "a\nb\nc\nd\n");
    assert_eq!(file.persist("a\nb\nC\nd\ne\n"), "a\r\nb\nC\r\nd\ne\r\n");
}

#[test]
fn display_paths_are_relative_inside_cwd() {
    let cwd = if dove_os::paths::DRIVES { Path::new("C:/work/proj") } else { Path::new("/work/proj") };
    let inside = cwd.join("src").join("main.rs");
    assert_eq!(display_path(cwd, &inside), "src/main.rs");
    assert_eq!(display_path(cwd, cwd), ".");
    let outside = if dove_os::paths::DRIVES { Path::new("C:/other/x.rs") } else { Path::new("/other/x.rs") };
    assert_eq!(display_path(cwd, outside), slash(outside));
    if dove_os::paths::DRIVES {
        assert_eq!(display_path(cwd, Path::new(r"c:\WORK\proj\a.rs")), "a.rs");
        assert_eq!(resolve_path(cwd, "/d/data/x"), Path::new("D:/data/x"));
    }
    assert_eq!(resolve_path(cwd, "  'src/../lib/./x.rs'  "), cwd.join("lib").join("x.rs"));
}

#[test]
fn canonical_keys_of_new_files_hang_off_the_real_parent() {
    let dir = std::env::temp_dir().join(format!("dove-util-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = canonical_key(&dir.join("new").join("file.txt"));
    assert!(key.ends_with("new/file.txt") || key.ends_with(r"new\file.txt"), "{key:?}");
    assert!(!key.to_string_lossy().starts_with(r"\\?\"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn truncation_reports_what_it_cut() {
    assert_eq!(truncate_chars("héllo", 10), ("héllo".into(), false));
    assert_eq!(truncate_chars("héllo", 3), ("hél…".into(), true));
    let (cut, was) = truncate_bytes("ééééé", 7);
    assert!(was && cut.len() <= 7 && cut.ends_with('…'), "{cut}");
    assert_eq!(format_bytes(512), "512B");
    assert_eq!(format_bytes(50 * 1024), "50.0KB");
    assert_eq!(format_bytes(3 * 1024 * 1024 / 2), "1.5MB");
}

#[test]
fn atomic_replace_writes_and_cleans_up() {
    let dir = std::env::temp_dir().join(format!("dove-replace-{}", std::process::id()));
    let path = dir.join("sub").join("f.txt");
    replace_file(&path, b"one").unwrap();
    replace_file(&path, b"two").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
    let leftovers = std::fs::read_dir(dir.join("sub")).unwrap().count();
    assert_eq!(leftovers, 1, "no temporary files left");
    std::fs::remove_dir_all(dir).unwrap();
}
