//! Servers it starts (`service start web`, Service cards). A stub: the
//! core's line for now; the servers module draws cell "A server it left
//! running" (199165) here.

use dove_agents::{ToolCall, ToolCard};

use super::Kind;

pub(super) struct Servers;

impl Kind for Servers {
    fn id(&self) -> &'static str {
        "servers"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Service(_))) || call.title.starts_with("service ")
    }
}
