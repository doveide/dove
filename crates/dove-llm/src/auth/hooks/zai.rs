//! Z.AI GLM Coding Plan sign-in, the `zai-mint-key` after-exchange hook.
//!
//! The `zai-coding-plan` rule runs ZCode's desktop sign-in: an
//! authorization-code flow without PKCE against chat.z.ai whose redirect is
//! ZCode's `zcode://zai-auth/callback` (Z.AI rejects loopback redirects),
//! then a JSON exchange at `zcode.z.ai` for a short-lived OAuth token. This
//! hook turns that token into the durable `id.secret` API key ZCode uses:
//! business login → default organization and project → find or create the
//! key named `dove` → copy its secret. The key replaces `access`, so requests
//! to the `zai` provider send it as is (`store-as "zai"`).

use anyhow::{Context as _, bail};

use super::support::{Http, HttpResponse, REQUEST_TIMEOUT, encode_uri_component};
use crate::{
    auth::oauth::{OAuthCredentials, Phase},
    types::Json,
};

/// dove's own key name, so sign-in never touches ZCode's `zcode-api-key`.
const KEY_NAME: &str = "dove";

/// The business API hosts; `ZAI_BIZ_BASE` / `ZAI_BUSINESS_LOGIN_URL`
/// override them.
pub(crate) struct Endpoints {
    pub biz_base: String,
    pub business_login: String,
}

impl Endpoints {
    fn from_env() -> Self {
        let env = |key: &str| std::env::var(key).ok().filter(|value| !value.is_empty());
        Self {
            biz_base: env("ZAI_BIZ_BASE").unwrap_or_else(|| "https://api.z.ai".to_owned()),
            business_login: env("ZAI_BUSINESS_LOGIN_URL").unwrap_or_else(|| "https://api.z.ai/api/auth/z/login".to_owned()),
        }
    }
}

/// `after-exchange hook="zai-mint-key"`.
pub(crate) fn mint_key_hook(
    credentials: &mut OAuthCredentials,
    _raw: &Json,
    _phase: Phase,
    _stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    credentials.access = mint_key(&credentials.access, &Endpoints::from_env())?;
    Ok(())
}

/// Z.AI's `{ code, msg, data, success }` envelope: the OAuth endpoint says
/// `code: 0`, the business endpoints `code: 200` / `success: true`. Bodies
/// without one pass through.
fn unwrap_envelope(body: Json, operation: &str) -> anyhow::Result<Json> {
    let Json::Object(map) = &body else { return Ok(body) };
    if !map.contains_key("code") && !map.contains_key("success") {
        return Ok(body);
    }
    let code_ok = match map.get("code") {
        None | Some(Json::Null) => true,
        Some(Json::Number(number)) => matches!(number.as_i64(), Some(0 | 200)),
        Some(Json::String(text)) => text == "0" || text == "200",
        Some(_) => false,
    };
    if map.get("success") == Some(&Json::Bool(false)) || !code_ok {
        let reason = map
            .get("msg")
            .and_then(Json::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("code {}", map.get("code").map(Json::to_string).unwrap_or_default()));
        bail!("Z.AI {operation} failed: {reason}");
    }
    Ok(map.get("data").cloned().unwrap_or(body))
}

fn trimmed(value: Option<&Json>) -> Option<String> {
    value.and_then(Json::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

fn check(response: HttpResponse, url: &str) -> anyhow::Result<Json> {
    if !response.ok() {
        bail!("HTTP request failed. status={}; url={url}; body={}", response.status, response.text());
    }
    if response.body.is_empty() {
        return Ok(Json::Null);
    }
    serde_json::from_slice(&response.body).with_context(|| format!("{url} did not answer JSON"))
}

fn get(http: &Http, url: &str, bearer: &str) -> anyhow::Result<Json> {
    check(http.get(url, &[("Authorization", bearer)])?, url)
}

fn post(http: &Http, url: &str, bearer: Option<&str>, body: &Json) -> anyhow::Result<Json> {
    let headers: Vec<(&str, &str)> = bearer.map(|bearer| ("Authorization", bearer)).into_iter().collect();
    check(http.post_json(url, &headers, body)?, url)
}

/// The list endpoint answers a bare array or one of several wrappers.
fn key_array(value: Json) -> Vec<Json> {
    match value {
        Json::Array(items) => items,
        Json::Object(mut map) => ["list", "keys", "apiKeys", "records"]
            .iter()
            .find_map(|field| match map.remove(*field) {
                Some(Json::Array(items)) => Some(items),
                _ => None,
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn pick_default(items: Option<&Json>) -> Option<&Json> {
    let items = items?.as_array()?;
    items.iter().find(|item| item.get("isDefault").and_then(Json::as_bool) == Some(true)).or_else(|| items.first())
}

/// Mint the `{apiKey}.{secretKey}` key from a short-lived OAuth access
/// token.
pub(crate) fn mint_key(oauth_token: &str, endpoints: &Endpoints) -> anyhow::Result<String> {
    let http = Http::new(REQUEST_TIMEOUT);
    let login = unwrap_envelope(
        post(&http, &endpoints.business_login, None, &serde_json::json!({ "token": oauth_token }))?,
        "business login",
    )?;
    let biz_token = trimmed(login.get("access_token"))
        .or_else(|| trimmed(login.get("accessToken")))
        .context("Z.AI business login returned no access token")?;
    let bearer = format!("Bearer {biz_token}");

    let customer = unwrap_envelope(
        get(&http, &format!("{}/api/biz/customer/getCustomerInfo", endpoints.biz_base), &bearer)?,
        "customer lookup",
    )?;
    let org = pick_default(customer.get("organizations"));
    let project = pick_default(org.and_then(|org| org.get("projects")));
    let (Some(organization_id), Some(project_id)) =
        (trimmed(org.and_then(|org| org.get("organizationId"))), trimmed(project.and_then(|project| project.get("projectId"))))
    else {
        bail!("Z.AI key provisioning failed: no organization/project on account");
    };

    let keys_url = format!("{}/api/biz/v1/organization/{organization_id}/projects/{project_id}/api_keys", endpoints.biz_base);
    let existing = key_array(unwrap_envelope(get(&http, &keys_url, &bearer)?, "api key list")?)
        .into_iter()
        .find(|key| key.get("name").and_then(Json::as_str) == Some(KEY_NAME));
    let record = match existing {
        Some(record) => record,
        None => unwrap_envelope(post(&http, &keys_url, Some(&bearer), &serde_json::json!({ "name": KEY_NAME }))?, "api key create")?,
    };
    let api_key = trimmed(record.get("apiKey")).context("Z.AI key provisioning returned no apiKey")?;

    // The list masks secrets and the create answer's inline one isn't
    // reliable; the copy endpoint always has the full secret.
    let copy_url = format!("{keys_url}/copy/{}", encode_uri_component(&api_key));
    let copied = unwrap_envelope(get(&http, &copy_url, &bearer)?, "api key copy")?;
    let secret = trimmed(copied.get("secretKey")).context("Z.AI key provisioning returned no secretKey")?;
    Ok(format!("{api_key}.{secret}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{super::support::test_support::*, *};

    fn biz(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> (Endpoints, Seen) {
        let (base, seen) = serve(handler);
        (Endpoints { business_login: format!("{base}/api/auth/z/login"), biz_base: base }, seen)
    }

    const KEYS: &str = "/api/biz/v1/organization/org-2/projects/proj-2/api_keys";

    fn customer() -> Reply {
        Reply::json(
            200,
            json!({"code": 200, "success": true, "data": {"organizations": [
                {"organizationId": "org-1", "projects": [{"projectId": "proj-1"}]},
                {"organizationId": "org-2", "isDefault": true, "projects": [{"projectId": "proj-x"}, {"projectId": "proj-2", "isDefault": true}]}
            ]}}),
        )
    }

    #[test]
    fn mints_a_new_key_through_the_business_api() {
        let (endpoints, seen) = biz(|request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/auth/z/login") => {
                assert_eq!(request.json()["token"], "oauth-short");
                Reply::json(200, json!({"code": 200, "data": {"access_token": "biz-token"}}))
            }
            ("GET", "/api/biz/customer/getCustomerInfo") => {
                assert_eq!(request.header("authorization"), Some("Bearer biz-token"));
                customer()
            }
            ("GET", KEYS) => Reply::json(200, json!({"code": 200, "data": {"list": [{"name": "zcode-api-key", "apiKey": "zz"}]}})),
            ("POST", KEYS) => {
                assert_eq!(request.json()["name"], "dove");
                Reply::json(200, json!({"code": 200, "data": {"apiKey": "abc123", "secretKey": "unreliable"}}))
            }
            ("GET", path) if path == format!("{KEYS}/copy/abc123") => {
                Reply::json(200, json!({"code": 200, "data": {"secretKey": "s3cr3t"}}))
            }
            other => panic!("unexpected {other:?}"),
        });
        assert_eq!(mint_key("oauth-short", &endpoints).unwrap(), "abc123.s3cr3t");
        assert_eq!(seen.lock().unwrap().len(), 5);
    }

    #[test]
    fn reuses_doves_key_and_surfaces_envelope_errors() {
        let (endpoints, seen) = biz(|request| match (request.method.as_str(), request.path.as_str()) {
            ("POST", "/api/auth/z/login") => Reply::json(200, json!({"code": 0, "data": {"accessToken": "biz"}})),
            ("GET", "/api/biz/customer/getCustomerInfo") => customer(),
            ("GET", KEYS) => Reply::json(200, json!([{"name": "dove", "apiKey": "mine", "secretKey": "*****abcd"}])),
            ("GET", path) if path.ends_with("/copy/mine") => Reply::json(200, json!({"secretKey": "full"})),
            other => panic!("unexpected {other:?}"),
        });
        assert_eq!(mint_key("t", &endpoints).unwrap(), "mine.full");
        assert!(!seen.lock().unwrap().iter().any(|request| request.method == "POST" && request.path == KEYS));

        let (endpoints, _) = biz(|_| Reply::json(200, json!({"code": 401, "msg": "token expired", "success": false})));
        let err = mint_key("t", &endpoints).unwrap_err();
        assert_eq!(err.to_string(), "Z.AI business login failed: token expired");
    }
}
