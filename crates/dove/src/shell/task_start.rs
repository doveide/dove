//! Where a task "on new branch" starts, and how its merge gets past the
//! project's own uncommitted files.
//!
//! A task starts from the project's files as they are, uncommitted ones
//! too: they are copied into its worktree ([`copy_uncommitted`]), and that
//! starting state is kept as a git tree named by a ref of its own
//! ([`record`]), so what the task changed is measured from it, not from
//! the last commit. When its merge would write over files the project's
//! checkout has uncommitted, those still as the task found them are set
//! aside and the merge goes through; those changed since stop it
//! ([`ChangedSince`]), unless you keep yours as `<file>.orig`. Whatever
//! was set aside comes back when the merge fails.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Result, anyhow, bail};

use dove_git::cli::{git_checked, git_read};

/// The ref naming the starting state of task branch `branch` (git keeps
/// what a ref names).
fn start_ref(branch: &str) -> String {
    format!("refs/dove/task-start/{branch}")
}

/// The most untracked files copied into a task's worktree: as many as the
/// agents' own snapshot of a project measures.
pub const UNTRACKED_FILES_MAX: usize = dove_agent::UNTRACKED_MAX;

/// `git` arguments ending a command with pathspecs for the whole worktree
/// but caches and installed packages ([`dove_agent::CACHE_DIRS`]): never a
/// task's work, even where no `.gitignore` says so.
pub fn with_work_paths<'a>(args: &[&'a str], paths: &'a [String]) -> Vec<&'a str> {
    args.iter().copied().chain(["--", ":/"]).chain(paths.iter().map(String::as_str)).collect()
}

/// The exclusions [`with_work_paths`] adds, one per cache folder.
pub fn not_caches() -> Vec<String> {
    dove_agent::CACHE_DIRS.iter().map(|dir| format!(":(top,exclude,glob)**/{dir}/**")).collect()
}

/// The most bytes of untracked files copied into a task's worktree.
pub const UNTRACKED_BYTES_MAX: u64 = 200 * 1024 * 1024;

/// Untracked files left out of a task's worktree: too many, or too large.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub files: usize,
    pub bytes: u64,
}

impl LeftOut {
    /// The untracked files `sizes` (in bytes) are left out when there are
    /// more than [`UNTRACKED_FILES_MAX`] of them or more than
    /// [`UNTRACKED_BYTES_MAX`] in all.
    pub fn of(sizes: impl IntoIterator<Item = u64>) -> Option<Self> {
        let (files, bytes) = sizes.into_iter().fold((0, 0u64), |(files, bytes), size| (files + 1, bytes.saturating_add(size)));
        (files > UNTRACKED_FILES_MAX || bytes > UNTRACKED_BYTES_MAX).then_some(Self { files, bytes })
    }
}

impl std::fmt::Display for LeftOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files = if self.files == 1 { "1 file".to_owned() } else { format!("{} files", self.files) };
        write!(
            f,
            "Untracked files weren't copied into the task's branch: {files}, {} MB — add them to .gitignore or commit them",
            self.bytes.div_ceil(1024 * 1024)
        )
    }
}

/// Copy into the worktree `tree` what the checkout at `from` holds
/// uncommitted: each changed tracked file as it is (a deleted one
/// deleted), and each untracked file git doesn't ignore, unless they are
/// too many or too large ([`LeftOut`], returned). A symbolic link is
/// copied as a link.
pub fn copy_uncommitted(from: &Path, tree: &Path) -> Result<Option<LeftOut>> {
    let from = PathBuf::from(git_read(from, &["rev-parse", "--show-toplevel"])?.trim());
    let caches = not_caches();
    let changed = git_read(&from, &with_work_paths(&["diff", "HEAD", "--name-only", "--no-renames", "-z"], &caches))?;
    let untracked = git_read(&from, &with_work_paths(&["ls-files", "--others", "--exclude-standard", "-z"], &caches))?;
    let untracked: Vec<&str> = untracked.split('\0').filter(|path| !path.is_empty()).collect();
    let left_out = LeftOut::of(untracked.iter().map(|path| fs::symlink_metadata(from.join(path)).map_or(0, |meta| meta.len())));
    let untracked = if left_out.is_some() { &[][..] } else { &untracked[..] };
    for path in changed.split('\0').filter(|path| !path.is_empty()).chain(untracked.iter().copied()) {
        copy_one(&from.join(path), &tree.join(path))?;
    }
    Ok(left_out)
}

/// Make `target` what `source` is: the same file, the same link (not what
/// it points to), or gone when `source` is.
fn copy_one(source: &Path, target: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(source) else {
        if fs::symlink_metadata(target).is_ok() {
            fs::remove_file(target)?;
        }
        return Ok(());
    };
    if meta.is_dir() {
        // A submodule's folder: its own repository.
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    // Never write through a link the worktree has there.
    if fs::symlink_metadata(target).is_ok_and(|meta| meta.file_type().is_symlink()) {
        fs::remove_file(target)?;
    }
    if meta.file_type().is_symlink() {
        let points_to = fs::read_link(source)?;
        if fs::symlink_metadata(target).is_ok() {
            fs::remove_file(target)?;
        }
        link(&points_to, source, target)?;
    } else {
        fs::copy(source, target)?;
    }
    Ok(())
}

#[cfg(unix)]
fn link(points_to: &Path, _source: &Path, target: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(points_to, target)
}

#[cfg(windows)]
fn link(points_to: &Path, source: &Path, target: &Path) -> std::io::Result<()> {
    // Windows tells a link to a folder from one to a file.
    let made = if fs::metadata(source).is_ok_and(|meta| meta.is_dir()) {
        std::os::windows::fs::symlink_dir(points_to, target)
    } else {
        std::os::windows::fs::symlink_file(points_to, target)
    };
    // Making links needs Developer Mode or an administrator: without it, a
    // link to a file is copied as the file.
    made.or_else(|err| if fs::metadata(source).is_ok_and(|meta| meta.is_file()) { fs::copy(source, target).map(drop) } else { Err(err) })
}

/// Keep the files of worktree `tree` as they are now as task branch
/// `branch`'s starting state.
pub fn record(tree: &Path, branch: &str) -> Result<()> {
    let state = snapshot(tree)?;
    git_checked(tree, &["update-ref", &start_ref(branch), &state]).map(drop)
}

/// The starting state kept for `branch` (a tree id), if one was.
pub fn start_of(dir: &Path, branch: &str) -> Option<String> {
    git_read(dir, &["rev-parse", "--verify", "--quiet", &format!("{}^{{tree}}", start_ref(branch))])
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

/// Forget `branch`'s starting state (it is merged or thrown away).
pub fn forget(dir: &Path, branch: &str) {
    let _ = git_checked(dir, &["update-ref", "-d", &start_ref(branch)]);
}

/// Every file of the worktree at `dir` as it is now, committed or not
/// (ignored ones aside), as a git tree; its own index is left alone.
pub fn snapshot(dir: &Path) -> Result<String> {
    static TAKEN: AtomicUsize = AtomicUsize::new(0);
    let index = PathBuf::from(git_read(dir, &["rev-parse", "--path-format=absolute", "--git-path", "index"])?.trim());
    let scratch = index.with_file_name(format!("dove-snapshot-{}-{}", std::process::id(), TAKEN.fetch_add(1, Ordering::Relaxed)));
    // Starting from the worktree's index, only what changed is read again;
    // preserving its mtime keeps git's racy-git check intact.
    dove_git::worktree::copy_index(&index, &scratch)?;
    let caches = not_caches();
    let tree =
        with_index(dir, &scratch, &with_work_paths(&["add", "-A"], &caches)).and_then(|_| with_index(dir, &scratch, &["write-tree"]));
    let _ = fs::remove_file(&scratch);
    Ok(tree?.trim().to_owned())
}

/// `git args` in `dir` on the index file `index`.
fn with_index(dir: &Path, index: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(dir).env("GIT_INDEX_FILE", index).env("LC_ALL", "C");
    dove_os::spawn::quiet(&mut command);
    let out = command.output().map_err(|err| anyhow!("git: {err}"))?;
    if !out.status.success() {
        bail!("git {}: {}", args.first().copied().unwrap_or_default(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The blob `path` has in the tree `state`; none when it has no such file.
fn blob_in(dir: &Path, state: &str, path: &str) -> Option<String> {
    git_read(dir, &["rev-parse", "--verify", "--quiet", &format!("{state}:{path}")]).ok().map(|id| id.trim().to_owned())
}

/// The blob `path` of the checkout at `checkout` would be; none when the
/// file isn't there.
fn blob_now(checkout: &Path, path: &str) -> Option<String> {
    checkout.join(path).is_file().then(|| git_read(checkout, &["hash-object", "--", path]).ok().map(|id| id.trim().to_owned())).flatten()
}

/// The files of the checkout at `checkout` a merge of `branch` would
/// write over (uncommitted there, and changed by the merge, which `tree`,
/// its worktree, tells from `base`): those still as the task found them
/// (`same`, by its starting state `start`), and the rest (`changed`, all of
/// them with no starting state kept).
pub fn in_the_way(checkout: &Path, tree: &Path, base: &str, branch: &str, start: Option<&str>) -> Result<(Vec<String>, Vec<String>)> {
    let touched = git_read(tree, &["diff", "--name-only", "--no-renames", "-z", &format!("{base}...{branch}")])?;
    let touched: Vec<&str> = touched.split('\0').filter(|path| !path.is_empty()).collect();
    let (mut same, mut changed) = (Vec::new(), Vec::new());
    for path in dove_git::worktree::uncommitted_paths(checkout).into_iter().filter(|path| touched.contains(&path.as_str())) {
        if start.is_some_and(|start| blob_in(tree, start, &path) == blob_now(checkout, &path)) {
            same.push(path);
        } else {
            changed.push(path);
        }
    }
    Ok((same, changed))
}

/// A merge stopped before it began: files of the project's checkout it
/// would write over changed since the task started (or, with no starting
/// state kept, are uncommitted there at all).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedSince {
    pub base: String,
    pub files: Vec<String>,
    /// The task's starting state was kept: these changed since.
    pub recorded: bool,
}

impl std::fmt::Display for ChangedSince {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.files.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
        let (count, them) =
            if self.files.len() == 1 { ("1 file".to_owned(), "it") } else { (format!("{} files", self.files.len()), "them") };
        if self.recorded {
            write!(f, "{count} in {} changed since the task started, and merging would write over {them}: {names}", self.base)
        } else {
            write!(f, "{count} uncommitted in {} would be written over by the merge: {names}", self.base)
        }
    }
}

impl std::error::Error for ChangedSince {}

/// Files of a checkout set aside for a merge, with what they held, to put
/// back if it fails.
pub struct Aside {
    checkout: PathBuf,
    backup: PathBuf,
    /// Each file set aside, whether it was there (its copy is in
    /// `backup`), and the `.orig` kept of it.
    files: Vec<(String, bool, Option<PathBuf>)>,
}

impl Aside {
    /// Ready to set files of `checkout` aside, copying them under `backup`.
    pub fn new(checkout: &Path, backup: PathBuf) -> Self {
        Self { checkout: checkout.to_path_buf(), backup, files: Vec::new() }
    }

    /// Copy `path` away, keeping it as `<path>.orig` too when `keep`, then
    /// put it as the last commit has it (none when it has none), so the
    /// merge can write it.
    pub fn set_aside(&mut self, path: &str, keep: bool) -> Result<()> {
        let file = self.checkout.join(path);
        let there = file.is_file();
        if there {
            let copy = self.backup.join(path);
            if let Some(parent) = copy.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&file, &copy)?;
        }
        let orig = if keep && there { Some(orig_for(&file)) } else { None };
        if let Some(orig) = &orig {
            fs::copy(&file, orig)?;
        }
        self.files.push((path.to_owned(), there, orig));
        if git_read(&self.checkout, &["cat-file", "-e", &format!("HEAD:{path}")]).is_ok() {
            git_checked(&self.checkout, &["checkout", "-q", "HEAD", "--", path])?;
        } else {
            let _ = git_checked(&self.checkout, &["rm", "-q", "--cached", "--ignore-unmatch", "--", path]);
            if there {
                fs::remove_file(&file)?;
            }
        }
        Ok(())
    }

    /// The `.orig` copies kept, relative to the checkout.
    pub fn kept(&self) -> Vec<String> {
        self.files
            .iter()
            .filter_map(|(_, _, orig)| {
                orig.as_ref()?.strip_prefix(&self.checkout).ok().map(|orig| orig.to_string_lossy().replace('\\', "/"))
            })
            .collect()
    }

    /// Put every file back as it was (the merge failed): the `.orig`
    /// copies go.
    pub fn restore(self) -> Result<()> {
        let mut failed = Vec::new();
        for (path, there, orig) in &self.files {
            let file = self.checkout.join(path);
            let back = if *there {
                file.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| fs::copy(self.backup.join(path), &file).map(drop))
            } else if file.exists() {
                fs::remove_file(&file)
            } else {
                Ok(())
            };
            if back.is_err() {
                failed.push(path.clone());
            }
            if let Some(orig) = orig {
                let _ = fs::remove_file(orig);
            }
        }
        if !failed.is_empty() {
            bail!("Some files couldn't be put back; their copies are in {}: {}", self.backup.display(), failed.join(", "));
        }
        let _ = fs::remove_dir_all(&self.backup);
        Ok(())
    }

    /// The merge went through: the copies go.
    pub fn finish(self) {
        let _ = fs::remove_dir_all(&self.backup);
    }
}

/// `<file>.orig`, else `<file>.orig-2`, `-3`…: the first that isn't there.
fn orig_for(file: &Path) -> PathBuf {
    let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let mut candidate = file.with_file_name(format!("{name}.orig"));
    let mut n = 1;
    while candidate.exists() {
        n += 1;
        candidate = file.with_file_name(format!("{name}.orig-{n}"));
    }
    candidate
}

/// A fresh folder under dove's data for files set aside for one merge.
pub fn backup_dir() -> PathBuf {
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    dove_home::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("dove")
        .join("merge-backups")
        .join(format!("{at}-{}", std::process::id()))
}
