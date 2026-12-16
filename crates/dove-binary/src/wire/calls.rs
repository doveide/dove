//! A function's callers and callees (`callers`, `callees`): one page of the
//! functions on the other end of its direct calls, each with the call sites.
//!
//! The functions on the other end are inferred from decoded direct
//! transfers; the call site addresses are observed instructions. A callee
//! reached through an import slot has the slot's address, which is data,
//! not code to open.

use serde_json::{Value, json};

use super::common::{BinaryRef, PREPARE_BUDGET_MS, Status, hex, page_number, parse_address, partial_reasons, reply_message};
use super::text;

/// Rows a page asks for (the engine takes at most 256).
pub const PAGE: usize = 64;

/// Which side of a function's calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CallDirection {
    /// The functions that call it.
    #[default]
    Callers,
    /// The functions it calls.
    Callees,
}

impl CallDirection {
    pub const ALL: [CallDirection; 2] = [CallDirection::Callers, CallDirection::Callees];

    pub fn tool(self) -> &'static str {
        match self {
            CallDirection::Callers => "callers",
            CallDirection::Callees => "callees",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CallDirection::Callers => "Callers",
            CallDirection::Callees => "Callees",
        }
    }

    /// What one row is: singular and plural.
    pub fn noun(self) -> (&'static str, &'static str) {
        match self {
            CallDirection::Callers => ("caller", "callers"),
            CallDirection::Callees => ("callee", "callees"),
        }
    }

    /// The arguments of the page at `offset` for the function at `address`.
    pub fn arguments(self, binary: &BinaryRef, address: u64, offset: usize) -> Value {
        let mut arguments = json!({
            "address": hex(address),
            "offset": offset,
            "limit": PAGE,
            "detail": "full",
            "budget_ms": PREPARE_BUDGET_MS,
        });
        binary.insert(&mut arguments);
        arguments
    }
}

/// One function on the other end of the calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallRow {
    /// The function's start, a direct target, or an import slot.
    pub address: Option<u64>,
    pub name: Option<String>,
    /// A name the user saved for it.
    pub annotated_name: Option<String>,
    /// The library of an import.
    pub library: Option<String>,
    /// How it is reached: `call`, `tail_jump`, `call_through_slot`, …
    pub via: Option<String>,
    /// The call sites listed (at most eight when truncated).
    pub call_sites: Vec<u64>,
    /// Every call site found, listed or not.
    pub call_site_count: usize,
    /// An import, reached through its slot or a thunk.
    pub import: bool,
    /// `address` is code to open (not an import slot).
    pub navigable: bool,
}

impl CallRow {
    fn parse(row: &Value) -> Option<CallRow> {
        let address = parse_address(&row["address"]);
        let slot = parse_address(&row["slot_address"]);
        let call_sites: Vec<u64> = row["call_sites"].as_array().into_iter().flatten().filter_map(parse_address).collect();
        if address.is_none() && slot.is_none() && call_sites.is_empty() {
            return None;
        }
        Some(CallRow {
            address: address.or(slot),
            name: row["name"].as_str().map(text::label),
            annotated_name: row["annotation"]["name"].as_str().map(text::label),
            library: row["library"].as_str().map(text::label),
            via: row["via"].as_str().map(text::label),
            call_site_count: page_number(&row["call_site_count"]).unwrap_or_default().max(call_sites.len()),
            call_sites,
            import: row["import"].as_bool() == Some(true) || row["import_thunk"].as_bool() == Some(true),
            navigable: address.is_some() && slot.is_none(),
        })
    }

    /// The name to show: the saved one, the engine's, or `sub_<address>`.
    pub fn title(&self) -> String {
        match (&self.annotated_name, &self.name, self.address) {
            (Some(name), _, _) | (None, Some(name), _) => name.clone(),
            (None, None, Some(address)) => format!("sub_{address:x}"),
            (None, None, None) => "unknown".to_owned(),
        }
    }

    /// The call kind, in words: `call`, `tail jump`, `call through import`.
    pub fn via_label(&self) -> String {
        match self.via.as_deref() {
            None => "call".to_owned(),
            Some("call_through_slot") => "call through import".to_owned(),
            Some("jump_through_slot") => "jump through import".to_owned(),
            Some(via) => via.replace('_', " "),
        }
    }
}

/// One page of `callers` or `callees`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallPage {
    pub status: Status,
    pub rows: Vec<CallRow>,
    /// Rows over every page.
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    /// The engine's word on what the rows mean.
    pub note: Option<String>,
    pub partial_reasons: Vec<String>,
    /// Why there is no answer (not found, preparing, …).
    pub message: Option<String>,
}

impl CallPage {
    pub fn parse(reply: &Value, direction: CallDirection) -> Result<CallPage, String> {
        let status = Status::parse(&reply["status"]);
        let rows = match reply[direction.tool()].as_array() {
            Some(rows) => rows.iter().filter_map(CallRow::parse).collect(),
            None if !status.has_answer() => Vec::new(),
            None => return Err(reply_message(reply, &format!("The reply has no {}.", direction.noun().1))),
        };
        Ok(CallPage {
            message: (!status.has_answer()).then(|| reply_message(reply, status.label())),
            status,
            rows,
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            note: reply["note"].as_str().map(text::document),
            partial_reasons: partial_reasons(reply),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    #[test]
    fn a_page_asks_its_tool_for_the_function() {
        let arguments = CallDirection::Callees.arguments(&BinaryRef::Id(ID.into()), 0x1_4000_5384, 64);
        assert_eq!(CallDirection::Callees.tool(), "callees");
        assert_eq!(arguments["binary_id"], ID);
        assert_eq!(arguments["address"], "0x140005384");
        assert_eq!(arguments["offset"], 64);
        assert_eq!(arguments["limit"], PAGE);
    }

    #[test]
    fn callees_keep_functions_thunks_and_import_slots_apart() {
        // Shaped like `callees` of findstr's main.
        let reply = json!({
            "status": "partial",
            "next_offset": 32,
            "note": "The index is partial: a missing row is not evidence of absence.",
            "partial": ["reference_index"],
            "partial_reasons": {"reference_index": {"state": "incomplete", "reasons": [{"reason": "function_index_partial"}]}},
            "callees": [
                {"address": "0x140001948", "call_site_count": 17, "call_sites_listed": 8, "call_sites_truncated": true,
                 "call_sites": ["0x140005596", "0x1400055c4"], "via": "call"},
                {"address": "0x14000662e", "import_thunk": true, "library": "msvcrt.dll", "name": "memset",
                 "call_sites": ["0x1400053ea"], "via": "call"},
                {"slot_address": "0x1400083a8", "import": true, "library": "msvcrt.dll", "name": "exit",
                 "call_sites": ["0x1400059e9", "0x140005a29"], "via": "call_through_slot"},
                {"via": "call"}
            ]
        });
        let page = CallPage::parse(&reply, CallDirection::Callees).unwrap();
        assert_eq!(page.status, Status::Partial);
        assert_eq!(page.next_offset, Some(32));
        assert_eq!(page.partial_reasons, ["reference_index: incomplete; function_index_partial"]);
        assert_eq!(page.rows.len(), 3, "a row naming nothing is dropped");
        let [plain, thunk, slot] = page.rows.as_slice() else { unreachable!() };
        assert_eq!(plain.title(), "sub_140001948");
        assert_eq!(plain.call_site_count, 17, "truncated sites keep the full count");
        assert_eq!(plain.call_sites.len(), 2);
        assert!(plain.navigable && !plain.import);
        assert!(thunk.navigable && thunk.import, "a thunk is code");
        assert_eq!(slot.address, Some(0x1_4000_83a8));
        assert!(!slot.navigable, "an import slot is data");
        assert_eq!(slot.via_label(), "call through import");
        assert_eq!(slot.library.as_deref(), Some("msvcrt.dll"));
    }

    #[test]
    fn callers_answer_and_refusals() {
        let reply = json!({
            "status": "partial",
            "total": 1,
            "callers": [{"address": "0x140001140", "call_sites": ["0x14000127f"], "via": "call",
                         "annotation": {"name": "wmain\u{202e}"}}]
        });
        let page = CallPage::parse(&reply, CallDirection::Callers).unwrap();
        assert_eq!(page.total, Some(1));
        assert_eq!(page.rows[0].title(), r"wmain\u{202e}", "names are escaped");
        assert!(CallPage::parse(&reply, CallDirection::Callees).is_err(), "no callees key");
        let preparing = json!({"status": "preparing", "message": "Still preparing."});
        let page = CallPage::parse(&preparing, CallDirection::Callers).unwrap();
        assert_eq!(page.status, Status::Preparing);
        assert_eq!(page.message.as_deref(), Some("Still preparing."));
    }
}
