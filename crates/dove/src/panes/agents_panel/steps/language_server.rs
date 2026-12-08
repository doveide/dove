//! The language server (`lsp` calls, Lsp cards): references, renames,
//! problems. A stub: the core's line for now; the language server module
//! draws cells "Language server, references and renames" and "Problems
//! after a change" (199338, 199382) here.

use dove_agents::{ToolCall, ToolCard};

use super::{Kind, tool_is};

pub(super) struct LanguageServer;

impl Kind for LanguageServer {
    fn id(&self) -> &'static str {
        "lsp"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Lsp(_))) || tool_is(call, "lsp")
    }
}
