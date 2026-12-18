//! Whole comparisons: every path that differs between two states of the
//! repository (a tree, the index, the files on disk), with renames found and
//! scored, and the complete content of either version of a file.
//!
//! [`crate::patch`] parses `git diff` text, which carries three lines of
//! context and so can never show a whole file. A comparison here names the
//! changed paths and the blob of each version; a view reads both versions in
//! full ([`blob_content`], [`index_content`], [`revision_content`], or a
//! [`Reader`] for many at once) and diffs them itself.

use std::{collections::HashMap, fs, io, io::Read as _, path::Path};

use anyhow::{Context as _, Result, anyhow, bail};
use git2::{Delta, Diff, DiffFile, DiffFindOptions, DiffFormat, DiffOptions, ErrorCode, Oid, Repository, Tree};

use crate::{ChangeKind, open};

/// One state of the repository's files.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// No files at all: what a root commit is compared against.
    Nothing,
    /// The tree of `HEAD`; no files while the branch has no commit yet.
    Head,
    /// The tree of a revision: an id, a branch, a tag, `HEAD~2`.
    Revision(String),
    /// The index.
    Index,
    /// The files on disk, untracked ones included.
    Workdir,
}

impl Side {
    fn is_tree(&self) -> bool {
        matches!(self, Side::Nothing | Side::Head | Side::Revision(_))
    }
}

/// One version of a changed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// The id of its blob; `None` for a file on disk git has not hashed.
    pub id: Option<String>,
    /// The entry's mode: `0o100644`, `0o100755`, `0o120000` (a link) or
    /// `0o160000` (a submodule's commit).
    pub mode: u32,
}

impl Version {
    /// Whether this is a submodule's commit rather than a file: `id` then
    /// names a commit of the submodule, and there is no blob to read.
    pub fn is_submodule(&self) -> bool {
        self.mode == 0o160000
    }
}

/// A path that differs between the two sides, relative to the repository
/// root with `/` separators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedPath {
    /// Where the file was; `None` when the old side does not have it.
    pub old_path: Option<String>,
    /// Where the file is; `None` when the new side does not have it.
    pub new_path: Option<String>,
    /// [`ChangeKind::Untracked`] for a file on disk the index does not know.
    pub kind: ChangeKind,
    /// For a rename, how alike the two versions are, in percent (50 to 100).
    pub similarity: Option<u8>,
    pub old: Option<Version>,
    pub new: Option<Version>,
}

impl ChangedPath {
    /// The path the file goes by now (its old one when it is gone).
    pub fn path(&self) -> &str {
        self.new_path.as_deref().or(self.old_path.as_deref()).unwrap_or("")
    }
}

/// The complete content of one version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    Text(String),
    /// Not text by [`dove_diff::is_binary`], the rule the diff itself uses.
    Binary {
        size: u64,
    },
}

impl Content {
    /// `bytes` as text when they are text.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let probe_len = bytes.len().min(FILE_PROBE);
        let whole = match std::str::from_utf8(&bytes[..probe_len]) {
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            _ => probe_len,
        };
        if dove_diff::is_binary(&bytes[..whole]) || bytes.contains(&0) {
            return Content::Binary { size: bytes.len() as u64 };
        }
        match String::from_utf8(bytes) {
            Ok(text) => Content::Text(text),
            Err(err) => Content::Binary { size: err.as_bytes().len() as u64 },
        }
    }

    /// Borrowed blob bytes as text without allocating a `Vec<u8>` for binary blobs.
    fn from_slice(bytes: &[u8]) -> Self {
        let probe_len = bytes.len().min(FILE_PROBE);
        let whole = match std::str::from_utf8(&bytes[..probe_len]) {
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            _ => probe_len,
        };
        if dove_diff::is_binary(&bytes[..whole]) || bytes.contains(&0) {
            return Content::Binary { size: bytes.len() as u64 };
        }
        match std::str::from_utf8(bytes) {
            Ok(text) => Content::Text(text.to_owned()),
            Err(_) => Content::Binary { size: bytes.len() as u64 },
        }
    }
}

/// How much of a file on disk is read before asking whether it is text.
const FILE_PROBE: usize = 64 * 1024;

/// The content of the file at `path`. A large file that is not text is
/// recognised from its start and not read whole (an untracked video or
/// model is common in a working tree): text never starts with bytes that
/// are not text.
pub fn file_content(path: &Path) -> io::Result<Content> {
    let mut file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref().take(FILE_PROBE as u64).read_to_end(&mut bytes)?;
    if bytes.len() == FILE_PROBE {
        // More may follow; a character cut in half by the probe's end is
        // not held against what was read.
        let whole = match std::str::from_utf8(&bytes) {
            Err(err) if err.error_len().is_none() => err.valid_up_to(),
            _ => bytes.len(),
        };
        if dove_diff::is_binary(&bytes[..whole]) {
            return Ok(Content::Binary { size: file.metadata()?.len() });
        }
        file.read_to_end(&mut bytes)?;
    }
    Ok(Content::from_bytes(bytes))
}

/// The tree of a tree side; `None` for no files.
fn tree_of<'repo>(repo: &'repo Repository, side: &Side) -> Result<Option<Tree<'repo>>> {
    match side {
        Side::Nothing => Ok(None),
        Side::Head => match repo.head() {
            Ok(head) => Ok(Some(head.peel_to_tree()?)),
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => Ok(None),
            Err(err) => Err(err.into()),
        },
        Side::Revision(revision) => {
            let object = repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?;
            Ok(Some(object.peel_to_tree().with_context(|| format!("{revision} has no tree"))?))
        }
        Side::Index | Side::Workdir => bail!("the index and the working tree are not trees"),
    }
}

/// The diff from `old` to `new`, with each end of a rename still a deleted
/// and an added path.
fn unpaired_diff<'repo>(repo: &'repo Repository, old: &Side, new: &Side) -> Result<Diff<'repo>> {
    let mut options = DiffOptions::new();
    options.include_typechange(true);
    Ok(match (old, new) {
        (old, new) if old.is_tree() && new.is_tree() => {
            let (old, new) = (tree_of(repo, old)?, tree_of(repo, new)?);
            repo.diff_tree_to_tree(old.as_ref(), new.as_ref(), Some(&mut options))?
        }
        (old, Side::Index) if old.is_tree() => {
            let old = tree_of(repo, old)?;
            repo.diff_tree_to_index(old.as_ref(), None, Some(&mut options))?
        }
        (Side::Index, Side::Workdir) => {
            options.include_untracked(true).recurse_untracked_dirs(true);
            repo.diff_index_to_workdir(None, Some(&mut options))?
        }
        (old, Side::Workdir) if old.is_tree() => {
            options.include_untracked(true).recurse_untracked_dirs(true);
            let old = tree_of(repo, old)?;
            repo.diff_tree_to_workdir_with_index(old.as_ref(), Some(&mut options))?
        }
        _ => bail!("can't compare {old:?} with {new:?}"),
    })
}

/// How many paths of `diff` could be an end of a rename: the deleted ones
/// and the added ones, when there are both.
fn rename_candidates(diff: &Diff<'_>) -> usize {
    let (mut gone, mut new) = (0, 0);
    for delta in diff.deltas() {
        match delta.status() {
            Delta::Deleted => gone += 1,
            Delta::Added | Delta::Untracked => new += 1,
            _ => {}
        }
    }
    if gone == 0 || new == 0 { 0 } else { gone + new }
}

/// Pair the deleted paths of `diff` with the added ones that hold much the
/// same. libgit2 reads every candidate to score it, so this is what a
/// comparison of many added files costs.
fn pair_renames(diff: &mut Diff<'_>) -> Result<()> {
    if rename_candidates(diff) == 0 {
        return Ok(());
    }
    // A file moved on disk is a deleted path and an untracked one: pair
    // those too.
    let mut find = DiffFindOptions::new();
    find.renames(true).for_untracked(true);
    diff.find_similar(Some(&mut find))?;
    Ok(())
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn version(file: &DiffFile<'_>) -> Version {
    Version { id: (!file.id().is_zero()).then(|| file.id().to_string()), mode: u32::from(file.mode()) }
}

/// The score in a raw-format line's status column: `92` from
/// `:100644 100644 1111111 2222222 R092\told new`.
fn raw_score(line: &[u8]) -> Option<u8> {
    let head = line.split(|&byte| byte == b'\t').next()?;
    let status = head.rsplit(|&byte| byte == b' ').next()?;
    std::str::from_utf8(status.get(1..)?).ok()?.parse().ok()
}

/// Each rename's similarity, by its new path. git2 keeps a delta's score to
/// itself, so it is read from the raw format's status column, where libgit2
/// prints it for every renamed delta as git does.
fn rename_scores(diff: &Diff<'_>) -> Result<HashMap<String, u8>> {
    let mut scores = HashMap::new();
    diff.print(DiffFormat::Raw, |delta, _, line| {
        if delta.status() == Delta::Renamed
            && let Some(path) = delta.new_file().path()
            && let Some(score) = raw_score(line.content())
        {
            scores.insert(slashed(path), score);
        }
        true
    })?;
    Ok(scores)
}

/// The changed paths of `diff`.
fn list(diff: &Diff<'_>) -> Result<Vec<ChangedPath>> {
    let renamed = diff.deltas().any(|delta| delta.status() == Delta::Renamed);
    let scores = if renamed { rename_scores(diff)? } else { HashMap::new() };
    let mut paths = Vec::with_capacity(diff.deltas().len());
    for delta in diff.deltas() {
        let kind = match delta.status() {
            // Copies are not asked for; one would be a new file.
            Delta::Added | Delta::Copied => ChangeKind::Added,
            Delta::Deleted => ChangeKind::Deleted,
            Delta::Modified => ChangeKind::Modified,
            Delta::Renamed => ChangeKind::Renamed,
            Delta::Typechange => ChangeKind::TypeChange,
            Delta::Untracked => ChangeKind::Untracked,
            Delta::Conflicted => ChangeKind::Conflicted,
            Delta::Unmodified | Delta::Ignored | Delta::Unreadable => continue,
        };
        let (old_file, new_file) = (delta.old_file(), delta.new_file());
        let has_old = !matches!(kind, ChangeKind::Added | ChangeKind::Untracked);
        let has_new = kind != ChangeKind::Deleted;
        let old_path = old_file.path().filter(|_| has_old).map(slashed);
        let new_path = new_file.path().filter(|_| has_new).map(slashed);
        let similarity = match (kind, &new_path) {
            (ChangeKind::Renamed, Some(path)) => {
                Some(scores.get(path).copied().ok_or_else(|| anyhow!("no similarity was reported for the rename to {path}"))?)
            }
            _ => None,
        };
        paths.push(ChangedPath {
            old_path,
            new_path,
            kind,
            similarity,
            old: has_old.then(|| version(&old_file)),
            new: has_new.then(|| version(&new_file)),
        });
    }
    Ok(paths)
}

/// The paths that differ from `old` to `new`, renames found, in git's path
/// order. Trees compare with trees, a tree with the index or with the files
/// on disk (through the index, untracked files included), and the index with
/// the files on disk. No file's content is read unless a rename has to be
/// scored.
pub fn compare(root: &Path, old: &Side, new: &Side) -> Result<Vec<ChangedPath>> {
    let repo = open(root)?;
    let mut diff = unpaired_diff(&repo, old, new)?;
    pair_renames(&mut diff)?;
    list(&diff)
}

/// With more paths than this that could be an end of a rename,
/// [`compare_first`] lists before pairing them.
pub const RENAMES_AT_ONCE: usize = 64;

/// [`compare`] for a view that shows the list as soon as there is one. When
/// finding renames means reading more than [`RENAMES_AT_ONCE`] files (a
/// branch that adds a thousand files and deletes three: every added file is
/// read to score it against the deleted ones), the paths come back at once
/// with each end of a rename as a deleted and an added path, and `true`:
/// [`compare`] then gives the list with the renames paired.
pub fn compare_first(root: &Path, old: &Side, new: &Side) -> Result<(Vec<ChangedPath>, bool)> {
    let repo = open(root)?;
    let mut diff = unpaired_diff(&repo, old, new)?;
    let later = rename_candidates(&diff) > RENAMES_AT_ONCE;
    if !later {
        pair_renames(&mut diff)?;
    }
    Ok((list(&diff)?, later))
}

/// The commit `one` and `two` both descend from; `None` when their histories
/// are unrelated.
pub fn merge_base(root: &Path, one: &str, two: &str) -> Result<Option<String>> {
    let repo = open(root)?;
    let commit = |revision: &str| -> Result<Oid> {
        let object = repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?;
        Ok(object.peel_to_commit().with_context(|| format!("{revision} is not a commit"))?.id())
    };
    match repo.merge_base(commit(one)?, commit(two)?) {
        Ok(base) => Ok(Some(base.to_string())),
        Err(err) if err.code() == ErrorCode::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// The full id of the commit `revision` names.
pub fn resolve(root: &Path, revision: &str) -> Result<String> {
    let repo = open(root)?;
    let object = repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?;
    Ok(object.peel_to_commit().with_context(|| format!("{revision} is not a commit"))?.id().to_string())
}

/// Reads versions of files from a repository opened once, for a job that
/// reads many on one thread, or kept open between jobs (objects and refs
/// written since are found; the index is read again when it changed). It
/// holds the repository, so it must not be kept across awaits; the
/// functions below open one per call.
pub struct Reader {
    repo: Repository,
}

impl Reader {
    pub fn open(root: &Path) -> Result<Self> {
        Ok(Self { repo: open(root)? })
    }

    /// The bytes of blob `id`.
    pub fn blob(&self, id: &str) -> Result<Vec<u8>> {
        Ok(self.repo.find_blob(Oid::from_str(id)?)?.content().to_vec())
    }

    /// The bytes of `path`'s index entry; `None` when the index has none. A
    /// conflicted path has no merged entry: its "ours" entry is read.
    pub fn index(&self, path: &str) -> Result<Option<Vec<u8>>> {
        let mut index = self.repo.index()?;
        // A reader kept open has the index as it was when it first read it.
        index.read(false)?;
        let path = Path::new(path);
        let Some(entry) = index.get_path(path, 0).or_else(|| index.get_path(path, 2)) else {
            return Ok(None);
        };
        Ok(Some(self.repo.find_blob(entry.id)?.content().to_vec()))
    }

    /// The bytes of `path` in `revision`'s tree; `None` when it has no file
    /// there.
    pub fn revision(&self, revision: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let tree = self.repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?.peel_to_tree()?;
        let entry = match tree.get_path(Path::new(path)) {
            Ok(entry) => entry,
            Err(err) if err.code() == ErrorCode::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let object = entry.to_object(&self.repo)?;
        Ok(object.as_blob().map(|blob| blob.content().to_vec()))
    }
    /// The content of blob `id`, classifying binary blobs without copying them.
    pub fn blob_content(&self, id: &str) -> Result<Content> {
        let blob = self.repo.find_blob(Oid::from_str(id)?)?;
        Ok(Content::from_slice(blob.content()))
    }

    /// The content of `path`'s index entry without copying binary blobs.
    pub fn index_content(&self, path: &str) -> Result<Option<Content>> {
        let mut index = self.repo.index()?;
        index.read(false)?;
        let path = Path::new(path);
        let Some(entry) = index.get_path(path, 0).or_else(|| index.get_path(path, 2)) else {
            return Ok(None);
        };
        let blob = self.repo.find_blob(entry.id)?;
        Ok(Some(Content::from_slice(blob.content())))
    }

    /// The content of `path` in `revision`'s tree without copying binary blobs.
    pub fn revision_content(&self, revision: &str, path: &str) -> Result<Option<Content>> {
        let tree = self.repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?.peel_to_tree()?;
        let entry = match tree.get_path(Path::new(path)) {
            Ok(entry) => entry,
            Err(err) if err.code() == ErrorCode::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let object = entry.to_object(&self.repo)?;
        Ok(object.as_blob().map(|blob| Content::from_slice(blob.content())))
    }
}

/// The content of blob `id`.
pub fn blob_content(root: &Path, id: &str) -> Result<Content> {
    Reader::open(root)?.blob_content(id)
}

/// The content of `path`'s index entry (see [`Reader::index`]).
pub fn index_content(root: &Path, path: &str) -> Result<Option<Content>> {
    Reader::open(root)?.index_content(path)
}

/// The content of `path` in `revision`'s tree (see [`Reader::revision`]).
pub fn revision_content(root: &Path, revision: &str, path: &str) -> Result<Option<Content>> {
    Reader::open(root)?.revision_content(revision, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli;
    use core::prelude::v1::test;
    use std::{fs, path::PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-git-compare-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        cli::git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        cli::git(&dir, &["config", "user.name", "Dove Test"]).unwrap();
        cli::git(&dir, &["config", "user.email", "dove@example.com"]).unwrap();
        cli::git(&dir, &["config", "core.autocrlf", "false"]).unwrap();
        dir
    }

    fn commit_all(root: &Path, message: &str) -> String {
        cli::git(root, &["add", "-A"]).unwrap();
        cli::git(root, &["commit", "-q", "-m", message]).unwrap();
        cli::git(root, &["rev-parse", "HEAD"]).unwrap().trim().to_string()
    }

    fn numbered(lines: std::ops::RangeInclusive<u32>) -> String {
        lines.map(|n| format!("line {n}\n")).collect()
    }

    fn revision(id: &str) -> Side {
        Side::Revision(id.to_string())
    }

    /// `(kind, old path, new path)` of each changed path.
    fn summary(paths: &[ChangedPath]) -> Vec<(ChangeKind, Option<&str>, Option<&str>)> {
        paths.iter().map(|path| (path.kind, path.old_path.as_deref(), path.new_path.as_deref())).collect()
    }

    fn blob_of(version: &Option<Version>) -> String {
        version.as_ref().unwrap().id.clone().unwrap()
    }

    #[test]
    fn a_rename_between_commits_carries_its_similarity_and_both_blobs() {
        let root = scratch("rename");
        fs::write(root.join("old.rs"), numbered(1..=40)).unwrap();
        fs::write(root.join("moved.rs"), numbered(100..=120)).unwrap();
        let first = commit_all(&root, "first");
        fs::remove_file(root.join("old.rs")).unwrap();
        fs::write(root.join("new.rs"), numbered(1..=40).replace("line 7\n", "line seven\n")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::rename(root.join("moved.rs"), root.join("sub/moved.rs")).unwrap();
        let second = commit_all(&root, "second");

        let mut paths = compare(&root, &revision(&first), &revision(&second)).unwrap();
        paths.sort_by(|a, b| a.path().cmp(b.path()));
        assert_eq!(
            summary(&paths),
            vec![(ChangeKind::Renamed, Some("old.rs"), Some("new.rs")), (ChangeKind::Renamed, Some("moved.rs"), Some("sub/moved.rs")),]
        );
        let edited = paths[0].similarity.unwrap();
        assert!((80..100).contains(&edited), "an edited rename scores below 100, got {edited}");
        assert_eq!(paths[1].similarity, Some(100));

        // Each side's blob is the whole file.
        assert_eq!(blob_content(&root, &blob_of(&paths[0].old)).unwrap(), Content::Text(numbered(1..=40)));
        assert!(matches!(
            blob_content(&root, &blob_of(&paths[0].new)).unwrap(),
            Content::Text(text) if text.contains("line 6\nline seven\nline 8\n") && text.ends_with("line 40\n")
        ));
        assert_eq!(revision_content(&root, &first, "old.rs").unwrap(), Some(Content::Text(numbered(1..=40))));
        assert_eq!(revision_content(&root, &second, "old.rs").unwrap(), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn many_candidates_are_listed_first_and_paired_by_the_whole_comparison() {
        let root = scratch("first");
        fs::write(root.join("old.rs"), numbered(1..=40)).unwrap();
        fs::write(root.join("kept.rs"), numbered(1..=5)).unwrap();
        let first = commit_all(&root, "first");
        fs::rename(root.join("old.rs"), root.join("new.rs")).unwrap();
        let second = commit_all(&root, "second");
        // A few candidates: paired at once.
        let (paths, later) = compare_first(&root, &revision(&first), &revision(&second)).unwrap();
        assert!(!later);
        assert_eq!(summary(&paths), vec![(ChangeKind::Renamed, Some("old.rs"), Some("new.rs"))]);

        for file in 0..RENAMES_AT_ONCE {
            fs::write(root.join(format!("added_{file}.rs")), numbered(file as u32..=file as u32 + 9)).unwrap();
        }
        let third = commit_all(&root, "third");
        let (mut paths, later) = compare_first(&root, &revision(&first), &revision(&third)).unwrap();
        assert!(later);
        paths.retain(|path| !path.path().starts_with("added_"));
        paths.sort_by(|a, b| a.path().cmp(b.path()));
        assert_eq!(summary(&paths), vec![(ChangeKind::Added, None, Some("new.rs")), (ChangeKind::Deleted, Some("old.rs"), None)]);
        // The whole comparison pairs them.
        let paths = compare(&root, &revision(&first), &revision(&third)).unwrap();
        assert!(paths.iter().any(|path| path.kind == ChangeKind::Renamed && path.old_path.as_deref() == Some("old.rs")));
        assert_eq!(paths.len(), RENAMES_AT_ONCE + 1);

        // Nothing deleted: nothing can be a rename, and nothing waits.
        let (paths, later) = compare_first(&root, &revision(&second), &revision(&third)).unwrap();
        assert!(!later);
        assert_eq!(paths.len(), RENAMES_AT_ONCE);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn staged_unstaged_and_untracked_changes_are_told_apart() {
        let root = scratch("sides");
        fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        fs::write(root.join("gone.txt"), "bye\n").unwrap();
        commit_all(&root, "base");

        fs::write(root.join("a.txt"), "one\ntwo\nstaged\n").unwrap();
        cli::git(&root, &["add", "a.txt"]).unwrap();
        fs::write(root.join("a.txt"), "one\ntwo\nstaged\non disk\n").unwrap();
        fs::remove_file(root.join("gone.txt")).unwrap();
        fs::create_dir_all(root.join("new/deep")).unwrap();
        fs::write(root.join("new/deep/u.txt"), "u1\nu2").unwrap();

        // Index to disk: the unstaged edit, the deletion, the untracked file.
        let worktree = compare(&root, &Side::Index, &Side::Workdir).unwrap();
        assert_eq!(
            summary(&worktree),
            vec![
                (ChangeKind::Modified, Some("a.txt"), Some("a.txt")),
                (ChangeKind::Deleted, Some("gone.txt"), None),
                (ChangeKind::Untracked, None, Some("new/deep/u.txt")),
            ]
        );
        // HEAD to index: only what was staged.
        let staged = compare(&root, &Side::Head, &Side::Index).unwrap();
        assert_eq!(summary(&staged), vec![(ChangeKind::Modified, Some("a.txt"), Some("a.txt"))]);
        // HEAD to disk: everything local.
        let local = compare(&root, &Side::Head, &Side::Workdir).unwrap();
        assert_eq!(summary(&local), summary(&worktree));

        assert_eq!(index_content(&root, "a.txt").unwrap(), Some(Content::Text("one\ntwo\nstaged\n".into())));
        assert_eq!(revision_content(&root, "HEAD", "a.txt").unwrap(), Some(Content::Text("one\ntwo\n".into())));
        assert_eq!(index_content(&root, "new/deep/u.txt").unwrap(), None);
        // The old side of each comparison is the blob it was made against.
        let reader = Reader::open(&root).unwrap();
        assert_eq!(reader.blob(&blob_of(&worktree[0].old)).unwrap(), b"one\ntwo\nstaged\n");
        assert_eq!(reader.blob(&blob_of(&staged[0].old)).unwrap(), b"one\ntwo\n");
        assert_eq!(reader.blob(&blob_of(&staged[0].new)).unwrap(), b"one\ntwo\nstaged\n");
        assert_eq!(reader.blob(&blob_of(&local[0].old)).unwrap(), b"one\ntwo\n");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_moved_on_disk_is_a_rename_and_restore_puts_it_back() {
        let root = scratch("moved");
        fs::write(root.join("a.rs"), numbered(1..=30)).unwrap();
        commit_all(&root, "base");
        fs::rename(root.join("a.rs"), root.join("b.rs")).unwrap();
        fs::write(root.join("extra.rs"), "x\n").unwrap();
        cli::git(&root, &["add", "extra.rs"]).unwrap();

        let worktree = compare(&root, &Side::Index, &Side::Workdir).unwrap();
        assert_eq!(summary(&worktree), vec![(ChangeKind::Renamed, Some("a.rs"), Some("b.rs"))]);
        assert_eq!(worktree[0].similarity, Some(100));

        // Back to HEAD: the tracked file returns, the added one leaves the
        // index and the disk.
        crate::restore(&root, "HEAD", &["a.rs".into(), "extra.rs".into()]).unwrap();
        assert_eq!(fs::read_to_string(root.join("a.rs")).unwrap(), numbered(1..=30));
        assert!(!root.join("extra.rs").exists());
        let local = compare(&root, &Side::Head, &Side::Workdir).unwrap();
        assert_eq!(summary(&local), vec![(ChangeKind::Untracked, None, Some("b.rs"))]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_root_commit_and_an_unborn_branch_compare_against_nothing() {
        let root = scratch("root");
        fs::write(root.join("a.txt"), "a\n").unwrap();
        fs::write(root.join("b.txt"), "b\n").unwrap();
        cli::git(&root, &["add", "a.txt"]).unwrap();
        // Nothing committed yet: HEAD has no files, so the staged file is new.
        let staged = compare(&root, &Side::Head, &Side::Index).unwrap();
        assert_eq!(summary(&staged), vec![(ChangeKind::Added, None, Some("a.txt"))]);

        let first = commit_all(&root, "first");
        assert_eq!(resolve(&root, "HEAD").unwrap(), first);
        assert!(crate::log::commit_detail(&root, &first).unwrap().parents.is_empty());
        let paths = compare(&root, &Side::Nothing, &revision(&first)).unwrap();
        assert_eq!(summary(&paths), vec![(ChangeKind::Added, None, Some("a.txt")), (ChangeKind::Added, None, Some("b.txt"))]);
        assert!(paths.iter().all(|path| path.old.is_none() && path.new.as_ref().is_some_and(|new| new.id.is_some())));
        assert!(compare(&root, &Side::Workdir, &Side::Index).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_branch_compares_against_its_merge_base() {
        let root = scratch("base");
        fs::write(root.join("shared.txt"), "shared\n").unwrap();
        let fork = commit_all(&root, "fork");
        cli::git(&root, &["checkout", "-q", "-b", "feature"]).unwrap();
        fs::write(root.join("feature.txt"), "feature\n").unwrap();
        commit_all(&root, "feature work");
        cli::git(&root, &["checkout", "-q", "main"]).unwrap();
        fs::write(root.join("main.txt"), "main\n").unwrap();
        commit_all(&root, "main work");

        let base = merge_base(&root, "feature", "main").unwrap();
        assert_eq!(base.as_deref(), Some(fork.as_str()));
        assert_eq!(merge_base(&root, "main", "feature").unwrap(), base);
        // Against the base the branch shows its own work only; against main
        // itself it would also undo main's.
        let paths = compare(&root, &revision(&fork), &revision("feature")).unwrap();
        assert_eq!(summary(&paths), vec![(ChangeKind::Added, None, Some("feature.txt"))]);
        let direct = compare(&root, &revision("main"), &revision("feature")).unwrap();
        assert_eq!(direct.len(), 2);

        cli::git(&root, &["checkout", "-q", "--orphan", "island"]).unwrap();
        commit_all(&root, "unrelated");
        assert_eq!(merge_base(&root, "island", "main").unwrap(), None);
        assert!(merge_base(&root, "nowhere", "main").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn binary_content_is_told_from_text() {
        let root = scratch("binary");
        fs::write(root.join("image.bin"), [1u8, 0, 2, 3]).unwrap();
        fs::write(root.join("text.txt"), "a\nb\n").unwrap();
        let first = commit_all(&root, "first");
        fs::write(root.join("image.bin"), [1u8, 0, 2, 3, 4, 5]).unwrap();
        fs::write(root.join("latin.txt"), [b'c', b'a', b'f', 0xE9, b'\n']).unwrap();
        let second = commit_all(&root, "second");

        let paths = compare(&root, &revision(&first), &revision(&second)).unwrap();
        assert_eq!(
            summary(&paths),
            vec![(ChangeKind::Modified, Some("image.bin"), Some("image.bin")), (ChangeKind::Added, None, Some("latin.txt")),]
        );
        assert_eq!(blob_content(&root, &blob_of(&paths[0].old)).unwrap(), Content::Binary { size: 4 });
        assert_eq!(blob_content(&root, &blob_of(&paths[0].new)).unwrap(), Content::Binary { size: 6 });
        assert_eq!(Reader::open(&root).unwrap().blob(&blob_of(&paths[0].new)).unwrap(), vec![1u8, 0, 2, 3, 4, 5]);
        // Bytes that are not UTF-8 are not text either.
        assert_eq!(blob_content(&root, &blob_of(&paths[1].new)).unwrap(), Content::Binary { size: 5 });
        assert_eq!(revision_content(&root, &second, "text.txt").unwrap(), Some(Content::Text("a\nb\n".into())));
        assert_eq!(paths[0].new.as_ref().unwrap().mode, 0o100644);
        assert!(!paths[0].new.as_ref().unwrap().is_submodule());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_large_binary_file_is_recognised_from_its_start() {
        let dir = std::env::temp_dir().join(format!("dove-git-compare-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, bytes: &[u8]| {
            fs::write(dir.join(name), bytes).unwrap();
            file_content(&dir.join(name)).unwrap()
        };
        assert_eq!(write("small.txt", b"hello\n"), Content::Text("hello\n".into()));
        assert_eq!(write("small.bin", &[1, 0, 2]), Content::Binary { size: 3 });
        assert_eq!(write("big.bin", &vec![0u8; 300_000]), Content::Binary { size: 300_000 });
        // A two-byte character straddles the end of the probe: still text.
        let mut text = "a".repeat(FILE_PROBE - 1);
        text.push_str(&"é".repeat(40_000));
        assert_eq!(write("big.txt", text.as_bytes()), Content::Text(text.clone()));
        // Text that turns out not to be, past the probe.
        let mut late = text.into_bytes();
        late.push(0xFF);
        assert_eq!(write("late.bin", &late), Content::Binary { size: late.len() as u64 });
        assert_eq!(file_content(&dir.join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn everything_but_one_folder_is_staged() {
        let root = scratch("except");
        fs::write(root.join("seed.txt"), "seed\n").unwrap();
        commit_all(&root, "seed");
        fs::create_dir_all(root.join("build")).unwrap();
        fs::write(root.join("build/out.o"), "o\n").unwrap();
        fs::write(root.join("kept.txt"), "kept\n").unwrap();
        crate::stage_all_except(&root, "build").unwrap();
        let staged = compare(&root, &Side::Head, &Side::Index).unwrap();
        assert_eq!(summary(&staged), vec![(ChangeKind::Added, None, Some("kept.txt"))]);
        let _ = fs::remove_dir_all(&root);
    }
}
