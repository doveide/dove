use core::prelude::v1::test;
use std::time::Instant;

use super::*;

struct Fixture {
    events: Arc<Mutex<Vec<Event>>>,
    desk: Arc<Desk>,
}

fn fixture() -> Fixture {
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let sink = events.clone();
    let emit: Emit = Arc::new(move |event| sink.lock().unwrap().push(event));
    Fixture { desk: Desk::new(emit), events }
}

impl Fixture {
    fn budget(&self, limit: Option<f64>) -> Budget {
        let sink = self.events.clone();
        let emit: Emit = Arc::new(move |event| sink.lock().unwrap().push(event));
        Budget::new("run-1".into(), "Research + build".into(), limit, emit, Some(self.desk.clone()))
    }

    fn states(&self) -> Vec<BudgetState> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::Flow(FlowEvent::Budget { state, .. }) => Some(*state),
                _ => None,
            })
            .collect()
    }

    /// The question on screen, waiting up to 5 s for it.
    fn question(&self) -> Approval {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let shown = self.events.lock().unwrap().iter().rev().find_map(|event| match event {
                Event::ApprovalRequested(approval) => Some(approval.clone()),
                _ => None,
            });
            if let Some(approval) = shown {
                return approval;
            }
            assert!(Instant::now() < deadline, "no question was asked");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn eighty_percent_warns_once_and_the_limit_pauses_until_the_user_continues() {
    let fx = fixture();
    let budget = fx.budget(Some(10.0));
    assert_eq!(budget.charge(Some(&"n1".into()), 5.0), BudgetState::Ok);
    assert_eq!(budget.charge(Some(&"n1".into()), 3.5), BudgetState::Warning);
    assert_eq!(budget.charge(None, 0.5), BudgetState::Warning);
    assert_eq!(fx.states(), [BudgetState::Warning], "one warning");
    let (warnings, reminder) = budget.warning();
    assert_eq!(warnings, 1);
    assert_eq!(
        reminder.unwrap(),
        "<system-reminder>\nThe run has used 90 % of its $10 budget; finish what you're doing and report.\n</system-reminder>"
    );
    assert!(budget.wait(&AbortSignal::default()).is_ok(), "a warning doesn't hold anyone");

    assert_eq!(budget.charge(Some(&"n2".into()), 1.25), BudgetState::Paused);
    let question = fx.question();
    assert_eq!(question.title, "‘Research + build’ reached its $10.00 limit for a run.");
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    // $0.25 past the limit and a quarter of it for the next request, rounded up.
    assert_eq!(labels, ["Allow $3.00 more, this run only", "Raise the flow's limit", "Stop and keep what's done"]);
    assert!(question.detail.as_deref().unwrap().ends_with("kind=budget;node=n2;flow=Research + build;spent=10.25;limit=10.00;allow=3.00"));

    // Two agents wait before their next request.
    let budget = Arc::new(budget);
    let waiting: Vec<_> = (0..2)
        .map(|_| {
            let budget = budget.clone();
            thread::spawn(move || budget.wait(&AbortSignal::default()))
        })
        .collect();
    thread::sleep(Duration::from_millis(150));
    assert!(waiting.iter().all(|agent| !agent.is_finished()), "paused agents wait");
    assert!(fx.desk.answer(&question.id, &question.options[0].id));
    for agent in waiting {
        assert_eq!(agent.join().unwrap(), Ok(()));
    }
    until("the new limit", || budget.limit() == Some(13.0));
    assert!(!budget.paused());
    assert_eq!(fx.states().last(), Some(&BudgetState::Ok), "10.25 of 13 is under 80 %");
}

#[test]
fn stop_ends_every_waiting_agent_and_set_run_budget_releases_them() {
    let fx = fixture();
    let budget = Arc::new(fx.budget(Some(1.0)));
    assert_eq!(budget.charge(None, 1.0), BudgetState::Paused);
    let question = fx.question();
    let waiter = {
        let budget = budget.clone();
        thread::spawn(move || budget.wait(&AbortSignal::default()))
    };
    assert!(fx.desk.answer(&question.id, STOP_RUN));
    assert_eq!(waiter.join().unwrap().unwrap_err(), "Stopped: the run spent its $1 budget and you chose to stop it.");
    assert!(budget.stopped());

    let fx = fixture();
    let budget = Arc::new(fx.budget(Some(2.0)));
    budget.charge(None, 2.5);
    let question = fx.question();
    let waiter = {
        let budget = budget.clone();
        thread::spawn(move || budget.wait(&AbortSignal::default()))
    };
    // Command::SetRunBudget: the question goes away and the agents go on.
    budget.set_limit(Some(5.0));
    assert_eq!(waiter.join().unwrap(), Ok(()));
    assert!(fx.events.lock().unwrap().iter().any(|event| matches!(event, Event::ApprovalResolved { id } if *id == question.id)));
    // Lowered below what was spent: paused again; no limit: free.
    budget.set_limit(Some(1.0));
    assert!(budget.paused());
    budget.set_limit(None);
    assert!(!budget.paused() && budget.wait(&AbortSignal::default()).is_ok());
    // A stopped session doesn't wait forever.
    budget.set_limit(Some(0.5));
    let abort = AbortSignal::default();
    abort.abort();
    assert_eq!(budget.wait(&abort).unwrap_err(), "Aborted.");
}

#[test]
fn a_copy_over_its_task_budget_asks_alone_and_a_raise_covers_its_siblings() {
    let fx = fixture();
    let budget = Arc::new(fx.budget(None));
    let node: NodePath = "n6".into();
    let asking = {
        let (budget, node) = (budget.clone(), node.clone());
        thread::spawn(move || budget.ask_task(&node, "Summarizer3", "Summarizer", 0.05, &AbortSignal::default()))
    };
    let question = fx.question();
    assert_eq!(question.title, "Summarizer3 reached its $0.05 task budget. Continue?");
    let labels: Vec<&str> = question.options.iter().map(|option| option.label.as_str()).collect();
    assert_eq!(labels, ["Continue up to $0.10", "Raise it for every Summarizer copy in this run", "Stop this copy"]);
    assert!(budget.wait(&AbortSignal::default()).is_ok(), "the rest of the run isn't paused");
    assert_eq!(budget.task_limit(&node, 0.05), 0.05);
    assert!(fx.desk.answer(&question.id, TASK_RAISE));
    assert_eq!(asking.join().unwrap(), TaskBudget::Continue(0.1));
    assert!((budget.task_limit(&node, 0.05) - 0.1).abs() < 1e-12, "every copy of the node");
    assert_eq!(budget.task_limit(&"n3".into(), 3.0), 3.0);

    let abort = AbortSignal::default();
    abort.abort();
    assert_eq!(budget.ask_task(&node, "Summarizer4", "Summarizer", 0.1, &abort), TaskBudget::Stop);
}

#[test]
fn gates_hold_copies_per_node_and_agents_per_run() {
    let defs =
        crate::subagent::discover_agents(&std::env::temp_dir().join("dove-gates-none"), &std::env::temp_dir().join("dove-gates-none"));
    let mut compiled = super::super::compile::builtin(&defs, crate::roles::Routing::Inherit);
    compiled.agents.get_mut("worker").unwrap().copies = 2;
    compiled.limits.max_agents = 3;
    let gates = Gates::new(&compiled);
    let (worker, runner): (NodePath, NodePath) = ("worker".into(), "runner".into());
    let abort = AbortSignal::default();
    let first = gates.admit(&worker, &abort).unwrap();
    let _second = gates.admit(&worker, &abort).unwrap();
    let stopped = AbortSignal::default();
    stopped.abort();
    assert!(gates.admit(&worker, &stopped).is_none(), "two copies at once");
    let _runner = gates.admit(&runner, &abort).unwrap();
    assert!(gates.admit(&runner, &stopped).is_none(), "three agents at once");
    assert_eq!(gates.running(&worker), (2, 3));
    drop(first);
    assert!(gates.admit(&worker, &stopped).is_some(), "a freed seat is taken again");
}

#[test]
fn amounts_read_as_people_write_them() {
    assert_eq!(usd(15.0), "$15");
    assert_eq!(usd(0.1), "$0.10");
    assert_eq!(usd(12.5), "$12.50");
    assert_eq!(usd_exact(10.0), "$10.00");
}

#[test]
fn unpriced_model_warns_once_when_flow_or_task_budget_is_active() {
    use dove_llm::{Api, Compat, Pricing};

    let mk_model = |id: &str, pricing: Pricing| Model {
        provider: "venice".into(),
        id: id.into(),
        name: id.into(),
        api: Api::OpenAiChat,
        base_url: "https://api.venice.ai/api/v1".into(),
        context_window: 1_000_000,
        max_tokens: 64_000,
        images: false,
        thinking: None,
        pricing,
        compat: Compat::default(),
        headers: Vec::new(),
    };
    let notices = |fx: &Fixture| -> Vec<String> {
        fx.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|ev| match ev {
                Event::ItemAdded(Item::Notice { text, .. }) => Some(text.clone()),
                _ => None,
            })
            .collect()
    };

    let unpriced = mk_model("deepseek-v4.1-flash-1214-uncensored", Pricing::default());
    let priced = mk_model("deepseek-v4-1-flash-1214", Pricing { input: 0.15, output: 0.6, cache_read: 0.0075, cache_write: 0.0 });

    // Budgeted flow warns once for the unpriced model and stays silent for priced models.
    let fx = fixture();
    let budget = fx.budget(Some(5.0));
    budget.note_unpriced(&priced, None);
    assert!(notices(&fx).is_empty(), "priced model should not warn");
    budget.note_unpriced(&unpriced, None);
    budget.note_unpriced(&unpriced, None);
    let seen = notices(&fx);
    assert_eq!(seen.len(), 1, "should warn exactly once per unpriced model: {seen:?}");
    assert!(seen[0].contains("venice/deepseek-v4.1-flash-1214-uncensored") && seen[0].contains("$5 budget"), "{}", seen[0]);

    // No flow budget and no task budget: no warning.
    let fx2 = fixture();
    let unlimited = fx2.budget(None);
    unlimited.note_unpriced(&unpriced, None);
    assert!(notices(&fx2).is_empty());

    // Task budget alone still warns.
    unlimited.note_unpriced(&unpriced, Some(0.5));
    let seen2 = notices(&fx2);
    assert_eq!(seen2.len(), 1);
    assert!(seen2[0].contains("$0.50 task budget"), "{}", seen2[0]);
}

#[test]
fn requests_are_admitted_against_what_is_spent_and_reserved() {
    let fx = fixture();
    let budget = fx.budget(Some(3.0));
    let go = |admit: Admit| match admit {
        Admit::Go(reservation) => reservation,
        Admit::Wait => panic!("held back"),
        Admit::Stop(error) => panic!("{error}"),
        Admit::Aborted => panic!("stopped"),
    };
    let first = go(budget.try_reserve(1.0));
    let second = go(budget.try_reserve(1.0));
    assert_eq!(fx.states(), Vec::<BudgetState>::new(), "2 of 3 reserved: under 80 %");
    let third = go(budget.try_reserve(1.0));
    assert_eq!(fx.states(), [BudgetState::Warning], "80 % of spent and reserved warns");
    assert!(matches!(budget.try_reserve(0.5), Admit::Wait), "no room while three are in flight");
    // Settled: the first cost a little more than reserved.
    budget.charge(None, 1.2);
    drop(first);
    assert!((budget.reserved() - 2.0).abs() < 1e-9);
    assert!(matches!(budget.try_reserve(0.5), Admit::Wait), "1.2 + 2 + 0.5 is over 3");
    budget.charge(None, 1.0);
    drop(second);
    budget.charge(None, 1.0);
    drop(third);
    // Spent 3.2: paused; nothing goes out until the user answers.
    assert!(budget.paused());
    assert!(matches!(budget.try_reserve(0.1), Admit::Wait));
    budget.set_limit(Some(3.5));
    // A request bigger than what is left goes out alone (one request over at most)…
    let last = go(budget.try_reserve(1.0));
    // …and nothing else meanwhile.
    assert!(matches!(budget.try_reserve(0.1), Admit::Wait));
    drop(last);
    budget.stop();
    assert!(matches!(budget.try_reserve(0.1), Admit::Aborted));
}

/// The user's Stop (no budget set, or one not reached) cuts the run's
/// agents off: nothing of it reads as a budget, and nothing waits.
#[test]
fn a_stop_by_you_is_never_a_budget_stop() {
    for limit in [None, Some(10.0)] {
        let fx = fixture();
        let budget = Arc::new(fx.budget(limit));
        budget.charge(None, 0.12);
        budget.stop();
        assert!(budget.stopped() && budget.stopped_by_you());
        assert!(matches!(budget.try_reserve(0.1), Admit::Aborted));
        assert_eq!(budget.wait(&AbortSignal::default()).unwrap_err(), "Aborted.");
    }

    // Stopped at its budget, it says so; the flow's own stop asks nobody.
    let fx = fixture();
    let budget = Arc::new(fx.budget(Some(1.0)));
    budget.stop_at_limit();
    assert_eq!(budget.charge(None, 1.0), BudgetState::Paused);
    assert!(budget.stopped() && !budget.stopped_by_you());
    let Admit::Stop(why) = budget.try_reserve(0.1) else { panic!("stopped at its budget") };
    assert_eq!(why, "Stopped: the run spent its $1 budget.");
}

#[test]
fn nested_tasks_yield_seats_and_never_exceed_max_agents() {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    let defs =
        crate::subagent::discover_agents(&std::env::temp_dir().join("dove-gates-nested"), &std::env::temp_dir().join("dove-gates-nested"));
    let mut compiled = super::super::compile::builtin(&defs, crate::roles::Routing::Inherit);
    compiled.agents.get_mut("worker").unwrap().copies = 2;
    compiled.agents.get_mut("runner").unwrap().copies = 2;
    compiled.limits.max_agents = 2;
    let gates = Arc::new(Gates::new(&compiled));
    let sub_node: NodePath = "worker".into();
    let leaf_node: NodePath = "runner".into();

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let bump = |active: &AtomicUsize, peak: &AtomicUsize| {
        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        now
    };

    // Both depth-1 tasks acquire both global seats simultaneously before yielding.
    let both_seated = Arc::new(Barrier::new(2));
    let started = Instant::now();
    let parents: Vec<_> = (0..2)
        .map(|_| {
            let gates = gates.clone();
            let sub_node = sub_node.clone();
            let leaf_node = leaf_node.clone();
            let active = active.clone();
            let peak = peak.clone();
            let both_seated = both_seated.clone();
            thread::spawn(move || {
                let abort = AbortSignal::default();
                let seat = gates.admit(&sub_node, &abort).expect("depth-1 admitted");
                let cur = bump(&active, &peak);
                assert!(cur <= 2, "exceeded max_agents before yield: {cur}");
                both_seated.wait();
                assert_eq!(gates.running(&sub_node), (2, 2));
                both_seated.wait();

                // Yield parent's seat while blocked waiting on a depth-2 child.
                active.fetch_sub(1, Ordering::SeqCst);
                let yielded = seat.yield_seat(&abort);
                let child = {
                    let gates = gates.clone();
                    let leaf_node = leaf_node.clone();
                    let active = active.clone();
                    let peak = peak.clone();
                    let abort = abort.clone();
                    thread::spawn(move || {
                        let leaf_seat = gates.admit(&leaf_node, &abort).expect("depth-2 admitted");
                        let cur = bump(&active, &peak);
                        assert!(cur <= 2, "exceeded max_agents during child: {cur}");
                        assert!(gates.running(&leaf_node).1 <= 2);
                        thread::sleep(Duration::from_millis(25));
                        active.fetch_sub(1, Ordering::SeqCst);
                        drop(leaf_seat);
                    })
                };
                child.join().unwrap();
                drop(yielded);

                // Parent resumed with its seat re-acquired.
                let cur = bump(&active, &peak);
                assert!(cur <= 2, "exceeded max_agents after unpark: {cur}");
                assert!(gates.running(&sub_node).1 <= 2);
                active.fetch_sub(1, Ordering::SeqCst);
                drop(seat);
            })
        })
        .collect();

    for parent in parents {
        parent.join().unwrap();
    }
    assert!(started.elapsed() < Duration::from_secs(5), "nested seat test stalled for {:?}", started.elapsed());
    assert!(peak.load(Ordering::SeqCst) <= 2, "peak active exceeded max_agents: {}", peak.load(Ordering::SeqCst));
    assert_eq!(gates.running(&sub_node), (0, 0));
    assert_eq!(gates.running(&leaf_node), (0, 0));
}

#[test]
fn self_delegation_nested_yields_abort_and_panic_are_safe() {
    let defs =
        crate::subagent::discover_agents(&std::env::temp_dir().join("dove-gates-edge"), &std::env::temp_dir().join("dove-gates-edge"));
    let mut compiled = super::super::compile::builtin(&defs, crate::roles::Routing::Inherit);
    compiled.agents.get_mut("worker").unwrap().copies = 1;
    compiled.limits.max_agents = 1;
    let gates = Arc::new(Gates::new(&compiled));
    let worker: NodePath = "worker".into();
    let abort = AbortSignal::default();

    // 1. Self-delegation with copies=1, max_agents=1: yielding frees both counts.
    let parent = gates.admit(&worker, &abort).unwrap();
    assert_eq!(gates.running(&worker), (1, 1));
    {
        let _y1 = parent.yield_seat(&abort);
        // Nested concurrent yield on the same admission does not underflow.
        let _y2 = parent.handle().yield_seat(&abort);
        assert_eq!(gates.running(&worker), (0, 0));
        let child = gates.admit(&worker, &abort).unwrap();
        assert_eq!(gates.running(&worker), (1, 1));
        drop(child);
        assert_eq!(gates.running(&worker), (0, 0));
        drop(_y2);
        // Still parked because `_y1` is alive.
        assert_eq!(gates.running(&worker), (0, 0));
    }
    assert_eq!(gates.running(&worker), (1, 1));

    // 2. Panic while yielded: RAII guard unparks safely on unwind.
    let handle = parent.handle();
    let unwind_abort = abort.clone();
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = handle.yield_seat(&unwind_abort);
        panic!("simulated tool crash");
    }));
    assert!(panicked.is_err());
    assert_eq!(gates.running(&worker), (1, 1));

    // 3. Aborted unpark leaves seat unheld and Admission::drop does not underflow.
    let yield_abort = AbortSignal::default();
    let guard = parent.yield_seat(&yield_abort);
    assert_eq!(gates.running(&worker), (0, 0));
    let other = gates.admit(&worker, &abort).unwrap();
    assert_eq!(gates.running(&worker), (1, 1));
    yield_abort.abort();
    drop(guard); // returns immediately without blocking on `other`
    assert_eq!(gates.running(&worker), (1, 1));
    drop(parent); // must not decrement `other`'s seat!
    assert_eq!(gates.running(&worker), (1, 1));
    drop(other);
    assert_eq!(gates.running(&worker), (0, 0));
}

/// When `OnBudget::Pause` (the default) hits its limit with `desk == None`
/// (headless / background execution with no interactive UI), the run must
/// stop cleanly with a clear error instead of deadlocking forever in `wait()`.
#[test]
fn headless_on_budget_pause_stops_cleanly_instead_of_deadlocking() {
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let sink = events.clone();
    let emit: Emit = Arc::new(move |event| sink.lock().unwrap().push(event));
    // Default OnBudget::Pause (do NOT call stop_at_limit()) and desk == None.
    let budget = Arc::new(Budget::new("run-headless".into(), "Headless flow".into(), Some(1.0), emit, None));
    assert_eq!(budget.charge(Some(&"n1".into()), 1.25), BudgetState::Paused);
    assert!(budget.stopped(), "headless OnBudget::Pause must stop when budget is exceeded");
    assert!(!budget.paused(), "headless OnBudget::Pause must not stay paused waiting for a nonexistent desk");
    assert!(!budget.stopped_by_you());
    let Admit::Stop(why) = budget.try_reserve(0.1) else { panic!("expected Admit::Stop when headless budget exhausted") };
    assert!(why.contains("budget") && why.contains("no interactive UI"), "unexpected stop message: {why}");
    let wait_err = budget.wait(&AbortSignal::default()).expect_err("wait() must return Err immediately rather than deadlocking");
    assert_eq!(wait_err, why);
}
