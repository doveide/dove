//! Stacked branches: the chain of local branches the checked-out branch
//! builds on (and those built on it), down to where they leave the trunk;
//! restacking them onto the trunk and submitting them as pull requests.
//!
//! Detection reads the graph with libgit2. Everything that changes the
//! repository runs the git CLI (and `gh` for pull requests), so it behaves
//! exactly as it would from a terminal: hooks, autostash, `--update-refs`.

use std::{collections::HashMap, path::Path};

use anyhow::{Context as _, Result, anyhow};
use git2::{BranchType, Oid, Repository, RepositoryState};
use serde::Deserialize;

use crate::{cli, open};

/// Branch names tried for the trunk when `origin/HEAD` names none.
const TRUNK_NAMES: [&str; 4] = ["main", "master", "trunk", "develop"];

/// One branch of a stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackBranch {
    pub name: String,
    /// The tip's full id.
    pub tip: String,
    /// The branch it builds on: the next one down, or the trunk.
    pub parent: String,
    /// Commits on this branch past its parent.
    pub commits: usize,
    /// The upstream (`origin/feat/x`) and how far the branch is ahead and
    /// behind it.
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

/// The checked-out branch's stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stack {
    /// The trunk's branch name (`main`).
    pub trunk: String,
    /// What a restack rebases onto: the trunk, or its upstream when that is
    /// ahead of it (`origin/main` after a fetch).
    pub onto: String,
    /// Where the bottom branch left the trunk.
    pub base: String,
    /// Bottom first.
    pub branches: Vec<StackBranch>,
    /// The checked-out branch's index in `branches`.
    pub current: usize,
    /// Commits `onto` gained since `base`.
    pub trunk_ahead: usize,
    /// The remote branches are pushed to.
    pub remote: Option<String>,
}

impl Stack {
    pub fn current_branch(&self) -> &StackBranch {
        &self.branches[self.current]
    }

    pub fn top(&self) -> &StackBranch {
        self.branches.last().expect("a stack has a branch")
    }
}

/// The trunk branch: what `origin/HEAD` names, else the first of
/// main/master/trunk/develop that exists locally (or as `origin/<name>`).
pub fn trunk(root: &Path) -> Result<Option<String>> {
    let repo = open(root)?;
    Ok(trunk_of(&repo))
}

fn trunk_of(repo: &Repository) -> Option<String> {
    if let Ok(reference) = repo.find_reference("refs/remotes/origin/HEAD")
        && let Ok(Some(target)) = reference.symbolic_target()
        && let Some(name) = target.strip_prefix("refs/remotes/origin/")
    {
        return Some(name.to_owned());
    }
    TRUNK_NAMES
        .iter()
        .find(|name| {
            repo.find_branch(name, BranchType::Local).is_ok()
                || repo.find_branch(&format!("origin/{name}"), BranchType::Remote).is_ok()
        })
        .map(|name| (*name).to_owned())
}

/// The stack of the checked-out branch, or None when HEAD is detached, on the
/// trunk, or there is no trunk to build on.
pub fn detect(root: &Path) -> Result<Option<Stack>> {
    let repo = open(root)?;
    let Ok(head) = repo.head() else {
        return Ok(None);
    };
    if !head.is_branch() {
        return Ok(None);
    }
    let (Some(head_name), Some(head_oid)) = (head.shorthand().ok().map(str::to_owned), head.target()) else {
        return Ok(None);
    };
    let Some(trunk) = trunk_of(&repo) else {
        return Ok(None);
    };
    if head_name == trunk {
        return Ok(None);
    }
    let local_trunk = repo
        .find_branch(&trunk, BranchType::Local)
        .ok()
        .and_then(|branch| branch.get().target());
    let remote_trunk = repo
        .find_branch(&format!("origin/{trunk}"), BranchType::Remote)
        .ok()
        .and_then(|branch| branch.get().target());
    // Rebase onto the upstream when the local trunk only lags behind it.
    let (onto, onto_oid) = match (local_trunk, remote_trunk) {
        (Some(local), Some(remote)) if remote != local && repo.graph_descendant_of(remote, local)? => {
            (format!("origin/{trunk}"), remote)
        }
        (Some(local), _) => (trunk.clone(), local),
        (None, Some(remote)) => (format!("origin/{trunk}"), remote),
        (None, None) => return Ok(None),
    };
    let trunk_oid = local_trunk.unwrap_or(onto_oid);
    let Ok(base) = repo.merge_base(head_oid, trunk_oid) else {
        return Ok(None);
    };
    if base == head_oid {
        // The branch has nothing of its own on the trunk.
        return Ok(None);
    }

    // Local branches past the base on HEAD's line: below it (ancestors of
    // HEAD) and above it (descendants of HEAD).
    let mut below: Vec<(String, Oid, usize)> = Vec::new();
    let mut above: Vec<(String, Oid, usize)> = Vec::new();
    for branch in repo.branches(Some(BranchType::Local))? {
        let (branch, _) = branch?;
        let Some(name) = branch.name().ok().flatten().map(str::to_owned) else {
            continue;
        };
        if name == trunk || name == head_name {
            continue;
        }
        let Some(tip) = branch.get().target() else {
            continue;
        };
        if tip == base || !repo.graph_descendant_of(tip, base)? {
            continue;
        }
        if tip != head_oid && repo.graph_descendant_of(head_oid, tip)? {
            let (depth, _) = repo.graph_ahead_behind(tip, base)?;
            below.push((name, tip, depth));
        } else if tip == head_oid || repo.graph_descendant_of(tip, head_oid)? {
            let (depth, _) = repo.graph_ahead_behind(tip, head_oid)?;
            above.push((name, tip, depth));
        }
    }
    below.sort_by(|a, b| a.2.cmp(&b.2).then(a.0.cmp(&b.0)));
    above.sort_by(|a, b| a.2.cmp(&b.2).then(a.0.cmp(&b.0)));
    // Above HEAD the stack goes on only while each branch builds on the
    // last: a fork (two branches on the same one) ends it.
    let mut chain: Vec<(String, Oid)> = Vec::new();
    for (name, tip, _) in above {
        let builds_on_last = match chain.last() {
            None => true,
            Some((_, last)) => tip == *last || repo.graph_descendant_of(tip, *last)?,
        };
        if builds_on_last {
            chain.push((name, tip));
        } else {
            break;
        }
    }

    let mut order: Vec<(String, Oid)> = below.into_iter().map(|(name, tip, _)| (name, tip)).collect();
    let current = order.len();
    order.push((head_name, head_oid));
    order.extend(chain);

    let mut branches = Vec::with_capacity(order.len());
    let mut parent_name = trunk.clone();
    let mut parent_tip = base;
    for (name, tip) in order {
        let (commits, _) = repo.graph_ahead_behind(tip, parent_tip)?;
        let (upstream, ahead, behind) = match repo.find_branch(&name, BranchType::Local).and_then(|b| b.upstream()) {
            Ok(upstream) => {
                let upstream_name = upstream.name().ok().flatten().map(str::to_owned);
                let (ahead, behind) = match upstream.get().target() {
                    Some(remote) => repo.graph_ahead_behind(tip, remote)?,
                    None => (0, 0),
                };
                (upstream_name, ahead, behind)
            }
            Err(_) => (None, 0, 0),
        };
        branches.push(StackBranch {
            name: name.clone(),
            tip: tip.to_string(),
            parent: parent_name.clone(),
            commits,
            upstream,
            ahead,
            behind,
        });
        parent_name = name;
        parent_tip = tip;
    }
    let (trunk_ahead, _) = repo.graph_ahead_behind(onto_oid, base)?;
    let remote = branches
        .iter()
        .find_map(|branch| branch.upstream.as_deref().and_then(|upstream| upstream.split_once('/')))
        .map(|(remote, _)| remote.to_owned())
        .or_else(|| {
            let remotes = repo.remotes().ok()?;
            let names: Vec<&str> = remotes.iter().filter_map(|name| name.ok().flatten()).collect();
            names
                .iter()
                .find(|name| **name == "origin")
                .or(names.first())
                .map(|name| (*name).to_owned())
        });
    Ok(Some(Stack {
        trunk,
        onto,
        base: base.to_string(),
        branches,
        current,
        trunk_ahead,
        remote,
    }))
}

/// Whether a rebase stopped part way (on a conflict) and waits for
/// `--continue` or `--abort`.
pub fn rebase_in_progress(root: &Path) -> bool {
    open(root).is_ok_and(|repo| {
        matches!(
            repo.state(),
            RepositoryState::Rebase
                | RepositoryState::RebaseInteractive
                | RepositoryState::RebaseMerge
                | RepositoryState::ApplyMailboxOrRebase
        )
    })
}

/// Rebase the whole stack onto `stack.onto`, moving every branch, and go back
/// to the branch that was checked out. Uncommitted changes are stashed and
/// restored around it. Returns a summary for a notice.
pub fn restack(root: &Path, stack: &Stack) -> Result<String> {
    if rebase_in_progress(root) {
        return Err(anyhow!("a rebase is already in progress; continue or abort it first"));
    }
    let original = stack.current_branch().name.clone();
    let top = stack.top().name.clone();
    // `--update-refs` (git 2.38) moves the branches inside the range along,
    // all but a branch checked out when the rebase starts: so it starts from
    // the top branch.
    let update_refs = cli::git_version(root).is_some_and(|version| version >= (2, 38));
    let result = if update_refs {
        if top != original {
            cli::git(root, &["checkout", "--quiet", &top])
                .context("switching to the top of the stack (commit or stash conflicting changes first)")?;
        }
        cli::git(
            root,
            &["rebase", "--autostash", "--update-refs", "--onto", &stack.onto, &stack.base],
        )
        .map(|_| ())
    } else {
        // One branch at a time, each onto the new tip of the one below.
        let mut result = Ok(());
        let mut old_parent = stack.base.clone();
        let mut new_parent = stack.onto.clone();
        for branch in &stack.branches {
            result = cli::git(
                root,
                &["rebase", "--autostash", "--onto", &new_parent, &old_parent, &branch.name],
            )
            .map(|_| ());
            if result.is_err() {
                break;
            }
            old_parent = branch.tip.clone();
            new_parent = branch.name.clone();
        }
        result
    };
    if let Err(err) = result {
        if rebase_in_progress(root) {
            return Err(anyhow!(
                "the rebase stopped on a conflict; resolve it, then continue or abort the rebase\n{err:#}"
            ));
        }
        return Err(err);
    }
    if top != original {
        cli::git(root, &["checkout", "--quiet", &original])?;
    }
    let count = stack.branches.len();
    Ok(format!(
        "Restacked {count} branch{} on {}",
        if count == 1 { "" } else { "es" },
        stack.onto
    ))
}

/// Continue a rebase that stopped on a conflict, once it is resolved.
pub fn continue_rebase(root: &Path) -> Result<()> {
    cli::git(root, &["rebase", "--continue"]).map(|_| ())
}

/// Give up a rebase in progress, putting every branch back as it was.
pub fn abort_rebase(root: &Path) -> Result<()> {
    cli::git(root, &["rebase", "--abort"]).map(|_| ())
}

/// Check out `branch`.
pub fn checkout(root: &Path, branch: &str) -> Result<()> {
    cli::git(root, &["checkout", "--quiet", branch]).map(|_| ())
}

/// Fetch every remote, pruning deleted branches.
pub fn fetch(root: &Path) -> Result<()> {
    cli::git_within(root, &["fetch", "--all", "--prune", "--quiet"], cli::NETWORK_LIMIT).map(|_| ())
}

/// A pull request's state, as the stack shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Draft,
    InReview,
    ChecksRunning,
    ChecksFailed,
    ChangesRequested,
    Approved,
    Merged,
    Closed,
}

impl PrState {
    pub fn label(self) -> &'static str {
        match self {
            PrState::Draft => "draft",
            PrState::InReview => "in review",
            PrState::ChecksRunning => "checks running",
            PrState::ChecksFailed => "checks failed",
            PrState::ChangesRequested => "changes requested",
            PrState::Approved => "approved",
            PrState::Merged => "merged",
            PrState::Closed => "closed",
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, PrState::Merged | PrState::Closed)
    }
}

/// A branch's pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    pub number: u64,
    pub state: PrState,
    pub base: String,
    pub url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPr {
    number: u64,
    head_ref_name: String,
    base_ref_name: String,
    state: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    review_decision: Option<String>,
    #[serde(default)]
    status_check_rollup: Option<Vec<GhCheck>>,
    #[serde(default)]
    url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhCheck {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    /// Commit statuses (as opposed to check runs) report a state.
    #[serde(default)]
    state: Option<String>,
}

/// Whether the GitHub CLI is installed and signed in.
pub fn gh_available(root: &Path) -> bool {
    cli::gh(root, &["auth", "status"]).is_ok()
}

/// The pull requests of `branches` (open ones over closed), by branch name.
pub fn pull_requests(root: &Path, branches: &[String]) -> Result<HashMap<String, PullRequest>> {
    let text = cli::gh(
        root,
        &[
            "pr",
            "list",
            "--state",
            "all",
            "--limit",
            "200",
            "--json",
            "number,headRefName,baseRefName,state,isDraft,reviewDecision,statusCheckRollup,url",
        ],
    )?;
    parse_pull_requests(&text, branches)
}

fn parse_pull_requests(text: &str, branches: &[String]) -> Result<HashMap<String, PullRequest>> {
    let list: Vec<GhPr> = serde_json::from_str(text).context("reading gh's pull requests")?;
    let mut map: HashMap<String, PullRequest> = HashMap::new();
    for pr in list {
        if !branches.contains(&pr.head_ref_name) {
            continue;
        }
        let state = pr_state(&pr);
        let replace = match map.get(&pr.head_ref_name) {
            None => true,
            // An open one wins; among equals, the newest.
            Some(existing) => {
                (state.is_open() && !existing.state.is_open())
                    || (state.is_open() == existing.state.is_open() && pr.number > existing.number)
            }
        };
        if replace {
            map.insert(
                pr.head_ref_name.clone(),
                PullRequest {
                    number: pr.number,
                    state,
                    base: pr.base_ref_name.clone(),
                    url: pr.url.clone(),
                },
            );
        }
    }
    Ok(map)
}

fn pr_state(pr: &GhPr) -> PrState {
    match pr.state.as_str() {
        "MERGED" => return PrState::Merged,
        "CLOSED" => return PrState::Closed,
        _ => {}
    }
    if pr.is_draft {
        return PrState::Draft;
    }
    let checks = pr.status_check_rollup.as_deref().unwrap_or_default();
    let failed = checks.iter().any(|check| {
        matches!(
            check.conclusion.as_deref().or(check.state.as_deref()),
            Some("FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE")
        )
    });
    if failed {
        return PrState::ChecksFailed;
    }
    let running = checks.iter().any(|check| {
        matches!(
            check.status.as_deref(),
            Some("QUEUED" | "IN_PROGRESS" | "PENDING" | "WAITING" | "REQUESTED")
        ) || matches!(check.state.as_deref(), Some("PENDING" | "EXPECTED"))
    });
    if running {
        return PrState::ChecksRunning;
    }
    match pr.review_decision.as_deref() {
        Some("APPROVED") => PrState::Approved,
        Some("CHANGES_REQUESTED") => PrState::ChangesRequested,
        _ => PrState::InReview,
    }
}

/// What submitting would do to one branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmitStep {
    pub branch: String,
    pub parent: String,
    /// The push replaces commits on the remote (after a restack or amend).
    pub force: bool,
    /// The branch needs pushing at all.
    pub push: bool,
    /// A pull request is opened for it.
    pub create: bool,
    /// Its open pull request's base is moved to `parent`.
    pub retarget: Option<u64>,
}

/// The pushes and pull requests submitting `stack` takes, bottom first.
pub fn submit_plan(stack: &Stack, prs: &HashMap<String, PullRequest>) -> Vec<SubmitStep> {
    stack
        .branches
        .iter()
        .map(|branch| {
            let open = prs.get(&branch.name).filter(|pr| pr.state.is_open());
            SubmitStep {
                branch: branch.name.clone(),
                parent: branch.parent.clone(),
                force: branch.upstream.is_some() && branch.behind > 0,
                push: branch.upstream.is_none() || branch.ahead > 0 || branch.behind > 0,
                create: open.is_none(),
                retarget: open.filter(|pr| pr.base != branch.parent).map(|pr| pr.number),
            }
        })
        .collect()
}

/// Push every branch of the stack and open (or retarget) a pull request per
/// branch, each based on the branch below it. Rewritten branches are pushed
/// with `--force-with-lease`, so nothing pushed by someone else is lost.
pub fn submit(root: &Path, stack: &Stack, prs: &HashMap<String, PullRequest>) -> Result<String> {
    let remote = stack
        .remote
        .clone()
        .ok_or_else(|| anyhow!("this repository has no remote to push to"))?;
    let plan = submit_plan(stack, prs);
    let mut created = 0;
    for step in &plan {
        if step.push {
            let mut args = vec!["push", "--quiet", "--set-upstream"];
            if step.force {
                args.push("--force-with-lease");
            }
            args.push(&remote);
            args.push(&step.branch);
            cli::git(root, &args)?;
        }
        if step.create {
            cli::gh(
                root,
                &["pr", "create", "--head", &step.branch, "--base", &step.parent, "--fill"],
            )?;
            created += 1;
        } else if let Some(number) = step.retarget {
            cli::gh(root, &["pr", "edit", &number.to_string(), "--base", &step.parent])?;
        }
    }
    Ok(match created {
        0 => "Pushed the stack".to_string(),
        1 => "Pushed the stack and opened 1 pull request".to_string(),
        n => format!("Pushed the stack and opened {n} pull requests"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dove-git-stack-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        cli::git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        cli::git(&dir, &["config", "user.name", "Dove Test"]).unwrap();
        cli::git(&dir, &["config", "user.email", "dove@example.com"]).unwrap();
        cli::git(&dir, &["config", "core.autocrlf", "false"]).unwrap();
        dir
    }

    fn commit(root: &Path, file: &str, text: &str) {
        fs::write(root.join(file), text).unwrap();
        cli::git(root, &["add", file]).unwrap();
        cli::git(root, &["commit", "-q", "-m", &format!("{file}: {text}")]).unwrap();
    }

    fn names(stack: &Stack) -> Vec<&str> {
        stack.branches.iter().map(|branch| branch.name.as_str()).collect()
    }

    #[test]
    fn detects_a_stack_and_restacks_it() {
        let root = scratch("detect");
        commit(&root, "base.txt", "1");
        cli::git(&root, &["checkout", "-q", "-b", "feat/142-batch"]).unwrap();
        commit(&root, "batch.txt", "1");
        cli::git(&root, &["checkout", "-q", "-b", "feat/143-frame-graph"]).unwrap();
        commit(&root, "graph.txt", "1");
        commit(&root, "graph.txt", "2");
        cli::git(&root, &["checkout", "-q", "-b", "feat/144-bench"]).unwrap();
        commit(&root, "bench.txt", "1");
        // A branch off main elsewhere is not part of the stack.
        cli::git(&root, &["branch", "fix/138-no-rows", "main"]).unwrap();

        // From the top of the stack.
        let stack = detect(&root).unwrap().unwrap();
        assert_eq!(stack.trunk, "main");
        assert_eq!(names(&stack), ["feat/142-batch", "feat/143-frame-graph", "feat/144-bench"]);
        assert_eq!(stack.current, 2);
        assert_eq!(stack.branches[1].commits, 2);
        assert_eq!(stack.branches[1].parent, "feat/142-batch");
        assert_eq!(stack.branches[0].parent, "main");
        assert_eq!(stack.trunk_ahead, 0);

        // From the middle, branches above still count.
        cli::git(&root, &["checkout", "-q", "feat/143-frame-graph"]).unwrap();
        let stack = detect(&root).unwrap().unwrap();
        assert_eq!(names(&stack), ["feat/142-batch", "feat/143-frame-graph", "feat/144-bench"]);
        assert_eq!(stack.current, 1);

        // On the trunk there is no stack.
        cli::git(&root, &["checkout", "-q", "main"]).unwrap();
        assert_eq!(detect(&root).unwrap(), None);

        // main moves on; the stack notices and restacks onto it.
        commit(&root, "main.txt", "1");
        commit(&root, "main.txt", "2");
        cli::git(&root, &["checkout", "-q", "feat/143-frame-graph"]).unwrap();
        let stack = detect(&root).unwrap().unwrap();
        assert_eq!(stack.trunk_ahead, 2);
        restack(&root, &stack).unwrap();
        let stack = detect(&root).unwrap().unwrap();
        assert_eq!(stack.trunk_ahead, 0);
        assert_eq!(names(&stack), ["feat/142-batch", "feat/143-frame-graph", "feat/144-bench"]);
        assert_eq!(stack.current, 1, "the restack goes back to the branch it started on");
        assert!(root.join("main.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_fork_above_head_ends_the_stack() {
        let root = scratch("fork");
        commit(&root, "base.txt", "1");
        cli::git(&root, &["checkout", "-q", "-b", "a"]).unwrap();
        commit(&root, "a.txt", "1");
        cli::git(&root, &["checkout", "-q", "-b", "b1"]).unwrap();
        commit(&root, "b1.txt", "1");
        cli::git(&root, &["checkout", "-q", "-b", "b2", "a"]).unwrap();
        commit(&root, "b2.txt", "1");
        commit(&root, "b2.txt", "2");
        cli::git(&root, &["checkout", "-q", "a"]).unwrap();
        let stack = detect(&root).unwrap().unwrap();
        // b1 (one commit up) is taken; b2 forks off a too, so it is not.
        assert_eq!(names(&stack), ["a", "b1"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_pull_request_states() {
        let text = r#"[
            {"number":91,"headRefName":"feat/143","baseRefName":"feat/142","state":"OPEN","isDraft":false,
             "reviewDecision":"","statusCheckRollup":[{"status":"IN_PROGRESS","conclusion":""}],"url":"u91"},
            {"number":90,"headRefName":"feat/142","baseRefName":"main","state":"OPEN","isDraft":false,
             "reviewDecision":"APPROVED","statusCheckRollup":[{"status":"COMPLETED","conclusion":"SUCCESS"}],"url":"u90"},
            {"number":70,"headRefName":"feat/142","baseRefName":"main","state":"CLOSED","isDraft":false,
             "reviewDecision":null,"statusCheckRollup":[],"url":"u70"},
            {"number":12,"headRefName":"other","baseRefName":"main","state":"OPEN","isDraft":true,"url":"u12"}
        ]"#;
        let branches = ["feat/142".to_string(), "feat/143".to_string(), "feat/144".to_string()];
        let prs = parse_pull_requests(text, &branches).unwrap();
        assert_eq!(prs.len(), 2);
        assert_eq!(prs["feat/143"].state, PrState::ChecksRunning);
        assert_eq!(prs["feat/142"].number, 90);
        assert_eq!(prs["feat/142"].state, PrState::Approved);
    }
}
