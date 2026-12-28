//! Flows end to end: real sessions on the engine, a scripted provider, fake
//! `bash`/`build` tools, an rmcp test server standing in for IDA, Slack and
//! Linear, and the `FlowEvent` stream they produce. Each agent's script reads
//! only its own request (who it is from its system prompt and tools, what
//! happened from its tool results), so thread order can't change the outcome.

use core::prelude::v1::test;
use std::{
    collections::HashMap,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use dove_agent_model::{
    Command, Deferred, Event, FlowChoice, FlowEvent, Item, NodeState, NoticeLevel, Pulse, RunOutcome, Session, StartOptions, Status,
    TriggerPayload,
};
use dove_llm::{
    Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Json, Message, Model, Pricing,
    Provider, Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions, ToolSpec, Usage,
};
use serde_json::json;

use crate::{
    agent_loop::text_of,
    mcp::{
        McpHub,
        tests::{HttpServer, named_remote},
    },
    runtime::{Hooks, Overrides, RuntimeDeps, start_with},
    session::{SessionStore, title::TITLE_PROMPT},
    tools::{Tier, Tool, ToolCx, ToolOutput, ToolTier, task::TaskTool, util},
};

type Sink<'a> = &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>;
type Script = dyn Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync;

struct Scripted {
    script: Box<Script>,
    requests: Mutex<Vec<Context>>,
}

impl Provider for Scripted {
    fn api(&self) -> Api {
        Api::AnthropicMessages
    }

    fn stream(&self, model: &Model, ctx: &Context, _opts: &StreamOptions, _auth: &ResolvedAuth, sink: Sink) {
        let (content, stop_reason) = if ctx.system.first().is_some_and(|system| system == TITLE_PROMPT) {
            (vec![text("<title>Flow</title>")], StopReason::Stop)
        } else {
            self.requests.lock().unwrap().push(ctx.clone());
            (self.script)(ctx)
        };
        let _ = sink(StreamEvent::Done(AssistantMessage {
            content,
            api: Api::AnthropicMessages,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: Usage { input: 1000, output: 200, ..Usage::default() },
            stop_reason,
            error_message: None,
            response_id: None,
            timestamp: crate::agent_loop::now_ms(),
        }));
    }
}

struct Creds;

impl CredentialSource for Creds {
    fn resolve(&self, _provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        Ok(Some(ResolvedAuth {
            kind: AuthKind::ApiKey,
            token: "test-key".into(),
            account_id: None,
            project_id: None,
            base_url: None,
            headers: Vec::new(),
            credential_id: None,
        }))
    }

    fn report_failure(&self, _credential_id: i64, _class: ErrorClass) {}
}

/// The models the fixtures name, all answered by the scripted provider.
fn models() -> Vec<Model> {
    let mut list: Vec<Model> =
        ["anthropic/claude-opus-5-5", "openai/gpt-6-astra", "openai/gpt-6-mini", "deepseek/deepseek-v4.1-flash", "fake/m1"]
            .iter()
            .map(|selector| {
                let (provider, id) = selector.split_once('/').unwrap();
                Model {
                    provider: provider.into(),
                    id: id.into(),
                    name: id.into(),
                    api: Api::AnthropicMessages,
                    base_url: "http://fake.invalid".into(),
                    context_window: 200_000,
                    max_tokens: 8192,
                    images: false,
                    thinking: None,
                    pricing: Pricing { input: 3.0, output: 15.0, cache_read: 0.3, cache_write: 3.75 },
                    compat: Compat::default(),
                    headers: Vec::new(),
                }
            })
            .collect();
    list.push(Model {
        provider: "venice".into(),
        id: "deepseek-v4.1-flash-1214-uncensored".into(),
        name: "DeepSeek V4.1 Flash 1214 Uncensored".into(),
        api: Api::AnthropicMessages,
        base_url: "http://fake.invalid".into(),
        context_window: 1_000_000,
        max_tokens: 65_536,
        images: false,
        thinking: None,
        pricing: Pricing::default(),
        compat: Compat::default(),
        headers: Vec::new(),
    });
    list
}

/// `bash` and `build` whose answers the test scripts; every call is kept.
struct FakeTool {
    name: &'static str,
    answer: Arc<dyn Fn(&Json, usize) -> (bool, String) + Send + Sync>,
    calls: Arc<Mutex<Vec<(Json, PathBuf)>>>,
}

impl Tool for FakeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.into(),
            description: format!("Fake {}", self.name),
            parameters: json!({ "type": "object" }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Exec, override_reason: None }
    }

    fn run(&self, args: Json, cx: &ToolCx) -> ToolOutput {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((args.clone(), cx.cwd.to_path_buf()));
            calls.len()
        };
        let (ok, text) = (self.answer)(&args, n);
        if ok { util::ok(text) } else { util::err(text) }
    }
}

type Answer = Arc<dyn Fn(&Json, usize) -> (bool, String) + Send + Sync>;

struct Setup {
    script: Box<Script>,
    flow: FlowChoice,
    bash: Answer,
    build: Answer,
    /// Saved in the store first (a Test run loads it by id).
    saved: Option<dove_flow::Flow>,
    mcp: bool,
    config: Option<Json>,
    /// The session's real tools instead of the fakes, with these limits on
    /// a silent command.
    real_tools: Option<crate::tools::waiting::Limits>,
    /// Bypass hard-blocking FlowIR static verification errors (`--allow-unsafe-flow`).
    allow_unsafe_flow: bool,
    /// Reuse an existing project directory instead of initializing a fresh repo.
    cwd: Option<PathBuf>,
    /// Override for GitHub's `gh` CLI in `OpenPullRequest` tests.
    gh: Option<crate::runtime::GhHook>,
}

impl Setup {
    fn new(flow: FlowChoice, script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static) -> Self {
        Self {
            script: Box::new(script),
            flow,
            bash: Arc::new(|args, _| (true, format!("ran {}", args["command"].as_str().unwrap_or("?")))),
            build: Arc::new(|_, _| (true, "ok".into())),
            saved: None,
            mcp: true,
            config: None,
            real_tools: None,
            allow_unsafe_flow: false,
            cwd: None,
            gh: None,
        }
    }
}

struct Harness {
    session: Session,
    events: smol::channel::Receiver<Event>,
    seen: Vec<Event>,
    provider: Arc<Scripted>,
    bash: Arc<Mutex<Vec<(Json, PathBuf)>>>,
    build: Arc<Mutex<Vec<(Json, PathBuf)>>>,
    server: Option<HttpServer>,
    dir: PathBuf,
}

static DIRS: AtomicUsize = AtomicUsize::new(0);

/// The fixture `name` of `dove-flow`.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dove-flow/tests/fixtures").join(name)
}

fn git(cwd: &Path, args: &[&str]) {
    let status = std::process::Command::new("git").args(args).current_dir(cwd).output().unwrap();
    assert!(status.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&status.stderr));
}

impl Harness {
    fn start(setup: Setup) -> Self {
        let n = DIRS.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("dove-flow-e2e-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cwd = match setup.cwd {
            Some(existing) => existing,
            None => {
                let cwd = dir.join("project");
                std::fs::create_dir_all(&cwd).unwrap();
                // Agents with their own copy of the repo need a repository.
                git(&cwd, &["init", "-q"]);
                std::fs::write(cwd.join("README.md"), "test project\n").unwrap();
                git(&cwd, &["add", "-A"]);
                git(&cwd, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "init"]);
                cwd
            }
        };
        let agent_dir = dir.join("agent");
        std::fs::create_dir_all(&agent_dir).unwrap();
        if let Some(config) = &setup.config {
            std::fs::write(agent_dir.join("config.json"), config.to_string()).unwrap();
        }
        if let Some(mut flow) = setup.saved {
            dove_flow::FlowStore::open(&agent_dir).save(&mut flow).unwrap();
        }
        let provider = Arc::new(Scripted { script: setup.script, requests: Mutex::default() });
        let mut providers = Providers::default();
        providers.register(provider.clone());
        let (bash, build) = (Arc::new(Mutex::default()), Arc::new(Mutex::default()));
        let (bash_calls, build_calls, bash_answer, build_answer) = (bash.clone(), build.clone(), setup.bash, setup.build);
        let fakes = Hooks {
            tools: Some(Box::new(move || {
                vec![
                    Arc::new(FakeTool { name: "bash", answer: bash_answer.clone(), calls: bash_calls.clone() }) as Arc<dyn Tool>,
                    Arc::new(FakeTool { name: "build", answer: build_answer.clone(), calls: build_calls.clone() }),
                    Arc::new(TaskTool::new(&[], false)),
                ]
            })),
            ..Hooks::default()
        };
        let mut hooks = match setup.real_tools {
            Some(wait_limits) => Hooks { wait_limits, ..Hooks::default() },
            None => fakes,
        };
        hooks.gh = setup.gh;
        let server = setup.mcp.then(HttpServer::start);
        let mcp = server.as_ref().map(|server| {
            let configs = ["ida", "slack", "linear"].iter().map(|name| named_remote(name, &server.url)).collect();
            let hub = McpHub::start(configs, vec![cwd.clone()], None);
            hub.wait_ready(Duration::from_secs(30));
            hub
        });
        let deps = RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(models())),
            creds: Arc::new(Creds),
            sessions: Arc::new(SessionStore::open(&agent_dir).unwrap()),
            mcp,
            agent_dir,
            overrides: Overrides {
                approval: Some(crate::ApprovalMode::Yolo),
                allow_unsafe_flow: setup.allow_unsafe_flow,
                ..Overrides::default()
            },
        };
        let options = StartOptions { cwd, model: Some("fake/m1".into()), resume: None, flow: Some(setup.flow) };
        let session = start_with(deps, options, hooks).unwrap();
        let events = session.events();
        Self { session, events, seen: Vec::new(), provider, bash, build, server, dir }
    }

    fn send(&self, command: Command) {
        self.session.send(command).unwrap();
    }

    fn prompt(&self, text: &str) {
        self.send(Command::Prompt { text: text.into(), attachments: Vec::new() });
    }

    /// Events until `done` matches one (which is returned), or panic.
    fn until(&mut self, what: &str, done: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = smol::block_on(smol::future::or(async { self.events.recv().await.ok() }, async {
                smol::Timer::after(left).await;
                None
            }));
            let Some(event) = event else {
                panic!("timed out waiting for {what}; notices: {:#?}; flow events: {:#?}", self.notices(), self.flow())
            };
            self.seen.push(event.clone());
            if done(&event) {
                return event;
            }
        }
    }

    /// Until the `nth` (1-based) run finished.
    fn until_finished(&mut self, nth: usize) -> RunOutcome {
        loop {
            let finished: Vec<RunOutcome> = self
                .flow()
                .into_iter()
                .filter_map(|event| match event {
                    FlowEvent::RunFinished { outcome, .. } => Some(outcome),
                    _ => None,
                })
                .collect();
            if let Some(outcome) = finished.get(nth - 1) {
                return outcome.clone();
            }
            self.until("RunFinished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
        }
    }

    /// Every flow event so far, in order.
    fn flow(&self) -> Vec<FlowEvent> {
        self.seen
            .iter()
            .filter_map(|event| match event {
                Event::Flow(event) => Some(event.clone()),
                _ => None,
            })
            .collect()
    }

    /// The position of the first flow event `matches` finds.
    fn at(&self, what: &str, matches: impl Fn(&FlowEvent) -> bool) -> usize {
        self.flow().iter().position(matches).unwrap_or_else(|| panic!("no {what} in {:#?}", self.flow()))
    }

    fn requests(&self) -> Vec<Context> {
        self.provider.requests.lock().unwrap().clone()
    }

    fn notices(&self) -> Vec<String> {
        self.seen
            .iter()
            .filter_map(|event| match event {
                Event::ItemAdded(Item::Notice { text, .. }) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn posts(&self) -> Vec<(String, Json)> {
        self.server.as_ref().map(|server| server.state.posts.lock().unwrap().clone()).unwrap_or_default()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.session.send(Command::Close);
        smol::block_on(smol::future::or(
            async {
                while let Ok(event) = self.events.recv().await {
                    if matches!(event, Event::Exited { .. }) {
                        break;
                    }
                }
            },
            async {
                smol::Timer::after(Duration::from_secs(10)).await;
            },
        ));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(text: &str) -> Content {
    Content::Text { text: text.into(), text_signature: None }
}

fn call(name: &str, arguments: Json) -> Content {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", CALLS.fetch_add(1, Ordering::SeqCst));
    Content::ToolCall { id, name: name.into(), arguments, thought_signature: None }
}

fn tool(name: &str, arguments: Json) -> (Vec<Content>, StopReason) {
    (vec![call(name, arguments)], StopReason::ToolUse)
}

fn answer(answer: &str) -> (Vec<Content>, StopReason) {
    (vec![text(answer)], StopReason::Stop)
}

fn system(ctx: &Context) -> String {
    ctx.system.join("\n")
}

/// The description of the agent's `task` tool (its children by purpose).
fn task_tool(ctx: &Context) -> String {
    ctx.tools.iter().find(|tool| tool.name == "task").map(|tool| tool.description.clone()).unwrap_or_default()
}

fn has_tool(ctx: &Context, name: &str) -> bool {
    ctx.tools.iter().any(|tool| tool.name == name)
}

/// The agent's own name on the bus (`You are @Name`).
fn me(ctx: &Context) -> String {
    let system = system(ctx);
    system
        .split("You are @")
        .nth(1)
        .map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-').collect())
        .unwrap_or_default()
}

fn user_texts(ctx: &Context) -> Vec<String> {
    ctx.messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(text_of(&user.content)),
            _ => None,
        })
        .collect()
}

fn results(ctx: &Context) -> Vec<(String, String)> {
    ctx.messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some((result.tool_name.clone(), text_of(&result.content))),
            _ => None,
        })
        .collect()
}

fn is_summary(ctx: &Context) -> bool {
    system(ctx).starts_with("Condense this report")
}

// ===== Reverse engineering: entry mode, delegation, a retry loop =====

/// The Orchestrator hands the binary to IDA (which fans out to twelve
/// Summarizers) and the fix to the C++ agent, whose continuation runs the
/// tests: they fail twice, the same copy is revived with the failures, then
/// they pass. The Orchestrator reads one result per agent; Report runs once
/// and posts to Slack.
#[test]
fn reverse_engineering_runs_its_retry_loop_and_reports_once() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        let name = me(ctx);
        if !has_tool(ctx, "yield") {
            // The Orchestrator: the chat's own agent.
            return match results(ctx).is_empty() {
                true => tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [
                        { "name": "Ida", "agent": "ida_agent", "task": "IDA: name the header parser's functions" },
                        { "name": "Cpp", "agent": "cpp_agent", "task": "CPP: fix the header size bug" },
                    ]}),
                ),
                false => answer("The parser's functions are named and the header fix passes its tests."),
            };
        }
        if name.starts_with("Ida") {
            return match results(ctx).iter().any(|(tool, _)| tool == "task") {
                false => {
                    let tasks: Vec<Json> = (1..=12)
                        .map(|k| json!({ "name": format!("Sum{k}"), "agent": "summarizer", "task": format!("SUM: function {k}") }))
                        .collect();
                    tool("task", json!({ "context": "", "blocking": true, "tasks": tasks }))
                }
                true => tool("yield", json!({ "result": "Named 12 functions of the header parser." })),
            };
        }
        if name.starts_with("Sum") {
            return tool("yield", json!({ "result": { "name": format!("parse_{name}"), "note": "Reads one header field." } }));
        }
        if name.starts_with("Cpp") {
            let rounds = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            return tool("yield", json!({ "result": format!("CPP fix, round {rounds}") }));
        }
        panic!("who is this? {name}\n{}", system(ctx));
    };
    let mut setup = Setup::new(FlowChoice::File(fixture("reverse-engineering.dove-flow")), script);
    // Legacy template fixture posts to external Slack #eng-builds after a Web-enabled Orchestrator
    // without an AskMeFirst gate (V01), so opt in explicitly for this end-to-end execution test.
    setup.allow_unsafe_flow = true;
    setup.build = Arc::new(|args, n| {
        assert_eq!(args["op"], "test");
        match n {
            1 | 2 => (false, format!("2 failing (run {n}):\n  header_size: expected 4, got 3\n  header_magic: bad magic")),
            _ => (true, "12 passed".into()),
        }
    });
    let mut h = Harness::start(setup);
    h.until("Loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    h.prompt("Reverse the header parser and fix the size bug.");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let flow = h.flow();

    // The run's events: RunStarted first, RunFinished last, once each.
    let started = h.at("RunStarted", |event| matches!(event, FlowEvent::RunStarted { .. }));
    let finished = h.at("RunFinished", |event| matches!(event, FlowEvent::RunFinished { .. }));
    let after_load = flow.iter().skip(1).filter(|event| matches!(event, FlowEvent::RunStarted { .. })).count();
    assert_eq!(after_load, 1);
    assert!(flow[..started].iter().all(|event| matches!(event, FlowEvent::Loaded { .. })), "{flow:#?}");
    assert_eq!(finished, flow.len() - 1, "RunFinished is last: {flow:#?}");
    assert!(
        matches!(&flow[started], FlowEvent::RunStarted { trigger, budget_usd: Some(budget), .. } if &**trigger == "n1" && *budget == 10.0)
    );

    // Copies bound to their nodes: one IDA agent, twelve Summarizers, one C++ agent.
    let copies = |node: &str| -> Vec<String> {
        let mut agents: Vec<String> = flow
            .iter()
            .filter_map(|event| match event {
                FlowEvent::Copy { node: at, agent, state: NodeState::Running, .. } if &**at == node => Some(agent.to_string()),
                _ => None,
            })
            .collect();
        agents.sort();
        agents.dedup();
        agents
    };
    assert_eq!(copies("n5"), ["Ida"]);
    assert_eq!(copies("n6").len(), 12, "{:?}", copies("n6"));
    assert_eq!(copies("n3"), ["Cpp"]);
    let progress = flow.iter().rev().find_map(|event| match event {
        FlowEvent::Progress { node, done, total, .. } if &**node == "n6" => Some((*done, *total)),
        _ => None,
    });
    assert_eq!(progress, Some((12, 12)));

    // Tests pass? said no twice (each a retry back along w7), then yes along w8.
    let tests: Vec<NodeState> = flow
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, state, .. } if &**node == "n4" => Some(state.clone()),
            _ => None,
        })
        .collect();
    assert!(
        matches!(
            tests.as_slice(),
            [NodeState::Running, NodeState::Failed(_), NodeState::Running, NodeState::Failed(_), NodeState::Running, NodeState::Done]
        ),
        "{tests:?}"
    );
    let pulses = |wire: &str| flow.iter().filter(|event| matches!(event, FlowEvent::Wire { wire: at, .. } if &**at == wire)).count();
    assert_eq!(pulses("w7"), 2, "two retries");
    assert_eq!(pulses("w8"), 1, "one yes to Report");
    assert_eq!(h.build.lock().unwrap().len(), 3);
    // The tests ran in the C++ agent's own copy of the repo.
    assert!(h.build.lock().unwrap().iter().all(|(_, cwd)| cwd.to_string_lossy().contains("worktrees")), "{:?}", h.build.lock().unwrap());

    // The same copy was revived twice, with the failures as its instruction.
    let revivals: Vec<String> = h
        .requests()
        .iter()
        .filter(|ctx| me(ctx) == "Cpp")
        .filter_map(|ctx| user_texts(ctx).into_iter().rev().find(|text| text.contains("said no after your change")))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    assert_eq!(revivals.len(), 2, "{revivals:#?}");
    assert!(revivals.iter().all(|text| text.contains("‘Tests pass?’ said no") && text.contains("header_size: expected 4, got 3")));

    // The Orchestrator read one result per agent: C++'s, after its continuation.
    let lead = h.requests().into_iter().rfind(|ctx| !has_tool(ctx, "yield") && !is_summary(ctx)).unwrap();
    let (_, task_result) = results(&lead).into_iter().find(|(tool, _)| tool == "task").unwrap();
    assert_eq!(task_result.matches("CPP fix").count(), 1, "{task_result}");
    assert!(task_result.contains("CPP fix, round 2"), "{task_result}");
    assert!(
        task_result.contains("Tests pass?: no — retry 1 of 3") && task_result.contains("Tests pass?: no — retry 2 of 3"),
        "{task_result}"
    );

    // Report ran once: Slack got the Orchestrator's answer.
    let reported: Vec<&FlowEvent> = flow.iter().filter(|event| matches!(event, FlowEvent::Reported { .. })).collect();
    assert!(
        matches!(reported.as_slice(), [FlowEvent::Reported { destination, ok: true, preview: false, .. }] if destination == "Slack #eng-builds"),
        "{reported:#?}"
    );
    assert_eq!(
        h.posts(),
        [(
            "post_message".to_owned(),
            json!({ "channel": "#eng-builds", "text": "The parser's functions are named and the header fix passes its tests." })
        )]
    );
    assert!(h.notices().iter().any(|notice| notice.starts_with("Report · Reverse engineering — succeeded")), "{:?}", h.notices());
    assert!(matches!(flow.last(), Some(FlowEvent::RunFinished { outcome: RunOutcome::Success, cost_usd, .. }) if *cost_usd > 0.0));
}

// ===== Research + build: conductor mode, two swarms, can talk, Wait for all =====

#[test]
fn research_build_runs_two_swarms_into_wait_for_all() {
    let talked = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = talked.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary: zstd loading is built and the research backs it.");
        }
        let children = task_tool(ctx);
        let name = me(ctx);
        let done = |tool: &str| results(ctx).iter().any(|(called, _)| called == tool);
        if children.contains("`researcher`") {
            // The research lead: tells the build lead what it found (they can
            // talk), hands the questions out, then reports. Its prompt names
            // the peers there when it joined; a build lead that started later
            // shows in `agents`.
            if !done("message") {
                let agents: Vec<String> = results(ctx).into_iter().filter(|(called, _)| called == "agents").map(|(_, text)| text).collect();
                let roster = format!("{}\n{}", system(ctx), agents.join("\n"));
                let build = roster
                    .split('@')
                    .skip(1)
                    .map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-').collect::<String>())
                    .find(|peer| peer.to_lowercase().starts_with("build"));
                seen.lock().unwrap().push(build.clone().unwrap_or_default());
                return match build {
                    Some(build) => tool("message", json!({ "to": format!("@{build}"), "body": "zstd 1.5 has the streaming API we need" })),
                    None => tool("agents", json!({})),
                };
            }
            return match done("task") {
                false => tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [
                        { "name": "Res1", "agent": "researcher", "task": "RES: where are assets decompressed?" },
                        { "name": "Res2", "agent": "researcher", "task": "RES: which formats are supported?" },
                        { "name": "Docs1", "agent": "docs_reader", "task": "DOCS: zstd streaming API" },
                    ]}),
                ),
                true => tool("yield", json!({ "result": "Research: decompress in loader.cpp with zstd 1.5." })),
            };
        }
        if children.contains("`tests_agent`") {
            // The build lead stays until the research lead's message is in,
            // so it is there to be found.
            let heard = user_texts(ctx)
                .into_iter()
                .chain(results(ctx).into_iter().map(|(_, text)| text))
                .any(|text| text.contains("zstd 1.5 has the streaming API"));
            return match (done("task"), heard) {
                (false, _) => tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [
                        { "name": "Coder1", "agent": "cpp_coder", "task": "CODE: add zstd to the loader" },
                        { "name": "Tests1", "agent": "tests_agent", "task": "TEST: cover zstd assets" },
                    ]}),
                ),
                (true, false) => tool("inbox", json!({ "wait_seconds": 30 })),
                (true, true) => tool("yield", json!({ "result": "Build: the loader decompresses zstd assets." })),
            };
        }
        if system(ctx).contains("Say what was built") {
            let task = user_texts(ctx).first().cloned().unwrap_or_default();
            return tool("yield", json!({ "result": format!("SYNTH: built zstd loading.\n---\n{task}") }));
        }
        let finding = match name.as_str() {
            "Res1" => "assets decompress in loader.cpp:120-180",
            "Res2" => "lz4 and raw are supported",
            "Docs1" => "ZSTD_decompressStream reads in chunks",
            "Coder1" => "loader.cpp decompresses zstd",
            "Tests1" => "3 tests cover zstd assets",
            other => panic!("who is this? {other}\n{}", system(ctx)),
        };
        tool("yield", json!({ "result": finding }))
    };
    let mut setup = Setup::new(FlowChoice::File(fixture("research-build.dove-flow")), script);
    // Legacy template fixture posts to external Slack #eng-builds after Web-enabled Docs reader
    // without an AskMeFirst gate (V01), so opt in explicitly for this end-to-end execution test.
    setup.allow_unsafe_flow = true;
    let mut h = Harness::start(setup);
    h.prompt("Add zstd support to the asset loader.");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    h.until("Done", |event| matches!(event, Event::Status(Status::Done)));
    let flow = h.flow();
    let at = |what: &str, matches: &dyn Fn(&FlowEvent) -> bool| h.at(what, matches);

    // RunStarted … Parallel … both swarms' copies … Wait for all … Synthesizer … Report … RunFinished.
    let started = at("RunStarted", &|event| matches!(event, FlowEvent::RunStarted { trigger, .. } if &**trigger == "n1"));
    let parallel = at("Parallel done", &|event| matches!(event, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "n2"));
    let research =
        at("research lead copy", &|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == "n3/s2"));
    let build =
        at("build lead copy", &|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == "n4/b2"));
    let waiting = at(
        "one of two arrived",
        &|event| matches!(event, FlowEvent::Node { node, state: NodeState::Waiting, detail: Some(detail), .. } if &**node == "n5" && detail == "1 of 2 arrived"),
    );
    let joined = at(
        "both arrived",
        &|event| matches!(event, FlowEvent::Node { node, state: NodeState::Done, detail: Some(detail), .. } if &**node == "n5" && detail == "2 of 2 arrived"),
    );
    let findings = at(
        "findings",
        &|event| matches!(event, FlowEvent::Wire { wire, pulse: Pulse::Result, label, .. } if &**wire == "w5" && label == "findings · 3 results"),
    );
    let built = at("build result", &|event| matches!(event, FlowEvent::Wire { wire, pulse: Pulse::Result, .. } if &**wire == "w6"));
    let synth =
        at("synthesizer copy", &|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == "n6"));
    let reported = at(
        "Slack",
        &|event| matches!(event, FlowEvent::Reported { destination, ok: true, preview: false, .. } if destination == "Slack #eng"),
    );
    let finished = at("RunFinished", &|event| matches!(event, FlowEvent::RunFinished { outcome: RunOutcome::Success, .. }));
    assert!(started < parallel && parallel < research && parallel < build, "{flow:#?}");
    assert!(research < waiting && build < waiting && waiting < joined, "{flow:#?}");
    assert!(findings < joined && built < joined && joined < synth && synth < reported && reported < finished, "{flow:#?}");
    assert_eq!(finished, flow.len() - 1);

    // Inside the swarms: the leads' workers, and the swarms' progress.
    let workers = |prefix: &str| {
        flow.iter()
            .filter(|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if node.starts_with(prefix)))
            .count()
    };
    assert_eq!(workers("n3/"), 4, "research lead + 3 researchers/docs readers");
    assert_eq!(workers("n4/"), 3, "build lead + coder + tests agent");
    let progress = |node: &str| {
        flow.iter().rev().find_map(|event| match event {
            FlowEvent::Progress { node: at, done, total, .. } if &**at == node => Some((*done, *total)),
            _ => None,
        })
    };
    assert_eq!(progress("n3"), Some((4, 4)), "research swarm: 4 of 4 done");
    assert_eq!(progress("n4"), Some((3, 3)), "build swarm: 3 of 3 done");
    let swarm_done =
        |node: &str| flow.iter().any(|event| matches!(event, FlowEvent::Node { node: at, state: NodeState::Done, .. } if &**at == node));
    assert!(swarm_done("n3") && swarm_done("n4"));

    // The two swarm leads could talk (w11).
    assert!(
        talked.lock().unwrap().iter().any(|peer| !peer.is_empty()),
        "the research lead saw the build lead: {:?}",
        talked.lock().unwrap()
    );
    let sent: Vec<String> = h
        .requests()
        .iter()
        .filter(|ctx| task_tool(ctx).contains("`researcher`"))
        .flat_map(|ctx| results(ctx).into_iter().filter(|(tool, _)| tool == "message").map(|(_, text)| text))
        .collect();
    let pulses: Vec<&FlowEvent> = flow.iter().filter(|event| matches!(event, FlowEvent::Wire { pulse: Pulse::Message, .. })).collect();
    assert!(
        flow.iter().any(|event| matches!(event, FlowEvent::Wire { wire, pulse: Pulse::Message, .. } if &**wire == "w11")),
        "message results: {sent:?}; message pulses: {pulses:?}; talked to {:?}",
        talked.lock().unwrap()
    );

    // The Synthesizer got both swarms' results as its inputs.
    let synth_task = h
        .requests()
        .iter()
        .find(|ctx| system(ctx).contains("Say what was built"))
        .and_then(|ctx| user_texts(ctx).first().cloned())
        .unwrap();
    assert!(synth_task.starts_with("Your assignment:\n\nAdd zstd support to the asset loader."), "{synth_task}");
    for expected in [
        "# Inputs",
        "## Wait for all",
        "## Research swarm",
        "assets decompress in loader.cpp",
        "ZSTD_decompressStream",
        "## Build swarm",
        "Build: the loader decompresses zstd assets.",
    ] {
        assert!(synth_task.contains(expected), "{expected} missing from {synth_task}");
    }

    // The conductor's answer is the summary; Slack got it, Linear (off) nothing.
    assert!(h.seen.iter().any(|event| matches!(event, Event::ItemAdded(Item::Assistant { text, .. }) if text == "Summary: zstd loading is built and the research backs it.")));
    assert_eq!(
        h.posts(),
        [("post_message".to_owned(), json!({ "channel": "#eng", "text": "Summary: zstd loading is built and the research backs it." }))]
    );
}

// ===== Small flows: control and tool nodes, reports =====

/// A conductor flow from JSON nodes and wires (On prompt is `p`).
fn small_flow(name: &str, nodes: Json, wires: Json) -> dove_flow::Flow {
    let file = json!({
        "format": "dove-flow", "version": 1, "id": format!("0193c2e4-0000-7000-8000-{:012}", name.len()), "name": name,
        "limits": { "budget": 5.0, "maxAgents": 4, "maxDepth": 2 }, "talk": "wired",
        "graph": { "nodes": nodes, "wires": wires },
    });
    dove_flow::parse(&file.to_string()).unwrap()
}

fn write_flow(dir: &Path, flow: &dove_flow::Flow) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("{}.dove-flow", flow.name.replace(' ', "-")));
    std::fs::write(&path, dove_flow::to_json(flow)).unwrap();
    path
}

fn flows_dir() -> PathBuf {
    let n = DIRS.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("dove-flow-files-{}-{n}", std::process::id()))
}

fn wire(id: &str, kind: &str, from: (&str, &str), to: (&str, &str)) -> Json {
    json!({ "id": id, "kind": kind, "from": { "node": from.0, "port": from.1 }, "to": { "node": to.0, "port": to.1 } })
}

fn report_node(id: &str, when: &str, destinations: Json) -> Json {
    json!({ "id": id, "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": destinations, "when": when })
}

/// The quote a Run command node puts around a value for this computer's
/// shell.
fn shell_quote() -> char {
    if crate::tools::bash::shell().kind == crate::tools::bash::ShellKind::PowerShell { '\'' } else { '"' }
}

fn no_model(_: &Context) -> (Vec<Content>, StopReason) {
    answer("Summary.")
}

/// A Run command node runs headless: nobody there could wait for a
/// command kept as a service, or stop it. So a command that sits silent
/// (a `sleep`, a wait on a deployment) runs to its end, and the node is
/// done when it is.
#[test]
fn a_run_command_node_waits_for_a_silent_command() {
    let flow = small_flow(
        "Silent step",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Wait for it", "command": "sleep 4; echo deployed" },
            report_node("r", "always", json!([])),
        ]),
        json!([wire("w1", "runsNext", ("p", "then"), ("c", "run")), wire("w2", "runsNext", ("c", "then"), ("r", "report"))]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("go");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let states: Vec<NodeState> = h
        .flow()
        .into_iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, state, .. } if &*node == "c" => Some(state),
            _ => None,
        })
        .collect();
    assert_eq!(states.last(), Some(&NodeState::Done), "{states:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ask_me_first_takes_approved_and_declined() {
    let flow = small_flow(
        "Ask first",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "a", "at": [0, 0], "kind": "askMeFirst", "question": "Deploy to staging?" },
            { "id": "yes", "at": [0, 0], "kind": "runCommand", "title": "Deploy", "command": "deploy {task}" },
            { "id": "no", "at": [0, 0], "kind": "runCommand", "title": "Skip", "command": "echo skipped" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "ask")),
            wire("w2", "runsNext", ("a", "approved"), ("yes", "run")),
            wire("w3", "runsNext", ("a", "declined"), ("no", "run")),
            wire("w4", "runsNext", ("yes", "then"), ("r", "report")),
            wire("w5", "runsNext", ("no", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut h = Harness::start(Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model));
    for (n, option) in [(1, "approve"), (2, "decline")] {
        h.prompt("v2");
        let Event::ApprovalRequested(approval) = h.until("Ask me first", |event| matches!(event, Event::ApprovalRequested(_))) else {
            unreachable!()
        };
        assert_eq!(approval.title, "Deploy to staging?");
        assert_eq!(approval.options.iter().map(|option| &*option.id).collect::<Vec<_>>(), ["approve", "change", "decline"]);
        assert!(h.flow().iter().any(|event| matches!(event, FlowEvent::Node { node, state: NodeState::NeedsYou, .. } if &**node == "a")));
        h.send(Command::Respond { approval: approval.id.clone(), option: option.into() });
        assert_eq!(h.until_finished(n), RunOutcome::Success);
    }
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands, [format!("deploy {q}v2{q}", q = shell_quote()), "echo skipped".to_owned()]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn loop_until_gives_up_after_max_rounds() {
    let flow = small_flow(
        "Loop",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "l", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "green" }, "maxRounds": 3 },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Check", "command": "check" },
            { "id": "g", "at": [0, 0], "kind": "runCommand", "title": "Give up", "command": "notify gave up" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("l", "start")),
            wire("w2", "runsNext", ("l", "body"), ("c", "run")),
            wire("w3", "runsNext", ("c", "then"), ("l", "again")),
            wire("w4", "results", ("c", "output"), ("l", "value")),
            wire("w5", "runsNext", ("l", "gaveUp"), ("g", "run")),
            wire("w6", "runsNext", ("l", "done"), ("r", "report")),
            wire("w7", "runsNext", ("g", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model);
    setup.bash = Arc::new(|args, _| (true, if args["command"] == "check" { "still red".into() } else { "sent".into() }));
    let mut h = Harness::start(setup);
    h.prompt("go");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands, ["check", "check", "check", "notify gave up"]);
    let details: Vec<String> = h
        .flow()
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, detail: Some(detail), .. } if &**node == "l" => Some(detail.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(details, ["round 1 of 3", "round 2 of 3", "round 3 of 3", "gave up after 3 rounds"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// 139811 "At the same time": On prompt's `then` straight into two agents,
/// no Parallel node; a Judge gets both `then`s and both answers, and runs
/// once, after both are done ("waits for both").
#[test]
fn one_then_into_two_agents_runs_both_and_the_judge_waits_for_both() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary: Beta's is the better one.");
        }
        // Each copy is named after its role ("Alpha1").
        let name = me(ctx);
        let result = match name.trim_end_matches(|c: char| c.is_ascii_digit()) {
            "Alpha" => "ALPHA: use a ring buffer".to_owned(),
            "Beta" => "BETA: use a linked list".to_owned(),
            "Judge" => format!("PICK from\n{}", user_texts(ctx).first().cloned().unwrap_or_default()),
            _ => panic!("who is this? {name}\n{}", system(ctx)),
        };
        tool("yield", json!({ "result": result }))
    };
    let agent = |id: &str, role: &str, returns: &str| json!({ "id": id, "at": [0, 0], "kind": "agent", "role": role, "model": "anthropic/claude-opus-5-5", "returns": { "ty": "text", "name": returns } });
    let flow = small_flow(
        "Two answers",
        json!([{ "id": "p", "at": [0, 0], "kind": "onPrompt" }, agent("a", "Alpha", "answer"), agent("b", "Beta", "answer"), agent("j", "Judge", "pick")]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "start")),
            wire("w2", "runsNext", ("p", "then"), ("b", "start")),
            wire("w3", "handsWorkTo", ("p", "task"), ("a", "task")),
            wire("w4", "handsWorkTo", ("p", "task"), ("b", "task")),
            wire("w5", "runsNext", ("a", "then"), ("j", "start")),
            wire("w6", "runsNext", ("b", "then"), ("j", "start")),
            wire("w7", "results", ("a", "result"), ("j", "inputs")),
            wire("w8", "results", ("b", "result"), ("j", "inputs")),
        ]),
    );
    assert!(
        dove_flow::validate(&flow).iter().all(|problem| problem.severity != dove_flow::Severity::Error),
        "{:#?}",
        dove_flow::validate(&flow)
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Which structure for the undo stack?");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let flow_events = h.flow();
    let running = |id: &str| {
        flow_events.iter().filter(|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == id)).count()
    };
    assert_eq!((running("a"), running("b"), running("j")), (1, 1, 1), "both ran, the Judge once: {flow_events:#?}");
    let at = |what: &str, matches: &dyn Fn(&FlowEvent) -> bool| h.at(what, matches);
    let done =
        |id: &'static str| move |event: &FlowEvent| matches!(event, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == id);
    let waited = at(
        "one of two arrived",
        &|event| matches!(event, FlowEvent::Node { node, state: NodeState::Waiting, detail: Some(detail), .. } if &**node == "j" && detail == "1 of 2 arrived"),
    );
    let judged = at("Judge running", &|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == "j"));
    assert!(at("Alpha done", &done("a")) < judged && at("Beta done", &done("b")) < judged && waited < judged, "{flow_events:#?}");
    // The Judge's task holds both answers.
    let judge =
        h.requests().into_iter().find(|ctx| me(ctx).starts_with("Judge")).and_then(|ctx| user_texts(&ctx).first().cloned()).unwrap();
    assert!(judge.contains("ALPHA: use a ring buffer") && judge.contains("BETA: use a linked list"), "{judge}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A step with nothing to do ends its branch, the chat's own agent as any
/// other: the steps after it don't run, and the run says why. Where a step
/// waits for it, the flow goes on.
#[test]
fn a_step_with_nothing_to_do_ends_its_branch() {
    let script = |ctx: &Context| match me(ctx).trim_end_matches(|c: char| c.is_ascii_digit()) {
        "Fixer" => tool("yield", json!({ "nothing": "The bug is gone." })),
        "Tester" => tool("yield", json!({ "result": "tested" })),
        _ if user_texts(ctx).last().is_some_and(|asked| asked.contains("empty")) => answer("Nothing to do: the log is empty."),
        _ => answer("One bug."),
    };
    let agent =
        |id: &str, role: &str| json!({ "id": id, "at": [0, 0], "kind": "agent", "role": role, "model": "anthropic/claude-opus-5-5" });
    let nodes = json!([
        { "id": "p", "at": [0, 0], "kind": "onPrompt" },
        agent("f", "Finder"),
        agent("x", "Fixer"),
        agent("t", "Tester"),
        report_node("r", "always", json!([])),
    ]);
    let mut wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("f", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("f", "task")),
        wire("w3", "runsNext", ("f", "then"), ("x", "start")),
        wire("w4", "results", ("f", "result"), ("x", "inputs")),
        wire("w5", "runsNext", ("x", "then"), ("t", "start")),
        wire("w6", "results", ("x", "result"), ("t", "inputs")),
        wire("w7", "runsNext", ("t", "then"), ("r", "report")),
    ];
    let dir = flows_dir();
    let run = |name: &str, wires: &[Json], prompt: &str| {
        let flow = small_flow(name, nodes.clone(), json!(wires));
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        h.prompt(prompt);
        assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
        h
    };
    let asked = |h: &Harness, name: &str| h.requests().iter().any(|ctx| me(ctx).starts_with(name));

    let h = run("First", &wires, "Fix what the empty log shows");
    assert!(!asked(&h, "Fixer") && !asked(&h, "Tester"));
    for id in ["x", "t"] {
        assert_eq!(skipped(&h, id).as_deref(), Some("Finder had nothing to do"), "{id}: {:#?}", h.flow());
    }
    assert!(system(&h.requests()[0]).contains(crate::tools::yield_::ENTRY_IDLE), "it is told how to say so");
    drop(h);

    let h = run("Second", &wires, "Fix what the log shows");
    assert!(asked(&h, "Fixer") && !asked(&h, "Tester"));
    assert_eq!(skipped(&h, "t").as_deref(), Some("Fixer had nothing to do"));
    let said = "• Fixer: Nothing to do: The bug is gone.; the steps after it didn't run";
    assert!(h.notices().iter().any(|notice| notice.contains(said)), "{:#?}", h.notices());
    drop(h);

    // Tester waits for Finder and Fixer both.
    wires.push(wire("w8", "runsNext", ("f", "then"), ("t", "start")));
    let h = run("Joined", &wires, "Fix what the log shows");
    assert!(asked(&h, "Fixer") && asked(&h, "Tester"));
    let _ = std::fs::remove_dir_all(dir);
}

/// Solo + reviewer: the Reviewer's verdict decides (Branch on a field); a
/// `changes` verdict revives the chat's own agent with the review.
#[test]
fn solo_reviewer_branches_on_the_verdict_and_retries_the_entry_agent() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            let reviews = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            return answer(&format!("Solo: done, take {}", reviews + 1));
        }
        // The Reviewer: changes the first time, approve the second.
        let task = user_texts(ctx).first().cloned().unwrap_or_default();
        let verdict = if task.contains("take 1") { "changes" } else { "approve" };
        tool("yield", json!({ "result": { "summary": format!("reviewed: {verdict}"), "verdict": verdict } }))
    };
    let flow = dove_flow::templates::template("solo-reviewer").unwrap();
    let flow = dove_flow::Flow { id: dove_flow::FlowId::new("0193c2e4-0000-7000-8000-00000000solo"), ..flow };
    let dir = flows_dir();
    let mut h = Harness::start(Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script));
    h.prompt("Rename the config loader.");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let branch: Vec<Option<String>> = h
        .flow()
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, state: NodeState::Done, detail, .. } if &**node == "n4" => Some(detail.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(branch, [Some("no".to_owned()), Some("yes".to_owned())]);
    // The chat's agent took a second turn with the review as its instruction.
    let solo: Vec<Context> = h.requests().into_iter().filter(|ctx| !has_tool(ctx, "yield") && !is_summary(ctx)).collect();
    let retry = solo.last().and_then(|ctx| user_texts(ctx).last().cloned()).unwrap();
    assert!(retry.contains("‘Check’ said no after your change") && retry.contains("reviewed: changes"), "{retry}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn reports_follow_when_and_test_runs_preview() {
    let destinations = json!([
        { "server": "slack", "tool": "post_message", "args": { "channel": "#ok", "text": "{flow} {status}: {summary}" }, "content": "summary", "enabled": true, "when": "onSuccess" },
        { "server": "linear", "tool": "create_issue", "args": { "team": "ENG", "title": "{flow} failed", "description": "{report}" }, "content": "full", "enabled": true, "when": "onFailure" },
    ]);
    let flow = |name: &str, command_ok: bool| {
        small_flow(
            name,
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Ship", "command": if command_ok { "ship" } else { "explode" } },
                report_node("r", "always", destinations.clone()),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("c", "run")),
                wire("w2", "runsNext", ("c", "then"), ("r", "report")),
                wire("w3", "results", ("c", "output"), ("r", "results")),
            ]),
        )
    };
    let bash: Answer = Arc::new(|args, _| match args["command"].as_str() {
        Some("ship") => (true, "shipped v2".into()),
        _ => (false, "boom: the ship exploded".into()),
    });
    let summary = |_: &Context| answer("Shipped.");

    // Success: Slack (on success) posts, Linear (on failure) doesn't.
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow("Ship ok", true))), summary);
    setup.bash = bash.clone();
    let mut h = Harness::start(setup);
    h.prompt("ship it");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    assert_eq!(h.posts(), [("post_message".to_owned(), json!({ "channel": "#ok", "text": "Ship ok succeeded: Shipped." }))]);
    drop(h);

    // Failure: the unwired `failed` fails the run; Linear gets the full report.
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow("Ship bad", false))), summary);
    setup.bash = bash.clone();
    let mut h = Harness::start(setup);
    h.prompt("ship it");
    let outcome = h.until_finished(1);
    assert!(matches!(&outcome, RunOutcome::Failure(reason) if reason.contains("Ship: boom")), "{outcome:?}");
    let posts = h.posts();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].0, "create_issue");
    assert_eq!(posts[0].1["title"], "Ship bad failed");
    assert!(posts[0].1["description"].as_str().unwrap().contains("# Ship bad — failed: Ship: boom"), "{posts:?}");
    drop(h);

    // A Test run previews instead of posting.
    let saved = flow("Ship test", true);
    let mut setup = Setup::new(FlowChoice::TestRun { flow: saved.id.as_str().into(), post: false, file: None }, summary);
    setup.bash = bash;
    setup.saved = Some(saved);
    let mut h = Harness::start(setup);
    h.prompt("ship it");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    assert!(h.posts().is_empty());
    assert!(h.notices().iter().any(|notice| notice == "Would post to Slack #ok: Ship test succeeded: Shipped."), "{:?}", h.notices());
    assert!(
        h.flow()
            .iter()
            .any(|event| matches!(event, FlowEvent::Reported { preview: true, ok: true, destination, .. } if destination == "Slack #ok"))
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A follow-up after a conductor run starts a new run with the last report.
#[test]
fn a_follow_up_starts_a_new_run_with_the_last_report() {
    let flow = small_flow(
        "Two runs",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Run", "command": "echo {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("c", "run")),
            wire("w2", "runsNext", ("c", "then"), ("r", "report")),
            wire("w3", "results", ("c", "output"), ("r", "results")),
        ]),
    );
    let dir = flows_dir();
    let mut h = Harness::start(Setup::new(FlowChoice::File(write_flow(&dir, &flow)), |ctx: &Context| {
        let report = user_texts(ctx).first().cloned().unwrap_or_default();
        answer(&format!("Summary of: {}", report.lines().find(|line| line.starts_with("ran ")).unwrap_or("?")))
    }));
    h.prompt("first");
    h.until_finished(1);
    h.until("Done", |event| matches!(event, Event::Status(Status::Done)));
    h.prompt("second");
    h.until_finished(2);
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0], format!("echo {q}first{q}", q = shell_quote()));
    assert!(
        commands[1].starts_with("echo ") && commands[1].contains("second\n\n# Last run's report\nSummary of: ran echo "),
        "{commands:?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A message sent while a run goes that has no agent to steer waits for
/// the run to end and starts the next one. The loop says so when it takes
/// the message (a UI shows it as queued, not as steering), and shows it as
/// the user's only when that run starts.
#[test]
fn a_message_during_a_run_with_no_agent_to_steer_waits_for_the_next_run_and_the_loop_says_so() {
    use std::sync::atomic::AtomicBool;

    let flow = small_flow(
        "Held for the next run",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Run", "command": "echo {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("c", "run")),
            wire("w2", "runsNext", ("c", "then"), ("r", "report")),
            wire("w3", "results", ("c", "output"), ("r", "results")),
        ]),
    );
    let dir = flows_dir();
    // The first run's summary waits for the test: the run is not over, and
    // none of its agents runs.
    let (summarizing, release) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let (at_summary, go) = (summarizing.clone(), release.clone());
    let mut h = Harness::start(Setup::new(FlowChoice::File(write_flow(&dir, &flow)), move |_: &Context| {
        if !at_summary.swap(true, Ordering::SeqCst) {
            while !go.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        answer("Summary.")
    }));
    h.prompt("first");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !summarizing.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the first run never reached its summary");
        std::thread::sleep(Duration::from_millis(5));
    }
    h.send(Command::Steer { text: "second".into(), attachments: Vec::new() });
    let held = h.until("the loop to say what it does with the message", |event| matches!(event, Event::Deferred(_)));
    assert!(matches!(&held, Event::Deferred(Deferred::NextRun { text }) if text == "second"), "{held:?}");
    let shown = |h: &Harness| h.seen.iter().any(|event| matches!(event, Event::ItemAdded(Item::User { text, .. }) if text == "second"));
    assert!(!shown(&h), "it is not in the conversation while it waits");

    release.store(true, Ordering::SeqCst);
    h.until_finished(2);
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands.len(), 2);
    assert!(commands[1].starts_with(&format!("echo {}second", shell_quote())), "{commands:?}");
    assert!(shown(&h), "the run it started shows it");
    let _ = std::fs::remove_dir_all(dir);
}

/// `Command::Fire` runs from another trigger; one that comes while a run
/// goes waits for it.
#[test]
fn fire_runs_a_trigger_and_queues_behind_a_run() {
    let flow = small_flow(
        "Saves",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "s", "at": [0, 0], "kind": "onFileSave", "pattern": "**/*.rs" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Check", "command": "check {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("s", "then"), ("c", "run")),
            wire("w2", "runsNext", ("c", "then"), ("r", "report")),
            wire("w3", "runsNext", ("p", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut h = Harness::start(Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model));
    let fire = |text: &str| Command::Fire {
        trigger: "s".into(),
        payload: TriggerPayload { text: text.into(), files: vec!["src/a.rs".into()], data: None },
    };
    h.send(fire("a.rs"));
    h.send(fire("b.rs"));
    h.until_finished(2);
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands.len(), 2);
    assert!(commands[0].starts_with(&format!("check {}a.rs", shell_quote())), "{commands:?}");
    assert!(commands[1].starts_with(&format!("check {}b.rs", shell_quote())), "{commands:?}");
    let triggers: Vec<String> = h
        .flow()
        .iter()
        .filter_map(|event| match event {
            FlowEvent::RunStarted { trigger, .. } => Some(trigger.to_string()),
            _ => None,
        })
        .collect();
    assert_eq!(triggers, ["s", "s"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// The built-in flow: every prompt is a run of it, and nothing else changes.
#[test]
fn the_builtin_flow_runs_each_prompt() {
    let mut setup = Setup::new(FlowChoice::Builtin, |_: &Context| answer("Hello."));
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let loaded = h.until("Loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(matches!(loaded, Event::Flow(FlowEvent::Loaded { flow, .. }) if &*flow == "flock"));
    h.prompt("hi");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let notices: Vec<String> = h.notices().into_iter().filter(|notice| notice.starts_with("Report")).collect();
    assert!(notices.is_empty(), "the built-in flow's answer is its report: {notices:?}");
}

/// A run keeps what it spent in its row while it runs: when dove closes in
/// the middle (the lead's `sleep 45` here), its cost isn't lost.
#[test]
fn a_running_run_keeps_what_it_spent() {
    let script = |ctx: &Context| match results(ctx).iter().any(|(called, _)| called == "bash") {
        false if has_tool(ctx, "bash") => tool("bash", json!({ "command": "sleep 45" })),
        _ => answer("Done."),
    };
    let mut setup = Setup::new(FlowChoice::Builtin, script);
    setup.mcp = false;
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held = release.clone();
    setup.bash = Arc::new(move |_, _| {
        let until = Instant::now() + Duration::from_secs(30);
        while !held.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        (true, "slept".into())
    });
    let mut h = Harness::start(setup);
    h.prompt("Run sleep 45.");
    let db = h.dir.join("agent").join("dove.db");
    let spent = || -> Option<f64> {
        let db = rusqlite::Connection::open(&db).ok()?;
        db.query_row("SELECT cost_usd FROM flow_runs WHERE finished_at IS NULL", [], |row| row.get(0)).ok()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut while_running = None;
    while Instant::now() < deadline {
        if let Some(cost) = spent().filter(|cost| *cost > 0.0) {
            while_running = Some(cost);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    release.store(true, Ordering::SeqCst);
    assert!(while_running.is_some(), "the lead's first step is in the run's row before the run ends");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
}

/// A Default team lead that writes `files` (path, lines) itself and then
/// answers; its reviewer approves with a finding the lead reads.
fn builds_alone(files: Vec<(String, usize)>) -> impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static {
    move |ctx: &Context| {
        if has_tool(ctx, "yield") {
            return tool(
                "yield",
                json!({ "result": { "verdict": "changes", "summary": "REVIEWED: an off-by-one in part0.c", "issues": [] } }),
            );
        }
        if has_tool(ctx, "write") && !results(ctx).iter().any(|(called, _)| called == "write") {
            let files: Vec<Json> =
                files.iter().map(|(path, lines)| json!({ "path": path, "content": "x = 1;\n".repeat(*lines) })).collect();
            return tool("write", json!({ "files": files }));
        }
        answer("Built it.")
    }
}

/// The skipped node `id`'s reason in `h`'s run.
fn skipped(h: &Harness, id: &str) -> Option<String> {
    h.flow().into_iter().find_map(|event| match event {
        FlowEvent::Node { node, state: NodeState::Skipped, detail, .. } if &*node == id => Some(detail.unwrap_or_default()),
        _ => None,
    })
}

/// A Default team lead that builds a project alone, 9 new files and 551
/// lines, past the review bar: the reviewer starts on it once the lead is
/// done, and the lead's next turn reads its findings.
#[test]
fn a_large_change_the_lead_made_alone_is_reviewed() {
    let mut files: Vec<(String, usize)> = (0..8).map(|n| (format!("src/part{n}.c"), 61)).collect();
    files.push(("Makefile".into(), 63));
    let mut setup = Setup::new(FlowChoice::Builtin, builds_alone(files));
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Write a small path tracer with a Makefile.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert!(skipped(&h, "reviewer").is_none(), "the reviewer ran: {:#?}", h.flow());
    assert!(h.notices().iter().any(|notice| notice.contains("The lead changed 9 files, 551 lines without a review")), "{:?}", h.notices());
    let reviewed = h
        .requests()
        .into_iter()
        .filter(|ctx| !has_tool(ctx, "yield") && has_tool(ctx, "write"))
        .any(|ctx| user_texts(&ctx).iter().any(|text| text.contains("REVIEWED: an off-by-one")));
    assert!(reviewed, "the lead got the reviewer's findings");
    let reviewers = h.requests().into_iter().filter(|ctx| has_tool(ctx, "yield")).count();
    assert_eq!(reviewers, 1, "one review a run");
}

/// A small change the lead made alone isn't reviewed: the reviewer's node
/// says why, and the chat says it once, quietly, with the change's size.
#[test]
fn a_small_change_the_lead_made_alone_says_why_nothing_reviewed_it() {
    let mut setup = Setup::new(FlowChoice::Builtin, builds_alone(vec![("src/main.c".into(), 10)]));
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Write a hello world.");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let reviewer = skipped(&h, "reviewer").expect("the reviewer is skipped");
    assert!(
        reviewer.contains("(1 file, 10 lines) is below Default team's review bar") && reviewer.contains("Unless you ask for a review"),
        "{reviewer}"
    );
    let said: Vec<String> = h.notices().into_iter().filter(|notice| notice.starts_with("Not reviewed")).collect();
    assert_eq!(said, ["Not reviewed: 1 file, 10 lines is below the team's review bar."]);
    let worker = skipped(&h, "worker").expect("the worker is skipped");
    assert!(worker.starts_with("The lead did the work itself"), "{worker}");
    assert!(h.requests().iter().all(|ctx| !has_tool(ctx, "yield")), "no reviewer started");
}

/// In a project with a large change already uncommitted when the run
/// begins (and caches lying about), the lead's two-line note is all the run
/// changed: it isn't reviewed, and the chat says what it measured.
#[test]
fn what_was_uncommitted_before_the_run_is_not_the_leads_change() {
    let mut setup = Setup::new(FlowChoice::Builtin, builds_alone(vec![("NOTES.md".into(), 2)]));
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    std::fs::write(project.join("README.md"), "test project\n\nBuild with make.\n").unwrap();
    std::fs::create_dir_all(project.join("src")).unwrap();
    for n in 0..9 {
        std::fs::write(project.join("src").join(format!("part{n}.cpp")), "int x;\n".repeat(99)).unwrap();
    }
    std::fs::create_dir_all(project.join("__pycache__")).unwrap();
    std::fs::write(project.join("__pycache__").join("old.pyc"), "cached\n".repeat(300)).unwrap();
    h.prompt("Add a note.");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let said: Vec<String> = h.notices().into_iter().filter(|notice| notice.contains("review")).collect();
    assert_eq!(said, ["Not reviewed: 1 file, 2 lines is below the team's review bar."]);
    assert!(h.requests().iter().all(|ctx| !has_tool(ctx, "yield")), "no reviewer started");
}

/// A team asked at most twice a run: the Lead's third member doesn't start,
/// and its result says why.
#[test]
fn a_team_starts_no_member_past_its_limit() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if task_tool(ctx).contains("`researcher`") {
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [
                        { "name": "Res1", "agent": "researcher", "task": "RES: one" },
                        { "name": "Res2", "agent": "researcher", "task": "RES: two" },
                        { "name": "Res3", "agent": "researcher", "task": "RES: three" },
                    ]}),
                );
            }
            return tool("yield", json!({ "result": "Lead: done." }));
        }
        tool("yield", json!({ "result": format!("found by {}", me(ctx)) }))
    };
    let file = json!({
        "format": "dove-flow", "version": 1, "id": "0193c2e4-0000-7000-8000-00000000team", "name": "Team limit",
        "limits": { "budget": 5.0, "maxAgents": 8, "maxDepth": 2 }, "talk": "wired",
        "graph": {
            "nodes": [
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "t", "at": [0, 0], "kind": "swarm", "swarm": "team" },
                report_node("r", "always", json!([])),
            ],
            "wires": [
                wire("w1", "runsNext", ("p", "then"), ("t", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("t", "task")),
                wire("w3", "runsNext", ("t", "then"), ("r", "report")),
            ],
        },
        "swarms": { "team": { "name": "Team", "questions": 2, "graph": {
            "nodes": [
                { "id": "s1", "at": [0, 0], "kind": "swarmInput" },
                { "id": "s2", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5" },
                { "id": "s3", "at": [0, 0], "kind": "agent", "role": "Researcher", "model": "anthropic/claude-opus-5-5", "purpose": "Answers one question." },
                { "id": "s5", "at": [0, 0], "kind": "swarmOutput", "outputs": ["findings"] },
            ],
            "wires": [
                wire("v1", "handsWorkTo", ("s1", "task"), ("s2", "task")),
                wire("v2", "handsWorkTo", ("s2", "hands"), ("s3", "task")),
                wire("v4", "results", ("s3", "result"), ("s5", "findings")),
                wire("v6", "runsNext", ("s2", "then"), ("s5", "done")),
            ],
        } } },
    });
    let flow = dove_flow::parse(&file.to_string()).unwrap();
    assert!(
        dove_flow::validate(&flow).iter().all(|problem| problem.severity != dove_flow::Severity::Error),
        "{:#?}",
        dove_flow::validate(&flow)
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Find it.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let started = h
        .flow()
        .iter()
        .filter(|event| matches!(event, FlowEvent::Copy { node, state: NodeState::Running, .. } if &**node == "t/s3"))
        .count();
    assert_eq!(started, 2, "the third member never starts: {:#?}", h.flow());
    let lead = h.requests().into_iter().rfind(|ctx| task_tool(ctx).contains("`researcher`")).unwrap();
    let told = results(&lead).into_iter().filter(|(called, _)| called == "task").map(|(_, text)| text).collect::<Vec<_>>().join("\n");
    assert!(told.contains("asked its members 2 times already"), "{told}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A turned-off Loop until runs its body once, then goes on through `done`.
#[test]
fn a_turned_off_loop_runs_its_body_once() {
    let flow = small_flow(
        "Loop off",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "l", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "green" }, "maxRounds": 3, "off": true },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Check", "command": "check" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("l", "start")),
            wire("w2", "runsNext", ("l", "body"), ("c", "run")),
            wire("w3", "runsNext", ("c", "then"), ("l", "again")),
            wire("w4", "results", ("c", "output"), ("l", "value")),
            wire("w6", "runsNext", ("l", "done"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model);
    setup.bash = Arc::new(|_, _| (true, "still red".into()));
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("go");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands, ["check"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// Ask me's "Change…" aimed at the chat's own agent: the note is its next
/// turn, and the run asks again after it.
#[test]
fn change_sends_the_note_to_the_chats_agent() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let notes = user_texts(ctx).iter().filter(|text| text.contains("Mention the license.")).count();
        answer(&format!("Draft {}", notes + 1))
    };
    let flow = small_flow(
        "Change it",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "Writer", "model": "anthropic/claude-opus-5-5" },
            { "id": "k", "at": [0, 0], "kind": "askMeFirst", "question": "Ship it?" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("a", "task")),
            wire("w3", "runsNext", ("a", "then"), ("k", "ask")),
            wire("w4", "runsNext", ("k", "approved"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Write the README.");
    for reply in ["change\nMention the license.", "approve"] {
        let Event::ApprovalRequested(approval) = h.until("Ship it?", |event| matches!(event, Event::ApprovalRequested(_))) else {
            unreachable!()
        };
        assert_eq!(approval.title, "Ship it?");
        h.send(Command::Respond { approval: approval.id.clone(), option: reply.into() });
    }
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let last = h.requests().into_iter().rfind(|ctx| !is_summary(ctx)).and_then(|ctx| user_texts(&ctx).last().cloned()).unwrap();
    assert!(last.contains("# Your note\nMention the license."), "{last}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Running a budgeted flow on a model with no configured pricing emits a
/// warning notice so USD budgets never silently fail to enforce.
#[test]
fn budgeted_flow_warns_when_running_on_an_unpriced_model() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            return answer("Lead done.");
        }
        tool("yield", json!({ "result": "Worker done." }))
    };
    let flow = small_flow(
        "Unpriced budget check",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads." },
            { "id": "w", "at": [0, 0], "kind": "agent", "role": "Worker", "model": "venice/deepseek-v4.1-flash-1214-uncensored", "purpose": "Works." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("w", "start")),
            wire("w4", "results", ("lead", "result"), ("w", "inputs")),
            wire("w5", "runsNext", ("w", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Check pricing warning.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let warned: Vec<String> = h
        .notices()
        .into_iter()
        .filter(|notice| notice.contains("has no pricing configured") && notice.contains("venice/deepseek-v4.1-flash-1214-uncensored"))
        .collect();
    assert_eq!(warned.len(), 1, "expected exactly one unpriced-model budget warning: {:?}", h.notices());
    assert!(warned[0].contains("$5 budget"), "{:?}", warned);
    let _ = std::fs::remove_dir_all(dir);
}

/// A delegated agent reached over a UI-created `can ask` wire (`wire.ask = Some(...)`)
/// still runs its downstream continuation (sibling verifier) and returns the
/// combined result to its lead, while the lead's `# Agents` prompt names its
/// wired children directly.
#[test]
fn delegated_agent_with_ask_wire_runs_downstream_continuation_and_lists_children_in_prompt() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({
                        "context": "Implement parser fix.",
                        "blocking": true,
                        "tasks": [{ "name": "Eng1", "agent": "engineer", "task": "Fix parser" }]
                    }),
                );
            }
            return answer("Lead finished with verified fix.");
        }
        match me(ctx).trim_end_matches(|c: char| c.is_ascii_digit()) {
            "Eng" => tool("yield", json!({ "result": "ENGINEER_PATCH_OK" })),
            _ => {
                let prompt = user_texts(ctx).join("\n");
                assert!(prompt.contains("ENGINEER_PATCH_OK"), "verifier should receive engineer output: {prompt}");
                tool("yield", json!({ "result": "VERIFIER_PASS" }))
            }
        }
    };
    let mut ask_wire = wire("w3", "handsWorkTo", ("lead", "hands"), ("eng", "task"));
    ask_wire["ask"] = json!({ "purpose": "Implements changes", "max": 3, "bothWays": false });
    let flow = small_flow(
        "Delegated with ask continuation",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Coordinates engineering." },
            { "id": "eng", "at": [0, 0], "kind": "agent", "role": "Engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Implements assigned changes." },
            { "id": "ver", "at": [0, 0], "kind": "agent", "role": "Verification engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Verifies changes." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            ask_wire,
            wire("w4", "runsNext", ("eng", "then"), ("ver", "start")),
            wire("w5", "results", ("eng", "result"), ("ver", "inputs")),
            wire("w6", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Fix the parser.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Lead prompt lists wired children directly inside `# Agents`.
    let lead_req = h.requests().into_iter().find(|ctx| !has_tool(ctx, "yield")).unwrap();
    let lead_sys = system(&lead_req);
    assert!(
        lead_sys.contains("Your wired agents in this flow") && lead_sys.contains("- `engineer`: Implements assigned changes."),
        "lead system prompt should list wired children: {lead_sys}"
    );
    // Verifier ran in Engineer's continuation and its output reached the lead.
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "ver")),
        "verifier must run behind a UI `can ask` wire: {:#?}",
        h.flow()
    );
    let lead_final = h.requests().into_iter().rfind(|ctx| !has_tool(ctx, "yield")).unwrap();
    let task_out = results(&lead_final).into_iter().find(|(n, _)| n == "task").map(|(_, t)| t).unwrap_or_default();
    assert!(task_out.contains("ENGINEER_PATCH_OK") && task_out.contains("VERIFIER_PASS"), "lead receives both outputs: {task_out}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Stress test: 2-hop parallel pipelines of 4 and 8 branches
/// (`OnPrompt -> Engineer 1..N -> Verification engineer 1..N -> Lead verification engineer -> Report`)
/// run concurrently with staggered timings and join ONCE at `Lead verification engineer`
/// with every branch's answer intact and zero duplicate activations.
#[test]
fn multi_hop_parallel_engineers_and_verifiers_join_once_at_lead_verifier() {
    for branches in [4usize, 8usize] {
        let lv_calls = Arc::new(AtomicUsize::new(0));
        let lv_seen = Arc::new(Mutex::new(String::new()));
        let lv_calls_s = lv_calls.clone();
        let lv_seen_s = lv_seen.clone();
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let name = me(ctx);
            let branch_idx = |s: &str, prefix: &str| -> usize {
                // `default_name("engineer_4", 0)` produces `"Engineer_41"` (copy #1 suffix).
                let rest = s.strip_prefix(prefix).unwrap_or("");
                let stem = rest.strip_suffix('1').unwrap_or(rest);
                stem.parse().unwrap_or(1)
            };
            if name.starts_with("Engineer_") {
                let idx = branch_idx(&name, "Engineer_");
                std::thread::sleep(Duration::from_millis((branches.saturating_sub(idx) as u64) * 8));
                tool("yield", json!({ "result": format!("ENG_DONE_{idx}") }))
            } else if name.starts_with("Verifier_") {
                let idx = branch_idx(&name, "Verifier_");
                let prompt = user_texts(ctx).join("\n");
                assert!(prompt.contains(&format!("ENG_DONE_{idx}")), "{name} missed engineer output: {prompt}");
                std::thread::sleep(Duration::from_millis((idx as u64) * 6));
                tool("yield", json!({ "result": format!("VER_OK_{idx}") }))
            } else {
                lv_calls_s.fetch_add(1, Ordering::SeqCst);
                *lv_seen_s.lock().unwrap() = user_texts(ctx).join("\n");
                tool("yield", json!({ "result": "ALL_VERIFIED" }))
            }
        };

        let mut nodes = vec![
            json!({ "id": "p", "at": [0, 0], "kind": "onPrompt" }),
            json!({ "id": "lv", "at": [0, 0], "kind": "agent", "role": "Lead verification engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Joins all verifiers." }),
            report_node("r", "always", json!([])),
        ];
        let mut wires =
            vec![wire("wr1", "runsNext", ("lv", "then"), ("r", "report")), wire("wr2", "results", ("lv", "result"), ("r", "results"))];
        for i in 1..=branches {
            let e = format!("e{i}");
            let v = format!("v{i}");
            nodes.push(json!({ "id": e, "at": [0, 0], "kind": "agent", "role": format!("Engineer {i}"), "model": "anthropic/claude-opus-5-5", "purpose": "Builds." }));
            nodes.push(json!({ "id": v, "at": [0, 0], "kind": "agent", "role": format!("Verifier {i}"), "model": "anthropic/claude-opus-5-5", "purpose": "Verifies." }));
            wires.push(wire(&format!("wp_t_{i}"), "runsNext", ("p", "then"), (&e, "start")));
            wires.push(wire(&format!("wp_w_{i}"), "handsWorkTo", ("p", "task"), (&e, "task")));
            wires.push(wire(&format!("we_t_{i}"), "runsNext", (&e, "then"), (&v, "start")));
            wires.push(wire(&format!("we_r_{i}"), "results", (&e, "result"), (&v, "inputs")));
            wires.push(wire(&format!("wv_t_{i}"), "runsNext", (&v, "then"), ("lv", "start")));
            wires.push(wire(&format!("wv_r_{i}"), "results", (&v, "result"), ("lv", "inputs")));
        }

        let mut flow = small_flow(&format!("Multi-hop {branches}x"), Json::Array(nodes), Json::Array(wires));
        flow.limits.max_agents = 16;
        assert!(
            dove_flow::validate(&flow).iter().all(|p| p.severity != dove_flow::Severity::Error),
            "branches={branches} should validate cleanly: {:#?}",
            dove_flow::validate(&flow)
        );
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        h.prompt("Build and verify all modules.");
        assert_eq!(h.until_finished(1), RunOutcome::Success, "branches={branches}: {:#?}", h.flow());
        assert_eq!(lv_calls.load(Ordering::SeqCst), 1, "branches={branches}: Lead verification engineer must run exactly once");
        let joined = lv_seen.lock().unwrap().clone();
        for i in 1..=branches {
            assert!(joined.contains(&format!("VER_OK_{i}")), "branches={branches}: missing VER_OK_{i} in {joined}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Custom flows record clear skip reasons for unreached delegated agents and
/// downstream steps so the live run view explains why they didn't run.
#[test]
fn custom_flow_skipped_nodes_explain_why_they_did_not_run() {
    let flow = small_flow(
        "Solo lead skip reasons",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Leads." },
            { "id": "eng", "at": [0, 0], "kind": "agent", "role": "Engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Builds." },
            { "id": "ver", "at": [0, 0], "kind": "agent", "role": "Verification engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Verifies." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("eng", "task")),
            wire("w4", "runsNext", ("eng", "then"), ("ver", "start")),
            wire("w5", "results", ("eng", "result"), ("ver", "inputs")),
            wire("w6", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), |_: &Context| answer("Handled it myself."));
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Do the task.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let eng_why = skipped(&h, "eng").expect("Engineer should be Skipped");
    let ver_why = skipped(&h, "ver").expect("Verifier should be Skipped");
    assert!(eng_why.contains("Lead engineer finished without delegating"), "eng_why={eng_why}");
    assert!(ver_why.contains("Engineer never ran"), "ver_why={ver_why}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Parallel agent branches converging directly on a non-agent tool node
/// (`RunCommand`) must wait for all branches and execute the tool node once.
#[test]
fn parallel_branches_join_once_into_non_agent_tool_node() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        if name.starts_with("Eng1") {
            std::thread::sleep(Duration::from_millis(25));
        }
        tool("yield", json!({ "result": format!("done {name}") }))
    };
    let flow = small_flow(
        "Parallel into tool",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "e1", "at": [0, 0], "kind": "agent", "role": "Eng1", "model": "anthropic/claude-opus-5-5", "purpose": "Part 1." },
            { "id": "e2", "at": [0, 0], "kind": "agent", "role": "Eng2", "model": "anthropic/claude-opus-5-5", "purpose": "Part 2." },
            { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Verify all", "command": "verify-all" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("e1", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("e1", "task")),
            wire("w3", "runsNext", ("p", "then"), ("e2", "start")),
            wire("w4", "handsWorkTo", ("p", "task"), ("e2", "task")),
            wire("w5", "runsNext", ("e1", "then"), ("cmd", "run")),
            wire("w6", "runsNext", ("e2", "then"), ("cmd", "run")),
            wire("w7", "runsNext", ("cmd", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.bash = Arc::new(|_, _| (true, "all verified".into()));
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Build both parts and verify.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands, ["verify-all"], "tool join must run exactly once");
    let _ = std::fs::remove_dir_all(dir);
}

/// An unreached parallel fork in an untaken branch must not deadlock a shared
/// downstream join reached by the taken branch, and skipped steps explain why.
#[test]
fn inactive_fork_in_untaken_branch_does_not_deadlock_join() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            return answer("ran Solo");
        }
        tool("yield", json!({ "result": format!("ran {}", me(ctx)) }))
    };
    let flow = small_flow(
        "Branch with parallel alt",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "contains", "text": "fast" } },
            { "id": "solo", "at": [0, 0], "kind": "agent", "role": "Solo", "model": "anthropic/claude-opus-5-5", "purpose": "Fast path." },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "BranchA", "model": "anthropic/claude-opus-5-5", "purpose": "Slow A." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "BranchB", "model": "anthropic/claude-opus-5-5", "purpose": "Slow B." },
            { "id": "join", "at": [0, 0], "kind": "agent", "role": "Finalizer", "model": "anthropic/claude-opus-5-5", "purpose": "Wraps up." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("chk", "check")),
            wire("w2", "runsNext", ("chk", "yes"), ("solo", "start")),
            wire("w3", "handsWorkTo", ("p", "task"), ("solo", "task")),
            wire("w4", "runsNext", ("chk", "no"), ("par", "start")),
            wire("w5", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w6", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w7", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w8", "runsNext", ("solo", "then"), ("join", "start")),
            wire("w9", "results", ("solo", "result"), ("join", "inputs")),
            wire("w10", "runsNext", ("a", "then"), ("join", "start")),
            wire("w11", "runsNext", ("b", "then"), ("join", "start")),
            wire("w12", "results", ("a", "result"), ("join", "inputs")),
            wire("w13", "results", ("b", "result"), ("join", "inputs")),
            wire("w14", "runsNext", ("join", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("take the fast path");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "join")),
        "Finalizer must run without deadlocking on the untaken parallel branch: {:#?}",
        h.flow()
    );
    let par_why = skipped(&h, "par").expect("Parallel should be Skipped");
    assert!(par_why.contains("took another path"), "par_why={par_why}");
    let a_why = skipped(&h, "a").expect("BranchA should be Skipped");
    assert!(a_why.contains("Parallel never ran"), "a_why={a_why}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A `both_ways: true` ask-back to a flow-run agent must not steal its flow
/// continuation or re-trigger downstream flow steps when answering the caller.
#[test]
fn both_ways_ask_back_does_not_retrigger_downstream_flow_steps() {
    let final_runs = Arc::new(AtomicUsize::new(0));
    let final_runs_s = final_runs.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        if !has_tool(ctx, "yield") {
            // Entry Lead delegates to Helper once.
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({
                        "context": "Check with lead if needed.",
                        "blocking": true,
                        "tasks": [{ "name": "Helper1", "agent": "helper", "task": "Ask lead back" }]
                    }),
                );
            }
            return answer("Lead done.");
        }
        if name.starts_with("Helper") {
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({
                        "context": "Need clarification.",
                        "blocking": true,
                        "tasks": [{ "name": "AskLead", "agent": "lead", "task": "Clarify requirement" }]
                    }),
                );
            }
            return tool("yield", json!({ "result": "Helper finished with clarification" }));
        }
        if name.starts_with("AskLead") || name.starts_with("Lead") {
            return tool("yield", json!({ "result": "Clarification answer" }));
        }
        final_runs_s.fetch_add(1, Ordering::SeqCst);
        tool("yield", json!({ "result": "Finalizer done" }))
    };
    let mut ask_wire = wire("w3", "handsWorkTo", ("lead", "hands"), ("helper", "task"));
    ask_wire["ask"] = json!({ "purpose": "Helps", "max": 2, "bothWays": true });
    let flow = small_flow(
        "Both ways ask-back",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads and answers questions." },
            { "id": "helper", "at": [0, 0], "kind": "agent", "role": "Helper", "model": "anthropic/claude-opus-5-5", "purpose": "Helps." },
            { "id": "fin", "at": [0, 0], "kind": "agent", "role": "Finalizer", "model": "anthropic/claude-opus-5-5", "purpose": "Finalizes." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            ask_wire,
            wire("w4", "runsNext", ("lead", "then"), ("fin", "start")),
            wire("w5", "results", ("lead", "result"), ("fin", "inputs")),
            wire("w6", "runsNext", ("fin", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Coordinate with helper.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(final_runs.load(Ordering::SeqCst), 1, "ask-back copy must not re-trigger Finalizer");
    let _ = std::fs::remove_dir_all(dir);
}

/// Concurrent copies of a delegated agent keep `Cont::local_data` isolated so
/// staggered sibling continuations receive their own copy's output, and a
/// `both_ways: true` ask-back to a delegated parent answers its child without
/// re-triggering the delegated parent's downstream `then` step.
#[test]
fn concurrent_delegated_copies_isolate_local_data_and_ask_back_does_not_retrigger_parent_continuation() {
    let ver_runs = Arc::new(AtomicUsize::new(0));
    let ver_runs_s = ver_runs.clone();
    let seen_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_prompts_s = seen_prompts.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        if !has_tool(ctx, "yield") {
            let task_res = results(ctx).into_iter().find(|(called, _)| called == "task").map(|(_, out)| out);
            if let Some(out) = task_res {
                assert!(out.contains("TEAM_LEAD_DONE"), "Boss task result unexpected: {out}");
                return answer("Boss done.");
            }
            return tool(
                "task",
                json!({
                    "context": "Run team lead.",
                    "blocking": true,
                    "tasks": [{ "name": "TeamLead1", "agent": "team_lead", "task": "Build feature" }]
                }),
            );
        }
        if name.starts_with("TeamLead") {
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({
                        "context": "Two concurrent engineers.",
                        "blocking": true,
                        "tasks": [
                            { "name": "Eng1", "agent": "engineer", "task": "Task ONE" },
                            { "name": "Eng2", "agent": "engineer", "task": "Task TWO" }
                        ]
                    }),
                );
            }
            return tool("yield", json!({ "result": "TEAM_LEAD_DONE" }));
        }
        if name.starts_with("Eng1") {
            std::thread::sleep(std::time::Duration::from_millis(25));
            if !results(ctx).iter().any(|(called, _)| called == "task") {
                return tool(
                    "task",
                    json!({
                        "context": "Need clarification.",
                        "blocking": true,
                        "tasks": [{ "name": "AskTeamLead", "agent": "team_lead", "task": "Clarify" }]
                    }),
                );
            }
            return tool("yield", json!({ "result": "OUTPUT_FROM_ENG1" }));
        }
        if name.starts_with("Eng2") {
            return tool("yield", json!({ "result": "OUTPUT_FROM_ENG2" }));
        }
        if name.starts_with("AskTeamLead") {
            return tool("yield", json!({ "result": "CLARIFICATION_OK" }));
        }
        if name.to_ascii_lowercase().starts_with("leadfinalizer") {
            return tool("yield", json!({ "result": "LEAD_FINALIZED" }));
        }
        if name.to_ascii_lowercase().starts_with("verifier") {
            ver_runs_s.fetch_add(1, Ordering::SeqCst);
            seen_prompts_s.lock().unwrap().push(user_texts(ctx).join("\n"));
            return tool("yield", json!({ "result": "VERIFIED" }));
        }
        panic!("unexpected agent name in test script: {name}")
    };
    let mut boss_to_lead = wire("w2", "handsWorkTo", ("boss", "hands"), ("lead", "task"));
    boss_to_lead["ask"] = json!({ "purpose": "Runs team", "max": 2, "bothWays": false });
    let mut lead_to_eng = wire("w3", "handsWorkTo", ("lead", "hands"), ("eng", "task"));
    lead_to_eng["ask"] = json!({ "purpose": "Implements", "max": 4, "bothWays": true });
    let mut flow = small_flow(
        "Delegated local_data and ask-back",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "boss", "at": [0, 0], "kind": "teamLead", "role": "Boss", "model": "anthropic/claude-opus-5-5", "purpose": "Top boss." },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Team Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Delegates.", "limits": { "copies": 2 } },
            { "id": "eng", "at": [0, 0], "kind": "agent", "role": "Engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Engineers.", "limits": { "copies": 2 } },
            { "id": "ver", "at": [0, 0], "kind": "agent", "role": "Verifier", "model": "anthropic/claude-opus-5-5", "purpose": "Verifies." },
            { "id": "lead_fin", "at": [0, 0], "kind": "agent", "role": "LeadFinalizer", "model": "anthropic/claude-opus-5-5", "purpose": "Lead finalizer." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("boss", "start")),
            wire("w1b", "handsWorkTo", ("p", "task"), ("boss", "task")),
            boss_to_lead,
            lead_to_eng,
            wire("w4", "runsNext", ("eng", "then"), ("ver", "start")),
            wire("w5", "results", ("eng", "result"), ("ver", "inputs")),
            wire("w6", "runsNext", ("lead", "then"), ("lead_fin", "start")),
            wire("w6b", "results", ("lead", "result"), ("lead_fin", "inputs")),
            wire("w7", "runsNext", ("boss", "then"), ("r", "report")),
        ]),
    );
    flow.limits.max_depth = 4;
    flow.limits.max_agents = 8;
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Build and verify.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Two concurrent Eng copies produced two Verifier runs, each seeing its own Eng output.
    assert_eq!(ver_runs.load(Ordering::SeqCst), 2, "each copy triggers one Verifier");
    let prompts = seen_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    let has_1_only = prompts.iter().any(|p| p.contains("OUTPUT_FROM_ENG1") && !p.contains("OUTPUT_FROM_ENG2"));
    let has_2_only = prompts.iter().any(|p| p.contains("OUTPUT_FROM_ENG2") && !p.contains("OUTPUT_FROM_ENG1"));
    assert!(has_1_only && has_2_only, "each Verifier must see only its own copy's output: {prompts:#?}");

    // LeadFinalizer ran once for Boss->Lead, NOT a second time when Eng1 asked TeamLead back.
    let lead_fin_done =
        h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "lead_fin")).count();
    assert_eq!(lead_fin_done, 1, "ask-back to delegated TeamLead must not re-trigger LeadFinalizer: {:#?}", h.flow());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parallel_isolated_branches_merge_before_joined_run_command() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                return tool("bash", json!({ "command": "printf FROM_A > a.txt" }));
            }
            return tool("yield", json!({ "result": "WROTE_A" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(30));
                return tool("bash", json!({ "command": "printf FROM_B > b.txt" }));
            }
            return tool("yield", json!({ "result": "WROTE_B" }));
        }
        panic!("unexpected agent name in test script: {name}")
    };
    let flow = small_flow(
        "Parallel isolated merge before join",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Writes a.txt." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Writes b.txt." },
            { "id": "check", "at": [0, 0], "kind": "runCommand", "title": "Verify merged files", "command": "cat a.txt && cat b.txt" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w1b", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w2", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w3", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w4", "runsNext", ("a", "then"), ("check", "run")),
            wire("w5", "runsNext", ("b", "then"), ("check", "run")),
            wire("w6", "runsNext", ("check", "then"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Create both files and verify.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let check_done = h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "check"));
    assert!(check_done, "joined RunCommand must succeed after both isolated worktrees merge: {:#?}", h.flow());
    let _ = std::fs::remove_dir_all(dir);
}

/// Reproduces `chaos-flow-wired-brief-leak` end-to-end: in a `talk: "wired"`
/// flow with no `CanTalk` wire between `TaintedA` and `IsolatedB`, `TaintedA`
/// posts a secret to `#brief`, `Flock` sends a benign ping to `IsolatedB`, and
/// `IsolatedB` emits a text-only step (`ran == false`, skipping `take_brief()`
/// and calling `flock_briefing()` directly). `IsolatedB` must receive the ping
/// without ever seeing `TaintedA`'s `#brief` entry.
#[test]
fn wired_brief_does_not_leak_through_text_only_step_mail_briefing() {
    use std::sync::Barrier;

    let posted = Arc::new(Barrier::new(2));
    let pinged = Arc::new(Barrier::new(2));
    let posted_a = posted.clone();
    let posted_lead = posted.clone();
    let pinged_lead = pinged.clone();
    let pinged_iso = pinged.clone();
    let iso_prompts: Arc<Mutex<Vec<String>>> = Arc::default();
    let iso_seen = iso_prompts.clone();

    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        match name.as_str() {
            "TaintedA" => {
                if results(ctx).is_empty() {
                    return tool("message", json!({ "to": "#brief", "body": "API contract: SECRET_BRIEF_LEAK_9911" }));
                }
                posted_a.wait();
                tool("yield", json!({ "result": "posted" }))
            }
            "IsolatedB" => {
                let all_user: String = ctx
                    .messages
                    .iter()
                    .filter_map(|m| match m {
                        Message::User(u) => Some(text_of(&u.content)),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n---\n");
                let mut seen = iso_seen.lock().unwrap();
                seen.push(all_user.clone());
                let step = seen.len();
                drop(seen);
                if step == 1 {
                    // Wait until TaintedA posted to #brief and Flock queued a DM, then emit
                    // a text-only step (`ran == false`) so agent_loop skips `take_brief()`
                    // and invokes `flock_briefing()` directly.
                    pinged_iso.wait();
                    // Give the bus a brief moment to enqueue Flock's DM before returning.
                    std::thread::sleep(Duration::from_millis(40));
                    return answer("Checking status...");
                }
                tool("yield", json!({ "result": "isolated done" }))
            }
            _ => {
                let tools_ran: Vec<String> = results(ctx).into_iter().map(|(t, _)| t).collect();
                if !tools_ran.iter().any(|t| t == "task") {
                    return tool(
                        "task",
                        json!({
                            "context": "Run both.",
                            "blocking": false,
                            "tasks": [
                                { "name": "TaintedA", "agent": "tainteda", "task": "Post to #brief." },
                                { "name": "IsolatedB", "agent": "isolatedb", "task": "Check status then yield." },
                            ]
                        }),
                    );
                }
                if !tools_ran.iter().any(|t| t == "message") {
                    posted_lead.wait();
                    return tool("message", json!({ "to": "@IsolatedB", "body": "parent status check" }));
                }
                if !tools_ran.iter().any(|t| t == "wait_agents") {
                    pinged_lead.wait();
                    return tool("wait_agents", json!({ "timeout_seconds": 15 }));
                }
                answer("Done.")
            }
        }
    };

    let flow = small_flow(
        "Wired brief firewall",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Flock", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "purpose": "Lead." },
            { "id": "tainted", "at": [0, 0], "kind": "agent", "role": "TaintedA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["web"] }, "purpose": "Posts to #brief." },
            { "id": "isolated", "at": [0, 0], "kind": "agent", "role": "IsolatedB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "purpose": "Isolated worker." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("tainted", "task")),
            wire("w4", "handsWorkTo", ("lead", "hands"), ("isolated", "task")),
            wire("w5", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Spawn TaintedA and IsolatedB.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let prompts = iso_prompts.lock().unwrap();
    assert!(prompts.len() >= 2, "IsolatedB should have run at least 2 steps (text-only + briefed yield): {prompts:#?}");
    assert!(prompts.iter().any(|p| p.contains("parent status check")), "IsolatedB must have received Flock's DM: {prompts:#?}");
    assert!(
        prompts.iter().all(|p| !p.contains("SECRET_BRIEF_LEAK_9911")),
        "TalkMode::Wired leaked TaintedA's #brief entry into IsolatedB: {prompts:#?}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Reproduces `chaos-flow-yield-jtd-bypass` end-to-end: bundled `runner` and
/// `reviewer` agents must reject malformed yields (`{}` and `{"issues": [12345]}`)
/// and accept valid schema-conforming payloads.
#[test]
fn bundled_runner_and_reviewer_enforce_output_schemas_end_to_end() {
    let runner_rejected = Arc::new(AtomicUsize::new(0));
    let reviewer_rejected = Arc::new(AtomicUsize::new(0));
    let rr = runner_rejected.clone();
    let vr = reviewer_rejected.clone();

    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let yield_errors = |ctx: &Context| -> Vec<String> {
            ctx.messages
                .iter()
                .filter_map(|m| match m {
                    Message::ToolResult(r) if r.tool_name == "yield" && r.is_error => Some(text_of(&r.content)),
                    _ => None,
                })
                .collect()
        };
        match me(ctx).as_str() {
            "CheckCode" => {
                let res = results(ctx);
                if res.is_empty() {
                    return tool("yield", json!({ "result": {} }));
                }
                if yield_errors(ctx).iter().any(|out| out.contains("result.summary: missing")) {
                    rr.fetch_add(1, Ordering::SeqCst);
                }
                tool("yield", json!({ "result": { "summary": "valid fallback", "files": [{ "path": "app.py", "note": "ok" }] } }))
            }
            "AuditCode" => {
                let res = results(ctx);
                if res.is_empty() {
                    return tool("yield", json!({ "result": { "issues": [12345] } }));
                }
                if yield_errors(ctx).iter().any(|out| out.contains("result.verdict: missing") && out.contains("result.issues[0]")) {
                    vr.fetch_add(1, Ordering::SeqCst);
                }
                tool("yield", json!({ "result": { "verdict": "approve", "summary": "ok", "issues": [] } }))
            }
            _ => {
                if results(ctx).is_empty() {
                    return tool(
                        "task",
                        json!({
                            "context": "Inspect and review.",
                            "blocking": true,
                            "tasks": [
                                { "name": "CheckCode", "agent": "runner", "task": "Inspect app.py." },
                                { "name": "AuditCode", "agent": "reviewer", "task": "Review app.py." },
                            ]
                        }),
                    );
                }
                answer("Done.")
            }
        }
    };

    let mut setup = Setup::new(FlowChoice::Builtin, script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Inspect and review the change.");
    h.until("Status::Done", |e| matches!(e, Event::Status(Status::Done)));
    assert_eq!(runner_rejected.load(Ordering::SeqCst), 1, "runner's empty {{}} yield must be rejected");
    assert_eq!(reviewer_rejected.load(Ordering::SeqCst), 1, "reviewer's malformed yield must be rejected");
}

#[test]
fn branch_judge_api_error_fails_closed_without_taking_yes_or_no() {
    let script = |_: &Context| -> (Vec<Content>, StopReason) { (Vec::new(), StopReason::Error) };
    let flow = small_flow(
        "Judge fail closed",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "b", "at": [0, 0], "kind": "branch", "condition": { "type": "judge", "question": "Is this safe?", "model": "fake/m1" } },
            { "id": "y", "at": [0, 0], "kind": "runCommand", "title": "Yes sink", "command": "echo YES_RAN" },
            { "id": "n", "at": [0, 0], "kind": "runCommand", "title": "No sink", "command": "echo NO_RAN" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("b", "check")),
            wire("w2", "runsNext", ("b", "yes"), ("y", "run")),
            wire("w3", "runsNext", ("b", "no"), ("n", "run")),
            wire("w4", "runsNext", ("y", "then"), ("r", "report")),
            wire("w5", "runsNext", ("n", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Check this.");
    let outcome = h.until_finished(1);
    assert!(matches!(outcome, RunOutcome::Failure(_)), "judge API failure must fail the run closed, got {outcome:?}");
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Failed(_), .. } if &**node == "b")),
        "Branch node must record Failed state on judge API error: {:#?}",
        h.flow()
    );
    assert!(h.bash.lock().unwrap().is_empty(), "neither yes nor no branch may execute when judge fails: {:?}", h.bash.lock().unwrap());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ask_me_first_wait_mins_no_answer_stop_stops_cleanly() {
    // Case 1: no `declined` wire -> stops the run cleanly instead of hanging in NeedsYou.
    let flow_stop = small_flow(
        "Ask timeout stop",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "a", "at": [0, 0], "kind": "askMeFirst", "question": "Proceed?", "waitMins": 0, "ifNoAnswer": "stop" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Deploy", "command": "echo DEPLOYED" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "ask")),
            wire("w2", "runsNext", ("a", "approved"), ("c", "run")),
            wire("w3", "runsNext", ("c", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow_stop)), no_model);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("go");
    let outcome = h.until_finished(1);
    assert_eq!(outcome, RunOutcome::Stopped, "AskMeFirst waitMins+Stop must stop the run cleanly: {:#?}", h.flow());
    assert!(h.bash.lock().unwrap().is_empty(), "approved command must not run on timeout stop");

    // Case 2: `declined` wire present -> takes `declined` cleanly on timeout.
    let flow_declined = small_flow(
        "Ask timeout declined",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "a", "at": [0, 0], "kind": "askMeFirst", "question": "Proceed?", "waitMins": 0, "ifNoAnswer": "stop" },
            { "id": "ok", "at": [0, 0], "kind": "runCommand", "title": "Approved", "command": "echo APPROVED" },
            { "id": "no", "at": [0, 0], "kind": "runCommand", "title": "Declined", "command": "echo DECLINED" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "ask")),
            wire("w2", "runsNext", ("a", "approved"), ("ok", "run")),
            wire("w3", "runsNext", ("a", "declined"), ("no", "run")),
            wire("w4", "runsNext", ("ok", "then"), ("r", "report")),
            wire("w5", "runsNext", ("no", "then"), ("r", "report")),
        ]),
    );
    let dir2 = flows_dir();
    let mut setup2 = Setup::new(FlowChoice::File(write_flow(&dir2, &flow_declined)), no_model);
    setup2.mcp = false;
    let mut h2 = Harness::start(setup2);
    h2.prompt("go");
    assert_eq!(h2.until_finished(1), RunOutcome::Success);
    let cmds: Vec<String> = h2.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(cmds, ["echo DECLINED"]);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(dir2);
}

#[test]
fn nested_loop_until_caps_cumulative_rounds_across_outer_reentries() {
    // Outer maxRounds=10 x Inner maxRounds=10 would naively run 100 times;
    // cumulative total cap bounds inner body executions to MAX_LOOP_TOTAL_ROUNDS (32).
    let flow = small_flow(
        "Nested loops",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "outer", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "NEVER_MATCHES" }, "maxRounds": 10 },
            { "id": "inner", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "NEVER_MATCHES" }, "maxRounds": 10 },
            { "id": "body", "at": [0, 0], "kind": "runCommand", "title": "Inner body", "command": "inner_step" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("outer", "start")),
            wire("w2", "runsNext", ("outer", "body"), ("inner", "start")),
            wire("w3", "runsNext", ("inner", "body"), ("body", "run")),
            wire("w4", "runsNext", ("body", "then"), ("inner", "again")),
            wire("w5", "results", ("body", "output"), ("inner", "value")),
            wire("w6", "runsNext", ("inner", "gaveUp"), ("outer", "again")),
            wire("w7", "runsNext", ("inner", "done"), ("outer", "again")),
            wire("w8", "runsNext", ("outer", "done"), ("r", "report")),
            wire("w9", "runsNext", ("outer", "gaveUp"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model);
    setup.mcp = false;
    setup.bash = Arc::new(|_, _| (true, "still_no".into()));
    let mut h = Harness::start(setup);
    h.prompt("go");
    assert_eq!(h.until_finished(1), RunOutcome::Success);
    let runs = h.bash.lock().unwrap().len();
    assert_eq!(
        runs,
        crate::flow::control::MAX_LOOP_TOTAL_ROUNDS as usize,
        "nested LoopUntil must cap total inner executions instead of running 10x10=100"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn unsafe_flow_is_blocked_by_default_and_runs_only_with_allow_unsafe_flow() {
    // 1. Legacy reverse-engineering fixture (V01 Web -> Slack) is rejected by default without allow_unsafe_flow.
    let mut setup = Setup::new(FlowChoice::File(fixture("reverse-engineering.dove-flow")), no_model);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.until("Loaded", |ev| matches!(ev, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Loaded { flow, .. } if &**flow == dove_flow::BUILTIN_ID)),
        "blocking V01 flow must fall back to builtin when allow_unsafe_flow is false: {:#?}",
        h.flow()
    );
    assert!(
        h.notices().iter().any(|n| n.contains("V01") && n.contains("TaintedSink") && n.contains("--allow-unsafe-flow")),
        "notice must explain V01 rejection and override flag: {:?}",
        h.notices()
    );

    // 2. V06 MutuallyExclusiveJoin flow is blocked by default.
    let deadlocked = small_flow(
        "Deadlocked",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "b", "at": [0, 0], "kind": "branch", "condition": { "type": "passed" } },
            { "id": "y", "at": [0, 0], "kind": "runCommand", "title": "Yes arm", "command": "echo y" },
            { "id": "n", "at": [0, 0], "kind": "runCommand", "title": "No arm", "command": "echo n" },
            { "id": "j", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Never", "command": "echo never" },
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("b", "check")),
            wire("w2", "runsNext", ("b", "yes"), ("y", "run")),
            wire("w3", "runsNext", ("b", "no"), ("n", "run")),
            wire("w4", "results", ("y", "output"), ("j", "a")),
            wire("w5", "results", ("n", "output"), ("j", "b")),
            wire("w6", "runsNext", ("j", "then"), ("c", "run")),
        ]),
    );
    let dir = flows_dir();
    let mut setup2 = Setup::new(FlowChoice::File(write_flow(&dir, &deadlocked)), no_model);
    setup2.mcp = false;
    let mut h2 = Harness::start(setup2);
    h2.until("Loaded", |ev| matches!(ev, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        h2.flow().iter().any(|ev| matches!(ev, FlowEvent::Loaded { flow, .. } if &**flow == dove_flow::BUILTIN_ID)),
        "blocking V06 flow must fall back to builtin: {:#?}",
        h2.flow()
    );
    assert!(
        h2.notices().iter().any(|n| n.contains("V06") && n.contains("MutuallyExclusiveJoin")),
        "notice must explain V06 rejection: {:?}",
        h2.notices()
    );
    let _ = std::fs::remove_dir_all(dir);
}

fn git_output(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git").args(args).current_dir(cwd).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn configure_git_identity(cwd: &Path) {
    git(cwd, &["config", "user.name", "Test"]);
    git(cwd, &["config", "user.email", "test@example.invalid"]);
}

/// Issue #883 (1): `TeamLead -> Coder(ownWorktree: true, merge: "patch") -> Commit`
/// must defer `Commit` until after `isolation.finish()` merges `feature.py` into the
/// main repository so `feature.py` survives and the commit lands on main repo `HEAD`.
#[test]
fn isolated_worker_defers_commit_until_post_merge_on_main_head() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            if results(ctx).is_empty() {
                return tool(
                    "task",
                    json!({
                        "context": "Delegate feature.py to coder.",
                        "blocking": true,
                        "tasks": [{ "name": "Coder1", "agent": "coder", "task": "Write feature.py." }]
                    }),
                );
            }
            return answer("Done.");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "feature.py", "content": "ANSWER = 42\n" }));
        }
        tool("yield", json!({ "result": "wrote feature.py" }))
    };
    let flow = small_flow(
        "Premerge commit",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Flock", "model": "anthropic/claude-opus-5-5", "purpose": "Lead." },
            {
                "id": "coder",
                "at": [0, 0],
                "kind": "agent",
                "role": "Coder",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Writes feature.py."
            },
            {
                "id": "commit",
                "at": [0, 0],
                "kind": "commit",
                "message": { "type": "template", "text": "feat: isolated coder change" },
                "push": false
            },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("coder", "task")),
            wire("w4", "runsNext", ("coder", "then"), ("commit", "run")),
            wire("w5", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    configure_git_identity(&project);
    h.prompt("Write feature.py and commit it.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(std::fs::read_to_string(project.join("feature.py")).unwrap().replace("\r\n", "\n"), "ANSWER = 42\n");
    let log = git_output(&project, &["log", "--stat", "-n", "2"]);
    assert!(log.contains("feat: isolated coder change"), "commit must land on main repo HEAD:\n{log}");
    assert!(log.contains("feature.py"), "feature.py must be in the main repo commit:\n{log}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #883 (1): Non-retry repo-level tool nodes (`RunCommand`, `RunTests`, `Build`)
/// wired after an isolated worker must run in the main repository root after merge,
/// not inside the ephemeral worktree.
#[test]
fn isolated_worker_defers_non_retry_tool_node_to_main_repo() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            if results(ctx).is_empty() {
                return tool(
                    "task",
                    json!({
                        "context": "Write feature.py.",
                        "blocking": true,
                        "tasks": [{ "name": "Coder1", "agent": "coder", "task": "Write feature.py." }]
                    }),
                );
            }
            return answer("Done.");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "feature.py", "content": "OK = True\n" }));
        }
        tool("yield", json!({ "result": "wrote feature.py" }))
    };
    let inspect_cmd = match crate::tools::bash::shell().kind {
        crate::tools::bash::ShellKind::Bash => "pwd > ran_in.txt && cat feature.py",
        crate::tools::bash::ShellKind::PowerShell => {
            "[IO.File]::WriteAllText((Join-Path (Get-Location) 'ran_in.txt'), (Get-Location).Path); Get-Content feature.py"
        }
    };
    let flow = small_flow(
        "Isolated into non-retry RunCommand",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Flock", "model": "anthropic/claude-opus-5-5", "purpose": "Lead." },
            {
                "id": "coder",
                "at": [0, 0],
                "kind": "agent",
                "role": "Coder",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Writes feature.py."
            },
            { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Inspect merged", "command": inspect_cmd },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("coder", "task")),
            wire("w4", "runsNext", ("coder", "then"), ("cmd", "run")),
            wire("w5", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    h.prompt("Write feature.py and inspect.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let ran_in = std::fs::read_to_string(project.join("ran_in.txt")).expect("RunCommand must run in main repo");
    assert!(!ran_in.contains("worktrees"), "RunCommand ran inside ephemeral worktree: {ran_in}");
    assert_eq!(std::fs::read_to_string(project.join("feature.py")).unwrap().replace("\r\n", "\n"), "OK = True\n");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #883 (2): When parallel isolated workers conflict on `shared.py`,
/// `WaitForAll` must halt and NEVER execute downstream `RunCommand` under BOTH
/// `merge: "patch"` and `merge: "markers"`.
#[test]
fn parallel_isolated_conflict_halts_wait_for_all_downstream_in_patch_and_markers_modes() {
    for merge_mode in ["patch", "markers"] {
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let barrier_s = barrier.clone();
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let name = me(ctx).to_ascii_lowercase();
            if results(ctx).is_empty() {
                let content = if name.starts_with("workera") { "VAL = 'from_A'\n" } else { "VAL = 'from_B'\n" };
                return tool("write", json!({ "path": "shared.py", "content": content, "overwrite": true }));
            }
            barrier_s.wait();
            tool("yield", json!({ "result": format!("wrote {name}") }))
        };
        let flow = small_flow(
            &format!("Conflict {merge_mode}"),
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
                {
                    "id": "wa",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "WorkerA",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": true, "merge": merge_mode },
                    "purpose": "Edits shared.py."
                },
                {
                    "id": "wb",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "WorkerB",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": true, "merge": merge_mode },
                    "purpose": "Edits shared.py."
                },
                { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
                {
                    "id": "cmd",
                    "at": [0, 0],
                    "kind": "runCommand",
                    "title": "Publish",
                    "command": "echo RAN_AFTER_CONFLICT > downstream_ran.txt"
                },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("par", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
                wire("w3", "handsWorkTo", ("par", "a"), ("wa", "task")),
                wire("w4", "handsWorkTo", ("par", "b"), ("wb", "task")),
                wire("w5", "results", ("wa", "result"), ("join", "a")),
                wire("w6", "results", ("wb", "result"), ("join", "b")),
                wire("w7", "runsNext", ("join", "then"), ("cmd", "run")),
                wire("w8", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.real_tools = Some(crate::tools::waiting::testing::FAST);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        let project = h.dir.join("project");
        std::fs::write(project.join("shared.py"), "VAL = 'base'\n").unwrap();
        git(&project, &["add", "shared.py"]);
        git(&project, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "add shared.py"]);

        h.prompt("Edit shared.py in parallel.");
        let outcome = h.until_finished(1);
        assert!(
            matches!(&outcome, RunOutcome::Failure(reason) if reason.contains("conflict")),
            "mode={merge_mode}: expected conflict failure, got {outcome:?}; flow={:#?}",
            h.flow()
        );
        assert!(
            !project.join("downstream_ran.txt").exists(),
            "mode={merge_mode}: downstream RunCommand must NEVER run after Merged::Conflict!"
        );
        assert!(
            h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Failed(msg), .. } if &**node == "join" && msg.contains("conflict"))),
            "mode={merge_mode}: WaitForAll must report Failed with conflict reason: {:#?}",
            h.flow()
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #883 (2): Direct `RunsNext` parallel joins halt on `Merged::Conflict`
/// even when the conflicting worker finishes BEFORE the clean worker, and
/// `merge: "review"` (`Merged::Held`) halts downstream `Commit`/`RunCommand`.
#[test]
fn conflict_and_held_merge_halt_direct_join_and_downstream_commit() {
    // Part A: Direct RunsNext join where WorkerA hits conflict FIRST (main moved)
    // and WorkerB merges cleanly SECOND -> RunCommand must still NOT execute.
    {
        let project_ref: Arc<Mutex<Option<PathBuf>>> = Arc::default();
        let project_s = project_ref.clone();
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let name = me(ctx).to_ascii_lowercase();
            if name.starts_with("workera") {
                if results(ctx).is_empty() {
                    // Mutate main repo after worktree creation so WorkerA hits conflict immediately.
                    if let Some(proj) = project_s.lock().unwrap().as_ref() {
                        std::fs::write(proj.join("shared.py"), "VAL = 'main_moved'\n").unwrap();
                    }
                    return tool("write", json!({ "path": "shared.py", "content": "VAL = 'worker_a'\n", "overwrite": true }));
                }
                return tool("yield", json!({ "result": "A done" }));
            }
            if results(ctx).is_empty() {
                std::thread::sleep(Duration::from_millis(120));
                return tool("write", json!({ "path": "clean_b.py", "content": "B = 1\n" }));
            }
            tool("yield", json!({ "result": "B done" }))
        };
        let flow = small_flow(
            "Direct join conflict first",
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
                {
                    "id": "wa",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "WorkerA",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": true, "merge": "patch" },
                    "purpose": "Edits shared.py."
                },
                {
                    "id": "wb",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "WorkerB",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": true, "merge": "patch" },
                    "purpose": "Writes clean_b.py."
                },
                { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Deploy", "command": "echo BAD > direct_join_ran.txt" },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("par", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
                wire("w3", "handsWorkTo", ("par", "a"), ("wa", "task")),
                wire("w4", "handsWorkTo", ("par", "b"), ("wb", "task")),
                wire("w5", "runsNext", ("wa", "then"), ("cmd", "run")),
                wire("w6", "runsNext", ("wb", "then"), ("cmd", "run")),
                wire("w7", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.real_tools = Some(crate::tools::waiting::testing::FAST);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        let project = h.dir.join("project");
        std::fs::write(project.join("shared.py"), "VAL = 'base'\n").unwrap();
        git(&project, &["add", "shared.py"]);
        git(&project, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "add shared.py"]);
        *project_ref.lock().unwrap() = Some(project.clone());

        h.prompt("Run parallel direct join.");
        let outcome = h.until_finished(1);
        assert!(matches!(&outcome, RunOutcome::Failure(msg) if msg.contains("conflict")), "{outcome:?}");
        assert!(!project.join("direct_join_ran.txt").exists(), "direct join RunCommand must halt when first arm conflicted");
        let _ = std::fs::remove_dir_all(dir);
    }

    // Part B: `merge: "review"` (`Merged::Held`) wired to `Commit` halts `Commit`.
    {
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            if !has_tool(ctx, "yield") {
                if results(ctx).is_empty() {
                    return tool(
                        "task",
                        json!({
                            "context": "Write held.py.",
                            "blocking": true,
                            "tasks": [{ "name": "Coder1", "agent": "coder", "task": "Write held.py." }]
                        }),
                    );
                }
                return answer("Done.");
            }
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "held.py", "content": "HELD = 1\n" }));
            }
            tool("yield", json!({ "result": "wrote held.py" }))
        };
        let flow = small_flow(
            "Held review halts commit",
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Flock", "model": "anthropic/claude-opus-5-5", "purpose": "Lead." },
                {
                    "id": "coder",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "Coder",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": true, "merge": "review" },
                    "purpose": "Writes held.py."
                },
                {
                    "id": "commit",
                    "at": [0, 0],
                    "kind": "commit",
                    "message": { "type": "template", "text": "feat: should not commit held work" },
                    "push": false
                },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
                wire("w3", "handsWorkTo", ("lead", "hands"), ("coder", "task")),
                wire("w4", "runsNext", ("coder", "then"), ("commit", "run")),
                wire("w5", "runsNext", ("lead", "then"), ("r", "report")),
            ]),
        );
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        // V07 blocks `merge: "review" -> Commit` statically; opt in so this test exercises the runtime `Merged::Held` guard.
        setup.allow_unsafe_flow = true;
        setup.real_tools = Some(crate::tools::waiting::testing::FAST);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        let project = h.dir.join("project");
        configure_git_identity(&project);

        h.prompt("Write held.py.");
        let outcome = h.until_finished(1);
        assert!(matches!(&outcome, RunOutcome::Failure(msg) if msg.contains("held for review")), "{outcome:?}");
        let log = git_output(&project, &["log", "--oneline"]);
        assert!(!log.contains("should not commit held work"), "Commit must not run after Merged::Held:\n{log}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #883 (3): `Commit` must stage ONLY paths created, modified, or deleted
/// by the flow run — never sweeping pre-existing untracked files, pre-existing
/// dirty edits, or pre-existing staged changes, while cleanly handling spaces
/// and deletions.
#[test]
fn commit_stages_only_flow_changes_ignoring_preexisting_untracked_and_dirty_files() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let step = results(ctx).len();
        match step {
            0 => tool("write", json!({ "path": "feature.py", "content": "OK = 1\n" })),
            1 => tool("write", json!({ "path": "dir with spaces/my note [1].txt", "content": "spaced\n" })),
            2 => tool("write", json!({ "path": "README.md", "content": "updated by flow\n", "overwrite": true })),
            3 => tool("bash", json!({ "command": "rm obsolete.txt" })),
            _ => {
                if has_tool(ctx, "yield") {
                    tool("yield", json!({ "result": "updated repo" }))
                } else {
                    answer("Updated repo.")
                }
            }
        }
    };
    let flow = small_flow(
        "Commit dirty tree",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            {
                "id": "coder",
                "at": [0, 0],
                "kind": "agent",
                "role": "Coder",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles", "terminal"] },
                "limits": { "ownWorktree": false },
                "purpose": "Edits files."
            },
            {
                "id": "commit",
                "at": [0, 0],
                "kind": "commit",
                "message": { "type": "template", "text": "feat: add feature" },
                "push": false
            },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("coder", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("coder", "task")),
            wire("w3", "runsNext", ("coder", "then"), ("commit", "run")),
            wire("w4", "runsNext", ("commit", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    configure_git_identity(&project);
    // Commit tracked baseline files, then create pre-existing untracked, dirty, and staged files.
    std::fs::write(project.join("pre_dirty.txt"), "orig\n").unwrap();
    std::fs::write(project.join("pre_staged.txt"), "orig\n").unwrap();
    std::fs::write(project.join("obsolete.txt"), "remove me\n").unwrap();
    git(&project, &["add", "pre_dirty.txt", "pre_staged.txt", "obsolete.txt"]);
    git(&project, &["commit", "-q", "-m", "baseline files"]);

    std::fs::write(project.join("untracked_secret.txt"), "DO_NOT_COMMIT_SECRET\n").unwrap();
    std::fs::write(project.join("pre_dirty.txt"), "user local edit\n").unwrap();
    std::fs::write(project.join("pre_staged.txt"), "user staged edit\n").unwrap();
    git(&project, &["add", "pre_staged.txt"]);

    h.prompt("Write feature.py and commit.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let log = git_output(&project, &["log", "--stat", "-n", "1"]);
    assert!(log.contains("feat: add feature"), "expected flow commit:\n{log}");
    assert!(log.contains("feature.py"), "feature.py missing:\n{log}");
    assert!(log.contains("dir with spaces/my note [1].txt"), "spaced filename missing:\n{log}");
    assert!(log.contains("README.md"), "modified tracked file missing:\n{log}");
    assert!(log.contains("obsolete.txt"), "deleted tracked file missing:\n{log}");
    assert!(!log.contains("untracked_secret.txt"), "Commit swept pre-existing untracked_secret.txt!\n{log}");
    assert!(!log.contains("pre_dirty.txt"), "Commit swept pre-existing dirty edit!\n{log}");
    assert!(!log.contains("pre_staged.txt"), "Commit swept pre-existing staged edit!\n{log}");

    let status = git_output(&project, &["status", "--short"]);
    assert!(status.contains("?? untracked_secret.txt"), "untracked_secret.txt should stay untracked:\n{status}");
    assert!(status.contains("M pre_dirty.txt"), "pre_dirty.txt should stay modified:\n{status}");
    assert!(status.contains("M  pre_staged.txt"), "pre_staged.txt should stay staged:\n{status}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #883 (4): `LoopUntil` must reset `worker_patches` each round so stale
/// patches from round 1 do not bleed into round 2, and `p-ddmin` must localize
/// a worker whose fault is deleting a required file (`ch.theirs == None`).
#[test]
fn loop_until_resets_worker_patches_each_round_and_localizes_deletions() {
    let round_a = Arc::new(AtomicUsize::new(0));
    let round_b = Arc::new(AtomicUsize::new(0));
    let round_a_s = round_a.clone();
    let round_b_s = round_b.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                let r = round_a_s.fetch_add(1, Ordering::SeqCst) + 1;
                return tool("write", json!({ "path": format!("clean_a_{r}.txt"), "content": format!("ok {r}\n") }));
            }
            return tool("yield", json!({ "result": "A done" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                let r = round_b_s.fetch_add(1, Ordering::SeqCst) + 1;
                if r == 1 {
                    return tool("write", json!({ "path": "bad_flag.txt", "content": "FAIL_R1\n" }));
                }
                // Round 2: delete required.txt (ch.theirs == None).
                return tool("bash", json!({ "command": "rm required.txt" }));
            }
            return tool("yield", json!({ "result": "B done" }));
        }
        panic!("unexpected agent {name}");
    };
    let (test_cmd, cleanup_cmd) = match crate::tools::bash::shell().kind {
        crate::tools::bash::ShellKind::Bash => {
            ("test ! -f bad_flag.txt && test -f required.txt", "printf '%s\\n===ROUND===\\n' {input} >> diags.txt && rm -f bad_flag.txt")
        }
        crate::tools::bash::ShellKind::PowerShell => (
            "if (Test-Path bad_flag.txt) { exit 1 } elseif (Test-Path required.txt) { exit 0 } else { exit 1 }",
            "Add-Content -Path diags.txt -Value ({input} + \"`n===ROUND===\"); if (Test-Path bad_flag.txt) { Remove-Item -Force bad_flag.txt }",
        ),
    };
    let flow = small_flow(
        "LoopUntil p-ddmin reset and deletion",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lp", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "passed" }, "maxRounds": 2 },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            {
                "id": "wa",
                "at": [0, 0],
                "kind": "agent",
                "role": "WorkerA",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Edits clean_a."
            },
            {
                "id": "wb",
                "at": [0, 0],
                "kind": "agent",
                "role": "WorkerB",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles", "terminal"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Edits or deletes files."
            },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "tst", "at": [0, 0], "kind": "runTests", "title": "Check files", "command": test_cmd },
            { "id": "clean", "at": [0, 0], "kind": "runCommand", "title": "Record and reset", "command": cleanup_cmd },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lp", "start")),
            wire("w2", "runsNext", ("lp", "body"), ("par", "start")),
            wire("w3", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w4", "handsWorkTo", ("par", "a"), ("wa", "task")),
            wire("w5", "handsWorkTo", ("par", "b"), ("wb", "task")),
            wire("w6", "results", ("wa", "result"), ("join", "a")),
            wire("w7", "results", ("wb", "result"), ("join", "b")),
            wire("w8", "runsNext", ("join", "then"), ("tst", "check")),
            wire("w9", "runsNext", ("tst", "then"), ("clean", "run")),
            wire("w9o", "results", ("tst", "output"), ("clean", "input")),
            wire("w9p", "results", ("tst", "passed"), ("lp", "value")),
            wire("w9n", "runsNext", ("clean", "then"), ("lp", "again")),
            wire("w10", "runsNext", ("lp", "gaveUp"), ("r", "report")),
            wire("w11", "runsNext", ("lp", "done"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    std::fs::write(project.join("required.txt"), "keep\n").unwrap();
    git(&project, &["add", "required.txt"]);
    git(&project, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "add required.txt"]);

    h.prompt("Run loop.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let diags = std::fs::read_to_string(project.join("diags.txt")).expect("diags.txt written");
    let rounds: Vec<&str> = diags.split("===ROUND===").map(str::trim).filter(|s| !s.is_empty()).collect();
    assert_eq!(rounds.len(), 2, "expected 2 rounds of diagnostics:\n{diags}");
    assert!(
        rounds[0].contains("[P-DDMIN FAULT LOCALIZATION") && rounds[0].contains("1 of 2 workers") && rounds[0].contains("Workerb1"),
        "round 1 should isolate Workerb1 among 2 workers:\n{}",
        rounds[0]
    );
    assert!(
        rounds[1].contains("[P-DDMIN FAULT LOCALIZATION")
            && rounds[1].contains("1 of 2 workers")
            && rounds[1].contains("Workerb1-2")
            && !rounds[1].contains("Workerb1\n")
            && !rounds[1].contains("Workerb1,"),
        "round 2 must reset stale round-1 patches (2 workers, not 4) and isolate deleting Workerb1-2:\n{}",
        rounds[1]
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn flow_agent_owns_globs_enforced_end_to_end_across_write_edit_and_bash() {
    let seen_violations = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_clone = seen_violations.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let res = results(ctx);
        for (_, text) in &res {
            if text.contains("Ownership boundary violation:") {
                seen_clone.lock().unwrap().push(text.clone());
            }
        }
        match res.len() {
            0 => tool("write", json!({ "path": "src/billing/forbidden.rs", "content": "nope\n" })),
            1 => tool("edit", json!({ "kind": "replace", "path": "src/billing/keep.rs", "edits": [{ "old": "keep", "new": "hacked" }] })),
            2 => tool("bash", json!({ "command": "echo hacked > src/billing/keep.rs" })),
            3 => tool("write", json!({ "path": "src/auth/allowed.rs", "content": "pub fn auth_ok() {}\n" })),
            _ => {
                // Parallel child uses `yield`; entry agent finishes with plain text.
                let is_child = ctx.tools.iter().any(|t| t.name == "yield");
                if is_child { tool("yield", json!({ "result": "DONE" })) } else { answer("DONE") }
            }
        }
    };
    let flow = small_flow(
        "Owned Auth Worker",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            {
                "id": "a",
                "at": [0, 0],
                "kind": "agent",
                "role": "AuthWorker",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles", "terminal"] },
                "limits": { "owns": ["src/auth/**"] },
                "purpose": "Edits auth files only."
            },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("a", "start")),
            wire("w1t", "handsWorkTo", ("p", "task"), ("a", "task")),
            wire("w2", "runsNext", ("a", "then"), ("r", "report")),
            wire("w3", "results", ("a", "result"), ("r", "results")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    std::fs::create_dir_all(project.join("src/billing")).unwrap();
    std::fs::write(project.join("src/billing/keep.rs"), "keep\n").unwrap();

    h.prompt("Update auth.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Out-of-scope write, edit, and bash were all blocked before touching disk!
    assert!(!project.join("src/billing/forbidden.rs").exists(), "out-of-scope write must be blocked");
    assert_eq!(std::fs::read_to_string(project.join("src/billing/keep.rs")).unwrap(), "keep\n", "out-of-scope edit/bash must be blocked");
    // In-scope write succeeded cleanly!
    assert_eq!(std::fs::read_to_string(project.join("src/auth/allowed.rs")).unwrap(), "pub fn auth_ok() {}\n");
    assert!(
        seen_violations.lock().unwrap().len() >= 3,
        "expected >=3 ownership violation tool results, got {:?}",
        *seen_violations.lock().unwrap()
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn parallel_shared_worktree_disjoint_owns_runs_and_enforces_subagent_boundaries_e2e() {
    let auth_blocked = Arc::new(AtomicUsize::new(0));
    let billing_blocked = Arc::new(AtomicUsize::new(0));
    let (ab, bb) = (auth_blocked.clone(), billing_blocked.clone());
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        let res = results(ctx);
        if name.starts_with("auth") {
            let blocked = res.iter().filter(|(_, t)| t.contains("Ownership boundary violation:")).count();
            ab.store(blocked, Ordering::SeqCst);
            match res.len() {
                0 => tool("write", json!({ "path": "src/billing/sneak.rs", "content": "bad\n" })),
                1 => tool("write", json!({ "path": "src/auth/mod.rs", "content": "pub mod auth;\n" })),
                _ => tool("yield", json!({ "result": "AUTH_OK" })),
            }
        } else if name.starts_with("billing") {
            let blocked = res.iter().filter(|(_, t)| t.contains("Ownership boundary violation:")).count();
            bb.store(blocked, Ordering::SeqCst);
            match res.len() {
                0 => tool("bash", json!({ "command": "echo bad > src/auth/sneak.rs" })),
                1 => tool("write", json!({ "path": "src/billing/mod.rs", "content": "pub mod billing;\n" })),
                _ => tool("yield", json!({ "result": "BILLING_OK" })),
            }
        } else {
            panic!("unexpected agent in disjoint parallel test: {name}");
        }
    };
    let flow = small_flow(
        "Disjoint Parallel Shared Worktree",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            {
                "id": "a",
                "at": [0, 0],
                "kind": "agent",
                "role": "Auth",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles", "terminal"] },
                "limits": { "ownWorktree": false, "owns": ["src/auth/**"] },
                "purpose": "Auth subsystem."
            },
            {
                "id": "b",
                "at": [0, 0],
                "kind": "agent",
                "role": "Billing",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles", "terminal"] },
                "limits": { "ownWorktree": false, "owns": ["src/billing/**"] },
                "purpose": "Billing subsystem."
            },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w1b", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w2", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w3", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w4", "results", ("a", "result"), ("join", "a")),
            wire("w5", "results", ("b", "result"), ("join", "b")),
            wire("w6", "runsNext", ("join", "then"), ("r", "report")),
            wire("w7", "results", ("join", "all"), ("r", "results")),
        ]),
    );
    // Statically V03-safe AND V09-safe (provably disjoint shared worktree)!
    let proof = dove_flow::verify::verify_flow(&flow, dove_flow::verify::VerifyPolicy::default());
    assert!(proof.is_safe(), "disjoint shared-worktree parallel flow must verify safe: {:?}", proof.violations);

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    h.prompt("Build auth and billing in parallel.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert!(!project.join("src/billing/sneak.rs").exists());
    assert!(!project.join("src/auth/sneak.rs").exists());
    assert_eq!(std::fs::read_to_string(project.join("src/auth/mod.rs")).unwrap(), "pub mod auth;\n");
    assert_eq!(std::fs::read_to_string(project.join("src/billing/mod.rs")).unwrap(), "pub mod billing;\n");
    assert!(auth_blocked.load(Ordering::SeqCst) >= 1, "Auth subagent must have seen ownership refusal");
    assert!(billing_blocked.load(Ordering::SeqCst) >= 1, "Billing subagent must have seen ownership refusal");
    let _ = std::fs::remove_dir_all(dir);
}

/// 4 parallel lanes feeding `WaitForAll` with shuffled/reversed completion
/// delays (and shuffled wire declaration order in FlowIR) must always produce
/// byte-for-bit identical joined payloads for downstream agents and Branch checks.
#[test]
fn wait_for_all_join_assembly_is_byte_identical_under_shuffled_completion_orders() {
    let schedules: [[u64; 4]; 4] = [
        [120, 80, 40, 0], // strictly reversed
        [0, 120, 40, 80], // shuffled 1
        [80, 0, 120, 40], // shuffled 2
        [0, 40, 80, 120], // forward
    ];

    // Wires into `WaitForAll` are intentionally declared out of order (d, b, a, c)
    // to verify canonical port order (`a`, `b`, `c`, `d`) governs assembly.
    let flow = small_flow(
        "Deterministic WaitForAll join",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 4 },
            { "id": "l0", "at": [0, 0], "kind": "agent", "role": "LaneZero", "model": "anthropic/claude-opus-5-5", "purpose": "Lane 0." },
            { "id": "l1", "at": [0, 0], "kind": "agent", "role": "LaneOne", "model": "anthropic/claude-opus-5-5", "purpose": "Lane 1." },
            { "id": "l2", "at": [0, 0], "kind": "agent", "role": "LaneTwo", "model": "anthropic/claude-opus-5-5", "purpose": "Lane 2." },
            { "id": "l3", "at": [0, 0], "kind": "agent", "role": "LaneThree", "model": "anthropic/claude-opus-5-5", "purpose": "Lane 3." },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 4 },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "field", "path": "0.lane", "equals": 0 } },
            { "id": "synth", "at": [0, 0], "kind": "agent", "role": "Synthesizer", "model": "anthropic/claude-opus-5-5", "purpose": "Combines all lanes." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("l0", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("l1", "task")),
            wire("w5", "handsWorkTo", ("par", "c"), ("l2", "task")),
            wire("w6", "handsWorkTo", ("par", "d"), ("l3", "task")),
            // Deliberately out-of-order wire declarations into WaitForAll: d, b, a, c.
            wire("w7d", "results", ("l3", "result"), ("join", "d")),
            wire("w7b", "results", ("l1", "result"), ("join", "b")),
            wire("w7a", "results", ("l0", "result"), ("join", "a")),
            wire("w7c", "results", ("l2", "result"), ("join", "c")),
            wire("w8", "runsNext", ("join", "then"), ("chk", "check")),
            wire("w9", "results", ("join", "all"), ("chk", "value")),
            wire("w10", "runsNext", ("chk", "yes"), ("synth", "start")),
            wire("w11", "results", ("join", "all"), ("synth", "inputs")),
            wire("w12", "runsNext", ("synth", "then"), ("r", "report")),
            wire("w13", "results", ("synth", "result"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let mut synth_prompts = Vec::new();
    for delays in schedules {
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_s = captured.clone();
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let name = me(ctx).to_ascii_lowercase();
            if name.starts_with("lanezero") {
                std::thread::sleep(Duration::from_millis(delays[0]));
                return tool("yield", json!({ "result": { "lane": 0, "tag": "ALPHA" } }));
            }
            if name.starts_with("laneone") {
                std::thread::sleep(Duration::from_millis(delays[1]));
                return tool("yield", json!({ "result": { "lane": 1, "tag": "BETA" } }));
            }
            if name.starts_with("lanetwo") {
                std::thread::sleep(Duration::from_millis(delays[2]));
                return tool("yield", json!({ "result": { "lane": 2, "tag": "GAMMA" } }));
            }
            if name.starts_with("lanethree") {
                std::thread::sleep(Duration::from_millis(delays[3]));
                return tool("yield", json!({ "result": { "lane": 3, "tag": "DELTA" } }));
            }
            if name.starts_with("synthesizer") {
                let prompt = user_texts(ctx).first().cloned().unwrap_or_default();
                *captured_s.lock().unwrap() = prompt;
                return tool("yield", json!({ "result": "SYNTH_OK" }));
            }
            panic!("unexpected agent: {name}");
        };
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        h.prompt("Combine all 4 lanes.");
        assert_eq!(h.until_finished(1), RunOutcome::Success, "delays={delays:?}: {:#?}", h.flow());
        let prompt = captured.lock().unwrap().clone();
        assert!(!prompt.is_empty(), "Synthesizer must have run (delays={delays:?})");
        // Verify canonical order in joined text.
        let p0 = prompt.find("## LaneZero").expect("LaneZero heading");
        let p1 = prompt.find("## LaneOne").expect("LaneOne heading");
        let p2 = prompt.find("## LaneTwo").expect("LaneTwo heading");
        let p3 = prompt.find("## LaneThree").expect("LaneThree heading");
        assert!(p0 < p1 && p1 < p2 && p2 < p3, "lanes must be in canonical order (delays={delays:?}):\n{prompt}");
        synth_prompts.push(prompt);
        let _ = std::fs::remove_dir_all(dir);
    }

    // Every single completion schedule must yield byte-for-bit identical joined input.
    for (idx, prompt) in synth_prompts.iter().enumerate().skip(1) {
        assert_eq!(prompt, &synth_prompts[0], "schedule {idx} produced different joined payload than schedule 0");
    }
}

/// Isolated `Parallel(ownWorktree: true)` lanes feeding `WaitForAll` merge
/// strictly in canonical lane order `0 -> 1` even when lane 1 finishes 150ms
/// BEFORE lane 0, deterministically attributing the conflict to lane 1 and
/// routing the structured conflict JSON to `WaitForAll.conflict` while skipping
/// the happy-path `Commit` on `WaitForAll.then`.
#[test]
fn parallel_isolated_merges_and_conflict_port_routing_are_deterministic() {
    let flow = small_flow(
        "Deterministic conflict port",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "commit", "at": [0, 0], "kind": "commit", "message": { "type": "template", "text": "merged" }, "push": false },
            { "id": "resolver", "at": [0, 0], "kind": "agent", "role": "Resolver", "model": "anthropic/claude-opus-5-5", "purpose": "Resolves merge conflicts." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w5", "results", ("a", "result"), ("join", "a")),
            wire("w6", "results", ("b", "result"), ("join", "b")),
            wire("w7", "runsNext", ("join", "then"), ("commit", "run")),
            wire("w8", "runsNext", ("commit", "then"), ("r", "report")),
            wire("w9", "runsNext", ("join", "conflict"), ("resolver", "start")),
            wire("w10", "results", ("join", "all"), ("resolver", "inputs")),
            wire("w11", "runsNext", ("resolver", "then"), ("r", "report")),
            wire("w12", "results", ("resolver", "result"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    // Trial 0: lane 1 finishes 150ms BEFORE lane 0.
    // Trial 1: lane 0 finishes 150ms BEFORE lane 1.
    let mut normalized_jsons: Vec<Json> = Vec::new();
    for [delay_a, delay_b] in [[150u64, 0], [0, 150]] {
        let resolver_prompt = Arc::new(Mutex::new(String::new()));
        let resolver_prompt_s = resolver_prompt.clone();
        let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let name = me(ctx).to_ascii_lowercase();
            if name.starts_with("workera") {
                if results(ctx).is_empty() {
                    if delay_a > 0 {
                        std::thread::sleep(Duration::from_millis(delay_a));
                    }
                    return tool("write", json!({ "path": "README.md", "content": "LANE_A_EDIT\n", "overwrite": true }));
                }
                return tool("yield", json!({ "result": "WROTE_LANE_A" }));
            }
            if name.starts_with("workerb") {
                if results(ctx).is_empty() {
                    if delay_b > 0 {
                        std::thread::sleep(Duration::from_millis(delay_b));
                    }
                    return tool("write", json!({ "path": "README.md", "content": "LANE_B_EDIT\n", "overwrite": true }));
                }
                return tool("yield", json!({ "result": "WROTE_LANE_B" }));
            }
            if name.starts_with("resolver") {
                *resolver_prompt_s.lock().unwrap() = user_texts(ctx).first().cloned().unwrap_or_default();
                return tool("yield", json!({ "result": "RESOLVED_CONFLICT" }));
            }
            panic!("unexpected agent: {name}");
        };
        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.real_tools = Some(crate::tools::waiting::testing::FAST);
        setup.mcp = false;
        let mut h = Harness::start(setup);
        h.prompt("Edit README in parallel.");
        assert_eq!(h.until_finished(1), RunOutcome::Success, "delays=[{delay_a},{delay_b}]: {:#?}", h.flow());

        // Lane 0 (WorkerA) ALWAYS lands cleanly in README.md regardless of completion timing.
        let readme = std::fs::read_to_string(h.dir.join("project/README.md")).unwrap().replace("\r\n", "\n");
        assert_eq!(readme, "LANE_A_EDIT\n", "lane 0 must always win cleanly (delays=[{delay_a},{delay_b}])");

        // Happy-path Commit on `WaitForAll.then` MUST NOT have run.
        let commit_skipped = skipped(&h, "commit").expect("Commit must be skipped on conflict");
        assert!(commit_skipped.contains("took another path"), "commit_skipped={commit_skipped}");

        // Resolver MUST have run with the canonical structured conflict payload.
        let prompt = resolver_prompt.lock().unwrap().clone();
        assert!(prompt.contains("# Merge conflict"), "resolver missed conflict header: {prompt}");
        let json_start = prompt.find("```json\n").expect("json fence start") + "```json\n".len();
        let json_end = prompt[json_start..].find("\n```").expect("json fence end") + json_start;
        let mut parsed: Json = serde_json::from_str(&prompt[json_start..json_end]).expect("valid conflict json");
        assert_eq!(parsed["status"], "conflict");
        assert_eq!(parsed["conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["conflicts"][0]["lane"], 1);
        assert_eq!(parsed["conflicts"][0]["port"], "b");
        assert_eq!(parsed["conflicts"][0]["files"], json!(["README.md"]));
        assert_eq!(parsed["conflicts"][0]["markers"], false);
        assert!(parsed["conflicts"][0]["patch"].as_str().unwrap().ends_with(".patch"));
        assert_eq!(parsed["merged"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["merged"][0]["lane"], 0);
        assert_eq!(parsed["merged"][0]["port"], "a");
        assert_eq!(parsed["merged"][0]["files"], json!(["README.md"]));

        // Normalize temp-dir prefixes in `patch` / `copy` to assert identical conflict payloads across timings.
        if let Some(obj) = parsed["conflicts"][0].as_object_mut() {
            obj.insert("patch".into(), json!("<patch>"));
            obj.insert("copy".into(), json!("<copy>"));
        }
        normalized_jsons.push(parsed);
        let _ = std::fs::remove_dir_all(dir);
    }
    assert_eq!(normalized_jsons[0], normalized_jsons[1], "conflict payloads must be identical across swapped completion delays");
}

/// When `WaitForAll` has no `conflict` port wired but feeds a downstream
/// `Branch(Condition::Passed)`, merge conflicts set `ok = false` so `Branch.no`
/// deterministically routes to a conflict resolver while `Branch.yes` is skipped.
#[test]
fn wait_for_all_conflict_routes_through_branch_condition_passed_no_port() {
    let resolver_prompt = Arc::new(Mutex::new(String::new()));
    let resolver_prompt_s = resolver_prompt.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                std::thread::sleep(Duration::from_millis(120));
                return tool("write", json!({ "path": "README.md", "content": "LANE_0\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "A_DONE" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "README.md", "content": "LANE_1\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "B_DONE" }));
        }
        if name.starts_with("resolver") {
            *resolver_prompt_s.lock().unwrap() = user_texts(ctx).first().cloned().unwrap_or_default();
            return tool("yield", json!({ "result": "BRANCH_RESOLVED" }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "Conflict via Branch Passed",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "passed" } },
            { "id": "unsafe_cmd", "at": [0, 0], "kind": "runCommand", "title": "Publish", "command": "echo SHOULD_NOT_RUN > published.txt" },
            { "id": "resolver", "at": [0, 0], "kind": "agent", "role": "Resolver", "model": "anthropic/claude-opus-5-5", "purpose": "Resolves conflicts." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w5", "results", ("a", "result"), ("join", "a")),
            wire("w6", "results", ("b", "result"), ("join", "b")),
            wire("w7", "runsNext", ("join", "then"), ("chk", "check")),
            wire("w8", "results", ("join", "all"), ("chk", "value")),
            wire("w9", "runsNext", ("chk", "yes"), ("unsafe_cmd", "run")),
            wire("w10", "runsNext", ("unsafe_cmd", "then"), ("r", "report")),
            wire("w11", "runsNext", ("chk", "no"), ("resolver", "start")),
            wire("w12", "results", ("join", "all"), ("resolver", "inputs")),
            wire("w13", "runsNext", ("resolver", "then"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Merge or resolve.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Unsafe publish node on `Branch.yes` must be skipped and never run.
    assert!(!h.dir.join("project/published.txt").exists(), "unsafe node on yes branch must not run");
    assert!(skipped(&h, "unsafe_cmd").is_some(), "unsafe_cmd should be skipped");

    // Resolver on `Branch.no` ran and received the canonical structured conflict payload.
    let prompt = resolver_prompt.lock().unwrap().clone();
    assert!(prompt.contains("# Merge conflict") && prompt.contains("\"status\": \"conflict\""), "prompt={prompt}");
    assert!(prompt.contains("\"lane\": 1") && prompt.contains("README.md"), "prompt={prompt}");
    assert_eq!(std::fs::read_to_string(h.dir.join("project/README.md")).unwrap().replace("\r\n", "\n"), "LANE_0\n");
    let _ = std::fs::remove_dir_all(dir);
}

/// When a `WaitForAll` join hits an isolated merge conflict with NO conflict
/// handler (`conflict` port or `Branch(Condition::Passed)`), unsafe downstream
/// mutating/publish nodes (`Commit` / `RunCommand`) are cleanly halted instead
/// of executing on conflicted state.
#[test]
fn wait_for_all_unhandled_conflict_halts_unsafe_downstream_nodes() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                std::thread::sleep(Duration::from_millis(100));
                return tool("write", json!({ "path": "README.md", "content": "FIRST\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "FIRST_DONE" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "README.md", "content": "SECOND\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "SECOND_DONE" }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "Unhandled conflict halts",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "pub", "at": [0, 0], "kind": "runCommand", "title": "Publish", "command": "echo BAD > published.txt" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w5", "results", ("a", "result"), ("join", "a")),
            wire("w6", "results", ("b", "result"), ("join", "b")),
            wire("w7", "runsNext", ("join", "then"), ("pub", "run")),
            wire("w8", "runsNext", ("pub", "then"), ("r", "report")),
            wire("w9", "results", ("join", "all"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Edit README without conflict handler.");
    let outcome = h.until_finished(1);
    assert!(
        matches!(&outcome, RunOutcome::Failure(reason) if reason.contains("Merge conflict") && reason.contains("lane 1") && reason.contains("README.md")),
        "expected deterministic failure outcome, got {outcome:?}; events: {:#?}",
        h.flow()
    );
    assert!(!h.dir.join("project/published.txt").exists(), "unsafe downstream node must be halted on unhandled conflict");
    let pub_skipped = skipped(&h, "pub").expect("Publish node should be skipped");
    assert!(pub_skipped.contains("Wait for all failed"), "pub_skipped={pub_skipped}");
    assert_eq!(std::fs::read_to_string(h.dir.join("project/README.md")).unwrap().replace("\r\n", "\n"), "FIRST\n");
    let _ = std::fs::remove_dir_all(dir);
}

/// Ordered merge coordination must never deadlock even when `maxAgents == 1`
/// (so lane 1 may grab the single concurrency seat before lane 0 starts).
#[test]
fn parallel_isolated_ordered_merge_never_deadlocks_under_max_agents_one() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "a.txt", "content": "A_OK\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "A_OK" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "b.txt", "content": "B_OK\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "B_OK" }));
        }
        panic!("unexpected agent: {name}");
    };
    let mut flow = small_flow(
        "Ordered merge maxAgents 1",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal", "editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "join", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w5", "results", ("a", "result"), ("join", "a")),
            wire("w6", "results", ("b", "result"), ("join", "b")),
            wire("w7", "runsNext", ("join", "then"), ("r", "report")),
            wire("w8", "results", ("join", "all"), ("r", "results")),
        ]),
    );
    flow.limits.max_agents = 1;
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Create a.txt and b.txt with max_agents=1.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(std::fs::read_to_string(h.dir.join("project/a.txt")).unwrap().replace("\r\n", "\n"), "A_OK\n");
    assert_eq!(std::fs::read_to_string(h.dir.join("project/b.txt")).unwrap().replace("\r\n", "\n"), "B_OK\n");
    let _ = std::fs::remove_dir_all(dir);
}

/// When `Parallel` sends `HandsWorkTo` to an isolated lane whose `start` pin
/// is wired (and never activated because its branch isn't taken), `fire_parallel`
/// must NOT allocate an orphaned `LaneMergeTicket` that deadlocks subsequent lanes.
#[test]
fn parallel_start_wired_untaken_isolated_lane_does_not_deadlock_sibling_lane() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "b_done.txt", "content": "B_OK\n" }));
            }
            return tool("yield", json!({ "result": "B_OK" }));
        }
        panic!("untaken start-wired lane must not run: {name}");
    };
    let flow = small_flow(
        "Untaken start-wired lane no deadlock",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "gate", "at": [0, 0], "kind": "branch", "condition": { "type": "contains", "text": "NEVER_TRUE" } },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0 (gated)." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1 (immediate)." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            // `gate` gates `a.start` on `yes` (untaken), while `par.a` hands work to `a.task`.
            wire("w1g", "runsNext", ("p", "then"), ("gate", "check")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w3y", "runsNext", ("gate", "yes"), ("a", "start")),
            // Lane 1 activates `b` immediately.
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w5", "runsNext", ("b", "then"), ("r", "report")),
            wire("w6", "results", ("b", "result"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Run only lane B.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(std::fs::read_to_string(h.dir.join("project/b_done.txt")).unwrap().replace("\r\n", "\n"), "B_OK\n");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn branch_condition_passed_with_clean_value_wire_cannot_bypass_merge_conflict() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                std::thread::sleep(Duration::from_millis(80));
                return tool("write", json!({ "path": "README.md", "content": "LANE_0\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "CLEAN_A" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "README.md", "content": "LANE_1\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "B_DONE" }));
        }
        if name.starts_with("resolver") {
            return tool("yield", json!({ "result": "CONFLICT_HANDLED" }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "Conflict guard with wired clean value",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "passed" } },
            { "id": "unsafe_cmd", "at": [0, 0], "kind": "runCommand", "title": "Publish", "command": "echo BAD > bypassed.txt" },
            { "id": "resolver", "at": [0, 0], "kind": "agent", "role": "Resolver", "model": "anthropic/claude-opus-5-5", "purpose": "Resolves conflicts." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
            // Clean lane 0 result wired into `chk.value`, while both lanes join on `chk.check`.
            wire("w5", "results", ("a", "result"), ("chk", "value")),
            wire("w6", "runsNext", ("a", "then"), ("chk", "check")),
            wire("w7", "runsNext", ("b", "then"), ("chk", "check")),
            wire("w8", "runsNext", ("chk", "yes"), ("unsafe_cmd", "run")),
            wire("w9", "runsNext", ("unsafe_cmd", "then"), ("r", "report")),
            wire("w10", "runsNext", ("chk", "no"), ("resolver", "start")),
            wire("w10i", "results", ("a", "result"), ("resolver", "inputs")),
            wire("w11", "runsNext", ("resolver", "then"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Edit README in parallel.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert!(!h.dir.join("project/bypassed.txt").exists(), "Branch(Passed).yes must NOT run on merge conflict");
    assert!(skipped(&h, "unsafe_cmd").is_some(), "unsafe_cmd must be skipped");
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "resolver")),
        "resolver on Branch.no must run: {:#?}",
        h.flow()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #909: `On task` handing work via `task` (`HandsWorkTo`) without a
/// forward `then -> start` wire must still start the entry agent when the only
/// wire into `start` is a retry back-edge (`retry: Some(_)`).
#[test]
fn task_wire_starts_entry_agent_when_only_retry_wires_start() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            return answer(&format!("Lead draft {}", retries + 1));
        }
        let task = user_texts(ctx).first().cloned().unwrap_or_default();
        let verdict = if task.contains("Lead draft 1") { "VERDICT: FAIL: missing check" } else { "VERDICT: PASS" };
        tool("yield", json!({ "result": verdict }))
    };
    let flow = small_flow(
        "Engineering pipeline",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Engineering lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads the task." },
            { "id": "ver", "at": [0, 0], "kind": "agent", "role": "Verification engineer", "model": "anthropic/claude-opus-5-5", "purpose": "Verifies the lead's work." },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "contains", "text": "VERDICT: PASS" } },
            report_node("r", "always", json!([])),
        ]),
        json!([
            // Only `p.task -> lead.task` (no `p.then -> lead.start`).
            wire("w1", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w2", "runsNext", ("lead", "then"), ("ver", "start")),
            wire("w3", "results", ("lead", "result"), ("ver", "inputs")),
            wire("w4", "results", ("lead", "result"), ("r", "results")),
            wire("w5", "runsNext", ("ver", "then"), ("chk", "check")),
            wire("w6", "results", ("ver", "result"), ("chk", "value")),
            wire("w7", "results", ("ver", "result"), ("r", "results")),
            wire("w8", "runsNext", ("chk", "yes"), ("r", "report")),
            { "id": "w9", "kind": "runsNext", "from": { "node": "chk", "port": "no" }, "to": { "node": "lead", "port": "start" }, "retry": 3 },
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Check current progress.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let branch: Vec<Option<String>> = h
        .flow()
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, state: NodeState::Done, detail, .. } if &**node == "chk" => Some(detail.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(branch, [Some("no".to_owned()), Some("yes".to_owned())]);

    let lead_turns: Vec<Context> = h.requests().into_iter().filter(|ctx| !has_tool(ctx, "yield") && !is_summary(ctx)).collect();
    assert_eq!(lead_turns.len(), 2, "entry lead should run initially and once on retry");
    let retry_msg = lead_turns.last().and_then(|ctx| user_texts(ctx).last().cloned()).unwrap();
    assert!(
        retry_msg.contains("‘Check’ said no after your change") && retry_msg.contains("VERDICT: FAIL"),
        "expected retry instruction, got: {retry_msg}"
    );
    assert!(
        h.notices().iter().any(|notice| notice.starts_with("Report · Engineering pipeline — succeeded")),
        "expected entry-mode success report notice: {:#?}",
        h.notices()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #909: `Parallel` handing work via `task` (`HandsWorkTo`) to an isolated
/// worker whose `start` pin only has a retry back-edge must activate it
/// immediately, allocate its canonical merge ticket, retry in-worktree, and merge
/// cleanly alongside sibling lanes.
#[test]
fn parallel_task_wire_starts_isolated_agent_when_only_retry_wires_start() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            let retried = user_texts(ctx).iter().any(|text| text.contains("said no after your change"));
            let writes = results(ctx).iter().filter(|(tool, _)| tool == "write").count();
            if !retried {
                if writes == 0 {
                    return tool("write", json!({ "path": "a.txt", "content": "DRAFT_A\n" }));
                }
                return tool("yield", json!({ "result": "FAIL_A" }));
            }
            if writes < 2 {
                return tool("write", json!({ "path": "a.txt", "content": "A_FIXED\n", "overwrite": true }));
            }
            return tool("yield", json!({ "result": "PASS_A" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                return tool("write", json!({ "path": "b.txt", "content": "B_OK\n" }));
            }
            return tool("yield", json!({ "result": "B_OK" }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "Parallel task wire with retry back-edge",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "a", "at": [0, 0], "kind": "agent", "role": "WorkerA", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 0 with retry." },
            { "id": "b", "at": [0, 0], "kind": "agent", "role": "WorkerB", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["editFiles"] }, "limits": { "ownWorktree": true }, "purpose": "Lane 1." },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "contains", "text": "PASS_A" } },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            // Lane 0 hands work via `task` only; `a.start` only has the retry back-edge `w6`.
            wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
            wire("w4", "runsNext", ("a", "then"), ("chk", "check")),
            wire("w5", "results", ("a", "result"), ("chk", "value")),
            { "id": "w6", "kind": "runsNext", "from": { "node": "chk", "port": "no" }, "to": { "node": "a", "port": "start" }, "retry": 2 },
            wire("w7", "runsNext", ("chk", "yes"), ("r", "report")),
            wire("w8", "results", ("a", "result"), ("r", "results")),
            // Lane 1 activates `b` immediately.
            wire("w9", "handsWorkTo", ("par", "b"), ("b", "task")),
            wire("w10", "runsNext", ("b", "then"), ("r", "report")),
            wire("w11", "results", ("b", "result"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("Write a.txt and b.txt.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(std::fs::read_to_string(h.dir.join("project/a.txt")).unwrap().replace("\r\n", "\n"), "A_FIXED\n");
    assert_eq!(std::fs::read_to_string(h.dir.join("project/b.txt")).unwrap().replace("\r\n", "\n"), "B_OK\n");
    let _ = std::fs::remove_dir_all(dir);
}

fn init_repo_with_origin(name: &str) -> (PathBuf, PathBuf, PathBuf, String) {
    let root = std::env::temp_dir().join(format!("dove-flow-pr-{name}-{}", uuid::Uuid::now_v7()));
    let remote = root.join("origin.git");
    let project = root.join("project");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    git(&remote, &["init", "--bare", "-q"]);
    git(&project, &["init", "-q"]);
    git(&project, &["checkout", "-q", "-b", "main"]);
    configure_git_identity(&project);
    std::fs::write(project.join("README.md"), "test project\n").unwrap();
    git(&project, &["add", "-A"]);
    git(&project, &["commit", "-q", "-m", "init"]);
    git(&project, &["remote", "add", "origin", &remote.to_string_lossy()]);
    git(&project, &["push", "-q", "-u", "origin", "main"]);
    git(&project, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    let base_sha = git_output(&project, &["rev-parse", "HEAD"]).trim().to_owned();
    (root, remote, project, base_sha)
}

fn recording_gh(calls: Arc<Mutex<Vec<Vec<String>>>>) -> crate::runtime::GhHook {
    Arc::new(move |_cwd: &Path, args: &[&str]| {
        let recorded: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let n = {
            let mut guard = calls.lock().unwrap();
            guard.push(recorded);
            guard.len()
        };
        Ok(format!("https://github.com/example/repo/pull/{n}\n"))
    })
}

fn gh_arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2).find_map(|pair| (pair[0] == flag).then_some(pair[1].as_str()))
}

fn is_commit_message(ctx: &Context) -> bool {
    system(ctx).starts_with("Write a git commit message")
}

/// Issue #924: Running `OpenPullRequest` repeatedly with the same PR title must
/// allocate unique branch names (`flow/<slug>`, `flow/<slug>-2`, `flow/<slug>-3`)
/// instead of colliding on `git switch -c`, while still reusing an explicit
/// user feature branch (`feat/...`).
#[test]
fn open_pull_request_allocates_unique_branches_across_repeated_runs() {
    let (root, remote, project, base_sha) = init_repo_with_origin("repeated");
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if is_commit_message(ctx) {
            return answer("chore: update docs");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        let writes = results(ctx).iter().filter(|(tool, _)| tool == "write").count();
        let prompts = user_texts(ctx);
        if writes < prompts.len() {
            let last = prompts.last().map(String::as_str).unwrap_or("");
            let file = if last.contains("First") {
                "doc_1.txt"
            } else if last.contains("Second") {
                "doc_2.txt"
            } else if last.contains("Third") {
                "doc_3.txt"
            } else {
                "doc_4.txt"
            };
            return tool("write", json!({ "path": file, "content": format!("{file}\n") }));
        }
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "updated docs" })) } else { answer("Updated docs.") }
    };
    let flow = small_flow(
        "Repeated PR",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            {
                "id": "coder",
                "at": [0, 0],
                "kind": "agent",
                "role": "Coder",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": false },
                "purpose": "Writes docs."
            },
            { "id": "pr", "at": [0, 0], "kind": "openPullRequest", "title": "Update docs", "draft": true },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("coder", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("coder", "task")),
            wire("w3", "runsNext", ("coder", "then"), ("pr", "open")),
            wire("w4", "results", ("coder", "result"), ("pr", "changes")),
            wire("w5", "runsNext", ("pr", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let flow_path = write_flow(&dir, &flow);
    let gh_calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();

    let mut setup = Setup::new(FlowChoice::File(flow_path), script);
    setup.allow_unsafe_flow = true;
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    setup.cwd = Some(project.clone());
    setup.gh = Some(recording_gh(gh_calls.clone()));
    let mut h = Harness::start(setup);

    // Run 1 on main -> allocates `flow/update-docs`.
    h.prompt("First PR.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Run 2 after switching back to main -> allocates `flow/update-docs-2`.
    git(&project, &["switch", "-q", "main"]);
    h.prompt("Second PR.");
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    // Run 3 while still on `flow/update-docs-2` (foreign flow/* branch) -> allocates `flow/update-docs-3` off main.
    h.prompt("Third PR.");
    assert_eq!(h.until_finished(3), RunOutcome::Success, "{:#?}", h.flow());

    // Run 4 on an explicit user feature branch -> reuses `feat/user-owned` instead of forking `flow/*`.
    git(&project, &["switch", "-q", "-c", "feat/user-owned", "main"]);
    h.prompt("Feature branch PR.");
    assert_eq!(h.until_finished(4), RunOutcome::Success, "{:#?}", h.flow());

    let heads: Vec<String> =
        gh_calls.lock().unwrap().iter().map(|args| gh_arg_value(args, "--head").expect("gh --head").to_owned()).collect();
    assert_eq!(heads, vec!["flow/update-docs", "flow/update-docs-2", "flow/update-docs-3", "feat/user-owned"]);

    assert_eq!(git_output(&project, &["rev-parse", "main"]).trim(), base_sha, "main must stay at initial commit");
    for (branch, expected_file) in [
        ("flow/update-docs", "doc_1.txt"),
        ("flow/update-docs-2", "doc_2.txt"),
        ("flow/update-docs-3", "doc_3.txt"),
        ("feat/user-owned", "doc_4.txt"),
    ] {
        assert_eq!(
            git_output(&remote, &["rev-parse", &format!("refs/heads/{branch}^")]).trim(),
            base_sha,
            "{branch} must branch cleanly off main"
        );
        let files = git_output(&remote, &["diff-tree", "--no-commit-id", "--name-only", "-r", &format!("refs/heads/{branch}")]);
        assert_eq!(files.lines().collect::<Vec<_>>(), vec![expected_file], "{branch} files");
    }

    drop(h);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(root);
}

/// Issue #924: Two concurrent flows in the same repo reaching `OpenPullRequest`
/// must NOT push Run 2 onto Run 1's `flow/<slug>` branch and must isolate each
/// run's changed files to its own PR branch off the starting commit.
#[test]
fn concurrent_flows_open_pull_request_on_separate_unique_branches() {
    let (root, remote, project, base_sha) = init_repo_with_origin("concurrent-pr");
    let both_written = Arc::new(std::sync::Barrier::new(2));
    let (tx_a_done, rx_a_done) = std::sync::mpsc::channel::<()>();
    let rx_a_done = Arc::new(Mutex::new(rx_a_done));
    let gh_calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();

    let make_flow = |name: &str| {
        small_flow(
            name,
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                {
                    "id": "coder",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "Coder",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": false },
                    "purpose": "Edits a file."
                },
                { "id": "pr", "at": [0, 0], "kind": "openPullRequest", "title": "Concurrent fix", "draft": false },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("coder", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("coder", "task")),
                wire("w3", "runsNext", ("coder", "then"), ("pr", "open")),
                wire("w4", "results", ("coder", "result"), ("pr", "changes")),
                wire("w5", "runsNext", ("pr", "then"), ("r", "report")),
            ]),
        )
    };

    let dir = flows_dir();
    let flow_a_path = write_flow(&dir, &make_flow("Concurrent PR A"));
    let flow_b_path = write_flow(&dir, &make_flow("Concurrent PR B"));

    let b1 = both_written.clone();
    let script_a = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary A.");
        }
        if is_commit_message(ctx) {
            return answer("feat: flow A change");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "alpha.txt", "content": "ALPHA\n" }));
        }
        b1.wait();
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "wrote alpha.txt" })) } else { answer("Wrote alpha.txt.") }
    };

    let b2 = both_written.clone();
    let rx_b = rx_a_done.clone();
    let script_b = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary B.");
        }
        if is_commit_message(ctx) {
            return answer("feat: flow B change");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "beta.txt", "content": "BETA\n" }));
        }
        b2.wait();
        // Wait until Flow A has switched HEAD to `flow/concurrent-fix` and pushed it.
        rx_b.lock().unwrap().recv_timeout(Duration::from_secs(30)).expect("Flow A finished PR");
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "wrote beta.txt" })) } else { answer("Wrote beta.txt.") }
    };

    let gh_a_calls = gh_calls.clone();
    let tx_a = Mutex::new(Some(tx_a_done));
    let gh_a: crate::runtime::GhHook = Arc::new(move |cwd, args| {
        let out = recording_gh(gh_a_calls.clone())(cwd, args)?;
        if let Some(tx) = tx_a.lock().unwrap().take() {
            let _ = tx.send(());
        }
        Ok(out)
    });

    let mut setup_a = Setup::new(FlowChoice::File(flow_a_path), script_a);
    setup_a.allow_unsafe_flow = true;
    setup_a.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup_a.mcp = false;
    setup_a.cwd = Some(project.clone());
    setup_a.gh = Some(gh_a);

    let mut setup_b = Setup::new(FlowChoice::File(flow_b_path), script_b);
    setup_b.allow_unsafe_flow = true;
    setup_b.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup_b.mcp = false;
    setup_b.cwd = Some(project.clone());
    setup_b.gh = Some(recording_gh(gh_calls.clone()));

    let mut h_a = Harness::start(setup_a);
    let mut h_b = Harness::start(setup_b);

    h_a.prompt("Write alpha.txt and open PR.");
    h_b.prompt("Write beta.txt and open PR.");

    assert_eq!(h_a.until_finished(1), RunOutcome::Success, "Flow A failed: {:#?}", h_a.flow());
    assert_eq!(h_b.until_finished(1), RunOutcome::Success, "Flow B failed: {:#?}", h_b.flow());

    let heads: Vec<String> =
        gh_calls.lock().unwrap().iter().map(|args| gh_arg_value(args, "--head").expect("gh --head").to_owned()).collect();
    assert_eq!(heads, vec!["flow/concurrent-fix", "flow/concurrent-fix-2"]);

    // Verify both branches exist on origin, both root directly at `base_sha`, and neither includes the other's file.
    assert_eq!(git_output(&remote, &["rev-parse", "refs/heads/flow/concurrent-fix^"]).trim(), base_sha);
    assert_eq!(git_output(&remote, &["rev-parse", "refs/heads/flow/concurrent-fix-2^"]).trim(), base_sha);
    let files_a: Vec<String> = git_output(&remote, &["diff-tree", "--no-commit-id", "--name-only", "-r", "refs/heads/flow/concurrent-fix"])
        .lines()
        .map(str::to_owned)
        .collect();
    let files_b: Vec<String> =
        git_output(&remote, &["diff-tree", "--no-commit-id", "--name-only", "-r", "refs/heads/flow/concurrent-fix-2"])
            .lines()
            .map(str::to_owned)
            .collect();
    assert_eq!(files_a, vec!["alpha.txt"], "Flow A's PR branch must contain ONLY alpha.txt");
    assert_eq!(files_b, vec!["beta.txt"], "Flow B's PR branch must contain ONLY beta.txt");
    assert_eq!(git_output(&project, &["rev-parse", "main"]).trim(), base_sha, "main must remain untouched");

    drop(h_a);
    drop(h_b);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(root);
}

/// Issue #924: Two concurrent flows editing disjoint files in the same repo:
/// Flow A's `Commit` must stage and commit ONLY `a.txt`, leaving Flow B's
/// `b.txt` unstaged and untouched in the working tree.
#[test]
fn concurrent_flows_commit_stages_only_own_files_leaving_other_flow_untouched() {
    let (root, _remote, project, _base_sha) = init_repo_with_origin("concurrent-commit");
    let both_written = Arc::new(std::sync::Barrier::new(2));
    let (tx_release_b, rx_release_b) = std::sync::mpsc::channel::<()>();
    let rx_release_b = Arc::new(Mutex::new(rx_release_b));

    let make_flow = |name: &str, msg: &str| {
        small_flow(
            name,
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                {
                    "id": "coder",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "Coder",
                    "model": "anthropic/claude-opus-5-5",
                    "tools": { "builtin": ["editFiles"] },
                    "limits": { "ownWorktree": false },
                    "purpose": "Edits a file."
                },
                { "id": "commit", "at": [0, 0], "kind": "commit", "message": { "type": "template", "text": msg }, "push": false },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("coder", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("coder", "task")),
                wire("w3", "runsNext", ("coder", "then"), ("commit", "run")),
                wire("w4", "runsNext", ("commit", "then"), ("r", "report")),
            ]),
        )
    };

    let dir = flows_dir();
    let flow_a_path = write_flow(&dir, &make_flow("Concurrent Commit A", "feat: flow A only"));
    let flow_b_path = write_flow(&dir, &make_flow("Concurrent Commit B", "feat: flow B only"));

    let b1 = both_written.clone();
    let script_a = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary A.");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "a.txt", "content": "FROM_A\n" }));
        }
        b1.wait();
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "wrote a.txt" })) } else { answer("Wrote a.txt.") }
    };

    let b2 = both_written.clone();
    let rx_b = rx_release_b.clone();
    let script_b = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary B.");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        if results(ctx).is_empty() {
            return tool("write", json!({ "path": "b.txt", "content": "FROM_B\n" }));
        }
        b2.wait();
        rx_b.lock().unwrap().recv_timeout(Duration::from_secs(30)).expect("released after Flow A assertions");
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "wrote b.txt" })) } else { answer("Wrote b.txt.") }
    };

    let mut setup_a = Setup::new(FlowChoice::File(flow_a_path), script_a);
    setup_a.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup_a.mcp = false;
    setup_a.cwd = Some(project.clone());

    let mut setup_b = Setup::new(FlowChoice::File(flow_b_path), script_b);
    setup_b.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup_b.mcp = false;
    setup_b.cwd = Some(project.clone());

    let mut h_a = Harness::start(setup_a);
    let mut h_b = Harness::start(setup_b);

    h_a.prompt("Edit a.txt and commit.");
    h_b.prompt("Edit b.txt and commit.");

    assert_eq!(h_a.until_finished(1), RunOutcome::Success, "Flow A failed: {:#?}", h_a.flow());

    // Right after Flow A finishes (while Flow B is still active):
    let commit_a_files: Vec<String> =
        git_output(&project, &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]).lines().map(str::to_owned).collect();
    assert_eq!(commit_a_files, vec!["a.txt"], "Flow A's commit must include ONLY a.txt");
    let status_mid = git_output(&project, &["status", "--short"]);
    assert!(status_mid.contains("?? b.txt"), "Flow B's b.txt must stay unstaged and untouched:\n{status_mid}");
    assert_eq!(std::fs::read_to_string(project.join("b.txt")).unwrap().replace("\r\n", "\n"), "FROM_B\n");

    // Now release Flow B so it finishes committing b.txt cleanly.
    let _ = tx_release_b.send(());
    assert_eq!(h_b.until_finished(1), RunOutcome::Success, "Flow B failed: {:#?}", h_b.flow());

    let commit_b_files: Vec<String> =
        git_output(&project, &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]).lines().map(str::to_owned).collect();
    assert_eq!(commit_b_files, vec!["b.txt"], "Flow B's commit must include ONLY b.txt");
    assert_eq!(git_output(&project, &["status", "--short"]).trim(), "", "working tree should be clean after both commits");

    drop(h_a);
    drop(h_b);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(root);
}

/// Issue #924: A single flow whose changes come solely from a `RunCommand` shell
/// step (creating `gen.txt`) must still stage and commit `gen.txt` cleanly while
/// ignoring pre-existing untracked files.
#[test]
fn single_flow_run_command_edits_still_commit_cleanly() {
    let gen_cmd = match crate::tools::bash::shell().kind {
        crate::tools::bash::ShellKind::Bash => "printf 'generated\\n' > gen.txt",
        crate::tools::bash::ShellKind::PowerShell => "[IO.File]::WriteAllText((Join-Path (Get-Location) 'gen.txt'), \"generated`n\")",
    };
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        answer("Done.")
    };
    let flow = small_flow(
        "RunCommand commit",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "gen", "at": [0, 0], "kind": "runCommand", "title": "Generate file", "command": gen_cmd },
            { "id": "commit", "at": [0, 0], "kind": "commit", "message": { "type": "template", "text": "chore: add gen.txt" }, "push": false },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("gen", "run")),
            wire("w2", "runsNext", ("gen", "then"), ("commit", "run")),
            wire("w3", "runsNext", ("commit", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");
    configure_git_identity(&project);
    std::fs::write(project.join("preexisting_untracked.txt"), "leave me alone\n").unwrap();

    h.prompt("Generate gen.txt and commit.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let commit_files: Vec<String> =
        git_output(&project, &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"]).lines().map(str::to_owned).collect();
    assert_eq!(commit_files, vec!["gen.txt"], "Commit must include gen.txt and nothing else");
    let status = git_output(&project, &["status", "--short"]);
    assert!(status.contains("?? preexisting_untracked.txt"), "pre-existing untracked file must stay untracked:\n{status}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #924: `OpenPullRequest` with an empty PR title (`title: ""`) derives
/// its branch slug from the generated commit message (via scratch-index preview
/// before switching branches) and allocates `-2` on a repeated run with the same
/// generated subject.
#[test]
fn open_pull_request_empty_title_derives_unique_branch_without_dirtying_index() {
    let (root, remote, project, base_sha) = init_repo_with_origin("empty-title");
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if is_commit_message(ctx) {
            return answer("Auto titled change");
        }
        if !has_tool(ctx, "write") {
            return answer("ok");
        }
        let writes = results(ctx).iter().filter(|(tool, _)| tool == "write").count();
        let prompts = user_texts(ctx);
        if writes < prompts.len() {
            let file = if prompts.last().is_some_and(|p| p.contains("First")) { "one.txt" } else { "two.txt" };
            return tool("write", json!({ "path": file, "content": format!("{file}\n") }));
        }
        if has_tool(ctx, "yield") { tool("yield", json!({ "result": "done" })) } else { answer("Done.") }
    };
    let flow = small_flow(
        "Empty title PR",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            {
                "id": "coder",
                "at": [0, 0],
                "kind": "agent",
                "role": "Coder",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": false },
                "purpose": "Edits files."
            },
            { "id": "pr", "at": [0, 0], "kind": "openPullRequest", "title": "", "draft": true },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("coder", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("coder", "task")),
            wire("w3", "runsNext", ("coder", "then"), ("pr", "open")),
            wire("w4", "results", ("coder", "result"), ("pr", "changes")),
            wire("w5", "runsNext", ("pr", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let gh_calls: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.allow_unsafe_flow = true;
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    setup.cwd = Some(project.clone());
    setup.gh = Some(recording_gh(gh_calls.clone()));
    let mut h = Harness::start(setup);

    h.prompt("First run.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    // Stay on `flow/auto-titled-change` and run a second time with empty PR title.
    h.prompt("Second run.");
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    let heads: Vec<String> =
        gh_calls.lock().unwrap().iter().map(|args| gh_arg_value(args, "--head").expect("gh --head").to_owned()).collect();
    assert_eq!(heads, vec!["flow/auto-titled-change", "flow/auto-titled-change-2"]);
    assert_eq!(git_output(&remote, &["rev-parse", "refs/heads/flow/auto-titled-change^"]).trim(), base_sha);
    assert_eq!(git_output(&remote, &["rev-parse", "refs/heads/flow/auto-titled-change-2^"]).trim(), base_sha);
    assert_eq!(
        git_output(&remote, &["diff-tree", "--no-commit-id", "--name-only", "-r", "refs/heads/flow/auto-titled-change"])
            .lines()
            .collect::<Vec<_>>(),
        vec!["one.txt"]
    );
    assert_eq!(
        git_output(&remote, &["diff-tree", "--no-commit-id", "--name-only", "-r", "refs/heads/flow/auto-titled-change-2"])
            .lines()
            .collect::<Vec<_>>(),
        vec!["two.txt"]
    );

    drop(h);
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(root);
}

fn small_flow_with_swarms(name: &str, nodes: Json, wires: Json, swarms: Json) -> dove_flow::Flow {
    let file = json!({
        "format": "dove-flow",
        "version": 1,
        "id": format!("0193c2e4-0000-7000-8000-{:012}", name.len()),
        "name": name,
        "limits": { "budget": 5.0, "maxAgents": 8, "maxDepth": 3 },
        "talk": "wired",
        "graph": { "nodes": nodes, "wires": wires },
        "swarms": swarms,
    });
    dove_flow::parse(&file.to_string()).unwrap()
}

/// Issue #930 (1): "Run again from a step" starting at an inner node of a
/// `Swarm` must register the enclosing swarm as open so completing the inner
/// step completes the swarm, runs downstream steps, and reaches `ReportToYou`.
#[test]
fn run_again_from_step_inside_swarm_completes_swarm_and_reports() {
    let a_calls = Arc::new(AtomicUsize::new(0));
    let b_calls = Arc::new(AtomicUsize::new(0));
    let a_seen = a_calls.clone();
    let b_seen = b_calls.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        if name.starts_with("Agenta") {
            let n = a_seen.fetch_add(1, Ordering::SeqCst) + 1;
            return tool("yield", json!({ "result": format!("FROM_A_{n}") }));
        }
        if name.starts_with("Agentb") {
            let n = b_seen.fetch_add(1, Ordering::SeqCst) + 1;
            let task = user_texts(ctx).first().cloned().unwrap_or_default();
            assert!(task.contains("FROM_A_1"), "AgentB run {n} should receive AgentA's input:\n{task}");
            return tool("yield", json!({ "result": format!("B_OUT_{n}") }));
        }
        panic!("unexpected agent: {name}\n{}", system(ctx));
    };
    let agent = |id: &str, role: &str| {
        json!({
            "id": id, "at": [0, 0], "kind": "agent", "role": role,
            "model": "anthropic/claude-opus-5-5", "purpose": format!("{role} step.")
        })
    };
    let flow = small_flow_with_swarms(
        "Swarm rerun single",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "sw", "at": [0, 0], "kind": "swarm", "swarm": "team" },
            { "id": "after", "at": [0, 0], "kind": "runCommand", "title": "After", "command": "record {input}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("sw", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("sw", "task")),
            wire("w3", "results", ("sw", "out"), ("after", "input")),
            wire("w4", "runsNext", ("sw", "then"), ("after", "run")),
            wire("w5", "results", ("sw", "out"), ("r", "results")),
            wire("w6", "runsNext", ("after", "then"), ("r", "report")),
        ]),
        json!({
            "team": {
                "name": "Team",
                "graph": {
                    "nodes": [
                        { "id": "in", "at": [0, 0], "kind": "swarmInput" },
                        agent("a", "AgentA"),
                        agent("b", "AgentB"),
                        { "id": "out", "at": [0, 0], "kind": "swarmOutput", "outputs": ["out"] },
                    ],
                    "wires": [
                        wire("v1", "handsWorkTo", ("in", "task"), ("a", "task")),
                        wire("v2", "runsNext", ("in", "then"), ("a", "start")),
                        wire("v3", "runsNext", ("a", "then"), ("b", "start")),
                        wire("v4", "results", ("a", "result"), ("b", "inputs")),
                        wire("v5", "results", ("b", "result"), ("out", "out")),
                    ]
                }
            }
        }),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);

    // Run #1: full swarm execution.
    h.prompt("run swarm");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let run1_id = h
        .flow()
        .into_iter()
        .find_map(|ev| match ev {
            FlowEvent::RunStarted { run, .. } => Some(run.to_string()),
            _ => None,
        })
        .expect("RunStarted for run 1");

    // Run #2: "Run again from a step" starting inside `sw` at `sw/b`.
    h.send(Command::Fire {
        trigger: "p".into(),
        payload: TriggerPayload {
            text: "run swarm".into(),
            files: Vec::new(),
            data: Some(json!({ "againFrom": { "run": run1_id, "node": "sw/b", "model": null } })),
        },
    });
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(a_calls.load(Ordering::SeqCst), 1, "AgentA must be kept from run #1 and not run again");
    assert_eq!(b_calls.load(Ordering::SeqCst), 2, "AgentB must run once per run");
    let cmds: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(cmds.len(), 2, "downstream `after` must run in both runs: {cmds:?}");
    assert!(cmds[0].contains("B_OUT_1") && !cmds[0].contains("B_OUT_2"), "{cmds:?}");
    assert!(cmds[1].contains("B_OUT_2") && !cmds[1].contains("B_OUT_1"), "{cmds:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #930 (1, nested): "Run again from a step" inside a nested `Swarm`
/// (`outer/inner/b`) must register every enclosing swarm (`outer`, `outer/inner`)
/// and complete inner before outer (running `outer/after` before `outer` closes).
#[test]
fn run_again_from_step_inside_nested_swarm_completes_both_swarms_and_reports() {
    let a_calls = Arc::new(AtomicUsize::new(0));
    let b_calls = Arc::new(AtomicUsize::new(0));
    let a_seen = a_calls.clone();
    let b_seen = b_calls.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        if name.starts_with("Agenta") {
            let n = a_seen.fetch_add(1, Ordering::SeqCst) + 1;
            return tool("yield", json!({ "result": format!("NESTED_A_{n}") }));
        }
        if name.starts_with("Agentb") {
            let n = b_seen.fetch_add(1, Ordering::SeqCst) + 1;
            let task = user_texts(ctx).first().cloned().unwrap_or_default();
            assert!(task.contains("NESTED_A_1"), "AgentB run {n} should receive AgentA's input:\n{task}");
            return tool("yield", json!({ "result": format!("NESTED_B_{n}") }));
        }
        panic!("unexpected agent: {name}\n{}", system(ctx));
    };
    let agent = |id: &str, role: &str| {
        json!({
            "id": id, "at": [0, 0], "kind": "agent", "role": role,
            "model": "anthropic/claude-opus-5-5", "purpose": format!("{role} step.")
        })
    };
    let flow = small_flow_with_swarms(
        "Nested swarm rerun",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "outer", "at": [0, 0], "kind": "swarm", "swarm": "outer_s" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("outer", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("outer", "task")),
            wire("w3", "results", ("outer", "res"), ("r", "results")),
            wire("w4", "runsNext", ("outer", "then"), ("r", "report")),
        ]),
        json!({
            "outer_s": {
                "name": "Outer",
                "graph": {
                    "nodes": [
                        { "id": "oin", "at": [0, 0], "kind": "swarmInput" },
                        { "id": "inner", "at": [0, 0], "kind": "swarm", "swarm": "inner_s" },
                        { "id": "oafter", "at": [0, 0], "kind": "runCommand", "title": "OuterAfter", "command": "outer_after {input}" },
                        { "id": "oout", "at": [0, 0], "kind": "swarmOutput", "outputs": ["res"] },
                    ],
                    "wires": [
                        wire("ov1", "handsWorkTo", ("oin", "task"), ("inner", "task")),
                        wire("ov2", "runsNext", ("oin", "then"), ("inner", "start")),
                        wire("ov3", "results", ("inner", "sub"), ("oafter", "input")),
                        wire("ov4", "runsNext", ("inner", "then"), ("oafter", "run")),
                        wire("ov5", "results", ("oafter", "output"), ("oout", "res")),
                    ]
                }
            },
            "inner_s": {
                "name": "Inner",
                "graph": {
                    "nodes": [
                        { "id": "iin", "at": [0, 0], "kind": "swarmInput" },
                        agent("a", "AgentA"),
                        agent("b", "AgentB"),
                        { "id": "iout", "at": [0, 0], "kind": "swarmOutput", "outputs": ["sub"] },
                    ],
                    "wires": [
                        wire("iv1", "handsWorkTo", ("iin", "task"), ("a", "task")),
                        wire("iv2", "runsNext", ("iin", "then"), ("a", "start")),
                        wire("iv3", "runsNext", ("a", "then"), ("b", "start")),
                        wire("iv4", "results", ("a", "result"), ("b", "inputs")),
                        wire("iv5", "results", ("b", "result"), ("iout", "sub")),
                    ]
                }
            }
        }),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);

    // Run #1: nested swarm executes inner -> outer/oafter -> ReportToYou.
    h.prompt("run nested");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    let run1_id = h
        .flow()
        .into_iter()
        .find_map(|ev| match ev {
            FlowEvent::RunStarted { run, .. } => Some(run.to_string()),
            _ => None,
        })
        .expect("RunStarted for run 1");

    // Run #2: rerun from innermost step `outer/inner/b`.
    h.send(Command::Fire {
        trigger: "p".into(),
        payload: TriggerPayload {
            text: "run nested".into(),
            files: Vec::new(),
            data: Some(json!({ "againFrom": { "run": run1_id, "node": "outer/inner/b", "model": null } })),
        },
    });
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(a_calls.load(Ordering::SeqCst), 1, "inner AgentA must be kept from run #1");
    assert_eq!(b_calls.load(Ordering::SeqCst), 2, "inner AgentB must run once per run");
    let cmds: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(cmds.len(), 2, "outer/oafter must run after inner completes in both runs: {cmds:?}");
    assert!(cmds[0].contains("NESTED_B_1") && !cmds[0].contains("NESTED_B_2"), "{cmds:?}");
    assert!(cmds[1].contains("NESTED_B_2") && !cmds[1].contains("NESTED_B_1"), "{cmds:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #930 (2): Re-entering a `Swarm` across `LoopUntil` rounds must emit
/// ONLY the current round's outputs rather than concatenating prior rounds.
#[test]
fn reentered_swarm_in_loop_until_emits_only_current_round_output() {
    let worker_round = Arc::new(AtomicUsize::new(0));
    let worker_seen = worker_round.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let n = worker_seen.fetch_add(1, Ordering::SeqCst) + 1;
        let out = if n == 1 { "ROUND_1_ONLY_MARKER" } else { "ROUND_2_PASS_MARKER" };
        tool("yield", json!({ "result": out }))
    };
    let flow = small_flow_with_swarms(
        "Looping swarm outputs",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lp", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "ROUND_2_PASS_MARKER" }, "maxRounds": 2 },
            { "id": "sw", "at": [0, 0], "kind": "swarm", "swarm": "worker_swarm" },
            { "id": "rec", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lp", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("sw", "task")),
            wire("w3", "runsNext", ("lp", "body"), ("sw", "start")),
            wire("w4", "results", ("sw", "out"), ("rec", "input")),
            wire("w5", "runsNext", ("sw", "then"), ("rec", "run")),
            wire("w6", "results", ("sw", "out"), ("lp", "value")),
            wire("w7", "runsNext", ("rec", "then"), ("lp", "again")),
            wire("w8", "runsNext", ("lp", "done"), ("r", "report")),
            wire("w9", "runsNext", ("lp", "gaveUp"), ("r", "report")),
        ]),
        json!({
            "worker_swarm": {
                "name": "Worker swarm",
                "graph": {
                    "nodes": [
                        { "id": "in", "at": [0, 0], "kind": "swarmInput" },
                        { "id": "w", "at": [0, 0], "kind": "agent", "role": "Worker", "model": "anthropic/claude-opus-5-5", "purpose": "Runs one round." },
                        { "id": "out", "at": [0, 0], "kind": "swarmOutput", "outputs": ["out"] },
                    ],
                    "wires": [
                        wire("v1", "handsWorkTo", ("in", "task"), ("w", "task")),
                        wire("v2", "runsNext", ("in", "then"), ("w", "start")),
                        wire("v3", "results", ("w", "result"), ("out", "out")),
                    ]
                }
            }
        }),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("loop swarm");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let cmds: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(cmds.len(), 2, "expected 2 rounds recorded: {cmds:?}");
    assert!(cmds[0].contains("ROUND_1_ONLY_MARKER") && !cmds[0].contains("ROUND_2_PASS_MARKER"), "round 1: {cmds:?}");
    assert!(
        cmds[1].contains("ROUND_2_PASS_MARKER") && !cmds[1].contains("ROUND_1_ONLY_MARKER"),
        "round 2 swarm output must not concatenate round 1 output: {cmds:?}"
    );
    let labels: Vec<String> = h
        .flow()
        .into_iter()
        .filter_map(|ev| match ev {
            FlowEvent::Wire { wire, pulse: Pulse::Result, label, .. } if &*wire == "w4" => Some(label),
            _ => None,
        })
        .collect();
    assert_eq!(labels, ["out · 1 result", "out · 1 result"], "each round must emit 1 result, not accumulated results: {labels:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #930 (4a): `LoopUntil` must reset per-round retry counts for retry
/// back-edges inside its loop body so consuming a retry in Round 1 does not
/// exhaust the retry budget in Round 2.
#[test]
fn loop_until_resets_retries_across_rounds() {
    let review_calls = Arc::new(AtomicUsize::new(0));
    let review_seen = review_calls.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            return answer("Initial plan");
        }
        let name = me(ctx);
        if name.starts_with("Draft") {
            return tool("yield", json!({ "result": "draft work" }));
        }
        if name.starts_with("Review") {
            let n = review_seen.fetch_add(1, Ordering::SeqCst) + 1;
            // Calls 1 & 2 happen in Round 1 (attempt 1 + retry 1);
            // Calls 3 & 4 happen in Round 2 (attempt 1 + retry 1).
            let verdict = if n >= 4 { "DONE_ROUND_2" } else { "NEED_ANOTHER_ROUND" };
            return tool("yield", json!({ "result": verdict }));
        }
        panic!("unexpected agent: {name}\n{}", system(ctx));
    };
    let agent = |id: &str, role: &str| {
        json!({
            "id": id, "at": [0, 0], "kind": "agent", "role": role,
            "model": "anthropic/claude-opus-5-5", "purpose": format!("{role} step.")
        })
    };
    let flow = small_flow(
        "LoopUntil retry reset",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            agent("lead", "Planner"),
            { "id": "lp", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "DONE_ROUND_2" }, "maxRounds": 2 },
            agent("a", "Draft"),
            agent("b", "Review"),
            { "id": "chk", "at": [0, 0], "kind": "runTests", "title": "Checks" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w0", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w0t", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w1", "runsNext", ("lead", "then"), ("lp", "start")),
            wire("w2", "results", ("lead", "result"), ("a", "inputs")),
            wire("w3", "runsNext", ("lp", "body"), ("a", "start")),
            wire("w4", "runsNext", ("a", "then"), ("b", "start")),
            wire("w5", "results", ("a", "result"), ("b", "inputs")),
            wire("w6", "runsNext", ("b", "then"), ("chk", "check")),
            { "id": "w7", "kind": "runsNext", "from": { "node": "chk", "port": "no" }, "to": { "node": "a", "port": "start" }, "retry": 1 },
            wire("w8", "runsNext", ("chk", "yes"), ("lp", "again")),
            wire("w9", "results", ("b", "result"), ("lp", "value")),
            wire("w10", "runsNext", ("lp", "done"), ("r", "report")),
            wire("w11", "runsNext", ("lp", "gaveUp"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    // Fail on attempt 1 of Round 1 (call 1) and attempt 1 of Round 2 (call 3);
    // succeed on retry 1 of each round (calls 2 and 4).
    setup.build = Arc::new(|_, n| match n {
        1 | 3 => (false, format!("failed attempt {n}")),
        _ => (true, format!("passed attempt {n}")),
    });
    let mut h = Harness::start(setup);
    h.prompt("run loop with retries");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(h.build.lock().unwrap().len(), 4, "expected 2 test runs in round 1 and 2 in round 2");
    assert_eq!(review_calls.load(Ordering::SeqCst), 4);
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, detail: Some(d), .. } if &**node == "lp" && d == "done in round 2 of 2")),
        "LoopUntil should finish in round 2 of 2: {:#?}",
        h.flow()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #930 (4b): `LoopUntil` must clear `exec_join_blocked` for joins inside
/// its loop body so an isolated merge conflict in Round 1 does not permanently
/// block the parallel join in Round 2.
#[test]
fn loop_until_resets_exec_join_blocked_across_rounds() {
    let round_a = Arc::new(AtomicUsize::new(0));
    let round_b = Arc::new(AtomicUsize::new(0));
    let ra = round_a.clone();
    let rb = round_b.clone();
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx).to_ascii_lowercase();
        if name.starts_with("workera") {
            if results(ctx).is_empty() {
                let r = ra.fetch_add(1, Ordering::SeqCst) + 1;
                if r == 1 {
                    return tool("write", json!({ "path": "README.md", "content": "CONFLICT_A\n", "overwrite": true }));
                }
                return tool("write", json!({ "path": "clean_a.txt", "content": "A_R2\n" }));
            }
            return tool("yield", json!({ "result": "A done" }));
        }
        if name.starts_with("workerb") {
            if results(ctx).is_empty() {
                let r = rb.fetch_add(1, Ordering::SeqCst) + 1;
                if r == 1 {
                    return tool("write", json!({ "path": "README.md", "content": "CONFLICT_B\n", "overwrite": true }));
                }
                return tool("write", json!({ "path": "clean_b.txt", "content": "B_R2\n" }));
            }
            return tool("yield", json!({ "result": "B done" }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "LoopUntil exec_join_blocked reset",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lp", "at": [0, 0], "kind": "loopUntil", "condition": { "type": "contains", "text": "JOIN_OK_R2" }, "maxRounds": 2 },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            {
                "id": "wa", "at": [0, 0], "kind": "agent", "role": "WorkerA",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Lane A."
            },
            {
                "id": "wb", "at": [0, 0], "kind": "agent", "role": "WorkerB",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "ownWorktree": true, "merge": "patch" },
                "purpose": "Lane B."
            },
            { "id": "wfa", "at": [0, 0], "kind": "waitForAll", "inputs": 2 },
            { "id": "recover", "at": [0, 0], "kind": "runCommand", "title": "Recover", "command": "git checkout -- README.md && echo RECOVERED" },
            { "id": "after_join", "at": [0, 0], "kind": "runCommand", "title": "AfterJoin", "command": "echo JOIN_OK_R2" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lp", "start")),
            wire("w2", "runsNext", ("lp", "body"), ("par", "start")),
            wire("w3", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w4", "handsWorkTo", ("par", "a"), ("wa", "task")),
            wire("w5", "handsWorkTo", ("par", "b"), ("wb", "task")),
            wire("w6", "results", ("wa", "result"), ("wfa", "a")),
            wire("w7", "results", ("wb", "result"), ("wfa", "b")),
            wire("w8", "runsNext", ("wfa", "conflict"), ("recover", "run")),
            wire("w9", "runsNext", ("recover", "then"), ("lp", "again")),
            wire("w10", "runsNext", ("wa", "then"), ("after_join", "run")),
            wire("w11", "runsNext", ("wb", "then"), ("after_join", "run")),
            wire("w12", "runsNext", ("after_join", "then"), ("lp", "again")),
            wire("w13", "results", ("after_join", "output"), ("lp", "value")),
            wire("w14", "runsNext", ("lp", "done"), ("r", "report")),
            wire("w15", "runsNext", ("lp", "gaveUp"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.prompt("conflict round 1 then clean round 2");
    let _ = h.until_finished(1);

    // Round 1 halted `after_join` due to conflict, then Round 2 reset
    // `exec_join_blocked` so `after_join` ran and completed the loop.
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Skipped, detail: Some(d), .. } if &**node == "after_join" && d.starts_with("Halted:"))),
        "Round 1 should halt after_join via block_exec_join: {:#?}",
        h.flow()
    );
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "after_join")),
        "Round 2 must unblock after_join and run it to Done: {:#?}",
        h.flow()
    );
    assert!(
        h.flow().iter().any(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, detail: Some(d), .. } if &**node == "lp" && d == "done in round 2 of 2")),
        "LoopUntil should finish in round 2 of 2 after unblocked join: {:#?}",
        h.flow()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #930 (3): Concurrent activations entering the same `Swarm` must not
/// collapse in `open_swarms` or drop a completion token.
#[test]
fn concurrent_swarm_activations_do_not_drop_completion_tokens() {
    let work_calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let work_seen = work_calls.clone();
    let rec_seen = recorded.clone();
    let flow = small_flow_with_swarms(
        "Concurrent swarm activations",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 },
            { "id": "sw", "at": [0, 0], "kind": "swarm", "swarm": "unit" },
            { "id": "sink", "at": [0, 0], "kind": "runCommand", "title": "Sink", "command": "record {input}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("par", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
            wire("w3", "handsWorkTo", ("par", "a"), ("sw", "task")),
            wire("w4", "handsWorkTo", ("par", "b"), ("sw", "task")),
            wire("w5", "results", ("sw", "out"), ("sink", "input")),
            wire("w6", "runsNext", ("sw", "then"), ("sink", "run")),
            wire("w7", "results", ("sw", "out"), ("r", "results")),
            wire("w8", "runsNext", ("sink", "then"), ("r", "report")),
        ]),
        json!({
            "unit": {
                "name": "Unit swarm",
                "graph": {
                    "nodes": [
                        { "id": "in", "at": [0, 0], "kind": "swarmInput" },
                        { "id": "w", "at": [0, 0], "kind": "runCommand", "title": "Work", "command": "work" },
                        { "id": "out", "at": [0, 0], "kind": "swarmOutput", "outputs": ["out"] },
                    ],
                    "wires": [
                        wire("v1", "runsNext", ("in", "then"), ("w", "run")),
                        wire("v2", "results", ("w", "output"), ("out", "out")),
                    ]
                }
            }
        }),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), no_model);
    setup.mcp = false;
    setup.bash = Arc::new(move |args, _| {
        let cmd = args["command"].as_str().unwrap_or("");
        if cmd == "work" {
            // Hold the first activation open long enough that the second parallel
            // activation reliably arrives while the swarm is already open.
            std::thread::sleep(Duration::from_millis(60));
            let n = work_seen.fetch_add(1, Ordering::SeqCst) + 1;
            return (true, format!("SWARM_RUN_{n}"));
        }
        rec_seen.lock().unwrap().push(cmd.to_owned());
        (true, "recorded".into())
    });
    let mut h = Harness::start(setup);
    h.prompt("fan into same swarm");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(work_calls.load(Ordering::SeqCst), 2, "swarm body must execute for both concurrent activations");
    let recs = recorded.lock().unwrap().clone();
    assert_eq!(recs.len(), 2, "downstream sink must receive both swarm completion tokens: {recs:?}");
    assert!(recs[0].contains("SWARM_RUN_1") && !recs[0].contains("SWARM_RUN_2"), "{recs:?}");
    assert!(recs[1].contains("SWARM_RUN_2") && !recs[1].contains("SWARM_RUN_1"), "{recs:?}");
    let swarm_dones =
        h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Node { node, state: NodeState::Done, .. } if &**node == "sw")).count();
    assert_eq!(swarm_dones, 2, "swarm must complete once per activation: {:#?}", h.flow());
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #921: When a continuation chain hits a retry back-edge from `RunTests.no`,
/// Attempt 1 must unwind immediately so remaining outgoing wires on `no` and
/// remaining output ports (`RunTests.then`) do not double-fire with Attempt 1's
/// stale failing payload after Attempt 2 passes.
#[test]
fn cont_retry_does_not_double_fire_run_tests_then_on_passing_retry() {
    for own_worktree in [false, true] {
        let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            if !has_tool(ctx, "yield") {
                return answer("Hand off to coder.");
            }
            let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            tool("yield", json!({ "result": format!("coder attempt {}", retries + 1) }))
        };
        let flow = small_flow(
            &format!("Cont retry pass own_worktree={own_worktree}"),
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Starts coder." },
                {
                    "id": "coder",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "Coder",
                    "model": "anthropic/claude-opus-5-5",
                    "limits": { "ownWorktree": own_worktree },
                    "purpose": "Implements the change."
                },
                { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Run tests" },
                { "id": "fallback", "at": [0, 0], "kind": "runCommand", "title": "Fallback", "command": "fallback {input}" },
                { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
                wire("w3", "runsNext", ("lead", "then"), ("coder", "start")),
                wire("w4", "results", ("lead", "result"), ("coder", "inputs")),
                wire("w5", "results", ("coder", "result"), ("r", "results")),
                wire("w6", "runsNext", ("coder", "then"), ("tests", "check")),
                // Declared before the retry wire to ensure retries preempt sibling hops on `no`.
                wire("w_fallback", "runsNext", ("tests", "no"), ("fallback", "run")),
                { "id": "w_retry", "kind": "runsNext", "from": { "node": "tests", "port": "no" }, "to": { "node": "coder", "port": "start" }, "retry": 1 },
                wire("w_then", "runsNext", ("tests", "then"), ("cmd", "run")),
                wire("w_report", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
        assert!(errs.is_empty(), "flow validation errors (own_worktree={own_worktree}): {errs:#?}");

        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        setup.build = Arc::new(|args, n| {
            assert_eq!(args["op"], "test");
            match n {
                1 => (false, "ATTEMPT_1_FAIL".into()),
                _ => (true, "ATTEMPT_2_PASS".into()),
            }
        });
        let mut h = Harness::start(setup);
        h.prompt("Implement and test.");
        assert_eq!(h.until_finished(1), RunOutcome::Success, "own_worktree={own_worktree}: {:#?}", h.flow());

        assert_eq!(h.build.lock().unwrap().len(), 2, "tests should run twice (fail then pass)");
        let bash_cmds: Vec<String> =
            h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap_or_default().to_owned()).collect();
        assert_eq!(
            bash_cmds.len(),
            1,
            "downstream RunTests.then must run once (and fallback must not run), own_worktree={own_worktree}: {bash_cmds:?}"
        );
        assert!(
            bash_cmds[0].starts_with("record ") && bash_cmds[0].contains("ATTEMPT_2_PASS") && !bash_cmds[0].contains("ATTEMPT_1_FAIL"),
            "downstream command must receive only Attempt 2's passing output, got: {bash_cmds:?}"
        );

        let pulses = |wire_id: &str| h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Wire { wire, .. } if &**wire == wire_id)).count();
        assert_eq!(pulses("w_retry"), 1, "one retry pulse");
        assert_eq!(pulses("w_then"), 1, "RunTests.then must pulse once, own_worktree={own_worktree}");
        assert_eq!(pulses("w_fallback"), 0, "fallback on RunTests.no must not pulse when retry passes");
        if own_worktree {
            let report = h.notices().join("\n");
            assert!(
                report.contains("coder attempt 2") && !report.contains("coder attempt 1"),
                "isolated deferred report result must drop stale Attempt 1 output: {report}"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #921: When a continuation chain exhausts its retry cap (Attempt 1 fails,
/// Attempt 2 also fails), Attempt 1 must still have unwound while Attempt 2's
/// refusal to retry allows `RunTests.then` (and fallback wires on `no`) to fire
/// exactly ONCE with Attempt 2's final failing payload.
#[test]
fn cont_retry_exhausted_fires_run_tests_then_once_with_final_failure() {
    for own_worktree in [false, true] {
        let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            if !has_tool(ctx, "yield") {
                return answer("Hand off to coder.");
            }
            let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            tool("yield", json!({ "result": format!("coder attempt {}", retries + 1) }))
        };
        let flow = small_flow(
            &format!("Cont retry exhausted own_worktree={own_worktree}"),
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Starts coder." },
                {
                    "id": "coder",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "Coder",
                    "model": "anthropic/claude-opus-5-5",
                    "limits": { "ownWorktree": own_worktree },
                    "purpose": "Implements the change."
                },
                { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Run tests" },
                { "id": "fallback", "at": [0, 0], "kind": "runCommand", "title": "Fallback", "command": "fallback {input}" },
                { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
                wire("w3", "runsNext", ("lead", "then"), ("coder", "start")),
                wire("w4", "results", ("lead", "result"), ("coder", "inputs")),
                wire("w5", "runsNext", ("coder", "then"), ("tests", "check")),
                wire("w_fallback", "runsNext", ("tests", "no"), ("fallback", "run")),
                { "id": "w_retry", "kind": "runsNext", "from": { "node": "tests", "port": "no" }, "to": { "node": "coder", "port": "start" }, "retry": 1 },
                wire("w_then", "runsNext", ("tests", "then"), ("cmd", "run")),
                wire("w_report", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
        assert!(errs.is_empty(), "flow validation errors (own_worktree={own_worktree}): {errs:#?}");

        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        setup.build = Arc::new(|args, n| {
            assert_eq!(args["op"], "test");
            match n {
                1 => (false, "ATTEMPT_1_FAIL".into()),
                _ => (false, "ATTEMPT_2_FINAL_FAIL".into()),
            }
        });
        let mut h = Harness::start(setup);
        h.prompt("Implement and test.");
        assert!(
            matches!(h.until_finished(1), RunOutcome::Failure(_)),
            "exhausted retry must fail the run (own_worktree={own_worktree}): {:#?}",
            h.flow()
        );

        assert_eq!(h.build.lock().unwrap().len(), 2, "tests should run twice (initial + 1 retry)");
        let bash_cmds: Vec<String> =
            h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap_or_default().to_owned()).collect();
        let records: Vec<&String> = bash_cmds.iter().filter(|cmd| cmd.starts_with("record ")).collect();
        let fallbacks: Vec<&String> = bash_cmds.iter().filter(|cmd| cmd.starts_with("fallback ")).collect();
        assert_eq!(records.len(), 1, "RunTests.then must run once on retry exhaustion (own_worktree={own_worktree}): {bash_cmds:?}");
        assert!(
            records[0].contains("ATTEMPT_2_FINAL_FAIL") && !records[0].contains("ATTEMPT_1_FAIL"),
            "RunTests.then must receive Attempt 2's final failing output: {records:?}"
        );
        assert_eq!(fallbacks.len(), 1, "fallback on RunTests.no must run once on retry exhaustion: {bash_cmds:?}");
        assert!(
            fallbacks[0].contains("ATTEMPT_2_FINAL_FAIL") && !fallbacks[0].contains("ATTEMPT_1_FAIL"),
            "fallback must receive Attempt 2's final failing output: {fallbacks:?}"
        );

        let pulses = |wire_id: &str| h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Wire { wire, .. } if &**wire == wire_id)).count();
        assert_eq!(pulses("w_then"), 1, "RunTests.then must pulse once");
        assert_eq!(pulses("w_fallback"), 1, "fallback on RunTests.no must pulse once");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #921: Non-continuation `fire()` (entry-agent retry back-edge) must also
/// stop firing remaining hops and `RunTests.then` when a retry is taken, while
/// still firing them once when retries are exhausted.
#[test]
fn non_continuation_entry_retry_does_not_double_fire_run_tests_then() {
    for second_passes in [true, false] {
        let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            answer(&format!("lead attempt {}", retries + 1))
        };
        let flow = small_flow(
            &format!("Entry retry pass={second_passes}"),
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Implements and retries." },
                { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Run tests" },
                { "id": "fallback", "at": [0, 0], "kind": "runCommand", "title": "Fallback", "command": "fallback {input}" },
                { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
                wire("w3", "runsNext", ("lead", "then"), ("tests", "check")),
                wire("w_fallback", "runsNext", ("tests", "no"), ("fallback", "run")),
                { "id": "w_retry", "kind": "runsNext", "from": { "node": "tests", "port": "no" }, "to": { "node": "lead", "port": "start" }, "retry": 1 },
                wire("w_then", "runsNext", ("tests", "then"), ("cmd", "run")),
                wire("w_report", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
        assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        setup.build = Arc::new(move |args, n| {
            assert_eq!(args["op"], "test");
            match (n, second_passes) {
                (1, _) => (false, "ATTEMPT_1_FAIL".into()),
                (_, true) => (true, "ATTEMPT_2_PASS".into()),
                (_, false) => (false, "ATTEMPT_2_FINAL_FAIL".into()),
            }
        });
        let mut h = Harness::start(setup);
        h.prompt("Implement and test.");
        let outcome = h.until_finished(1);
        if second_passes {
            assert_eq!(outcome, RunOutcome::Success, "{:#?}", h.flow());
        } else {
            assert!(matches!(outcome, RunOutcome::Failure(_)), "{:#?}", h.flow());
        }

        assert_eq!(h.build.lock().unwrap().len(), 2, "tests should run twice");
        let bash_cmds: Vec<String> =
            h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap_or_default().to_owned()).collect();
        let records: Vec<&String> = bash_cmds.iter().filter(|cmd| cmd.starts_with("record ")).collect();
        let fallbacks: Vec<&String> = bash_cmds.iter().filter(|cmd| cmd.starts_with("fallback ")).collect();
        let expected = if second_passes { "ATTEMPT_2_PASS" } else { "ATTEMPT_2_FINAL_FAIL" };
        assert_eq!(records.len(), 1, "RunTests.then must run once (second_passes={second_passes}): {bash_cmds:?}");
        assert!(
            records[0].contains(expected) && !records[0].contains("ATTEMPT_1_FAIL"),
            "RunTests.then must receive only Attempt 2's output: {records:?}"
        );
        if second_passes {
            assert!(fallbacks.is_empty(), "fallback on RunTests.no must not run when retry passes: {bash_cmds:?}");
        } else {
            assert_eq!(fallbacks.len(), 1, "fallback on RunTests.no must run once when retries exhaust: {bash_cmds:?}");
            assert!(
                fallbacks[0].contains("ATTEMPT_2_FINAL_FAIL") && !fallbacks[0].contains("ATTEMPT_1_FAIL"),
                "fallback must receive Attempt 2's final failing output: {fallbacks:?}"
            );
        }
        let pulses = |wire_id: &str| h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Wire { wire, .. } if &**wire == wire_id)).count();
        assert_eq!(pulses("w_then"), 1, "RunTests.then must pulse once");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #921: A retry back-edge targeting an earlier non-entry agent (`coder_a`)
/// from a later agent's continuation (`coder_b`, both non-isolated inline and
/// isolated post-merge `sync_tool`) must not double-fire `RunTests.then`.
#[test]
fn outer_agent_retry_from_continuation_does_not_double_fire_run_tests_then() {
    for own_worktree in [false, true] {
        let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
            if is_summary(ctx) {
                return answer("Summary.");
            }
            if !has_tool(ctx, "yield") {
                return answer("Start pipeline.");
            }
            tool("yield", json!({ "result": format!("{} done", me(ctx)) }))
        };
        let flow = small_flow(
            &format!("Outer retry own_worktree={own_worktree}"),
            json!([
                { "id": "p", "at": [0, 0], "kind": "onPrompt" },
                { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Starts pipeline." },
                { "id": "a", "at": [0, 0], "kind": "agent", "role": "CoderA", "model": "anthropic/claude-opus-5-5", "purpose": "First step." },
                {
                    "id": "b",
                    "at": [0, 0],
                    "kind": "agent",
                    "role": "CoderB",
                    "model": "anthropic/claude-opus-5-5",
                    "limits": { "ownWorktree": own_worktree },
                    "purpose": "Second step."
                },
                { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Run tests" },
                { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
                report_node("r", "always", json!([])),
            ]),
            json!([
                wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
                wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
                wire("w3", "runsNext", ("lead", "then"), ("a", "start")),
                wire("w4", "results", ("lead", "result"), ("a", "inputs")),
                wire("w5", "runsNext", ("a", "then"), ("b", "start")),
                wire("w6", "results", ("a", "result"), ("b", "inputs")),
                wire("w7", "runsNext", ("b", "then"), ("tests", "check")),
                { "id": "w_retry", "kind": "runsNext", "from": { "node": "tests", "port": "no" }, "to": { "node": "a", "port": "start" }, "retry": 1 },
                wire("w_then", "runsNext", ("tests", "then"), ("cmd", "run")),
                wire("w_report", "runsNext", ("cmd", "then"), ("r", "report")),
            ]),
        );
        let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
        assert!(errs.is_empty(), "flow validation errors (own_worktree={own_worktree}): {errs:#?}");

        let dir = flows_dir();
        let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
        setup.mcp = false;
        setup.build = Arc::new(|args, n| {
            assert_eq!(args["op"], "test");
            match n {
                1 => (false, "ATTEMPT_1_FAIL".into()),
                _ => (true, "ATTEMPT_2_PASS".into()),
            }
        });
        let mut h = Harness::start(setup);
        h.prompt("Run pipeline.");
        assert_eq!(h.until_finished(1), RunOutcome::Success, "own_worktree={own_worktree}: {:#?}", h.flow());

        assert_eq!(h.build.lock().unwrap().len(), 2, "tests should run twice");
        let bash_cmds: Vec<String> =
            h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap_or_default().to_owned()).collect();
        assert_eq!(bash_cmds.len(), 1, "RunTests.then must run once (own_worktree={own_worktree}): {bash_cmds:?}");
        assert!(
            bash_cmds[0].starts_with("record ") && bash_cmds[0].contains("ATTEMPT_2_PASS") && !bash_cmds[0].contains("ATTEMPT_1_FAIL"),
            "RunTests.then must receive only Attempt 2's passing output: {bash_cmds:?}"
        );
        let pulses = |wire_id: &str| h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Wire { wire, .. } if &**wire == wire_id)).count();
        assert_eq!(pulses("w_then"), 1, "RunTests.then must pulse once");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Issue #921: A retry back-edge nested deeper in a continuation chain
/// (`Coder -> RunTests -> Branch -> no(retry) -> Coder`) must unwind every
/// enclosing `cont_fire` frame on Attempt 1 so `RunTests.then` does not fire
/// with Attempt 1's stale payload.
#[test]
fn nested_cont_retry_unwinds_enclosing_run_tests_then() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            return answer("Hand off to coder.");
        }
        let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
        tool("yield", json!({ "result": format!("coder attempt {}", retries + 1) }))
    };
    let flow = small_flow(
        "Nested cont retry unwind",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Starts coder." },
            { "id": "coder", "at": [0, 0], "kind": "agent", "role": "Coder", "model": "anthropic/claude-opus-5-5", "purpose": "Writes code." },
            { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Run tests" },
            { "id": "chk", "at": [0, 0], "kind": "branch", "condition": { "type": "contains", "text": "ALL_GREEN" } },
            { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Record", "command": "record {input}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("coder", "start")),
            wire("w4", "results", ("lead", "result"), ("coder", "inputs")),
            wire("w5", "runsNext", ("coder", "then"), ("tests", "check")),
            wire("w6", "runsNext", ("tests", "yes"), ("chk", "check")),
            { "id": "w_retry", "kind": "runsNext", "from": { "node": "chk", "port": "no" }, "to": { "node": "coder", "port": "start" }, "retry": 1 },
            wire("w_then", "runsNext", ("tests", "then"), ("cmd", "run")),
            wire("w_report", "runsNext", ("cmd", "then"), ("r", "report")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    setup.build = Arc::new(|args, n| {
        assert_eq!(args["op"], "test");
        match n {
            1 => (true, "ATTEMPT_1_PARTIAL".into()),
            _ => (true, "ATTEMPT_2_ALL_GREEN".into()),
        }
    });
    let mut h = Harness::start(setup);
    h.prompt("Run nested check.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert_eq!(h.build.lock().unwrap().len(), 2, "tests should run twice");
    let bash_cmds: Vec<String> =
        h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap_or_default().to_owned()).collect();
    assert_eq!(bash_cmds.len(), 1, "RunTests.then must run once after nested retry unwinds: {bash_cmds:?}");
    assert!(
        bash_cmds[0].contains("ATTEMPT_2_ALL_GREEN") && !bash_cmds[0].contains("ATTEMPT_1_PARTIAL"),
        "RunTests.then must receive only Attempt 2's output: {bash_cmds:?}"
    );
    let pulses = |wire_id: &str| h.flow().iter().filter(|ev| matches!(ev, FlowEvent::Wire { wire, .. } if &**wire == wire_id)).count();
    assert_eq!(pulses("w_then"), 1, "RunTests.then must pulse once");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #915: sending a new prompt while an entry-mode flow's post-entry node
/// is still running must queue the prompt until Run 1 settles rather than
/// overlapping or orphaning Run 1, then automatically start Run 2 once Run 1
/// finishes.
#[test]
fn entry_post_run_queues_follow_up_prompt_until_first_run_settles() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let last = user_texts(ctx).last().cloned().unwrap_or_default();
        answer(&format!("Lead handled: {last}"))
    };
    let flow = small_flow(
        "Entry post cmd",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads." },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Post check", "command": "post {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("c", "run")),
            wire("w4", "runsNext", ("c", "then"), ("r", "report")),
        ]),
    );
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    setup.bash = Arc::new(move |_args, n| {
        if n == 1
            && let Some(tx) = entered.lock().unwrap().take()
        {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        (true, format!("post ok #{n}"))
    });
    let mut h = Harness::start(setup);
    h.prompt("first");
    h.until("entry agent finished", |event| matches!(event, Event::Status(Status::Done)));
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("Run 1 post-entry command started");

    // While Run 1's post-entry node is running, Prompt 2 must queue instead of
    // starting an overlapping run.
    h.prompt("second");
    let deferred = h.until("Prompt 2 deferred to next run", |event| matches!(event, Event::Deferred(_)));
    assert!(matches!(&deferred, Event::Deferred(Deferred::NextRun { text }) if text == "second"), "{deferred:?}");
    let starts_before = h.flow().iter().filter(|event| matches!(event, FlowEvent::RunStarted { .. })).count();
    let finishes_before = h.flow().iter().filter(|event| matches!(event, FlowEvent::RunFinished { .. })).count();
    assert_eq!((starts_before, finishes_before), (1, 0), "Run 2 must not start while Run 1 post-entry is active");
    assert!(
        !h.requests().iter().any(|ctx| user_texts(ctx).iter().any(|text| text.contains("second"))),
        "Prompt 2 must not reach the model before Run 1 settles"
    );

    // Releasing Run 1's post-entry step must settle Run 1 and automatically
    // wake the loop to run Prompt 2 as Run 2.
    release_tx.send(()).unwrap();
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    let lifecycle: Vec<(&str, String)> = h
        .flow()
        .into_iter()
        .filter_map(|event| match event {
            FlowEvent::RunStarted { run, .. } => Some(("start", run.to_string())),
            FlowEvent::RunFinished { run, outcome, .. } => {
                assert_eq!(outcome, RunOutcome::Success);
                Some(("finish", run.to_string()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(lifecycle.len(), 4, "{lifecycle:?}");
    assert_eq!(lifecycle[0].0, "start");
    assert_eq!(lifecycle[1], ("finish", lifecycle[0].1.clone()), "Run 1 must finish before Run 2 starts: {lifecycle:?}");
    assert_eq!(lifecycle[2].0, "start");
    assert_ne!(lifecycle[0].1, lifecycle[2].1, "Run 2 must have its own run id");
    assert_eq!(lifecycle[3], ("finish", lifecycle[2].1.clone()));

    let commands: Vec<String> = h.bash.lock().unwrap().iter().map(|(args, _)| args["command"].as_str().unwrap().to_owned()).collect();
    assert_eq!(commands.len(), 2, "{commands:?}");
    assert!(commands[0].contains("first") && commands[1].contains("second"), "{commands:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #915: queueing `SetFlow` and a new prompt while an entry-mode flow's
/// post-entry agent is running must not mutate Flow 1 mid-run; Flow 2 installs
/// only after Run 1 finishes, and then Prompt 2 runs on Flow 2.
#[test]
fn entry_post_run_defers_set_flow_and_prompt_without_mutating_active_run() {
    let (post_entered_tx, post_entered_rx) = std::sync::mpsc::channel();
    let (post_release_tx, post_release_rx) = std::sync::mpsc::channel();
    let post_entered = Mutex::new(Some(post_entered_tx));
    let post_release = Mutex::new(Some(post_release_rx));

    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if has_tool(ctx, "yield") {
            if let Some(tx) = post_entered.lock().unwrap().take() {
                let _ = tx.send(());
                if let Some(rx) = post_release.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(10));
                }
            }
            return tool("yield", json!({ "result": "Post worker done." }));
        }
        let last = user_texts(ctx).last().cloned().unwrap_or_default();
        answer(&format!("Lead answered: {last}"))
    };
    let flow1 = small_flow(
        "Flow One",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Flow One lead." },
            { "id": "post", "at": [0, 0], "kind": "agent", "role": "PostWorker", "model": "anthropic/claude-opus-5-5", "purpose": "Runs after lead." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("post", "start")),
            wire("w4", "results", ("lead", "result"), ("post", "inputs")),
            wire("w5", "runsNext", ("post", "then"), ("r", "report")),
        ]),
    );
    let flow2 = small_flow(
        "Flow Two Next",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Flow Two solo instructions." },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("r", "report")),
        ]),
    );

    let dir = flows_dir();
    let flow1_path = write_flow(&dir, &flow1);
    let flow2_path = write_flow(&dir, &flow2);
    let mut setup = Setup::new(FlowChoice::File(flow1_path), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);

    h.prompt("first");
    h.until("entry done", |event| matches!(event, Event::Status(Status::Done)));
    post_entered_rx.recv_timeout(Duration::from_secs(10)).expect("Run 1 post-entry worker started");

    // Queue a flow switch AND a follow-up prompt while PostWorker still runs.
    h.send(Command::SetFlow { flow: FlowChoice::File(flow2_path) });
    h.until("deferred flow notice", |event| {
        matches!(
            event,
            Event::ItemAdded(Item::Notice { level: NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Flow Two Next’ after this turn."
        )
    });
    h.prompt("second");
    h.until("Prompt 2 deferred", |event| matches!(event, Event::Deferred(Deferred::NextRun { text }) if text == "second"));

    assert!(
        !h.flow().iter().any(|event| matches!(event, FlowEvent::Loaded { name, .. } if name == "Flow Two Next")),
        "Flow Two Next must not load while Run 1's post-entry worker still runs"
    );
    assert_eq!(
        h.flow().iter().filter(|event| matches!(event, FlowEvent::RunStarted { .. })).count(),
        1,
        "Run 2 must not start before Run 1 settles"
    );

    post_release_tx.send(()).unwrap();
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());

    let events = h.flow();
    let idx = |pred: &dyn Fn(&FlowEvent) -> bool| events.iter().position(pred).expect("expected flow event");
    let r1_start = idx(&|e| matches!(e, FlowEvent::RunStarted { .. }));
    let r1_finish = idx(&|e| matches!(e, FlowEvent::RunFinished { .. }));
    let f2_loaded = idx(&|e| matches!(e, FlowEvent::Loaded { name, .. } if name == "Flow Two Next"));
    let r2_start = events.iter().rposition(|e| matches!(e, FlowEvent::RunStarted { .. })).unwrap();
    let r2_finish = events.iter().rposition(|e| matches!(e, FlowEvent::RunFinished { .. })).unwrap();
    assert!(
        r1_start < r1_finish && r1_finish < f2_loaded && f2_loaded < r2_start && r2_start < r2_finish,
        "expected Run 1 finish -> Flow Two load -> Run 2 start/finish, got: {events:#?}"
    );

    let second_req = h
        .requests()
        .into_iter()
        .find(|ctx| !has_tool(ctx, "yield") && !is_summary(ctx) && user_texts(ctx).iter().any(|text| text.contains("second")))
        .expect("Prompt 2 ran on Flow Two Next");
    assert!(
        second_req.system.iter().any(|block| block.contains("Flow Two solo instructions.")),
        "Prompt 2 must run with Flow Two Next instructions: {:?}",
        second_req.system
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #915: `Command::Fire` arriving while an entry-mode flow's post-entry
/// step is still running must queue until Run 1 settles rather than starting an
/// overlapping run.
#[test]
fn entry_post_run_queues_fire_trigger_until_first_run_settles() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        answer("Entry done.")
    };
    let flow = small_flow(
        "Entry post fire",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "s", "at": [0, 0], "kind": "onFileSave", "pattern": "**/*.rs" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads." },
            { "id": "c1", "at": [0, 0], "kind": "runCommand", "title": "Post entry", "command": "post-entry {task}" },
            { "id": "c2", "at": [0, 0], "kind": "runCommand", "title": "On save", "command": "on-save {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("c1", "run")),
            wire("w4", "runsNext", ("c1", "then"), ("r", "report")),
            wire("w5", "runsNext", ("s", "then"), ("c2", "run")),
            wire("w6", "runsNext", ("c2", "then"), ("r", "report")),
        ]),
    );
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    setup.bash = Arc::new(move |args, _| {
        let cmd = args["command"].as_str().unwrap_or("");
        if cmd.starts_with("post-entry")
            && let Some(tx) = entered.lock().unwrap().take()
        {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        (true, format!("ran {cmd}"))
    });
    let mut h = Harness::start(setup);
    h.prompt("build");
    h.until("entry done", |event| matches!(event, Event::Status(Status::Done)));
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("Run 1 post-entry command started");

    // Fire the file-save trigger while Run 1's post-entry command is still active.
    h.send(Command::Fire {
        trigger: "s".into(),
        payload: TriggerPayload { text: "lib.rs".into(), files: vec!["src/lib.rs".into()], data: None },
    });
    // Send a prompt behind it so we have a deterministic synchronization event
    // proving the idle loop already processed `Command::Fire` before release.
    h.prompt("after");
    h.until("after deferred", |event| matches!(event, Event::Deferred(Deferred::NextRun { text }) if text == "after"));
    assert_eq!(
        h.flow().iter().filter(|event| matches!(event, FlowEvent::RunStarted { .. })).count(),
        1,
        "Command::Fire must not start while Run 1 post-entry is active"
    );
    assert!(
        !h.bash.lock().unwrap().iter().any(|(args, _)| args["command"].as_str().unwrap_or("").starts_with("on-save")),
        "on-save trigger must not run concurrently with Run 1"
    );

    release_tx.send(()).unwrap();
    assert_eq!(h.until_finished(3), RunOutcome::Success, "{:#?}", h.flow());

    // Run 1 (prompt), Run 2 (queued prompt "after"), Run 3 (queued fire "s")
    // must execute strictly sequentially without overlap.
    let mut open: Option<String> = None;
    let mut triggers = Vec::new();
    for event in h.flow() {
        match event {
            FlowEvent::RunStarted { run, trigger, .. } => {
                assert!(open.is_none(), "overlapping run {run} started while {open:?} still active");
                open = Some(run.to_string());
                triggers.push(trigger.to_string());
            }
            FlowEvent::RunFinished { run, outcome, .. } => {
                assert_eq!(open.as_deref(), Some(&*run), "unexpected finish for {run}");
                assert_eq!(outcome, RunOutcome::Success);
                open = None;
            }
            _ => {}
        }
    }
    assert!(open.is_none());
    assert_eq!(triggers, ["p", "p", "s"]);
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #915: `Command::Cancel` during an entry-mode flow's post-entry step
/// stops Run 1 cleanly, withdraws pending approvals, flushes queued prompts
/// without starting Run 2, and leaves the session ready for a subsequent prompt.
#[test]
fn entry_post_run_cancel_stops_active_post_entry_node_cleanly() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let last = user_texts(ctx).last().cloned().unwrap_or_default();
        answer(&format!("Lead answered: {last}"))
    };
    let flow = small_flow(
        "Entry post cancel",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Leads." },
            { "id": "k", "at": [0, 0], "kind": "askMeFirst", "question": "Deploy build?" },
            { "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Deploy", "command": "deploy {task}" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("k", "ask")),
            wire("w4", "runsNext", ("k", "approved"), ("c", "run")),
            wire("w5", "runsNext", ("c", "then"), ("r", "report")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);

    h.prompt("first");
    h.until("entry done", |event| matches!(event, Event::Status(Status::Done)));
    let Event::ApprovalRequested(ask) = h.until("post-entry AskMeFirst", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    assert_eq!(ask.title, "Deploy build?");

    // Queue Prompt 2 while waiting on post-entry AskMeFirst, then press Stop.
    h.prompt("queued-before-stop");
    h.until("Prompt 2 deferred", |event| matches!(event, Event::Deferred(Deferred::NextRun { text }) if text == "queued-before-stop"));
    h.send(Command::Cancel);

    h.until("AskMeFirst withdrawn", |event| matches!(event, Event::ApprovalResolved { id } if *id == ask.id));
    assert_eq!(h.until_finished(1), RunOutcome::Stopped, "{:#?}", h.flow());
    assert!(
        h.seen.iter().any(|event| matches!(event, Event::Deferred(Deferred::Unread { messages: 1 }))),
        "Cancel must flush queued prompts as unread rather than running them"
    );
    assert!(h.bash.lock().unwrap().is_empty(), "Deploy command must not run after Cancel");

    // A fresh prompt after Cancel starts Run 2 cleanly and succeeds once approved.
    h.prompt("fresh");
    let Event::ApprovalRequested(ask2) =
        h.until("second AskMeFirst", |event| matches!(event, Event::ApprovalRequested(a) if a.id != ask.id))
    else {
        unreachable!()
    };
    h.send(Command::Respond { approval: ask2.id.clone(), option: "approve".into() });
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(h.bash.lock().unwrap().len(), 1, "Deploy command ran once for the approved run");
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #918: a valid `max_depth: 0` entry-mode flow (`OnPrompt -> Lead ->
/// RunCommand -> ReportToYou`) runs without a subagent spawner, completes
/// cleanly, and leaves the session ready to switch flows and take more prompts.
#[test]
fn max_depth_zero_entry_flow_runs_and_switches_cleanly() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if user_texts(ctx).iter().any(|text| text.contains("after switch")) {
            return answer("Switched reply.");
        }
        answer("Lead finished without nesting.")
    };
    let mut flow = small_flow(
        "Solo lead depth zero",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Answers directly." },
            { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Check", "command": "echo ok" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("lead", "then"), ("cmd", "run")),
            wire("w4", "results", ("lead", "result"), ("r", "results")),
            wire("w5", "runsNext", ("cmd", "then"), ("r", "report")),
            wire("w6", "results", ("cmd", "output"), ("r", "results")),
        ]),
    );
    flow.limits.max_depth = 0;
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "max_depth: 0 entry flow must validate cleanly: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.until("flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Solo lead depth zero"));

    h.prompt("Check the build.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    assert_eq!(h.bash.lock().unwrap().len(), 1, "post-entry RunCommand must execute");
    let lead_req = h.requests().into_iter().find(|ctx| !is_summary(ctx)).expect("lead request sent");
    assert!(!has_tool(&lead_req, "task"), "entry lead with max_depth: 0 must not receive task tool");
    assert!(
        h.notices().iter().any(|notice| notice.starts_with("Report · Solo lead depth zero — succeeded")),
        "expected entry report notice: {:#?}",
        h.notices()
    );

    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until(
        "immediate switch to built-in",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
    assert!(
        !h.notices().iter().any(|notice| notice.contains("Will switch")),
        "SetFlow must apply immediately after settled max_depth: 0 run: {:#?}",
        h.notices()
    );

    h.prompt("after switch");
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #918: a valid `max_depth: 0` tool-only conductor flow (`OnPrompt ->
/// RunCommand -> ReportToYou` and `OnFileSave -> RunTests`) runs both prompt
/// and file-save triggers cleanly without a spawner, and leaves the session
/// unbricked for subsequent `SetFlow` and prompts.
#[test]
fn max_depth_zero_tool_only_conductor_flow_runs_and_switches_cleanly() {
    let mut flow = small_flow(
        "Tool only depth zero",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "save", "at": [0, 0], "kind": "onFileSave", "pattern": "*.rs" },
            { "id": "cmd", "at": [0, 0], "kind": "runCommand", "title": "Echo", "command": "echo hi" },
            { "id": "tests", "at": [0, 0], "kind": "runTests", "title": "Tests", "command": "cargo test" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("cmd", "run")),
            wire("w2", "runsNext", ("cmd", "then"), ("r", "report")),
            wire("w3", "results", ("cmd", "output"), ("r", "results")),
            wire("w4", "runsNext", ("save", "then"), ("tests", "check")),
            wire("w5", "runsNext", ("tests", "yes"), ("r", "report")),
            wire("w6", "results", ("tests", "output"), ("r", "results")),
        ]),
    );
    flow.limits.max_depth = 0;
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "max_depth: 0 tool-only flow must validate cleanly: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), |ctx| {
        if is_summary(ctx) { answer("Tool run summary.") } else { answer("Default team reply.") }
    });
    setup.mcp = false;
    let mut h = Harness::start(setup);
    h.until("flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Tool only depth zero"));

    h.prompt("Run the command.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());
    h.until("conductor done", |event| matches!(event, Event::Status(Status::Done)));
    assert_eq!(h.bash.lock().unwrap().len(), 1, "OnPrompt RunCommand must execute");

    h.send(Command::Fire {
        trigger: "save".into(),
        payload: TriggerPayload { text: "Saved lib.rs".into(), files: vec![PathBuf::from("src/lib.rs")], data: None },
    });
    assert_eq!(h.until_finished(2), RunOutcome::Success, "{:#?}", h.flow());
    h.until("fire run done", |event| matches!(event, Event::Status(Status::Done)));
    assert_eq!(h.build.lock().unwrap().len(), 1, "OnFileSave RunTests must execute");

    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until(
        "immediate switch to built-in",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
    assert!(
        !h.notices().iter().any(|notice| notice.contains("Will switch")),
        "SetFlow must apply immediately after settled tool-only run: {:#?}",
        h.notices()
    );

    h.prompt("Hello after switch");
    assert_eq!(h.until_finished(3), RunOutcome::Success, "{:#?}", h.flow());
    let _ = std::fs::remove_dir_all(dir);
}

/// Issue #939: Continuation retries (`cont_retry` / `rerun`) must accumulate
/// subagent token and USD cost usage monotonically across attempts in
/// `Registry` (`Event::Subagents`) and `Event::Worker`, instead of overwriting
/// Attempt 1's usage when the fresh `Agent::child` starts counting from zero.
#[test]
fn continuation_retry_accumulates_subagent_usage_across_attempts() {
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        if !has_tool(ctx, "yield") {
            return match results(ctx).is_empty() {
                true => tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": true,
                        "tasks": [{ "name": "Worker", "agent": "worker", "task": "Fix the failing tests." }],
                    }),
                ),
                false => answer("Worker fixed the tests."),
            };
        }
        let name = me(ctx);
        if name.starts_with("Worker") {
            let retries = user_texts(ctx).iter().filter(|text| text.contains("said no after your change")).count();
            // Attempt 1 takes 2 model requests (bash + yield); Attempts 2 and 3
            // each take 1 model request (yield) -> 4 requests total.
            if retries == 0 && results(ctx).is_empty() {
                return tool("bash", json!({ "command": "echo draft" }));
            }
            return tool("yield", json!({ "result": format!("attempt {}", retries + 1) }));
        }
        panic!("unexpected agent: {name}");
    };
    let flow = small_flow(
        "Retry usage accounting",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            { "id": "lead", "at": [0, 0], "kind": "teamLead", "role": "Lead", "model": "anthropic/claude-opus-5-5", "purpose": "Delegates to Worker." },
            { "id": "w", "at": [0, 0], "kind": "agent", "role": "Worker", "model": "anthropic/claude-opus-5-5", "tools": { "builtin": ["terminal"] }, "purpose": "Fixes tests." },
            { "id": "t", "at": [0, 0], "kind": "runTests", "title": "Tests pass?", "command": "cargo test" },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("w", "task")),
            wire("w4", "runsNext", ("w", "then"), ("t", "check")),
            { "id": "w5", "kind": "runsNext", "from": { "node": "t", "port": "no" }, "to": { "node": "w", "port": "start" }, "retry": 2 },
            wire("w6", "runsNext", ("t", "yes"), ("r", "report")),
            wire("w7", "results", ("lead", "result"), ("r", "results")),
        ]),
    );
    let errs: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errs.is_empty(), "flow validation errors: {errs:#?}");

    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.mcp = false;
    setup.build = Arc::new(|_args, n| match n {
        1 | 2 => (false, format!("test failed on run {n}")),
        _ => (true, "all tests passed".into()),
    });
    let mut h = Harness::start(setup);
    h.prompt("Make the tests pass.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    let worker_requests = h.requests().into_iter().filter(|ctx| me(ctx).starts_with("Worker")).count();
    assert_eq!(worker_requests, 4, "Attempt 1 (2 requests) + Attempt 2 (1) + Attempt 3 (1)");

    // Each Scripted reply reports 1000 input tokens, 200 output tokens, and
    // $0.006 USD (`(1000 * 3.0 + 200 * 15.0) / 1e6`).
    let subagent_snapshots: Vec<(u64, u64, f64)> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Subagents(list) => list
                .iter()
                .find(|s| s.id.starts_with("Worker"))
                .map(|s| (s.usage.input_tokens, s.usage.output_tokens, s.usage.cost_usd.unwrap_or(0.0))),
            _ => None,
        })
        .collect();
    assert!(!subagent_snapshots.is_empty(), "expected Event::Subagents snapshots for Worker");
    for pair in subagent_snapshots.windows(2) {
        assert!(
            pair[1].0 >= pair[0].0 && pair[1].1 >= pair[0].1 && pair[1].2 + 1e-12 >= pair[0].2,
            "Event::Subagents usage regressed across retry: {:?} -> {:?} (all: {subagent_snapshots:?})",
            pair[0],
            pair[1],
        );
    }
    let final_subagent = *subagent_snapshots.last().unwrap();
    assert_eq!(final_subagent.0, 4_000, "cumulative input tokens across 3 attempts: {subagent_snapshots:?}");
    assert_eq!(final_subagent.1, 800, "cumulative output tokens across 3 attempts: {subagent_snapshots:?}");
    assert!(
        (final_subagent.2 - 0.024).abs() < 1e-9,
        "cumulative USD cost across 3 attempts should be $0.024, got {} ({subagent_snapshots:?})",
        final_subagent.2
    );

    // Watched worker usage events also accumulate monotonically across retries.
    let worker_usage_events: Vec<(u64, u64, f64)> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Worker { agent, event } if agent.starts_with("Worker") => match &**event {
                Event::Usage(u) => Some((u.input_tokens, u.output_tokens, u.cost_usd.unwrap_or(0.0))),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(worker_usage_events.len(), 4, "one Event::Usage per model request: {worker_usage_events:?}");
    for pair in worker_usage_events.windows(2) {
        assert!(
            pair[1].0 >= pair[0].0 && pair[1].1 >= pair[0].1 && pair[1].2 + 1e-12 >= pair[0].2,
            "Event::Worker usage regressed across retry: {:?} -> {:?}",
            pair[0],
            pair[1],
        );
    }
    let final_worker = *worker_usage_events.last().unwrap();
    assert_eq!(final_worker.0, 4_000);
    assert_eq!(final_worker.1, 800);
    assert!((final_worker.2 - 0.024).abs() < 1e-9, "got {}", final_worker.2);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn delegated_task_spec_owns_combines_with_node_owns_without_broadening_e2e() {
    let script = move |ctx: &Context| -> (Vec<Content>, StopReason) {
        if is_summary(ctx) {
            return answer("Summary.");
        }
        let name = me(ctx);
        let res = results(ctx);
        match name.as_str() {
            "Broader" => match res.len() {
                // `spec.owns = ["src/**"]` must NOT broaden `node.owns = ["src/auth/**"]`!
                0 => tool("write", json!({ "path": "src/billing.rs", "content": "forbidden\n" })),
                1 => tool("write", json!({ "path": "src/auth/session.rs", "content": "pub fn session() {}\n" })),
                _ => tool("yield", json!({ "result": "BROADER_DONE" })),
            },
            "Narrower" => match res.len() {
                // `spec.owns = ["src/auth/login.rs"]` narrows `node.owns = ["src/auth/**"]`!
                0 => tool("write", json!({ "path": "src/auth/other.rs", "content": "forbidden\n" })),
                1 => tool("write", json!({ "path": "src/auth/login.rs", "content": "pub fn login() {}\n" })),
                _ => tool("yield", json!({ "result": "NARROWER_DONE" })),
            },
            "Disjoint" => match res.len() {
                // Disjoint `spec.owns = ["src/billing/**"]` vs `node.owns = ["src/auth/**"]`: both blocked!
                0 => tool("write", json!({ "path": "src/auth/blocked.rs", "content": "forbidden\n" })),
                1 => tool("write", json!({ "path": "src/billing/blocked.rs", "content": "forbidden\n" })),
                _ => tool("yield", json!({ "result": "DISJOINT_DONE" })),
            },
            _ => match res.len() {
                0 => tool(
                    "task",
                    json!({
                        "context": "Delegate with varying owns scopes",
                        "blocking": true,
                        "tasks": [
                            { "name": "Broader", "task": "broad attempt", "owns": ["src/**"] },
                            { "name": "Narrower", "task": "narrow scope", "owns": ["src/auth/login.rs"] },
                            { "name": "Disjoint", "task": "disjoint scope", "owns": ["src/billing/**"] }
                        ]
                    }),
                ),
                _ => {
                    assert!(
                        res[0].1.contains("BROADER_DONE") && res[0].1.contains("NARROWER_DONE") && res[0].1.contains("DISJOINT_DONE"),
                        "expected all three delegated children to complete, got: {:?}",
                        res[0]
                    );
                    answer("LEAD_DONE")
                }
            },
        }
    };
    let flow = small_flow(
        "Lead Delegating Narrowed Owns",
        json!([
            { "id": "p", "at": [0, 0], "kind": "onPrompt" },
            {
                "id": "lead",
                "at": [0, 0],
                "kind": "teamLead",
                "role": "Lead",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": [] },
                "purpose": "Delegates scoped work."
            },
            {
                "id": "w",
                "at": [0, 0],
                "kind": "agent",
                "role": "AuthWorker",
                "model": "anthropic/claude-opus-5-5",
                "tools": { "builtin": ["editFiles"] },
                "limits": { "copies": 4, "ownWorktree": true, "owns": ["src/auth/**"] },
                "purpose": "Edits auth subsystem."
            },
            report_node("r", "always", json!([])),
        ]),
        json!([
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "handsWorkTo", ("lead", "hands"), ("w", "task")),
            wire("w4", "runsNext", ("lead", "then"), ("r", "report")),
            wire("w5", "results", ("lead", "result"), ("r", "results")),
        ]),
    );
    let dir = flows_dir();
    let mut setup = Setup::new(FlowChoice::File(write_flow(&dir, &flow)), script);
    setup.real_tools = Some(crate::tools::waiting::testing::FAST);
    setup.mcp = false;
    let mut h = Harness::start(setup);
    let project = h.dir.join("project");

    h.prompt("Run scoped workers.");
    assert_eq!(h.until_finished(1), RunOutcome::Success, "{:#?}", h.flow());

    assert!(!project.join("src/billing.rs").exists(), "spec.owns must never broaden node.owns");
    assert!(!project.join("src/auth/other.rs").exists(), "spec.owns must narrow node.owns");
    assert!(!project.join("src/auth/blocked.rs").exists(), "disjoint spec.owns must block node.owns paths");
    assert!(!project.join("src/billing/blocked.rs").exists(), "disjoint node.owns must block spec.owns paths");
    assert_eq!(std::fs::read_to_string(project.join("src/auth/session.rs")).unwrap().replace("\r\n", "\n"), "pub fn session() {}\n");
    assert_eq!(std::fs::read_to_string(project.join("src/auth/login.rs")).unwrap().replace("\r\n", "\n"), "pub fn login() {}\n");
    let _ = std::fs::remove_dir_all(dir);
}
