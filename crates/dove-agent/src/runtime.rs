//! Starting a native session. Slice 5.
//!
//! [`start`] resolves the session (new, or `options.resume`), spawns the
//! `dove-agent` thread running the [`crate::agent_loop`] engine and returns
//! the [`Session`] the UI talks to. Two helper threads feed the engine's
//! inbox: one forwards UI commands, one MCP changes. Every LLM request
//! streams on its own thread, every tool call runs on its own thread.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use anyhow::Context as _;
use dove_agent_model::{ChosenBy, Command, Event, FlowChoice, FlowEvent, Session, StartOptions};
use dove_llm::{
    AbortSignal, Catalog, CredentialSource, Effort, Model, Providers, ResolvedAuth, SearchAnswer, StreamOptions, search::engines::Engine,
};
use serde_json::Value;

use crate::{
    agent_loop::{Agent, Emit, Inbox},
    approval::{ApprovalMode, ApprovalPolicy, Policy},
    flow::{Compiled, McpAllow, NodePath},
    mcp::{McpHub, deferred::McpSnapshot},
    roles::{Resolved, Resolver, Routing, lead_model},
    session::{CompactionSettings, SessionInfo, SessionStore},
    subagent::{AgentDef, MergeMode, discover_agents},
    tools::{HostTool, Tier, Tool, ToolCx, ToolOutput, ToolTier, edit::EditMode, task::TaskTool, util, web::Searcher},
};

/// What a session needs from the host. `agent_dir` is dove's agent
/// directory, chosen by the caller (dove uses `%APPDATA%\dove\agent`).
pub struct RuntimeDeps {
    pub providers: Arc<Providers>,
    pub catalog: Arc<Catalog>,
    pub creds: Arc<dyn CredentialSource>,
    pub sessions: Arc<SessionStore>,
    pub mcp: Option<Arc<McpHub>>,
    pub agent_dir: PathBuf,
    /// Per-session changes to `config.json` (the `flock` CLI's flags).
    pub overrides: Overrides,
}

/// Session settings that take precedence over `agent_dir/config.json`.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// `approvals.mode`.
    pub approval: Option<ApprovalMode>,
    /// Allow pushes and publishing without asking for this run
    /// (`flock --allow-push`).
    pub allow_publish: bool,
    /// Bypass hard-blocking FlowIR static verification errors (V01, V03, V06)
    /// (`flock --allow-unsafe-flow`).
    pub allow_unsafe_flow: bool,
    /// `roles` entries, `(role, selector)`, replacing configured ones.
    pub roles: Vec<(String, String)>,
    /// `routing`.
    pub routing: Option<Routing>,
    /// The most assistant requests one prompt of the main agent may make;
    /// the turn fails once it is reached.
    pub max_turns: Option<u32>,
    /// `compaction.thresholdTokens`: condense the conversation once it is
    /// larger than this.
    pub compact_at: Option<u64>,
    /// `compaction.keepRecentTokens`: how much of the newest conversation
    /// stays as it is.
    pub keep_recent: Option<u64>,
    /// `flockThinking`: the effort a lead that hands work out thinks with
    /// (`Some(None)` turns it off).
    pub flock_thinking: Option<Option<Effort>>,
    /// `thinking` (`flock --effort`).
    pub thinking: Option<Thinking>,
    /// Tools of the embedding app (dove's `screenshot`), given to the lead.
    pub host_tools: Vec<Arc<dyn HostTool>>,
    /// What the embedding app watches of services and builds.
    pub watch: crate::tools::Watch,
    /// Enforce pure read-only tools (no file edits, shell execution, subagents,
    /// or MCP tools).
    pub read_only: bool,
    /// Disable background idle prompt-cache keep-warm refreshes.
    pub disable_keep_warm: bool,
    /// Skip background sleep-time memory consolidation.
    pub skip_memory_consolidation: bool,
}

/// Built-in tools allowed when a session runs with [`Overrides::read_only`].
/// `lsp` is additionally wrapped in [`ReadOnlyLsp`] so renames and code-action
/// edits are refused at the tool boundary.
pub const READ_ONLY_TOOLS: &[&str] = &["read", "search", "files", "show_image", "lsp", "web", "memory_recall", "memory_read"];

/// Spawn the `dove-agent` thread for a new session, or for
/// `options.resume`, and return at once.
pub fn start(deps: RuntimeDeps, options: StartOptions) -> anyhow::Result<Session> {
    start_with(deps, options, Hooks::default())
}

/// Test seam replacing GitHub's `gh` CLI in `OpenPullRequest` tests.
#[cfg(test)]
pub(crate) type GhHook = Arc<dyn Fn(&Path, &[&str]) -> Result<String, String> + Send + Sync>;

/// Seams the tests replace: the tool set, the retry delay, the cache
/// refresh period, and a look at each cache refresh.
pub(crate) struct Hooks {
    /// A fresh tool set (one per agent: `plan` keeps its items in the
    /// instance). `None` is the builtin tools.
    pub tools: Option<Box<dyn Fn() -> Vec<Arc<dyn Tool>> + Send + Sync>>,
    /// The wait before retry `attempt` (1-based); §2.7.
    pub retry_delay: Arc<dyn Fn(u32) -> Duration + Send + Sync>,
    pub max_retries: u32,
    /// How long after the provider last read a turn's prompt it is read
    /// again to stay cached: a little under the five minutes Anthropic
    /// keeps one.
    pub keep_warm_after: Duration,
    /// Told of each refresh of a kept prompt as it goes out (on the agent's
    /// thread, before the request does): the prompt, and whether it is kept
    /// for the user's next message (its turn is over).
    pub refreshing: Arc<dyn Fn(&dove_llm::Context, bool) + Send + Sync>,
    /// When a silent program of the session counts as waiting for someone.
    pub wait_limits: crate::tools::waiting::Limits,
    /// A request that can't go on (a key, an outage) pauses and asks
    /// (`agent_loop::pausing`); off in unit tests, which expect the failure.
    pub pause_on_trouble: bool,
    /// How often a pause looks for the provider or the network coming back
    /// ("Dove tries every minute").
    pub try_every: Duration,
    /// Override for how long a paused guard waits before continuing on its own
    /// in `GuardPauseMode::AutoContinue` (`None`: use `GuardSettings::pause_timeout_secs`).
    pub guard_auto_continue: Option<Duration>,
    /// Test override for running GitHub's `gh` CLI (`OpenPullRequest` nodes).
    #[cfg(test)]
    pub gh: Option<GhHook>,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            tools: None,
            retry_delay: Arc::new(dove_llm::http::retry_delay),
            max_retries: dove_llm::http::MAX_RETRIES,
            keep_warm_after: Duration::from_secs(270),
            refreshing: Arc::new(|_, _| {}),
            wait_limits: crate::tools::waiting::Limits::default(),
            pause_on_trouble: !cfg!(test),
            try_every: Duration::from_secs(60),
            guard_auto_continue: None,
            #[cfg(test)]
            gh: None,
        }
    }
}

/// How long the first request waits for MCP servers before freezing the set.
const MCP_FREEZE: Duration = Duration::from_secs(3);

/// Everything a session and its subagents share.
pub(crate) struct Shared {
    pub providers: Arc<Providers>,
    /// Which of the session's agents the user paused ([`Command::Hold`](dove_agent_model::Command)).
    pub hold: crate::hold::Hold,
    /// The tool calls running, each stoppable alone ([`Command::StopCall`](dove_agent_model::Command)).
    pub(crate) stops: crate::stops::Stops,
    pub catalog: Arc<Catalog>,
    pub creds: Arc<dyn CredentialSource>,
    pub sessions: Arc<SessionStore>,
    pub mcp: Option<Arc<McpHub>>,
    pub agent_dir: PathBuf,
    /// The settings as the session started: what shapes the prompt and the
    /// tool list (`routing`), which never change mid-session.
    pub settings: Settings,
    /// The agent definitions the session discovered: the library its flow
    /// compiles against (the built-in flow lists them all).
    pub agents: Vec<AgentDef>,
    /// The Flock flow the session runs; `SetFlow` replaces it.
    flow: RwLock<SessionFlow>,
    /// The MCP views agents with a per-server grant get, one per grant: the
    /// copies of a node share one prompt prefix.
    mcp_views: Mutex<Vec<(McpAllow, Arc<McpSnapshot>)>>,
    pub hooks: Hooks,
    /// The embedding app's tools, for the lead.
    pub host_tools: Vec<Arc<dyn HostTool>>,
    /// The session's services (`service`), stopped when it ends.
    pub services: Arc<crate::tools::service::Services>,
    pub watch: crate::tools::Watch,
    /// The MCP surface, frozen at the session's first request.
    pub mcp_frozen: OnceLock<Arc<McpSnapshot>>,
    /// Which prompt prefixes the session's agents have cached already.
    pub warm: Arc<crate::warm_gate::WarmGate>,
    /// Until when a provider asked an account to stop sending, by provider
    /// and credential: one agent learns it, every agent waits.
    rate_holds: Mutex<HashMap<(Arc<str>, Option<i64>), Instant>>,
    /// The settings now: `config.json` re-read when it changes (see
    /// [`Self::reload_config`]), with the session's overrides on top.
    pub live: RwLock<Settings>,
    config: Mutex<ConfigState>,
    /// The guards of the session: read at start, and again by the lead at
    /// a new prompt when their files or settings changed
    /// ([`Self::refresh_guards`]); agents started later read the new ones.
    guards: RwLock<Arc<crate::guards::engine::GuardBook>>,
    /// True while this session is an unpromoted `/btw` side thread: skips
    /// idle keep-warm pings and memory consolidation until promoted in place.
    unpromoted_side_thread: AtomicBool,
}

/// What [`Shared::reload_config`] compares and bumps.
struct ConfigState {
    /// `config.json`'s modification time and length when last read.
    stamp: Option<(SystemTime, u64)>,
    /// Bumped on every applied reload; agents compare it with theirs.
    generation: u64,
    overrides: Overrides,
}

fn config_stamp(agent_dir: &Path) -> Option<(SystemTime, u64)> {
    dove_config::agent::agent_config_stamp(agent_dir)
}

/// The flow a session runs, why, and as which choice (a test run's previews
/// depend on it).
#[derive(Clone)]
pub(crate) struct SessionFlow {
    pub compiled: Arc<Compiled>,
    pub chosen_by: ChosenBy,
    pub choice: FlowChoice,
}

/// `lsp` for an agent without Edit files: its renames and code actions,
/// which write, are refused.
struct ReadOnlyLsp(Arc<dyn Tool>);

impl Tool for ReadOnlyLsp {
    fn spec(&self) -> dove_llm::ToolSpec {
        self.0.spec()
    }

    fn tier(&self, args: &Value) -> ToolTier {
        self.0.tier(args)
    }

    fn concurrency(&self, args: &Value) -> crate::tools::Concurrency {
        self.0.concurrency(args)
    }

    fn run(&self, args: Value, cx: &ToolCx) -> ToolOutput {
        if self.0.tier(&args).tier == Tier::Write {
            return util::err(
                "You can't change files: this agent's Flock flow doesn't give it Edit files, so `lsp` only reads (no renames or code actions).",
            );
        }
        self.0.run(args, cx)
    }
}

impl Shared {
    /// The session's guards now.
    pub fn guards(&self) -> Arc<crate::guards::engine::GuardBook> {
        self.guards.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Read the guards of `cwd` again when their files or settings changed
    /// since; `true` when they did.
    pub fn refresh_guards(&self, cwd: &Path) -> bool {
        let stamp = crate::guards::load_stamp(cwd, &self.agent_dir);
        if stamp == self.guards().stamp {
            return false;
        }
        let book = Arc::new(crate::guards::engine::GuardBook::load(cwd, &self.agent_dir));
        *self.guards.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = book;
        true
    }

    /// A fresh set of the builtin (or test) tools, with `service` over the
    /// session's services and `build` and `browser` watched by the app;
    /// `task` is each agent's own ([`Self::agent_tools`]), and so is a
    /// `bash` that keeps a silent command as a service.
    pub fn local_tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut tools = match &self.hooks.tools {
            Some(make) => make(),
            None => crate::tools::builtin_tools(),
        };
        for tool in &mut tools {
            match tool.spec().name.as_str() {
                "service" => *tool = Arc::new(crate::tools::service::ServiceTool::new(self.services.clone())),
                // A test's own `build` stays (its fake answers); the builtin one is watched.
                "build" if self.hooks.tools.is_none() => *tool = Arc::new(crate::tools::build::BuildTool::new(self.watch.builds.clone())),
                "browser" if self.watch.browser.is_some() => {
                    *tool = Arc::new(crate::tools::browser::BrowserTool::watched(self.watch.browser.clone()));
                }
                // `tools.editMode` picks the format `edit` leads with; `auto`
                // is settled per model when the agent's tools are built.
                "edit" if self.hooks.tools.is_none() => {
                    let mode = self.live.read().unwrap_or_else(PoisonError::into_inner).edit_mode;
                    *tool = Arc::new(crate::tools::edit::EditTool::with_mode(mode));
                }
                "memory_recall" => *tool = Arc::new(crate::tools::memory::MemoryRecallTool::new(Some(self.sessions.clone()))),
                "memory_read" => *tool = Arc::new(crate::tools::memory::MemoryReadTool::new(Some(self.sessions.clone()))),
                _ => {}
            }
        }
        // Settings › Tools and MCP servers › Browser off: agents go without it.
        if self.hooks.tools.is_none() && !self.live.read().unwrap_or_else(PoisonError::into_inner).browser {
            tools.retain(|tool| tool.spec().name != "browser");
        }
        tools
    }

    /// Local tools for a solo session with no flow (`FlowChoice::Off`) or an
    /// unpromoted `/btw` side thread: every local tool the session allows
    /// (respecting `read_only`, `SessionBash`, `browser`, `graph`, etc.),
    /// without `task`.
    pub fn solo_tools(&self) -> Vec<Arc<dyn Tool>> {
        if self.settings.read_only {
            return self
                .local_tools()
                .into_iter()
                .filter_map(|tool| {
                    let name = tool.spec().name;
                    if !READ_ONLY_TOOLS.contains(&name.as_str()) {
                        return None;
                    }
                    if name == "lsp" {
                        return Some(Arc::new(ReadOnlyLsp(tool)) as Arc<dyn Tool>);
                    }
                    Some(tool)
                })
                .collect();
        }
        let tools = self.local_tools();
        let serviced = self.hooks.tools.is_none() && tools.iter().any(|tool| tool.spec().name == "service");
        tools
            .into_iter()
            .filter_map(|tool| {
                let name = tool.spec().name;
                if name == "task" {
                    return None;
                }
                if name == "bash" && serviced {
                    return Some(Arc::new(crate::tools::bash::SessionBash::new(self.services.clone())) as Arc<dyn Tool>);
                }
                Some(tool)
            })
            .collect()
    }

    /// The local tools an agent of `node` at `depth` gets in `compiled`:
    /// those its definition allows, `task` listing the agents it may hand
    /// work to (none, or as deep as the flow goes: no `task`), `lsp` that
    /// only reads without Edit files. `None`: the conductor (no `task`).
    pub fn agent_tools(&self, compiled: &Compiled, node: Option<&NodePath>, depth: usize) -> Vec<Arc<dyn Tool>> {
        if self.settings.read_only {
            return self
                .local_tools()
                .into_iter()
                .filter_map(|tool| {
                    let name = tool.spec().name;
                    if !READ_ONLY_TOOLS.contains(&name.as_str()) {
                        return None;
                    }
                    if name == "lsp" {
                        return Some(Arc::new(ReadOnlyLsp(tool)) as Arc<dyn Tool>);
                    }
                    Some(tool)
                })
                .collect();
        }
        let agent = node.and_then(|node| compiled.agent(node));
        let children = compiled.children_of(node);
        let task: Option<Arc<dyn Tool>> = (depth < compiled.max_depth() && !children.is_empty()).then(|| {
            let defs: Vec<AgentDef> = children.iter().map(|child| child.def.clone()).collect();
            let pick_models = children.iter().any(|child| child.parent_picks_model);
            Arc::new(if compiled.is_builtin() { TaskTool::new(&defs, pick_models) } else { TaskTool::for_flow(&defs, pick_models) })
                as Arc<dyn Tool>
        });
        let allowed = agent.and_then(|agent| agent.def.tools.as_ref());
        let read_only_lsp = agent.is_some_and(|agent| agent.read_only_lsp);
        let tools = self.local_tools();
        // A command gone silent is kept as a service only for an agent that
        // has `service` to wait for it and stop it with. (A test's own
        // `bash` stays.)
        let serviced = self.hooks.tools.is_none()
            && allowed.is_none_or(|allowed| allowed.iter().any(|name| name == "service"))
            && tools.iter().any(|tool| tool.spec().name == "service");
        tools
            .into_iter()
            .filter_map(|tool| {
                let name = tool.spec().name;
                if name == "task" {
                    return task.clone();
                }
                if name == "graph"
                    && crate::tools::graph::enabled()
                    && allowed.is_none_or(|allowed| allowed.iter().any(|t| t == "graph" || t == "read" || t == "search"))
                {
                    return Some(tool);
                }
                if allowed.is_some_and(|allowed| !allowed.contains(&name)) {
                    return None;
                }
                if name == "bash" && serviced {
                    return Some(Arc::new(crate::tools::bash::SessionBash::new(self.services.clone())) as Arc<dyn Tool>);
                }
                if name == "lsp" && read_only_lsp {
                    return Some(Arc::new(ReadOnlyLsp(tool)) as Arc<dyn Tool>);
                }
                Some(tool)
            })
            .collect()
    }

    /// The flow the session runs now.
    pub fn flow(&self) -> Arc<Compiled> {
        self.flow.read().unwrap_or_else(PoisonError::into_inner).compiled.clone()
    }

    /// Why the session runs its flow, and as which choice.
    pub fn session_flow(&self) -> SessionFlow {
        self.flow.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn flow_choice(&self) -> FlowChoice {
        self.flow.read().unwrap_or_else(PoisonError::into_inner).choice.clone()
    }

    /// `Command::SetFlow`: the session runs `compiled` from its next prompt.
    pub fn set_flow(&self, compiled: Arc<Compiled>, chosen_by: ChosenBy, choice: FlowChoice) {
        *self.flow.write().unwrap_or_else(PoisonError::into_inner) = SessionFlow { compiled, chosen_by, choice };
    }

    /// `FlowEvent::Loaded` for the flow the session runs now.
    pub fn flow_loaded(&self) -> FlowEvent {
        let flow = self.session_flow();
        let file = &flow.compiled.flow;
        FlowEvent::Loaded {
            flow: file.id.as_str().into(),
            name: file.name.clone(),
            rev: file.rev,
            chosen_by: flow.chosen_by,
            file: dove_flow::to_json(file).into(),
        }
    }

    /// `Command::SetFlow`: the flow `choice` (in `cwd`) compiled for this
    /// session, chosen by the chat, or the built-in and a warning when it
    /// can't run. The caller installs it ([`Self::set_flow`]).
    pub fn choose_flow(&self, choice: FlowChoice, cwd: &Path) -> (SessionFlow, Option<String>) {
        let inputs = FlowInputs {
            agents: &self.agents,
            routing: self.settings.routing,
            allow_unsafe_flow: self.settings.allow_unsafe_flow,
            sessions: &self.sessions,
            agent_dir: &self.agent_dir,
            catalog: &self.catalog,
            creds: &*self.creds,
            mcp: self.mcp.as_deref(),
        };
        let options = StartOptions { cwd: cwd.to_path_buf(), model: None, resume: None, flow: Some(choice) };
        inputs.resolve(&options, None)
    }

    /// Human-readable name of `choice` for a deferred-switch notice, without
    /// compiling or validating it yet.
    pub fn flow_choice_name(&self, choice: &FlowChoice) -> Option<String> {
        let non_empty = |name: String| (!name.trim().is_empty()).then_some(name);
        match choice {
            FlowChoice::Off => Some(dove_flow::default::OFF_NAME.into()),
            FlowChoice::Saved(id) if &**id == dove_flow::OFF_ID => Some(dove_flow::default::OFF_NAME.into()),
            FlowChoice::Builtin => Some("Default team".into()),
            FlowChoice::Saved(id) if &**id == dove_flow::BUILTIN_ID => Some("Default team".into()),
            FlowChoice::File(path) | FlowChoice::TestRun { file: Some(path), .. } => {
                dove_flow::project::read(path).ok().and_then(|flow| non_empty(flow.name))
            }
            FlowChoice::Saved(id) | FlowChoice::TestRun { flow: id, .. } => dove_flow::FlowStore::open(&self.agent_dir)
                .load(&dove_flow::FlowId::new(id.as_ref()))
                .ok()
                .and_then(|flow| non_empty(flow.name)),
        }
    }

    /// The MCP surface of an agent granted `allow`: none, the session's
    /// whole frozen snapshot, or a view of it (one per grant, shared).
    /// `model` is the asking agent's: the first request's model sets the
    /// session's direct-tools budget ([`Self::mcp_snapshot`]).
    pub fn mcp_view(&self, allow: &McpAllow, model: Option<&Model>) -> Option<Arc<McpSnapshot>> {
        let snapshot = match allow {
            McpAllow::None => return None,
            McpAllow::All => return self.mcp_snapshot(model),
            McpAllow::Servers(_) => self.mcp_snapshot(model)?,
        };
        let mut views = self.mcp_views.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, view)) = views.iter().find(|(grant, _)| grant == allow) {
            return Some(view.clone());
        }
        let view = Arc::new(snapshot.view(allow));
        views.push((allow.clone(), view.clone()));
        Some(view)
    }

    /// The `web` search of an agent on `model`: a search API the user has a
    /// key for (Parallel, Exa, Kagi, Tavily, in that order), else the
    /// `@runner` model (as assigned, else the light tier of `model`'s
    /// provider whatever the routing: reading results needs no strong
    /// model) when its provider is `model`'s and searches on its servers,
    /// else `model` when its provider does; `None` when none can, and `web`
    /// then only fetches.
    pub fn web_searcher(&self, model: &Model) -> Option<Arc<dyn Searcher>> {
        if let Some(&engine) = Engine::PREFERRED.iter().find(|engine| self.creds.has_credential(engine.provider())) {
            return Some(Arc::new(EngineSearch { engine, creds: self.creds.clone() }));
        }
        let searches = |candidate: &Model| self.providers.get(candidate.api).is_some_and(|p| p.supports_web_search(candidate));
        let chosen = self
            .resolve_model_for("@runner", Some(model))
            .or_else(|| self.with_resolver(|resolver| resolver.derived("runner", Some(model), 0)))
            .map(|(runner, _)| runner)
            .filter(|runner| runner.provider == model.provider && searches(runner))
            .or_else(|| searches(model).then(|| model.clone()))?;
        Some(Arc::new(ModelSearch { providers: self.providers.clone(), creds: self.creds.clone(), model: chosen }))
    }

    /// The session's MCP surface. The first call freezes it, once the
    /// servers settled or after [`MCP_FREEZE`], with a direct-tools budget
    /// from `model`'s context window; every agent of the session then gets
    /// exactly this.
    pub fn mcp_snapshot(&self, model: Option<&Model>) -> Option<Arc<McpSnapshot>> {
        let hub = self.mcp.as_ref()?;
        Some(
            self.mcp_frozen
                .get_or_init(|| {
                    hub.wait_ready(MCP_FREEZE);
                    let budget = crate::mcp::deferred::direct_budget(model.map_or(0, |model| model.context_window));
                    Arc::new(McpSnapshot::freeze(hub, budget))
                })
                .clone(),
        )
    }

    /// The snapshot, if it is frozen already.
    pub fn frozen_mcp(&self) -> Option<Arc<McpSnapshot>> {
        self.mcp_frozen.get().cloned()
    }

    /// A model by selector (see [`crate::roles`]): `provider/id`, a unique
    /// `id`, or `@role`, each optionally with a `:<effort>` / `:off` suffix.
    /// The first candidate that has a credential wins; the effort is
    /// `Some(None)` for `:off`.
    pub fn resolve_model(&self, selector: &str) -> Option<Resolved> {
        self.resolve_model_for(selector, None)
    }

    /// [`Self::resolve_model`], with derived roles anchored on `anchor` (the
    /// conversation's model): `@runner` under a GPT lead stays on GPT.
    pub fn resolve_model_for(&self, selector: &str, anchor: Option<&Model>) -> Option<Resolved> {
        self.with_resolver(|resolver| resolver.resolve(selector, anchor))
    }

    /// The session agent's model when nobody picked one: `roles.lead`, else
    /// the newest strong model of the logged-in family.
    pub fn lead_model(&self) -> Option<Resolved> {
        self.with_resolver(lead_model)
    }

    /// Re-read `config.json` when its stamp changed. Returns the current
    /// generation and, when the file exists but can't be used (the old
    /// settings stay), why.
    pub fn reload_config(&self) -> (u64, Option<String>) {
        let mut state = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        let stamp = config_stamp(&self.agent_dir);
        if stamp == state.stamp {
            return (state.generation, None);
        }
        state.stamp = stamp;
        let (mut settings, warning) = Settings::load(&self.agent_dir);
        if warning.is_some() {
            return (state.generation, warning);
        }
        settings.apply(&state.overrides);
        crate::privacy::set_patterns(&settings.never_send);
        *self.live.write().unwrap_or_else(PoisonError::into_inner) = settings;
        state.generation += 1;
        (state.generation, None)
    }

    /// A copy of the current settings.
    pub fn live_settings(&self) -> Settings {
        self.live.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether idle prompt-cache keep-warm pings are disabled right now
    /// (by explicit override or while this session is an unpromoted `/btw`
    /// side thread).
    pub fn keep_warm_disabled(&self) -> bool {
        self.settings.disable_keep_warm || self.unpromoted_side_thread.load(Ordering::Relaxed)
    }

    /// Whether background memory consolidation is skipped right now (by
    /// explicit override or while this session is an unpromoted `/btw` side
    /// thread).
    pub fn skip_memory_consolidation(&self) -> bool {
        self.settings.skip_memory_consolidation || self.unpromoted_side_thread.load(Ordering::Relaxed)
    }

    /// Whether this session is currently an unpromoted `/btw` side thread.
    pub fn is_unpromoted_side_thread(&self) -> bool {
        self.unpromoted_side_thread.load(Ordering::Relaxed)
    }

    /// Clear the unpromoted side-thread flag when promoted in place so idle
    /// keep-warm and memory consolidation resume without restarting the session.
    pub fn promote_side_thread(&self) {
        self.unpromoted_side_thread.store(false, Ordering::Relaxed);
    }

    /// The provider told one agent to come back in `wait`: hold every
    /// agent's requests to it with this credential until then.
    pub fn hold_requests(&self, model: &Model, auth: &ResolvedAuth, wait: Duration) {
        let until = Instant::now() + wait;
        let mut holds = self.rate_holds.lock().unwrap_or_else(PoisonError::into_inner);
        let held = holds.entry((model.provider.clone(), auth.credential_id)).or_insert(until);
        *held = (*held).max(until);
    }

    /// How much longer requests to `model`'s provider with this credential
    /// are held back ([`Self::hold_requests`]).
    pub fn held_for(&self, model: &Model, auth: &ResolvedAuth) -> Option<Duration> {
        let holds = self.rate_holds.lock().unwrap_or_else(PoisonError::into_inner);
        let left = holds.get(&(model.provider.clone(), auth.credential_id))?.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// Roles and routing as they are now: agents spawned after a change get
    /// the new assignment.
    fn with_resolver<T>(&self, f: impl FnOnce(&Resolver) -> T) -> T {
        let live = self.live.read().unwrap_or_else(PoisonError::into_inner);
        f(&Resolver { catalog: &self.catalog, creds: &*self.creds, roles: &live.roles, derive: live.routing == Routing::Mixed })
    }
}

/// [`Searcher`] on one model with the session's credentials.
struct ModelSearch {
    providers: Arc<Providers>,
    creds: Arc<dyn CredentialSource>,
    model: Model,
}

impl Searcher for ModelSearch {
    fn model(&self) -> String {
        format!("{}/{}", self.model.provider, self.model.id)
    }

    fn search(&self, query: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
        let provider = self.model.provider.as_ref();
        let auth = match self.creds.resolve(provider) {
            Ok(Some(auth)) => auth,
            Ok(None) => return Err(format!("No credential for {provider}.")),
            Err(error) => return Err(format!("Can't load the credential for {provider}: {error:#}")),
        };
        let Some(api) = self.providers.get(self.model.api) else { return Err(format!("No provider speaks {:?}.", self.model.api)) };
        let options = StreamOptions { abort: abort.clone(), ..StreamOptions::default() };
        api.web_search(&self.model, query, &options, &auth)
    }
}

/// [`Searcher`] on a search API with the user's key for it.
struct EngineSearch {
    engine: Engine,
    creds: Arc<dyn CredentialSource>,
}

impl Searcher for EngineSearch {
    fn model(&self) -> String {
        self.engine.label().to_owned()
    }

    fn search(&self, query: &str, abort: &AbortSignal) -> Result<SearchAnswer, String> {
        let provider = self.engine.provider();
        match self.creds.resolve(provider) {
            Ok(Some(auth)) => self.engine.search(query, &auth, abort),
            Ok(None) => Err(format!("No credential for {provider}.")),
            Err(error) => Err(format!("Can't load the credential for {provider}: {error:#}")),
        }
    }
}

/// `"high"` → `High`; `None` for anything else (`off`, `auto`, unknown).
pub(crate) fn parse_effort(name: &str) -> Option<Effort> {
    serde_json::from_value(Value::String(name.trim().to_lowercase())).ok()
}

/// How hard a session thinks: `thinking` in `config.json`, `flock --effort`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thinking {
    Off,
    Level(Effort),
    /// The model's lowest useful effort (`low`, else the nearest level up),
    /// then `high` once, for good, when the task proves hard
    /// (`agent_loop::auto_effort`).
    Auto,
}

impl Thinking {
    /// `auto`, `off` (or `none`), or an effort; `None` for anything else.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "auto" => Some(Thinking::Auto),
            "off" | "none" => Some(Thinking::Off),
            other => parse_effort(other).map(Thinking::Level),
        }
    }

    /// What `config.json` holds: `auto`, `off`, `high`.
    pub fn name(self) -> String {
        match self {
            Thinking::Off => "off".into(),
            Thinking::Auto => "auto".into(),
            Thinking::Level(effort) => crate::agent_loop::effort_name(effort),
        }
    }

    /// The fixed level it sets (`None`: off, or Auto).
    pub fn level(self) -> Option<Effort> {
        match self {
            Thinking::Level(effort) => Some(effort),
            Thinking::Off | Thinking::Auto => None,
        }
    }
}

/// `agent_dir/config.json`: `roles` (role → selector), `routing`
/// (`inherit` | `mixed`), `thinking` (the
/// default effort, `off`, or `auto`: [`Thinking::Auto`]), `flockThinking` (the effort of a lead that
/// hands work out, `medium` unless set; `off`: its session's),
/// `approvals.{mode, tools.<tool>}` and
/// `compaction.{enabled, reserveTokens, keepRecentTokens, thresholdTokens,
/// thresholdPercent, carryFactor}` (`carryFactor: 0` condenses only when
/// the window fills), `isolation.merge` (`patch`, `markers`, `review`),
/// `computer.headsUp` (`false`: the computer tool acts without a heads-up),
/// `tools.editDiagnostics` (`false`: write and edit don't ask a running
/// language server about the code they wrote) and `tools.editMode`
/// (`auto`, the default: `edit` leads with `lines` for frontier models and
/// with `replace` for the rest; `replace` or `lines` for every model; all
/// formats are accepted either way).
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub approval: ApprovalPolicy,
    pub roles: HashMap<String, String>,
    pub routing: Routing,
    pub default_thinking: Thinking,
    /// The effort a lead that thinks harder looks at a new job with, and
    /// goes on with once it has handed work out (`Agent::first_look`);
    /// `None`: always its session's.
    pub flock_thinking: Option<Effort>,
    pub compaction: CompactionSettings,
    /// [`Overrides::max_turns`]; `None` is unlimited.
    pub max_turns: Option<u32>,
    /// `isolation.merge`: what an isolated agent's changes do when it
    /// finishes, unless its `task` item says (`patch`, `markers`, `review`).
    pub isolation_merge: MergeMode,
    /// `computer.headsUp`: a heads-up before the computer tool first acts on
    /// a window (on unless `false`).
    pub computer_heads_up: bool,
    /// `tools.editDiagnostics`: after a write or edit, new errors a running
    /// language server reports near the change (on unless `false`).
    pub edit_diagnostics: bool,
    /// `tools.editMode`: which format `edit` describes first.
    pub edit_mode: EditMode,
    /// `privacy.neverSend`: files no model reads ([`crate::privacy`]).
    pub never_send: Vec<String>,
    /// `privacy.fileList`: a session's first message opens with the
    /// project's digest (its file list and manifests); on unless `false`.
    pub file_list: bool,
    /// `tools.browser`: agents get the built-in `browser` tool; on unless
    /// `false`.
    pub browser: bool,
    /// Pure read-only tool sandbox (when [`Overrides::read_only`] is set).
    pub read_only: bool,
    /// Disable background idle prompt-cache keep-warm pings.
    pub disable_keep_warm: bool,
    /// Skip offline sleep-time memory consolidation.
    pub skip_memory_consolidation: bool,
    /// Bypass hard-blocking FlowIR static verification errors (`flock --allow-unsafe-flow`).
    pub allow_unsafe_flow: bool,
}

impl Default for Settings {
    /// Defaults: yolo, thinking `high`.
    fn default() -> Self {
        Self {
            approval: ApprovalPolicy::new(ApprovalMode::Yolo),
            roles: HashMap::new(),
            routing: Routing::default(),
            default_thinking: Thinking::Level(Effort::High),
            flock_thinking: Some(Effort::Medium),
            compaction: CompactionSettings::default(),
            max_turns: None,
            isolation_merge: MergeMode::Patch,
            computer_heads_up: true,
            edit_diagnostics: true,
            edit_mode: EditMode::Auto,
            never_send: crate::privacy::DEFAULT_NEVER_SEND.iter().map(|pattern| (*pattern).to_owned()).collect(),
            file_list: true,
            browser: true,
            read_only: false,
            disable_keep_warm: false,
            skip_memory_consolidation: false,
            allow_unsafe_flow: false,
        }
    }
}

impl Settings {
    /// The settings, and a warning when the file exists but can't be used.
    pub fn load(agent_dir: &Path) -> (Self, Option<String>) {
        let (mut settings, warning) = Self::load_file(agent_dir);
        // Rules added with Always allow, and the record of what ran, live
        // beside the config.
        settings.approval.agent_dir = Some(agent_dir.to_path_buf());
        (settings, warning)
    }

    fn load_file(agent_dir: &Path) -> (Self, Option<String>) {
        let (values, warning) = dove_config::agent::load_resolved_agent_values(agent_dir);
        (Self::from_resolved_map(&values), warning)
    }

    #[cfg(test)]
    pub fn from_json(value: &Value) -> Self {
        let mut merged = dove_config::agent::translate_legacy_agent_config(value);
        if let Some(obj) = value.as_object() {
            for (k, v) in obj {
                if k.contains('.') && !v.is_null() {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        Self::from_resolved_map(&merged)
    }

    /// Parse runtime settings from a resolved `dove-config` dotted settings map.
    pub fn from_resolved_map(map: &serde_json::Map<String, Value>) -> Self {
        use dove_config::agent::keys;
        let mut settings = Self::default();
        if let Some(level) = map.get(keys::EFFORT).and_then(Value::as_str) {
            settings.default_thinking = Thinking::parse(level).unwrap_or(Thinking::Off);
        }
        if let Some(level) = map.get(keys::LEAD_EFFORT).and_then(Value::as_str) {
            settings.flock_thinking = parse_effort(level);
        }
        if let Some(roles) = map.get(keys::ROLES).and_then(Value::as_object) {
            settings.roles = roles.iter().filter_map(|(role, selector)| Some((role.clone(), selector.as_str()?.to_owned()))).collect();
        }
        if let Some(sel) = map.get(keys::SUGGESTIONS_MODEL).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            settings.roles.insert("suggestions".to_owned(), sel.to_owned());
        }
        if let Some(sel) = map.get(keys::TITLES_MODEL).and_then(Value::as_str).filter(|s| !s.is_empty()) {
            settings.roles.insert("titles".to_owned(), sel.to_owned());
        }
        if let Some(routing) = map.get(keys::ROUTING).and_then(Value::as_str).and_then(Routing::parse) {
            settings.routing = routing;
        }
        if let Some(mode) = map.get(keys::APPROVAL_MODE).and_then(Value::as_str).and_then(ApprovalMode::parse) {
            settings.approval.mode = mode;
        }
        if let Some(per_tool) = map.get(keys::TOOL_APPROVALS).and_then(Value::as_object) {
            for (tool, policy) in per_tool {
                if let Some(policy) = policy.as_str().and_then(Policy::parse) {
                    settings.approval.per_tool.insert(tool.clone(), policy);
                }
            }
        }
        settings.approval.rules = crate::permissions::Rules::from_resolved_map(map);

        // Compaction: first apply advanced object if present, then the UI's `agents.compact`.
        if let Some(compaction) = map.get(keys::COMPACTION).and_then(Value::as_object) {
            let number = |key: &str| compaction.get(key).and_then(Value::as_u64);
            let c = &mut settings.compaction;
            if let Some(enabled) = compaction.get("enabled").and_then(Value::as_bool) {
                c.enabled = enabled;
            }
            if let Some(reserve) = number("reserveTokens") {
                c.reserve_tokens = Some(reserve);
            }
            if let Some(keep) = number("keepRecentTokens") {
                c.keep_recent_tokens = keep;
            }
            c.threshold_tokens = number("thresholdTokens").or(c.threshold_tokens);
            if let Some(percent) = compaction.get("thresholdPercent").and_then(Value::as_f64) {
                c.threshold_percent = Some(percent as f32);
            }
            if let Some(factor) = compaction.get("carryFactor").and_then(Value::as_f64) {
                c.carry_factor = (factor > 0.0).then_some(factor as f32);
            }
        }
        if let Some(compact) = map.get(keys::COMPACT).and_then(Value::as_str) {
            if compact == "off" {
                settings.compaction.enabled = false;
            } else if let Ok(percent) = compact.parse::<f64>() {
                settings.compaction.enabled = true;
                settings.compaction.threshold_percent = Some((percent / 100.0) as f32);
            }
        }

        if let Some(mode) = map.get(keys::ISOLATION_MERGE).and_then(Value::as_str).and_then(MergeMode::parse) {
            settings.isolation_merge = mode;
        }
        if let Some(on) = map.get(keys::HEADS_UP).and_then(Value::as_bool) {
            settings.computer_heads_up = on;
        }
        if let Some(on) = map.get(keys::EDIT_DIAGNOSTICS).and_then(Value::as_bool) {
            settings.edit_diagnostics = on;
        }
        if let Some(mode) = map.get(keys::EDIT_MODE).and_then(Value::as_str).and_then(EditMode::parse) {
            settings.edit_mode = mode;
        }
        if let Some(list) = map.get(keys::NEVER_SEND).and_then(Value::as_array) {
            settings.never_send = list.iter().filter_map(Value::as_str).map(str::to_owned).collect();
        }
        if let Some(on) = map.get(keys::BROWSER).and_then(Value::as_bool) {
            settings.browser = on;
        }
        if let Some(on) = map.get(keys::FILE_LIST).and_then(Value::as_bool) {
            settings.file_list = on;
        }
        settings
    }

    /// The session's [`Overrides`] on top of the file.
    pub fn apply(&mut self, overrides: &Overrides) {
        if let Some(mode) = overrides.approval {
            self.approval.mode = mode;
        }
        self.approval.allow_publish |= overrides.allow_publish;
        for (role, selector) in &overrides.roles {
            self.roles.insert(role.clone(), selector.clone());
        }
        self.routing = overrides.routing.unwrap_or(self.routing);
        self.max_turns = overrides.max_turns.or(self.max_turns);
        self.compaction.threshold_tokens = overrides.compact_at.or(self.compaction.threshold_tokens);
        self.compaction.keep_recent_tokens = overrides.keep_recent.unwrap_or(self.compaction.keep_recent_tokens);
        self.flock_thinking = overrides.flock_thinking.unwrap_or(self.flock_thinking);
        self.default_thinking = overrides.thinking.unwrap_or(self.default_thinking);
        self.read_only |= overrides.read_only;
        self.disable_keep_warm |= overrides.disable_keep_warm;
        self.skip_memory_consolidation |= overrides.skip_memory_consolidation;
        self.allow_unsafe_flow |= overrides.allow_unsafe_flow;
    }
}

/// The user's home directory (`DOVE_HOME` in a test instance).
pub(crate) fn home_dir() -> Option<PathBuf> {
    dove_home::home_dir()
}

/// What a session starts from: the shared state, the session to resume and
/// a settings warning.
type Prepared = (Arc<Shared>, Option<SessionInfo>, Option<String>);

#[cfg(test)]
pub(crate) fn test_prepare(deps: RuntimeDeps, options: &StartOptions) -> anyhow::Result<Arc<Shared>> {
    Ok(prepare(deps, options, Hooks::default())?.0)
}

fn prepare(deps: RuntimeDeps, options: &StartOptions, hooks: Hooks) -> anyhow::Result<Prepared> {
    fs::create_dir_all(&deps.agent_dir).with_context(|| format!("can't create the agent directory {}", deps.agent_dir.display()))?;
    let resume = match &options.resume {
        Some(id) => Some(deps.sessions.open_session(id).with_context(|| format!("can't resume session {id}"))?),
        None => None,
    };
    let stamp = config_stamp(&deps.agent_dir);
    let (mut settings, settings_warning) = Settings::load(&deps.agent_dir);
    crate::privacy::set_patterns(&settings.never_send);
    settings.apply(&deps.overrides);
    // An unpromoted `/btw` side thread keeps the same tools, MCP servers, and
    // permissions as the main session, while skipping idle keep-warm pings and
    // background memory consolidation until promoted.
    let unpromoted_side_thread =
        resume.as_ref().is_some_and(|info| deps.sessions.side_thread(&info.id).ok().flatten().is_some_and(|side| side.is_unpromoted()));
    let agents = discover_agents(&options.cwd, &deps.agent_dir);
    let flows = FlowInputs {
        agents: &agents,
        routing: settings.routing,
        allow_unsafe_flow: settings.allow_unsafe_flow,
        sessions: &deps.sessions,
        agent_dir: &deps.agent_dir,
        catalog: &deps.catalog,
        creds: &*deps.creds,
        mcp: deps.mcp.as_deref(),
    };
    let (flow, flow_warning) = flows.resolve(options, resume.as_ref());
    if let Some(info) = &resume
        && matches!(deps.sessions.session_flow(&info.id), Ok(None))
        && let Err(error) = deps.sessions.set_session_flow(&info.id, &flow.compiled.flow, flow.chosen_by)
    {
        log::warn!("can't keep session {}'s Flock flow: {error:#}", info.id);
    }
    let warning = match (settings_warning, flow_warning) {
        (Some(settings), Some(flow)) => Some(format!("{settings}\n\n{flow}")),
        (settings, flow) => settings.or(flow),
    };
    let guards = Arc::new(crate::guards::engine::GuardBook::load(&options.cwd, &deps.agent_dir));
    let wait_limits = hooks.wait_limits;
    let shared = Arc::new(Shared {
        live: RwLock::new(settings.clone()),
        config: Mutex::new(ConfigState { stamp, generation: 0, overrides: deps.overrides.clone() }),
        agents,
        flow: RwLock::new(flow),
        mcp_views: Mutex::default(),
        providers: deps.providers,
        catalog: deps.catalog,
        creds: deps.creds,
        sessions: deps.sessions,
        mcp: deps.mcp,
        agent_dir: deps.agent_dir,
        guards: RwLock::new(guards),
        unpromoted_side_thread: AtomicBool::new(unpromoted_side_thread),
        settings,
        hooks,
        host_tools: deps.overrides.host_tools.clone(),
        services: crate::tools::service::Services::with_limits(deps.overrides.watch.services.clone(), wait_limits),
        watch: deps.overrides.watch.clone(),
        mcp_frozen: OnceLock::new(),
        warm: Arc::default(),
        rate_holds: Mutex::default(),
        hold: Default::default(),
        stops: Default::default(),
    });
    Ok((shared, resume, warning))
}

/// What choosing a session's flow reads.
struct FlowInputs<'a> {
    agents: &'a [AgentDef],
    routing: Routing,
    allow_unsafe_flow: bool,
    sessions: &'a SessionStore,
    agent_dir: &'a Path,
    catalog: &'a Catalog,
    creds: &'a dyn CredentialSource,
    mcp: Option<&'a McpHub>,
}

impl FlowInputs<'_> {
    /// The flow a session runs (flow-design.md §2.4): a resumed chat's own,
    /// else the one chosen (the chat's chip, a test run, `flock --flow`),
    /// else its project's, else the default for other projects, else the
    /// built-in. A flow that can't run falls back to the built-in, with a
    /// warning naming it: a session never fails to start over a flow.
    fn resolve(&self, options: &StartOptions, resume: Option<&SessionInfo>) -> (SessionFlow, Option<String>) {
        let store = dove_flow::FlowStore::open(self.agent_dir);
        if let Some(info) = resume {
            match self.sessions.session_flow(&info.id) {
                Ok(Some((flow, chosen_by))) => {
                    if flow.id.as_str() == dove_flow::OFF_ID {
                        return (self.off(chosen_by), None);
                    }
                    let choice = match flow.id.as_str() {
                        dove_flow::BUILTIN_ID => FlowChoice::Builtin,
                        id => FlowChoice::Saved(id.into()),
                    };
                    return self.runnable(Ok(flow), chosen_by, choice);
                }
                Ok(None) => {}
                Err(error) => log::warn!("can't read session {}'s Flock flow: {error:#}", info.id),
            }
        }
        let saved = |id: &str| store.load(&dove_flow::FlowId::new(id)).map_err(|error| error.to_string());
        match &options.flow {
            Some(FlowChoice::Off) => (self.off(ChosenBy::Chat), None),
            Some(FlowChoice::Saved(id)) if &**id == dove_flow::OFF_ID => (self.off(ChosenBy::Chat), None),
            Some(choice @ FlowChoice::Builtin) => (self.builtin(ChosenBy::Chat, choice.clone()), None),
            Some(FlowChoice::Saved(id)) if &**id == dove_flow::BUILTIN_ID => (self.builtin(ChosenBy::Chat, FlowChoice::Builtin), None),
            Some(choice @ (FlowChoice::File(path) | FlowChoice::TestRun { file: Some(path), .. })) => {
                let flow = fs::read_to_string(path)
                    .map_err(|error| format!("can't read {}: {error}", path.display()))
                    .and_then(|text| dove_flow::parse(&text).map_err(|error| error.to_string()));
                self.runnable(flow, ChosenBy::Chat, choice.clone())
            }
            Some(choice @ (FlowChoice::Saved(id) | FlowChoice::TestRun { flow: id, .. })) => {
                self.runnable(saved(id), ChosenBy::Chat, choice.clone())
            }
            None => {
                let (id, mapped) = store.resolve(&options.cwd);
                let chosen_by = match mapped {
                    dove_flow::MappedBy::Project => ChosenBy::Project,
                    dove_flow::MappedBy::Default => ChosenBy::Default,
                    dove_flow::MappedBy::Builtin => ChosenBy::Builtin,
                };
                match id {
                    Some(id) if id.as_str() == dove_flow::OFF_ID => (self.off(chosen_by), None),
                    // A project's own flow (`.dove/flows/<slug>.json`): this
                    // checkout's copy of it.
                    Some(id) if dove_flow::project::referenced(&id).is_some() => {
                        let flow = dove_flow::project::mapped_file(&options.cwd, &id)
                            .ok_or_else(|| {
                                format!("{}.json isn't in .dove/flows any more.", dove_flow::project::referenced(&id).unwrap_or_default())
                            })
                            .and_then(|path| dove_flow::project::read(&path).map(|flow| (path, flow)).map_err(|error| error.to_string()));
                        match flow {
                            Ok((path, flow)) => self.runnable(Ok(flow), chosen_by, FlowChoice::File(path)),
                            Err(error) => self.runnable(Err(error), chosen_by, FlowChoice::Saved(id.as_str().into())),
                        }
                    }
                    Some(id) if id.as_str() != dove_flow::BUILTIN_ID => {
                        self.runnable(saved(id.as_str()), chosen_by, FlowChoice::Saved(id.as_str().into()))
                    }
                    _ => (self.builtin(chosen_by, FlowChoice::Builtin), None),
                }
            }
        }
    }

    fn off(&self, chosen_by: ChosenBy) -> SessionFlow {
        SessionFlow { compiled: Arc::new(Compiled::off()), chosen_by, choice: FlowChoice::Off }
    }

    fn builtin(&self, chosen_by: ChosenBy, choice: FlowChoice) -> SessionFlow {
        SessionFlow { compiled: Arc::new(crate::flow::compile::builtin(self.agents, self.routing)), chosen_by, choice }
    }

    /// `flow` compiled, or the built-in and why not. The built-in itself is
    /// generated again from today's definitions (it is never stored).
    fn runnable(&self, flow: Result<dove_flow::Flow, String>, chosen_by: ChosenBy, choice: FlowChoice) -> (SessionFlow, Option<String>) {
        let fallback = |name: &str, why: &str| {
            let warning = format!("The Flock flow ‘{name}’ can't run: {why} This chat runs Flock (default) instead.");
            (self.builtin(chosen_by, FlowChoice::Builtin), Some(warning))
        };
        let flow = match flow {
            Ok(flow) => flow,
            Err(error) => {
                let name = match &choice {
                    FlowChoice::File(path) => path.display().to_string(),
                    FlowChoice::Saved(id) | FlowChoice::TestRun { flow: id, .. } => id.to_string(),
                    FlowChoice::Off => dove_flow::default::OFF_NAME.to_owned(),
                    FlowChoice::Builtin => dove_flow::default::NAME.to_owned(),
                };
                return fallback(&name, &sentence(&error));
            }
        };
        if flow.id.as_str() == dove_flow::OFF_ID && matches!(choice, FlowChoice::Off) {
            return (self.off(chosen_by), None);
        }
        if flow.id.as_str() == dove_flow::BUILTIN_ID && matches!(choice, FlowChoice::Builtin) {
            return (self.builtin(chosen_by, choice), None);
        }
        let options = crate::flow::compile::CompileOptions { allow_unsafe: self.allow_unsafe_flow };
        let compiled = match crate::flow::compile::compile_with(&flow, self.agents, self.routing, options) {
            Ok(compiled) => compiled,
            Err(problems) => {
                let why = problems.iter().map(|problem| sentence(&problem.message)).collect::<Vec<_>>().join(" ");
                return fallback(&flow.name, &why);
            }
        };
        let mut problems = crate::flow::check::check(&flow, self.catalog, self.creds, self.mcp);
        // A missing sign-in fails its node when it is about to run; an
        // unknown model or MCP server can't run at all.
        if let Some(blocking) =
            problems.iter().find(|problem| problem.severity == dove_flow::Severity::Error && matches!(problem.code, "C01" | "C03" | "C05"))
        {
            return fallback(&flow.name, &sentence(&blocking.message));
        }
        let (_, verify_warnings) = crate::flow::compile::verify_problems(&flow, self.allow_unsafe_flow);
        problems.extend(verify_warnings.into_iter().filter(|problem| problem.severity != dove_flow::Severity::Error));
        let warning = (!problems.is_empty()).then(|| {
            let messages: Vec<&str> = problems.iter().map(|problem| problem.message.as_str()).collect();
            format!("Flock flow ‘{}’: {}", flow.name, messages.join(" "))
        });
        (SessionFlow { compiled: Arc::new(compiled), chosen_by, choice }, warning)
    }
}

/// `text` ending in a full stop.
fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) { text.to_owned() } else { format!("{text}.") }
}

/// What the lead's first request of a new session would carry, without
/// sending anything: for measuring the prompt and tool budget
/// (`flock --stats`).
pub struct RequestPreview {
    pub system: Vec<String>,
    pub tools: Vec<dove_llm::ToolSpec>,
    /// MCP, when configured: deferred or direct, and how many tools the
    /// servers have.
    pub mcp: Option<McpPreview>,
    /// The id of the flow the session runs (`flock` for the built-in).
    pub flow: Option<Arc<str>>,
}

pub struct McpPreview {
    pub deferred: bool,
    pub server_tools: usize,
}

/// Build the lead's first request for `options` (MCP servers get the usual
/// connect deadline) and return it.
pub fn preview_request(deps: RuntimeDeps, options: StartOptions) -> anyhow::Result<RequestPreview> {
    let (shared, _, _) = prepare(deps, &StartOptions { resume: None, ..options.clone() }, Hooks::default())?;
    let (inbox_tx, inbox_rx) = mpsc::channel::<Inbox>();
    let emit: Emit = Arc::new(|_| {});
    let agent = Agent::main(shared.clone(), options, None, inbox_tx, inbox_rx, emit);
    let (system, tools) = agent.preview();
    let mcp = shared.frozen_mcp().map(|snapshot| McpPreview { deferred: snapshot.deferred, server_tools: snapshot.known.len() });
    let flow = Some(shared.flow().flow.id.as_str().into());
    Ok(RequestPreview { system, tools, mcp, flow })
}

pub(crate) fn start_with(deps: RuntimeDeps, options: StartOptions, hooks: Hooks) -> anyhow::Result<Session> {
    let (shared, resume, settings_warning) = prepare(deps, &options, hooks)?;

    let (commands_tx, commands_rx) = smol::channel::unbounded::<Command>();
    let (events_tx, events_rx) = smol::channel::unbounded::<Event>();
    let (inbox_tx, inbox_rx) = mpsc::channel::<Inbox>();

    let forward = inbox_tx.clone();
    thread::Builder::new().name("dove-agent-commands".into()).spawn(move || {
        while let Ok(command) = commands_rx.recv_blocking() {
            if forward.send(Inbox::Ui(command)).is_err() {
                return;
            }
        }
        // The session was dropped without a Close.
        let _ = forward.send(Inbox::Ui(Command::Close));
    })?;
    if let Some(mcp) = &shared.mcp {
        let changes = mcp.subscribe();
        let forward = inbox_tx.clone();
        thread::Builder::new().name("dove-agent-mcp".into()).spawn(move || {
            while let Ok(change) = changes.recv_blocking() {
                if forward.send(Inbox::Mcp(change)).is_err() {
                    return;
                }
            }
        })?;
    }

    let emit: Emit = Arc::new(move |event| {
        let _ = events_tx.try_send(event);
    });
    let agent = Agent::main(shared, options, resume, inbox_tx, inbox_rx, emit);
    thread::Builder::new().name("dove-agent".into()).spawn(move || agent.run_main(settings_warning))?;
    Ok(Session::new(commands_tx, events_rx))
}

#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod tests;
