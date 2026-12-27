//! A step that can't get on by itself (sheet "When a run can't continue"):
//! an MCP tool that stopped responding waits for you (restart its server,
//! or go on without it), and an agent that looks stuck (the same failure
//! again and again while it keeps changing the same file) asks for a hint
//! before more is spent. Both pause like [`super::pausing`]: the
//! approval's id contains `pause-`, its detail is the card's title, what
//! failed and the card's facts.

use std::{collections::HashMap, sync::LazyLock};

use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, NoticeLevel, parse_ask_reply};
use dove_llm::{Content, Json, ToolResultMessage};
use regex::Regex;

use super::{
    Agent, UserInput,
    pausing::{facts, now_ms},
    text_of,
};
use crate::tools::{edit, write};

/// Changes to one file before an agent failing the same way looks stuck.
const EDITS: u32 = 6;
/// Times the same failure comes back before it looks stuck.
const FAILS: u32 = 3;
/// "3 more tries".
const MORE: u32 = 3;

/// `server`, `tool` and how long it waited, of an MCP call that timed out
/// ("MCP tool `decompile` on `ida-pro`: timed out after 120 s; …").
pub(super) fn timed_out(text: &str) -> Option<(String, String, String)> {
    let rest = text.strip_prefix("MCP tool `")?;
    let (tool, rest) = rest.split_once("` on `")?;
    let (server, rest) = rest.split_once("`: timed out after ")?;
    let after = rest.split(';').next()?.trim();
    Some((server.to_owned(), tool.to_owned(), after.to_owned()))
}

/// The lines that say what failed ("test checksum_matches_c ... FAILED",
/// Jest's "FAIL src/x.test.ts" then "● sums › adds").
fn failure_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|line| {
        line.contains("FAILED")
            || line.contains("panicked at")
            || line.starts_with("error[")
            || line.starts_with("error:")
            || line.starts_with("FAIL ")
            || line.starts_with('\u{25cf}')
            || line.contains("AssertionError")
            || line.starts_with("Error:")
    })
}

/// The line that says what failed ("test checksum_matches_c ... FAILED").
pub(super) fn failure_line(text: &str) -> Option<String> {
    failure_lines(text).next().map(|line| line.chars().take(100).collect())
}

/// Line/column coordinates (`app.py:12`, `tests/api.rs:88:5`), Python/prose
/// `line N` references, and per-call `artifact://...` URIs that shift or
/// regenerate when the agent edits a file and reruns the same failing check.
static ARTIFACT_URI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"artifact://[^\s\]\)\"';,]+"#).expect("artifact uri pattern"));
static LINE_COL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r":\d+(?::\d+)?").expect("line:col pattern"));
static LINE_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bline\s+\d+\b").expect("line N pattern"));

/// What tells one failure from another: every line saying what failed, so
/// two failures under the same `FAIL src/x.test.ts` differ, with shifting
/// line/column numbers and per-call artifact URIs normalized away.
fn failure_key(text: &str) -> String {
    let joined = failure_lines(text).take(20).collect::<Vec<_>>().join("\n");
    let joined = ARTIFACT_URI.replace_all(&joined, "artifact://#");
    let joined = LINE_COL.replace_all(&joined, ":#");
    LINE_WORD.replace_all(&joined, "line #").into_owned()
}

/// The check a result came from: its call's tool and command.
fn check_of(calls: &[(String, String, Json)], result: &ToolResultMessage) -> Option<String> {
    let (_, name, args) = calls.iter().find(|(id, ..)| *id == result.tool_call_id)?;
    let command = args.get("command").and_then(Json::as_str).map_or_else(|| args.to_string(), str::to_owned);
    Some(format!("{name} {command}"))
}

/// What an agent tried since a failure first came back.
#[derive(Debug, Default)]
pub(super) struct Stuck {
    /// The failure's [`failure_key`], and its first line as the card shows it.
    failure: Option<String>,
    line: String,
    /// The check that failed: it passing ends the count.
    check: Option<String>,
    seen: u32,
    edits: HashMap<String, u32>,
    /// "3 more tries": the failure may come back this often before asking again.
    until: u32,
}

impl Stuck {
    /// One step's calls and results: the file changed most, how often, and
    /// the failure, once the agent looks stuck.
    pub(super) fn observe(&mut self, calls: &[(String, String, Json)], results: &[ToolResultMessage]) -> Option<(String, u32, String)> {
        let checks = || results.iter().filter(|result| result.tool_name != write::NAME && result.tool_name != edit::NAME);
        // The check that failed now passes: what it tried worked.
        if self.check.is_some()
            && checks()
                .any(|result| !result.is_error && !text_of(&result.content).contains("FAILED") && check_of(calls, result) == self.check)
        {
            *self = Self::default();
        }
        let failed = checks().find_map(|result| {
            let text = text_of(&result.content);
            let failed = result.is_error || text.contains("FAILED");
            failed.then(|| failure_line(&text).map(|line| (failure_key(&text), line, check_of(calls, result)))).flatten()
        });
        let failed = failed.map(|(key, line, check)| {
            if self.failure.as_ref() != Some(&key) {
                *self = Self { failure: Some(key), line: line.clone(), ..Self::default() };
            } else {
                self.line = line.clone();
            }
            if check.is_some() {
                self.check = check;
            }
            line
        });
        for (_, name, args) in calls {
            let paths: Vec<String> = match name.as_str() {
                write::NAME => write::paths(args).into_iter().map(|path| path.trim().to_owned()).collect(),
                edit::NAME => edit::touched_paths(args),
                _ => continue,
            };
            for path in paths {
                *self.edits.entry(path).or_default() += 1;
            }
        }
        let line = failed?;
        self.seen += 1;
        let (file, edits) = self.edits.iter().max_by_key(|(_, edits)| **edits).map(|(file, edits)| (file.clone(), *edits))?;
        (self.seen >= FAILS.max(self.until) && edits >= EDITS).then_some((file, edits, line))
    }

    /// Ask again after `MORE` more failures.
    pub(super) fn more(&mut self) {
        self.until = self.seen + MORE;
    }

    /// The file changed most and the failure, while the same failure came
    /// back with that file changed in between: what "Looks stuck" says in
    /// place of the same-failure guard's pause.
    pub(super) fn standing(&self) -> Option<(String, u32, String)> {
        let line = self.failure.as_ref().filter(|_| self.seen >= 2).map(|_| self.line.clone())?;
        let (file, edits) = self.edits.iter().max_by_key(|(_, edits)| **edits).filter(|(_, edits)| **edits >= 2)?;
        Some((file.clone(), *edits, line))
    }

    /// You chose "3 more tries" and they aren't used up.
    pub(super) fn holding(&self) -> bool {
        self.seen < self.until
    }
}

impl Agent {
    /// After a step's tools ran: a tool that timed out waits for you, and
    /// so does an agent that looks stuck. What you chose rides on the
    /// step's results; true when you chose to stop.
    pub(super) fn stalls(&mut self, calls: &[(String, String, Json)], results: &mut [ToolResultMessage]) -> bool {
        if !self.can_pause() {
            return false;
        }
        let timed = results.iter().position(|result| result.is_error && timed_out(&text_of(&result.content)).is_some());
        if let Some(at) = timed
            && let Some((server, tool, after)) = timed_out(&text_of(&results[at].content))
        {
            match self.tool_pause(&server, &tool, &after) {
                Some(note) => results[at].content.push(Content::Text { text: note, text_signature: None }),
                None => return true,
            }
        }
        if let Some((file, edits, line)) = self.stuck.observe(calls, results) {
            return self.stuck_pause(&file, edits, &line);
        }
        false
    }

    /// "IDA isn't responding": restart its server or go on without it; the
    /// note for the model, `None` when stopped meanwhile.
    fn tool_pause(&mut self, server: &str, tool: &str, after: &str) -> Option<String> {
        let who = self.step_name();
        let id = self.pause_id("tool-");
        let whose = who.as_ref().map_or_else(|| "The task's tool".to_owned(), |who| format!("{who}'s tool"));
        let said = format!("{server} · {tool} timed out after {after}");
        let title = crate::mcp::server_title(server);
        let reason = format!("{title} isn't responding");
        let card = facts(&[
            ("kind", "tool".into()),
            ("who", who.unwrap_or_default()),
            ("server", server.into()),
            ("tool", tool.into()),
            ("since", now_ms().to_string()),
        ]);
        let option = |id: &str, label: String, kind| ApprovalOption { id: id.into(), label, kind };
        let approval = Approval {
            id,
            title: format!("{whose}, the {title} server, stopped answering"),
            detail: Some(format!("{reason}\n{said}\n{card}")),
            tool: None,
            options: vec![
                option("restart", format!("Restart {title} server"), ApprovalKind::AllowOnce),
                option("skip", "Skip the tool".into(), ApprovalKind::Choice),
            ],
            request: None,
            expires_at: None,
        };
        if let (Some(run), Some(node)) = (&self.flow_run, &self.node) {
            run.paused(node, &reason, &said);
        }
        self.notice(NoticeLevel::Warning, format!("Paused: {reason}. Its work so far is kept."));
        let reply = self.hold(approval)?;
        let (picked, _) = parse_ask_reply(&reply);
        let (how, note) = if picked.first().copied() == Some("restart") {
            if let Some(hub) = &self.shared.mcp {
                hub.reconnect(server);
            }
            (
                format!("You restarted {title}"),
                format!(
                    "<system-reminder>The user restarted the `{server}` MCP server after `{tool}` timed out: call it again.</system-reminder>"
                ),
            )
        } else {
            (
                format!("You skipped {title}"),
                format!(
                    "<system-reminder>The user chose to go on without the `{server}` MCP server: don't call its tools again in this task. Do what you can without it, and say so if you can't.</system-reminder>"
                ),
            )
        };
        if let (Some(run), Some(node)) = (&self.flow_run, &self.node) {
            run.resumed(node, &how);
        }
        Some(note)
    }

    /// "Looks stuck": a hint, a few more tries, or stop; true to stop.
    pub(super) fn stuck_pause(&mut self, file: &str, edits: u32, line: &str) -> bool {
        let who = self.step_name();
        let id = self.pause_id("stuck-");
        let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
        let what = if line.to_lowercase().contains("test") { "test" } else { "check" };
        let whose = who.clone().unwrap_or_else(|| "The agent".to_owned());
        let card =
            facts(&[("kind", "stuck".into()), ("who", who.unwrap_or_default()), ("file", name.to_owned()), ("edits", edits.to_string())]);
        let option = |id: &str, label: String, kind| ApprovalOption { id: id.into(), label, kind };
        let approval = Approval {
            id,
            title: format!("{whose} changed {name} {edits} times and the same {what} still fails."),
            detail: Some(format!("looks stuck\n{line}\n{card}")),
            tool: None,
            options: vec![
                option("hint", "Send hint".into(), ApprovalKind::Typed),
                option("more", format!("{MORE} more tries"), ApprovalKind::Choice),
                option("stop", "Stop".into(), ApprovalKind::RejectOnce),
            ],
            request: None,
            expires_at: None,
        };
        let Some(reply) = self.hold(approval) else { return true };
        let (picked, typed) = parse_ask_reply(&reply);
        match (picked.first().copied(), typed) {
            (Some("hint"), Some(hint)) if !hint.trim().is_empty() => {
                // It gets a few tries with the hint before it asks again.
                self.stuck.more();
                self.steering.push_back(UserInput { text: hint.trim().to_owned(), attachments: Vec::new() });
                false
            }
            (Some("more"), _) => {
                self.stuck.more();
                false
            }
            _ => {
                self.notice(NoticeLevel::Info, "Stopped: it looked stuck. Its work so far is kept.".into());
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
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

    #[test]
    fn a_timed_out_mcp_call_reads_as_its_server_and_tool() {
        let text = "MCP tool `decompile` on `ida-pro`: timed out after 120 s; the server was told to cancel it";
        assert_eq!(timed_out(text), Some(("ida-pro".into(), "decompile".into(), "120 s".into())));
        assert_eq!(timed_out("MCP tool `decompile` on `ida-pro`: aborted"), None);
    }

    #[test]
    fn the_same_failure_while_changing_one_file_looks_stuck_and_more_tries_wait() {
        let mut stuck = Stuck::default();
        let edit = vec![("e".to_owned(), edit::NAME.to_owned(), serde_json::json!({ "path": "src/checksum.rs", "edits": [] }))];
        let failing = [result("bash", "running 3 tests\ntest checksum_matches_c ... FAILED\n", true)];
        let mut fired = None;
        // The first failure starts the count; six changes follow it.
        for round in 0..7 {
            stuck.observe(&edit, &[]);
            fired = stuck.observe(&[], &failing);
            // From the second failure with a change between, it stands in for the same-failure guard.
            assert_eq!(stuck.standing().is_some(), round >= 2, "round {round}");
        }
        let (file, edits, line) = fired.expect("stuck after 6 changes and the same failure");
        assert_eq!((file.as_str(), edits, line.as_str()), ("src/checksum.rs", 6, "test checksum_matches_c ... FAILED"));
        stuck.more();
        assert!(stuck.holding(), "the guard's pause waits out the 3 more tries too");
        stuck.observe(&edit, &[]);
        assert_eq!(stuck.observe(&[], &failing), None, "3 more tries first");
        // Another failure starts over.
        assert_eq!(stuck.observe(&edit, &[result("bash", "error: expected `;`", true)]), None);
    }

    #[test]
    fn a_passing_check_or_a_different_failure_under_the_same_header_starts_over() {
        let mut stuck = Stuck::default();
        let edit = vec![("e".to_owned(), edit::NAME.to_owned(), serde_json::json!({ "path": "src/x.ts", "edits": [] }))];
        let run = vec![("t".to_owned(), "bash".to_owned(), serde_json::json!({ "command": "npx jest" }))];
        let jest = |test: &str| {
            [ToolResultMessage {
                tool_call_id: "t".into(),
                ..result("bash", &format!("FAIL src/x.test.ts\n  \u{25cf} sums \u{203a} {test}\n"), true)
            }]
        };
        for _ in 0..3 {
            stuck.observe(&edit, &[]);
            stuck.observe(&run, &jest("adds"));
        }
        assert!(stuck.standing().is_some());
        // It passes: the count starts over.
        stuck.observe(&run, &[ToolResultMessage { tool_call_id: "t".into(), ..result("bash", "Tests: 3 passed", false) }]);
        assert!(stuck.standing().is_none());
        // Another test failing under the same file's header is another failure.
        for _ in 0..3 {
            stuck.observe(&edit, &[]);
            stuck.observe(&run, &jest("adds"));
        }
        assert!(stuck.standing().is_some());
        stuck.observe(&edit, &[]);
        stuck.observe(&run, &jest("subtracts"));
        assert!(stuck.standing().is_none(), "a new failure counts from one");
    }

    #[test]
    fn shifted_line_numbers_and_artifact_uris_still_count_as_the_same_failure() {
        // Direct failure_key checks: file:line, file:line:col, Python `line N`, artifact://...
        assert_eq!(failure_key("FAILED app.py:12 - AssertionError: wrong"), failure_key("FAILED app.py:15 - AssertionError: wrong"));
        assert_eq!(failure_key("thread 't' panicked at tests/api.rs:88:5:\n"), failure_key("thread 't' panicked at tests/api.rs:94:12:\n"));
        assert_eq!(
            failure_key("Error: File \"app.py\", line 12, in compute\nAssertionError: bad"),
            failure_key("Error: File \"app.py\", line 15, in compute\nAssertionError: bad")
        );
        assert_eq!(
            failure_key("error: check failed (artifact://bash-call_a1b2c3)"),
            failure_key("error: check failed (artifact://bash-call_f9e8d7)")
        );
        assert_ne!(failure_key("FAILED app.py:12 - AssertionError: wrong"), failure_key("FAILED app.py:12 - AssertionError: other"));

        // End-to-end Stuck detection across edits that shift line numbers each round.
        let mut stuck = Stuck::default();
        let edit = vec![("e".to_owned(), edit::NAME.to_owned(), serde_json::json!({ "path": "app.py", "edits": [] }))];
        let mut fired = None;
        for round in 0..7u32 {
            stuck.observe(&edit, &[]);
            let line = 12 + round * 3;
            let text = format!(
                "FAILED app.py:{line} - AssertionError: expected 4, got 3 (line {line})\n\
                 error: details in artifact://bash-call_{round:x}ab\n"
            );
            fired = stuck.observe(&[], &[result("bash", &text, true)]);
            assert_eq!(stuck.standing().is_some(), round >= 2, "round {round}");
        }
        let (file, edits, shown_line) = fired.expect("stuck despite shifted line numbers");
        assert_eq!(file, "app.py");
        assert_eq!(edits, 6);
        assert!(shown_line.contains("app.py:30"), "display line stays readable: {shown_line}");
    }
}
