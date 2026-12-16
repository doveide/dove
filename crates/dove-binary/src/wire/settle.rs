//! What to do with one reply: use it, ask again (the engine is preparing
//! an index or busy), raise the reply budget, or report a failure. The
//! views' fetch loops share this, so every tool handles `preparing`,
//! `busy` and in-band errors the same way.

use serde_json::Value;

use super::common::{Preparing, ReplyError, Status, reply_error, reply_message};
use super::text;
use crate::CallError;

/// How long to wait before repeating a call the engine is preparing for.
/// Calls carry `budget_ms`, so the engine itself waits before answering
/// `preparing`; this only keeps a quick answer from spinning.
pub const PREPARING_RETRY_MS: u64 = 250;

/// One reply, read.
#[derive(Debug, Clone, PartialEq)]
pub enum Settled {
    /// The reply holds an answer, possibly partial.
    Answer(Value),
    /// Repeat the same call after `after_ms`.
    Again { after_ms: u64, preparing: Option<Preparing> },
    /// The page did not fit `max_reply_bytes` (the refusal document, for
    /// [`ReplyError::BudgetTooSmall`]'s fields).
    TooLarge(Value),
    /// No answer: Zword's message.
    Failed(String),
}

/// Read a call's outcome.
pub fn settle(reply: Result<Value, CallError>) -> Settled {
    let reply = match reply {
        Ok(reply) => reply,
        // The engine sends a budget refusal as a tool error.
        Err(CallError::Failed(document)) if matches!(reply_error(&document), Some(ReplyError::BudgetTooSmall { .. })) => {
            return Settled::TooLarge(document);
        }
        Err(error) => return Settled::Failed(text::document(&error.message())),
    };
    match reply_error(&reply) {
        Some(ReplyError::BudgetTooSmall { .. }) => return Settled::TooLarge(reply),
        Some(ReplyError::Other(message)) => return Settled::Failed(message),
        None => {}
    }
    let status = Status::parse(&reply["status"]);
    match status {
        Status::Preparing => Settled::Again { after_ms: PREPARING_RETRY_MS, preparing: Some(Preparing::parse(&reply)) },
        Status::Busy => Settled::Again { after_ms: reply["retry_after_ms"].as_u64().unwrap_or(250).clamp(50, 5_000), preparing: None },
        status if status.has_answer() => Settled::Answer(reply),
        // A write's outcome (`annotate`, `apply_type`): its caller reads it.
        Status::Other(written) if matches!(written.as_str(), "applied" | "unchanged") => Settled::Answer(reply),
        status => Settled::Failed(reply_message(&reply, &format!("The engine answered {}.", status.label()))),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn answers_waits_and_failures_are_told_apart() {
        assert_eq!(settle(Ok(json!({"status": "partial"}))), Settled::Answer(json!({"status": "partial"})));
        assert!(matches!(
            settle(Ok(json!({"status": "preparing", "preparing": {"progress": 0.5}}))),
            Settled::Again { after_ms: PREPARING_RETRY_MS, preparing: Some(Preparing { progress: Some(0.5), .. }) }
        ));
        assert_eq!(settle(Ok(json!({"status": "busy", "retry_after_ms": 1}))), Settled::Again { after_ms: 50, preparing: None });
        assert_eq!(
            settle(Ok(json!({"status": "not_found", "message": "no function at 0x10"}))),
            Settled::Failed("no function at 0x10".to_owned())
        );
        assert_eq!(settle(Ok(json!({"status": "complete", "error": "boom"}))), Settled::Failed("boom".to_owned()));
        // A rename in the C is a write: applied, or nothing to change.
        for written in ["applied", "unchanged"] {
            assert_eq!(settle(Ok(json!({"status": written}))), Settled::Answer(json!({"status": written})), "{written}");
        }
        assert_eq!(settle(Err(CallError::Disconnected)), Settled::Failed("the binary analysis engine is not running".to_owned()));
    }

    #[test]
    fn a_budget_refusal_is_not_a_failure_even_as_a_tool_error() {
        let refusal =
            json!({"status": "reply_budget_too_small", "error": "reply_budget_too_small", "retry_offset": 0, "required_bytes": 9000});
        assert_eq!(settle(Err(CallError::Failed(refusal.clone()))), Settled::TooLarge(refusal.clone()));
        assert_eq!(settle(Ok(refusal.clone())), Settled::TooLarge(refusal));
    }
}
