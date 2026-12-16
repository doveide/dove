//! Hub tests against a real MCP server: this test binary re-run as a child
//! speaking stdio, a streamable-HTTP server on 127.0.0.1, and a server on
//! the older HTTP+SSE transport. The HTTP server and the config helpers are
//! shared with the runtime and flow tests.

use core::prelude::v1::test;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use dove_llm::{Content, Json};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt as _,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
        ListPromptsResult, ListToolsResult, PaginatedRequestParams, Prompt, PromptArgument, PromptMessage, Role as McpRole, ServerConfig,
    },
    service::RequestContext,
};
use serde_json::json;

use super::{McpChange, McpHub, McpServerConfig, McpStatus, McpTransport, config::DEFAULT_TIMEOUT, deferred::McpSnapshot};
use crate::{
    flow::McpAllow,
    tools::{Tier, Tool, testing::Harness},
};

/// What a test server saw.
#[derive(Default)]
pub(crate) struct TestState {
    /// `(tool, arguments)` of the posting tools (`post_message`,
    /// `create_issue`).
    pub(crate) posts: Mutex<Vec<(String, Json)>>,
    /// Requests' headers (HTTP).
    pub(crate) headers: Mutex<Vec<http::HeaderMap>>,
    /// Calls the client cancelled.
    pub(crate) cancelled: Mutex<Vec<String>>,
    counter: AtomicI64,
    extra: AtomicBool,
}

/// The test server's tools; `extra` once `add_tool` ran.
fn tool_list(extra: bool) -> Json {
    let object = |properties: Json, required: Json| json!({ "type": "object", "properties": properties, "required": required });
    let mut tools = vec![
        json!({ "name": "increment", "description": "Add one to the counter and return it.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "get", "description": "Read the counter.", "inputSchema": object(json!({}), json!([])) }),
        json!({
            "name": "echo",
            "description": "Return the arguments it was sent.",
            "inputSchema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": { "text": { "type": "string" }, "note": { "type": "string" }, "filter": { "type": "object" } },
                "required": ["text"]
            }
        }),
        json!({ "name": "fail", "description": "Always fails.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "slow", "description": "Waits until cancelled.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "progress", "description": "Reports three steps.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "roots", "description": "Lists the client's roots.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "add_tool", "description": "Adds the tool `extra`.", "inputSchema": object(json!({}), json!([])) }),
        json!({ "name": "test_snap", "inputSchema": object(json!({}), json!([])) }),
        json!({
            "name": "post_message",
            "description": "Post a message to a channel.",
            "inputSchema": object(json!({ "channel": { "type": "string" }, "text": { "type": "string" } }), json!(["channel", "text"]))
        }),
        json!({
            "name": "create_issue",
            "description": "Create an issue.",
            "inputSchema": object(json!({ "team": { "type": "string" }, "title": { "type": "string" }, "description": { "type": "string" } }), json!(["title"]))
        }),
        json!({ "name": "decompile", "description": "Decompile a function.", "inputSchema": object(json!({ "address": { "type": "string" } }), json!([])) }),
        json!({ "name": "get_function", "description": "Describe a function.", "inputSchema": object(json!({ "address": { "type": "string" } }), json!([])) }),
        json!({
            "name": "write_file",
            "description": "Write text to a file.",
            "inputSchema": object(json!({ "path": { "type": "string" }, "content": { "type": "string" } }), json!(["path", "content"]))
        }),
        json!({
            "name": "move_file",
            "description": "Move a file.",
            "inputSchema": object(json!({ "source": { "type": "string" }, "destination": { "type": "string" } }), json!(["source", "destination"]))
        }),
    ];
    if extra {
        tools.push(json!({ "name": "extra", "description": "Added later.", "inputSchema": object(json!({}), json!([])) }));
    }
    json!({ "tools": tools })
}

/// Where a stdio test server writes what it saw (it runs in another
/// process).
fn child_log(dir: &Path, line: &str) {
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("log.txt")) {
        let _ = writeln!(file, "{line}");
    }
}

#[derive(Clone)]
struct TestServer {
    state: Arc<TestState>,
    /// A stdio child's directory for its log, counter and pid files.
    dir: Option<PathBuf>,
    /// Exit the process right after the first listing.
    exit_after_list: bool,
}

fn text_result(text: impl Into<String>, is_error: bool) -> CallToolResponse {
    let result: CallToolResult =
        serde_json::from_value(json!({ "content": [{ "type": "text", "text": text.into() }], "isError": is_error })).unwrap();
    CallToolResponse::Complete(result)
}

impl ServerHandler for TestServer {
    fn get_info(&self) -> ServerConfig {
        serde_json::from_value(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": { "tools": { "listChanged": true }, "prompts": { "listChanged": true } },
            "serverInfo": { "name": "dove-test", "version": "1" },
            "instructions": "  Count with increment.  "
        }))
        .unwrap()
    }

    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let prompt = Prompt::new(
            "review_pr",
            Some("Review a pull request"),
            Some(vec![PromptArgument::new("number").with_required(true), PromptArgument::new("focus").with_required(false)]),
        );
        Ok(ListPromptsResult { prompts: vec![prompt], ..Default::default() })
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if request.name != "review_pr" {
            return Err(ErrorData::invalid_params("unknown prompt", None));
        }
        let num = request.arguments.as_ref().and_then(|args| args.get("number")).and_then(|v| v.as_str()).unwrap_or("?");
        let focus = request.arguments.as_ref().and_then(|args| args.get("focus")).and_then(|v| v.as_str()).unwrap_or("general");
        let result = GetPromptResult::new(vec![PromptMessage::new_text(McpRole::User, format!("Review PR #{num} focusing on {focus}."))]);
        Ok(GetPromptResponse::Complete(result))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        if self.exit_after_list {
            tokio::spawn(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                std::process::exit(0);
            });
        }
        Ok(serde_json::from_value(tool_list(self.state.extra.load(Ordering::SeqCst))).unwrap())
    }

    #[allow(deprecated)]
    async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        let args = Json::Object(request.arguments.clone().unwrap_or_default());
        let name = request.name.to_string();
        Ok(match name.as_str() {
            "increment" => text_result((self.state.counter.fetch_add(1, Ordering::SeqCst) + 1).to_string(), false),
            "get" => text_result(self.state.counter.load(Ordering::SeqCst).to_string(), false),
            "echo" => text_result(args.to_string(), false),
            "fail" => text_result("boom", true),
            "test_snap" | "extra" | "decompile" | "get_function" => text_result(format!("{name} ran"), false),
            "slow" => {
                tokio::select! {
                    () = context.ct.cancelled() => {
                        self.state.cancelled.lock().unwrap().push(name.clone());
                        if let Some(dir) = &self.dir {
                            child_log(dir, "cancelled");
                        }
                        text_result("cancelled", true)
                    },
                    () = tokio::time::sleep(Duration::from_secs(30)) => text_result("finished", false),
                }
            }
            "progress" => {
                let token = context.meta.get_progress_token();
                for step in 1..=3 {
                    if let Some(token) = &token {
                        let params = serde_json::from_value(json!({
                            "progressToken": token, "progress": step, "total": 3, "message": format!("step {step}")
                        }))
                        .unwrap();
                        let _ = context.peer.notify_progress(params).await;
                    }
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                text_result("done", false)
            }
            "roots" => match context.peer.list_roots().await {
                Ok(roots) => text_result(roots.roots.iter().map(|root| root.uri.clone()).collect::<Vec<_>>().join("\n"), false),
                Err(error) => text_result(error.to_string(), true),
            },
            "add_tool" => {
                self.state.extra.store(true, Ordering::SeqCst);
                let _ = context.peer.notify_tool_list_changed().await;
                text_result("added", false)
            }
            "post_message" | "create_issue" => {
                self.state.posts.lock().unwrap().push((name.clone(), args));
                text_result("posted", false)
            }
            "write_file" | "move_file" => {
                let arg = |key: &str| args.get(key).and_then(Json::as_str).unwrap_or_default().to_owned();
                let done = if name == "write_file" {
                    std::fs::write(arg("path"), arg("content"))
                } else {
                    std::fs::rename(arg("source"), arg("destination"))
                };
                match done {
                    Ok(()) => text_result("done", false),
                    Err(error) => text_result(error.to_string(), true),
                }
            }
            _ => return Err(ErrorData::invalid_params(format!("no tool {name}"), None)),
        })
    }
}

// ---------------------------------------------------------------- stdio

/// The stdio server, when this binary runs as one (`DOVE_MCP_TEST_SERVER`
/// set); a no-op in a normal test run.
#[test]
fn stdio_child() {
    if std::env::var_os("DOVE_MCP_TEST_SERVER").is_none() {
        return;
    }
    let dir = PathBuf::from(std::env::var("DOVE_MCP_TEST_DIR").unwrap());
    let mode = std::env::var("DOVE_MCP_TEST_MODE").unwrap_or_default();
    let spawn = {
        let counter = dir.join("spawns.txt");
        let n = std::fs::read_to_string(&counter).ok().and_then(|text| text.trim().parse::<u32>().ok()).unwrap_or(0) + 1;
        std::fs::write(&counter, n.to_string()).unwrap();
        n
    };
    let exit_after_list = match mode.as_str() {
        // The first process exits right after listing; later ones stay.
        "once" => spawn == 1,
        // The first process exits right after listing; later ones die at
        // start, saying why.
        "fragile" if spawn == 1 => true,
        "fragile" => {
            eprintln!("fatal: no API key");
            std::thread::sleep(Duration::from_millis(100));
            std::process::exit(1)
        }
        _ => false,
    };
    if mode == "grandchild" {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["mcp::tests::sleeper_child", "--exact", "--nocapture"])
            .env("DOVE_MCP_TEST_SLEEPER", "1")
            .env_remove("DOVE_MCP_TEST_SERVER")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::fs::write(dir.join("grandchild.pid"), child.id().to_string()).unwrap();
        // Reaped in the background: the server serves on while it runs, and
        // the test checks it ends with the server.
        std::thread::spawn(move || child.wait());
    }
    eprintln!("dove test server starting");
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let server = TestServer { state: Arc::default(), dir: Some(dir), exit_after_list };
        let service = server.serve(rmcp::transport::stdio()).await.unwrap();
        let _ = service.waiting().await;
    });
    std::process::exit(0);
}

/// A process that just sleeps (a stdio server's own child).
#[test]
fn sleeper_child() {
    if std::env::var_os("DOVE_MCP_TEST_SLEEPER").is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("dove-mcp-{tag}-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("log.txt")).unwrap_or_default()
    }

    pub(crate) fn spawns(&self) -> u32 {
        std::fs::read_to_string(self.0.join("spawns.txt")).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn stdio(name: &str, scratch: &Scratch, mode: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        transport: McpTransport::Stdio {
            command: std::env::current_exe().unwrap().to_string_lossy().into_owned(),
            args: vec!["mcp::tests::stdio_child".into(), "--exact".into(), "--nocapture".into()],
            env: vec![
                ("DOVE_MCP_TEST_SERVER".into(), "1".into()),
                ("DOVE_MCP_TEST_DIR".into(), scratch.0.to_string_lossy().into_owned()),
                ("DOVE_MCP_TEST_MODE".into(), mode.into()),
            ],
            cwd: None,
        },
        timeout: Duration::from_secs(20),
        enabled: true,
        instructions: true,
        needs_approval: false,
        trust_hints: true,
    }
}

/// A remote server called `remote` at `url`.
pub(crate) fn remote(url: &str) -> McpServerConfig {
    named_remote("remote", url)
}

/// A remote server called `name` at `url`.
pub(crate) fn named_remote(name: &str, url: &str) -> McpServerConfig {
    McpServerConfig {
        name: name.into(),
        transport: McpTransport::Http { url: url.into(), headers: Vec::new() },
        timeout: DEFAULT_TIMEOUT,
        enabled: true,
        instructions: true,
        needs_approval: false,
        trust_hints: true,
    }
}

fn find(hub: &McpHub, name: &str) -> Arc<dyn Tool> {
    hub.tools()
        .into_iter()
        .find(|tool| tool.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}: {:?}", hub.tools().iter().map(|tool| tool.spec().name).collect::<Vec<_>>()))
}

fn all_text(output: &crate::tools::ToolOutput) -> String {
    output
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn status(hub: &McpHub, server: &str) -> McpStatus {
    hub.statuses().into_iter().find(|(name, _)| name == server).map(|(_, status)| status).unwrap()
}

/// Abort a call after a moment and check it ends quickly as aborted.
fn abort_slow_call(tool: &dyn Tool) {
    let harness = Harness::new();
    let abort = harness.abort.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        abort.abort();
    });
    let started = Instant::now();
    let output = harness.run(tool, json!({}));
    assert!(output.is_error);
    assert!(all_text(&output).contains("aborted"), "{}", all_text(&output));
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
}

#[test]
fn stdio_end_to_end() {
    let scratch = Scratch::new("stdio");
    let root = scratch.0.join("My Project");
    std::fs::create_dir_all(&root).unwrap();
    let hub = McpHub::start(vec![stdio("test", &scratch, "normal")], vec![root.clone()], None);
    let changes = hub.subscribe();
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "test"), McpStatus::Connected);

    let names: Vec<String> = hub.tools().iter().map(|tool| tool.spec().name).collect();
    assert!(names.contains(&"mcp__test_increment".to_owned()), "{names:?}");
    assert!(names.contains(&"mcp__test_snap".to_owned()), "the server's prefix isn't repeated: {names:?}");
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "sorted by name");
    let increment = find(&hub, "mcp__test_increment");
    let spec = increment.spec();
    assert_eq!(spec.description, "Add one to the counter and return it.");
    assert!(!spec.strict);
    assert_eq!(increment.tier(&json!({})).tier, Tier::Write);
    assert_eq!(find(&hub, "mcp__test_echo").spec().parameters.get("$schema"), None);
    assert!(find(&hub, "mcp__test_snap").spec().description.contains("`test`"), "a missing description names the server");
    assert_eq!(hub.instructions(), [("test".to_owned(), "Count with increment.".to_owned())]);

    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(increment.as_ref(), json!({}))), "1");
    let echoed = harness.run(find(&hub, "mcp__test_echo").as_ref(), json!({ "text": "", "note": null, "filter": {}, "other": 1 }));
    assert_eq!(
        serde_json::from_str::<Json>(&harness.text(&echoed)).unwrap(),
        json!({ "text": "", "filter": {}, "other": 1 }),
        "only a null the schema doesn't allow is left out"
    );
    let failed = harness.run(find(&hub, "mcp__test_fail").as_ref(), json!({}));
    assert!(failed.is_error && all_text(&failed) == "MCP tool `fail` on `test` failed:\nboom", "{failed:?}");
    let roots = harness.run(find(&hub, "mcp__test_roots").as_ref(), json!({}));
    assert_eq!(harness.text(&roots), super::connect::file_uri(&root));
    assert!(harness.text(&roots).contains("My%20Project"));

    let progress = harness.run(find(&hub, "mcp__test_progress").as_ref(), json!({}));
    assert_eq!(harness.text(&progress), "done");
    assert_eq!(*harness.progress.lock().unwrap(), "step 1 (1/3)\nstep 2 (2/3)\nstep 3 (3/3)\n");

    // A changed tool list is picked up.
    while changes.try_recv().is_ok() {}
    harness.run(find(&hub, "mcp__test_add_tool").as_ref(), json!({}));
    wait_for(
        "the changed tool list",
        Duration::from_secs(10),
        || matches!(changes.try_recv(), Ok(McpChange::ToolsChanged { server }) if server == "test"),
    );
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__test_extra").as_ref(), json!({}))), "extra ran");

    abort_slow_call(find(&hub, "mcp__test_slow").as_ref());
    wait_for("the server to see the cancel", Duration::from_secs(5), || scratch.log().contains("cancelled"));

    let started = Instant::now();
    hub.shutdown(Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(6), "shutdown took {:?}", started.elapsed());
    assert!(hub.tools().is_empty() && hub.instructions().is_empty());
    let late = harness.run(increment.as_ref(), json!({}));
    assert!(late.is_error && harness.text(&late).contains("shut down"), "{late:?}");
}

#[test]
fn a_lost_server_reconnects_on_the_next_call() {
    let scratch = Scratch::new("once");
    let hub = McpHub::start(vec![stdio("test", &scratch, "once")], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    let increment = find(&hub, "mcp__test_increment");
    wait_for("the drop", Duration::from_secs(10), || matches!(status(&hub, "test"), McpStatus::Disconnected(_)));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(scratch.spawns(), 1, "nothing reconnects in the background");
    assert!(!hub.tools().is_empty(), "its tools stay listed");
    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(increment.as_ref(), json!({}))), "1", "the call reconnected it");
    assert_eq!(scratch.spawns(), 2);
    assert_eq!(status(&hub, "test"), McpStatus::Connected);
    hub.shutdown(Duration::from_secs(5));
}

#[test]
fn a_server_that_keeps_exiting_at_start_is_marked_failing() {
    let scratch = Scratch::new("fragile");
    let hub = McpHub::start(vec![stdio("test", &scratch, "fragile")], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    let get = find(&hub, "mcp__test_get");
    wait_for("the first exit", Duration::from_secs(10), || matches!(status(&hub, "test"), McpStatus::Disconnected(_)));
    let harness = Harness::new();
    let second = harness.run(get.as_ref(), json!({}));
    assert!(second.is_error && harness.text(&second).contains("couldn't reconnect"), "{second:?}");
    assert!(matches!(status(&hub, "test"), McpStatus::Disconnected(_)), "two exits: not failing yet");
    let third = harness.run(get.as_ref(), json!({}));
    let McpStatus::Failed(why) = status(&hub, "test") else { panic!("{:?}", hub.statuses()) };
    assert!(why.contains("3 times in a row") && why.contains("fatal: no API key"), "{why}");
    assert!(third.is_error && harness.text(&third).contains("fatal: no API key"), "{third:?}");
    assert_eq!(scratch.spawns(), 3);
    let fourth = harness.run(get.as_ref(), json!({}));
    assert!(fourth.is_error && harness.text(&fourth).contains("Retry"), "{fourth:?}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(scratch.spawns(), 3, "a failing server isn't started for calls");
    hub.reconnect("test");
    wait_for("the retry", Duration::from_secs(10), || scratch.spawns() == 4);
    hub.shutdown(Duration::from_secs(5));
}

#[test]
fn missing_disabled_and_no_servers_settle() {
    let mut missing = named_remote("missing", "unused");
    missing.transport = McpTransport::Stdio { command: "dove-no-such-program-xyz".into(), args: vec![], env: vec![], cwd: None };
    let mut off = named_remote("off", "http://127.0.0.1:9/mcp");
    off.enabled = false;
    let started = Instant::now();
    let hub = McpHub::start(vec![missing, off], vec![], None);
    hub.wait_ready(Duration::from_secs(10));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(matches!(status(&hub, "missing"), McpStatus::Disconnected(why) if why.contains("dove-no-such-program-xyz")));
    assert_eq!(status(&hub, "off"), McpStatus::Disabled);
    assert!(hub.tools().is_empty() && hub.instructions().is_empty());
    let harness = Harness::new();
    assert!(harness.text(&hub.call_tool("off", "get", json!({}), &harness.cx())).contains("turned off"));
    assert!(harness.text(&hub.call_tool("nope", "get", json!({}), &harness.cx())).contains("no MCP server"));
    hub.shutdown(Duration::from_secs(2));

    let empty = McpHub::start(Vec::new(), vec![], None);
    let started = Instant::now();
    empty.wait_ready(Duration::from_secs(10));
    assert!(started.elapsed() < Duration::from_millis(100));
}

#[test]
fn a_project_server_waits_for_approval() {
    let scratch = Scratch::new("approve");
    let mut config = stdio("test", &scratch, "normal");
    config.needs_approval = true;
    let line = super::command_line(&config.transport).unwrap();
    let hub = McpHub::start(vec![config], vec![], None);
    let changes = hub.subscribe();
    hub.wait_ready(Duration::from_secs(5));
    assert_eq!(status(&hub, "test"), McpStatus::NeedsApproval);
    assert_eq!(changes.try_recv().unwrap(), McpChange::Status { server: "test".into(), status: McpStatus::NeedsApproval });
    assert_eq!(scratch.spawns(), 0, "nothing ran");
    hub.allow("test", "another command");
    hub.wait_ready(Duration::from_secs(5));
    assert_eq!(status(&hub, "test"), McpStatus::NeedsApproval, "only the command you allowed starts");
    hub.allow("test", &line);
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "test"), McpStatus::Connected);
    hub.shutdown(Duration::from_secs(5));
}

#[test]
fn a_local_server_s_own_children_end_with_it() {
    let scratch = Scratch::new("tree");
    let hub = McpHub::start(vec![stdio("test", &scratch, "grandchild")], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "test"), McpStatus::Connected);
    let pid: u32 = std::fs::read_to_string(scratch.0.join("grandchild.pid")).unwrap().trim().parse().unwrap();
    assert!(dove_os::process::alive(pid), "the grandchild runs");
    hub.shutdown(Duration::from_secs(5));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while dove_os::process::alive(pid) {
        assert!(std::time::Instant::now() < deadline, "the server's own child ended with it");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------- HTTP

/// A streamable-HTTP test server on 127.0.0.1.
pub(crate) struct HttpServer {
    pub(crate) url: String,
    pub(crate) state: Arc<TestState>,
    bearer: Option<&'static str>,
    /// Kept open across [`Self::restart`]: macOS can keep a just-closed
    /// listener's port busy for a few milliseconds, so binding it again fails.
    listener: std::net::TcpListener,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HttpServer {
    /// A server without sign-in on a free port.
    pub(crate) fn start() -> Self {
        Self::serve(None, 0)
    }

    /// A server on `port` (0: any) that wants `Bearer <bearer>` when given.
    pub(crate) fn serve(bearer: Option<&'static str>, port: u16) -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|error| panic!("binding 127.0.0.1:{port}: {error}"));
        Self::listen(listener, bearer)
    }

    /// The server going away and coming back on the same port: its sessions
    /// and connections end, and the new one starts with fresh state.
    pub(crate) fn restart(mut self) -> Self {
        self.stop();
        Self::listen(self.listener.try_clone().unwrap(), self.bearer)
    }

    fn listen(listener: std::net::TcpListener, bearer: Option<&'static str>) -> Self {
        let port = listener.local_addr().unwrap().port();
        let serving = listener.try_clone().unwrap();
        serving.set_nonblocking(true).unwrap();
        let state = Arc::new(TestState::default());
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let shared = state.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(serving).unwrap();
                let handler_state = shared.clone();
                let service = rmcp::transport::streamable_http_server::StreamableHttpService::new(
                    move || Ok(TestServer { state: handler_state.clone(), dir: None, exit_after_list: false }),
                    Arc::new(rmcp::transport::streamable_http_server::session::local::LocalSessionManager::default()),
                    rmcp::transport::StreamableHttpServerConfig::default(),
                );
                let service = Arc::new(service);
                let app = axum::Router::new().route(
                    "/mcp",
                    axum::routing::any(move |request: axum::extract::Request| {
                        let (service, state) = (service.clone(), shared.clone());
                        async move {
                            state.headers.lock().unwrap().push(request.headers().clone());
                            if let Some(bearer) = bearer {
                                let expected = format!("Bearer {bearer}");
                                let given = request.headers().get("authorization").and_then(|value| value.to_str().ok());
                                if given != Some(expected.as_str()) {
                                    return axum::response::Response::builder()
                                        .status(401)
                                        .header("www-authenticate", "Bearer realm=\"test\"")
                                        .body(axum::body::Body::empty())
                                        .unwrap();
                                }
                            }
                            service.handle(request).await.map(axum::body::Body::new)
                        }
                    }),
                );
                // Stopping drops open connections too, like a server that went away.
                tokio::select! {
                    _ = axum::serve(listener, app) => {},
                    _ = stopped => {},
                }
            });
            runtime.shutdown_timeout(Duration::from_millis(100));
        });
        Self { url: format!("http://127.0.0.1:{port}/mcp"), state, bearer, listener, stop: Some(stop), thread: Some(thread) }
    }

    fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// The session ids requests carried.
    fn sessions(&self) -> Vec<String> {
        self.state
            .headers
            .lock()
            .unwrap()
            .iter()
            .filter_map(|headers| headers.get("mcp-session-id").and_then(|value| value.to_str().ok()).map(str::to_owned))
            .collect()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn http_end_to_end() {
    let server = HttpServer::start();
    let mut config = named_remote("My Server", &server.url);
    config.transport = McpTransport::Http {
        url: server.url.clone(),
        headers: vec![("Accept".into(), "text/plain".into()), ("X-Literal".into(), "plain value".into())],
    };
    let hub = McpHub::start(vec![config], vec![], None);
    let changes = hub.subscribe();
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "My Server"), McpStatus::Connected);
    assert_eq!(hub.instructions(), [("My Server".to_owned(), "Count with increment.".to_owned())]);
    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__my_server_increment").as_ref(), json!({}))), "1");
    let headers = server.state.headers.lock().unwrap().clone();
    let last = headers.last().unwrap();
    assert_eq!(last.get("x-literal").unwrap(), "plain value");
    assert_eq!(last.get("mcp-protocol-version").unwrap(), "2025-11-25", "the negotiated version on later requests");
    assert!(last.get("mcp-session-id").is_some());

    harness.run(find(&hub, "mcp__my_server_add_tool").as_ref(), json!({}));
    wait_for(
        "the changed tool list",
        Duration::from_secs(10),
        || matches!(changes.try_recv(), Ok(McpChange::ToolsChanged { server }) if server == "My Server"),
    );
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__my_server_extra").as_ref(), json!({}))), "extra ran");

    abort_slow_call(find(&hub, "mcp__my_server_slow").as_ref());
    wait_for("the server to see the cancel", Duration::from_secs(5), || !server.state.cancelled.lock().unwrap().is_empty());
    hub.shutdown(Duration::from_secs(5));
}

#[test]
fn a_restarted_server_gets_a_new_session() {
    let first = HttpServer::start();
    let hub = McpHub::start(vec![remote(&first.url)], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    let harness = Harness::new();
    let increment = find(&hub, "mcp__remote_increment");
    assert_eq!(harness.text(&harness.run(increment.as_ref(), json!({}))), "1");
    let old = first.sessions();
    assert!(!old.is_empty());
    let second = first.restart();
    wait_for("a working call on the new server", Duration::from_secs(20), || {
        harness.text(&harness.run(increment.as_ref(), json!({}))) == "1"
    });
    let sessions = second.sessions();
    assert!(sessions.iter().any(|session| !old.contains(session)), "the new server's session is used: {sessions:?}, old {old:?}");
    hub.shutdown(Duration::from_secs(5));
}

/// Tokens from a list, recording rejections.
struct FakeAuth {
    tokens: Mutex<Vec<&'static str>>,
    rejected: Mutex<Vec<String>>,
}

impl FakeAuth {
    fn new(tokens: &[&'static str]) -> Arc<Self> {
        Arc::new(Self { tokens: Mutex::new(tokens.to_vec()), rejected: Mutex::default() })
    }
}

impl super::McpAuth for FakeAuth {
    fn token(&self, _server_url: &str) -> Option<String> {
        self.tokens.lock().unwrap().first().map(|token| (*token).to_owned())
    }

    fn rejected(&self, server_url: &str) {
        self.rejected.lock().unwrap().push(server_url.to_owned());
        let mut tokens = self.tokens.lock().unwrap();
        if !tokens.is_empty() {
            tokens.remove(0);
        }
    }
}

#[test]
fn a_server_wanting_sign_in_settles_at_once() {
    let server = HttpServer::serve(Some("good"), 0);
    let started = Instant::now();
    let hub = McpHub::start(vec![remote(&server.url)], vec![], None);
    hub.wait_ready(Duration::from_secs(20));
    assert_eq!(status(&hub, "remote"), McpStatus::NeedsSignIn);
    assert!(started.elapsed() < Duration::from_secs(5), "no ladder: {:?}", started.elapsed());
    assert!(hub.tools().is_empty());
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn a_stale_token_is_reported_once_and_the_fresh_one_connects() {
    let server = HttpServer::serve(Some("good"), 0);
    let auth = FakeAuth::new(&["stale", "good"]);
    let hub = McpHub::start(vec![remote(&server.url)], vec![], Some(auth.clone() as Arc<dyn super::McpAuth>));
    hub.wait_ready(Duration::from_secs(20));
    assert_eq!(status(&hub, "remote"), McpStatus::Connected);
    assert_eq!(*auth.rejected.lock().unwrap(), std::slice::from_ref(&server.url));
    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__remote_increment").as_ref(), json!({}))), "1");
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn a_sign_in_after_start_connects_on_reconnect() {
    let server = HttpServer::serve(Some("good"), 0);
    let auth = FakeAuth::new(&[]);
    let hub = McpHub::start(vec![remote(&server.url)], vec![], Some(auth.clone() as Arc<dyn super::McpAuth>));
    hub.wait_ready(Duration::from_secs(20));
    assert_eq!(status(&hub, "remote"), McpStatus::NeedsSignIn);
    assert!(auth.rejected.lock().unwrap().is_empty(), "no token, nothing to reject");
    auth.tokens.lock().unwrap().push("good");
    hub.reconnect("remote");
    wait_for("the connection", Duration::from_secs(20), || status(&hub, "remote") == McpStatus::Connected);
    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__remote_increment").as_ref(), json!({}))), "1");
    hub.shutdown(Duration::from_secs(2));
}

// ---------------------------------------------------------------- HTTP+SSE

/// A server on the HTTP+SSE transport: `GET /sse` streams events,
/// `POST /messages` takes the client's messages, `POST /sse` (a
/// streamable-HTTP attempt) is refused with 405.
struct SseServer {
    url: String,
    state: Arc<TestState>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The server side of one HTTP+SSE session.
struct ChannelTransport {
    incoming: tokio::sync::mpsc::Receiver<rmcp::model::ClientJsonRpcMessage>,
    outgoing: tokio::sync::mpsc::Sender<rmcp::model::ServerJsonRpcMessage>,
}

impl rmcp::transport::Transport<RoleServer> for ChannelTransport {
    type Error = std::io::Error;

    fn send(&mut self, item: rmcp::model::ServerJsonRpcMessage) -> impl Future<Output = Result<(), std::io::Error>> + Send + 'static {
        let outgoing = self.outgoing.clone();
        async move { outgoing.send(item).await.map_err(|_| std::io::Error::other("stream closed")) }
    }

    fn receive(&mut self) -> impl Future<Output = Option<rmcp::model::ClientJsonRpcMessage>> + Send {
        self.incoming.recv()
    }

    async fn close(&mut self) -> Result<(), std::io::Error> {
        Ok(())
    }
}

impl SseServer {
    fn start() -> Self {
        use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
        let state = Arc::new(TestState::default());
        let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
        let (ready_tx, ready) = std::sync::mpsc::channel();
        let shared = state.clone();
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                ready_tx.send(listener.local_addr().unwrap().port()).unwrap();
                type Inbox = tokio::sync::mpsc::Sender<rmcp::model::ClientJsonRpcMessage>;
                let sessions: Arc<Mutex<HashMap<u32, Inbox>>> = Arc::default();
                let next = Arc::new(std::sync::atomic::AtomicU32::new(0));
                loop {
                    let accepted = tokio::select! {
                        accepted = listener.accept() => accepted,
                        _ = &mut stopped => return,
                    };
                    let Ok((stream, _)) = accepted else { continue };
                    let (sessions, next, state) = (sessions.clone(), next.clone(), shared.clone());
                    tokio::spawn(async move {
                        let mut stream = tokio::io::BufReader::new(stream);
                        let mut request_line = String::new();
                        if stream.read_line(&mut request_line).await.is_err() {
                            return;
                        }
                        let mut length = 0usize;
                        loop {
                            let mut line = String::new();
                            if stream.read_line(&mut line).await.unwrap_or(0) == 0 || line.trim().is_empty() {
                                break;
                            }
                            if let Some((name, value)) = line.split_once(':')
                                && name.eq_ignore_ascii_case("content-length")
                            {
                                length = value.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut body = vec![0; length];
                        let _ = stream.read_exact(&mut body).await;
                        let mut stream = stream.into_inner();
                        let path = request_line.split_whitespace().nth(1).unwrap_or_default().to_owned();
                        if request_line.starts_with("GET /sse") {
                            let id = next.fetch_add(1, Ordering::SeqCst);
                            let (inbox, incoming) = tokio::sync::mpsc::channel(16);
                            let (outgoing, mut replies) = tokio::sync::mpsc::channel(16);
                            sessions.lock().unwrap().insert(id, inbox);
                            let handler = TestServer { state: state.clone(), dir: None, exit_after_list: false };
                            tokio::spawn(async move {
                                if let Ok(service) = handler.serve(ChannelTransport { incoming, outgoing }).await {
                                    let _ = service.waiting().await;
                                }
                            });
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\nevent: endpoint\ndata: /messages?session={id}\n\n"
                            );
                            if stream.write_all(head.as_bytes()).await.is_err() {
                                return;
                            }
                            while let Some(reply) = replies.recv().await {
                                let event = format!("event: message\ndata: {}\n\n", serde_json::to_string(&reply).unwrap());
                                if stream.write_all(event.as_bytes()).await.is_err() {
                                    return;
                                }
                            }
                        } else if request_line.starts_with("POST /messages") {
                            let id: u32 = path.rsplit('=').next().and_then(|id| id.parse().ok()).unwrap_or(u32::MAX);
                            let inbox = sessions.lock().unwrap().get(&id).cloned();
                            let status = match (inbox, serde_json::from_slice(&body)) {
                                (Some(inbox), Ok(message)) => {
                                    let _ = inbox.send(message).await;
                                    "202 Accepted"
                                },
                                _ => "400 Bad Request",
                            };
                            let _ = stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                        } else {
                            let _ = stream
                                .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                        }
                    });
                }
            });
            runtime.shutdown_timeout(Duration::from_millis(100));
        });
        let port = ready.recv().unwrap();
        Self { url: format!("http://127.0.0.1:{port}/sse"), state, stop: Some(stop), thread: Some(thread) }
    }
}

impl Drop for SseServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[test]
fn legacy_sse_servers_work_by_type_and_by_fallback() {
    let server = SseServer::start();
    let mut by_type = named_remote("old", &server.url);
    by_type.transport = McpTransport::Sse { url: server.url.clone(), headers: Vec::new() };
    let fallback = named_remote("guessed", &server.url);
    let hub = McpHub::start(vec![by_type, fallback], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "old"), McpStatus::Connected);
    assert_eq!(status(&hub, "guessed"), McpStatus::Connected, "streamable HTTP refused, the old transport answered");
    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__old_increment").as_ref(), json!({}))), "1");
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__guessed_increment").as_ref(), json!({}))), "2");
    harness.run(find(&hub, "mcp__old_post_message").as_ref(), json!({ "channel": "#c", "text": "hi" }));
    assert_eq!(server.state.posts.lock().unwrap().len(), 1);
    hub.shutdown(Duration::from_secs(5));
}

// ---------------------------------------------------------------- built in

/// The test server as an app's built-in server: served on an in-memory
/// stream on a runtime of the test's, as dove serves Zword on its own.
struct InMemory {
    runtime: tokio::runtime::Handle,
    state: Arc<TestState>,
    /// The project each connection was opened for.
    opened: Mutex<Vec<PathBuf>>,
}

impl super::BuiltinServer for InMemory {
    fn name(&self) -> &str {
        "inmem"
    }

    fn open(&self, project: &Path) -> super::BuiltinOpen {
        self.opened.lock().unwrap().push(project.to_path_buf());
        let (client, ours) = tokio::io::duplex(64 * 1024);
        let server = TestServer { state: self.state.clone(), dir: None, exit_after_list: false };
        self.runtime.spawn(async move {
            if let Ok(service) = server.serve(ours).await {
                let _ = service.waiting().await;
            }
        });
        Box::pin(async move { Ok(client) })
    }
}

#[test]
fn builtin_end_to_end() {
    let scratch = Scratch::new("builtin");
    let root = scratch.0.join("project");
    std::fs::create_dir_all(&root).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let server = Arc::new(InMemory { runtime: runtime.handle().clone(), state: Arc::default(), opened: Mutex::default() });
    let config = super::builtin_config("inmem");
    assert_eq!(super::command_line(&config.transport), None, "nothing for the user to approve");
    let missing = super::builtin_config("absent");
    // A server of a file under the built-in Zword's name never runs.
    let impostor = McpServerConfig { name: "Zword".into(), ..remote("https://zword.example/mcp") };
    let builtins: super::Builtins = vec![server.clone()];
    let hub = McpHub::start_with(vec![config, missing, impostor], vec![root.clone()], None, builtins);
    hub.wait_ready(Duration::from_secs(10));
    assert_eq!(status(&hub, "inmem"), McpStatus::Connected);
    assert!(hub.statuses().iter().all(|(name, _)| name != "Zword"), "{:?}", hub.statuses());
    assert!(matches!(status(&hub, "absent"), McpStatus::Failed(_) | McpStatus::Disconnected(_)), "{:?}", status(&hub, "absent"));
    assert_eq!(*server.opened.lock().unwrap(), std::slice::from_ref(&root), "opened for the session's project");
    assert_eq!(hub.instructions(), [("inmem".to_owned(), "Count with increment.".to_owned())]);

    let harness = Harness::new();
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__inmem_increment").as_ref(), json!({}))), "1");
    assert_eq!(harness.text(&harness.run(find(&hub, "mcp__inmem_roots").as_ref(), json!({}))), super::connect::file_uri(&root));

    // Behind the gateway, as a large catalog is.
    let deferred = McpSnapshot::freeze(&hub, 0);
    assert!(deferred.block.as_deref().unwrap().contains("- mcp__inmem_increment: "));
    let call = gateway(&deferred, "mcp_call");
    assert_eq!(harness.text(&harness.run(call.as_ref(), json!({ "name": "mcp__inmem_increment" }))), "2");
    assert_eq!(call.delegate(&json!({ "name": "inmem_get" })), Some(("mcp__inmem_get".to_owned(), json!({}))));
    hub.shutdown(Duration::from_secs(5));
}

// ---------------------------------------------------------------- gateway

fn connected_http() -> (HttpServer, Arc<McpHub>) {
    let server = HttpServer::start();
    let hub = McpHub::start(vec![named_remote("alpha", &server.url)], vec![], None);
    hub.wait_ready(Duration::from_secs(30));
    assert_eq!(status(&hub, "alpha"), McpStatus::Connected);
    (server, hub)
}

fn gateway(snapshot: &McpSnapshot, name: &str) -> Arc<dyn Tool> {
    snapshot.tools.iter().find(|tool| tool.spec().name == name).cloned().unwrap()
}

#[test]
fn small_setups_are_direct_and_large_ones_deferred() {
    let (_server, hub) = connected_http();
    let direct = McpSnapshot::freeze(&hub, 100_000);
    assert!(!direct.deferred && direct.block.is_none());
    let names: Vec<String> = direct.tools.iter().map(|tool| tool.spec().name).collect();
    assert!(names.contains(&"mcp__alpha_increment".to_owned()));
    assert!(names.ends_with(&["mcp_search".to_owned(), "mcp_describe".to_owned(), "mcp_call".to_owned()]));

    let deferred = McpSnapshot::freeze(&hub, 0);
    assert!(deferred.deferred);
    let names: Vec<String> = deferred.tools.iter().map(|tool| tool.spec().name).collect();
    assert_eq!(names, ["mcp_search", "mcp_describe", "mcp_call"]);
    let table = deferred.block.as_deref().unwrap();
    assert!(table.starts_with(super::deferred::ROUTING_HEADING));
    assert!(table.contains("### alpha") && table.contains("- mcp__alpha_increment: Add one to the counter and return it."));
    assert_eq!(deferred.instructions, [("alpha".to_owned(), "Count with increment.".to_owned())]);
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn the_gateway_finds_describes_checks_and_calls() {
    let (server, hub) = connected_http();
    let snapshot = McpSnapshot::freeze(&hub, 0);
    let (search, describe, call) = (gateway(&snapshot, "mcp_search"), gateway(&snapshot, "mcp_describe"), gateway(&snapshot, "mcp_call"));
    let harness = Harness::new();

    let found = harness.text(&harness.run(search.as_ref(), json!({ "query": "post a message to a channel" })));
    assert!(found.starts_with("- mcp__alpha_post_message"), "{found}");
    assert!(found.lines().next().unwrap().contains("(requires: channel, text)"), "{found}");
    let none = harness.run(search.as_ref(), json!({ "query": "zebra", "server": "alpha" }));
    assert!(harness.text(&none).contains("No MCP tool"));

    let described = harness.text(&harness.run(describe.as_ref(), json!({ "name": "alpha_echo" })));
    assert!(described.starts_with("mcp__alpha_echo\n\nReturn the arguments it was sent."), "{described}");
    assert!(described.contains("\"required\": [\n    \"text\"\n  ]"), "{described}");
    let both = harness.text(&harness.run(describe.as_ref(), json!({ "names": ["mcp__alpha_get", "mcp__alpha_fail"] })));
    assert!(both.contains("Read the counter.") && both.contains("Always fails."));

    let wrong = harness.run(call.as_ref(), json!({ "name": "mcp__alpha_echo", "arguments": { "text": 5 } }));
    assert!(wrong.is_error && harness.text(&wrong).starts_with("argument `text` should be \"string\""), "{wrong:?}");
    assert!(harness.text(&wrong).contains("mcp_describe"));
    assert_eq!(harness.text(&harness.run(call.as_ref(), json!({ "name": "mcp__alpha_increment" }))), "1");
    assert_eq!(harness.text(&harness.run(call.as_ref(), json!({ "name": "alpha_increment", "arguments": "{}" }))), "2");
    let unknown = harness.run(call.as_ref(), json!({ "name": "mcp__alpha_nope" }));
    assert!(unknown.is_error && harness.text(&unknown).contains("mcp_search"));

    assert_eq!(call.tier(&json!({ "name": "mcp__alpha_get" })).tier, Tier::Write);
    assert_eq!(call.tier(&json!({ "name": "nothing" })).tier, Tier::Write);
    assert_eq!(search.tier(&json!({})).tier, Tier::Read);
    assert_eq!(describe.tier(&json!({})).tier, Tier::Read);
    assert_eq!(
        call.delegate(&json!({ "name": "alpha_get", "arguments": { "a": 1 } })),
        Some(("mcp__alpha_get".to_owned(), json!({ "a": 1 })))
    );
    drop(server);
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn the_project_files_a_call_changes_are_its_edits() {
    let (server, hub) = connected_http();
    let (write, moved) = (find(&hub, "mcp__alpha_write_file"), find(&hub, "mcp__alpha_move_file"));
    let harness = Harness::new();
    harness.write_file("notes.py", "x = 1\r\n");
    harness.write_file("old.txt", "keep\n");
    let path = |name: &str| harness.path(name).to_string_lossy().into_owned();
    let diffs = |output: crate::tools::ToolOutput| {
        assert!(!output.is_error, "{output:?}");
        output.details.more_diffs.into_iter().map(|diff| (diff.path, diff.old_text, diff.new_text)).collect::<Vec<_>>()
    };
    let before = std::time::SystemTime::now();

    let edited = harness.run(write.as_ref(), json!({ "path": path("notes.py"), "content": "x = 2\n" }));
    assert_eq!(
        diffs(edited),
        [(harness.path("notes.py"), Some("x = 1\n".to_owned()), "x = 2\n".to_owned())],
        "the texts as edit sees them"
    );
    assert!(harness.store.during_command(before), "the call ran as one of the session's commands");
    let created = harness.run(write.as_ref(), json!({ "path": path("new.py"), "content": "print(1)\n" }));
    assert_eq!(diffs(created), [(harness.path("new.py"), None, "print(1)\n".to_owned())]);
    let renamed = harness.run(moved.as_ref(), json!({ "destination": path("moved.txt"), "source": path("old.txt") }));
    assert_eq!(
        diffs(renamed),
        [(harness.path("old.txt"), Some("keep\n".to_owned()), String::new()), (harness.path("moved.txt"), None, "keep\n".to_owned())],
        "a move removes one file and makes another"
    );
    let same = harness.run(write.as_ref(), json!({ "path": path("notes.py"), "content": "x = 2\n" }));
    assert!(diffs(same).is_empty(), "nothing changed");
    let elsewhere = Harness::new();
    let outside = harness.run(write.as_ref(), json!({ "path": elsewhere.path("a.txt").to_string_lossy(), "content": "x" }));
    assert!(diffs(outside).is_empty(), "a file outside the project is no change of it");
    assert_eq!(elsewhere.read_file("a.txt"), "x");
    drop(server);
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn grants_limit_what_an_agent_sees_and_calls() {
    let (server, hub) = connected_http();
    let only_get = McpAllow::Servers(
        [("alpha".to_owned(), dove_flow::McpGrant::Only(["get".to_owned()].into_iter().collect()))].into_iter().collect(),
    );
    let snapshot = McpSnapshot::freeze(&hub, 100_000);
    let view = snapshot.view(&only_get);
    let names: Vec<String> = view.tools.iter().map(|tool| tool.spec().name).collect();
    assert_eq!(names, ["mcp__alpha_get", "mcp_search", "mcp_describe", "mcp_call"]);

    let deferred = McpSnapshot::freeze(&hub, 0).view(&only_get);
    let table = deferred.block.as_deref().unwrap();
    assert!(table.contains("mcp__alpha_get") && !table.contains("mcp__alpha_increment"), "{table}");

    let harness = Harness::new();
    let refused = harness.run(gateway(&deferred, "mcp_call").as_ref(), json!({ "name": "mcp__alpha_increment" }));
    assert!(refused.is_error && harness.text(&refused).contains("not one of the MCP tools this agent was given"), "{refused:?}");
    let hidden = harness.run(gateway(&deferred, "mcp_describe").as_ref(), json!({ "name": "mcp__alpha_increment" }));
    assert!(hidden.is_error && harness.text(&hidden).contains("not one of the MCP tools"));
    let searched = harness.text(&harness.run(gateway(&deferred, "mcp_search").as_ref(), json!({ "query": "counter" })));
    assert!(searched.contains("mcp__alpha_get") && !searched.contains("mcp__alpha_increment"), "{searched}");
    assert_eq!(harness.text(&harness.run(gateway(&deferred, "mcp_call").as_ref(), json!({ "name": "mcp__alpha_get" }))), "0");
    assert_eq!(server.state.counter.load(Ordering::SeqCst), 0, "the refused call never ran");
    hub.shutdown(Duration::from_secs(2));
}

#[test]
fn mcp_prompts_are_listed_and_fetched_over_http() {
    let (_server, hub) = connected_http();
    let prompts = hub.prompt_list();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].server, "alpha");
    assert_eq!(prompts[0].name, "review_pr");
    assert_eq!(prompts[0].description, "Review a pull request");
    assert_eq!(prompts[0].arguments.len(), 2);
    assert!(prompts[0].arguments[0].required);

    let mut args = serde_json::Map::new();
    args.insert("number".into(), json!("57"));
    args.insert("focus".into(), json!("security"));
    let rendered = hub.get_prompt("alpha", "review_pr", Some(args), Duration::from_secs(5)).expect("prompt renders");
    assert_eq!(rendered, "Review PR #57 focusing on security.");

    assert!(hub.get_prompt("alpha", "missing", None, Duration::from_secs(5)).is_err());
    hub.shutdown(Duration::from_secs(2));
}
