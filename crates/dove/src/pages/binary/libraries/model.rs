//! What the Library functions document decides, without the UI: the rows a
//! matching run proposes (what each function is called now and becomes,
//! its library and confidence, whether it is checked), the few rows shown
//! before "N more", the words over them, and the edits that name the
//! checked functions and take the names back.

use std::collections::{BTreeMap, HashMap};

use dove_binary::{
    libsets::Source,
    wire::{
        self,
        annotations::{self as annotations_wire, FUNCTION_NAME},
        libsig::{self, Confidence, MatchRow, MatchStatus},
        text,
    },
};
use serde_json::{Value, json};

/// Rows shown before "N more" (frame C5: five high, two medium, two low).
pub const PREVIEW: usize = 9;
/// Of the preview, at most this many medium and this many low rows.
const PREVIEW_EACH: usize = 2;

/// One function a library function's code was found at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub address: u64,
    /// Its name now: a saved name, the image's own, or `sub_<address>`.
    pub now: String,
    /// The library function's name as people read it.
    pub becomes: String,
    /// The name saved when it is named; none when the engine keeps that
    /// form for its own names (the row can't be checked).
    pub saved: Option<String>,
    /// A saved name it has now (yours or an agent's): naming replaces it,
    /// Undo puts it back.
    pub previous: Option<String>,
    /// The set it was found in, and as the Library column says it.
    pub set: String,
    pub library: String,
    pub confidence: Confidence,
    pub checked: bool,
}

impl Row {
    /// Whether it can be named.
    pub fn nameable(&self) -> bool {
        self.saved.is_some()
    }
}

/// The rows a run proposes, most confident first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    pub rows: Vec<Row>,
    /// "From the Visual Studio 2022 C runtime and the Windows SDK…".
    pub description: String,
    /// Every row shows (the "N more" was pressed).
    pub expanded: bool,
}

impl Proposal {
    /// The matched rows of a run. `saved` holds the binary's saved function
    /// names; `sources` says which toolchain a set came from. High and
    /// medium matches are checked unless the function has a saved name or
    /// the image names it; low ones never are.
    pub fn new(matches: Vec<MatchRow>, saved: &HashMap<u64, String>, sources: &HashMap<String, Source>, studio: Option<&str>) -> Proposal {
        let mut rows: Vec<Row> = matches
            .into_iter()
            .filter(|row| row.status == MatchStatus::Matched)
            .filter_map(|row| {
                let name = row.name?;
                let previous = saved.get(&row.address).cloned();
                let now = previous.clone().or_else(|| row.table_name.clone()).unwrap_or_else(|| format!("sub_{:x}", row.address));
                let saved_name = libsig::saved_name(&name);
                let checked = saved_name.is_some() && row.confidence != Confidence::Low && previous.is_none() && row.table_name.is_none();
                Some(Row {
                    address: row.address,
                    now: text::label(&now),
                    becomes: text::label(&libsig::readable_name(&name)),
                    saved: saved_name,
                    previous,
                    library: libsig::library_label(&row.set).to_owned(),
                    set: row.set,
                    confidence: row.confidence,
                    checked,
                })
            })
            .collect();
        rows.sort_by(|a, b| b.confidence.cmp(&a.confidence).then(a.address.cmp(&b.address)));
        let used: Vec<Source> = rows.iter().filter_map(|row| sources.get(&row.set).copied()).collect();
        let description = description(studio.filter(|_| used.contains(&Source::VisualStudio)), used.contains(&Source::WindowsSdk));
        Proposal { rows, description, expanded: false }
    }

    pub fn count(&self, confidence: Confidence) -> usize {
        self.rows.iter().filter(|row| row.confidence == confidence).count()
    }

    pub fn checked(&self) -> usize {
        self.rows.iter().filter(|row| row.checked).count()
    }

    /// The rows shown, by index: all once expanded; before, up to
    /// [`PREVIEW`] with at most two medium and two low ones, so each kind
    /// shows, the room left going to the more confident.
    pub fn shown(&self) -> Vec<usize> {
        if self.expanded || self.rows.len() <= PREVIEW {
            return (0..self.rows.len()).collect();
        }
        let of = |confidence| self.rows.iter().enumerate().filter(move |(_, row)| row.confidence == confidence).map(|(ix, _)| ix);
        let (high, medium, low) = (self.count(Confidence::High), self.count(Confidence::Medium), self.count(Confidence::Low));
        let mut take_low = low.min(PREVIEW_EACH);
        let mut take_medium = medium.min(PREVIEW_EACH);
        let take_high = high.min(PREVIEW - take_low - take_medium);
        let mut room = PREVIEW - take_low - take_medium - take_high;
        let more = (medium - take_medium).min(room);
        take_medium += more;
        room -= more;
        take_low += (low - take_low).min(room);
        let mut out: Vec<usize> = of(Confidence::High).take(take_high).collect();
        out.extend(of(Confidence::Medium).take(take_medium));
        out.extend(of(Confidence::Low).take(take_low));
        out
    }

    /// Rows under "N more".
    pub fn more(&self) -> usize {
        self.rows.len() - self.shown().len()
    }

    /// Check or uncheck the row at `address`; a row that can't be named
    /// stays unchecked.
    pub fn toggle(&mut self, address: u64) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.address == address && row.nameable()) {
            row.checked = !row.checked;
        }
    }

    /// The `annotate` batches that name the checked rows: one per library
    /// (the set's name, then its arguments), its author `library:<set>`, so
    /// the names say where they came from.
    pub fn batches(&self, binary_id: &str) -> Vec<(String, Value)> {
        let mut by_set: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for row in self.rows.iter().filter(|row| row.checked) {
            let Some(name) = &row.saved else { continue };
            by_set.entry(&row.set).or_default().push(annotations_wire::set_edit(FUNCTION_NAME, &wire::hex(row.address), &json!(name)));
        }
        by_set
            .into_iter()
            .map(|(set, edits)| {
                (set.to_owned(), annotations_wire::annotate_arguments(binary_id, edits, annotations_wire::By::User, Some(&author(set))))
            })
            .collect()
    }

    /// What naming the checked rows of the libraries in `saved` changed:
    /// (address, name before). A batch is all or nothing, so these are
    /// exactly the names written.
    pub fn undo(&self, saved: &[String]) -> Vec<(u64, Option<String>)> {
        self.rows
            .iter()
            .filter(|row| row.checked && row.nameable() && saved.contains(&row.set))
            .map(|row| (row.address, row.previous.clone()))
            .collect()
    }
}

/// The author of names from library `set`: `library:` and the set's name,
/// within the 64 bytes an author holds.
pub fn author(set: &str) -> String {
    let mut author = format!("{AUTHOR_PREFIX}{set}");
    if author.len() > 64 {
        let at = author.floor_char_boundary(64);
        author.truncate(at);
    }
    author
}

/// What the author of a library name starts with.
pub const AUTHOR_PREFIX: &str = "library:";

/// The `annotate` batch that takes named functions' names back: removed,
/// or the saved name before put back.
pub fn undo_batch(binary_id: &str, undo: &[(u64, Option<String>)]) -> Value {
    let edits = undo
        .iter()
        .map(|(address, previous)| match previous {
            Some(name) => annotations_wire::set_edit(FUNCTION_NAME, &wire::hex(*address), &json!(name)),
            None => annotations_wire::remove_edit(FUNCTION_NAME, &wire::hex(*address)),
        })
        .collect();
    annotations_wire::annotate_arguments(binary_id, edits, annotations_wire::By::User, None)
}

/// Where the sets came from, in the document's words.
pub fn description(studio: Option<&str>, sdk: bool) -> String {
    let from = match (studio, sdk) {
        (Some(studio), true) => format!("From the {studio} C runtime and the Windows SDK on this computer."),
        (Some(studio), false) => format!("From the {studio} C runtime on this computer."),
        (None, true) => "From the Windows SDK on this computer.".to_owned(),
        (None, false) => "From the libraries on this computer.".to_owned(),
    };
    format!("{from} Nothing was downloaded.")
}

/// "46 library functions matched".
pub fn title(count: usize) -> String {
    match count {
        1 => "1 library function matched".to_owned(),
        count => format!("{count} library functions matched"),
    }
}

/// "Name 44 functions".
pub fn name_button(count: usize) -> String {
    match count {
        1 => "Name 1 function".to_owned(),
        count => format!("Name {count} functions"),
    }
}

/// "2 low, unchecked": the low ones are never checked for you.
pub fn count_label(count: usize, confidence: Confidence) -> String {
    match confidence {
        Confidence::Low => format!("{count} low, unchecked"),
        other => format!("{count} {}", other.as_str()),
    }
}

/// The saved function names of an `annotations` page (kind
/// `function_name`), by address, with their authors.
pub fn saved_names(entries: &[annotations_wire::Entry]) -> Vec<(u64, String, Option<String>)> {
    entries
        .iter()
        .filter(|entry| entry.kind == FUNCTION_NAME)
        .filter_map(|entry| Some((annotations_wire::key_address(&entry.key)?, entry.text()?.to_owned(), entry.author.clone())))
        .collect()
}

/// The library a saved name came from, when Dove named it from one.
pub fn library_of(author: Option<&str>) -> Option<&str> {
    author?.strip_prefix(AUTHOR_PREFIX).filter(|set| !set.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    fn row(address: u64, name: &str, confidence: Confidence, set: &str) -> MatchRow {
        MatchRow {
            address,
            status: MatchStatus::Matched,
            name: Some(name.to_owned()),
            aliases: Vec::new(),
            confidence,
            set: set.to_owned(),
            version: String::new(),
            candidates: Vec::new(),
            table_name: None,
        }
    }

    fn sources() -> HashMap<String, Source> {
        [
            ("libvcruntime".to_owned(), Source::VisualStudio),
            ("libucrt".to_owned(), Source::WindowsSdk),
            ("msvcrt".to_owned(), Source::VisualStudio),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn high_and_medium_are_checked_unless_named_already() {
        let mut ambiguous = row(0x40, "x", Confidence::High, "msvcrt");
        ambiguous.status = MatchStatus::Ambiguous;
        let mut tabled = row(0x50, "WinMain", Confidence::High, "msvcrt");
        tabled.table_name = Some("wWinMain".into());
        let matches = vec![
            row(0x10, "_RTC_Initialize", Confidence::Low, "libvcruntime"),
            row(0x20, "memcpy", Confidence::High, "libvcruntime"),
            row(0x30, "_wcsicmp", Confidence::Medium, "libucrt"),
            ambiguous,
            tabled,
            row(0x60, "__security_check_cookie", Confidence::High, "msvcrt"),
        ];
        let saved: HashMap<u64, String> = [(0x60, "check_cookie".to_owned())].into_iter().collect();
        let proposal = Proposal::new(matches, &saved, &sources(), Some("Visual Studio 2022"));
        let summary: Vec<(u64, &str, &str, bool)> =
            proposal.rows.iter().map(|row| (row.address, row.now.as_str(), row.becomes.as_str(), row.checked)).collect();
        assert_eq!(
            summary,
            [
                (0x20, "sub_20", "memcpy", true),
                (0x50, "wWinMain", "WinMain", false),
                (0x60, "check_cookie", "__security_check_cookie", false),
                (0x30, "sub_30", "_wcsicmp", true),
                (0x10, "sub_10", "_RTC_Initialize", false),
            ],
            "most confident first; ambiguous rows name nothing"
        );
        assert_eq!(proposal.rows[0].library, "vcruntime");
        assert_eq!(proposal.checked(), 2);
        assert_eq!(
            proposal.description,
            "From the Visual Studio 2022 C runtime and the Windows SDK on this computer. Nothing was downloaded."
        );
    }

    #[test]
    fn the_preview_shows_each_kind_then_more() {
        let mut matches: Vec<MatchRow> = (0..38).map(|ix| row(0x1000 + ix, "h", Confidence::High, "msvcrt")).collect();
        matches.extend((0..6).map(|ix| row(0x2000 + ix, "m", Confidence::Medium, "msvcrt")));
        matches.extend((0..2).map(|ix| row(0x3000 + ix, "l", Confidence::Low, "msvcrt")));
        let mut proposal = Proposal::new(matches, &HashMap::new(), &sources(), None);
        let kinds: Vec<Confidence> = proposal.shown().iter().map(|ix| proposal.rows[*ix].confidence).collect();
        use Confidence::{High, Low, Medium};
        assert_eq!(kinds, [High, High, High, High, High, Medium, Medium, Low, Low], "frame C5");
        assert_eq!((proposal.more(), proposal.checked()), (37, 44));
        assert_eq!(proposal.description, "From the libraries on this computer. Nothing was downloaded.");
        proposal.expanded = true;
        assert_eq!((proposal.shown().len(), proposal.more()), (46, 0));

        // Few high ones: the room goes to medium, then low.
        let matches: Vec<MatchRow> = (0..1)
            .map(|ix| row(ix, "h", Confidence::High, "s"))
            .chain((0..5).map(|ix| row(0x100 + ix, "m", Confidence::Medium, "s")))
            .chain((0..6).map(|ix| row(0x200 + ix, "l", Confidence::Low, "s")))
            .collect();
        let proposal = Proposal::new(matches, &HashMap::new(), &HashMap::new(), None);
        let kinds: Vec<Confidence> = proposal.shown().iter().map(|ix| proposal.rows[*ix].confidence).collect();
        assert_eq!(kinds, [High, Medium, Medium, Medium, Medium, Medium, Low, Low, Low]);
        assert_eq!(proposal.more(), 3);
    }

    #[test]
    fn naming_writes_one_batch_per_library_and_undo_restores() {
        let matches = vec![
            row(0x10, "memcpy", Confidence::High, "libvcruntime"),
            row(0x20, "?post_pgo_initialization@@YAHXZ", Confidence::Medium, "msvcrt"),
            row(0x30, "_wcsicmp", Confidence::Low, "libucrt"),
        ];
        let saved: HashMap<u64, String> = [(0x30, "my_compare".to_owned())].into_iter().collect();
        let mut proposal = Proposal::new(matches, &saved, &sources(), None);
        proposal.toggle(0x30);
        let batches = proposal.batches("id");
        let sets: Vec<&str> = batches.iter().map(|(set, _)| set.as_str()).collect();
        assert_eq!(sets, ["libucrt", "libvcruntime", "msvcrt"]);
        assert_eq!(batches[0].1["author"], "library:libucrt");
        assert_eq!(batches[0].1["by"], "user");
        assert_eq!(batches[1].1["edits"][0], json!({"kind": "function_name", "key": "0x10", "value": "memcpy"}));
        assert_eq!(batches[2].1["edits"][0]["value"], "post_pgo_initialization");
        let all: Vec<String> = sets.iter().map(|set| (*set).to_owned()).collect();
        let undo = proposal.undo(&all);
        assert_eq!(undo, [(0x10, None), (0x20, None), (0x30, Some("my_compare".to_owned()))]);
        // msvcrt's batch was refused: its name was never written.
        assert_eq!(proposal.undo(&all[..2]), [(0x10, None), (0x30, Some("my_compare".to_owned()))]);
        let batch = undo_batch("id", &undo);
        assert_eq!(batch["edits"][0], json!({"kind": "function_name", "key": "0x10", "op": "remove"}));
        assert_eq!(batch["edits"][2], json!({"kind": "function_name", "key": "0x30", "value": "my_compare"}));
    }

    #[test]
    fn a_name_the_engine_refuses_cannot_be_checked() {
        let long = format!("?{}@@YAXXZ", "a".repeat(200));
        let mut proposal = Proposal::new(vec![row(0x10, &long, Confidence::High, "msvcrt")], &HashMap::new(), &sources(), None);
        assert!(!proposal.rows[0].checked);
        proposal.toggle(0x10);
        assert!(!proposal.rows[0].checked);
        assert!(proposal.batches("id").is_empty());
    }

    #[test]
    fn words_follow_the_counts() {
        assert_eq!(title(46), "46 library functions matched");
        assert_eq!(title(1), "1 library function matched");
        assert_eq!(name_button(44), "Name 44 functions");
        assert_eq!(count_label(38, Confidence::High), "38 high");
        assert_eq!(count_label(2, Confidence::Low), "2 low, unchecked");
        assert_eq!(description(None, true), "From the Windows SDK on this computer. Nothing was downloaded.");
        assert_eq!(author(&"x".repeat(100)).len(), 64);
        assert_eq!(library_of(Some("library:msvcrt")), Some("msvcrt"));
        assert_eq!(library_of(Some("import:csv:1")), None);
    }
}
