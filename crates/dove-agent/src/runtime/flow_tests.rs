//! Flock flows end to end: real sessions on a user's flow with a scripted
//! provider. Each agent's script reads only its own request (who it is from
//! its Flock prompt block, what happened from its tool results), so the
//! order threads run in can't change the outcome.

use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use dove_agent_model::{BudgetState, Command, Event, FlowChoice, FlowEvent, Session, StartOptions, Status};
use dove_llm::{
    Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Json, Message, Model,
    Pricing, Provider, Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions, Usage,
};
use serde_json::json;

use crate::{
    runtime::{Hooks, Overrides, RuntimeDeps, start_with},
    session::{SessionStore, title::TITLE_PROMPT},
    tools::{HostTool, ToolCx, ToolOutput, util},
};

type Script = dyn Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync;

/// Every request costs this much: 100 output tokens (the model's most) at
/// its output price; input is free. So a flow budget's estimate of a request
/// (its prompt at the input price, its output at the most it may write) is
/// its cost exactly.
const REQUEST_USD: f64 = 1.0;

struct FakeProvider {
    script: Box<Script>,
    requests: Mutex<Vec<Context>>,
}

impl Provider for FakeProvider {
    fn api(&self) -> Api {
        Api::AnthropicMessages
    }

    fn stream(&self, model: &Model, ctx: &Context, _: &StreamOptions, _: &ResolvedAuth, sink: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>) {
        let (content, stop_reason) = if ctx.system.first().is_some_and(|system| system == TITLE_PROMPT) {
            (vec![text("<title>Flow</title>")], StopReason::Stop)
        } else {
            self.requests.lock().unwrap().push(ctx.clone());
            (self.script)(ctx)
        };
        let mut usage = Usage { input: 100, output: 100, ..Usage::default() };
        dove_llm::price(model, &mut usage);
        let message = AssistantMessage {
            content,
            api: Api::AnthropicMessages,
            provider: "fake".into(),
            model: "m1".into(),
            usage,
            stop_reason,
            error_message: None,
            response_id: None,
            timestamp: crate::agent_loop::now_ms(),
        };
        let _ = sink(StreamEvent::Done(message));
    }
}

struct FakeCreds;

impl CredentialSource for FakeCreds {
    fn resolve(&self, provider: &str) -> anyhow::Result<Option<ResolvedAuth>> {
        Ok((provider == "fake").then(|| ResolvedAuth {
            kind: AuthKind::ApiKey,
            token: "k".into(),
            account_id: None,
            project_id: None,
            base_url: None,
            headers: Vec::new(),
            credential_id: None,
        }))
    }

    fn report_failure(&self, _: i64, _: ErrorClass) {}
}

/// The app's debugger, as dove hands it to the lead.
struct FakeDebug;

impl HostTool for FakeDebug {
    fn name(&self) -> &str {
        "debug"
    }

    fn description(&self) -> &str {
        "Debug a program."
    }

    fn parameters(&self) -> Json {
        json!({ "type": "object", "properties": {} })
    }

    fn run(&self, _: Json, _: &ToolCx) -> ToolOutput {
        util::ok("stopped at main")
    }
}

fn model() -> Model {
    Model {
        provider: "fake".into(),
        id: "m1".into(),
        name: "Fake One".into(),
        api: Api::AnthropicMessages,
        base_url: "http://fake.invalid".into(),
        context_window: 100_000,
        max_tokens: 100,
        images: false,
        thinking: None,
        pricing: Pricing { input: 0.0, output: REQUEST_USD * 10_000.0, cache_read: 0.0, cache_write: 0.0 },
        compat: Compat::default(),
        headers: Vec::new(),
    }
}

struct Harness {
    session: Session,
    events: smol::channel::Receiver<Event>,
    seen: Vec<Event>,
    provider: Arc<FakeProvider>,
    dir: PathBuf,
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dove-flow-e2e-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(dir.join("project")).unwrap();
    std::fs::create_dir_all(dir.join("agent")).unwrap();
    dir
}

impl Harness {
    fn start(dir: PathBuf, flow: Option<FlowChoice>, resume: Option<Arc<str>>, script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static) -> Self {
        let provider = Arc::new(FakeProvider { script: Box::new(script), requests: Mutex::new(Vec::new()) });
        let mut providers = Providers::default();
        providers.register(provider.clone());
        let agent_dir = dir.join("agent");
        // These tests spend whole budgets in a moment on purpose: the
        // spend guard (a quarter of the budget in five minutes) would ask
        // before the budget's own pause they are about.
        let config = agent_dir.join("config.json");
        if !config.exists() {
            std::fs::write(&config, r#"{"guards":{"off":["builtin/spend-velocity"]}}"#).unwrap();
        }
        let deps = RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(vec![model()])),
            creds: Arc::new(FakeCreds),
            sessions: Arc::new(SessionStore::open(&agent_dir).unwrap()),
            mcp: None,
            agent_dir,
            overrides: Overrides { host_tools: vec![Arc::new(FakeDebug)], ..Overrides::default() },
        };
        let options = StartOptions { cwd: dir.join("project"), model: None, resume, flow };
        let session = start_with(deps, options, Hooks::default()).unwrap();
        let events = session.events();
        Self { session, events, seen: Vec::new(), provider, dir }
    }

    fn send(&self, command: Command) {
        self.session.send(command).unwrap();
    }

    fn prompt(&self, text: &str) {
        self.send(Command::Prompt { text: text.into(), attachments: Vec::new() });
    }

    fn until(&mut self, what: &str, done: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let event = smol::block_on(smol::future::or(async { self.events.recv().await.ok() }, async {
                smol::Timer::after(left).await;
                None
            }));
            let Some(event) = event else { panic!("timed out waiting for {what}; saw {:#?}", self.seen) };
            self.seen.push(event.clone());
            if done(&event) {
                return event;
            }
        }
    }

    /// Ready (at start) or done with a turn.
    fn until_idle(&mut self) {
        self.until("idle", |event| matches!(event, Event::Status(Status::Idle | Status::Done | Status::Failed(_))));
    }

    fn requests_of(&self, name: &str) -> Vec<Context> {
        self.provider.requests.lock().unwrap().iter().filter(|ctx| me(ctx) == name).cloned().collect()
    }

    /// The tools `name` was given in its first request.
    fn tools_of(&self, name: &str) -> Vec<String> {
        let requests = self.requests_of(name);
        let first = requests.first().unwrap_or_else(|| panic!("{name} made no request"));
        first.tools.iter().map(|tool| tool.name.clone()).collect()
    }

    /// The last request of `name`.
    fn last_of(&self, name: &str) -> Context {
        self.requests_of(name).pop().unwrap_or_else(|| panic!("{name} made no request"))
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
                smol::Timer::after(Duration::from_secs(5)).await;
            },
        ));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(text: &str) -> Content {
    Content::Text { text: text.into(), text_signature: None }
}

fn call(name: &str, arguments: Json) -> Content {
    Content::ToolCall { id: format!("call-{}", uuid::Uuid::now_v7()), name: name.into(), arguments, thought_signature: None }
}

fn tool(name: &str, arguments: Json) -> (Vec<Content>, StopReason) {
    (vec![call(name, arguments)], StopReason::ToolUse)
}

fn say(words: &str) -> (Vec<Content>, StopReason) {
    (vec![text(words)], StopReason::Stop)
}

/// The agent's name, from its Flock prompt block (`You are @Researcher1`).
/// Every session's root is `Flock` here: roots of sessions running at once
/// in this process are `Flock-2`, `Flock-3`…
fn me(ctx: &Context) -> String {
    let name: String = ctx
        .system
        .iter()
        .find_map(|block| block.split("You are @").nth(1))
        .map(|rest| rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect())
        .unwrap_or_default();
    if name.strip_prefix("Flock-").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())) { "Flock".to_owned() } else { name }
}

/// (tool, text, is_error) of every tool result, in order.
fn results(ctx: &Context) -> Vec<(String, String, bool)> {
    ctx.messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some((result.tool_name.clone(), crate::agent_loop::text_of(&result.content), result.is_error)),
            _ => None,
        })
        .collect()
}

fn user_texts(ctx: &Context) -> Vec<String> {
    ctx.messages
        .iter()
        .filter_map(|message| match message {
            // The user's text, without the project digest opening the first.
            Message::User(user) => Some(crate::agent_loop::split_user_content(&user.content).0),
            _ => None,
        })
        .collect()
}

/// An agent node's JSON.
fn agent(id: &str, kind: &str, role: &str, purpose: &str, builtin: &[&str], copies: u16, budget_per_task: Option<f64>) -> Json {
    json!({
        "id": id, "at": [0, 0], "kind": kind, "role": role, "model": "", "purpose": purpose,
        "tools": { "builtin": builtin, "mcp": {} },
        "limits": { "copies": copies, "budgetPerTask": budget_per_task, "ownWorktree": false, "merge": null }
    })
}

fn wire(id: &str, kind: &str, from: (&str, &str), to: (&str, &str)) -> Json {
    json!({ "id": id, "kind": kind, "from": { "node": from.0, "port": from.1 }, "to": { "node": to.0, "port": to.1 } })
}

/// A flow file with `nodes` and `wires` (On prompt `p` and Report `rep`
/// added), valid as dove-flow judges it; its path.
fn flow_file(dir: &Path, name: &str, mut nodes: Vec<Json>, mut wires: Vec<Json>, limits: Json) -> PathBuf {
    nodes.insert(0, json!({ "id": "p", "at": [0, 0], "kind": "onPrompt" }));
    nodes.push(json!({ "id": "rep", "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" }));
    wires.push(wire("wp1", "runsNext", ("p", "then"), ("lead", "start")));
    wires.push(wire("wp2", "handsWorkTo", ("p", "task"), ("lead", "task")));
    wires.push(wire("wp3", "runsNext", ("lead", "then"), ("rep", "report")));
    let file = json!({
        "format": "dove-flow", "version": 1, "id": "0193c2e4-0000-7000-8000-00000000f10e", "name": name, "rev": 3,
        "limits": limits, "talk": "wired", "graph": { "nodes": nodes, "wires": wires }, "swarms": {}
    });
    let text = serde_json::to_string_pretty(&file).unwrap();
    let flow = dove_flow::parse(&text).unwrap();
    let errors: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errors.is_empty(), "the test flow is invalid: {errors:#?}");
    let path = dir.join(format!("{name}.dove-flow"));
    std::fs::write(&path, text).unwrap();
    path
}

/// Orchestrator → Researcher (Terminal) → Helper (→ Helper), Writer (Edit
/// files, Debugger), Checker (nothing); Researcher and Writer can talk.
fn team_flow(dir: &Path, max_depth: u8) -> PathBuf {
    let nodes = vec![
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &["terminal", "editFiles", "browser", "computer", "web"], 1, None),
        agent("res", "agent", "Researcher", "Looks things up.", &["terminal"], 1, None),
        agent("wri", "agent", "Writer", "Writes files.", &["editFiles", "debugger"], 1, None),
        agent("chk", "agent", "Checker", "Checks the work.", &[], 1, None),
        agent("hlp", "agent", "Helper", "Helps the researcher.", &[], 4, None),
    ];
    let wires = vec![
        wire("w1", "handsWorkTo", ("lead", "hands"), ("res", "task")),
        wire("w2", "handsWorkTo", ("lead", "hands"), ("wri", "task")),
        wire("w3", "handsWorkTo", ("lead", "hands"), ("chk", "task")),
        wire("w4", "handsWorkTo", ("res", "hands"), ("hlp", "task")),
        wire("w5", "handsWorkTo", ("hlp", "hands"), ("hlp", "task")),
        wire("w6", "canTalk", ("res", "talk"), ("wri", "talk")),
    ];
    flow_file(dir, "Team", nodes, wires, json!({ "budget": null, "maxAgents": 32, "maxDepth": max_depth }))
}

/// The scripts of the team flow's agents.
fn team(ctx: &Context) -> (Vec<Content>, StopReason) {
    let done = results(ctx);
    match me(ctx).as_str() {
        "Flock" => match done.len() {
            0 => tool("task", json!({ "context": "", "tasks": [{ "agent": "nobody", "task": "x" }] })),
            1 => tool(
                "task",
                json!({ "context": "", "blocking": true, "tasks": [
                    { "agent": "researcher", "task": "research", "name": "Researcher1" },
                    { "agent": "writer", "task": "write", "name": "Writer1" },
                    { "agent": "checker", "task": "check", "name": "Checker1" }
                ]}),
            ),
            _ => say("done"),
        },
        "Researcher1" => match done.len() {
            0 => tool("message", json!({ "to": "Checker1", "body": "psst" })),
            1 => tool("message", json!({ "to": "Writer1", "body": "notes for you" })),
            2 => tool("agents", json!({})),
            3 => tool("task", json!({ "context": "", "blocking": true, "tasks": [{ "task": "help", "name": "Helper1" }] })),
            _ => tool("yield", json!({ "result": "researched" })),
        },
        "Writer1" => match done.len() {
            0 => tool("inbox", json!({ "wait_seconds": 30 })),
            _ => tool("yield", json!({ "result": "written" })),
        },
        "Checker1" => match done.len() {
            0 => tool("lsp", json!({ "op": "rename", "path": "a.rs", "line": 1, "symbol": "x", "new_name": "y" })),
            _ => tool("yield", json!({ "result": "checked" })),
        },
        _ => tool("yield", json!({ "result": "helped" })),
    }
}

#[test]
fn a_teams_agents_hand_work_only_to_their_children_with_their_grants_and_talk_only_over_wires() {
    let dir = scratch();
    let path = team_flow(&dir, 2);
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, team);
    let loaded = h.until("the flow", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(matches!(&loaded, Event::Flow(FlowEvent::Loaded { name, rev: 3, .. }) if name == "Team"), "{loaded:?}");
    h.until_idle();
    h.prompt("go");
    h.until_idle();

    // The lead's `task` lists exactly its children, by purpose, and refuses others.
    let lead = h.last_of("Flock");
    let task = lead.tools.iter().find(|tool| tool.name == "task").unwrap();
    assert!(
        task.description.ends_with(
            "# Agents you can hand work to\n- `researcher` (read-only): Looks things up.\n- `writer`: Writes files.\n\
             - `checker` (read-only): Checks the work."
        ),
        "{}",
        task.description
    );
    let lead_results = results(&lead);
    assert_eq!(
        lead_results[0],
        (
            "task".to_owned(),
            "tasks[0].agent `nobody` isn't one you can hand work to; use one of `researcher`, `writer`, `checker`.".to_owned(),
            true
        )
    );
    let system = &lead.system[1];
    assert!(system.contains(crate::prompt::system::AGENTS) && !system.contains("`runner`"), "a flow's lead isn't told about runners");

    // Every agent lists the lead's tools (the prompt cache is shared), then
    // its `yield`; grants are enforced when a tool is called (`tools/gateway.rs`).
    let mut listed: Vec<String> = lead.tools.iter().map(|tool| tool.name.clone()).collect();
    listed.push("yield".to_owned());
    for helper in ["Researcher1", "Writer1", "Checker1", "Helper1"] {
        assert_eq!(h.tools_of(helper), listed, "{helper}");
    }
    assert!(listed.iter().any(|name| name == "message"), "a team flow lists Flock's coordination tools: {listed:?}");
    let renamed = &results(&h.last_of("Checker1"))[0];
    assert!(renamed.2, "a rename without Edit files is refused");
    assert!(renamed.1.starts_with("You can't change files: this agent's Flock flow doesn't give it Edit files"), "{}", renamed.1);

    // Talk: Checker isn't wired to Researcher; Writer is.
    let research = results(&h.last_of("Researcher1"));
    assert!(research[0].2, "{research:?}");
    assert!(research[0].1.starts_with("@Checker1 isn't someone you can talk to in this flow. You can reach: @parent"), "{}", research[0].1);
    assert!(research[0].1.contains("@Writer1") && !research[0].1.contains("@Checker1,"), "{}", research[0].1);
    assert!(!research[1].2, "a can-talk pair delivers: {}", research[1].1);
    assert!(research[2].1.contains("@Writer1") && !research[2].1.contains("@Checker1"), "the roster lists only reachable agents: {}", research[2].1);
    let writer_saw = results(&h.last_of("Writer1"));
    assert!(writer_saw[0].1.contains("notes for you"), "{writer_saw:?}");
    // The Helper got its work through the one-child default.
    assert!(user_texts(&h.requests_of("Helper1")[0]).iter().any(|text| text.contains("help")));

    // Subagents are bound to their nodes.
    let nodes: Vec<(String, Option<String>)> = h
        .seen
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Subagents(list) => Some(list.iter().map(|agent| (agent.id.to_string(), agent.node.as_deref().map(str::to_owned))).collect()),
            _ => None,
        })
        .unwrap();
    assert!(nodes.contains(&("Researcher1".into(), Some("res".into()))) && nodes.contains(&("Helper1".into(), Some("hlp".into()))), "{nodes:?}");
}

#[test]
fn a_deeper_flow_lets_the_helper_hand_work_on() {
    let dir = scratch();
    let path = team_flow(&dir, 3);
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, team);
    h.until_idle();
    h.prompt("go");
    h.until_idle();
    assert!(h.tools_of("Helper1").contains(&"task".to_owned()), "depth 2 of 3 still delegates");
}

#[test]
fn a_resumed_chat_runs_the_flow_it_ran_even_after_the_flow_changed() {
    let dir = scratch();
    let store = dove_flow::FlowStore::open(&dir.join("agent"));
    let source = dove_flow::parse(&std::fs::read_to_string(team_flow(&dir, 2)).unwrap()).unwrap();
    let saved = store.create(source).unwrap();
    let id: Arc<str> = saved.id.as_str().into();
    let session = {
        let mut h = Harness::start(dir.clone(), Some(FlowChoice::Saved(id.clone())), None, |_| say("hi"));
        h.until_idle();
        h.prompt("hello");
        h.until_idle();
        let session = h.seen.iter().find_map(|event| match event {
            Event::SessionId(id) => Some(id.clone()),
            _ => None,
        });
        // Keep the folder: the next session resumes from it.
        h.dir = std::env::temp_dir().join("dove-flow-e2e-kept");
        session.unwrap()
    };
    let mut edited = store.load(&saved.id).unwrap();
    edited.name = "Edited".into();
    store.save(&mut edited).unwrap();
    let mut h = Harness::start(dir.clone(), None, Some(session), |_| say("again"));
    let loaded = h.until("the flow", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(matches!(&loaded, Event::Flow(FlowEvent::Loaded { name, chosen_by: dove_agent_model::ChosenBy::Chat, .. }) if name == "Team"), "{loaded:?}");
}

/// Orchestrator → Worker (copies `copies`, `budget_per_task`) and Helper
/// (copies 2); the run's `budget` and `max_agents`.
fn budget_flow(dir: &Path, budget: Option<f64>, budget_per_task: Option<f64>, copies: u16, max_agents: u16) -> PathBuf {
    let nodes = vec![
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &["terminal"], 1, None),
        agent("wrk", "agent", "Worker", "Does the work.", &[], copies, budget_per_task),
        agent("hlp", "agent", "Helper", "Helps.", &[], 2, None),
    ];
    let wires = vec![
        wire("w1", "handsWorkTo", ("lead", "hands"), ("wrk", "task")),
        wire("w2", "handsWorkTo", ("lead", "hands"), ("hlp", "task")),
    ];
    flow_file(dir, "Budget", nodes, wires, json!({ "budget": budget, "maxAgents": max_agents, "maxDepth": 2 }))
}

/// The lead hands `items` out in one blocking batch; each copy looks three
/// times and yields.
fn workers(items: Json, looks: usize) -> impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static {
    move |ctx| {
        let done = results(ctx).len();
        match me(ctx).as_str() {
            "Flock" if done == 0 => tool("task", json!({ "context": "", "blocking": true, "tasks": items.clone() })),
            "Flock" => say("all done"),
            _ if done < looks => tool("files", json!({ "patterns": ["*.nothing"] })),
            _ => tool("yield", json!({ "result": "worked" })),
        }
    }
}

impl Harness {
    /// The next approval shown, answered with the option labelled `answer`.
    fn answer(&mut self, answer: &str) -> dove_agent_model::Approval {
        let Event::ApprovalRequested(approval) = self.until("a question", |event| matches!(event, Event::ApprovalRequested(_))) else {
            unreachable!()
        };
        let option = approval.options.iter().find(|option| option.label == answer).unwrap_or_else(|| panic!("no `{answer}` in {approval:?}"));
        self.send(Command::Respond { approval: approval.id.clone(), option: option.id.clone() });
        approval
    }

    fn budget_states(&self) -> Vec<(BudgetState, f64)> {
        self.seen
            .iter()
            .filter_map(|event| match event {
                Event::Flow(FlowEvent::Budget { state, limit_usd, .. }) => Some((*state, *limit_usd)),
                _ => None,
            })
            .collect()
    }

    fn request_count(&self) -> usize {
        self.provider.requests.lock().unwrap().len()
    }

    /// Until the run finished and the session's turn ended, in either order.
    fn until_settled(&mut self) {
        loop {
            let finished = self.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
            let prompted = self.seen.iter().rposition(|event| matches!(event, Event::Status(Status::Working))).unwrap_or(0);
            let ended = self.seen[prompted..].iter().any(|event| matches!(event, Event::Status(Status::Done | Status::Failed(_))));
            if finished && ended {
                return;
            }
            self.until("the run to settle", |_| true);
        }
    }
}

#[test]
fn a_spent_run_budget_warns_pauses_every_agent_and_goes_on_when_the_user_raises_it() {
    let dir = scratch();
    // $1 a request: lead 1, worker 2, 3 (warning at 80 % of 3.5), 4 (paused).
    let path = budget_flow(&dir, Some(3.5), None, 1, 32);
    let items = json!([{ "agent": "worker", "task": "work", "name": "Worker1" }]);
    // After the worker, the lead looks once more and then answers, so a
    // pause on that look holds a request back until the user raises it.
    let work = workers(items, 3);
    let script = move |ctx: &Context| {
        if me(ctx) == "Flock" && results(ctx).len() == 1 { tool("files", json!({ "patterns": ["*.nothing"] })) } else { work(ctx) }
    };
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("go");
    let question = h.answer("Continue up to $5.25");
    assert_eq!(question.title, "‘Budget’ has spent its $3.50 budget. Continue?");
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    assert_eq!(labels, ["Continue up to $5.25", "Continue up to $7", "Stop the run"]);
    assert_eq!(h.request_count(), 4, "nobody asked the model while the run was paused");
    assert_eq!(h.budget_states()[..2], [(BudgetState::Warning, 3.5), (BudgetState::Paused, 3.5)]);
    // The worker was told at 80 %, then went on after the raise.
    let names: Vec<String> = h.provider.requests.lock().unwrap().iter().map(me).collect();
    let worker = h.requests_of("Worker1");
    let last = worker.last().unwrap_or_else(|| panic!("no request of Worker1 among {names:?}"));
    assert!(user_texts(last).iter().any(|text| text.contains("The run has used 85 % of its $3.50 budget")), "{:?}", user_texts(last));
    // The lead's look ($6) pauses the run again; its answer waits for the raise.
    h.answer("Continue up to $10.50");
    h.until_settled();
    let states = h.budget_states();
    assert!(states.contains(&(BudgetState::Warning, 5.25)) && states.contains(&(BudgetState::Ok, 10.5)), "{states:?}");
    assert!(results(&h.last_of("Flock"))[0].1.contains("worked"));
}

#[test]
fn stopping_a_spent_run_stops_its_agents() {
    let dir = scratch();
    let path = budget_flow(&dir, Some(2.0), None, 1, 32);
    let items = json!([{ "agent": "worker", "task": "work", "name": "Worker1" }]);
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, workers(items, 3));
    h.until_idle();
    h.prompt("go");
    h.answer("Stop the run");
    h.until_settled();
    let finished = h.seen.iter().find(|event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. }))).unwrap();
    assert!(matches!(finished, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Stopped, .. })), "{finished:?}");
    assert_eq!(h.request_count(), 2, "no request after the stop");
}

#[test]
fn a_copy_over_its_task_budget_asks_and_a_raise_covers_its_siblings_while_gates_hold_copies_and_agents() {
    let dir = scratch();
    // Worker: one copy at once, $1.50 a task; at most 2 agents at once.
    let path = budget_flow(&dir, None, Some(1.5), 1, 2);
    let items = json!([
        { "agent": "worker", "task": "one", "name": "Worker1" },
        { "agent": "worker", "task": "two", "name": "Worker2" },
        { "agent": "helper", "task": "three", "name": "Helper1" },
        { "agent": "helper", "task": "four", "name": "Helper2" }
    ]);
    // Two looks and a yield: $2 a task, over the $1.50 once, under a raised $3.
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, workers(items, 2));
    h.until_idle();
    h.prompt("go");
    let question = h.answer("Raise it for every Worker copy in this run");
    assert!(question.title.ends_with(" reached its $1.50 task budget. Continue?"), "{}", question.title);
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    assert_eq!(labels, ["Continue up to $3", "Raise it for every Worker copy in this run", "Stop this copy"]);
    h.until_settled();
    let asked = h.seen.iter().filter(|event| matches!(event, Event::ApprovalRequested(_))).count();
    assert_eq!(asked, 1, "the raise covered the second copy");
    assert!(results(&h.last_of("Flock"))[0].1.matches("worked").count() == 4);
    // Copies at once and agents at once, as the registry showed them.
    let mut most = (0, 0);
    for event in &h.seen {
        if let Event::Subagents(list) = event {
            let working: Vec<_> = list.iter().filter(|agent| agent.status == Status::Working || agent.status == Status::NeedsYou).collect();
            let workers = working.iter().filter(|agent| agent.node.as_deref() == Some("wrk")).count();
            most = (most.0.max(workers), most.1.max(working.len()));
        }
    }
    assert!(most.0 <= 1 && most.1 <= 2, "at most one Worker and two agents at once: {most:?}");
    let queued = h.seen.iter().filter(|event| matches!(event, Event::Flow(FlowEvent::Copy { state: dove_agent_model::NodeState::Queued, .. }))).count();
    assert_eq!(queued, 4, "every copy is listed as queued first");
}

#[test]
fn many_agents_near_the_limit_overshoot_it_by_at_most_one_request() {
    let dir = scratch();
    // Twelve copies at once, three looks each: $48 of work against $6.
    let path = budget_flow(&dir, Some(6.0), None, 12, 16);
    let items: Vec<Json> = (1..=12).map(|n| json!({ "agent": "worker", "task": "work", "name": format!("Worker{n}") })).collect();
    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, workers(Json::Array(items), 3));
    h.until_idle();
    h.prompt("go");
    let Event::ApprovalRequested(question) = h.until("the pause", |event| matches!(event, Event::ApprovalRequested(_))) else { unreachable!() };
    let asked_at = h.request_count();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(h.request_count(), asked_at, "nobody asks the model while the run is paused");
    let spent = asked_at as f64 * REQUEST_USD;
    assert!(spent <= 6.0 + REQUEST_USD, "spent ${spent} of $6: more than one request over");
    let stop = question.options.iter().find(|option| option.label == "Stop the run").unwrap();
    h.send(Command::Respond { approval: question.id.clone(), option: stop.id.clone() });
    h.until_settled();
    assert_eq!(h.request_count(), asked_at, "the stop ends them all");
    let cost = h.seen.iter().find_map(|event| match event {
        Event::Flow(FlowEvent::RunFinished { cost_usd, .. }) => Some(*cost_usd),
        _ => None,
    });
    assert!(cost.is_some_and(|cost| cost <= 6.0 + REQUEST_USD + 1e-9), "{cost:?}");
}

/// The team flow's Researcher (`Mid`) starts a Helper (`Sub`) of its own
/// and both wait. Back after dove closed, `Sub` hands in, and `Mid` hands in
/// once it has read that.
fn nested(ctx: &Context) -> (Vec<Content>, StopReason) {
    let users = user_texts(ctx);
    let back = users.iter().any(|user| user.starts_with("dove closed while you were working"));
    let done = results(ctx);
    let read = |words: &str| users.iter().any(|user| user.contains(words)) || done.iter().any(|(_, text, _)| text.contains(words));
    match me(ctx).as_str() {
        "Flock" if done.is_empty() => {
            tool("task", json!({ "context": "", "tasks": [{ "agent": "researcher", "task": "dig", "name": "Mid" }] }))
        },
        "Sub" if back => tool("yield", json!({ "result": "Sub went on" })),
        "Mid" if back && read("Sub went on") => tool("yield", json!({ "result": "Mid went on, with Sub's part" })),
        "Mid" if !done.iter().any(|(tool, _, _)| tool == "task") => {
            tool("task", json!({ "context": "", "tasks": [{ "task": "dig deeper", "name": "Sub" }] }))
        },
        "Mid" | "Sub" => tool("inbox", json!({ "wait_seconds": 60 })),
        _ => say("ok"),
    }
}

/// One Resume on the session brings back the whole tree, in a user's flow
/// too: the lead starts its own agent again, and that agent the one it had
/// started itself, whose result goes to it as before.
#[test]
fn a_resumed_agent_brings_back_the_agent_it_had_started() {
    let dir = scratch();
    let path = team_flow(&dir, 2);
    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, nested);
    first.until_idle();
    first.prompt("go");
    first.until("both wait", |event| {
        matches!(event, Event::Subagents(list) if list.len() == 2
            && list.iter().all(|agent| agent.activity.as_deref().is_some_and(|activity| activity.starts_with("inbox"))))
    });
    // Each call is saved right after it shows; then its wait starts.
    std::thread::sleep(Duration::from_millis(300));
    let session = first
        .seen
        .iter()
        .find_map(|event| match event {
            Event::SessionId(id) => Some(id.clone()),
            _ => None,
        })
        .expect("the session has an id");
    // dove goes away mid-run; its profile stays.
    first.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(first);

    let mut second = Harness::start(dir, None, Some(session), nested);
    second.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting));
    assert!(matches!(second.seen.last(), Some(Event::Status(Status::Interrupted))), "{:?}", second.seen.last());
    let listed = second
        .seen
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Subagents(list) => Some(list.clone()),
            _ => None,
        })
        .expect("its agents are listed again");
    let sub = listed.iter().find(|agent| &*agent.id == "Sub").expect("Sub is listed");
    assert_eq!((&sub.status, sub.parent.as_deref()), (&Status::Interrupted, Some("Mid")), "under the agent that started it");

    second.send(Command::Resume);
    second.until("the end", |event| matches!(event, Event::Status(Status::Done)));
    // The lead is told of its own agent only; Mid of the one it had started.
    let lead = second.requests_of("Flock");
    let note = user_texts(&lead[0]).into_iter().find(|user| user.contains("reason=\"resumed\"")).expect("the lead is told");
    assert!(note.contains("@Mid goes on") && !note.contains("@Sub"), "{note}");
    let mid = second.requests_of("Mid");
    let told = user_texts(&mid[0]).pop().unwrap();
    assert!(told.contains("@Sub goes on too, from where you had started it"), "{told}");
    assert_eq!(second.requests_of("Sub").len(), 1, "started again once, by Mid");
    // Sub's result went to Mid, and Mid's to the lead.
    let read = |ctx: &Context, words: &str| {
        user_texts(ctx).iter().any(|user| user.contains(words)) || results(ctx).iter().any(|(_, text, _)| text.contains(words))
    };
    assert!(read(mid.last().unwrap(), "Sub went on"), "Mid read Sub's result");
    assert!(read(lead.last().unwrap(), "Mid went on, with Sub's part"), "the lead read Mid's result");
    assert!(!lead.iter().any(|ctx| read(ctx, "from=\"Sub\"")), "Sub's result is none of the lead's");
}
