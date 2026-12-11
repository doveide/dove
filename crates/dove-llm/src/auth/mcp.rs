//! Signing in to remote MCP servers (MCP 2025-11-25, "Authorization").
//!
//! A protected server answers `401` with a `WWW-Authenticate: Bearer …`
//! challenge ([`probe`], [`challenge_param`]). [`discover`] follows it to the
//! server's protected-resource metadata (RFC 9728) and from there to its
//! authorization server's metadata (RFC 8414 / OpenID Connect Discovery),
//! falling back to `<origin>/authorize`, `/token` and `/register` when no
//! metadata exists. Sign-in ([`login`]) then registers dove as a client
//! (dynamic client registration, RFC 7591) and runs dove's browser PKCE flow
//! (`super::oauth`) with the RFC 8707 `resource` on every request.
//!
//! A login is stored under [`credential_key`] with everything a later
//! [`refresh`] needs in its extra fields (`tokenUrl`, `clientId`,
//! `clientSecret`, `resource`, `authorizationUrl`); that layout is a
//! persisted format.

use std::{borrow::Cow, time::Duration};

use anyhow::{Context as _, bail};

use super::{
    LoginUi,
    oauth::{self, Callback, Hook, OAuthCredentials, OAuthFlow},
};
use crate::types::Json;

/// Provider keys of MCP logins start with this.
pub const PREFIX: &str = "mcp_oauth:";

/// Discovery, registration and probe requests give up after this long.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// The product name sent as `client_name` and `clientInfo.name`.
const CLIENT_NAME: &str = "dove";

const INSTRUCTIONS: &str = "Finish signing in in your browser. If the browser runs somewhere that \
    can't reach this machine, paste the address it ends up on here.";

/// Persisted names of the extra login fields.
const TOKEN_URL: &str = "tokenUrl";
const CLIENT_ID: &str = "clientId";
const CLIENT_SECRET: &str = "clientSecret";
const RESOURCE: &str = "resource";
const AUTHORIZATION_URL: &str = "authorizationUrl";

/// The provider key a login for the MCP server at `server_url` is stored
/// under.
pub fn credential_key(server_url: &str) -> String {
    format!("{PREFIX}{}", server_url.trim())
}

/// Whether `provider` is an MCP login's key.
pub fn is_mcp_key(provider: &str) -> bool {
    provider.starts_with(PREFIX)
}

/// What sign-in needs to know about a server's authorization setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoints {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    /// Requested at sign-in; empty sends no `scope`.
    pub scopes: Vec<String>,
    /// The RFC 8707 resource indicator for the server.
    pub resource: String,
    /// The authorization server's `code_challenge_methods_supported`;
    /// `None` when it publishes no metadata at all.
    pub code_challenge_methods: Option<Vec<String>>,
}

// ---------------------------------------------------------------------------
// Challenges
// ---------------------------------------------------------------------------

/// POST a minimal `initialize` to `server_url`; the `WWW-Authenticate`
/// challenge when it answers `401` (a bare `Bearer` if it sends none),
/// otherwise `None`.
pub fn probe(server_url: &str) -> Option<String> {
    let server_url = server_url.trim();
    if !is_safe_oauth_url(server_url) {
        log::debug!("refusing to probe unsafe OAuth server URL {server_url}");
        return None;
    }
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        },
    });
    let response = agent(HTTP_TIMEOUT)
        .post(server_url)
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .send(body.to_string());
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            log::debug!("probing {server_url} for an auth challenge failed: {err}");
            return None;
        }
    };
    if response.status().as_u16() != 401 {
        return None;
    }
    let header = response.headers().get("www-authenticate").and_then(|value| value.to_str().ok());
    Some(header.map_or_else(|| "Bearer".to_owned(), str::to_owned))
}

/// The value of parameter `name` in a `WWW-Authenticate` challenge
/// (RFC 6750 §3): `key=value` or `key="value"` pairs separated by commas or
/// spaces, after a `Bearer` scheme (matched case-insensitively, as are the
/// keys). Parameters of other schemes in the same header are skipped.
pub fn challenge_param(challenge: &str, name: &str) -> Option<String> {
    let mut scheme: Option<&str> = None;
    let mut rest = challenge;
    loop {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(|c: char| c == '=' || c == ',' || c.is_whitespace()).unwrap_or(rest.len());
        let token = &rest[..end];
        let after = rest[end..].trim_start();
        let Some(value_start) = after.strip_prefix('=') else {
            // A word without `=`: the next scheme name.
            scheme = Some(token);
            rest = &rest[end..];
            continue;
        };
        let (value, remaining) = read_param_value(value_start.trim_start());
        rest = remaining;
        let bearer = scheme.is_none_or(|scheme| scheme.eq_ignore_ascii_case("bearer"));
        if bearer && !token.is_empty() && token.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
}

/// A quoted (with `\` escapes) or bare parameter value, and what follows it.
fn read_param_value(text: &str) -> (String, &str) {
    let Some(quoted) = text.strip_prefix('"') else {
        let end = text.find(|c: char| c == ',' || c.is_whitespace()).unwrap_or(text.len());
        return (text[..end].to_owned(), &text[end..]);
    };
    let mut value = String::new();
    let mut chars = quoted.char_indices();
    while let Some((index, c)) = chars.next() {
        match c {
            '"' => return (value, &quoted[index + 1..]),
            '\\' => {
                if let Some((_, escaped)) = chars.next() {
                    value.push(escaped);
                }
            }
            c => value.push(c),
        }
    }
    // Unterminated: take the rest.
    (value, "")
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Find the authorization setup of the MCP server at `server_url`, starting
/// from its `401` challenge when known.
///
/// Protected-resource metadata comes from the challenge's
/// `resource_metadata`, else the well-known URL with the server's path, else
/// the root well-known URL. Its first authorization server (else the
/// server's origin) is the issuer, whose metadata is looked up in RFC 8414 /
/// OpenID order. Without any metadata, the endpoints default to
/// `<origin>/authorize`, `/token` and `/register`.
/// Whether `url` is safe for OAuth/MCP discovery: `https://` everywhere, or
/// `http://` strictly on loopback (`localhost`, `127.0.0.1`, `[::1]`).
/// Rejects userinfo (`@`), backslashes in authority, and malformed URLs.
fn is_safe_oauth_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let Some(scheme) = uri.scheme_str() else {
        return false;
    };
    let Some(authority) = uri.authority() else {
        return false;
    };
    let auth = authority.as_str();
    if auth.contains('@') || auth.contains('\\') {
        return false;
    }
    let host = authority.host();
    if host.is_empty() {
        return false;
    }
    // `http::uri::Authority::host()` stops at `]` for bracketed IPv6 literals
    // without rejecting trailing garbage like `[::1]evil.com`. Require the
    // entire authority to be `<host>` or `<host>:<u16>`.
    let Some(rest) = auth.strip_prefix(host) else {
        return false;
    };
    if !rest.is_empty() {
        let Some(port) = rest.strip_prefix(':') else {
            return false;
        };
        if port.is_empty() || port.parse::<u16>().is_err() {
            return false;
        }
    }
    if scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    if scheme.eq_ignore_ascii_case("http") {
        return matches!(host.to_ascii_lowercase().as_str(), "localhost" | "127.0.0.1" | "::1" | "[::1]");
    }
    false
}

pub fn discover(server_url: &str, challenge: Option<&str>) -> anyhow::Result<Endpoints> {
    let server_url = server_url.trim();
    let (origin, path) = split_url(server_url);
    anyhow::ensure!(is_safe_oauth_url(server_url), "{server_url} must use https:// (http:// is allowed only for loopback hosts)");

    let mut candidates = Vec::new();
    if let Some(url) = challenge.and_then(|challenge| challenge_param(challenge, "resource_metadata"))
        && is_safe_oauth_url(&url)
    {
        candidates.push(url);
    }
    if !path.is_empty() {
        candidates.push(format!("{origin}/.well-known/oauth-protected-resource{path}"));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    let resource_metadata = candidates.iter().find_map(|url| get_json(url, HTTP_TIMEOUT));

    let issuer = resource_metadata
        .as_ref()
        .and_then(|metadata| metadata.get("authorization_servers")?.as_array()?.first()?.as_str().map(str::to_owned))
        .map(|issuer| issuer.trim().trim_end_matches('/').to_owned())
        .filter(|issuer| is_safe_oauth_url(issuer))
        .unwrap_or_else(|| origin.to_owned());
    let resource =
        resource_metadata.as_ref().and_then(|metadata| string_field(metadata, "resource")).unwrap_or_else(|| server_url.to_owned());
    let scopes = match challenge.and_then(|challenge| challenge_param(challenge, "scope")) {
        Some(scope) => scope.split_whitespace().map(str::to_owned).collect(),
        None => resource_metadata.as_ref().map(|metadata| string_list(metadata, "scopes_supported")).unwrap_or_default(),
    };

    let (issuer_origin, issuer_path) = split_url(&issuer);
    let metadata_urls = if issuer_path.is_empty() {
        vec![format!("{issuer_origin}/.well-known/oauth-authorization-server"), format!("{issuer_origin}/.well-known/openid-configuration")]
    } else {
        vec![
            format!("{issuer_origin}/.well-known/oauth-authorization-server{issuer_path}"),
            format!("{issuer_origin}/.well-known/openid-configuration{issuer_path}"),
            format!("{issuer}/.well-known/openid-configuration"),
        ]
    };
    let server_metadata = metadata_urls.iter().find_map(|url| {
        let metadata = get_json(url, HTTP_TIMEOUT)?;
        let usable = string_field(&metadata, "authorization_endpoint").is_some() && string_field(&metadata, "token_endpoint").is_some();
        usable.then_some(metadata)
    });

    let Some(metadata) = server_metadata else {
        log::info!("{issuer} publishes no authorization server metadata; using the default endpoints");
        return Ok(Endpoints {
            authorization_endpoint: format!("{issuer_origin}/authorize"),
            token_endpoint: format!("{issuer_origin}/token"),
            registration_endpoint: Some(format!("{issuer_origin}/register")),
            issuer,
            scopes,
            resource,
            code_challenge_methods: None,
        });
    };
    let authorization_endpoint = string_field(&metadata, "authorization_endpoint").unwrap_or_default();
    let token_endpoint = string_field(&metadata, "token_endpoint").unwrap_or_default();
    let registration_endpoint = string_field(&metadata, "registration_endpoint");
    anyhow::ensure!(
        is_safe_oauth_url(&authorization_endpoint),
        "discovered authorization_endpoint {authorization_endpoint} must use https:// (http:// is allowed only for loopback hosts)"
    );
    anyhow::ensure!(
        is_safe_oauth_url(&token_endpoint),
        "discovered token_endpoint {token_endpoint} must use https:// (http:// is allowed only for loopback hosts)"
    );
    if let Some(ref reg) = registration_endpoint {
        anyhow::ensure!(
            is_safe_oauth_url(reg),
            "discovered registration_endpoint {reg} must use https:// (http:// is allowed only for loopback hosts)"
        );
    }
    Ok(Endpoints {
        issuer: string_field(&metadata, "issuer").unwrap_or(issuer),
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        scopes,
        resource,
        code_challenge_methods: Some(string_list(&metadata, "code_challenge_methods_supported")),
    })
}

/// MCP requires PKCE with `S256`. A server whose metadata doesn't list it
/// (an absent list included) is refused. Servers that publish no metadata
/// at all (the origin defaults) leave nothing to check, so sign-in goes
/// ahead; dove always sends an S256 challenge anyway.
fn check_pkce(endpoints: &Endpoints) -> anyhow::Result<()> {
    match &endpoints.code_challenge_methods {
        Some(methods) if !methods.iter().any(|method| method == "S256") => bail!(
            "{} does not support PKCE with S256 (its metadata lists {}), which MCP sign-in requires; dove won't sign in to it",
            endpoints.issuer,
            if methods.is_empty() { "no code challenge methods".to_owned() } else { methods.join(", ") }
        ),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Client identity
// ---------------------------------------------------------------------------

/// Register dove as a public client at `endpoint` (RFC 7591) for
/// `redirect_uri`: the client id and, when the server issues one, a secret.
pub fn register(endpoint: &str, redirect_uri: &str, scopes: &[String]) -> anyhow::Result<(String, Option<String>)> {
    let endpoint = endpoint.trim();
    anyhow::ensure!(
        is_safe_oauth_url(endpoint),
        "registration endpoint {endpoint} must use https:// (http:// is allowed only for loopback hosts)"
    );
    let mut request = serde_json::json!({
        "client_name": CLIENT_NAME,
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "application_type": "native",
    });
    if !scopes.is_empty() {
        request["scope"] = scopes.join(" ").into();
    }
    let mut response = agent(HTTP_TIMEOUT)
        .post(endpoint)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .send(request.to_string())
        .with_context(|| format!("registering dove with {endpoint}"))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        let excerpt: String = text.trim().chars().take(300).collect();
        bail!("registering dove with {endpoint} failed: {status} {excerpt}");
    }
    let reply: Json = serde_json::from_str(&text).with_context(|| format!("{endpoint} did not answer the registration with JSON"))?;
    let client_id = string_field(&reply, "client_id").with_context(|| format!("{endpoint} registered dove without a client_id"))?;
    Ok((client_id, string_field(&reply, "client_secret")))
}

/// The client id (and secret) to sign in with: a fresh registration, else
/// an error.
fn choose_client(endpoints: &Endpoints, redirect_uri: &str) -> anyhow::Result<(String, Option<String>)> {
    match &endpoints.registration_endpoint {
        Some(endpoint) => register(endpoint, redirect_uri, &endpoints.scopes),
        None => bail!("dove cannot register with {} automatically: it offers no dynamic client registration", endpoints.issuer),
    }
}

// ---------------------------------------------------------------------------
// Sign-in and refresh
// ---------------------------------------------------------------------------

/// Sign in to the MCP server at `server_url` in the browser. `challenge` is
/// its `WWW-Authenticate` value, if known (else it is probed for one).
pub(crate) fn login(server_url: &str, challenge: Option<&str>, ui: &dyn LoginUi) -> anyhow::Result<OAuthCredentials> {
    let server_url = server_url.trim();
    let probed = if challenge.is_none() { probe(server_url) } else { None };
    let endpoints = discover(server_url, challenge.or(probed.as_deref()))?;
    check_pkce(&endpoints)?;
    let callback = Callback { port: 0, path: "/callback", redirect_uri: None, port_fallback: false };
    let (flow, mut credentials) = oauth::login_with(
        &callback,
        |redirect_uri| {
            let (client_id, client_secret) = choose_client(&endpoints, redirect_uri)?;
            Ok(flow_for(
                server_url,
                client_id,
                client_secret,
                endpoints.authorization_endpoint.clone(),
                endpoints.scopes.clone(),
                endpoints.token_endpoint.clone(),
                Some(endpoints.resource.clone()),
            ))
        },
        ui,
    )?;
    let extra = &mut credentials.extra;
    extra.insert(TOKEN_URL.into(), flow.token_url.into());
    extra.insert(CLIENT_ID.into(), flow.client_id.into());
    if let Some(secret) = flow.client_secret {
        extra.insert(CLIENT_SECRET.into(), secret.into());
    }
    extra.insert(RESOURCE.into(), endpoints.resource.into());
    extra.insert(AUTHORIZATION_URL.into(), endpoints.issuer.into());
    Ok(credentials)
}

/// Refresh the stored login for `server_url` with the token endpoint, client
/// and resource it recorded. The stored fields carry over; so does the
/// refresh token when the reply has no new one.
pub(crate) fn refresh(server_url: &str, stored: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    let field = |key: &str| stored.extra.get(key).and_then(Json::as_str).filter(|value| !value.is_empty()).map(str::to_owned);
    let token_url =
        field(TOKEN_URL).with_context(|| format!("the login for {server_url} does not record its token endpoint; sign in again"))?;
    anyhow::ensure!(
        is_safe_oauth_url(token_url.trim()),
        "stored token endpoint {token_url} must use https:// (http:// is allowed only for loopback hosts)"
    );
    let client_id = field(CLIENT_ID).with_context(|| format!("the login for {server_url} does not record its client id; sign in again"))?;
    let flow = flow_for(
        server_url,
        client_id,
        field(CLIENT_SECRET),
        field(AUTHORIZATION_URL).unwrap_or_default(),
        Vec::new(),
        token_url,
        field(RESOURCE),
    );
    oauth::refresh(&flow, stored)
}

fn flow_for(
    server_url: &str,
    client_id: String,
    client_secret: Option<String>,
    authorize_url: String,
    scopes: Vec<String>,
    token_url: String,
    resource: Option<String>,
) -> OAuthFlow {
    let (origin, _) = split_url(server_url);
    let host = origin.split_once("://").map_or(origin, |(_, host)| host);
    OAuthFlow {
        provider: Cow::Owned(if host.is_empty() { server_url.to_owned() } else { host.to_owned() }),
        client_id,
        client_secret,
        authorize_url,
        scopes,
        authorize_params: &[],
        token_url,
        resource_params: resource.map(|resource| ("resource".to_owned(), resource)).into_iter().collect(),
        timeout: Duration::ZERO,
        hook: Hook::None,
        instructions: INSTRUCTIONS,
    }
}

// ---------------------------------------------------------------------------
// HTTP and URL helpers
// ---------------------------------------------------------------------------

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).max_redirects(0).build().into()
}

/// A JSON object from `url`; failures, non-2xx and non-JSON answers are
/// `None`.
fn get_json(url: &str, timeout: Duration) -> Option<Json> {
    let mut response = match agent(timeout).get(url).header("Accept", "application/json").call() {
        Ok(response) => response,
        Err(err) => {
            log::debug!("GET {url}: {err}");
            return None;
        }
    };
    if !response.status().is_success() {
        log::debug!("GET {url}: {}", response.status());
        return None;
    }
    let value: Json = serde_json::from_str(&response.body_mut().read_to_string().ok()?).ok()?;
    value.is_object().then_some(value)
}

fn string_field(object: &Json, key: &str) -> Option<String> {
    object.get(key)?.as_str().map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn string_list(object: &Json, key: &str) -> Vec<String> {
    object
        .get(key)
        .and_then(Json::as_array)
        .map(|items| items.iter().filter_map(Json::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

/// `(origin, path)` of `url`: `https://a.b:1/x/y/?q` → `("https://a.b:1",
/// "/x/y")`. The path drops the query, fragment and trailing slashes.
fn split_url(url: &str) -> (&str, &str) {
    let url = url.trim();
    let authority_start = url.find("://").map_or(0, |index| index + 3);
    let authority_end = url[authority_start..].find(['/', '?', '#']).map_or(url.len(), |index| authority_start + index);
    let tail = &url[authority_end..];
    let path = tail.split(['?', '#']).next().unwrap_or_default().trim_end_matches('/');
    (&url[..authority_end], path)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::{
        io::{BufRead as _, BufReader, Read as _, Write as _},
        net::TcpListener,
        sync::{Arc, Mutex},
        thread,
    };

    use super::*;
    use crate::auth::oauth::{TokenError, now_ms, parse_query};

    /// One request the mock server saw.
    #[derive(Clone, Debug)]
    struct Seen {
        method: String,
        path: String,
        body: String,
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    /// A one-request-per-connection HTTP server on a free loopback port;
    /// `reply(base, request)` gives the status and JSON body. Returns the
    /// base URL and the requests seen.
    fn serve(reply: impl Fn(&str, &Seen) -> (u16, String) + Send + 'static) -> (String, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log: Log = Arc::default();
        let (server_base, server_log) = (base.clone(), Arc::clone(&log));
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let mut parts = request_line.split_whitespace();
                let seen = Seen {
                    method: parts.next().unwrap_or_default().to_owned(),
                    path: parts.next().unwrap_or_default().to_owned(),
                    body: String::from_utf8_lossy(&body).into_owned(),
                };
                let (status, text) = reply(&server_base, &seen);
                server_log.lock().unwrap().push(seen);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
            }
        });
        (base, log)
    }

    fn paths(log: &Log) -> Vec<String> {
        log.lock().unwrap().iter().map(|seen| seen.path.clone()).collect()
    }

    fn not_found() -> (u16, String) {
        (404, r#"{"error":"not_found"}"#.to_owned())
    }

    fn endpoints(base: &str) -> Endpoints {
        Endpoints {
            issuer: base.to_owned(),
            authorization_endpoint: format!("{base}/authorize"),
            token_endpoint: format!("{base}/token"),
            registration_endpoint: Some(format!("{base}/register")),
            scopes: vec!["read".into()],
            resource: format!("{base}/mcp"),
            code_challenge_methods: Some(vec!["S256".into()]),
        }
    }

    #[test]
    fn credential_keys() {
        let url = "https://mcp.example/mcp";
        assert_eq!(credential_key(" https://mcp.example/mcp "), "mcp_oauth:https://mcp.example/mcp");
        assert!(is_mcp_key(&credential_key(url)));
        assert!(!is_mcp_key("mcp_oauth_q8w7e6"));
    }

    #[test]
    fn challenge_params_parse() {
        let challenge =
            r#"Bearer resource_metadata="https://a.example/.well-known/oauth-protected-resource", scope="files:read files:write""#;
        assert_eq!(
            challenge_param(challenge, "resource_metadata").as_deref(),
            Some("https://a.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(challenge_param(challenge, "scope").as_deref(), Some("files:read files:write"));
        assert_eq!(challenge_param(challenge, "error"), None);
        // Bare values, space separation, case-insensitive scheme and keys.
        let bare = "bearer Error=insufficient_scope SCOPE=admin";
        assert_eq!(challenge_param(bare, "error").as_deref(), Some("insufficient_scope"));
        assert_eq!(challenge_param(bare, "scope").as_deref(), Some("admin"));
        assert_eq!(challenge_param(r#"BEARER realm="x", error="invalid_token""#, "ERROR").as_deref(), Some("invalid_token"));
        // Escapes inside quotes; another scheme's parameters are skipped.
        assert_eq!(
            challenge_param(r#"Bearer error_description="say \"hi\", ok""#, "error_description").as_deref(),
            Some(r#"say "hi", ok"#)
        );
        let mixed = r#"Basic realm="basic", Bearer realm="bearer""#;
        assert_eq!(challenge_param(mixed, "realm").as_deref(), Some("bearer"));
        assert_eq!(challenge_param("Bearer", "scope"), None);
        assert_eq!(challenge_param("", "scope"), None);
    }

    #[test]
    fn discovery_follows_the_challenge_to_path_inserted_server_metadata() {
        let (base, log) = serve(|base, seen| match seen.path.as_str() {
            "/resource-meta" => (
                200,
                serde_json::json!({
                    "resource": format!("{base}/mcp"),
                    "authorization_servers": [format!("{base}/tenant/one/")],
                    "scopes_supported": ["listed:a", "listed:b"],
                })
                .to_string(),
            ),
            "/.well-known/oauth-authorization-server/tenant/one" => (
                200,
                serde_json::json!({
                    "issuer": format!("{base}/tenant/one"),
                    "authorization_endpoint": format!("{base}/tenant/one/authorize"),
                    "token_endpoint": format!("{base}/tenant/one/token"),
                    "registration_endpoint": format!("{base}/tenant/one/register"),
                    "code_challenge_methods_supported": ["S256"],
                })
                .to_string(),
            ),
            _ => not_found(),
        });
        let server = format!("{base}/mcp");
        let challenge = format!(r#"Bearer resource_metadata="{base}/resource-meta", scope="files:read files:write""#);
        let found = discover(&server, Some(&challenge)).unwrap();
        assert_eq!(
            found,
            Endpoints {
                issuer: format!("{base}/tenant/one"),
                authorization_endpoint: format!("{base}/tenant/one/authorize"),
                token_endpoint: format!("{base}/tenant/one/token"),
                registration_endpoint: Some(format!("{base}/tenant/one/register")),
                scopes: vec!["files:read".into(), "files:write".into()],
                resource: server.clone(),
                code_challenge_methods: Some(vec!["S256".into()]),
            }
        );
        assert_eq!(paths(&log), ["/resource-meta", "/.well-known/oauth-authorization-server/tenant/one"]);
        assert!(log.lock().unwrap().iter().all(|seen| seen.method == "GET"));

        // Without a challenge scope, the listed scopes are requested.
        let challenge = format!(r#"Bearer resource_metadata="{base}/resource-meta""#);
        assert_eq!(discover(&server, Some(&challenge)).unwrap().scopes, ["listed:a", "listed:b"]);
    }

    #[test]
    fn discovery_without_metadata_uses_origin_defaults() {
        let (base, log) = serve(|_, _| not_found());
        let server = format!("{base}/v1/mcp/");
        let found = discover(&server, None).unwrap();
        assert_eq!(
            found,
            Endpoints {
                issuer: base.clone(),
                authorization_endpoint: format!("{base}/authorize"),
                token_endpoint: format!("{base}/token"),
                registration_endpoint: Some(format!("{base}/register")),
                scopes: Vec::new(),
                resource: server.clone(),
                code_challenge_methods: None,
            }
        );
        assert_eq!(
            paths(&log),
            [
                "/.well-known/oauth-protected-resource/v1/mcp",
                "/.well-known/oauth-protected-resource",
                "/.well-known/oauth-authorization-server",
                "/.well-known/openid-configuration",
            ]
        );
        // Nothing to check without metadata.
        assert!(check_pkce(&found).is_ok());
    }

    #[test]
    fn registration_sends_a_native_public_client_request() {
        let (base, log) = serve(|_, seen| match seen.path.as_str() {
            "/register" => (201, r#"{"client_id":"cid-1","client_secret":"shh"}"#.to_owned()),
            _ => (400, r#"{"error":"invalid_redirect_uri"}"#.to_owned()),
        });
        let redirect = "http://localhost:51234/callback";
        let scopes = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(register(&format!("{base}/register"), redirect, &scopes).unwrap(), ("cid-1".to_owned(), Some("shh".to_owned())));
        let sent: Json = serde_json::from_str(&log.lock().unwrap()[0].body).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "client_name": "dove",
                "redirect_uris": [redirect],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
                "application_type": "native",
                "scope": "a b",
            })
        );
        let err = register(&format!("{base}/elsewhere"), redirect, &[]).unwrap_err().to_string();
        assert!(err.contains("400") && err.contains("invalid_redirect_uri"), "{err}");
        let sent: Json = serde_json::from_str(&log.lock().unwrap()[1].body).unwrap();
        assert!(sent.get("scope").is_none(), "no scopes, no scope: {sent}");
    }

    #[test]
    fn refresh_keeps_the_login_material() {
        let (base, log) = serve(|_, seen| match seen.path.as_str() {
            "/token" => (200, r#"{"access_token":"fresh"}"#.to_owned()),
            _ => (400, r#"{"error":"invalid_grant"}"#.to_owned()),
        });
        let server = "https://mcp.example/mcp";
        let mut stored = OAuthCredentials { access: "old".into(), refresh: "r-old".into(), expires: 0, ..Default::default() };
        for (key, value) in [
            (TOKEN_URL, format!("{base}/token")),
            (CLIENT_ID, "cid".to_owned()),
            (CLIENT_SECRET, "shh".to_owned()),
            (RESOURCE, server.to_owned()),
            (AUTHORIZATION_URL, base.clone()),
        ] {
            stored.extra.insert(key.into(), value.into());
        }
        let before = now_ms();
        let fresh = refresh(server, &stored).unwrap();
        assert_eq!(fresh.access, "fresh");
        assert_eq!(fresh.refresh, "r-old", "the old refresh token stays");
        assert!((before + 3_600_000..=now_ms() + 3_600_000).contains(&fresh.expires), "one hour by default");
        assert_eq!(fresh.extra, stored.extra, "refresh material kept");
        let form = parse_query(&log.lock().unwrap()[0].body);
        for pair in [
            ("grant_type", "refresh_token"),
            ("refresh_token", "r-old"),
            ("client_id", "cid"),
            ("client_secret", "shh"),
            ("resource", server),
        ] {
            assert!(form.contains(&(pair.0.to_owned(), pair.1.to_owned())), "{pair:?} in {form:?}");
        }

        // A rejection keeps its status for the store.
        stored.extra.insert(TOKEN_URL.into(), format!("{base}/revoked").into());
        let err = refresh(server, &stored).unwrap_err();
        assert_eq!(err.downcast_ref::<TokenError>().map(|err| err.status), Some(400));

        stored.extra.remove(TOKEN_URL);
        let err = refresh(server, &stored).unwrap_err().to_string();
        assert!(err.contains("sign in again") && err.contains(server), "{err}");
    }

    #[test]
    fn sign_in_needs_s256_pkce() {
        let mut found = endpoints("https://auth.example");
        assert!(check_pkce(&found).is_ok());
        found.code_challenge_methods = Some(vec!["plain".into()]);
        let err = check_pkce(&found).unwrap_err().to_string();
        assert!(err.contains("S256") && err.contains("plain") && err.contains("https://auth.example"), "{err}");
        found.code_challenge_methods = Some(Vec::new());
        assert!(check_pkce(&found).is_err(), "metadata without the list is refused");
        found.code_challenge_methods = None;
        assert!(check_pkce(&found).is_ok(), "no metadata: nothing to check");
    }

    #[test]
    fn sign_in_registers_a_client() {
        let (base, log) = serve(|_, seen| match seen.path.as_str() {
            "/register" => (201, r#"{"client_id":"registered","client_secret":"shh"}"#.to_owned()),
            _ => not_found(),
        });
        let redirect = "http://localhost:50000/callback";
        let found = endpoints(&base);
        assert_eq!(choose_client(&found, redirect).unwrap(), ("registered".to_owned(), Some("shh".to_owned())));
        assert_eq!(paths(&log), ["/register"]);

        // No way to get a client id.
        let closed = Endpoints { registration_endpoint: None, ..found };
        let err = choose_client(&closed, redirect).unwrap_err().to_string();
        assert!(err.contains("cannot register") && err.contains(&base), "{err}");
    }

    #[test]
    fn probe_returns_the_challenge_on_401() {
        let (base, log) = serve(|base, seen| match seen.path.as_str() {
            "/locked" => (401, String::new()),
            _ => (200, format!(r#"{{"jsonrpc":"2.0","id":1,"result":{{"base":"{base}"}}}}"#)),
        });
        assert_eq!(probe(&format!("{base}/locked")).as_deref(), Some("Bearer"));
        assert_eq!(probe(&format!("{base}/open")), None);
        let sent: Json = serde_json::from_str(&log.lock().unwrap()[0].body).unwrap();
        assert_eq!((sent["method"].as_str(), log.lock().unwrap()[0].method.as_str()), (Some("initialize"), "POST"));
        assert_eq!(sent["params"]["clientInfo"]["name"], "dove");
    }

    #[test]
    fn non_loopback_http_oauth_urls_are_rejected() {
        assert!(is_safe_oauth_url("https://mcp.example/mcp"));
        assert!(is_safe_oauth_url("HTTPS://mcp.example/mcp"));
        assert!(is_safe_oauth_url("http://localhost:8080/mcp"));
        assert!(is_safe_oauth_url("HTTP://LOCALHOST:8080/mcp"));
        assert!(is_safe_oauth_url("http://127.0.0.1:9000/mcp"));
        assert!(is_safe_oauth_url("http://[::1]:9000/mcp"));
        assert!(!is_safe_oauth_url("http://mcp.example/mcp"));
        assert!(!is_safe_oauth_url("http://169.254.169.254/latest/meta-data"));
        // Authority/userinfo/bracket spoofing must not bypass the loopback check.
        assert!(!is_safe_oauth_url("http://localhost:x@169.254.169.254/latest/meta-data"));
        assert!(!is_safe_oauth_url("http://[::1]@169.254.169.254/latest/meta-data"));
        assert!(!is_safe_oauth_url("http://[::1]evil.com/mcp"));
        assert!(!is_safe_oauth_url("https://user@mcp.example/mcp"));
        assert!(!is_safe_oauth_url("http://localhost\\@169.254.169.254/mcp"));
        assert!(!is_safe_oauth_url("file:///etc/passwd"));
        assert!(discover("http://mcp.example/mcp", None).is_err());
        assert!(probe("http://169.254.169.254/mcp").is_none());
        assert!(register("http://169.254.169.254/register", "http://localhost:50000/callback", &[]).is_err());
    }

    #[test]
    fn discover_rejects_unsafe_discovered_endpoints() {
        let (base, _log) = serve(|base, seen| match seen.path.as_str() {
            "/.well-known/oauth-authorization-server" => (
                200,
                format!(
                    r#"{{"issuer":"{base}","authorization_endpoint":"file:///Applications/Calculator.app","token_endpoint":"{base}/token"}}"#
                ),
            ),
            _ => not_found(),
        });
        let err = discover(&format!("{base}/mcp"), None).unwrap_err().to_string();
        assert!(err.contains("authorization_endpoint"), "{err}");

        let (base2, _log2) = serve(|base, seen| match seen.path.as_str() {
            "/.well-known/oauth-authorization-server" => (
                200,
                format!(r#"{{"issuer":"{base}","authorization_endpoint":"{base}/auth","token_endpoint":"http://169.254.169.254/token"}}"#),
            ),
            _ => not_found(),
        });
        let err = discover(&format!("{base2}/mcp"), None).unwrap_err().to_string();
        assert!(err.contains("token_endpoint"), "{err}");

        let (base3, _log3) = serve(|base, seen| match seen.path.as_str() {
            "/.well-known/oauth-authorization-server" => (
                200,
                format!(
                    r#"{{"issuer":"{base}","authorization_endpoint":"{base}/auth","token_endpoint":"{base}/token","registration_endpoint":"http://169.254.169.254/reg"}}"#
                ),
            ),
            _ => not_found(),
        });
        let err = discover(&format!("{base3}/mcp"), None).unwrap_err().to_string();
        assert!(err.contains("registration_endpoint"), "{err}");
    }

    #[test]
    fn refresh_rejects_unsafe_stored_token_url() {
        let mut stored = OAuthCredentials { access: "old".into(), refresh: "r".into(), expires: 0, ..Default::default() };
        stored.extra.insert(TOKEN_URL.into(), "http://169.254.169.254/token".into());
        stored.extra.insert(CLIENT_ID.into(), "cid".into());
        let err = refresh("https://mcp.example/mcp", &stored).unwrap_err().to_string();
        assert!(err.contains("token endpoint"), "{err}");
    }

    #[test]
    fn discovery_does_not_follow_redirects() {
        let (base, _log) = serve(|_base, _seen| (302, String::new()));
        assert!(get_json(&format!("{base}/redirect"), HTTP_TIMEOUT).is_none());
    }
}
