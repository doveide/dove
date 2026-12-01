//! What dove keeps of a project's pull requests between runs, beside the
//! repository in `<git dir>/dove-pr/`: when each PR was last looked at
//! (`seen.json`, for unread comments) and the review comments written but
//! not yet submitted (`drafts/<number>.json`).

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};

use super::Draft;

/// The project's PR folder; `None` when `root` is no repository.
pub fn dir(root: &Path) -> Option<PathBuf> {
    crate::projects::git_dir(root).map(|git| git.join("dove-pr"))
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = path.with_extension("part");
    fs::write(&part, bytes)?;
    fs::rename(&part, path)
}

/// When each PR was last looked at.
pub fn seen(dir: &Path) -> BTreeMap<u64, DateTime<Utc>> {
    fs::read_to_string(dir.join("seen.json")).ok().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

/// Remember that PR `number` was looked at `at` (never moving back).
pub fn mark_seen(dir: &Path, number: u64, at: DateTime<Utc>) -> io::Result<()> {
    let mut seen = seen(dir);
    let entry = seen.entry(number).or_insert(at);
    if *entry < at {
        *entry = at;
    }
    write_whole(&dir.join("seen.json"), serde_json::to_string(&seen).map_err(io::Error::other)?.as_bytes())
}

fn drafts_path(dir: &Path, number: u64) -> PathBuf {
    dir.join("drafts").join(format!("{number}.json"))
}

/// The comments written on PR `number` and not yet submitted.
pub fn drafts(dir: &Path, number: u64) -> Vec<Draft> {
    fs::read_to_string(drafts_path(dir, number)).ok().and_then(|json| serde_json::from_str(&json).ok()).unwrap_or_default()
}

/// Keep `drafts` for PR `number`; none left removes the file.
pub fn save_drafts(dir: &Path, number: u64, drafts: &[Draft]) -> io::Result<()> {
    let path = drafts_path(dir, number);
    if drafts.is_empty() {
        return match fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        };
    }
    write_whole(&path, serde_json::to_string_pretty(drafts).map_err(io::Error::other)?.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::Side;
    use core::prelude::v1::test;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-pr-local-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn seen_moves_forward_only() {
        let dir = scratch("seen");
        assert!(seen(&dir).is_empty());
        mark_seen(&dir, 7, at("2026-11-02T00:00:00Z")).unwrap();
        mark_seen(&dir, 7, at("2026-11-01T00:00:00Z")).unwrap();
        mark_seen(&dir, 9, at("2026-11-03T00:00:00Z")).unwrap();
        let back = seen(&dir);
        assert_eq!(back.get(&7), Some(&at("2026-11-02T00:00:00Z")));
        assert_eq!(back.get(&9), Some(&at("2026-11-03T00:00:00Z")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn drafts_round_trip_and_go_when_empty() {
        let dir = scratch("drafts");
        assert!(drafts(&dir, 3).is_empty());
        let written = vec![
            Draft { path: "src/a.rs".into(), line: 4, side: Side::Right, body: "Round once, in cents.".into() },
            Draft { path: "src/b.rs".into(), line: 9, side: Side::Left, body: "Why was this removed?\nIt was used.".into() },
        ];
        save_drafts(&dir, 3, &written).unwrap();
        assert_eq!(drafts(&dir, 3), written);
        assert!(drafts(&dir, 4).is_empty(), "drafts are per PR");
        save_drafts(&dir, 3, &[]).unwrap();
        assert!(!drafts_path(&dir, 3).exists());
        save_drafts(&dir, 3, &[]).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }
}
