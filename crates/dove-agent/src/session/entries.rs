//! The entries a session is made of. Their JSON (`type` tag in snake_case,
//! fields in camelCase) is dove's stored format: `entries.kind` holds the
//! tag and `entries.body` the JSON, and Flock worker transcripts embed the
//! same bodies. Never rename a variant or a field.

use dove_llm::{Effort, Json, Message};
use serde::{Deserialize, Serialize};

use super::EntryId;

/// One row of `entries`.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: EntryId,
    pub parent_id: Option<EntryId>,
    /// Append order within the session.
    pub seq: i64,
    /// Unix milliseconds.
    pub created_at: i64,
    pub body: EntryBody,
}

/// `entries.kind` is the `type` tag; `entries.body` is the JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum EntryBody {
    /// A user, assistant or tool-result message, sent as it is.
    Message {
        message: Message,
    },
    /// The model in use from here on: `"provider/id"`.
    ModelChange {
        model: String,
    },
    /// The reasoning effort from here on; `None` is off.
    ThinkingLevelChange {
        #[serde(rename = "thinkingLevel")]
        level: Option<Effort>,
    },
    /// Everything before `first_kept_entry_id` is replaced by `summary`.
    Compaction {
        summary: String,
        first_kept_entry_id: EntryId,
        tokens_before: u64,
    },
    /// What happened on a branch the conversation came back from.
    BranchSummary {
        from_id: EntryId,
        summary: String,
    },
    /// A user's label on an entry.
    Label {
        target_id: EntryId,
        label: Option<String>,
    },
    /// dove's own records (`dove_image`, `dove_tool_card`, `dove_guard`,
    /// `dove_guard_suggestion`); never sent to the model.
    Custom {
        custom_type: String,
        data: Json,
    },
    /// Text the model reads as a user message that isn't the user's (a
    /// guard's correction, `dove_guard_correction`). Not a user message of
    /// the transcript: not shown as one, not a rewind point, not a turn.
    CustomMessage {
        custom_type: String,
        content: String,
    },
}
