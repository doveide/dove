//! Installing, updating and removing language servers (and Node.js, which
//! the npm ones run on) in dove's own folder, when the user asks: from a
//! file pane's install bar or Settings › Toolchains. Never on its own.
//!
//! One job runs per install folder (JSON, CSS and HTML share theirs), on a
//! background thread, reporting progress; when it ends the language
//! servers are looked for again ([`LspStore::refresh`]), so a file waiting
//! for its server gets it. A failed job keeps its reason for the bar and
//! the page to show, with Retry.
//!
//! Which languages not to ask about lives in the settings
//! (`language_servers.<id>.dont_ask`); a bar closed with its X stays closed
//! for the session.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dove_lsp::{
    LanguageServer,
    install::{self, Http, Progress},
    locate::{self, Machine},
    registry::{Language, Server, registry},
};
use gpui_kit::*;

use super::store;
use crate::toolchains;

/// How long a stopped server's process may take to end before its files
/// are replaced or removed anyway.
const STOP_WAIT: Duration = Duration::from_secs(5);

/// The install folder name Node.js goes in.
pub const NODE: &str = install::NODE_DIR;

/// One install, update or removal.
pub enum Job {
    Running {
        /// What it is doing: "Installing", "Updating", "Removing".
        verb: &'static str,
        progress: Progress,
        cancel: Arc<AtomicBool>,
        _task: Task<()>,
    },
    Failed {
        verb: &'static str,
        reason: String,
    },
}

/// The language servers being installed, and what the user said about
/// asking.
pub struct Installs {
    /// By install folder name ([`Server::install_dir_name`], or [`NODE`]).
    jobs: HashMap<String, Job>,
    /// Languages whose install bar was closed this session.
    dismissed: HashSet<String>,
    /// Languages the user said not to ask about again.
    dont_ask: HashSet<String>,
}

/// What [`Installs`] tells its observers.
pub enum InstallsEvent {
    /// An install, update or removal ended (well or not).
    Finished,
}

impl EventEmitter<InstallsEvent> for Installs {}

struct InstallsGlobal(Entity<Installs>);

impl Global for InstallsGlobal {}

/// The app's installs (created on first use).
pub fn installs(cx: &mut App) -> Entity<Installs> {
    if let Some(global) = cx.try_global::<InstallsGlobal>() {
        return global.0.clone();
    }
    let dont_ask =
        crate::settings::language_servers().into_iter().filter(|(_, settings)| settings.dont_ask).map(|(language, _)| language).collect();
    let installs = cx.new(|_| Installs { jobs: HashMap::new(), dismissed: HashSet::new(), dont_ask });
    cx.set_global(InstallsGlobal(installs.clone()));
    installs
}

/// The installs, if anything asked for them yet.
#[cfg(automation)]
pub fn try_installs(cx: &App) -> Option<&Entity<Installs>> {
    cx.try_global::<InstallsGlobal>().map(|global| &global.0)
}

/// The install folder `server` goes in.
pub fn folder(server: &Server) -> &str {
    server.install_dir_name().unwrap_or(&server.id)
}

impl Installs {
    /// The job on `folder`, if any.
    pub fn job(&self, folder: &str) -> Option<&Job> {
        self.jobs.get(folder)
    }

    /// Whether the install bar for `language` should show.
    pub fn asks(&self, language: &Language) -> bool {
        !self.dismissed.contains(&language.id) && !self.dont_ask.contains(&language.id)
    }

    /// Close `language`'s install bar for the session.
    pub fn dismiss(&mut self, language: &Language, cx: &mut Context<Self>) {
        self.dismissed.insert(language.id.clone());
        cx.notify();
    }

    /// Don't offer to install `language`'s server again (until Settings says
    /// otherwise).
    pub fn never_ask(&mut self, language: &Language, cx: &mut Context<Self>) {
        self.set_dont_ask(&language.id, true, cx);
    }

    /// Save whether to ask about `language`.
    pub fn set_dont_ask(&mut self, language: &str, dont_ask: bool, cx: &mut Context<Self>) {
        if dont_ask {
            self.dont_ask.insert(language.to_owned());
        } else {
            self.dont_ask.remove(language);
            self.dismissed.remove(language);
        }
        let mut servers = crate::settings::language_servers();
        let entry = servers.entry(language.to_owned()).or_default();
        entry.dont_ask = dont_ask;
        if entry.is_default() {
            servers.remove(language);
        }
        let value = (!servers.is_empty()).then(|| serde_json::to_value(&servers).ok()).flatten();
        crate::settings::store::set(crate::pages::settings::editor::LANGUAGE_SERVERS_ID, &crate::settings::store::Scope::User, value, cx);
        cx.notify();
    }

    /// Install (or update to the registry's version) `server` into dove's
    /// folder, Node.js first when it needs it.
    pub fn install(&mut self, server: &'static Server, cx: &mut Context<Self>) {
        let folder = folder(server).to_owned();
        let verb = if self.has_install(server) { "Updating" } else { "Installing" };
        self.run(folder.clone(), verb, cx, move |progress, cancel| {
            let which = dove_os::paths::find_program;
            let machine = Machine::current(&which);
            let plan =
                install::plan(registry(), server, &machine).map_err(|blocked| format!("{} can't be installed: {blocked}", server.id))?;
            install::execute(&plan, server, &Http, progress, cancel).map_err(|err| format!("{err:#}"))?;
            install::prune(&plan.servers, &plan.name, &plan.version);
            Ok(plan.servers.join(&plan.name))
        });
    }

    /// Install Node.js into dove's folder.
    pub fn install_node(&mut self, cx: &mut Context<Self>) {
        self.run(NODE.to_owned(), "Installing", cx, move |progress, cancel| {
            let servers = install::servers_dir().ok_or("there's no local data folder to install into")?;
            install::install_node(registry(), &servers, &Http, progress, cancel).map_err(|err| format!("{err:#}"))?;
            Ok(servers.join(NODE))
        });
    }

    /// Remove dove's install of `server` (every server sharing its folder
    /// goes with it).
    pub fn remove(&mut self, server: &'static Server, cx: &mut Context<Self>) {
        self.remove_folder(folder(server).to_owned(), cx);
    }

    /// Remove dove's Node.js.
    pub fn remove_node(&mut self, cx: &mut Context<Self>) {
        self.remove_folder(NODE.to_owned(), cx);
    }

    fn remove_folder(&mut self, folder: String, cx: &mut Context<Self>) {
        let name = folder.clone();
        self.run(folder, "Removing", cx, move |progress, _| {
            let servers = install::servers_dir().ok_or("there's no local data folder")?;
            progress(Progress { message: format!("Removing {}", servers.join(&name).display()), fraction: None });
            install::remove(&servers, &name).map_err(|err| format!("{err:#}"))?;
            Ok(servers.join(&name))
        });
    }

    /// Stop the job on `folder`.
    pub fn cancel(&mut self, folder: &str, cx: &mut Context<Self>) {
        if let Some(Job::Running { cancel, .. }) = self.jobs.get(folder) {
            cancel.store(true, Ordering::SeqCst);
        }
        cx.notify();
    }

    /// Forget a failed job on `folder` (its message was read).
    pub fn clear(&mut self, folder: &str, cx: &mut Context<Self>) {
        if matches!(self.jobs.get(folder), Some(Job::Failed { .. })) {
            self.jobs.remove(folder);
            cx.notify();
        }
    }

    /// The jobs, for the automation's `state`.
    #[cfg(automation)]
    pub fn automation_state(&self) -> Vec<serde_json::Value> {
        let mut jobs: Vec<serde_json::Value> = self
            .jobs
            .iter()
            .map(|(folder, job)| match job {
                Job::Running { verb, progress, .. } => serde_json::json!({
                    "folder": folder, "verb": verb, "running": true,
                    "message": progress.message, "fraction": progress.fraction,
                }),
                Job::Failed { verb, reason } => serde_json::json!({
                    "folder": folder, "verb": verb, "running": false, "failed": reason,
                }),
            })
            .collect();
        jobs.sort_by(|a, b| a["folder"].as_str().cmp(&b["folder"].as_str()));
        jobs
    }

    /// Whether dove has an install of `server` (of any version).
    fn has_install(&self, server: &Server) -> bool {
        install::servers_dir().is_some_and(|servers| !install::installed(&servers, folder(server)).is_empty())
    }

    /// Run `work` for `folder` on a background thread: the servers running
    /// from the folder are stopped first (their files can't be replaced on
    /// Windows while they run), and looked for again when it ends.
    fn run(
        &mut self,
        folder: String,
        verb: &'static str,
        cx: &mut Context<Self>,
        work: impl FnOnce(&mut dyn FnMut(Progress), &AtomicBool) -> Result<PathBuf, String> + Send + 'static,
    ) {
        if matches!(self.jobs.get(&folder), Some(Job::Running { .. })) {
            return;
        }
        let stopped: Vec<LanguageServer> = match install::servers_dir() {
            Some(servers) => {
                let dir = servers.join(&folder);
                store(cx).update(cx, |store, cx| store.stop_running_from(&dir, cx))
            }
            None => Vec::new(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, updates) = smol::channel::unbounded::<Progress>();
        let thread_cancel = cancel.clone();
        let work = cx.background_executor().spawn(async move {
            for server in &stopped {
                server.wait_stopped(STOP_WAIT);
            }
            drop(stopped);
            work(&mut |progress| drop(sender.try_send(progress)), &thread_cancel)
        });
        let key = folder.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut progress_cx = cx.clone();
            let progress = {
                let this = this.clone();
                let key = key.clone();
                async move {
                    while let Ok(update) = updates.recv().await {
                        let alive = this.update(&mut progress_cx, |installs, cx| {
                            if let Some(Job::Running { progress, .. }) = installs.jobs.get_mut(&key) {
                                *progress = update;
                                cx.notify();
                            }
                        });
                        if alive.is_err() {
                            break;
                        }
                    }
                }
            };
            // The progress stream ends when the work drops its sender.
            let (result, ()) = smol::future::zip(work, progress).await;
            let _ = this.update(cx, |installs, cx| installs.finished(&key, verb, result, cx));
        });
        self.jobs.insert(
            folder,
            Job::Running { verb, progress: Progress { message: "starting…".to_owned(), fraction: None }, cancel, _task: task },
        );
        cx.notify();
    }

    fn finished(&mut self, folder: &str, verb: &'static str, result: Result<PathBuf, String>, cx: &mut Context<Self>) {
        let changed = match result {
            Ok(dir) => {
                self.jobs.remove(folder);
                Some(dir)
            }
            Err(reason) => {
                log::warn!("{verb} {folder} failed: {reason}");
                let reason = if reason == "cancelled" { "Cancelled.".to_owned() } else { reason };
                self.jobs.insert(folder.to_owned(), Job::Failed { verb, reason });
                install::servers_dir().map(|servers| servers.join(folder))
            }
        };
        store(cx).update(cx, |store, cx| store.refresh(None, changed.as_deref(), cx));
        cx.emit(InstallsEvent::Finished);
        cx.notify();
    }
}

/// What Settings › Toolchains shows for one language.
#[derive(Clone, Debug)]
pub struct LanguageRow {
    pub language: &'static Language,
    /// The server found, where, and its version when known.
    pub found: Option<(&'static Server, locate::Found, Option<String>)>,
    /// The server dove would install, and what that takes.
    pub offer: Option<(&'static Server, Result<install::Plan, install::Blocked>)>,
    /// dove's install is older than the registry's version.
    pub update: Option<String>,
    pub settings: crate::settings::LanguageServerSettings,
}

/// Node.js as the npm-installed servers would run it.
#[derive(Clone, Debug)]
pub struct NodeRow {
    pub found: Option<locate::Found>,
    pub version: Option<String>,
    /// Whether dove can install it here.
    pub installable: bool,
}

/// Look for every language's server and Node.js, for the Toolchains page.
/// Blocking: it looks through folders and runs version probes.
pub fn survey() -> (Vec<LanguageRow>, NodeRow) {
    let which = dove_os::paths::find_program;
    let machine = Machine::current(&which);
    let settings = crate::settings::language_servers();
    let rows = registry()
        .languages
        .iter()
        .map(|language| {
            let settings = settings.get(&language.id).cloned().unwrap_or_default();
            let custom = locate::Custom { path: settings.path.clone(), args: settings.args.clone() };
            let found = locate::locate(registry(), language, &machine, &custom).and_then(|found| {
                let server = registry().server(&found.server)?;
                let version = match &found.origin {
                    locate::Origin::Managed { version } => Some(version.clone()),
                    _ => server
                        .version_args
                        .as_ref()
                        .and_then(|args| (machine.run)(&found.program, args))
                        .and_then(|output| toolchains::parse_version(&output)),
                };
                Some((server, found, version))
            });
            let update = found.as_ref().and_then(|(server, found, version)| match &found.origin {
                locate::Origin::Managed { .. } => {
                    server.pinned_version().filter(|pinned| Some(*pinned) != version.as_deref()).map(str::to_owned)
                }
                _ => None,
            });
            let offer = super::offer(language, &machine);
            LanguageRow { language, found, offer, update, settings }
        })
        .collect();
    let node = locate::node(registry(), &machine);
    let version = node.as_ref().and_then(|found| match &found.origin {
        locate::Origin::Managed { version } => Some(version.clone()),
        _ => (machine.run)(&found.program, &["--version".to_owned()]).map(|out| out.trim().trim_start_matches('v').to_owned()),
    });
    let installable = registry().node.download.contains_key(&machine.platform);
    (rows, NodeRow { found: node, version, installable })
}
