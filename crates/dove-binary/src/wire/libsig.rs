//! Library functions (`apply_signatures`, `signature_matches`): the
//! function starts of a binary whose code is a static library's function
//! (the C runtime's `memcpy`, its startup code), matched against signature
//! sets built from library files ([`crate::libsets`]).
//!
//! Matching saves its rows as the binary's library matches, which other
//! answers show as `library_match` names. The Binary view proposes them
//! instead: it matches, reads every row, clears the matches again, and
//! names the functions you check as saved annotations (so you can undo
//! them, and they go out with "Send names out").

use std::borrow::Cow;

use serde_json::{Value, json};

use super::common::{page_number, parse_address, reply_message};
use super::text;

/// Rows per `signature_matches` page (the tool's maximum).
pub const PAGE: usize = 256;
/// Matching takes at most this long; a binary with many starts and many
/// sets finishes well inside it.
pub const TIME_LIMIT_MS: u64 = 120_000;

/// How sure a match is: high and medium are shown, low is too short to name
/// anything alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    pub fn parse(text: &str) -> Option<Confidence> {
        match text {
            "high" => Some(Confidence::High),
            "medium" => Some(Confidence::Medium),
            "low" => Some(Confidence::Low),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Confidence::High => "high",
            Confidence::Medium => "medium",
            Confidence::Low => "low",
        }
    }
}

/// What a row says of its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchStatus {
    /// One library function.
    Matched,
    /// Identical code under several names.
    Ambiguous,
    /// Every matching signature's references contradict the binary.
    Rejected,
}

impl MatchStatus {
    pub fn parse(text: &str) -> Option<MatchStatus> {
        match text {
            "matched" => Some(MatchStatus::Matched),
            "ambiguous" => Some(MatchStatus::Ambiguous),
            "rejected" => Some(MatchStatus::Rejected),
            _ => None,
        }
    }
}

/// The counts of one matching run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Function starts checked.
    pub candidates: usize,
    pub with_hits: usize,
    pub matched_high: usize,
    pub matched_medium: usize,
    pub matched_low: usize,
    pub ambiguous: usize,
    pub rejected_by_reference: usize,
    /// Starts the image's own tables name already.
    pub already_named: usize,
}

impl Counts {
    pub fn parse(counts: &Value) -> Counts {
        let count = |key: &str| page_number(&counts[key]).unwrap_or(0);
        Counts {
            candidates: count("candidates"),
            with_hits: count("with_hits"),
            matched_high: count("matched_high"),
            matched_medium: count("matched_medium"),
            matched_low: count("matched_low"),
            ambiguous: count("ambiguous"),
            rejected_by_reference: count("rejected_by_reference"),
            already_named: count("already_named"),
        }
    }

    /// Starts matched to one library function, of any confidence.
    pub fn matched(&self) -> usize {
        self.matched_high + self.matched_medium + self.matched_low
    }
}

/// A signature set a run used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetInfo {
    pub name: String,
    pub version: String,
    pub id: String,
    pub functions: Option<usize>,
}

impl SetInfo {
    fn parse(row: &Value) -> Option<SetInfo> {
        Some(SetInfo {
            name: text::label(row["name"].as_str()?),
            version: text::label(row["version"].as_str().unwrap_or_default()),
            id: row["id"].as_str().unwrap_or_default().to_owned(),
            functions: page_number(&row["functions"]),
        })
    }
}

fn sets(reply: &Value) -> Vec<SetInfo> {
    reply["sets"].as_array().map(|rows| rows.iter().filter_map(SetInfo::parse).collect()).unwrap_or_default()
}

/// One function start a library function's code was found at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchRow {
    pub address: u64,
    pub status: MatchStatus,
    /// The library function's name as the library states it (decorated, for
    /// C++): kept exact for saving. Display it through [`readable_name`].
    pub name: Option<String>,
    pub aliases: Vec<String>,
    pub confidence: Confidence,
    /// The set (library) and its version.
    pub set: String,
    pub version: String,
    /// Ambiguous: the names whose code is identical here.
    pub candidates: Vec<String>,
    /// The name the image's own tables give this start.
    pub table_name: Option<String>,
}

impl MatchRow {
    pub fn parse(row: &Value) -> Option<MatchRow> {
        let raw = |value: &Value| value.as_str().map(text::raw);
        Some(MatchRow {
            address: parse_address(&row["address"])?,
            status: MatchStatus::parse(row["status"].as_str()?)?,
            name: raw(&row["name"]),
            aliases: row["aliases"].as_array().map(|names| names.iter().filter_map(raw).collect()).unwrap_or_default(),
            confidence: Confidence::parse(row["confidence"].as_str()?)?,
            set: text::label(row["set"].as_str().unwrap_or_default()),
            version: text::label(row["version"].as_str().unwrap_or_default()),
            candidates: row["candidates"].as_array().map(|names| names.iter().filter_map(raw).collect()).unwrap_or_default(),
            table_name: raw(&row["table_name"]),
        })
    }
}

/// How a matching run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Matched (some or none): the rows are listed with [`matches_arguments`].
    Matched {
        revision: u64,
        counts: Counts,
        sets: Vec<SetInfo>,
        /// The run stopped at its time limit, or the function index was
        /// incomplete: a missing match is no evidence.
        partial: bool,
    },
    /// No stored set fits the binary's architecture and format.
    NoSets,
    /// Not code signatures cover (another architecture).
    Unsupported(String),
    Failed(String),
}

impl Applied {
    pub fn parse(reply: &Value) -> Applied {
        match reply["status"].as_str() {
            Some(status @ ("complete" | "partial")) => Applied::Matched {
                revision: reply["revision"].as_u64().unwrap_or(0),
                counts: Counts::parse(&reply["counts"]),
                sets: sets(reply),
                partial: status == "partial",
            },
            Some("no_sets") => Applied::NoSets,
            Some("unsupported") => Applied::Unsupported(reply_message(reply, "Library functions can't be matched in this binary.")),
            _ => Applied::Failed(reply_message(reply, "Library functions could not be matched.")),
        }
    }
}

/// The most sets one run names.
pub const MAX_SETS: usize = 256;

/// Match `sets` (ids, from [`crate::libsets`]) against `binary_id`'s
/// function starts; more than [`MAX_SETS`], or none: every stored set that
/// fits. `system`: the static libraries the engine's own search finds on
/// this computer as well (libc.a on Linux); it knows Linux and MinGW paths,
/// so Windows has Visual Studio's and the SDK's sets built by dove instead.
/// One row is enough in the reply: the listing reads them all.
pub fn apply_arguments(binary_id: &str, sets: &[String], system: bool) -> Value {
    let mut arguments = json!({
        "binary_id": binary_id,
        "build_system_sets": system,
        "limit": 1,
        "time_limit_ms": TIME_LIMIT_MS,
    });
    if !sets.is_empty() && sets.len() <= MAX_SETS {
        arguments["sets"] = json!(sets);
    }
    arguments
}

/// Take the binary's library matches away again, so no answer shows them
/// until you name the functions.
pub fn clear_arguments(binary_id: &str) -> Value {
    json!({ "binary_id": binary_id, "clear": true, "build_system_sets": false })
}

/// One page of the matched rows (ambiguous and rejected rows name nothing).
pub fn matches_arguments(binary_id: &str, offset: usize) -> Value {
    json!({ "binary_id": binary_id, "status": "matched", "offset": offset, "limit": PAGE })
}

/// One page of `signature_matches`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MatchPage {
    pub rows: Vec<MatchRow>,
    pub total: usize,
    pub next_offset: Option<usize>,
    /// Rows a tolerant reader skipped.
    pub skipped: usize,
}

impl MatchPage {
    /// The page, or the reply's message (`not_applied` before any run).
    pub fn parse(reply: &Value) -> Result<MatchPage, String> {
        if !matches!(reply["status"].as_str(), Some("complete" | "partial")) {
            return Err(reply_message(reply, "The library matches could not be read."));
        }
        let rows = reply["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
        let (rows, skipped) = super::common::parse_rows(rows, MatchRow::parse);
        Ok(MatchPage {
            total: page_number(&reply["total"]).unwrap_or(rows.len()),
            next_offset: page_number(&reply["next_offset"]),
            rows,
            skipped,
        })
    }
}

/// A library name as people read it: a decorated MSVC name of a plain
/// function or member (`?post_pgo_initialization@@YAHXZ`,
/// `?name@Class@ns@@...`) undecorated to `ns::Class::name`, a constructor
/// or destructor to `Class::Class` / `Class::~Class`. Anything else
/// (operators, templates, special members) stays as the library states it.
pub fn readable_name(raw: &str) -> Cow<'_, str> {
    let Some(body) = raw.strip_prefix('?') else { return Cow::Borrowed(raw) };
    let (special, body) = match body.strip_prefix('?') {
        Some(rest) if rest.starts_with('0') => (Some(false), &rest[1..]),
        Some(rest) if rest.starts_with('1') => (Some(true), &rest[1..]),
        Some(_) => return Cow::Borrowed(raw),
        None => (None, body),
    };
    let Some((qualified, _)) = body.split_once("@@") else { return Cow::Borrowed(raw) };
    let parts: Vec<&str> = qualified.split('@').collect();
    if parts.iter().any(|part| !is_identifier(part)) {
        return Cow::Borrowed(raw);
    }
    let mut names: Vec<String> = parts.iter().rev().map(|part| (*part).to_owned()).collect();
    // `??0Class@ns@@`: the class is the innermost scope.
    if let Some(destructor) = special {
        let class = parts[0];
        names.push(if destructor { format!("~{class}") } else { class.to_owned() });
    }
    Cow::Owned(names.join("::"))
}

fn is_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_') && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The name saved for a library function: its readable name when
/// `annotate` takes it, else the name as the library states it, else none
/// (too long, a decorated name, or a form the engine keeps for its own
/// names).
pub fn saved_name(raw: &str) -> Option<String> {
    let readable = readable_name(raw);
    [readable.as_ref(), raw].into_iter().find(|name| savable(name)).map(str::to_owned)
}

/// Whether `annotate` saves `name` as a function name: the engine's own two
/// checks, so a batch is never refused for one name (it applies all of its
/// edits or none). A stored name is 1 to 128 bytes, not starting with a
/// digit, not of a form the engine gives its own names (`sub_<hex>`…), and
/// prints as itself in C (no `?`, no operators outside a C++ template
/// list): a decorated MSVC name is not one.
pub fn savable(name: &str) -> bool {
    zword::annotations::validate_name(name).is_ok() && zword::ident::is_plain_annotation(name)
}

/// A set's name as the Library column shows it: the runtime its code is
/// part of. MSVC's CRT import libraries (`msvcrt`) and static CRTs
/// (`libcmt`) carry the VC runtime's startup and security code, and each
/// runtime comes as a static flavour too (`libucrt`, `libcpmt`).
pub fn library_label(set: &str) -> &str {
    match set {
        "msvcrt" | "libcmt" | "vcruntime" | "libvcruntime" => "vcruntime",
        "ucrt" | "libucrt" => "ucrt",
        "msvcprt" | "libcpmt" | "libcpmt1" => "msvcp",
        "concrt" | "libconcrt" | "libconcrt1" => "concrt",
        _ => match set.strip_prefix("lib") {
            Some(rest) if rest.len() > 3 => rest,
            _ => set,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The binary ID of `tests/fixtures/switch-O0.dll`: the replies below are
    /// hand-written in the engine's shape (Zword 0.2.2's `apply_signatures`
    /// and `signature_matches`), not recorded from a binary.
    const ID: &str = "8110a9981c1bec42bd086ebd2a20cdf540735294ff9afbc0491dbb2c0e62d8f4";

    fn set(name: &str, id: &str, functions: u64) -> Value {
        json!({"name": name, "version": "14.51.36231", "id": id, "functions": functions, "object_format": "coff"})
    }

    fn match_row(address: &str, status: &str, confidence: &str) -> Value {
        json!({"address": address, "status": status, "confidence": confidence, "set": "libvcruntime", "version": "14.51.36231",
               "references": {"recorded": 1, "confirmed": 1, "unknown": 0}, "shown": false, "name_inferred_from": "library_signature"})
    }

    #[test]
    fn a_run_reads_its_counts_and_sets() {
        let reply = json!({
            "status": "partial", "binary_id": ID, "revision": 1, "arch": "x86_64",
            "sets": [set("libvcruntime", "54c3d015e21e2325", 868), set("libucrt", "e2bfb0d55786845a", 6465)],
            "counts": {"candidates": 40, "unreadable": 0, "with_hits": 9, "matched_high": 4, "matched_medium": 1, "matched_low": 2,
                       "ambiguous": 1, "rejected_by_reference": 1, "already_named": 0, "shown": 5},
            "signatures": {"indexed": 7000, "too_short": 300, "mask_groups": 40},
            "shown": [], "shown_total": 5, "partial": ["function_index"], "time_ms": 120,
        });
        let Applied::Matched { revision, counts, sets, partial } = Applied::parse(&reply) else { panic!("not matched") };
        assert_eq!(revision, 1);
        assert_eq!((counts.matched_high, counts.matched_medium, counts.matched_low), (4, 1, 2));
        assert_eq!((counts.matched(), counts.ambiguous, counts.candidates), (7, 1, 40));
        assert!(partial, "the function index was not complete");
        assert_eq!(sets.len(), 2);
        assert_eq!((sets[0].name.as_str(), sets[0].functions), ("libvcruntime", Some(868)));
    }

    #[test]
    fn no_sets_and_failures_are_told_apart() {
        let reply = json!({"status": "no_sets", "binary_id": ID, "arch": "x86_64", "stored_sets": 0, "not_fitting": [], "generated": [],
                           "damaged_sets": [], "message": "No signature set fits this binary."});
        assert_eq!(Applied::parse(&reply), Applied::NoSets);
        let failed = Applied::parse(&json!({"status": "failed", "message": "Some requested sets are not in the store"}));
        assert_eq!(failed, Applied::Failed("Some requested sets are not in the store".into()));
        assert!(matches!(Applied::parse(&json!({"status": "unsupported", "message": "arm"})), Applied::Unsupported(_)));
    }

    #[test]
    fn the_rows_keep_names_exact_and_read_every_kind() {
        let mut memcpy = match_row("0x180001000", "matched", "high");
        memcpy["name"] = json!("memcpy");
        let mut chkstk = match_row("0x180001200", "matched", "medium");
        chkstk["name"] = json!("__chkstk");
        chkstk["aliases"] = json!(["_alloca_probe"]);
        let mut startup = match_row("0x180001400", "ambiguous", "low");
        startup["candidates"] = json!(["mainCRTStartup", "wmainCRTStartup"]);
        startup["candidate_count"] = json!(2);
        let broken = json!({"address": "0x180001600", "status": "matched"});
        let reply = json!({"status": "complete", "binary_id": ID, "revision": 1, "total": 4, "offset": 0,
                           "rows": [memcpy, chkstk, startup, broken], "next_offset": null});
        let page = MatchPage::parse(&reply).unwrap();
        assert_eq!((page.rows.len(), page.total, page.next_offset, page.skipped), (3, 4, None, 1));
        let first = &page.rows[0];
        assert_eq!((first.address, first.name.as_deref()), (0x180001000, Some("memcpy")));
        assert_eq!((first.status, first.confidence, first.set.as_str()), (MatchStatus::Matched, Confidence::High, "libvcruntime"));
        assert_eq!(page.rows[1].aliases, ["_alloca_probe"]);
        let ambiguous = &page.rows[2];
        assert_eq!((ambiguous.status, ambiguous.name.as_ref(), ambiguous.candidates.len()), (MatchStatus::Ambiguous, None, 2));
        let not_applied = json!({"status": "not_applied", "message": "No signatures were applied to this binary."});
        assert_eq!(MatchPage::parse(&not_applied), Err("No signatures were applied to this binary.".into()));
    }

    #[test]
    fn decorated_names_read_as_people_write_them() {
        assert_eq!(readable_name("memcpy"), "memcpy");
        assert_eq!(readable_name("?post_pgo_initialization@@YAHXZ"), "post_pgo_initialization");
        assert_eq!(readable_name("?length@charNode@@UEBAHXZ"), "charNode::length");
        assert_eq!(readable_name("?_Nomemory@std@@YAXXZ"), "std::_Nomemory");
        assert_eq!(readable_name("??1bad_alloc@std@@UEAA@XZ"), "std::bad_alloc::~bad_alloc");
        assert_eq!(readable_name("??0exception@std@@QEAA@XZ"), "std::exception::exception");
        // Special members, operators and templates stay decorated.
        assert_eq!(readable_name("??_Gtype_info@@UEAAPEAXI@Z"), "??_Gtype_info@@UEAAPEAXI@Z");
        assert_eq!(readable_name("??4_Timevec@std@@QEAAAEAV01@AEBV01@@Z"), "??4_Timevec@std@@QEAAAEAV01@AEBV01@@Z");
        assert_eq!(readable_name("?get@?$codecvt@DDH@std@@QEAAXXZ"), "?get@?$codecvt@DDH@std@@QEAAXXZ");
        assert_eq!(readable_name("?catch$0@?0???2@YAPEAX_KAEBUnothrow_t@std@@@Z@4HA"), "?catch$0@?0???2@YAPEAX_KAEBUnothrow_t@std@@@Z@4HA");
    }

    #[test]
    fn the_saved_name_is_one_annotate_takes() {
        assert_eq!(saved_name("_get_startup_file_mode").as_deref(), Some("_get_startup_file_mode"));
        assert_eq!(saved_name("?post_pgo_initialization@@YAHXZ").as_deref(), Some("post_pgo_initialization"));
        assert_eq!(saved_name("??_Gtype_info@@UEAAPEAXI@Z"), None, "a decorated name doesn't print as itself in C");
        assert_eq!(saved_name("__security_check_cookie").as_deref(), Some("__security_check_cookie"));
        assert_eq!(
            saved_name("__scrt_is_nonwritable_in_current_image$filt$0").as_deref(),
            Some("__scrt_is_nonwritable_in_current_image$filt$0")
        );
        assert_eq!(saved_name(&format!("?{}@@YAXXZ", "a".repeat(200))), None, "longer than 128 bytes either way");
        assert!(!savable("sub_180001000") && !savable("v12") && !savable("9lives") && !savable("a b"));
        assert!(!savable("ok?0:1") && !savable("~Foo"), "operators read as code");
        assert!(savable("std::bad_alloc::~bad_alloc") && savable("std::vector<int>::push_back"));
    }

    #[test]
    fn the_library_column_names_the_runtime() {
        assert_eq!(library_label("libucrt"), "ucrt");
        assert_eq!(library_label("libvcruntime"), "vcruntime");
        assert_eq!(library_label("msvcrt"), "vcruntime");
        assert_eq!(library_label("libcmt"), "vcruntime");
        assert_eq!(library_label("libcpmt1"), "msvcp");
        assert_eq!(library_label("libmingwex"), "mingwex");
        assert_eq!(library_label("SrClient"), "SrClient");
        assert_eq!(library_label("libc"), "libc");
    }
}
