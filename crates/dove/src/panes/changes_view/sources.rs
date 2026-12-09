//! What a project has to compare: the branches and commits of its
//! repository and the agents that changed files in it. The source menu
//! offers these and nothing else.

use std::{path::Path, sync::Arc};

use dove_git::log::{LogScope, RefKind};
use gpui_kit::{App, Entity, SharedString};

use crate::{
    agents::{AgentSession, AgentStore},
    changes::{Who, edits, session_who},
    panes::review,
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

/// The changes of one session the menu offers, each with its name and how
/// many edits it holds. `lead_edits` and `workers` (by name, with their
/// edits) are what dove knows of now; `team`: the session handed work to
/// workers, or comments were written on everyone's change.
///
/// A session that never handed work out has one change, its lead's.
/// Everyone's change is offered as soon as there are workers,
/// and for as long as its review holds a comment, whatever dove still
/// knows of the workers' edits (after a restart: nothing).
fn offered(lead: &str, lead_edits: usize, workers: &[(Arc<str>, usize)], team: bool) -> Vec<(Who, String, usize)> {
    let total = lead_edits + workers.iter().map(|(_, count)| count).sum::<usize>();
    let team = team || !workers.is_empty();
    let mut offered = Vec::new();
    if team {
        offered.push((Who::Everyone, format!("{lead} and its workers"), total));
    }
    if !team || lead_edits > 0 {
        offered.push((Who::Lead, lead.to_owned(), lead_edits));
    }
    offered.extend(workers.iter().map(|(name, count)| (Who::Worker(name.clone()), name.to_string(), *count)));
    offered
}

/// The changes agents made to files under `root`: per session its lead's,
/// and once it has workers everyone's together and each worker's own.
pub(super) fn agent_sources(root: &Path, cx: &mut App) -> Vec<AgentSource> {
    let mut sources = Vec::new();
    let sessions = AgentStore::global(cx).read(cx).sessions().to_vec();
    for session in sessions {
        let (lead, lead_edits, workers, handed_out) = {
            let read = session.read(cx);
            if !(read.cwd().starts_with(root) || root.starts_with(read.cwd())) {
                continue;
            }
            let all = edits::session_edits(read.items(), read.worker_edits());
            if all.is_empty() {
                continue;
            }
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
            (read.info().name.clone(), all.len() - by_workers, workers, session_who(read.items()) == Who::Everyone)
        };
        // Comments on everyone's change keep it in the menu.
        let team = handed_out || !workers.is_empty() || review::has_threads(&review::agent_store(&session, &Who::Everyone, cx), cx);
        sources.extend(offered(&lead, lead_edits, &workers, team).into_iter().map(|(who, label, edits)| AgentSource {
            session: session.clone(),
            who,
            label: label.into(),
            edits,
        }));
    }
    sources
}

/// What a pane showing a session's change does when the session hands work
/// to its first worker.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Grown {
    /// It shows everyone's change from now on.
    ShowEveryone,
    /// It stays on the lead's change, where comments were written, and
    /// says where everyone's is.
    Tell,
}

/// See [`Grown`]. A review with comments is never put out of sight for
/// another: `commented` is whether the review shown has a thread or one
/// being written.
pub(super) fn grown(commented: bool) -> Grown {
    if commented { Grown::Tell } else { Grown::ShowEveryone }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn names(offered: &[(Who, String, usize)]) -> Vec<(&Who, &str, usize)> {
        offered.iter().map(|(who, label, edits)| (who, label.as_str(), *edits)).collect()
    }

    #[test]
    fn a_session_alone_offers_its_leads_change() {
        assert_eq!(names(&offered("Flock", 3, &[], false)), [(&Who::Lead, "Flock", 3)]);
    }

    #[test]
    fn a_session_with_workers_offers_everyones_and_each_ones() {
        let worker: Arc<str> = "Server".into();
        let workers = [(worker.clone(), 2)];
        assert_eq!(
            names(&offered("Flock", 3, &workers, true)),
            [(&Who::Everyone, "Flock and its workers", 5), (&Who::Lead, "Flock", 3), (&Who::Worker(worker.clone()), "Server", 2)]
        );
        // A lead that edited nothing has no change of its own.
        assert_eq!(
            names(&offered("Flock", 0, &workers, true)),
            [(&Who::Everyone, "Flock and its workers", 2), (&Who::Worker(worker), "Server", 2)]
        );
    }

    /// What is offered does not wait for a worker's first edit, and is the
    /// same after a restart, when no worker's edit is known any more.
    #[test]
    fn everyones_change_is_offered_whatever_is_known_of_the_workers_edits() {
        assert_eq!(names(&offered("Flock", 3, &[], true)), [(&Who::Everyone, "Flock and its workers", 3), (&Who::Lead, "Flock", 3)]);
    }

    #[test]
    fn a_review_with_comments_is_not_replaced() {
        assert_eq!(grown(false), Grown::ShowEveryone);
        assert_eq!(grown(true), Grown::Tell);
    }
}
