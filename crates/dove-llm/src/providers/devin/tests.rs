//! The Devin wire against a fake Cascade server (`test_support::serve`):
//! GetUserJwt, then one framed GetChatMessage answered with recorded frames.

use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::{
    ErrorClass, classify_error,
    providers::test_support::{Recorded, api_key, collect, model, serve, text_of, user},
    types::{AssistantMessage, ToolResultMessage, ToolSpec, Usage, UserMessage},
};

type Reply = (u16, &'static str, Vec<u8>);

fn devin(base: &str) -> Model {
    let mut model = model(Api::DevinAgent, "devin", "swe-1-6", base);
    model.images = false;
    model
}

fn jwt_reply(jwt: &str, server: &str) -> Reply {
    let mut response = Enc::new();
    response.string(1, jwt).string(2, server);
    (200, "application/proto", response.finish())
}

fn response(build: impl FnOnce(&mut Enc)) -> Vec<u8> {
    let mut message = Enc::new();
    build(&mut message);
    message.finish()
}

fn data(build: impl FnOnce(&mut Enc)) -> Vec<u8> {
    frame(&response(build), 0)
}

fn trailer(json: &str) -> Vec<u8> {
    frame(json.as_bytes(), END_STREAM_FLAG)
}

fn chat_reply(frames: Vec<Vec<u8>>) -> Reply {
    (200, "application/connect+proto", frames.concat())
}

fn tool_call(id: &str, name: &str, arguments: &str) -> Vec<u8> {
    response(|call| {
        call.string(1, id).string(2, name).string(3, arguments);
    })
}

/// The `GetChatMessageRequest` inside a recorded chat call (one envelope).
fn chat_body(recorded: &Recorded) -> Vec<u8> {
    let raw = &recorded.raw;
    let len = u32::from_be_bytes(raw[1..5].try_into().unwrap()) as usize;
    assert_eq!(raw.len(), 5 + len, "one envelope");
    if raw[0] & COMPRESSED_FLAG != 0 { gunzip(&raw[5..]).unwrap() } else { raw[5..].to_vec() }
}

fn assistant(api: Api, provider: &str, model_id: &str, stop: StopReason, content: Vec<Content>) -> Message {
    Message::Assistant(AssistantMessage {
        content,
        api,
        provider: Arc::from(provider),
        model: Arc::from(model_id),
        usage: Usage::default(),
        stop_reason: stop,
        error_message: None,
        response_id: None,
        timestamp: 1,
    })
}

fn tool_result(id: &str, content: Vec<Content>) -> Message {
    Message::ToolResult(ToolResultMessage { tool_call_id: id.into(), tool_name: "read".into(), content, is_error: false, timestamp: 2 })
}

fn text(text: &str) -> Content {
    Content::Text { text: text.into(), text_signature: None }
}

fn decoded(prompts: &[Vec<u8>]) -> Vec<Msg<'_>> {
    prompts.iter().map(|prompt| Msg::decode(prompt).unwrap()).collect()
}

#[test]
fn streams_thinking_text_and_tool_calls_with_the_cli_identity() {
    let frames = vec![
        data(|msg| {
            msg.string(1, "bot-1").string(9, "plan").string(10, "sig");
        }),
        data(|msg| {
            msg.string(3, "Hel");
        }),
        // A gzipped data frame.
        frame(
            &gzip(&response(|msg| {
                msg.string(3, "lo");
            }))
            .unwrap(),
            COMPRESSED_FLAG,
        ),
        data(|msg| {
            msg.bytes_always(6, &tool_call("call-1", "read", r#"{"path":"#));
        }),
        // An id-less growing snapshot continues the active call.
        data(|msg| {
            msg.bytes_always(6, &tool_call("", "", r#"{"path":"a.rs"}"#));
        }),
        data(|msg| {
            msg.uint(5, 10).message(7, |usage| {
                usage.uint(2, 100).uint(3, 20).uint(4, 5).uint(5, 50);
            });
        }),
        trailer("{}"),
    ];
    let (base, requests) = serve(vec![jwt_reply("user-jwt", ""), chat_reply(frames)]);
    let mut model = devin(&base);
    model.headers = vec![("X-Extra".into(), "1".into())];
    let ctx = Context {
        system: vec!["sys".into(), "  ".into(), "more".into()],
        messages: vec![user("hi")],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": ["string", "null"] } } }),
            strict: false,
        }],
    };
    let opts = StreamOptions { session_id: Some("cascade-1".into()), max_tokens: Some(1000), temperature: Some(0.0), ..Default::default() };
    let (events, message) = collect(&DevinProvider, &model, &ctx, &opts, &api_key("aaa.bbb.ccc"));

    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    assert_eq!(
        message.content,
        vec![
            Content::Thinking { thinking: "plan".into(), thinking_signature: Some("sig".into()) },
            text("Hello"),
            Content::ToolCall { id: "call-1".into(), name: "read".into(), arguments: json!({ "path": "a.rs" }), thought_signature: None },
        ]
    );
    assert_eq!(message.response_id.as_deref(), Some("bot-1"));
    assert_eq!((message.usage.input, message.usage.output, message.usage.cache_read, message.usage.cache_write), (100, 20, 50, 5));
    assert!(message.usage.cost.total > 0.0, "priced");
    assert_eq!(text_of(&events), "Hello");
    let arguments: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ToolCallDelta { partial_json, .. } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(arguments, [r#"{"path":"#, r#""a.rs"}"#]);

    let auth = requests.recv().unwrap();
    assert_eq!(auth.path, AUTH_PATH);
    assert_eq!(auth.header("content-type"), Some("application/proto"));
    assert_eq!(auth.header("connect-protocol-version"), Some("1"));
    let auth_request = Msg::decode(&auth.raw).unwrap();
    let metadata = auth_request.msg(1).unwrap();
    assert_eq!(metadata.string(3), "devin-session-token$aaa.bbb.ccc", "JWT-shaped tokens get the session prefix");
    assert_eq!((metadata.string(1), metadata.string(28), metadata.string(12)), ("devin-cli".into(), "chisel".into(), "chisel".into()));
    assert_eq!(metadata.string(7), CLI_VERSION);
    assert_eq!(metadata.string(21), "");

    let chat = requests.recv().unwrap();
    assert_eq!(chat.path, CHAT_MESSAGE_PATH);
    assert_eq!(chat.header("content-type"), Some("application/connect+proto"));
    assert_eq!(chat.header("connect-protocol-version"), Some("1"));
    assert_eq!(chat.header("accept-encoding"), Some("identity"));
    assert_eq!(chat.header("connect-accept-encoding"), Some("gzip"));
    assert_eq!(chat.header("user-agent"), Some(CHAT_USER_AGENT));
    assert_eq!(chat.header("x-extra"), Some("1"));
    assert_eq!(chat.header("connect-content-encoding"), None, "a small request goes out plain");
    assert_eq!(chat.raw[0], 0);
    let body = chat_body(&chat);
    let request = Msg::decode(&body).unwrap();
    let metadata = request.msg(1).unwrap();
    assert_eq!(metadata.string(3), "devin-session-token$aaa.bbb.ccc");
    assert_eq!(metadata.string(21), "user-jwt");
    assert_eq!(request.string(2), "sys\n\nmore");
    assert_eq!(request.string(21), "swe-1-6");
    assert_eq!((request.uint(7), request.uint(20)), (REQUEST_TYPE_CASCADE, PLANNER_MODE_DEFAULT));
    assert_eq!(request.string(16), "cascade-1");
    assert_eq!(request.string(22).len(), 36, "a fresh execution id");
    assert_eq!(request.msg(12).unwrap().string(1), "auto");
    assert_eq!(request.msg(13).unwrap().uint(1), CACHE_CONTROL_EPHEMERAL);
    assert!(!request.bool(11), "parallel tool calls stay on");
    let config = request.msg(8).unwrap();
    assert_eq!((config.uint(1), config.uint(2), config.uint(3), config.uint(7)), (1, 1000, 400, 40));
    assert_eq!(f64::from_bits(config.uint(5)), TEMPERATURE_FLOOR, "temperature 0 is raised to the floor");
    assert_eq!(f64::from_bits(config.uint(8)), f64::from(0.95_f32));
    let tools = request.all_msgs(10);
    assert_eq!(tools.len(), 1);
    assert_eq!((tools[0].string(1), tools[0].string(2)), ("read".into(), "Read a file".into()));
    let schema: Json = serde_json::from_str(&tools[0].string(3)).unwrap();
    assert_eq!(schema, ctx.tools[0].parameters, "non-Gemini models get the schema as is");
    let prompts = request.all_msgs(3);
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].string(1), message_id("cascade-1", 0, "user"));
    assert_eq!((prompts[0].uint(2), prompts[0].string(3)), (SOURCE_USER, "hi".into()));
}

#[test]
fn seat_servers_gzipped_answers_large_requests_and_length_stops() {
    let (chat_base, chats) = serve(vec![chat_reply(vec![
        data(|msg| {
            msg.string(3, "cut");
        }),
        data(|msg| {
            msg.uint(5, STOP_REASON_MAX_TOKENS);
        }),
    ])]);
    // The JWT answer arrives gzipped and names the seat's own server.
    let (_, _, jwt) = jwt_reply("user-jwt", &format!("{chat_base}/"));
    let (base, auths) = serve(vec![(200, "application/proto", gzip(&jwt).unwrap())]);
    let mut model = devin(&base);
    model.id = "gemini-3-pro".into();
    let ctx = Context {
        system: Vec::new(),
        messages: vec![user(&"long prompt ".repeat(200))],
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read".into(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": ["string", "null"] } } }),
            strict: true,
        }],
    };
    let (events, message) = collect(&DevinProvider, &model, &ctx, &StreamOptions::default(), &api_key("sk-ws-01-seat"));
    assert_eq!(message.stop_reason, StopReason::Length, "{:?}", message.error_message);
    assert_eq!(text_of(&events), "cut");

    let auth = auths.recv().unwrap();
    assert_eq!(Msg::decode(&auth.raw).unwrap().msg(1).unwrap().string(3), "sk-ws-01-seat", "seat keys go out as stored");
    let chat = chats.recv().unwrap();
    assert_eq!(chat.path, CHAT_MESSAGE_PATH, "the chat goes to the seat's server");
    assert_eq!(chat.header("connect-content-encoding"), Some("gzip"));
    assert_eq!(chat.raw[0], COMPRESSED_FLAG);
    let body = chat_body(&chat);
    let request = Msg::decode(&body).unwrap();
    assert_eq!(request.all_msgs(3)[0].string(3), "long prompt ".repeat(200));
    assert!(!request.string(16).is_empty(), "a cascade id without a session");
    let config = request.msg(8).unwrap();
    assert_eq!(config.uint(2), 64_000, "the model's max tokens");
    assert_eq!(f64::from_bits(config.uint(5)), 1.0);
    let tool = &request.all_msgs(10)[0];
    assert!(tool.bool(12), "strict");
    let schema: Json = serde_json::from_str(&tool.string(3)).unwrap();
    assert_eq!(schema["properties"]["path"]["type"], "string", "Gemini models get Google's schema rules");
}

#[test]
fn history_replays_native_thinking_and_demotes_foreign_turns() {
    let model = devin("");
    let mut native = AssistantMessage {
        content: vec![Content::Thinking { thinking: "native reasoning".into(), thinking_signature: Some("native-signature".into()) }],
        api: Api::DevinAgent,
        provider: Arc::from("devin"),
        model: Arc::from("swe-1-6"),
        usage: Usage::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        response_id: Some("bot-12345678-1234-4234-8234-123456789abc".into()),
        timestamp: 1,
    };
    let mut foreign = native.clone();
    foreign.api = Api::OpenAiCodexResponses;
    foreign.provider = Arc::from("openai-codex");
    foreign.model = Arc::from("gpt-5.6-sol");
    foreign.response_id = Some("resp_foreign".into());
    foreign.content = vec![
        Content::Thinking { thinking: "foreign reasoning".into(), thinking_signature: Some(r#"{"type":"reasoning"}"#.into()) },
        text("foreign answer"),
    ];
    native.content.push(Content::RedactedThinking { data: "opaque".into() });
    let messages = vec![
        user("start"),
        Message::Assistant(foreign),
        user("continue"),
        Message::Assistant(native),
        user("interrupt"),
        assistant(Api::OpenAiCodexResponses, "openai-codex", "gpt-5.6-sol", StopReason::Aborted, Vec::new()),
        user("resume"),
    ];
    let prompts = chat_prompts(&model, &prepare_messages(&model, &messages), "cascade");
    let prompts = decoded(&prompts);
    assert_eq!(prompts.len(), 6, "the empty aborted turn is dropped");
    let foreign = &prompts[1];
    assert_eq!(foreign.string(1), message_id("cascade", 1, "assistant"));
    assert_eq!(foreign.uint(2), SOURCE_SYSTEM);
    assert_eq!(foreign.string(3), "<thinking>\nforeign reasoning\n</thinking>\nforeign answer");
    assert_eq!((foreign.string(11), foreign.string(12)), (String::new(), String::new()));
    let native = &prompts[3];
    assert_eq!(native.string(1), "bot-12345678-1234-4234-8234-123456789abc");
    assert_eq!((native.string(11), native.string(12)), ("native reasoning".into(), "native-signature".into()));
    let id = message_id("cascade", 0, "user");
    assert_eq!((id.len(), id.matches('-').count()), (36, 4));
    assert_eq!(prompts[5].string(3), "resume");
}

#[test]
fn foreign_tool_ids_are_capped_and_stay_paired_with_their_results() {
    let model = devin("");
    for call_id in [format!("call_{}", "a".repeat(32)), format!("call_{}", "a".repeat(80))] {
        let composite = format!("{call_id}|fc_{}", "b".repeat(50));
        let call =
            Content::ToolCall { id: composite.clone(), name: "read".into(), arguments: json!({ "path": "a.ts" }), thought_signature: None };
        let messages = vec![
            user("start"),
            assistant(Api::OpenAiCodexResponses, "openai-codex", "gpt-5.6-sol", StopReason::ToolUse, vec![call]),
            tool_result(&composite, vec![text("contents")]),
            user("continue"),
        ];
        let prompts = chat_prompts(&model, &prepare_messages(&model, &messages), "c");
        let prompts = decoded(&prompts);
        let expected: String = call_id.chars().take(40).collect();
        let calls = prompts[1].all_msgs(6);
        assert_eq!(calls[0].string(1), expected);
        assert_eq!(calls[0].string(3), r#"{"path":"a.ts"}"#);
        assert_eq!((prompts[2].uint(2), prompts[2].string(7), prompts[2].string(3)), (SOURCE_TOOL, expected.clone(), "contents".into()));
        assert_eq!(prompts[2].string(1), message_id("c", 2, &format!("tool\0{expected}")));
    }

    // Opaque pipe-bearing ids from other APIs keep every segment.
    let calls = ["call_A|first", "call_A|second"].map(|id| Content::ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: json!({}),
        thought_signature: None,
    });
    let messages = vec![
        user("start"),
        assistant(Api::OpenAiChat, "openrouter", "some-model", StopReason::ToolUse, calls.to_vec()),
        tool_result("call_A|second", vec![text("second contents")]),
        user("continue"),
    ];
    let prompts = chat_prompts(&model, &prepare_messages(&model, &messages), "c");
    let prompts = decoded(&prompts);
    let ids: Vec<String> = prompts[1].all_msgs(6).iter().map(|call| call.string(1)).collect();
    assert_eq!(ids, ["call_A_first", "call_A_second"]);
    let result = |id: &str| prompts.iter().find(|prompt| prompt.string(7) == id).map(|prompt| prompt.string(3));
    assert_eq!(result("call_A_second").as_deref(), Some("second contents"));
    assert_eq!(result("call_A_first").as_deref(), Some("No result provided"));
}

#[test]
fn images_ride_as_image_data_or_become_the_placeholder() {
    let shot = || vec![text("shot"), Content::Image { data: "iVBORw0KGgo=".into(), mime_type: "image/png".into() }];
    let messages = vec![
        Message::User(UserMessage { content: shot(), timestamp: 1 }),
        assistant(
            Api::DevinAgent,
            "devin",
            "swe-1-6",
            StopReason::ToolUse,
            vec![Content::ToolCall { id: "t1".into(), name: "read".into(), arguments: json!({}), thought_signature: None }],
        ),
        tool_result("t1", shot()),
    ];
    let mut vision = devin("");
    vision.images = true;
    let prompts = chat_prompts(&vision, &prepare_messages(&vision, &messages), "c");
    let prompts = decoded(&prompts);
    assert_eq!(prompts[1].all_msgs(6)[0].string(1), "t1", "this model's ids replay as is");
    for prompt in [&prompts[0], &prompts[2]] {
        assert_eq!(prompt.string(3), "shot");
        let images = prompt.all_msgs(10);
        assert_eq!((images[0].string(1), images[0].string(2)), ("iVBORw0KGgo=".into(), "image/png".into()));
    }

    let blind = devin("");
    let prompts = chat_prompts(&blind, &prepare_messages(&blind, &messages), "c");
    for prompt in decoded(&prompts).iter().filter(|prompt| prompt.uint(2) != SOURCE_SYSTEM) {
        assert_eq!(prompt.string(3), format!("shot{IMAGE_OMITTED}"));
        assert!(prompt.all_msgs(10).is_empty());
    }
}

/// One turn over `messages` whose stream sends `frames`.
fn stream_turn(messages: Vec<Message>, frames: Vec<Vec<u8>>) -> (Vec<StreamEvent>, AssistantMessage) {
    let (base, _requests) = serve(vec![jwt_reply("jwt", ""), chat_reply(frames)]);
    let ctx = Context { system: vec!["sys".into()], messages, tools: Vec::new() };
    collect(&DevinProvider, &devin(&base), &ctx, &StreamOptions::default(), &api_key("key"))
}

const INTERNAL: &str = r#"{"error":{"code":"invalid_argument","message":"an internal error occurred (trace ID: t)"}}"#;

fn error_of(message: &AssistantMessage) -> &str {
    assert_eq!(message.stop_reason, StopReason::Error);
    message.error_message.as_deref().unwrap()
}

#[test]
fn trailer_errors_end_the_turn_and_large_histories_overflow() {
    let big = "x".repeat(600 * 1024);
    let history = || vec![user(&big), assistant(Api::DevinAgent, "devin", "swe-1-6", StopReason::Stop, vec![text("ok")]), user("now")];

    let (_, message) = stream_turn(history(), vec![trailer(INTERNAL)]);
    let error = error_of(&message);
    assert!(error.starts_with("Devin stream error invalid_argument: an internal error occurred (trace ID: t)"), "{error}");
    assert_eq!(classify_error(None, error), ErrorClass::Overflow, "{error}");

    // The same rejection on a small request stays retryable.
    let (_, message) = stream_turn(vec![user("hi")], vec![trailer(INTERNAL)]);
    assert_eq!(classify_error(None, error_of(&message)), ErrorClass::Retryable);

    // A huge active prompt alone isn't history compaction could shrink.
    let (_, message) = stream_turn(vec![user(&big)], vec![trailer(INTERNAL)]);
    assert_eq!(classify_error(None, error_of(&message)), ErrorClass::Retryable);

    // After output, the partial answer stays and no overflow is claimed.
    let partial = data(|msg| {
        msg.string(3, "partial");
    });
    let (_, message) = stream_turn(history(), vec![partial, trailer(INTERNAL)]);
    assert_eq!(message.content, vec![text("partial")]);
    assert_eq!(classify_error(None, error_of(&message)), ErrorClass::Retryable);

    // A specific rejection isn't reinterpreted.
    let specific = r#"{"error":{"code":"invalid_argument","message":"field tools is invalid"}}"#;
    let (_, message) = stream_turn(history(), vec![trailer(specific)]);
    assert_eq!(error_of(&message), "Devin stream error invalid_argument: field tools is invalid");
    assert_eq!(classify_error(None, error_of(&message)), ErrorClass::Fatal);

    // A declared frame past the cap fails before it is buffered.
    let (_, message) = stream_turn(vec![user("hi")], vec![vec![0, 0xff, 0xff, 0xff, 0xff]]);
    assert_eq!(error_of(&message), format!("Devin Connect frame length 4294967295 exceeds {MAX_FRAME_PAYLOAD}-byte cap"));

    // A clean end without a trailer is a normal stop.
    let (events, message) = stream_turn(
        vec![user("hi")],
        vec![data(|msg| {
            msg.string(3, "done");
        })],
    );
    assert_eq!((message.stop_reason, text_of(&events).as_str()), (StopReason::Stop, "done"));
}

#[test]
fn trailer_details_are_summarized_and_bounded() {
    let plain = trailer_error(r#"{"error":{"code":"invalid_argument","message":"Error"}}"#).unwrap();
    assert_eq!(plain.formatted, "Devin stream error invalid_argument: Error");
    assert_eq!(plain.detail, None);

    let debug = json!({ "error": { "code": "invalid_argument", "message": "Error", "details": [
        { "type": "google.rpc.DebugInfo", "debug": { "detail": "field X rejected" } }
    ] } });
    let debug = trailer_error(&debug.to_string()).unwrap();
    assert_eq!(
        debug.formatted,
        r#"Devin stream error invalid_argument: Error [details: google.rpc.DebugInfo: {"detail":"field X rejected"}]"#
    );

    let malformed = trailer_error(
        r#"{"error":{"code":"invalid_argument","message":"boom","details":[null,42,{},{"type":"grpc-status-details-bin"}]}}"#,
    );
    assert_eq!(malformed.unwrap().formatted, "Devin stream error invalid_argument: boom [details: grpc-status-details-bin]");

    let value =
        trailer_error(r#"{"error":{"code":"x","message":"Error","details":[{"type":"google.rpc.ErrorInfo","value":"encoded-evidence"}]}}"#);
    assert!(value.unwrap().formatted.ends_with("[details: google.rpc.ErrorInfo: encoded-evidence]"));

    let huge = json!({ "error": { "code": "invalid_argument", "message": "Error", "details": [
        { "type": "google.rpc.DebugInfo", "debug": { "detail": "x".repeat(10_000) } }
    ] } });
    let huge = trailer_error(&huge.to_string()).unwrap();
    let detail = huge.detail.as_deref().unwrap();
    assert_eq!(detail.chars().count(), 2001);
    assert!(detail.ends_with('…'));
    assert_eq!(huge.raw.chars().count(), 2001);
    assert!(huge.formatted.chars().count() <= 2100);

    assert!(trailer_error("").is_none());
    assert!(trailer_error("{}").is_none());
    assert!(trailer_error(r#"{"error":{}}"#).is_none());
    assert!(trailer_error("not json").is_none());
    assert_eq!(trailer_error(r#"{"error":{"message":"m"}}"#).unwrap().formatted, "Devin stream error: m");
}

#[test]
fn http_failures_lead_with_the_status_and_never_leak_markup() {
    let ctx = Context { system: Vec::new(), messages: vec![user("hi")], tools: Vec::new() };
    let run = |replies: Vec<Reply>| {
        let (base, _requests) = serve(replies);
        collect(&DevinProvider, &devin(&base), &ctx, &StreamOptions::default(), &api_key("key")).1
    };

    let message = run(vec![(401, "application/json", br#"{"error":{"message":"bad  key"}}"#.to_vec())]);
    assert_eq!(error_of(&message), "HTTP 401: Devin auth error: bad key");
    assert_eq!(classify_error(None, error_of(&message)), ErrorClass::Auth);

    let message = run(vec![(200, "application/proto", Vec::new())]);
    assert_eq!(error_of(&message), "Devin auth error: GetUserJwt returned an empty user JWT");

    let html = b"<!DOCTYPE html><html><body>Forbidden</body></html>".to_vec();
    let message = run(vec![jwt_reply("jwt", ""), (403, "text/html", html)]);
    assert_eq!(error_of(&message), "HTTP 403: Devin API error");
}

#[test]
fn error_details_and_credentials() {
    assert_eq!(error_detail("  plain\r\n text "), Some("plain text".into()));
    assert_eq!(error_detail(r#"{"error":"quota"}"#), Some("quota".into()));
    assert_eq!(error_detail(r#"{"message":"top"}"#), Some("top".into()));
    assert_eq!(error_detail(r#"{"error":{"message":"esc \u001b[31m"}}"#), None, "control characters suppress the detail");
    assert_eq!(error_detail("<html><body>x</body></html>"), None);
    assert_eq!(error_detail(""), None);
    assert_eq!(error_detail(&"é".repeat(5000)).unwrap().chars().count(), MAX_ERROR_DETAIL_CHARS);

    assert_eq!(encode_credential(" a.b.c "), "devin-session-token$a.b.c");
    assert_eq!(encode_credential("devin-session-token$a.b.c"), "devin-session-token$a.b.c");
    assert_eq!(encode_credential("sk-ws-01-key"), "sk-ws-01-key");
    assert_eq!(encode_credential(""), "");

    assert!(mentions_internal_error("An Internal Error occurred"));
    assert!(!mentions_internal_error("internal errors"));
}

#[test]
fn the_catalog_devin_model_rides_this_wire() {
    let spec = crate::catalog::spec::provider("devin").unwrap();
    assert_eq!(spec.wire(), Some(Api::DevinAgent));
    let models = spec.chat_models();
    assert_eq!(models.iter().map(|model| &*model.id).collect::<Vec<_>>(), ["swe-1-6"]);
    assert_eq!((models[0].api, &*models[0].base_url, models[0].images), (Api::DevinAgent, DEVIN_DEFAULT_BASE_URL, false));
}
