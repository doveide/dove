//! Model discovery. Local servers: Ollama and LM Studio are probed
//! implicitly; `models.yml` `discovery` blocks add more. Every probe lists
//! `{base}/v1/models`, then
//! reads the server's native metadata where it has some (Ollama
//! `/api/show`, LM Studio `/api/v0/models`) for context windows and
//! image/thinking support.
//!
//! Catalog providers ([`super::spec`]) with a `discovery` rule are listed
//! with the credential the user signed in with ([`catalog_servers`]); what
//! they list joins the provider's bundled rows.

use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::Context as _;

use super::{default_compat, models_yml::ModelsConfig, spec};
use crate::{
    auth::CredentialSource,
    types::{Api, AuthKind, Effort, Json, Model, Pricing, ThinkingMode, ThinkingSpec},
};

pub const OLLAMA: &str = "ollama";
pub const LM_STUDIO: &str = "lm-studio";

/// Fallbacks when a server reports no limits (the generic chat defaults,
/// and the Ollama output cap).
const DEFAULT_CONTEXT_WINDOW: u32 = 128_000;
const DEFAULT_MAX_TOKENS: u32 = 32_768;
const OLLAMA_MAX_TOKENS: u32 = 8_192;
const ANTHROPIC_BUDGET_EFFORTS: [Effort; 5] = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::XHigh];
const ANTHROPIC_ADAPTIVE_EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];
/// Loopback servers answer at once or aren't running; remote ones get longer.
const LOOPBACK_TIMEOUT: Duration = Duration::from_millis(750);
const REMOTE_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap pagination walks so a misbehaving server cannot loop forever.
const MAX_DISCOVERY_PAGES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ollama,
    LmStudio,
    LlamaCpp,
    /// Any OpenAI-compatible `/v1/models`.
    ModelsList,
    /// Anthropic-compatible `GET /v1/models`.
    AnthropicModels,
    /// Gemini's `GET /models` (`models/<id>` names).
    GoogleModels,
    /// The provider's own protocol ([`CUSTOM`]).
    Custom,
}

/// Lists a provider's models over its own protocol, given the signed-in
/// token and the credential's host (if it has its own).
pub type CustomDiscovery = fn(&str, Option<&str>) -> anyhow::Result<Vec<Model>>;

/// Discovery `custom` providers, by id (implemented beside their wires).
const CUSTOM: &[(&str, CustomDiscovery)] =
    &[("cursor", crate::providers::cursor::models::discover), (super::codex::PROVIDER, super::codex::discover)];

/// Built-in discovery rules for the bundled snapshot providers (`openai-codex`,
/// `openai`, `anthropic`, `anthropic-api`, `google`), which don't carry a
/// `discovery` block in `providers.json` but can still list newly released
/// models from their live endpoints.
fn builtin_discovery(provider: &str) -> Option<(Kind, Option<&'static str>)> {
    Some(match provider {
        "openai-codex" => (Kind::Custom, None),
        "openai" => (Kind::ModelsList, Some("https://api.openai.com/v1/models")),
        "anthropic" | "anthropic-api" => (Kind::AnthropicModels, Some("https://api.anthropic.com/v1/models?limit=1000")),
        "google" => (Kind::GoogleModels, Some("https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000")),
        _ => return None,
    })
}

/// Whether an OpenAI model id carries a dated snapshot suffix (`-YYYY-MM-DD`,
/// or a 4-digit MMDD suffix such as `-0613`, `-1106`, `-0125`, `-0301`, `-0314`).
fn is_dated_snapshot(lower: &str) -> bool {
    let bytes = lower.as_bytes();
    if bytes.len() >= 11 {
        for i in 0..=bytes.len() - 11 {
            let seg = &bytes[i..i + 11];
            let end_ok = i + 11 == bytes.len() || bytes[i + 11] == b'-';
            if end_ok
                && seg[0] == b'-'
                && seg[1..5].iter().all(u8::is_ascii_digit)
                && seg[5] == b'-'
                && seg[6..8].iter().all(u8::is_ascii_digit)
                && seg[8] == b'-'
                && seg[9..11].iter().all(u8::is_ascii_digit)
            {
                return true;
            }
        }
    }
    if let Some((_, tail)) = lower.rsplit_once('-')
        && tail.len() == 4
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        let month: u32 = tail[0..2].parse().unwrap_or(0);
        let day: u32 = tail[2..4].parse().unwrap_or(0);
        if (1..=12).contains(&month) && (1..=31).contains(&day) {
            return true;
        }
    }
    false
}

/// Whether an OpenAI `/v1/models` id is a current text/coding chat model
/// rather than an embedding, audio, image, video, moderation, legacy
/// (`gpt-3.5`, `gpt-4`, `gpt-4o`), or dated snapshot model.
fn is_openai_chat_id(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let excluded = [
        "embedding",
        "whisper",
        "tts",
        "dall-e",
        "moderation",
        "transcribe",
        "realtime",
        "audio",
        "image",
        "sora",
        "search",
        "babbage",
        "davinci",
        "curie",
        "ada",
        "instruct",
    ];
    if excluded.iter().any(|word| lower.contains(word)) {
        return false;
    }
    if is_dated_snapshot(&lower) {
        return false;
    }
    if lower.starts_with("gpt-3.5")
        || lower == "gpt-4"
        || lower.starts_with("gpt-4-")
        || lower == "gpt-4o"
        || lower.starts_with("gpt-4o-")
        || lower.starts_with("chatgpt-4o")
    {
        return false;
    }
    lower.starts_with("gpt-")
        || lower.starts_with("chatgpt-")
        || (lower.starts_with('o') && lower.as_bytes().get(1).is_some_and(u8::is_ascii_digit))
}

/// One server to probe.
#[derive(Clone, Debug)]
pub struct Server {
    pub provider: String,
    pub kind: Kind,
    /// The API root models are served from (`…/v1` for local servers).
    pub api_root: String,
    pub api: Api,
    pub api_key: Option<String>,
    pub timeout: Duration,
    /// The model list, when it isn't `{api_root}/models`.
    pub models_url: Option<String>,
    /// Request headers; when empty, `api_key` goes as a bearer token.
    pub headers: Vec<(String, String)>,
}

impl Server {
    fn new(provider: &str, kind: Kind, base_url: &str, api: Api, api_key: Option<String>, timeout: Option<Duration>) -> Self {
        let api_root = api_root(base_url);
        let timeout = timeout.unwrap_or(if is_loopback(&api_root) { LOOPBACK_TIMEOUT } else { REMOTE_TIMEOUT });
        Self { provider: provider.to_owned(), kind, api_root, api, api_key, timeout, models_url: None, headers: Vec::new() }
    }

    /// The server root without `/v1`, for native endpoints.
    fn native_root(&self) -> &str {
        self.api_root.strip_suffix("/v1").unwrap_or(&self.api_root)
    }
}

/// `{base}` → `{base}/v1` unless it already ends in `/v1`.
fn api_root(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let base = if base.contains("://") { base.to_owned() } else { format!("http://{base}") };
    if base.ends_with("/v1") { base } else { format!("{base}/v1") }
}

fn is_loopback(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or(url);
    ["localhost", "127.0.0.1", "[::1]"]
        .iter()
        .any(|loopback| host.strip_prefix(loopback).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/'])))
}

/// The servers to probe: `models.yml` `discovery` providers, plus Ollama and
/// LM Studio unless `models.yml` configures those ids with their own models
/// or discovery. `env` reads environment variables.
pub fn servers(config: &ModelsConfig, env: &dyn Fn(&str) -> Option<String>) -> Vec<Server> {
    let mut servers = Vec::new();
    for (id, provider) in &config.providers {
        let Some(discovery) = &provider.discovery else { continue };
        let kind = match discovery.kind.as_str() {
            "ollama" => Kind::Ollama,
            "lm-studio" => Kind::LmStudio,
            "llama.cpp" => Kind::LlamaCpp,
            "openai-models-list" => Kind::ModelsList,
            other => {
                log::warn!("models.yml: provider {id}: discovery type {other:?} is not supported by dove");
                continue;
            }
        };
        let Some(base_url) = provider.base_url.as_deref().or(match kind {
            Kind::Ollama => Some("http://127.0.0.1:11434"),
            Kind::LmStudio => Some("http://127.0.0.1:1234/v1"),
            Kind::LlamaCpp => Some("http://127.0.0.1:8080"),
            Kind::ModelsList | Kind::AnthropicModels | Kind::GoogleModels | Kind::Custom => None,
        }) else {
            log::warn!("models.yml: provider {id}: discovery needs a baseUrl");
            continue;
        };
        let api = provider.api.as_deref().and_then(|api| super::models_yml::parse_api(api, id)).unwrap_or(match kind {
            Kind::Ollama | Kind::LlamaCpp => Api::OpenAiResponses,
            Kind::LmStudio | Kind::ModelsList | Kind::Custom => Api::OpenAiChat,
            Kind::AnthropicModels => Api::AnthropicMessages,
            Kind::GoogleModels => Api::GoogleGenerativeAi,
        });
        let timeout = discovery.timeout_ms.filter(|ms| *ms > 0).map(Duration::from_millis);
        let key = config.resolve_api_key(id, |name| env(name));
        servers.push(Server::new(id, kind, base_url, api, key, timeout));
    }
    let implicit = |id: &str| config.providers.get(id).is_none_or(|provider| provider.discovery.is_none() && provider.models.is_empty());
    let configured_base = |id: &str| config.providers.get(id).and_then(|provider| provider.base_url.clone());
    if implicit(OLLAMA) {
        let base = configured_base(OLLAMA)
            .or_else(|| env("OLLAMA_BASE_URL"))
            .or_else(|| env("OLLAMA_HOST"))
            .unwrap_or_else(|| "http://127.0.0.1:11434".to_owned());
        let key = env("OLLAMA_API_KEY");
        servers.push(Server::new(OLLAMA, Kind::Ollama, &base, Api::OpenAiResponses, key, None));
    }
    if implicit(LM_STUDIO) {
        let base =
            configured_base(LM_STUDIO).or_else(|| env("LM_STUDIO_BASE_URL")).unwrap_or_else(|| "http://127.0.0.1:1234/v1".to_owned());
        let key = env("LM_STUDIO_API_KEY");
        servers.push(Server::new(LM_STUDIO, Kind::LmStudio, &base, Api::OpenAiChat, key, None));
    }
    servers
}

/// Catalog providers with a `discovery` rule that `creds` signs in to:
/// their model lists, asked with that credential at its host, the
/// `models.yml` `baseUrl`, the provider's base-URL variable, or the
/// catalog's. Providers `models.yml` lists models for or probes itself,
/// the implicit local probes and wires dove doesn't speak are left out.
/// Resolving may refresh a login (network).
pub fn catalog_servers(config: &ModelsConfig, env: &dyn Fn(&str) -> Option<String>, creds: &dyn CredentialSource) -> Vec<Server> {
    let mut servers = Vec::new();
    for spec in &spec::providers().providers {
        let builtin = builtin_discovery(&spec.id);
        let (kind, default_url) = match (&spec.discovery, builtin) {
            (Some(discovery), _) => {
                let kind = match discovery.kind.as_str() {
                    "models" => Kind::ModelsList,
                    "anthropic-models" => Kind::AnthropicModels,
                    "google-models" => Kind::GoogleModels,
                    "llama.cpp" => Kind::LlamaCpp,
                    "custom" if CUSTOM.iter().any(|(id, _)| *id == spec.id) => Kind::Custom,
                    _ => continue,
                };
                (kind, discovery.url.clone())
            }
            (None, Some((kind, url))) => (kind, url.map(str::to_owned)),
            (None, None) => continue,
        };
        // A provider models.yml lists or probes itself is the file's.
        let configured = config.providers.get(&spec.id);
        if spec.id == OLLAMA
            || spec.id == LM_STUDIO
            || configured.is_some_and(|provider| provider.discovery.is_some() || !provider.models.is_empty())
        {
            continue;
        }
        let Some(api) = spec.wire() else { continue };
        if !creds.has_credential(&spec.id) {
            continue;
        }
        let auth = match creds.resolve(&spec.id) {
            Ok(Some(auth)) => auth,
            Ok(None) => continue,
            Err(err) => {
                log::debug!("{} discovery: {err:#}", spec.id);
                continue;
            }
        };
        // A credential with its own host lists models there; a base URL set
        // in models.yml or the environment (a self-hosted gateway) too.
        let catalog_base = spec.base_url.as_deref().map(|base| base.trim_end_matches('/'));
        let base = auth
            .base_url
            .clone()
            .or_else(|| configured.and_then(|provider| provider.base_url.clone()))
            .or_else(|| spec.resolved_base_url(env));
        let Some(base) = base.map(|base| base.trim_end_matches('/').to_owned()) else { continue };
        let models_url = if Some(base.as_str()) == catalog_base { default_url } else { None };
        let token = Some(auth.token.clone()).filter(|token| !token.is_empty());
        let mut headers: Vec<(String, String)> =
            spec.headers.iter().map(|(name, value)| (name.clone(), value.clone())).chain(auth.headers.clone()).collect();
        if let Some(token) = &token {
            match kind {
                Kind::AnthropicModels if auth.kind == AuthKind::ApiKey => headers.push(("x-api-key".into(), token.clone())),
                Kind::GoogleModels => headers.push(("x-goog-api-key".into(), token.clone())),
                _ => headers.push(("Authorization".into(), format!("Bearer {token}"))),
            }
        }
        if kind == Kind::AnthropicModels {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            if auth.kind == AuthKind::OAuth {
                headers.push(("anthropic-beta".into(), "oauth-2025-04-20".into()));
            }
        }
        let mut server = match kind {
            Kind::LlamaCpp => Server::new(&spec.id, kind, &base, api, token, None),
            _ => {
                let timeout = if is_loopback(&base) { LOOPBACK_TIMEOUT } else { REMOTE_TIMEOUT };
                Server { provider: spec.id.clone(), kind, api_root: base, api, api_key: token, timeout, models_url, headers: Vec::new() }
            }
        };
        server.headers = headers;
        servers.push(server);
    }
    servers
}

/// Probe `server`. `Err` when it can't be reached or doesn't list models.
/// `env` supplies `OLLAMA_CONTEXT_LENGTH`. A catalog provider's bundled
/// rows come first; listed ids it doesn't bundle follow with generic limits.
pub fn discover(server: &Server, env: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Vec<Model>> {
    if server.kind == Kind::Custom {
        let Some((_, list)) = CUSTOM.iter().find(|(id, _)| *id == server.provider) else {
            anyhow::bail!("no discovery for {}", server.provider);
        };
        let base = server.models_url.is_none().then_some(server.api_root.as_str());
        return list(server.api_key.as_deref().unwrap_or_default(), base);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(server.timeout)).build().into();
    let url = models_list_url(server);
    let entries = fetch_entries(&agent, server, &url)?;
    let native = match server.kind {
        Kind::LmStudio => get_json(&agent, server, &format!("{}/api/v0/models", server.native_root())).ok(),
        _ => None,
    };
    let ollama_context = env("OLLAMA_CONTEXT_LENGTH").and_then(|value| value.trim().parse::<u32>().ok()).filter(|n| *n > 0);
    let provider: Arc<str> = server.provider.as_str().into();
    let base_url: Arc<str> = server.api_root.as_str().into();
    let compat = default_compat(&server.provider, server.api, &base_url);
    let mut models = spec::provider(&server.provider).map(spec::ProviderSpec::chat_models).unwrap_or_default();
    if models.is_empty() {
        models = super::bundled::models().into_iter().filter(|model| model.provider.as_ref() == server.provider).collect();
    }
    let bundled_count = models.len();
    let bundled: HashSet<Arc<str>> = models.iter().map(|model| model.id.clone()).collect();
    for entry in &entries {
        let id = match server.kind {
            // `models/gemini-3-pro`, chat models only.
            Kind::GoogleModels => {
                let generates = entry
                    .get("supportedGenerationMethods")
                    .and_then(Json::as_array)
                    .is_some_and(|methods| methods.iter().any(|method| method == "generateContent"));
                if !generates {
                    continue;
                }
                entry.get("name").and_then(Json::as_str).map(|name| name.strip_prefix("models/").unwrap_or(name))
            }
            _ => entry.get("id").and_then(Json::as_str),
        };
        let Some(id) = id.filter(|id| !id.is_empty()) else { continue };
        if bundled.contains(id) {
            continue;
        }
        if server.provider == "openai" && !is_openai_chat_id(id) {
            continue;
        }
        let mut found = Found::from_list_entry(entry);
        match server.kind {
            Kind::Ollama => {
                if let Some(show) = ollama_show(&agent, server, id) {
                    if !show.chat {
                        continue;
                    }
                    found.merge(show.found);
                }
                found.context_window = ollama_context.or(found.context_window);
                found.max_tokens = found.max_tokens.or(Some(OLLAMA_MAX_TOKENS));
            }
            Kind::LmStudio => {
                if let Some(meta) = native.as_ref().and_then(|native| lm_studio_entry(native, id)) {
                    if matches!(meta.get("type").and_then(Json::as_str), Some("embeddings" | "embedding" | "decision")) {
                        continue;
                    }
                    found.merge(Found::from_lm_studio(meta));
                }
            }
            Kind::GoogleModels => {
                found.context_window = positive(entry.get("inputTokenLimit")).or(found.context_window);
                found.max_tokens = positive(entry.get("outputTokenLimit")).or(found.max_tokens);
                if let Some(thinking) = entry.get("thinking").and_then(Json::as_bool) {
                    found.reasoning = Some(thinking);
                }
            }
            Kind::AnthropicModels => {
                if let Some(caps) = entry.get("capabilities") {
                    if let Some(supported) = cap_supported(caps, "image_input") {
                        found.images = Some(supported);
                    }
                    if let Some(thinking_supported) = cap_supported(caps, "thinking") {
                        found.reasoning = Some(thinking_supported);
                        if thinking_supported {
                            found.thinking = Some(anthropic_thinking_from_caps(caps));
                        }
                    }
                }
            }
            Kind::LlamaCpp | Kind::ModelsList | Kind::Custom => {}
        }
        let fallback = bundled_family_fallback(id, &models[..bundled_count]);
        let alias = bundled_separator_alias(id, &models[..bundled_count]);
        let context_window =
            found.context_window.or_else(|| alias.or(fallback).map(|model| model.context_window)).unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let max_tokens =
            found.max_tokens.or_else(|| alias.or(fallback).map(|model| model.max_tokens)).unwrap_or(DEFAULT_MAX_TOKENS).min(context_window);
        let images = found.images.or_else(|| alias.or(fallback).map(|model| model.images)).unwrap_or(false);
        let thinking = match found.reasoning {
            Some(false) => None,
            Some(true) => Some(found.thinking.unwrap_or_else(|| default_thinking_spec(server.kind, id, alias.or(fallback)))),
            None => alias.or(fallback).and_then(|model| model.thinking.clone()),
        };
        let pricing = found
            .pricing
            .or_else(|| alias.map(|model| model.pricing.clone()).filter(|p| p.input > 0.0 || p.output > 0.0))
            .unwrap_or_default();
        let name = entry
            .get("display_name")
            .or_else(|| entry.get("displayName"))
            .or_else(|| entry.get("model_spec").and_then(|spec| spec.get("name")))
            .and_then(Json::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(id);
        models.push(Model {
            provider: provider.clone(),
            id: id.into(),
            name: name.into(),
            api: server.api,
            base_url: base_url.clone(),
            context_window,
            max_tokens,
            images,
            thinking,
            pricing,
            compat: compat.clone(),
            headers: Vec::new(),
        });
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

fn models_list_url(server: &Server) -> String {
    server.models_url.clone().unwrap_or_else(|| match server.kind {
        Kind::AnthropicModels if !server.api_root.ends_with("/v1") => format!("{}/v1/models?limit=1000", server.api_root),
        Kind::AnthropicModels => format!("{}/models?limit=1000", server.api_root),
        Kind::GoogleModels => format!("{}/models?pageSize=1000", server.api_root),
        _ => format!("{}/models", server.api_root),
    })
}

fn append_query_param(base: &str, key: &str, value: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!("{base}{sep}{key}={encoded}")
}

/// Fetch one or more pages from a model list endpoint, following Anthropic
/// (`has_more`/`last_id`) and Google (`nextPageToken`) pagination tokens.
fn fetch_entries(agent: &ureq::Agent, server: &Server, base_url: &str) -> anyhow::Result<Vec<Json>> {
    let field = if server.kind == Kind::GoogleModels { "models" } else { "data" };
    let mut entries = Vec::new();
    let mut seen_tokens = HashSet::new();
    let mut url = base_url.to_owned();
    for _ in 0..MAX_DISCOVERY_PAGES {
        let list = get_json(agent, server, &url)?;
        let page = list.get(field).and_then(Json::as_array).with_context(|| format!("no `{field}` array in the model list"))?;
        entries.extend(page.iter().cloned());
        let next = match server.kind {
            Kind::GoogleModels => {
                list.get("nextPageToken").and_then(Json::as_str).filter(|token| !token.is_empty()).map(|token| ("pageToken", token))
            }
            Kind::AnthropicModels => (list.get("has_more").and_then(Json::as_bool) == Some(true))
                .then(|| list.get("last_id").and_then(Json::as_str).filter(|token| !token.is_empty()))
                .flatten()
                .map(|token| ("after_id", token)),
            _ => None,
        };
        let Some((param, token)) = next else { break };
        if !seen_tokens.insert(token.to_owned()) {
            break;
        }
        url = append_query_param(base_url, param, token);
    }
    Ok(entries)
}

fn get_json(agent: &ureq::Agent, server: &Server, url: &str) -> anyhow::Result<Json> {
    let mut request = agent.get(url).header("Accept", "application/json");
    if server.headers.is_empty() {
        if let Some(key) = &server.api_key {
            request = request.header("Authorization", format!("Bearer {key}"));
        }
    } else {
        for (name, value) in &server.headers {
            request = request.header(name.as_str(), value.as_str());
        }
    }
    let mut response = request.call().with_context(|| format!("GET {url}"))?;
    anyhow::ensure!(response.status().as_u16() == 200, "GET {url}: {}", response.status());
    let text = response.body_mut().read_to_string().with_context(|| format!("GET {url}"))?;
    serde_json::from_str(&text).with_context(|| format!("GET {url}: not JSON"))
}

/// What a server reports about one model.
#[derive(Default)]
struct Found {
    context_window: Option<u32>,
    max_tokens: Option<u32>,
    images: Option<bool>,
    reasoning: Option<bool>,
    /// Explicit thinking control parsed from a provider's capability schema.
    thinking: Option<ThinkingSpec>,
    /// The price the list gives it, if any.
    pricing: Option<Pricing>,
}

/// Read a capability flag that is either a bare boolean or `{ "supported": bool }`.
fn cap_supported(container: &Json, key: &str) -> Option<bool> {
    let value = container.get(key)?;
    value.as_bool().or_else(|| value.get("supported").and_then(Json::as_bool))
}

fn has_modality(value: Option<&Json>, target: &str) -> Option<bool> {
    let items = value?.as_array()?;
    Some(items.iter().any(|item| item.as_str().is_some_and(|s| s.eq_ignore_ascii_case(target))))
}

fn parse_effort_array(value: Option<&Json>) -> Vec<Effort> {
    let Some(items) = value.and_then(Json::as_array) else { return Vec::new() };
    let mut efforts: Vec<Effort> = items.iter().filter_map(|v| v.as_str().and_then(super::bundled::parse_effort)).collect();
    efforts.sort();
    efforts.dedup();
    efforts
}

fn parse_anthropic_effort_caps(effort: Option<&Json>) -> Vec<Effort> {
    let Some(effort) = effort else { return Vec::new() };
    if effort.get("supported").and_then(Json::as_bool) == Some(false) {
        return Vec::new();
    }
    if effort.is_array() {
        return parse_effort_array(Some(effort));
    }
    let mut levels: Vec<Effort> = ["minimal", "low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .filter(|level| cap_supported(effort, level) == Some(true))
        .filter_map(super::bundled::parse_effort)
        .collect();
    levels.sort();
    levels.dedup();
    levels
}

/// Map Anthropic's `capabilities.thinking` and `capabilities.effort` onto a
/// [`ThinkingSpec`].
fn anthropic_thinking_from_caps(caps: &Json) -> ThinkingSpec {
    let types = caps.get("thinking").and_then(|thinking| thinking.get("types"));
    let adaptive = types.and_then(|types| cap_supported(types, "adaptive")) == Some(true);
    let enabled = types.and_then(|types| cap_supported(types, "enabled")) == Some(true);
    let efforts = parse_anthropic_effort_caps(caps.get("effort"));
    if adaptive || (!enabled && !efforts.is_empty()) {
        let efforts = if efforts.is_empty() { ANTHROPIC_ADAPTIVE_EFFORTS.to_vec() } else { efforts };
        ThinkingSpec { mode: ThinkingMode::AnthropicAdaptive, efforts, budgets: None }
    } else {
        ThinkingSpec { mode: ThinkingMode::Budget, efforts: ANTHROPIC_BUDGET_EFFORTS.to_vec(), budgets: None }
    }
}

fn default_thinking_spec(kind: Kind, id: &str, fallback: Option<&Model>) -> ThinkingSpec {
    match kind {
        Kind::GoogleModels => {
            let mode = if id.to_ascii_lowercase().starts_with("gemini-2.") { ThinkingMode::Budget } else { ThinkingMode::GoogleLevel };
            ThinkingSpec { mode, efforts: vec![Effort::Low, Effort::Medium, Effort::High], budgets: None }
        }
        Kind::AnthropicModels => fallback.and_then(|model| model.thinking.clone()).unwrap_or_else(|| ThinkingSpec {
            mode: ThinkingMode::AnthropicAdaptive,
            efforts: ANTHROPIC_ADAPTIVE_EFFORTS.to_vec(),
            budgets: None,
        }),
        _ => fallback.and_then(|model| model.thinking.clone()).unwrap_or_else(|| ThinkingSpec {
            mode: ThinkingMode::Effort,
            efforts: vec![Effort::Low, Effort::Medium, Effort::High],
            budgets: None,
        }),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FamilyKey {
    family: &'static str,
    line: &'static str,
    healthcare: bool,
    dated: bool,
    version: Vec<u32>,
}

fn model_family(id: &str) -> Option<FamilyKey> {
    let bare = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
    let tokens: Vec<&str> = bare.split(['-', '.', '_', ':', '@']).filter(|token| !token.is_empty()).collect();
    let first = tokens.first().copied()?;
    let has = |word: &str| tokens.contains(&word);
    let dated = tokens.iter().any(|token| token.len() >= 6 && token.bytes().all(|b| b.is_ascii_digit()));
    let healthcare = has("healthcare");
    let version: Vec<u32> = tokens
        .iter()
        .filter(|token| token.len() <= 3)
        .filter_map(|token| {
            let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .collect();
    let (family, line) = match first {
        "claude" => {
            let line = if has("opus") {
                "opus"
            } else if has("sonnet") {
                "sonnet"
            } else if has("haiku") {
                "haiku"
            } else if has("fable") {
                "fable"
            } else if has("mythos") {
                "mythos"
            } else {
                ""
            };
            ("claude", line)
        }
        "gpt" => {
            let line = if has("astra") {
                "astra"
            } else if has("sol") {
                "sol"
            } else if has("terra") {
                "terra"
            } else if has("luna") {
                "luna"
            } else if has("pro") {
                "pro"
            } else if has("mini") {
                "mini"
            } else if has("nano") {
                "nano"
            } else {
                ""
            };
            ("gpt", line)
        }
        "gemini" => {
            let line = if has("pro") {
                "pro"
            } else if has("flash") && has("lite") {
                "flash-lite"
            } else if has("flash") {
                "flash"
            } else {
                ""
            };
            ("gemini", line)
        }
        token if token.starts_with('o') && token.as_bytes().get(1).is_some_and(u8::is_ascii_digit) => {
            let line = if has("mini") {
                "mini"
            } else if has("pro") {
                "pro"
            } else {
                ""
            };
            ("openai-o", line)
        }
        "deepseek" => {
            let line = if has("pro") || has("reasoner") || has("r1") {
                "pro"
            } else if has("flash") {
                "flash"
            } else if has("chat") {
                "chat"
            } else {
                ""
            };
            let version: Vec<u32> = tokens
                .iter()
                .skip(1)
                .flat_map(|token| {
                    let body = token.strip_prefix('v').or_else(|| token.strip_prefix('r')).unwrap_or(token);
                    body.split('p').collect::<Vec<_>>()
                })
                .filter(|part| !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit()))
                .filter_map(|part| part.parse::<u32>().ok())
                .collect();
            return Some(FamilyKey { family: "deepseek", line, healthcare, dated, version });
        }
        _ => return None,
    };
    Some(FamilyKey { family, line, healthcare, dated, version })
}

/// Exact same-provider bundled row differing only in punctuation separators
/// (for example `deepseek-v4.1-flash-1214` vs bundled `deepseek-v4-1-flash-1214`,
/// or `deepseek-v4.1-flash-1017-uncensored` vs `deepseek-v4-1-flash-1017-uncensored`).
/// Never matches a different version, tier, or modifier.
fn bundled_separator_alias<'a>(id: &str, bundled: &'a [Model]) -> Option<&'a Model> {
    let normalize = |s: &str| s.to_ascii_lowercase().replace(['.', '_'], "-");
    let target = normalize(id);
    bundled.iter().find(|model| normalize(&model.id) == target)
}

/// Closest bundled sibling of the same provider and model family, used to fill
/// limits and capabilities that a minimal `/v1/models` endpoint omits (such as
/// OpenAI's `/v1/models` or proxies without `capabilities`). Never used for
/// pricing.
fn bundled_family_fallback<'a>(id: &str, bundled: &'a [Model]) -> Option<&'a Model> {
    let target = model_family(id)?;
    let pick = |wanted_family: &str| {
        bundled
            .iter()
            .filter_map(|model| {
                let key = model_family(&model.id)?;
                (key.family == wanted_family).then_some((model, key))
            })
            .max_by(|(a, ak), (b, bk)| {
                let same_line = |k: &FamilyKey| k.line == target.line;
                let same_healthcare = |k: &FamilyKey| k.healthcare == target.healthcare;
                same_line(ak)
                    .cmp(&same_line(bk))
                    .then(same_healthcare(ak).cmp(&same_healthcare(bk)))
                    .then(bk.dated.cmp(&ak.dated))
                    .then(ak.version.cmp(&bk.version))
                    .then(a.id.cmp(&b.id))
            })
            .map(|(model, _)| model)
    };
    pick(target.family).or_else(|| (target.family == "openai-o").then(|| pick("gpt")).flatten())
}

/// A model list's `pricing` in US dollars per 1M tokens, either as CoralBricks
/// lists it (`{"currency": "USD", "unit": "per_1m_tokens", "input": "0.19",
/// "output": "0.60", "cached_input": "0.008", "cache_write": "0.00"}`) or as
/// Venice lists it under `model_spec.pricing` (`{"input": {"usd": 0.15},
/// "output": {"usd": 0.6}, "cache_input": {"usd": 0.0075}}`). A cache write of
/// 0 means written tokens pay the input price ("There is no cache write").
fn list_pricing(entry: &Json) -> Option<Pricing> {
    if let Some(pricing) = entry.get("pricing") {
        let text = |key: &str| pricing.get(key).and_then(Json::as_str);
        if text("unit") == Some("per_1m_tokens") && !text("currency").is_some_and(|currency| !currency.eq_ignore_ascii_case("usd")) {
            let rate = |key: &str| {
                let value = pricing.get(key)?;
                value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|rate: &f64| rate.is_finite() && *rate >= 0.)
            };
            if let (Some(input), Some(output)) = (rate("input"), rate("output")) {
                let cache_read = rate("cached_input").or_else(|| rate("cache_read")).unwrap_or(input);
                let cache_write = rate("cache_write").filter(|rate| *rate > 0.).unwrap_or(input);
                return Some(Pricing { input, output, cache_read, cache_write });
            }
        }
        if let Some(parsed) = parse_venice_pricing_object(pricing, true) {
            return Some(parsed);
        }
    }
    let venice = entry.get("model_spec")?.get("pricing")?;
    parse_venice_pricing_object(venice, false)
}

/// Parse Venice-style pricing objects (`{"input": {"usd": 0.15}, "output": {"usd": 0.6}, ...}`).
/// When `require_usd_key` is true (top-level `pricing`), requires explicit `"usd"` sub-fields
/// so bare or non-USD shapes are never misread.
fn parse_venice_pricing_object(venice: &Json, require_usd_key: bool) -> Option<Pricing> {
    let parse_rate =
        |value: &Json| value.as_f64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|rate: &f64| rate.is_finite() && *rate >= 0.);
    let usd = |key: &str| {
        let value = venice.get(key)?;
        let from_usd = value.get("usd").and_then(parse_rate);
        if require_usd_key { from_usd } else { from_usd.or_else(|| parse_rate(value)) }
    };
    let (input, output) = (usd("input")?, usd("output")?);
    let cache_read = usd("cache_input").or_else(|| usd("cached_input")).or_else(|| usd("cache_read")).unwrap_or(input);
    let cache_write = usd("cache_write").filter(|rate| *rate > 0.).unwrap_or(input);
    Some(Pricing { input, output, cache_read, cache_write })
}

fn positive(value: Option<&Json>) -> Option<u32> {
    value.and_then(Json::as_f64).filter(|n| *n >= 1.0).map(|n| n.min(u32::MAX as f64) as u32)
}

impl Found {
    /// The generic `/v1/models` rules: `max_model_len` over
    /// `context_length`, `max_input_tokens`, Venice's `model_spec`, else
    /// `limits.max_input_tokens + max_output_tokens`; the output cap from
    /// `limits.max_output_tokens`, then the top-level and gateway spellings.
    fn from_list_entry(entry: &Json) -> Self {
        let limits = entry.get("limits");
        let model_spec = entry.get("model_spec");
        let limit_in = positive(limits.and_then(|limits| limits.get("max_input_tokens")));
        let limit_out = positive(limits.and_then(|limits| limits.get("max_output_tokens")));
        let context_window = positive(entry.get("max_model_len"))
            .or_else(|| positive(entry.get("context_length")))
            .or_else(|| positive(entry.get("max_input_tokens")))
            .or_else(|| positive(model_spec.and_then(|spec| spec.get("availableContextTokens"))))
            .or_else(|| limit_in?.checked_add(limit_out?));
        let max_tokens = limit_out
            .or_else(|| positive(entry.get("max_output_tokens")))
            .or_else(|| positive(entry.get("max_completion_tokens")))
            .or_else(|| positive(entry.get("top_provider").and_then(|top| top.get("max_completion_tokens"))))
            .or_else(|| positive(model_spec.and_then(|spec| spec.get("maxCompletionTokens"))))
            .or_else(|| positive(entry.get("max_tokens")));
        let caps = entry.get("capabilities");
        let spec_caps = model_spec.and_then(|spec| spec.get("capabilities"));
        let images = caps
            .and_then(|caps| {
                cap_supported(caps, "image_input").or_else(|| cap_supported(caps, "vision")).or_else(|| cap_supported(caps, "image"))
            })
            .or_else(|| spec_caps.and_then(|caps| caps.get("supportsVision").and_then(Json::as_bool)))
            .or_else(|| has_modality(entry.get("architecture").and_then(|arch| arch.get("input_modalities")), "image"))
            .or_else(|| has_modality(entry.get("input_modalities"), "image"))
            .or_else(|| has_modality(entry.get("modalities").and_then(|m| m.get("input")), "image"));
        let supported_params = strings(entry.get("supported_parameters"));
        let reasoning = caps
            .and_then(|caps| cap_supported(caps, "reasoning").or_else(|| cap_supported(caps, "thinking")))
            .or_else(|| spec_caps.and_then(|caps| caps.get("supportsReasoning").and_then(Json::as_bool)))
            .or_else(|| supported_params.iter().any(|param| param == "reasoning" || param == "include_reasoning").then_some(true));
        let spec_efforts = parse_effort_array(spec_caps.and_then(|caps| caps.get("reasoningEffortOptions")));
        let thinking = (reasoning == Some(true) && !spec_efforts.is_empty()).then_some(ThinkingSpec {
            mode: ThinkingMode::Effort,
            efforts: spec_efforts,
            budgets: None,
        });
        Self { context_window, max_tokens, images, reasoning, thinking, pricing: list_pricing(entry) }
    }

    fn from_lm_studio(entry: &Json) -> Self {
        let loaded =
            (entry.get("state").and_then(Json::as_str) == Some("loaded")).then(|| positive(entry.get("loaded_context_length"))).flatten();
        let context_window = loaded.or_else(|| positive(entry.get("max_context_length"))).or_else(|| positive(entry.get("context_length")));
        let capabilities = strings(entry.get("capabilities"));
        let images =
            entry.get("type").and_then(Json::as_str) == Some("vlm") || capabilities.iter().any(|cap| cap == "vision" || cap == "image");
        Self {
            context_window,
            max_tokens: None,
            images: Some(images),
            reasoning: Some(capabilities.iter().any(|cap| cap == "reasoning")),
            thinking: None,
            pricing: None,
        }
    }

    fn merge(&mut self, other: Found) {
        self.context_window = other.context_window.or(self.context_window);
        self.max_tokens = other.max_tokens.or(self.max_tokens);
        self.images = match (self.images, other.images) {
            (Some(a), Some(b)) => Some(a || b),
            (a, b) => b.or(a),
        };
        self.reasoning = match (self.reasoning, other.reasoning) {
            (Some(a), Some(b)) => Some(a || b),
            (a, b) => b.or(a),
        };
        if other.thinking.is_some() {
            self.thinking = other.thinking;
        }
        if other.pricing.is_some() {
            self.pricing = other.pricing;
        }
    }
}

fn strings(value: Option<&Json>) -> Vec<String> {
    value
        .and_then(Json::as_array)
        .map(|items| items.iter().filter_map(Json::as_str).map(str::to_ascii_lowercase).collect())
        .unwrap_or_default()
}

struct OllamaShow {
    /// Generates text (not an embedding-only model).
    chat: bool,
    found: Found,
}

/// `POST /api/show`: `model_info.<arch>.context_length` and `capabilities`
/// (`completion`, `tools`, `vision`, `thinking`, `embedding`).
fn ollama_show(agent: &ureq::Agent, server: &Server, id: &str) -> Option<OllamaShow> {
    let url = format!("{}/api/show", server.native_root());
    let mut request = agent.post(&url).header("Content-Type", "application/json").header("Accept", "application/json");
    if let Some(key) = &server.api_key {
        request = request.header("Authorization", format!("Bearer {key}"));
    }
    let mut response = request.send(serde_json::json!({ "model": id }).to_string()).ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let body: Json = serde_json::from_str(&response.body_mut().read_to_string().ok()?).ok()?;
    let context_window = body.get("model_info").and_then(Json::as_object).and_then(|info| {
        info.iter()
            .filter(|(key, _)| key.ends_with(".context_length") || key.ends_with(".num_ctx") || key.ends_with(".context_window"))
            .find_map(|(_, value)| positive(Some(value)))
    });
    let capabilities = strings(body.get("capabilities"));
    let chat = capabilities.is_empty() || capabilities.iter().any(|cap| cap == "completion");
    Some(OllamaShow {
        chat,
        found: Found {
            context_window,
            max_tokens: None,
            images: Some(capabilities.iter().any(|cap| cap == "vision")),
            reasoning: Some(capabilities.iter().any(|cap| cap == "thinking")),
            thinking: None,
            pricing: None,
        },
    })
}

fn lm_studio_entry<'a>(native: &'a Json, id: &str) -> Option<&'a Json> {
    native.get("data")?.as_array()?.iter().find(|entry| entry.get("id").and_then(Json::as_str) == Some(id))
}

#[cfg(test)]
pub(super) mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    /// A one-thread HTTP server answering `routes` (`"GET /v1/models"` →
    /// body) until the test ends.
    pub(in crate::catalog) fn serve(routes: Vec<(&'static str, String)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let mut parts = line.split_whitespace();
                let key = format!("{} {}", parts.next().unwrap(), parts.next().unwrap());
                let body = String::from_utf8(body).unwrap();
                let key = if key == "POST /api/show" { format!("{key} {body}") } else { key };
                let (status, reply) = match routes.iter().find(|(route, _)| *route == key) {
                    Some((_, reply)) => ("200 OK", reply.clone()),
                    None => ("404 Not Found", String::from("{}")),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        base
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn ollama_models_use_api_show() {
        let base = serve(vec![
            ("GET /v1/models", r#"{"data":[{"id":"qwen3:8b"},{"id":"nomic-embed-text"},{"id":"llava"}]}"#.into()),
            (
                r#"POST /api/show {"model":"qwen3:8b"}"#,
                r#"{"capabilities":["completion","tools","thinking"],"model_info":{"general.architecture":"qwen3","qwen3.context_length":40960}}"#.into(),
            ),
            (r#"POST /api/show {"model":"nomic-embed-text"}"#, r#"{"capabilities":["embedding"]}"#.into()),
            (r#"POST /api/show {"model":"llava"}"#, r#"{"capabilities":["completion","vision"],"model_info":{}}"#.into()),
        ]);
        let server = Server::new(OLLAMA, Kind::Ollama, &base, Api::OpenAiResponses, None, Some(Duration::from_secs(5)));
        let models = discover(&server, &no_env).unwrap();
        let ids: Vec<_> = models.iter().map(|model| model.id.as_ref()).collect();
        assert_eq!(ids, vec!["llava", "qwen3:8b"]);
        let qwen = &models[1];
        assert_eq!(qwen.base_url.as_ref(), format!("{base}/v1"));
        assert_eq!(qwen.api, Api::OpenAiResponses);
        assert_eq!((qwen.context_window, qwen.max_tokens), (40_960, OLLAMA_MAX_TOKENS));
        assert!(qwen.thinking.is_some() && !qwen.images);
        assert!(models[0].images);
        assert_eq!(models[0].context_window, DEFAULT_CONTEXT_WINDOW);

        let pinned = |name: &str| (name == "OLLAMA_CONTEXT_LENGTH").then(|| "8192".to_owned());
        assert!(discover(&server, &pinned).unwrap().iter().all(|model| model.context_window == 8_192));
    }

    #[test]
    fn lm_studio_models_use_native_metadata() {
        let base = serve(vec![
            ("GET /v1/models", r#"{"data":[{"id":"gemma-3-12b"},{"id":"text-embedding-nomic"},{"id":"qwen2.5-coder"}]}"#.into()),
            (
                "GET /api/v0/models",
                r#"{"data":[{"id":"gemma-3-12b","type":"vlm","state":"loaded","loaded_context_length":8192,"max_context_length":131072},
                    {"id":"text-embedding-nomic","type":"embeddings"},
                    {"id":"qwen2.5-coder","type":"llm","state":"not-loaded","max_context_length":32768}]}"#
                    .into(),
            ),
        ]);
        let server = Server::new(LM_STUDIO, Kind::LmStudio, &format!("{base}/v1"), Api::OpenAiChat, None, None);
        let models = discover(&server, &no_env).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!((models[0].id.as_ref(), models[0].context_window, models[0].images), ("gemma-3-12b", 8_192, true));
        assert_eq!(models[0].max_tokens, 8_192);
        assert_eq!((models[1].id.as_ref(), models[1].context_window), ("qwen2.5-coder", 32_768));
        assert_eq!(models[1].compat.max_tokens_field, crate::types::MaxTokensField::MaxTokens);
    }

    /// A server that refuses the connection. Its port stays bound, but not
    /// listening, for the whole test: freed, another test's server could
    /// take it and answer.
    #[test]
    fn unreachable_server_is_an_error() {
        let held = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, Some(socket2::Protocol::TCP)).unwrap();
        held.bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into()).unwrap();
        let base = format!("http://{}", held.local_addr().unwrap().as_socket().unwrap());
        let server = Server::new(OLLAMA, Kind::Ollama, &base, Api::OpenAiResponses, None, None);
        assert!(discover(&server, &no_env).is_err());
        drop(held);
    }

    #[test]
    fn implicit_servers_follow_env_and_config() {
        let env = |name: &str| (name == "OLLAMA_HOST").then(|| "127.0.0.1:11500".to_owned());
        let implicit = servers(&ModelsConfig::default(), &env);
        assert_eq!(implicit.len(), 2);
        assert_eq!(implicit[0].api_root, "http://127.0.0.1:11500/v1");
        assert_eq!(implicit[1].api_root, "http://127.0.0.1:1234/v1");
        assert_eq!(implicit[0].timeout, LOOPBACK_TIMEOUT);

        let config = ModelsConfig::parse(
            "providers:\n  ollama:\n    models:\n      - id: fixed\n  box:\n    baseUrl: http://10.0.0.2:8000\n    discovery: { type: openai-models-list }\n",
        )
        .unwrap();
        let configured = servers(&config, &no_env);
        assert_eq!(configured.iter().map(|server| server.provider.as_str()).collect::<Vec<_>>(), vec!["box", LM_STUDIO]);
        assert_eq!(configured[0].api_root, "http://10.0.0.2:8000/v1");
        assert_eq!(configured[0].timeout, REMOTE_TIMEOUT);
    }

    /// Keys for the listed providers only.
    struct Keys(&'static [&'static str]);

    impl CredentialSource for Keys {
        fn resolve(&self, provider: &str) -> anyhow::Result<Option<crate::types::ResolvedAuth>> {
            Ok(self.0.contains(&provider).then(|| crate::types::ResolvedAuth {
                kind: AuthKind::ApiKey,
                token: format!("{provider}-key"),
                ..Default::default()
            }))
        }
        fn report_failure(&self, _: i64, _: crate::types::ErrorClass) {}
    }

    #[test]
    fn signed_in_catalog_providers_list_their_models() {
        let config = ModelsConfig::default();
        let env = |name: &str| (name == "LITELLM_BASE_URL").then(|| "http://gpu-box:4000/v1/".to_owned());
        let servers = catalog_servers(&config, &env, &Keys(&["deepseek", "umans", "ollama", "litellm"]));
        let ids: Vec<&str> = servers.iter().map(|server| server.provider.as_str()).collect();
        assert_eq!(ids, ["umans", "deepseek", "litellm"], "signed-in providers with a discovery rule, ollama probed implicitly");
        let litellm = &servers[2];
        assert_eq!((litellm.api_root.as_str(), litellm.models_url.as_deref()), ("http://gpu-box:4000/v1", None));
        let deepseek = &servers[1];
        assert_eq!(deepseek.models_url.as_deref(), Some("https://api.deepseek.com/v1/models"));
        assert!(deepseek.headers.contains(&("Authorization".to_owned(), "Bearer deepseek-key".to_owned())));
        let umans = &servers[0];
        assert_eq!(umans.kind, Kind::AnthropicModels);
        assert!(umans.headers.contains(&("x-api-key".to_owned(), "umans-key".to_owned())));

        // Listed ids join the bundled rows; bundled metadata wins.
        let base = serve(vec![("GET /v1/models", r#"{"data":[{"id":"deepseek-v4-pro"},{"id":"deepseek-v9"}]}"#.to_owned())]);
        let server =
            Server { models_url: Some(format!("{base}/v1/models")), api_root: "https://api.deepseek.com".into(), ..deepseek.clone() };
        let models = discover(&server, &|_| None).unwrap();
        let bundled = spec::provider("deepseek").unwrap().models.len();
        assert_eq!(models.len(), bundled + 1);
        let pro = models.iter().find(|model| model.id.as_ref() == "deepseek-v4-pro").unwrap();
        assert!(pro.pricing.input > 0.0);
        let new = models.iter().find(|model| model.id.as_ref() == "deepseek-v9").unwrap();
        assert_eq!((new.api, new.base_url.as_ref()), (Api::OpenAiChat, "https://api.deepseek.com"));
    }

    /// A list that gives its models' prices (CoralBricks' `/v1/models`)
    /// prices them: a model it lists is never counted as $0 for want of a
    /// bundled row. Other shapes give no price.
    #[test]
    fn a_model_list_with_prices_prices_its_models() {
        let list = r#"{"data":[
            {"id":"flash","pricing":{"currency":"USD","unit":"per_1m_tokens","input":"0.19","output":"0.60","cached_input":"0.008","cache_write":"0.00"}},
            {"id":"numbers","pricing":{"unit":"per_1m_tokens","input":1,"output":2,"cache_write":1.25}},
            {"id":"per-token","pricing":{"prompt":"0.0000003","completion":"0.0000012"}},
            {"id":"euros","pricing":{"currency":"EUR","unit":"per_1m_tokens","input":"1","output":"2"}},
            {"id":"bare"}
        ]}"#;
        let base = serve(vec![("GET /v1/models", list.to_owned())]);
        let server = Server::new("scratch-list", Kind::ModelsList, &base, Api::OpenAiChat, None, None);
        let models = discover(&server, &|_| None).unwrap();
        let price = |id: &str| models.iter().find(|model| model.id.as_ref() == id).unwrap().pricing.clone();
        assert_eq!(
            price("flash"),
            Pricing { input: 0.19, output: 0.6, cache_read: 0.008, cache_write: 0.19 },
            "no cache write: written tokens pay the input price"
        );
        assert_eq!(price("numbers"), Pricing { input: 1., output: 2., cache_read: 1., cache_write: 1.25 });
        for unpriced in ["per-token", "euros", "bare"] {
            assert_eq!(price(unpriced), Pricing::default(), "{unpriced}");
        }
    }

    #[test]
    fn venice_model_spec_pricing_is_parsed_into_discovered_models() {
        let list = r#"{"data":[
            {"id":"venice-deepseek-next","model_spec":{"name":"DeepSeek Next","pricing":{"input":{"usd":0.15},"output":{"usd":0.6},"cache_input":{"usd":0.0075}}}},
            {"id":"venice-with-write","model_spec":{"pricing":{"input":{"usd":"0.5"},"output":{"usd":"2.0"},"cache_read":{"usd":"0.05"},"cache_write":{"usd":"0.625"}}}},
            {"id":"venice-no-cache","model_spec":{"pricing":{"input":{"usd":1.0},"output":{"usd":3.0},"cache_write":{"usd":0}}}},
            {"id":"venice-negative","model_spec":{"pricing":{"input":{"usd":-0.1},"output":{"usd":1.0}}}},
            {"id":"venice-diem-only","model_spec":{"pricing":{"input":{"diem":0.15},"output":{"diem":0.6}}}}
        ]}"#;
        let base = serve(vec![("GET /v1/models", list.to_owned())]);
        let server = Server::new("scratch-venice", Kind::ModelsList, &base, Api::OpenAiChat, None, None);
        let models = discover(&server, &|_| None).unwrap();
        let price = |id: &str| models.iter().find(|model| model.id.as_ref() == id).unwrap().pricing.clone();
        assert_eq!(
            price("venice-deepseek-next"),
            Pricing { input: 0.15, output: 0.6, cache_read: 0.0075, cache_write: 0.15 },
            "Venice cache_input maps to cache_read and omitted cache_write bills at input"
        );
        assert_eq!(price("venice-with-write"), Pricing { input: 0.5, output: 2.0, cache_read: 0.05, cache_write: 0.625 });
        assert_eq!(price("venice-no-cache"), Pricing { input: 1.0, output: 3.0, cache_read: 1.0, cache_write: 1.0 });
        for unpriced in ["venice-negative", "venice-diem-only"] {
            assert_eq!(price(unpriced), Pricing::default(), "{unpriced}");
        }

        // Bundled venice/deepseek-v4-1-flash-1214 row carries exact rates too.
        let bundled = spec::provider("venice")
            .unwrap()
            .chat_models()
            .into_iter()
            .find(|m| m.id.as_ref() == "deepseek-v4-1-flash-1214")
            .expect("deepseek-v4-1-flash-1214 bundled under venice");
        assert_eq!(bundled.pricing, Pricing { input: 0.15, output: 0.6, cache_read: 0.0075, cache_write: 0.0 });
        assert_eq!((bundled.context_window, bundled.max_tokens), (1_000_000, 262_144));

        // Dot-vs-hyphen punctuation aliases on the same provider (e.g. `deepseek-v4.1-flash-1214`
        // matching bundled `deepseek-v4-1-flash-1214`) inherit exact bundled rates & limits,
        // while truly new variants (like `-1214-uncensored` without list pricing) inherit DeepSeek
        // family limits/thinking without inventing prices.
        let alias_list = r#"{"data":[
            {"id":"deepseek-v4.1-flash-1214"},
            {"id":"deepseek-v4.1-flash-1214-uncensored"},
            {"id":"deepseek-v4.1-flash-1214-uncensored-priced","pricing":{"input":{"usd":0.165},"output":{"usd":0.66},"cache_input":{"usd":0.00825}}}
        ]}"#;
        let alias_base = serve(vec![("GET /v1/models", alias_list.to_owned())]);
        let venice_server = Server::new("venice", Kind::ModelsList, &alias_base, Api::OpenAiChat, None, None);
        let venice_models = discover(&venice_server, &|_| None).unwrap();
        let find = |id: &str| venice_models.iter().find(|m| m.id.as_ref() == id).unwrap();
        let dot_alias = find("deepseek-v4.1-flash-1214");
        assert_eq!(dot_alias.pricing, Pricing { input: 0.15, output: 0.6, cache_read: 0.0075, cache_write: 0.0 });
        assert_eq!((dot_alias.context_window, dot_alias.max_tokens), (1_000_000, 262_144));
        let unpriced_variant = find("deepseek-v4.1-flash-1214-uncensored");
        assert_eq!(unpriced_variant.pricing, Pricing::default(), "never invent prices for an unbundled modifier");
        assert_eq!(unpriced_variant.context_window, 1_000_000, "DeepSeek family fallback fills context window");
        assert!(unpriced_variant.thinking.is_some(), "DeepSeek family fallback fills thinking spec");
        let top_level_priced = find("deepseek-v4.1-flash-1214-uncensored-priced");
        assert_eq!(top_level_priced.pricing, Pricing { input: 0.165, output: 0.66, cache_read: 0.00825, cache_write: 0.165 });
    }

    #[test]
    fn bundled_major_providers_and_codex_have_live_discovery_servers() {
        let config = ModelsConfig::default();
        let servers = catalog_servers(&config, &no_env, &Keys(&["openai-codex", "openai", "anthropic-api", "google"]));
        let ids: Vec<&str> = servers.iter().map(|s| s.provider.as_str()).collect();
        assert_eq!(ids, ["openai-codex", "anthropic-api", "openai", "google"]);
        assert_eq!(servers[0].kind, Kind::Custom);
        assert_eq!(servers[1].kind, Kind::AnthropicModels);
        assert_eq!(servers[1].models_url.as_deref(), Some("https://api.anthropic.com/v1/models?limit=1000"));
        assert_eq!(servers[2].kind, Kind::ModelsList);
        assert_eq!(servers[3].kind, Kind::GoogleModels);
        assert_eq!(servers[3].models_url.as_deref(), Some("https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000"));

        // OpenAI discovery merges newly released chat models with bundled metadata and skips non-chat,
        // legacy (`gpt-3.5`, `gpt-4`, `gpt-4o`), and dated snapshot IDs.
        let base = serve(vec![(
            "GET /v1/models",
            r#"{"data":[
                {"id":"gpt-6.3-astra"},
                {"id":"gpt-6.4-preview"},
                {"id":"o4-mini"},
                {"id":"gpt-3.5-turbo"},
                {"id":"gpt-3.5-turbo-0125"},
                {"id":"gpt-4"},
                {"id":"gpt-4-0613"},
                {"id":"gpt-4-turbo-2024-04-09"},
                {"id":"gpt-4o"},
                {"id":"gpt-4o-mini"},
                {"id":"gpt-4o-2024-08-06"},
                {"id":"chatgpt-4o-latest"},
                {"id":"gpt-5.4-2026-03-01"},
                {"id":"o3-2025-04-16"},
                {"id":"whisper-1"},
                {"id":"text-embedding-3-large"}
            ]}"#
            .to_owned(),
        )]);
        let openai_server = Server { models_url: Some(format!("{base}/v1/models")), ..servers[2].clone() };
        let discovered = discover(&openai_server, &no_env).unwrap();
        assert!(discovered.iter().any(|m| m.id.as_ref() == "gpt-6.3-astra" && m.pricing.input == 8.0));
        assert!(discovered.iter().any(|m| m.id.as_ref() == "gpt-6.4-preview"));
        assert!(discovered.iter().any(|m| m.id.as_ref() == "o4-mini"));
        for filtered in [
            "gpt-3.5-turbo",
            "gpt-3.5-turbo-0125",
            "gpt-4",
            "gpt-4-0613",
            "gpt-4-turbo-2024-04-09",
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4o-2024-08-06",
            "chatgpt-4o-latest",
            "gpt-5.4-2026-03-01",
            "o3-2025-04-16",
            "whisper-1",
            "text-embedding-3-large",
        ] {
            assert!(!discovered.iter().any(|m| m.id.as_ref() == filtered), "{filtered} should be filtered");
        }
    }

    #[test]
    fn openai_chat_filter_drops_legacy_and_dated_snapshots() {
        for admitted in ["gpt-6.4-preview", "gpt-5.4-codex", "gpt-4.1", "gpt-4.1-mini", "o3", "o3-pro", "o4-mini", "chatgpt-5-latest"] {
            assert!(is_openai_chat_id(admitted), "{admitted} should be admitted");
        }
        for rejected in [
            "gpt-3.5-turbo",
            "gpt-3.5-turbo-16k",
            "gpt-3.5-turbo-0125",
            "gpt-3.5-turbo-1106",
            "gpt-4",
            "gpt-4-0613",
            "gpt-4-turbo",
            "gpt-4-turbo-2024-04-09",
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4o-2024-08-06",
            "chatgpt-4o-latest",
            "gpt-4.1-2025-04-14",
            "gpt-5.4-2026-03-01",
            "gpt-5.4-2026-03-01-preview",
            "o3-2025-04-16",
            "whisper-1",
            "text-embedding-3-large",
            "gpt-4o-realtime-preview",
            "gpt-4o-audio-preview",
        ] {
            assert!(!is_openai_chat_id(rejected), "{rejected} should be rejected");
        }
    }

    #[test]
    fn anthropic_and_google_discovery_use_paginated_urls_and_follow_tokens() {
        let anthropic_base = serve(vec![
            (
                "GET /v1/models?limit=1000",
                r#"{"data":[{"id":"claude-next-alpha","display_name":"Claude Next Alpha"}],"has_more":true,"last_id":"claude-next-alpha"}"#
                    .into(),
            ),
            (
                "GET /v1/models?limit=1000&after_id=claude-next-alpha",
                r#"{"data":[{"id":"claude-next-beta","display_name":"Claude Next Beta"}],"has_more":false,"last_id":"claude-next-beta"}"#
                    .into(),
            ),
        ]);
        let anthropic_server = Server {
            provider: "anthropic-api".into(),
            kind: Kind::AnthropicModels,
            api_root: anthropic_base,
            api: Api::AnthropicMessages,
            api_key: Some("k".into()),
            timeout: Duration::from_secs(5),
            models_url: None,
            headers: Vec::new(),
        };
        let anthropic_models = discover(&anthropic_server, &no_env).unwrap();
        assert!(anthropic_models.iter().any(|m| m.id.as_ref() == "claude-next-alpha"));
        assert!(anthropic_models.iter().any(|m| m.id.as_ref() == "claude-next-beta"));

        let google_base = serve(vec![
            (
                "GET /v1beta/models?pageSize=1000",
                r#"{"models":[{"name":"models/gemini-2.5-custom","displayName":"Gemini 2.5 Custom","supportedGenerationMethods":["generateContent"],"inputTokenLimit":1048576,"outputTokenLimit":65536,"thinking":true}],"nextPageToken":"page 2"}"#
                    .into(),
            ),
            (
                "GET /v1beta/models?pageSize=1000&pageToken=page%202",
                r#"{"models":[
                    {"name":"models/gemini-4-future","displayName":"Gemini 4 Future","supportedGenerationMethods":["generateContent"],"inputTokenLimit":2000000,"outputTokenLimit":65536,"thinking":true},
                    {"name":"models/gemini-4-plain","displayName":"Gemini 4 Plain","supportedGenerationMethods":["generateContent"],"inputTokenLimit":1000000,"outputTokenLimit":32768,"thinking":false},
                    {"name":"models/text-embedding-005","supportedGenerationMethods":["embedContent"]}
                ]}"#
                .into(),
            ),
        ]);
        let google_server = Server {
            provider: "google".into(),
            kind: Kind::GoogleModels,
            api_root: format!("{google_base}/v1beta"),
            api: Api::GoogleGenerativeAi,
            api_key: Some("k".into()),
            timeout: Duration::from_secs(5),
            models_url: None,
            headers: Vec::new(),
        };
        let google_models = discover(&google_server, &no_env).unwrap();
        let g25 = google_models.iter().find(|m| m.id.as_ref() == "gemini-2.5-custom").unwrap();
        assert_eq!(g25.thinking.as_ref().map(|spec| spec.mode), Some(ThinkingMode::Budget));
        let g4 = google_models.iter().find(|m| m.id.as_ref() == "gemini-4-future").unwrap();
        assert_eq!(g4.thinking.as_ref().map(|spec| spec.mode), Some(ThinkingMode::GoogleLevel));
        assert_eq!((g4.context_window, g4.max_tokens), (2_000_000, 65_536));
        assert!(g4.images, "inherits vision support from bundled Gemini siblings");
        let g4_plain = google_models.iter().find(|m| m.id.as_ref() == "gemini-4-plain").unwrap();
        assert!(g4_plain.thinking.is_none());
        assert!(!google_models.iter().any(|m| m.id.as_ref() == "text-embedding-005"));
    }

    #[test]
    fn anthropic_discovery_parses_limits_capabilities_and_falls_back_to_family() {
        let payload = serde_json::json!({
            "data": [
                {
                    "id": "claude-opus-5-7",
                    "display_name": "Claude Opus 5.7",
                    "max_input_tokens": 1_500_000,
                    "max_tokens": 128_000,
                    "capabilities": {
                        "image_input": { "supported": true },
                        "thinking": {
                            "supported": true,
                            "types": {
                                "adaptive": { "supported": true },
                                "enabled": { "supported": false },
                                "disabled": { "supported": false }
                            }
                        },
                        "effort": {
                            "supported": true,
                            "low": { "supported": true },
                            "medium": { "supported": true },
                            "high": { "supported": true },
                            "xhigh": { "supported": true },
                            "max": { "supported": true }
                        }
                    }
                },
                {
                    "id": "claude-sonnet-budget-next",
                    "display_name": "Claude Sonnet Budget",
                    "max_input_tokens": 200_000,
                    "max_tokens": 64_000,
                    "capabilities": {
                        "image_input": { "supported": true },
                        "thinking": {
                            "supported": true,
                            "types": {
                                "adaptive": { "supported": false },
                                "enabled": { "supported": true }
                            }
                        }
                    }
                },
                {
                    "id": "claude-opus-plain",
                    "display_name": "Claude Opus Plain",
                    "max_input_tokens": 200_000,
                    "max_tokens": 16_000,
                    "capabilities": {
                        "image_input": { "supported": false },
                        "thinking": { "supported": false }
                    }
                },
                {
                    "id": "claude-opus-5-8",
                    "display_name": "Claude Opus 5.8"
                }
            ],
            "has_more": false
        })
        .to_string();
        let base = serve(vec![("GET /v1/models?limit=1000", payload)]);
        let server = Server {
            provider: "anthropic".into(),
            kind: Kind::AnthropicModels,
            api_root: base,
            api: Api::AnthropicMessages,
            api_key: Some("k".into()),
            timeout: Duration::from_secs(5),
            models_url: None,
            headers: Vec::new(),
        };
        let models = discover(&server, &no_env).unwrap();
        let find = |id: &str| models.iter().find(|m| m.id.as_ref() == id).unwrap();

        let opus57 = find("claude-opus-5-7");
        assert_eq!((opus57.context_window, opus57.max_tokens, opus57.images), (1_500_000, 128_000, true));
        assert_eq!(opus57.pricing, Pricing::default(), "unbundled discovery never invents prices");
        let spec = opus57.thinking.as_ref().expect("adaptive thinking parsed");
        assert_eq!(spec.mode, ThinkingMode::AnthropicAdaptive);
        assert_eq!(spec.efforts, vec![Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max]);

        let budget = find("claude-sonnet-budget-next");
        assert_eq!((budget.context_window, budget.max_tokens, budget.images), (200_000, 64_000, true));
        let spec = budget.thinking.as_ref().expect("budget thinking parsed");
        assert_eq!(spec.mode, ThinkingMode::Budget);
        assert_eq!(spec.efforts, ANTHROPIC_BUDGET_EFFORTS.to_vec());

        let plain = find("claude-opus-plain");
        assert!(!plain.images, "explicit image_input=false beats sibling fallback");
        assert!(plain.thinking.is_none(), "explicit thinking=false beats sibling fallback");

        let proxy_opus = find("claude-opus-5-8");
        assert_eq!((proxy_opus.context_window, proxy_opus.max_tokens, proxy_opus.images), (1_000_000, 128_000, true));
        assert_eq!(proxy_opus.thinking.as_ref().map(|s| s.mode), Some(ThinkingMode::AnthropicAdaptive));
        assert_eq!(proxy_opus.pricing, Pricing::default());
    }

    #[test]
    fn openai_and_gateway_discovery_preserve_capabilities_and_family_defaults() {
        let openai_base = serve(vec![("GET /v1/models", r#"{"data":[{"id":"gpt-6.4-astra"},{"id":"o4-mini"}]}"#.to_owned())]);
        let openai_server = Server {
            provider: "openai".into(),
            kind: Kind::ModelsList,
            api_root: "https://api.openai.com/v1".into(),
            api: Api::OpenAiResponses,
            api_key: Some("k".into()),
            timeout: Duration::from_secs(5),
            models_url: Some(format!("{openai_base}/v1/models")),
            headers: Vec::new(),
        };
        let openai_models = discover(&openai_server, &no_env).unwrap();
        let astra = openai_models.iter().find(|m| m.id.as_ref() == "gpt-6.4-astra").unwrap();
        assert_eq!((astra.context_window, astra.max_tokens, astra.images), (1_050_000, 128_000, true));
        assert_eq!(astra.thinking.as_ref().map(|s| s.mode), Some(ThinkingMode::Effort));
        assert_eq!(astra.pricing, Pricing::default());
        let o4 = openai_models.iter().find(|m| m.id.as_ref() == "o4-mini").unwrap();
        assert!(o4.context_window > DEFAULT_CONTEXT_WINDOW);
        assert!(o4.images);
        assert_eq!(o4.thinking.as_ref().map(|s| s.mode), Some(ThinkingMode::Effort));

        let gateway_payload = serde_json::json!({
            "data": [
                {
                    "id": "claude-opus-5-7",
                    "model_spec": {
                        "name": "Claude Opus 5.7",
                        "availableContextTokens": 1_000_000,
                        "maxCompletionTokens": 128_000,
                        "capabilities": {
                            "supportsVision": true,
                            "supportsReasoning": true,
                            "reasoningEffortOptions": ["low", "medium", "high"]
                        }
                    }
                },
                {
                    "id": "gateway-plain",
                    "model_spec": {
                        "name": "Gateway Plain",
                        "availableContextTokens": 64_000,
                        "capabilities": {
                            "supportsVision": false,
                            "supportsReasoning": false
                        }
                    }
                },
                {
                    "id": "router-model",
                    "context_length": 256_000,
                    "top_provider": { "max_completion_tokens": 32_000 },
                    "architecture": { "input_modalities": ["text", "image"] },
                    "supported_parameters": ["tools", "reasoning"]
                }
            ]
        })
        .to_string();
        let gw_base = serve(vec![("GET /v1/models", gateway_payload)]);
        let gw_server = Server::new("scratch-gateway", Kind::ModelsList, &gw_base, Api::OpenAiChat, None, Some(Duration::from_secs(5)));
        let gw_models = discover(&gw_server, &no_env).unwrap();
        let find = |id: &str| gw_models.iter().find(|m| m.id.as_ref() == id).unwrap();

        let opus = find("claude-opus-5-7");
        assert_eq!((opus.name.as_ref(), opus.context_window, opus.max_tokens, opus.images), ("Claude Opus 5.7", 1_000_000, 128_000, true));
        let spec = opus.thinking.as_ref().expect("gateway reasoning parsed");
        assert_eq!(spec.mode, ThinkingMode::Effort);
        assert_eq!(spec.efforts, vec![Effort::Low, Effort::Medium, Effort::High]);

        let plain = find("gateway-plain");
        assert_eq!((plain.context_window, plain.images), (64_000, false));
        assert!(plain.thinking.is_none());

        let router = find("router-model");
        assert_eq!((router.context_window, router.max_tokens, router.images), (256_000, 32_000, true));
        assert_eq!(router.thinking.as_ref().map(|s| s.mode), Some(ThinkingMode::Effort));
    }
}
