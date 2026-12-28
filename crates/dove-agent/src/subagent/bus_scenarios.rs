//! Flock agents talking through real sessions: the engine end to end with a
//! scripted provider. Each agent's script reads only its own request (who
//! it is from the system prompt, what happened from the tool results), so
//! the order threads run in can't change the outcome.

use std::{
    ops::ControlFlow,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

use dove_agent_model::{Attachment, Command, Event, Item, MessageKind, Session, StartOptions, Status, TaskState, ToolStatus};
use dove_llm::{
    AbortSignal, Api, AssistantMessage, AuthKind, Catalog, Compat, Content, Context, CredentialSource, ErrorClass, Json, Message, Model,
    Pricing, Provider, Providers, ResolvedAuth, StopReason, StreamEvent, StreamOptions, ToolSpec, Usage,
};
use serde_json::json;

use crate::{
    runtime::{Hooks, Overrides, RuntimeDeps, start_with},
    session::{EntryBody, SessionStore, title::TITLE_PROMPT},
    tools::{Tier, Tool, ToolCx, ToolOutput, ToolTier, task::TaskTool, util},
};

type Sink<'a> = &'a mut dyn FnMut(StreamEvent) -> ControlFlow<()>;
type Script = dyn Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync;

struct FakeProvider {
    script: Box<Script>,
    requests: Mutex<Vec<Context>>,
}

impl Provider for FakeProvider {
    fn api(&self) -> Api {
        Api::AnthropicMessages
    }

    fn stream(&self, _model: &Model, ctx: &Context, _opts: &StreamOptions, _auth: &ResolvedAuth, sink: Sink) {
        let (content, stop_reason) = if ctx.system.first().is_some_and(|system| system == TITLE_PROMPT) {
            (vec![text("<title>Flock</title>")], StopReason::Stop)
        } else {
            self.requests.lock().unwrap().push(ctx.clone());
            (self.script)(ctx)
        };
        let message = AssistantMessage {
            content,
            api: Api::AnthropicMessages,
            provider: "fake".into(),
            model: "m1".into(),
            usage: Usage { input: 100, output: 20, ..Usage::default() },
            stop_reason,
            error_message: (stop_reason == StopReason::Error).then(|| "Anthropic stop_reason: refusal".into()),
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

fn model() -> Model {
    Model {
        provider: "fake".into(),
        id: "m1".into(),
        name: "Fake One".into(),
        api: Api::AnthropicMessages,
        base_url: "http://fake.invalid".into(),
        context_window: 100_000,
        max_tokens: 4096,
        images: false,
        thinking: None,
        pricing: Pricing { input: 3.0, output: 15.0, cache_read: 0.3, cache_write: 3.75 },
        compat: Compat::default(),
        headers: Vec::new(),
    }
}

/// Released by the test (or an abort).
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn wait(&self, abort: &AbortSignal) {
        let mut open = self.open.lock().unwrap();
        while !*open && !abort.is_aborted() {
            open = self.changed.wait_timeout(open, Duration::from_millis(20)).unwrap().0;
        }
    }
}

/// A `read` that holds its turn until the gate opens.
struct GatedRead(Arc<Gate>);

impl Tool for GatedRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, _args: Json, cx: &ToolCx) -> ToolOutput {
        self.0.wait(cx.abort);
        util::ok("contents")
    }
}

struct Harness {
    session: Session,
    events: smol::channel::Receiver<Event>,
    seen: Vec<Event>,
    provider: Arc<FakeProvider>,
    sessions: Arc<SessionStore>,
    dir: PathBuf,
    owns_dir: bool,
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dove-flock-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(dir.join("project")).unwrap();
    std::fs::create_dir_all(dir.join("agent")).unwrap();
    dir
}

impl Harness {
    /// A session in `dir`, on its own session store or on `shared`'s (one
    /// store per process, as in dove).
    fn start(
        dir: PathBuf,
        shared: Option<&Harness>,
        script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static,
        tools: impl Fn() -> Vec<Arc<dyn Tool>> + Send + Sync + 'static,
    ) -> Self {
        Self::open(dir, shared, None, script, tools)
    }

    /// As [`Harness::start`], resuming session `resume` when given.
    fn open(
        dir: PathBuf,
        shared: Option<&Harness>,
        resume: Option<Arc<str>>,
        script: impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static,
        tools: impl Fn() -> Vec<Arc<dyn Tool>> + Send + Sync + 'static,
    ) -> Self {
        let provider = Arc::new(FakeProvider { script: Box::new(script), requests: Mutex::new(Vec::new()) });
        let mut providers = Providers::default();
        providers.register(provider.clone());
        let agent_dir = dir.join("agent");
        let sessions = match shared {
            Some(other) => other.sessions.clone(),
            None => Arc::new(SessionStore::open(&agent_dir).unwrap()),
        };
        let deps = RuntimeDeps {
            providers: Arc::new(providers),
            catalog: Arc::new(Catalog::from_models(vec![model()])),
            creds: Arc::new(FakeCreds),
            sessions: sessions.clone(),
            mcp: None,
            agent_dir,
            overrides: Overrides::default(),
        };
        let hooks = Hooks { tools: Some(Box::new(tools)), ..Hooks::default() };
        let options = StartOptions { cwd: dir.join("project"), model: None, resume, flow: None };
        let session = start_with(deps, options, hooks).unwrap();
        let events = session.events();
        Self { session, events, seen: Vec::new(), provider, sessions, dir, owns_dir: shared.is_none() }
    }

    fn send(&self, command: Command) {
        self.session.send(command).unwrap();
    }

    fn until(&mut self, what: &str, done: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(30);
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

    fn until_status(&mut self, status: Status) {
        let what = format!("{status:?}");
        self.until(&what, |event| matches!(event, Event::Status(s) if *s == status));
    }

    /// Until `done` holds (of the requests) and the session has said Done
    /// since the request it looked at. A turn says Working before its
    /// request, so once a look ends, every status sent before it is queued.
    fn until_done_with(&mut self, what: &str, done: impl Fn(&Harness) -> bool) {
        loop {
            let looked = done(self);
            let mut drained = false;
            while let Ok(event) = self.events.try_recv() {
                self.seen.push(event);
                drained = true;
            }
            let last = self.seen.iter().rev().find_map(|event| match event {
                Event::Status(status) => Some(status),
                _ => None,
            });
            if looked && last == Some(&Status::Done) {
                return;
            }
            if !drained {
                self.until(what, |_| true);
            }
        }
    }

    fn requests(&self) -> Vec<Context> {
        self.provider.requests.lock().unwrap().clone()
    }

    /// Requests of the agent named `name` (by its system prompt).
    fn requests_of(&self, name: &str) -> Vec<Context> {
        self.requests().into_iter().filter(|ctx| me(ctx) == name).collect()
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
        if self.owns_dir {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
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

/// The agent's name, from its Flock prompt block (`You are @Worker1`).
fn me(ctx: &Context) -> String {
    ctx.system
        .iter()
        .find_map(|block| block.split("You are @").nth(1))
        .map(|rest| rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect())
        .unwrap_or_default()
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

fn ran(ctx: &Context, name: &str) -> bool {
    results(ctx).iter().any(|(tool, _, _)| tool == name)
}

/// Everything the agent has seen: user messages and tool results.
fn seen_text(ctx: &Context) -> String {
    let mut all = user_texts(ctx);
    all.extend(results(ctx).into_iter().map(|(_, text, _)| text));
    all.join("\n")
}

/// The number after `Question #` in what the agent saw.
fn question_id(ctx: &Context) -> Option<i64> {
    let seen = seen_text(ctx);
    let rest = seen.split("Question #").nth(1)?;
    rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// A worker: claim T-1 (or the next one after each refusal), then its part.
fn worker(ctx: &Context) -> (Vec<Content>, StopReason) {
    let name = me(ctx);
    let claims: Vec<(String, String, bool)> = results(ctx).into_iter().filter(|(tool, _, _)| tool == "task_claim").collect();
    let Some(held) =
        claims.iter().find(|(_, _, failed)| !failed).map(|(_, text, _)| text["You hold ".len().."You hold ".len() + 3].to_owned())
    else {
        return tool("task_claim", json!({ "id": format!("T-{}", claims.len() + 1) }));
    };
    let finish = |note: &str| {
        if ran(ctx, "task_done") {
            tool("yield", json!({ "result": { "summary": format!("{name} finished {held}") } }))
        } else {
            tool("task_done", json!({ "id": held, "note": note }))
        }
    };
    match name.as_str() {
        "Worker1" => {
            if !ran(ctx, "ask_agent") {
                tool("ask_agent", json!({ "to": "Worker2", "question": "which port?", "timeout_seconds": 30 }))
            } else if !seen_text(ctx).contains("from @Worker3") {
                tool("inbox", json!({ "wait_seconds": 30 }))
            } else {
                finish("alpha done")
            }
        }
        "Worker2" => {
            if !ran(ctx, "answer") {
                match question_id(ctx) {
                    Some(id) => tool("answer", json!({ "question_id": id, "text": "8080" })),
                    None => tool("inbox", json!({ "wait_seconds": 30 })),
                }
            } else if !ran(ctx, "message") {
                tool("message", json!({ "to": "@parent", "body": "beta done; the port is 8080" }))
            } else {
                finish("beta done")
            }
        }
        _ => {
            if !ran(ctx, "message") {
                tool("message", json!({ "to": "Worker1", "body": "gamma needs alpha's API" }))
            } else {
                finish("gamma done")
            }
        }
    }
}

/// The lead records a rule, then starts an agent that finds nothing to do.
#[test]
fn an_agent_starts_with_the_rule_its_lead_recorded() {
    let script = |ctx: &Context| match (me(ctx).as_str(), ran(ctx, "message"), ran(ctx, "task")) {
        ("Looker", ..) => tool("yield", json!({ "nothing": "The folder is empty." })),
        (_, false, _) => tool("message", json!({ "to": "#brief", "body": "style: no emoji in the docs" })),
        (_, _, false) => tool("task", json!({ "context": "c", "blocking": true, "tasks": [{ "name": "Looker", "task": "Look." }] })),
        _ => say("Done."),
    };
    let mut h = Harness::start(scratch(), None, script, lead_tools);
    h.send(Command::Prompt { text: "Tidy the docs folder of this project".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let first = user_texts(&h.requests_of("Looker")[0]).join("\n");
    assert!(
        first.contains("- style: no emoji in the docs (@Flock") && first.contains("\"Tidy the docs folder of this project\""),
        "{first}"
    );
    let lead = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let report = results(&lead).pop().unwrap().1;
    assert!(report.contains("Nothing to do: The folder is empty."), "{report}");
}

/// The lead asks an agent that finished what it did: it answers from its
/// own transcript, and a message to it says how to reach it.
#[test]
fn a_finished_agent_comes_back_to_answer_a_question() {
    let script = |ctx: &Context| match (me(ctx).as_str(), ran(ctx, "task"), ran(ctx, "message"), ran(ctx, "ask_agent")) {
        ("Maker", ..) if !ran(ctx, "yield") => tool("yield", json!({ "result": "The key is kept in src/keys.rs." })),
        ("Maker", ..) => {
            let last = user_texts(ctx).pop().unwrap_or_default();
            assert!(last.contains("asks you (question #") && last.contains("Where is the key?"), "{last}");
            tool("yield", json!({ "result": "In src/keys.rs, as I reported." }))
        }
        (_, false, ..) => tool("task", json!({ "context": "c", "blocking": true, "tasks": [{ "name": "Maker", "task": "Make it." }] })),
        (_, _, false, _) => tool("message", json!({ "to": "Maker", "body": "Where is the key?" })),
        (_, _, _, false) => tool("ask_agent", json!({ "to": "Maker", "question": "Where is the key?", "timeout_seconds": 60 })),
        _ => say("Done."),
    };
    let mut h = Harness::start(scratch(), None, script, lead_tools);
    h.send(Command::Prompt { text: "Make the key store of this app".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let lead = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let results = results(&lead);
    let of = |name: &str| &results.iter().find(|(tool, ..)| tool == name).unwrap().1;
    assert!(of("message").contains("`ask_agent` brings it back to answer a question"), "{}", of("message"));
    assert!(of("ask_agent").contains("In src/keys.rs, as I reported."), "{}", of("ask_agent"));
    assert_eq!(h.requests_of("Maker").len(), 2);
}

/// The same after dove restarted: the agent answers from its saved
/// transcript.
#[test]
fn an_agent_that_finished_before_a_restart_comes_back_to_answer() {
    let dir = scratch();
    let script = |ctx: &Context| match (me(ctx).as_str(), user_texts(ctx).iter().any(|text| text.contains("And now?"))) {
        ("Maker", _) if !ran(ctx, "yield") => tool("yield", json!({ "result": "The key is kept in src/keys.rs." })),
        ("Maker", _) => tool("yield", json!({ "result": "In src/keys.rs, as I reported." })),
        (_, false) if !ran(ctx, "task") => {
            tool("task", json!({ "context": "c", "blocking": true, "tasks": [{ "name": "Maker", "task": "Make it." }] }))
        }
        (_, true) if !ran(ctx, "ask_agent") => {
            tool("ask_agent", json!({ "to": "Maker", "question": "Where is the key?", "timeout_seconds": 60 }))
        }
        _ => say("Done."),
    };
    let mut first = Harness::start(dir.clone(), None, script, lead_tools);
    first.owns_dir = false;
    first.send(Command::Prompt { text: "Make the key store of this app".into(), attachments: Vec::new() });
    first.until_status(Status::Done);
    let session = first.sessions.list_recent(&dir.join("project"), 1).unwrap()[0].id.to_string().into();
    drop(first);

    let mut second = Harness::open(dir, None, Some(session), script, lead_tools);
    second.send(Command::Prompt { text: "And now?".into(), attachments: Vec::new() });
    second.until_status(Status::Done);
    let lead = second.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let (_, answer, _) = results(&lead).into_iter().find(|(tool, ..)| tool == "ask_agent").unwrap();
    assert!(answer.contains("In src/keys.rs, as I reported."), "{answer}");
    let asked = user_texts(&second.requests_of("Maker")[0]);
    assert!(asked[0].contains("Make it.") && asked.last().unwrap().contains("Where is the key?"), "{asked:?}");
}

/// What a worker leaves open goes on the board under its name; the lead
/// reads it with the result and the next worker starts with it. The lead's
/// reply names one of the two: it is reminded of the other, once.
#[test]
fn loose_ends_go_on_the_board_and_reach_the_next_worker() {
    let script = |ctx: &Context| {
        let tasks = results(ctx).iter().filter(|(tool, ..)| tool == "task").count();
        let start = |name: &str| tool("task", json!({ "context": "c", "blocking": true, "tasks": [{ "name": name, "task": "Go." }] }));
        match (me(ctx).as_str(), tasks) {
            ("First", _) => tool("yield", json!({ "result": "Built it.", "open": ["a.rs: not tested", "b.rs: the typo in its title"] })),
            ("Second", _) => tool("yield", json!({ "result": "Tested it.", "open": ["a.rs: not tested"] })),
            (_, 0) => start("First"),
            (_, 1) => start("Second"),
            _ => say("Done; T-1 stays open."),
        }
    };
    let mut h = Harness::start(scratch(), None, script, lead_tools);
    h.send(Command::Prompt { text: "Build the parser of this app".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let lead = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let listed = "T-1 \"a.rs: not tested\"; T-2 \"b.rs: the typo in its title\".";
    assert!(results(&lead)[0].1.contains(&format!("Built it.\n\nLeft open, now on the board: {listed}")), "{:?}", results(&lead)[0]);
    let reminders: Vec<String> = user_texts(&lead).into_iter().filter(|text| text.contains("Your agents left this open")).collect();
    assert!(reminders.len() == 1 && reminders[0].contains("becomes of it: T-2 \"b.rs: the typo in its title\"."), "{reminders:?}");
    let first = user_texts(&h.requests_of("Second")[0]).join("\n");
    assert!(first.contains(&format!("Open on the board, nobody on them yet: {listed}")), "{first}");
    let board = h.seen.iter().rev().find_map(|event| match event {
        Event::TaskBoard { tasks } => Some(tasks.clone()),
        _ => None,
    });
    let board = board.unwrap();
    assert_eq!(board.len(), 2, "one that is open already isn't added again");
    assert!(board.iter().all(|task| task.status == TaskState::Open && task.detail.as_deref() == Some("Left open by @First.")), "{board:?}");
}

/// An assignment its agent won't do, and one the agent's model refuses:
/// both reach the lead as declined, for the user to decide.
#[test]
fn a_declined_assignment_is_not_a_failed_one() {
    let script = |ctx: &Context| match (me(ctx).as_str(), ran(ctx, "task")) {
        ("Unwilling", _) => tool("yield", json!({ "declined": "It would send private mail." })),
        ("Refused", _) => (Vec::new(), StopReason::Error),
        (_, false) => {
            let tasks = json!([{ "name": "Unwilling", "task": "Send it." }, { "name": "Refused", "task": "Check it." }]);
            tool("task", json!({ "context": "c", "blocking": true, "tasks": tasks }))
        }
        _ => say("Done."),
    };
    let mut h = Harness::start(scratch(), None, script, lead_tools);
    h.send(Command::Prompt { text: "Send the mail and check it".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let lead = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let report = results(&lead).pop().unwrap().1;
    assert_eq!(report.matches("status=\"declined\"").count(), 2, "{report}");
    assert!(report.contains("Declined: It would send private mail.") && report.contains("stop_reason: refusal"), "{report}");
    assert_eq!(report.matches("Leave this one to the user").count(), 2, "{report}");
    assert_eq!(h.requests_of("Refused").len(), 1, "asked once");
}

/// The lead: seed the board, start three workers in the background, wait
/// for them (staying reachable), check the board.
fn lead(ctx: &Context) -> (Vec<Content>, StopReason) {
    let waited = results(ctx).into_iter().rfind(|(tool, _, _)| tool == "wait_agents");
    if !ran(ctx, "task_add") {
        let items = json!([{ "title": "alpha" }, { "title": "beta" }, { "title": "gamma" }]);
        tool("task_add", json!({ "items": items }))
    } else if !ran(ctx, "task") {
        let item = json!({ "task": "Claim a task from the board and finish it." });
        tool("task", json!({ "context": "Three independent tasks.", "tasks": [item, item, item] }))
    } else if !waited.is_some_and(|(_, text, _)| text.starts_with("Every awaited worker has finished")) {
        tool("wait_agents", json!({ "timeout_seconds": 30 }))
    } else if !ran(ctx, "tasks") {
        tool("tasks", json!({}))
    } else {
        say("All three tasks are done.")
    }
}

#[test]
fn a_lead_and_three_workers_split_the_board_talk_and_finish() {
    let dir = scratch();
    let mut h = Harness::start(
        dir,
        None,
        |ctx| if me(ctx).starts_with("Worker") { worker(ctx) } else { lead(ctx) },
        || vec![Arc::new(TaskTool::new(&[], false)) as Arc<dyn Tool>],
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "Do the three tasks.".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    // The lead reported done only once every worker had finished.
    let done_at = h.seen.iter().position(|e| matches!(e, Event::Status(Status::Done))).unwrap();
    let Some(Event::Subagents(before)) = h.seen[..done_at].iter().rev().find(|e| matches!(e, Event::Subagents(_))) else {
        panic!("no subagents")
    };
    assert!(before.len() == 3 && before.iter().all(|s| s.status == Status::Done), "{before:#?}");

    // Each worker claimed a different task and finished it.
    let Some(Event::TaskBoard { tasks }) = h.seen.iter().rev().find(|e| matches!(e, Event::TaskBoard { .. })).cloned() else {
        panic!("no board events")
    };
    let trail = h.requests().iter().map(|ctx| format!("{}: {:?}", me(ctx), results(ctx).last())).collect::<Vec<_>>();
    assert!(tasks.iter().all(|task| task.status == TaskState::Done), "{tasks:#?}\n{trail:#?}");
    let mut holders: Vec<String> = tasks.iter().map(|task| task.claimed_by.as_deref().unwrap().to_owned()).collect();
    holders.sort();
    assert_eq!(holders, ["Worker1", "Worker2", "Worker3"]);
    let refused: usize = ["Worker1", "Worker2", "Worker3"]
        .iter()
        .map(|name| {
            let last = h.requests_of(name).pop().unwrap();
            results(&last).iter().filter(|(tool, _, failed)| tool == "task_claim" && *failed).count()
        })
        .sum();
    assert!(refused >= 2, "at least two claims of T-1 lost: {refused}");

    // The question was answered through the bus.
    let w1 = h.requests_of("Worker1").pop().unwrap();
    let asked = results(&w1).into_iter().find(|(tool, _, _)| tool == "ask_agent").unwrap();
    assert!(asked.1.starts_with("@Worker2 answered question #") && asked.1.ends_with(":\n8080"), "{asked:?}");
    // Worker3's note reached Worker1 as a briefing or through its `inbox` wait.
    let seen = seen_text(&w1);
    assert!(seen.contains("from @Worker3: gamma needs alpha's API") || seen.contains("from @Worker3:\ngamma needs alpha's API"), "{seen}");
    // Who it is comes last, in its own block, after everything the three workers share.
    let own = w1.system.last().unwrap();
    assert!(own.starts_with("<agent>\nWorking directory: ") && own.contains("\nYou are @Worker1 (worker)"), "{own}");
    let w2 = h.requests_of("Worker2").pop().unwrap();
    assert_eq!(w1.system[..w1.system.len() - 1], w2.system[..w2.system.len() - 1]);
    // The board's tools are on demand in the built-in flow (called by name here); `yield` ends the list.
    assert!(!w1.tools.iter().any(|spec| spec.name == "task_claim") && w1.tools.last().is_some_and(|spec| spec.name == "yield"));

    // `task` returned at once; the lead stayed reachable and collected
    // every result, and Worker2's note, through `wait_agents`.
    let lead_requests: Vec<Context> = h.requests().into_iter().filter(|ctx| me(ctx).starts_with("Flock")).collect();
    let last = lead_requests.last().unwrap();
    let started = results(last).into_iter().find(|(tool, _, _)| tool == "task").unwrap().1;
    assert!(started.starts_with("Started in the background: Worker1 (worker, fake/m1), Worker2"), "{started}");
    let waits: String = results(last).into_iter().filter(|(tool, _, _)| tool == "wait_agents").map(|(_, text, _)| text).collect();
    for name in ["Worker1", "Worker2", "Worker3"] {
        assert!(waits.contains(&format!("<agent-report from=\"{name}\" agent=\"worker\"")), "{name}: {waits}");
        assert!(waits.contains(&format!("{name} finished T-")), "{name}: {waits}");
    }
    assert!(seen_text(last).contains("from @Worker2") && seen_text(last).contains("beta done; the port is 8080"));
    let board = results(last).pop().unwrap().1;
    assert!(board.contains("T-1 [done by @") && board.contains("T-3 [done by @"), "{board}");

    // The UI saw the conversation.
    let messages: Vec<(String, String, String, MessageKind)> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::AgentMessage { from, to, body, kind, .. } => Some((from.to_string(), to.to_string(), body.clone(), *kind)),
            _ => None,
        })
        .collect();
    assert!(messages.contains(&("Worker1".into(), "Worker2".into(), "which port?".into(), MessageKind::Question)));
    assert!(messages.contains(&("Worker2".into(), "Worker1".into(), "8080".into(), MessageKind::Answer)));
    assert!(messages.contains(&("Worker3".into(), "Worker1".into(), "gamma needs alpha's API".into(), MessageKind::Message)));
    assert!(messages.iter().any(|(from, _, body, _)| from == "Worker2" && body.starts_with("beta done")));
}

/// `tell NAME: BODY` → `message` it; then report the tool's answer.
fn messenger(ctx: &Context) -> (Vec<Content>, StopReason) {
    if matches!(ctx.messages.last(), Some(Message::ToolResult(_))) {
        return say(&results(ctx).pop().unwrap().1);
    }
    // What dove says of the other tasks at work follows the prompt.
    let prompt = user_texts(ctx).into_iter().rfind(|text| text.starts_with("tell ")).unwrap();
    let (to, body) = prompt.trim_start_matches("tell ").split_once(": ").unwrap();
    tool("message", json!({ "to": to, "body": body }))
}

/// Holds its first turn in a gated `read`; afterwards just acknowledges.
fn reader(ctx: &Context) -> (Vec<Content>, StopReason) {
    if user_texts(ctx).last().is_some_and(|u| u == "work") && results(ctx).is_empty() {
        tool("read", json!({ "path": "a.txt" }))
    } else {
        say("noted")
    }
}

#[test]
fn mail_reaches_busy_agents_at_the_next_step_and_wakes_idle_ones_unless_told_not_to() {
    let dir = scratch();
    let gate = Arc::new(Gate::default());
    let tools_gate = gate.clone();
    let mut a = Harness::start(dir.clone(), None, reader, move || vec![Arc::new(GatedRead(tools_gate.clone())) as Arc<dyn Tool>]);
    let mut b = Harness::start(dir, Some(&a), messenger, Vec::new);
    a.until_status(Status::Idle);
    b.until_status(Status::Idle);

    // Busy: A sits in its gated read while B writes.
    a.send(Command::Prompt { text: "work".into(), attachments: Vec::new() });
    a.until("the read runs", |event| matches!(event, Event::ItemUpdated(Item::Tool(call)) if call.status == ToolStatus::Running));
    let name_a = me(&a.requests()[0]);
    assert!(name_a.starts_with("Flock"), "{name_a}");
    b.send(Command::Prompt { text: format!("tell {name_a}: ping one"), attachments: Vec::new() });
    b.until_status(Status::Done);
    gate.open();
    a.until_status(Status::Done);
    let trail: Vec<(Option<String>, Vec<(String, String, bool)>)> =
        a.requests().iter().map(|ctx| (user_texts(ctx).pop(), results(ctx))).collect();
    let second = &a.requests()[1];
    assert!(matches!(ctx_tail(second), [Message::ToolResult(_), Message::User(_)]), "the briefing follows the tool result: {trail:#?}");
    let briefing = user_texts(second).pop().unwrap();
    let name_b = me(&b.requests()[0]);
    assert!(briefing.contains(&format!("from @{name_b}: ping one")), "{briefing}");
    // B started its turn in the project A was at work in.
    let met = user_texts(&b.requests()[0]).pop().unwrap();
    assert!(met.contains(&format!("- @{name_a}, working — task: \"work\"; now: ")), "{met}");
    assert!(results(b.requests().last().unwrap()).pop().unwrap().1.contains("working; sees it at its next step"));
    assert!(a.seen.iter().any(|e| matches!(e, Event::AgentMessage { body, .. } if body == "ping one")));

    // Idle: the message wakes A with a turn of its own.
    b.send(Command::Prompt { text: format!("tell {name_a}: ping two"), attachments: Vec::new() });
    a.until_status(Status::Working);
    a.until_status(Status::Done);
    let woken = a.requests()[2].clone();
    assert!(user_texts(&woken).pop().unwrap().contains("ping two"));
    b.until_status(Status::Done);
    let receipt = results(b.requests().last().unwrap()).pop().unwrap().1;
    assert!(receipt.contains("was idle; woken"), "{receipt}\n{:#?}", b.seen);

    // Wake-ups off: it waits for the next prompt.
    a.send(Command::SetWake { wake: false });
    // Commands carry no reply; give A's thread a moment to take it.
    std::thread::sleep(Duration::from_millis(300));
    b.send(Command::Prompt { text: format!("tell {name_a}: ping three"), attachments: Vec::new() });
    b.until("b's turn", |event| matches!(event, Event::Status(Status::Working)));
    b.until_status(Status::Done);
    assert!(results(b.requests().last().unwrap()).pop().unwrap().1.contains("queued; sees it on its next turn"));
    std::thread::sleep(Duration::from_millis(300));
    let trail: Vec<Option<String>> = a.requests().iter().map(|ctx| user_texts(ctx).pop()).collect();
    assert_eq!(a.requests().len(), 3, "not woken: {trail:#?}");
    a.send(Command::Prompt { text: "next".into(), attachments: Vec::new() });
    a.until_status(Status::Done);
    let users = user_texts(&a.requests()[3]);
    let tail = &users[users.len() - 2..];
    assert_eq!(tail[0], "next");
    assert!(tail[1].contains("ping three"), "{tail:?}");
}

fn ctx_tail(ctx: &Context) -> &[Message] {
    &ctx.messages[ctx.messages.len().saturating_sub(2)..]
}

fn subagent_lists(h: &Harness) -> Vec<Vec<dove_agent_model::Subagent>> {
    h.seen
        .iter()
        .filter_map(|event| match event {
            Event::Subagents(list) => Some(list.clone()),
            _ => None,
        })
        .collect()
}

fn lead_tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(TaskTool::new(&[], false)) as Arc<dyn Tool>]
}

#[test]
fn a_background_worker_asks_the_idle_lead_which_answers_and_is_woken_by_the_result() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Asker" if !ran(ctx, "ask_agent") => {
                tool("ask_agent", json!({ "to": "@parent", "question": "which database?", "timeout_seconds": 30 }))
            }
            "Asker" => {
                let answer = results(ctx).into_iter().find(|(tool, _, _)| tool == "ask_agent").unwrap().1;
                tool("yield", json!({ "result": format!("chose: {}", answer.lines().last().unwrap_or_default()) }))
            }
            _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Asker", "task": "ask" }] })),
            _ => match question_id(ctx).filter(|_| !ran(ctx, "answer")) {
                Some(id) => tool("answer", json!({ "question_id": id, "text": "use sqlite" })),
                None => say("noted"),
            },
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    // The worker got its answer while it ran, from a lead that wasn't
    // blocked in `task`.
    let asker = h.requests_of("Asker").pop().unwrap();
    let asked = results(&asker).into_iter().find(|(tool, _, _)| tool == "ask_agent").unwrap().1;
    assert!(asked.contains("@Flock") && asked.ends_with("use sqlite"), "{asked}");
    let leads: Vec<Context> = h.requests().into_iter().filter(|ctx| me(ctx).starts_with("Flock")).collect();
    let first = results(&leads[1]).pop().unwrap().1;
    assert!(first.starts_with("Started in the background: Asker (worker, fake/m1)."), "{first}");
    // The result came back as a message and woke the lead.
    let last = leads.last().unwrap();
    let briefing = user_texts(last).pop().unwrap();
    assert!(briefing.contains("- Result #") && briefing.contains("from @Asker: done: chose: use sqlite"), "{briefing}");
    assert!(h.seen.iter().any(|e| matches!(e, Event::AgentMessage { kind: MessageKind::Result, from, .. } if &**from == "Asker")));
    // The dock saw it working in the background; the lead said done only
    // after it finished.
    assert!(subagent_lists(&h).iter().any(|list| list.iter().any(|s| s.name == "Asker" && s.status == Status::Working)));
    let done_at = h.seen.iter().position(|e| matches!(e, Event::Status(Status::Done))).unwrap();
    let finished_at =
        h.seen.iter().position(|e| matches!(e, Event::Subagents(list) if list.iter().all(|s| s.status == Status::Done))).unwrap();
    assert!(finished_at < done_at, "the lead stays Working while its worker runs");
    let statuses: Vec<&Status> = h
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::Status(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(statuses.iter().filter(|s| ***s == Status::Done).count(), 1, "{statuses:?}");
}

#[test]
fn the_user_answers_a_worker_and_writes_to_it_as_the_lead() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Asker" if !ran(ctx, "ask_agent") => {
                tool("ask_agent", json!({ "to": "@parent", "question": "which database?", "timeout_seconds": 30 }))
            }
            "Asker" => {
                let answer = results(ctx).into_iter().find(|(tool, _, _)| tool == "ask_agent").unwrap().1;
                tool("yield", json!({ "result": format!("chose: {}", answer.lines().last().unwrap_or_default()) }))
            }
            _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Asker", "task": "ask" }] })),
            // The lead itself never answers: the user does.
            _ => say("noted"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    let Event::AgentMessage { id, .. } = h.until("the question", |e| matches!(e, Event::AgentMessage { kind: MessageKind::Question, .. }))
    else {
        unreachable!()
    };
    // What the user attaches goes on the bus as path mentions the worker reads.
    h.send(Command::Message {
        to: "Asker".into(),
        text: "take your time".into(),
        attachments: vec![Attachment::from_path("notes/schema.md")],
    });
    h.until("the user's note", |e| {
        matches!(e, Event::AgentMessage { kind: MessageKind::Message, to, body, .. }
            if &**to == "Asker" && body == "take your time\n[Attached file: notes/schema.md]")
    });
    h.send(Command::Answer {
        question: format!("#{id}").into(),
        text: "postgres, says the user".into(),
        attachments: vec![Attachment::from_path("erd.png")],
    });
    h.until("the result", |e| matches!(e, Event::AgentMessage { kind: MessageKind::Result, .. }));
    h.until_status(Status::Done);

    let asker = h.requests_of("Asker").pop().unwrap();
    let asked = results(&asker).into_iter().find(|(tool, _, _)| tool == "ask_agent").unwrap().1;
    assert!(asked.ends_with("postgres, says the user\n[Attached image: erd.png]"), "{asked}");
    // An answer to nothing is a warning, not a crash.
    h.send(Command::Answer { question: "not-an-id".into(), text: "x".into(), attachments: Vec::new() });
    h.until("the warning", |e| {
        matches!(e, Event::ItemAdded(dove_agent_model::Item::Notice { level: dove_agent_model::NoticeLevel::Warning, .. }))
    });
}

#[test]
fn a_blocking_item_returns_its_result_inside_the_call() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Quick" => tool("yield", json!({ "result": "quick result" })),
            _ if !ran(ctx, "task") => {
                let item = json!({ "name": "Quick", "task": "q", "blocking": true });
                tool("task", json!({ "context": "", "tasks": [item] }))
            }
            _ => say("done"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let leads: Vec<Context> = h.requests().into_iter().filter(|ctx| me(ctx).starts_with("Flock")).collect();
    assert_eq!(leads.len(), 2, "one turn, no wake-up for a result it already has");
    let (tool, text, failed) = results(&leads[1]).pop().unwrap();
    assert_eq!((tool.as_str(), failed), ("task", false));
    assert!(text.starts_with("<agent-report from=\"Quick\" agent=\"worker\"") && text.contains("quick result"), "{text}");
    assert!(matches!(leads[1].messages.last(), Some(Message::ToolResult(_))), "no briefing repeats it");
    // The bus still has it, for the UI and history.
    assert!(h.seen.iter().any(|e| matches!(e, Event::AgentMessage { kind: MessageKind::Result, .. })));
}

#[test]
fn cancel_stops_the_background_workers_without_waking_the_lead() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Sleeper" => tool("inbox", json!({ "wait_seconds": 60 })),
            _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Sleeper", "task": "wait" }] })),
            _ => say("waiting"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until(
        "the sleeper waits",
        |e| matches!(e, Event::Subagents(list) if list.iter().any(|s| s.activity.as_deref().is_some_and(|a| a.starts_with("inbox")))),
    );
    // Its turn is over but the flock is not: still Working.
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.requests().iter().filter(|ctx| me(ctx).starts_with("Flock")).count() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(!h.seen.iter().any(|e| matches!(e, Event::Status(Status::Done))));
    let started = Instant::now();
    h.send(Command::Cancel);
    h.until_status(Status::Idle);
    assert!(started.elapsed() < Duration::from_secs(10), "the 60s wait was cut short");
    let last = subagent_lists(&h).pop().unwrap();
    assert!(matches!(&last[0].status, Status::Failed(error) if &**error == "Aborted."), "{last:#?}");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(h.requests().iter().filter(|ctx| me(ctx).starts_with("Flock")).count(), 2, "a stopped worker wakes nobody");
}

#[test]
fn a_lead_held_for_its_agents_says_so_and_takes_the_users_next_message_at_once() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Sleeper" => tool("inbox", json!({ "wait_seconds": 60 })),
            _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Sleeper", "task": "wait" }] })),
            _ => say("waiting"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    // Its turn ends with the Sleeper still at work: held, still Working.
    h.until("the hold", |e| matches!(e, Event::Held(true)));
    assert!(!h.seen.iter().any(|e| matches!(e, Event::Status(Status::Done))));
    h.send(Command::Prompt { text: "how is it going?".into(), attachments: Vec::new() });
    h.until("the hold ends", |e| matches!(e, Event::Held(false)));
    let deadline = Instant::now() + Duration::from_secs(10);
    let asked = |h: &Harness| {
        h.requests().iter().any(|ctx| me(ctx).starts_with("Flock") && user_texts(ctx).iter().any(|u| u.contains("how is it going?")))
    };
    while !asked(&h) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(asked(&h), "the message ran at once, not after the Sleeper");
    let last = subagent_lists(&h).pop().unwrap();
    assert!(last.iter().any(|s| &*s.id == "Sleeper" && s.status == Status::Working), "{last:#?}");
    h.send(Command::Cancel);
    h.until_status(Status::Idle);
}

#[test]
fn the_user_stops_one_workers_turn_its_lead_reads_why_and_can_resume_it() {
    const WHY: &str = "Stopped by the user: they pressed Stop while it drove.";
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Driver" if user_texts(ctx).iter().any(|u| u.contains("the user stopped you")) => {
                tool("yield", json!({ "result": "picked up" }))
            }
            "Driver" | "Other" => tool("inbox", json!({ "wait_seconds": 60 })),
            _ if !ran(ctx, "task") => tool(
                "task",
                json!({ "context": "", "tasks": [{ "name": "Driver", "task": "drive" }, { "name": "Other", "task": "wait" }] }),
            ),
            _ if seen_text(ctx).contains(WHY) && results(ctx).iter().filter(|(tool, _, _)| tool == "task").count() == 1 => {
                tool("task", json!({ "context": "", "tasks": [{ "resume": "Driver", "task": "go on", "blocking": true }] }))
            }
            _ => say("noted"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until("both wait", |e| {
        matches!(e, Event::Subagents(list) if list.len() == 2
            && list.iter().all(|s| s.activity.as_deref().is_some_and(|a| a.starts_with("inbox"))))
    });
    let started = Instant::now();
    h.send(Command::StopWorker { name: "Driver".into(), reason: WHY.into() });
    h.until("Driver's result", |e| matches!(e, Event::AgentMessage { kind: MessageKind::Result, from, .. } if &**from == "Driver"));
    assert!(started.elapsed() < Duration::from_secs(10), "its 60s wait was cut short");
    // Stopped, it waits: nothing of it failed (the task goes on).
    let driver: Vec<Status> = subagent_lists(&h).into_iter().flatten().filter(|s| &*s.id == "Driver").map(|s| s.status).collect();
    let worked = driver.iter().position(|status| *status == Status::Working).expect("Driver worked");
    assert!(driver[worked..].contains(&Status::Idle), "{driver:?}");
    assert!(!driver.iter().any(|status| matches!(status, Status::Failed(_))), "{driver:?}");
    // The lead wakes for it, reads why and resumes it; the other worker goes on.
    h.until("the resumed result", |e| {
        matches!(e, Event::AgentMessage { kind: MessageKind::Result, from, body, .. } if &**from == "Driver" && body.contains("picked up"))
    });
    let leads: Vec<Context> = h.requests().into_iter().filter(|ctx| me(ctx).starts_with("Flock")).collect();
    let woke = leads.iter().find(|ctx| seen_text(ctx).contains(WHY)).expect("the lead read why Driver stopped");
    assert!(seen_text(woke).contains(&format!("from @Driver: stopped: {WHY}")), "{}", seen_text(woke));
    assert_eq!(h.requests_of("Driver").len(), 2, "its turn ended at the stop; one more when resumed");
    assert_eq!(h.requests_of("Other").len(), 1);
    let last = subagent_lists(&h).pop().unwrap();
    assert!(last.iter().any(|s| &*s.id == "Other" && s.status == Status::Working), "{last:#?}");
    // Stopping an agent that isn't running changes nothing.
    h.send(Command::StopWorker { name: "Nobody".into(), reason: WHY.into() });
    h.send(Command::Cancel);
    h.until_status(Status::Idle);
}

/// A `bash`-named exec-tier tool: it asks for approval in `write` mode.
struct Shell;

impl Tool for Shell {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash".into(),
            description: "Run a command".into(),
            parameters: json!({ "type": "object", "properties": { "command": { "type": "string" } } }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Exec, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        util::ok(format!("ran {}", args["command"].as_str().unwrap_or_default()))
    }
}

#[test]
fn workers_approvals_reach_the_session_one_at_a_time_and_grants_are_shared() {
    let dir = scratch();
    std::fs::write(dir.join("agent/config.json"), json!({ "approvals": { "mode": "write" } }).to_string()).unwrap();
    let mut h = Harness::start(
        dir,
        None,
        |ctx| match me(ctx).as_str() {
            name @ ("W1" | "W2") => {
                let runs = results(ctx).iter().filter(|(tool, _, failed)| tool == "bash" && !failed).count();
                if runs < 2 {
                    tool("bash", json!({ "command": format!("cargo test --test {name}-{runs}") }))
                } else {
                    tool("yield", json!({ "result": "tested" }))
                }
            }
            _ if !ran(ctx, "task") => {
                let tasks = json!([{ "name": "W1", "task": "test" }, { "name": "W2", "task": "test" }]);
                tool("task", json!({ "context": "", "tasks": tasks }))
            }
            _ => match results(ctx).last() {
                Some((tool, text, _)) if tool == "wait_agents" && text.starts_with("Every awaited worker") => say("done"),
                _ => tool("wait_agents", json!({ "timeout_seconds": 30 })),
            },
        },
        || vec![Arc::new(TaskTool::new(&[], false)) as Arc<dyn Tool>, Arc::new(Shell)],
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });

    // The first request; the second waits its turn instead of showing.
    let first = match h.until("a worker's approval", |e| matches!(e, Event::ApprovalRequested(_))) {
        Event::ApprovalRequested(approval) => approval,
        _ => unreachable!(),
    };
    let (first_name, second_name) = if first.title.starts_with("[W1] ") { ("W1", "W2") } else { ("W2", "W1") };
    assert_eq!(first.title, format!("[{first_name}] $ cargo test --test {first_name}-0"));
    assert!(first.tool.is_none(), "it isn't one of the lead's items");
    // Both are blocked on it, and peers see that.
    h.until(
        "both waiting",
        |e| matches!(e, Event::Subagents(list) if list.len() == 2 && list.iter().all(|s| s.status == Status::NeedsYou)),
    );
    std::thread::sleep(Duration::from_millis(200));
    let shown = h.seen.iter().filter(|e| matches!(e, Event::ApprovalRequested(_))).count();
    assert_eq!(shown, 1, "one prompt at a time");

    // Approve for the session: the queued one shows next.
    h.send(Command::Respond { approval: first.id.clone(), option: "allow-always".into() });
    let second = match h.until("the queued approval", |e| matches!(e, Event::ApprovalRequested(_))) {
        Event::ApprovalRequested(approval) => approval,
        _ => unreachable!(),
    };
    assert_eq!(second.title, format!("[{second_name}] $ cargo test --test {second_name}-0"));
    assert!(h.seen.iter().any(|e| matches!(e, Event::ApprovalResolved { id } if *id == first.id)));
    h.send(Command::Respond { approval: second.id.clone(), option: "allow".into() });
    h.until_status(Status::Done);

    // Each worker ran bash twice; the grant from one covered both second runs.
    let asked = h.seen.iter().filter(|e| matches!(e, Event::ApprovalRequested(_))).count();
    assert_eq!(asked, 2, "the session grant covers every agent");
    for name in ["W1", "W2"] {
        let last = h.requests_of(name).pop().unwrap();
        let ran: Vec<String> = results(&last).into_iter().filter(|(tool, _, _)| tool == "bash").map(|(_, text, _)| text).collect();
        assert_eq!(ran, [format!("ran cargo test --test {name}-0"), format!("ran cargo test --test {name}-1")]);
    }
}

/// The digger waits for mail until it is stopped; revived, it yields what
/// it remembers. The lead starts it, or revives it when told it was cut off.
fn revival(ctx: &Context) -> (Vec<Content>, StopReason) {
    let users = user_texts(ctx);
    match me(ctx).as_str() {
        "Digger" if users.last().is_some_and(|u| u.contains("Continue with this:\n\nfinish up")) => {
            let remembered = users.iter().any(|u| u == "Your assignment:\n\ndig");
            tool("yield", json!({ "result": format!("revived; remembers the assignment: {remembered}") }))
        }
        "Digger" => tool("inbox", json!({ "wait_seconds": 60 })),
        _ if users.last().is_some_and(|u| u.contains("Interrupted agents")) && matches!(ctx.messages.last(), Some(Message::User(_))) => {
            let item = json!({ "resume": "Digger", "task": "finish up", "blocking": true });
            tool("task", json!({ "context": "", "tasks": [item] }))
        }
        _ if users.first().is_some_and(|u| u == "start") && !ran(ctx, "task") => {
            tool("task", json!({ "context": "", "tasks": [{ "name": "Digger", "task": "dig" }] }))
        }
        _ => say("ok"),
    }
}

#[test]
fn a_stopped_worker_is_revived_after_a_restart_with_its_own_history() {
    let dir = scratch();
    let mut first = Harness::start(dir.clone(), None, revival, lead_tools);
    first.owns_dir = false;
    first.until_status(Status::Idle);
    first.send(Command::Prompt { text: "start".into(), attachments: Vec::new() });
    first.until(
        "the digger waits",
        |e| matches!(e, Event::Subagents(list) if list.iter().any(|s| s.activity.as_deref().is_some_and(|a| a.starts_with("inbox")))),
    );
    // Its call is saved right after it shows; then the inbox wait starts.
    std::thread::sleep(Duration::from_millis(200));
    let session = first.sessions.list_recent(&dir.join("project"), 1).unwrap()[0].id.clone();
    // dove goes away mid-run.
    drop(first);

    let mut second = Harness::open(dir, None, Some(session.to_string().into()), revival, lead_tools);
    // The digger is offered for Resume; the user types instead.
    second.until_status(Status::Interrupted);
    second.send(Command::Prompt { text: "continue".into(), attachments: Vec::new() });
    second.until_status(Status::Done);
    let lead = second.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let briefing = user_texts(&lead).into_iter().find(|u| u.contains("Interrupted agents")).unwrap();
    assert!(briefing.contains("- @Digger (worker): dig; last: inbox"), "{briefing}");
    let digger = second.requests_of("Digger").pop().unwrap();
    let users = user_texts(&digger);
    assert_eq!(users[0], "Your assignment:\n\ndig", "its saved transcript came back");
    assert!(results(&digger).iter().any(|(tool, _, _)| tool == "inbox"), "its tool calls too");
    let last = second.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let result = results(&last).into_iter().rfind(|(tool, _, _)| tool == "task").unwrap().1;
    assert!(result.starts_with("<agent-report from=\"Digger\"") && result.contains("revived; remembers the assignment: true"), "{result}");
}

/// The preamble (the spawner's role block) in `ctx`'s system prompt.
fn preamble(ctx: &Context) -> &str {
    let heading = crate::subagent::registry::ROLE_HEADING;
    ctx.system.iter().find(|block| block.starts_with(heading)).expect("a subagent's request")
}

/// The heading of the role block's shared-tree part.
const SHARED_TREE: &str = "# Shared working tree";

/// A lead whose first batch is two workers, a runner and a worker with its
/// own copy of the project, and whose second is one worker; each yields at
/// once.
fn tree_sharers(ctx: &Context) -> (Vec<Content>, StopReason) {
    let batches = results(ctx).iter().filter(|(tool, _, _)| tool == "task").count();
    match me(ctx).as_str() {
        "Scout" => tool("yield", json!({ "result": { "summary": "s", "files": [] } })),
        "W1" | "W2" | "Alone" | "Solo" => tool("yield", json!({ "result": "done" })),
        _ if batches == 0 => {
            let tasks = json!([
                { "name": "W1", "task": "a" },
                { "name": "W2", "task": "b" },
                { "name": "Scout", "agent": "runner", "task": "look" },
                { "name": "Alone", "task": "c", "isolated": true },
            ]);
            tool("task", json!({ "context": "Each owns a file.", "blocking": true, "tasks": tasks }))
        }
        _ if batches == 1 => {
            let tasks = json!([{ "name": "Solo", "task": "d" }]);
            tool("task", json!({ "context": "Each owns a file.", "blocking": true, "tasks": tasks }))
        }
        _ => say("done"),
    }
}

#[test]
fn agents_editing_the_same_tree_at_once_are_told_not_to_build() {
    let mut h = Harness::start(scratch(), None, tree_sharers, lead_tools);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let first = |name: &str| h.requests_of(name).into_iter().next().unwrap_or_else(|| panic!("{name} never ran"));
    let (w1, w2) = (first("W1"), first("W2"));
    let block = preamble(&w1);
    let (context, tree) = (block.find("Each owns a file.").unwrap(), block.find(SHARED_TREE).expect(block));
    assert!(context < tree, "the shared-tree part follows the context: {block}");
    assert_eq!(preamble(&w2), preamble(&w1), "the two share one cached prompt");
    for (name, why) in [("Scout", "a runner edits nothing"), ("Alone", "it has its own copy"), ("Solo", "nobody else is editing")] {
        let ctx = first(name);
        let block = preamble(&ctx);
        assert!(block.contains("Each owns a file.") && !block.contains(SHARED_TREE), "{name}: {why}\n{block}");
    }
}

/// Two workers yield; the lead then sends a check that failed back to the
/// one that owns it.
fn sent_back(ctx: &Context) -> (Vec<Content>, StopReason) {
    let batches = results(ctx).iter().filter(|(tool, _, _)| tool == "task").count();
    match me(ctx).as_str() {
        "Fixer" | "Other" => tool("yield", json!({ "result": format!("done after {} messages", user_texts(ctx).len()) })),
        _ if batches == 0 => {
            let tasks = json!([{ "name": "Fixer", "task": "fix a" }, { "name": "Other", "task": "fix b" }]);
            tool("task", json!({ "context": "Each owns a file.", "blocking": true, "tasks": tasks }))
        }
        _ if batches == 1 => {
            let tasks = json!([{ "resume": "Fixer", "task": "test_a fails: fix it" }]);
            tool("task", json!({ "context": "The build is green now.", "blocking": true, "tasks": tasks }))
        }
        _ => say("done"),
    }
}

#[test]
fn a_finished_worker_sent_a_failed_check_continues_from_the_cached_prompt() {
    let mut h = Harness::start(scratch(), None, sent_back, lead_tools);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let fixer = h.requests_of("Fixer");
    assert_eq!(fixer.len(), 2, "its first run and the one it was sent back for");
    let (first, resumed) = (&fixer[0], &fixer[1]);
    // Everything before its transcript is what the provider cached: the
    // first batch's context, that it shared the tree, the peers it had.
    assert_eq!(resumed.system, first.system);
    assert_eq!(resumed.tools, first.tools);
    assert!(preamble(first).contains("Each owns a file.") && preamble(first).contains(SHARED_TREE), "{}", preamble(first));
    assert!(first.system.last().unwrap().contains("You are @Fixer (worker)"));
    // It continues its own transcript; the new batch's context comes with the instruction.
    assert_eq!(
        user_texts(resumed),
        [
            "Your assignment:\n\nfix a",
            "<flock-briefing>\nFor orientation, the user asked of the whole team: \"go\" Your assignment says which part is \
             yours.\n</flock-briefing>",
            "Your lead read your result and has more for you. Your work so far is above.\n\ntest_a fails: fix it\n\n\
             Every agent in this batch got this context:\n\nThe build is green now.",
        ]
    );
    assert!(ran(resumed, "yield"), "what it handed in is part of what it knows");
    let last = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let result = results(&last).into_iter().rfind(|(tool, _, _)| tool == "task").unwrap().1;
    assert!(result.starts_with("<agent-report from=\"Fixer\"") && result.contains("done after 3 messages"), "{result}");
    // What it used the first time stays in its total: each request reports 20 output tokens.
    let Some(Event::Subagents(agents)) = h.seen.iter().rev().find(|e| matches!(e, Event::Subagents(_))) else { panic!("no subagents") };
    let output = |name: &str| agents.iter().find(|agent| &*agent.id == name).map(|agent| agent.usage.output_tokens);
    assert_eq!((output("Fixer"), output("Other")), (Some(40), Some(20)), "{agents:#?}");
    // Its second run's items join the one transcript the IDE keeps for it
    // (and its edits the session's change, by item id): none takes the id
    // of one from its first run.
    let ids: Vec<String> = h
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::Worker { agent, event } if &**agent == "Fixer" => match &**event {
                Event::ItemAdded(item) => Some(item.id().to_string()),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
    assert!(ids.iter().any(|id| id.contains('.')), "the second run's ids are its own: {ids:?}");
}

/// A lead whose worker answers what it was last told, then finishes.
fn written_to(ctx: &Context) -> (Vec<Content>, StopReason) {
    match me(ctx).as_str() {
        "Quick" => {
            let told = user_texts(ctx).last().and_then(|text| text.lines().last().map(str::to_owned)).unwrap_or_default();
            tool("yield", json!({ "result": format!("answered: {told}") }))
        }
        _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Quick", "task": "q", "blocking": true }] })),
        _ => say("noted"),
    }
}

/// The user writes to a worker whose turn is over: nothing reads its
/// mailbox any more, so it goes on from its own transcript with the
/// message, and what it hands in reaches the lead.
#[test]
fn a_message_to_a_finished_worker_starts_it_again_with_the_message() {
    let mut h = Harness::start(scratch(), None, written_to, lead_tools);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let before_steer = h.seen.len();
    h.send(Command::Message { to: "Quick".into(), text: "add a doc comment too".into(), attachments: Vec::new() });
    h.until("its second result", |e| {
        matches!(e, Event::AgentMessage { kind: MessageKind::Result, from, body, .. }
            if &**from == "Quick" && body.contains("answered: add a doc comment too"))
    });
    let woke_up = h.seen[before_steer..].iter().any(|e| {
        matches!(
            e,
            Event::Subagents(list)
                if list.iter().any(|s| s.name == "Quick" && matches!(s.status, Status::Starting | Status::Working))
        )
    });
    assert!(woke_up, "steering a finished worker must mark it running again in Event::Subagents");
    let quick = h.requests_of("Quick");
    assert_eq!(quick.len(), 2, "its first run and the one the message started");
    let (first, resumed) = (user_texts(&quick[0]), user_texts(&quick[1]));
    assert_eq!(resumed.first(), first.first(), "{resumed:?}");
    assert_eq!(
        resumed.last().map(String::as_str),
        Some(format!("{}add a doc comment too", crate::subagent::registry::USER_WROTE).as_str())
    );
    assert!(ran(&quick[1], "yield"), "it goes on from its own transcript");
    let warned = h.seen.iter().any(|e| matches!(e, Event::ItemAdded(Item::Notice { level: dove_agent_model::NoticeLevel::Warning, .. })));
    assert!(!warned, "{:#?}", h.seen);
}

/// Sending `StopWorker` immediately followed by `Message` (what "Restart this
/// step" does on an active worker) cuts off the in-flight turn and revives the
/// worker with the restart instruction instead of dropping the message.
#[test]
fn stop_worker_followed_by_message_restarts_running_worker() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Driver" if user_texts(ctx).iter().any(|u| u.contains("Start this step over")) => {
                tool("yield", json!({ "result": "restarted cleanly" }))
            }
            "Driver" => tool("inbox", json!({ "wait_seconds": 60 })),
            _ if !ran(ctx, "task") => tool("task", json!({ "context": "", "tasks": [{ "name": "Driver", "task": "drive" }] })),
            _ => say("noted"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until(
        "Driver waiting in inbox",
        |e| matches!(e, Event::Subagents(list) if list.iter().any(|s| s.name == "Driver" && s.activity.as_deref().is_some_and(|a| a.starts_with("inbox")))),
    );

    let started = Instant::now();
    h.send(Command::StopWorker { name: "Driver".into(), reason: "The user restarted this step.".into() });
    h.send(Command::Message {
        to: "Driver".into(),
        text: "Start this step over from the beginning: drive.".into(),
        attachments: Vec::new(),
    });
    h.until("restarted result", |e| {
        matches!(e, Event::AgentMessage { kind: MessageKind::Result, from, body, .. }
            if &**from == "Driver" && body.contains("restarted cleanly"))
    });
    assert!(started.elapsed() < Duration::from_secs(10), "the 60s wait was cut short");
    h.until_status(Status::Done);

    let driver = h.requests_of("Driver");
    assert_eq!(driver.len(), 2, "the stopped turn plus the restarted run");
    assert!(user_texts(&driver[1]).last().is_some_and(|u| u.contains("Start this step over")));
    let last = subagent_lists(&h).pop().unwrap();
    assert!(last.iter().any(|s| s.name == "Driver" && s.status == Status::Done), "{last:#?}");
    let warned = h.seen.iter().any(|e| matches!(e, Event::ItemAdded(Item::Notice { level: dove_agent_model::NoticeLevel::Warning, .. })));
    assert!(!warned, "{:#?}", h.seen);
}

/// A lead that wants a reviewer on its small change, then finishes.
fn wants_a_review(ctx: &Context) -> (Vec<Content>, StopReason) {
    match me(ctx).as_str() {
        "Checker" => tool("yield", json!({ "result": { "verdict": "approve", "summary": "fine", "issues": [] } })),
        _ if !ran(ctx, "task") => {
            let item = json!({ "name": "Checker", "agent": "reviewer", "task": "Review the change.", "blocking": true });
            tool("task", json!({ "context": "", "tasks": [item] }))
        }
        _ => say("Done; the tests pass."),
    }
}

/// A small task in a repository, the user not asking for a review: the
/// lead's reviewer is declined before anything starts, and the lead
/// finishes alone.
#[test]
fn a_small_task_is_done_by_the_lead_alone_its_review_declined() {
    let dir = scratch();
    crate::subagent::isolation::git(&dir.join("project"), &["init", "-q"]).unwrap();
    let mut h = Harness::start(dir, None, wants_a_review, lead_tools);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "Rename the helper and fix its test.".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let requests = h.requests();
    assert!(requests.iter().all(|ctx| me(ctx).starts_with("Flock")), "only the lead asked the model");
    assert_eq!(requests.len(), 2, "the declined call, then the reply");
    let (tool, text, failed) = results(&requests[1]).pop().unwrap();
    assert!(tool == "task" && failed && text.starts_with("Nothing started: Checker would review"), "{text}");
    assert!(text.contains("this run's change is 0 files, 0 lines") && text.contains("run the tests that cover it once"), "{text}");
    let started = subagent_lists(&h).into_iter().flatten().count();
    assert_eq!(started, 0, "no agent was even registered");
}

/// The same lead, asked for a review by the user, gets its reviewer.
#[test]
fn a_review_the_user_asked_for_starts() {
    let mut h = Harness::start(scratch(), None, wants_a_review, lead_tools);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "Fix the bug, then have it reviewed.".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    assert_eq!(h.requests_of("Checker").len(), 1);
    let lead = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let (_, text, failed) = results(&lead).pop().unwrap();
    assert!(!failed && text.contains("approve"), "{text}");
}

/// A worker's first request starts with its lead's bytes: the same static
/// and project blocks (one cache entry for both), then its role block where
/// the lead has its lead block; its tools are the lead's, schema for schema,
/// then its `yield`.
#[test]
fn a_helpers_request_starts_with_its_leads_static_and_project_blocks() {
    let mut h = Harness::start(
        scratch(),
        None,
        |ctx| match me(ctx).as_str() {
            "Helper" => tool("yield", json!({ "result": "done" })),
            _ if !ran(ctx, "task") => {
                tool("task", json!({ "context": "", "tasks": [{ "name": "Helper", "task": "h", "blocking": true }] }))
            }
            _ => say("done"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    let lead = h.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let helper = h.requests_of("Helper").into_iter().next().expect("the helper ran");
    assert_eq!((&lead.system[0], &lead.system[2]), (&helper.system[0], &helper.system[1]), "static and project blocks, byte for byte");
    assert!(lead.system[1].starts_with(crate::prompt::system::AGENTS), "{}", lead.system[1]);
    assert!(helper.system[2].starts_with(crate::subagent::registry::ROLE_HEADING), "{}", helper.system[2]);
    let (last, listed) = helper.tools.split_last().expect("the helper's tools");
    assert_eq!(last.name, "yield");
    assert_eq!(lead.tools[..], listed[..], "the lead's tool list, byte for byte");
}

/// `wait_agents` is directly listed right after `task` for the lead (not
/// on-demand), refused for a worker with the exact same listed schema prefix,
/// still resolvable via `tool(name: "wait_agents")`, and a plain worker named
/// `VerifyFix` is not falsely declined by the small-change review gate.
#[test]
fn wait_agents_is_directly_listed_for_the_lead_and_refused_for_a_worker() {
    let dir = scratch();
    crate::subagent::isolation::git(&dir.join("project"), &["init", "-q"]).unwrap();
    let mut h = Harness::start(
        dir,
        None,
        |ctx| match me(ctx).as_str() {
            "VerifyFix" => {
                if !ran(ctx, "wait_agents") {
                    tool("wait_agents", json!({}))
                } else {
                    tool("yield", json!({ "result": "verified" }))
                }
            }
            _ if !ran(ctx, "task") => tool(
                "task",
                json!({
                    "context": "Run checks.",
                    "tasks": [{ "agent": "worker", "name": "VerifyFix", "task": "run checks" }]
                }),
            ),
            _ if !results(ctx).iter().any(|(name, text, failed)| name == "tool" && !failed && text.starts_with("Every awaited worker")) => {
                tool("tool", json!({ "name": "wait_agents", "args": { "timeout_seconds": 30 } }))
            }
            _ => say("all set"),
        },
        lead_tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "check the fix".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    let lead = h.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let lead_names: Vec<&str> = lead.tools.iter().map(|spec| spec.name.as_str()).collect();
    let task_at = lead_names.iter().position(|name| *name == "task").expect("task listed");
    assert_eq!(lead_names.get(task_at + 1), Some(&"wait_agents"), "wait_agents directly follows task: {lead_names:?}");
    let on_demand = lead.system[0].split("On demand:").nth(1).unwrap_or("");
    assert!(!on_demand.contains("`wait_agents`"), "wait_agents must not appear under On demand:\n{on_demand}");

    let worker_requests = h.requests_of("VerifyFix");
    assert_eq!(worker_requests.len(), 2, "VerifyFix was not declined, tried wait_agents, then yielded");
    let (last_tool, worker_listed) = worker_requests[0].tools.split_last().expect("worker tools");
    assert_eq!(last_tool.name, "yield");
    assert_eq!(lead.tools[..], worker_listed[..], "worker shares exact listed tool prefix with lead");
    let worker_wait = results(&worker_requests[1]).into_iter().find(|(name, _, _)| name == "wait_agents").unwrap();
    assert!(worker_wait.2, "worker wait_agents must be refused");
    assert_eq!(worker_wait.1, "This agent has no workers to wait on.");

    let lead_last = h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let waited = results(&lead_last).into_iter().find(|(name, _, _)| name == "tool").unwrap();
    assert!(!waited.2 && waited.1.starts_with("Every awaited worker"), "gateway wait_agents still works: {waited:?}");
    assert!(seen_text(&lead_last).contains("verified"), "worker result reached lead: {}", seen_text(&lead_last));
}

/// A lead that hands two digs out, then (`lead_waits`) waits for mail in the
/// same turn; its workers wait for mail too. Back after dove closed, a
/// worker hands in what it remembers.
fn dig(lead_waits: bool) -> impl Fn(&Context) -> (Vec<Content>, StopReason) + Send + Sync + 'static {
    move |ctx| {
        let users = user_texts(ctx);
        match me(ctx).as_str() {
            name @ ("W1" | "W2") if users.last().is_some_and(|u| u.starts_with("dove closed while you were working")) => {
                let remembered = users.first().is_some_and(|u| u.starts_with("Your assignment:\n\ndig "));
                tool("yield", json!({ "result": format!("{name} went on; remembers its assignment: {remembered}") }))
            }
            "W1" | "W2" => tool("inbox", json!({ "wait_seconds": 60 })),
            _ if !ran(ctx, "task") => {
                tool("task", json!({ "context": "", "tasks": [{ "name": "W1", "task": "dig one" }, { "name": "W2", "task": "dig two" }] }))
            }
            _ if lead_waits && !ran(ctx, "inbox") => tool("inbox", json!({ "wait_seconds": 60 })),
            _ => say("ok"),
        }
    }
}

/// A session of [`dig`] with both workers waiting (and the lead, when it
/// does), and its id.
fn digging(dir: &std::path::Path, lead_waits: bool) -> (Harness, Arc<str>) {
    let mut h = Harness::start(dir.to_path_buf(), None, dig(lead_waits), lead_tools);
    h.owns_dir = false;
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until("both workers wait", |e| {
        matches!(e, Event::Subagents(list) if list.len() == 2
            && list.iter().all(|s| s.activity.as_deref().is_some_and(|a| a.starts_with("inbox"))))
    });
    // The lead's second request: its wait for mail, or the end of its turn.
    let deadline = Instant::now() + Duration::from_secs(10);
    while h.requests().iter().filter(|ctx| me(ctx).starts_with("Flock")).count() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Each call is saved right after it shows; then its wait starts.
    std::thread::sleep(Duration::from_millis(300));
    let session = h.sessions.list_recent(&dir.join("project"), 1).unwrap()[0].id.to_string().into();
    (h, session)
}

fn notices(h: &Harness) -> Vec<String> {
    h.seen
        .iter()
        .filter_map(|event| match event {
            Event::ItemAdded(Item::Notice { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The status a reopened session settles in: the first after `Starting`.
fn reopened(h: &mut Harness) -> Status {
    match h.until("the reopened session's status", |e| matches!(e, Event::Status(status) if *status != Status::Starting)) {
        Event::Status(status) => status,
        _ => unreachable!(),
    }
}

/// dove closes while a lead and its two workers are mid-run. Reopened, the
/// session and both workers are interrupted, not failed; one `Resume` on the
/// session brings all three back from their saved transcripts and they finish.
#[test]
fn a_session_dove_closed_on_is_interrupted_and_one_resume_brings_the_lead_and_its_workers_back() {
    let dir = scratch();
    let (first, session) = digging(&dir, true);
    // dove goes away mid-run: nobody stopped anything.
    drop(first);

    let mut second = Harness::open(dir.clone(), None, Some(session.clone()), dig(true), lead_tools);
    second.owns_dir = false;
    assert_eq!(reopened(&mut second), Status::Interrupted);
    let listed = subagent_lists(&second).pop().expect("its workers are listed again");
    assert_eq!(listed.len(), 2);
    assert!(listed.iter().all(|s| s.status == Status::Interrupted), "interrupted, not failed: {listed:#?}");
    let said = notices(&second).join("\n");
    // (The session closed in order, so the lead's own call has its result.)
    assert!(said.contains("Interrupted: dove closed while this turn ran and @W"), "{said}");
    assert!(said.contains("were working. Resume goes on from where it stopped, with its 2 agents"), "{said}");
    assert!(second.requests().is_empty(), "nothing goes on before the user says so");

    second.send(Command::Resume);
    // Done can come before the lead read its workers' results: each wakes
    // it again. Wait for the turn that read both.
    second.until_done_with("the lead reading both results", |h| {
        h.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).is_some_and(|ctx| {
            let read = seen_text(&ctx);
            read.contains("W1 went on; remembers its assignment: true") && read.contains("W2 went on; remembers its assignment: true")
        })
    });
    // Each worker went on from its own transcript, with the assignment it had.
    for (name, task) in [("W1", "dig one"), ("W2", "dig two")] {
        let requests = second.requests_of(name);
        assert_eq!(requests.len(), 1, "{name} was started once");
        let users = user_texts(&requests[0]);
        assert_eq!(users[0], format!("Your assignment:\n\n{task}"), "its saved transcript came back");
        assert!(ran(&requests[0], "inbox"), "the call dove's closing cut is part of it");
        let last = users.last().unwrap();
        assert!(last.starts_with("dove closed while you were working") && last.ends_with(task), "{last}");
    }
    // The lead's turn went on where it stopped: no new prompt, a note of what happened.
    let lead = second.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let users = user_texts(&lead);
    assert_eq!(users.iter().filter(|u| !u.starts_with('<')).collect::<Vec<_>>(), ["go"], "nothing new was asked: {users:#?}");
    let note = users.iter().find(|u| u.contains("reason=\"resumed\"")).expect("the lead is told it goes on");
    assert!(note.contains("Go on with your turn from where it stopped."), "{note}");
    assert!(note.contains("@W1") && note.contains("@W2") && note.contains("go on from where dove's closing stopped them"), "{note}");
    // The call dove's closing cut has a failed result, so the request is whole.
    let (_, cut, failed) = results(&lead).into_iter().find(|(tool, _, _)| tool == "inbox").unwrap();
    assert!(failed, "{cut}");
    // Both results reached it.
    let last = second.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let read = seen_text(&last);
    assert!(
        read.contains("W1 went on; remembers its assignment: true") && read.contains("W2 went on; remembers its assignment: true"),
        "{read}"
    );
    let ended = subagent_lists(&second).pop().unwrap();
    assert!(ended.iter().all(|s| s.status == Status::Done), "{ended:#?}");
    drop(second);

    // Nothing is left to resume.
    let mut third = Harness::open(dir, None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut third), Status::Idle);
    assert!(!notices(&third).iter().any(|text| text.starts_with("Interrupted")));
}

/// The lead had handed the work out and its turn was over: only its workers
/// were cut off. Resume starts them again and their results wake it.
#[test]
fn workers_cut_off_while_their_lead_waited_resume_and_wake_it() {
    let dir = scratch();
    let (first, session) = digging(&dir, false);
    drop(first);

    let mut second = Harness::open(dir, None, Some(session), dig(false), lead_tools);
    assert_eq!(reopened(&mut second), Status::Interrupted);
    let said = notices(&second).join("\n");
    assert!(
        said.contains("Interrupted: dove closed while @W") && said.contains("Resume starts them again from where they stopped"),
        "{said}"
    );
    second.send(Command::Resume);
    second.until_status(Status::Done);
    assert_eq!((second.requests_of("W1").len(), second.requests_of("W2").len()), (1, 1));
    let lead = second.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let read = seen_text(&lead);
    assert!(read.contains("reason=\"resumed\"") && !read.contains("Go on with your turn"), "its own turn had ended: {read}");
    assert!(read.contains("W1 went on") && read.contains("W2 went on"), "{read}");
}

/// What the user stopped stays stopped: Stop, then closing the session on
/// purpose, is not an interruption, and nothing offers to resume it.
#[test]
fn a_session_the_user_stopped_reopens_idle_with_its_workers_stopped() {
    let dir = scratch();
    let (mut first, session) = digging(&dir, true);
    first.send(Command::Cancel);
    first.until_status(Status::Idle);
    drop(first);

    let mut second = Harness::open(dir, None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut second), Status::Idle);
    let listed = subagent_lists(&second).pop().unwrap();
    assert!(listed.iter().all(|s| s.status == Status::Idle), "stopped, not interrupted: {listed:#?}");
    assert!(!notices(&second).iter().any(|text| text.starts_with("Interrupted")), "{:#?}", notices(&second));
    second.send(Command::Resume);
    second.send(Command::Prompt { text: "anything left?".into(), attachments: Vec::new() });
    second.until_status(Status::Done);
    assert!(second.requests_of("W1").is_empty() && second.requests_of("W2").is_empty(), "Resume had nothing to bring back");
}

/// The user answers an interrupted session with a message of their own
/// instead: the lead is told what was cut off (and can revive it), and a
/// later restart doesn't offer it again.
#[test]
fn going_on_by_hand_lets_the_interrupted_agents_go() {
    let dir = scratch();
    let (first, session) = digging(&dir, true);
    drop(first);

    let mut second = Harness::open(dir.clone(), None, Some(session.clone()), dig(true), lead_tools);
    second.owns_dir = false;
    assert_eq!(reopened(&mut second), Status::Interrupted);
    second.send(Command::Prompt { text: "never mind, what did you find?".into(), attachments: Vec::new() });
    second.until_status(Status::Done);
    let lead = second.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    assert!(user_texts(&lead).iter().any(|u| u.contains("Interrupted agents")), "the lead can still revive them itself");
    let listed = subagent_lists(&second).pop().unwrap();
    assert!(listed.iter().all(|s| s.status == Status::Idle), "{listed:#?}");
    assert!(second.requests_of("W1").is_empty() && second.requests_of("W2").is_empty());
    drop(second);

    let mut third = Harness::open(dir, None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut third), Status::Idle);
}

/// Kill, or closing the chat's block, while workers run: stop and close
/// come back to back, and the session is gone before its workers get to
/// say how they ended. That is still a stop someone asked for: the chat
/// reopens idle, its workers stopped, with nothing to resume.
#[test]
fn a_session_ended_on_purpose_while_its_workers_run_reopens_idle_with_them_stopped() {
    for lead_waits in [true, false] {
        let dir = scratch();
        let (first, session) = digging(&dir, lead_waits);
        first.send(Command::Cancel);
        drop(first);

        let mut second = Harness::open(dir, None, Some(session), dig(lead_waits), lead_tools);
        assert_eq!(reopened(&mut second), Status::Idle, "lead_waits: {lead_waits}");
        let listed = subagent_lists(&second).pop().unwrap();
        assert!(listed.iter().all(|s| s.status == Status::Idle), "stopped, not interrupted: {listed:#?}");
        assert!(!notices(&second).iter().any(|text| text.starts_with("Interrupted")), "{:#?}", notices(&second));
    }
}

/// A chat saved by a dove from before Resume: its agents table has no
/// `parent` column, every agent that ended unfinished is `interrupted` (the
/// user's Stop wrote that too) or, where that dove crashed, `running`; and
/// its transcript has no record of where a turn started or ended. Here the
/// user had stopped the lead while it waited for its two workers. None of
/// it reads as cut off by dove closing, and Resume starts nothing.
#[test]
fn a_chat_an_older_dove_saved_offers_nothing_to_resume() {
    let dir = scratch();
    let session = {
        let sessions = SessionStore::open(&dir.join("agent")).unwrap();
        sessions
            .connection()
            .execute_batch(
                "CREATE TABLE flock_tasks (
                    session_id TEXT NOT NULL, number INTEGER NOT NULL, title TEXT NOT NULL, detail TEXT,
                    status TEXT NOT NULL, claimed_by TEXT, note TEXT, created_by TEXT NOT NULL,
                    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (session_id, number)
                );
                CREATE TABLE flock_agents (
                    session_id TEXT NOT NULL, name TEXT NOT NULL, agent TEXT NOT NULL, role TEXT, task TEXT NOT NULL,
                    status TEXT NOT NULL, activity TEXT, files TEXT NOT NULL DEFAULT '', updated_at INTEGER NOT NULL,
                    preamble TEXT, peers TEXT, PRIMARY KEY (session_id, name)
                );",
            )
            .unwrap();
        let id = sessions.create(&dir.join("project")).unwrap().id;
        let at = crate::agent_loop::now_ms();
        let reply = |content: Vec<Content>| {
            Message::Assistant(AssistantMessage {
                content,
                api: Api::AnthropicMessages,
                provider: "fake".into(),
                model: "m1".into(),
                usage: Usage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                response_id: None,
                timestamp: at,
            })
        };
        let result = |id: &str, tool: &str, words: &str, is_error: bool| {
            Message::ToolResult(dove_llm::ToolResultMessage {
                tool_call_id: id.into(),
                tool_name: tool.into(),
                content: vec![text(words)],
                is_error,
                timestamp: at,
            })
        };
        let call = |id: &str, name: &str, arguments: Json| Content::ToolCall {
            id: id.into(),
            name: name.into(),
            arguments,
            thought_signature: None,
        };
        let tasks = json!({ "context": "", "tasks": [{ "name": "W1", "task": "dig one" }, { "name": "W2", "task": "dig two" }] });
        let entries = [
            EntryBody::ModelChange { model: "fake/m1".into() },
            EntryBody::Message { message: Message::User(dove_llm::UserMessage { content: vec![text("go")], timestamp: at }) },
            EntryBody::Message { message: reply(vec![call("t1", "task", tasks)]) },
            EntryBody::Message { message: result("t1", "task", "Started @W1 and @W2.", false) },
            EntryBody::Message { message: reply(vec![call("i1", "inbox", json!({ "wait_seconds": 60 }))]) },
            // The user's Stop, as the call's result.
            EntryBody::Message { message: result("i1", "inbox", "Stopped.", true) },
        ];
        for entry in entries {
            sessions.append(&id, entry).unwrap();
        }
        sessions
            .connection()
            .execute(
                "INSERT INTO flock_agents (session_id, name, agent, task, status, updated_at) VALUES \
                 (?1, 'W1', 'worker', 'dig one', 'interrupted', ?2), (?1, 'W2', 'worker', 'dig two', 'running', ?2)",
                rusqlite::params![&*id, at],
            )
            .unwrap();
        Arc::<str>::from(&*id)
    };

    let mut second = Harness::open(dir.clone(), None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut second), Status::Idle);
    assert!(!notices(&second).iter().any(|text| text.starts_with("Interrupted")), "{:#?}", notices(&second));
    let listed = subagent_lists(&second).pop().expect("its workers are listed again");
    assert!(listed.len() == 2 && listed.iter().all(|s| s.status == Status::Idle), "stopped, not interrupted: {listed:#?}");
    second.send(Command::Resume);
    second.until_status(Status::Idle);
    assert!(second.requests().is_empty(), "Resume starts nothing");
    assert_eq!(saved_statuses(&dir), ["stopped", "stopped"]);
}

/// The agent folder of `dir` as it is at this moment, in a folder of its
/// own: what a crash right now leaves behind (nothing closes in order).
fn crash_image(dir: &std::path::Path) -> PathBuf {
    let image = scratch();
    for entry in std::fs::read_dir(dir.join("agent")).unwrap() {
        let entry = entry.unwrap();
        // (SQLite rebuilds the write-ahead log's index; `open/` holds this
        // process's lock on the session.)
        if entry.file_type().unwrap().is_file() && !entry.file_name().to_string_lossy().ends_with("-shm") {
            std::fs::copy(entry.path(), image.join("agent").join(entry.file_name())).unwrap();
        }
    }
    image
}

/// How the store of `dir` has each agent, by name.
fn saved_statuses(dir: &std::path::Path) -> Vec<String> {
    let db = rusqlite::Connection::open(dir.join("agent").join("dove.db")).unwrap();
    let mut statement = db.prepare("SELECT status FROM flock_agents ORDER BY name").unwrap();
    statement.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

/// A crash: the store keeps the agents as running and the lead's call
/// without a result. Opened again that reads as interrupted, and one Resume
/// takes all of it up.
#[test]
fn a_session_dove_crashed_on_reopens_interrupted_and_resumes() {
    let dir = scratch();
    let (first, session) = digging(&dir, true);
    let image = crash_image(&dir);
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(saved_statuses(&image), ["running", "running"], "as a crash leaves them");

    let mut second = Harness::open(image, None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut second), Status::Interrupted);
    let listed = subagent_lists(&second).pop().expect("its workers are listed again");
    assert!(listed.len() == 2 && listed.iter().all(|s| s.status == Status::Interrupted), "{listed:#?}");
    let said = notices(&second).join("\n");
    assert!(said.contains("(`inbox` never finished)"), "the lead's own call never got its result: {said}");
    assert!(second.requests().is_empty(), "nothing goes on before the user says so");

    second.send(Command::Resume);
    second.until_status(Status::Done);
    for name in ["W1", "W2"] {
        let requests = second.requests_of(name);
        assert_eq!(requests.len(), 1, "{name} was started once");
        // The call the crash cut has a result, so its transcript is whole.
        assert!(results(&requests[0]).iter().any(|(tool, _, failed)| tool == "inbox" && *failed), "{:#?}", results(&requests[0]));
    }
    let lead = second.requests().into_iter().find(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let (_, cut, failed) = results(&lead).into_iter().find(|(tool, _, _)| tool == "inbox").unwrap();
    assert!(failed && cut.contains("dove closed"), "{cut}");
    let last = second.requests().into_iter().rfind(|ctx| me(ctx).starts_with("Flock")).unwrap();
    let read = seen_text(&last);
    assert!(read.contains("W1 went on") && read.contains("W2 went on"), "{read}");
}

/// The chat is open in another dove (started beside this one, or `flock
/// --resume`), where its agents are running. Opened here too, nothing is
/// taken for interrupted and nothing can be resumed: Resume there would
/// run every agent twice. Once that dove is gone, it is.
#[test]
fn a_chat_another_dove_has_open_offers_nothing_to_resume() {
    let dir = scratch();
    let (first, session) = digging(&dir, true);
    let image = crash_image(&dir);
    drop(first);
    let _ = std::fs::remove_dir_all(&dir);
    // The dove that runs it is alive: it holds the session's lock.
    let lock = crate::session::owner::lock_path(&image.join("agent"), &session);
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let other = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    other.try_lock().expect("nobody else holds it");

    let mut second = Harness::open(image.clone(), None, Some(session.clone()), dig(true), lead_tools);
    second.owns_dir = false;
    assert_eq!(reopened(&mut second), Status::Idle);
    let said = notices(&second).join("\n");
    assert!(said.contains("open in another dove") && !said.contains("Interrupted"), "{said}");
    let listed = subagent_lists(&second).pop().unwrap();
    assert!(listed.iter().all(|s| s.status == Status::Working), "they run, there: {listed:#?}");
    second.send(Command::Resume);
    second.until_status(Status::Idle);
    assert!(second.requests().is_empty(), "Resume starts nothing here");
    drop(second);
    assert_eq!(saved_statuses(&image), ["running", "running"], "its agents are still that dove's");

    // That dove is gone (it quit, or crashed: the system drops its lock).
    drop(other);
    let mut third = Harness::open(image, None, Some(session), dig(true), lead_tools);
    assert_eq!(reopened(&mut third), Status::Interrupted);
}

/// A subagent spawned via `task` with `owns: ["src/auth/"]` must have its
/// `TaskSpec::owns` enforced at runtime by `ToolCx::check_owns`: writes/edits
/// outside `src/auth/` are blocked while writes inside `src/auth/` succeed.
#[test]
fn task_spec_owns_is_enforced_at_runtime_on_spawned_subagents() {
    let dir = scratch();
    std::fs::write(dir.join("agent/config.json"), json!({ "approvals": { "mode": "full" } }).to_string()).unwrap();
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    std::fs::write(project.join("src/billing.rs"), "pub fn untouched() {}\n").unwrap();

    let tools = || -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(TaskTool::new(&[], false)),
            Arc::new(crate::tools::write::WriteTool),
            Arc::new(crate::tools::edit::EditTool::default()),
        ]
    };
    let mut h = Harness::start(
        dir,
        None,
        |ctx| match me(ctx).as_str() {
            "AuthWorker" => match results(ctx).len() {
                0 => tool("write", json!({ "path": "src/billing.rs", "content": "hacked\n", "overwrite": true })),
                1 => tool("edit", json!({ "path": "src/billing.rs", "old": "untouched", "new": "hacked" })),
                2 => tool("write", json!({ "path": "src/auth/login.rs", "content": "pub fn login() {}\n" })),
                _ => {
                    let res = results(ctx);
                    let blocked = res.iter().filter(|(_, text, err)| *err && text.contains("Ownership boundary violation:")).count();
                    tool("yield", json!({ "result": format!("blocked={blocked}") }))
                }
            },
            _ if !ran(ctx, "task") => tool(
                "task",
                json!({
                    "context": "Scoped worker test",
                    "blocking": true,
                    "tasks": [{
                        "name": "AuthWorker",
                        "task": "Update auth login",
                        "owns": ["src/auth/"]
                    }]
                }),
            ),
            _ => say("done"),
        },
        tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    assert_eq!(std::fs::read_to_string(project.join("src/billing.rs")).unwrap(), "pub fn untouched() {}\n");
    assert_eq!(std::fs::read_to_string(project.join("src/auth/login.rs")).unwrap(), "pub fn login() {}\n");
    let worker_reqs = h.requests_of("AuthWorker");
    let last_worker = worker_reqs.last().expect("AuthWorker ran");
    let res = results(last_worker);
    assert!(res[0].2 && res[0].1.contains("Ownership boundary violation:"), "write to src/billing.rs must be blocked: {:?}", res[0]);
    assert!(res[1].2 && res[1].1.contains("Ownership boundary violation:"), "edit to src/billing.rs must be blocked: {:?}", res[1]);
    assert!(!res[2].2, "write to src/auth/login.rs must succeed: {:?}", res[2]);
}

/// A second `task` call whose `owns` overlaps an already-running non-isolated
/// background worker automatically promotes the overlapping new worker to
/// `isolated: true`, while disjoint workers remain non-isolated and a later
/// call after the first worker finishes is not isolated either.
#[test]
fn task_auto_isolates_when_overlapping_an_already_running_background_worker() {
    let dir = scratch();
    let gate = Arc::new(Gate::default());
    let worker_a_running = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_a_running_tool = worker_a_running.clone();
    let gate_for_tool = gate.clone();
    let gate_for_script = gate.clone();

    struct SignallingGateRead {
        gate: Arc<Gate>,
        entered: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Tool for SignallingGateRead {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "read".into(),
                description: "Read a file".into(),
                parameters: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
                strict: false,
            }
        }
        fn tier(&self, _args: &Json) -> ToolTier {
            ToolTier { tier: Tier::Read, override_reason: None }
        }
        fn run(&self, _args: Json, cx: &ToolCx) -> ToolOutput {
            self.entered.store(true, std::sync::atomic::Ordering::SeqCst);
            self.gate.wait(cx.abort);
            util::ok("contents")
        }
    }

    let tools = move || -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(TaskTool::new(&[], false)),
            Arc::new(SignallingGateRead { gate: gate_for_tool.clone(), entered: worker_a_running_tool.clone() }),
        ]
    };

    let mut h = Harness::start(
        dir,
        None,
        move |ctx| {
            let batches = results(ctx).iter().filter(|(tool, _, _)| tool == "task").count();
            match me(ctx).as_str() {
                "WorkerA" if !ran(ctx, "read") => tool("read", json!({ "path": "src/auth/mod.rs" })),
                "WorkerA" | "WorkerB" | "WorkerC" | "WorkerD" => tool("yield", json!({ "result": "ok" })),
                _ if batches == 0 => tool(
                    "task",
                    json!({
                        "context": "Phase 1",
                        "tasks": [{ "name": "WorkerA", "task": "hold auth", "owns": ["src/auth/"] }]
                    }),
                ),
                _ if batches == 1 => {
                    // Wait briefly until WorkerA has entered its gated tool call so it is actively running.
                    while !worker_a_running.load(std::sync::atomic::Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    tool(
                        "task",
                        json!({
                            "context": "Phase 2",
                            "tasks": [
                                { "name": "WorkerB", "task": "touch login", "owns": ["src/auth/login.rs"] },
                                { "name": "WorkerC", "task": "touch billing", "owns": ["src/billing/"] }
                            ]
                        }),
                    )
                }
                _ if batches == 2 && !ran(ctx, "wait_agents") => {
                    gate_for_script.open();
                    tool("wait_agents", json!({ "timeout_seconds": 30 }))
                }
                _ if batches == 2 => tool(
                    "task",
                    json!({
                        "context": "Phase 3 (after WorkerA finished)",
                        "blocking": true,
                        "tasks": [{ "name": "WorkerD", "task": "touch login again", "owns": ["src/auth/login.rs"] }]
                    }),
                ),
                _ => say("done"),
            }
        },
        tools,
    );
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "go".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    let final_list = subagent_lists(&h).pop().expect("subagent events published");
    let isolated_of = |name: &str| final_list.iter().find(|s| &*s.id == name).map(|s| s.isolated);
    assert_eq!(isolated_of("WorkerA"), Some(false), "WorkerA started alone: {final_list:#?}");
    assert_eq!(isolated_of("WorkerB"), Some(true), "WorkerB overlapped active WorkerA and must auto-isolate: {final_list:#?}");
    assert_eq!(isolated_of("WorkerC"), Some(false), "WorkerC was disjoint from WorkerA: {final_list:#?}");
    assert_eq!(isolated_of("WorkerD"), Some(false), "WorkerD ran after WorkerA finished: {final_list:#?}");
}
