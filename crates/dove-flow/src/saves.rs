//! Saves kept on this computer: every save of a flow (a project's or the
//! user's own) leaves a copy, so its Versions show the saves between commits
//! ("Today 11:05 · Enough? uses Haiku 5") and a flow that isn't in git still
//! has a history.
//!
//! ```text
//! <repo>/.git/dove/flow-saves/<slug>/<unix ms>.json   a project flow's (never committed)
//! <root>/.dove/flows/.saves/<slug>/<unix ms>.json     a project outside git
//! <agent dir>/flow-saves/<id>/<unix ms>.json        a flow of the user's own
//! ```
//!
//! A save equal to the one before it (ids and revs aside) isn't kept again;
//! the newest [`KEEP`] are.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::model::Flow;

/// Saves kept per flow.
pub const KEEP: usize = 100;

/// One kept save.
#[derive(Clone, Debug, PartialEq)]
pub struct Save {
    /// When, in Unix milliseconds.
    pub at_ms: u64,
    /// What the save says about itself ("Built with AI, kept by you").
    pub note: Option<String>,
    pub flow: Flow,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    flow: Json,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// Where the saves of the project flow in `path` go: inside the
/// repository's git folder when there is one (local, never committed),
/// else next to the flows in `.saves`.
pub fn project_dir(path: &Path) -> PathBuf {
    let slug = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    project_saves(path.parent().unwrap_or(Path::new("."))).join(slug)
}

/// Where the saves of the project flows in `flows` (a `.dove/flows`) go,
/// a folder per file ([`project_dir`]).
pub fn project_saves(flows: &Path) -> PathBuf {
    match flows.ancestors().find_map(git_dir) {
        Some(git) => git.join("dove").join("flow-saves"),
        None => flows.join(".saves"),
    }
}

/// The saves of the user's flow `id` (a store under `agent_dir`).
pub fn user_dir(agent_dir: &Path, id: &str) -> PathBuf {
    agent_dir.join("flow-saves").join(id)
}

/// `dir/.git` when it is a git folder, or what a `.git` file (a worktree)
/// points at.
fn git_dir(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let target = text.lines().find_map(|line| line.trim().strip_prefix("gitdir:")).map(str::trim)?;
    Some(dir.join(target))
}

/// Keeps `flow` as a save in `dir`, unless it equals the newest one there.
/// Returns whether it was kept.
pub fn record(dir: &Path, flow: &Flow, note: Option<&str>, at_ms: u64) -> io::Result<bool> {
    let saves = list(dir);
    if saves.first().is_some_and(|newest| crate::diff::same(&newest.flow, flow)) {
        return Ok(false);
    }
    // Two saves in one millisecond keep both.
    let at = saves.first().map_or(at_ms, |newest| at_ms.max(newest.at_ms + 1));
    let flow: Json = serde_json::from_str(&crate::to_json(flow)).map_err(io::Error::other)?;
    let stored = Stored { at, note: note.map(str::to_owned), flow };
    let text = serde_json::to_string_pretty(&stored).map_err(io::Error::other)?;
    crate::store::write_atomic(&dir.join(format!("{at}.json")), text.as_bytes())?;
    for old in saves.iter().skip(KEEP - 1) {
        let _ = fs::remove_file(dir.join(format!("{}.json", old.at_ms)));
    }
    Ok(true)
}

/// The saves in `dir`, newest first; files that don't read are skipped.
pub fn list(dir: &Path) -> Vec<Save> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut saves: Vec<Save> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            path.file_stem()?.to_str()?.parse::<u64>().ok()?;
            read(&path)
        })
        .collect();
    saves.sort_by_key(|save| std::cmp::Reverse(save.at_ms));
    saves
}

/// The newest save in `dir`, reading only that one.
pub fn newest(dir: &Path) -> Option<Save> {
    let at =
        fs::read_dir(dir).ok()?.filter_map(Result::ok).filter_map(|entry| entry.path().file_stem()?.to_str()?.parse::<u64>().ok()).max()?;
    read(&dir.join(format!("{at}.json")))
}

fn read(path: &Path) -> Option<Save> {
    let stored: Stored = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
    let flow = crate::parse(&serde_json::to_string(&stored.flow).ok()?).ok()?;
    Some(Save { at_ms: stored.at, note: stored.note, flow })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-flow-saves-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A save equal to the newest isn't kept twice; a changed one is, with
    /// its note, newest first.
    #[test]
    fn keeps_only_saves_that_change_something() {
        let dir = temp("record");
        let mut flow = crate::templates::template("blank").unwrap();
        assert!(record(&dir, &flow, None, 1_000).unwrap());
        flow.rev += 1;
        assert!(!record(&dir, &flow, None, 2_000).unwrap(), "only the rev changed");
        flow.name = "Renamed".into();
        assert!(record(&dir, &flow, Some("Built with AI, kept by you"), 3_000).unwrap());
        let saves = list(&dir);
        assert_eq!(saves.iter().map(|save| save.at_ms).collect::<Vec<_>>(), [3_000, 1_000]);
        assert_eq!(saves[0].note.as_deref(), Some("Built with AI, kept by you"));
        assert_eq!(saves[0].flow.name, "Renamed");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A project in git keeps its saves inside `.git` (never committed);
    /// one outside git next to its flows.
    #[test]
    fn project_saves_stay_out_of_the_commit() {
        let root = temp("where");
        let path = root.join(".dove").join("flows").join("fix.json");
        assert_eq!(project_dir(&path), root.join(".dove").join("flows").join(".saves").join("fix"));
        fs::create_dir_all(root.join(".git")).unwrap();
        assert_eq!(project_dir(&path), root.join(".git").join("dove").join("flow-saves").join("fix"));
        let _ = fs::remove_dir_all(&root);
    }
}
