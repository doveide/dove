//! What Dove learned about a binary, worked out with no UI and no engine:
//! which saved annotations an agent's task changed and you haven't kept
//! or undone (attribution and state), the review's rows (E1), the hunk of
//! one function (A3's bar) and the words they say.

use std::collections::{BTreeMap, HashMap};

use dove_binary::wire::{
    annotations::{self as wire, By, Entry, Place, Revision},
    hex,
};
use gpui_kit::{EntityId, SharedString};

use super::notes::Notes;
use crate::kit::Role;

/// An entry of a binary: `(kind, key)`.
pub type ChangeKey = (String, String);

/// Who made a revision of a binary's annotations: an agent of a task, at
/// a step of its plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Writer {
    /// The task (its lead session).
    pub task: EntityId,
    /// "Worker", or the task's own agent ("AI").
    pub agent: SharedString,
    pub role: Role,
    /// "step 1: find how the reader picks an encoding".
    pub step: Option<String>,
}

/// Which task wrote what in one binary: the revisions its writing calls
/// saved (their replies say), and the author labels that name a task (an
/// entry written with `author` set to the task's session ID).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attribution {
    pub revisions: HashMap<u64, Writer>,
    pub authors: HashMap<String, Writer>,
}

impl Attribution {
    /// The writer of `entry`, when an agent of a task wrote it.
    pub fn writer(&self, entry: &Entry) -> Option<&Writer> {
        if entry.by != By::Agent {
            return None;
        }
        self.revisions.get(&entry.revision).or_else(|| entry.author.as_ref().and_then(|author| self.authors.get(author)))
    }
}

/// Where a change stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for you.
    Pending,
    /// You kept it: it is in the notes.
    Kept,
    /// You undid it: the value before it is back.
    Undone,
}

/// An agent's change of one entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub entry: Entry,
    pub writer: Writer,
    pub state: State,
}

impl Change {
    pub fn key(&self) -> ChangeKey {
        (self.entry.kind.clone(), self.entry.key.clone())
    }
}

/// Entries Zword writes for its own bookkeeping beside a change (the ABI
/// types were laid out for, a debug file's record): not something anyone
/// stated about the binary. A patch set is kept or dropped in its own bar
/// and tab, not among the names.
const BOOKKEEPING: &[&str] = &["type.config", "type.debug_file", "patch.set"];

/// The changes of `entries` agents of tasks made (`attribution`), each
/// pending unless the notes keep it as it is now.
pub fn changes(entries: &[Entry], attribution: &Attribution, notes: &Notes) -> Vec<Change> {
    entries
        .iter()
        .filter(|entry| !BOOKKEEPING.contains(&entry.kind.as_str()))
        .filter_map(|entry| {
            let writer = attribution.writer(entry)?;
            let state = if notes.holds(entry) { State::Kept } else { State::Pending };
            Some(Change { entry: entry.clone(), writer: writer.clone(), state })
        })
        .collect()
}

/// What the engine knows of a change's surroundings, for its row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The annotation revision `before` was fetched for.
    pub revision: Option<u64>,
    /// What the entry held before the change: `Some(None)` it did not
    /// exist; `None` not read yet.
    pub before: Option<Option<Revision>>,
    /// The engine's own name of the function or global (no annotation).
    pub observed: Option<String>,
    /// Calls of a renamed function.
    pub callers: Option<usize>,
    /// Places that read a renamed global.
    pub reads: Option<usize>,
    /// The name of the function a variable is in.
    pub function: Option<String>,
}

/// The review's sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    Names,
    Types,
    Comments,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Names => "NAMES",
            Section::Types => "TYPES",
            Section::Comments => "COMMENTS AND BOOKMARKS",
        }
    }

    /// Bookmarks, notes and tags go with the comments.
    fn of(kind: &str) -> Section {
        match kind {
            wire::FUNCTION_NAME | wire::VARIABLE_NAME | wire::GLOBAL_NAME => Section::Names,
            kind if kind.starts_with("type.") => Section::Types,
            _ => Section::Comments,
        }
    }
}

/// A row's icon (lucide).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Function,
    Variable,
    Global,
    Definition,
    Usage,
    Comment,
    Bookmark,
}

/// One row of the review: what changed from what, and its Undo and Keep.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub section: Section,
    pub icon: Icon,
    /// The address, blue, of a comment or bookmark.
    pub address: Option<String>,
    /// What it was ("sub_401010", "v1", "0x405638").
    pub old: Option<String>,
    /// What it is ("detect_encoding", "enum ENCODING", "\"UTF-8 mark check\"").
    pub new: String,
    /// The new text is code (mono, yellow for names, teal for types).
    pub code: bool,
    /// "shows in 3 callers", "in detect_encoding", "new · 5 values".
    pub detail: String,
    /// The entries Undo and Keep act on.
    pub changes: Vec<ChangeKey>,
}

/// The rows of `changes` (pending ones), by section, in the design's order:
/// within a section functions, variables, globals; definitions, then uses
/// of each type; comments, then bookmarks; each by address.
pub fn rows(changes: &[&Change], facts: &HashMap<ChangeKey, Facts>) -> Vec<Row> {
    let none = Facts::default();
    let facts_of = |change: &Change| facts.get(&change.key()).unwrap_or(&none);
    let mut rows: Vec<(Section, u8, (i64, u64, u8), Row)> = Vec::new();
    // Names go by function: the most used first, each with its variables.
    let use_rank =
        |function: u64| -(facts.get(&(wire::FUNCTION_NAME.to_owned(), hex(function))).and_then(|facts| facts.callers).unwrap_or(0) as i64);
    // Uses of a type (signatures, globals, variables), by the type.
    let mut uses: BTreeMap<String, (usize, usize, usize, Vec<ChangeKey>)> = BTreeMap::new();
    for change in changes {
        let entry = &change.entry;
        let facts = facts_of(change);
        let section = Section::of(&entry.kind);
        let address = wire::key_address(&entry.key).unwrap_or(0);
        let was = facts.before.as_ref().and_then(|before| before.as_ref()).and_then(|row| row.value.as_ref()).and_then(wire::value_text);
        let text = entry.text().unwrap_or_default().to_owned();
        let (order, row) = match entry.kind.as_str() {
            wire::FUNCTION_NAME => (
                0,
                Row {
                    section,
                    icon: Icon::Function,
                    address: None,
                    old: Some(was.map(str::to_owned).or_else(|| facts.observed.clone()).unwrap_or_else(|| format!("sub_{address:x}"))),
                    new: text,
                    code: true,
                    detail: facts.callers.map(callers).unwrap_or_default(),
                    changes: vec![change.key()],
                },
            ),
            wire::VARIABLE_NAME => {
                let (function, identifier) = wire::variable_key(&entry.key).unwrap_or((0, entry.key.as_str()));
                (
                    0,
                    Row {
                        section,
                        icon: Icon::Variable,
                        address: None,
                        old: Some(was.unwrap_or(identifier).to_owned()),
                        new: text,
                        code: true,
                        detail: format!("in {}", facts.function.clone().unwrap_or_else(|| format!("sub_{function:x}"))),
                        changes: vec![change.key()],
                    },
                )
            }
            wire::GLOBAL_NAME => (
                2,
                Row {
                    section,
                    icon: Icon::Global,
                    address: None,
                    old: Some(was.map(str::to_owned).or_else(|| facts.observed.clone()).unwrap_or_else(|| hex(address))),
                    new: text,
                    code: true,
                    detail: facts.reads.map(reads).unwrap_or_default(),
                    changes: vec![change.key()],
                },
            ),
            wire::TYPE_ENUM | wire::TYPE_STRUCT | wire::TYPE_UNION | wire::TYPE_TYPEDEF => {
                let word = entry.kind.trim_start_matches("type.");
                let fresh = matches!(facts.before, Some(None));
                let state = if fresh { "new" } else { "changed" };
                let detail = match (wire::enumerator_count(&entry.value), entry.value["fields"].as_array()) {
                    (Some(n), _) => format!("{state} · {}", plural(n, "value")),
                    (None, Some(fields)) => format!("{state} · {}", plural(fields.len(), "field")),
                    _ => state.to_owned(),
                };
                let new = if word == "typedef" { format!("typedef {}", entry.key) } else { format!("{word} {}", entry.key) };
                (3, Row { section, icon: Icon::Definition, address: None, old: None, new, code: true, detail, changes: vec![change.key()] })
            }
            wire::TYPE_SIGNATURE | wire::TYPE_GLOBAL | wire::TYPE_VARIABLE => {
                let used = match entry.kind.as_str() {
                    wire::TYPE_SIGNATURE => wire::returned_types(&entry.value).into_iter().next(),
                    _ => wire::type_name(&entry.value["type"]),
                };
                let used = used.unwrap_or_else(|| entry.key.clone());
                let slot = uses.entry(used).or_default();
                match entry.kind.as_str() {
                    wire::TYPE_SIGNATURE => slot.0 += 1,
                    wire::TYPE_GLOBAL => slot.1 += 1,
                    _ => slot.2 += 1,
                }
                slot.3.push(change.key());
                continue;
            }
            wire::ADDRESS_COMMENT | wire::FUNCTION_COMMENT => (
                0,
                Row {
                    section,
                    icon: Icon::Comment,
                    address: Some(hex(address)),
                    old: None,
                    new: format!("\"{}\"", text),
                    code: false,
                    detail: String::new(),
                    changes: vec![change.key()],
                },
            ),
            _ => {
                let bookmark = change.entry.bookmark();
                (
                    if bookmark.is_some() { 1 } else { 2 },
                    Row {
                        section,
                        icon: if bookmark.is_some() { Icon::Bookmark } else { Icon::Comment },
                        address: Some(bookmark.map_or_else(|| entry.key.clone(), hex)),
                        old: None,
                        new: if text.is_empty() { String::new() } else { format!("\"{text}\"") },
                        code: false,
                        detail: String::new(),
                        changes: vec![change.key()],
                    },
                )
            }
        };
        let at = match entry.kind.as_str() {
            wire::FUNCTION_NAME => (use_rank(address), address, 0),
            wire::VARIABLE_NAME => {
                let function = wire::variable_key(&entry.key).map_or(0, |(function, _)| function);
                (use_rank(function), function, 1)
            }
            _ => (0, change.entry.bookmark().unwrap_or(address), 0),
        };
        rows.push((section, order, at, row));
    }
    for (name, (returns, globals, variables, keys)) in uses {
        let mut parts = Vec::new();
        if returns > 0 {
            parts.push(plural(returns, "return value"));
        }
        if globals > 0 {
            parts.push(plural(globals, "global"));
        }
        if variables > 0 {
            parts.push(plural(variables, "variable"));
        }
        let detail = format!("used for {}", join_and(&parts));
        rows.push((
            Section::Types,
            4,
            (0, 0, 0),
            Row { section: Section::Types, icon: Icon::Usage, address: None, old: None, new: name, code: true, detail, changes: keys },
        ));
    }
    rows.sort_by_key(|row| (row.0, row.1, row.2));
    rows.into_iter().map(|(_, _, _, row)| row).collect()
}

/// "shows in 3 callers", "1 caller", "no callers".
pub fn callers(n: usize) -> String {
    match n {
        0 => "no callers".into(),
        1 => "1 caller".into(),
        n => format!("shows in {n} callers"),
    }
}

/// "read in 2 places", "read in 1 place".
pub fn reads(n: usize) -> String {
    match n {
        0 => "not read".into(),
        n => format!("read in {}", plural(n, "place")),
    }
}

/// "1 value", "5 values".
pub fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// "a", "a and b", "a, b and c".
pub fn join_and(parts: &[String]) -> String {
    match parts {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// "8 changes", "1 change".
pub fn count_changes(n: usize) -> String {
    plural(n, "change")
}

/// The function an entry is in: its own (a name, a variable, a
/// signature), or the one holding its address (`function_of`).
pub fn function_of_entry(entry: &Entry, function_of: &HashMap<u64, u64>) -> Option<u64> {
    match wire::place(&entry.kind, &entry.key) {
        Place::Function(function) => Some(function),
        Place::Address(address) => function_of.get(&address).copied(),
        Place::Binary => None,
    }
}

/// A function's pending changes, as the C view's bar says them: "Worker
/// renamed 2 names here · waiting for you".
#[derive(Clone, Debug, PartialEq)]
pub struct Hunk {
    pub function: u64,
    pub role: Role,
    /// "Worker renamed 2 names here".
    pub words: SharedString,
    pub changes: Vec<ChangeKey>,
}

/// The hunk of `function`: its pending changes (`function_of` places the
/// address entries), none when it has none.
pub fn hunk(changes: &[Change], function: u64, function_of: &HashMap<u64, u64>) -> Option<Hunk> {
    let here: Vec<&Change> = changes
        .iter()
        .filter(|change| change.state == State::Pending && function_of_entry(&change.entry, function_of) == Some(function))
        .collect();
    let last = here.iter().max_by_key(|change| change.entry.revision)?;
    let count = |section: Section| here.iter().filter(|change| Section::of(&change.entry.kind) == section).count();
    let (names, types, comments) = (count(Section::Names), count(Section::Types), count(Section::Comments));
    let bookmarks = here.iter().filter(|change| change.entry.bookmark().is_some()).count();
    let what = match (names, types, comments) {
        (n, 0, 0) => format!("renamed {} here", plural(n, "name")),
        (0, n, 0) => format!("changed {} here", plural(n, "type")),
        (0, 0, n) if n == bookmarks => format!("bookmarked {} here", plural(n, "place")),
        (0, 0, n) => format!("commented {} here", plural(n, "place")),
        _ => format!("changed {} here", plural(here.len(), "thing")),
    };
    Some(Hunk {
        function,
        role: last.writer.role,
        words: format!("{} {what}", last.writer.agent).into(),
        changes: here.iter().map(|change| change.key()).collect(),
    })
}

/// A name an agent gave that waits for you, for the C view's pink token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renamed {
    pub new: SharedString,
    /// The name before, when known.
    pub old: Option<SharedString>,
}

/// What a C view token names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Token {
    Function(u64),
    Global(u64),
    /// A parameter or local of a function, by the identifier the
    /// pseudocode prints without annotations ("v1").
    Variable {
        function: u64,
        identifier: String,
    },
}

impl Token {
    pub fn key(&self) -> ChangeKey {
        match self {
            Token::Function(address) => (wire::FUNCTION_NAME.into(), hex(*address)),
            Token::Global(address) => (wire::GLOBAL_NAME.into(), hex(*address)),
            Token::Variable { function, identifier } => (wire::VARIABLE_NAME.into(), format!("{}/{identifier}", hex(*function))),
        }
    }
}

/// The edits that put back what `change` replaced: the value before (with
/// who stated it), or no entry. `None` while the history is not read.
pub fn undo_edit(change: &Change, facts: Option<&Facts>) -> Option<(serde_json::Value, By, Option<String>)> {
    let before = facts?.before.as_ref()?;
    let (kind, key) = (&change.entry.kind, &change.entry.key);
    Some(match before.as_ref().and_then(|row| row.value.as_ref().map(|value| (value, row))) {
        Some((value, row)) => (wire::set_edit(kind, key, value), row.by, row.author.clone()),
        None => (wire::remove_edit(kind, key), By::User, None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use serde_json::{Value, json};

    fn entry(kind: &str, key: &str, value: Value, revision: u64) -> Entry {
        Entry { kind: kind.into(), key: key.into(), value, by: By::Agent, author: None, time_ms: 1, revision }
    }

    fn writer() -> Writer {
        Writer { task: EntityId::from(7u64), agent: "Worker".into(), role: Role::Worker, step: Some("step 1: find it".into()) }
    }

    fn attribution() -> Attribution {
        let mut attribution = Attribution::default();
        attribution.revisions.insert(5, writer());
        attribution.authors.insert("01JTASK".into(), writer());
        attribution
    }

    #[test]
    fn a_change_is_a_tasks_when_its_revision_or_author_says_so() {
        let attribution = attribution();
        let by_revision = entry("function_name", "0x10", json!("main"), 5);
        let by_author = Entry { author: Some("01JTASK".into()), ..entry("function_name", "0x20", json!("init"), 9) };
        let debug_info = Entry { author: Some("zword debug-info auto-load".into()), ..entry("function_name", "0x30", json!("x"), 2) };
        let yours = Entry { by: By::User, ..entry("function_name", "0x40", json!("y"), 5) };
        assert!(attribution.writer(&by_revision).is_some());
        assert!(attribution.writer(&by_author).is_some());
        assert!(attribution.writer(&debug_info).is_none(), "no task wrote it");
        assert!(attribution.writer(&yours).is_none(), "you wrote it");
    }

    /// An agent's patch set is kept or dropped in the patch bar, not with
    /// its names: no row, no "renamed" bar.
    #[test]
    fn a_patch_set_is_no_change_to_keep() {
        let notes = Notes::new("a.exe", &"00".repeat(32));
        let entries = [entry("patch.set", "default-utf8", json!({"ops": []}), 5), entry("function_name", "0x10", json!("main"), 5)];
        let all = changes(&entries, &attribution(), &notes);
        assert_eq!(all.iter().map(|change| change.entry.kind.as_str()).collect::<Vec<_>>(), ["function_name"]);
    }

    #[test]
    fn a_change_waits_until_kept_and_an_undone_one_leaves() {
        let attribution = attribution();
        let change = entry("function_name", "0x10", json!("detect_encoding"), 5);
        let mut notes = Notes::new("a.exe", &"00".repeat(32));
        let all = changes(std::slice::from_ref(&change), &attribution, &notes);
        assert_eq!(all[0].state, State::Pending);
        // Keep: the notes hold it.
        notes.put(change.clone());
        assert_eq!(changes(std::slice::from_ref(&change), &attribution, &notes)[0].state, State::Kept);
        // Undo: the value before is back, written by you; no change is left.
        let facts = Facts {
            before: Some(Some(Revision { revision: 2, value: Some(json!("guess")), by: By::User, author: None })),
            ..Default::default()
        };
        let (edit, by, _) = undo_edit(&all[0], Some(&facts)).unwrap();
        assert_eq!((edit, by), (json!({"kind": "function_name", "key": "0x10", "value": "guess"}), By::User));
        let restored = Entry { by: By::User, revision: 6, ..entry("function_name", "0x10", json!("guess"), 6) };
        assert!(changes(&[restored], &attribution, &Notes::default()).is_empty());
        // A change that created the entry is undone by removing it.
        let created = Facts { before: Some(None), ..Default::default() };
        assert_eq!(undo_edit(&all[0], Some(&created)).unwrap().0, json!({"kind": "function_name", "key": "0x10", "op": "remove"}));
        assert_eq!(undo_edit(&all[0], None), None, "not before the history is read");
    }

    #[test]
    fn the_review_lists_names_types_then_comments_as_designed() {
        let entries = [
            entry("address_comment", "0x401034", json!("default encoding, used when no mark is found"), 5),
            entry("note", "bookmark.0x4010ac", json!("UTF-8 mark check"), 5),
            entry("global_name", "0x405638", json!("g_default_encoding"), 5),
            entry("type.enum", "ENCODING", json!({"enumerators": [["A", 0], ["B", 1], ["C", 2], ["D", 3], ["E", 4]]}), 5),
            entry("type.function_signature", "0x401010", json!({"return": {"named": "ENCODING"}, "params": []}), 5),
            entry("type.global", "0x405638", json!({"type": {"named": "ENCODING"}}), 5),
            entry("type.global", "0x405640", json!({"type": {"named": "ENCODING"}}), 5),
            entry("variable_name", "0x401010/v1", json!({"name": "encoding", "pin": "a"}), 5),
            entry("function_name", "0x4011c8", json!("fill_encoding_list"), 5),
            entry("function_name", "0x401010", json!("detect_encoding"), 5),
        ];
        let all = changes(&entries, &attribution(), &Notes::default());
        let mut facts = HashMap::new();
        facts.insert(("function_name".into(), "0x401010".into()), Facts { callers: Some(3), before: Some(None), ..Default::default() });
        facts.insert(("function_name".into(), "0x4011c8".into()), Facts { callers: Some(1), ..Default::default() });
        facts.insert(
            ("variable_name".into(), "0x401010/v1".into()),
            Facts { function: Some("detect_encoding".into()), ..Default::default() },
        );
        facts.insert(("global_name".into(), "0x405638".into()), Facts { reads: Some(2), ..Default::default() });
        facts.insert(("type.enum".into(), "ENCODING".into()), Facts { before: Some(None), ..Default::default() });
        let pending: Vec<&Change> = all.iter().collect();
        let rows = rows(&pending, &facts);
        let shown: Vec<(Section, Option<&str>, &str, &str)> =
            rows.iter().map(|row| (row.section, row.old.as_deref(), row.new.as_str(), row.detail.as_str())).collect();
        assert_eq!(
            shown,
            [
                (Section::Names, Some("sub_401010"), "detect_encoding", "shows in 3 callers"),
                (Section::Names, Some("v1"), "encoding", "in detect_encoding"),
                (Section::Names, Some("sub_4011c8"), "fill_encoding_list", "1 caller"),
                (Section::Names, Some("0x405638"), "g_default_encoding", "read in 2 places"),
                (Section::Types, None, "enum ENCODING", "new · 5 values"),
                (Section::Types, None, "ENCODING", "used for 1 return value and 2 globals"),
                (Section::Comments, None, "\"default encoding, used when no mark is found\"", ""),
                (Section::Comments, None, "\"UTF-8 mark check\"", ""),
            ]
        );
        assert_eq!(rows[5].changes.len(), 3, "one row keeps or undoes every use");
        assert_eq!(rows[7].address.as_deref(), Some("0x4010ac"));
    }

    #[test]
    fn a_functions_hunk_says_what_the_agent_did_there() {
        let entries = [
            entry("function_name", "0x401010", json!("detect_encoding"), 5),
            entry("variable_name", "0x401010/v1", json!({"name": "encoding"}), 5),
            entry("function_name", "0x4011c8", json!("fill_encoding_list"), 5),
            entry("note", "bookmark.0x4010ac", json!("UTF-8 mark check"), 5),
        ];
        let all = changes(&entries, &attribution(), &Notes::default());
        let function_of = HashMap::new();
        let hunk = hunk(&all, 0x401010, &function_of).unwrap();
        assert_eq!(hunk.words.as_ref(), "Worker renamed 2 names here");
        assert_eq!(hunk.changes.len(), 2);
        let placed = HashMap::from([(0x4010ac, 0x401010)]);
        assert_eq!(super::hunk(&all, 0x401010, &placed).unwrap().words.as_ref(), "Worker changed 3 things here");
        assert_eq!(super::hunk(&all, 0x1, &placed), None);
        assert_eq!(Token::Variable { function: 0x401010, identifier: "v1".into() }.key().1, "0x401010/v1");
    }
}
