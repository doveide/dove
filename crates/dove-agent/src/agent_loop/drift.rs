//! A cheap loop signal for drifting from the deliverable: the checks passed
//! after the agent's last change to the project, and since then it has only
//! looked around, run commands, written scratch files and polled, for
//! [`STEPS`] steps or more, some of them scratch work (a file written
//! outside the project, a poll of a service or a sleep). Then a reminder
//! rides on the step's results: the steps since that change, and to reply
//! if the goal is met or else make the change it has been investigating.
//! Again at twice [`STEPS`], never more than [`MAX_A_TURN`] times a turn,
//! never while a check fails (debugging is work) or in a turn's first
//! [`STEPS`] steps.
//!
//! Steps that drive the deliverable or other agents (a browser, a service
//! started or stopped, `task`) neither count nor end the streak: trying the
//! app out is not drift. A change made by a command (a formatter, `sed -i`)
//! isn't seen; only `write` and `edit` change the project here.

use std::path::Path;

use dove_llm::{Content, Json, ToolResultMessage};

use super::waiting;
use crate::tools::{bash, edit, scratch::Scratch, service, util, write};

/// Steps without a change to the project before the first reminder; the
/// second comes at twice as many. From the saved bench runs of 2026-11-16:
/// healthy runs went at most 9 such steps (with scratch work) between
/// changes once their checks passed, the perf run that timed out 20.
const STEPS: usize = 12;
/// Reminders a turn.
const MAX_A_TURN: usize = 2;

#[derive(Default)]
pub(crate) struct Drift {
    /// Steps since the last change to a project file, every kind; `None`
    /// before the first change.
    since: Option<usize>,
    /// How the checks run since that change went: `Some(true)` the last one
    /// passed, `Some(false)` one failed, `None` none ran.
    checks: Option<bool>,
    /// This turn's steps since that change that only looked, ran commands,
    /// wrote scratch files or polled.
    looking: usize,
    /// One of them was scratch work: a file written outside the project, a
    /// poll of a service, a sleep.
    scratch_work: bool,
    /// This turn's reminders.
    reminded: usize,
}

impl Drift {
    pub(crate) fn new_turn(&mut self) {
        self.looking = 0;
        self.scratch_work = false;
        self.reminded = 0;
    }

    /// Follow one step's calls (as they ran: `(id, tool, args)`) and their
    /// results, in call order; the reminder goes on the step's last result
    /// when it is due, unless `quiet` (another reminder is on this step: it
    /// comes with the next one). Returns whether it went out.
    pub(crate) fn observe(
        &mut self,
        cwd: &Path,
        scratch: &Scratch,
        calls: &[(String, String, Json)],
        results: &mut [ToolResultMessage],
        quiet: bool,
    ) -> bool {
        let (mut changed, mut counts, mut scratch_work) = (false, true, false);
        for ((_, name, args), result) in calls.iter().zip(results.iter()) {
            match name.as_str() {
                write::NAME | edit::NAME => {
                    let paths: Vec<String> = if name == write::NAME {
                        write::paths(args).into_iter().map(str::to_owned).collect()
                    } else {
                        edit::touched_paths(args)
                    };
                    if result.is_error || paths.is_empty() {
                        continue;
                    }
                    if paths.iter().any(|path| in_project(cwd, scratch, path)) {
                        changed = true;
                        self.checks = None;
                    } else {
                        scratch_work = true;
                    }
                },
                "bash" => {
                    let command = args.get("command").and_then(Json::as_str).unwrap_or_default();
                    match bash::check_outcome(command, &text(result), result.is_error) {
                        Some(passed) => self.checks = Some(passed),
                        None => scratch_work |= waiting::idle_seconds(command).is_some_and(|slept| slept > 0.0),
                    }
                },
                "build" => self.checks = Some(!result.is_error),
                "service" => match service::op_of(args) {
                    "logs" | "wait" | "list" => scratch_work = true,
                    _ => counts = false,
                },
                "read" | "search" | "files" | "plan" => {},
                _ => counts = false,
            }
        }
        if changed {
            self.since = Some(0);
            self.looking = 0;
            self.scratch_work = false;
            return false;
        }
        let Some(since) = self.since.as_mut() else { return false };
        *since += 1;
        if !counts {
            return false;
        }
        self.looking += 1;
        self.scratch_work |= scratch_work;
        let due = self.reminded < MAX_A_TURN && self.looking >= STEPS * (self.reminded + 1);
        if !due || quiet || !self.scratch_work || self.checks != Some(true) {
            return false;
        }
        let Some(last) = results.last_mut() else { return false };
        self.reminded += 1;
        last.content.push(Content::Text { text: reminder(*since), text_signature: None });
        true
    }
}

/// The reminder after `steps` steps without a change to the project.
fn reminder(steps: usize) -> String {
    format!(
        "\n\n<system-reminder reason=\"drift\">{steps} steps since your last change to the project, and its checks \
         passed after it. If the task's goal is met, reply now with what you measured; otherwise make the change you've \
         been investigating.</system-reminder>"
    )
}

/// Whether `path` (as a call wrote it) is in the project: under `cwd`, not
/// in the session's scratch folder.
fn in_project(cwd: &Path, scratch: &Scratch, path: &str) -> bool {
    let resolved = util::resolve_path_in(cwd, path, Some(scratch));
    let key = |path: &Path| {
        let text = util::slash(path).trim_end_matches('/').to_owned();
        if cfg!(windows) { text.to_ascii_lowercase() } else { text }
    };
    let (path, root) = (key(&resolved), key(cwd));
    !scratch.holds(&resolved) && path.strip_prefix(&root).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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
mod tests;
