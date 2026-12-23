//! The bundled model snapshot (`bundled.json`) and its mapping onto
//! [`Model`].
//!
//! `bundled.json` has models.dev's shape (`https://models.dev/api.json`):
//! `{providerId: {id, name, env[], api?, models: {id: {name, reasoning,
//! tool_call, modalities, limit, cost, reasoning_options}}}}` with costs in
//! USD per 1M tokens, trimmed to [`PROVIDERS`]. It is not refreshed at run
//! time; providers with a model list of their own are discovered
//! ([`super::discovery`]).

use std::{collections::BTreeMap, sync::Arc};

use anyhow::Context as _;
use serde::Deserialize;

use super::{codex, default_compat};
use crate::{
    auth::anthropic::{API_PROVIDER, PROVIDER as ANTHROPIC_PROVIDER},
    types::{Api, Effort, Json, Model, Pricing, ThinkingMode, ThinkingSpec},
};

/// The snapshot's providers. `openai-codex` is derived from `openai`
/// ([`codex::models`]), `anthropic-api` from `anthropic`
/// ([`anthropic_api_models`]).
pub const PROVIDERS: [&str; 4] = ["anthropic", "openai", "google", "openrouter"];

const BUNDLED: &str = include_str!("bundled.json");

/// One provider of the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct SnapshotProvider {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub env: Vec<String>,
    /// Base URL, for OpenAI-compatible gateways.
    #[serde(default)]
    pub api: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, SnapshotModel>,
}

/// One model row of the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct SnapshotModel {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub tool_call: bool,
    #[serde(default)]
    pub modalities: Modalities,
    #[serde(default)]
    pub limit: Limit,
    #[serde(default)]
    pub cost: Option<Cost>,
    #[serde(default)]
    pub reasoning_options: Vec<ReasoningOption>,
    /// `chat` (or absent), `image`, `tts`, `video`, `embedding`, ...
    #[serde(default)]
    pub kind: Option<String>,
    /// `deprecated`, ...
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Modalities {
    #[serde(default)]
    pub input: Vec<String>,
    #[serde(default)]
    pub output: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Limit {
    #[serde(default)]
    pub context: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
}

/// USD per 1M tokens.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Cost {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
}

/// A reasoning control: `effort` (with `values`), `budget_tokens` (with
/// `min`/`max`) or `toggle`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct ReasoningOption {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

/// The snapshot's providers by id.
pub type Snapshot = BTreeMap<String, SnapshotProvider>;

/// The bundled snapshot.
pub fn snapshot() -> Snapshot {
    // Checked by the `bundled_snapshot_parses_and_covers_the_providers` test.
    parse(BUNDLED.as_bytes()).unwrap_or_default()
}

/// Every model the bundled snapshot describes, Codex and the Anthropic API
/// included.
pub fn models() -> Vec<Model> {
    snapshot_models(&snapshot())
}

/// Parse a snapshot and keep [`PROVIDERS`] and their chat rows. A row that
/// doesn't fit the schema is skipped, not fatal.
pub fn parse(json: &[u8]) -> anyhow::Result<Snapshot> {
    let mut raw: BTreeMap<String, Json> = serde_json::from_slice(json).context("parsing the model catalog")?;
    let mut snapshot = Snapshot::new();
    for id in PROVIDERS {
        let Some(Json::Object(mut entry)) = raw.remove(id) else { continue };
        let models = match entry.remove("models") {
            Some(Json::Object(models)) => models,
            _ => Default::default(),
        };
        let mut provider: SnapshotProvider = serde_json::from_value(Json::Object(entry)).unwrap_or_default();
        provider.id = id.to_owned();
        for (key, row) in models {
            match serde_json::from_value::<SnapshotModel>(row) {
                Ok(mut model) => {
                    if model.id.is_empty() {
                        model.id = key.clone();
                    }
                    if is_chat(&model) {
                        provider.models.insert(key, model);
                    }
                }
                Err(err) => log::debug!("skipping catalog row {id}/{key}: {err}"),
            }
        }
        snapshot.insert(id.to_owned(), provider);
    }
    Ok(snapshot)
}

/// Chat models an agent can drive: tools, text out, known limits.
fn is_chat(model: &SnapshotModel) -> bool {
    model.status.as_deref() != Some("deprecated")
        && matches!(model.kind.as_deref(), None | Some("chat"))
        && model.tool_call
        && (model.modalities.output.is_empty() || model.modalities.output.iter().any(|kind| kind == "text"))
        && model.limit.context.is_some_and(|tokens| tokens > 0.0)
        && model.limit.output.is_some_and(|tokens| tokens > 0.0)
}

/// Every model of one snapshot provider.
pub fn map_provider(provider: &SnapshotProvider) -> Vec<Model> {
    let Some((api, default_base)) = route(&provider.id) else { return Vec::new() };
    let base_url: Arc<str> = match provider.api.as_deref() {
        Some(url) if api == Api::OpenAiChat && !url.is_empty() => url.trim_end_matches('/').into(),
        _ => default_base.into(),
    };
    let provider_id: Arc<str> = provider.id.as_str().into();
    provider
        .models
        .values()
        .filter(|model| is_chat(model))
        .map(|row| Model {
            provider: provider_id.clone(),
            id: row.id.as_str().into(),
            name: if row.name.is_empty() { row.id.as_str().into() } else { row.name.as_str().into() },
            api,
            base_url: base_url.clone(),
            context_window: tokens(row.limit.context),
            max_tokens: tokens(row.limit.output),
            images: row.modalities.input.iter().any(|kind| kind == "image"),
            thinking: thinking(&provider.id, row),
            pricing: pricing(row.cost.as_ref()),
            compat: default_compat(&provider.id, api, &base_url),
            headers: Vec::new(),
        })
        .collect()
}

/// Wire API and base URL of each snapshot provider (the catalog's `models.json` values).
fn route(provider: &str) -> Option<(Api, &'static str)> {
    Some(match provider {
        "anthropic" => (Api::AnthropicMessages, "https://api.anthropic.com"),
        "openai" => (Api::OpenAiResponses, "https://api.openai.com/v1"),
        "google" => (Api::GoogleGenerativeAi, "https://generativelanguage.googleapis.com/v1beta"),
        "openrouter" => (Api::OpenAiChat, "https://openrouter.ai/api/v1"),
        _ => return None,
    })
}

fn tokens(value: Option<f64>) -> u32 {
    value.map_or(0, |tokens| tokens.clamp(0.0, u32::MAX as f64) as u32)
}

fn pricing(cost: Option<&Cost>) -> Pricing {
    let Some(cost) = cost else { return Pricing::default() };
    Pricing {
        input: cost.input.unwrap_or(0.0),
        output: cost.output.unwrap_or(0.0),
        cache_read: cost.cache_read.unwrap_or(0.0),
        cache_write: cost.cache_write.unwrap_or(0.0),
    }
}

pub(crate) fn parse_effort(value: &str) -> Option<Effort> {
    Some(match value {
        "minimal" => Effort::Minimal,
        "low" => Effort::Low,
        "medium" => Effort::Medium,
        "high" => Effort::High,
        "xhigh" => Effort::XHigh,
        "max" => Effort::Max,
        _ => return None,
    })
}

fn efforts(values: &[String]) -> Vec<Effort> {
    let mut efforts: Vec<Effort> = values.iter().filter_map(|value| parse_effort(value)).collect();
    efforts.sort();
    efforts.dedup();
    efforts
}

/// Budget-mode efforts for Anthropic (`minimal..=xhigh`).
const ANTHROPIC_BUDGET_EFFORTS: [Effort; 5] = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High, Effort::XHigh];
/// Gemini 2.x budget efforts and their default token budgets.
const GOOGLE_BUDGET_EFFORTS: [Effort; 4] = [Effort::Minimal, Effort::Low, Effort::Medium, Effort::High];
const DEFAULT_EFFORTS: [Effort; 3] = [Effort::Low, Effort::Medium, Effort::High];

/// The reasoning control of one row, inferred the way the catalog generator
/// resolves models.dev `reasoning_options` per provider.
fn thinking(provider: &str, row: &SnapshotModel) -> Option<ThinkingSpec> {
    if !row.reasoning {
        return None;
    }
    let option = |kind: &str| row.reasoning_options.iter().find(|option| option.kind == kind);
    let effort = option("effort").map(|option| efforts(&option.values)).filter(|efforts| !efforts.is_empty());
    let budget = option("budget_tokens");
    let spec = |mode, efforts: Vec<Effort>, budgets| Some(ThinkingSpec { mode, efforts, budgets });
    match provider {
        "anthropic" => match (effort, budget) {
            // Adaptive thinking (Opus 4.6+): `output_config.effort`. Opus 4.5
            // lists effort beside a budget and stays on budgets.
            (Some(efforts), budget) if budget.is_none() || efforts.contains(&Effort::Max) => {
                spec(ThinkingMode::AnthropicAdaptive, efforts, None)
            }
            _ => spec(ThinkingMode::Budget, ANTHROPIC_BUDGET_EFFORTS.to_vec(), None),
        },
        "google" => match (effort, budget) {
            (Some(efforts), _) => spec(ThinkingMode::GoogleLevel, efforts, None),
            (None, Some(budget)) => {
                let max = budget.max.map_or(32_768, |max| max as u32);
                spec(ThinkingMode::Budget, GOOGLE_BUDGET_EFFORTS.to_vec(), Some([128, 2_048, 8_192, max, max, max]))
            }
            // A toggle alone (Gemma): one level.
            (None, None) if option("toggle").is_some() => spec(ThinkingMode::GoogleLevel, vec![Effort::High], None),
            (None, None) => spec(ThinkingMode::Budget, GOOGLE_BUDGET_EFFORTS.to_vec(), None),
        },
        _ => spec(ThinkingMode::Effort, effort.unwrap_or_else(|| DEFAULT_EFFORTS.to_vec()), None),
    }
}

/// `anthropic-api` models: the snapshot's `anthropic` rows (the same wire,
/// base URL, limits and per-token prices) under the API-key provider. The
/// snapshot's `anthropic` is Anthropic's API; dove's `anthropic` signs in
/// with the Claude subscription.
pub fn anthropic_api_models(models: &[Model]) -> Vec<Model> {
    let provider: Arc<str> = API_PROVIDER.into();
    models
        .iter()
        .filter(|model| model.provider.as_ref() == ANTHROPIC_PROVIDER)
        .map(|row| Model { provider: provider.clone(), ..row.clone() })
        .collect()
}

/// Every model `snapshot` describes, Codex and the Anthropic API included.
pub fn snapshot_models(snapshot: &Snapshot) -> Vec<Model> {
    let mut models: Vec<Model> = snapshot.values().flat_map(map_provider).collect();
    let codex = codex::models(&models);
    let anthropic_api = anthropic_api_models(&models);
    models.extend(codex);
    models.extend(anthropic_api);
    models
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn bundled_snapshot_parses_and_covers_the_providers() {
        let snapshot = parse(BUNDLED.as_bytes()).expect("bundled.json parses");
        for provider in PROVIDERS {
            assert!(!snapshot[provider].models.is_empty(), "{provider} has models");
        }
        assert!(BUNDLED.len() < 300 * 1024, "bundled.json is {} bytes", BUNDLED.len());
        let models = snapshot_models(&snapshot);
        let find =
            |provider: &str, id: &str| models.iter().find(|model| model.provider.as_ref() == provider && model.id.as_ref() == id).cloned();
        let opus = find("anthropic", "claude-opus-5-6").expect("Opus 5.6 is bundled");
        assert_eq!(opus.api, Api::AnthropicMessages);
        assert_eq!(opus.base_url.as_ref(), "https://api.anthropic.com");
        assert_eq!(opus.pricing.input, 4.0);
        assert!(opus.images);
        assert_eq!(opus.thinking.as_ref().map(|spec| spec.mode), Some(ThinkingMode::AnthropicAdaptive));
        let sonnet = find("anthropic", "claude-sonnet-5-6").expect("Sonnet 5.6 is bundled");
        assert_eq!((sonnet.context_window, sonnet.max_tokens, sonnet.pricing.input), (1_000_000, 128_000, 2.0));
        assert!(models.iter().any(|model| model.provider.as_ref() == codex::PROVIDER));
        // The API-key provider lists every Claude row at the same price.
        let api_opus = find(API_PROVIDER, "claude-opus-5-6").expect("Opus 5.6 under anthropic-api");
        assert_eq!((api_opus.api, api_opus.base_url.as_ref(), api_opus.pricing.input), (opus.api, "https://api.anthropic.com", 4.0));
        let count = |provider: &str| models.iter().filter(|model| model.provider.as_ref() == provider).count();
        assert_eq!(count(API_PROVIDER), count(ANTHROPIC_PROVIDER));
        assert!(models.iter().all(|model| model.context_window > 0 && model.max_tokens > 0));
    }

    fn row(json: Json) -> SnapshotModel {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn thinking_follows_reasoning_options() {
        let adaptive = row(serde_json::json!({"id": "a", "reasoning": true,
            "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high", "xhigh", "max"]}]}));
        let spec = thinking("anthropic", &adaptive).unwrap();
        assert_eq!(spec.mode, ThinkingMode::AnthropicAdaptive);
        assert_eq!(spec.efforts, vec![Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max]);

        let budget = row(serde_json::json!({"id": "b", "reasoning": true,
            "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high"]}, {"type": "budget_tokens", "min": 1024}]}));
        assert_eq!(thinking("anthropic", &budget).unwrap().mode, ThinkingMode::Budget);

        let gpt = row(serde_json::json!({"id": "g", "reasoning": true,
            "reasoning_options": [{"type": "effort", "values": ["none", "low", "medium", "high", "xhigh"]}]}));
        let spec = thinking("openai", &gpt).unwrap();
        assert_eq!(spec.mode, ThinkingMode::Effort);
        assert_eq!(spec.efforts, vec![Effort::Low, Effort::Medium, Effort::High, Effort::XHigh]);

        let gemini2 = row(serde_json::json!({"id": "g2", "reasoning": true,
            "reasoning_options": [{"type": "budget_tokens", "min": 128, "max": 32768}]}));
        let spec = thinking("google", &gemini2).unwrap();
        assert_eq!(spec.mode, ThinkingMode::Budget);
        assert_eq!(spec.budgets, Some([128, 2_048, 8_192, 32_768, 32_768, 32_768]));

        let plain = row(serde_json::json!({"id": "p", "reasoning": false}));
        assert!(thinking("openai", &plain).is_none());
    }

    #[test]
    fn parse_keeps_chat_rows_of_supported_providers() {
        let json = serde_json::json!({
            "openai": {"id": "openai", "name": "OpenAI", "models": {
                "gpt-x": {"id": "gpt-x", "name": "GPT X", "tool_call": true, "limit": {"context": 1000, "output": 100},
                    "modalities": {"input": ["text"], "output": ["text"]}, "cost": {"input": 1, "output": 2}},
                "img": {"id": "img", "kind": "image", "tool_call": true, "limit": {"context": 1000, "output": 100}},
                "old": {"id": "old", "status": "deprecated", "tool_call": true, "limit": {"context": 1000, "output": 100}},
                "broken": {"id": 7}
            }},
            "someone-else": {"id": "someone-else", "models": {}}
        });
        let snapshot = parse(json.to_string().as_bytes()).unwrap();
        assert_eq!(snapshot.keys().collect::<Vec<_>>(), vec!["openai"]);
        assert_eq!(snapshot["openai"].models.keys().collect::<Vec<_>>(), vec!["gpt-x"]);
        let models = map_provider(&snapshot["openai"]);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].pricing, Pricing { input: 1.0, output: 2.0, cache_read: 0.0, cache_write: 0.0 });
        assert_eq!(models[0].base_url.as_ref(), "https://api.openai.com/v1");
    }

    /// `bundled.date` is the day this exact snapshot was written, which
    /// dove's build.rs turns into Settings › Spending's "Updated with Dove ·
    /// Dec 1". After changing `bundled.json`, set the date and then this
    /// hash (`shasum -a 256 bundled.json`).
    #[test]
    fn the_snapshots_date_is_set_with_the_snapshot() {
        use sha2::{Digest as _, Sha256};
        let hash: String = Sha256::digest(BUNDLED.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hash, "0cd8537554405981192c607e8716ddf10f7b6efc1d3082ad9bcb18e9327c1376",
            "bundled.json changed: set bundled.date to the day it did, then this hash"
        );
        let date = include_str!("bundled.date").trim();
        let parts: Vec<u32> = date.split('-').map(|part| part.parse().expect("a number")).collect();
        assert!(matches!(parts[..], [2025..=9999, 1..=12, 1..=31]), "{date:?} is not a YYYY-MM-DD date");
        assert_eq!(date.len(), 10);
    }
}
