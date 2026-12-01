//! What a project has to compare: the branches and commits of its
//! repository and the agents that changed files in it. The source menu
//! offers these and nothing else.

use std::{path::Path, sync::Arc};

use dove_git::log::{LogScope, RefKind};
use gpui_kit::{App, Entity, SharedString};

use crate::{
    agents::{AgentSession, AgentStore},
    changes::{Who, edits},
};

/// Commits of the checked-out line the menu lists.
const RECENT_COMMITS: usize = 20;
/// Other branches the menu lists.
const BRANCHES: usize = 24;

/// A commit to pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Commit {
    pub id: String,
    pub summary: String,
}

/// The history of a repository as far as the menu shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct GitSources {
    /// The branch others are compared against (`main`).
    pub trunk: Option<String>,
    /// The checked-out branch; `None` when HEAD is detached or unborn.
    pub head: Option<String>,
    /// The other local branches, by name.
    pub branches: Vec<String>,
    /// The newest commits of the checked-out line, newest first.
    pub commits: Vec<Commit>,
}

impl GitSources {
    /// The branches that can be compared with the trunk: every local branch
    /// but the trunk itself, the checked-out one first.
    pub fn against_trunk(&self) -> Vec<&str> {
        let Some(trunk) = self.trunk.as_deref() else {
            return Vec::new();
        };
        self.head.iter().chain(&self.branches).map(String::as_str).filter(|branch| *branch != trunk).collect()
    }
}

/// Read what the repository at `root` offers. A repository that cannot be
/// read offers nothing.
pub(super) fn read(root: &Path) -> GitSources {
    let trunk = dove_git::stack::trunk(root).ok().flatten();
    let refs = dove_git::log::read_refs(root).unwrap_or_default();
    let head = refs.head_branch.clone();
    let mut branches: Vec<String> = refs
        .by_commit
        .values()
        .flatten()
        .filter(|label| label.kind == RefKind::Branch && !label.head)
        .map(|label| label.name.clone())
        .collect();
    branches.sort();
    branches.dedup();
    branches.truncate(BRANCHES);
    // The trunk may only exist as the remote's branch.
    let trunk = trunk.map(|trunk| {
        let local = head.as_deref() == Some(&trunk) || branches.contains(&trunk);
        if local { trunk } else { format!("origin/{trunk}") }
    });
    let commits = refs
        .head
        .as_ref()
        .and_then(|_| dove_git::log::read_log(root, &LogScope::Revisions(vec!["HEAD".into()]), RECENT_COMMITS).ok())
        .map(|log| log.commits.into_iter().map(|commit| Commit { id: commit.id, summary: commit.summary }).collect())
        .unwrap_or_default();
    GitSources { trunk, head, branches, commits }
}

/// One change of an agent to show.
#[derive(Clone)]
pub(super) struct AgentSource {
    pub session: Entity<AgentSession>,
    pub who: Who,
    /// "Flock and its workers", "Worker".
    pub label: SharedString,
    /// How many edits it made.
    pub edits: usize,
}

/// The changes agents made to files under `root`: per session, everyone's
/// together, and each worker's own when workers edited too.
pub(super) fn agent_sources(root: &Path, cx: &App) -> Vec<AgentSource> {
    let mut sources = Vec::new();
    for session in AgentStore::global(cx).read(cx).sessions() {
        let read = session.read(cx);
        if !(read.cwd().starts_with(root) || root.starts_with(read.cwd())) {
            continue;
        }
        let all = edits::session_edits(read.items(), read.worker_edits());
        if all.is_empty() {
            continue;
        }
        let lead = read.info().name.clone();
        let mut workers: Vec<(Arc<str>, usize)> = Vec::new();
        for edit in &all {
            if let Some(agent) = edit.agent {
                match workers.iter_mut().find(|(name, _)| name == agent) {
                    Some((_, count)) => *count += 1,
                    None => workers.push((agent.clone(), 1)),
                }
            }
        }
        let by_workers: usize = workers.iter().map(|(_, count)| count).sum();
        let source = |who: Who, label: String, edits: usize| AgentSource { session: session.clone(), who, label: label.into(), edits };
        if workers.is_empty() {
            sources.push(source(Who::Everyone, lead.to_string(), all.len()));
            continue;
        }
        sources.push(source(Who::Everyone, format!("{lead} and its workers"), all.len()));
        if all.len() > by_workers {
            sources.push(source(Who::Lead, lead.to_string(), all.len() - by_workers));
        }
        for (name, count) in workers {
            sources.push(source(Who::Worker(name.clone()), name.to_string(), count));
        }
    }
    sources
}
