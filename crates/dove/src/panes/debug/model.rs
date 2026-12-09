//! The debugger's plain data: breakpoints as the user set them (persisted
//! per project), how adapters' paths are compared with dove's, how values
//! are coloured, and thread names cleaned for the list. No GPUI here.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// A breakpoint as the user set it. Lines are 1-based.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakpointSpec {
    pub path: PathBuf,
    pub line: u32,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Break only when this expression is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    /// Break only on these hits (`5`, `>= 5`, `% 2`, as the adapter takes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    /// A logpoint: print this (with `{expression}` parts) instead of
    /// breaking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

fn yes() -> bool {
    true
}

impl BreakpointSpec {
    pub fn new(path: PathBuf, line: u32) -> Self {
        Self {
            path,
            line,
            enabled: true,
            condition: None,
            hit_condition: None,
            log_message: None,
        }
    }

    /// What kind of mark the gutter draws.
    pub fn kind(&self) -> BreakpointKind {
        if self.log_message.is_some() {
            BreakpointKind::Logpoint
        } else if self.condition.is_some() || self.hit_condition.is_some() {
            BreakpointKind::Conditional
        } else {
            BreakpointKind::Plain
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakpointKind {
    Plain,
    Conditional,
    Logpoint,
}

/// Which of a breakpoint's settings an edit changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BreakpointField {
    Condition,
    HitCondition,
    LogMessage,
}

impl BreakpointField {
    pub fn label(self) -> &'static str {
        match self {
            BreakpointField::Condition => "Condition",
            BreakpointField::HitCondition => "Hit count",
            BreakpointField::LogMessage => "Log message",
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            BreakpointField::Condition => "Break when this expression is true",
            BreakpointField::HitCondition => "Break on this hit: 5, >= 5, % 3",
            BreakpointField::LogMessage => "Log this instead of breaking: id = {id}",
        }
    }

    /// What the field does, at the right of its input.
    pub fn hint(self) -> &'static str {
        match self {
            BreakpointField::Condition => "Stops only when this is true",
            BreakpointField::HitCondition => "Stops only on these hits",
            BreakpointField::LogMessage => "Prints this instead of stopping",
        }
    }

    pub fn get(self, spec: &BreakpointSpec) -> Option<&str> {
        match self {
            BreakpointField::Condition => spec.condition.as_deref(),
            BreakpointField::HitCondition => spec.hit_condition.as_deref(),
            BreakpointField::LogMessage => spec.log_message.as_deref(),
        }
    }

    pub fn set(self, spec: &mut BreakpointSpec, value: Option<String>) {
        let value = value.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty());
        match self {
            BreakpointField::Condition => spec.condition = value,
            BreakpointField::HitCondition => spec.hit_condition = value,
            BreakpointField::LogMessage => spec.log_message = value,
        }
    }
}

/// What dove keeps of the debugger per project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Persisted {
    pub breakpoints: Vec<BreakpointSpec>,
    pub watches: Vec<String>,
    /// The exception filters turned on, by adapter (`AdapterId::label`).
    /// An adapter not listed uses its defaults.
    pub exception_filters: BTreeMap<String, Vec<String>>,
}

impl Persisted {
    /// The breakpoints of `path`, in line order.
    pub fn breakpoints_in(&self, path: &Path) -> Vec<&BreakpointSpec> {
        let key = path_key(path);
        let mut found: Vec<&BreakpointSpec> = self
            .breakpoints
            .iter()
            .filter(|breakpoint| path_key(&breakpoint.path) == key)
            .collect();
        found.sort_by_key(|breakpoint| breakpoint.line);
        found
    }

    /// The index of the breakpoint on `line` of `path`.
    pub fn find(&self, path: &Path, line: u32) -> Option<usize> {
        let key = path_key(path);
        self.breakpoints
            .iter()
            .position(|breakpoint| breakpoint.line == line && path_key(&breakpoint.path) == key)
    }

    /// Add a breakpoint on `line`, or remove the one there. Returns whether
    /// there is one now.
    pub fn toggle(&mut self, path: &Path, line: u32) -> bool {
        match self.find(path, line) {
            Some(ix) => {
                self.breakpoints.remove(ix);
                false
            }
            None => {
                self.breakpoints.push(BreakpointSpec::new(path.to_path_buf(), line));
                true
            }
        }
    }

    /// The breakpoints of `path` moved with edits: `lines` are their new
    /// lines, in the order [`Self::breakpoints_in`] gave them. Breakpoints
    /// that landed on one line merge. Returns whether anything moved.
    pub fn relocate(&mut self, path: &Path, lines: &[u32]) -> bool {
        let key = path_key(path);
        let mut order: Vec<usize> = (0..self.breakpoints.len())
            .filter(|&ix| path_key(&self.breakpoints[ix].path) == key)
            .collect();
        if order.len() != lines.len() {
            return false;
        }
        order.sort_by_key(|&ix| self.breakpoints[ix].line);
        let mut changed = false;
        for (&ix, &line) in order.iter().zip(lines) {
            if self.breakpoints[ix].line != line {
                self.breakpoints[ix].line = line;
                changed = true;
            }
        }
        if changed {
            let mut seen = std::collections::HashSet::new();
            self.breakpoints
                .retain(|breakpoint| path_key(&breakpoint.path) != key || seen.insert(breakpoint.line));
        }
        changed
    }

    /// The files with breakpoints, each once.
    pub fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = Vec::new();
        for breakpoint in &self.breakpoints {
            if !files.iter().any(|file| path_key(file) == path_key(&breakpoint.path)) {
                files.push(breakpoint.path.clone());
            }
        }
        files
    }
}

/// How paths are told apart: adapters report the same file with other
/// slashes, case (where the file system ignores it) or a `\\?\` prefix.
pub fn path_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    dove_os::paths::path_key(Path::new(text)).to_string_lossy().into_owned()
}

/// Whether `path` is in the project at `root`, folder by folder: a sibling
/// whose name starts with the project's (`dove-kit` beside `dove`) is not.
pub fn in_project(root: &Path, path: &Path) -> bool {
    dove_os::paths::within(Path::new(&path_key(root)), Path::new(&path_key(path)))
}

/// How a value is coloured: by what it looks like, since adapters give
/// values as text in their language's syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    String,
    Number,
    /// `nil`, `null`, `None`, `nullptr`, `undefined`, a null pointer.
    Nil,
    Bool,
    /// Structs, arrays, pointers to something, and anything else.
    Other,
}

pub fn value_kind(value: &str) -> ValueKind {
    let value = value.trim();
    match value {
        "nil" | "null" | "None" | "nullptr" | "NULL" | "undefined" | "<nil>" | "0x0000000000000000"
        | "0x00000000" => return ValueKind::Nil,
        "true" | "false" | "True" | "False" => return ValueKind::Bool,
        _ => {}
    }
    if value.starts_with('"') || value.starts_with('\'') || value.starts_with("u8\"") || value.starts_with("L\"") {
        return ValueKind::String;
    }
    // Go's typed nils print as `error(nil)`, `(*Order)(nil)`.
    if value.ends_with("(nil)") || value.ends_with("nil>") {
        return ValueKind::Nil;
    }
    let digits = value.strip_prefix('-').unwrap_or(value);
    let numeric = !digits.is_empty()
        && (digits.parse::<f64>().is_ok()
            || digits
                .strip_prefix("0x")
                .is_some_and(|hex| !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())));
    // A char's value next to its number: `97 'a'`.
    let char_value = value
        .split_once(' ')
        .is_some_and(|(number, rest)| number.parse::<i64>().is_ok() && rest.starts_with('\''));
    if numeric || char_value {
        return ValueKind::Number;
    }
    ValueKind::Other
}

/// A thread's name as the list shows it: Delve's `* [Go 18] main.main
/// (Thread 1234)` becomes `main.main`; others are kept, trimmed.
pub fn thread_label(name: &str) -> String {
    let mut name = name.trim();
    name = name.strip_prefix("* ").unwrap_or(name);
    if let Some(rest) = name.strip_prefix("[Go ")
        && let Some((_, rest)) = rest.split_once("] ")
    {
        name = rest;
    }
    if let Some(open) = name.rfind(" (Thread ")
        && name.ends_with(')')
    {
        name = &name[..open];
    }
    name.trim().to_owned()
}

/// `{store, log}` for a value that is too long for one row: the first
/// line, cut at `max` characters with an ellipsis.
pub fn one_line(value: &str, max: usize) -> String {
    let line = value.lines().next().unwrap_or_default();
    let mut chars = line.char_indices();
    match chars.nth(max) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None if value.contains('\n') => format!("{line}…"),
        None => line.to_owned(),
    }
}

/// `handler.go:20` for a frame or breakpoint row.
pub fn place(path: &Path, line: u32) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    if line == 0 { name } else { format!("{name}:{line}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    fn p(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    #[test]
    fn toggling_and_finding_breakpoints() {
        let mut persisted = Persisted::default();
        assert!(persisted.toggle(&p("/src/handler.go"), 19));
        assert!(persisted.toggle(&p("/src/handler.go"), 21));
        assert!(persisted.toggle(&p("/src/store.go"), 4));
        assert_eq!(
            persisted
                .breakpoints_in(&p("/src/handler.go"))
                .iter()
                .map(|breakpoint| breakpoint.line)
                .collect::<Vec<_>>(),
            vec![19, 21]
        );
        assert!(!persisted.toggle(&p("/src/handler.go"), 19));
        assert_eq!(persisted.breakpoints.len(), 2);
        assert_eq!(persisted.files(), vec![p("/src/handler.go"), p("/src/store.go")]);
    }

    #[test]
    fn relocating_follows_edits_and_merges() {
        let mut persisted = Persisted::default();
        persisted.toggle(&p("/a.c"), 10);
        persisted.toggle(&p("/a.c"), 5);
        persisted.toggle(&p("/b.c"), 5);
        // Two lines inserted above both.
        assert!(persisted.relocate(&p("/a.c"), &[7, 12]));
        let lines: Vec<u32> = persisted.breakpoints_in(&p("/a.c")).iter().map(|b| b.line).collect();
        assert_eq!(lines, vec![7, 12]);
        assert!(!persisted.relocate(&p("/a.c"), &[7, 12]));
        // The lines between them deleted: both on one line, one kept.
        assert!(persisted.relocate(&p("/a.c"), &[7, 7]));
        assert_eq!(persisted.breakpoints_in(&p("/a.c")).len(), 1);
        // Another file untouched; a stale count changes nothing.
        assert_eq!(persisted.breakpoints_in(&p("/b.c"))[0].line, 5);
        assert!(!persisted.relocate(&p("/b.c"), &[1, 2]));
    }

    #[test]
    fn breakpoint_kinds_and_fields() {
        let mut spec = BreakpointSpec::new(p("/a.go"), 3);
        assert_eq!(spec.kind(), BreakpointKind::Plain);
        BreakpointField::HitCondition.set(&mut spec, Some(" >= 5 ".into()));
        assert_eq!(spec.hit_condition.as_deref(), Some(">= 5"));
        assert_eq!(spec.kind(), BreakpointKind::Conditional);
        BreakpointField::LogMessage.set(&mut spec, Some("id = {id}".into()));
        assert_eq!(spec.kind(), BreakpointKind::Logpoint);
        BreakpointField::LogMessage.set(&mut spec, Some("  ".into()));
        assert_eq!(spec.log_message, None);
        // Older files without `enabled` load as enabled.
        let loaded: BreakpointSpec = serde_json::from_str(r#"{"path": "/a.go", "line": 3}"#).unwrap();
        assert!(loaded.enabled);
    }

    #[test]
    #[cfg(windows)]
    fn windows_paths_compare_loosely() {
        assert_eq!(path_key(&p(r"C:\Src\Main.cpp")), path_key(&p("c:/src/main.cpp")));
        assert_eq!(path_key(&p(r"\\?\C:\src\main.cpp")), path_key(&p(r"C:\src\main.cpp")));
    }

    #[test]
    fn values_are_classified() {
        assert_eq!(value_kind("4182"), ValueKind::Number);
        assert_eq!(value_kind("-3.5"), ValueKind::Number);
        assert_eq!(value_kind("0x1f"), ValueKind::Number);
        assert_eq!(value_kind("97 'a'"), ValueKind::Number);
        assert_eq!(value_kind("\"sql: no rows in result set\""), ValueKind::String);
        assert_eq!(value_kind("'x'"), ValueKind::String);
        assert_eq!(value_kind("nil"), ValueKind::Nil);
        assert_eq!(value_kind("(*Order)(nil)"), ValueKind::Nil);
        assert_eq!(value_kind("None"), ValueKind::Nil);
        assert_eq!(value_kind("true"), ValueKind::Bool);
        assert_eq!(value_kind("{GET /orders/4182}"), ValueKind::Other);
        assert_eq!(value_kind("[]string len: 1"), ValueKind::Other);
    }

    #[test]
    fn thread_labels_and_rows() {
        assert_eq!(thread_label("* [Go 18] api.(*Handler).GetOrder (Thread 4412)"), "api.(*Handler).GetOrder");
        assert_eq!(thread_label("[Go 1] main.main"), "main.main");
        assert_eq!(thread_label("Thread 1"), "Thread 1");
        assert_eq!(one_line("abcdef", 3), "abc…");
        assert_eq!(one_line("ab\ncd", 10), "ab…");
        assert_eq!(one_line("ab", 10), "ab");
        assert_eq!(place(&p("/x/handler.go"), 20), "handler.go:20");
    }

    #[test]
    fn a_sibling_folder_named_like_the_project_is_not_in_it() {
        let root = p("/home/me/dove");
        assert!(in_project(&root, &p("/home/me/dove/crates/vt/parser.rs")));
        assert!(!in_project(&root, &p("/home/me/dove-kit/src/lib.rs")), "a path dependency beside it");
        assert!(!in_project(&root, &p("/home/me/other.rs")));
    }
}
