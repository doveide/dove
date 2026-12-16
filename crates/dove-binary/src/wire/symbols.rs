//! A binary's imports and exports, for the function list's Imports and
//! Exports kinds: `read_pe_imports` and `read_pe_exports` for PE images,
//! `read_symbols` (view `imports` or `exports`) for ELF and Mach-O.
//!
//! Every row is read from a table of the file (observed). A PE import's
//! address is its import address table slot (the image base plus the
//! slot's RVA); an ELF import's is its first relocation slot; an export's
//! is its target.

use serde_json::{Value, json};

use super::common::{Status, page_number, parse_address};
use super::text;

/// Rows a page: the largest page each tool takes (`read_symbols` 256, the
/// PE table readers 64).
pub const PAGE: usize = 256;
const PE_PAGE: usize = 64;

/// Which table a list reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Table {
    Imports,
    Exports,
}

/// The tool that reads `table` of a file in `format` ("PE", "ELF",
/// "Mach-O", as the import names it); `None` for a format without one.
pub fn tool(format: &str, table: Table) -> Option<&'static str> {
    match (format, table) {
        ("PE", Table::Imports) => Some("read_pe_imports"),
        ("PE", Table::Exports) => Some("read_pe_exports"),
        ("ELF" | "Mach-O", _) => Some("read_symbols"),
        _ => None,
    }
}

/// The arguments of the page at `offset` of `table` through `tool`.
pub fn arguments(tool: &str, table: Table, binary_id: &str, offset: usize) -> Value {
    let limit = if tool == "read_symbols" { PAGE } else { PE_PAGE };
    let mut arguments = json!({ "binary_id": binary_id, "offset": offset, "limit": limit });
    if tool == "read_symbols" {
        arguments["view"] = json!(match table {
            Table::Imports => "imports",
            Table::Exports => "exports",
        });
    }
    arguments
}

/// One import or export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRow {
    /// The name as a label; an ordinal-only entry reads `#<ordinal>`.
    pub name: String,
    pub address: Option<u64>,
    /// The library an import comes from, or a forwarder's target.
    pub library: Option<String>,
}

/// One page of imports or exports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolPage {
    pub status: Status,
    pub rows: Vec<SymbolRow>,
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
}

impl SymbolPage {
    /// Read a page of `tool`; `image_base` turns a PE slot's RVA into its
    /// address.
    pub fn parse(tool: &str, reply: &Value, image_base: Option<u64>) -> Result<SymbolPage, String> {
        let status = Status::parse(&reply["status"]);
        let key = if tool == "read_symbols" { "symbols" } else { "records" };
        let Some(rows) = reply[key].as_array() else {
            if status.has_answer() {
                return Err(super::common::reply_message(reply, "The table returned no rows."));
            }
            return Ok(SymbolPage { status, ..SymbolPage::default() });
        };
        let rows = rows
            .iter()
            .map(|row| match tool {
                "read_symbols" => symbol_row(row),
                "read_pe_imports" => import_row(row, image_base),
                _ => export_row(row),
            })
            .collect();
        Ok(SymbolPage { status, rows, total: page_number(&reply["total"]), next_offset: page_number(&reply["next_offset"]) })
    }
}

/// A text field that is a string or `{text, file_offset}`.
fn field_text(value: &Value) -> Option<&str> {
    value.as_str().or_else(|| value["text"].as_str())
}

fn ordinal_name(row: &Value) -> String {
    match row["ordinal"].as_u64() {
        Some(ordinal) => format!("#{ordinal}"),
        None => "(unnamed)".to_owned(),
    }
}

fn import_row(row: &Value, image_base: Option<u64>) -> SymbolRow {
    let name = field_text(&row["name"]).map_or_else(|| ordinal_name(row), text::label);
    let address = row["iat_rva"].as_u64().zip(image_base).map(|(rva, base)| base + rva);
    SymbolRow { name, address, library: field_text(&row["library"]).map(text::label) }
}

fn export_row(row: &Value) -> SymbolRow {
    let name = field_text(&row["name"]).map_or_else(|| ordinal_name(row), text::label);
    SymbolRow { name, address: parse_address(&row["target_address"]), library: field_text(&row["forwarder"]).map(text::label) }
}

fn symbol_row(row: &Value) -> SymbolRow {
    let name = row["demangled"].as_str().or_else(|| row["name"].as_str()).map_or_else(|| "(unnamed)".to_owned(), text::label);
    let address =
        parse_address(&row["address"]).or_else(|| row["slots"].as_array()?.first().and_then(|slot| parse_address(&slot["address"])));
    SymbolRow { name, address, library: row["library"].as_str().map(text::label) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pe_imports_name_their_slot() {
        let reply = json!({"status": "complete", "next_offset": 20, "records": [
            {"iat_rva": 33680, "library": {"text": "libc.dll"}, "name": {"text": "split_path"}, "ordinal": null},
            {"iat_rva": 33688, "library": {"text": "libc.dll"}, "name": null, "ordinal": 12},
        ]});
        let page = SymbolPage::parse("read_pe_imports", &reply, Some(0x1_4000_0000)).unwrap();
        assert_eq!(page.rows[0], SymbolRow { name: "split_path".into(), address: Some(0x1_4000_8390), library: Some("libc.dll".into()) });
        assert_eq!(page.rows[1].name, "#12");
        assert_eq!(page.next_offset, Some(20));
    }

    #[test]
    fn exports_and_symbols_read_their_addresses() {
        let exports = json!({"status": "complete", "records": [{"name": "DllMain", "target_address": "0x180001000"}]});
        let page = SymbolPage::parse("read_pe_exports", &exports, None).unwrap();
        assert_eq!(page.rows[0].address, Some(0x1_8000_1000));
        let symbols = json!({"status": "complete", "total": 1, "symbols": [
            {"name": "_Z3foov", "demangled": "foo()", "slots": [{"address": "0x4010"}]}]});
        let page = SymbolPage::parse("read_symbols", &symbols, None).unwrap();
        assert_eq!((page.rows[0].name.as_str(), page.rows[0].address, page.total), ("foo()", Some(0x4010), Some(1)));
        assert_eq!(tool("PE", Table::Exports), Some("read_pe_exports"));
        assert_eq!(arguments("read_symbols", Table::Imports, "x", 0)["view"], "imports");
        assert_eq!(arguments("read_pe_imports", Table::Imports, "x", 0)["limit"], 64, "the PE readers' largest page");
        assert_eq!(tool("APK", Table::Imports), None);
    }
}
