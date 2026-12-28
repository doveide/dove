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

use dove_agent_model::{BudgetState, Command, Event, FlowChoice, FlowEvent, Session, StartOptions, Status, TriggerPayload};
use dove_llm::{
    Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Json, Message, Model, Pricing,
    Provider, Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions, Usage,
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
    efforts: Mutex<Vec<Option<dove_llm::Effort>>>,
}

impl Provider for FakeProvider {
    fn api(&self) -> Api {
        Api::AnthropicMessages
    }

    fn stream(
        &self,
        model: &Model,
        ctx: &Context,
        options: &StreamOptions,
        _: &ResolvedAuth,
        sink: &mut dyn FnMut(StreamEvent) -> ControlFlow<()>,
    ) {
        let (content, stop_reason) = if ctx.system.first().is_some_and(|system| system == TITLE_PROMPT) {
            (vec![text("<title>Flow</title>")], StopReason::Stop)
        } else {
            self.requests.lock().unwrap().push(ctx.clone());
            self.efforts.lock().unwrap().push(options.effort);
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
    fn start(
        dir: PathBuf,
        flow: Option<FlowChoice>,
        resume: Option<Arc<str>>,
        script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static,
    ) -> Self {
        Self::start_custom(dir, flow, resume, model(), Overrides::default(), script)
    }

    fn start_custom(
        dir: PathBuf,
        flow: Option<FlowChoice>,
        resume: Option<Arc<str>>,
        model: Model,
        mut overrides: Overrides,
        script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static,
    ) -> Self {
        let provider =
            Arc::new(FakeProvider { script: Box::new(script), requests: Mutex::new(Vec::new()), efforts: Mutex::new(Vec::new()) });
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
        overrides.host_tools.push(Arc::new(FakeDebug));
        let deps = RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(vec![model])),
            creds: Arc::new(FakeCreds),
            sessions: Arc::new(SessionStore::open(&agent_dir).unwrap()),
            mcp: None,
            agent_dir,
            overrides,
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
    assert!(
        research[2].1.contains("@Writer1") && !research[2].1.contains("@Checker1"),
        "the roster lists only reachable agents: {}",
        research[2].1
    );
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
            Event::Subagents(list) => {
                Some(list.iter().map(|agent| (agent.id.to_string(), agent.node.as_deref().map(str::to_owned))).collect())
            }
            _ => None,
        })
        .unwrap();
    assert!(
        nodes.contains(&("Researcher1".into(), Some("res".into()))) && nodes.contains(&("Helper1".into(), Some("hlp".into()))),
        "{nodes:?}"
    );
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
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { name, chosen_by: dove_agent_model::ChosenBy::Chat, .. }) if name == "Team"),
        "{loaded:?}"
    );
}

/// Orchestrator → Worker (copies `copies`, `budget_per_task`) and Helper
/// (copies 2); the run's `budget` and `max_agents`.
fn budget_flow(dir: &Path, budget: Option<f64>, budget_per_task: Option<f64>, copies: u16, max_agents: u16) -> PathBuf {
    let nodes = vec![
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &["terminal"], 1, None),
        agent("wrk", "agent", "Worker", "Does the work.", &[], copies, budget_per_task),
        agent("hlp", "agent", "Helper", "Helps.", &[], 2, None),
    ];
    let wires =
        vec![wire("w1", "handsWorkTo", ("lead", "hands"), ("wrk", "task")), wire("w2", "handsWorkTo", ("lead", "hands"), ("hlp", "task"))];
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
        let option =
            approval.options.iter().find(|option| option.label == answer).unwrap_or_else(|| panic!("no `{answer}` in {approval:?}"));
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
    // "Raise the flow's limit" to $5.25 (the UI saved it to the flow).
    let raise = |h: &mut Harness, to: &str| {
        let Event::ApprovalRequested(question) = h.until("a question", |event| matches!(event, Event::ApprovalRequested(_))) else {
            unreachable!()
        };
        h.send(Command::Respond { approval: question.id.clone(), option: dove_agent_model::ask_reply(&["flow-budget-raise"], Some(to)) });
        question
    };
    let question = raise(&mut h, "5.25");
    assert_eq!(question.title, "‘Budget’ reached its $3.50 limit for a run.");
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    assert!(labels[0].starts_with("Allow $") && labels[0].ends_with(" more, this run only"), "{labels:?}");
    assert_eq!(labels[1..], ["Raise the flow's limit", "Stop and keep what's done"]);
    assert_eq!(h.request_count(), 4, "nobody asked the model while the run was paused");
    assert_eq!(h.budget_states()[..2], [(BudgetState::Warning, 3.5), (BudgetState::Paused, 3.5)]);
    // The worker was told at 80 %, then went on after the raise.
    let names: Vec<String> = h.provider.requests.lock().unwrap().iter().map(me).collect();
    let worker = h.requests_of("Worker1");
    let last = worker.last().unwrap_or_else(|| panic!("no request of Worker1 among {names:?}"));
    assert!(user_texts(last).iter().any(|text| text.contains("The run has used 85 % of its $3.50 budget")), "{:?}", user_texts(last));
    // The lead's look ($6) pauses the run again; its answer waits for the raise.
    raise(&mut h, "10.50");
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
    h.answer("Stop and keep what's done");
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
    let queued = h
        .seen
        .iter()
        .filter(|event| matches!(event, Event::Flow(FlowEvent::Copy { state: dove_agent_model::NodeState::Queued, .. })))
        .count();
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
    let Event::ApprovalRequested(question) = h.until("the pause", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    let asked_at = h.request_count();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(h.request_count(), asked_at, "nobody asks the model while the run is paused");
    let spent = asked_at as f64 * REQUEST_USD;
    assert!(spent <= 6.0 + REQUEST_USD, "spent ${spent} of $6: more than one request over");
    let stop = question.options.iter().find(|option| option.label == "Stop and keep what's done").unwrap();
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
        }
        "Sub" if back => tool("yield", json!({ "result": "Sub went on" })),
        "Mid" if back && read("Sub went on") => tool("yield", json!({ "result": "Mid went on, with Sub's part" })),
        "Mid" if !done.iter().any(|(tool, _, _)| tool == "task") => {
            tool("task", json!({ "context": "", "tasks": [{ "task": "dig deeper", "name": "Sub" }] }))
        }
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

/// Default team's lead wrote a large change and had two workers and its
/// reviewer hand in, then started a runner that waits; dove went away. Back
/// on Resume, the run counts the agents that ended before: its worker node
/// reads Done with both copies (not "Skipped: the lead did the work
/// itself"), and the review that already ran isn't started again, though
/// the change, measured from where the cut-off run began, is large.
#[test]
fn a_resumed_run_counts_the_agents_that_ended_before_the_relaunch() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&project).output().unwrap().status.success());
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        let back = user_texts(ctx).iter().any(|user| user.starts_with("dove closed while you were working"));
        let done = results(ctx);
        let read =
            |words: &str| user_texts(ctx).iter().any(|user| user.contains(words)) || done.iter().any(|(_, text, _)| text.contains(words));
        let ran = |name: &str| done.iter().filter(|(tool, _, _)| tool == name).count();
        match me(ctx).as_str() {
            "W1" | "W2" => tool("yield", json!({ "result": "built my part" })),
            "Rev" => tool("yield", json!({ "result": { "verdict": "approve", "summary": "fine", "issues": [] } })),
            "Hang" if back => tool("yield", json!({ "result": { "summary": "Hang went on", "files": [] } })),
            "Hang" => tool("inbox", json!({ "wait_seconds": 60 })),
            // A change large enough for Default team to review by itself.
            "Flock" if ran("write") == 0 => {
                let files: Vec<Json> = (0..9).map(|n| json!({ "path": format!("part{n}.c"), "content": "x = 1;\n".repeat(61) })).collect();
                tool("write", json!({ "files": files }))
            }
            "Flock" if ran("task") == 0 => tool(
                "task",
                json!({ "context": "", "tasks": [
                { "agent": "worker", "task": "a", "name": "W1", "blocking": true },
                { "agent": "worker", "task": "b", "name": "W2", "blocking": true },
                { "agent": "reviewer", "task": "review it", "name": "Rev", "blocking": true },
            ] }),
            ),
            "Flock" if ran("task") == 1 => {
                tool("task", json!({ "context": "", "tasks": [{ "agent": "runner", "task": "look", "name": "Hang" }] }))
            }
            "Flock" if read("Hang went on") => say("all done"),
            _ => say("waiting"),
        }
    };
    let mut first = Harness::start(dir.clone(), None, None, script);
    first.until_idle();
    first.prompt("go");
    first.until("Hang waits", |event| {
        matches!(event, Event::Subagents(list) if list.iter().any(|agent| &*agent.id == "Hang" && agent.activity.as_deref().is_some_and(|activity| activity.starts_with("inbox"))))
    });
    std::thread::sleep(Duration::from_millis(300));
    let session = session_of(&first);
    first.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(first);

    let mut second = Harness::start(dir, None, Some(session), script);
    second.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting));
    second.send(Command::Resume);
    second.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    let flow: Vec<FlowEvent> = second
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Flow(event) => Some(event.clone()),
            _ => None,
        })
        .collect();
    let worker: Vec<(dove_agent_model::NodeState, Option<String>)> = flow
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Node { node, state, detail, .. } if &**node == "worker" => Some((state.clone(), detail.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(worker.last().map(|(state, _)| state), Some(&dove_agent_model::NodeState::Done), "{worker:?}");
    let mut copies: Vec<&str> = flow
        .iter()
        .filter_map(|event| match event {
            FlowEvent::Copy { node, agent, state: dove_agent_model::NodeState::Done, .. } if &**node == "worker" => Some(&**agent),
            _ => None,
        })
        .collect();
    // They handed in at once: in either order.
    copies.sort_unstable();
    assert_eq!(copies, ["W1", "W2"], "both workers of the run count");
    let reviewer_skipped = flow
        .iter()
        .any(|event| matches!(event, FlowEvent::Node { node, state: dove_agent_model::NodeState::Skipped, .. } if &**node == "reviewer"));
    assert!(!reviewer_skipped, "the reviewer ran before the relaunch");
    let reviews: Vec<String> =
        second.provider.requests.lock().unwrap().iter().map(me).filter(|name| !["Flock", "Hang", ""].contains(&name.as_str())).collect();
    assert!(reviews.is_empty(), "nothing else started after the relaunch, no second review: {reviews:?}");
}

/// Default team's lead writes five files and starts a runner that waits;
/// dove goes away twice, and each time Resume takes the run up. The run
/// measures its change from where it first began: once the runner hands in
/// and the lead writes one more file, it ends having changed all six, not
/// what changed since the last resume.
#[test]
fn a_run_resumed_twice_measures_its_change_from_where_it_first_began() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&project).output().unwrap().status.success());
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        let backs = user_texts(ctx).iter().filter(|user| user.starts_with("dove closed while you were working")).count();
        let done = results(ctx);
        let read =
            |words: &str| user_texts(ctx).iter().any(|user| user.contains(words)) || done.iter().any(|(_, text, _)| text.contains(words));
        let ran = |name: &str| done.iter().filter(|(tool, _, _)| tool == name).count();
        match me(ctx).as_str() {
            "Hang" if backs >= 2 => tool("yield", json!({ "result": { "summary": "Hang went on", "files": [] } })),
            "Hang" => tool("inbox", json!({ "wait_seconds": 60 })),
            "Flock" if ran("write") == 0 => {
                let files: Vec<Json> = (0..5).map(|n| json!({ "path": format!("part{n}.c"), "content": "x = 1;\n".repeat(10) })).collect();
                tool("write", json!({ "files": files }))
            }
            "Flock" if ran("task") == 0 => {
                tool("task", json!({ "context": "", "tasks": [{ "agent": "runner", "task": "look", "name": "Hang" }] }))
            }
            "Flock" if read("Hang went on") && ran("write") == 1 => tool("write", json!({ "path": "after.c", "content": "y = 2;\n" })),
            "Flock" if read("Hang went on") => say("all done"),
            _ => say("waiting"),
        }
    };
    let hang_waits = |event: &Event| {
        matches!(event, Event::Subagents(list) if list.iter().any(|agent| &*agent.id == "Hang"
            && agent.status == Status::Working && agent.activity.as_deref().is_some_and(|activity| activity.starts_with("inbox"))))
    };
    let mut first = Harness::start(dir.clone(), None, None, script);
    first.until_idle();
    first.prompt("go");
    first.until("Hang waits", hang_waits);
    std::thread::sleep(Duration::from_millis(300));
    let session = session_of(&first);
    first.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(first);

    let mut second = Harness::start(dir.clone(), None, Some(session.clone()), script);
    second.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting));
    second.send(Command::Resume);
    second.until("Hang waits again", hang_waits);
    std::thread::sleep(Duration::from_millis(300));
    second.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(second);

    let mut third = Harness::start(dir, None, Some(session), script);
    third.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting));
    third.send(Command::Resume);
    let Event::Flow(FlowEvent::RunFinished { files, .. }) =
        third.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };
    assert_eq!(files, Some(6), "five before the relaunches and one after: {:#?}", third.seen);
    let said: Vec<String> = third
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::ItemAdded(dove_agent_model::Item::Notice { text, .. }) if text.starts_with("Not reviewed") => Some(text.clone()),
            _ => None,
        })
        .collect();
    // The first lead turn's note comes back with the chat; the run's end
    // says its whole change.
    assert_eq!(
        said,
        [
            "Not reviewed: 5 files, 50 lines is below the team's review bar.",
            "Not reviewed: 6 files, 51 lines is below the team's review bar."
        ]
    );
}

/// Default team's review notes are kept with the chat: reopened, it shows
/// "Not reviewed" under the small change and "the reviewer checks it" under
/// the large one, in their places.
#[test]
fn the_review_notes_come_back_when_the_chat_is_reopened() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    assert!(std::process::Command::new("git").args(["init", "-q"]).current_dir(&project).output().unwrap().status.success());
    let script = |ctx: &Context| -> (Vec<Content>, StopReason) {
        let last = user_texts(ctx).pop().unwrap_or_default();
        let writes = results(ctx).iter().filter(|(tool, _, _)| tool == "write").count();
        match me(ctx).as_str() {
            name if name.starts_with("Reviewer") => {
                tool("yield", json!({ "result": { "verdict": "approve", "summary": "fine", "issues": [] } }))
            }
            "Flock" if last.contains("small") && writes == 0 => {
                tool("write", json!({ "path": "small.c", "content": "x = 1;\n".repeat(10) }))
            }
            "Flock" if last.contains("big") && writes == 1 => {
                let files: Vec<Json> = (0..9).map(|n| json!({ "path": format!("part{n}.c"), "content": "x = 1;\n".repeat(61) })).collect();
                tool("write", json!({ "files": files }))
            }
            _ => say("done"),
        }
    };
    let notes = |seen: &[Event]| -> Vec<String> {
        seen.iter()
            .filter_map(|event| match event {
                Event::ItemAdded(dove_agent_model::Item::Notice { text, .. }) if text.contains("review") => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    let mut first = Harness::start(dir.clone(), None, None, script);
    first.until_idle();
    first.prompt("A small change.");
    first.until("the small change", |event| matches!(event, Event::Status(Status::Done)));
    first.prompt("A big change.");
    first.until(
        "the review",
        |event| matches!(event, Event::ItemAdded(dove_agent_model::Item::Notice { text, .. }) if text.starts_with("The lead changed")),
    );
    first.until("the lead read it", |event| matches!(event, Event::Status(Status::Done)));
    let live = notes(&first.seen);
    assert_eq!(
        live,
        [
            "Not reviewed: 1 file, 10 lines is below the team's review bar.",
            "The lead changed 9 files, 549 lines without a review: Default team's reviewer checks it, and the lead gets its findings.",
        ]
    );
    std::thread::sleep(Duration::from_millis(300));
    let session = session_of(&first);
    first.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(first);

    let mut reopened = Harness::start(dir, None, Some(session), script);
    reopened.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting));
    assert_eq!(notes(&reopened.seen), live, "kept with the chat");
    // In their places: each after the prompt it answered.
    let order: Vec<&str> = reopened
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::ItemAdded(dove_agent_model::Item::User { text, .. }) => Some(text.as_str()),
            Event::ItemAdded(dove_agent_model::Item::Notice { text, .. }) if text.contains("review") => Some(&text[..12]),
            _ => None,
        })
        .collect();
    assert_eq!(&order[..4], ["A small change.", "Not reviewed", "A big change.", "The lead cha"], "{order:?}");
}

// ===== what dove's closing cut off, in a user's flow =====

/// A flow file with exactly `nodes` and `wires`, valid as dove-flow judges
/// it; its path.
fn whole_flow_file(dir: &Path, name: &str, nodes: Vec<Json>, wires: Vec<Json>) -> PathBuf {
    let file = json!({
        "format": "dove-flow", "version": 1, "id": "0193c2e4-0000-7000-8000-00000000f10f", "name": name, "rev": 1,
        "limits": { "budget": null, "maxAgents": 8, "maxDepth": 2 }, "talk": "wired",
        "graph": { "nodes": nodes, "wires": wires }, "swarms": {}
    });
    let text = serde_json::to_string_pretty(&file).unwrap();
    let flow = dove_flow::parse(&text).unwrap();
    let errors: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errors.is_empty(), "the test flow is invalid: {errors:#?}");
    let path = dir.join(format!("{name}.dove-flow"));
    std::fs::write(&path, text).unwrap();
    path
}

fn on_prompt() -> Json {
    json!({ "id": "p", "at": [0, 0], "kind": "onPrompt" })
}

fn report() -> Json {
    json!({ "id": "rep", "at": [0, 0], "kind": "reportToYou", "chat": true, "destinations": [], "when": "always" })
}

/// Nothing asks before a command or an edit runs (and the spend guard is
/// off, as in every harness here).
fn allow_everything(dir: &Path) {
    let config = r#"{"guards":{"off":["builtin/spend-velocity"]},"approvals":{"mode":"yolo"}}"#;
    std::fs::write(dir.join("agent").join("config.json"), config).unwrap();
}

fn session_of(h: &Harness) -> Arc<str> {
    h.seen
        .iter()
        .find_map(|event| match event {
            Event::SessionId(id) => Some(id.clone()),
            _ => None,
        })
        .expect("the session has an id")
}

fn notices(h: &Harness) -> Vec<String> {
    h.seen
        .iter()
        .filter_map(|event| match event {
            Event::ItemAdded(dove_agent_model::Item::Notice { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// `count` agents are listed, each waiting for mail.
fn until_waiting(h: &mut Harness, count: usize) {
    h.until("its agents wait", |event| {
        matches!(event, Event::Subagents(list) if list.len() == count
            && list.iter().all(|agent| agent.activity.as_deref().is_some_and(|activity| activity.starts_with("inbox"))))
    });
    // Each call is saved right after it shows; then its wait starts.
    std::thread::sleep(Duration::from_millis(300));
}

/// dove goes away under `h` mid-run; its profile stays.
fn close_keeping_profile(mut h: Harness) {
    h.dir = std::env::temp_dir().join("dove-flow-nonexistent");
    drop(h);
}

/// The status a reopened session settles in: the first after `Starting`.
fn reopened(h: &mut Harness) -> Status {
    match h.until("the reopened session", |event| matches!(event, Event::Status(status) if *status != Status::Starting)) {
        Event::Status(status) => status,
        _ => unreachable!(),
    }
}

/// On prompt → a command → the lead, which hands work to `W`; `W` waits
/// for mail and, back after dove closed, hands in.
fn after_a_command(ctx: &Context) -> (Vec<Content>, StopReason) {
    let back = user_texts(ctx).iter().any(|user| user.starts_with("dove closed while you were working"));
    match me(ctx).as_str() {
        "Flock" if results(ctx).is_empty() => {
            tool("task", json!({ "context": "", "tasks": [{ "agent": "worker", "task": "dig", "name": "W" }] }))
        }
        "W" if back => tool("yield", json!({ "result": "W went on" })),
        "W" => tool("inbox", json!({ "wait_seconds": 60 })),
        _ => say("ok"),
    }
}

/// Resume takes the run up at its agent: a command the flow runs before the
/// lead ran when the prompt was sent, and doesn't run again.
#[test]
fn resuming_does_not_run_the_nodes_before_the_lead_again() {
    let dir = scratch();
    allow_everything(&dir);
    let nodes = vec![
        on_prompt(),
        json!({ "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Prepare", "command": "echo ran >> runs.txt" }),
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None),
        agent("wrk", "agent", "Worker", "Does the work.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("c", "run")),
        wire("w2", "runsNext", ("c", "then"), ("lead", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w4", "handsWorkTo", ("lead", "hands"), ("wrk", "task")),
        wire("w5", "runsNext", ("lead", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "Prepared", nodes, wires);
    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, after_a_command);
    first.until_idle();
    first.prompt("go");
    until_waiting(&mut first, 1);
    let session = session_of(&first);
    let runs = dir.join("project").join("runs.txt");
    let once = std::fs::read(&runs).expect("the command ran before the lead");
    close_keeping_profile(first);

    let mut second = Harness::start(dir, None, Some(session), after_a_command);
    assert_eq!(reopened(&mut second), Status::Interrupted);
    second.send(Command::Resume);
    second.until("the end", |event| matches!(event, Event::Status(Status::Done)));
    assert_eq!(second.requests_of("W").len(), 1, "its agent went on");
    assert_eq!(std::fs::read(&runs).unwrap(), once, "the command didn't run a second time");
}

/// The lead answers at once; its agents wait for mail.
fn lead_answers(ctx: &Context) -> (Vec<Content>, StopReason) {
    match me(ctx).as_str() {
        "Flock" => say("ok"),
        _ => tool("inbox", json!({ "wait_seconds": 60 })),
    }
}

/// dove closes while an agent the flow runs after the lead (and after a
/// command) works. Resume can't bring that agent back, since the lead
/// didn't start it, and the lead's own turn was over: the run is not taken
/// up past the lead, so the command and the agent after it don't run again,
/// and the chat says so.
#[test]
fn resuming_runs_nothing_after_the_lead_again() {
    let dir = scratch();
    allow_everything(&dir);
    let nodes = vec![
        on_prompt(),
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None),
        json!({ "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Prepare", "command": "echo ran >> runs.txt" }),
        agent("wrk", "agent", "Worker", "Does the work.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("lead", "then"), ("c", "run")),
        wire("w4", "runsNext", ("c", "then"), ("wrk", "start")),
        wire("w5", "results", ("lead", "result"), ("wrk", "inputs")),
        wire("w6", "runsNext", ("wrk", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "After the lead", nodes, wires);
    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, lead_answers);
    first.until_idle();
    first.prompt("go");
    until_waiting(&mut first, 1);
    let session = session_of(&first);
    let runs = dir.join("project").join("runs.txt");
    let once = std::fs::read(&runs).expect("the command ran after the lead");
    let others = |h: &Harness| h.provider.requests.lock().unwrap().iter().filter(|ctx| me(ctx) != "Flock").count();
    assert!(others(&first) > 0, "the agent after the command ran");
    close_keeping_profile(first);

    let mut second = Harness::start(dir, None, Some(session), lead_answers);
    assert_eq!(reopened(&mut second), Status::Interrupted);
    second.send(Command::Resume);
    let status = second.until(
        "the resumed session's status",
        |event| matches!(event, Event::Status(status) if !matches!(status, Status::Working | Status::Interrupted)),
    );
    assert!(matches!(status, Event::Status(Status::Idle)), "the lead's part isn't done again: {status:?}");
    second.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    let said = notices(&second).join("\n");
    assert!(said.contains("was not resumed"), "{said}");
    assert_eq!(std::fs::read(&runs).unwrap(), once, "the command after the lead didn't run a second time");
    assert_eq!(others(&second), 0, "nor did the agent after it");
}

/// A flow whose Worker node gives each copy its own copy of the project.
/// The worker writes one file and waits; back after dove closed, a second.
fn own_copy(notes: PathBuf) -> impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static {
    move |ctx| {
        let back = user_texts(ctx).iter().any(|user| user.starts_with("dove closed while you were working"));
        let writes = results(ctx).iter().filter(|(tool, _, _)| tool == "write").count();
        match (me(ctx).as_str(), back, writes) {
            ("Flock", ..) if results(ctx).is_empty() => {
                tool("task", json!({ "context": "", "tasks": [{ "agent": "worker", "task": "write the notes", "name": "W" }] }))
            }
            ("W", false, 0) => tool("write", json!({ "path": notes, "content": "isolated notes\n" })),
            ("W", false, _) => tool("inbox", json!({ "wait_seconds": 60 })),
            ("W", true, 1) => tool("write", json!({ "path": notes.with_file_name("more.txt"), "content": "more notes\n" })),
            ("W", true, _) => tool("yield", json!({ "result": "both written" })),
            _ => say("ok"),
        }
    }
}

/// Resume never makes an agent's copy of the project anew over the one it
/// left: after dove closed, that copy is the only place its edits are. It
/// goes on there, and everything it wrote merges when it is done.
#[test]
fn an_agent_of_a_node_with_its_own_copy_resumes_in_the_copy_it_left() {
    let dir = scratch();
    allow_everything(&dir);
    let mut worker = agent("wrk", "agent", "Worker", "Does the work.", &["editFiles"], 1, None);
    worker["limits"]["ownWorktree"] = json!(true);
    let nodes = vec![agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None), worker];
    let wires = vec![wire("w1", "handsWorkTo", ("lead", "hands"), ("wrk", "task"))];
    let path = flow_file(&dir, "Own copies", nodes, wires, json!({ "budget": null, "maxAgents": 8, "maxDepth": 2 }));
    let project = dir.join("project");
    std::fs::write(project.join("existing.txt"), "kept\n").unwrap();
    let notes = project.join("notes.txt");
    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, own_copy(notes.clone()));
    first.until_idle();
    first.prompt("go");
    until_waiting(&mut first, 1);
    let session = session_of(&first);
    close_keeping_profile(first);
    let copy = dir.join("agent").join("worktrees").join(&*session).join("W");
    assert_eq!(std::fs::read_to_string(copy.join("notes.txt")).unwrap(), "isolated notes\n", "its copy stays, with its edit");
    assert!(!notes.exists(), "which is none of the lead's tree yet");

    let mut second = Harness::start(dir, None, Some(session), own_copy(notes.clone()));
    assert_eq!(reopened(&mut second), Status::Interrupted);
    second.send(Command::Resume);
    second.until("the end", |event| matches!(event, Event::Status(Status::Done)));
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "isolated notes\n", "what it wrote before dove closed merged too");
    assert_eq!(std::fs::read_to_string(notes.with_file_name("more.txt")).unwrap(), "more notes\n");
}

/// A flow without a lead: On prompt starts two agents, which wait for mail.
fn two_waiting(_: &Context) -> (Vec<Content>, StopReason) {
    tool("inbox", json!({ "wait_seconds": 60 }))
}

/// Kill, or closing the chat's block, on a flow that runs without a lead:
/// stop and close come back to back. That is no interruption: the chat
/// reopens idle and says nothing about dove having closed on it.
#[test]
fn a_run_without_a_lead_that_was_closed_on_purpose_reopens_idle() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        json!({ "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 }),
        agent("a", "agent", "Alpha", "Does one half.", &[], 1, None),
        agent("b", "agent", "Beta", "Does the other.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("par", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
        wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
        wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
        wire("w5", "runsNext", ("a", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("b", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "Two halves", nodes, wires);
    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, two_waiting);
    first.until_idle();
    first.prompt("go");
    until_waiting(&mut first, 2);
    let session = session_of(&first);
    first.send(Command::Cancel);
    close_keeping_profile(first);

    let mut second = Harness::start(dir, None, Some(session), two_waiting);
    assert_eq!(reopened(&mut second), Status::Idle);
    assert!(!notices(&second).iter().any(|text| text.starts_with("Interrupted")), "{:#?}", notices(&second));
    let listed = second.seen.iter().rev().find_map(|event| match event {
        Event::Subagents(list) => Some(list.clone()),
        _ => None,
    });
    assert!(listed.is_some_and(|list| list.len() == 2 && list.iter().all(|agent| agent.status == Status::Idle)), "its agents are stopped");
}

/// A run without a lead takes as long as its agents work: its chat is
/// titled from the prompt as the run starts, not after it ends (every
/// team task read as the flow's name until then).
#[test]
fn a_run_without_a_lead_is_titled_while_it_runs() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        json!({ "id": "par", "at": [0, 0], "kind": "parallel", "lanes": 2 }),
        agent("a", "agent", "Alpha", "Does one half.", &[], 1, None),
        agent("b", "agent", "Beta", "Does the other.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("par", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("par", "task")),
        wire("w3", "handsWorkTo", ("par", "a"), ("a", "task")),
        wire("w4", "handsWorkTo", ("par", "b"), ("b", "task")),
        wire("w5", "runsNext", ("a", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("b", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "Two halves", nodes, wires);
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, two_waiting);
    h.until_idle();
    h.prompt("Split the parser in two");
    // The title comes while the run goes on: its agents wait for mail.
    h.until("the title", |event| matches!(event, Event::Title(title) if title == "Flow"));
    let last = h.seen.iter().rev().find_map(|event| match event {
        Event::Status(status) => Some(status.clone()),
        _ => None,
    });
    assert_eq!(last, Some(Status::Working), "the run still goes on");
    h.send(Command::Cancel);
}

/// A lead's first turn lasts as long as its team works: the chat is titled
/// from the prompt as soon as it is saved, while that turn still runs.
#[test]
fn a_run_with_a_lead_is_titled_while_the_leads_first_turn_runs() {
    let dir = scratch();
    let path = budget_flow(&dir, None, None, 1, 32);
    let items = json!([{ "agent": "worker", "task": "work", "name": "Worker1" }]);
    let script = move |ctx: &Context| match me(ctx).as_str() {
        // The lead waits on its worker, which waits for mail that never comes.
        "Flock" => tool("task", json!({ "context": "", "blocking": true, "tasks": items.clone() })),
        _ => tool("inbox", json!({ "wait_seconds": 60 })),
    };
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("Split the parser in two");
    h.until("the title", |event| matches!(event, Event::Title(title) if title == "Flow"));
    let prompted = h.seen.iter().rposition(|event| matches!(event, Event::Status(Status::Working))).expect("the turn started");
    assert!(
        !h.seen[prompted..].iter().any(|event| matches!(event, Event::Status(Status::Done | Status::Idle | Status::Failed(_)))),
        "the lead's first turn still runs"
    );
    h.send(Command::Cancel);
}

/// `bash` keeps a command gone silent as a service only for an agent that
/// has `service` to wait for it with. The reviewer has `bash` alone: its
/// command runs to its end.
#[test]
fn only_an_agent_with_the_service_tool_gets_a_silent_command_kept_as_a_service() {
    use crate::tools::{testing, waiting::testing::FAST};
    if crate::tools::bash::shell().kind != crate::tools::bash::ShellKind::Bash {
        return;
    }
    let dir = scratch();
    let agent_dir = dir.join("agent");
    let deps = RuntimeDeps {
        providers: Arc::new(Providers::default()),
        catalog: Arc::new(Catalog::from_models(vec![model()])),
        creds: Arc::new(FakeCreds),
        sessions: Arc::new(SessionStore::open(&agent_dir).unwrap()),
        mcp: None,
        agent_dir,
        overrides: Overrides::default(),
    };
    let options = StartOptions { cwd: dir.join("project"), model: None, resume: None, flow: None };
    let shared = super::prepare(deps, &options, Hooks { wait_limits: FAST, ..Hooks::default() }).unwrap().0;
    let flow = shared.flow();
    let reviewer = flow.child_named(flow.entry.as_ref(), "reviewer").expect("the built-in flow has a reviewer").path.clone();
    let tool = |tools: Vec<Arc<dyn crate::tools::Tool>>, name: &str| tools.into_iter().find(|tool| tool.spec().name == name);
    let lead = shared.agent_tools(&flow, flow.entry.as_ref(), 0);
    let helper = shared.agent_tools(&flow, Some(&reviewer), 1);
    assert!(tool(helper.clone(), "service").is_none(), "the reviewer has no `service`");
    let harness = testing::Harness::new();
    let silent = json!({ "command": "echo one moment; sleep 4; echo ok" });

    let output = harness.run(&*tool(helper, "bash").unwrap(), silent.clone());
    let text = harness.text(&output);
    assert!(!output.is_error && text.contains("ok") && !text.contains("service"), "{text}");
    assert!(shared.services.running_note().is_none(), "nothing was left running");

    // The lead's command sits silent far longer than the stall threshold:
    // a moment of work in its tree (a timer, a busy machine) only puts the
    // report off.
    let output = harness.run(&*tool(lead, "bash").unwrap(), json!({ "command": "echo one moment; sleep 120" }));
    let text = harness.text(&output);
    assert!(text.contains("as service `echo`: it looks stalled]"), "{text}");
    shared.services.stop_all();
    drop(shared);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The design's "can ask": Reverser, which runs after Analyst finished,
/// asks it; Analyst asks nothing and does nothing else. The session's own
/// agent (the flow's entry agent) answers a question in its briefing.
fn asks_a_finished_agent(ctx: &Context) -> (Vec<Content>, StopReason) {
    let done = results(ctx);
    match me(ctx).as_str() {
        "Analyst1" if user_texts(ctx).last().is_some_and(|text| text.contains("asks you (question")) => {
            tool("yield", json!({ "result": "sub_1 adds its two arguments" }))
        }
        "Analyst1" => tool("yield", json!({ "result": "pseudocode of sub_1" })),
        "Reverser1" if done.len() < 2 => {
            tool("ask_agent", json!({ "to": "Analyst1", "question": "what does sub_1 do?", "timeout_seconds": 30 }))
        }
        "Reverser1" => tool("yield", json!({ "result": "rewritten" })),
        "Flock" => {
            let question = user_texts(ctx).last().and_then(|text| {
                let id: String = text.split("question_id ").nth(1)?.chars().take_while(char::is_ascii_digit).collect();
                id.parse::<i64>().ok()
            });
            match question {
                Some(id) if !done.iter().any(|(tool, ..)| tool == "answer") => {
                    tool("answer", json!({ "question_id": id, "text": "sub_1 adds its two arguments" }))
                }
                Some(_) => say("answered"),
                None => say("pseudocode of sub_1"),
            }
        }
        _ => say("ok"),
    }
}

/// Reverser runs after Analyst and can ask it at most once.
fn reverse_wires(first: Vec<Json>) -> Vec<Json> {
    let mut ask = wire("w6", "canTalk", ("rev", "talk"), ("ana", "talk"));
    ask["ask"] = json!({ "purpose": "to decompile more", "max": 1, "bothWays": false });
    let mut wires = first;
    wires.extend([
        wire("w4", "runsNext", ("ana", "then"), ("rev", "start")),
        wire("w5", "results", ("ana", "result"), ("rev", "inputs")),
        ask,
        wire("w7", "runsNext", ("rev", "then"), ("rep", "report")),
    ]);
    wires
}

/// What Reverser's two questions got: the answer, then the wire's "at most".
fn assert_asked_once(h: &Harness) {
    let asked = results(&h.last_of("Reverser1"));
    assert!(!asked[0].2 && asked[0].1.contains("sub_1 adds its two arguments"), "the finished agent answered: {asked:?}");
    assert!(asked[1].2 && asked[1].1.contains("You've asked @Analyst1 once this run"), "the wire's at most holds: {asked:?}");
    assert_eq!(h.requests_of("Reverser1").len(), 3, "what follows the asked agent didn't run again");
}

/// An agent may ask one that finished before it started: the finished one
/// comes back from its own transcript to answer, and nothing after it runs
/// again; the wire's "at most" holds. (Planner, the flow's entry agent, is
/// the session's own agent; Analyst is a copy the flow starts.)
#[test]
fn asking_an_agent_that_finished_resumes_it_for_the_answer_only() {
    let dir = scratch();
    allow_everything(&dir);
    let nodes = vec![
        on_prompt(),
        agent("plan", "agent", "Planner", "Plans the work.", &[], 1, None),
        json!({ "id": "c", "at": [0, 0], "kind": "runCommand", "title": "Prepare", "command": "echo ready" }),
        agent("ana", "agent", "Analyst", "Pulls the function out.", &[], 1, None),
        agent("rev", "agent", "Reverser", "Explains it.", &[], 1, None),
        report(),
    ];
    let wires = reverse_wires(vec![
        wire("w1", "runsNext", ("p", "then"), ("plan", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("plan", "task")),
        wire("w8", "runsNext", ("plan", "then"), ("c", "run")),
        wire("w2", "runsNext", ("c", "then"), ("ana", "start")),
        wire("w9", "results", ("plan", "result"), ("ana", "inputs")),
    ]);
    let path = whole_flow_file(&dir, "Reverse", nodes, wires);
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, asks_a_finished_agent);
    h.until_idle();
    h.prompt("reverse sub_1");
    h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    assert_asked_once(&h);
    let analyst = h.requests_of("Analyst1");
    assert_eq!(analyst.len(), 2, "it ran once and came back once, to answer");
    let (first, back) = (&analyst[0], &analyst[1]);
    assert!(
        user_texts(back).contains(&user_texts(first)[0]) && results(back).iter().any(|(tool, _, _)| tool == "yield"),
        "it went on from its own transcript"
    );
    assert!(user_texts(back).last().unwrap().contains("@Reverser1 asks you (question #"), "{:?}", user_texts(back));
}

/// The asked agent is the flow's entry agent (the session's own agent,
/// done with its part): it answers to its node's name and answers from its
/// session; its part of the flow doesn't go on again.
#[test]
fn asking_the_entry_agent_after_it_finished_gets_its_answer() {
    let dir = scratch();
    allow_everything(&dir);
    let nodes = vec![
        on_prompt(),
        agent("ana", "agent", "Analyst", "Pulls the function out.", &[], 1, None),
        agent("rev", "agent", "Reverser", "Explains it.", &[], 1, None),
        report(),
    ];
    let wires = reverse_wires(vec![
        wire("w1", "runsNext", ("p", "then"), ("ana", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("ana", "task")),
    ]);
    let path = whole_flow_file(&dir, "Reverse", nodes, wires);
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, asks_a_finished_agent);
    h.until_idle();
    h.prompt("reverse sub_1");
    h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    assert_asked_once(&h);
    assert!(h.requests_of("Analyst1").is_empty(), "the entry agent isn't started a second time");
    let lead = h.last_of("Flock");
    assert!(user_texts(&lead).last().unwrap().contains("Question #"), "{:?}", user_texts(&lead));
    assert!(user_texts(&lead).iter().any(|text| text.contains("reverse sub_1")), "it answered from its own session");
}

/// Report counts what the run changed, the new files it wrote too: none of
/// them is tracked, and a file left untracked before the run isn't its.
#[test]
fn the_report_counts_the_new_files_the_run_wrote() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(&project)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(project.join("README.md"), "# wiki\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "start"]);
    std::fs::write(project.join("notes.txt"), "mine\nnot the run's\n").unwrap();
    let nodes = vec![on_prompt(), agent("lead", "teamLead", "Orchestrator", "Builds it.", &["editFiles"], 1, None), report()];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("lead", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "Wiki", nodes, wires);
    let script = |ctx: &Context| match me(ctx).as_str() {
        "Flock" if results(ctx).is_empty() => tool(
            "write",
            json!({ "files": [
                { "path": "app.py", "content": "import os\n\nprint(os.getcwd())\n" },
                { "path": "tests/test_app.py", "content": "def test_app():\n    assert True\n" },
            ] }),
        ),
        _ => say("built it"),
    };
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("build the wiki");
    h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    let report = notices(&h).into_iter().find(|text| text.starts_with("Report · Wiki")).expect("the chat's report");
    assert!(report.contains("\n• Changes: 2 files changed, 5 insertions(+)\n"), "{report}");
}

/// End-to-end runtime stress test of `FlowOp::AddFleet` scaling from 2 to 60 teams
/// (9 to 241 real agent activations through `FlowRun`, hierarchical 8-way `Parallel`/`WaitForAll`,
/// nested `Swarm` scopes, `Seats` concurrency throttling, `bus::Hub`, and `ReportToYou`).
#[test]
fn stress_test_2_to_60_teams_end_to_end_runtime() {
    use dove_flow::{
        FORMAT, Flow, FlowFile, VERSION,
        model::{Builtin, FlowId, FlowLimits, Graph, Node, NodeId, NodeKind, TalkMode},
        ops::{self, FlowOp, SquadSpec, StepSpec},
        verify::{VerifyPolicy, verify_flow},
    };

    for teams in [2usize, 4, 8, 16, 32, 60] {
        let dir = scratch();
        allow_everything(&dir);

        let mut flow = Flow {
            id: FlowId::new(format!("fleet-{teams}")),
            name: format!("Fleet {teams}"),
            summary: String::new(),
            template: None,
            rev: 1,
            limits: FlowLimits { budget: None, max_agents: 16, max_depth: 4, ..FlowLimits::default() },
            talk: TalkMode::Wired,
            guards: Default::default(),
            origin: None,
            graph: Graph {
                nodes: vec![Node::new(NodeId::new("p"), [0.0, 0.0], NodeKind::OnPrompt)],
                wires: Vec::new(),
                comments: Vec::new(),
            },
            swarms: Default::default(),
        };

        let squads: Vec<SquadSpec> = (1..=teams)
            .map(|t| SquadSpec {
                name: format!("Squad{t}"),
                architect: StepSpec::Agent {
                    id: Some("arch".into()),
                    role: format!("Arch{t}"),
                    purpose: "Plan".into(),
                    instructions: "Plan cleanly.".into(),
                    builtin: Vec::new(),
                    own_worktree: false,
                    model: "fake/m1".into(),
                    effort: None,
                    copies: None,
                    budget_per_task: None,
                    merge: None,
                    mcp: Default::default(),
                },
                builders: vec![
                    StepSpec::Agent {
                        id: Some("b1".into()),
                        role: format!("Core{t}"),
                        purpose: "Build core".into(),
                        instructions: "Build core.".into(),
                        builtin: vec![Builtin::EditFiles],
                        own_worktree: true,
                        model: "fake/m1".into(),
                        effort: None,
                        copies: None,
                        budget_per_task: None,
                        merge: None,
                        mcp: Default::default(),
                    },
                    StepSpec::Agent {
                        id: Some("b2".into()),
                        role: format!("Ui{t}"),
                        purpose: "Build ui".into(),
                        instructions: "Build ui.".into(),
                        builtin: vec![Builtin::EditFiles],
                        own_worktree: true,
                        model: "fake/m1".into(),
                        effort: None,
                        copies: None,
                        budget_per_task: None,
                        merge: None,
                        mcp: Default::default(),
                    },
                ],
                integrator: StepSpec::Agent {
                    id: Some("int".into()),
                    role: format!("Int{t}"),
                    purpose: "Integrate".into(),
                    instructions: "Integrate.".into(),
                    builtin: vec![Builtin::EditFiles],
                    own_worktree: true,
                    model: "fake/m1".into(),
                    effort: None,
                    copies: None,
                    budget_per_task: None,
                    merge: None,
                    mcp: Default::default(),
                },
                verify_gate: None,
                max_retries: 1,
            })
            .collect();

        let synthesizer = StepSpec::Agent {
            id: Some("synth".into()),
            role: "Synthesizer".into(),
            purpose: "Combine fleet outputs".into(),
            instructions: "Synthesize.".into(),
            builtin: Vec::new(),
            own_worktree: false,
            model: "fake/m1".into(),
            effort: None,
            copies: None,
            budget_per_task: None,
            merge: None,
            mcp: Default::default(),
        };

        ops::apply_ops(&mut flow, &[FlowOp::AddFleet { after: Some("p".into()), squads, synthesizer, report: true }])
            .expect("fleet lowers");
        // Verify formal safety BEFORE capping concurrent runtime seats to 16.
        let proof = verify_flow(&flow, VerifyPolicy::default());
        assert!(proof.is_safe(), "teams={teams} failed verify_flow: {:?}", proof.violations);
        // Cap live concurrent seats to 16 so 60 teams (241 agents) stress-tests `Seats` throttling!
        flow.limits.max_agents = 16;

        let path = dir.join(format!("fleet-{teams}.dove-flow"));
        let file = FlowFile { format: FORMAT.to_owned(), version: VERSION, flow };
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();

        let started = Instant::now();
        let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, |ctx| {
            if me(ctx).starts_with("Flock") { say("ok") } else { tool("yield", json!({ "result": "ok" })) }
        });
        h.until_idle();
        h.prompt(&format!("run {teams}-team fleet"));
        let fin = h.until("fleet RunFinished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
        let elapsed_ms = started.elapsed().as_millis();
        let all_reqs = h.provider.requests.lock().unwrap();
        let reqs = all_reqs.len();
        let unique_agents: std::collections::BTreeSet<String> =
            all_reqs.iter().map(me).filter(|n| !n.is_empty() && !n.starts_with("Flock")).collect();
        let flow_reqs = all_reqs
            .iter()
            .filter(|ctx| {
                let n = me(ctx);
                !n.is_empty() && !n.starts_with("Flock")
            })
            .count();
        drop(all_reqs);
        let div_summarizers = if teams <= 8 { 0 } else { teams.div_ceil(8).clamp(2, 8) };
        let expected_agents = teams * 4 + div_summarizers + 1;
        eprintln!(
            "[RUNTIME E2E STRESS] teams={teams:>2} divs={div_summarizers} expected_agents={expected_agents:>3} unique_agents={:>3} flow_reqs={flow_reqs:>3} total_reqs={reqs:>3} seats=16 elapsed_ms={elapsed_ms}",
            unique_agents.len()
        );
        assert!(
            matches!(fin, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Success, .. })),
            "teams={teams} did not finish with Success: {fin:?}"
        );
        assert_eq!(unique_agents.len(), expected_agents, "teams={teams}: agents={unique_agents:?}");
        assert_eq!(flow_reqs, expected_agents, "teams={teams}: zero duplicate activations (exactly 1 req per flow agent)");
    }
}

/// A custom Flock flow's lead is not told "Work alone by default" and receives
/// its node purpose as `# Role` when explicit instructions are blank.
#[test]
fn custom_flow_lead_prompt_encourages_delegation_and_falls_back_to_purpose() {
    let dir = scratch();
    let path = team_flow(&dir, 2);
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, |_| say("ok"));
    h.until_idle();
    h.prompt("split up the work");
    h.until("run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let lead = h.last_of("Flock");
    let lead_block = &lead.system[1];
    assert!(!lead_block.contains("Work alone by default"), "custom flow lead must not be told to work alone by default: {lead_block}");
    assert!(
        lead_block.contains("rather than doing their work yourself"),
        "custom flow lead should be told to use its wired agents: {lead_block}"
    );
    assert!(
        lead.system.iter().any(|block| block.contains("# Your role") && block.contains("Plans the work.")),
        "entry node purpose should surface as # Your role when instructions are blank: {:?}",
        lead.system
    );
}

/// On Default team, asking the lead to work alone blocks `task`, and a later
/// prompt explicitly asking for a team clears solo mode so `task` works again.
#[test]
fn asking_for_a_team_clears_earlier_solo_mode() {
    let dir = scratch();
    let mut h = Harness::start(dir, None, None, |ctx| match me(ctx).as_str() {
        "Flock" => {
            let prompts = user_texts(ctx);
            let done = results(ctx);
            if prompts.len() == 1 && done.is_empty() {
                tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [{ "agent": "runner", "task": "look", "name": "Finder1" }] }),
                )
            } else if prompts.len() == 2 && done.len() == 1 {
                tool(
                    "task",
                    json!({ "context": "", "blocking": true, "tasks": [{ "agent": "runner", "task": "look again", "name": "Finder2" }] }),
                )
            } else {
                say("done")
            }
        }
        _ => tool("yield", json!({ "result": { "summary": "found it", "files": [] } })),
    });
    h.until_idle();

    h.prompt("Do it all yourself, no team");
    h.until_idle();
    h.prompt("Actually, use a team to split up the work");
    h.until_idle();

    let lead = h.last_of("Flock");
    let calls = results(&lead);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].1.contains("asked you to work alone"), "first prompt should decline task: {:?}", calls[0]);
    assert!(calls[1].1.contains("found it") && !calls[1].2, "second prompt asking for a team should allow task again: {:?}", calls[1]);
}

/// Selecting a different Flock flow while a turn runs queues the switch
/// instead of dropping it, applies it automatically once the turn settles,
/// and runs the next prompt on the new flow while keeping history.
#[test]
fn switching_flows_mid_turn_applies_automatically_after_the_turn() {
    let dir = scratch();
    let team_path = team_flow(&dir, 2);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release = Mutex::new(Some(release_rx));
    let entered = Mutex::new(Some(entered_tx));
    let mut h = Harness::start(dir, None, None, move |ctx| {
        if let Some(tx) = entered.lock().unwrap().take() {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        if user_texts(ctx).iter().any(|text| text.contains("second turn")) { say("second reply") } else { say("first reply") }
    });
    h.until("initial flow", |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID));
    h.until_idle();

    h.prompt("first turn");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("first turn entered provider");

    h.send(Command::SetFlow { flow: FlowChoice::File(team_path) });
    let notice = h.until("deferred flow notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Team’ after this turn."
        )
    });
    assert!(matches!(notice, Event::ItemAdded(dove_agent_model::Item::Notice { .. })));
    assert!(
        !h.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Team")),
        "flow must not switch before the running turn settles"
    );

    release_tx.send(()).unwrap();
    h.until("switched flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Team"));

    h.prompt("second turn");
    h.until("second turn finished", |event| matches!(event, Event::Status(Status::Done)));

    let lead = h.last_of("Flock");
    let task = lead.tools.iter().find(|tool| tool.name == "task").expect("task tool present");
    assert!(
        task.description.contains("- `researcher` (read-only): Looks things up."),
        "second turn should run on Team flow: {}",
        task.description
    );
    let prompts = user_texts(&lead);
    assert!(
        prompts.iter().any(|text| text.contains("first turn")) && prompts.iter().any(|text| text.contains("second turn")),
        "history should be kept across the flow switch: {prompts:?}"
    );
}

/// When a user changes flows more than once mid-turn and also queues a
/// follow-up prompt, the latest flow choice installs before the follow-up
/// starts so the follow-up runs on the newly selected flow.
#[test]
fn switching_flows_mid_turn_applies_before_a_queued_follow_up_and_latest_pick_wins() {
    let dir = scratch();
    let team_path = team_flow(&dir, 2);
    let mut solo_lead = agent("lead", "teamLead", "Orchestrator", "Handles solo work.", &["editFiles"], 1, None);
    solo_lead["instructions"] = json!("Handles solo work.");
    let solo_path = flow_file(&dir, "Solo", vec![solo_lead], Vec::new(), json!({ "budget": null, "maxAgents": 8, "maxDepth": 1 }));
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));
    let mut h = Harness::start(dir, None, None, move |ctx| {
        if let Some(tx) = entered.lock().unwrap().take() {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        if user_texts(ctx).iter().any(|text| text.contains("follow up")) { say("follow up reply") } else { say("first reply") }
    });
    h.until_idle();

    h.prompt("first turn");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("first turn entered provider");

    h.send(Command::SetFlow { flow: FlowChoice::File(team_path) });
    h.until("first deferred notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Team’ after this turn."
        )
    });
    h.send(Command::SetFlow { flow: FlowChoice::File(solo_path) });
    h.until("second deferred notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Solo’ after this turn."
        )
    });
    h.prompt("follow up");

    release_tx.send(()).unwrap();
    h.until("Solo loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Solo"));
    assert!(
        h.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. }))),
        "first run must emit RunFinished before deferred flow switch loads Solo"
    );
    h.until("follow up finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    assert!(notices(&h).iter().any(|text| text.starts_with("Report · Solo")), "follow-up run should report under Solo: {:?}", notices(&h));

    assert!(
        !h.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Team")),
        "superseded flow choice must not be loaded"
    );
    let follow_up_req = h
        .requests_of("Flock")
        .into_iter()
        .find(|ctx| user_texts(ctx).iter().any(|text| text.contains("follow up")))
        .expect("follow-up request sent");
    assert!(
        follow_up_req.system.iter().any(|block| block.contains("Handles solo work.")),
        "queued follow-up must run on Solo flow: {:?}",
        follow_up_req.system
    );
}

/// Stopping a turn that had a queued flow switch still installs the new flow
/// once the stopped turn settles.
#[test]
fn switching_flows_mid_turn_still_applies_when_the_turn_is_stopped() {
    let dir = scratch();
    let team_path = team_flow(&dir, 2);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));
    let mut h = Harness::start(dir, None, None, move |_| {
        if let Some(tx) = entered.lock().unwrap().take() {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        say("aborted")
    });
    h.until_idle();

    h.prompt("first turn");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("first turn entered provider");

    h.send(Command::SetFlow { flow: FlowChoice::File(team_path) });
    h.until("deferred notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Team’ after this turn."
        )
    });
    h.send(Command::Cancel);
    release_tx.send(()).unwrap();

    h.until("Team loaded after stop", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "Team"));
}

/// Selecting another flow while a conductor-mode flow run is active queues the
/// switch and installs it automatically once the conducted run finishes.
#[test]
fn switching_flows_during_a_conductor_run_applies_automatically_after_the_run() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        agent("a1", "agent", "Alpha", "Does part one.", &[], 1, None),
        agent("a2", "agent", "Beta", "Does part two.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("a1", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("a1", "task")),
        wire("w3", "runsNext", ("p", "then"), ("a2", "start")),
        wire("w4", "handsWorkTo", ("p", "task"), ("a2", "task")),
        wire("w5", "runsNext", ("a1", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("a2", "then"), ("rep", "report")),
    ];
    let conductor_path = whole_flow_file(&dir, "ParallelTeam", nodes, wires);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));
    let mut h = Harness::start(dir, Some(FlowChoice::File(conductor_path)), None, move |ctx| {
        if me(ctx) == "Alpha1"
            && let Some(tx) = entered.lock().unwrap().take()
        {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        tool("yield", json!({ "result": "done" }))
    });
    h.until("conductor flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "ParallelTeam"));
    h.until_idle();

    h.prompt("run both");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("conductor agent entered provider");

    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until("deferred builtin notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will switch to ‘Default team’ after this turn."
        )
    });
    assert!(
        !h.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID)),
        "flow must not switch while conductor run is still active"
    );

    release_tx.send(()).unwrap();
    h.until("conductor run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    h.until(
        "Default team loaded",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
}

/// Switching the default team globally and per project controls which flow new
/// sessions start on, and returning to Default team restores the built-in flow.
#[test]
fn switching_default_team_globally_and_per_project_updates_new_sessions() {
    let dir = scratch();
    let agent_dir = dir.join("agent");
    let project_dir = dir.join("project");
    let key = dove_flow::store::project_key(&project_dir);
    let store = dove_flow::FlowStore::open(&agent_dir);

    let mut flow_a = dove_flow::parse(&std::fs::read_to_string(team_flow(&dir, 2)).unwrap()).unwrap();
    flow_a.name = "Team Alpha".into();
    let saved_a = store.create(flow_a).unwrap();

    let mut flow_b = dove_flow::parse(&std::fs::read_to_string(team_flow(&dir, 2)).unwrap()).unwrap();
    flow_b.name = "Team Beta".into();
    let saved_b = store.create(flow_b).unwrap();

    let builtin = dove_flow::FlowId::new(dove_flow::BUILTIN_ID);
    let kept = std::env::temp_dir().join("dove-flow-e2e-default-team-kept");
    let start_and_loaded = |dir: &Path| {
        let mut h = Harness::start(dir.to_path_buf(), None, None, |_| say("ok"));
        let loaded = h.until("flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
        h.dir = kept.clone();
        loaded
    };

    // 1. Initially, new tasks start on the built-in Default team.
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, chosen_by: dove_agent_model::ChosenBy::Builtin, .. }) if &**flow == dove_flow::BUILTIN_ID),
        "{loaded:?}"
    );

    // 2. Switch global default to Team Alpha.
    store.set_global_default(&saved_a.id, None).unwrap();
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, name, chosen_by: dove_agent_model::ChosenBy::Default, .. }) if &**flow == saved_a.id.as_str() && name == "Team Alpha"),
        "{loaded:?}"
    );

    // 3. Override this project to Team Beta.
    store.set_project_default(&key, &saved_b.id).unwrap();
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, name, chosen_by: dove_agent_model::ChosenBy::Project, .. }) if &**flow == saved_b.id.as_str() && name == "Team Beta"),
        "{loaded:?}"
    );

    // 4. Pin this project explicitly back to built-in Default team while global remains Team Alpha.
    store.set_project_default(&key, &builtin).unwrap();
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, chosen_by: dove_agent_model::ChosenBy::Project, .. }) if &**flow == dove_flow::BUILTIN_ID),
        "{loaded:?}"
    );

    // 5. Switch global default to Team Beta and clear this project's pin so it follows immediately.
    store.set_global_default(&saved_b.id, Some(&key)).unwrap();
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, name, chosen_by: dove_agent_model::ChosenBy::Default, .. }) if &**flow == saved_b.id.as_str() && name == "Team Beta"),
        "{loaded:?}"
    );

    // 6. Switch back to built-in Default team globally.
    store.set_global_default(&builtin, None).unwrap();
    let loaded = start_and_loaded(&dir);
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, chosen_by: dove_agent_model::ChosenBy::Builtin, .. }) if &**flow == dove_flow::BUILTIN_ID),
        "{loaded:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nested_flow_tasks_yield_seats_in_blocking_task_and_wait_agents() {
    let dir = scratch();
    // Orchestrator -> Sub (copies 2) -> Leaf (copies 2), with max_agents = 2.
    let nodes = vec![
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &["terminal"], 1, None),
        agent("sub", "agent", "Sub", "Delegates to a leaf.", &[], 2, None),
        agent("leaf", "agent", "Leaf", "Does leaf work.", &[], 2, None),
    ];
    let wires =
        vec![wire("w1", "handsWorkTo", ("lead", "hands"), ("sub", "task")), wire("w2", "handsWorkTo", ("sub", "hands"), ("leaf", "task"))];
    let path = flow_file(&dir, "NestedSeats", nodes, wires, json!({ "maxAgents": 2, "maxDepth": 3 }));

    // Force both depth-1 Sub agents to hold both global seats simultaneously
    // before either spawns its depth-2 Leaf child, and force both depth-2
    // Leaves to hold both global seats simultaneously before either finishes
    // so both Sub1 (blocking task) and Sub2 (wait_agents) must yield their
    // seats concurrently and Leaf2 finishes while Sub2 is inside wait_agents.
    let both_subs_active = Arc::new(std::sync::Barrier::new(2));
    let both_leaves_active = Arc::new(std::sync::Barrier::new(2));
    let script = move |ctx: &Context| {
        let done = results(ctx);
        match me(ctx).as_str() {
            "Flock" if done.is_empty() => tool(
                "task",
                json!({
                    "context": "",
                    "blocking": true,
                    "tasks": [
                        { "agent": "sub", "task": "branch 1", "name": "Sub1" },
                        { "agent": "sub", "task": "branch 2", "name": "Sub2" }
                    ]
                }),
            ),
            "Flock" => say("all nested tasks done"),
            // Sub1 uses blocking `task(blocking: true)` (Spawner::run_batch).
            "Sub1" if done.is_empty() => {
                both_subs_active.wait();
                tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": true,
                        "tasks": [{ "agent": "leaf", "task": "leaf 1", "name": "Leaf1" }]
                    }),
                )
            }
            "Sub1" => tool("yield", json!({ "result": format!("sub1 got: {}", done[0].1) })),
            // Sub2 uses background `task` + `wait_agents` (FlockTool::wait_agents).
            "Sub2" if done.is_empty() => {
                both_subs_active.wait();
                tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": false,
                        "tasks": [{ "agent": "leaf", "task": "leaf 2", "name": "Leaf2" }]
                    }),
                )
            }
            "Sub2" if !done.iter().any(|(name, text, _)| name == "wait_agents" && text.contains("leaf2-ok")) => {
                tool("wait_agents", json!({ "names": ["Leaf2"], "timeout_seconds": 30 }))
            }
            "Sub2" => tool("yield", json!({ "result": "sub2 got leaf2-ok" })),
            "Leaf1" => {
                both_leaves_active.wait();
                tool("yield", json!({ "result": "leaf1-ok" }))
            }
            "Leaf2" => {
                both_leaves_active.wait();
                tool("yield", json!({ "result": "leaf2-ok" }))
            }
            other => panic!("unexpected agent: {other}"),
        }
    };

    let started = Instant::now();
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("run nested");
    h.until_settled();
    assert!(started.elapsed() < Duration::from_secs(15), "nested flow stalled for {:?}", started.elapsed());
    let report = &results(&h.last_of("Flock"))[0].1;
    assert!(report.contains("leaf1-ok") && report.contains("sub2 got leaf2-ok"), "{report}");
}

/// Starting a task with `FlowChoice::Off` runs strictly as one solo agent:
/// zero `FlowRun` events, no `task`/`wait_agents`/Flock bus tools, no `# Agents`
/// section or Flock seat block in the prompt, full session reasoning effort
/// (no `first_look` downgrade), persists `"off"` in `session_flows`, keeps flow
/// off across resume and forks, and ignores `Command::Fire` cleanly.
#[test]
fn flow_off_runs_as_solo_agent_persists_and_resumes_without_flow_runs() {
    let dir = scratch();
    let agent_dir = dir.join("agent");
    let mut thinking_model = model();
    thinking_model.thinking = Some(dove_llm::ThinkingSpec {
        mode: dove_llm::ThinkingMode::AnthropicAdaptive,
        efforts: vec![dove_llm::Effort::Low, dove_llm::Effort::Medium, dove_llm::Effort::High],
        budgets: None,
    });
    let overrides = Overrides {
        thinking: Some(crate::runtime::Thinking::Level(dove_llm::Effort::High)),
        flock_thinking: Some(Some(dove_llm::Effort::Medium)),
        ..Overrides::default()
    };

    let mut h =
        Harness::start_custom(dir.clone(), Some(FlowChoice::Off), None, thinking_model.clone(), overrides.clone(), |_| say("solo answer"));
    let loaded = h.until("flow off loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        matches!(
            &loaded,
            Event::Flow(FlowEvent::Loaded { flow, name, rev: 0, chosen_by: dove_agent_model::ChosenBy::Chat, .. })
                if &**flow == dove_flow::OFF_ID && name == dove_flow::default::OFF_NAME
        ),
        "unexpected loaded event: {loaded:?}"
    );
    h.until_idle();

    h.prompt("fix the parser");
    let session_id = match h.until("session id", |event| matches!(event, Event::SessionId(_))) {
        Event::SessionId(id) => id,
        _ => unreachable!(),
    };
    h.until("solo turn done", |event| matches!(event, Event::Status(Status::Done)));

    // Zero flow runs created.
    assert!(
        !h.seen.iter().any(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. } | FlowEvent::RunFinished { .. }))),
        "FlowChoice::Off must not create FlowRuns: {:?}",
        h.seen
    );

    // Check first request: solo tools (no task/wait_agents/bus tools), host tools kept, no # Agents or seat block, full effort.
    let reqs = h.provider.requests.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    let tool_names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
    for forbidden in ["task", "wait_agents", "message", "ask_agent", "agents", "inbox", "task_add", "task_claim", "task_done", "tasks"] {
        assert!(!tool_names.contains(&forbidden), "flow-off session must not expose `{forbidden}`: {tool_names:?}");
    }
    for kept in ["read", "edit", "write", "bash", "plan"] {
        assert!(tool_names.contains(&kept), "flow-off session should keep `{kept}`: {tool_names:?}");
    }
    let full_system = req.system.join("\n\n");
    assert!(!full_system.contains("# Agents"), "flow-off prompt must omit # Agents section: {full_system}");
    assert!(full_system.contains("# Finishing"), "flow-off prompt should keep # Finishing guidance: {full_system}");
    assert!(!full_system.contains("You are @Flock"), "flow-off <agent> block must omit Flock seat block: {full_system}");
    assert!(full_system.contains("Working directory:"), "flow-off <agent> block must keep Working directory: {full_system}");
    assert_eq!(
        *h.provider.efforts.lock().unwrap(),
        vec![Some(dove_llm::Effort::High)],
        "flow-off must use full session effort without first_look downgrade"
    );

    // Command::Fire while flow is off notices without starting a run.
    h.send(Command::Fire { trigger: "t1".into(), payload: Default::default() });
    h.until("fire notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text.contains("Flow is turned off")
        )
    });
    assert!(!h.seen.iter().any(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. }))));

    // Persisted in session_flows as OFF_ID and preserved across forks.
    let store = SessionStore::open(&agent_dir).unwrap();
    let (stored_flow, chosen_by) = store.session_flow(&session_id).unwrap().expect("session_flows row");
    assert_eq!(stored_flow.id.as_str(), dove_flow::OFF_ID);
    assert_eq!(chosen_by, dove_agent_model::ChosenBy::Chat);
    let leaf = store.branch(&session_id).unwrap().last().unwrap().id.clone();
    let forked = store.fork(&session_id, &leaf).unwrap();
    assert_eq!(store.session_flow(&forked.id).unwrap().unwrap().0.id.as_str(), dove_flow::OFF_ID);
    let (side, _) = store.fork_side_thread(&session_id).unwrap();
    assert_eq!(store.session_flow(&side.id).unwrap().unwrap().0.id.as_str(), dove_flow::OFF_ID);

    // Prevent Drop from deleting `dir` before resume.
    h.dir = std::env::temp_dir().join(format!("dove-flow-e2e-off-keep-{}", uuid::Uuid::now_v7()));
    drop(h);

    // Resuming the session keeps flow off without attempting to compile the empty graph.
    let mut resumed = Harness::start_custom(dir, None, Some(session_id), thinking_model, overrides, |_| say("resumed solo"));
    let loaded = resumed.until("resumed flow off", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::OFF_ID),
        "resumed session must stay on OFF_ID: {loaded:?}"
    );
    resumed.until_idle();
    resumed.prompt("follow up");
    resumed.until("resumed turn done", |event| matches!(event, Event::Status(Status::Done)));
    assert!(
        !resumed.seen.iter().any(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. }))),
        "resumed flow-off session must not start a FlowRun"
    );
    let resumed_tools: Vec<String> = resumed.provider.requests.lock().unwrap()[0].tools.iter().map(|t| t.name.clone()).collect();
    assert!(!resumed_tools.iter().any(|t| t == "task" || t == "wait_agents"), "resumed tools: {resumed_tools:?}");
}

/// Switching to `FlowChoice::Off` (when idle or queued mid-turn) disables the
/// flow for subsequent turns, and switching back to `FlowChoice::Builtin`
/// re-enables delegation and flow runs.
#[test]
fn set_flow_toggles_between_flow_and_off_idle_and_mid_turn() {
    let dir = scratch();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, Some(FlowChoice::Builtin), None, move |ctx| {
        if let Some(tx) = entered.lock().unwrap().take() {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        if user_texts(ctx).iter().any(|text| text.contains("turn 3")) {
            say("turn 3 back on flow")
        } else if user_texts(ctx).iter().any(|text| text.contains("turn 2")) {
            say("turn 2 solo")
        } else {
            say("turn 1 builtin")
        }
    });
    h.until("builtin loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID));
    h.until_idle();

    // Turn 1 starts on Default team; mid-turn, user turns off the flow and queues turn 2.
    h.prompt("turn 1");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("turn 1 entered provider");

    h.send(Command::SetFlow { flow: FlowChoice::Off });
    h.until("deferred off notice", |event| {
        matches!(
            event,
            Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Info, text, .. })
                if text == "Will turn off the flow after this turn."
        )
    });
    h.prompt("turn 2");

    release_tx.send(()).unwrap();
    h.until("turn 1 run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    h.until(
        "off loaded after turn 1",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::OFF_ID),
    );
    let runs_before_turn2 = h.seen.iter().filter(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. }))).count();
    assert_eq!(runs_before_turn2, 1);

    // Queued turn 2 runs with flow off: no new RunStarted, no task tool.
    h.until("turn 2 done", |event| matches!(event, Event::Status(Status::Done)));
    let runs_after_turn2 = h.seen.iter().filter(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. }))).count();
    assert_eq!(runs_after_turn2, 1, "turn 2 must run without a FlowRun");
    let turn2_req = h
        .provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .find(|ctx| user_texts(ctx).iter().any(|text| text.contains("turn 2")))
        .cloned()
        .expect("turn 2 request");
    assert!(
        !turn2_req.tools.iter().any(|t| t.name == "task" || t.name == "wait_agents"),
        "turn 2 must not have task/wait_agents: {:?}",
        turn2_req.tools.iter().map(|t| &t.name).collect::<Vec<_>>()
    );

    // Toggle back to Builtin while idle: applies immediately and turn 3 runs with a FlowRun and task tool again.
    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until("builtin re-loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID));

    h.prompt("turn 3");
    h.until("turn 3 run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    let runs_after_turn3 = h.seen.iter().filter(|ev| matches!(ev, Event::Flow(FlowEvent::RunStarted { .. }))).count();
    assert_eq!(runs_after_turn3, 2, "turn 3 must run a FlowRun again");
    let turn3_req = h
        .provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .find(|ctx| user_texts(ctx).iter().any(|text| text.contains("turn 3")))
        .cloned()
        .expect("turn 3 request");
    assert!(turn3_req.tools.iter().any(|t| t.name == "task"), "turn 3 must have task tool again");
}

/// Project and global default set to `OFF_ID` resolve cleanly to solo mode
/// without reading any file from disk.
#[test]
fn off_id_as_project_and_global_default_starts_sessions_with_flow_off() {
    let dir = scratch();
    let agent_dir = dir.join("agent");
    let project_dir = dir.join("project");
    let key = dove_flow::store::project_key(&project_dir);
    let store = dove_flow::FlowStore::open(&agent_dir);
    let off = dove_flow::FlowId::new(dove_flow::OFF_ID);
    let kept = std::env::temp_dir().join(format!("dove-flow-e2e-off-default-keep-{}", uuid::Uuid::now_v7()));

    store.set_project_default(&key, &off).unwrap();
    let mut h1 = Harness::start(dir.clone(), None, None, |_| say("ok"));
    let loaded = h1.until("project default off", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, chosen_by: dove_agent_model::ChosenBy::Project, .. }) if &**flow == dove_flow::OFF_ID),
        "{loaded:?}"
    );
    h1.dir = kept.clone();
    drop(h1);

    store.set_global_default(&off, Some(&key)).unwrap();
    let mut h2 = Harness::start(dir, None, None, |_| say("ok"));
    let loaded = h2.until("global default off", |event| matches!(event, Event::Flow(FlowEvent::Loaded { .. })));
    assert!(
        matches!(&loaded, Event::Flow(FlowEvent::Loaded { flow, chosen_by: dove_agent_model::ChosenBy::Default, .. }) if &**flow == dove_flow::OFF_ID),
        "{loaded:?}"
    );
}

/// Whether `ctx` is an in-place compaction notes request.
fn is_compaction_notes(ctx: &Context) -> bool {
    user_texts(ctx).last().is_some_and(|text| text.starts_with(crate::session::COMPACTION_IN_PLACE_PROMPT.trim()))
}

/// Issue #916: on an Entry-mode custom flow (`OnPrompt -> AskMeFirst -> Lead ->
/// PostReviewer -> ReportToYou`), queueing a follow-up prompt while the entry
/// agent is working must let Prompt 1 settle and run its post-entry agent, and
/// must run Prompt 2 as a fresh flow run (including `AskMeFirst` and a new run
/// id) through `on_prompt`.
#[test]
fn entry_flow_queued_follow_up_waits_for_post_entry_and_starts_fresh_run() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        json!({ "id": "gate", "at": [0, 0], "kind": "askMeFirst", "question": "Proceed with task?" }),
        agent("lead", "teamLead", "Orchestrator", "Handles the task.", &[], 1, None),
        agent("post", "agent", "Auditor", "Reviews the lead's answer.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("gate", "ask")),
        wire("w2", "runsNext", ("gate", "approved"), ("lead", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w4", "runsNext", ("lead", "then"), ("post", "start")),
        wire("w5", "results", ("lead", "result"), ("post", "inputs")),
        wire("w6", "runsNext", ("post", "then"), ("rep", "report")),
        wire("w7", "results", ("post", "result"), ("rep", "results")),
    ];
    let path = whole_flow_file(&dir, "PreAndPost", nodes, wires);

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, move |ctx| match me(ctx).as_str() {
        "Flock" => {
            let last = user_texts(ctx).pop().unwrap_or_default();
            if last.contains("first task") {
                if let Some(tx) = entered.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(10));
                }
                say("first answer")
            } else {
                say("second answer")
            }
        }
        name if name.starts_with("Auditor") => {
            let input = user_texts(ctx).join("\n");
            tool("yield", json!({ "result": format!("reviewed: {input}") }))
        }
        other => panic!("unexpected agent: {other}"),
    });
    h.until_idle();

    // Prompt 1 starts Run 1 and pauses at AskMeFirst.
    h.prompt("first task");
    let Event::ApprovalRequested(gate1) = h.until("first AskMeFirst", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    assert_eq!(gate1.title, "Proceed with task?");
    h.send(Command::Respond { approval: gate1.id, option: "approve".into() });

    // Wait until the entry agent is actively running Prompt 1's turn and drain
    // its initial `Event::Effort`, then queue Prompt 2 and synchronize via
    // `SetThinking` so `busy_command` has already pushed Prompt 2 into
    // `follow_ups` before Prompt 1 finishes.
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("entry agent started Prompt 1");
    h.until("first turn effort", |event| matches!(event, Event::Effort(_)));
    h.prompt("second task");
    h.send(Command::SetThinking { level: None });
    h.until("follow-up queued", |event| matches!(event, Event::Effort(_)));

    release_tx.send(()).unwrap();

    // Prompt 1 must settle its post-entry node and emit RunFinished before Run 2
    // starts, and Prompt 2 must hit AskMeFirst again in a fresh run.
    let Event::Flow(FlowEvent::RunFinished { run: run1, .. }) =
        h.until("first run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };
    let Event::ApprovalRequested(gate2) = h.until("second AskMeFirst", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    assert_eq!(gate2.title, "Proceed with task?");
    h.send(Command::Respond { approval: gate2.id, option: "approve".into() });

    let Event::Flow(FlowEvent::RunFinished { run: run2, .. }) =
        h.until("second run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };

    assert_ne!(run1, run2, "Prompt 2 must start a fresh FlowRun rather than reusing Run 1");

    let run1_start = h.seen.iter().position(|e| matches!(e, Event::Flow(FlowEvent::RunStarted { run, .. }) if *run == run1)).unwrap();
    let run1_end = h.seen.iter().position(|e| matches!(e, Event::Flow(FlowEvent::RunFinished { run, .. }) if *run == run1)).unwrap();
    let run2_start = h.seen.iter().position(|e| matches!(e, Event::Flow(FlowEvent::RunStarted { run, .. }) if *run == run2)).unwrap();
    let run2_end = h.seen.iter().position(|e| matches!(e, Event::Flow(FlowEvent::RunFinished { run, .. }) if *run == run2)).unwrap();
    assert!(run1_start < run1_end && run1_end < run2_start && run2_start < run2_end, "runs must execute strictly sequentially");

    let post_inputs: Vec<String> = h
        .provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|ctx| me(ctx).starts_with("Auditor"))
        .map(|ctx| user_texts(ctx).join("\n"))
        .collect();
    assert_eq!(post_inputs.len(), 2, "post-entry reviewer must run once per prompt: {post_inputs:?}");
    assert!(post_inputs[0].contains("first answer"), "Run 1 post-entry node must see Prompt 1's answer: {:?}", post_inputs[0]);
    assert!(post_inputs[1].contains("second answer"), "Run 2 post-entry node must see Prompt 2's answer: {:?}", post_inputs[1]);
}

/// Issue #916: prompts (and steers) queued while `/compact` runs in a
/// Conductor-mode flow must dispatch through `on_prompt` and run the flow graph
/// rather than executing solo LLM turns on the conductor.
#[test]
fn prompt_queued_during_compact_runs_conductor_flow() {
    let dir = scratch();
    std::fs::write(
        dir.join("agent").join("config.json"),
        r#"{"guards":{"off":["builtin/spend-velocity"]},"compaction":{"keepRecentTokens":1}}"#,
    )
    .unwrap();
    let nodes = vec![
        on_prompt(),
        agent("a1", "agent", "Alpha", "Does part one.", &[], 1, None),
        agent("a2", "agent", "Beta", "Does part two.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("a1", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("a1", "task")),
        wire("w3", "runsNext", ("p", "then"), ("a2", "start")),
        wire("w4", "handsWorkTo", ("p", "task"), ("a2", "task")),
        wire("w5", "runsNext", ("a1", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("a2", "then"), ("rep", "report")),
        wire("w7", "results", ("a1", "result"), ("rep", "results")),
        wire("w8", "results", ("a2", "result"), ("rep", "results")),
    ];
    let path = whole_flow_file(&dir, "CompactConductor", nodes, wires);

    let (compacting_tx, compacting_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let compacting = Mutex::new(Some(compacting_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, move |ctx| {
        if is_compaction_notes(ctx) {
            if let Some(tx) = compacting.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            return say("## Goal\nCompacted conductor history.");
        }
        match me(ctx).as_str() {
            name if name.starts_with("Alpha") => {
                let task = user_texts(ctx).join("\n");
                tool("yield", json!({ "result": format!("alpha: {task}") }))
            }
            name if name.starts_with("Beta") => {
                let task = user_texts(ctx).join("\n");
                tool("yield", json!({ "result": format!("beta: {task}") }))
            }
            // Conductor report summarizer (no agent prompt block) vs unexpected solo turn.
            "" => say(&format!("conductor summary {}", "x".repeat(400))),
            other => say(&format!("UNEXPECTED SOLO TURN FOR {other}")),
        }
    });
    h.until_idle();

    for prompt in ["one", "two", "three"] {
        h.prompt(prompt);
        h.until("conductor run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
        h.until("conductor done", |event| matches!(event, Event::Status(Status::Done)));
    }

    // Trigger `/compact`, block in compaction notes, queue both a Steer and a
    // Prompt while compacting, synchronize with `SetThinking`, then release.
    h.send(Command::Compact);
    compacting_rx.recv_timeout(Duration::from_secs(10)).expect("compaction notes started");
    h.send(Command::Steer { text: "after compact steer".into(), attachments: Vec::new() });
    h.prompt("after compact prompt");
    h.send(Command::SetThinking { level: None });
    h.until("queued during compact", |event| matches!(event, Event::Effort(_)));
    release_tx.send(()).unwrap();

    let compaction = h.until("compaction done", |event| {
        matches!(
            event,
            Event::Compaction(dove_agent_model::CompactionEvent::Done { .. } | dove_agent_model::CompactionEvent::Failed { .. })
        )
    });
    assert!(matches!(compaction, Event::Compaction(dove_agent_model::CompactionEvent::Done { .. })), "{compaction:?}");

    // Both queued prompts must execute as full Conductor flow runs (#4 and #5).
    h.until("fourth conductor run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    h.until("fifth conductor run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let finished_runs: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Flow(FlowEvent::RunFinished { run, .. }) => Some(run.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(finished_runs.len(), 5, "expected 3 initial + 2 post-compact conductor runs: {finished_runs:?}");

    let reqs = h.provider.requests.lock().unwrap();
    let alpha_tasks: Vec<String> = reqs.iter().filter(|ctx| me(ctx).starts_with("Alpha")).map(|ctx| user_texts(ctx).join("\n")).collect();
    let beta_tasks: Vec<String> = reqs.iter().filter(|ctx| me(ctx).starts_with("Beta")).map(|ctx| user_texts(ctx).join("\n")).collect();
    assert!(alpha_tasks.iter().any(|t| t.contains("after compact steer")), "{alpha_tasks:?}");
    assert!(beta_tasks.iter().any(|t| t.contains("after compact steer")), "{beta_tasks:?}");
    assert!(alpha_tasks.iter().any(|t| t.contains("after compact prompt")), "{alpha_tasks:?}");
    assert!(beta_tasks.iter().any(|t| t.contains("after compact prompt")), "{beta_tasks:?}");

    let solo_turns: Vec<Context> = reqs.iter().filter(|ctx| me(ctx) == "Flock" && !is_compaction_notes(ctx)).cloned().collect();
    assert!(solo_turns.is_empty(), "conductor must not execute solo LLM turns: {solo_turns:?}");
}

/// Issue #916: a prompt queued while `/compact` runs in an Entry-mode custom
/// flow must dispatch through `on_prompt` so a fresh `FlowRun`, pre-entry nodes
/// (`AskMeFirst`), and post-entry nodes all execute normally.
#[test]
fn prompt_queued_during_compact_runs_entry_flow_with_pre_and_post_nodes() {
    let dir = scratch();
    std::fs::write(
        dir.join("agent").join("config.json"),
        r#"{"guards":{"off":["builtin/spend-velocity"]},"compaction":{"keepRecentTokens":1}}"#,
    )
    .unwrap();
    let nodes = vec![
        on_prompt(),
        json!({ "id": "gate", "at": [0, 0], "kind": "askMeFirst", "question": "Approve entry run?" }),
        agent("lead", "teamLead", "Orchestrator", "Handles the task.", &[], 1, None),
        agent("post", "agent", "Auditor", "Reviews the lead's answer.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("gate", "ask")),
        wire("w2", "runsNext", ("gate", "approved"), ("lead", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w4", "runsNext", ("lead", "then"), ("post", "start")),
        wire("w5", "results", ("lead", "result"), ("post", "inputs")),
        wire("w6", "runsNext", ("post", "then"), ("rep", "report")),
        wire("w7", "results", ("post", "result"), ("rep", "results")),
    ];
    let path = whole_flow_file(&dir, "CompactEntry", nodes, wires);

    let (compacting_tx, compacting_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let compacting = Mutex::new(Some(compacting_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, move |ctx| {
        if is_compaction_notes(ctx) {
            if let Some(tx) = compacting.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
            return say("## Goal\nCompacted entry history.");
        }
        match me(ctx).as_str() {
            "Flock" => {
                let last = user_texts(ctx).pop().unwrap_or_default();
                say(&format!("entry reply to {last} {}", "x".repeat(400)))
            }
            name if name.starts_with("Auditor") => {
                let input = user_texts(ctx).join("\n");
                tool("yield", json!({ "result": format!("post ok: {input}") }))
            }
            other => panic!("unexpected agent: {other}"),
        }
    });
    h.until_idle();

    for prompt in ["one", "two", "three"] {
        h.prompt(prompt);
        let Event::ApprovalRequested(gate) = h.until("AskMeFirst", |event| matches!(event, Event::ApprovalRequested(_))) else {
            unreachable!()
        };
        h.send(Command::Respond { approval: gate.id, option: "approve".into() });
        h.until("entry run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    }

    h.send(Command::Compact);
    compacting_rx.recv_timeout(Duration::from_secs(10)).expect("compaction notes started");
    h.prompt("after compact entry");
    h.send(Command::SetThinking { level: None });
    h.until("queued during compact", |event| matches!(event, Event::Effort(_)));
    release_tx.send(()).unwrap();

    let compaction = h.until("compaction done", |event| {
        matches!(
            event,
            Event::Compaction(dove_agent_model::CompactionEvent::Done { .. } | dove_agent_model::CompactionEvent::Failed { .. })
        )
    });
    assert!(matches!(compaction, Event::Compaction(dove_agent_model::CompactionEvent::Done { .. })), "{compaction:?}");

    // The queued prompt must enter a fresh flow run and hit AskMeFirst first.
    let Event::ApprovalRequested(gate4) = h.until("post-compact AskMeFirst", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    assert_eq!(gate4.title, "Approve entry run?");
    h.send(Command::Respond { approval: gate4.id, option: "approve".into() });

    h.until("fourth entry run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let finished_runs: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Flow(FlowEvent::RunFinished { run, .. }) => Some(run.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(finished_runs.len(), 4, "expected 3 initial + 1 post-compact entry run: {finished_runs:?}");

    let post_inputs: Vec<String> = h
        .provider
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|ctx| me(ctx).starts_with("Auditor"))
        .map(|ctx| user_texts(ctx).join("\n"))
        .collect();
    assert_eq!(post_inputs.len(), 4, "post-entry reviewer must run for the post-compact prompt too");
    assert!(
        post_inputs[3].contains("entry reply to after compact entry"),
        "Run 4 post-entry node must see the post-compact entry reply: {:?}",
        post_inputs[3]
    );
}

/// Issue #916: Default team follow-ups queued during a turn still run cleanly
/// after the first turn settles, each in its own flow run with conversation
/// history preserved.
#[test]
fn default_team_queued_follow_up_runs_after_first_turn_as_fresh_run() {
    let dir = scratch();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, None, None, move |ctx| {
        let last = user_texts(ctx).pop().unwrap_or_default();
        if last == "first default" {
            if let Some(tx) = entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        say(&format!("reply to {last}"))
    });
    h.until_idle();

    h.prompt("first default");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("Default team started first turn");
    h.until("first default effort", |event| matches!(event, Event::Effort(_)));
    h.prompt("second default");
    h.send(Command::SetThinking { level: None });
    h.until("follow-up queued", |event| matches!(event, Event::Effort(_)));
    release_tx.send(()).unwrap();

    let Event::Flow(FlowEvent::RunFinished { run: run1, .. }) =
        h.until("first default run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };
    let Event::Flow(FlowEvent::RunFinished { run: run2, .. }) =
        h.until("second default run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };

    assert_ne!(run1, run2, "each Default team prompt should settle its own FlowRun");
    let lead_reqs = h.requests_of("Flock");
    assert_eq!(lead_reqs.len(), 2);
    assert_eq!(user_texts(&lead_reqs[0]), ["first default"]);
    assert_eq!(user_texts(&lead_reqs[1]), ["first default", "second default"]);
}

/// Issue #916: on an Entry-mode flow with no post-entry nodes (so `entry_done`
/// settles synchronously inside `settle()`), a follow-up queued during Prompt 1
/// still drains immediately via `on_prompt` and runs pre-entry nodes for
/// Prompt 2.
#[test]
fn entry_flow_without_post_nodes_drains_queued_follow_up_through_on_prompt() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        json!({ "id": "gate", "at": [0, 0], "kind": "askMeFirst", "question": "Confirm sync entry?" }),
        agent("lead", "teamLead", "Orchestrator", "Handles the task.", &[], 1, None),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("gate", "ask")),
        wire("w2", "runsNext", ("gate", "approved"), ("lead", "start")),
        wire("w3", "handsWorkTo", ("p", "task"), ("lead", "task")),
    ];
    let path = whole_flow_file(&dir, "PreOnlySync", nodes, wires);

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));

    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, move |ctx| {
        let last = user_texts(ctx).pop().unwrap_or_default();
        if last == "sync one" {
            if let Some(tx) = entered.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        say(&format!("done {last}"))
    });
    h.until_idle();

    h.prompt("sync one");
    let Event::ApprovalRequested(gate1) = h.until("first gate", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    h.send(Command::Respond { approval: gate1.id, option: "approve".into() });

    entered_rx.recv_timeout(Duration::from_secs(10)).expect("entry started sync one");
    h.until("sync one effort", |event| matches!(event, Event::Effort(_)));
    h.prompt("sync two");
    h.send(Command::SetThinking { level: None });
    h.until("follow-up queued", |event| matches!(event, Event::Effort(_)));
    release_tx.send(()).unwrap();

    let Event::Flow(FlowEvent::RunFinished { run: run1, .. }) =
        h.until("run1 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };
    let Event::ApprovalRequested(gate2) = h.until("second gate", |event| matches!(event, Event::ApprovalRequested(_))) else {
        unreachable!()
    };
    h.send(Command::Respond { approval: gate2.id, option: "approve".into() });
    let Event::Flow(FlowEvent::RunFinished { run: run2, .. }) =
        h.until("run2 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })))
    else {
        unreachable!()
    };
    assert_ne!(run1, run2);
}

/// Initialize a minimal git repository in `project` so isolated worktree tests
/// have a committed HEAD to branch from.
fn init_git_repo(project: &Path) {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(project)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(project.join("README.md"), "# repo\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-q", "-m", "init"]);
}

/// Directory names directly under `<agent_dir>/worktrees/`.
fn worktree_session_dirs(agent_dir: &Path) -> Vec<String> {
    let root = agent_dir.join("worktrees");
    if !root.exists() {
        return Vec::new();
    }
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// On a brand-new chat's first prompt in an Entry-mode flow, the real SQLite
/// session ID must be created before `FlowRun` freezes its `Spawner`, so
/// post-entry isolated workers put their worktrees and held-merge metadata
/// under `worktrees/<session_id>/` (visible to `held_merges`) rather than an
/// ephemeral `cache_key` UUID.
#[test]
fn first_turn_entry_flow_puts_isolated_worker_worktrees_and_held_merges_under_session_id() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    let agent_dir = dir.join("agent");
    init_git_repo(&project);

    let mut post = agent("post", "agent", "PostWorker", "Applies the change in its own worktree.", &["editFiles"], 1, None);
    post["limits"]["ownWorktree"] = json!(true);
    post["limits"]["merge"] = json!("review");
    let nodes = vec![on_prompt(), agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None), post, report()];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("lead", "then"), ("post", "start")),
        wire("w4", "results", ("lead", "result"), ("post", "inputs")),
        wire("w5", "runsNext", ("post", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "PostReview", nodes, wires);

    let script = |ctx: &Context| match me(ctx).as_str() {
        "Flock" => say("ready for post worker"),
        "Postworker1" if results(ctx).is_empty() => tool("write", json!({ "path": "post.txt", "content": "from post worker\n" })),
        "Postworker1" => tool("yield", json!({ "result": "post done" })),
        other => panic!("unexpected agent: {other}"),
    };

    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("ship it");
    let finished = h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    assert!(matches!(finished, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Success, .. })), "{finished:?}");

    let session_ids: Vec<Arc<str>> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::SessionId(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(session_ids.len(), 1, "Event::SessionId should be emitted once: {session_ids:?}");
    let session = session_ids[0].clone();

    let store = Arc::new(SessionStore::open(&agent_dir).unwrap());
    let recent = store.list_recent(&project, 10).unwrap();
    assert_eq!(recent.len(), 1, "exactly one SQLite session should exist: {recent:?}");
    assert_eq!(recent[0].id, session, "emitted SessionId must match SQLite session row");

    // Entry agent's prompt() must not double-open a turn.
    let turn_starts = store
        .branch(&session)
        .unwrap()
        .into_iter()
        .filter(|entry| matches!(&entry.body, crate::session::EntryBody::Custom { custom_type, .. } if custom_type == crate::session::context::TURN_START))
        .count();
    assert_eq!(turn_starts, 1, "first turn should record exactly one TURN_START");

    // The run must be bound to the real session ID in both SQLite and the Runs record.
    assert!(store.last_flow_run(&session).unwrap().is_some(), "flow_runs row should be bound to the session");
    let run_id = h
        .seen
        .iter()
        .find_map(|event| match event {
            Event::Flow(FlowEvent::RunStarted { run, .. }) => Some(run.to_string()),
            _ => None,
        })
        .expect("RunStarted emitted");
    let record = dove_flow::runs::RunStore::open(&agent_dir).find(&run_id).expect("run record saved");
    assert_eq!(record.session().as_deref(), Some(&*session), "run record should carry the real session ID");

    // Worktree and held-merge sidecar must live exclusively under worktrees/<session_id>/.
    assert_eq!(
        worktree_session_dirs(&agent_dir),
        vec![session.to_string()],
        "worktrees/ must only contain the real session ID (no ephemeral cache_key dir)"
    );
    let held = crate::subagent::isolation::held_merges(&agent_dir, &session);
    assert_eq!(held.len(), 1, "held_merges(&agent_dir, &session) must find the held worker: {held:?}");
    assert_eq!((held[0].worker.as_str(), held[0].files.as_slice()), ("Postworker1", ["post.txt".to_owned()].as_slice()));
    assert!(!project.join("post.txt").exists(), "held merge must not touch the main tree yet");
    assert_eq!(
        std::fs::read_to_string(agent_dir.join("worktrees").join(&*session).join("Postworker1").join("post.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "from post worker\n"
    );

    // Merging the held worker through the UI entry point succeeds cleanly.
    let merged = crate::subagent::isolation::merge_held(&agent_dir, &session, "Postworker1").unwrap();
    assert_eq!(merged, ["post.txt"]);
    assert_eq!(std::fs::read_to_string(project.join("post.txt")).unwrap().replace("\r\n", "\n"), "from post worker\n");

    // The Flock bus also recorded the worker under the real SQLite session ID.
    let worker_items = crate::worker_transcript(&store, &session, "Postworker1").unwrap();
    assert!(!worker_items.is_empty(), "Postworker1 transcript should be stored under session {session}");
}

/// On a brand-new chat's first prompt in an Entry-mode flow, a failing
/// post-entry isolated worker must save its `.patch` under
/// `worktrees/<session_id>/` so `saved_changes(&agent_dir, &session_id)` finds it.
#[test]
fn first_turn_entry_flow_puts_failed_isolated_worker_saved_patch_under_session_id() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    let agent_dir = dir.join("agent");
    init_git_repo(&project);

    let mut post = agent("post", "agent", "PostWorker", "Writes a draft then fails.", &["editFiles"], 1, None);
    post["limits"]["ownWorktree"] = json!(true);
    post["limits"]["merge"] = json!("patch");
    let nodes = vec![on_prompt(), agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None), post, report()];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("lead", "then"), ("post", "start")),
        wire("w4", "results", ("lead", "result"), ("post", "inputs")),
        wire("w5", "runsNext", ("post", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "PostFailed", nodes, wires);

    let script = |ctx: &Context| match me(ctx).as_str() {
        "Flock" => say("hand off to worker"),
        "Postworker1" if results(ctx).is_empty() => tool("write", json!({ "path": "draft.txt", "content": "partial work\n" })),
        "Postworker1" => tool("yield", json!({ "failed": "checks failed" })),
        other => panic!("unexpected agent: {other}"),
    };

    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("try it");
    h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let session = session_of(&h);
    assert_eq!(worktree_session_dirs(&agent_dir), vec![session.to_string()]);
    let saved = crate::subagent::isolation::saved_changes(&agent_dir, &session);
    assert_eq!(saved.len(), 1, "saved_changes must find the failed worker's patch under session ID: {saved:?}");
    assert_eq!((saved[0].worker.as_str(), saved[0].files.as_slice()), ("Postworker1", ["draft.txt".to_owned()].as_slice()));
    assert!(!project.join("draft.txt").exists(), "failed worker must not merge into the main tree");
}

/// On a brand-new chat in an Entry-mode flow, firing a secondary trigger that
/// runs a pre-entry isolated worker before reaching the entry agent must also
/// put that worker's worktree and held-merge metadata under the same real
/// SQLite session ID the entry agent uses.
#[test]
fn first_turn_entry_flow_puts_pre_entry_isolated_worker_under_session_id() {
    let dir = scratch();
    allow_everything(&dir);
    let project = dir.join("project");
    let agent_dir = dir.join("agent");
    init_git_repo(&project);

    let mut pre = agent("pre", "agent", "PreWorker", "Prepares files before the lead.", &["editFiles"], 1, None);
    pre["limits"]["ownWorktree"] = json!(true);
    pre["limits"]["merge"] = json!("review");
    let nodes = vec![
        on_prompt(),
        json!({ "id": "fs", "at": [0, 0], "kind": "onFileSave", "pattern": "*.rs" }),
        pre,
        agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("fs", "then"), ("pre", "start")),
        wire("w4", "handsWorkTo", ("fs", "task"), ("pre", "task")),
        wire("w5", "runsNext", ("pre", "then"), ("lead", "start")),
        wire("w6", "results", ("pre", "result"), ("lead", "inputs")),
        wire("w7", "runsNext", ("lead", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "PreAndEntry", nodes, wires);

    let script = |ctx: &Context| match me(ctx).as_str() {
        "Preworker1" if results(ctx).is_empty() => tool("write", json!({ "path": "pre.txt", "content": "from pre worker\n" })),
        "Preworker1" => tool("yield", json!({ "result": "pre done" })),
        "Flock" => say("entry finished"),
        other => panic!("unexpected agent: {other}"),
    };

    let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.send(Command::Fire {
        trigger: "fs".into(),
        payload: dove_agent_model::TriggerPayload { text: "saved src/lib.rs".into(), data: None, files: Vec::new() },
    });
    let finished = h.until("the run's end", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    assert!(
        matches!(finished, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Failure(_), .. })),
        "held-for-review pre-entry worker stops downstream entry node cleanly: {finished:?}"
    );
    // Wait for the Entry-mode fallback in run_flow (`add_user_input` + `conducted`) to settle.
    h.until_idle();

    let session_ids: Vec<Arc<str>> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::SessionId(id) => Some(id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(session_ids.len(), 1, "Event::SessionId should be emitted once: {session_ids:?}");
    let session = session_ids[0].clone();

    assert_eq!(worktree_session_dirs(&agent_dir), vec![session.to_string()]);
    let held = crate::subagent::isolation::held_merges(&agent_dir, &session);
    assert_eq!(held.len(), 1, "held_merges must find the pre-entry worker under session ID: {held:?}");
    assert_eq!((held[0].worker.as_str(), held[0].files.as_slice()), ("Preworker1", ["pre.txt".to_owned()].as_slice()));

    // The Flock bus also recorded the pre-entry worker under the real session ID.
    let store = Arc::new(SessionStore::open(&agent_dir).unwrap());
    let worker_items = crate::worker_transcript(&store, &session, "Preworker1").unwrap();
    assert!(!worker_items.is_empty(), "Preworker1 transcript should be stored under session {session}");
}

/// Start a session with a pre-compiled flow installed directly on `Shared`
/// (bypassing static F12 validation so runtime handling of an agent node when
/// `max_depth == 0` can be exercised directly).
fn start_with_compiled(
    dir: PathBuf,
    compiled: crate::flow::Compiled,
    script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static,
) -> Harness {
    let provider = Arc::new(FakeProvider { script: Box::new(script), requests: Mutex::new(Vec::new()), efforts: Mutex::new(Vec::new()) });
    let mut providers = Providers::default();
    providers.register(provider.clone());
    let agent_dir = dir.join("agent");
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
    let options = StartOptions { cwd: dir.join("project"), model: None, resume: None, flow: Some(FlowChoice::Builtin) };
    let (shared, resume, warning) = super::prepare(deps, &options, Hooks::default()).unwrap();
    shared.set_flow(Arc::new(compiled), dove_agent_model::ChosenBy::Chat, FlowChoice::Builtin);

    let (commands_tx, commands_rx) = smol::channel::unbounded::<Command>();
    let (events_tx, events_rx) = smol::channel::unbounded::<Event>();
    let (inbox_tx, inbox_rx) = std::sync::mpsc::channel::<crate::agent_loop::Inbox>();
    let forward = inbox_tx.clone();
    std::thread::Builder::new()
        .name("dove-agent-commands-test".into())
        .spawn(move || {
            while let Ok(command) = commands_rx.recv_blocking() {
                if forward.send(crate::agent_loop::Inbox::Ui(command)).is_err() {
                    return;
                }
            }
            let _ = forward.send(crate::agent_loop::Inbox::Ui(Command::Close));
        })
        .unwrap();
    let emit: crate::agent_loop::Emit = Arc::new(move |event| {
        let _ = events_tx.try_send(event);
    });
    let agent = crate::agent_loop::Agent::main(shared, options, resume, inbox_tx, inbox_rx, emit);
    std::thread::Builder::new().name("dove-agent-test".into()).spawn(move || agent.run_main(warning)).unwrap();
    let session = Session::new(commands_tx, events_rx);
    let events = session.events();
    Harness { session, events, seen: Vec::new(), provider, dir }
}

/// Issue #918: if a conductor flow attempts to spawn a nested agent when
/// `max_depth == 0` (so `Agent::spawner()` returns `None`), the run fails
/// gracefully with a clear error, closes its turn, and leaves `flow_busy() ==
/// false` so `Command::SetFlow` switches immediately and later prompts succeed.
#[test]
fn max_depth_zero_conductor_agent_spawn_fails_cleanly_without_bricking_session() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        agent("a1", "agent", "Alpha", "Does part one.", &[], 1, None),
        agent("a2", "agent", "Beta", "Does part two.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("a1", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("a1", "task")),
        wire("w3", "runsNext", ("p", "then"), ("a2", "start")),
        wire("w4", "handsWorkTo", ("p", "task"), ("a2", "task")),
        wire("w5", "runsNext", ("a1", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("a2", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "BlockedConductor", nodes, wires);
    let flow = dove_flow::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut compiled = crate::flow::compile::compile(&flow, &[], crate::roles::Routing::Inherit).unwrap();
    compiled.limits.max_depth = 0;

    let mut h = start_with_compiled(dir, compiled, |ctx| {
        if ctx.system.iter().any(|s| s.starts_with("Condense this report")) {
            return say("Run failed summary.");
        }
        say("Recovered on default team.")
    });
    h.until("loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "BlockedConductor"));
    h.until_idle();

    h.prompt("try spawning workers");
    let finished = h.until("failed run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    match finished {
        Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Failure(reason), .. }) => {
            assert!(reason.contains("max nesting depth is 0"), "expected clear max_depth error, got: {reason}");
        }
        other => panic!("expected RunOutcome::Failure, got: {other:?}"),
    }
    let status = h.until("conductor failed status", |event| matches!(event, Event::Status(Status::Failed(_))));
    assert!(matches!(status, Event::Status(Status::Failed(ref reason)) if reason.contains("max nesting depth is 0")), "{status:?}");
    assert!(
        h.seen.iter().any(|event| matches!(
            event,
            Event::Flow(FlowEvent::Node { node, state: dove_agent_model::NodeState::Failed(reason), .. })
                if (&**node == "a1" || &**node == "a2") && reason.contains("max nesting depth is 0")
        )),
        "failed agent node state must be emitted: {:#?}",
        h.seen
    );

    // Session must not be bricked: SetFlow switches immediately without deferring.
    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until(
        "Default team loaded immediately",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
    assert!(
        !notices(&h).iter().any(|text| text.contains("Will switch")),
        "SetFlow must not be deferred after failed max_depth: 0 run: {:?}",
        notices(&h)
    );

    // Subsequent prompt succeeds on the new flow.
    h.prompt("after switch");
    h.until("post-switch done", |event| matches!(event, Event::Status(Status::Done)));
    let next_finished = h.until("post-switch run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    assert!(
        matches!(next_finished, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Success, .. })),
        "{next_finished:?}"
    );
}

/// Issue #918: if an entry-mode flow attempts to spawn a post-entry agent when
/// `max_depth == 0`, the entry turn runs, the post-entry agent fails cleanly
/// with a clear error, and the session settles so `Command::SetFlow` switches
/// immediately and later prompts succeed.
#[test]
fn max_depth_zero_entry_post_agent_spawn_fails_cleanly_without_bricking_session() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        agent("lead", "teamLead", "Orchestrator", "Handles entry turn.", &[], 1, None),
        agent("worker", "agent", "Worker", "Post-entry helper.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
        wire("w3", "runsNext", ("lead", "then"), ("worker", "start")),
        wire("w4", "results", ("lead", "result"), ("worker", "inputs")),
        wire("w5", "runsNext", ("worker", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "BlockedEntryPost", nodes, wires);
    let flow = dove_flow::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut compiled = crate::flow::compile::compile(&flow, &[], crate::roles::Routing::Inherit).unwrap();
    compiled.limits.max_depth = 0;

    let mut h = start_with_compiled(dir, compiled, |ctx| {
        if user_texts(ctx).iter().any(|text| text.contains("after switch")) {
            say("Recovered after entry post-step failure.")
        } else {
            say("Entry lead reply.")
        }
    });
    h.until("loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "BlockedEntryPost"));
    h.until_idle();

    h.prompt("run entry then blocked worker");
    let finished = h.until("failed post-entry run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    match finished {
        Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Failure(reason), .. }) => {
            assert!(reason.contains("max nesting depth is 0"), "expected clear max_depth error, got: {reason}");
        }
        other => panic!("expected RunOutcome::Failure, got: {other:?}"),
    }
    assert!(
        h.seen.iter().any(|event| matches!(
            event,
            Event::Flow(FlowEvent::Node { node, state: dove_agent_model::NodeState::Failed(reason), .. })
                if &**node == "worker" && reason.contains("max nesting depth is 0")
        )),
        "blocked worker node must be marked Failed: {:#?}",
        h.seen
    );

    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until(
        "Default team loaded immediately",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
    assert!(
        !notices(&h).iter().any(|text| text.contains("Will switch")),
        "SetFlow must not be deferred after settled failed run: {:?}",
        notices(&h)
    );

    h.prompt("after switch");
    h.until("post-switch done", |event| matches!(event, Event::Status(Status::Done)));
    let next_finished = h.until("post-switch run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    assert!(
        matches!(next_finished, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Success, .. })),
        "{next_finished:?}"
    );
}

/// Write a flow file at `path` with an explicit `rev` and validated graph.
fn write_trigger_flow(path: &Path, id: &str, name: &str, rev: u32, nodes: Vec<Json>, wires: Vec<Json>) {
    let file = json!({
        "format": "dove-flow",
        "version": 1,
        "id": id,
        "name": name,
        "rev": rev,
        "limits": { "budget": null, "maxAgents": 8, "maxDepth": 2 },
        "talk": "wired",
        "graph": { "nodes": nodes, "wires": wires },
        "swarms": {}
    });
    let text = serde_json::to_string_pretty(&file).unwrap();
    let flow = dove_flow::parse(&text).unwrap();
    let errors: Vec<_> = dove_flow::validate(&flow).into_iter().filter(|p| p.severity == dove_flow::Severity::Error).collect();
    assert!(errors.is_empty(), "test trigger flow is invalid: {errors:#?}");
    std::fs::write(path, text).unwrap();
}

/// Sending `Command::SetFlow` followed by `Command::Fire` reloads the edited
/// flow before running the trigger both while a conductor run is busy (without
/// emitting a noisy "Will switch to" notice for a same-flow refresh) and while
/// idle.
#[test]
fn set_flow_before_fire_applies_edited_flow_when_busy_conductor_and_idle() {
    let dir = scratch();
    let path = dir.join("SaveWatch.dove-flow");
    let make = |rev: u32, instructions: &str| {
        let mut worker = agent("w", "agent", "Worker", "Checks saved files.", &[], 1, None);
        worker["instructions"] = json!(instructions);
        let nodes =
            vec![json!({ "id": "trig", "at": [0, 0], "kind": "onFileSave", "pattern": "*.rs", "debounceMs": 500 }), worker, report()];
        let wires = vec![
            wire("w1", "runsNext", ("trig", "then"), ("w", "start")),
            wire("w2", "handsWorkTo", ("trig", "task"), ("w", "task")),
            wire("w3", "runsNext", ("w", "then"), ("rep", "report")),
        ];
        write_trigger_flow(&path, "0193c2e4-0000-7000-8000-000000009231", "SaveWatch", rev, nodes, wires);
    };
    make(1, "Check v1 rules.");

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));
    let mut h = Harness::start(dir, Some(FlowChoice::File(path.clone())), None, move |ctx| {
        if user_texts(ctx).iter().any(|text| text.contains("save 1"))
            && let Some(tx) = entered.lock().unwrap().take()
        {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        tool("yield", json!({ "result": "checked" }))
    });
    h.until("v1 loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 1, .. })));
    h.until_idle();

    // Firing 1 enters provider and pauses mid-run.
    h.send(Command::Fire { trigger: "trig".into(), payload: TriggerPayload { text: "save 1".into(), files: Vec::new(), data: None } });
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("firing 1 entered provider");

    // Edit the flow on disk while busy, then send SetFlow + Fire as flow_triggers does.
    make(2, "Check v2 rules.");
    h.send(Command::SetFlow { flow: FlowChoice::File(path.clone()) });
    h.send(Command::Fire { trigger: "trig".into(), payload: TriggerPayload { text: "save 2".into(), files: Vec::new(), data: None } });
    assert!(
        !h.seen.iter().any(|event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 2, .. }))),
        "updated flow must wait until firing 1 settles"
    );

    // Release firing 1: firing 1 finishes, v2 loads, then firing 2 runs on v2.
    release_tx.send(()).unwrap();
    h.until("firing 1 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    h.until("v2 loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 2, .. })));
    h.until("firing 2 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    assert!(
        !notices(&h).iter().any(|text| text.starts_with("Will switch to")),
        "same-flow revision refresh should not emit a switch notice: {:?}",
        notices(&h)
    );

    // Edit again while idle, then send SetFlow + Fire: v3 loads immediately before firing 3.
    make(3, "Check v3 rules.");
    h.send(Command::SetFlow { flow: FlowChoice::File(path.clone()) });
    h.send(Command::Fire { trigger: "trig".into(), payload: TriggerPayload { text: "save 3".into(), files: Vec::new(), data: None } });
    h.until("v3 loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 3, .. })));
    h.until("firing 3 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let worker_reqs: Vec<Context> =
        h.provider.requests.lock().unwrap().iter().filter(|ctx| me(ctx).starts_with("Worker")).cloned().collect();
    let find_req = |needle: &str| {
        worker_reqs
            .iter()
            .find(|ctx| user_texts(ctx).iter().any(|text| text.contains(needle)))
            .unwrap_or_else(|| panic!("missing worker request for {needle}"))
    };
    assert!(find_req("save 1").system.iter().any(|block| block.contains("Check v1 rules.")));
    assert!(find_req("save 2").system.iter().any(|block| block.contains("Check v2 rules.")));
    assert!(find_req("save 3").system.iter().any(|block| block.contains("Check v3 rules.")));
}

/// In an entry-mode flow whose entry turn already ended while a post-entry
/// agent is still running (`flow_busy() == true` in `run_main`), `Command::SetFlow`
/// followed by `Command::Fire` queues both until the post-entry run settles,
/// installs the updated revision, and then runs the queued trigger on it.
#[test]
fn set_flow_before_fire_waits_for_entry_mode_post_entry_steps_before_switching() {
    let dir = scratch();
    let path = dir.join("EntryWatch.dove-flow");
    let make = |rev: u32, lead_instructions: &str| {
        let mut lead = agent("lead", "teamLead", "Orchestrator", "Handles saves.", &[], 1, None);
        lead["instructions"] = json!(lead_instructions);
        let reviewer = agent("rev", "agent", "Reviewer", "Reviews the save.", &[], 1, None);
        let nodes = vec![
            on_prompt(),
            json!({ "id": "trig", "at": [0, 0], "kind": "onFileSave", "pattern": "*.rs", "debounceMs": 500 }),
            lead,
            reviewer,
            report(),
        ];
        let wires = vec![
            wire("w1", "runsNext", ("p", "then"), ("lead", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("lead", "task")),
            wire("w3", "runsNext", ("trig", "then"), ("lead", "start")),
            wire("w4", "handsWorkTo", ("trig", "task"), ("lead", "task")),
            wire("w5", "runsNext", ("lead", "then"), ("rev", "start")),
            wire("w6", "results", ("lead", "result"), ("rev", "inputs")),
            wire("w7", "runsNext", ("rev", "then"), ("rep", "report")),
        ];
        write_trigger_flow(&path, "0193c2e4-0000-7000-8000-000000009232", "EntryWatch", rev, nodes, wires);
    };
    make(1, "Entry v1 rules.");

    let (post_entered_tx, post_entered_rx) = std::sync::mpsc::channel();
    let (post_release_tx, post_release_rx) = std::sync::mpsc::channel();
    let post_entered = Mutex::new(Some(post_entered_tx));
    let post_release = Mutex::new(Some(post_release_rx));
    let mut h = Harness::start(dir, Some(FlowChoice::File(path.clone())), None, move |ctx| match me(ctx).as_str() {
        "Flock" => say("lead finished"),
        name if name.starts_with("Reviewer") => {
            if let Some(tx) = post_entered.lock().unwrap().take() {
                let _ = tx.send(());
                if let Some(rx) = post_release.lock().unwrap().take() {
                    let _ = rx.recv_timeout(Duration::from_secs(10));
                }
            }
            tool("yield", json!({ "result": "reviewed" }))
        }
        other => panic!("unexpected agent: {other}"),
    });
    h.until("v1 loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 1, .. })));
    h.until_idle();

    // Firing 1: entry agent finishes immediately, then post-entry Reviewer1 pauses.
    h.send(Command::Fire { trigger: "trig".into(), payload: TriggerPayload { text: "save 1".into(), files: Vec::new(), data: None } });
    post_entered_rx.recv_timeout(Duration::from_secs(10)).expect("post-entry reviewer entered provider");
    // Entry turn is done, so `run_main` is back at `idle_command` while `flow_busy()` is true.
    h.until("entry turn done", |event| matches!(event, Event::Status(Status::Done)));

    // Edit flow on disk and send SetFlow + Fire while post-entry step still runs.
    make(2, "Entry v2 rules.");
    h.send(Command::SetFlow { flow: FlowChoice::File(path.clone()) });
    h.send(Command::Fire { trigger: "trig".into(), payload: TriggerPayload { text: "save 2".into(), files: Vec::new(), data: None } });

    // Release post-entry reviewer: firing 1 settles, v2 loads, then firing 2 runs on v2.
    post_release_tx.send(()).unwrap();
    h.until("firing 1 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    h.until("v2 loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { rev: 2, .. })));
    h.until("firing 2 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    let lead_reqs = h.requests_of("Flock");
    let first = lead_reqs.iter().find(|ctx| user_texts(ctx).iter().any(|text| text.contains("save 1"))).expect("save 1 lead request");
    let second = lead_reqs.iter().find(|ctx| user_texts(ctx).iter().any(|text| text.contains("save 2"))).expect("save 2 lead request");
    assert!(first.system.iter().any(|block| block.contains("Entry v1 rules.")), "firing 1 should run v1: {:?}", first.system);
    assert!(second.system.iter().any(|block| block.contains("Entry v2 rules.")), "firing 2 should run v2: {:?}", second.system);
}

/// Firing a custom flow twice in one reused session (as `OnFileSave`,
/// `OnPrComment`, and `OnSchedule` triggers do) isolates `#brief`, board tasks,
/// `agents` roster visibility, and `ask_agent` revivals across runs while
/// keeping same-run `ask_agent` revivals working inside each run.
#[test]
fn repeated_custom_flow_runs_in_reused_session_isolate_bus_state() {
    let dir = scratch();
    let mut ask = wire("w6", "canTalk", ("n3", "talk"), ("n2", "talk"));
    ask["ask"] = json!({ "purpose": "to clarify analysis", "max": 2, "bothWays": false });
    let nodes = vec![
        on_prompt(),
        json!({ "id": "s", "at": [0, 0], "kind": "onFileSave", "pattern": "**/*.rs" }),
        agent("n2", "agent", "Analyst", "Analyzes the change.", &[], 1, None),
        agent("n3", "agent", "Reverser", "Checks the analysis.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w0", "runsNext", ("p", "then"), ("rep", "report")),
        wire("w1", "runsNext", ("s", "then"), ("n2", "start")),
        wire("w2", "handsWorkTo", ("s", "task"), ("n2", "task")),
        wire("w3", "runsNext", ("n2", "then"), ("n3", "start")),
        wire("w4", "results", ("n2", "result"), ("n3", "inputs")),
        ask,
        wire("w5", "runsNext", ("n3", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "TriggerFlow", nodes, wires);

    let script = |ctx: &Context| {
        let done = results(ctx);
        let ran = |name: &str| done.iter().any(|(tool, ..)| tool == name);
        match me(ctx).as_str() {
            "Analyst1" if user_texts(ctx).last().is_some_and(|t| t.contains("asks you (question")) => {
                tool("yield", json!({ "result": "run1-clarification" }))
            }
            "Analyst1" if !ran("message") => tool("message", json!({ "to": "#brief", "body": "run1_secret: LEAK_CHECK_RUN1" })),
            "Analyst1" if !ran("task_add") => tool("task_add", json!({ "tasks": [{ "title": "run1 open board item" }] })),
            "Analyst1" => tool("yield", json!({ "result": "run1 analysis" })),

            "Reverser1" if !ran("agents") => tool("agents", json!({})),
            "Reverser1" if !ran("ask_agent") => {
                tool("ask_agent", json!({ "to": "Analyst1", "question": "clarify run 1?", "timeout_seconds": 30 }))
            }
            "Reverser1" => tool("yield", json!({ "result": "run1 done" })),

            "Analyst1-2" if user_texts(ctx).last().is_some_and(|t| t.contains("asks you (question")) => {
                tool("yield", json!({ "result": "run2-clarification" }))
            }
            "Analyst1-2" if !ran("message") => tool("message", json!({ "to": "#brief", "body": "run2_fact: FRESH_RUN2" })),
            "Analyst1-2" => tool("yield", json!({ "result": "run2 analysis" })),

            "Reverser1-2" if !ran("agents") => tool("agents", json!({})),
            "Reverser1-2" if !ran("tasks") => tool("tasks", json!({})),
            "Reverser1-2" if done.iter().filter(|(t, ..)| t == "ask_agent").count() == 0 => {
                // Attempt to ask Run 1's finished worker: must fail cleanly.
                tool("ask_agent", json!({ "to": "Analyst1", "question": "leak from run 1?", "timeout_seconds": 30 }))
            }
            "Reverser1-2" if done.iter().filter(|(t, ..)| t == "ask_agent").count() == 1 => {
                // Asking Run 2's own finished worker must still succeed.
                tool("ask_agent", json!({ "to": "Analyst1-2", "question": "clarify run 2?", "timeout_seconds": 30 }))
            }
            "Reverser1-2" => tool("yield", json!({ "result": "run2 done" })),
            _ => say("ok"),
        }
    };

    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
    h.until_idle();

    let fire = |text: &str| Command::Fire {
        trigger: "s".into(),
        payload: dove_agent_model::TriggerPayload { text: text.into(), files: vec!["src/lib.rs".into()], data: None },
    };

    h.send(fire("first save"));
    h.until("run 1 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    h.send(fire("second save"));
    h.until("run 2 finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    // Run 1: same-run revival worked once; Analyst1 was NEVER revived during Run 2.
    assert_eq!(h.requests_of("Analyst1").len(), 4, "Analyst1: 3 steps in Run 1 + 1 same-run revival only");
    let rev1_calls = results(&h.last_of("Reverser1"));
    let rev1_ask = rev1_calls.iter().find(|(t, ..)| t == "ask_agent").unwrap();
    assert!(!rev1_ask.2 && rev1_ask.1.contains("run1-clarification"), "{rev1_ask:?}");

    // Run 2: no #brief or board task leaked from Run 1 into fresh Run 2 workers.
    for worker in ["Analyst1-2", "Reverser1-2"] {
        let all_prompts = user_texts(&h.last_of(worker)).join("\n");
        assert!(
            !all_prompts.contains("LEAK_CHECK_RUN1") && !all_prompts.contains("run1 open board item"),
            "Run 1 brief/board leaked into {worker}: {all_prompts}"
        );
    }
    assert!(user_texts(&h.last_of("Reverser1-2")).join("\n").contains("FRESH_RUN2"), "Run 2's own #brief must still reach Reverser1-2");

    let rev2_calls = results(&h.last_of("Reverser1-2"));
    let rev2_roster = &rev2_calls.iter().find(|(t, ..)| t == "agents").unwrap().1;
    assert!(rev2_roster.contains("- @Analyst1-2 "), "{rev2_roster}");
    assert!(
        !rev2_roster.contains("- @Analyst1 ") && !rev2_roster.contains("- @Reverser1 "),
        "Run 1 seats leaked into Run 2 roster: {rev2_roster}"
    );
    let rev2_tasks = &rev2_calls.iter().find(|(t, ..)| t == "tasks").unwrap().1;
    assert!(!rev2_tasks.contains("run1 open board item"), "Run 1 board task leaked into Run 2 tasks: {rev2_tasks}");

    let rev2_asks: Vec<_> = rev2_calls.iter().filter(|(t, ..)| t == "ask_agent").collect();
    assert_eq!(rev2_asks.len(), 2, "{rev2_asks:?}");
    assert!(rev2_asks[0].2 && rev2_asks[0].1.contains("No agent `Analyst1`"), "Run 1 worker must not be revivable: {:?}", rev2_asks[0]);
    assert!(!rev2_asks[1].2 && rev2_asks[1].1.contains("run2-clarification"), "Run 2 same-run revival must work: {:?}", rev2_asks[1]);
    assert_eq!(h.requests_of("Analyst1-2").len(), 3, "Analyst1-2: 2 steps in Run 2 + 1 same-run revival");
}

/// Switching flows via `Command::SetFlow` from Flow A to Flow B (when both use
/// the same sequential node IDs `n2` and `n3` with a `CanTalk(n3, n2)` wire)
/// isolates Flow A's `#brief`, board tasks, roster seats, and `ask_agent`
/// revival targets from Flow B.
#[test]
fn set_flow_between_flows_with_matching_node_ids_isolates_bus_state() {
    let dir = scratch();
    let make_flow = |name: &str, role_a: &str, role_b: &str| {
        let mut ask = wire("w6", "canTalk", ("n3", "talk"), ("n2", "talk"));
        ask["ask"] = json!({ "purpose": "to clarify", "max": 2, "bothWays": false });
        let nodes = vec![
            on_prompt(),
            json!({ "id": "s", "at": [0, 0], "kind": "onFileSave", "pattern": "**/*.rs" }),
            agent("n2", "agent", role_a, "Step one.", &[], 1, None),
            agent("n3", "agent", role_b, "Step two.", &[], 1, None),
            report(),
        ];
        let wires = vec![
            wire("w0", "runsNext", ("p", "then"), ("rep", "report")),
            wire("w1", "runsNext", ("s", "then"), ("n2", "start")),
            wire("w2", "handsWorkTo", ("s", "task"), ("n2", "task")),
            wire("w3", "runsNext", ("n2", "then"), ("n3", "start")),
            wire("w4", "results", ("n2", "result"), ("n3", "inputs")),
            ask,
            wire("w5", "runsNext", ("n3", "then"), ("rep", "report")),
        ];
        whole_flow_file(&dir, name, nodes, wires)
    };
    let flow_a = make_flow("FlowA", "Analyst", "Reverser");
    let flow_b = make_flow("FlowB", "Builder", "Tester");

    let script = |ctx: &Context| {
        let done = results(ctx);
        let ran = |name: &str| done.iter().any(|(tool, ..)| tool == name);
        match me(ctx).as_str() {
            "Analyst1" if !ran("message") => tool("message", json!({ "to": "#brief", "body": "flow_a: SECRET_FROM_FLOW_A" })),
            "Analyst1" if !ran("task_add") => tool("task_add", json!({ "tasks": [{ "title": "flow A open task" }] })),
            "Analyst1" => tool("yield", json!({ "result": "flow A analyzed" })),
            "Reverser1" => tool("yield", json!({ "result": "flow A done" })),

            "Builder1" => tool("yield", json!({ "result": "flow B built" })),
            "Tester1" if !ran("agents") => tool("agents", json!({})),
            "Tester1" if !ran("tasks") => tool("tasks", json!({})),
            "Tester1" if !ran("ask_agent") => {
                tool("ask_agent", json!({ "to": "Analyst1", "question": "leak from Flow A?", "timeout_seconds": 30 }))
            }
            "Tester1" => tool("yield", json!({ "result": "flow B done" })),
            _ => say("ok"),
        }
    };

    let mut h = Harness::start(dir, Some(FlowChoice::File(flow_a)), None, script);
    h.until("FlowA loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "FlowA"));
    h.until_idle();

    let fire = |text: &str| Command::Fire {
        trigger: "s".into(),
        payload: dove_agent_model::TriggerPayload { text: text.into(), files: vec!["src/lib.rs".into()], data: None },
    };

    h.send(fire("run flow A"));
    h.until("FlowA run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    h.send(Command::SetFlow { flow: FlowChoice::File(flow_b) });
    h.until("FlowB loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "FlowB"));

    h.send(fire("run flow B"));
    h.until("FlowB run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));

    // Flow A's #brief and board task must not appear in Flow B's prompts.
    for worker in ["Builder1", "Tester1"] {
        let all_prompts = user_texts(&h.last_of(worker)).join("\n");
        assert!(
            !all_prompts.contains("SECRET_FROM_FLOW_A") && !all_prompts.contains("flow A open task"),
            "Flow A brief/board leaked into Flow B's {worker}: {all_prompts}"
        );
    }

    let tester_calls = results(&h.last_of("Tester1"));
    let roster = &tester_calls.iter().find(|(t, ..)| t == "agents").unwrap().1;
    assert!(roster.contains("@Builder1"), "{roster}");
    assert!(!roster.contains("@Analyst1") && !roster.contains("@Reverser1"), "Flow A seats leaked into Flow B roster: {roster}");

    let tasks = &tester_calls.iter().find(|(t, ..)| t == "tasks").unwrap().1;
    assert!(!tasks.contains("flow A open task"), "Flow A board task leaked into Flow B tasks: {tasks}");

    let ask = tester_calls.iter().find(|(t, ..)| t == "ask_agent").unwrap();
    assert!(ask.2 && ask.1.contains("No agent `Analyst1`"), "Flow A worker must not be revivable in Flow B: {ask:?}");
    assert_eq!(h.requests_of("Analyst1").len(), 3, "Flow A's Analyst1 must never be revived in Flow B");
}

fn warnings(h: &Harness) -> Vec<String> {
    h.seen
        .iter()
        .filter_map(|event| match event {
            Event::ItemAdded(dove_agent_model::Item::Notice {
                level: dove_agent_model::NoticeLevel::Warning | dove_agent_model::NoticeLevel::Error,
                text,
                ..
            }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Cancelling a running worker with `Command::Cancel` stops its `FlowRun`,
/// but continuing the worker with `Command::Message` runs a fresh LLM turn
/// instead of immediately aborting against the stale `FlowRun` — both on
/// Default team and on a custom flow with a budget, `ask_limit`, and
/// post-worker continuation. After a normally finished custom flow run,
/// ad-hoc user revivals also detach from the settled `FlowRun` so they
/// neither trip `ask_limit` nor re-run downstream continuations.
#[test]
fn continuing_a_stopped_worker_after_cancel_runs_on_default_team_and_custom_flow() {
    // Part A: Default team (background worker cancelled while lead is held).
    {
        let dir = scratch();
        let script = |ctx: &Context| {
            let done = results(ctx);
            let continued = user_texts(ctx).iter().any(|t| t.starts_with(crate::subagent::registry::USER_WROTE));
            match me(ctx).as_str() {
                "Flock" if done.is_empty() && !user_texts(ctx).iter().any(|t| t.contains("continued-default")) => tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": false,
                        "tasks": [{ "agent": "worker", "task": "wait then finish", "name": "Worker1" }]
                    }),
                ),
                "Flock" if user_texts(ctx).iter().any(|t| t.contains("continued-default")) => say("lead received continued worker"),
                "Flock" => say("worker started"),
                "Worker1" if continued => tool("yield", json!({ "result": "continued-default" })),
                "Worker1" => tool("inbox", json!({ "wait_seconds": 60 })),
                other => panic!("unexpected agent: {other}"),
            }
        };
        let mut h = Harness::start(dir, None, None, script);
        h.until_idle();
        h.prompt("start background worker");
        until_waiting(&mut h, 1);
        let before_cancel = h.seen.len();
        h.send(Command::Cancel);
        loop {
            let finished = h.seen[before_cancel..]
                .iter()
                .any(|e| matches!(e, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Stopped, .. })));
            let idle = h.seen[before_cancel..].iter().any(|e| matches!(e, Event::Status(Status::Idle)));
            if finished && idle {
                break;
            }
            h.until("stopped and idle after cancel", |_| true);
        }

        let before = h.seen.len();
        h.send(Command::Message { to: "Worker1".into(), text: "continue now".into(), attachments: Vec::new() });
        h.until("continued worker result", |e| {
            matches!(
                e,
                Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                    if &**from == "Worker1" && body.contains("continued-default")
            )
        });
        h.until("lead done after wake", |e| matches!(e, Event::Status(Status::Done)));

        assert_eq!(h.requests_of("Worker1").len(), 2, "worker made a fresh LLM call after cancel");
        let after = &h.seen[before..];
        assert!(after.iter().any(|e| matches!(e, Event::Status(Status::Working))), "lead went Working while worker ran: {after:#?}");
        assert!(after.iter().any(|e| matches!(e, Event::Held(true))), "lead held while worker ran: {after:#?}");
        assert!(after.iter().any(|e| matches!(e, Event::Held(false))), "lead released hold when done: {after:#?}");
        assert!(warnings(&h).is_empty(), "no warnings expected: {:?}", warnings(&h));
    }

    // Part B: Custom Entry flow with budget, ask_limit = 1, and a continuation command.
    {
        let dir = scratch();
        allow_everything(&dir);
        let nodes = vec![
            agent("lead", "teamLead", "Orchestrator", "Plans the work.", &[], 1, None),
            agent("wrk", "agent", "Worker", "Does the work.", &[], 1, None),
            json!({ "id": "cont", "at": [0, 0], "kind": "runCommand", "title": "After", "command": "echo ran >> cont.txt" }),
        ];
        let mut hand = wire("w3", "handsWorkTo", ("lead", "hands"), ("wrk", "task"));
        hand["ask"] = json!({ "purpose": "delegate", "max": 1, "bothWays": false });
        let wires = vec![hand, wire("w4", "runsNext", ("wrk", "then"), ("cont", "run"))];
        let path = flow_file(&dir, "CustomCancel", nodes, wires, json!({ "budget": 10.0, "maxAgents": 8, "maxDepth": 2 }));
        let script = |ctx: &Context| {
            let done = results(ctx);
            let continued = user_texts(ctx).iter().any(|t| t.starts_with(crate::subagent::registry::USER_WROTE));
            let latest_user = user_texts(ctx).last().cloned().unwrap_or_default();
            match me(ctx).as_str() {
                "Flock" if latest_user.contains("second prompt") && done.len() < 2 => tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": true,
                        "tasks": [{ "agent": "worker", "task": "finish immediately", "name": "Worker2" }]
                    }),
                ),
                "Flock" if done.is_empty() && !latest_user.contains("continued-custom") => tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": false,
                        "tasks": [{ "agent": "worker", "task": "wait for cancel", "name": "Worker1" }]
                    }),
                ),
                "Flock" => say("ok"),
                "Worker1" if continued => tool("yield", json!({ "result": "continued-custom" })),
                "Worker1" => tool("inbox", json!({ "wait_seconds": 60 })),
                "Worker2" if continued => tool("yield", json!({ "result": "followup-after-settled" })),
                "Worker2" => tool("yield", json!({ "result": "initial-done" })),
                other => panic!("unexpected agent: {other}"),
            }
        };
        let mut h = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
        h.until_idle();
        h.prompt("first prompt");
        until_waiting(&mut h, 1);
        let before_cancel = h.seen.len();
        h.send(Command::Cancel);
        loop {
            let finished = h.seen[before_cancel..]
                .iter()
                .any(|e| matches!(e, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Stopped, .. })));
            let idle = h.seen[before_cancel..].iter().any(|e| matches!(e, Event::Status(Status::Idle)));
            if finished && idle {
                break;
            }
            h.until("stopped and idle after custom cancel", |_| true);
        }

        // Reviving the cancelled worker succeeds without aborting or running the dead continuation.
        h.send(Command::Message { to: "Worker1".into(), text: "continue after cancel".into(), attachments: Vec::new() });
        h.until("custom continued result", |e| {
            matches!(
                e,
                Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                    if &**from == "Worker1" && body.contains("continued-custom")
            )
        });
        h.until("lead done after custom wake", |e| matches!(e, Event::Status(Status::Done)));
        assert_eq!(h.requests_of("Worker1").len(), 2, "custom flow worker ran a fresh LLM call after cancel");
        assert!(!dir.join("project/cont.txt").exists(), "revival after cancel must not run the dead flow continuation");

        // Now run a normal finished custom flow (hitting ask_limit = 1 and running `cont` once),
        // then revive Worker2 via Command::Message: must neither fail ask_limit nor re-run `cont`.
        let before_second = h.seen.len();
        h.prompt("second prompt");
        loop {
            let finished = h.seen[before_second..]
                .iter()
                .any(|e| matches!(e, Event::Flow(FlowEvent::RunFinished { outcome: dove_agent_model::RunOutcome::Success, .. })));
            let done = h.seen[before_second..].iter().any(|e| matches!(e, Event::Status(Status::Done)));
            if finished && done {
                break;
            }
            h.until("normal custom run finished and done", |_| true);
        }
        let cont_lines = std::fs::read_to_string(dir.join("project/cont.txt")).unwrap().lines().count();
        assert_eq!(cont_lines, 1, "continuation ran once during the real flow run");

        h.send(Command::Message { to: "Worker2".into(), text: "one more tweak".into(), attachments: Vec::new() });
        h.until("followup result after settled run", |e| {
            matches!(
                e,
                Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                    if &**from == "Worker2" && body.contains("followup-after-settled")
            )
        });
        h.until("lead done after settled revival", |e| matches!(e, Event::Status(Status::Done)));
        assert_eq!(h.requests_of("Worker2").len(), 2, "reviving after a settled run executes cleanly past ask_limit");
        let cont_lines_after = std::fs::read_to_string(dir.join("project/cont.txt")).unwrap().lines().count();
        assert_eq!(cont_lines_after, 1, "ad-hoc revival after a settled run must not re-run the continuation");
        assert!(warnings(&h).is_empty(), "no warnings expected: {:?}", warnings(&h));
    }
}

/// Reviving a finished worker via `Command::Message` while the lead is idle
/// puts the lead into `Status::Working` + `Event::Held(true)` for the duration
/// of the revived worker's run, then cleanly settles back to `Event::Held(false)`
/// + `Status::Done` in both Entry/Default and Conductor modes.
#[test]
fn idle_send_on_holds_lead_working_until_worker_finishes_in_entry_and_conductor_modes() {
    // Part A: Default team (Entry mode) with a gated revived worker.
    {
        let dir = scratch();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let script = move |ctx: &Context| {
            let done = results(ctx);
            let revived = user_texts(ctx).iter().any(|t| t.starts_with(crate::subagent::registry::USER_WROTE));
            match me(ctx).as_str() {
                "Flock" if done.is_empty() && !user_texts(ctx).iter().any(|t| t.contains("entry-revived-done")) => tool(
                    "task",
                    json!({
                        "context": "",
                        "blocking": true,
                        "tasks": [{ "agent": "worker", "task": "initial", "name": "Quick" }]
                    }),
                ),
                "Flock" => say("all set"),
                "Quick" if revived => {
                    let _ = entered_tx.send(());
                    let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    tool("yield", json!({ "result": "entry-revived-done" }))
                }
                "Quick" => tool("yield", json!({ "result": "initial-done" })),
                other => panic!("unexpected agent: {other}"),
            }
        };
        let mut h = Harness::start(dir, None, None, script);
        h.until_idle();
        h.prompt("go");
        h.until("initial turn done", |e| matches!(e, Event::Status(Status::Done)));

        let before = h.seen.len();
        h.send(Command::Message { to: "Quick".into(), text: "second pass".into(), attachments: Vec::new() });
        entered_rx.recv_timeout(Duration::from_secs(10)).expect("revived worker started LLM call");
        h.until("lead held while entry worker runs", |e| matches!(e, Event::Held(true)));
        assert!(
            h.seen[before..].iter().any(|e| matches!(e, Event::Status(Status::Working))),
            "lead must transition to Working while revived worker runs"
        );
        assert!(
            !h.seen[before..].iter().any(|e| matches!(e, Event::Status(Status::Done))),
            "lead must stay Working until revived worker finishes"
        );

        let _ = release_tx.send(());
        h.until("entry lead done after revived worker", |e| matches!(e, Event::Status(Status::Done)));
        assert!(h.seen[before..].iter().any(|e| matches!(e, Event::Held(false))), "lead must emit Held(false) when settling back to Done");
    }

    // Part B: Conductor mode (no entry agent) with a gated revived worker + cancel + continue again.
    {
        let dir = scratch();
        let nodes = vec![
            on_prompt(),
            agent("a", "agent", "Alpha", "Does alpha work.", &[], 1, None),
            agent("b", "agent", "Beta", "Does beta work.", &[], 1, None),
            report(),
        ];
        let wires = vec![
            wire("w1", "runsNext", ("p", "then"), ("a", "start")),
            wire("w2", "handsWorkTo", ("p", "task"), ("a", "task")),
            wire("w3", "runsNext", ("p", "then"), ("b", "start")),
            wire("w4", "handsWorkTo", ("p", "task"), ("b", "task")),
            wire("w5", "runsNext", ("a", "then"), ("rep", "report")),
            wire("w6", "runsNext", ("b", "then"), ("rep", "report")),
        ];
        let path = whole_flow_file(&dir, "ConductorHold", nodes, wires);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let script = move |ctx: &Context| {
            let texts = user_texts(ctx);
            let latest = texts.last().map(String::as_str).unwrap_or("");
            if me(ctx) == "Alpha1" && latest.contains("second pass") {
                let _ = entered_tx.send(());
                let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                tool("yield", json!({ "result": "conductor-revived-done" }))
            } else if me(ctx) == "Alpha1" && latest.contains("wait for cancel") {
                tool("inbox", json!({ "wait_seconds": 60 }))
            } else if me(ctx) == "Alpha1" && latest.contains("after second cancel") {
                tool("yield", json!({ "result": "conductor-after-cancel-done" }))
            } else {
                tool("yield", json!({ "result": "conductor-initial-done" }))
            }
        };
        let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
        h.until_idle();
        h.prompt("go");
        h.until("conductor run done", |e| matches!(e, Event::Status(Status::Done)));

        // Revive Alpha1 while conductor is idle: must hold Working/Held(true), then release Held(false)/Done.
        let before = h.seen.len();
        h.send(Command::Message { to: "Alpha1".into(), text: "second pass".into(), attachments: Vec::new() });
        entered_rx.recv_timeout(Duration::from_secs(10)).expect("revived conductor worker started LLM call");
        if !h.seen[before..].iter().any(|e| matches!(e, Event::Held(true))) {
            h.until("conductor held while worker runs", |e| matches!(e, Event::Held(true)));
        }
        assert!(
            h.seen[before..].iter().any(|e| matches!(e, Event::Status(Status::Working))),
            "conductor must transition to Working while revived worker runs"
        );
        assert!(
            !h.seen[before..].iter().any(|e| matches!(e, Event::Status(Status::Done))),
            "conductor must stay Working until revived worker finishes"
        );

        let _ = release_tx.send(());
        h.until("conductor released to Done", |e| matches!(e, Event::Status(Status::Done)));
        assert!(
            h.seen[before..].iter().any(|e| matches!(e, Event::Held(false))),
            "conductor must emit Held(false) when revived worker finishes"
        );
        assert!(h.requests_of("Flock").is_empty(), "conductor runs no model of its own");

        // Cancel a revived conductor worker while held, then continue it again.
        h.send(Command::Message { to: "Alpha1".into(), text: "wait for cancel".into(), attachments: Vec::new() });
        h.until("Alpha1 waiting on inbox", |e| {
            matches!(
                e,
                Event::Subagents(list)
                    if list.iter().any(|a| a.name == "Alpha1" && a.activity.as_deref().is_some_and(|act| act.starts_with("inbox")))
            )
        });
        std::thread::sleep(Duration::from_millis(300));
        let before_cancel = h.seen.len();
        h.send(Command::Cancel);
        h.until("conductor idle after cancelling revived worker", |e| matches!(e, Event::Status(Status::Idle)));
        assert!(
            h.seen[before_cancel..].iter().any(|e| matches!(e, Event::Held(false))),
            "cancelling held conductor worker releases Held(false)"
        );

        h.send(Command::Message { to: "Alpha1".into(), text: "after second cancel".into(), attachments: Vec::new() });
        h.until("conductor revived after cancel result", |e| {
            matches!(
                e,
                Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                    if &**from == "Alpha1" && body.contains("conductor-after-cancel-done")
            )
        });
        if !h.seen[before_cancel..].iter().any(|e| matches!(e, Event::Status(Status::Done))) {
            h.until("conductor done after second cancel revival", |e| matches!(e, Event::Status(Status::Done)));
        }
        assert!(h.requests_of("Flock").is_empty(), "conductor still runs no model of its own");
        assert!(warnings(&h).is_empty(), "no warnings expected: {:?}", warnings(&h));
    }
}

/// Reopening a Conductor-mode flow session from SQLite restores each worker's
/// flow node (`flock_agents.node`), so messaging an ended worker revives it
/// from its saved transcript instead of failing with "you hand work to nobody".
#[test]
fn restored_conductor_session_revives_ended_worker_with_persisted_node() {
    let dir = scratch();
    let nodes = vec![
        on_prompt(),
        agent("a", "agent", "Alpha", "Does alpha.", &[], 1, None),
        agent("b", "agent", "Beta", "Does beta.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("a", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("a", "task")),
        wire("w3", "runsNext", ("p", "then"), ("b", "start")),
        wire("w4", "handsWorkTo", ("p", "task"), ("b", "task")),
        wire("w5", "runsNext", ("a", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("b", "then"), ("rep", "report")),
    ];
    let path = whole_flow_file(&dir, "RestoredConductor", nodes, wires);
    let script = |ctx: &Context| {
        let revived = user_texts(ctx).iter().any(|t| t.starts_with(crate::subagent::registry::USER_WROTE));
        match me(ctx).as_str() {
            "Alpha1" if revived => tool("yield", json!({ "result": "alpha-revived-from-sqlite" })),
            "Alpha1" => tool("yield", json!({ "result": "alpha-first" })),
            "Beta1" => tool("yield", json!({ "result": "beta-first" })),
            // ReportToYou's summary request runs outside any agent seat.
            "" => say("both halves finished"),
            other => panic!("unexpected agent: {other}"),
        }
    };

    let mut first = Harness::start(dir.clone(), Some(FlowChoice::File(path)), None, script);
    first.until_idle();
    first.prompt("run both halves");
    first.until("first conductor run done", |e| matches!(e, Event::Status(Status::Done)));
    let session = session_of(&first);
    close_keeping_profile(first);

    let mut second = Harness::start(dir, None, Some(session), script);
    assert_eq!(reopened(&mut second), Status::Idle);
    let listed = second
        .seen
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Subagents(list) => Some(list.clone()),
            _ => None,
        })
        .expect("restored subagents emitted");
    assert_eq!(
        listed.iter().find(|agent| agent.name == "Alpha1").and_then(|agent| agent.node.as_deref()),
        Some("a"),
        "Alpha1's flow node must be restored from SQLite: {listed:?}"
    );
    assert_eq!(
        listed.iter().find(|agent| agent.name == "Beta1").and_then(|agent| agent.node.as_deref()),
        Some("b"),
        "Beta1's flow node must be restored from SQLite: {listed:?}"
    );

    let before = second.seen.len();
    second.send(Command::Message { to: "Alpha1".into(), text: "check one more case".into(), attachments: Vec::new() });
    second.until("restored Alpha1 result", |e| {
        matches!(
            e,
            Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                if &**from == "Alpha1" && body.contains("alpha-revived-from-sqlite")
        )
    });
    if !second.seen[before..].iter().any(|e| matches!(e, Event::Status(Status::Done))) {
        second.until("restored conductor settled to Done", |e| matches!(e, Event::Status(Status::Done)));
    }

    let after = &second.seen[before..];
    assert!(after.iter().any(|e| matches!(e, Event::Status(Status::Working))), "conductor transitioned to Working: {after:#?}");
    assert!(after.iter().any(|e| matches!(e, Event::Held(true))), "conductor held while restored worker ran: {after:#?}");
    assert!(after.iter().any(|e| matches!(e, Event::Held(false))), "conductor released hold after worker finished: {after:#?}");
    let alpha_reqs = second.requests_of("Alpha1");
    assert_eq!(alpha_reqs.len(), 1, "restored Alpha1 ran one fresh LLM turn");
    let texts = user_texts(&alpha_reqs[0]);
    assert!(texts.iter().any(|t| t.contains("run both halves")), "restored Alpha1 kept its saved transcript from session 1: {texts:?}");
    assert_eq!(texts.last().map(String::as_str), Some(format!("{}check one more case", crate::subagent::registry::USER_WROTE).as_str()));
    assert!(second.requests_of("Flock").is_empty(), "conductor runs no model of its own");
    assert!(warnings(&second).is_empty(), "no warnings (e.g. 'you hand work to nobody') expected: {:?}", warnings(&second));
}

/// The user writes to a finished grandchild (spawned by a depth-1 worker):
/// `Command::Message` revives it from its own transcript while preserving its
/// original parent on the registry and bus, and its new result reaches the lead.
#[test]
fn a_message_to_an_ended_grandchild_starts_it_again_under_its_parent() {
    let dir = scratch();
    let path = team_flow(&dir, 2);
    let script = |ctx: &Context| {
        let done = results(ctx);
        match me(ctx).as_str() {
            "Flock" if done.is_empty() => tool(
                "task",
                json!({
                    "context": "",
                    "blocking": true,
                    "tasks": [{ "agent": "researcher", "task": "delegate", "name": "Researcher1" }]
                }),
            ),
            "Flock" => say("noted"),
            "Researcher1" if done.is_empty() => tool(
                "task",
                json!({
                    "context": "",
                    "blocking": true,
                    "tasks": [{ "agent": "helper", "task": "subtask", "name": "Helper1" }]
                }),
            ),
            "Researcher1" => tool("yield", json!({ "result": "researcher done" })),
            "Helper1" => {
                let last_user = ctx
                    .messages
                    .iter()
                    .rev()
                    .find_map(|msg| match msg {
                        Message::User(user) => user.content.iter().find_map(|c| match c {
                            Content::Text { text, .. } => Some(text.lines().last().unwrap_or_default().to_owned()),
                            _ => None,
                        }),
                        _ => None,
                    })
                    .unwrap_or_default();
                tool("yield", json!({ "result": format!("helper: {last_user}") }))
            }
            other => panic!("unexpected agent: {other}"),
        }
    };
    let mut h = Harness::start(dir, Some(FlowChoice::File(path)), None, script);
    h.until_idle();
    h.prompt("go");
    h.until_idle();

    let latest_subagents = |h: &Harness| {
        h.seen
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Subagents(list) => Some(list.clone()),
                _ => None,
            })
            .expect("subagents event")
    };
    let initial = latest_subagents(&h);
    let helper = initial.iter().find(|s| s.name == "Helper1").expect("Helper1 listed");
    assert_eq!(helper.parent.as_deref(), Some("Researcher1"));
    assert_eq!(helper.status, Status::Done);

    let before = h.seen.len();
    h.session.send(Command::Message { to: "Helper1".into(), text: "cover empty input too".into(), attachments: Vec::new() }).unwrap();
    h.until("grandchild's revived result", |e| {
        matches!(
            e,
            Event::AgentMessage { kind: dove_agent_model::MessageKind::Result, from, body, .. }
                if &**from == "Helper1" && body.contains("helper: cover empty input too")
        )
    });
    h.until_idle();

    let woke_under_parent = h.seen[before..].iter().any(|e| {
        matches!(
            e,
            Event::Subagents(list)
                if list.iter().any(|s| s.name == "Helper1"
                    && s.parent.as_deref() == Some("Researcher1")
                    && matches!(s.status, Status::Starting | Status::Working))
        )
    });
    assert!(woke_under_parent, "reviving a grandchild must keep its original parent while running");
    let after = latest_subagents(&h);
    let helper_after = after.iter().find(|s| s.name == "Helper1").expect("Helper1 still listed");
    assert_eq!(helper_after.parent.as_deref(), Some("Researcher1"), "revived grandchild keeps its parent after finishing");
    assert_eq!(helper_after.status, Status::Done);

    let helper_reqs = h.requests_of("Helper1");
    assert_eq!(helper_reqs.len(), 2, "first run plus revived run");
    assert_eq!(helper_after.node.as_deref(), Some("hlp"), "revived grandchild keeps its flow node");
    assert_eq!(helper_reqs[1].tools, helper_reqs[0].tools, "revived grandchild keeps its toolset");
    let warned = h.seen[before..]
        .iter()
        .any(|e| matches!(e, Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Warning, .. })));
    assert!(!warned, "{:#?}", &h.seen[before..]);
}

/// A Conductor-mode session hides its unanswerable root seat from
/// `Hub::local_agents` while still advertising spawned flow workers; switching
/// to an Entry/Default flow via `Command::SetFlow` restores the root seat and
/// wakes `wait_roster` immediately.
#[test]
fn conductor_session_hides_lead_seat_over_live_share_until_switched_to_entry_flow() {
    use std::sync::atomic::AtomicBool;

    let dir = scratch();
    let project_dir = dir.join("project");
    let nodes = vec![
        on_prompt(),
        agent("a1", "agent", "Alpha", "Does part one.", &[], 1, None),
        agent("a2", "agent", "Beta", "Does part two.", &[], 1, None),
        report(),
    ];
    let wires = vec![
        wire("w1", "runsNext", ("p", "then"), ("a1", "start")),
        wire("w2", "handsWorkTo", ("p", "task"), ("a1", "task")),
        wire("w3", "runsNext", ("p", "then"), ("a2", "start")),
        wire("w4", "handsWorkTo", ("p", "task"), ("a2", "task")),
        wire("w5", "runsNext", ("a1", "then"), ("rep", "report")),
        wire("w6", "runsNext", ("a2", "then"), ("rep", "report")),
    ];
    let conductor_path = whole_flow_file(&dir, "ParallelTeam", nodes, wires);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(Some(release_rx));
    let mut h = Harness::start(dir, Some(FlowChoice::File(conductor_path.clone())), None, move |ctx| {
        if me(ctx) == "Alpha1"
            && let Some(tx) = entered.lock().unwrap().take()
        {
            let _ = tx.send(());
            if let Some(rx) = release.lock().unwrap().take() {
                let _ = rx.recv_timeout(Duration::from_secs(10));
            }
        }
        tool("yield", json!({ "result": "done" }))
    });
    h.until("conductor flow loaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "ParallelTeam"));
    h.until_idle();

    let hub = crate::subagent::bus::Hub::global();
    let initial = hub.local_agents(&project_dir);
    assert!(initial.is_empty(), "idle conductor session must not advertise a lead seat: {initial:?}");

    // During a conducted run, active flow workers appear in `local_agents` (lead: false),
    // while the unanswerable conductor root remains hidden.
    h.prompt("run both");
    entered_rx.recv_timeout(Duration::from_secs(10)).expect("Alpha1 entered provider");
    let active = hub.local_agents(&project_dir);
    assert!(
        active.iter().any(|agent| (agent.name == "Alpha1" || agent.name.ends_with("/Alpha1")) && !agent.lead),
        "expected active Alpha1 worker: {active:?}"
    );
    assert!(!active.iter().any(|agent| agent.lead), "conductor root must not advertise as lead: {active:?}");

    // Once the conducted run finishes, no dead lead seat lingers in `local_agents`.
    release_tx.send(()).unwrap();
    h.until("conductor run finished", |event| matches!(event, Event::Flow(FlowEvent::RunFinished { .. })));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !hub.local_agents(&project_dir).is_empty() && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert!(
        hub.local_agents(&project_dir).is_empty(),
        "finished conductor run should leave no lead seat: {:?}",
        hub.local_agents(&project_dir)
    );

    // Switching back to Default team restores the root seat (`lead: true`) and wakes `wait_roster`.
    let seen = hub.roster_version();
    let stop = Arc::new(AtomicBool::new(false));
    let (h2, s2) = (hub.clone(), stop.clone());
    let waiter = std::thread::spawn(move || h2.wait_roster(seen, &s2));
    h.send(Command::SetFlow { flow: FlowChoice::Builtin });
    h.until(
        "Default team loaded",
        |event| matches!(event, Event::Flow(FlowEvent::Loaded { flow, .. }) if &**flow == dove_flow::BUILTIN_ID),
    );
    let next = waiter.join().unwrap();
    assert!(next.is_some_and(|v| v > seen), "wait_roster must wake on SetFlow to Entry mode");
    let restored = hub.local_agents(&project_dir);
    assert!(restored.iter().any(|agent| agent.lead), "entry-mode root seat must be restored: {restored:?}");

    // Switching back to Conductor mode hides the root seat again.
    h.send(Command::SetFlow { flow: FlowChoice::File(conductor_path) });
    h.until("conductor flow reloaded", |event| matches!(event, Event::Flow(FlowEvent::Loaded { name, .. }) if name == "ParallelTeam"));
    assert!(
        hub.local_agents(&project_dir).is_empty(),
        "re-entering conductor mode must hide lead seat: {:?}",
        hub.local_agents(&project_dir)
    );
}
