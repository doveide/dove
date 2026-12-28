//! The bus on its own: routing, delivery, briefings, waits, questions, the
//! board, channels and persistence.

use core::prelude::v1::test;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use dove_agent_model::{Event, MessageKind, TaskState};
use dove_llm::AbortSignal;

use super::*;

/// Events a root's UI got.
#[derive(Clone, Default)]
struct Ui(Arc<Mutex<Vec<Event>>>);

impl Ui {
    fn emit(&self) -> Emit {
        let events = self.0.clone();
        Arc::new(move |event| events.lock().unwrap().push(event))
    }

    fn messages(&self) -> Vec<(String, String, String, MessageKind)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::AgentMessage { from, to, body, kind, .. } => Some((from.to_string(), to.to_string(), body.clone(), *kind)),
                _ => None,
            })
            .collect()
    }

    fn boards(&self) -> Vec<Vec<BoardTask>> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::TaskBoard { tasks } => Some(tasks.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Counts pings.
fn pinged(member: &Member) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    member.connect(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    count
}

struct Team {
    ui: Ui,
    lead: Arc<Member>,
    workers: Vec<Arc<Member>>,
    reviewer: Arc<Member>,
}

/// A lead with Worker1..3 (`worker`) and Reviewer1 (`reviewer`), all working.
fn team() -> Team {
    let hub = Hub::new();
    let ui = Ui::default();
    let lead = hub.join_root(None, None, ui.emit());
    lead.set_presence(Presence::Working, Some("fake/opus"));
    let workers: Vec<_> = (1..=3).map(|n| lead.join_child(&format!("Worker{n}"), "worker", "fake/sonnet", None)).collect();
    let reviewer = lead.join_child("Reviewer1", "reviewer", "fake/haiku", None);
    for member in workers.iter().chain([&reviewer]) {
        member.set_presence(Presence::Working, None);
    }
    Team { ui, lead, workers, reviewer }
}

#[test]
fn the_brief_reaches_agents_at_work_and_later_ones_and_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!("dove-flock-brief-{}", uuid::Uuid::now_v7()));
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let ui = Ui::default();
    let lead = Hub::new().join_root(Some(sessions.clone()), Some("s1"), ui.emit());
    lead.working_on("Add a dark theme to the settings page");
    let early = lead.join_child("Early", "worker", "m", None);
    early.set_presence(Presence::Working, None);
    let pings = pinged(&early);
    let first = early.take_brief().unwrap();
    assert!(first.contains("the user asked of the whole team: \"Add a dark theme to the settings page\""), "{first}");
    assert_eq!(early.take_brief(), None);

    let sent = lead.send(Some("#brief"), "tests: never run them against the real config", None, false, &[]).unwrap();
    assert_eq!((sent.channel.as_deref(), sent.receipts.len()), (Some("#brief"), 0));
    early.send(Some("#Brief"), "[CONTRACT:theme] Theme::load(name) in src/theme.rs", None, false, &[]).unwrap();
    assert_eq!(pings.load(Ordering::SeqCst), 0, "nobody is woken for it");
    assert_eq!(
        early.take_brief().unwrap(),
        "<flock-briefing>\nNew in the team's brief:\n- tests: never run them against the real config (@Flock)\n</flock-briefing>"
    );
    let late = lead.join_child("Late", "worker", "m", None).take_brief().unwrap();
    assert!(
        late.contains("The team's brief, settled for everyone:\n- tests: never") && late.contains("in src/theme.rs (@Early)"),
        "{late}"
    );
    assert!(lead.take_brief().unwrap().contains("- theme: Theme::load(name)"));
    assert_eq!(ui.messages()[0].1, "#brief", "the user sees it");
    let long = lead.send(Some("#brief"), &"x".repeat(500), None, false, &[]).unwrap_err();
    assert!(long.contains("at most 400 characters (this one has 500)"), "{long}");
    drop((early, lead));

    let lead = Hub::new().join_root(Some(sessions), Some("s1"), ui.emit());
    assert_eq!(lead.take_brief(), None, "its transcript has it");
    let next = lead.join_child("Next", "worker", "m", None).take_brief().unwrap();
    assert!(next.contains("- tests: never run them") && next.contains("- theme: Theme::load(name)"), "{next}");
    drop(lead);
    let _ = std::fs::remove_dir_all(dir);
}

/// `member`'s messages as the database has them, without reading them.
fn stored(member: &Member) -> Vec<Stored> {
    let st = member.hub.lock();
    let (_, run) = st.run_of(member.key).unwrap();
    run.store.inbox(&run.session, &member.name, false, 100).unwrap()
}

fn names(sent: &Sent) -> Vec<String> {
    sent.receipts.iter().map(|(name, _)| name.to_string()).collect()
}

#[test]
fn addresses_route_to_parent_children_everyone_roles_and_names() {
    let t = team();
    let w1 = &t.workers[0];
    assert_eq!(names(&w1.send(Some("@parent"), "hi", None, false, &[]).unwrap()), ["Flock"]);
    assert_eq!(names(&t.lead.send(Some("@children"), "go", None, false, &[]).unwrap()), ["Worker1", "Worker2", "Worker3", "Reviewer1"]);
    let everyone = w1.send(Some("#flock"), "news", None, false, &[]).unwrap();
    assert_eq!(everyone.channel.as_deref(), Some("#flock"));
    assert_eq!(names(&everyone), ["Flock", "Worker2", "Worker3", "Reviewer1"]);
    assert_eq!(names(&w1.send(Some("@all"), "same", None, false, &[]).unwrap()).len(), 4);
    assert_eq!(names(&t.reviewer.send(Some("@worker"), "review ready", None, false, &[]).unwrap()), ["Worker1", "Worker2", "Worker3"]);
    assert_eq!(names(&w1.send(Some("@lead"), "to the lead", None, false, &[]).unwrap()), ["Flock"]);
    assert_eq!(names(&w1.send(Some("worker2, @Worker3"), "pair", None, false, &[]).unwrap()), ["Worker2", "Worker3"]);

    let errors = [
        w1.send(Some("Worker1"), "me", None, false, &[]).unwrap_err(),
        w1.send(Some("Nobody"), "?", None, false, &[]).unwrap_err(),
        t.lead.send(Some("@parent"), "?", None, false, &[]).unwrap_err(),
        w1.send(Some("@children"), "?", None, false, &[]).unwrap_err(),
        w1.send(Some("Worker2"), "  ", None, false, &[]).unwrap_err(),
    ];
    assert!(errors[0].contains("That's you"), "{}", errors[0]);
    assert!(errors[1].contains("No agent `Nobody`") && errors[1].contains("@Worker2"), "{}", errors[1]);
    assert!(errors[2].contains("no parent"), "{}", errors[2]);
    assert!(errors[3].contains("no live workers"), "{}", errors[3]);
    assert!(errors[4].contains("empty"), "{}", errors[4]);

    // The UI sees every message, with its recipients.
    let seen = t.ui.messages();
    assert_eq!(seen[0], ("Worker1".into(), "Flock".into(), "hi".into(), MessageKind::Message));
    assert_eq!(seen[2].1, "#flock");
}

#[test]
fn busy_recipients_get_a_briefing_idle_ones_are_woken_unless_wake_is_off() {
    let t = team();
    let (w1, w2) = (&t.workers[0], &t.workers[1]);
    let pings = pinged(&t.lead);

    let busy = w1.send(Some("@parent"), "working on it", None, false, &[]).unwrap();
    assert_eq!(busy.receipts[0].1, Receipt::NextStep);
    assert_eq!(pings.load(Ordering::SeqCst), 1);

    t.lead.set_presence(Presence::Idle, None);
    assert_eq!(w1.send(Some("@parent"), "done", None, false, &[]).unwrap().receipts[0].1, Receipt::Woken);
    t.lead.set_wake(false);
    assert!(!t.lead.wakes());
    assert_eq!(w2.send(Some("@parent"), "also done", None, false, &[]).unwrap().receipts[0].1, Receipt::Queued);
    assert_eq!(pings.load(Ordering::SeqCst), 3, "every message pings; the loop decides whether to wake");

    assert!(t.lead.has_pending());
    let briefing = t.lead.briefing().unwrap();
    assert!(briefing.starts_with("<flock-briefing>\nNew messages for @Flock."), "{briefing}");
    assert!(briefing.contains(&format!("- Message #{} from @Worker1: working on it\n", busy.id)), "{briefing}");
    assert!(briefing.contains("from @Worker2: also done"), "{briefing}");
    assert!(briefing.ends_with("</flock-briefing>"));
    // Delivered once; still unread for `inbox`.
    assert_eq!(t.lead.briefing(), None);
    assert!(!t.lead.has_pending());
    let before = stored(&t.lead);
    assert!(before.iter().all(|row| row.delivered_at.is_some() && row.read_at.is_none()));
    let unread = t.lead.inbox(true, 20, Duration::ZERO, &AbortSignal::default()).unwrap();
    assert_eq!(unread.len(), 3);
    assert!(unread.iter().all(|row| row.read_at.is_some()));
    assert!(stored(&t.lead).iter().all(|row| row.read_at.is_some()));
    assert!(t.lead.inbox(true, 20, Duration::ZERO, &AbortSignal::default()).unwrap().is_empty());
}

#[test]
fn briefings_put_what_blocks_someone_first_and_stay_within_budget() {
    let t = team();
    let (w1, w2) = (&t.workers[0], &t.workers[1]);
    w1.send(Some("Worker2"), &"x".repeat(5000), None, false, &[]).unwrap();
    for n in 0..20 {
        w1.send(Some("Worker2"), &format!("note {n} {}", "y".repeat(600)), None, false, &[]).unwrap();
    }
    let ack = w1.send(Some("Worker2"), "read this", None, true, &[]).unwrap();
    let briefing = w2.briefing().unwrap();
    assert!(briefing.len() <= BRIEFING_CHARS + 200, "{}", briefing.len());
    let first = briefing.lines().nth(2).unwrap();
    assert_eq!(first, format!("- Message #{} from @Worker1 [ack requested: `ack` {}]: read this", ack.id, ack.id));
    assert!(briefing.contains("… (cut; `inbox` has the rest)"));
    assert!(briefing.contains("more unread: call `inbox`."), "{briefing}");
    // What didn't fit is unread and undelivered, for `inbox`.
    assert!(stored(w2).iter().any(|row| row.delivered_at.is_none()));
    let unread = w2.inbox(true, 100, Duration::ZERO, &AbortSignal::default()).unwrap();
    assert_eq!(unread.len(), 22);
    let acked = w2.ack(ack.id).unwrap();
    assert_eq!(acked.from, "Worker1");
    assert!(w1.ack(ack.id).unwrap_err().contains("wasn't sent to you"));
}

#[test]
fn a_mailbox_keeps_the_newest_hundred() {
    let t = team();
    let (w1, w2) = (&t.workers[0], &t.workers[1]);
    let ids: Vec<i64> = (0..150).map(|n| w1.send(Some("Worker2"), &format!("m{n}"), None, false, &[]).unwrap().id).collect();
    let st = w2.hub.lock();
    let pending: Vec<i64> = st.seats[&w2.key].pending.iter().copied().collect();
    drop(st);
    assert_eq!(pending.len(), MAILBOX_CAP);
    assert_eq!(pending, ids[50..]);
    // The dropped ones are still unread in the database.
    assert_eq!(w2.inbox(true, 100, Duration::ZERO, &AbortSignal::default()).unwrap().len(), 100);
    assert_eq!(w2.inbox(true, 100, Duration::ZERO, &AbortSignal::default()).unwrap().len(), 50);
}

#[test]
fn inbox_long_polls_until_a_message_the_timeout_or_abort() {
    let t = team();
    let w1 = t.workers[0].clone();
    let w2 = t.workers[1].clone();
    let started = Instant::now();
    assert!(w2.inbox(true, 20, Duration::from_millis(150), &AbortSignal::default()).unwrap().is_empty());
    assert!(started.elapsed() >= Duration::from_millis(150));

    let sender = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        w1.send(Some("Worker2"), "here you go", None, false, &[]).unwrap()
    });
    let started = Instant::now();
    let got = w2.inbox(true, 20, Duration::from_secs(10), &AbortSignal::default()).unwrap();
    let sent = sender.join().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].body, "here you go");
    assert!(got[0].read_at.is_some());
    assert!(started.elapsed() < Duration::from_secs(5));
    // The wait took it: no briefing repeats it.
    assert_eq!(sent.receipts[0].1, Receipt::Waiting);
    assert_eq!(w2.briefing(), None);

    let abort = AbortSignal::default();
    let trigger = abort.clone();
    let aborter = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        trigger.abort();
    });
    let started = Instant::now();
    assert_eq!(w2.inbox(true, 20, Duration::from_secs(30), &abort).unwrap_err(), "Aborted.");
    assert!(started.elapsed() < Duration::from_secs(5));
    aborter.join().unwrap();
}

#[test]
fn ask_blocks_until_the_answer_and_times_out_or_fails_cleanly() {
    let t = team();
    let w1 = t.workers[0].clone();
    let w2 = t.workers[1].clone();
    let answerer = thread::spawn(move || {
        let got = w2.inbox(true, 20, Duration::from_secs(10), &AbortSignal::default()).unwrap();
        let question = got.iter().find(|row| row.kind == MessageKind::Question).unwrap();
        assert_eq!(question.body, "which port?");
        assert!(w2.answer(question.id, "8080").is_ok());
        assert!(w2.answer(question.id, "again").unwrap_err().contains("answered already"));
        question.id
    });
    let asked = w1.ask("Worker2", "which port?", Duration::from_secs(10), &AbortSignal::default()).unwrap();
    let question = answerer.join().unwrap();
    let Asked::Answered { question: id, answer } = asked else { panic!("{asked:?}") };
    assert_eq!((id, answer.body.as_str(), answer.from.as_str(), answer.reply_to), (question, "8080", "Worker2", Some(question)));
    assert_eq!(w1.briefing(), None, "the answer came back through the wait");

    // Nobody answers: control comes back.
    let started = Instant::now();
    let timed = w1.ask("Worker3", "still there?", Duration::from_millis(150), &AbortSignal::default()).unwrap();
    assert!(matches!(timed, Asked::TimedOut { ref to, .. } if &**to == "Worker3"));
    assert!(started.elapsed() >= Duration::from_millis(150));
    // A late answer arrives as mail.
    let late = t.workers[2].inbox(true, 20, Duration::ZERO, &AbortSignal::default()).unwrap();
    t.workers[2].answer(late[0].id, "yes").unwrap();
    assert!(w1.briefing().unwrap().contains(&format!("Answer #{} from @Worker3 (reply to #{}): yes", late[0].id + 1, late[0].id)));

    // Only the asked agent answers; questions only to one agent.
    assert!(t.reviewer.answer(question, "me too").unwrap_err().contains("asked of someone else"));
    assert!(w1.ask("@worker", "all?", Duration::from_millis(10), &AbortSignal::default()).unwrap_err().contains("Ask one agent"));

    // The target finishes without answering.
    let reviewer = t.reviewer.clone();
    let leaver = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        reviewer.leave();
    });
    let error = w1.ask("Reviewer1", "review?", Duration::from_secs(10), &AbortSignal::default()).unwrap_err();
    assert!(error.contains("@Reviewer1 finished without answering"), "{error}");
    leaver.join().unwrap();
}

#[test]
fn agents_that_yielded_are_gone() {
    let t = team();
    t.workers[1].leave();
    let error = t.workers[0].send(Some("Worker2"), "hello?", None, false, &[]).unwrap_err();
    assert!(error.contains("@Worker2 has finished (it yielded)"), "{error}");
    assert!(error.ends_with("@Flock can give it more work."), "{error}");
    let error = t.lead.send(Some("Worker2"), "hello?", None, false, &[]).unwrap_err();
    assert!(error.ends_with("`task` with `resume: \"Worker2\"` gives it more work."), "{error}");
    assert_eq!(names(&t.workers[0].send(Some("#flock"), "all", None, false, &[]).unwrap()), ["Flock", "Worker3", "Reviewer1"]);
    let roster = t.lead.roster().unwrap();
    assert!(roster.contains("- @Worker2 (your worker) — worker, done"), "{roster}");
    assert!(roster.contains("- @Flock (you) — lead, working, fake/opus"), "{roster}");
    assert!(roster.contains("- @Worker1 (your worker) — worker, working, fake/sonnet"), "{roster}");
    let sibling = t.workers[0].roster().unwrap();
    assert!(sibling.contains("- @Flock (your parent)") && sibling.contains("- @Worker3 (sibling)"), "{sibling}");
}

#[test]
fn agents_shows_what_each_is_doing_and_the_files_it_changed() {
    let t = team();
    t.lead.working_on("Add a dark theme to the settings page");
    for (worker, task, file) in [(&t.workers[0], "write the parser", "src/parse.rs"), (&t.workers[1], "write the lexer", "src/lex.rs")] {
        worker.record_start("worker", None, task);
        worker.record_activity(&format!("edit: {file}"), &[file.into()]);
    }
    t.workers[0].record_activity("$ cargo test", &[]);
    let roster = t.lead.roster().unwrap();
    assert!(roster.contains("— task: \"write the parser\"; now: $ cargo test; changed: src/parse.rs\n"), "{roster}");
    assert!(roster.contains("— task: \"write the lexer\"; now: edit: src/lex.rs; changed: src/lex.rs\n"), "{roster}");
    // One that finished has only what it left behind.
    t.workers[1].finish("", true, End::Done);
    let seen = t.workers[0].roster().unwrap();
    assert!(seen.contains("@Worker2 (sibling) — worker, done, fake/sonnet; changed: src/lex.rs\n"), "{seen}");
    assert!(seen.contains("@Flock (your parent) — lead, working, fake/opus — task: \"Add a dark theme"), "{seen}");
}

#[test]
fn an_agent_hears_of_peers_that_join_and_finish_and_change_its_files() {
    let t = team();
    let (one, two) = (&t.workers[0], &t.workers[1]);
    assert_eq!(one.take_peers(), None, "its prompt names them first");
    one.prompt_block();
    assert_eq!(one.take_peers(), None);
    let pings = pinged(one);
    let docs = t.lead.join_child("Docs", "worker", "m", None);
    docs.record_start("worker", None, "write the docs");
    two.record_start("worker", None, "write the lexer");
    two.record_activity("edit", &["src/lex.rs".into()]);
    two.finish("", true, End::Done);
    let _own = one.join_child("Helper", "worker", "m", None);
    assert_eq!(
        one.take_peers().unwrap(),
        "<flock-briefing>\nJoined: @Docs (\"write the docs\").\nFinished: @Worker2 (changed src/lex.rs).\n</flock-briefing>"
    );
    assert_eq!((one.take_peers(), t.lead.take_peers()), (None, None), "once, and not to the lead");
    docs.finish("", true, End::Failed);
    assert!(one.take_peers().unwrap().contains("Finished: @Docs (failed)."));

    // Two agents of one team on one file: the one that isn't there any more is told.
    let file = std::env::temp_dir().join("dove-team-lap/a.rs");
    for member in [&t.lead, one, &t.workers[2], one] {
        member.changed(std::slice::from_ref(&file));
    }
    let note = one.take_overlaps().unwrap();
    assert!(note.contains("@Worker3 changed ") && note.contains("a.rs after you did: read it again"), "{note}");
    assert!(t.workers[2].take_overlaps().unwrap().contains("@Worker1 changed "));
    assert_eq!(t.lead.take_overlaps(), None, "it handed the work on");
    assert_eq!(pings.load(Ordering::SeqCst), 0, "nobody is woken for it");
}

#[test]
fn a_reviews_findings_reach_who_made_the_change() {
    let t = team();
    let (folder, one, two) = (std::env::temp_dir().join("dove-review-tree"), &t.workers[0], &t.workers[1]);
    t.lead.set_place(&folder);
    t.lead.changed(&[folder.join("src/lead.rs")]);
    one.changed(&[folder.join("src/a.rs")]);
    two.changed(&[folder.join("src/b.rs")]);
    two.record_start("worker", None, "b");
    two.finish("", true, End::Done);
    let issue =
        |path: &str, severity: &str| serde_json::json!({ "path": path, "severity": severity, "problem": "It leaks.", "fix": "Close it." });
    let review = serde_json::json!({ "verdict": "changes", "issues": [
        issue("src/a.rs:40-52", "blocker"), issue("src/a.rs:7", "minor"), issue("src/b.rs:3:9", "major"),
        issue("src/lead.rs:1", "major"), issue("src/old.rs:1", "major"),
    ] });
    let note = t.reviewer.share_findings(&review).unwrap();
    assert!(note.contains("still at work: @Worker1 (1).") && note.contains("have finished: @Worker2 (1)."), "{note}");
    assert!(!note.contains("@Flock"), "it reads the review itself: {note}");
    let mail = one.inbox(true, 5, Duration::ZERO, &AbortSignal::default()).unwrap();
    assert_eq!(mail.len(), 1);
    assert!(mail[0].body.ends_with("\n- src/a.rs:40-52 (blocker): It leaks. Fix: Close it."), "{}", mail[0].body);
    // The one that finished starts with them when it is resumed.
    let again = t.lead.join_child("Worker2", "worker", "m", None);
    assert_eq!(again.take_findings().unwrap(), "A review of what you changed found:\n- src/b.rs:3:9 (major): It leaks. Fix: Close it.");
    assert_eq!(again.take_findings(), None);
    assert_eq!(t.reviewer.share_findings(&serde_json::json!({ "verdict": "approve", "issues": [] })), None);
}

/// After a restart the agents that finished still have their names: they can
/// be asked, are listed in a line and have what a review found in the
/// meantime. Back at work, one is there once.
#[test]
fn finished_agents_are_known_after_a_restart() {
    let dir = std::env::temp_dir().join(format!("dove-flock-earlier-{}", uuid::Uuid::now_v7()));
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let folder = std::env::temp_dir().join("dove-earlier-tree");
    {
        let lead = Hub::new().join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
        lead.set_place(&folder);
        let end = |name: &str, end: End| {
            let agent = lead.join_child(name, "worker", "m", None);
            agent.record_start("worker", None, "make it");
            agent.changed(&[folder.join(format!("{name}.rs"))]);
            agent.finish("", true, end);
        };
        end("Maker", End::Done);
        end("Broken", End::Failed);
        let review = serde_json::json!({ "issues": [{ "path": "Maker.rs", "severity": "major", "problem": "It leaks." }] });
        lead.join_child("Reviewer1", "reviewer", "m", None).share_findings(&review).unwrap();
    }

    let lead = Hub::new().join_root(Some(sessions), Some("s1"), Arc::new(|_| {}));
    let asked: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
    let revived = asked.clone();
    lead.set_reviver(Some(Arc::new(move |revive| revived.lock().unwrap().push((revive.name.to_string(), revive.node.is_none())))));
    let roster = lead.roster().unwrap();
    assert!(roster.contains("Finished before dove restarted (`ask_agent` brings one back to answer): @Maker."), "{roster}");
    let told = lead.send(Some("Maker"), "hello", None, false, &[]).unwrap_err();
    assert!(told.contains("`ask_agent` brings it back"), "{told}");
    let ask = |name: &str| lead.ask(name, "Why?", Duration::from_secs(5), &AbortSignal::default()).unwrap_err();
    assert!(ask("Maker").contains("@Maker finished without answering"));
    assert!(ask("Broken").contains("No agent `Broken`"));
    assert_eq!(*asked.lock().unwrap(), [("Maker".to_owned(), true)]);

    let maker = lead.join_child("Maker", "worker", "m", None);
    maker.set_presence(Presence::Working, None);
    assert_eq!(maker.take_findings().unwrap(), "A review of what you changed found:\n- Maker.rs (major): It leaks.");
    assert_eq!(maker.take_findings(), None);
    let roster = lead.roster().unwrap();
    assert!(!roster.contains("before dove restarted") && roster.matches("@Maker").count() == 1, "{roster}");
    drop((maker, lead));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_lead_is_reminded_once_of_open_items_its_reply_leaves_out() {
    let t = team();
    t.lead.task_add(&[("its own".into(), None)]).unwrap();
    let ends = ["no tests", "a typo", "old docs", "no icon"].map(str::to_owned);
    t.workers[0].leave_open(&ends).unwrap();
    assert_eq!(t.lead.unsaid_items("Done."), None, "its agents are still at work");
    for member in t.workers.iter().chain([&t.reviewer]) {
        member.finish("", true, End::Done);
    }
    t.lead.task_release("T-3", None, true).unwrap();
    assert_eq!(t.workers[0].unsaid_items("Done."), None, "only the lead talks to the user");
    let reminder = t.lead.unsaid_items("Done. Still open: T-20, t-2, and old docs.").unwrap();
    assert!(reminder.contains("becomes of it: T-5 \"no icon\"."), "{reminder}");
    assert_eq!(t.lead.unsaid_items("Done."), None, "once");
}

#[test]
fn waiting_for_a_resumed_agent_waits_for_its_new_run() {
    let t = team();
    t.workers[0].finish("", true, End::Done);
    let again = t.lead.join_child("Worker1", "worker", "m", None);
    let waited = t.lead.wait_agents(&["Worker1".into()], Duration::from_millis(200), &AbortSignal::default()).unwrap();
    assert!(waited.timed_out && waited.running == [again.name.clone()], "{waited:?}");
}

#[test]
fn the_board_hands_out_each_task_once() {
    let t = team();
    let (w1, w2) = (&t.workers[0], &t.workers[1]);
    let added = t.lead.task_add(&[("parser".into(), Some("src/parse.rs".into())), ("lexer".into(), None)]).unwrap();
    assert_eq!(added.iter().map(|task| &*task.id).collect::<Vec<_>>(), ["T-1", "T-2"]);
    assert!(t.lead.task_add(&[(" ".into(), None)]).is_err());

    assert_eq!(w1.task_claim("T-1").unwrap().claimed_by.as_deref(), Some("Worker1"));
    assert!(w1.task_claim("t-1").is_ok(), "claiming your own task again is fine");
    assert_eq!(w2.task_claim("1").unwrap_err(), "T-1 is already claimed by @Worker1; pick another open task.");
    assert!(w1.task_claim("T-2").unwrap_err().contains("You already hold T-1 \"parser\""));
    assert!(w2.task_claim("T-9").unwrap_err().contains("There is no T-9"));
    assert!(w2.task_claim("nine").unwrap_err().contains("isn't a task id"));
    assert!(w2.task_done("T-1", None).unwrap_err().contains("claimed by @Worker1, not you"));

    let done = w1.task_done("T-1", Some("parse.rs rewritten")).unwrap();
    assert_eq!(
        (done.status, done.claimed_by.as_deref(), done.note.as_deref()),
        (TaskState::Done, Some("Worker1"), Some("parse.rs rewritten"))
    );
    assert!(w2.task_claim("T-1").unwrap_err().contains("T-1 is done"));
    w2.task_claim("T-2").unwrap();
    let released = w2.task_release("T-2", Some("tried regexes; too slow"), false).unwrap();
    assert_eq!((released.status, released.claimed_by), (TaskState::Open, None));
    let reclaimed = t.workers[2].task_claim("T-2").unwrap();
    assert_eq!(reclaimed.note.as_deref(), Some("tried regexes; too slow"), "the next claimer sees the note");
    // A worker that leaves gives its task back.
    t.workers[2].leave();
    let board = t.lead.tasks().unwrap();
    assert_eq!((board[1].status, board[1].claimed_by.clone()), (TaskState::Open, None));
    assert_eq!(board[1].note.as_deref(), Some("interrupted: @Worker3 stopped before finishing"));
    // The lead closes anything.
    assert_eq!(t.lead.task_release("T-2", None, true).unwrap().status, TaskState::Dropped);

    let boards = t.ui.boards();
    assert!(boards.len() >= 6, "every change reaches the UI");
    assert_eq!(boards.last().unwrap()[1].status, TaskState::Dropped);
}

#[test]
fn concurrent_claims_have_one_winner() {
    let t = team();
    t.lead.task_add(&[("only".into(), None)]).unwrap();
    let handles: Vec<_> = t.workers.iter().cloned().map(|worker| thread::spawn(move || worker.task_claim("T-1").is_ok())).collect();
    let wins = handles.into_iter().filter_map(|handle| handle.join().ok()).filter(|won| *won).count();
    assert_eq!(wins, 1);
}

#[test]
fn handoff_moves_the_claim_and_sends_the_summary() {
    let t = team();
    let (w1, w2) = (&t.workers[0], &t.workers[1]);
    t.lead.task_add(&[("parser".into(), Some("src/parse.rs".into())), ("lexer".into(), None)]).unwrap();
    w1.task_claim("T-1").unwrap();
    let (sent, task) = w1.handoff("Worker2", "Grammar done; precedence left. Regex approach failed.").unwrap();
    assert_eq!(task.unwrap().id.as_ref(), "T-1");
    assert_eq!(sent.receipts[0].0.as_ref(), "Worker2");
    let board = t.lead.tasks().unwrap();
    assert_eq!(board[0].claimed_by.as_deref(), Some("Worker2"));
    assert_eq!(board[0].note.as_deref(), Some("Handed from @Worker1 to @Worker2."));
    let briefing = w2.briefing().unwrap();
    assert!(briefing.contains("- Handoff #1 from @Worker1: Handoff: T-1 \"parser\" is now yours. Task: src/parse.rs"), "{briefing}");
    assert!(briefing.contains("Regex approach failed."));
    // Someone already holding a task can't take another.
    w1.task_claim("T-2").unwrap();
    assert!(w1.handoff("Worker2", "take T-2").unwrap_err().contains("@Worker2 already holds T-1"));
    // Without a claim, it is just the summary.
    let (_, none) = t.workers[2].handoff("Worker1", "FYI: nothing claimed").unwrap();
    assert!(none.is_none());
}

#[test]
fn leads_make_team_channels_and_replies_keep_their_conversation() {
    let t = team();
    let (w1, w2, w3) = (&t.workers[0], &t.workers[1], &t.workers[2]);
    assert!(w1.send(Some("#api"), "x", None, false, &["Worker2".into()]).unwrap_err().contains("Only the orchestrator or a lead"));
    assert!(w1.send(Some("#api"), "x", None, false, &[]).unwrap_err().contains("No channel #api"));
    let opened = t.lead.send(Some("#api"), "you two own the API", None, false, &["Worker1".into(), "@Worker2".into()]).unwrap();
    assert_eq!(names(&opened), ["Worker1", "Worker2"]);
    assert!(w3.send(Some("#api"), "me too", None, false, &[]).unwrap_err().contains("You aren't in #api"));
    let post = w1.send(Some("#API"), "schema is in api.rs", None, false, &[]).unwrap();
    assert_eq!(names(&post), ["Flock", "Worker2"]);

    // A reply without `to` stays in the channel...
    let reply = w2.send(None, "thanks", Some(post.id), false, &[]).unwrap();
    assert_eq!((reply.channel.as_deref(), names(&reply)), (Some("#api"), vec!["Flock".to_owned(), "Worker1".to_owned()]));
    // ...and in a direct conversation goes back to the others in it.
    let direct = w3.send(Some("Worker1, Worker2"), "sync at noon?", None, false, &[]).unwrap();
    let back = w1.send(None, "ok", Some(direct.id), false, &[]).unwrap();
    assert_eq!(names(&back), ["Worker2", "Worker3"]);
    assert!(w1.send(None, "?", Some(9999), false, &[]).unwrap_err().contains("no message #9999"));
    let roster = t.lead.roster().unwrap();
    assert!(roster.contains("Channels: #flock (everyone), #api (@Flock @Worker1 @Worker2)"), "{roster}");
    let briefing = w2.briefing().unwrap();
    assert!(briefing.contains("from @Worker1 in #api: schema is in api.rs"), "{briefing}");
}

#[test]
fn roots_of_other_runs_are_reachable_by_name() {
    let hub = Hub::new();
    let (ui_a, ui_b) = (Ui::default(), Ui::default());
    let a = hub.join_root(None, None, ui_a.emit());
    let b = hub.join_root(None, None, ui_b.emit());
    assert_eq!((&*a.name, &*b.name), ("Flock", "Flock-2"));
    let worker = a.join_child("Worker1", "worker", "m", None);
    b.set_presence(Presence::Idle, None);
    let sent = worker.send(Some("Flock-2"), "can you rebase?", None, false, &[]).unwrap();
    assert_eq!(sent.receipts[0], ("Flock-2".into(), Receipt::Woken));
    assert_eq!(ui_a.messages().len(), 1);
    assert_eq!(ui_b.messages().len(), 1, "both runs see it");
    assert!(b.briefing().unwrap().contains("from @Worker1: can you rebase?"));
    // Workers of another run are not addressable.
    let other = b.join_child("Worker1", "worker", "m", None);
    let reached = other.send(Some("Worker1"), "self?", None, false, &[]);
    assert!(reached.unwrap_err().contains("That's you"));
    assert!(a.roster().unwrap().contains("Other Flock sessions (message their root by name): @Flock-2."));
    // A root leaving ends its run.
    a.leave();
    assert!(worker.send(Some("@parent"), "?", None, false, &[]).is_err());
    assert!(b.send(Some("Flock"), "?", None, false, &[]).unwrap_err().contains("No agent `Flock`"));
}

#[test]
fn messages_and_the_board_survive_in_the_database() {
    let dir = std::env::temp_dir().join(format!("dove-flock-bus-{}", uuid::Uuid::now_v7()));
    let hub = Hub::new();
    let ui = Ui::default();
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let lead = hub.join_root(Some(sessions.clone()), None, ui.emit());
    let worker = lead.join_child("Worker1", "worker", "m", None);
    let early = lead.send(Some("Worker1"), "before the session existed", None, true, &[]).unwrap();
    lead.set_session("session-1");
    lead.task_add(&[("persist me".into(), Some("detail".into()))]).unwrap();
    worker.task_claim("T-1").unwrap();
    let reply = worker.send(None, "ok, on it", Some(early.id), false, &[]).unwrap();
    assert!(worker.briefing().unwrap().contains("before the session existed"));
    worker.ack(early.id).unwrap();
    drop(worker);
    drop(lead);
    drop(sessions);

    // A fresh process: the file opened again.
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let store = Store::sessions(sessions.clone()).unwrap();
    let rows = store.inbox("session-1", "Worker1", false, 10).unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!((row.session.as_str(), row.body.as_str(), row.requires_ack), ("session-1", "before the session existed", true));
    assert!(row.delivered_at.is_some() && row.read_at.is_some() && row.acked_at.is_some());
    let answer = store.message(reply.id).unwrap().unwrap();
    assert_eq!((answer.reply_to, answer.to.as_str(), answer.conversation.as_str()), (Some(early.id), "Flock", "dm:Flock,Worker1"));
    let found = store.search(Some("session-1"), "on it", 10).unwrap();
    assert_eq!(found.iter().map(|row| row.id).collect::<Vec<_>>(), [reply.id]);
    assert!(store.search(None, "100%", 10).unwrap().is_empty(), "LIKE wildcards are literal");
    let tasks = store.tasks("session-1").unwrap();
    // The worker left: its claim went back to open.
    assert_eq!((tasks[0].title.as_str(), tasks[0].status), ("persist me", TaskState::Open));
    drop(store);

    // Resuming the session carries its board on.
    let resumed = hub.join_root(Some(sessions), Some("session-1"), ui.emit());
    assert_eq!(resumed.tasks().unwrap()[0].title, "persist me");
    let unread = resumed.inbox(true, 10, Duration::ZERO, &AbortSignal::default()).unwrap();
    assert_eq!(unread.iter().map(|row| row.body.as_str()).collect::<Vec<_>>(), ["ok, on it"]);
    drop(resumed);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_resumed_run_frees_stale_claims_and_lists_interrupted_agents() {
    let dir = std::env::temp_dir().join(format!("dove-flock-crash-{}", uuid::Uuid::now_v7()));
    {
        // The run that gets killed: nothing is cleaned up.
        let sessions = Arc::new(SessionStore::open(&dir).unwrap());
        let hub = Hub::new();
        let lead = hub.join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
        lead.task_add(&[("parser".into(), None), ("lexer".into(), None)]).unwrap();
        let worker = lead.join_child("Worker1", "worker", "m", None);
        worker.record_start("worker", Some("worker"), "write the parser");
        worker.task_claim("T-1").unwrap();
        worker.record_activity("edit: src/parse.rs", &["src/parse.rs".into()]);
        worker.record_activity("$ cargo test", &[]);
        let entry = Entry {
            id: "e1".into(),
            parent_id: None,
            seq: 0,
            created_at: 1,
            body: crate::session::EntryBody::ModelChange { model: "fake/m1".into() },
        };
        worker.save_entry(&entry);
        let done = lead.join_child("Worker2", "worker", "m", None);
        done.record_start("worker", None, "write the lexer");
        done.finish("<agent-report from=\"Worker2\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
        std::mem::forget(worker);
        std::mem::forget(lead);
        std::mem::forget(hub);
    }

    // dove starts again and resumes the session.
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let ui = Ui::default();
    let lead = Hub::new().join_root(Some(sessions), Some("s1"), ui.emit());
    let board = lead.tasks().unwrap();
    assert_eq!((board[0].status, board[0].claimed_by.as_deref()), (TaskState::Open, None));
    assert_eq!(board[0].note.as_deref(), Some("interrupted: @Worker1 stopped before finishing"));
    assert!(ui.boards().last().is_some_and(|tasks| tasks[0].status == TaskState::Open), "the UI sees the board");
    let briefing = lead.briefing().unwrap();
    assert!(briefing.contains("1 task was interrupted when dove stopped and is open again: T-1 \"parser\" (was @Worker1)."), "{briefing}");
    assert!(briefing.contains("- @Worker1 (worker): write the parser; last: $ cargo test; changed: src/parse.rs"), "{briefing}");
    assert!(!briefing.contains("@Worker2 ("), "finished agents aren't listed");
    assert_eq!(lead.briefing(), None, "told once");
    // Its transcript is there to revive it.
    let (saved, entries) = lead.saved("worker1").unwrap();
    assert_eq!((saved.name.as_str(), saved.status.as_str()), ("Worker1", "interrupted"));
    assert_eq!(
        entries,
        [Entry {
            id: "e1".into(),
            parent_id: None,
            seq: 0,
            created_at: 1,
            body: crate::session::EntryBody::ModelChange { model: "fake/m1".into() },
        }]
    );
    assert!(lead.saved("Nobody").unwrap_err().contains("No agent `Nobody`"));
    assert!(lead.saved_names().contains(&"Worker2".to_owned()));
    drop(lead);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_database_from_before_preambles_were_saved_is_upgraded_in_place() {
    let dir = std::env::temp_dir().join(format!("dove-flock-upgrade-{}", uuid::Uuid::now_v7()));
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    // The agents table as dove made it before, with an agent that had finished.
    sessions
        .connection()
        .execute_batch(
            "CREATE TABLE flock_agents (
                session_id TEXT NOT NULL, name TEXT NOT NULL, agent TEXT NOT NULL, role TEXT, task TEXT NOT NULL,
                status TEXT NOT NULL, activity TEXT, files TEXT NOT NULL DEFAULT '', updated_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, name)
            );
            INSERT INTO flock_agents (session_id, name, agent, task, status, updated_at)
            VALUES ('s1', 'Old', 'worker', 'write the parser', 'done', 1);",
        )
        .unwrap();

    let lead = Hub::new().join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
    let sessions_check = sessions;
    let (old, _) = lead.saved("Old").unwrap();
    assert_eq!((old.task.as_str(), old.status.as_str()), ("write the parser", "done"), "its row is still read");
    assert_eq!((old.preamble, old.peers, old.node), (None, None, None), "nothing was saved for it: a revival builds them");
    // From now on an agent's preamble, peers and flow node are kept with its row.
    let worker = lead.join_child("New", "worker", "m", Some("n3/alpha".into()));
    worker.record_start("worker", None, "write the lexer");
    worker.record_preamble("# Your role\nWrite the lexer.");
    assert!(worker.prompt_block().contains("Peers when you joined: nobody yet."));
    worker.finish("<agent-report from=\"New\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
    let (new, _) = lead.saved("New").unwrap();
    assert_eq!((new.preamble.as_deref(), new.peers.as_deref()), (Some("# Your role\nWrite the lexer."), Some("nobody yet")));
    assert_eq!(new.node.as_deref(), Some("n3/alpha"));
    let version: i64 = sessions_check.connection().pragma_query_value(None, "user_version", |row| row.get(0)).unwrap();
    assert_eq!(version, 1, "adding `flock_agents.node` keeps SCHEMA_VERSION = 1");
    drop(lead);

    // Reopening the session restores the persisted flow node both in
    // `saved_agents` and on the bus's finished seat.
    let reopened = Hub::new().join_root(Some(sessions_check), Some("s1"), Arc::new(|_| {}));
    let (restored, _) = reopened.saved("New").unwrap();
    assert_eq!(restored.node.as_deref(), Some("n3/alpha"));
    let seen_node: Arc<Mutex<Option<Option<NodePath>>>> = Arc::default();
    let capture = seen_node.clone();
    reopened.set_reviver(Some(Arc::new(move |revive| {
        *capture.lock().unwrap() = Some(revive.node);
    })));
    let _ = reopened.ask("New", "still there?", Duration::from_secs(5), &AbortSignal::default());
    assert_eq!(seen_node.lock().unwrap().as_ref().and_then(|n| n.as_deref()), Some("n3/alpha"));
    drop(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_revived_agent_gets_the_prompt_block_it_ran_with() {
    let lead = Hub::new().join_root(None, None, Arc::new(|_| {}));
    let (fixer, other) = (lead.join_child("Fixer", "worker", "m", None), lead.join_child("Other", "worker", "m", None));
    fixer.record_start("worker", None, "fix the parser");
    fixer.record_preamble("# Your role\nFix the parser.");
    let block = fixer.prompt_block();
    assert!(block.contains("Peers when you joined: @Other."), "{block}");
    fixer.finish("<agent-report from=\"Fixer\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
    other.leave();

    // Sent a failed check, it comes back alone: the peers it names are the
    // ones it started with, so its prompt is the one the provider cached.
    let (saved, _) = lead.saved("fixer").unwrap();
    assert_eq!(saved.status, "done");
    let revived = lead.join_child("Fixer", "worker", "m", None);
    revived.revive_prompt_block(saved.peers.as_deref().unwrap());
    revived.record_start("worker", None, "fix the test");
    assert_eq!(revived.prompt_block(), block);
    revived.finish("<agent-report from=\"Fixer\" status=\"done\">\n<output>\nfixed\n</output>\n</agent-report>", true, End::Done);
    let (again, _) = lead.saved("Fixer").unwrap();
    assert_eq!(again.preamble.as_deref(), Some("# Your role\nFix the parser."), "starting again keeps what it first ran with");
    assert_eq!((again.task.as_str(), again.peers), ("fix the test", saved.peers));
}

#[test]
fn the_prompt_block_never_changes_during_a_session() {
    let t = team();
    let first = t.workers[0].prompt_block();
    assert!(first.contains("Peers when you joined: @Worker2, @Worker3, @Reviewer1."), "{first}");
    t.workers[1].leave();
    t.lead.join_child("Late", "worker", "m", None);
    t.workers[0].set_presence(Presence::Idle, Some("other/model"));
    assert_eq!(t.workers[0].prompt_block(), first, "byte-identical for prompt caching");
    assert_eq!(t.lead.prompt_block(), t.lead.prompt_block());
}

#[test]
fn wait_agents_returns_early_on_mail_and_collects_results() {
    let t = team();
    let lead = t.lead.clone();
    let pings = pinged(&lead);
    let (w1, w2) = (t.workers[0].clone(), t.workers[1].clone());
    let abort = AbortSignal::default();

    // A note mid-wait ends it early, a moment later; the workers still run.
    let writer = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        w1.send(Some("@parent"), "which branch?", None, false, &[]).unwrap();
        w1
    });
    let started = Instant::now();
    let waited = lead.wait_agents(&[], Duration::from_secs(10), &abort).unwrap();
    let w1 = writer.join().unwrap();
    assert!(started.elapsed() >= LINGER && started.elapsed() < Duration::from_secs(5));
    assert!(!waited.timed_out && waited.results.is_empty());
    assert_eq!(waited.mail.iter().map(|row| row.body.as_str()).collect::<Vec<_>>(), ["which branch?"]);
    assert_eq!(waited.running.len(), 4);
    assert_eq!(lead.briefing(), None, "what the wait returned isn't briefed again");

    // Results: one in full, never cut; the wait ends when the named ones finish.
    let report = format!(
        "<agent-report from=\"Worker1\" agent=\"worker\" status=\"done\" took=\"1.0s\">\n<output>\n{}\n</output>\n</agent-report>",
        "z".repeat(20_000)
    );
    let finisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        w1.finish(&report, false, End::Done);
        w2.finish("<agent-report from=\"Worker2\" status=\"failed\">\n<output>\nno\n</output>\n</agent-report>", false, End::Failed);
    });
    let waited = lead.wait_agents(&["Worker1".into(), "worker2".into()], Duration::from_secs(10), &abort).unwrap();
    finisher.join().unwrap();
    let froms: Vec<&str> = waited.results.iter().map(|row| row.from.as_str()).collect();
    assert!(froms.contains(&"Worker1"), "{froms:?}");
    assert!(waited.results.iter().find(|row| row.from == "Worker1").unwrap().body.len() > 20_000);
    assert!(waited.results.iter().all(|row| row.kind == MessageKind::Result));
    // Worker2 may finish just after the wait looked; then its result comes next.
    let rest = lead.wait_agents(&["Worker2".into()], Duration::from_secs(10), &abort).unwrap();
    let all: Vec<String> = waited.results.iter().chain(&rest.results).map(|row| row.from.clone()).collect();
    assert!(all.contains(&"Worker2".to_owned()) && rest.running.is_empty(), "{all:?}");
    assert!(pings.load(Ordering::SeqCst) >= 3, "results and departures ping the lead");
    assert_eq!(lead.running_descendants(), 2);

    // A briefing summarizes a result instead of pasting it.
    t.workers[2].finish(
        &format!("<agent-report from=\"Worker3\" status=\"done\">\n<output>\n{}\n</output>\n</agent-report>", "y".repeat(5000)),
        false,
        End::Done,
    );
    let briefing = lead.briefing().unwrap();
    assert!(briefing.contains("from @Worker3: done: yyy") && briefing.contains("Its full report: `wait_agents` or `inbox`."));
    assert!(briefing.len() < 1000, "{}", briefing.len());

    // Nothing left to wait for, or a timeout, or a stranger's name.
    let quiet = lead.wait_agents(&["Worker3".into()], Duration::from_secs(10), &abort).unwrap();
    assert!(quiet.running.is_empty() && quiet.results.len() == 1, "the briefed result is still unread");
    let started = Instant::now();
    let timed = lead.wait_agents(&[], Duration::from_millis(150), &abort).unwrap();
    assert!(timed.timed_out && timed.running == [Arc::from("Reviewer1")] && started.elapsed() >= Duration::from_millis(150));
    assert!(lead.wait_agents(&["Nobody".into()], Duration::ZERO, &abort).unwrap_err().contains("isn't one of your workers"));
    abort.abort();
    assert_eq!(lead.wait_agents(&[], Duration::from_secs(10), &abort).unwrap_err(), "Aborted.");
}

#[test]
fn wait_agents_reads_messages_that_arrive_together_in_one_go() {
    let t = team();
    let lead = t.lead.clone();
    let abort = AbortSignal::default();
    let bodies = |waited: &AgentsWaited| waited.mail.iter().map(|row| row.body.clone()).collect::<Vec<_>>();

    // Workers report one after the other: the first note (here it waits
    // already) holds the wait for the next, and a question ends it at once.
    t.workers[0].send(Some("@parent"), "alpha done", None, false, &[]).unwrap();
    let (w2, w3, asking) = (t.workers[1].clone(), t.workers[2].clone(), abort.clone());
    let rest = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        w2.send(Some("@parent"), "beta done", None, false, &[]).unwrap();
        thread::sleep(Duration::from_millis(100));
        w3.ask("@parent", "which branch?", Duration::from_secs(10), &asking)
    });
    let started = Instant::now();
    let waited = lead.wait_agents(&[], Duration::from_secs(10), &abort).unwrap();
    assert!(started.elapsed() < LINGER, "{:?}", started.elapsed());
    assert_eq!(bodies(&waited), ["alpha done", "beta done", "which branch?"]);
    lead.answer(waited.mail[2].id, "main").unwrap();
    assert!(matches!(rest.join().unwrap(), Ok(Asked::Answered { .. })));

    // A handoff isn't kept waiting either.
    t.workers[0].send(Some("@parent"), "alpha merged", None, false, &[]).unwrap();
    t.workers[1].handoff("@parent", "beta's tests are yours").unwrap();
    let started = Instant::now();
    let waited = lead.wait_agents(&[], Duration::from_secs(10), &abort).unwrap();
    assert!(started.elapsed() < LINGER, "{:?}", started.elapsed());
    assert_eq!(waited.mail.iter().map(|row| row.kind).collect::<Vec<_>>(), [MessageKind::Message, MessageKind::Handoff]);

    // Nor is the last awaited worker's result.
    let (w1, w2) = (t.workers[0].clone(), t.workers[1].clone());
    let finisher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        w2.send(Some("@parent"), "beta pushed", None, false, &[]).unwrap();
        thread::sleep(Duration::from_millis(100));
        w1.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", false, End::Done);
    });
    let started = Instant::now();
    let waited = lead.wait_agents(&["Worker1".into()], Duration::from_secs(10), &abort).unwrap();
    finisher.join().unwrap();
    assert!(started.elapsed() < LINGER, "{:?}", started.elapsed());
    assert_eq!((bodies(&waited), waited.results.len(), waited.running.len()), (vec!["beta pushed".to_owned()], 1, 0));

    // A note that has had its moment already isn't held back again.
    t.workers[1].send(Some("@parent"), "beta merged", None, false, &[]).unwrap();
    thread::sleep(LINGER);
    let started = Instant::now();
    let waited = lead.wait_agents(&[], Duration::from_secs(10), &abort).unwrap();
    assert!(started.elapsed() < LINGER, "{:?}", started.elapsed());
    assert_eq!(bodies(&waited), ["beta merged"]);
}

#[test]
fn a_blocker_ends_the_leads_wait_at_once_and_comes_first() {
    let t = team();
    t.workers[1].send(Some("@parent"), "half of it is done", None, false, &[]).unwrap();
    thread::sleep(Duration::from_millis(20));
    let started = Instant::now();
    let blocked = t.workers[0].clone();
    let sender = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        blocked.send(Some("@parent"), "[BLOCKER:schema] src/schema.rs doesn't build", None, false, &[]).unwrap();
    });
    let waited = t.lead.wait_agents(&[], Duration::from_secs(30), &AbortSignal::default()).unwrap();
    sender.join().unwrap();
    assert!(started.elapsed() < LINGER, "{:?}", started.elapsed());
    assert_eq!(waited.mail.len(), 2);

    t.workers[1].send(Some("@parent"), "nearly there", None, false, &[]).unwrap();
    t.workers[0].send(Some("@parent"), "[BLOCKER:schema] still broken", None, false, &[]).unwrap();
    let briefing = t.lead.briefing().unwrap();
    assert!(briefing.lines().nth(2).unwrap().contains("[BLOCKER:schema]"), "{briefing}");
}

#[test]
fn a_quiet_result_is_stored_read_and_wakes_nobody() {
    let t = team();
    let pings = pinged(&t.lead);
    t.workers[0].finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
    assert_eq!(t.lead.briefing(), None);
    let rows = stored(&t.lead);
    assert!(rows.len() == 1 && rows[0].kind == MessageKind::Result && rows[0].read_at.is_some());
    assert_eq!(pings.load(Ordering::SeqCst), 1, "only the departure pings");
    assert!(t.ui.messages().iter().any(|(from, _, _, kind)| from == "Worker1" && *kind == MessageKind::Result));
}

#[test]
fn refs_parse() {
    assert_eq!(parse_task_ref("T-3"), Some(3));
    assert_eq!(parse_task_ref(" t-12 "), Some(12));
    assert_eq!(parse_task_ref("4"), Some(4));
    assert_eq!(parse_task_ref("T-0"), None);
    assert_eq!(parse_message_ref("#9"), Some(9));
    assert_eq!(parse_message_ref("x"), None);
    assert_eq!(excerpt("héllo", 2), "h… (cut; `inbox` has the rest)");
}

#[test]
fn a_flow_lets_agents_reach_only_kin_and_wired_peers_and_the_user_anyone() {
    let ui = Ui::default();
    let hub = Hub::new();
    let lead = hub.join_root(None, None, ui.emit());
    let (a, b, c): (NodePath, NodePath, NodePath) = ("a".into(), "b".into(), "c".into());
    let mut talk = TalkPolicy::default();
    talk.pairs.insert((a.clone(), b.clone()));
    talk.wires.insert((a.clone(), b.clone()), "w7".into());
    talk.wires.insert((b.clone(), a.clone()), "w7".into());
    lead.set_flow(Some("lead".into()), None, Some(Arc::new(talk)), true);
    lead.set_flow_run(Some("run-1".into()));
    let alice = lead.join_child("Alice", "a", "m", Some(a));
    let _bob = lead.join_child("Bob", "b", "m", Some(b));
    let carol = lead.join_child("Carol", "c", "m", Some(c.clone()));
    let grandchild = carol.join_child("Gus", "c", "m", Some(c));

    // Wired peers and kin talk; everyone else is refused with whom they can reach.
    assert!(alice.send(Some("Bob"), "hi", None, false, &[]).is_ok());
    assert!(carol.send(Some("@parent"), "up", None, false, &[]).is_ok() && carol.send(Some("Gus"), "down", None, false, &[]).is_ok());
    assert_eq!(
        alice.send(Some("Carol"), "hi", None, false, &[]).unwrap_err(),
        "@Carol isn't someone you can talk to in this flow. You can reach: @parent, @Bob."
    );
    assert!(grandchild.send(Some("Bob"), "x", None, false, &[]).is_err(), "no wire between their nodes");
    let parent_only = grandchild.send(Some("#flock"), "x", None, false, &[]).unwrap();
    assert_eq!(parent_only.receipts.iter().map(|(name, _)| &**name).collect::<Vec<_>>(), ["Carol"], "#flock: only its parent");
    let cousin = carol.join_child("Gwen", "c", "m", Some("c".into()));
    assert!(grandchild.send(Some("Gwen"), "x", None, false, &[]).is_err(), "copies of one node talk only over a loop on it");
    drop(cousin);
    // #flock reaches only the reachable.
    let sent = alice.send(Some("#flock"), "all", None, false, &[]).unwrap();
    let names: Vec<&str> = sent.receipts.iter().map(|(name, _)| &**name).collect();
    assert_eq!(names, ["Flock", "Bob"]);
    // The lead may not reach a grandchild itself; the user, writing as the lead, may.
    assert!(lead.send(Some("Gus"), "x", None, false, &[]).is_err());
    assert!(lead.send_as_user("Gus", "from the user").is_ok());
    // Rosters list only whom an agent can reach.
    let roster = alice.roster().unwrap();
    assert!(roster.contains("@Bob") && roster.contains("@Flock") && !roster.contains("@Carol"), "{roster}");
    // A message over the can-talk wire pulses it.
    let pulses: Vec<String> =
        ui.0.lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::Flow(dove_agent_model::FlowEvent::Wire { wire, label, .. }) => Some(format!("{wire}: {label}")),
                _ => None,
            })
            .collect();
    assert_eq!(pulses, ["w7: hi", "w7: all"]);
}

/// In a wired flow the brief and the open items follow the wires: an agent
/// kept apart from another doesn't hear from it that way either.
#[test]
fn a_wired_flows_brief_and_open_items_come_from_those_who_may_message_the_reader() {
    let lead = Hub::new().join_root(None, None, Arc::new(|_| {}));
    let (a, b, c): (NodePath, NodePath, NodePath) = ("a".into(), "b".into(), "c".into());
    let mut talk = TalkPolicy::default();
    talk.pairs.insert((a.clone(), b.clone()));
    lead.set_flow(Some("lead".into()), None, Some(Arc::new(talk)), true);
    lead.working_on("Add a dark theme to the settings page");
    let author = lead.join_child("Author", "a", "m", Some(a));
    assert!(author.prompt_block().contains("What the agents you can message must know goes in the team's brief"));
    author.send(Some("#brief"), "theme: Theme::load(name)", None, false, &[]).unwrap();
    lead.send(Some("#brief"), "tests: only with a scratch folder", None, false, &[]).unwrap();
    author.leave_open(&["no icon yet".into()]).unwrap();
    author.finish("", true, End::Done);

    let wired = lead.join_child("Wired", "b", "m", Some(b)).take_brief().unwrap();
    assert!(wired.contains("- theme: ") && wired.contains("- tests: ") && wired.contains("T-1 \"no icon yet\""), "{wired}");
    assert!(!wired.contains("dark theme"), "the flow's wires say who gets the user's prompt: {wired}");
    let apart = lead.join_child("Apart", "c", "m", Some(c)).take_brief().unwrap();
    assert_eq!(
        apart,
        "<flock-briefing>\nThe team's brief, settled for everyone:\n- tests: only with a scratch folder (@Flock)\n</flock-briefing>"
    );
}

/// Under `TalkMode::Wired`, `mail_briefing()` (turn start, wake from idle, or
/// text-only step skipping `take_brief`) must apply the same `may_talk`
/// predicate as `take_brief()`, advance `last_contract_seq` cleanly without
/// leaking forbidden entries or duplicating allowed ones, and gate `tasks()`,
/// `task_claim()`, `roster()` and `search()`.
#[test]
fn wired_firewall_isolates_mail_briefing_tasks_and_search() {
    let lead = Hub::new().join_root(None, None, Arc::new(|_| {}));
    let (a, b, c): (NodePath, NodePath, NodePath) = ("tainted".into(), "wired".into(), "isolated".into());
    let mut talk = TalkPolicy::default();
    talk.pairs.insert((a.clone(), b.clone()));
    lead.set_flow(Some("lead".into()), None, Some(Arc::new(talk)), true);

    let tainted = lead.join_child("TaintedA", "tainted", "m", Some(a));
    let wired = lead.join_child("WiredPeer", "wired", "m", Some(b));
    let isolated = lead.join_child("IsolatedB", "isolated", "m", Some(c));
    for member in [&lead, &tainted, &wired, &isolated] {
        member.set_presence(Presence::Working, None);
    }

    // TaintedA posts to #brief AND sends a structured blocker DM to its parent (Flock).
    tainted.send(Some("#brief"), "API contract: SECRET_BRIEF_LEAK_9911", None, false, &[]).unwrap();
    tainted.send(Some("@parent"), "[BLOCKER:secret] SECRET_DM_BLOCKER_9911", None, false, &[]).unwrap();

    // Flock sends IsolatedB a benign DM; IsolatedB calls briefing() BEFORE take_brief()
    // (the exact turn-start / text-only-step / wake ordering).
    lead.send(Some("IsolatedB"), "parent status check", None, false, &[]).unwrap();
    let briefing = isolated.briefing().unwrap();
    assert!(briefing.contains("parent status check"), "{briefing}");
    assert!(!briefing.contains("SECRET_BRIEF_LEAK_9911"), "wired #brief leaked via mail_briefing: {briefing}");
    assert!(!briefing.contains("SECRET_DM_BLOCKER_9911"), "wired structured DM leaked via mail_briefing: {briefing}");
    assert!(!briefing.contains("[A2A MAILBOX DELTA]"), "empty delta section should not be appended: {briefing}");
    assert_eq!(isolated.take_brief(), None, "forbidden entries must not surface in take_brief either");

    // Idle wake path: TaintedA posts again while IsolatedB is idle, Flock wakes IsolatedB.
    isolated.set_presence(Presence::Idle, None);
    tainted.send(Some("#brief"), "wake_secret: SECRET_WAKE_LEAK_7722", None, false, &[]).unwrap();
    let sent = lead.send(Some("IsolatedB"), "wake up", None, false, &[]).unwrap();
    assert_eq!(sent.receipts[0].1, Receipt::Woken);
    let wake_briefing = isolated.briefing().unwrap();
    assert!(wake_briefing.contains("wake up"), "{wake_briefing}");
    assert!(!wake_briefing.contains("SECRET_WAKE_LEAK_7722"), "wired #brief leaked on wake: {wake_briefing}");
    isolated.set_presence(Presence::Working, None);

    // Mixed allowed + forbidden entries: IsolatedB gets Flock's #brief via mail_briefing
    // and never duplicates it on the subsequent take_brief().
    lead.send(Some("#brief"), "rules: use scratch dir", None, false, &[]).unwrap();
    tainted.send(Some("#brief"), "more_secret: SECRET_MIXED_3344", None, false, &[]).unwrap();
    isolated.send(Some("#brief"), "own_note: isolated self fact", None, false, &[]).unwrap();
    lead.send(Some("IsolatedB"), "check rules", None, false, &[]).unwrap();
    let mixed = isolated.briefing().unwrap();
    assert!(mixed.contains("rules: use scratch dir"), "{mixed}");
    assert!(!mixed.contains("SECRET_MIXED_3344"), "{mixed}");
    assert!(!mixed.contains("isolated self fact"), "must not echo self-authored #brief: {mixed}");
    assert_eq!(isolated.take_brief(), None, "allowed #brief already delivered by mail_briefing must not duplicate");

    // WiredPeer (which HAS a CanTalk wire to TaintedA) receives TaintedA's #brief via
    // mail_briefing() and does not duplicate it in take_brief().
    lead.send(Some("WiredPeer"), "sync with tainted", None, false, &[]).unwrap();
    let wired_briefing = wired.briefing().unwrap();
    assert!(wired_briefing.contains("SECRET_BRIEF_LEAK_9911"), "wired peer should hear TaintedA: {wired_briefing}");
    assert!(wired_briefing.contains("rules: use scratch dir"), "{wired_briefing}");
    assert!(!wired_briefing.contains("isolated self fact"), "WiredPeer has no wire to IsolatedB: {wired_briefing}");
    assert_eq!(wired.take_brief(), None, "already delivered via mail_briefing");

    // Board isolation: Member::tasks(), task_claim(), task_done(), and roster().
    let lead_tasks = lead.task_add(&[("shared by lead".into(), None), ("for tainted".into(), None)]).unwrap();
    tainted.task_add(&[("secret tainted task".into(), Some("SECRET_TASK_BODY".into()))]).unwrap();
    tainted.task_claim(&lead_tasks[1].id).unwrap();
    isolated.task_add(&[("isolated own task".into(), None)]).unwrap();

    let iso_tasks: Vec<String> = isolated.tasks().unwrap().into_iter().map(|t| t.title).collect();
    assert_eq!(iso_tasks, ["shared by lead", "isolated own task"], "IsolatedB must not see TaintedA's created or claimed tasks");
    let wired_tasks: Vec<String> = wired.tasks().unwrap().into_iter().map(|t| t.title).collect();
    assert_eq!(wired_tasks, ["shared by lead", "for tainted", "secret tainted task"]);
    let lead_all: Vec<String> = lead.tasks().unwrap().into_iter().map(|t| t.title).collect();
    assert_eq!(lead_all.len(), 4, "lead sees all children's tasks");

    // IsolatedB cannot claim or close TaintedA's invisible tasks (nor learn @TaintedA holds T-2).
    let err_claim_created = isolated.task_claim("T-3").unwrap_err();
    assert!(err_claim_created.contains("There is no T-3"), "{err_claim_created}");
    let err_claim_held = isolated.task_claim("T-2").unwrap_err();
    assert!(err_claim_held.contains("There is no T-2") && !err_claim_held.contains("TaintedA"), "{err_claim_held}");
    let err_done_held = isolated.task_done("T-2", None).unwrap_err();
    assert!(err_done_held.contains("There is no T-2") && !err_done_held.contains("TaintedA"), "{err_done_held}");

    let iso_roster = isolated.roster().unwrap();
    assert!(iso_roster.contains("Board: 2 open, 0 claimed"), "board counts reflect visible tasks only: {iso_roster}");
    assert!(!iso_roster.contains("TaintedA"), "{iso_roster}");

    // Search isolation: IsolatedB's inbox(query) cannot read TaintedA's #brief or DMs.
    assert!(isolated.search("SECRET_BRIEF_LEAK", 10).unwrap().is_empty());
    assert!(isolated.search("SECRET_DM_BLOCKER", 10).unwrap().is_empty());
    assert_eq!(isolated.search("scratch dir", 10).unwrap().len(), 1, "can search allowed #brief");
    assert_eq!(isolated.search("parent status check", 10).unwrap().len(), 1, "can search own received DMs");
    assert_eq!(wired.search("SECRET_BRIEF_LEAK", 10).unwrap().len(), 1, "wired peer can search TaintedA's #brief");

    // Budget overflow in mail_briefing() does NOT drop allowed #brief entries.
    lead.send(Some("#brief"), "budget_fact: must survive overflow", None, false, &[]).unwrap();
    for n in 0..12 {
        lead.send(Some("IsolatedB"), &format!("msg {n} {}", "x".repeat(600)), None, false, &[]).unwrap();
    }
    let full = isolated.briefing().unwrap();
    if !full.contains("budget_fact: must survive overflow") {
        let next = isolated.take_brief().expect("overflowed allowed brief must still be delivered");
        assert!(next.contains("budget_fact: must survive overflow"), "{next}");
    }
}

/// A revived agent takes back the tasks dove's closing took from it, and
/// only those: one it dropped by failing earlier reads the same on the
/// board ("interrupted: … stopped before finishing") and stays anyone's.
#[test]
fn only_the_tasks_doves_closing_took_from_an_agent_are_its_own_again() {
    let dir = std::env::temp_dir().join(format!("dove-flock-reclaim-{}", uuid::Uuid::now_v7()));
    {
        let sessions = Arc::new(SessionStore::open(&dir).unwrap());
        let hub = Hub::new();
        let lead = hub.join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
        lead.task_add(&[("parser".into(), None), ("lexer".into(), None)]).unwrap();
        // It fails holding the parser.
        let worker = lead.join_child("Worker1", "worker", "m", None);
        worker.record_start("worker", None, "write the parser");
        worker.task_claim("T-1").unwrap();
        worker.finish("<agent-report from=\"Worker1\" status=\"failed\">\n<output>\nno\n</output>\n</agent-report>", true, End::Failed);
        // Its lead revives it and it takes the lexer; then dove is killed.
        let worker = lead.join_child("Worker1", "worker", "m", None);
        worker.record_start("worker", None, "write the lexer instead");
        worker.task_claim("T-2").unwrap();
        std::mem::forget(worker);
        std::mem::forget(lead);
        std::mem::forget(hub);
    }

    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let lead = Hub::new().join_root(Some(sessions), Some("s1"), Arc::new(|_| {}));
    let board = lead.tasks().unwrap();
    let note = "interrupted: @Worker1 stopped before finishing";
    assert_eq!((board[0].status, board[0].note.as_deref()), (TaskState::Open, Some(note)));
    assert_eq!((board[1].status, board[1].note.as_deref()), (TaskState::Open, Some(note)), "the two read the same");
    // `Command::Resume` brings it back.
    assert_eq!(lead.take_interrupted().iter().map(|agent| agent.name.as_str()).collect::<Vec<_>>(), ["Worker1"]);
    let worker = lead.join_child("Worker1", "worker", "m", None);
    worker.record_start("worker", None, "write the lexer instead");
    worker.reclaim();
    let board = lead.tasks().unwrap();
    assert_eq!((board[0].status, board[0].claimed_by.as_deref()), (TaskState::Open, None), "what it had dropped before stays open");
    assert_eq!(
        (board[1].status, board[1].claimed_by.as_deref()),
        (TaskState::Claimed, Some("Worker1")),
        "what dove's closing took is its own"
    );
    drop(worker);
    drop(lead);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two dove processes (dove and the `flock` command) share the database: a
/// task at work in one reads of those at work in the other, for as long as
/// that process has their session open.
#[test]
fn a_task_hears_of_one_at_work_in_another_dove_process() {
    let dir = std::env::temp_dir().join(format!("dove-flock-distant-{}", uuid::Uuid::now_v7()));
    let place = dir.join("project");
    std::fs::create_dir_all(&place).unwrap();
    // Each with a hub and a connection of its own.
    let dove = |session: &str| {
        let sessions = Arc::new(SessionStore::open(&dir).unwrap());
        let lead = Hub::new().join_root(Some(sessions), None, Arc::new(|_| {}));
        lead.set_place(&place);
        lead.set_presence(Presence::Working, None);
        lead.working_on(&format!("Fix the parser for {session}"));
        lead.set_session(session);
        lead
    };
    let (here, there) = (dove("s1"), dove("s2"));
    let helper = there.join_child("Helper", "worker", "m", None);
    helper.set_presence(Presence::Working, None);
    helper.changed(&[place.join("parser.rs")]);

    // The other process holds its session (a handle of its own stands in).
    let lock = crate::session::owner::lock_path(&dir, "s2");
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).unwrap();
    held.try_lock().expect("nobody else holds it");
    let line = "- a task, 1 agent running — task: \"Fix the parser for s2\"; changed: parser.rs\n";
    let met = here.meet_neighbors().unwrap();
    assert!(met.contains(line) && met.contains("another dove") && !met.contains("by name"), "{met}");
    assert_eq!(here.meet_neighbors(), None, "told once");
    assert!(here.roster().unwrap().contains(line));
    // Both changed a file: whoever does so second hears of it, once.
    here.changed(&[place.join("lexer.rs")]);
    assert_eq!(here.take_overlaps(), None);
    here.changed(&[place.join("parser.rs")]);
    let note = here.take_overlaps().unwrap();
    assert!(note.contains("(\"Fix the parser for s2\") and yours both changed parser.rs"), "{note}");
    here.changed(&[place.join("parser.rs")]);
    assert_eq!(here.take_overlaps(), None);

    // Its turn is over: nobody is at work there.
    helper.finish("", true, End::Done);
    there.set_presence(Presence::Idle, None);
    assert!(!here.roster().unwrap().contains("another dove"));
    // At work again, then gone without a word (a crash drops the lock).
    there.set_presence(Presence::Working, None);
    assert!(here.roster().unwrap().contains("another dove"));
    drop(held);
    // (A process another test starts keeps a copy of the handle for a moment.)
    let gone = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        !here.roster().unwrap().contains("another dove")
    });
    assert!(gone, "{}", here.roster().unwrap());
    drop((helper, there, here));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two tasks at work in `one`, and one at work in `two`.
fn tasks_in(one: &Path, two: &Path) -> [Arc<Member>; 3] {
    let hub = Hub::new();
    [one, one, two].map(|cwd| {
        let lead = hub.join_root(None, None, Arc::new(|_| {}));
        lead.set_place(cwd);
        lead.set_presence(Presence::Working, None);
        lead
    })
}

#[test]
fn tasks_in_one_project_see_what_each_other_is_doing() {
    let (one, two) = (std::env::temp_dir().join("dove-near-one"), std::env::temp_dir().join("dove-near-two"));
    let [a, b, c] = tasks_in(&one, &two);
    a.working_on("Add a dark theme to the settings page");
    a.now("$ cargo test");
    a.join_child("Worker1", "worker", "m", None).changed(&[one.join("src/theme.rs")]);
    c.working_on("Write the release notes for March");

    let roster = b.roster().unwrap();
    assert!(
        roster.contains("- @Flock, working — task: \"Add a dark theme to the settings page\"; now: $ cargo test; changed: src/theme.rs\n"),
        "{roster}"
    );
    assert!(roster.contains("Other Flock sessions (message their root by name): @Flock-3."), "{roster}");
    assert!(!roster.contains("release notes"), "another project's work stays its own: {roster}");
    assert!(a.roster().unwrap().contains("- @Flock-2, working\n"));
    let elsewhere = c.roster().unwrap();
    assert!(!elsewhere.contains("dark theme") && !elsewhere.contains("theme.rs"), "{elsewhere}");

    // At the start of its turn a lead is told, once until it changes.
    let met = b.meet_neighbors().unwrap();
    assert!(met.contains("@Flock, working") && met.contains("dark theme") && !met.contains("@Flock-3"), "{met}");
    assert_eq!(b.meet_neighbors(), None);
    a.working_on("Now give the editor the same theme");
    assert!(b.meet_neighbors().unwrap().contains("the same theme"));
    a.set_presence(Presence::Idle, None);
    assert_eq!(b.meet_neighbors(), None, "nobody else is at work");
    assert_eq!(c.meet_neighbors(), None);
}

#[test]
fn a_chats_lead_is_found_while_it_is_open() {
    let one = std::env::temp_dir().join("dove-lead-of");
    let [main, side, _] = tasks_in(&one, &one.join("elsewhere"));
    main.set_session("s1");
    side.set_session("s2");
    main.join_child("Worker1", "worker", "m", None);
    assert_eq!(side.lead_of("s1").as_deref(), Some("Flock"));
    assert_eq!(side.lead_of("s3"), None);

    // Live summary includes lead status and active workers, and meet_neighbors_except
    // can skip the parent session so a side thread doesn't get duplicate neighbor noise.
    main.set_presence(Presence::Working, None);
    main.working_on("fixing the parser");
    let snap = side.live_summary_of("s1").expect("live parent snapshot");
    assert_eq!(&*snap.lead_name, "Flock");
    assert_eq!(snap.status, "working");
    assert_eq!(snap.workers.len(), 1);
    assert_eq!(&*snap.workers[0].name, "Worker1");
    assert_eq!(side.meet_neighbors_except(Some("s1")), None, "skips own parent task");

    // Side threads stay invisible to Live Share teammate rosters, Live Share
    // notices, and other local tasks' neighbor briefings until promoted.
    side.set_side_thread(true);
    let hub_agents = main.hub.local_agents(&one);
    assert!(hub_agents.iter().all(|a| a.name != side.name()), "unpromoted /btw must not publish to Live Share: {hub_agents:?}");
    side.set_presence(Presence::Working, None);
    side.working_on("private side question");
    assert_eq!(main.meet_neighbors(), None, "main task must not be told of its own unpromoted side thread");
    side.set_side_thread(false);

    main.leave();
    assert_eq!(side.lead_of("s1"), None);
    assert_eq!(side.live_summary_of("s1"), None);
}

#[test]
fn changing_a_file_another_task_changed_is_said_once_to_both() {
    let (one, two) = (std::env::temp_dir().join("dove-lap-one"), std::env::temp_dir().join("dove-lap-two"));
    let [a, b, c] = tasks_in(&one, &two);
    a.working_on("Add a dark theme to the settings page");
    let shared = [one.join("src/theme.rs")];
    a.changed(&shared);
    assert_eq!((a.take_overlaps(), b.take_overlaps()), (None, None));

    // Its worker is the one to change it too: it hears of it, not its lead.
    let worker = b.join_child("Worker1", "worker", "m", None);
    worker.changed(&[one.join("src/other.rs"), shared[0].clone()]);
    let note = worker.take_overlaps().unwrap();
    assert!(note.contains("@Flock, another task") && note.contains("dark theme") && note.contains("changed src/theme.rs."), "{note}");
    let note = a.take_overlaps().unwrap();
    assert!(note.contains("@Flock-2") && note.contains("src/theme.rs") && !note.contains("other.rs"), "{note}");
    assert_eq!(b.take_overlaps(), None);

    worker.changed(&shared);
    a.changed(&shared);
    assert_eq!((a.take_overlaps(), worker.take_overlaps(), c.take_overlaps()), (None, None, None), "once a file");
}

#[test]
fn a_task_that_is_over_raises_no_overlap() {
    let one = std::env::temp_dir().join("dove-lap-over");
    let [a, b, _] = tasks_in(&one, &one.join("elsewhere"));
    a.changed(&[one.join("a.rs")]);
    a.set_presence(Presence::Idle, None);
    b.changed(&[one.join("a.rs")]);
    assert_eq!((a.take_overlaps(), b.take_overlaps()), (None, None));
}

/// Agents told to stop are saved as stopped at once: the session may be
/// gone before they get to leave.
#[test]
fn agents_told_to_stop_are_saved_as_stopped_before_they_leave() {
    let dir = std::env::temp_dir().join(format!("dove-flock-stopped-{}", uuid::Uuid::now_v7()));
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let hub = Hub::new();
    let lead = hub.join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
    let worker = lead.join_child("Worker1", "worker", "m", None);
    worker.record_start("worker", None, "write the parser");
    let below = worker.join_child("Helper1", "worker", "m", None);
    below.record_start("worker", None, "help");
    lead.stop_descendants();
    // The session leaves first: its run and every seat go with it.
    drop(lead);
    assert!(worker.told_to_stop() && below.told_to_stop(), "they still know why they end");
    below.finish("", true, End::Stopped);
    worker.finish("", true, End::Stopped);

    let lead = Hub::new().join_root(Some(sessions), Some("s1"), Arc::new(|_| {}));
    let saved: Vec<(String, String)> = lead.saved_agents().into_iter().map(|agent| (agent.name, agent.status)).collect();
    assert!(saved.iter().all(|(_, status)| status == "stopped") && saved.len() == 2, "{saved:?}");
    assert_eq!(lead.briefing(), None, "nothing was interrupted");
    drop(lead);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn join_child_sanitizes_traversal_names() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let escaped = lead.join_child("../../../../../canary_dir", "worker", "m", None);
    assert!(crate::tools::util::validate_agent_name(escaped.name()).is_ok(), "{}", escaped.name());
    assert!(!escaped.name().contains("..") && !escaped.name().contains('/'));
    let dots = lead.join_child("..", "worker", "m", None);
    assert_eq!(dots.name(), "agent");
    drop(escaped);
    drop(dots);
    drop(lead);
}

#[test]
fn simultaneous_mutual_asks_break_immediately_with_a_cycle_error() {
    let t = team();
    let w1 = t.workers[0].clone();
    let w2 = t.workers[1].clone();
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let started = Instant::now();
    let run_side = |me: Arc<Member>, peer: &'static str, barrier: Arc<std::sync::Barrier>| {
        thread::spawn(move || {
            barrier.wait();
            let abort = AbortSignal::default();
            let res = me.ask(peer, &format!("question from @{}", me.name()), Duration::from_secs(30), &abort);
            if let Err(ref err) = res
                && err.contains("(cycle)")
            {
                // The peer acquired first and posted its question before releasing
                // the hub lock; answer it now so the peer unblocks immediately.
                let inbox = me.inbox(true, 10, Duration::from_secs(2), &abort).unwrap();
                let q = inbox.iter().find(|row| row.kind == MessageKind::Question).expect("peer question queued");
                me.answer(q.id, "unblocked").unwrap();
            }
            res
        })
    };

    let h1 = run_side(w1.clone(), "Worker2", barrier.clone());
    let h2 = run_side(w2.clone(), "Worker1", barrier);
    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();
    let elapsed = started.elapsed();

    assert!(elapsed < Duration::from_secs(1), "mutual ask stalled for {elapsed:?}");
    let (answered, rejected) = match (r1, r2) {
        (Ok(a), Err(e)) | (Err(e), Ok(a)) => (a, e),
        other => panic!("expected one answered and one cycle error, got {other:?}"),
    };
    assert!(
        matches!(answered, Asked::Answered { ref answer, .. } if answer.body == "unblocked"),
        "expected answered result, got {answered:?}"
    );
    assert!(
        rejected.contains("already waiting for an answer from you (cycle)") && rejected.contains("Answer their pending question first"),
        "unexpected cycle error: {rejected}"
    );

    // Wait edge was cleaned up: either side can ask the other now without a false cycle.
    let w1_answerer = w1.clone();
    let answerer = thread::spawn(move || {
        let inbox = w1_answerer.inbox(true, 10, Duration::from_secs(5), &AbortSignal::default()).unwrap();
        let q = inbox.iter().find(|row| row.kind == MessageKind::Question).unwrap();
        w1_answerer.answer(q.id, "after cleanup").unwrap();
    });
    let follow_up = w2.ask("Worker1", "follow-up?", Duration::from_secs(5), &AbortSignal::default()).unwrap();
    answerer.join().unwrap();
    assert!(matches!(follow_up, Asked::Answered { ref answer, .. } if answer.body == "after cleanup"), "{follow_up:?}");
}

#[test]
fn three_agent_ask_cycle_breaks_immediately_and_cleans_up_on_abort() {
    let t = team();
    let w1 = t.workers[0].clone();
    let w2 = t.workers[1].clone();
    let w3 = t.workers[2].clone();

    // A -> B
    let w1_ask = w1.clone();
    let t1 = thread::spawn(move || w1_ask.ask("Worker2", "q from 1", Duration::from_secs(30), &AbortSignal::default()));
    let q1 = w2
        .inbox(true, 10, Duration::from_secs(5), &AbortSignal::default())
        .unwrap()
        .into_iter()
        .find(|row| row.kind == MessageKind::Question)
        .unwrap();

    // B -> C
    let w2_ask = w2.clone();
    let t2 = thread::spawn(move || w2_ask.ask("Worker3", "q from 2", Duration::from_secs(30), &AbortSignal::default()));
    let q2 = w3
        .inbox(true, 10, Duration::from_secs(5), &AbortSignal::default())
        .unwrap()
        .into_iter()
        .find(|row| row.kind == MessageKind::Question)
        .unwrap();

    // C -> A completes the 3-cycle A -> B -> C -> A and must fail immediately.
    let started = Instant::now();
    let err = w3.ask("Worker1", "q from 3", Duration::from_secs(30), &AbortSignal::default()).unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(1), "3-cycle stalled for {:?}", started.elapsed());
    assert!(
        err.contains("Cannot ask @Worker1: @Worker1 is already waiting for an answer from you (cycle)."),
        "unexpected 3-cycle error: {err}"
    );

    // Unwind the chain cleanly: C answers B, then B answers A.
    w3.answer(q2.id, "from 3").unwrap();
    let r2 = t2.join().unwrap().unwrap();
    assert!(matches!(r2, Asked::Answered { ref answer, .. } if answer.body == "from 3"), "{r2:?}");
    w2.answer(q1.id, "from 2").unwrap();
    let r1 = t1.join().unwrap().unwrap();
    assert!(matches!(r1, Asked::Answered { ref answer, .. } if answer.body == "from 2"), "{r1:?}");

    // Aborting an in-flight ask cleans up its waiting_on edge so the reverse ask succeeds.
    let abort = AbortSignal::default();
    let trigger = abort.clone();
    let w1_abort = w1.clone();
    let t_abort = thread::spawn(move || w1_abort.ask("Worker2", "will abort", Duration::from_secs(30), &abort));
    let _ = w2.inbox(true, 10, Duration::from_secs(5), &AbortSignal::default()).unwrap();
    trigger.abort();
    assert_eq!(t_abort.join().unwrap().unwrap_err(), "Aborted.");

    let w1_reply = w1.clone();
    let t_reply = thread::spawn(move || {
        let q = w1_reply
            .inbox(true, 10, Duration::from_secs(5), &AbortSignal::default())
            .unwrap()
            .into_iter()
            .find(|row| row.kind == MessageKind::Question)
            .unwrap();
        w1_reply.answer(q.id, "clean").unwrap();
    });
    let ok = w2.ask("Worker1", "reverse after abort", Duration::from_secs(5), &AbortSignal::default()).unwrap();
    t_reply.join().unwrap();
    assert!(matches!(ok, Asked::Answered { ref answer, .. } if answer.body == "clean"), "{ok:?}");
}

#[test]
fn root_leads_publish_task_activity_and_files_and_wake_roster_listeners() {
    let dir = std::env::temp_dir().join(format!("dove-bus-root-local-agents-{}", uuid::Uuid::now_v7()));
    let repo = dir.join("repo");
    let sub = repo.join("crates/app");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&sub).unwrap();

    let hub = Hub::new();
    let lead1 = hub.join_root(None, None, Arc::new(|_| {}));
    lead1.set_place(&repo);
    lead1.set_presence(Presence::Working, None);

    let lead2 = hub.join_root(None, None, Arc::new(|_| {}));
    lead2.set_place(&sub);
    lead2.set_presence(Presence::Working, None);

    // Helper verifying that `action` bumps `roster_version()` AND wakes `wait_roster`.
    let expect_wake = |label: &str, action: &dyn Fn()| {
        let seen = hub.roster_version();
        let stop = Arc::new(AtomicBool::new(false));
        let (h, s) = (hub.clone(), stop.clone());
        let waiter = thread::spawn(move || h.wait_roster(seen, &s));
        thread::sleep(Duration::from_millis(10));
        let start = Instant::now();
        action();
        let woke = waiter.join().unwrap();
        assert!(woke.is_some_and(|v| v > seen), "{label} must bump roster_version (seen={seen}, got={woke:?})");
        assert!(start.elapsed() < Duration::from_millis(200), "{label} woke wait_roster too slowly: {:?}", start.elapsed());
    };

    expect_wake("working_on", &|| lead1.working_on("Refactor parser module cleanly"));
    let v_after_task = hub.roster_version();
    // Redundant same prompt and short follow-up that doesn't replace `ask` must not bump `roster`.
    lead1.working_on("Refactor parser module cleanly");
    lead1.working_on("yes, go on");
    assert_eq!(hub.roster_version(), v_after_task, "unchanged working_on must not spam roster_changed");

    expect_wake("now", &|| lead1.now("edit: src/parser.rs"));
    let v_after_now = hub.roster_version();
    lead1.now("edit: src/parser.rs");
    assert_eq!(hub.roster_version(), v_after_now, "unchanged now must not spam roster_changed");

    let parser = repo.join("src/parser.rs");
    expect_wake("changed", &|| lead1.changed(std::slice::from_ref(&parser)));
    let v_after_changed = hub.roster_version();
    lead1.changed(std::slice::from_ref(&parser));
    assert_eq!(hub.roster_version(), v_after_changed, "unchanged file list must not spam roster_changed");

    // Second lead in a subdirectory with a long multi-line prompt and a file inside `crates/app/`.
    let long_prompt = format!("Add CSV import\nwith extra details {}", "x".repeat(200));
    lead2.working_on(&long_prompt);
    lead2.now("edit: src/main.rs");
    let sub_file = sub.join("src/main.rs");
    lead2.changed(std::slice::from_ref(&sub_file));

    let agents = hub.local_agents(&repo);
    assert_eq!(agents.len(), 2, "{agents:?}");

    let a1 = agents.iter().find(|a| a.name == "Flock").expect("Flock");
    assert!(a1.lead);
    assert_eq!(a1.task.as_deref(), Some("Refactor parser module cleanly"));
    assert_eq!(a1.activity.as_deref(), Some("edit: src/parser.rs"));
    assert_eq!(a1.files, vec!["src/parser.rs"]);

    let a2 = agents.iter().find(|a| a.name == "Flock-2").expect("Flock-2");
    assert!(a2.lead);
    let task2 = a2.task.as_deref().expect("clipped task");
    assert!(task2.starts_with("Add CSV import with extra details ") && task2.ends_with('…') && !task2.contains('\n'), "{task2}");
    assert_eq!(task2.chars().count(), 161, "160 chars plus ellipsis: {task2}");
    assert_eq!(a2.activity.as_deref(), Some("edit: src/main.rs"));
    assert_eq!(a2.files, vec!["crates/app/src/main.rs"], "subdir lead paths must be repo-root-relative");

    // When a worker takes over the lead's file, `roster_version` bumps and the lead drops that file.
    let worker = lead1.join_child("Worker1", "worker", "fake/m", None);
    worker.record_start("worker", Some("worker"), "finish parser");
    let v_before_takeover = hub.roster_version();
    worker.changed(std::slice::from_ref(&parser));
    assert!(hub.roster_version() > v_before_takeover, "taking over a lead's file must wake roster listeners");
    let agents_after = hub.local_agents(&repo);
    let a1_after = agents_after.iter().find(|a| a.name == "Flock").expect("Flock");
    assert!(a1_after.files.is_empty(), "lead should drop file after worker takes it over: {a1_after:?}");

    drop(worker);
    drop(lead2);
    drop(lead1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wire_names_qualify_secondary_runs_and_root_namespace_workers_without_collision() {
    let dir = std::env::temp_dir().join(format!("dove-flock-wire-names-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::new();

    let lead1 = hub.join_root(None, None, Arc::new(|_| {}));
    lead1.set_place(&dir);
    lead1.set_presence(Presence::Working, None);
    let w1_a = lead1.join_child("Worker1", "worker", "m", None);
    w1_a.set_presence(Presence::Working, None);
    // A worker in `Flock` whose local name collides with the root namespace (`Flock-2`)
    // is qualified as `Flock/Flock-2` so it never collides with a second root `Flock-2`.
    let colliding = lead1.join_child("Flock-2", "worker", "m", None);
    colliding.set_presence(Presence::Working, None);

    let lead2 = hub.join_root(None, None, Arc::new(|_| {}));
    lead2.set_place(&dir);
    lead2.set_presence(Presence::Working, None);
    let w1_b = lead2.join_child("Worker1", "worker", "m", None);
    w1_b.set_presence(Presence::Working, None);
    let grandchild = w1_b.join_child("Helper1", "worker", "m", None);
    grandchild.set_presence(Presence::Working, None);

    assert_eq!(lead1.wire_name(), "Flock");
    assert_eq!(w1_a.wire_name(), "Worker1");
    assert_eq!(colliding.wire_name(), "Flock/Flock-2");
    assert_eq!(lead2.wire_name(), "Flock-2");
    assert_eq!(w1_b.wire_name(), "Flock-2/Worker1");
    assert_eq!(grandchild.wire_name(), "Flock-2/Helper1");

    let advertised: Vec<String> = hub.local_agents(&dir).into_iter().map(|agent| agent.name).collect();
    assert_eq!(advertised, ["Flock", "Worker1", "Flock/Flock-2", "Flock-2", "Flock-2/Worker1", "Flock-2/Helper1"]);

    // Verify local_target routes every wire name (plus explicit `Flock/Worker1`
    // and finished qualified worker fallback to its owning lead) unambiguously.
    let team_run = hub.open_team(&dir);
    let st = hub.lock();
    assert_eq!(st.local_target(team_run, "Flock").unwrap(), vec![lead1.key]);
    assert_eq!(st.local_target(team_run, "Worker1").unwrap(), vec![w1_a.key]);
    assert_eq!(st.local_target(team_run, "Flock/Worker1").unwrap(), vec![w1_a.key]);
    assert_eq!(st.local_target(team_run, "Flock/Flock-2").unwrap(), vec![colliding.key]);
    assert_eq!(st.local_target(team_run, "Flock-2").unwrap(), vec![lead2.key]);
    assert_eq!(st.local_target(team_run, "Flock-2/Worker1").unwrap(), vec![w1_b.key]);
    assert_eq!(st.local_target(team_run, "Flock-2/Helper1").unwrap(), vec![grandchild.key]);
    // Missing worker under a live secondary root prefers that root's lead.
    assert_eq!(st.local_target(team_run, "Flock-2/GoneWorker").unwrap(), vec![lead2.key]);
    drop(st);

    hub.close_team(team_run);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Repeated runs of a custom flow in one reused session (e.g. repeated trigger
/// firings or prompts) isolate `#brief`, board tasks, messages, channels,
/// roster visibility, and `ask_agent` revivals across runs (for both wired and
/// open custom flows), while preserving same-run collaboration and cross-session
/// mail to the root.
#[test]
fn repeated_custom_flow_runs_isolate_brief_board_roster_and_revival() {
    for wired in [true, false] {
        let hub = Hub::new();
        let ui = Ui::default();
        let lead = hub.join_root(None, None, ui.emit());
        let neighbor = hub.join_root(None, None, Arc::new(|_| {}));
        lead.set_presence(Presence::Working, None);

        let (n2, n3): (NodePath, NodePath) = ("n2".into(), "n3".into());
        let talk = wired.then(|| {
            let mut policy = TalkPolicy::default();
            policy.pairs.insert((n3.clone(), n2.clone()));
            Arc::new(policy)
        });
        lead.set_flow(Some("lead".into()), None, talk, true);

        let revived: Arc<Mutex<Vec<String>>> = Arc::default();
        let revived_log = revived.clone();
        let lead_for_reviver = lead.clone();
        let reviver_hub = hub.clone();
        lead.set_reviver(Some(Arc::new(move |revive| {
            revived_log.lock().unwrap().push(revive.name.to_string());
            let back = lead_for_reviver.join_child(&revive.name, "analyst", "m", revive.node.clone());
            back.answer(revive.question, &format!("answer from {}", revive.name)).unwrap();
            back.finish("", true, End::Done);
            let _ = &reviver_hub;
        })));

        // ----- Run 1 -----
        lead.set_flow_run(Some("run-1".into()));
        lead.working_on("Run 1 prompt text");
        lead.send(Some("#brief"), "lead_rule: RUN1_LEAD_SECRET", None, false, &[]).unwrap();
        let analyst1 = lead.join_child("Analyst1", "analyst", "m", Some(n2.clone()));
        analyst1.set_presence(Presence::Working, None);
        analyst1.record_start("analyst", Some("analyst"), "analyze run 1");
        analyst1.send(Some("#brief"), "api: RUN1_ANALYST_SECRET", None, false, &[]).unwrap();
        analyst1.send(Some("@parent"), "[BLOCKER:r1] RUN1_BLOCKER_SECRET", None, false, &[]).unwrap();
        let run1_tasks = analyst1.task_add(&[("run1 open task".into(), Some("secret detail".into()))]).unwrap();
        assert_eq!(run1_tasks[0].id.as_ref(), "T-1");
        lead.send(Some("#run1-chan"), "channel msg", None, false, &["Analyst1".into()]).unwrap();
        analyst1.finish("", true, End::Done);

        // Within Run 1, a downstream peer receives Run 1's #brief & board tasks,
        // sees @Analyst1 in roster(), and can revive @Analyst1 via ask_agent.
        let rev1 = lead.join_child("Reverser1", "reverser", "m", Some(n3.clone()));
        rev1.set_presence(Presence::Working, None);
        let rev1_brief = rev1.take_brief().expect("same-run brief and board tasks");
        assert!(rev1_brief.contains("RUN1_ANALYST_SECRET"), "{rev1_brief}");
        assert!(rev1_brief.contains("RUN1_LEAD_SECRET"), "{rev1_brief}");
        assert!(rev1_brief.contains("T-1 \"run1 open task\""), "{rev1_brief}");
        let rev1_roster = rev1.roster().unwrap();
        assert!(rev1_roster.contains("@Analyst1"), "{rev1_roster}");
        let asked1 = rev1.ask("Analyst1", "clarify run 1?", Duration::from_secs(5), &AbortSignal::default()).unwrap();
        assert!(
            matches!(asked1, Asked::Answered { ref answer, .. } if answer.body == "answer from Analyst1"),
            "same-run revival must work (wired={wired}): {asked1:?}"
        );
        rev1.finish("", true, End::Done);
        assert_eq!(*revived.lock().unwrap(), ["Analyst1"]);

        // Cross-session mail sent to lead before Run 2 must survive run isolation.
        neighbor.send(Some(lead.name()), "cross-session ping from neighbor", None, false, &[]).unwrap();

        // ----- Run 2 -----
        lead.set_flow_run(Some("run-2".into()));

        // Lead inbox hides Run 1's intra-session messages while preserving neighbor mail.
        let lead_inbox = lead.inbox(false, 20, Duration::ZERO, &AbortSignal::default()).unwrap();
        assert!(
            lead_inbox.iter().all(|row| !row.body.contains("RUN1_BLOCKER_SECRET")),
            "Run 1 intra-session mail leaked into Run 2 inbox: {lead_inbox:?}"
        );
        assert!(
            lead_inbox.iter().any(|row| row.body == "cross-session ping from neighbor"),
            "cross-session mail should survive Run 2 isolation: {lead_inbox:?}"
        );

        let analyst2 = lead.join_child("Analyst1-2", "analyst", "m", Some(n2.clone()));
        let rev2 = lead.join_child("Reverser1-2", "reverser", "m", Some(n3.clone()));
        analyst2.set_presence(Presence::Working, None);
        rev2.set_presence(Presence::Working, None);

        // Fresh Run 2 workers must NOT receive Run 1's #brief, open tasks, or prompt text.
        assert_eq!(analyst2.take_brief(), None, "Run 1 brief/tasks/work leaked into Run 2 (wired={wired})");

        // mail_briefing() (DM before take_brief) must not leak Run 1's #brief or [BLOCKER].
        lead.send(Some("Reverser1-2"), "run 2 ping", None, false, &[]).unwrap();
        let rev2_mail = rev2.briefing().unwrap();
        assert!(rev2_mail.contains("run 2 ping"), "{rev2_mail}");
        assert!(
            !rev2_mail.contains("RUN1_ANALYST_SECRET")
                && !rev2_mail.contains("RUN1_LEAD_SECRET")
                && !rev2_mail.contains("RUN1_BLOCKER_SECRET"),
            "Run 1 contract/blocker leaked via mail_briefing (wired={wired}): {rev2_mail}"
        );
        assert_eq!(rev2.take_brief(), None, "Run 1 brief/tasks leaked into Reverser1-2 (wired={wired})");

        // Board & search isolation.
        assert!(rev2.tasks().unwrap().is_empty(), "Run 1 board tasks leaked into Run 2 (wired={wired})");
        assert!(rev2.task_claim("T-1").unwrap_err().contains("There is no T-1"));
        assert!(rev2.task_done("T-1", None).unwrap_err().contains("There is no T-1"));
        assert!(rev2.search("RUN1_ANALYST_SECRET", 10).unwrap().is_empty());
        assert!(rev2.search("RUN1_LEAD_SECRET", 10).unwrap().is_empty());

        // Roster & ask_agent revival isolation.
        let rev2_roster = rev2.roster().unwrap();
        assert!(
            !rev2_roster.contains("@Analyst1 ")
                && !rev2_roster.contains("@Analyst1\n")
                && !rev2_roster.contains("@Reverser1 ")
                && !rev2_roster.contains("#run1-chan")
                && !rev2_roster.contains("before dove restarted"),
            "Run 1 seats/channels leaked into Run 2 roster (wired={wired}): {rev2_roster}"
        );
        assert!(rev2_roster.contains("@Analyst1-2"), "{rev2_roster}");
        let stale_ask = rev2.ask("Analyst1", "revive run 1?", Duration::from_secs(5), &AbortSignal::default()).unwrap_err();
        assert!(stale_ask.contains("No agent `Analyst1`"), "unexpected error (wired={wired}): {stale_ask}");
        assert_eq!(*revived.lock().unwrap(), ["Analyst1"], "Run 1 worker must NOT be revived in Run 2");

        // Within Run 2, #brief, board tasks, and same-run revival all work cleanly.
        analyst2.record_start("analyst", Some("analyst"), "analyze run 2");
        analyst2.send(Some("#brief"), "api: RUN2_FRESH_FACT", None, false, &[]).unwrap();
        let run2_tasks = analyst2.task_add(&[("run2 open task".into(), None)]).unwrap();
        assert_eq!(run2_tasks[0].id.as_ref(), "T-2");
        analyst2.finish("", true, End::Done);

        assert!(lead.take_brief().unwrap().contains("RUN2_FRESH_FACT"), "root must see Run 2 #brief after monotonic clear");
        assert!(rev2.take_brief().unwrap().contains("RUN2_FRESH_FACT"));
        assert_eq!(rev2.tasks().unwrap().iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["run2 open task"]);
        let asked2 = rev2.ask("Analyst1-2", "clarify run 2?", Duration::from_secs(5), &AbortSignal::default()).unwrap();
        assert!(
            matches!(asked2, Asked::Answered { ref answer, .. } if answer.body == "answer from Analyst1-2"),
            "same-run revival in Run 2 must succeed (wired={wired}): {asked2:?}"
        );
        assert_eq!(*revived.lock().unwrap(), ["Analyst1", "Analyst1-2"]);
    }
}

/// Switching flows (`SetFlow`) isolates Flow A's finished seats (even when Flow
/// B reuses the exact same sequential node IDs `n2`, `n3`), `#brief`, and board
/// tasks, while switching to Default team restores multi-turn continuity for
/// subsequent Default team turns without leaking Flow A.
#[test]
fn switching_flows_isolates_same_node_ids_brief_board_and_revival() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    lead.set_presence(Presence::Working, None);

    let (n2, n3): (NodePath, NodePath) = ("n2".into(), "n3".into());
    let mut talk_a = TalkPolicy::default();
    talk_a.pairs.insert((n3.clone(), n2.clone()));
    lead.set_flow(Some("n1".into()), Some("LeadA1".into()), Some(Arc::new(talk_a)), true);
    lead.set_flow_run(Some("flow-a-run-1".into()));

    let revived: Arc<Mutex<Vec<String>>> = Arc::default();
    let revived_log = revived.clone();
    let lead_rev = lead.clone();
    lead.set_reviver(Some(Arc::new(move |revive| {
        revived_log.lock().unwrap().push(revive.name.to_string());
        let back = lead_rev.join_child(&revive.name, "worker", "m", revive.node.clone());
        back.answer(revive.question, &format!("from {}", revive.name)).unwrap();
        back.finish("", true, End::Done);
    })));

    // Flow A runs on sequential node IDs n2 / n3.
    let analyst_a = lead.join_child("Analyst1", "analyst", "m", Some(n2.clone()));
    analyst_a.record_start("analyst", Some("analyst"), "flow A work");
    analyst_a.send(Some("#brief"), "flow_a: FLOW_A_SECRET", None, false, &[]).unwrap();
    analyst_a.task_add(&[("flow A task".into(), None)]).unwrap();
    analyst_a.finish("", true, End::Done);

    // Switch to Flow B, which ALSO uses sequential node IDs n2 / n3 with CanTalk(n3, n2).
    let mut talk_b = TalkPolicy::default();
    talk_b.pairs.insert((n3.clone(), n2.clone()));
    lead.set_flow_run(None);
    lead.set_flow(Some("n1".into()), Some("LeadB1".into()), Some(Arc::new(talk_b)), true);

    let builder_b = lead.join_child("Builder1", "builder", "m", Some(n2.clone()));
    let tester_b = lead.join_child("Tester1", "tester", "m", Some(n3.clone()));
    builder_b.set_presence(Presence::Working, None);
    tester_b.set_presence(Presence::Working, None);

    assert_eq!(builder_b.take_brief(), None, "Flow A brief/board leaked into Flow B");
    assert_eq!(tester_b.take_brief(), None, "Flow A brief/board leaked into Flow B n3 via matching n2");
    assert!(tester_b.tasks().unwrap().is_empty(), "Flow A tasks leaked into Flow B");
    assert!(tester_b.task_claim("T-1").unwrap_err().contains("There is no T-1"));
    assert!(tester_b.search("FLOW_A_SECRET", 10).unwrap().is_empty());
    let roster_b = tester_b.roster().unwrap();
    assert!(roster_b.contains("@Builder1") && !roster_b.contains("@Analyst1"), "{roster_b}");
    assert!(tester_b.ask("Analyst1", "from Flow A?", Duration::from_secs(5), &AbortSignal::default()).is_err());
    assert!(revived.lock().unwrap().is_empty(), "Flow A worker must not be revived in Flow B");
    // Old entry alias LeadA1 must no longer resolve to lead.
    assert!(tester_b.send(Some("LeadA1"), "hi", None, false, &[]).is_err());

    builder_b.record_start("builder", Some("builder"), "flow B work");
    builder_b.send(Some("#brief"), "flow_b: FLOW_B_SECRET", None, false, &[]).unwrap();
    builder_b.task_add(&[("flow B task".into(), None)]).unwrap();
    builder_b.finish("", true, End::Done);
    tester_b.finish("", true, End::Done);

    // Switch from Flow B to Default team (builtin): isolates Flow B, then keeps
    // Default team multi-turn continuity across turns!
    lead.set_flow_run(None);
    lead.set_flow(Some("lead".into()), None, None, false);
    lead.set_flow_run(Some("default-turn-1".into()));

    let w1 = lead.join_child("Worker1", "worker", "m", None);
    assert_eq!(w1.take_brief(), None, "Flow B brief/tasks must not leak into Default team");
    assert!(w1.tasks().unwrap().is_empty());
    assert!(lead.ask("Builder1", "from Flow B?", Duration::from_secs(5), &AbortSignal::default()).is_err());

    w1.record_start("worker", Some("worker"), "turn 1 work");
    lead.send(Some("#brief"), "style: keep default team brief", None, false, &[]).unwrap();
    lead.task_add(&[("default team task".into(), None)]).unwrap();
    w1.finish("", true, End::Done);

    // Turn 2 on Default team preserves Turn 1's #brief, board tasks, and revival.
    lead.set_flow_run(Some("default-turn-2".into()));
    let w2 = lead.join_child("Worker2", "worker", "m", None);
    let brief2 = w2.take_brief().expect("Default team keeps #brief and open tasks across turns");
    assert!(brief2.contains("keep default team brief") && brief2.contains("default team task"), "{brief2}");
    let asked = lead.ask("Worker1", "turn 2 follow-up?", Duration::from_secs(5), &AbortSignal::default()).unwrap();
    assert!(matches!(asked, Asked::Answered { ref answer, .. } if answer.body == "from Worker1"), "{asked:?}");
}

/// Reopening a custom-flow session keeps saved `#brief` and board tasks for
/// `Command::Resume` (`resume_flow_run`), while starting a fresh flow run
/// (`set_flow_run`) isolates it from the prior run saved before restart.
#[test]
fn custom_flow_after_restart_isolates_new_run_but_resume_preserves_cut_off_run() {
    let dir = std::env::temp_dir().join(format!("dove-flock-custom-restart-{}", uuid::Uuid::now_v7()));
    let sessions = Arc::new(SessionStore::open(&dir).unwrap());
    let (n2, n3): (NodePath, NodePath) = ("n2".into(), "n3".into());
    let policy = || {
        let mut p = TalkPolicy::default();
        p.pairs.insert((n3.clone(), n2.clone()));
        Arc::new(p)
    };

    {
        let lead = Hub::new().join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
        lead.set_flow(Some("lead".into()), None, Some(policy()), true);
        lead.set_flow_run(Some("run-before-restart".into()));
        lead.send(Some("#brief"), "rule: SAVED_BEFORE_RESTART", None, false, &[]).unwrap();
        lead.task_add(&[("saved task".into(), None)]).unwrap();
        let w = lead.join_child("Analyst1", "analyst", "m", Some(n2.clone()));
        w.record_start("analyst", Some("analyst"), "before restart");
        w.finish("", true, End::Done);
    }

    // Reopen and continue the cut-off run via resume_flow_run: saved brief & board stay available.
    {
        let lead = Hub::new().join_root(Some(sessions.clone()), Some("s1"), Arc::new(|_| {}));
        lead.set_flow(Some("lead".into()), None, Some(policy()), true);
        lead.resume_flow_run("resumed-run".into());
        let w = lead.join_child("WorkerResumed", "worker", "m", Some(n3.clone()));
        let brief = w.take_brief().expect("resumed run should see cut-off run's brief & open tasks");
        assert!(brief.contains("SAVED_BEFORE_RESTART") && brief.contains("saved task"), "{brief}");
        assert_eq!(w.tasks().unwrap().len(), 1);
    }

    // Reopen and start a fresh run via set_flow_run: pre-restart brief, tasks, and seats are isolated.
    {
        let lead = Hub::new().join_root(Some(sessions), Some("s1"), Arc::new(|_| {}));
        lead.set_flow(Some("lead".into()), None, Some(policy()), true);
        lead.set_flow_run(Some("fresh-run-after-restart".into()));
        let w = lead.join_child("WorkerFresh", "worker", "m", Some(n3));
        assert_eq!(w.take_brief(), None, "fresh custom flow run after restart must not inherit pre-restart brief/tasks");
        assert!(w.tasks().unwrap().is_empty());
        assert!(!w.roster().unwrap().contains("@Analyst1"));
    }

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn concurrent_ask_agent_calls_to_finished_worker_revive_once_and_answer_both() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let target = lead.join_child("Worker1", "worker", "m", None);
    target.record_start("worker", None, "build parser");
    let asker_a = lead.join_child("AskerA", "worker", "m", None);
    let asker_b = lead.join_child("AskerB", "worker", "m", None);
    target.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);

    let revive_count = Arc::new(AtomicUsize::new(0));
    let count_clone = revive_count.clone();
    let lead_for_reviver = lead.clone();
    lead.set_reviver(Some(Arc::new(move |revive| {
        count_clone.fetch_add(1, Ordering::SeqCst);
        // Pause briefly before seating the revived peer so the concurrent caller
        // reliably observes the in-flight `reviving` reservation.
        thread::sleep(Duration::from_millis(50));
        let revived = lead_for_reviver
            .try_join_revived(&revive.name, "worker", "m", revive.node.clone())
            .expect("concurrent askers must not spawn duplicate revivals");
        revived.record_start("worker", None, "answer questions");
        revived.answer(revive.question, &format!("reply to {}", revive.body)).unwrap();

        // Wait for the second concurrent caller's question delivered to the newly-live seat.
        let unread = revived.inbox(true, 10, Duration::from_secs(5), &AbortSignal::default()).unwrap();
        let second = unread.iter().find(|msg| msg.kind == MessageKind::Question).expect("second question delivered to revived seat");
        revived.answer(second.id, &format!("reply to {}", second.body)).unwrap();
        revived.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nanswered\n</output>\n</agent-report>", true, End::Done);
    })));

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (a, b) = (asker_a.clone(), asker_b.clone());
    let (b1, b2) = (barrier.clone(), barrier);
    let h1 = thread::spawn(move || {
        b1.wait();
        a.ask("Worker1", "question-A", Duration::from_secs(10), &AbortSignal::default())
    });
    let h2 = thread::spawn(move || {
        b2.wait();
        b.ask("Worker1", "question-B", Duration::from_secs(10), &AbortSignal::default())
    });

    let r1 = h1.join().unwrap().expect("AskerA must be answered");
    let r2 = h2.join().unwrap().expect("AskerB must be answered");
    assert_eq!(revive_count.load(Ordering::SeqCst), 1, "finished worker must be revived exactly once");
    assert!(matches!(r1, Asked::Answered { ref answer, .. } if answer.body == "reply to question-A"), "{r1:?}");
    assert!(matches!(r2, Asked::Answered { ref answer, .. } if answer.body == "reply to question-B"), "{r2:?}");
}

#[test]
fn concurrent_ask_agent_calls_serialize_when_revived_worker_answers_one_at_a_time() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let target = lead.join_child("Worker1", "worker", "m", None);
    target.record_start("worker", None, "build parser");
    let asker_a = lead.join_child("AskerA", "worker", "m", None);
    let asker_b = lead.join_child("AskerB", "worker", "m", None);
    target.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let (in_flight_c, max_c, lead_c) = (in_flight.clone(), max_in_flight.clone(), lead.clone());
    lead.set_reviver(Some(Arc::new(move |revive| {
        let now = in_flight_c.fetch_add(1, Ordering::SeqCst) + 1;
        max_c.fetch_max(now, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(30));
        let revived = lead_c.try_join_revived(&revive.name, "worker", "m", revive.node.clone()).expect("revivals must never overlap");
        revived.record_start("worker", None, "answer one");
        // Answer only the prompt question and exit immediately, leaving any
        // second question to trigger a clean serialized follow-up revival.
        revived.answer(revive.question, &format!("single-{}", revive.body)).unwrap();
        revived.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
        in_flight_c.fetch_sub(1, Ordering::SeqCst);
    })));

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (b1, b2) = (barrier.clone(), barrier);
    let (a, b) = (asker_a.clone(), asker_b.clone());
    let h1 = thread::spawn(move || {
        b1.wait();
        a.ask("Worker1", "Q1", Duration::from_secs(10), &AbortSignal::default())
    });
    let h2 = thread::spawn(move || {
        b2.wait();
        b.ask("Worker1", "Q2", Duration::from_secs(10), &AbortSignal::default())
    });

    let r1 = h1.join().unwrap().expect("AskerA answered");
    let r2 = h2.join().unwrap().expect("AskerB answered");
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1, "at most one revival may run at once");
    assert!(matches!(r1, Asked::Answered { ref answer, .. } if answer.body == "single-Q1"), "{r1:?}");
    assert!(matches!(r2, Asked::Answered { ref answer, .. } if answer.body == "single-Q2"), "{r2:?}");
}

#[test]
fn panicking_reviver_wakes_ask_agent_immediately() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let target = lead.join_child("Worker1", "worker", "m", None);
    target.record_start("worker", None, "work");
    let asker = lead.join_child("Asker", "worker", "m", None);
    target.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);

    lead.set_reviver(Some(Arc::new(|_revive| {
        panic!("simulated reviver panic");
    })));

    let started = Instant::now();
    let err = asker.ask("Worker1", "are you there?", Duration::from_secs(120), &AbortSignal::default()).unwrap_err();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_secs(2), "ask_agent hung after reviver panic: {elapsed:?}");
    assert!(err.contains("@Worker1 finished without answering"), "{err}");

    // The RAII guard also cleared `reviving`, so a subsequent healthy revival succeeds.
    let lead_for_reviver = lead.clone();
    lead.set_reviver(Some(Arc::new(move |revive| {
        let revived = lead_for_reviver.try_join_revived(&revive.name, "worker", "m", revive.node.clone()).unwrap();
        revived.answer(revive.question, "recovered").unwrap();
        revived.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\nok\n</output>\n</agent-report>", true, End::Done);
    })));
    let ok = asker.ask("Worker1", "second try?", Duration::from_secs(5), &AbortSignal::default()).unwrap();
    assert!(matches!(ok, Asked::Answered { ref answer, .. } if answer.body == "recovered"), "{ok:?}");
}

#[test]
fn resolve_one_picks_newest_finished_seat_after_revival() {
    // Part A: parent changed on revival (lead -> Helper). `resolve_one` must
    // inspect the newest finished seat (Helper's), not the oldest (lead's).
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let helper = lead.join_child("Helper", "worker", "m", None);
    let first = lead.join_child("Worker1", "worker", "m", None);
    first.record_start("worker", None, "first run");
    first.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\ndone\n</output>\n</agent-report>", true, End::Done);

    let second = helper.join_child("Worker1", "worker", "m", None);
    second.record_start("worker", None, "second run");
    second.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\ndone\n</output>\n</agent-report>", true, End::Done);

    let err = lead.send(Some("Worker1"), "ping", None, false, &[]).unwrap_err();
    assert!(err.contains("@Helper can give it more work"), "expected newest finished seat's parent (@Helper), got: {err}");

    // Part B: flow node permissions changed on revival (`a` unreachable from `p`,
    // `b` reachable from `p`). `resolve_one` must agree with `finished_peer` on
    // the newest finished seat (`b`) rather than refusing based on the stale seat (`a`).
    let hub2 = Hub::new();
    let lead2 = hub2.join_root(None, None, Arc::new(|_| {}));
    let (a, b, p): (NodePath, NodePath, NodePath) = ("a".into(), "b".into(), "p".into());
    let mut talk = TalkPolicy::default();
    talk.pairs.insert((p.clone(), b.clone()));
    lead2.set_flow(Some("lead".into()), None, Some(Arc::new(talk)), true);
    lead2.set_reviver(Some(Arc::new(|_| {})));

    let peer = lead2.join_child("Peer", "p", "m", Some(p));
    let old_seat = lead2.join_child("Worker1", "a", "m", Some(a));
    old_seat.record_start("a", None, "old");
    old_seat.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\ndone\n</output>\n</agent-report>", true, End::Done);

    let new_seat = lead2.join_child("Worker1", "b", "m", Some(b));
    new_seat.record_start("b", None, "new");
    new_seat.finish("<agent-report from=\"Worker1\" status=\"done\">\n<output>\ndone\n</output>\n</agent-report>", true, End::Done);

    let err2 = peer.send(Some("Worker1"), "ping", None, false, &[]).unwrap_err();
    assert!(
        err2.contains("@Worker1 has finished") && err2.contains("`ask_agent` brings it back"),
        "resolve_one must pick the newest finished seat consistently with finished_peer, got: {err2}"
    );
}

#[test]
fn try_join_revived_rejects_already_live_seat() {
    let hub = Hub::new();
    let lead = hub.join_root(None, None, Arc::new(|_| {}));
    let live = lead.join_child("Worker1", "worker", "m", None);
    let err = lead.try_join_revived("worker1", "worker", "m", None).map(|_| ()).unwrap_err();
    assert!(err.contains("@Worker1 is still running; message it instead."), "{err}");
    live.finish("", true, End::Done);
    let revived = lead.try_join_revived("Worker1", "worker", "m", None).expect("finished seat can rejoin");
    assert_eq!(revived.name(), "Worker1");
}

#[test]
fn conductor_root_is_hidden_from_local_agents_cross_run_targets_and_ask() {
    let dir = std::env::temp_dir().join(format!("dove-bus-conductor-{}", uuid::Uuid::now_v7()));
    let other_dir = std::env::temp_dir().join(format!("dove-bus-conductor-other-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    let hub = Hub::new();
    let conductor = hub.join_root(None, Some("s-conductor"), Arc::new(|_| {}));
    conductor.set_conductor(true);
    conductor.set_place(&dir);
    conductor.set_presence(Presence::Idle, None);

    // No lead seat advertised when only a Conductor-mode root is present.
    assert!(hub.local_agents(&dir).is_empty(), "conductor root must not advertise: {:?}", hub.local_agents(&dir));

    // A spawned flow worker IS advertised (with lead: false), while the root stays hidden.
    let worker = conductor.join_child("Coder1", "coder", "fake/m", None);
    worker.record_start("coder", Some("coder"), "edit api");
    worker.set_presence(Presence::Working, None);
    let advertised = hub.local_agents(&dir);
    assert_eq!(advertised.len(), 1, "{advertised:?}");
    assert_eq!((advertised[0].name.as_str(), advertised[0].lead), ("Coder1", false));

    // Intra-run worker asking the conductor root fails immediately instead of hanging.
    let t0 = Instant::now();
    let err = worker.ask("@parent", "Should I refactor?", Duration::from_secs(10), &AbortSignal::default()).unwrap_err();
    assert!(t0.elapsed() < Duration::from_secs(1), "ask to conductor stalled: {:?}", t0.elapsed());
    assert!(err.contains("conductor"), "{err}");

    // Another local session cannot target or see the conductor root as an addressable lead.
    let other = hub.join_root(None, Some("s-other"), Arc::new(|_| {}));
    other.set_place(&other_dir);
    other.set_presence(Presence::Working, None);
    assert!(other.send(Some("@Flock"), "hi", None, false, &[]).is_err());
    assert!(!other.roster().unwrap().contains("Other Flock sessions"), "{}", other.roster().unwrap());
    assert_eq!(other.lead_of("s-conductor"), None);

    // Live Share notices skip conductor runs instead of accumulating unread.
    hub.notice(&dir, "Carol joined");
    assert_eq!(conductor.briefing(), None);

    // Switching back from Conductor mode restores the root seat and wakes `wait_roster` immediately.
    let seen = hub.roster_version();
    let stop = Arc::new(AtomicBool::new(false));
    let (h2, s2) = (hub.clone(), stop.clone());
    let waiter = thread::spawn(move || h2.wait_roster(seen, &s2));
    thread::sleep(Duration::from_millis(10));
    let wake_at = Instant::now();
    conductor.set_conductor(false);
    let next = waiter.join().unwrap();
    assert!(wake_at.elapsed() < Duration::from_millis(100), "wait_roster woke too slowly: {:?}", wake_at.elapsed());
    assert!(next.is_some_and(|v| v > seen), "expected roster bump past {seen}, got {next:?}");

    let restored = hub.local_agents(&dir);
    assert!(restored.iter().any(|agent| agent.name == "Flock" && agent.lead), "{restored:?}");
    assert!(restored.iter().any(|agent| agent.name == "Coder1" && !agent.lead), "{restored:?}");
    assert_eq!(other.lead_of("s-conductor").as_deref(), Some("Flock"));

    drop(worker);
    drop(other);
    drop(conductor);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&other_dir);
}
