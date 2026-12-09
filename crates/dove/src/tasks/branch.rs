//! A task started "on new branch" works in a worktree of its own, and what
//! it commits stays on its branch until it is merged into the branch it
//! started from. Each such task's branch is read off the UI thread when a
//! turn of it ends: while it has work its start doesn't, the task is ready
//! to review, with Merge (into that branch) and Discard.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Instant,
};

use gpui_kit::*;

use crate::{
    agents::{AgentSession, AgentStore},
    project::NoticeLevel,
    shell::branches::{self, TaskBranch},
};

#[derive(Default)]
struct Branched {
    /// Each task's branch, as last read.
    read: HashMap<EntityId, TaskBranch>,
    /// What each task was at when its branch was last read: still working,
    /// and its last activity.
    seen: HashMap<EntityId, (bool, Instant)>,
    /// Being read, and whether to read it again once done.
    reading: HashMap<EntityId, bool>,
    /// Merged into the branch they started from.
    merged: HashSet<EntityId>,
    watching: Vec<Subscription>,
}

impl Global for Branched {}

/// `session`'s branch, when it works on one of its own.
pub fn of(session: &Entity<AgentSession>, cx: &App) -> Option<TaskBranch> {
    cx.try_global::<Branched>()?.read.get(&session.entity_id()).cloned()
}

/// `session`'s branch while it has work not merged into the branch it
/// started from.
pub fn unmerged(session: &Entity<AgentSession>, cx: &App) -> Option<TaskBranch> {
    of(session, cx).filter(|branch| branch.unmerged() && !merged(session, cx) && !super::undone(session, cx))
}

/// Whether `session`'s branch was merged.
pub fn merged(session: &Entity<AgentSession>, cx: &App) -> bool {
    cx.try_global::<Branched>().is_some_and(|branched| branched.merged.contains(&session.entity_id()))
}

/// Watch the tasks: one in a task worktree has its branch read whenever it
/// stops working. Once (from [`super::init`]).
pub(super) fn init(cx: &mut App) {
    if cx.try_global::<Branched>().is_some_and(|branched| !branched.watching.is_empty()) {
        return;
    }
    let store = AgentStore::global(cx);
    let tasks = cx.observe(&store, |_, cx| watch_sessions(cx));
    cx.default_global::<Branched>().watching.push(tasks);
    watch_sessions(cx);
}

fn watch_sessions(cx: &mut App) {
    let sessions: Vec<Entity<AgentSession>> = AgentStore::global(cx).read(cx).sessions().to_vec();
    for session in sessions {
        let id = session.entity_id();
        if cx.default_global::<Branched>().seen.contains_key(&id) || !branches::is_task_tree(session.read(cx).cwd()) {
            continue;
        }
        let state = |session: &AgentSession| (session.is_working(), session.last_activity());
        let now = state(session.read(cx));
        cx.default_global::<Branched>().seen.insert(id, now);
        if !now.0 {
            read(&session, cx);
        }
        let watch = cx.observe(&session, move |session, cx| {
            let now = state(session.read(cx));
            let before = cx.default_global::<Branched>().seen.insert(id, now);
            if !now.0 && before != Some(now) {
                read(&session, cx);
            }
        });
        cx.default_global::<Branched>().watching.push(watch);
    }
}

/// Read `session`'s branch again (once more after a read under way).
fn read(session: &Entity<AgentSession>, cx: &mut App) {
    let id = session.entity_id();
    let branched = cx.default_global::<Branched>();
    if branched.merged.contains(&id) {
        return;
    }
    if let Some(again) = branched.reading.get_mut(&id) {
        *again = true;
        return;
    }
    branched.reading.insert(id, false);
    let tree: PathBuf = session.read(cx).cwd().to_path_buf();
    let job = cx.background_executor().spawn(async move { branches::task_branch(&tree) });
    let session = session.downgrade();
    cx.spawn(async move |cx| {
        let result = job.await;
        cx.update(|cx| {
            let branched = cx.default_global::<Branched>();
            let again = branched.reading.remove(&id).unwrap_or(false);
            match result {
                Ok(Some(branch)) => {
                    branched.read.insert(id, branch);
                }
                // A folder gone (merged or discarded elsewhere) or no longer
                // on a branch: nothing to merge.
                Ok(None) | Err(_) => {
                    branched.read.remove(&id);
                }
            }
            cx.refresh_windows();
            if again && let Some(session) = session.upgrade() {
                read(&session, cx);
            }
        });
    })
    .detach();
}

/// Merge `session`'s branch into the branch it started from (its uncommitted
/// changes committed first, as the task's title), then remove its worktree
/// and branch: the task is done, "Merged".
pub fn merge(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    let Some(branch) = unmerged(session, cx) else { return };
    let tree = session.read(cx).cwd().to_path_buf();
    let message = super::title(session.read(cx)).to_string();
    let job = cx.background_executor().spawn(async move { branches::merge_task_branch(&tree, &message) });
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let merged = job.await;
            let _ = cx.update(|window, cx| match merged {
                Ok(base) => {
                    cx.default_global::<Branched>().merged.insert(session.entity_id());
                    super::mark_reviewed(&session, cx);
                    crate::workspace::notify(window, cx, NoticeLevel::Success, format!("Merged {} into {base}", branch.branch));
                }
                Err(err) => crate::workspace::notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
            });
        })
        .detach();
}

/// Throw `session`'s branch and worktree away, asking first: the task is
/// done, "Undone".
pub fn discard(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    let Some(branch) = unmerged(session, cx) else { return };
    let commits = if branch.commits == 1 { "Its commit".to_owned() } else { format!("Its {} commits", branch.commits) };
    let answer = crate::chrome::confirm::Confirm::new(format!("Discard {}?", branch.branch))
        .detail(format!("{commits} and the folder it worked in are deleted. {} stays as it is.", branch.base))
        .danger("Discard")
        .cancel("Cancel")
        .ask(window, cx);
    let tree = session.read(cx).cwd().to_path_buf();
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            if answer.await != Some(0) {
                return;
            }
            let Ok(job) = cx.update(|_, cx| cx.background_executor().spawn(async move { branches::discard_task_branch(&tree) })) else { return };
            let discarded = job.await;
            let _ = cx.update(|window, cx| match discarded {
                Ok(()) => {
                    super::mark_undone(&session, cx);
                    super::mark_reviewed(&session, cx);
                    crate::workspace::notify(window, cx, NoticeLevel::Info, format!("Discarded {}", branch.branch));
                }
                Err(err) => crate::workspace::notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
            });
        })
        .detach();
}
