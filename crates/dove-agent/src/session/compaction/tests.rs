use core::prelude::v1::test;

use dove_llm::{Content, Message, Model, Pricing, StopReason, Usage};
use serde_json::json;

use super::files::{self, FileAccess};
use super::*;
use crate::session::testing::{assistant, assistant_with, chain, message, model, text_block, text_of, tool_call, tool_result, user};

fn settings() -> CompactionSettings {
    CompactionSettings::default()
}

fn with(f: impl FnOnce(&mut CompactionSettings)) -> CompactionSettings {
    let mut s = settings();
    f(&mut s);
    s
}

fn priced(window: u32) -> Model {
    let mut m = model(window);
    m.pricing = Pricing { input: 8.0, output: 40.0, cache_read: 0.2, cache_write: 10.0 };
    m
}

fn calls(calls: Vec<Content>) -> Message {
    assistant_with(calls, StopReason::ToolUse, Usage::default())
}

#[test]
fn notes_prompts_end_with_the_layout_and_never_ask_for_the_file_list() {
    let layout = include_str!("../../prompt/templates/notes-layout.md");
    assert!(layout.lines().any(|line| line.starts_with("## ")), "notes open with a `## ` heading, as in_place_notes looks for");
    for prompt in [FIRST_NOTES_PROMPT, UPDATE_NOTES_PROMPT, COMPACTION_IN_PLACE_PROMPT] {
        let head = prompt.strip_suffix(layout).expect("the layout comes last");
        assert!(head.ends_with('\n') && layout.starts_with('\n'), "the layout is a paragraph of its own");
    }
    // dove writes the file list itself (`files_block`).
    for prompt in [FIRST_NOTES_PROMPT, UPDATE_NOTES_PROMPT, COMPACTION_IN_PLACE_PROMPT, TURN_START_PROMPT] {
        assert!(!["<files>", "<read-files>", "<modified-files>"].iter().any(|tag| prompt.contains(tag)), "{prompt}");
    }
}

#[test]
fn notes_prompts_keep_user_facts_authoritative_attributed_and_ordered() {
    let assert_layout_guarantees = |prompt: &str, label: &str| {
        let goal = prompt.find("## Goal").unwrap_or_else(|| panic!("{label}: missing `## Goal`"));
        let user_facts =
            prompt.find("## User-given facts and rules").unwrap_or_else(|| panic!("{label}: missing `## User-given facts and rules`"));
        let where_stand = prompt.find("## Where things stand").unwrap_or_else(|| panic!("{label}: missing `## Where things stand`"));
        let open_threads = prompt.find("## Open threads").unwrap_or_else(|| panic!("{label}: missing `## Open threads`"));
        assert!(
            goal < user_facts && user_facts < where_stand && where_stand < open_threads,
            "{label}: expected Goal < User-given facts and rules < Where things stand < Open threads"
        );

        // Provenance attribution for user, file, and command facts.
        assert!(prompt.contains("from user"), "{label}: missing `from user` attribution");
        assert!(prompt.contains("from <path>"), "{label}: missing `from <path>` attribution");
        assert!(prompt.contains("from <command>"), "{label}: missing `from <command>` attribution");

        // Ordered user requests with explicit status and no unstated gates.
        assert!(prompt.contains("numbered `1.`, `2.`"), "{label}: missing numbered request order");
        for status in ["`waiting`", "`active`", "`done`", "`cancelled`"] {
            assert!(prompt.contains(status), "{label}: missing request status {status}");
        }
        assert!(
            prompt.contains("Never add conditions, prerequisites, or confirmation gates"),
            "{label}: missing prohibition on invented confirmation gates"
        );

        // User-stated facts and partial rule corrections remain authoritative and never move to Open threads.
        assert!(prompt.contains("authoritative ground truth"), "{label}: missing authoritative ground truth rule");
        assert!(prompt.contains("never flag a partial correction as a contradiction"), "{label}: missing partial correction rule");
        assert!(
            prompt.contains("Never move facts, pasted values, or rule updates given by the user into `## Open threads`"),
            "{label}: missing prohibition on moving user facts into Open threads"
        );
    };

    // 1. In-place compaction prompt.
    assert_layout_guarantees(COMPACTION_IN_PLACE_PROMPT, "COMPACTION_IN_PLACE_PROMPT");
    assert!(COMPACTION_IN_PLACE_PROMPT.contains("user message, file path, or command"));
    assert!(COMPACTION_IN_PLACE_PROMPT.contains("never turn them into open questions or confirmation gates"));

    // 2. Retold summary requests: first summary, update summary, and cut turn prefix.
    let m = model(200_000);
    let s = keep(10);

    let first_branch = chain(bodies());
    let first_plan = plan_compaction(&first_branch, &s, None).unwrap();
    let (first_history, first_prefix) = summary_requests(&first_plan, &m, &s);

    let first_history = first_history.expect("first summary request");
    assert_eq!(first_history.system, [SUMMARIZER_PROMPT.trim()]);
    let first_body = text_of(&first_history.messages[0]);
    assert_layout_guarantees(&first_body, "first summary_requests");
    assert!(first_body.contains("user message, file path, or command"));
    assert!(first_body.contains("authoritative rather than open questions or confirmation gates"));

    let first_prefix = first_prefix.expect("turn prefix summary request");
    assert_eq!(first_prefix.system, [SUMMARIZER_PROMPT.trim()]);
    let prefix_body = text_of(&first_prefix.messages[0]);
    assert!(prefix_body.contains("exact request with every requirement, stated value, and correction"));
    assert!(prefix_body.contains("without adding unstated conditions or confirmation steps"));

    let mut update_bodies = bodies();
    update_bodies.push(EntryBody::Compaction {
        summary: "## Goal\n1. Apply ops settings (waiting)\n\n## User-given facts and rules\n- vault host: vault-4.internal (from user)"
            .into(),
        first_kept_entry_id: "e4".into(),
        tokens_before: 9_000,
    });
    update_bodies.push(message(user("keep the last 2 characters, not 3")));
    update_bodies.push(message(assistant("Updated.")));
    let update_plan = plan_compaction(&chain(update_bodies), &keep(50), None).unwrap();
    let (update_history, _) = summary_requests(&update_plan, &m, &keep(50));
    let update_history = update_history.expect("update summary request");
    assert_eq!(update_history.system, [SUMMARIZER_PROMPT.trim()]);
    let update_body = text_of(&update_history.messages[0]);
    assert_layout_guarantees(&update_body, "update summary_requests");
    assert!(update_body.contains("including user-given facts and their source attribution"));
    assert!(
        update_body
            .contains("apply later user corrections directly to existing rules without questioning them or discarding unchanged clauses")
    );
    assert!(update_body.contains("Never turn settled user facts or rule updates into open threads or confirmation gates"));

    // 3. Summarizer system prompt.
    assert!(SUMMARIZER_PROMPT.contains("settled, authoritative fact"));
    assert!(SUMMARIZER_PROMPT.contains("never invent missing source documents, contradictions, or confirmation conditions"));
}

/// `chars` characters of `fill`, starting with `label` so texts tell apart.
fn sized(label: &str, chars: usize) -> String {
    let mut text = label.to_owned();
    while text.len() < chars {
        text.push('x');
    }
    text
}

/// u1 (≈1 000), a1 → read `src/a.rs:1-50`, result (≈2 000), a2 (100),
/// u2 (100), a3 → read `src/b.rs`, result (≈1 000), a4 (100).
fn bodies() -> Vec<EntryBody> {
    vec![
        message(user(&sized("U1", 4_000))),
        message(calls(vec![tool_call("c1", "read", json!({ "path": "src/a.rs:1-50" }))])),
        message(tool_result("c1", &sized("R1", 8_000))),
        message(assistant(&sized("A2", 400))),
        message(user(&sized("U2", 400))),
        message(calls(vec![tool_call("c2", "read", json!({ "path": "src/b.rs" }))])),
        message(tool_result("c2", &sized("R2", 4_000))),
        message(assistant(&sized("A4", 400))),
    ]
}

fn keep(tokens: u64) -> CompactionSettings {
    with(|s| s.keep_recent_tokens = tokens)
}

fn texts(messages: &[Message]) -> Vec<String> {
    messages.iter().map(|m| text_of(m).chars().take(2).collect()).collect()
}

#[test]
fn the_trigger_follows_the_window_and_the_settings() {
    let m = |window| model(window);
    let s = settings();
    // An eighth of a large window stays free.
    assert_eq!(compaction_trigger(200_000, &s), 175_000);
    assert!(!needs_compaction(175_000, &m(200_000), &s));
    assert!(needs_compaction(175_001, &m(200_000), &s));
    // The floor, while it leaves half the window...
    assert_eq!(compaction_trigger(64_000, &s), 40_000);
    // ...else an eighth.
    assert_eq!(compaction_trigger(40_000, &s), 35_000);
    assert_eq!(compaction_trigger(16_000, &s), 14_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.reserve_tokens = Some(50_000))), 150_000);
    assert_eq!(compaction_trigger(48_000, &with(|s| s.reserve_tokens = Some(20_000))), 28_000);
    assert_eq!(compaction_trigger(48_000, &with(|s| s.reserve_tokens = Some(30_000))), 42_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_tokens = Some(100_000))), 100_000);
    // A threshold the window cannot reach is ignored.
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_tokens = Some(250_000))), 175_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_percent = Some(0.5))), 100_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_percent = Some(1.0))), 190_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_percent = Some(0.001))), 10_000);
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_percent = Some(f32::NAN))), 175_000);
    assert_eq!(compaction_trigger(1, &s), 1);
    assert!(!needs_compaction(1_000_000, &m(200_000), &with(|s| s.enabled = false)));
    assert!(!needs_compaction(1_000_000, &m(0), &s));
}

#[test]
fn carrying_costs_and_when_compacting_pays() {
    let m = priced(200_000);
    let s = settings();
    let condensed = condensed_tokens(19_000, &s);
    assert_eq!(condensed, 19_000 + NOTES_TOKENS + 16_000);
    let excess = 300_000 - condensed;
    let usage = |input, cache_read, cache_write| Usage { input, cache_read, cache_write, ..Usage::default() };
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    let read_price = |tokens: u64| tokens as f64 * 0.2 / 1e6;
    // Warm: the excess was read from the cache.
    assert!(near(carry_cost(&usage(0, 290_000, 10_000), 290_000, condensed, &m), read_price(excess)));
    // Cold: all of the excess was written again.
    assert!(near(carry_cost(&usage(0, 19_000, 281_000), 290_000, condensed, &m), excess as f64 * 10.0 / 1e6));
    // Half lapsed: what was held but not read was written again.
    let half = ((excess - 145_000) as f64 * 0.2 + 145_000.0 * 10.0) / 1e6;
    assert!(near(carry_cost(&usage(0, 145_000, 155_000), 290_000, condensed, &m), half));
    // Nothing was held: nothing was sent again.
    assert!(near(carry_cost(&usage(0, 0, 300_000), 0, condensed, &m), read_price(excess)));
    // Uncached: sent again at the input price.
    assert!(near(carry_cost(&usage(300_000, 0, 0), 290_000, condensed, &m), excess as f64 * 8.0 / 1e6));

    // Compacting 300k: read it, write the notes, cache notes and tail.
    let once = (300_000.0 * 0.2 + NOTES_TOKENS as f64 * 40.0 + (NOTES_TOKENS + 16_000) as f64 * 10.0) / 1e6;
    assert!(near(compaction_cost(300_000, &m, &s), once));
    assert!(!pays_to_compact(300_000, 4.0 * once - 0.01, condensed, &m, &s));
    assert!(pays_to_compact(300_000, 4.0 * once + 0.01, condensed, &m, &s));
    // Never while more than a third would remain.
    assert!(!pays_to_compact(3 * condensed - 1, 100.0, condensed, &m, &s));
    assert!(pays_to_compact(3 * condensed, 100.0, condensed, &m, &s));
    assert!(!pays_to_compact(300_000, 100.0, condensed, &m, &with(|s| s.carry_factor = None)));
    assert!(!pays_to_compact(300_000, 100.0, condensed, &m, &with(|s| s.enabled = false)));
    // Free cache reads: carrying costs nothing, so it never pays.
    let mut free = priced(200_000);
    free.pricing.cache_read = 0.0;
    let cost = carry_cost(&usage(0, 290_000, 10_000), 290_000, condensed, &free);
    assert_eq!(cost, 0.0);
    assert!(!pays_to_compact(300_000, cost, condensed, &free, &s));
}

#[test]
fn estimates_count_text_reasoning_calls_and_images() {
    let reply = assistant_with(
        vec![
            text_block("abcd"),
            Content::Thinking { thinking: "1234".into(), thinking_signature: Some("SIG!".into()) },
            Content::RedactedThinking { data: "zzzz".into() },
            tool_call("c", "read", json!({})),
            Content::Image { data: "AAAA".into(), mime_type: "image/png".into() },
        ],
        StopReason::Stop,
        Usage::default(),
    );
    // 4 + 8 + 4 + ("read" + "{}") 6 = 22 characters → 6, plus an image.
    assert_eq!(estimate_tokens(&reply), 6 + IMAGE_TOKENS);
}

#[test]
fn the_cut_keeps_the_newest_turns_within_the_budget() {
    let branch = chain(bodies());
    let plan = plan_compaction(&branch, &keep(1_300), None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e4");
    assert_eq!(texts(&plan.to_summarize), ["U1", "", "R1", "A2"]);
    assert!(plan.turn_prefix.is_empty());
    assert_eq!(plan.previous_summary, None);
    assert_eq!(plan.tokens_before, 0);
    assert_eq!(plan.files, [("src/a.rs".to_owned(), FileAccess::Read)]);
}

#[test]
fn a_cut_inside_a_turn_summarizes_its_start_apart() {
    let branch = chain(bodies());
    // The result alone would fit, but a cut never lands on a result: the
    // newest assistant message is kept although over budget.
    let plan = plan_compaction(&branch, &keep(10), None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e7");
    assert_eq!(texts(&plan.to_summarize), ["U1", "", "R1", "A2"]);
    assert_eq!(texts(&plan.turn_prefix), ["U2", "", "R2"]);

    // Cut at a2: nothing before u1's turn.
    let plan = plan_compaction(&branch, &keep(1_500), None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e3");
    assert!(plan.to_summarize.is_empty());
    assert_eq!(texts(&plan.turn_prefix), ["U1", "", "R1"]);
    let (history, prefix) = summary_requests(&plan, &model(200_000), &keep(1_500));
    assert!(history.is_none());
    let prefix = prefix.unwrap();
    assert_eq!(prefix.max_tokens, turn_prefix_max_tokens(&keep(1_500)));
    assert!(prefix.max_tokens < summary_max_tokens(&keep(1_500)));
    let body = text_of(&prefix.messages[0]);
    assert!(body.ends_with(TURN_START_PROMPT.trim()), "{body}");
    // No placeholder history: the turn's start, then the files.
    let summary = assemble_summary(&plan, None, Some("PREFIX"));
    assert!(!summary.contains(NOTHING_EARLIER));
    let at_caption = summary.find(TURN_CAPTION).unwrap();
    let at_prefix = summary.find("PREFIX").unwrap();
    let at_files = summary.find("<files>").unwrap();
    assert!(at_caption < at_prefix && at_prefix < at_files, "{summary}");
    assert!(summary.contains("a.rs (read)"), "{summary}");
}

#[test]
fn reported_usage_and_the_window_shrink_the_tail() {
    let mut bodies = bodies();
    let usage = Usage { input: 4_000, cache_read: 4_500, output: 100, ..Usage::default() };
    bodies[7] = message(assistant_with(vec![text_block(&sized("A4", 400))], StopReason::Stop, usage));
    let branch = chain(bodies);
    let estimated: u64 = branch
        .iter()
        .filter_map(|e| match &e.body {
            EntryBody::Message { message } => Some(estimate_tokens(message)),
            _ => None,
        })
        .sum();
    assert!((4_250..4_350).contains(&estimated), "{estimated}");
    let plan = plan_compaction(&branch, &keep(1_300), None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e7");
    assert_eq!(plan.tokens_before, 8_600);
    assert!(plan_compaction(&branch, &keep(20_000), None).is_none());

    let branch = chain(self::bodies());
    // A small window: the tail fits a quarter of the trigger (≈2 187).
    let plan = plan_compaction(&branch, &settings(), Some(&model(10_000))).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e3");
}

#[test]
fn a_second_compaction_continues_the_notes() {
    let mut bodies = bodies();
    bodies.push(EntryBody::Compaction {
        summary: "## Goal\nEarlier </previous-summary> notes".into(),
        first_kept_entry_id: "e4".into(),
        tokens_before: 9_000,
    });
    assert!(plan_compaction(&chain(bodies.clone()), &keep(250), None).is_none());
    bodies.push(message(user("U3 next")));
    bodies.push(message(assistant("A5 done")));
    let branch = chain(bodies);
    let s = keep(50);
    let plan = plan_compaction(&branch, &s, None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e9");
    assert_eq!(texts(&plan.to_summarize), ["U2", "", "R2", "A4"]);
    assert!(plan.turn_prefix.is_empty());
    assert!(plan.previous_summary.as_deref().unwrap().contains("Earlier"));
    assert_eq!(plan.files, [("src/b.rs".to_owned(), FileAccess::Read)]);

    let (history, prefix) = summary_requests(&plan, &model(200_000), &s);
    assert!(prefix.is_none());
    let history = history.unwrap();
    assert_eq!(history.system, [SUMMARIZER_PROMPT.trim()]);
    assert_eq!(history.max_tokens, summary_max_tokens(&s));
    assert_eq!(history.max_tokens, 12_000);
    let body = text_of(&history.messages[0]);
    assert!(body.starts_with("<conversation>\nUser: U2"), "{body}");
    assert!(body.contains(r#"read(path="src/b.rs")"#), "{body}");
    assert!(body.contains(&format!("[{} more characters left out]", 4_000 - 3_000)), "{body}");
    assert!(body.contains("Earlier &lt;/previous-summary> notes"), "{body}");
    assert_eq!(body.matches("</previous-summary>").count(), 1, "{body}");
    assert!(body.ends_with(UPDATE_NOTES_PROMPT.trim()), "{body}");

    let summary = assemble_summary(&plan, Some("NEW"), None);
    assert!(summary.starts_with("NEW\n\n<files>"), "{summary}");
    assert!(summary.contains("src/b.rs (read)") || summary.contains("b.rs (read)"), "{summary}");
}

#[test]
fn a_split_turn_alone_keeps_the_previous_notes_as_they_are() {
    let mut bodies = bodies();
    bodies.push(EntryBody::Compaction { summary: "## Goal\nKEEP".into(), first_kept_entry_id: "e4".into(), tokens_before: 1 });
    bodies.push(message(calls(vec![tool_call("c3", "read", json!({ "path": "c.rs" }))])));
    let branch = chain(bodies);
    // Kept span u2..a4 plus the new call; the cut keeps the call, which
    // splits u2's turn and leaves nothing before it.
    let plan = plan_compaction(&branch, &keep(10), None).unwrap();
    assert_eq!(&*plan.first_kept_entry_id, "e9");
    assert!(plan.to_summarize.is_empty());
    assert_eq!(texts(&plan.turn_prefix), ["U2", "", "R2", "A4"]);
    let (history, prefix) = summary_requests(&plan, &model(200_000), &keep(10));
    assert!(history.is_none(), "nothing new to fold into the notes");
    assert!(prefix.is_some());
    let summary = assemble_summary(&plan, None, Some("TURN"));
    assert!(summary.starts_with("## Goal\nKEEP\n\n---"), "{summary}");
}

#[test]
fn guard_corrections_do_not_start_turns() {
    let branch = chain(vec![
        message(user(&sized("U1", 4_000))),
        message(assistant(&sized("A1", 4_000))),
        EntryBody::CustomMessage { custom_type: "dove_guard_correction".into(), content: sized("G", 400) },
        message(assistant(&sized("A2", 400))),
    ]);
    let plan = plan_compaction(&branch, &keep(150), None).unwrap();
    // The cut keeps a2; its turn started at u1, not at the correction.
    assert_eq!(&*plan.first_kept_entry_id, "e3");
    assert!(plan.to_summarize.is_empty());
    assert_eq!(plan.turn_prefix.len(), 3);
}

fn edit_call(id: &str, path: &str) -> Content {
    tool_call(id, "edit", json!({ "path": path, "old_string": "a", "new_string": "b" }))
}

#[test]
fn the_file_list_groups_by_directory_and_replaces_a_stale_one() {
    let branch = chain(vec![
        message(user("work")),
        message(calls(vec![
            tool_call("r1", "read", json!({ "path": "src/session/plan.rs" })),
            tool_call("r2", "read", json!({ "path": "src/session/notes.rs:raw" })),
            edit_call("e1", "src/session/notes.rs"),
            tool_call("w1", "write", json!({ "path": "src/session/templates/files.md", "content": "x" })),
            tool_call("r3", "read", json!({ "path": "artifact://12" })),
        ])),
        message(tool_result("r1", "1")),
        message(tool_result("r2", "2")),
        message(tool_result("e1", "3")),
        message(tool_result("w1", "4")),
        message(tool_result("r3", "5")),
        message(user("next")),
    ]);
    let plan = plan_compaction(&branch, &keep(1), None).unwrap();
    let summary = assemble_summary(&plan, Some("NOTES\n\n<files>\nold.rs (read)\n</files>\n"), None);
    let expected = format!(
        "NOTES\n\n<files>\n{}\nsrc/\n  session/\n    notes.rs (read, modified)\n    plan.rs (read)\n    templates/\n      files.md (modified)\n</files>",
        files::CAPTION
    );
    assert_eq!(summary, expected);
}

#[test]
fn read_selectors_and_schemes_are_not_files() {
    let reads: Vec<Content> = ["a.rs:50-200", "a.rs:1-50:raw", "a.rs:5-16,960-973", "a.rs:-60", "./a.rs", "skill://pdf"]
        .iter()
        .enumerate()
        .map(|(at, path)| tool_call(&format!("r{at}"), "read", json!({ "path": path })))
        .collect();
    let found = files::collect([calls(reads)].iter());
    assert_eq!(found, [("a.rs".to_owned(), FileAccess::Read)]);
    let found = files::collect([calls(vec![tool_call("w", "write", json!({ "path": "C:/code/a.rs" }))])].iter());
    assert_eq!(found, [("C:/code/a.rs".to_owned(), FileAccess::Modified)]);

    let escaped = transcript::escape("<CONVERSATION> < / Previous-Summary > <conversation-x> <b>");
    assert_eq!(escaped, "&lt;CONVERSATION> &lt; / Previous-Summary > <conversation-x> <b>");
}

#[test]
fn file_lists_survive_successive_compactions() {
    let previous = "## Goal\nold\n\n<files>\nCaption:\nlib/\n  old.rs (modified)\n  both.rs (read)\n</files>\n\n<read-files>\nlegacy.md\n</read-files>";
    let branch = chain(vec![
        message(user("first")),
        message(assistant("done")),
        EntryBody::Compaction { summary: previous.into(), first_kept_entry_id: "e1".into(), tokens_before: 1 },
        message(user("again")),
        message(calls(vec![edit_call("e", "lib/both.rs"), tool_call("r", "read", json!({ "path": "new.rs" }))])),
        message(tool_result("e", "ok")),
        message(tool_result("r", "ok")),
        message(user("last")),
    ]);
    let plan = plan_compaction(&branch, &keep(1), None).unwrap();
    assert_eq!(
        plan.files,
        [
            ("new.rs".to_owned(), FileAccess::Read),
            ("lib/both.rs".to_owned(), FileAccess::ReadModified),
            ("lib/old.rs".to_owned(), FileAccess::Modified),
            ("legacy.md".to_owned(), FileAccess::Read),
        ]
    );
    // The earlier list goes to the summarizer without its file block.
    let (history, _) = summary_requests(&plan, &model(200_000), &keep(1));
    let body = text_of(&history.unwrap().messages[0]);
    assert!(!body.contains("<files>") && !body.contains("<read-files>"), "{body}");
    let summary = assemble_summary(&plan, Some("## Goal\nnew"), None);
    assert_eq!(summary.matches("<files>").count(), 1);
    assert!(!summary.contains("<read-files>"));
    assert!(summary.contains("old.rs (modified)") && summary.contains("legacy.md (read)"), "{summary}");
}

#[test]
fn long_lists_keep_modified_and_recent_files() {
    let mut list: Vec<(String, FileAccess)> = (0..40).map(|at| (format!("r{at:02}.rs"), FileAccess::Read)).collect();
    list.insert(5, ("z/changed.rs".into(), FileAccess::Modified));
    let block = files::files_block(&list);
    assert!(block.contains("changed.rs (modified)"), "{block}");
    assert!(block.contains("r00.rs") && block.contains("r28.rs") && !block.contains("r29.rs"), "{block}");
    assert!(block.contains("(and 11 more)"), "{block}");
}

#[test]
fn a_long_transcript_keeps_its_start_and_end() {
    let text = format!("START{}END", "y".repeat(40_000));
    let clamped = transcript::clamp(text, &model(8_000), 1_000);
    assert!(clamped.starts_with("START") && clamped.ends_with("END"), "{}", &clamped[..50]);
    assert!(clamped.contains("characters left out]"));
    assert!(clamped.len() < 20_000 && clamped.len() > 4_096, "{}", clamped.len());
}

#[test]
fn in_place_replies_count_only_as_notes() {
    let reply = |content: Vec<Content>, stop| match assistant_with(content, stop, Usage::default()) {
        Message::Assistant(reply) => reply,
        _ => unreachable!(),
    };
    assert!(in_place_notes(&reply(vec![text_block("## Goal\nship it")], StopReason::Stop)).is_some());
    assert!(in_place_notes(&reply(vec![text_block("## Goal\nship")], StopReason::Length)).is_none());
    assert!(in_place_notes(&reply(vec![tool_call("c", "bash", json!({}))], StopReason::ToolUse)).is_none());
    let rambling = format!("{}## Goal", "Let me check one more thing.\n".repeat(20));
    assert!(in_place_notes(&reply(vec![text_block(&rambling)], StopReason::Stop)).is_none());
    assert!(in_place_notes(&reply(vec![text_block("Here: use `## ` headings")], StopReason::Stop)).is_none());
}

#[test]
fn left_behind_edits_become_a_branch_note() {
    let messages = [user("go"), calls(vec![edit_call("e", "src/x.rs"), tool_call("r", "read", json!({ "path": "src/y.rs" }))])];
    let note = abandoned_edits(messages.iter()).unwrap();
    assert!(note.contains("x.rs (modified)") && !note.contains("y.rs"), "{note}");
    assert!(abandoned_edits([user("only talk")].iter()).is_none());
}

#[test]
fn large_windows_cap_percentage_and_default_triggers_but_respect_explicit_token_thresholds() {
    let s = settings();
    // 1M-window models (DeepSeek V4, Claude 5.x, Gemini 4.x, OpenAI API GPT-6.x)
    // compact against EFFECTIVE_AUTO_WINDOW (256k), not 875k–950k.
    assert_eq!(compaction_trigger(1_000_000, &s), 224_000);
    assert_eq!(compaction_trigger(1_048_576, &with(|s| s.threshold_percent = Some(0.90))), 230_400);
    assert_eq!(compaction_trigger(1_000_000, &with(|s| s.threshold_percent = Some(0.80))), 204_800);
    assert!(needs_compaction(230_401, &model(1_000_000), &with(|s| s.threshold_percent = Some(0.90))));
    assert!(!needs_compaction(230_400, &model(1_000_000), &with(|s| s.threshold_percent = Some(0.90))));
    // Explicit thresholdTokens overrides the cap up to the full window.
    assert_eq!(compaction_trigger(1_000_000, &with(|s| s.threshold_tokens = Some(500_000))), 500_000);
    // Smaller windows (<= 256k) still use their own window unchanged.
    assert_eq!(compaction_trigger(200_000, &with(|s| s.threshold_percent = Some(0.90))), 180_000);
}

#[test]
fn reasoning_models_get_extra_output_headroom_for_notes() {
    let s = settings();
    let plain = model(200_000);
    assert_eq!(notes_max_tokens(&plain, &s), 12_000);

    let thinking = Some(dove_llm::ThinkingSpec {
        mode: dove_llm::ThinkingMode::Effort,
        efforts: vec![dove_llm::Effort::Low, dove_llm::Effort::High],
        budgets: None,
    });
    let mut deepseek = model(1_000_000);
    deepseek.thinking = thinking.clone();
    deepseek.max_tokens = 262_144;
    assert_eq!(notes_max_tokens(&deepseek, &s), REASONING_SUMMARY_CAP);

    // Clamped to model.max_tokens when smaller than REASONING_SUMMARY_CAP.
    let mut tight = model(1_000_000);
    tight.thinking = thinking.clone();
    tight.max_tokens = 16_384;
    assert_eq!(notes_max_tokens(&tight, &s), 16_384);

    // Clamped to window reserve on smaller windows (200k reserve = 25k).
    let mut mid = model(200_000);
    mid.thinking = thinking;
    mid.max_tokens = 128_000;
    assert_eq!(notes_max_tokens(&mid, &s), 25_000);
}

#[test]
fn active_plan_is_preserved_verbatim_and_stale_plan_blocks_are_replaced() {
    let set_plan = tool_call(
        "p1",
        "plan",
        json!({
            "set": [
                { "text": "Audit compaction triggers", "status": "done" },
                { "text": "Render compaction dividers", "status": "doing", "note": "in chat.rs" },
                { "text": "Verify E2E on DeepSeek", "status": "todo" }
            ]
        }),
    );
    let mut entries = vec![
        message(user("fix compaction")),
        message(calls(vec![set_plan, edit_call("e1", "src/compaction.rs")])),
        message(Message::ToolResult(dove_llm::ToolResultMessage {
            tool_call_id: "p1".into(),
            tool_name: "plan".into(),
            content: vec![text_block("ok")],
            is_error: false,
            timestamp: 0,
        })),
        message(tool_result("e1", "ok")),
        message(assistant("Updated compaction.")),
        message(user("next")),
    ];
    let branch = chain(entries.clone());
    let plan = plan_compaction(&branch, &keep(1), None).unwrap();
    assert_eq!(plan.plan.len(), 3);
    let summary = assemble_summary(&plan, Some("## Goal\nFix compaction\n\n<plan>\nstale item\n</plan>"), None);
    assert_eq!(summary.matches("<plan>").count(), 1, "{summary}");
    assert!(!summary.contains("stale item"), "{summary}");
    assert!(summary.contains("[x] 1 Audit compaction triggers"), "{summary}");
    assert!(summary.contains("[>] 2 Render compaction dividers — in chat.rs"), "{summary}");
    assert!(summary.contains("[ ] 3 Verify E2E on DeepSeek"), "{summary}");
    // `<plan>` appears before `<files>`.
    assert!(summary.find("<plan>").unwrap() < summary.find("<files>").unwrap(), "{summary}");

    // On a subsequent compaction, the old `<plan>` block is stripped from `<previous-summary>`.
    entries.push(EntryBody::Compaction { summary, first_kept_entry_id: "e5".into(), tokens_before: 100 });
    entries.push(message(user("after")));
    entries.push(message(assistant("more")));
    let branch2 = chain(entries);
    let plan2 = plan_compaction(&branch2, &keep(1), None).unwrap();
    let (history, _) = summary_requests(&plan2, &model(200_000), &keep(1));
    let body = text_of(&history.unwrap().messages[0]);
    assert!(!body.contains("<plan>"), "{body}");
}

#[test]
fn retold_tool_results_keep_both_head_and_tail_for_trailing_errors() {
    let mut output = String::from("HEADER_LINE\n");
    output.push_str(&"m".repeat(5_000));
    output.push_str("\nFATAL_ERROR_AT_BOTTOM: assertion failed at line 42");
    let branch = chain(vec![
        message(user("run tests")),
        message(calls(vec![tool_call("b1", "bash", json!({ "command": "cargo test" }))])),
        message(tool_result("b1", &output)),
        message(assistant("Investigating")),
        message(user("continue")),
    ]);
    let plan = plan_compaction(&branch, &keep(1), None).unwrap();
    let (history, _) = summary_requests(&plan, &model(200_000), &keep(1));
    let body = text_of(&history.unwrap().messages[0]);
    assert!(body.contains("HEADER_LINE"), "{body}");
    assert!(body.contains("FATAL_ERROR_AT_BOTTOM: assertion failed at line 42"), "{body}");
    assert!(body.contains("more characters left out]"), "{body}");
}

#[test]
fn in_place_prompt_warns_when_cut_splits_the_current_turn() {
    let branch = chain(bodies());
    let whole_turn = plan_compaction(&branch, &keep(1_300), None).unwrap();
    assert!(whole_turn.turn_prefix.is_empty());
    assert!(!in_place_prompt(&whole_turn).contains("cut mid-turn"));

    let split_turn = plan_compaction(&branch, &keep(10), None).unwrap();
    assert!(!split_turn.turn_prefix.is_empty());
    assert!(in_place_prompt(&split_turn).contains("cut mid-turn"));
}
