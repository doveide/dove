//! Device-login providers on the shared wires, against recorded-fixture
//! servers: a stored login goes through its request-auth hook into
//! [`ResolvedAuth`], and the wire sends what the provider expects (host,
//! bearer, identity headers, Copilot's per-request headers and identity
//! fallback).

use serde_json::json;

use super::{factory_droid, github_copilot, kimi, muse_code, xai_oauth};
use crate::{
    auth::oauth::OAuthCredentials,
    catalog::spec,
    providers::{
        Provider, anthropic::AnthropicProvider, copilot, openai_chat::ChatProvider, openai_responses::ResponsesProvider,
        test_support::{collect, model, serve, sse, text_of, user},
    },
    types::{Api, AuthKind, Content, Context, Message, ResolvedAuth, StopReason, StreamOptions, ToolResultMessage, UserMessage},
};

const CHAT_SSE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n";
const RESPONSES_SSE: &str = "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\"}}\n\n\
    data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"hi\"}\n\n\
    data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n";
const MESSAGES_SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"usage\":{\"input_tokens\":1}}}\n\n\
    event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
    event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n\
    event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
    event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n\
    event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

/// The login as the store would hand it to a wire.
fn resolved(provider: &str, credentials: &OAuthCredentials) -> ResolvedAuth {
    let mut auth = ResolvedAuth {
        kind: AuthKind::OAuth,
        token: credentials.access.clone(),
        credential_id: Some(7),
        ..ResolvedAuth::default()
    };
    let hook = super::request_auth(provider).expect("request-auth hook");
    hook(spec::provider(provider).unwrap(), credentials, &mut auth).unwrap();
    auth
}

fn chat_ctx() -> Context {
    Context { system: vec!["be brief".into()], messages: vec![user("hi")], tools: vec![] }
}

/// The catalog's static Copilot identity headers on a model row.
fn copilot_model(api: Api, base: &str, id: &str) -> crate::types::Model {
    let mut model = model(api, copilot::PROVIDER, id, base);
    model.headers = copilot::api_headers(copilot::CLI_INTEGRATION_ID);
    model
}

fn copilot_login(endpoint: Option<&str>, enterprise: Option<&str>) -> OAuthCredentials {
    let mut credentials = OAuthCredentials { access: "gho_tok".into(), refresh: "gho_tok".into(), expires: i64::MAX, ..Default::default() };
    if let Some(endpoint) = endpoint {
        credentials.extra.insert("apiEndpoint".into(), json!(endpoint));
    }
    if let Some(enterprise) = enterprise {
        credentials.extra.insert("enterpriseUrl".into(), json!(enterprise));
    }
    credentials
}

#[test]
fn copilot_routes_each_wire_with_its_headers() {
    // The plan's endpoint (HTTPS only) replaces the catalog's personal host.
    let business = resolved(copilot::PROVIDER, &copilot_login(Some("https://api.business.githubcopilot.com/"), None));
    let row = copilot_model(Api::OpenAiChat, "https://api.githubcopilot.com", "m");
    assert_eq!(&*crate::providers::with_auth(&row, &business).unwrap().0.base_url, "https://api.business.githubcopilot.com");
    let plain = resolved(copilot::PROVIDER, &copilot_login(Some("http://insecure.example"), None));
    assert_eq!(plain.base_url, None);
    for (api, provider, sse_body, path) in [
        (Api::OpenAiChat, &ChatProvider as &dyn Provider, CHAT_SSE, "/chat/completions"),
        (Api::OpenAiResponses, &ResponsesProvider::openai(), RESPONSES_SSE, "/responses"),
        (Api::AnthropicMessages, &AnthropicProvider, MESSAGES_SSE, "/v1/messages"),
    ] {
        let (base, requests) = serve(vec![sse(sse_body)]);
        let model = copilot_model(api, &base, "m");
        let auth = resolved(copilot::PROVIDER, &copilot_login(None, None));
        let (events, message) = collect(provider, &model, &chat_ctx(), &StreamOptions::default(), &auth);
        assert_eq!((message.stop_reason, text_of(&events).as_str()), (StopReason::Stop, "hi"), "{api:?}: {:?}", message.error_message);
        let request = requests.recv().unwrap();
        assert_eq!(request.path, path, "{api:?}");
        assert_eq!(request.header("authorization"), Some("Bearer gho_tok"), "{api:?}");
        assert_eq!(request.header("copilot-integration-id"), Some(copilot::CHAT_INTEGRATION_ID), "{api:?}");
        assert_eq!(request.header("x-github-api-version"), Some(copilot::API_VERSION), "{api:?}");
        assert_eq!(request.header("editor-version"), Some("copilot/1.0.82"), "{api:?}");
        assert_eq!(request.header("x-initiator"), Some("user"), "{api:?}");
        assert_eq!(request.header("x-interaction-type"), Some("conversation-user"), "{api:?}");
        assert!(request.header("x-api-key").is_none() && request.header("anthropic-beta").is_none(), "{api:?}");
    }
}

#[test]
fn copilot_enterprise_logins_use_their_host_and_the_cli_identity() {
    let auth = resolved(copilot::PROVIDER, &copilot_login(None, Some("acme.ghe.com")));
    assert_eq!(auth.base_url.as_deref(), Some("https://copilot-api.acme.ghe.com"));
    assert_eq!(auth.kind, AuthKind::ApiKey);
    assert!(auth.headers.contains(&("Copilot-Integration-Id".into(), copilot::CLI_INTEGRATION_ID.into())));
    let personal = resolved(copilot::PROVIDER, &copilot_login(None, None));
    assert_eq!(personal.base_url, None);
}

#[test]
fn copilot_tool_turns_are_agent_initiated_and_images_flag_vision() {
    let (base, requests) = serve(vec![sse(CHAT_SSE)]);
    let model = copilot_model(Api::OpenAiChat, &base, "gpt-x");
    let auth = resolved(copilot::PROVIDER, &copilot_login(None, None));
    let image = Message::User(UserMessage {
        content: vec![Content::Image { data: "AA==".into(), mime_type: "image/png".into() }],
        timestamp: 1,
    });
    let result = Message::ToolResult(ToolResultMessage {
        tool_call_id: "call_1".into(),
        tool_name: "read".into(),
        content: vec![Content::Text { text: "ok".into(), text_signature: None }],
        is_error: false,
        timestamp: 2,
    });
    let ctx = Context { system: vec![], messages: vec![image, result], tools: vec![] };
    collect(&ChatProvider, &model, &ctx, &StreamOptions::default(), &auth);
    let request = requests.recv().unwrap();
    assert_eq!(request.header("x-initiator"), Some("agent"));
    assert_eq!(request.header("copilot-vision-request"), Some("true"));
}

#[test]
fn copilot_identity_denial_retries_once_as_the_cli() {
    let denied = br#"{"error":{"message":"model not enabled for this client","code":"model_not_supported"}}"#.to_vec();
    let (base, requests) = serve(vec![(400, "application/json", denied), sse(CHAT_SSE)]);
    let model = copilot_model(Api::OpenAiChat, &base, "claude-x");
    let mut login = copilot_login(None, None);
    login.access = format!("gho_{}", crate::providers::uuid_v4());
    let auth = resolved(copilot::PROVIDER, &login);
    let (events, message) = collect(&ChatProvider, &model, &chat_ctx(), &StreamOptions::default(), &auth);
    assert_eq!((message.stop_reason, text_of(&events).as_str()), (StopReason::Stop, "hi"));
    assert_eq!(requests.recv().unwrap().header("copilot-integration-id"), Some(copilot::CHAT_INTEGRATION_ID));
    assert_eq!(requests.recv().unwrap().header("copilot-integration-id"), Some(copilot::CLI_INTEGRATION_ID));
}

#[test]
fn kimi_requests_carry_the_device_fingerprint() {
    let (base, requests) = serve(vec![sse(CHAT_SSE)]);
    let model = model(Api::OpenAiChat, kimi::PROVIDER, "kimi-for-coding", &format!("{base}/coding/v1"));
    let login = OAuthCredentials { access: "kimi-at".into(), refresh: "kimi-rt".into(), expires: i64::MAX, ..Default::default() };
    let auth = resolved(kimi::PROVIDER, &login);
    let (_, message) = collect(&ChatProvider, &model, &chat_ctx(), &StreamOptions::default(), &auth);
    assert_eq!(message.stop_reason, StopReason::Stop);
    let request = requests.recv().unwrap();
    assert_eq!(request.path, "/coding/v1/chat/completions");
    assert_eq!(request.header("authorization"), Some("Bearer kimi-at"));
    assert_eq!(request.header("x-msh-platform"), Some("kimi_cli"));
    assert_eq!(request.header("user-agent"), Some("KimiCLI/1.52.0"));
    assert!(request.header("x-msh-device-id").is_some_and(|id| id.len() == 32));
}

#[test]
fn muse_requests_send_the_minted_key_not_the_account_token() {
    let (base, requests) = serve(vec![sse(RESPONSES_SSE)]);
    let model = model(Api::OpenAiResponses, muse_code::PROVIDER, "muse-spark-1.3", &format!("{base}/v1"));
    let access = serde_json::to_string(&muse_code::MuseCredential { oauth_access_token: "meta-at".into(), api_key: "mk-1".into() }).unwrap();
    let login = OAuthCredentials { access, expires: crate::auth::common::NEVER_EXPIRES, ..Default::default() };
    let auth = resolved(muse_code::PROVIDER, &login);
    let (_, message) = collect(&ResponsesProvider::openai(), &model, &chat_ctx(), &StreamOptions::default(), &auth);
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
    let request = requests.recv().unwrap();
    assert_eq!((request.path.as_str(), request.header("authorization")), ("/v1/responses", Some("Bearer mk-1")));
    // A login without a minted key can't make requests.
    let broken = OAuthCredentials { access: "meta-at".into(), ..Default::default() };
    let mut auth = ResolvedAuth::default();
    assert!(muse_code::request_auth(spec::provider(muse_code::PROVIDER).unwrap(), &broken, &mut auth).is_err());
}

#[test]
fn xai_grok_sends_the_access_token_as_a_bearer() {
    let (base, requests) = serve(vec![sse(RESPONSES_SSE)]);
    let model = model(Api::OpenAiResponses, xai_oauth::PROVIDER, "grok-build", &format!("{base}/v1"));
    let login = OAuthCredentials { access: "xai-at".into(), refresh: "xai-rt".into(), expires: i64::MAX, ..Default::default() };
    let auth = resolved(xai_oauth::PROVIDER, &login);
    collect(&ResponsesProvider::openai(), &model, &chat_ctx(), &StreamOptions::default(), &auth);
    let request = requests.recv().unwrap();
    assert_eq!((request.path.as_str(), request.header("authorization")), ("/v1/responses", Some("Bearer xai-at")));
}

#[test]
fn factory_logins_scope_host_and_organization() {
    let mut login = OAuthCredentials {
        access: "wos-at".into(),
        refresh: "wos-rt".into(),
        expires: i64::MAX,
        org_id: Some("org_f".into()),
        ..Default::default()
    };
    login.extra.insert("region".into(), json!("eu"));
    let auth = resolved(factory_droid::PROVIDER, &login);
    assert_eq!(auth.base_url.as_deref(), Some("https://api.eu.factory.ai"));
    assert!(auth.headers.contains(&("X-Factory-Org-Id".into(), "org_f".into())));
    assert!(auth.headers.contains(&("X-Client-Version".into(), factory_droid::CLIENT_VERSION.into())));
    // The model's per-wire path survives the residency host.
    let model = model(Api::OpenAiChat, factory_droid::PROVIDER, "kimi-k3", "https://api.factory.ai/api/llm/o/v1");
    assert_eq!(&*crate::providers::with_auth(&model, &auth).unwrap().0.base_url, "https://api.eu.factory.ai/api/llm/o/v1");
}

#[test]
fn copilot_refresh_dispatches_to_its_hook() {
    let stored = copilot_login(Some("https://api.business.githubcopilot.com"), None);
    let env = |_: &str| None;
    let fresh = crate::auth::engine::refresh(spec::provider(copilot::PROVIDER).unwrap(), &stored, &env).unwrap();
    assert_eq!(fresh.access, "gho_tok");
    assert_eq!(fresh.extra["apiEndpoint"], "https://api.business.githubcopilot.com");
    assert!(fresh.expires > crate::auth::oauth::now_ms() + 365 * 24 * 3_600_000);
    assert_eq!(github_copilot::renew(&fresh).unwrap().access, "gho_tok");
}
