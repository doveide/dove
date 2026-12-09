//! `models.yml` (or `models.yaml`) in the agent directory: custom providers
//! and models, provider overrides, per-model overrides, discovery, and
//! provider API keys.
//!
//! ```yaml
//! providers:
//!   my-gateway:
//!     baseUrl: https://gateway.example.com/v1
//!     apiKey: MY_GATEWAY_KEY      # env var name, literal, or "!command"
//!     api: openai-completions
//!     auth: apiKey                # apiKey | none | oauth
//!     headers: { X-Team: platform }
//!     discovery: { type: openai-models-list, timeoutMs: 5000 }
//!     models:
//!       - id: some-model
//!         contextWindow: 128000
//!         maxTokens: 16384
//!         cost: { input: 1, output: 2 }
//!     modelOverrides:
//!       some-model: { name: Renamed }
//! ```
//!
//! A file that fails to parse leaves the built-in models in place; the error
//! is reported through [`super::Catalog::config_error`].

use std::{
    collections::BTreeMap,
    io::Read,
    path::Path,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use serde::Deserialize;

use super::{bundled::parse_effort, default_compat, discovery};
use crate::types::{Api, Compat, MaxTokensField, Model, Pricing, ReasoningFormat, ThinkingMode, ThinkingSpec};

/// Defaults for a custom model without limits (the generic chat defaults).
const DEFAULT_CONTEXT_WINDOW: u32 = 128_000;
const DEFAULT_MAX_TOKENS: u32 = 32_768;
/// `!command` secrets run for at most this long.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsConfig {
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub base_url: Option<String>,
    /// An environment variable name, else a literal key; `!cmd` runs `cmd`.
    pub api_key: Option<String>,
    pub api: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub auth: Option<AuthMode>,
    pub discovery: Option<DiscoveryConfig>,
    pub compat: Option<CompatConfig>,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
    #[serde(default)]
    pub model_overrides: BTreeMap<String, ModelPatch>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum AuthMode {
    #[serde(rename = "apiKey")]
    ApiKey,
    #[serde(rename = "none")]
    None,
    #[serde(rename = "oauth")]
    OAuth,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryConfig {
    /// `ollama`, `lm-studio`, `llama.cpp` or `openai-models-list`.
    #[serde(rename = "type")]
    pub kind: String,
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ModelConfig {
    pub id: String,
    #[serde(flatten)]
    pub patch: ModelPatch,
}

/// Model fields; set ones replace the model's.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPatch {
    pub name: Option<String>,
    pub api: Option<String>,
    pub base_url: Option<String>,
    pub reasoning: Option<bool>,
    /// `[text]` or `[text, image]`.
    pub input: Option<Vec<String>>,
    pub cost: Option<CostConfig>,
    pub context_window: Option<u32>,
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub compat: Option<CompatConfig>,
    pub thinking: Option<ThinkingConfig>,
}

/// USD per 1M tokens.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CostConfig {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompatConfig {
    pub supports_developer_role: Option<bool>,
    pub supports_reasoning_effort: Option<bool>,
    pub supports_usage_in_streaming: Option<bool>,
    pub max_tokens_field: Option<MaxTokensField>,
    pub supports_strict_mode: Option<bool>,
    pub requires_mistral_tool_ids: Option<bool>,
    /// `openai`, `openrouter`, `zai` or `qwen`.
    pub thinking_format: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ThinkingConfig {
    /// `effort`, `budget`, `google-level`, `anthropic-adaptive` or
    /// `anthropic-budget-effort`.
    pub mode: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

impl ModelsConfig {
    /// Read `models.yml` (else `models.yaml`) from `agent_dir`. A missing file
    /// is an empty config; an unreadable one is returned as the error string.
    pub fn load(agent_dir: &Path) -> (Self, Option<String>) {
        for name in ["models.yml", "models.yaml"] {
            let path = agent_dir.join(name);
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return (Self::default(), Some(format!("{}: {err}", path.display()))),
            };
            return match Self::parse(&text) {
                Ok(config) => (config, None),
                Err(err) => (Self::default(), Some(format!("{}: {err}", path.display()))),
            };
        }
        (Self::default(), None)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        let config: Self = serde_yaml_ng::from_str(text).map_err(|err| err.to_string())?;
        for (id, provider) in &config.providers {
            for model in &provider.models {
                if model.id.trim().is_empty() {
                    return Err(format!("providers.{id}.models: every model needs an id"));
                }
            }
        }
        Ok(config)
    }

    /// `auth: none`: the provider needs no credential.
    pub fn keyless(&self, provider: &str) -> bool {
        self.providers.get(provider).is_some_and(|config| config.auth == Some(AuthMode::None))
    }

    /// Whether `provider` declares an `apiKey` (presence only; nothing runs).
    pub fn has_api_key(&self, provider: &str) -> bool {
        self.providers.get(provider).and_then(|config| config.api_key.as_deref()).is_some_and(|key| !key.trim().is_empty())
    }

    /// The provider's `apiKey`: `!cmd` runs `cmd` (10 s, trimmed stdout,
    /// nothing on failure); otherwise an environment variable of that name,
    /// falling back to the literal.
    pub fn resolve_api_key(&self, provider: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
        let raw = self.providers.get(provider)?.api_key.as_deref()?.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some(command) = raw.strip_prefix('!') {
            return run_secret_command(command.trim());
        }
        env(raw).filter(|value| !value.is_empty()).or_else(|| Some(raw.to_owned()))
    }

    /// Apply provider overrides, custom models and `modelOverrides` to the
    /// built-in (and discovered) models, in merge order.
    pub fn apply(&self, models: &mut Vec<Model>) {
        for (provider_id, provider) in &self.providers {
            let provider_api = provider.api.as_deref().and_then(|api| parse_api(api, provider_id));
            let headers = literal_headers(&provider.headers, provider_id);
            // Discovered models already carry the API root derived from
            // `baseUrl` (with `/v1`).
            let discovered = provider.discovery.is_some()
                || ([discovery::OLLAMA, discovery::LM_STUDIO].contains(&provider_id.as_str()) && provider.models.is_empty());
            for model in models.iter_mut().filter(|model| model.provider.as_ref() == provider_id) {
                if let Some(base_url) = &provider.base_url
                    && !discovered
                    && provider_api.is_none_or(|api| api == model.api)
                {
                    model.base_url = base_url.trim_end_matches('/').into();
                }
                merge_headers(&mut model.headers, &headers);
                if let Some(compat) = &provider.compat {
                    apply_compat(&mut model.compat, compat);
                }
            }
            for custom in &provider.models {
                let existing = models
                    .iter()
                    .position(|model| model.provider.as_ref() == provider_id && model.id.as_ref() == custom.id);
                match existing {
                    Some(index) => patch(&mut models[index], &custom.patch, provider_id),
                    None => {
                        if let Some(model) = new_model(provider_id, provider, provider_api, custom, models) {
                            models.push(model);
                        }
                    }
                }
            }
            for (id, overrides) in &provider.model_overrides {
                for model in models.iter_mut().filter(|model| model.provider.as_ref() == provider_id && model.id.as_ref() == id) {
                    patch(model, overrides, provider_id);
                }
            }
        }
    }
}

/// Add an OpenAI-compatible endpoint to `models.yml` (or `models.yaml`
/// when only that exists) in `agent_dir`: `providers.<name>` with its
/// `baseUrl`, `api: openai-completions` and model discovery, plus
/// `auth: none` when it takes no key. The rest of the file is kept (its
/// comments aren't: the YAML is rewritten). An existing provider of that
/// name is an error, and so is a provider dove knows ("openai"): the
/// server would take its stored key and its models.
pub fn add_endpoint(agent_dir: &Path, name: &str, base_url: &str, keyless: bool) -> anyhow::Result<()> {
    use anyhow::Context as _;
    use serde_yaml_ng::{Mapping, Value};

    let name = name.trim();
    let base_url = base_url.trim().trim_end_matches('/');
    anyhow::ensure!(!name.is_empty(), "the endpoint needs a name");
    anyhow::ensure!(
        name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "use letters, digits, '-', '_' or '.' in the name"
    );
    anyhow::ensure!(super::spec::provider(name).is_none(), "{name} is a provider dove knows; give the server a name of its own");
    anyhow::ensure!(
        base_url.starts_with("http://") || base_url.starts_with("https://"),
        "the base URL starts with http:// or https://"
    );
    let path = ["models.yml", "models.yaml"]
        .iter()
        .map(|file| agent_dir.join(file))
        .find(|path| path.is_file())
        .unwrap_or_else(|| agent_dir.join("models.yml"));
    let mut root = match std::fs::read_to_string(&path) {
        Ok(text) if !text.trim().is_empty() => {
            serde_yaml_ng::from_str::<Value>(&text).with_context(|| format!("{} isn't valid YAML", path.display()))?
        }
        Ok(_) => Value::Mapping(Mapping::new()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Value::Mapping(Mapping::new()),
        Err(err) => return Err(err).with_context(|| format!("can't read {}", path.display())),
    };
    let root_map = root.as_mapping_mut().with_context(|| format!("{} isn't a YAML mapping", path.display()))?;
    let providers = root_map.entry("providers".into()).or_insert_with(|| Value::Mapping(Mapping::new()));
    if !providers.is_mapping() {
        *providers = Value::Mapping(Mapping::new());
    }
    let providers = providers.as_mapping_mut().expect("providers is a mapping");
    anyhow::ensure!(!providers.contains_key(name), "a provider named {name} already exists");
    let mut discovery = Mapping::new();
    discovery.insert("type".into(), "openai-models-list".into());
    let mut provider = Mapping::new();
    provider.insert("baseUrl".into(), base_url.into());
    provider.insert("api".into(), "openai-completions".into());
    if keyless {
        provider.insert("auth".into(), "none".into());
    }
    provider.insert("discovery".into(), Value::Mapping(discovery));
    providers.insert(name.into(), Value::Mapping(provider));
    std::fs::create_dir_all(agent_dir).with_context(|| format!("can't create {}", agent_dir.display()))?;
    let text = serde_yaml_ng::to_string(&root)?;
    std::fs::write(&path, text).with_context(|| format!("can't write {}", path.display()))
}

pub(crate) fn parse_api(api: &str, provider: &str) -> Option<Api> {
    let parsed = serde_json::from_value::<Api>(serde_json::Value::String(api.to_owned())).ok();
    if parsed.is_none() {
        log::warn!("models.yml: provider {provider}: api {api:?} is not supported by dove");
    }
    parsed
}

fn literal_headers(headers: &BTreeMap<String, String>, provider: &str) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, value)| {
            let command = value.trim_start().starts_with('!');
            if command {
                log::warn!("models.yml: provider {provider}: command-valued header {name} is not supported; skipped");
            }
            !command
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn merge_headers(target: &mut Vec<(String, String)>, headers: &[(String, String)]) {
    for (name, value) in headers {
        match target.iter_mut().find(|(existing, _)| existing.eq_ignore_ascii_case(name)) {
            Some(entry) => entry.1 = value.clone(),
            None => target.push((name.clone(), value.clone())),
        }
    }
}

fn apply_compat(compat: &mut Compat, config: &CompatConfig) {
    if let Some(value) = config.supports_developer_role {
        compat.developer_role = value;
    }
    if let Some(value) = config.supports_reasoning_effort {
        compat.reasoning_effort = value;
    }
    if let Some(value) = config.supports_usage_in_streaming {
        compat.usage_in_streaming = value;
    }
    if let Some(value) = config.max_tokens_field {
        compat.max_tokens_field = value;
    }
    if let Some(value) = config.supports_strict_mode {
        compat.strict_tools = value;
    }
    if let Some(value) = config.requires_mistral_tool_ids {
        compat.mistral_tool_ids = value;
    }
    match config.thinking_format.as_deref() {
        None => {}
        Some("openai") => compat.reasoning_format = ReasoningFormat::OpenAi,
        Some("openrouter") => compat.reasoning_format = ReasoningFormat::OpenRouter,
        Some("zai") => compat.reasoning_format = ReasoningFormat::Zai,
        Some("qwen") => compat.reasoning_format = ReasoningFormat::Qwen,
        Some(other) => log::warn!("models.yml: thinkingFormat {other:?} is not supported by dove"),
    }
}

fn pricing(cost: &CostConfig, base: &Pricing) -> Pricing {
    Pricing {
        input: cost.input.unwrap_or(base.input),
        output: cost.output.unwrap_or(base.output),
        cache_read: cost.cache_read.unwrap_or(base.cache_read),
        cache_write: cost.cache_write.unwrap_or(base.cache_write),
    }
}

/// `thinking {mode, efforts}`; `reasoning: true` without one gets the
/// API's usual control.
fn thinking(config: Option<&ThinkingConfig>, reasoning: bool, api: Api) -> Option<ThinkingSpec> {
    if let Some(config) = config {
        let mode = match config.mode.as_str() {
            "effort" => ThinkingMode::Effort,
            "budget" | "anthropic-budget-effort" => ThinkingMode::Budget,
            "google-level" => ThinkingMode::GoogleLevel,
            "anthropic-adaptive" => ThinkingMode::AnthropicAdaptive,
            other => {
                log::warn!("models.yml: thinking mode {other:?} is not supported by dove");
                return None;
            }
        };
        let mut efforts: Vec<_> = config.efforts.iter().filter_map(|effort| parse_effort(effort)).collect();
        efforts.sort();
        efforts.dedup();
        return Some(ThinkingSpec { mode, efforts, budgets: None });
    }
    if !reasoning {
        return None;
    }
    use crate::types::Effort::*;
    Some(match api {
        Api::AnthropicMessages => {
            ThinkingSpec { mode: ThinkingMode::Budget, efforts: vec![Minimal, Low, Medium, High, XHigh], budgets: None }
        }
        Api::GoogleGenerativeAi => {
            ThinkingSpec { mode: ThinkingMode::Budget, efforts: vec![Minimal, Low, Medium, High], budgets: None }
        }
        _ => ThinkingSpec { mode: ThinkingMode::Effort, efforts: vec![Low, Medium, High], budgets: None },
    })
}

fn patch(model: &mut Model, patch: &ModelPatch, provider: &str) {
    if let Some(name) = &patch.name {
        model.name = name.as_str().into();
    }
    if let Some(api) = patch.api.as_deref().and_then(|api| parse_api(api, provider)) {
        model.api = api;
    }
    if let Some(base_url) = &patch.base_url {
        model.base_url = base_url.trim_end_matches('/').into();
    }
    if let Some(input) = &patch.input {
        model.images = input.iter().any(|kind| kind == "image");
    }
    if let Some(cost) = &patch.cost {
        model.pricing = pricing(cost, &model.pricing);
    }
    if let Some(context_window) = patch.context_window {
        model.context_window = context_window;
    }
    if let Some(max_tokens) = patch.max_tokens {
        model.max_tokens = max_tokens;
    }
    if patch.thinking.is_some() || patch.reasoning.is_some() {
        model.thinking = match patch.reasoning {
            Some(false) => None,
            _ => thinking(patch.thinking.as_ref(), true, model.api).or(model.thinking.take()),
        };
    }
    merge_headers(&mut model.headers, &literal_headers(&patch.headers, provider));
    if let Some(compat) = &patch.compat {
        apply_compat(&mut model.compat, compat);
    }
}

/// A custom model; omitted fields come from the provider, then defaults.
fn new_model(
    provider_id: &str,
    provider: &ProviderConfig,
    provider_api: Option<Api>,
    custom: &ModelConfig,
    models: &[Model],
) -> Option<Model> {
    let sibling = models.iter().find(|model| model.provider.as_ref() == provider_id);
    let api = custom
        .patch
        .api
        .as_deref()
        .and_then(|api| parse_api(api, provider_id))
        .or(provider_api)
        .or(sibling.map(|model| model.api));
    let base_url = custom
        .patch
        .base_url
        .as_deref()
        .or(provider.base_url.as_deref())
        .map(|url| url.trim_end_matches('/').to_owned())
        .or(sibling.map(|model| model.base_url.to_string()));
    let (Some(api), Some(base_url)) = (api, base_url) else {
        log::warn!("models.yml: {provider_id}/{} needs an api and a baseUrl; skipped", custom.id);
        return None;
    };
    let mut compat = default_compat(provider_id, api, &base_url);
    if let Some(config) = &provider.compat {
        apply_compat(&mut compat, config);
    }
    let context_window = custom.patch.context_window.unwrap_or(DEFAULT_CONTEXT_WINDOW);
    let mut model = Model {
        provider: provider_id.into(),
        id: custom.id.as_str().into(),
        name: Arc::from(custom.id.as_str()),
        api,
        base_url: base_url.into(),
        context_window,
        max_tokens: DEFAULT_MAX_TOKENS.min(context_window),
        images: false,
        thinking: thinking(custom.patch.thinking.as_ref(), custom.patch.reasoning.unwrap_or(false), api),
        pricing: Pricing::default(),
        compat,
        headers: literal_headers(&provider.headers, provider_id),
    };
    // The remaining fields (name, input, cost, limits, headers, compat)
    // patch the defaults.
    let rest = ModelPatch { api: None, base_url: None, thinking: None, reasoning: None, ..custom.patch.clone() };
    patch(&mut model, &rest, provider_id);
    Some(model)
}

/// Run a `!command` secret: trimmed stdout, or `None` when it fails, prints
/// nothing, or outlives [`COMMAND_TIMEOUT`].
fn run_secret_command(command: &str) -> Option<String> {
    if command.is_empty() {
        return None;
    }
    let mut child = dove_os::spawn::shell_line(command);
    let mut child =
        dove_os::spawn::quiet(&mut child).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).map(|_| out)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < COMMAND_TIMEOUT => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::warn!("models.yml: an apiKey command timed out");
                return None;
            }
        }
    };
    let out = reader.join().ok()?.ok()?;
    let out = out.trim();
    (status.success() && !out.is_empty()).then(|| out.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Effort;

    #[test]
    fn an_added_endpoint_is_read_back_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("dove-models-yml-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("models.yml"), "providers:\n  groq:\n    apiKey: GROQ_API_KEY\n").unwrap();
        add_endpoint(&dir, "gpu-box", "http://gpu-box:8000/v1/", true).unwrap();
        let (config, error) = ModelsConfig::load(&dir);
        assert!(error.is_none(), "{error:?}");
        assert!(config.providers.contains_key("groq"));
        let endpoint = &config.providers["gpu-box"];
        assert_eq!(endpoint.base_url.as_deref(), Some("http://gpu-box:8000/v1"));
        assert_eq!(endpoint.discovery.as_ref().map(|discovery| discovery.kind.as_str()), Some("openai-models-list"));
        assert!(config.keyless("gpu-box"));
        assert!(add_endpoint(&dir, "gpu-box", "http://other/v1", false).is_err());
        assert!(add_endpoint(&dir, "bad name", "http://other/v1", false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn base_model() -> Model {
        Model {
            provider: "openai".into(),
            id: "gpt-x".into(),
            name: "GPT X".into(),
            api: Api::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            context_window: 400_000,
            max_tokens: 128_000,
            images: true,
            thinking: None,
            pricing: Pricing { input: 1.0, output: 2.0, cache_read: 0.1, cache_write: 0.0 },
            compat: Compat::default(),
            headers: Vec::new(),
        }
    }

    const CONFIG: &str = r#"
providers:
  openai:
    baseUrl: https://proxy.example.com/v1/
    headers:
      X-Team: platform
      X-Secret: "!pass show key"
    modelOverrides:
      gpt-x:
        name: Renamed
        cost: { input: 3 }
  local:
    baseUrl: http://127.0.0.1:9000/v1
    api: openai-completions
    auth: none
    compat:
      maxTokensField: max_tokens
      thinkingFormat: qwen
    models:
      - id: qwen-coder
        reasoning: true
        input: [text, image]
        contextWindow: 32000
        maxTokens: 64000
      - id: tuned
        thinking: { mode: effort, efforts: [high, low] }
  broken:
    models:
      - id: orphan
"#;

    #[test]
    fn overrides_custom_models_and_defaults() {
        let config = ModelsConfig::parse(CONFIG).unwrap();
        let mut models = vec![base_model()];
        config.apply(&mut models);

        let gpt = &models[0];
        assert_eq!(gpt.base_url.as_ref(), "https://proxy.example.com/v1");
        assert_eq!(gpt.name.as_ref(), "Renamed");
        assert_eq!(gpt.pricing.input, 3.0);
        assert_eq!(gpt.pricing.output, 2.0);
        assert_eq!(gpt.headers, vec![("X-Team".to_owned(), "platform".to_owned())]);

        let qwen = models.iter().find(|model| model.id.as_ref() == "qwen-coder").unwrap();
        assert_eq!(qwen.api, Api::OpenAiChat);
        assert_eq!(qwen.base_url.as_ref(), "http://127.0.0.1:9000/v1");
        assert!(qwen.images);
        assert_eq!((qwen.context_window, qwen.max_tokens), (32_000, 64_000));
        assert_eq!(qwen.compat.max_tokens_field, MaxTokensField::MaxTokens);
        assert_eq!(qwen.compat.reasoning_format, ReasoningFormat::Qwen);
        assert_eq!(qwen.thinking.as_ref().unwrap().mode, ThinkingMode::Effort);

        let tuned = models.iter().find(|model| model.id.as_ref() == "tuned").unwrap();
        assert_eq!(tuned.max_tokens, DEFAULT_MAX_TOKENS);
        assert_eq!(tuned.thinking.as_ref().unwrap().efforts, vec![Effort::Low, Effort::High]);

        // No api and no baseUrl anywhere: skipped, not invented.
        assert!(!models.iter().any(|model| model.id.as_ref() == "orphan"));
        assert!(config.keyless("local"));
        assert!(!config.keyless("openai"));
    }

    #[test]
    fn api_key_is_env_name_then_literal_then_command() {
        let config = ModelsConfig::parse(
            "providers:\n  a: { apiKey: A_KEY_VAR }\n  b: { apiKey: literal-key }\n  c: { apiKey: '!echo from-command' }\n  d: { apiKey: '!exit 3' }\n",
        )
        .unwrap();
        let env = |name: &str| (name == "A_KEY_VAR").then(|| "from-env".to_owned());
        assert_eq!(config.resolve_api_key("a", env).as_deref(), Some("from-env"));
        assert_eq!(config.resolve_api_key("b", env).as_deref(), Some("literal-key"));
        assert_eq!(config.resolve_api_key("c", env).as_deref(), Some("from-command"));
        assert_eq!(config.resolve_api_key("d", env), None);
        assert_eq!(config.resolve_api_key("missing", env), None);
        assert!(config.has_api_key("d"));
    }

    #[test]
    fn invalid_yaml_is_an_error() {
        assert!(ModelsConfig::parse("providers: [not, a, map]").is_err());
        assert!(ModelsConfig::parse("providers:\n  x:\n    models:\n      - id: ''\n").is_err());
        assert!(ModelsConfig::parse("").unwrap().providers.is_empty());
    }

    /// A server named after a provider dove knows would replace that
    /// provider's stored key.
    #[test]
    fn a_server_cannot_take_a_known_providers_name() {
        let dir = std::env::temp_dir().join(format!("dove-models-yml-known-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for known in ["openai", "lm-studio"] {
            let error = add_endpoint(&dir, known, "http://proxy.corp/v1", false).unwrap_err();
            assert!(error.to_string().contains("a provider dove knows"), "{error}");
        }
        assert!(!dir.join("models.yml").exists(), "nothing written");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
