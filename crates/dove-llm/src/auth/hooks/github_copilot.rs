//! GitHub Copilot sign-in: the `github-copilot` login and refresh hooks.
//!
//! 1. Ask for a GitHub Enterprise domain (blank: github.com).
//! 2. GitHub's device flow: github.com uses the OpenCode OAuth app (a
//!    minimal `read:user` grant that Enterprise orgs restricting OAuth apps
//!    still allow); a private Enterprise instance has its own app registry
//!    and keeps the GitHub-owned Copilot CLI client.
//! 3. The GitHub token is the Copilot API token: no exchange, a far-future
//!    expiry, and a refresh that returns it unchanged.
//! 4. The plan's API endpoint (`api.individual|business|enterprise.
//!    githubcopilot.com`) is discovered from `copilot_internal/user`.
//! 5. Every bundled Copilot model's policy is enabled (Claude, Grok… need
//!    it before first use).
//!
//! Stored in `extra`: `enterpriseUrl`, `apiEndpoint`.

use std::time::Duration;

use anyhow::{Context as _, bail};

use super::{
    super::{
        DeviceCode, LoginOutcome, LoginPrompt, LoginUi,
        common::{self, Response},
        device::{self, LoginCancelled, Pacing, Poll},
        oauth::{OAuthCredentials, form_encode, now_ms},
    },
    Env, LoginContext,
};
use crate::{
    catalog::spec::{self, ProviderSpec},
    providers::copilot,
    types::{AuthKind, Json, ResolvedAuth},
};

pub const PROVIDER: &str = copilot::PROVIDER;
const OPENCODE_CLIENT_ID: &str = "Ov23li8tweQw6odWQebz";
const COPILOT_CLI_CLIENT_ID: &str = "Ov23ctDVkRmgkPke0Mmm";
const SCOPE: &str = "read:user";
const OAUTH_USER_AGENT: &str = "copilot-developer-action/0.0.1";
const USER_URL: &str = "https://api.github.com/copilot_internal/user";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// GitHub tokens are long-lived: ten years.
const FAR_FUTURE_MS: i64 = 315_576_000_000;
const POLICY_BATCH: usize = 5;

/// Copilot's polling: wait 1.2 intervals before each poll, 1.4 once GitHub
/// asked to slow down; `slow_down` carries the new interval.
const PACING: Pacing = Pacing { multiplier: 1.2, slow_down_multiplier: 1.4, wait_first: true, ..Pacing::RFC_8628 };

const PUBLIC_HOSTS: [&str; 3] = ["api.github.com", "github.com", "www.github.com"];

pub fn is_public_host(host: &str) -> bool {
    PUBLIC_HOSTS.contains(&host.trim().to_ascii_lowercase().as_str())
}

/// `normalizeDomain`: the host of a URL or bare domain; `None` when blank or
/// not a host.
pub fn normalize_domain(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rest = match trimmed.split_once("://") {
        Some((scheme, rest)) if !scheme.is_empty() && scheme.chars().all(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(ch)) => rest,
        Some(_) => return None,
        None => trimmed,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let host = match host_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|ch| ch.is_ascii_digit()) => host,
        _ => host_port,
    }
    .to_ascii_lowercase();
    let valid = !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '.');
    valid.then_some(host)
}

/// `normalizeGitHubCopilotEnterpriseDomain`: an Enterprise host, `None` for
/// github.com.
pub fn enterprise_domain(input: Option<&str>) -> Option<String> {
    let trimmed = input?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = normalize_domain(trimmed).unwrap_or_else(|| trimmed.to_ascii_lowercase());
    (!is_public_host(&normalized)).then_some(normalized)
}

/// `normalizeGitHubCopilotApiEndpoint`: an HTTPS URL without trailing `/`.
pub fn normalize_api_endpoint(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("https://")?;
    if rest.split(['/', '?', '#']).next().unwrap_or_default().is_empty() {
        return None;
    }
    Some(trimmed.trim_end_matches('/').to_owned())
}

/// The OAuth app for `domain`.
fn client_id(domain: &str) -> &'static str {
    if is_public_host(domain) { OPENCODE_CLIENT_ID } else { COPILOT_CLI_CLIENT_ID }
}

/// Where the login talks to (tests point it at a fake server).
#[derive(Clone, Debug)]
pub(crate) struct Endpoints {
    /// `https://{domain}` unless overridden.
    pub oauth_base: Option<String>,
    pub user_url: String,
    /// Where policy calls go instead of the discovered (or default) Copilot
    /// API host; tests only.
    pub policy_base: Option<String>,
    pub pacing: Pacing,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self { oauth_base: None, user_url: USER_URL.to_owned(), policy_base: None, pacing: PACING }
    }
}

fn oauth_headers() -> Vec<(String, String)> {
    vec![
        ("Accept".to_owned(), "application/json".to_owned()),
        ("User-Agent".to_owned(), OAUTH_USER_AGENT.to_owned()),
    ]
}

fn post_form(url: &str, params: &[(&str, &str)]) -> anyhow::Result<Json> {
    let body = form_encode(params.iter().copied());
    let response = common::send("POST", url, &oauth_headers(), Some(("application/x-www-form-urlencoded", body)), REQUEST_TIMEOUT)?;
    if !response.ok() {
        let text = match &response.body {
            Json::String(text) => text.clone(),
            other => other.to_string(),
        };
        bail!("{}: {text}", response.status);
    }
    Ok(response.body)
}

/// `discoverGitHubCopilotApiEndpoint`: best effort.
pub(crate) fn discover_api_endpoint(user_url: &str, token: &str) -> Option<String> {
    let mut headers = vec![
        ("Accept".to_owned(), "application/json".to_owned()),
        ("Authorization".to_owned(), format!("token {token}")),
    ];
    headers.extend(copilot::github_headers());
    let response: Response = common::send("GET", user_url, &headers, None, REQUEST_TIMEOUT).ok()?;
    if !response.ok() {
        return None;
    }
    normalize_api_endpoint(response.body.get("endpoints")?.get("api")?.as_str()?)
}

/// The GitHub token after the device flow at `oauth_base`.
fn device_token(oauth_base: &str, domain: &str, pacing: &Pacing, ui: &dyn LoginUi) -> anyhow::Result<String> {
    let client = client_id(domain);
    let device = post_form(&format!("{oauth_base}/login/device/code"), &[("client_id", client), ("scope", SCOPE)])
        .context("GitHub device authorization")?;
    let text = |key: &str| device.get(key).and_then(Json::as_str).map(str::to_owned);
    let number = |key: &str| device.get(key).and_then(Json::as_f64).filter(|value| value.is_finite());
    let (Some(device_code), Some(user_code), Some(verification_uri), Some(interval), Some(expires_in)) = (
        text("device_code"),
        text("user_code"),
        text("verification_uri"),
        number("interval"),
        number("expires_in"),
    ) else {
        bail!("Invalid device code response fields");
    };
    ui.device_code(&DeviceCode {
        user_code,
        verification_uri,
        verification_uri_complete: None,
        expires_in_secs: Some(expires_in.max(0.0) as u64),
    });
    ui.progress("Waiting for GitHub authorization…");
    let token_url = format!("{oauth_base}/login/oauth/access_token");
    device::poll(
        Some(pacing.unit.mul_f64(interval.max(0.0))),
        Some(pacing.unit.mul_f64(expires_in.max(0.0))),
        pacing,
        ui,
        || {
            let body = post_form(
                &token_url,
                &[
                    ("client_id", client),
                    ("device_code", &device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
            )?;
            if let Some(token) = body.get("access_token").and_then(Json::as_str) {
                return Ok(Poll::Complete(token.to_owned()));
            }
            let Some(error) = body.get("error").and_then(Json::as_str) else {
                return Ok(Poll::Pending);
            };
            Ok(match error {
                "authorization_pending" => Poll::Pending,
                "slow_down" => Poll::SlowDown {
                    interval: body
                        .get("interval")
                        .and_then(Json::as_f64)
                        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                        .map(|seconds| pacing.unit.mul_f64(seconds)),
                },
                other => {
                    let detail = body.get("error_description").and_then(Json::as_str).map(|text| format!(": {text}")).unwrap_or_default();
                    Poll::Failed(format!("Device flow failed: {other}{detail}"))
                }
            })
        },
    )
}

/// `enableGitHubCopilotModel` for each id, five at a time; returns the ids
/// whose policy call failed.
pub(crate) fn enable_models(base: &str, token: &str, ids: &[String]) -> Vec<String> {
    let mut failed = Vec::new();
    for batch in ids.chunks(POLICY_BATCH) {
        let results: Vec<(String, bool)> = std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|id| scope.spawn(move || (id.clone(), copilot::enable_policy(base, token, id))))
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        });
        failed.extend(results.into_iter().filter(|(_, ok)| !ok).map(|(id, _)| id));
    }
    failed
}

/// The catalog's Copilot model ids.
fn catalog_model_ids() -> Vec<String> {
    let mut ids: Vec<String> =
        spec::provider(PROVIDER).map(|spec| spec.models.iter().map(|model| model.id.clone()).collect()).unwrap_or_default();
    ids.sort();
    ids.dedup();
    ids
}

/// `loginGitHubCopilot` with explicit endpoints and model ids.
pub(crate) fn login_with(endpoints: &Endpoints, models: &[String], ui: &dyn LoginUi) -> anyhow::Result<OAuthCredentials> {
    let input = ui
        .prompt(&LoginPrompt {
            message: "GitHub Enterprise URL/domain (blank for github.com)".to_owned(),
            placeholder: Some("company.ghe.com".to_owned()),
            secret: false,
            allow_empty: true,
        })
        .ok_or(LoginCancelled)?;
    if ui.cancelled() {
        return Err(LoginCancelled.into());
    }
    let normalized = normalize_domain(&input);
    if !input.trim().is_empty() && normalized.is_none() {
        bail!("Invalid GitHub Enterprise URL/domain");
    }
    let enterprise = enterprise_domain(normalized.as_deref());
    let domain = match &normalized {
        Some(host) if !is_public_host(host) => host.clone(),
        _ => "github.com".to_owned(),
    };
    let oauth_base = endpoints.oauth_base.clone().unwrap_or_else(|| format!("https://{domain}"));
    ui.progress("Requesting device authorization…");
    let token = device_token(&oauth_base, &domain, &endpoints.pacing, ui)?;
    let api_endpoint = discover_api_endpoint(&endpoints.user_url, &token);

    let mut credentials = OAuthCredentials {
        access: token.clone(),
        refresh: token.clone(),
        expires: now_ms() + FAR_FUTURE_MS,
        ..OAuthCredentials::default()
    };
    if let Some(enterprise) = &enterprise {
        credentials.extra.insert("enterpriseUrl".to_owned(), Json::String(enterprise.clone()));
    }
    if let Some(endpoint) = &api_endpoint {
        credentials.extra.insert("apiEndpoint".to_owned(), Json::String(endpoint.clone()));
    }
    ui.progress("Enabling models…");
    let base = endpoints
        .policy_base
        .clone()
        .or(api_endpoint)
        .unwrap_or_else(|| copilot::base_url(enterprise.as_deref()));
    let failed = enable_models(&base, &token, models);
    if !failed.is_empty() {
        log::info!("GitHub Copilot: {} model policies weren't enabled ({})", failed.len(), failed.join(", "));
    }
    Ok(credentials)
}

/// The registered `github-copilot` login hook.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_with(&Endpoints::default(), &catalog_model_ids(), cx.ui).map(LoginOutcome::OAuth)
}

/// The GitHub token stays valid, so a refresh only renews the far-future
/// expiry.
pub(crate) fn renew(stored: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    let token = if stored.refresh.is_empty() { stored.access.clone() } else { stored.refresh.clone() };
    anyhow::ensure!(!token.is_empty(), "the GitHub Copilot login has no token; sign in again");
    Ok(OAuthCredentials { access: token.clone(), refresh: token, expires: now_ms() + FAR_FUTURE_MS, ..stored.clone() })
}

/// The registered `github-copilot` refresh hook.
pub(crate) fn refresh(_spec: &ProviderSpec, stored: &OAuthCredentials, _env: Env<'_>) -> anyhow::Result<OAuthCredentials> {
    renew(stored)
}

/// The registered request-auth hook: the GitHub token as a bearer, the
/// plan's API host (discovered at login, else the Enterprise one), and the
/// client identity requests start with (the CLI for Enterprise, else chat).
pub(crate) fn request_auth(_spec: &ProviderSpec, credentials: &OAuthCredentials, auth: &mut ResolvedAuth) -> anyhow::Result<()> {
    let text = |key: &str| credentials.extra.get(key).and_then(Json::as_str).filter(|value| !value.is_empty());
    let enterprise = enterprise_domain(text("enterpriseUrl"));
    auth.kind = AuthKind::ApiKey;
    auth.base_url = text("apiEndpoint")
        .and_then(normalize_api_endpoint)
        .or_else(|| enterprise.as_deref().map(|domain| copilot::base_url(Some(domain))));
    auth.headers.extend(copilot::api_headers(&copilot::default_integration_id(enterprise.is_some())));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use serde_json::json;

    use super::*;
    use crate::auth::{common::test_server, device::tests::TestUi};

    #[test]
    fn domains_normalize() {
        assert_eq!(normalize_domain("https://Company.GHE.com/login?x=1").as_deref(), Some("company.ghe.com"));
        assert_eq!(normalize_domain(" github.com ").as_deref(), Some("github.com"));
        assert_eq!(normalize_domain("ghe.example:8443").as_deref(), Some("ghe.example"));
        assert_eq!(normalize_domain("   "), None);
        assert_eq!(normalize_domain("not a host!"), None);
        assert_eq!(enterprise_domain(Some("api.github.com")), None);
        assert_eq!(enterprise_domain(Some("acme.ghe.com")).as_deref(), Some("acme.ghe.com"));
        assert_eq!(client_id("github.com"), OPENCODE_CLIENT_ID);
        assert_eq!(client_id("acme.ghe.com"), COPILOT_CLI_CLIENT_ID);
        assert_eq!(normalize_api_endpoint("https://api.business.githubcopilot.com/").as_deref(), Some("https://api.business.githubcopilot.com"));
        assert_eq!(normalize_api_endpoint("http://insecure.example"), None);
    }

    fn fake_github(expect_client: &'static str) -> (String, crate::auth::common::test_server::Seen) {
        let polls = Arc::new(AtomicUsize::new(0));
        let (base, seen) = test_server::serve(move |request| {
            let path = request.path.as_str();
            if path.starts_with("/login/") {
                assert_eq!(request.param("client_id").as_deref(), Some(expect_client));
                assert_eq!(request.header("user-agent"), Some(OAUTH_USER_AGENT));
            }
            match path {
                "/login/device/code" => {
                    assert_eq!(request.param("scope").as_deref(), Some("read:user"));
                    (200, json!({"device_code": "dc", "user_code": "WXYZ-1234", "verification_uri": "https://github.com/login/device", "interval": 5, "expires_in": 900}).to_string())
                }
                "/login/oauth/access_token" => match polls.fetch_add(1, Ordering::SeqCst) {
                    0 => (200, r#"{"error":"authorization_pending"}"#.into()),
                    1 => (200, r#"{"error":"slow_down","interval":10}"#.into()),
                    _ => (200, r#"{"access_token":"gho_token","token_type":"bearer","scope":"read:user"}"#.into()),
                },
                "/copilot_internal/user" => {
                    assert_eq!(request.header("authorization"), Some("token gho_token"));
                    (200, r#"{"endpoints":{"api":"https://api.business.githubcopilot.com/"}}"#.into())
                }
                p if p.starts_with("/capi/models/") => {
                    assert_eq!(request.header("authorization"), Some("Bearer gho_token"));
                    assert_eq!(request.header("openai-intent"), Some("chat-policy"));
                    assert_eq!(request.body, r#"{"state":"enabled"}"#);
                    if p.contains("denied") { (403, String::new()) } else { (200, "{}".into()) }
                }
                _ => (404, String::new()),
            }
        });
        (base, seen)
    }

    #[test]
    fn github_com_login_discovers_the_endpoint_and_enables_models() {
        let (base, seen) = fake_github(OPENCODE_CLIENT_ID);
        let ui = TestUi::default();
        ui.answers.lock().unwrap().push(Some(String::new()));
        let endpoints = Endpoints {
            oauth_base: Some(base.clone()),
            user_url: format!("{base}/copilot_internal/user"),
            policy_base: Some(format!("{base}/capi")),
            pacing: PACING.fast(),
        };
        let models = vec!["claude-sonnet-5".to_owned(), "gpt-5.5".to_owned()];
        let credentials = login_with(&endpoints, &models, &ui).unwrap();
        assert_eq!((credentials.access.as_str(), credentials.refresh.as_str()), ("gho_token", "gho_token"));
        assert!(credentials.expires > now_ms() + 9 * 365 * 24 * 3_600_000);
        assert_eq!(credentials.extra["apiEndpoint"], "https://api.business.githubcopilot.com");
        assert!(!credentials.extra.contains_key("enterpriseUrl"));
        let code = ui.codes.lock().unwrap()[0].clone();
        assert_eq!((code.user_code.as_str(), code.verification_uri.as_str()), ("WXYZ-1234", "https://github.com/login/device"));
        assert_eq!(ui.prompts.lock().unwrap()[0].placeholder.as_deref(), Some("company.ghe.com"));
        let paths: Vec<String> = seen.lock().unwrap().iter().map(|request| request.path.clone()).collect();
        assert!(paths.contains(&"/capi/models/claude-sonnet-5/policy".to_owned()), "{paths:?}");
        assert!(paths.contains(&"/capi/models/gpt-5.5/policy".to_owned()), "{paths:?}");
        let refreshed = renew(&credentials).unwrap();
        assert_eq!(refreshed.access, "gho_token");
        assert_eq!(refreshed.extra["apiEndpoint"], credentials.extra["apiEndpoint"]);
    }

    #[test]
    fn enterprise_login_uses_the_copilot_cli_client_and_records_the_domain() {
        let (base, _) = fake_github(COPILOT_CLI_CLIENT_ID);
        let ui = TestUi::default();
        ui.answers.lock().unwrap().push(Some("https://acme.ghe.com/".to_owned()));
        let endpoints =
            Endpoints { oauth_base: Some(base.clone()), user_url: format!("{base}/nowhere"), policy_base: Some(format!("{base}/capi")), pacing: PACING.fast() };
        let credentials = login_with(&endpoints, &["denied-model".to_owned()], &ui).unwrap();
        assert_eq!(credentials.extra["enterpriseUrl"], "acme.ghe.com");
        assert!(!credentials.extra.contains_key("apiEndpoint"));
    }

    #[test]
    fn cancelled_prompt_and_bad_domain_stop_the_login() {
        let ui = TestUi::default();
        ui.answers.lock().unwrap().push(None);
        let err = login_with(&Endpoints::default(), &[], &ui).unwrap_err();
        assert!(err.is::<LoginCancelled>());
        let ui = TestUi::default();
        ui.answers.lock().unwrap().push(Some("bad host!".into()));
        assert!(login_with(&Endpoints::default(), &[], &ui).unwrap_err().to_string().contains("Invalid GitHub Enterprise"));
    }

    #[test]
    fn device_errors_fail_the_login() {
        let (base, _) = test_server::serve(|request| match request.path.as_str() {
            "/login/device/code" => (200, json!({"device_code": "dc", "user_code": "u", "verification_uri": "https://v", "interval": 5, "expires_in": 900}).to_string()),
            _ => (200, r#"{"error":"access_denied","error_description":"The user denied"}"#.into()),
        });
        let ui = TestUi::default();
        ui.answers.lock().unwrap().push(Some(String::new()));
        let endpoints = Endpoints { oauth_base: Some(base.clone()), user_url: base.clone(), policy_base: None, pacing: PACING.fast() };
        let err = login_with(&endpoints, &[], &ui).unwrap_err();
        assert_eq!(err.to_string(), "Device flow failed: access_denied: The user denied");
    }
}
