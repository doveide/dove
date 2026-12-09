//! A cheap loop signal for work that is done: once a test or build run
//! passed and nothing was edited since, reading back the agent's own files,
//! running the checks again or polling (a sleep, a service's logs) only
//! re-verifies. The first such call of a turn gets a one-line reminder on
//! its result to reply instead. Commands that only wait or look change
//! nothing, so they leave the checks settled.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use dove_llm::{Content, Json, ToolResultMessage};

use super::waiting;
use crate::tools::{bash, read::paths_of, service, util};

/// The note, after the result it rides on.
pub(crate) const REMINDER: &str = "<system-reminder reason=\"checks-passed\">Your last test/build run passed and nothing \
     changed since. If the task is done, reply now: reading your own files back, running the checks again or waiting \
     on a background run proves nothing new.</system-reminder>";

#[derive(Default)]
pub(crate) struct Settled {
    /// The checks (a command line, or `build`'s arguments) that passed with
    /// no file changed since and no check failing since. Empty: not settled.
    passed: HashSet<String>,
    /// Files this agent wrote or edited.
    own: HashSet<PathBuf>,
    /// This turn's reminder went out.
    reminded: bool,
}

impl Settled {
    pub(crate) fn new_turn(&mut self) {
        self.reminded = false;
    }

    /// Follow one step's calls (as they ran: `(id, tool, args)`) and their
    /// results, in call order; the reminder goes on the first result that
    /// re-verifies settled work (an own file read back, a passed check run
    /// again), once a turn. Returns the index of the result it went on.
    pub(crate) fn observe(&mut self, cwd: &Path, calls: &[(String, String, Json)], results: &mut [ToolResultMessage]) -> Option<usize> {
        // Settled before this step: a check in the same step as the edit
        // it verifies is the check, not a re-verification.
        let settled = !self.passed.is_empty();
        let mut nudge = None;
        for (at, ((_, name, args), result)) in calls.iter().zip(results.iter()).enumerate() {
            let command = args.get("command").and_then(Json::as_str).unwrap_or_default();
            let check = match name.as_str() {
                "bash" => bash::check_outcome(command, &text(result), result.is_error).map(|passed| (command.trim().to_owned(), passed)),
                "build" => Some((format!("build {args}"), !result.is_error)),
                _ => None,
            };
            let rechecks = match (name.as_str(), check) {
                (_, Some((check, true))) => !self.passed.insert(check),
                (_, Some((_, false))) => {
                    self.passed.clear();
                    false
                }
                ("write" | "edit", None) => {
                    if !result.is_error {
                        self.own.extend(paths(args).into_iter().map(|path| key(cwd, &path)));
                        self.passed.clear();
                    }
                    false
                }
                // Reading only own files back (one, or several in `paths`).
                ("read", None) => {
                    !self.passed.is_empty() && {
                        let paths = paths_of(args);
                        !paths.is_empty() && paths.iter().all(|path| self.own.contains(&key(cwd, path)))
                    }
                }
                // Any other command may have changed files (a formatter, a
                // script); one that only waits or looks changed nothing, and
                // one that sleeps polls.
                ("bash", None) => match waiting::idle_seconds(command) {
                    Some(slept) => slept > 0.0 && !self.passed.is_empty(),
                    None => {
                        self.passed.clear();
                        false
                    }
                },
                ("service", None) => matches!(service::op_of(args), "logs" | "list" | "wait") && !self.passed.is_empty(),
                _ => false,
            };
            if rechecks && settled && nudge.is_none() {
                nudge = Some(at);
            }
        }
        let at = nudge.filter(|_| !self.reminded)?;
        self.reminded = true;
        results[at].content.push(Content::Text { text: format!("\n\n{REMINDER}"), text_signature: None });
        Some(at)
    }
}

/// The files a `write` or `edit` call names.
fn paths(args: &Json) -> Vec<String> {
    let mut paths: Vec<String> = args.get("path").and_then(Json::as_str).map(str::to_owned).into_iter().collect();
    if let Some(files) = args.get("files").and_then(Json::as_array) {
        paths.extend(files.iter().filter_map(|file| file.get("path").and_then(Json::as_str).map(str::to_owned)));
    }
    paths
}

fn key(cwd: &Path, path: &str) -> PathBuf {
    util::canonical_key(&util::resolve_path(cwd, path))
}

fn text(result: &ToolResultMessage) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            Content::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn result(name: &str, text: &str, is_error: bool) -> ToolResultMessage {
        ToolResultMessage {
            tool_call_id: format!("{name}-id"),
            tool_name: name.into(),
            content: vec![Content::Text { text: text.into(), text_signature: None }],
            is_error,
            timestamp: 0,
        }
    }

    fn reminded(results: &[ToolResultMessage]) -> Vec<bool> {
        results.iter().map(|result| text(result).contains(REMINDER)).collect()
    }

    fn call(name: &str, args: Json) -> (String, String, Json) {
        (format!("{name}-id"), name.into(), args)
    }

    #[test]
    fn rereading_own_files_after_green_gets_one_reminder_a_turn() {
        let cwd = Path::new("C:/work/p");
        let mut settled = Settled::default();
        // Write, then test in the same step: that run is the check itself.
        let calls =
            [call("write", json!({ "path": "src/a.py", "content": "x" })), call("bash", json!({ "command": "python -m pytest -q" }))];
        let mut results = [result("write", "Wrote src/a.py", false), result("bash", "3 passed in 0.1s", false)];
        settled.observe(cwd, &calls, &mut results);
        assert_eq!(reminded(&results), [false, false]);
        // Next step: reading another file beside its own, then only its own
        // (a `paths` read too).
        let calls = [
            call("read", json!({ "paths": [{ "path": "README.md" }, { "path": "src/a.py" }] })),
            call("read", json!({ "paths": [{ "path": "src/a.py", "offset": 1 }] })),
        ];
        let mut results = [result("read", "readme", false), result("read", "x", false)];
        settled.observe(cwd, &calls, &mut results);
        assert_eq!(reminded(&results), [false, true]);
        // Once a turn.
        let calls = [call("bash", json!({ "command": "python -m pytest -q" }))];
        let mut results = [result("bash", "3 passed in 0.1s", false)];
        settled.observe(cwd, &calls, &mut results);
        assert_eq!(reminded(&results), [false]);
        // A new turn: another check is new work; the same one again re-verifies.
        settled.new_turn();
        let other = [call("bash", json!({ "command": "cargo test --test api" }))];
        let mut passing = [result("bash", "test result: ok. 4 passed; 0 failed", false)];
        settled.observe(cwd, &other, &mut passing);
        assert_eq!(reminded(&passing), [false]);
        settled.observe(cwd, &calls, &mut results);
        assert_eq!(reminded(&results), [true]);
    }

    #[test]
    fn no_reminder_after_a_failure_an_edit_or_another_command() {
        let cwd = Path::new("C:/work/p");
        let read = [call("read", json!({ "path": "src/a.py" }))];
        for (calls, results) in [
            (vec![call("bash", json!({ "command": "pytest" }))], vec![result("bash", "1 failed, 2 passed", true)]),
            (vec![call("bash", json!({ "command": "pytest | tail" }))], vec![result("bash", "[check: `pytest` exited 1 (failed)]", false)]),
            (vec![call("edit", json!({ "path": "src/a.py" }))], vec![result("edit", "ok", false)]),
            (vec![call("bash", json!({ "command": "black src" }))], vec![result("bash", "reformatted", false)]),
        ] {
            let mut settled = Settled::default();
            let mut green = [result("write", "ok", false), result("bash", "3 passed", false)];
            settled.observe(cwd, &[call("write", json!({ "path": "src/a.py" })), call("bash", json!({ "command": "pytest" }))], &mut green);
            let mut results = results;
            settled.observe(cwd, &calls, &mut results);
            let mut reread = [result("read", "x", false)];
            settled.observe(cwd, &read, &mut reread);
            assert_eq!(reminded(&reread), [false], "{calls:?}");
        }
    }

    #[test]
    fn waiting_keeps_checks_settled_and_polling_gets_the_reminder() {
        let cwd = Path::new("C:/work/p");
        let green = |settled: &mut Settled| {
            let mut results = [result("write", "ok", false), result("bash", "3 passed", false)];
            settled.observe(
                cwd,
                &[call("write", json!({ "path": "src/a.py" })), call("bash", json!({ "command": "pytest" }))],
                &mut results,
            );
        };
        let reread = |settled: &mut Settled| {
            let mut results = [result("read", "x", false)];
            settled.observe(cwd, &[call("read", json!({ "path": "src/a.py" }))], &mut results);
            reminded(&results)[0]
        };
        // Looking changes nothing and isn't polling: no reminder, still settled.
        let mut settled = Settled::default();
        green(&mut settled);
        let mut results = [result("bash", "M src/a.py", false), result("service", "web: running", false)];
        settled.observe(
            cwd,
            &[call("bash", json!({ "command": "git status" })), call("service", json!({ "op": "start", "command": "x" }))],
            &mut results,
        );
        assert_eq!(reminded(&results), [false, false]);
        assert!(reread(&mut settled));
        // A sleep, a service's logs, a wait on it: polling, reminded once a turn.
        for poll in [
            call("bash", json!({ "command": "sleep 120; echo waited" })),
            call("service", json!({ "op": "logs", "name": "baseline" })),
            call("service", json!({ "name": "baseline" })),
            call("service", json!({ "op": "wait", "name": "baseline" })),
        ] {
            let mut settled = Settled::default();
            green(&mut settled);
            let calls = [poll.clone(), poll];
            let mut results = [result(&calls[0].1, "waited", false), result(&calls[0].1, "waited", false)];
            settled.observe(cwd, &calls, &mut results);
            assert_eq!(reminded(&results), [true, false], "{calls:?}");
            assert!(!reread(&mut settled), "{calls:?}");
        }
        // Polling before any check passed gets nothing.
        let mut settled = Settled::default();
        let mut results = [result("bash", "waited", false)];
        settled.observe(cwd, &[call("bash", json!({ "command": "sleep 60" }))], &mut results);
        assert_eq!(reminded(&results), [false]);
    }

    /// A test run that went quiet and was handed over as a service is
    /// still running: it passed nothing, so waiting on it is no polling of
    /// settled work, and running it is not a re-verification.
    #[test]
    fn a_check_still_running_as_a_service_has_passed_nothing() {
        let cwd = Path::new("C:/work/p");
        let pytest = call("bash", json!({ "command": "pytest -q" }));
        let still = "[Still running after 2.5s, as service `pytest`: it looks stalled]\ntest case_40 ... ok\n40 passed in 0.50s\n\n\
                     It looks stalled: no output for 2.5s.\nIt keeps running as service `pytest`: `service wait` to keep waiting for it";
        let wait = [call("service", json!({ "op": "wait", "name": "pytest" }))];
        // Edited, then the check hangs: nothing is settled.
        let mut settled = Settled::default();
        let mut results = [result("write", "ok", false), result("bash", still, false)];
        settled.observe(cwd, &[call("write", json!({ "path": "src/a.py" })), pytest.clone()], &mut results);
        let mut waited = [result("service", "`pytest` is still running after 2m0s.", false)];
        settled.observe(cwd, &wait, &mut waited);
        assert_eq!(reminded(&waited), [false]);
        // Settled, then the same check run again hangs: that is no repeat
        // of the pass, and it may yet change files.
        let mut settled = Settled::default();
        let mut results = [result("write", "ok", false), result("bash", "40 passed in 0.50s", false)];
        settled.observe(cwd, &[call("write", json!({ "path": "src/a.py" })), pytest.clone()], &mut results);
        let mut results = [result("bash", still, false)];
        settled.observe(cwd, &[pytest], &mut results);
        assert_eq!(reminded(&results), [false]);
        let mut waited = [result("service", "`pytest` is still running after 2m0s.", false)];
        settled.observe(cwd, &wait, &mut waited);
        assert_eq!(reminded(&waited), [false]);
    }
}
