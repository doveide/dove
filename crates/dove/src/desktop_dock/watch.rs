//! Snapshots of every agent ([`AgentSnap`]) from the [`AgentStore`]: the
//! dock's rows, and the before and after that [`model::events`] diffs into
//! what the dock's toasts and the system notifications
//! ([`super::notices`]) announce.

use std::{collections::HashMap, sync::Arc, time::{Duration, Instant}};

use dove_agents::{Item, MessageKind, PlanStatus, Status, TaskState};
use gpui_kit::*;

use super::model::{AgentKey, AgentSnap, AgentState, ApprovalSnap, EditStamp};
use crate::{
    agents::{AgentSession, AgentStore},
    chrome::{agent_stack::activity_line, workers},
    panes::agent::flock::plain_line,
};

/// After launch, what agents report is the state they were restored in,
/// not news.
pub const QUIET_START: Duration = Duration::from_secs(5);

/// Reads the store into [`AgentSnap`]s, keeping the sessions it saw (to
/// open or answer them by id) and each session's plan progress.
#[derive(Default)]
pub struct Watch {
    sessions: HashMap<u64, Entity<AgentSession>>,
    /// Plan progress by session, with the transcript length it was read at.
    plans: HashMap<u64, (usize, Option<f32>)>,
}

impl Watch {
    /// The session with entity id `id`, as of the last snapshot.
    pub fn session(&self, id: u64) -> Option<&Entity<AgentSession>> {
        self.sessions.get(&id)
    }

    /// One snapshot of every agent: each session, then its workers.
    pub fn snapshot(&mut self, store: &Entity<AgentStore>, cx: &App) -> Vec<AgentSnap> {
        let store = store.read(cx);
        let mut snaps = Vec::new();
        self.sessions.clear();
        for entity in store.sessions() {
            let id = entity.entity_id().as_u64();
            self.sessions.insert(id, entity.clone());
            let session = entity.read(cx);
            let name: SharedString = session.info().name.to_string().into();
            let list = workers::workers(session.subagents(), session.messages(), false);
            let state = session_state(session);
            let progress = match state {
                AgentState::Done => Some(1.),
                _ => self.plan_progress(id, session).or_else(|| board_progress(session)),
            };
            let activity = match list.running {
                0 => SharedString::from(plain_line(&activity_line(session))),
                1 => "watching 1 worker".into(),
                n => format!("watching {n} workers").into(),
            };
            let detail = if list.running > 0 {
                let busy: Vec<String> = list
                    .rows
                    .iter()
                    .filter(|row| row.phase != workers::Phase::Done)
                    .map(|row| format!("{}: {}", session.subagents()[row.ix].name, row.line))
                    .collect();
                format!("Watching {} {}. {}", list.running, plural(list.running, "worker"), busy.join(", ")).into()
            } else {
                activity.clone()
            };
            let approval = session.approval().map(|approval| ApprovalSnap {
                id: approval.id.clone(),
                title: approval.title.clone().into(),
                detail: approval
                    .detail
                    .clone()
                    .or_else(|| {
                        let tool = approval.tool.as_ref()?;
                        let ix = session.item_index(tool)?;
                        match &session.items()[ix] {
                            Item::Tool(call) => Some(call.title.clone()),
                            _ => None,
                        }
                    })
                    // A command whole (the card says how many lines more,
                    // and allows it only when it shows all); else a line.
                    .map(|detail| crate::tasks::request_parts(&approval.title, Some(&detail)).command.unwrap_or_else(|| first_line(&detail)).into()),
                options: approval.options.clone(),
            });
            let work = session.work();
            let (added, removed) = work.totals();
            let edits = EditStamp {
                count: work.current().map_or(0, |current| current.item + 1),
                added,
                removed,
                file: work.current().map(|current| relative_path(&current.path, session.cwd())),
            };
            snaps.push(AgentSnap {
                key: AgentKey { session: id, worker: None },
                name: name.clone(),
                label: if session.has_title() {
                    format!("{name} · {}", session.title()).into()
                } else {
                    name.clone()
                },
                activity,
                detail,
                state,
                progress,
                cost: session.usage().cost_usd,
                elapsed: session
                    .turn_started()
                    .map(|started| started.elapsed())
                    .or_else(|| state.is_running().then(|| session.started_at().elapsed())),
                approval,
                edits,
            });
            for row in &list.rows {
                let agent = &session.subagents()[row.ix];
                let worker_name: Arc<str> = agent.name.as_str().into();
                let state = match (&agent.status, row.chip) {
                    (_, workers::WorkerChip::Review) | (Status::NeedsYou, _) => AgentState::NeedsYou,
                    (status, _) => status_state(status),
                };
                let progress = match state {
                    AgentState::Done => Some(1.),
                    _ => session
                        .worker_session(&agent.name)
                        .and_then(|worker| plan_of(worker.read(cx).items())),
                };
                let edits_by = session
                    .worker_edits()
                    .iter()
                    .filter(|edit| *edit.agent == *agent.name)
                    .collect::<Vec<_>>();
                let edits = EditStamp {
                    count: edits_by.len(),
                    added: 0,
                    removed: 0,
                    file: edits_by.last().map(|edit| {
                        edit.call
                            .locations
                            .first()
                            .map(|path| relative_path(path, session.cwd()))
                            .unwrap_or_else(|| edit.call.title.clone().into())
                    }),
                };
                // A finished worker's line is its result: read the message
                // whole (the row's line is cut inside its report's opening tag).
                let result = (row.phase == workers::Phase::Done)
                    .then(|| {
                        session
                            .messages()
                            .iter()
                            .rev()
                            .find(|message| message.kind == MessageKind::Result && *message.from == *agent.name)
                            .map(|message| plain_line(&message.body))
                    })
                    .flatten()
                    .filter(|line| !line.is_empty());
                let line: SharedString = result.unwrap_or_else(|| plain_line(&row.line)).into();
                snaps.push(AgentSnap {
                    key: AgentKey {
                        session: id,
                        worker: Some(worker_name),
                    },
                    name: name.clone(),
                    label: format!("{name} · {}", agent.name).into(),
                    activity: line.clone(),
                    detail: line,
                    state,
                    progress,
                    cost: agent.usage.cost_usd,
                    elapsed: session.subagent_span(&agent.id).map(|(start, end)| {
                        end.unwrap_or_else(Instant::now).saturating_duration_since(start)
                    }),
                    approval: None,
                    edits,
                });
            }
        }
        self.plans.retain(|id, _| self.sessions.contains_key(id));
        snaps
    }

    /// The share of the session's latest plan that is done, cached by the
    /// transcript's length.
    fn plan_progress(&mut self, id: u64, session: &AgentSession) -> Option<f32> {
        let len = session.items().len();
        if let Some((seen, progress)) = self.plans.get(&id)
            && *seen == len
        {
            return *progress;
        }
        let progress = plan_of(session.items());
        self.plans.insert(id, (len, progress));
        progress
    }
}

/// The session's state, amber whenever a question waits.
fn session_state(session: &AgentSession) -> AgentState {
    if session.needs_you() {
        AgentState::NeedsYou
    } else {
        status_state(session.status())
    }
}

fn status_state(status: &Status) -> AgentState {
    match status {
        Status::Starting => AgentState::Starting,
        Status::Idle => AgentState::Idle,
        // No failure and not finished: it waits for Resume.
        Status::Interrupted => AgentState::Interrupted,
        Status::Working => AgentState::Working,
        Status::NeedsYou => AgentState::NeedsYou,
        Status::Done => AgentState::Done,
        Status::Failed(_) => AgentState::Failed,
        Status::Exited => AgentState::Exited,
    }
}

/// The share done of the latest plan in `items`.
fn plan_of(items: &[Item]) -> Option<f32> {
    items.iter().rev().find_map(|item| match item {
        Item::Plan { entries, .. } if !entries.is_empty() => {
            let done = entries.iter().filter(|entry| entry.status == PlanStatus::Done).count();
            Some(done as f32 / entries.len() as f32)
        }
        _ => None,
    })
}

/// The share done of a Flock run's task board (dropped tasks don't count).
fn board_progress(session: &AgentSession) -> Option<f32> {
    let board = session.board();
    let total = board.iter().filter(|task| task.status != TaskState::Dropped).count();
    (total > 0).then(|| {
        let done = board.iter().filter(|task| task.status == TaskState::Done).count();
        done as f32 / total as f32
    })
}

pub fn plural(count: usize, word: &str) -> String {
    if count == 1 { word.to_string() } else { format!("{word}s") }
}

fn first_line(text: &str) -> String {
    text.lines().find(|line| !line.trim().is_empty()).unwrap_or_default().trim().to_string()
}

/// `path` relative to `cwd`, with `/` separators.
fn relative_path(path: &std::path::Path, cwd: &std::path::Path) -> SharedString {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
        .into()
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::agents::tests::{apply, session};

    #[test]
    fn an_interrupted_session_is_interrupted_in_the_dock_never_failed_or_done() {
        assert_eq!(status_state(&Status::Interrupted), AgentState::Interrupted);
        let mut interrupted = session();
        apply(&mut interrupted, vec![dove_agents::Event::Status(Status::Interrupted)]);
        assert_eq!(session_state(&interrupted), AgentState::Interrupted);
        assert!(!AgentState::Interrupted.is_running());
        assert_eq!(status_state(&Status::Failed("x".into())), AgentState::Failed);
    }
}
