//! A repository's work state: where the checked-out branch stands against
//! the default branch, which repository this is, and every file that differs
//! from where the branch left the default branch (committed on the branch,
//! staged, unstaged or untracked), with both versions' bytes.

use std::{
    fs,
    io::{self, Read as _},
    path::Path,
};

use anyhow::{Context as _, Result, bail};
use git2::{BranchType, ErrorCode, Oid, Repository};
use xxhash_rust::xxh64::{Xxh64, xxh64};

use crate::{
    ChangeKind,
    compare::{self, ChangedPath, Side},
    open, stack,
};

/// How much of the changed files' content a work state carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    /// Changed files listed; the rest are left out.
    pub max_files: usize,
    /// A version larger than this keeps its hash but not its bytes.
    pub max_file_bytes: usize,
    /// Bytes of all versions together; versions that would go past it keep
    /// their hash but not their bytes.
    pub max_total_bytes: usize,
}

/// Where a repository's work stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkFiles {
    /// The checked-out branch; `None` when HEAD is detached.
    pub branch: Option<String>,
    /// The full id of the checked-out commit.
    pub head: String,
    /// The branch the work is compared against, `origin/<trunk>` when there
    /// is one, else the local trunk.
    pub default_ref: Option<String>,
    /// Where HEAD left `default_ref`; `None` without one or when their
    /// histories are unrelated.
    pub base: Option<String>,
    /// Commits on HEAD and not on `default_ref`.
    pub ahead: u32,
    /// Commits on `default_ref` and not on HEAD.
    pub behind: u32,
    /// The remotes' URLs as configured, `origin` first.
    pub remotes: Vec<String>,
    /// The first commit of `default_ref`'s first-parent history (HEAD's
    /// without one): the same in every clone of a repository. `None` when
    /// the history is longer than [`ROOT_WALK`] commits.
    pub root_commit: Option<String>,
    /// Every file that differs from `base` (HEAD when there is none), by path.
    pub files: Vec<ChangedFile>,
    /// Whether files were left out to stay within [`Caps::max_files`].
    pub truncated: bool,
}

/// A file that differs from the base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedFile {
    /// Relative to the repository root with `/` separators: where the file
    /// is, or where it was when it is gone.
    pub path: String,
    /// Where a renamed file was.
    pub old_path: Option<String>,
    pub kind: FileKind,
    /// The base's version; `None` when the file was added.
    pub base: Option<Blob>,
    /// The version on disk; `None` when the file was deleted.
    pub current: Option<Blob>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileKind {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// One version of a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    /// `xxh64(content, 0)` of the whole content.
    pub hash: u64,
    /// The content; `None` when it is over [`Caps::max_file_bytes`] or would
    /// go past [`Caps::max_total_bytes`].
    pub bytes: Option<Vec<u8>>,
}

/// How many commits are walked looking for the root commit.
pub const ROOT_WALK: usize = 50_000;

/// The work state of the repository at `root`.
pub fn collect(root: &Path, caps: &Caps) -> Result<WorkFiles> {
    let repo = open(root)?;
    let head = match repo.head() {
        Ok(head) => head,
        Err(err) if err.code() == ErrorCode::UnbornBranch => bail!("HEAD has no commit yet"),
        Err(err) => return Err(err).context("reading HEAD"),
    };
    let branch = if head.is_branch() {
        head.shorthand().ok().map(str::to_owned)
    } else {
        None
    };
    let head_id = head.peel_to_commit().context("HEAD is not a commit")?.id();
    let head = head_id.to_string();

    let default_ref = stack::trunk(root)?.and_then(|trunk| default_ref(&repo, trunk));
    let default_id = match &default_ref {
        Some(name) => Some(compare::resolve(root, name)?),
        None => None,
    };
    let (base, ahead, behind) = match &default_id {
        Some(id) => {
            let (ahead, behind) = repo.graph_ahead_behind(head_id, Oid::from_str(id)?)?;
            (
                compare::merge_base(root, &head, id)?,
                count(ahead),
                count(behind),
            )
        }
        None => (None, 0, 0),
    };

    let mut changed = compare::compare(
        root,
        &Side::Revision(base.clone().unwrap_or_else(|| head.clone())),
        &Side::Workdir,
    )?;
    changed.retain(|path| !is_submodule(path) && !path.path().ends_with('/'));
    changed.sort_by(|a, b| a.path().cmp(b.path()));
    let mut budget = Budget { caps, used: 0 };
    let mut files = Vec::with_capacity(changed.len().min(caps.max_files));
    let mut truncated = false;
    for path in &changed {
        if files.len() == caps.max_files {
            truncated = true;
            break;
        }
        if let Some(file) = changed_file(&repo, root, path, &mut budget)? {
            files.push(file);
        }
    }

    let root_commit = root_commit(
        &repo,
        default_id
            .as_deref()
            .map(Oid::from_str)
            .transpose()?
            .unwrap_or(head_id),
    )?;
    Ok(WorkFiles {
        branch,
        head,
        default_ref,
        base,
        ahead,
        behind,
        remotes: remote_urls(&repo)?,
        root_commit: root_commit.map(|id| id.to_string()),
        files,
        truncated,
    })
}

/// `git config user.name`: the repository's, else the user's global one.
pub fn user_name(root: &Path) -> Option<String> {
    let config = match open(root) {
        Ok(repo) => repo.config().ok()?,
        Err(_) => git2::Config::open_default().ok()?,
    };
    config
        .get_string("user.name")
        .ok()
        .filter(|name| !name.trim().is_empty())
}

/// `origin/<trunk>` when the remote has it, else the local trunk.
fn default_ref(repo: &Repository, trunk: String) -> Option<String> {
    let remote = format!("origin/{trunk}");
    if repo.find_branch(&remote, BranchType::Remote).is_ok() {
        return Some(remote);
    }
    repo.find_branch(&trunk, BranchType::Local)
        .is_ok()
        .then_some(trunk)
}

fn count(commits: usize) -> u32 {
    u32::try_from(commits).unwrap_or(u32::MAX)
}

fn is_submodule(path: &ChangedPath) -> bool {
    [&path.old, &path.new]
        .into_iter()
        .flatten()
        .any(compare::Version::is_submodule)
}

/// The remotes' URLs, `origin` first, each once.
fn remote_urls(repo: &Repository) -> Result<Vec<String>> {
    let names = repo.remotes()?;
    let mut names: Vec<&str> = names
        .iter()
        .filter_map(|name| name.ok().flatten())
        .collect();
    names.sort_by_key(|name| *name != "origin");
    let mut urls: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        if let Ok(remote) = repo.find_remote(name)
            && let Ok(url) = remote.url()
            && !urls.iter().any(|known| known == url)
        {
            urls.push(url.to_owned());
        }
    }
    Ok(urls)
}

/// The first commit of `from`'s first-parent history, within [`ROOT_WALK`]
/// commits.
fn root_commit(repo: &Repository, from: Oid) -> Result<Option<Oid>> {
    let mut commit = repo.find_commit(from)?;
    for _ in 0..ROOT_WALK {
        match commit.parent_ids().next() {
            None => return Ok(Some(commit.id())),
            Some(parent) => commit = repo.find_commit(parent)?,
        }
    }
    Ok(None)
}

/// The bytes left for content under the caps.
struct Budget<'a> {
    caps: &'a Caps,
    used: usize,
}

impl Budget<'_> {
    fn fits(&self, len: usize) -> bool {
        len <= self.caps.max_file_bytes
            && self.used.saturating_add(len) <= self.caps.max_total_bytes
    }

    /// Whether `len` bytes fit, counting them when they do.
    fn take(&mut self, len: usize) -> bool {
        let fits = self.fits(len);
        if fits {
            self.used += len;
        }
        fits
    }

    fn blob(&mut self, content: &[u8]) -> Blob {
        Blob {
            hash: xxh64(content, 0),
            bytes: self.take(content.len()).then(|| content.to_vec()),
        }
    }
}

/// `path` with its base version from the object database and its current
/// one from disk; `None` when neither is a file.
fn changed_file(
    repo: &Repository,
    root: &Path,
    path: &ChangedPath,
    budget: &mut Budget<'_>,
) -> Result<Option<ChangedFile>> {
    let base = match path.old.as_ref().and_then(|version| version.id.as_deref()) {
        Some(id) => {
            let blob = repo
                .find_blob(Oid::from_str(id)?)
                .with_context(|| format!("reading {}", path.path()))?;
            Some(budget.blob(blob.content()))
        }
        None => None,
    };
    let current = match &path.new_path {
        Some(new_path) => disk_blob(&root.join(new_path), budget)
            .with_context(|| format!("reading {new_path}"))?,
        None => None,
    };
    let kind = match (&base, &current) {
        (None, None) => return Ok(None),
        (None, Some(_)) => FileKind::Added,
        (Some(_), None) => FileKind::Deleted,
        (Some(_), Some(_)) if path.kind == ChangeKind::Renamed => FileKind::Renamed,
        (Some(_), Some(_)) => FileKind::Modified,
    };
    let (path, old_path) = match kind {
        FileKind::Deleted => (path.old_path.clone().unwrap_or_default(), None),
        FileKind::Renamed => (path.path().to_owned(), path.old_path.clone()),
        FileKind::Added | FileKind::Modified => (path.path().to_owned(), None),
    };
    Ok(Some(ChangedFile {
        path,
        old_path,
        kind,
        base,
        current,
    }))
}

/// How much of a file too large to carry is read at a time to hash it.
const HASH_CHUNK: usize = 64 * 1024;

/// The file at `path` as git would store it: a link's target, a file's
/// content; `None` when there is neither.
fn disk_blob(path: &Path, budget: &mut Budget<'_>) -> io::Result<Option<Blob>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if metadata.is_symlink() {
        let target = fs::read_link(path)?;
        let target = target.to_string_lossy();
        let target = if cfg!(windows) {
            target.replace('\\', "/")
        } else {
            target.into_owned()
        };
        return Ok(Some(budget.blob(target.as_bytes())));
    }
    if !metadata.is_file() {
        return Ok(None);
    }
    let mut file = fs::File::open(path)?;
    let len = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    if budget.fits(len) {
        let mut bytes = Vec::with_capacity(len);
        file.read_to_end(&mut bytes)?;
        let hash = xxh64(&bytes, 0);
        // The file may have grown since its size was read.
        let bytes = budget.take(bytes.len()).then_some(bytes);
        return Ok(Some(Blob { hash, bytes }));
    }
    let mut hasher = Xxh64::new(0);
    let mut chunk = vec![0; HASH_CHUNK];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => hasher.update(&chunk[..read]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(Some(Blob {
        hash: hasher.digest(),
        bytes: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("dove-git-workstate-{name}-{}", std::process::id()));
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
        rev(root, "HEAD")
    }

    fn rev(root: &Path, revision: &str) -> String {
        cli::git(root, &["rev-parse", revision])
            .unwrap()
            .trim()
            .to_string()
    }

    fn numbered(lines: std::ops::RangeInclusive<u32>) -> String {
        lines.map(|n| format!("line {n}\n")).collect()
    }

    const ROOMY: Caps = Caps {
        max_files: 100,
        max_file_bytes: 1 << 20,
        max_total_bytes: 1 << 24,
    };

    fn bytes(blob: &Option<Blob>) -> Option<&[u8]> {
        blob.as_ref()
            .map(|blob| blob.bytes.as_deref().expect("the bytes are carried"))
    }

    fn file<'a>(state: &'a WorkFiles, path: &str) -> &'a ChangedFile {
        state
            .files
            .iter()
            .find(|file| file.path == path)
            .unwrap_or_else(|| panic!("{path} is not listed"))
    }

    #[test]
    fn workstate_lists_every_change_since_the_branch_left_main() {
        let root = scratch("changes");
        fs::write(root.join(".gitignore"), "*.log\n").unwrap();
        fs::write(root.join("committed.txt"), "main\n").unwrap();
        fs::write(root.join("unstaged.txt"), "main\n").unwrap();
        fs::write(root.join("gone.txt"), "main\n").unwrap();
        fs::write(root.join("old.txt"), numbered(1..=30)).unwrap();
        fs::write(root.join("same.txt"), "same\n").unwrap();
        let first = commit_all(&root, "first");
        cli::git(&root, &["checkout", "-q", "-b", "feature"]).unwrap();
        fs::write(root.join("committed.txt"), "feature\n").unwrap();
        commit_all(&root, "feature");
        cli::git(&root, &["checkout", "-q", "main"]).unwrap();
        fs::write(root.join("main-only.txt"), "main\n").unwrap();
        commit_all(&root, "main moves on");
        cli::git(&root, &["checkout", "-q", "feature"]).unwrap();

        fs::write(root.join("staged.txt"), "staged\n").unwrap();
        cli::git(&root, &["add", "staged.txt"]).unwrap();
        fs::write(root.join("unstaged.txt"), "edited\n").unwrap();
        fs::write(root.join("untracked.txt"), "new\n").unwrap();
        fs::write(root.join("ignored.log"), "noise\n").unwrap();
        fs::remove_file(root.join("gone.txt")).unwrap();
        cli::git(&root, &["mv", "old.txt", "new.txt"]).unwrap();

        let state = collect(&root, &ROOMY).unwrap();
        assert_eq!(state.branch.as_deref(), Some("feature"));
        assert_eq!(state.head, rev(&root, "HEAD"));
        assert_eq!(state.default_ref.as_deref(), Some("main"));
        assert_eq!(state.base.as_deref(), Some(first.as_str()));
        assert_eq!((state.ahead, state.behind), (1, 1));
        assert_eq!(state.root_commit.as_deref(), Some(first.as_str()));
        assert!(state.remotes.is_empty());
        assert!(!state.truncated);

        let listed: Vec<(&str, FileKind)> = state
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.kind))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("committed.txt", FileKind::Modified),
                ("gone.txt", FileKind::Deleted),
                ("new.txt", FileKind::Renamed),
                ("staged.txt", FileKind::Added),
                ("unstaged.txt", FileKind::Modified),
                ("untracked.txt", FileKind::Added),
            ]
        );
        let committed = file(&state, "committed.txt");
        assert_eq!(bytes(&committed.base), Some(&b"main\n"[..]));
        assert_eq!(bytes(&committed.current), Some(&b"feature\n"[..]));
        let gone = file(&state, "gone.txt");
        assert_eq!(
            (bytes(&gone.base), &gone.current),
            (Some(&b"main\n"[..]), &None)
        );
        let renamed = file(&state, "new.txt");
        assert_eq!(renamed.old_path.as_deref(), Some("old.txt"));
        assert_eq!(bytes(&renamed.base), Some(numbered(1..=30).as_bytes()));
        assert_eq!(bytes(&renamed.current), Some(numbered(1..=30).as_bytes()));
        let staged = file(&state, "staged.txt");
        assert_eq!(
            (&staged.base, bytes(&staged.current)),
            (&None, Some(&b"staged\n"[..]))
        );
        let unstaged = file(&state, "unstaged.txt");
        assert_eq!(bytes(&unstaged.base), Some(&b"main\n"[..]));
        assert_eq!(bytes(&unstaged.current), Some(&b"edited\n"[..]));
        let untracked = file(&state, "untracked.txt");
        assert_eq!(untracked.current.as_ref().unwrap().hash, xxh64(b"new\n", 0));
    }

    #[test]
    fn workstate_prefers_origin_trunk_and_lists_remotes() {
        let root = scratch("origin");
        fs::write(root.join("a.txt"), "1\n").unwrap();
        let first = commit_all(&root, "first");
        fs::write(root.join("a.txt"), "2\n").unwrap();
        commit_all(&root, "second");
        // origin/main is behind the local main; the branch counts from it.
        cli::git(&root, &["update-ref", "refs/remotes/origin/main", &first]).unwrap();
        cli::git(
            &root,
            &[
                "remote",
                "add",
                "upstream",
                "https://example.com/upstream.git",
            ],
        )
        .unwrap();
        cli::git(
            &root,
            &["remote", "add", "origin", "https://example.com/origin.git"],
        )
        .unwrap();

        let state = collect(&root, &ROOMY).unwrap();
        assert_eq!(state.default_ref.as_deref(), Some("origin/main"));
        assert_eq!(state.base.as_deref(), Some(first.as_str()));
        assert_eq!((state.ahead, state.behind), (1, 0));
        assert_eq!(
            state.remotes,
            vec![
                "https://example.com/origin.git",
                "https://example.com/upstream.git"
            ]
        );
        let listed: Vec<&str> = state.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(listed, vec!["a.txt"]);
        assert_eq!(bytes(&state.files[0].base), Some(&b"1\n"[..]));
    }

    #[test]
    fn workstate_on_a_detached_head_without_a_trunk() {
        let root = scratch("detached");
        cli::git(&root, &["checkout", "-q", "-b", "work"]).unwrap();
        fs::write(root.join("a.txt"), "1\n").unwrap();
        let first = commit_all(&root, "first");
        fs::write(root.join("a.txt"), "2\n").unwrap();
        let second = commit_all(&root, "second");
        cli::git(&root, &["checkout", "-q", "--detach"]).unwrap();
        fs::write(root.join("a.txt"), "3\n").unwrap();

        let state = collect(&root, &ROOMY).unwrap();
        assert_eq!(state.branch, None);
        assert_eq!(state.head, second);
        // No trunk: only what is not committed is listed.
        assert_eq!(
            (state.default_ref.as_ref(), state.base.as_ref()),
            (None, None)
        );
        assert_eq!((state.ahead, state.behind), (0, 0));
        assert_eq!(state.root_commit.as_deref(), Some(first.as_str()));
        assert_eq!(state.files.len(), 1);
        assert_eq!(bytes(&state.files[0].base), Some(&b"2\n"[..]));
        assert_eq!(bytes(&state.files[0].current), Some(&b"3\n"[..]));
    }

    #[test]
    fn workstate_caps_files_and_bytes_but_keeps_hashes() {
        let root = scratch("caps");
        fs::write(root.join("a.txt"), "aaaa\n").unwrap();
        fs::write(root.join("b.txt"), "b".repeat(100)).unwrap();
        fs::write(root.join("c.txt"), "cccc\n").unwrap();
        fs::write(root.join("d.txt"), "dddd\n").unwrap();
        commit_all(&root, "first");
        fs::write(root.join("a.txt"), "AAAA\n").unwrap();
        fs::write(root.join("b.txt"), "B".repeat(100)).unwrap();
        fs::write(root.join("c.txt"), "CCCC\n").unwrap();
        fs::write(root.join("d.txt"), "DDDD\n").unwrap();

        let caps = Caps {
            max_files: 3,
            max_file_bytes: 50,
            max_total_bytes: 15,
        };
        let state = collect(&root, &caps).unwrap();
        assert!(state.truncated);
        let listed: Vec<&str> = state.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(listed, vec!["a.txt", "b.txt", "c.txt"]);
        // a.txt fits whole (10 bytes); b.txt is over the per-file cap.
        assert_eq!(bytes(&state.files[0].current), Some(&b"AAAA\n"[..]));
        let big = &state.files[1];
        assert_eq!(big.base.as_ref().unwrap().bytes, None);
        assert_eq!(
            big.current.as_ref().unwrap().hash,
            xxh64("B".repeat(100).as_bytes(), 0)
        );
        assert_eq!(big.current.as_ref().unwrap().bytes, None);
        // c.txt's base fits the 5 bytes left; its current version does not.
        let past = &state.files[2];
        assert_eq!(bytes(&past.base), Some(&b"cccc\n"[..]));
        assert_eq!(
            past.current,
            Some(Blob {
                hash: xxh64(b"CCCC\n", 0),
                bytes: None
            })
        );

        let roomy = collect(&root, &ROOMY).unwrap();
        assert!(!roomy.truncated);
        assert_eq!(roomy.files.len(), 4);
    }

    #[test]
    fn workstate_user_name_comes_from_the_repository() {
        let root = scratch("user");
        assert_eq!(user_name(&root).as_deref(), Some("Dove Test"));
    }
}
