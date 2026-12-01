//! The ChatGPT subscription's models (`openai-codex`): the models the Codex
//! client offers, served by `https://chatgpt.com/backend-api` over the Codex
//! Responses wire.
//!
//! Sources, read 2026-11-15:
//! - The roster and each model's context window: the models the Codex CLI
//!   lists in its picker (`visibility: "list"`, in its `priority` order) and
//!   their `context_window`, from `codex-rs/models-manager/models.json` in
//!   `openai/codex` (Apache-2.0) at `126a0ee92e`. Codex serves less than
//!   the API's window, so the API row's limit doesn't apply.
//! - Prices: a ChatGPT plan bills Codex in credits, not per token. For
//!   every model the credit rate card lists
//!   (<https://learn.chatgpt.com/docs/pricing>, "Credits per 1M tokens"),
//!   the rates are the API's per-token prices at 25 credits per dollar, and
//!   "Codex credit billing has no separate cache-write charge"; so a row
//!   costs what the API row does, with no cache-write price.
//!
//! Everything else (output limit, images, thinking) is the `openai` row's.

use std::sync::Arc;

use super::default_compat;
use crate::types::{Api, Model, Pricing};

/// The ChatGPT subscription provider.
pub const PROVIDER: &str = "openai-codex";

const BASE_URL: &str = "https://chatgpt.com/backend-api";

/// The Codex picker's models and the context window Codex gives each.
const MODELS: [(&str, u32); 9] = [
    ("gpt-6.1-sol", 272_000),
    ("gpt-6-astra", 272_000),
    ("gpt-6-sol", 272_000),
    ("gpt-6-luna", 272_000),
    ("gpt-5.6-sol", 272_000),
    ("gpt-6.1-terra", 500_000),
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

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::catalog::bundled;

    #[test]
    fn the_roster_is_codex_s_with_its_windows_and_credit_prices() {
        let all = bundled::models();
        let codex: Vec<&Model> = all.iter().filter(|model| model.provider.as_ref() == PROVIDER).collect();
        assert_eq!(codex.len(), MODELS.len(), "every Codex model has a bundled openai row");
        let get = |id: &str| codex.iter().find(|model| model.id.as_ref() == id).copied().unwrap();
        let api = |id: &str| all.iter().find(|model| model.provider.as_ref() == "openai" && model.id.as_ref() == id).unwrap();

        let sol = get("gpt-6.1-sol");
        assert_eq!((sol.api, sol.base_url.as_ref(), sol.context_window), (Api::OpenAiCodexResponses, BASE_URL, 272_000));
        assert_eq!(sol.max_tokens, api("gpt-6.1-sol").max_tokens);
        // 50 / 2.5 / 250 credits per 1M tokens at 25 credits per dollar.
        assert_eq!(sol.pricing, Pricing { input: 2.0, output: 10.0, cache_read: 0.1, cache_write: 0.0 });
        assert_eq!(get("gpt-6.1-terra").context_window, 500_000);
        assert!(codex.iter().all(|model| model.pricing.cache_write == 0.0));
    }
}
