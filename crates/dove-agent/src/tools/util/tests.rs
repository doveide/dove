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

#[test]
fn path_segment_and_identifier_validators_reject_traversal_and_keep_ordinary_names() {
    for good in ["Worker1", "Auth-Fix", "worker_a", "W", "Engineer_41"] {
        assert!(is_safe_segment(good), "segment: {good}");
        assert!(validate_agent_name(good).is_ok(), "agent: {good}");
        assert!(is_safe_session_id(good), "session: {good}");
    }
    assert!(is_safe_segment("v1.0"));
    assert!(is_safe_session_id("0193c2e4-0000-7000-8000-000000000001"));
    assert!(is_safe_session_id("session-1"));
    assert!(is_safe_session_id("v1.0"));

    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "../../../../../canary_dir",
        "foo/bar",
        r"foo\bar",
        "C:foo",
        "foo:bar",
        "foo\0bar",
        "foo\nbar",
        "foo\rbar",
        "CON",
        "nul",
        "COM1.patch",
        "foo.",
        "foo ",
    ] {
        assert!(!is_safe_segment(bad), "segment should reject {bad:?}");
        assert!(validate_agent_name(bad).is_err(), "agent should reject {bad:?}");
        assert!(!is_safe_session_id(bad), "session should reject {bad:?}");
    }

    // Worker names also reject dots (preventing sidecar collisions) and leading `-`.
    for bad_agent in ["Worker1.json", "Worker1.patch", "v1.0", "-rf", "Worker 1", "a,b", "@Worker1"] {
        assert!(validate_agent_name(bad_agent).is_err(), "agent should reject {bad_agent:?}");
    }
    // Session IDs reject `..`, leading `.`/`-`, spaces, shell chars, and overly long strings.
    for bad_session in ["a..b", ".hidden", "-flag", "s 1", "s'1", "$(id)"] {
        assert!(!is_safe_session_id(bad_session), "session should reject {bad_session:?}");
    }
    assert!(!is_safe_session_id(&"a".repeat(129)));

    assert_eq!(sanitize_agent_name("@Worker1"), "Worker1");
    assert_eq!(sanitize_agent_name(".."), "agent");
    assert_eq!(sanitize_agent_name("CON"), "agent");
    assert!(validate_agent_name(&sanitize_agent_name("../../../../../canary_dir")).is_ok());

    assert_eq!(safe_session_dir_name("session-1").as_ref(), "session-1");
    let hashed = safe_session_dir_name("../../canary");
    assert!(is_safe_session_id(&hashed) && hashed.starts_with("session-"));
    assert_eq!(hashed, safe_session_dir_name("../../canary"), "deterministic");
    assert_ne!(hashed, safe_session_dir_name("../../other"));
}
