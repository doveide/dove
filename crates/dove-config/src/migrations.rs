//! In-memory append-only versioned configuration migrations.
//!
//! Migrations run purely in memory when loading a settings file so older
//! dotfiles are never silently clobbered on startup. When legacy keys are
//! detected, [`MigrationReport::needs_migration`] reports true and an explicit
//! [`migrate_file`] action lets the user upgrade their file on disk (creating
//! a `.backup` copy first and preserving comments via surgical JSONC edits).

use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use crate::{jsonc, paths};

/// Current configuration schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = 2;

/// A single append-only dated schema migration.
#[derive(Clone, Copy)]
pub struct Migration {
    /// Target version produced by this migration.
    pub to_version: u32,
    /// ISO date the migration was introduced.
    pub date: &'static str,
    /// Short identifier for logs and diagnostics.
    pub name: &'static str,
    /// Mutates the in-memory settings object, returning `true` if any key changed.
    pub apply: fn(&mut Map<String, Value>) -> bool,
}

/// Summary of in-memory migrations applied on load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MigrationReport {
    pub from_version: u32,
    pub to_version: u32,
    pub applied: Vec<&'static str>,
    /// True when legacy keys were translated in memory (the on-disk file can
    /// be migrated explicitly without losing data).
    pub changed: bool,
}

impl MigrationReport {
    /// Whether the file on disk still contains legacy keys that can be
    /// explicitly migrated.
    pub fn needs_migration(&self) -> bool {
        self.changed
    }
}

/// Legacy top-level keys (or nested JSON pointers) mapped to their canonical
/// dotted registry ids in schema v2.
pub const LEGACY_MAPPINGS: &[(&str, &str)] = &[
    ("/theme", "appearance.theme"),
    ("/pace", "appearance.pace"),
    ("/lean_look", "appearance.lean_look"),
    ("/nest_enabled", "appearance.panes_overview"),
    ("/nest_opens_as", "appearance.panes_overview_opens"),
    ("/smooth_caret", "appearance.smooth_caret"),
    ("/smooth_scroll", "appearance.smooth_scroll"),
    ("/typing_animation", "appearance.typing_animation"),
    ("/format_on_save", "editor.format_on_save"),
    ("/open_problems_on_failure", "editor.open_problems_on_failure"),
    ("/resume_interrupted_agents", "agents.resume_interrupted"),
    ("/keymap", "keyboard.preset"),
    ("/terminal_shell", "terminal.shell"),
    ("/code_layout", "appearance.code_layout"),
    ("/language_servers", "editor.language_servers"),
    ("/live_share/name", "sharing.name"),
    ("/live_share/network", "sharing.network"),
    ("/ai.budget_reached", "spend.reached"),
];

/// All append-only migrations in version order.
pub const MIGRATIONS: &[Migration] =
    &[Migration { to_version: 2, date: "2026-04-01", name: "canonical-dotted-keys", apply: migrate_v1_to_v2 }];

fn migrate_v1_to_v2(values: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let snapshot = Value::Object(values.clone());

    for (pointer, canonical) in LEGACY_MAPPINGS {
        if values.contains_key(*canonical) {
            continue;
        }
        if let Some(old) = snapshot.pointer(pointer)
            && !old.is_null()
        {
            values.insert((*canonical).to_owned(), old.clone());
            changed = true;
        }
    }

    // Migrate `desktop_dock` preferences without monitor placement geometry.
    if !values.contains_key("desktop_dock.settings")
        && let Some(Value::Object(dock)) = snapshot.get("desktop_dock")
    {
        let mut prefs = dock.clone();
        prefs.remove("monitor");
        prefs.remove("positions");
        if !prefs.is_empty() {
            values.insert("desktop_dock.settings".to_owned(), Value::Object(prefs));
            changed = true;
        }
    }

    // Carry legacy `agents.tell.needs_you` / `agents.tell.ready` notification settings in-memory.
    if values.get("notify.carried_over").and_then(Value::as_bool) != Some(true) {
        let legacy_notify = [("agents.tell.needs_you", "needs_you", true), ("agents.tell.ready", "ready", true)];
        let mut carried_any = false;
        for (old_key, kind, has_sound) in legacy_notify {
            let Some(told) = snapshot.get(old_key).and_then(Value::as_str) else { continue };
            carried_any = true;
            let (notice, sound) = match told {
                "notice_sound" => (true, true),
                "notice" => (true, false),
                "sound" => (false, true),
                _ => (false, false),
            };
            let win_key = format!("notify.{kind}.windows");
            if !values.contains_key(&win_key) {
                values.insert(win_key, json!(notice));
                changed = true;
            }
            if has_sound {
                let sound_key = format!("notify.{kind}.sound");
                if !values.contains_key(&sound_key) {
                    values.insert(sound_key, json!(sound));
                    changed = true;
                }
            }
        }
        if carried_any {
            values.insert("notify.carried_over".to_owned(), json!(true));
        }
    }

    changed
}

/// Apply all pending migrations in-memory to `values`, without touching disk.
pub fn migrate_in_memory(values: &mut Map<String, Value>) -> MigrationReport {
    let from_version = values.get("schema_version").and_then(Value::as_u64).map_or(1, |v| v as u32);
    let mut current = from_version;
    let mut applied = Vec::new();
    let mut changed = false;

    for migration in MIGRATIONS {
        if current < migration.to_version {
            if (migration.apply)(values) {
                applied.push(migration.name);
                changed = true;
            }
            current = migration.to_version;
        }
    }

    MigrationReport { from_version, to_version: current, applied, changed }
}

/// Explicitly migrate a settings file on disk: creates a `.bak` backup first,
/// then surgically writes the migrated canonical keys and `schema_version`
/// while preserving all comments and formatting.
pub fn migrate_file(path: &Path) -> Result<MigrationReport> {
    let source = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let Some(raw) = jsonc::parse_object(&source).map_err(|err| anyhow::anyhow!("{} cannot be parsed: {err}", path.display()))? else {
        return Ok(MigrationReport::default());
    };
    let mut migrated = raw.clone();
    let report = migrate_in_memory(&mut migrated);
    if !report.changed {
        return Ok(report);
    }

    // Create a backup before writing (appending `.bak` to the exact filename).
    let mut backup_name = path.file_name().map(std::ffi::OsString::from).unwrap_or_else(|| std::ffi::OsString::from("settings.jsonc"));
    backup_name.push(".bak");
    let backup = path.with_file_name(backup_name);
    if !backup.exists() {
        std::fs::copy(path, &backup).with_context(|| format!("backing up {} to {}", path.display(), backup.display()))?;
    }

    let mut updated = source;
    updated = jsonc::set_top_level_key(&updated, "schema_version", Some(&json!(CURRENT_SCHEMA_VERSION)))
        .map_err(|err| anyhow::anyhow!("{err}"))?;
    for (key, value) in &migrated {
        if !raw.contains_key(key) {
            updated = jsonc::set_top_level_key(&updated, key, Some(value)).map_err(|err| anyhow::anyhow!("{err}"))?;
        }
    }
    paths::write_text_atomic(path, &updated)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_migration_maps_legacy_keys_without_overwriting_canonical_keys() {
        let mut raw: Map<String, Value> = serde_json::from_str(
            r#"{
                "theme": "Light",
                "pace": "Calm",
                "appearance.pace": "Brisk",
                "smooth_caret": false,
                "live_share": {"name": "Ada", "network": "Local"},
                "desktop_dock": {"show": "Always", "monitor": "M1", "positions": {}}
            }"#,
        )
        .unwrap();

        let report = migrate_in_memory(&mut raw);
        assert!(report.needs_migration());
        assert_eq!(report.from_version, 1);
        assert_eq!(report.to_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(raw["appearance.theme"], json!("Light"));
        assert_eq!(raw["appearance.pace"], json!("Brisk"), "explicit canonical key wins");
        assert_eq!(raw["appearance.smooth_caret"], json!(false));
        assert_eq!(raw["sharing.name"], json!("Ada"));
        assert_eq!(raw["sharing.network"], json!("Local"));
        let dock = raw["desktop_dock.settings"].as_object().unwrap();
        assert_eq!(dock["show"], json!("Always"));
        assert!(!dock.contains_key("monitor"), "ephemeral monitor geometry excluded");
        assert!(!dock.contains_key("positions"), "ephemeral positions excluded");
    }

    #[test]
    fn notify_carried_over_prevents_resurrecting_legacy_channels() {
        let mut raw: Map<String, Value> = serde_json::from_str(
            r#"{
                "agents.tell.ready": "notice_sound",
                "notify.carried_over": true
            }"#,
        )
        .unwrap();
        let report = migrate_in_memory(&mut raw);
        assert!(!report.changed);
        assert!(!raw.contains_key("notify.ready.windows"));
        assert!(!raw.contains_key("notify.ready.sound"));
    }

    #[test]
    fn explicit_migrate_file_preserves_comments_and_writes_backup() {
        let dir = std::env::temp_dir().join(format!("dove-config-migrate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        let original = "// My legacy config\n{\n  \"theme\": \"Light\",\n  \"format_on_save\": true,\n}\n";
        std::fs::write(&file, original).unwrap();

        let report = migrate_file(&file).unwrap();
        assert!(report.changed);
        assert!(dir.join("settings.json.bak").exists());
        assert!(!dir.join("settings.jsonc.bak").exists());

        let after = std::fs::read_to_string(&file).unwrap();
        assert!(after.contains("// My legacy config"), "comments preserved:\n{after}");
        let parsed = jsonc::parse_object(&after).unwrap().unwrap();
        assert_eq!(parsed["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(parsed["appearance.theme"], json!("Light"));
        assert_eq!(parsed["editor.format_on_save"], json!(true));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
