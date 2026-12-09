//! What dove shows of Flock's `service` and `build` tools: each service a
//! terminal tab (see [`crate::panes::terminal::TerminalPanel::service`]),
//! opened by the workspace whose folder the service runs in, and each build
//! in the Build pane with its diagnostics in Problems, built in the
//! configuration selected in the run configuration menu (see
//! [`crate::panes::build::mirror`]).
//!
//! The tools run on agent threads; what they report crosses to the UI over
//! channels that one task per app drains.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::Duration,
};

use dove_agent::tools::{
    Watch,
    build::{BuildMirror, BuildWatch},
    service::{ServiceFeed, ServiceWatch},
};
use dove_build::{BuildEvent, Job, Scope};
use gpui_kit::*;

/// How long a build waits for the UI to say which configuration to use.
const SCOPE_WAIT: Duration = Duration::from_secs(2);

/// Emits [`ServiceStarted`] for the workspaces and the Run view's
/// background processes, and finds a service by its process (its card in
/// the chat stops it and opens its terminal), and the task that started it.
#[derive(Default)]
pub struct ServiceTabs {
    /// Each service, with the task (its session) that started it.
    feeds: Vec<(dove_agent::tools::service::WeakServiceFeed, EntityId)>,
}

impl ServiceTabs {
    /// The service of process `pid`, while anything still holds it.
    pub fn find(&self, pid: u32) -> Option<ServiceFeed> {
        self.feeds.iter().rev().filter_map(|(feed, _)| feed.upgrade()).find(|feed| feed.pid() == pid)
    }

    /// The task (its session) whose agent started the service of `pid`.
    pub fn task_of(&self, pid: u32) -> Option<EntityId> {
        self.feeds.iter().rev().find(|(feed, _)| feed.upgrade().is_some_and(|feed| feed.pid() == pid)).map(|(_, task)| *task)
    }
}

/// An agent of task `.1` (its session) started (or restarted) a service.
pub struct ServiceStarted(pub ServiceFeed, pub EntityId);

impl EventEmitter<ServiceStarted> for ServiceTabs {}

enum BuildRequest {
    Scope { root: PathBuf, reply: mpsc::Sender<Scope> },
    Started { job: Job, root: PathBuf, command: String, events: smol::channel::Receiver<BuildEvent>, stop: Arc<AtomicBool> },
}

struct ToolWatchGlobal {
    tabs: Entity<ServiceTabs>,
    services: smol::channel::Sender<(ServiceFeed, EntityId)>,
    builds: smol::channel::Sender<BuildRequest>,
}

impl Global for ToolWatchGlobal {}

fn global(cx: &mut App) -> &ToolWatchGlobal {
    if !cx.has_global::<ToolWatchGlobal>() {
        let tabs = cx.new(|_| ServiceTabs::default());
        let (services, started) = smol::channel::unbounded::<(ServiceFeed, EntityId)>();
        let (builds, requests) = smol::channel::unbounded::<BuildRequest>();
        let emitter = tabs.clone();
        cx.spawn(async move |cx| {
            while let Ok((feed, task)) = started.recv().await {
                emitter.update(cx, |tabs, cx| {
                    tabs.feeds.retain(|(feed, _)| feed.upgrade().is_some());
                    tabs.feeds.push((feed.downgrade(), task));
                    cx.emit(ServiceStarted(feed, task));
                });
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            while let Ok(request) = requests.recv().await {
                cx.update(|cx| match request {
                    BuildRequest::Scope { root, reply } => {
                        let _ = reply.send(crate::panes::build::selected_scope(&root, cx));
                    }
                    BuildRequest::Started { job, root, command, events, stop } => {
                        crate::panes::build::mirror(job, root, command, events, stop, cx);
                    }
                });
            }
        })
        .detach();
        cx.set_global(ToolWatchGlobal { tabs, services, builds });
    }
    cx.global::<ToolWatchGlobal>()
}

/// The service tabs, once anything asked for them (a workspace does).
pub fn existing_tabs(cx: &App) -> Option<Entity<ServiceTabs>> {
    cx.try_global::<ToolWatchGlobal>().map(|global| global.tabs.clone())
}

/// The emitter the workspaces subscribe to.
pub fn service_tabs(cx: &mut App) -> Entity<ServiceTabs> {
    global(cx).tabs.clone()
}

/// What a Flock session (the task `owner`) started now gives the app to
/// watch.
pub fn watch(owner: crate::browser_live::Owner, cx: &mut App) -> Watch {
    let task = owner.session;
    let browser = crate::browser_live::watch(owner, cx);
    let global = global(cx);
    Watch {
        services: Some(Arc::new(Services(global.services.clone(), task))),
        builds: Some(Arc::new(Builds(global.builds.clone()))),
        browser: Some(browser),
    }
}

/// Where a task's services are reported, with the task (its session).
struct Services(smol::channel::Sender<(ServiceFeed, EntityId)>, EntityId);

impl ServiceWatch for Services {
    fn started(&self, service: ServiceFeed) {
        let _ = self.0.send_blocking((service, self.1));
    }
}

struct Builds(smol::channel::Sender<BuildRequest>);

impl BuildWatch for Builds {
    fn scope(&self, root: &Path) -> Scope {
        let (reply, answer) = mpsc::channel();
        if self.0.send_blocking(BuildRequest::Scope { root: root.to_path_buf(), reply }).is_err() {
            return Scope::default();
        }
        answer.recv_timeout(SCOPE_WAIT).unwrap_or_default()
    }

    fn started(&self, job: Job, root: &Path, command: &str) -> Option<BuildMirror> {
        let (sender, events) = smol::channel::unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        let request = BuildRequest::Started {
            job,
            root: root.to_path_buf(),
            command: command.to_owned(),
            events,
            stop: stop.clone(),
        };
        self.0.send_blocking(request).ok()?;
        Some(BuildMirror { events: sender, stop })
    }
}
