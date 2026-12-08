//! Flow control (flow-design.md §3.4): Branch, Loop until and Ask me first.
//! Parallel and Wait for all are token rules and live in the run itself.
//! Owned by the interpreter slice.

use std::{sync::mpsc, time::Duration};

use dove_agent_model::{Approval, ApprovalKind, ApprovalOption, Command, NodeState};
use dove_flow::Condition;
use dove_llm::{AbortSignal, Json};

use super::{FlowRun, NodePath, Payload, report, run::tail};
use crate::agent_loop::Inbox;

/// How often a wait for the user looks at its abort signal.
const POLL: Duration = Duration::from_millis(100);
/// Ask me first shows this much of its context.
const CONTEXT_CHARS: usize = 1500;
const APPROVE: &str = "approve";
const DECLINE: &str = "decline";

/// Branch: `yes` or `no` by `condition` on its `value` (else the token).
pub(super) fn branch(run: &FlowRun, path: &NodePath, condition: &Condition, token: &Payload, abort: &AbortSignal) -> Vec<(String, Payload)> {
    run.set_node(path, NodeState::Running, None);
    let value = value_of(run, path, token);
    let yes = holds(run, condition, &value, abort);
    run.set_node(path, NodeState::Done, Some(if yes { "yes".into() } else { "no".into() }));
    let out = if yes { "yes" } else { "no" };
    vec![(out.to_owned(), Payload { from: Some(path.clone()), ..value })]
}

/// Loop until: `start` begins round 1 (`body`); each `again` checks the
/// condition: `done`, another round, or `gaveUp` after `max_rounds`.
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
    let out = |port: &str, payload: Payload| vec![(port.to_owned(), Payload { from: Some(path.clone()), ..payload })];
    if port != "again" {
        run.round(path, Some(1));
        run.set_node(path, NodeState::Running, Some(format!("round 1 of {max}")));
        return out("body", token.clone());
    }
    let value = value_of(run, path, token);
    if holds(run, condition, &value, abort) {
        let round = run.round(path, None);
        run.set_node(path, NodeState::Done, Some(format!("done in round {round} of {max}")));
        return out("done", value);
    }
    let round = run.round(path, None);
    if round >= max {
        run.set_node(path, NodeState::Done, Some(format!("gave up after {max} rounds")));
        return out("gaveUp", value);
    }
    run.round(path, Some(round + 1));
    run.set_node(path, NodeState::Running, Some(format!("round {} of {max}", round + 1)));
    out("body", token.clone())
}

/// Ask me first: an approval on the session's desk, `approved` or
/// `declined`. Without anyone to ask, it declines.
pub(super) fn ask_me_first(run: &FlowRun, path: &NodePath, question: &str, token: &Payload, abort: &AbortSignal) -> Vec<(String, Payload)> {
    let context = run.latest(path, "context").unwrap_or_else(|| token.clone());
    let detail = context.text.trim();
    let detail = if detail.chars().count() > CONTEXT_CHARS {
        format!("{}…", detail.chars().take(CONTEXT_CHARS).collect::<String>())
    } else {
        detail.to_owned()
    };
    let title = if question.trim().is_empty() { "Go on with the flow?".to_owned() } else { question.trim().to_owned() };
    let approval = Approval {
        id: format!("flow-ask-{}-{}", run.id, uuid::Uuid::now_v7()).into(),
        title,
        detail: (!detail.is_empty()).then_some(detail),
        tool: None,
        options: vec![
            ApprovalOption { id: APPROVE.into(), label: "Approve".into(), kind: ApprovalKind::AllowOnce },
            ApprovalOption { id: DECLINE.into(), label: "Decline".into(), kind: ApprovalKind::RejectOnce },
        ],
        expires_at: None,
    };
    run.set_node(path, NodeState::NeedsYou, None);
    let answer = ask(run, approval, abort);
    let approved = answer.as_deref() == Some(APPROVE);
    run.set_node(path, NodeState::Done, Some(if approved { "approved".into() } else { "declined".into() }));
    let port = if approved { "approved" } else { "declined" };
    vec![(port.to_owned(), Payload { from: Some(path.clone()), ok: Some(approved), ..context })]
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
            Ok(_) => {},
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if abort.is_aborted() || run.abort.is_aborted() {
                    desk.withdraw(&id);
                    return None;
                }
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

/// What a Branch or Loop until checks: its `value` input, else the token.
fn value_of(run: &FlowRun, path: &NodePath, token: &Payload) -> Payload {
    run.latest(path, "value").unwrap_or_else(|| token.clone())
}

/// Whether `condition` holds for `value`.
pub(super) fn holds(run: &FlowRun, condition: &Condition, value: &Payload, abort: &AbortSignal) -> bool {
    match condition {
        Condition::Passed => value.ok.unwrap_or(true),
        Condition::Contains { text } => value.text.to_lowercase().contains(&text.to_lowercase()),
        Condition::Field { path, equals } => field(value, path).is_some_and(|found| same(&found, equals)),
        Condition::Judge { question } => judge(run, question, value, abort),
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
        },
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
/// is the run's. A request that fails counts as no.
fn judge(run: &FlowRun, question: &str, value: &Payload, abort: &AbortSignal) -> bool {
    let system = "You check one thing in an automated flow. Read the question and the value, then answer with exactly one \
                  word: yes or no.";
    let user = format!("Question: {question}\n\nValue:\n{}", tail(value.text.trim(), 20_000));
    match report::light(run, system, &user, abort) {
        Ok(answer) => answer.trim().to_lowercase().trim_start_matches(['*', '"', '\'']).starts_with("yes"),
        Err(error) => {
            log::warn!("flow judge failed: {error}");
            false
        },
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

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
