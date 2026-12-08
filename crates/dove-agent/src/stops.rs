//! Stopping one tool call ([`Command::StopCall`](dove_agent_model::Command)):
//! the user's Stop under a command that runs. Every call runs with an
//! abort of its own, linked to its turn's, so stopping it kills what it
//! started (a command's whole process tree) and leaves the turn going; its
//! result then says the user stopped it. Shared by a session's lead and
//! every agent under it: the lead takes the command for any of them.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

use dove_agent_model::ItemId;
use dove_llm::AbortSignal;

/// The calls that run, by agent (`None`: the session's own) and item.
#[derive(Debug, Default)]
pub(crate) struct Stops {
    calls: Mutex<HashMap<(Option<String>, ItemId), Running>>,
}

#[derive(Debug)]
struct Running {
    abort: AbortSignal,
    stopped: bool,
}

impl Stops {
    /// Call `item` of `agent` starts in a turn aborted by `turn`: the
    /// abort it runs with.
    pub fn start(&self, agent: Option<&str>, item: &ItemId, turn: &AbortSignal) -> AbortSignal {
        let abort = turn.linked();
        self.lock().insert((agent.map(str::to_owned), item.clone()), Running { abort: abort.clone(), stopped: false });
        abort
    }

    /// The user stops call `item` of `agent`; false when it doesn't run.
    pub fn stop(&self, agent: Option<&str>, item: &ItemId) -> bool {
        match self.lock().get_mut(&(agent.map(str::to_owned), item.clone())) {
            Some(running) => {
                running.stopped = true;
                running.abort.abort();
                true
            },
            None => false,
        }
    }

    /// Call `item` of `agent` ended: whether the user stopped it.
    pub fn end(&self, agent: Option<&str>, item: &ItemId) -> bool {
        self.lock().remove(&(agent.map(str::to_owned), item.clone())).is_some_and(|running| running.stopped)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(Option<String>, ItemId), Running>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The result of a call the user stopped: it says so first, then what the
/// call reported (a command's output until then), without its own word
/// that it was cancelled.
pub(crate) fn stopped_text(tool: &str, reported: &str) -> String {
    let what = if matches!(tool, "bash" | "shell" | "exec") { "command" } else { "call" };
    let head = format!(
        "Interrupted: the user stopped this {what} while it was running; your turn goes on. It may have done part of \
         its work: check the state before you rely on it or run it again."
    );
    let reported = reported.trim_end();
    let reported = reported.strip_suffix("[Cancelled]").unwrap_or(reported).trim_end();
    if reported.is_empty() { head } else { format!("{head}\n\nWhat it printed until then:\n{reported}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_a_call_aborts_it_and_not_its_turn() {
        let stops = Stops::default();
        let turn = AbortSignal::default();
        let item: ItemId = "dove-tool-3".into();
        let abort = stops.start(Some("Worker"), &item, &turn);
        // Another agent's item of the same id is another call.
        assert!(!stops.stop(None, &item));
        assert!(!abort.is_aborted());
        assert!(stops.stop(Some("Worker"), &item));
        assert!(abort.is_aborted());
        assert!(!turn.is_aborted());
        assert!(stops.end(Some("Worker"), &item));
        // Ended, it is gone.
        assert!(!stops.stop(Some("Worker"), &item));
    }

    #[test]
    fn a_stopped_turn_aborts_its_calls_but_they_were_not_stopped_by_hand() {
        let stops = Stops::default();
        let turn = AbortSignal::default();
        let item: ItemId = "dove-tool-1".into();
        let abort = stops.start(None, &item, &turn);
        turn.abort();
        assert!(abort.is_aborted());
        assert!(!stops.end(None, &item));
    }

    #[test]
    fn the_stopped_result_says_so_and_keeps_the_output_without_the_cancel_mark() {
        let text = stopped_text("bash", "Compiling dove-git\ntest a ... ok\n\n[Cancelled]");
        assert!(text.starts_with("Interrupted: the user stopped this command while it was running"));
        assert!(text.ends_with("What it printed until then:\nCompiling dove-git\ntest a ... ok"));
        assert!(!text.contains("[Cancelled]"));
        let bare = stopped_text("fetch", "[Cancelled]");
        assert!(bare.starts_with("Interrupted: the user stopped this call"));
        assert!(!bare.contains("printed"));
    }
}
