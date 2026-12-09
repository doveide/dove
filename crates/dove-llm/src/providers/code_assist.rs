//! Google Cloud Code Assist (`google-gemini-cli`): the Gemini CLI and
//! Antigravity logins. Requests are Gemini API bodies wrapped in Code
//! Assist's envelope, `{project, model, request: {...}}`, posted to
//! `<endpoint>/v1internal:streamGenerateContent?alt=sse`; every SSE event
//! wraps the Gemini response as `{"response": {...}}`.
//!
//! Antigravity adds the native client's per-conversation identity
//! (`sessionId`, a structured `requestId` and `labels`), `parameters`
//! tool schemas, the `VALIDATED` tool mode, and fails over between its
//! daily and sandbox hosts.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use serde_json::{Map, Value, json};

use super::{
    Ending, Provider, Turn,
    gemini::{self, Envelope, Shape},
    sha256_hex, uuid_v4,
};
use crate::{
    http::{self, Failure},
    types::{Api, AuthKind, Content, Context, Message, Model, ResolvedAuth, StopReason, StreamEvent, StreamOptions, Usage},
};

pub const GEMINI_CLI: &str = "google-gemini-cli";
pub const ANTIGRAVITY: &str = "google-antigravity";

pub const DEFAULT_ENDPOINT: &str = "https://cloudcode-pa.googleapis.com";
pub const ANTIGRAVITY_DAILY_ENDPOINT: &str = "https://daily-cloudcode-pa.googleapis.com";
pub const ANTIGRAVITY_SANDBOX_ENDPOINT: &str = "https://daily-cloudcode-pa.sandbox.googleapis.com";

/// The Gemini CLI release whose user agent unlocks its rate limits.
const GEMINI_CLI_VERSION: &str = "0.46.0";
/// The Antigravity release dove reports when the update manifest can't be
/// read; the backend gates newer models on it.
const DEFAULT_ANTIGRAVITY_VERSION: &str = "2.26.0";
const ANTIGRAVITY_CL: &str = "1005016104";
const ANTIGRAVITY_VERSION_MANIFEST_URL: &str =
    "https://antigravity-hub-auto-updater-974169037036.us-central1.run.app/manifest/latest-arm64-mac.yml";
const ANTIGRAVITY_VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// A failed manifest lookup is not repeated before this.
const ANTIGRAVITY_VERSION_RETRY: Duration = Duration::from_secs(600);
const CLAUDE_THINKING_BETA: &str = "interleaved-thinking-2025-05-14";
const MAX_EMPTY_RETRIES: u32 = 2;
const EMPTY_RETRY_BASE_DELAY: Duration = Duration::from_millis(500);
/// `2^63 − 1`, for the signed-decimal session ids.
const INT63_MASK: u64 = (1 << 63) - 1;
const ANTIGRAVITY_RANDOM_BOUND: u64 = 9_000_000_000_000_000_000;

/// Per-SKU request constants of Antigravity rows without a discovered
/// profile: `(wire id, model_enum, maxOutputTokens)`.
const ANTIGRAVITY_WIRE_PROFILES: &[(&str, Option<&str>, u32)] = &[
    ("gemini-3.5-flash-extra-low", Some("MODEL_PLACEHOLDER_M187"), 65536),
    ("gemini-3.5-flash-low", Some("MODEL_PLACEHOLDER_M20"), 65536),
    ("gemini-3-flash-agent", Some("MODEL_PLACEHOLDER_M132"), 65536),
    ("gemini-3.1-pro-low", Some("MODEL_PLACEHOLDER_M36"), 65535),
    ("gemini-pro-agent", Some("MODEL_PLACEHOLDER_M16"), 65535),
    ("claude-sonnet-4-6", None, 64000),
    ("claude-opus-4-6-thinking", None, 64000),
];

/// The Code Assist wire for both logins; which one is `model.provider`.
#[derive(Default)]
pub struct CodeAssistProvider {
    /// Antigravity request identity per dove session id.
    sessions: Mutex<HashMap<String, AntigravitySession>>,
    /// The Antigravity host that answered last; tried first next time.
    last_good: Mutex<Option<String>>,
    version: Mutex<VersionLookup>,
}

/// The real client's per-conversation envelope state.
#[derive(Clone, Debug, Default)]
struct AntigravitySession {
    agent_id: String,
    trajectory_id: String,
    session_id: String,
    /// The last `requestId` step; never moves backwards.
    step_index: usize,
    /// Envelopes built for the trajectory so far.
    request_count: usize,
    /// The previous successful response id (`labels.last_execution_id`).
    last_execution_id: Option<String>,
}

#[derive(Default)]
struct VersionLookup {
    found: Option<String>,
    failed_at: Option<std::time::Instant>,
}

impl Provider for CodeAssistProvider {
    fn api(&self) -> Api {
        Api::GoogleGeminiCli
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
            let credentials = Credentials::from_auth(auth)?;
            let antigravity = is_antigravity(model);
            let endpoints = self.endpoints(model, antigravity);
            let session_key = opts.session_id.clone().filter(|id| !id.is_empty());
            let mut session = if antigravity {
                let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
                session_key.as_ref().map(|key| sessions.entry(key.clone()).or_default().clone())
            } else {
                None
            };
            let body = build_request(model, ctx, opts, &credentials.project, antigravity, session.as_mut());
            if let (Some(key), Some(state)) = (&session_key, &session) {
                self.sessions.lock().unwrap_or_else(PoisonError::into_inner).insert(key.clone(), state.clone());
            }
            let user_agent = if antigravity {
                let defaults = endpoints.iter().all(|endpoint| is_antigravity_default(endpoint));
                antigravity_user_agent(&self.antigravity_version(defaults))
            } else {
                gemini_cli_user_agent(&model.id)
            };
            let headers = request_headers(model, &credentials.token, antigravity, &user_agent);
            let bytes = serde_json::to_vec(&body).unwrap_or_default();
            for (index, endpoint) in endpoints.iter().enumerate() {
                let last = index + 1 == endpoints.len();
                let url = format!("{}/v1internal:streamGenerateContent?alt=sse", endpoint.trim_end_matches('/'));
                let stop = match stream_endpoint(turn, &url, &headers, &body, &bytes, opts) {
                    Ok(stop) => stop,
                    Err(Attempt::Failover(_)) if !last && turn.msg.content.is_empty() => continue,
                    Err(Attempt::Failover(failure) | Attempt::Failed(failure)) => {
                        return Err(failure_ending(failure, credentials.email.as_deref()));
                    }
                    Err(Attempt::Ended(ending)) => return Err(ending),
                };
                if antigravity {
                    if endpoints.len() > 1 {
                        *self.last_good.lock().unwrap_or_else(PoisonError::into_inner) = Some(endpoint.clone());
                    }
                    if let Some(key) = &session_key
                        && let Some(state) = self.sessions.lock().unwrap_or_else(PoisonError::into_inner).get_mut(key)
                    {
                        state.last_execution_id = turn.msg.response_id.clone();
                    }
                }
                return Ok(stop);
            }
            Err(Ending::Error("Cloud Code Assist has no endpoint to call".into()))
        });
    }
}

/// What a request to one endpoint ended with.
enum Attempt {
    /// No stream started and the host may be down: another may answer.
    Failover(Failure),
    /// The request was refused (4xx): every host would refuse it.
    Failed(Failure),
    Ended(Ending),
}

/// Post `bytes` to `url` and read the stream, resending once per
/// `CONTINUATION` segment and up to [`MAX_EMPTY_RETRIES`] times when the
/// answer is empty.
fn stream_endpoint(
    turn: &mut Turn<'_>,
    url: &str,
    headers: &[(String, String)],
    body: &Value,
    bytes: &[u8],
    opts: &StreamOptions,
) -> Result<StopReason, Attempt> {
    let mut empty_retries = 0;
    loop {
        let response = match http::post(url, headers, bytes, &opts.abort) {
            Ok(response) => response,
            Err(Failure::Aborted) => return Err(Attempt::Ended(Ending::Aborted)),
            Err(failure) if failover_worthy(&failure) => return Err(Attempt::Failover(failure)),
            Err(failure) => return Err(Attempt::Failed(failure)),
        };
        let resume = |token: &str| {
            let mut resumed = body.clone();
            resumed["request"]["continuationToken"] = json!(token);
            let resumed = serde_json::to_vec(&resumed).unwrap_or_default();
            http::post(url, headers, &resumed, &opts.abort).map(|response| response.into_reader())
        };
        let stop = gemini::read_segments(turn, response.into_reader(), Envelope::CodeAssist, resume).map_err(Attempt::Ended)?;
        if stop != StopReason::Stop || gemini::has_meaningful_content(turn) {
            return Ok(stop);
        }
        let thought_only = turn.msg.content.iter().any(|block| matches!(block, Content::Thinking { thinking, thinking_signature } if !thinking.trim().is_empty() || thinking_signature.is_some()));
        // A thought-only STOP is a complete answer; replaying it would burn
        // another reasoning pass.
        if thought_only {
            return Err(Attempt::Ended(Ending::Error(
                "Cloud Code Assist API returned a thought-only response without final output".into(),
            )));
        }
        if empty_retries >= MAX_EMPTY_RETRIES {
            return Err(Attempt::Ended(Ending::Error("Cloud Code Assist API returned an empty response".into())));
        }
        empty_retries += 1;
        turn.msg.content.clear();
        turn.msg.usage = Usage::default();
        if !http::sleep_abortable(EMPTY_RETRY_BASE_DELAY * 2u32.pow(empty_retries - 1), &opts.abort) {
            return Err(Attempt::Ended(Ending::Aborted));
        }
    }
}

/// 408, 429, 5xx and network errors move on to the next Antigravity host.
fn failover_worthy(failure: &Failure) -> bool {
    match failure {
        Failure::Http { status, .. } => matches!(status, 408 | 429 | 500..=599),
        Failure::Network(_) => true,
        Failure::Aborted => false,
    }
}

/// The error for a failed request; Google's account-verification answer
/// becomes a pointer to its validation page.
fn failure_ending(failure: Failure, email: Option<&str>) -> Ending {
    if let Failure::Http { status, body, .. } = &failure
        && let Some(url) = validation_url(body)
    {
        return Ending::Error(format!("HTTP {status}: {}", validation_message(&url, "retry your request", email)));
    }
    failure.into()
}

/// The `validation_url` of a `VALIDATION_REQUIRED` error body.
pub(crate) fn validation_url(body: &str) -> Option<String> {
    if !body.contains("VALIDATION_REQUIRED") {
        return None;
    }
    let parsed: Value = serde_json::from_str(&body[body.find('{')?..]).ok()?;
    parsed["error"]["details"].as_array()?.iter().find_map(|detail| {
        (detail["reason"] == "VALIDATION_REQUIRED").then(|| detail["metadata"]["validation_url"].as_str().map(str::to_owned)).flatten()
    })
}

/// The message for a `VALIDATION_REQUIRED` error.
pub(crate) fn validation_message(url: &str, next_action: &str, email: Option<&str>) -> String {
    let account = email.map(|email| format!(" for {email}")).unwrap_or_default();
    format!("Account verification required{account}. Visit {url} to continue, then {next_action}.")
}

/// The access token and Cloud project of a Code Assist login.
struct Credentials {
    token: String,
    project: String,
    email: Option<String>,
}

impl Credentials {
    /// From a stored login (token plus `project_id`), or a structured
    /// key `{"token": ..., "projectId": ...}` (a `models.yml` `apiKey`).
    fn from_auth(auth: &ResolvedAuth) -> Result<Self, Ending> {
        if auth.kind == AuthKind::None || auth.token.trim().is_empty() {
            return Err(Ending::Error("HTTP 401: Google Cloud Code Assist requires a sign-in. Sign in to continue.".into()));
        }
        if let Some(project) = auth.project_id.as_deref().filter(|project| !project.is_empty()) {
            return Ok(Self { token: auth.token.clone(), project: project.to_owned(), email: None });
        }
        let parsed: Option<Value> = auth.token.trim_start().starts_with('{').then(|| serde_json::from_str(&auth.token).ok()).flatten();
        let field =
            |value: &Value, keys: &[&str]| keys.iter().find_map(|key| value[*key].as_str().filter(|s| !s.is_empty()).map(str::to_owned));
        match parsed {
            Some(value) => match (field(&value, &["token"]), field(&value, &["projectId", "project_id"])) {
                (Some(token), Some(project)) => Ok(Self { token, project, email: field(&value, &["email"]) }),
                _ => Err(Ending::Error("HTTP 401: Missing token or projectId in Google Cloud credentials. Sign in again.".into())),
            },
            None => Err(Ending::Error("HTTP 401: Missing projectId in Google Cloud credentials. Sign in again.".into())),
        }
    }
}

pub(crate) fn is_antigravity(model: &Model) -> bool {
    &*model.provider == ANTIGRAVITY
}

fn is_claude(model: &Model) -> bool {
    model.id.to_ascii_lowercase().contains("claude")
}

fn is_antigravity_default(endpoint: &str) -> bool {
    let endpoint = endpoint.trim_end_matches('/');
    endpoint == ANTIGRAVITY_DAILY_ENDPOINT || endpoint == ANTIGRAVITY_SANDBOX_ENDPOINT
}

impl CodeAssistProvider {
    /// Gemini CLI: the model's base URL, else production. Antigravity: a
    /// custom base URL alone, else daily then sandbox, the host that
    /// answered last first.
    fn endpoints(&self, model: &Model, antigravity: bool) -> Vec<String> {
        let base = model.base_url.trim().trim_end_matches('/');
        if !antigravity {
            return vec![if base.is_empty() { DEFAULT_ENDPOINT.to_owned() } else { base.to_owned() }];
        }
        if !base.is_empty() && !is_antigravity_default(base) {
            return vec![base.to_owned()];
        }
        let mut endpoints = vec![ANTIGRAVITY_DAILY_ENDPOINT.to_owned(), ANTIGRAVITY_SANDBOX_ENDPOINT.to_owned()];
        if let Some(last) = self.last_good.lock().unwrap_or_else(PoisonError::into_inner).clone()
            && let Some(at) = endpoints.iter().position(|endpoint| *endpoint == last)
        {
            let good = endpoints.remove(at);
            endpoints.insert(0, good);
        }
        endpoints
    }

    /// `DOVE_ANTIGRAVITY_VERSION`, else the latest release from the update
    /// manifest (looked up once, only against Google's own hosts), else the
    /// pinned fallback.
    fn antigravity_version(&self, may_lookup: bool) -> String {
        if let Some(version) = std::env::var("DOVE_ANTIGRAVITY_VERSION").ok().filter(|v| !v.is_empty()) {
            return version;
        }
        let mut lookup = self.version.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = &lookup.found {
            return found.clone();
        }
        let recently_failed = lookup.failed_at.is_some_and(|at| at.elapsed() < ANTIGRAVITY_VERSION_RETRY);
        if may_lookup && !recently_failed {
            match fetch_antigravity_version() {
                Some(version) => {
                    lookup.found = Some(version.clone());
                    return version;
                }
                None => lookup.failed_at = Some(std::time::Instant::now()),
            }
        }
        DEFAULT_ANTIGRAVITY_VERSION.to_owned()
    }
}

fn fetch_antigravity_version() -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(ANTIGRAVITY_VERSION_TIMEOUT)).build().into();
    let mut response = agent
        .get(ANTIGRAVITY_VERSION_MANIFEST_URL)
        .header("Cache-Control", "no-cache")
        .header("User-Agent", "electron-builder")
        .call()
        .ok()?;
    parse_manifest_version(&response.body_mut().read_to_string().ok()?)
}

/// The `version:` of an electron-builder update manifest, when it is
/// `major.minor.patch`.
fn parse_manifest_version(yaml: &str) -> Option<String> {
    let line = yaml.lines().find_map(|line| line.trim_start().strip_prefix("version").map(str::trim_start)?.strip_prefix(':'))?;
    let value = line.split('#').next().unwrap_or_default().trim().trim_matches(|c| c == '"' || c == '\'');
    let parts: Vec<&str> = value.split('.').collect();
    (parts.len() == 3 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))).then(|| value.to_owned())
}

/// `win32`/`darwin`/`linux` and `x64`/`arm64`, as Node names them.
fn node_platform() -> (&'static str, &'static str) {
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    (platform, arch)
}

/// `GeminiCLI/VERSION/MODEL (PLATFORM; ARCH; terminal)`, the official CLI's.
pub(crate) fn gemini_cli_user_agent(model_id: &str) -> String {
    let version = std::env::var("DOVE_GEMINI_CLI_VERSION").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| GEMINI_CLI_VERSION.to_owned());
    let (platform, arch) = node_platform();
    format!("GeminiCLI/{version}/{model_id} ({platform}; {arch}; terminal)")
}

pub(crate) const GEMINI_CLI_CLIENT_METADATA: &str = "ideType=IDE_UNSPECIFIED,platform=PLATFORM_UNSPECIFIED,pluginType=GEMINI";

/// The native Antigravity build for this OS (macOS ships arm64 only, Linux
/// and Windows amd64 only).
pub(crate) fn antigravity_user_agent(version: &str) -> String {
    let (os, arch) = match std::env::consts::OS {
        "macos" => ("darwin", "arm64"),
        "windows" => ("windows", "amd64"),
        _ => ("linux", "amd64"),
    };
    let env = |name: &str, default: &str| std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_owned());
    format!(
        "antigravity/hub/{version} (aidev_client; os_type={}; arch={}; cl={})",
        env("DOVE_ANTIGRAVITY_OS", os),
        env("DOVE_ANTIGRAVITY_ARCH", arch),
        env("DOVE_ANTIGRAVITY_CL", ANTIGRAVITY_CL)
    )
}

/// The Antigravity user agent with the pinned (or overridden) version.
pub(crate) fn default_antigravity_user_agent() -> String {
    let version = std::env::var("DOVE_ANTIGRAVITY_VERSION").ok().filter(|v| !v.is_empty());
    antigravity_user_agent(version.as_deref().unwrap_or(DEFAULT_ANTIGRAVITY_VERSION))
}

fn request_headers(model: &Model, token: &str, antigravity: bool, user_agent: &str) -> Vec<(String, String)> {
    let mut headers = vec![
        ("authorization".to_owned(), format!("Bearer {token}")),
        ("content-type".to_owned(), "application/json".to_owned()),
        ("user-agent".to_owned(), user_agent.to_owned()),
    ];
    if antigravity {
        // The native Go client sends no `Accept`; its `gzip` encoding is
        // what ureq offers by itself.
        if is_claude(model) && model.thinking.is_some() && claude_major(&model.id).is_some_and(|major| major < 5) {
            headers.push(("anthropic-beta".to_owned(), CLAUDE_THINKING_BETA.to_owned()));
        }
    } else {
        headers.push(("accept".to_owned(), "text/event-stream".to_owned()));
        headers.push(("client-metadata".to_owned(), GEMINI_CLI_CLIENT_METADATA.to_owned()));
    }
    super::merge_headers(model, headers)
}

/// `4` of `claude-opus-4-6-thinking`, `5` of `claude-sonnet-5-5`.
fn claude_major(id: &str) -> Option<u32> {
    id.split(['-', '.']).find_map(|part| part.parse::<u32>().ok())
}

// ----- request ---------------------------------------------------------------

/// The Code Assist envelope around a Gemini API body.
fn build_request(
    model: &Model,
    ctx: &Context,
    opts: &StreamOptions,
    project: &str,
    antigravity: bool,
    session: Option<&mut AntigravitySession>,
) -> Value {
    let claude = is_claude(model);
    let shape = Shape { part_ids: claude, drop_unsigned_thinking: antigravity && claude };
    let mut request = gemini::build_body_shaped(model, ctx, opts, shape);
    let has_tools = !ctx.tools.is_empty();
    if let Some(Value::Array(tools)) = request.get_mut("tools") {
        for declaration in tools.iter_mut().filter_map(|tool| tool["functionDeclarations"].as_array_mut()).flatten() {
            // Claude (and every Antigravity route) takes the legacy
            // `parameters`, which Google translates to Anthropic's schema.
            if (antigravity || claude)
                && let Some(object) = declaration.as_object_mut()
                && let Some(schema) = object.remove("parametersJsonSchema")
            {
                object.insert("parameters".into(), cca_schema(&schema));
            }
        }
    }
    if !antigravity {
        return json!({ "project": project, "model": model.id.as_ref(), "request": request });
    }
    if let Some(system) = request.get_mut("systemInstruction").and_then(Value::as_object_mut) {
        system.insert("role".into(), json!("user"));
    }
    // Antigravity's default tool mode, which Claude routes always get.
    if has_tools || claude {
        request["toolConfig"] = json!({ "functionCallingConfig": { "mode": "VALIDATED" } });
    }
    let profile = ANTIGRAVITY_WIRE_PROFILES.iter().find(|(id, _, _)| *id == &*model.id);
    if let Some((_, _, max_output)) = profile {
        request["generationConfig"]["maxOutputTokens"] = json!(max_output);
    }
    let envelope = antigravity_envelope(model, ctx, profile.and_then(|(_, model_enum, _)| *model_enum), session);
    request["labels"] = envelope.labels;
    request["sessionId"] = json!(envelope.session_id);
    json!({
        "project": project,
        "requestId": envelope.request_id,
        "request": request,
        "model": model.id.as_ref(),
        "userAgent": "antigravity",
    })
}

struct AntigravityEnvelope {
    session_id: String,
    request_id: String,
    labels: Value,
}

/// The real client's identity for one request: `requestId` is
/// `agent/<agentId>/<ms>/<trajectoryId>/<step>`, where the step counts the
/// trajectory's turns and never moves backwards; labels repeat the ids in
/// alphabetical key order. Without session state the ids are ephemeral and
/// the session id is derived from the first user text.
fn antigravity_envelope(
    model: &Model,
    ctx: &Context,
    model_enum: Option<&str>,
    session: Option<&mut AntigravitySession>,
) -> AntigravityEnvelope {
    let context_steps = ctx.messages.len().max(1);
    let (agent_id, trajectory_id, session_id, step, request_index, last_execution) = match session {
        Some(state) => {
            if state.agent_id.is_empty() {
                state.agent_id = uuid_v4();
                state.trajectory_id = uuid_v4();
                state.session_id = random_session_id();
            }
            state.step_index = context_steps.max(state.step_index + 1);
            let index = state.request_count;
            state.request_count += 1;
            (
                state.agent_id.clone(),
                state.trajectory_id.clone(),
                state.session_id.clone(),
                state.step_index,
                index,
                state.last_execution_id.clone(),
            )
        }
        None => (uuid_v4(), uuid_v4(), derive_session_id(ctx), context_steps, 0, None),
    };
    let claude = is_claude(model);
    let usage_label = claude.to_string();
    let gemini = model.id.to_ascii_lowercase().contains("gemini");
    let mut labels = Map::new();
    labels.insert("cascade_id".into(), json!(agent_id));
    if let Some(last) = last_execution {
        labels.insert("last_execution_id".into(), json!(last));
    }
    labels.insert("last_step_index".into(), json!((step - 1).to_string()));
    if let Some(model_enum) = model_enum {
        labels.insert("model_enum".into(), json!(model_enum));
    }
    labels.insert("request_id".into(), json!(format!("{trajectory_id}-{request_index}")));
    labels.insert("root_cascade_id".into(), json!(agent_id));
    labels.insert("trajectory_id".into(), json!(trajectory_id));
    labels.insert("used_claude".into(), json!(usage_label));
    labels.insert("used_claude_conservative".into(), json!(usage_label));
    labels.insert("used_non_gemini_model".into(), json!((!gemini).to_string()));
    AntigravityEnvelope {
        request_id: format!("agent/{agent_id}/{}/{trajectory_id}/{step}", super::now_ms()),
        session_id,
        labels: Value::Object(labels),
    }
}

/// `-<int63>` from the SHA-256 of the first user text, else random.
fn derive_session_id(ctx: &Context) -> String {
    let first_text = ctx.messages.iter().find_map(|message| match message {
        Message::User(user) => Some(user.content.iter().find_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })),
        _ => None,
    });
    match first_text.flatten().filter(|text| !text.trim().is_empty()) {
        Some(text) => {
            let digest = sha256_hex(text);
            let value = u64::from_str_radix(&digest[..16], 16).unwrap_or_default() & INT63_MASK;
            format!("-{value}")
        }
        None => random_session_id(),
    }
}

fn random_session_id() -> String {
    loop {
        let value = rand::random::<u64>() & INT63_MASK;
        if value < ANTIGRAVITY_RANDOM_BOUND {
            return format!("-{value}");
        }
    }
}

// ----- tool schemas ---------------------------------------------------------

/// Keywords Google's schema type has no field for.
const UNSUPPORTED_SCHEMA_FIELDS: &[&str] = &[
    "$schema",
    "$id",
    "$anchor",
    "$ref",
    "$defs",
    "$dynamicRef",
    "$dynamicAnchor",
    "examples",
    "prefixItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "patternProperties",
    "additionalProperties",
    "propertyNames",
    "minItems",
    "maxItems",
    "uniqueItems",
    "contains",
    "minContains",
    "maxContains",
    "additionalItems",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "pattern",
    "format",
    "contentEncoding",
    "contentMediaType",
    "contentSchema",
    "dependencies",
    "dependentSchemas",
    "dependentRequired",
    "x-mcp-header",
    "deprecated",
    "readOnly",
    "writeOnly",
    "$comment",
    "definitions",
    "nullable",
    "default",
    "title",
];

/// A tool schema reduced to what Cloud Code Assist's `parameters` accepts
/// (the parts tool schemas use): unsupported keywords dropped, `const` as a
/// one-value `enum`, type arrays and
/// `null` unions reduced to their one type, `oneOf` as `anyOf`, `allOf`
/// objects merged, and every object given `properties`.
pub(crate) fn cca_schema(schema: &Value) -> Value {
    let Value::Object(object) = schema else {
        return json!({});
    };
    let mut out = Map::new();
    for (key, value) in object {
        if UNSUPPORTED_SCHEMA_FIELDS.contains(&key.as_str()) {
            continue;
        }
        match key.as_str() {
            "const" => {
                out.insert("enum".into(), json!([value]));
            }
            "type" => {
                let scalar = match value {
                    Value::Array(types) => types.iter().find(|t| *t != "null").cloned().unwrap_or_else(|| json!("string")),
                    other => other.clone(),
                };
                out.insert("type".into(), scalar);
            }
            "properties" => {
                let properties: Map<String, Value> =
                    value.as_object().into_iter().flatten().map(|(name, property)| (name.clone(), cca_schema(property))).collect();
                out.insert("properties".into(), Value::Object(properties));
            }
            "items" => {
                let items = match value {
                    Value::Array(tuple) => tuple.first().map(cca_schema).unwrap_or_else(|| json!({})),
                    other => cca_schema(other),
                };
                out.insert("items".into(), items);
            }
            "anyOf" | "oneOf" => {
                let branches: Vec<Value> =
                    value.as_array().into_iter().flatten().filter(|branch| branch["type"] != "null").map(cca_schema).collect();
                match branches.len() {
                    0 => {}
                    1 => merge_into(&mut out, &branches[0]),
                    _ => {
                        out.insert("anyOf".into(), Value::Array(branches));
                    }
                }
            }
            "allOf" => {
                for branch in value.as_array().into_iter().flatten() {
                    merge_into(&mut out, &cca_schema(branch));
                }
            }
            "required" | "enum" | "description" | "propertyOrdering" => {
                out.insert(key.clone(), value.clone());
            }
            _ => {}
        }
    }
    if out.get("type").is_none() && !out.contains_key("anyOf") {
        if out.contains_key("properties") {
            out.insert("type".into(), json!("object"));
        } else if let Some(values) = out.get("enum").and_then(Value::as_array) {
            let kind = match values.first() {
                Some(Value::Number(number)) if number.is_i64() || number.is_u64() => "integer",
                Some(Value::Number(_)) => "number",
                Some(Value::Bool(_)) => "boolean",
                _ => "string",
            };
            out.insert("type".into(), json!(kind));
        }
    }
    if out.get("type").is_some_and(|kind| kind == "object") && !out.contains_key("properties") {
        out.insert("properties".into(), json!({}));
    }
    if let Some(Value::Array(values)) = out.get_mut("enum") {
        // Google enums are strings.
        for value in values.iter_mut().filter(|value| !value.is_string()) {
            *value = json!(value.to_string());
        }
        if out.get("type").is_some_and(|kind| kind != "string") {
            out.insert("type".into(), json!("string"));
        }
    }
    Value::Object(out)
}

/// Fold `branch` into `out`: properties and required lists merge, other
/// keys fill gaps.
fn merge_into(out: &mut Map<String, Value>, branch: &Value) {
    let Some(branch) = branch.as_object() else { return };
    for (key, value) in branch {
        match (key.as_str(), out.get_mut(key)) {
            ("properties", Some(Value::Object(existing))) => {
                for (name, property) in value.as_object().into_iter().flatten() {
                    existing.insert(name.clone(), property.clone());
                }
            }
            ("required", Some(Value::Array(existing))) => {
                for name in value.as_array().into_iter().flatten() {
                    if !existing.contains(name) {
                        existing.push(name.clone());
                    }
                }
            }
            (_, Some(_)) => {}
            (_, None) => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::test_support::*, *};
    use crate::types::{AssistantMessage, Effort, ThinkingMode, ThinkingSpec, ToolResultMessage, ToolSpec};

    fn oauth(token: &str, project: &str) -> ResolvedAuth {
        ResolvedAuth {
            kind: AuthKind::OAuth,
            token: token.into(),
            project_id: Some(project.into()),
            credential_id: Some(7),
            ..Default::default()
        }
    }

    fn cca_model(provider: &str, id: &str, base: &str) -> Model {
        let mut model = model(Api::GoogleGeminiCli, provider, id, base);
        model.thinking = Some(ThinkingSpec { mode: ThinkingMode::GoogleLevel, efforts: vec![Effort::Low, Effort::High], budgets: None });
        model
    }

    fn read_tool() -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "path": { "type": "string", "minLength": 1 },
                    "mode": { "type": ["string", "null"], "enum": ["text", "binary"] },
                    "limit": { "anyOf": [{ "type": "integer", "minimum": 1 }, { "type": "null" }] }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            strict: false,
        }
    }

    /// Recorded Cloud Code Assist stream: thinking, text, a parallel pair
    /// of calls (one signed), usage and the trace id envelope.
    const STREAM: &str = concat!(
        "data: {\"response\":{\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Plan\",\"thought\":true}]}}],\"responseId\":\"resp-1\"},\"traceId\":\"t1\"}\r\n\r\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Reading both.\"}]}}],\"responseId\":\"resp-1\"},\"traceId\":\"t1\"}\r\n\r\n",
        "data: {\"response\":{\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}},\"thoughtSignature\":\"c2lnQQ==\"},{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"b\"}}}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":900,\"cachedContentTokenCount\":100,\"candidatesTokenCount\":40,\"thoughtsTokenCount\":10,\"totalTokenCount\":950},\"responseId\":\"resp-1\"},\"traceId\":\"t1\"}\r\n\r\n",
    );

    #[test]
    fn gemini_cli_envelope_headers_streaming_and_parallel_tool_calls() {
        let (base, requests) = serve(vec![sse(STREAM)]);
        let model = cca_model(GEMINI_CLI, "gemini-3.1-pro-preview", &base);
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("read a and b")], tools: vec![read_tool()] };
        let opts = StreamOptions { effort: Some(Effort::High), max_tokens: Some(2000), ..Default::default() };
        let (events, message) = collect(&CodeAssistProvider::default(), &model, &ctx, &opts, &oauth("ya29.token", "proj-1"));
        assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
        assert_eq!(message.content[0], Content::Thinking { thinking: "Plan".into(), thinking_signature: None });
        assert_eq!(text_of(&events), "Reading both.");
        let Content::ToolCall { name, arguments, thought_signature, .. } = &message.content[2] else { panic!() };
        assert_eq!((name.as_str(), arguments, thought_signature.as_deref()), ("read", &json!({ "path": "a" }), Some("c2lnQQ==")));
        let Content::ToolCall { arguments, .. } = &message.content[3] else { panic!() };
        assert_eq!(arguments, &json!({ "path": "b" }));
        assert_eq!((message.usage.input, message.usage.cache_read, message.usage.output), (800, 100, 50));
        assert_eq!(message.response_id.as_deref(), Some("resp-1"));

        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/v1internal:streamGenerateContent?alt=sse");
        assert_eq!(request.header("authorization"), Some("Bearer ya29.token"));
        assert_eq!(request.header("accept"), Some("text/event-stream"));
        assert_eq!(request.header("client-metadata"), Some(GEMINI_CLI_CLIENT_METADATA));
        assert!(request.header("user-agent").unwrap().starts_with("GeminiCLI/0.46.0/gemini-3.1-pro-preview ("));
        let body = request.body;
        assert_eq!(body["project"], "proj-1");
        assert_eq!(body["model"], "gemini-3.1-pro-preview");
        assert!(body.get("requestId").is_none());
        assert_eq!(body["request"]["systemInstruction"], json!({ "parts": [{ "text": "sys" }] }));
        assert_eq!(body["request"]["contents"][0], json!({ "role": "user", "parts": [{ "text": "read a and b" }] }));
        assert_eq!(body["request"]["generationConfig"]["thinkingConfig"], json!({ "includeThoughts": true, "thinkingLevel": "HIGH" }));
        let declaration = &body["request"]["tools"][0]["functionDeclarations"][0];
        assert!(declaration.get("parametersJsonSchema").is_some(), "Gemini on Gemini CLI keeps the JSON schema");
    }

    #[test]
    fn antigravity_envelope_session_state_tools_and_failover() {
        // The first host is down; the second answers.
        let (down, _down_requests) =
            serve(vec![(503, "application/json", br#"{"error":{"code":503,"message":"unavailable"}}"#.to_vec()); 2]);
        let (up, requests) = serve(vec![sse(STREAM), sse(STREAM)]);
        let provider = CodeAssistProvider::default();
        // Endpoint failover is exercised directly; a custom base URL pins one host.
        assert_eq!(provider.endpoints(&cca_model(ANTIGRAVITY, "m", ""), true), [ANTIGRAVITY_DAILY_ENDPOINT, ANTIGRAVITY_SANDBOX_ENDPOINT]);
        *provider.last_good.lock().unwrap() = Some(ANTIGRAVITY_SANDBOX_ENDPOINT.to_owned());
        assert_eq!(provider.endpoints(&cca_model(ANTIGRAVITY, "m", ""), true)[0], ANTIGRAVITY_SANDBOX_ENDPOINT);
        assert_eq!(provider.endpoints(&cca_model(ANTIGRAVITY, "m", &up), true), std::slice::from_ref(&up));

        let model = cca_model(ANTIGRAVITY, "gemini-3.1-pro-low", &up);
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("go")], tools: vec![read_tool()] };
        let opts = StreamOptions { session_id: Some("session-a".into()), ..Default::default() };
        let auth = oauth("ag-token", "proj-ag");
        let (_, first) = collect(&provider, &model, &ctx, &opts, &auth);
        assert_eq!(first.stop_reason, StopReason::ToolUse, "{:?}", first.error_message);
        let first_request = requests.recv().unwrap();
        assert_ne!(first_request.header("accept"), Some("text/event-stream"), "no SSE accept, like the native client");
        assert!(first_request.header("client-metadata").is_none());
        assert!(first_request.header("user-agent").unwrap().starts_with("antigravity/hub/"));
        let body = &first_request.body;
        assert_eq!(body["userAgent"], "antigravity");
        assert_eq!(body["project"], "proj-ag");
        let request = &body["request"];
        assert_eq!(request["systemInstruction"]["role"], "user");
        assert_eq!(request["toolConfig"], json!({ "functionCallingConfig": { "mode": "VALIDATED" } }));
        assert_eq!(request["generationConfig"]["maxOutputTokens"], 65535);
        let labels = &request["labels"];
        assert_eq!(labels["model_enum"], "MODEL_PLACEHOLDER_M36");
        assert_eq!(labels["last_step_index"], "0");
        assert_eq!(labels["used_claude"], "false");
        assert_eq!(labels["used_non_gemini_model"], "false");
        assert!(labels.get("last_execution_id").is_none());
        let agent = labels["cascade_id"].as_str().unwrap().to_owned();
        let trajectory = labels["trajectory_id"].as_str().unwrap().to_owned();
        assert_eq!(labels["request_id"], format!("{trajectory}-0"));
        assert!(body["requestId"].as_str().unwrap().starts_with(&format!("agent/{agent}/")));
        assert!(body["requestId"].as_str().unwrap().ends_with(&format!("/{trajectory}/1")));
        assert!(request["sessionId"].as_str().unwrap().starts_with('-'));
        let parameters = &request["tools"][0]["functionDeclarations"][0]["parameters"];
        assert_eq!(
            parameters,
            &json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "mode": { "type": "string", "enum": ["text", "binary"] },
                    "limit": { "type": "integer" }
                },
                "required": ["path"]
            })
        );

        // The second request of the conversation continues the trajectory.
        let mut later = ctx.clone();
        later.messages.push(Message::Assistant(first.clone()));
        let (_, second) = collect(&provider, &model, &later, &opts, &auth);
        assert_eq!(second.stop_reason, StopReason::ToolUse);
        let labels = requests.recv().unwrap().body["request"]["labels"].clone();
        assert_eq!(labels["cascade_id"], agent.as_str());
        assert_eq!(labels["request_id"], format!("{trajectory}-1"));
        assert_eq!(labels["last_step_index"], "1");
        assert_eq!(labels["last_execution_id"], "resp-1");

        // Failover: a transient status on the first host moves to the next.
        let mut sink = |_| std::ops::ControlFlow::Continue(());
        let mut stream = Turn::new(&model, &opts.abort, &mut sink);
        let url = format!("{down}/v1internal:streamGenerateContent?alt=sse");
        let outcome = stream_endpoint(&mut stream, &url, &[], &json!({}), b"{}", &opts);
        assert!(matches!(outcome, Err(Attempt::Failover(Failure::Http { status: 503, .. }))));
    }

    #[test]
    fn antigravity_claude_sends_part_ids_parameters_and_drops_unsigned_thinking() {
        let (base, requests) = serve(vec![sse(STREAM)]);
        let mut model = cca_model(ANTIGRAVITY, "claude-opus-4-6-thinking", &base);
        model.thinking = Some(ThinkingSpec { mode: ThinkingMode::Budget, efforts: vec![Effort::Low, Effort::High], budgets: None });
        let assistant = Message::Assistant(AssistantMessage {
            content: vec![
                Content::Thinking { thinking: "unsigned".into(), thinking_signature: None },
                Content::ToolCall { id: "toolu_1".into(), name: "read".into(), arguments: json!({ "path": "a" }), thought_signature: None },
            ],
            api: Api::GoogleGeminiCli,
            provider: ANTIGRAVITY.into(),
            model: "claude-opus-4-6-thinking".into(),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 1,
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "toolu_1".into(),
            tool_name: "read".into(),
            content: vec![Content::Text { text: "A".into(), text_signature: None }],
            is_error: false,
            timestamp: 2,
        });
        let ctx = Context { system: vec![], messages: vec![user("go"), assistant, result], tools: vec![read_tool()] };
        let opts = StreamOptions { effort: Some(Effort::High), ..Default::default() };
        let (_, message) = collect(&CodeAssistProvider::default(), &model, &ctx, &opts, &oauth("t", "p"));
        assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
        let request = requests.recv().unwrap();
        assert_eq!(request.header("anthropic-beta"), Some(CLAUDE_THINKING_BETA));
        let body = &request.body["request"];
        let model_parts = body["contents"][1]["parts"].as_array().unwrap();
        assert_eq!(model_parts.len(), 1, "unsigned thinking is dropped: {model_parts:?}");
        assert_eq!(model_parts[0]["functionCall"]["id"], "toolu_1");
        assert_eq!(body["contents"][2]["parts"][0]["functionResponse"]["id"], "toolu_1");
        assert_eq!(body["labels"]["used_claude"], "true");
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 64000);
        assert!(body["tools"][0]["functionDeclarations"][0].get("parameters").is_some());
    }

    #[test]
    fn continuation_segments_resume_and_sum_usage() {
        let first = concat!(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"part one \"}]},\"finishReason\":\"CONTINUATION\",\"continuationToken\":\"tok-1\"}],",
            "\"usageMetadata\":{\"promptTokenCount\":100,\"candidatesTokenCount\":10}}}\n\n",
        );
        let second = concat!(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"part two\"}]},\"finishReason\":\"STOP\"}],",
            "\"usageMetadata\":{\"promptTokenCount\":110,\"candidatesTokenCount\":5}}}\n\n",
        );
        let (base, requests) = serve(vec![sse(first), sse(second)]);
        let model = cca_model(GEMINI_CLI, "gemini-4-hydrogen", &base);
        let ctx = Context { system: vec![], messages: vec![user("long")], tools: vec![] };
        let (events, message) = collect(&CodeAssistProvider::default(), &model, &ctx, &StreamOptions::default(), &oauth("t", "p"));
        assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
        assert_eq!(text_of(&events), "part one part two");
        assert_eq!((message.usage.input, message.usage.output), (210, 15));
        let _ = requests.recv().unwrap();
        assert_eq!(requests.recv().unwrap().body["request"]["continuationToken"], "tok-1");
    }

    #[test]
    fn errors_validation_url_stream_errors_missing_project_and_empty_answers() {
        let model = |base: &str| cca_model(GEMINI_CLI, "gemini-2.5-pro", base);
        let ctx = Context { system: vec![], messages: vec![user("hi")], tools: vec![] };
        let body = br#"{"error":{"code":403,"message":"verify","status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"VALIDATION_REQUIRED","metadata":{"validation_url":"https://accounts.google.com/verify"}}]}}"#;
        let (base, _r) = serve(vec![(403, "application/json", body.to_vec())]);
        let (_, message) = collect(&CodeAssistProvider::default(), &model(&base), &ctx, &StreamOptions::default(), &oauth("t", "p"));
        assert_eq!(message.stop_reason, StopReason::Error);
        let error = message.error_message.unwrap();
        assert!(error.contains("Visit https://accounts.google.com/verify to continue, then retry your request."), "{error}");
        assert_eq!(crate::classify_error(None, &error), crate::ErrorClass::Auth);

        let in_band = "data: {\"error\":{\"code\":429,\"message\":\"Resource exhausted\",\"status\":\"RESOURCE_EXHAUSTED\"}}\n\n";
        let (base, _r) = serve(vec![sse(in_band)]);
        let (_, message) = collect(&CodeAssistProvider::default(), &model(&base), &ctx, &StreamOptions::default(), &oauth("t", "p"));
        assert!(message.error_message.unwrap().starts_with("Cloud Code Assist stream error:"));

        let mut no_project = oauth("t", "p");
        no_project.project_id = None;
        let (_, message) =
            collect(&CodeAssistProvider::default(), &model("http://127.0.0.1:9"), &ctx, &StreamOptions::default(), &no_project);
        assert!(message.error_message.unwrap().contains("Missing projectId"));
        // A structured key carries the project itself.
        let (base, requests) = serve(vec![sse(
            "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}]}}\n\n",
        )]);
        let structured = ResolvedAuth { kind: AuthKind::ApiKey, token: r#"{"token":"tk","projectId":"pj"}"#.into(), ..Default::default() };
        let (_, message) = collect(&CodeAssistProvider::default(), &model(&base), &ctx, &StreamOptions::default(), &structured);
        assert_eq!(message.stop_reason, StopReason::Stop);
        let request = requests.recv().unwrap();
        assert_eq!((request.header("authorization"), request.body["project"].as_str()), (Some("Bearer tk"), Some("pj")));

        let empty = "data: {\"response\":{\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" \"}]},\"finishReason\":\"STOP\"}]}}\n\n";
        let (base, _r) = serve(vec![sse(empty), sse(empty), sse(empty)]);
        let (_, message) = collect(&CodeAssistProvider::default(), &model(&base), &ctx, &StreamOptions::default(), &oauth("t", "p"));
        assert_eq!(message.error_message.as_deref(), Some("Cloud Code Assist API returned an empty response"));
    }

    #[test]
    fn manifest_version_and_session_id_derivation() {
        assert_eq!(parse_manifest_version("files:\n  - url: x\nversion: 2.27.1\npath: x"), Some("2.27.1".into()));
        assert_eq!(parse_manifest_version("version: \"2.28.0\" # latest"), Some("2.28.0".into()));
        assert_eq!(parse_manifest_version("version: beta"), None);
        let ctx = Context { system: vec![], messages: vec![user("hello")], tools: vec![] };
        let id = derive_session_id(&ctx);
        assert_eq!(id, derive_session_id(&ctx));
        assert!(id.starts_with('-') && id[1..].parse::<u64>().unwrap() <= INT63_MASK);
        assert_eq!(claude_major("claude-opus-4-6-thinking"), Some(4));
        assert_eq!(claude_major("claude-sonnet-5-5"), Some(5));
    }
}
