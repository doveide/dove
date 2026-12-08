//! Other agents and guards: messages between agents, their inboxes, a
//! result an agent tried to hand in. A stub: the core's line for now
//! (handing work out stays the plan card's, see `is_work`); the agents
//! module draws cells "Starting other agents", "Agents asking each other",
//! "A teammate's agent" and "A guard steps in" (199817–199977) here.

use dove_agents::ToolCall;

use super::{Kind, tool_is};

pub(super) struct Agents;

impl Kind for Agents {
    fn id(&self) -> &'static str {
        "agents"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        ["message", "inbox", "ack", "yield", "task", "agent"].iter().any(|tool| tool_is(call, tool))
    }
}
