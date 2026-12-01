//! Snowflake Cortex: the `snowflake` login and refresh hooks and the account
//! URL requests go to.
//!
//! The login asks for the account (identifier, account URL or Snowsight
//! link), then runs Snowflake OAuth for local applications: the built-in
//! `LOCAL_APPLICATION` client, PKCE, a `127.0.0.1:54551/` loopback, and the
//! paste prompt for browsers that can't reach it. The account URL rides along
//! as `enterpriseUrl`; catalog rows point at `https://snowflake-account.invalid`
//! until [`prepare`] substitutes it.

use std::time::Duration;

use anyhow::{Context as _, bail};

use super::{
    Env, LoginContext, Prepared,
    support::{Http, ask},
};
use crate::{
    auth::{
        LoginOutcome, LoginPrompt, LoginUi,
        oauth::{CallbackSpec, OAuthCredentials, Pkce, StateMode, form_encode, now_ms, run_callback_flow},
    },
    catalog::spec::ProviderSpec,
    types::Json,
};

const CLIENT_ID: &str = "LOCAL_APPLICATION";
/// The rule's `callback-port`.
const CALLBACK_PORT: u16 = 54551;
/// Catalog rows carry this origin until a request names the account. `.invalid`
/// (RFC 6761) never resolves, so an unrewritten request fails locally.
pub const ACCOUNT_PLACEHOLDER: &str = "https://snowflake-account.invalid";
const INVALID_ACCOUNT: &str = "Paste your Snowflake account identifier (orgname-accountname) or account URL";
const INVALID_CREDENTIAL: &str = "Invalid Snowflake credential; sign in to Snowflake again";

fn is_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
}

/// AWS region ids (`us-east-1`, `us-gov-west-1`): legacy Snowsight links.
fn is_legacy_region(segment: &str) -> bool {
    let parts: Vec<&str> = segment.split('-').collect();
    let alpha = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_lowercase());
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    match parts.as_slice() {
        [geo, area, number] => geo.len() == 2 && alpha(geo) && alpha(area) && digits(number),
        [geo, "gov", area, number] => geo.len() == 2 && alpha(geo) && alpha(area) && digits(number),
        _ => false,
    }
}

/// The account URL, `https://<account>.snowflakecomputing.com`, from an
/// identifier, account URL or Snowsight link; never another host.
pub fn normalize_account_url(input: &str) -> anyhow::Result<String> {
    let value = input.trim();
    if value.is_empty() {
        bail!("Snowflake account is required: sign in to Snowflake or set SNOWFLAKE_ACCOUNT");
    }
    let scheme = value.split_once("://").map(|(scheme, _)| scheme).filter(|scheme| {
        scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    });
    if scheme.is_some_and(|scheme| !scheme.eq_ignore_ascii_case("https")) {
        bail!("Snowflake account URL must use https");
    }
    if value.contains('\\') {
        bail!(INVALID_ACCOUNT);
    }
    let strip_port = |host: String| host.strip_suffix(":443").map(str::to_owned).unwrap_or(host);
    let mut host = if scheme.is_some() {
        let rest = &value[value.find("://").unwrap_or(0) + 3..];
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.is_empty() {
            bail!(INVALID_ACCOUNT);
        }
        let host = strip_port(authority.to_ascii_lowercase().replace('_', "-"));
        if host == "app.snowflake.com" {
            let path = tail.split(['?', '#']).next().unwrap_or("");
            let mut segments = path.split('/').skip(1);
            let org = segments.next().unwrap_or("").to_ascii_lowercase().replace('_', "-");
            let account = segments.next().unwrap_or("").to_ascii_lowercase().replace('_', "-");
            if !is_dns_label(&org) || !is_dns_label(&account) {
                bail!(INVALID_ACCOUNT);
            }
            if is_legacy_region(&org) {
                bail!(
                    "Legacy Snowsight links don't identify the account host; paste your account identifier (orgname-accountname) or account URL"
                );
            }
            format!("{org}-{account}.snowflakecomputing.com")
        } else {
            host
        }
    } else {
        if value.contains(['/', '?', '#']) {
            bail!(INVALID_ACCOUNT);
        }
        let host = strip_port(value.to_ascii_lowercase().replace('_', "-"));
        if host.ends_with(".snowflakecomputing.com") || host.ends_with(".snowflakecomputing.cn") {
            host
        } else {
            format!("{host}.snowflakecomputing.com")
        }
    };
    if host.ends_with(".snowflakecomputing.cn") {
        bail!("Snowflake Cortex REST API is not available in China-region accounts (.snowflakecomputing.cn)");
    }
    const SUFFIX: &str = ".snowflakecomputing.com";
    if !host.ends_with(SUFFIX) || host.len() == SUFFIX.len() || !host.split('.').all(is_dns_label) {
        bail!(INVALID_ACCOUNT);
    }
    host.insert_str(0, "https://");
    Ok(host)
}

/// A token response: Snowflake insists on a positive `expires_in`.
fn parse_tokens(status: u16, body: Option<Json>, operation: &str) -> anyhow::Result<(String, Option<String>, i64)> {
    if !(200..300).contains(&status) {
        bail!("Snowflake token {operation} failed ({status})");
    }
    let body = body.context("Snowflake returned an invalid token response")?;
    let access = body.get("access_token").and_then(Json::as_str).map(str::trim).filter(|token| !token.is_empty());
    let seconds = body.get("expires_in").and_then(Json::as_f64).filter(|seconds| seconds.is_finite() && *seconds > 0.0);
    let refresh = match body.get("refresh_token") {
        None => Ok(None),
        Some(Json::String(token)) if !token.trim().is_empty() => Ok(Some(token.clone())),
        Some(_) => Err(()),
    };
    match (access, seconds, refresh) {
        (Some(_), Some(seconds), Ok(refresh)) => {
            let access = body["access_token"].as_str().unwrap_or_default().to_owned();
            Ok((access, refresh, now_ms() + (seconds * 1000.0) as i64))
        }
        _ => bail!("Snowflake returned an invalid token response"),
    }
}

fn token_request(account_url: &str, params: &[(&str, &str)]) -> anyhow::Result<(u16, Option<Json>)> {
    let response = Http::new(Duration::from_secs(30)).post(
        &format!("{account_url}/oauth/token-request"),
        &[("Accept", "application/json")],
        "application/x-www-form-urlencoded",
        form_encode(params.iter().copied()).into_bytes(),
    )?;
    Ok((response.status, response.json()))
}

/// `login "custom" hook="snowflake"`.
pub(crate) fn login(cx: &LoginContext<'_>) -> anyhow::Result<LoginOutcome> {
    login_on(cx.ui, cx.provider.callback_port.unwrap_or(CALLBACK_PORT), normalize_account_url)
}

/// The login with the callback port and account resolution injectable
/// (tests point the account at a local server).
pub(crate) fn login_on(
    ui: &dyn LoginUi,
    port: u16,
    account: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<LoginOutcome> {
    let answer = ask(ui, LoginPrompt::new("Enter your Snowflake account identifier or URL").placeholder("myorg-myaccount"))?;
    let account_url = account(&answer)?;
    let pkce = Pkce::new();
    // Some local-app integrations reject callback subpaths.
    let callback = CallbackSpec { hostname: "127.0.0.1".to_owned(), ..CallbackSpec::loopback(port, "/") };
    let credentials = run_callback_flow(
        &callback,
        StateMode::Hex,
        ui,
        |state, redirect_uri| {
            let query = form_encode([
                ("client_id", CLIENT_ID),
                ("response_type", "code"),
                ("redirect_uri", redirect_uri),
                ("scope", "refresh_token"),
                ("state", state),
                ("code_challenge", pkce.challenge.as_str()),
                ("code_challenge_method", "S256"),
            ]);
            let instructions = "Sign in to Snowflake in your browser and approve access for dove. If the browser can't reach this machine, paste the final redirect URL or the code here.";
            Ok((format!("{account_url}/oauth/authorize?{query}"), instructions.to_owned()))
        },
        |code, _state, redirect_uri| {
            let (status, body) = token_request(
                &account_url,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", redirect_uri),
                    ("code_verifier", pkce.verifier.as_str()),
                    ("client_id", CLIENT_ID),
                ],
            )?;
            let (access, refresh, expires) = parse_tokens(status, body, "exchange")?;
            let mut credentials =
                OAuthCredentials { access, refresh: refresh.unwrap_or_default(), expires, ..OAuthCredentials::default() };
            credentials.extra.insert("enterpriseUrl".to_owned(), Json::String(account_url.clone()));
            Ok(credentials)
        },
    )?;
    Ok(LoginOutcome::OAuth(credentials))
}

fn enterprise_url(credentials: &OAuthCredentials) -> Option<&str> {
    credentials.extra.get("enterpriseUrl").and_then(Json::as_str)
}

/// `refresh hook="snowflake"`.
pub(crate) fn refresh(_provider: &ProviderSpec, credentials: &OAuthCredentials, _env: Env<'_>) -> anyhow::Result<OAuthCredentials> {
    refresh_with(credentials, normalize_account_url)
}

pub(crate) fn refresh_with(
    credentials: &OAuthCredentials,
    account: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<OAuthCredentials> {
    if credentials.refresh.trim().is_empty() {
        // Without a refresh token the shared skew would discard a token that
        // still works.
        if now_ms() < credentials.expires {
            return Ok(credentials.clone());
        }
        bail!("Snowflake did not issue a refresh token; sign in to Snowflake again or use SNOWFLAKE_ACCOUNT and SNOWFLAKE_PAT");
    }
    let account_url = account(enterprise_url(credentials).unwrap_or_default())
        .map_err(|_| anyhow::anyhow!("Invalid Snowflake account; sign in to Snowflake again"))?;
    let (status, body) = token_request(
        &account_url,
        &[("grant_type", "refresh_token"), ("refresh_token", credentials.refresh.as_str()), ("client_id", CLIENT_ID)],
    )?;
    let (access, refresh, expires) = parse_tokens(status, body, "refresh")?;
    let mut refreshed = credentials.clone();
    refreshed.access = access;
    refreshed.expires = expires;
    if let Some(refresh) = refresh {
        refreshed.refresh = refresh;
    }
    Ok(refreshed)
}

/// A stored key: a bare PAT, or the login's `{"token", "enterpriseUrl"}`.
/// Malformed JSON never becomes a bearer.
fn parse_credential(value: &str) -> anyhow::Result<Option<(String, Option<String>)>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if !trimmed.starts_with('{') {
        return Ok(Some((trimmed.to_owned(), None)));
    }
    let parsed: Json = serde_json::from_str(trimmed).map_err(|_| anyhow::anyhow!(INVALID_CREDENTIAL))?;
    let token = parsed.get("token").and_then(Json::as_str).map(str::trim).filter(|token| !token.is_empty());
    let account = parsed.get("enterpriseUrl").and_then(Json::as_str).map(str::trim).filter(|url| !url.is_empty());
    let (Some(token), Some(account)) = (token, account) else { bail!(INVALID_CREDENTIAL) };
    let account = normalize_account_url(account)
        .map_err(|err| anyhow::anyhow!("Invalid Snowflake credential account: {err}; sign in to Snowflake again"))?;
    Ok(Some((token.to_owned(), Some(account))))
}

/// The `PREPARE` hook: the account the credential (or `SNOWFLAKE_ACCOUNT`)
/// names replaces the placeholder origin; an OAuth credential must match a
/// concrete endpoint's origin.
/// `token` is a PAT, a login's structured key, or empty (then
/// `SNOWFLAKE_PAT`); none at all leaves the request alone.
pub(crate) fn prepare(_api: &str, base_url: &str, token: &str, env: Env<'_>) -> anyhow::Result<Option<Prepared>> {
    let raw = if token.trim().is_empty() { env("SNOWFLAKE_PAT").unwrap_or_default() } else { token.to_owned() };
    let Some((token, account)) = parse_credential(&raw)? else { return Ok(None) };
    let base_url = if let Some(rest) = base_url.strip_prefix(ACCOUNT_PLACEHOLDER).filter(|rest| rest.is_empty() || rest.starts_with('/')) {
        let account = match account {
            Some(account) => account,
            None => normalize_account_url(&env("SNOWFLAKE_ACCOUNT").unwrap_or_default())?,
        };
        format!("{account}{rest}")
    } else {
        if let Some(account) = account {
            let origin_end = base_url.find("://").map_or(0, |at| at + 3);
            let origin_end = base_url[origin_end..].find('/').map_or(base_url.len(), |at| origin_end + at);
            if !base_url[..origin_end].eq_ignore_ascii_case(&account) {
                bail!("Snowflake OAuth account does not match the model endpoint");
            }
        }
        base_url.to_owned()
    };
    Ok(Some(Prepared { base_url, token, headers: Vec::new(), no_auth: false }))
}

#[cfg(test)]
mod tests {
    use crate::auth::hooks::structured_api_key;

    use serde_json::json;

    use super::{super::support::test_support::*, *};

    #[test]
    fn account_urls_normalize_or_refuse() {
        let ok = |input: &str| normalize_account_url(input).unwrap();
        assert_eq!(ok("MyOrg-MyAccount"), "https://myorg-myaccount.snowflakecomputing.com");
        assert_eq!(ok("my_org-acct.snowflakecomputing.com:443"), "https://my-org-acct.snowflakecomputing.com");
        assert_eq!(ok("https://xy12345.us-east-1.snowflakecomputing.com/"), "https://xy12345.us-east-1.snowflakecomputing.com");
        assert_eq!(ok("https://app.snowflake.com/myorg/my_acct/worksheets"), "https://myorg-my-acct.snowflakecomputing.com");
        for bad in [
            "",
            "http://acct.snowflakecomputing.com",
            "https://evil.example.com",
            "acct/path",
            "acct.snowflakecomputing.cn",
            "https://app.snowflake.com/us-east-1/xy12345",
            "a\\b",
        ] {
            assert!(normalize_account_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn login_runs_pkce_on_the_account_and_refreshes() {
        let (base, seen) = serve(|request| {
            assert_eq!(request.path, "/oauth/token-request");
            match request.form("grant_type").as_deref() {
                Some("authorization_code") => {
                    assert_eq!(request.form("client_id").as_deref(), Some("LOCAL_APPLICATION"));
                    assert_eq!(request.form("code").as_deref(), Some("the-code"));
                    assert!(request.form("code_verifier").is_some_and(|verifier| verifier.len() == 128));
                    Reply::json(200, json!({"access_token": "sf-access", "refresh_token": "sf-refresh", "expires_in": 600}))
                }
                Some("refresh_token") => {
                    assert_eq!(request.form("refresh_token").as_deref(), Some("sf-refresh"));
                    Reply::json(200, json!({"access_token": "sf-access-2", "expires_in": 600}))
                }
                other => panic!("unexpected grant {other:?}"),
            }
        });
        // The browser: follow the authorize URL to the loopback callback.
        let mut ui = ScriptUi::new(&["myorg-acct"]);
        ui.paste_waits = true;
        ui.on_open = Some(Box::new(|url: &str| {
            let query = crate::auth::oauth::parse_query(url.split_once('?').unwrap().1);
            let get = |key: &str| query.iter().find(|(name, _)| name == key).unwrap().1.clone();
            assert_eq!(get("scope"), "refresh_token");
            assert_eq!(get("code_challenge_method"), "S256");
            let redirect = get("redirect_uri");
            assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with('/'), "{redirect}");
            let state = get("state");
            std::thread::spawn(move || {
                let _ = ureq::get(&format!("{redirect}?code=the-code&state={state}")).call();
            });
        }));
        let base_for_account = base.clone();
        let outcome = login_on(&ui, 0, move |answer| {
            assert_eq!(answer, "myorg-acct");
            Ok(base_for_account)
        })
        .unwrap();
        let LoginOutcome::OAuth(credentials) = outcome else { panic!("an OAuth login") };
        assert_eq!((credentials.access.as_str(), credentials.refresh.as_str()), ("sf-access", "sf-refresh"));
        assert_eq!(enterprise_url(&credentials), Some(base.as_str()));

        assert_eq!(seen.lock().unwrap().len(), 1);
        let refreshed = refresh_with(&credentials, |stored| Ok(stored.to_owned())).unwrap();
        assert_eq!((refreshed.access.as_str(), refreshed.refresh.as_str()), ("sf-access-2", "sf-refresh"));
        assert_eq!(seen.lock().unwrap().len(), 2);

        // No refresh token: keep a live token, refuse a dead one.
        let live = OAuthCredentials { access: "a".into(), expires: now_ms() + 60_000, ..Default::default() };
        assert_eq!(refresh_with(&live, |_| unreachable!()).unwrap().access, "a");
        let dead = OAuthCredentials { access: "a".into(), expires: now_ms() - 1, ..Default::default() };
        assert!(refresh_with(&dead, |_| unreachable!()).is_err());
    }

    #[test]
    fn token_responses_must_be_complete() {
        assert!(parse_tokens(200, Some(json!({"access_token": "a", "expires_in": 0})), "exchange").is_err());
        assert!(parse_tokens(200, Some(json!({"access_token": "a", "expires_in": 5, "refresh_token": 1})), "exchange").is_err());
        assert!(parse_tokens(400, Some(json!({"error": "invalid_grant"})), "exchange").is_err());
        assert!(parse_tokens(200, Some(json!({"access_token": "a", "expires_in": 5})), "exchange").is_ok());
    }

    #[test]
    fn requests_go_to_the_credentials_account() {
        let env = |name: &str| (name == "SNOWFLAKE_ACCOUNT").then(|| "envorg-acct".to_owned());
        let placeholder = format!("{ACCOUNT_PLACEHOLDER}/api/v2/cortex/v1");
        let oauth = OAuthCredentials {
            access: "tok".into(),
            extra: [("enterpriseUrl".to_owned(), json!("https://org-a.snowflakecomputing.com"))].into_iter().collect(),
            ..Default::default()
        };
        let prepare = |base: &str, token: &str| prepare("anthropic-messages", base, token, &env);
        let prepared = prepare(&placeholder, &structured_api_key(&oauth)).unwrap().unwrap();
        assert_eq!(prepared.base_url, "https://org-a.snowflakecomputing.com/api/v2/cortex/v1");
        assert_eq!(prepared.token, "tok");
        // A PAT takes its account from SNOWFLAKE_ACCOUNT.
        let prepared = prepare(&placeholder, "pat-123").unwrap().unwrap();
        assert_eq!(prepared.base_url, "https://envorg-acct.snowflakecomputing.com/api/v2/cortex/v1");
        // An OAuth credential never goes to another account's endpoint.
        assert!(prepare("https://other.snowflakecomputing.com/api", &structured_api_key(&oauth)).is_err());
        assert!(prepare(&placeholder, "{not json").is_err());
        assert!(prepare(&placeholder, "").unwrap().is_none());
    }
}
