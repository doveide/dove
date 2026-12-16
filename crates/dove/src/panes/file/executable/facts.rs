//! "Read from the file": what the card says beyond the first bytes, from a
//! quick header read by the Zword engine (in its workers, as everything
//! that parses a binary): the file is imported (which also gives its
//! SHA-256, the binary's ID), then its section table and CodeView record
//! (`inspect_artifact`) and its import and export tables (`read_pe_*`, or
//! `read_symbols` for ELF and Mach-O) are read. Nothing is decompiled or
//! swept: that waits for Open in Binary.

use std::path::Path;

use dove_binary::{
    Client, Engine,
    stage::{self, Staged},
    wire::{
        self,
        headers::{self, ImportTally, PdbState},
    },
};
use serde_json::{Value, json};

/// The card's facts beyond the first bytes, as it shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// "6 · .text .rdata .data …"
    pub sections: Option<String>,
    /// "412 from 23 DLLs", "None".
    pub imports: Option<String>,
    /// "None", "37".
    pub exports: Option<String>,
    /// "notepad.pdb · not on this computer", "None".
    pub debug: Option<String>,
    /// "9f2c…41d7".
    pub sha256: Option<String>,
}

/// How far the card's facts are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum FactsState {
    #[default]
    Idle,
    Reading,
    Ready(Facts),
    /// Why they could not be read.
    Failed(String),
}

/// Import `path` into `root`'s Zword server (a copy in the inbox when it is
/// outside the project) and read its facts.
pub(crate) async fn read(path: &Path, root: &Path) -> Result<Facts, String> {
    let engine = Engine::global();
    let staged: Option<Staged> = match path.starts_with(root) {
        true => None,
        false => Some(stage::stage(&engine.inbox(), path).map_err(|error| format!("Dove could not copy the file to read it: {error}"))?),
    };
    let read = staged.as_ref().map_or(path, Staged::path);
    let client = Client::connect(engine, Some(root)).await.map_err(|error| format!("{error:#}"))?;
    let call = async |tool: &str, arguments: Value| client.call(tool, arguments).await.map_err(|error| wire::text::label(&error.message()));
    let imported = call("import_artifact", json!({ "path": read.to_string_lossy() })).await?;
    let id = imported["binary_id"]
        .as_str()
        .filter(|id| wire::common::valid_binary_id(id))
        .ok_or_else(|| wire::common::reply_message(&imported, "Dove could not read this file"))?
        .to_owned();
    let inspect = call("inspect_artifact", json!({ "binary_id": id, "include_headers": true, "limit": headers::PE_PAGE })).await?;
    let kind = inspect["observed"]["kind"].as_str().unwrap_or_default().to_owned();
    let parsed = headers::parse_inspect(&inspect);
    let mut facts =
        Facts { sections: sections_label(&parsed.sections, parsed.sections_total), sha256: Some(sha_label(&id)), ..Facts::default() };
    if kind == "pe" {
        let mut tally = ImportTally::default();
        for tool in ["read_pe_imports", "read_pe_delay_imports"] {
            let mut offset = Some(0);
            for _ in 0..headers::MAX_PAGES {
                let Some(at) = offset else { break };
                let page = call(tool, json!({ "binary_id": id, "offset": at, "limit": headers::PE_PAGE })).await?;
                offset = tally.add_page(&page);
            }
            tally.more |= offset.is_some();
        }
        facts.imports = Some(imports_label(tally.functions, tally.libraries(), tally.more));
        let mut exports = 0;
        let mut offset = Some(0);
        for _ in 0..headers::MAX_PAGES {
            let Some(at) = offset else { break };
            let page = call("read_pe_exports", json!({ "binary_id": id, "offset": at, "limit": headers::PE_PAGE })).await?;
            exports += headers::page_rows(&page);
            offset = headers::next_offset(&page);
        }
        facts.exports = Some(count_label(exports, offset.is_some()));
        facts.debug = Some(match &parsed.pdb {
            Some(pdb) => format!(
                "{} · {}",
                pdb.name,
                match pdb.state {
                    PdbState::Here => "on this computer",
                    PdbState::Mismatched => "from another build",
                    PdbState::NotHere => "not on this computer",
                }
            ),
            None => "None".to_owned(),
        });
    } else if matches!(kind.as_str(), "elf" | "macho" | "mach_o") {
        let total = async |view: &str| -> Result<Option<usize>, String> {
            let page = call("read_symbols", json!({ "binary_id": id, "view": view, "limit": 1 })).await?;
            Ok(headers::symbols_total(&page))
        };
        facts.imports = total("imports").await?.map(symbols_label);
        facts.exports = total("exports").await?.map(symbols_label);
        let dwarf = parsed.sections.iter().any(|name| name == ".debug_info" || name == "__DWARF" || name == "__debug_info");
        facts.debug = Some(if dwarf { "DWARF in the file".to_owned() } else { "None".to_owned() });
    }
    drop(staged);
    Ok(facts)
}

/// "6 · .text .rdata .data …": the count, then the first three names.
pub(crate) fn sections_label(names: &[String], total: Option<usize>) -> Option<String> {
    let total = total.unwrap_or(names.len()).max(names.len());
    if total == 0 {
        return None;
    }
    let shown: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let more = if total > shown.len() { " …" } else { "" };
    Some(format!("{total} · {}{more}", shown.join(" ")))
}

/// "412 from 23 DLLs", "1 from 1 DLL", "None".
pub(crate) fn imports_label(functions: usize, libraries: usize, more: bool) -> String {
    if functions == 0 {
        return "None".to_owned();
    }
    let functions = if more { format!("{functions}+") } else { functions.to_string() };
    let libraries = if libraries == 1 { "1 DLL".to_owned() } else { format!("{libraries} DLLs") };
    format!("{functions} from {libraries}")
}

/// "None", "37", "4096+".
pub(crate) fn count_label(count: usize, more: bool) -> String {
    match (count, more) {
        (0, false) => "None".to_owned(),
        (count, true) => format!("{count}+"),
        (count, false) => count.to_string(),
    }
}

/// "None", "1 symbol", "212 symbols".
fn symbols_label(count: usize) -> String {
    match count {
        0 => "None".to_owned(),
        1 => "1 symbol".to_owned(),
        count => format!("{count} symbols"),
    }
}

/// "9f2c…41d7": a SHA-256's first and last four digits.
pub(crate) fn sha_label(sha: &str) -> String {
    match (sha.get(..4), sha.get(sha.len().saturating_sub(4)..)) {
        (Some(head), Some(tail)) if sha.len() > 8 => format!("{head}…{tail}"),
        _ => sha.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sections_show_the_count_and_three_names() {
        let names: Vec<String> = [".text", ".rdata", ".data", ".pdata", ".rsrc", ".reloc"].map(String::from).to_vec();
        assert_eq!(sections_label(&names, None).as_deref(), Some("6 · .text .rdata .data …"));
        assert_eq!(sections_label(&names[..2], None).as_deref(), Some("2 · .text .rdata"));
        // A page that holds some of them: the count is the table's.
        assert_eq!(sections_label(&names[..3], Some(12)).as_deref(), Some("12 · .text .rdata .data …"));
        assert_eq!(sections_label(&[], None), None);
    }

    #[test]
    fn imports_exports_and_the_hash_read_as_the_card_writes_them() {
        assert_eq!(imports_label(412, 23, false), "412 from 23 DLLs");
        assert_eq!(imports_label(3, 1, false), "3 from 1 DLL");
        assert_eq!(imports_label(0, 0, false), "None");
        assert_eq!(count_label(0, false), "None");
        assert_eq!(count_label(4096, true), "4096+");
        assert_eq!(sha_label("9f2c0000000000000000000000000000000000000000000000000000000041d7"), "9f2c…41d7");
    }
}
