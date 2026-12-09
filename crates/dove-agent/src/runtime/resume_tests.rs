//! `Command::Resume` on sessions dove's closing cut off: what a revived
//! agent keeps of how it was started, and a Resume that can't start.

use core::prelude::v1::test;

use super::*;

/// A lead hands "write notes" to one worker with its own copy of the
/// project, a model and an output schema of its own, its change held for
/// review; the worker writes the notes and waits for mail. Back after dove
/// closed, it writes a second file and hands in.
fn isolated_then_cut(project: Arc<Mutex<Option<PathBuf>>>) -> impl Fn(&Context, &StreamOptions, Sink) + Send + Sync + 'static {
    move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let users = user_texts(ctx);
        let first = users.first().cloned().unwrap_or_default();
        if let Some(path) = first.split("write notes at ").nth(1) {
            let path = path.trim();
            let writes = results(ctx).iter().filter(|(tool, _, _)| tool == "write").count();
            let back = users.last().is_some_and(|user| user.starts_with("dove closed while you were working"));
            let step = match (back, writes) {
                (false, 0) => call("w1", "write", json!({ "path": path, "content": "isolated notes\n" })),
                (false, _) => call("i1", "inbox", json!({ "wait_seconds": 60 })),
                (true, 1) => call("w2", "write", json!({ "path": path.replace("notes.txt", "more.txt"), "content": "more notes\n" })),
                (true, _) => call("y1", "yield", json!({ "result": { "summary": "both written" } })),
            };
            reply(sink, vec![step], StopReason::ToolUse);
            return;
        }
        if results(ctx).is_empty() {
            let path = project.lock().unwrap().clone().unwrap().join("notes.txt");
            let task = json!({
                "task": format!("write notes at {}", path.display()),
                "isolated": true,
                "merge": "review",
                "model": "fake/m2",
                "outputSchema": { "type": "object", "properties": { "summary": { "type": "string" } }, "required": ["summary"] },
            });
            reply(sink, vec![call("t1", "task", json!({ "context": "Notes", "tasks": [task] }))], StopReason::ToolUse);
        } else {
            reply(sink, vec![text("Waiting.")], StopReason::Stop);
        }
    }
}

fn isolated_setup(project: &Arc<Mutex<Option<PathBuf>>>) -> Setup {
    let mut setup = Setup::new(isolated_then_cut(project.clone()));
    setup.config = Some(json!({ "approvals": { "mode": "yolo" } }));
    setup.models = vec![model(), Model { id: "m2".into(), name: "Fake Two".into(), ..model() }];
    setup.tools = Some(Box::new(|| vec![Arc::new(crate::tools::write::WriteTool) as Arc<dyn Tool>, Arc::new(TaskTool::new(&[], false))]));
    setup
}

/// The requests of the worker (its assignment names the notes), each with
/// the model it went to.
fn worker_requests(h: &Harness) -> Vec<(Context, String)> {
    let models = h.provider.models.lock().unwrap().clone();
    h.requests()
        .into_iter()
        .zip(models)
        .filter(|(ctx, _)| user_texts(ctx).first().is_some_and(|first| first.contains("write notes at ")))
        .collect()
}

/// Worker1's usage and earlier run time as the latest list has them.
fn worker_usage(seen: &[Event]) -> Option<(dove_agent_model::Usage, Option<u64>)> {
    seen.iter().rev().find_map(|e| match e {
        Event::Subagents(list) => list.iter().find(|s| s.name == "Worker1").map(|s| (s.usage.clone(), s.ran_ms)),
        _ => None,
    })
}

/// dove closes on a worker that has edits in its own copy of the project.
/// One Resume brings it back in that copy, on the model and with the output
/// schema its lead gave it, and its change still waits for the user's
/// review: nothing of it reaches the lead's tree on the way. What it and
/// the run had spent, and how long it had run, are kept.
#[test]
fn a_resumed_worker_goes_on_in_its_own_copy_as_it_was_started() {
    let project: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let (dir, cwd, session, worker_cost, run_cost);
    {
        let mut h = Harness::start(isolated_setup(&project));
        *project.lock().unwrap() = Some(h.cwd.clone());
        std::fs::write(h.cwd.join("existing.txt"), "kept\n").unwrap();
        h.until_status(Status::Idle);
        h.send(Command::Prompt { text: "write the notes".into(), attachments: Vec::new() });
        h.until(
            "the worker waits",
            |e| matches!(e, Event::Subagents(list) if list.iter().any(|s| s.activity.as_deref().is_some_and(|a| a.starts_with("inbox")))),
        );
        // Its call is saved right after it shows; then the wait starts.
        std::thread::sleep(Duration::from_millis(300));
        assert!(worker_requests(&h).iter().all(|(_, model)| model == "m2"), "on the model its lead picked");
        session = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
        (dir, cwd) = (h.dir.clone(), h.cwd.clone());
        worker_cost = worker_usage(&h.seen).and_then(|(usage, _)| usage.cost_usd).filter(|cost| *cost > 0.).expect("the worker spent");
        run_cost = h.store.last_flow_run(&session).unwrap().expect("the run is saved").cost_usd;
        // dove goes away mid-run; its profile stays.
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());
    let copy = dir.join("agent").join("worktrees").join(&*session).join("Worker1");
    assert_eq!(std::fs::read_to_string(copy.join("notes.txt")).unwrap(), "isolated notes\n", "its copy stays, with its edits");
    assert!(!cwd.join("notes.txt").exists());

    let mut setup = isolated_setup(&project);
    setup.dir = Some(dir.clone());
    setup.resume = true;
    let mut h = Harness::start(setup);
    h.until_status(Status::Interrupted);
    // Listed again with what it spent and how long it ran before.
    let (usage, ran_ms) = worker_usage(&h.seen).expect("the worker is listed again");
    // (At least what was seen of it before: its last reply's usage may land
    // after the wait showed.)
    assert!(usage.cost_usd.is_some_and(|cost| cost >= worker_cost - 1e-9), "{usage:?}, spent {worker_cost} before");
    assert!(ran_ms.is_some(), "how long it ran");
    h.send(Command::Resume);
    h.until_status(Status::Done);
    // The run goes on from what it had spent, not from $0.
    let spent = h.seen.iter().filter_map(|e| match e {
        Event::Flow(FlowEvent::Spend { total_usd, .. }) => Some(*total_usd),
        _ => None,
    });
    assert!(
        run_cost > 0. && spent.clone().next().is_some_and(|first| first >= run_cost - 1e-9),
        "{run_cost} before: {:?}",
        spent.collect::<Vec<_>>()
    );

    let worker = worker_requests(&h);
    assert_eq!(worker.len(), 2, "its second write, then its result: {:#?}", h.notices(NoticeLevel::Warning));
    assert!(worker.iter().all(|(_, model)| model == "m2"), "still on the model its lead picked");
    let hand_in = worker[0].0.tools.iter().find(|tool| tool.name == "yield").expect("it can hand in");
    assert!(hand_in.parameters.to_string().contains("summary"), "with the schema its lead gave it: {}", hand_in.parameters);
    // Both edits are in its copy, held for review, and none in the lead's tree.
    assert_eq!(std::fs::read_to_string(copy.join("notes.txt")).unwrap(), "isolated notes\n", "what it wrote before is still there");
    assert_eq!(std::fs::read_to_string(copy.join("more.txt")).unwrap(), "more notes\n");
    assert!(!cwd.join("notes.txt").exists() && !cwd.join("more.txt").exists(), "nothing merged on its own");
    let held: Vec<bool> = h
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::WorkerTool { agent, held, .. } if &**agent == "Worker1" => Some(*held),
            _ => None,
        })
        .collect();
    assert!(!held.is_empty() && held.iter().all(|held| *held), "{held:?}");
    let waiting = crate::subagent::isolation::held_merges(&dir.join("agent"), &session);
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(
        (waiting[0].worker.as_str(), waiting[0].files.as_slice()),
        ("Worker1", ["more.txt".to_owned(), "notes.txt".to_owned()].as_slice())
    );
}

/// Resume with no model to run on: the chat says why, and the session is
/// interrupted still (said again, so whoever asked offers Resume again).
#[test]
fn a_resume_that_cannot_start_leaves_the_session_interrupted() {
    let respond = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if !title_reply(ctx, sink) {
            reply(sink, vec![text("Hello.")], StopReason::Stop);
        }
    };
    let dir;
    {
        let mut h = Harness::start(Setup::new(respond));
        h.send(Command::Prompt { text: "hi".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        h.until_title();
        // dove closed while a step's tools ran.
        let id = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
        let started = EntryBody::Custom { custom_type: crate::session::context::TURN_START.into(), data: json!(null) };
        h.store.append(&id, started).unwrap();
        let asked = Message::User(dove_llm::UserMessage { content: vec![text("go on")], timestamp: 5 });
        h.store.append(&id, EntryBody::Message { message: asked }).unwrap();
        let cut_off = message(vec![call("b1", "bash", json!({ "command": "sleep 100" }))], StopReason::ToolUse, None);
        h.store.append(&id, EntryBody::Message { message: Message::Assistant(cut_off) }).unwrap();
        dir = h.dir.clone();
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());
    // Reopened signed out: no model.
    let mut setup = Setup::new(respond);
    setup.dir = Some(dir);
    setup.resume = true;
    setup.models = Vec::new();
    let mut h = Harness::start(setup);
    h.until_status(Status::Interrupted);
    h.send(Command::Resume);
    h.until(
        "why it can't",
        |e| matches!(e, Event::ItemAdded(Item::Notice { level: NoticeLevel::Error, text, .. }) if text.contains("No model is available")),
    );
    h.until_status(Status::Interrupted);
    assert!(h.requests().is_empty(), "nothing ran");
}

/// A task started on Always allow, reopened, goes on with it: the session
/// kept its mode, says so at start, and runs a command unasked though the
/// config asks first. A switch after that is kept too.
#[test]
fn a_reopened_session_runs_on_the_mode_it_ran_on() {
    let respond = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match ctx.messages.last() {
            Some(Message::User(_)) => {
                let id = format!("b{}", results(ctx).len());
                reply(sink, vec![call(&id, "bash", json!({ "command": "ls" }))], StopReason::ToolUse);
            }
            _ => reply(sink, vec![text("Done.")], StopReason::Stop),
        }
    };
    let runs = Arc::new(AtomicUsize::new(0));
    let setup = |dir: Option<PathBuf>| {
        let mut setup = Setup::new(respond);
        setup.config = Some(json!({ "approvals": { "mode": "write" } }));
        let tool_runs = runs.clone();
        setup.tools = Some(Box::new(move || vec![Arc::new(RunTool { runs: tool_runs.clone() }) as Arc<dyn Tool>]));
        setup.resume = dir.is_some();
        setup.dir = dir;
        setup
    };
    let asked = |h: &Harness| h.seen.iter().filter(|e| matches!(e, Event::ApprovalRequested(_))).count();
    let dir;
    {
        let mut h = Harness::start(setup(None));
        h.until_status(Status::Idle);
        // The task's mode is set before its first message saves the session.
        h.send(Command::SetApprovalMode { mode: Some("yolo".into()) });
        h.send(Command::Prompt { text: "list".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        assert_eq!((runs.load(Ordering::SeqCst), asked(&h)), (1, 0), "Always allow runs it unasked");
        dir = h.dir.clone();
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());

    let mut h = Harness::start(setup(Some(dir)));
    h.until("the kept mode", |e| matches!(e, Event::ApprovalMode(Some(mode)) if &**mode == "yolo"));
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "again".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    assert_eq!((runs.load(Ordering::SeqCst), asked(&h)), (2, 0), "still Always allow, though the config asks");

    h.send(Command::SetApprovalMode { mode: Some("write".into()) });
    h.send(Command::Prompt { text: "once more".into(), attachments: Vec::new() });
    h.until("the command's request", |e| matches!(e, Event::ApprovalRequested(_)));
    let session = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
    assert_eq!(h.store.approval_mode(&session).unwrap().as_deref(), Some("write"), "the switch is kept");
}

/// dove closes while the lead waits on its agents through `tool`: the
/// reopened chat names the step it ran (`wait_agents`), not the gateway,
/// and the call's closing result keeps the name it was called by.
#[test]
fn a_cut_off_call_through_tool_is_named_by_the_tool_it_ran() {
    let respond = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if !title_reply(ctx, sink) {
            reply(sink, vec![text("Hello.")], StopReason::Stop);
        }
    };
    let (dir, id);
    {
        let mut h = Harness::start(Setup::new(respond));
        h.send(Command::Prompt { text: "hi".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        id = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
        let started = EntryBody::Custom { custom_type: crate::session::context::TURN_START.into(), data: json!(null) };
        h.store.append(&id, started).unwrap();
        let asked = Message::User(dove_llm::UserMessage { content: vec![text("go on")], timestamp: 5 });
        h.store.append(&id, EntryBody::Message { message: asked }).unwrap();
        let waiting = call("w1", "tool", json!({ "name": "wait_agents", "args": {} }));
        h.store.append(&id, EntryBody::Message { message: Message::Assistant(message(vec![waiting], StopReason::ToolUse, None)) }).unwrap();
        dir = h.dir.clone();
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());
    let mut setup = Setup::new(respond);
    setup.dir = Some(dir);
    setup.resume = true;
    let mut h = Harness::start(setup);
    h.until_status(Status::Interrupted);
    let said = h.notices(NoticeLevel::Warning).join("\n");
    assert!(said.contains("(`wait_agents` never finished)"), "{said}");
    let last = h.store.branch(&id).unwrap().pop().unwrap();
    assert!(
        matches!(&last.body, EntryBody::Message { message: Message::ToolResult(result) } if result.tool_call_id == "w1" && result.tool_name == "tool"),
        "{last:?}"
    );
}
