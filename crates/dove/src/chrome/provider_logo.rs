//! A model's provider logo (`icons/providers/…`), drawn as a monochrome
//! glyph in the text colour around it: inside the composer's context ring
//! and before each row of the model picker.

/// The logo of the provider serving `model`: `provider` when the catalogue
/// names it, else the `provider/` that leads the id (`anthropic/claude-…`),
/// else the model family of a bare id (`claude-…`, `gpt-…`, `gemini-…`).
/// `None` for a provider without a logo.
pub fn logo(model: &str, provider: Option<&str>) -> Option<&'static str> {
    let provider = provider.or_else(|| model.split_once('/').map(|(provider, _)| provider));
    match provider {
        Some(provider) => provider_logo(provider),
        None => family_logo(model),
    }
}

fn provider_logo(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "anthropic" | "anthropic-api" => "icons/providers/anthropic.svg",
        "openai" | "openai-codex" | "openai-codex-device" => "icons/providers/openai.svg",
        "google" | "google-gemini-cli" | "google-antigravity" | "google-vertex" | "acp" => "icons/providers/google.svg",
        "openrouter" => "icons/providers/openrouter.svg",
        "ollama" | "ollama-cloud" => "icons/providers/ollama.svg",
        _ => return None,
    })
}

/// A bare id's provider, by its family (agents that report ids without one).
fn family_logo(id: &str) -> Option<&'static str> {
    let provider = if id.starts_with("claude") {
        "anthropic"
    } else if id.starts_with("gpt") || id.starts_with("o3") || id.starts_with("o4") || id.contains("codex") {
        "openai"
    } else if id.starts_with("gemini") {
        "google"
    } else {
        return None;
    };
    provider_logo(provider)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn maps_models_to_their_provider() {
        let anthropic = Some("icons/providers/anthropic.svg");
        let openai = Some("icons/providers/openai.svg");
        assert_eq!(logo("anthropic/claude-opus-5-5", None), anthropic);
        assert_eq!(logo("anthropic/claude-opus-5-5", Some("anthropic")), anthropic);
        assert_eq!(logo("openai/gpt-6-luna", None), openai);
        assert_eq!(logo("openai-codex/gpt-5.6-sol", None), openai);
        assert_eq!(logo("google/gemini-3.1-pro-preview", None), Some("icons/providers/google.svg"));
        assert_eq!(logo("ollama/qwen3:8b", None), Some("icons/providers/ollama.svg"));
        // The provider serving it, not the model's maker.
        assert_eq!(logo("openrouter/anthropic/claude-opus-5.5", None), Some("icons/providers/openrouter.svg"));
        assert_eq!(logo("x-ai/grok-4.20", Some("openrouter")), Some("icons/providers/openrouter.svg"));
        // The catalog's other ids for the same service.
        assert_eq!(logo("gemini-3.1-pro", Some("google-gemini-cli")), Some("icons/providers/google.svg"));
        assert_eq!(logo("gpt-5.6-sol", Some("openai-codex-device")), openai);
        assert_eq!(logo("anthropic-api/claude-opus-5-5", None), anthropic);
        assert_eq!(logo("claude-opus-5-5", Some("anthropic-api")), anthropic);
        assert_eq!(logo("ollama-cloud/qwen3-coder:480b", None), Some("icons/providers/ollama.svg"));
        // Bare ids, as other agents report them.
        assert_eq!(logo("claude-sonnet-5", None), anthropic);
        assert_eq!(logo("gpt-5-codex", None), openai);
        assert_eq!(logo("gemini-3.8-flash", None), Some("icons/providers/google.svg"));
    }

    #[test]
    fn unknown_providers_have_no_logo() {
        assert_eq!(logo("lm-studio/gpt-oss-20b", None), None, "a named provider decides, not the family");
        assert_eq!(logo("my-endpoint/llama-4", None), None);
        assert_eq!(logo("claude-opus-5-5", Some("bedrock")), None);
        assert_eq!(logo("default", None), None);
        assert_eq!(logo("", None), None);
    }

    #[test]
    fn every_logo_is_bundled() {
        use gpui_kit::AssetSource as _;
        for logo in ["anthropic", "openai", "google", "openrouter", "ollama"].map(provider_logo) {
            let logo = logo.unwrap();
            assert!(crate::assets::DoveAssets.load(logo).unwrap().is_some(), "{logo} is not bundled");
        }
    }
}
