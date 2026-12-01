//! GitHub Copilot on the shared wires: Copilot routes each model to Chat
//! Completions, Responses or Anthropic Messages (the catalog's per-model
//! `api`), with the Copilot CLI identity headers, per-request initiator /
//! vision headers, the plan's API host from the login, and one retry with
//! the other client identity when an organization's policy denies the
//! first.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use crate::{
    auth::common,
    http::{self, Failure},
    providers::sha256_hex,
    types::{AbortSignal, Content, Context, Message, Model},
};

pub const PROVIDER: &str = "github-copilot";
const CLI_VERSION: &str = "1.0.82";
/// `X-GitHub-Api-Version` of `api.githubcopilot.com` (unlocks the full
/// long-context limits on `/models`).
pub const API_VERSION: &str = "2026-08-01";
/// The Copilot CLI identity (model discovery, Enterprise).
pub const CLI_INTEGRATION_ID: &str = "copilot-developer-cli";
/// The chat-surface identity chat and policy requests default to: some
/// Business organizations gate premium models per surface and allow chat
/// while blocking the CLI.
pub const CHAT_INTEGRATION_ID: &str = "copilot-chat";
/// The personal Copilot API host.
pub const DEFAULT_BASE_URL: &str = "https://api.githubcopilot.com";
const INTEGRATION_HEADER: &str = "Copilot-Integration-Id";
const POLICY_TIMEOUT: Duration = Duration::from_secs(30);

fn user_agent() -> String {
    format!("copilot/{CLI_VERSION}")
}

/// Headers the Copilot CLI sends to GitHub's API and OAuth endpoints.
pub fn github_headers() -> Vec<(String, String)> {
    vec![("User-Agent".to_owned(), user_agent())]
}

/// The Copilot CLI identity and API version, with `integration_id`.
pub fn api_headers(integration_id: &str) -> Vec<(String, String)> {
    vec![
        ("User-Agent".to_owned(), user_agent()),
        ("Editor-Version".to_owned(), user_agent()),
        (INTEGRATION_HEADER.to_owned(), integration_id.to_owned()),
        ("Copilot-Harness-Id".to_owned(), "copilot-sdk".to_owned()),
        ("Openai-Intent".to_owned(), "conversation-agent".to_owned()),
        ("X-GitHub-Api-Version".to_owned(), API_VERSION.to_owned()),
    ]
}

/// A usable `Copilot-Integration-Id` override: trimmed, no line breaks.
pub fn normalize_integration_id(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty() && !trimmed.contains(['\r', '\n'])).then(|| trimmed.to_owned())
}

/// `COPILOT_INTEGRATION_ID`, the explicit pin.
pub fn integration_override() -> Option<String> {
    std::env::var("COPILOT_INTEGRATION_ID").ok().as_deref().and_then(normalize_integration_id)
}

/// The identity requests start with: the pin, else the CLI for Enterprise
/// (its private endpoint accepts that one), else chat.
pub fn default_integration_id(enterprise: bool) -> String {
    integration_override().unwrap_or_else(|| (if enterprise { CLI_INTEGRATION_ID } else { CHAT_INTEGRATION_ID }).to_owned())
}

/// `getGitHubCopilotBaseUrl`: the personal host, or `copilot-api.<domain>`.
pub fn base_url(enterprise: Option<&str>) -> String {
    match enterprise.map(str::trim).filter(|domain| !domain.is_empty()) {
        None => DEFAULT_BASE_URL.to_owned(),
        Some(domain) if domain.starts_with("copilot-api.") => format!("https://{domain}"),
        Some(domain) => format!("https://copilot-api.{domain}"),
    }
}

/// `inferCopilotInitiator`: a turn the user typed is `user`; one that
/// follows a tool result or the assistant is `agent` (premium requests are
/// counted for user turns only).
pub fn initiator(messages: &[Message]) -> &'static str {
    match messages.last() {
        None | Some(Message::User(_)) => "user",
        Some(_) => "agent",
    }
}

/// Whether any user message or tool result carries an image.
pub fn has_vision_input(messages: &[Message]) -> bool {
    let image = |content: &[Content]| content.iter().any(|block| matches!(block, Content::Image { .. }));
    messages.iter().any(|message| match message {
        Message::User(user) => image(&user.content),
        Message::ToolResult(result) => image(&result.content),
        Message::Assistant(_) => false,
    })
}

/// The per-request headers (`buildCopilotDynamicHeaders`), for a model on
/// Copilot: initiator, interaction type and the vision flag. The identity
/// headers come with the credential.
pub fn request_headers(ctx: &Context) -> Vec<(String, String)> {
    let initiator = initiator(&ctx.messages);
    let mut headers = vec![
        ("X-Initiator".to_owned(), initiator.to_owned()),
        ("X-Interaction-Type".to_owned(), format!("conversation-{initiator}")),
    ];
    if has_vision_input(&ctx.messages) {
        headers.push(("Copilot-Vision-Request".to_owned(), "true".to_owned()));
    }
    headers
}

pub fn is_copilot(model: &Model) -> bool {
    &*model.provider == PROVIDER
}

// ----- the identity fallback --------------------------------------------------

/// The identity that last worked, per credential and host: a Business org
/// that denies the chat identity pays the extra round trip once.
static WORKING: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
const WORKING_LIMIT: usize = 50;

fn cache_key(url: &str, headers: &[(String, String)]) -> Option<String> {
    let token = header(headers, "authorization")?;
    let host = url.split("://").nth(1)?.split('/').next()?.to_ascii_lowercase();
    Some(format!("{host}\0{}", sha256_hex(token)))
}

fn remember(key: &str, integration_id: Option<&str>) {
    let mut working = WORKING.lock().unwrap_or_else(PoisonError::into_inner);
    match integration_id {
        Some(id) => {
            if working.len() >= WORKING_LIMIT && !working.contains_key(key) {
                working.clear();
            }
            working.insert(key.to_owned(), id.to_owned());
        }
        None => {
            working.remove(key);
        }
    }
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().rev().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

fn with_integration(headers: &[(String, String)], id: &str) -> Vec<(String, String)> {
    let mut swapped: Vec<(String, String)> =
        headers.iter().filter(|(key, _)| !key.eq_ignore_ascii_case(INTEGRATION_HEADER)).cloned().collect();
    swapped.push((INTEGRATION_HEADER.to_owned(), id.to_owned()));
    swapped
}

/// A client-identity denial: 403, or 400 `model_not_supported`.
fn identity_denied(status: u16, body: &str) -> bool {
    status == 403
        || (status == 400
            && serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|body| body.get("error")?.get("code")?.as_str().map(str::to_owned))
                .is_some_and(|code| code == "model_not_supported"))
}

/// The identity to retry a denial with: the other surface, unless the
/// identity was pinned by `COPILOT_INTEGRATION_ID`.
fn retry_identity(sent: &str) -> Option<&'static str> {
    if integration_override().is_some() {
        return None;
    }
    match sent {
        CHAT_INTEGRATION_ID => Some(CLI_INTEGRATION_ID),
        CLI_INTEGRATION_ID => Some(CHAT_INTEGRATION_ID),
        _ => None,
    }
}

/// `wrapFetchForCopilotFallback` around one request: start with the
/// identity that last worked for this credential and host, and reissue a
/// client-identity denial once with the other surface; a 2xx retry is
/// remembered, any other answer forgets.
fn send_with_fallback<T>(
    url: &str,
    headers: &[(String, String)],
    send: impl Fn(&[(String, String)]) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let key = cache_key(url, headers);
    let cached = key.as_deref().and_then(|key| WORKING.lock().unwrap_or_else(PoisonError::into_inner).get(key).cloned());
    let first = match (&cached, integration_override()) {
        (Some(cached), None) => with_integration(headers, cached),
        _ => headers.to_vec(),
    };
    let failure = match send(&first) {
        Ok(response) => return Ok(response),
        Err(failure) => failure,
    };
    let Failure::Http { status, body, .. } = &failure else { return Err(failure) };
    let sent = header(&first, INTEGRATION_HEADER).unwrap_or_default().to_owned();
    // A CLI start only reverses when it came from the cache (an org policy
    // flip); a plain CLI identity (Enterprise) was chosen on purpose.
    let reversible = sent == CHAT_INTEGRATION_ID || cached.as_deref() == Some(CLI_INTEGRATION_ID);
    let Some(other) = retry_identity(&sent).filter(|_| reversible && identity_denied(*status, body)) else {
        return Err(failure);
    };
    log::warn!("GitHub Copilot {sent} identity denied (HTTP {status}); retrying once as {other}");
    let result = send(&with_integration(&first, other));
    if let Some(key) = &key {
        remember(key, result.is_ok().then_some(other));
    }
    result
}

/// [`http::post`] for a model on Copilot (with the identity fallback); the
/// plain post for everyone else.
pub(crate) fn post(
    model: &Model,
    url: &str,
    headers: &[(String, String)],
    body: &[u8],
    abort: &AbortSignal,
) -> Result<ureq::Body, Failure> {
    if !is_copilot(model) {
        return http::post(url, headers, body, abort);
    }
    send_with_fallback(url, headers, |headers| http::post(url, headers, body, abort))
}

/// `enableGitHubCopilotModel`: accept `model_id`'s policy for the account
/// (Claude, Grok… need it before first use). `false` on any failure.
pub(crate) fn enable_policy(base: &str, token: &str, model_id: &str) -> bool {
    let url = format!("{}/models/{model_id}/policy", base.trim_end_matches('/'));
    let integration = integration_override().unwrap_or_else(|| CHAT_INTEGRATION_ID.to_owned());
    let mut headers = api_headers(&integration);
    headers.retain(|(key, _)| !key.eq_ignore_ascii_case("openai-intent"));
    headers.extend([
        ("Authorization".to_owned(), format!("Bearer {token}")),
        ("Openai-Intent".to_owned(), "chat-policy".to_owned()),
        ("X-Initiator".to_owned(), "user".to_owned()),
        ("X-Interaction-Type".to_owned(), "chat-policy".to_owned()),
    ]);
    let body = r#"{"state":"enabled"}"#;
    send_with_fallback(&url, &headers, |headers| {
        match common::send("POST", &url, headers, Some(("application/json", body.to_owned())), POLICY_TIMEOUT) {
            Ok(response) if response.ok() => Ok(()),
            Ok(response) => Err(Failure::Http { status: response.status, body: response.body.to_string(), retry_after: None }),
            Err(err) => Err(Failure::Network(err.to_string())),
        }
    })
    .is_ok()
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::{
        auth::common::test_server,
        types::{ToolResultMessage, UserMessage},
    };

    fn user(content: Vec<Content>) -> Message {
        Message::User(UserMessage { content, timestamp: 1 })
    }

    #[test]
    fn initiator_and_vision_follow_the_conversation() {
        let text = || Content::Text { text: "hi".into(), text_signature: None };
        let image = || Content::Image { data: "AA==".into(), mime_type: "image/png".into() };
        assert_eq!(initiator(&[]), "user");
        assert_eq!(initiator(&[user(vec![text()])]), "user");
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: "read".into(),
            content: vec![image()],
            is_error: false,
            timestamp: 2,
        });
        assert_eq!(initiator(&[user(vec![text()]), result.clone()]), "agent");
        let ctx = Context { system: Vec::new(), messages: vec![user(vec![text()]), result], tools: Vec::new() };
        let headers = request_headers(&ctx);
        assert!(headers.contains(&("X-Initiator".into(), "agent".into())));
        assert!(headers.contains(&("X-Interaction-Type".into(), "conversation-agent".into())));
        assert!(headers.contains(&("Copilot-Vision-Request".into(), "true".into())));
        let plain = Context { system: Vec::new(), messages: vec![user(vec![text()])], tools: Vec::new() };
        assert!(!request_headers(&plain).iter().any(|(key, _)| key == "Copilot-Vision-Request"));
    }

    #[test]
    fn hosts_and_identities() {
        assert_eq!(base_url(None), "https://api.githubcopilot.com");
        assert_eq!(base_url(Some("acme.ghe.com")), "https://copilot-api.acme.ghe.com");
        assert_eq!(base_url(Some("copilot-api.acme.ghe.com")), "https://copilot-api.acme.ghe.com");
        assert_eq!(normalize_integration_id(" vscode-chat "), Some("vscode-chat".into()));
        assert_eq!(normalize_integration_id("a\r\nb"), None);
        assert!(identity_denied(403, ""));
        assert!(identity_denied(400, r#"{"error":{"code":"model_not_supported"}}"#));
        assert!(!identity_denied(400, r#"{"error":{"code":"other"}}"#));
        assert!(!identity_denied(401, ""));
    }

    #[test]
    fn a_denied_chat_identity_retries_as_the_cli_and_is_remembered() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let (base, seen) = test_server::serve(move |request| {
            counter.fetch_add(1, Ordering::SeqCst);
            match request.header("copilot-integration-id") {
                Some(CHAT_INTEGRATION_ID) => (403, r#"{"error":{"message":"denied"}}"#.into()),
                _ => (200, "{}".into()),
            }
        });
        let token = format!("tok-{}", crate::providers::uuid_v4());
        assert!(enable_policy(&base, &token, "claude-x"));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].path, "/models/claude-x/policy");
        assert_eq!(requests[0].header("copilot-integration-id"), Some(CHAT_INTEGRATION_ID));
        assert_eq!(requests[1].header("copilot-integration-id"), Some(CLI_INTEGRATION_ID));
        assert_eq!(requests[1].header("openai-intent"), Some("chat-policy"));
        assert_eq!(requests[1].header("x-github-api-version"), Some(API_VERSION));
        // The next request with the same token starts as the CLI.
        assert!(enable_policy(&base, &token, "gpt-x"));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(seen.lock().unwrap()[2].header("copilot-integration-id"), Some(CLI_INTEGRATION_ID));
    }

    #[test]
    fn other_failures_are_not_retried() {
        let (base, seen) = test_server::serve(|_| (401, "{}".into()));
        assert!(!enable_policy(&base, "tok-401", "m"));
        assert_eq!(seen.lock().unwrap().len(), 1);
    }
}
