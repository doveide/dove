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
    service::{FeedStatus, ServiceFeed, ServiceWatch, WeakServiceFeed},
};
use dove_build::{BuildEvent, Job, Scope};
use gpui_kit::*;

/// How long a build waits for the UI to say which configuration to use.
const SCOPE_WAIT: Duration = Duration::from_secs(2);

/// Emits [`ServiceStarted`] for the workspaces, and knows the services the
/// agents started (for their cards); notifies when one starts or ends.
#[derive(Default)]
pub struct ServiceTabs {
    services: Vec<WeakServiceFeed>,
}

impl ServiceTabs {
    /// The service with process id `pid`, while anything still holds it.
    pub fn find(&self, pid: u32) -> Option<ServiceFeed> {
        self.services.iter().filter_map(WeakServiceFeed::upgrade).find(|feed| feed.pid() == pid)
    }
}

/// An agent started (or restarted) a service.
pub struct ServiceStarted(pub ServiceFeed);

impl EventEmitter<ServiceStarted> for ServiceTabs {}

enum BuildRequest {
    Scope { root: PathBuf, reply: mpsc::Sender<Scope> },
    Started { job: Job, root: PathBuf, command: String, events: smol::channel::Receiver<BuildEvent>, stop: Arc<AtomicBool> },
}

struct ToolWatchGlobal {
    tabs: Entity<ServiceTabs>,
    services: smol::channel::Sender<ServiceFeed>,
    builds: smol::channel::Sender<BuildRequest>,
}

impl Global for ToolWatchGlobal {}

fn global(cx: &mut App) -> &ToolWatchGlobal {
    if !cx.has_global::<ToolWatchGlobal>() {
        let tabs = cx.new(|_| ServiceTabs::default());
        let (services, started) = smol::channel::unbounded::<ServiceFeed>();
        let (builds, requests) = smol::channel::unbounded::<BuildRequest>();
        let emitter = tabs.clone();
        cx.spawn(async move |cx| {
            while let Ok(feed) = started.recv().await {
                emitter.update(cx, |tabs, cx| {
                    tabs.services.retain(|service| service.upgrade().is_some());
                    tabs.services.push(feed.downgrade());
                    cx.emit(ServiceStarted(feed.clone()));
                    cx.notify();
                });
                // Its card says when it ends.
                let ended = emitter.downgrade();
                cx.spawn(async move |cx| {
                    smol::unblock(move || feed.wait_end()).await;
                    let _ = ended.update(cx, |_, cx| cx.notify());
                })
                .detach();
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

/// The emitter the workspaces subscribe to.
pub fn service_tabs(cx: &mut App) -> Entity<ServiceTabs> {
    global(cx).tabs.clone()
}

/// Where the agent service with process id `pid` is, while anything still
/// holds it (its session runs, or a pane shows it).
pub fn service_status(pid: u32, cx: &App) -> Option<FeedStatus> {
    let global = cx.try_global::<ToolWatchGlobal>()?;
    global.tabs.read(cx).find(pid).map(|feed| feed.status())
}

/// What the agent service with process id `pid` waits for now, as its
/// card's state: asked of the service, so a card drawn when it stopped for
/// a person says so only while it still does.
pub fn service_waits(pid: u32, cx: &App) -> Option<dove_agents::ServiceState> {
    let global = cx.try_global::<ToolWatchGlobal>()?;
    global.tabs.read(cx).find(pid).and_then(|feed| feed.waits())
}

/// What a Flock session started now gives the app to watch.
pub fn watch(cx: &mut App) -> Watch {
    let browser = crate::browser_live::watch(cx);
    let global = global(cx);
    Watch {
        services: Some(Arc::new(Services(global.services.clone()))),
        builds: Some(Arc::new(Builds(global.builds.clone()))),
        browser: Some(browser),
    }
}

struct Services(smol::channel::Sender<ServiceFeed>);

impl ServiceWatch for Services {
    fn started(&self, service: ServiceFeed) {
        let _ = self.0.send_blocking(service);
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
