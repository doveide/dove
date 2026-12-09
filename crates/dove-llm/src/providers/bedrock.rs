//! Amazon Bedrock Converse (`bedrock-converse-stream`):
//! `POST /model/<id>/converse-stream`, answered as an AWS event stream.
//!
//! A Bedrock API key (the credential's token: `AWS_BEARER_TOKEN_BEDROCK`
//! or a saved key) goes as a bearer token; otherwise the request is SigV4
//! signed (service `bedrock`) with the AWS credential chain
//! ([`aws::resolve_credentials`]); `AWS_BEDROCK_SKIP_AUTH` signs with
//! dummy keys for gateways that need none. The region: an ARN model's own,
//! else the ambient one (`AWS_REGION`, `AWS_DEFAULT_REGION`, the profile's)
//! when it can serve a cross-region inference profile's geo (`us.`, `eu.`,
//! `apac.`, `au.`, `jp.`, `us-gov.`), else that geo's default, else
//! `us-east-1`. AWS's own regional host follows the region; any other base
//! URL (a VPC endpoint, a gateway) is used as configured.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn, demote_thinking, eventstream, normalize_tool_id, prepare_messages, resolve_effort,
    thinking_budget,
};
use crate::{
    auth::hooks::aws::{self, AwsCredentials, SignRequest},
    http::{self, Failure},
    types::{
        Api, AuthKind, CacheRetention, Content, Context, Effort, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions,
        ThinkingMode, ToolResultMessage,
    },
};

/// Thinking budgets per effort.
const THINKING_BUDGETS: [u32; 6] = [1024, 2048, 8192, 16384, 32768, 32768];
/// Output room kept above a thinking budget.
const MIN_OUTPUT_TOKENS: u32 = 1024;
const NO_TOOLS_SENTINEL: &str = "__no_tools__";
const USER_AGENT: &str = concat!("dove/", env!("CARGO_PKG_VERSION"));
const TOOL_ID_MAX: usize = 64;
/// Headers SigV4 writes itself; a caller's copy would be signed but not sent.
const SIGNER_OWNED: &[&str] = &["host", "x-amz-date", "x-amz-content-sha256", "x-amz-security-token"];
const RESERVED: &[&str] = &["content-type", "accept", "authorization", "content-length"];

/// Credentials for a profile and region (the chain, or a fake in tests).
pub type CredentialSource = fn(Option<&str>, &str) -> anyhow::Result<AwsCredentials>;

pub struct BedrockProvider {
    credentials: CredentialSource,
}

impl Default for BedrockProvider {
    fn default() -> Self {
        Self { credentials: aws::resolve_credentials }
    }
}

impl Provider for BedrockProvider {
    fn api(&self) -> Api {
        Api::BedrockConverseStream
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
            let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
            let region = resolve_region(&model.id, &env);
            let (base, url, path) = request_url(model, &region);
            let body = build_body(model, ctx, opts);
            let sentinel = body.sentinel;
            let bytes = serde_json::to_vec(&body.value).unwrap_or_default();
            let mut headers: Vec<(String, String)> = Vec::new();
            for (name, value) in &model.headers {
                let lower = name.to_ascii_lowercase();
                if !SIGNER_OWNED.contains(&lower.as_str()) && !RESERVED.contains(&lower.as_str()) {
                    headers.push((lower, value.clone()));
                }
            }
            if !headers.iter().any(|(name, _)| name == "user-agent") {
                headers.push(("user-agent".into(), USER_AGENT.into()));
            }
            headers.push(("content-type".into(), "application/json".into()));
            headers.push(("accept".into(), "application/vnd.amazon.eventstream".into()));
            let bearer = (auth.kind != AuthKind::None && !auth.token.is_empty()).then_some(auth.token.as_str());
            match bearer {
                Some(token) => headers.push(("authorization".into(), format!("Bearer {token}"))),
                None => {
                    let credentials = if aws::flag(&env, "AWS_BEDROCK_SKIP_AUTH") {
                        AwsCredentials {
                            access_key_id: "dummy-access-key".into(),
                            secret_access_key: "dummy-secret-key".into(),
                            session_token: None,
                            expires_at_ms: None,
                        }
                    } else {
                        (self.credentials)(None, &region).map_err(|error| Ending::Error(format!("HTTP 401: {error:#}")))?
                    };
                    let (host, query) = (base.0.as_str(), base.1.as_str());
                    let signed = aws::sign(&SignRequest {
                        method: "POST",
                        host,
                        path: &path,
                        query,
                        headers: &headers,
                        body: &bytes,
                        region: &region,
                        service: "bedrock",
                        credentials: &credentials,
                        now_ms: super::now_ms(),
                    });
                    headers.extend(signed.into_iter().filter(|(name, _)| name != "host"));
                }
            }
            let response = match http::post(&url, &headers, &bytes, &opts.abort) {
                Ok(response) => response,
                Err(failure) => {
                    if bearer.is_none() && matches!(failure, Failure::Http { status: 401 | 403, .. }) {
                        aws::invalidate(None, &region);
                    }
                    return Err(failure.into());
                }
            };
            read_stream(turn, response.into_reader(), sentinel)
        });
    }
}

// ----- region and URL ---------------------------------------------------------------

/// Default region per cross-region inference-profile geo.
const GEO_DEFAULT_REGION: &[(&str, &str)] = &[
    ("us", "us-east-1"),
    ("us-gov", "us-gov-west-1"),
    ("eu", "eu-west-1"),
    ("apac", "ap-southeast-1"),
    ("au", "ap-southeast-2"),
    ("jp", "ap-northeast-1"),
];

fn arn_region(model_id: &str) -> Option<String> {
    let parts: Vec<&str> = model_id.splitn(6, ':').collect();
    (parts.len() > 3 && parts[0] == "arn" && parts[2] == "bedrock" && !parts[3].is_empty()).then(|| parts[3].to_owned())
}

fn region_serves_geo(region: &str, geo: &str) -> bool {
    match geo {
        "us-gov" => region.starts_with("us-gov-"),
        "us" => region.starts_with("us-") && !region.starts_with("us-gov-"),
        "eu" => region.starts_with("eu-"),
        "apac" => region.starts_with("ap-"),
        "au" => region == "ap-southeast-2" || region == "ap-southeast-4",
        "jp" => region == "ap-northeast-1" || region == "ap-northeast-3",
        _ => false,
    }
}

/// The region a request for `model_id` goes to.
pub(crate) fn resolve_region(model_id: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    if let Some(region) = arn_region(model_id) {
        return region;
    }
    let ambient = aws::ambient_region(env, None);
    let geo =
        model_id.split_once('.').map(|(prefix, _)| prefix).and_then(|prefix| GEO_DEFAULT_REGION.iter().find(|(geo, _)| *geo == prefix));
    match geo {
        Some((geo, default)) => ambient.filter(|region| region_serves_geo(region, geo)).unwrap_or_else(|| (*default).to_owned()),
        None => ambient.unwrap_or_else(|| "us-east-1".to_owned()),
    }
}

fn is_aws_regional_host(host: &str) -> bool {
    host.strip_prefix("bedrock-runtime.")
        .and_then(|rest| rest.strip_suffix(".amazonaws.com"))
        .is_some_and(|region| !region.is_empty() && region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
}

/// `((host, query), url, signed path)`: AWS's regional host follows the
/// region; another base URL is used as configured (path prefix and query
/// kept).
fn request_url(model: &Model, region: &str) -> ((String, String), String, String) {
    let configured = model.base_url.trim();
    let base = if configured.is_empty() { format!("https://bedrock-runtime.{region}.amazonaws.com") } else { configured.to_owned() };
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base.as_str()));
    let (authority, path_query) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    let (prefix, query) = path_query.split_once('?').unwrap_or((path_query, ""));
    let host = if is_aws_regional_host(authority) { format!("bedrock-runtime.{region}.amazonaws.com") } else { authority.to_owned() };
    let model_segment = aws_uri_encode(&model.id);
    let path = format!("{}/model/{model_segment}/converse-stream", prefix.trim_end_matches('/'));
    let url = format!("{scheme}://{host}{path}{}", if query.is_empty() { String::new() } else { format!("?{query}") });
    ((host, query.to_owned()), url, path)
}

/// `encodeURIComponent`: model ids and ARNs keep `.`/`-`, lose `:`/`/`.
fn aws_uri_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

// ----- request ---------------------------------------------------------------

struct Body {
    value: Value,
    /// The `__no_tools__` placeholder tool was added (history has tool
    /// blocks but the request offers none).
    sentinel: bool,
}

fn is_claude(model: &Model) -> bool {
    model.id.contains("anthropic.claude") || model.id.contains("claude")
}

fn build_body(model: &Model, ctx: &Context, opts: &StreamOptions) -> Body {
    let messages = prepare_messages(model, &ctx.messages);
    let mut wire = convert_messages(model, &messages);
    // Explicit cache points on Claude: the last user turn, then the system
    // prompt.
    let caching = is_claude(model) && super::cache_retention(opts) != CacheRetention::None;
    let cache_point = || json!({ "cachePoint": { "type": "default" } });
    if caching
        && let Some(last) = wire.last_mut().filter(|message| message["role"] == "user")
        && let Some(content) = last["content"].as_array_mut()
    {
        content.push(cache_point());
    }
    let mut body = Map::new();
    let has_tool_blocks = wire.iter().any(|message| {
        message["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block.get("toolUse").is_some() || block.get("toolResult").is_some()))
    });
    body.insert("messages".into(), Value::Array(wire));
    let system: Vec<Value> = ctx.system.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(|text| json!({ "text": text })).collect();
    if !system.is_empty() {
        let mut system = system;
        if caching {
            system.push(cache_point());
        }
        body.insert("system".into(), Value::Array(system));
    }
    let mut sentinel = false;
    if !ctx.tools.is_empty() {
        let tools: Vec<Value> = ctx
            .tools
            .iter()
            .map(|tool| {
                let mut spec = json!({ "name": tool.name, "inputSchema": { "json": tool.parameters } });
                if !tool.description.is_empty() {
                    spec["description"] = json!(tool.description);
                }
                json!({ "toolSpec": spec })
            })
            .collect();
        body.insert("toolConfig".into(), json!({ "tools": tools }));
    } else if has_tool_blocks {
        // Bedrock rejects tool history without a tool configuration.
        sentinel = true;
        let placeholder = json!({ "toolSpec": {
            "name": NO_TOOLS_SENTINEL,
            "description": "Placeholder tool; no tools are available in this turn.",
            "inputSchema": { "json": { "type": "object", "properties": {} } }
        }});
        body.insert("toolConfig".into(), json!({ "tools": [placeholder], "toolChoice": { "auto": {} } }));
    }

    let effort = resolve_effort(model, opts.effort);
    let (fields, budget) = thinking_fields(model, effort);
    let mut inference = Map::new();
    if let Some(max) = opts.max_tokens {
        let model_max = if model.max_tokens > 0 { model.max_tokens } else { u32::MAX };
        let max = match budget {
            Some(budget) if max <= budget => budget.saturating_add(MIN_OUTPUT_TOKENS).min(model_max),
            _ => max.min(model_max),
        };
        inference.insert("maxTokens".into(), json!(max));
    }
    if let Some(temperature) = opts.temperature.filter(|_| fields.is_none()) {
        inference.insert("temperature".into(), json!(temperature));
    }
    if !inference.is_empty() {
        body.insert("inferenceConfig".into(), Value::Object(inference));
    }
    if let Some(fields) = fields {
        body.insert("additionalModelRequestFields".into(), fields);
    }
    Body { value: Value::Object(body), sentinel }
}

/// `additionalModelRequestFields` for thinking and the token budget it
/// reserves.
fn thinking_fields(model: &Model, effort: Option<Effort>) -> (Option<Value>, Option<u32>) {
    let (Some(spec), Some(effort)) = (model.thinking.as_ref(), effort) else { return (None, None) };
    match spec.mode {
        ThinkingMode::AnthropicAdaptive => {
            let level = match effort {
                Effort::Minimal | Effort::Low => "low",
                Effort::Medium => "medium",
                Effort::High => "high",
                Effort::XHigh => "xhigh",
                Effort::Max => "max",
            };
            (Some(json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": level } })), None)
        }
        ThinkingMode::Effort => (Some(json!({ "reasoning": { "effort": super::effort_str(effort) } })), None),
        ThinkingMode::Budget | ThinkingMode::GoogleLevel => {
            let budget = thinking_budget(model, effort, &THINKING_BUDGETS);
            (Some(json!({ "thinking": { "type": "enabled", "budget_tokens": budget, "display": "summarized" } })), Some(budget))
        }
    }
}

fn image_block(data: &str, mime_type: &str) -> Option<Value> {
    let format = match mime_type {
        "image/jpeg" | "image/jpg" => "jpeg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    };
    Some(json!({ "image": { "format": format, "source": { "bytes": data } } }))
}

fn tool_id(id: &str) -> String {
    normalize_tool_id(id, TOOL_ID_MAX, "tooluse_")
}

fn tool_result_block(model: &Model, result: &ToolResultMessage, hoisted: &mut Vec<Value>) -> Value {
    let mut content = Vec::new();
    for block in &result.content {
        match block {
            Content::Image { data, mime_type } => match (model.images, image_block(data, mime_type)) {
                // Claude rejects images inside an error result.
                (true, Some(image)) if result.is_error => {
                    content.push(json!({ "text": "(see attached image)" }));
                    hoisted.push(image);
                }
                (true, Some(image)) => content.push(image),
                _ => content.push(json!({ "text": IMAGE_OMITTED })),
            },
            Content::Text { text, .. } => content.push(json!({ "text": text })),
            _ => {}
        }
    }
    if content.is_empty() {
        content.push(json!({ "text": "" }));
    }
    json!({ "toolResult": {
        "toolUseId": tool_id(&result.tool_call_id),
        "content": content,
        "status": if result.is_error { "error" } else { "success" },
    }})
}

fn convert_messages(model: &Model, messages: &[Message]) -> Vec<Value> {
    let mut wire: Vec<Value> = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        match &messages[index] {
            Message::User(user) => {
                let blocks: Vec<Value> = user
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "text": text })),
                        Content::Image { data, mime_type } if model.images => image_block(data, mime_type),
                        Content::Image { .. } => Some(json!({ "text": IMAGE_OMITTED })),
                        _ => None,
                    })
                    .collect();
                if !blocks.is_empty() {
                    wire.push(json!({ "role": "user", "content": blocks }));
                }
            }
            Message::Assistant(assistant) => {
                let mut blocks = Vec::new();
                for block in &assistant.content {
                    match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => blocks.push(json!({ "text": text })),
                        Content::ToolCall { id, name, arguments, .. } => {
                            let input = if arguments.is_object() { arguments.clone() } else { json!({}) };
                            blocks.push(json!({ "toolUse": { "toolUseId": tool_id(id), "name": name, "input": input } }));
                        }
                        Content::Thinking { thinking, thinking_signature } => match thinking_signature.as_deref().filter(|s| !s.is_empty())
                        {
                            // Only a model that streamed a signature can take it back.
                            Some(signature) => blocks
                                .push(json!({ "reasoningContent": { "reasoningText": { "text": thinking, "signature": signature } } })),
                            None if thinking.trim().is_empty() => {}
                            None => blocks.push(json!({ "text": demote_thinking(model, thinking) })),
                        },
                        _ => {}
                    }
                }
                if !blocks.is_empty() {
                    wire.push(json!({ "role": "assistant", "content": blocks }));
                }
            }
            Message::ToolResult(_) => {
                // Consecutive results share one user message, hoisted images last.
                let mut blocks = Vec::new();
                let mut hoisted = Vec::new();
                while let Some(Message::ToolResult(result)) = messages.get(index) {
                    blocks.push(tool_result_block(model, result, &mut hoisted));
                    index += 1;
                }
                blocks.extend(hoisted);
                wire.push(json!({ "role": "user", "content": blocks }));
                continue;
            }
        }
        index += 1;
    }
    wire
}

// ----- response stream ------------------------------------------------------

/// HTTP status of an in-stream exception, by shape name (the bedrock-runtime
/// service model); unknown shapes are 400.
fn exception_status(code: &str) -> u16 {
    match code.trim().to_ascii_lowercase().as_str() {
        "accessdeniedexception" => 403,
        "internalserverexception" => 500,
        "modelerrorexception" | "modelstreamerrorexception" => 424,
        "modelnotreadyexception" | "throttlingexception" => 429,
        "modeltimeoutexception" => 408,
        "resourcenotfoundexception" => 404,
        "serviceunavailableexception" => 503,
        _ => 400,
    }
}

fn read_stream(turn: &mut Turn<'_>, body: impl std::io::Read, sentinel: bool) -> Result<StopReason, Ending> {
    // Bedrock's contentBlockIndex → the turn's content index.
    let mut blocks: HashMap<u64, usize> = HashMap::new();
    let mut skipped: Vec<u64> = Vec::new();
    let mut stop: Option<String> = None;
    for message in eventstream::Reader::new(body) {
        let message = message.map_err(Ending::Error)?;
        let payload: Value =
            if message.payload.is_empty() { json!({}) } else { serde_json::from_slice(&message.payload).unwrap_or(Value::Null) };
        match message.header(":message-type") {
            Some("exception") => {
                let kind = message.header(":exception-type").unwrap_or("Exception");
                let detail = payload["message"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| String::from_utf8_lossy(&message.payload).into_owned());
                return Err(Ending::Error(format!("HTTP {}: {kind}: {detail}", exception_status(kind))));
            }
            Some("error") => {
                let code = message.header(":error-code").unwrap_or("UnknownError");
                let detail = message
                    .header(":error-message")
                    .map(str::to_owned)
                    .unwrap_or_else(|| String::from_utf8_lossy(&message.payload).into_owned());
                return Err(Ending::Error(format!("HTTP {}: {code}: {detail}", exception_status(code))));
            }
            Some("event") => {}
            _ => continue,
        }
        let index = payload["contentBlockIndex"].as_u64();
        match message.header(":event-type").unwrap_or_default() {
            "messageStart" if payload["role"] != "assistant" => {
                return Err(Ending::Error("Unexpected assistant message start but got user message start instead".into()));
            }
            "contentBlockStart" => {
                let tool = &payload["start"]["toolUse"];
                if let (Some(index), Some(name)) = (index, tool["name"].as_str()) {
                    if sentinel && name == NO_TOOLS_SENTINEL {
                        skipped.push(index);
                    } else if let std::collections::hash_map::Entry::Vacant(slot) = blocks.entry(index) {
                        slot.insert(turn.start_tool_call(tool_id(tool["toolUseId"].as_str().unwrap_or_default()), name.to_owned()));
                    }
                }
            }
            "contentBlockDelta" => {
                let Some(index) = index.filter(|index| !skipped.contains(index)) else {
                    turn.check()?;
                    continue;
                };
                let delta = &payload["delta"];
                if let Some(text) = delta["text"].as_str() {
                    let at = *blocks.entry(index).or_insert_with(|| turn.start_text());
                    turn.delta(at, text);
                } else if let Some(input) = delta["toolUse"]["input"].as_str() {
                    if let Some(at) = blocks.get(&index) {
                        turn.tool_delta(*at, input);
                    }
                } else if let Some(reasoning) = delta.get("reasoningContent") {
                    let at = *blocks.entry(index).or_insert_with(|| turn.start_thinking());
                    if let Some(text) = reasoning["text"].as_str() {
                        turn.delta(at, text);
                    }
                    if let Some(signature) = reasoning["signature"].as_str()
                        && let Some(Content::Thinking { thinking_signature, .. }) = turn.msg.content.get_mut(at)
                    {
                        thinking_signature.get_or_insert_with(String::new).push_str(signature);
                    }
                }
            }
            "messageStop" => {
                let reason = payload["stopReason"].as_str().unwrap_or("unknown").to_owned();
                stop = Some(if sentinel && reason == "tool_use" { "end_turn".into() } else { reason });
            }
            "metadata" => {
                let usage = &payload["usage"];
                if usage.is_object() {
                    let count = |key: &str| usage[key].as_u64().unwrap_or_default();
                    let target = &mut turn.msg.usage;
                    target.input = count("inputTokens");
                    target.output = count("outputTokens");
                    target.cache_read = count("cacheReadInputTokens");
                    target.cache_write = count("cacheWriteInputTokens");
                }
            }
            _ => {}
        }
        turn.check()?;
    }
    turn.check()?;
    match stop.as_deref() {
        Some("end_turn" | "stop_sequence") if turn.has_tool_calls() => Ok(StopReason::ToolUse),
        Some("end_turn" | "stop_sequence") => Ok(StopReason::Stop),
        Some("max_tokens" | "model_context_window_exceeded") => Ok(StopReason::Length),
        Some("tool_use") => Ok(StopReason::ToolUse),
        Some("guardrail_intervened") => {
            Err(Ending::Error("Response blocked by Amazon Bedrock guardrail (stop reason: guardrail_intervened).".into()))
        }
        Some("content_filtered") => {
            Err(Ending::Error("Response filtered by Amazon Bedrock content filters (stop reason: content_filtered).".into()))
        }
        Some(other) => Err(Ending::Error(format!("Generation failed with stop reason: {other}"))),
        None => Err(Ending::Error(
            "stream_incomplete: Bedrock stream ended without messageStop (connection dropped or response truncated)".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::{
        auth::hooks::time::rfc3339_ms,
        types::{AssistantMessage, ThinkingSpec, ToolSpec, Usage},
    };

    fn frame(event: &str, payload: Value) -> Vec<u8> {
        eventstream::encode(
            &[(":event-type", event), (":content-type", "application/json"), (":message-type", "event")],
            payload.to_string().as_bytes(),
        )
    }

    /// Recorded Converse stream: reasoning with a signature, text, a tool
    /// call whose input arrives in pieces, stop and usage.
    fn converse_stream() -> Vec<u8> {
        [
            frame("messageStart", json!({ "role": "assistant" })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "text": "Need the file." } } })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 0, "delta": { "reasoningContent": { "signature": "sig-abc" } } })),
            frame("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 1, "delta": { "text": "Reading " } })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 1, "delta": { "text": "it." } })),
            frame("contentBlockStop", json!({ "contentBlockIndex": 1 })),
            frame("contentBlockStart", json!({ "contentBlockIndex": 2, "start": { "toolUse": { "toolUseId": "tooluse_1", "name": "read" } } })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 2, "delta": { "toolUse": { "input": "{\"path\":" } } })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 2, "delta": { "toolUse": { "input": "\"a.rs\"}" } } })),
            frame("contentBlockStop", json!({ "contentBlockIndex": 2 })),
            frame("messageStop", json!({ "stopReason": "tool_use" })),
            frame("metadata", json!({ "usage": { "inputTokens": 120, "outputTokens": 30, "cacheReadInputTokens": 900, "cacheWriteInputTokens": 50 }, "metrics": { "latencyMs": 10 } })),
        ]
        .concat()
    }

    fn claude(base: &str) -> Model {
        let mut model = model(Api::BedrockConverseStream, "amazon-bedrock", "us.anthropic.claude-sonnet-4-5", base);
        model.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Budget, efforts: vec![Effort::Low, Effort::Medium, Effort::High], budgets: None });
        model
    }

    fn fake_credentials(_profile: Option<&str>, _region: &str) -> anyhow::Result<AwsCredentials> {
        Ok(AwsCredentials {
            access_key_id: "AKIDEXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
            session_token: Some("session-token".into()),
            expires_at_ms: None,
        })
    }

    fn read_tool() -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            strict: false,
        }
    }

    #[test]
    fn sigv4_signed_converse_stream_with_reasoning_text_and_tool_call() {
        let (base, requests) = serve(vec![(200, "application/vnd.amazon.eventstream", converse_stream())]);
        let provider = BedrockProvider { credentials: fake_credentials };
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("read a.rs")], tools: vec![read_tool()] };
        let opts = StreamOptions { effort: Some(Effort::Medium), max_tokens: Some(4000), ..Default::default() };
        let (events, message) = collect(&provider, &claude(&base), &ctx, &opts, &ResolvedAuth::default());
        assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
        assert_eq!(message.content[0], Content::Thinking { thinking: "Need the file.".into(), thinking_signature: Some("sig-abc".into()) });
        assert_eq!(text_of(&events), "Reading it.");
        let Content::ToolCall { id, name, arguments, .. } = &message.content[2] else { panic!("{:?}", message.content) };
        assert_eq!((id.as_str(), name.as_str(), arguments), ("tooluse_1", "read", &json!({ "path": "a.rs" })));
        assert_eq!((message.usage.input, message.usage.output, message.usage.cache_read, message.usage.cache_write), (120, 30, 900, 50));

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/model/us.anthropic.claude-sonnet-4-5/converse-stream");
        assert_eq!(request.header("accept"), Some("application/vnd.amazon.eventstream"));
        assert_eq!(request.header("x-amz-security-token"), Some("session-token"));
        let authorization = request.header("authorization").unwrap();
        assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"), "{authorization}");
        assert!(authorization.contains("/us-east-1/bedrock/aws4_request"), "{authorization}");
        assert!(
            authorization.contains("SignedHeaders=accept;content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token"),
            "{authorization}"
        );
        // The signature verifies: re-sign what the server saw.
        let date = request.header("x-amz-date").unwrap();
        let iso = format!("{}-{}-{}T{}:{}:{}Z", &date[0..4], &date[4..6], &date[6..8], &date[9..11], &date[11..13], &date[13..15]);
        let body = serde_json::to_vec(&request.body).unwrap();
        let host = base.trim_start_matches("http://");
        let resigned = aws::sign(&SignRequest {
            method: "POST",
            host,
            path: &request.path,
            query: "",
            headers: &[("content-type".into(), "application/json".into()), ("accept".into(), "application/vnd.amazon.eventstream".into())],
            body: &body,
            region: "us-east-1",
            service: "bedrock",
            credentials: &fake_credentials(None, "").unwrap(),
            now_ms: rfc3339_ms(&iso).unwrap(),
        });
        assert_eq!(resigned.iter().find(|(name, _)| name == "authorization").map(|(_, value)| value.as_str()), Some(authorization));

        let body = &request.body;
        assert_eq!(body["system"], json!([{ "text": "sys" }, { "cachePoint": { "type": "default" } }]));
        assert_eq!(body["messages"][0]["content"], json!([{ "text": "read a.rs" }, { "cachePoint": { "type": "default" } }]));
        assert_eq!(body["toolConfig"]["tools"][0]["toolSpec"]["name"], "read");
        assert_eq!(
            body["additionalModelRequestFields"],
            json!({ "thinking": { "type": "enabled", "budget_tokens": 8192, "display": "summarized" } })
        );
        assert_eq!(body["inferenceConfig"]["maxTokens"], 8192 + 1024, "max tokens above the thinking budget");
    }

    #[test]
    fn bearer_key_replay_parallel_results_and_sentinel() {
        let stream = [
            frame("messageStart", json!({ "role": "assistant" })),
            frame(
                "contentBlockStart",
                json!({ "contentBlockIndex": 0, "start": { "toolUse": { "toolUseId": "x", "name": NO_TOOLS_SENTINEL } } }),
            ),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 0, "delta": { "toolUse": { "input": "{}" } } })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 1, "delta": { "text": "Done." } })),
            frame("messageStop", json!({ "stopReason": "tool_use" })),
        ]
        .concat();
        let (base, requests) = serve(vec![(200, "application/vnd.amazon.eventstream", stream)]);
        let mut model = claude(&base);
        model.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::AnthropicAdaptive, efforts: vec![Effort::Low, Effort::High], budgets: None });
        let call =
            |id: &str| Content::ToolCall { id: id.into(), name: "read".into(), arguments: json!({ "path": id }), thought_signature: None };
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "plan".into(), thinking_signature: Some("sig".into()) },
                call("t1"),
                call("t2|item"),
            ],
            api: Api::BedrockConverseStream,
            provider: "amazon-bedrock".into(),
            model: model.id.clone(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = |id: &str, image: bool, error: bool| {
            let mut content = vec![Content::Text { text: format!("out {id}"), text_signature: None }];
            if image {
                content.push(Content::Image { data: "iVBOR".into(), mime_type: "image/png".into() });
            }
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read".into(),
                content,
                is_error: error,
                timestamp: 2,
            })
        };
        // No tools offered this turn, but the history has tool blocks.
        let ctx = Context {
            system: vec![],
            messages: vec![user("go"), assistant, result("t1", false, false), result("t2|item", true, true)],
            tools: vec![],
        };
        let auth = ResolvedAuth { kind: AuthKind::ApiKey, token: "bedrock-key".into(), ..Default::default() };
        let opts = StreamOptions { effort: Some(Effort::High), cache: CacheRetention::None, temperature: Some(0.5), ..Default::default() };
        let (_, message) = collect(&BedrockProvider { credentials: fake_credentials }, &model, &ctx, &opts, &auth);
        assert_eq!(message.stop_reason, StopReason::Stop, "the sentinel never surfaces as a tool call");
        assert_eq!(message.content, vec![Content::Text { text: "Done.".into(), text_signature: None }]);

        let request = requests.recv().unwrap();
        assert_eq!(request.header("authorization"), Some("Bearer bedrock-key"));
        assert!(request.header("x-amz-date").is_none());
        let body = &request.body;
        assert_eq!(body["toolConfig"]["tools"][0]["toolSpec"]["name"], NO_TOOLS_SENTINEL);
        assert_eq!(
            body["additionalModelRequestFields"],
            json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": "high" } })
        );
        assert!(body["inferenceConfig"].get("temperature").is_none(), "no sampling with thinking");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"][0], json!({ "reasoningContent": { "reasoningText": { "text": "plan", "signature": "sig" } } }));
        assert_eq!(messages[1]["content"][2]["toolUse"]["toolUseId"], "t2", "the call part of a composite id");
        let results = messages[2]["content"].as_array().unwrap();
        assert_eq!(results.len(), 3, "both results in one user turn, then the hoisted image");
        assert_eq!(results[1]["toolResult"]["status"], "error");
        assert_eq!(results[1]["toolResult"]["content"][1], json!({ "text": "(see attached image)" }));
        assert_eq!(results[2]["image"]["format"], "png");
        assert!(body.get("system").is_none());
    }

    #[test]
    fn exceptions_http_errors_and_truncation() {
        let throttled = [
            frame("messageStart", json!({ "role": "assistant" })),
            eventstream::encode(
                &[(":message-type", "exception"), (":exception-type", "throttlingException")],
                br#"{"message":"Too many requests"}"#,
            ),
        ]
        .concat();
        let (base, _r) = serve(vec![(200, "application/vnd.amazon.eventstream", throttled)]);
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let bearer = ResolvedAuth { kind: AuthKind::ApiKey, token: "k".into(), ..Default::default() };
        let (_, message) = collect(&BedrockProvider::default(), &claude(&base), &ctx, &StreamOptions::default(), &bearer);
        let error = message.error_message.unwrap();
        assert_eq!(error, "HTTP 429: throttlingException: Too many requests");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Retryable);

        let (base, _r) = serve(vec![(400, "application/json", br#"{"message":"The provided model identifier is invalid."}"#.to_vec())]);
        let (_, message) = collect(&BedrockProvider::default(), &claude(&base), &ctx, &StreamOptions::default(), &bearer);
        assert!(message.error_message.unwrap().starts_with("HTTP 400"));

        let cut = [
            frame("messageStart", json!({ "role": "assistant" })),
            frame("contentBlockDelta", json!({ "contentBlockIndex": 0, "delta": { "text": "par" } })),
        ]
        .concat();
        let (base, _r) = serve(vec![(200, "application/vnd.amazon.eventstream", cut)]);
        let (_, message) = collect(&BedrockProvider::default(), &claude(&base), &ctx, &StreamOptions::default(), &bearer);
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Retryable);
    }

    #[test]
    fn regions_and_urls() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
        };
        assert_eq!(resolve_region("eu.anthropic.claude-opus-5-5", &env(&[("AWS_REGION", "us-west-2")])), "eu-west-1");
        assert_eq!(resolve_region("eu.anthropic.claude-opus-5-5", &env(&[("AWS_REGION", "eu-central-1")])), "eu-central-1");
        assert_eq!(resolve_region("jp.anthropic.claude", &env(&[("AWS_REGION", "ap-southeast-1")])), "ap-northeast-1");
        assert_eq!(resolve_region("anthropic.claude-v2", &env(&[])), "us-east-1");
        assert_eq!(
            resolve_region("arn:aws:bedrock:ap-south-1:123:inference-profile/x", &env(&[("AWS_REGION", "us-east-1")])),
            "ap-south-1"
        );
        let mut model = claude("https://bedrock-runtime.us-east-1.amazonaws.com");
        model.id = "arn:aws:bedrock:eu-west-3:1:application-inference-profile/abc".into();
        let ((host, _), url, path) = request_url(&model, "eu-west-3");
        assert_eq!(host, "bedrock-runtime.eu-west-3.amazonaws.com");
        assert_eq!(path, "/model/arn%3Aaws%3Abedrock%3Aeu-west-3%3A1%3Aapplication-inference-profile%2Fabc/converse-stream");
        assert!(url.starts_with("https://bedrock-runtime.eu-west-3.amazonaws.com/model/arn%3A"));
        let gateway = claude("https://gw.example.com/aws/bedrock?key=1");
        let ((host, query), url, _) = request_url(&gateway, "us-east-1");
        assert_eq!((host.as_str(), query.as_str()), ("gw.example.com", "key=1"));
        assert_eq!(url, "https://gw.example.com/aws/bedrock/model/us.anthropic.claude-sonnet-4-5/converse-stream?key=1");
    }
}
