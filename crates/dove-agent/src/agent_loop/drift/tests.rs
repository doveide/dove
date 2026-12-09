use core::prelude::v1::test;

use serde_json::json;

use super::*;

/// The project and the system's temp folder, absolute on this platform.
const CWD: &str = if dove_os::paths::DRIVES { "C:/work/p" } else { "/work/p" };
const TEMP: &str = if dove_os::paths::DRIVES { "C:/temp" } else { "/temp" };

fn scratch() -> Scratch {
    Scratch::new(Path::new(TEMP), "s1")
}

fn result(name: &str, text: &str, is_error: bool) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: format!("{name}-id"),
        tool_name: name.into(),
        content: vec![Content::Text { text: text.into(), text_signature: None }],
        is_error,
        timestamp: 0,
    }
}

fn call(name: &str, args: Json) -> (String, String, Json) {
    (format!("{name}-id"), name.into(), args)
}

/// One step of `(tool, args, output, is_error)` calls; whether the
/// reminder went on it (and on its last result).
fn step(drift: &mut Drift, calls: &[(&str, Json, &str, bool)]) -> bool {
    let ran: Vec<_> = calls.iter().map(|(name, args, _, _)| call(name, args.clone())).collect();
    let mut results: Vec<_> = calls.iter().map(|(name, _, text, error)| result(name, text, *error)).collect();
    let sent = drift.observe(Path::new(CWD), &scratch(), &ran, &mut results, false);
    let on_last = results.last().is_some_and(|result| text(result).contains("reason=\"drift\""));
    assert_eq!(sent, on_last);
    sent
}

fn change(drift: &mut Drift) {
    assert!(!step(drift, &[("write", json!({ "path": "src/a.py", "content": "x" }), "Wrote src/a.py", false)]));
}

fn pass(drift: &mut Drift) -> bool {
    step(drift, &[("bash", json!({ "command": "python -m pytest -q" }), "3 passed in 0.1s", false)])
}

fn experiment(drift: &mut Drift) -> bool {
    step(
        drift,
        &[
            ("write", json!({ "path": "$TMPDIR/bench.py", "content": "x" }), "Created bench.py", false),
            ("bash", json!({ "command": "cd \"$TMPDIR\" && python bench.py" }), "11.4 us/message", false),
        ],
    )
}

fn look(drift: &mut Drift) -> bool {
    step(drift, &[("read", json!({ "path": "src/a.py" }), "x", false)])
}

#[test]
fn scratch_work_after_green_is_reminded_at_k_and_2k_only() {
    let mut drift = Drift::default();
    change(&mut drift);
    assert!(!pass(&mut drift));
    // The check is the first step since the change.
    let sent: Vec<bool> = (2..=STEPS * 3 + 2).map(|_| experiment(&mut drift)).collect();
    let at: Vec<usize> = sent.iter().enumerate().filter(|(_, sent)| **sent).map(|(ix, _)| ix + 2).collect();
    assert_eq!(at, [STEPS, STEPS * 2]);
    // It counts every step since the change.
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    let mut results = vec![result("read", "x", false)];
    for _ in 2..STEPS {
        experiment(&mut drift);
    }
    assert!(drift.observe(Path::new(CWD), &scratch(), &[call("read", json!({ "path": "src/a.py" }))], &mut results, false));
    assert!(text(&results[0]).ends_with(&reminder(STEPS)), "{results:?}");
    assert!(reminder(STEPS).contains("12 steps since your last change to the project"));
}

#[test]
fn looking_counts_once_some_of_it_was_scratch_work() {
    // Reads and commands alone: exploring, not drifting.
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    assert!((0..STEPS * 3).all(|_| !look(&mut drift)));
    // One scratch file among them, or a poll: the streak is due.
    for scratch_work in [
        ("write", json!({ "path": "/tmp/x.py", "content": "x" })),
        ("edit", json!({ "path": format!("{TEMP}/dove/s1/x.py"), "edits": [] })),
        ("service", json!({ "op": "logs", "name": "baseline" })),
        ("service", json!({ "op": "wait", "name": "baseline" })),
        ("bash", json!({ "command": "sleep 60" })),
    ] {
        let mut drift = Drift::default();
        change(&mut drift);
        pass(&mut drift);
        for _ in 2..STEPS - 1 {
            assert!(!look(&mut drift));
        }
        assert!(!step(&mut drift, &[(scratch_work.0, scratch_work.1.clone(), "ok", false)]), "{scratch_work:?}");
        assert!(look(&mut drift), "{scratch_work:?}");
    }
}

#[test]
fn no_reminder_without_green_checks_or_a_change() {
    // Before any change to the project.
    let mut drift = Drift::default();
    pass(&mut drift);
    assert!((0..STEPS * 3).all(|_| !experiment(&mut drift)));
    // No check since the change.
    let mut drift = Drift::default();
    change(&mut drift);
    assert!((0..STEPS * 3).all(|_| !experiment(&mut drift)));
    // A failing check: debugging. Passing again makes it due.
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    assert!(!step(&mut drift, &[("bash", json!({ "command": "python -m pytest -q" }), "1 failed, 2 passed", true)]));
    assert!((0..STEPS * 3).all(|_| !experiment(&mut drift)));
    assert!(pass(&mut drift));
    // A failed build too.
    let mut drift = Drift::default();
    change(&mut drift);
    assert!(!step(&mut drift, &[("build", json!({}), "error[E0425]", true)]));
    assert!((0..STEPS * 3).all(|_| !experiment(&mut drift)));
}

#[test]
fn a_project_change_starts_over_and_a_failed_write_is_none() {
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    for _ in 2..STEPS {
        experiment(&mut drift);
    }
    // A change (an edit's `files` too) and a passing check: STEPS more to go.
    assert!(!step(
        &mut drift,
        &[
            ("edit", json!({ "files": [{ "path": "src/b.py", "edits": [] }] }), "ok", false),
            ("bash", json!({ "command": "python -m pytest -q" }), "3 passed", false),
        ]
    ));
    for _ in 1..STEPS - 1 {
        assert!(!experiment(&mut drift));
    }
    // A write that failed changed nothing; it counts as a step like any other.
    assert!(!step(&mut drift, &[("write", json!({ "path": "src/a.py", "content": "x" }), "denied", true)]));
    assert!(experiment(&mut drift));
}

#[test]
fn driving_the_app_or_other_agents_neither_counts_nor_ends_the_streak() {
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    for _ in 2..STEPS {
        experiment(&mut drift);
    }
    for neutral in [
        ("browser", json!({ "action": "click" })),
        ("service", json!({ "op": "start", "command": "npm run dev", "name": "web" })),
        ("service", json!({ "op": "stop", "name": "web" })),
        ("task", json!({ "tasks": [] })),
    ] {
        // Beside scratch work in the same step too.
        assert!(!step(&mut drift, &[(neutral.0, neutral.1.clone(), "ok", false), ("read", json!({ "path": "a" }), "x", false)]));
    }
    assert!(experiment(&mut drift));
}

#[test]
fn a_turn_starts_counting_again_and_another_reminder_defers_it() {
    let mut drift = Drift::default();
    change(&mut drift);
    pass(&mut drift);
    for _ in 2..STEPS * 3 {
        experiment(&mut drift);
    }
    // A new turn: not in its first STEPS steps.
    drift.new_turn();
    let at = (1..=STEPS).find(|_| experiment(&mut drift));
    assert_eq!(at, Some(STEPS));
    // `quiet` (the checks-passed reminder went on the step): the next one.
    drift.new_turn();
    for _ in 1..STEPS {
        experiment(&mut drift);
    }
    let ran = [call("read", json!({ "path": "src/a.py" }))];
    let mut results = [result("read", "x", false)];
    assert!(!drift.observe(Path::new(CWD), &scratch(), &ran, &mut results, true));
    assert!(experiment(&mut drift));
}

#[test]
fn project_paths_are_under_cwd_and_outside_scratch() {
    let (cwd, scratch) = (Path::new(CWD), scratch());
    let mut paths = vec![
        ("src/a.py".to_owned(), true),
        ("./README.md".to_owned(), true),
        (format!("{CWD}/src/a.py"), true),
        ("/c/work/p/b.py".to_owned(), dove_os::paths::DRIVES),
        (format!("{CWD}2/a.py"), false),
        ("../other/a.py".to_owned(), false),
        ("$TMPDIR/bench.py".to_owned(), false),
        (format!("{TEMP}/dove/s1/bench.py"), false),
    ];
    // Windows folds case and reads `\` as a separator.
    if dove_os::paths::DRIVES {
        paths.push(("c:\\WORK\\p\\b.py".to_owned(), true));
    }
    for (path, inside) in paths {
        assert_eq!(in_project(cwd, &scratch, &path), inside, "{path}");
    }
}

/// The rule replayed over saved bench sessions (copies of their `dove.db`):
/// `DOVE_DRIFT_BACKTEST` names a folder whose subfolders each hold one.
/// Prints, per agent transcript that would get a reminder, the steps it
/// would go on.
#[test]
#[ignore = "reads saved sessions named by DOVE_DRIFT_BACKTEST"]
fn backtest() {
    use std::sync::atomic::AtomicBool;

    use crate::{
        guards::replay::{self, Block, Scope},
        session::SessionStore,
    };

    let root = std::env::var("DOVE_DRIFT_BACKTEST").expect("DOVE_DRIFT_BACKTEST");
    let mut dirs: Vec<_> = std::fs::read_dir(&root).unwrap().filter_map(Result::ok).map(|entry| entry.path()).collect();
    dirs.sort();
    let (mut transcripts, mut steps, mut fired_in, mut reminders) = (0, 0, 0, 0);
    for dir in dirs.iter().filter(|dir| dir.join("dove.db").is_file()) {
        let store = SessionStore::open(dir).unwrap();
        let scope = Scope { sessions: usize::MAX, ..Scope::default() };
        let (loaded, _) = replay::load(&store, &scope, &AtomicBool::new(false)).unwrap();
        for transcript in loaded {
            transcripts += 1;
            let scratch = Scratch::for_session(&transcript.session);
            let mut drift = Drift::default();
            let mut at = Vec::new();
            let mut index = 0;
            for turn in &transcript.turns {
                drift.new_turn();
                for step in &turn.steps {
                    index += 1;
                    let mut calls = Vec::new();
                    let mut results = Vec::new();
                    for block in &step.blocks {
                        let Block::Call(call) = block else { continue };
                        let (name, args) = resolve(&call.name, &call.args);
                        calls.push((call.id.clone(), name.clone(), args));
                        let (output, is_error) =
                            call.result.as_ref().map_or((String::new(), false), |result| (result.output.clone(), result.is_error));
                        results.push(result(&name, &output, is_error));
                    }
                    if calls.is_empty() {
                        continue;
                    }
                    steps += 1;
                    if drift.observe(&transcript.cwd, &scratch, &calls, &mut results, false) {
                        at.push(format!("step {index} (+{}s)", (step.at - turn.steps[0].at) / 1000));
                    }
                }
            }
            if !at.is_empty() {
                fired_in += 1;
                reminders += at.len();
                let agent = transcript.agent.as_deref().unwrap_or("main");
                println!("FIRED {} {agent} {} steps: {}", dir.display(), transcript.steps(), at.join(", "));
            }
        }
    }
    println!("BACKTEST K={STEPS}: {transcripts} transcripts, {steps} steps, reminders {reminders} in {fired_in} transcripts");
}

/// A gateway call (`tool` with `name` and `args`) as the call it made.
fn resolve(name: &str, args: &Json) -> (String, Json) {
    match (name, args.get("name").and_then(Json::as_str)) {
        ("tool", Some(target)) => (target.to_owned(), args.get("args").cloned().unwrap_or_else(|| json!({}))),
        _ => (name.to_owned(), args.clone()),
    }
}
