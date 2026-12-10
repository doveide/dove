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

/// Whether `session` is a task in a worktree of its own that stopped
/// working and whose branch wasn't read since: until it is, whether its
/// work waits for review or is done isn't known (it stays in Working, so
/// it moves to Ready to review and says so, not to Done first).
pub fn unread(session: &Entity<AgentSession>, cx: &App) -> bool {
    let Some(branched) = cx.try_global::<Branched>() else { return false };
    let s = session.read(cx);
    let id = session.entity_id();
    let seen = branched.seen.get(&id).copied();
    if s.is_working() || (seen.is_none() && !branches::is_task_tree(s.cwd())) {
        return false;
    }
    waits_for_read((false, s.last_activity()), seen, branched.reading.contains_key(&id), branched.merged.contains(&id))
}

/// [`unread`]'s rule: a task stopped (`now`) waits for its branch's read
/// while one runs, or until its watch saw it stopped this way (`seen`),
/// unless its branch was merged (nothing left to read).
fn waits_for_read(now: (bool, Instant), seen: Option<(bool, Instant)>, reading: bool, merged: bool) -> bool {
    !merged && (reading || seen != Some(now))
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
        // Read the branch right away even while the task is working so the
        // chat header, board card and worker cards can name it immediately.
        read(&session, cx);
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

/// Merge `session`'s branch into the branch it started from, asking first
/// with what lands (its files and lines, as Changes › Review shows them)
/// and what is left out (build output, in a project with no `.gitignore`,
/// unless you merge it too). Its uncommitted changes are committed first,
/// as the task's title; then its worktree and branch are removed: the task
/// is done, "Merged", and Files reads the project again. When files of
/// yours the merge would write over changed since the task started, it
/// asks whether to keep yours as `<file>.orig` and merge. When the merge
/// stops on a conflict, it names the files and offers to ask the task to
/// merge the branch it started from into its own.
pub fn merge(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    if unmerged(session, cx).is_none() {
        return;
    }
    let tree = session.read(cx).cwd().to_path_buf();
    let job = cx.background_executor().spawn(async move { branches::merge_preview(&tree) });
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let preview = job.await;
            let _ = cx.update(|window, cx| match preview {
                Ok(preview) => ask_to_merge(&session, &preview, window, cx),
                Err(err) => crate::workspace::notify(window, cx, NoticeLevel::Error, format!("{err:#}")),
            });
        })
        .detach();
}

/// Merge: what lands and what is left out, and the choice to merge the
/// build output too.
fn ask_to_merge(session: &Entity<AgentSession>, preview: &branches::MergePreview, window: &mut Window, cx: &mut App) {
    let mut question = crate::chrome::confirm::Confirm::new(preview.title()).detail(preview.detail()).choice("Merge");
    let offers_build_output = !preview.build_output.is_empty();
    if offers_build_output {
        question = question.choice("Merge with build output");
    }
    let answer = question.cancel("Cancel").default_choice(0).ask(window, cx);
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let build_output = match answer.await {
                Some(0) => false,
                Some(1) if offers_build_output => true,
                _ => return,
            };
            let _ = cx.update(|window, cx| merge_keeping(&session, false, build_output, window, cx));
        })
        .detach();
}

fn merge_keeping(session: &Entity<AgentSession>, keep_mine: bool, build_output: bool, window: &mut Window, cx: &mut App) {
    let Some(branch) = unmerged(session, cx) else { return };
    let tree = session.read(cx).cwd().to_path_buf();
    let message = super::title(session.read(cx)).to_string();
    let job = cx.background_executor().spawn(async move { branches::merge_task_branch(&tree, &message, keep_mine, build_output) });
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            let merged = job.await;
            let _ = cx.update(|window, cx| match merged {
                Ok(merged) => {
                    cx.default_global::<Branched>().merged.insert(session.entity_id());
                    super::mark_reviewed(&session, cx);
                    // The chat's branch bar goes, and Files shows what the
                    // merge brought in.
                    session.update(cx, |_, cx| cx.notify());
                    if let Some(project) = cx.try_global::<crate::panes::PaneDeps>().map(|deps| deps.project.clone()) {
                        project.update(cx, |project, cx| {
                            project.reindex(cx);
                            project.refresh_git(cx);
                        });
                    }
                    let kept = match merged.kept.as_slice() {
                        [] => String::new(),
                        [one] => format!("; yours is kept as {one}"),
                        many => format!("; yours are kept as {}", many.join(", ")),
                    };
                    crate::workspace::notify(
                        window,
                        cx,
                        NoticeLevel::Success,
                        format!("Merged {} into {}{kept}", branch.branch, merged.base),
                    );
                }
                Err(err) => {
                    if let Some(changed) = err.downcast_ref::<crate::shell::task_start::ChangedSince>()
                        && !keep_mine
                    {
                        ask_keep_mine(&session, changed, build_output, window, cx);
                    } else if let Some(conflict) = err.downcast_ref::<branches::Conflict>() {
                        ask_to_merge_base(&session, conflict, window, cx);
                    } else {
                        crate::workspace::notify(window, cx, NoticeLevel::Error, format!("{err:#}"));
                    }
                }
            });
        })
        .detach();
}

/// The merge would write over files of yours that changed since the task
/// started: ask whether to keep yours as `<file>.orig` and merge.
fn ask_keep_mine(
    session: &Entity<AgentSession>,
    changed: &crate::shell::task_start::ChangedSince,
    build_output: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let answer = crate::chrome::confirm::Confirm::new(format!("Merge into {}?", changed.base))
        .detail(format!("{changed}. Yours can be kept beside the merged ones, as <file>.orig."))
        .choice("Keep mine as .orig and merge")
        .cancel("Cancel")
        .ask(window, cx);
    let session = session.clone();
    window
        .spawn(cx, async move |cx| {
            if answer.await == Some(0) {
                let _ = cx.update(|window, cx| merge_keeping(&session, true, build_output, window, cx));
            }
        })
        .detach();
}

/// The merge stopped on conflicts and nothing changed: say which files both
/// changed, and offer to ask the task to merge the branch it started from
/// into its own and resolve them, so the next Merge goes through.
fn ask_to_merge_base(session: &Entity<AgentSession>, conflict: &branches::Conflict, window: &mut Window, cx: &mut App) {
    let answer = crate::chrome::confirm::Confirm::new(format!("{} wasn't merged", conflict.branch))
        .detail(format!(
            "It and {base} both changed {files}, so nothing was merged and nothing changed. The task can merge {base} into its branch and resolve the conflicts; then merge it again.",
            base = conflict.base,
            files = conflict.files.join(", ")
        ))
        .choice(format!("Ask the task to merge {}", conflict.base))
        .cancel("Not now")
        .ask(window, cx);
    let (session, ask) = (session.clone(), conflict.ask());
    window
        .spawn(cx, async move |cx| {
            if answer.await == Some(0) {
                let _ = cx.update(|_, cx| crate::ai::queue::send_or_wait(&session, ask, Vec::new(), cx));
            }
        })
        .detach();
}

/// Throw `session`'s branch and worktree away, asking first: the task is
/// done, "Undone".
pub fn discard(session: &Entity<AgentSession>, window: &mut Window, cx: &mut App) {
    let Some(branch) = unmerged(session, cx) else { return };
    let files = if branch.files == 1 { "1 file".to_owned() } else { format!("{} files", branch.files) };
    let answer = crate::chrome::confirm::Confirm::new(format!("Discard {}?", branch.branch))
        .detail(format!("Its work ({files}) and the folder it worked in are deleted. {} stays as it is.", branch.base))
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
            let Ok(job) = cx.update(|_, cx| cx.background_executor().spawn(async move { branches::discard_task_branch(&tree) })) else {
                return;
            };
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::waits_for_read;

    /// A stopped task waits for its branch's read until its watch saw it
    /// stop and the read it started is done; a merged one never does.
    #[test]
    fn a_stopped_task_waits_for_its_branch_to_be_read() {
        let at = Instant::now();
        let stopped = (false, at);
        assert!(waits_for_read(stopped, None, false, false), "not watched yet");
        assert!(waits_for_read(stopped, Some((true, at)), false, false), "seen still working");
        assert!(waits_for_read(stopped, Some((false, at - Duration::from_secs(1))), false, false), "something happened since");
        assert!(waits_for_read(stopped, Some(stopped), true, false), "being read");
        assert!(!waits_for_read(stopped, Some(stopped), false, false), "read");
        assert!(!waits_for_read(stopped, None, true, true), "merged: nothing to read");
    }
}
