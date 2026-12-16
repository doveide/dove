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
use serde_json::Value;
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
    /// The debug servers the debugger tools may start, by name. Empty: the
    /// debugger tools are off and answer so.
    pub debug_targets: Vec<DebugTarget>,
    /// Patched copies are written here (and moved where the user asks);
    /// `None`: `patch_write` is off.
    pub patch_output: Option<PathBuf>,
}

/// A debug server a client may start by name: Zword runs exactly `command`
/// (no shell, the program an absolute path) and speaks the GDB remote
/// protocol over its standard input and output, so the command is a
/// gdbserver started with `-` (e.g. `wsl.exe gdbserver - /bin/tar -tf
/// sample.tar`). A client can't change a word of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugTarget {
    /// 1 to 32 letters, digits, `.`, `_` and `-`.
    pub name: String,
    pub command: Vec<String>,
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

struct EngineState {
    config: Config,
    servers: HashMap<Vec<PathBuf>, Weak<Server>>,
}

/// Zword servers inside this process, sharing one store.
pub struct Engine {
    runtime: Runtime,
    folder: PathBuf,
    state: Mutex<EngineState>,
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
        static ENGINE: LazyLock<Engine> = LazyLock::new(|| {
            let root = paths::root();
            // Patched copies are written by Zword into dove's own folder,
            // then moved where the user saves them.
            let config = Config { patch_output: Some(paths::patches(&root)), ..Config::default() };
            Engine::new(root, config)
        });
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
        Engine { runtime, folder, state: Mutex::new(EngineState { config, servers: HashMap::new() }), swept: AtomicBool::new(false) }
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

    /// The configuration servers started from now on use. A server keeps
    /// the flags it started with (Zword reads its operator policy once), so
    /// after a change the running servers are let go: the next connection
    /// starts a new one, while the old ones serve the connections they have
    /// until those end. The store takes both (its writers lock it, as the
    /// worker processes do). True when the configuration changed: clients
    /// that want the new one (debug targets, memory limit) reconnect.
    pub fn configure(&self, config: Config) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.config == config {
            return false;
        }
        state.config = config;
        state.servers.clear();
        true
    }

    pub fn config(&self) -> Config {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).config.clone()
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
        let server_and_start = self.server_and_start(project);
        let runtime = self.handle();
        let inbox = self.inbox();
        let sweep = !self.swept.swap(true, Ordering::Relaxed);
        async move {
            let (server, start) = server_and_start?;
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

    /// Write patch set `set` of the stored binary `binary_id` as a new file
    /// `out` the user chose (refused when one exists), through the server
    /// for `project`; the answer is `patch_write`'s (`written`, the notes on
    /// checksums and signatures). The file is the stored original with the
    /// set's bytes; the file on disk is never read or touched.
    pub fn write_patched_copy(
        &self,
        project: Option<&Path>,
        binary_id: &str,
        set: &str,
        out: &Path,
    ) -> impl Future<Output = Result<Value>> + Send + 'static {
        let server_and_start = self.server_and_start(project);
        let runtime = self.handle();
        let (binary_id, set, out) = (binary_id.to_owned(), set.to_owned(), out.to_path_buf());
        async move {
            let (server, start) = server_and_start?;
            runtime
                .spawn(async move {
                    let host = server.host(start).await?;
                    host.write_patched_copy(&binary_id, &set, &out).await
                })
                .await
                .map_err(|error| anyhow!("the binary analysis engine stopped: {error}"))?
        }
    }

    /// Atomically resolve or create the server for `project` and pair it with
    /// the matching `Start` configuration under a single lock so `configure()`
    /// cannot race between server lookup and config snapshot.
    fn server_and_start(&self, project: Option<&Path>) -> Result<(Arc<Server>, Start)> {
        let mut roots = Vec::with_capacity(2);
        // The project first: Zword tries the roots in order, so a relative
        // path names a file of the project.
        if let Some(project) = project.filter(|project| project.is_dir()) {
            roots.push(std::fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf()));
        }
        let inbox = self.inbox();
        roots.push(std::fs::canonicalize(&inbox).unwrap_or(inbox));
        let (server, config) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.servers.retain(|_, server| server.strong_count() > 0);
            let server = if let Some(server) = state.servers.get(&roots).and_then(Weak::upgrade) {
                server
            } else {
                let server = Arc::new(Server { roots: roots.clone(), host: OnceCell::new() });
                state.servers.insert(roots, Arc::downgrade(&server));
                server
            };
            (server, state.config.clone())
        };
        let start = self.start(&server.roots, config)?;
        Ok((server, start))
    }

    /// The server's `zword-mcp` arguments and its workers' command.
    fn start(&self, roots: &[PathBuf], config: Config) -> Result<Start> {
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
        if !config.debug_targets.is_empty() {
            args.push("--enable-debugger".into());
            for target in &config.debug_targets {
                let command = serde_json::to_string(&target.command).context("writing a debug target's command")?;
                args.extend(["--debug-profile".into(), format!("{}={command}", target.name).into()]);
            }
        }
        if let Some(dir) = &config.patch_output {
            // Zword wants it to exist; it checks the rest (outside the
            // store, no dot-folder below a root).
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            args.extend(["--patch-output-dir".into(), dir.into()]);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A changed configuration lets the running servers go, so the next
    /// connection starts one with the new flags; the same one keeps them.
    #[test]
    fn a_changed_configuration_starts_new_servers() {
        let folder = std::env::temp_dir().join(format!("dove-binary-configure-{}", std::process::id()));
        let engine = Engine::new(folder.clone(), Config::default());
        let first = engine.server_and_start(None).unwrap().0;
        assert!(Arc::ptr_eq(&first, &engine.server_and_start(None).unwrap().0), "one server per set of roots");
        assert!(!engine.configure(Config::default()), "nothing changed");
        assert!(Arc::ptr_eq(&first, &engine.server_and_start(None).unwrap().0), "an unchanged configuration keeps the server");
        let debugging = Config {
            debug_targets: vec![DebugTarget { name: "gdb".into(), command: vec!["/usr/bin/gdbserver".into(), "-".into()] }],
            ..Config::default()
        };
        assert!(engine.configure(debugging.clone()), "the debug targets changed");
        assert!(!Arc::ptr_eq(&first, &engine.server_and_start(None).unwrap().0), "the next connection gets a new server");
        assert_eq!(engine.config(), debugging);
        let _ = std::fs::remove_dir_all(folder);
    }

    /// The flags a configuration gives Zword: the debugger with each target
    /// as a profile, and the patch folder (created).
    #[test]
    fn debug_targets_and_the_patch_folder_become_flags() {
        let folder = std::env::temp_dir().join(format!("dove-binary-flags-{}", std::process::id()));
        let patches = folder.join("patches");
        let config = Config {
            debug_targets: vec![DebugTarget {
                name: "wsl-tar".into(),
                command: vec!["C:\\Windows\\System32\\wsl.exe".into(), "gdbserver".into(), "-".into()],
            }],
            patch_output: Some(patches.clone()),
            worker_program: Some(PathBuf::from("dove")),
            ..Config::default()
        };
        let engine = Engine::new(folder.clone(), config);
        let start = engine.start(&[folder.join("inbox")], engine.config()).unwrap();
        let args: Vec<String> = start.args.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let at = |flag: &str| args.iter().position(|arg| arg == flag).unwrap_or_else(|| panic!("no {flag} in {args:?}"));
        assert_eq!(args[at("--debug-profile") + 1], r#"wsl-tar=["C:\\Windows\\System32\\wsl.exe","gdbserver","-"]"#);
        assert!(args.contains(&"--enable-debugger".to_owned()));
        assert_eq!(args[at("--patch-output-dir") + 1], patches.to_string_lossy());
        assert!(patches.is_dir(), "Zword wants the folder to exist");
        let plain = Engine::new(folder.clone(), Config { worker_program: Some(PathBuf::from("dove")), ..Config::default() });
        let args = plain.start(&[folder.join("inbox")], plain.config()).unwrap().args;
        assert!(!args.iter().any(|arg| arg == "--enable-debugger" || arg == "--patch-output-dir"), "{args:?}");
        let _ = std::fs::remove_dir_all(folder);
    }
}
