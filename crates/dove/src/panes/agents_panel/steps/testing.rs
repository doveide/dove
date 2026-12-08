//! Tests and builds (`build test parser`, Build cards). A stub: the core's
//! line for now; the tests module draws cell "Tests" (199135) here: the
//! count passed and failed, the failures opened.

use dove_agents::{ToolCall, ToolCard};

use super::Kind;

pub(super) struct Testing;

impl Kind for Testing {
    fn id(&self) -> &'static str {
        "tests"
    }

    fn claims(&self, call: &ToolCall) -> bool {
        matches!(call.card, Some(ToolCard::Build(_))) || call.title.starts_with("build ")
    }
}
