//! One [`Provider`] per [`Api`], and the registry the agent picks them from.
//!
//! Slice 1 owns this module: `anthropic`, `openai_responses` (Codex is the
//! Responses wire with Codex shaping), `openai_chat` and `gemini`, each
//! registered in [`Providers::builtin`].
//!
//! The shared pieces live here: [`Turn`] accumulates the assistant message
//! and guarantees the single terminal `Done`; [`prepare_messages`] readies
//! history for replay (cross-model replay, orphaned tool calls); the effort
//! and budget helpers follow the catalog's thinking rules.

pub mod anthropic;
pub mod azure_responses;
pub mod bedrock;
pub mod bedrock_mantle;
pub mod code_assist;
pub mod copilot;
pub mod cursor;
pub mod deepseek_dsml;
pub mod devin;
pub mod eventstream;
pub mod factory_droid;
pub mod gemini;
pub mod gitlab_duo_agent;
pub mod loop_guard;
pub mod openai_chat;
pub mod openai_responses;
pub mod vertex;

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::ControlFlow,
    sync::{Arc, LazyLock},
    time::{SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

use crate::{
    http::Failure,
    types::{
        AbortSignal, Api, AssistantMessage, CacheRetention, Content, Context, Effort, Json, Message, Model, ResolvedAuth, StopReason,
        StreamEvent, StreamOptions, ToolResultMessage, Usage,
    },
};

/// `model` and `auth` as the request goes out: the credential's own host
/// over the model's base URL, and its headers after the model's (a header
/// set twice takes the credential's value). A credential base that is only
/// an origin (`https://api.eu.factory.ai`) keeps the model's path; one with
/// a path replaces the base URL whole. Then the provider's prepare hook
/// (`auth::hooks`) may fill base-URL placeholders, swap the token or carry
/// the credential in headers of its own. Every wire runs this (through
/// [`shape`]) before building a request.
pub fn with_auth<'a>(model: &'a Model, auth: &'a ResolvedAuth) -> anyhow::Result<(Cow<'a, Model>, Cow<'a, ResolvedAuth>)> {
    let prepare = crate::auth::hooks::prepare(&model.provider);
    if auth.base_url.is_none() && auth.headers.is_empty() && prepare.is_none() {
        return Ok((Cow::Borrowed(model), Cow::Borrowed(auth)));
    }
    let mut model = model.clone();
    if let Some(base) = &auth.base_url {
        let base = base.trim_end_matches('/');
        let (origin, path) = split_origin(base);
        model.base_url = if path.is_empty() { format!("{origin}{}", split_origin(&model.base_url).1) } else { base.to_owned() }.into();
    }
    for (name, value) in &auth.headers {
        set_header(&mut model.headers, name, value);
    }
    let Some(prepare) = prepare else { return Ok((Cow::Owned(model), Cow::Borrowed(auth))) };
    let api = serde_json::to_value(model.api).ok().and_then(|api| api.as_str().map(str::to_owned)).unwrap_or_default();
    let env = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let Some(prepared) = prepare(&api, &model.base_url, &auth.token, &env)? else {
        return Ok((Cow::Owned(model), Cow::Borrowed(auth)));
    };
    model.base_url = prepared.base_url.trim_end_matches('/').into();
    for (name, value) in &prepared.headers {
        set_header(&mut model.headers, name, value);
    }
    let mut auth = auth.clone();
    auth.token = prepared.token;
    if prepared.no_auth {
        auth.kind = crate::types::AuthKind::None;
        auth.token.clear();
    }
    Ok((Cow::Owned(model), Cow::Owned(auth)))
}

/// [`with_auth`] for a wire's `stream`; a credential that can't be used
/// ends the turn with why (one `Done`), and `None` comes back.
pub(crate) fn shape<'a>(
    model: &'a Model,
    auth: &'a ResolvedAuth,
    opts: &StreamOptions,
    sink: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
) -> Option<(Cow<'a, Model>, Cow<'a, ResolvedAuth>)> {
    match with_auth(model, auth) {
        Ok(shaped) => Some(shaped),
        Err(err) => {
            Turn::run(model, opts, sink, |_| Err(Ending::Error(format!("{err:#}"))));
            None
        }
    }
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
    headers.push((name.to_owned(), value.to_owned()));
}

/// `https://host:1/a/b` → (`https://host:1`, `/a/b`).
fn split_origin(url: &str) -> (&str, &str) {
    let start = url.find("://").map_or(0, |at| at + 3);
    match url[start..].find('/') {
        Some(at) => url.split_at(start + at),
        None => (url, ""),
    }
}

/// A stable per-installation id in UUID form (Claude device id, Codex
/// `x-codex-installation-id`), derived from the host and user names.
static INSTALL_ID: LazyLock<String> = LazyLock::new(|| {
    let host = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default();
    let user = std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default();
    let hash = sha256_hex(&format!("dove-install:{host}:{user}"));
    format!("{}-{}-4{}-a{}-{}", &hash[..8], &hash[8..12], &hash[13..16], &hash[17..20], &hash[20..32])
});

pub(crate) fn install_id() -> &'static str {
    &INSTALL_ID
}

pub trait Provider: Send + Sync {
    fn api(&self) -> Api;

    /// Blocking; call on a dedicated thread. Emits deltas and always ends
    /// with exactly one [`StreamEvent::Done`]. Returns early (`Done` with
    /// `StopReason::Aborted`) once `opts.abort` is set or `sink` returns
    /// `Break`.
    fn stream(
        &self,
        model: &Model,
        ctx: &Context,
        opts: &StreamOptions,
        auth: &ResolvedAuth,
        sink: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
    );

    /// The provider can search the web on its own servers for `model`
    /// ([`Self::web_search`]).
    fn supports_web_search(&self, _model: &Model) -> bool {
        false
    }

    /// Search the web for `query` and answer it from the results, in one
    /// blocking request; the error is the reason, for the model.
    fn web_search(&self, model: &Model, _query: &str, _opts: &StreamOptions, _auth: &ResolvedAuth) -> Result<crate::SearchAnswer, String> {
        Err(format!("{} offers no web search", model.provider))
    }
}

/// Providers by [`Api`].
#[derive(Clone, Default)]
pub struct Providers {
    by_api: HashMap<Api, Arc<dyn Provider>>,
}

impl Providers {
    /// Every provider dove ships.
    pub fn builtin() -> Self {
        let mut providers = Self::default();
        providers.register(Arc::new(anthropic::AnthropicProvider));
        providers.register(Arc::new(openai_responses::ResponsesProvider::openai()));
        providers.register(Arc::new(openai_responses::ResponsesProvider::codex()));
        providers.register(Arc::new(openai_chat::ChatProvider));
        providers.register(Arc::new(gemini::GeminiProvider));
        providers.register(Arc::new(factory_droid::FactoryDroidProvider));
        providers.register(Arc::new(code_assist::CodeAssistProvider::default()));
        providers.register(Arc::new(vertex::VertexProvider));
        providers.register(Arc::new(bedrock::BedrockProvider::default()));
        providers.register(Arc::new(azure_responses::AzureResponsesProvider));
        providers.register(Arc::new(gitlab_duo_agent::GitLabDuoAgentProvider::default()));
        providers.register(Arc::new(cursor::CursorProvider));
        providers.register(Arc::new(devin::DevinProvider));
        providers
    }

    /// Add `provider`, replacing any earlier one for the same API (tests
    /// register fakes this way).
    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        self.by_api.insert(provider.api(), provider);
    }

    /// `None` when no provider speaks `api`.
    pub fn get(&self, api: Api) -> Option<&dyn Provider> {
        self.by_api.get(&api).map(|provider| &**provider)
    }
}

// ----- the streamed turn -------------------------------------------------

/// How a stream that produced no normal stop ended.
#[derive(Debug)]
pub(crate) enum Ending {
    Aborted,
    Error(String),
}

impl From<Failure> for Ending {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Aborted => Self::Aborted,
            other => Self::Error(other.message()),
        }
    }
}

/// The assistant message being streamed plus its sink. Every provider runs
/// its request inside [`Turn::run`], which emits the one `Done`.
pub(crate) struct Turn<'a> {
    pub msg: AssistantMessage,
    /// Raw argument JSON per tool-call block, parsed at the end.
    partial_args: HashMap<usize, String>,
    sink: &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
    abort: &'a AbortSignal,
    broken: bool,
    /// The thinking-loop guard, unless the model goes unguarded.
    guard: Option<StreamGuard>,
    /// Why the reply was cut short as a loop: the error it ends with.
    looped: Option<String>,
    /// Characters streamed (text, reasoning, tool arguments): the output
    /// estimate when the provider never reports usage.
    streamed: usize,
}

/// The guard's two detectors and when each listens: reasoning until visible
/// text starts, text until a tool call starts.
struct StreamGuard {
    thinking: loop_guard::LoopDetector,
    text: loop_guard::LoopDetector,
    thinking_armed: bool,
    text_armed: bool,
    text_started: bool,
}

impl<'a> Turn<'a> {
    fn new_guard(model: &Model) -> Option<StreamGuard> {
        match loop_guard::loop_guard_level(model) {
            loop_guard::LoopGuardLevel::Off => None,
            level => {
                let semantic = level == loop_guard::LoopGuardLevel::Semantic;
                Some(StreamGuard {
                    thinking: loop_guard::LoopDetector::new(semantic),
                    text: loop_guard::LoopDetector::new(semantic),
                    thinking_armed: true,
                    text_armed: true,
                    text_started: false,
                })
            }
        }
    }

    pub fn new(model: &Model, abort: &'a AbortSignal, sink: &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>) -> Self {
        Self {
            msg: AssistantMessage {
                content: Vec::new(),
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                response_id: None,
                timestamp: now_ms(),
            },
            partial_args: HashMap::new(),
            sink,
            abort,
            broken: false,
            guard: Self::new_guard(model),
            looped: None,
            streamed: 0,
        }
    }

    /// Clear accumulated content, usage, response metadata, and loop-guard
    /// state before retrying a failed or empty stream attempt in-place.
    pub fn reset_for_retry(&mut self, model: &Model) {
        self.msg.content.clear();
        self.msg.usage = Usage::default();
        self.msg.response_id = None;
        self.partial_args.clear();
        self.guard = Self::new_guard(model);
        self.looped = None;
        self.streamed = 0;
    }

    /// Run `body` and emit the single terminal `Done` from its outcome.
    /// Usage is priced with the model's pricing; a provider-reported cost
    /// (OpenRouter) set by `body` afterwards wins through `reported_cost`.
    pub fn run(
        model: &Model,
        opts: &StreamOptions,
        sink: &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
        body: impl FnOnce(&mut Turn<'_>) -> Result<StopReason, Ending>,
    ) {
        let mut turn = Turn::new(model, &opts.abort, sink);
        let outcome = if opts.abort.is_aborted() { Err(Ending::Aborted) } else { body(&mut turn) };
        turn.finish(model, outcome, None);
    }

    /// Like [`Turn::run`], with `body` also returning an authoritative cost.
    pub fn run_with_cost(
        model: &Model,
        opts: &StreamOptions,
        sink: &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
        body: impl FnOnce(&mut Turn<'_>, &mut Option<f64>) -> Result<StopReason, Ending>,
    ) {
        let mut turn = Turn::new(model, &opts.abort, sink);
        let mut reported = None;
        let outcome = if opts.abort.is_aborted() { Err(Ending::Aborted) } else { body(&mut turn, &mut reported) };
        turn.finish(model, outcome, reported);
    }

    fn finish(mut self, model: &Model, outcome: Result<StopReason, Ending>, reported_cost: Option<f64>) {
        self.finalize_tool_arguments();
        let outcome = match outcome {
            Ok(_) | Err(Ending::Error(_)) if self.cancelled() => Err(Ending::Aborted),
            Ok(stop) => {
                // The trailing paragraph may complete a loop.
                if self.looped.is_none()
                    && let Some(guard) = &mut self.guard
                {
                    let thinking = if guard.thinking_armed { guard.thinking.flush() } else { None };
                    let text = if guard.text_armed { guard.text.flush() } else { None };
                    if let Some(detail) = thinking.or(text) {
                        self.trip(&detail);
                    }
                }
                Ok(stop)
            }
            other => other,
        };
        let outcome = match (&self.looped, outcome) {
            (_, Err(Ending::Aborted)) => Err(Ending::Aborted),
            (Some(error), _) => {
                // Degenerate output is replay garbage: none of it is kept.
                self.msg.content.clear();
                Err(Ending::Error(error.clone()))
            }
            (None, outcome) => outcome,
        };
        match outcome {
            Ok(stop) => self.msg.stop_reason = stop,
            Err(Ending::Aborted) => {
                self.msg.stop_reason = StopReason::Aborted;
                self.msg.error_message = Some("aborted".to_owned());
            }
            Err(Ending::Error(message)) => {
                self.msg.stop_reason = StopReason::Error;
                self.msg.error_message = Some(message);
            }
        }
        // Cut short before the provider's usage arrived (a loop, a stop, a
        // broken stream): what streamed was still generated, and billed.
        let usage = &mut self.msg.usage;
        if usage.input + usage.output + usage.cache_read + usage.cache_write == 0 && self.streamed > 0 {
            usage.output = self.streamed.div_ceil(4) as u64;
            usage.estimated = true;
        }
        crate::price(model, &mut self.msg.usage);
        if let Some(total) = reported_cost {
            apply_reported_cost(&mut self.msg.usage, total);
        }
        let _ = (self.sink)(StreamEvent::Done(self.msg));
    }

    /// The caller aborted or the sink asked to stop.
    pub fn cancelled(&self) -> bool {
        self.broken || self.abort.is_aborted()
    }

    /// `Err(Aborted)` once cancelled, `Err(Error)` once the reply looped;
    /// providers call it after every event.
    pub fn check(&self) -> Result<(), Ending> {
        if self.cancelled() {
            return Err(Ending::Aborted);
        }
        match &self.looped {
            Some(error) => Err(Ending::Error(error.clone())),
            None => Ok(()),
        }
    }

    /// The guard saw a loop (`detail`): the reply ends at the next
    /// [`Self::check`], as a retryable error with no content.
    fn trip(&mut self, detail: &str) {
        log::warn!("thinking loop detected ({detail}); cutting the reply short");
        self.looped.get_or_insert_with(|| {
            format!(
                "{}: the model repeated near-identical content ({detail}). Treating as a stream stall and retrying.",
                loop_guard::LOOP_MARKER
            )
        });
    }

    /// The server ended the generation as degenerate repetition (`detail`,
    /// its finish fields): like a tripped guard, nothing of it is kept.
    pub fn repetition_stop(&mut self, detail: &str) {
        self.looped.get_or_insert_with(|| format!("{}: {detail}", loop_guard::REPETITION_STOP_MARKER));
    }

    fn emit(&mut self, event: StreamEvent) {
        if self.broken {
            return;
        }
        if (self.sink)(event).is_break() {
            self.broken = true;
        }
    }

    pub fn start_text(&mut self) -> usize {
        self.flush_thinking_guard();
        self.msg.content.push(Content::Text { text: String::new(), text_signature: None });
        self.msg.content.len() - 1
    }

    /// A reasoning block ended (text or a tool call follows): its trailing
    /// paragraph is checked.
    fn flush_thinking_guard(&mut self) {
        let hit = match &mut self.guard {
            Some(guard) if guard.thinking_armed && !guard.text_started => guard.thinking.flush(),
            _ => None,
        };
        if let Some(detail) = hit {
            self.trip(&detail);
        }
    }

    pub fn start_thinking(&mut self) -> usize {
        self.msg.content.push(Content::Thinking { thinking: String::new(), thinking_signature: None });
        self.msg.content.len() - 1
    }

    pub fn push_redacted_thinking(&mut self, data: String) -> usize {
        self.msg.content.push(Content::RedactedThinking { data });
        self.msg.content.len() - 1
    }

    pub fn start_tool_call(&mut self, id: String, name: String) -> usize {
        self.flush_thinking_guard();
        if let Some(guard) = &mut self.guard {
            guard.text_armed = false;
        }
        self.msg.content.push(Content::ToolCall {
            id: id.clone(),
            name: name.clone(),
            arguments: Json::Object(Default::default()),
            thought_signature: None,
        });
        let index = self.msg.content.len() - 1;
        self.partial_args.insert(index, String::new());
        self.emit(StreamEvent::ToolCallStart { index, id, name });
        index
    }

    /// Append to a text or thinking block (whichever `index` is).
    pub fn delta(&mut self, index: usize, delta: &str) {
        if delta.is_empty() {
            return;
        }
        self.streamed += delta.chars().count();
        let hit = match self.msg.content.get_mut(index) {
            Some(Content::Text { text, .. }) => {
                text.push_str(delta);
                self.emit(StreamEvent::TextDelta { index, delta: delta.to_owned() });
                self.guard.as_mut().and_then(|guard| {
                    guard.thinking_armed = false;
                    guard.text_started = true;
                    if guard.text_armed { guard.text.push(delta) } else { None }
                })
            }
            Some(Content::Thinking { thinking, .. }) => {
                thinking.push_str(delta);
                self.emit(StreamEvent::ThinkingDelta { index, delta: delta.to_owned() });
                self.guard.as_mut().and_then(|guard| {
                    if guard.text_started {
                        return None;
                    }
                    guard.thinking_armed = true;
                    guard.thinking.push(delta)
                })
            }
            _ => None,
        };
        if let Some(detail) = hit {
            self.trip(&detail);
        }
    }

    pub fn tool_delta(&mut self, index: usize, partial_json: &str) {
        if partial_json.is_empty() {
            return;
        }
        if let Some(buffer) = self.partial_args.get_mut(&index) {
            buffer.push_str(partial_json);
            self.streamed += partial_json.chars().count();
            self.emit(StreamEvent::ToolCallDelta { index, partial_json: partial_json.to_owned() });
        }
    }

    /// Replace a tool call's arguments with an already-complete value (the
    /// streamed buffer is discarded). Emits the JSON as one delta when
    /// nothing streamed yet, so consumers see the arguments.
    pub fn set_tool_arguments(&mut self, index: usize, arguments: Json) {
        let streamed = self.partial_args.remove(&index).is_some_and(|buffer| !buffer.is_empty());
        if !streamed {
            let text = arguments.to_string();
            self.streamed += text.chars().count();
            self.emit(StreamEvent::ToolCallDelta { index, partial_json: text });
        }
        if let Some(Content::ToolCall { arguments: slot, .. }) = self.msg.content.get_mut(index) {
            *slot = arguments;
        }
    }

    /// The raw arguments streamed so far for a tool call.
    pub fn tool_buffer(&self, index: usize) -> Option<&str> {
        self.partial_args.get(&index).map(String::as_str)
    }

    /// Characters streamed so far (text, reasoning, tool arguments).
    pub fn streamed_chars(&self) -> usize {
        self.streamed
    }

    pub fn has_tool_calls(&self) -> bool {
        self.msg.content.iter().any(|block| matches!(block, Content::ToolCall { .. }))
    }

    /// Text or tool output worth acting on.
    pub fn has_visible_content(&self) -> bool {
        self.msg.content.iter().any(|block| match block {
            Content::Text { text, .. } => !text.trim().is_empty(),
            Content::Thinking { thinking, .. } => !thinking.trim().is_empty(),
            Content::ToolCall { .. } | Content::Image { .. } => true,
            Content::RedactedThinking { .. } => false,
        })
    }

    fn finalize_tool_arguments(&mut self) {
        for (index, raw) in std::mem::take(&mut self.partial_args) {
            if let Some(Content::ToolCall { arguments, .. }) = self.msg.content.get_mut(index) {
                *arguments = parse_tool_arguments(&raw);
            }
        }
    }
}

/// Tool-call arguments from their streamed JSON: `{}` when empty, the raw
/// text as a JSON string when it does not parse (the tool then reports the
/// malformed input instead of running with guessed arguments).
pub(crate) fn parse_tool_arguments(raw: &str) -> Json {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Json::Object(Default::default());
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| Json::String(raw.to_owned()))
}

/// Scale the priced components to a provider-reported total.
fn apply_reported_cost(usage: &mut Usage, total: f64) {
    if !total.is_finite() || total < 0.0 {
        return;
    }
    let cost = &mut usage.cost;
    if cost.total.is_finite() && cost.total > 0.0 {
        let scale = total / cost.total;
        cost.input *= scale;
        cost.output *= scale;
        cost.cache_read *= scale;
        cost.cache_write *= scale;
    } else {
        cost.input = total;
        cost.output = 0.0;
        cost.cache_read = 0.0;
        cost.cache_write = 0.0;
    }
    cost.total = total;
}

// ----- shared request helpers --------------------------------------------

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as i64).unwrap_or_default()
}

/// A random RFC 4122 version-4 UUID.
pub(crate) fn uuid_v4() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex(&bytes);
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn sha256_hex(input: &str) -> String {
    hex(&Sha256::digest(input.as_bytes()))
}

/// `base` with `path` appended, or `fallback` when `base` is empty.
pub(crate) fn endpoint(base: &str, fallback: &str, path: &str) -> String {
    let base = base.trim();
    let base = if base.is_empty() { fallback } else { base };
    format!("{}{path}", base.trim_end_matches('/'))
}

/// The model's headers plus `extra`, later entries replacing earlier ones
/// case-insensitively.
pub(crate) fn merge_headers(model: &Model, extra: Vec<(String, String)>) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::with_capacity(model.headers.len() + extra.len());
    for (name, value) in extra.into_iter().chain(model.headers.iter().cloned()) {
        if let Some(slot) = headers.iter_mut().find(|(existing, _)| existing.eq_ignore_ascii_case(&name)) {
            slot.1 = value;
        } else {
            headers.push((name, value));
        }
    }
    headers
}

/// `opts.cache`, overridden by `DOVE_CACHE_RETENTION=none|short|long`.
pub(crate) fn cache_retention(opts: &StreamOptions) -> CacheRetention {
    match std::env::var("DOVE_CACHE_RETENTION").ok().as_deref().map(str::trim) {
        Some("none") => CacheRetention::None,
        Some("short") => CacheRetention::Short,
        Some("long") => CacheRetention::Long,
        _ => opts.cache,
    }
}

const EFFORT_ORDER: [Effort; 6] = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max];

pub(crate) fn effort_index(effort: Effort) -> usize {
    EFFORT_ORDER.iter().position(|candidate| *candidate == effort).unwrap_or(0)
}

pub(crate) fn effort_str(effort: Effort) -> &'static str {
    match effort {
        Effort::Minimal => "minimal",
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::XHigh => "xhigh",
        Effort::Max => "max",
    }
}

/// The requested effort clamped to what the model accepts: the highest
/// supported level at or below the request, else the lowest. `None` when
/// thinking is off or the model has no reasoning control.
pub(crate) fn resolve_effort(model: &Model, requested: Option<Effort>) -> Option<Effort> {
    let requested = requested?;
    let spec = model.thinking.as_ref()?;
    if spec.efforts.is_empty() || spec.efforts.contains(&requested) {
        return Some(requested);
    }
    spec.efforts.iter().copied().filter(|effort| *effort <= requested).max().or_else(|| spec.efforts.iter().copied().min())
}

/// The thinking budget for `effort`: the model's table, else `defaults`.
pub(crate) fn thinking_budget(model: &Model, effort: Effort, defaults: &[u32; 6]) -> u32 {
    let index = effort_index(effort);
    model.thinking.as_ref().and_then(|spec| spec.budgets).map_or(defaults[index], |budgets| budgets[index])
}

/// Text that replaces a thinking block the target cannot replay natively:
/// bare prose for Claude, whose classifier rejects wrapped reasoning; a
/// `<thinking>` block for everyone else.
pub(crate) fn demote_thinking(model: &Model, thinking: &str) -> String {
    if model.id.to_lowercase().contains("claude") { thinking.to_owned() } else { format!("<thinking>\n{thinking}\n</thinking>") }
}

/// Whether `msg` came from this exact model on this provider and API.
pub(crate) fn same_model(msg: &AssistantMessage, model: &Model) -> bool {
    msg.api == model.api && msg.provider == model.provider && msg.model == model.id
}

/// Whether `model`'s provider keeps a prompt in its cache through a pause
/// on its own, so re-sending it to keep it warm only costs. DeepSeek caches
/// every prefix on disk automatically and keeps it for hours (its API docs:
/// "cleared within a few hours to a few days"); a refresh there is a whole
/// request (with reasoning the provider may finish and bill even though the
/// reply is dropped) that buys nothing. Anthropic-style caches lapse after
/// five minutes unread, which is what keeping warm is for.
pub fn prompt_cache_outlives_pauses(model: &Model) -> bool {
    model.id.to_lowercase().contains("deepseek")
}

/// Whether a request at another reasoning effort (or with thinking switched)
/// changes the very start of `model`'s prompt, so none of the conversation
/// is read from the provider's cache. DeepSeek V4's prompt encoding
/// (`encoding_dsv4.py` in the model repo, vLLM's `deepseek_v4_encoding.py`)
/// writes the effort's instruction before the first message ("Reasoning
/// Effort: Absolute maximum…" for `high`, another for `max`, nothing for
/// `low`), and thinking on or off changes how every assistant turn renders.
pub fn effort_opens_prompt(model: &Model) -> bool {
    model.id.to_lowercase().contains("deepseek")
}

/// A tool-call id restricted to `[A-Za-z0-9_-]` and `max_len` characters.
/// Valid ids pass through; others keep their call part (before `|`, the
/// Responses item separator) when it fits, else become `prefix` + a stable
/// hash, so a call and its result always map to the same id.
pub(crate) fn normalize_tool_id(id: &str, max_len: usize, prefix: &str) -> String {
    let valid = |candidate: &str| {
        !candidate.is_empty()
            && candidate.len() <= max_len
            && candidate.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    };
    if valid(id) {
        return id.to_owned();
    }
    let call = id.split(['|', '\n']).next().unwrap_or_default();
    let sanitized: String = call.chars().map(|ch| if ch.is_ascii_alphanumeric() || ch == '-' { ch } else { '_' }).collect();
    if valid(&sanitized) {
        return sanitized;
    }
    let hash = &sha256_hex(id)[..24];
    let mut normalized = format!("{prefix}{hash}");
    normalized.truncate(max_len);
    normalized
}

/// History repair, the part every API shares:
/// - assistant turns that ended in error/abort keep their completed blocks
///   but lose the last block's signature (it may be partial), and empty ones
///   are dropped;
/// - thinking, text and tool signatures from another model are removed
///   (each provider then demotes or replays per its own rules);
/// - a tool call without a result gets a synthetic `"No result provided"`
///   error result before the next turn;
/// - a tool result without a preceding call becomes a user text note.
pub(crate) fn prepare_messages(model: &Model, messages: &[Message]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    // Calls of the latest assistant turn still waiting for results.
    let mut pending: Vec<(String, String)> = Vec::new();
    let mut known_calls: HashSet<String> = HashSet::new();
    let flush_pending = |out: &mut Vec<Message>, pending: &mut Vec<(String, String)>| {
        for (id, name) in pending.drain(..) {
            out.push(Message::ToolResult(ToolResultMessage {
                tool_call_id: id,
                tool_name: name,
                content: vec![Content::Text { text: "No result provided".into(), text_signature: None }],
                is_error: true,
                timestamp: now_ms(),
            }));
        }
    };
    for message in messages {
        match message {
            Message::User(_) => {
                flush_pending(&mut out, &mut pending);
                out.push(message.clone());
            }
            Message::Assistant(assistant) => {
                flush_pending(&mut out, &mut pending);
                // Anthropic verifies its signatures across models of one
                // deployment, so those replay; elsewhere only the same model's.
                let same = same_model(assistant, model)
                    || (model.api == Api::AnthropicMessages
                        && assistant.api == Api::AnthropicMessages
                        && assistant.provider == model.provider);
                let interrupted = matches!(assistant.stop_reason, StopReason::Error | StopReason::Aborted);
                let last = assistant.content.len().saturating_sub(1);
                let mut content = Vec::with_capacity(assistant.content.len());
                for (index, block) in assistant.content.iter().enumerate() {
                    let untrusted = !same || (interrupted && index == last);
                    let mut block = block.clone();
                    match &mut block {
                        Content::Thinking { thinking, thinking_signature } => {
                            if untrusted {
                                *thinking_signature = None;
                            }
                            if thinking.trim().is_empty() && thinking_signature.is_none() {
                                continue;
                            }
                        }
                        Content::RedactedThinking { .. } if untrusted => continue,
                        Content::Text { text_signature, .. } if untrusted => *text_signature = None,
                        Content::ToolCall { thought_signature, .. } if !same => *thought_signature = None,
                        _ => {}
                    }
                    content.push(block);
                }
                if content.is_empty() {
                    continue;
                }
                for block in &content {
                    if let Content::ToolCall { id, name, .. } = block {
                        pending.push((id.clone(), name.clone()));
                        known_calls.insert(id.clone());
                    }
                }
                out.push(Message::Assistant(AssistantMessage { content, ..assistant.clone() }));
            }
            Message::ToolResult(result) => {
                if let Some(position) = pending.iter().position(|(id, _)| *id == result.tool_call_id) {
                    pending.remove(position);
                    out.push(message.clone());
                } else if !known_calls.contains(&result.tool_call_id) {
                    let text: Vec<&str> = result
                        .content
                        .iter()
                        .filter_map(|block| match block {
                            Content::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    let note = format!(
                        "[Previous {} result; call_id={}]: {}",
                        if result.tool_name.is_empty() { "tool" } else { &result.tool_name },
                        result.tool_call_id,
                        text.join("\n")
                    );
                    out.push(Message::User(crate::types::UserMessage {
                        content: vec![Content::Text { text: note, text_signature: None }],
                        timestamp: result.timestamp,
                    }));
                }
            }
        }
    }
    out
}

/// Text of a tool result's text blocks, joined with newlines.
pub(crate) fn result_text(result: &ToolResultMessage) -> String {
    let parts: Vec<&str> = result
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    parts.join("\n")
}

/// The placeholder for images a text-only model cannot see.
pub(crate) const IMAGE_OMITTED: &str = "(image omitted: model does not support images)";

#[cfg(test)]
pub(crate) mod test_support {
    //! Recorded-fixture helpers: a loopback HTTP server that answers each
    //! request with canned bytes, a model template and a stream collector.

    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
    };

    use super::*;
    use crate::types::{AuthKind, Compat, Pricing};

    /// What the fake server saw.
    pub struct Recorded {
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Json,
        /// The body's bytes, for wires that don't send JSON.
        pub raw: Vec<u8>,
    }

    impl Recorded {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
        }
    }

    /// Serve `responses` (status, content type, body) to consecutive
    /// requests on a loopback port; returns the base URL and a receiver of
    /// what each request carried.
    pub fn serve(responses: Vec<(u16, &'static str, Vec<u8>)>) -> (String, mpsc::Receiver<Recorded>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for (status, content_type, response) in responses {
                let Ok((mut stream, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let path = request_line.split_whitespace().nth(1).unwrap_or_default().to_owned();
                let mut headers = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        let (name, value) = (name.trim().to_owned(), value.trim().to_owned());
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.parse().unwrap();
                        }
                        headers.push((name, value));
                    }
                }
                let mut raw = vec![0; length];
                reader.read_exact(&mut raw).unwrap();
                let body = serde_json::from_slice(&raw).unwrap_or(Json::Null);
                let _ = tx.send(Recorded { path, headers, body, raw });
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    response.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&response);
                let _ = stream.flush();
            }
        });
        (format!("http://{address}"), rx)
    }

    /// One SSE response.
    pub fn sse(body: &str) -> (u16, &'static str, Vec<u8>) {
        (200, "text/event-stream", body.as_bytes().to_vec())
    }

    pub fn model(api: Api, provider: &str, id: &str, base_url: &str) -> Model {
        Model {
            provider: provider.into(),
            id: id.into(),
            name: id.into(),
            api,
            base_url: base_url.into(),
            context_window: 200_000,
            max_tokens: 64_000,
            images: true,
            thinking: None,
            pricing: Pricing { input: 3.0, output: 15.0, cache_read: 0.3, cache_write: 3.75 },
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    pub fn api_key(token: &str) -> ResolvedAuth {
        ResolvedAuth { kind: AuthKind::ApiKey, token: token.into(), ..Default::default() }
    }

    pub fn user(text: &str) -> Message {
        Message::User(crate::types::UserMessage { content: vec![Content::Text { text: text.into(), text_signature: None }], timestamp: 1 })
    }

    /// Stream one turn; returns every delta event and the final message.
    pub fn collect(
        provider: &dyn Provider,
        model: &Model,
        ctx: &Context,
        opts: &StreamOptions,
        auth: &ResolvedAuth,
    ) -> (Vec<StreamEvent>, AssistantMessage) {
        let mut events = Vec::new();
        provider.stream(model, ctx, opts, auth, &mut |event| {
            events.push(event);
            ControlFlow::Continue(())
        });
        let dones = events.iter().filter(|event| matches!(event, StreamEvent::Done(_))).count();
        assert_eq!(dones, 1, "exactly one Done");
        let Some(StreamEvent::Done(message)) = events.pop() else { panic!("Done must be last") };
        (events, message)
    }

    /// Concatenated text deltas.
    pub fn text_of(events: &[StreamEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                StreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{test_support::*, *};
    use crate::types::{ThinkingMode, ThinkingSpec, UserMessage};

    #[test]
    fn credentials_bring_their_host_and_headers() {
        let mut base = model(Api::OpenAiChat, "factory-droid", "m", "https://api.factory.ai/api/llm/o/v1");
        base.headers = vec![("Copilot-Integration-Id".into(), "copilot-developer-cli".into())];
        let shaped = |model: &Model, auth: &ResolvedAuth| with_auth(model, auth).unwrap().0.into_owned();
        assert!(matches!(with_auth(&base, &api_key("k")).unwrap(), (Cow::Borrowed(_), Cow::Borrowed(_))));
        let auth = ResolvedAuth {
            base_url: Some("https://api.eu.factory.ai/".into()),
            headers: vec![("copilot-integration-id".into(), "copilot-chat".into()), ("X-Extra".into(), "1".into())],
            ..api_key("k")
        };
        let eu = shaped(&base, &auth);
        assert_eq!(eu.base_url.as_ref(), "https://api.eu.factory.ai/api/llm/o/v1");
        assert_eq!(
            eu.headers,
            vec![("copilot-integration-id".to_owned(), "copilot-chat".to_owned()), ("X-Extra".to_owned(), "1".to_owned())]
        );
        let whole = ResolvedAuth { base_url: Some("https://gateway.example/v1/acct/gw/compat".into()), ..api_key("k") };
        assert_eq!(shaped(&base, &whole).base_url.as_ref(), "https://gateway.example/v1/acct/gw/compat");
        let empty = model(Api::OpenAiChat, "copilot", "m", "");
        let host = ResolvedAuth { base_url: Some("https://api.githubcopilot.com".into()), ..api_key("k") };
        assert_eq!(shaped(&empty, &host).base_url.as_ref(), "https://api.githubcopilot.com");
    }

    #[test]
    fn builtin_registers_every_api() {
        let providers = Providers::builtin();
        for api in [
            Api::AnthropicMessages,
            Api::OpenAiResponses,
            Api::OpenAiCodexResponses,
            Api::OpenAiChat,
            Api::GoogleGenerativeAi,
            Api::FactoryDroidAgent,
            Api::GoogleGeminiCli,
            Api::GoogleVertex,
            Api::BedrockConverseStream,
            Api::AzureOpenAiResponses,
            Api::GitlabDuoAgent,
            Api::CursorAgent,
            Api::DevinAgent,
        ] {
            assert_eq!(providers.get(api).map(|provider| provider.api()), Some(api));
        }
    }

    #[test]
    fn efforts_clamp_to_the_model_ladder() {
        let mut model = model(Api::AnthropicMessages, "anthropic", "claude", "");
        assert_eq!(resolve_effort(&model, Some(Effort::High)), None);
        model.thinking = Some(ThinkingSpec {
            mode: ThinkingMode::AnthropicAdaptive,
            efforts: vec![Effort::Low, Effort::Medium, Effort::High],
            budgets: None,
        });
        assert_eq!(resolve_effort(&model, None), None);
        assert_eq!(resolve_effort(&model, Some(Effort::Medium)), Some(Effort::Medium));
        assert_eq!(resolve_effort(&model, Some(Effort::Max)), Some(Effort::High));
        assert_eq!(resolve_effort(&model, Some(Effort::Minimal)), Some(Effort::Low));
    }

    #[test]
    fn tool_ids_normalize_stably() {
        assert_eq!(normalize_tool_id("toolu_01AbC", 64, "toolu_"), "toolu_01AbC");
        assert_eq!(normalize_tool_id("call_abc|fc_123", 64, "toolu_"), "call_abc");
        let long = "x".repeat(80);
        let normalized = normalize_tool_id(&long, 40, "call_");
        assert!(normalized.starts_with("call_") && normalized.len() <= 40);
        assert_eq!(normalized, normalize_tool_id(&long, 40, "call_"));
    }

    #[test]
    fn prepare_repairs_tool_pairs_and_strips_foreign_signatures() {
        let model = model(Api::AnthropicMessages, "anthropic", "claude-a", "");
        let assistant = |provider: &str, model_id: &str, stop: StopReason, content: Vec<Content>| {
            Message::Assistant(AssistantMessage {
                content,
                api: Api::AnthropicMessages,
                provider: provider.into(),
                model: model_id.into(),
                usage: Usage::default(),
                stop_reason: stop,
                error_message: None,
                response_id: None,
                timestamp: 1,
            })
        };
        let thinking = |sig: &str| Content::Thinking { thinking: "hmm".into(), thinking_signature: Some(sig.into()) };
        let call = |id: &str| Content::ToolCall { id: id.into(), name: "read".into(), arguments: json!({}), thought_signature: None };
        let messages = vec![
            user("hi"),
            assistant("zai", "glm", StopReason::ToolUse, vec![thinking("foreign"), call("a")]),
            user("again"),
            assistant("anthropic", "claude-a", StopReason::Aborted, vec![thinking("own"), thinking("partial")]),
            Message::ToolResult(ToolResultMessage {
                tool_call_id: "ghost".into(),
                tool_name: "read".into(),
                content: vec![Content::Text { text: "data".into(), text_signature: None }],
                is_error: false,
                timestamp: 2,
            }),
            assistant("anthropic", "claude-a", StopReason::Error, vec![]),
        ];
        let prepared = prepare_messages(&model, &messages);
        assert_eq!(prepared.len(), 6, "{prepared:#?}");
        let Message::Assistant(first) = &prepared[1] else { panic!() };
        assert_eq!(first.content[0], Content::Thinking { thinking: "hmm".into(), thinking_signature: None });
        let Message::ToolResult(synthetic) = &prepared[2] else { panic!("synthetic result") };
        assert!(synthetic.is_error && synthetic.tool_call_id == "a");
        let Message::Assistant(aborted) = &prepared[4] else { panic!() };
        assert_eq!(aborted.content[0], thinking("own"));
        assert_eq!(aborted.content[1], Content::Thinking { thinking: "hmm".into(), thinking_signature: None });
        let Message::User(UserMessage { content, .. }) = &prepared[5] else { panic!("orphan note") };
        assert!(matches!(&content[0], Content::Text { text, .. } if text.starts_with("[Previous read result; call_id=ghost]")));
    }

    #[test]
    fn sink_break_ends_with_one_aborted_done() {
        let model = model(Api::OpenAiChat, "test", "m", "");
        let opts = StreamOptions::default();
        let mut events = Vec::new();
        let mut sink = |event: StreamEvent| {
            events.push(event);
            ControlFlow::Break(())
        };
        Turn::run(&model, &opts, &mut sink, |turn| {
            let index = turn.start_text();
            turn.delta(index, "a");
            turn.check()?;
            turn.delta(index, "b");
            Ok(StopReason::Stop)
        });
        assert_eq!(events.len(), 2);
        let StreamEvent::Done(message) = &events[1] else { panic!() };
        assert_eq!(message.stop_reason, StopReason::Aborted);
    }

    /// A user message's image (a dove attachment) reaches every wire format
    /// as that format's image block.
    #[test]
    fn attached_images_reach_every_wire_format() {
        let message = Message::User(UserMessage {
            content: vec![
                Content::Text { text: "What is this?".into(), text_signature: None },
                Content::Text { text: "[Attached image: C:/shot.png]".into(), text_signature: None },
                Content::Image { data: "iVBORw0KGgo=".into(), mime_type: "image/png".into() },
            ],
            timestamp: 1,
        });
        let providers = Providers::builtin();
        let data_url = "data:image/png;base64,iVBORw0KGgo=";
        for (api, provider_id) in [
            (Api::AnthropicMessages, "anthropic"),
            (Api::OpenAiResponses, "openai"),
            (Api::OpenAiChat, "openrouter"),
            (Api::GoogleGenerativeAi, "google"),
        ] {
            let (base, requests) = serve(vec![(400, "application/json", br#"{"error":{"message":"bad request"}}"#.to_vec())]);
            let model = model(api, provider_id, "vision-model", &base);
            let ctx = Context { system: vec!["sys".into()], messages: vec![message.clone()], tools: Vec::new() };
            let (_, done) = collect(providers.get(api).unwrap(), &model, &ctx, &StreamOptions::default(), &api_key("k"));
            assert_eq!(done.stop_reason, StopReason::Error, "{api:?}");
            let body = requests.recv().unwrap().body;
            let blocks: Vec<Json> = match api {
                Api::AnthropicMessages => body["messages"][0]["content"].as_array().unwrap().clone(),
                Api::OpenAiResponses => body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|item| item["role"] == "user")
                    .flat_map(|item| item["content"].as_array().cloned().unwrap_or_default())
                    .collect(),
                Api::OpenAiChat => body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|item| item["role"] == "user")
                    .flat_map(|item| item["content"].as_array().cloned().unwrap_or_default())
                    .collect(),
                _ => body["contents"][0]["parts"].as_array().unwrap().clone(),
            };
            let expected = match api {
                Api::AnthropicMessages => {
                    json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=" } })
                }
                Api::OpenAiResponses => json!({ "type": "input_image", "image_url": data_url, "detail": "auto" }),
                Api::OpenAiChat => json!({ "type": "image_url", "image_url": { "url": data_url } }),
                _ => json!({ "inlineData": { "mimeType": "image/png", "data": "iVBORw0KGgo=" } }),
            };
            // Prompt caching may mark the last block; that's not the image's shape.
            let unmarked = blocks.iter().map(|block| {
                let mut block = block.clone();
                if let Some(map) = block.as_object_mut() {
                    map.remove("cache_control");
                }
                block
            });
            assert!(unmarked.into_iter().any(|block| block == expected), "{api:?}: {body:#}");
            assert!(blocks.iter().any(|block| block.to_string().contains("[Attached image: C:/shot.png]")), "{api:?}: {body:#}");
        }
    }
}
