//! `list_functions`: every function of a binary in address order, paged.
//!
//! A row's start, extent and name each come from a table of the file
//! (observed) or from code discovery (inferred); the row says which, so a
//! list can mark what is inferred.

use serde_json::{Value, json};

use super::common::{BinaryRef, Preparing, Status, page_number, parse_address, partial_reasons, string_list, valid_binary_id};
use super::text;

/// `list_functions` arguments.
#[derive(Debug, Clone)]
pub struct ListFunctions {
    pub binary: BinaryRef,
    pub offset: usize,
    pub limit: usize,
    pub budget_ms: u64,
}

impl ListFunctions {
    /// Largest page the tool accepts.
    pub const MAX_LIMIT: usize = 256;
    /// Rows a list keeps for one binary. The engine's total is kept as is.
    pub const MAX_ROWS: usize = 1024 * Self::MAX_LIMIT;
    /// JSON reply bound for a full page (256 rows are about 48 KB; names
    /// can make them longer).
    pub const REPLY_BYTES: usize = 192 * 1024;

    /// Why a list longer than [`Self::MAX_ROWS`] stops there.
    pub fn limit_message() -> String {
        format!("The list shows the first {} functions in address order.", Self::MAX_ROWS)
    }

    pub fn arguments(&self) -> Value {
        let mut arguments = json!({
            "offset": self.offset,
            "limit": self.limit.clamp(1, Self::MAX_LIMIT),
            "max_reply_bytes": Self::REPLY_BYTES,
            "budget_ms": self.budget_ms,
            "name_sources": true,
        });
        self.binary.insert(&mut arguments);
        arguments
    }
}

/// One function row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FunctionRow {
    pub address: u64,
    /// The name as the file spells it, exact (for copying and the filter).
    pub name: Option<String>,
    /// A name saved in the store's annotations.
    pub annotated_name: Option<String>,
    /// The name the engine shows (`name_sources`), as a label.
    pub shown_name: Option<String>,
    /// Where the shown name comes from (`symbol`, `import_thunk`, ...).
    pub name_source: Option<String>,
    /// `observed` or `inferred`, for the shown name.
    pub name_basis: Option<String>,
    pub size: Option<u64>,
    /// Where the start comes from: `symbol_table`, `runtime_table`,
    /// `image_entry`, `inferred`, ...
    pub confidence: Option<String>,
    /// Tables of the file that name the start.
    pub named_by: Vec<String>,
    /// Set when the name is inferred, with its source.
    pub name_inferred_from: Option<String>,
    pub import_thunk: bool,
    /// `declared` by the file, or `next_start` (inferred up to the next start).
    pub extent: Option<String>,
    /// What supports the start (`unwind_table`, `direct_call`, ...).
    pub evidence: Vec<String>,
    /// The engine's demangled name.
    pub demangled: Option<String>,
    /// The library an import thunk jumps into.
    pub library: Option<String>,
}

impl FunctionRow {
    pub fn parse(row: &Value) -> Option<FunctionRow> {
        let address = parse_address(&row["address"]).or_else(|| parse_address(&row["entry"]))?;
        let size = row["size"].as_u64().or_else(|| parse_address(&row["end"])?.checked_sub(address));
        Some(FunctionRow {
            address,
            name: row["name"].as_str().map(text::raw),
            annotated_name: row["annotation"]["name"].as_str().map(text::raw),
            shown_name: row["shown_name"].as_str().map(text::label),
            name_source: row["name_source"].as_str().map(text::label),
            name_basis: row["name_basis"].as_str().map(text::label),
            size,
            confidence: row["confidence"].as_str().or_else(|| row["source"].as_str()).map(text::label),
            named_by: string_list(&row["named_by"]),
            name_inferred_from: row["name_inferred_from"].as_str().map(text::label),
            import_thunk: row["import_thunk"].as_bool().unwrap_or(false),
            extent: row["extent"].as_str().map(text::label),
            evidence: string_list(&row["evidence"]),
            demangled: row["demangled"].as_str().map(text::label),
            library: row["library"].as_str().map(text::label),
        })
    }

    /// The name to show, by precedence: a saved name, the engine's shown
    /// name, its demangling, the file's name, then `sub_<address>`. Always a
    /// label (escaped, one line).
    pub fn display_name(&self) -> String {
        if let Some(name) = self.annotated_name.as_deref().filter(|name| !name.trim().is_empty()) {
            return text::label(name);
        }
        if let Some(shown) = self.shown_name.as_deref().filter(|name| !name.is_empty()) {
            return shown.to_owned();
        }
        if let Some(demangled) = self.demangled.as_deref().filter(|name| !name.is_empty()) {
            return demangled.to_owned();
        }
        match self.name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => text::label(name),
            None => format!("sub_{:x}", self.address),
        }
    }

    /// The function has a name of any source.
    pub fn is_named(&self) -> bool {
        // The engine's shown name of an unnamed function is its `sub_`
        // name, with `name_source` `none`.
        let shown = self.shown_name.as_ref().filter(|_| self.name_source.as_deref().is_some_and(|source| source != "none"));
        [self.annotated_name.as_ref(), shown, self.name.as_ref()].iter().any(|name| name.is_some_and(|name| !name.trim().is_empty()))
    }

    /// The function only jumps through an import (an import stub or PLT entry).
    pub fn is_thunk(&self) -> bool {
        self.import_thunk || self.evidence.iter().any(|evidence| evidence == "import_thunk")
    }

    /// The file exports the function: an export table names its start.
    pub fn is_export(&self) -> bool {
        const EXPORT: [&str; 4] = ["pe_export", "export", "export_trie", "dyld_exports"];
        self.named_by.iter().chain(&self.evidence).chain(self.name_source.as_ref()).any(|source| EXPORT.contains(&source.as_str()))
    }

    /// The name is read from a table of the file (observed), not inferred.
    pub fn name_is_observed(&self) -> bool {
        self.annotated_name.is_none()
            && self.name.is_some()
            && self.name_inferred_from.is_none()
            && self.name_basis.as_deref() != Some("inferred")
            && !self.import_thunk
    }

    /// The start comes from a table rather than code discovery.
    pub fn start_is_observed(&self) -> bool {
        matches!(self.confidence.as_deref(), Some("symbol_table" | "runtime_table" | "image_entry" | "symbol" | "export" | "pe_export"))
            || !self.named_by.is_empty()
    }

    /// What of the row is inferred, for its mark's tooltip: the start, the
    /// extent and the name, joined. `None` when all of it is read from the
    /// file.
    pub fn inferred(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.start_is_observed() {
            parts.push("start");
        }
        if self.extent.as_deref() != Some("declared") {
            parts.push("extent");
        }
        if self.name_inferred_from.is_some() || self.name_basis.as_deref() == Some("inferred") {
            parts.push("name");
        }
        if parts.is_empty() {
            return None;
        }
        let mut text = parts.join(", ");
        text[..1].make_ascii_uppercase();
        Some(format!("{text} inferred"))
    }
}

/// Which functions a list shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FunctionKind {
    #[default]
    All,
    /// Named functions that are not import thunks.
    Named,
    /// Import thunks.
    Imports,
    /// Functions without any name.
    Unnamed,
}

impl FunctionKind {
    pub const ALL: [FunctionKind; 4] = [FunctionKind::All, FunctionKind::Named, FunctionKind::Imports, FunctionKind::Unnamed];

    pub fn label(self) -> &'static str {
        match self {
            FunctionKind::All => "All",
            FunctionKind::Named => "Named",
            FunctionKind::Imports => "Imports",
            FunctionKind::Unnamed => "Unnamed",
        }
    }

    pub fn includes(self, row: &FunctionRow) -> bool {
        match self {
            FunctionKind::All => true,
            FunctionKind::Named => row.is_named() && !row.is_thunk(),
            FunctionKind::Imports => row.is_thunk(),
            FunctionKind::Unnamed => !row.is_named(),
        }
    }
}

/// One page of `list_functions`.
#[derive(Debug, Clone, Default)]
pub struct FunctionPage {
    pub status: Status,
    pub binary_id: Option<String>,
    pub rows: Vec<FunctionRow>,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    pub partial_reasons: Vec<String>,
    pub preparing: Option<Preparing>,
    pub message: Option<String>,
    /// Tables the index did not read (`index.not_read`).
    pub not_read: Vec<String>,
    /// Executable bytes no discovery reached (`index.unexplored_bytes`).
    pub unexplored_bytes: Option<u64>,
}

impl FunctionPage {
    pub fn parse(reply: &Value) -> FunctionPage {
        let status = Status::parse(&reply["status"]);
        let mut page = FunctionPage {
            preparing: (status == Status::Preparing).then(|| Preparing::parse(reply)),
            status,
            binary_id: reply["binary_id"].as_str().or_else(|| reply["resolved_input"]["binary_id"].as_str()).map(str::to_owned),
            rows: Vec::new(),
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            partial_reasons: partial_reasons(reply),
            message: reply["message"].as_str().map(text::label),
            not_read: string_list(&reply["index"]["not_read"]),
            unexplored_bytes: reply["index"]["unexplored_bytes"].as_u64(),
        };
        if page.status.has_answer()
            && let Err(reason) = page.read_rows(reply)
        {
            page.status = Status::Failed;
            page.message = Some(reason.into());
            page.rows.clear();
            page.next_offset = None;
        }
        page
    }

    fn read_rows(&mut self, reply: &Value) -> Result<(), &'static str> {
        if self.status == Status::Missing {
            return Err("Missing function list status.");
        }
        let rows = reply.get("functions").unwrap_or(&reply["rows"]).as_array().ok_or("Missing function rows.")?;
        if rows.len() > ListFunctions::MAX_LIMIT {
            return Err("Too many rows in a function page.");
        }
        for row in rows {
            let row = FunctionRow::parse(row).ok_or("Invalid function address.")?;
            if self.rows.last().is_some_and(|last| last.address >= row.address) {
                return Err("Duplicate or out-of-order function address.");
            }
            self.rows.push(row);
        }
        let offset = page_number(&reply["offset"]).ok_or("Invalid function page offset.")?;
        let total = self.total.ok_or("Invalid function count.")?;
        let end = offset.checked_add(rows.len()).ok_or("Function page overflow.")?;
        if end > total
            || (end < total && (rows.is_empty() || self.next_offset != Some(end)))
            || (end == total && !reply["next_offset"].is_null())
        {
            return Err("Incomplete or inconsistent function page.");
        }
        Ok(())
    }

    /// A page checked before any of it is appended to the rows already
    /// loaded: it answers, belongs to `expected_id`, starts at `offset`,
    /// keeps the `total` of earlier pages and continues after
    /// `last_address`. A first page may name the image a container
    /// selected; every continuation must name that image.
    pub fn checked(
        reply: &Value,
        expected_id: &str,
        offset: usize,
        total: Option<usize>,
        last_address: Option<u64>,
    ) -> Result<FunctionPage, String> {
        let mut page = FunctionPage::parse(reply);
        if !page.status.has_answer() {
            return Err(page.message.clone().unwrap_or_else(|| format!("The function list is {}.", page.status.label())));
        }
        let Some(id) = page.binary_id.as_deref().filter(|id| valid_binary_id(id)) else {
            return Err("The function list names no valid binary.".into());
        };
        let selection = reply.get("image_selection").unwrap_or(&reply["resolved_input"]["image_selection"]);
        let selected =
            offset == 0 && selection["container_binary_id"].as_str() == Some(expected_id) && selection["binary_id"].as_str() == Some(id);
        if (id != expected_id && !selected) || reply["resolved_input"]["binary_id"].as_str().is_some_and(|resolved| resolved != id) {
            return Err("The function list belongs to a different binary.".into());
        }
        if page_number(&reply["offset"]) != Some(offset)
            || (total.is_some() && total != page.total)
            || last_address.zip(page.rows.first()).is_some_and(|(last, first)| first.address <= last)
        {
            return Err("The function list changed between pages.".into());
        }
        // The local bound applies only after the whole page is validated.
        if page.total.is_some_and(|count| count > ListFunctions::MAX_ROWS) && offset + page.rows.len() >= ListFunctions::MAX_ROWS {
            page.rows.truncate(ListFunctions::MAX_ROWS.saturating_sub(offset));
            page.status = Status::Partial;
            page.partial_reasons.insert(0, ListFunctions::limit_message());
            page.next_offset = None;
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> String {
        "8".repeat(64)
    }

    /// Rows shaped like a small test program's first page.
    fn page(offset: usize, total: usize, next: Option<usize>) -> Value {
        json!({
            "binary_id": id(), "status": "complete", "offset": offset, "total": total, "next_offset": next,
            "functions": [
                {"address": "0x140001010", "confidence": "runtime_table", "end": "0x1400010e3",
                 "evidence": ["unwind_table", "data_pointer"], "extent": "declared", "size": 211},
                {"address": "0x140001318", "confidence": "inferred", "end": "0x140001328", "evidence": ["import_thunk"],
                 "extent": "next_start", "import_thunk": true, "library": "libc.dll", "name": "handler_thunk",
                 "name_basis": "observed", "name_source": "import_thunk", "shown_name": "handler_thunk", "size": 16},
                {"address": "0x140001400", "confidence": "symbol_table", "extent": "declared", "end": "0x140001440",
                 "name": "main\u{202e}", "annotation": {"name": "parse_args"}},
            ]
        })
    }

    #[test]
    fn rows_read_names_sizes_and_what_is_inferred() {
        let page = FunctionPage::checked(&page(0, 3, None), &id(), 0, None, None).unwrap();
        let [table, thunk, symbol] = &page.rows[..] else { panic!("three rows") };
        assert_eq!(table.display_name(), "sub_140001010");
        assert_eq!(table.size, Some(211));
        assert_eq!(table.inferred(), None);
        assert!(FunctionKind::Unnamed.includes(table) && !FunctionKind::Named.includes(table));
        assert_eq!(thunk.display_name(), "handler_thunk");
        assert_eq!(thunk.inferred().as_deref(), Some("Start, extent inferred"));
        assert!(FunctionKind::Imports.includes(thunk) && !FunctionKind::Named.includes(thunk));
        // A saved name wins; the size comes from the end when the row has none.
        assert_eq!(symbol.display_name(), "parse_args");
        assert_eq!(symbol.size, Some(0x40));
        assert!(FunctionKind::Named.includes(symbol));
    }

    #[test]
    fn names_from_the_file_are_escaped_for_display_but_kept_exact() {
        let row = FunctionRow::parse(&json!({"address": "0x10", "name": "evil\u{202e}gnp.exe"})).unwrap();
        assert_eq!(row.display_name(), r"evil\u{202e}gnp.exe");
        assert_eq!(row.name.as_deref(), Some("evil\u{202e}gnp.exe"));
        assert_eq!(
            FunctionRow::parse(&json!({"address": "0x20", "name": "f", "name_basis": "inferred"})).unwrap().inferred().as_deref(),
            Some("Start, extent, name inferred")
        );
    }

    #[test]
    fn inconsistent_pages_fail_instead_of_showing_a_wrong_list() {
        // The page claims more rows than it holds without a continuation.
        assert_eq!(FunctionPage::parse(&page(0, 9, None)).status, Status::Failed);
        // Out of order.
        let mut reply = page(0, 3, None);
        reply["functions"].as_array_mut().unwrap().swap(0, 1);
        assert_eq!(FunctionPage::parse(&reply).message.as_deref(), Some("Duplicate or out-of-order function address."));
        // A continuation for a different binary, or after a changed list.
        assert!(FunctionPage::checked(&page(3, 6, None), &"f".repeat(64), 3, Some(6), None).is_err());
        assert!(FunctionPage::checked(&page(3, 6, None), &id(), 3, Some(7), None).is_err());
        assert!(FunctionPage::checked(&page(3, 6, None), &id(), 3, Some(6), Some(0x1_4000_2000)).is_err());
        assert!(FunctionPage::checked(&page(3, 6, None), &id(), 3, Some(6), Some(0x1_4000_1000)).is_ok());
        // Preparing is no answer yet.
        let preparing = json!({"status": "preparing", "preparing": {"progress": 0.5, "stage": "function_index"}});
        let parsed = FunctionPage::parse(&preparing);
        assert_eq!(parsed.preparing.unwrap().stage.as_deref(), Some("function_index"));
        assert!(FunctionPage::checked(&preparing, &id(), 0, None, None).is_err());
    }

    #[test]
    fn a_list_past_the_bound_keeps_the_total_and_is_partial() {
        let limit = ListFunctions::MAX_ROWS;
        let check = |total: usize, offset: usize, next: Option<usize>| {
            let reply = json!({
                "binary_id": id(), "status": "complete", "offset": offset, "total": total,
                "next_offset": next, "functions": [{"address":"0x10"},{"address":"0x20"}]
            });
            FunctionPage::checked(&reply, &id(), offset, Some(total), None)
        };
        let exact = check(limit, limit - 2, None).unwrap();
        assert_eq!(exact.status, Status::Complete);
        let over = check(limit + 1, limit - 1, None).unwrap();
        assert_eq!((over.total, over.rows.len(), over.status), (Some(limit + 1), 1, Status::Partial));
        assert_eq!(over.partial_reasons, [ListFunctions::limit_message()]);
        assert!(check(limit + 5, limit - 2, Some(limit)).unwrap().next_offset.is_none());
    }

    #[test]
    fn arguments_bound_the_page_and_ask_for_name_sources() {
        let arguments = ListFunctions { binary: BinaryRef::Id(id()), offset: 256, limit: 9999, budget_ms: 15_000 }.arguments();
        assert_eq!(arguments["limit"], 256);
        assert_eq!(arguments["offset"], 256);
        assert_eq!(arguments["binary_id"], id());
        assert_eq!(arguments["name_sources"], true);
        assert_eq!(arguments["max_reply_bytes"], ListFunctions::REPLY_BYTES);
    }
}
