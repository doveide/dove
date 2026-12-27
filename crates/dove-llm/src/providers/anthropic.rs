//! Anthropic Messages: API key and Claude Pro/Max OAuth shaping, thinking
//! (budget and adaptive), prompt-cache breakpoints. Slice 1.

use std::{io::Read, sync::Mutex};

use serde::Serialize;
use serde_json::{Map, Value, json};

use super::{
    Ending, IMAGE_OMITTED, Provider, Turn, copilot, demote_thinking, endpoint, install_id, merge_headers, normalize_tool_id,
    prepare_messages, resolve_effort, same_model, sha256_hex, thinking_budget, with_auth,
};
use crate::{
    http::{self, Failure},
    search::{SEARCH_SYSTEM, SearchAnswer, markers},
    sse::SseReader,
    types::{
        AbortSignal, Api, AuthKind, CacheRetention, Content, Context, Effort, Message, Model, ResolvedAuth, StopReason, StreamEvent,
        StreamOptions, ThinkingMode, ToolSpec, Usage, UserMessage, VOLATILE_SYSTEM_MARKERS,
    },
};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_API_VERSION: &str = "2023-06-01";
/// Thinking budgets per effort.
const THINKING_BUDGETS: [u32; 6] = [1024, 4096, 8192, 16384, 32768, 32768];
/// Visible output kept free after a thinking budget.
const OUTPUT_FALLBACK_BUFFER: u32 = 4000;
const MIN_THINKING_BUDGET: u32 = 1024;
/// `max_tokens` when the catalog has no ceiling.
const UNKNOWN_MODEL_MAX_OUTPUT_TOKENS: u32 = 64_000;
const MAX_BREAKPOINTS: usize = 4;
/// A stable historical cache checkpoint every 15 conversational user turns.
const DECIMATION_INTERVAL: usize = 15;
/// Tools sent with `strict: true` (`bash` is excluded for property-order
/// issues).
const STRICT_TOOL_ALLOWLIST: [&str; 4] = ["python", "edit", "find", "yield"];
const EMPTY_ERROR_TOOL_RESULT: &str = "Tool failed with no output.";
/// What stands in an error result for a picture moved after it.
const HOISTED_IMAGE: &str = "(see attached image)";

// Claude Code fingerprint (OAuth / subscription credentials).
const CLAUDE_CODE_VERSION: &str = "2.1.321";
const CLAUDE_CODE_SDK_VERSION: &str = "0.128.0";
const CLAUDE_CODE_SYSTEM_INSTRUCTION: &str = "You are Claude Code, Anthropic's official CLI for Claude.";
const CLAUDE_TOOL_PREFIX: &str = "_";
const CLAUDE_BUILTIN_TOOLS: [&str; 4] = ["web_search", "code_execution", "text_editor", "computer"];
const BILLING_HEADER_PREFIX: &str = "x-anthropic-billing-header:";
const CCH_PLACEHOLDER: &str = "cch=00000";
const CCH_SEED: u64 = 0x4d65_9218_e32a_3268;
const CCH_SEARCH_WINDOW: usize = 150;

const BETA_CLAUDE_CODE: &str = "claude-code-20250219";
const BETA_OAUTH: &str = "oauth-2025-04-20";
const BETA_INTERLEAVED_THINKING: &str = "interleaved-thinking-2025-05-14";
const BETA_THINKING_TOKEN_COUNT: &str = "thinking-token-count-2026-05-13";
const BETA_CONTEXT_MANAGEMENT: &str = "context-management-2025-06-27";
const BETA_PROMPT_CACHING_SCOPE: &str = "prompt-caching-scope-2026-01-05";
const BETA_EFFORT: &str = "effort-2025-11-24";
const BETA_FALLBACK_CREDIT: &str = "fallback-credit-2026-06-01";
const BETA_FINE_GRAINED_TOOL_STREAMING: &str = "fine-grained-tool-streaming-2025-05-14";
const BETA_EXTENDED_CACHE_TTL: &str = "extended-cache-ttl-2025-04-11";

/// The web search server tool (GA; the newer `web_search_20260209` needs
/// code execution for its filtering).
const WEB_SEARCH_TOOL: &str = "web_search_20250305";
/// Searches one `web_search` call may run: a query and two refinements.
const SEARCH_MAX_USES: u32 = 3;
const SEARCH_MAX_TOKENS: u32 = 4096;
/// $10 per 1,000 searches, on top of the tokens.
const SEARCH_FEE_USD: f64 = 0.01;

/// A newer Claude Code version adopted from a `claude_code_version_too_old`
/// rejection, for the rest of the process.
static ADOPTED_CLAUDE_CODE_VERSION: Mutex<Option<String>> = Mutex::new(None);

pub struct AnthropicProvider;

impl Provider for AnthropicProvider {
    fn api(&self) -> Api {
        Api::AnthropicMessages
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
            let url = messages_url(&model.base_url);
            let oauth = auth.kind == AuthKind::OAuth;
            let mut shape = Shape { strict_tools: true, thinking_display: true };
            let mut adopted_version = false;
            loop {
                let request = build_request(model, ctx, opts, auth, shape);
                let mut headers = request_headers(model, opts, auth, &request.betas);
                if copilot::is_copilot(model) {
                    headers.extend(copilot::request_headers(ctx));
                }
                let body = request.serialize(oauth);
                match copilot::post(model, &url, &headers, &body, &opts.abort) {
                    Ok(response) => return read_stream(turn, response.into_reader(), oauth),
                    Err(Failure::Http { status: 400, body, .. }) if shape.strict_tools && request.has_strict && mentions_strict(&body) => {
                        log::debug!("anthropic: strict tool schema rejected; retrying without strict");
                        shape.strict_tools = false;
                    }
                    Err(Failure::Http { status: 400, body, .. })
                        if shape.thinking_display && request.has_display && body.contains("display") =>
                    {
                        log::debug!("anthropic: thinking.display rejected; retrying without it");
                        shape.thinking_display = false;
                    }
                    Err(failure @ Failure::Http { .. }) if oauth && !adopted_version && adopt_required_version(&failure.message()) => {
                        adopted_version = true;
                    }
                    Err(failure) => return Err(failure.into()),
                }
            }
        });
    }

    /// Every Claude model on Anthropic's own API, by key or subscription; a
    /// gateway that speaks the Messages API needn't run server tools.
    fn supports_web_search(&self, model: &Model) -> bool {
        is_official(model)
    }

    fn web_search(&self, model: &Model, query: &str, opts: &StreamOptions, auth: &ResolvedAuth) -> Result<SearchAnswer, String> {
        let (model, auth) = with_auth(model, auth).map_err(|err| format!("{err:#}"))?;
        let (model, auth) = (&*model, &*auth);
        let oauth = auth.kind == AuthKind::OAuth;
        let ctx = Context { system: vec![SEARCH_SYSTEM.to_owned()], messages: vec![search_query(query)], tools: Vec::new() };
        let opts = StreamOptions {
            max_tokens: Some(SEARCH_MAX_TOKENS),
            effort: None,
            cache: CacheRetention::None,
            session_id: opts.session_id.clone(),
            temperature: None,
            abort: opts.abort.clone(),
        };
        let mut request = build_request(model, &ctx, &opts, auth, Shape { strict_tools: false, thinking_display: false });
        request.body.tools.get_or_insert_with(Vec::new).push(json!({
            "type": WEB_SEARCH_TOOL,
            "name": "web_search",
            "max_uses": SEARCH_MAX_USES,
        }));
        let headers = request_headers(model, &opts, auth, &request.betas);
        let body = request.serialize(oauth);
        let response = http::post(&messages_url(&model.base_url), &headers, &body, &opts.abort).map_err(|failure| failure.message())?;
        let (mut answer, searches) = read_search_stream(response.into_reader(), &opts.abort)?;
        crate::price(model, &mut answer.usage);
        let fee = SEARCH_FEE_USD * searches as f64;
        answer.usage.cost.total += fee;
        Ok(answer)
    }
}

/// Request variations the retry paths switch off.
#[derive(Clone, Copy)]
struct Shape {
    strict_tools: bool,
    thinking_display: bool,
}

fn messages_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/v1") { format!("{base}/messages") } else { endpoint(base, DEFAULT_BASE_URL, "/v1/messages") }
}

fn is_official(model: &Model) -> bool {
    let base = model.base_url.trim();
    base.is_empty() || base.trim_end_matches('/').trim_end_matches("/v1") == DEFAULT_BASE_URL
}

fn api_version() -> String {
    std::env::var("DOVE_ANTHROPIC_API_VERSION").ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| DEFAULT_API_VERSION.into())
}

fn claude_code_version() -> String {
    if let Ok(pinned) = std::env::var("DOVE_CLAUDE_CODE_VERSION")
        && !pinned.trim().is_empty()
    {
        return pinned;
    }
    ADOPTED_CLAUDE_CODE_VERSION.lock().ok().and_then(|adopted| adopted.clone()).unwrap_or_else(|| CLAUDE_CODE_VERSION.to_owned())
}

/// Adopt the minimum version a `claude_code_version_too_old` rejection
/// names; `true` when the wire version increased (so a retry can't loop).
fn adopt_required_version(message: &str) -> bool {
    if std::env::var("DOVE_CLAUDE_CODE_VERSION").is_ok_and(|v| !v.trim().is_empty()) {
        return false;
    }
    if !message.contains("claude_code_version_too_old") {
        return false;
    }
    let lower = message.to_lowercase();
    let Some(at) = lower.find(" or newer is required") else { return false };
    let Some(required) = lower[..at].rsplit(' ').next().filter(|v| parse_semver(v).is_some()) else { return false };
    if parse_semver(required) <= parse_semver(&claude_code_version()) {
        return false;
    }
    if let Ok(mut adopted) = ADOPTED_CLAUDE_CODE_VERSION.lock() {
        *adopted = Some(required.to_owned());
        return true;
    }
    false
}

fn parse_semver(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    let triple = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(triple)
}

fn mentions_strict(body: &str) -> bool {
    let lower = body.to_lowercase();
    lower.contains("strict") || lower.contains("structured output") || lower.contains("schema")
}

// ----- request body --------------------------------------------------------

/// The serialized body keeps `system` right after `model`: the OAuth billing
/// placeholder is then the first `cch=00000` after the top-level
/// `"system":[`, whatever order the rest of the JSON takes.
#[derive(Serialize)]
struct Body {
    model: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<Value>,
    messages: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<Value>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_management: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    stream: bool,
}

struct Request {
    body: Body,
    betas: Vec<&'static str>,
    has_strict: bool,
    has_display: bool,
}

impl Request {
    fn serialize(&self, oauth: bool) -> Vec<u8> {
        let mut bytes = serde_json::to_vec(&self.body).unwrap_or_default();
        if oauth {
            patch_cch(&mut bytes);
        }
        bytes
    }
}

fn build_request(model: &Model, ctx: &Context, opts: &StreamOptions, auth: &ResolvedAuth, shape: Shape) -> Request {
    let oauth = auth.kind == AuthKind::OAuth;
    let official = is_official(model);
    let messages = prepare_messages(model, &ctx.messages);
    let cache_control = cache_control(super::cache_retention(opts), official);
    let mut betas: Vec<&'static str> = Vec::new();

    // System blocks; OAuth leads with the billing header and Claude Code's identity.
    let mut system: Vec<Value> = Vec::new();
    if oauth && !ctx.system.iter().any(|block| block.starts_with(BILLING_HEADER_PREFIX)) {
        system.push(json!({ "type": "text", "text": billing_header(&messages) }));
        system.push(json!({
            "type": "text",
            "text": CLAUDE_CODE_SYSTEM_INSTRUCTION,
            "cache_control": cache_control.clone().unwrap_or_else(|| json!({ "type": "ephemeral" })),
        }));
    }
    // The blocks this provider added in front of the context's own.
    let provided = system.len();
    for block in &ctx.system {
        let text = block.trim();
        if !text.is_empty() {
            system.push(json!({ "type": "text", "text": text }));
        }
    }

    // Tools.
    let mut has_strict = false;
    let mut tools: Option<Vec<Value>> = if ctx.tools.is_empty() {
        oauth.then(Vec::new)
    } else {
        Some(
            ctx.tools
                .iter()
                .map(|tool| {
                    let strict = shape.strict_tools && tool.strict && STRICT_TOOL_ALLOWLIST.contains(&tool.name.as_str());
                    has_strict |= strict;
                    convert_tool(tool, oauth, strict)
                })
                .collect(),
        )
    };
    if !ctx.tools.is_empty() && official {
        betas.push(BETA_FINE_GRAINED_TOOL_STREAMING);
    }

    // Thinking and output size.
    let model_max = if model.max_tokens > 0 { model.max_tokens } else { UNKNOWN_MODEL_MAX_OUTPUT_TOKENS };
    let requested_max = opts.max_tokens.map_or(model_max, |max| max.min(model_max));
    let mut max_tokens = requested_max;
    let mut thinking = None;
    let mut output_effort = None;
    let mut has_display = false;
    let effort = resolve_effort(model, opts.effort);
    let mode = model.thinking.as_ref().map(|spec| spec.mode);
    match (mode, effort) {
        (Some(ThinkingMode::AnthropicAdaptive), Some(effort)) => {
            let budget = thinking_budget(model, effort, &THINKING_BUDGETS);
            if opts.max_tokens.is_some() {
                max_tokens = requested_max.saturating_add(budget).min(model_max);
            }
            let mut adaptive = json!({ "type": "adaptive" });
            if shape.thinking_display {
                adaptive["display"] = json!("summarized");
                has_display = true;
            }
            thinking = Some(adaptive);
            output_effort = Some(adaptive_effort(effort));
        }
        (Some(_), Some(effort)) => {
            let mut budget = thinking_budget(model, effort, &THINKING_BUDGETS);
            if model_max < budget + OUTPUT_FALLBACK_BUFFER {
                budget = model_max.saturating_sub(OUTPUT_FALLBACK_BUFFER);
            }
            if budget >= MIN_THINKING_BUDGET {
                let raised = requested_max.saturating_add(budget).min(model_max).max(budget + OUTPUT_FALLBACK_BUFFER).min(model_max);
                max_tokens = raised;
                budget = budget.min(raised.saturating_sub(OUTPUT_FALLBACK_BUFFER));
                let mut enabled = json!({ "type": "enabled", "budget_tokens": budget });
                if shape.thinking_display {
                    enabled["display"] = json!("summarized");
                    has_display = true;
                }
                thinking = Some(enabled);
                betas.push(BETA_INTERLEAVED_THINKING);
            } else {
                thinking = Some(json!({ "type": "disabled" }));
            }
        }
        // Adaptive-only models reject `disabled`: omit thinking and pin the lowest effort.
        (Some(ThinkingMode::AnthropicAdaptive), None) => output_effort = Some("low"),
        (Some(_), None) => thinking = Some(json!({ "type": "disabled" })),
        (None, _) => {}
    }
    let thinking_on = thinking.as_ref().is_some_and(|t| t["type"] == "adaptive" || t["type"] == "enabled");
    let context_management = thinking_on.then(|| {
        betas.push(BETA_CONTEXT_MANAGEMENT);
        json!({ "edits": [{ "type": "clear_thinking_20251015", "keep": "all" }] })
    });
    let output_config = output_effort.map(|effort| {
        betas.push(BETA_EFFORT);
        json!({ "effort": effort })
    });
    // Sampling parameters only without thinking (the API rejects them with it).
    let temperature = opts.temperature.filter(|_| !thinking_on && output_effort.is_none());

    let mut wire = convert_messages(model, &messages, oauth);
    apply_head_caching(&mut system, provided, tools.as_mut(), cache_control.as_ref());
    apply_prompt_caching(&mut wire, &system, tools.as_deref(), cache_control.as_ref());
    if !oauth && cache_control.as_ref().is_some_and(|cc| cc.get("ttl").is_some()) {
        betas.push(BETA_EXTENDED_CACHE_TTL);
    }

    let metadata = oauth.then(|| json!({ "user_id": metadata_user_id(opts.session_id.as_deref(), auth.account_id.as_deref()) }));
    Request {
        body: Body {
            model: model.id.to_string(),
            system,
            messages: wire.into_iter().map(|message| message.value).collect(),
            tools,
            metadata,
            max_tokens,
            thinking,
            context_management,
            output_config,
            temperature,
            stream: true,
        },
        betas,
        has_strict,
        has_display,
    }
}

/// `low|medium|high|xhigh|max`; the adaptive vocabulary has no `minimal`.
fn adaptive_effort(effort: Effort) -> &'static str {
    match effort {
        Effort::Minimal | Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

/// `{type: "ephemeral", ttl?}`: `ttl: "1h"` for long retention on the
/// official API.
fn cache_control(retention: CacheRetention, official: bool) -> Option<Value> {
    match retention {
        CacheRetention::None => None,
        CacheRetention::Short => Some(json!({ "type": "ephemeral" })),
        CacheRetention::Long if official => Some(json!({ "type": "ephemeral", "ttl": "1h" })),
        CacheRetention::Long => Some(json!({ "type": "ephemeral" })),
    }
}

fn encode_tool_name(name: &str, oauth: bool) -> String {
    if oauth && !CLAUDE_BUILTIN_TOOLS.iter().any(|builtin| builtin.eq_ignore_ascii_case(name)) {
        format!("{CLAUDE_TOOL_PREFIX}{name}")
    } else {
        name.to_owned()
    }
}

fn decode_tool_name(name: &str, oauth: bool) -> String {
    if oauth { name.strip_prefix(CLAUDE_TOOL_PREFIX).unwrap_or(name).to_owned() } else { name.to_owned() }
}

fn convert_tool(tool: &ToolSpec, oauth: bool, strict: bool) -> Value {
    let mut schema = match &tool.parameters {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    schema.entry("type").or_insert_with(|| json!("object"));
    if schema.get("type") == Some(&json!("object")) {
        schema.entry("properties").or_insert_with(|| json!({}));
    }
    let mut wire = json!({
        "name": encode_tool_name(&tool.name, oauth),
        "description": tool.description,
        "input_schema": Value::Object(schema),
    });
    if strict {
        wire["strict"] = json!(true);
    }
    wire
}

/// Claude Code's billing attestation block: `cc_version=<ver>.<fp>` where
/// `fp` is the first 3 hex chars of SHA-256 over a salt, characters 4, 7 and
/// 20 of the first user text, and the version. `cch` is patched after
/// serialization ([`patch_cch`]).
fn billing_header(messages: &[Message]) -> String {
    let first_text = first_user_text(messages);
    let chars: Vec<char> = first_text.chars().collect();
    let picked: String = [4, 7, 20].iter().map(|&index| chars.get(index).copied().unwrap_or('0')).collect();
    let version = claude_code_version();
    let fingerprint = &sha256_hex(&format!("59cf53e54c78{picked}{version}"))[..3];
    format!("{BILLING_HEADER_PREFIX} cc_version={version}.{fingerprint}; cc_entrypoint=cli; {CCH_PLACEHOLDER};")
}

fn first_user_text(messages: &[Message]) -> &str {
    for message in messages {
        let Message::User(user) = message else { continue };
        for block in &user.content {
            if let Content::Text { text, .. } = block
                && !text.trim().is_empty()
            {
                return text;
            }
        }
        if user.content.iter().any(|block| matches!(block, Content::Image { .. })) {
            return "";
        }
    }
    ""
}

/// Replace the billing placeholder with XXH64(body, seed) & 0xfffff as 5
/// hex digits, hashing the body with the placeholder in place.
fn patch_cch(body: &mut [u8]) {
    let Some(system) = find(body, b"\"system\":[", 0) else { return };
    let Some(marker) = find(body, BILLING_HEADER_PREFIX.as_bytes(), system) else { return };
    let from = marker + BILLING_HEADER_PREFIX.len();
    let Some(at) = find(body, CCH_PLACEHOLDER.as_bytes(), from).filter(|at| at - from <= CCH_SEARCH_WINDOW) else {
        log::warn!("anthropic: cch billing placeholder present but not patched; sending unattested request");
        return;
    };
    let digest = format!("{:05x}", xxh64(body, CCH_SEED) & 0xfffff);
    body[at + 4..at + 9].copy_from_slice(digest.as_bytes());
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| at + from)
}

/// `metadata.user_id` as Claude Code sends it: a JSON string with a stable
/// device id, the session id and, when known, the account uuid.
fn metadata_user_id(session_id: Option<&str>, account_id: Option<&str>) -> String {
    let account = account_id.filter(|id| !id.is_empty());
    let device_id = match account {
        Some(account) => sha256_hex(&format!("dove-claude-device-id:{}:{account}", install_id())),
        None => sha256_hex(&format!("dove-claude-device-id:{}", install_id())),
    };
    let session = session_id.filter(|id| !id.is_empty()).map_or_else(super::uuid_v4, str::to_owned);
    let quote = |text: &str| Value::String(text.to_owned()).to_string();
    let mut user_id = format!("{{\"device_id\":{},\"session_id\":{}", quote(&device_id), quote(&session));
    if let Some(account) = account {
        user_id.push_str(&format!(",\"account_uuid\":{}", quote(account)));
    }
    user_id.push('}');
    user_id
}

// ----- messages --------------------------------------------------------------

/// One wire message; `conversational` marks real user turns (not tool
/// results or `Continue.` pads) for cache decimation.
struct WireMessage {
    value: Value,
    conversational: bool,
    pad: bool,
}

fn convert_messages(model: &Model, messages: &[Message], oauth: bool) -> Vec<WireMessage> {
    let mut wire: Vec<WireMessage> = Vec::new();
    let tool_id = |id: &str| normalize_tool_id(id, 64, "toolu_");
    for message in messages {
        match message {
            Message::User(user) => {
                let blocks = user_blocks(model, &user.content);
                if !blocks.is_empty() {
                    wire.push(WireMessage { value: json!({ "role": "user", "content": blocks }), conversational: true, pad: false });
                }
            }
            Message::Assistant(assistant) => {
                let same = same_model(assistant, model);
                let mut blocks = Vec::new();
                for block in &assistant.content {
                    match block {
                        Content::Text { text, .. } if !text.trim().is_empty() => blocks.push(json!({ "type": "text", "text": text })),
                        Content::Thinking { thinking, thinking_signature: Some(signature) } if !signature.trim().is_empty() => {
                            blocks.push(json!({ "type": "thinking", "thinking": thinking, "signature": signature }));
                        }
                        // Unsigned thinking: the same model on a signing endpoint rejects it
                        // (and demoting its own reasoning trips the extraction classifier).
                        Content::Thinking { thinking, .. } if !same && !thinking.trim().is_empty() => {
                            blocks.push(json!({ "type": "text", "text": demote_thinking(model, thinking) }));
                        }
                        Content::RedactedThinking { data } => blocks.push(json!({ "type": "redacted_thinking", "data": data })),
                        Content::ToolCall { id, name, arguments, .. } => {
                            let input = if arguments.is_object() { arguments.clone() } else { json!({}) };
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": tool_id(id),
                                "name": encode_tool_name(name, oauth),
                                "input": input,
                            }));
                        }
                        _ => {}
                    }
                }
                if blocks.is_empty() {
                    continue;
                }
                if wire.last().is_some_and(|last| last.value["role"] == "assistant") {
                    wire.push(continue_pad());
                }
                wire.push(WireMessage { value: json!({ "role": "assistant", "content": blocks }), conversational: false, pad: false });
            }
            Message::ToolResult(result) => {
                let mut content = tool_result_content(model, &result.content);
                // Claude takes only text inside an error result (HTTP 400 "all content must be
                // type `text` if `is_error` is true"): its pictures (a dialog's, a page's) go
                // after the results of the same message, as on Bedrock.
                let mut hoisted = Vec::new();
                if result.is_error {
                    for block in &mut content {
                        if block["type"] != "text" {
                            hoisted.push(std::mem::replace(block, json!({ "type": "text", "text": HOISTED_IMAGE })));
                        }
                    }
                }
                if result.is_error && content.is_empty() {
                    content.push(json!({ "type": "text", "text": EMPTY_ERROR_TOOL_RESULT }));
                }
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_id(&result.tool_call_id),
                    "content": content,
                    "is_error": result.is_error,
                });
                // Parallel results share one user message, right after the tool_use turn, and
                // come before anything else in it (the pictures hoisted out of error results).
                match wire.last_mut() {
                    Some(last) if !last.conversational && !last.pad && last.value["role"] == "user" => {
                        if let Some(blocks) = last.value["content"].as_array_mut() {
                            let at = blocks.iter().position(|block| block["type"] != "tool_result").unwrap_or(blocks.len());
                            blocks.insert(at, block);
                            blocks.extend(hoisted);
                        }
                    }
                    _ => {
                        let mut blocks = vec![block];
                        blocks.extend(hoisted);
                        wire.push(WireMessage { value: json!({ "role": "user", "content": blocks }), conversational: false, pad: false });
                    }
                }
            }
        }
    }
    // Anthropic rejects assistant-prefill endings.
    if wire.last().is_some_and(|last| last.value["role"] == "assistant") {
        wire.push(continue_pad());
    }
    wire
}

fn continue_pad() -> WireMessage {
    WireMessage { value: json!({ "role": "user", "content": [{ "type": "text", "text": "Continue." }] }), conversational: false, pad: true }
}

fn image_block(model: &Model, data: &str, mime_type: &str) -> Value {
    let mime = match mime_type.trim().to_lowercase().as_str() {
        "image/jpg" => "image/jpeg".to_owned(),
        other => other.to_owned(),
    };
    if !model.images || !matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/gif" | "image/webp") {
        return json!({ "type": "text", "text": IMAGE_OMITTED });
    }
    json!({ "type": "image", "source": { "type": "base64", "media_type": mime, "data": data } })
}

fn user_blocks(model: &Model, content: &[Content]) -> Vec<Value> {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } if !text.trim().is_empty() => Some(json!({ "type": "text", "text": text })),
            Content::Image { data, mime_type } => Some(image_block(model, data, mime_type)),
            _ => None,
        })
        .collect()
}

fn tool_result_content(model: &Model, content: &[Content]) -> Vec<Value> {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } if !text.is_empty() => Some(json!({ "type": "text", "text": text })),
            Content::Image { data, mime_type } => Some(image_block(model, data, mime_type)),
            _ => None,
        })
        .collect()
}

// ----- prompt caching --------------------------------------------------------

/// The two head breakpoints. The anchor is the last stable system block
/// (the one before the first volatile block, see
/// [`VOLATILE_SYSTEM_MARKERS`]). When the context has another stable block
/// of its own before it, its first block takes the other breakpoint: with
/// Flock that is the static block, which every agent of every project
/// sends, while the anchor covers what an agent shares with its kind (the
/// project block, a batch's role block). The tools come before the system
/// in the cached prefix, so both cover them. Otherwise the last tool takes
/// the other breakpoint. A breakpoint on any other system block (the OAuth
/// identity block) is dropped.
fn apply_head_caching(system: &mut [Value], provided: usize, tools: Option<&mut Vec<Value>>, cache_control: Option<&Value>) {
    let Some(cache_control) = cache_control else { return };
    let anchor_tools = |tools: Option<&mut Vec<Value>>| {
        if let Some(last) = tools.and_then(|tools| tools.last_mut())
            && tools_have_no_breakpoint(last)
        {
            last["cache_control"] = cache_control.clone();
        }
    };
    if system.is_empty() {
        anchor_tools(tools);
        return;
    }
    let suffix_start = system
        .iter()
        .position(|block| {
            let text = block["text"].as_str().unwrap_or_default();
            VOLATILE_SYSTEM_MARKERS.iter().any(|marker| text.starts_with(marker))
        })
        .unwrap_or(system.len());
    let anchor = if suffix_start == 0 { system.len() - 1 } else { suffix_start - 1 };
    let shared = (suffix_start >= provided + 2).then_some(provided);
    for block in system.iter_mut() {
        if let Some(object) = block.as_object_mut() {
            object.remove("cache_control");
        }
    }
    system[anchor]["cache_control"] = cache_control.clone();
    match shared {
        Some(shared) => system[shared]["cache_control"] = cache_control.clone(),
        None => anchor_tools(tools),
    }
}

fn tools_have_no_breakpoint(tool: &Value) -> bool {
    tool.get("cache_control").is_none()
}

/// At most four breakpoints in total: the rolling tail (latest message),
/// stable checkpoints every 15 conversational user turns, then the second
/// newest message. Thinking blocks are never anchors; a trailing
/// `Continue.` pad is skipped.
fn apply_prompt_caching(messages: &mut [WireMessage], system: &[Value], tools: Option<&[Value]>, cache_control: Option<&Value>) {
    let Some(cache_control) = cache_control else { return };
    let head = system.iter().filter(|block| block.get("cache_control").is_some()).count()
        + tools.map_or(0, |tools| tools.iter().filter(|tool| tool.get("cache_control").is_some()).count());
    let budget = MAX_BREAKPOINTS.saturating_sub(head);
    if budget == 0 || messages.is_empty() {
        return;
    }
    let last = messages.len() - 1;
    let end = if messages[last].pad && last > 0 { last - 1 } else { last };
    let mut trailing = Vec::with_capacity(2);
    let mut user_turns = 0usize;
    for index in (0..=end).rev() {
        if trailing.len() < 2 {
            trailing.push(index);
        }
        if messages[index].conversational {
            user_turns += 1;
        }
    }
    let mut applied = 0;
    if let Some(&newest) = trailing.first()
        && apply_cache_to_message(&mut messages[newest], cache_control)
    {
        applied += 1;
    }
    if user_turns >= DECIMATION_INTERVAL {
        let mut skip = user_turns % DECIMATION_INTERVAL;
        for index in (0..=end).rev() {
            if applied >= budget {
                break;
            }
            if !messages[index].conversational {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            skip = DECIMATION_INTERVAL - 1;
            if apply_cache_to_message(&mut messages[index], cache_control) {
                applied += 1;
            }
        }
    }
    for &index in &trailing {
        if applied >= budget {
            break;
        }
        if apply_cache_to_message(&mut messages[index], cache_control) {
            applied += 1;
        }
    }
}

/// Decorate the last cacheable block; `false` when the message has none or
/// already carries a breakpoint.
fn apply_cache_to_message(message: &mut WireMessage, cache_control: &Value) -> bool {
    let Some(blocks) = message.value["content"].as_array_mut() else { return false };
    for block in blocks.iter_mut().rev() {
        let kind = block["type"].as_str().unwrap_or_default();
        if kind == "thinking" || kind == "redacted_thinking" {
            continue;
        }
        if block.get("cache_control").is_some() {
            return false;
        }
        block["cache_control"] = cache_control.clone();
        return true;
    }
    false
}

// ----- headers ----------------------------------------------------------------

fn request_headers(model: &Model, opts: &StreamOptions, auth: &ResolvedAuth, extra_betas: &[&str]) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut add = |name: &str, value: String| headers.push((name.to_owned(), value));
    let oauth = auth.kind == AuthKind::OAuth;
    let mut betas: Vec<&str> = Vec::new();
    if oauth {
        betas.extend([
            BETA_CLAUDE_CODE,
            BETA_OAUTH,
            BETA_INTERLEAVED_THINKING,
            BETA_THINKING_TOKEN_COUNT,
            BETA_CONTEXT_MANAGEMENT,
            BETA_PROMPT_CACHING_SCOPE,
        ]);
        if opts.effort.is_some() {
            betas.push(BETA_EFFORT);
        }
        betas.push(BETA_FALLBACK_CREDIT);
    }
    for beta in extra_betas {
        if !betas.contains(beta) {
            betas.push(beta);
        }
    }

    add("content-type", "application/json".into());
    add("anthropic-version", api_version());
    if oauth {
        add("accept", "application/json".into());
        add("user-agent", format!("claude-cli/{} (external, cli)", claude_code_version()));
        if let Some(session) = opts.session_id.as_deref().filter(|id| !id.is_empty()) {
            add("x-claude-code-session-id", session.to_owned());
        }
        add("x-stainless-arch", stainless_arch().into());
        add("x-stainless-lang", "js".into());
        add("x-stainless-os", stainless_os().into());
        add("x-stainless-package-version", CLAUDE_CODE_SDK_VERSION.into());
        add("x-stainless-retry-count", "0".into());
        add("x-stainless-runtime", "node".into());
        add("x-stainless-runtime-version", "v26.12.1".into());
        add("x-stainless-timeout", "600".into());
        add("anthropic-dangerous-direct-browser-access", "true".into());
        add("authorization", format!("Bearer {}", auth.token));
        add("x-app", "cli".into());
    } else {
        add("accept", "text/event-stream".into());
        add("anthropic-dangerous-direct-browser-access", "true".into());
        add("x-app", "cli".into());
        // Anthropic's API takes its key as `x-api-key`, wherever the
        // `anthropic-api` provider's base URL points (a proxy in front of it,
        // like the Anthropic SDK's `ANTHROPIC_BASE_URL`); other Messages
        // endpoints take a bearer.
        let x_api_key = is_official(model) || model.provider.as_ref() == crate::auth::anthropic::API_PROVIDER;
        match auth.kind {
            AuthKind::ApiKey if x_api_key => add("x-api-key", auth.token.clone()),
            AuthKind::ApiKey => add("authorization", format!("Bearer {}", auth.token)),
            AuthKind::OAuth | AuthKind::None => {}
        }
    }
    if !betas.is_empty() {
        add("anthropic-beta", betas.join(","));
    }
    merge_headers(model, headers)
}

fn stainless_os() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "MacOS",
        "linux" => "Linux",
        "freebsd" => "FreeBSD",
        _ => "Other",
    }
}

fn stainless_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        _ => "other",
    }
}

// ----- response stream ------------------------------------------------------

fn read_stream(turn: &mut Turn<'_>, body: impl Read, oauth: bool) -> Result<StopReason, Ending> {
    let mut saw_final_output_usage = false;
    let outcome = read_stream_events(turn, body, oauth, &mut saw_final_output_usage);
    // `message_start` often reports placeholder `output_tokens: 1`, with the
    // real count only arriving in `message_delta`. When the stream terminates,
    // errors, or aborts before `message_delta`, estimate output tokens from
    // the streamed characters so billed/logged usage is not stuck at 1.
    if !saw_final_output_usage {
        let streamed_chars = turn.streamed_chars();
        if streamed_chars > 0 {
            let estimated = (streamed_chars as u64).div_ceil(4);
            if estimated > turn.msg.usage.output {
                turn.msg.usage.output = estimated;
                turn.msg.usage.estimated = true;
            }
        }
    }
    outcome
}

fn read_stream_events(turn: &mut Turn<'_>, body: impl Read, oauth: bool, saw_final_output_usage: &mut bool) -> Result<StopReason, Ending> {
    // Wire content index -> message content index.
    let mut blocks: Vec<Option<usize>> = Vec::new();
    let mut stop = None;
    let mut stop_detail = None;
    let mut stopped = false;
    for event in SseReader::new(body) {
        let event = event.map_err(|error| Ending::Error(format!("network error: {error}")))?;
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else {
            turn.check()?;
            continue;
        };
        let kind = data["type"].as_str().unwrap_or(event.name()).to_owned();
        match kind.as_str() {
            "message_start" => {
                let message = &data["message"];
                turn.msg.response_id = message["id"].as_str().map(str::to_owned);
                apply_usage(turn, &message["usage"]);
            }
            "content_block_start" => {
                let wire_index = data["index"].as_u64().unwrap_or(blocks.len() as u64) as usize;
                let block = &data["content_block"];
                let index = match block["type"].as_str().unwrap_or_default() {
                    "text" => {
                        let index = turn.start_text();
                        turn.delta(index, block["text"].as_str().unwrap_or_default());
                        Some(index)
                    }
                    "thinking" => {
                        let index = turn.start_thinking();
                        turn.delta(index, block["thinking"].as_str().unwrap_or_default());
                        append_signature(turn, index, block["signature"].as_str().unwrap_or_default());
                        Some(index)
                    }
                    "redacted_thinking" => Some(turn.push_redacted_thinking(block["data"].as_str().unwrap_or_default().to_owned())),
                    "tool_use" => {
                        let id = block["id"].as_str().unwrap_or_default().to_owned();
                        let name = decode_tool_name(block["name"].as_str().unwrap_or_default(), oauth);
                        let index = turn.start_tool_call(id, name);
                        if let Some(input) = block.get("input").filter(|input| input.as_object().is_some_and(|map| !map.is_empty())) {
                            turn.tool_delta(index, &input.to_string());
                        }
                        Some(index)
                    }
                    // Server tools and their results replay nothing client-side.
                    _ => None,
                };
                if blocks.len() <= wire_index {
                    blocks.resize(wire_index + 1, None);
                }
                blocks[wire_index] = index;
            }
            "content_block_delta" => {
                let wire_index = data["index"].as_u64().unwrap_or_default() as usize;
                let Some(index) = blocks.get(wire_index).copied().flatten() else {
                    turn.check()?;
                    continue;
                };
                let delta = &data["delta"];
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => turn.delta(index, delta["text"].as_str().unwrap_or_default()),
                    "thinking_delta" => turn.delta(index, delta["thinking"].as_str().unwrap_or_default()),
                    "signature_delta" => append_signature(turn, index, delta["signature"].as_str().unwrap_or_default()),
                    "input_json_delta" => turn.tool_delta(index, delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = data["delta"]["stop_reason"].as_str() {
                    let (mapped, detail) = map_stop_reason(reason);
                    stop = Some(mapped);
                    stop_detail = detail;
                }
                if data["usage"].get("output_tokens").and_then(Value::as_u64).is_some() {
                    *saw_final_output_usage = true;
                }
                apply_usage(turn, &data["usage"]);
            }
            "message_stop" => stopped = true,
            "error" => {
                let detail = http::error_body_detail(&event.data);
                return Err(Ending::Error(format!("Anthropic stream error: {detail}")));
            }
            _ => {}
        }
        turn.check()?;
        if stopped {
            break;
        }
    }
    turn.check()?;
    if !stopped && stop.is_none() {
        return Err(Ending::Error("stream_incomplete: Anthropic stream ended before message_stop".into()));
    }
    match stop.unwrap_or(StopReason::Stop) {
        StopReason::Error => Err(Ending::Error(stop_detail.unwrap_or_else(|| "Anthropic stop_reason: error".into()))),
        other => Ok(other),
    }
}

fn append_signature(turn: &mut Turn<'_>, index: usize, signature: &str) {
    if signature.is_empty() {
        return;
    }
    if let Some(Content::Thinking { thinking_signature, .. }) = turn.msg.content.get_mut(index) {
        thinking_signature.get_or_insert_with(String::new).push_str(signature);
    }
}

/// `message_start` carries input and cache usage, `message_delta` the final
/// output (and, on newer API versions, cumulative input) counts.
fn apply_usage(turn: &mut Turn<'_>, usage: &Value) {
    let Some(usage) = usage.as_object() else { return };
    let count = |key: &str| usage.get(key).and_then(Value::as_u64);
    let target = &mut turn.msg.usage;
    if let Some(input) = count("input_tokens") {
        target.input = input;
    }
    if let Some(output) = count("output_tokens") {
        target.output = output;
    }
    if let Some(read) = count("cache_read_input_tokens") {
        target.cache_read = read;
    }
    if let Some(write) = count("cache_creation_input_tokens") {
        target.cache_write = write;
    }
    if let Some(creation) = usage.get("cache_creation").and_then(Value::as_object) {
        let five = creation.get("ephemeral_5m_input_tokens").and_then(Value::as_u64).unwrap_or_default();
        let hour = creation.get("ephemeral_1h_input_tokens").and_then(Value::as_u64).unwrap_or_default();
        target.cache_write_1h = hour;
        target.cache_write = target.cache_write.max(five + hour);
    }
}

fn map_stop_reason(reason: &str) -> (StopReason, Option<String>) {
    match reason {
        "end_turn" | "pause_turn" | "stop_sequence" | "compaction" => (StopReason::Stop, None),
        "max_tokens" | "model_context_window_exceeded" => (StopReason::Length, None),
        "tool_use" => (StopReason::ToolUse, None),
        "refusal" | "sensitive" => (StopReason::Error, Some(format!("Anthropic stop_reason: {reason}"))),
        other => {
            log::warn!("anthropic: unhandled stop reason {other}");
            (StopReason::Stop, None)
        }
    }
}

// ----- web search -------------------------------------------------------------

/// One wire block of a search reply.
enum SearchBlock {
    /// Text, and the sources its citations name.
    Text {
        text: String,
        cited: Vec<usize>,
    },
    /// A `server_tool_use`: the search's input JSON.
    Query {
        json: String,
    },
    Other,
}

fn search_query(query: &str) -> Message {
    Message::User(UserMessage {
        content: vec![Content::Text { text: query.trim().to_owned(), text_signature: None }],
        timestamp: super::now_ms(),
    })
}

/// The reply of a request with the `web_search` server tool: the text from
/// the first result on (what came before only announces the search), each
/// cited block followed by its source numbers, and how many searches ran.
fn read_search_stream(body: impl Read, abort: &AbortSignal) -> Result<(SearchAnswer, u64), String> {
    let mut answer = SearchAnswer::default();
    let mut blocks: Vec<SearchBlock> = Vec::new();
    let mut first_result = None;
    let mut errors: Vec<String> = Vec::new();
    let mut searches = None;
    let (mut stopped, mut stop_reason) = (false, None);
    for event in SseReader::new(body) {
        if abort.is_aborted() {
            return Err("aborted".into());
        }
        let event = event.map_err(|error| format!("network error: {error}"))?;
        let Ok(data) = serde_json::from_str::<Value>(&event.data) else { continue };
        match data["type"].as_str().unwrap_or(event.name()) {
            "message_start" => search_usage(&mut answer.usage, &data["message"]["usage"], &mut searches),
            "content_block_start" => {
                let at = data["index"].as_u64().unwrap_or(blocks.len() as u64) as usize;
                let block = &data["content_block"];
                let parsed = match block["type"].as_str().unwrap_or_default() {
                    "text" => {
                        let citations = block["citations"].as_array().into_iter().flatten();
                        let cited = citations.map(|citation| cite(&mut answer, citation)).collect();
                        SearchBlock::Text { text: block["text"].as_str().unwrap_or_default().to_owned(), cited }
                    }
                    "server_tool_use" => SearchBlock::Query {
                        json: block
                            .get("input")
                            .filter(|input| input.as_object().is_some_and(|map| !map.is_empty()))
                            .map(Value::to_string)
                            .unwrap_or_default(),
                    },
                    "web_search_tool_result" => {
                        first_result.get_or_insert(at);
                        match &block["content"] {
                            Value::Array(results) => {
                                for result in results.iter().filter(|result| result["type"] == "web_search_result") {
                                    let url = result["url"].as_str().unwrap_or_default();
                                    if url.is_empty() {
                                        continue;
                                    }
                                    let number = answer.source(url, result["title"].as_str().unwrap_or_default());
                                    if let Some(age) = result["page_age"].as_str().filter(|age| !age.is_empty()) {
                                        answer.sources[number - 1].age.get_or_insert_with(|| age.to_owned());
                                    }
                                }
                            }
                            error => errors.push(error["error_code"].as_str().unwrap_or("unknown error").to_owned()),
                        }
                        SearchBlock::Other
                    }
                    _ => SearchBlock::Other,
                };
                if blocks.len() <= at {
                    blocks.resize_with(at + 1, || SearchBlock::Other);
                }
                blocks[at] = parsed;
            }
            "content_block_delta" => {
                let at = data["index"].as_u64().unwrap_or_default() as usize;
                let delta = &data["delta"];
                match (blocks.get_mut(at), delta["type"].as_str().unwrap_or_default()) {
                    (Some(SearchBlock::Text { text, .. }), "text_delta") => text.push_str(delta["text"].as_str().unwrap_or_default()),
                    (Some(SearchBlock::Text { cited, .. }), "citations_delta") => cited.push(cite(&mut answer, &delta["citation"])),
                    (Some(SearchBlock::Query { json }), "input_json_delta") => {
                        json.push_str(delta["partial_json"].as_str().unwrap_or_default())
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = data["delta"]["stop_reason"].as_str() {
                    stop_reason = Some(reason.to_owned());
                }
                search_usage(&mut answer.usage, &data["usage"], &mut searches);
            }
            "message_stop" => {
                stopped = true;
                break;
            }
            "error" => return Err(format!("Anthropic stream error: {}", http::error_body_detail(&event.data))),
            _ => {}
        }
    }
    if !stopped && stop_reason.is_none() {
        return Err("stream_incomplete: Anthropic stream ended before message_stop".into());
    }
    if let Some(reason @ ("refusal" | "sensitive")) = stop_reason.as_deref() {
        return Err(format!("Anthropic stop_reason: {reason}"));
    }
    let mut text = String::new();
    for (at, block) in blocks.iter().enumerate() {
        match block {
            SearchBlock::Query { json } => {
                if let Some(query) = serde_json::from_str::<Value>(json).ok().and_then(|input| input["query"].as_str().map(str::to_owned)) {
                    answer.queries.push(query);
                }
            }
            SearchBlock::Text { text: part, cited } if first_result.is_none_or(|first| at > first) => {
                text.push_str(part);
                text.push_str(&markers(cited));
            }
            _ => {}
        }
    }
    if answer.sources.is_empty() && !errors.is_empty() {
        return Err(format!("the web search failed: {}", errors.join(", ")));
    }
    answer.text = text.trim().to_owned();
    if !errors.is_empty() {
        answer.text.push_str(&format!("\n(Some searches failed: {}.)", errors.join(", ")));
    }
    let ran = searches.unwrap_or(answer.queries.len() as u64);
    Ok((answer, ran))
}

/// A `web_search_result_location` citation: its source's number, with the
/// quoted passage kept.
fn cite(answer: &mut SearchAnswer, citation: &Value) -> usize {
    let number = answer.source(citation["url"].as_str().unwrap_or_default(), citation["title"].as_str().unwrap_or_default());
    answer.quote(number, citation["cited_text"].as_str().unwrap_or_default());
    number
}

/// [`apply_usage`] for a search reply, with the searches the server ran.
fn search_usage(target: &mut Usage, usage: &Value, searches: &mut Option<u64>) {
    let Some(usage) = usage.as_object() else { return };
    let count = |key: &str| usage.get(key).and_then(Value::as_u64);
    if let Some(input) = count("input_tokens") {
        target.input = input;
    }
    if let Some(output) = count("output_tokens") {
        target.output = output;
    }
    if let Some(read) = count("cache_read_input_tokens") {
        target.cache_read = read;
    }
    if let Some(write) = count("cache_creation_input_tokens") {
        target.cache_write = write;
    }
    if let Some(ran) = usage.get("server_tool_use").and_then(|server| server["web_search_requests"].as_u64()) {
        *searches = Some(ran);
    }
}

// ----- XXH64 ----------------------------------------------------------------

const XXH_P1: u64 = 0x9E37_79B1_85EB_CA87;
const XXH_P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const XXH_P3: u64 = 0x1656_67B1_9E37_79F9;
const XXH_P4: u64 = 0x85EB_CA77_C2B2_AE63;
const XXH_P5: u64 = 0x27D4_EB2F_1656_67C5;

/// XXH64 (the reference algorithm), for the billing `cch` attestation.
fn xxh64(data: &[u8], seed: u64) -> u64 {
    fn round(acc: u64, lane: u64) -> u64 {
        acc.wrapping_add(lane.wrapping_mul(XXH_P2)).rotate_left(31).wrapping_mul(XXH_P1)
    }
    fn merge(acc: u64, lane: u64) -> u64 {
        (acc ^ round(0, lane)).wrapping_mul(XXH_P1).wrapping_add(XXH_P4)
    }
    let read64 = |at: usize| u64::from_le_bytes(data[at..at + 8].try_into().unwrap_or_default());
    let len = data.len();
    let mut at = 0;
    let mut hash = if len >= 32 {
        let mut lanes = [seed.wrapping_add(XXH_P1).wrapping_add(XXH_P2), seed.wrapping_add(XXH_P2), seed, seed.wrapping_sub(XXH_P1)];
        while at + 32 <= len {
            for (lane_index, lane) in lanes.iter_mut().enumerate() {
                *lane = round(*lane, read64(at + lane_index * 8));
            }
            at += 32;
        }
        let mut hash = lanes[0]
            .rotate_left(1)
            .wrapping_add(lanes[1].rotate_left(7))
            .wrapping_add(lanes[2].rotate_left(12))
            .wrapping_add(lanes[3].rotate_left(18));
        for lane in lanes {
            hash = merge(hash, lane);
        }
        hash
    } else {
        seed.wrapping_add(XXH_P5)
    };
    hash = hash.wrapping_add(len as u64);
    while at + 8 <= len {
        hash ^= round(0, read64(at));
        hash = hash.rotate_left(27).wrapping_mul(XXH_P1).wrapping_add(XXH_P4);
        at += 8;
    }
    if at + 4 <= len {
        let word = u32::from_le_bytes(data[at..at + 4].try_into().unwrap_or_default()) as u64;
        hash ^= word.wrapping_mul(XXH_P1);
        hash = hash.rotate_left(23).wrapping_mul(XXH_P2).wrapping_add(XXH_P3);
        at += 4;
    }
    while at < len {
        hash ^= (data[at] as u64).wrapping_mul(XXH_P5);
        hash = hash.rotate_left(11).wrapping_mul(XXH_P1);
        at += 1;
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(XXH_P2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(XXH_P3);
    hash ^ (hash >> 32)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{ThinkingSpec, ToolResultMessage, Usage};

    fn claude(base_url: &str) -> Model {
        let mut model = model(Api::AnthropicMessages, "anthropic", "claude-opus-5-5", base_url);
        model.max_tokens = 128_000;
        model.thinking = Some(ThinkingSpec {
            mode: ThinkingMode::AnthropicAdaptive,
            efforts: vec![Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max],
            budgets: None,
        });
        model
    }

    fn tool(name: &str, strict: bool) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("{name} tool"),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            strict,
        }
    }

    const PARALLEL_TOOLS_SSE: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_01","type":"message","role":"assistant","model":"claude-opus-5-5","content":[],"usage":{"input_tokens":12,"cache_creation_input_tokens":2000,"cache_read_input_tokens":500,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2000},"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}

event: ping
data: {"type": "ping"}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Need both "}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"files."}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCkYIBxgCKkA"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Reading both."}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_A","name":"_read","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}

event: content_block_start
data: {"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"toolu_B","name":"_read","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"b.rs\"}"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: content_block_stop
data: {"type":"content_block_stop","index":3}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":87}}

event: message_stop
data: {"type":"message_stop"}

"#;

    #[test]
    fn streams_thinking_signature_text_and_parallel_tool_calls_with_oauth_shaping() {
        let (base, requests) = serve(vec![sse(PARALLEL_TOOLS_SSE)]);
        let model = claude(&base);
        let ctx = Context {
            system: vec!["You are dove.".into(), "<project-context>cwd</project-context>".into()],
            messages: vec![user("read a.rs and b.rs please")],
            tools: vec![tool("read", false), tool("edit", true), tool("web_search", false)],
        };
        let opts = StreamOptions { effort: Some(Effort::High), session_id: Some("sess-1".into()), ..Default::default() };
        let auth = ResolvedAuth { kind: AuthKind::OAuth, token: "oat-token".into(), credential_id: Some(1), ..Default::default() };
        let (events, message) = collect(&AnthropicProvider, &model, &ctx, &opts, &auth);

        assert_eq!(message.stop_reason, StopReason::ToolUse);
        assert_eq!(message.response_id.as_deref(), Some("msg_01"));
        assert_eq!(
            message.content[0],
            Content::Thinking { thinking: "Need both files.".into(), thinking_signature: Some("EqQBCkYIBxgCKkA".into()) }
        );
        assert_eq!(message.content[1], Content::Text { text: "Reading both.".into(), text_signature: None });
        let calls: Vec<_> = message.content[2..]
            .iter()
            .map(|block| match block {
                Content::ToolCall { id, name, arguments, .. } => (id.as_str(), name.as_str(), arguments.clone()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(calls, [("toolu_A", "read", json!({ "path": "a.rs" })), ("toolu_B", "read", json!({ "path": "b.rs" }))]);
        assert!(events.iter().any(|e| matches!(e, StreamEvent::ToolCallStart { index: 3, name, .. } if name == "read")));
        assert_eq!(text_of(&events), "Reading both.");
        assert_eq!(
            (message.usage.input, message.usage.output, message.usage.cache_read, message.usage.cache_write, message.usage.cache_write_1h),
            (12, 87, 500, 2000, 2000)
        );

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/v1/messages");
        assert_eq!(request.header("authorization"), Some("Bearer oat-token"));
        assert!(request.header("x-api-key").is_none());
        assert!(request.header("user-agent").unwrap().starts_with("claude-cli/"));
        let betas = request.header("anthropic-beta").unwrap();
        for beta in [BETA_CLAUDE_CODE, BETA_OAUTH, BETA_EFFORT, BETA_CONTEXT_MANAGEMENT] {
            assert!(betas.contains(beta), "{betas}");
        }
        assert!(!betas.contains("context-1m"));
        assert_eq!(request.header("x-claude-code-session-id"), Some("sess-1"));
        let body = request.body;
        let system = body["system"].as_array().unwrap();
        let billing = system[0]["text"].as_str().unwrap();
        assert!(billing.starts_with("x-anthropic-billing-header: cc_version="), "{billing}");
        assert!(!billing.contains(CCH_PLACEHOLDER), "cch patched: {billing}");
        assert_eq!(system[1]["text"], CLAUDE_CODE_SYSTEM_INSTRUCTION);
        // The identity breakpoint moved to the last stable block before <project-context>.
        assert!(system[1].get("cache_control").is_none());
        assert_eq!(system[2]["cache_control"], json!({ "type": "ephemeral" }));
        assert!(system[3].get("cache_control").is_none());
        let tools = body["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "_read");
        assert_eq!(tools[1]["name"], "_edit");
        assert_eq!(tools[1]["strict"], true);
        assert_eq!(tools[2]["name"], "web_search");
        assert!(tools[0].get("strict").is_none());
        assert_eq!(tools[2]["cache_control"], json!({ "type": "ephemeral" }));
        assert_eq!(body["thinking"], json!({ "type": "adaptive", "display": "summarized" }));
        assert_eq!(body["output_config"], json!({ "effort": "high" }));
        assert_eq!(body["context_management"]["edits"][0]["type"], "clear_thinking_20251015");
        assert_eq!(body["max_tokens"], 128_000);
        let user_id: Value = serde_json::from_str(body["metadata"]["user_id"].as_str().unwrap()).unwrap();
        assert_eq!(user_id["session_id"], "sess-1");
        assert_eq!(body["messages"][0]["content"][0]["cache_control"], json!({ "type": "ephemeral" }));
    }

    #[test]
    fn cch_matches_xxh64_of_the_placeholder_body() {
        assert_eq!(xxh64(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
        assert_eq!(xxh64(b"Nobody inspects the spammish repetition", 0), 0xFBCE_A83C_8A37_8BF1);
        let body = br#"{"model":"m","system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=1.abc; cc_entrypoint=cli; cch=00000;"}]}"#;
        let mut patched = body.to_vec();
        patch_cch(&mut patched);
        let expected = format!("cch={:05x};", xxh64(body, CCH_SEED) & 0xfffff);
        assert!(String::from_utf8(patched).unwrap().contains(&expected));
    }

    #[test]
    fn api_key_budget_thinking_text_and_length() {
        let sse_body = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_02","usage":{"input_tokens":30,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Once upon"}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" a time"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":4096}}

event: message_stop
data: {"type":"message_stop"}

"#;
        let (base, requests) = serve(vec![sse(sse_body)]);
        let mut model = claude(&base);
        model.id = "claude-sonnet-4".into();
        model.max_tokens = 64_000;
        model.thinking =
            Some(ThinkingSpec { mode: ThinkingMode::Budget, efforts: vec![Effort::Low, Effort::Medium, Effort::High], budgets: None });
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("tell a story")], tools: vec![] };
        let opts =
            StreamOptions { effort: Some(Effort::Medium), max_tokens: Some(4096), cache: CacheRetention::Long, ..Default::default() };
        let (events, message) = collect(&AnthropicProvider, &model, &ctx, &opts, &api_key("sk-ant-key"));
        assert_eq!(message.stop_reason, StopReason::Length);
        assert_eq!(text_of(&events), "Once upon a time");
        assert_eq!(message.usage.output, 4096);
        assert!(message.usage.cost.total > 0.0);

        let request = requests.recv().unwrap();
        // A non-official endpoint (this loopback proxy) takes the key as a bearer;
        // api.anthropic.com takes it as x-api-key.
        assert_eq!(request.header("authorization"), Some("Bearer sk-ant-key"));
        assert!(request.header("x-api-key").is_none());
        let official = request_headers(&claude(""), &StreamOptions::default(), &api_key("sk-ant-key"), &[]);
        assert!(official.contains(&("x-api-key".to_owned(), "sk-ant-key".to_owned())));
        assert!(!official.iter().any(|(name, _)| name == "authorization"));
        let betas = request.header("anthropic-beta").unwrap_or_default();
        assert!(betas.contains(BETA_INTERLEAVED_THINKING) && !betas.contains(BETA_OAUTH), "{betas}");
        let body = request.body;
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 8192);
        assert_eq!(body["max_tokens"], 4096 + 8192);
        assert!(body.get("metadata").is_none());
        assert_eq!(body["system"][0], json!({ "type": "text", "text": "sys", "cache_control": { "type": "ephemeral" } }));
        assert!(!body["system"][0]["text"].as_str().unwrap().contains("Claude Code"));
    }

    #[test]
    fn replays_signed_thinking_and_groups_tool_results() {
        let model = claude("");
        let assistant = Message::Assistant(crate::types::AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "plan".into(), thinking_signature: Some("sig".into()) },
                Content::RedactedThinking { data: "opaque".into() },
                Content::ToolCall {
                    id: "call_1|fc_1".into(),
                    name: "read".into(),
                    arguments: json!({ "path": "a" }),
                    thought_signature: None,
                },
                Content::ToolCall { id: "toolu_2".into(), name: "read".into(), arguments: json!({ "path": "b" }), thought_signature: None },
            ],
            api: Api::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = |id: &str, text: &str, is_error: bool| {
            Message::ToolResult(ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: "read".into(),
                content: if text.is_empty() { vec![] } else { vec![Content::Text { text: text.into(), text_signature: None }] },
                is_error,
                timestamp: 2,
            })
        };
        let messages = prepare_messages(&model, &[user("go"), assistant, result("call_1|fc_1", "A", false), result("toolu_2", "", true)]);
        let wire = convert_messages(&model, &messages, false);
        assert_eq!(wire.len(), 3);
        let content = &wire[1].value["content"];
        assert_eq!(content[0], json!({ "type": "thinking", "thinking": "plan", "signature": "sig" }));
        assert_eq!(content[1], json!({ "type": "redacted_thinking", "data": "opaque" }));
        assert_eq!(content[2]["id"], "call_1");
        let results = wire[2].value["content"].as_array().unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["tool_use_id"], "call_1");
        assert_eq!(results[1]["content"][0]["text"], EMPTY_ERROR_TOOL_RESULT);
        assert_eq!(results[1]["is_error"], true);
    }

    /// Claude refuses an error result with anything but text in it: a dialog's
    /// picture on a failed wait goes after the message's results instead.
    #[test]
    fn an_error_results_picture_goes_after_the_results() {
        let mut model = claude("");
        model.images = true;
        let assistant = Message::Assistant(crate::types::AssistantMessage {
            content: vec![
                Content::ToolCall { id: "toolu_1".into(), name: "bash".into(), arguments: json!({}), thought_signature: None },
                Content::ToolCall { id: "toolu_2".into(), name: "read".into(), arguments: json!({}), thought_signature: None },
            ],
            api: Api::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let failed = Message::ToolResult(ToolResultMessage {
            tool_call_id: "toolu_1".into(),
            tool_name: "bash".into(),
            content: vec![
                Content::Text { text: "It is showing a dialog".into(), text_signature: None },
                Content::Image { data: "iVBORw0KGgo=".into(), mime_type: "image/png".into() },
            ],
            is_error: true,
            timestamp: 2,
        });
        let read = Message::ToolResult(ToolResultMessage {
            tool_call_id: "toolu_2".into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: "fn main() {}".into(), text_signature: None }],
            is_error: false,
            timestamp: 2,
        });
        let messages = prepare_messages(&model, &[user("go"), assistant, failed, read]);
        let wire = convert_messages(&model, &messages, false);
        let blocks = wire[2].value["content"].as_array().unwrap();
        let kinds: Vec<&str> = blocks.iter().map(|block| block["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["tool_result", "tool_result", "image"], "{blocks:#?}");
        assert_eq!(blocks[0]["is_error"], true);
        assert!(blocks[0]["content"].as_array().unwrap().iter().all(|part| part["type"] == "text"), "{:#?}", blocks[0]);
        assert_eq!(blocks[0]["content"][1]["text"], HOISTED_IMAGE);
        assert_eq!(blocks[1]["tool_use_id"], "toolu_2");
        assert_eq!(blocks[2]["source"]["data"], "iVBORw0KGgo=");
    }

    #[test]
    fn rolling_tail_and_decimation_breakpoints_stay_within_four() {
        let model = claude("");
        let mut messages = Vec::new();
        for turn in 0..32 {
            messages.push(user(&format!("question {turn}")));
            messages.push(Message::Assistant(crate::types::AssistantMessage {
                content: vec![Content::Text { text: format!("answer {turn}"), text_signature: None }],
                api: Api::AnthropicMessages,
                provider: "anthropic".into(),
                model: "claude-opus-5-5".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                response_id: None,
                timestamp: 1,
            }));
        }
        messages.push(user("latest"));
        let mut wire = convert_messages(&model, &messages, false);
        let cache = json!({ "type": "ephemeral" });
        let system = vec![json!({ "type": "text", "text": "s", "cache_control": cache })];
        let tools = vec![json!({ "name": "t", "cache_control": cache })];
        apply_prompt_caching(&mut wire, &system, Some(&tools), Some(&cache));
        let marked: Vec<usize> = wire
            .iter()
            .enumerate()
            .filter(|(_, m)| m.value["content"].as_array().unwrap().iter().any(|b| b.get("cache_control").is_some()))
            .map(|(i, _)| i)
            .collect();
        // 33 user turns: tail (64) plus the checkpoint 3 turns back from it (index 58).
        assert_eq!(marked, vec![58, 64]);
    }

    #[test]
    fn head_breakpoints_sit_on_the_static_block_and_the_last_stable_one() {
        let cache = json!({ "type": "ephemeral" });
        let block = |text: &str| json!({ "type": "text", "text": text });
        let marked = |blocks: &[Value]| -> Vec<bool> { blocks.iter().map(|block| block.get("cache_control").is_some()).collect() };

        // A Flock worker: static, project, the batch's role block, then its own.
        let mut system = vec![block("static"), block("<project>"), block("# Your part"), block("<agent>\n@Roman")];
        let mut tools = vec![json!({ "name": "read" }), json!({ "name": "yield" })];
        apply_head_caching(&mut system, 0, Some(&mut tools), Some(&cache));
        assert_eq!(marked(&system), [true, false, true, false]);
        assert_eq!(marked(&tools), [false, false], "the system breakpoints cover the tools");

        // A lead: the static block, which every project shares, then the lead and project blocks.
        let mut system = vec![block("static"), block("# Agents"), block("<project>"), block("<agent>\n@Flock")];
        apply_head_caching(&mut system, 0, Some(&mut tools), Some(&cache));
        assert_eq!(marked(&system), [true, false, true, false]);

        // The lead with a subscription: billing and identity come first, and the identity's breakpoint goes.
        let mut identity = block("identity");
        identity["cache_control"] = cache.clone();
        let mut system = vec![block("billing"), identity, block("static"), block("<project>"), block("<agent>\n@Flock")];
        apply_head_caching(&mut system, 2, Some(&mut tools), Some(&cache));
        assert_eq!(marked(&system), [false, false, true, true, false]);
        assert_eq!(marked(&tools), [false, false]);

        // One stable block of the context's own: the last tool keeps the other breakpoint.
        let mut system = vec![block("billing"), block("identity"), block("summarize"), block("<agent>")];
        apply_head_caching(&mut system, 2, Some(&mut tools), Some(&cache));
        assert_eq!(marked(&system), [false, false, true, false]);
        assert_eq!(marked(&tools), [false, true]);
    }

    #[test]
    fn http_errors_end_with_classifiable_messages() {
        let (base, _requests) = serve(vec![(
            400,
            "application/json",
            br#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#
                .to_vec(),
        )]);
        let model = claude(&base);
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let (_, message) = collect(&AnthropicProvider, &model, &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        let error = message.error_message.unwrap();
        assert!(error.starts_with("HTTP 400: invalid_request_error: prompt is too long"), "{error}");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Overflow);

        let stream_error = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":1}}}\n\n\
            event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        let (base, _requests) = serve(vec![sse(stream_error)]);
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(crate::classify_error(None, message.error_message.as_deref().unwrap()), crate::ErrorClass::Retryable);

        let truncated = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\"}}\n\n";
        let (base, _requests) = serve(vec![sse(truncated)]);
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert!(message.error_message.unwrap().starts_with("stream_incomplete"));
    }

    #[test]
    fn mid_stream_drop_error_and_abort_before_message_delta_estimate_output_tokens() {
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let thinking = "t".repeat(1200);
        let text = "a".repeat(1600);
        // 1200 chars of tool input JSON: `{"path":"` (9) + 1189 'x' + `"}` (2) = 1200.
        let tool_json = format!("{{\"path\":\"{}\"}}", "x".repeat(1189));
        assert_eq!(tool_json.len(), 1200);
        let partial_stream = format!(
            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m1\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":1}}}}}}\n\n\
             event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}}}\n\n\
             event: content_block_delta\ndata: {}\n\n\
             event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
             event: content_block_delta\ndata: {}\n\n\
             event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":2,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read\",\"input\":{{}}}}}}\n\n\
             event: content_block_delta\ndata: {}\n\n",
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": thinking } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "text_delta", "text": text } }),
            json!({ "type": "content_block_delta", "index": 2, "delta": { "type": "input_json_delta", "partial_json": tool_json } }),
        );

        // 1. Mid-stream EOF before message_delta: 4000 streamed chars -> 1000 estimated output tokens (not 1).
        let (base, _requests) = serve(vec![sse(&partial_stream)]);
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert!(message.error_message.as_deref().unwrap().starts_with("stream_incomplete"));
        assert_eq!(message.usage.input, 500);
        assert_eq!(message.usage.output, 1000);
        assert!(message.usage.estimated);
        assert!(message.usage.cost.output > 0.0);

        // 2. Mid-stream SSE error event before message_delta: same estimate applies.
        let with_error = format!(
            "{partial_stream}event: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}}}\n\n"
        );
        let (base, _requests) = serve(vec![sse(&with_error)]);
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.usage.output, 1000);
        assert!(message.usage.estimated);

        // 3. Mid-stream abort before message_delta: estimates from what streamed so far.
        let abort_stream = format!(
            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"id\":\"m2\",\"usage\":{{\"input_tokens\":50,\"output_tokens\":1}}}}}}\n\n\
             event: content_block_start\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n\
             event: content_block_delta\ndata: {}\n\n\
             event: content_block_delta\ndata: {}\n\n",
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "b".repeat(800) } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "c".repeat(800) } }),
        );
        let (base, _requests) = serve(vec![sse(&abort_stream)]);
        let opts = StreamOptions::default();
        let abort = opts.abort.clone();
        let mut done = None;
        AnthropicProvider.stream(&claude(&base), &ctx, &opts, &api_key("k"), &mut |event| {
            match event {
                StreamEvent::Done(message) => done = Some(message),
                StreamEvent::TextDelta { .. } => abort.abort(),
                _ => {}
            }
            std::ops::ControlFlow::Continue(())
        });
        let aborted = done.unwrap();
        assert_eq!(aborted.stop_reason, StopReason::Aborted);
        assert_eq!(aborted.usage.output, 200);
        assert!(aborted.usage.estimated);

        // 4. Normal completion with message_delta keeps the authoritative output_tokens.
        let complete = format!(
            "{partial_stream}event: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"tool_use\"}},\"usage\":{{\"output_tokens\":42}}}}\n\n\
             event: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n"
        );
        let (base, _requests) = serve(vec![sse(&complete)]);
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::ToolUse);
        assert_eq!(message.usage.output, 42);
        assert!(!message.usage.estimated);
    }

    #[test]
    fn strict_rejection_retries_without_strict() {
        let ok = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":1}}}\n\n\
            event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n\
            event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (base, requests) = serve(vec![
            (
                400,
                "application/json",
                br#"{"type":"error","error":{"type":"invalid_request_error","message":"tools.0.strict: schema not supported"}}"#.to_vec(),
            ),
            sse(ok),
        ]);
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![tool("edit", true)] };
        let (_, message) = collect(&AnthropicProvider, &claude(&base), &ctx, &StreamOptions::default(), &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Stop);
        assert_eq!(requests.recv().unwrap().body["tools"][0]["strict"], true);
        assert!(requests.recv().unwrap().body["tools"][0].get("strict").is_none());
    }

    #[test]
    fn abort_before_and_during_the_stream() {
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let opts = StreamOptions::default();
        opts.abort.abort();
        let (_, message) = collect(&AnthropicProvider, &claude("http://127.0.0.1:9"), &ctx, &opts, &api_key("k"));
        assert_eq!(message.stop_reason, StopReason::Aborted);

        let (base, _requests) = serve(vec![sse(PARALLEL_TOOLS_SSE)]);
        let opts = StreamOptions::default();
        let abort = opts.abort.clone();
        let mut deltas = 0;
        let mut done = None;
        AnthropicProvider.stream(&claude(&base), &ctx, &opts, &api_key("k"), &mut |event| {
            match event {
                StreamEvent::Done(message) => done = Some(message),
                _ => {
                    deltas += 1;
                    abort.abort();
                }
            }
            std::ops::ControlFlow::Continue(())
        });
        assert_eq!(deltas, 1);
        assert_eq!(done.unwrap().stop_reason, StopReason::Aborted);
    }

    const SEARCH_SSE: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_s","usage":{"input_tokens":20,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":"I'll search for that."}}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\": \"rust latest"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" release\"}"}}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","title":"Rust Blog","url":"https://blog.rust-lang.org/","encrypted_content":"x","page_age":"2 days ago"},{"type":"web_search_result","title":"Releases","url":"https://github.com/rust-lang/rust/releases","encrypted_content":"y"}]}}

event: content_block_start
data: {"type":"content_block_start","index":3,"content_block":{"type":"text","text":"The latest stable is "}}

event: content_block_start
data: {"type":"content_block_start","index":4,"content_block":{"type":"text","text":"","citations":[]}}

event: content_block_delta
data: {"type":"content_block_delta","index":4,"delta":{"type":"citations_delta","citation":{"type":"web_search_result_location","url":"https://github.com/rust-lang/rust/releases","title":"Releases","encrypted_index":"e","cited_text":"Version 1.99.1 (2026-11-05)"}}}

event: content_block_delta
data: {"type":"content_block_delta","index":4,"delta":{"type":"text_delta","text":"1.99.1, released 2026-11-05"}}

event: content_block_start
data: {"type":"content_block_start","index":5,"content_block":{"type":"text","text":"."}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":9000,"output_tokens":120,"server_tool_use":{"web_search_requests":1}}}

event: message_stop
data: {"type":"message_stop"}

"#;

    #[test]
    fn web_search_sends_the_server_tool_and_returns_cited_text_sources_and_the_fee() {
        let (base, rx) = serve(vec![sse(SEARCH_SSE)]);
        let model = claude(&base);
        assert!(!AnthropicProvider.supports_web_search(&model), "a gateway needn't run server tools");
        assert!(AnthropicProvider.supports_web_search(&claude("")));
        let answer = AnthropicProvider.web_search(&model, " rust latest release ", &StreamOptions::default(), &api_key("k")).unwrap();
        let sent = rx.recv().unwrap();
        let tools = sent.body["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0], json!({ "type": "web_search_20250305", "name": "web_search", "max_uses": 3 }));
        assert_eq!(sent.body["messages"][0]["content"][0]["text"], "rust latest release");
        assert_eq!(sent.body["max_tokens"], 4096);
        assert!(sent.body["thinking"].is_null(), "no thinking on a search");

        assert_eq!(answer.queries, ["rust latest release"]);
        assert_eq!(answer.text, "The latest stable is 1.99.1, released 2026-11-05[2].");
        assert_eq!(answer.sources.len(), 2);
        assert_eq!(answer.sources[0].age.as_deref(), Some("2 days ago"));
        assert_eq!(answer.sources[1].quotes, ["Version 1.99.1 (2026-11-05)"]);
        assert_eq!((answer.usage.input, answer.usage.output), (9000, 120));
        // 9000 input at $3/M, 120 output at $15/M, one search at $0.01.
        assert!((answer.usage.cost.total - (0.027 + 0.0018 + 0.01)).abs() < 1e-9, "{}", answer.usage.cost.total);
    }

    #[test]
    fn a_failed_search_is_an_error() {
        let failed = r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"web_search_tool_result","tool_use_id":"s","content":{"type":"web_search_tool_result_error","error_code":"too_many_requests"}}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}

event: message_stop
data: {"type":"message_stop"}

"#;
        let (base, _rx) = serve(vec![sse(failed)]);
        let error = AnthropicProvider.web_search(&claude(&base), "q", &StreamOptions::default(), &api_key("k")).unwrap_err();
        assert_eq!(error, "the web search failed: too_many_requests");
    }
}
