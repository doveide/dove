//! Every call no other kind claims: the core's line ("Used browser ·
//! open", or the model's own words for the step), nothing to open.

use dove_agents::ToolCall;

use super::Kind;

pub(super) struct Other;

impl Kind for Other {
    fn id(&self) -> &'static str {
        "other"
    }

    fn claims(&self, _: &ToolCall) -> bool {
        true
    }
}
