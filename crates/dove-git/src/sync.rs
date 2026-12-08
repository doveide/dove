//! Working with the remote and between branches, as the Changes view does
//! it: how many commits Push would send, pushing (setting the upstream the
//! first time), pulling (a merge, which may stop on conflicts), what waits on
//! the remote, the branches with how far each is from its upstream, making,
//! switching and deleting branches, undoing the last commit, a merge that
//! stopped and finishing or cancelling it, and the files git keeps beside
//! the repository that the view reports on (when it last fetched, a lock
//! another program left).
//!
//! Everything goes through the git command line, so it behaves exactly as
//! it would in a terminal (hooks, credentials, config).

use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::{cli, log::CommitInfo, stack};

/// The commits Push would send: those the upstream lacks; without an
/// upstream, those on no remote branch; with no remote at all, those the
/// trunk lacks (the branch's own work).
pub fn push_count(root: &Path) -> Result<usize> {
    if cli::git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        return Ok(0);
    }
    if upstream(root).is_some() {
        return count(root, &["rev-list", "--count", "@{u}..HEAD"]);
    }
    if !remotes(root)?.is_empty() {
        return count(root, &["rev-list", "--count", "HEAD", "--not", "--remotes"]);
    }
    let branch = cli::git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_owned();
    match stack::trunk(root)? {
        Some(trunk) if trunk != branch => count(root, &["rev-list", "--count", &format!("{trunk}..HEAD")]),
        _ => count(root, &["rev-list", "--count", "HEAD"]),
    }
}

fn count(root: &Path, args: &[&str]) -> Result<usize> {
    let text = cli::git(root, args)?;
    text.trim().parse().with_context(|| format!("git printed {text:?} for a count"))
}

/// The checked-out branch's upstream ("origin/feat/x"), if it has one.
pub fn upstream(root: &Path) -> Option<String> {
    let text = cli::git(root, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).ok()?;
    let name = text.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

/// The repository's remotes, by name.
pub fn remotes(root: &Path) -> Result<Vec<String>> {
    Ok(cli::git(root, &["remote"])?.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect())
}

/// Push the checked-out branch. Without an upstream it is pushed to
/// `origin` (or the only remote) and that becomes its upstream.
pub fn push(root: &Path) -> Result<()> {
    if upstream(root).is_some() {
        return cli::git(root, &["push", "--quiet"]).map(drop);
    }
    let remotes = remotes(root)?;
    let Some(remote) = remotes.iter().find(|name| *name == "origin").or(remotes.first()) else {
        bail!("This repository has no remote to push to. Add one with `git remote add origin <url>`.");
    };
    let branch = cli::git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_owned();
    if branch == "HEAD" {
        bail!("No branch is checked out, so there is nothing to push. Make a branch first.");
    }
    cli::git(root, &["push", "--quiet", "--set-upstream", remote, &branch]).map(drop)
}

/// Whether a failed push was turned away because the remote has commits
/// this branch does not (pull first, then push).
pub fn push_was_rejected(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    ["rejected", "fetch first", "non-fast-forward", "tip of your current branch is behind"].iter().any(|needle| lower.contains(needle))
}

/// How a pull ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pulled {
    /// Nothing new on the remote.
    UpToDate,
    /// The remote's commits are in.
    Merged,
    /// The merge stopped on these files; see [`merge_state`].
    Conflicts(Vec<String>),
}

/// How a pull brings the remote's commits in (Settings › Git and GitHub ›
/// When pulling).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PullMode {
    /// A merge commit joins the two histories.
    #[default]
    Merge,
    /// Your commits are replayed on top of the remote's: history stays in
    /// a straight line. Uncommitted changes are put aside and back.
    Rebase,
}

/// Pull the upstream into the checked-out branch, as `mode` says.
pub fn pull(root: &Path, mode: PullMode) -> Result<Pulled> {
    if upstream(root).is_none() {
        bail!("This branch has no upstream to pull from. Push it first.");
    }
    let before = cli::git(root, &["rev-parse", "HEAD"])?;
    let how: &[&str] = match mode {
        PullMode::Merge => &["pull", "--no-rebase", "--no-edit", "--quiet"],
        PullMode::Rebase => &["pull", "--rebase", "--autostash", "--quiet"],
    };
    match cli::git(root, how) {
        Ok(_) => {
            let after = cli::git(root, &["rev-parse", "HEAD"])?;
            Ok(if before == after { Pulled::UpToDate } else { Pulled::Merged })
        }
        Err(error) => match merge_state(root)? {
            Some(state) if !state.conflicts.is_empty() => Ok(Pulled::Conflicts(state.conflicts)),
            _ => Err(error),
        },
    }
}

/// The folder of a rebase that stopped, if one did.
fn rebase_dir(git_dir: &Path) -> Option<PathBuf> {
    ["rebase-merge", "rebase-apply"].into_iter().map(|name| git_dir.join(name)).find(|dir| dir.is_dir())
}

/// A merge that stopped: what is left to resolve and what went in cleanly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeState {
    /// Files with conflicts left, relative to the root with `/`.
    pub conflicts: Vec<String>,
    /// Every file the merge stopped on, resolved ones too, as git lists
    /// them in its message.
    pub conflicted: Vec<String>,
    /// Files the merge changed without a conflict, with git's letter.
    pub merged: Vec<(String, char)>,
    /// What is merged in: the branch git names in its message ("origin/main").
    /// For a rebase, the branch your commits go on top of.
    pub theirs: String,
    /// A rebase stopped (pulling with Rebase), not a merge: finishing goes
    /// on with the next commit, cancelling puts the branch back.
    pub rebase: bool,
    /// Who made the last commit merged in, and when (Unix seconds).
    pub author: String,
    pub time: i64,
}

/// The merge (or rebase) in progress, if one stopped.
pub fn merge_state(root: &Path) -> Result<Option<MergeState>> {
    let git_dir = git_dir(root)?;
    let Ok(head) = fs::read_to_string(git_dir.join("MERGE_HEAD")) else {
        return rebase_state(root, &git_dir);
    };
    let head = head.lines().next().unwrap_or_default().trim().to_owned();
    let message = fs::read_to_string(git_dir.join("MERGE_MSG")).unwrap_or_default();
    let conflicts = unmerged(root)?;
    let merged = merged_cleanly(root, &conflicts);
    let about = cli::git(root, &["log", "-1", "--format=%an%x00%at", &head]).unwrap_or_default();
    let mut fields = about.trim_end().split('\0');
    let author = fields.next().unwrap_or_default().to_owned();
    let time = fields.next().and_then(|time| time.parse().ok()).unwrap_or(0);
    let remotes = remote_urls(root);
    let conflicted = conflicted_in(&message);
    Ok(Some(MergeState { conflicts, conflicted, merged, theirs: merged_name(&message, &remotes), rebase: false, author, time }))
}

/// Files with conflicts left.
fn unmerged(root: &Path) -> Result<Vec<String>> {
    Ok(cli::git(root, &["diff", "--name-only", "--diff-filter=U", "-z"])?
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Files staged without a conflict, with git's letter.
fn merged_cleanly(root: &Path, conflicts: &[String]) -> Vec<(String, char)> {
    cli::git(root, &["diff", "--cached", "--name-status", "-z", "--diff-filter=ACDMR"])
        .map(|text| name_status(&text))
        .unwrap_or_default()
        .into_iter()
        .filter(|(path, _)| !conflicts.contains(path))
        .collect()
}

/// A rebase that stopped on a commit of yours, as a [`MergeState`]: the
/// conflicts are that commit's, "theirs" is the branch it goes on top of.
fn rebase_state(root: &Path, git_dir: &Path) -> Result<Option<MergeState>> {
    let Some(dir) = rebase_dir(git_dir) else { return Ok(None) };
    let read = |name: &str| fs::read_to_string(dir.join(name)).map(|text| text.trim().to_owned()).unwrap_or_default();
    let conflicts = unmerged(root)?;
    let merged = merged_cleanly(root, &conflicts);
    let branch = read("head-name");
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
    let theirs = cli::git(root, &["rev-parse", "--abbrev-ref", &format!("{branch}@{{u}}")])
        .map(|name| name.trim().to_owned())
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "the other branch".to_owned());
    let onto = read("onto");
    let about = cli::git(root, &["log", "-1", "--format=%an%x00%at", &onto]).unwrap_or_default();
    let mut fields = about.trim_end().split('\0');
    let author = fields.next().unwrap_or_default().to_owned();
    let time = fields.next().and_then(|time| time.parse().ok()).unwrap_or(0);
    Ok(Some(MergeState { conflicted: conflicts.clone(), conflicts, merged, theirs, rebase: true, author, time }))
}

/// The files under "# Conflicts:" in git's merge message.
fn conflicted_in(message: &str) -> Vec<String> {
    message
        .lines()
        .skip_while(|line| line.trim() != "# Conflicts:")
        .skip(1)
        .map_while(|line| line.strip_prefix('#').map(str::trim).filter(|path| !path.is_empty()))
        .map(str::to_owned)
        .collect()
}

/// `git diff --name-status -z` output as (path, letter); a rename names
/// its new path.
fn name_status(text: &str) -> Vec<(String, char)> {
    let mut out = Vec::new();
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    while let Some(status) = fields.next() {
        let letter = status.chars().next().unwrap_or('M');
        let path = if matches!(letter, 'R' | 'C') {
            fields.next();
            fields.next()
        } else {
            fields.next()
        };
        if let Some(path) = path {
            out.push((path.to_owned(), letter));
        }
    }
    out
}

/// What a merge message says is merged in: "Merge remote-tracking branch
/// 'origin/main'" → "origin/main"; "Merge branch 'main' of <url>", as
/// `git pull` writes it, → "origin/main" when `remotes` (name, url) has
/// that url, else "main".
fn merged_name(message: &str, remotes: &[(String, String)]) -> String {
    let first = message.lines().next().unwrap_or_default();
    let quoted = first.split('\'').nth(1).unwrap_or_default();
    if quoted.is_empty() {
        return "the other branch".into();
    }
    let same = |a: &str, b: &str| {
        let plain = |url: &str| url.trim().replace('\\', "/").trim_end_matches('/').trim_end_matches(".git").to_owned();
        plain(a) == plain(b)
    };
    // Merging into a branch other than main, git adds " into <branch>".
    let url = first.split_once("' of ").map(|(_, url)| url.rsplit_once(" into ").map_or(url, |(url, _)| url));
    match url.and_then(|url| remotes.iter().find(|(_, known)| same(known, url))) {
        Some((remote, _)) => format!("{remote}/{quoted}"),
        None => quoted.to_owned(),
    }
}

/// The repository's remotes and their fetch urls.
fn remote_urls(root: &Path) -> Vec<(String, String)> {
    cli::git(root, &["config", "--get-regexp", r"^remote\..*\.url$"])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_owned(), url.to_owned()))
        })
        .collect()
}

/// Finish the stopped merge with git's own message, once nothing is left
/// to resolve; a stopped rebase goes on with its next commit. Returns the
/// new commit's short id.
pub fn finish_merge(root: &Path) -> Result<String> {
    if rebase_dir(&git_dir(root)?).is_some() {
        if let Err(error) = cli::git(root, &["rebase", "--continue"]) {
            if merge_state(root)?.is_some_and(|state| !state.conflicts.is_empty()) {
                bail!("The next commit conflicts too: resolve it, then finish again.");
            }
            return Err(error);
        }
    } else {
        cli::git(root, &["commit", "--no-edit", "--quiet"])?;
    }
    Ok(cli::git(root, &["rev-parse", "--short", "HEAD"])?.trim().to_owned())
}

/// Cancel the stopped merge or rebase: everything goes back to before the
/// pull.
pub fn abort_merge(root: &Path) -> Result<()> {
    if rebase_dir(&git_dir(root)?).is_some() {
        return cli::git(root, &["rebase", "--abort"]).map(drop);
    }
    cli::git(root, &["merge", "--abort"]).map(drop)
}

/// Mark `path` resolved (stage it as it is on disk).
pub fn mark_resolved(root: &Path, path: &str) -> Result<()> {
    cli::git(root, &["add", "--", path]).map(drop)
}

/// The commits the upstream has that the checked-out branch does not,
/// newest first (as last fetched).
pub fn incoming(root: &Path) -> Result<Vec<CommitInfo>> {
    if upstream(root).is_none() {
        return Ok(Vec::new());
    }
    log_lines(&cli::git(root, &["log", LOG_FORMAT, "HEAD..@{u}"])?)
}

/// What [`log_lines`] reads.
pub(crate) const LOG_FORMAT: &str = "--format=%H%x00%P%x00%an%x00%ae%x00%at%x00%s";

pub(crate) fn log_lines(text: &str) -> Result<Vec<CommitInfo>> {
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let id = fields.next()?.to_owned();
            let parents = fields.next()?.split_whitespace().map(str::to_owned).collect();
            let author = fields.next()?.to_owned();
            let email = fields.next()?.to_owned();
            let time = fields.next()?.parse().ok()?;
            let summary = fields.next().unwrap_or_default().to_owned();
            Some(CommitInfo { id, parents, author, email, time, summary })
        })
        .collect())
}

/// The commits that changed `path` (relative, with `/`), newest first,
/// following renames.
pub fn file_log(root: &Path, path: &str, limit: usize) -> Result<Vec<CommitInfo>> {
    let limit = format!("-{limit}");
    log_lines(&cli::git(root, &["log", LOG_FORMAT, &limit, "--follow", "--", path])?)
}

/// The commits that changed line `line` (1-based) of `path`, newest first.
pub fn line_log(root: &Path, path: &str, line: u32, limit: usize) -> Result<Vec<CommitInfo>> {
    let (limit, range) = (format!("-{limit}"), format!("-L{line},{line}:{path}"));
    log_lines(&cli::git(root, &["log", LOG_FORMAT, &limit, "-s", &range])?)
}

/// Commit `id`'s patch, as `git show` prints it.
pub fn commit_patch(root: &Path, id: &str) -> Result<String> {
    cli::git(root, &["show", "--format=", "--no-color", "--no-ext-diff", id])
}

/// What is staged, as a patch.
pub fn staged_patch(root: &Path) -> Result<String> {
    cli::git(root, &["diff", "--cached", "--no-color", "--no-ext-diff"])
}

/// The trailer a commit names the agents that helped make it with
/// ("Assisted-by: Tester"), as dove writes it when you commit files you
/// kept from a task.
pub const ASSISTED: &str = "Assisted-by";

/// The trailer a commit names the tasks its kept files came from with
/// ("Dove-Task: gutter debounce"), so blame and history link to them.
pub const TASK: &str = "Dove-Task";

/// `message` with an [`ASSISTED`] trailer per agent and a [`TASK`] trailer
/// per task (none twice), in one trailer block.
pub fn with_trailers(message: &str, agents: &[String], tasks: &[String]) -> String {
    let mut trailers: Vec<String> = Vec::new();
    for line in agents.iter().map(|agent| format!("{ASSISTED}: {agent}")).chain(tasks.iter().map(|task| format!("{TASK}: {}", task.replace('\n', " ")))) {
        if !trailers.contains(&line) {
            trailers.push(line);
        }
    }
    if trailers.is_empty() {
        return message.to_owned();
    }
    format!("{}\n\n{}\n", message.trim_end(), trailers.join("\n"))
}

/// The agents each of the commits `ids` names in its [`ASSISTED`]
/// trailers, by commit id (commits naming none are left out).
pub fn assisted(root: &Path, ids: &[String]) -> Result<std::collections::HashMap<String, Vec<String>>> {
    trailer_values(root, ids, ASSISTED)
}

/// The tasks each of the commits `ids` names in its [`TASK`] trailers, by
/// commit id (commits naming none are left out).
pub fn tasks(root: &Path, ids: &[String]) -> Result<std::collections::HashMap<String, Vec<String>>> {
    trailer_values(root, ids, TASK)
}

fn trailer_values(root: &Path, ids: &[String], key: &str) -> Result<std::collections::HashMap<String, Vec<String>>> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let format = format!("--format=%H%x00%(trailers:key={key},valueonly,separator=%x01)");
    let mut args = vec!["log", "--no-walk=unsorted", format.as_str()];
    args.extend(ids.iter().map(String::as_str));
    let text = cli::git(root, &args)?;
    Ok(text
        .lines()
        .filter_map(|line| {
            let (id, values) = line.split_once('\0')?;
            let values: Vec<String> = values.split('\x01').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect();
            (!values.is_empty()).then(|| (id.to_owned(), values))
        })
        .collect())
}

/// A local branch, as the Branches list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalBranch {
    pub name: String,
    pub current: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    /// Its commits are all in the trunk (and it is not the trunk).
    pub merged: bool,
    /// When its last commit was made (Unix seconds).
    pub time: i64,
}

/// A branch on a remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteBranch {
    /// "origin/main".
    pub name: String,
    /// Who made its last commit.
    pub author: String,
    pub time: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branches {
    /// The current branch first, then the most recently committed to.
    pub local: Vec<LocalBranch>,
    pub remote: Vec<RemoteBranch>,
}

/// Every local and remote-tracking branch.
pub fn branches(root: &Path) -> Result<Branches> {
    let text = cli::git(
        root,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track)%00%(committerdate:unix)%00%(authorname)",
            "refs/heads",
            "refs/remotes",
        ],
    )?;
    let trunk = stack::trunk(root)?;
    let merged: Vec<String> = match &trunk {
        Some(trunk) => cli::git(root, &["branch", "--format=%(refname:short)", "--merged", trunk])
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    Ok(parse_branches(&text, trunk.as_deref(), &merged))
}

/// `for-each-ref` lines (see [`branches`]) as branches.
fn parse_branches(text: &str, trunk: Option<&str>, merged: &[String]) -> Branches {
    let mut out = Branches::default();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\0').collect();
        let [refname, head, upstream, track, time, author] = fields[..] else {
            continue;
        };
        let time = time.parse().unwrap_or(0);
        if let Some(name) = refname.strip_prefix("refs/heads/") {
            let (ahead, behind) = track_counts(track);
            out.local.push(LocalBranch {
                name: name.to_owned(),
                current: head == "*",
                upstream: (!upstream.is_empty()).then(|| upstream.to_owned()),
                ahead,
                behind,
                merged: Some(name) != trunk && merged.iter().any(|merged| merged == name),
                time,
            });
        } else if let Some(name) = refname.strip_prefix("refs/remotes/") {
            // `origin/HEAD` only names another branch.
            if !name.ends_with("/HEAD") {
                out.remote.push(RemoteBranch { name: name.to_owned(), author: author.to_owned(), time });
            }
        }
    }
    out.local.sort_by(|a, b| b.current.cmp(&a.current).then(b.time.cmp(&a.time)));
    out.remote.sort_by_key(|branch| std::cmp::Reverse(branch.time));
    out
}

/// `%(upstream:track)` ("[ahead 2, behind 4]", "[gone]", "") as (ahead, behind).
fn track_counts(track: &str) -> (usize, usize) {
    let inner = track.trim().trim_start_matches('[').trim_end_matches(']');
    let mut counts = (0, 0);
    for part in inner.split(',') {
        let mut words = part.split_whitespace();
        match (words.next(), words.next().and_then(|n| n.parse().ok())) {
            (Some("ahead"), Some(n)) => counts.0 = n,
            (Some("behind"), Some(n)) => counts.1 = n,
            _ => {}
        }
    }
    counts
}

/// Switch to `branch`; a remote branch ("origin/x") is checked out as a
/// local branch that tracks it.
pub fn switch(root: &Path, branch: &str, remote: bool) -> Result<()> {
    if remote {
        let local = branch.split_once('/').map_or(branch, |(_, name)| name);
        return cli::git(root, &["switch", "--quiet", "--track", "-c", local, branch]).map(drop);
    }
    cli::git(root, &["switch", "--quiet", branch]).map(drop)
}

/// Make branch `name` from `start` (the checked-out commit when `None`)
/// and switch to it.
pub fn create_branch(root: &Path, name: &str, start: Option<&str>) -> Result<()> {
    let name = name.trim();
    if name.is_empty() {
        bail!("Give the branch a name.");
    }
    cli::git(root, &["check-ref-format", "--branch", name]).map_err(|_| anyhow!("“{name}” can't be a branch name."))?;
    let mut args = vec!["switch", "--quiet", "-c", name];
    args.extend(start);
    cli::git(root, &args).map(drop)
}

/// Delete local branch `name` (only when its work is merged somewhere).
pub fn delete_branch(root: &Path, name: &str) -> Result<()> {
    cli::git(root, &["branch", "--delete", "--quiet", name]).map(drop)
}

/// Check out commit `id` (detached).
pub fn check_out_commit(root: &Path, id: &str) -> Result<()> {
    cli::git(root, &["switch", "--quiet", "--detach", id]).map(drop)
}

/// Add a commit that undoes commit `id`.
pub fn revert(root: &Path, id: &str) -> Result<String> {
    cli::git(root, &["revert", "--no-edit", id])?;
    Ok(cli::git(root, &["rev-parse", "--short", "HEAD"])?.trim().to_owned())
}

/// Undo the last commit and keep what it changed, staged: `reset --soft`.
pub fn undo_last_commit(root: &Path) -> Result<()> {
    if cli::git(root, &["rev-parse", "--verify", "--quiet", "HEAD~1"]).is_err() {
        bail!("The first commit of a repository can't be undone this way.");
    }
    cli::git(root, &["reset", "--soft", "--quiet", "HEAD~1"]).map(drop)
}

/// The last commit's short id, if there is one.
pub fn head_short(root: &Path) -> Option<String> {
    cli::git(root, &["rev-parse", "--short", "HEAD"]).ok().map(|id| id.trim().to_owned())
}

/// Start a repository at `root`, on the branch new repositories start on
/// ([`crate::config::default_branch`]).
pub fn init(root: &Path) -> Result<()> {
    cli::git(root, &["init", "--quiet"])?;
    let branch = crate::config::default_branch();
    // `init -b` needs git 2.28; pointing the unborn HEAD works everywhere.
    cli::git(root, &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")]).map(drop)
}

/// Add `path` (relative, with `/`) to the root's `.gitignore`, on a line of
/// its own, unless a line already says exactly that.
pub fn ignore(root: &Path, path: &str) -> Result<()> {
    let file = root.join(".gitignore");
    let text = fs::read_to_string(&file).unwrap_or_default();
    let entry = format!("/{}", path.trim_start_matches('/'));
    fs::write(&file, ignored(&text, &entry)).with_context(|| format!("writing {}", file.display()))
}

fn ignored(text: &str, entry: &str) -> String {
    if text.lines().any(|line| line.trim() == entry) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(entry);
    out.push('\n');
    out
}

/// The repository's git directory.
pub fn git_dir(root: &Path) -> Result<PathBuf> {
    let text = cli::git(root, &["rev-parse", "--absolute-git-dir"])?;
    Ok(PathBuf::from(text.trim()))
}

/// When the repository last fetched, if it ever did.
pub fn last_fetch(root: &Path) -> Option<SystemTime> {
    fs::metadata(git_dir(root).ok()?.join("FETCH_HEAD")).ok()?.modified().ok()
}

/// The index lock another git program left, with when it was made: while it
/// is there git refuses to change the index.
pub fn index_lock(root: &Path) -> Option<(PathBuf, SystemTime)> {
    let lock = git_dir(root).ok()?.join("index.lock");
    let made = fs::metadata(&lock).ok()?.modified().ok()?;
    Some((lock, made))
}

/// Remove the index lock (only when no other git program is running).
pub fn remove_index_lock(root: &Path) -> Result<()> {
    let lock = git_dir(root)?.join("index.lock");
    fs::remove_file(&lock).with_context(|| format!("removing {}", lock.display()))
}

/// How many files the index tracks: what a first status has to look at.
pub fn tracked_files(root: &Path) -> usize {
    let Ok(dir) = git_dir(root) else { return 0 };
    let Ok(bytes) = fs::read(dir.join("index")) else { return 0 };
    // DIRC, version, then the entry count, big-endian.
    bytes.get(8..12).map_or(0, |count| u32::from_be_bytes([count[0], count[1], count[2], count[3]]) as usize)
}

/// One stretch of a file with conflict markers in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Region {
    /// Lines both sides agree on (0-based line numbers of the file).
    Clean(Range<usize>),
    /// A conflict: the lines between its markers. `lines` is the whole of
    /// it, markers included.
    Conflict { lines: Range<usize>, ours: Range<usize>, base: Option<Range<usize>>, theirs: Range<usize> },
}

/// The regions of `text`, a file git left with conflict markers (with or
/// without the merge base, as `merge.conflictStyle=diff3` writes it).
/// Unterminated markers count as clean text.
pub fn conflict_regions(text: &str) -> Vec<Region> {
    let lines: Vec<&str> = text.lines().collect();
    let mut regions = Vec::new();
    let mut clean_from = 0;
    let mut at = 0;
    while at < lines.len() {
        if !lines[at].starts_with("<<<<<<<") {
            at += 1;
            continue;
        }
        let start = at;
        let marker = |prefix: &str, from: usize| (from..lines.len()).find(|&line| lines[line].starts_with(prefix));
        let Some(end) = marker(">>>>>>>", start + 1) else { break };
        let Some(split) = (start + 1..end).find(|&line| lines[line] == "=======" || lines[line].starts_with("======= ")) else {
            at += 1;
            continue;
        };
        let base_marker = (start + 1..split).find(|&line| lines[line].starts_with("|||||||"));
        let ours = start + 1..base_marker.unwrap_or(split);
        let base = base_marker.map(|marker| marker + 1..split);
        if clean_from < start {
            regions.push(Region::Clean(clean_from..start));
        }
        regions.push(Region::Conflict { lines: start..end + 1, ours, base, theirs: split + 1..end });
        clean_from = end + 1;
        at = end + 1;
    }
    if clean_from < lines.len() {
        regions.push(Region::Clean(clean_from..lines.len()));
    }
    regions
}

/// `text` with conflict `index` (counting conflicts from 0) replaced by
/// `with`, a run of lines without their endings. The rest is kept byte for
/// byte, line endings included.
pub fn resolve_conflict(text: &str, index: usize, with: &[&str]) -> Option<String> {
    let regions = conflict_regions(text);
    let Region::Conflict { lines, .. } = regions.iter().filter(|region| matches!(region, Region::Conflict { .. })).nth(index)?.clone() else {
        return None;
    };
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len());
    for (number, line) in text.split_inclusive('\n').enumerate() {
        if number == lines.start {
            for kept in with {
                out.push_str(kept);
                out.push_str(ending);
            }
        }
        if !lines.contains(&number) {
            out.push_str(line);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-git-sync-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        cli::git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        cli::git(&dir, &["config", "user.name", "Dove Test"]).unwrap();
        cli::git(&dir, &["config", "user.email", "dove@example.com"]).unwrap();
        cli::git(&dir, &["config", "core.autocrlf", "false"]).unwrap();
        dir
    }

    /// Commits as the repository's configured user even when the
    /// environment sets `GIT_AUTHOR_*`, so authors in assertions are stable.
    fn commit(root: &Path, file: &str, text: &str) {
        fs::write(root.join(file), text).unwrap();
        cli::git(root, &["add", file]).unwrap();
        let name = cli::git(root, &["config", "user.name"]).unwrap();
        let email = cli::git(root, &["config", "user.email"]).unwrap();
        let author = format!("{} <{}>", name.trim(), email.trim());
        cli::git(root, &["commit", "-q", "--author", &author, "-m", &format!("{file}: {text}")]).unwrap();
    }

    #[test]
    fn push_counts_what_the_remote_lacks() {
        let root = scratch("count");
        assert_eq!(push_count(&root).unwrap(), 0, "no commit yet");
        commit(&root, "a.txt", "1");
        cli::git(&root, &["switch", "-q", "-c", "feat"]).unwrap();
        commit(&root, "a.txt", "2");
        commit(&root, "a.txt", "3");
        // No remote: the branch's own commits.
        assert_eq!(push_count(&root).unwrap(), 2);

        let remote = scratch("count-remote");
        cli::git(&remote, &["config", "receive.denyCurrentBranch", "ignore"]).unwrap();
        cli::git(&root, &["remote", "add", "origin", remote.to_str().unwrap()]).unwrap();
        // A remote, no upstream: everything no remote branch has.
        assert_eq!(push_count(&root).unwrap(), 3);
        push(&root).unwrap();
        assert_eq!(upstream(&root).as_deref(), Some("origin/feat"));
        assert_eq!(push_count(&root).unwrap(), 0);
        commit(&root, "a.txt", "4");
        assert_eq!(push_count(&root).unwrap(), 1);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&remote);
    }

    #[test]
    fn a_pull_that_conflicts_stops_and_can_be_finished() {
        let origin = scratch("pull-origin");
        commit(&origin, "g.rs", "a\nshared\nz\n");
        let clone = std::env::temp_dir().join(format!("dove-git-sync-pull-clone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&clone);
        cli::git(&origin, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]).unwrap();
        cli::git(&clone, &["config", "user.name", "Ana"]).unwrap();
        cli::git(&clone, &["config", "user.email", "ana@example.com"]).unwrap();
        cli::git(&clone, &["config", "core.autocrlf", "false"]).unwrap();
        // Both change the same line.
        commit(&origin, "g.rs", "a\ntheirs\nz\n");
        commit(&origin, "other.txt", "clean\n");
        commit(&clone, "g.rs", "a\nmine\nz\n");

        assert_eq!(pull(&clone, PullMode::Merge).unwrap(), Pulled::Conflicts(vec!["g.rs".into()]));
        let state = merge_state(&clone).unwrap().unwrap();
        assert_eq!(state.conflicts, ["g.rs"]);
        assert_eq!(state.conflicted, ["g.rs"]);
        assert_eq!(state.merged, [("other.txt".to_owned(), 'A')]);
        assert_eq!(state.theirs, "origin/main", "a pull names the remote it came from");
        assert_eq!(state.author, "Dove Test");

        let text = fs::read_to_string(clone.join("g.rs")).unwrap();
        let resolved = resolve_conflict(&text, 0, &["mine", "theirs"]).unwrap();
        assert_eq!(resolved, "a\nmine\ntheirs\nz\n");
        fs::write(clone.join("g.rs"), resolved).unwrap();
        mark_resolved(&clone, "g.rs").unwrap();
        let state = merge_state(&clone).unwrap().unwrap();
        assert!(state.conflicts.is_empty());
        assert_eq!(state.conflicted, ["g.rs"], "a resolved file still counts as one the merge stopped on");
        finish_merge(&clone).unwrap();
        assert_eq!(merge_state(&clone).unwrap(), None);
        assert_eq!(push_count(&clone).unwrap(), 2, "the commit and the merge");
        let _ = fs::remove_dir_all(&origin);
        let _ = fs::remove_dir_all(&clone);
    }

    #[test]
    fn a_rebase_pull_keeps_history_straight_and_its_conflicts_can_be_finished() {
        let origin = scratch("rebase-origin");
        commit(&origin, "g.rs", "a\nshared\nz\n");
        let clone = std::env::temp_dir().join(format!("dove-git-sync-rebase-clone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&clone);
        cli::git(&origin, &["clone", "-q", origin.to_str().unwrap(), clone.to_str().unwrap()]).unwrap();
        cli::git(&clone, &["config", "user.name", "Ana"]).unwrap();
        cli::git(&clone, &["config", "user.email", "ana@example.com"]).unwrap();
        cli::git(&clone, &["config", "core.autocrlf", "false"]).unwrap();
        commit(&origin, "other.txt", "clean\n");
        commit(&clone, "mine.txt", "mine\n");
        // A clean rebase: no merge commit, the remote's commit under mine.
        assert_eq!(pull(&clone, PullMode::Rebase).unwrap(), Pulled::Merged);
        let parents = cli::git(&clone, &["rev-list", "--parents", "-n", "1", "HEAD"]).unwrap();
        assert_eq!(parents.split_whitespace().count(), 2, "one parent: a straight line");
        assert_eq!(cli::git(&clone, &["log", "-1", "--format=%s", "HEAD~1"]).unwrap().trim(), "other.txt: clean");

        // Both change the same line: the rebase stops, and can be finished.
        commit(&origin, "g.rs", "a\ntheirs\nz\n");
        commit(&clone, "g.rs", "a\nmine\nz\n");
        assert_eq!(pull(&clone, PullMode::Rebase).unwrap(), Pulled::Conflicts(vec!["g.rs".into()]));
        let state = merge_state(&clone).unwrap().unwrap();
        assert!(state.rebase);
        assert_eq!(state.conflicts, ["g.rs"]);
        assert_eq!(state.theirs, "origin/main");
        fs::write(clone.join("g.rs"), "a\nmine\ntheirs\nz\n").unwrap();
        mark_resolved(&clone, "g.rs").unwrap();
        finish_merge(&clone).unwrap();
        assert_eq!(merge_state(&clone).unwrap(), None);
        assert_eq!(push_count(&clone).unwrap(), 2, "my two commits, no merge commit");

        // Cancelling puts the branch back.
        commit(&origin, "g.rs", "a\nagain theirs\nz\n");
        commit(&clone, "g.rs", "a\nagain mine\nz\n");
        let before = cli::git(&clone, &["rev-parse", "HEAD"]).unwrap();
        assert!(matches!(pull(&clone, PullMode::Rebase).unwrap(), Pulled::Conflicts(_)));
        abort_merge(&clone).unwrap();
        assert_eq!(merge_state(&clone).unwrap(), None);
        assert_eq!(cli::git(&clone, &["rev-parse", "HEAD"]).unwrap(), before);
        let _ = fs::remove_dir_all(&origin);
        let _ = fs::remove_dir_all(&clone);
    }

    #[test]
    fn commits_name_the_agents_that_helped_and_files_keep_their_history() {
        let root = scratch("assisted");
        commit(&root, "a.txt", "1");
        fs::write(root.join("a.txt"), "2").unwrap();
        cli::git(&root, &["add", "a.txt"]).unwrap();
        let message = with_trailers("Make it two", &["Tester".into(), "Worker".into(), "Tester".into()], &["gutter debounce".into()]);
        assert_eq!(message, "Make it two\n\nAssisted-by: Tester\nAssisted-by: Worker\nDove-Task: gutter debounce\n");
        cli::git(&root, &["commit", "-q", "-m", &message]).unwrap();
        commit(&root, "b.txt", "1");
        assert_eq!(line_log(&root, "a.txt", 1, 10).unwrap().iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["Make it two", "a.txt: 1"]);
        let log = file_log(&root, "a.txt", 10).unwrap();
        assert_eq!(log.iter().map(|c| c.summary.as_str()).collect::<Vec<_>>(), ["Make it two", "a.txt: 1"]);
        let ids: Vec<String> = log.iter().map(|c| c.id.clone()).collect();
        let helped = assisted(&root, &ids).unwrap();
        assert_eq!(helped.len(), 1);
        assert_eq!(helped[&ids[0]], ["Tester", "Worker"]);
        assert_eq!(tasks(&root, &ids).unwrap()[&ids[0]], ["gutter debounce"]);
        assert_eq!(with_trailers("Alone", &[], &[]), "Alone");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undoing_the_last_commit_keeps_its_changes_staged() {
        let root = scratch("undo");
        commit(&root, "a.txt", "1");
        assert!(undo_last_commit(&root).is_err(), "nothing before the first commit");
        commit(&root, "a.txt", "2");
        undo_last_commit(&root).unwrap();
        assert_eq!(cli::git(&root, &["diff", "--cached", "--name-only"]).unwrap().trim(), "a.txt");
        assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), "2");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn branches_read_their_tracking_and_merged_state() {
        let text = "refs/heads/feat\0*\0origin/feat\0[ahead 2]\x00300\0you\n\
                    refs/heads/main\0 \0origin/main\0[behind 4]\x00200\0you\n\
                    refs/heads/fix/ci\0 \0\0\x00100\0you\n\
                    refs/remotes/origin/HEAD\0 \0\0\x00200\0Ana\n\
                    refs/remotes/origin/ana/blog\0 \0\0\x00250\0Ana\n";
        let branches = parse_branches(text, Some("main"), &["main".into(), "fix/ci".into()]);
        let local: Vec<_> = branches.local.iter().map(|b| (b.name.as_str(), b.current, b.ahead, b.behind, b.merged)).collect();
        assert_eq!(local, [("feat", true, 2, 0, false), ("main", false, 0, 4, false), ("fix/ci", false, 0, 0, true)]);
        assert_eq!(branches.remote, [RemoteBranch { name: "origin/ana/blog".into(), author: "Ana".into(), time: 250 }]);
        assert_eq!(track_counts("[ahead 1, behind 3]"), (1, 3));
        assert_eq!(track_counts("[gone]"), (0, 0));
    }

    #[test]
    fn conflict_markers_split_into_regions() {
        let text = "a\n<<<<<<< HEAD\nmine\n=======\ntheirs\nmore\n>>>>>>> origin/main\nb\n<<<<<<< HEAD\nx\n||||||| base\nw\n=======\ny\n>>>>>>> origin/main\n";
        assert_eq!(
            conflict_regions(text),
            [
                Region::Clean(0..1),
                Region::Conflict { lines: 1..7, ours: 2..3, base: None, theirs: 4..6 },
                Region::Clean(7..8),
                Region::Conflict { lines: 8..15, ours: 9..10, base: Some(11..12), theirs: 13..14 },
            ]
        );
        assert_eq!(resolve_conflict(text, 1, &["y"]).unwrap(), "a\n<<<<<<< HEAD\nmine\n=======\ntheirs\nmore\n>>>>>>> origin/main\nb\ny\n");
        assert_eq!(resolve_conflict(text, 2, &["y"]), None);
        assert_eq!(conflict_regions("<<<<<<< HEAD\nnever closed\n"), [Region::Clean(0..2)]);
    }

    #[test]
    fn ignoring_adds_one_line_once() {
        assert_eq!(ignored("", "/Cargo.lock"), "/Cargo.lock\n");
        assert_eq!(ignored("/target", "/Cargo.lock"), "/target\n/Cargo.lock\n");
        assert_eq!(ignored("/Cargo.lock\n", "/Cargo.lock"), "/Cargo.lock\n");
        let remotes = [("origin".to_owned(), "git@github.com:x/y.git".to_owned())];
        assert_eq!(merged_name("Merge branch 'main' of github.com:x/y\n", &remotes), "main");
        assert_eq!(merged_name("Merge branch 'main' of git@github.com:x/y\n", &remotes), "origin/main");
        assert_eq!(merged_name("Merge remote-tracking branch 'origin/main'", &remotes), "origin/main");
        assert_eq!(merged_name("Merge branch 'feat/x' of git@github.com:x/y into feat/x\n", &remotes), "origin/feat/x");
        assert_eq!(name_status("M\0a.rs\0R100\0old.rs\0new.rs\0"), [("a.rs".to_owned(), 'M'), ("new.rs".to_owned(), 'R')]);
    }
}
