//! Questions it asks you, and the steps you stopped or it retries (`ask`
//! calls). A stub: the core's line for now; the asks module draws cells
//! "It needs your answer", "It asks you a question", "You pressed Stop" and
//! "The model doesn't answer" (200026–200156) here.

use dove_agents::ToolCall;

use super::{Kind, tool_is};

pub(super) struct Asks;

impl Kind for Asks {
    fn id(&self) -> &'static str {
        "asks"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        tool_is(call, "ask")
    }
}
