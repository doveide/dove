//! What is in a file: its facts and segments (`inspect_artifact`), imports
//! and exports (`read_pe_imports`, `read_pe_exports`, `read_symbols`),
//! resources (`read_pe_resources`), how much of its code the analysis
//! covers (`function_coverage`), and the preparation of its indexes
//! (`prepare_binary`, `preparation_status`).
//!
//! Facts, segments and table rows are observed metadata read from the
//! file's own tables; function counts and coverage are inferred by the
//! analysis. Every field is optional, so an older engine gives plainer rows.

use serde_json::{Value, json};

use super::common::{BinaryRef, Status, hex, page_number, parse_address, partial_reasons, reply_message, string_list};
use super::text;

/// Rows of a `read_symbols` page (the engine takes at most 256).
pub const SYMBOL_PAGE: usize = 128;
/// Rows of a PE table page (the engine's PE readers take at most 64).
pub const PE_PAGE: usize = 64;
/// Segments a page of `inspect_artifact` (at most 64).
pub const SEGMENT_PAGE: usize = 64;
/// How long one preparation call or poll waits before it reports progress.
pub const POLL_BUDGET_MS: u64 = 1_000;

fn label(value: &Value) -> Option<String> {
    value.as_str().map(text::label)
}

/// Words of an engine identifier: `not_found` → `not found`.
fn words(identifier: &str) -> String {
    identifier.replace(['_', '-'], " ")
}

// ---- inspect_artifact ------------------------------------------------------

/// The arguments of `inspect_artifact`: the header fields (PDB, entry
/// points, resources) and the segment page at `offset`.
pub fn inspect_arguments(binary_id: &str, offset: usize) -> Value {
    json!({"binary_id": binary_id, "include_headers": true, "offset": offset, "limit": SEGMENT_PAGE})
}

/// A mapped segment (a PE section, an ELF or Mach-O segment).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Segment {
    pub name: String,
    pub address: Option<u64>,
    pub file_offset: Option<u64>,
    pub file_size: u64,
    pub memory_size: u64,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
}

impl Segment {
    /// `r-x` and the like.
    pub fn permissions(&self) -> String {
        let flag = |on, c| if on { c } else { '-' };
        [flag(self.readable, 'r'), flag(self.writable, 'w'), flag(self.executable, 'x')].iter().collect()
    }
}

/// An entry point the engine names: the image entry, and the user entry
/// (`main`) it infers from the runtime's start-up code.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryPoint {
    pub address: u64,
    pub name: Option<String>,
    /// `image_entry`, `user_entry`, …
    pub role: Option<String>,
    /// Why the engine believes it (inferred entries).
    pub evidence: Option<String>,
    pub confidence: Option<String>,
}

impl EntryPoint {
    /// The role in words: `Image entry`, `User entry`.
    pub fn role_label(&self) -> String {
        match self.role.as_deref() {
            Some("image_entry") => "Image entry".into(),
            Some("user_entry") => "User entry".into(),
            Some(role) => words(role),
            None => "Entry".into(),
        }
    }
}

/// The program database a PE names, and whether it was found.
#[derive(Debug, Clone, PartialEq)]
pub struct Pdb {
    /// `loaded`, `not_found`, `found_mismatched`, `skipped`, …
    pub state: String,
    /// The name the image's CodeView record gives.
    pub path: Option<String>,
    pub message: Option<String>,
    /// The identity the CodeView record states, which a PDB must match:
    /// its GUID (`3A948121-747C-…`) and age.
    pub guid: Option<String>,
    pub age: Option<u64>,
}

impl Pdb {
    /// The state in words.
    pub fn label(&self) -> String {
        match self.state.as_str() {
            "loaded" => "Loaded".into(),
            "not_found" => "Not found".into(),
            "found_mismatched" => "Found, does not match".into(),
            "found" => "Found, not loaded".into(),
            "skipped" => "Not loaded".into(),
            "unsupported" => "Not supported".into(),
            other => {
                let other = words(other);
                let mut chars = other.chars();
                chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
        }
    }
}

/// Which tables hold the imports and exports of a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolSource {
    /// `read_symbols` with view imports or exports (ELF and thin Mach-O).
    SymbolTable,
    /// `read_pe_imports` and `read_pe_exports`.
    Pe,
    /// No import or export reader for this format.
    Unsupported,
}

/// What turns a PE RVA into an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeImage {
    pub image_base: u64,
    /// Width of an import slot: 8 in PE32+, 4 in PE32.
    pub pointer_size: u64,
}

/// The file's facts and one page of its segments (`inspect_artifact`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub status: Status,
    pub format: Option<String>,
    pub architecture: Option<String>,
    pub entry: Option<u64>,
    pub image_base: Option<u64>,
    pub file_size: Option<u64>,
    /// `application`, `dll`, `driver`, … (PE, inferred from its header).
    pub role: Option<String>,
    /// The PE subsystem: `windows_cui`, `windows_gui`, …
    pub subsystem: Option<String>,
    /// `pe32` or `pe32+`.
    pub pe_magic: Option<String>,
    pub entry_points: Vec<EntryPoint>,
    pub segments: Vec<Segment>,
    pub segments_total: Option<usize>,
    pub next_offset: Option<usize>,
    pub pdb: Option<Pdb>,
    /// PE resources by type, as the header summary counts them.
    pub resources: Vec<(String, usize)>,
    pub resources_total: Option<usize>,
}

/// Counts by name, in the reply's order.
fn counts(value: &Value) -> Vec<(String, usize)> {
    value.as_object().into_iter().flatten().filter_map(|(name, count)| Some((text::label(name), page_number(count)?))).collect()
}

impl Summary {
    pub fn parse(reply: &Value) -> Result<Summary, String> {
        let observed = &reply["observed"];
        let image = &observed["image"];
        if !image.is_object() {
            return Err(reply_message(reply, "The reply does not describe the file."));
        }
        let segments = image["segments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|segment| Segment {
                name: label(&segment["name"]).unwrap_or_default(),
                address: parse_address(&segment["address"]),
                file_offset: segment["file_offset"].as_u64(),
                file_size: segment["file_size"].as_u64().unwrap_or(0),
                memory_size: segment["memory_size"].as_u64().unwrap_or(0),
                readable: segment["readable"].as_bool().unwrap_or(false),
                writable: segment["writable"].as_bool().unwrap_or(false),
                executable: segment["executable"].as_bool().unwrap_or(false),
            })
            .collect();
        let pe = &observed["pe_header"];
        let entry_points = pe["entry_points"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(EntryPoint {
                    address: parse_address(&entry["address"])?,
                    name: label(&entry["name"]),
                    role: label(&entry["role"]),
                    evidence: entry["evidence"].as_str().map(text::document),
                    confidence: label(&entry["confidence"]),
                })
            })
            .collect();
        let pdb = &reply["pdb"];
        let pdb = pdb["state"].as_str().map(|state| Pdb {
            state: text::label(state),
            path: label(&pdb["codeview_path"]).or_else(|| label(&pdb["path_basename"])),
            message: pdb["message"].as_str().map(text::document),
            guid: label(&pdb["guid"]),
            age: pdb["age"].as_u64(),
        });
        let page = &reply["segments_page"];
        Ok(Summary {
            status: Status::parse(&reply["status"]),
            format: label(&image["format"]),
            architecture: label(&image["architecture"]),
            entry: parse_address(&image["entry"]),
            image_base: parse_address(&image["image_base"]),
            file_size: pe["file_size"].as_u64().or_else(|| reply["size"].as_u64()),
            role: label(&pe["role"]["value"]),
            subsystem: label(&pe["optional"]["subsystem_name"]),
            pe_magic: label(&pe["optional"]["magic"]).or_else(|| label(&pe["magic"])),
            entry_points,
            segments,
            segments_total: page_number(&page["total"]),
            next_offset: page_number(&page["next_offset"]),
            pdb,
            resources: counts(&pe["resources"]["counts"]),
            resources_total: page_number(&pe["resources"]["total"]).or_else(|| page_number(&reply["resources"]["entries"])),
        })
    }

    pub fn symbol_source(&self) -> SymbolSource {
        match self.format.as_deref() {
            Some("pe") => SymbolSource::Pe,
            Some("elf" | "macho") => SymbolSource::SymbolTable,
            _ => SymbolSource::Unsupported,
        }
    }

    /// The PE image base and slot width; `None` for other formats.
    pub fn pe_image(&self) -> Option<PeImage> {
        if self.symbol_source() != SymbolSource::Pe {
            return None;
        }
        let pointer_size = match (self.pe_magic.as_deref(), self.architecture.as_deref()) {
            (Some("pe32+"), _) => 8,
            (Some("pe32"), _) | (_, Some("x86" | "arm")) => 4,
            _ => 8,
        };
        Some(PeImage { image_base: self.image_base?, pointer_size })
    }
}

// ---- imports and exports ---------------------------------------------------

/// One import or export.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SymbolRow {
    pub name: String,
    pub library: Option<String>,
    /// An address to open: an export's code, or the stub (else the slot)
    /// an import is bound into.
    pub address: Option<u64>,
    /// What `address` is, or for a row without one, why there is nothing
    /// to open (an RVA, a forwarder, an absolute value).
    pub detail: Option<String>,
    /// `weak_import`, `reexport`, `absolute`, …
    pub flags: Vec<String>,
    /// For a data slot (a PE import slot): open `address` as this many
    /// bytes rather than as code.
    pub bytes: Option<u64>,
    /// Where the row was read from, one line per table entry.
    pub sources: Vec<String>,
}

impl SymbolRow {
    /// `address` is code (not an import's data slot).
    pub fn is_code(&self) -> bool {
        self.address.is_some() && self.bytes.is_none()
    }
}

/// One page of imports or exports.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SymbolPage {
    pub status: Status,
    pub rows: Vec<SymbolRow>,
    pub next_offset: Option<usize>,
    /// The engine's diagnostics and notes.
    pub notes: Vec<String>,
    /// Name sources the engine does not read (a PDB, delay-load slots).
    pub not_read: Vec<String>,
}

/// The tool call for one page of imports or exports.
pub fn symbol_request(source: SymbolSource, binary_id: &str, exports: bool, offset: usize) -> Option<(&'static str, Value)> {
    match source {
        SymbolSource::SymbolTable => Some((
            "read_symbols",
            json!({"binary_id": binary_id, "view": if exports { "exports" } else { "imports" }, "offset": offset, "limit": SYMBOL_PAGE}),
        )),
        SymbolSource::Pe => Some((
            if exports { "read_pe_exports" } else { "read_pe_imports" },
            json!({"binary_id": binary_id, "offset": offset, "limit": PE_PAGE}),
        )),
        SymbolSource::Unsupported => None,
    }
}

fn parse_symbol(symbol: &Value) -> SymbolRow {
    let navigable = symbol["address_kind"].as_str() != Some("section_offset");
    let flags = string_list(&symbol["flags"]);
    let own = parse_address(&symbol["address"]).filter(|_| navigable);
    // Prefer the stub: it is code the import's callers branch to.
    let bindings: Vec<&Value> = symbol["bindings"].as_array().into_iter().flatten().collect();
    let slot = bindings
        .iter()
        .find(|binding| binding["kind"] == "stub")
        .or(bindings.first())
        .filter(|_| navigable)
        .and_then(|binding| Some((parse_address(&binding["address"])?, label(&binding["kind"]).unwrap_or_else(|| "slot".into()))));
    let kind = label(&symbol["kind"]);
    let reexport = symbol["reexport"].is_object();
    let (address, detail) = if flags.iter().any(|flag| flag == "absolute") {
        let value = parse_address(&symbol["absolute_value"]).map_or_else(|| "absolute".into(), |value| format!("= {}", hex(value)));
        (None, Some(value))
    } else if reexport && own.is_none() {
        (None, Some("re-export".into()))
    } else if let Some(address) = own {
        (Some(address), kind)
    } else if let Some((address, kind)) = slot {
        (Some(address), Some(words(&kind)))
    } else {
        (None, kind)
    };
    SymbolRow {
        name: symbol["demangled"].as_str().or(symbol["name"].as_str()).map(text::label).unwrap_or_default(),
        library: label(&symbol["library"]),
        address,
        detail,
        flags,
        bytes: None,
        sources: Vec::new(),
    }
}

fn parse_pe_record(record: &Value, exports: bool, image: Option<PeImage>) -> SymbolRow {
    let ordinal = record["ordinal"].as_u64();
    let mut row = SymbolRow {
        name: record["name"]["text"].as_str().map(text::label).or_else(|| ordinal.map(|n| format!("#{n}"))).unwrap_or_default(),
        library: label(&record["library"]["text"]),
        ..SymbolRow::default()
    };
    if !exports {
        let rva = record["iat_rva"].as_u64();
        if let Some(rva) = rva {
            let mut source = format!("Import slot RVA 0x{rva:x}");
            if let Some(hint) = record["hint"].as_u64() {
                source.push_str(&format!(", hint {hint}"));
            }
            if let Some(ordinal) = ordinal {
                source.push_str(&format!(", ordinal {ordinal}"));
            }
            row.sources.push(source);
        }
        match (rva, image) {
            (Some(rva), Some(image)) => {
                row.address = image.image_base.checked_add(rva);
                row.bytes = Some(image.pointer_size);
                row.detail = Some("import slot".into());
            }
            (Some(rva), None) => row.detail = Some(format!("RVA 0x{rva:x}")),
            (None, _) => {}
        }
    } else if let Some(forwarder) = record["forwarder"]["text"].as_str() {
        row.detail = Some(format!("forwarded to {}", text::label(forwarder)));
    } else {
        row.address = parse_address(&record["target_address"]);
        row.detail = record["target_rva"].as_u64().map(|rva| format!("RVA 0x{rva:x}"));
        if let Some(ordinal) = ordinal {
            row.sources.push(format!("Export ordinal {ordinal}"));
        }
    }
    row
}

impl SymbolPage {
    /// A `read_symbols` reply (ELF, Mach-O).
    pub fn parse_symbols(reply: &Value) -> Result<SymbolPage, String> {
        let symbols = reply["symbols"].as_array().ok_or_else(|| reply_message(reply, "The reply has no symbols."))?;
        let mut notes = Vec::new();
        if reply["address_kind"].as_str() == Some("relocatable_offset") {
            notes.push("Addresses are section offsets of a relocatable file.".to_owned());
        }
        notes.extend(string_list(&reply["warnings"]));
        Ok(SymbolPage {
            status: Status::parse(&reply["status"]),
            rows: symbols.iter().map(parse_symbol).collect(),
            next_offset: page_number(&reply["next_offset"]),
            notes,
            not_read: string_list(&reply["not_read"]),
        })
    }

    /// A `read_pe_imports` or `read_pe_exports` reply. With the image base
    /// an import's slot is an address to show as bytes.
    pub fn parse_pe(reply: &Value, exports: bool, image: Option<PeImage>) -> Result<SymbolPage, String> {
        let records = reply["records"].as_array().ok_or_else(|| reply_message(reply, "The reply has no table rows."))?;
        Ok(SymbolPage {
            status: Status::parse(&reply["status"]),
            rows: records.iter().map(|record| parse_pe_record(record, exports, image)).collect(),
            next_offset: page_number(&reply["next_offset"]),
            notes: reply["diagnostic"].as_str().map(text::document).into_iter().collect(),
            not_read: Vec::new(),
        })
    }
}

/// Rows grouped by library, libraries in first-seen order; a row without
/// one goes under the empty name. Indexes point into `rows`.
pub fn by_library(rows: &[SymbolRow]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let library = row.library.clone().unwrap_or_default();
        match groups.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case(&library)) {
            Some((_, members)) => members.push(index),
            None => groups.push((library, vec![index])),
        }
    }
    groups
}

// ---- read_pe_resources -----------------------------------------------------

/// The arguments for the resource counts: one entry is enough, the counts
/// cover every entry.
pub fn resources_arguments(binary: &BinaryRef) -> Value {
    let mut arguments = json!({"limit": 1});
    binary.insert(&mut arguments);
    arguments
}

/// PE resources by type (`read_pe_resources`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resources {
    /// Type names (`RT_VERSION`, `MUI`, …) and how many entries each.
    pub counts: Vec<(String, usize)>,
    pub total: Option<usize>,
    /// `complete`, or why the table could not be read whole.
    pub state: Option<String>,
    pub diagnostics: Vec<String>,
}

impl Resources {
    pub fn parse(reply: &Value) -> Result<Resources, String> {
        if !reply["counts"].is_object() {
            return Err(reply_message(reply, "The reply has no resource counts."));
        }
        let mut counts = counts(&reply["counts"]);
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(Resources {
            counts,
            total: page_number(&reply["total_entries"]),
            state: label(&reply["state"]),
            diagnostics: reply["diagnostics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.as_str().map(text::label).or_else(|| label(&item["message"])))
                .collect(),
        })
    }

    /// A short line: `RT_VERSION 1 · RT_MANIFEST 1`.
    pub fn summary(&self) -> String {
        self.counts.iter().map(|(name, count)| format!("{name} {count}")).collect::<Vec<_>>().join(" · ")
    }
}

// ---- function_coverage -----------------------------------------------------

pub fn coverage_arguments(binary: &BinaryRef) -> Value {
    let mut arguments = json!({});
    binary.insert(&mut arguments);
    arguments
}

/// How much of the executable bytes the function index covers, and how
/// many functions it holds (`function_coverage`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Coverage {
    pub status: Status,
    /// Executable bytes inside an indexed function, in percent.
    pub percent: Option<f64>,
    pub attributed_bytes: Option<u64>,
    pub executable_bytes: Option<u64>,
    pub unattributed_bytes: Option<u64>,
    pub functions: Option<u64>,
    pub named_functions: Option<u64>,
    /// Name sources not read (a PDB, the COFF symbol table, …).
    pub not_read: Vec<String>,
    pub note: Option<String>,
    pub partial_reasons: Vec<String>,
    /// Why there is no answer.
    pub message: Option<String>,
}

impl Coverage {
    pub fn parse(reply: &Value) -> Coverage {
        let status = Status::parse(&reply["status"]);
        let coverage = &reply["coverage"];
        let index = &reply["index"];
        let attributed = coverage["attributed_bytes"].as_u64();
        let executable = coverage["file_backed_executable_bytes"].as_u64();
        let percent = coverage["attributed_percent"].as_f64().or(match (attributed, executable) {
            (Some(attributed), Some(executable)) if executable > 0 => Some(attributed as f64 * 100.0 / executable as f64),
            _ => None,
        });
        Coverage {
            message: (!status.has_answer()).then(|| reply_message(reply, status.label())),
            status,
            percent,
            attributed_bytes: attributed,
            executable_bytes: executable,
            unattributed_bytes: coverage["unattributed_bytes"].as_u64(),
            functions: index["functions"].as_u64(),
            named_functions: index["named_functions"].as_u64(),
            not_read: string_list(&index["not_read"]),
            note: reply["note"].as_str().map(text::document),
            partial_reasons: partial_reasons(reply),
        }
    }
}

// ---- prepare_binary and preparation_status ---------------------------------

/// Start (or join) the preparation of every index; answers within
/// [`POLL_BUDGET_MS`] with the indexes or the progress so far.
pub fn prepare_arguments(binary: &BinaryRef) -> Value {
    let mut arguments = json!({"strings": true, "budget_ms": POLL_BUDGET_MS});
    binary.insert(&mut arguments);
    arguments
}

/// Poll a preparation, waiting up to [`POLL_BUDGET_MS`] for it to finish.
pub fn status_arguments(binary_id: &str) -> Value {
    json!({"binary_id": binary_id, "budget_ms": POLL_BUDGET_MS})
}

/// Where a binary's preparation is.
#[derive(Debug, Clone, PartialEq)]
pub enum PrepState {
    /// Every index is stored.
    Ready,
    /// A build runs: poll again.
    Preparing {
        /// 0 to 1, when the engine says.
        progress: Option<f32>,
        stage: Option<String>,
    },
    /// Nothing runs and nothing is stored.
    NotReady,
    Failed(String),
    /// A state this build does not know.
    Other(String),
}

impl PrepState {
    pub fn label(&self) -> String {
        match self {
            PrepState::Ready => "Ready".into(),
            PrepState::Preparing { progress: Some(progress), .. } => format!("Preparing, {:.0}%", progress * 100.0),
            PrepState::Preparing { progress: None, .. } => "Preparing".into(),
            PrepState::NotReady => "Not prepared".into(),
            PrepState::Failed(message) => format!("Failed: {message}"),
            PrepState::Other(state) => words(state),
        }
    }
}

/// One index's summary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IndexSummary {
    /// `complete`, `partial`, …
    pub status: Option<String>,
    pub functions: Option<u64>,
    pub named_functions: Option<u64>,
    /// References of the reference index.
    pub references: Option<u64>,
    /// Executable bytes no decoded control flow reaches.
    pub unexplored_bytes: Option<u64>,
}

impl IndexSummary {
    fn parse(index: &Value) -> Option<IndexSummary> {
        index.is_object().then(|| IndexSummary {
            status: label(&index["status"]),
            functions: index["functions"].as_u64(),
            named_functions: index["named_functions"].as_u64(),
            references: index["references"].as_u64(),
            unexplored_bytes: index["unexplored_bytes"].as_u64(),
        })
    }
}

/// A reply of `prepare_binary` or `preparation_status`.
#[derive(Debug, Clone, PartialEq)]
pub struct Preparation {
    pub state: PrepState,
    pub function_index: Option<IndexSummary>,
    pub reference_index: Option<IndexSummary>,
    /// The string index is stored.
    pub strings: bool,
    /// Why the indexes are incomplete.
    pub partial_reasons: Vec<String>,
    /// Name sources not read.
    pub not_read: Vec<String>,
}

impl Preparation {
    pub fn parse(reply: &Value) -> Preparation {
        let progress = ["preparing", "background"]
            .iter()
            .find_map(|key| reply[*key]["progress"].as_f64())
            .map(|fraction| fraction.clamp(0.0, 1.0) as f32);
        let state = match reply["status"].as_str() {
            Some("ready" | "complete" | "partial") => PrepState::Ready,
            Some("preparing") => PrepState::Preparing { progress, stage: label(&reply["preparing"]["stage"]).map(|stage| words(&stage)) },
            Some("not_ready") => PrepState::NotReady,
            Some("failed") | None => PrepState::Failed(reply_message(reply, "Dove could not tell how far reading got.")),
            Some(other) => PrepState::Other(text::label(other)),
        };
        Preparation {
            state,
            function_index: IndexSummary::parse(&reply["function_index"]),
            reference_index: IndexSummary::parse(&reply["reference_index"]),
            strings: reply["string_index_id"].is_string(),
            partial_reasons: partial_reasons(reply),
            not_read: string_list(&reply["function_index"]["not_read"]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    fn function_index() -> Value {
        json!({
            "completeness": {"state": "incomplete", "reasons": [
                {"reason": "warning", "warning": "control flow has unresolved successors"},
                {"bytes": 5201, "reason": "unreached_executable_bytes"}
            ]},
            "functions": 83, "named_functions": 10, "names": 112,
            "not_read": ["PE delay-load import slots, COFF symbol table, PDB"],
            "status": "partial", "unexplored_bytes": 5201
        })
    }

    #[test]
    fn a_pe_summary_has_its_facts_segments_entries_and_pdb() {
        // `inspect_artifact` with include_headers, shaped like findstr's.
        let reply = json!({
            "status": "complete",
            "observed": {
                "image": {
                    "architecture": "x86_64", "entry": "0x140001300", "format": "pe", "image_base": "0x140000000",
                    "segments": [
                        {"address": "0x140001000", "executable": true, "file_offset": 4096, "file_size": 22502,
                         "memory_size": 22502, "name": ".text", "readable": true, "writable": false},
                        {"address": "0x14000b000", "executable": false, "file_offset": 45056, "file_size": 4096,
                         "memory_size": 530528, "name": ".data\u{202e}", "readable": true, "writable": true}
                    ]
                },
                "kind": "pe",
                "pe_header": {
                    "entry_points": [
                        {"address": "0x140001300", "basis": "crt_pattern", "confidence": "inferred", "name": "mainCRTStartup", "role": "image_entry"},
                        {"address": "0x140005384", "confidence": "inferred", "evidence": "the call whose result the CRT passes to exit",
                         "name": "main", "role": "user_entry"}
                    ],
                    "file_size": 65536,
                    "optional": {"magic": "pe32+", "subsystem_name": "windows_cui"},
                    "resources": {"counts": {"MUI": 1, "RT_MANIFEST": 1, "RT_VERSION": 1}, "state": "complete", "total": 3},
                    "role": {"basis": "IMAGE_FILE_DLL is clear", "confidence": "inferred", "value": "application"}
                }
            },
            "pdb": {"codeview_path": "findstr.pdb", "path_basename": "findstr.pdb", "state": "not_found"},
            "segments_page": {"next_offset": null, "offset": 0, "total": 8}
        });
        let summary = Summary::parse(&reply).unwrap();
        assert_eq!(summary.format.as_deref(), Some("pe"));
        assert_eq!(summary.entry, Some(0x1_4000_1300));
        assert_eq!(summary.file_size, Some(65536));
        assert_eq!(summary.role.as_deref(), Some("application"));
        assert_eq!(summary.segments_total, Some(8));
        assert_eq!(summary.next_offset, None);
        assert_eq!(summary.segments[0].permissions(), "r-x");
        assert_eq!(summary.segments[1].permissions(), "rw-");
        assert_eq!(summary.segments[1].name, r".data\u{202e}", "section names are escaped");
        assert_eq!(summary.entry_points.len(), 2);
        assert_eq!(summary.entry_points[1].role_label(), "User entry");
        assert_eq!(summary.entry_points[1].name.as_deref(), Some("main"));
        let pdb = summary.pdb.as_ref().unwrap();
        assert_eq!((pdb.label().as_str(), pdb.path.as_deref()), ("Not found", Some("findstr.pdb")));
        assert_eq!(summary.resources_total, Some(3));
        assert_eq!(summary.symbol_source(), SymbolSource::Pe);
        assert_eq!(summary.pe_image(), Some(PeImage { image_base: 0x1_4000_0000, pointer_size: 8 }));
        assert!(Summary::parse(&json!({"status": "failed", "message": "gone"})).is_err());
    }

    #[test]
    fn pe_imports_point_at_their_slots_and_group_by_library() {
        let reply = json!({
            "diagnostic": "delay-load imports are outside this page's coverage",
            "next_offset": 20,
            "status": "partial",
            "records": [
                {"hint": 756, "iat_rva": 33680, "library": {"text": "msvcrt.dll"}, "name": {"text": "_splitpath_s"}, "ordinal": null},
                {"iat_rva": 33760, "library": {"text": "KERNEL32.dll"}, "name": {"text": "Sleep"}},
                {"iat_rva": 33688, "library": {"text": "MSVCRT.DLL"}, "ordinal": 7}
            ]
        });
        let image = PeImage { image_base: 0x1_4000_0000, pointer_size: 8 };
        let page = SymbolPage::parse_pe(&reply, false, Some(image)).unwrap();
        assert_eq!(page.status, Status::Partial);
        assert_eq!(page.next_offset, Some(20));
        assert_eq!(page.notes, ["delay-load imports are outside this page's coverage"]);
        let first = &page.rows[0];
        assert_eq!(first.address, Some(0x1_4000_0000 + 33680));
        assert_eq!(first.bytes, Some(8));
        assert!(!first.is_code(), "an import slot is data");
        assert_eq!(page.rows[2].name, "#7", "an import by ordinal");
        let groups = by_library(&page.rows);
        assert_eq!(groups, [("msvcrt.dll".to_owned(), vec![0, 2]), ("KERNEL32.dll".to_owned(), vec![1])]);
        // Without the image base the RVA stays text.
        let page = SymbolPage::parse_pe(&reply, false, None).unwrap();
        assert_eq!(page.rows[0].address, None);
        assert_eq!(page.rows[0].detail.as_deref(), Some("RVA 0x8390"));
    }

    #[test]
    fn pe_exports_open_their_code_or_name_their_forwarder() {
        let reply = json!({
            "status": "complete",
            "records": [
                {"name": {"text": "adjust_sample"}, "ordinal": 1, "target_address": "0x180001000", "target_rva": 4096},
                {"name": {"text": "Fwd"}, "ordinal": 2, "forwarder": {"text": "NTDLL.RtlFoo"}}
            ]
        });
        let page = SymbolPage::parse_pe(&reply, true, None).unwrap();
        assert!(page.rows[0].is_code());
        assert_eq!(page.rows[0].address, Some(0x1_8000_1000));
        assert_eq!(page.rows[1].address, None);
        assert_eq!(page.rows[1].detail.as_deref(), Some("forwarded to NTDLL.RtlFoo"));
        assert!(SymbolPage::parse_pe(&json!({"status": "complete", "records": []}), true, None).unwrap().rows.is_empty());
        assert!(SymbolPage::parse_pe(&json!({"status": "failed", "message": "not a PE"}), true, None).is_err());
    }

    #[test]
    fn symbol_table_imports_open_their_stub() {
        let reply = json!({
            "status": "complete",
            "next_offset": null,
            "not_read": ["DWARF"],
            "symbols": [
                {"name": "_strcoll", "library": "libSystem", "bindings": [
                    {"address": "0x10000c010", "kind": "non_lazy_symbol_pointer"},
                    {"address": "0x100004000", "kind": "stub"}
                ]},
                {"name": "_main", "address": "0x100000f00", "kind": "function"},
                {"name": "_abs", "flags": ["absolute"], "absolute_value": "0x10"}
            ]
        });
        let page = SymbolPage::parse_symbols(&reply).unwrap();
        assert_eq!(page.rows[0].address, Some(0x1_0000_4000));
        assert_eq!(page.rows[0].detail.as_deref(), Some("stub"));
        assert_eq!(page.rows[1].address, Some(0x1_0000_0f00));
        assert_eq!(page.rows[2].address, None);
        assert_eq!(page.rows[2].detail.as_deref(), Some("= 0x10"));
        assert_eq!(page.not_read, ["DWARF"]);
        assert_eq!(symbol_request(SymbolSource::SymbolTable, ID, true, 0).unwrap().1["view"], "exports");
        assert_eq!(symbol_request(SymbolSource::Pe, ID, false, 64).unwrap().0, "read_pe_imports");
        assert!(symbol_request(SymbolSource::Unsupported, ID, false, 0).is_none());
    }

    #[test]
    fn resources_count_by_type() {
        let reply = json!({
            "counts": {"MUI": 1, "RT_MANIFEST": 1, "RT_VERSION": 1, "RT_ICON": 4},
            "diagnostics": [],
            "state": "complete",
            "total_entries": 7
        });
        let resources = Resources::parse(&reply).unwrap();
        assert_eq!(resources.total, Some(7));
        assert_eq!(resources.summary(), "RT_ICON 4 · MUI 1 · RT_MANIFEST 1 · RT_VERSION 1");
        assert!(Resources::parse(&json!({"status": "failed", "message": "not a PE file"})).is_err());
        assert_eq!(resources_arguments(&BinaryRef::Id(ID.into())), json!({"binary_id": ID, "limit": 1}));
    }

    #[test]
    fn coverage_counts_functions_and_says_why_it_is_partial() {
        let reply = json!({
            "status": "partial",
            "coverage": {"attributed_bytes": 25866, "attributed_percent": 97.24791337694563,
                         "file_backed_executable_bytes": 26598, "unattributed_bytes": 732},
            "index": function_index(),
            "note": "Attributed bytes measure indexed extents."
        });
        let coverage = Coverage::parse(&reply);
        assert_eq!(coverage.status, Status::Partial);
        assert_eq!(coverage.percent.map(f64::round), Some(97.0));
        assert_eq!((coverage.functions, coverage.named_functions), (Some(83), Some(10)));
        assert_eq!(
            coverage.partial_reasons,
            ["index: incomplete; control flow has unresolved successors, unreached_executable_bytes (5201 bytes)"]
        );
        assert_eq!(coverage.not_read.len(), 1);
        // An older engine without the percent: computed from the bytes.
        let coverage =
            Coverage::parse(&json!({"status": "complete", "coverage": {"attributed_bytes": 50, "file_backed_executable_bytes": 200}}));
        assert_eq!(coverage.percent, Some(25.0));
        assert_eq!(coverage.message, None);
    }

    #[test]
    fn preparation_reads_ready_progress_and_idle() {
        let ready = Preparation::parse(&json!({
            "status": "ready",
            "function_index": function_index(),
            "reference_index": {"references": 750, "status": "partial",
                                "completeness": {"state": "incomplete", "reasons": [{"reason": "function_index_partial"}]}},
            "string_index_id": "8850add8409f027406f18ac97d5021c6825c1b8b5e437408a1db1681277ed742"
        }));
        assert_eq!(ready.state, PrepState::Ready);
        assert!(ready.strings);
        assert_eq!(ready.function_index.as_ref().unwrap().functions, Some(83));
        assert_eq!(ready.reference_index.as_ref().unwrap().references, Some(750));
        assert_eq!(ready.partial_reasons.len(), 2);
        // prepare_binary over its budget, and a poll of a background build.
        let prepare = Preparation::parse(&json!({"status": "preparing", "preparing": {"stage": "reference_scan", "progress": 0.25}}));
        assert_eq!(prepare.state, PrepState::Preparing { progress: Some(0.25), stage: Some("reference scan".into()) });
        assert_eq!(prepare.state.label(), "Preparing, 25%");
        let poll = Preparation::parse(&json!({"status": "preparing", "background": {"running": true, "progress": 0.5}}));
        assert_eq!(poll.state, PrepState::Preparing { progress: Some(0.5), stage: None });
        assert_eq!(Preparation::parse(&json!({"status": "not_ready"})).state, PrepState::NotReady);
        assert_eq!(Preparation::parse(&json!({"status": "failed", "message": "boom"})).state, PrepState::Failed("boom".into()));
        assert_eq!(status_arguments(ID), json!({"binary_id": ID, "budget_ms": POLL_BUDGET_MS}));
    }
}
