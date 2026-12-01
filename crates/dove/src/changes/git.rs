//! Git's changes as change sets: the working tree against the index, the
//! index against `HEAD`, everything local against `HEAD`, a commit against
//! its first parent, a branch against where it left another, and two
//! revisions outright. Each lists its paths through `dove-git` and names,
//! for either side of a file, the blob or the file on disk that holds it.

use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use anyhow::anyhow;
use dove_git::{
    ChangeKind,
    compare::{self, ChangedPath, Side, Version},
    patch::{self, FileChange, FileDiff},
};
use gpui_kit::{Context, SharedString, Task};

use super::{
    Actions, ChangeFile, ChangeSet, FileDraft, FileId, FileStatus, GONE, LoadState, Loaded, Origin, TextSource,
    parts::{Onto, files_named},
};

/// What of a repository is compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitCompare {
    /// The files on disk against the index, untracked files included: what
    /// is not staged.
    WorkingTree,
    /// The index against `HEAD`: what is staged.
    Staged,
    /// The files on disk against `HEAD`: everything not committed.
    Local,
    /// A commit against its first parent; a root commit against nothing.
    Commit(String),
    /// `head` against the commit where it left `base` (their merge-base): a
    /// branch's own work.
    Branch { head: String, base: String },
    /// `new` against `old`, as they are.
    Revisions { old: String, new: String },
}

impl GitCompare {
    /// What can be said of the comparison before the repository is read.
    fn labels(&self) -> (String, String) {
        match self {
            GitCompare::WorkingTree => ("Working tree".into(), "the index".into()),
            GitCompare::Staged => ("Staged".into(), "HEAD".into()),
            GitCompare::Local => ("Local changes".into(), "HEAD".into()),
            GitCompare::Commit(revision) => (revision.clone(), "its parent".into()),
            GitCompare::Branch { head, base } => (head.clone(), format!("where it left {base}")),
            GitCompare::Revisions { old, new } => (new.clone(), old.clone()),
        }
    }
}

/// A repository's comparison as the source of a change set.
pub(super) struct GitOrigin {
    root: Arc<Path>,
    compare: GitCompare,
}

impl GitOrigin {
    /// The work that reads the comparison, for a background thread.
    pub(super) fn job(&self) -> Box<dyn FnOnce() -> anyhow::Result<Loaded> + Send> {
        let (root, compare) = (self.root.clone(), self.compare.clone());
        Box::new(move || load(&root, &compare))
    }

    pub(super) fn root(&self) -> &Arc<Path> {
        &self.root
    }

    /// How a patch of part of a file is made for this comparison; `None`
    /// for one whose files are acted on whole (everything local against
    /// `HEAD` has the index between its two sides) or not at all.
    pub(super) fn onto(&self) -> Option<Onto> {
        match self.compare {
            GitCompare::WorkingTree => Some(Onto::Index),
            GitCompare::Staged => Some(Onto::Staged),
            _ => None,
        }
    }
}

pub(super) fn short(id: &str) -> &str {
    &id[..id.len().min(7)]
}

/// A file on disk as it is now, to notice it changed: its size and when it
/// was last written.
pub(super) fn disk_stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// Where the version of `path` on `side` is read from.
fn source(root: &Arc<Path>, side: &Side, version: Option<&Version>, path: Option<&str>) -> TextSource {
    let (Some(version), Some(path)) = (version, path) else {
        return TextSource::Missing;
    };
    if version.is_submodule() {
        // A submodule is a commit, not a file: it reads as git prints it.
        return match &version.id {
            Some(id) => TextSource::Memory(format!("Subproject commit {id}\n").into()),
            None => TextSource::Unknown,
        };
    }
    if *side == Side::Workdir {
        return TextSource::Disk(root.join(path));
    }
    let (root, path) = (root.clone(), Arc::<str>::from(path));
    match (&version.id, side) {
        (Some(id), _) => TextSource::Blob { root, id: id.as_str().into() },
        (None, Side::Index) => TextSource::Index { root, path },
        (None, Side::Head) => TextSource::Revision { root, revision: "HEAD".into(), path },
        (None, Side::Revision(revision)) => TextSource::Revision { root, revision: revision.as_str().into(), path },
        (None, Side::Nothing | Side::Workdir) => TextSource::Missing,
    }
}

/// The changed `paths` between `old` and `new` of the repository at `root`
/// as files of a change set.
pub(super) fn drafts(root: &Arc<Path>, paths: &[ChangedPath], old: &Side, new: &Side) -> Vec<FileDraft> {
    paths
        .iter()
        .map(|path| {
            let status = match path.kind {
                ChangeKind::Added | ChangeKind::Untracked => FileStatus::Added,
                ChangeKind::Modified => FileStatus::Modified,
                ChangeKind::Deleted => FileStatus::Deleted,
                // A rename always comes with its score.
                ChangeKind::Renamed => FileStatus::Renamed { similarity: path.similarity.unwrap_or_default() },
                ChangeKind::TypeChange => FileStatus::TypeChanged,
                ChangeKind::Conflicted => FileStatus::Conflicted,
            };
            let absolute = |relative: &Option<String>| relative.as_deref().map(|relative| root.join(relative));
            let on_disk = (*new == Side::Workdir).then(|| root.join(path.path()));
            let mut hasher = DefaultHasher::new();
            (path.kind, path.similarity, &path.old_path).hash(&mut hasher);
            for version in [&path.old, &path.new] {
                version.as_ref().map(|version| (&version.id, version.mode)).hash(&mut hasher);
            }
            // The file on disk has no blob id to tell it changed.
            on_disk.as_deref().and_then(disk_stamp).hash(&mut hasher);
            FileDraft {
                old_path: absolute(&path.old_path),
                new_path: absolute(&path.new_path),
                display: path.path().to_string(),
                old_display: path.old_path.clone().filter(|_| path.kind == ChangeKind::Renamed),
                status,
                agents: Vec::new(),
                editing: None,
                old: source(root, old, path.old.as_ref(), path.old_path.as_deref()),
                new: source(root, new, path.new.as_ref(), path.new_path.as_deref()),
                disk: on_disk,
                signature: hasher.finish(),
            }
        })
        .collect()
}

/// Read `compare` of the repository at `root`: resolve what it names, then
/// list the paths that differ.
pub(super) fn load(root: &Arc<Path>, compare: &GitCompare) -> anyhow::Result<Loaded> {
    let (title, against) = compare.labels();
    let (title, against, old, new) = match compare {
        GitCompare::WorkingTree => (title, against, Side::Index, Side::Workdir),
        GitCompare::Staged => (title, against, Side::Head, Side::Index),
        GitCompare::Local => (title, against, Side::Head, Side::Workdir),
        GitCompare::Commit(revision) => {
            let id = compare::resolve(root, revision)?;
            let detail = dove_git::log::commit_detail(root, &id)?;
            let summary = detail.message.lines().next().unwrap_or_default();
            let title = format!("{} {summary}", short(&id)).trim_end().to_string();
            match detail.parents.first() {
                Some(parent) => (title, format!("its parent {}", short(parent)), Side::Revision(parent.clone()), Side::Revision(id)),
                None => (title, "nothing (the first commit)".to_string(), Side::Nothing, Side::Revision(id)),
            }
        }
        GitCompare::Branch { head, base } => {
            // The tip is pinned first, so the base and the files are of the
            // same commit even if the branch moves meanwhile.
            let tip = compare::resolve(root, head)?;
            let fork = compare::merge_base(root, &tip, base)?.ok_or_else(|| anyhow!("{head} and {base} share no history"))?;
            (title, format!("where it left {base} ({})", short(&fork)), Side::Revision(fork), Side::Revision(tip))
        }
        GitCompare::Revisions { old, new } => {
            (title, against, Side::Revision(compare::resolve(root, old)?), Side::Revision(compare::resolve(root, new)?))
        }
    };
    let (paths, later) = compare::compare_first(root, &old, &new)?;
    let paired = later.then(|| {
        let (root, old, new) = (root.clone(), old.clone(), new.clone());
        Box::new(move || Ok(drafts(&root, &compare::compare(&root, &old, &new)?, &old, &new))) as Box<dyn FnOnce() -> anyhow::Result<Vec<FileDraft>> + Send>
    });
    Ok(Loaded {
        title,
        against,
        drafts: drafts(root, &paths, &old, &new),
        paired,
    })
}

/// What discarding `file` from the working tree takes, in the shape
/// [`patch::discard_file`] works on: a moved file is its new path removed
/// and its old one restored.
fn discards(file: &ChangeFile) -> Vec<FileDiff> {
    let diff = |old: Option<&str>, new: Option<&str>, change| FileDiff {
        old_path: old.map(str::to_owned),
        new_path: new.map(str::to_owned),
        change,
        new_mode: None,
        hunks: Vec::new(),
    };
    let path = &*file.display;
    match (file.status, file.old_display.as_deref()) {
        (FileStatus::Renamed { .. }, Some(old)) => vec![
            diff(None, Some(path), FileChange::Added),
            diff(Some(old), None, FileChange::Deleted),
        ],
        (FileStatus::Added, _) => vec![diff(None, Some(path), FileChange::Added)],
        (FileStatus::Deleted, _) => vec![diff(Some(path), None, FileChange::Deleted)],
        _ => vec![diff(Some(path), Some(path), FileChange::Modified)],
    }
}

impl ChangeSet {
    /// `compare` of the repository at `root` (its working-tree root). The
    /// files are listed off the UI thread; until then the set is
    /// [`LoadState::Loading`].
    pub fn git(root: PathBuf, compare: GitCompare, cx: &mut Context<Self>) -> Self {
        let actions = match compare {
            GitCompare::WorkingTree | GitCompare::Local => Actions::StageDiscard,
            GitCompare::Staged => Actions::Unstage,
            GitCompare::Commit(_) | GitCompare::Branch { .. } | GitCompare::Revisions { .. } => Actions::None,
        };
        let (title, against) = compare.labels();
        let origin = GitOrigin { root: Arc::from(root), compare };
        let mut this = Self::new(Origin::Git(origin), actions, LoadState::Loading, title, against);
        this.reload(cx);
        this
    }

    /// The files an action on `file` (or on the whole change) covers.
    pub(super) fn acted_on(&self, file: Option<FileId>) -> Result<Vec<&ChangeFile>, SharedString> {
        match file {
            Some(id) => Ok(vec![self.table.file(id).ok_or(GONE)?]),
            None => Ok(self.table.files().iter().collect()),
        }
    }

    /// The repository of a git change that allows `needed`, and the paths
    /// (as git names them, both ends of a rename) an action on `file` covers.
    fn git_target(&self, file: Option<FileId>, needed: Actions, verb: &str) -> Result<(Arc<Path>, Vec<String>), SharedString> {
        let Origin::Git(origin) = &self.origin else {
            return Err(format!("Only git's changes can be {verb}.").into());
        };
        if self.actions != needed {
            return Err(format!("{} can't be {verb}.", self.title).into());
        }
        Ok((origin.root.clone(), relative_paths(&self.acted_on(file)?)))
    }

    /// Stage one file, or every file of the change (`None`).
    pub fn stage(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        match self.git_target(file, Actions::StageDiscard, "staged") {
            Ok((root, paths)) => self.act(move || dove_git::stage(&root, &paths).map_err(|err| format!("{err:#}")), cx),
            Err(err) => Task::ready(Err(err)),
        }
    }

    /// Take one file, or every file of the change (`None`), out of the
    /// index.
    pub fn unstage(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        match self.git_target(file, Actions::Unstage, "unstaged") {
            Ok((root, paths)) => self.act(move || dove_git::unstage(&root, &paths).map_err(|err| format!("{err:#}")), cx),
            Err(err) => Task::ready(Err(err)),
        }
    }

    /// Throw away the change to one file, or to every file (`None`). The
    /// working tree's files go back to what the index has (an untracked
    /// file is deleted); everything local goes back to `HEAD`, index and
    /// disk both. What the files held is kept, so the discard can be taken
    /// back ([`Self::put_back`]).
    pub fn discard(&mut self, file: Option<FileId>, cx: &mut Context<Self>) -> Task<Result<(), SharedString>> {
        let (root, paths) = match self.git_target(file, Actions::StageDiscard, "discarded") {
            Ok(target) => target,
            Err(err) => return Task::ready(Err(err)),
        };
        let files = match self.acted_on(file) {
            Ok(files) => files,
            Err(err) => return Task::ready(Err(err)),
        };
        let what = files_named(&files);
        let mut written: Vec<PathBuf> = files.iter().flat_map(|file| file.new_path.iter().chain(&file.old_path)).cloned().collect();
        written.dedup();
        if matches!(&self.origin, Origin::Git(origin) if origin.compare == GitCompare::Local) {
            return self.act_discarding(what, written, move || dove_git::restore(&root, "HEAD", &paths).map_err(|err| format!("{err:#}")), cx);
        }
        let diffs: Vec<FileDiff> = files.into_iter().flat_map(discards).collect();
        self.act_discarding(
            what,
            written,
            move || {
                for diff in &diffs {
                    patch::discard_file(&root, diff).map_err(|err| format!("{err:#}"))?;
                }
                Ok(())
            },
            cx,
        )
    }
}

/// The paths of `files` relative to their root, both ends of a rename.
pub(super) fn relative_paths(files: &[&ChangeFile]) -> Vec<String> {
    files
        .iter()
        .flat_map(|file| std::iter::once(&file.display).chain(&file.old_display))
        .map(|path| path.to_string())
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::changes::{Readers, SideText, read_side};
    use core::prelude::v1::test;
    use std::fs;

    pub(in crate::changes) fn git(root: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git").current_dir(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    pub(in crate::changes) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-changes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.name", "Dove Test"]);
        git(&dir, &["config", "user.email", "dove@example.com"]);
        git(&dir, &["config", "core.autocrlf", "false"]);
        dir
    }

    pub(in crate::changes) fn commit_all(root: &Path, message: &str) -> String {
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", message]);
        git(root, &["rev-parse", "HEAD"])
    }

    /// `(display, status, old text, new text)` of each file, in git's order.
    pub(in crate::changes) fn shown(loaded: &Loaded) -> Vec<(String, FileStatus, Option<String>, Option<String>)> {
        let mut readers = Readers::default();
        let mut text = |source: &TextSource| match read_side(source, &mut readers).unwrap() {
            SideText::Text(text) => Some(text.to_string()),
            SideText::Absent => None,
            other => panic!("not text: {other:?}"),
        };
        loaded
            .drafts
            .iter()
            .map(|draft| (draft.display.clone(), draft.status, text(&draft.old), text(&draft.new)))
            .collect()
    }

    fn file(path: &str, status: FileStatus, old: Option<&str>, new: Option<&str>) -> (String, FileStatus, Option<String>, Option<String>) {
        (path.to_string(), status, old.map(str::to_owned), new.map(str::to_owned))
    }

    #[test]
    fn a_branch_and_a_commit_open_with_both_whole_files() {
        let dir = scratch("history");
        let root: Arc<Path> = Arc::from(dir.as_path());
        let body: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(dir.join("old.rs"), &body).unwrap();
        let first = commit_all(&dir, "first");
        git(&dir, &["checkout", "-q", "-b", "feature"]);
        fs::write(dir.join("a.txt"), "one\n2\n").unwrap();
        fs::write(dir.join("b.txt"), "b\n").unwrap();
        fs::rename(dir.join("old.rs"), dir.join("new.rs")).unwrap();
        let work = commit_all(&dir, "feature work\n\nWith a body.");
        git(&dir, &["checkout", "-q", "main"]);
        fs::write(dir.join("c.txt"), "c\n").unwrap();
        commit_all(&dir, "main moves on");

        // The branch against where it left main: its own work, not main's.
        let branch = load(&root, &GitCompare::Branch { head: "feature".into(), base: "main".into() }).unwrap();
        assert_eq!(branch.title, "feature");
        assert_eq!(branch.against, format!("where it left main ({})", short(&first)));
        let files = vec![
            file("a.txt", FileStatus::Modified, Some("one\ntwo\n"), Some("one\n2\n")),
            file("b.txt", FileStatus::Added, None, Some("b\n")),
            file("new.rs", FileStatus::Renamed { similarity: 100 }, Some(&body), Some(&body)),
        ];
        assert_eq!(shown(&branch), files);
        let renamed = &branch.drafts[2];
        assert_eq!(renamed.old_display.as_deref(), Some("old.rs"));
        assert_eq!((renamed.old_path.clone(), renamed.new_path.clone()), (Some(dir.join("old.rs")), Some(dir.join("new.rs"))));
        // History is not a file on disk to write to.
        assert!(branch.drafts.iter().all(|draft| draft.disk.is_none()));

        // The commit against its parent is the same change here.
        let commit = load(&root, &GitCompare::Commit("feature".into())).unwrap();
        assert_eq!(commit.title, format!("{} feature work", short(&work)));
        assert_eq!(commit.against, format!("its parent {}", short(&first)));
        assert_eq!(shown(&commit), files);
        // The first commit is against nothing: every file is new.
        let root_commit = load(&root, &GitCompare::Commit(first.clone())).unwrap();
        assert_eq!(root_commit.against, "nothing (the first commit)");
        assert_eq!(
            shown(&root_commit),
            vec![
                file("a.txt", FileStatus::Added, None, Some("one\ntwo\n")),
                file("old.rs", FileStatus::Added, None, Some(&body)),
            ]
        );
        // Two revisions outright: main's file shows as removed by feature.
        let direct = load(&root, &GitCompare::Revisions { old: "main".into(), new: "feature".into() }).unwrap();
        assert_eq!(direct.drafts.len(), 4);
        assert!(load(&root, &GitCompare::Commit("nowhere".into())).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_working_tree_the_index_and_everything_local() {
        let dir = scratch("local");
        let root: Arc<Path> = Arc::from(dir.as_path());
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        fs::write(dir.join("gone.txt"), "bye\n").unwrap();
        commit_all(&dir, "base");
        fs::write(dir.join("a.txt"), "one\nstaged\n").unwrap();
        git(&dir, &["add", "a.txt"]);
        fs::write(dir.join("a.txt"), "one\nstaged\ndisk\n").unwrap();
        fs::remove_file(dir.join("gone.txt")).unwrap();
        fs::write(dir.join("new.txt"), "new\n").unwrap();

        let worktree = load(&root, &GitCompare::WorkingTree).unwrap();
        assert_eq!((worktree.title.as_str(), worktree.against.as_str()), ("Working tree", "the index"));
        assert_eq!(
            shown(&worktree),
            vec![
                file("a.txt", FileStatus::Modified, Some("one\nstaged\n"), Some("one\nstaged\ndisk\n")),
                file("gone.txt", FileStatus::Deleted, Some("bye\n"), None),
                file("new.txt", FileStatus::Added, None, Some("new\n")),
            ]
        );
        assert_eq!(worktree.drafts[0].disk, Some(dir.join("a.txt")));
        assert_eq!(worktree.drafts[0].new, TextSource::Disk(dir.join("a.txt")));
        assert!(matches!(worktree.drafts[0].old, TextSource::Blob { .. }));

        let staged = load(&root, &GitCompare::Staged).unwrap();
        assert_eq!(shown(&staged), vec![file("a.txt", FileStatus::Modified, Some("one\n"), Some("one\nstaged\n"))]);
        let local = load(&root, &GitCompare::Local).unwrap();
        assert_eq!(shown(&local)[0], file("a.txt", FileStatus::Modified, Some("one\n"), Some("one\nstaged\ndisk\n")));
        assert_eq!(local.drafts.len(), 3);

        // Read again with nothing changed: every signature is the same. A
        // file written since has a new one, and only that file.
        let signatures = |loaded: &Loaded| loaded.drafts.iter().map(|draft| draft.signature).collect::<Vec<_>>();
        let again = load(&root, &GitCompare::WorkingTree).unwrap();
        assert_eq!(signatures(&worktree), signatures(&again));
        fs::write(dir.join("new.txt"), "new and longer\n").unwrap();
        let after = load(&root, &GitCompare::WorkingTree).unwrap();
        assert_eq!(signatures(&after)[..2], signatures(&worktree)[..2]);
        assert_ne!(signatures(&after)[2], signatures(&worktree)[2]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discarding_a_moved_file_removes_the_new_path_and_restores_the_old() {
        let mut table = crate::changes::FileTable::default();
        let draft = |display: &str, old_display: Option<&str>, status| FileDraft {
            old_path: None,
            new_path: None,
            display: display.into(),
            old_display: old_display.map(str::to_owned),
            status,
            agents: Vec::new(),
            editing: None,
            old: TextSource::Missing,
            new: TextSource::Missing,
            disk: None,
            signature: 0,
        };
        table.apply(vec![
            draft("b.rs", Some("a.rs"), FileStatus::Renamed { similarity: 90 }),
            draft("c.rs", None, FileStatus::Deleted),
            draft("d.rs", None, FileStatus::Modified),
        ]);
        let files: Vec<&ChangeFile> = table.files().iter().collect();
        assert_eq!(relative_paths(&files), ["b.rs", "a.rs", "c.rs", "d.rs"]);
        let plan: Vec<(Option<String>, Option<String>, FileChange)> = files
            .iter()
            .flat_map(|file| discards(file))
            .map(|diff| (diff.old_path, diff.new_path, diff.change))
            .collect();
        assert_eq!(
            plan,
            vec![
                (None, Some("b.rs".into()), FileChange::Added),
                (Some("a.rs".into()), None, FileChange::Deleted),
                (Some("c.rs".into()), None, FileChange::Deleted),
                (Some("d.rs".into()), Some("d.rs".into()), FileChange::Modified),
            ]
        );
    }
}
