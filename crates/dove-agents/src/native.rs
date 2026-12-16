//! Flock, dove's own agent runtime (`dove-agent`).
//!
//! The catalog, credentials and session store are opened once per process
//! and shared by every Flock session, the settings UI and the `flock` CLI.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
};

use anyhow::Context as _;
use dove_agent::{
    McpAuth, McpStatus, Overrides, RoleInfo, RuntimeDeps, SessionStore, load_mcp_configs,
    mcp::{Builtins, McpHub, McpServerConfig, allow_project_server, command_line, load_mcp_configs_with},
    tools::HostTool,
};
use dove_llm::{AuthStore, Catalog, LoginUi, Providers};

use crate::model::{AgentInfo, InstallState, Session, StartOptions};

/// Flock's display name.
pub const NAME: &str = "Flock";

/// dove's agent directory (`%APPDATA%\dove\agent` on Windows, or under
/// `profiles/<name>/agent` when `--profile <name>` is active, or under
/// `DOVE_HOME` in a test instance): sessions, credentials, and model cache.
/// Handed to `dove-agent` and `dove-llm`, which never pick it themselves.
pub fn agent_dir() -> Option<PathBuf> {
    dove_home::dove_config_root().map(|root| root.join("agent"))
}

/// What every Flock session shares.
struct Runtime {
    agent_dir: PathBuf,
    providers: Arc<Providers>,
    catalog: Arc<Catalog>,
    auth: Arc<AuthStore>,
    sessions: Arc<SessionStore>,
    mcp_auth: Arc<StoreMcpAuth>,
    /// Every session's MCP hub, to reconnect a server after a sign-in.
    hubs: Mutex<Vec<Weak<McpHub>>>,
}

/// Opened on first use; a failure is retried next time.
fn runtime() -> anyhow::Result<Arc<Runtime>> {
    static RUNTIME: Mutex<Option<Arc<Runtime>>> = Mutex::new(None);
    let mut slot = RUNTIME.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(runtime) = &*slot {
        return Ok(runtime.clone());
    }
    let agent_dir = agent_dir().context("no configuration directory")?;
    std::fs::create_dir_all(&agent_dir).with_context(|| format!("can't create {}", agent_dir.display()))?;
    let catalog = Arc::new(Catalog::load(&agent_dir).context("can't load the model catalog")?);
    // A test instance (`DOVE_AUTOMATION=1`), a custom `DOVE_HOME`, or a named
    // `--profile <name>` keeps its master key beside its store so credentials
    // stay isolated and never mix across profiles or touch the OS keyring.
    let isolated_home = dove_home::overridden().is_some() || dove_home::active_profile().is_some();
    let auth = if keeps_key_beside(std::env::var_os("DOVE_AUTOMATION").as_deref(), isolated_home) {
        AuthStore::open_isolated(&agent_dir)
    } else {
        AuthStore::open(&agent_dir)
    };
    let auth = Arc::new(auth.context("can't open the credential store")?);
    catalog.set_credentials(auth.clone());
    catalog.refresh_in_background();
    let runtime = Arc::new(Runtime {
        providers: Arc::new(Providers::builtin()),
        catalog,
        mcp_auth: Arc::new(StoreMcpAuth { auth: auth.clone() }),
        hubs: Mutex::default(),
        auth,
        sessions: Arc::new(SessionStore::open(&agent_dir).context("can't open the session store")?),
        agent_dir,
    });
    *slot = Some(runtime.clone());
    Ok(runtime)
}

/// Whether the credential store's master key lives in a file beside it
/// rather than in the OS keyring: for a test instance (`automation`, the
/// value of `DOVE_AUTOMATION`) or a dove with a home folder of its own.
fn keeps_key_beside(automation: Option<&std::ffi::OsStr>, own_home: bool) -> bool {
    automation.is_some_and(|value| value == "1") || own_home
}

/// The shared credential store (the settings UI's sign-in page uses it).
pub fn auth() -> anyhow::Result<Arc<AuthStore>> {
    Ok(runtime()?.auth.clone())
}

/// The shared model catalog.
pub fn catalog() -> anyhow::Result<Arc<Catalog>> {
    Ok(runtime()?.catalog.clone())
}

/// The shared session store.
pub fn sessions() -> anyhow::Result<Arc<SessionStore>> {
    Ok(runtime()?.sessions.clone())
}

/// Fork `parent_session_id` at its current leaf into a read-only `/btw` side
/// thread anchored to the root main task. Blocking (SQLite).
pub fn fork_side_thread(parent_session_id: &str) -> anyhow::Result<(dove_agent::SessionInfo, dove_agent::SideThreadRecord)> {
    runtime()?.sessions.fork_side_thread(parent_session_id)
}

/// Graduate a `/btw` side thread into a normal writable task. Blocking (SQLite).
pub fn promote_side_thread(session_id: &str) -> anyhow::Result<bool> {
    runtime()?.sessions.promote_side_thread(session_id)
}

/// Side-thread metadata for `session_id`, if any. Blocking (SQLite).
pub fn side_thread(session_id: &str) -> anyhow::Result<Option<dove_agent::SideThreadRecord>> {
    runtime()?.sessions.side_thread(session_id)
}

/// Active (unpromoted) `/btw` side threads anchored to `root_session_id`.
/// Blocking (SQLite).
pub fn side_threads_of(root_session_id: &str) -> anyhow::Result<Vec<dove_agent::SideThreadRecord>> {
    runtime()?.sessions.side_threads_of(root_session_id)
}

/// The saved transcript of the Flock worker `agent` of the session
/// `session_id` (from `Event::SessionId`), as items, each with when it was
/// saved (ms since the epoch): for watching a worker that finished, was
/// interrupted, or ran in a resumed session. Empty when no such worker ran.
/// Blocking (SQLite): call it off the UI thread.
pub fn worker_transcript(session_id: &str, agent: &str) -> anyhow::Result<Vec<(crate::model::Item, i64)>> {
    dove_agent::worker_transcript(&runtime()?.sessions, session_id, agent)
}

/// Every Flock role with the model it runs on now.
pub fn roles() -> anyhow::Result<Vec<RoleInfo>> {
    let runtime = runtime()?;
    Ok(dove_agent::resolve_roles(&runtime.catalog, &*runtime.auth, &runtime.agent_dir))
}

/// What the UI shows of Flock: startable once a credential or a local
/// model exists.
pub fn info() -> AgentInfo {
    let ready = runtime().map(|runtime| !runtime.catalog.available(&*runtime.auth).is_empty());
    let (install, signed_in) = install_state(ready);
    AgentInfo {
        name: NAME.into(),
        description: "dove's own agent: a lead that plans and starts a flock of agents working in parallel".into(),
        version: Some(env!("CARGO_PKG_VERSION").into()),
        install,
        signed_in,
    }
}

fn install_state(ready: anyhow::Result<bool>) -> (InstallState, Option<bool>) {
    match ready {
        Ok(true) => (InstallState::Installed, Some(true)),
        Ok(false) => (InstallState::Unavailable("Sign in or add an API key".into()), Some(false)),
        Err(error) => (InstallState::Unavailable(format!("{error:#}").into()), None),
    }
}

/// Start a Flock session with the settings in `config.json`.
pub fn start(options: StartOptions) -> anyhow::Result<Session> {
    start_overridden(options, Overrides::default())
}

/// [`start`], with the app's own tools (dove's `screenshot`) for the lead.
pub fn start_with(options: StartOptions, host_tools: Vec<Arc<dyn HostTool>>) -> anyhow::Result<Session> {
    start_watched(options, host_tools, dove_agent::tools::Watch::default())
}

/// [`start_with`], with what the app watches of services and builds.
pub fn start_watched(
    options: StartOptions,
    host_tools: Vec<Arc<dyn HostTool>>,
    watch: dove_agent::tools::Watch,
) -> anyhow::Result<Session> {
    start_overridden(options, Overrides { host_tools, watch, ..Overrides::default() })
}

/// The app's own MCP servers (dove's `zword`), set by the app.
static BUILTINS: Mutex<Builtins> = Mutex::new(Vec::new());

/// Run `servers`, the app's own MCP servers, with the configured ones in
/// sessions started from now on, and count them as configured wherever
/// the project's servers are listed or compared ([`mcp_tools`],
/// [`check_flow`], MCP prompts). The `flock` CLI sets none.
pub fn set_builtin_servers(servers: Builtins) {
    *BUILTINS.lock().unwrap_or_else(PoisonError::into_inner) = servers;
}

/// The servers a session in `cwd` runs, the app's own first, then the
/// configured ones ([`load_mcp_configs_with`]); and the app's servers to
/// start them with. What a running session's hub is compared with.
fn session_configs(cwd: &Path, agent_dir: &Path) -> (Vec<McpServerConfig>, Builtins) {
    let builtins = BUILTINS.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let names: Vec<&str> = builtins.iter().map(|server| server.name()).collect();
    (load_mcp_configs_with(cwd, agent_dir, &names), builtins)
}

/// [`start`], with per-session `overrides` (the `flock` CLI's flags).
pub fn start_overridden(options: StartOptions, overrides: Overrides) -> anyhow::Result<Session> {
    let runtime = runtime()?;
    let (deps, mcp) = session_deps(&runtime, &options, overrides);
    dove_agent::start(deps, options).inspect_err(|_| {
        // The session owns the hub; without one, nobody else will close it.
        if let Some(mcp) = mcp {
            mcp.shutdown(MCP_SHUTDOWN);
        }
    })
}

/// The lead's first request for `options`, built exactly as
/// [`start_overridden`] would (MCP servers connect first), without sending it.
pub fn preview(options: StartOptions, overrides: Overrides) -> anyhow::Result<dove_agent::RequestPreview> {
    let runtime = runtime()?;
    let (deps, mcp) = session_deps(&runtime, &options, overrides);
    let preview = dove_agent::preview_request(deps, options);
    if let Some(mcp) = mcp {
        mcp.shutdown(MCP_SHUTDOWN);
    }
    preview
}

/// What a session runs on, with its MCP hub (started when servers are
/// configured or the app brings its own, and registered for sign-in
/// reconnects).
fn session_deps(runtime: &Arc<Runtime>, options: &StartOptions, overrides: Overrides) -> (RuntimeDeps, Option<Arc<McpHub>>) {
    // Unpromoted read-only `/btw` side threads never spawn extra MCP child
    // processes (preventing MCP sprawl when multiple side threads are open).
    let read_only_side = overrides.read_only
        || options.resume.as_deref().and_then(|id| runtime.sessions.side_thread(id).ok().flatten()).is_some_and(|side| side.read_only);
    let (configs, builtins) =
        if read_only_side { (Vec::new(), Builtins::new()) } else { session_configs(&options.cwd, &runtime.agent_dir) };
    let mcp = (!configs.is_empty()).then(|| {
        let auth = Some(runtime.mcp_auth.clone() as Arc<dyn McpAuth>);
        let hub = McpHub::start_with(configs, vec![options.cwd.clone()], auth, builtins);
        let mut hubs = runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner);
        hubs.retain(|hub| hub.strong_count() > 0);
        hubs.push(Arc::downgrade(&hub));
        hub
    });
    let deps = RuntimeDeps {
        providers: runtime.providers.clone(),
        catalog: runtime.catalog.clone(),
        creds: runtime.auth.clone(),
        sessions: runtime.sessions.clone(),
        mcp: mcp.clone(),
        agent_dir: runtime.agent_dir.clone(),
        overrides,
    };
    (deps, mcp)
}

/// How long MCP teardown may take.
const MCP_SHUTDOWN: std::time::Duration = std::time::Duration::from_secs(3);

/// MCP logins from the shared credential store.
struct StoreMcpAuth {
    auth: Arc<AuthStore>,
}

impl McpAuth for StoreMcpAuth {
    fn token(&self, server_url: &str) -> Option<String> {
        self.auth.mcp_token(server_url).unwrap_or_else(|error| {
            log::warn!("MCP login for {server_url}: {error:#}");
            None
        })
    }

    fn rejected(&self, server_url: &str) {
        if let Err(error) = self.auth.mcp_token_rejected(server_url) {
            log::warn!("MCP login for {server_url}: {error:#}");
        }
    }

    fn signed_in(&self, server_url: &str) -> bool {
        self.auth.mcp_signed_in(server_url)
    }
}

/// A configured MCP server as Settings → MCP shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct McpServerAuth {
    pub name: String,
    /// The URL of a remote server; `None` for a local (stdio) one, which
    /// never signs in.
    pub url: Option<String>,
    /// A dove login for it is stored.
    pub signed_in: bool,
    /// Its status in the newest running session, when one runs it.
    pub status: Option<McpStatus>,
    /// The command line of a project's local server the user hasn't allowed
    /// yet ([`mcp_allow`]); `None` otherwise.
    pub needs_approval: Option<String>,
}

/// The MCP servers configured for `cwd` with their sign-in state. Settings
/// › MCP calls it when it opens, so running sessions also reconnect lost
/// servers and restart those whose config changed ([`McpHub::refresh`]).
pub fn mcp_servers(cwd: &Path) -> anyhow::Result<Vec<McpServerAuth>> {
    let runtime = runtime()?;
    let hubs: Vec<Arc<McpHub>> = runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade).collect();
    let configs = load_mcp_configs(cwd, &runtime.agent_dir);
    for hub in hubs.iter().filter(|hub| hub.runs_in(cwd)) {
        hub.refresh(&configs);
    }
    Ok(configs
        .into_iter()
        .map(|config| {
            let url = config.url().map(str::to_owned);
            let status = hubs
                .iter()
                .rev()
                .find_map(|hub| hub.statuses().into_iter().find(|(name, _)| *name == config.name).map(|(_, status)| status));
            McpServerAuth {
                signed_in: url.as_deref().is_some_and(|url| runtime.auth.mcp_signed_in(url)),
                needs_approval: config.needs_approval.then(|| command_line(&config.transport)).flatten(),
                name: config.name,
                url,
                status,
            }
        })
        .collect())
}

/// What `server` last wrote to stderr in the newest running session that
/// has a log of it, oldest line first (a run's "See its log").
pub fn mcp_log(server: &str) -> anyhow::Result<Vec<String>> {
    let runtime = runtime()?;
    let hubs = runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(hubs.iter().rev().filter_map(Weak::upgrade).map(|hub| hub.log(server)).find(|log| !log.is_empty()).unwrap_or_default())
}

/// Retry `server` in running sessions, a failing one included.
pub fn mcp_retry(server: &str) -> anyhow::Result<()> {
    reconnect_everywhere(&*runtime()?, server);
    Ok(())
}

/// `server`'s status in the newest running session that runs it.
pub fn mcp_status(server: &str) -> anyhow::Result<Option<McpStatus>> {
    let runtime = runtime()?;
    let hubs = runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(hubs
        .iter()
        .rev()
        .filter_map(Weak::upgrade)
        .find_map(|hub| hub.statuses().into_iter().find(|(name, _)| name == server).map(|(_, status)| status)))
}

/// Allow the project's local server `server` (configured for `cwd`) to run
/// `line`, the command line the user saw, from now on, and start it in
/// running sessions. Fails when its command is no longer `line`.
pub fn mcp_allow(cwd: &Path, server: &str, line: &str) -> anyhow::Result<()> {
    let runtime = runtime()?;
    let config = load_mcp_configs(cwd, &runtime.agent_dir)
        .into_iter()
        .find(|config| config.name == server)
        .with_context(|| format!("no MCP server named {server}"))?;
    allow_project_server(cwd, &runtime.agent_dir, &config, line)?;
    for hub in runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade) {
        hub.allow(server, line);
    }
    Ok(())
}

/// The command line the project's local server `server` (configured for
/// `cwd`) waits for your OK to run; `None` once it needs none.
pub fn mcp_waiting(cwd: &Path, server: &str) -> anyhow::Result<Option<String>> {
    let runtime = runtime()?;
    Ok(load_mcp_configs(cwd, &runtime.agent_dir)
        .into_iter()
        .find(|config| config.name == server && config.needs_approval)
        .and_then(|config| command_line(&config.transport)))
}

/// One configured MCP server's tools ([`mcp_tools`]).
#[derive(Clone, Debug, PartialEq)]
pub struct McpServerTools {
    pub server: String,
    pub tools: Vec<McpToolInfo>,
    /// Why it has no tools (needs sign-in, failed, turned off).
    pub error: Option<String>,
}

/// One tool of an MCP server.
#[derive(Clone, Debug, PartialEq)]
pub struct McpToolInfo {
    pub name: String,
    pub description: String,
    /// Its input schema (a report destination's arguments come from it).
    pub schema: Option<serde_json::Value>,
}

/// How long [`mcp_tools`] waits for servers it connects itself.
const MCP_LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Every MCP server configured for `cwd` with its tools, for the Flock flow
/// editor's tool picker: from a running session's hub that runs exactly these
/// servers, else from a short-lived one. Blocking (it may connect servers):
/// call it off the UI thread.
pub fn mcp_tools(cwd: &Path) -> anyhow::Result<Vec<McpServerTools>> {
    let runtime = runtime()?;
    let Some((hub, own)) = project_hub(&runtime, cwd) else { return Ok(Vec::new()) };
    hub.wait_ready(MCP_LIST_WAIT);
    let tools = hub.tool_list();
    let servers = hub
        .statuses()
        .into_iter()
        .map(|(server, status)| McpServerTools {
            tools: tools
                .iter()
                .filter(|tool| tool.server == server)
                .map(|tool| McpToolInfo {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    schema: Some(tool.schema.clone()),
                })
                .collect(),
            error: match status {
                McpStatus::Connected => None,
                McpStatus::Connecting => Some("Still connecting".to_owned()),
                McpStatus::NeedsSignIn => Some(format!("{server} needs sign-in (Settings › MCP)")),
                McpStatus::Failed(error) => Some(error),
                McpStatus::Disconnected(why) => Some(format!("Disconnected ({why}); dove reconnects it when it's used")),
                McpStatus::NeedsApproval => Some(format!("{server} waits for your approval (Settings › MCP)")),
                McpStatus::Disabled => Some("Turned off".to_owned()),
            },
            server,
        })
        .collect();
    if own {
        hub.shutdown(MCP_SHUTDOWN);
    }
    Ok(servers)
}

/// Prompts advertised by already-connected MCP servers for `cwd`.
/// Non-blocking relative to server startup: uses a running session's hub
/// when one exists and returns empty otherwise so typing `/` never stalls.
pub fn mcp_prompts(cwd: &Path) -> Vec<dove_agent::McpPromptInfo> {
    let Ok(runtime) = runtime() else { return Vec::new() };
    let (configs, _) = session_configs(cwd, &runtime.agent_dir);
    if configs.is_empty() {
        return Vec::new();
    }
    let names: Vec<String> = configs.iter().map(|config| config.name.clone()).collect();
    let running = runtime
        .hubs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .filter_map(Weak::upgrade)
        .find(|hub| hub.statuses().into_iter().map(|(name, _)| name).collect::<Vec<_>>() == names);
    running.map(|hub| hub.prompt_list()).unwrap_or_default()
}

/// Fetch and render one MCP prompt for `cwd`. Blocking: call off the UI thread.
pub fn get_mcp_prompt(
    cwd: &Path,
    server: &str,
    prompt_name: &str,
    arguments: Option<serde_json::Map<String, serde_json::Value>>,
) -> anyhow::Result<String> {
    let runtime = runtime()?;
    let Some((hub, own)) = project_hub(&runtime, cwd) else {
        anyhow::bail!("no MCP servers are configured for this project");
    };
    if own {
        hub.wait_ready(MCP_LIST_WAIT);
    }
    let result = hub.get_prompt(server, prompt_name, arguments, MCP_LIST_WAIT);
    if own {
        hub.shutdown(MCP_SHUTDOWN);
    }
    result.map_err(anyhow::Error::msg)
}

/// The MCP hub for `cwd`'s servers: a running session's that runs exactly
/// them (`false`), else a new short-lived one (`true`: shut it down after).
/// `None` when the project has no MCP servers.
fn project_hub(runtime: &Runtime, cwd: &Path) -> Option<(Arc<McpHub>, bool)> {
    let (configs, builtins) = session_configs(cwd, &runtime.agent_dir);
    if configs.is_empty() {
        return None;
    }
    let names: Vec<String> = configs.iter().map(|config| config.name.clone()).collect();
    let running = runtime
        .hubs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .rev()
        .filter_map(Weak::upgrade)
        .find(|hub| hub.statuses().into_iter().map(|(name, _)| name).collect::<Vec<_>>() == names);
    Some(match running {
        Some(hub) => (hub, false),
        None => {
            let auth = Some(runtime.mcp_auth.clone() as Arc<dyn McpAuth>);
            (McpHub::start_with(configs, vec![cwd.to_path_buf()], auth, builtins), true)
        }
    })
}

/// The environment's problems with `flow` for a session in `cwd` (C01–C06:
/// models in the list and signed in, effort they support, MCP servers set up,
/// signed in and still offering the granted tools), for the Flock flow
/// editor's validity pill. Blocking like [`mcp_tools`]: call it off the UI thread.
pub fn check_flow(flow: &dove_flow::Flow, cwd: &Path) -> anyhow::Result<Vec<dove_flow::Problem>> {
    let runtime = runtime()?;
    let hub = project_hub(&runtime, cwd);
    if let Some((hub, _)) = &hub {
        hub.wait_ready(MCP_LIST_WAIT);
    }
    let problems = dove_agent::check_flow(flow, &runtime.catalog, &*runtime.auth, hub.as_ref().map(|(hub, _)| &**hub));
    if let Some((hub, true)) = hub {
        hub.shutdown(MCP_SHUTDOWN);
    }
    Ok(problems)
}

fn remote_server(cwd: &Path, server: &str) -> anyhow::Result<(Arc<Runtime>, String)> {
    let runtime = runtime()?;
    let config = load_mcp_configs(cwd, &runtime.agent_dir)
        .into_iter()
        .find(|config| config.name == server)
        .with_context(|| format!("no MCP server named {server}"))?;
    let url = config.url().with_context(|| format!("{server} is a local server; it has no sign-in"))?.to_owned();
    Ok((runtime, url))
}

/// Sign in to the remote MCP server `server` (configured for `cwd`): the
/// browser OAuth flow through `ui`, blocking until it finishes. Running
/// sessions reconnect the server afterwards.
pub fn mcp_login(cwd: &Path, server: &str, ui: &dyn LoginUi) -> anyhow::Result<()> {
    let (runtime, url) = remote_server(cwd, server)?;
    runtime.auth.mcp_login(&url, None, ui)?;
    reconnect_everywhere(&runtime, server);
    Ok(())
}

/// Forget the login for `server`; running sessions reconnect it (and then
/// wait for a new sign-in).
pub fn mcp_logout(cwd: &Path, server: &str) -> anyhow::Result<()> {
    let (runtime, url) = remote_server(cwd, server)?;
    runtime.auth.mcp_logout(&url)?;
    reconnect_everywhere(&runtime, server);
    Ok(())
}

fn reconnect_everywhere(runtime: &Runtime, server: &str) {
    for hub in runtime.hubs.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade) {
        hub.reconnect(server);
    }
}

/// Ask `role`'s model (`"runner"`, `"worker"`, …; comma-separated
/// candidates such as `"suggestions,runner"` are tried in order, an
/// assigned one first; the lead's when none has one) one question and
/// return its answer as text: what the app's one-shot AI actions use
/// ("Write it" for a commit message, "Combine with AI" in a conflict, a
/// pull request's pre-review, the suggestion while typing). Blocking: call
/// it from a background executor, never on the UI thread.
pub fn complete(role: &str, system: &str, prompt: &str) -> anyhow::Result<String> {
    complete_streaming(role, system, prompt, |_| true)
}

/// What a streamed answer reports as it comes ([`complete_streaming`]).
pub enum Streamed<'a> {
    /// The model answering, by its name ("Opus 5.5"), once before any text.
    Model(&'a str),
    /// More of the answer's text.
    Text(&'a str),
}

/// [`complete`], with the answer reported as it streams: `on` gets the
/// model's name, then each piece of text; returning false stops the
/// answer there, and what came so far is the result (Ctrl+I's Stop).
pub fn complete_streaming(role: &str, system: &str, prompt: &str, on: impl FnMut(Streamed<'_>) -> bool) -> anyhow::Result<String> {
    complete_priced(role, system, prompt, on).map(|answer| answer.text)
}

/// A finished one-shot answer and what it cost ([`complete_priced`]).
pub struct Priced {
    pub text: String,
    /// The provider that answered ("anthropic", "ollama").
    pub provider: String,
    /// Dollars, as the provider's prices give it; `None` when the answer
    /// was stopped before its usage came.
    pub cost: Option<f64>,
}

/// The model [`complete`] asks for `role` (the same candidates in the same
/// order): what the app names before an answer comes, such as the
/// suggestion hint's "· DeepSeek V4.1 Flash". Blocking.
pub fn model_for(role: &str) -> anyhow::Result<dove_llm::Model> {
    resolve_model(&*runtime()?, role)
}

fn resolve_model(runtime: &Runtime, role: &str) -> anyhow::Result<dove_llm::Model> {
    let roles = dove_agent::resolve_roles(&runtime.catalog, &*runtime.auth, &runtime.agent_dir);
    role.split(',')
        .map(str::trim)
        .find_map(|role| {
            dove_agent::assigned_model(&runtime.catalog, &*runtime.auth, &runtime.agent_dir, role)
                .or_else(|| roles.iter().find(|info| info.role == role).and_then(|info| info.model.clone()))
        })
        .or_else(|| pick_model(&roles, "lead"))
        .context("No model is set up. Sign in or add an API key in Settings.")
}

/// The model the suggestion while typing asks for `role` (comma-separated
/// candidates, as [`complete`] takes them): only one picked for one of
/// them in Settings, never the lead's (a role nobody picked a model for
/// inherits it), so typing sends nothing to the lead's model unasked.
/// Blocking.
pub fn assigned_model_for(role: &str) -> anyhow::Result<dove_llm::Model> {
    assigned(&*runtime()?, role)
}

fn assigned(runtime: &Runtime, role: &str) -> anyhow::Result<dove_llm::Model> {
    role.split(',')
        .map(str::trim)
        .find_map(|role| dove_agent::assigned_model(&runtime.catalog, &*runtime.auth, &runtime.agent_dir, role))
        .context("No model is picked for suggestions.")
}

/// What Settings › Spending calls the one-shot AI actions' answers.
const ONE_SHOT: &str = "AI actions";
/// … and the suggestions while typing.
const SUGGESTIONS: &str = "AI suggestions";

/// [`complete_streaming`], with the answer's cost: what Explain and
/// Replace with AI show beside the model's name ("Haiku 5 · $0.001").
pub fn complete_priced(role: &str, system: &str, prompt: &str, on: impl FnMut(Streamed<'_>) -> bool) -> anyhow::Result<Priced> {
    let runtime = runtime()?;
    let model = resolve_model(&runtime, role)?;
    let options = dove_llm::StreamOptions { max_tokens: Some(4096), ..dove_llm::StreamOptions::default() };
    ask(&runtime, model, system, prompt, options, ONE_SHOT, on)
}

/// The suggestion while typing: [`complete`] on the model
/// [`assigned_model_for`] `role`, stopped once `abort` is (the next
/// keystroke).
pub fn suggest(role: &str, system: &str, prompt: &str, abort: dove_llm::AbortSignal) -> anyhow::Result<String> {
    let runtime = runtime()?;
    let model = assigned(&runtime, role)?;
    let options = dove_llm::StreamOptions { max_tokens: Some(4096), abort: abort.clone(), ..dove_llm::StreamOptions::default() };
    let answer = ask(&runtime, model, system, prompt, options, SUGGESTIONS, |_| !abort.is_aborted())?;
    anyhow::ensure!(!abort.is_aborted(), "typed on");
    Ok(answer.text)
}

/// Ask `model` one question; `label` is what Spending calls its cost.
fn ask(
    runtime: &Runtime,
    model: dove_llm::Model,
    system: &str,
    prompt: &str,
    options: dove_llm::StreamOptions,
    label: &str,
    mut on: impl FnMut(Streamed<'_>) -> bool,
) -> anyhow::Result<Priced> {
    let (auth, provider) = sign_in(runtime, &model)?;
    let context = dove_llm::Context {
        system: vec![system.to_owned()],
        messages: vec![dove_llm::Message::User(dove_llm::UserMessage {
            content: vec![dove_llm::Content::Text { text: prompt.to_owned(), text_signature: None }],
            timestamp: 0,
        })],
        tools: Vec::new(),
    };
    let mut reply = None;
    let mut so_far = String::new();
    let mut stopped = !on(Streamed::Model(&model.name));
    if !stopped {
        provider.stream(&model, &context, &options, &auth, &mut |event| match event {
            dove_llm::StreamEvent::TextDelta { delta, .. } => {
                so_far.push_str(&delta);
                if on(Streamed::Text(&delta)) {
                    std::ops::ControlFlow::Continue(())
                } else {
                    stopped = true;
                    std::ops::ControlFlow::Break(())
                }
            }
            dove_llm::StreamEvent::Done(message) => {
                reply = Some(message);
                std::ops::ControlFlow::Continue(())
            }
            _ => std::ops::ControlFlow::Continue(()),
        });
    }
    if let Some(reply) = &reply {
        keep_cost(runtime, label, reply);
    }
    let provider = model.provider.to_string();
    if stopped {
        return Ok(Priced { text: so_far.trim().to_owned(), provider, cost: None });
    }
    let reply = reply.context("The model sent no answer.")?;
    let cost = Some(reply.usage.cost.total);
    Ok(Priced { text: reply_text(reply)?, provider, cost })
}

/// Keep what a one-shot answer cost where Settings › Spending reads it.
fn keep_cost(runtime: &Runtime, label: &str, reply: &dove_llm::AssistantMessage) {
    let usage = &reply.usage;
    if usage.input + usage.output + usage.cache_read + usage.cache_write == 0 && usage.cost.total == 0.0 {
        return;
    }
    if let Err(error) = runtime.sessions.record_aside(None, label, reply) {
        log::warn!("can't keep what an AI action cost: {error:#}");
    }
}

/// `model`'s sign-in and the API that talks to it.
fn sign_in<'a>(runtime: &'a Runtime, model: &dove_llm::Model) -> anyhow::Result<(dove_llm::ResolvedAuth, &'a dyn dove_llm::Provider)> {
    use dove_llm::CredentialSource as _;
    let auth = runtime.auth.resolve(&model.provider)?.with_context(|| format!("Not signed in to {}.", model.provider))?;
    let provider = runtime.providers.get(model.api).with_context(|| format!("dove can't talk to {}'s API.", model.provider))?;
    Ok((auth, provider))
}

/// A [`converse`] answer, and whether it ran out of room before its end.
pub struct Reply {
    pub text: String,
    pub cut_off: bool,
}

/// Ask `role`'s model (as [`complete`] picks it) with a conversation:
/// `turns` alternate what is asked and what the model answered, starting
/// and ending with what is asked (Build with AI sends a flow's problems
/// back). The answer may run to `max_tokens` (the model's own ceiling at
/// most), long enough for a whole flow. Blocking.
pub fn converse(role: &str, system: &str, turns: &[String], max_tokens: u32) -> anyhow::Result<Reply> {
    let runtime = runtime()?;
    let model = resolve_model(&runtime, role)?;
    let (auth, provider) = sign_in(&runtime, &model)?;
    let text = |text: &String| vec![dove_llm::Content::Text { text: text.clone(), text_signature: None }];
    let messages = turns
        .iter()
        .enumerate()
        .map(|(index, said)| match index % 2 {
            0 => dove_llm::Message::User(dove_llm::UserMessage { content: text(said), timestamp: 0 }),
            _ => dove_llm::Message::Assistant(dove_llm::AssistantMessage {
                content: text(said),
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: dove_llm::Usage::default(),
                stop_reason: dove_llm::StopReason::Stop,
                error_message: None,
                response_id: None,
                timestamp: 0,
            }),
        })
        .collect();
    let context = dove_llm::Context { system: vec![system.to_owned()], messages, tools: Vec::new() };
    let max_tokens = if model.max_tokens > 0 { max_tokens.min(model.max_tokens) } else { max_tokens };
    let options = dove_llm::StreamOptions { max_tokens: Some(max_tokens), ..dove_llm::StreamOptions::default() };
    let mut reply = None;
    provider.stream(&model, &context, &options, &auth, &mut |event| {
        if let dove_llm::StreamEvent::Done(message) = event {
            reply = Some(message);
        }
        std::ops::ControlFlow::Continue(())
    });
    let reply = reply.context("The model sent no answer.")?;
    keep_cost(&runtime, ONE_SHOT, &reply);
    let cut_off = reply.stop_reason == dove_llm::StopReason::Length;
    Ok(Reply { text: reply_text(reply)?, cut_off })
}

/// The model `role` runs on, else the lead's.
fn pick_model(roles: &[RoleInfo], role: &str) -> Option<dove_llm::Model> {
    let of = |name: &str| roles.iter().find(|info| info.role == name).and_then(|info| info.model.clone());
    of(role).or_else(|| of("lead"))
}

/// The text of a finished answer, or why there is none.
fn reply_text(message: dove_llm::AssistantMessage) -> anyhow::Result<String> {
    if matches!(message.stop_reason, dove_llm::StopReason::Error | dove_llm::StopReason::Aborted) {
        anyhow::bail!("{}", message.error_message.unwrap_or_else(|| "The model's answer failed.".into()));
    }
    let text = message
        .content
        .iter()
        .filter_map(|block| match block {
            dove_llm::Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    anyhow::ensure!(!text.is_empty(), "The model's answer was empty.");
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Unreachable;

    impl dove_agent::mcp::BuiltinServer for Unreachable {
        fn name(&self) -> &str {
            "zword"
        }

        fn open(&self, _: &Path) -> dove_agent::mcp::BuiltinOpen {
            Box::pin(async { anyhow::bail!("not in this test") })
        }
    }

    #[test]
    fn listings_see_the_servers_a_session_runs() {
        let dirs = tempfile::tempdir().unwrap();
        let (project, agent) = (dirs.path().join("project"), dirs.path().join("agent"));
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(project.join(".mcp.json"), r#"{"mcpServers": {"notes": {"command": "notes-mcp"}}}"#).unwrap();
        set_builtin_servers(vec![Arc::new(Unreachable)]);
        let (configs, builtins) = session_configs(&project, &agent);
        set_builtin_servers(Builtins::new());
        let names: Vec<String> = configs.iter().map(|config| config.name.clone()).collect();
        assert_eq!(names, ["zword", "notes"]);
        // A session's hub lists them in that order, so the prompt list and
        // the flow editor find it instead of starting a hub without Zword.
        let hub = McpHub::start_with(configs, vec![project.clone()], None, builtins);
        assert_eq!(hub.statuses().into_iter().map(|(name, _)| name).collect::<Vec<_>>(), names);
        hub.shutdown(MCP_SHUTDOWN);
        assert_eq!(session_configs(&project, &agent).0.len(), 1, "without the app's servers, the file's alone");
    }

    #[test]
    fn installed_only_with_a_credential_or_local_model() {
        assert_eq!(install_state(Ok(true)), (InstallState::Installed, Some(true)));
        assert_eq!(install_state(Ok(false)), (InstallState::Unavailable("Sign in or add an API key".into()), Some(false)));
        let (state, signed_in) = install_state(Err(anyhow::anyhow!("no configuration directory")));
        assert_eq!((state, signed_in), (InstallState::Unavailable("no configuration directory".into()), None));
        assert!(agent_dir().is_some_and(|dir| dir.ends_with("dove/agent")));
    }

    fn answer(content: Vec<dove_llm::Content>, stop_reason: dove_llm::StopReason, error: Option<&str>) -> dove_llm::AssistantMessage {
        dove_llm::AssistantMessage {
            content,
            api: dove_llm::Api::AnthropicMessages,
            provider: "p".into(),
            model: "m".into(),
            usage: dove_llm::Usage::default(),
            stop_reason,
            error_message: error.map(str::to_owned),
            response_id: None,
            timestamp: 0,
        }
    }

    #[test]
    fn an_answer_is_its_text_without_the_thinking() {
        let text = |text: &str| dove_llm::Content::Text { text: text.into(), text_signature: None };
        let thinking = dove_llm::Content::Thinking { thinking: "hmm".into(), thinking_signature: None };
        let reply = answer(vec![thinking, text("  Make the gutter"), text("debounce configurable\n")], dove_llm::StopReason::Stop, None);
        assert_eq!(reply_text(reply).unwrap(), "Make the gutter\ndebounce configurable");
    }

    #[test]
    fn a_failed_or_empty_answer_says_why() {
        let failed = answer(Vec::new(), dove_llm::StopReason::Error, Some("rate limited"));
        assert_eq!(reply_text(failed).unwrap_err().to_string(), "rate limited");
        let empty = answer(vec![dove_llm::Content::Text { text: " \n".into(), text_signature: None }], dove_llm::StopReason::Stop, None);
        assert_eq!(reply_text(empty).unwrap_err().to_string(), "The model's answer was empty.");
    }

    /// A scratch profile never reaches for the user's keyring, whose prompt
    /// would stop a test run until someone answers it.
    #[test]
    fn a_profile_of_its_own_keeps_its_key_beside_it() {
        use std::ffi::OsStr;
        assert!(keeps_key_beside(Some(OsStr::new("1")), false));
        assert!(keeps_key_beside(None, true));
        assert!(!keeps_key_beside(None, false));
        assert!(!keeps_key_beside(Some(OsStr::new("0")), false));
    }
}
