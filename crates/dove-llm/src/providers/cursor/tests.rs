//! Fixture tests against a fake Cursor (RunSSE + BidiAppend on loopback),
//! with frames built field by field from `agent.proto`.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::Duration,
};

use serde_json::json;

use super::{
    connect::{END_STREAM_FLAG, frame},
    proto::{Enc, Msg, decode_json_value, encode_json_value},
    *,
};
use crate::{
    providers::test_support::{api_key, collect, model, user},
    types::{Message, ToolResultMessage, ToolSpec},
};

/// What one fixture step sends back on the open RunSSE stream.
enum Out {
    Frame(Vec<u8>),
    /// End the RunSSE response.
    Close,
}

/// Every BidiAppend the client made: `(request id, seqno, AgentClientMessage)`.
type Appended = (String, u64, Vec<u8>);

struct FakeCursor {
    base: String,
    appends: mpsc::Receiver<Appended>,
    runs: mpsc::Receiver<(Vec<(String, String)>, String)>,
}

/// A fake Cursor: each RunSSE response stays open; every BidiAppend is
/// handed to `script` (with its index), and what the script returns is
/// written to the most recent RunSSE stream.
fn fake_cursor(mut script: impl FnMut(usize, &Msg<'_>) -> Vec<Out> + Send + 'static) -> FakeCursor {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (appends_tx, appends) = mpsc::channel();
    let (runs_tx, runs) = mpsc::channel();
    let stream_slot: Arc<(Mutex<Option<TcpStream>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
    let script: Arc<Mutex<(usize, Box<dyn FnMut(usize, &Msg<'_>) -> Vec<Out> + Send>)>> =
        Arc::new(Mutex::new((0, Box::new(move |index, message| script(index, message)))));
    thread::spawn(move || {
        for connection in listener.incoming() {
            let Ok(mut connection) = connection else { return };
            let stream_slot = stream_slot.clone();
            let script = script.clone();
            let appends_tx = appends_tx.clone();
            let runs_tx = runs_tx.clone();
            thread::spawn(move || {
                let Some((path, headers, body)) = read_request(&mut connection) else { return };
                if path == RUN_SSE_PATH {
                    let request = Msg::decode(connect::single_message(&body).unwrap()).unwrap().string(1);
                    let _ = runs_tx.send((headers, request));
                    let head = "HTTP/1.1 200 OK\r\ncontent-type: application/connect+proto\r\nconnection: close\r\n\r\n";
                    connection.write_all(head.as_bytes()).unwrap();
                    let (slot, ready) = &*stream_slot;
                    *slot.lock().unwrap() = Some(connection);
                    ready.notify_all();
                    return;
                }
                assert_eq!(path, BIDI_APPEND_PATH);
                assert_eq!(header(&headers, "content-type"), Some("application/proto"));
                let append = Msg::decode(&body).unwrap();
                let request_id = append.msg(2).unwrap().string(1);
                let data = append.bytes(4).unwrap_or_default().to_vec();
                let ok = b"HTTP/1.1 200 OK\r\ncontent-type: application/proto\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                // Heartbeats keep time, not order: scripts never see them.
                if client_case(&Msg::decode(&data).unwrap()) == 7 {
                    let _ = connection.write_all(ok);
                    return;
                }
                let _ = appends_tx.send((request_id, append.uint(3), data.clone()));
                let outs = {
                    let mut script = script.lock().unwrap();
                    let index = script.0;
                    script.0 += 1;
                    (script.1)(index, &Msg::decode(&data).unwrap())
                };
                {
                    let (slot, ready) = &*stream_slot;
                    let mut guard = ready
                        .wait_timeout_while(slot.lock().unwrap(), Duration::from_secs(30), |stream| stream.is_none())
                        .unwrap()
                        .0;
                    for out in outs {
                        match out {
                            Out::Frame(bytes) => {
                                if let Some(stream) = guard.as_mut() {
                                    let _ = stream.write_all(&bytes);
                                    let _ = stream.flush();
                                }
                            }
                            Out::Close => {
                                if let Some(stream) = guard.take() {
                                    let _ = stream.shutdown(std::net::Shutdown::Both);
                                }
                            }
                        }
                    }
                }
                let _ = connection.write_all(ok);
            });
        }
    });
    FakeCursor { base, appends, runs }
}

fn read_request(connection: &mut TcpStream) -> Option<(String, Vec<(String, String)>, Vec<u8>)> {
    let mut reader = BufReader::new(connection.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let path = line.split_whitespace().nth(1)?.to_owned();
    let mut headers = Vec::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim().to_owned());
        if name == "content-length" {
            length = value.parse().ok()?;
        }
        headers.push((name, value));
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((path, headers, body))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

// ----- server frames -----------------------------------------------------------

fn interaction(case: u32, build: impl FnOnce(&mut Enc)) -> Out {
    Out::Frame(server_frame(|message| {
        message.message(1, |update| {
            update.message(case, build);
        });
    }))
}

fn text_delta(text: &str) -> Out {
    interaction(1, |delta| {
        delta.string(1, text);
    })
}

fn thinking_delta(text: &str) -> Out {
    interaction(4, |delta| {
        delta.string(1, text);
    })
}

fn turn_ended(input: i64, output: i64, cache_read: i64) -> Out {
    interaction(14, |ended| {
        ended.int(1, input).int(2, output).int(3, cache_read);
    })
}

fn end_ok() -> Out {
    Out::Frame(frame(b"{}", END_STREAM_FLAG))
}

fn end_error(trailer: Json) -> Out {
    Out::Frame(frame(trailer.to_string().as_bytes(), END_STREAM_FLAG))
}

/// `McpArgs` for `name` with `args`.
fn mcp_args(enc: &mut Enc, call_id: &str, name: &str, args: &Json) {
    enc.string(1, name);
    for (key, value) in args.as_object().unwrap() {
        enc.map_entry(2, key, &encode_json_value(value));
    }
    enc.string(3, call_id).string(4, "dove").string(5, name);
}

fn mcp_tool_call(enc: &mut Enc, call_id: &str, name: &str, args: &Json) {
    enc.message(15, |mcp| {
        mcp.message(1, |inner| mcp_args(inner, call_id, name, args));
    });
}

fn exec(id: u64, case: u32, build: impl FnOnce(&mut Enc)) -> Out {
    Out::Frame(server_frame(|message| {
        message.message(2, |exec| {
            exec.uint(1, id).string(15, &format!("exec-{id}")).message(case, build);
        });
    }))
}

/// The `case` and payload of an `AgentClientMessage`.
fn client_case(message: &Msg<'_>) -> u32 {
    message.fields.first().map(|(case, _)| *case).unwrap()
}

fn cursor_model(base: &str, id: &str) -> Model {
    model(Api::CursorAgent, PROVIDER, id, base)
}

fn ctx(messages: Vec<Message>) -> Context {
    Context {
        system: vec!["You are dove.".into()],
        messages,
        tools: vec![ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
            strict: false,
        }],
    }
}

fn opts(session: &str) -> StreamOptions {
    StreamOptions { session_id: Some(session.into()), ..Default::default() }
}

// ----- tests -----------------------------------------------------------------

#[test]
fn streams_text_through_runsse_and_appends_the_run_request() {
    let server = fake_cursor(|index, message| {
        assert_eq!(index, 0);
        assert_eq!(client_case(message), 1, "the first append is the run request");
        vec![thinking_delta("Let me think."), text_delta("Hello"), text_delta(" world"), turn_ended(1200, 40, 1000), end_ok(), Out::Close]
    });
    let model = cursor_model(&server.base, "composer-2.5");
    let (events, message) =
        collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-text"), &api_key("cursor-token"));
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
    assert_eq!(crate::providers::test_support::text_of(&events), "Hello world");
    assert!(matches!(&message.content[0], Content::Thinking { thinking, .. } if thinking == "Let me think."));
    assert!(matches!(&message.content[1], Content::Text { text, .. } if text == "Hello world"));
    assert_eq!((message.usage.input, message.usage.output, message.usage.cache_read), (200, 40, 1000));
    assert_eq!(message.api, Api::CursorAgent);

    let (headers, request_id) = server.runs.recv().unwrap();
    assert_eq!(header(&headers, "authorization"), Some("Bearer cursor-token"));
    assert_eq!(header(&headers, "content-type"), Some("application/connect+proto"));
    assert_eq!(header(&headers, "x-cursor-streaming"), Some("true"));
    assert_eq!(header(&headers, "x-cursor-client-version"), Some(CLIENT_VERSION));
    assert_eq!(header(&headers, ALLOWED_TOOLS_HEADER), Some(EXTERNAL_EXECUTOR_ALLOWED_TOOLS));
    assert_eq!(header(&headers, "x-request-id"), Some(request_id.as_str()));
    let (append_request, seqno, data) = server.appends.recv().unwrap();
    assert_eq!((append_request.as_str(), seqno), (request_id.as_str(), 0));
    let run = Msg::decode(&data).unwrap().msg(1).unwrap();
    assert_eq!(run.string(5), "session-text", "the session id is the conversation id");
    assert_eq!(run.msg(9).unwrap().msg(3).unwrap().string(1), "fast", "composer-2.5 pins the standard lane");
}

#[test]
fn mcp_calls_reach_dove_and_are_handed_off() {
    let server = fake_cursor(|index, message| match index {
        0 => vec![
            text_delta("Reading."),
            interaction(2, |started| {
                started.string(1, "env-1").message(2, |call| mcp_tool_call(call, "call-1", "read", &json!({})));
            }),
            interaction(7, |partial| {
                partial.string(1, "env-1").string(3, r#"{"path":"#);
            }),
            interaction(7, |partial| {
                partial.string(1, "env-1").string(3, r#"{"path":"src/main.rs"}"#);
            }),
            exec(7, 11, |args| mcp_args(args, "call-1", "read", &json!({"path": "src/main.rs"}))),
        ],
        1 => {
            // The exec reply: mcpResult success carrying the hand-off text.
            assert_eq!(client_case(message), 2);
            let exec = message.msg(2).unwrap();
            assert_eq!((exec.uint(1), exec.string(15)), (7, "exec-7".to_owned()));
            let success = exec.msg(11).unwrap().msg(1).unwrap();
            let text = success.msg(1).unwrap().msg(1).unwrap().string(1);
            assert!(text.starts_with("Tool call received and handed off"), "{text}");
            vec![
                interaction(3, |completed| {
                    completed.string(1, "env-1").message(2, |call| {
                        mcp_tool_call(call, "call-1", "read", &json!({"path": "src/main.rs"}));
                    });
                }),
                turn_ended(0, 12, 0),
                end_ok(),
                Out::Close,
            ]
        }
        _ => Vec::new(),
    });
    let model = cursor_model(&server.base, "claude-opus-5-high");
    let (events, message) = collect(&CursorProvider, &model, &ctx(vec![user("read main")]), &opts("session-mcp"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::ToolUse, "{:?}", message.error_message);
    let calls: Vec<_> = message
        .content
        .iter()
        .filter_map(|block| match block {
            Content::ToolCall { id, name, arguments, .. } => Some((id.as_str(), name.as_str(), arguments.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, vec![("call-1", "read", json!({"path": "src/main.rs"}))], "one call, not duplicated by the exec frame");
    let deltas: String = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ToolCallDelta { partial_json, .. } => Some(partial_json.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, r#"{"path":"src/main.rs"}"#, "cumulative snapshots stream as suffixes");
    assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCallStart { name, .. } if name == "read")));
}

#[test]
fn an_exec_only_mcp_call_is_synthesized() {
    let server = fake_cursor(|index, _| match index {
        0 => vec![exec(1, 11, |args| mcp_args(args, "call-x", "read", &json!({"path": "a"})))],
        _ => vec![turn_ended(0, 1, 0), end_ok(), Out::Close],
    });
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("go")]), &opts("session-exec"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::ToolUse);
    assert!(matches!(&message.content[0], Content::ToolCall { id, arguments, .. } if id == "call-x" && *arguments == json!({"path": "a"})));
}

#[test]
fn request_context_blobs_prechecks_and_queries_are_answered() {
    let system_blob_id = Sha256::digest(json!({"role": "system", "content": "You are dove."}).to_string()).to_vec();
    let server = fake_cursor(move |index, _| {
        match index {
            0 => vec![
                exec(1, 10, |_| {}),
                Out::Frame(server_frame(|message| {
                    message.message(4, |kv| {
                        kv.uint(1, 9).message(2, |get| {
                            get.bytes(1, &system_blob_id);
                        });
                    });
                })),
                Out::Frame(server_frame(|message| {
                    message.message(4, |kv| {
                        kv.uint(1, 10).message(3, |set| {
                            set.bytes(1, b"id").bytes(2, b"data");
                        });
                    });
                })),
                exec(2, 41, |_| {}),
                Out::Frame(server_frame(|message| {
                    message.message(7, |query| {
                        query.uint(1, 4).message(2, |_| {});
                    });
                })),
                exec(3, 7, |read| {
                    read.string(1, "x");
                }),
            ],
            // requestContext, getBlob, setBlob, precheck, query, throw, then
            // the throw's streamClose: end once all seven arrived.
            7 => vec![text_delta("done"), turn_ended(0, 1, 0), end_ok(), Out::Close],
            _ => Vec::new(),
        }
    });
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-ctx"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
    let _run = server.appends.recv().unwrap();
    let replies: Vec<Vec<u8>> = (1..=7).map(|_| server.appends.recv().unwrap().2).collect();

    let context = Msg::decode(&replies[0]).unwrap().msg(2).unwrap();
    assert_eq!(context.uint(1), 1);
    let request_context = context.msg(10).unwrap().msg(1).unwrap().msg(1).unwrap();
    assert_eq!(request_context.msg(2).unwrap().string(2), "You are dove.");
    assert_eq!(request_context.msg(7).unwrap().string(1), "read");

    let get = Msg::decode(&replies[1]).unwrap().msg(3).unwrap();
    assert_eq!(get.uint(1), 9);
    let blob = get.msg(2).unwrap().bytes(1).unwrap().to_vec();
    assert_eq!(serde_json::from_slice::<Json>(&blob).unwrap(), json!({"role": "system", "content": "You are dove."}));

    let set = Msg::decode(&replies[2]).unwrap().msg(3).unwrap();
    assert_eq!(set.uint(1), 10);
    assert!(set.has(3));

    let precheck = Msg::decode(&replies[3]).unwrap().msg(2).unwrap();
    assert_eq!(precheck.msg(41).unwrap().bool(1), false, "nothing is allowlisted");

    let query = Msg::decode(&replies[4]).unwrap().msg(6).unwrap();
    assert_eq!(query.uint(1), 4);
    assert!(query.msg(2).unwrap().has(1), "web search approved");

    let throw = Msg::decode(&replies[5]).unwrap().msg(5).unwrap().msg(2).unwrap();
    assert_eq!(throw.uint(1), 3);
    assert_eq!(throw.string(2), "No handler for exec message of type readArgs");
    assert_eq!(throw.string(4), "exec_variant_unsupported");
    let close = Msg::decode(&replies[6]).unwrap().msg(5).unwrap().msg(1).unwrap();
    assert_eq!(close.uint(1), 3);
}

#[test]
fn an_end_stream_error_settles_the_turn_with_its_class() {
    let server = fake_cursor(|_, _| {
        vec![text_delta("partial"), end_error(json!({"error": {"code": "resource_exhausted"}})), Out::Close]
    });
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-err"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::Error);
    let error = message.error_message.unwrap();
    assert_eq!(error, "HTTP 429: Connect error resource_exhausted: Unknown error");
    assert_eq!(crate::http::classify_error(None, &error), crate::types::ErrorClass::Retryable);
    assert!(matches!(&message.content[0], Content::Text { text, .. } if text == "partial"));
}

#[test]
fn a_stream_cut_before_turn_ended_is_incomplete_unless_the_last_step_completed() {
    let server = fake_cursor(|_, _| vec![text_delta("half"), Out::Close]);
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-cut"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::Error);
    let error = message.error_message.unwrap();
    assert_eq!(crate::http::classify_error(None, &error), crate::types::ErrorClass::Retryable, "{error}");

    let server = fake_cursor(|_, _| vec![text_delta("whole"), interaction(17, |_| {}), Out::Close]);
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-cut-2"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
}

#[test]
fn an_unknown_normalized_model_retries_with_the_verbatim_slug() {
    let mut detail = Enc::new();
    detail.uint(1, 5);
    let value = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, detail.finish());
    let server = fake_cursor(move |index, message| {
        let requested = message.msg(1).unwrap().msg(9).unwrap();
        match index {
            0 => {
                assert_eq!(requested.string(1), "gpt-5.2");
                vec![
                    end_error(json!({"error": {"code": "not_found", "details": [{"type": "aiserver.v1.ErrorDetails", "value": value}]}})),
                    Out::Close,
                ]
            }
            _ => {
                assert_eq!(requested.string(1), "gpt-5.2-high");
                assert!(!requested.has(3));
                vec![text_delta("ok"), turn_ended(0, 1, 0), end_ok(), Out::Close]
            }
        }
    });
    let model = cursor_model(&server.base, "gpt-5.2-high");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &opts("session-404"), &api_key("t"));
    assert_eq!(message.stop_reason, StopReason::Stop, "{:?}", message.error_message);
    assert_eq!(server.runs.iter().take(2).count(), 2);
}

#[test]
fn a_later_request_resumes_with_results_and_the_cached_checkpoint() {
    let (states_tx, states) = mpsc::channel::<Vec<u8>>();
    let server = fake_cursor(move |_, message| {
        let Some(run) = message.msg(1) else { return Vec::new() };
        states_tx.send(run.bytes(1).unwrap().to_vec()).unwrap();
        states_tx.send(run.bytes(2).unwrap().to_vec()).unwrap();
        // A checkpoint carrying a todo blob (field 3) next to the history.
        let mut checkpoint = Enc::new();
        for (field, value) in &Msg::decode(run.bytes(1).unwrap()).unwrap().fields {
            checkpoint.raw_field(*field, value);
        }
        checkpoint.bytes_always(3, b"todo-blob");
        let checkpoint = checkpoint.finish();
        vec![
            text_delta("ok"),
            Out::Frame(server_frame(|message| {
                message.bytes_always(3, &checkpoint);
            })),
            turn_ended(0, 1, 0),
            end_ok(),
            Out::Close,
        ]
    });
    let model = cursor_model(&server.base, "composer-2.5");
    let (_, first) = collect(&CursorProvider, &model, &ctx(vec![user("read")]), &opts("session-resume"), &api_key("t"));
    assert_eq!(first.stop_reason, StopReason::Stop);
    let _ = (states.recv().unwrap(), states.recv().unwrap());

    let call = Message::Assistant(crate::types::AssistantMessage {
        content: vec![Content::ToolCall { id: "c1".into(), name: "read".into(), arguments: json!({"path": "a"}), thought_signature: None }],
        stop_reason: StopReason::ToolUse,
        ..first
    });
    let result = Message::ToolResult(ToolResultMessage {
        tool_call_id: "c1".into(),
        tool_name: "read".into(),
        content: vec![Content::Text { text: "contents".into(), text_signature: None }],
        is_error: false,
        timestamp: 5,
    });
    let (_, second) = collect(
        &CursorProvider,
        &model,
        &ctx(vec![user("read"), call, result]),
        &opts("session-resume"),
        &api_key("t"),
    );
    assert_eq!(second.stop_reason, StopReason::Stop, "{:?}", second.error_message);
    let state = states.recv().unwrap();
    let action = states.recv().unwrap();
    assert!(Msg::decode(&action).unwrap().has(2), "trailing results resume");
    let state = Msg::decode(&state).unwrap();
    assert_eq!(state.all_bytes(3), vec![&b"todo-blob"[..]], "the checkpoint's side fields carry over");
    assert_eq!(state.all_bytes(8).len(), 1, "one rebuilt turn");
}

#[test]
fn mcp_argument_values_decode() {
    let mut args = Enc::new();
    args.map_entry(2, "n", &encode_json_value(&json!(3)));
    args.map_entry(2, "list", &encode_json_value(&json!("[1,2]")));
    args.map_entry(2, "raw", b"plain text");
    let bytes = args.finish();
    let decoded = decode_args(&Msg::decode(&bytes).unwrap());
    assert_eq!(decoded["n"], json!(3));
    assert_eq!(decoded["list"], json!([1, 2]), "a JSON string holding an array is parsed");
    assert_eq!(decoded["raw"], json!("plain text"));
    assert_eq!(decode_json_value(&encode_json_value(&json!(null))).unwrap(), Json::Null);

    let mut streamed = serde_json::Map::from_iter([("tasks".to_owned(), json!([{"a": 1}])), ("x".to_owned(), json!(1))]);
    merge_args(&mut streamed, serde_json::Map::from_iter([("tasks".to_owned(), json!("[...]")), ("x".to_owned(), json!(2))]));
    assert_eq!(Json::Object(streamed), json!({"tasks": [{"a": 1}], "x": 2}));
}

#[test]
fn a_missing_token_fails_before_any_request() {
    let model = cursor_model("http://127.0.0.1:9", "composer-2.5");
    let (_, message) = collect(&CursorProvider, &model, &ctx(vec![user("hi")]), &StreamOptions::default(), &api_key(""));
    assert_eq!(message.stop_reason, StopReason::Error);
    assert!(message.error_message.unwrap().contains("sign in to Cursor"));
}

use sha2::{Digest, Sha256};
