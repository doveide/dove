//! Claude Pro/Max OAuth: the `anthropic-identity` hook (the login and
//! refresh run on the catalog's `anthropic` rules) and the Claude Code
//! versions dove presents.
//!
//! Subscription logins depend on presenting Claude Code's client identity;
//! they're opt-in and subject to Anthropic's terms.

use std::time::Duration;

use super::oauth::{OAuthCredentials, Phase};
use crate::types::Json;

/// The Claude subscription (Pro/Max sign-in).
pub const PROVIDER: &str = "anthropic";
/// Anthropic's API with a Console key: the same models as [`PROVIDER`],
/// billed per token. Its own provider so both can be signed in at once.
pub const API_PROVIDER: &str = "anthropic-api";
pub(crate) const BOOTSTRAP_URL: &str = "https://api.anthropic.com/api/claude_cli/bootstrap";
const BOOTSTRAP_MODEL: &str = "claude-opus-4-8";
/// The Claude Code release whose fingerprint dove presents.
pub const CLAUDE_CODE_VERSION: &str = "2.1.321";
/// The `@anthropic-ai/sdk` bundled by that release: the refresh rule's
/// `{claude_code_sdk_version}` in its User-Agent.
pub(crate) const CLAUDE_CODE_SDK_VERSION: &str = "0.128.0";

/// Fill the account (and at login the organization) from Claude Code's
/// bootstrap endpoint when the token response left them out. Failures keep
/// the credentials as they are.
pub(crate) fn identity_hook(credentials: &mut OAuthCredentials, phase: Phase, bootstrap_url: &str) {
    let need_org = phase == Phase::Login && credentials.org_id.is_none();
    if credentials.account_id.is_some() && credentials.email.is_some() && !need_org {
        return;
    }
    let Some(identity) = bootstrap(&credentials.access, bootstrap_url) else { return };
    let field = |path: &str| {
        identity.get("oauth_account")?.get(path)?.as_str().filter(|value| !value.is_empty()).map(str::to_owned)
    };
    credentials.account_id = credentials.account_id.take().or_else(|| field("account_uuid"));
    credentials.email = credentials.email.take().or_else(|| field("account_email"));
    if phase == Phase::Login {
        credentials.org_id = credentials.org_id.take().or_else(|| field("organization_uuid"));
        credentials.org_name = credentials.org_name.take().or_else(|| field("organization_name"));
    }
}

fn bootstrap(access: &str, url: &str) -> Option<Json> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).build().into();
    let url = format!("{url}?entrypoint=cli&model={BOOTSTRAP_MODEL}");
    let mut response = agent
        .get(&url)
        .header("Accept", "application/json, text/plain, */*")
        .header("Authorization", format!("Bearer {access}"))
        .header("Content-Type", "application/json")
        .header("User-Agent", format!("claude-code/{CLAUDE_CODE_VERSION}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .call()
        .map_err(|err| log::debug!("Claude bootstrap identity lookup failed: {err}"))
        .ok()?;
    serde_json::from_str(&response.body_mut().read_to_string().ok()?).ok()
}
