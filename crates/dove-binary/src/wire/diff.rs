//! `diff_binaries`: two builds of a program compared function by function.
//! Functions are paired by their shape (callers, callees, blocks, strings),
//! not their address; every pair is inferred. A listing view pages the
//! changed, identical, added or removed functions; the pair view says what
//! differs inside one matched pair: its blocks, calls, strings and
//! constants.
//!
//! The pair view's own pseudocode line diff is not read: it compares texts
//! decompiled without the binary's debug information and with addresses
//! normalised, so its lines are not the C the Binary view shows. A page of
//! one hunk line is asked for, to keep the reply small.

use serde_json::{Value, json};

use super::common::{BinaryRef, PREPARE_BUDGET_MS, Preparing, Status, hex, page_number, parse_address, reply_message, string_list};
use super::text;

/// Rows a listing page asks for (the engine takes at most 256).
pub const PAGE: usize = 256;
/// Hunk lines a pair page asks for: the fewest the engine takes.
pub const PAIR_PAGE: usize = 1;

/// Which build an address or name of a request belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Side {
    #[default]
    Old,
    New,
}

impl Side {
    fn as_str(self) -> &'static str {
        match self {
            Side::Old => "old",
            Side::New => "new",
        }
    }
}

/// What a `diff_binaries` call answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum View {
    /// The counts and the least similar pairs.
    #[default]
    Summary,
    /// Matched pairs whose code differs, least similar first.
    Changed,
    /// Matched pairs with the same code.
    Identical,
    /// Functions only the new build has.
    Added,
    /// Functions only the old build has.
    Removed,
    /// One pair in detail.
    Pair,
}

impl View {
    fn as_str(self) -> &'static str {
        match self {
            View::Summary => "summary",
            View::Changed => "changed",
            View::Identical => "identical",
            View::Added => "added",
            View::Removed => "removed",
            View::Pair => "pair",
        }
    }
}

/// `diff_binaries` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRequest {
    pub old: BinaryRef,
    pub new: BinaryRef,
    pub view: View,
    /// Rows with their functions' sizes (`detail: full`).
    pub full: bool,
    /// For [`View::Pair`]: the function (its start, or any address in it)
    /// of the build `side` names.
    pub function: Option<u64>,
    pub side: Side,
    pub offset: usize,
    pub budget_ms: u64,
}

impl DiffRequest {
    pub fn new(old: BinaryRef, new: BinaryRef, view: View) -> DiffRequest {
        DiffRequest { old, new, view, full: false, function: None, side: Side::Old, offset: 0, budget_ms: PREPARE_BUDGET_MS }
    }

    /// The pair view of the function at `address` of the `side` build.
    pub fn pair(old: BinaryRef, new: BinaryRef, side: Side, address: u64) -> DiffRequest {
        DiffRequest { function: Some(address), side, ..DiffRequest::new(old, new, View::Pair) }
    }

    pub fn arguments(&self) -> Value {
        let mut arguments = json!({
            "view": self.view.as_str(),
            "offset": self.offset,
            "limit": if self.view == View::Pair { PAIR_PAGE } else { PAGE },
            "budget_ms": self.budget_ms,
        });
        if self.full {
            arguments["detail"] = json!("full");
        }
        match &self.old {
            BinaryRef::Id(id) => arguments["old_binary_id"] = json!(id),
            BinaryRef::Path(path) => arguments["old_path"] = json!(path),
        }
        match &self.new {
            BinaryRef::Id(id) => arguments["new_binary_id"] = json!(id),
            BinaryRef::Path(path) => arguments["new_path"] = json!(path),
        }
        if let Some(function) = self.function {
            arguments["function"] = json!(hex(function));
            arguments["side"] = json!(self.side.as_str());
        }
        arguments
    }
}

/// How many functions fell where.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Pairs found: identical and changed.
    pub matched: usize,
    pub identical: usize,
    pub changed: usize,
    /// Functions only the new build has.
    pub added: usize,
    /// Functions only the old build has.
    pub removed: usize,
    /// Old functions with several equally good candidates, never paired.
    pub unmatched_old: usize,
    pub unmatched_new: usize,
}

impl Counts {
    fn parse(value: &Value) -> Option<Counts> {
        let count = |key: &str| page_number(&value[key]);
        Some(Counts {
            matched: count("matched")?,
            identical: count("identical").unwrap_or_default(),
            changed: count("changed").unwrap_or_default(),
            added: count("added").unwrap_or_default(),
            removed: count("removed").unwrap_or_default(),
            unmatched_old: count("unmatched_old").unwrap_or_default(),
            unmatched_new: count("unmatched_new").unwrap_or_default(),
        })
    }

    /// The old build's functions: each is matched, removed or unmatched.
    pub fn old_functions(&self) -> usize {
        self.matched + self.removed + self.unmatched_old
    }

    /// The old build's functions with no match in the new build.
    pub fn unpaired_old(&self) -> usize {
        self.removed + self.unmatched_old
    }
}

/// A function of one build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Function {
    pub address: u64,
    pub name: Option<String>,
    /// The name is the engine's guess, not the file's.
    pub name_inferred: bool,
    /// An import's thunk.
    pub import_thunk: bool,
    /// Its size in bytes (`detail: full` replies).
    pub size: Option<u64>,
}

impl Function {
    fn parse(row: &Value) -> Option<Function> {
        Some(Function {
            address: parse_address(&row["address"])?,
            name: row["name"].as_str().map(text::label),
            name_inferred: row["name_inferred"].as_bool() == Some(true),
            import_thunk: row["import_thunk"].as_bool() == Some(true),
            size: row["size"].as_u64(),
        })
    }

    /// Whether `address` is inside it (its size known).
    pub fn contains(&self, address: u64) -> bool {
        self.size.is_some_and(|size| address >= self.address && address - self.address < size)
    }

    /// The name to show: the file's, or `sub_<address>`.
    pub fn title(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("sub_{:x}", self.address))
    }
}

/// What a pair's match rests on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Basis {
    /// Both builds give it the same symbol or export name.
    Name,
    /// Thunks of the same import.
    ImportThunk,
    /// The same code bytes, references aside.
    ExactCode,
    /// Its place among matched functions: callers, callees, blocks.
    #[default]
    Structure,
    Other(String),
}

impl Basis {
    fn parse(value: &Value) -> Basis {
        match value.as_str() {
            Some("name") => Basis::Name,
            Some("import_thunk") => Basis::ImportThunk,
            Some("exact_code") => Basis::ExactCode,
            Some("structure") | None => Basis::Structure,
            Some(other) => Basis::Other(text::label(other)),
        }
    }
}

/// What a structural match leaned on (`evidence`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Evidence {
    /// It calls functions that are matched pairs.
    pub callees: bool,
    /// Matched pairs call it.
    pub callers: bool,
    /// It sits between matched functions.
    pub gap: bool,
    pub signature: bool,
}

impl Evidence {
    fn parse(value: &Value) -> Evidence {
        let names = string_list(value);
        let has = |name: &str| names.iter().any(|item| item == name);
        Evidence {
            callees: has("callee_of_matched_pair"),
            callers: has("caller_of_matched_pair"),
            gap: has("address_gap_between_matches"),
            signature: has("equal_signature"),
        }
    }
}

/// A function of the old build and its match in the new one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pair {
    pub old: Function,
    pub new: Function,
    /// The same code and references.
    pub identical: bool,
    /// 0 to 1000.
    pub similarity: u32,
    pub basis: Basis,
    /// 0 to 1000.
    pub confidence: u32,
    /// What differs: `instructions`, `call_targets`, `strings`,
    /// `constants`, `size`.
    pub changes: Vec<String>,
    pub evidence: Evidence,
}

impl Pair {
    fn parse(row: &Value) -> Option<Pair> {
        Some(Pair {
            old: Function::parse(&row["old"])?,
            new: Function::parse(&row["new"])?,
            identical: row["class"] == "identical",
            similarity: row["similarity"].as_u64().map_or(0, |value| value.min(1000) as u32),
            basis: Basis::parse(&row["basis"]),
            confidence: row["confidence"].as_u64().map_or(0, |value| value.min(1000) as u32),
            changes: string_list(&row["changes"]),
            evidence: Evidence::parse(&row["evidence"]),
        })
    }

    /// The similarity in whole percent, never 100 for a changed pair.
    pub fn percent(&self) -> u32 {
        let percent = (self.similarity + 5) / 10;
        if self.identical { percent } else { percent.min(99) }
    }

    /// How far the function moved: new start minus old start.
    pub fn moved_by(&self) -> i128 {
        i128::from(self.new.address) - i128::from(self.old.address)
    }
}

/// A row of a listing.
pub trait Row: Sized {
    fn parse(row: &Value) -> Option<Self>;
}

impl Row for Pair {
    fn parse(row: &Value) -> Option<Pair> {
        Pair::parse(row)
    }
}

impl Row for Function {
    fn parse(row: &Value) -> Option<Function> {
        Function::parse(row)
    }
}

/// One page of a listing view (or the summary, whose rows are the least
/// similar pairs).
#[derive(Debug, Clone, PartialEq)]
pub struct Listing<T> {
    pub status: Status,
    pub counts: Option<Counts>,
    pub rows: Vec<T>,
    /// Rows over every page.
    pub total: Option<usize>,
    pub next_offset: Option<usize>,
    /// Why the answer is partial.
    pub partial: Vec<String>,
    /// The old and new build's IDs.
    pub old_id: Option<String>,
    pub new_id: Option<String>,
    pub preparing: Option<Preparing>,
    /// Why there is no answer.
    pub message: Option<String>,
}

impl<T: Row> Listing<T> {
    pub fn parse(reply: &Value) -> Listing<T> {
        let status = Status::parse(&reply["status"]);
        let rows = reply["rows"].as_array().or_else(|| reply["most_changed"].as_array());
        Listing {
            counts: Counts::parse(&reply["counts"]),
            rows: rows.into_iter().flatten().filter_map(T::parse).collect(),
            total: page_number(&reply["total"]),
            next_offset: page_number(&reply["next_offset"]),
            partial: string_list(&reply["partial"]),
            old_id: reply["old"]["binary_id"].as_str().map(str::to_owned),
            new_id: reply["new"]["binary_id"].as_str().map(str::to_owned),
            preparing: (status == Status::Preparing).then(|| Preparing::parse(reply)),
            message: (!status.has_answer()).then(|| reply_message(reply, status.label())),
            status,
        }
    }
}

/// A basic block of one build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Block {
    pub address: u64,
    pub last_instruction: u64,
    pub instructions: usize,
}

impl Block {
    fn parse(value: &Value) -> Option<Block> {
        Some(Block {
            address: parse_address(&value["address"])?,
            last_instruction: parse_address(&value["last_instruction"])?,
            instructions: page_number(&value["instructions"]).unwrap_or_default(),
        })
    }
}

/// How a pair's blocks compare.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Blocks {
    pub old_blocks: usize,
    pub new_blocks: usize,
    /// Blocks with the same instructions and references on both sides.
    pub unchanged: usize,
    pub changed: usize,
    pub added: usize,
    pub removed: usize,
    /// The new build's added blocks (the first 64).
    pub added_blocks: Vec<Block>,
    /// The old build's removed blocks (the first 64).
    pub removed_blocks: Vec<Block>,
    /// Blocks paired with a similar one (the first 64): (old, new).
    pub changed_blocks: Vec<(Block, Block)>,
}

impl Blocks {
    fn parse(value: &Value) -> Blocks {
        let count = |key: &str| page_number(&value[key]).unwrap_or_default();
        let blocks = |key: &str| value[key].as_array().into_iter().flatten().filter_map(Block::parse).collect();
        Blocks {
            old_blocks: count("old_blocks"),
            new_blocks: count("new_blocks"),
            unchanged: count("unchanged"),
            changed: count("changed_total"),
            added: count("added_total"),
            removed: count("removed_total"),
            added_blocks: blocks("added"),
            removed_blocks: blocks("removed"),
            changed_blocks: value["changed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|pair| Some((Block::parse(&pair["old"])?, Block::parse(&pair["new"])?)))
                .collect(),
        }
    }
}

/// Items one side has and the other hasn't (calls, strings, constants).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Delta {
    pub added: Vec<String>,
    pub added_total: usize,
    pub removed: Vec<String>,
    pub removed_total: usize,
}

impl Delta {
    fn parse(value: &Value) -> Delta {
        let added = string_list(&value["added"]["items"]);
        let removed = string_list(&value["removed"]["items"]);
        Delta {
            added_total: page_number(&value["added"]["total"]).unwrap_or(added.len()),
            removed_total: page_number(&value["removed"]["total"]).unwrap_or(removed.len()),
            added,
            removed,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.added_total == 0 && self.removed_total == 0
    }
}

/// The pair view: what differs inside one matched pair.
#[derive(Debug, Clone, PartialEq)]
pub struct PairDetail {
    pub status: Status,
    pub pair: Option<Pair>,
    pub blocks: Blocks,
    pub calls: Delta,
    pub strings: Delta,
    pub constants: Delta,
    /// Instructions decoded on each side.
    pub instructions: (usize, usize),
    /// For a function without a pair: `added`, `removed` or `ambiguous`.
    pub unpaired: Option<String>,
    pub preparing: Option<Preparing>,
    /// Why there is no answer.
    pub message: Option<String>,
}

impl PairDetail {
    pub fn parse(reply: &Value) -> PairDetail {
        let status = Status::parse(&reply["status"]);
        let code = &reply["code"];
        let pair = Pair::parse(&reply["pair"]);
        PairDetail {
            message: (!status.has_answer() || pair.is_none()).then(|| reply_message(reply, status.label())),
            pair,
            blocks: Blocks::parse(&code["blocks"]),
            calls: Delta::parse(&code["calls"]),
            strings: Delta::parse(&code["strings"]),
            constants: Delta::parse(&code["constants"]),
            instructions: (
                page_number(&code["instructions"]["old"]).unwrap_or_default(),
                page_number(&code["instructions"]["new"]).unwrap_or_default(),
            ),
            unpaired: reply["where"].as_str().map(text::label),
            preparing: (status == Status::Preparing).then(|| Preparing::parse(reply)),
            status,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "867816f8a714a87f5f573ebbe3a526931fbe787cc03b4ec7ac8a970c9d8c0264";

    #[test]
    fn requests_name_both_builds_and_the_pair() {
        let summary = DiffRequest::new(BinaryRef::Id(OLD.into()), BinaryRef::Path("bin/new.exe".into()), View::Summary).arguments();
        assert_eq!(summary["old_binary_id"], OLD);
        assert_eq!(summary["new_path"], "bin/new.exe");
        assert_eq!(summary["view"], "summary");
        assert!(summary.get("function").is_none());
        let pair = DiffRequest::pair(BinaryRef::Id(OLD.into()), BinaryRef::Id(OLD.into()), Side::New, 0x140001000).arguments();
        assert_eq!(
            (pair["view"].as_str(), pair["function"].as_str(), pair["side"].as_str()),
            (Some("pair"), Some("0x140001000"), Some("new"))
        );
        assert_eq!(pair["limit"], PAIR_PAGE);
    }

    #[test]
    fn a_summary_counts_the_old_builds_functions_and_lists_the_least_similar() {
        // `diff_binaries` of two builds of a small Rust program (one
        // function changed, one removed, one added), as Zword 0.2.2 answers.
        let reply = json!({
            "counts": {"matched": 482, "identical": 480, "changed": 2, "added": 1, "removed": 1, "unmatched_old": 10,
                       "unmatched_new": 10, "ambiguous_groups": 5, "by_basis": {"exact_code": 376, "import_thunk": 29, "structure": 77}},
            "most_changed": [
                {"old": {"address": "0x1400010f0"}, "new": {"address": "0x1400010d0"}, "class": "changed", "similarity": 535,
                 "basis": "structure", "confidence": 774, "changes": ["instructions", "call_targets", "size"],
                 "evidence": ["caller_of_matched_pair", "address_gap_between_matches"]},
                {"old": {"address": "0x140001130", "name": "main"}, "new": {"address": "0x140001140", "name": "main"}, "class": "changed",
                 "similarity": 996, "basis": "name", "confidence": 1000},
                {"old": {}, "new": {"address": "0x1"}, "class": "changed"}
            ],
            "status": "partial", "view": "summary",
            "old": {"binary_id": "ccc876482aa8a7ff7ac48568c0007be57e3a00c9b5f8acb22357cecfa251ba08"},
            "new": {"binary_id": "80bb3a5af615402c8bf35a26e678f62671131bffdf07175c5692bd4aa377b3fc"},
            "partial": ["old_function_index_partial: discovery did not decode every executable byte or reached a bound; functions it missed are in neither list"]
        });
        let listing = Listing::<Pair>::parse(&reply);
        assert_eq!(listing.status, Status::Partial);
        let counts = listing.counts.unwrap();
        assert_eq!((counts.matched, counts.changed, counts.added, counts.removed, counts.unmatched_old), (482, 2, 1, 1, 10));
        assert_eq!((counts.old_functions(), counts.unpaired_old()), (493, 11));
        assert_eq!(listing.rows.len(), 2, "a row without an old address is skipped");
        let first = &listing.rows[0];
        assert_eq!((first.old.address, first.new.address, first.similarity, first.percent()), (0x1400010f0, 0x1400010d0, 535, 54));
        assert_eq!(first.basis, Basis::Structure);
        assert_eq!(first.evidence, Evidence { callers: true, gap: true, ..Evidence::default() });
        assert_eq!(first.moved_by(), -0x20);
        assert_eq!(first.old.title(), "sub_1400010f0");
        assert_eq!(listing.rows[1].percent(), 99, "a changed pair never reads 100%");
        assert_eq!(listing.rows[1].basis, Basis::Name);
        assert_eq!(listing.old_id.as_deref().map(str::len), Some(64));
        assert_eq!(listing.partial.len(), 1);
    }

    #[test]
    fn added_and_removed_pages_list_functions() {
        let reply = json!({"total": 1, "offset": 0, "rows": [{"address": "0x140001030"}], "next_offset": null, "status": "complete",
                           "counts": {"matched": 482, "identical": 480, "changed": 2, "added": 1, "removed": 1}});
        let listing = Listing::<Function>::parse(&reply);
        assert_eq!(listing.rows, [Function { address: 0x140001030, ..Function::default() }]);
        assert_eq!((listing.total, listing.next_offset), (Some(1), None));
        let preparing = Listing::<Function>::parse(&json!({"status": "preparing", "message": "Indexing the new build."}));
        assert!(preparing.preparing.is_some() && preparing.counts.is_none());
        assert_eq!(preparing.message.as_deref(), Some("Indexing the new build."));
    }

    #[test]
    fn a_pair_says_which_blocks_calls_and_strings_differ() {
        // The pair view of the changed function above, trimmed.
        let reply = json!({
            "status": "partial",
            "pair": {"old": {"address": "0x1400010f0"}, "new": {"address": "0x1400010d0"}, "class": "changed", "similarity": 535,
                     "basis": "structure", "confidence": 774, "changes": ["instructions", "call_targets", "size"],
                     "evidence": ["caller_of_matched_pair", "address_gap_between_matches"]},
            "code": {
                "blocks": {"old_blocks": 8, "new_blocks": 10, "unchanged": 3, "changed_total": 3,
                           "changed": [{"old": {"address": "0x140001112", "last_instruction": "0x140001117", "instructions": 2},
                                        "new": {"address": "0x1400010f4", "last_instruction": "0x1400010f4", "instructions": 1}, "similarity": 666}],
                           "removed_total": 2, "removed": [{"address": "0x1400010f0", "last_instruction": "0x1400010f4", "instructions": 2}],
                           "added_total": 4, "added": [{"address": "0x1400010d0", "last_instruction": "0x1400010da", "instructions": 5}],
                           "pairing": "equal_then_similar"},
                "calls": {"added": {"total": 1, "items": ["new function 0x140001030 (unmatched)"]}, "removed": {"total": 1, "items": ["fn_4"]}},
                "strings": {"added": {"total": 0, "items": []}, "removed": {"total": 0, "items": []}},
                "constants": {"added": {"total": 0, "items": []}, "removed": {"total": 0, "items": []}},
                "instructions": {"old": 16, "new": 40}
            },
            "pseudocode_diff": {"status": "complete", "total": 101, "hunk_lines": [{"kind": "hunk", "old_line": 1, "new_line": 1}]}
        });
        let detail = PairDetail::parse(&reply);
        assert_eq!(detail.pair.as_ref().map(|pair| pair.similarity), Some(535));
        assert_eq!(detail.message, None);
        let blocks = &detail.blocks;
        assert_eq!(
            (blocks.old_blocks, blocks.new_blocks, blocks.unchanged, blocks.changed, blocks.added, blocks.removed),
            (8, 10, 3, 3, 4, 2)
        );
        assert_eq!(blocks.added_blocks, [Block { address: 0x1400010d0, last_instruction: 0x1400010da, instructions: 5 }]);
        assert_eq!(blocks.changed_blocks[0].1, Block { address: 0x1400010f4, last_instruction: 0x1400010f4, instructions: 1 });
        assert_eq!(detail.calls.added, ["new function 0x140001030 (unmatched)"]);
        assert_eq!((detail.calls.added_total, detail.calls.removed_total), (1, 1));
        assert!(detail.strings.is_empty() && detail.constants.is_empty());
        assert_eq!(detail.instructions, (16, 40));

        let removed = PairDetail::parse(&json!({"status": "not_found", "function": {"address": "0x140001030"}, "where": "removed",
            "message": "The function has no counterpart in the new build: it is listed as removed."}));
        assert_eq!((removed.pair, removed.unpaired.as_deref()), (None, Some("removed")));
        assert!(removed.message.unwrap().starts_with("The function has no counterpart"));
    }
}
