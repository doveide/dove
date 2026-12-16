//! GPUI-free configuration engine for Dove (`settings.jsonc` and
//! `.dove/settings.jsonc`).
//!
//! - [`jsonc`]: lenient JSONC parsing (comments, trailing commas, BOM) and
//!   tree-sitter-backed surgical byte-range editing that preserves user
//!   comments, key order, and formatting verbatim.
//! - [`diagnostics`]: per-field fallible validation and deduplicated
//!   structured diagnostics so a single bad key never breaks the rest of the
//!   file.
//! - [`migrations`]: append-only in-memory versioned migrations plus an
//!   explicit file-migration helper with backup.
//! - [`layers`]: typed layered merge (`Default -> Global -> User -> Profile ->
//!   OS -> Project [trust-gated] -> Language -> CliOverlay`) with merge
//!   combinators (`Replace`, `SaturatingBool`, `ExtendingVec`) and per-key
//!   provenance.
//! - [`schema`]: `inventory`-based co-located setting registration and live
//!   Draft 2019-09 JSON Schema generation for user and project settings.
//! - [`watch`]: global `notify` OS file watcher with symlink-target watching
//!   and fine-grained key diffs.
//! - [`paths`]: `settings.jsonc` discovery (with seamless `settings.json`
//!   fallback) and symlink-safe atomic writes.

pub mod agent;
pub mod diagnostics;
pub mod jsonc;
pub mod layers;
pub mod migrations;
pub mod overlay;
pub mod paths;
pub mod schema;
pub mod watch;

pub use diagnostics::{ConfigDiagnostic, Severity, validate_layer, validate_value};
pub use jsonc::{ParseError, mask_jsonc, parse_object, parse_value, set_key_in_path, set_top_level_key, strip_jsonc};
pub use layers::{ConfigLayer, LayerScope, ResolveContext, ResolvedValue, current_os, merge_values, resolve_key};
pub use migrations::{CURRENT_SCHEMA_VERSION, Migration, MigrationReport, migrate_file, migrate_in_memory};
pub use overlay::{clear_cli_overlays, cli_overlay_layers, cli_overlays, has_cli_overlays, set_cli_overlays};
pub use paths::{
    SETTINGS_JSON, SETTINGS_JSONC, STARTER_SETTINGS_JSONC, is_settings_filename, project_settings_file, resolve_settings_file,
    resolve_write_target, user_config_dir, user_data_dir, user_layer_scope, user_settings_file, write_text_atomic,
};
pub use schema::{
    DefaultValue, DynamicEnumKind, DynamicEnums, MergeStrategy, SchemaEntry, SchemaKind, SchemaTarget, SettingSpec, ValueSpec,
    generate_schema, registered_specs,
};
pub use watch::{ConfigChanged, ConfigWatcher, diff_keys};

/// Register a core setting specification with `inventory` from any crate.
pub use inventory::submit as register_setting;
