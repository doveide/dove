//! Devin's Cascade chat wire (`devin-agent`): Connect-RPC over HTTP/1.1 to
//! Codeium/Windsurf's API server, protobuf messages from Devin's `exa`
//! protos (only the fields dove writes or reads, by number).
//!
//! A turn is two calls. `AuthService/GetUserJwt` trades the stored
//! credential (a Devin CLI or Windsurf seat key, or the Devin login's
//! session token) for a user JWT and, for some seats, the API server to
//! chat with. `ApiServerService/GetChatMessage` then sends the system prompt,
//! the whole conversation and the tools as one Connect envelope and streams
//! `GetChatMessageResponse` envelopes back, ending with a JSON trailer that
//! carries any error. Both calls announce the released Devin CLI in
//! `Metadata`; the backend gates the CLI model surface on that identity.

use std::{
    collections::HashMap,
    io::{Read, Write as _},
    ops::ControlFlow,
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn,
    code_assist::cca_schema,
    cursor::{
        connect::{COMPRESSED_FLAG, END_STREAM_FLAG, FrameDecoder, frame},
        proto::{Enc, Msg},
    },
    demote_thinking, endpoint, merge_headers, prepare_messages, same_model, sha256_hex, uuid_v4,
};
use crate::{
    auth::hooks::devin::DEVIN_DEFAULT_BASE_URL,
    http::{self, Failure},
    types::{Api, Content, Context, Json, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions},
};

const CHAT_MESSAGE_PATH: &str = "/exa.api_server_pb.ApiServerService/GetChatMessage";
const AUTH_PATH: &str = "/exa.auth_pb.AuthService/GetUserJwt";

/// The released Devin CLI build the requests announce.
const CLI_VERSION: &str = "3000.12.43";
const CHAT_USER_AGENT: &str = "connect-go/1.18.1 (go1.26.3)";
/// Bare JWT-shaped session tokens go out behind this prefix.
const SESSION_TOKEN_PREFIX: &str = "devin-session-token$";

/// Cascade forwards replayed tool-call ids to the backend serving the model;
/// OpenAI-routed models reject ids past 40 characters or outside
/// `[A-Za-z0-9_-]` with an opaque `invalid_argument`.
const TOOL_CALL_ID_MAX_LEN: usize = 40;
/// A larger declared frame fails the turn before it is buffered.
const MAX_FRAME_PAYLOAD: usize = 16 * 1024 * 1024;
/// An opaque `invalid_argument` "internal error" on a history at least this
/// large is reported as a context overflow, so compaction gets a chance.
const LARGE_HISTORY_RECOVERY_BYTES: usize = 512 * 1024;
/// Smaller requests go out plain.
const MIN_COMPRESSED_BODY_BYTES: usize = 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 4096;
const MAX_TRAILER_EVIDENCE_CHARS: usize = 2000;
const UNARY_BODY_LIMIT: u64 = 4 * 1024 * 1024;
/// Cascade answers `temperature: 0` with an opaque `invalid_argument`; this
/// is the smallest value verified to work (the catalog's `temperature-floor`).
const TEMPERATURE_FLOOR: f64 = 0.0001;
const DEFAULT_MAX_TOKENS: u32 = 64_000;

// `exa` enum values.
const SOURCE_USER: u64 = 1;
const SOURCE_SYSTEM: u64 = 2;
const SOURCE_TOOL: u64 = 4;
const REQUEST_TYPE_CASCADE: u64 = 5;
const PLANNER_MODE_DEFAULT: u64 = 1;
const CACHE_CONTROL_EPHEMERAL: u64 = 1;
const STOP_REASON_MAX_TOKENS: u64 = 3;

/// The `devin-agent` provider.
pub struct DevinProvider;

impl Provider for DevinProvider {
    fn api(&self) -> Api {
        Api::DevinAgent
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

fn run(model: &Model, ctx: &Context, opts: &StreamOptions, auth: &ResolvedAuth, turn: &mut Turn<'_>) -> Result<StopReason, Ending> {
    let base = endpoint(&model.base_url, DEVIN_DEFAULT_BASE_URL, "");
    let session = user_session(&base, &auth.token, &opts.abort)?;
    let chat_base = session.base_url.as_deref().unwrap_or(&base);
    // The server threads turns that share a cascade id.
    let cascade_id = opts.session_id.clone().filter(|id| !id.is_empty()).unwrap_or_else(uuid_v4);
    let messages = prepare_messages(model, &ctx.messages);
    let prompts = chat_prompts(model, &messages, &cascade_id);
    let request = chat_request(model, ctx, opts, &auth.token, &session.user_jwt, &cascade_id, &prompts);
    let compressed = if request.len() >= MIN_COMPRESSED_BODY_BYTES { Some(gzip(&request)?) } else { None };
    log::debug!(
        "devin: sending chat request (model {}, {} tools, {} bytes, {:?} compressed)",
        model.id,
        ctx.tools.len(),
        request.len(),
        compressed.as_ref().map(Vec::len)
    );
    let body = match &compressed {
        Some(gzipped) => frame(gzipped, COMPRESSED_FLAG),
        None => frame(&request, 0),
    };
    let mut headers = vec![
        ("content-type".to_owned(), "application/connect+proto".to_owned()),
        ("connect-protocol-version".to_owned(), "1".to_owned()),
    ];
    if compressed.is_some() {
        headers.push(("connect-content-encoding".to_owned(), "gzip".to_owned()));
    }
    headers.extend([
        ("accept-encoding".to_owned(), "identity".to_owned()),
        ("user-agent".to_owned(), CHAT_USER_AGENT.to_owned()),
        ("connect-accept-encoding".to_owned(), "gzip".to_owned()),
    ]);
    let headers = merge_headers(model, headers);
    let response = http::post(&format!("{chat_base}{CHAT_MESSAGE_PATH}"), &headers, &body, &opts.abort)
        .map_err(|failure| http_error("API", failure))?;
    // The turn being asked is not history compaction could shrink.
    let active_tail = usize::from(matches!(messages.last(), Some(Message::User(_))));
    let sent = Sent {
        model: &model.id,
        request_bytes: request.len(),
        compressed_bytes: compressed.as_ref().map(Vec::len),
        tools: ctx.tools.len(),
        messages: ctx.messages.len(),
        history: &prompts[..prompts.len() - active_tail.min(prompts.len())],
    };
    read_stream(turn, response.into_reader(), &sent)
}

// ----- identity and the user JWT ---------------------------------------------

/// A bare JWT-shaped session token gets [`SESSION_TOKEN_PREFIX`]; every
/// other key (seat keys, legacy `sk-ws-` ones) goes out as stored.
pub(crate) fn encode_credential(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() || key.starts_with(SESSION_TOKEN_PREFIX) || key.split('.').count() != 3 {
        return key.to_owned();
    }
    format!("{SESSION_TOKEN_PREFIX}{key}")
}

/// `Metadata` of the released Devin CLI.
fn cli_metadata(metadata: &mut Enc, key: &str, user_jwt: &str) {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    metadata
        .string(1, "devin-cli")
        .string(7, CLI_VERSION)
        .string(28, "chisel")
        .string(12, "chisel")
        .string(2, CLI_VERSION)
        .string(3, &encode_credential(key))
        .string(4, "en")
        .string(5, os)
        .string(21, user_jwt);
}

struct Session {
    user_jwt: String,
    /// The seat's own API server (`customApiServerUrl`), when it has one.
    base_url: Option<String>,
}

fn user_session(base: &str, key: &str, abort: &crate::types::AbortSignal) -> Result<Session, Ending> {
    let mut request = Enc::new();
    request.message(1, |metadata| cli_metadata(metadata, key, ""));
    let body = unary(&format!("{base}{AUTH_PATH}"), "auth", &request.finish(), abort)?;
    let (user_jwt, server) = decode_unary(&body, |response| (response.string(1), response.string(2))).unwrap_or_default();
    if user_jwt.is_empty() {
        return Err(Ending::Error("Devin auth error: GetUserJwt returned an empty user JWT".into()));
    }
    let server = server.trim().trim_end_matches('/');
    Ok(Session { user_jwt, base_url: (!server.is_empty()).then(|| server.to_owned()) })
}

/// One unary Connect call with a protobuf body; the answer's bytes.
fn unary(url: &str, operation: &str, body: &[u8], abort: &crate::types::AbortSignal) -> Result<Vec<u8>, Ending> {
    let headers = [("content-type", "application/proto"), ("connect-protocol-version", "1"), ("accept", "*/*")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
    let response = http::post(url, &headers, body, abort).map_err(|failure| http_error(operation, failure))?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(UNARY_BODY_LIMIT)
        .read_to_end(&mut bytes)
        .map_err(|error| Ending::Error(format!("network error: {error}")))?;
    Ok(bytes)
}

/// A unary answer is bare protobuf or gzipped protobuf, whatever the
/// headers say; `None` when neither decodes.
fn decode_unary<T>(bytes: &[u8], read: impl Fn(&Msg<'_>) -> T) -> Option<T> {
    if let Ok(message) = Msg::decode(bytes) {
        return Some(read(&message));
    }
    let mut plain = Vec::new();
    GzDecoder::new(bytes).read_to_end(&mut plain).ok()?;
    Msg::decode(&plain).ok().map(|message| read(&message))
}

/// A failed call as dove reports it: `HTTP <status>: Devin <operation>
/// error: <detail>`, the detail only when it is readable text.
fn http_error(operation: &str, failure: Failure) -> Ending {
    match failure {
        Failure::Http { status, body, retry_after } => {
            let body = match error_detail(&body) {
                Some(detail) => format!("Devin {operation} error: {detail}"),
                None => format!("Devin {operation} error"),
            };
            Ending::Error(Failure::Http { status, body, retry_after }.message())
        }
        other => other.into(),
    }
}

/// A bounded human error from a failed answer's body; `None` for proxy HTML,
/// binary protobuf or text with control characters.
fn error_detail(body: &str) -> Option<String> {
    let mut text = body.trim().to_owned();
    if let Ok(Json::Object(decoded)) = serde_json::from_str::<Json>(&text) {
        let error = decoded.get("error");
        let message = error
            .and_then(|error| error.get("message"))
            .and_then(Json::as_str)
            .or_else(|| error.and_then(Json::as_str))
            .or_else(|| decoded.get("message").and_then(Json::as_str));
        if let Some(message) = message {
            text = message.trim().to_owned();
        }
    }
    // Validate after the envelope is unwrapped: JSON escapes can carry what
    // the raw body didn't show. Whitespace collapses first.
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = normalized.to_ascii_lowercase();
    let html = ["<!doctype html", "<html"]
        .iter()
        .any(|prefix| lower.strip_prefix(prefix).is_some_and(|rest| !rest.starts_with(|ch: char| ch.is_alphanumeric() || ch == '_')));
    if normalized.is_empty() || html || normalized.chars().any(char::is_control) {
        return None;
    }
    Some(normalized.chars().take(MAX_ERROR_DETAIL_CHARS).collect())
}

// ----- the request -------------------------------------------------------------

/// `GetChatMessageRequest` for one Cascade turn. The credential rides in
/// `Metadata`; the system blocks are one `prompt` string.
fn chat_request(
    model: &Model,
    ctx: &Context,
    opts: &StreamOptions,
    key: &str,
    user_jwt: &str,
    cascade_id: &str,
    prompts: &[Vec<u8>],
) -> Vec<u8> {
    let system: Vec<&str> = ctx.system.iter().map(String::as_str).filter(|block| !block.trim().is_empty()).collect();
    // Devin's Gemini backend applies Google's schema rules and rejects type
    // arrays with an opaque `invalid_argument`.
    let google_schemas = model.id.to_ascii_lowercase().contains("gemini");
    let max_tokens = match opts.max_tokens.unwrap_or(model.max_tokens) {
        0 => DEFAULT_MAX_TOKENS,
        tokens => tokens,
    };
    let temperature = opts.temperature.map_or(1.0, f64::from).max(TEMPERATURE_FLOOR);
    let mut request = Enc::new();
    request.message(1, |metadata| cli_metadata(metadata, key, user_jwt));
    request.string(2, &system.join("\n\n"));
    for prompt in prompts {
        request.bytes_always(3, prompt);
    }
    request.string(21, &model.id).uint(7, REQUEST_TYPE_CASCADE);
    request.message(8, |config| {
        config
            .uint(1, 1)
            .uint(2, u64::from(max_tokens))
            .uint(3, 400)
            .double(5, temperature)
            .uint(7, 40)
            // The CLI sends topP as a float32 widened to double.
            .double(8, f64::from(0.95_f32));
    });
    for tool in &ctx.tools {
        let schema = if google_schemas { cca_schema(&tool.parameters) } else { tool.parameters.clone() };
        request.message(10, |definition| {
            definition.string(1, &tool.name).string(2, &tool.description).string(3, &schema.to_string()).bool(12, tool.strict);
        });
    }
    request.message(12, |choice| {
        choice.string_always(1, "auto");
    });
    request.message(13, |cache| {
        cache.uint(1, CACHE_CONTROL_EPHEMERAL);
    });
    request.string(16, cascade_id).uint(20, PLANNER_MODE_DEFAULT).string(22, &uuid_v4());
    request.finish()
}

/// The conversation as `ChatMessagePrompt`s: user turns on the USER
/// channel, assistant turns on SYSTEM, tool results on TOOL. Message ids are
/// derived from the cascade id, position and role, so they stay stable
/// across requests; this model's own turns keep the server's id.
fn chat_prompts(model: &Model, messages: &[Message], cascade_id: &str) -> Vec<Vec<u8>> {
    let mut prompts = Vec::with_capacity(messages.len());
    // Tool-call id → the id it was replayed under.
    let mut wire_ids: HashMap<&str, String> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        match message {
            Message::User(user) => {
                let (text, images) = flatten(model, &user.content);
                let mut prompt = Enc::new();
                prompt.string(1, &message_id(cascade_id, index, "user")).uint(2, SOURCE_USER).string(3, &text);
                for image in &images {
                    prompt.bytes_always(10, image);
                }
                prompts.push(prompt.finish());
            }
            Message::Assistant(assistant) => {
                let native = same_model(assistant, model);
                let (mut text, mut thinking, mut signature) = (String::new(), String::new(), String::new());
                let mut calls = Vec::new();
                for block in &assistant.content {
                    match block {
                        Content::Text { text: part, .. } => text.push_str(part),
                        Content::Thinking { thinking: part, thinking_signature } if native => {
                            thinking.push_str(part);
                            if signature.is_empty()
                                && let Some(own) = thinking_signature
                            {
                                signature.clone_from(own);
                            }
                        }
                        // Another model's reasoning reads as context, not as ours.
                        Content::Thinking { thinking: part, .. } => {
                            text.push_str(&demote_thinking(model, part));
                            text.push('\n');
                        }
                        Content::ToolCall { id, name, arguments, .. } => {
                            let wire = if native { id.clone() } else { foreign_tool_id(id, assistant.api) };
                            let mut call = Enc::new();
                            call.string(1, &wire).string(2, name).string(3, &arguments.to_string());
                            calls.push(call.finish());
                            wire_ids.insert(id, wire);
                        }
                        Content::RedactedThinking { .. } | Content::Image { .. } => {}
                    }
                }
                if text.is_empty() && thinking.is_empty() && signature.is_empty() && calls.is_empty() {
                    continue;
                }
                let id = match &assistant.response_id {
                    Some(id) if native && !id.is_empty() => id.clone(),
                    _ => message_id(cascade_id, index, "assistant"),
                };
                let mut prompt = Enc::new();
                prompt.string(1, &id).uint(2, SOURCE_SYSTEM).string(3, &text);
                for call in &calls {
                    prompt.bytes_always(6, call);
                }
                prompt.string(11, &thinking).string(12, &signature);
                prompts.push(prompt.finish());
            }
            Message::ToolResult(result) => {
                let wire = wire_ids.get(result.tool_call_id.as_str()).cloned().unwrap_or_else(|| result.tool_call_id.clone());
                let (text, images) = flatten(model, &result.content);
                let mut prompt = Enc::new();
                prompt
                    .string(1, &message_id(cascade_id, index, &format!("tool\0{wire}")))
                    .uint(2, SOURCE_TOOL)
                    .string(3, &text)
                    .string(7, &wire)
                    .bool(9, result.is_error);
                for image in &images {
                    prompt.bytes_always(10, image);
                }
                prompts.push(prompt.finish());
            }
        }
    }
    prompts
}

/// Text blocks joined as they are, and `ImageData` messages (the
/// placeholder text for a model that can't see images).
fn flatten(model: &Model, content: &[Content]) -> (String, Vec<Vec<u8>>) {
    let mut text = String::new();
    let mut images = Vec::new();
    for block in content {
        match block {
            Content::Text { text: part, .. } => text.push_str(part),
            Content::Image { data, mime_type } if model.images => {
                let mut image = Enc::new();
                image.string(1, data).string(2, mime_type);
                images.push(image.finish());
            }
            Content::Image { .. } => text.push_str(IMAGE_OMITTED),
            _ => {}
        }
    }
    (text, images)
}

/// A UUID-shaped id from the first 128 bits of `seed`'s SHA-256.
fn deterministic_uuid(seed: &str) -> String {
    let hex = sha256_hex(seed);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn message_id(cascade_id: &str, index: usize, role: &str) -> String {
    deterministic_uuid(&format!("{cascade_id}\0{index}\0{role}"))
}

/// Another model's tool-call id as Cascade accepts it: a Responses
/// composite (`call_id|item_id`) keeps its call part, any other id every
/// segment; then `[A-Za-z0-9_-]` only, at most 40 characters.
fn foreign_tool_id(id: &str, source: Api) -> String {
    let responses = matches!(source, Api::OpenAiResponses | Api::OpenAiCodexResponses | Api::AzureOpenAiResponses);
    let call = match id.find('|') {
        Some(at) if responses && at > 0 => &id[..at],
        _ => id,
    };
    call.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' })
        .take(TOOL_CALL_ID_MAX_LEN)
        .collect()
}

fn gzip(bytes: &[u8]) -> Result<Vec<u8>, Ending> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(bytes.len() / 4), Compression::default());
    encoder.write_all(bytes).and_then(|()| encoder.finish()).map_err(|error| Ending::Error(format!("Devin request compression failed: {error}")))
}

fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, Ending> {
    let mut plain = Vec::new();
    GzDecoder::new(bytes)
        .read_to_end(&mut plain)
        .map_err(|error| Ending::Error(format!("Devin API error: undecodable gzip frame: {error}")))?;
    Ok(plain)
}

// ----- the response stream -----------------------------------------------------

/// What went out, for the trailer's evidence and overflow recovery.
struct Sent<'a> {
    model: &'a str,
    request_bytes: usize,
    compressed_bytes: Option<usize>,
    tools: usize,
    messages: usize,
    /// The encoded prompts compaction could shrink (all but the active turn).
    history: &'a [Vec<u8>],
}

fn read_stream(turn: &mut Turn<'_>, mut body: impl Read, sent: &Sent<'_>) -> Result<StopReason, Ending> {
    let mut decoder = FrameDecoder::default();
    let mut chunk = vec![0u8; 16 * 1024];
    let mut stream = Stream::default();
    loop {
        let read = body.read(&mut chunk).map_err(|error| Ending::Error(format!("network error: {error}")))?;
        if read == 0 {
            break;
        }
        decoder.push(&chunk[..read]);
        loop {
            if let Some(len) = decoder.next_len()
                && len > MAX_FRAME_PAYLOAD
            {
                return Err(Ending::Error(format!("Devin Connect frame length {len} exceeds {MAX_FRAME_PAYLOAD}-byte cap")));
            }
            let Some(frame) = decoder.next_frame() else { break };
            let payload = if frame.flags & COMPRESSED_FLAG != 0 { gunzip(&frame.payload)? } else { frame.payload };
            if frame.flags & END_STREAM_FLAG != 0 {
                if let Some(error) = trailer_error(String::from_utf8_lossy(&payload).trim()) {
                    return Err(stream.rejected(error, sent));
                }
                continue;
            }
            stream.apply(turn, &payload)?;
            turn.check()?;
        }
    }
    Ok(stream.stop())
}

/// The blocks a response is filling.
#[derive(Default)]
struct Stream {
    text: Option<usize>,
    thinking: Option<usize>,
    /// Streamed tool-call id → content index.
    tools: HashMap<String, usize>,
    /// The call an id-less delta continues.
    active_tool: Option<String>,
    stop_reason: u64,
    had_output: bool,
}

impl Stream {
    /// One `GetChatMessageResponse`.
    fn apply(&mut self, turn: &mut Turn<'_>, payload: &[u8]) -> Result<(), Ending> {
        let msg = Msg::decode(payload)
            .map_err(|error| Ending::Error(format!("Devin API error: undecodable GetChatMessageResponse: {error:#}")))?;
        let message_id = msg.string(1);
        if !message_id.is_empty() && turn.msg.response_id.is_none() {
            turn.msg.response_id = Some(message_id);
        }

        let thinking = msg.string(9);
        if !thinking.is_empty() {
            self.had_output = true;
            let index = *self.thinking.get_or_insert_with(|| turn.start_thinking());
            let signature = msg.string(10);
            if !signature.is_empty()
                && let Some(Content::Thinking { thinking_signature, .. }) = turn.msg.content.get_mut(index)
            {
                *thinking_signature = Some(signature);
            }
            turn.delta(index, &thinking);
        }

        let text = msg.string(3);
        if !text.is_empty() {
            self.had_output = true;
            self.thinking = None;
            let index = *self.text.get_or_insert_with(|| turn.start_text());
            turn.delta(index, &text);
        }

        let calls = msg.all_msgs(6);
        if !calls.is_empty() {
            self.had_output = true;
            self.text = None;
            self.thinking = None;
            for call in calls {
                let id = call.string(1);
                let Some(id) = (if id.is_empty() { self.active_tool.clone() } else { Some(id) }) else { continue };
                let name = call.string(2);
                let index = match self.tools.get(&id) {
                    Some(index) => *index,
                    None => {
                        let index = turn.start_tool_call(id.clone(), name.clone());
                        self.tools.insert(id.clone(), index);
                        index
                    }
                };
                if !name.is_empty()
                    && let Some(Content::ToolCall { name: slot, .. }) = turn.msg.content.get_mut(index)
                {
                    *slot = name;
                }
                self.active_tool = Some(id);
                let arguments = call.string(3);
                if arguments.is_empty() {
                    continue;
                }
                // Arguments arrive as growing snapshots or as pieces.
                let previous = turn.tool_buffer(index).unwrap_or_default();
                let delta = match arguments.strip_prefix(previous) {
                    Some(rest) => rest.to_owned(),
                    None => arguments,
                };
                turn.tool_delta(index, &delta);
            }
        }

        let stop_reason = msg.uint(5);
        if stop_reason != 0 {
            self.stop_reason = stop_reason;
        }
        if let Some(usage) = msg.msg(7) {
            let tokens = &mut turn.msg.usage;
            tokens.input = usage.uint(2);
            tokens.output = usage.uint(3);
            tokens.cache_write = usage.uint(4);
            tokens.cache_read = usage.uint(5);
        }
        Ok(())
    }

    fn stop(&self) -> StopReason {
        if !self.tools.is_empty() {
            StopReason::ToolUse
        } else if self.stop_reason == STOP_REASON_MAX_TOKENS {
            StopReason::Length
        } else {
            StopReason::Stop
        }
    }

    /// The turn's error for a rejecting trailer. These carry no HTTP body,
    /// so the trailer is logged with the request's shape first.
    fn rejected(&self, error: TrailerError, sent: &Sent<'_>) -> Ending {
        log::warn!(
            "devin: stream rejected via Connect trailer (model {}, code {}, message {}, detail {:?}, trailer {}, request {} bytes, \
             compressed {:?}, {} tools, {} messages, had output {})",
            sent.model,
            error.code,
            error.message,
            error.detail,
            error.raw,
            sent.request_bytes,
            sent.compressed_bytes,
            sent.tools,
            sent.messages,
            self.had_output
        );
        let mut message = error.formatted;
        // Small requests hit the same opaque rejection intermittently (and it
        // stays retryable); a large compactable history likely benefits from
        // the overflow path. The system prompt and tools don't count: history
        // maintenance can't shrink them.
        if !self.had_output && error.code.eq_ignore_ascii_case("invalid_argument") && mentions_internal_error(&error.message) {
            let history: usize = sent.history.iter().map(|prompt| 1 + varint_len(prompt.len()) + prompt.len()).sum();
            if history >= LARGE_HISTORY_RECOVERY_BYTES {
                log::warn!("devin: treating a {history}-byte history's invalid_argument as context overflow (model {})", sent.model);
                message.push_str(&format!(" (a {history}-byte history: treated as context length exceeded)"));
            }
        }
        Ending::Error(message)
    }
}

fn varint_len(mut value: usize) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

/// `\binternal error\b`, case-insensitively.
fn mentions_internal_error(message: &str) -> bool {
    const NEEDLE: &str = "internal error";
    let lower = message.to_lowercase();
    let word = |ch: Option<char>| ch.is_some_and(|ch| ch.is_alphanumeric() || ch == '_');
    lower.match_indices(NEEDLE).any(|(at, _)| !word(lower[..at].chars().next_back()) && !word(lower[at + NEEDLE.len()..].chars().next()))
}

/// A Connect end-of-stream trailer's `{error: {code, message, details}}`.
#[derive(Debug)]
struct TrailerError {
    code: String,
    message: String,
    formatted: String,
    detail: Option<String>,
    /// The raw trailer, bounded, for the log.
    raw: String,
}

/// The error a trailer carries; `None` for a clean end or anything else.
fn trailer_error(text: &str) -> Option<TrailerError> {
    if text.is_empty() {
        return None;
    }
    let parsed: Json = serde_json::from_str(text).ok()?;
    let error = parsed.get("error").filter(|error| error.is_object())?;
    let code = error.get("code").and_then(Json::as_str).unwrap_or_default();
    let message = error.get("message").and_then(Json::as_str).unwrap_or_default();
    if code.is_empty() && message.is_empty() {
        return None;
    }
    let mut formatted = if code.is_empty() {
        format!("Devin stream error: {message}")
    } else {
        format!("Devin stream error {code}: {message}")
    };
    let detail = error.get("details").and_then(summarize_details);
    if let Some(detail) = &detail {
        formatted.push_str(&format!(" [details: {detail}]"));
    }
    Some(TrailerError { code: code.to_owned(), message: message.to_owned(), formatted, detail, raw: bounded(text) })
}

/// `type: debug` (else `type: value`) per Connect error detail, bounded.
fn summarize_details(details: &Json) -> Option<String> {
    let mut summary = String::new();
    for entry in details.as_array()? {
        let Some(record) = entry.as_object() else { continue };
        let kind = record.get("type").and_then(Json::as_str).filter(|kind| !kind.is_empty()).map(bounded);
        let debug = record.get("debug").map(|debug| debug.as_str().map_or_else(|| debug.to_string(), str::to_owned));
        let value = record.get("value").and_then(Json::as_str).filter(|value| !value.is_empty());
        let evidence = match debug.as_deref() {
            Some(debug) => Some(debug),
            None => value,
        }
        .filter(|evidence| !evidence.is_empty())
        .map(bounded);
        let part = match (kind, evidence) {
            (Some(kind), Some(evidence)) => format!("{kind}: {evidence}"),
            (Some(part), None) | (None, Some(part)) => part,
            (None, None) => continue,
        };
        let next = if summary.is_empty() { part } else { format!("{summary}; {part}") };
        if next.chars().count() > MAX_TRAILER_EVIDENCE_CHARS {
            return Some(bounded(&next));
        }
        summary = next;
    }
    (!summary.is_empty()).then_some(summary)
}

/// `text` cut to [`MAX_TRAILER_EVIDENCE_CHARS`] characters plus `…`.
fn bounded(text: &str) -> String {
    match text.char_indices().nth(MAX_TRAILER_EVIDENCE_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests;
