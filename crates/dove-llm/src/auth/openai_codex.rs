//! ChatGPT (Codex) OAuth: the `openai-codex-profile` hook (the browser login
//! and refresh run on the catalog's `openai-codex` rules) and the token
//! client the device login exchanges its code with. The ChatGPT account id
//! requests need (`ChatGPT-Account-Id`) comes from the access token's JWT
//! claims.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use super::oauth::{Hook, OAuthCredentials, OAuthFlow, Phase};
use crate::types::Json;

pub const PROVIDER: &str = "openai-codex";
/// The `originator` dove presents to ChatGPT, the Codex CLI's: on the
/// login's authorization URL (the catalog's `openai-codex` rule, set by
/// `scripts/gen_providers.mjs`) and on every Codex request.
pub const ORIGINATOR: &str = "codex_cli_rs";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const AUTHORIZE_URL: &str = "https://auth.openai.com/oauth/authorize";
const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const SCOPES: &[&str] = &["openid", "profile", "email", "offline_access", "api.connectors.read", "api.connectors.invoke"];
const AUTH_CLAIM: &str = "https://api.openai.com/auth";
const PROFILE_CLAIM: &str = "https://api.openai.com/profile";

/// The client ChatGPT's device login (`auth::hooks::openai_codex_device`)
/// exchanges its authorization code with.
pub(crate) fn flow() -> OAuthFlow {
    OAuthFlow {
        provider: PROVIDER.into(),
        client_id: CLIENT_ID.to_owned(),
        client_secret: None,
        authorize_url: AUTHORIZE_URL.to_owned(),
        scopes: SCOPES.iter().map(|scope| (*scope).to_owned()).collect(),
        authorize_params: &[
            ("id_token_add_organizations", "true"),
            ("codex_cli_simplified_flow", "true"),
            ("originator", ORIGINATOR),
        ],
        token_url: TOKEN_URL.to_owned(),
        resource_params: Vec::new(),
        timeout: Duration::from_secs(15),
        hook: Hook::CodexProfile,
        instructions: "A browser window should open. Complete login to finish. If it can't reach this machine, paste the final redirect URL here.",
    }
}

/// The unverified payload of a JWT.
fn jwt_claims(token: &str) -> Option<Json> {
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn claim(claims: Option<&Json>, outer: &str, inner: &str) -> Option<String> {
    let value = claims?.get(outer)?.get(inner)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// `chatgpt_account_id` from an access token.
pub fn account_id(access_token: &str) -> Option<String> {
    claim(jwt_claims(access_token).as_ref(), AUTH_CLAIM, "chatgpt_account_id")
}

/// Account, email and plan from the access and id tokens. A login whose
/// tokens name neither an account nor an email is rejected; a refresh keeps
/// what was stored.
pub(crate) fn profile_hook(
    credentials: &mut OAuthCredentials,
    raw: &Json,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    let access = jwt_claims(&credentials.access);
    let id = raw.get("id_token").and_then(Json::as_str).and_then(jwt_claims);
    let pick = |outer: &str, inner: &str| claim(access.as_ref(), outer, inner).or_else(|| claim(id.as_ref(), outer, inner));
    let account = pick(AUTH_CLAIM, "chatgpt_account_id");
    let email = pick(PROFILE_CLAIM, "email").map(|email| email.to_lowercase());
    let plan = pick(AUTH_CLAIM, "chatgpt_plan_type").map(|plan| plan.to_lowercase());
    if phase == Phase::Login && account.is_none() && email.is_none() {
        anyhow::bail!("the ChatGPT login returned no account identity");
    }
    credentials.account_id = account.or_else(|| stored.and_then(|stored| stored.account_id.clone()));
    credentials.email = email.or_else(|| stored.and_then(|stored| stored.email.clone()));
    if phase == Phase::Login {
        credentials.org_id = credentials.account_id.clone();
        credentials.org_name = plan;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn test_jwt(claims: &Json) -> String {
    format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn identity_comes_from_jwt_claims() {
        let access = test_jwt(&json!({
            AUTH_CLAIM: {"chatgpt_account_id": "acct-1", "chatgpt_plan_type": "Pro"},
            PROFILE_CLAIM: {"email": "Me@Example.com"}
        }));
        assert_eq!(account_id(&access).as_deref(), Some("acct-1"));
        let mut credentials = OAuthCredentials { access, ..Default::default() };
        profile_hook(&mut credentials, &json!({}), Phase::Login, None).unwrap();
        assert_eq!(credentials.account_id.as_deref(), Some("acct-1"));
        assert_eq!(credentials.email.as_deref(), Some("me@example.com"));
        assert_eq!(credentials.org_id.as_deref(), Some("acct-1"));
        assert_eq!(credentials.org_name.as_deref(), Some("pro"));

        let mut anonymous = OAuthCredentials { access: "not-a-jwt".into(), ..Default::default() };
        assert!(profile_hook(&mut anonymous, &json!({}), Phase::Login, None).is_err());
        let stored = OAuthCredentials { account_id: Some("kept".into()), ..Default::default() };
        profile_hook(&mut anonymous, &json!({}), Phase::Refresh, Some(&stored)).unwrap();
        assert_eq!(anonymous.account_id.as_deref(), Some("kept"));
    }
}
