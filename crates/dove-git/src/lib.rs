//! Git integration for dove, on libgit2, with the git CLI (and `gh`) for
//! what should behave exactly as in a terminal: applying line patches,
//! rebasing, pushing and pull requests.
//!
//! Every operation opens the repository afresh from its root, so callers can
//! run them on any thread and never hold a `git2::Repository` across awaits.

pub mod blame;
pub mod board;
pub mod branchwork;
pub mod build_output;
pub mod cli;
pub mod compare;
pub mod config;
pub mod graph;
pub mod history;
pub mod log;
pub mod patch;
pub mod stack;
pub mod sync;
pub mod workstate;
pub mod worktree;

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, anyhow};
use git2::{BranchType, DiffOptions, ErrorCode, IndexAddOption, Patch, Repository, Status, StatusOptions};

/// Git's standard blob SHA-1 hash for raw bytes (`sha1("blob <len>\0<bytes>")`),
/// computed in-process via libgit2 without spawning a git subprocess.
pub fn blob_sha(bytes: &[u8]) -> Option<String> {
    git2::Oid::hash_object(git2::ObjectType::Blob, bytes).ok().map(|oid| oid.to_string())
}

/// Maximum file size hashed by [`file_blob_sha`] (16 MiB) so huge assets
/// or generated binaries never exhaust memory during anchor checks.
const MAX_BLOB_HASH_BYTES: u64 = 16 * 1024 * 1024;

/// Git blob SHA-1 hash of an on-disk file, or `None` if it cannot be read or
/// exceeds [`MAX_BLOB_HASH_BYTES`].
pub fn file_blob_sha(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_BLOB_HASH_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    blob_sha(&bytes)
}

/// How one side of a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    TypeChange,
    Untracked,
    Conflicted,
}

impl ChangeKind {
    /// The one-letter code shown next to a file, as in `git status --short`.
    pub fn letter(self) -> &'static str {
        match self {
            ChangeKind::Added => "A",
            ChangeKind::Modified => "M",
            ChangeKind::Deleted => "D",
            ChangeKind::Renamed => "R",
            ChangeKind::TypeChange => "T",
            ChangeKind::Untracked => "U",
            ChangeKind::Conflicted => "!",
        }
    }
}

/// A file with changes, relative to the repository root with `/` separators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStatus {
    pub path: String,
    /// Change between HEAD and the index.
    pub staged: Option<ChangeKind>,
    /// Change between the index and the working tree.
    pub unstaged: Option<ChangeKind>,
    /// Lines added/removed in the staged change.
    pub staged_stat: LineStat,
    /// Lines added/removed in the unstaged change.
    pub unstaged_stat: LineStat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineStat {
    pub added: usize,
    pub deleted: usize,
}

/// The checked-out branch and how it relates to its upstream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchInfo {
    /// Branch name, or the short commit id when HEAD is detached.
    pub name: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

/// A snapshot of the repository state the UI shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoState {
    pub root: PathBuf,
    pub branch: BranchInfo,
    pub files: Vec<FileStatus>,
    /// Every local branch and the commit it points at, by name: a commit,
    /// merge or reset, or a branch made or deleted (from a terminal too),
    /// changes the state even when no file's status does.
    pub branches: Vec<(String, String)>,
    /// The remotes' names: one added or removed changes the state too.
    pub remotes: Vec<String>,
}

impl RepoState {
    pub fn staged(&self) -> impl Iterator<Item = &FileStatus> {
        self.files.iter().filter(|file| file.staged.is_some())
    }

    pub fn unstaged(&self) -> impl Iterator<Item = &FileStatus> {
        self.files.iter().filter(|file| file.unstaged.is_some())
    }

    /// The status of `path` (relative to the root), preferring the working-tree side.
    pub fn status_of(&self, path: &str) -> Option<ChangeKind> {
        self.files.iter().find(|file| file.path == path).and_then(|file| file.unstaged.or(file.staged))
    }
}

/// What a run of lines in the buffer did relative to the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    Added,
    Modified,
    Deleted,
}

/// A changed region of the buffer, in 0-based buffer lines.
///
/// For [`HunkKind::Deleted`] `lines` is 0 and `start` is the line the removed
/// lines used to precede.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub kind: HunkKind,
    pub start: usize,
    pub lines: usize,
}

/// Find the repository containing `path`, returning its working-tree root.
pub fn discover_root(path: &Path) -> Option<PathBuf> {
    let repo = Repository::discover(path).ok()?;
    repo.workdir().map(normalize_root)
}

fn normalize_root(path: &Path) -> PathBuf {
    // libgit2 reports roots with a trailing separator and forward slashes.
    let text = path.to_string_lossy();
    PathBuf::from(text.trim_end_matches(['/', '\\']).replace('/', std::path::MAIN_SEPARATOR_STR))
}

fn open(root: &Path) -> Result<Repository> {
    Repository::open(root).with_context(|| format!("opening git repository at {}", root.display()))
}

/// `path` relative to `root`, with `/` separators, as git names it.
pub fn relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = relative.components().map(|component| component.as_os_str().to_string_lossy().into_owned()).collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Read branch and file status.
pub fn read_state(root: &Path) -> Result<RepoState> {
    let repo = open(root)?;
    let branch = branch_info(&repo)?;
    let files = file_statuses(&repo)?;
    let branches = branch_tips(&repo)?;
    let remotes = repo.remotes()?.iter().filter_map(|name| name.ok().flatten().map(str::to_owned)).collect();
    Ok(RepoState { root: root.to_path_buf(), branch, files, branches, remotes })
}

/// The local branches with the commits they point at, by name.
fn branch_tips(repo: &Repository) -> Result<Vec<(String, String)>> {
    let mut tips = Vec::new();
    for branch in repo.branches(Some(BranchType::Local))? {
        let (branch, _) = branch?;
        if let (Ok(Some(name)), Some(tip)) = (branch.name(), branch.get().target()) {
            tips.push((name.to_owned(), tip.to_string()));
        }
    }
    tips.sort_unstable();
    Ok(tips)
}

fn branch_info(repo: &Repository) -> Result<BranchInfo> {
    let head = match repo.head() {
        Ok(head) => head,
        Err(err) if err.code() == ErrorCode::UnbornBranch => {
            // A fresh repository: HEAD names a branch with no commits yet.
            let name = repo
                .find_reference("HEAD")
                .ok()
                .and_then(|head| head.symbolic_target().ok().flatten().map(str::to_owned))
                .map(|target| target.trim_start_matches("refs/heads/").to_owned())
                .unwrap_or_else(|| "main".into());
            return Ok(BranchInfo { name, ..BranchInfo::default() });
        }
        Err(err) => return Err(err.into()),
    };

    if !head.is_branch() {
        let id = head.target().map(|oid| oid.to_string()[..7].to_owned()).unwrap_or_default();
        return Ok(BranchInfo { name: id, detached: true, ..BranchInfo::default() });
    }

    let name = head.shorthand().unwrap_or("HEAD").to_owned();
    let mut info = BranchInfo { name: name.clone(), ..BranchInfo::default() };
    if let Ok(branch) = repo.find_branch(&name, BranchType::Local)
        && let Ok(upstream) = branch.upstream()
    {
        info.upstream = upstream.name().ok().flatten().map(str::to_owned);
        if let (Some(local), Some(remote)) = (branch.get().target(), upstream.get().target()) {
            let (ahead, behind) = repo.graph_ahead_behind(local, remote)?;
            info.ahead = ahead;
            info.behind = behind;
        }
    }
    Ok(info)
}

fn staged_kind(status: Status) -> Option<ChangeKind> {
    if status.contains(Status::CONFLICTED) {
        Some(ChangeKind::Conflicted)
    } else if status.contains(Status::INDEX_NEW) {
        Some(ChangeKind::Added)
    } else if status.contains(Status::INDEX_DELETED) {
        Some(ChangeKind::Deleted)
    } else if status.contains(Status::INDEX_RENAMED) {
        Some(ChangeKind::Renamed)
    } else if status.contains(Status::INDEX_TYPECHANGE) {
        Some(ChangeKind::TypeChange)
    } else if status.contains(Status::INDEX_MODIFIED) {
        Some(ChangeKind::Modified)
    } else {
        None
    }
}

fn unstaged_kind(status: Status) -> Option<ChangeKind> {
    if status.contains(Status::CONFLICTED) {
        Some(ChangeKind::Conflicted)
    } else if status.contains(Status::WT_NEW) {
        Some(ChangeKind::Untracked)
    } else if status.contains(Status::WT_DELETED) {
        Some(ChangeKind::Deleted)
    } else if status.contains(Status::WT_RENAMED) {
        Some(ChangeKind::Renamed)
    } else if status.contains(Status::WT_TYPECHANGE) {
        Some(ChangeKind::TypeChange)
    } else if status.contains(Status::WT_MODIFIED) {
        Some(ChangeKind::Modified)
    } else {
        None
    }
}

fn file_statuses(repo: &Repository) -> Result<Vec<FileStatus>> {
    let mut options = StatusOptions::new();
    options
        .include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .renames_head_to_index(true)
        // The stat data of files that turn out unchanged goes back into the
        // index, as `git status` writes it: else every poll hashes again
        // each file the index has stale stat data for (a touched or freshly
        // checked-out 5 MB file: 150 ms of a background thread every poll).
        .update_index(true);
    let statuses = match repo.statuses(Some(&mut options)) {
        // Another git holds the index: it stays as it is this time.
        Err(error) if error.code() == ErrorCode::Locked => repo.statuses(Some(options.update_index(false)))?,
        result => result?,
    };

    let mut files: Vec<FileStatus> = statuses
        .iter()
        .filter_map(|entry| {
            let status = entry.status();
            // A staged rename is one entry under its OLD path; the file is
            // known by the new one (on disk, in the index, in every diff).
            let renamed = status
                .contains(Status::INDEX_RENAMED)
                .then(|| entry.head_to_index()?.new_file().path().map(|path| path.to_string_lossy().replace('\\', "/")))
                .flatten();
            let path = match renamed {
                Some(path) => path,
                None => entry.path().ok()?.to_owned(),
            };
            let staged = staged_kind(status);
            let unstaged = unstaged_kind(status);
            (staged.is_some() || unstaged.is_some()).then(|| FileStatus {
                path,
                staged,
                unstaged,
                staged_stat: LineStat::default(),
                unstaged_stat: LineStat::default(),
            })
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));

    let has_staged = files.iter().any(|file| file.staged.is_some());
    let has_tracked_unstaged = files.iter().any(|file| file.unstaged.is_some_and(|kind| kind != ChangeKind::Untracked));
    let staged_stats = if has_staged { line_stats(repo, true)? } else { HashMap::new() };
    let unstaged_stats = if has_tracked_unstaged { line_stats(repo, false)? } else { HashMap::new() };
    let workdir = repo.workdir().map(Path::to_path_buf);
    for file in &mut files {
        if let Some(stat) = staged_stats.get(&file.path) {
            file.staged_stat = *stat;
        }
        if let Some(stat) = unstaged_stats.get(&file.path) {
            file.unstaged_stat = *stat;
        } else if file.unstaged == Some(ChangeKind::Untracked)
            && let Some(workdir) = &workdir
        {
            file.unstaged_stat = LineStat { added: untracked_lines(&workdir.join(&file.path)), deleted: 0 };
        }
    }
    Ok(files)
}

/// Largest untracked file whose lines are counted; past it (and for
/// binary files) the count is 0, as git's own diffstat shows binaries.
const UNTRACKED_COUNT_LIMIT: u64 = 1 << 20;

/// Maximum cached untracked-file line counts across repositories.
const MAX_UNTRACKED_CACHE: usize = 16_384;

/// Racily-clean window (matching git's index rule): files modified within this
/// window of `now` are not cached, so same-tick same-size edits are never stale.
const UNTRACKED_RACY_WINDOW: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
struct UntrackedLineEntry {
    len: u64,
    modified: SystemTime,
    lines: usize,
}

fn untracked_cache() -> &'static Mutex<HashMap<PathBuf, UntrackedLineEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, UntrackedLineEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
static UNTRACKED_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Largest tracked file whose lines are diffed during periodic status polling;
/// libgit2's default is 512 MiB, which causes multi-second CPU/RAM spikes on
/// every 2-second poll when a large file (e.g. a 60 MB TSV) is modified.
const LINE_STAT_LIMIT: u64 = 2 << 20;

/// Largest file (bytes, either buffer or index blob) diffed for live editor
/// gutter hunks.
const GUTTER_DIFF_LIMIT: usize = 8 << 20;

/// Lines in an untracked file, read directly: diffing every untracked file's
/// content through libgit2 took seconds in a repository with big untracked
/// assets. Cached by `(len, modified)` outside the racily-clean window so
/// repeated status refreshes avoid re-reading thousands of unchanged files.
fn untracked_lines(path: &Path) -> usize {
    let Ok(meta) = fs::metadata(path) else { return 0 };
    if !meta.is_file() || meta.len() > UNTRACKED_COUNT_LIMIT {
        return 0;
    }
    let len = meta.len();
    let modified = meta.modified().ok();
    let cacheable = modified.filter(|&mtime| SystemTime::now().duration_since(mtime).is_ok_and(|age| age >= UNTRACKED_RACY_WINDOW));
    if let Some(mtime) = cacheable
        && let Ok(cache) = untracked_cache().lock()
        && let Some(entry) = cache.get(path)
        && entry.len == len
        && entry.modified == mtime
    {
        return entry.lines;
    }
    #[cfg(test)]
    UNTRACKED_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Ok(bytes) = fs::read(path) else { return 0 };
    let lines = if bytes[..bytes.len().min(8000)].contains(&0) {
        0
    } else {
        let newlines = bytes.iter().filter(|&&byte| byte == b'\n').count();
        newlines + usize::from(bytes.last().is_some_and(|&byte| byte != b'\n'))
    };
    if let Some(mtime) = cacheable
        && let Ok(mut cache) = untracked_cache().lock()
    {
        if cache.len() >= MAX_UNTRACKED_CACHE {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), UntrackedLineEntry { len, modified: mtime, lines });
    }
    lines
}

/// Added/deleted line counts per path, for HEAD→index (`staged`) or index→workdir.
fn line_stats(repo: &Repository, staged: bool) -> Result<HashMap<String, LineStat>> {
    // Untracked files are counted by `untracked_lines`, not diffed here.
    let mut options = DiffOptions::new();
    options.context_lines(0).max_size(LINE_STAT_LIMIT as i64);
    let diff = if staged {
        let head_tree = match repo.head() {
            Ok(head) => Some(head.peel_to_tree()?),
            Err(_) => None,
        };
        let mut diff = repo.diff_tree_to_index(head_tree.as_ref(), None, Some(&mut options))?;
        // As status pairs them: a renamed file counts what its content did,
        // not every line as new.
        diff.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
        diff
    } else {
        repo.diff_index_to_workdir(None, Some(&mut options))?
    };

    let mut stats = HashMap::new();
    for ix in 0..diff.deltas().len() {
        let Some(delta) = diff.get_delta(ix) else {
            continue;
        };
        if delta.old_file().size() > LINE_STAT_LIMIT || delta.new_file().size() > LINE_STAT_LIMIT {
            continue;
        }
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()).map(|path| path.to_string_lossy().replace('\\', "/"))
        else {
            continue;
        };
        if let Ok(Some(patch)) = Patch::from_diff(&diff, ix)
            && let Ok((_, added, deleted)) = patch.line_stats()
        {
            stats.insert(path, LineStat { added, deleted });
        }
    }
    Ok(stats)
}

/// Stage `paths` (relative): new and modified files are added, deleted ones removed.
pub fn stage(root: &Path, paths: &[String]) -> Result<()> {
    let repo = open(root)?;
    let mut index = repo.index()?;
    for path in paths {
        if root.join(path).exists() {
            index.add_path(Path::new(path))?;
        } else {
            index.remove_path(Path::new(path))?;
        }
    }
    index.write()?;
    Ok(())
}

/// Stage every change in the working tree, like `git add -A`.
pub fn stage_all(root: &Path) -> Result<()> {
    let repo = open(root)?;
    let mut index = repo.index()?;
    index.add_all(["*"], IndexAddOption::DEFAULT, None)?;
    index.update_all(["*"], None)?;
    index.write()?;
    Ok(())
}

/// Stage every change in the working tree except what is under `excluded`
/// (a folder relative to the root): `git add -A` with that folder left out.
pub fn stage_all_except(root: &Path, excluded: &str) -> Result<()> {
    cli::git(root, &["add", "-A", "--", ".", &format!(":(exclude){excluded}")])?;
    Ok(())
}

/// Put `paths` (relative) back as they are in `revision`, in the index and
/// on disk. A path the revision does not have leaves the index and is
/// deleted. A rename staged since `revision`, named by its new path, comes
/// back under its old one.
pub fn restore(root: &Path, revision: &str, paths: &[String]) -> Result<()> {
    let repo = open(root)?;
    let tree = repo.revparse_single(revision).with_context(|| format!("resolving {revision}"))?.peel_to_tree()?;
    let mut paths = paths.to_vec();
    paths.extend(renamed_from(&repo, &tree, &paths)?);
    let (known, unknown): (Vec<&String>, Vec<&String>) = paths.iter().partition(|path| tree.get_path(Path::new(path.as_str())).is_ok());
    if !unknown.is_empty() {
        let mut index = repo.index()?;
        for path in unknown {
            if index.get_path(Path::new(path), 0).is_some() {
                index.remove_path(Path::new(path))?;
            }
            match fs::remove_file(root.join(path)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(anyhow!("deleting {path}: {err}")),
            }
        }
        index.write()?;
    }
    if !known.is_empty() {
        // The paths are names, not patterns.
        let mut args = vec!["--literal-pathspecs", "checkout", revision, "--"];
        args.extend(known.iter().map(|path| path.as_str()));
        cli::git(root, &args)?;
    }
    Ok(())
}

/// Unstage `paths` (relative), restoring their index entries from HEAD. A
/// staged rename named by its new path brings its old path back too.
pub fn unstage(root: &Path, paths: &[String]) -> Result<()> {
    let repo = open(root)?;
    match repo.head() {
        Ok(head) => {
            let commit = head.peel_to_commit()?;
            let mut all = paths.to_vec();
            all.extend(renamed_from(&repo, &commit.tree()?, paths)?);
            repo.reset_default(Some(commit.as_object()), all.iter().map(String::as_str))?;
        }
        Err(_) => {
            // Nothing committed yet: unstaging means dropping the entry.
            let mut index = repo.index()?;
            for path in paths {
                index.remove_path(Path::new(path))?;
            }
            index.write()?;
        }
    }
    Ok(())
}

/// The old paths of those of `paths` (relative) that are renames staged
/// since HEAD.
pub fn staged_renames_from(root: &Path, paths: &[String]) -> Result<Vec<String>> {
    let repo = open(root)?;
    let Ok(head) = repo.head().and_then(|head| head.peel_to_tree()) else { return Ok(Vec::new()) };
    renamed_from(&repo, &head, paths)
}

/// The old paths of those of `paths` that are staged renames.
fn renamed_from(repo: &Repository, head: &git2::Tree<'_>, paths: &[String]) -> Result<Vec<String>> {
    let mut diff = repo.diff_tree_to_index(Some(head), None, None)?;
    if diff.deltas().all(|delta| delta.status() != git2::Delta::Added) {
        return Ok(Vec::new());
    }
    diff.find_similar(Some(git2::DiffFindOptions::new().renames(true)))?;
    Ok(diff
        .deltas()
        .filter(|delta| delta.status() == git2::Delta::Renamed)
        .filter(|delta| delta.new_file().path().is_some_and(|new| paths.iter().any(|path| Path::new(path) == new)))
        .filter_map(|delta| Some(delta.old_file().path()?.to_string_lossy().replace('\\', "/")))
        .collect())
}

/// Unstage everything.
pub fn unstage_all(root: &Path) -> Result<()> {
    let state = read_state(root)?;
    let paths: Vec<String> = state.staged().map(|file| file.path.clone()).collect();
    if paths.is_empty() {
        return Ok(());
    }
    unstage(root, &paths)
}

/// Commit the index. With `amend`, replace the HEAD commit instead.
/// Returns the short id of the new commit.
///
/// Through git itself, as in a terminal: the repository's hooks run, and
/// the commit is signed when the user's config says so.
pub fn commit(root: &Path, message: &str, amend: bool) -> Result<String> {
    let message = message.trim();
    if message.is_empty() {
        return Err(anyhow!("the commit message is empty"));
    }
    if !amend {
        let staged = cli::git(root, &["diff", "--cached", "--quiet"]).is_err();
        let born = cli::git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
        if born && !staged {
            return Err(anyhow!("nothing staged to commit"));
        }
    }
    let mut args = vec!["commit", "--quiet", "--cleanup=whitespace", "-F", "-"];
    if amend {
        args.push("--amend");
    }
    cli::git_stdin(root, &args, message.as_bytes())?;
    Ok(cli::git(root, &["rev-parse", "--short=7", "HEAD"])?.trim().to_owned())
}

/// The message of the HEAD commit, for amending.
pub fn head_message(root: &Path) -> Result<Option<String>> {
    let repo = open(root)?;
    let head = match repo.head() {
        Ok(head) => head.peel_to_commit()?,
        Err(_) => return Ok(None),
    };
    Ok(head.message().ok().map(str::to_owned))
}

/// Changed regions of `content` (the editor buffer for `relative`) against the
/// file's index entry. `None` when the file is not tracked.
pub fn diff_against_index(root: &Path, relative: &str, content: &str) -> Result<Option<Vec<Hunk>>> {
    let repo = open(root)?;
    let index = repo.index()?;
    let Some(entry) = index.get_path(Path::new(relative), 0) else {
        return Ok(None);
    };
    if content.len() > GUTTER_DIFF_LIMIT || entry.file_size as usize > GUTTER_DIFF_LIMIT {
        return Ok(Some(Vec::new()));
    }
    let blob = repo.find_blob(entry.id)?;
    if blob.size() > GUTTER_DIFF_LIMIT {
        return Ok(Some(Vec::new()));
    }
    let mut options = DiffOptions::new();
    options.context_lines(0);
    let patch =
        Patch::from_blob_and_buffer(&blob, Some(Path::new(relative)), content.as_bytes(), Some(Path::new(relative)), Some(&mut options))?;
    Ok(Some(hunks_of(&patch)?))
}

fn hunks_of(patch: &Patch<'_>) -> Result<Vec<Hunk>> {
    let mut hunks = Vec::with_capacity(patch.num_hunks());
    for ix in 0..patch.num_hunks() {
        let (hunk, _) = patch.hunk(ix)?;
        let new_lines = hunk.new_lines() as usize;
        let old_lines = hunk.old_lines() as usize;
        let new_start = hunk.new_start() as usize;
        let (kind, start, lines) = if old_lines == 0 {
            (HunkKind::Added, new_start.saturating_sub(1), new_lines)
        } else if new_lines == 0 {
            // For a pure deletion git reports the line before the gap.
            (HunkKind::Deleted, new_start, 0)
        } else {
            (HunkKind::Modified, new_start.saturating_sub(1), new_lines)
        };
        hunks.push(Hunk { kind, start, lines });
    }
    Ok(hunks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-git-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let repo = Repository::init(&dir).unwrap();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Dove Test").unwrap();
        config.set_str("user.email", "dove@example.com").unwrap();
        dir
    }

    #[test]
    fn stage_commit_and_diff() {
        let root = scratch_repo("flow");
        fs::write(root.join("a.txt"), "one\ntwo\nthree\n").unwrap();

        let state = read_state(&root).unwrap();
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.files[0].unstaged, Some(ChangeKind::Untracked));
        assert_eq!(state.files[0].unstaged_stat.added, 3);

        stage(&root, &["a.txt".into()]).unwrap();
        let state = read_state(&root).unwrap();
        assert_eq!(state.files[0].staged, Some(ChangeKind::Added));
        commit(&root, "first", false).unwrap();
        assert!(read_state(&root).unwrap().files.is_empty());

        let hunks = diff_against_index(&root, "a.txt", "one\n2\nthree\nfour\n").unwrap().unwrap();
        assert_eq!(hunks, vec![Hunk { kind: HunkKind::Modified, start: 1, lines: 1 }, Hunk { kind: HunkKind::Added, start: 3, lines: 1 },]);
        let hunks = diff_against_index(&root, "a.txt", "one\nthree\n").unwrap().unwrap();
        assert_eq!(hunks, vec![Hunk { kind: HunkKind::Deleted, start: 1, lines: 0 }]);

        fs::write(root.join("a.txt"), "one\n").unwrap();
        stage(&root, &["a.txt".into()]).unwrap();
        unstage(&root, &["a.txt".into()]).unwrap();
        let state = read_state(&root).unwrap();
        assert_eq!(state.files[0].staged, None);
        assert_eq!(state.files[0].unstaged, Some(ChangeKind::Modified));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_commit_a_branch_or_a_remote_changes_the_state_when_no_file_does() {
        let root = scratch_repo("tips");
        fs::write(root.join("a.txt"), "one\n").unwrap();
        stage(&root, &["a.txt".into()]).unwrap();
        commit(&root, "first", false).unwrap();
        let before = read_state(&root).unwrap();
        // As a merge from a terminal that changes no file's status.
        cli::git(&root, &["commit", "--quiet", "--allow-empty", "-m", "second"]).unwrap();
        let after = read_state(&root).unwrap();
        assert_eq!((&after.files, &after.branch), (&before.files, &before.branch));
        assert_ne!(after, before, "HEAD moved on");
        cli::git(&root, &["branch", "topic"]).unwrap();
        let branched = read_state(&root).unwrap();
        assert_ne!(branched, after, "a branch was made");
        assert!(branched.branches.iter().any(|(name, tip)| name == "topic" && after.branches.iter().any(|(_, head)| head == tip)));
        cli::git(&root, &["remote", "add", "origin", "https://example.com/x.git"]).unwrap();
        let remote = read_state(&root).unwrap();
        assert_eq!(remote.remotes, ["origin"], "a remote was added");
        assert_ne!(remote, branched);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_writes_back_the_stat_data_of_an_unchanged_file() {
        let root = scratch_repo("stat");
        fs::write(root.join("a.txt"), "one\n").unwrap();
        stage(&root, &["a.txt".into()]).unwrap();
        commit(&root, "first", false).unwrap();
        // The same content, but stat data the index no longer has: an hour
        // older than when it was staged.
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        fs::File::options().write(true).open(root.join("a.txt")).unwrap().set_modified(an_hour_ago).unwrap();
        let indexed_mtime = || {
            let repo = Repository::open(&root).unwrap();
            let entry = repo.index().unwrap().get_path(Path::new("a.txt"), 0).unwrap();
            entry.mtime.seconds()
        };
        let file_mtime = an_hour_ago.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i32;
        assert_ne!(indexed_mtime(), file_mtime);

        assert!(read_state(&root).unwrap().files.is_empty());
        assert_eq!(indexed_mtime(), file_mtime);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_staged_rename_is_listed_staged_and_unstaged_under_its_new_path() {
        let root = scratch_repo("rename");
        fs::create_dir_all(root.join("src")).unwrap();
        let body: String = (0..20).map(|n| format!("line {n}\n")).collect();
        fs::write(root.join("src/old_name.rs"), &body).unwrap();
        stage(&root, &["src/old_name.rs".into()]).unwrap();
        commit(&root, "first", false).unwrap();
        // `git mv`, then an edit not staged.
        fs::rename(root.join("src/old_name.rs"), root.join("src/new_name.rs")).unwrap();
        stage(&root, &["src/old_name.rs".into(), "src/new_name.rs".into()]).unwrap();
        fs::write(root.join("src/new_name.rs"), format!("{body}one more\n")).unwrap();

        let state = read_state(&root).unwrap();
        assert_eq!(state.files.len(), 1, "{:?}", state.files);
        let file = &state.files[0];
        assert_eq!(file.path, "src/new_name.rs");
        assert_eq!(file.staged, Some(ChangeKind::Renamed));
        assert_eq!(file.unstaged, Some(ChangeKind::Modified));
        // The rename moved no line; the edit added one.
        assert_eq!(file.staged_stat, LineStat::default());
        assert_eq!(file.unstaged_stat, LineStat { added: 1, deleted: 0 });
        assert_eq!(state.status_of("src/new_name.rs"), Some(ChangeKind::Modified));

        stage(&root, std::slice::from_ref(&file.path)).unwrap();
        let state = read_state(&root).unwrap();
        assert_eq!(state.files[0].path, "src/new_name.rs");
        assert_eq!(state.files[0].unstaged, None);

        // Unstaging the new path puts the old one back in the index too.
        unstage(&root, &["src/new_name.rs".into()]).unwrap();
        let state = read_state(&root).unwrap();
        let kinds: Vec<_> = state.files.iter().map(|file| (file.path.as_str(), file.staged, file.unstaged)).collect();
        assert_eq!(kinds, [("src/new_name.rs", None, Some(ChangeKind::Untracked)), ("src/old_name.rs", None, Some(ChangeKind::Deleted)),]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restoring_a_staged_rename_puts_the_file_back_under_its_old_name() {
        let root = scratch_repo("restore-rename");
        // Git for Windows turns autocrlf on, which would hand the file back with CRLF.
        cli::git(&root, &["config", "core.autocrlf", "false"]).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        let body: String = (0..20).map(|n| format!("line {n}\n")).collect();
        fs::write(root.join("src/old_name.rs"), &body).unwrap();
        stage(&root, &["src/old_name.rs".into()]).unwrap();
        commit(&root, "first", false).unwrap();
        fs::rename(root.join("src/old_name.rs"), root.join("src/new_name.rs")).unwrap();
        stage(&root, &["src/old_name.rs".into(), "src/new_name.rs".into()]).unwrap();
        fs::write(root.join("src/new_name.rs"), format!("{body}one more\n")).unwrap();
        assert_eq!(staged_renames_from(&root, &["src/new_name.rs".into()]).unwrap(), ["src/old_name.rs"]);

        restore(&root, "HEAD", &["src/new_name.rs".into()]).unwrap();
        assert_eq!(fs::read_to_string(root.join("src/old_name.rs")).unwrap(), body);
        assert!(!root.join("src/new_name.rs").exists());
        assert!(read_state(&root).unwrap().files.is_empty(), "nothing left changed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_commit_runs_the_repositorys_hooks_signed_or_not() {
        let root = scratch_repo("hooks");
        let hooks = root.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        // Here, whatever folder the user's own config names for hooks.
        cli::git(&root, &["config", "core.hooksPath", hooks.to_str().unwrap()]).unwrap();
        let hook = hooks.join("pre-commit");
        fs::write(&hook, "#!/bin/sh\necho 'no commits on Fridays' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(root.join("a.txt"), "a\n").unwrap();
        stage(&root, &["a.txt".into()]).unwrap();
        let error = commit(&root, "first", false).unwrap_err().to_string();
        assert!(error.contains("no commits on Fridays"), "{error}");
        fs::remove_file(&hook).unwrap();
        commit(&root, "first", false).unwrap();
        assert_eq!(cli::git(&root, &["log", "-1", "--format=%s"]).unwrap().trim(), "first");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn large_tracked_files_skip_poll_line_stats_and_gutter_diff() {
        let root = scratch_repo("large-caps");
        let big = "x".repeat((LINE_STAT_LIMIT as usize) + 4096) + "\n";
        fs::write(root.join("big.tsv"), &big).unwrap();
        stage(&root, &["big.tsv".into()]).unwrap();
        commit(&root, "add big", false).unwrap();

        let modified = format!("{big}extra\n");
        fs::write(root.join("big.tsv"), &modified).unwrap();
        let state = read_state(&root).unwrap();
        let file = state.files.iter().find(|f| f.path == "big.tsv").expect("big.tsv listed");
        assert_eq!(file.unstaged, Some(ChangeKind::Modified));
        assert_eq!(file.unstaged_stat, LineStat::default(), "files above LINE_STAT_LIMIT skip Patch::from_diff");

        let huge_buf = "y".repeat(GUTTER_DIFF_LIMIT + 1024);
        assert_eq!(diff_against_index(&root, "big.tsv", &huge_buf).unwrap(), Some(Vec::new()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn untracked_line_counts_are_cached_and_invalidated_on_change() {
        let root = scratch_repo("untracked-cache");
        let file = root.join("notes.txt");
        fs::write(&file, "a\nb\nc\n").unwrap();
        // Backdate mtime past the racily-clean window so the entry is cacheable.
        let older = SystemTime::now() - Duration::from_secs(10);
        fs::File::options().write(true).open(&file).unwrap().set_modified(older).unwrap();

        let before = UNTRACKED_READS.load(std::sync::atomic::Ordering::Relaxed);
        let first = read_state(&root).unwrap();
        let after_first = UNTRACKED_READS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(first.files[0].unstaged_stat, LineStat { added: 3, deleted: 0 });
        assert!(after_first > before, "initial poll reads the untracked file");

        let second = read_state(&root).unwrap();
        let after_second = UNTRACKED_READS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(second.files[0].unstaged_stat, LineStat { added: 3, deleted: 0 });
        assert_eq!(after_second, after_first, "unchanged untracked file should hit cache without fs::read");

        // Same byte length, newer mtime, different line count: cache must miss.
        fs::write(&file, "abcdef").unwrap();
        let newer = SystemTime::now() - Duration::from_secs(5);
        fs::File::options().write(true).open(&file).unwrap().set_modified(newer).unwrap();
        let third = read_state(&root).unwrap();
        assert_eq!(third.files[0].unstaged_stat, LineStat { added: 1, deleted: 0 });
        let _ = fs::remove_dir_all(&root);
    }
}
