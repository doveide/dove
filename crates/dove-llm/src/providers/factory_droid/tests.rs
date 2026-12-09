//! Factory Droid against recorded-fixture servers: one streamed turn with a
//! tool call per upstream wire, the registry's routing, and the account
//! scope (region host, organization, inference region).

use serde_json::json;

use super::*;
use crate::{
    auth::{hooks::factory_droid as login, oauth::OAuthCredentials},
    catalog::spec,
    providers::test_support::{collect, serve, sse, text_of, user},
    types::{Content, StopReason, ToolSpec},
};

/// A stored Factory login as the store resolves it.
fn resolved(org: &str, region: Option<&str>) -> ResolvedAuth {
    let mut credentials = OAuthCredentials {
        access: "wos-token".into(),
        refresh: "r".into(),
        expires: i64::MAX,
        org_id: Some(org.into()),
        ..Default::default()
    };
    if let Some(region) = region {
        credentials.extra.insert("region".into(), json!(region));
    }
    let mut auth = ResolvedAuth { kind: AuthKind::OAuth, token: credentials.access.clone(), credential_id: Some(3), ..Default::default() };
    login::request_auth(spec::provider(PROVIDER).unwrap(), &credentials, &mut auth).unwrap();
    auth
}

/// The catalog row for `id`, pointed at a fixture server (a custom host, so
/// the login's residency host doesn't replace it).
fn row(id: &str, base: &str) -> Model {
    let mut model = catalog_models().into_iter().find(|model| &*model.id == id).unwrap_or_else(|| panic!("{id} not listed"));
    model.base_url = base.into();
    model
}

fn read_tool() -> ToolSpec {
    ToolSpec { name: "read".into(), description: "Read a file".into(), parameters: json!({ "type": "object" }), strict: true }
}

fn ctx() -> Context {
    Context { system: vec!["Be brief.".into()], messages: vec![user("read a")], tools: vec![read_tool()] }
}

fn opts(effort: Option<Effort>) -> StreamOptions {
    StreamOptions { effort, session_id: Some("session-1".into()), ..StreamOptions::default() }
}

fn tool_call(message: &crate::types::AssistantMessage) -> (&str, &Value) {
    message
        .content
        .iter()
        .find_map(|block| match block {
            Content::ToolCall { name, arguments, .. } => Some((name.as_str(), arguments)),
            _ => None,
        })
        .expect("a tool call")
}

fn assert_identity(request: &crate::providers::test_support::Recorded, upstream: &str) {
    assert_eq!(request.header("authorization"), Some("Bearer wos-token"));
    assert_eq!(request.header("x-api-provider"), Some(upstream));
    assert_eq!(request.header("x-factory-org-id"), Some("org_f"));
    assert_eq!(request.header("x-client-version"), Some(CLIENT_VERSION));
    assert_eq!(request.header("x-factory-client"), Some("cli"));
    assert_eq!(request.header("user-agent"), Some("factory-cli/1.7.1"));
    assert_eq!(request.header("x-session-id"), Some(deterministic_uuid("session-1").as_str()));
    assert!(request.header("x-assistant-message-id").is_some_and(|id| id.len() == 36));
    assert!(request.header(INFERENCE_REGION_HEADER).is_none(), "the internal header never leaves");
    assert!(request.header("x-api-key").is_none());
}

#[test]
fn registry_routes_by_wire_and_region() {
    assert_eq!(REGISTRY.models.len(), 77);
    let wire = |id: &str| entry(id).unwrap().wire();
    assert_eq!(wire("kimi-k3"), Wire::Completions);
    assert_eq!(wire("gpt-5.5"), Wire::Responses);
    assert_eq!(wire("claude-opus-5-5"), Wire::Messages);
    assert_eq!(wire("gemini-3.5-flash"), Wire::Generate);
    let glm = entry("glm-5.2").unwrap();
    assert_eq!((glm.upstream("global"), glm.upstream("eu"), glm.upstream("us")), (Some("baseten"), Some("mistral"), Some("baseten")));
    let opus = entry("claude-opus-5-5").unwrap();
    assert_eq!((opus.upstream("global"), opus.upstream("eu")), (Some("anthropic"), Some("vertex_anthropic")));
    assert_eq!(entry("grok-4.5").unwrap().upstream("us"), None, "a bare region override means unserved");
    // Gated rows (flags, explicit opt-in, deprecations) and image models stay out.
    let listed = catalog_models();
    assert!(listed.iter().all(|model| model.api == Api::FactoryDroidAgent && &*model.provider == PROVIDER));
    assert!(listed.iter().any(|model| &*model.id == "kimi-k3"));
    assert!(!listed.iter().any(|model| matches!(&*model.id, "claude-fable-5.1" | "atlas-07-21" | "gpt-image-2.5-flare")));
    assert_eq!(spec::provider(PROVIDER).unwrap().chat_models().len(), listed.len());
}

#[test]
fn completions_reasoning_follows_the_upstream() {
    use CompletionsReasoning::*;
    assert_eq!(completions_reasoning("kimi-k3", "fireworks"), Effort);
    assert_eq!(completions_reasoning("glm-5.2", "mistral"), Effort);
    assert_eq!(completions_reasoning("glm-5.2", "snowflake"), None);
    assert_eq!(completions_reasoning("deepseek-v4-pro", "baseten"), ForcedOn);
    assert_eq!(completions_reasoning("deepseek-v4.1-flash-1017", "baseten"), Effort);
    assert_eq!(completions_reasoning("nemotron-3-ultra", "baseten"), OptIn);
    assert_eq!(completions_reasoning("minimax-m2.7", "fireworks"), Effort);
}

#[test]
fn completions_route_streams_text_and_tool_calls() {
    let body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Reading.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":5}}\n\n",
        "data: [DONE]\n\n",
    );
    let (base, requests) = serve(vec![sse(body)]);
    let model = row("kimi-k3", &base);
    let (events, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(Some(Effort::High)), &resolved("org_f", None));
    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    assert_eq!(text_of(&events), "Reading.");
    assert_eq!(tool_call(&message), ("read", &json!({ "path": "a" })));
    assert_eq!((message.api, &*message.provider, &*message.model), (Api::FactoryDroidAgent, PROVIDER, "kimi-k3"));
    let request = requests.recv().unwrap();
    assert_eq!(request.path, "/api/llm/o/v1/chat/completions");
    assert_identity(&request, "fireworks");
    assert_eq!(request.header("accept"), Some("application/json"));
    assert_eq!(request.header("x-provider-routing-source"), Some("registry_default"));
    assert_eq!(request.body["model"], "kimi-k3");
    assert_eq!(request.body["reasoning_effort"], "high");
    let system = request.body["messages"][0].to_string();
    assert!(system.starts_with(&format!("{{\"content\":\"{DROID_IDENTITY}")) || system.contains(DROID_IDENTITY), "{system}");
}

#[test]
fn responses_route_streams_a_function_call() {
    let body = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_A\",\"name\":\"read\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"{\\\"path\\\":\\\"a\\\"}\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_A\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\":\\\"a\\\"}\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":3}}}\n\n",
    );
    let (base, requests) = serve(vec![sse(body)]);
    let model = row("gpt-5.5", &base);
    let (_, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(Some(Effort::Medium)), &resolved("org_f", None));
    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    assert_eq!(tool_call(&message), ("read", &json!({ "path": "a" })));
    let request = requests.recv().unwrap();
    assert_eq!(request.path, "/api/llm/o/v1/responses");
    assert_identity(&request, "openai");
    assert_eq!(request.header("openai-platform"), Some("org-bHuLtG1fGmYk5YaOihAAXFBw"));
    assert_eq!(request.body["model"], "gpt-5.5");
    assert_eq!(request.body["tools"][0]["strict"], false, "native declares tools non-strict");
    assert_eq!(request.body["reasoning"]["effort"], "medium");
    assert!(
        request.body["instructions"].as_str().unwrap_or_default().contains(DROID_IDENTITY)
            || request.body.to_string().contains(DROID_IDENTITY)
    );
}

#[test]
fn messages_route_streams_a_tool_use_block() {
    let body = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":12}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_A\",\"name\":\"read\",\"input\":{}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a\\\"}\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":9}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let (base, requests) = serve(vec![sse(body)]);
    let model = row("claude-opus-5-5", &base);
    let (_, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(Some(Effort::High)), &resolved("org_f", None));
    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    assert_eq!(tool_call(&message), ("read", &json!({ "path": "a" })));
    let request = requests.recv().unwrap();
    assert_eq!(request.path, "/api/llm/a/v1/messages");
    assert_identity(&request, "anthropic");
    assert!(request.header("anthropic-beta").is_none_or(|beta| !beta.contains("oauth")), "not a Claude subscription request");
    assert_eq!(request.body["model"], "claude-opus-5-5");
    assert!(request.body["system"].to_string().contains(DROID_IDENTITY));
    assert!(request.body["tools"][0].get("strict").is_none_or(|strict| strict == false));
    assert_eq!(request.body["thinking"]["type"], "adaptive");
}

#[test]
fn generate_route_speaks_native_gemini() {
    let body = concat!(
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Reading.\"}]}}]}\r\n\r\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"read\",\"args\":{\"path\":\"a\"}}}]},\"finishReason\":\"STOP\"}],",
        "\"usageMetadata\":{\"promptTokenCount\":30,\"candidatesTokenCount\":6,\"totalTokenCount\":36}}\r\n\r\n",
    );
    let (base, requests) = serve(vec![sse(body)]);
    let model = row("gemini-3.5-flash", &base);
    let (events, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(Some(Effort::Low)), &resolved("org_f", None));
    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    assert_eq!(text_of(&events), "Reading.");
    assert_eq!(tool_call(&message), ("read", &json!({ "path": "a" })));
    assert_eq!(message.api, Api::FactoryDroidAgent);
    let request = requests.recv().unwrap();
    assert_eq!(request.path, "/api/llm/g/v1/generate");
    assert_identity(&request, "google");
    assert_eq!(request.header("x-provider-routing-source"), Some("session_lock"), "google routes lock the session");
    assert_eq!(request.body["model"], "gemini-3.5-flash");
    let generation = &request.body["generationConfig"];
    assert_eq!(
        (generation["temperature"].as_f64(), generation["topP"].as_f64(), generation["topK"].as_i64()),
        (Some(1.0), Some(0.95), Some(64))
    );
    assert_eq!(generation["thinkingConfig"], json!({ "includeThoughts": true, "thinkingLevel": "LOW" }));
    assert!(request.body["systemInstruction"].to_string().contains(DROID_IDENTITY));
    assert_eq!(request.body["tools"][0]["functionDeclarations"][0]["name"], "read");
}

#[test]
fn account_scope_picks_host_upstream_and_regional_limits() {
    let mut model = catalog_models().into_iter().find(|model| &*model.id == "glm-5.2").unwrap();
    model.context_window = 150_000;
    let eu = resolved("org_f", Some("eu"));
    let attempt = bind(&model, &ctx(), &opts(None), &eu).unwrap();
    assert_eq!((attempt.host.as_str(), attempt.upstream.as_str()), ("https://api.eu.factory.ai", "mistral"));
    assert_eq!(attempt.max_tokens, 65_536, "EU narrows the output limit");
    let global = bind(&model, &ctx(), &opts(None), &resolved("org_f", None)).unwrap();
    assert_eq!((global.host.as_str(), global.upstream.as_str()), ("https://api.factory.ai", "baseten"));
    // A window the region can't hold is an error before anything is sent.
    model.context_window = 900_000;
    let Err(error) = bind(&model, &ctx(), &opts(None), &eu) else { panic!("the EU window is too small") };
    assert!(error.contains("200000-token context window"), "{error}");
    // A model the region doesn't serve.
    let grok = catalog_models().into_iter().find(|model| &*model.id == "grok-4.5").unwrap();
    let mut us = resolved("org_f", None);
    for (name, value) in &mut us.headers {
        if name == INFERENCE_REGION_HEADER {
            *value = "us".into();
        }
    }
    let (_, message) = collect(&FactoryDroidProvider, &grok, &ctx(), &opts(None), &us);
    assert_eq!(message.stop_reason, StopReason::Error);
    assert!(message.error_message.unwrap().contains("unavailable in this account region"));
}

#[test]
fn missing_login_and_region_rejections_explain_themselves() {
    let model = row("kimi-k3", "http://127.0.0.1:9");
    let (_, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(None), &ResolvedAuth::default());
    assert!(message.error_message.unwrap().contains("No Factory Droid credentials"));

    let rejected = br#"{"error":{"message":"Model is not available in this region"}}"#.to_vec();
    let (base, _) = serve(vec![(403, "application/json", rejected)]);
    let model = row("kimi-k3", &base);
    let (_, message) = collect(&FactoryDroidProvider, &model, &ctx(), &opts(None), &resolved("org_f", None));
    assert_eq!(message.error_message.as_deref(), Some("kimi-k3 is not served from your network's region. Choose another model."));
}

#[test]
fn earlier_replies_replay_on_the_route_wire_and_lock_the_session() {
    let (base, requests) =
        serve(vec![sse("data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")]);
    let model = row("kimi-k3", &base);
    let first = crate::types::AssistantMessage {
        content: vec![Content::Text { text: "earlier".into(), text_signature: None }],
        api: Api::FactoryDroidAgent,
        provider: PROVIDER.into(),
        model: "kimi-k3".into(),
        usage: Default::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        response_id: None,
        timestamp: 1,
    };
    let context = Context { system: vec![], messages: vec![user("hi"), Message::Assistant(first), user("again")], tools: vec![] };
    let attempt = bind(&model, &context, &opts(None), &resolved("org_f", None)).unwrap();
    let Message::Assistant(replayed) = &attempt.context.messages[1] else { panic!() };
    assert_eq!(replayed.api, Api::OpenAiChat);
    collect(&FactoryDroidProvider, &model, &context, &opts(None), &resolved("org_f", None));
    let request = requests.recv().unwrap();
    assert_eq!(request.header("x-provider-routing-source"), Some("session_lock"));
    // The CLI's pinned temperature (dove's Chat Completions wire sends it while thinking is off).
    assert_eq!(request.body["temperature"], 1.0);
}
