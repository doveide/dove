//! The clean-room gate: no tracked file matches [`PATTERN`], the names of an
//! upstream project, its authors and its packages. The one exception is the
//! license notice it requires, `crates/dove-llm/THIRD_PARTY.md`.

use core::prelude::v1::test;
use std::{path::Path, process::Command};

use regex::Regex;

const PATTERN: &str = r"(?i:oh-my-pi|can1357|(?:^|[^a-z0-9])omp(?:[^a-z0-9]|$)|pi-edit|pi_diff|pi-natives|\bttsr\b|zechner|bölük|stencil)|\bPI_[A-Z]|\bTern\b";

/// The license notice, and this file, which spells the pattern out.
const EXEMPT: &[&str] = &["crates/dove-llm/THIRD_PARTY.md", "crates/dove-tests/tests/clean_room.rs"];

/// The tracked files (`git ls-files`).
fn tracked_files(root: &Path) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .expect("the gate lists tracked files with git");
    assert!(output.status.success(), "git ls-files failed: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout)
        .expect("tracked paths are UTF-8")
        .split('\0')
        .filter(|path| !path.is_empty() && !EXEMPT.contains(path))
        .map(str::to_owned)
        .collect()
}

#[test]
fn no_tracked_file_matches_the_pattern() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let pattern = Regex::new(PATTERN).unwrap();
    let mut hits = Vec::new();
    for path in tracked_files(&root) {
        // Binary files, and files deleted but not yet staged, have no text.
        let Ok(bytes) = std::fs::read(root.join(&path)) else { continue };
        let Ok(text) = String::from_utf8(bytes) else { continue };
        for (at, line) in text.lines().enumerate().filter(|(_, line)| pattern.is_match(line)) {
            hits.push(format!("{path}:{}: {}", at + 1, line.trim()));
        }
    }
    assert!(hits.is_empty(), "tracked files match the clean-room pattern:\n{}", hits.join("\n"));
}
