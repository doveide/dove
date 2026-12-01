//! Azure AI Foundry's Anthropic endpoint (`anthropic-foundry`, the
//! Anthropic provider's env hook). With `CLAUDE_CODE_USE_FOUNDRY` on, the
//! environment's Claude credential is `ANTHROPIC_FOUNDRY_API_KEY` (else the
//! usual `ANTHROPIC_OAUTH_TOKEN` / `ANTHROPIC_API_KEY`), requests go to
//! `FOUNDRY_BASE_URL` (else `ANTHROPIC_BASE_URL`) and carry
//! `ANTHROPIC_CUSTOM_HEADERS` (`Name: value` pairs, one per line or comma
//! separated). Without Foundry mode the hook steps aside and the provider's
//! own variables apply.

use super::Env;
use crate::{
    catalog::spec::ProviderSpec,
    types::{AuthKind, ResolvedAuth},
};

/// Whether Foundry mode is on (`CLAUDE_CODE_USE_FOUNDRY`).
pub fn enabled(var: Env<'_>) -> bool {
    var("CLAUDE_CODE_USE_FOUNDRY")
        .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

/// The `anthropic-foundry` env hook.
pub(crate) fn env_auth(_spec: &ProviderSpec, var: Env<'_>) -> Option<ResolvedAuth> {
    if !enabled(var) {
        return None;
    }
    let (token, kind) = [
        ("ANTHROPIC_FOUNDRY_API_KEY", AuthKind::ApiKey),
        ("ANTHROPIC_OAUTH_TOKEN", AuthKind::OAuth),
        ("ANTHROPIC_API_KEY", AuthKind::ApiKey),
    ]
    .into_iter()
    .find_map(|(name, kind)| Some((var(name)?.trim().to_owned(), kind)).filter(|(token, _)| !token.is_empty()))?;
    // A Claude subscription token wherever it came from.
    let kind = if token.contains("sk-ant-oat") { AuthKind::OAuth } else { kind };
    let base_url = ["FOUNDRY_BASE_URL", "ANTHROPIC_BASE_URL"].into_iter().find_map(|name| normalize_base_url(&var(name)?));
    let headers = var("ANTHROPIC_CUSTOM_HEADERS").map(|text| custom_headers(&text)).unwrap_or_default();
    Some(ResolvedAuth { kind, token, base_url, headers, ..Default::default() })
}

/// Trimmed, no trailing `/` or `/v1`.
fn normalize_base_url(url: &str) -> Option<String> {
    let base = url.trim().trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    (!base.is_empty()).then(|| base.to_owned())
}

/// `Name: value` entries split on newlines and commas; a later name
/// replaces an earlier one.
fn custom_headers(text: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for entry in text.split(['\n', ',']).map(str::trim) {
        let Some((name, value)) = entry.split_once(':') else { continue };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || value.is_empty() {
            continue;
        }
        headers.retain(|(existing, _)| existing != name);
        headers.push((name.to_owned(), value.to_owned()));
    }
    headers
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::{
        catalog::spec,
        providers::{Provider, anthropic::AnthropicProvider, test_support::*},
        types::{Api, Context, StreamOptions},
    };

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect();
        move |name: &str| map.get(name).cloned()
    }

    fn claude() -> &'static ProviderSpec {
        spec::provider("anthropic").unwrap()
    }

    #[test]
    fn the_catalog_names_the_hook_and_this_build_has_it() {
        assert_eq!(claude().env_hook.as_deref(), Some("anthropic-foundry"));
        assert!(super::super::env("anthropic-foundry").is_some());
    }

    #[test]
    fn steps_aside_outside_foundry_mode() {
        assert_eq!(env_auth(claude(), &env(&[("ANTHROPIC_API_KEY", "sk-ant-k"), ("FOUNDRY_BASE_URL", "https://f")])), None);
        assert_eq!(env_auth(claude(), &env(&[("CLAUDE_CODE_USE_FOUNDRY", "0"), ("ANTHROPIC_API_KEY", "sk-ant-k")])), None);
        // On, but no credential at all.
        assert_eq!(env_auth(claude(), &env(&[("CLAUDE_CODE_USE_FOUNDRY", "1")])), None);
    }

    #[test]
    fn foundry_key_first_then_the_anthropic_variables() {
        let all = [
            ("CLAUDE_CODE_USE_FOUNDRY", " Yes "),
            ("ANTHROPIC_FOUNDRY_API_KEY", "azure-key"),
            ("ANTHROPIC_OAUTH_TOKEN", "sk-ant-oat01-t"),
            ("ANTHROPIC_API_KEY", "sk-ant-api"),
            ("FOUNDRY_BASE_URL", "https://res.services.ai.azure.com/anthropic/v1/"),
            ("ANTHROPIC_BASE_URL", "https://gateway.example"),
            ("ANTHROPIC_CUSTOM_HEADERS", "X-Tenant: acme, X-Trace: a:b\nbroken\nX-Tenant: contoso"),
        ];
        let auth = env_auth(claude(), &env(&all)).unwrap();
        assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::ApiKey, "azure-key"));
        assert_eq!(auth.base_url.as_deref(), Some("https://res.services.ai.azure.com/anthropic"));
        assert_eq!(auth.headers, vec![("X-Trace".to_owned(), "a:b".to_owned()), ("X-Tenant".to_owned(), "contoso".to_owned())]);

        let auth = env_auth(claude(), &env(&all[..1].iter().chain(&all[2..4]).copied().collect::<Vec<_>>())).unwrap();
        assert_eq!((auth.kind, auth.token.as_str(), auth.base_url), (AuthKind::OAuth, "sk-ant-oat01-t", None));
        let auth = env_auth(claude(), &env(&[all[0], all[3], all[5]])).unwrap();
        assert_eq!((auth.kind, auth.token.as_str()), (AuthKind::ApiKey, "sk-ant-api"));
        assert_eq!(auth.base_url.as_deref(), Some("https://gateway.example"));
    }

    #[test]
    fn claude_requests_go_to_the_foundry_endpoint() {
        let sse_body = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n\
event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n\
event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let (server, requests) = serve(vec![sse(sse_body)]);
        let base = format!("{server}/anthropic");
        let auth = env_auth(
            claude(),
            &env(&[
                ("CLAUDE_CODE_USE_FOUNDRY", "1"),
                ("ANTHROPIC_FOUNDRY_API_KEY", "azure-key"),
                ("FOUNDRY_BASE_URL", &base),
                ("ANTHROPIC_CUSTOM_HEADERS", "X-Tenant: acme"),
            ]),
        )
        .unwrap();
        let model = model(Api::AnthropicMessages, "anthropic", "claude-sonnet-4", "https://api.anthropic.com");
        let ctx = Context { system: vec!["sys".into()], messages: vec![user("hello")], tools: vec![] };
        let (events, _) = collect(&AnthropicProvider as &dyn Provider, &model, &ctx, &StreamOptions::default(), &auth);
        assert_eq!(text_of(&events), "hi");
        let request = requests.recv().unwrap();
        assert_eq!(request.path, "/anthropic/v1/messages");
        assert_eq!(request.header("authorization"), Some("Bearer azure-key"));
        assert_eq!(request.header("x-tenant"), Some("acme"));
    }
}
