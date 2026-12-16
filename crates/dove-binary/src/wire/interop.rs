//! Names in and out (`interop_import`, `interop_export`, `i64_inspect`,
//! `export_annotations`, `load_debug_info`): IDA's and Ghidra's work
//! brought into a binary's saved annotations, and the annotations written
//! for them. An imported script is read, never run.

use serde_json::{Value, json};

use super::common::{page_number, reply_message};
use super::text;

/// The largest file `interop_import` takes as text.
pub const MAX_IMPORT_BYTES: u64 = 4 * 1024 * 1024;
/// Rows per `i64_inspect` page (the tool's maximum).
pub const I64_PAGE: usize = 256;

/// What a names file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportFormat {
    /// IDA's File › Produce file › IDC (read, never run).
    Idc,
    /// An IDA or MSVC linker map.
    Map,
    /// Ghidra's File › Export Program › XML.
    GhidraXml,
    /// An nm-style list: address, type, name.
    Symbols,
    /// address,name,comment,…
    Csv,
}

impl ImportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ImportFormat::Idc => "idc",
            ImportFormat::Map => "map",
            ImportFormat::GhidraXml => "ghidra_xml",
            ImportFormat::Symbols => "symbols",
            ImportFormat::Csv => "csv",
        }
    }

    /// The format a file's extension says; `None`: let the engine detect it.
    pub fn of_extension(extension: &str) -> Option<ImportFormat> {
        match extension.to_ascii_lowercase().as_str() {
            "idc" => Some(ImportFormat::Idc),
            "map" => Some(ImportFormat::Map),
            "xml" => Some(ImportFormat::GhidraXml),
            "csv" => Some(ImportFormat::Csv),
            "sym" | "nm" => Some(ImportFormat::Symbols),
            _ => None,
        }
    }

    pub fn parse(id: &str) -> Option<ImportFormat> {
        [ImportFormat::Idc, ImportFormat::Map, ImportFormat::GhidraXml, ImportFormat::Symbols, ImportFormat::Csv]
            .into_iter()
            .find(|format| format.as_str() == id)
    }
}

/// Import `text` into `binary_id` as the user's annotations: a dry run
/// first, to show what would change. Names already there are kept.
pub fn import_arguments(binary_id: &str, text: &str, format: Option<ImportFormat>, dry_run: bool) -> Value {
    let mut arguments = json!({ "binary_id": binary_id, "text": text, "dry_run": dry_run, "by": "user", "on_conflict": "keep" });
    if let Some(format) = format {
        arguments["format"] = json!(format.as_str());
    }
    arguments
}

/// How an import ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportStatus {
    /// Nothing written: what would change.
    DryRun,
    Applied,
    /// Everything was there already.
    Unchanged,
    /// Nothing written (another binary's file, a script that only exports).
    Rejected,
    /// The annotations changed meanwhile.
    Conflict,
    Unsupported,
    Failed,
}

/// Why entries of a file were left out, in plain words.
pub fn skip_reason(reason: &str) -> String {
    match reason {
        "conflict" => "already named here".into(),
        "generated" => "names the other tool made up".into(),
        "same_as_observed" => "the same as the file's own".into(),
        "alias" => "second names for one place".into(),
        "outside_image" => "outside this binary".into(),
        "empty" => "empty".into(),
        "invalid" => "not valid".into(),
        "store_rule" => "refused".into(),
        "external" => "imports from other files".into(),
        "removed" => "removed in the file".into(),
        other => text::label(&other.replace('_', " ")),
    }
}

/// An `interop_import` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Imported {
    pub status: ImportStatus,
    pub format: Option<ImportFormat>,
    /// The annotation revision written (applied), or read (dry run).
    pub revision: u64,
    pub created: usize,
    pub changed: usize,
    pub unchanged: usize,
    /// Left out, by reason (the engine's word), most first.
    pub skipped: Vec<(String, usize)>,
    /// How far the file's addresses were moved (`0x1000`, `-0x1000`), when
    /// they were.
    pub moved_by: Option<String>,
    /// `another binary's file` and the like, for a rejected import.
    pub reason: Option<String>,
    pub message: String,
}

impl Imported {
    pub fn parse(reply: &Value) -> Imported {
        let status = match reply["status"].as_str() {
            Some("dry_run") => ImportStatus::DryRun,
            Some("applied") => ImportStatus::Applied,
            Some("unchanged") => ImportStatus::Unchanged,
            Some("rejected") => ImportStatus::Rejected,
            Some("conflict") => ImportStatus::Conflict,
            Some("unsupported") => ImportStatus::Unsupported,
            _ => ImportStatus::Failed,
        };
        let count = |value: &Value| page_number(value).unwrap_or(0);
        let changes = &reply["changes"];
        let mut skipped: Vec<(String, usize)> = reply["skipped"]
            .as_object()
            .map(|reasons| reasons.iter().map(|(reason, value)| (reason.clone(), count(value))).filter(|(_, count)| *count > 0).collect())
            .unwrap_or_default();
        skipped.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let moved_by = (reply["addresses"]["rebased"] == true).then(|| reply["addresses"]["delta"].as_str().map(text::label)).flatten();
        Imported {
            status,
            format: reply["format"]["id"].as_str().and_then(ImportFormat::parse),
            revision: reply["revision"].as_u64().unwrap_or(0),
            created: count(&changes["created"]),
            changed: count(&changes["changed"]),
            unchanged: count(&changes["unchanged"]),
            skipped,
            moved_by,
            reason: reply["reason"].as_str().map(|reason| text::label(&reason.replace('_', " "))),
            message: reply_message(reply, "The names could not be brought in."),
        }
    }

    /// Entries that would be (or were) written.
    pub fn writing(&self) -> usize {
        self.created + self.changed
    }

    pub fn skipped_total(&self) -> usize {
        self.skipped.iter().map(|(_, count)| count).sum()
    }
}

/// A file names go out as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    /// A ready-to-run IDAPython script (IDA 7.4 and later).
    IdaPython,
    /// A Ghidra Java script.
    GhidraScript,
    /// An MSVC-layout map.
    Map,
    /// address,name,kind,end,comment,…
    Csv,
    /// An nm-style list.
    Symbols,
    /// Dove's own JSON: every saved annotation (`export_annotations`), what
    /// Dove and Zword import again.
    Json,
}

impl ExportFormat {
    /// The tool's format argument; `None` for [`ExportFormat::Json`], which
    /// is another tool.
    pub fn as_str(self) -> Option<&'static str> {
        match self {
            ExportFormat::IdaPython => Some("idapython"),
            ExportFormat::GhidraScript => Some("ghidra_script"),
            ExportFormat::Map => Some("map"),
            ExportFormat::Csv => Some("csv"),
            ExportFormat::Symbols => Some("symbols"),
            ExportFormat::Json => None,
        }
    }

    /// The file extension the save dialog suggests.
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::IdaPython => "py",
            ExportFormat::GhidraScript => "java",
            ExportFormat::Map => "map",
            ExportFormat::Csv => "csv",
            ExportFormat::Symbols => "txt",
            ExportFormat::Json => "json",
        }
    }

    /// The list format of a file the user named (`.map`, `.csv`, `.json`,
    /// anything else an nm-style list).
    pub fn of_list_extension(extension: &str) -> ExportFormat {
        match extension.to_ascii_lowercase().as_str() {
            "map" => ExportFormat::Map,
            "csv" => ExportFormat::Csv,
            "json" => ExportFormat::Json,
            _ => ExportFormat::Symbols,
        }
    }
}

/// One page of an export: `offset` the previous page's `next_offset`,
/// `revision` the first page's.
pub fn export_arguments(binary_id: &str, format: ExportFormat, offset: usize, revision: Option<u64>) -> Value {
    let mut arguments = match format.as_str() {
        Some(id) => json!({ "binary_id": binary_id, "format": id }),
        None => json!({ "binary_id": binary_id }),
    };
    if offset > 0 {
        arguments["offset"] = json!(offset);
    }
    if let Some(revision) = revision {
        arguments["revision"] = json!(revision);
    }
    arguments
}

/// One page of `interop_export`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPage {
    /// The text to write, exact.
    pub text: String,
    pub revision: u64,
    pub next_offset: Option<usize>,
    /// Annotations in the file.
    pub entries: usize,
    /// The file name a Ghidra script must have (its class's).
    pub save_as: Option<String>,
}

impl ExportPage {
    pub fn parse(reply: &Value) -> Result<ExportPage, String> {
        if reply["status"] != "complete" {
            return Err(reply_message(reply, "The names could not be written."));
        }
        let text = reply["text"].as_str().ok_or_else(|| "The names could not be written.".to_owned())?;
        Ok(ExportPage {
            text: text.to_owned(),
            revision: reply["revision"].as_u64().unwrap_or(0),
            next_offset: page_number(&reply["next_offset"]),
            entries: page_number(&reply["entry_count"]).unwrap_or(0),
            save_as: reply["save_as"].as_str().map(text::label),
        })
    }
}

/// The Ghidra script's class (and file) name Dove suggests.
pub const GHIDRA_CLASS: &str = "DoveAnnotations";
/// The class the engine's Ghidra script declares, whatever the file.
const ENGINE_GHIDRA_CLASS: &str = "ZwordAnnotations";

/// The Ghidra script `text` for the file the user picked: Java needs a
/// public class named as its file, so the engine's class declaration (and
/// the "Save as" comment naming it) take the file's stem. A stem that is not
/// a plain identifier (ASCII letter first, then letters, digits and `_`, at
/// most 64) gives [`GHIDRA_CLASS`].
pub fn ghidra_script(text: &str, stem: Option<&str>) -> String {
    let class = stem
        .filter(|stem| {
            stem.len() <= 64
                && stem.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && stem.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .unwrap_or(GHIDRA_CLASS);
    let declaration = format!("public class {ENGINE_GHIDRA_CLASS} extends GhidraScript {{");
    let save_as = format!("// Save as {ENGINE_GHIDRA_CLASS}.java ");
    text.replacen(&declaration, &format!("public class {class} extends GhidraScript {{"), 1).replacen(
        &save_as,
        &format!("// Save as {class}.java "),
        1,
    )
}

/// One page of `export_annotations`, Dove's own JSON: its entries, to join
/// with the other pages' into one document.
pub fn json_page(reply: &Value) -> Result<(Vec<Value>, u64, Option<usize>), String> {
    let entries = reply["entries"].as_array().ok_or_else(|| reply_message(reply, "The names could not be written."))?;
    Ok((entries.clone(), reply["revision"].as_u64().unwrap_or(0), page_number(&reply["next_offset"])))
}

/// The JSON document of every page's entries, as `export_annotations`
/// writes one page.
pub fn json_document(binary_id: &str, revision: u64, entries: Vec<Value>) -> String {
    let document = json!({
        "format": super::annotations::EXPORT_FORMAT,
        "version": 1,
        "binary_id": binary_id,
        "revision": revision,
        "entry_count": entries.len(),
        "entries": entries,
    });
    serde_json::to_string_pretty(&document).unwrap_or_default()
}

/// One page of an imported IDA database's names.
pub fn i64_names_arguments(binary_id: &str, offset: usize) -> Value {
    json!({ "binary_id": binary_id, "section": "names", "offset": offset, "limit": I64_PAGE })
}

/// The `(address, name)` rows of an `i64_inspect` names page, and the next
/// page's offset. Names the database could not decode are left out.
pub fn i64_names(reply: &Value) -> (Vec<(u64, String)>, Option<usize>) {
    let rows = reply["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
    let names =
        rows.iter().filter_map(|row| Some((super::common::parse_address(&row["address"])?, row["name"].as_str()?.to_owned()))).collect();
    (names, page_number(&reply["next_offset"]))
}

/// A CSV of names (`address,name`) that `interop_import` reads: what an
/// IDA database's names are brought in as.
pub fn names_csv(names: &[(u64, String)]) -> String {
    let mut out = String::from("address,name\n");
    for (address, name) in names {
        let quoted = if name.contains([',', '"', '\n', '\r']) { format!("\"{}\"", name.replace('"', "\"\"")) } else { name.clone() };
        out.push_str(&format!("{},{quoted}\n", super::common::hex(*address)));
    }
    out
}

/// How a `load_debug_info` call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugInfo {
    /// Loaded (partly, with why).
    Loaded {
        revision: u64,
        partial: Vec<String>,
    },
    /// The file is another build's (GUID, age or build ID differ).
    Refused(String),
    Failed(String),
}

/// Load the debug info at `path` (under an import root) into `binary_id`.
pub fn debug_info_arguments(binary_id: &str, path: &str) -> Value {
    json!({ "binary_id": binary_id, "debug_path": path })
}

impl DebugInfo {
    pub fn parse(reply: &Value) -> DebugInfo {
        match reply["status"].as_str() {
            Some(status @ ("applied" | "partial" | "unchanged" | "complete")) => DebugInfo::Loaded {
                revision: reply["revision"].as_u64().unwrap_or(0),
                partial: if status == "partial" { super::common::partial_reasons(reply) } else { Vec::new() },
            },
            Some("refused") => DebugInfo::Refused(reply_message(reply, "This debug info is another build's.")),
            _ => DebugInfo::Failed(reply_message(reply, "The debug info could not be loaded.")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replies hand-written in the engine's shape (Zword 0.2.2's
    /// `interop_import`), for `tests/fixtures/switch-O0.dll`.
    fn import_reply(status: &str, created: u64, unchanged: u64) -> Value {
        json!({
            "status": status, "binary_id": "8110a9981c1bec42bd086ebd2a20cdf540735294ff9afbc0491dbb2c0e62d8f4", "revision": 0,
            "format": {"id": "csv", "detected": true},
            "addresses": {"base": "assumed", "delta": "0x0", "rebased": false, "zword_image_base": "0x180000000"},
            "changes": {"created": created, "changed": 0, "unchanged": unchanged},
            "skipped": {}, "read": {"counts": {"names": 2, "rows": 2}, "items": 2},
        })
    }

    #[test]
    fn a_dry_run_says_what_would_change() {
        let imported = Imported::parse(&import_reply("dry_run", 2, 0));
        assert_eq!(imported.status, ImportStatus::DryRun);
        assert_eq!(imported.format, Some(ImportFormat::Csv));
        assert_eq!((imported.created, imported.changed, imported.unchanged, imported.writing()), (2, 0, 0, 2));
        assert_eq!((imported.skipped_total(), imported.moved_by.as_ref()), (0, None));
        let again = Imported::parse(&import_reply("unchanged", 0, 2));
        assert_eq!((again.status, again.unchanged, again.writing()), (ImportStatus::Unchanged, 2, 0));
    }

    #[test]
    fn skips_and_moves_are_read() {
        let reply = json!({
            "status": "rejected", "reason": "wrong_binary", "message": "The file names another binary.",
            "changes": {"created": 0}, "skipped": {"conflict": 3, "generated": 40, "alias": 0},
            "addresses": {"rebased": true, "delta": "-0x1000"},
        });
        let imported = Imported::parse(&reply);
        assert_eq!(imported.status, ImportStatus::Rejected);
        assert_eq!(imported.reason.as_deref(), Some("wrong binary"));
        assert_eq!(imported.skipped, [("generated".to_owned(), 40), ("conflict".to_owned(), 3)]);
        assert_eq!(imported.moved_by.as_deref(), Some("-0x1000"));
        assert_eq!(skip_reason("conflict"), "already named here");
    }

    #[test]
    fn an_export_page_keeps_its_text_exact() {
        let text = "; zword annotations: MAP file (MSVC linker layout)\n\n Preferred load address is 0000000180000000\n\n 0001:00000000       adjust_sample              0000000180001000 f   switch.obj\n";
        let reply =
            json!({"status": "complete", "format": "map", "revision": 2, "entry_count": 1, "offset": 0, "next_offset": null, "text": text});
        let page = ExportPage::parse(&reply).unwrap();
        assert_eq!(page.text, text, "kept exact");
        assert_eq!((page.revision, page.next_offset, page.entries, page.save_as), (2, None, 1, None));
        assert!(ExportPage::parse(&json!({"status": "failed", "message": "no"})).is_err());
    }

    #[test]
    fn the_ghidra_class_is_named_as_its_file() {
        let script = "// zword annotations: Ghidra script (Java)\n// Save as ZwordAnnotations.java in a Ghidra script directory and run it\nimport ghidra.app.script.GhidraScript;\npublic class ZwordAnnotations extends GhidraScript {\n    public void run() {}\n}\n";
        let named = ghidra_script(script, Some("SwitchNames"));
        assert!(named.contains("public class SwitchNames extends GhidraScript {"), "{named}");
        assert!(named.contains("// Save as SwitchNames.java in a Ghidra"), "{named}");
        assert!(!named.contains("ZwordAnnotations"));
        assert_eq!(named.lines().count(), script.lines().count(), "only those two lines change");
        for stem in [None, Some("switch names"), Some("1st"), Some(""), Some("naïve")] {
            assert!(ghidra_script(script, stem).contains("public class DoveAnnotations extends GhidraScript {"), "{stem:?}");
        }
    }

    #[test]
    fn formats_follow_the_file_name() {
        assert_eq!(ImportFormat::of_extension("IDC"), Some(ImportFormat::Idc));
        assert_eq!(ImportFormat::of_extension("xml"), Some(ImportFormat::GhidraXml));
        assert_eq!(ImportFormat::of_extension("txt"), None, "detected");
        assert_eq!(ExportFormat::of_list_extension("MAP"), ExportFormat::Map);
        assert_eq!(ExportFormat::of_list_extension("json"), ExportFormat::Json);
        assert_eq!(ExportFormat::of_list_extension("txt"), ExportFormat::Symbols);
        assert_eq!(export_arguments("id", ExportFormat::Json, 0, None), json!({"binary_id": "id"}));
        assert_eq!(
            export_arguments("id", ExportFormat::Map, 10, Some(3)),
            json!({"binary_id": "id", "format": "map", "offset": 10, "revision": 3})
        );
    }

    #[test]
    fn database_names_go_in_as_csv() {
        let reply = json!({"rows": [{"address": "0x180001000", "name": "start"}, {"address": "0x180002000", "name_raw_base64": "AA=="}, {"address": "0x180003000", "name": "a,\"b\""}], "next_offset": 3});
        let (names, next) = i64_names(&reply);
        assert_eq!(next, Some(3));
        assert_eq!(names_csv(&names), "address,name\n0x180001000,start\n0x180003000,\"a,\"\"b\"\"\"\n");
    }
}
