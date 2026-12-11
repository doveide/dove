//! The ChatGPT subscription's models (`openai-codex`): the models the Codex
//! client offers, served by `https://chatgpt.com/backend-api` over the Codex
//! Responses wire.
//!
//! Live discovery queries `GET {base}/codex/models?client_version=...` with
//! the signed-in ChatGPT token so newly released models (such as GPT-6.3
//! Astra) appear without waiting for a Dove release. The static roster below
//! is the offline fallback and initial seed before the first refresh.
//!
//! Fallback sources, read 2026-12-11:
//! - The roster and each model's context window: the models the Codex CLI
//!   lists in its picker (`visibility: "list"`, in its `priority` order) and
//!   their `context_window`, from `codex-rs/models-manager/models.json` in
//!   `openai/codex` (Apache-2.0). Codex serves less than the API's window, so
//!   the API row's limit doesn't apply.
//! - Prices: a ChatGPT plan bills Codex in credits, not per token. For
//!   every model the credit rate card lists
//!   (<https://learn.chatgpt.com/docs/pricing>, "Credits per 1M tokens"),
//!   the rates are the API's per-token prices at 25 credits per dollar, and
//!   "Codex credit billing has no separate cache-write charge"; so a row
//!   costs what the API row does, with no cache-write price.
//!
//! Everything else (output limit, images, thinking) is the `openai` row's.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context as _, bail};

use super::{bundled, default_compat};
use crate::{
    auth::openai_codex::{ORIGINATOR, account_id},
    providers::openai_responses::CODEX_CLIENT_VERSION,
    types::{Api, Effort, Json, Model, Pricing, ThinkingMode, ThinkingSpec},
};

/// The ChatGPT subscription provider.
pub const PROVIDER: &str = "openai-codex";

const BASE_URL: &str = "https://chatgpt.com/backend-api";
const DEFAULT_CONTEXT_WINDOW: u32 = 272_000;
const DEFAULT_MAX_TOKENS: u32 = 128_000;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The Codex picker's bundled fallback models and the context window Codex
/// gives each, in Codex `priority` order.
const MODELS: [(&str, u32); 12] = [
    ("gpt-6.3-astra", 272_000),
    ("gpt-6.2-sol", 500_000),
    ("gpt-6.2-astra", 272_000),
    ("gpt-6.1-terra", 500_000),
    ("gpt-6.1-sol", 500_000),
    ("gpt-6-astra", 272_000),
    ("gpt-6-sol", 272_000),
    ("gpt-6-luna", 272_000),
    ("gpt-5.6-sol", 272_000),
    ("gpt-5.6-terra", 272_000),
    ("gpt-5.6-luna", 272_000),
    ("gpt-5.5", 272_000),
];

/// `openai-codex` models: the roster's `openai` rows (a model the bundled
/// snapshot lacks is skipped) with Codex's window and billing.
pub fn models(openai: &[Model]) -> Vec<Model> {
    let provider: Arc<str> = PROVIDER.into();
    let base_url: Arc<str> = BASE_URL.into();
    MODELS
        .iter()
        .filter_map(|(id, context_window)| {
            let row = openai.iter().find(|model| model.provider.as_ref() == "openai" && model.id.as_ref() == *id)?;
            Some(Model {
                provider: provider.clone(),
                api: Api::OpenAiCodexResponses,
                base_url: base_url.clone(),
                context_window: *context_window,
                pricing: Pricing { cache_write: 0.0, ..row.pricing.clone() },
                compat: default_compat(PROVIDER, Api::OpenAiCodexResponses, &base_url),
                ..row.clone()
            })
        })
        .collect()
}

/// Normalize a Codex base URL by stripping any trailing `/codex/responses`
/// or `/codex` suffix accepted by [`crate::providers::openai_responses`].
fn normalize_base_url(base_url: Option<&str>) -> &str {
    let base = base_url.map(str::trim).filter(|url| !url.is_empty()).unwrap_or(BASE_URL).trim_end_matches('/');
    let base = base.strip_suffix("/codex/responses").or_else(|| base.strip_suffix("/codex")).unwrap_or(base).trim_end_matches('/');
    if base.is_empty() { BASE_URL } else { base }
}

/// Live Codex model discovery: queries `GET {base}/codex/models?client_version=...`
/// with the signed-in ChatGPT bearer token and merges each visible model with
/// bundled `openai` pricing/metadata when known.
pub fn discover(token: &str, base_url: Option<&str>) -> anyhow::Result<Vec<Model>> {
    let base = normalize_base_url(base_url);
    let url = format!("{base}/codex/models?client_version={CODEX_CLIENT_VERSION}");
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(DISCOVERY_TIMEOUT)).build().into();
    let mut request = agent
        .get(&url)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("originator", ORIGINATOR)
        .header("version", CODEX_CLIENT_VERSION)
        .header("User-Agent", format!("dove/{}", env!("CARGO_PKG_VERSION")));
    if let Some(account) = account_id(token) {
        request = request.header("chatgpt-account-id", &account);
    }
    let mut response = request.call().with_context(|| format!("GET {url}"))?;
    anyhow::ensure!(response.status().as_u16() == 200, "GET {url}: {}", response.status());
    let text = response.body_mut().read_to_string().with_context(|| format!("GET {url}"))?;
    let json: Json = serde_json::from_str(&text).with_context(|| format!("GET {url}: not JSON"))?;
    let bundled_openai: Vec<Model> = bundled::models().into_iter().filter(|m| m.provider.as_ref() == "openai").collect();
    let models = parse_models_response(&json, base, &bundled_openai)?;
    if models.is_empty() {
        bail!("GET {url}: no visible Codex models returned");
    }
    Ok(models)
}

/// Parse a Codex `/codex/models` payload into [`Model`] rows sorted by
/// `priority` ascending.
fn parse_models_response(json: &Json, base_url: &str, bundled_openai: &[Model]) -> anyhow::Result<Vec<Model>> {
    let entries = json.get("models").and_then(Json::as_array).context("no `models` array in Codex model list")?;
    let by_id: HashMap<&str, &Model> = bundled_openai.iter().map(|m| (m.id.as_ref(), m)).collect();
    let provider: Arc<str> = PROVIDER.into();
    let base: Arc<str> = base_url.into();
    let compat = default_compat(PROVIDER, Api::OpenAiCodexResponses, base_url);

    let mut ranked: Vec<(i64, usize, Model)> = Vec::new();
    for (ix, entry) in entries.iter().enumerate() {
        let Some(slug) = entry.get("slug").and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if let Some(visibility) = entry.get("visibility").and_then(Json::as_str)
            && visibility != "list"
        {
            continue;
        }
        let priority = entry.get("priority").and_then(Json::as_i64).unwrap_or(i64::MAX);
        let context_window = entry
            .get("context_window")
            .and_then(Json::as_u64)
            .filter(|n| *n > 0)
            .map(|n| n.min(u32::MAX as u64) as u32)
            .unwrap_or(DEFAULT_CONTEXT_WINDOW);
        let efforts = parse_efforts(entry);
        let thinking = (!efforts.is_empty()).then_some(ThinkingSpec { mode: ThinkingMode::Effort, efforts, budgets: None });
        let images = entry
            .get("input_modalities")
            .and_then(Json::as_array)
            .is_some_and(|list| list.iter().any(|item| item.as_str() == Some("image")));
        let display_name = entry.get("display_name").and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty());

        let model = if let Some(row) = by_id.get(slug) {
            Model {
                provider: provider.clone(),
                name: display_name.map(Arc::from).unwrap_or_else(|| row.name.clone()),
                api: Api::OpenAiCodexResponses,
                base_url: base.clone(),
                context_window,
                images: images || row.images,
                thinking: thinking.or_else(|| row.thinking.clone()),
                pricing: Pricing { cache_write: 0.0, ..row.pricing.clone() },
                compat: compat.clone(),
                ..(*row).clone()
            }
        } else {
            Model {
                provider: provider.clone(),
                id: slug.into(),
                name: display_name.unwrap_or(slug).into(),
                api: Api::OpenAiCodexResponses,
                base_url: base.clone(),
                context_window,
                max_tokens: DEFAULT_MAX_TOKENS.min(context_window),
                images,
                thinking,
                pricing: Pricing::default(),
                compat: compat.clone(),
                headers: Vec::new(),
            }
        };
        ranked.push((priority, ix, model));
    }
    ranked.sort_by_key(|(priority, ix, _)| (*priority, *ix));
    Ok(ranked.into_iter().map(|(_, _, model)| model).collect())
}

fn parse_efforts(entry: &Json) -> Vec<Effort> {
    let mut efforts: Vec<Effort> = entry
        .get("supported_reasoning_levels")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| item.get("effort").and_then(Json::as_str).and_then(bundled::parse_effort))
        .collect();
    efforts.sort();
    efforts.dedup();
    efforts
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
    };

    use serde_json::json;

    use super::*;
    use crate::{auth::openai_codex::test_jwt, catalog::bundled};

    #[test]
    fn the_roster_is_codex_s_with_its_windows_and_credit_prices() {
        let all = bundled::models();
        let codex: Vec<&Model> = all.iter().filter(|model| model.provider.as_ref() == PROVIDER).collect();
        assert_eq!(codex.len(), MODELS.len(), "every Codex model has a bundled openai row");
        let get = |id: &str| codex.iter().find(|model| model.id.as_ref() == id).copied().unwrap();
        let api = |id: &str| all.iter().find(|model| model.provider.as_ref() == "openai" && model.id.as_ref() == id).unwrap();

        let astra = get("gpt-6.3-astra");
        assert_eq!((astra.api, astra.base_url.as_ref(), astra.context_window), (Api::OpenAiCodexResponses, BASE_URL, 272_000));
        assert_eq!(astra.max_tokens, api("gpt-6.3-astra").max_tokens);
        assert_eq!(astra.pricing, Pricing { input: 8.0, output: 40.0, cache_read: 0.4, cache_write: 0.0 });

        let sol = get("gpt-6.1-sol");
        assert_eq!((sol.api, sol.base_url.as_ref(), sol.context_window), (Api::OpenAiCodexResponses, BASE_URL, 500_000));
        assert_eq!(sol.max_tokens, api("gpt-6.1-sol").max_tokens);
        // 50 / 2.5 / 250 credits per 1M tokens at 25 credits per dollar.
        assert_eq!(sol.pricing, Pricing { input: 2.0, output: 10.0, cache_read: 0.1, cache_write: 0.0 });
        assert_eq!(get("gpt-6.1-terra").context_window, 500_000);
        assert!(codex.iter().all(|model| model.pricing.cache_write == 0.0));
    }

    #[test]
    fn live_discovery_fetches_visible_codex_models_including_unbundled_ones() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = json!({
            "models": [
                {
                    "slug": "gpt-6.4-future",
                    "display_name": "GPT-6.4 Future",
                    "visibility": "list",
                    "priority": 0,
                    "context_window": 400000,
                    "input_modalities": ["text", "image"],
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}, {"effort": "xhigh"}]
                },
                {
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3 Astra",
                    "visibility": "list",
                    "priority": 1,
                    "context_window": 272000,
                    "input_modalities": ["text", "image"],
                    "supported_reasoning_levels": [{"effort": "medium"}, {"effort": "max"}]
                },
                {
                    "slug": "hidden-internal",
                    "display_name": "Hidden",
                    "visibility": "hide",
                    "priority": 2,
                    "context_window": 128000
                }
            ]
        })
        .to_string();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}", payload.len());
            stream.write_all(resp.as_bytes()).unwrap();
            req
        });

        let token = test_jwt(&json!({
            "https://api.openai.com/auth": {"chatgpt_account_id": "acct-test"}
        }));
        let models = discover(&token, Some(&format!("http://{addr}"))).unwrap();
        let req = server.join().unwrap();
        assert!(req.starts_with(&format!("GET /codex/models?client_version={CODEX_CLIENT_VERSION} ")), "{req}");
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("originator: codex_cli_rs\r\n"), "{req}");
        assert!(lower.contains("chatgpt-account-id: acct-test\r\n"), "{req}");

        let ids: Vec<&str> = models.iter().map(|m| m.id.as_ref()).collect();
        assert_eq!(ids, ["gpt-6.4-future", "gpt-6.3-astra"]);
        assert_eq!(models[0].context_window, 400_000);
        assert!(models[0].images);
        assert_eq!(models[0].thinking.as_ref().unwrap().efforts, vec![Effort::Low, Effort::High, Effort::XHigh]);
        assert_eq!(models[1].pricing.input, 8.0);
        assert_eq!(models[1].pricing.cache_write, 0.0);
    }

    #[test]
    fn custom_base_url_strips_codex_and_responses_suffixes() {
        assert_eq!(normalize_base_url(None), BASE_URL);
        assert_eq!(normalize_base_url(Some("")), BASE_URL);
        assert_eq!(normalize_base_url(Some("https://proxy.example/backend-api/")), "https://proxy.example/backend-api");
        assert_eq!(normalize_base_url(Some("https://proxy.example/backend-api/codex")), "https://proxy.example/backend-api");
        assert_eq!(normalize_base_url(Some("https://proxy.example/backend-api/codex/")), "https://proxy.example/backend-api");
        assert_eq!(normalize_base_url(Some("https://proxy.example/backend-api/codex/responses")), "https://proxy.example/backend-api");
        assert_eq!(normalize_base_url(Some("https://proxy.example/backend-api/codex/responses/")), "https://proxy.example/backend-api");

        for suffix in ["/codex", "/codex/responses"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let payload = json!({
                "models": [{"slug": "gpt-6.4-proxy", "visibility": "list", "priority": 0, "context_window": 272000}]
            })
            .to_string();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let resp =
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}", payload.len());
                stream.write_all(resp.as_bytes()).unwrap();
                req
            });
            let models = discover("plain-proxy-token", Some(&format!("http://{addr}{suffix}"))).unwrap();
            let req = server.join().unwrap();
            assert!(req.starts_with(&format!("GET /codex/models?client_version={CODEX_CLIENT_VERSION} ")), "{suffix}: {req}");
            assert!(!req.to_ascii_lowercase().contains("chatgpt-account-id:"), "non-JWT token omits account id header");
            assert_eq!(models[0].base_url.as_ref(), format!("http://{addr}"));
        }
    }
}
