//! Tests of the review model: every transition, the messages, anchors
//! through edits, applying a suggestion, findings, the views' queries and
//! the saved form.

use core::prelude::v1::test;

use dove_diff::{Diff, DiffOptions};

use crate::*;

const PATH: &str = "crates/dove-git/src/gutter.rs";

fn worker() -> Agent {
    Agent::new("session-1", "Worker")
}

fn reviewer() -> Agent {
    Agent::new("session-2", "Reviewer")
}

/// A file of `count` lines, "line 1" to "line N", so a line's text says its
/// number as people count it.
fn file(count: usize) -> String {
    (1..=count).map(|line| format!("line {line}\n")).collect()
}

/// A review with a draft thread `id` on `lines` of `text` (path [`PATH`]),
/// addressed to the worker, saying `body`.
fn draft(review: &mut Review, id: u64, text: &str, lines: std::ops::Range<usize>, body: &str) -> ThreadId {
    let id = ThreadId(id);
    review.start_draft(id, Anchor::capture(PATH, Side::New, lines, text, 1), worker(), Timestamp(1_000)).unwrap();
    review.edit_body(id, body).unwrap();
    id
}

/// A review holding one thread, in `state`, reached the way a user and an
/// agent would reach it. The thread is on line 5 of a ten-line file.
fn in_state(state: ThreadState) -> (Review, ThreadId, String) {
    let text = file(10);
    let mut review = Review::new();
    if matches!(state, ThreadState::Finding | ThreadState::Dismissed) {
        let issue =
            Issue { path: format!("{PATH}:5"), severity: Severity::Major, problem: "Starves.".into(), fix: "Add a max wait.".into() };
        let ids = review.import_findings(&[issue], &reviewer(), ThreadId(1), Timestamp(1_000), 1, |_| Some(text.as_str())).unwrap();
        if state == ThreadState::Dismissed {
            review.dismiss(ids[0]).unwrap();
        }
        return (review, ids[0], text);
    }
    let id = draft(&mut review, 1, &text, 4..5, "Add a max wait.");
    review.set_suggestion(id, Some("line five".into())).unwrap();
    let steps: &[ThreadState] = match state {
        ThreadState::Draft => &[],
        ThreadState::Pending => &[ThreadState::Pending],
        ThreadState::Open => &[ThreadState::Open],
        ThreadState::Working => &[ThreadState::Open, ThreadState::Working],
        ThreadState::ToCheck => &[ThreadState::Open, ThreadState::Working, ThreadState::ToCheck],
        ThreadState::Resolved => &[ThreadState::Open, ThreadState::Working, ThreadState::ToCheck, ThreadState::Resolved],
        ThreadState::Applied => &[ThreadState::Applied],
        ThreadState::Finding | ThreadState::Dismissed => unreachable!(),
    };
    for step in steps {
        match step {
            ThreadState::Pending => _ = review.add_to_review(id).unwrap(),
            ThreadState::Open => _ = review.send_now(id).unwrap(),
            ThreadState::Working => _ = review.agent_started(id).unwrap(),
            ThreadState::ToCheck => _ = review.agent_replied(id, &worker(), "Done.", Timestamp(2_000), &[2]).unwrap(),
            ThreadState::Resolved => _ = review.resolve(id).unwrap(),
            ThreadState::Applied => _ = review.apply_suggestion(id, &text, 2).unwrap(),
            _ => unreachable!(),
        }
    }
    assert_eq!(review.thread(id).unwrap().state, state);
    (review, id, text)
}

const STATES: [ThreadState; 9] = [
    ThreadState::Draft,
    ThreadState::Pending,
    ThreadState::Open,
    ThreadState::Working,
    ThreadState::ToCheck,
    ThreadState::Resolved,
    ThreadState::Dismissed,
    ThreadState::Applied,
    ThreadState::Finding,
];

/// An action of the section 3 table, reduced to the state it leaves the
/// thread in. `None` when the thread is gone (discard).
type Action = fn(&mut Review, ThreadId, &str) -> Result<Option<ThreadState>, Refused>;

/// A row of the table: the action's name, the action, and every (from, to)
/// it is allowed for.
type Row = (&'static str, Action, &'static [(ThreadState, ThreadState)]);

fn to(transition: Transition) -> Option<ThreadState> {
    Some(transition.to)
}

fn sent(sent: Sent) -> Option<ThreadState> {
    assert_eq!(sent.messages.len(), 1);
    Some(sent.transitions[0].to)
}

#[test]
fn every_transition_is_allowed_from_its_states_and_refused_from_the_rest() {
    use ThreadState::*;
    // Each action with every (from, to) the table allows. Any state not
    // listed must refuse the action and leave the review untouched.
    let table: &[Row] = &[
        ("Enter: add to review", |review, id, _| review.add_to_review(id).map(to), &[(Draft, Pending)]),
        ("Ctrl Enter: send now", |review, id, _| review.send_now(id).map(sent), &[(Draft, Open), (Pending, Open)]),
        ("Esc: keep the draft", |review, id, _| review.keep_draft(id).map(to), &[(Draft, Draft)]),
        ("Continue", |review, id, _| review.continue_draft(id).map(to), &[(Draft, Draft)]),
        ("Discard", |review, id, _| review.discard(id).map(|_| None), &[(Draft, Draft), (Pending, Pending)]),
        ("the agent starts", |review, id, _| review.agent_started(id).map(to), &[(Open, Working)]),
        (
            "the agent replies",
            |review, id, _| review.agent_replied(id, &worker(), "Fixed.", Timestamp(3_000), &[3]).map(to),
            &[(Open, ToCheck), (Working, ToCheck), (ToCheck, ToCheck)],
        ),
        ("Stop", |review, id, _| review.stop(id).map(to), &[(Working, Open)]),
        ("Resolve", |review, id, _| review.resolve(id).map(to), &[(ToCheck, Resolved)]),
        ("Alt R: reopen", |review, id, _| review.reopen(id).map(to), &[(Resolved, ToCheck), (Dismissed, Finding)]),
        (
            "the user replies or adds to the thread",
            |review, id, _| review.reply(id, "Still wrong.", Timestamp(4_000)).map(sent),
            &[(Open, Open), (Working, Working), (ToCheck, Open)],
        ),
        ("Send to Worker", |review, id, _| review.send_finding(id, worker()).map(sent), &[(Finding, Open)]),
        ("Add to review (finding)", |review, id, _| review.add_finding_to_review(id, worker()).map(to), &[(Finding, Pending)]),
        ("Dismiss", |review, id, _| review.dismiss(id).map(to), &[(Finding, Dismissed)]),
        (
            "Apply",
            |review, id, text| review.apply_suggestion(id, text, 9).map(|applied| to(applied.transition)),
            &[(Draft, Applied), (Pending, Applied), (Open, Applied)],
        ),
        ("Take out of the review", |review, id, _| review.remove_from_review(id).map(to), &[(Pending, Draft)]),
    ];
    for (name, action, allowed) in table {
        for from in STATES {
            let (mut review, id, text) = in_state(from);
            let before = review.clone();
            let result = action(&mut review, id, &text);
            match allowed.iter().find(|(state, _)| *state == from) {
                Some((_, expected)) => {
                    let reached = result.unwrap_or_else(|refused| panic!("{name} from {from:?} was refused: {refused}"));
                    if *name == "Discard" {
                        assert_eq!((reached, review.thread(id)), (None, None));
                    } else {
                        assert_eq!(reached, Some(*expected), "{name} from {from:?}");
                        assert_eq!(review.thread(id).unwrap().state, *expected, "{name} from {from:?}");
                    }
                }
                None => {
                    let refused = result.expect_err(&format!("{name} from {from:?} should be refused"));
                    assert!(!refused.to_string().is_empty());
                    assert_eq!(review, before, "{name} from {from:?} was refused but changed the review");
                }
            }
        }
    }
}

#[test]
fn undo_returns_an_applied_thread_to_the_state_it_came_from() {
    for from in [ThreadState::Draft, ThreadState::Pending, ThreadState::Open] {
        let (mut review, id, text) = in_state(from);
        let applied = review.apply_suggestion(id, &text, 2).unwrap();
        let undone = review.undo_apply(id, &applied.text, 3).unwrap();
        assert_eq!((undone.transition.from, undone.transition.to), (ThreadState::Applied, from));
        assert_eq!(undone.text, text);
    }
    // Undo is refused from every state but applied.
    for from in STATES.into_iter().filter(|state| *state != ThreadState::Applied) {
        let (mut review, id, text) = in_state(from);
        let before = review.clone();
        assert!(matches!(review.undo_apply(id, &text, 3), Err(Refused::WrongState { .. })), "undo from {from:?}");
        assert_eq!(review, before);
    }
}

#[test]
fn refusals_say_why() {
    let (mut review, id, text) = in_state(ThreadState::Working);
    assert_eq!(review.apply_suggestion(id, &text, 2), Err(Refused::AgentWorking(id)));
    assert_eq!(review.resolve(id).unwrap_err().to_string(), "cannot resolve: t1 is working");
    assert_eq!(review.agent_started(ThreadId(99)), Err(Refused::NoSuchThread(ThreadId(99))));
    assert_eq!(
        review.start_draft(id, Anchor::capture(PATH, Side::New, 0..1, &text, 1), worker(), Timestamp(0)),
        Err(Refused::DuplicateThread(id))
    );

    // An empty comment cannot be added or sent; a suggestion alone can.
    let mut review = Review::new();
    let empty = draft(&mut review, 1, &text, 0..1, "  ");
    assert_eq!(review.add_to_review(empty), Err(Refused::EmptyComment(empty)));
    assert_eq!(review.send_now(empty), Err(Refused::EmptyComment(empty)));
    review.set_suggestion(empty, Some("line one".into())).unwrap();
    assert!(review.add_to_review(empty).is_ok());
    assert_eq!(review.send_review(false).map(|sent| sent.messages.len()), Ok(1));
    assert_eq!(review.send_review(false), Err(Refused::NothingPending));

    // A reply needs words, and a sent comment is no longer edited.
    let (mut review, id, _) = in_state(ThreadState::ToCheck);
    assert_eq!(review.reply(id, " ", Timestamp(0)), Err(Refused::EmptyComment(id)));
    assert!(matches!(review.edit_body(id, "changed my mind"), Err(Refused::WrongState { .. })));
    // A finding's words are the reviewer's, also once it is pending.
    let (mut review, id, _) = in_state(ThreadState::Finding);
    review.add_finding_to_review(id, worker()).unwrap();
    assert_eq!(review.edit_body(id, "mine now"), Err(Refused::NotYourComment(id)));
    assert_eq!(review.discard(id), Err(Refused::NotYourComment(id)));
    assert_eq!(review.remove_from_review(id).map(|transition| transition.to), Ok(ThreadState::Finding));
}

#[test]
fn a_kept_draft_is_still_a_draft_until_continued_or_discarded() {
    let (mut review, id, _) = in_state(ThreadState::Draft);
    review.keep_draft(id).unwrap();
    assert!(review.thread(id).unwrap().kept);
    assert_eq!(review.thread(id).unwrap().marker(), Marker::Draft);
    review.continue_draft(id).unwrap();
    assert!(!review.thread(id).unwrap().kept);
    review.keep_draft(id).unwrap();
    // Adding a kept draft to the review opens it up again.
    review.add_to_review(id).unwrap();
    assert!(!review.thread(id).unwrap().kept);
    let removed = review.discard(id).unwrap();
    assert_eq!(removed.id, id);
    assert!(review.threads().is_empty());
}

#[test]
fn only_the_user_resolves_and_other_agents_may_comment() {
    let (mut review, id, _) = in_state(ThreadState::ToCheck);
    // A reviewer says it looks fixed: the thread stays "to check".
    let transition = review.agent_replied(id, &reviewer(), "Looks fixed.", Timestamp(5_000), &[]).unwrap();
    assert_eq!((transition.from, transition.to), (ThreadState::ToCheck, ThreadState::ToCheck));
    let thread = review.thread(id).unwrap();
    assert_eq!(thread.comments.len(), 3);
    assert_eq!(thread.comments[2].author, Author::Agent(reviewer()));
    assert_eq!(thread.edits, [2]);

    // While the worker is still at it, another agent's remark changes nothing.
    let (mut review, id, _) = in_state(ThreadState::Working);
    let transition = review.agent_replied(id, &reviewer(), "Mind the lock.", Timestamp(5_000), &[]).unwrap();
    assert_eq!(transition.to, ThreadState::Working);
    // The worker's own reply, with two edits, makes it "to check".
    let transition = review.agent_replied(id, &worker(), "Done in two edits.", Timestamp(6_000), &[3, 4, 3]).unwrap();
    assert_eq!(transition.to, ThreadState::ToCheck);
    assert_eq!(review.thread(id).unwrap().edits, [3, 4]);
}

#[test]
fn the_agents_first_tool_call_starts_every_thread_sent_to_it() {
    let text = file(10);
    let mut review = Review::new();
    let first = draft(&mut review, 1, &text, 1..2, "one");
    let second = draft(&mut review, 2, &text, 3..4, "two");
    let other = draft(&mut review, 3, &text, 5..6, "three");
    review.address_to(other, reviewer()).unwrap();
    for id in [first, second, other] {
        review.add_to_review(id).unwrap();
    }
    review.send_review(false).unwrap();
    let started = review.agent_started_all(&worker());
    assert_eq!(
        started.iter().map(|transition| (transition.thread, transition.to)).collect::<Vec<_>>(),
        [(first, ThreadState::Working), (second, ThreadState::Working)]
    );
    assert_eq!(review.thread(other).unwrap().state, ThreadState::Open);
    assert!(review.agent_started_all(&worker()).is_empty());
}

#[test]
fn the_review_message_is_the_spec_example_byte_for_byte() {
    // The two files of the spec's example, with the commented lines where
    // the example says they are and indented as real code is.
    let gutter = file(41) + "        edits.settled(debounce).await;\n" + &file(3);
    let settings = file(111) + "    pub debounce_ms: u64,\n";
    let mut review = Review::new();
    // Written out of order: the message is in file and line order anyway.
    let t6 = ThreadId(6);
    review
        .start_draft(t6, Anchor::capture("crates/dove/src/settings.rs", Side::New, 111..112, &settings, 1), worker(), Timestamp(2))
        .unwrap();
    review.edit_body(t6, "Say the unit in the doc comment: milliseconds.").unwrap();
    review.add_to_review(t6).unwrap();
    let t5 = ThreadId(5);
    review
        .start_draft(t5, Anchor::capture("crates/dove-git/src/gutter.rs", Side::New, 41..42, &gutter, 1), worker(), Timestamp(1))
        .unwrap();
    review.edit_body(t5, "This can starve under steady typing. Add a max wait.").unwrap();
    review.add_to_review(t5).unwrap();

    let sent = review.send_review(false).unwrap();
    let [message] = sent.messages.as_slice() else { panic!("one message expected") };
    assert_eq!(message.to, worker());
    assert_eq!(message.threads, [t5, t6]);
    assert_eq!(
        message.text,
        "Review of your change: 2 comments. Reply in each thread, fix with edits.\n\
         \n\
         [t5] crates/dove-git/src/gutter.rs:42\n\
         > edits.settled(debounce).await;\n\
         This can starve under steady typing. Add a max wait.\n\
         \n\
         [t6] crates/dove/src/settings.rs:112\n\
         > pub debounce_ms: u64,\n\
         Say the unit in the doc comment: milliseconds.\n\
         \n\
         Answer in a thread with a paragraph that starts with its id: [t5] what you did, or why not."
    );
    assert_eq!(
        sent.transitions.iter().map(|transition| (transition.from, transition.to)).collect::<Vec<_>>(),
        [(ThreadState::Pending, ThreadState::Open); 2]
    );
}

#[test]
fn a_suggestion_goes_as_a_fenced_replacement_for_its_lines() {
    let text = "fn wait() {\n    let a = 1;\n\n    let b = 2;\n}\n";
    let mut review = Review::new();
    let id = draft(&mut review, 5, text, 1..4, "Use the helper.");
    review.set_suggestion(id, Some("    let (a, b) = pair();\n".into())).unwrap();
    assert_eq!(review.thread(id).unwrap().comments[0].suggestion.as_ref().unwrap().replaces, 1..4);
    let sent = review.send_now(id).unwrap();
    assert_eq!(
        sent.messages[0].text,
        "Review of your change: 1 comment. Reply in each thread, fix with edits.\n\
         \n\
         [t5] crates/dove-git/src/gutter.rs:2-4\n\
         > let a = 1;\n\
         >\n\
         > let b = 2;\n\
         Use the helper.\n\
         ```suggestion\n    let (a, b) = pair();\n```\n\
         \n\
         Answer in a thread with a paragraph that starts with its id: [t5] what you did, or why not."
    );

    // A suggestion alone, deleting the lines, whose neighbour holds a fence.
    let mut review = Review::new();
    let id = draft(&mut review, 7, text, 1..2, "");
    review.set_suggestion(id, Some(String::new())).unwrap();
    assert_eq!(
        review.send_now(id).unwrap().messages[0].text.lines().skip(2).collect::<Vec<_>>(),
        [
            "[t7] crates/dove-git/src/gutter.rs:2",
            "> let a = 1;",
            "```suggestion",
            "```",
            "",
            "Answer in a thread with a paragraph that starts with its id: [t7] what you did, or why not."
        ]
    );
    let mut review = Review::new();
    let id = draft(&mut review, 8, text, 1..2, "Document it.");
    review.set_suggestion(id, Some("/// ```\n/// wait();\n/// ```".into())).unwrap();
    let message = review.send_now(id).unwrap().messages.remove(0).text;
    assert!(message.contains("Document it.\n````suggestion\n/// ```\n/// wait();\n/// ```\n````\n\n"), "{message}");
}

#[test]
fn pending_comments_for_different_agents_go_as_one_message_each() {
    let text = file(30);
    let mut review = Review::new();
    let a = draft(&mut review, 1, &text, 20..21, "for the worker, later line");
    let b = draft(&mut review, 2, &text, 9..10, "for the reviewer");
    let c = draft(&mut review, 3, &text, 2..3, "for the worker, earlier line");
    review.address_to(b, reviewer()).unwrap();
    for id in [a, b, c] {
        review.add_to_review(id).unwrap();
    }
    assert_eq!(review.pending_by_agent(), [(worker(), 2), (reviewer(), 1)]);
    let sent = review.send_review(false).unwrap();
    assert_eq!(
        sent.messages.iter().map(|message| (message.to.name.as_str(), message.threads.clone())).collect::<Vec<_>>(),
        [("Worker", vec![c, a]), ("Reviewer", vec![b])]
    );
    assert!(sent.messages[0].text.starts_with("Review of your change: 2 comments."));
    assert!(sent.messages[1].text.starts_with("Review of your change: 1 comment."));
    assert!(review.pending_by_agent().is_empty());
}

#[test]
fn a_reply_is_sent_at_once_as_the_threads_block() {
    let (mut review, id, _) = in_state(ThreadState::ToCheck);
    let sent = review.reply(id, "Still starves when the timer resets.", Timestamp(9_000)).unwrap();
    assert_eq!(sent.messages[0].to, worker());
    assert_eq!(
        sent.messages[0].text,
        "[t1] crates/dove-git/src/gutter.rs:5\n> line 5\nStill starves when the timer resets.\n\nAnswer in a thread with a paragraph that starts with its id: [t1] what you did, or why not."
    );
    assert_eq!(review.thread(id).unwrap().state, ThreadState::Open);
    assert_eq!(review.thread(id).unwrap().comments.last().unwrap().author, Author::User);
}

/// Apply an edit to [`PATH`]: remap the review from `old` to `new`.
fn edit(review: &mut Review, old: &str, new: &str, number: u32, names: &[ThreadId]) -> Vec<Remapped> {
    let diff = Diff::new(old, new, &DiffOptions::default());
    review.remap(PATH, &diff, new, number, names)
}

#[test]
fn unchanged_lines_shift_with_insertions_and_deletions_above() {
    let old = file(10);
    let mut review = Review::new();
    let id = draft(&mut review, 1, &old, 5..7, "these two");
    review.set_suggestion(id, Some("one line".into())).unwrap();

    // Two lines go in above, one comes out above: the range moves by one.
    let new = old.replace("line 2\n", "line 2\nnew a\nnew b\n").replace("line 4\n", "");
    let remapped = edit(&mut review, &old, &new, 2, &[]);
    assert_eq!(remapped, [Remapped { thread: id, outcome: RemapOutcome::Shifted, from: 5..7, to: 6..8, transition: None }]);
    let thread = review.thread(id).unwrap();
    assert_eq!((thread.anchor.range.clone(), thread.anchor.text.as_str(), thread.anchor.edit), (6..8, "line 6\nline 7", 2));
    assert_eq!(thread.anchor.before, ["new b", "line 3", "line 5"]);
    assert_eq!(thread.anchor.after, ["line 8", "line 9", "line 10"]);
    assert_eq!(thread.comments[0].suggestion.as_ref().unwrap().replaces, 6..8);
    assert!(thread.outdated.is_none() && thread.state == ThreadState::Draft);

    // An edit below changes nothing and reports nothing, but the anchor is
    // counted against it from now on.
    let newer = new.replace("line 10\n", "line ten\n");
    assert!(edit(&mut review, &new, &newer, 3, &[]).is_empty());
    assert_eq!(review.thread(id).unwrap().anchor.edit, 3);
    assert_eq!(review.thread(id).unwrap().anchor.after, ["line 8", "line 9", "line ten"]);
}

#[test]
fn an_edit_that_names_the_thread_moves_it_and_makes_it_to_check() {
    let (mut review, id, old) = in_state(ThreadState::Working);
    // The agent's follow-up replaces line 5 with two lines and adds one above.
    let new = old.replace("line 1\n", "line 1\nabove\n").replace("line 5\n", "let wait = max_wait();\nedits.settled(wait).await;\n");
    let remapped = edit(&mut review, &old, &new, 3, &[id]);
    assert_eq!(
        remapped,
        [Remapped {
            thread: id,
            outcome: RemapOutcome::Followed,
            from: 4..5,
            to: 5..7,
            transition: Some(Transition { thread: id, from: ThreadState::Working, to: ThreadState::ToCheck }),
        }]
    );
    let thread = review.thread(id).unwrap();
    assert_eq!(thread.anchor.text, "let wait = max_wait();\nedits.settled(wait).await;");
    assert_eq!(thread.edits, [3]);
    assert!(thread.outdated.is_none());
    // The reply that comes with the edit adds the comment; the edit is not listed twice.
    review.agent_replied(id, &worker(), "Added a max wait.", Timestamp(7_000), &[3]).unwrap();
    assert_eq!(review.thread(id).unwrap().edits, [3]);

    // A naming edit that leaves the lines alone only records itself.
    let (mut review, id, old) = in_state(ThreadState::Working);
    let new = old.replace("line 9\n", "line nine\n");
    assert!(edit(&mut review, &old, &new, 3, &[id]).is_empty());
    let thread = review.thread(id).unwrap();
    assert_eq!((thread.state, thread.edits.as_slice()), (ThreadState::Working, &[3][..]));

    // A naming edit that deletes the lines leaves the thread on the nearest line.
    let (mut review, id, old) = in_state(ThreadState::Open);
    let new = old.replace("line 5\n", "");
    let remapped = edit(&mut review, &old, &new, 3, &[id]);
    assert_eq!((remapped[0].outcome, remapped[0].to.clone()), (RemapOutcome::Followed, 4..5));
    assert_eq!(review.thread(id).unwrap().anchor.text, "line 6");
    assert_eq!(review.thread(id).unwrap().state, ThreadState::ToCheck);
}

#[test]
fn an_edit_that_does_not_name_the_thread_makes_it_outdated() {
    let (mut review, id, old) = in_state(ThreadState::Pending);
    let new = old.replace("line 5\n", "something else\n");
    let remapped = edit(&mut review, &old, &new, 4, &[]);
    assert_eq!(remapped, [Remapped { thread: id, outcome: RemapOutcome::Outdated, from: 4..5, to: 5..6, transition: None }]);
    let thread = review.thread(id).unwrap();
    // The state underneath is kept, and so is the text it was written on.
    assert_eq!((thread.state, thread.anchor.text.as_str()), (ThreadState::Pending, "line 5"));
    // Nothing nearby matches, so "Move to" offers the line it sits on; it
    // remembers the line it was written on.
    assert_eq!(thread.outdated, Some(Outdated { edit: 4, move_to: 5..6, written_on: 4..5 }));
    assert_eq!(thread.marker(), Marker::Outdated);
    assert_eq!(review.counts().pending_outdated, 1);

    // Sending asks first.
    assert_eq!(review.send_review(false), Err(Refused::PendingOutdated { count: 1 }));
    assert_eq!(review.send_review(false).unwrap_err().to_string(), "1 pending comment is outdated");
    assert!(review.send_review(true).is_ok());

    // Applying is refused: the lines no longer hold the text.
    let (mut review, id, old) = in_state(ThreadState::Pending);
    let new = old.replace("line 5\n", "something else\n");
    edit(&mut review, &old, &new, 4, &[]);
    assert_eq!(review.apply_suggestion(id, &new, 5), Err(Refused::Outdated(id)));
}

#[test]
fn move_to_finds_the_stored_text_nearby() {
    let old = file(40);
    let mut review = Review::new();
    let id = draft(&mut review, 1, &old, 9..11, "about these");
    review.add_to_review(id).unwrap();
    // Another edit cuts lines 10 and 11 out and pastes them, re-indented,
    // seven lines further down.
    let new = old.replace("line 10\nline 11\n", "").replace("line 18\n", "line 18\n    line 10\n    line 11\n");
    let remapped = edit(&mut review, &old, &new, 2, &[]);
    assert_eq!(remapped[0].outcome, RemapOutcome::Outdated);
    let thread = review.thread(id).unwrap();
    // It sits on the nearest surviving line and offers the pasted lines.
    assert_eq!(thread.anchor.range, 9..10);
    assert_eq!(thread.outdated, Some(Outdated { edit: 2, move_to: 16..18, written_on: 9..11 }));

    // An outdated thread follows the line it sits on, and keeps its offer current.
    let newer = format!("top\n{new}");
    let remapped = edit(&mut review, &new, &newer, 3, &[]);
    assert_eq!((remapped[0].outcome, remapped[0].to.clone()), (RemapOutcome::Shifted, 10..11));
    assert_eq!(review.thread(id).unwrap().outdated, Some(Outdated { edit: 2, move_to: 17..19, written_on: 9..11 }));

    // Move to: no longer outdated, same state, on the new lines with their text.
    assert_eq!(review.move_to_match(id, &newer), Ok(17..19));
    let thread = review.thread(id).unwrap();
    assert_eq!(
        (thread.state, thread.outdated.clone(), thread.anchor.text.as_str()),
        (ThreadState::Pending, None, "    line 10\n    line 11")
    );
    assert_eq!(review.move_to_match(id, &newer), Err(Refused::NotOutdated(id)));

    // Text further away than the reach is not offered.
    let mut review = Review::new();
    let id = draft(&mut review, 1, &old, 1..2, "far");
    let far = old.replace("line 2\n", "").replace("line 39\n", "line 39\nline 2\n");
    edit(&mut review, &old, &far, 2, &[]);
    assert_eq!(review.thread(id).unwrap().outdated, Some(Outdated { edit: 2, move_to: 1..2, written_on: 1..2 }));
}

#[test]
fn an_outdated_thread_can_be_resolved_from_any_open_state_and_reopened_to_it() {
    for state in
        [ThreadState::Draft, ThreadState::Pending, ThreadState::Open, ThreadState::Working, ThreadState::ToCheck, ThreadState::Finding]
    {
        let (mut review, id, old) = in_state(state);
        let new = old.replace("line 5\n", "something else\n");
        edit(&mut review, &old, &new, 4, &[]);
        assert!(review.thread(id).unwrap().outdated.is_some(), "{state:?}");
        let transition = review.resolve(id).unwrap();
        assert_eq!((transition.from, transition.to), (state, ThreadState::Resolved));
        assert_eq!(review.thread(id).unwrap().marker(), Marker::Resolved);
        assert_eq!(review.counts().outdated, 0);
        // Reopening returns it to where it was, still outdated.
        assert_eq!(review.reopen(id).map(|transition| transition.to), Ok(state));
        assert_eq!(review.thread(id).unwrap().marker(), Marker::Outdated);
    }
}

#[test]
fn closed_threads_and_other_files_and_the_old_side_are_left_alone() {
    let (mut review, resolved, old) = in_state(ThreadState::Resolved);
    let elsewhere = ThreadId(2);
    review.start_draft(elsewhere, Anchor::capture("other.rs", Side::New, 4..5, &old, 1), worker(), Timestamp(0)).unwrap();
    let removed_line = ThreadId(3);
    review.start_draft(removed_line, Anchor::capture(PATH, Side::Old, 4..5, &old, 1), worker(), Timestamp(0)).unwrap();

    let new = old.replace("line 5\n", "something else\n");
    let remapped = edit(&mut review, &old, &new, 4, &[]);
    // The resolved thread sits on the nearest line without being flagged.
    assert_eq!(remapped, [Remapped { thread: resolved, outcome: RemapOutcome::Displaced, from: 4..5, to: 5..6, transition: None }]);
    assert!(review.thread(resolved).unwrap().outdated.is_none());
    for id in [elsewhere, removed_line] {
        let thread = review.thread(id).unwrap();
        assert_eq!((thread.anchor.range.clone(), thread.anchor.edit, thread.outdated.is_none()), (4..5, 1, true));
    }
}

#[test]
fn renames_and_deletions_follow_the_file() {
    let (mut review, id, _) = in_state(ThreadState::Open);
    review.rename_file(PATH, "crates/dove-git/src/lane.rs");
    assert_eq!(review.thread(id).unwrap().anchor.path, "crates/dove-git/src/lane.rs");
    assert_eq!(review.markers("crates/dove-git/src/lane.rs", Side::New).len(), 1);
    assert!(review.markers(PATH, Side::New).is_empty());

    review.set_file_removed("crates/dove-git/src/lane.rs", true);
    let files = review.files(ThreadFilter::All);
    assert_eq!((files[0].path.as_str(), files[0].removed), ("crates/dove-git/src/lane.rs", true));
    // A removed file that is renamed stays removed under its new name.
    review.rename_file("crates/dove-git/src/lane.rs", "lane.rs");
    assert!(review.is_file_removed("lane.rs") && !review.is_file_removed("crates/dove-git/src/lane.rs"));
    review.set_file_removed("lane.rs", false);
    assert!(!review.files(ThreadFilter::All)[0].removed);
}

/// The file of the spec's section 9: lines 43 to 45 are the ones a
/// suggestion replaces with one.
fn gutter() -> String {
    file(42) + "    let a = settle();\n    let b = debounce(a);\n    wait(b);\n" + &file(5)
}

/// A review with one thread carrying the user's suggestion on lines 43 to
/// 45 of [`gutter`], and a second thread further down the same file.
fn with_suggestion() -> (Review, ThreadId, ThreadId, String) {
    let text = gutter();
    let mut review = Review::new();
    let id = draft(&mut review, 5, &text, 42..45, "One call does this.");
    review.set_suggestion(id, Some("    settle_and_wait();".into())).unwrap();
    let below = draft(&mut review, 6, &text, 47..48, "and this one");
    review.add_to_review(below).unwrap();
    (review, id, below, text)
}

#[test]
fn applying_a_pending_suggestion_edits_the_file_and_leaves_the_review() {
    let (mut review, id, below, text) = with_suggestion();
    review.add_to_review(id).unwrap();
    assert_eq!(review.counts().pending, 2);

    let applied = review.apply_suggestion(id, &text, 4).unwrap();
    assert_eq!(applied.text, file(42) + "    settle_and_wait();\n" + &file(5));
    assert_eq!((applied.was.clone(), applied.now.clone()), (42..45, 42..43));
    assert_eq!((applied.transition.from, applied.transition.to), (ThreadState::Pending, ThreadState::Applied));
    // Nothing is sent: the comment never went out.
    assert_eq!(applied.steer, None);
    // The thread below moved up with the text.
    assert_eq!(applied.remapped, [Remapped { thread: below, outcome: RemapOutcome::Shifted, from: 47..48, to: 45..46, transition: None }]);

    let thread = review.thread(id).unwrap();
    assert_eq!((thread.anchor.range.clone(), thread.anchor.text.as_str(), thread.anchor.edit), (42..43, "    settle_and_wait();", 4));
    assert_eq!(
        thread.applied,
        Some(Applied {
            edit: 4,
            from: ThreadState::Pending,
            was: 42..45,
            original: "    let a = settle();\n    let b = debounce(a);\n    wait(b);".into(),
            dropped: false
        })
    );
    assert_eq!(thread.marker(), Marker::Resolved);
    assert_eq!(line_label(&thread.applied.as_ref().unwrap().was), "L43\u{2013}45");
    assert_eq!(line_label(&thread.anchor.range), "L43");
    // It still counts as a comment, as resolved, and no longer as pending.
    let counts = review.counts();
    assert_eq!((counts.comments, counts.pending), (2, 1));
    assert_eq!(review.files(ThreadFilter::Resolved)[0].threads[0].thread, id);

    // The next message to the worker opens by saying so.
    let sent = review.send_review(false).unwrap();
    assert_eq!(
        sent.messages[0].text,
        "You applied 1 suggestion yourself: crates/dove-git/src/gutter.rs:43 (was 43\u{2013}45)\n\
         \n\
         Review of your change: 1 comment. Reply in each thread, fix with edits.\n\
         \n\
         [t6] crates/dove-git/src/gutter.rs:46\n\
         > line 3\n\
         and this one\n\
         \n\
         Answer in a thread with a paragraph that starts with its id: [t6] what you did, or why not."
    );
    // Once told, it is not told again.
    let again = draft(&mut review, 7, &applied.text, 0..1, "one more");
    assert!(review.send_now(again).unwrap().messages[0].text.starts_with("Review of your change"));
}

#[test]
fn applying_a_sent_suggestion_tells_the_agent_to_drop_it() {
    let (mut review, id, _, text) = with_suggestion();
    review.send_now(id).unwrap();
    let applied = review.apply_suggestion(id, &text, 4).unwrap();
    assert_eq!(applied.steer, Some(Outgoing { to: worker(), text: "Dropped [t5]: applied by the user".into(), threads: vec![id] }));
    assert!(review.thread(id).unwrap().applied.as_ref().unwrap().dropped);

    // Undo: the lines are back, the thread is open again, and since the
    // agent was told to drop the comment it gets the comment again.
    let undone = review.undo_apply(id, &applied.text, 5).unwrap();
    assert_eq!(undone.text, text);
    assert_eq!((undone.transition.from, undone.transition.to), (ThreadState::Applied, ThreadState::Open));
    let resend = undone.resend.unwrap();
    assert!(resend.text.starts_with("Review of your change: 1 comment."), "{}", resend.text);
    assert!(resend.text.contains("[t5] crates/dove-git/src/gutter.rs:43-45\n"));
    let thread = review.thread(id).unwrap();
    assert_eq!((thread.anchor.range.clone(), thread.applied.clone(), thread.anchor.edit), (42..45, None, 5));
    assert_eq!(thread.anchor.text, "    let a = settle();\n    let b = debounce(a);\n    wait(b);");
}

#[test]
fn applying_from_the_composer_never_sends_and_undo_reopens_it() {
    let (mut review, id, below, text) = with_suggestion();
    review.keep_draft(id).unwrap();
    let applied = review.apply_suggestion(id, &text, 4).unwrap();
    assert_eq!(applied.steer, None);
    let undone = review.undo_apply(id, &applied.text, 5).unwrap();
    assert_eq!(undone.resend, None);
    let thread = review.thread(id).unwrap();
    assert_eq!((thread.state, thread.kept), (ThreadState::Draft, false));
    // The thread below is back where it was.
    assert_eq!(undone.remapped, [Remapped { thread: below, outcome: RemapOutcome::Shifted, from: 45..46, to: 47..48, transition: None }]);
    // The application was undone before any message went out, so the agent
    // is never told about it.
    assert!(review.send_review(false).unwrap().messages[0].text.starts_with("Review of your change"));
}

#[test]
fn keeping_the_change_means_the_agent_is_never_told() {
    let (mut review, id, _, text) = with_suggestion();
    review.add_to_review(id).unwrap();
    review.apply_suggestion(id, &text, 4).unwrap();
    review.change_kept();
    assert!(review.send_review(false).unwrap().messages[0].text.starts_with("Review of your change"));
}

#[test]
fn several_applied_suggestions_are_told_in_one_line() {
    let text = gutter();
    let mut review = Review::new();
    let first = draft(&mut review, 1, &text, 42..45, "");
    review.set_suggestion(first, Some("    settle_and_wait();".into())).unwrap();
    let second = draft(&mut review, 2, &text, 0..1, "");
    review.set_suggestion(second, Some("line one\nline one and a half".into())).unwrap();
    let applied = review.apply_suggestion(first, &text, 2).unwrap();
    let applied = review.apply_suggestion(second, &applied.text, 3).unwrap();
    assert!(applied.text.starts_with("line one\nline one and a half\nline 2\n"));
    // The first application moved down by the line the second one added.
    assert_eq!(review.thread(first).unwrap().anchor.range, 43..44);
    let third = draft(&mut review, 3, &applied.text, 5..6, "and this");
    let message = review.send_now(third).unwrap().messages.remove(0).text;
    assert_eq!(
        message.lines().next(),
        Some(
            "You applied 2 suggestions yourself: crates/dove-git/src/gutter.rs:43 (was 43\u{2013}45), crates/dove-git/src/gutter.rs:1\u{2013}2 (was 1)"
        )
    );
}

#[test]
fn apply_is_refused_when_it_would_not_do_what_the_suggestion_meant() {
    let (mut review, id, _, text) = with_suggestion();
    // The file changed without the review being told: the lines no longer
    // hold the text the suggestion was written against.
    let drifted = text.replace("wait(b);", "wait(b, limit);");
    let before = review.clone();
    assert_eq!(review.apply_suggestion(id, &drifted, 4), Err(Refused::RangeChanged(id)));
    assert_eq!(review.apply_suggestion(id, "short\n", 4), Err(Refused::RangeChanged(id)));
    assert_eq!(review, before);

    // No suggestion, an agent's suggestion-less thread, the old side.
    let plain = draft(&mut review, 9, &text, 0..1, "no suggestion here");
    assert_eq!(review.apply_suggestion(plain, &text, 4), Err(Refused::NoSuggestion(plain)));
    let old_side = ThreadId(10);
    review.start_draft(old_side, Anchor::capture(PATH, Side::Old, 0..1, &text, 1), worker(), Timestamp(0)).unwrap();
    review.set_suggestion(old_side, Some("x".into())).unwrap();
    assert_eq!(review.apply_suggestion(old_side, &text, 4), Err(Refused::OldSide(old_side)));

    // While the agent works on the thread.
    review.send_now(id).unwrap();
    review.agent_started(id).unwrap();
    assert_eq!(review.apply_suggestion(id, &text, 4), Err(Refused::AgentWorking(id)));
}

#[test]
fn undo_is_refused_once_the_replaced_lines_changed() {
    let (mut review, id, _, text) = with_suggestion();
    let applied = review.apply_suggestion(id, &text, 4).unwrap();

    // The file changed behind the review's back.
    let drifted = applied.text.replace("settle_and_wait();", "settle_and_wait(limit);");
    assert_eq!(review.undo_apply(id, &drifted, 5), Err(Refused::LinesChangedSince(id)));

    // The review was told: the usual outdated rules apply.
    let diff = Diff::new(&applied.text, &drifted, &DiffOptions::default());
    let remapped = review.remap(PATH, &diff, &drifted, 5, &[]);
    assert_eq!(remapped[0].outcome, RemapOutcome::Outdated);
    assert_eq!(review.thread(id).unwrap().marker(), Marker::Outdated);
    assert_eq!(review.undo_apply(id, &drifted, 6), Err(Refused::Outdated(id)));
    assert_eq!(review.thread(id).unwrap().state, ThreadState::Applied);
}

#[test]
fn an_edit_by_the_user_outdates_the_threads_it_overlaps() {
    let (mut review, id, _, text) = with_suggestion();
    // A second thread on one of the lines the suggestion replaces.
    let inside = draft(&mut review, 8, &text, 43..44, "why debounce here?");
    let applied = review.apply_suggestion(id, &text, 4).unwrap();
    let outdated: Vec<_> =
        applied.remapped.iter().filter(|remapped| remapped.outcome == RemapOutcome::Outdated).map(|remapped| remapped.thread).collect();
    assert_eq!(outdated, [inside]);
    assert_eq!(review.thread(inside).unwrap().outdated.as_ref().map(|outdated| outdated.edit), Some(4));
    // The applied thread itself is not outdated by its own edit.
    assert!(review.thread(id).unwrap().outdated.is_none());
}

#[test]
fn findings_are_read_from_the_reviewers_report_and_wait_for_the_user() {
    let report = ReviewerReport::from_json(
        r#"{
            "verdict": "changes",
            "summary": "One race, one nit.",
            "issues": [
                {"path": "src/lib.rs:88", "severity": "blocker", "problem": "The lock is released before the write.", "fix": "Hold the guard until `flush` returns."},
                {"path": "src/lib.rs:12-14", "severity": "minor", "problem": "Unused import."},
                {"path": "docs/README.md", "severity": "major", "problem": "Describes the old flag.", "fix": ""},
                {"path": "src/unknown.rs:7", "severity": "major", "problem": "Not in this change.", "fix": "Leave it."}
            ]
        }"#,
    )
    .unwrap();
    assert_eq!(report.verdict, Verdict::Changes);
    assert_eq!(report.issues[1].location(), ("src/lib.rs", 11..14));
    assert_eq!(report.issues[2].location(), ("docs/README.md", 0..1));

    let lib = file(100);
    let readme = "# dove\n";
    let texts = |path: &str| match path {
        "src/lib.rs" => Some(lib.as_str()),
        "docs/README.md" => Some(readme),
        _ => None,
    };
    let mut review = Review::new();
    let mine = draft(&mut review, 1, &lib, 0..1, "mine");
    let ids = review.import_findings(&report.issues, &reviewer(), review.next_id(), Timestamp(50), 3, texts).unwrap();
    assert_eq!(ids, [ThreadId(2), ThreadId(3), ThreadId(4), ThreadId(5)]);

    let blocker = review.thread(ids[0]).unwrap();
    assert_eq!((blocker.state, blocker.severity, blocker.addressed_to.clone()), (ThreadState::Finding, Some(Severity::Blocker), None));
    assert_eq!(
        (blocker.anchor.path.as_str(), blocker.anchor.range.clone(), blocker.anchor.text.as_str(), blocker.anchor.edit),
        ("src/lib.rs", 87..88, "line 88", 3)
    );
    assert_eq!(
        blocker.comments,
        [Comment {
            author: Author::Agent(reviewer()),
            body: "The lock is released before the write.\n\nHold the guard until `flush` returns.".into(),
            suggestion: None,
            time: Timestamp(50)
        }]
    );
    assert_eq!(blocker.marker(), Marker::Finding(Severity::Blocker));
    assert_eq!(review.thread(ids[1]).unwrap().anchor.text, "line 12\nline 13\nline 14");
    assert_eq!(review.thread(ids[1]).unwrap().comments[0].body, "Unused import.");
    assert_eq!(review.thread(ids[2]).unwrap().anchor.text, "# dove");
    // A file the caller has no text for still gets its thread, without text.
    let unknown = review.thread(ids[3]).unwrap();
    assert_eq!((unknown.anchor.range.clone(), unknown.anchor.text.as_str()), (6..7, ""));
    assert_eq!(review.counts().findings, 4);

    // Importing over ids that are taken is refused whole.
    let before = review.clone();
    assert_eq!(review.import_findings(&report.issues, &reviewer(), mine, Timestamp(60), 3, texts), Err(Refused::DuplicateThread(mine)));
    assert_eq!(review, before);

    // Send to Worker: the reviewer's words go out as a review of one comment.
    let sent = review.send_finding(ids[0], worker()).unwrap();
    assert_eq!(
        sent.messages[0].text,
        "Review of your change: 1 comment. Reply in each thread, fix with edits.\n\
         \n\
         [t2] src/lib.rs:88\n\
         > line 88\n\
         The lock is released before the write.\n\
         \n\
         Hold the guard until `flush` returns.\n\
         \n\
         Answer in a thread with a paragraph that starts with its id: [t2] what you did, or why not."
    );
    assert_eq!(review.thread(ids[0]).unwrap().addressed_to, Some(worker()));
    // Add to review: pending, sent with the next review.
    review.add_finding_to_review(ids[1], worker()).unwrap();
    assert_eq!(review.pending_by_agent(), [(worker(), 1)]);
    // Dismiss: closed, and it can come back as a finding.
    review.dismiss(ids[2]).unwrap();
    assert_eq!(review.thread(ids[2]).unwrap().marker(), Marker::Resolved);
    assert_eq!(review.reopen(ids[2]).map(|transition| transition.to), Ok(ThreadState::Finding));
    assert!(ReviewerReport::from_json(r#"{"verdict": "maybe"}"#).is_err());
}

#[test]
fn counts_markers_and_the_threads_pane_read_the_same_threads() {
    let text = file(60);
    let mut review = Review::new();
    let composing = draft(&mut review, 1, &text, 2..3, "still typing");
    let pending = draft(&mut review, 2, &text, 9..12, "pending one\nsecond line");
    review.add_to_review(pending).unwrap();
    let working = draft(&mut review, 3, &text, 19..20, "working one");
    review.send_now(working).unwrap();
    review.agent_started(working).unwrap();
    let to_check = draft(&mut review, 4, &text, 29..30, "check this");
    review.send_now(to_check).unwrap();
    review.agent_replied(to_check, &worker(), "Done.", Timestamp(5), &[2]).unwrap();
    let resolved = draft(&mut review, 5, &text, 39..40, "fine now");
    review.send_now(resolved).unwrap();
    review.agent_replied(resolved, &worker(), "Done.", Timestamp(6), &[3]).unwrap();
    review.resolve(resolved).unwrap();
    // A finding on the line the "to check" thread starts on, and one in another file.
    let issues = [
        Issue { path: format!("{PATH}:30"), severity: Severity::Major, problem: "Also here.".into(), fix: String::new() },
        Issue { path: "a/first.rs:3".into(), severity: Severity::Minor, problem: "Elsewhere.".into(), fix: String::new() },
    ];
    let findings = review.import_findings(&issues, &reviewer(), ThreadId(6), Timestamp(7), 3, |_| Some(text.as_str())).unwrap();

    let counts = review.counts();
    assert_eq!(
        counts,
        Counts { comments: 6, pending: 1, to_check: 1, working: 1, findings: 2, unsent: 2, outdated: 0, pending_outdated: 0 }
    );
    assert!(!counts.any_outdated() && counts.keep_asks_first());
    assert!(!Review::new().counts().keep_asks_first());

    // The lane: one marker per thread, top to bottom, with its range.
    let markers = review.markers(PATH, Side::New);
    assert_eq!(
        markers.iter().map(|marker| (marker.thread, marker.marker, marker.range.clone())).collect::<Vec<_>>(),
        [
            (composing, Marker::Draft, 2..3),
            (pending, Marker::Pending, 9..12),
            (working, Marker::Working, 19..20),
            (to_check, Marker::ToCheck, 29..30),
            (findings[0], Marker::Finding(Severity::Major), 29..30),
            (resolved, Marker::Resolved, 39..40),
        ]
    );
    // Two threads start on line 30: the one that needs the user shows.
    assert_eq!(review.marker_at(PATH, Side::New, 29).map(|marker| marker.thread), Some(to_check));
    assert_eq!(review.marker_at(PATH, Side::New, 10), None);
    assert_eq!(review.marker_at(PATH, Side::Old, 29), None);

    // The Threads pane: files in path order, threads in line order.
    let files = review.files(ThreadFilter::All);
    assert_eq!(files.iter().map(|file| (file.path.as_str(), file.threads.len())).collect::<Vec<_>>(), [("a/first.rs", 1), (PATH, 6)]);
    let row = &files[1].threads[1];
    assert_eq!(
        (row.thread, row.state, row.first_line.as_str(), row.range.clone(), &row.author),
        (pending, ThreadState::Pending, "pending one", 9..12, &Author::User)
    );
    assert_eq!(files[1].threads[4].severity, Some(Severity::Major));
    assert_eq!(files[1].threads[3].edits, [2]);
    let open = review.files(ThreadFilter::Open);
    assert_eq!(open[1].threads.iter().map(|row| row.thread).collect::<Vec<_>>(), [composing, pending, working, to_check, findings[0]]);
    let closed = review.files(ThreadFilter::Resolved);
    assert_eq!(closed.iter().map(|file| (file.path.as_str(), file.threads[0].thread)).collect::<Vec<_>>(), [(PATH, resolved)]);
    // Deleted files come last.
    review.set_file_removed("a/first.rs", true);
    assert_eq!(review.files(ThreadFilter::All).iter().map(|file| file.removed).collect::<Vec<_>>(), [false, true]);
}

#[test]
fn a_review_survives_being_saved_and_loaded() {
    // One thread in every state, an outdated one, a removed file and an
    // applied suggestion the agent has not been told about.
    let (mut review, applied, below, text) = with_suggestion();
    review.add_to_review(applied).unwrap();
    let after = review.apply_suggestion(applied, &text, 4).unwrap().text;
    let newer = after.replace("line 3\n", "line three\n");
    let diff = Diff::new(&after, &newer, &DiffOptions::default());
    review.remap(PATH, &diff, &newer, 5, &[]);
    assert!(review.thread(below).unwrap().outdated.is_some());
    for (number, state) in (10..).zip(STATES) {
        let (other, id, _) = in_state(state);
        let mut thread = other.thread(id).unwrap().clone();
        thread.id = ThreadId(number);
        review.threads.push(thread);
    }
    review.set_file_removed("gone.rs", true);

    let json = review.to_json().unwrap();
    assert!(json.starts_with(r#"{"version":1,"#), "{json}");
    let loaded = Review::from_json(&json).unwrap();
    assert_eq!(loaded, review);
    // What was owed to the agent is still owed after a restart.
    let mut loaded = loaded;
    let pending = loaded.threads().iter().find(|thread| thread.state == ThreadState::Pending).unwrap().id;
    assert!(loaded.remove_from_review(pending).is_ok());
    assert!(loaded.send_review(true).unwrap().messages[0].text.starts_with("You applied 1 suggestion yourself"));

    // A version this build does not know is refused by number.
    let newer_version = json.replacen(r#""version":1"#, r#""version":2"#, 1);
    assert!(matches!(Review::from_json(&newer_version), Err(LoadError::Version(2))));
    assert!(matches!(Review::from_json(r#"{"threads":[]}"#), Err(LoadError::Version(0))));
    assert!(matches!(Review::from_json("not json"), Err(LoadError::Json(_))));
    assert_eq!(Review::from_json(&newer_version).unwrap_err().to_string(), "the saved review is version 2; this build reads version 1");
    // An empty review round-trips too.
    assert_eq!(Review::from_json(&Review::new().to_json().unwrap()).unwrap(), Review::new());
}

#[test]
fn the_views_can_ask_whether_apply_and_undo_are_offered() {
    let (mut review, id, _, text) = with_suggestion();
    assert_eq!(review.can_apply(id, &text), Ok(()));
    assert!(matches!(review.can_undo_apply(id, &text), Err(Refused::WrongState { .. })));
    assert_eq!(review.can_apply(id, &text.replace("wait(b);", "wait(c);")), Err(Refused::RangeChanged(id)));
    assert_eq!(review.can_apply(ThreadId(404), &text), Err(Refused::NoSuchThread(ThreadId(404))));

    let applied = review.apply_suggestion(id, &text, 4).unwrap();
    assert_eq!(review.can_undo_apply(id, &applied.text), Ok(()));
    assert_eq!(review.can_undo_apply(id, &text), Err(Refused::LinesChangedSince(id)));
    assert!(matches!(review.can_apply(id, &applied.text), Err(Refused::WrongState { state: ThreadState::Applied, .. })));
    // Asking changes nothing.
    assert_eq!(review.thread(id).unwrap().state, ThreadState::Applied);
}

#[test]
fn answers_are_the_paragraphs_that_open_with_a_threads_id() {
    let (t5, t6) = (ThreadId(5), ThreadId(6));
    let asked = [t5, t6];
    let text = "Both comments are handled.\n\
                \n\
                [t5] Added a max wait of 2 s:\n\
                `settled_within(debounce, max_wait)`.\n\
                \n\
                - **[t6]**: the doc comment says milliseconds now.\n\
                \n\
                [t7] is not mine, and [t5] in the middle of a line is not a reply.\n\
                Tests pass.";
    assert_eq!(
        parse_replies(text, &asked),
        [
            (t5, "Added a max wait of 2 s:\n`settled_within(debounce, max_wait)`.".to_string()),
            (t6, "the doc comment says milliseconds now.".to_string())
        ]
    );
    // The forms models write a reply in.
    for (text, body) in [
        ("### [t5]\n\nClamped it.", "Clamped it."),
        ("1. [t5] \u{2014} Clamped it.", "Clamped it."),
        ("> `[t5]` Clamped it.", "Clamped it."),
        ("**[t5] Clamped it.**", "Clamped it.**"),
    ] {
        assert_eq!(parse_replies(text, &asked), [(t5, body.to_string())], "{text}");
    }
    // One paragraph for two threads, a code block with a blank line inside,
    // and a second reply to the same thread.
    let text = "[t5] [t6] Both fixed with one helper:\n```rust\nfn a() {}\n\nfn b() {}\n```\nend\n\n[t5] And renamed it.";
    assert_eq!(
        parse_replies(text, &asked),
        [
            (t5, "Both fixed with one helper:\n```rust\nfn a() {}\n\nfn b() {}\n```\nend\n\nAnd renamed it.".to_string()),
            (t6, "Both fixed with one helper:\n```rust\nfn a() {}\n\nfn b() {}\n```\nend".to_string()),
        ]
    );
    // Nothing asked, an id alone, a thread that was not asked, or an id
    // inside a code block: no reply.
    assert!(parse_replies("[t5] done", &[]).is_empty());
    assert!(parse_replies("[t5]", &asked).is_empty());
    assert!(parse_replies("[t7] done", &asked).is_empty());
    assert!(parse_replies("```\n[t5] inside a fence\n```", &asked).is_empty());
}

#[test]
fn the_parsed_answers_put_threads_to_check() {
    let text = file(10);
    let mut review = Review::new();
    let first = draft(&mut review, 1, &text, 1..2, "one");
    let second = draft(&mut review, 2, &text, 3..4, "two");
    review.add_to_review(first).unwrap();
    review.add_to_review(second).unwrap();
    let message = review.send_review(false).unwrap().messages.remove(0);
    assert!(message.text.ends_with("\n\nAnswer in a thread with a paragraph that starts with its id: [t1] what you did, or why not."));
    review.agent_started_all(&worker());
    for (id, body) in parse_replies("Done.\n\n[t1] Fixed.\n\n[t2] Kept it: the caller needs it.", &message.threads) {
        review.agent_replied(id, &worker(), body, Timestamp(9), &[]).unwrap();
    }
    for id in [first, second] {
        assert_eq!(review.thread(id).unwrap().state, ThreadState::ToCheck);
    }
    assert_eq!(review.thread(second).unwrap().comments[1].body, "Kept it: the caller needs it.");
    // Adding to a thread the agent is working on keeps it working.
    let (mut review, id, _) = in_state(ThreadState::Working);
    let sent = review.reply(id, "Also keep the old name as an alias.", Timestamp(10)).unwrap();
    assert_eq!((sent.transitions[0].from, sent.transitions[0].to), (ThreadState::Working, ThreadState::Working));
    assert!(sent.messages[0].text.starts_with("[t1] crates/dove-git/src/gutter.rs:5\n> line 5\nAlso keep the old name as an alias."));
}

#[test]
fn a_reviewers_report_is_read_from_its_result() {
    let body = "<agent-report from=\"Reviewer\" agent=\"reviewer\" model=\"anthropic/claude-opus-5-5\" status=\"done\" took=\"41s\">\n\
                <output>\n\
                {\"verdict\":\"changes\",\"summary\":\"One problem.\",\"issues\":[{\"path\":\"src/lib.rs:3\",\"severity\":\"major\",\"problem\":\"Wraps.\",\"fix\":\"Clamp.\"}]}\n\
                </output>\n\
                </agent-report>";
    let report = ReviewerReport::from_result(body).unwrap();
    assert_eq!((report.verdict, report.issues.len(), report.issues[0].location()), (Verdict::Changes, 1, ("src/lib.rs", 2..3)));
    // In a fence, or bare.
    assert!(ReviewerReport::from_result("```json\n{\"verdict\":\"approve\"}\n```").is_some_and(|report| report.issues.is_empty()));
    // A worker's result is not a report.
    assert_eq!(
        ReviewerReport::from_result(
            "<agent-report from=\"Worker\" agent=\"worker\" status=\"done\">\n<output>\nDone: {three} edits.\n</output>\n</agent-report>"
        ),
        None
    );
    assert_eq!(ReviewerReport::from_result("no output"), None);
}
