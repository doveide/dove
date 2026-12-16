//! How the sidebar's tabs call Zword: with the active binary's client, on
//! a task, repeating a call while the engine prepares an index.

use std::time::Duration;

use dove_binary::{
    Client,
    wire::{
        Preparing, Status,
        settle::{Settled, settle},
    },
};
use gpui_kit::*;
use serde_json::Value;

use crate::binary::session::{BinaryKey, BinarySession};

/// The active binary, once it is ready to fetch with.
#[derive(Clone)]
pub(super) struct Source {
    pub key: BinaryKey,
    pub client: Client,
    pub id: String,
}

impl Source {
    pub fn active(session: &Entity<BinarySession>, cx: &App) -> Option<Source> {
        let binary = session.read(cx).active()?;
        Some(Source { key: binary.key, client: binary.client.clone()?, id: binary.binary_id.clone()? })
    }
}

/// Call `tool` until Zword answers: while it prepares an index (or is
/// busy) the call is repeated and `waiting` hears the progress. A
/// `not_found` or `unsupported` reply is an answer here (the tabs read its
/// note); anything else without an answer is Zword's message.
pub(super) async fn call(
    client: &Client,
    tool: &str,
    arguments: Value,
    executor: &BackgroundExecutor,
    mut waiting: impl FnMut(Option<Preparing>),
) -> Result<Value, String> {
    loop {
        let reply = match client.call(tool, arguments.clone()).await {
            Ok(reply) if is_refusal(&reply) => return Ok(reply),
            reply => reply,
        };
        match settle(reply) {
            Settled::Answer(reply) => return Ok(reply),
            Settled::Again { after_ms, preparing } => {
                waiting(preparing);
                executor.timer(Duration::from_millis(after_ms)).await;
            }
            Settled::TooLarge(_) => return Err("The answer was too large to show.".to_owned()),
            Settled::Failed(message) => return Err(message),
        }
    }
}

/// A reply that answers with nothing to show (an empty store, a format
/// without that table), not an error.
fn is_refusal(reply: &Value) -> bool {
    matches!(Status::parse(&reply["status"]), Status::NotFound | Status::Unsupported) && reply.get("error").is_none_or(Value::is_null)
}

/// What a preparing reply says, for a notice: "Preparing the function
/// index… 40%".
pub(super) fn preparing_text(preparing: Option<&Preparing>, what: &str) -> String {
    let stage = preparing.and_then(|preparing| preparing.stage.as_deref()).map(|stage| stage.replace('_', " "));
    let mut text = match stage {
        Some(stage) => format!("Dove is preparing the {stage}"),
        None => format!("Dove is preparing {what}"),
    };
    text.push('…');
    if let Some(progress) = preparing.and_then(|preparing| preparing.progress) {
        text.push_str(&format!(" {}%", (progress.clamp(0., 1.) * 100.).round() as u32));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    #[test]
    fn an_empty_store_answers_but_a_failure_does_not() {
        assert!(is_refusal(&json!({"status": "not_found", "rows": [], "note": "No types yet."})));
        assert!(is_refusal(&json!({"status": "unsupported", "message": "Mach-O only"})));
        assert!(!is_refusal(&json!({"status": "not_found", "error": "unknown_binary"})));
        assert!(!is_refusal(&json!({"status": "failed"})));
    }

    #[test]
    fn preparing_says_what_and_how_far() {
        let preparing = Preparing { progress: Some(0.404), stage: Some("function_index".into()) };
        assert_eq!(preparing_text(Some(&preparing), "the strings"), "Dove is preparing the function index… 40%");
        assert_eq!(preparing_text(None, "the strings"), "Dove is preparing the strings…");
    }
}
