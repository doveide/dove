//! State shared across all Vim-enabled editors: registers, marks, jump list,
//! last character find, last search, and user options.

use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::mappings::{VimConfig, VimMapping};

/// Clipboard synchronization mode for yank/delete/put.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardOption {
    /// Keep yanks internal to Vim registers (`"` / `0..9` / `a..z`) unless `+`/`*` is named.
    Unnamed,
    /// Mirror unnamed yanks/deletes to the OS system clipboard (`clipboard=unnamedplus`).
    #[default]
    System,
}

/// Content stored in a single Vim register.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RegisterEntry {
    pub text: String,
    pub linewise: bool,
}

impl RegisterEntry {
    pub fn new(text: impl Into<String>, linewise: bool) -> Self {
        Self { text: text.into(), linewise }
    }
}

/// A named buffer mark (`m{a-z}`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Mark {
    pub offset: usize,
    pub line: usize,
}

/// An entry in the Vim jump list.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct JumpEntry {
    pub offset: usize,
}

/// Direction and inclusiveness of an inline character find (`f`/`F`/`t`/`T`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum FindKind {
    ForwardOn,
    BackwardOn,
    ForwardBefore,
    BackwardAfter,
}

impl FindKind {
    pub const fn inverted(self) -> Self {
        match self {
            Self::ForwardOn => Self::BackwardOn,
            Self::BackwardOn => Self::ForwardOn,
            Self::ForwardBefore => Self::BackwardAfter,
            Self::BackwardAfter => Self::ForwardBefore,
        }
    }
}

/// Most recent `f`/`F`/`t`/`T` search, repeated by `;` and `,`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct LastFind {
    pub kind: FindKind,
    pub ch: char,
}

/// Most recent `/` or `?` search pattern.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LastSearch {
    pub pattern: String,
    pub forward: bool,
}

const MAX_JUMP_LIST: usize = 100;

/// Shared Vim state across open editors.
#[derive(Clone, Debug)]
pub struct VimShared {
    registers: BTreeMap<char, RegisterEntry>,
    marks: BTreeMap<char, Mark>,
    jump_list: Vec<JumpEntry>,
    jump_index: usize,
    pub last_find: Option<LastFind>,
    pub last_search: Option<LastSearch>,
    pub clipboard: ClipboardOption,
    pub highlight_yank_ms: u32,
    pub config: VimConfig,
    pub mappings: Vec<VimMapping>,
}

impl Default for VimShared {
    fn default() -> Self {
        let config = VimConfig::default();
        Self {
            registers: BTreeMap::new(),
            marks: BTreeMap::new(),
            jump_list: Vec::new(),
            jump_index: 0,
            last_find: None,
            last_search: None,
            clipboard: config.clipboard,
            highlight_yank_ms: config.highlight_yank_ms,
            config,
            mappings: Vec::new(),
        }
    }
}

impl VimShared {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update active [`VimConfig`] and synchronize derived fields (`clipboard`, `highlight_yank_ms`).
    pub fn set_config(&mut self, config: VimConfig) {
        self.clipboard = config.clipboard;
        self.highlight_yank_ms = config.highlight_yank_ms;
        self.config = config;
    }

    /// Replace all compiled user [`VimMapping`]s (e.g. after `keymap.jsonc` or `settings.jsonc` hot-reload).
    pub fn set_mappings(&mut self, mappings: Vec<VimMapping>) {
        self.mappings = mappings;
    }

    /// Append a single [`VimMapping`] to the active mapping table (later mappings override earlier ones).
    pub fn add_mapping(&mut self, mapping: VimMapping) {
        if !mapping.lhs.is_empty() {
            self.mappings.push(mapping);
        }
    }

    /// Remove all user mappings.
    pub fn clear_mappings(&mut self) {
        self.mappings.clear();
    }

    /// Read a register (`"`, `+`, `*`, `0..=9`, `a..=z`, `_`).
    pub fn register(&self, name: char) -> Option<&RegisterEntry> {
        if name == '_' {
            return None;
        }
        let key = if name.is_ascii_uppercase() { name.to_ascii_lowercase() } else { name };
        self.registers.get(&key)
    }

    /// Write a register entry. Uppercase `A..=Z` appends to the lowercase register.
    /// The black-hole register `_` discards writes.
    pub fn set_register(&mut self, name: char, entry: RegisterEntry) {
        if name == '_' {
            return;
        }
        if name.is_ascii_uppercase() {
            let lower = name.to_ascii_lowercase();
            let existing = self.registers.entry(lower).or_default();
            if existing.linewise || entry.linewise {
                if !existing.text.is_empty() && !existing.text.ends_with('\n') {
                    existing.text.push('\n');
                }
                existing.text.push_str(&entry.text);
                existing.linewise = true;
            } else {
                existing.text.push_str(&entry.text);
            }
            return;
        }
        self.registers.insert(name, entry);
    }

    /// Record a yank or delete into the unnamed register `"`, numbered yank/delete registers,
    /// an optional explicit register, and `+` when system clipboard sync is enabled.
    ///
    /// Returns `Some(text)` when the host should also copy `text` to the OS system clipboard.
    pub fn record_yank_or_delete(
        &mut self,
        explicit_register: Option<char>,
        is_yank: bool,
        text: String,
        linewise: bool,
    ) -> Option<String> {
        if explicit_register == Some('_') {
            return None;
        }
        let entry = RegisterEntry { text: text.clone(), linewise };
        self.set_register('"', entry.clone());
        if is_yank {
            self.set_register('0', entry.clone());
        } else if linewise || text.contains('\n') {
            // Shift numbered delete history `1..=9`.
            for n in (2..=9u8).rev() {
                let prev = char::from(b'0' + (n - 1));
                let cur = char::from(b'0' + n);
                if let Some(val) = self.registers.get(&prev).cloned() {
                    self.registers.insert(cur, val);
                }
            }
            self.set_register('1', entry.clone());
        }

        let mut to_system = self.clipboard == ClipboardOption::System;
        if let Some(reg) = explicit_register {
            self.set_register(reg, entry.clone());
            if reg == '+' || reg == '*' {
                to_system = true;
            }
        }
        if to_system {
            self.set_register('+', entry);
            Some(text)
        } else {
            None
        }
    }

    /// Store a mark (`a..=z`).
    pub fn set_mark(&mut self, name: char, mark: Mark) {
        self.marks.insert(name, mark);
    }

    /// Look up a mark (`a..=z`).
    pub fn mark(&self, name: char) -> Option<Mark> {
        self.marks.get(&name).copied()
    }

    /// Adjust stored mark byte offsets after an edit replacing `range` with `new_len` bytes.
    pub fn adjust_marks_for_edit(&mut self, range: &Range<usize>, new_len: usize) {
        let old_len = range.end.saturating_sub(range.start);
        for mark in self.marks.values_mut() {
            if mark.offset >= range.end {
                mark.offset = mark.offset - old_len + new_len;
            } else if mark.offset > range.start {
                mark.offset = range.start;
            }
        }
        for jump in &mut self.jump_list {
            if jump.offset >= range.end {
                jump.offset = jump.offset - old_len + new_len;
            } else if jump.offset > range.start {
                jump.offset = range.start;
            }
        }
    }

    /// Push a position onto the jump list.
    pub fn push_jump(&mut self, offset: usize) {
        if self.jump_list.last().is_some_and(|j| j.offset == offset) {
            return;
        }
        self.jump_list.truncate(self.jump_index);
        self.jump_list.push(JumpEntry { offset });
        if self.jump_list.len() > MAX_JUMP_LIST {
            self.jump_list.remove(0);
        }
        self.jump_index = self.jump_list.len();
    }

    /// All jump list entries (oldest to newest).
    pub fn jump_list(&self) -> &[JumpEntry] {
        &self.jump_list
    }
}
