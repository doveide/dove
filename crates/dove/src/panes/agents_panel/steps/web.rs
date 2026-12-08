//! The web, a real browser and your screen (`fetch`, `web_search`,
//! `browser`, `computer`, Web cards). A stub: the core's line for now
//! ("Fetched https://…"); the web module draws cells "A real browser",
//! "Searching the web", "Reading a page" and "Your screen and other apps"
//! (199431–199553) here.

use dove_agents::{ToolCall, ToolCard, ToolKind};

use super::{Kind, tool_is};

pub(super) struct Web;

impl Kind for Web {
    fn id(&self) -> &'static str {
        "web"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        call.kind == ToolKind::Fetch || matches!(call.card, Some(ToolCard::Web(_))) || tool_is(call, "computer")
    }
}
