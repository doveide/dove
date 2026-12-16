//! Saved annotations: what a user or an agent stated about a binary
//! (`annotate`, `annotations`, `import_annotations`). Names, comments,
//! notes, bookmarks and types are all entries `(kind, key) → value`, each
//! with who stated it (`by`), the writer's label (`author`), when, and the
//! revision of the set that last changed it.
//!
//! A bookmark is a `note` keyed `bookmark.0x<address>` whose value is its
//! label, as Zword's own GUI stores it (`gui/src/bookmarks.rs`), so agents
//! and both GUIs share them.

use serde_json::{Map, Value, json};

use super::common::{hex, parse_address};

pub const FUNCTION_NAME: &str = "function_name";
pub const FUNCTION_COMMENT: &str = "function_comment";
pub const ADDRESS_COMMENT: &str = "address_comment";
pub const GLOBAL_NAME: &str = "global_name";
pub const VARIABLE_NAME: &str = "variable_name";
pub const NOTE: &str = "note";
pub const TAG: &str = "tag";
pub const TYPE_STRUCT: &str = "type.struct";
pub const TYPE_UNION: &str = "type.union";
pub const TYPE_ENUM: &str = "type.enum";
pub const TYPE_TYPEDEF: &str = "type.typedef";
pub const TYPE_SIGNATURE: &str = "type.function_signature";
pub const TYPE_VARIABLE: &str = "type.variable";
pub const TYPE_GLOBAL: &str = "type.global";

/// The key prefix of bookmark notes.
pub const BOOKMARK_PREFIX: &str = "bookmark.";
/// Entries per `annotations` page (the tool's maximum).
pub const PAGE: usize = 256;
/// Edits per `annotate` batch (the tool's maximum).
pub const MAX_BATCH: usize = 4096;
/// The interchange format `import_annotations` reads.
pub const EXPORT_FORMAT: &str = "zword-annotations";

/// Who stated an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum By {
    Agent,
    User,
}

impl By {
    pub fn as_str(self) -> &'static str {
        match self {
            By::Agent => "agent",
            By::User => "user",
        }
    }

    pub fn parse(text: &str) -> Option<By> {
        match text {
            "agent" => Some(By::Agent),
            "user" => Some(By::User),
            _ => None,
        }
    }
}

/// One saved annotation.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub kind: String,
    pub key: String,
    pub value: Value,
    pub by: By,
    pub author: Option<String>,
    pub time_ms: u64,
    pub revision: u64,
}

impl Entry {
    /// An entry row of `annotations` (detail full) or of an export.
    pub fn parse(row: &Value) -> Option<Entry> {
        Some(Entry {
            kind: row["kind"].as_str()?.to_owned(),
            key: row["key"].as_str()?.to_owned(),
            value: row.get("value").cloned().unwrap_or(Value::Null),
            // Zword's default writer is the agent.
            by: row["by"].as_str().map_or(Some(By::Agent), By::parse)?,
            author: row["author"].as_str().map(str::to_owned),
            time_ms: row["time_ms"].as_u64().unwrap_or(0),
            revision: row["revision"].as_u64().unwrap_or(0),
        })
    }

    /// The entry as an interchange row (no revision: the importer gives
    /// one).
    pub fn to_row(&self) -> Value {
        let mut row = json!({
            "kind": self.kind,
            "key": self.key,
            "value": self.value,
            "by": self.by.as_str(),
            "time_ms": self.time_ms,
        });
        if let Some(author) = &self.author {
            row["author"] = json!(author);
        }
        row
    }

    /// The text the entry states: a name (a variable's is inside an
    /// object), a comment, a note.
    pub fn text(&self) -> Option<&str> {
        value_text(&self.value)
    }

    /// The bookmark's address, when the entry is a bookmark note.
    pub fn bookmark(&self) -> Option<u64> {
        (self.kind == NOTE).then(|| bookmark_address(&self.key)).flatten()
    }
}

/// The text of a value: a string, or the `name` of an object (variable
/// names are `{"name", "pin"}`).
pub fn value_text(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(text),
        Value::Object(object) => object.get("name").and_then(Value::as_str),
        _ => None,
    }
}

/// One page of an `annotations` listing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    /// The set's revision the page was read at.
    pub revision: u64,
    pub entries: Vec<Entry>,
    pub next_offset: Option<usize>,
}

impl Page {
    pub fn parse(reply: &Value) -> Option<Page> {
        let rows = reply["entries"].as_array()?;
        Some(Page {
            revision: reply["revision"].as_u64().unwrap_or(0),
            entries: rows.iter().filter_map(Entry::parse).collect(),
            next_offset: reply["next_offset"].as_u64().map(|next| next as usize),
        })
    }
}

/// The arguments of one page of every entry, in full.
pub fn list_arguments(binary_id: &str, offset: usize) -> Value {
    json!({ "binary_id": binary_id, "offset": offset, "limit": PAGE, "detail": "full" })
}

/// The arguments of the history of one entry, newest first.
pub fn history_arguments(binary_id: &str, kind: &str, key: &str) -> Value {
    json!({ "binary_id": binary_id, "kind": kind, "key": key, "history": true, "limit": 16 })
}

/// One revision that set or removed an entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Revision {
    pub revision: u64,
    /// `None`: the revision removed the entry.
    pub value: Option<Value>,
    pub by: By,
    pub author: Option<String>,
}

/// The rows of a history reply, newest first.
pub fn parse_history(reply: &Value) -> Vec<Revision> {
    let Some(rows) = reply["history"].as_array() else { return Vec::new() };
    rows.iter()
        .filter_map(|row| {
            Some(Revision {
                revision: row["revision"].as_u64()?,
                value: if row["removed"] == true { None } else { Some(row.get("value").cloned().unwrap_or(Value::Null)) },
                by: row["by"].as_str().map_or(Some(By::Agent), By::parse)?,
                author: row["author"].as_str().map(str::to_owned),
            })
        })
        .collect()
}

/// What an entry held before `revision`, from its history (newest
/// first): `Some(None)` when it did not exist then, `None` when the
/// history read does not reach that far.
pub fn before(history: &[Revision], revision: u64, complete: bool) -> Option<Option<Revision>> {
    match history.iter().find(|row| row.revision < revision) {
        Some(row) if row.value.is_none() => Some(None),
        Some(row) => Some(Some(row.clone())),
        None if complete => Some(None),
        None => None,
    }
}

/// An edit that sets `(kind, key)` to `value`.
pub fn set_edit(kind: &str, key: &str, value: &Value) -> Value {
    json!({ "kind": kind, "key": key, "value": value })
}

/// An edit that removes `(kind, key)`.
pub fn remove_edit(kind: &str, key: &str) -> Value {
    json!({ "kind": kind, "key": key, "op": "remove" })
}

/// The arguments of an `annotate` batch.
pub fn annotate_arguments(binary_id: &str, edits: Vec<Value>, by: By, author: Option<&str>) -> Value {
    let mut arguments = json!({ "binary_id": binary_id, "edits": edits, "by": by.as_str() });
    if let Some(author) = author {
        arguments["author"] = json!(author);
    }
    arguments
}

/// How a write ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Written {
    /// Saved (or nothing to change) at this revision.
    Applied(u64),
    /// Refused: Zword's message and the edits' errors.
    Refused(String),
}

/// An `annotate` or `import_annotations` reply.
pub fn parse_written(reply: &Value) -> Written {
    match reply["status"].as_str() {
        Some("applied" | "unchanged" | "complete") => Written::Applied(reply["revision"].as_u64().unwrap_or(0)),
        _ => {
            let mut message = super::common::reply_message(reply, "The annotations were not saved.");
            for error in reply["errors"].as_array().into_iter().flatten() {
                if let Some(text) = error["message"].as_str() {
                    message.push(' ');
                    message.push_str(text);
                }
            }
            Written::Refused(super::text::label(&message))
        }
    }
}

/// The tools that write annotations, by the name an agent calls.
/// `patch` among them: the engine keeps a patch set in the annotations
/// (kind `patch.set`), so an agent's patch is read like its names.
pub const WRITING_TOOLS: &[&str] =
    &["annotate", "define_types", "apply_type", "remove_types", "import_annotations", "interop_import", "load_debug_info", "patch"];

/// The binary and revision a writing tool's reply saved: what attributes
/// the entries of that revision to the call's agent.
pub fn written_revision(reply: &Value) -> Option<(String, u64)> {
    if !matches!(reply["status"].as_str(), Some("applied" | "complete" | "partial")) {
        return None;
    }
    let id = reply["binary_id"].as_str().filter(|id| super::common::valid_binary_id(id))?;
    let revision = reply["revision"].as_u64().or_else(|| reply["annotation_revision"].as_u64())?;
    Some((id.to_owned(), revision))
}

/// An interchange document holding `entries`, to import into `binary_id`.
pub fn import_arguments(binary_id: &str, entries: &[Entry]) -> Value {
    json!({
        "binary_id": binary_id,
        "document": {
            "format": EXPORT_FORMAT,
            "version": 1,
            "binary_id": binary_id,
            "entries": entries.iter().map(Entry::to_row).collect::<Vec<_>>(),
        },
        "mode": "merge",
    })
}

/// The key of the bookmark at `address`.
pub fn bookmark_key(address: u64) -> String {
    format!("{BOOKMARK_PREFIX}{}", hex(address))
}

/// The address of a bookmark key.
pub fn bookmark_address(key: &str) -> Option<u64> {
    parse_address(&json!(key.strip_prefix(BOOKMARK_PREFIX)?))
}

/// The address of an address key (`0x401000`).
pub fn key_address(key: &str) -> Option<u64> {
    key.starts_with("0x").then(|| parse_address(&json!(key))).flatten()
}

/// The function and identifier of a variable key (`0x401000/v3`).
pub fn variable_key(key: &str) -> Option<(u64, &str)> {
    let (function, identifier) = key.split_once('/')?;
    Some((key_address(function)?, identifier))
}

/// Where an entry is: the function it belongs to when its key says
/// (names, comments and types of a function, its variables), else the
/// address it is at (comments, globals, bookmarks), which a function may
/// hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Function(u64),
    Address(u64),
    /// About the binary as a whole (a note, a tag, a type definition).
    Binary,
}

pub fn place(kind: &str, key: &str) -> Place {
    match kind {
        FUNCTION_NAME | FUNCTION_COMMENT | TYPE_SIGNATURE => key_address(key).map_or(Place::Binary, Place::Function),
        VARIABLE_NAME | TYPE_VARIABLE => variable_key(key).map_or(Place::Binary, |(function, _)| Place::Function(function)),
        ADDRESS_COMMENT | GLOBAL_NAME | TYPE_GLOBAL => key_address(key).map_or(Place::Binary, Place::Address),
        NOTE => bookmark_address(key).map_or(Place::Binary, Place::Address),
        _ => Place::Binary,
    }
}

/// The enumerators of a stored enum.
pub fn enumerator_count(value: &Value) -> Option<usize> {
    value["enumerators"].as_array().map(Vec::len)
}

/// The named type a stored type expression is or points to: a C spelling
/// ("enum ENCODING", "struct conn *") or the structural form
/// (`{"named": …}`, through pointers, arrays and qualifiers). `None` for a
/// base type or `void`.
pub fn type_name(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            const WORDS: &[&str] = &["const", "volatile", "struct", "union", "enum", "class", "unsigned", "signed"];
            let name = text.split(|c: char| !(c.is_alphanumeric() || c == '_')).rfind(|word| !word.is_empty() && !WORDS.contains(word))?;
            let base = text.starts_with("base ")
                || matches!(name, "void" | "char" | "short" | "int" | "long" | "float" | "double" | "bool")
                || (name.ends_with("_t") && name.starts_with(|c: char| c.is_ascii_lowercase()));
            (!base).then(|| name.to_owned())
        }
        Value::Object(object) => match object.get("named").and_then(Value::as_str) {
            Some(name) => Some(name.to_owned()),
            None => ["ptr", "array", "qual"].iter().find_map(|key| object.get(*key).and_then(type_name)),
        },
        _ => None,
    }
}

/// The named types a signature returns.
pub fn returned_types(value: &Value) -> Vec<String> {
    type_name(&value["return"]).into_iter().collect()
}

/// Every key of an object, sorted: values compare as text that way.
pub fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|key| (key.clone(), canonical(&object[key]))).collect::<Map<String, Value>>())
        }
        Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_reads_every_entry_with_who_and_when() {
        let reply = json!({
            "status": "complete", "revision": 7, "next_offset": 256,
            "entries": [
                {"kind": "function_name", "key": "0x401010", "value": "detect_encoding", "by": "agent", "author": "Worker", "time_ms": 5, "revision": 7},
                {"kind": "variable_name", "key": "0x401010/v1", "value": {"name": "encoding", "pin": "a1"}, "by": "user", "time_ms": 6, "revision": 3},
                {"kind": "note", "key": "x", "value": "y", "by": "robot", "time_ms": 1, "revision": 1},
            ]
        });
        let page = Page::parse(&reply).unwrap();
        assert_eq!((page.revision, page.next_offset), (7, Some(256)));
        assert_eq!(page.entries.len(), 2, "an unknown writer is not read as anyone");
        assert_eq!(page.entries[0].author.as_deref(), Some("Worker"));
        assert_eq!(page.entries[1].text(), Some("encoding"));
        assert_eq!(page.entries[1].by, By::User);
    }

    #[test]
    fn history_says_what_an_entry_held_before_a_revision() {
        let reply = json!({"history": [
            {"revision": 9, "value": "detect_encoding", "by": "agent"},
            {"revision": 4, "value": "guess", "by": "user"},
            {"revision": 2, "removed": true, "by": "user"},
        ]});
        let history = parse_history(&reply);
        assert_eq!(before(&history, 9, true).unwrap().unwrap().value, Some(json!("guess")));
        assert_eq!(before(&history, 4, true), Some(None), "removed then");
        assert_eq!(before(&history, 2, true), Some(None), "nothing older: it did not exist");
        assert_eq!(before(&history, 2, false), None, "the read stopped short");
    }

    #[test]
    fn keys_say_where_an_entry_is() {
        assert_eq!(place(FUNCTION_NAME, "0x401010"), Place::Function(0x401010));
        assert_eq!(place(VARIABLE_NAME, "0x401010/v1"), Place::Function(0x401010));
        assert_eq!(place(ADDRESS_COMMENT, "0x401034"), Place::Address(0x401034));
        assert_eq!(place(NOTE, &bookmark_key(0x4010ac)), Place::Address(0x4010ac));
        assert_eq!(place(NOTE, "todo"), Place::Binary);
        assert_eq!(place(TYPE_ENUM, "ENCODING"), Place::Binary);
        assert_eq!(bookmark_key(0x10), "bookmark.0x10");
    }

    #[test]
    fn a_writing_reply_names_its_binary_and_revision() {
        let id = "a".repeat(64);
        assert_eq!(written_revision(&json!({"status": "applied", "binary_id": id, "revision": 3})), Some((id.clone(), 3)));
        assert_eq!(written_revision(&json!({"status": "unchanged", "binary_id": id, "revision": 3})), None, "nothing written");
        assert_eq!(written_revision(&json!({"status": "applied", "binary_id": "x", "revision": 3})), None);
        assert_eq!(parse_written(&json!({"status": "conflict", "message": "changed"})), Written::Refused("changed".into()));
    }

    #[test]
    fn types_name_the_types_they_use() {
        let signature =
            json!({"return": {"named": "ENCODING", "kind": "enum"}, "params": [{"name": "p", "type": {"ptr": {"named": "FILE"}}}]});
        assert_eq!(returned_types(&signature), ["ENCODING"]);
        assert_eq!(returned_types(&json!({"return": "enum ENCODING", "decl": "enum ENCODING f(void)"})), ["ENCODING"]);
        assert_eq!(type_name(&json!("const struct conn *")).as_deref(), Some("conn"));
        assert_eq!(type_name(&json!("uint32_t")), None);
        assert_eq!(type_name(&json!("void")), None);
        assert_eq!(enumerator_count(&json!({"enumerators": [["A", 0], ["B", 1]]})), Some(2));
    }

    #[test]
    fn an_entry_round_trips_as_an_interchange_row() {
        let entry = Entry {
            kind: NOTE.into(),
            key: bookmark_key(0x4010ac),
            value: json!("UTF-8 mark check"),
            by: By::Agent,
            author: Some("Worker".into()),
            time_ms: 12,
            revision: 4,
        };
        let back = Entry::parse(&entry.to_row()).unwrap();
        assert_eq!(back, Entry { revision: 0, ..entry.clone() });
        assert_eq!(entry.bookmark(), Some(0x4010ac));
    }
}
