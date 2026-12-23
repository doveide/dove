//! Standalone `keymap.jsonc` discovery, permissive JSONC loading with
//! structured diagnostics, structured document editing with atomic writes,
//! legacy `keyboard.bindings` migration, and live Draft 2019-09 JSON Schema
//! generation.
//!
//! All types and functions here are 100% GPUI-free.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fmt,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context as _, Result};
use dove_config::{jsonc, paths};
use dove_types::{CommandId, KeyBindingContextPredicate};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    keymap::{BindingSource, KeyBindingEntry, parse_sequence},
    registry::{CommandInvocation, CommandRegistry},
};

/// Preferred keymap filename (JSON with comments and trailing commas).
pub const KEYMAP_JSONC: &str = "keymap.jsonc";

/// Alternate keymap filename, supported seamlessly when already present.
pub const KEYMAP_JSON: &str = "keymap.json";

/// Well-known focus context identifiers exposed in Dove's keymap schema and UI.
pub const KNOWN_CONTEXT_KEYS: &[&str] = &[
    "Workspace",
    "Editor",
    "VimControl",
    "Terminal",
    "ProjectPanel",
    "DoveWorkspace",
    "DoveFile",
    "DoveComposer",
    "DoveChanges",
    "DoveCommit",
    "DoveImage",
    "DoveFlowCanvas",
    "DoveEmptyEditor",
    "DoveExplorer",
    "DoveRequest",
    "DoveAgentsPanel",
    "DoveNeedsYou",
    "AgentsPage",
    "vim_mode",
    "menu",
    "not_editing",
    "inline_suggestion",
];

/// Friendly starter template written when creating a fresh `keymap.jsonc`.
pub const STARTER_KEYMAP_JSONC: &str = r#"// Dove keymap — comments and trailing commas are supported.
// Changes apply automatically when saved.
//
// Each section targets an optional `context` predicate (supporting `&&`, `||`,
// `!`, `==`, `!=`, and `>`). Multi-keystroke chords are space-separated
// (`"ctrl-k ctrl-s"`, `"space f f"`). Set a binding to `null` or use `"unbind"`
// to remove a default shortcut; use `["command::Id", args]` to pass JSON args.
//
// Example:
// [
//   {
//     "context": "Editor && vim_mode == normal",
//     "bindings": {
//       "space f f": "dove::FileFinder",
//       "ctrl-w v": "dove::SplitRight",
//       "space y g": ["vim::SendKeys", "m z g g V G y ` z"],
//       "space t": ["task::Spawn", { "name": "test" }],
//       "ctrl-k": null,
//     },
//   },
//   {
//     "context": "Workspace",
//     "unbind": {
//       "ctrl-k": "dove::CommandPalette",
//     },
//   },
// ]
[
]
"#;

static KEYMAP_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the process-wide lock serializing atomic writes to `keymap.jsonc`.
pub fn lock_keymap_write() -> MutexGuard<'static, ()> {
    KEYMAP_WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether `name` is one of Dove's keymap filenames (`keymap.jsonc` or `keymap.json`).
pub fn is_keymap_filename(name: &OsStr) -> bool {
    name == KEYMAP_JSONC || name == KEYMAP_JSON
}

/// Resolve the keymap file inside `dir`:
/// 1. `dir/keymap.jsonc` if it exists (or if neither exists yet).
/// 2. `dir/keymap.json` if only `keymap.json` exists.
pub fn resolve_keymap_file(dir: &Path) -> PathBuf {
    let jsonc = dir.join(KEYMAP_JSONC);
    if jsonc.exists() {
        return jsonc;
    }
    let json = dir.join(KEYMAP_JSON);
    if json.exists() {
        return json;
    }
    jsonc
}

/// Resolve the user's keymap file (`<config>/dove/keymap.jsonc`, falling back
/// to `<config>/dove/keymap.json` if only that file exists).
pub fn user_keymap_file() -> PathBuf {
    resolve_keymap_file(&paths::user_config_dir())
}

/// Ensure a keymap file exists at `path`, writing [`STARTER_KEYMAP_JSONC`]
/// atomically if missing.
pub fn ensure_keymap_file(path: &Path) -> Result<()> {
    let _guard = lock_keymap_write();
    if path.exists() {
        return Ok(());
    }
    paths::write_text_atomic(path, STARTER_KEYMAP_JSONC)
}

/// Severity of a diagnostic recorded while permissively loading `keymap.jsonc`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapDiagnosticSeverity {
    Error,
    Warning,
}

/// A structured validation problem found while loading a keymap section or entry.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct KeymapDiagnostic {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub message: String,
    pub severity: KeymapDiagnosticSeverity,
}

impl KeymapDiagnostic {
    pub fn error(section_index: Option<usize>, key: Option<String>, message: impl Into<String>) -> Self {
        Self { section_index, key, message: message.into(), severity: KeymapDiagnosticSeverity::Error }
    }

    pub fn warning(section_index: Option<usize>, key: Option<String>, message: impl Into<String>) -> Self {
        Self { section_index, key, message: message.into(), severity: KeymapDiagnosticSeverity::Warning }
    }

    /// Concise human-readable summary suitable for banners and logs.
    pub fn summary(&self) -> String {
        match (self.section_index, self.key.as_deref()) {
            (Some(sec), Some(key)) => format!("section #{} ({key}): {}", sec + 1, self.message),
            (Some(sec), None) => format!("section #{}: {}", sec + 1, self.message),
            (None, Some(key)) => format!("{key}: {}", self.message),
            (None, None) => self.message.clone(),
        }
    }
}

impl fmt::Display for KeymapDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// One section in `keymap.jsonc`, grouping bindings and unbinds under an
/// optional focus `context` predicate.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeymapSection {
    /// Optional context predicate string such as `"Editor && vim_mode == normal"`.
    pub context: Option<String>,
    /// Key sequence -> `Some(invocation)` to bind, or `None` (`null`) to unbind.
    pub bindings: BTreeMap<String, Option<CommandInvocation>>,
    /// Key sequence -> optional action name (`Some("dove::CommandPalette")`, or
    /// `None` for any action) to explicitly unbind in this context.
    pub unbind: BTreeMap<String, Option<String>>,
}

impl KeymapSection {
    pub fn new(context: Option<String>) -> Self {
        Self { context: normalize_context(context.as_deref()), bindings: BTreeMap::new(), unbind: BTreeMap::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.unbind.is_empty()
    }

    /// Convert this section to its canonical JSON representation for writing.
    pub fn to_json_value(&self) -> Value {
        let mut obj = Map::new();
        if let Some(ctx) = &self.context {
            obj.insert("context".to_owned(), Value::String(ctx.clone()));
        }
        if !self.bindings.is_empty() {
            let mut map = Map::new();
            for (keys, rhs) in &self.bindings {
                let val = match rhs {
                    None => Value::Null,
                    Some(inv) => match &inv.args {
                        None => Value::String(inv.id.0.clone()),
                        Some(args) => Value::Array(vec![Value::String(inv.id.0.clone()), args.clone()]),
                    },
                };
                map.insert(keys.clone(), val);
            }
            obj.insert("bindings".to_owned(), Value::Object(map));
        }
        if !self.unbind.is_empty() {
            let mut map = Map::new();
            for (keys, action) in &self.unbind {
                let val = match action {
                    Some(id) => Value::String(id.clone()),
                    None => Value::Null,
                };
                map.insert(keys.clone(), val);
            }
            obj.insert("unbind".to_owned(), Value::Object(map));
        }
        Value::Object(obj)
    }
}

/// Outcome of permissively loading a `keymap.jsonc` source or file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeymapLoadResult {
    pub entries: Vec<KeyBindingEntry>,
    pub sections: Vec<KeymapSection>,
    pub diagnostics: Vec<KeymapDiagnostic>,
    pub parse_error: Option<jsonc::ParseError>,
}

impl KeymapLoadResult {
    pub fn has_errors(&self) -> bool {
        self.parse_error.is_some() || self.diagnostics.iter().any(|d| d.severity == KeymapDiagnosticSeverity::Error)
    }
}

fn normalize_context(ctx: Option<&str>) -> Option<String> {
    ctx.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Parse a `keymap.jsonc` string permissively.
///
/// - Comments (`//`, `/* */`), trailing commas, and UTF-8 BOMs are supported.
/// - Empty or comments-only files yield an empty, error-free result.
/// - Invalid context predicates, invalid keystrokes, malformed binding values,
///   and unknown commands (when `registry` is supplied) record structured
///   [`KeymapDiagnostic`]s **without** dropping valid entries in the same
///   section or other sections.
pub fn parse_keymap_jsonc(source: &str, source_layer: BindingSource, registry: Option<&CommandRegistry>) -> KeymapLoadResult {
    let masked = jsonc::mask_jsonc(source);
    if masked.trim().is_empty() {
        return KeymapLoadResult::default();
    }

    let root = match jsonc::parse_value(source) {
        Ok(val) => val,
        Err(err) => {
            return KeymapLoadResult { parse_error: Some(err), ..Default::default() };
        }
    };

    let Some(items) = root.as_array() else {
        return KeymapLoadResult {
            parse_error: Some(jsonc::ParseError {
                message: "expected a JSON array of keymap sections at top level".to_owned(),
                line: 1,
                column: 1,
            }),
            ..Default::default()
        };
    };

    let mut result = KeymapLoadResult::default();

    for (section_idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            result.diagnostics.push(KeymapDiagnostic::error(Some(section_idx), None, "keymap section must be a JSON object"));
            continue;
        };

        for field in obj.keys() {
            if !matches!(field.as_str(), "context" | "bindings" | "unbind" | "use_key_equivalents") {
                result.diagnostics.push(KeymapDiagnostic::warning(
                    Some(section_idx),
                    Some(field.clone()),
                    format!("unknown keymap section field `{field}`"),
                ));
            }
        }

        // Parse optional `context` predicate.
        let (context_str, predicate) = match obj.get("context") {
            None | Some(Value::Null) => (None, None),
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    (None, None)
                } else {
                    match KeyBindingContextPredicate::parse(trimmed) {
                        Ok(pred) => (Some(trimmed.to_owned()), Some(pred)),
                        Err(err) => {
                            result.diagnostics.push(KeymapDiagnostic::error(
                                Some(section_idx),
                                Some("context".to_owned()),
                                format!("invalid context predicate `{trimmed}`: {err}"),
                            ));
                            // Skip this section's entries, keep loading other sections.
                            continue;
                        }
                    }
                }
            }
            Some(_) => {
                result.diagnostics.push(KeymapDiagnostic::error(
                    Some(section_idx),
                    Some("context".to_owned()),
                    "`context` must be a string",
                ));
                continue;
            }
        };

        let mut parsed_section = KeymapSection { context: context_str, bindings: BTreeMap::new(), unbind: BTreeMap::new() };

        // Parse optional `unbind` map first so explicit rebindings in the same
        // section naturally layer after unbinds.
        if let Some(unbind_val) = obj.get("unbind")
            && !unbind_val.is_null()
        {
            match unbind_val.as_object() {
                Some(unbind_map) => {
                    for (key_str, rhs) in unbind_map {
                        let keys = match parse_sequence(key_str) {
                            Ok(keys) => keys,
                            Err(err) => {
                                result.diagnostics.push(KeymapDiagnostic::error(
                                    Some(section_idx),
                                    Some(key_str.clone()),
                                    format!("invalid keystroke sequence in `unbind`: {err}"),
                                ));
                                continue;
                            }
                        };
                        match rhs {
                            Value::Null => {
                                parsed_section.unbind.insert(key_str.clone(), None);
                                result.entries.push(KeyBindingEntry::unbind(keys, predicate.clone(), source_layer));
                            }
                            Value::Bool(true) => {
                                parsed_section.unbind.insert(key_str.clone(), None);
                                result.entries.push(KeyBindingEntry::unbind(keys, predicate.clone(), source_layer));
                            }
                            Value::Bool(false) => {
                                // Explicitly disabled unbind entry; no-op.
                            }
                            Value::String(action_id) => {
                                let trimmed = action_id.trim();
                                if trimmed.is_empty() {
                                    result.diagnostics.push(KeymapDiagnostic::error(
                                        Some(section_idx),
                                        Some(key_str.clone()),
                                        "unbind action name cannot be empty",
                                    ));
                                    continue;
                                }
                                let action_name = resolve_and_warn(trimmed, registry, section_idx, key_str, &mut result.diagnostics);
                                parsed_section.unbind.insert(key_str.clone(), Some(action_name));
                                result.entries.push(KeyBindingEntry::unbind(keys, predicate.clone(), source_layer));
                            }
                            _ => {
                                result.diagnostics.push(KeymapDiagnostic::error(
                                    Some(section_idx),
                                    Some(key_str.clone()),
                                    "`unbind` value must be a command string, `null`, or `true`",
                                ));
                            }
                        }
                    }
                }
                None => {
                    result.diagnostics.push(KeymapDiagnostic::error(
                        Some(section_idx),
                        Some("unbind".to_owned()),
                        "`unbind` must be a JSON object mapping key sequences to actions or `null`",
                    ));
                }
            }
        }

        // Parse optional `bindings` map.
        let is_vim_section = parsed_section.context.as_deref().is_some_and(|ctx| ctx.contains("vim_mode") || ctx.contains("VimControl"));
        if let Some(bindings_val) = obj.get("bindings")
            && !bindings_val.is_null()
        {
            match bindings_val.as_object() {
                Some(bindings_map) => {
                    for (key_str, rhs) in bindings_map {
                        let parsed_keys = match parse_sequence(key_str) {
                            Ok(keys) => Some(keys),
                            Err(_) if is_vim_section && key_str.contains('<') && key_str.contains('>') => {
                                // Vim angle-bracket notation (e.g. `<leader>ff`, `<C-h>`, `<S-l>`)
                                // is validated and compiled directly by `dove-vim`.
                                None
                            }
                            Err(err) => {
                                result.diagnostics.push(KeymapDiagnostic::error(
                                    Some(section_idx),
                                    Some(key_str.clone()),
                                    format!("invalid keystroke sequence: {err}"),
                                ));
                                continue;
                            }
                        };
                        match parse_binding_rhs(rhs) {
                            Ok(None) => {
                                parsed_section.bindings.insert(key_str.clone(), None);
                                if let Some(keys) = parsed_keys {
                                    result.entries.push(KeyBindingEntry::unbind(keys, predicate.clone(), source_layer));
                                }
                            }
                            Ok(Some(mut invocation)) => {
                                let resolved =
                                    resolve_and_warn(invocation.id.as_str(), registry, section_idx, key_str, &mut result.diagnostics);
                                invocation.id = CommandId::new(resolved);
                                parsed_section.bindings.insert(key_str.clone(), Some(invocation.clone()));
                                if let Some(keys) = parsed_keys {
                                    result.entries.push(KeyBindingEntry::bind(keys, invocation, predicate.clone(), source_layer));
                                }
                            }
                            Err(msg) => {
                                result.diagnostics.push(KeymapDiagnostic::error(Some(section_idx), Some(key_str.clone()), msg));
                            }
                        }
                    }
                }
                None => {
                    result.diagnostics.push(KeymapDiagnostic::error(
                        Some(section_idx),
                        Some("bindings".to_owned()),
                        "`bindings` must be a JSON object mapping key sequences to commands",
                    ));
                }
            }
        }

        if !parsed_section.is_empty() || parsed_section.context.is_some() {
            result.sections.push(parsed_section);
        }
    }

    result
}

/// Resolve an action ID against `registry` (if provided). Unknown commands emit
/// a warning diagnostic while keeping the binding intact so forward-compatible
/// or extension commands still load cleanly.
fn resolve_and_warn(
    raw_id: &str,
    registry: Option<&CommandRegistry>,
    section_idx: usize,
    key_str: &str,
    diagnostics: &mut Vec<KeymapDiagnostic>,
) -> String {
    let Some(reg) = registry else {
        return raw_id.to_owned();
    };
    let id = CommandId::from(raw_id);
    let canonical = reg.resolve_id(&id);
    if !reg.contains(canonical) && !is_builtin_noop(raw_id) {
        diagnostics.push(KeymapDiagnostic::warning(Some(section_idx), Some(key_str.to_owned()), format!("unknown command `{raw_id}`")));
    }
    canonical.0.clone()
}

fn is_builtin_noop(id: &str) -> bool {
    matches!(id, "zed::NoAction" | "dove::NoAction" | "noop")
}

/// Parse the right-hand side of a `"bindings"` entry:
/// - `null` -> `Ok(None)` (explicit unbind)
/// - `"cmd::Id"` -> `Ok(Some(CommandInvocation::new("cmd::Id")))`
/// - `["cmd::Id"]` -> `Ok(Some(CommandInvocation::new("cmd::Id")))`
/// - `["cmd::Id", args]` -> `Ok(Some(CommandInvocation::with_args("cmd::Id", args)))`
fn parse_binding_rhs(val: &Value) -> Result<Option<CommandInvocation>, String> {
    match val {
        Value::Null => Ok(None),
        Value::String(id) => {
            let trimmed = id.trim();
            if trimmed.is_empty() {
                return Err("command ID cannot be empty".to_owned());
            }
            if is_builtin_noop(trimmed) {
                return Ok(None);
            }
            Ok(Some(CommandInvocation::new(trimmed)))
        }
        Value::Array(items) => {
            if items.is_empty() || items.len() > 2 {
                return Err("parameterized binding array must be [\"command::Id\"] or [\"command::Id\", args]".to_owned());
            }
            let Some(id) = items[0].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err("first element of binding array must be a non-empty command ID string".to_owned());
            };
            if is_builtin_noop(id) {
                return Ok(None);
            }
            if items.len() == 1 || items[1].is_null() {
                Ok(Some(CommandInvocation::new(id)))
            } else {
                Ok(Some(CommandInvocation::with_args(id, items[1].clone())))
            }
        }
        _ => Err("binding value must be a command string, [\"command\", args], or null".to_owned()),
    }
}

/// Read and permissively parse a keymap file from disk.
///
/// If the file does not exist, returns an empty, error-free [`KeymapLoadResult`].
pub fn load_keymap_file(path: &Path, source_layer: BindingSource, registry: Option<&CommandRegistry>) -> KeymapLoadResult {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_keymap_jsonc(&text, source_layer, registry),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => KeymapLoadResult::default(),
        Err(err) => KeymapLoadResult {
            parse_error: Some(jsonc::ParseError { message: format!("could not read {}: {err}", path.display()), line: 1, column: 1 }),
            ..Default::default()
        },
    }
}

/// Structured editable representation of a `keymap.jsonc` file for Settings UI
/// updates, legacy migration, and VS Code / Zed imports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeymapDocument {
    pub sections: Vec<KeymapSection>,
}

impl KeymapDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_sections(sections: Vec<KeymapSection>) -> Self {
        let mut doc = Self { sections };
        doc.prune_empty();
        doc
    }

    /// Parse a JSONC keymap into an editable document.
    ///
    /// Refuses syntactically broken JSONC (returns `Err(ParseError)`) so UI
    /// edits never overwrite a file the user is mid-way through fixing.
    pub fn parse(source: &str) -> Result<Self, jsonc::ParseError> {
        let loaded = parse_keymap_jsonc(source, BindingSource::User, None);
        if let Some(err) = loaded.parse_error {
            return Err(err);
        }
        Ok(Self { sections: loaded.sections })
    }

    /// Load a keymap file from disk. Missing files return an empty document;
    /// syntactically broken files return `Err`.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|err| anyhow::anyhow!("{err}")),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::new()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn section_mut(&mut self, context: Option<&str>) -> &mut KeymapSection {
        let norm = normalize_context(context);
        if let Some(idx) = self.sections.iter().position(|s| s.context == norm) {
            return &mut self.sections[idx];
        }
        self.sections.push(KeymapSection::new(norm));
        self.sections.last_mut().expect("just pushed")
    }

    /// Insert or update a keybinding in the section matching `context`.
    /// Clears any wildcard unbind or named unbind targeting the same action
    /// for `keys` in that section, while preserving named unbinds of other
    /// actions (e.g. during conflict takeover or swapped bindings).
    pub fn upsert_binding(&mut self, context: Option<&str>, keys: &str, invocation: CommandInvocation) {
        let key = keys.trim().to_owned();
        if key.is_empty() {
            return;
        }
        let section = self.section_mut(context);
        if section.unbind.get(&key).is_some_and(|act| act.is_none() || act.as_deref() == Some(invocation.id.as_str())) {
            section.unbind.remove(&key);
        }
        section.bindings.insert(key, Some(invocation));
    }

    /// Record an explicit unbind for `keys` in the section matching `context`.
    /// If `action` is `Some`, writes it under `"unbind"` and only removes an
    /// existing `bindings[keys]` entry if it is `None` or targets `action`
    /// (preserving another action's binding on the same key); otherwise sets
    /// the key to `null` under `"bindings"`.
    pub fn unbind_key(&mut self, context: Option<&str>, keys: &str, action: Option<&str>) {
        let key = keys.trim().to_owned();
        if key.is_empty() {
            return;
        }
        let section = self.section_mut(context);
        match action.map(str::trim).filter(|s| !s.is_empty()) {
            Some(act) => {
                if section.bindings.get(&key).is_some_and(|rhs| rhs.as_ref().is_none_or(|inv| inv.id.as_str() == act)) {
                    section.bindings.remove(&key);
                }
                section.unbind.insert(key, Some(act.to_owned()));
            }
            None => {
                section.bindings.remove(&key);
                section.unbind.remove(&key);
                section.bindings.insert(key, None);
            }
        }
    }

    /// Remove any user binding or unbind for `keys` in the section matching
    /// `context`, pruning empty sections.
    pub fn remove_binding(&mut self, context: Option<&str>, keys: &str) -> bool {
        let norm = normalize_context(context);
        let key = keys.trim();
        let mut removed = false;
        for section in &mut self.sections {
            if section.context == norm {
                removed |= section.bindings.remove(key).is_some();
                removed |= section.unbind.remove(key).is_some();
            }
        }
        self.prune_empty();
        removed
    }

    /// Remove all user bindings and named unbinds targeting `action_id` across
    /// every section (used when resetting an action back to its defaults).
    pub fn remove_action_bindings(&mut self, action_id: &str) -> bool {
        let mut removed = false;
        for section in &mut self.sections {
            let before_b = section.bindings.len();
            section.bindings.retain(|_, rhs| !rhs.as_ref().is_some_and(|inv| inv.id.as_str() == action_id));
            let before_u = section.unbind.len();
            section.unbind.retain(|_, act| act.as_deref() != Some(action_id));
            if section.bindings.len() != before_b || section.unbind.len() != before_u {
                removed = true;
            }
        }
        self.prune_empty();
        removed
    }

    /// Return all user bindings targeting `action_id` as `(context, keys, invocation)`.
    pub fn bindings_for_action(&self, action_id: &str) -> Vec<(Option<&str>, &str, &CommandInvocation)> {
        let mut out = Vec::new();
        for section in &self.sections {
            for (keys, rhs) in &section.bindings {
                if let Some(inv) = rhs
                    && inv.id.as_str() == action_id
                {
                    out.push((section.context.as_deref(), keys.as_str(), inv));
                }
            }
        }
        out
    }

    /// Whether the document customizes `action_id` (via a binding or named unbind).
    pub fn touches_action(&self, action_id: &str) -> bool {
        self.sections.iter().any(|section| {
            section.bindings.values().any(|rhs| rhs.as_ref().is_some_and(|inv| inv.id.as_str() == action_id))
                || section.unbind.values().any(|act| act.as_deref() == Some(action_id))
        })
    }

    /// Merge `incoming` sections into this document, combining sections with
    /// matching normalized `context`.
    pub fn merge_sections(&mut self, incoming: Vec<KeymapSection>) {
        for sec in incoming {
            if sec.is_empty() {
                continue;
            }
            let target = self.section_mut(sec.context.as_deref());
            for (k, act) in sec.unbind {
                let clear_binding = match act.as_deref() {
                    None => true,
                    Some(id) => target.bindings.get(&k).is_some_and(|rhs| rhs.as_ref().is_none_or(|inv| inv.id.as_str() == id)),
                };
                if clear_binding {
                    target.bindings.remove(&k);
                }
                target.unbind.insert(k, act);
            }
            for (k, rhs) in sec.bindings {
                let clear_unbind = match &rhs {
                    None => true,
                    Some(inv) => target.unbind.get(&k).is_some_and(|act| act.is_none() || act.as_deref() == Some(inv.id.as_str())),
                };
                if clear_unbind {
                    target.unbind.remove(&k);
                }
                target.bindings.insert(k, rhs);
            }
        }
        self.prune_empty();
    }

    /// Drop sections that have neither `bindings` nor `unbind` entries.
    pub fn prune_empty(&mut self) {
        self.sections.retain(|s| !s.is_empty());
    }

    /// Render the document as clean, human-readable JSONC.
    pub fn to_jsonc_string(&self) -> String {
        if self.sections.is_empty() {
            return STARTER_KEYMAP_JSONC.to_owned();
        }
        let arr = Value::Array(self.sections.iter().map(KeymapSection::to_json_value).collect());
        let body = serde_json::to_string_pretty(&arr).unwrap_or_else(|_| "[]".to_owned());
        format!("// Dove keymap — comments and trailing commas are supported.\n// Changes apply automatically when saved.\n{body}\n")
    }

    /// Atomically write the document to `path`, preserving symlinks.
    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let _guard = lock_keymap_write();
        paths::write_text_atomic(path, &self.to_jsonc_string())
    }
}

/// Migrate legacy `settings.json` `"keyboard.bindings"` overrides
/// (`action -> Some(keys)` / `action -> None`) into standalone `keymap.jsonc`
/// sections.
///
/// `defaults_for_action` returns each currently active default/preset
/// `(keys, context)` pair for a given action ID so old default triggers are
/// cleanly unbound before binding the user's replacement key sequence.
pub fn migrate_legacy_bindings<F>(legacy: &BTreeMap<String, Option<String>>, defaults_for_action: F) -> Vec<KeymapSection>
where
    F: Fn(&str) -> Vec<(String, Option<String>)>,
{
    let mut doc = KeymapDocument::new();

    for (action, replacement) in legacy {
        let defaults = defaults_for_action(action);
        let target_context = widest_context(&defaults);
        let replacement_trimmed = replacement.as_deref().map(str::trim).filter(|s| !s.is_empty());

        // Unbind every default trigger that differs from the user's replacement.
        for (def_keys, def_ctx) in &defaults {
            let def_keys_trimmed = def_keys.trim();
            if def_keys_trimmed.is_empty() {
                continue;
            }
            let same_as_replacement =
                replacement_trimmed == Some(def_keys_trimmed) && normalize_context(def_ctx.as_deref()) == target_context;
            if !same_as_replacement {
                doc.unbind_key(def_ctx.as_deref(), def_keys_trimmed, Some(action));
            }
        }

        // Bind the user's replacement keys in the widest context.
        if let Some(new_keys) = replacement_trimmed {
            doc.upsert_binding(target_context.as_deref(), new_keys, CommandInvocation::new(action.clone()));
        }
    }

    doc.prune_empty();
    // Deterministic ordering: global (`None`) section first, then sorted by context.
    doc.sections.sort_by(|a, b| a.context.cmp(&b.context));
    doc.sections
}

fn widest_context(defaults: &[(String, Option<String>)]) -> Option<String> {
    if defaults.is_empty() || defaults.iter().any(|(_, ctx)| normalize_context(ctx.as_deref()).is_none()) {
        return None;
    }
    defaults.iter().filter_map(|(_, ctx)| normalize_context(ctx.as_deref())).min_by_key(String::len)
}

/// Generate a live Draft 2019-09 JSON Schema for `keymap.jsonc` / `keymap.json`,
/// offering autocomplete for every command registered in `registry`, parameterized
/// `[action, args]` tuple syntax, `null` unbinds, and known context predicates.
pub fn generate_keymap_schema(registry: &CommandRegistry) -> Value {
    let command_ids = registry.command_ids();
    let command_id_def = if command_ids.is_empty() {
        json!({
            "type": "string",
            "minLength": 1,
            "description": "Dove command identifier (e.g. \"dove::FileFinder\")."
        })
    } else {
        json!({
            "type": "string",
            "enum": command_ids,
            "description": "Registered Dove command identifier."
        })
    };

    let context_list = KNOWN_CONTEXT_KEYS.join(", ");
    let context_examples = vec![
        "Workspace",
        "Editor",
        "Editor && vim_mode == normal",
        "Editor && vim_mode == visual",
        "Editor && vim_mode == insert",
        "Editor && vim_mode == operator",
        "VimControl && !menu",
        "Terminal",
        "ProjectPanel && not_editing",
        "DoveFile",
        "DoveComposer",
        "DoveChanges",
        "Editor && inline_suggestion",
    ];

    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://dove.dev/schemas/keymap.json",
        "title": "Dove Keymap",
        "description": "Standalone keymap configuration (keymap.jsonc / keymap.json) with context predicates, multi-keystroke chords, parameterized actions, and unbinds.",
        "type": "array",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "context": {
                    "type": "string",
                    "description": format!(
                        "Boolean focus context predicate supporting `&&`, `||`, `!`, `==`, `!=`, `>`, and parentheses. Known context keys: {context_list}."
                    ),
                    "examples": context_examples,
                },
                "bindings": {
                    "type": "object",
                    "description": "Map of keystroke sequences (space-separated chords like \"ctrl-k ctrl-s\" or \"space f f\") to a command ID, [\"command::Id\", args] tuple, or null to unbind.",
                    "additionalProperties": {
                        "$ref": "#/$defs/bindingValue"
                    }
                },
                "unbind": {
                    "type": "object",
                    "description": "Map of keystroke sequences to explicitly unbind in this context (value may be a command ID string, null, or true).",
                    "additionalProperties": {
                        "anyOf": [
                            { "$ref": "#/$defs/commandId" },
                            { "type": "string", "minLength": 1 },
                            { "type": "null" },
                            { "type": "boolean" }
                        ]
                    }
                },
                "use_key_equivalents": {
                    "type": "boolean",
                    "description": "Whether to match layout-equivalent keys on non-US keyboards."
                }
            }
        },
        "$defs": {
            "commandId": command_id_def,
            "contextKeys": {
                "type": "string",
                "enum": KNOWN_CONTEXT_KEYS,
                "description": "Known Dove focus context identifiers."
            },
            "bindingValue": {
                "description": "Command ID string, [\"command::Id\", args] tuple, or null to unbind.",
                "anyOf": [
                    {
                        "type": "null",
                        "description": "Explicitly unbind this key sequence in this context."
                    },
                    { "$ref": "#/$defs/commandId" },
                    {
                        "type": "string",
                        "minLength": 1,
                        "description": "Custom, Vim, task, or extension command ID."
                    },
                    {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 2,
                        "items": [
                            {
                                "anyOf": [
                                    { "$ref": "#/$defs/commandId" },
                                    { "type": "string", "minLength": 1 }
                                ]
                            },
                            {
                                "description": "JSON arguments passed to the command."
                            }
                        ],
                        "additionalItems": false
                    }
                ]
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        keymap::{DispatchResult, KeymapDispatcher},
        registry::{CommandDescriptor, CommandGroup},
    };
    use dove_types::{KeyContext, Keystroke};

    fn sample_registry() -> CommandRegistry {
        let mut reg = CommandRegistry::new();
        reg.register(CommandDescriptor::new("dove::FileFinder", "Find a file", CommandGroup::File));
        reg.register(CommandDescriptor::new("dove::SplitRight", "Split right", CommandGroup::Blocks));
        reg.register(CommandDescriptor::new("dove::CommandPalette", "Command palette", CommandGroup::View));
        reg.register(CommandDescriptor::new("dove::SaveFile", "Save file", CommandGroup::File));
        reg.register(CommandDescriptor::new("vim::SendKeys", "Send Vim keys", CommandGroup::Vim).with_args());
        reg.register(CommandDescriptor::new("task::Spawn", "Spawn task", CommandGroup::Task).with_args());
        reg.register_alias("workspace::Save", "dove::SaveFile");
        reg
    }

    #[test]
    fn starter_template_parses_cleanly() {
        let res = parse_keymap_jsonc(STARTER_KEYMAP_JSONC, BindingSource::User, None);
        assert!(res.parse_error.is_none());
        assert!(res.diagnostics.is_empty());
        assert!(res.entries.is_empty());
    }

    #[test]
    fn parses_jsonc_comments_trailing_commas_chords_args_and_unbind() {
        let src = r#"
        // User keymap
        [
          {
            /* Normal mode bindings */
            "context": "Editor && vim_mode == normal",
            "bindings": {
              "space f f": "dove::FileFinder",
              "ctrl-w v": "dove::SplitRight",
              "space y g": ["vim::SendKeys", "m z g g V G y ` z"],
              "space t": ["task::Spawn", { "name": "test" }],
              "ctrl-k": null,
            },
          },
          {
            "context": "Workspace",
            "unbind": {
              "ctrl-k": "dove::CommandPalette",
            },
          },
        ]
        "#;

        let reg = sample_registry();
        let res = parse_keymap_jsonc(src, BindingSource::User, Some(&reg));
        assert!(res.parse_error.is_none());
        assert!(res.diagnostics.is_empty(), "unexpected diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.sections.len(), 2);
        assert_eq!(res.entries.len(), 6);

        let mut dispatcher = KeymapDispatcher::new();
        // Default binding shadowed by user `unbind` / `null`.
        dispatcher.add_binding(KeyBindingEntry::bind(
            vec![Keystroke::parse("ctrl-k").unwrap()],
            CommandInvocation::new("dove::CommandPalette"),
            Some(KeyBindingContextPredicate::parse("Workspace").unwrap()),
            BindingSource::Default,
        ));
        dispatcher.extend_bindings(res.entries);

        let mut ws = KeyContext::new();
        ws.add("Workspace");
        let mut editor = KeyContext::new();
        editor.add("Editor");
        editor.set("vim_mode", "normal");
        let stack = [ws, editor];

        // 3-stroke chord `space f f`
        assert!(matches!(dispatcher.dispatch_keystroke(Keystroke::parse("space").unwrap(), &stack), DispatchResult::Pending(_)));
        assert!(matches!(dispatcher.dispatch_keystroke(Keystroke::parse("f").unwrap(), &stack), DispatchResult::Pending(_)));
        assert_eq!(
            dispatcher.dispatch_keystroke(Keystroke::parse("f").unwrap(), &stack),
            DispatchResult::Matched(CommandInvocation::new("dove::FileFinder"))
        );

        // Parameterized `["task::Spawn", { "name": "test" }]`
        assert!(matches!(dispatcher.dispatch_keystroke(Keystroke::parse("space").unwrap(), &stack), DispatchResult::Pending(_)));
        assert_eq!(
            dispatcher.dispatch_keystroke(Keystroke::parse("t").unwrap(), &stack),
            DispatchResult::Matched(CommandInvocation::with_args("task::Spawn", json!({ "name": "test" })))
        );

        // Explicit unbind shadows default `ctrl-k`
        assert_eq!(dispatcher.dispatch_keystroke(Keystroke::parse("ctrl-k").unwrap(), &stack), DispatchResult::Unmatched);
    }

    #[test]
    fn permissive_loading_keeps_valid_entries_and_reports_diagnostics() {
        let src = r#"[
          {
            "context": "Editor &&",
            "bindings": { "ctrl-s": "dove::SaveFile" }
          },
          {
            "context": "Editor",
            "unknown_prop": 42,
            "bindings": {
              "notamod-x": "dove::SaveFile",
              "ctrl-1": 12345,
              "ctrl-2": ["dove::SaveFile", "a", "b"],
              "ctrl-3": "unknown::MysteryAction",
              "ctrl-s": "workspace::Save",
              "ctrl-k ctrl-s": "dove::FileFinder"
            }
          },
          "not-an-object"
        ]"#;

        let reg = sample_registry();
        let res = parse_keymap_jsonc(src, BindingSource::User, Some(&reg));
        assert!(res.parse_error.is_none());
        // Valid entries in section 1 (`ctrl-s` resolved via alias, `ctrl-k ctrl-s`, plus `ctrl-3` warning-only) survive!
        assert_eq!(res.entries.len(), 3);
        assert!(res.entries.iter().any(|e| e.command.as_ref().is_some_and(|c| c.id.as_str() == "dove::SaveFile")));
        assert!(res.entries.iter().any(|e| e.command.as_ref().is_some_and(|c| c.id.as_str() == "dove::FileFinder")));

        // Diagnostics capture bad context, unknown field, bad keystroke, bad RHS shapes, unknown command, non-object section.
        assert!(res.diagnostics.iter().any(|d| d.section_index == Some(0) && d.key.as_deref() == Some("context")));
        assert!(res.diagnostics.iter().any(|d| d.section_index == Some(1) && d.key.as_deref() == Some("notamod-x")));
        assert!(res.diagnostics.iter().any(|d| d.section_index == Some(1) && d.key.as_deref() == Some("ctrl-1")));
        assert!(res.diagnostics.iter().any(|d| d.section_index == Some(1) && d.key.as_deref() == Some("ctrl-2")));
        assert!(res.diagnostics.iter().any(|d| {
            d.section_index == Some(1) && d.key.as_deref() == Some("ctrl-3") && d.severity == KeymapDiagnosticSeverity::Warning
        }));
        assert!(res.diagnostics.iter().any(|d| d.section_index == Some(2)));
    }

    #[test]
    fn resolves_jsonc_before_json_and_roundtrips_document_edits() {
        let dir = std::env::temp_dir().join(format!("dove-keymap-file-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(resolve_keymap_file(&dir), dir.join("keymap.jsonc"));
        std::fs::write(dir.join("keymap.json"), "[]").unwrap();
        assert_eq!(resolve_keymap_file(&dir), dir.join("keymap.json"));
        std::fs::write(dir.join("keymap.jsonc"), "[]").unwrap();
        assert_eq!(resolve_keymap_file(&dir), dir.join("keymap.jsonc"));

        let file = dir.join("keymap.jsonc");
        let mut doc = KeymapDocument::new();
        doc.upsert_binding(Some("Editor"), "ctrl-k ctrl-s", CommandInvocation::new("dove::SaveFile"));
        doc.upsert_binding(Some("Editor"), "space f f", CommandInvocation::new("dove::FileFinder"));
        doc.unbind_key(None, "ctrl-k", Some("dove::CommandPalette"));
        doc.save_atomic(&file).unwrap();

        let reloaded = KeymapDocument::load(&file).unwrap();
        assert_eq!(reloaded, doc);
        assert!(reloaded.touches_action("dove::SaveFile"));
        assert_eq!(reloaded.bindings_for_action("dove::SaveFile").len(), 1);

        let mut edited = reloaded;
        assert!(edited.remove_action_bindings("dove::SaveFile"));
        assert!(!edited.touches_action("dove::SaveFile"));
        assert_eq!(edited.bindings_for_action("dove::FileFinder").len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_keyboard_bindings_migration_round_trips() {
        let legacy: BTreeMap<String, Option<String>> = [
            ("dove::FileFinder".to_owned(), Some("ctrl-k ctrl-f".to_owned())),
            ("dove::CommandPalette".to_owned(), None),
            ("dove::RenameSymbol".to_owned(), Some("alt-r".to_owned())),
        ]
        .into();

        let sections = migrate_legacy_bindings(&legacy, |action| match action {
            "dove::FileFinder" => vec![("ctrl-p".to_owned(), None)],
            "dove::CommandPalette" => vec![("ctrl-k".to_owned(), None)],
            "dove::RenameSymbol" => vec![("f2".to_owned(), Some("DoveFile".to_owned()))],
            _ => Vec::new(),
        });

        let doc = KeymapDocument::from_sections(sections);
        let text = doc.to_jsonc_string();
        let parsed = parse_keymap_jsonc(&text, BindingSource::User, None);
        assert!(parsed.parse_error.is_none());
        assert!(parsed.diagnostics.is_empty());

        // Global section unbinds ctrl-p and ctrl-k and binds ctrl-k ctrl-f -> FileFinder.
        let global = doc.sections.iter().find(|s| s.context.is_none()).unwrap();
        assert_eq!(global.unbind.get("ctrl-p").and_then(Option::as_deref), Some("dove::FileFinder"));
        assert_eq!(global.unbind.get("ctrl-k").and_then(Option::as_deref), Some("dove::CommandPalette"));
        assert_eq!(global.bindings.get("ctrl-k ctrl-f").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::FileFinder")));

        // DoveFile section unbinds f2 and binds alt-r -> RenameSymbol.
        let file = doc.sections.iter().find(|s| s.context.as_deref() == Some("DoveFile")).unwrap();
        assert_eq!(file.unbind.get("f2").and_then(Option::as_deref), Some("dove::RenameSymbol"));
        assert_eq!(file.bindings.get("alt-r").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::RenameSymbol")));
    }

    #[test]
    fn conflict_takeover_and_swapped_legacy_bindings_preserve_unbinds_and_bindings() {
        // Conflict takeover: unbinding action B on ctrl-b then binding action A on ctrl-b
        // keeps both the named unbind of B and the new binding of A.
        let mut doc = KeymapDocument::new();
        doc.unbind_key(None, "ctrl-b", Some("dove::ActionB"));
        doc.upsert_binding(None, "ctrl-b", CommandInvocation::new("dove::ActionA"));
        let global = doc.sections.iter().find(|s| s.context.is_none()).unwrap();
        assert_eq!(global.unbind.get("ctrl-b").and_then(Option::as_deref), Some("dove::ActionB"));
        assert_eq!(global.bindings.get("ctrl-b").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ActionA")));

        // Swapped legacy bindings: A (default ctrl-a) -> ctrl-b, B (default ctrl-b) -> ctrl-a.
        let swapped: BTreeMap<String, Option<String>> =
            [("dove::ActionA".to_owned(), Some("ctrl-b".to_owned())), ("dove::ActionB".to_owned(), Some("ctrl-a".to_owned()))].into();
        let sections = migrate_legacy_bindings(&swapped, |action| match action {
            "dove::ActionA" => vec![("ctrl-a".to_owned(), None)],
            "dove::ActionB" => vec![("ctrl-b".to_owned(), None)],
            _ => Vec::new(),
        });
        let migrated = KeymapDocument::from_sections(sections);
        let global = migrated.sections.iter().find(|s| s.context.is_none()).unwrap();
        assert_eq!(global.unbind.get("ctrl-a").and_then(Option::as_deref), Some("dove::ActionA"));
        assert_eq!(global.unbind.get("ctrl-b").and_then(Option::as_deref), Some("dove::ActionB"));
        assert_eq!(global.bindings.get("ctrl-b").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ActionA")));
        assert_eq!(global.bindings.get("ctrl-a").and_then(Option::as_ref), Some(&CommandInvocation::new("dove::ActionB")));
    }

    #[test]
    fn parses_secondary_modifier_in_keymap_jsonc() {
        let src = r#"[
          {
            "bindings": {
              "secondary-p": "dove::FileFinder",
              "secondary-shift-k": "dove::CommandPalette"
            }
          }
        ]"#;
        let reg = sample_registry();
        let res = parse_keymap_jsonc(src, BindingSource::User, Some(&reg));
        assert!(res.parse_error.is_none());
        assert!(res.diagnostics.is_empty(), "unexpected diagnostics: {:?}", res.diagnostics);
        assert_eq!(res.entries.len(), 2);
    }

    #[test]
    fn keymap_schema_is_draft_2019_09_with_commands_and_context_keys() {
        let reg = sample_registry();
        let schema = generate_keymap_schema(&reg);
        assert_eq!(schema["$schema"], "https://json-schema.org/draft/2019-09/schema");
        assert_eq!(schema["type"], "array");
        let cmd_enum = schema["$defs"]["commandId"]["enum"].as_array().unwrap();
        assert!(cmd_enum.contains(&json!("dove::FileFinder")));
        assert!(cmd_enum.contains(&json!("vim::SendKeys")));
        assert!(cmd_enum.contains(&json!("task::Spawn")));
        let ctx_enum = schema["$defs"]["contextKeys"]["enum"].as_array().unwrap();
        for key in ["Workspace", "Editor", "VimControl", "Terminal", "ProjectPanel", "vim_mode", "menu", "not_editing", "inline_suggestion"]
        {
            assert!(ctx_enum.contains(&json!(key)), "missing context key {key}");
        }
    }
}
