//! GPUI-free command registry, keymap dispatcher, standalone `keymap.jsonc`
//! loader/editor/schema/watcher, and VS Code / Zed keymap importers for dove.
//!
//! # Architectural rule
//!
//! `dove-commands` is intentionally **100% GPUI-free**: it depends only on
//! `dove-types`, `dove-config`, `serde`, `serde_json`, `anyhow`, `log`, and
//! `notify`. Renderer adapters that bridge [`CommandInvocation`] onto GPUI
//! actions live strictly in `crates/dove` (`src/commands.rs` and
//! `src/first_run/keymap.rs`).

pub mod keymap;
pub mod keymap_file;
pub mod keymap_import;
pub mod keymap_watch;
pub mod registry;

pub use keymap::{BindingSource, DispatchResult, KeyBindingEntry, KeymapDispatcher, format_sequence, parse_sequence};
pub use keymap_file::{
    KEYMAP_JSON, KEYMAP_JSONC, KNOWN_CONTEXT_KEYS, KeymapDiagnostic, KeymapDiagnosticSeverity, KeymapDocument, KeymapLoadResult,
    KeymapSection, STARTER_KEYMAP_JSONC, ensure_keymap_file, generate_keymap_schema, is_keymap_filename, load_keymap_file,
    lock_keymap_write, migrate_legacy_bindings, parse_keymap_jsonc, resolve_keymap_file, user_keymap_file,
};
pub use keymap_import::{
    KeymapImportReport, convert_vscode_keys, convert_vscode_when, import_vscode_keybindings, import_zed_keymap, map_vscode_command,
    map_zed_action,
};
pub use keymap_watch::{KeymapChanged, KeymapWatcher};
pub use registry::{CommandDescriptor, CommandError, CommandGroup, CommandHandler, CommandInvocation, CommandOutcome, CommandRegistry};
