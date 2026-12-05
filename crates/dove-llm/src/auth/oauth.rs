//! The OAuth authorization-code flow:
//!
//! 1. A state (hex, UUID, or none for providers that never echo one) and,
//!    unless the flow opts out (Z.AI), PKCE (S256, a 96-byte verifier).
//! 2. Where the browser lands ([`CallbackSpec`]): a loopback listener on the
//!    flow's port and host (`localhost` binds IPv4 and IPv6), falling back to
//!    a random port where the provider allows it; or no listener for
//!    redirects that never reach this machine (`vscode://`, `zcode://`).
//!    A native handler can catch some of those redirects while the login
//!    waits ([`super::scheme`]).
//! 3. The authorization URL goes to [`LoginUi::open_url`]; at the same time
//!    [`LoginUi::prompt_paste`] accepts the final redirect URL or the code,
//!    for browsers that can't reach this machine. First valid answer wins.
//! 4. The code is exchanged at the token endpoint and the response
//!    projected onto [`OAuthCredentials`].
//!
//! [`run_callback_flow`] is steps 1–3 with the authorize URL and exchange
//! supplied by the caller: the catalog-driven engine (`super::oauth_code`),
//! MCP servers' logins ([`login_with`] with an [`OAuthFlow`]) and bespoke
//! hooks (Snowflake, Windsurf). ChatGPT's device login exchanges its code
//! through [`exchange`].
//!
//! Refresh uses the same token endpoint with `grant_type=refresh_token`;
//! stored credentials refresh 60 s before they expire
//! ([`REFRESH_SKEW_MS`]).

use std::{
    borrow::Cow,
    fmt,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{LoginUi, openai_codex};
use crate::types::Json;

/// Stored credentials refresh this long before they expire.
pub const REFRESH_SKEW_MS: i64 = 60_000;
/// How long a login waits for the browser's callback.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_TOKEN_TIMEOUT: Duration = Duration::from_secs(30);

/// A stored OAuth login (`auth_credentials.data`): `access`, `refresh`,
/// `expires` (Unix ms), identity fields, and any other field (kept as is).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthCredentials {
    pub access: String,
    #[serde(default)]
    pub refresh: String,
    #[serde(deserialize_with = "millis")]
    pub expires: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Json>,
}

/// Tokens never reach logs.
impl fmt::Debug for OAuthCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthCredentials")
            .field("access", &"<redacted>")
            .field("refresh", &if self.refresh.is_empty() { "" } else { "<redacted>" })
            .field("expires", &self.expires)
            .field("email", &self.email)
            .field("account_id", &self.account_id)
            .field("org_id", &self.org_id)
            .finish_non_exhaustive()
    }
}

/// `expires` may be stored as a JSON number that is a float.
fn millis<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    let value = f64::deserialize(deserializer)?;
    Ok(value.clamp(i64::MIN as f64, i64::MAX as f64) as i64)
}

impl OAuthCredentials {
    /// Expired, or expiring within [`REFRESH_SKEW_MS`].
    pub fn needs_refresh(&self, now_ms: i64) -> bool {
        self.expires <= now_ms.saturating_add(REFRESH_SKEW_MS)
    }

    /// The identity a login is keyed by: `email:` (else `account:`), plus
    /// `|org:` for org-scoped providers (one email can hold several
    /// subscriptions).
    pub fn identity(&self) -> Option<String> {
        fn nonempty(value: &Option<String>) -> Option<&str> {
            value.as_deref().map(str::trim).filter(|value| !value.is_empty())
        }
        let base = nonempty(&self.email)
            .map(|email| format!("email:{}", email.to_lowercase()))
            .or_else(|| nonempty(&self.account_id).map(|account| format!("account:{account}")))
            .or_else(|| nonempty(&self.project_id).map(|project| format!("project:{project}")));
        let org = nonempty(&self.org_id).map(|org| format!("org:{org}"));
        match (base, org) {
            (Some(base), Some(org)) => Some(format!("{base}|{org}")),
            (base, org) => base.or(org),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Login,
    Refresh,
}

/// Where the provider redirects the browser.
#[derive(Clone, Debug)]
pub(crate) struct Callback {
    /// `0` picks a free port.
    pub port: u16,
    pub path: &'static str,
    /// Advertised verbatim instead of `http://localhost:{port}{path}`.
    pub redirect_uri: Option<&'static str>,
    /// Another port when `port` is taken (only where the provider accepts
    /// any loopback redirect).
    pub port_fallback: bool,
}

/// The provider-specific step after an exchange or refresh.
#[derive(Clone, Debug)]
pub(crate) enum Hook {
    /// Account, email and plan from the ChatGPT JWT claims.
    CodexProfile,
    /// Nothing more (MCP servers); a response without `expires_in` lasts an
    /// hour.
    None,
}

/// One provider's login and refresh rules.
#[derive(Clone, Debug)]
pub(crate) struct OAuthFlow {
    pub provider: Cow<'static, str>,
    pub client_id: String,
    /// A confidential client's secret (dynamically registered MCP clients).
    pub client_secret: Option<String>,
    pub authorize_url: String,
    pub scopes: Vec<String>,
    pub authorize_params: &'static [(&'static str, &'static str)],
    pub token_url: String,
    /// Sent on the authorization URL, the exchange and every refresh (the
    /// RFC 8707 `resource` of an MCP server).
    pub resource_params: Vec<(String, String)>,
    pub timeout: Duration,
    pub hook: Hook,
    /// Shown with the paste prompt.
    pub instructions: &'static str,
}

/// A token endpoint answered with an error status.
#[derive(Debug)]
pub struct TokenError {
    pub status: u16,
    pub message: String,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TokenError {}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// PKCE verifier and S256 challenge.
pub(crate) struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> Self {
        let mut bytes = [0u8; 96];
        rand::rng().fill_bytes(&mut bytes);
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = challenge(&verifier);
        Self { verifier, challenge }
    }
}

pub(crate) fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_state() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A random (v4) UUID, the state format Devin's CLI uses.
pub(crate) fn uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The OAuth `state` a flow sends (the rule's `state`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StateMode {
    /// 16 random bytes, hex.
    #[default]
    Hex,
    /// No state at all: OpenRouter never echoes one, so none is checked.
    None,
    Uuid,
}

impl StateMode {
    fn generate(self) -> String {
        match self {
            Self::Hex => random_state(),
            Self::None => String::new(),
            Self::Uuid => uuid_v4(),
        }
    }
}

/// Where and how a flow receives its redirect: [`Callback`] plus the bind
/// host, manual-only redirects (`vscode://`, `zcode://`) and the native
/// scheme receiver.
#[derive(Clone, Debug)]
pub(crate) struct CallbackSpec {
    /// `0` picks a free port.
    pub port: u16,
    pub path: String,
    /// `localhost` binds both loopback families; anything else (Devin's
    /// `127.0.0.1`) binds just that address and appears in the redirect.
    pub hostname: String,
    /// Advertised verbatim instead of `http://{hostname}:{port}{path}`.
    pub redirect_uri: Option<String>,
    pub port_fallback: bool,
    /// No listener: the redirect never reaches this machine's loopback, so
    /// the user pastes it (or the native receiver catches it).
    pub manual_only: bool,
    /// Listen for a custom-scheme redirect while the login waits ([`super::scheme`]).
    pub native_scheme: bool,
}

impl CallbackSpec {
    pub fn loopback(port: u16, path: &str) -> Self {
        Self {
            port,
            path: path.to_owned(),
            hostname: "localhost".to_owned(),
            redirect_uri: None,
            port_fallback: false,
            manual_only: false,
            native_scheme: false,
        }
    }

    fn fixed_redirect(&self) -> String {
        self.redirect_uri.clone().unwrap_or_else(|| format!("http://{}:{}{}", self.hostname, self.port, self.path))
    }
}

impl From<&Callback> for CallbackSpec {
    fn from(callback: &Callback) -> Self {
        Self {
            redirect_uri: callback.redirect_uri.map(str::to_owned),
            port_fallback: callback.port_fallback,
            ..Self::loopback(callback.port, callback.path)
        }
    }
}

/// `application/x-www-form-urlencoded`, as `URLSearchParams` writes it.
pub(crate) fn form_encode<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = String::new();
    for (index, (key, value)) in pairs.into_iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        encode_component(&mut out, key);
        out.push('=');
        encode_component(&mut out, value);
    }
    out
}

fn encode_component(out: &mut String, text: &str) {
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => out.push(byte as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
}

/// Decode a query string (`a=b&c=d`, `+` as space, `%XX`).
pub(crate) fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode_component(key), decode_component(value))
        })
        .collect()
}

fn decode_component(text: &str) -> String {
    let hex = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let escaped = (byte == b'%')
            .then(|| Some(hex(*bytes.get(index + 1)?)? << 4 | hex(*bytes.get(index + 2)?)?))
            .flatten();
        match (byte, escaped) {
            (_, Some(decoded)) => {
                out.push(decoded);
                index += 3;
                continue;
            }
            (b'+', None) => out.push(b' '),
            (byte, None) => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_value<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
}

/// A pasted redirect URL, query string or `code#state`: `(code, state)`.
pub(crate) fn parse_callback_input(input: &str) -> Option<(String, Option<String>)> {
    let value = input.trim();
    if value.is_empty() {
        return None;
    }
    let from_query = |query: &str| {
        let pairs = parse_query(query);
        let code = query_value(&pairs, "code")?.to_owned();
        Some((code, query_value(&pairs, "state").map(str::to_owned)))
    };
    if value.contains("://") {
        let query = value.split_once('?')?.1;
        return from_query(query.split('#').next().unwrap_or(query));
    }
    if value.contains("code=") {
        return from_query(value.trim_start_matches(['?', '#']));
    }
    let (code, state) = match value.split_once('#') {
        Some((code, state)) => (code, Some(state.to_owned()).filter(|state| !state.is_empty())),
        None => (value, None),
    };
    (!code.is_empty()).then(|| (code.to_owned(), state))
}

/// The browser authorization URL.
pub(crate) fn authorize_url(flow: &OAuthFlow, state: &str, redirect_uri: &str, challenge: &str) -> String {
    let scope = flow.scopes.join(" ");
    let mut pairs = vec![("client_id", flow.client_id.as_str()), ("response_type", "code"), ("redirect_uri", redirect_uri)];
    if !scope.is_empty() {
        pairs.push(("scope", scope.as_str()));
    }
    pairs.extend([("code_challenge", challenge), ("code_challenge_method", "S256"), ("state", state)]);
    pairs.extend(flow.authorize_params.iter().copied());
    pairs.extend(flow.resource_params.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let separator = if flow.authorize_url.contains('?') { '&' } else { '?' };
    format!("{}{separator}{}", flow.authorize_url, form_encode(pairs))
}

enum Outcome {
    Code { code: String, state: String },
    Denied(String),
    Cancelled,
}

/// The browser login, with the flow built once the callback listener knows
/// its redirect URI (dynamic client registration needs it). Returns the flow
/// it ran with.
pub(crate) fn login_with(
    callback: &Callback,
    make_flow: impl FnOnce(&str) -> anyhow::Result<OAuthFlow>,
    ui: &dyn LoginUi,
) -> anyhow::Result<(OAuthFlow, OAuthCredentials)> {
    let pkce = Pkce::new();
    let built = std::cell::OnceCell::new();
    let credentials = run_callback_flow(
        &CallbackSpec::from(callback),
        StateMode::Hex,
        ui,
        |state, redirect_uri| {
            let flow = built.get_or_init(|| make_flow(redirect_uri)).as_ref().map_err(|err| anyhow::anyhow!("{err:#}"))?;
            Ok((authorize_url(flow, state, redirect_uri, &pkce.challenge), flow.instructions.to_owned()))
        },
        |code, _state, redirect_uri| {
            let flow = built.get().and_then(|flow| flow.as_ref().ok()).context("the OAuth flow was never built")?;
            exchange(flow, code, redirect_uri, &pkce.verifier)
        },
    )?;
    let flow = built.into_inner().context("the OAuth flow was never built")??;
    Ok((flow, credentials))
}

/// The callback flow: the redirect target (a loopback listener, the native
/// scheme receiver, or neither), the authorization URL from
/// `authorize(state, redirect_uri)` → `(url, paste instructions)`, the
/// browser, a paste prompt racing the callback, then
/// `exchange(code, state, redirect_uri)`.
pub(crate) fn run_callback_flow<T>(
    callback: &CallbackSpec,
    state_mode: StateMode,
    ui: &dyn LoginUi,
    authorize: impl FnOnce(&str, &str) -> anyhow::Result<(String, String)>,
    exchange: impl FnOnce(&str, &str, &str) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let state = state_mode.generate();
    let server = if callback.manual_only { None } else { Some(CallbackServer::bind(callback)?) };
    let redirect_uri = match (&server, &callback.redirect_uri) {
        (_, Some(fixed)) => fixed.clone(),
        (Some(server), None) => format!("http://{}:{}{}", callback.hostname, server.port, callback.path),
        (None, None) => callback.fixed_redirect(),
    };
    let outcome = {
        let receiver = native_receiver(callback, &redirect_uri, ui);
        let (url, instructions) = authorize(&state, &redirect_uri)?;
        let done = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel();
        thread::scope(|scope| {
            let (state, done, redirect) = (state.as_str(), &done, redirect_uri.as_str());
            if let Some(server) = &server {
                let server_tx = tx.clone();
                scope.spawn(move || server.serve(&callback.path, state, done, &server_tx));
            }
            if let Some(receiver) = &receiver {
                let native_tx = tx.clone();
                scope.spawn(move || wait_native(receiver, redirect, state, done, &native_tx));
            }
            ui.open_url(&url);
            ui.progress(if server.is_some() || receiver.is_some() {
                "Waiting for browser authentication..."
            } else {
                "Waiting for the pasted authorization code..."
            });
            let paste_tx = tx.clone();
            let instructions = instructions.as_str();
            scope.spawn(move || paste_loop(ui, instructions, state, done, &paste_tx));
            drop(tx);
            let outcome = rx.recv_timeout(LOGIN_TIMEOUT);
            done.store(true, Ordering::SeqCst);
            ui.dismiss_prompt();
            outcome
        })
    };
    let (code, returned_state) = match outcome {
        Ok(Outcome::Code { code, state }) => (code, state),
        Ok(Outcome::Denied(message)) => bail!("{message}"),
        Ok(Outcome::Cancelled) | Err(mpsc::RecvTimeoutError::Disconnected) => bail!("login cancelled"),
        Err(mpsc::RecvTimeoutError::Timeout) => bail!("login timed out after {} minutes", LOGIN_TIMEOUT.as_secs() / 60),
    };
    let state = if returned_state.is_empty() { state } else { returned_state };
    ui.progress("Exchanging authorization code for tokens...");
    exchange(&code, &state, &redirect_uri)
}

/// The custom-scheme receiver for a `native_scheme` flow; setup failures
/// leave the paste prompt as the way in.
fn native_receiver(callback: &CallbackSpec, redirect_uri: &str, ui: &dyn LoginUi) -> Option<super::scheme::SchemeReceiver> {
    if !callback.native_scheme {
        return None;
    }
    let scheme = redirect_uri.split_once("://")?.0;
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    match super::scheme::SchemeReceiver::start(scheme) {
        Ok(receiver) => receiver,
        Err(err) => {
            let warning = format!("Couldn't catch the {scheme}:// callback ({err:#}); paste the redirect URL instead");
            log::warn!("{warning}");
            ui.progress(&warning);
            None
        }
    }
}

fn wait_native(
    receiver: &super::scheme::SchemeReceiver,
    redirect_uri: &str,
    state: &str,
    done: &AtomicBool,
    tx: &mpsc::Sender<Outcome>,
) {
    while !done.load(Ordering::SeqCst) {
        if let Some(url) = receiver.take() {
            // On Linux the desktop may deliver a stale redirect while a new
            // login is waiting. Ignore callbacks from a different attempt.
            let outcome = match parse_native_callback(&url, redirect_uri, state) {
                Ok(outcome) => outcome,
                Err(_) if cfg!(target_os = "linux") => continue,
                Err(reason) => Outcome::Denied(reason.into()),
            };
            let _ = tx.send(outcome);
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// A native callback: it must target the advertised redirect and carry our
/// state; `authCode` counts as `code`.
fn parse_native_callback(url: &str, redirect_uri: &str, state: &str) -> Result<Outcome, &'static str> {
    let target = |url: &str| -> String {
        let base = url.split(['?', '#']).next().unwrap_or(url);
        base.to_ascii_lowercase()
    };
    if target(url) != target(redirect_uri) {
        return Err("The OAuth application returned an unexpected callback target");
    }
    let query = url.split_once('?').map_or("", |(_, query)| query.split('#').next().unwrap_or(query));
    let pairs = parse_query(query);
    let returned = query_value(&pairs, "state").unwrap_or("");
    if !state.is_empty() && returned != state {
        return Err("State mismatch; possible CSRF attempt");
    }
    if let Some(error) = query_value(&pairs, "error").filter(|error| !error.is_empty()) {
        let description = query_value(&pairs, "error_description").filter(|text| !text.is_empty()).unwrap_or(error);
        return Ok(Outcome::Denied(format!("Authorization failed: {description}")));
    }
    Ok(match query_value(&pairs, "code").or_else(|| query_value(&pairs, "authCode")).filter(|code| !code.is_empty()) {
        Some(code) => Outcome::Code { code: code.to_owned(), state: returned.to_owned() },
        None => Outcome::Denied("The OAuth application's callback has no authorization code".into()),
    })
}

fn paste_loop(ui: &dyn LoginUi, instructions: &str, state: &str, done: &AtomicBool, tx: &mpsc::Sender<Outcome>) {
    let mut message = instructions.to_owned();
    while !done.load(Ordering::SeqCst) {
        let Some(input) = ui.prompt_paste(&message) else {
            let _ = tx.send(Outcome::Cancelled);
            return;
        };
        match parse_callback_input(&input) {
            Some((code, pasted_state))
                if state.is_empty() || pasted_state.as_deref().is_none_or(|pasted| pasted == state) =>
            {
                let _ = tx.send(Outcome::Code { code, state: pasted_state.unwrap_or_default() });
                return;
            }
            _ => message = "That isn't the redirect URL or an authorization code. Paste the final redirect URL or the code:".into(),
        }
    }
}

/// The loopback listener the provider redirects to.
struct CallbackServer {
    listeners: Vec<TcpListener>,
    port: u16,
}

impl CallbackServer {
    fn bind(callback: &CallbackSpec) -> anyhow::Result<Self> {
        match Self::bind_port(&callback.hostname, callback.port) {
            Ok(server) => Ok(server),
            Err(err) if callback.port != 0 && callback.port_fallback && callback.redirect_uri.is_none() => {
                log::info!("OAuth callback port {} unavailable ({err}); using a random port", callback.port);
                Self::bind_port(&callback.hostname, 0)
            }
            Err(err) => Err(err).with_context(|| {
                format!(
                    "OAuth callback port {} is in use; the provider only accepts that redirect, so free the port and retry",
                    callback.port
                )
            }),
        }
    }

    /// `localhost` resolves to both loopback families; bind both so the
    /// browser's choice doesn't matter. An explicit address binds only that
    /// one.
    fn bind_port(hostname: &str, port: u16) -> anyhow::Result<Self> {
        let first = match hostname {
            "localhost" | "" => Ipv4Addr::LOCALHOST.into(),
            "[::1]" | "::1" => Ipv6Addr::LOCALHOST.into(),
            other => other.parse().with_context(|| format!("OAuth callback host {other} isn't an IP address"))?,
        };
        let first = TcpListener::bind(SocketAddr::new(first, port))?;
        let port = first.local_addr()?.port();
        let mut listeners = vec![first];
        if matches!(hostname, "localhost" | "")
            && let Ok(v6) = TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port)))
        {
            listeners.push(v6);
        }
        for listener in &listeners {
            listener.set_nonblocking(true)?;
        }
        Ok(Self { listeners, port })
    }

    fn serve(&self, path: &str, state: &str, done: &AtomicBool, tx: &mpsc::Sender<Outcome>) {
        while !done.load(Ordering::SeqCst) {
            let mut idle = true;
            for listener in &self.listeners {
                if let Ok((stream, _)) = listener.accept() {
                    idle = false;
                    if let Some(outcome) = handle_callback(stream, path, state) {
                        let _ = tx.send(outcome);
                    }
                }
            }
            if idle {
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// Answer one browser request; `Some` when it settles the login. An empty
/// `state` (a flow without one) accepts any.
fn handle_callback(mut stream: TcpStream, path: &str, state: &str) -> Option<Outcome> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    loop {
        let mut header = String::new();
        match reader.read_line(&mut header) {
            Ok(0) | Err(_) => break,
            Ok(_) if header.trim().is_empty() => break,
            Ok(_) => {}
        }
    }
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let (request_path, query) = target.split_once('?').unwrap_or((target, ""));
    if request_path != path {
        respond(&mut stream, "404 Not Found", "Not Found");
        return None;
    }
    let pairs = parse_query(query);
    let returned_state = query_value(&pairs, "state").unwrap_or("");
    let error = query_value(&pairs, "error").filter(|error| !error.is_empty());
    let state_ok = state.is_empty() || returned_state == state;
    let (status, page, outcome) = if let Some(error) = error {
        let description = query_value(&pairs, "error_description").filter(|text| !text.is_empty()).unwrap_or(error);
        let message = format!("Authorization failed: {description}");
        // Only a redirect carrying our state came from the real flow; any
        // local process could forge the others.
        let outcome = state_ok.then(|| Outcome::Denied(message.clone()));
        ("500 Internal Server Error", message, outcome)
    } else if let Some(code) = query_value(&pairs, "code").filter(|code| !code.is_empty()) {
        if state_ok {
            let outcome = Outcome::Code { code: code.to_owned(), state: returned_state.to_owned() };
            ("200 OK", "Signed in. You can close this tab and return to dove.".to_owned(), Some(outcome))
        } else {
            ("500 Internal Server Error", "State mismatch; possible CSRF attempt.".to_owned(), None)
        }
    } else {
        ("500 Internal Server Error", "Missing authorization code.".to_owned(), None)
    };
    respond(&mut stream, status, &page);
    outcome
}

fn respond(stream: &mut TcpStream, status: &str, message: &str) {
    let escaped = message.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>dove</title></head>\
         <body style=\"font-family:system-ui,sans-serif;margin:4rem auto;max-width:32rem\"><h2>dove</h2><p>{escaped}</p></body></html>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.flush();
}

/// Exchange an authorization code.
pub(crate) fn exchange(flow: &OAuthFlow, code: &str, redirect_uri: &str, verifier: &str) -> anyhow::Result<OAuthCredentials> {
    // Providers may hand back `code#state`.
    let code = code.split_once('#').map_or(code, |(code, _)| code);
    let mut params = vec![
        ("grant_type", "authorization_code"),
        ("client_id", flow.client_id.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    params.extend(flow.client_secret.iter().map(|secret| ("client_secret", secret.as_str())));
    params.extend(flow.resource_params.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let body = post_token(flow, &params, "token exchange")?;
    let mut credentials = map_credentials(flow, &body, None)?;
    run_hook(flow, &mut credentials, &body, Phase::Login, None)?;
    Ok(credentials)
}

/// Refresh `stored`; identity the response omits is kept from `stored`.
pub(crate) fn refresh(flow: &OAuthFlow, stored: &OAuthCredentials) -> anyhow::Result<OAuthCredentials> {
    anyhow::ensure!(!stored.refresh.is_empty(), "the {} login has no refresh token; sign in again", flow.provider);
    let mut params = vec![
        ("grant_type", "refresh_token"),
        ("client_id", flow.client_id.as_str()),
        ("refresh_token", stored.refresh.as_str()),
    ];
    params.extend(flow.client_secret.iter().map(|secret| ("client_secret", secret.as_str())));
    params.extend(flow.resource_params.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let body = post_token(flow, &params, "token refresh")?;
    let mut credentials = map_credentials(flow, &body, Some(stored))?;
    run_hook(flow, &mut credentials, &body, Phase::Refresh, Some(stored))?;
    Ok(credentials)
}

/// POST `params` as a form to the token endpoint.
fn post_token(flow: &OAuthFlow, params: &[(&str, &str)], what: &str) -> anyhow::Result<Json> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(if flow.timeout.is_zero() { DEFAULT_TOKEN_TIMEOUT } else { flow.timeout }))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .post(&flow.token_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(form_encode(params.iter().copied()))
        .with_context(|| format!("{} {what}: requesting {}", flow.provider, flow.token_url))?;
    let status = response.status().as_u16();
    let text = response.body_mut().read_to_string().unwrap_or_default();
    if !(200..300).contains(&status) {
        let excerpt: String = text.trim().chars().take(500).collect();
        return Err(TokenError { status, message: format!("{} {what} failed: {status} {excerpt}", flow.provider) }.into());
    }
    serde_json::from_str(&text).with_context(|| format!("{} {what}: the token endpoint did not answer JSON", flow.provider))
}

fn json_path<'a>(body: &'a Json, path: &str) -> Option<&'a Json> {
    path.split('.').try_fold(body, |value, key| value.get(key))
}

fn string_at(body: &Json, path: Option<&str>) -> Option<String> {
    match json_path(body, path?)? {
        Json::String(text) if !text.is_empty() => Some(text.clone()),
        Json::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The refreshed credentials: access, refresh (else the stored one) and
/// expiry from `expires_in`; the rest of a refreshed login is kept.
fn map_credentials(flow: &OAuthFlow, body: &Json, previous: Option<&OAuthCredentials>) -> anyhow::Result<OAuthCredentials> {
    let Some(access) = string_at(body, Some("access_token")) else {
        bail!("{} token response has no access token", flow.provider);
    };
    let seconds = match body.get("expires_in").and_then(Json::as_f64) {
        Some(seconds) => seconds,
        None if matches!(flow.hook, Hook::None) => 3600.0,
        None => bail!("{} token response has no expires_in", flow.provider),
    };
    let mut credentials = previous.cloned().unwrap_or_default();
    credentials.access = access;
    credentials.refresh = string_at(body, Some("refresh_token"))
        .or_else(|| previous.map(|previous| previous.refresh.clone()))
        .unwrap_or_default();
    credentials.expires = now_ms() + (seconds * 1000.0) as i64;
    Ok(credentials)
}

fn run_hook(
    flow: &OAuthFlow,
    credentials: &mut OAuthCredentials,
    body: &Json,
    phase: Phase,
    stored: Option<&OAuthCredentials>,
) -> anyhow::Result<()> {
    match &flow.hook {
        Hook::CodexProfile => openai_codex::profile_hook(credentials, body, phase, stored),
        Hook::None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_callback_checks_target_and_state_before_accepting_code() {
        let redirect = "zcode://zai-auth/callback";
        let parse = |url| parse_native_callback(url, redirect, "current");
        assert!(parse("zcode://other/callback?authCode=code&state=current").is_err());
        assert!(parse("zcode://zai-auth/callback?authCode=code&state=stale").is_err());
        assert!(matches!(
            parse("ZCODE://zai-auth/callback?authCode=a%2Bb&state=current"),
            Ok(Outcome::Code { code, state }) if code == "a+b" && state == "current"
        ));
        assert!(matches!(
            parse("zcode://zai-auth/callback?error=denied&state=current"),
            Ok(Outcome::Denied(_))
        ));
    }

    #[test]
    fn pkce_challenge_is_s256_of_the_verifier() {
        let pkce = Pkce::new();
        assert_eq!(pkce.verifier.len(), 128);
        assert_eq!(pkce.challenge, challenge(&pkce.verifier));
        // RFC 7636 appendix B.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn form_encoding_round_trips() {
        let encoded = form_encode([("scope", "a b:c"), ("redirect_uri", "http://localhost:1/cb?x=1&y")]);
        assert_eq!(encoded, "scope=a+b%3Ac&redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcb%3Fx%3D1%26y");
        let decoded = parse_query(&encoded);
        assert_eq!(decoded[0], ("scope".to_owned(), "a b:c".to_owned()));
        assert_eq!(decoded[1].1, "http://localhost:1/cb?x=1&y");
        assert_eq!(parse_query("a=%zz&b=%4")[0].1, "%zz");
        assert_eq!(parse_query("b=%4")[0].1, "%4");
    }

    #[test]
    fn pasted_input_forms() {
        let parse = |text: &str| parse_callback_input(text);
        assert_eq!(
            parse("http://localhost:54545/callback?code=abc&state=xyz"),
            Some(("abc".into(), Some("xyz".into())))
        );
        assert_eq!(parse("?code=abc&state=xyz"), Some(("abc".into(), Some("xyz".into()))));
        assert_eq!(parse(" abc#xyz "), Some(("abc".into(), Some("xyz".into()))));
        assert_eq!(parse("abc"), Some(("abc".into(), None)));
        assert_eq!(parse("https://example.com/no-code"), None);
        assert_eq!(parse("   "), None);
    }

    #[test]
    fn refresh_skew_is_sixty_seconds() {
        let now = 1_000_000;
        let at = |expires| OAuthCredentials { expires, ..Default::default() };
        assert!(at(now + 59_999).needs_refresh(now));
        assert!(at(now + 60_000).needs_refresh(now));
        assert!(!at(now + 60_001).needs_refresh(now));
    }

    #[test]
    fn credentials_keep_stored_fields_and_hide_tokens() {
        let json = r#"{"access":"sk-ant-oat-secret","refresh":"r-secret","expires":1.7e12,"email":"A@B.c",
            "accountId":"acc","orgId":"org","orgName":"Team","authorizedAt":123}"#;
        let credentials: OAuthCredentials = serde_json::from_str(json).unwrap();
        assert_eq!(credentials.expires, 1_700_000_000_000);
        assert_eq!(credentials.extra["authorizedAt"], 123);
        assert_eq!(credentials.identity().as_deref(), Some("email:a@b.c|org:org"));
        let debug = format!("{credentials:?}");
        assert!(!debug.contains("secret"), "{debug}");
        let back: Json = serde_json::to_value(&credentials).unwrap();
        assert_eq!(back["authorizedAt"], 123);
        assert_eq!(back["accountId"], "acc");
    }
}
