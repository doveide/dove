//! The notes file: what Dove keeps of a binary's analysis where the user
//! chose (Settings › Binary analysis › Where Dove keeps what it learns):
//! in the project's `.dove/binary/`, to commit and share, or in Dove's own
//! folder on this computer.
//!
//! One file per binary, named for people (`sample.exe-3f2a91c0.json`)
//! and found by the file's SHA-256 (Zword's binary ID), so a renamed or
//! moved binary keeps its notes. It holds the names, comments, types and
//! bookmarks you made and the agents' changes you kept, one entry per line
//! in a fixed order so a diff shows one line per change:
//!
//! ```json
//! {"format": "dove-binary-notes", "version": 1,
//!  "binary": {"name": "sample.exe", "sha256": "…"},
//!  "entries": [
//!   {"kind": "function_name", "key": "0x401010", "value": "detect_encoding", "by": "agent", "author": "Worker", "time_ms": 1765700000000}
//!  ]}
//! ```
//!
//! When a binary opens, its notes are imported into Zword's store (merged),
//! so the names come back on another machine or after the cache is gone.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use dove_binary::wire::annotations::{By, Entry, canonical};
use serde_json::{Value, json};

pub const FORMAT: &str = "dove-binary-notes";
pub const VERSION: u64 = 1;
/// The folder under the project (and under Dove's folder) notes live in.
pub const FOLDER: &str = ".dove/binary";

/// One binary's notes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    pub name: String,
    pub sha256: String,
    /// By `(kind, key)`.
    entries: BTreeMap<(String, String), Entry>,
}

impl Notes {
    pub fn new(name: &str, sha256: &str) -> Self {
        Self { name: name.to_owned(), sha256: sha256.to_owned(), entries: BTreeMap::new() }
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.values()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether the notes hold `entry` as it is now (same value): an agent's
    /// change you kept.
    pub fn holds(&self, entry: &Entry) -> bool {
        self.entries.get(&(entry.kind.clone(), entry.key.clone())).is_some_and(|kept| canonical(&kept.value) == canonical(&entry.value))
    }

    pub fn put(&mut self, entry: Entry) {
        self.entries.insert((entry.kind.clone(), entry.key.clone()), Entry { revision: 0, ..entry });
    }

    /// The notes `current` (Zword's entries now) leaves: everything you
    /// stated, and what an agent stated that these notes kept with the
    /// same value. An entry gone from Zword (removed, undone) goes.
    pub fn follow(&self, current: &[Entry]) -> Notes {
        let mut next = Notes::new(&self.name, &self.sha256);
        for entry in current {
            if entry.by == By::User || self.holds(entry) {
                next.put(entry.clone());
            }
        }
        next
    }

    /// The file's text: the header, then one entry per line in key order.
    pub fn to_text(&self) -> String {
        let header = json!({ "name": self.name, "sha256": self.sha256 });
        let mut text = format!("{{\n  \"format\": \"{FORMAT}\",\n  \"version\": {VERSION},\n  \"binary\": {header},\n  \"entries\": [");
        for (ix, entry) in self.entries.values().enumerate() {
            text.push_str(if ix == 0 { "\n    " } else { ",\n    " });
            text.push_str(&canonical(&entry.to_row()).to_string());
        }
        text.push_str(if self.entries.is_empty() { "]\n}\n" } else { "\n  ]\n}\n" });
        text
    }

    pub fn parse(text: &str) -> Result<Notes, String> {
        let document: Value = serde_json::from_str(text).map_err(|error| format!("the notes file is not JSON: {error}"))?;
        if document["format"] != FORMAT {
            return Err("the file is not a Dove notes file".into());
        }
        if document["version"].as_u64().is_none_or(|version| version > VERSION) {
            return Err("the notes file was written by a newer Dove".into());
        }
        let binary = &document["binary"];
        let mut notes = Notes::new(binary["name"].as_str().unwrap_or_default(), binary["sha256"].as_str().unwrap_or_default());
        for row in document["entries"].as_array().into_iter().flatten() {
            if let Some(entry) = Entry::parse(row) {
                notes.put(entry);
            }
        }
        Ok(notes)
    }
}

/// Where notes are kept: the project's `.dove/binary`, or Dove's own folder.
pub fn folder(root: &Path, in_project: bool) -> PathBuf {
    if in_project { root.join(FOLDER) } else { crate::settings::config_dir().join("binary") }
}

/// The file name for a binary's notes: its name and the start of its hash.
pub fn file_name(name: &str, sha256: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).take(80).collect();
    let hash: String = sha256.chars().take(8).collect();
    format!("{safe}-{hash}.json")
}

/// The notes file of the binary `sha256` in `folder`: the one named for it,
/// else any whose header names the hash (the binary was renamed).
pub fn find(folder: &Path, name: &str, sha256: &str) -> Option<PathBuf> {
    let named = folder.join(file_name(name, sha256));
    if named.is_file() {
        return Some(named);
    }
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .find(|path| {
            std::fs::read_to_string(path).ok().and_then(|text| Notes::parse(&text).ok()).is_some_and(|notes| notes.sha256 == sha256)
        })
}

/// Read a binary's notes (empty when it has none).
pub fn read(folder: &Path, name: &str, sha256: &str) -> Result<(Notes, Option<PathBuf>), String> {
    let Some(path) = find(folder, name, sha256) else { return Ok((Notes::new(name, sha256), None)) };
    let text = std::fs::read_to_string(&path).map_err(|error| format!("Dove could not read {}: {error}", path.display()))?;
    Ok((Notes::parse(&text)?, Some(path)))
}

/// Write `notes` to `path` (or a new file in `folder`), unless it holds
/// them already; empty notes write no new file. Returns the file.
pub fn write(folder: &Path, path: Option<&Path>, notes: &Notes) -> std::io::Result<Option<PathBuf>> {
    let path = match path {
        Some(path) => path.to_path_buf(),
        None if notes.is_empty() => return Ok(None),
        None => folder.join(file_name(&notes.name, &notes.sha256)),
    };
    let text = notes.to_text();
    if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
        return Ok(Some(path));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let staged = path.with_extension(format!("json.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&staged, text)?;
    std::fs::rename(&staged, &path)?;
    Ok(Some(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn entry(kind: &str, key: &str, value: Value, by: By) -> Entry {
        Entry { kind: kind.into(), key: key.into(), value, by, author: Some("Worker".into()), time_ms: 5, revision: 3 }
    }

    #[test]
    fn notes_round_trip_through_their_file_one_line_per_entry() {
        let sha = "3f2a91c0".repeat(8);
        let mut notes = Notes::new("sample.exe", &sha);
        notes.put(entry("note", "bookmark.0x4010ac", json!("UTF-8 mark check"), By::Agent));
        notes.put(entry("variable_name", "0x401010/v1", json!({"pin": "a", "name": "encoding"}), By::User));
        notes.put(entry("function_name", "0x401010", json!("detect_encoding"), By::Agent));
        let text = notes.to_text();
        assert_eq!(text.lines().filter(|line| line.contains("\"kind\"")).count(), 3, "one line per entry");
        let first = text.lines().find(|line| line.contains("\"kind\"")).unwrap();
        assert!(first.contains("function_name"), "entries in key order: {first}");
        assert_eq!(Notes::parse(&text).unwrap(), notes);
        assert!(Notes::parse("{\"format\": \"other\"}").is_err());
    }

    #[test]
    fn notes_are_found_by_hash_after_the_binary_is_renamed() {
        let folder = std::env::temp_dir().join(format!("dove-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let sha = "ab".repeat(32);
        let mut notes = Notes::new("sample.exe", &sha);
        notes.put(entry("function_name", "0x10", json!("main"), By::User));
        let path = write(&folder, None, &notes).unwrap().unwrap();
        assert_eq!(path.file_name().unwrap(), "sample.exe-abababab.json");
        let (read_back, found) = read(&folder, "editor.exe", &sha).unwrap();
        assert_eq!((read_back, found.as_deref()), (notes.clone(), Some(path.as_path())));
        assert_eq!(write(&folder, None, &Notes::new("x", &"cd".repeat(32))).unwrap(), None, "nothing to keep, no file");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn notes_keep_yours_and_the_agent_changes_kept() {
        let sha = "00".repeat(32);
        let mut notes = Notes::new("a.exe", &sha);
        let kept = entry("function_name", "0x10", json!("detect_encoding"), By::Agent);
        notes.put(kept.clone());
        let current = [
            kept.clone(),
            entry("function_name", "0x20", json!("fill_list"), By::Agent),
            entry("address_comment", "0x30", json!("mine"), By::User),
        ];
        let next = notes.follow(&current);
        assert!(next.holds(&kept) && next.holds(&current[2]));
        assert!(!next.holds(&current[1]), "an agent change not kept is not yours");
        let changed = entry("function_name", "0x10", json!("guess_encoding"), By::Agent);
        assert!(!next.follow(std::slice::from_ref(&changed)).holds(&changed), "an agent changed it again: waiting for you");
    }
}
