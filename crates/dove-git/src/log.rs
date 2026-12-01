//! The commit log for the graph: commits in topological order with their
//! parents, and the branches and tags that point at them.

use std::{collections::HashMap, path::Path};

use anyhow::Result;
use git2::{BranchType, Oid, Repository, Sort};

use crate::open;

/// One commit of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    /// The full hex id.
    pub id: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    /// Author time, seconds since the Unix epoch.
    pub time: i64,
    pub summary: String,
}

impl CommitInfo {
    pub fn short_id(&self) -> &str {
        &self.id[..self.id.len().min(7)]
    }
}

/// What a ref is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefKind {
    /// A local branch.
    Branch,
    /// A remote-tracking branch (`origin/main`).
    Remote,
    Tag,
}

/// A branch or tag pointing at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefLabel {
    /// The short name (`main`, `origin/main`, `v0.4.0`).
    pub name: String,
    pub kind: RefKind,
    /// It is the checked-out branch.
    pub head: bool,
}

/// The refs of a repository and where HEAD is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefMap {
    /// Labels by commit id, branches first.
    pub by_commit: HashMap<String, Vec<RefLabel>>,
    /// HEAD's commit (None on an unborn branch).
    pub head: Option<String>,
    /// The checked-out branch (None when detached).
    pub head_branch: Option<String>,
}

/// Which commits the log walks from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogScope {
    /// HEAD and every branch, remote branch and tag.
    All,
    /// These revisions only (branch names, `HEAD` or ids); ones that do not
    /// resolve are skipped.
    Revisions(Vec<String>),
}

/// A page of the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Log {
    pub commits: Vec<CommitInfo>,
    pub refs: RefMap,
    /// More commits exist past `limit`.
    pub truncated: bool,
    /// The configured `user.email`, to show the user's commits as "you".
    pub me: Option<String>,
}

/// Every branch and tag by the commit it points at.
pub fn read_refs(root: &Path) -> Result<RefMap> {
    let repo = open(root)?;
    refs_of(&repo)
}

fn refs_of(repo: &Repository) -> Result<RefMap> {
    let mut map = RefMap::default();
    if let Ok(head) = repo.head() {
        map.head = head.target().map(|oid| oid.to_string());
        if head.is_branch() {
            map.head_branch = head.shorthand().ok().map(str::to_owned);
        }
    }
    for branch_type in [BranchType::Local, BranchType::Remote] {
        for branch in repo.branches(Some(branch_type))? {
            let (branch, _) = branch?;
            let reference = branch.get();
            // `origin/HEAD` names another remote branch.
            if matches!(reference.symbolic_target(), Ok(Some(_))) {
                continue;
            }
            let (Some(name), Ok(commit)) = (branch.name().ok().flatten(), reference.peel_to_commit()) else {
                continue;
            };
            if branch_type == BranchType::Remote && name.ends_with("/HEAD") {
                continue;
            }
            let kind = if branch_type == BranchType::Local { RefKind::Branch } else { RefKind::Remote };
            let head = kind == RefKind::Branch && map.head_branch.as_deref() == Some(name);
            map.by_commit.entry(commit.id().to_string()).or_default().push(RefLabel {
                name: name.to_owned(),
                kind,
                head,
            });
        }
    }
    repo.tag_foreach(|oid, name| {
        let name = String::from_utf8_lossy(name);
        let short = name.trim_start_matches("refs/tags/").to_owned();
        if let Ok(object) = repo.find_object(oid, None)
            && let Ok(commit) = object.peel_to_commit()
        {
            map.by_commit.entry(commit.id().to_string()).or_default().push(RefLabel {
                name: short,
                kind: RefKind::Tag,
                head: false,
            });
        }
        true
    })?;
    for labels in map.by_commit.values_mut() {
        labels.sort_by(|a, b| b.head.cmp(&a.head).then(a.kind.cmp(&b.kind)).then(a.name.cmp(&b.name)));
    }
    Ok(map)
}

/// A cheap fingerprint of HEAD and every ref, to notice the history moved
/// (a commit, a checkout, a fetch) without reading the log again.
pub fn refs_fingerprint(root: &Path) -> Result<String> {
    let repo = open(root)?;
    let mut parts: Vec<String> = Vec::new();
    if let Ok(head) = repo.head() {
        parts.push(format!("HEAD {:?} {:?}", head.shorthand(), head.target()));
    }
    for reference in repo.references()? {
        let reference = reference?;
        parts.push(format!("{:?} {:?}", reference.name(), reference.target()));
    }
    parts.sort();
    Ok(parts.join("\n"))
}

/// Up to `limit` commits reachable from `scope`, children before parents
/// (newest first among unrelated ones).
pub fn read_log(root: &Path, scope: &LogScope, limit: usize) -> Result<Log> {
    let repo = open(root)?;
    let refs = refs_of(&repo)?;
    let mut walk = repo.revwalk()?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
    match scope {
        LogScope::All => {
            if repo.head().is_ok() {
                walk.push_head()?;
            }
            walk.push_glob("refs/heads")?;
            walk.push_glob("refs/remotes")?;
            walk.push_glob("refs/tags")?;
        }
        LogScope::Revisions(revisions) => {
            for revision in revisions {
                if let Ok(object) = repo.revparse_single(revision)
                    && let Ok(commit) = object.peel_to_commit()
                {
                    walk.push(commit.id())?;
                }
            }
        }
    }

    let mut commits = Vec::with_capacity(limit.min(4096));
    let mut truncated = false;
    for oid in walk {
        let oid = oid?;
        if commits.len() == limit {
            truncated = true;
            break;
        }
        let commit = repo.find_commit(oid)?;
        let author = commit.author();
        commits.push(CommitInfo {
            id: oid.to_string(),
            parents: commit.parent_ids().map(|parent| parent.to_string()).collect(),
            author: author.name().unwrap_or("").to_owned(),
            email: author.email().unwrap_or("").to_owned(),
            time: author.when().seconds(),
            summary: commit.summary().ok().flatten().unwrap_or("").to_owned(),
        });
    }
    let me = repo.config().ok().and_then(|config| config.get_string("user.email").ok());
    Ok(Log {
        commits,
        refs,
        truncated,
        me,
    })
}

/// The ids along `revision`'s first-parent line, newest first, up to `limit`.
pub fn first_parent_chain(root: &Path, revision: &str, limit: usize) -> Result<Vec<String>> {
    let repo = open(root)?;
    let mut chain = Vec::new();
    let mut commit = repo.revparse_single(revision)?.peel_to_commit()?;
    loop {
        chain.push(commit.id().to_string());
        if chain.len() >= limit {
            break;
        }
        match commit.parent(0) {
            Ok(parent) => commit = parent,
            Err(_) => break,
        }
    }
    Ok(chain)
}

/// A commit's full message, committer and dates, for its details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitDetail {
    pub id: String,
    pub parents: Vec<String>,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub committer: String,
    pub commit_time: i64,
    pub message: String,
}

pub fn commit_detail(root: &Path, id: &str) -> Result<CommitDetail> {
    let repo = open(root)?;
    let commit = repo.find_commit(Oid::from_str(id)?)?;
    let author = commit.author();
    let committer = commit.committer();
    Ok(CommitDetail {
        id: commit.id().to_string(),
        parents: commit.parent_ids().map(|parent| parent.to_string()).collect(),
        author: author.name().unwrap_or("").to_owned(),
        email: author.email().unwrap_or("").to_owned(),
        time: author.when().seconds(),
        committer: committer.name().unwrap_or("").to_owned(),
        commit_time: committer.when().seconds(),
        message: commit.message().unwrap_or("").trim_end().to_owned(),
    })
}
