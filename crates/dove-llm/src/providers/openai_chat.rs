//! OpenAI Chat Completions and compatible gateways, driven by [`crate::Compat`].
//! Slice 1.
//!
//! One transport serves OpenAI, OpenRouter, Groq, DeepSeek, xAI, Mistral
//! and the local servers (Ollama, LM Studio, llama.cpp); the compat flags
//! pick the system role, the output-cap field, usage streaming, strict
//! tools, Mistral tool ids and the reasoning dialect.

use std::{collections::HashMap, io::Read, time::Duration};

use serde_json::{Map, Value, json};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn, copilot,
    deepseek_dsml::{DsmlHealing, Healed},
    demote_thinking, effort_str, endpoint, merge_headers, normalize_tool_id, prepare_messages, resolve_effort, result_text, same_model,
};
use crate::{
    http::{self, Failure, FailureKind},
    sse::SseReader,
    types::{
        Api, AuthKind, Content, Context, Effort, ErrorClass, MaxTokensField, Message, Model, ReasoningFormat, ResolvedAuth, StopReason,
        StreamEvent, StreamOptions,
    },
};

const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
/// Reasoning fields hosts stream, first non-empty wins per chunk.
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];
/// Empty-completion retries.
const MAX_EMPTY_RETRIES: u32 = 2;
const EMPTY_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);

pub struct ChatProvider;

impl Provider for ChatProvider {
    fn api(&self) -> Api {
        Api::OpenAiChat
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
        Turn::run_with_cost(model, opts, sink, |turn, reported_cost| {
            let url = endpoint(&model.base_url, OPENAI_BASE_URL, "/chat/completions");
            let headers = headers(model, ctx, auth);
            let mut effort = resolve_effort(model, opts.effort);
            let mut strict = model.compat.strict_tools;
            let mut empty_retries = 0;
            loop {
                let built = std::time::Instant::now();
                let body = build_body(model, ctx, opts, effort, strict);
                let bytes = serde_json::to_vec(&body).unwrap_or_default();
                log::debug!("chat request body built in {} ms ({} bytes)", built.elapsed().as_millis(), bytes.len());
                let response = match copilot::post(model, &url, &headers, &bytes, &opts.abort) {
                    Ok(response) => response,
                    Err(Failure::Http { status: 400 | 422, body, .. }) if effort.is_some() && is_effort_rejection(&body) => {
                        effort = model.thinking.as_ref().and_then(|spec| {
                            let current = effort?;
                            spec.efforts.iter().copied().filter(|candidate| *candidate < current).max()
                        });
                        continue;
                    }
                    Err(Failure::Http { status: 400, body, .. }) if strict && body.to_lowercase().contains("strict") => {
                        strict = false;
                        continue;
                    }
                    Err(failure) => return Err(failure.into()),
                };
                let outcome = match read_stream(turn, response.into_reader(), model, reported_cost) {
                    Ok(outcome) => outcome,
                    Err(Ending::Error(msg))
                        if is_venice(model)
                            && is_deepseek(model)
                            && has_reasoning_only(&turn.msg.content)
                            && is_recoverable_stream_drop(&msg)
                            && let Some(lower) = lower_effort(model, effort) =>
                    {
                        log::warn!(
                            "Venice DeepSeek stream interrupted during reasoning ({msg}); stepping effort down to {lower:?} and retrying"
                        );
                        effort = Some(lower);
                        turn.reset_for_retry(model);
                        *reported_cost = None;
                        continue;
                    }
                    Err(err) => return Err(err),
                };
                // A clean `stop` with nothing in it is the known empty-completion failure: retry.
                if outcome == StopReason::Stop
                    && !turn.has_visible_content()
                    && turn.msg.usage.output <= 1
                    && empty_retries < MAX_EMPTY_RETRIES
                {
                    empty_retries += 1;
                    turn.reset_for_retry(model);
                    *reported_cost = None;
                    if !http::sleep_abortable(EMPTY_RETRY_BASE_DELAY * 2u32.pow(empty_retries - 1), &opts.abort) {
                        return Err(Ending::Aborted);
                    }
                    continue;
                }
                return Ok(outcome);
            }
        });
    }
}

fn is_effort_rejection(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("reasoning_effort") || (lower.contains("reasoning") && lower.contains("effort"))
}

/// True when the assistant has streamed reasoning blocks and has not yet
/// emitted any visible reply text, tool calls, or images.
fn has_reasoning_only(content: &[Content]) -> bool {
    let mut saw_reasoning = false;
    for block in content {
        match block {
            Content::Text { text, .. } if !text.trim().is_empty() => return false,
            Content::ToolCall { .. } | Content::Image { .. } => return false,
            Content::Thinking { thinking, .. } if !thinking.is_empty() => saw_reasoning = true,
            Content::RedactedThinking { data } if !data.is_empty() => saw_reasoning = true,
            Content::Text { .. } | Content::Thinking { .. } | Content::RedactedThinking { .. } => {}
        }
    }
    saw_reasoning
}

/// True when a mid-reasoning stream error looks like a dropped/timed-out/looped
/// stream rather than a deterministic failure (`content_filter`, auth, overflow).
fn is_recoverable_stream_drop(msg: &str) -> bool {
    match http::classify_error(None, msg) {
        ErrorClass::Retryable => true,
        ErrorClass::Auth | ErrorClass::Overflow | ErrorClass::ImageTooLarge { .. } => false,
        ErrorClass::Fatal => matches!(http::failure_kind(msg), FailureKind::Cut | FailureKind::TimedOut(_) | FailureKind::Loop),
    }
}

/// Next lower effort rung on `model`'s ladder, if any.
fn lower_effort(model: &Model, effort: Option<Effort>) -> Option<Effort> {
    let current = effort?;
    let spec = model.thinking.as_ref()?;
    spec.efforts.iter().copied().filter(|candidate| *candidate < current).max()
}

fn headers(model: &Model, ctx: &Context, auth: &ResolvedAuth) -> Vec<(String, String)> {
    let mut headers =
        vec![("content-type".to_owned(), "application/json".to_owned()), ("accept".to_owned(), "text/event-stream".to_owned())];
    // Keyless local servers get no bogus bearer.
    if auth.kind != AuthKind::None && !auth.token.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {}", auth.token)));
    }
    if is_openrouter(model) {
        headers.push(("x-title".to_owned(), "dove".to_owned()));
    }
    if copilot::is_copilot(model) {
        headers.extend(copilot::request_headers(ctx));
    }
    merge_headers(model, headers)
}

fn is_openrouter(model: &Model) -> bool {
    model.compat.reasoning_format == ReasoningFormat::OpenRouter || model.base_url.contains("openrouter.ai")
}

fn is_venice(model: &Model) -> bool {
    model.provider.as_ref() == "venice" || model.base_url.contains("api.venice.ai")
}

fn is_deepseek(model: &Model) -> bool {
    model.id.to_lowercase().contains("deepseek")
}

/// DeepSeek's own API.
fn is_direct_deepseek(model: &Model) -> bool {
    is_deepseek(model) && (model.provider.as_ref() == "deepseek" || model.base_url.contains("api.deepseek.com"))
}

/// DeepSeek's reasoning-content contract (catalog `compat/resolve.ts`:
/// `requiresReasoningContentForToolCalls`, `…ForAllAssistantTurns`, no
/// synthetic placeholder): a DeepSeek-family reasoning model gets each of its
/// own turns' reasoning back verbatim in `reasoning_content`, whatever field
/// it streamed in, and an empty one where none was captured. Without it the
/// model loses the plan it made before a tool call (and DeepSeek V4 rejects
/// the history). `Some(all_turns)`: every assistant turn needs the field
/// (OpenRouter only asks it on tool-call turns).
fn deepseek_replay(model: &Model) -> Option<bool> {
    (is_deepseek(model) && model.thinking.is_some()).then(|| !is_openrouter(model))
}

// ----- request ---------------------------------------------------------------

/// The system message holds only the blocks every project shares
/// ([`Context::shared_system_len`]). The model reads the tools after the
/// system text, so a project's or an agent's own blocks there would end the
/// cached prefix before the tools; they lead the first user message instead,
/// the same in every request of the session.
fn build_body(model: &Model, ctx: &Context, opts: &StreamOptions, effort: Option<Effort>, strict: bool) -> Value {
    let compat = &model.compat;
    let messages = prepare_messages(model, &ctx.messages);
    let mut wire = Vec::new();
    let shared = Context::shared_system_len(&ctx.system);
    let blocks =
        |blocks: &[String]| -> String { blocks.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n") };
    let (mut system, own) = (blocks(&ctx.system[..shared]), blocks(&ctx.system[shared..]));
    let mut converted = convert_messages(model, &messages);
    if !own.is_empty() {
        match converted.iter_mut().find(|message| message["role"] == "user") {
            Some(first) => match &mut first["content"] {
                Value::String(text) => *text = format!("{own}\n\n{text}"),
                Value::Array(parts) => parts.insert(0, json!({ "type": "text", "text": own })),
                _ => {}
            },
            None if system.is_empty() => system = own,
            None => system = format!("{system}\n\n{own}"),
        }
    }
    if !system.is_empty() {
        let role = if compat.developer_role { "developer" } else { "system" };
        wire.push(json!({ "role": role, "content": system }));
    }
    wire.extend(converted);

    let mut body = json!({ "model": model.id.as_ref(), "messages": wire, "stream": true });
    if compat.usage_in_streaming {
        body["stream_options"] = json!({ "include_usage": true });
    }
    if !ctx.tools.is_empty() {
        body["tools"] = Value::Array(
            ctx.tools
                .iter()
                .map(|tool| {
                    let mut function = json!({ "name": tool.name, "description": tool.description, "parameters": tool.parameters });
                    if strict && tool.strict {
                        function["strict"] = json!(true);
                    }
                    json!({ "type": "function", "function": function })
                })
                .collect(),
        );
    }
    let effective_max = opts.max_tokens.or_else(|| {
        // Venice DeepSeek models advertise 131k-262k maxTokens; uncapped reasoning
        // turns can exceed Venice's ~290s SSE proxy timeout. Default uncapped turns
        // to 32,768 tokens without affecting explicit callers or other providers.
        (is_venice(model) && is_deepseek(model) && model.max_tokens > 32_768).then_some(32_768)
    });
    if let Some(max) = effective_max {
        let cap = if model.max_tokens > 0 { max.min(model.max_tokens) } else { max };
        let field = match compat.max_tokens_field {
            MaxTokensField::MaxCompletionTokens => "max_completion_tokens",
            MaxTokensField::MaxTokens => "max_tokens",
        };
        body[field] = json!(cap);
    }
    if model.thinking.is_some() {
        apply_reasoning(&mut body, model, effort);
    }
    if let Some(temperature) = opts.temperature.filter(|_| effort.is_none()) {
        body["temperature"] = json!(temperature);
    }
    if is_venice(model) {
        // Venice injects its own default system prompt unless disabled; dove
        // sends its own prompt and does not want Venice's prepended.
        body["venice_parameters"] = json!({ "include_venice_system_prompt": false });
    }
    body
}

/// The reasoning dialect per [`ReasoningFormat`].
fn apply_reasoning(body: &mut Value, model: &Model, effort: Option<Effort>) {
    let compat = &model.compat;
    // DeepSeek's API switches thinking with `thinking: {type}` (the
    // `zai-thinking-disabled` mode for it): without `disabled` it thinks
    // even when asked not to.
    let format = if is_direct_deepseek(model) { ReasoningFormat::Zai } else { compat.reasoning_format };
    match format {
        ReasoningFormat::OpenAi => {
            if let Some(effort) = effort.filter(|_| compat.reasoning_effort) {
                body["reasoning_effort"] = json!(effort_str(effort));
            }
        }
        ReasoningFormat::OpenRouter => {
            if let Some(effort) = effort {
                body["reasoning"] =
                    if compat.reasoning_effort { json!({ "effort": effort_str(effort) }) } else { json!({ "enabled": true }) };
            }
        }
        ReasoningFormat::Zai => {
            body["thinking"] = json!({ "type": if effort.is_some() { "enabled" } else { "disabled" } });
            if let Some(effort) = effort.filter(|_| compat.reasoning_effort) {
                body["reasoning_effort"] = json!(effort_str(effort));
            }
        }
        ReasoningFormat::Qwen => body["enable_thinking"] = json!(effort.is_some()),
    }
}

fn tool_call_id(model: &Model, id: &str) -> String {
    if model.compat.mistral_tool_ids {
        let mut normalized: String = id.chars().filter(char::is_ascii_alphanumeric).collect();
        if normalized.len() < 9 {
            normalized.push_str(&"ABCDEFGHI"[..9 - normalized.len()]);
        }
        normalized.truncate(9);
        normalized
    } else {
        normalize_tool_id(id, 40, "call_")
    }
}

fn image_part(data: &str, mime_type: &str) -> Value {
    json!({ "type": "image_url", "image_url": { "url": format!("data:{mime_type};base64,{data}") } })
}

fn convert_messages(model: &Model, messages: &[Message]) -> Vec<Value> {
    let mut wire = Vec::new();
    // Images from tool results, sent as a user turn after the tool messages.
    let mut pending_images: Vec<Value> = Vec::new();
    let flush_images = |wire: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            let mut parts = vec![json!({ "type": "text", "text": "Tool result image:" })];
            parts.append(pending);
            wire.push(json!({ "role": "user", "content": parts }));
        }
    };
    for message in messages {
        if !matches!(message, Message::ToolResult(_)) {
            flush_images(&mut wire, &mut pending_images);
        }
        match message {
            Message::User(user) => {
                let has_images = user.content.iter().any(|block| matches!(block, Content::Image { .. }));
                if !has_images {
                    let text: Vec<&str> = user
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            Content::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    let text = text.join("\n");
                    if !text.trim().is_empty() {
                        wire.push(json!({ "role": "user", "content": text }));
                    }
                    continue;
                }
                let parts: Vec<Value> = user
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "type": "text", "text": text })),
                        Content::Image { data, mime_type } if model.images => Some(image_part(data, mime_type)),
                        Content::Image { .. } => Some(json!({ "type": "text", "text": IMAGE_OMITTED })),
                        _ => None,
                    })
                    .collect();
                if !parts.is_empty() {
                    wire.push(json!({ "role": "user", "content": parts }));
                }
            }
            Message::Assistant(assistant) => {
                let same = same_model(assistant, model);
                let replay = deepseek_replay(model);
                let mut text = String::new();
                let mut reasoning: HashMap<&str, String> = HashMap::new();
                // DeepSeek: this model's own reasoning blocks, verbatim.
                let mut own_reasoning: Vec<&str> = Vec::new();
                let mut tool_calls = Vec::new();
                let mut details = Vec::new();
                for block in &assistant.content {
                    match block {
                        Content::Text { text: chunk, .. } => text.push_str(chunk),
                        Content::Thinking { thinking, thinking_signature } if same => {
                            // The field it streamed in replays it, or DeepSeek's `reasoning_content`.
                            if let Some(field) =
                                REASONING_FIELDS.iter().copied().find(|field| thinking_signature.as_deref() == Some(*field))
                            {
                                if replay.is_some() {
                                    own_reasoning.push(thinking);
                                } else {
                                    reasoning.entry(field).or_default().push_str(thinking);
                                }
                            }
                        }
                        Content::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                            if !text.is_empty() {
                                text.push_str("\n\n");
                            }
                            text.push_str(&demote_thinking(model, thinking));
                        }
                        Content::ToolCall { id, name, arguments, thought_signature } => {
                            tool_calls.push(json!({
                                "id": tool_call_id(model, id),
                                "type": "function",
                                "function": { "name": name, "arguments": arguments.to_string() },
                            }));
                            if let Some(detail) = thought_signature
                                .as_deref()
                                .and_then(|sig| serde_json::from_str::<Value>(sig).ok())
                                .filter(Value::is_object)
                            {
                                details.push(detail);
                            }
                        }
                        _ => {}
                    }
                }
                // DeepSeek: the field on every turn that needs it, empty when no reasoning was captured
                // (another model's, or none streamed); never a synthetic placeholder.
                let deepseek_reasoning = replay
                    .filter(|&all_turns| all_turns || !tool_calls.is_empty() || !own_reasoning.is_empty())
                    .map(|_| own_reasoning.join("\n"));
                if text.is_empty() && tool_calls.is_empty() && deepseek_reasoning.is_none() {
                    continue;
                }
                // DeepSeek's API wants content on a tool-call turn.
                if text.is_empty() && !tool_calls.is_empty() && replay.is_some() && is_direct_deepseek(model) {
                    text.push('.');
                }
                let mut item = json!({ "role": "assistant", "content": text });
                if !tool_calls.is_empty() {
                    item["tool_calls"] = Value::Array(tool_calls);
                }
                for (field, value) in reasoning {
                    item[field] = json!(value);
                }
                if let Some(value) = deepseek_reasoning {
                    item["reasoning_content"] = json!(value);
                }
                if !details.is_empty() {
                    item["reasoning_details"] = Value::Array(details);
                }
                wire.push(item);
            }
            Message::ToolResult(result) => {
                let text = result_text(result);
                let images: Vec<Value> = result
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Image { data, mime_type } => Some(image_part(data, mime_type)),
                        _ => None,
                    })
                    .collect();
                let content = match (text.is_empty(), images.is_empty(), model.images) {
                    (_, false, false) if text.is_empty() => IMAGE_OMITTED.to_owned(),
                    (_, false, false) => format!("{text}\n{IMAGE_OMITTED}"),
                    (true, false, true) => "(see attached image)".to_owned(),
                    _ => text,
                };
                wire.push(json!({ "role": "tool", "tool_call_id": tool_call_id(model, &result.tool_call_id), "content": content }));
                if model.images {
                    pending_images.extend(images);
                }
            }
        }
    }
    flush_images(&mut wire, &mut pending_images);
    wire
}

// ----- response stream ------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Open {
    Text(usize),
    Thinking(usize),
}

/// Strips DeepSeek chat-template markers (`<｜end▁of▁sentence｜>`, `<|…|>`)
/// leaked into content, holding back a trailing partial marker.
#[derive(Default)]
struct SpecialTokens {
    held: String,
}

impl SpecialTokens {
    fn push(&mut self, chunk: &str) -> String {
        let mut text = std::mem::take(&mut self.held);
        text.push_str(chunk);
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(start) = rest.find('<') {
            out.push_str(&rest[..start]);
            let candidate = &rest[start..];
            let open = if candidate.starts_with("<｜") {
                Some("｜")
            } else if candidate.starts_with("<|") {
                Some("|")
            } else {
                None
            };
            let Some(delimiter) = open else {
                // A lone `<` at the very end might open a marker.
                if candidate == "<" {
                    self.held = candidate.to_owned();
                    return out;
                }
                out.push('<');
                rest = &candidate[1..];
                continue;
            };
            let body_start = 1 + delimiter.len();
            let closing = format!("{delimiter}>");
            match candidate[body_start..].find(&closing) {
                Some(end) if is_token_name(&candidate[body_start..body_start + end]) => {
                    rest = &candidate[body_start + end + closing.len()..];
                }
                Some(_) => {
                    out.push('<');
                    rest = &candidate[1..];
                }
                None if candidate.len() <= 80 && is_token_name(&candidate[body_start..]) => {
                    self.held = candidate.to_owned();
                    return out;
                }
                None => {
                    out.push('<');
                    rest = &candidate[1..];
                }
            }
        }
        out.push_str(rest);
        out
    }

    fn flush(&mut self) -> String {
        std::mem::take(&mut self.held)
    }
}

fn is_token_name(name: &str) -> bool {
    name.chars().count() <= 64 && name.chars().all(|ch| ch.is_ascii_alphanumeric() || "_.｜|▁".contains(ch))
}

fn read_stream(turn: &mut Turn<'_>, body: impl Read, model: &Model, reported_cost: &mut Option<f64>) -> Result<StopReason, Ending> {
    let mut open: Option<Open> = None;
    // Stream `index` -> content index of the tool call it is filling.
    let mut tools_by_index: HashMap<u64, usize> = HashMap::new();
    let mut finish: Option<(StopReason, Option<String>)> = None;
    let mut saw_usage = false;
    let mut saw_done = false;
    let mut repetition: Option<String> = None;
    let mut tokens = is_deepseek(model).then(SpecialTokens::default);
    // DeepSeek tool calls written as text become calls (`dsml` markup healing).
    let mut healing = is_deepseek(model).then(DsmlHealing::default);
    // A reasoning field streams the reasoning; `<think>` in content is then not lifted.
    let mut reasoning_seen = false;
    for event in SseReader::new(body) {
        let event = event.map_err(|error| Ending::Error(format!("network error: {error}")))?;
        if event.data.trim() == "[DONE]" {
            saw_done = true;
            break;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(&event.data) else {
            turn.check()?;
            continue;
        };
        if chunk.get("error").is_some_and(|error| !error.is_null()) {
            let detail = http::error_body_detail(&event.data);
            return Err(Ending::Error(format!("OpenAI-compatible stream error: {detail}")));
        }
        if let Some(id) = chunk["id"].as_str()
            && turn.msg.response_id.is_none()
        {
            turn.msg.response_id = Some(id.to_owned());
        }
        let choice = &chunk["choices"][0];
        for usage in [&chunk["usage"], &choice["usage"]] {
            if usage.is_object() {
                apply_usage(turn, usage, model, reported_cost);
                saw_usage = true;
            }
        }
        let delta = &choice["delta"];
        if delta.is_object() {
            // Reasoning: the first non-empty field this chunk carries.
            if let Some((field, text)) =
                REASONING_FIELDS.iter().find_map(|field| delta[*field].as_str().filter(|t| !t.is_empty()).map(|t| (*field, t)))
            {
                let index = match open {
                    Some(Open::Thinking(index)) => index,
                    _ => {
                        let index = turn.start_thinking();
                        if let Some(Content::Thinking { thinking_signature, .. }) = turn.msg.content.get_mut(index) {
                            *thinking_signature = Some(field.to_owned());
                        }
                        open = Some(Open::Thinking(index));
                        index
                    }
                };
                turn.delta(index, text);
                reasoning_seen = true;
            }
            let content = content_text(&delta["content"]);
            match healing.as_mut() {
                Some(healing) => {
                    // A chunk that also carries structured calls keeps those as its only calls.
                    let structured = delta["tool_calls"].as_array().is_some_and(|calls| !calls.is_empty());
                    let events = healing.feed(&content, structured);
                    apply_healed(turn, &mut open, &mut tokens, events, reasoning_seen);
                }
                None => push_text(turn, &mut open, &mut tokens, &content),
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for (offset, call) in calls.iter().enumerate() {
                    let stream_index = call["index"].as_u64().unwrap_or(offset as u64);
                    let id = call["id"].as_str().unwrap_or_default();
                    let name = call["function"]["name"].as_str().unwrap_or_default();
                    let existing = tools_by_index.get(&stream_index).copied().filter(|&index| match turn.msg.content.get(index) {
                        // Same call unless a different id opens a new named call (Gemini streams
                        // every parallel call at index 0 with distinct ids).
                        Some(Content::ToolCall { id: known, .. }) => id.is_empty() || known.is_empty() || known == id || name.is_empty(),
                        _ => false,
                    });
                    let index = match existing {
                        Some(index) => index,
                        None => {
                            let index = turn.start_tool_call(id.to_owned(), name.to_owned());
                            tools_by_index.insert(stream_index, index);
                            index
                        }
                    };
                    if let Some(Content::ToolCall { id: known, name: known_name, .. }) = turn.msg.content.get_mut(index) {
                        if known.is_empty() && !id.is_empty() {
                            *known = id.to_owned();
                        }
                        if known_name.is_empty() && !name.is_empty() {
                            *known_name = name.to_owned();
                        }
                    }
                    match &call["function"]["arguments"] {
                        Value::String(fragment) => turn.tool_delta(index, fragment),
                        // MiniMax streams object-shaped arguments: deep-merge them.
                        Value::Object(fragment) => {
                            let mut merged = match turn.msg.content.get(index) {
                                Some(Content::ToolCall { arguments: Value::Object(prior), .. }) => prior.clone(),
                                _ => Map::new(),
                            };
                            merge_objects(&mut merged, fragment);
                            turn.set_tool_arguments(index, Value::Object(merged));
                        }
                        _ => {}
                    }
                }
                open = None;
            }
            if let Some(details) = delta["reasoning_details"].as_array() {
                for detail in details.iter().filter(|detail| detail["type"] == "reasoning.encrypted") {
                    let Some(target) = detail["id"].as_str() else { continue };
                    for block in &mut turn.msg.content {
                        if let Content::ToolCall { id, thought_signature, .. } = block
                            && id == target
                        {
                            *thought_signature = Some(detail.to_string());
                        }
                    }
                }
            }
        }
        // A server-declared repetition stop (vLLM and others): the
        // generation degenerated, so nothing of it is kept. Latched; the rest
        // of the stream is still read for its usage.
        repetition = repetition.or_else(|| repetition_stop(choice));
        if let Some(reason) = choice["finish_reason"].as_str().filter(|reason| !reason.is_empty()) {
            finish = Some(map_finish_reason(reason));
        }
        turn.check()?;
        // Usage trails the finish chunk on most hosts; stop once both are in.
        if finish.is_some() && saw_usage {
            break;
        }
    }
    if let Some(detail) = repetition {
        turn.repetition_stop(&detail);
    }
    turn.check()?;
    if let Some(healing) = healing.as_mut() {
        let events = healing.flush();
        apply_healed(turn, &mut open, &mut tokens, events, reasoning_seen);
    }
    if let Some(tokens) = tokens.as_mut() {
        let rest = tokens.flush();
        if let Some(Open::Text(index)) = open {
            turn.delta(index, &rest);
        }
    }
    let Some((stop, error)) = finish else {
        if saw_done {
            return Err(Ending::Error("stream_incomplete: stream ended with [DONE] before a finish_reason was received".into()));
        }
        return Err(Ending::Error("stream_incomplete: stream closed before a finish_reason was received".into()));
    };
    match (stop, error) {
        (StopReason::Error, error) => Err(Ending::Error(error.unwrap_or_else(|| "Provider returned error finish_reason".into()))),
        // Some hosts report `stop` with tool calls.
        (StopReason::Stop, _) if turn.has_tool_calls() => Ok(StopReason::ToolUse),
        (stop, _) => Ok(stop),
    }
}

/// Visible text, with DeepSeek's chat-template tokens stripped.
fn push_text(turn: &mut Turn<'_>, open: &mut Option<Open>, tokens: &mut Option<SpecialTokens>, content: &str) {
    let content = match tokens.as_mut() {
        Some(tokens) => tokens.push(content),
        None => content.to_owned(),
    };
    if content.is_empty() {
        return;
    }
    let index = match *open {
        Some(Open::Text(index)) => index,
        _ => {
            let index = turn.start_text();
            *open = Some(Open::Text(index));
            index
        }
    };
    turn.delta(index, &content);
}

/// What [`DsmlHealing`] made of DeepSeek's visible text: text, `<think>`
/// reasoning (unless a reasoning field streams it already), and the tool
/// calls it wrote as text, as structured calls.
fn apply_healed(
    turn: &mut Turn<'_>,
    open: &mut Option<Open>,
    tokens: &mut Option<SpecialTokens>,
    events: Vec<Healed>,
    reasoning_seen: bool,
) {
    for event in events {
        match event {
            Healed::Text(text) => push_text(turn, open, tokens, &text),
            Healed::Thinking(_) if reasoning_seen => {}
            Healed::Thinking(thinking) => {
                let index = match *open {
                    Some(Open::Thinking(index)) => index,
                    _ => {
                        let index = turn.start_thinking();
                        *open = Some(Open::Thinking(index));
                        index
                    }
                };
                turn.delta(index, &thinking);
            }
            Healed::ToolCall { id, name, arguments } => {
                let index = turn.start_tool_call(id, name);
                turn.tool_delta(index, &arguments);
                *open = None;
            }
        }
    }
}

/// `delta.content` as a string, or the text of an array of parts.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts.iter().filter_map(|part| part["text"].as_str().or_else(|| part.as_str())).collect(),
        _ => String::new(),
    }
}

fn merge_objects(target: &mut Map<String, Value>, fragment: &Map<String, Value>) {
    for (key, value) in fragment {
        if key == "__proto__" || key == "constructor" || key == "prototype" {
            continue;
        }
        match (target.get_mut(key), value) {
            (Some(Value::Object(prior)), Value::Object(next)) => merge_objects(prior, next),
            (Some(Value::String(prior)), Value::String(next)) => {
                // Cumulative hosts resend the whole string; delta hosts send the tail.
                if !next.starts_with(prior.as_str()) {
                    prior.push_str(next);
                } else {
                    *prior = next.clone();
                }
            }
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

/// `finish_reason: "repetition"` and/or `stop_reason: "repetition_detected"`
/// (which may ride a clean `stop`), as a diagnostic.
fn repetition_stop(choice: &Value) -> Option<String> {
    let names = |value: &Value| value.as_str().is_some_and(|v| matches!(v.to_lowercase().as_str(), "repetition" | "repetition_detected"));
    let (finish, stop) = (&choice["finish_reason"], &choice["stop_reason"]);
    if !names(finish) && !names(stop) {
        return None;
    }
    let parts: Vec<String> = [("finish_reason", finish), ("stop_reason", stop)]
        .into_iter()
        .filter_map(|(key, value)| value.as_str().filter(|v| !v.is_empty()).map(|v| format!("{key}={v}")))
        .collect();
    Some(parts.join(" "))
}

/// A finish reason as a stop reason.
fn map_finish_reason(reason: &str) -> (StopReason, Option<String>) {
    match reason.to_lowercase().as_str() {
        "stop" | "end" => (StopReason::Stop, None),
        "length" | "max_tokens" => (StopReason::Length, None),
        "tool_calls" | "function_call" => (StopReason::ToolUse, None),
        "content_filter" => (StopReason::Error, Some("Provider finish_reason: content_filter".into())),
        "network_error" => (StopReason::Error, Some("Provider finish_reason: network_error".into())),
        "error" => (StopReason::Error, Some("Provider returned error finish_reason".into())),
        other @ ("insufficient_system_resource" | "unknown" | "other" | "unspecified" | "finish_reason_unspecified") => {
            (StopReason::Error, Some(format!("Provider returned error finish_reason: {other}")))
        }
        _ => (StopReason::Error, Some(format!("Provider finish_reason: {reason}"))),
    }
}

/// Chunk usage: `input` excludes cache reads and writes; DeepSeek's hit/miss
/// split counts the misses as plain input. OpenRouter's reported `cost` is
/// authoritative.
fn apply_usage(turn: &mut Turn<'_>, usage: &Value, model: &Model, reported_cost: &mut Option<f64>) {
    let number = |value: &Value| value.as_u64();
    let prompt = number(&usage["prompt_tokens"]).unwrap_or_default();
    let output = number(&usage["completion_tokens"]).unwrap_or_default();
    let hit = number(&usage["prompt_cache_hit_tokens"]);
    let miss = number(&usage["prompt_cache_miss_tokens"]);
    let cached = [number(&usage["cached_tokens"]), hit, number(&usage["prompt_tokens_details"]["cached_tokens"])]
        .into_iter()
        .flatten()
        .find(|tokens| *tokens > 0)
        .unwrap_or_default();
    let write_openrouter = number(&usage["prompt_tokens_details"]["cache_write_tokens"]);
    let deepseek = hit.is_some() && miss.is_some() && write_openrouter.is_none() && miss.unwrap_or_default() > 0;
    let cache_write = if deepseek { 0 } else { write_openrouter.or(miss).unwrap_or_default() };
    let target = &mut turn.msg.usage;
    target.input = prompt.saturating_sub(cached).saturating_sub(cache_write);
    target.output = output;
    target.cache_read = cached;
    target.cache_write = cache_write;
    target.reasoning = number(&usage["completion_tokens_details"]["reasoning_tokens"]).filter(|tokens| *tokens > 0);
    if is_openrouter(model) {
        let mut cost = usage["cost"].as_f64();
        if usage["is_byok"] == true
            && let Some(upstream) = usage["cost_details"]["upstream_inference_cost"].as_f64().filter(|c| c.is_finite() && *c >= 0.0)
        {
            cost = Some(cost.filter(|c| c.is_finite() && *c >= 0.0).unwrap_or_default() + upstream);
        }
        if let Some(cost) = cost.filter(|c| c.is_finite() && *c >= 0.0) {
            *reported_cost = Some(cost);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{AssistantMessage, Compat, ThinkingMode, ThinkingSpec, ToolResultMessage, ToolSpec, Usage};

    fn chat(base: &str, provider: &str, id: &str, compat: Compat) -> Model {
        let mut model = model(Api::OpenAiChat, provider, id, base);
        model.compat = compat;
        model
    }

    fn read_tool() -> ToolSpec {
        ToolSpec { name: "read".into(), description: "Read".into(), parameters: json!({ "type": "object" }), strict: true }
    }

    #[test]
    fn openrouter_reasoning_parallel_tools_and_reported_cost() {
        let sse_body = concat!(
            "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning\":\"Two files.\"}}]}\n\n",
            ": OPENROUTER PROCESSING\n\n",
            "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"On it.\"}}]}\n\n",
            "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"\"}},{\"index\":1,\"id\":\"call_b\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"b\\\"}\"}}]}}]}\n\n",
            "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}],\"reasoning_details\":[{\"type\":\"reasoning.encrypted\",\"id\":\"call_a\",\"data\":\"enc\"}]}}]}\n\n",
            "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"gen-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":50,\"prompt_tokens_details\":{\"cached_tokens\":800,\"cache_write_tokens\":100},\"completion_tokens_details\":{\"reasoning_tokens\":20},\"cost\":0.0123}}\n\n",
            "data: [DONE]\n\n",
        );
        let (base, requests) = serve(vec![sse(sse_body)]);
        let compat = Compat {
            reasoning_format: ReasoningFormat::OpenRouter,
            reasoning_effort: true,
            usage_in_streaming: true,
            ..Default::default()
        };
        let mut model = chat(&base, "openrouter", "anthropic/claude-sonnet-5", compat);
        model.thinking = Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High], budgets: None });
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("go")], tools: vec![read_tool()] };
        let opts = StreamOptions { effort: Some(Effort::High), max_tokens: Some(2000), ..Default::default() };
        let (events, message) = collect(&ChatProvider, &model, &ctx, &opts, &api_key("or-key"));

        assert_eq!(message.stop_reason, StopReason::ToolUse, "stop with tool calls is promoted");
        assert_eq!(message.content[0], Content::Thinking { thinking: "Two files.".into(), thinking_signature: Some("reasoning".into()) });
        assert_eq!(text_of(&events), "On it.");
        let Content::ToolCall { id, arguments, thought_signature, .. } = &message.content[2] else { panic!() };
        assert_eq!((id.as_str(), arguments), ("call_a", &json!({ "path": "a" })));
        assert!(thought_signature.as_deref().unwrap().contains("enc"));
        let Content::ToolCall { id, arguments, .. } = &message.content[3] else { panic!() };
        assert_eq!((id.as_str(), arguments), ("call_b", &json!({ "path": "b" })));
        assert_eq!((message.usage.input, message.usage.cache_read, message.usage.cache_write, message.usage.output), (100, 800, 100, 50));
        assert_eq!(message.usage.reasoning, Some(20));
        assert!((message.usage.cost.total - 0.0123).abs() < 1e-12, "{:?}", message.usage.cost);

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/chat/completions");
        let body = request.body;
        assert_eq!(body["reasoning"], json!({ "effort": "high" }));
        assert_eq!(body["max_completion_tokens"], 2000);
        assert_eq!(body["stream_options"], json!({ "include_usage": true }));
        assert_eq!(body["messages"][0], json!({ "role": "system", "content": "sys" }));
        assert!(body["tools"][0]["function"].get("strict").is_none());
    }

    #[test]
    fn local_server_compat_length_and_keyless_auth() {
        let sse_body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hm\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"Long \"}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":256}}\n\n",
        );
        let (base, requests) = serve(vec![sse(sse_body)]);
        let compat =
            Compat { developer_role: true, max_tokens_field: MaxTokensField::MaxTokens, mistral_tool_ids: true, ..Default::default() };
        let model = chat(&base, "lm-studio", "qwen3", compat);
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "prior".into(), thinking_signature: Some("reasoning_content".into()) },
                Content::ToolCall { id: "call_0123456789abc".into(), name: "read".into(), arguments: json!({}), thought_signature: None },
            ],
            api: Api::OpenAiChat,
            provider: "lm-studio".into(),
            model: "qwen3".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_0123456789abc".into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: "ok".into(), text_signature: None }],
            is_error: false,
            timestamp: 2,
        });
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("go"), assistant, result], tools: vec![] };
        let auth = ResolvedAuth::default();
        let opts = StreamOptions { max_tokens: Some(256), temperature: Some(0.1), ..Default::default() };
        let (events, message) = collect(&ChatProvider, &model, &ctx, &opts, &auth);
        assert_eq!(message.stop_reason, StopReason::Length);
        assert_eq!(text_of(&events), "Long answer");
        assert_eq!(message.usage.output, 256);

        let request = requests.recv().unwrap();
        assert!(request.header("authorization").is_none());
        let body = request.body;
        assert_eq!(body["messages"][0]["role"], "developer");
        assert_eq!(body["max_tokens"], 256);
        assert!(body.get("stream_options").is_none());
        assert_eq!(body["temperature"].as_f64().map(|t| (t * 10.0).round()), Some(1.0));
        let replay = &body["messages"][2];
        assert_eq!(replay["reasoning_content"], "prior");
        assert_eq!(replay["tool_calls"][0]["id"], "call01234");
        assert_eq!(body["messages"][3], json!({ "role": "tool", "tool_call_id": "call01234", "content": "ok" }));
    }

    #[test]
    fn empty_completion_is_retried_and_errors_classify() {
        let empty = "data: {\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":0}}\n\ndata: [DONE]\n\n";
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n";
        let (base, requests) = serve(vec![sse(empty), sse(full)]);
        let model = chat(&base, "groq", "llama", Compat { usage_in_streaming: true, ..Default::default() });
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let (events, message) = collect(&ChatProvider, &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!((message.stop_reason, text_of(&events).as_str()), (StopReason::Stop, "hi"));
        assert!(requests.recv().is_ok() && requests.recv().is_ok());

        // Retried once in-provider, then handed to the loop.
        let limited = br#"{"error":{"message":"Rate limit reached","type":"tokens","code":"rate_limit_exceeded"}}"#;
        let (base, requests) = serve(vec![(429, "application/json", limited.to_vec()), (429, "application/json", limited.to_vec())]);
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let started = std::time::Instant::now();
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "groq", "llama", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        let error = message.error_message.unwrap();
        assert!(error.starts_with("HTTP 429"), "{error}");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Retryable);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(requests.try_iter().count(), 2);

        let filtered = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"content_filter\"}]}\n\n";
        let (base, _requests) = serve(vec![sse(filtered)]);
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "openai", "gpt", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.error_message.as_deref(), Some("Provider finish_reason: content_filter"));

        let truncated = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
        let (base, _requests) = serve(vec![sse(truncated)]);
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "openai", "gpt", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Retryable);

        // `[DONE]` without any `finish_reason` is an incomplete stream (retryable), never a clean stop.
        let done_without_finish = "data: {\"choices\":[{\"delta\":{\"content\":\"partial answer\"}}]}\n\ndata: [DONE]\n\n";
        let (base, _requests) = serve(vec![sse(done_without_finish)]);
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "openai", "gpt", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        let error = message.error_message.as_deref().unwrap();
        assert!(error.starts_with("stream_incomplete:"), "{error}");
        assert_eq!(crate::classify_error(None, error), crate::ErrorClass::Retryable);
        assert_eq!(crate::failure_kind(error), crate::http::FailureKind::Cut);

        // Same when tool calls streamed before `[DONE]` with no `finish_reason`.
        let done_tool_without_finish = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"\"}}]}}]}\n\ndata: [DONE]\n\n";
        let (base, _requests) = serve(vec![sse(done_tool_without_finish)]);
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "openai", "gpt", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Retryable);

        // OpenAI-compatible `finish_reason: "network_error"` classifies as retryable.
        let net_err = "data: {\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"network_error\"}]}\n\ndata: [DONE]\n\n";
        let (base, _requests) = serve(vec![sse(net_err)]);
        let (_, message) =
            collect(&ChatProvider, &chat(&base, "openai", "gpt", Compat::default()), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        let error = message.error_message.as_deref().unwrap();
        assert_eq!(error, "Provider finish_reason: network_error");
        assert_eq!(crate::classify_error(None, error), crate::ErrorClass::Retryable);
    }

    #[test]
    fn deepseek_special_tokens_are_stripped_across_chunks() {
        let mut tokens = SpecialTokens::default();
        let mut out = tokens.push("Hello<｜end▁of");
        out.push_str(&tokens.push("▁sentence｜> world <b>"));
        out.push_str(&tokens.push(" a<|im_end|>"));
        out.push_str(&tokens.flush());
        assert_eq!(out, "Hello world <b> a");
    }

    #[test]
    fn minimax_object_arguments_deep_merge() {
        let mut target = Map::new();
        merge_objects(&mut target, json!({ "path": "a", "opts": { "x": 1 } }).as_object().unwrap());
        merge_objects(&mut target, json!({ "path": "a.rs", "opts": { "y": 2 } }).as_object().unwrap());
        assert_eq!(Value::Object(target), json!({ "path": "a.rs", "opts": { "x": 1, "y": 2 } }));
    }

    fn deepseek_model(base: &str, provider: &str, id: &str) -> Model {
        let compat = Compat {
            max_tokens_field: MaxTokensField::MaxTokens,
            reasoning_format: if provider == "openrouter" { ReasoningFormat::OpenRouter } else { ReasoningFormat::OpenAi },
            reasoning_effort: true,
            usage_in_streaming: true,
            ..Default::default()
        };
        let mut model = chat(base, provider, id, compat);
        model.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High, Effort::Max], budgets: None });
        model
    }

    fn tool_result(id: &str, text: &str) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: text.into(), text_signature: None }],
            is_error: false,
            timestamp: 9,
        })
    }

    /// The serialized `messages` array of a request, without its closing bracket.
    fn messages_prefix(body: &Value) -> String {
        let all = serde_json::to_string(&body["messages"]).unwrap();
        all[..all.len() - 1].to_owned()
    }

    /// A DeepSeek tool loop: each turn's reasoning goes back verbatim in
    /// `reasoning_content` (an empty one on a turn that had none), and every
    /// request's bytes start with the previous request's, so DeepSeek's
    /// prefix cache serves all of it.
    #[test]
    fn deepseek_tool_loop_replays_reasoning_every_turn_with_a_byte_stable_prefix() {
        let turn = |reasoning: Option<&str>, call: Option<(&str, &str)>, text: Option<&str>, hit: u64| {
            let mut body = String::new();
            if let Some(reasoning) = reasoning {
                body += &format!("data: {}\n\n", json!({ "id": "r", "choices": [{ "delta": { "reasoning_content": reasoning } }] }));
            }
            if let Some(text) = text {
                body += &format!("data: {}\n\n", json!({ "id": "r", "choices": [{ "delta": { "content": text } }] }));
            }
            if let Some((id, path)) = call {
                let delta = json!({ "tool_calls": [{ "index": 0, "id": id, "type": "function",
                    "function": { "name": "read", "arguments": json!({ "path": path }).to_string() } }] });
                body += &format!("data: {}\n\n", json!({ "id": "r", "choices": [{ "delta": delta }] }));
            }
            let finish = if call.is_some() { "tool_calls" } else { "stop" };
            let usage = json!({ "prompt_tokens": hit + 100, "completion_tokens": 40, "prompt_cache_hit_tokens": hit,
                "prompt_cache_miss_tokens": 100, "completion_tokens_details": { "reasoning_tokens": 30 } });
            body += &format!("data: {}\n\n", json!({ "id": "r", "choices": [{ "delta": {}, "finish_reason": finish }], "usage": usage }));
            body += "data: [DONE]\n\n";
            (200, "text/event-stream", body.into_bytes())
        };
        let (base, requests) = serve(vec![
            turn(Some("Plan: read a, then b."), Some(("call_00_a", "a")), None, 0),
            turn(Some("a done; now b."), Some(("call_00_b", "b")), None, 1000),
            turn(None, None, Some("Both read."), 1100),
            turn(Some("Again?"), None, Some("Yes."), 1200),
        ]);
        let model = deepseek_model(&base, "deepseek", "deepseek-v4-pro");
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };
        let mut ctx = Context {
            system: vec!["You are dove.".into(), "<agent>cwd</agent>".into()],
            messages: vec![user("read a and b")],
            tools: vec![read_tool()],
        };
        let mut bodies: Vec<(Value, String)> = Vec::new();
        for step in 0..4 {
            let (_, message) = collect(&ChatProvider, &model, &ctx, &opts, &api_key("ds"));
            let request = requests.recv().unwrap();
            bodies.push((request.body, String::from_utf8(request.raw).unwrap()));
            // DeepSeek bills cache hits apart: they are cache reads, the misses plain input.
            assert_eq!((message.usage.cache_read, message.usage.input, message.usage.cache_write), ([0, 1000, 1100, 1200][step], 100, 0));
            let calls: Vec<String> = message
                .content
                .iter()
                .filter_map(|block| match block {
                    Content::ToolCall { id, .. } => Some(id.clone()),
                    _ => None,
                })
                .collect();
            ctx.messages.push(Message::Assistant(message));
            for id in calls {
                ctx.messages.push(tool_result(&id, &format!("contents of {id}")));
            }
            if step == 2 {
                ctx.messages.push(user("once more"));
            }
        }

        for pair in bodies.windows(2) {
            let ((before, before_raw), (after, after_raw)) = (&pair[0], &pair[1]);
            // The serialized history of one request opens the next, byte for byte.
            let prefix = format!("\"messages\":{}", messages_prefix(before));
            assert!(before_raw.contains(&prefix), "the parsed body re-serializes to the bytes sent");
            assert!(after_raw.contains(&prefix), "request history is a byte prefix of the next request's");
            for key in ["tools", "model", "thinking", "reasoning_effort", "stream_options"] {
                assert_eq!(serde_json::to_string(&before[key]).unwrap(), serde_json::to_string(&after[key]).unwrap(), "{key}");
            }
        }
        let first = &bodies[0].0;
        assert_eq!(first["thinking"], json!({ "type": "enabled" }));
        assert_eq!(first["reasoning_effort"], "high");
        // The agent's own block leads the first user message: the tools follow the system text.
        assert_eq!(first["messages"][0], json!({ "role": "system", "content": "You are dove." }));
        assert_eq!(first["messages"][1], json!({ "role": "user", "content": "<agent>cwd</agent>\n\nread a and b" }));
        let last = &bodies[3].0["messages"];
        // Tool-call turns: their reasoning, verbatim, and DeepSeek's non-empty content.
        assert_eq!(last[2]["reasoning_content"], "Plan: read a, then b.");
        assert_eq!(last[2]["content"], ".");
        assert_eq!(last[2]["tool_calls"][0]["id"], "call_00_a");
        assert_eq!(last[3], json!({ "role": "tool", "tool_call_id": "call_00_a", "content": "contents of call_00_a" }));
        assert_eq!(last[4]["reasoning_content"], "a done; now b.");
        // An answer that streamed no reasoning still carries the field, empty.
        assert_eq!(last[6], json!({ "role": "assistant", "content": "Both read.", "reasoning_content": "" }));
        assert_eq!(last[7]["content"], "once more");
    }

    /// Two projects' first requests: the system message and the tools (which
    /// the model reads right after it) are the same bytes; the project's and
    /// the agent's blocks go with the first user message.
    #[test]
    fn every_project_shares_the_system_message_and_the_tools() {
        let model = chat("http://chat.invalid", "deepseek", "deepseek-v4-flash", Compat::default());
        let request = |project: &str, cwd: &str| {
            let system = vec![
                "You are dove.".to_owned(),
                "# Finishing\nReply.".to_owned(),
                format!("<project>\n{project}\n</project>"),
                format!("<agent>\nWorking directory: {cwd}\n</agent>"),
            ];
            let ctx = Context { system, messages: vec![user("fix it")], tools: vec![read_tool()] };
            build_body(&model, &ctx, &StreamOptions::default(), None, false)
        };
        let (a, b) = (request("Use tabs.", "C:/runs/1/proj"), request("Use spaces.", "C:/runs/2/other"));
        assert_eq!(a["messages"][0], json!({ "role": "system", "content": "You are dove.\n\n# Finishing\nReply." }));
        assert_eq!(serde_json::to_string(&a["messages"][0]).unwrap(), serde_json::to_string(&b["messages"][0]).unwrap());
        assert_eq!(serde_json::to_string(&a["tools"]).unwrap(), serde_json::to_string(&b["tools"]).unwrap());
        assert_eq!(
            a["messages"][1]["content"],
            "<project>\nUse tabs.\n</project>\n\n<agent>\nWorking directory: C:/runs/1/proj\n</agent>\n\nfix it"
        );
        // A first message that opens with the project's digest: the project's
        // and the agent's blocks, then the digest, then the user's text.
        let digested = Message::User(crate::types::UserMessage {
            content: vec![
                Content::Text { text: "<project-digest>\nsrc/\n</project-digest>".into(), text_signature: None },
                Content::Text { text: "fix it".into(), text_signature: None },
            ],
            timestamp: 1,
        });
        let system = vec!["You are dove.".to_owned(), "<project>\nUse tabs.\n</project>".to_owned()];
        let ctx = Context { system, messages: vec![digested], tools: vec![] };
        let body = build_body(&model, &ctx, &StreamOptions::default(), None, false);
        assert_eq!(body["messages"][1]["content"], "<project>\nUse tabs.\n</project>\n\n<project-digest>\nsrc/\n</project-digest>\nfix it");
        // Nothing project-specific: the whole system goes as the system message.
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("go")], tools: vec![] };
        let body = build_body(&model, &ctx, &StreamOptions::default(), None, false);
        assert_eq!(body["messages"], json!([{ "role": "system", "content": "sys" }, { "role": "user", "content": "go" }]));
    }

    #[test]
    fn deepseek_reasoning_contract_per_host() {
        let foreign = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "Claude's plan".into(), thinking_signature: Some("sig".into()) },
                Content::ToolCall { id: "toolu_1".into(), name: "read".into(), arguments: json!({}), thought_signature: None },
            ],
            api: Api::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let own = |model: &Model, content: Vec<Content>| {
            Message::Assistant(AssistantMessage {
                content,
                api: Api::OpenAiChat,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                response_id: None,
                timestamp: 2,
            })
        };

        // OpenRouter streams `reasoning`; DeepSeek behind it reads `reasoning_content`, on tool-call turns.
        let openrouter = deepseek_model("https://openrouter.ai/api/v1", "openrouter", "deepseek/deepseek-v4-pro");
        let messages = vec![
            user("go"),
            own(
                &openrouter,
                vec![
                    Content::Thinking { thinking: "Read it.".into(), thinking_signature: Some("reasoning".into()) },
                    Content::ToolCall { id: "call_1".into(), name: "read".into(), arguments: json!({}), thought_signature: None },
                ],
            ),
            tool_result("call_1", "ok"),
            own(&openrouter, vec![Content::Text { text: "Done.".into(), text_signature: None }]),
            user("and?"),
            foreign.clone(),
            tool_result("toolu_1", "ok"),
        ];
        let ctx = Context { system: vec![], messages, tools: vec![] };
        let body = build_body(&openrouter, &ctx, &StreamOptions::default(), Some(Effort::High), false);
        let wire = &body["messages"];
        assert_eq!(wire[1]["reasoning_content"], "Read it.");
        assert!(wire[1].get("reasoning").is_none(), "{}", wire[1]);
        assert_eq!(wire[1]["content"], "", "no placeholder content off DeepSeek's own API");
        assert!(wire[3].get("reasoning_content").is_none(), "OpenRouter needs it on tool-call turns only");
        // Another model's thinking is demoted to text; the field is there, empty.
        assert_eq!(wire[5]["reasoning_content"], "");
        assert!(wire[5]["content"].as_str().unwrap().contains("Claude's plan"));
        assert_eq!(body["reasoning"], json!({ "effort": "high" }));
        assert!(body.get("thinking").is_none());

        // DeepSeek's API: thinking off is said, not left to its default.
        let direct = deepseek_model("https://api.deepseek.com", "deepseek", "deepseek-v4-flash");
        let body = build_body(&direct, &ctx, &StreamOptions::default(), None, false);
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        assert!(body.get("reasoning_effort").is_none());
        // Not a DeepSeek reasoning model: nothing changes.
        let mut plain = direct.clone();
        plain.thinking = None;
        let body = build_body(&plain, &ctx, &StreamOptions::default(), None, false);
        assert!(body["messages"][1].get("reasoning_content").is_none());
    }

    #[test]
    fn a_degenerate_reply_is_cut_short_and_dropped() {
        // DeepSeek reasoning stuck on one sentence: the guard stops reading long before the end.
        let sentence = "Wait, I should double-check the config file before editing anything. ";
        let mut body = String::new();
        for _ in 0..400 {
            body += &format!("data: {}\n\n", json!({ "choices": [{ "delta": { "reasoning_content": sentence } }] }));
        }
        body += "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":9000}}\n\ndata: [DONE]\n\n";
        let (base, _requests) = serve(vec![sse(&body)]);
        let model = deepseek_model(&base, "deepseek", "deepseek-v4-flash");
        let ctx = Context { system: vec![], messages: vec![user("fix it")], tools: vec![] };
        let (events, message) = collect(&ChatProvider, &model, &ctx, &StreamOptions::default(), &api_key("ds"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert!(message.content.is_empty(), "the loop is not kept for replay");
        let error = message.error_message.unwrap();
        assert!(error.starts_with(super::super::loop_guard::LOOP_MARKER), "{error}");
        assert!(crate::is_loop_error(&error));
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Retryable);
        let deltas = events.iter().filter(|event| matches!(event, StreamEvent::ThinkingDelta { .. })).count();
        assert!(deltas < 40, "stopped after {deltas} of 400 deltas");
        // Cut short before the usage chunk: what streamed is still counted, marked estimated.
        let streamed: usize = sentence.chars().count() * deltas;
        assert_eq!((message.usage.output, message.usage.estimated), (streamed.div_ceil(4) as u64, true));
        assert!(message.usage.cost.output > 0.0);

        // A server-declared repetition stop: dropped too, its usage kept.
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"?!?!\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\",\"stop_reason\":\"repetition_detected\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":700}}\n\n",
            "data: [DONE]\n\n",
        );
        let (base, _requests) = serve(vec![sse(body)]);
        let model = chat(&base, "litellm", "local-model", Compat { usage_in_streaming: true, ..Default::default() });
        let (_, message) = collect(&ChatProvider, &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert!(message.content.is_empty());
        let error = message.error_message.unwrap();
        assert_eq!(error, "Provider reported a repetition stop: finish_reason=stop stop_reason=repetition_detected");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Retryable);
        assert_eq!(message.usage.output, 700);
    }

    /// DeepSeek wrote its call into `content` as DSML: it arrives as a
    /// structured call (the turn a tool turn), the markup nowhere in the text.
    #[test]
    fn deepseek_tool_calls_written_as_text_become_calls() {
        let envelope = "<｜DSML｜tool_calls>\n<｜DSML｜invoke name=\"read\">\n<｜DSML｜parameter name=\"path\" string=\"true\">src/main.rs</｜DSML｜parameter>\n<｜DSML｜parameter name=\"limit\" string=\"false\">40</｜DSML｜parameter>\n</｜DSML｜invoke>\n</｜DSML｜tool_calls>";
        let mut body = format!("data: {}\n\n", json!({ "choices": [{ "delta": { "reasoning_content": "Read main." } }] }));
        body += &format!("data: {}\n\n", json!({ "choices": [{ "delta": { "content": "Reading it.\n" } }] }));
        // Split mid-tag, as a stream does.
        let cut = envelope.char_indices().nth(37).unwrap().0;
        for piece in [&envelope[..cut], &envelope[cut..]] {
            body += &format!("data: {}\n\n", json!({ "choices": [{ "delta": { "content": piece } }] }));
        }
        body += "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":60}}\n\ndata: [DONE]\n\n";
        let (base, _requests) = serve(vec![sse(&body)]);
        let model = deepseek_model(&base, "deepseek", "deepseek-v4-flash");
        let ctx = Context { system: vec![], messages: vec![user("read main")], tools: vec![read_tool()] };
        let (events, message) = collect(&ChatProvider, &model, &ctx, &StreamOptions::default(), &api_key("ds"));
        assert_eq!(message.stop_reason, StopReason::ToolUse, "stop with a healed call is a tool turn");
        assert_eq!(text_of(&events), "Reading it.\n");
        let calls: Vec<(&str, &Value)> = message
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall { name, arguments, .. } => Some((name.as_str(), arguments)),
                _ => None,
            })
            .collect();
        assert_eq!(calls, [("read", &json!({ "path": "src/main.rs", "limit": 40 }))]);
        assert!(matches!(&message.content[0], Content::Thinking { thinking, .. } if thinking == "Read main."));
    }

    #[test]
    fn venice_requests_disable_venice_injected_system_prompt() {
        let ctx = Context { system: vec!["You are dove.".into()], messages: vec![user("who are you?")], tools: vec![] };
        let venice = chat("https://api.venice.ai/api/v1", "venice", "qwen-3-8-flash", Compat::default());
        let body = build_body(&venice, &ctx, &StreamOptions::default(), None, false);
        assert_eq!(body["venice_parameters"]["include_venice_system_prompt"], json!(false));

        let custom_venice = chat("https://api.venice.ai/api/v1", "custom", "qwen-3-8-flash", Compat::default());
        let custom_body = build_body(&custom_venice, &ctx, &StreamOptions::default(), None, false);
        assert_eq!(custom_body["venice_parameters"]["include_venice_system_prompt"], json!(false));

        let other = chat("https://api.openai.com/v1", "openai", "gpt-5", Compat::default());
        let other_body = build_body(&other, &ctx, &StreamOptions::default(), None, false);
        assert!(other_body.get("venice_parameters").is_none());
    }

    #[test]
    fn venice_deepseek_caps_default_completion_and_leaves_frontier_models_untouched() {
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("plan")], tools: vec![] };
        let mut ds = chat(
            "https://api.venice.ai/api/v1",
            "venice",
            "deepseek-v4-1-flash-1214",
            Compat { max_tokens_field: MaxTokensField::MaxCompletionTokens, reasoning_effort: true, ..Default::default() },
        );
        ds.max_tokens = 262_144;
        ds.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High, Effort::Max], budgets: None });

        let default_body = build_body(&ds, &ctx, &StreamOptions::default(), Some(Effort::High), false);
        assert_eq!(default_body["max_completion_tokens"], json!(32_768), "Venice DeepSeek uncapped turn gets safe 32k cap");
        assert_eq!(default_body["reasoning_effort"], json!("high"), "explicit effort is preserved");

        let explicit = StreamOptions { max_tokens: Some(8192), ..Default::default() };
        let explicit_body = build_body(&ds, &ctx, &explicit, Some(Effort::Low), false);
        assert_eq!(explicit_body["max_completion_tokens"], json!(8192), "explicit max_tokens overrides default cap");

        assert_eq!(lower_effort(&ds, Some(Effort::High)), Some(Effort::Low));
        assert_eq!(lower_effort(&ds, Some(Effort::Max)), Some(Effort::High));
        assert_eq!(lower_effort(&ds, Some(Effort::Low)), None);

        // Frontier OpenAI / OpenRouter models must remain 100% byte-identical.
        let mut gpt = chat(
            "https://api.openai.com/v1",
            "openai",
            "gpt-6.1-sol",
            Compat { max_tokens_field: MaxTokensField::MaxCompletionTokens, ..Default::default() },
        );
        gpt.max_tokens = 128_000;
        let gpt_body = build_body(&gpt, &ctx, &StreamOptions::default(), Some(Effort::High), false);
        assert!(gpt_body.get("max_completion_tokens").is_none(), "frontier models must not be capped by Venice guard");
    }

    #[test]
    fn venice_deepseek_steps_effort_down_on_mid_reasoning_stream_error() {
        let ctx = Context { system: vec![], messages: vec![user("solve")], tools: vec![] };
        // Attempt 1 (High): emits thinking delta then provider stream error (simulating Venice 290s drop).
        let dropped = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Deep thinking...\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"upstream stream timeout\"}}\n\n",
        );
        // Attempt 2 (Low): succeeds cleanly.
        let ok = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Solved.\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n",
        );
        let (base, requests) = serve(vec![sse(dropped), sse(ok)]);
        let mut ds = chat(
            &base,
            "venice",
            "deepseek-v4-1-flash-1214",
            Compat {
                max_tokens_field: MaxTokensField::MaxCompletionTokens,
                usage_in_streaming: true,
                reasoning_effort: true,
                ..Default::default()
            },
        );
        ds.max_tokens = 262_144;
        ds.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High, Effort::Max], budgets: None });
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };
        let (events, msg) = collect(&ChatProvider, &ds, &ctx, &opts, &api_key("v-key"));
        assert_eq!(msg.stop_reason, StopReason::Stop);
        assert_eq!(text_of(&events), "Solved.");
        let r1 = requests.recv().unwrap().body;
        let r2 = requests.recv().unwrap().body;
        assert_eq!(r1["reasoning_effort"], json!("high"));
        assert_eq!(r2["reasoning_effort"], json!("low"));
    }

    #[test]
    fn venice_deepseek_resets_loop_guard_and_response_id_when_stepping_effort_down() {
        let ctx = Context { system: vec![], messages: vec![user("solve")], tools: vec![] };
        let sentence = "Wait, I should double-check the config file before editing anything. ";
        let mut looped = String::new();
        for _ in 0..400 {
            looped += &format!("data: {}\n\n", json!({ "id": "resp-loop", "choices": [{ "delta": { "reasoning_content": sentence } }] }));
        }
        let ok = concat!(
            "data: {\"id\":\"resp-ok\",\"choices\":[{\"delta\":{\"reasoning_content\":\"Concise plan.\"}}]}\n\n",
            "data: {\"id\":\"resp-ok\",\"choices\":[{\"delta\":{\"content\":\"Done.\"}}]}\n\n",
            "data: {\"id\":\"resp-ok\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n",
        );
        let (base, requests) = serve(vec![sse(&looped), sse(ok)]);
        let mut ds = chat(
            &base,
            "venice",
            "deepseek-v4-1-flash-1214",
            Compat {
                max_tokens_field: MaxTokensField::MaxCompletionTokens,
                usage_in_streaming: true,
                reasoning_effort: true,
                ..Default::default()
            },
        );
        ds.max_tokens = 262_144;
        ds.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High, Effort::Max], budgets: None });
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };
        let (events, msg) = collect(&ChatProvider, &ds, &ctx, &opts, &api_key("v-key"));
        assert_eq!(msg.stop_reason, StopReason::Stop, "looped High attempt recovers cleanly on Low: {:?}", msg.error_message);
        assert_eq!(msg.response_id.as_deref(), Some("resp-ok"), "stale response_id from failed attempt is cleared");
        assert_eq!(text_of(&events), "Done.");
        let r1 = requests.recv().unwrap().body;
        let r2 = requests.recv().unwrap().body;
        assert_eq!(r1["reasoning_effort"], json!("high"));
        assert_eq!(r2["reasoning_effort"], json!("low"));
    }

    #[test]
    fn venice_deepseek_does_not_step_effort_down_on_non_recoverable_or_pre_reasoning_errors() {
        let ctx = Context { system: vec![], messages: vec![user("solve")], tools: vec![] };
        let make_model = |base: &str| {
            let mut ds = chat(
                base,
                "venice",
                "deepseek-v4-1-flash-1214",
                Compat {
                    max_tokens_field: MaxTokensField::MaxCompletionTokens,
                    usage_in_streaming: true,
                    reasoning_effort: true,
                    ..Default::default()
                },
            );
            ds.max_tokens = 262_144;
            ds.thinking =
                Some(ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Effort::Low, Effort::High, Effort::Max], budgets: None });
            ds
        };
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };

        // 1. Immediate stream error before any reasoning: do not retry with lower effort.
        let immediate_err = "data: {\"error\":{\"message\":\"upstream stream timeout\"}}\n\n";
        let (base, requests) = serve(vec![sse(immediate_err)]);
        let (_, msg) = collect(&ChatProvider, &make_model(&base), &ctx, &opts, &api_key("v-key"));
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert_eq!(requests.try_iter().count(), 1, "pre-reasoning error must not step effort down");

        // 2. Non-recoverable finish_reason (content_filter) after reasoning: do not retry.
        let filtered = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Thinking...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
        );
        let (base, requests) = serve(vec![sse(filtered)]);
        let (_, msg) = collect(&ChatProvider, &make_model(&base), &ctx, &opts, &api_key("v-key"));
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert_eq!(requests.try_iter().count(), 1, "content_filter must not step effort down");

        // 3. Context overflow stream error after reasoning: do not retry.
        let overflow = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Thinking...\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"context_length_exceeded\"}}\n\n",
        );
        let (base, requests) = serve(vec![sse(overflow)]);
        let (_, msg) = collect(&ChatProvider, &make_model(&base), &ctx, &opts, &api_key("v-key"));
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert_eq!(requests.try_iter().count(), 1, "overflow error must not step effort down");
    }
}
