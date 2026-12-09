use core::prelude::v1::test;

use dove_llm::{Content, Effort, Message, StopReason, Usage};
use serde_json::json;

use super::*;
use crate::session::testing::{assistant, assistant_with, chain, message, text_block, text_of, tool_call, tool_result, user};

fn signed(text: &str) -> Content {
    Content::Thinking { thinking: text.into(), thinking_signature: Some("SIG".into()) }
}

fn redacted() -> Content {
    Content::RedactedThinking { data: "opaque".into() }
}

fn blocks(message: &Message) -> &[Content] {
    match message {
        Message::User(user) => &user.content,
        Message::Assistant(reply) => &reply.content,
        Message::ToolResult(result) => &result.content,
    }
}

#[test]
fn calls_without_results_are_dropped_and_their_turn_unsigned() {
    let branch = chain(vec![
        message(user("go")),
        message(assistant_with(
            vec![
                signed("plan"),
                redacted(),
                text_block("doing"),
                tool_call("paired", "read", json!({})),
                tool_call("lost", "bash", json!({})),
            ],
            StopReason::ToolUse,
            Usage::default(),
        )),
        message(tool_result("paired", "file")),
        message(assistant_with(vec![tool_call("alone", "bash", json!({}))], StopReason::ToolUse, Usage::default())),
    ]);
    let context = build_context(&branch);
    assert_eq!(context.messages.len(), 3);
    assert_eq!(
        blocks(&context.messages[1]),
        [
            Content::Thinking { thinking: "plan".into(), thinking_signature: None },
            text_block("doing"),
            tool_call("paired", "read", json!({})),
        ]
    );
    assert_eq!(context.model.as_deref(), Some("anthropic/claude-test"));
}

#[test]
fn failed_turns_are_not_replayed() {
    let mut failed = assistant_with(vec![tool_call("f", "bash", json!({}))], StopReason::Error, Usage::default());
    if let Message::Assistant(reply) = &mut failed {
        reply.error_message = Some("boom".into());
    }
    let branch = chain(vec![
        message(user("go")),
        message(failed),
        message(tool_result("f", "never ran")),
        message(assistant_with(vec![text_block("partial")], StopReason::Aborted, Usage::default())),
        message(user("again")),
        message(assistant("done")),
    ]);
    let texts: Vec<String> = build_context(&branch).messages.iter().map(text_of).collect();
    assert_eq!(texts, ["go", "again", "done"]);
}

#[test]
fn turns_kept_across_a_compaction_lose_their_signatures() {
    let turn = |text: &str| assistant_with(vec![signed(text), redacted(), text_block(text)], StopReason::Stop, Usage::default());
    let branch = chain(vec![
        message(user("old")),
        message(assistant("old answer")),
        message(user("kept")),
        message(turn("kept answer")),
        EntryBody::Compaction { summary: "NOTES".into(), first_kept_entry_id: "e2".into(), tokens_before: 10 },
        message(user("new")),
        message(turn("new answer")),
    ]);
    let context = build_context(&branch);
    assert_eq!(context.messages.len(), 5);
    let Message::User(head) = &context.messages[0] else { panic!() };
    assert_eq!(head.timestamp, branch[4].created_at);
    assert!(text_of(&context.messages[0]).contains("NOTES"));
    assert_eq!(text_of(&context.messages[1]), "kept");
    assert_eq!(
        blocks(&context.messages[2]),
        [Content::Thinking { thinking: "kept answer".into(), thinking_signature: None }, text_block("kept answer")]
    );
    assert_eq!(blocks(&context.messages[4]).len(), 3);
    assert_eq!(blocks(&context.messages[4])[0], signed("new answer"));
}

#[test]
fn a_kept_entry_missing_from_the_branch_keeps_nothing() {
    let branch = chain(vec![
        message(user("old")),
        EntryBody::Compaction { summary: "NOTES".into(), first_kept_entry_id: "gone".into(), tokens_before: 1 },
        message(user("new")),
    ]);
    let texts: Vec<String> = build_context(&branch).messages.iter().map(text_of).collect();
    assert_eq!(texts.len(), 2);
    assert!(texts[0].contains("NOTES"));
    assert_eq!(texts[1], "new");
}

#[test]
fn model_and_effort_follow_their_changes() {
    let branch = chain(vec![
        message(user("a")),
        message(assistant("b")),
        EntryBody::ModelChange { model: "openai/gpt".into() },
        EntryBody::ThinkingLevelChange { level: Some(Effort::Low) },
        message(assistant("c")),
        EntryBody::ThinkingLevelChange { level: None },
    ]);
    let context = build_context(&branch);
    assert_eq!(context.model.as_deref(), Some("openai/gpt"));
    assert_eq!(context.effort, None);
    assert_eq!(build_context(&branch[..4]).effort, Some(Effort::Low));
    assert_eq!(build_context(&branch[..2]).model.as_deref(), Some("anthropic/claude-test"));
    assert_eq!(build_context(&[]), SessionContext::default());
}

#[test]
fn interrupted_turns() {
    let calls = || message(assistant_with(vec![tool_call("c", "bash", json!({}))], StopReason::ToolUse, Usage::default()));
    let started = || EntryBody::Custom { custom_type: TURN_START.into(), data: json!(null) };
    let interrupted = |bodies: Vec<EntryBody>| interrupted_turn(&chain(bodies));
    assert!(interrupted(vec![started(), message(user("hi")), EntryBody::ModelChange { model: "a/b".into() }]));
    assert!(interrupted(vec![started(), message(user("hi")), calls()]));
    assert!(interrupted(vec![started(), message(user("hi")), calls(), message(tool_result("c", "out"))]));
    assert!(interrupted(vec![started(), message(user("hi")), message(assistant("done")), started(), message(user("more"))]));

    assert!(!interrupted(vec![]));
    assert!(!interrupted(vec![started(), message(user("hi")), message(assistant("done")), EntryBody::ModelChange { model: "a/b".into() }]));
    let aborted = message(assistant_with(vec![tool_call("c", "bash", json!({}))], StopReason::Aborted, Usage::default()));
    assert!(!interrupted(vec![started(), message(user("hi")), aborted, message(tool_result("c", "aborted"))]));
    let failed = message(assistant_with(vec![text_block("half")], StopReason::Error, Usage::default()));
    assert!(!interrupted(vec![started(), message(user("hi")), failed]));
    // Started, and nothing of it saved yet.
    assert!(!interrupted(vec![message(user("hi")), message(assistant("done")), started()]));

    // A turn that ended on purpose says so where its messages can't: stopped
    // while a call ran, or done on a reply that only made calls.
    let ended = || EntryBody::Custom { custom_type: TURN_END.into(), data: json!(null) };
    assert!(!interrupted(vec![started(), message(user("hi")), calls(), message(tool_result("c", "stopped")), ended()]));
    assert!(!interrupted(vec![started(), message(user("hi")), ended(), EntryBody::ModelChange { model: "a/b".into() }]));
    // What came after it is a turn of its own; dove's other records and a
    // note the model reads don't end one.
    assert!(interrupted(vec![
        started(),
        message(user("hi")),
        calls(),
        message(tool_result("c", "out")),
        ended(),
        started(),
        message(user("more"))
    ]));
    let image = EntryBody::Custom { custom_type: "dove_image".into(), data: json!({}) };
    let note = EntryBody::CustomMessage { custom_type: "dove_resumed".into(), content: "go on".into() };
    assert!(interrupted(vec![started(), message(user("hi")), calls(), message(tool_result("c", "out")), image, note]));
}

/// An older dove saved no record of a turn's start or end: its transcript
/// reads cut off where the user stopped a call or a turn ended on calls,
/// and that is no proof dove's closing cut it.
#[test]
fn a_turn_an_older_dove_saved_never_reads_as_cut_off() {
    let calls = || message(assistant_with(vec![tool_call("c", "bash", json!({}))], StopReason::ToolUse, Usage::default()));
    let interrupted = |bodies: Vec<EntryBody>| interrupted_turn(&chain(bodies));
    assert!(!interrupted(vec![message(user("hi")), calls()]));
    assert!(!interrupted(vec![message(user("hi")), calls(), message(tool_result("c", "out"))]));
    assert!(!interrupted(vec![message(user("hi")), message(assistant("done")), message(user("more"))]));
    // Its later turns, from this dove on, do.
    let started = EntryBody::Custom { custom_type: TURN_START.into(), data: json!(null) };
    assert!(interrupted(vec![message(user("hi")), calls(), started, message(user("more")), calls()]));
}

#[test]
fn branch_summaries_and_custom_messages_read_as_user_messages() {
    let branch = chain(vec![
        message(user("a")),
        EntryBody::BranchSummary { from_id: "x".into(), summary: "TRIED-ELSEWHERE\n\n".into() },
        EntryBody::BranchSummary { from_id: "x".into(), summary: "  ".into() },
        EntryBody::Label { target_id: "e0".into(), label: Some("mark".into()) },
        EntryBody::Custom { custom_type: "dove_image".into(), data: json!({}) },
        EntryBody::CustomMessage { custom_type: "dove_guard_correction".into(), content: "Stop that.\n".into() },
        EntryBody::CustomMessage { custom_type: "dove_guard_correction".into(), content: String::new() },
        message(assistant("b")),
    ]);
    let context = build_context(&branch);
    let texts: Vec<String> = context.messages.iter().map(text_of).collect();
    assert_eq!(texts.len(), 4);
    assert!(texts[1].contains("TRIED-ELSEWHERE") && texts[1] != "TRIED-ELSEWHERE", "{}", texts[1]);
    assert_eq!(texts[1], texts[1].trim_end());
    assert!(matches!(context.messages[1], Message::User(_)));
    assert_eq!(texts[2], "Stop that.");
    assert_eq!(context.model.as_deref(), Some("anthropic/claude-test"));
}
