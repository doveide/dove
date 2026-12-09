//! Whether a project's own `.dove` files may do more than the user's own
//! settings: its permission rules let agents run commands or reach sites
//! without asking, its flows start on their own (a file save, a schedule).
//! Until the user says yes for the project, its Never rules still apply
//! and nothing else of it does. The answer is the user's, kept in their
//! agent folder (`<agent dir>/projects-trusted.json`, by project folder),
//! never in the project.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

/// The user's answers.
pub fn file(agent_dir: &Path) -> PathBuf {
    agent_dir.join("projects-trusted.json")
}

/// How a project folder is kept: spelled as [`dove_os::paths::path_key`]
/// spells it.
fn key(root: &Path) -> String {
    dove_os::paths::path_key(root).to_string_lossy().into_owned()
}

fn read(agent_dir: &Path) -> BTreeMap<String, bool> {
    std::fs::read(file(agent_dir)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// What the user answered for the project at `root`; `None`: not asked yet.
pub fn answer(agent_dir: &Path, root: &Path) -> Option<bool> {
    read(agent_dir).get(&key(root)).copied()
}

/// Whether the user said yes for the project at `root`. No agent folder:
/// no.
pub fn trusted(agent_dir: Option<&Path>, root: &Path) -> bool {
    agent_dir.is_some_and(|dir| answer(dir, root) == Some(true))
}

/// Keep the user's answer for the project at `root`.
pub fn set(agent_dir: &Path, root: &Path, yes: bool) -> io::Result<()> {
    let mut answers = read(agent_dir);
    if answers.insert(key(root), yes) == Some(yes) {
        return Ok(());
    }
    std::fs::create_dir_all(agent_dir)?;
    let text = serde_json::to_string_pretty(&answers).map_err(io::Error::other)?;
    dove_flow::store::write_atomic(&file(agent_dir), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::session::testing::TempDir;

    #[test]
    fn a_project_is_trusted_only_once_the_user_says_yes() {
        let (agent_dir, project, other) = (TempDir::new(), TempDir::new(), TempDir::new());
        assert_eq!(answer(agent_dir.path(), project.path()), None, "not asked yet");
        assert!(!trusted(Some(agent_dir.path()), project.path()));
        set(agent_dir.path(), project.path(), true).unwrap();
        assert!(trusted(Some(agent_dir.path()), project.path()));
        assert!(trusted(Some(agent_dir.path()), &project.path().join("")), "a trailing separator is the same folder");
        assert!(!trusted(Some(agent_dir.path()), other.path()), "another project isn't");
        assert!(!trusted(None, project.path()), "no agent folder, no answer");
        assert!(!project.path().join(".dove").exists(), "nothing is written into the project");
        set(agent_dir.path(), project.path(), false).unwrap();
        assert_eq!(answer(agent_dir.path(), project.path()), Some(false));
        assert!(!trusted(Some(agent_dir.path()), project.path()), "taken back");
    }
}
