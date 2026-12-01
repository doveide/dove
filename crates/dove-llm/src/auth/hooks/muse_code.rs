//! Muse Code (Meta): the `muse-code-key` after-exchange hook. Meta's device
//! login yields an account token that never expires and can't be refreshed;
//! model requests use the Model API key it mints. The stored `access` is
//! `{"oauthAccessToken", "apiKey"}`, and requests send the key.
//!
//! There is no refresh: when Meta revokes the key (the subscription lapses,
//! the user signs out elsewhere) requests answer 401, the store disables the
//! login, and [`REVOKED`] tells the user to sign in again.

use std::time::Duration;

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};

use crate::{
    auth::{
        common,
        oauth::{OAuthCredentials, Phase},
    },
    catalog::spec::ProviderSpec,
    types::{AuthKind, Json, ResolvedAuth},
};

pub const PROVIDER: &str = "muse-code";
const KEY_URL: &str = "https://api.meta.ai/muse-code/key";
const API_VERSION: &str = "1.0.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Shown for a Muse Code login Meta no longer accepts.
pub const REVOKED: &str =
    "Meta no longer accepts your Muse Code sign-in (it was revoked or the subscription ended). Sign in again.";

/// What a Muse Code login stores as `access`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MuseCredential {
    pub oauth_access_token: String,
    pub api_key: String,
}

impl std::fmt::Debug for MuseCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MuseCredential(<redacted>)")
    }
}

/// `parseMuseCodeCredential`.
pub fn parse(access: &str) -> anyhow::Result<MuseCredential> {
    let parsed: MuseCredential =
        serde_json::from_str(access).ok().context("Muse Code credential is invalid; sign in again")?;
    if parsed.oauth_access_token.trim().is_empty() || parsed.api_key.trim().is_empty() {
        bail!("Muse Code credential is invalid; sign in again");
    }
    Ok(parsed)
}

/// The bearer of model requests: the minted key.
pub fn request_token(access: &str) -> anyhow::Result<String> {
    Ok(parse(access)?.api_key)
}

/// `requestMuseCodeKey`.
fn request_key(url: &str, access_token: &str, onboard: bool) -> anyhow::Result<Json> {
    let headers = [
        ("Accept".to_owned(), "application/json".to_owned()),
        ("Authorization".to_owned(), format!("Bearer {access_token}")),
        ("x-api-version".to_owned(), API_VERSION.to_owned()),
    ];
    let body = if onboard { r#"{"onboard":true}"# } else { "{}" };
    let response = common::send("POST", url, &headers, Some(("application/json", body.to_owned())), REQUEST_TIMEOUT)
        .context("Muse Code key exchange")?;
    if !response.ok() {
        let text = match &response.body {
            Json::String(text) => text.clone(),
            Json::Null => String::new(),
            other => other.to_string(),
        };
        let excerpt: String = text.trim().chars().take(500).collect();
        let suffix = if excerpt.is_empty() { String::new() } else { format!(" {excerpt}") };
        return Err(crate::auth::oauth::TokenError {
            status: response.status,
            message: format!("Muse Code key exchange failed: {}{suffix}", response.status),
        }
        .into());
    }
    match response.body {
        Json::Object(_) => Ok(response.body),
        _ => bail!("Muse Code key exchange returned invalid JSON"),
    }
}

fn trimmed(body: &Json, key: &str) -> Option<String> {
    body.get(key).and_then(Json::as_str).map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// `attachMuseCodeApiKey` against `key_url`.
pub(crate) fn attach_key_at(key_url: &str, credentials: OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    // A credential that already carries a key keeps it: the endpoint is
    // rate-limited and returns the same key for the account.
    if parse(&credentials.access).is_ok() {
        return Ok(credentials);
    }
    let payload = request_key(key_url, &credentials.access, true)?;
    if payload.get("is_subs_active").and_then(Json::as_bool) == Some(false) {
        return Err(crate::auth::oauth::TokenError {
            status: 403,
            message: "invalid_grant: Muse Code subscription is inactive".to_owned(),
        }
        .into());
    }
    let Some(api_key) = trimmed(&payload, "api_key") else {
        let action = trimmed(&payload, "action_url").or_else(|| trimmed(&payload, "require_payment_action_url"));
        if payload.get("require_payment").and_then(Json::as_bool) == Some(true) || action.is_some() {
            match action {
                Some(url) => bail!("Muse Code subscription is required: {url}"),
                None => bail!("Muse Code subscription is required"),
            }
        }
        bail!("Muse Code key response is missing api_key");
    };
    let email = trimmed(&payload, "user_email").map(|email| email.to_lowercase());
    let Some(account_id) = trimmed(&payload, "user_id").or_else(|| email.clone()) else {
        bail!("Muse Code key response is missing a stable account identity");
    };
    let access = serde_json::to_string(&MuseCredential { oauth_access_token: credentials.access.clone(), api_key })?;
    Ok(OAuthCredentials { access, account_id: Some(account_id), email, ..credentials })
}

/// The registered `muse-code-key` after-exchange hook.
pub(crate) fn attach_key(
    credentials: &mut OAuthCredentials,
    _raw: &Json,
    _phase: Phase,
    _stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    *credentials = attach_key_at(KEY_URL, std::mem::take(credentials))?;
    Ok(())
}

/// The registered request-auth hook: requests send the minted key and
/// Meta's API version.
pub(crate) fn request_auth(_spec: &ProviderSpec, credentials: &OAuthCredentials, auth: &mut ResolvedAuth) -> anyhow::Result<()> {
    auth.token = request_token(&credentials.access)?;
    auth.kind = AuthKind::ApiKey;
    auth.headers.push(("x-api-version".to_owned(), API_VERSION.to_owned()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::auth::common::{NEVER_EXPIRES, test_server};

    fn fresh() -> OAuthCredentials {
        OAuthCredentials { access: "meta-account-token".into(), expires: NEVER_EXPIRES, ..Default::default() }
    }

    #[test]
    fn mints_the_key_and_stores_both_tokens() {
        let (base, seen) = test_server::serve(|_| {
            (200, json!({"api_key": " mk-1 ", "user_email": "Me@Meta.COM", "user_id": "42", "is_subs_active": true}).to_string())
        });
        let credentials = attach_key_at(&format!("{base}/muse-code/key"), fresh()).unwrap();
        assert_eq!(request_token(&credentials.access).unwrap(), "mk-1");
        assert_eq!(parse(&credentials.access).unwrap().oauth_access_token, "meta-account-token");
        assert_eq!((credentials.account_id.as_deref(), credentials.email.as_deref()), (Some("42"), Some("me@meta.com")));
        assert_eq!(credentials.expires, NEVER_EXPIRES);
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request.header("authorization"), Some("Bearer meta-account-token"));
        assert_eq!(request.header("x-api-version"), Some("1.0.0"));
        assert_eq!(request.body, r#"{"onboard":true}"#);
        // A credential that has its key isn't minted again.
        let again = attach_key_at(&format!("{base}/muse-code/key"), credentials.clone()).unwrap();
        assert_eq!(again, credentials);
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn inactive_unpaid_and_broken_answers_fail_clearly() {
        for (payload, status, expected) in [
            (json!({"is_subs_active": false, "api_key": "k"}), 200, "subscription is inactive"),
            (json!({"require_payment": true, "action_url": "https://meta.ai/pay"}), 200, "subscription is required: https://meta.ai/pay"),
            (json!({"user_id": "1"}), 200, "missing api_key"),
            (json!({"api_key": "k"}), 200, "missing a stable account identity"),
            (json!({"error": "rate limited"}), 429, "key exchange failed: 429"),
        ] {
            let (base, _) = test_server::serve(move |_| (status, payload.to_string()));
            let err = attach_key_at(&base, fresh()).unwrap_err();
            assert!(err.to_string().contains(expected), "{expected}: {err}");
        }
        assert!(parse("not json").is_err());
        assert!(parse(r#"{"oauthAccessToken":"a","apiKey":" "}"#).is_err());
        assert_eq!(format!("{:?}", parse(r#"{"oauthAccessToken":"a","apiKey":"b"}"#).unwrap()), "MuseCredential(<redacted>)");
    }
}
