//! OpenAI Responses, and OpenAI Codex (the same wire to chatgpt.com with
//! Codex shaping). Slice 1.
//!
//! Requests are stateless (`store: false`); encrypted reasoning items ride
//! in `thinkingSignature` and replay as native `reasoning` items.

use std::{
    collections::{HashMap, HashSet},
    io::Read,
    sync::Mutex,
};

use base64::Engine;
use serde_json::{Value, json};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn, copilot, demote_thinking, effort_str, endpoint, install_id, merge_headers, prepare_messages,
    resolve_effort, result_text, same_model, sha256_hex, with_auth,
};
use crate::{
    http::{self, Failure},
    search::{SEARCH_SYSTEM, SearchAnswer},
    sse::SseReader,
    types::{
        AbortSignal, Api, AuthKind, Content, Context, Effort, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions,
        UserMessage,
    },
};

const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api";
/// Pinned Codex client version (`@openai/codex`), sent as `version` and `client_version`.
pub(crate) const CODEX_CLIENT_VERSION: &str = "0.177.1";
const JWT_AUTH_CLAIM: &str = "https://api.openai.com/auth";
const CODEX_INTERRUPTED_TOOL_OUTPUT: &str = "[No tool output recorded: the tool call was interrupted before it produced a result.]";
const ORPHAN_OUTPUT_LIMIT: usize = 16_000;
/// The API's `web_search` fee: $10 per 1,000 calls, on top of the tokens.
const SEARCH_FEE_USD: f64 = 0.01;

pub struct ResponsesProvider {
    codex: bool,
    /// Codex thread/window/turn identity per session id.
    sessions: Mutex<HashMap<String, CodexSession>>,
}

#[derive(Clone)]
struct CodexSession {
    thread_id: String,
    window_id: String,
    turn_id: String,
}

impl ResponsesProvider {
    /// `openai-responses` (api.openai.com and compatible servers).
    pub fn openai() -> Self {
        Self { codex: false, sessions: Mutex::new(HashMap::new()) }
    }

    /// `openai-codex-responses` (ChatGPT subscription via chatgpt.com).
    pub fn codex() -> Self {
        Self { codex: true, sessions: Mutex::new(HashMap::new()) }
    }
}

impl Provider for ResponsesProvider {
    fn api(&self) -> Api {
        if self.codex { Api::OpenAiCodexResponses } else { Api::OpenAiResponses }
    }

    fn stream(
        &self,
        model: &Model,
        ctx: &Context,
        opts: &StreamOptions,
        auth: &ResolvedAuth,
        sink: &mut dyn FnMut(StreamEvent) -> std::ops::ControlFlow<()>,
    ) {
        let Some((model, auth)) = super::shape(model, auth, opts, sink) else { return };
        let (model, auth) = (&*model, &*auth);
        Turn::run(model, opts, sink, |turn| {
            let url = if self.codex { codex_url(&model.base_url) } else { endpoint(&model.base_url, OPENAI_BASE_URL, "/responses") };
            let mut effort = resolve_effort(model, opts.effort).or_else(|| lowest_effort(model));
            let mut strict = model.compat.strict_tools;
            loop {
                let (body, headers) = if self.codex {
                    let session = self.codex_session(opts.session_id.as_deref(), ctx);
                    let body = build_codex_body(model, ctx, opts, effort, session.as_ref());
                    (body, codex_headers(model, opts, auth, session.as_ref()))
                } else {
                    (build_openai_body(model, ctx, opts, effort, strict), openai_headers(model, ctx, auth))
                };
                let bytes = serde_json::to_vec(&body).unwrap_or_default();
                let (url, headers) = super::bedrock_mantle::prepare(model, auth, &url, headers, &bytes).map_err(Ending::Error)?;
                match copilot::post(model, &url, &headers, &bytes, &opts.abort) {
                    Ok(response) => return read_stream(turn, response.into_reader()),
                    Err(Failure::Http { status: 400 | 422, body, .. }) if effort.is_some() && is_effort_rejection(&body) => {
                        let lower = effort.and_then(|current| lower_effort(model, current));
                        log::debug!("openai responses: reasoning effort {effort:?} rejected; stepping down to {lower:?}");
                        effort = lower;
                    }
                    Err(Failure::Http { status: 400, body, .. }) if strict && body.to_lowercase().contains("strict") => {
                        strict = false;
                    }
                    Err(failure) => return Err(failure.into()),
                }
            }
        });
    }

    /// OpenAI's own API and ChatGPT's Codex backend host the `web_search`
    /// tool; another Responses server needn't.
    fn supports_web_search(&self, model: &Model) -> bool {
        let base = model.base_url.trim().trim_end_matches('/');
        base.is_empty() || base == if self.codex { CODEX_BASE_URL } else { OPENAI_BASE_URL }
    }

    /// A ChatGPT plan covers Codex searches; the API bills each one.
    fn web_search(&self, model: &Model, query: &str, opts: &StreamOptions, auth: &ResolvedAuth) -> Result<SearchAnswer, String> {
        let (model, auth) = with_auth(model, auth).map_err(|err| format!("{err:#}"))?;
        let (model, auth) = (&*model, &*auth);
        let question = Message::User(UserMessage {
            content: vec![Content::Text { text: query.trim().to_owned(), text_signature: None }],
            timestamp: super::now_ms(),
        });
        let ctx = Context { system: vec![SEARCH_SYSTEM.to_owned()], messages: vec![question], tools: Vec::new() };
        let opts = StreamOptions { abort: opts.abort.clone(), ..StreamOptions::default() };
        // `minimal` reasoning can't search.
        let effort = model.thinking.as_ref().and_then(|spec| spec.efforts.iter().copied().filter(|effort| *effort >= Effort::Low).min());
        let (url, mut body, headers) = if self.codex {
            (codex_url(&model.base_url), build_codex_body(model, &ctx, &opts, effort, None), codex_headers(model, &opts, auth, None))
        } else {
            let url = endpoint(&model.base_url, OPENAI_BASE_URL, "/responses");
            (url, build_openai_body(model, &ctx, &opts, effort, false), openai_headers(model, &ctx, auth))
        };
        body["tools"] = json!([{ "type": "web_search" }]);
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        let response = http::post(&url, &headers, &bytes, &opts.abort).map_err(|failure| failure.message())?;
        let (mut answer, searches) = read_search_stream(response.into_reader(), &opts.abort)?;
        crate::price(model, &mut answer.usage);
        if !self.codex {
            answer.usage.cost.total += SEARCH_FEE_USD * searches as f64;
        }
        Ok(answer)
    }
}

impl ResponsesProvider {
    /// The Codex thread/window ids for this session, with a fresh turn id
    /// whenever the context ends in a user message (a new logical turn).
    fn codex_session(&self, session_id: Option<&str>, ctx: &Context) -> Option<CodexSession> {
        let session_id = session_id.filter(|id| !id.is_empty())?;
        let new_turn = !matches!(ctx.messages.last(), Some(Message::ToolResult(_)));
        let mut sessions = self.sessions.lock().ok()?;
        let session = sessions.entry(session_id.to_owned()).or_insert_with(|| CodexSession {
            thread_id: super::uuid_v4(),
            window_id: super::uuid_v4(),
            turn_id: super::uuid_v4(),
        });
        if new_turn {
            session.turn_id = super::uuid_v4();
        }
        Some(session.clone())
    }
}

fn codex_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let base = if base.is_empty() { CODEX_BASE_URL } else { base };
    if base.ends_with("/codex/responses") {
        base.to_owned()
    } else if base.ends_with("/codex") {
        format!("{base}/responses")
    } else {
        format!("{base}/codex/responses")
    }
}

pub(super) fn lowest_effort(model: &Model) -> Option<Effort> {
    model.thinking.as_ref()?.efforts.iter().copied().min()
}

pub(super) fn lower_effort(model: &Model, current: Effort) -> Option<Effort> {
    let spec = model.thinking.as_ref()?;
    spec.efforts.iter().copied().filter(|effort| *effort < current).max()
}

pub(super) fn is_effort_rejection(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("reasoning") && lower.contains("effort")
}

/// Normalize a cache key to the 64-character wire limit.
pub(crate) fn prompt_cache_key(session_id: Option<&str>) -> Option<String> {
    let id = session_id.filter(|id| !id.is_empty())?;
    Some(if id.len() <= 64 { id.to_owned() } else { format!("pc_{}", &sha256_hex(id)[..40]) })
}

// ----- request ---------------------------------------------------------------

fn reasoning_param(effort: Option<Effort>) -> Option<Value> {
    effort.map(|effort| json!({ "effort": effort_str(effort), "summary": "auto" }))
}

pub(super) fn build_openai_body(model: &Model, ctx: &Context, opts: &StreamOptions, effort: Option<Effort>, strict: bool) -> Value {
    let messages = prepare_messages(model, &ctx.messages);
    let input = convert_input(model, &messages, false);
    let mut body = json!({
        "model": model.id.as_ref(),
        "input": input,
        "stream": true,
        "store": false,
    });
    let system: Vec<&str> = ctx.system.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if !system.is_empty() {
        body["instructions"] = json!(system.join("\n\n"));
    }
    if let Some(key) = prompt_cache_key(opts.session_id.as_deref()) {
        body["prompt_cache_key"] = json!(key);
    }
    if let Some(max) = opts.max_tokens {
        let cap = if model.max_tokens > 0 { max.min(model.max_tokens) } else { max };
        body["max_output_tokens"] = json!(cap);
    }
    if !ctx.tools.is_empty() {
        body["tools"] = tools(ctx, strict);
        body["tool_choice"] = json!("auto");
        body["parallel_tool_calls"] = json!(true);
    }
    if model.thinking.is_some() {
        if let Some(reasoning) = reasoning_param(effort) {
            body["reasoning"] = reasoning;
        }
        body["include"] = json!(["reasoning.encrypted_content"]);
    } else if let Some(temperature) = opts.temperature {
        // Reasoning models reject sampling parameters.
        body["temperature"] = json!(temperature);
    }
    body
}

fn tools(ctx: &Context, strict: bool) -> Value {
    Value::Array(
        ctx.tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    "strict": strict && tool.strict,
                })
            })
            .collect(),
    )
}

/// Codex: system[0] is `instructions`, the rest developer messages; no
/// sampling parameters or output caps (the backend 400s on them); ids
/// dropped from replayed items, call ids sanitized, orphaned call/output
/// pairs repaired.
fn build_codex_body(model: &Model, ctx: &Context, opts: &StreamOptions, effort: Option<Effort>, session: Option<&CodexSession>) -> Value {
    let messages = prepare_messages(model, &ctx.messages);
    let mut input = convert_input(model, &messages, true);
    for item in &mut input {
        if let Some(object) = item.as_object_mut() {
            object.remove("id");
            if let Some(Value::String(call_id)) = object.get_mut("call_id") {
                *call_id = sanitize_codex_call_id(call_id);
            }
        }
    }
    let mut input = repair_tool_pairs(input);
    let system: Vec<&str> = ctx.system.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    let developer: Vec<Value> = system
        .iter()
        .skip(1)
        .map(|text| json!({ "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": text }] }))
        .collect();
    if !developer.is_empty() {
        input.splice(0..0, developer);
    }
    // Every request needs visible input: replay the last instruction as a user turn.
    if !input.iter().any(|item| item["role"] != "developer")
        && let Some(last) = system.last()
    {
        input.push(json!({ "type": "message", "role": "user", "content": [{ "type": "input_text", "text": last }] }));
    }
    let mut body = json!({
        "model": model.id.as_ref(),
        "input": input,
        "stream": true,
        "store": false,
        "include": ["reasoning.encrypted_content"],
    });
    if let Some(first) = system.first() {
        body["instructions"] = json!(first);
    }
    if let Some(key) = prompt_cache_key(opts.session_id.as_deref()) {
        body["prompt_cache_key"] = json!(key);
    }
    if !ctx.tools.is_empty() {
        body["tools"] = tools(ctx, false);
        body["tool_choice"] = json!("auto");
        body["parallel_tool_calls"] = json!(true);
    }
    if let Some(reasoning) = reasoning_param(effort) {
        body["reasoning"] = reasoning;
    }
    if let Some(session) = session {
        let metadata = codex_metadata(session, opts.session_id.as_deref().unwrap_or_default());
        body["client_metadata"] = json!({
            "x-codex-installation-id": install_id(),
            "session_id": opts.session_id.as_deref().unwrap_or_default(),
            "thread_id": session.thread_id,
            "x-codex-window-id": session.window_id,
            "turn_id": session.turn_id,
            "x-codex-turn-metadata": metadata,
        });
    }
    body
}

/// `x-codex-turn-metadata`: ASCII-only JSON in codex-rs field order.
fn codex_metadata(session: &CodexSession, session_id: &str) -> String {
    let quote = |text: &str| Value::String(text.to_owned()).to_string();
    let json = format!(
        "{{\"installation_id\":{},\"session_id\":{},\"thread_id\":{},\"turn_id\":{},\"window_id\":{},\"request_kind\":\"turn\"}}",
        quote(install_id()),
        quote(session_id),
        quote(&session.thread_id),
        quote(&session.turn_id),
        quote(&session.window_id),
    );
    let mut ascii = String::with_capacity(json.len());
    for unit in json.encode_utf16() {
        if unit < 0x7f {
            ascii.push(unit as u8 as char);
        } else {
            ascii.push_str(&format!("\\u{unit:04x}"));
        }
    }
    ascii
}

/// A call id Codex accepts.
fn sanitize_codex_call_id(raw: &str) -> String {
    let base = match raw.find(['|', '\n']) {
        Some(0) => &raw[1..],
        Some(at) => &raw[..at],
        None => raw,
    };
    let sanitized: String = base.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' { ch } else { '_' }).collect();
    let sanitized = sanitized.trim_end_matches('_').to_owned();
    if !sanitized.is_empty() && sanitized.len() <= 64 && sanitized == base {
        return sanitized;
    }
    let hash = &sha256_hex(if base.is_empty() { raw } else { base })[..16];
    let stem = if sanitized.is_empty() { "call".to_owned() } else { sanitized };
    let keep = 63usize.saturating_sub(hash.len()).min(stem.len());
    let mut id = format!("{}_{hash}", &stem[..keep]);
    id.truncate(64);
    id
}

/// Outputs without a call become assistant notes; calls without an output
/// get the interrupted placeholder.
fn repair_tool_pairs(input: Vec<Value>) -> Vec<Value> {
    let call_ids: HashSet<String> = input
        .iter()
        .filter(|item| item["type"] == "function_call")
        .filter_map(|item| item["call_id"].as_str().map(str::to_owned))
        .collect();
    let output_ids: HashSet<String> = input
        .iter()
        .filter(|item| item["type"] == "function_call_output")
        .filter_map(|item| item["call_id"].as_str().map(str::to_owned))
        .collect();
    let mut repaired = Vec::with_capacity(input.len());
    for item in input {
        let call_id = item["call_id"].as_str().unwrap_or_default().to_owned();
        if item["type"] == "function_call_output" && !call_ids.contains(&call_id) {
            let mut text = match &item["output"] {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            if text.len() > ORPHAN_OUTPUT_LIMIT {
                let mut cut = ORPHAN_OUTPUT_LIMIT;
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                text.truncate(cut);
                text.push_str("\n...[truncated]");
            }
            repaired.push(
                json!({ "type": "message", "role": "assistant", "content": format!("[Previous tool result; call_id={call_id}]: {text}") }),
            );
            continue;
        }
        let orphan_call = item["type"] == "function_call" && !output_ids.contains(&call_id);
        repaired.push(item);
        if orphan_call {
            repaired.push(json!({ "type": "function_call_output", "call_id": call_id, "output": CODEX_INTERRUPTED_TOOL_OUTPUT }));
        }
    }
    repaired
}

/// `callId|itemId` → (`call_…` ≤ 64 chars, `fc_…` item id).
fn split_tool_call_id(id: &str) -> (String, Option<String>) {
    let (call, item) = match id.split_once('|') {
        Some((call, item)) => (call, Some(item)),
        None => (id, None),
    };
    let mut call = if call.starts_with("call") { call.to_owned() } else { format!("call_{call}") };
    if call.len() > 64 || call.len() <= "call_".len() {
        call = format!("call_{}", &sha256_hex(id)[..32]);
    }
    let item = item.filter(|item| !item.is_empty()).map(|item| {
        let mut item = if item.starts_with("fc") { item.to_owned() } else { format!("fc_{item}") };
        item.truncate(64);
        item
    });
    (call, item)
}

/// A stored reasoning item (the serialized `output_item.done` payload).
fn reasoning_item(signature: Option<&str>) -> Option<Value> {
    let parsed: Value = serde_json::from_str(signature?).ok()?;
    (parsed["type"] == "reasoning" && parsed["id"].is_string()).then_some(parsed)
}

/// The `{"v":1,"id":…}` text signature's message id.
fn text_signature_id(signature: Option<&str>) -> Option<String> {
    let signature = signature?;
    if signature.starts_with('{')
        && let Ok(parsed) = serde_json::from_str::<Value>(signature)
        && parsed["v"] == 1
    {
        return parsed["id"].as_str().map(str::to_owned);
    }
    Some(signature.to_owned())
}

fn image_part(model: &Model, data: &str, mime_type: &str) -> Value {
    if model.images {
        json!({ "type": "input_image", "image_url": format!("data:{mime_type};base64,{data}"), "detail": "auto" })
    } else {
        json!({ "type": "input_text", "text": IMAGE_OMITTED })
    }
}

fn convert_input(model: &Model, messages: &[Message], codex: bool) -> Vec<Value> {
    let mut input = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        match message {
            Message::User(user) => {
                let parts: Vec<Value> = user
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "type": "input_text", "text": text })),
                        Content::Image { data, mime_type } => Some(image_part(model, data, mime_type)),
                        _ => None,
                    })
                    .collect();
                if !parts.is_empty() {
                    input.push(json!({ "type": "message", "role": "user", "content": parts }));
                }
            }
            Message::Assistant(assistant) => {
                let same = same_model(assistant, model);
                let replayable = assistant.stop_reason != StopReason::Error
                    && assistant.content.iter().any(|block| {
                        matches!(block, Content::Thinking { thinking_signature, .. } if reasoning_item(thinking_signature.as_deref()).is_some())
                    });
                let mut unsigned_text = 0;
                for block in &assistant.content {
                    match block {
                        Content::Thinking { thinking, thinking_signature } => {
                            if let Some(item) = reasoning_item(thinking_signature.as_deref()).filter(|_| replayable) {
                                input.push(item);
                            } else if !same && !thinking.trim().is_empty() {
                                input.push(assistant_text(&demote_thinking(model, thinking), None));
                            }
                        }
                        Content::Text { text, text_signature } if !text.is_empty() => {
                            let id = if codex || !replayable {
                                None
                            } else {
                                text_signature_id(text_signature.as_deref()).or_else(|| {
                                    unsigned_text += 1;
                                    Some(if unsigned_text == 1 {
                                        format!("msg_{message_index}")
                                    } else {
                                        format!("msg_{message_index}_{unsigned_text}")
                                    })
                                })
                            };
                            input.push(assistant_text(text, id));
                        }
                        Content::ToolCall { id, name, arguments, .. } => {
                            let (call_id, item_id) = split_tool_call_id(id);
                            let mut item = json!({
                                "type": "function_call",
                                "call_id": call_id,
                                "name": name,
                                "arguments": arguments.to_string(),
                            });
                            if let Some(item_id) = item_id.filter(|_| replayable && same) {
                                item["id"] = json!(item_id);
                            }
                            input.push(item);
                        }
                        _ => {}
                    }
                }
            }
            Message::ToolResult(result) => {
                let (call_id, _) = split_tool_call_id(&result.tool_call_id);
                let text = result_text(result);
                let has_images = result.content.iter().any(|block| matches!(block, Content::Image { .. }));
                let output = if has_images && model.images {
                    Value::Array(
                        result
                            .content
                            .iter()
                            .filter_map(|block| match block {
                                Content::Text { text, .. } => Some(json!({ "type": "input_text", "text": text })),
                                Content::Image { data, mime_type } => Some(image_part(model, data, mime_type)),
                                _ => None,
                            })
                            .collect(),
                    )
                } else if has_images {
                    json!(if text.is_empty() { IMAGE_OMITTED.to_owned() } else { format!("{text}\n{IMAGE_OMITTED}") })
                } else {
                    json!(text)
                };
                input.push(json!({ "type": "function_call_output", "call_id": call_id, "output": output }));
            }
        }
    }
    input
}

fn assistant_text(text: &str, id: Option<String>) -> Value {
    let mut item = json!({
        "type": "message",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": text, "annotations": [] }],
        "status": "completed",
    });
    if let Some(id) = id {
        let mut id = id;
        id.truncate(64);
        item["id"] = json!(id);
    }
    item
}

// ----- headers ---------------------------------------------------------------

fn openai_headers(model: &Model, ctx: &Context, auth: &ResolvedAuth) -> Vec<(String, String)> {
    let mut headers =
        vec![("content-type".to_owned(), "application/json".to_owned()), ("accept".to_owned(), "text/event-stream".to_owned())];
    if auth.kind != AuthKind::None && !auth.token.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {}", auth.token)));
    }
    if copilot::is_copilot(model) {
        headers.extend(copilot::request_headers(ctx));
    }
    merge_headers(model, headers)
}

fn codex_headers(model: &Model, opts: &StreamOptions, auth: &ResolvedAuth, session: Option<&CodexSession>) -> Vec<(String, String)> {
    let claims = jwt_auth_claims(&auth.token);
    let mut headers = vec![
        ("content-type".to_owned(), "application/json".to_owned()),
        ("accept".to_owned(), "text/event-stream".to_owned()),
        ("authorization".to_owned(), format!("Bearer {}", auth.token)),
        ("originator".to_owned(), crate::auth::openai_codex::ORIGINATOR.to_owned()),
        ("version".to_owned(), CODEX_CLIENT_VERSION.to_owned()),
        ("user-agent".to_owned(), format!("dove/{}", env!("CARGO_PKG_VERSION"))),
        ("x-codex-routing-hint".to_owned(), format!("model={}", model.id)),
    ];
    let account = auth
        .account_id
        .clone()
        .filter(|id| !id.is_empty())
        .or_else(|| claims.as_ref().and_then(|claims| claims["chatgpt_account_id"].as_str().map(str::to_owned)));
    if let Some(account) = account {
        headers.push(("chatgpt-account-id".to_owned(), account));
    }
    if let Some(residency) = claims.as_ref().and_then(codex_residency) {
        headers.push(("x-openai-internal-codex-residency".to_owned(), residency));
    }
    if let Some(session_id) = opts.session_id.as_deref().filter(|id| !id.is_empty()) {
        headers.push(("session_id".to_owned(), session_id.to_owned()));
        headers.push(("conversation_id".to_owned(), session_id.to_owned()));
        headers.push(("x-client-request-id".to_owned(), session_id.to_owned()));
        if let Some(session) = session {
            headers.push(("session-id".to_owned(), session_id.to_owned()));
            headers.push(("thread-id".to_owned(), session.thread_id.clone()));
            headers.push(("x-codex-window-id".to_owned(), session.window_id.clone()));
            headers.push(("x-codex-installation-id".to_owned(), install_id().to_owned()));
            headers.push(("x-codex-turn-metadata".to_owned(), codex_metadata(session, session_id)));
        }
    }
    merge_headers(model, headers)
}

/// The `https://api.openai.com/auth` claim object of a ChatGPT access token.
fn jwt_auth_claims(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let auth = claims.get(JWT_AUTH_CLAIM)?.clone();
    auth.is_object().then_some(auth)
}

/// `chatgpt_data_residency`, else `chatgpt_compute_residency`; none for
/// unconstrained accounts.
fn codex_residency(claims: &Value) -> Option<String> {
    for key in ["chatgpt_data_residency", "chatgpt_compute_residency"] {
        if let Some(value) = claims[key].as_str().map(str::trim).filter(|v| !v.is_empty()) {
            return (!value.eq_ignore_ascii_case("no_constraint")).then(|| value.to_owned());
        }
    }
    None
}

// ----- response stream ------------------------------------------------------

/// An open output item: its content block and, for reasoning, the summary
/// parts seen so far.
struct OpenItem {
    index: usize,
    summary_parts: usize,
}

pub(super) fn read_stream(turn: &mut Turn<'_>, body: impl Read) -> Result<StopReason, Ending> {
    let mut by_output: HashMap<u64, OpenItem> = HashMap::new();
    let mut by_item_id: HashMap<String, u64> = HashMap::new();
    for event in SseReader::new(body) {
        let event = event.map_err(|error| Ending::Error(format!("network error: {error}")))?;
        if event.data.trim() == "[DONE]" {
            break;
        }
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            turn.check()?;
            continue;
        };
        let kind = data["type"].as_str().unwrap_or(event.name()).to_owned();
        let lookup = |by_output: &HashMap<u64, OpenItem>, by_item_id: &HashMap<String, u64>| -> Option<u64> {
            data["output_index"]
                .as_u64()
                .filter(|index| by_output.contains_key(index))
                .or_else(|| data["item_id"].as_str().and_then(|id| by_item_id.get(id).copied()))
        };
        match kind.as_str() {
            "response.created" | "response.in_progress" => {
                if let Some(id) = data["response"]["id"].as_str() {
                    turn.msg.response_id = Some(id.to_owned());
                }
            }
            "response.output_item.added" => {
                let item = &data["item"];
                let output_index = data["output_index"].as_u64().unwrap_or(by_output.len() as u64);
                let item_id = item["id"].as_str().unwrap_or_default().to_owned();
                let index = match item["type"].as_str().unwrap_or_default() {
                    "reasoning" => Some(turn.start_thinking()),
                    "message" => {
                        let index = turn.start_text();
                        if let Some(Content::Text { text_signature, .. }) = turn.msg.content.get_mut(index) {
                            *text_signature = Some(json!({ "v": 1, "id": item_id }).to_string());
                        }
                        Some(index)
                    }
                    "function_call" => {
                        let call_id = item["call_id"].as_str().unwrap_or_default();
                        let id = if item_id.is_empty() { call_id.to_owned() } else { format!("{call_id}|{item_id}") };
                        let index = turn.start_tool_call(id, item["name"].as_str().unwrap_or_default().to_owned());
                        turn.tool_delta(index, item["arguments"].as_str().unwrap_or_default());
                        Some(index)
                    }
                    _ => None,
                };
                if let Some(index) = index {
                    by_output.insert(output_index, OpenItem { index, summary_parts: 0 });
                    if !item_id.is_empty() {
                        by_item_id.insert(item_id, output_index);
                    }
                }
            }
            "response.reasoning_summary_part.added" => {
                if let Some(key) = lookup(&by_output, &by_item_id)
                    && let Some(open) = by_output.get_mut(&key)
                {
                    open.summary_parts += 1;
                    let index = open.index;
                    if open.summary_parts > 1 {
                        turn.delta(index, "\n\n");
                    }
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.output_text.delta"
            | "response.refusal.delta" => {
                if let Some(open) = lookup(&by_output, &by_item_id).and_then(|key| by_output.get(&key)) {
                    turn.delta(open.index, data["delta"].as_str().unwrap_or_default());
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(open) = lookup(&by_output, &by_item_id).and_then(|key| by_output.get(&key)) {
                    turn.tool_delta(open.index, data["delta"].as_str().unwrap_or_default());
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(open) = lookup(&by_output, &by_item_id).and_then(|key| by_output.get(&key))
                    && turn.tool_buffer(open.index).is_some_and(str::is_empty)
                    && let Some(arguments) = data["arguments"].as_str()
                {
                    turn.set_tool_arguments(open.index, super::parse_tool_arguments(arguments));
                }
            }
            "response.output_item.done" => {
                let item = &data["item"];
                let key = data["output_index"]
                    .as_u64()
                    .filter(|index| by_output.contains_key(index))
                    .or_else(|| item["id"].as_str().and_then(|id| by_item_id.get(id).copied()));
                if let Some(open) = key.and_then(|key| by_output.remove(&key)) {
                    finish_item(turn, open.index, item);
                }
            }
            "response.completed" | "response.incomplete" | "response.done" | "response.failed" => {
                let response = &data["response"];
                if let Some(id) = response["id"].as_str() {
                    turn.msg.response_id = Some(id.to_owned());
                }
                apply_usage(turn, &response["usage"]);
                let status = response["status"].as_str().unwrap_or(match kind.as_str() {
                    "response.incomplete" => "incomplete",
                    "response.failed" => "failed",
                    _ => "completed",
                });
                turn.check()?;
                return match status {
                    "failed" | "cancelled" => Err(Ending::Error(response_error(response, status))),
                    "incomplete" if response["incomplete_details"]["reason"] == "content_filter" => {
                        Err(Ending::Error("incomplete: content_filter".into()))
                    }
                    "incomplete" => Ok(StopReason::Length),
                    _ => Ok(if turn.has_tool_calls() { StopReason::ToolUse } else { StopReason::Stop }),
                };
            }
            "error" => {
                let detail = http::error_body_detail(&event.data);
                return Err(Ending::Error(format!("OpenAI stream error: {detail}")));
            }
            _ => {}
        }
        turn.check()?;
    }
    turn.check()?;
    Err(Ending::Error("stream_incomplete: Responses stream ended before response.completed".into()))
}

/// Settle a finished output item: the reasoning item becomes the replay
/// signature, and text/arguments only sent at `done` fill their block.
fn finish_item(turn: &mut Turn<'_>, index: usize, item: &Value) {
    match item["type"].as_str().unwrap_or_default() {
        "reasoning" => {
            let summary: Vec<&str> = item["summary"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect();
            if let Some(Content::Thinking { thinking, thinking_signature }) = turn.msg.content.get_mut(index) {
                *thinking_signature = Some(item.to_string());
                if !thinking.is_empty() || summary.is_empty() {
                    return;
                }
            }
            turn.delta(index, &summary.join("\n\n"));
        }
        "message" => {
            let empty = matches!(turn.msg.content.get(index), Some(Content::Text { text, .. }) if text.is_empty());
            if empty {
                let text: String = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str().or_else(|| part["refusal"].as_str()))
                    .collect();
                turn.delta(index, &text);
            }
        }
        "function_call" => {
            if turn.tool_buffer(index).is_some_and(str::is_empty)
                && let Some(arguments) = item["arguments"].as_str()
            {
                turn.set_tool_arguments(index, super::parse_tool_arguments(arguments));
            }
        }
        _ => {}
    }
}

/// A reply with the hosted `web_search` tool: the message text (which
/// links its sources inline), the `url_citation` annotations as sources,
/// the queries of the `web_search_call` items and how many ran.
fn read_search_stream(body: impl Read, abort: &AbortSignal) -> Result<(SearchAnswer, u64), String> {
    let mut answer = SearchAnswer::default();
    let mut searches = 0;
    for event in SseReader::new(body) {
        if abort.is_aborted() {
            return Err("aborted".into());
        }
        let event = event.map_err(|error| format!("network error: {error}"))?;
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else { continue };
        let kind = data["type"].as_str().unwrap_or(event.name()).to_owned();
        match kind.as_str() {
            "response.output_item.done" => {
                let item = &data["item"];
                match item["type"].as_str().unwrap_or_default() {
                    "web_search_call" => {
                        searches += 1;
                        let action = &item["action"];
                        let queries = action["query"]
                            .as_str()
                            .into_iter()
                            .chain(action["queries"].as_array().into_iter().flatten().filter_map(Value::as_str));
                        for query in queries {
                            if !answer.queries.iter().any(|known| known == query) {
                                answer.queries.push(query.to_owned());
                            }
                        }
                    }
                    "message" => {
                        for part in item["content"].as_array().into_iter().flatten() {
                            answer.text.push_str(part["text"].as_str().or_else(|| part["refusal"].as_str()).unwrap_or_default());
                            for note in part["annotations"].as_array().into_iter().flatten().filter(|note| note["type"] == "url_citation") {
                                if let Some(url) = note["url"].as_str().filter(|url| !url.is_empty()) {
                                    answer.source(url, note["title"].as_str().unwrap_or_default());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            "response.completed" | "response.incomplete" | "response.done" | "response.failed" => {
                let response = &data["response"];
                let usage = &response["usage"];
                let prompt = usage["input_tokens"].as_u64().unwrap_or_default();
                let cached = usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or_default().min(prompt);
                answer.usage.input = prompt - cached;
                answer.usage.cache_read = cached;
                answer.usage.output = usage["output_tokens"].as_u64().unwrap_or_default();
                let status = response["status"].as_str().unwrap_or(if kind == "response.failed" { "failed" } else { "completed" });
                if matches!(status, "failed" | "cancelled") {
                    return Err(response_error(response, status));
                }
                answer.text = answer.text.trim().to_owned();
                if answer.text.is_empty() {
                    return Err(format!("OpenAI returned no answer ({status})"));
                }
                return Ok((answer, searches));
            }
            "error" => return Err(format!("OpenAI stream error: {}", http::error_body_detail(&event.data))),
            _ => {}
        }
    }
    Err("stream_incomplete: Responses stream ended before response.completed".into())
}

fn response_error(response: &Value, status: &str) -> String {
    let error = &response["error"];
    let code = error["code"].as_str().or_else(|| error["type"].as_str());
    let message = error["message"].as_str();
    match (code, message) {
        (Some(code), Some(message)) => format!("OpenAI response {status}: {code}: {message}"),
        (None, Some(message)) => format!("OpenAI response {status}: {message}"),
        (Some(code), None) => format!("OpenAI response {status}: {code}"),
        (None, None) => format!("OpenAI response {status}"),
    }
}

/// `input_tokens` includes cached tokens; `input` here does not.
fn apply_usage(turn: &mut Turn<'_>, usage: &Value) {
    if !usage.is_object() {
        return;
    }
    let prompt = usage["input_tokens"].as_u64().unwrap_or_default();
    let cached = usage["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or_default().min(prompt);
    let target = &mut turn.msg.usage;
    target.input = prompt - cached;
    target.cache_read = cached;
    target.output = usage["output_tokens"].as_u64().unwrap_or_default();
    target.reasoning = usage["output_tokens_details"]["reasoning_tokens"].as_u64().filter(|tokens| *tokens > 0);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{AssistantMessage, ThinkingMode, ThinkingSpec, ToolResultMessage, ToolSpec, Usage};

    fn gpt(base_url: &str, api: Api, provider: &str) -> Model {
        let mut model = model(api, provider, "gpt-5.5", base_url);
        model.thinking = Some(ThinkingSpec {
            mode: ThinkingMode::Effort,
            efforts: vec![Effort::Low, Effort::Medium, Effort::High, Effort::XHigh],
            budgets: None,
        });
        model
    }

    fn read_tool() -> ToolSpec {
        ToolSpec { name: "read".into(), description: "Read".into(), parameters: json!({ "type": "object" }), strict: false }
    }

    const PARALLEL_SSE: &str = r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","status":"in_progress"}}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}

event: response.reasoning_summary_part.added
data: {"type":"response.reasoning_summary_part.added","item_id":"rs_1","output_index":0,"summary_index":0,"part":{"type":"summary_text","text":""}}

event: response.reasoning_summary_text.delta
data: {"type":"response.reasoning_summary_text.delta","item_id":"rs_1","output_index":0,"summary_index":0,"delta":"Look at both."}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","encrypted_content":"gAAAA","summary":[{"type":"summary_text","text":"Look at both."}]}}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":1,"item":{"id":"msg_1","type":"message","role":"assistant","content":[]}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","item_id":"msg_1","output_index":1,"content_index":0,"delta":"Checking."}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":1,"item":{"id":"msg_1","type":"message","content":[{"type":"output_text","text":"Checking."}]}}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":2,"item":{"id":"fc_1","type":"function_call","call_id":"call_A","name":"read","arguments":""}}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":3,"item":{"id":"fc_2","type":"function_call","call_id":"call_B","name":"read","arguments":""}}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_2","output_index":3,"delta":"{\"path\":\"b\"}"}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":2,"delta":"{\"path\":\"a\"}"}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":2,"item":{"id":"fc_1","type":"function_call","call_id":"call_A","name":"read","arguments":"{\"path\":\"a\"}"}}

event: response.output_item.done
data: {"type":"response.output_item.done","output_index":3,"item":{"id":"fc_2","type":"function_call","call_id":"call_B","name":"read","arguments":"{\"path\":\"b\"}"}}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":1200,"input_tokens_details":{"cached_tokens":1000},"output_tokens":90,"output_tokens_details":{"reasoning_tokens":40},"total_tokens":1290}}}

"#;

    #[test]
    fn streams_reasoning_text_and_parallel_calls() {
        let (base, requests) = serve(vec![sse(PARALLEL_SSE)]);
        let model = gpt(&base, Api::OpenAiResponses, "openai");
        let ctx = Context {
            system: vec!["sys".into(), "<project-context>x</project-context>".into()],
            messages: vec![user("go")],
            tools: vec![read_tool()],
        };
        let opts =
            StreamOptions { effort: Some(Effort::High), session_id: Some("s-1".into()), temperature: Some(0.2), ..Default::default() };
        let (events, message) = collect(&ResponsesProvider::openai(), &model, &ctx, &opts, &api_key("sk"));
        assert_eq!(message.stop_reason, StopReason::ToolUse);
        assert_eq!(message.response_id.as_deref(), Some("resp_1"));
        let Content::Thinking { thinking, thinking_signature } = &message.content[0] else { panic!() };
        assert_eq!(thinking, "Look at both.");
        assert_eq!(reasoning_item(thinking_signature.as_deref()).unwrap()["encrypted_content"], "gAAAA");
        assert_eq!(text_of(&events), "Checking.");
        let Content::ToolCall { id, arguments, .. } = &message.content[2] else { panic!() };
        assert_eq!((id.as_str(), arguments), ("call_A|fc_1", &json!({ "path": "a" })));
        let Content::ToolCall { id, arguments, .. } = &message.content[3] else { panic!() };
        assert_eq!((id.as_str(), arguments), ("call_B|fc_2", &json!({ "path": "b" })));
        assert_eq!(
            (message.usage.input, message.usage.cache_read, message.usage.output, message.usage.reasoning),
            (200, 1000, 90, Some(40))
        );

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/responses");
        assert_eq!(request.header("authorization"), Some("Bearer sk"));
        let body = request.body;
        assert_eq!(body["instructions"], "sys\n\n<project-context>x</project-context>");
        assert_eq!(body["reasoning"], json!({ "effort": "high", "summary": "auto" }));
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["store"], false);
        assert_eq!(body["prompt_cache_key"], "s-1");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["tools"][0]["name"], "read");
    }

    #[test]
    fn replays_reasoning_items_and_composite_call_ids() {
        let model = gpt("", Api::OpenAiResponses, "openai");
        let item = json!({ "id": "rs_9", "type": "reasoning", "encrypted_content": "enc", "summary": [] });
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "t".into(), thinking_signature: Some(item.to_string()) },
                Content::Text { text: "hi".into(), text_signature: Some(json!({ "v": 1, "id": "msg_9" }).to_string()) },
                Content::ToolCall {
                    id: "call_A|fc_9".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "a" }),
                    thought_signature: None,
                },
            ],
            api: Api::OpenAiResponses,
            provider: "openai".into(),
            model: "gpt-5.5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_A|fc_9".into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: "file".into(), text_signature: None }],
            is_error: false,
            timestamp: 2,
        });
        let messages = prepare_messages(&model, &[user("go"), assistant, result]);
        let input = convert_input(&model, &messages, false);
        assert_eq!(input[1], item);
        assert_eq!(input[2]["id"], "msg_9");
        assert_eq!(
            input[3],
            json!({ "type": "function_call", "id": "fc_9", "call_id": "call_A", "name": "read", "arguments": "{\"path\":\"a\"}" })
        );
        assert_eq!(input[4], json!({ "type": "function_call_output", "call_id": "call_A", "output": "file" }));
    }

    #[test]
    fn codex_strips_sampling_params_and_sends_account_headers() {
        let sse_body = r#"data: {"type":"response.output_item.added","output_index":0,"item":{"id":"msg_1","type":"message"}}

data: {"type":"response.output_text.delta","output_index":0,"delta":"Partial answer"}

data: {"type":"response.incomplete","response":{"id":"resp_2","status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"usage":{"input_tokens":10,"output_tokens":5}}}

"#;
        let (base, requests) = serve(vec![sse(sse_body)]);
        let model = gpt(&base, Api::OpenAiCodexResponses, "openai-codex");
        let claims = json!({ JWT_AUTH_CLAIM: { "chatgpt_account_id": "acct-from-jwt", "chatgpt_data_residency": "eu" } });
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        let token = format!("header.{payload}.sig");
        let auth = ResolvedAuth {
            kind: AuthKind::OAuth,
            token: token.clone(),
            account_id: Some("acct-1".into()),
            credential_id: Some(2),
            ..Default::default()
        };
        let orphan = Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: "call x|fc_1".into(),
                name: "read".into(),
                arguments: json!({}),
                thought_signature: None,
            }],
            api: Api::OpenAiCodexResponses,
            provider: "openai-codex".into(),
            model: "gpt-5.5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::Aborted,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let ctx = Context {
            system: vec!["base instructions".into(), "project rules".into()],
            messages: vec![user("first"), orphan, user("go on")],
            tools: vec![read_tool()],
        };
        let opts = StreamOptions {
            effort: Some(Effort::Medium),
            temperature: Some(0.5),
            max_tokens: Some(1000),
            session_id: Some("sess".into()),
            ..Default::default()
        };
        let (events, message) = collect(&ResponsesProvider::codex(), &model, &ctx, &opts, &auth);
        assert_eq!(message.stop_reason, StopReason::Length);
        assert_eq!(text_of(&events), "Partial answer");

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/codex/responses");
        assert_eq!(request.header("chatgpt-account-id"), Some("acct-1"));
        assert_eq!(request.header("originator"), Some("codex_cli_rs"));
        assert_eq!(request.header("x-openai-internal-codex-residency"), Some("eu"));
        assert_eq!(request.header("authorization").map(str::to_owned), Some(format!("Bearer {token}")));
        assert_eq!(request.header("session_id"), Some("sess"));
        assert!(request.header("x-codex-turn-metadata").unwrap().contains("\"request_kind\":\"turn\""));
        let body = request.body;
        for stripped in ["temperature", "max_output_tokens", "top_p"] {
            assert!(body.get(stripped).is_none(), "{stripped}");
        }
        assert_eq!(body["instructions"], "base instructions");
        assert_eq!(body["store"], false);
        assert_eq!(body["reasoning"]["effort"], "medium");
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[0]["content"][0]["text"], "project rules");
        // The aborted call got prepare_messages' synthetic result, with a sanitized id and no item id.
        let call = input.iter().find(|item| item["type"] == "function_call").unwrap();
        let call_id = call["call_id"].as_str().unwrap();
        assert!(call_id.starts_with("call_x_") && call_id.len() <= 64, "{call_id}");
        assert!(call.get("id").is_none());
        let output = input.iter().find(|item| item["type"] == "function_call_output").unwrap();
        assert_eq!(output["call_id"], call_id);
        assert_eq!(body["client_metadata"]["session_id"], "sess");
    }

    #[test]
    fn codex_pair_repair_and_call_id_sanitizing() {
        let repaired = repair_tool_pairs(vec![
            json!({ "type": "function_call_output", "call_id": "ghost", "output": "late" }),
            json!({ "type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}" }),
        ]);
        assert_eq!(repaired[0]["content"], "[Previous tool result; call_id=ghost]: late");
        assert_eq!(repaired[2], json!({ "type": "function_call_output", "call_id": "c1", "output": CODEX_INTERRUPTED_TOOL_OUTPUT }));
        assert_eq!(sanitize_codex_call_id("call_ok-1"), "call_ok-1");
        let long = sanitize_codex_call_id(&"y".repeat(100));
        assert!(long.len() <= 64 && long.starts_with("yyy"));
    }

    #[test]
    fn effort_rejection_steps_down_and_failures_carry_codes() {
        let ok = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
        let (base, requests) = serve(vec![
            (400, "application/json", br#"{"error":{"message":"Unsupported value: 'xhigh' is not supported with this model for reasoning.effort","type":"invalid_request_error","param":"reasoning.effort"}}"#.to_vec()),
            sse(ok),
        ]);
        let model = gpt(&base, Api::OpenAiResponses, "openai");
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let opts = StreamOptions { effort: Some(Effort::XHigh), ..Default::default() };
        let (_, message) = collect(&ResponsesProvider::openai(), &model, &ctx, &opts, &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Stop);
        assert_eq!(requests.recv().unwrap().body["reasoning"]["effort"], "xhigh");
        assert_eq!(requests.recv().unwrap().body["reasoning"]["effort"], "high");

        let failed = "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
        let (base, _requests) = serve(vec![sse(failed)]);
        let (_, message) = collect(
            &ResponsesProvider::openai(),
            &gpt(&base, Api::OpenAiResponses, "openai"),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        let error = message.error_message.unwrap();
        assert_eq!(error, "OpenAI response failed: server_error: boom");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Retryable);

        let (base, _requests) = serve(vec![(401, "application/json", br#"{"error":{"message":"Incorrect API key provided"}}"#.to_vec())]);
        let (_, message) = collect(
            &ResponsesProvider::openai(),
            &gpt(&base, Api::OpenAiResponses, "openai"),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Auth);
    }

    #[test]
    fn web_search_sends_the_hosted_tool_and_lists_cited_urls() {
        let reply = concat!(
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"web_search_call\",\"status\":\"completed\",\"action\":{\"type\":\"search\",\"query\":\"rust latest\"}}}\n\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":1,\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Rust 1.99.1 ([blog](https://blog.rust-lang.org/)).\",\"annotations\":[{\"type\":\"url_citation\",\"start_index\":12,\"end_index\":50,\"url\":\"https://blog.rust-lang.org/\",\"title\":\"Rust Blog\"}]}]}}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5000,\"input_tokens_details\":{\"cached_tokens\":1000},\"output_tokens\":80}}}\n\n",
        );
        let (base, requests) = serve(vec![sse(reply)]);
        let mut model = gpt(&base, Api::OpenAiResponses, "openai");
        model.thinking.as_mut().unwrap().efforts.insert(0, Effort::Minimal);
        let provider = ResponsesProvider::openai();
        assert!(!provider.supports_web_search(&model));
        assert!(provider.supports_web_search(&gpt("", Api::OpenAiResponses, "openai")));
        assert!(ResponsesProvider::codex().supports_web_search(&gpt("", Api::OpenAiCodexResponses, "openai-codex")));
        let answer = provider.web_search(&model, "rust latest", &StreamOptions::default(), &api_key("k")).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.body["tools"], json!([{ "type": "web_search" }]));
        assert_eq!(sent.body["reasoning"]["effort"], "low", "minimal can't search");
        assert_eq!(answer.text, "Rust 1.99.1 ([blog](https://blog.rust-lang.org/)).");
        assert_eq!(answer.queries, ["rust latest"]);
        assert_eq!(answer.sources[0].title, "Rust Blog");
        assert_eq!((answer.usage.input, answer.usage.cache_read, answer.usage.output), (4000, 1000, 80));
        // 4000 at $3/M, 1000 cached at $0.3/M, 80 out at $15/M, one search at $0.01.
        assert!((answer.usage.cost.total - (0.012 + 0.0003 + 0.0012 + 0.01)).abs() < 1e-9, "{}", answer.usage.cost.total);
    }

    #[test]
    fn incomplete_response_with_partial_tool_call_reports_length() {
        let truncated = concat!(
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"bash\",\"arguments\":\"\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"delta\":\"{\\\"command\\\":\\\"cat << 'PY' > out.py\\nhello\"}\n\n",
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_cut\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":20,\"output_tokens\":10}}}\n\n",
        );
        let (base, _requests) = serve(vec![sse(truncated)]);
        let model = gpt(&base, Api::OpenAiResponses, "openai");
        let ctx = Context { system: vec![], messages: vec![user("write it")], tools: vec![read_tool()] };
        let (_, message) = collect(&ResponsesProvider::openai(), &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Length);
        assert!(
            matches!(&message.content[0], Content::ToolCall { name, arguments: Value::String(raw), .. } if name == "bash" && raw.contains("cat << 'PY'"))
        );
    }
}
