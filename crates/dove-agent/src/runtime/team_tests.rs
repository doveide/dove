//! The team guard end to end (Live Share): an edit that would conflict with
//! a teammate's change is rewound with the correction; once the agent has
//! messaged the teammate's agent, the same edit runs.

use core::prelude::v1::test;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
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
    tools::{Tier, Tool, ToolCx, ToolOutput, ToolTier, edit::EditTool},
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
        text_output("Sent.".into(), false)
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
    let sent = Arc::new(Mutex::new(Vec::new()));
    let messages = sent.clone();
    let script = edit.clone();
    let mut setup = Setup::new(move |ctx, _opts, sink| {
        if title_reply(ctx, sink) {
            return;
        }
        let ran: Vec<String> = results(ctx).into_iter().map(|(tool, _, _)| tool).collect();
        let corrected = user_texts(ctx).iter().any(|text| text.contains("Live Share:"));
        if ran.iter().any(|tool| tool == "edit") {
            reply(sink, vec![text("Done.")], StopReason::Stop);
        } else if ran.iter().any(|tool| tool == "message") {
            reply(sink, vec![call("e2", "edit", script.clone())], StopReason::ToolUse);
        } else if corrected {
            let ask = json!({ "to": "@alice/Flock", "body": "I need line 11 of src/lib.rs for the parser; can I take it?" });
            reply(sink, vec![call("m1", "message", ask)], StopReason::ToolUse);
        } else {
            reply(sink, vec![call("e1", "edit", script.clone())], StopReason::ToolUse);
        }
    });
    setup.tools =
        Some(Box::new(move || vec![Arc::new(EditTool::default()) as Arc<dyn Tool>, Arc::new(MessageTool { sent: messages.clone() })]));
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

    // The first edit never ran; the second, after the message, did.
    let requests = h.requests();
    assert_eq!(requests.len(), 4, "edit (rewound), message, edit, done");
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
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read_to_string(h.cwd.join("src/lib.rs")).unwrap(), base.replace("l10\n", "mine\n"));

    let firings: Vec<_> = h
        .seen
        .iter()
        .filter_map(|event| match event {
            Event::Guard(firing) => Some(firing.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(firings.len(), 1, "it fired once: the edit after the message went through");
    assert_eq!(&*firings[0].guard, "live-share/teammate-overlap");
    assert_eq!(firings[0].response, GuardResponse::Rewind);
    assert_eq!(firings[0].summary, "conflicts with a teammate's change to src/lib.rs");
    // The edit that ran told the Live Share layer.
    assert!(published.load(Ordering::SeqCst) >= 1);
}
