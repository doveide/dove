//! `plan`: an agent's short list of steps for the work in front of it,
//! shown in the chat as it changes.
//!
//! Every agent has its own instance (the session's agent, each subagent),
//! so "one item `doing`" holds per agent. The list lives in the instance
//! and in the session: [`replay_state`] rebuilds it and its next item number
//! from the calls that succeeded, and [`PlanTool::with_state`] goes on from
//! there.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

use dove_llm::{Content, Json, Message, ToolSpec};
use serde_json::json;

use super::{Concurrency, Tier, Tool, ToolCx, ToolDetails, ToolOutput, ToolTier, util};
use crate::session::{Entry, EntryBody};

pub const NAME: &str = "plan";

/// Most items one plan holds. A plan is the handful of steps of the task at
/// hand, read by the user at a glance and re-read by the model on every
/// call; past 30 it has become a backlog, and the steps should be merged or
/// only the next stretch planned.
const MAX_ITEMS: usize = 30;

const DESCRIPTION: &str = "Keep a short plan for work with several steps: numbered items, each \
`todo`, `doing`, `done`, `blocked` or `dropped`. The user sees it in the chat.\n\n\
- `set`: replace the whole plan with [{text, status?, note?, id?}]. dove numbers new items; send an \
item's `id` to keep its number. At most 30 items.\n\
- `update`: change items by number: [{id, status?, text?, note?}]. Returns the changed rows.\n\
- `view: true`: show the whole plan.\n\n\
One item is `doing` at a time: starting another puts the old one back to `todo`. `blocked` and \
`dropped` need a `note` saying why. Rows read `[ ]` todo, `[>]` doing, `[x]` done, `[!]` blocked, \
`[-]` dropped.\n\n\
Example: {\"update\": [{\"id\": 2, \"status\": \"done\"}, {\"id\": 3, \"status\": \"doing\"}]}\n\n\
Send `plan` in the same step as the work it describes: a new plan with its first action, a tick with the \
calls that finish the item or start the next (for example, mark scaffolding or delegation steps `done` in the \
same step you call `task`). A step that only updates the plan costs a whole model call. \
Close the plan with your final reply: its text and the `update` that marks the last items done go in one \
message, and the turn ends there. Avoid re-sending the whole plan with `set` to tick one item: use `update`.";

const USAGE: &str = "Send `set` (a new plan), `update` (changes by item number) or `view: true`.";

const STATUSES: &str = "status must be todo, doing, done, blocked or dropped.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanState {
    Todo,
    Doing,
    Done,
    Blocked,
    Dropped,
}

impl PlanState {
    /// A status by its name, or a common other word for it (`in_progress`,
    /// `pending`, `completed`, `cancelled`, …).
    fn parse(raw: &str) -> Option<Self> {
        let word: String = raw.trim().to_ascii_lowercase().chars().map(|c| if c == '-' || c == ' ' { '_' } else { c }).collect();
        match word.as_str() {
            "todo" | "to_do" | "pending" | "open" | "not_started" | "planned" | "queued" | "new" | "next" => Some(Self::Todo),
            "doing" | "in_progress" | "inprogress" | "active" | "started" | "working" | "current" | "wip" | "ongoing" | "running" => {
                Some(Self::Doing)
            }
            "done" | "complete" | "completed" | "finished" | "closed" | "resolved" | "passed" | "checked" | "ok" => Some(Self::Done),
            "blocked" | "stuck" | "waiting" | "on_hold" | "failed" => Some(Self::Blocked),
            "dropped" | "cancelled" | "canceled" | "skipped" | "abandoned" | "removed" | "wontfix" | "obsolete" => Some(Self::Dropped),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Doing => "doing",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Dropped => "dropped",
        }
    }

    fn mark(self) -> &'static str {
        match self {
            Self::Todo => "[ ]",
            Self::Doing => "[>]",
            Self::Done => "[x]",
            Self::Blocked => "[!]",
            Self::Dropped => "[-]",
        }
    }

    fn needs_note(self) -> bool {
        matches!(self, Self::Blocked | Self::Dropped)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanItem {
    /// Assigned by dove, never reused while the tool lives.
    pub id: u32,
    pub text: String,
    pub status: PlanState,
    /// Why it is blocked or dropped, or any remark the agent added.
    pub note: Option<String>,
}

impl PlanItem {
    /// `[x] 3 Write the parser`, then ` — note`.
    pub(crate) fn row(&self) -> String {
        let mut row = format!("{} {} {}", self.status.mark(), self.id, self.text);
        if let Some(note) = &self.note {
            row.push_str(" — ");
            row.push_str(note);
        }
        row
    }
}

/// The items and the next number to hand out.
#[derive(Clone, Debug)]
struct Plan {
    items: Vec<PlanItem>,
    next: u32,
}

impl Plan {
    fn new(items: Vec<PlanItem>) -> Self {
        Self::with_state(items, 1)
    }

    fn with_state(items: Vec<PlanItem>, next: u32) -> Self {
        let min_next = items.iter().map(|item| item.id).max().unwrap_or(0).saturating_add(1);
        Self { items, next: next.max(min_next) }
    }

    /// Run one call. All or nothing: a refused call leaves the plan as it
    /// was.
    fn apply(&mut self, args: &Json) -> Result<String, String> {
        let object = args.as_object().ok_or(USAGE)?;
        if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "set" | "update" | "view")) {
            return Err(format!("Unknown argument `{key}`. {USAGE}"));
        }
        let set = object.get("set").filter(|value| !value.is_null());
        let update = object.get("update").filter(|value| !value.is_null());
        let view = util::bool_arg(args, "view").unwrap_or(false);
        match (set, update) {
            (Some(_), Some(_)) => Err("Send `set` or `update`, not both: `set` replaces the whole plan.".into()),
            (Some(set), None) => {
                self.set(set)?;
                Ok(self.whole())
            }
            (None, Some(update)) => {
                let changed = self.update(update)?;
                if view {
                    return Ok(self.whole());
                }
                let mut rows: Vec<String> =
                    changed.iter().filter_map(|id| self.items.iter().find(|item| item.id == *id)).map(PlanItem::row).collect();
                rows.push(count(&self.items));
                Ok(rows.join("\n"))
            }
            (None, None) if view => Ok(self.whole()),
            (None, None) => Err(USAGE.into()),
        }
    }

    fn set(&mut self, value: &Json) -> Result<(), String> {
        let entries = value.as_array().ok_or("`set` must be a list of items like {\"text\": \"Write the parser\"}.")?;
        if entries.len() > MAX_ITEMS {
            return Err(format!(
                "A plan holds at most {MAX_ITEMS} items; you sent {}. Merge small steps, or plan only the next stretch of work.",
                entries.len()
            ));
        }
        // Numbers sent are kept; new items are numbered after every number
        // the old plan or this one uses, so no number changes meaning.
        let mut given = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            if let Some(raw) = entry.get("id").filter(|raw| !raw.is_null()) {
                let id = item_id(raw).ok_or_else(|| format!("set[{index}]: `id` must be a positive number."))?;
                if given.contains(&id) {
                    return Err(format!("set[{index}]: item {id} appears twice."));
                }
                given.push(id);
            }
        }
        let mut next = given.iter().map(|id| id.saturating_add(1)).fold(self.next, u32::max);
        let mut items = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            // A bare string is an item's text.
            let (text, status, note) = match entry {
                Json::String(text) => (Some(text.trim()), None, None),
                Json::Object(_) => (
                    util::str_arg(entry, "text").map(str::trim),
                    entry.get("status").filter(|raw| !raw.is_null()),
                    util::str_arg(entry, "note").map(str::trim).filter(|note| !note.is_empty()),
                ),
                _ => return Err(format!("set[{index}]: expected an item like {{\"text\": \"Write the parser\"}}.")),
            };
            let text = text.filter(|text| !text.is_empty()).ok_or_else(|| format!("set[{index}]: `text` is missing."))?;
            let status = match status {
                Some(raw) => raw.as_str().and_then(PlanState::parse).ok_or_else(|| format!("set[{index}]: {STATUSES}"))?,
                None => PlanState::Todo,
            };
            if status.needs_note() && note.is_none() {
                return Err(needs_note(&format!("set[{index}]"), status, "\"text\": \"…\""));
            }
            let id = match entry.get("id").and_then(item_id) {
                Some(id) => id,
                None => {
                    let id = next;
                    next = next.saturating_add(1);
                    id
                }
            };
            items.push(PlanItem { id, text: text.to_owned(), status, note: note.map(str::to_owned) });
        }
        if items.iter().filter(|item| item.status == PlanState::Doing).count() > 1 {
            return Err("Only one item can be `doing`; set the others to `todo`.".into());
        }
        self.items = items;
        self.next = next;
        Ok(())
    }

    /// The numbers of the rows that changed, in the order of the update,
    /// then any item put back to `todo`.
    fn update(&mut self, value: &Json) -> Result<Vec<u32>, String> {
        let changes = value
            .as_array()
            .filter(|changes| !changes.is_empty())
            .ok_or("`update` must be a list like [{\"id\": 2, \"status\": \"done\"}].")?;
        let mut items = self.items.clone();
        let mut changed: Vec<u32> = Vec::new();
        let mut started: Option<u32> = None;
        for (index, change) in changes.iter().enumerate() {
            let at = format!("update[{index}]");
            if !change.is_object() {
                return Err(format!("{at}: expected a change like {{\"id\": 2, \"status\": \"done\"}}."));
            }
            let id =
                change.get("id").and_then(item_id).ok_or_else(|| format!("{at}: `id` is missing: the number before an item's text."))?;
            let Some(item) = items.iter_mut().find(|item| item.id == id) else {
                return Err(match self.items.is_empty() {
                    true => format!("{at}: there is no plan yet; make one with `set`."),
                    false => format!("{at}: no item {id}; the plan has {}.", numbers(&self.items)),
                });
            };
            let status = match change.get("status").filter(|raw| !raw.is_null()) {
                Some(raw) => Some(raw.as_str().and_then(PlanState::parse).ok_or_else(|| format!("{at}: {STATUSES}"))?),
                None => None,
            };
            let text = match change.get("text").filter(|raw| !raw.is_null()) {
                Some(raw) => Some(
                    raw.as_str().map(str::trim).filter(|text| !text.is_empty()).ok_or_else(|| format!("{at}: `text` can't be empty."))?,
                ),
                None => None,
            };
            // `note: ""` clears it.
            let note = change
                .get("note")
                .filter(|raw| !raw.is_null())
                .map(|raw| raw.as_str().map(str::trim).filter(|note| !note.is_empty()).map(str::to_owned));
            if status.is_none() && text.is_none() && note.is_none() {
                return Err(format!("{at}: nothing to change; send `status`, `text` or `note`."));
            }
            if let Some(status) = status {
                // A note belongs to the status it explained.
                if status != item.status {
                    item.note = None;
                }
                item.status = status;
                if status == PlanState::Doing {
                    if started.is_some_and(|other| other != id) {
                        return Err(format!("{at}: only one item can be `doing`; this update starts two."));
                    }
                    started = Some(id);
                }
            }
            if let Some(text) = text {
                item.text = text.to_owned();
            }
            if let Some(note) = note {
                item.note = note;
            }
            if item.status.needs_note() && item.note.is_none() {
                return Err(needs_note(&at, item.status, &format!("\"id\": {id}")));
            }
            if !changed.contains(&id) {
                changed.push(id);
            }
        }
        if let Some(started) = started.filter(|id| items.iter().any(|item| item.id == *id && item.status == PlanState::Doing)) {
            for item in items.iter_mut().filter(|item| item.status == PlanState::Doing && item.id != started) {
                item.status = PlanState::Todo;
                if !changed.contains(&item.id) {
                    changed.push(item.id);
                }
            }
        }
        self.items = items;
        Ok(changed)
    }

    fn whole(&self) -> String {
        if self.items.is_empty() {
            return "The plan is empty.".into();
        }
        let mut rows: Vec<String> = self.items.iter().map(PlanItem::row).collect();
        rows.push(count(&self.items));
        rows.join("\n")
    }
}

/// `3/8 done`, dropped items left out of the total, then what is blocked
/// or dropped.
fn count(items: &[PlanItem]) -> String {
    let of = |state: PlanState| items.iter().filter(|item| item.status == state).count();
    let (done, blocked, dropped) = (of(PlanState::Done), of(PlanState::Blocked), of(PlanState::Dropped));
    let mut line = format!("{done}/{} done", items.len() - dropped);
    if blocked > 0 {
        line.push_str(&format!(", {blocked} blocked"));
    }
    if dropped > 0 {
        line.push_str(&format!(", {dropped} dropped"));
    }
    line
}

fn needs_note(at: &str, status: PlanState, head: &str) -> String {
    let name = status.name();
    format!(
        "{at}: a `{name}` item needs a `note` saying why, e.g. {{{head}, \"status\": \"{name}\", \"note\": \"waiting for the API key\"}}."
    )
}

/// `1, 2, 4`.
fn numbers(items: &[PlanItem]) -> String {
    items.iter().map(|item| item.id.to_string()).collect::<Vec<_>>().join(", ")
}

/// A positive item number; a numeric string too, which weaker models send.
fn item_id(raw: &Json) -> Option<u32> {
    let id = match raw {
        Json::Number(number) => number.as_u64()?,
        Json::String(text) => text.trim().parse().ok()?,
        _ => return None,
    };
    u32::try_from(id).ok().filter(|id| *id > 0)
}

fn parameters() -> Json {
    let status = json!({ "type": "string", "enum": ["todo", "doing", "done", "blocked", "dropped"] });
    let note = json!({ "type": "string", "description": "Why it is blocked or dropped, or a short remark." });
    json!({
        "type": "object",
        "properties": {
            "set": {
                "type": "array",
                "description": "The whole new plan, in order.",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "Keep this item's number." },
                        "text": { "type": "string" },
                        "status": status,
                        "note": note,
                    },
                    "required": ["text"],
                },
            },
            "update": {
                "type": "array",
                "description": "Changes to items, by number.",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer" },
                        "status": status,
                        "text": { "type": "string" },
                        "note": note,
                    },
                    "required": ["id"],
                },
            },
            "view": { "type": "boolean", "description": "Show the whole plan." },
        },
    })
}

pub struct PlanTool {
    plan: Mutex<Plan>,
}

impl PlanTool {
    pub fn new() -> Self {
        Self::with_items(Vec::new())
    }

    /// Going on with a plan (a resumed session's, see [`replay`]).
    pub fn with_items(items: Vec<PlanItem>) -> Self {
        Self { plan: Mutex::new(Plan::new(items)) }
    }

    /// Going on with a plan and its next item number (a resumed session's,
    /// see [`replay_state`]), so shrunk plans never reuse earlier numbers.
    pub fn with_state(items: Vec<PlanItem>, next: u32) -> Self {
        Self { plan: Mutex::new(Plan::with_state(items, next)) }
    }
}

impl Default for PlanTool {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for PlanTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: NAME.into(), description: DESCRIPTION.into(), parameters: parameters(), strict: false }
    }

    fn tier(&self, _args: &Json) -> ToolTier {
        ToolTier { tier: Tier::Read, override_reason: None }
    }

    fn concurrency(&self, _args: &Json) -> Concurrency {
        Concurrency::Exclusive
    }

    fn run(&self, args: Json, _cx: &ToolCx) -> ToolOutput {
        let mut plan = self.plan.lock().unwrap_or_else(PoisonError::into_inner);
        match plan.apply(&args) {
            Ok(body) => ToolOutput {
                content: vec![util::text(body)],
                is_error: false,
                details: ToolDetails { plan: Some(plan.items.clone()), ..ToolDetails::default() },
            },
            Err(message) => util::err(message),
        }
    }
}

/// The plan and next item number as a session's `plan` calls left them:
/// each call that succeeded, run again in order (a call does the same to
/// the same plan every time).
pub fn replay_state(branch: &[Entry]) -> (Vec<PlanItem>, u32) {
    let mut calls: HashMap<&str, &Json> = HashMap::new();
    let mut plan = Plan::new(Vec::new());
    for entry in branch {
        let EntryBody::Message { message } = &entry.body else { continue };
        match message {
            Message::Assistant(reply) => {
                for content in &reply.content {
                    if let Content::ToolCall { id, name, arguments, .. } = content
                        && name == NAME
                    {
                        calls.insert(id.as_str(), arguments);
                    }
                }
            }
            Message::ToolResult(result) if result.tool_name == NAME && !result.is_error => {
                if let Some(args) = calls.get(result.tool_call_id.as_str()) {
                    let _ = plan.apply(args);
                }
            }
            _ => {}
        }
    }
    (plan.items, plan.next)
}

/// The plan as a session's `plan` calls left it: each call that succeeded,
/// run again in order (a call does the same to the same plan every time).
pub fn replay(branch: &[Entry]) -> Vec<PlanItem> {
    replay_state(branch).0
}

/// What the agent reads when it ends its turn with items still `todo` or
/// `doing`. Nothing while an item is blocked: the agent is then waiting on
/// something only the user can give, and stopping is the right move.
pub fn stop_reminder(items: &[PlanItem]) -> Option<String> {
    if items.iter().any(|item| item.status == PlanState::Blocked) {
        return None;
    }
    let open: Vec<String> =
        items.iter().filter(|item| matches!(item.status, PlanState::Todo | PlanState::Doing)).map(PlanItem::row).collect();
    if open.is_empty() {
        return None;
    }
    Some(format!(
        "<system-reminder>\nYour plan still has open items:\n{}\nGo on with them, or mark each one done, blocked or dropped \
         (with a note) in the message of your reply.\n</system-reminder>",
        open.join("\n")
    ))
}

/// `items` after one `plan` call with `args` (unchanged when it was
/// refused): how the guards follow an agent's plan.
pub(crate) fn applied(items: Vec<PlanItem>, args: &Json) -> Vec<PlanItem> {
    let mut plan = Plan::new(items);
    let _ = plan.apply(args);
    plan.items
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use std::sync::Arc;

    use dove_llm::{Api, AssistantMessage, StopReason, ToolResultMessage, Usage};
    use serde_json::json;

    use super::*;
    use crate::tools::testing::Harness;

    /// The text, whether it was refused, and the plan it reported.
    fn call(h: &Harness, tool: &PlanTool, args: Json) -> (String, bool, Option<Vec<PlanItem>>) {
        let output = h.run(tool, args);
        (h.text(&output), output.is_error, output.details.plan)
    }

    fn states(items: &[PlanItem]) -> Vec<(u32, PlanState)> {
        items.iter().map(|item| (item.id, item.status)).collect()
    }

    #[test]
    fn set_numbers_new_items_and_keeps_numbers_sent() {
        let h = Harness::new();
        let tool = PlanTool::new();
        let (text, failed, plan) =
            call(&h, &tool, json!({ "set": [{ "text": "Read the spec" }, "Write the parser", { "text": "Test it" }] }));
        assert!(!failed, "{text}");
        assert_eq!(text, "[ ] 1 Read the spec\n[ ] 2 Write the parser\n[ ] 3 Test it\n0/3 done");
        assert_eq!(plan.unwrap().len(), 3);
        // Item 2 kept, a new item numbered after everything used so far.
        let (text, failed, plan) = call(&h, &tool, json!({ "set": [{ "id": 2, "text": "Write the parser" }, { "text": "Ship it" }] }));
        assert!(!failed, "{text}");
        assert_eq!(states(&plan.unwrap()), [(2, PlanState::Todo), (4, PlanState::Todo)]);
        let (text, failed, _) = call(&h, &tool, json!({ "set": [{ "id": 5, "text": "a" }, { "id": 5, "text": "b" }] }));
        assert!(failed && text.contains("item 5 appears twice"), "{text}");
    }

    #[test]
    fn statuses_are_set_and_unknown_ones_refused() {
        let h = Harness::new();
        let tool = PlanTool::new();
        call(&h, &tool, json!({ "set": ["a", "b", "c"] }));
        let (text, failed, plan) = call(&h, &tool, json!({ "update": [{ "id": 1, "status": "done" }, { "id": 2, "status": "doing" }] }));
        assert!(!failed, "{text}");
        assert_eq!(states(&plan.unwrap()), [(1, PlanState::Done), (2, PlanState::Doing), (3, PlanState::Todo)]);
        let (text, failed, plan) = call(&h, &tool, json!({ "update": [{ "id": 3, "status": "someday" }] }));
        assert!(failed && plan.is_none());
        assert!(text.contains("todo, doing, done, blocked or dropped"), "{text}");
        let (text, failed, _) = call(&h, &tool, json!({ "update": [{ "id": 9, "status": "done" }] }));
        assert!(failed && text.contains("no item 9; the plan has 1, 2, 3"), "{text}");
    }

    #[test]
    fn common_other_words_for_a_status_are_understood() {
        let h = Harness::new();
        let tool = PlanTool::new();
        let (text, failed, plan) = call(
            &h,
            &tool,
            json!({ "set": [{ "text": "a", "status": "completed" }, { "text": "b", "status": "in_progress" }, { "text": "c", "status": "Pending" }] }),
        );
        assert!(!failed, "{text}");
        assert_eq!(states(&plan.unwrap()), [(1, PlanState::Done), (2, PlanState::Doing), (3, PlanState::Todo)]);
        let (text, failed, plan) = call(
            &h,
            &tool,
            json!({ "update": [{ "id": 3, "status": "cancelled", "note": "not needed" }, { "id": 2, "status": "complete" }] }),
        );
        assert!(!failed, "{text}");
        assert_eq!(states(&plan.unwrap()), [(1, PlanState::Done), (2, PlanState::Done), (3, PlanState::Dropped)]);
        assert_eq!(PlanState::parse("in-progress"), Some(PlanState::Doing));
    }

    #[test]
    fn blocked_and_dropped_need_a_note() {
        let h = Harness::new();
        let tool = PlanTool::new();
        call(&h, &tool, json!({ "set": ["Deploy", "Docs"] }));
        let (text, failed, _) = call(&h, &tool, json!({ "update": [{ "id": 1, "status": "blocked" }] }));
        assert!(failed, "{text}");
        assert!(text.contains("needs a `note`") && text.contains("\"id\": 1, \"status\": \"blocked\""), "{text}");
        let (text, failed, _) = call(&h, &tool, json!({ "set": [{ "text": "Docs", "status": "dropped" }] }));
        assert!(failed && text.contains("`dropped` item needs a `note`"), "{text}");
        let (text, failed, _) = call(
            &h,
            &tool,
            json!({ "update": [
            { "id": 1, "status": "blocked", "note": "waiting for the API key" },
            { "id": 2, "status": "dropped", "note": "covered by the README" },
        ] }),
        );
        assert!(!failed, "{text}");
        assert_eq!(text, "[!] 1 Deploy — waiting for the API key\n[-] 2 Docs — covered by the README\n0/1 done, 1 blocked, 1 dropped");
        // Clearing the note of a blocked item is refused too.
        let (_, failed, _) = call(&h, &tool, json!({ "update": [{ "id": 1, "note": "" }] }));
        assert!(failed);
        // Leaving `blocked` drops the note that explained it.
        let (text, _, plan) = call(&h, &tool, json!({ "update": [{ "id": 1, "status": "doing" }] }));
        assert_eq!(plan.unwrap()[0].note, None, "{text}");
    }

    #[test]
    fn starting_an_item_puts_the_one_in_progress_back() {
        let h = Harness::new();
        let tool = PlanTool::new();
        call(&h, &tool, json!({ "set": [{ "text": "a", "status": "doing" }, "b", "c"] }));
        let (text, failed, plan) = call(&h, &tool, json!({ "update": [{ "id": 3, "status": "doing" }] }));
        assert!(!failed, "{text}");
        assert_eq!(text, "[>] 3 c\n[ ] 1 a\n0/3 done");
        assert_eq!(states(&plan.unwrap()), [(1, PlanState::Todo), (2, PlanState::Todo), (3, PlanState::Doing)]);
        let (text, failed, _) = call(&h, &tool, json!({ "update": [{ "id": 1, "status": "doing" }, { "id": 2, "status": "doing" }] }));
        assert!(failed && text.contains("only one item can be `doing`"), "{text}");
        let (text, failed, _) = call(&h, &tool, json!({ "set": [{ "text": "a", "status": "doing" }, { "text": "b", "status": "doing" }] }));
        assert!(failed && text.contains("Only one item"), "{text}");
    }

    #[test]
    fn update_shows_the_changed_rows_and_set_and_view_the_whole_plan() {
        let h = Harness::new();
        let tool = PlanTool::new();
        let (text, _, _) = call(&h, &tool, json!({ "view": true }));
        assert_eq!(text, "The plan is empty.");
        call(&h, &tool, json!({ "set": ["a", "b", "c", "d"] }));
        let (text, _, plan) = call(&h, &tool, json!({ "update": [{ "id": 2, "status": "done", "text": "b, renamed" }] }));
        assert_eq!(text, "[x] 2 b, renamed\n1/4 done");
        // The chat still gets the whole plan.
        assert_eq!(plan.unwrap().len(), 4);
        let (text, _, _) = call(&h, &tool, json!({ "view": true }));
        assert_eq!(text, "[ ] 1 a\n[x] 2 b, renamed\n[ ] 3 c\n[ ] 4 d\n1/4 done");
        let (text, failed, _) = call(&h, &tool, json!({ "update": [{ "id": 1 }] }));
        assert!(failed && text.contains("nothing to change"), "{text}");
        let (text, failed, _) = call(&h, &tool, json!({ "set": [], "update": [{ "id": 1, "status": "done" }] }));
        assert!(failed && text.contains("not both"), "{text}");
        let (text, failed, _) = call(&h, &tool, json!({}));
        assert!(failed && text == USAGE, "{text}");
        let (text, failed, _) = call(&h, &tool, json!({ "items": ["a"] }));
        assert!(failed && text.starts_with("Unknown argument `items`"), "{text}");
    }

    #[test]
    fn a_plan_holds_at_most_thirty_items() {
        let h = Harness::new();
        let tool = PlanTool::new();
        let items: Vec<String> = (1..=MAX_ITEMS + 1).map(|n| format!("step {n}")).collect();
        let (text, failed, _) = call(&h, &tool, json!({ "set": &items }));
        assert!(failed, "{text}");
        assert!(text.contains("at most 30 items; you sent 31"), "{text}");
        let (text, failed, plan) = call(&h, &tool, json!({ "set": &items[..MAX_ITEMS] }));
        assert!(!failed, "{text}");
        assert_eq!(plan.unwrap().len(), MAX_ITEMS);
    }

    fn entry(seq: i64, message: Message) -> Entry {
        Entry { id: Arc::from(format!("e{seq}")), parent_id: None, seq, created_at: seq, body: EntryBody::Message { message } }
    }

    fn assistant(id: &str, name: &str, arguments: Json) -> Message {
        Message::Assistant(AssistantMessage {
            content: vec![Content::ToolCall { id: id.into(), name: name.into(), arguments, thought_signature: None }],
            api: Api::AnthropicMessages,
            provider: Arc::from("test"),
            model: Arc::from("test"),
            usage: Usage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            response_id: None,
            timestamp: 0,
        })
    }

    fn result(id: &str, name: &str, is_error: bool) -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: name.into(),
            content: vec![util::text("…")],
            is_error,
            timestamp: 0,
        })
    }

    #[test]
    fn replay_restores_the_plan_after_a_resume() {
        let branch = [
            entry(1, assistant("c1", NAME, json!({ "set": ["Write it", "Test it", "Ship it"] }))),
            entry(2, result("c1", NAME, false)),
            entry(3, assistant("c2", NAME, json!({ "update": [{ "id": 1, "status": "done" }, { "id": 2, "status": "doing" }] }))),
            entry(4, result("c2", NAME, false)),
            // Refused calls and old `todo` calls change nothing.
            entry(5, assistant("c3", NAME, json!({ "update": [{ "id": 3, "status": "dropped" }] }))),
            entry(6, result("c3", NAME, true)),
            entry(7, assistant("c4", "todo", json!({ "set": ["Other"] }))),
            entry(8, result("c4", "todo", false)),
        ];
        let items = replay(&branch);
        assert_eq!(states(&items), [(1, PlanState::Done), (2, PlanState::Doing), (3, PlanState::Todo)]);
        // The tool goes on numbering after the restored items.
        let h = Harness::new();
        let tool = PlanTool::with_items(items);
        let (text, _, plan) = call(&h, &tool, json!({ "set": [{ "id": 3, "text": "Ship it" }, "Announce it"] }));
        assert_eq!(states(&plan.unwrap()), [(3, PlanState::Todo), (4, PlanState::Todo)], "{text}");
    }

    #[test]
    fn replay_state_and_with_state_preserve_next_id_after_shrink_and_resume() {
        let mut branch = vec![
            entry(1, assistant("c1", NAME, json!({ "set": ["One", "Two", "Three", "Four"] }))),
            entry(2, result("c1", NAME, false)),
            // Shrink the plan so only item 1 remains; next stays 5.
            entry(3, assistant("c2", NAME, json!({ "set": [{ "id": 1, "text": "One" }] }))),
            entry(4, result("c2", NAME, false)),
        ];
        let (items, next) = replay_state(&branch);
        assert_eq!(states(&items), [(1, PlanState::Todo)]);
        assert_eq!(next, 5);
        assert_eq!(replay(&branch), items);

        // Resume with `with_state`: new item must get ID 5 (not 2) so later updates match replay.
        let h = Harness::new();
        let tool = PlanTool::with_state(items, next);
        let set_args = json!({ "set": [{ "id": 1, "text": "One" }, "Five"] });
        let (text, failed, plan) = call(&h, &tool, set_args.clone());
        assert!(!failed, "{text}");
        assert_eq!(states(&plan.unwrap()), [(1, PlanState::Todo), (5, PlanState::Todo)], "{text}");

        let update_args = json!({ "update": [{ "id": 5, "status": "done" }] });
        let (text, failed, live_plan) = call(&h, &tool, update_args.clone());
        assert!(!failed, "{text}");
        let live_items = live_plan.unwrap();
        assert_eq!(states(&live_items), [(1, PlanState::Todo), (5, PlanState::Done)], "{text}");

        // Replaying the full branch produces the exact same plan and next id.
        branch.push(entry(5, assistant("c3", NAME, set_args)));
        branch.push(entry(6, result("c3", NAME, false)));
        branch.push(entry(7, assistant("c4", NAME, update_args)));
        branch.push(entry(8, result("c4", NAME, false)));
        let (replayed_items, replayed_next) = replay_state(&branch);
        assert_eq!(replayed_items, live_items);
        assert_eq!(replayed_next, 6);

        // Shrinking all the way to empty still preserves `next`.
        branch.push(entry(9, assistant("c5", NAME, json!({ "set": [] }))));
        branch.push(entry(10, result("c5", NAME, false)));
        let (empty_items, empty_next) = replay_state(&branch);
        assert!(empty_items.is_empty());
        assert_eq!(empty_next, 6);
        let resumed_empty = PlanTool::with_state(empty_items, empty_next);
        let (_, failed, plan) = call(&h, &resumed_empty, json!({ "set": ["After empty"] }));
        assert!(!failed);
        assert_eq!(states(&plan.unwrap()), [(6, PlanState::Todo)]);

        // `with_state` clamps `next` to at least `max_item_id + 1`.
        let clamped = PlanTool::with_state(vec![PlanItem { id: 3, text: "Keep".into(), status: PlanState::Todo, note: None }], 1);
        let (_, failed, plan) = call(&h, &clamped, json!({ "set": [{ "id": 3, "text": "Keep" }, "Next"] }));
        assert!(!failed);
        assert_eq!(states(&plan.unwrap()), [(3, PlanState::Todo), (4, PlanState::Todo)]);
    }

    #[test]
    fn stop_reminder_lists_open_items_unless_one_is_blocked() {
        let item = |id: u32, status: PlanState, note: Option<&str>| PlanItem {
            id,
            text: format!("step {id}"),
            status,
            note: note.map(str::to_owned),
        };
        let reminder =
            stop_reminder(&[item(1, PlanState::Done, None), item(2, PlanState::Doing, None), item(3, PlanState::Todo, None)]).unwrap();
        assert!(reminder.contains("[>] 2 step 2\n[ ] 3 step 3"), "{reminder}");
        assert!(!reminder.contains("step 1"), "{reminder}");
        assert_eq!(stop_reminder(&[item(1, PlanState::Done, None), item(2, PlanState::Dropped, Some("not needed"))]), None);
        assert_eq!(stop_reminder(&[item(1, PlanState::Todo, None), item(2, PlanState::Blocked, Some("needs a key"))]), None);
        assert_eq!(stop_reminder(&[]), None);
    }
}
