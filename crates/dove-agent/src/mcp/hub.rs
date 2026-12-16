//! The MCP hub: every server connection of a session, kept on one
//! background thread running an async runtime, behind a synchronous API.
//!
//! Each enabled server gets a supervisor task that connects it and keeps
//! its tools current. A lost server is not chased by a timer: it is
//! reconnected when a call needs it (or Settings › MCP is opened), with a
//! jittered exponential backoff between attempts. A local server that keeps
//! exiting right after it starts is marked failing and left alone until the
//! user retries it or its config changes. (No network-change signal is
//! used: remote servers reconnect on demand the same way.) Calls from tool
//! threads block on the hub's answer while watching the agent's abort
//! signal.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher as _, Hasher as _},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak, mpsc as std_mpsc},
    thread,
    time::{Duration, Instant},
};

use dove_llm::Json;
use rmcp::{
    RoleClient, ServiceError,
    model::{
        CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientRequest, ContentBlock, GetPromptRequestParams,
        PromptMessage, ResourceContents, Role as McpRole, ServerResult,
    },
    service::{Peer, PeerRequestOptions},
};
use serde_json::Map;
use tokio::sync::{mpsc, oneshot};

use super::{
    builtin::Builtins,
    config::{McpServerConfig, McpTransport},
    connect::{self, Connection, Context, Failure, ProgressRoutes, token_key},
    tool::{self, McpTool},
};
use crate::tools::{Tool, ToolCx, ToolOutput};

/// Backoff before a reconnect attempt: a random wait up to
/// `BACKOFF_BASE × 2^(failures − 1)`, at most [`BACKOFF_CAP`].
const BACKOFF_BASE: Duration = Duration::from_millis(250);
const BACKOFF_CAP: Duration = Duration::from_secs(30);
/// A connection that stayed up this long forgives earlier failures.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// A local server that exits within [`QUICK_EXIT`] of starting
/// [`QUICK_EXITS`] times in a row is marked failing.
const QUICK_EXIT: Duration = Duration::from_secs(3);
const QUICK_EXITS: u32 = 3;
/// How long closing one connection may take.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How long an aborted call waits for the hub to confirm the cancel.
const ABORT_GRACE: Duration = Duration::from_secs(3);
/// How long a call waits for a connecting server without a time limit.
const CONNECTING_WAIT: Duration = Duration::from_secs(60);
/// Shutdown bound when the hub is dropped.
const DROP_SHUTDOWN: Duration = Duration::from_secs(3);
const SHUT_DOWN: &str = "the MCP connection was shut down";

/// A server's state as the UI and the agent see it.
#[derive(Clone, Debug, PartialEq)]
pub enum McpStatus {
    Connecting,
    Connected,
    /// Lost (or never reached), with why; dove connects it again when a
    /// call needs it or Settings › MCP is opened.
    Disconnected(String),
    /// A remote server wants a sign-in (Settings › MCP).
    NeedsSignIn,
    /// A local server from a project file waits for the user to allow its
    /// command line (Settings › MCP).
    NeedsApproval,
    /// Failing: left alone until the user retries it or its config
    /// changes. Why, readable by a person.
    Failed(String),
    Disabled,
}

/// Where the hub gets bearer tokens for remote servers. Blocking; called
/// off the async runtime.
pub trait McpAuth: Send + Sync {
    /// The current token for the server at `server_url`, if signed in.
    fn token(&self, server_url: &str) -> Option<String>;
    /// The server refused the token it was given.
    fn rejected(&self, server_url: &str);
    /// A login for the server at `server_url` is stored (it may need a
    /// refresh); nothing is fetched.
    fn signed_in(&self, _server_url: &str) -> bool {
        false
    }
}

/// What subscribers hear.
#[derive(Clone, Debug, PartialEq)]
pub enum McpChange {
    ToolsChanged { server: String },
    Status { server: String, status: McpStatus },
}

/// One tool as the flow editor lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolInfo {
    pub server: String,
    /// The server's own name for it.
    pub name: String,
    pub description: String,
    /// Its input schema.
    pub schema: Json,
}

/// One argument of an MCP prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpPromptArgument {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// One prompt offered by a connected MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpPromptInfo {
    pub server: String,
    pub name: String,
    pub description: String,
    pub arguments: Vec<McpPromptArgument>,
}

/// Messages to a server's supervisor.
pub(super) enum Command {
    /// Connect again now, forgetting earlier failures (a sign-in or
    /// sign-out, the user's Retry, a changed config).
    Reconnect,
    /// A call or Settings › MCP needs the server: connect it if it is
    /// disconnected (not when failing).
    Wake,
    /// The server says its tools changed.
    Relist,
}

pub struct McpHub {
    inner: Arc<Inner>,
}

/// How a tool reaches the hub; calls fail once the hub is gone.
#[derive(Clone)]
pub(crate) struct Caller(Weak<Inner>);

pub(crate) struct Inner {
    state: Mutex<State>,
    changed: Condvar,
    subscribers: Mutex<Vec<smol::channel::Sender<McpChange>>>,
    cx: Arc<Context>,
    worker: Mutex<Option<Worker>>,
    supervisors: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

struct Worker {
    thread: thread::JoinHandle<()>,
    stop: oneshot::Sender<Duration>,
    done: std_mpsc::Receiver<()>,
}

struct State {
    servers: Vec<Server>,
    closed: bool,
    runtime: Option<tokio::runtime::Handle>,
    /// Bumped for every new connection.
    generation: u64,
}

struct Server {
    config: McpServerConfig,
    status: McpStatus,
    /// Its first connect attempt has finished.
    settled: bool,
    /// Connect attempts finished so far (calls wait for the next one).
    attempts: u64,
    tools: Vec<Arc<McpTool>>,
    prompts: Vec<McpPromptInfo>,
    instructions: Option<String>,
    live: Option<Live>,
    commands: Option<mpsc::UnboundedSender<Command>>,
    /// What its newest local process wrote to stderr (kept after it stops).
    log: Option<Arc<Mutex<Vec<String>>>>,
}

#[derive(Clone)]
struct Live {
    peer: Peer<RoleClient>,
    progress: Arc<ProgressRoutes>,
    generation: u64,
}

impl McpHub {
    /// Start connecting `configs`. `roots` are reported to servers (the
    /// first is the project directory); `auth` supplies tokens for remote
    /// servers.
    pub fn start(configs: Vec<McpServerConfig>, roots: Vec<PathBuf>, auth: Option<Arc<dyn McpAuth>>) -> Arc<Self> {
        Self::start_with(configs, roots, auth, Builtins::new())
    }

    /// [`Self::start`], with the app's own servers that the `configs` of
    /// [`McpTransport::Builtin`] name. A config under a name a built-in
    /// server reserves that isn't that built-in is left out (logged), so
    /// its tools can't pass for the built-in's.
    pub fn start_with(configs: Vec<McpServerConfig>, roots: Vec<PathBuf>, auth: Option<Arc<dyn McpAuth>>, builtins: Builtins) -> Arc<Self> {
        let servers: Vec<Server> = configs
            .into_iter()
            .filter(|config| {
                let runs = super::builtin::may_run(config);
                if !runs {
                    log::warn!("MCP server {} is left out: its tools would pass for those of a server dove builds in", config.name);
                }
                runs
            })
            .map(|config| {
                let status = if !config.enabled {
                    McpStatus::Disabled
                } else if config.needs_approval {
                    McpStatus::NeedsApproval
                } else {
                    McpStatus::Connecting
                };
                let settled = status != McpStatus::Connecting;
                Server {
                    config,
                    status,
                    settled,
                    attempts: 0,
                    tools: Vec::new(),
                    prompts: Vec::new(),
                    instructions: None,
                    live: None,
                    commands: None,
                    log: None,
                }
            })
            .collect();
        let any_enabled = servers.iter().any(|server| server.config.enabled);
        let inner = Arc::new(Inner {
            state: Mutex::new(State { servers, closed: false, runtime: None, generation: 0 }),
            changed: Condvar::new(),
            subscribers: Mutex::default(),
            cx: Arc::new(Context { roots, auth, builtins }),
            worker: Mutex::default(),
            supervisors: Mutex::default(),
        });
        if any_enabled && let Err(why) = inner.start_worker() {
            let mut state = inner.lock();
            for server in state.servers.iter_mut().filter(|server| server.status == McpStatus::Connecting) {
                server.status = McpStatus::Failed(format!("the MCP worker couldn't start: {why}"));
                server.settled = true;
            }
            drop(state);
            inner.changed.notify_all();
        }
        Arc::new(Self { inner })
    }

    /// Block until every server settled (connected, failed, waiting for a
    /// sign-in or approval, turned off) or `max` passed.
    pub fn wait_ready(&self, max: Duration) {
        let deadline = Instant::now() + max;
        let mut state = self.inner.lock();
        while !state.closed && !state.servers.iter().all(|server| server.settled) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            state = self.inner.changed.wait_timeout(state, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Every bridged tool, sorted by name (a clash keeps the first by
    /// name, server and tool).
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        self.mcp_tools().into_iter().map(|tool| tool as Arc<dyn Tool>).collect()
    }

    pub(crate) fn mcp_tools(&self) -> Vec<Arc<McpTool>> {
        let state = self.inner.lock();
        if state.closed {
            return Vec::new();
        }
        tool::dedupe(state.servers.iter().flat_map(|server| server.tools.iter().cloned()).collect())
    }

    /// `(server, instructions)` of connected servers that allow them,
    /// sorted by server.
    pub fn instructions(&self) -> Vec<(String, String)> {
        let state = self.inner.lock();
        if state.closed {
            return Vec::new();
        }
        let mut out: Vec<(String, String)> = state
            .servers
            .iter()
            .filter(|server| server.config.instructions && server.status == McpStatus::Connected)
            .filter_map(|server| Some((server.config.name.clone(), server.instructions.clone()?)))
            .collect();
        out.sort();
        out
    }

    /// Every configured server's status, in config order.
    pub fn statuses(&self) -> Vec<(String, McpStatus)> {
        self.inner.lock().servers.iter().map(|server| (server.config.name.clone(), server.status.clone())).collect()
    }

    /// Project servers currently waiting for the user's approval, with their
    /// config and command line, in config order.
    pub fn pending_approvals(&self) -> Vec<(McpServerConfig, String)> {
        self.inner
            .lock()
            .servers
            .iter()
            .filter(|server| server.status == McpStatus::NeedsApproval)
            .filter_map(|server| Some((server.config.clone(), super::config::command_line(&server.config.transport)?)))
            .collect()
    }

    /// The last lines `server`'s local process wrote to stderr, oldest
    /// first (a run's "See its log"); empty for a remote server.
    pub fn log(&self, server: &str) -> Vec<String> {
        let state = self.inner.lock();
        let log = state.servers.iter().find(|found| found.config.name == server).and_then(|found| found.log.clone());
        drop(state);
        log.map(|log| log.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_default()
    }

    /// Every tool with its server's own name, servers in config order and
    /// tools by name.
    pub fn tool_list(&self) -> Vec<McpToolInfo> {
        let state = self.inner.lock();
        if state.closed {
            return Vec::new();
        }
        let mut out = Vec::new();
        for server in &state.servers {
            let mut tools: Vec<McpToolInfo> = server
                .tools
                .iter()
                .map(|tool| {
                    let spec = tool.spec();
                    McpToolInfo {
                        server: server.config.name.clone(),
                        name: tool.mcp_name.clone(),
                        description: spec.description,
                        schema: spec.parameters,
                    }
                })
                .collect();
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            out.extend(tools);
        }
        out
    }

    /// Every prompt offered by connected servers, servers in config order
    /// and prompts by name.
    pub fn prompt_list(&self) -> Vec<McpPromptInfo> {
        let state = self.inner.lock();
        if state.closed {
            return Vec::new();
        }
        let mut out = Vec::new();
        for server in &state.servers {
            if server.status != McpStatus::Connected {
                continue;
            }
            let mut prompts = server.prompts.clone();
            prompts.sort_by(|a, b| a.name.cmp(&b.name));
            out.extend(prompts);
        }
        out
    }

    /// Fetch and render an MCP prompt's messages into plain text for the
    /// agent composer. Blocking; call off the UI thread.
    pub fn get_prompt(
        &self,
        server: &str,
        prompt_name: &str,
        arguments: Option<Map<String, Json>>,
        limit: Duration,
    ) -> Result<String, String> {
        let (peer, handle) = {
            let state = self.inner.lock();
            if state.closed {
                return Err(SHUT_DOWN.to_owned());
            }
            let Some(handle) = state.runtime.clone() else {
                return Err("the MCP runtime is not running".to_owned());
            };
            let Some(entry) = state.servers.iter().find(|entry| entry.config.name == server) else {
                return Err(format!("no MCP server named `{server}` is configured for this project"));
            };
            let Some(live) = &entry.live else {
                return Err(format!("MCP server `{server}` is not connected"));
            };
            (live.peer.clone(), handle)
        };
        let mut params = GetPromptRequestParams::new(prompt_name.to_owned());
        if let Some(args) = arguments
            && !args.is_empty()
        {
            params = params.with_arguments(args);
        }
        let (tx, rx) = std_mpsc::channel::<Result<String, String>>();
        handle.spawn(async move {
            let outcome = match tokio::time::timeout(limit, peer.get_prompt(params)).await {
                Ok(Ok(result)) => Ok(render_prompt_messages(&result.messages)),
                Ok(Err(error)) => Err(human_error(&error.to_string())),
                Err(_) => Err("fetching the MCP prompt timed out".to_owned()),
            };
            let _ = tx.send(outcome);
        });
        rx.recv().unwrap_or_else(|_| Err(SHUT_DOWN.to_owned()))
    }

    /// Run `server`'s tool `tool` (its own name) for a flow node or a
    /// report destination; an error result says why it can't run.
    pub fn call_tool(&self, server: &str, tool: &str, args: Json, cx: &ToolCx) -> ToolOutput {
        let (found, status) = {
            let state = self.inner.lock();
            if state.closed {
                return tool::failure(server, tool, SHUT_DOWN);
            }
            let Some(entry) = state.servers.iter().find(|entry| entry.config.name == server) else {
                return tool::failure(server, tool, "no MCP server of that name is configured for this project");
            };
            (entry.tools.iter().find(|known| known.mcp_name == tool).cloned(), entry.status.clone())
        };
        if let Some(found) = found {
            return found.run(args, cx);
        }
        let why = match status {
            McpStatus::Connected => "the server has no tool of that name".to_owned(),
            McpStatus::NeedsSignIn => "the server needs sign-in (Settings › MCP)".to_owned(),
            McpStatus::NeedsApproval => "the server waits for your approval (Settings › MCP)".to_owned(),
            McpStatus::Failed(reason) => format!("the server is failing: {reason}"),
            McpStatus::Disconnected(reason) => format!("the server isn't connected ({reason}); dove reconnects it on the next call"),
            McpStatus::Disabled => "the server is turned off".to_owned(),
            McpStatus::Connecting => "the server hasn't connected yet".to_owned(),
        };
        tool::failure(server, tool, &why)
    }

    /// Whether this hub runs the servers of the project at `cwd` (its
    /// first root).
    pub fn runs_in(&self, cwd: &std::path::Path) -> bool {
        self.inner.cx.roots.first().is_some_and(|root| root == cwd)
    }

    /// Connect `server` again now, forgetting its earlier failures: after a
    /// sign-in or sign-out, or the user's Retry of a failing server.
    /// Unknown names are ignored.
    pub fn reconnect(&self, server: &str) {
        if let Some(index) = self.inner.index(server) {
            self.inner.send(index, Command::Reconnect);
        }
    }

    /// Settings › MCP was opened with the project's current `configs`:
    /// a server whose config changed is restarted with it (a failing one
    /// too), and a disconnected one is connected again.
    pub fn refresh(&self, configs: &[McpServerConfig]) {
        for config in configs.iter().filter(|config| super::builtin::may_run(config)) {
            let Some(index) = self.inner.index(&config.name) else { continue };
            let changed = {
                let mut state = self.inner.lock();
                let server = &mut state.servers[index];
                let changed = server.config.transport != config.transport || server.config.timeout != config.timeout;
                if changed {
                    server.config.transport = config.transport.clone();
                    server.config.timeout = config.timeout;
                }
                changed
            };
            self.inner.send(index, if changed { Command::Reconnect } else { Command::Wake });
        }
    }

    /// The user allowed `server` (a project's local server waiting for
    /// approval) running `line`: start it, if that is still its command.
    pub fn allow(&self, server: &str, line: &str) {
        let index = {
            let mut state = self.inner.lock();
            let Some(index) = state.servers.iter().position(|entry| entry.config.name == server) else { return };
            let entry = &mut state.servers[index];
            if entry.status != McpStatus::NeedsApproval || super::config::command_line(&entry.config.transport).as_deref() != Some(line) {
                return;
            }
            let root = self.inner.cx.roots.first().map(PathBuf::as_path).unwrap_or_else(|| std::path::Path::new(""));
            entry.config.transport = super::config::expand_transport(&entry.config.transport, root, &|name| std::env::var(name).ok());
            entry.config.needs_approval = false;
            entry.config.trust_hints = matches!(entry.config.transport, McpTransport::Stdio { .. });
            entry.settled = false;
            index
        };
        self.inner.set_status(index, McpStatus::Connecting);
        let handle = self.inner.lock().runtime.clone();
        if let Some(handle) = handle {
            self.inner.spawn_supervisor(index, &handle);
        }
    }

    /// Status and tool changes, from now on, after one status event per
    /// server that already waits for the user's approval (it was never a
    /// change, but someone has to ask).
    pub fn subscribe(&self) -> smol::channel::Receiver<McpChange> {
        let (sender, receiver) = smol::channel::unbounded();
        for (server, status) in self.statuses() {
            if status == McpStatus::NeedsApproval {
                let _ = sender.try_send(McpChange::Status { server, status });
            }
        }
        self.inner.subscribers.lock().unwrap_or_else(PoisonError::into_inner).push(sender);
        receiver
    }

    /// Close every connection (local servers end), waiting at most `max`.
    /// Afterwards there are no tools and every call fails. Idempotent.
    pub fn shutdown(&self, max: Duration) {
        self.inner.shutdown(max);
    }
}

impl Drop for McpHub {
    fn drop(&mut self) {
        self.inner.shutdown(DROP_SHUTDOWN);
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_worker(self: &Arc<Self>) -> Result<(), String> {
        install_crypto_provider();
        let (handle_tx, handle_rx) = std_mpsc::channel();
        let (stop, stop_rx) = oneshot::channel::<Duration>();
        let (done_tx, done) = std_mpsc::channel();
        let inner = self.clone();
        let thread = thread::Builder::new()
            .name("dove-mcp".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = handle_tx.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = handle_tx.send(Ok(runtime.handle().clone()));
                runtime.block_on(async {
                    let max = stop_rx.await.unwrap_or(CLOSE_WAIT);
                    let supervisors = std::mem::take(&mut *inner.supervisors.lock().unwrap_or_else(PoisonError::into_inner));
                    let _ = tokio::time::timeout(max, async {
                        for supervisor in supervisors {
                            let _ = supervisor.await;
                        }
                    })
                    .await;
                });
                drop(inner);
                runtime.shutdown_timeout(Duration::from_millis(200));
                let _ = done_tx.send(());
            })
            .map_err(|error| error.to_string())?;
        let handle = handle_rx.recv().map_err(|_| "the MCP thread stopped".to_owned())??;
        *self.worker.lock().unwrap_or_else(PoisonError::into_inner) = Some(Worker { thread, stop, done });
        let startable: Vec<usize> = {
            let mut state = self.lock();
            state.runtime = Some(handle.clone());
            state.servers.iter().enumerate().filter(|(_, server)| server.status == McpStatus::Connecting).map(|(index, _)| index).collect()
        };
        for index in startable {
            self.spawn_supervisor(index, &handle);
        }
        Ok(())
    }

    fn spawn_supervisor(self: &Arc<Self>, index: usize, handle: &tokio::runtime::Handle) {
        let (commands, receiver) = mpsc::unbounded_channel();
        let weak = commands.downgrade();
        {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.servers[index].commands = Some(commands);
        }
        let task = handle.spawn(supervise(self.clone(), index, receiver, weak));
        self.supervisors.lock().unwrap_or_else(PoisonError::into_inner).push(task);
    }

    fn shutdown(&self, max: Duration) {
        {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.closed = true;
            for server in &mut state.servers {
                server.commands = None;
                server.live = None;
                server.tools.clear();
                server.instructions = None;
            }
        }
        self.changed.notify_all();
        let Some(worker) = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        let _ = worker.stop.send(max);
        match worker.done.recv_timeout(max + Duration::from_millis(500)) {
            Ok(()) => {
                let _ = worker.thread.join();
            }
            Err(_) => log::warn!("MCP servers didn't close within {} ms; left to finish on their own", max.as_millis()),
        }
    }

    fn publish(&self, change: McpChange) {
        self.subscribers.lock().unwrap_or_else(PoisonError::into_inner).retain(|sender| sender.try_send(change.clone()).is_ok());
    }

    /// Set `index`'s status (published when it changed).
    fn set_status(&self, index: usize, status: McpStatus) {
        self.update(index, |server| server.status = status);
    }

    /// Set `index`'s status at the end of a connect attempt.
    fn settle(&self, index: usize, status: McpStatus) {
        self.update(index, |server| {
            server.status = status;
            server.settled = true;
            server.attempts += 1;
        });
    }

    fn update(&self, index: usize, change: impl FnOnce(&mut Server)) {
        let (name, status) = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            let server = &mut state.servers[index];
            let before = server.status.clone();
            change(server);
            let after = server.status.clone();
            (server.config.name.clone(), (before != after).then_some(after))
        };
        self.changed.notify_all();
        if let Some(status) = status {
            self.publish(McpChange::Status { server: name, status });
        }
    }

    fn config(&self, index: usize) -> McpServerConfig {
        self.lock().servers[index].config.clone()
    }

    fn status(&self, index: usize) -> McpStatus {
        self.lock().servers[index].status.clone()
    }

    /// A new connection: its tools, instructions and peer go live.
    fn connected(self: &Arc<Self>, index: usize, connection: &Connection) {
        let name = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            state.generation += 1;
            let generation = state.generation;
            let caller = Caller(Arc::downgrade(self));
            let server = &mut state.servers[index];
            server.tools = bridge(&server.config, &connection.tools, &caller);
            server.prompts = convert_prompts(&server.config.name, &connection.prompts);
            server.instructions = connection.instructions.clone();
            server.live = Some(Live { peer: connection.peer.clone(), progress: connection.progress.clone(), generation });
            server.config.name.clone()
        };
        self.settle(index, McpStatus::Connected);
        self.publish(McpChange::ToolsChanged { server: name });
    }

    /// The connection is gone; tools stay listed while it reconnects.
    fn lost(&self, index: usize) {
        self.update(index, |server| server.live = None);
    }

    fn set_tools(self: &Arc<Self>, index: usize, tools: &[Json], prompts: Option<&[rmcp::model::Prompt]>) {
        let name = {
            let mut state = self.lock();
            if state.closed {
                return;
            }
            let caller = Caller(Arc::downgrade(self));
            let server = &mut state.servers[index];
            server.tools = bridge(&server.config, tools, &caller);
            if let Some(prompts) = prompts {
                server.prompts = convert_prompts(&server.config.name, prompts);
            }
            server.config.name.clone()
        };
        self.changed.notify_all();
        self.publish(McpChange::ToolsChanged { server: name });
    }

    fn send(&self, index: usize, command: Command) {
        if let Some(commands) = &self.lock().servers[index].commands {
            let _ = commands.send(command);
        }
    }

    fn index(&self, server: &str) -> Option<usize> {
        self.lock().servers.iter().position(|entry| entry.config.name == server)
    }

    /// The live connection of `server` (newer than `after`). A disconnected
    /// server is asked to connect, once, and waited for; `Err` says why
    /// there is no connection.
    fn ready(&self, server: &str, after: Option<u64>, cx: &ToolCx) -> Result<(Live, tokio::runtime::Handle, Duration), String> {
        let mut state = self.lock();
        let started = Instant::now();
        // The attempt count when this call asked for a connect.
        let mut woke: Option<u64> = None;
        loop {
            if state.closed {
                return Err(SHUT_DOWN.to_owned());
            }
            let Some(entry) = state.servers.iter().find(|entry| entry.config.name == server) else {
                return Err("no MCP server of that name is configured".to_owned());
            };
            let limit = if entry.config.timeout.is_zero() { CONNECTING_WAIT } else { entry.config.timeout };
            let usable = entry.live.as_ref().filter(|live| after.is_none_or(|after| live.generation > after));
            match &entry.status {
                McpStatus::Connected if usable.is_some() => {
                    let live = usable.cloned().expect("checked");
                    let handle = state.runtime.clone().ok_or_else(|| SHUT_DOWN.to_owned())?;
                    return Ok((live, handle, entry.config.timeout));
                }
                McpStatus::Connected | McpStatus::Connecting => {}
                McpStatus::Disconnected(why) => match woke {
                    Some(asked) if entry.attempts > asked => return Err(format!("dove couldn't reconnect: {why}")),
                    Some(_) => {}
                    None => {
                        woke = Some(entry.attempts);
                        if let Some(commands) = &entry.commands {
                            let _ = commands.send(Command::Wake);
                        }
                    }
                },
                McpStatus::NeedsSignIn => return Err("the server needs sign-in (Settings › MCP)".to_owned()),
                McpStatus::NeedsApproval => return Err("the server waits for your approval (Settings › MCP)".to_owned()),
                McpStatus::Failed(reason) => return Err(reason.clone()),
                McpStatus::Disabled => return Err("the server is turned off".to_owned()),
            }
            if cx.abort.is_aborted() {
                return Err("aborted while the server was connecting".to_owned());
            }
            if started.elapsed() >= limit {
                return Err(format!("the server is still connecting after {} s", limit.as_secs()));
            }
            state = self.changed.wait_timeout(state, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Call `tool` of `server` with `args` (already cleaned).
    fn call(&self, tool: &McpTool, args: Map<String, Json>, cx: &ToolCx) -> ToolOutput {
        let (server, tool_name) = (tool.server.as_str(), tool.mcp_name.as_str());
        let mut after = None;
        loop {
            let (live, handle, limit) = match self.ready(server, after, cx) {
                Ok(ready) => ready,
                Err(why) => return tool::failure(server, tool_name, &why),
            };
            match run_call(&live, &handle, tool_name, args.clone(), limit, cx) {
                End::Done(result) => return tool.output(&result),
                End::NotSent if after.is_none() => {
                    // The connection was already closed: wait for the next one.
                    after = Some(live.generation);
                }
                End::NotSent => {
                    return tool::failure(server, tool_name, "the connection closed before the call could be sent");
                }
                End::Dropped => {
                    return tool::failure(
                        server,
                        tool_name,
                        &format!(
                            "`{server}` disconnected in the middle of this call. The call may or may not have taken effect \
                             on the server. dove will reconnect on the next call."
                        ),
                    );
                }
                End::SignIn => {
                    if let Some(index) = self.index(server) {
                        self.send(index, Command::Reconnect);
                    }
                    return tool::failure(
                        server,
                        tool_name,
                        "the server refused dove's login (it needs sign-in, or the login expired); dove is reconnecting it, and Settings › MCP can sign in again",
                    );
                }
                End::TimedOut => {
                    return tool::failure(
                        server,
                        tool_name,
                        &match limit.subsec_millis() {
                            0 => format!("timed out after {} s; the server was told to cancel it", limit.as_secs()),
                            _ => format!("timed out after {} ms; the server was told to cancel it", limit.as_millis()),
                        },
                    );
                }
                End::Aborted => return tool::failure(server, tool_name, "aborted; the server was told to cancel the call"),
                End::Error(why) => return tool::failure(server, tool_name, &why),
                End::Unsupported(what) => {
                    return tool::failure(server, tool_name, &format!("the server {what}, which dove doesn't support"));
                }
                End::Gone => return tool::failure(server, tool_name, SHUT_DOWN),
            }
        }
    }
}

impl Caller {
    pub(crate) fn call(&self, tool: &McpTool, args: Map<String, Json>, cx: &ToolCx) -> ToolOutput {
        match self.0.upgrade() {
            Some(inner) => inner.call(tool, args, cx),
            None => tool::failure(&tool.server, &tool.mcp_name, SHUT_DOWN),
        }
    }

    /// Whether `server` is a remote server dove has a login for.
    pub(crate) fn signed_in(&self, server: &str) -> bool {
        let Some(inner) = self.0.upgrade() else { return false };
        let url =
            inner.lock().servers.iter().find(|known| known.config.name == server).and_then(|known| known.config.url().map(str::to_owned));
        url.zip(inner.cx.auth.as_ref()).is_some_and(|(url, auth)| auth.signed_in(&url))
    }
}

/// How one call ended.
enum End {
    Done(Json),
    /// It never left: the connection was already closed.
    NotSent,
    /// The connection dropped after it was sent.
    Dropped,
    SignIn,
    TimedOut,
    Aborted,
    Error(String),
    Unsupported(&'static str),
    /// The hub stopped under it.
    Gone,
}

/// Send one `tools/call` and wait for it on this (tool) thread, relaying
/// progress and turning an abort or the time limit into a cancellation.
fn run_call(live: &Live, handle: &tokio::runtime::Handle, tool_name: &str, args: Map<String, Json>, limit: Duration, cx: &ToolCx) -> End {
    let (done_tx, done) = std_mpsc::channel::<End>();
    let (progress_tx, progress) = std_mpsc::channel::<String>();
    let (cancel, cancelled) = oneshot::channel::<&'static str>();
    let peer = live.peer.clone();
    let routes = live.progress.clone();
    let tool_name = tool_name.to_owned();
    handle.spawn(async move {
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(CallToolRequestParams::new(tool_name).with_arguments(args)));
        let pending = match peer.send_request_with_option(request, PeerRequestOptions::no_options()).await {
            Ok(pending) => pending,
            Err(ServiceError::TransportClosed) => {
                let _ = done_tx.send(End::NotSent);
                return;
            }
            Err(error) => {
                let _ = done_tx.send(classify_error(error));
                return;
            }
        };
        let id = pending.id.clone();
        let token = token_key(&pending.progress_token);
        routes.register(token.clone(), progress_tx);
        let deadline = async { if limit.is_zero() { std::future::pending::<()>().await } else { tokio::time::sleep(limit).await } };
        let end = tokio::select! {
            response = pending.await_response() => match response {
                Ok(ServerResult::CallToolResult(result)) => match serde_json::to_value(&result) {
                    Ok(json) => End::Done(json),
                    Err(error) => End::Error(format!("the result couldn't be read: {error}")),
                },
                Ok(ServerResult::InputRequiredResult(_)) => End::Unsupported("asked for more input during the call"),
                Ok(ServerResult::CreateTaskResult(_)) => End::Unsupported("turned the call into a background task"),
                Ok(_) => End::Unsupported("answered with something other than a tool result"),
                Err(error) => classify_error(error),
            },
            Ok(reason) = cancelled => {
                let _ = peer.notify_cancelled(CancelledNotificationParam::new(Some(id), Some(reason.to_owned()))).await;
                End::Aborted
            },
            () = deadline => {
                let _ = peer.notify_cancelled(CancelledNotificationParam::new(Some(id), Some("timed out".to_owned()))).await;
                End::TimedOut
            },
        };
        routes.remove(&token);
        let _ = done_tx.send(end);
    });

    let mut cancel = Some(cancel);
    let mut abort_deadline: Option<Instant> = None;
    loop {
        while let Ok(line) = progress.try_recv() {
            (cx.progress)(&format!("{line}\n"));
        }
        match done.recv_timeout(Duration::from_millis(25)) {
            Ok(end) => {
                while let Ok(line) = progress.try_recv() {
                    (cx.progress)(&format!("{line}\n"));
                }
                return end;
            }
            Err(std_mpsc::RecvTimeoutError::Disconnected) => return End::Gone,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                if cx.abort.is_aborted()
                    && let Some(cancel) = cancel.take()
                {
                    let _ = cancel.send("the user aborted the call");
                    abort_deadline = Some(Instant::now() + ABORT_GRACE);
                }
                if abort_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    return End::Aborted;
                }
            }
        }
    }
}

fn classify_error(error: ServiceError) -> End {
    match error {
        ServiceError::McpError(error) => End::Error(format!("{} [{}]", error.message, error.code.0)),
        ServiceError::TransportClosed => End::Dropped,
        ServiceError::Cancelled { .. } => End::Aborted,
        ServiceError::Timeout { .. } => End::TimedOut,
        ServiceError::TransportSend(error) => {
            let chain = connect::error_chain(&error);
            let lower = chain.to_lowercase();
            if lower.contains("auth required") || lower.contains("insufficient scope") || lower.contains("401") || lower.contains("403") {
                End::SignIn
            } else if lower.contains("connect") && (lower.contains("refused") || lower.contains("error sending request")) {
                End::NotSent
            } else {
                End::Error(human_error(&chain))
            }
        }
        other => End::Error(human_error(&other.to_string())),
    }
}

/// The bridged tools of one listing.
fn bridge(config: &McpServerConfig, tools: &[Json], caller: &Caller) -> Vec<Arc<McpTool>> {
    tools.iter().filter_map(|listed| McpTool::new(&config.name, listed, config.trust_hints, caller.clone())).map(Arc::new).collect()
}

/// What a supervisor does next.
enum Mode {
    /// Connect (after the backoff, if earlier attempts failed).
    Connect,
    /// Wait for a call, Settings › MCP or the user to ask for a connect.
    Idle,
    Stop,
}

/// Waits between failed connect attempts: full jitter over an exponential
/// cap.
#[derive(Default)]
struct Backoff {
    failures: u32,
    last_attempt: Option<Instant>,
}

impl Backoff {
    /// The wait before the attempt after `failures` failed ones, for a
    /// uniform random `unit` in [0, 1).
    fn delay(failures: u32, unit: f64) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        let cap = BACKOFF_BASE.saturating_mul(1u32 << (failures - 1).min(16)).min(BACKOFF_CAP);
        cap.mul_f64(unit.clamp(0.0, 1.0))
    }

    /// How long to wait now before the next attempt.
    fn remaining(&self) -> Duration {
        let delay = Self::delay(self.failures, random_unit());
        self.last_attempt.map_or(Duration::ZERO, |last| delay.saturating_sub(last.elapsed()))
    }
}

/// A uniform random number in [0, 1), from a freshly seeded hasher.
fn random_unit() -> f64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(0);
    (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64
}

/// Consecutive exits of a local server soon after it started.
#[derive(Default)]
struct QuickExits {
    count: u32,
}

impl QuickExits {
    /// Record how an attempt that started `lived` ago ended; `true` when the
    /// server should now be marked failing.
    fn record(&mut self, local: bool, exited: bool, lived: Duration) -> bool {
        if local && exited && lived < QUICK_EXIT {
            self.count += 1;
        } else {
            self.count = 0;
        }
        self.count >= QUICK_EXITS
    }
}

/// Why a failing local server is left alone.
fn failing_message(last_error: &str) -> String {
    format!(
        "it exited within {} s of starting {QUICK_EXITS} times in a row (last: {last_error}); fix it, then press Retry in Settings › MCP",
        QUICK_EXIT.as_secs()
    )
}

/// The last non-empty line a local server wrote to stderr.
fn last_stderr(stderr: Option<&Arc<Mutex<Vec<String>>>>) -> Option<String> {
    let tail = stderr?.lock().unwrap_or_else(PoisonError::into_inner);
    tail.iter().rev().find(|line| !line.trim().is_empty()).map(|line| line.trim().to_owned())
}

/// One server's life: connect when asked, serve, and record why it went
/// down, until the hub stops.
async fn supervise(
    inner: Arc<Inner>,
    index: usize,
    mut commands: mpsc::UnboundedReceiver<Command>,
    weak: mpsc::WeakUnboundedSender<Command>,
) {
    let cx = inner.cx.clone();
    let mut backoff = Backoff::default();
    let mut quick = QuickExits::default();
    let mut legacy_sse = false;
    let mut mode = Mode::Connect;
    loop {
        mode = match mode {
            Mode::Stop => return,
            Mode::Idle => match commands.recv().await {
                None => Mode::Stop,
                Some(Command::Reconnect) => {
                    backoff = Backoff::default();
                    quick = QuickExits::default();
                    Mode::Connect
                }
                Some(Command::Wake) if matches!(inner.status(index), McpStatus::Disconnected(_)) => Mode::Connect,
                Some(_) => Mode::Idle,
            },
            Mode::Connect => {
                let wait = backoff.remaining();
                if !wait.is_zero() {
                    match sleep_or_command(wait, &mut commands).await {
                        Some(Mode::Stop) => {
                            mode = Mode::Stop;
                            continue;
                        }
                        Some(_) => {
                            backoff = Backoff::default();
                            quick = QuickExits::default();
                        }
                        None => {}
                    }
                }
                let config = inner.config(index);
                let local = matches!(config.transport, McpTransport::Stdio { .. });
                inner.set_status(index, McpStatus::Connecting);
                backoff.last_attempt = Some(Instant::now());
                let started = Instant::now();
                match connect_server(&config, &cx, &weak, &mut legacy_sse).await {
                    Ok(connection) => {
                        let stderr = connection.stderr.clone();
                        if stderr.is_some() {
                            inner.update(index, |server| server.log = stderr.clone());
                        }
                        match serve(&inner, index, connection, &mut commands, &config).await {
                            Served::Stop => Mode::Stop,
                            Served::Reconnect => {
                                backoff = Backoff::default();
                                quick = QuickExits::default();
                                Mode::Connect
                            }
                            Served::Dropped { why, up } => {
                                if up >= STABLE_AFTER {
                                    backoff = Backoff::default();
                                } else {
                                    backoff.failures += 1;
                                }
                                if quick.record(local, true, started.elapsed()) {
                                    let last = last_stderr(stderr.as_ref()).unwrap_or(why);
                                    inner.set_status(index, McpStatus::Failed(failing_message(&last)));
                                } else {
                                    inner.set_status(index, McpStatus::Disconnected(why));
                                }
                                Mode::Idle
                            }
                        }
                    }
                    Err(Failure::SignIn) => {
                        inner.settle(index, McpStatus::NeedsSignIn);
                        Mode::Idle
                    }
                    Err(failure) => {
                        backoff.failures += 1;
                        let exited = !matches!(failure, Failure::TimedOut(_));
                        let why = failure.message();
                        if quick.record(local, exited, started.elapsed()) {
                            inner.settle(index, McpStatus::Failed(failing_message(&why)));
                        } else {
                            inner.settle(index, McpStatus::Disconnected(why));
                        }
                        Mode::Idle
                    }
                }
            }
        };
    }
}

/// Connect, falling back to the HTTP+SSE transport when a streamable-HTTP
/// endpoint answers with a client error (remembered in `legacy_sse`).
async fn connect_server(
    config: &McpServerConfig,
    cx: &Context,
    weak: &mpsc::WeakUnboundedSender<Command>,
    legacy_sse: &mut bool,
) -> Result<Connection, Failure> {
    match connect::connect(config, cx, weak.clone(), *legacy_sse).await {
        Err(Failure::ClientError(why)) if matches!(config.transport, McpTransport::Http { .. }) && !*legacy_sse => {
            match connect::connect(config, cx, weak.clone(), true).await {
                Ok(connection) => {
                    log::info!(
                        "MCP server {} only answers the older HTTP+SSE transport; using it (set \"type\": \"sse\" to skip the first try)",
                        config.name
                    );
                    *legacy_sse = true;
                    Ok(connection)
                }
                Err(Failure::SignIn) => Err(Failure::SignIn),
                Err(_) => Err(Failure::Other(why)),
            }
        }
        result => result,
    }
}

/// How serving a connection ended.
enum Served {
    /// It dropped after being up for `up`.
    Dropped {
        why: String,
        up: Duration,
    },
    /// A sign-in, the user's Retry or a changed config asked for a new one.
    Reconnect,
    Stop,
}

/// A live connection until it drops, a reconnect is asked for, or the hub
/// stops.
async fn serve(
    inner: &Arc<Inner>,
    index: usize,
    connection: Connection,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    config: &McpServerConfig,
) -> Served {
    inner.connected(index, &connection);
    let since = Instant::now();
    let peer = connection.peer.clone();
    let mut connection = Some(connection);
    loop {
        let closed = &mut connection.as_mut().expect("present until returned").closed;
        tokio::select! {
            why = closed => {
                inner.lost(index);
                let why = why.unwrap_or_else(|_| "the connection ended".to_owned());
                log::info!("MCP server {}: {why}", config.name);
                return Served::Dropped { why, up: since.elapsed() };
            },
            command = commands.recv() => match command {
                None => {
                    if let Some(connection) = connection.take() {
                        connection.close(CLOSE_WAIT).await;
                    }
                    return Served::Stop;
                },
                Some(Command::Reconnect) => {
                    inner.lost(index);
                    if let Some(connection) = connection.take() {
                        connection.close(CLOSE_WAIT).await;
                    }
                    return Served::Reconnect;
                },
                Some(Command::Wake) => {},
                Some(Command::Relist) => {
                    let limit = if config.timeout.is_zero() { CONNECTING_WAIT } else { config.timeout };
                    let prompts = if peer.peer_info().is_some_and(|info| info.capabilities.prompts.is_some()) {
                        match tokio::time::timeout(limit, peer.list_all_prompts()).await {
                            Ok(Ok(prompts)) => Some(prompts),
                            Ok(Err(error)) => {
                                log::debug!("MCP server {}: listing its changed prompts failed: {error}", config.name);
                                None
                            }
                            Err(_) => {
                                log::debug!("MCP server {}: listing its changed prompts timed out", config.name);
                                None
                            }
                        }
                    } else {
                        None
                    };
                    match tokio::time::timeout(limit, peer.list_all_tools()).await {
                        Ok(Ok(tools)) => {
                            let tools: Vec<Json> = tools.iter().filter_map(|tool| serde_json::to_value(tool).ok()).collect();
                            inner.set_tools(index, &tools, prompts.as_deref());
                        },
                        Ok(Err(error)) => log::warn!("MCP server {}: listing its changed tools failed: {error}", config.name),
                        Err(_) => log::warn!("MCP server {}: listing its changed tools timed out", config.name),
                    }
                },
            },
        }
    }
}

/// Sleep `delay` unless a reconnect (`Some(Connect)`) or the hub's end
/// (`Some(Stop)`) comes first; other commands wait for the sleep.
async fn sleep_or_command(delay: Duration, commands: &mut mpsc::UnboundedReceiver<Command>) -> Option<Mode> {
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            () = &mut sleep => return None,
            command = commands.recv() => match command {
                None => return Some(Mode::Stop),
                Some(Command::Reconnect) => return Some(Mode::Connect),
                Some(Command::Wake | Command::Relist) => {},
            },
        }
    }
}

/// rustls needs a process-wide crypto provider before the first HTTPS
/// client; ring is the one dove already builds.
fn install_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// An error message a person can read: no Rust type paths or generic
/// noise, no SDK framing; the common network causes in plain words;
/// errors while connecting say so.
pub(crate) fn human_error(message: &str) -> String {
    let mut text = message.trim().to_owned();
    let mut connecting = false;
    for marker in [" (while connecting)", ", when send initialize request", ", when send initialized notification"] {
        if let Some(at) = text.find(marker) {
            connecting = true;
            text.replace_range(at..at + marker.len(), "");
        }
    }
    if let Some(at) = text.find(", when ") {
        text.truncate(at);
    }
    text = remove_groups(&text, '[', ']', |inner| inner.contains("::") || inner.contains('<'));
    text = remove_groups(&text, '<', '>', |inner| inner.contains("::"));
    let words: Vec<&str> = text.split_whitespace().filter(|word| !word.contains("::")).collect();
    text = words.join(" ");

    let lower = text.to_lowercase();
    let cause = if lower.contains("actively refused") || lower.contains("connection refused") {
        Some("connection refused")
    } else if lower.contains("dns error") || lower.contains("no such host") || lower.contains("failed to lookup") {
        Some("host not found")
    } else if lower.contains("connection reset") {
        Some("connection reset")
    } else if lower.contains("timed out") {
        Some("timed out")
    } else {
        None
    };
    let mut out = match cause {
        Some(cause) => cause.to_owned(),
        None => {
            const WRAPPERS: [&str; 10] = [
                "send message error",
                "transport error",
                "client error",
                "error",
                "mcp error",
                "sse error",
                "io error",
                "transport send error",
                "connection closed",
                "service error",
            ];
            let parts: Vec<&str> = text
                .split(": ")
                .map(str::trim)
                .filter(|part| !part.is_empty() && !WRAPPERS.iter().any(|wrapper| part.eq_ignore_ascii_case(wrapper)))
                .collect();
            let joined = parts.join(": ");
            let joined = joined.strip_prefix("Send message error ").unwrap_or(&joined).trim_end_matches(':').trim().to_owned();
            if joined.is_empty() { "unknown error".to_owned() } else { joined }
        }
    };
    if connecting {
        out.push_str(" (while connecting)");
    }
    out
}

/// `text` without the `open … close` groups (nesting counted) whose
/// content `drop` selects; the space before a dropped group goes too.
fn remove_groups(text: &str, open: char, close: char, drop: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let mut depth = 0;
        let mut end = None;
        for (at, c) in rest[start..].char_indices() {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
                if depth == 0 {
                    end = Some(start + at);
                    break;
                }
            }
        }
        let Some(end) = end else { break };
        let inner = &rest[start + open.len_utf8()..end];
        if drop(inner) {
            out.push_str(rest[..start].trim_end_matches(' '));
        } else {
            out.push_str(&rest[..=end]);
        }
        rest = &rest[end + close.len_utf8()..];
    }
    out.push_str(rest);
    out
}

fn convert_prompts(server: &str, prompts: &[rmcp::model::Prompt]) -> Vec<McpPromptInfo> {
    prompts
        .iter()
        .map(|prompt| McpPromptInfo {
            server: server.to_owned(),
            name: prompt.name.clone(),
            description: prompt
                .description
                .as_deref()
                .or(prompt.title.as_deref())
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            arguments: prompt
                .arguments
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|arg| McpPromptArgument {
                    name: arg.name.clone(),
                    description: arg.description.clone(),
                    required: arg.required.unwrap_or(false),
                })
                .collect(),
        })
        .collect()
}

fn render_prompt_messages(messages: &[PromptMessage]) -> String {
    let mut parts = Vec::new();
    for msg in messages {
        let piece = match &msg.content {
            ContentBlock::Text(text) => text.text.clone(),
            ContentBlock::Resource(embedded) => match &embedded.resource {
                ResourceContents::TextResourceContents { uri, text, .. } => format!("[{uri}]\n{text}"),
                ResourceContents::BlobResourceContents { uri, mime_type, .. } => {
                    format!("[resource: {uri} ({})]", mime_type.as_deref().unwrap_or("binary"))
                }
                _ => continue,
            },
            ContentBlock::ResourceLink(resource) => format!("[resource: {}]", resource.uri),
            ContentBlock::Image(image) => format!("[image: {}]", image.mime_type),
            ContentBlock::Audio(audio) => format!("[audio: {}]", audio.mime_type),
            _ => continue,
        };
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        match msg.role {
            McpRole::Assistant => parts.push(format!("Assistant context:\n{trimmed}")),
            McpRole::User => parts.push(trimmed.to_owned()),
        }
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn backoff_is_full_jitter_under_an_exponential_cap() {
        assert_eq!(Backoff::delay(0, 0.9), Duration::ZERO, "no wait before the first attempt");
        assert_eq!(Backoff::delay(1, 1.0), Duration::from_millis(250));
        assert_eq!(Backoff::delay(3, 1.0), Duration::from_secs(1));
        assert_eq!(Backoff::delay(3, 0.5), Duration::from_millis(500));
        assert_eq!(Backoff::delay(3, 0.0), Duration::ZERO, "anywhere from zero");
        assert_eq!(Backoff::delay(9, 1.0), Duration::from_secs(30), "capped");
        assert_eq!(Backoff::delay(40, 1.0), Duration::from_secs(30));
        for _ in 0..100 {
            let unit = random_unit();
            assert!((0.0..1.0).contains(&unit));
        }
        let fresh = Backoff { failures: 5, last_attempt: None };
        assert_eq!(fresh.remaining(), Duration::ZERO, "nothing to wait for before any attempt");
        let long_ago = Backoff { failures: 1, last_attempt: Some(Instant::now() - Duration::from_secs(1)) };
        assert_eq!(long_ago.remaining(), Duration::ZERO, "the wait already passed");
    }

    #[test]
    fn three_quick_exits_in_a_row_mark_a_local_server_failing() {
        let mut quick = QuickExits::default();
        let soon = Duration::from_millis(500);
        assert!(!quick.record(true, true, soon));
        assert!(!quick.record(true, true, soon));
        assert!(!quick.record(true, true, Duration::from_secs(5)), "a long run resets the count");
        assert!(!quick.record(true, true, soon));
        assert!(!quick.record(true, false, soon), "a timeout isn't an exit");
        assert!(!quick.record(true, true, soon));
        assert!(!quick.record(true, true, soon));
        assert!(quick.record(true, true, soon), "the third in a row");
        let mut remote = QuickExits::default();
        assert!((0..5).all(|_| !remote.record(false, true, soon)), "only local servers");
        assert!(failing_message("fatal: no key").contains("(last: fatal: no key)"));
    }

    #[test]
    fn errors_read_like_sentences() {
        let raw = "Send message error Transport [rmcp::transport::worker::WorkerTransport<rmcp::transport::streamable_http_client::StreamableHttpClientWorker<reqwest::async_impl::client::Client>>] error: Client error: error sending request for url (http://127.0.0.1:9/mcp): client error (Connect): tcp connect error: No connection could be made because the target machine actively refused it. (os error 10061), when send initialize request";
        assert_eq!(human_error(raw), "connection refused (while connecting)");
        assert_eq!(human_error("Mcp error: -32601: Method not found [-32601]"), "-32601: Method not found [-32601]");
        assert_eq!(
            human_error("Transport [rmcp::transport::sse::Thing<x::Y>] error: unexpected server response: HTTP 500: oops"),
            "unexpected server response: HTTP 500: oops"
        );
    }
}
