//! Pausing a session's agents ([`Command::Hold`](dove_agent_model::Command)):
//! the user's "Pause all" or "Pause Worker". A held agent stops before its
//! next request to the model (a tool already running finishes) and waits
//! there, its context untouched, until it is let go; then it goes on with
//! that very request, as if nothing happened. Stopping the session still
//! stops it.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

/// Which agents of a session are held. Shared by the session's lead and
/// every agent under it.
#[derive(Debug, Default)]
pub(crate) struct Hold {
    state: Mutex<Held>,
}

#[derive(Debug, Default)]
struct Held {
    /// Every agent, the lead too.
    all: bool,
    /// Agents held by name.
    agents: HashSet<Arc<str>>,
}

impl Hold {
    /// Hold (`held`) or let go `agent`, or every agent (`None`). Letting
    /// every agent go also lets go those held one by one.
    pub fn set(&self, agent: Option<&str>, held: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match (agent, held) {
            (None, true) => state.all = true,
            (None, false) => {
                state.all = false;
                state.agents.clear();
            },
            (Some(agent), true) => {
                state.agents.insert(agent.into());
            },
            (Some(agent), false) => {
                state.agents.remove(agent);
            },
        }
    }

    /// Whether the agent called `agent` (`None`: the lead) waits.
    pub fn holds(&self, agent: Option<&str>) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.all || agent.is_some_and(|agent| state.agents.contains(agent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_one_agent_leaves_the_others_running() {
        let hold = Hold::default();
        hold.set(Some("Worker"), true);
        assert!(hold.holds(Some("Worker")));
        assert!(!hold.holds(Some("Reviewer")));
        assert!(!hold.holds(None), "the lead goes on");
        hold.set(Some("Worker"), false);
        assert!(!hold.holds(Some("Worker")));
    }

    #[test]
    fn resuming_all_lets_go_of_agents_paused_one_by_one() {
        let hold = Hold::default();
        hold.set(Some("Worker"), true);
        hold.set(None, true);
        assert!(hold.holds(None) && hold.holds(Some("Tester")));
        hold.set(None, false);
        assert!(!hold.holds(Some("Worker")), "Resume all resumes every agent");
    }
}
