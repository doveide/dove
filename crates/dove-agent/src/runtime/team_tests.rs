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

use dove_agent_model::{Command, Event, GuardAnswer, GuardResponse, Status};
use dove_llm::{Json, StopReason};
use serde_json::json;

use super::{Harness, Setup, call, reply, results, text, text_output, title_reply, user_texts};
use crate::{
    team::{
        bridge::Link,
        state::{Person, registry},
        wire::{AgentInfo, ChangeKind, FileChange, FileText, IntentClaim, RepoIdentity, TeamPayload, WorkState},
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
        supports_delta: false,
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
    team.set_agents(
        "peer-alice",
        vec![AgentInfo {
            name: "Flock".into(),
            role: "main".into(),
            lead: true,
            status: "working".into(),
            task: Some("edit src/lib.rs".into()),
            activity: None,
            files: vec!["src/lib.rs".into()],
        }],
    );

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "edit line 11".into(), attachments: Vec::new() });
    // e1 rewinds; after fire-and-forget message, e2 climbs to Pause (not cleared).
    let Event::ApprovalRequested(e2_pause) =
        h.until("pause on e2 after message", |event| matches!(event, Event::ApprovalRequested(a) if a.id.starts_with("guard-")))
    else {
        unreachable!()
    };
    h.send(Command::GuardAnswer { approval: e2_pause.id.clone(), answer: GuardAnswer::ChangeApproach(String::new()) });
    // After timed-out ask_agent, e3 still pauses (not cleared).
    let Event::ApprovalRequested(e3_pause) = h.until(
        "pause on e3 after timeout",
        |event| matches!(event, Event::ApprovalRequested(a) if a.id.starts_with("guard-") && a.id != e2_pause.id),
    ) else {
        unreachable!()
    };
    h.send(Command::GuardAnswer { approval: e3_pause.id, answer: GuardAnswer::ChangeApproach(String::new()) });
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
    assert!(firings.iter().any(|f| f.response == GuardResponse::Rewind), "e1 must rewind: {firings:?}");
    assert_eq!(
        firings.iter().filter(|f| f.response == GuardResponse::Pause && f.answer.is_some()).count(),
        2,
        "e2 (after message) and e3 (after timeout) must both pause: {firings:?}"
    );
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(asked.lock().unwrap().len(), 2);
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "mine\n"));
}

#[test]
fn no_agent_conflict_tells_agent_not_to_ask_agent_and_stops_cleanly() {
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
        let corrected = user_texts(ctx).iter().any(|text| text.contains("@alice has no agent running"));
        if corrected {
            reply(sink, vec![text("Alice changed line 11 without an agent running; should I allow this edit?")], StopReason::Stop);
        } else {
            reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools =
        Some(Box::new(move || vec![Arc::new(EditTool::default()) as Arc<dyn Tool>, Arc::new(AskAgentTool::answering(questions.clone()))]));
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

    let requests = h.requests();
    assert_eq!(requests.len(), 2, "edit (rewound), then clean stop telling user");
    let correction = user_texts(&requests[1]).pop().unwrap();
    assert!(correction.contains("@alice has no agent running"), "{correction}");
    assert!(!correction.contains("Agree with"), "must not tell agent to ask_agent: {correction}");
    assert!(asked.lock().unwrap().is_empty(), "must not call ask_agent when teammate has no agent");
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base);
}

#[test]
fn no_agent_conflict_escalates_to_pause_on_retry_so_user_decides() {
    let base = numbered(20);
    let theirs = base.replace("l10\n", "theirs\n");
    let edit = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "mine\n" }] });
    let script = edit.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        if ran.iter().any(|tool| tool == "edit") {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        } else {
            reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools = Some(Box::new(|| vec![Arc::new(EditTool::default()) as Arc<dyn Tool>]));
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
    let Event::ApprovalRequested(approval) =
        h.until("pause on retry with no agent", |event| matches!(event, Event::ApprovalRequested(a) if a.id.starts_with("guard-")))
    else {
        unreachable!()
    };
    assert!(approval.detail.as_deref().unwrap_or_default().contains("@alice has no agent running"), "{approval:?}");
    h.send(Command::GuardAnswer { approval: approval.id, answer: GuardAnswer::Continue });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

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

#[test]
fn a_pre_write_intent_claim_causes_deterministic_yield_then_proceeds_on_release() {
    struct CaptureLink(Arc<Mutex<Vec<TeamPayload>>>);

    impl Link for CaptureLink {
        fn send(&self, _to: Option<&str>, payload: TeamPayload) {
            self.0.lock().unwrap().push(payload);
        }
    }

    let base = numbered(20);
    let edit = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "mine\n" }] });
    let released_remote = Arc::new(Mutex::new(None::<(Arc<crate::team::state::Team>, IntentClaim)>));
    let remote_slot = released_remote.clone();
    let script = edit.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        let yielded = user_texts(ctx).iter().any(|text| text.contains("yielding pre-write edit"));
        if ran.iter().any(|tool| tool == "edit") {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        } else if yielded {
            // Remote peer finishes its edit and sends IntentRelease; local agent retries.
            if let Some((team, claim)) = remote_slot.lock().unwrap().take() {
                team.release_remote_claim(&claim.to_release());
            }
            reply(sink, vec![call("e2", "edit", script.clone())], StopReason::ToolUse);
        } else {
            reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools = Some(Box::new(|| vec![Arc::new(EditTool::default()) as Arc<dyn Tool>]));
    let mut h = Harness::start_with_files(setup, &[("src/lib.rs", &base)]);

    let team = registry().open(&h.cwd);
    let outbound = Arc::new(Mutex::new(Vec::new()));
    team.set_link(Some(Arc::new(CaptureLink(outbound.clone()))));
    team.set_me("peer-bob");
    team.set_mine(work(Vec::new()));
    team.upsert_person(Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() });

    // Alice hasn't written a WorkState change yet (pure TOCTOU window), only broadcast a pre-write
    // IntentClaim from her fork (`origin = alice/app`, `upstream = team/app`).
    let alice_repo = RepoIdentity { remotes: vec!["github.com/alice/app".into(), "github.com/team/app".into()], root: None };
    let alice_claim = IntentClaim {
        repo_fingerprint: alice_repo.fingerprint(),
        repo: Some(alice_repo),
        path: "src/lib.rs".into(),
        line_range: Some((8, 15)),
        peer_id: "peer-alice".into(),
        agent: "Worker1".into(),
        seq: 1,
        ttl_ms: 15_000,
    };
    team.record_remote_claim(alice_claim.clone());
    *released_remote.lock().unwrap() = Some((team.clone(), alice_claim));

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "change line 11".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    registry().close(&h.cwd);

    // Step 1 rewound cleanly due to Alice's higher-priority IntentClaim; after IntentRelease, step 2 succeeded.
    let requests = h.requests();
    assert_eq!(requests.len(), 3, "edit (rewound on intent yield), edit (after release), done");
    let correction = user_texts(&requests[1]).pop().unwrap();
    assert!(correction.contains("yielding pre-write edit to src/lib.rs (lines 9–15)"), "{correction}");
    assert!(correction.contains("Alice (@alice/Worker1, peer peer-alice)"), "{correction}");
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "mine\n"));

    // Local agent broadcast its own IntentClaim (including full RepoIdentity) before mutating
    // and IntentRelease right after finishing.
    let sent = outbound.lock().unwrap();
    assert!(
        sent.iter().any(|p| matches!(
            p,
            TeamPayload::IntentClaim(c)
                if c.path == "src/lib.rs" && c.line_range == Some((10, 11)) && c.repo == team.repo_identity()
        )),
        "{sent:?}"
    );
    assert!(sent.iter().any(|p| matches!(p, TeamPayload::IntentRelease(r) if r.path == "src/lib.rs")), "{sent:?}");
}

#[test]
fn per_call_recheck_in_batch_preserves_sibling_active_intents() {
    let base = numbered(10);
    let edit_a = json!({ "kind": "replace", "path": "src/a.rs", "edits": [{ "old": "l1\n", "new": "a_new\n" }] });
    let edit_b = json!({ "kind": "replace", "path": "src/b.rs", "edits": [{ "old": "l2\n", "new": "b_new\n" }] });
    let step = Arc::new(AtomicUsize::new(0));
    let step_fn = step.clone();
    let (ea, eb) = (edit_a.clone(), edit_b.clone());
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match step_fn.fetch_add(1, Ordering::SeqCst) {
            // Single batch: edit src/a.rs, then exclusive sync_hook (which observes active intents), then edit src/b.rs.
            0 => reply(
                sink,
                vec![call("e1", "edit", ea.clone()), call("h1", "sync_hook", json!({})), call("e2", "edit", eb.clone())],
                StopReason::ToolUse,
            ),
            _ => reply(sink, vec![text("Done.")], StopReason::Stop),
        }
    });

    let seen_b_still_active = Arc::new(AtomicBool::new(false));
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
    let mut h = Harness::start_with_files(setup, &[("src/a.rs", &base), ("src/b.rs", &base)]);

    let team = registry().open(&h.cwd);
    team.set_me("peer-bob");
    team.set_mine(work(Vec::new()));
    let team_for_hook = team.clone();
    let flag = seen_b_still_active.clone();
    *hook_fn.lock().unwrap() = Some(Arc::new(move || {
        // After e1 ran (and was rechecked + finished), e2's intent on src/b.rs MUST still be held!
        let active = team_for_hook.active_intents();
        if active.iter().any(|c| c.path == "src/b.rs") && !active.iter().any(|c| c.path == "src/a.rs") {
            flag.store(true, Ordering::SeqCst);
        }
    }));

    h.until_status(Status::Idle);
    h.send(Command::Prompt { text: "edit a then b".into(), attachments: Vec::new() });
    h.until_status(Status::Done);
    assert!(seen_b_still_active.load(Ordering::SeqCst), "e2's intent on src/b.rs must survive e1's team_recheck_before_run");
    assert!(team.active_intents().is_empty(), "all batch intents must be released after completion");
    registry().close(&h.cwd);
}

#[test]
fn concurrent_root_tasks_broadcast_distinct_intent_agents_and_arbitrate_locally() {
    use std::{
        sync::Condvar,
        time::{Duration, Instant},
    };

    struct CaptureLink(Arc<Mutex<Vec<TeamPayload>>>);

    impl Link for CaptureLink {
        fn send(&self, _to: Option<&str>, payload: TeamPayload) {
            self.0.lock().unwrap().push(payload);
        }
    }

    let base = numbered(20);
    let edit_h1 = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "from_h1\n" }] });
    let edit_h2_initial = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "l10\n", "new": "from_h2\n" }] });
    let edit_h2_retry = json!({ "kind": "replace", "path": "src/lib.rs", "edits": [{ "old": "from_h1\n", "new": "from_h2\n" }] });

    let h1_holding = Arc::new((Mutex::new(false), Condvar::new()));
    let release_h1 = Arc::new((Mutex::new(false), Condvar::new()));
    let signal_release = {
        let release_h1 = release_h1.clone();
        move || {
            let (lock, cv) = &*release_h1;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
    };

    let h1_step = Arc::new(AtomicUsize::new(0));
    let h1_step_fn = h1_step.clone();
    let e1_script = edit_h1.clone();
    let mut setup1 = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        match h1_step_fn.fetch_add(1, Ordering::SeqCst) {
            0 => reply(sink, vec![call("hook1", "sync_hook", json!({})), call("e1", "edit", e1_script.clone())], StopReason::ToolUse),
            _ => reply(sink, vec![text("h1 done.")], StopReason::Stop),
        }
    });
    let h1_holding_hook = h1_holding.clone();
    let release_h1_hook = release_h1.clone();
    setup1.tools = Some(Box::new(move || {
        let holding = h1_holding_hook.clone();
        let release = release_h1_hook.clone();
        vec![
            Arc::new(EditTool::default()) as Arc<dyn Tool>,
            Arc::new(InjectConflictTool {
                on_run: Arc::new(move || {
                    {
                        let (lock, cv) = &*holding;
                        *lock.lock().unwrap() = true;
                        cv.notify_all();
                    }
                    let (lock, cv) = &*release;
                    let guard = lock.lock().unwrap();
                    let _ = cv.wait_timeout_while(guard, Duration::from_secs(10), |released| !*released);
                }),
            }),
        ]
    }));

    let mut h1 = Harness::start_with_files(setup1, &[("src/lib.rs", &base)]);
    h1.until_status(Status::Idle);

    let leads_after_h1 = crate::subagent::bus::Hub::global().local_agents(&h1.cwd);
    assert_eq!(leads_after_h1.len(), 1, "{leads_after_h1:?}");
    let name_1 = leads_after_h1[0].name.clone();

    let team = registry().open(&h1.cwd);
    let outbound = Arc::new(Mutex::new(Vec::new()));
    team.set_link(Some(Arc::new(CaptureLink(outbound.clone()))));
    team.set_me("peer-alice");
    team.set_mine(work(Vec::new()));

    let team_for_h2 = team.clone();
    let cwd_for_h2 = h1.cwd.clone();
    let name_1_for_h2 = name_1.clone();
    let release_from_h2 = signal_release.clone();
    let mut setup2 = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        let yielded = user_texts(ctx).iter().any(|text| text.contains("yielding pre-write edit"));
        if ran.iter().any(|tool| tool == "edit") {
            release_from_h2();
            reply(sink, vec![text("h2 done.")], StopReason::Stop);
        } else if yielded {
            release_from_h2();
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let h1_active = team_for_h2.active_intents().iter().any(|c| c.agent == name_1_for_h2);
                let written = std::fs::read_to_string(cwd_for_h2.join("src/lib.rs")).unwrap_or_default().contains("from_h1\n");
                if !h1_active && written {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            reply(sink, vec![call("e2_retry", "edit", edit_h2_retry.clone())], StopReason::ToolUse);
        } else {
            reply(sink, vec![call("e2", "edit", edit_h2_initial.clone())], StopReason::ToolUse);
        }
    });
    setup2.dir = Some(h1.dir.clone());
    setup2.tools = Some(Box::new(|| vec![Arc::new(EditTool::default()) as Arc<dyn Tool>]));
    let mut h2 = Harness::start_with_files(setup2, &[]);
    h2.until_status(Status::Idle);

    let leads_after_h2 = crate::subagent::bus::Hub::global().local_agents(&h1.cwd);
    assert_eq!(leads_after_h2.len(), 2, "{leads_after_h2:?}");
    let name_2 = leads_after_h2.iter().find(|a| a.name != name_1).expect("second root lead").name.clone();
    assert!(name_1 != "Flock" || name_2 != "Flock", "two concurrent root leads must include a suffixed Flock bus name: {leads_after_h2:?}");

    // Start h1 and wait until it holds its pre-write IntentClaim inside `sync_hook`.
    h1.send(Command::Prompt { text: "h1 edits line 11".into(), attachments: Vec::new() });
    {
        let (lock, cv) = &*h1_holding;
        let guard = lock.lock().unwrap();
        let (guard, _) = cv.wait_timeout_while(guard, Duration::from_secs(10), |holding| !*holding).unwrap();
        assert!(*guard, "timed out waiting for h1 to hold its IntentClaim");
    }
    let held_by_h1 = team.active_intents();
    assert!(
        held_by_h1.iter().any(|c| c.agent == name_1 && c.path == "src/lib.rs" && c.line_range == Some((10, 11))),
        "h1 must hold IntentClaim under its bus name `{name_1}`: {held_by_h1:?}"
    );

    // While h1 holds its claim, h2 attempts an overlapping edit on line 11 and must yield to h1.
    h2.send(Command::Prompt { text: "h2 edits line 11".into(), attachments: Vec::new() });
    h2.until_status(Status::Done);
    signal_release();
    h1.until_status(Status::Done);
    registry().close(&h1.cwd);

    // Verify h2 rewound due to h1's active local claim (NOT bypassed as `same_claimant`).
    let h2_requests = h2.requests();
    assert_eq!(h2_requests.len(), 3, "h2 must rewind on local arbitration, retry after release, then finish");
    let correction = user_texts(&h2_requests[1]).pop().unwrap();
    assert!(correction.contains("yielding pre-write edit to src/lib.rs (line 11)"), "{correction}");
    assert!(correction.contains(&format!("(agent {name_1})")), "yield must identify h1 `{name_1}`: {correction}");
    assert_eq!(std::fs::read_to_string(h1.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "from_h2\n"));

    // Verify outbound IntentClaims and IntentReleases carry each root task's real bus name.
    let sent = outbound.lock().unwrap();
    let h1_claim = sent
        .iter()
        .find_map(|p| match p {
            TeamPayload::IntentClaim(c) if c.agent == name_1 && c.path == "src/lib.rs" => Some(c.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing outbound IntentClaim for `{name_1}`: {sent:?}"));
    let h2_claim = sent
        .iter()
        .find_map(|p| match p {
            TeamPayload::IntentClaim(c) if c.agent == name_2 && c.path == "src/lib.rs" => Some(c.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing outbound IntentClaim for `{name_2}` (must not be hardcoded to Flock): {sent:?}"));
    assert_eq!(h1_claim.line_range, Some((10, 11)));
    assert_eq!(h2_claim.line_range, Some((10, 11)));
    assert!(sent.iter().any(|p| matches!(p, TeamPayload::IntentRelease(r) if r.agent == name_1 && r.path == "src/lib.rs")), "{sent:?}");
    assert!(sent.iter().any(|p| matches!(p, TeamPayload::IntentRelease(r) if r.agent == name_2 && r.path == "src/lib.rs")), "{sent:?}");

    // Verify a remote peer receiving the suffixed root task's broadcast claim yields
    // to `@alice/<suffixed>`, not `@alice/Flock`.
    let suffixed_claim = if h2_claim.agent != "Flock" { &h2_claim } else { &h1_claim };
    assert_ne!(suffixed_claim.agent, "Flock");
    let remote_root = std::env::temp_dir().join(format!("dove-remote-intent-check-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&remote_root).unwrap();
    let remote_team = registry().open(&remote_root);
    let alice = Person { id: "peer-alice".into(), name: "Alice".into(), handle: "alice".into() };
    remote_team.upsert_person(alice.clone());
    remote_team.record_remote_claim(suffixed_claim.clone());
    let bob_claim = IntentClaim {
        repo_fingerprint: suffixed_claim.repo_fingerprint.clone(),
        repo: suffixed_claim.repo.clone(),
        path: "src/lib.rs".into(),
        line_range: Some((10, 11)),
        peer_id: "peer-bob".into(),
        agent: "Flock".into(),
        seq: remote_team.next_intent_seq(),
        ttl_ms: 15_000,
    };
    match remote_team.acquire_local_intent(bob_claim) {
        crate::team::state::IntentDecision::Yield { winner } => {
            assert_eq!(winner.agent, suffixed_claim.agent);
            let msg = crate::guards::team::intent_correction(&winner, Some(&alice));
            assert!(msg.contains(&format!("@alice/{}", suffixed_claim.agent)), "{msg}");
            assert!(!msg.contains("@alice/Flock,"), "{msg}");
            assert!(!msg.contains("@alice/Flock "), "{msg}");
        }
        other => panic!("remote peer should yield to suffixed root task's claim: {other:?}"),
    }
    registry().close(&remote_root);
    let _ = std::fs::remove_dir_all(&remote_root);
}
