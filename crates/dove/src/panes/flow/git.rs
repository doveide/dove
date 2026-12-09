//! The local half of the board: branches with their last commit, how far
//! each is ahead of and behind the default branch, whether it was merged,
//! the worktree it is checked out in; and the transitions git does on its
//! own (create, switch, push, squash-merge, delete).

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use chrono::{DateTime, Utc};

use super::run::{git, git_checked};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalBranch {
    pub name: String,
    pub tip: String,
    pub upstream: Option<String>,
    /// The upstream was deleted (typically after its PR merged).
    pub gone: bool,
    pub date: Option<DateTime<Utc>>,
    pub author: String,
    pub email: String,
    pub subject: String,
    /// Commits on the branch and not on the default branch.
    pub ahead: usize,
    /// Commits on the default branch and not on this one.
    pub behind: usize,
    /// Its work is in the default branch (fast-forward or merge commit).
    pub merged: bool,
    /// The worktree it is checked out in, if any.
    pub worktree: Option<PathBuf>,
    /// The files it changes against the default branch (for its icon).
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub short: String,
    pub subject: String,
    pub author: String,
    pub date: Option<DateTime<Utc>>,
}

/// What git says about the repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalRepo {
    pub default_branch: String,
    /// The branch checked out in the main worktree (`None` when detached).
    pub current: Option<String>,
    /// Every branch but the default one, most recently committed first.
    pub branches: Vec<LocalBranch>,
    /// The default branch's tip.
    pub default_tip: String,
    pub user_name: Option<String>,
    pub user_email: Option<String>,
    /// A remote on github.com.
    pub github_remote: bool,
    /// Any remote at all (`origin`, for pushes).
    pub remote: Option<String>,
}

/// One `for-each-ref` row, before the per-branch queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefRow {
    pub name: String,
    pub tip: String,
    pub upstream: Option<String>,
    pub gone: bool,
    pub date: Option<DateTime<Utc>>,
    pub author: String,
    pub email: String,
    pub subject: String,
}

pub const REF_FORMAT: &str = "--format=%(refname:short)%00%(objectname)%00%(upstream:short)%00%(upstream:track)%00%(committerdate:iso-strict)%00%(authorname)%00%(authoremail)%00%(subject)";

pub fn parse_refs(out: &str) -> Vec<RefRow> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let name = fields.next()?.to_string();
            let tip = fields.next()?.to_string();
            let upstream = fields.next().filter(|value| !value.is_empty()).map(str::to_string);
            let track = fields.next().unwrap_or_default();
            let date = fields
                .next()
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                .map(|date| date.with_timezone(&Utc));
            let author = fields.next().unwrap_or_default().to_string();
            let email = fields
                .next()
                .unwrap_or_default()
                .trim_matches(['<', '>'])
                .to_string();
            let subject = fields.next().unwrap_or_default().to_string();
            (!name.is_empty()).then_some(RefRow {
                name,
                tip,
                upstream,
                gone: track.contains("gone"),
                date,
                author,
                email,
                subject,
            })
        })
        .collect()
}

/// `rev-list --left-right --count default...branch`: `(behind, ahead)`.
pub fn parse_left_right(out: &str) -> Option<(usize, usize)> {
    let mut parts = out.split_whitespace();
    let behind = parts.next()?.parse().ok()?;
    let ahead = parts.next()?.parse().ok()?;
    Some((behind, ahead))
}

/// `worktree list --porcelain`: each worktree's folder and branch.
pub fn parse_worktrees(out: &str) -> Vec<(PathBuf, Option<String>)> {
    let mut trees = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch = None;
    for line in out.lines().chain(std::iter::once("")) {
        if let Some(value) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(value));
        } else if let Some(value) = line.strip_prefix("branch ") {
            branch = Some(value.trim_start_matches("refs/heads/").to_string());
        } else if line.is_empty()
            && let Some(done) = path.take()
        {
            trees.push((done, branch.take()));
        }
    }
    trees
}

pub const LOG_FORMAT: &str = "--format=%h%x00%s%x00%an%x00%cI";

pub fn parse_log(out: &str) -> Vec<Commit> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let short = fields.next()?.to_string();
            let subject = fields.next()?.to_string();
            let author = fields.next().unwrap_or_default().to_string();
            let date = fields
                .next()
                .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                .map(|date| date.with_timezone(&Utc));
            (!short.is_empty()).then_some(Commit { short, subject, author, date })
        })
        .collect()
}

/// Whether a branch's reflog shows work on it (commits, merges, rebases),
/// not only its creation: an empty new branch is not "merged".
pub fn reflog_has_work(out: &str) -> bool {
    out.lines().any(|line| {
        let line = line.trim_start();
        ["commit", "merge", "rebase", "pull", "cherry-pick", "reset"]
            .iter()
            .any(|kind| line.starts_with(kind))
    })
}

/// The default branch: `origin/HEAD`'s target, the one GitHub names, a
/// conventional name, or the current branch.
pub fn pick_default(origin_head: Option<&str>, github: Option<&str>, names: &[String], current: Option<&str>) -> String {
    if let Some(head) = origin_head.map(str::trim).filter(|head| !head.is_empty()) {
        return head.strip_prefix("origin/").unwrap_or(head).to_string();
    }
    if let Some(github) = github.filter(|github| names.iter().any(|name| name == github)) {
        return github.to_string();
    }
    for conventional in ["main", "master", "trunk", "develop"] {
        if names.iter().any(|name| name == conventional) {
            return conventional.to_string();
        }
    }
    current.unwrap_or("main").to_string()
}

/// Read the repository in `root`. `github_default` is the default branch
/// GitHub reports, when known.
pub fn load(root: &Path, github_default: Option<&str>) -> Result<LocalRepo> {
    let rows = parse_refs(&git(root, &["for-each-ref", "--sort=-committerdate", REF_FORMAT, "refs/heads"])?);
    let names: Vec<String> = rows.iter().map(|row| row.name.clone()).collect();
    let current = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty());
    let origin_head = git(root, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]).ok();
    let default_branch = pick_default(origin_head.as_deref(), github_default, &names, current.as_deref());
    let default_tip = rows
        .iter()
        .find(|row| row.name == default_branch)
        .map(|row| row.tip.clone())
        .unwrap_or_default();
    let worktrees = git(root, &["worktree", "list", "--porcelain"])
        .map(|out| parse_worktrees(&out))
        .unwrap_or_default();
    let merged: Vec<String> = git(root, &["branch", "--merged", &default_branch, "--format=%(refname:short)"])
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default();

    let mut branches = Vec::new();
    // Old branches past the first 40 stay off the board.
    for row in rows.into_iter().filter(|row| row.name != default_branch).take(40) {
        let range = format!("{default_branch}...{}", row.name);
        let (behind, ahead) = git(root, &["rev-list", "--left-right", "--count", &range])
            .ok()
            .and_then(|out| parse_left_right(&out))
            .unwrap_or_default();
        let worktree = worktrees
            .iter()
            .find(|(_, branch)| branch.as_deref() == Some(row.name.as_str()))
            .map(|(path, _)| path.clone());
        // Work left uncommitted in the worktree it is checked out in (a
        // task's) is merged nowhere.
        let merged = ahead == 0
            && merged.contains(&row.name)
            && row.tip != default_tip
            && (row.gone
                || git(root, &["reflog", "show", "--format=%gs", &format!("refs/heads/{}", row.name)])
                    .is_ok_and(|out| reflog_has_work(&out)))
            && worktree.as_deref().is_none_or(|tree| dove_git::worktree::uncommitted(tree) == 0);
        let files = if ahead > 0 {
            git(root, &["diff", "--name-only", &range])
                .map(|out| out.lines().take(200).map(str::to_string).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        branches.push(LocalBranch {
            name: row.name,
            tip: row.tip,
            upstream: row.upstream,
            gone: row.gone,
            date: row.date,
            author: row.author,
            email: row.email,
            subject: row.subject,
            ahead,
            behind,
            merged,
            worktree,
            files,
        });
    }
    let config = |key: &str| {
        git(root, &["config", "--get", key])
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let remotes = git(root, &["remote", "-v"]).unwrap_or_default();
    let remote = remotes
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find(|name| *name == "origin")
        .or_else(|| remotes.lines().filter_map(|line| line.split_whitespace().next()).next())
        .map(str::to_string);
    Ok(LocalRepo {
        default_branch,
        current,
        branches,
        default_tip,
        user_name: config("user.name"),
        user_email: config("user.email"),
        github_remote: remotes.contains("github.com"),
        remote,
    })
}

/// The commits `branch` adds to `base` (or, for `base` itself, its latest).
pub fn commits(root: &Path, base: &str, branch: &str, limit: usize) -> Vec<Commit> {
    let limit = format!("-n{limit}");
    let range = if base == branch { branch.to_string() } else { format!("{base}..{branch}") };
    git(root, &["log", LOG_FORMAT, &limit, &range])
        .map(|out| parse_log(&out))
        .unwrap_or_default()
}

/// Create `name` from `base` and check it out (keeping uncommitted changes,
/// which git refuses when they conflict).
pub fn start_branch(root: &Path, name: &str, base: &str) -> Result<()> {
    git_checked(root, &["switch", "-c", name, base]).map(drop)
}

/// Create `name` at HEAD and check it out, taking the uncommitted changes
/// along.
pub fn branch_here(root: &Path, name: &str) -> Result<()> {
    git_checked(root, &["switch", "-c", name]).map(drop)
}

pub fn switch(root: &Path, name: &str) -> Result<()> {
    git_checked(root, &["switch", name]).map(drop)
}

pub fn push(root: &Path, remote: &str, branch: &str) -> Result<()> {
    git_checked(root, &["push", "-u", remote, branch]).map(drop)
}

/// Delete `branch` (`force` for unmerged work).
pub fn delete_branch(root: &Path, branch: &str, force: bool) -> Result<()> {
    git_checked(root, &["branch", if force { "-D" } else { "-d" }, branch]).map(drop)
}

/// Squash `branch` into `base` as one commit with `message`, then delete
/// the branch. Needs a clean working tree.
pub fn squash_merge(root: &Path, base: &str, branch: &str, message: &str) -> Result<()> {
    let dirty = git(root, &["status", "--porcelain", "--untracked-files=no"])?;
    if !dirty.trim().is_empty() {
        return Err(anyhow!("Commit or stash your changes first: the working tree has uncommitted changes"));
    }
    git_checked(root, &["switch", base])?;
    if let Err(err) = git_checked(root, &["merge", "--squash", branch]) {
        let _ = git_checked(root, &["merge", "--abort"]);
        let _ = git_checked(root, &["reset", "--merge"]);
        return Err(err);
    }
    git_checked(root, &["commit", "-m", message])?;
    git_checked(root, &["branch", "-D", branch]).map(drop)
}

/// Whether git takes `name` as a branch name (`git check-ref-format`'s rules).
pub fn is_valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.ends_with(".lock")
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && !name
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn parses_refs() {
        let out = "feat/142-batch\0a41c09e1\0origin/feat/142-batch\0[ahead 1]\x002026-11-09T10:00:00+01:00\0Wren\0<wren@example.com>\0render: flush the queue\nold\0deadbeef\0origin/old\0[gone]\x002026-01-01T00:00:00Z\0A\0<a@b>\0s\nlocal\0cafe\0\0\x002026-11-10T00:00:00Z\0B\0<b@c>\0wip: thing\n";
        let rows = parse_refs(out);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "feat/142-batch");
        assert_eq!(rows[0].upstream.as_deref(), Some("origin/feat/142-batch"));
        assert!(!rows[0].gone);
        assert_eq!(rows[0].email, "wren@example.com");
        assert_eq!(rows[0].subject, "render: flush the queue");
        assert_eq!(rows[0].date.unwrap().to_rfc3339(), "2026-11-09T09:00:00+00:00");
        assert!(rows[1].gone);
        assert_eq!(rows[2].upstream, None);
    }

    #[test]
    fn parses_counts_worktrees_and_log() {
        assert_eq!(parse_left_right("4\t3\n"), Some((4, 3)));
        assert_eq!(parse_left_right(""), None);

        let worktrees = "worktree C:/code/kestrel\nHEAD abc\nbranch refs/heads/main\n\nworktree C:/code/kestrel-142\nHEAD def\nbranch refs/heads/feat/142-batch\n\nworktree C:/code/detached\nHEAD 123\ndetached\n";
        assert_eq!(
            parse_worktrees(worktrees),
            [
                (PathBuf::from("C:/code/kestrel"), Some("main".to_string())),
                (PathBuf::from("C:/code/kestrel-142"), Some("feat/142-batch".to_string())),
                (PathBuf::from("C:/code/detached"), None),
            ]
        );

        let log = parse_log("a41c09e\0render: flush the queue at kMaxBatch\0Wren\x002026-11-09T10:00:00+01:00\n77e2b10\0render: collect\0Wren\0bad-date\n");
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].short, "a41c09e");
        assert!(log[0].date.is_some());
        assert_eq!(log[1].date, None);
    }

    #[test]
    fn reflog_tells_new_branches_from_worked_ones() {
        assert!(!reflog_has_work("branch: Created from main\n"));
        assert!(reflog_has_work("commit: render: flush\nbranch: Created from main\n"));
        assert!(reflog_has_work("merge main: Fast-forward\n"));
    }

    #[test]
    fn picks_the_default_branch() {
        let names = vec!["dev".to_string(), "master".to_string()];
        assert_eq!(pick_default(Some("origin/trunk\n"), None, &names, None), "trunk");
        assert_eq!(pick_default(None, Some("dev"), &names, None), "dev");
        assert_eq!(pick_default(None, Some("gone"), &names, None), "master");
        assert_eq!(pick_default(None, None, &["x".to_string()], Some("x")), "x");
    }

    #[test]
    fn validates_branch_names() {
        assert!(is_valid_branch_name("feat/142-batch"));
        assert!(!is_valid_branch_name("feat 142"));
        assert!(!is_valid_branch_name("feat/"));
        assert!(!is_valid_branch_name("a..b"));
        assert!(!is_valid_branch_name("-x"));
        assert!(!is_valid_branch_name("x.lock"));
    }
}
