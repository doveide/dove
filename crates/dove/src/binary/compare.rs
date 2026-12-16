//! Compare two builds of a program: Files' card for a binary asks with
//! Compare with… (its file picker names the other build); the Binary view
//! answers with its compare page.

use std::path::PathBuf;

use gpui_kit::*;
use serde::Deserialize;

/// Compare `path` with `other` in the Binary view: `{"path":"…","other":"…"}`
/// (automation dispatches it by name).
#[derive(Action, Clone, Debug, PartialEq, Eq, Deserialize)]
#[action(namespace = dove)]
pub struct CompareWith {
    pub path: PathBuf,
    pub other: PathBuf,
}

impl gpui_kit::private::schemars::JsonSchema for CompareWith {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "CompareWith".into()
    }

    fn json_schema(_: &mut gpui_kit::private::schemars::SchemaGenerator) -> gpui_kit::private::schemars::Schema {
        gpui_kit::private::schemars::json_schema!({
            "type": "object",
            "required": ["path", "other"],
            "properties": {
                "path": { "type": "string" },
                "other": { "type": "string" },
            },
        })
    }
}
