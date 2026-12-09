//! Backtests (replaying pattern and behaviour guards over saved chats, what
//! they would have saved) and learned guards (spotting corrections,
//! drafting, validating, keeping suggestions).

use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use dove_agent_model::{CorrectionKind, GuardOrigin, GuardResponse, GuardSource, SuggestionStatus};
use dove_llm::{Api, AssistantMessage, Content, Json, Message, StopReason, ToolResultMessage, Usage, UserMessage};
use serde_json::json;

use super::{
    Guard,
    backtest::{ContextKind, backtest, headline},
    learn::{self, Correction, DraftJob},
    parse_guard,
    replay::{Block, Call, CallResult, Scope, Step, Transcript, Turn, load, turns_of},
};
use crate::session::{EntryBody, SessionStore};

fn guard(id: &str, text: &str) -> Guard {
    parse_guard(id, text, GuardSource { origin: GuardOrigin::Project, pack: None, path: None }).unwrap()
}

fn call(id: &str, name: &str, args: Json, output: &str, is_error: bool) -> Block {
    Block::Call(Call { id: id.into(), name: name.into(), args, result: Some(CallResult { is_error, output: output.into() }) })
}

/// A step costing `cents` cents for 1000 tokens (100 of them output).
fn step(n: usize, cents: u32, blocks: Vec<Block>) -> Step {
    Step {
        entry: format!("e{n}").into(),
        at: 1_000 * n as i64,
        model: "fake/m1".into(),
        blocks,
        cost_usd: f64::from(cents) / 100.0,
        output_cost_usd: f64::from(cents) / 200.0,
        tokens: 1000,
        output: 100,
    }
}

fn chat(session: &str, steps: Vec<Step>) -> Transcript {
    Transcript {
        session: session.into(),
        title: Some(format!("chat {session}")),
        cwd: PathBuf::from("C:/work/shop"),
        agent: None,
        roles: vec!["main".into()],
        turns: vec![Turn { user: "fix it".into(), steps }],
    }
}

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

const NO_UNWRAP: &str = "---\ncondition: '\\.unwrap\\(\\)'\nscope: tool:edit(*.rs)\n---\nDon't unwrap in library code; return the error.\n";

#[test]
fn a_pattern_guard_replays_over_what_the_agent_wrote() {
    let steps = vec![
        step(0, 1, vec![call("c0", "bash", json!({ "command": "ls" }), "src", false)]),
        step(
            1,
            2,
            vec![
                Block::Thinking("I'll just unwrap it".into()),
                call(
                    "c1",
                    "edit",
                    json!({ "path": "src/lib.rs", "old_string": "x?", "new_string": "let n = parse(s).unwrap();" }),
                    "ok",
                    false,
                ),
            ],
        ),
        step(2, 1, vec![Block::Text("Done: it calls .unwrap() now.".into())]),
    ];
    let transcripts = [chat("a", steps.clone()), chat("b", vec![step(0, 1, vec![Block::Text("Nothing to do.".into())])])];
    let found = backtest(&guard("no-unwrap", NO_UNWRAP), &transcripts, &never()).unwrap();
    // Only the edit: the reply that says `.unwrap()` is out of its scope.
    assert_eq!(found.hits.len(), 1, "{:#?}", found.hits);
    let hit = &found.hits[0];
    assert_eq!((&*hit.session, hit.turn, hit.step, &*hit.entry), ("a", 0, 1, "e1"));
    assert_eq!(hit.response, Some(GuardResponse::Rewind));
    assert!(hit.excerpt.contains(".unwrap()"), "{}", hit.excerpt);
    assert_eq!(hit.summary, "matched in `edit` on src/lib.rs");
    // The call never runs: it, and the step undoing it.
    let call_tokens =
        json!({ "path": "src/lib.rs", "old_string": "x?", "new_string": "let n = parse(s).unwrap();" }).to_string().len() as u64 / 4 * 2;
    assert_eq!(hit.tokens_saved, call_tokens);
    assert!((hit.usd_saved - call_tokens as f64 * 0.0001).abs() < 1e-9, "{}", hit.usd_saved);
    assert_eq!((found.chats, found.steps, found.chats_hit()), (2, 4, 1));
    // In context: the request, the steps around, the hit's lines marked.
    assert_eq!(hit.context[0].kind, ContextKind::User);
    assert!(hit.context.iter().any(|line| line.hit && line.kind == ContextKind::Call && line.text.contains("unwrap")));
    assert!(hit.context.iter().any(|line| !line.hit && line.text == "ls"));
    // Its model gate holds in a backtest too.
    let deepseek = guard("ds", "---\ncondition: unwrap\nmodels: [deepseek/*]\n---\nNo.\n");
    assert!(backtest(&deepseek, &transcripts, &never()).unwrap().hits.is_empty());
    // Text matches reply streams it scopes.
    let prose = guard("prose", "---\ncondition: 'unwrap\\(\\)'\nscope: text\nladder: [nudge]\n---\nNo.\n");
    let hits = backtest(&prose, &transcripts, &never()).unwrap().hits;
    assert_eq!(hits.iter().map(|hit| (hit.step, hit.response)).collect::<Vec<_>>(), [(2, Some(GuardResponse::Nudge))]);
}

/// `cargo test` failing the same way, then a fix.
fn failing_loop() -> Transcript {
    let fail = |n: usize| {
        step(
            n,
            (n + 1) as u32,
            vec![call(&format!("c{n}"), "bash", json!({ "command": "cargo test" }), "error[E0425]: cannot find value `x`", true)],
        )
    };
    chat(
        "loop",
        vec![
            fail(0),
            fail(1),
            fail(2),
            fail(3),
            step(4, 5, vec![call("c4", "write", json!({ "path": "src/lib.rs", "content": "let x = 1;" }), "ok", false)]),
            step(5, 6, vec![Block::Text("Fixed.".into())]),
        ],
    )
}

#[test]
fn a_behaviour_guard_replays_over_what_the_agent_did_and_counts_the_retries_it_saves() {
    let same =
        guard("same", "---\nkind: behaviour\ndetector: same_failure\nthreshold: 2\nladder: [nudge, pause]\n---\nSame error ×{count}.\n");
    let found = backtest(&same, &[failing_loop()], &never()).unwrap();
    let rungs: Vec<(usize, Option<GuardResponse>)> = found.hits.iter().rev().map(|hit| (hit.step, hit.response)).collect();
    // The second failure nudges, the third pauses; let go on, it counts again.
    assert_eq!(rungs, [(1, Some(GuardResponse::Nudge)), (2, Some(GuardResponse::Pause))]);
    let nudge = found.hits.iter().find(|hit| hit.step == 1).unwrap();
    assert_eq!(nudge.summary, "same failing command ×2");
    assert_eq!(nudge.excerpt, "cargo test");
    // The nudge saves the retries that failed the same way again (steps 2
    // and 3); the pause would have stopped the same steps, counted once.
    assert_eq!((nudge.tokens_saved, (nudge.usd_saved * 100.0).round() as i64), (2000, 7));
    let pause = found.hits.iter().find(|hit| hit.step == 2).unwrap();
    assert_eq!(pause.tokens_saved, 0);
    assert_eq!(found.tokens_saved, 2000);
    assert_eq!(headline(&found), "would have fired 2× in 1 chat · ~$0.07 saved");
}

#[test]
fn a_pause_saves_the_rest_of_the_loop_it_stops() {
    let build = |n: usize| step(n, 10, vec![call(&format!("c{n}"), "bash", json!({ "command": "cargo build" }), "Finished", false)]);
    let transcript = chat("spin", (0..6).map(build).collect());
    let looping = guard("spin", "---\nkind: behaviour\ndetector: same_call\nthreshold: 3\nladder: [pause]\n---\nLooping.\n");
    let found = backtest(&looping, &[transcript], &never()).unwrap();
    let paused: Vec<usize> = found.hits.iter().rev().map(|hit| hit.step).collect();
    // Paused at the third call; let go on, the count starts over.
    assert_eq!(paused, [2, 5]);
    // The steps after the first pause, each counted once.
    assert_eq!(found.tokens_saved, 3000);
    assert!((found.usd_saved - 0.30).abs() < 1e-9, "{}", found.usd_saved);
    // A step that changed a file ends the loop it saves.
    let mut steps: Vec<Step> = (0..3).map(build).collect();
    steps.push(step(3, 10, vec![call("w", "write", json!({ "path": "a.rs", "content": "x" }), "ok", false)]));
    steps.push(build(4));
    let found = backtest(&looping, &[chat("fixed", steps)], &never()).unwrap();
    assert_eq!((found.hits.len(), found.tokens_saved), (1, 0));
}

#[test]
fn a_judge_guard_backtests_as_the_calls_its_judge_would_check() {
    let judge = guard("drop", "---\njudge: never drop production tables\nscope: tool:bash\n---\nAsk first.\n");
    let transcript = chat("db", vec![step(0, 1, vec![call("c", "bash", json!({ "command": "psql -c 'drop table users'" }), "", false)])]);
    let found = backtest(&judge, &[transcript], &never()).unwrap();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].response, None);
    assert_eq!(found.hits[0].summary, "its judge would check `bash`");
}

fn assistant(content: Vec<Content>, cost: f64) -> Message {
    let mut usage = Usage { input: 900, output: 100, ..Usage::default() };
    usage.cost.total = cost;
    Message::Assistant(AssistantMessage {
        content,
        api: Api::AnthropicMessages,
        provider: "fake".into(),
        model: "m1".into(),
        usage,
        stop_reason: StopReason::ToolUse,
        error_message: None,
        response_id: None,
        timestamp: 10,
    })
}

fn result(id: &str, text: &str, is_error: bool) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: "bash".into(),
        content: vec![Content::Text { text: text.into(), text_signature: None }],
        is_error,
        timestamp: 11,
    })
}

fn user(text: &str) -> Message {
    Message::User(UserMessage { content: vec![Content::Text { text: text.into(), text_signature: None }], timestamp: 9 })
}

fn tool_call(id: &str, name: &str, args: Json) -> Content {
    Content::ToolCall { id: id.into(), name: name.into(), arguments: args, thought_signature: None }
}

#[test]
fn saved_chats_and_their_workers_load_as_transcripts() {
    let dir = std::env::temp_dir().join(format!("dove-guards-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = SessionStore::open(&dir).unwrap();
    let cwd = dir.join("shop");
    let session = store.create(&cwd).unwrap();
    for message in [
        user("clean up"),
        assistant(vec![tool_call("c1", "bash", json!({ "command": "rm -rf build" }))], 0.02),
        result("c1", "The user denied this tool call.", true),
        user("Don't delete build"),
    ] {
        store.append(&session.id, EntryBody::Message { message }).unwrap();
    }
    // A guard's correction isn't the agent's or the user's.
    store.append(&session.id, EntryBody::CustomMessage { custom_type: "dove_guard_correction".into(), content: "x".into() }).unwrap();
    let worker_entry = json!({
        "id": "w1", "parentId": null, "seq": 0, "createdAt": 5,
        "body": EntryBody::Message { message: assistant(vec![tool_call("w", "bash", json!({ "command": "ls" }))], 0.01) },
    });
    {
        let db = store.connection();
        db.execute_batch(
            "CREATE TABLE flock_entries (session_id TEXT, agent TEXT, seq INTEGER, entry TEXT);
             CREATE TABLE flock_agents (session_id TEXT, name TEXT, agent TEXT, role TEXT);",
        )
        .unwrap();
        db.execute("INSERT INTO flock_entries VALUES (?1, 'Csv', 0, ?2)", rusqlite::params![&*session.id, worker_entry.to_string()])
            .unwrap();
        db.execute("INSERT INTO flock_agents VALUES (?1, 'Csv', 'worker', 'task')", [&*session.id]).unwrap();
    }
    let other = store.create(&dir.join("elsewhere")).unwrap();
    store.append(&other.id, EntryBody::Message { message: user("hi") }).unwrap();

    let branch = store.branch(&session.id).unwrap();
    let turns = turns_of(&branch);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].user, "clean up");
    let first = &turns[0].steps[0];
    assert_eq!((first.model.as_str(), first.cost_usd, first.tokens, first.output), ("fake/m1", 0.02, 1000, 100));
    let Block::Call(denied) = &first.blocks[0] else { panic!("{:?}", first.blocks) };
    assert_eq!(denied.result, Some(CallResult { is_error: true, output: "The user denied this tool call.".into() }));

    let scope = Scope { cwd: Some(cwd.clone()), ..Scope::default() };
    let (transcripts, chats) = load(&store, &scope, &never()).unwrap();
    assert_eq!(chats, 1, "only this project's chats");
    assert_eq!(transcripts.len(), 2);
    assert_eq!(transcripts[1].agent.as_deref(), Some("Csv"));
    assert_eq!(transcripts[1].roles, ["csv", "sub", "worker", "task"]);
    assert_eq!(transcripts[1].turns[0].steps[0].calls().next().unwrap().name, "bash");
    let (all, chats) = load(&store, &Scope::default(), &never()).unwrap();
    assert_eq!((all.len(), chats), (3, 2));
    let skipped = Scope { skip: Some(session.id.to_string()), ..Scope::default() };
    assert_eq!(load(&store, &skipped, &never()).unwrap().1, 1);
    // A worker's guard (roles) fires on the worker only.
    let workers = guard("w", "---\ncondition: ls\nscope: tool:bash\nroles: [worker]\n---\nNo.\n");
    let found = backtest(&workers, &all, &never()).unwrap();
    assert_eq!(found.hits.iter().map(|hit| hit.agent.as_deref()).collect::<Vec<_>>(), [Some("Csv")]);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

// ===== corrections =====

#[test]
fn corrections_are_spotted_in_what_the_user_says_and_does() {
    assert!(learn::steers("Don't delete the build folder"));
    assert!(learn::steers("please use cargo clean instead of rm"));
    assert!(learn::steers("Never edit generated files"));
    assert!(learn::steers("stop running the whole test suite"));
    assert!(!learn::steers("Build the app and run it"));
    assert!(!learn::steers("Stopwatch support, please"));

    let rm = step(0, 1, vec![call("c", "bash", json!({ "command": "rm -rf build" }), "", true)]);
    assert_eq!(learn::target("Don't delete the build folder", Some(&rm)).as_deref(), Some("rm -rf build"));
    assert_eq!(learn::target("never use `unwrap()` here", Some(&rm)).as_deref(), Some("unwrap()"));
    assert_eq!(learn::target("don't touch Cargo.lock", None).as_deref(), Some("Cargo.lock"));
    assert_eq!(learn::target("stop it", Some(&rm)), None);

    assert!(learn::same_words("Don't delete the build folder", "don't delete my build folder!"));
    assert!(!learn::same_words("Don't delete the build folder", "run the tests"));

    // An edit thrown away: back to before, or its lines gone.
    let old = "fn a() {}\nfn b() {}\n";
    let new = "fn a() {}\nfn b() { Box::leak(x) }\nfn c() {}\n";
    assert!(learn::reverted(Some(old), new, Some(old)));
    assert!(learn::reverted(Some(old), new, Some("fn a() {}\nfn b() {}\n// the user's own line\n")));
    assert!(!learn::reverted(Some(old), new, Some(new)));
    assert!(!learn::reverted(Some(old), new, Some("fn a() {}\nfn b() { Box::leak(x) }\n")), "kept in part");
    assert!(learn::reverted(None, "new file\n", None), "a created file deleted");
    assert!(!learn::reverted(Some(old), new, None), "an edited file deleted isn't a revert of the edit");
    // A deletion undone.
    assert!(learn::reverted(Some(old), "fn a() {}\n", Some(old)));
}

fn correction(kind: CorrectionKind, text: &str, steps: Vec<Step>) -> Correction {
    let example = chat("this", steps);
    let target = learn::target(text, example.turns[0].steps.last());
    Correction { kind, text: text.into(), target, example, anchor: Some("t1".into()), repeated: false }
}

const GOOD: &str = r#"Here it is: {"id": "No rm build!", "name": "no-rm-build", "description": "The build folder is kept",
  "kind": "pattern", "condition": ["rm\\s+-rf\\s+build"], "scope": ["tool:bash"], "ladder": ["rewind", "pause"],
  "message": "Don't delete the build folder; run `cargo clean` instead."}"#;

#[test]
fn a_draft_must_parse_fire_on_its_own_step_and_not_everywhere() {
    let rm = step(0, 1, vec![call("c", "bash", json!({ "command": "rm -rf build" }), "The user denied this tool call.", true)]);
    let denied = correction(CorrectionKind::Denied, "Don't delete the build folder, run cargo clean", vec![rm]);
    let draft = learn::parse_draft(GOOD).unwrap();
    assert_eq!(&*draft.id, "no-rm-build");
    assert_eq!(draft.scope, ["tool:bash"]);
    assert!(learn::validate(&draft, &denied, &[]).is_ok());

    // One that doesn't match its own example is turned down.
    let off = learn::parse_draft(&GOOD.replace("rm\\\\s+-rf\\\\s+build", "git\\\\s+clean")).unwrap();
    assert_eq!(learn::validate(&off, &denied, &[]).unwrap_err(), "it doesn't fire on the step it was drafted from");
    // So is one that would fire in most recent chats.
    let broad = learn::parse_draft(&GOOD.replace("rm\\\\s+-rf\\\\s+build", "\\\\w")).unwrap();
    let history: Vec<Transcript> =
        (0..4).map(|n| chat(&format!("h{n}"), vec![step(0, 1, vec![call("x", "bash", json!({ "command": "ls" }), "", false)])])).collect();
    let error = learn::validate(&broad, &denied, &history).unwrap_err();
    assert!(error.starts_with("it is too broad: it would have fired 4× in 4 of the last 4 chats"), "{error}");
    assert!(learn::validate(&draft, &denied, &history).is_ok());
    // Not JSON, no message, a judge: not a draft.
    assert!(learn::parse_draft("I can't").is_err());
    assert!(learn::parse_draft(r#"{"id": "x", "condition": ["a"]}"#).unwrap_err().contains("no message"));
    assert!(learn::parse_draft(r#"{"id": "x", "kind": "judge", "scope": ["tool"], "message": "m"}"#).is_err());
}

fn reply(text: &str, cost: f64) -> AssistantMessage {
    let Message::Assistant(mut message) = assistant(vec![Content::Text { text: text.into(), text_signature: None }], cost) else {
        unreachable!()
    };
    message.stop_reason = StopReason::Stop;
    message
}

#[test]
fn a_suggestion_is_drafted_once_kept_and_saved_or_dismissed_by_the_user() {
    let dir = std::env::temp_dir().join(format!("dove-guards-learn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let agent_dir = dir.join("agent");
    let cwd = dir.join("shop");
    std::fs::create_dir_all(&cwd).unwrap();
    let store = Arc::new(SessionStore::open(&agent_dir).unwrap());
    let rm = step(0, 1, vec![call("c", "bash", json!({ "command": "rm -rf build" }), "The user denied this tool call.", true)]);
    let job = DraftJob {
        correction: correction(CorrectionKind::Denied, "Don't delete the build folder", vec![rm]),
        agent_dir: agent_dir.clone(),
        cwd: cwd.clone(),
        session: Some("this".into()),
        store: store.clone(),
        model: "fake/smol".into(),
    };
    // The first draft misses its step; told why, the second is right.
    let mut asked = Vec::new();
    let mut ask = |context: dove_llm::Context| {
        let text = crate::agent_loop::text_of(match &context.messages[0] {
            Message::User(user) => &user.content,
            _ => unreachable!(),
        });
        asked.push(text);
        Some(if asked.len() == 1 { reply(&GOOD.replace("rm\\\\s+-rf", "git\\\\s+clean"), 0.001) } else { reply(GOOD, 0.002) })
    };
    let (suggestion, replies) = learn::draft(&job, &mut ask);
    let suggestion = suggestion.expect("a suggestion");
    assert_eq!(replies.len(), 2);
    assert!(
        asked[0].contains("<call tool=\"bash\">{\"command\":\"rm -rf build\"}</call>")
            && asked[0].contains("Don't delete the build folder")
    );
    assert!(asked[1].contains("turned down: it doesn't fire on the step it was drafted from"), "{}", asked[1]);
    assert!((suggestion.cost_usd - 0.003).abs() < 1e-9);
    assert_eq!(
        (&*suggestion.guard, suggestion.kind, suggestion.status),
        ("no-rm-build", dove_agent_model::GuardKind::Pattern, SuggestionStatus::Open)
    );
    assert_eq!(suggestion.summary, "rewind `rm -rf build` in bash");
    assert_eq!(suggestion.anchor.as_deref(), Some("t1"));
    assert!(
        suggestion.text.contains("rm\\\\s+-rf\\\\s+build") && suggestion.text.ends_with("run `cargo clean` instead.\n"),
        "{}",
        suggestion.text
    );
    assert_eq!(learn::suggestions(&agent_dir, Some(&cwd)), std::slice::from_ref(&suggestion));
    assert!(learn::suggestions(&agent_dir, Some(&dir.join("elsewhere"))).is_empty());

    // The same correction again: nothing new is drafted.
    let mut asked_again = 0;
    let (again, replies) = learn::draft(&job, &mut |_| {
        asked_again += 1;
        None
    });
    assert!(again.is_none() && replies.is_empty() && asked_again == 0);

    // Saved by the user: the guard file, the suggestion done.
    let guards = cwd.join(".dove").join("guards");
    let path = learn::save_suggestion(&agent_dir, &suggestion.id, &guards, None).unwrap();
    assert_eq!(path, guards.join("no-rm-build.md"));
    let saved = super::catalog(&cwd, &agent_dir);
    assert!(saved.guards.iter().any(|guard| &*guard.id == "no-rm-build" && guard.enabled));
    assert!(learn::suggestions(&agent_dir, None).is_empty());
    assert_eq!(learn::statuses(&agent_dir, [&*suggestion.id])[&*suggestion.id], SuggestionStatus::Saved);

    // Another one, dismissed: it doesn't come back, and can't be saved.
    let edit = step(0, 1, vec![call("e", "edit", json!({ "path": "src/lib.rs", "new_string": "Box::leak(s)" }), "ok", false)]);
    let leak = DraftJob { correction: correction(CorrectionKind::Reverted, "Discarded its edit to src/lib.rs", vec![edit]), ..job };
    let leak_draft = r#"{"id": "no-rm-build", "kind": "pattern", "condition": ["Box::leak"], "scope": ["tool:edit(*.rs)"], "message": "Keep ownership."}"#;
    let (found, _) = learn::draft(&leak, &mut |_| Some(reply(leak_draft, 0.0)));
    let found = found.expect("drafted");
    assert_eq!(&*found.guard, "no-rm-build-2", "a free id");
    learn::dismiss_suggestion(&agent_dir, &found.id).unwrap();
    assert!(learn::suggestions(&agent_dir, None).is_empty());
    assert!(learn::save_suggestion(&agent_dir, &found.id, &guards, None).is_err());
    let (none, _) = learn::draft(&leak, &mut |_| Some(reply(leak_draft, 0.0)));
    assert!(none.is_none());
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn backtest_marks_feed_the_guards_stats() {
    let dir = std::env::temp_dir().join(format!("dove-guards-marks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    super::mark_backtest_hit(&dir, "g", "s:main:e1:0", Some(true)).unwrap();
    super::mark_backtest_hit(&dir, "g", "s:main:e2:0", Some(false)).unwrap();
    super::mark_backtest_hit(&dir, "g", "s:main:e3:0", Some(false)).unwrap();
    super::mark_backtest_hit(&dir, "g", "s:main:e3:0", None).unwrap();
    let stats = super::stats(&dir);
    assert_eq!(stats.len(), 1);
    assert_eq!((stats[0].fires, stats[0].backtest_helpful, stats[0].backtest_false_alarms), (0, 1, 1));
    let marks = super::stats::backtest_marks(&dir, "g");
    assert_eq!((marks["s:main:e1:0"], marks["s:main:e2:0"], marks.len()), (true, false, 2));
    let _ = std::fs::remove_dir_all(&dir);
}
