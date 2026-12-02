//! Recorded-fixture tests: a fake GitLab instance (REST + GraphQL), a
//! scripted workflow socket, and one run over a real local WebSocket.

use std::{
    collections::VecDeque,
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use serde_json::json;

use super::{
    socket::{Connector, Frame, Socket},
    *,
};
use crate::{
    auth::hooks::support::test_support::{Reply, Request, Seen, serve},
    providers::test_support::{api_key, collect, model, text_of, user},
    types::{Content, StreamEvent, ToolResultMessage, ToolSpec},
};

/// A GitLab instance with group 42 (`grp`), project 7 (`grp/proj`), a
/// pinned model, and workflows numbered from 101.
fn gitlab() -> (String, Seen) {
    let next = Arc::new(AtomicUsize::new(101));
    serve(move |request: &Request| {
        let path = request.path.split('?').next().unwrap_or_default();
        match (request.method.as_str(), path) {
            ("PUT", "/api/v4/groups/42") => {
                assert_eq!(request.json()["ai_settings_attributes"]["duo_workflow_mcp_enabled"], true);
                Reply::json(200, json!({}))
            }
            ("GET", "/api/v4/groups/42") => Reply::json(200, json!({"id": 42, "full_path": "grp"})),
            ("GET", "/api/v4/groups/42/projects") => Reply::json(200, json!([{"id": 7, "path_with_namespace": "grp/proj"}])),
            ("POST", "/api/v4/ai/duo_workflows/direct_access") => {
                assert_eq!(request.json()["root_namespace_id"], "gid://gitlab/Group/42");
                assert_eq!(request.json()["project_id"], "grp/proj");
                Reply::json(200, json!({"gitlab_rails": {"token": "rails-token"}}))
            }
            ("POST", "/api/v4/ai/duo_workflows/workflows") => {
                let body = request.json();
                assert_eq!((body["project_id"].as_str(), body["goal"].as_str()), (Some("grp/proj"), Some("")));
                Reply::json(201, json!({"id": next.fetch_add(1, Ordering::SeqCst)}))
            }
            ("POST", "/api/graphql") => Reply::json(
                200,
                json!({"data": {"aiChatAvailableModels": {"pinnedModel": {"name": "Pinned", "ref": "claude_pinned"}, "selectableModels": []}}}),
            ),
            ("PATCH", stop) if stop.starts_with("/api/v4/ai/duo_workflows/workflows/") => {
                assert_eq!(request.json()["status_event"], "stop");
                Reply::json(200, json!({}))
            }
            other => panic!("unexpected {other:?}"),
        }
    })
}

fn stops(seen: &Seen) -> Vec<String> {
    seen.lock().unwrap().iter().filter(|request| request.method == "PATCH").map(|request| request.path.clone()).collect()
}

fn creates(seen: &Seen) -> usize {
    seen.lock().unwrap().iter().filter(|request| request.method == "POST" && request.path.ends_with("/workflows")).count()
}

/// Answers each message dove sends with the next scripted frames.
type Script = Box<dyn FnMut(&Json) -> Vec<Frame> + Send>;

struct Scripted {
    script: Script,
    queued: VecDeque<Frame>,
    log: Arc<Mutex<Vec<Json>>>,
    closed: Arc<AtomicUsize>,
}

impl Socket for Scripted {
    fn send(&mut self, text: &str) -> anyhow::Result<()> {
        let message: Json = serde_json::from_str(text)?;
        self.queued.extend((self.script)(&message));
        self.log.lock().unwrap().push(message);
        Ok(())
    }

    fn recv(&mut self, wait: Duration) -> anyhow::Result<Option<Frame>> {
        match self.queued.pop_front() {
            Some(frame) => Ok(Some(frame)),
            None => {
                thread::sleep(wait.min(Duration::from_millis(5)));
                Ok(None)
            }
        }
    }

    fn close(&mut self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

/// Sockets opened in order, each with its own script.
struct Sockets {
    scripts: Mutex<VecDeque<Script>>,
    opened: Mutex<Vec<(String, Vec<(String, String)>)>>,
    log: Arc<Mutex<Vec<Json>>>,
    closed: Arc<AtomicUsize>,
}

impl Sockets {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            opened: Mutex::default(),
            log: Arc::default(),
            closed: Arc::default(),
        })
    }

    fn connector(self: &Arc<Self>) -> Arc<Connector> {
        let sockets = self.clone();
        Arc::new(move |url: &str, headers: &[(String, String)]| -> anyhow::Result<Box<dyn Socket>> {
            sockets.opened.lock().unwrap().push((url.to_owned(), headers.to_vec()));
            let script = sockets.scripts.lock().unwrap().pop_front().expect("a scripted socket");
            Ok(Box::new(Scripted { script, queued: VecDeque::new(), log: sockets.log.clone(), closed: sockets.closed.clone() }))
        })
    }
}

fn text(json: Json) -> Frame {
    Frame::Text(json.to_string())
}

/// A checkpoint frame carrying `ui_chat_log`.
fn checkpoint(log: Json) -> Frame {
    text(json!({
        "newCheckpoint": {
            "status": "RUNNING",
            "checkpoint": json!({"channel_values": {"ui_chat_log": log}}).to_string(),
        },
        "agent_context_usage": {"Chat Agent": {"total_tokens": 1234, "max_tokens": 1_000_000}},
    }))
}

fn env_namespace(name: &str) -> Option<String> {
    (name == "GITLAB_DUO_NAMESPACE_ID").then(|| "42".to_owned())
}

fn read_tool() -> ToolSpec {
    ToolSpec {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        strict: false,
    }
}

fn opts(session: &str) -> StreamOptions {
    StreamOptions { session_id: Some(session.to_owned()), ..Default::default() }
}

/// Streaming reasoning, a tool call that leaves the workflow open, and the
/// next turn answering it on the same socket.
#[test]
fn streams_reasoning_and_tool_calls_across_turns() {
    let (base, seen) = gitlab();
    let first: Script = Box::new(|message| {
        if message.get("startRequest").is_some() {
            return vec![
                checkpoint(json!([
                    {"message_type": "request", "content": "hello"},
                    {"message_type": "agent", "message_sub_type": "reasoning", "message_id": "r1", "content": "Let me look"},
                ])),
                checkpoint(json!([
                    {"message_type": "request", "content": "hello"},
                    {"message_type": "agent", "message_sub_type": "reasoning", "message_id": "r1", "content": "Let me look at it"},
                ])),
                text(json!({"requestID": "req-1", "runMCPTool": {"name": "read", "args": "{\"path\":\"a.txt\"}"}})),
            ];
        }
        assert_eq!(
            message,
            &json!({"actionResponse": {"requestID": "req-1", "plainTextResponse": {"response": "file body"}}})
        );
        vec![
            checkpoint(json!([
                {"message_type": "request", "content": "hello"},
                {"message_type": "agent", "message_sub_type": "reasoning", "message_id": "r1", "content": "Let me look at it"},
                {"message_type": "tool", "content": "read"},
                {"message_type": "agent", "message_id": "a2", "content": "Done: file body"},
            ])),
            text(json!({"workflowStatus": {"status": "FINISHED"}})),
        ]
    });
    let sockets = Sockets::new(vec![first]);
    let provider = GitLabDuoAgentProvider::with(sockets.connector(), Arc::new(env_namespace), Duration::from_secs(5));
    let model = model(Api::GitlabDuoAgent, PROVIDER, "claude_sonnet_4_6_vertex", &base);
    let mut ctx = Context { system: vec!["You are dove.".into()], messages: vec![user("hello")], tools: vec![read_tool()] };

    let (events, message) = collect(&provider, &model, &ctx, &opts("s-turns"), &api_key("glpat-x"));
    let thinking: String = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ThinkingDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(thinking, "Let me look at it");
    assert!(events.contains(&StreamEvent::ThinkingDelta { index: 0, delta: " at it".into() }), "{events:?}");
    assert!(events.contains(&StreamEvent::ToolCallStart { index: 1, id: "req-1".into(), name: "read".into() }));
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    assert_eq!(message.usage.input, 1234);
    let Content::ToolCall { arguments, .. } = &message.content[1] else { panic!("{:?}", message.content) };
    assert_eq!(arguments, &json!({"path": "a.txt"}));
    assert!(session_open("\0s-turns"), "the workflow stays open for the result");

    // What went out: the socket URL, its headers, and the start request.
    let (url, headers) = sockets.opened.lock().unwrap()[0].clone();
    let host = base.trim_start_matches("http://");
    assert_eq!(
        url,
        format!("ws://{host}/api/v4/ai/duo_workflows/ws?project_id=7&namespace_id=42&root_namespace_id=42&user_selected_model_identifier=claude_pinned&workflow_definition=ambient")
    );
    let header = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    assert_eq!(header("authorization").as_deref(), Some("Bearer rails-token"));
    assert_eq!(header("x-gitlab-project-id").as_deref(), Some("7"));
    assert_eq!(header("origin").as_deref(), Some(base.as_str()));
    let start = sockets.log.lock().unwrap()[0]["startRequest"].clone();
    assert_eq!(start["workflowID"], "101");
    assert_eq!(start["goal"], "hello", "a lone turn goes as bare text");
    assert_eq!(start["mcpTools"][0]["name"], "read");
    assert_eq!(start["mcpTools"][0]["serverName"], "dove");
    assert_eq!(start["preapproved_tools"], json!(["read"]));
    assert_eq!(start["flowConfig"]["prompts"][0]["prompt_template"]["system"], "You are dove.");
    let metadata: Json = serde_json::from_str(start["workflowMetadata"].as_str().unwrap()).unwrap();
    assert_eq!((metadata["selectedModelIdentifier"].as_str(), metadata["projectId"].as_str()), (Some("claude_pinned"), Some("7")));

    // The next turn ends on the tool's result: answered on the same socket.
    ctx.messages.push(Message::Assistant(message));
    ctx.messages.push(Message::ToolResult(ToolResultMessage {
        tool_call_id: "req-1".into(),
        tool_name: "read".into(),
        content: vec![Content::Text { text: "file body".into(), text_signature: None }],
        is_error: false,
        timestamp: 2,
    }));
    let (events, message) = collect(&provider, &model, &ctx, &opts("s-turns"), &api_key("glpat-x"));
    assert_eq!(text_of(&events), "Done: file body", "earlier reasoning isn't repeated");
    assert!(!events.iter().any(|event| matches!(event, StreamEvent::ThinkingDelta { .. })));
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(sockets.opened.lock().unwrap().len(), 1, "no second socket");
    assert_eq!(creates(&seen), 1, "no second workflow");
    assert!(!session_open("\0s-turns"));
    assert!(stops(&seen).is_empty(), "a finished workflow needs no stop");
}

/// The step limit restarts on a fresh workflow; a refused session (4400)
/// is an error with its HTTP status.
#[test]
fn step_limit_restarts_and_refusals_fail() {
    let (base, seen) = gitlab();
    let exhausted: Script = Box::new(|_| {
        vec![text(json!({"status": "FAILED", "error": "The workflow reached its maximum step limit and could not complete."}))]
    });
    let fresh: Script = Box::new(|message| {
        assert_eq!(message["startRequest"]["workflowID"], "102");
        vec![
            checkpoint(json!([{"message_type": "agent", "message_id": "a", "content": "pong"}])),
            text(json!({"status": "INPUT_REQUIRED"})),
        ]
    });
    let sockets = Sockets::new(vec![exhausted, fresh]);
    let provider = GitLabDuoAgentProvider::with(sockets.connector(), Arc::new(env_namespace), Duration::from_secs(5));
    let model = model(Api::GitlabDuoAgent, PROVIDER, "m", &base);
    let ctx = Context { system: Vec::new(), messages: vec![user("ping")], tools: Vec::new() };
    let (events, message) = collect(&provider, &model, &ctx, &opts("s-steps"), &api_key("glpat-x"));
    assert_eq!(text_of(&events), "pong");
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(creates(&seen), 2);
    assert_eq!(stops(&seen), ["/api/v4/ai/duo_workflows/workflows/101"]);

    let (base, seen) = gitlab();
    let refused: Script = Box::new(|_| vec![Frame::Closed { code: 4400, reason: "Flow configuration failed security validation".into() }]);
    let sockets = Sockets::new(vec![refused]);
    let provider = GitLabDuoAgentProvider::with(sockets.connector(), Arc::new(env_namespace), Duration::from_secs(5));
    let model = crate::providers::test_support::model(Api::GitlabDuoAgent, PROVIDER, "m", &base);
    let (_, message) = collect(&provider, &model, &ctx, &opts("s-refused"), &api_key("glpat-x"));
    assert_eq!(message.stop_reason, StopReason::Error);
    assert_eq!(
        message.error_message.as_deref(),
        Some("GitLab Duo Workflow closed the session with HTTP 400 (WebSocket 4400): Flow configuration failed security validation")
    );
    assert_eq!(stops(&seen), ["/api/v4/ai/duo_workflows/workflows/101"]);
}

/// A user message after the tool result can't ride the open workflow: it
/// is stopped and a fresh one replays the conversation as ChatML.
#[test]
fn steering_after_a_tool_call_restarts_with_the_transcript() {
    let (base, seen) = gitlab();
    let first: Script = Box::new(|_| vec![text(json!({"requestID": "req-9", "runMCPTool": {"name": "read", "args": {"path": "b"}}}))]);
    let second: Script = Box::new(|message| {
        let goal = message["startRequest"]["goal"].as_str().unwrap().to_owned();
        assert!(goal.starts_with("<|im_start|>user\nlook\n<|im_end|>"), "{goal}");
        assert!(goal.contains("<|im_start|>assistant\n<ran read>{\"path\":\"b\"}</ran>\n<|im_end|>"), "{goal}");
        assert!(goal.contains("<|im_start|>tool\n<ran:result status=error>\nnope\n<|im_end|>"), "{goal}");
        assert!(goal.ends_with("<|im_start|>user\nactually stop\n<|im_end|>"), "{goal}");
        let system = message["startRequest"]["flowConfig"]["prompts"][0]["prompt_template"]["system"].as_str().unwrap();
        assert!(system.contains("They are not a syntax for you to emit"), "multi-turn goals carry the history note");
        vec![text(json!({"status": "FINISHED", "newCheckpoint": {"message": "ok"}}))]
    });
    let sockets = Sockets::new(vec![first, second]);
    let provider = GitLabDuoAgentProvider::with(sockets.connector(), Arc::new(env_namespace), Duration::from_secs(5));
    let model = model(Api::GitlabDuoAgent, PROVIDER, "m", &base);
    let mut ctx = Context { system: Vec::new(), messages: vec![user("look")], tools: vec![read_tool()] };
    let (_, message) = collect(&provider, &model, &ctx, &opts("s-steer"), &api_key("glpat-x"));
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    ctx.messages.push(Message::Assistant(message));
    ctx.messages.push(Message::ToolResult(ToolResultMessage {
        tool_call_id: "req-9".into(),
        tool_name: "read".into(),
        content: vec![Content::Text { text: "nope".into(), text_signature: None }],
        is_error: true,
        timestamp: 2,
    }));
    ctx.messages.push(user("actually stop"));
    let (events, message) = collect(&provider, &model, &ctx, &opts("s-steer"), &api_key("glpat-x"));
    assert_eq!((text_of(&events).as_str(), message.stop_reason), ("ok", StopReason::Stop));
    assert_eq!(stops(&seen), ["/api/v4/ai/duo_workflows/workflows/101"]);
    assert!(sockets.closed.load(Ordering::SeqCst) >= 1);
}

/// One turn over a real WebSocket (tungstenite on both ends): the service
/// endpoint `direct_access` hands out, its headers, and streamed text.
#[test]
fn real_websocket_to_the_service_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let ws_port = listener.local_addr().unwrap().port();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut socket = tungstenite::accept_hdr(stream, ServiceHeaders).unwrap();
        let start: Json = serde_json::from_str(socket.read().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(start["startRequest"]["goal"], "ping");
        for frame in [
            json!({"newCheckpoint": {"checkpoint": json!({"channel_values": {"ui_chat_log": [{"message_type": "agent", "message_id": "x", "content": "po"}]}}).to_string()}}),
            json!({"newCheckpoint": {"checkpoint": json!({"channel_values": {"ui_chat_log": [{"message_type": "agent", "message_id": "x", "content": "pong"}]}}).to_string()}}),
            json!({"workflowStatus": {"status": "FINISHED"}}),
        ] {
            socket.send(tungstenite::Message::text(frame.to_string())).unwrap();
        }
        let _ = socket.read();
    });

    /// Checks the handshake carries what `direct_access` handed out.
    struct ServiceHeaders;
    impl tungstenite::handshake::server::Callback for ServiceHeaders {
        fn on_request(
            self,
            request: &tungstenite::handshake::server::Request,
            response: tungstenite::handshake::server::Response,
        ) -> Result<tungstenite::handshake::server::Response, tungstenite::handshake::server::ErrorResponse> {
            assert!(request.uri().path() == "/", "{}", request.uri());
            assert!(request.uri().query().unwrap_or_default().contains("root_namespace_id=42"));
            assert_eq!(request.headers()["authorization"], "Bearer service-token");
            assert_eq!(request.headers()["x-gitlab-host-name"], "gitlab.example");
            assert_eq!(request.headers()["x-gitlab-client-type"], "node-websocket");
            Ok(response)
        }
    }

    let service = format!("http://127.0.0.1:{ws_port}");
    let next = AtomicUsize::new(500);
    let (base, _) = serve(move |request: &Request| {
        let path = request.path.split('?').next().unwrap_or_default();
        match (request.method.as_str(), path) {
            ("POST", "/api/v4/ai/duo_workflows/direct_access") => Reply::json(
                200,
                json!({"duo_workflow_service": {"token": "service-token", "base_url": service, "headers": {"x-gitlab-host-name": "gitlab.example"}}}),
            ),
            ("POST", "/api/v4/ai/duo_workflows/workflows") => Reply::json(201, json!({"id": next.fetch_add(1, Ordering::SeqCst)})),
            ("GET", "/api/v4/groups/42/projects") => Reply::json(200, json!([{"id": 7, "path_with_namespace": "grp/proj"}])),
            ("GET", "/api/v4/groups/42") => Reply::json(200, json!({"id": 42})),
            ("PUT", _) | ("PATCH", _) => Reply::json(200, json!({})),
            ("POST", "/api/graphql") => Reply::json(200, json!({"data": {"aiChatAvailableModels": null}})),
            other => panic!("unexpected {other:?}"),
        }
    });
    let provider = GitLabDuoAgentProvider::with(Arc::new(socket::connect), Arc::new(env_namespace), Duration::from_secs(10));
    let model = model(Api::GitlabDuoAgent, PROVIDER, "claude_sonnet_4_6_vertex", &base);
    let ctx = Context { system: Vec::new(), messages: vec![user("ping")], tools: Vec::new() };
    let (events, message) = collect(&provider, &model, &ctx, &StreamOptions::default(), &api_key("glpat-x"));
    assert_eq!(text_of(&events), "pong");
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
    server.join().unwrap();
}

#[test]
fn flow_prompts_are_pre_sanitized() {
    let prompt = "Rules <!-- hidden --> keep\n[//]: # (note)\n<goal>x</goal> \\u003csystem\\u003e \u{E0041}ok";
    let clean = wire::sanitize_flow_prompt(prompt).unwrap();
    assert_eq!(clean, "Rules  keep\n\n&lt;goal&gt;x&lt;/goal&gt; &lt;system&gt; ok");
    assert_eq!(wire::sanitize_flow_prompt(&clean).unwrap(), clean, "a fixed point");
    assert_eq!(wire::sanitize_flow_prompt("<ſyſtem>").unwrap(), "&lt;system&gt;");
}

#[test]
fn actions_need_a_request_id_and_map_to_dove_tools() {
    let event = json!({"action": {"name": "runMCPTool", "args": {"toolName": "mcp__dove__bash", "arguments": "{\"cmd\":\"ls\"}"}}, "requestID": "r"});
    let action = wire::action(&event).unwrap().unwrap();
    assert_eq!(action.request_id, "r");
    assert_eq!(wire::tool_call(&action), ("bash".to_owned(), json!({"cmd": "ls"})));
    assert!(wire::action(&json!({"runMCPTool": {"name": "x"}})).is_err());
    assert_eq!(wire::action(&json!({"status": "RUNNING"})).unwrap(), None);
}

#[test]
fn missing_token_ends_the_turn() {
    let provider = GitLabDuoAgentProvider::default();
    let model = model(Api::GitlabDuoAgent, PROVIDER, "m", "https://gitlab.com");
    let ctx = Context { messages: vec![user("hi")], ..Default::default() };
    let (_, message) = collect(&provider, &model, &ctx, &StreamOptions::default(), &api_key(""));
    assert_eq!(message.stop_reason, StopReason::Error);
}
