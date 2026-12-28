//! What a task (a session's run on the Flock bus) is working on, as the
//! other tasks of the same project hear of it: what the user asked, what it
//! is doing and the files it changed. Kept in memory: only live tasks count.
//! A second dove process (the `flock` command, `--new-instance`) reads the
//! [`Posting`] a task at work leaves in the database they share.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::tools::util::canonical_key;

/// Fewer words than this ("yes, go on") don't say what a task is about: the
/// prompt before them does.
const ASK_WORDS: usize = 4;

/// Where a task works.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Place {
    /// Its working folder.
    pub folder: PathBuf,
    /// The repository the folder is of, the same for all its worktrees; the
    /// folder itself outside one.
    pub project: PathBuf,
    /// The git working tree root holding `folder`, if any (canonical).
    pub repo_root: Option<PathBuf>,
}

impl Place {
    pub fn of(cwd: &Path) -> Self {
        let folder = canonical_key(cwd);
        let (repo_root, project) = match git_place(&folder) {
            Some((root, common)) => (Some(root), common),
            None => (None, folder.clone()),
        };
        Self { folder, project, repo_root }
    }

    /// Whether this place belongs to the repository/working-tree at `root`
    /// (canonicalized path match).
    ///
    /// - When `root` is a git repository or worktree root, matches runs whose
    ///   own git working tree root equals `root` (including subdirectories of
    ///   `root`, excluding unrelated repos, nested git repos, and separate
    ///   worktrees).
    /// - When `root` is a non-git folder (or a subdirectory inside a git repo),
    ///   matches runs with the same git root whose working folder is at or
    ///   under `root`.
    pub fn matches_root(&self, root: &Path) -> bool {
        let root = canonical_key(root);
        let root_git = git_worktree_root(&root);
        match root_git {
            Some(ref git_root) if *git_root == root => self.repo_root.as_deref() == Some(root.as_path()),
            Some(git_root) => self.repo_root.as_deref() == Some(git_root.as_path()) && self.folder.starts_with(&root),
            None => self.repo_root.is_none() && self.folder.starts_with(&root),
        }
    }
}

/// The git working tree root (parent of `.git`) holding `folder`, if any.
fn git_worktree_root(folder: &Path) -> Option<PathBuf> {
    let dot_git = folder.ancestors().map(|dir| dir.join(".git")).find(|dot_git| dot_git.exists())?;
    Some(canonical_key(dot_git.parent()?))
}

/// The git working tree root and shared git directory (common across worktrees)
/// holding `folder`.
fn git_place(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = folder.ancestors().map(|dir| dir.join(".git")).find(|dot_git| dot_git.exists())?;
    let worktree_root = canonical_key(dot_git.parent()?);
    if dot_git.is_dir() {
        return Some((worktree_root, canonical_key(&dot_git)));
    }
    // A worktree's `.git` is a file naming its git directory, whose
    // `commondir` names the repository's.
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let git_dir = dot_git.parent()?.join(text.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(git_dir.join("commondir")).map_or_else(|_| git_dir.clone(), |dir| git_dir.join(dir.trim()));
    Some((worktree_root, canonical_key(&common)))
}

/// What a task is working on.
#[derive(Default)]
pub(super) struct Work {
    pub place: Option<Place>,
    /// What the user asked of it last.
    pub ask: String,
    /// Its lead's latest tool call.
    pub now: String,
    /// The files its agents changed, by canonical path, and who changed
    /// each last.
    changed: Vec<(PathBuf, Arc<str>)>,
    /// Files it was told another task (its run) changed too.
    noted: HashSet<(PathBuf, u64)>,
    /// And a task of another dove process (its session).
    noted_distant: HashSet<(PathBuf, String)>,
    /// The other tasks its lead was last told of, and what they were asked.
    pub introduced: Vec<(Arc<str>, String)>,
}

/// What a task at work says of itself to the tasks of other dove processes.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Posting {
    pub project: String,
    pub folder: String,
    pub ask: String,
    /// The files it changed, a line each.
    pub files: String,
    /// Its agents at work, without its lead.
    pub agents: usize,
}

/// A task at work in another dove process.
pub(super) struct Distant {
    pub session: String,
    pub agents: usize,
    pub work: Work,
}

impl Distant {
    pub fn new(session: String, posting: Posting) -> Self {
        let by: Arc<str> = session.as_str().into();
        let work = Work {
            place: Some(Place { folder: posting.folder.into(), project: posting.project.into(), repo_root: None }),
            ask: posting.ask,
            changed: posting.files.lines().map(|file| (file.into(), by.clone())).collect(),
            ..Work::default()
        };
        Self { session, agents: posting.agents, work }
    }
}

impl Work {
    /// What the tasks of other dove processes read of it.
    pub fn posting(&self, agents: usize) -> Option<Posting> {
        let place = self.place.as_ref()?;
        let files: Vec<_> = self.changed.iter().map(|(file, _)| file.to_string_lossy()).collect();
        Some(Posting {
            project: place.project.to_string_lossy().into_owned(),
            folder: place.folder.to_string_lossy().into_owned(),
            ask: self.ask.clone(),
            files: files.join("\n"),
            agents,
        })
    }

    /// Those of `files`, which it changed, that `other` changed too and that
    /// it hasn't been told of; now it is.
    pub fn meet(&mut self, files: &[PathBuf], other: &Distant) -> Vec<PathBuf> {
        let mut shared = other.work.shared_with(files, 0);
        shared.retain(|file| self.noted_distant.insert((file.clone(), other.session.clone())));
        shared
    }

    /// The user asked `prompt` of it. Returns whether the recorded ask changed.
    pub fn asked(&mut self, prompt: &str) -> bool {
        if self.ask.is_empty() || prompt.split_whitespace().nth(ASK_WORDS - 1).is_some() {
            let next = prompt.trim();
            if self.ask != next {
                next.clone_into(&mut self.ask);
                return true;
            }
        }
        false
    }

    /// Reset per-run state while keeping the session's working folder/project
    /// and neighbor introductions.
    pub fn clear_run(&mut self) {
        self.ask.clear();
        self.now.clear();
        self.changed.clear();
        self.noted.clear();
        self.noted_distant.clear();
    }

    /// `by` changed `files` (canonical paths): those another of its agents
    /// changed last, and whether `self.changed` was modified (a new file was
    /// added or an existing file's last author changed).
    pub fn record(&mut self, by: &Arc<str>, files: &[PathBuf]) -> (Vec<(PathBuf, Arc<str>)>, bool) {
        let mut others = Vec::new();
        let mut modified = false;
        for file in files {
            match self.changed.iter_mut().find(|(path, _)| path == file) {
                Some((_, last)) if last != by => {
                    others.push((file.clone(), std::mem::replace(last, by.clone())));
                    modified = true;
                }
                Some(_) => {}
                None => {
                    self.changed.push((file.clone(), by.clone()));
                    modified = true;
                }
            }
        }
        (others, modified)
    }

    /// Those of `files` it changed and hasn't been told that `other` did.
    pub fn shared_with(&self, files: &[PathBuf], other: u64) -> Vec<PathBuf> {
        let shared =
            |file: &&PathBuf| self.changed.iter().any(|(path, _)| path == *file) && !self.noted.contains(&((*file).clone(), other));
        files.iter().filter(shared).cloned().collect()
    }

    /// It is told that `other` changed `files` too.
    pub fn note(&mut self, files: &[PathBuf], other: u64) {
        self.noted.extend(files.iter().map(|file| (file.clone(), other)));
    }

    /// The files it changed, as [`Self::shown`].
    pub fn files(&self) -> Vec<String> {
        self.changed.iter().map(|(path, _)| self.shown(path)).collect()
    }

    /// Those its agent `name` changed last.
    pub fn files_of(&self, name: &str) -> Vec<String> {
        self.changed.iter().filter(|(_, by)| **by == *name).map(|(path, _)| self.shown(path)).collect()
    }

    /// Those its agent `name` changed last, relative to `root` (with `/`)
    /// when inside it, or the canonical path when outside.
    pub fn files_of_in(&self, name: &str, root: &Path) -> Vec<String> {
        self.changed
            .iter()
            .filter(|(_, by)| **by == *name)
            .map(|(path, _)| {
                let shown = path.strip_prefix(root).ok().filter(|rel| !rel.as_os_str().is_empty()).unwrap_or(path);
                shown.to_string_lossy().replace('\\', "/")
            })
            .collect()
    }

    /// Which of its agents changed `file` last: a path as a review names it,
    /// maybe with lines (`src/lib.rs:40-52`).
    pub fn author(&self, file: &str) -> Option<&Arc<str>> {
        let mut file = file.trim();
        while let Some((path, lines)) = file.rsplit_once(':') {
            if lines.is_empty() || !lines.chars().all(|c| c.is_ascii_digit() || c == '-') {
                break;
            }
            file = path;
        }
        let file = canonical_key(&self.place.as_ref().map_or_else(PathBuf::new, |place| place.folder.clone()).join(file));
        self.changed.iter().find(|(path, _)| *path == file).map(|(_, by)| by)
    }

    /// `file` relative to its working folder, with `/`.
    pub fn shown(&self, file: &Path) -> String {
        let inside = self.place.as_ref().and_then(|place| file.strip_prefix(&place.folder).ok());
        inside.unwrap_or(file).to_string_lossy().replace('\\', "/")
    }

    /// Whether it works on the same project as `other`.
    pub fn same_project(&self, other: &Self) -> bool {
        matches!((&self.place, &other.place), (Some(mine), Some(theirs)) if mine.project == theirs.project)
    }

    /// `, in <folder>` when it works in another folder of the project than
    /// `other` (a worktree).
    pub fn elsewhere(&self, other: &Self) -> String {
        match (&self.place, &other.place) {
            (Some(mine), Some(theirs)) if mine.folder != theirs.folder => {
                format!(", in {}", mine.folder.to_string_lossy().replace('\\', "/"))
            }
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_short_reply_does_not_hide_what_a_task_is_about() {
        let mut work = Work::default();
        work.asked("ok");
        assert_eq!(work.ask, "ok", "better than nothing");
        work.asked("Add a dark theme to the settings page");
        work.asked("yes, go on");
        assert_eq!(work.ask, "Add a dark theme to the settings page");
        work.asked("Now write the tests for it");
        assert_eq!(work.ask, "Now write the tests for it");
    }

    #[test]
    fn worktrees_of_one_repository_are_one_project() {
        let dir = std::env::temp_dir().join(format!("dove-place-{}", uuid::Uuid::now_v7()));
        let (main, tree, plain) = (dir.join("main"), dir.join("tree"), dir.join("plain"));
        let git_dir = main.join(".git/worktrees/tree");
        for folder in [&git_dir, &main.join("src"), &tree, &plain] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
        std::fs::write(git_dir.join("commondir"), "../..\n").unwrap();
        let (at_main, at_src, at_tree) = (Place::of(&main), Place::of(&main.join("src")), Place::of(&tree));
        assert_eq!(at_main.project, at_tree.project);
        assert_eq!(at_main.project, at_src.project);
        assert_ne!(at_main.folder, at_tree.folder);
        assert_eq!(Place::of(&plain).project, Place::of(&plain).folder, "no repository: the folder is the project");
        // Live Share repo scoping: main + src match main, separate worktree and plain folder do not.
        assert!(at_main.matches_root(&main));
        assert!(at_src.matches_root(&main));
        assert!(!at_tree.matches_root(&main));
        assert!(at_tree.matches_root(&tree));
        assert!(!Place::of(&plain).matches_root(&main));
        assert!(Place::of(&plain).matches_root(&plain));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
