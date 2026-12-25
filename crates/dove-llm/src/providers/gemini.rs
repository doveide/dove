//! Google Gemini (`streamGenerateContent?alt=sse`). Slice 1.

use std::{
    collections::HashMap,
    io::Read,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use serde_json::{Value, json};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn, demote_thinking, merge_headers, now_ms, prepare_messages, resolve_effort, result_text,
    same_model, thinking_budget,
};
use crate::{
    http,
    search::{SEARCH_SYSTEM, SearchAnswer, markers},
    sse::SseReader,
    types::{
        Api, AuthKind, Content, Context, Effort, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions, ThinkingMode,
        UserMessage,
    },
};

const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";
/// Thinking budgets per effort.
const THINKING_BUDGETS: [u32; 6] = [1024, 4096, 8192, 16384, 24575, 32768];
const MIN_OUTPUT_TOKENS: u32 = 1024;
/// The public API's bypass for unsigned Gemini 3 function calls.
const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";
/// Retries of the empty-`STOP` failure.
const MAX_EMPTY_RETRIES: u32 = 2;
const EMPTY_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);
const SEARCH_MAX_TOKENS: u32 = 4096;
/// The largest search reply read.
const SEARCH_REPLY_LIMIT: u64 = 4 * 1024 * 1024;

static TOOL_CALL_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct GeminiProvider;

impl Provider for GeminiProvider {
    fn api(&self) -> Api {
        Api::GoogleGenerativeAi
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
            let url = stream_url(model);
            let headers = headers(model, auth);
            let body = serde_json::to_vec(&build_body(model, ctx, opts)).unwrap_or_default();
            let mut empty_retries = 0;
            loop {
                let response = http::post(&url, &headers, &body, &opts.abort).map_err(Ending::from)?;
                let stop = read_stream(turn, response.into_reader())?;
                if stop == StopReason::Stop && !has_meaningful_content(turn) && empty_retries < MAX_EMPTY_RETRIES {
                    empty_retries += 1;
                    turn.msg.content.clear();
                    turn.msg.usage = Default::default();
                    if !http::sleep_abortable(EMPTY_RETRY_BASE_DELAY * 2u32.pow(empty_retries - 1), &opts.abort) {
                        return Err(Ending::Aborted);
                    }
                    continue;
                }
                return Ok(stop);
            }
        });
    }

    /// Grounding with Google Search on the Gemini API, which a free-tier
    /// key gets too (with a daily quota).
    fn supports_web_search(&self, model: &Model) -> bool {
        let base = model.base_url.trim().trim_end_matches('/');
        base.is_empty() || base == DEFAULT_BASE_URL
    }

    /// Google bills grounded requests beyond the free quota of a paid key
    /// on top of the tokens; that fee isn't in the usage.
    fn web_search(&self, model: &Model, query: &str, opts: &StreamOptions, auth: &ResolvedAuth) -> Result<SearchAnswer, String> {
        let question = Message::User(UserMessage {
            content: vec![Content::Text { text: query.trim().to_owned(), text_signature: None }],
            timestamp: now_ms(),
        });
        let ctx = Context { system: vec![SEARCH_SYSTEM.to_owned()], messages: vec![question], tools: Vec::new() };
        let opts = StreamOptions { max_tokens: Some(SEARCH_MAX_TOKENS), abort: opts.abort.clone(), ..StreamOptions::default() };
        let mut body = build_body(model, &ctx, &opts);
        body["tools"] = json!([{ "googleSearch": {} }]);
        let body = serde_json::to_vec(&body).unwrap_or_default();
        let response = http::post(&generate_url(model), &headers(model, auth), &body, &opts.abort).map_err(|failure| failure.message())?;
        let mut raw = String::new();
        response.into_reader().take(SEARCH_REPLY_LIMIT).read_to_string(&mut raw).map_err(|error| format!("network error: {error}"))?;
        let reply: Value = serde_json::from_str(&raw).map_err(|error| format!("Gemini sent an unreadable reply: {error}"))?;
        let mut answer = grounded_answer(&reply)?;
        crate::price(model, &mut answer.usage);
        Ok(answer)
    }
}

fn generate_url(model: &Model) -> String {
    let base = model.base_url.trim().trim_end_matches('/');
    let base = if base.is_empty() { DEFAULT_BASE_URL } else { base };
    let id = model.id.strip_prefix("models/").unwrap_or(&model.id);
    format!("{base}/models/{id}:generateContent")
}

/// A `generateContent` reply grounded in Google Search: its text with the
/// source numbers after each supported segment, the queries and sources
/// from `groundingMetadata`.
fn grounded_answer(reply: &Value) -> Result<SearchAnswer, String> {
    let Some(candidate) = reply["candidates"].get(0) else {
        let reason = reply["promptFeedback"]["blockReason"].as_str().unwrap_or("no candidates");
        return Err(format!("Gemini returned no answer ({reason})"));
    };
    let mut answer = SearchAnswer::default();
    let mut text: String = candidate["content"]["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["thought"] != true)
        .filter_map(|part| part["text"].as_str())
        .collect();
    let grounding = &candidate["groundingMetadata"];
    answer.queries = grounding["webSearchQueries"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let numbers: Vec<Option<usize>> = grounding["groundingChunks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|chunk| {
            let uri = chunk["web"]["uri"].as_str().filter(|uri| !uri.is_empty())?;
            Some(answer.source(uri, chunk["web"]["title"].as_str().unwrap_or_default()))
        })
        .collect();
    // Markers go in from the end, so earlier offsets stay put.
    let mut supports: Vec<(usize, Vec<usize>)> = grounding["groundingSupports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|support| {
            let end = support["segment"]["endIndex"].as_u64()? as usize;
            let cited = support["groundingChunkIndices"]
                .as_array()?
                .iter()
                .filter_map(|index| numbers.get(index.as_u64()? as usize).copied().flatten())
                .collect::<Vec<_>>();
            (!cited.is_empty()).then_some((end, cited))
        })
        .collect();
    supports.sort_by_key(|(end, _)| std::cmp::Reverse(*end));
    for (end, cited) in supports {
        if end <= text.len() && text.is_char_boundary(end) {
            text.insert_str(end, &markers(&cited));
        }
    }
    answer.text = text.trim().to_owned();
    if answer.text.is_empty() {
        let reason = candidate["finishReason"].as_str().unwrap_or("empty reply");
        return Err(format!("Gemini returned no answer ({reason})"));
    }
    let usage = &reply["usageMetadata"];
    let count = |key: &str| usage[key].as_u64().unwrap_or_default();
    let (prompt, cached) = (count("promptTokenCount") + count("toolUsePromptTokenCount"), count("cachedContentTokenCount"));
    answer.usage.input = prompt.saturating_sub(cached);
    answer.usage.cache_read = cached.min(prompt);
    answer.usage.output = count("candidatesTokenCount") + count("thoughtsTokenCount");
    Ok(answer)
}

fn stream_url(model: &Model) -> String {
    let base = model.base_url.trim().trim_end_matches('/');
    let base = if base.is_empty() { DEFAULT_BASE_URL } else { base };
    let id = model.id.strip_prefix("models/").unwrap_or(&model.id);
    format!("{base}/models/{id}:streamGenerateContent?alt=sse")
}

fn headers(model: &Model, auth: &ResolvedAuth) -> Vec<(String, String)> {
    let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
    match auth.kind {
        AuthKind::ApiKey => headers.push(("x-goog-api-key".to_owned(), auth.token.clone())),
        AuthKind::OAuth => headers.push(("authorization".to_owned(), format!("Bearer {}", auth.token))),
        AuthKind::None => {}
    }
    merge_headers(model, headers)
}

fn is_gemini_3(model: &Model) -> bool {
    model.thinking.as_ref().is_some_and(|spec| spec.mode == ThinkingMode::GoogleLevel) || model.id.contains("gemini-3")
}

fn thinking_level(effort: Effort) -> &'static str {
    match effort {
        Effort::Minimal => "MINIMAL",
        Effort::Low => "LOW",
        Effort::Medium => "MEDIUM",
        Effort::High | Effort::XHigh | Effort::Max => "HIGH",
    }
}

// ----- request ---------------------------------------------------------------

/// Host-specific request shaping on top of the Gemini API's.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Shape {
    /// `functionCall`/`functionResponse` parts carry the call `id` (Claude
    /// behind Cloud Code Assist pairs calls and results by it).
    pub part_ids: bool,
    /// Thinking without a signature is dropped instead of replayed (Claude
    /// behind Antigravity rejects unsigned thinking).
    pub drop_unsigned_thinking: bool,
}

pub(super) fn build_body(model: &Model, ctx: &Context, opts: &StreamOptions) -> Value {
    build_body_shaped(model, ctx, opts, Shape::default())
}

pub(super) fn build_body_shaped(model: &Model, ctx: &Context, opts: &StreamOptions, shape: Shape) -> Value {
    let messages = prepare_messages(model, &ctx.messages);
    let mut body = json!({ "contents": convert_messages(model, &messages, shape) });
    let system: Vec<Value> = ctx.system.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(|text| json!({ "text": text })).collect();
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": system });
    }
    if !ctx.tools.is_empty() {
        let declarations: Vec<Value> = ctx
            .tools
            .iter()
            .map(|tool| {
                let mut schema = tool.parameters.clone();
                if let Some(object) = schema.as_object_mut() {
                    object.remove("$schema");
                }
                json!({ "name": tool.name, "description": tool.description, "parametersJsonSchema": schema })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }

    let mut generation = serde_json::Map::new();
    if let Some(temperature) = opts.temperature {
        generation.insert("temperature".into(), json!(temperature));
    }
    let model_max = (model.max_tokens > 0).then_some(model.max_tokens);
    let cap = |requested: u32, headroom: u32| {
        let total = requested.saturating_add(headroom);
        model_max.map_or(total, |max| total.min(max))
    };
    let effort = resolve_effort(model, opts.effort);
    let mode = model.thinking.as_ref().map(|spec| spec.mode);
    let mut max_output = opts.max_tokens;
    let thinking = match (mode, effort) {
        (Some(ThinkingMode::GoogleLevel), Some(effort)) => {
            // Gemini counts thinking against the output cap.
            max_output = opts.max_tokens.map(|max| cap(max, thinking_budget(model, effort, &THINKING_BUDGETS)));
            Some(json!({ "includeThoughts": true, "thinkingLevel": thinking_level(effort) }))
        }
        (Some(_), Some(effort)) => {
            let mut budget = thinking_budget(model, effort, &THINKING_BUDGETS);
            max_output = opts.max_tokens.map(|max| cap(max, budget));
            match max_output {
                Some(max) if max <= budget && max <= MIN_OUTPUT_TOKENS => off_config(model),
                Some(max) => {
                    if max <= budget {
                        budget = max - MIN_OUTPUT_TOKENS;
                    }
                    Some(json!({ "includeThoughts": true, "thinkingBudget": budget }))
                }
                None => Some(json!({ "includeThoughts": true, "thinkingBudget": budget })),
            }
        }
        (Some(_), None) => off_config(model),
        (None, _) => None,
    };
    if let Some(max) = max_output {
        generation.insert("maxOutputTokens".into(), json!(max));
    }
    if let Some(thinking) = thinking {
        generation.insert("thinkingConfig".into(), thinking);
    }
    if !generation.is_empty() {
        body["generationConfig"] = Value::Object(generation);
    }
    body
}

/// Thinking off: a zero budget on 2.x models that can disable it (2.5 Pro
/// cannot); Gemini 3 levels cannot be switched off, so nothing is sent.
fn off_config(model: &Model) -> Option<Value> {
    let spec = model.thinking.as_ref()?;
    (spec.mode == ThinkingMode::Budget && !model.id.contains("-pro")).then(|| json!({ "thinkingBudget": 0 }))
}

/// Base64 (TYPE_BYTES): the only signatures Google accepts back.
fn valid_signature(signature: Option<&str>) -> Option<&str> {
    signature.filter(|sig| {
        !sig.is_empty()
            && sig.len() % 4 == 0
            && sig.trim_end_matches('=').bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    })
}

fn inline_image(data: &str, mime_type: &str) -> Value {
    json!({ "inlineData": { "mimeType": mime_type, "data": data } })
}

fn convert_messages(model: &Model, messages: &[Message], shape: Shape) -> Vec<Value> {
    let mut contents: Vec<Value> = Vec::new();
    // Call order of the latest model turn, by tool-call id.
    let mut call_order: HashMap<String, usize> = HashMap::new();
    let mut call_names: HashMap<String, String> = HashMap::new();
    let mut pending_images: Vec<(usize, Vec<Value>)> = Vec::new();
    // Call ordinals of the parts in the open functionResponse turn (the last
    // content), empty when the last content is anything else.
    let mut response_orders: Vec<usize> = Vec::new();
    let flush_images = |contents: &mut Vec<Value>, pending: &mut Vec<(usize, Vec<Value>)>| {
        if pending.is_empty() {
            return;
        }
        pending.sort_by_key(|(order, _)| *order);
        let mut parts = vec![json!({ "text": "Tool result image:" })];
        for (_, images) in pending.drain(..) {
            parts.extend(images);
        }
        contents.push(json!({ "role": "user", "parts": parts }));
    };
    for message in messages {
        if !matches!(message, Message::ToolResult(_)) {
            flush_images(&mut contents, &mut pending_images);
            response_orders.clear();
        }
        match message {
            Message::User(user) => {
                let parts: Vec<Value> = user
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "text": text })),
                        Content::Image { data, mime_type } if model.images => Some(inline_image(data, mime_type)),
                        Content::Image { .. } => Some(json!({ "text": IMAGE_OMITTED })),
                        _ => None,
                    })
                    .collect();
                if !parts.is_empty() {
                    contents.push(json!({ "role": "user", "parts": parts }));
                }
            }
            Message::Assistant(assistant) => {
                let same = same_model(assistant, model);
                let mut parts = Vec::new();
                call_order.clear();
                for block in &assistant.content {
                    match block {
                        Content::Text { text, text_signature } if !text.trim().is_empty() => {
                            let mut part = json!({ "text": text });
                            if let Some(signature) = valid_signature(text_signature.as_deref()).filter(|_| same) {
                                part["thoughtSignature"] = json!(signature);
                            }
                            parts.push(part);
                        }
                        Content::Thinking { thinking, thinking_signature } => {
                            let signature = valid_signature(thinking_signature.as_deref()).filter(|_| same);
                            if (thinking.trim().is_empty() || shape.drop_unsigned_thinking) && signature.is_none() {
                                continue;
                            }
                            if same {
                                let mut part = json!({ "thought": true, "text": thinking });
                                if let Some(signature) = signature {
                                    part["thoughtSignature"] = json!(signature);
                                }
                                parts.push(part);
                            } else {
                                parts.push(json!({ "text": demote_thinking(model, thinking) }));
                            }
                        }
                        Content::ToolCall { id, name, arguments, thought_signature } => {
                            call_order.insert(id.clone(), call_order.len());
                            call_names.insert(id.clone(), name.clone());
                            let args = if arguments.is_object() { arguments.clone() } else { json!({}) };
                            let mut part = json!({ "functionCall": { "name": name, "args": args } });
                            if shape.part_ids {
                                part["functionCall"]["id"] = json!(id);
                            }
                            let signature = valid_signature(thought_signature.as_deref()).filter(|_| same);
                            match signature {
                                Some(signature) => part["thoughtSignature"] = json!(signature),
                                // Gemini 3 requires a signature on every call it made.
                                None if is_gemini_3(model) => part["thoughtSignature"] = json!(SKIP_THOUGHT_SIGNATURE),
                                None => {}
                            }
                            parts.push(part);
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            Message::ToolResult(result) => {
                let text = result_text(result);
                let images: Vec<Value> = result
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Image { data, mime_type } => Some(inline_image(data, mime_type)),
                        _ => None,
                    })
                    .collect();
                let value = match (text.is_empty(), images.is_empty(), model.images) {
                    (_, false, false) => {
                        [text.as_str(), IMAGE_OMITTED].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("\n")
                    }
                    (true, false, true) => "(see attached image)".to_owned(),
                    _ => text,
                };
                let response = if result.is_error { json!({ "error": value }) } else { json!({ "output": value }) };
                let name = call_names.get(&result.tool_call_id).cloned().unwrap_or_else(|| result.tool_name.clone());
                let mut part = json!({ "functionResponse": { "name": name, "response": response } });
                if shape.part_ids {
                    part["functionResponse"]["id"] = json!(result.tool_call_id);
                }
                let order = call_order.get(&result.tool_call_id).copied().unwrap_or(usize::MAX);
                // Parallel responses share one user turn, in call order.
                match contents.last_mut().filter(|_| !response_orders.is_empty()) {
                    Some(last) => {
                        let at = response_orders.iter().position(|existing| *existing > order).unwrap_or(response_orders.len());
                        response_orders.insert(at, order);
                        if let Some(parts) = last["parts"].as_array_mut() {
                            parts.insert(at, part);
                        }
                    }
                    None => {
                        response_orders.push(order);
                        contents.push(json!({ "role": "user", "parts": [part] }));
                    }
                }
                if model.images && !images.is_empty() {
                    pending_images.push((order, images));
                }
            }
        }
    }
    flush_images(&mut contents, &mut pending_images);
    contents
}

// ----- response stream ------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Open {
    Text(usize),
    Thinking(usize),
}

pub(super) fn has_meaningful_content(turn: &Turn<'_>) -> bool {
    turn.msg.content.iter().any(|block| match block {
        Content::ToolCall { .. } => true,
        Content::Text { text, .. } => !text.trim().is_empty(),
        _ => false,
    })
}

pub(super) fn read_stream(turn: &mut Turn<'_>, body: impl Read) -> Result<StopReason, Ending> {
    read_events(turn, body, Envelope::Bare, &mut None)
}

/// Resumed segments of one long generation at most.
const MAX_CONTINUATIONS: usize = 64;

/// Read a generation Google may split into segments: a segment ending in
/// `CONTINUATION` with a token is resumed by `resume(token)` (the same
/// request plus the token) into the same turn, usage summed across segments.
pub(super) fn read_segments<R: Read>(
    turn: &mut Turn<'_>,
    first: R,
    envelope: Envelope,
    mut resume: impl FnMut(&str) -> Result<R, http::Failure>,
) -> Result<StopReason, Ending> {
    let mut earlier: Option<crate::types::Usage> = None;
    let mut reader = first;
    for _ in 0..=MAX_CONTINUATIONS {
        let mut continuation = None;
        let stop = read_events(turn, reader, envelope, &mut continuation)?;
        if let Some(previous) = &earlier {
            let usage = &mut turn.msg.usage;
            usage.input += previous.input;
            usage.output += previous.output;
            usage.cache_read += previous.cache_read;
            usage.reasoning = match (usage.reasoning, previous.reasoning) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or_default() + b.unwrap_or_default()),
            };
        }
        let Some(token) = continuation else { return Ok(stop) };
        earlier = Some(turn.msg.usage.clone());
        reader = resume(&token).map_err(|failure| Ending::Error(format!("resuming a long generation: {}", failure.message())))?;
    }
    Err(Ending::Error("Google kept splitting the generation into segments".into()))
}

/// Where the `GenerateContentResponse` sits in each SSE event.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Envelope {
    /// The event is the response (Gemini API, Vertex AI).
    Bare,
    /// `{"response": {...}, "traceId": ...}` (Cloud Code Assist).
    CodeAssist,
}

/// Read one streamed segment into `turn`. A `CONTINUATION` finish with a
/// `continuationToken` (a generation Google splits into segments) leaves
/// the token in `continuation` and the finish open; the caller resends the
/// request with it and reads the next segment into the same turn.
pub(super) fn read_events(
    turn: &mut Turn<'_>,
    body: impl Read,
    envelope: Envelope,
    continuation: &mut Option<String>,
) -> Result<StopReason, Ending> {
    let mut open: Option<Open> = None;
    let mut finish: Option<String> = None;
    for event in SseReader::new(body) {
        let event = event.map_err(|error| Ending::Error(format!("network error: {error}")))?;
        let Ok(mut chunk) = serde_json::from_str::<Value>(&event.data) else {
            turn.check()?;
            continue;
        };
        if chunk.get("error").is_some_and(|error| !error.is_null()) {
            let label = if envelope == Envelope::CodeAssist { "Cloud Code Assist" } else { "Google" };
            return Err(Ending::Error(format!("{label} stream error: {}", http::error_body_detail(&event.data))));
        }
        if envelope == Envelope::CodeAssist {
            match chunk.get_mut("response").map(Value::take) {
                Some(response) if response.is_object() => chunk = response,
                _ => {
                    turn.check()?;
                    continue;
                }
            }
            if let Some(id) = chunk["responseId"].as_str() {
                turn.msg.response_id = Some(id.to_owned());
            }
        }
        let candidate = &chunk["candidates"][0];
        if candidate.is_null()
            && let Some(reason) = chunk["promptFeedback"]["blockReason"].as_str()
        {
            let detail = chunk["promptFeedback"]["blockReasonMessage"].as_str().map(|m| format!(": {m}")).unwrap_or_default();
            return Err(Ending::Error(format!("Request blocked by Google ({reason}){detail}")));
        }
        for part in candidate["content"]["parts"].as_array().into_iter().flatten() {
            let signature = part["thoughtSignature"].as_str().filter(|s| !s.is_empty());
            if let Some(call) = part.get("functionCall") {
                open = None;
                let name = call["name"].as_str().unwrap_or_default().to_owned();
                let provided = call["id"].as_str().filter(|id| !id.is_empty());
                let duplicate = provided
                    .is_some_and(|id| turn.msg.content.iter().any(|b| matches!(b, Content::ToolCall { id: known, .. } if known == id)));
                let id = match provided {
                    Some(id) if !duplicate => id.to_owned(),
                    _ => format!(
                        "{}_{}_{}",
                        if name.is_empty() { "tool" } else { &name },
                        now_ms(),
                        TOOL_CALL_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
                    ),
                };
                let index = turn.start_tool_call(id, name);
                turn.set_tool_arguments(index, if call["args"].is_object() { call["args"].clone() } else { json!({}) });
                if let (Some(signature), Some(Content::ToolCall { thought_signature, .. })) = (signature, turn.msg.content.get_mut(index)) {
                    *thought_signature = Some(signature.to_owned());
                }
                continue;
            }
            let Some(text) = part["text"].as_str() else { continue };
            let thought = part["thought"] == true;
            let index = match (open, thought) {
                (Some(Open::Thinking(index)), true) | (Some(Open::Text(index)), false) => index,
                // A signature-only part closes the block it trails.
                (Some(Open::Text(index) | Open::Thinking(index)), _) if text.is_empty() && signature.is_some() => index,
                (_, true) => {
                    let index = turn.start_thinking();
                    open = Some(Open::Thinking(index));
                    index
                }
                (_, false) => {
                    if text.is_empty() && signature.is_none() {
                        continue;
                    }
                    let index = turn.start_text();
                    open = Some(Open::Text(index));
                    index
                }
            };
            turn.delta(index, text);
            if let Some(signature) = signature {
                match turn.msg.content.get_mut(index) {
                    Some(Content::Text { text_signature, .. }) => *text_signature = Some(signature.to_owned()),
                    Some(Content::Thinking { thinking_signature, .. }) => *thinking_signature = Some(signature.to_owned()),
                    _ => {}
                }
            }
        }
        match (candidate["finishReason"].as_str(), candidate["continuationToken"].as_str()) {
            (Some("CONTINUATION"), Some(token)) if !token.is_empty() => *continuation = Some(token.to_owned()),
            (Some(reason), _) => finish = Some(reason.to_owned()),
            (None, _) => {}
        }
        if let Some(usage) = chunk.get("usageMetadata").filter(|usage| usage.is_object()) {
            apply_usage(turn, usage);
        }
        turn.check()?;
    }
    turn.check()?;
    if continuation.is_some() {
        return Ok(StopReason::Stop);
    }
    let Some(reason) = finish else {
        return Err(Ending::Error(
            "stream_incomplete: Google API stream ended without a finish reason (connection dropped or response truncated)".into(),
        ));
    };
    match reason.as_str() {
        "STOP" if turn.has_tool_calls() => Ok(StopReason::ToolUse),
        "STOP" => Ok(StopReason::Stop),
        "MAX_TOKENS" => Ok(StopReason::Length),
        // Safety, recitation, malformed calls and the rest are failures.
        other => Err(Ending::Error(format!("Generation failed with finish reason: {other}"))),
    }
}

/// `input = prompt − cached`, `output = candidates + thoughts`.
pub(super) fn apply_usage(turn: &mut Turn<'_>, usage: &Value) {
    let count = |key: &str| usage[key].as_u64().unwrap_or_default();
    let candidates = count("candidatesTokenCount");
    let thoughts = count("thoughtsTokenCount");
    let total = count("totalTokenCount");
    let prompt = usage["promptTokenCount"].as_u64().unwrap_or_else(|| total.saturating_sub(candidates + thoughts));
    let cached = count("cachedContentTokenCount").min(prompt);
    let target = &mut turn.msg.usage;
    target.input = prompt - cached;
    target.output = candidates + thoughts;
    target.cache_read = cached;
    target.cache_write = 0;
    target.reasoning = (thoughts > 0).then_some(thoughts);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{AssistantMessage, ThinkingSpec, ToolResultMessage, ToolSpec, Usage};

    fn gemini(base: &str, id: &str, mode: ThinkingMode) -> Model {
        let mut model = model(Api::GoogleGenerativeAi, "google", id, base);
        model.thinking = Some(ThinkingSpec { mode, efforts: vec![Effort::Low, Effort::Medium, Effort::High], budgets: None });
        model
    }

    #[test]
    fn streams_thoughts_signatures_parallel_calls_and_usage() {
        let sse_body = concat!(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Plan: read both\",\"thought\":true}]}}]}\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Reading.\"}]}}]}\r\n\r\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}},\"thoughtSignature\":\"c2lnQQ==\"},{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"b\"}}}]},\"finishReason\":\"STOP\"}],",
            "\"usageMetadata\":{\"promptTokenCount\":900,\"cachedContentTokenCount\":600,\"candidatesTokenCount\":40,\"thoughtsTokenCount\":25,\"totalTokenCount\":965}}\r\n\r\n",
        );
        let (base, requests) = serve(vec![sse(sse_body)]);
        let model = gemini(&base, "gemini-3-pro", ThinkingMode::GoogleLevel);
        let ctx = Context {
            system: vec!["sys".into()],
            messages: vec![user("read a and b")],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "Read".into(),
                parameters: json!({ "$schema": "x", "type": "object" }),
                strict: false,
            }],
        };
        let opts = StreamOptions { effort: Some(Effort::Medium), max_tokens: Some(1000), ..Default::default() };
        let (events, message) = collect(&GeminiProvider, &model, &ctx, &opts, &api_key("g-key"));
        assert_eq!(message.stop_reason, StopReason::ToolUse);
        assert_eq!(message.content[0], Content::Thinking { thinking: "Plan: read both".into(), thinking_signature: None });
        assert_eq!(text_of(&events), "Reading.");
        let Content::ToolCall { arguments, thought_signature, name, .. } = &message.content[2] else { panic!() };
        assert_eq!((name.as_str(), arguments, thought_signature.as_deref()), ("read", &json!({ "path": "a" }), Some("c2lnQQ==")));
        let Content::ToolCall { arguments, id, .. } = &message.content[3] else { panic!() };
        assert_eq!(arguments, &json!({ "path": "b" }));
        assert!(id.starts_with("read_"));
        assert_eq!(
            (message.usage.input, message.usage.cache_read, message.usage.output, message.usage.reasoning),
            (300, 600, 65, Some(25))
        );

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/models/gemini-3-pro:streamGenerateContent?alt=sse");
        assert_eq!(request.header("x-goog-api-key"), Some("g-key"));
        let body = request.body;
        assert_eq!(body["systemInstruction"], json!({ "parts": [{ "text": "sys" }] }));
        assert_eq!(body["generationConfig"]["thinkingConfig"], json!({ "includeThoughts": true, "thinkingLevel": "MEDIUM" }));
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 1000 + 8192);
        let declaration = &body["tools"][0]["functionDeclarations"][0];
        assert!(declaration["parametersJsonSchema"].get("$schema").is_none());
    }

    #[test]
    fn parallel_results_share_one_turn_in_call_order_and_unsigned_calls_get_the_sentinel() {
        let model = gemini("", "gemini-3-pro", ThinkingMode::GoogleLevel);
        let call = |id: &str, path: &str, signature: Option<&str>| Content::ToolCall {
            id: id.into(),
            name: "read".into(),
            arguments: json!({ "path": path }),
            thought_signature: signature.map(str::to_owned),
        };
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "think".into(), thinking_signature: Some("dGhpbms=".into()) },
                call("c1", "a", Some("c2ln")),
                call("c2", "b", None),
            ],
            api: Api::GoogleGenerativeAi,
            provider: "google".into(),
            model: "gemini-3-pro".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = |id: &str, text: &str| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read".into(),
                content: vec![Content::Text { text: text.into(), text_signature: None }],
                is_error: false,
                timestamp: 2,
            })
        };
        // Results arrive out of call order.
        let messages = prepare_messages(&model, &[user("go"), assistant, result("c2", "B"), result("c1", "A")]);
        let contents = convert_messages(&model, &messages, Shape::default());
        assert_eq!(contents.len(), 3);
        let model_parts = contents[1]["parts"].as_array().unwrap();
        assert_eq!(model_parts[0], json!({ "thought": true, "text": "think", "thoughtSignature": "dGhpbms=" }));
        assert_eq!(model_parts[1]["thoughtSignature"], "c2ln");
        assert_eq!(model_parts[2]["thoughtSignature"], SKIP_THOUGHT_SIGNATURE);
        let responses = contents[2]["parts"].as_array().unwrap();
        assert_eq!(responses[0], json!({ "functionResponse": { "name": "read", "response": { "output": "A" } } }));
        assert_eq!(responses[1], json!({ "functionResponse": { "name": "read", "response": { "output": "B" } } }));
    }

    #[test]
    fn length_safety_truncation_empty_retry_and_budget_off() {
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let length = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"cut\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n";
        let (base, requests) = serve(vec![sse(length)]);
        let model = gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget);
        let (_, message) = collect(&GeminiProvider, &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Length);
        assert_eq!(requests.recv().unwrap().body["generationConfig"]["thinkingConfig"], json!({ "thinkingBudget": 0 }));

        let safety = "data: {\"candidates\":[{\"finishReason\":\"SAFETY\"}]}\n\n";
        let (base, _requests) = serve(vec![sse(safety)]);
        let (_, message) = collect(
            &GeminiProvider,
            &gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.error_message.as_deref(), Some("Generation failed with finish reason: SAFETY"));

        let dropped = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"par\"}]}}]}\n\n";
        let (base, _requests) = serve(vec![sse(dropped)]);
        let (_, message) = collect(
            &GeminiProvider,
            &gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Retryable);

        let empty = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" \"}]},\"finishReason\":\"STOP\"}]}\n\n";
        let ok = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]},\"finishReason\":\"STOP\"}]}\n\n";
        let (base, _requests) = serve(vec![sse(empty), sse(ok)]);
        let (_, message) = collect(
            &GeminiProvider,
            &gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        assert_eq!(message.content, vec![Content::Text { text: "hello".into(), text_signature: None }]);

        let (base, _requests) = serve(vec![(
            400,
            "application/json",
            br#"{"error":{"code":400,"message":"The input token count (1200000) exceeds the maximum number of tokens allowed (1048576).","status":"INVALID_ARGUMENT"}}"#.to_vec(),
        )]);
        let (_, message) = collect(
            &GeminiProvider,
            &gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget),
            &ctx,
            &StreamOptions::default(),
            &api_key("k"),
        );
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Overflow);
    }

    #[test]
    fn web_search_grounds_in_google_search_and_marks_supported_segments() {
        let reply = json!({
            "candidates": [{
                "content": { "parts": [{ "text": "thinking", "thought": true }, { "text": "Rust 1.99 is out. It ships é." }] },
                "finishReason": "STOP",
                "groundingMetadata": {
                    "webSearchQueries": ["rust latest version"],
                    "groundingChunks": [
                        { "web": { "uri": "https://vertexaisearch.cloud.google.com/grounding-api-redirect/a", "title": "rust-lang.org" } },
                        { "web": { "uri": "https://vertexaisearch.cloud.google.com/grounding-api-redirect/b", "title": "github.com" } }
                    ],
                    "groundingSupports": [
                        { "segment": { "endIndex": 17, "text": "Rust 1.99 is out." }, "groundingChunkIndices": [1, 0] },
                        { "segment": { "startIndex": 18, "endIndex": 30, "text": "It ships é." }, "groundingChunkIndices": [1] }
                    ]
                }
            }],
            "usageMetadata": { "promptTokenCount": 100, "toolUsePromptTokenCount": 900, "candidatesTokenCount": 20, "thoughtsTokenCount": 5 }
        });
        let (base, requests) = serve(vec![(200, "application/json", reply.to_string().into_bytes())]);
        let model = gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget);
        assert!(!GeminiProvider.supports_web_search(&model));
        assert!(GeminiProvider.supports_web_search(&gemini("", "gemini-2.5-flash", ThinkingMode::Budget)));
        let answer = GeminiProvider.web_search(&model, "rust latest version", &StreamOptions::default(), &api_key("k")).unwrap();
        let sent = requests.recv().unwrap();
        assert_eq!(sent.path, "/models/gemini-2.5-flash:generateContent");
        assert_eq!(sent.body["tools"], json!([{ "googleSearch": {} }]));
        assert_eq!(answer.text, "Rust 1.99 is out.[2][1] It ships é.[2]");
        assert_eq!(answer.queries, ["rust latest version"]);
        assert_eq!(answer.sources[0].title, "rust-lang.org");
        assert_eq!((answer.usage.input, answer.usage.output), (1000, 25));
    }

    #[test]
    fn discovered_gemini_4_with_google_level_uses_thinking_level_and_thought_sentinel() {
        let model = gemini("", "gemini-4-future", ThinkingMode::GoogleLevel);
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: json!({ "path": "a.rs" }),
                thought_signature: None,
            }],
            api: Api::GoogleGenerativeAi,
            provider: "google".into(),
            model: "gemini-4-future".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: "ok".into(), text_signature: None }],
            is_error: false,
            timestamp: 2,
        });
        let ctx = Context { system: vec![], messages: vec![user("go"), assistant, result], tools: vec![] };
        let opts = StreamOptions { effort: Some(Effort::Medium), max_tokens: Some(2000), ..StreamOptions::default() };
        let body = build_body(&model, &ctx, &opts);
        assert_eq!(body["generationConfig"]["thinkingConfig"], json!({ "includeThoughts": true, "thinkingLevel": "MEDIUM" }));
        assert_eq!(body["contents"][1]["parts"][0]["thoughtSignature"], SKIP_THOUGHT_SIGNATURE);
    }

    #[test]
    fn max_tokens_with_function_call_reports_length() {
        let cut = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"bash\",\"args\":{\"command\":\"echo cut\"}}}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n";
        let (base, _requests) = serve(vec![sse(cut)]);
        let model = gemini(&base, "gemini-2.5-flash", ThinkingMode::Budget);
        let ctx = Context { system: vec![], messages: vec![user("run")], tools: vec![] };
        let (_, message) = collect(&GeminiProvider, &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Length);
    }
}
