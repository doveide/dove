//! Debugging (`debug` calls, Debug cards). A stub: the core's line for
//! now; the debugger module draws cells "Debugging, paused at a
//! breakpoint" and "Debugging, every move it makes" (199208, 199279) here.

use dove_agents::{ToolCall, ToolCard};

use super::{Kind, tool_is};

pub(super) struct Debugger;

impl Kind for Debugger {
    fn id(&self) -> &'static str {
        "debugger"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Debug(_))) || tool_is(call, "debug") || call.title.starts_with("debug ")
    }
}
