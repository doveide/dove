//! Worktrees dove makes of a project for its own work: an isolated agent's
//! copy, a flow's try. Several are made and removed at once, in the same
//! repository, while git commands of agents and of the user run in it.

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::Result;

use crate::cli::git;

/// No hooks run for a worktree dove makes for itself (its checkout, its
/// bookkeeping commits): they are the user's, for their own checkouts.
pub const NO_HOOKS: [&str; 2] = ["-c", "core.hooksPath=.flock-no-hooks"];

/// A commit dove makes in a worktree of its own runs no automatic
/// maintenance (`git maintenance run --auto`, or `git gc --auto` before git
/// 2.29): its worktree pruning would remove the entry of a worktree being
/// added ([`add_detached`]), and a batch of agents commits in their copies
/// while the next copies are added.
pub const NO_MAINTENANCE: [&str; 4] = ["-c", "maintenance.auto=false", "-c", "gc.auto=0"];

/// How often [`add_detached`] tries.
const ADD_ATTEMPTS: usize = 3;

/// `git worktree add` and `remove` read and rewrite `.git/worktrees`
/// without a lock of their own: run together, one finds another's half-made
/// entry and gives up ("failed to read .git/worktrees/…"). In this process
/// they run one at a time; checking the files out, the slow part, does not
/// wait for them.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn one_at_a_time() -> MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A worktree of `revision` of `root` at `copy`, detached, with its files
/// checked out or not (`checkout`), and no hooks run.
///
/// Git makes the worktree's entry in `.git/worktrees` and only then locks
/// it; a `git worktree prune` run in that instant takes the entry for an
/// abandoned one and removes it, and the add fails ("could not open
/// '.git/worktrees/<name>/locked' for writing"). Git runs that prune by
/// itself, as automatic maintenance after a commit (an agent's in its copy,
/// the user's), so the add is made again; nothing is left of the failed
/// one.
pub fn add_detached(root: &Path, copy: &Path, revision: &str, checkout: bool) -> Result<()> {
    let path = copy.to_string_lossy();
    let mut args: Vec<&str> = NO_HOOKS.to_vec();
    args.extend(["worktree", "add", "--detach"]);
    if !checkout {
        args.push("--no-checkout");
    }
    args.extend([&*path, revision]);
    add(root, copy, &args, &args)
}

/// A worktree of `root` at `copy` on a new branch `branch` started at
/// `revision`, its files checked out and no hooks run; made again as
/// [`add_detached`] is when pruned under it.
pub fn add_branch(root: &Path, copy: &Path, branch: &str, revision: &str) -> Result<()> {
    let path = copy.to_string_lossy();
    let mut first: Vec<&str> = NO_HOOKS.to_vec();
    first.extend(["worktree", "add", "-q", "-b", branch, &*path, revision]);
    // Git made the branch before the add failed: the next try checks it out.
    let mut again: Vec<&str> = NO_HOOKS.to_vec();
    again.extend(["worktree", "add", "-q", &*path, branch]);
    add(root, copy, &first, &again)
}

/// Run `git first`, then `git again` while the entry of `copy` is pruned
/// under it, one add at a time in this process.
fn add(root: &Path, copy: &Path, first: &[&str], again: &[&str]) -> Result<()> {
    let name = copy.file_name().unwrap_or_default().to_string_lossy();
    let _one_at_a_time = one_at_a_time();
    let mut attempt = 1;
    loop {
        let args = if attempt == 1 { first } else { again };
        match git(root, args) {
            Err(error) if attempt < ADD_ATTEMPTS && pruned_while_adding(&error.to_string(), &name) => attempt += 1,
            added => return added.map(|_| ()),
        }
    }
}

/// Git's `error` says the entry `worktrees/<name>` it was making went away
/// under it (git's messages are read in the C locale).
fn pruned_while_adding(error: &str, name: &str) -> bool {
    !name.is_empty()
        && (error.contains(&format!("worktrees/{name}/locked' for writing"))
            || error.contains("could not create directory of '") && error.contains(&format!("worktrees/{name}'")))
}

/// Removes the worktree at `copy` of `root`: its files, and its entry. The
/// folder goes too when git leaves it (on Windows, while anything still has
/// a file in it open), and then the entry, which git removes by itself once
/// the folder is gone. Never `git worktree prune`: it would remove the
/// half-made entry of a worktree another process is adding ([`add_detached`]).
pub fn remove(root: &Path, copy: &Path) {
    let path = copy.to_string_lossy();
    {
        let _one_at_a_time = one_at_a_time();
        let _ = git(root, &["worktree", "remove", "--force", &path]);
    }
    if copy.exists() {
        let _ = fs::remove_dir_all(copy);
        let _one_at_a_time = one_at_a_time();
        let _ = git(root, &["worktree", "remove", "--force", &path]);
    }
}

/// How many files are changed and not committed in the checkout at `dir`,
/// untracked ones too ([`uncommitted_paths`]).
pub fn uncommitted(dir: &Path) -> usize {
    uncommitted_paths(dir).len()
}

/// The files changed and not committed in the checkout at `dir`, each
/// untracked one too (not only its folder), relative to its top.
pub fn uncommitted_paths(dir: &Path) -> Vec<String> {
    let Ok(out) = git(dir, &["status", "--porcelain", "--untracked-files=all", "-z"]) else { return Vec::new() };
    let mut paths = Vec::new();
    let mut entries = out.split('\0').filter(|entry| entry.len() > 3);
    while let Some(entry) = entries.next() {
        let (status, path) = entry.split_at(3);
        paths.push(path.to_owned());
        // A rename or copy is followed by the path it came from.
        if status.starts_with(['R', 'C']) {
            entries.next();
        }
    }
    paths
}

/// Stage `paths` (relative to the top of the worktree at `top`, with `/`)
/// and nothing else, for a commit of exactly them: each as it is on disk,
/// a deleted one deleted, and whatever else was staged unstaged (a merge
/// under way stays one).
pub fn stage_only(top: &Path, paths: &[String]) -> Result<()> {
    let wanted: HashSet<&str> = paths.iter().map(String::as_str).collect();
    let staged = git(top, &["diff", "--cached", "--name-only", "--no-renames", "-z"])?;
    let others: Vec<&str> = staged.split('\0').filter(|path| !path.is_empty() && !wanted.contains(path)).collect();
    let (here, gone): (Vec<&str>, Vec<&str>) =
        paths.iter().map(String::as_str).partition(|path| fs::symlink_metadata(top.join(path)).is_ok());
    let from_stdin = ["--pathspec-from-file=-", "--pathspec-file-nul"];
    let steps: [(&[&str], Vec<&str>); 3] = [
        (&["--literal-pathspecs", "reset", "-q"], others),
        (&["--literal-pathspecs", "add", "-A"], here),
        (&["--literal-pathspecs", "rm", "--cached", "-q", "--ignore-unmatch"], gone),
    ];
    for (command, paths) in steps {
        if paths.is_empty() {
            continue;
        }
        let args: Vec<&str> = command.iter().chain(&from_stdin).copied().collect();
        let list: Vec<u8> = paths.iter().flat_map(|path| path.bytes().chain([0])).collect();
        crate::cli::git_stdin(top, &args, &list)?;
    }
    Ok(())
}

/// Copy git's `index` to `scratch` for a `GIT_INDEX_FILE` snapshot,
/// preserving its modification time so git's racy-git check still sees
/// entries written in the same tick as `index` and re-hashes them rather
/// than trusting stale stat data. When `index` doesn't exist yet (an empty
/// repository) nothing is written; if the timestamp can't be preserved,
/// `scratch` is removed so git builds a fresh index from disk instead.
pub fn copy_index(index: &Path, scratch: &Path) -> Result<()> {
    let mut src = match fs::File::open(index) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let modified = src.metadata().and_then(|meta| meta.modified()).ok();
    let mut dst = fs::File::create(scratch)?;
    if let Err(err) = io::copy(&mut src, &mut dst) {
        drop(dst);
        let _ = fs::remove_file(scratch);
        return Err(err.into());
    }
    if !modified.is_some_and(|modified| dst.set_modified(modified).is_ok()) {
        drop(dst);
        let _ = fs::remove_file(scratch);
    }
    Ok(())
}

/// The worktree of the repository at `root` that branch `name` is checked
/// out in, when it is another folder than `root`'s own checkout.
pub fn of_branch(root: &Path, name: &str) -> Option<PathBuf> {
    let listed = git(root, &["worktree", "list", "--porcelain"]).ok()?;
    let here = git(root, &["rev-parse", "--show-toplevel"]).ok()?;
    let same =
        |a: &Path, b: &Path| a.canonicalize().unwrap_or_else(|_| a.to_path_buf()) == b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    let wanted = format!("branch refs/heads/{name}");
    let mut folder: Option<&Path> = None;
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            folder = Some(Path::new(path));
        } else if line == wanted {
            return folder.filter(|folder| !same(folder, Path::new(here.trim()))).map(Path::to_path_buf);
        }
    }
    None
}

/// [`uncommitted`] of each branch checked out in a worktree of the
/// repository at `root` that holds any: that work is merged nowhere, even
/// when the branch's commits are.
pub fn uncommitted_by_branch(root: &Path) -> HashMap<String, usize> {
    let Ok(listed) = git(root, &["worktree", "list", "--porcelain"]) else { return HashMap::new() };
    let mut folder: Option<&Path> = None;
    let mut out = HashMap::new();
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            folder = Some(Path::new(path));
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(folder) = folder
        {
            let files = uncommitted(folder);
            if files > 0 {
                out.insert(branch.to_owned(), files);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::path::PathBuf;

    use super::*;

    /// A repository with `a.txt` committed. Its commits' automatic
    /// maintenance runs before they return (git detaches it by default on
    /// macOS and Linux, and it would prune the entry a test plants).
    fn repo(dir: &Path) -> PathBuf {
        let _ = fs::remove_dir_all(dir);
        let root = dir.join("project");
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]).unwrap();
        for (key, value) in [("core.autocrlf", "false"), ("maintenance.autoDetach", "false"), ("gc.autoDetach", "false")] {
            git(&root, &["config", key, value]).unwrap();
        }
        fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&root, &["add", "a.txt"]).unwrap();
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-q", "-m", "a"]).unwrap();
        root
    }

    fn listed(root: &Path) -> usize {
        git(root, &["worktree", "list", "--porcelain"]).unwrap().matches("worktree ").count()
    }

    #[test]
    fn a_worktree_is_added_with_or_without_its_files_and_removed() {
        let dir = std::env::temp_dir().join(format!("dove-git-worktree-{}", std::process::id()));
        let root = repo(&dir);
        let (files, bare) = (dir.join("files"), dir.join("bare"));
        add_detached(&root, &files, "HEAD", true).unwrap();
        add_detached(&root, &bare, "HEAD", false).unwrap();
        assert_eq!(fs::read_to_string(files.join("a.txt")).unwrap(), "a\n");
        assert!(bare.is_dir() && !bare.join("a.txt").exists());
        let error = add_detached(&root, &files, "HEAD", true).unwrap_err().to_string();
        assert!(error.contains("already exists"), "{error}");

        remove(&root, &files);
        remove(&root, &bare);
        assert!(!files.exists() && !bare.exists());
        assert_eq!(listed(&root), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Removing a worktree, also one whose folder git leaves behind, keeps
    /// the half-made entry of a worktree another process is adding.
    #[test]
    fn removing_a_worktree_leaves_one_being_added_alone() {
        let dir = std::env::temp_dir().join(format!("dove-git-worktree-others-{}", std::process::id()));
        let root = repo(&dir);
        let being_added = root.join(".git").join("worktrees").join("other");
        let (plain, left) = (dir.join("plain"), dir.join("left"));
        add_detached(&root, &plain, "HEAD", true).unwrap();
        add_detached(&root, &left, "HEAD", true).unwrap();
        fs::create_dir_all(&being_added).unwrap();
        remove(&root, &plain);
        // Without its `.git` file, git won't remove the folder.
        fs::remove_file(left.join(".git")).unwrap();
        remove(&root, &left);
        assert!(!plain.exists() && !left.exists());
        assert!(being_added.is_dir(), "the entry of the worktree being added was pruned");
        fs::remove_dir(&being_added).unwrap();
        assert_eq!(listed(&root), 1, "both entries are gone");
        let _ = fs::remove_dir_all(&dir);
    }

    /// Pruned by another git in that instant, the add is made again; any
    /// other failure is reported.
    #[test]
    fn an_add_whose_entry_was_pruned_under_it_is_told_from_other_failures() {
        let pruned = "git worktree: Preparing worktree (detached HEAD 4be2d48)\nfatal: could not open '.git/worktrees/Worker4/locked' for writing: \
                      No such file or directory";
        assert!(pruned_while_adding(pruned, "Worker4"));
        let gone = "git worktree: fatal: could not create directory of '.git/worktrees/Worker4': No such file or directory";
        assert!(pruned_while_adding(gone, "Worker4"));
        assert!(!pruned_while_adding(pruned, "Worker"), "another worktree's entry");
        let exists = "git worktree: fatal: '/x/worktrees/session-1/Worker4' already exists";
        assert!(!pruned_while_adding(exists, "Worker4"));
        assert!(!pruned_while_adding("git worktree: fatal: invalid reference: HEAD", "Worker4"));
    }

    #[test]
    fn a_worktree_on_a_new_branch_runs_no_hooks_and_a_branch_is_started_once() {
        let dir = std::env::temp_dir().join(format!("dove-git-worktree-branch-{}", std::process::id()));
        let root = repo(&dir);
        let hooks = root.join(".git").join("hooks");
        fs::create_dir_all(&hooks).unwrap();
        // Here, whatever folder the user's own config names for hooks.
        git(&root, &["config", "core.hooksPath", hooks.to_str().unwrap()]).unwrap();
        let hook = hooks.join("post-checkout");
        fs::write(&hook, "#!/bin/sh\ntouch hook-ran\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let tree = dir.join("task");
        add_branch(&root, &tree, "task/x", "HEAD").unwrap();
        assert_eq!(fs::read_to_string(tree.join("a.txt")).unwrap(), "a\n");
        assert_eq!(git(&tree, &["symbolic-ref", "--short", "HEAD"]).unwrap().trim(), "task/x");
        assert!(!tree.join("hook-ran").exists(), "the post-checkout hook ran");
        assert!(add_branch(&root, &dir.join("again"), "task/x", "HEAD").is_err(), "a branch can't be started twice");
        remove(&root, &tree);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A task branch whose work is uncommitted in its worktree (no commit
    /// of its own, so git counts it merged into main) is not merged: the
    /// branch list reads it so, and nothing deletes it as merged.
    #[test]
    fn a_branch_with_work_left_in_its_worktree_is_not_merged() {
        let dir = std::env::temp_dir().join(format!("dove-git-worktree-uncommitted-{}", std::process::id()));
        let root = repo(&dir);
        git(&root, &["branch", "-m", "main"]).unwrap();
        let tree = dir.join("task-shell");
        add_branch(&root, &tree, "task/shell", "HEAD").unwrap();
        let task = |root: &Path| crate::sync::branches(root).unwrap().local.into_iter().find(|branch| branch.name == "task/shell").unwrap();
        assert!(task(&root).merged, "nothing done yet: git's merged");
        assert!(uncommitted_by_branch(&root).is_empty());

        fs::write(tree.join("a.txt"), "changed\n").unwrap();
        fs::write(tree.join("shell.c"), "int main(void) { return 0; }\n").unwrap();
        assert_eq!(uncommitted(&tree), 2);
        assert_eq!(uncommitted_by_branch(&root), HashMap::from([("task/shell".to_owned(), 2)]));
        let branch = task(&root);
        assert_eq!((branch.merged, branch.uncommitted, branch.ahead), (false, 2, 0));
        remove(&root, &tree);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Only the paths asked for are staged: a change, a new file and a
    /// deletion; the build output beside them and a file staged before
    /// are not.
    #[test]
    fn only_the_paths_asked_for_are_staged() {
        let dir = std::env::temp_dir().join(format!("dove-git-worktree-stage-{}", std::process::id()));
        let root = repo(&dir);
        fs::write(root.join("b.txt"), "b\n").unwrap();
        git(&root, &["add", "b.txt"]).unwrap();
        git(&root, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-q", "-m", "b"]).unwrap();
        fs::write(root.join("a.txt"), "changed\n").unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        fs::write(root.join("hello c.c"), "int main(void) { return 0; }\n").unwrap();
        fs::create_dir_all(root.join("build")).unwrap();
        fs::write(root.join("build/hello"), "binary").unwrap();
        fs::write(root.join("staged.txt"), "s\n").unwrap();
        git(&root, &["add", "staged.txt"]).unwrap();

        let paths = ["a.txt", "b.txt", "hello c.c"].map(str::to_owned);
        stage_only(&root, &paths).unwrap();
        let staged = git(&root, &["diff", "--cached", "--name-status"]).unwrap();
        assert_eq!(staged, "M\ta.txt\nD\tb.txt\nA\thello c.c\n");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A scratch copy of `.git/index` keeps the index's modification time so
    /// git's racy-git check still catches same-tick, same-size edits; a
    /// missing index leaves `scratch` absent.
    #[test]
    fn copy_index_preserves_mtime_so_racy_git_edits_are_detected() {
        use std::{
            process::Command,
            time::{Duration, SystemTime},
        };

        let dir = std::env::temp_dir().join(format!("dove-git-worktree-copy-index-{}", std::process::id()));
        let root = repo(&dir);
        git(&root, &["config", "core.trustctime", "false"]).unwrap();

        let missing = dir.join("missing-scratch");
        copy_index(&dir.join("no-such-index"), &missing).unwrap();
        assert!(!missing.exists());

        let file = root.join("a.txt");
        let index = PathBuf::from(git(&root, &["rev-parse", "--path-format=absolute", "--git-path", "index"]).unwrap().trim());
        let past = SystemTime::now() - Duration::from_secs(10);

        // Cache `past` as `a.txt`'s mtime in `.git/index`, then backdate the
        // index file to `past` so the entry is racily clean.
        fs::File::options().write(true).open(&file).unwrap().set_modified(past).unwrap();
        git(&root, &["update-index", "--refresh"]).unwrap();
        fs::File::options().write(true).open(&index).unwrap().set_modified(past).unwrap();
        let index_mtime = fs::metadata(&index).unwrap().modified().unwrap();

        // Overwrite `a.txt` with the same byte length ("b\n" vs "a\n") and
        // keep the same mtime (as happens within one timestamp tick).
        fs::write(&file, "b\n").unwrap();
        fs::File::options().write(true).open(&file).unwrap().set_modified(past).unwrap();

        let run_with_index = |scratch: &Path, args: &[&str]| -> String {
            let out = Command::new("git").args(args).current_dir(&root).env("GIT_INDEX_FILE", scratch).env("LC_ALL", "C").output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // Control: copying the bytes with the current mtime defeats racy-git
        // and misses the edit.
        let stale = dir.join("stale.index");
        fs::write(&stale, fs::read(&index).unwrap()).unwrap();
        run_with_index(&stale, &["add", "-A"]);
        assert_eq!(run_with_index(&stale, &["diff", "--cached", "--name-only"]), "");

        // Fix: `copy_index` preserves `index`'s mtime so git hashes `a.txt`
        // and stages the edit.
        let scratch = dir.join("preserved.index");
        copy_index(&index, &scratch).unwrap();
        assert_eq!(fs::metadata(&scratch).unwrap().modified().unwrap(), index_mtime);
        run_with_index(&scratch, &["add", "-A"]);
        assert_eq!(run_with_index(&scratch, &["diff", "--cached", "--name-only"]), "a.txt\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
