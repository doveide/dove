//! Cross-references (`xrefs`): every site that refers to a function,
//! import, global or string, with its kind and the function that holds it,
//! paged by `next_offset`.
//!
//! The rows are inferred from a bounded linear decode, so an empty answer
//! is inconclusive; the reply says so (`note`) and the view repeats it.

use serde_json::{Value, json};

use super::common::{BinaryRef, PREPARE_BUDGET_MS, Status, hex, page_number, parse_address, partial_reasons, reply_message};
use super::text;

/// Rows a page: the engine's largest.
pub const PAGE: usize = 256;

/// What cross-references are asked for: an exact address (a function
/// entry, a global, a string) or a name (a function, import or symbol).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum XrefTarget {
    Address(u64),
    Name(String),
}

impl XrefTarget {
    /// The target as a header shows it: `0x…` or the name.
    pub fn label(&self) -> String {
        match self {
            XrefTarget::Address(address) => hex(*address),
            XrefTarget::Name(name) => text::label(name),
        }
    }

    pub fn address(&self) -> Option<u64> {
        match self {
            XrefTarget::Address(address) => Some(*address),
            XrefTarget::Name(_) => None,
        }
    }

    /// The arguments of one page. `full` detail adds each row's target and
    /// the data words that hold the address.
    pub fn arguments(&self, binary: &BinaryRef, offset: usize, limit: usize) -> Value {
        let mut arguments = json!({
            "offset": offset,
            "limit": limit.clamp(1, PAGE),
            "detail": "full",
            "budget_ms": PREPARE_BUDGET_MS,
        });
        binary.insert(&mut arguments);
        match self {
            XrefTarget::Address(address) => arguments["address"] = json!(hex(*address)),
            XrefTarget::Name(name) => arguments["name"] = json!(name),
        }
        arguments
    }
}

/// The kind of a reference, from the engine's `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum XrefKind {
    Call,
    Jump,
    /// A conditional branch that leaves the function.
    Branch,
    /// An entry of a jump table.
    Table,
    /// A call or jump through an import slot.
    ImportCall,
    ImportJump,
    /// The address is taken (adr/adrp+add, lea): an offset.
    Offset,
    Read,
    Write,
    ReadWrite,
    /// An Objective-C message send of the method's selector.
    Message,
    /// A data word that holds the address (a pointer in a table).
    Pointer,
    Other(String),
}

impl XrefKind {
    pub fn parse(kind: &str) -> XrefKind {
        match kind {
            "call" => XrefKind::Call,
            "jump" | "tail_jump" => XrefKind::Jump,
            "conditional_branch" => XrefKind::Branch,
            "jump_table" => XrefKind::Table,
            "import_call" | "call_through_slot" => XrefKind::ImportCall,
            "import_jump" | "jump_through_slot" => XrefKind::ImportJump,
            "data_address" => XrefKind::Offset,
            "data_read" => XrefKind::Read,
            "data_write" => XrefKind::Write,
            "data_read_write" => XrefKind::ReadWrite,
            "objc_message_send" | "message_send" => XrefKind::Message,
            "data_word" | "pointer" => XrefKind::Pointer,
            other => XrefKind::Other(text::label(other)),
        }
    }

    /// The short word of the Kind column.
    pub fn label(&self) -> String {
        match self {
            XrefKind::Call | XrefKind::ImportCall => "call".into(),
            XrefKind::Jump | XrefKind::ImportJump => "jump".into(),
            XrefKind::Branch => "branch".into(),
            XrefKind::Table => "table".into(),
            XrefKind::Offset => "offset".into(),
            XrefKind::Read => "read".into(),
            XrefKind::Write => "write".into(),
            XrefKind::ReadWrite => "read/write".into(),
            XrefKind::Message => "message".into(),
            XrefKind::Pointer => "pointer".into(),
            XrefKind::Other(kind) => kind.replace('_', " "),
        }
    }

    /// What the kind means, for a tooltip.
    pub fn describe(&self) -> &'static str {
        match self {
            XrefKind::Call => "A direct call",
            XrefKind::Jump => "A direct jump (a tail call when it leaves the function)",
            XrefKind::Branch => "A conditional branch that leaves the function",
            XrefKind::Table => "An entry of a jump table",
            XrefKind::ImportCall => "A call through an import slot",
            XrefKind::ImportJump => "A jump through an import slot",
            XrefKind::Offset => "The address is taken (adr, adrp+add, lea)",
            XrefKind::Read => "A load from the address",
            XrefKind::Write => "A store to the address",
            XrefKind::ReadWrite => "A load and a store",
            XrefKind::Message => "An Objective-C message send of this method's selector",
            XrefKind::Pointer => "A data word holds the address",
            XrefKind::Other(_) => "A reference",
        }
    }

    /// The site is an instruction (not a data word).
    pub fn is_code(&self) -> bool {
        !matches!(self, XrefKind::Pointer)
    }
}

/// One reference: where it is, what kind, and the function that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrefRow {
    pub kind: XrefKind,
    /// The instruction (or data word) that refers to the target. Observed
    /// bytes; that they refer to it is inferred.
    pub site: Option<u64>,
    /// The address it refers to (an import's slot or thunk, or the target).
    pub target: Option<u64>,
    /// The function that holds the site (inferred).
    pub function: Option<u64>,
    /// A saved name of that function, or the engine's.
    pub function_name: Option<String>,
    /// The name is a saved annotation.
    pub annotated: bool,
    /// For a data word: its section and how it was found.
    pub section: Option<String>,
    pub evidence: Option<String>,
    pub confidence: Option<String>,
}

impl XrefRow {
    fn parse(row: &Value) -> XrefRow {
        let function = &row["function"];
        let annotated = function["annotation"]["name"].as_str();
        XrefRow {
            kind: XrefKind::parse(row["kind"].as_str().unwrap_or("reference")),
            site: parse_address(&row["source"]),
            target: parse_address(&row["target"]),
            function: parse_address(&function["address"]),
            function_name: annotated.or_else(|| function["name"].as_str()).map(text::label),
            annotated: annotated.is_some(),
            section: None,
            evidence: None,
            confidence: row["confidence"].as_str().map(text::label),
        }
    }

    /// A data word that holds the target (`data_references`).
    fn parse_data_word(row: &Value) -> Option<XrefRow> {
        Some(XrefRow {
            kind: XrefKind::Pointer,
            site: Some(parse_address(&row["address"])?),
            target: None,
            function: None,
            function_name: None,
            annotated: false,
            section: row["section"].as_str().map(text::label),
            evidence: row["evidence"].as_str().map(text::label),
            confidence: None,
        })
    }

    /// The function column: its name, `sub_<start>`, or nothing for data.
    pub fn function_label(&self) -> Option<String> {
        self.function_name.clone().or_else(|| self.function.map(|start| format!("sub_{start:x}")))
    }
}

/// One page of `xrefs`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct XrefPage {
    pub status: Status,
    pub rows: Vec<XrefRow>,
    /// References over every page (instruction sites; data words are extra).
    pub total: Option<usize>,
    /// Counts by kind over every page, in kind order.
    pub by_kind: Vec<(XrefKind, usize)>,
    pub next_offset: Option<usize>,
    /// The engine's word on what the rows mean (an empty answer is
    /// inconclusive, the index is partial).
    pub note: Option<String>,
    /// Why there is no answer (`not_found`, `unsupported`, `preparing`).
    pub message: Option<String>,
    /// The name the engine resolved the target to.
    pub subject: Option<String>,
    /// The function the target is the start of, when it is one.
    pub subject_function: Option<u64>,
    pub partial_reasons: Vec<String>,
}

impl XrefPage {
    pub fn parse(reply: &Value) -> Result<XrefPage, String> {
        let status = Status::parse(&reply["status"]);
        let Some(rows) = reply["references"].as_array() else {
            if !status.has_answer() {
                return Ok(XrefPage {
                    message: Some(reply_message(reply, "Dove found nothing to look up.")),
                    status,
                    ..XrefPage::default()
                });
            }
            return Err(reply_message(reply, "The reply has no references."));
        };
        let mut rows: Vec<XrefRow> = rows.iter().map(XrefRow::parse).collect();
        rows.extend(reply["data_references"].as_array().into_iter().flatten().filter_map(XrefRow::parse_data_word));
        let mut by_kind: Vec<(XrefKind, usize)> = reply["by_kind"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(kind, count)| Some((XrefKind::parse(kind), page_number(count)?)))
            .collect();
        by_kind.sort();
        if let Some(words) = page_number(&reply["data_references_total"]).filter(|&n| n > 0) {
            by_kind.push((XrefKind::Pointer, words));
        }
        let subject = &reply["subject"];
        Ok(XrefPage {
            status,
            rows,
            total: page_number(&reply["total"]),
            by_kind,
            next_offset: page_number(&reply["next_offset"]),
            note: reply["note"].as_str().map(text::document),
            message: reply["message"].as_str().map(text::label),
            subject: subject["name"].as_str().or_else(|| subject["function"]["name"].as_str()).map(text::label),
            subject_function: parse_address(&subject["function"]["address"]),
            partial_reasons: partial_reasons(reply),
        })
    }
}

/// `rows` grouped by their kind's label (a call and a call through an
/// import are both calls): groups in kind order, each with the indexes of
/// its rows in page order.
pub fn groups(rows: &[XrefRow]) -> Vec<(String, Vec<usize>)> {
    let mut kinds: Vec<&XrefKind> = rows.iter().map(|row| &row.kind).collect();
    kinds.sort();
    kinds.dedup();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for kind in kinds {
        let label = kind.label();
        if groups.iter().all(|(seen, _)| *seen != label) {
            groups.push((label, Vec::new()));
        }
    }
    for (index, row) in rows.iter().enumerate() {
        let label = row.kind.label();
        if let Some((_, members)) = groups.iter_mut().find(|(seen, _)| *seen == label) {
            members.push(index);
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    #[test]
    fn arguments_name_the_target_and_page() {
        let binary = BinaryRef::Id(ID.into());
        let arguments = XrefTarget::Address(0x1000).arguments(&binary, 256, 999);
        assert_eq!(arguments["address"], "0x1000");
        assert_eq!(arguments["binary_id"], ID);
        assert_eq!(arguments["offset"], 256);
        assert_eq!(arguments["limit"], PAGE);
        let arguments = XrefTarget::Name("strcoll".into()).arguments(&binary, 0, 4);
        assert_eq!(arguments["name"], "strcoll");
        assert!(arguments.get("address").is_none());
    }

    #[test]
    fn a_string_reference_names_its_site_and_function() {
        // `xrefs` of a string in findstr's .rdata.
        let reply = json!({
            "status": "partial",
            "by_kind": {"data_address": 1},
            "partial": ["reference_index"],
            "partial_reasons": {"reference_index": {"state": "incomplete", "reasons": [{"reason": "function_index_partial"}]}},
            "references": [{"function": {"address": "0x140005384"}, "kind": "data_address",
                            "source": "0x140005566", "target": "0x140008740"}],
            "subject": {"address_match": "none", "targets": [{"address": "0x140008740", "kind": "data"}]},
            "total": 1
        });
        let page = XrefPage::parse(&reply).unwrap();
        assert_eq!(page.status, Status::Partial);
        assert_eq!(page.total, Some(1));
        assert_eq!(page.by_kind, [(XrefKind::Offset, 1)]);
        assert_eq!(page.subject_function, None);
        let row = &page.rows[0];
        assert_eq!(row.kind.label(), "offset");
        assert_eq!(row.site, Some(0x1_4000_5566));
        assert_eq!(row.target, Some(0x1_4000_8740));
        assert_eq!(row.function_label().as_deref(), Some("sub_140005384"));
        assert_eq!(page.partial_reasons.len(), 1);
    }

    #[test]
    fn groups_merge_kinds_with_one_label() {
        let reply = json!({
            "status": "complete",
            "references": [
                {"kind": "data_read", "source": "0x10", "function": {"address": "0x1", "name": "a"}},
                {"kind": "call", "source": "0x20", "function": {"address": "0x2", "annotation": {"name": "b"}}},
                {"kind": "call_through_slot", "source": "0x30"},
                {"kind": "data_read", "source": "0x40"}
            ],
            "data_references_total": 1,
            "data_references": [{"address": "0x50", "section": ".rdata", "evidence": "relocation"}],
            "subject": {"function": {"address": "0x100", "name": "target"}}
        });
        let page = XrefPage::parse(&reply).unwrap();
        assert_eq!(page.subject.as_deref(), Some("target"));
        assert_eq!(page.subject_function, Some(0x100));
        assert!(page.rows[1].annotated);
        let groups: Vec<(String, Vec<Option<u64>>)> = groups(&page.rows)
            .into_iter()
            .map(|(label, members)| (label, members.iter().map(|&index| page.rows[index].site).collect()))
            .collect();
        assert_eq!(
            groups,
            [
                ("call".to_owned(), vec![Some(0x20), Some(0x30)]),
                ("read".to_owned(), vec![Some(0x10), Some(0x40)]),
                ("pointer".to_owned(), vec![Some(0x50)]),
            ]
        );
        assert_eq!(page.by_kind, [(XrefKind::Pointer, 1)]);
    }

    #[test]
    fn refusals_are_answers_with_a_message_and_failures_are_errors() {
        let page = XrefPage::parse(&json!({"status": "not_found", "message": "No indexed name matches."})).unwrap();
        assert_eq!(page.status, Status::NotFound);
        assert_eq!(page.message.as_deref(), Some("No indexed name matches."));
        assert!(page.rows.is_empty());
        assert_eq!(XrefPage::parse(&json!({"status": "complete", "message": "boom"})).unwrap_err(), "boom");
    }

    #[test]
    fn kinds_have_short_labels() {
        for (wire, label) in [
            ("call", "call"),
            ("tail_jump", "jump"),
            ("data_write", "write"),
            ("data_read_write", "read/write"),
            ("conditional_branch", "branch"),
            ("jump_through_slot", "jump"),
            ("something_new", "something new"),
        ] {
            assert_eq!(XrefKind::parse(wire).label(), label, "{wire}");
        }
    }
}
