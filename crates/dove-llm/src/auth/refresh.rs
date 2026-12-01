//! The `refresh { token … }` engine: the refresh-token grant a catalog rule
//! declares.
//!
//! The grant presents the provider's login client (client id and secret,
//! redirect URI, `{base}` / `{auth}` from its oauth-code or device-code
//! rule); an unrotated refresh token is kept; userinfo and `afterRefresh`
//! run; identity the response omits is merged from the stored login. A
//! token endpoint that refuses answers a [`super::oauth::TokenError`], which
//! the store turns into a disabled login on 400/401/403.

use super::{
    common::{self, HookSet, Registry, RequestKind},
    engine::RefreshEngine,
    hooks::Env,
    oauth::{OAuthCredentials, Phase},
};
use crate::{
    catalog::spec::{Login, ProviderSpec, RequestRefresh},
    types::Json,
};

/// The login client a refresh grant presents.
#[derive(Clone, Debug, Default)]
pub(crate) struct Client {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub redirect_uri: Option<String>,
    /// `{base}`.
    pub base: Option<String>,
    /// `{auth}`.
    pub auth: Option<String>,
}

/// The client of `provider`'s first oauth-code or device-code login.
pub(crate) fn client_for(provider: &ProviderSpec, hooks: &dyn HookSet) -> anyhow::Result<Client> {
    let trimmed = |value: String| value.trim_end_matches('/').to_owned();
    for login in &provider.auth {
        match login {
            Login::OauthCode(rule) => {
                let callback = &rule.callback;
                let redirect_uri = match &callback.redirect_uri {
                    Some(value) => hooks.resolve(value)?,
                    None => {
                        let host = if callback.hostname.is_empty() { "localhost" } else { &callback.hostname };
                        format!("http://{host}:{}{}", callback.port, callback.path)
                    }
                };
                return Ok(Client {
                    client_id: rule.client_id.as_ref().map(|value| hooks.resolve(value)).transpose()?,
                    client_secret: rule.client_secret.as_ref().map(|value| hooks.resolve(value)).transpose()?,
                    redirect_uri: Some(redirect_uri),
                    base: rule.base_url.as_ref().map(|value| hooks.resolve(value).map(trimmed)).transpose()?,
                    auth: rule.auth_url.as_ref().map(|value| hooks.resolve(value).map(trimmed)).transpose()?,
                });
            }
            Login::DeviceCode(rule) => {
                return Ok(Client {
                    client_id: Some(hooks.resolve(&rule.client_id)?),
                    base: rule.base_url.as_ref().map(|value| hooks.resolve(value)).transpose()?,
                    ..Client::default()
                });
            }
            Login::ApiKey(_) | Login::Custom { .. } => {}
        }
    }
    Ok(Client::default())
}

fn present(stored: &OAuthCredentials, field: &str) -> bool {
    let set = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.is_empty());
    match field {
        "access" => !stored.access.is_empty(),
        "refresh" => !stored.refresh.is_empty(),
        "email" => set(&stored.email),
        "accountId" => set(&stored.account_id),
        "orgId" => set(&stored.org_id),
        "orgName" => set(&stored.org_name),
        "projectId" => set(&stored.project_id),
        other => stored.extra.get(other).is_some_and(|value| !value.is_null() && value.as_str() != Some("")),
    }
}

/// A request refresh: the rule's grant against the login client.
pub(crate) fn refresh_request(
    rule: &RequestRefresh,
    provider: &str,
    client: &Client,
    stored: &OAuthCredentials,
    hooks: &dyn HookSet,
) -> anyhow::Result<OAuthCredentials> {
    for field in &rule.require {
        anyhow::ensure!(present(stored, field), "{provider} credentials are missing {field}; sign in again");
    }
    anyhow::ensure!(!stored.refresh.is_empty(), "the {provider} login has no refresh token; sign in again");
    let headers = hooks.headers_of(rule.headers_hook.as_deref())?;
    let url = hooks.resolve(&rule.token.url)?;
    let organization = stored.extra.get("activeOrganizationId").and_then(Json::as_str);
    let vars = [
        ("refresh_token", Some(stored.refresh.as_str())),
        ("client_id", client.client_id.as_deref()),
        ("client_secret", client.client_secret.as_deref()),
        ("redirect_uri", client.redirect_uri.as_deref()),
        ("base", client.base.as_deref()),
        ("auth", client.auth.as_deref()),
        // Claude's refresh User-Agent.
        ("claude_code_sdk_version", Some(super::anthropic::CLAUDE_CODE_SDK_VERSION)),
    ];
    let standard = [
        ("grant_type", Some("refresh_token")),
        ("client_id", client.client_id.as_deref()),
        ("client_secret", client.client_secret.as_deref()),
        ("refresh_token", Some(stored.refresh.as_str())),
        ("organization_id", organization),
    ];
    let response = common::post_request(provider, &url, &rule.token, &standard, &vars, &headers, RequestKind::Refresh)?;
    let refreshed = common::map_credentials(&rule.credential, &response.body, provider, Some(stored))?;
    let refreshed = common::apply_userinfo(rule.userinfo.as_ref(), refreshed, &headers);
    let refreshed = hooks.after_opt(rule.after_refresh.as_deref(), refreshed, &response.body, Phase::Refresh, Some(stored))?;
    Ok(common::merge_identity(refreshed, stored))
}

/// The registered `request` refresh engine.
pub(crate) struct RequestRefreshEngine;

impl RefreshEngine for RequestRefreshEngine {
    fn refresh(
        &self,
        provider: &ProviderSpec,
        rule: &RequestRefresh,
        stored: &OAuthCredentials,
        env: Env<'_>,
    ) -> anyhow::Result<OAuthCredentials> {
        let hooks = Registry { env };
        let client = client_for(provider, &hooks)?;
        refresh_request(rule, &provider.id, &client, stored, &hooks)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::auth::{common::test_server, device::tests::FakeHooks, oauth::TokenError};

    fn rule(base: &str) -> RequestRefresh {
        serde_json::from_value(json!({
            "require": ["accountId"],
            "token": {"url": {"value": format!("{base}/token")}, "params": {"extra": "{base}"}},
            "credential": {"access": {"path": "access_token"}, "refresh": {"path": "refresh_token"},
                "expires": {"mode": "seconds", "path": "expires_in", "skewMs": 1000}},
            "afterRefresh": "after",
            "headersHook": "fp"
        }))
        .unwrap()
    }

    #[test]
    fn refresh_grant_keeps_unrotated_tokens_and_identity() {
        let (base, seen) = test_server::serve(|_| (200, r#"{"access_token":"a2","expires_in":60}"#.into()));
        let mut stored = OAuthCredentials {
            access: "a1".into(),
            refresh: "r1".into(),
            account_id: Some("acct".into()),
            email: Some("e@x.y".into()),
            ..Default::default()
        };
        stored.extra.insert("activeOrganizationId".into(), json!("org_w"));
        let client = Client { client_id: Some("cid".into()), base: Some("https://b".into()), ..Client::default() };
        let fresh = refresh_request(&rule(&base), "demo", &client, &stored, &FakeHooks).unwrap();
        assert_eq!((fresh.access.as_str(), fresh.refresh.as_str()), ("a2", "r1"));
        assert_eq!((fresh.account_id.as_deref(), fresh.email.as_deref()), (Some("acct"), Some("e@x.y")));
        assert_eq!(fresh.extra["hook"], "after");
        assert_eq!(fresh.extra["phase"], "Refresh");
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request.param("grant_type").as_deref(), Some("refresh_token"));
        assert_eq!(request.param("refresh_token").as_deref(), Some("r1"));
        assert_eq!(request.param("client_id").as_deref(), Some("cid"));
        assert_eq!(request.param("organization_id").as_deref(), Some("org_w"));
        assert_eq!(request.param("extra").as_deref(), Some("https://b"));
        assert_eq!(request.header("x-hook"), Some("fp"));
    }

    #[test]
    fn refused_and_incomplete_refreshes_fail() {
        let (base, _) = test_server::serve(|_| (401, r#"{"error":"invalid_grant"}"#.into()));
        let stored = OAuthCredentials { refresh: "r".into(), account_id: Some("a".into()), ..Default::default() };
        let err = refresh_request(&rule(&base), "demo", &Client::default(), &stored, &FakeHooks).unwrap_err();
        assert_eq!(err.downcast_ref::<TokenError>().unwrap().status, 401);
        let missing = OAuthCredentials { refresh: "r".into(), ..Default::default() };
        let err = refresh_request(&rule(&base), "demo", &Client::default(), &missing, &FakeHooks).unwrap_err();
        assert!(err.to_string().contains("missing accountId"), "{err}");
    }

    #[test]
    fn clients_come_from_the_catalog_login() {
        let hooks = FakeHooks;
        let kimi = crate::catalog::spec::provider("kimi-code").unwrap();
        let client = client_for(kimi, &hooks).unwrap();
        assert_eq!(client.client_id.as_deref(), Some("17e5f671-d194-4dfb-9706-5516cb48c098"));
        assert_eq!(client.base.as_deref(), Some("https://auth.kimi.com"));
        let factory = crate::catalog::spec::provider("factory-droid").unwrap();
        assert_eq!(client_for(factory, &hooks).unwrap().client_id.as_deref(), Some("client_01HNM792M5G5G1A2THWPXKFMXB"));
    }
}
