//! GitLab Duo: the `gitlab-duo-clear-cache` after-exchange hook and the
//! direct-access exchange requests go through.
//!
//! Both GitLab logins (`gitlab-duo`, GitLab's own client on a 8080 loopback;
//! `gitlab-duo-agent`, GitLab's VS Code client whose `vscode://` redirect is
//! pasted back) are plain oauth-code rules. A GitLab token doesn't reach the
//! models itself: each request first trades it at
//! `/api/v4/ai/third_party_agents/direct_access` for a short-lived AI
//! Gateway token plus headers (cached 25 minutes), then goes to
//! `cloud.gitlab.com`'s Anthropic or OpenAI proxy. A token refresh drops the
//! cache so the next request trades the new token.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context as _, bail};

use super::{
    Env, Prepared,
    support::{Http, REQUEST_TIMEOUT},
};
use crate::{
    auth::oauth::{OAuthCredentials, Phase},
    types::Json,
};

const GITLAB_COM_URL: &str = "https://gitlab.com";
const DIRECT_ACCESS_TTL: Duration = Duration::from_secs(25 * 60);

/// An AI Gateway token and the headers that go with it.
#[derive(Clone)]
pub struct DirectAccess {
    pub token: String,
    pub headers: Vec<(String, String)>,
    expires: Instant,
}

static CACHE: LazyLock<Mutex<HashMap<String, DirectAccess>>> = LazyLock::new(Mutex::default);

/// `after-exchange` / `after-refresh hook="gitlab-duo-clear-cache"`.
pub(crate) fn clear_cache(
    _credentials: &mut OAuthCredentials,
    _raw: &Json,
    _phase: Phase,
    _stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    CACHE.lock().unwrap_or_else(|poison| poison.into_inner()).clear();
    Ok(())
}

/// The direct-access grant for `gitlab_token`, cached.
pub fn direct_access(gitlab_token: &str) -> anyhow::Result<DirectAccess> {
    direct_access_at(GITLAB_COM_URL, gitlab_token)
}

fn direct_access_at(gitlab: &str, gitlab_token: &str) -> anyhow::Result<DirectAccess> {
    if let Some(cached) = CACHE.lock().unwrap_or_else(|poison| poison.into_inner()).get(gitlab_token)
        && cached.expires > Instant::now()
    {
        return Ok(cached.clone());
    }
    let bearer = format!("Bearer {gitlab_token}");
    let body = serde_json::json!({ "feature_flags": { "DuoAgentPlatformNext": true } });
    let response = Http::new(REQUEST_TIMEOUT).post_json(
        &format!("{gitlab}/api/v4/ai/third_party_agents/direct_access"),
        &[("Authorization", &bearer)],
        &body,
    )?;
    if response.status == 403 {
        bail!("GitLab Duo access denied. Ensure Duo is enabled for this account. {}", response.text());
    }
    if !response.ok() {
        bail!("Failed to get GitLab Duo direct access token: {} {}", response.status, response.text());
    }
    let payload = response.json().context("GitLab Duo direct access response isn't JSON")?;
    let token = payload.get("token").and_then(Json::as_str).context("GitLab Duo direct access response missing token")?;
    let headers = payload
        .get("headers")
        .and_then(Json::as_object)
        .context("GitLab Duo direct access response missing headers")?
        .iter()
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    let access = DirectAccess { token: token.to_owned(), headers, expires: Instant::now() + DIRECT_ACCESS_TTL };
    CACHE.lock().unwrap_or_else(|poison| poison.into_inner()).insert(gitlab_token.to_owned(), access.clone());
    Ok(access)
}

/// A request with a GitLab token (`PREPARE` hook): the catalog's proxy URL
/// (Anthropic or OpenAI, per model), the gateway token as the bearer, and
/// its headers. No token: untouched.
pub(crate) fn prepare(_api: &str, base_url: &str, gitlab_token: &str, _env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    if gitlab_token.trim().is_empty() {
        return Ok(None);
    }
    let access = direct_access(gitlab_token)?;
    Ok(Some(Prepared { base_url: base_url.to_owned(), token: access.token, headers: access.headers, no_auth: false }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::support::test_support::*, *};

    #[test]
    fn direct_access_is_cached_until_a_refresh_clears_it() {
        let (base, seen) = serve(|request| {
            assert_eq!(request.path, "/api/v4/ai/third_party_agents/direct_access");
            assert_eq!(request.json()["feature_flags"]["DuoAgentPlatformNext"], true);
            match request.header("authorization") {
                Some("Bearer denied") => Reply::json(403, json!({"message": "no duo"})),
                _ => Reply::json(200, json!({"token": "gw-token", "headers": {"x-gitlab-instance-id": "abc"}})),
            }
        });
        let access = direct_access_at(&base, "glpat-1").unwrap();
        assert_eq!(access.token, "gw-token");
        assert_eq!(access.headers, [("x-gitlab-instance-id".to_owned(), "abc".to_owned())]);
        direct_access_at(&base, "glpat-1").unwrap();
        assert_eq!(seen.lock().unwrap().len(), 1);
        clear_cache(&mut OAuthCredentials::default(), &Json::Null, Phase::Refresh, None).unwrap();
        direct_access_at(&base, "glpat-1").unwrap();
        assert_eq!(seen.lock().unwrap().len(), 2);
        let Err(err) = direct_access_at(&base, "denied") else { panic!("a 403 is an error") };
        assert!(err.to_string().starts_with("GitLab Duo access denied"), "{err}");
    }
}
