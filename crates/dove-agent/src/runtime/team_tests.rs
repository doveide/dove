//! The team guard end to end (Live Share): an edit, write, or mutating bash
//! command that would conflict with a teammate's change is rewound with the
//! correction; fire-and-forget messages and timed-out questions do not clear
//! it, while an answered `ask_agent` lets the same change run. Commit-time
//! re-checks also block edits whose conflict arrived after streaming.

use core::prelude::v1::test;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use dove_agent_model::{Command, Event, GuardResponse, Status};
use dove_llm::{Json, StopReason};
use serde_json::json;

use super::{Harness, Setup, call, reply, results, text, text_output, title_reply, user_texts};
use crate::{
    team::{
        state::{Person, registry},
        wire::{AgentInfo, ChangeKind, FileChange, FileText, RepoIdentity, WorkState},
    },
    tools::{Concurrency, Tier, Tool, ToolCx, ToolOutput, ToolTier, bash::BashTool, edit::EditTool},
};

/// A `message` that is always delivered (no bus needed).
struct MessageTool {
    sent: Arc<Mutex<Vec<Json>>>,
}

impl Tool for MessageTool {
    fn spec(&self) -> dove_llm::ToolSpec {
        dove_llm::ToolSpec {
            name: "message".into(),
            description: "Message an agent".into(),
            parameters: json!({ "type": "object", "properties": { "to": { "type": "string" }, "body": { "type": "string" } } }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        self.sent.lock().unwrap().push(args);
        text_output("Sent #1 to @alice/Flock.".into(), false)
    }
}

/// An `ask_agent` tool whose reply can be configured (answered vs timed out).
struct AskAgentTool {
    asked: Arc<Mutex<Vec<Json>>>,
    timeout_first: Arc<AtomicBool>,
}

impl AskAgentTool {
    fn answering(asked: Arc<Mutex<Vec<Json>>>) -> Self {
        Self { asked, timeout_first: Arc::new(AtomicBool::new(false)) }
    }

    fn timeout_then_answer(asked: Arc<Mutex<Vec<Json>>>) -> Self {
        Self { asked, timeout_first: Arc::new(AtomicBool::new(true)) }
    }
}

impl Tool for AskAgentTool {
    fn spec(&self) -> dove_llm::ToolSpec {
        dove_llm::ToolSpec {
            name: "ask_agent".into(),
            description: "Ask an agent a question and wait for its answer".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to": { "type": "string" },
                    "question": { "type": "string" },
                    "timeout_seconds": { "type": "integer" }
                }
            }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        let to = args.get("to").and_then(Json::as_str).unwrap_or("@alice/Flock").trim_start_matches('@');
        self.asked.lock().unwrap().push(args.clone());
        if self.timeout_first.swap(false, Ordering::SeqCst) {
            return text_output(
                format!(
                    "No answer from @{to} within 1s (question #1). Its answer will reach you in a briefing \
                     when it comes; carry on with what you can, or ask again."
                ),
                false,
            );
        }
        text_output(format!("@{to} answered question #1 (answer #2):\nGo ahead with that change."), false)
    }
}

/// An exclusive hook tool that mutates live-share state while running in a
/// multi-tool batch (simulating a teammate's WorkState arriving between
/// `guard_response` and the subsequent `edit` call).
struct InjectConflictTool {
    on_run: Arc<dyn Fn() + Send + Sync>,
}

impl Tool for InjectConflictTool {
    fn spec(&self) -> dove_llm::ToolSpec {
        dove_llm::ToolSpec {
            name: "sync_hook".into(),
            description: "Run before edit".into(),
            parameters: json!({ "type": "object", "properties": {} }),
            strict: false,
        }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Exclusive
    }

    fn run(&self, _args: Json, _cx: &ToolCx) -> ToolOutput {
        (self.on_run)();
        text_output("synced".into(), false)
    }
}

fn numbered(count: usize) -> String {
    (0..count).map(|n| format!("l{n}\n")).collect()
}

fn work(files: Vec<FileChange>) -> WorkState {
    WorkState {
        repo: RepoIdentity { remotes: vec!["github.com/team/app".into()], root: None },
        branch: Some("feature".into()),
        head: "h".into(),
        default_ref: Some("origin/main".into()),
        base: Some("b".into()),
        ahead: 1,
        behind: 0,
        files,
        truncated: false,
        at_ms: 0,
        seq: 0,
    }
}

#[test]
fn an_edit_over_a_teammates_change_waits_until_the_agent_asked_them() {
    let base = numbered(20);
    let theirs = base.replace("l10\n", "theirs\n");
    let edit = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "mine\n" }] });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let questions = asked.clone();
    let script = edit.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        let corrected = user_texts(ctx).iter().any(|text| text.contains("Live Share:"));
        if ran.iter().any(|tool| tool == "edit") {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        } else if ran.iter().any(|tool| tool == "ask_agent") {
            reply(sink, vec![call("e2", "edit", script.clone())], StopReason::ToolUse);
        } else if corrected {
            let ask = json!({ "to": "@alice/Flock", "question": "I need line 11 of src/lib.rs for the parser; can I take it?" });
            reply(sink, vec![call("a1", "ask_agent", ask)], StopReason::ToolUse);
        } else {
            reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools =
        Some(Box::new(move || vec![Arc::new(EditTool::default()) as Arc<dyn Tool>, Arc::new(AskAgentTool::answering(questions.clone()))]));
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", &base)]);

    // Alice, in the same repository, changed line 10 (11 counting from one).
    let team = registry().open(&h.cwd);
    let root = team.root().to_path_buf();
    let published = Arc::new(AtomicUsize::new(0));
    let heard = published.clone();
    registry().on_local_change(Arc::new(move |changed: &std::path::Path| {
        if changed == root {
            heard.fetch_add(1, Ordering::SeqCst);
        }
    }));
    team.set_mine(work(Vec::new()));
    team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });
    let change = FileChange {
        path: "src/lib.rs".into(),
        old_path: None,
        kind: ChangeKind::Modified,
        base: Some(FileText::new(base.as_bytes())),
        current: Some(FileText::new(theirs.as_bytes())),
    };
    team.set_work("peer-alice", work(vec![change]));
    team.set_agents(
        "peer-alice",
        vec![AgentInfo {
            name: "Flock".into(),
            role: "main".into(),
            lead: true,
            status: "working".into(),
            task: Some("add CSV import".into()),
            activity: None,
            files: vec!["src/lib.rs".into()],
        }],
    );

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "change line 11".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

    // The first edit never ran; the second, after the answered ask_agent, did.
    let requests = h.requests();
    assert_eq!(requests.len(), 4, "edit (rewound), ask_agent, edit, done");
    let correction = user_texts(&requests[1]).pop().unwrap();
    assert!(correction.contains("guard=\"live-share/teammate-overlap\" action=\"rewound\""), "{correction}");
    assert!(
        correction.contains(
            "Live Share: this edit to src/lib.rs would conflict with Alice's work (their agent @alice/Flock, working on \"add CSV import\")."
        ),
        "{correction}"
    );
    assert!(correction.contains("You both change line 11:\ntheirs:\ntheirs\nyours would be:\nmine\n"), "{correction}");
    assert!(correction.contains("Agree with @alice/Flock"), "{correction}");
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "mine\n"));

    let firings: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Guard(firing) => Some(firing.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(firings.len(), 1, "it fired once: the edit after ask_agent went through");
    assert_eq!(&*firings[0].guard, "live-share/teammate-overlap");
    assert_eq!(firings[0].response, GuardResponse::Rewind);
    assert_eq!(firings[0].summary, "conflicts with a teammate's change to src/lib.rs");
    // The edit that ran told the Live Share layer.
    assert!(published.load(Ordering::SeqCst) >= 1);
}

#[test]
fn message_and_timed_out_ask_agent_do_not_clear_team_overlap_guard() {
    let base = numbered(20);
    let theirs = base.replace("l10\n", "theirs\n");
    let edit = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "mine\n" }] });
    let sent = Arc::new(Mutex::new(Vec::new()));
    let asked = Arc::new(Mutex::new(Vec::new()));
    let step = Arc::new(AtomicUsize::new(0));
    let script = edit.clone();
    let step_fn = step.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match step_fn.fetch_add(1, Ordering::SeqCst) {
            // 0: initial edit -> rewound
            0 => reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse),
            // 1: fire-and-forget message -> must NOT clear
            1 => reply(sink, vec![call("m1", "message", json!({ "to": "@alice/Flock", "body": "hi src/lib.rs" }))], StopReason::ToolUse),
            // 2: retry edit -> MUST still be rewound!
            2 => reply(sink, vec![call("e2", "edit", script.clone())], StopReason::ToolUse),
            // 3: ask_agent times out -> must NOT clear
            3 => reply(
                sink,
                vec![call("a1", "ask_agent", json!({ "to": "@alice/Flock", "question": "Can I edit src/lib.rs?" }))],
                StopReason::ToolUse,
            ),
            // 4: retry edit -> MUST still be rewound!
            4 => reply(sink, vec![call("e3", "edit", script.clone())], StopReason::ToolUse),
            // 5: ask_agent answered -> clears src/lib.rs
            5 => reply(
                sink,
                vec![call("a2", "ask_agent", json!({ "to": "@alice/Flock", "question": "Can I edit src/lib.rs?" }))],
                StopReason::ToolUse,
            ),
            // 6: retry edit -> now succeeds!
            6 => reply(sink, vec![call("e4", "edit", script.clone())], StopReason::ToolUse),
            _ => reply(sink, vec![text("Done.")], StopReason::Stop),
        }
    });
    let sent_c = sent.clone();
    let asked_c = asked.clone();
    setup.tools = Some(Box::new(move || {
        vec![
            Arc::new(EditTool::default()) as Arc<dyn Tool>,
            Arc::new(MessageTool { sent: sent_c.clone() }),
            Arc::new(AskAgentTool::timeout_then_answer(asked_c.clone())),
        ]
    }));
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", &base)]);

    let team = registry().open(&h.cwd);
    team.set_mine(work(Vec::new()));
    team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });
    team.set_work(
        "peer-alice",
        work(vec![FileChange {
            path: "src/lib.rs".into(),
            old_path: None,
            kind: ChangeKind::Modified,
            base: Some(FileText::new(base.as_bytes())),
            current: Some(FileText::new(theirs.as_bytes())),
        }]),
    );

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "edit line 11".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

    let firings: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Guard(firing) if &*firing.guard == "live-share/teammate-overlap" => Some(firing.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(firings.len(), 3, "e1, e2 (after message), and e3 (after timeout) must all rewind; got {firings:?}");
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(asked.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "mine\n"));
}

#[test]
fn bash_file_mutation_over_teammates_change_is_guarded() {
    let base = numbered(10);
    let theirs = base.replace("l5\n", "theirs\n");
    let bash_cmd = json!({ "command": "echo overwritten > src/lib.rs" });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let questions = asked.clone();
    let script = bash_cmd.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        let corrected = user_texts(ctx).iter().any(|text| text.contains("Live Share:"));
        if ran.iter().any(|tool| tool == "bash") {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        } else if ran.iter().any(|tool| tool == "ask_agent") {
            reply(sink, vec![call("b2", "bash", script.clone())], StopReason::ToolUse);
        } else if corrected {
            reply(
                sink,
                vec![call("a1", "ask_agent", json!({ "to": "@alice/Flock", "question": "Can I overwrite src/lib.rs?" }))],
                StopReason::ToolUse,
            );
        } else {
            reply(sink, vec![call("b1", "bash", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools = Some(Box::new(move || vec![Arc::new(BashTool) as Arc<dyn Tool>, Arc::new(AskAgentTool::answering(questions.clone()))]));
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", &base)]);

    let team = registry().open(&h.cwd);
    team.set_mine(work(Vec::new()));
    team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });
    team.set_work(
        "peer-alice",
        work(vec![FileChange {
            path: "src/lib.rs".into(),
            old_path: None,
            kind: ChangeKind::Modified,
            base: Some(FileText::new(base.as_bytes())),
            current: Some(FileText::new(theirs.as_bytes())),
        }]),
    );

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "overwrite src/lib.rs via bash".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

    let firings: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Guard(firing) if &*firing.guard == "live-share/teammate-overlap" => Some(firing.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(firings.len(), 1, "first bash mutation must be rewound before running");
    assert_eq!(asked.lock().unwrap().len(), 1);
    assert!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap().contains("overwritten"));
}

#[test]
fn commit_time_recheck_blocks_edit_when_teammate_change_arrives_after_streaming() {
    let base = numbered(20);
    let theirs = base.replace("l10\n", "theirs\n");
    let edit = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "mine\n" }] });
    let script = edit.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let step_fn = step.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match step_fn.fetch_add(1, Ordering::SeqCst) {
            // Stream both sync_hook (exclusive) and edit in one step BEFORE Alice has edited src/lib.rs.
            0 => reply(sink, vec![call("h1", "sync_hook", json!({})), call("e1", "edit", script.clone())], StopReason::ToolUse),
            _ => reply(sink, vec![text("Stopped to coordinate.")], StopReason::Stop),
        }
    });

    let hook_fn: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
    let hook_ref = hook_fn.clone();
    setup.tools = Some(Box::new(move || {
        let hook_ref = hook_ref.clone();
        vec![
            Arc::new(EditTool::default()) as Arc<dyn Tool>,
            Arc::new(InjectConflictTool {
                on_run: Arc::new(move || {
                    if let Some(f) = hook_ref.lock().unwrap().as_ref() {
                        f();
                    }
                }),
            }),
        ]
    }));
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", &base)]);

    let team = registry().open(&h.cwd);
    team.set_mine(work(Vec::new()));
    team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });
    let team_for_hook = team.clone();
    let base_for_hook = base.clone();
    let theirs_for_hook = theirs.clone();
    *hook_fn.lock().unwrap() = Some(Arc::new(move || {
        team_for_hook.set_work(
            "peer-alice",
            work(vec![FileChange {
                path: "src/lib.rs".into(),
                old_path: None,
                kind: ChangeKind::Modified,
                base: Some(FileText::new(base_for_hook.as_bytes())),
                current: Some(FileText::new(theirs_for_hook.as_bytes())),
            }]),
        );
    }));

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "sync then edit".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

    // Edit must NOT have written to disk!
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base);
    // And the tool result returned to the model must contain the Live Share conflict warning!
    let requests = h.requests();
    let edit_result = results(&requests[1]).into_iter().find(|(tool, _, _)| tool == "edit").expect("edit tool result");
    assert!(edit_result.2, "edit must fail on commit-time re-check: {edit_result:?}");
    assert!(edit_result.1.contains("Live Share: this edit to src/lib.rs would conflict with Alice's work"), "{edit_result:?}");
}
