//! xAI Grok (SuperGrok / X Premium+) sign-in: the `xai-token-endpoint` value
//! hook. The device login's token endpoint comes from xAI's OIDC discovery,
//! pinned to HTTPS `x.ai` / `*.x.ai` because it receives every future
//! refresh token.

use std::time::Duration;

use anyhow::{Context as _, bail};

use super::Env;
use crate::{
    auth::{common, oauth::OAuthCredentials},
    catalog::spec::ProviderSpec,
    types::{AuthKind, Json, ResolvedAuth},
};

pub const PROVIDER: &str = "xai-oauth";
const DISCOVERY_URL: &str = "https://auth.x.ai/.well-known/openid-configuration";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(15);

fn is_xai_host(host: &str) -> bool {
    host == "x.ai" || host.ends_with(".x.ai")
}

/// `validateXAIEndpoint`: HTTPS on `x.ai` or a subdomain.
pub fn validate_endpoint(url: &str, field: &str) -> anyhow::Result<String> {
    let invalid = || anyhow::anyhow!("Invalid xAI {field}: {url}");
    let rest = url.strip_prefix("https://").ok_or_else(invalid)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = match host_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|ch| ch.is_ascii_digit()) => host,
        _ => host_port,
    }
    .to_ascii_lowercase();
    if host.is_empty() || !is_xai_host(&host) {
        return Err(invalid());
    }
    Ok(url.to_owned())
}

/// The token endpoint from the discovery document at `url`.
pub(crate) fn token_endpoint_at(url: &str) -> anyhow::Result<String> {
    let headers = [("Accept".to_owned(), "application/json".to_owned())];
    let response = common::send("GET", url, &headers, None, DISCOVERY_TIMEOUT).context("xAI OIDC discovery failed")?;
    if response.status != 200 {
        bail!("xAI OIDC discovery returned status {}.", response.status);
    }
    let Json::Object(document) = &response.body else { bail!("xAI OIDC discovery response was not a JSON object.") };
    let endpoint = document.get("token_endpoint").and_then(Json::as_str).map(str::trim).unwrap_or_default();
    if endpoint.is_empty() {
        bail!("xAI OIDC discovery response was missing token_endpoint.");
    }
    validate_endpoint(endpoint, "token_endpoint")
}

/// The registered `xai-token-endpoint` hook (`getXAITokenEndpoint`).
pub(crate) fn token_endpoint(_env: Env<'_>) -> anyhow::Result<String> {
    token_endpoint_at(DISCOVERY_URL)
}

/// The registered request-auth hook: the access token is a bearer for
/// `api.x.ai` (not a Claude-style subscription token).
pub(crate) fn request_auth(_spec: &ProviderSpec, _credentials: &OAuthCredentials, auth: &mut ResolvedAuth) -> anyhow::Result<()> {
    auth.kind = AuthKind::ApiKey;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::common::test_server;

    #[test]
    fn endpoints_are_pinned_to_https_xai() {
        assert!(validate_endpoint("https://auth.x.ai/oauth2/token", "t").is_ok());
        assert!(validate_endpoint("https://x.ai/token", "t").is_ok());
        assert!(validate_endpoint("https://AUTH.X.AI:443/token", "t").is_ok());
        for bad in
            ["http://auth.x.ai/token", "https://evil.com/x.ai", "https://x.ai.evil.com/", "https://evilx.ai/", "https://user@evil.com/"]
        {
            let err = validate_endpoint(bad, "token_endpoint").unwrap_err();
            assert_eq!(err.to_string(), format!("Invalid xAI token_endpoint: {bad}"));
        }
    }

    #[test]
    fn discovery_reads_and_validates_the_token_endpoint() {
        let (base, _) = test_server::serve(|request| match request.path.as_str() {
            "/good" => (200, r#"{"token_endpoint":" https://auth.x.ai/oauth2/token "}"#.into()),
            "/foreign" => (200, r#"{"token_endpoint":"https://attacker.example/token"}"#.into()),
            "/missing" => (200, "{}".into()),
            _ => (503, String::new()),
        });
        assert_eq!(token_endpoint_at(&format!("{base}/good")).unwrap(), "https://auth.x.ai/oauth2/token");
        assert!(token_endpoint_at(&format!("{base}/foreign")).unwrap_err().to_string().contains("Invalid xAI"));
        assert!(token_endpoint_at(&format!("{base}/missing")).unwrap_err().to_string().contains("missing token_endpoint"));
        assert!(token_endpoint_at(&format!("{base}/down")).unwrap_err().to_string().contains("status 503"));
    }
}
