//! What the Changes view reads from the repository beyond the files'
//! status (which the project keeps): how many commits Push sends, a merge
//! that stopped, when it last fetched, a lock another git program left, the
//! history with who helped make each commit, what waits on the remote, and
//! how much of each partly staged file is staged. Read off the UI thread
//! whenever git's state changes.

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

use dove_diff::{Diff, DiffOptions};
use dove_git::{
    compare::{self, Content},
    log::{CommitInfo, LogScope, RefMap},
    sync::{self, LastFetch, MergeState},
};

/// Commits the history lists at first, and how many more each "Show more"
/// adds.
pub const HISTORY: usize = 60;

/// Incoming commits listed at most; the rest are counted.
pub const INCOMING: usize = 50;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub push: usize,
    pub upstream: Option<String>,
    pub merge: Option<MergeState>,
    pub fetched: Option<LastFetch>,
    /// The repository has a remote to fetch from.
    pub remote: bool,
    /// When the index lock another git program left was made.
    pub lock: Option<SystemTime>,
    pub log: Vec<CommitInfo>,
    pub refs: RefMap,
    /// `user.email`, to call your commits "you".
    pub me: Option<String>,
    /// The agents each commit names as having helped, by id.
    pub assisted: HashMap<String, Vec<String>>,
    /// Commits on the upstream not merged yet, the newest [`INCOMING`].
    pub incoming: Vec<CommitInfo>,
    /// How many commits on the upstream are not merged yet.
    pub incoming_count: usize,
    /// The upstream's remote is on github.com.
    pub github: bool,
    /// For a partly staged file: its blocks staged and its blocks in all.
    pub blocks: HashMap<String, (usize, usize)>,
    /// The repository has no commit yet.
    pub unborn: bool,
    /// Local branches all in the trunk already (Branches says they can go):
    /// History doesn't label commits with them.
    pub done: Vec<String>,
}

/// Read the repository at `root`. `partly`: the files with both staged and
/// unstaged changes; `file`: the history of this file only (of one line of
/// it, when a line is given); `history`: how many commits to list.
pub fn read(root: &Path, partly: &[String], file: Option<(&str, Option<u32>)>, history: usize) -> anyhow::Result<Snapshot> {
    let log = dove_git::log::read_log(root, &LogScope::Revisions(vec!["HEAD".into()]), history)?;
    let unborn = log.refs.head.is_none();
    let commits = match file {
        Some((path, Some(line))) if !unborn => sync::line_log(root, path, line, history)?,
        Some((path, None)) if !unborn => sync::file_log(root, path, history)?,
        _ => log.commits,
    };
    let upstream = sync::upstream(root);
    let github = upstream
        .as_deref()
        .and_then(|upstream| dove_git::branchwork::remote_url(root, upstream.split('/').next()?))
        .is_some_and(|url| url.to_ascii_lowercase().contains("github.com"));
    let (incoming, incoming_count) = sync::incoming(root, INCOMING).unwrap_or_default();
    let ids: Vec<String> = commits.iter().map(|commit| commit.id.clone()).collect();
    let remote = sync::remotes(root).is_ok_and(|remotes| !remotes.is_empty());
    Ok(Snapshot {
        // With no remote there is nowhere to push to.
        push: if remote { sync::push_count(root).unwrap_or(0) } else { 0 },
        upstream,
        github,
        merge: sync::merge_state(root)?,
        fetched: sync::last_fetch(root),
        remote,
        lock: sync::index_lock(root).map(|(_, made)| made),
        assisted: sync::assisted(root, &ids).unwrap_or_default(),
        log: commits,
        refs: log.refs,
        me: log.me,
        incoming,
        incoming_count,
        blocks: partly.iter().filter_map(|path| Some((path.clone(), staged_blocks(root, path)?))).collect(),
        unborn,
        done: sync::branches(root)
            .map(|branches| branches.local.into_iter().filter(|branch| branch.merged).map(|branch| branch.name).collect())
            .unwrap_or_default(),
    })
}

/// How many of a file's changed blocks are staged, of how many it has
/// against `HEAD`.
fn staged_blocks(root: &Path, path: &str) -> Option<(usize, usize)> {
    const STAGED_BLOCKS_LIMIT: u64 = 2 * 1024 * 1024;
    const STAGED_BLOCKS_DEADLINE: Duration = Duration::from_millis(200);
    let file_path = root.join(path);
    if std::fs::metadata(&file_path).ok()?.len() > STAGED_BLOCKS_LIMIT {
        return None;
    }
    let text = |content: Option<Content>| match content {
        Some(Content::Text(text)) => (text.len() as u64 <= STAGED_BLOCKS_LIMIT).then_some(text),
        None => Some(String::new()),
        Some(Content::Binary { .. }) => None,
    };
    let head = text(compare::revision_content(root, "HEAD", path).ok()?)?;
    let index = text(compare::index_content(root, path).ok()?)?;
    let disk = std::fs::read_to_string(&file_path).ok()?;
    let options = DiffOptions { deadline: Some(Instant::now() + STAGED_BLOCKS_DEADLINE), ..DiffOptions::default() };
    let blocks = |old: &str, new: &str| Diff::new_unpaired(old, new, &options).blocks().len();
    Some((blocks(&head, &index), blocks(&head, &disk)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn git(root: &Path, args: &[&str]) {
        let output = std::process::Command::new("git").current_dir(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn nothing_to_push_without_a_remote() {
        let root = std::env::temp_dir().join(format!("dove-changes-no-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(&root, &["add", "a.txt"]);
        git(
            &root,
            &["-c", "user.name=Dove Test", "-c", "user.email=dove@example.com", "-c", "commit.gpgsign=false", "commit", "-q", "-m", "one"],
        );
        let snapshot = read(&root, &[], None, HISTORY).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(!snapshot.remote);
        assert_eq!(snapshot.push, 0);
    }
}
