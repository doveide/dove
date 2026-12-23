//! One review, several views: what the Changes pane and the other view do
//! to the same threads, and what becomes of a comment's answer when the
//! view it was sent from is gone.

use std::prelude::rust_2024::test;

use dove_agents::{Command, CompactionEvent, Event, Item, Status};
use dove_review::Side as ReviewSide;
use gpui_test::TestAppContext;

use super::link::{revive_request, send_to_worker};
use super::*;
use crate::{
    agents::tests::{end, feed, live_session},
    changes::{Who, edits::tests::edit},
};

type Commands = smol::channel::Receiver<Command>;

fn setup(cx: &TestAppContext) -> (Entity<AgentSession>, Commands) {
    let (session, commands) = live_session();
    let session = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::init(crate::theme::ThemeKey::dark(), cx);
        cx.new(|_| session)
    });
    (session, commands)
}

/// A view of the lead's change of `session`, as a pane makes it: a diff
/// with the review's threads on its rows.
fn view(session: &Entity<AgentSession>, store: &Store, cx: &mut App) -> (Entity<ReviewThreads>, Entity<DiffSurface>) {
    view_of(session, Span::Session, store, cx)
}

/// [`view`] of the lead's edits `span`.
fn view_of(session: &Entity<AgentSession>, span: Span, store: &Store, cx: &mut App) -> (Entity<ReviewThreads>, Entity<DiffSurface>) {
    let set = cx.new(|cx| ChangeSet::agent(session.clone(), Who::Lead, span, cx));
    let surface = cx.new(|cx| DiffSurface::new(set.clone(), cx));
    let threads = cx.new(|cx| ReviewThreads::new(set, &surface, Some(store.clone()), PathBuf::from("."), cx));
    let slots = threads.read(cx).host_slots(threads.downgrade());
    surface.update(cx, |surface, cx| surface.set_host(Some(slots), cx));
    (threads, surface)
}

/// A comment written in `view`, as far as a draft with words in it.
fn comment(view: &Entity<ReviewThreads>, body: &str, cx: &mut App) -> ThreadId {
    view.update(cx, |view, cx| {
        let to = view.address(None, cx);
        let id = view.edit(cx, |review| {
            let id = review.next_id();
            review.start_draft(id, Anchor::capture("src/a.rs", ReviewSide::New, 0..1, "a\n", 0), to, now()).unwrap();
            review.edit_body(id, body).unwrap();
            id
        });
        view.changed(None, cx);
        id
    })
}

/// Send now, from `view`.
fn send(view: &Entity<ReviewThreads>, id: ThreadId, cx: &mut App) {
    view.update(cx, |view, cx| {
        let sent = view.edit(cx, |review| review.send_now(id)).unwrap();
        view.dispatch(sent, true, cx);
    });
}

fn state(view: &Entity<ReviewThreads>, id: ThreadId, cx: &App) -> Option<ThreadState> {
    view.read(cx).review().thread(id).map(|thread| thread.state)
}

fn answer(session: &Entity<AgentSession>, text: String, cx: &mut App) {
    let answer = Item::Assistant { id: "a1".into(), text };
    feed(session, vec![Event::ItemAdded(answer), Event::Status(Status::Done)], cx);
}

fn sent(commands: &Commands) -> Vec<String> {
    std::iter::from_fn(|| commands.try_recv().ok())
        .map(|command| match command {
            Command::Prompt { text, .. } => format!("prompt {text}"),
            Command::Steer { text, .. } => format!("steer {text}"),
            Command::Cancel => "cancel".to_string(),
            other => format!("{other:?}"),
        })
        .collect()
}

/// The other view and the Changes pane each send a comment in the same
/// turn; the agent answers both. Each view used to follow its own comment
/// in its own copy of the review and hand the whole copy to the other, so
/// one answer overwrote the other.
#[test]
fn two_views_that_each_sent_a_comment_both_get_their_answers() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, _changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| feed(&session, vec![Event::Status(Status::Working)], cx));
    let first = cx.update(|cx| comment(&other, "From the other view.", cx));
    cx.run_until_parked();
    cx.update(|cx| send(&other, first, cx));
    cx.run_until_parked();
    let second = cx.update(|cx| comment(&changes, "From Changes.", cx));
    assert_ne!(first, second, "the second view numbers its thread after the first's");
    cx.run_until_parked();
    cx.update(|cx| send(&changes, second, cx));
    cx.run_until_parked();
    cx.update(|cx| answer(&session, format!("[{first}] Done.\n\n[{second}] Done too."), cx));
    cx.run_until_parked();
    cx.update(|cx| {
        for view in [&other, &changes] {
            assert_eq!(state(view, first, cx), Some(ThreadState::ToCheck));
            assert_eq!(state(view, second, cx), Some(ThreadState::ToCheck));
            let review = view.read(cx).review();
            assert_eq!(review.thread(first).unwrap().comments.last().unwrap().body, "Done.");
            assert_eq!(review.thread(second).unwrap().comments.last().unwrap().body, "Done too.");
        }
    });
}

/// Two comments started in two views before either has drawn the other's
/// are two threads: the id is the review's, not the view's idea of it.
#[test]
fn comments_started_in_two_views_at_once_are_two_threads() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, _changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    let (first, second) = cx.update(|cx| (comment(&other, "One.", cx), comment(&changes, "Two.", cx)));
    cx.run_until_parked();
    assert_ne!(first, second);
    cx.update(|cx| {
        for view in [&other, &changes] {
            let bodies: Vec<&str> = view.read(cx).review().threads().iter().map(|thread| thread.comments[0].body.as_str()).collect();
            assert_eq!(bodies, ["One.", "Two."]);
        }
    });
}

/// The view a comment was sent from closes (its pane moved on to another
/// change, its tab was left, its window popped out) before the agent
/// answers. The answer used to be followed by that view alone and was lost
/// with it; the thread stayed "working" for good.
#[test]
fn an_answer_arrives_after_the_view_that_sent_the_comment_closed() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (changes, diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| feed(&session, vec![Event::Status(Status::Working)], cx));
    let id = cx.update(|cx| comment(&changes, "Check the deadline.", cx));
    cx.update(|cx| send(&changes, id, cx));
    cx.run_until_parked();
    drop((changes, diff));
    cx.run_until_parked();
    cx.update(|cx| assert!(ReviewDoc::live(&store, cx).is_some(), "a review with a message out is kept"));
    cx.update(|cx| answer(&session, format!("[{id}] It is now."), cx));
    cx.run_until_parked();
    // Answered and written, and not kept any longer.
    cx.update(|cx| assert!(ReviewDoc::live(&store, cx).is_none()));
    let saved = store.load().unwrap().review;
    assert_eq!(saved.thread(id).map(|thread| thread.state), Some(ThreadState::ToCheck));
    assert_eq!(saved.thread(id).unwrap().comments.last().unwrap().body, "It is now.");
    // A view opened afterwards finds it.
    let (again, _diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(state(&again, id, cx), Some(ThreadState::ToCheck)));
}

/// A view opened while another's comment is out shows the agent at work on
/// it and gets the answer: it is the same review, not a copy of it.
#[test]
fn a_view_opened_later_follows_what_an_earlier_one_sent() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| feed(&session, vec![Event::Status(Status::Working)], cx));
    let id = cx.update(|cx| comment(&other, "Check the deadline.", cx));
    cx.update(|cx| send(&other, id, cx));
    cx.run_until_parked();
    let (changes, _changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(changes.read(cx).doc().read(cx).flight_of(id).is_some());
        assert_eq!(other.read(cx).doc(), changes.read(cx).doc());
    });
    cx.update(|cx| answer(&session, format!("[{id}] It is now."), cx));
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(state(&changes, id, cx), Some(ThreadState::ToCheck)));
}

/// A view changes a thread while another view shows the review, each from
/// inside its own update, back and forth, with their diffs asking for the
/// rows: a view that pushed its change into the other one from there
/// updated an entity that was being updated, and dove went down.
#[test]
fn views_of_one_review_change_it_in_turn() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    let id = cx.update(|cx| comment(&other, "Rename this.", cx));
    // No pause between them: the second view acts on what the first did
    // before either has heard of the other's change.
    cx.update(|cx| {
        other.update(cx, |view, cx| {
            view.edit(cx, |review| review.add_to_review(id)).unwrap();
            view.changed(None, cx);
        });
        changes.update(cx, |view, cx| {
            assert_eq!(view.doc.read(cx).review().thread(id).map(|thread| thread.state), Some(ThreadState::Pending));
            view.edit(cx, |review| review.remove_from_review(id)).unwrap();
            view.changed(None, cx);
        });
        other.update(cx, |view, cx| view.address_to(id, Agent::new("other", "Other"), cx));
        for diff in [&other_diff, &changes_diff] {
            diff.update(cx, |diff, cx| diff.host_changed(None, cx));
        }
    });
    cx.run_until_parked();
    cx.update(|cx| {
        for view in [&other, &changes] {
            let thread = view.read(cx).review().thread(id).unwrap().clone();
            assert_eq!(thread.state, ThreadState::Draft);
            assert_eq!(thread.addressed_to.map(|agent| agent.name), Some("Other".to_string()));
            // Each view lays the thread out on its own diff.
            assert_eq!(view.read(cx).rows.borrow().values().map(Vec::len).sum::<usize>(), 0, "src/a.rs is not a file of this change");
        }
    });
}

/// Stop on a card in a view that did not send the comment stops the agent.
#[test]
fn any_view_stops_the_agent_working_on_a_thread() {
    let cx = TestAppContext::single();
    let (session, commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, _changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    let id = cx.update(|cx| comment(&other, "Check the deadline.", cx));
    cx.update(|cx| send(&other, id, cx));
    cx.run_until_parked();
    // The agent takes the message up and starts on it.
    let text = sent(&commands)
        .into_iter()
        .find_map(|command| command.strip_prefix("prompt ").map(str::to_owned))
        .expect("the comment went out as a prompt");
    cx.update(|cx| {
        let asked = Item::User { id: "u1".into(), text, attachments: Vec::new() };
        let working = Item::Assistant { id: "a1".into(), text: "Looking.".into() };
        feed(&session, vec![Event::Status(Status::Working), Event::ItemAdded(asked), Event::ItemAdded(working)], cx);
    });
    cx.run_until_parked();
    cx.update(|cx| assert_eq!(state(&changes, id, cx), Some(ThreadState::Working)));
    cx.update(|cx| changes.update(cx, |view, cx| view.stop_agent(id, cx)));
    cx.run_until_parked();
    assert_eq!(sent(&commands), ["cancel"]);
    cx.update(|cx| {
        for view in [&other, &changes] {
            assert_eq!(state(view, id, cx), Some(ThreadState::Open));
            assert!(view.read(cx).doc().read(cx).flight_of(id).is_none());
        }
        assert!(ReviewDoc::live(&store, cx).is_some(), "the views keep it");
    });
}

/// A comment is written in one view at a time: opened in a second view it
/// closes in the first, with the words written so far; the view that
/// closes last keeps it as a draft.
#[test]
fn a_comment_being_written_moves_to_the_view_that_opens_it() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let window = cx.update(|cx| cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Empty)).unwrap());
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    let id = cx.update(|cx| comment(&other, "Half a thou", cx));
    let open = |view: &Entity<ReviewThreads>, cx: &mut App| {
        let view = view.clone();
        window.update(cx, |_, window, cx| view.update(cx, |view, cx| view.open_composer(id, window, cx))).unwrap();
    };
    cx.update(|cx| open(&other, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(other.read(cx).composer.is_some());
        assert_eq!(other.read(cx).doc().read(cx).writer(id), Some(other.entity_id()));
    });
    cx.update(|cx| open(&changes, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(other.read(cx).composer.is_none(), "the first view let go");
        let composer = changes.read(cx).composer.as_ref().expect("the second view writes it");
        assert_eq!(composer.body.read(cx).value().as_ref(), "Half a thou");
        assert_eq!(changes.read(cx).doc().read(cx).writer(id), Some(changes.entity_id()));
    });
    // The pane writing it closes: the draft stays, as one line.
    let closed = changes.downgrade();
    drop((changes, changes_diff));
    cx.run_until_parked();
    assert!(closed.upgrade().is_none(), "the view is gone");
    // What a closing view does happens when the app next turns.
    cx.update(|_| {});
    cx.run_until_parked();
    cx.update(|cx| {
        let thread = other.read(cx).review().thread(id).unwrap().clone();
        assert_eq!((thread.state, thread.kept), (ThreadState::Draft, true));
        assert_eq!(thread.comments[0].body, "Half a thou");
    });
}

/// What is written a moment after a change is the one review, once: the
/// views do not each write their own.
#[test]
fn the_review_is_written_once_for_all_its_views() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (other, _other_diff) = cx.update(|cx| view(&session, &store, cx));
    let (changes, _changes_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    let first = cx.update(|cx| comment(&other, "One.", cx));
    let second = cx.update(|cx| comment(&changes, "Two.", cx));
    cx.executor().advance_clock(SAVE_PAUSE * 2);
    cx.run_until_parked();
    let saved = store.load().unwrap().review;
    assert_eq!(saved.threads().iter().map(|thread| thread.id).collect::<Vec<_>>(), [first, second]);
    cx.update(|cx| assert!(has_threads(&store, cx)));
}

/// A review for a worker that is not running is written to through its
/// lead: a prompt while the lead is idle, a steer while it works.
#[test]
fn a_review_for_a_worker_that_finished_goes_through_its_lead() {
    let cx = TestAppContext::single();
    let (session, commands) = setup(&cx);
    let worker: Arc<str> = "Server".into();
    cx.update(|cx| send_to_worker(&session, &worker, "Why a clamp?".into(), Vec::new(), cx));
    cx.update(|cx| feed(&session, vec![Event::Status(Status::Working)], cx));
    cx.update(|cx| send_to_worker(&session, &worker, "And here?".into(), Vec::new(), cx));
    assert_eq!(
        sent(&commands),
        [format!("prompt {}", revive_request("Server", "Why a clamp?")), format!("steer {}", revive_request("Server", "And here?"))]
    );
}

/// "Show full" on an earlier edit opens a view of that edit alone on the
/// same review. Opening it remapped every thread onto that edit's older
/// text: the threads moved to its line numbers, and the ones on lines a
/// later edit wrote were marked outdated for good.
#[test]
fn a_view_of_an_earlier_edit_leaves_the_threads_where_they_are() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let (first, now_text) = ("a\nb\nc\n", "x\na\nb\nc\n");
    cx.update(|cx| {
        let edits = [edit("e1", "src/a.rs", None, first), edit("e2", "src/a.rs", Some(first), now_text)];
        feed(&session, edits.into_iter().map(|call| Event::ItemAdded(Item::Tool(call))).collect(), cx);
    });
    let store = Store::in_memory();
    let (whole, _whole_diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    // One thread on the line the second edit added, one on a line both have.
    cx.update(|cx| {
        whole.update(cx, |view, cx| {
            let to = view.address(None, cx);
            view.doc().clone().update(cx, |doc, cx| doc.set_base("src/a.rs", Arc::from(now_text), false, cx));
            view.edit(cx, |review| {
                for line in [0, 1] {
                    let id = review.next_id();
                    review
                        .start_draft(id, Anchor::capture("src/a.rs", ReviewSide::New, line..line + 1, now_text, 2), to.clone(), now())
                        .unwrap();
                    review.edit_body(id, "Why?").unwrap();
                    review.add_to_review(id).unwrap();
                }
            });
            view.changed(None, cx);
        });
    });
    cx.run_until_parked();
    let before = cx.update(|cx| whole.read(cx).review().threads().to_vec());
    let (part, _part_diff) = cx.update(|cx| view_of(&session, Span::Edits { first: 1, last: 1 }, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| {
        let part = part.read(cx);
        assert!(part.set.read(cx).shows_part() && part.ids.contains_key("src/a.rs"), "the part view shows the first edit to src/a.rs");
        assert_eq!(part.doc(), whole.read(cx).doc());
        assert_eq!(whole.read(cx).review().threads(), before.as_slice());
        assert_eq!(whole.read(cx).doc().read(cx).base("src/a.rs").map(|base| &**base), Some(now_text));
    });
}

/// The chat is reopened from history after its agent block was closed: a
/// new session with the old one's id, while a view of the review is still
/// open on the old one. The review kept the ended session, and every Send
/// said it had ended.
#[test]
fn a_review_opened_for_a_reopened_chat_sends_to_its_live_session() {
    let cx = TestAppContext::single();
    let (closed, _closed_commands) = setup(&cx);
    let store = Store::in_memory();
    cx.update(|cx| feed(&closed, vec![Event::SessionId("s1".into())], cx));
    let (_old_view, _old_diff) = cx.update(|cx| view(&closed, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| end(&closed, cx));
    let (reopened, commands) = live_session();
    let reopened = cx.update(|cx| cx.new(|_| reopened));
    cx.update(|cx| feed(&reopened, vec![Event::SessionId("s1".into())], cx));
    let (changes, _diff) = cx.update(|cx| view(&reopened, &store, cx));
    cx.run_until_parked();
    let id = cx.update(|cx| comment(&changes, "Check the deadline.", cx));
    cx.update(|cx| send(&changes, id, cx));
    cx.run_until_parked();
    let sent = sent(&commands);
    assert!(sent.iter().any(|command| command.starts_with("prompt ") && command.contains("Check the deadline.")), "{sent:?}");
}

/// A sent comment the agent has not started on is dropped (its suggestion
/// applied by hand): nothing waits for its answer, and the review is let go
/// with its last view. It used to be held for the rest of the run.
#[test]
fn a_review_with_nothing_left_to_follow_is_let_go() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (changes, diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| feed(&session, vec![Event::Status(Status::Working)], cx));
    let id = cx.update(|cx| comment(&changes, "Check the deadline.", cx));
    cx.update(|cx| send(&changes, id, cx));
    cx.run_until_parked();
    cx.update(|cx| changes.read(cx).doc().clone().update(cx, |doc, cx| doc.unfollow(id, cx)));
    drop((changes, diff));
    cx.run_until_parked();
    cx.update(|_| {});
    cx.run_until_parked();
    cx.update(|cx| assert!(ReviewDoc::live(&store, cx).is_none()));
}

/// A comment waits in the session's queue behind a compaction, and the
/// session is closed before it goes out. The review followed it for good,
/// waiting for the agent to take it up, and was held for the rest of the
/// run.
#[test]
fn a_message_that_never_went_out_is_not_followed_past_its_session() {
    let cx = TestAppContext::single();
    let (session, _commands) = setup(&cx);
    let store = Store::in_memory();
    let (changes, diff) = cx.update(|cx| view(&session, &store, cx));
    cx.run_until_parked();
    cx.update(|cx| feed(&session, vec![Event::Compaction(CompactionEvent::Started { turns: 0 })], cx));
    let id = cx.update(|cx| comment(&changes, "Check the deadline.", cx));
    cx.update(|cx| send(&changes, id, cx));
    cx.run_until_parked();
    cx.update(|cx| assert!(changes.read(cx).doc().read(cx).flight_of(id).is_some(), "the comment is followed"));
    drop((changes, diff));
    cx.run_until_parked();
    cx.update(|cx| assert!(ReviewDoc::live(&store, cx).is_some(), "a review with a message out is kept"));
    cx.update(|cx| end(&session, cx));
    cx.run_until_parked();
    cx.update(|cx| assert!(ReviewDoc::live(&store, cx).is_none()));
}
