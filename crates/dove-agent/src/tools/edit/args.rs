//! An edit call's arguments as file changes. One change is `{kind, path,
//! …}`; several are `{files: [...]}`. `kind` may be left out when the
//! fields say it (`edits` → replace, `changes` → lines, `diff` → diff,
//! `symbol` → block, `op: delete|move` → file); one replacement or one line
//! change may also be written inline (`old`/`new`, `from`/`to`/`text`).

use dove_llm::Json;

use super::{
    outcome::{Failure, kind},
    version::parse_version,
};
use crate::tools::{numbered, util};

/// Changes one call may carry. A refactor over 64 files is a job for a
/// script or `lsp` rename; the cap keeps a runaway call from building a
/// megabyte-long result.
pub const MAX_ENTRIES: usize = 64;
/// Replacements or line changes in one entry: 100 is more than any planned
/// change to one file needs, and bounds the work a bad call can cause.
pub const MAX_ITEMS: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub old: String,
    pub new: String,
    pub all: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineChange {
    pub from: u32,
    pub to: u32,
    /// The first and last line of the range as the agent saw them (one
    /// entry for a one-line range); for an insert, the line before and the
    /// line after the gap. Empty: not given.
    pub expect: Vec<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockOp {
    Replace,
    Delete,
    InsertBefore,
    InsertAfter,
}

impl BlockOp {
    pub fn word(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Delete => "delete",
            Self::InsertBefore => "insert_before",
            Self::InsertAfter => "insert_after",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Replace(Vec<Pair>),
    Lines {
        version: String,
        changes: Vec<LineChange>,
    },
    /// A unified diff, for `path` when its headers name none.
    Diff(String),
    Block {
        version: String,
        symbol: String,
        line: Option<u32>,
        op: BlockOp,
        text: String,
    },
    Delete,
    Move {
        to: String,
    },
}

/// One entry of a call.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// `files[2]` in a multi-file call, empty otherwise: how messages name it.
    pub label: String,
    pub path: Option<String>,
    pub kind: Kind,
}

impl Entry {
    /// `files[2] (src/a.rs): ` or empty.
    pub fn prefix(&self, inner: &str) -> String {
        match (self.label.is_empty(), inner.is_empty()) {
            (true, true) => String::new(),
            (true, false) => format!("{inner}: "),
            (false, true) => format!("{}: ", self.label),
            (false, false) => format!("{}.{inner}: ", self.label),
        }
    }
}

fn fail(message: impl Into<String>) -> Failure {
    Failure::new(kind::ARGS, message)
}

/// Text that may come as a string or a list of lines.
fn text_field(value: &Json, key: &str) -> Option<String> {
    match value.get(key)? {
        Json::String(text) => Some(util::normalize_to_lf(text).into_owned()),
        Json::Array(lines) => {
            let lines: Option<Vec<&str>> = lines.iter().map(Json::as_str).collect();
            lines.map(|lines| lines.join("\n"))
        }
        _ => None,
    }
}

fn line_number(value: &Json, key: &str, at: &str) -> Result<u32, Failure> {
    match util::num_arg(value, key) {
        Some(n) if n >= 0.0 && n.fract() == 0.0 && n <= u32::MAX as f64 => Ok(n as u32),
        Some(_) => Err(fail(format!("{at}`{key}` must be a line number."))),
        None => Err(fail(format!("{at}`{key}` is required."))),
    }
}

fn version_field(value: &Json, at: &str) -> Result<String, Failure> {
    let Some(raw) = util::str_arg(value, "version").map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Err(Failure::new(
            kind::NO_VERSION,
            format!("{at}`version` is required: the version your read of the file ended with (like v3K7Q9A)."),
        ));
    };
    parse_version(raw).ok_or_else(|| fail(format!("{at}`version` \"{raw}\" is not a version; versions look like v3K7Q9A.")))
}

fn checked_text(text: String, at: &str, field: &str) -> Result<String, Failure> {
    if numbered::looks_numbered(&text) {
        return Err(Failure::new(kind::NUMBERED, format!("{at}{}", numbered::numbered_refusal(field))));
    }
    Ok(text)
}

fn pair(value: &Json, at: &str) -> Result<Pair, Failure> {
    let old = text_field(value, "old").ok_or_else(|| fail(format!("{at}`old` is required: the exact text to replace.")))?;
    let new =
        text_field(value, "new").ok_or_else(|| fail(format!("{at}`new` is required: the text to put in its place (\"\" removes it).")))?;
    if old.is_empty() {
        return Err(fail(format!(
            "{at}`old` is empty. To add text, include a line next to it in `old` and `new`; to create a file, use write."
        )));
    }
    let new = checked_text(new, at, "new")?;
    Ok(Pair { old, new, all: util::bool_arg(value, "all").unwrap_or(false) })
}

fn line_change(value: &Json, at: &str) -> Result<LineChange, Failure> {
    let from = line_number(value, "from", at)?;
    if from == 0 {
        return Err(fail(format!("{at}`from` counts from 1.")));
    }
    let to = line_number(value, "to", at)?;
    if to + 1 < from {
        return Err(fail(format!("{at}`to` ({to}) is before `from` ({from}). To insert before line {from}, send to = {}.", from - 1)));
    }
    let expect = match value.get("expect") {
        None | Some(Json::Null) => Vec::new(),
        Some(Json::String(line)) => vec![line.clone()],
        Some(Json::Array(lines)) if (1..=2).contains(&lines.len()) && lines.iter().all(Json::is_string) => {
            lines.iter().filter_map(Json::as_str).map(str::to_owned).collect()
        }
        Some(_) => return Err(fail(format!("{at}`expect` is [first line, last line] of the range, as text."))),
    };
    if to >= from && expect.is_empty() {
        return Err(Failure::new(
            kind::NO_EXPECT,
            format!("{at}`expect` is required: [line {from}, line {to}] as you read them, so the change can't land on the wrong lines."),
        ));
    }
    let text = text_field(value, "text").ok_or_else(|| fail(format!("{at}`text` is required: the new lines (\"\" deletes the range).")))?;
    Ok(LineChange { from, to, expect, text: checked_text(text, at, "text")? })
}

/// The list under `key`, each item parsed by `item`; or the entry itself
/// as the one item when it has `inline` instead.
fn items<T>(value: &Json, key: &str, inline: &str, item: impl Fn(&Json, &str) -> Result<T, Failure>) -> Result<Vec<T>, Failure> {
    match value.get(key) {
        Some(Json::Array(list)) if !list.is_empty() => {
            if list.len() > MAX_ITEMS {
                return Err(fail(format!("`{key}` holds {} items; at most {MAX_ITEMS} fit one call.", list.len())));
            }
            list.iter().enumerate().map(|(at, value)| item(value, &format!("{key}[{at}]: "))).collect()
        }
        Some(_) => Err(fail(format!("`{key}` must be a non-empty list."))),
        None if value.get(inline).is_some() => Ok(vec![item(value, "")?]),
        None => Err(fail(format!("`{key}` is required."))),
    }
}

fn entry(value: &Json, label: String) -> Result<Entry, Failure> {
    let at = if label.is_empty() { String::new() } else { format!("{label}: ") };
    if !value.is_object() {
        return Err(fail(format!("{at}each change is an object like {{\"kind\": \"replace\", \"path\": …}}.")));
    }
    let path = util::str_arg(value, "path").map(str::trim).filter(|path| !path.is_empty()).map(str::to_owned);
    let op = util::str_arg(value, "op").map(str::trim);
    let kind = match util::str_arg(value, "kind").map(|kind| kind.trim().to_ascii_lowercase()) {
        Some(kind) => kind,
        None if value.get("edits").is_some() || value.get("old").is_some() => "replace".into(),
        None if value.get("changes").is_some() || value.get("from").is_some() => "lines".into(),
        None if value.get("diff").is_some() => "diff".into(),
        None if value.get("symbol").is_some() => "block".into(),
        None if matches!(op, Some("delete" | "move")) => "file".into(),
        None => return Err(fail(format!("{at}`kind` is required: replace, lines, diff, block or file."))),
    };
    let need_path = |path: Option<String>| path.ok_or_else(|| fail(format!("{at}`path` is required.")));
    let kind = match kind.as_str() {
        "replace" => Kind::Replace(items(value, "edits", "old", pair).map_err(|failure| failure.under(&at))?),
        "lines" => {
            let version = version_field(value, &at)?;
            Kind::Lines { version, changes: items(value, "changes", "from", line_change).map_err(|failure| failure.under(&at))? }
        }
        "diff" => {
            let diff = text_field(value, "diff")
                .filter(|diff| !diff.trim().is_empty())
                .ok_or_else(|| fail(format!("{at}`diff` is required: a unified diff.")))?;
            Kind::Diff(diff)
        }
        "block" => {
            let version = version_field(value, &at)?;
            let symbol = util::str_arg(value, "symbol")
                .map(str::trim)
                .filter(|symbol| !symbol.is_empty())
                .ok_or_else(|| fail(format!("{at}`symbol` is required: the name of the function, class, struct or method.")))?;
            let op = match op {
                Some("replace") | None => BlockOp::Replace,
                Some("delete") => BlockOp::Delete,
                Some("insert_before") => BlockOp::InsertBefore,
                Some("insert_after") => BlockOp::InsertAfter,
                Some(other) => {
                    return Err(fail(format!("{at}`op` \"{other}\" is not one of replace, delete, insert_before, insert_after.")));
                }
            };
            let text = text_field(value, "text").unwrap_or_default();
            if op != BlockOp::Delete && text.trim().is_empty() {
                return Err(fail(format!("{at}`text` is required for op {}.", op.word())));
            }
            let line = match util::num_arg(value, "line") {
                Some(n) if n >= 1.0 && n.fract() == 0.0 => Some(n as u32),
                Some(_) => return Err(fail(format!("{at}`line` must be a line number."))),
                None => None,
            };
            Kind::Block { version, symbol: symbol.to_owned(), line, op, text: checked_text(text, &at, "text")? }
        }
        "file" => match op {
            Some("delete") => Kind::Delete,
            Some("move") => {
                let to = util::str_arg(value, "to")
                    .map(str::trim)
                    .filter(|to| !to.is_empty())
                    .ok_or_else(|| fail(format!("{at}`to` is required to move a file.")))?;
                Kind::Move { to: to.to_owned() }
            }
            _ => return Err(fail(format!("{at}`op` is delete or move for kind file."))),
        },
        other => return Err(fail(format!("{at}`kind` \"{other}\" is not one of replace, lines, diff, block, file."))),
    };
    let path = match &kind {
        Kind::Diff(_) => path,
        _ => Some(need_path(path)?),
    };
    Ok(Entry { label, path, kind })
}

/// Every entry of a call, in order.
pub fn parse(args: &Json) -> Result<Vec<Entry>, Failure> {
    match args.get("files") {
        Some(Json::Array(files)) if !files.is_empty() => {
            if files.len() > MAX_ENTRIES {
                return Err(fail(format!("`files` holds {} changes; at most {MAX_ENTRIES} fit one call.", files.len())));
            }
            files.iter().enumerate().map(|(at, value)| entry(value, format!("files[{at}]"))).collect()
        }
        Some(_) => Err(fail("`files` must be a non-empty list of changes.")),
        None => Ok(vec![entry(args, String::new())?]),
    }
}

/// Drop the replacements whose `old` and `new` are the same, and entries
/// left with none: they change nothing. Returns how many were dropped.
pub fn drop_no_ops(entries: &mut Vec<Entry>) -> usize {
    let mut dropped = 0;
    for entry in entries.iter_mut() {
        if let Kind::Replace(pairs) = &mut entry.kind {
            let before = pairs.len();
            pairs.retain(|pair| pair.old != pair.new);
            dropped += before - pairs.len();
        }
    }
    entries.retain(|entry| !matches!(&entry.kind, Kind::Replace(pairs) if pairs.is_empty()));
    dropped
}

/// The lines of an entry's new text: one final newline ends the last line
/// rather than adding an empty one, and `""` is no lines.
pub fn text_lines(text: &str) -> Vec<String> {
    util::split_lines(text).into_iter().map(str::to_owned).collect()
}
