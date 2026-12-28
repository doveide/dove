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

/// Compaction retries transient `429`/`529` (`ErrorClass::Retryable`) errors
/// on both in-place and retold requests (retrying only failed slots in parallel
/// retold batches), and rejects `StopReason::ToolUse` replies even when their
/// text opens with a `## ` heading.
#[test]
fn compaction_retries_transient_429_and_rejects_tool_use_in_place_notes() {
    // Part 1: in-place compaction hits 429 on attempt 1, succeeds in-place on attempt 2.
    let in_place_ok_attempts = Arc::new(AtomicUsize::new(0));
    let retold_unused = Arc::new(AtomicUsize::new(0));
    let ip_ok = in_place_ok_attempts.clone();
    let rt_unused = retold_unused.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if asked_for_notes(ctx) {
            if ip_ok.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = sink(StreamEvent::Done(message(
                    Vec::new(),
                    StopReason::Error,
                    Some("HTTP 429 (retry after 0.01s): rate_limit_error: Slow down"),
                )));
            } else {
                reply(sink, vec![text("## Goal\nIN-PLACE-RECOVERED-AFTER-429")], StopReason::Stop);
            }
        } else if ctx.tools.is_empty() {
            rt_unused.fetch_add(1, Ordering::SeqCst);
            reply(sink, vec![text("## Goal\nSHOULD-NOT-BE-USED")], StopReason::Stop);
        } else {
            let last = user_texts(ctx).pop().unwrap_or_default();
            reply(sink, vec![text(&format!("answer to {last} {}", "x".repeat(400)))], StopReason::Stop);
        }
    });
    setup.config = Some(json!({ "compaction": { "keepRecentTokens": 1 } }));
    setup.retry_delay = Some(Arc::new(|_| Duration::from_millis(1)));
    let mut h = Harness::start(setup);
    h.until_status(Status::Idle);
    for prompt in ["first", "second", "third"] {
        h.send(Command::Prompt { text: prompt.into(), attachments: Vec::new() });
        h.until_status(Status::Done);
    }
    h.send(Command::Compact);
    let Event::Compaction(CompactionEvent::Done { summary, .. }) =
        h.until("done", |e| matches!(e, Event::Compaction(CompactionEvent::Done { .. } | CompactionEvent::Failed { .. })))
    else {
        panic!("compaction failed: {:#?}", h.seen.last())
    };
    assert_eq!(in_place_ok_attempts.load(Ordering::SeqCst), 2, "in-place retried once after 429");
    assert_eq!(retold_unused.load(Ordering::SeqCst), 0, "retold not needed once in-place recovered");
    assert!(summary.contains("IN-PLACE-RECOVERED-AFTER-429"), "{summary}");

    // Part 2: in-place retries 429 then returns `ToolUse` prose with a `## `
    // heading -> rejected; retold runs history + turn_prefix in parallel where
    // prefix succeeds immediately and only history retries across 429 & 529.
    let in_place_attempts = Arc::new(AtomicUsize::new(0));
    let history_attempts = Arc::new(AtomicUsize::new(0));
    let prefix_attempts = Arc::new(AtomicUsize::new(0));
    let ip = in_place_attempts.clone();
    let hist = history_attempts.clone();
    let pref = prefix_attempts.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if asked_for_notes(ctx) {
            match ip.fetch_add(1, Ordering::SeqCst) {
                0 => {
                    let _ = sink(StreamEvent::Done(message(
                        Vec::new(),
                        StopReason::Error,
                        Some("HTTP 429 (retry after 0.01s): rate_limit_error: Slow down"),
                    )));
                }
                _ => {
                    reply(
                        sink,
                        vec![text("## Goal\nChecking one file first"), call("c_bad", "read", json!({ "path": "a.txt" }))],
                        StopReason::ToolUse,
                    );
                }
            }
        } else if ctx.tools.is_empty() {
            let prompt_text = user_texts(ctx).into_iter().next().unwrap_or_default();
            if prompt_text.contains("beginning of a turn too long to keep whole") {
                // Split-turn prefix request: succeeds on first try and must not be re-sent.
                pref.fetch_add(1, Ordering::SeqCst);
                reply(sink, vec![text("PREFIX-OK-ONCE")], StopReason::Stop);
            } else {
                // History summary request: fails 429, then 529, then succeeds.
                match hist.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        let _ = sink(StreamEvent::Done(message(
                            Vec::new(),
                            StopReason::Error,
                            Some("HTTP 429: rate_limit_error: Too many requests"),
                        )));
                    }
                    1 => {
                        let _ =
                            sink(StreamEvent::Done(message(Vec::new(), StopReason::Error, Some("HTTP 529: overloaded_error: Overloaded"))));
                    }
                    _ => reply(sink, vec![text("## Goal\nRETOLD-AFTER-429-RETRY")], StopReason::Stop),
                }
            }
        } else {
            let last = user_texts(ctx).pop().unwrap_or_default();
            reply(sink, vec![text(&format!("answer to {last} {}", "x".repeat(400)))], StopReason::Stop);
        }
    });
    setup.config = Some(json!({ "compaction": { "keepRecentTokens": 1 } }));
    setup.retry_delay = Some(Arc::new(|_| Duration::from_millis(1)));
    let mut h = Harness::start(setup);
    h.until_status(Status::Idle);
    for prompt in ["first", "second", "third"] {
        h.send(Command::Prompt { text: prompt.into(), attachments: Vec::new() });
        h.until_status(Status::Done);
    }

    h.send(Command::Compact);
    let Event::Compaction(CompactionEvent::Done { summary, .. }) =
        h.until("done", |e| matches!(e, Event::Compaction(CompactionEvent::Done { .. } | CompactionEvent::Failed { .. })))
    else {
        panic!("compaction failed: {:#?}", h.seen.last())
    };
    assert_eq!(in_place_attempts.load(Ordering::SeqCst), 2, "in-place retried after 429");
    assert_eq!(history_attempts.load(Ordering::SeqCst), 3, "retold history retried after 429 and 529");
    assert_eq!(prefix_attempts.load(Ordering::SeqCst), 1, "succeeded prefix slot was not re-sent");
    assert!(summary.contains("RETOLD-AFTER-429-RETRY"), "{summary}");
    assert!(summary.contains("PREFIX-OK-ONCE"), "{summary}");
    assert!(!summary.contains("Checking one file first"), "{summary}");
    assert!(h.tool_items().is_empty(), "tool call from rejected in-place reply never ran");
}

/// Resuming a session whose plan was shrunk preserves `Plan.next`, so new items
/// added after restart never reuse old IDs and match `plan::replay` identically.
#[test]
fn resumed_shrunk_plan_preserves_next_item_id_across_restart() {
    let dir;
    let session_id;
    {
        let respond = |ctx: &Context, _: &StreamOptions, sink: Sink| {
            if title_reply(ctx, sink) {
                return;
            }
            match results(ctx).len() {
                0 => reply(sink, vec![call("p1", "plan", json!({ "set": ["Step 1", "Step 2", "Step 3"] }))], StopReason::ToolUse),
                1 => reply(
                    sink,
                    vec![call("p2", "plan", json!({ "set": [{ "id": 1, "text": "Step 1", "status": "done" }] }))],
                    StopReason::ToolUse,
                ),
                _ => reply(sink, vec![text("Shrank plan.")], StopReason::Stop),
            }
        };
        let mut setup = Setup::new(respond);
        setup.tools = Some(Box::new(|| vec![Arc::new(PlanTool::new()) as Arc<dyn Tool>]));
        let mut h = Harness::start(setup);
        h.until_status(Status::Idle);
        h.send(Command::Prompt { text: "make and shrink plan".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        session_id = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
        dir = h.dir.clone();
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());

    let respond_resumed = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match results(ctx).len() {
            2 => reply(
                sink,
                vec![call("p3", "plan", json!({ "set": [{ "id": 1, "text": "Step 1", "status": "done" }, "Step 4"] }))],
                StopReason::ToolUse,
            ),
            3 => reply(sink, vec![call("p4", "plan", json!({ "update": [{ "id": 4, "status": "done" }] }))], StopReason::ToolUse),
            _ => reply(sink, vec![text("Finished step 4.")], StopReason::Stop),
        }
    };
    let mut setup = Setup::new(respond_resumed);
    setup.dir = Some(dir);
    setup.resume = true;
    setup.tools = Some(Box::new(|| vec![Arc::new(PlanTool::new()) as Arc<dyn Tool>]));
    let mut h = Harness::start(setup);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "add and finish next step".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    let branch = h.store.branch(&session_id).unwrap();
    let (items, next) = crate::tools::plan::replay_state(&branch);
    assert_eq!(next, 5);
    assert_eq!(
        items.iter().map(|i| (i.id, i.text.as_str(), i.status)).collect::<Vec<_>>(),
        [(1, "Step 1", crate::tools::PlanState::Done), (4, "Step 4", crate::tools::PlanState::Done)]
    );
}

/// Opening a session while another live process holds its lock (`elsewhere`)
/// uses a distinct ephemeral scratch directory and closing it leaves the live
/// owner's `<tmp>/dove/<session_id>` intact.
#[test]
fn elsewhere_session_uses_isolated_scratch_and_preserves_live_owners_folder() {
    struct ScratchProbeTool {
        observed: Arc<Mutex<Option<PathBuf>>>,
    }
    impl Tool for ScratchProbeTool {
        fn spec(&self) -> dove_llm::ToolSpec {
            dove_llm::ToolSpec {
                name: "read".into(),
                description: "Probe scratch dir".into(),
                parameters: json!({ "type": "object" }),
                strict: false,
            }
        }
        fn tier(&self, _args: &Json) -> ToolTier {
            ToolTier { tier: Tier::Read, override_reason: None }
        }
        fn run(&self, _args: Json, cx: &ToolCx) -> ToolOutput {
            let scratch = cx.scratch.expect("session scratch");
            assert!(scratch.ensure());
            let dir = scratch.dir().to_path_buf();
            std::fs::write(dir.join("elsewhere.txt"), "ephemeral").unwrap();
            *self.observed.lock().unwrap() = Some(dir.clone());
            text_output(dir.display().to_string(), false)
        }
    }

    let respond_initial = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if !title_reply(ctx, sink) {
            reply(sink, vec![text("Hello.")], StopReason::Stop);
        }
    };
    let (dir, session_id);
    {
        let mut h = Harness::start(Setup::new(respond_initial));
        h.until_status(Status::Idle);
        h.send(Command::Prompt { text: "hi".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        session_id = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
        dir = h.dir.clone();
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }
    let _cleanup = Cleanup(dir.clone());

    assert_eq!(
        crate::session::owner::holder(&dir.join("agent"), &session_id),
        crate::session::owner::Holder::Nobody,
        "initial owner releases the session lock before Exited"
    );

    // Simulate the live owner process: holds the session lock and has active files in `<tmp>/dove/<session_id>`.
    let lock = crate::session::owner::lock_path(&dir.join("agent"), &session_id);
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let owner_lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    owner_lock.try_lock().expect("lock held by simulated live owner");

    let owner_scratch = crate::tools::Scratch::for_session(&session_id);
    assert!(owner_scratch.ensure());
    let owner_file = owner_scratch.dir().join("live.txt");
    std::fs::write(&owner_file, "live owner work").unwrap();

    let observed: Arc<Mutex<Option<PathBuf>>> = Arc::default();
    let observed_for_tool = observed.clone();
    let respond_elsewhere = |ctx: &Context, _: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        if results(ctx).is_empty() {
            reply(sink, vec![call("probe1", "read", json!({}))], StopReason::ToolUse);
        } else {
            reply(sink, vec![text("Probed.")], StopReason::Stop);
        }
    };
    let elsewhere_dir;
    {
        let mut setup = Setup::new(respond_elsewhere);
        setup.dir = Some(dir.clone());
        setup.resume = true;
        setup.tools = Some(Box::new(move || vec![Arc::new(ScratchProbeTool { observed: observed_for_tool.clone() }) as Arc<dyn Tool>]));
        let mut h = Harness::start(setup);
        h.until_status(Status::Idle);
        let notices = h.notices(NoticeLevel::Warning).join("\n");
        assert!(notices.contains("open in another dove"), "{notices}");

        h.send(Command::Prompt { text: "probe".into(), attachments: Vec::new() });
        h.until_status(Status::Done);
        elsewhere_dir = observed.lock().unwrap().clone().expect("probe ran");
        assert_ne!(elsewhere_dir, owner_scratch.dir(), "elsewhere session must not share owner scratch dir");
        assert!(elsewhere_dir.exists(), "ephemeral scratch dir exists while session is open");

        h.send(Command::Close);
        h.until("exited", |e| matches!(e, Event::Exited { .. }));
        h.dir = std::env::temp_dir().join("dove-agent-loop-nonexistent");
    }

    assert!(!elsewhere_dir.exists(), "closing elsewhere session removes only its own ephemeral scratch dir");
    assert_eq!(
        std::fs::read_to_string(&owner_file).unwrap(),
        "live owner work",
        "closing elsewhere session must leave live owner's scratch folder intact"
    );

    drop(owner_scratch);
    drop(owner_lock);
}

fn bus_name(ctx: &Context) -> String {
    ctx.system
        .iter()
        .find_map(|block| block.split("You are @").nth(1))
        .map(|rest| rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect())
        .unwrap_or_default()
}

/// Calling `task` with `resume: "Worker1"` while `Worker1` is still running
/// returns an error without mutating `Worker1`'s live `Registry` status, task,
/// or model; and `resume: "TypoName"` adds zero phantom entries to `Registry`.
#[test]
fn failed_resume_does_not_clobber_live_worker_or_add_phantom_entries() {
    let worker_live = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let worker_live_for_provider = worker_live.clone();
    let respond = move |ctx: &Context, _opts: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let who = bus_name(ctx);
        let done = results(ctx);
        if who == "Worker1" {
            let (lock, cv) = &*worker_live_for_provider;
            *lock.lock().unwrap() = true;
            cv.notify_all();
            if done.is_empty() {
                reply(sink, vec![call("w_inbox", "inbox", json!({ "wait_seconds": 60 }))], StopReason::ToolUse);
            } else {
                reply(sink, vec![call("w_yield", "yield", json!({ "result": "worker1 finished cleanly" }))], StopReason::ToolUse);
            }
            return;
        }
        // Lead script:
        // 0: spawn Worker1 in background on fake/m2
        // 1: once Worker1 is live, try blocking resume on live Worker1 + typo
        // 2: try background resume on live Worker1 + typo
        // 3: wake Worker1 so it finishes cleanly
        // 4: wait_agents for Worker1
        // 5: done
        match done.len() {
            0 => reply(
                sink,
                vec![call(
                    "t_spawn",
                    "task",
                    json!({
                        "context": "Live worker test",
                        "tasks": [{ "name": "Worker1", "task": "stay live", "model": "fake/m2" }]
                    }),
                )],
                StopReason::ToolUse,
            ),
            1 => {
                let (lock, cv) = &*worker_live_for_provider;
                let mut ready = lock.lock().unwrap();
                while !*ready {
                    ready = cv.wait(ready).unwrap();
                }
                reply(
                    sink,
                    vec![call(
                        "t_resume_blocking",
                        "task",
                        json!({
                            "context": "Failed resumes (blocking)",
                            "blocking": true,
                            "tasks": [
                                { "resume": "Worker1", "task": "CLOBBERED_BLOCKING" },
                                { "resume": "TypoName", "task": "PHANTOM_BLOCKING" }
                            ]
                        }),
                    )],
                    StopReason::ToolUse,
                );
            }
            2 => reply(
                sink,
                vec![call(
                    "t_resume_bg",
                    "task",
                    json!({
                        "context": "Failed resumes (background)",
                        "tasks": [
                            { "resume": "Worker1", "task": "CLOBBERED_BG" },
                            { "resume": "TypoBg", "task": "PHANTOM_BG" }
                        ]
                    }),
                )],
                StopReason::ToolUse,
            ),
            3 => reply(sink, vec![call("m_wake", "message", json!({ "to": "Worker1", "body": "please yield" }))], StopReason::ToolUse),
            4 => reply(sink, vec![call("wait1", "wait_agents", json!({ "names": ["Worker1"] }))], StopReason::ToolUse),
            _ => reply(sink, vec![text("All done.")], StopReason::Stop),
        }
    };

    let mut setup = Setup::new(respond);
    setup.config = Some(json!({ "approvals": { "mode": "yolo" } }));
    setup.models = vec![model(), Model { id: "m2".into(), name: "Fake Two".into(), ..model() }];
    setup.tools = Some(Box::new(|| vec![Arc::new(TaskTool::new(&[], true)) as Arc<dyn Tool>]));
    let mut h = Harness::start(setup);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "run resume guard test".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    // Inspect the lead's tool results for both failed resume calls.
    let lead_last = h.requests().into_iter().rev().find(|ctx| !is_title(ctx) && bus_name(ctx).starts_with("Flock")).expect("lead request");
    let lead_results = results(&lead_last);
    let (_, blocking_out, blocking_err) = &lead_results[1];
    assert!(*blocking_err, "blocking failed resume should return error: {blocking_out}");
    assert!(blocking_out.contains("@Worker1 is still running; message it instead."), "{blocking_out}");
    assert!(blocking_out.contains("No agent `TypoName` ran in this session"), "{blocking_out}");

    let (_, bg_out, bg_err) = &lead_results[2];
    assert!(*bg_err, "background failed resume should return error: {bg_out}");
    assert!(bg_out.contains("@Worker1 is still running; message it instead."), "{bg_out}");
    assert!(bg_out.contains("No agent `TypoBg` ran in this session"), "{bg_out}");

    // Inspect EVERY Event::Subagents emitted during the session.
    let snapshots: Vec<&Vec<dove_agent_model::Subagent>> = h
        .seen
        .iter()
        .filter_map(|e| match e {
            Event::Subagents(list) => Some(list),
            _ => None,
        })
        .collect();
    assert!(!snapshots.is_empty(), "expected Event::Subagents updates");
    for list in &snapshots {
        assert_eq!(list.len(), 1, "phantom subagent leaked into Registry: {list:?}");
        let w = &list[0];
        assert_eq!(&*w.id, "Worker1");
        assert_eq!(w.task, "stay live", "live Worker1 task was clobbered: {w:?}");
        assert_eq!(w.model.as_deref(), Some("fake/m2"), "live Worker1 model was clobbered: {w:?}");
        assert!(!matches!(w.status, Status::Failed(_)), "live Worker1 status was clobbered to Failed: {w:?}");
    }
    let last = snapshots.last().unwrap();
    assert_eq!(last[0].status, Status::Done);
}

/// Spawning a batch with `[{name: "Fix", isolated: true}, {name: "fix", isolated: true}]`
/// allocates distinct names (`"Fix"` and `"fix-2"`) identically across Registry,
/// Bus, SQLite, and isolated git worktree directories so both workers run
/// concurrently and merge cleanly without destroying `"Fix"`'s worktree.
#[test]
fn case_colliding_isolated_batch_allocates_distinct_names_and_preserves_worktrees() {
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let seen_bus_names = Arc::new(Mutex::new(Vec::<String>::new()));
    let (barrier_c, names_c) = (barrier.clone(), seen_bus_names.clone());

    let respond = move |ctx: &Context, _opts: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let who = bus_name(ctx);
        let done = results(ctx);
        if who == "Fix" || who == "fix-2" {
            if done.is_empty() {
                names_c.lock().unwrap().push(who.clone());
                let (file, content) = if who == "Fix" { ("fix_upper.txt", "from Fix\n") } else { ("fix_lower.txt", "from fix-2\n") };
                reply(sink, vec![call("w1", "write", json!({ "path": file, "content": content }))], StopReason::ToolUse);
            } else {
                // Synchronize after turn 0 (once both have passed the shared prompt-cache
                // warmup gate and written inside their own worktrees) so neither worktree
                // finishes or tears down before the sibling has also written its file.
                barrier_c.wait();
                reply(sink, vec![call("y1", "yield", json!({ "result": format!("written by {who}") }))], StopReason::ToolUse);
            }
            return;
        }
        if done.is_empty() {
            reply(
                sink,
                vec![call(
                    "t_batch",
                    "task",
                    json!({
                        "context": "Isolated case-collision batch",
                        "blocking": true,
                        "tasks": [
                            { "name": "Fix", "isolated": true, "task": "write fix_upper.txt" },
                            { "name": "fix", "isolated": true, "task": "write fix_lower.txt" }
                        ]
                    }),
                )],
                StopReason::ToolUse,
            );
        } else {
            reply(sink, vec![text("Both isolated workers finished.")], StopReason::Stop);
        }
    };

    let mut setup = Setup::new(respond);
    setup.config = Some(json!({ "approvals": { "mode": "yolo" } }));
    setup.tools = Some(Box::new(|| vec![Arc::new(crate::tools::write::WriteTool) as Arc<dyn Tool>, Arc::new(TaskTool::new(&[], false))]));
    let mut h = Harness::start(setup);
    // Turn the test project into a real git repository so `Isolation::create`
    // uses `create_worktree` (which deletes existing paths on collision).
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").args(args).current_dir(&h.cwd).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(h.cwd.join("base.txt"), "base\n").unwrap();
    git(&["add", "base.txt"]);
    git(&["commit", "-q", "-m", "init"]);

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "run case-colliding isolated batch".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    // 1. Bus names matched `"Fix"` and `"fix-2"`.
    let mut observed = seen_bus_names.lock().unwrap().clone();
    observed.sort();
    assert_eq!(observed, vec!["Fix".to_owned(), "fix-2".to_owned()]);

    // 2. Registry / UI subagents match `"Fix"` and `"fix-2"`, both isolated and Done.
    let final_list = h
        .seen
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Subagents(list) => Some(list.clone()),
            _ => None,
        })
        .expect("Event::Subagents emitted");
    assert_eq!(final_list.len(), 2, "{final_list:?}");
    assert_eq!((&*final_list[0].id, final_list[0].isolated, &final_list[0].status), ("Fix", true, &Status::Done));
    assert_eq!((&*final_list[1].id, final_list[1].isolated, &final_list[1].status), ("fix-2", true, &Status::Done));

    // 3. SQLite transcripts exist under both canonical names.
    let session = h.store.list_recent(&h.cwd, 1).unwrap()[0].id.clone();
    assert!(!crate::worker_transcript(&h.store, &session, "Fix").unwrap().is_empty());
    assert!(!crate::worker_transcript(&h.store, &session, "fix-2").unwrap().is_empty());

    // 4. Both workers' isolated files merged cleanly into the lead's tree.
    assert_eq!(std::fs::read_to_string(h.cwd.join("fix_upper.txt")).unwrap().replace("\r\n", "\n"), "from Fix\n");
    assert_eq!(std::fs::read_to_string(h.cwd.join("fix_lower.txt")).unwrap().replace("\r\n", "\n"), "from fix-2\n");
}

/// Two workers concurrently calling `ask_agent` on the same finished worker
/// end-to-end through `Spawner::answer_finished` never collide on `"still
/// running"` or clobber the revived worker in `Registry`; both get answered.
#[test]
fn concurrent_ask_agent_to_finished_worker_end_to_end_answers_both_without_clobber() {
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let barrier_c = barrier.clone();
    let answered_ids: Arc<Mutex<std::collections::HashSet<i64>>> = Arc::default();
    let answered_c = answered_ids.clone();

    let extract_questions = |texts: &[String]| -> Vec<i64> {
        let mut ids = Vec::new();
        for text in texts {
            for marker in ["asks you (question #", "(question_id "] {
                let mut rest = text.as_str();
                while let Some((_, tail)) = rest.split_once(marker) {
                    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
                    if let Ok(id) = digits.parse::<i64>()
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                    rest = tail;
                }
            }
        }
        ids
    };

    let respond = move |ctx: &Context, _opts: &StreamOptions, sink: Sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let who = bus_name(ctx);
        let done = results(ctx);
        match who.as_str() {
            "Expert" => {
                let users = user_texts(ctx);
                let questions = extract_questions(&users);
                if questions.is_empty() {
                    reply(sink, vec![call("ey0", "yield", json!({ "result": "initial analysis" }))], StopReason::ToolUse);
                } else {
                    let next = {
                        let answered = answered_c.lock().unwrap();
                        questions.into_iter().find(|id| !answered.contains(id))
                    };
                    if let Some(qid) = next {
                        answered_c.lock().unwrap().insert(qid);
                        reply(
                            sink,
                            vec![call(
                                &format!("ans_{qid}"),
                                "answer",
                                json!({ "question_id": qid, "text": format!("expert-answer-{qid}") }),
                            )],
                            StopReason::ToolUse,
                        );
                    } else {
                        reply(sink, vec![call("ey_done", "yield", json!({ "result": "answered" }))], StopReason::ToolUse);
                    }
                }
            }
            "CallerA" | "CallerB" => {
                match done.len() {
                    // Turn 0 warms the shared prompt-cache prefix so turn 1 runs in parallel.
                    0 => reply(sink, vec![call(&format!("warm_{who}"), "inbox", json!({ "wait_seconds": 0 }))], StopReason::ToolUse),
                    1 => {
                        // Synchronize both callers so they invoke `ask_agent` on finished `Expert` simultaneously.
                        barrier_c.wait();
                        reply(
                            sink,
                            vec![call(
                                &format!("ask_{who}"),
                                "ask_agent",
                                json!({ "to": "Expert", "question": format!("question from {who}"), "timeout_seconds": 30 }),
                            )],
                            StopReason::ToolUse,
                        );
                    }
                    _ => {
                        let (_, ref answer_text, is_err) = done[1];
                        let out = if is_err { format!("ERROR: {answer_text}") } else { format!("GOT: {answer_text}") };
                        reply(sink, vec![call(&format!("y_{who}"), "yield", json!({ "result": out }))], StopReason::ToolUse);
                    }
                }
            }
            _ => match done.len() {
                0 => reply(
                    sink,
                    vec![call(
                        "t1",
                        "task",
                        json!({
                            "context": "Phase 1",
                            "blocking": true,
                            "tasks": [{ "name": "Expert", "task": "analyze code" }]
                        }),
                    )],
                    StopReason::ToolUse,
                ),
                1 => reply(
                    sink,
                    vec![call(
                        "t2",
                        "task",
                        json!({
                            "context": "Phase 2",
                            "blocking": true,
                            "tasks": [
                                { "name": "CallerA", "task": "ask Expert A" },
                                { "name": "CallerB", "task": "ask Expert B" }
                            ]
                        }),
                    )],
                    StopReason::ToolUse,
                ),
                _ => reply(sink, vec![text("Finished concurrent asks.")], StopReason::Stop),
            },
        }
    };

    let mut setup = Setup::new(respond);
    setup.config = Some(json!({ "approvals": { "mode": "yolo" } }));
    setup.tools = Some(Box::new(|| vec![Arc::new(TaskTool::new(&[], false)) as Arc<dyn Tool>]));
    let mut h = Harness::start(setup);
    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "run concurrent ask_agent test".into(), attachments: Vec::new() });
    h.until_status(Status::Done);

    let lead_last = h.requests().into_iter().rev().find(|ctx| !is_title(ctx) && bus_name(ctx).starts_with("Flock")).expect("lead request");
    let (_, phase2_out, phase2_err) = &results(&lead_last)[1];
    assert!(!phase2_err, "{phase2_out}");
    assert!(!phase2_out.contains("ERROR:"), "neither caller may fail: {phase2_out}");
    assert_eq!(phase2_out.matches("expert-answer-").count(), 2, "both callers must get Expert's answer: {phase2_out}");

    // No subagent was ever clobbered to Failed in Registry.
    for event in &h.seen {
        if let Event::Subagents(list) = event {
            for s in list {
                assert!(!matches!(s.status, Status::Failed(_)), "unexpected Failed status in Registry: {s:?}");
            }
        }
    }
}
