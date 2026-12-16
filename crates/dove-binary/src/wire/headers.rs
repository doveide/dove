//! What a quick header read says of a file, for the card Files shows
//! before anything analyses it: its sections (`inspect_artifact`), its
//! imports and exports (`read_pe_imports` / `read_pe_exports` for a PE,
//! `read_symbols` for ELF and Mach-O, whose pages count their rows) and
//! the PDB its CodeView record names. None of these tools analyses code.

use std::collections::BTreeSet;

use serde_json::Value;

use super::text;

/// The most rows one page of a PE table holds (Zword's inspect page).
pub const PE_PAGE: usize = 64;
/// The most pages of a PE table read for a count: past them the count says
/// "or more".
pub const MAX_PAGES: usize = 64;

/// The sections and debug record `inspect_artifact` reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Headers {
    /// Section (or segment) names in file order, as labels.
    pub sections: Vec<String>,
    /// How many there are, when the reply counts them (a page may hold
    /// fewer).
    pub sections_total: Option<usize>,
    /// The PDB a PE's CodeView record names, and whether it is here.
    pub pdb: Option<Pdb>,
}

/// The PDB a PE names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pdb {
    /// Its file name ("app.pdb").
    pub name: String,
    pub state: PdbState,
}

/// Whether the PDB a PE names was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdbState {
    /// Found next to it (or in a symbol folder), and it is this build's.
    Here,
    /// A PDB of that name, from another build.
    Mismatched,
    NotHere,
}

/// Parse an `inspect_artifact` reply (with `include_headers`).
pub fn parse_inspect(reply: &Value) -> Headers {
    let observed = &reply["observed"];
    // A PE's section table; other formats' segments.
    let rows = observed["pe_header"]["sections"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .or_else(|| observed["image"]["segments"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let sections: Vec<String> = rows.iter().filter_map(|row| row["name"].as_str()).map(text::label).collect();
    let sections_total = reply["segments_page"]["total"].as_u64().and_then(|total| usize::try_from(total).ok()).filter(|_| {
        // The page counts the image's segments; a PE lists its sections.
        observed["pe_header"]["sections"].as_array().is_none_or(Vec::is_empty)
    });
    let pdb = reply["pdb"]["path_basename"].as_str().or_else(|| reply["pdb"]["codeview_path"].as_str()).map(|name| Pdb {
        name: text::label(name),
        state: match reply["pdb"]["state"].as_str() {
            Some("matched" | "loaded") => PdbState::Here,
            Some("found_mismatched") => PdbState::Mismatched,
            _ => PdbState::NotHere,
        },
    });
    Headers { sections, sections_total, pdb }
}

/// A PE's imports, counted page by page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportTally {
    pub functions: usize,
    libraries: BTreeSet<String>,
    /// More pages were left unread.
    pub more: bool,
}

impl ImportTally {
    /// Count a `read_pe_imports` page; the offset of the next page, if any.
    pub fn add_page(&mut self, reply: &Value) -> Option<usize> {
        for row in reply["records"].as_array().map(Vec::as_slice).unwrap_or_default() {
            self.functions += 1;
            if let Some(library) = row["library"]["text"].as_str() {
                self.libraries.insert(library.to_ascii_lowercase());
            }
        }
        next_offset(reply)
    }

    /// How many libraries the imports come from.
    pub fn libraries(&self) -> usize {
        self.libraries.len()
    }
}

/// The rows of a `read_pe_exports` page.
pub fn page_rows(reply: &Value) -> usize {
    reply["records"].as_array().map_or(0, Vec::len)
}

/// The next page's offset.
pub fn next_offset(reply: &Value) -> Option<usize> {
    reply["next_offset"].as_u64().and_then(|offset| usize::try_from(offset).ok())
}

/// The rows a `read_symbols` view holds in all (its `total`), `None` when
/// the format has no symbol table Zword reads that way.
pub fn symbols_total(reply: &Value) -> Option<usize> {
    reply["total"].as_u64().and_then(|total| usize::try_from(total).ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_pe_lists_its_sections_and_the_pdb_it_names() {
        let reply = json!({
            "observed": {
                "image": { "segments": [{ "name": ".text" }] },
                "pe_header": { "sections": [{ "name": ".text" }, { "name": ".rdata" }, { "name": ".data" }] },
            },
            "segments_page": { "total": 1 },
            "pdb": { "state": "not_found", "path_basename": "app.pdb", "codeview_path": "app.pdb" },
        });
        let headers = parse_inspect(&reply);
        assert_eq!(headers.sections, [".text", ".rdata", ".data"]);
        assert_eq!(headers.sections_total, None);
        assert_eq!(headers.pdb, Some(Pdb { name: "app.pdb".into(), state: PdbState::NotHere }));
    }

    #[test]
    fn an_elf_lists_its_segments_with_their_total() {
        let reply = json!({
            "observed": { "image": { "segments": [{ "name": ".text" }, { "name": "\u{202e}evil" }] } },
            "segments_page": { "total": 9 },
        });
        let headers = parse_inspect(&reply);
        assert_eq!(headers.sections.len(), 2);
        assert!(!headers.sections[1].contains('\u{202e}'), "a name can't reorder the line");
        assert_eq!(headers.sections_total, Some(9));
        assert_eq!(headers.pdb, None);
    }

    #[test]
    fn imports_count_functions_and_distinct_libraries_across_pages() {
        let mut tally = ImportTally::default();
        let first = json!({
            "records": [
                { "library": { "text": "KERNEL32.dll" } },
                { "library": { "text": "kernel32.dll" } },
                { "library": { "text": "USER32.dll" } },
            ],
            "next_offset": 3,
        });
        assert_eq!(tally.add_page(&first), Some(3));
        assert_eq!(tally.add_page(&json!({ "records": [{ "library": { "text": "GDI32.dll" } }], "next_offset": null })), None);
        assert_eq!((tally.functions, tally.libraries()), (4, 3));
    }
}
