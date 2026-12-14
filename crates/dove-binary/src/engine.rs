//! The engine: Zword servers inside dove, one per set of import roots.

use std::{
    collections::HashMap,
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use tokio::{io::DuplexStream, runtime::Runtime, sync::OnceCell};
use zword::server::embed::{Host, WorkerCommand};

use crate::{paths, stage, worker};

/// What an in-memory stream between a client and a server holds before its
/// writer waits.
const STREAM_BYTES: usize = 256 * 1024;

/// Stack of the engine's threads. The tools that run in dove's process are
/// light, but with [`Config::in_process`] the analysis runs on them too, and
/// Zword gives its own analysis threads 32 MiB.
const STACK_BYTES: usize = 32 * 1024 * 1024;

/// Inbox copies older than this are left over from a dove that ended
/// without removing them.
const STALE_COPIES: Duration = Duration::from_secs(24 * 3600);

/// How servers run. A server keeps the configuration it started with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Analysis worker processes per server, the most concurrent analysis
    /// calls; `None`: Zword's default (4).
    pub workers: Option<usize>,
    /// Memory limit of each worker in MiB; `None`: half of physical memory
    /// shared by the workers, 1 to 4 GiB each.
    pub worker_memory_mb: Option<u64>,
    /// Where PDBs are found (`srv*CACHE*URL` entries and folders, as
    /// `_NT_SYMBOL_PATH`); `None`: `ZWORD_SYMBOL_PATH`, then
    /// `_NT_SYMBOL_PATH`.
    pub symbol_path: Option<String>,
    /// Run the analysis on the engine's own threads instead of worker
    /// processes. For tests: a file that crashes a parser takes the whole
    /// process down.
    pub in_process: bool,
    /// The program started as a worker; `None`: this process's executable.
    pub worker_program: Option<PathBuf>,
}

/// The tools a client is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tools {
    /// Zword's compact set, for agents: about twenty direct tools, and
    /// `discover_tools` and `invoke_tool` for the rest.
    Compact,
    /// Every tool directly, for the Binary view.
    Full,
}

/// Zword servers inside this process, sharing one store.
pub struct Engine {
    runtime: Runtime,
    folder: PathBuf,
    config: Mutex<Config>,
    servers: Mutex<HashMap<Vec<PathBuf>, Weak<Server>>>,
    /// The inbox was cleared of stale copies.
    swept: AtomicBool,
}

/// One server. Connections and clients hold it; when the last is gone the
/// server stops, and its worker processes with it.
struct Server {
    roots: Vec<PathBuf>,
    host: OnceCell<Host>,
}

/// How a server starts.
struct Start {
    /// `zword-mcp` arguments.
    args: Vec<OsString>,
    worker: WorkerCommand,
    /// Zword's state folder.
    state: PathBuf,
}

impl Engine {
    /// The engine of this process, in dove's binary analysis folder
    /// ([`paths::root`]).
    pub fn global() -> &'static Engine {
        static ENGINE: LazyLock<Engine> = LazyLock::new(|| Engine::new(paths::root(), Config::default()));
        &ENGINE
    }

    /// An engine keeping its store, inbox and state in `folder`. A process
    /// has one state folder: servers of engines with different folders
    /// fail to start once the first has read its key.
    pub fn new(folder: PathBuf, config: Config) -> Engine {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("dove-binary")
            .thread_stack_size(STACK_BYTES)
            .enable_all()
            .build()
            .expect("starting the binary analysis runtime");
        Engine { runtime, folder, config: Mutex::new(config), servers: Mutex::default(), swept: AtomicBool::new(false) }
    }

    /// The folder of the store, the inbox and the state.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// The folder files opened from outside a project are copied to
    /// ([`crate::stage::stage`]); every server imports from it.
    pub fn inbox(&self) -> PathBuf {
        paths::inbox(&self.folder)
    }

    /// The configuration servers started from now on use.
    pub fn configure(&self, config: Config) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The runtime the servers and the clients' calls run on.
    pub(crate) fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    /// Connect a client to the server for `project` (when it is a local
    /// folder) and the inbox, starting it if none runs: the client's end of
    /// an in-memory stream speaking MCP, offering `tools`. The future may be
    /// awaited on any executor.
    pub fn connect(&self, project: Option<&Path>, tools: Tools) -> impl Future<Output = Result<DuplexStream>> + Send + 'static {
        let server = self.server(project);
        let start = self.start(&server.roots);
        let runtime = self.handle();
        let inbox = self.inbox();
        let sweep = !self.swept.swap(true, Ordering::Relaxed);
        async move {
            let start = start?;
            let starting = server.clone();
            let host = runtime
                .spawn(async move {
                    if sweep {
                        let _ = tokio::task::spawn_blocking(move || stage::sweep(&inbox, STALE_COPIES)).await;
                    }
                    starting.host(start).await
                })
                .await
                .map_err(|error| anyhow!("the binary analysis engine stopped: {error}"))??;
            let (client, ours) = tokio::io::duplex(STREAM_BYTES);
            runtime.spawn(async move {
                // The server stays up while a connection holds it.
                let _server = server;
                if let Err(error) = host.serve(ours, tools == Tools::Full).await {
                    log::debug!("binary analysis: a connection ended: {error:#}");
                }
            });
            Ok(client)
        }
    }

    /// The server for these roots: the running one, or a new one that
    /// starts with its first connection.
    fn server(&self, project: Option<&Path>) -> Arc<Server> {
        let mut roots = Vec::with_capacity(2);
        // The project first: Zword tries the roots in order, so a relative
        // path names a file of the project.
        if let Some(project) = project.filter(|project| project.is_dir()) {
            roots.push(std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf()));
        }
        let inbox = self.inbox();
        roots.push(std::fs::canonicalize(&inbox).unwrap_or(inbox));
        let mut servers = self.servers.lock().unwrap_or_else(PoisonError::into_inner);
        servers.retain(|_, server| server.strong_count() > 0);
        if let Some(server) = servers.get(&roots).and_then(Weak::upgrade) {
            return server;
        }
        let server = Arc::new(Server { roots: roots.clone(), host: OnceCell::new() });
        servers.insert(roots, Arc::downgrade(&server));
        server
    }

    /// The server's `zword-mcp` arguments and its workers' command.
    fn start(&self, roots: &[PathBuf]) -> Result<Start> {
        let config = self.config();
        let mut args: Vec<OsString> =
            vec!["--store".into(), paths::store(&self.folder).into(), "--no-local-session".into(), "--tools".into(), "compact".into()];
        for root in roots {
            args.extend(["--import-root".into(), root.into()]);
        }
        if let Some(workers) = config.workers {
            args.extend(["--workers".into(), workers.to_string().into()]);
        }
        if let Some(megabytes) = config.worker_memory_mb {
            args.extend(["--worker-memory-mb".into(), megabytes.to_string().into()]);
        }
        if let Some(path) = config.symbol_path {
            args.extend(["--symbol-path".into(), path.into()]);
        }
        if config.in_process {
            args.push("--in-process".into());
        }
        let program = match config.worker_program {
            Some(program) => program,
            None => std::env::current_exe().context("locating dove's executable for the analysis workers")?,
        };
        let state = paths::state(&self.folder);
        let worker = WorkerCommand { program, args: vec![worker::SWITCH.into(), worker::STATE_DIR.into(), state.clone().into()] };
        Ok(Start { args, worker, state })
    }
}

impl Server {
    async fn host(&self, start: Start) -> Result<Host> {
        self.host
            .get_or_try_init(|| async move {
                // The inbox; a project folder exists already.
                let roots = self.roots.clone();
                tokio::task::spawn_blocking(move || -> Result<()> {
                    for root in &roots {
                        std::fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
                    }
                    Ok(())
                })
                .await
                .map_err(|error| anyhow!("creating binary inbox failed: {error}"))??;
                zword::store::trust::use_state_directory(&start.state)?;
                Host::start(start.args, start.worker).await
            })
            .await
            .cloned()
    }
}
