//! Cursor's agent wire (`cursor-agent`): Connect-RPC over HTTP/1.1
//! (`agent.v1.AgentService/RunSSE` + `aiserver.v1.BidiService/BidiAppend`),
//! protobuf messages from Cursor's `agent.proto`.
//!
//! dove runs every tool itself, so a run is in *external tool executor*
//! mode: Cursor is limited to MCP calls (`x-cursor-agent-allowed-tools`),
//! every dove tool is advertised as an MCP tool in the request context, and
//! each MCP exec frame is answered with a hand-off text while the call
//! reaches dove as an ordinary tool call; the turn then stops with
//! `ToolUse` and the next request (ending on the results) resumes the
//! conversation with the calls and results in its history.
//!
//! The server also asks the client for blobs (`kvServerMessage`), the
//! request context and approvals; those are answered here. Cursor's
//! checkpoints are kept per conversation (dove's session id) so later
//! requests carry the side state (todos, file states, summaries) Cursor
//! wrote.

pub mod models;

pub(crate) mod connect;
pub(crate) mod proto;
mod request;
mod transport;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ops::ControlFlow,
    sync::{Arc, LazyLock, Mutex, mpsc::RecvTimeoutError},
    time::{Duration, Instant},
};

use self::{
    connect::{CursorError, END_STREAM_FLAG, end_stream_error},
    proto::{Enc, Msg, decode_json_value},
    request::Blobs,
    transport::{Event, RunTransport},
};
use super::{Ending, Provider, Turn, parse_tool_arguments, prepare_messages, uuid_v4};
use crate::types::{Api, Content, Context, Json, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions};

pub const PROVIDER: &str = "cursor";
/// Cursor's Connect RPC and account API host.
pub const DEFAULT_BASE_URL: &str = "https://api2.cursor.sh";
/// The released Cursor agent CLI build whose protocol this client mirrors;
/// Cursor gates protocol features on it.
pub const CLIENT_VERSION: &str = "cli-2026.09.02-c22c1a3";

pub(crate) const RUN_SSE_PATH: &str = "/agent.v1.AgentService/RunSSE";
pub(crate) const BIDI_APPEND_PATH: &str = "/aiserver.v1.BidiService/BidiAppend";

/// The MCP server name dove's tools are advertised under.
const PROVIDER_IDENTIFIER: &str = "dove";
/// Limits a run's built-in toolset to the listed `ToolCall` cases.
const ALLOWED_TOOLS_HEADER: &str = "x-cursor-agent-allowed-tools";
/// MCP calls and the MCP catalog lookup Cursor serves itself.
const EXTERNAL_EXECUTOR_ALLOWED_TOOLS: &str = "mcp_tool_call,get_mcp_tools_tool_call";
/// The answer to an MCP exec frame whose call dove runs.
const HANDOFF_MESSAGE: &str = "Tool call received and handed off to the external client for execution. Do not retry or \
                               call it again; end the turn. The result will be provided in the next request.";
const NOT_IMPLEMENTED_SUFFIX: &str = "not implemented by this client";
const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
const CONVERSATION_CACHE_MAX: usize = 128;

/// Headers the run sets itself; a model header of the same name is dropped
/// (plus HTTP/1 connection headers).
const RESERVED_HEADERS: [&str; 16] = [
    "content-type",
    "connect-protocol-version",
    "te",
    "authorization",
    "x-ghost-mode",
    "x-cursor-client-version",
    "x-cursor-client-type",
    "x-request-id",
    "host",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
];

/// Headers shared by Cursor's authenticated CLI RPCs.
pub(crate) fn client_headers(token: &str, content_type: &str) -> Vec<(String, String)> {
    vec![
        ("content-type".into(), content_type.into()),
        ("authorization".into(), format!("Bearer {token}")),
        ("x-cursor-client-type".into(), "cli".into()),
        ("x-cursor-client-version".into(), CLIENT_VERSION.into()),
        ("x-ghost-mode".into(), "true".into()),
    ]
}

/// The `cursor-agent` provider.
pub struct CursorProvider;

impl Provider for CursorProvider {
    fn api(&self) -> Api {
        Api::CursorAgent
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
        let (model, auth) = (&*model, &*auth);
        Turn::run(model, opts, sink, |turn| run(model, ctx, opts, auth, turn));
    }
}

// ----- per-conversation state ---------------------------------------------

/// The latest checkpoint and the blob store its ids point into, evicted
/// together.
#[derive(Default)]
struct Conversation {
    state: Option<Vec<u8>>,
    blobs: Blobs,
}

#[derive(Default)]
struct Conversations {
    entries: HashMap<String, Arc<Mutex<Conversation>>>,
    order: VecDeque<String>,
}

impl Conversations {
    /// The entry for `id` and whether it existed; most recently used last.
    fn get(&mut self, id: &str) -> (Arc<Mutex<Conversation>>, bool) {
        self.order.retain(|existing| existing != id);
        self.order.push_back(id.to_owned());
        if let Some(entry) = self.entries.get(id) {
            return (entry.clone(), true);
        }
        let entry = Arc::new(Mutex::new(Conversation::default()));
        self.entries.insert(id.to_owned(), entry.clone());
        while self.order.len() > CONVERSATION_CACHE_MAX {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            }
        }
        (entry, false)
    }

    fn remove(&mut self, id: &str) {
        self.entries.remove(id);
        self.order.retain(|existing| existing != id);
    }
}

/// Base conversation id → rotated wire id: Cursor can pin a
/// per-conversation rejection to one id; the next attempt rebuilds a fresh
/// conversation from the transcript. A rotation repeats only after the
/// rotated id completed a turn.
#[derive(Default)]
struct Rotations {
    rotated: HashMap<String, String>,
    successful: HashSet<String>,
    fresh: HashSet<String>,
}

static CONVERSATIONS: LazyLock<Mutex<Conversations>> = LazyLock::new(Default::default);
static ROTATIONS: LazyLock<Mutex<Rotations>> = LazyLock::new(Default::default);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ----- the run ---------------------------------------------------------------

fn run(model: &Model, ctx: &Context, opts: &StreamOptions, auth: &ResolvedAuth, turn: &mut Turn<'_>) -> Result<StopReason, Ending> {
    if auth.token.trim().is_empty() {
        return Err(Ending::Error("Cursor access token is required: sign in to Cursor".to_owned()));
    }
    let ephemeral = opts.session_id.is_none();
    let base_id = opts.session_id.clone().unwrap_or_else(uuid_v4);
    let conversation_id = lock(&ROTATIONS).rotated.get(&base_id).cloned().unwrap_or_else(|| base_id.clone());
    let rotated_fresh = lock(&ROTATIONS).fresh.contains(&conversation_id);
    let (entry, known) = lock(&CONVERSATIONS).get(&conversation_id);
    let messages = prepare_messages(model, &ctx.messages);

    let mut outcome = Err(Ending::Aborted);
    let mut saw_token_delta = false;
    let mut last_error: Option<CursorError> = None;
    for discovered in [false, true] {
        let wire = models::wire_model(model, discovered);
        if discovered && wire == models::wire_model(model, false) {
            break;
        }
        let mut conversation = lock(&entry);
        let cached = if rotated_fresh { None } else { conversation.state.clone() };
        let built = request::build(model, ctx, &messages, &conversation_id, &mut conversation.blobs, cached.as_deref(), &wire);
        conversation.state = Some(built.state);
        let mut attempt = Attempt::new(ctx, &mut conversation, request::requires_schema_projection(model));
        let result = attempt.drive(model, auth, built.message, turn);
        saw_token_delta |= attempt.saw_token_delta;
        let progressed = attempt.progressed;
        match result {
            Err(AttemptError::Cursor(error)) => {
                let not_found = error.code == Some("BAD_MODEL_NAME")
                    || error.message.starts_with("Connect error not_found:")
                    || error.message.starts_with("gRPC error 5:");
                let retry = !discovered && not_found && !progressed && !turn.cancelled();
                outcome = Err(if error.aborted { Ending::Aborted } else { Ending::Error(error.render()) });
                last_error = Some(error);
                if retry {
                    continue;
                }
            }
            Err(AttemptError::Aborted) => outcome = Err(Ending::Aborted),
            Ok(stop) => {
                outcome = Ok(stop);
                last_error = None;
            }
        }
        break;
    }

    let mut rotations = lock(&ROTATIONS);
    match (&outcome, &last_error) {
        (Ok(_), _) if conversation_id != base_id => {
            rotations.successful.insert(conversation_id.clone());
            rotations.fresh.remove(&conversation_id);
        }
        (Err(Ending::Error(message)), Some(error)) if !saw_token_delta => {
            let rejected = error.code == Some("PROVIDER_ERROR") || resource_exhausted(message);
            let current = rotations.rotated.get(&base_id).cloned();
            let can_rotate = current.as_ref().is_none_or(|current| rotations.successful.contains(current));
            if rejected && can_rotate && known {
                let fresh = uuid_v4();
                if let Some(current) = current {
                    rotations.successful.remove(&current);
                }
                log::debug!("cursor conversation rotated from {conversation_id} to {fresh}");
                rotations.rotated.insert(base_id.clone(), fresh.clone());
                rotations.fresh.insert(fresh);
                lock(&CONVERSATIONS).remove(&conversation_id);
            }
        }
        _ => {}
    }
    if ephemeral {
        let rotated = rotations.rotated.remove(&base_id);
        let mut conversations = lock(&CONVERSATIONS);
        for id in std::iter::once(base_id).chain(rotated) {
            conversations.remove(&id);
            rotations.successful.remove(&id);
            rotations.fresh.remove(&id);
        }
    }
    outcome
}

/// Bare gRPC `resource_exhausted` end-streams, also inside a Connect message.
fn resource_exhausted(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("resource_exhausted") || lower.contains("resource exhausted") || lower.contains("resourceexhausted")
}

enum AttemptError {
    Aborted,
    Cursor(CursorError),
}

/// An MCP call being streamed into the message.
struct Call {
    index: usize,
    /// Argument JSON text so far (cumulative `args_text_delta` snapshots).
    partial: String,
    /// The arguments the announcement carried decoded.
    announced: serde_json::Map<String, Json>,
    settled: bool,
}

/// One request: the transport plus the blocks it is filling.
struct Attempt<'c> {
    ctx: &'c Context,
    /// Tool schemas go out without composition keywords.
    project_schemas: bool,
    conversation: &'c mut Conversation,
    text: Option<usize>,
    thinking: Option<usize>,
    /// Tool call id → call.
    calls: HashMap<String, Call>,
    /// Envelope `call_id` → tool call id.
    envelopes: HashMap<String, String>,
    /// The call frames without an envelope id belong to.
    current: Option<String>,
    saw_turn_ended: bool,
    checkpoint_after_turn_end: bool,
    step_completed_latest: bool,
    saw_token_delta: bool,
    progressed: bool,
    outbox: Vec<Vec<u8>>,
}

impl<'c> Attempt<'c> {
    fn new(ctx: &'c Context, conversation: &'c mut Conversation, project_schemas: bool) -> Self {
        Self {
            ctx,
            project_schemas,
            conversation,
            text: None,
            thinking: None,
            calls: HashMap::new(),
            envelopes: HashMap::new(),
            current: None,
            saw_turn_ended: false,
            checkpoint_after_turn_end: false,
            step_completed_latest: false,
            saw_token_delta: false,
            progressed: false,
            outbox: Vec::new(),
        }
    }

    fn drive(&mut self, model: &Model, auth: &ResolvedAuth, run_request: Vec<u8>, turn: &mut Turn<'_>) -> Result<StopReason, AttemptError> {
        let base_url = if model.base_url.is_empty() { DEFAULT_BASE_URL } else { &model.base_url };
        let request_id = uuid_v4();
        let mut transport = RunTransport::open(base_url, run_headers(model, &auth.token, &request_id), &request_id);
        transport.send(run_request);
        let mut last_heartbeat = Instant::now();
        let mut failure: Option<CursorError> = None;
        loop {
            if turn.cancelled() {
                transport.close();
                return Err(AttemptError::Aborted);
            }
            match transport.recv_timeout(POLL) {
                Ok(Event::Frame(frame)) => {
                    if frame.flags & END_STREAM_FLAG != 0 {
                        match end_stream_error(&frame.payload) {
                            Some(error) => {
                                failure = Some(error);
                                transport.close();
                                break;
                            }
                            None => transport.end(),
                        }
                        continue;
                    }
                    match Msg::decode(&frame.payload) {
                        Ok(message) => self.handle(&message, turn),
                        Err(error) => log::debug!("cursor: undecodable server message: {error}"),
                    }
                    for message in self.outbox.drain(..) {
                        transport.send(message);
                    }
                }
                Ok(Event::End) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Event::Failed(error)) => {
                    failure = Some(error);
                    transport.close();
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            if last_heartbeat.elapsed() >= HEARTBEAT_EVERY {
                last_heartbeat = Instant::now();
                transport.send(client_message(7, &[]));
            }
        }
        transport.close();

        if let Some(error) = failure {
            // A turn whose end and final checkpoint arrived is complete.
            if !(self.saw_turn_ended && self.checkpoint_after_turn_end) {
                self.flush(turn);
                return Err(AttemptError::Cursor(error));
            }
        }
        if !self.saw_turn_ended {
            // A stream cut after the final step lost only usage and a repeat
            // checkpoint; the final step ends on answer text.
            let ends_on_text = matches!(turn.msg.content.last(), Some(Content::Text { .. }));
            let open = self.calls.values().any(|call| !call.settled);
            if !(self.step_completed_latest && ends_on_text && !open) {
                self.flush(turn);
                return Err(AttemptError::Cursor(CursorError {
                    status: None,
                    code: None,
                    aborted: false,
                    message: "Cursor stream ended before turnEnded (incomplete-stream)".to_owned(),
                }));
            }
        }
        self.flush(turn);
        Ok(if turn.has_tool_calls() { StopReason::ToolUse } else { StopReason::Stop })
    }

    /// Settle every call the server left open: its streamed arguments, else
    /// what its announcement carried.
    fn flush(&mut self, turn: &mut Turn<'_>) {
        self.text = None;
        self.thinking = None;
        let mut open: Vec<(usize, Json)> = self
            .calls
            .values_mut()
            .filter(|call| !call.settled)
            .map(|call| {
                call.settled = true;
                let arguments = if call.partial.trim().is_empty() {
                    Json::Object(std::mem::take(&mut call.announced))
                } else {
                    parse_tool_arguments(&call.partial)
                };
                (call.index, arguments)
            })
            .collect();
        open.sort_by_key(|(index, _)| *index);
        for (index, arguments) in open {
            turn.set_tool_arguments(index, arguments);
        }
    }

    fn end_blocks(&mut self) {
        self.text = None;
        self.thinking = None;
    }

    fn handle(&mut self, message: &Msg<'_>, turn: &mut Turn<'_>) {
        let Some((case, value)) = message.oneof(&[1, 2, 3, 4, 5, 7]) else { return };
        let interaction_case = if case == 1 { value.oneof(&INTERACTION_CASES).map(|(case, _)| case) } else { None };
        match interaction_case {
            Some(INTERACTION_HEARTBEAT) => {}
            Some(INTERACTION_STEP_COMPLETED) => {
                self.progressed = true;
                self.step_completed_latest = true;
            }
            Some(_) => {
                self.progressed = true;
                self.step_completed_latest = false;
            }
            None if case != 3 && case != 4 => {
                self.progressed = true;
                self.step_completed_latest = false;
            }
            None => {}
        }
        match case {
            1 => self.interaction(&value, turn),
            2 => self.exec(&value, turn),
            3 => {
                if self.saw_turn_ended {
                    self.checkpoint_after_turn_end = true;
                }
                if let Some(bytes) = message.bytes(3) {
                    self.conversation.state = Some(bytes.to_vec());
                }
            }
            4 => self.kv(&value),
            7 => self.interaction_query(&value),
            _ => {}
        }
    }

    // ----- interaction updates ---------------------------------------------

    fn interaction(&mut self, update: &Msg<'_>, turn: &mut Turn<'_>) {
        let Some((case, value)) = update.oneof(&INTERACTION_CASES) else { return };
        match case {
            // textDelta
            1 => {
                let index = *self.text.get_or_insert_with(|| turn.start_text());
                turn.delta(index, &value.string(1));
            }
            // thinkingDelta
            4 => {
                let index = *self.thinking.get_or_insert_with(|| turn.start_thinking());
                turn.delta(index, &value.string(1));
            }
            // thinkingCompleted
            5 => self.thinking = None,
            // toolCallStarted
            2 => {
                self.end_blocks();
                let envelope = value.string(1);
                let Some(tool_call) = value.msg(2) else { return };
                let Some(args) = mcp_args(&tool_call) else {
                    log::debug!("cursor: server-side tool call {:?} not surfaced", tool_call.fields.first().map(|(case, _)| *case));
                    return;
                };
                let id = non_empty(args.string(3)).unwrap_or_else(uuid_v4);
                if !self.calls.contains_key(&id) {
                    let name = non_empty(args.string(5)).unwrap_or_else(|| args.string(1));
                    let index = turn.start_tool_call(id.clone(), name);
                    self.calls
                        .insert(id.clone(), Call { index, partial: String::new(), announced: decode_args(&args), settled: false });
                }
                if envelope.is_empty() {
                    self.current = Some(id);
                } else {
                    self.envelopes.insert(envelope, id);
                }
            }
            // partialToolCall: `args_text_delta` is the aggregated argument
            // text so far; only the new suffix streams.
            7 => {
                let Some(id) = self.resolve(&value.string(1)) else { return };
                let Some(call) = self.calls.get_mut(&id).filter(|call| !call.settled) else { return };
                let snapshot = value.string(3);
                let chunk = snapshot.strip_prefix(call.partial.as_str()).unwrap_or(&snapshot).to_owned();
                if chunk.is_empty() {
                    return;
                }
                call.partial.push_str(&chunk);
                turn.tool_delta(call.index, &chunk);
            }
            // toolCallCompleted
            3 => {
                let envelope = value.string(1);
                let Some(id) = self.resolve(&envelope) else { return };
                self.envelopes.remove(&envelope);
                if self.current.as_deref() == Some(id.as_str()) {
                    self.current = None;
                }
                let Some(call) = self.calls.get_mut(&id).filter(|call| !call.settled) else { return };
                call.settled = true;
                let completion = value.msg(2).as_ref().and_then(mcp_args).map(|args| decode_args(&args)).unwrap_or_default();
                let arguments = if call.partial.trim().is_empty() {
                    let mut merged = std::mem::take(&mut call.announced);
                    merge_args(&mut merged, completion);
                    Json::Object(merged)
                } else {
                    match parse_tool_arguments(&call.partial) {
                        Json::Object(mut streamed) => {
                            merge_args(&mut streamed, completion);
                            Json::Object(streamed)
                        }
                        unparsed if !completion.is_empty() => {
                            log::debug!("cursor: streamed arguments did not parse; using the completion frame's");
                            let _ = unparsed;
                            Json::Object(completion)
                        }
                        unparsed => unparsed,
                    }
                };
                turn.set_tool_arguments(call.index, arguments);
            }
            // turnEnded: the authoritative per-turn counters.
            14 => {
                self.saw_turn_ended = true;
                let input = value.uint(1) as i64;
                let output = value.uint(2) as i64;
                let cache_read = value.uint(3) as i64;
                let cache_write = value.uint(4) as i64;
                let reasoning = value.uint(5) as i64;
                if input <= 0 && output <= 0 && cache_read <= 0 && cache_write <= 0 {
                    return;
                }
                let usage = &mut turn.msg.usage;
                if input > 0 {
                    usage.input = (input - cache_read - cache_write).max(0) as u64;
                }
                if output > 0 {
                    usage.output = output as u64;
                }
                if cache_read > 0 {
                    usage.cache_read = cache_read as u64;
                }
                if cache_write > 0 {
                    usage.cache_write = cache_write as u64;
                }
                if reasoning > 0 {
                    usage.reasoning = Some(reasoning as u64);
                }
            }
            // tokenDelta: a running output estimate.
            8 => {
                self.saw_token_delta = true;
                turn.msg.usage.output += (value.uint(1) as i64).max(0) as u64;
            }
            _ => {}
        }
    }

    fn resolve(&self, envelope: &str) -> Option<String> {
        if envelope.is_empty() { self.current.clone() } else { self.envelopes.get(envelope).cloned() }
    }

    // ----- exec frames -------------------------------------------------------

    fn exec(&mut self, exec: &Msg<'_>, turn: &mut Turn<'_>) {
        let id = exec.uint(1);
        let exec_id = exec.string(15);
        let Some((case, args)) = exec.oneof(&EXEC_CASES) else {
            let error = "Unknown exec message variant";
            self.throw(id, &exec_id, error, "unknown_exec_variant");
            return;
        };
        match case {
            // requestContextArgs
            10 => {
                let context = request::request_context(self.ctx, self.project_schemas);
                let mut result = Enc::new();
                result.message(1, |success| {
                    success.bytes_always(1, &context);
                });
                self.exec_reply(id, &exec_id, 10, &result.finish());
            }
            // mcpArgs
            11 => self.mcp(id, &exec_id, &args, turn),
            // Allowlist prechecks: dove keeps no allowlist, so nothing skips
            // its approval.
            41..=43 => self.exec_reply(id, &exec_id, case, &[]),
            other => {
                let error = format!("No handler for exec message of type {}", exec_case_name(other));
                self.throw(id, &exec_id, &error, "exec_variant_unsupported");
            }
        }
    }

    fn mcp(&mut self, id: u64, exec_id: &str, args: &Msg<'_>, turn: &mut Turn<'_>) {
        let name = non_empty(args.string(5)).unwrap_or_else(|| args.string(1));
        // An approval probe, not an invocation: dove asks the user itself
        // when the call arrives, so nothing is pre-approved here.
        if args.bool(7) {
            let mut result = Enc::new();
            result.message(3, |rejected| {
                rejected.string(1, &format!("Tool \"{name}\" is not approved to run without asking."));
            });
            self.exec_reply(id, exec_id, 11, &result.finish());
            return;
        }
        let call_id = non_empty(args.string(3)).unwrap_or_else(uuid_v4);
        if !self.calls.contains_key(&call_id) {
            self.end_blocks();
            let index = turn.start_tool_call(call_id.clone(), name);
            turn.set_tool_arguments(index, Json::Object(decode_args(args)));
            self.calls.insert(call_id, Call { index, partial: String::new(), announced: Default::default(), settled: true });
        }
        let mut result = Enc::new();
        result.message(1, |success| {
            success.message(1, |item| {
                item.message(1, |text| {
                    text.string(1, HANDOFF_MESSAGE);
                });
            });
        });
        self.exec_reply(id, exec_id, 11, &result.finish());
    }

    /// `AgentClientMessage { execClientMessage { id, execId, <case>: result } }`.
    fn exec_reply(&mut self, id: u64, exec_id: &str, case: u32, result: &[u8]) {
        let mut exec = Enc::new();
        exec.uint(1, id).string(15, exec_id).bytes_always(case, result);
        self.outbox.push(client_message(2, &exec.finish()));
    }

    /// Fail one exec frame in band: `throw`, then `streamClose` (what
    /// Cursor's own executor sends for a frame no handler claims).
    fn throw(&mut self, id: u64, exec_id: &str, error: &str, code: &str) {
        log::debug!("cursor: exec {exec_id} answered with throw: {error}");
        let mut control = Enc::new();
        control.message(2, |throw| {
            throw.uint(1, id).string(2, error).string_always(4, code);
        });
        self.outbox.push(client_message(5, &control.finish()));
        let mut close = Enc::new();
        close.message(1, |stream_close| {
            stream_close.uint(1, id);
        });
        self.outbox.push(client_message(5, &close.finish()));
    }

    // ----- blobs and queries ----------------------------------------------------

    fn kv(&mut self, kv: &Msg<'_>) {
        let id = kv.uint(1);
        let mut reply = Enc::new();
        reply.uint(1, id);
        match kv.oneof(&[2, 3]) {
            Some((2, args)) => {
                let blob = self.conversation.blobs.get(args.bytes(1).unwrap_or_default());
                reply.message(2, |result| {
                    if let Some(blob) = blob {
                        result.bytes_always(1, blob);
                    }
                });
            }
            Some((3, args)) => {
                let blob_id = args.bytes(1).unwrap_or_default().to_vec();
                let data = args.bytes(2).unwrap_or_default().to_vec();
                self.conversation.blobs.insert(blob_id, data);
                reply.message(3, |_| {});
            }
            _ => return,
        }
        self.outbox.push(client_message(3, &reply.finish()));
    }

    /// Cursor asks before hosted web search/fetch, questions, mode switches
    /// and plans: searches and fetches are approved, the rest refused; an
    /// unmodelled query is approved through its own field.
    fn interaction_query(&mut self, query: &Msg<'_>) {
        let id = query.uint(1);
        let mut response = Enc::new();
        response.uint(1, id);
        match query.oneof(&[2, 3, 4, 5, 6, 7, 8, 9]) {
            Some((case @ (2 | 5 | 6 | 9), _)) => {
                response.message(case, |result| {
                    result.message(1, |_| {});
                });
            }
            Some((3, _)) => {
                response.message(3, |answer| {
                    answer.message(1, |result| {
                        result.message(3, |rejected| {
                            rejected.string(1, &format!("Interactive questions are {NOT_IMPLEMENTED_SUFFIX}"));
                        });
                    });
                });
            }
            Some((4, _)) => {
                response.message(4, |answer| {
                    answer.message(2, |rejected| {
                        rejected.string(1, &format!("Mode switches are {NOT_IMPLEMENTED_SUFFIX}"));
                    });
                });
            }
            Some((7, _)) => {
                response.message(7, |answer| {
                    answer.message(1, |result| {
                        result.message(2, |error| {
                            error.string(1, &format!("Plan files are {NOT_IMPLEMENTED_SUFFIX}"));
                        });
                    });
                });
            }
            Some(_) => {
                log::debug!("cursor: interaction query {id} (VM setup) left unanswered");
                return;
            }
            None => match query.first_unknown(&[1], 2) {
                Some(field) => {
                    response.message(field, |result| {
                        result.message(1, |_| {});
                    });
                }
                None => return,
            },
        }
        self.outbox.push(client_message(6, &response.finish()));
    }
}

/// `InteractionUpdate` cases dove reads or counts.
const INTERACTION_CASES: [u32; 18] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 27];
const INTERACTION_HEARTBEAT: u32 = 13;
const INTERACTION_STEP_COMPLETED: u32 = 17;

/// Every `ExecServerMessage` case `agent.proto` models.
const EXEC_CASES: [u32; 40] = [
    2, 3, 4, 5, 7, 8, 9, 10, 11, 14, 16, 17, 18, 20, 21, 22, 23, 27, 28, 29, 30, 31, 36, 37, 38, 40, 41, 42, 43, 44,
    45, 46, 47, 48, 49, 50, 51, 52, 53, 54,
];

fn exec_case_name(case: u32) -> &'static str {
    match case {
        2 => "shellArgs",
        3 => "writeArgs",
        4 => "deleteArgs",
        5 => "grepArgs",
        7 => "readArgs",
        8 => "lsArgs",
        9 => "diagnosticsArgs",
        14 => "shellStreamArgs",
        16 => "backgroundShellSpawnArgs",
        17 => "listMcpResourcesExecArgs",
        18 => "readMcpResourceExecArgs",
        20 => "fetchArgs",
        21 => "recordScreenArgs",
        22 => "computerUseArgs",
        23 => "writeShellStdinArgs",
        27 => "executeHookArgs",
        28 => "subagentArgs",
        29 => "redactedReadArgs",
        30 => "forceBackgroundShellArgs",
        31 => "forceBackgroundSubagentArgs",
        36 => "mcpStateExecArgs",
        37 => "subagentAwaitArgs",
        38 => "smartModeClassifierArgs",
        40 => "canvasDiagnosticsArgs",
        44 => "gitDiffRequest",
        45 => "piReadArgs",
        46 => "piBashArgs",
        47 => "piEditArgs",
        48 => "piWriteArgs",
        49 => "piGrepArgs",
        50 => "piFindArgs",
        51 => "piLsArgs",
        52 => "miniSweAgentBashArgs",
        53 => "conversationSearchArgs",
        54 => "agentStoreConflictArgs",
        _ => "unknown",
    }
}

/// `AgentClientMessage` with `case` set to `payload`.
fn client_message(case: u32, payload: &[u8]) -> Vec<u8> {
    let mut message = Enc::new();
    message.bytes_always(case, payload);
    message.finish()
}

/// The `McpArgs` of a `ToolCall { mcpToolCall }`.
fn mcp_args<'a>(tool_call: &Msg<'a>) -> Option<Msg<'a>> {
    tool_call.msg(15)?.msg(1).or_else(|| Some(Msg::default()))
}

/// `McpArgs.args`, each value a `google.protobuf.Value` (a JSON string that
/// holds an object or array is parsed; undecodable bytes are read as text).
fn decode_args(args: &Msg<'_>) -> serde_json::Map<String, Json> {
    args.bytes_map(2)
        .into_iter()
        .map(|(key, bytes)| {
            let value = match decode_json_value(bytes) {
                Ok(Json::String(text)) if matches!(text.trim_start().chars().next(), Some('{' | '[' | '"')) => {
                    serde_json::from_str(text.trim()).unwrap_or(Json::String(text))
                }
                Ok(value) => value,
                Err(_) => {
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    serde_json::from_str(text.trim()).unwrap_or(Json::String(text))
                }
            };
            (key, value)
        })
        .collect()
}

/// The completion frame wins per key, except where it downgraded a streamed
/// object or array to its raw string.
fn merge_args(streamed: &mut serde_json::Map<String, Json>, completion: serde_json::Map<String, Json>) {
    for (key, value) in completion {
        let keep = value.is_string() && streamed.get(&key).is_some_and(|existing| existing.is_object() || existing.is_array());
        if !keep {
            streamed.insert(key, value);
        }
    }
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

fn run_headers(model: &Model, token: &str, request_id: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = model
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .filter(|(name, _)| !name.starts_with(':') && !RESERVED_HEADERS.contains(&name.as_str()))
        .collect();
    headers.extend(client_headers(token, "application/connect+proto"));
    headers.extend([
        ("connect-protocol-version".to_owned(), "1".to_owned()),
        ("x-request-id".to_owned(), request_id.to_owned()),
        (ALLOWED_TOOLS_HEADER.to_owned(), EXTERNAL_EXECUTOR_ALLOWED_TOOLS.to_owned()),
        ("x-cursor-streaming".to_owned(), "true".to_owned()),
    ]);
    headers
}

/// A framed `AgentServerMessage` for fixtures.
#[cfg(test)]
pub(crate) fn server_frame(build: impl FnOnce(&mut Enc)) -> Vec<u8> {
    let mut message = Enc::new();
    build(&mut message);
    connect::frame(&message.finish(), 0)
}

#[cfg(test)]
mod tests;
