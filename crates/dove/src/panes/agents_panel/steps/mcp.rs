//! Tools of MCP servers (`mcp__<server>_<tool>`). A stub: the core's line
//! for now; the MCP module draws cells "A tool from an MCP server",
//! "The first time it asks", "Finding the right tool" and "When a server
//! can't" (199611–199763) here: "GitHub · create issue" with the code
//! name under it, folded per server ("GitHub  2 tools  MCP").

use dove_agents::ToolCall;

use super::Kind;

pub(super) struct Mcp;

impl Kind for Mcp {
    fn id(&self) -> &'static str {
        "mcp"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.title.starts_with("mcp__")
    }
}
