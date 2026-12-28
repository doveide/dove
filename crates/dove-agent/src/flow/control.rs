//! Flow control (flow-design.md §3.4): Branch, Loop until and Ask me first.
//! Parallel and Wait for all are token rules and live in the run itself.
//! Owned by the interpreter slice.

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, Command, NodeState, parse_ask_reply};
use dove_flow::{
    AskAnswers, Condition, NoAnswer, NodeKind,
    runs::{self, Ev, Mark, Shown},
};
use dove_llm::{AbortSignal, Json};

use super::{FlowRun, NodePath, Payload, report, run::tail};
use crate::agent_loop::Inbox;

/// How often a wait for the user looks at its abort signal.
const POLL: Duration = Duration::from_millis(100);
/// Maximum cumulative executions of any single `LoopUntil` node across outer
/// loop re-entries (guards against exponential blowup in nested loops).
pub(super) const MAX_LOOP_TOTAL_ROUNDS: u32 = 32;
/// Ask me first shows this much of its context.
const CONTEXT_CHARS: usize = 1500;
const APPROVE: &str = "approve";
const DECLINE: &str = "decline";
/// Change…: `change` or `change:<node>`, the note typed with it.
const CHANGE: &str = "change";
/// A choice: `choice:<index>`.
const CHOICE: &str = "choice:";
const TYPED: &str = "typed";

fn fail_judge(run: &FlowRun, path: &NodePath, error: &str) {
    run.set_node(path, NodeState::Failed(error.into()), None);
    run.record(Ev::Node { node: path.to_string(), mark: Mark::Failed, detail: Some(error.to_owned()) });
    run.fail(format!("{}: {error}", run.title(path)));
}

/// Branch: `yes` or `no` by `condition` on its `value` (else the token).
pub(super) fn branch(
    run: &FlowRun,
    path: &NodePath,
    condition: &Condition,
    token: &Payload,
    abort: &AbortSignal,
) -> Vec<(String, Payload)> {
    run.set_node(path, NodeState::Running, None);
    let value = value_of(run, path, token);
    let (yes, reason) = match verdict(run, condition, &value, abort) {
        Ok(result) => result,
        Err(error) => {
            fail_judge(run, path, &error);
            return Vec::new();
        }
    };
    run.set_node(path, NodeState::Done, Some(if yes { "yes".into() } else { "no".into() }));
    let out = if yes { "yes" } else { "no" };
    // The record keeps why (a replay's "Enough? said no · the table isn't explained").
    if let Some(reason) = reason.as_deref().filter(|reason| !reason.is_empty()) {
        run.record(Ev::Node { node: path.to_string(), mark: Mark::Done, detail: Some(format!("{out}: {reason}")) });
    }
    let mut fires = Vec::new();
    if let Some(reason) = reason {
        fires.push(("reason".to_owned(), Payload { from: Some(path.clone()), ..Payload::text(reason) }));
    }
    fires.push((out.to_owned(), Payload { from: Some(path.clone()), ..value }));
    fires
}

/// Loop until: `start` begins round 1 (`body`); each `again` checks the
/// condition: `done`, another round, or `gaveUp` after `max_rounds` (or
/// once cumulative executions across nested outer loops hit the cap).
pub(super) fn loop_until(
    run: &FlowRun,
    path: &NodePath,
    port: &str,
    condition: &Condition,
    max_rounds: u8,
    token: &Payload,
    abort: &AbortSignal,
) -> Vec<(String, Payload)> {
    let max = max_rounds.max(1);
    let max_total = MAX_LOOP_TOTAL_ROUNDS.max(u32::from(max));
    let out = |port: &str, payload: Payload| vec![(port.to_owned(), Payload { from: Some(path.clone()), ..payload })];
    if port != "again" {
        let total = run.bump_loop_total(path);
        if total > max_total {
            run.set_node(path, NodeState::Done, Some(format!("gave up after {max_total} total rounds across nested loops")));
            return out("gaveUp", token.clone());
        }
        run.reset_loop_round(path);
        run.round(path, Some(1));
        run.set_node(path, NodeState::Running, Some(format!("round 1 of {max}")));
        return out("body", token.clone());
    }
    let value = value_of(run, path, token);
    let passed = match holds(run, condition, &value, abort) {
        Ok(passed) => passed,
        Err(error) => {
            fail_judge(run, path, &error);
            return Vec::new();
        }
    };
    if passed {
        let round = run.round(path, None);
        run.set_node(path, NodeState::Done, Some(format!("done in round {round} of {max}")));
        return out("done", value);
    }
    let round = run.round(path, None);
    if round >= max {
        run.set_node(path, NodeState::Done, Some(format!("gave up after {max} rounds")));
        return out("gaveUp", value);
    }
    let total = run.bump_loop_total(path);
    if total > max_total {
        run.set_node(path, NodeState::Done, Some(format!("gave up after {max_total} total rounds across nested loops")));
        return out("gaveUp", value);
    }
    run.reset_loop_round(path);
    run.round(path, Some(round + 1));
    run.set_node(path, NodeState::Running, Some(format!("round {} of {max}", round + 1)));
    out("body", token.clone())
}

/// An Ask me node (sheet "A flow asks you"): the question on the session's
/// desk with what it shows, and the run waits. Approve (or a choice, or a
/// typed answer) goes on through `approved`; Change… sends one step back
/// with your note, which runs it again and so reaches this node again; Stop
/// goes through `declined` when it is wired, else stops the run (what was
/// done is kept). Past `wait_mins` it either goes on as approved or stops
/// cleanly ("no answer in 1 hour"). Without anyone to ask, it stops.
pub(super) fn ask_me_first(
    run: &FlowRun,
    path: &NodePath,
    kind: &NodeKind,
    token: &Payload,
    abort: &AbortSignal,
) -> Vec<(String, Payload)> {
    let NodeKind::AskMeFirst { question, show, answers, choices, wait_mins, if_no_answer, .. } = kind else { return Vec::new() };
    let mut inputs = run.inputs_of(path);
    if !show.is_empty() {
        inputs.retain(|(port, _)| show.contains(port));
    }
    let context =
        run.latest(path, "context").or_else(|| inputs.first().map(|(_, payload)| payload.clone())).unwrap_or_else(|| token.clone());
    let detail = context.text.trim();
    let detail = if detail.chars().count() > CONTEXT_CHARS {
        format!("{}…", detail.chars().take(CONTEXT_CHARS).collect::<String>())
    } else {
        detail.to_owned()
    };
    let title = if question.trim().is_empty() { "Go on with the flow?".to_owned() } else { question.trim().to_owned() };
    let option = |id: String, label: &str, kind| ApprovalOption { id: id.into(), label: label.to_owned(), kind };
    let mut options = match answers {
        AskAnswers::ApproveChange => {
            vec![option(APPROVE.into(), "Approve", ApprovalKind::AllowOnce), option(CHANGE.into(), "Change…", ApprovalKind::Typed)]
        }
        AskAnswers::Choices => choices
            .iter()
            .enumerate()
            .map(|(ix, choice)| option(format!("{CHOICE}{ix}"), choice, ApprovalKind::Choice))
            .chain([option(CHANGE.into(), "Neither…", ApprovalKind::Typed)])
            .collect(),
        AskAnswers::Typed => vec![option(TYPED.into(), "Answer", ApprovalKind::Typed)],
    };
    options.push(option(DECLINE.into(), "Stop", ApprovalKind::RejectOnce));
    let id: std::sync::Arc<str> = format!("flow-ask-{}-{}", run.id, uuid::Uuid::now_v7()).into();
    let back_to = run.reached_agents();
    run.record(Ev::AskedYou {
        node: path.to_string(),
        question: title.clone(),
        approval: id.to_string(),
        shows: inputs
            .iter()
            .map(|(port, payload)| Shown {
                port: port.clone(),
                from: payload.from.as_ref().map(ToString::to_string),
                text: runs::clip(&payload.text, runs::TEXT_MAX).to_owned(),
            })
            .collect(),
        back_to: back_to.iter().map(ToString::to_string).collect(),
        next: run.hops(path, "approved").first().map(|hop| hop.to.to_string()),
        answers: *answers,
        choices: choices.clone(),
        wait_mins: *wait_mins,
    });
    let approval =
        Approval { id, title, detail: (!detail.is_empty()).then_some(detail), tool: None, options, request: None, expires_at: None };
    run.set_node(path, NodeState::NeedsYou, None);
    // The step that asks is done with its work while you answer (its copy
    // only ends after this continuation).
    if let Some(from) = &token.from {
        run.settle_step(from);
    }
    let wait = wait_mins.map(|mins| Duration::from_secs(u64::from(mins) * 60));
    let answer = ask_for(run, approval, abort, wait, *if_no_answer, path);
    let (picked, typed) = match answer.as_deref() {
        Some(reply) => {
            let (picked, typed) = parse_ask_reply(reply);
            (picked.first().map(|picked| (*picked).to_owned()).unwrap_or_default(), typed.map(str::to_owned))
        }
        None => (DECLINE.to_owned(), None),
    };
    let answered =
        |answer: &str, note: Option<String>| run.record(Ev::Answered { node: path.to_string(), answer: answer.to_owned(), note });
    let with = |text: String| Payload { from: Some(path.clone()), text, ok: Some(true), ..context.clone() };
    if picked == APPROVE {
        answered("approved", None);
        run.set_node(path, NodeState::Done, Some("approved".into()));
        return vec![("approved".to_owned(), with(context.text.clone()))];
    }
    if let Some(ix) = picked.strip_prefix(CHOICE).and_then(|ix| ix.parse::<usize>().ok())
        && let Some(choice) = choices.get(ix)
    {
        answered(choice, None);
        run.set_node(path, NodeState::Done, Some(choice.clone()));
        return vec![("approved".to_owned(), with(format!("{}\n\nYou chose: {choice}", context.text.trim_end())))];
    }
    if picked == TYPED {
        let typed = typed.unwrap_or_default();
        answered(&typed, None);
        run.set_node(path, NodeState::Done, Some(typed.clone()));
        return vec![("approved".to_owned(), with(typed))];
    }
    if let Some(target) = picked.strip_prefix(CHANGE) {
        // `change` alone, or `change:<node>`: the step that redoes its work.
        let target: NodePath = match target.strip_prefix(':') {
            Some(node) if !node.is_empty() => node.into(),
            _ => match context.from.clone().filter(|from| back_to.contains(from)).or_else(|| back_to.last().cloned()) {
                Some(node) => node,
                None => {
                    answered("stopped", None);
                    run.set_node(path, NodeState::Done, Some("stopped".into()));
                    run.stop();
                    return Vec::new();
                }
            },
        };
        let note = typed.unwrap_or_default();
        answered("changed", (!note.trim().is_empty()).then(|| note.trim().to_owned()));
        run.set_node(path, NodeState::Done, Some(format!("sent back to {}", run.title(&target))));
        let instruction = super::run::your_note(&note);
        run.again(target, Payload { from: Some(path.clone()), ..Payload::text(instruction) });
        return Vec::new();
    }
    answered("stopped", None);
    run.set_node(path, NodeState::Done, Some("stopped".into()));
    if !run.hops(path, "declined").is_empty() {
        return vec![("declined".to_owned(), Payload { from: Some(path.clone()), ok: Some(false), ..context })];
    }
    run.stop();
    Vec::new()
}

/// [`ask`], for an Ask me node that waits at most `wait`: then it goes on
/// as approved (`NoAnswer::Approve`), or withdraws the question and stops
/// cleanly (`NoAnswer::Stop`).
fn ask_for(
    run: &FlowRun,
    approval: Approval,
    abort: &AbortSignal,
    wait: Option<Duration>,
    no_answer: NoAnswer,
    path: &NodePath,
) -> Option<String> {
    let Some(wait) = wait else { return ask(run, approval, abort) };
    let desk = run.cx.desk.as_ref()?;
    let id = approval.id.clone();
    let (reply, answers) = mpsc::channel::<Inbox>();
    desk.request(approval, reply);
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = remaining.min(POLL);
        match answers.recv_timeout(timeout) {
            Ok(Inbox::Ui(Command::Respond { approval, option })) if approval == id => return Some(option.to_string()),
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if abort.is_aborted() || run.abort.is_aborted() {
                    desk.withdraw(&id);
                    return None;
                }
                if Instant::now() >= deadline {
                    desk.withdraw(&id);
                    if no_answer == NoAnswer::Approve {
                        return Some(APPROVE.to_owned());
                    }
                    let why = if wait.is_zero() {
                        "no answer (timed out)".to_owned()
                    } else {
                        format!("no answer in {}", runs::took(wait.as_millis() as u64, true).replace('m', " min"))
                    };
                    run.record(Ev::Paused { node: path.to_string(), reason: why, detail: String::new() });
                    return None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// Put `approval` on the session's desk and wait for the option the user
/// picked; `None` when there is no desk or the run stopped first.
pub(super) fn ask(run: &FlowRun, approval: Approval, abort: &AbortSignal) -> Option<String> {
    let desk = run.cx.desk.as_ref()?;
    let id = approval.id.clone();
    let (reply, answers) = mpsc::channel::<Inbox>();
    desk.request(approval, reply);
    loop {
        match answers.recv_timeout(POLL) {
            Ok(Inbox::Ui(Command::Respond { approval, option })) if approval == id => return Some(option.to_string()),
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if abort.is_aborted() || run.abort.is_aborted() {
                    desk.withdraw(&id);
                    return None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// What a Branch or Loop until checks: its `value` input, else the token.
/// A deterministic merge-conflict token always takes precedence over any stale
/// clean `value` wire so a conflict guard can never be bypassed.
fn value_of(run: &FlowRun, path: &NodePath, token: &Payload) -> Payload {
    if token.conflict {
        return token.clone();
    }
    run.latest(path, "value").unwrap_or_else(|| token.clone())
}

/// Whether `condition` holds for `value`; returns `Err` when an LLM judge fails.
pub(super) fn holds(run: &FlowRun, condition: &Condition, value: &Payload, abort: &AbortSignal) -> Result<bool, String> {
    verdict(run, condition, value, abort).map(|(yes, _)| yes)
}

/// Whether `condition` holds, and why when a model judged it; fails closed on judge errors.
fn verdict(run: &FlowRun, condition: &Condition, value: &Payload, abort: &AbortSignal) -> Result<(bool, Option<String>), String> {
    match condition {
        Condition::Passed => Ok((value.ok.unwrap_or(true), None)),
        Condition::Contains { text } => Ok((value.text.to_lowercase().contains(&text.to_lowercase()), None)),
        Condition::Field { path, equals } => Ok((field(value, path).is_some_and(|found| same(&found, equals)), None)),
        Condition::Judge { question, model } => {
            let (yes, reason) = judge(run, question, model, value, abort)?;
            Ok((yes, Some(reason)))
        }
    }
}

/// `path` (`verdict`, `review.verdict`, `items.0.name`) in the value's data,
/// else in its text read as JSON.
fn field(value: &Payload, path: &str) -> Option<Json> {
    let parsed;
    let data = match &value.data {
        Some(data) => data,
        None => {
            parsed = serde_json::from_str::<Json>(value.text.trim()).ok()?;
            &parsed
        }
    };
    let mut at = data;
    for key in path.split('.').filter(|key| !key.is_empty()) {
        at = match at {
            Json::Object(map) => map.get(key)?,
            Json::Array(items) => items.get(key.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(at.clone())
}

/// Equal, with strings compared without case or surrounding space.
fn same(found: &Json, wanted: &Json) -> bool {
    match (found, wanted) {
        (Json::String(a), Json::String(b)) => a.trim().eq_ignore_ascii_case(b.trim()),
        (Json::Number(a), Json::Number(b)) => a.as_f64() == b.as_f64(),
        (a, b) => a == b,
    }
}

/// The light model answers `question` about the value, yes or no; its cost
/// is the run's. A request that fails returns `Err` so the caller fails closed
/// rather than taking `yes` or `no`.
fn judge(run: &FlowRun, question: &str, model: &str, value: &Payload, abort: &AbortSignal) -> Result<(bool, String), String> {
    let system = "You check one thing in an automated flow. Read the question and the value, then answer yes or no as \
                  the first word, then one short sentence saying why (what is missing or wrong when no).";
    let user = format!("Question: {question}\n\nValue:\n{}", tail(value.text.trim(), 20_000));
    match report::light_as(run, model, system, &user, abort) {
        Ok(answer) => Ok(parse_verdict(&answer)),
        Err(error) => {
            log::warn!("flow judge failed: {error}");
            Err(format!("The check couldn't run: {error}"))
        }
    }
}

/// "Yes. It is." → (true, "It is."); an answer whose first word isn't yes is no.
fn parse_verdict(answer: &str) -> (bool, String) {
    let answer = answer.trim().trim_start_matches(['*', '"', '\'']);
    let word_end = answer.find(|c: char| !c.is_alphabetic()).unwrap_or(answer.len());
    let word = answer[..word_end].to_lowercase();
    let yes = word == "yes";
    let rest = if yes || word == "no" { &answer[word_end..] } else { answer };
    let reason = rest.trim_start_matches(['.', ',', ':', '!', '*', ' ', '-']).trim().to_owned();
    (yes, reason)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    #[test]
    fn a_verdict_is_its_first_word_and_the_rest_says_why() {
        assert_eq!(parse_verdict("Yes. Every input is handled."), (true, "Every input is handled.".to_owned()));
        assert_eq!(parse_verdict("**No** - the lookup table is missing"), (false, "the lookup table is missing".to_owned()));
        assert_eq!(parse_verdict("Nothing unsafe found"), (false, "Nothing unsafe found".to_owned()));
        assert_eq!(parse_verdict("yes"), (true, String::new()));
    }

    #[test]
    fn fields_and_equality() {
        let value = Payload { data: Some(json!({ "review": { "verdict": "Approve" }, "items": [{ "n": 2 }] })), ..Payload::default() };
        assert_eq!(field(&value, "review.verdict"), Some(json!("Approve")));
        assert_eq!(field(&value, "items.0.n"), Some(json!(2)));
        assert_eq!(field(&value, "missing"), None);
        assert!(same(&json!(" approve"), &json!("APPROVE")));
        assert!(same(&json!(2), &json!(2.0)));
        assert!(!same(&json!("2"), &json!(2)));
        let text = Payload::text("{\"verdict\": \"approve\"}");
        assert_eq!(field(&text, "verdict"), Some(json!("approve")));
        assert_eq!(field(&Payload::text("not json"), "verdict"), None);
    }
}
