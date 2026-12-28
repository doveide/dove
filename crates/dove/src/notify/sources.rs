//! What the tasks tell: what needs you (with the answers every place
//! offers for it, [`tasks::offers`]), a task that is ready to review, a task that
//! failed. Every task of every project is watched (a task elsewhere still
//! needs you). What they stood at when dove started is listed but said
//! nowhere else; an answered request leaves the list.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use gpui_kit::*;

use super::{Kind, Notice};
use crate::{
    agents::{AgentSession, AgentStore, AgentStoreEvent},
    tasks::{self, Column, TaskSummary},
};

/// How often the tasks are looked at besides each change the agent store
/// reports (a column can move without one, e.g. a review's files).
const POLL: Duration = Duration::from_secs(1);

/// What a task's move from `before` to `now` announces besides its
/// requests: ready to review (from working), or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Ready,
    Failed,
}

pub fn event(before: Option<(Column, bool)>, now: (Column, bool)) -> Option<Event> {
    match (before, now) {
        (Some((_, false)), (_, true)) => Some(Event::Failed),
        (Some((Column::Working, _)), (Column::ReadyToReview, false)) => Some(Event::Ready),
        _ => None,
    }
}

#[derive(Default)]
struct Watch {
    /// Each task's column and whether it had failed.
    seen: HashMap<EntityId, (Column, bool)>,
    /// The requests listed, by notification key.
    requests: HashSet<String>,
    /// Looked once: what was there at startup is known.
    started: bool,
    /// A look is queued for the end of this update: a burst of store
    /// events makes one.
    queued: bool,
    _poll: Option<Task<()>>,
    _store: Option<Subscription>,
}

impl Global for Watch {}

/// Start watching (once).
pub fn init(cx: &mut App) {
    if cx.has_global::<Watch>() {
        return;
    }
    cx.set_global(Watch::default());
    look(cx);
    let poll = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(POLL).await;
            cx.update(look);
        }
    });
    cx.global_mut::<Watch>()._poll = Some(poll);
    // A task can need you and be answered inside one poll; the store's
    // events catch the moment it changes.
    let store = AgentStore::global(cx);
    let subscription = cx.subscribe(&store, |_, event: &AgentStoreEvent, cx| {
        if !matches!(event, AgentStoreEvent::Activity | AgentStoreEvent::Changed) {
            return;
        }
        let watch = cx.global_mut::<Watch>();
        if watch.queued {
            return;
        }
        watch.queued = true;
        cx.defer(|cx| {
            cx.global_mut::<Watch>().queued = false;
            look(cx);
        });
    });
    cx.global_mut::<Watch>()._store = Some(subscription);
}

fn look(cx: &mut App) {
    let sessions = AgentStore::read_global(cx).sessions().to_vec();
    if sessions.is_empty() && cx.global::<Watch>().seen.is_empty() && cx.global::<Watch>().requests.is_empty() {
        cx.global_mut::<Watch>().started = true;
        crate::notify::tray::check_idle(cx);
        return;
    }
    let started = cx.global::<Watch>().started;
    let mut seen: HashMap<EntityId, (Column, bool)> = HashMap::with_capacity(sessions.len());
    let mut requests: HashSet<String> = HashSet::new();
    let mut told: Vec<Notice> = Vec::new();
    let mut listed: Vec<Notice> = Vec::new();
    for session in &sessions {
        let task = tasks::summarize(session, cx);
        let now = (task.column, task.failure.is_some());
        let before = cx.global::<Watch>().seen.get(&session.entity_id()).copied();
        if let Some(request) = &task.request {
            let key = request_key(session, &request.id);
            if !cx.global::<Watch>().requests.contains(&key) {
                let notice = needs_you(&task, request, key.clone(), cx);
                if started { told.push(notice) } else { listed.push(notice) }
            }
            requests.insert(key);
        }
        // A task dove only just learned of starts its watch without a word.
        match event(before, now) {
            Some(Event::Ready) => told.push(ready(&task, cx)),
            Some(Event::Failed) => told.push(failed(&task, cx)),
            None => {}
        }
        seen.insert(session.entity_id(), now);
    }
    let watch = cx.global_mut::<Watch>();
    let answered: Vec<String> = watch.requests.difference(&requests).cloned().collect();
    watch.requests = requests;
    watch.seen = seen;
    watch.started = true;
    for key in answered {
        super::resolve(&key, cx);
    }
    for notice in listed {
        super::keep(notice, cx);
    }
    for notice in told {
        super::post(notice, cx);
    }
    super::tray::check_idle(cx);
}

fn request_key(session: &Entity<AgentSession>, request: &str) -> String {
    format!("need:{}:{request}", session.entity_id())
}

/// The project a task works in, by its folder's name.
fn project(task: &TaskSummary, cx: &App) -> Option<SharedString> {
    let cwd = task.session.read(cx).cwd();
    cwd.file_name().map(|name| SharedString::from(name.to_string_lossy().to_string()))
}

/// Reveal the task in the project that owns it, not whichever panel last had focus.
fn open_task(session: Entity<AgentSession>, approval: Option<Arc<str>>, window: &mut Window, cx: &mut App) {
    let root = crate::projects::ownership::root_of(session.read(cx).cwd(), cx);
    let run = move |workspace: &mut crate::workspace::Workspace, window: &mut Window, cx: &mut Context<crate::workspace::Workspace>| {
        if let Some(panel) = workspace.reveal_agents_panel(window, cx) {
            let view = panel.update(cx, |panel, cx| panel.open(session, window, cx));
            if let Some(approval) = approval {
                view.update(cx, |view, cx| view.show_request(&approval, cx));
            }
        }
    };
    match root {
        Some(root) => crate::projects::open_project_content(root, window, cx, run),
        None => crate::projects::with_shown_workspace(window, cx, run),
    }
}

/// "Reviewer wants to run cargo test -p dove-git gutter::", under it the
/// task; Deny and Allow, a pause's own answers, or Open.
fn needs_you(task: &TaskSummary, request: &tasks::Request, key: String, cx: &App) -> Notice {
    let parts = tasks::request_parts(&request.title, request.detail.as_deref());
    let who =
        parts.agent.clone().unwrap_or_else(|| task.agents.first().map_or_else(|| "An agent".to_string(), |agent| agent.name.to_string()));
    let what = parts.command.as_deref().map(tasks::command_shown).or(parts.subject.clone()).unwrap_or_default();
    let title = match request.paused() {
        Some(paused) => parts.agent.as_ref().map_or_else(|| paused.clone(), |agent| format!("{agent}: {paused}")),
        None if parts.verb == "asks" => format!("{who} asks: {what}"),
        None => format!("{who} {} {what}", parts.verb),
    };
    let session = task.session.clone();
    let open = {
        let session = session.clone();
        let approval: Arc<str> = request.id.clone();
        move |window: &mut Window, cx: &mut App| open_task(session.clone(), Some(approval.clone()), window, cx)
    };
    let mut notice = Notice::new(Kind::NeedsYou, key, title.trim_end().to_string()).detail(task.title.clone()).open(open.clone());
    let project = project(task, cx);
    if let Some(project) = &project {
        notice = notice.project(project.clone());
    }
    // Windows says what kind of request it is, and its command or file
    // (sheet 149755 "While you're in another app").
    let approval =
        crate::approvals::needs(cx).into_iter().find(|(session, approval)| *session == task.session && approval.id == request.id);
    if let Some(permission) = approval.and_then(|(_, approval)| approval.request) {
        let kind = crate::approvals::title(&permission);
        let mut kind_chars = kind.chars();
        let kind: String = kind_chars.next().map_or_else(String::new, |first| first.to_lowercase().chain(kind_chars).collect());
        let place = project.as_ref().map(|project| format!(" · in {project}")).unwrap_or_default();
        notice = notice.windows(format!("{who} {kind}"), format!("{}{place}", permission.subject));
    }
    // Each answer as every place offers it: a permission's Deny and Allow,
    // a pause's own (Stop · Change approach · Continue), else Open. Allow
    // only beside a command the notice names whole; else Open.
    let fits = tasks::fits_a_line(request);
    let mut opens = false;
    for offer in request
        .offers
        .iter()
        .filter(|offer| offer.answer != Some(tasks::Answer::AlwaysAllow) && (fits || offer.answer != Some(tasks::Answer::Allow)))
    {
        let run: Box<dyn Fn(&mut Window, &mut App)> = match &offer.does {
            tasks::Does::Open => {
                opens = true;
                Box::new(open.clone())
            }
            tasks::Does::Send(_) => {
                let (session, approval, offer) = (session.clone(), request.id.clone(), offer.clone());
                Box::new(move |_: &mut Window, cx: &mut App| {
                    tasks::offers::send(&session, &approval, &offer, cx);
                })
            }
        };
        notice = if offer.primary { notice.primary(offer.label.clone(), run) } else { notice.action(offer.label.clone(), run) };
    }
    if !opens && !fits {
        notice = notice.action("Open", open);
    }
    notice
}

/// What a finished task changed: "3 files".
fn files(task: &TaskSummary) -> String {
    match task.files {
        0 => "No files changed".into(),
        1 => "1 file".into(),
        n => format!("{n} files"),
    }
}

/// "Mute <task>": by the task's saved id, which lasts across restarts.
fn task_source(task: &TaskSummary, cx: &App) -> Option<(String, SharedString)> {
    let id = task.session.read(cx).session_id()?;
    Some((format!("task:{id}"), task.title.clone()))
}

fn ready(task: &TaskSummary, cx: &App) -> Notice {
    let session = task.session.clone();
    let open = move |window: &mut Window, cx: &mut App| open_task(session.clone(), None, window, cx);
    let notice = Notice::new(Kind::Ready, format!("ready:{}", task.session.entity_id()), format!("{} is ready to review", task.title))
        .detail(files(task))
        .open(open.clone())
        .action("Review", open);
    match task_source(task, cx) {
        Some((key, name)) => notice.source(key, name),
        None => notice,
    }
}

fn failed(task: &TaskSummary, cx: &App) -> Notice {
    let session = task.session.clone();
    let open = move |window: &mut Window, cx: &mut App| open_task(session.clone(), None, window, cx);
    let error = task.failure.as_ref().map(|failure| failure.error.to_string()).unwrap_or_default();
    let error = error.lines().next().unwrap_or_default().to_string();
    let notice = Notice::new(Kind::Failed, format!("failed:{}", task.session.entity_id()), format!("{} failed", task.title))
        .detail(error)
        .open(open.clone())
        .action("Open", open);
    match task_source(task, cx) {
        Some((key, name)) => notice.source(key, name),
        None => notice,
    }
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use super::*;

    #[test]
    fn a_task_tells_once_it_is_ready_from_work_or_fails() {
        assert_eq!(event(Some((Column::Working, false)), (Column::ReadyToReview, false)), Some(Event::Ready));
        assert_eq!(event(Some((Column::Done, false)), (Column::ReadyToReview, false)), None, "undone review: not news");
        assert_eq!(event(None, (Column::ReadyToReview, false)), None, "just seen: nothing to say");
        assert_eq!(event(Some((Column::Working, false)), (Column::Working, true)), Some(Event::Failed));
        assert_eq!(event(Some((Column::Working, true)), (Column::Working, true)), None, "failed already: said");
    }
}
