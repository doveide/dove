//! Shared machinery of the declarative login engines:
//!
//! - the compiled auth-rule shapes (`rules.json` `auth.providers[*]`), in
//!   camelCase so catalog entries copy over verbatim;
//! - resolving a rule value (environment overrides, base64, value hooks);
//! - `{placeholder}` templating;
//! - one token-style POST ([`post_request`]);
//! - projecting a token response onto [`OAuthCredentials`]
//!   ([`map_credentials`]) and the optional userinfo enrichment.

use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context as _, bail};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};

use super::oauth::{OAuthCredentials, Phase, TokenError, form_encode, now_ms};
use crate::types::Json;

/// Far-future expiry (Unix ms, 8.64e15) of credentials that never expire.
pub const NEVER_EXPIRES: i64 = 8_640_000_000_000_000;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// ----- compiled rule shapes ----------------------------------------------

/// A string setting: environment variables (first non-empty wins), else the
/// literal (maybe base64-encoded), else a named value hook.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthValue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<ValueEncoding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<String>,
}

impl AuthValue {
    /// A plain literal.
    pub fn literal(value: impl Into<String>) -> Self {
        Self { value: Some(value.into()), ..Self::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueEncoding {
    Base64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RequestBody {
    #[default]
    Form,
    Json,
}

fn yes() -> bool {
    true
}

/// One token-endpoint style request. `params`, `headers` and the URL may use
/// `{placeholders}` (`client_id`, `device_code`, `refresh_token`, `scope`,
/// `base`, …).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthRequest {
    pub url: AuthValue,
    #[serde(default)]
    pub body: RequestBody,
    /// Send the grant's standard parameters before `params`.
    #[serde(default = "yes")]
    pub standard: bool,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl Default for OAuthRequest {
    /// A form POST with the standard parameters.
    fn default() -> Self {
        Self {
            url: AuthValue::default(),
            body: RequestBody::Form,
            standard: true,
            params: BTreeMap::new(),
            headers: BTreeMap::new(),
            timeout_ms: None,
        }
    }
}

/// How one credential field is read: a JSON path into the response, else
/// the first present JWT claim of the access token, else a literal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialField {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claim: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl CredentialField {
    pub fn path(path: &str) -> Self {
        Self { path: Some(path.to_owned()), ..Self::default() }
    }
}

/// How the expiry of a token response is derived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum CredentialExpiry {
    /// `now` (or `fromPath` seconds) + `path` seconds − `skewMs`.
    #[serde(rename_all = "camelCase")]
    Seconds {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_path: Option<String>,
        #[serde(default)]
        skew_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_ms: Option<i64>,
    },
    /// The access token's `exp` claim − `skewMs`, else now + `fallbackMs`
    /// (an hour by default).
    #[serde(rename_all = "camelCase")]
    Jwt {
        #[serde(default)]
        skew_ms: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_ms: Option<i64>,
    },
    /// [`NEVER_EXPIRES`].
    Never,
}

/// Token response → [`OAuthCredentials`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialMap {
    pub access: CredentialField,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<CredentialField>,
    pub expires: CredentialExpiry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_name: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_endpoint: Option<CredentialField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enterprise_url: Option<CredentialField>,
}

impl Default for CredentialMap {
    /// `access_token`, `refresh_token`, `expires_in` seconds.
    fn default() -> Self {
        Self {
            access: CredentialField::path("access_token"),
            refresh: Some(CredentialField::path("refresh_token")),
            expires: CredentialExpiry::Seconds {
                path: "expires_in".to_owned(),
                from_path: None,
                skew_ms: 0,
                fallback_ms: None,
            },
            email: None,
            account_id: None,
            org_id: None,
            org_name: None,
            project_id: None,
            api_endpoint: None,
            enterprise_url: None,
        }
    }
}

/// A bearer GET that fills `email` / `accountId` (failures change nothing).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Userinfo {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// A provider's refresh rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Refresh {
    /// The login never refreshes (Muse Code).
    None,
    /// A named refresh hook (GitHub Copilot).
    Hook { hook: String },
    /// A refresh-token grant.
    Request(RequestRefresh),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestRefresh {
    /// Credential fields that must be present (`sign in again` otherwise).
    #[serde(default)]
    pub require: Vec<String>,
    pub token: OAuthRequest,
    #[serde(default)]
    pub credential: CredentialMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo: Option<Userinfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_refresh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers_hook: Option<String>,
}

// ----- values and templates ----------------------------------------------

/// Environment lookup; tests pass their own.
pub type EnvFn<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The process environment.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// A rule value: env overrides first, then the hook, then the
/// (maybe base64) literal.
pub fn resolve_value(
    value: &AuthValue,
    env: EnvFn<'_>,
    value_hook: &dyn Fn(&str) -> anyhow::Result<String>,
) -> anyhow::Result<String> {
    for name in &value.env {
        if let Some(found) = env(name).map(|found| found.trim().to_owned()).filter(|found| !found.is_empty()) {
            return Ok(found);
        }
    }
    if let Some(hook) = &value.hook {
        return value_hook(hook);
    }
    let literal = value.value.as_deref().unwrap_or_default();
    match value.encoding {
        Some(ValueEncoding::Base64) => {
            let bytes = STANDARD.decode(literal).context("decoding a base64 auth value")?;
            String::from_utf8(bytes).context("a base64 auth value is not UTF-8")
        }
        None => Ok(literal.to_owned()),
    }
}

/// `{placeholder}` substitution values.
pub type Vars<'a> = [(&'a str, Option<&'a str>)];

/// `{name}` (lowercase and `_`) becomes its value; unknown or unset
/// placeholders become the empty string.
pub fn template(text: &str, vars: &Vars<'_>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after.bytes().take_while(|byte| byte.is_ascii_lowercase() || *byte == b'_').count();
        if name_len > 0 && after.as_bytes().get(name_len) == Some(&b'}') {
            let name = &after[..name_len];
            if let Some((_, Some(value))) = vars.iter().find(|(key, _)| *key == name) {
                out.push_str(value);
            }
            rest = &after[name_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

// ----- JWTs ----------------------------------------------------------------

/// The unverified payload of a JWT; `None` for anything else.
pub fn decode_jwt_payload(token: &str) -> Option<serde_json::Map<String, Json>> {
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || payload.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    match serde_json::from_slice(&bytes).ok()? {
        Json::Object(map) => Some(map),
        _ => None,
    }
}

/// A JWT's `exp` (Unix ms) minus `skew_ms`.
pub fn jwt_expiry_ms(token: &str, skew_ms: i64) -> Option<i64> {
    let exp = decode_jwt_payload(token)?.get("exp")?.as_f64()?;
    exp.is_finite().then(|| (exp * 1000.0) as i64 - skew_ms)
}

// ----- token responses -----------------------------------------------------

/// A dot path into a JSON body.
pub fn json_path<'a>(body: &'a Json, path: &str) -> Option<&'a Json> {
    path.split('.').try_fold(body, |value, key| value.get(key))
}

fn scalar_string(value: Option<&Json>) -> Option<String> {
    match value? {
        Json::String(text) if !text.is_empty() => Some(text.clone()),
        Json::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// A non-empty string at `path`.
pub fn string_at(body: &Json, path: &str) -> Option<String> {
    match json_path(body, path)? {
        Json::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn read_field(
    field: Option<&CredentialField>,
    body: &Json,
    claims: Option<&serde_json::Map<String, Json>>,
) -> Option<String> {
    let field = field?;
    if let Some(path) = &field.path
        && let Some(value) = scalar_string(json_path(body, path))
    {
        return Some(value);
    }
    for claim in &field.claim {
        if let Some(value) = scalar_string(claims.and_then(|claims| claims.get(claim))) {
            return Some(value);
        }
    }
    field.literal.clone()
}

/// A token response as credentials: the access token, the refresh token (else
/// `previous`'s, else empty), the expiry per the map, and identity fields.
/// Fields the response doesn't carry stay unset; a refresh merges the stored
/// identity itself ([`merge_identity`]).
pub fn map_credentials(
    map: &CredentialMap,
    body: &Json,
    provider: &str,
    previous: Option<&OAuthCredentials>,
) -> anyhow::Result<OAuthCredentials> {
    let access = read_field(Some(&map.access), body, None);
    let claims = access.as_deref().and_then(decode_jwt_payload);
    let Some(access) = access.or_else(|| read_field(Some(&map.access), body, claims.as_ref())) else {
        let excerpt: String = body.to_string().chars().take(500).collect();
        bail!("{provider} token response missing access token: {excerpt}");
    };
    let now = now_ms();
    let expires = match &map.expires {
        CredentialExpiry::Never => NEVER_EXPIRES,
        CredentialExpiry::Jwt { skew_ms, fallback_ms } => {
            jwt_expiry_ms(&access, *skew_ms).unwrap_or_else(|| now + fallback_ms.unwrap_or(3_600_000))
        }
        CredentialExpiry::Seconds { path, from_path, skew_ms, fallback_ms } => {
            match json_path(body, path).and_then(Json::as_f64).filter(|seconds| seconds.is_finite()) {
                Some(seconds) => {
                    let base = from_path
                        .as_deref()
                        .and_then(|from| json_path(body, from)?.as_f64())
                        .filter(|from| from.is_finite())
                        .map_or(now, |from| (from * 1000.0) as i64);
                    base + (seconds * 1000.0) as i64 - skew_ms
                }
                None => match fallback_ms {
                    Some(fallback) => now + fallback,
                    None => bail!("{provider} token response missing {path}"),
                },
            }
        }
    };
    let mut credentials = OAuthCredentials {
        refresh: read_field(map.refresh.as_ref(), body, claims.as_ref())
            .or_else(|| previous.map(|previous| previous.refresh.clone()))
            .unwrap_or_default(),
        access,
        expires,
        ..OAuthCredentials::default()
    };
    let claims = claims.as_ref();
    credentials.email = read_field(map.email.as_ref(), body, claims);
    credentials.account_id = read_field(map.account_id.as_ref(), body, claims);
    credentials.org_id = read_field(map.org_id.as_ref(), body, claims);
    credentials.org_name = read_field(map.org_name.as_ref(), body, claims);
    credentials.project_id = read_field(map.project_id.as_ref(), body, claims);
    for (key, field) in [("apiEndpoint", &map.api_endpoint), ("enterpriseUrl", &map.enterprise_url)] {
        if let Some(value) = read_field(field.as_ref(), body, claims) {
            credentials.extra.insert(key.to_owned(), Json::String(value));
        }
    }
    Ok(credentials)
}

/// A refreshed login keeps the stored identity and extra fields the
/// response didn't restate.
pub fn merge_identity(mut fresh: OAuthCredentials, stored: &OAuthCredentials) -> OAuthCredentials {
    fresh.email = fresh.email.or_else(|| stored.email.clone());
    fresh.account_id = fresh.account_id.or_else(|| stored.account_id.clone());
    fresh.org_id = fresh.org_id.or_else(|| stored.org_id.clone());
    fresh.org_name = fresh.org_name.or_else(|| stored.org_name.clone());
    fresh.project_id = fresh.project_id.or_else(|| stored.project_id.clone());
    for (key, value) in &stored.extra {
        fresh.extra.entry(key.clone()).or_insert_with(|| value.clone());
    }
    fresh
}

// ----- HTTP ------------------------------------------------------------------

/// Which step a request belongs to: an exchange or refresh that answers an
/// error status is a [`TokenError`]; device polling reads the error body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    Exchange,
    Refresh,
    DeviceAuth,
}

/// A response: status and body (JSON, or the raw text as a JSON string).
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub body: Json,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// A request through a fresh agent that reports error statuses as values.
pub fn send(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<(&str, String)>,
    timeout: Duration,
) -> anyhow::Result<Response> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let mut response = match (method, body) {
        ("GET", _) => {
            let mut request = agent.get(url);
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            request.call()
        }
        (_, body) => {
            let mut request = agent.post(url);
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            match body {
                Some((content_type, body)) => request.header("Content-Type", content_type).send(body),
                None => request.send_empty(),
            }
        }
    }
    .with_context(|| format!("requesting {url}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    let body = if text.is_empty() { Json::Null } else { serde_json::from_str(&text).unwrap_or(Json::String(text)) };
    Ok(Response { status, body })
}

fn body_text(body: &Json) -> String {
    match body {
        Json::String(text) => text.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

/// POST `url` (templated) with the standard parameters (when the rule keeps
/// them) plus the rule's templated `params`, as form or JSON. `headers`
/// (from a headers hook) go under the rule's own. An exchange or refresh
/// that fails is a [`TokenError`].
pub fn post_request(
    provider: &str,
    url: &str,
    request: &OAuthRequest,
    standard: &Vars<'_>,
    vars: &Vars<'_>,
    headers: &[(String, String)],
    kind: RequestKind,
) -> anyhow::Result<Response> {
    let url = template(url, vars);
    let mut params: Vec<(String, String)> = Vec::new();
    if request.standard {
        params.extend(standard.iter().filter_map(|(key, value)| Some(((*key).to_owned(), (*value)?.to_owned()))));
    }
    for (key, value) in &request.params {
        let value = template(value, vars);
        match params.iter_mut().find(|(name, _)| name == key) {
            Some(slot) => slot.1 = value,
            None => params.push((key.clone(), value)),
        }
    }
    let mut all_headers: Vec<(String, String)> = headers.to_vec();
    for (name, value) in &request.headers {
        all_headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        all_headers.push((name.clone(), template(value, vars)));
    }
    let body = match request.body {
        RequestBody::Json => {
            let object: serde_json::Map<String, Json> =
                params.into_iter().map(|(key, value)| (key, Json::String(value))).collect();
            ("application/json", Json::Object(object).to_string())
        }
        RequestBody::Form => (
            "application/x-www-form-urlencoded",
            form_encode(params.iter().map(|(key, value)| (key.as_str(), value.as_str()))),
        ),
    };
    let timeout = request.timeout_ms.map_or(DEFAULT_REQUEST_TIMEOUT, Duration::from_millis);
    let response = send("POST", &url, &all_headers, Some(body), timeout)
        .with_context(|| format!("{provider} request to {url} failed"))?;
    if !response.ok() && kind != RequestKind::DeviceAuth {
        let what = if kind == RequestKind::Refresh { "token refresh" } else { "token exchange" };
        let excerpt: String = body_text(&response.body).chars().take(500).collect();
        return Err(TokenError { status: response.status, message: format!("{provider} {what} failed: {} {excerpt}", response.status) }.into());
    }
    Ok(response)
}

/// Userinfo: a bearer GET whose `email` / `accountId` paths fill the
/// credentials; any failure leaves them as they are.
pub fn apply_userinfo(
    userinfo: Option<&Userinfo>,
    mut credentials: OAuthCredentials,
    headers: &[(String, String)],
) -> OAuthCredentials {
    let Some(userinfo) = userinfo else { return credentials };
    let mut all = headers.to_vec();
    all.push(("Authorization".to_owned(), format!("Bearer {}", credentials.access)));
    all.push(("Accept".to_owned(), "application/json".to_owned()));
    let Ok(response) = send("GET", &userinfo.url, &all, None, DEFAULT_REQUEST_TIMEOUT) else { return credentials };
    if !response.ok() {
        return credentials;
    }
    if let Some(email) = userinfo.email.as_deref().and_then(|path| scalar_string(json_path(&response.body, path))) {
        credentials.email = Some(email);
    }
    if let Some(account) = userinfo.account_id.as_deref().and_then(|path| scalar_string(json_path(&response.body, path))) {
        credentials.account_id = Some(account);
    }
    credentials
}

// ----- hooks -----------------------------------------------------------------

/// The named hooks rules reference, as the engines see them: dove's
/// registry ([`Registry`]) in use, fakes in tests.
pub(crate) trait HookSet {
    fn env(&self, name: &str) -> Option<String>;
    /// `headers-hook`: headers for every request of a flow.
    fn headers(&self, name: &str) -> anyhow::Result<Vec<(String, String)>>;
    /// A value `hook` (`url-hook`).
    fn value(&self, name: &str) -> anyhow::Result<String>;
    /// `after-exchange` / `after-refresh` on the mapped credentials, with the
    /// raw token response and (on refresh) the stored credential.
    fn after(
        &self,
        name: &str,
        credentials: &mut OAuthCredentials,
        raw: &Json,
        phase: Phase,
        stored: Option<&OAuthCredentials>,
    ) -> anyhow::Result<()>;
}

impl dyn HookSet + '_ {
    pub fn resolve(&self, value: &AuthValue) -> anyhow::Result<String> {
        resolve_value(value, &|name| self.env(name), &|hook| self.value(hook))
    }

    /// A `headers-hook`'s headers; none without one.
    pub fn headers_of(&self, hook: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        hook.map_or_else(|| Ok(Vec::new()), |name| self.headers(name))
    }

    /// Run `hook` if the rule names one.
    pub fn after_opt(
        &self,
        hook: Option<&str>,
        mut credentials: OAuthCredentials,
        raw: &Json,
        phase: Phase,
        stored: Option<&OAuthCredentials>,
    ) -> anyhow::Result<OAuthCredentials> {
        if let Some(name) = hook {
            self.after(name, &mut credentials, raw, phase, stored)?;
        }
        Ok(credentials)
    }
}

/// dove's hook registry ([`super::hooks`]) with `env`.
pub(crate) struct Registry<'a> {
    pub env: EnvFn<'a>,
}

impl HookSet for Registry<'_> {
    fn env(&self, name: &str) -> Option<String> {
        (self.env)(name)
    }

    fn headers(&self, name: &str) -> anyhow::Result<Vec<(String, String)>> {
        super::hooks::headers(name)?(self.env)
    }

    fn value(&self, name: &str) -> anyhow::Result<String> {
        super::hooks::value(name)?(self.env)
    }

    fn after(
        &self,
        name: &str,
        credentials: &mut OAuthCredentials,
        raw: &Json,
        phase: Phase,
        stored: Option<&OAuthCredentials>,
    ) -> anyhow::Result<()> {
        super::hooks::after_exchange(name)?(credentials, raw, phase, stored)
    }
}

#[cfg(test)]
pub(crate) mod test_server {
    //! A loopback HTTP server for login tests: every request goes to a
    //! handler that sees method, path, headers and body and returns status,
    //! headers and body.

    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    #[derive(Clone, Debug)]
    pub struct Request {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Request {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
        }

        /// A form or JSON body parameter.
        pub fn param(&self, name: &str) -> Option<String> {
            if let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&self.body) {
                return map.get(name).and_then(|value| value.as_str()).map(str::to_owned);
            }
            crate::auth::oauth::parse_query(&self.body).into_iter().find(|(key, _)| key == name).map(|(_, value)| value)
        }
    }

    pub type Seen = Arc<Mutex<Vec<Request>>>;

    /// Serve until the test ends; returns `http://127.0.0.1:<port>` and the
    /// requests seen so far.
    pub fn serve(handler: impl Fn(&Request) -> (u16, String) + Send + Sync + 'static) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let seen: Seen = Arc::default();
        let log = seen.clone();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_owned();
                let path = parts.next().unwrap_or_default().to_owned();
                let mut headers = Vec::new();
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() {
                        break;
                    }
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        let (name, value) = (name.trim().to_owned(), value.trim().to_owned());
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.parse().unwrap_or(0);
                        }
                        headers.push((name, value));
                    }
                }
                let mut raw = vec![0; length];
                let _ = reader.read_exact(&mut raw);
                let request = Request { method, path, headers, body: String::from_utf8_lossy(&raw).into_owned() };
                let (status, body) = handler(&request);
                log.lock().unwrap().push(request);
                let head = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{address}"), seen)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn jwt(claims: &Json) -> String {
        format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()))
    }

    fn no_hook(name: &str) -> anyhow::Result<String> {
        bail!("no hook {name}")
    }

    #[test]
    fn template_fills_known_placeholders_and_blanks_unknown_ones() {
        let vars = [("base", Some("https://a.b")), ("scope", None)];
        assert_eq!(template("{base}/x?s={scope}&u={unknown}", &vars), "https://a.b/x?s=&u=");
        assert_eq!(template("{Not} {} {a-b} {", &vars), "{Not} {} {a-b} {");
    }

    #[test]
    fn values_prefer_env_then_hook_then_literal() {
        let env = |name: &str| (name == "SET").then(|| " from-env ".to_owned());
        let value = AuthValue { value: Some("lit".into()), env: vec!["UNSET".into(), "SET".into()], ..Default::default() };
        assert_eq!(resolve_value(&value, &env, &no_hook).unwrap(), "from-env");
        let value = AuthValue { value: Some(STANDARD.encode("secret-id")), encoding: Some(ValueEncoding::Base64), ..Default::default() };
        assert_eq!(resolve_value(&value, &env, &no_hook).unwrap(), "secret-id");
        let value = AuthValue { hook: Some("h".into()), ..Default::default() };
        assert_eq!(resolve_value(&value, &env, &|name| Ok(format!("hooked:{name}"))).unwrap(), "hooked:h");
    }

    #[test]
    fn compiled_rules_deserialize_from_catalog_json() {
        let request: OAuthRequest = serde_json::from_value(json!({
            "url": {"value": "{base}/api/oauth/token"}, "body": "form", "standard": true, "params": {}, "headers": {}
        }))
        .unwrap();
        assert_eq!(request.url.value.as_deref(), Some("{base}/api/oauth/token"));
        let map: CredentialMap = serde_json::from_value(json!({
            "access": {"path": "access_token"}, "refresh": {"path": "refresh_token"},
            "expires": {"mode": "jwt", "skewMs": 0, "fallbackMs": 86400000},
            "email": {"path": "user.email", "claim": ["email"]}, "orgId": {"claim": ["external_org_id"]}
        }))
        .unwrap();
        assert_eq!(map.expires, CredentialExpiry::Jwt { skew_ms: 0, fallback_ms: Some(86_400_000) });
        let refresh: Refresh = serde_json::from_value(json!({"kind": "none"})).unwrap();
        assert_eq!(refresh, Refresh::None);
        let refresh: Refresh = serde_json::from_value(json!({"kind": "hook", "hook": "github-copilot"})).unwrap();
        assert_eq!(refresh, Refresh::Hook { hook: "github-copilot".into() });
        let refresh: Refresh = serde_json::from_value(json!({
            "kind": "request", "require": [], "token": {"url": {"hook": "xai-token-endpoint"}, "body": "form", "standard": true, "params": {}, "headers": {}},
            "credential": {"access": {"path": "access_token"}, "expires": {"mode": "seconds", "path": "expires_in", "skewMs": 300000}},
            "userinfo": {"url": "https://auth.x.ai/oauth2/userinfo", "email": "email", "accountId": "sub"}
        }))
        .unwrap();
        let Refresh::Request(request) = refresh else { panic!() };
        assert_eq!(request.token.url.hook.as_deref(), Some("xai-token-endpoint"));
    }

    #[test]
    fn credentials_map_paths_claims_and_expiry_modes() {
        let token = jwt(&json!({"sub": "user-1", "external_org_id": "org_9", "exp": 2_000_000_000, "email": "c@d.e"}));
        let body = json!({"access_token": token, "refresh_token": "r1", "user": {"id": "u-path"}});
        let map: CredentialMap = serde_json::from_value(json!({
            "access": {"path": "access_token"}, "refresh": {"path": "refresh_token"},
            "expires": {"mode": "jwt", "skewMs": 1000},
            "email": {"path": "user.email", "claim": ["email"]},
            "accountId": {"path": "user.id", "claim": ["sub"]}, "orgId": {"claim": ["external_org_id"]},
            "apiEndpoint": {"literal": "https://api.example"}
        }))
        .unwrap();
        let credentials = map_credentials(&map, &body, "p", None).unwrap();
        assert_eq!(credentials.expires, 2_000_000_000_000 - 1000);
        assert_eq!(credentials.email.as_deref(), Some("c@d.e"));
        assert_eq!(credentials.account_id.as_deref(), Some("u-path"));
        assert_eq!(credentials.org_id.as_deref(), Some("org_9"));
        assert_eq!(credentials.refresh, "r1");
        assert_eq!(credentials.extra["apiEndpoint"], "https://api.example");

        let never: CredentialMap =
            serde_json::from_value(json!({"access": {"path": "access_token"}, "expires": {"mode": "never"}})).unwrap();
        let previous = OAuthCredentials { refresh: "kept".into(), ..Default::default() };
        let credentials = map_credentials(&never, &json!({"access_token": "a"}), "p", Some(&previous)).unwrap();
        assert_eq!((credentials.expires, credentials.refresh.as_str()), (NEVER_EXPIRES, "kept"));

        let seconds = CredentialMap::default();
        let before = now_ms();
        let credentials = map_credentials(&seconds, &json!({"access_token": "a", "expires_in": 60}), "p", None).unwrap();
        assert!(credentials.expires >= before + 60_000 && credentials.expires <= now_ms() + 60_000);
        let err = map_credentials(&seconds, &json!({"access_token": "a"}), "p", None).unwrap_err();
        assert!(err.to_string().contains("missing expires_in"), "{err}");
        let err = map_credentials(&seconds, &json!({"code": 1, "msg": "nope"}), "p", None).unwrap_err();
        assert!(err.to_string().contains("nope"), "{err}");
    }

    #[test]
    fn post_request_templates_params_and_reports_token_errors() {
        let (base, seen) = test_server::serve(|request| match request.path.as_str() {
            "/ok" => (200, r#"{"access_token":"a"}"#.into()),
            _ => (401, r#"{"error":"invalid_grant"}"#.into()),
        });
        let mut request = OAuthRequest {
            url: AuthValue::literal("{base}/ok"),
            params: [("extra".to_owned(), "{client_id}".to_owned())].into(),
            headers: [("X-Rule".to_owned(), "r".to_owned())].into(),
            ..Default::default()
        };
        let vars = [("base", Some(base.as_str())), ("client_id", Some("cid"))];
        let standard = [("grant_type", Some("g")), ("skipped", None)];
        let hook_headers = vec![("x-hook".to_owned(), "h".to_owned())];
        let response =
            post_request("p", request.url.value.as_deref().unwrap(), &request, &standard, &vars, &hook_headers, RequestKind::Exchange)
                .unwrap();
        assert_eq!(response.body["access_token"], "a");
        let sent = seen.lock().unwrap()[0].clone();
        assert_eq!((sent.method.as_str(), sent.param("grant_type").as_deref()), ("POST", Some("g")));
        assert_eq!(sent.param("extra").as_deref(), Some("cid"));
        assert_eq!(sent.param("skipped"), None);
        assert_eq!((sent.header("x-hook"), sent.header("x-rule")), (Some("h"), Some("r")));

        request.body = RequestBody::Json;
        let err = post_request("p", "{base}/bad", &request, &standard, &vars, &[], RequestKind::Refresh).unwrap_err();
        let token_error = err.downcast_ref::<TokenError>().unwrap();
        assert_eq!(token_error.status, 401);
        assert!(token_error.message.contains("token refresh failed"));
        assert_eq!(seen.lock().unwrap()[1].param("grant_type").as_deref(), Some("g"));
        let polled = post_request("p", "{base}/bad", &request, &standard, &vars, &[], RequestKind::DeviceAuth).unwrap();
        assert_eq!((polled.status, polled.body["error"].as_str()), (401, Some("invalid_grant")));
    }

    #[test]
    fn userinfo_fills_identity_and_ignores_failures() {
        let (base, seen) = test_server::serve(|request| match request.path.as_str() {
            "/me" => (200, r#"{"email":"x@y.z","sub":"s-1"}"#.into()),
            _ => (500, String::new()),
        });
        let credentials = OAuthCredentials { access: "tok".into(), ..Default::default() };
        let info = Userinfo { url: format!("{base}/me"), email: Some("email".into()), account_id: Some("sub".into()) };
        let filled = apply_userinfo(Some(&info), credentials.clone(), &[]);
        assert_eq!((filled.email.as_deref(), filled.account_id.as_deref()), (Some("x@y.z"), Some("s-1")));
        assert_eq!(seen.lock().unwrap()[0].header("authorization"), Some("Bearer tok"));
        let broken = Userinfo { url: format!("{base}/down"), ..info };
        assert_eq!(apply_userinfo(Some(&broken), credentials.clone(), &[]), credentials);
    }
}
