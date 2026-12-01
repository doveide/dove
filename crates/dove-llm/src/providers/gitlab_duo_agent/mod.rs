//! GitLab Duo Agent (`gitlab-duo-agent`): chat through the Duo Agent
//! Platform's workflow WebSocket, as GitLab's VS Code extension does.
//!
//! A turn: find the root namespace (configured, the workspace's GitLab
//! remote, or the account's groups), make sure its Duo flags are on, pick a
//! project, get socket credentials (`direct_access`), create a workflow, and
//! open the socket with a `startRequest`: an inline flow whose system slot
//! is dove's system prompt, dove's tools as preapproved MCP tools, and the
//! conversation as the goal. The server streams checkpoints (full
//! `ui_chat_log` snapshots, diffed into text and reasoning deltas) and, when
//! the model calls a tool, an action: the turn ends there with the tool call
//! and the socket stays open, so the next turn (ending on the result)
//! answers the action on the same workflow. Step-limit, stall, idle and
//! generic-failure endings restart on a fresh workflow, which replays the
//! conversation through the goal.

pub(crate) mod rest;
pub(crate) mod socket;
pub(crate) mod wire;

#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    ops::ControlFlow,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};

use self::{
    rest::{Connection, GitLab, Namespace, Settings},
    socket::{Connector, Frame, Socket},
    wire::{Action, Checkpoint, EntryKind},
};
use super::{Ending, Provider, Turn, sha256_hex};
use crate::types::{Api, Context, Json, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions};

pub const PROVIDER: &str = "gitlab-duo-agent";
/// No frame within this long (before open or between checkpoints): the
/// connection went half-open; restart once on a fresh workflow.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// How often a waiting read looks at the abort signal.
const POLL: Duration = Duration::from_millis(250);
const MAX_ATTEMPTS: usize = 12;
/// Fresh-workflow restarts after the server's per-workflow step limit.
const MAX_STEP_LIMIT_RESTARTS: usize = 4;
/// Fresh-workflow retries after the server's catch-all FAILED.
const MAX_GENERIC_ERROR_RETRIES: usize = 1;
/// Fresh-workflow restarts after a stall (a byte-identical checkpoint at
/// consecutive tool boundaries).
const MAX_STALL_RESTARTS: usize = 2;
const STALL_ERROR_MESSAGE: &str =
    "GitLab Duo Agent stopped making progress (the workflow's visible history did not advance after multiple restarts).";

/// Environment lookups (`GITLAB_DUO_*`).
type Env = dyn Fn(&str) -> Option<String> + Send + Sync;

pub struct GitLabDuoAgentProvider {
    connector: Arc<Connector>,
    env: Arc<Env>,
    idle_timeout: Duration,
}

impl Default for GitLabDuoAgentProvider {
    fn default() -> Self {
        Self {
            connector: Arc::new(socket::connect),
            env: Arc::new(|name| std::env::var(name).ok()),
            idle_timeout: IDLE_TIMEOUT,
        }
    }
}

impl Provider for GitLabDuoAgentProvider {
    fn api(&self) -> Api {
        Api::GitlabDuoAgent
    }

    fn stream(
        &self,
        model: &Model,
        ctx: &Context,
        opts: &StreamOptions,
        auth: &ResolvedAuth,
        sink: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
    ) {
        let Some((model, auth)) = super::shape(model, auth, opts, sink) else { return };
        let model = model.as_ref();
        Turn::run(model, opts, sink, |turn| self.run(model, ctx, opts, &auth.token, turn));
    }
}

/// An open workflow waiting for the result of the tool it asked for.
struct Session {
    workflow_id: String,
    socket: Box<dyn Socket>,
    pending: Option<Action>,
    seen: Seen,
    last_boundary_len: Option<usize>,
}

/// Checkpoint text already emitted: by message key, and by content
/// signature per turn position (a message renamed across snapshots).
#[derive(Default)]
struct Seen {
    by_key: HashMap<String, String>,
    signatures: HashSet<String>,
}

#[derive(Default)]
struct Account {
    namespace: Option<Namespace>,
    settings_ensured: bool,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Mutex::default);
/// Per credential, instance and workspace: the namespace found and whether
/// its Duo settings were ensured. Keyed by a hash, never the token.
static ACCOUNTS: LazyLock<Mutex<HashMap<String, Account>>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SocketEnd {
    Closed,
    Terminal,
    Approval,
    Action,
    Timeout,
    StepLimit,
    RetryableError,
    Stalled,
    Aborted,
}

enum MessageEnd {
    Continue,
    End(SocketEnd),
}

/// One turn's streaming state.
#[derive(Default)]
struct State {
    active_text: Option<usize>,
    active_thinking: Option<usize>,
    active_key: Option<String>,
    seen: Seen,
    last_checkpoint_len: Option<usize>,
    last_boundary_len: Option<usize>,
    approval: Option<String>,
    /// The turn's error, surfaced at the end.
    error: Option<String>,
    /// A catch-all failure held back while a retry runs.
    retry_error: Option<String>,
    /// Set for a goal past the soft byte budget: an error then reads as a
    /// context overflow, so the session compacts.
    goal_overflow: Option<String>,
    pending: Option<Action>,
}

impl State {
    fn end_blocks(&mut self) {
        self.active_text = None;
        self.active_thinking = None;
    }

    fn emit(&mut self, turn: &mut Turn<'_>, kind: &EntryKind, delta: &str) {
        let index = if *kind == EntryKind::Thinking {
            self.active_text = None;
            *self.active_thinking.get_or_insert_with(|| turn.start_thinking())
        } else {
            self.active_thinking = None;
            *self.active_text.get_or_insert_with(|| turn.start_text())
        };
        turn.delta(index, delta);
    }

    /// Diff a full `ui_chat_log` snapshot against what was emitted. Every
    /// snapshot replays earlier request/tool boundaries, so a boundary only
    /// closes the open block when new text from another message follows it.
    fn checkpoint(&mut self, turn: &mut Turn<'_>, checkpoint: Checkpoint) {
        if let Some((used, _window)) = checkpoint.context_usage {
            turn.msg.usage.input = used;
        }
        self.last_checkpoint_len = Some(checkpoint.content_length);
        let mut position = 0usize;
        let mut crossed = false;
        for entry in checkpoint.entries {
            if entry.kind == EntryKind::Boundary {
                crossed = true;
                position += 1;
                continue;
            }
            let previous = self.seen.by_key.get(&entry.key).cloned();
            let mut hasher = DefaultHasher::new();
            entry.content.hash(&mut hasher);
            let hash = hasher.finish();
            let kind = if entry.kind == EntryKind::Thinking { "thinking" } else { "text" };
            let signature = format!("{position}\0{kind}\0{hash:x}");
            let content_signature = format!("{position}\0content\0{hash:x}");
            let duplicate =
                previous.is_none() && (self.seen.signatures.contains(&signature) || self.seen.signatures.contains(&content_signature));
            let delta = match &previous {
                _ if duplicate => "",
                Some(previous) if entry.content.starts_with(previous.as_str()) => &entry.content[previous.len()..],
                // Rewritten text can't be streamed as a delta.
                Some(_) => "",
                None => entry.content.as_str(),
            }
            .to_owned();
            self.seen.by_key.insert(entry.key.clone(), entry.content.clone());
            self.seen.signatures.insert(signature);
            self.seen.signatures.insert(content_signature);
            if delta.is_empty() {
                continue;
            }
            if self.active_key.as_ref().is_some_and(|key| *key != entry.key) && (crossed || previous.is_none()) {
                self.end_blocks();
            }
            crossed = false;
            self.emit(turn, &entry.kind, &delta);
            self.active_key = Some(entry.key);
        }
    }

    /// One server frame.
    fn message(&mut self, turn: &mut Turn<'_>, text: &str) -> anyhow::Result<MessageEnd> {
        let Ok(event) = serde_json::from_str::<Json>(text) else { return Ok(MessageEnd::Continue) };
        if !event.is_object() {
            return Ok(MessageEnd::Continue);
        }
        let status = wire::status(&event);
        if let Some(checkpoint) = wire::checkpoint(&event) {
            self.checkpoint(turn, checkpoint);
        }
        match status.as_deref() {
            Some("PLAN_APPROVAL_REQUIRED" | "TOOL_CALL_APPROVAL_REQUIRED") => {
                self.approval = status;
                return Ok(MessageEnd::End(SocketEnd::Approval));
            }
            Some("INPUT_REQUIRED" | "FINISHED") => {
                self.end_blocks();
                return Ok(MessageEnd::End(SocketEnd::Terminal));
            }
            Some(status @ ("FAILED" | "STOPPED")) => {
                let message = wire::text_field(&event, "error").or_else(|| wire::text_field(&event, "message")).unwrap_or_else(|| status.to_owned());
                let lower = message.to_lowercase();
                if status == "FAILED" && lower.contains("reached its maximum step limit") {
                    return Ok(MessageEnd::End(SocketEnd::StepLimit));
                }
                if status == "FAILED" && lower.contains("error processing your request in the duo agent platform") {
                    self.retry_error = Some(message);
                    return Ok(MessageEnd::End(SocketEnd::RetryableError));
                }
                self.error = Some(self.goal_overflow.clone().unwrap_or(message));
                return Ok(MessageEnd::End(SocketEnd::Terminal));
            }
            _ => {}
        }
        let Some(action) = wire::action(&event)? else { return Ok(MessageEnd::Continue) };
        // A tool boundary whose checkpoint is byte-identical to the previous
        // boundary's: the server-side turn didn't advance.
        if let Some(length) = self.last_checkpoint_len {
            let stalled = self.last_boundary_len == Some(length);
            self.last_boundary_len = Some(length);
            if stalled {
                return Ok(MessageEnd::End(SocketEnd::Stalled));
            }
        }
        self.end_blocks();
        let (name, arguments) = wire::tool_call(&action);
        let index = turn.start_tool_call(action.request_id.clone(), name);
        turn.set_tool_arguments(index, arguments);
        self.pending = Some(action);
        Ok(MessageEnd::End(SocketEnd::Action))
    }

    /// Run the socket until the workflow ends, asks for a tool, or stops
    /// talking. `outgoing` goes first (the start request or the answers).
    fn run_socket(
        &mut self,
        socket: &mut dyn Socket,
        outgoing: &[Json],
        idle: Duration,
        turn: &mut Turn<'_>,
    ) -> anyhow::Result<SocketEnd> {
        for message in outgoing {
            socket.send(&message.to_string())?;
        }
        let mut deadline = Instant::now() + idle;
        loop {
            if turn.cancelled() {
                socket.close();
                return Ok(SocketEnd::Aborted);
            }
            let now = Instant::now();
            if now >= deadline {
                socket.close();
                return Ok(SocketEnd::Timeout);
            }
            match socket.recv(POLL.min(deadline - now))? {
                None => {}
                Some(Frame::Text(text)) => {
                    deadline = Instant::now() + idle;
                    match self.message(turn, &text)? {
                        MessageEnd::Continue => {}
                        MessageEnd::End(SocketEnd::Action) => return Ok(SocketEnd::Action),
                        MessageEnd::End(end) => {
                            socket.close();
                            return Ok(end);
                        }
                    }
                }
                Some(Frame::Closed { code, reason }) => {
                    // 4000 + an HTTP status: the server refused the session
                    // (4400: flow configuration failed security validation).
                    if (4000..5000).contains(&code) {
                        let status = code - 4000;
                        let reason = if reason.is_empty() { String::new() } else { format!(": {reason}") };
                        if (100..=599).contains(&status) {
                            anyhow::bail!("GitLab Duo Workflow closed the session with HTTP {status} (WebSocket {code}){reason}");
                        }
                        anyhow::bail!("GitLab Duo Workflow closed the session (WebSocket {code}){reason}");
                    }
                    return Ok(if self.approval.is_some() { SocketEnd::Approval } else { SocketEnd::Closed });
                }
            }
        }
    }
}

/// What a namespace resolves to for one workflow.
struct Setup {
    rest_namespace_id: String,
    create_namespace_id: String,
    rest_project_id: Option<String>,
    socket_project_id: Option<String>,
    connection: Connection,
    workflow_id: String,
    model_ref: String,
    start: Json,
}

impl GitLabDuoAgentProvider {
    #[cfg(test)]
    fn with(connector: Arc<Connector>, env: Arc<Env>, idle_timeout: Duration) -> Self {
        Self { connector, env, idle_timeout }
    }

    fn run(&self, model: &Model, ctx: &Context, opts: &StreamOptions, token: &str, turn: &mut Turn<'_>) -> Result<StopReason, Ending> {
        if token.trim().is_empty() {
            return Err(Ending::Error("Missing GitLab access token. Sign in to GitLab Duo Agent or set GITLAB_TOKEN.".into()));
        }
        let base = wire::normalize_base(&model.base_url);
        let gitlab = GitLab { base: &base, token };
        let key = opts.session_id.as_deref().map(|session| format!("{base}\0{}\0{session}", model.id));
        let mut state = State::default();

        // The previous turn asked for a tool: answer it on the open workflow.
        if let Some(mut session) = key.as_deref().and_then(|key| lock(&SESSIONS).remove(key)) {
            state.seen = std::mem::take(&mut session.seen);
            state.last_boundary_len = session.last_boundary_len;
            match resume_answer(&ctx.messages, session.pending.as_ref()) {
                Some(answer) => {
                    let end = state.run_socket(session.socket.as_mut(), &[answer], self.idle_timeout, turn);
                    match end {
                        Ok(SocketEnd::Action) => {
                            self.keep(key.as_deref(), session, &mut state, &gitlab);
                            return Ok(StopReason::ToolUse);
                        }
                        // Stopped advancing: a fresh workflow replays the
                        // conversation, the returned result included.
                        Ok(SocketEnd::Stalled) => {
                            session.socket.close();
                            gitlab.stop_workflow(&session.workflow_id);
                        }
                        Ok(end) => {
                            if matches!(end, SocketEnd::Closed | SocketEnd::Timeout | SocketEnd::Aborted) {
                                gitlab.stop_workflow(&session.workflow_id);
                            }
                            return finish(end, &mut state);
                        }
                        Err(err) => {
                            gitlab.stop_workflow(&session.workflow_id);
                            return Err(Ending::Error(state.goal_overflow.clone().unwrap_or_else(|| format!("{err:#}"))));
                        }
                    }
                }
                // The user steered after the result, or the result is
                // missing: the open workflow can't take it; start over.
                None => {
                    session.socket.close();
                    gitlab.stop_workflow(&session.workflow_id);
                }
            }
        }

        self.fresh(model, ctx, &gitlab, key.as_deref(), &mut state, turn)
    }

    fn fresh(
        &self,
        model: &Model,
        ctx: &Context,
        gitlab: &GitLab<'_>,
        key: Option<&str>,
        state: &mut State,
        turn: &mut Turn<'_>,
    ) -> Result<StopReason, Ending> {
        let error = |err: anyhow::Error| Ending::Error(format!("{err:#}"));
        let settings = Settings::from_env(&*self.env);
        let definition = settings.workflow_definition.clone().unwrap_or_else(|| wire::WORKFLOW_DEFINITION.to_owned());
        let cwd = std::env::current_dir().ok();
        let account_key = format!("{}\0{}\0{}", sha256_hex(gitlab.token), gitlab.base, cwd.as_ref().map(|cwd| cwd.display().to_string()).unwrap_or_default());

        let discover = || {
            gitlab
                .discover_namespace(&settings, cwd.as_deref())
                .map_err(|err| anyhow::anyhow!("GitLab Duo Workflow runtime namespace resolution failed: {err:#}"))
        };
        let cached = if settings.explicit() { None } else { lock(&ACCOUNTS).get(&account_key).and_then(|account| account.namespace.clone()) };
        let setup = match cached {
            Some(namespace) => match self.setup(model, ctx, gitlab, &settings, &definition, &account_key, &namespace) {
                Ok(setup) => setup,
                // The cached namespace stopped working: find it again.
                Err(_) => {
                    let namespace = discover().map_err(error)?;
                    let setup = self.setup(model, ctx, gitlab, &settings, &definition, &account_key, &namespace).map_err(error)?;
                    lock(&ACCOUNTS).entry(account_key.clone()).or_default().namespace = Some(namespace);
                    setup
                }
            },
            None => {
                let namespace = discover().map_err(error)?;
                let setup = self.setup(model, ctx, gitlab, &settings, &definition, &account_key, &namespace).map_err(error)?;
                if !settings.explicit() {
                    lock(&ACCOUNTS).entry(account_key.clone()).or_default().namespace = Some(namespace);
                }
                setup
            }
        };
        let Setup { rest_namespace_id, create_namespace_id, rest_project_id, socket_project_id, connection, mut workflow_id, model_ref, mut start } =
            setup;

        let goal_bytes = start["goal"].as_str().map_or(0, str::len);
        if goal_bytes >= wire::GOAL_HARD_OVERFLOW_BYTES {
            gitlab.stop_workflow(&workflow_id);
            return Err(Ending::Error(wire::goal_overflow_message(goal_bytes)));
        }
        if goal_bytes >= wire::GOAL_SOFT_OVERFLOW_BYTES {
            state.goal_overflow = Some(wire::goal_overflow_message(goal_bytes));
        }

        let socket_base = connection.base_url.clone().unwrap_or_else(|| gitlab.base.to_owned());
        let url = wire::socket_url(
            &socket_base,
            &wire::SocketTarget {
                project_id: socket_project_id.as_deref(),
                namespace_id: Some(&rest_namespace_id),
                root_namespace_id: Some(&rest_namespace_id),
                model_ref: Some(&model_ref),
                workflow_definition: &definition,
                service_endpoint: connection.service_endpoint,
            },
        );
        let headers = wire::socket_headers(&connection.token, gitlab.base, socket_project_id.as_deref(), Some(&rest_namespace_id), &connection.headers);
        let restart = |workflow_id: &mut String, start: &mut Json| -> anyhow::Result<()> {
            gitlab.stop_workflow(workflow_id);
            *workflow_id = gitlab.create_workflow(&create_namespace_id, rest_project_id.as_deref(), &definition)?;
            start["workflowID"] = Json::String(workflow_id.clone());
            Ok(())
        };

        let (mut timed_out, mut step_restarts, mut generic_retries, mut stall_restarts) = (false, 0, 0, 0);
        let mut end = SocketEnd::Closed;
        for _ in 0..MAX_ATTEMPTS {
            let mut socket = match (self.connector)(&url, &headers) {
                Ok(socket) => socket,
                Err(err) => {
                    gitlab.stop_workflow(&workflow_id);
                    return Err(error(err));
                }
            };
            end = match state.run_socket(socket.as_mut(), &[serde_json::json!({ "startRequest": start })], self.idle_timeout, turn) {
                Ok(end) => end,
                Err(err) => {
                    gitlab.stop_workflow(&workflow_id);
                    return Err(Ending::Error(state.goal_overflow.clone().unwrap_or_else(|| format!("{err:#}"))));
                }
            };
            let retry = match end {
                SocketEnd::Approval => {
                    start = wire::approval_start_request(&start);
                    state.approval = None;
                    continue;
                }
                SocketEnd::Timeout if !timed_out => {
                    timed_out = true;
                    true
                }
                SocketEnd::StepLimit if step_restarts < MAX_STEP_LIMIT_RESTARTS => {
                    step_restarts += 1;
                    true
                }
                SocketEnd::Stalled if stall_restarts < MAX_STALL_RESTARTS => {
                    stall_restarts += 1;
                    true
                }
                SocketEnd::RetryableError if generic_retries < MAX_GENERIC_ERROR_RETRIES => {
                    generic_retries += 1;
                    state.retry_error = None;
                    true
                }
                _ => false,
            };
            if !retry {
                if end == SocketEnd::Action {
                    let session = Session {
                        workflow_id: workflow_id.clone(),
                        socket,
                        pending: None,
                        seen: Seen::default(),
                        last_boundary_len: None,
                    };
                    self.keep(key, session, state, gitlab);
                    return Ok(StopReason::ToolUse);
                }
                break;
            }
            if let Err(err) = restart(&mut workflow_id, &mut start) {
                return Err(error(err));
            }
        }
        match end {
            SocketEnd::RetryableError => {
                state.error = Some(state.goal_overflow.clone().or_else(|| state.retry_error.clone()).unwrap_or_default());
            }
            SocketEnd::Stalled => state.error = Some(state.goal_overflow.clone().unwrap_or_else(|| STALL_ERROR_MESSAGE.to_owned())),
            _ => {}
        }
        if matches!(end, SocketEnd::Closed | SocketEnd::Timeout | SocketEnd::Stalled | SocketEnd::Aborted | SocketEnd::RetryableError) {
            gitlab.stop_workflow(&workflow_id);
        }
        finish(end, state)
    }

    #[allow(clippy::too_many_arguments)]
    fn setup(
        &self,
        model: &Model,
        ctx: &Context,
        gitlab: &GitLab<'_>,
        settings: &Settings,
        definition: &str,
        account_key: &str,
        namespace: &Namespace,
    ) -> anyhow::Result<Setup> {
        let root = &namespace.root_namespace_id;
        let rest_namespace_id = wire::rest_namespace_id(root);
        let create_namespace_id = namespace.namespace_path.clone().unwrap_or_else(|| rest_namespace_id.clone());
        // Once per account: the inline flow needs the namespace's agent
        // platform, MCP and experiment flags on.
        let ensured = lock(&ACCOUNTS).get(account_key).is_some_and(|account| account.settings_ensured);
        if !ensured && gitlab.ensure_settings(&rest_namespace_id) {
            lock(&ACCOUNTS).entry(account_key.to_owned()).or_default().settings_ensured = true;
        }
        // The inline flow fails without a project; dove has none of its own.
        let discovered = if settings.project_path.is_none() && settings.project_id.is_none() {
            match &namespace.project_path {
                Some(path) => Some((None, path.clone())),
                None => gitlab.discover_project(&rest_namespace_id).map(|(id, path)| (Some(id), path)),
            }
        } else {
            None
        };
        // A configured project id with a slash is a path.
        let configured_id_is_path = settings.project_id.as_deref().is_some_and(|id| id.contains('/'));
        let numeric_configured = settings.project_id.clone().filter(|_| !configured_id_is_path);
        let path_configured = settings.project_id.clone().filter(|_| configured_id_is_path);
        let project_path = settings.project_path.clone().or(path_configured).or_else(|| discovered.as_ref().map(|(_, path)| path.clone()));
        let project_id = numeric_configured.or_else(|| discovered.as_ref().and_then(|(id, _)| id.clone()));
        let rest_project_id = settings
            .project_path
            .clone()
            .or_else(|| settings.project_id.clone())
            .or_else(|| discovered.as_ref().map(|(_, path)| path.clone()));
        let socket_project_id = project_id.or_else(|| project_path.as_deref().and_then(|path| gitlab.numeric_project_id(path)));
        let connection = gitlab.direct_access(root, rest_project_id.as_deref(), definition)?;
        let workflow_id = gitlab.create_workflow(&create_namespace_id, rest_project_id.as_deref(), definition)?;
        let model_ref = gitlab.pinned_model(root).unwrap_or_else(|| model.id.to_string());
        let start = wire::start_request(
            ctx,
            &wire::StartOptions {
                workflow_id: &workflow_id,
                model_ref: &model_ref,
                project_id: socket_project_id.as_deref(),
                namespace_id: Some(&rest_namespace_id),
                workflow_definition: definition,
                tools: &ctx.tools,
            },
        )?;
        Ok(Setup {
            rest_namespace_id,
            create_namespace_id,
            rest_project_id,
            socket_project_id,
            connection,
            workflow_id,
            model_ref,
            start,
        })
    }

    /// Keep the workflow open for the tool's result; without a session to
    /// key it by, the next turn can't answer, so stop it.
    fn keep(&self, key: Option<&str>, mut session: Session, state: &mut State, gitlab: &GitLab<'_>) {
        match key {
            Some(key) => {
                session.pending = state.pending.take();
                session.seen = std::mem::take(&mut state.seen);
                session.last_boundary_len = state.last_boundary_len;
                if let Some(mut previous) = lock(&SESSIONS).insert(key.to_owned(), session) {
                    previous.socket.close();
                    gitlab.stop_workflow(&previous.workflow_id);
                }
            }
            None => {
                session.socket.close();
                gitlab.stop_workflow(&session.workflow_id);
            }
        }
    }
}

/// The answer to the pending action: its tool result, unless the user
/// spoke after it (no channel carries a new message into a running flow).
fn resume_answer(messages: &[Message], pending: Option<&Action>) -> Option<Json> {
    let action = pending?;
    let (index, result) = messages.iter().enumerate().rev().find_map(|(index, message)| match message {
        Message::ToolResult(result) if result.tool_call_id == action.request_id => Some((index, result)),
        _ => None,
    })?;
    let steered = messages[index + 1..].iter().any(|message| matches!(message, Message::User(_)));
    (!steered).then(|| wire::action_response(&action.request_id, result))
}

fn finish(end: SocketEnd, state: &mut State) -> Result<StopReason, Ending> {
    if end == SocketEnd::Aborted {
        return Err(Ending::Aborted);
    }
    if let Some(error) = state.error.take() {
        return Err(Ending::Error(error));
    }
    Ok(StopReason::Stop)
}

#[cfg(test)]
fn session_open(key_suffix: &str) -> bool {
    lock(&SESSIONS).keys().any(|key| key.ends_with(key_suffix))
}
