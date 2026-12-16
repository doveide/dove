//! An Apple kernelcache (`kernelcache`): its layout, kexts, the BSD system
//! call table, the Mach trap table and MIG subsystems, and one kext made a
//! binary of its own (`kernelcache_select_kext`).
//!
//! Kernelcaches ship without names: the table entries' names are inferred
//! from where each sits in the table; the handler addresses are read from
//! the file.

use serde_json::{Value, json};

use super::common::{Status, page_number, parse_address, reply_message};
use super::text;

/// Rows per page (the engine takes 1 to 256).
pub const KERNEL_PAGE: usize = 256;

/// The kernelcache a request names: a file in the project, or a stored
/// one (an IPSW's member).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Path(String),
    Id(String),
}

impl Source {
    fn insert(&self, arguments: &mut Value) {
        match self {
            Source::Path(path) => arguments["path"] = json!(path),
            Source::Id(id) => arguments["binary_id"] = json!(id),
        }
    }
}

/// A view of the kernelcache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    Summary,
    Kexts,
    Syscalls,
    MachTraps,
    Mig,
}

impl View {
    pub fn name(self) -> &'static str {
        match self {
            View::Summary => "summary",
            View::Kexts => "kexts",
            View::Syscalls => "syscalls",
            View::MachTraps => "mach_traps",
            View::Mig => "mig",
        }
    }
}

/// The arguments for `view`'s page at `offset`, rows whose name contains
/// `query`.
pub fn arguments(source: &Source, view: View, offset: usize, query: Option<&str>) -> Value {
    let mut arguments = json!({"view": view.name(), "offset": offset, "limit": KERNEL_PAGE});
    if view == View::Mig {
        arguments["limit"] = json!(16);
    }
    source.insert(&mut arguments);
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        arguments["query"] = json!(query);
    }
    arguments
}

/// The arguments of `kernelcache_select_kext`.
pub fn select_arguments(source: &Source, kext: &str) -> Value {
    let mut arguments = json!({"kext": kext});
    source.insert(&mut arguments);
    arguments
}

/// The binary ID a selected kext is read as.
pub fn parse_selected(reply: &Value) -> Result<String, String> {
    reply["binary_id"]
        .as_str()
        .filter(|id| super::common::valid_binary_id(id))
        .map(str::to_owned)
        .ok_or_else(|| reply_message(reply, "The engine could not open this kext."))
}

/// What every reply says of the file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Facts {
    pub status: Status,
    /// `fileset`, `prelinked`, `standalone`.
    pub layout: String,
    /// `arm64e`.
    pub architecture: String,
    /// The IM4P's compression (`lzfse`, `complzss`) when it was wrapped.
    pub codec: Option<String>,
    /// Its size unpacked.
    pub unpacked_size: Option<u64>,
}

impl Facts {
    fn parse(reply: &Value) -> Facts {
        let decoded = &reply["img4"]["decoded"];
        Facts {
            status: Status::parse(&reply["status"]),
            layout: text::label(reply["layout"].as_str().unwrap_or_default()),
            architecture: text::label(reply["architecture"].as_str().unwrap_or_default()),
            codec: decoded["decoded"]["codec"].as_str().map(text::label),
            unpacked_size: decoded["size"].as_u64().or(decoded["decoded"]["expanded_length"].as_u64()),
        }
    }

    /// `Mach-O fileset`, the status bar's word for the layout.
    pub fn layout_label(&self) -> &'static str {
        match self.layout.as_str() {
            "fileset" => "Mach-O fileset",
            "prelinked" => "Prelinked kernel",
            "standalone" => "Mach-O kernel",
            _ => "Kernelcache",
        }
    }
}

/// `summary`: the kernelcache's totals.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Summary {
    pub facts: Facts,
    pub images: usize,
    pub kexts: usize,
    pub syscalls: Option<usize>,
    pub mach_traps: Option<usize>,
    pub mig_subsystems: usize,
    pub iokit_classes: usize,
    pub names: usize,
}

impl Summary {
    pub fn parse(reply: &Value) -> Result<Summary, String> {
        let result = &reply["result"];
        if !result.is_object() {
            return Err(reply_message(reply, "The engine could not read this kernelcache."));
        }
        let cache = &result["kernelcache"];
        Ok(Summary {
            facts: Facts::parse(reply),
            images: page_number(&cache["image_count"]).unwrap_or(0),
            kexts: page_number(&cache["kext_count"]).unwrap_or(0),
            syscalls: page_number(&result["syscalls"]["count"]),
            mach_traps: page_number(&result["mach_traps"]["count"]),
            mig_subsystems: page_number(&result["mig_subsystems"]).unwrap_or(0),
            iokit_classes: page_number(&result["iokit_classes"]).unwrap_or(0),
            names: page_number(&result["names"]).unwrap_or(0),
        })
    }
}

/// One image of the kernelcache: the kernel or a kext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kext {
    pub bundle_id: String,
    pub kernel: bool,
    pub version: Option<String>,
    pub load_address: Option<u64>,
    /// Bytes of its executable segments.
    pub code_bytes: u64,
}

/// One table entry (a system call or a Mach trap).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub number: u32,
    pub name: Option<String>,
    pub handler: u64,
    pub arg_count: Option<u32>,
    /// `inferred` for the names a table position gives; `observed` for a
    /// symbol table's.
    pub confidence: String,
    /// The table's shared "no such call" handler.
    pub reserved: bool,
}

/// A MIG subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subsystem {
    pub name: Option<String>,
    pub address: u64,
    pub image: String,
    /// The message IDs it serves.
    pub start: u32,
    pub end: u32,
    pub routines: usize,
}

/// A page of a table view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Page<T> {
    pub facts: Facts,
    pub rows: Vec<T>,
    pub total: usize,
    pub next_offset: Option<usize>,
    /// Where the table is, for syscalls and Mach traps.
    pub table: Option<u64>,
    /// The engine's words for how it found the table.
    pub evidence: Option<String>,
}

fn page<T>(reply: &Value, list: &Value, parse: impl Fn(&Value) -> Option<T>) -> Result<Page<T>, String> {
    let result = &reply["result"];
    if result["status"] == "failed" {
        return Err(text::label(result["detail"].as_str().unwrap_or("The engine could not find this table.")));
    }
    let rows = list["rows"].as_array().ok_or_else(|| reply_message(reply, "The engine could not read this kernelcache."))?;
    Ok(Page {
        facts: Facts::parse(reply),
        rows: rows.iter().filter_map(parse).collect(),
        total: page_number(&list["total"]).unwrap_or(0),
        next_offset: page_number(&list["next_offset"]),
        table: parse_address(&result["table"]),
        evidence: result["evidence"].as_str().map(text::label),
    })
}

/// A `kexts` page.
pub fn parse_kexts(reply: &Value) -> Result<Page<Kext>, String> {
    page(reply, &reply["result"], |row| {
        let code_bytes = row["segments"]
            .as_array()
            .map(|segments| segments.iter().filter(|s| s["executable"] == true).filter_map(|s| s["size"].as_u64()).sum())
            .unwrap_or(0);
        Some(Kext {
            bundle_id: text::label(row["bundle_id"].as_str()?),
            kernel: row["kernel"].as_bool().unwrap_or(false),
            version: row["version"].as_str().map(text::label),
            load_address: parse_address(&row["load_address"]),
            code_bytes,
        })
    })
}

fn confidence(row: &Value) -> String {
    match row["confidence"].as_str() {
        Some("observed") => "observed".to_owned(),
        Some(other) if other.starts_with("inferred") => "inferred".to_owned(),
        // Mach trap rows carry no confidence: their names are the table's
        // positions, as the system calls' are.
        _ => "inferred".to_owned(),
    }
}

fn entry(row: &Value) -> Option<Entry> {
    Some(Entry {
        number: u32::try_from(row["number"].as_u64()?).ok()?,
        name: row["name"].as_str().map(text::label),
        handler: parse_address(&row["handler"])?,
        arg_count: row["arg_count"].as_u64().and_then(|n| u32::try_from(n).ok()),
        confidence: confidence(row),
        reserved: row["reserved"].as_bool().unwrap_or(false),
    })
}

/// A `syscalls` or `mach_traps` page.
pub fn parse_entries(reply: &Value) -> Result<Page<Entry>, String> {
    let mut page = page(reply, &reply["result"]["page"], entry)?;
    // The count is the table's, not the filtered page's.
    page.total = page_number(&reply["result"]["page"]["total"]).unwrap_or(page.total);
    Ok(page)
}

/// The table's size (`count`): with a filter the page's total is the
/// matches'.
pub fn table_count(reply: &Value) -> Option<usize> {
    page_number(&reply["result"]["count"])
}

/// A `mig` page.
pub fn parse_mig(reply: &Value) -> Result<Page<Subsystem>, String> {
    page(reply, &reply["result"], |row| {
        Some(Subsystem {
            name: row["name"].as_str().map(text::label),
            address: parse_address(&row["address"])?,
            image: text::label(row["image"].as_str().unwrap_or_default()),
            start: u32::try_from(row["start"].as_u64()?).ok()?,
            end: u32::try_from(row["end"].as_u64()?).ok()?,
            routines: row["routines"].as_array().map_or(0, Vec::len),
        })
    })
}

/// An address as the table writes it: 16 hex digits.
pub fn address_label(address: u64) -> String {
    format!("0x{address:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_name_the_kernelcache_by_path_or_by_id() {
        let by_id = arguments(&Source::Id("c6".into()), View::Syscalls, 0, Some("op"));
        assert_eq!(by_id, json!({"binary_id": "c6", "view": "syscalls", "offset": 0, "limit": 256, "query": "op"}));
        let by_path = arguments(&Source::Path("kc.im4p".into()), View::Mig, 16, Some(""));
        assert_eq!(by_path, json!({"path": "kc.im4p", "view": "mig", "offset": 16, "limit": 16}));
        assert_eq!(select_arguments(&Source::Id("c6".into()), "com.apple.kernel"), json!({"binary_id": "c6", "kext": "com.apple.kernel"}));
    }

    // Hand-written replies in the engine's shapes (a synthetic fileset kernelcache).
    fn facts() -> Value {
        json!({"analysis_status": "complete", "architecture": "arm64e", "layout": "fileset", "status": "complete", "view": "syscalls",
            "img4": {"decoded": {"decoded": {"codec": "lzfse", "expanded_length": 180224}, "kind": "mach_o_fileset", "size": 180224}, "reused": false}})
    }

    #[test]
    fn the_system_call_table_reads_with_its_address_and_names() {
        let mut reply = facts();
        reply["result"] = json!({"count": 558, "entry_size": 24, "table": "0xfffffe0007018000", "table_status": "complete",
            "evidence": "entries 1..=7 match the argument counts and return types of exit, fork, read, write, open, close and wait4",
            "page": {"next_offset": 4, "offset": 0, "returned": 2, "total": 558, "rows": [
                {"arg_bytes": 0, "arg_count": 0, "confidence": "inferred_high", "handler": "0xfffffe0007008000", "name": "syscall", "number": 0, "reserved": true},
                {"arg_bytes": 12, "arg_count": 3, "confidence": "inferred_high", "handler": "0xfffffe0007008014", "name": "open", "number": 5, "reserved": false}]}});
        let page = parse_entries(&reply).unwrap();
        assert_eq!((page.total, page.next_offset, page.table), (558, Some(4), Some(0xffff_fe00_0701_8000)));
        assert_eq!(page.rows[1].name.as_deref(), Some("open"));
        assert_eq!(page.rows[1].confidence, "inferred");
        assert!(page.rows[0].reserved);
        assert_eq!(address_label(page.rows[1].handler), "0xfffffe0007008014");
        assert_eq!(table_count(&reply), Some(558));
        assert_eq!(page.facts.codec.as_deref(), Some("lzfse"));
        assert_eq!(page.facts.layout_label(), "Mach-O fileset");
        assert_eq!(page.facts.unpacked_size, Some(180224));

        let mut missing = facts();
        missing["result"] = json!({"status": "failed", "detail": "sysent was not located"});
        assert_eq!(parse_entries(&missing).unwrap_err(), "sysent was not located");
    }

    #[test]
    fn kexts_mach_traps_mig_and_the_summary_read() {
        let mut reply = facts();
        reply["result"] = json!({"next_offset": 2, "offset": 0, "returned": 1, "total": 264, "rows": [{"bundle_id": "com.apple.kernel", "kernel": true,
            "load_address": "0xfffffe0007004000", "segments": [{"executable": false, "name": "__TEXT", "size": 16384}, {"executable": true, "name": "__TEXT_EXEC", "size": 49152}]}]});
        let kexts = parse_kexts(&reply).unwrap();
        assert_eq!((kexts.total, kexts.rows[0].kernel, kexts.rows[0].code_bytes), (264, true, 49152));

        reply["result"] = json!({"count": 128, "table": "0xfffffe000701c000", "page": {"total": 1, "rows": [
            {"arg_count": 4, "handler": "0xfffffe0007009228", "name": "_kernelrpc_mach_vm_allocate_trap", "number": 10}]}});
        let traps = parse_entries(&reply).unwrap();
        assert_eq!((traps.rows[0].number, traps.rows[0].confidence.as_str()), (10, "inferred"));

        reply["result"] = json!({"total": 15, "rows": [{"address": "0xfffffe000701d000", "end": 1003, "image": "com.apple.kernel", "name": "clock", "start": 1000,
            "routines": [{"id": 1000}, {"id": 1001}, {"id": 1002}]}]});
        let mig = parse_mig(&reply).unwrap();
        assert_eq!((mig.rows[0].name.as_deref(), mig.rows[0].routines, mig.total), (Some("clock"), 3, 15));

        reply["result"] = json!({"kernelcache": {"image_count": 264, "kext_count": 263}, "syscalls": {"count": 558}, "mach_traps": {"count": 128},
            "mig_subsystems": 15, "iokit_classes": 2, "names": 700});
        let summary = Summary::parse(&reply).unwrap();
        assert_eq!((summary.kexts, summary.syscalls, summary.mach_traps, summary.mig_subsystems), (263, Some(558), Some(128), 15));
        assert!(parse_selected(&json!({"binary_id": "3fb5bb8e8ff5407953d3e043fae2c8742ff87a323a810f58b506f6bb86bb47c1"})).is_ok());
    }
}
