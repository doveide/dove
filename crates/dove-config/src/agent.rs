//! Unified agent/Flock configuration backed by `settings.jsonc` (replacing the
//! legacy `agent/config.json` dual-write bridge).
//!
//! Both GUI Dove and the headless `flock` CLI read their agent configuration
//! from the exact same `settings.jsonc` (plus active `--profile` isolation and
//! repeatable `--config <file>` CLI overlays). Existing `agent/config.json`
//! files are migrated cleanly once into `settings.jsonc` while preserving a
//! `config.json.bak` backup copy.

use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value, json};

use crate::{jsonc, layers, migrations, overlay, paths, schema::MergeStrategy};

/// Canonical dotted setting ids for Flock / agent runtime configuration.
pub mod keys {
    pub const APPROVAL_MODE: &str = "agents.approval_mode";
    pub const ALLOW_EDIT: &str = "agents.allow.edit";
    pub const ALLOW_RUN: &str = "agents.allow.run";
    pub const ALLOW_DELETE: &str = "agents.allow.delete";
    pub const ALLOW_INTERNET: &str = "agents.allow.internet";
    pub const ALLOW_PUSH: &str = "agents.allow.push";
    pub const ALLOWED_COMMANDS: &str = "agents.allowed_commands";
    pub const TOOL_APPROVALS: &str = "agents.tool_approvals";
    pub const TOOLS_READ: &str = "tools.read";
    pub const TOOLS_CHANGE: &str = "tools.change";
    pub const MCP_SERVER_APPROVALS: &str = "tools.mcp_servers";
    pub const BROWSER: &str = "tools.browser";
    pub const EDIT_DIAGNOSTICS: &str = "tools.edit_diagnostics";
    pub const EDIT_MODE: &str = "tools.edit_mode";
    pub const NEVER_SEND: &str = "ai.never_send";
    pub const FILE_LIST: &str = "ai.send_file_list";
    pub const EFFORT: &str = "ai.effort";
    pub const LEAD_EFFORT: &str = "ai.lead_effort";
    pub const ROUTING: &str = "ai.routing";
    pub const ROLES: &str = "ai.roles";
    pub const SUGGESTIONS_MODEL: &str = "ai.model.suggestions";
    pub const TITLES_MODEL: &str = "ai.model.titles";
    pub const COMPACT: &str = "agents.compact";
    pub const COMPACTION: &str = "agents.compaction";
    pub const ISOLATION_MERGE: &str = "agents.isolation_merge";
    pub const HEADS_UP: &str = "ai.computer_heads_up";
    pub const GUARDS: &str = "agents.guards";
    pub const BINARY_READ: &str = "binary.allow.read";
    pub const BINARY_CHANGE: &str = "binary.allow.change";
    pub const BINARY_EMULATE: &str = "binary.allow.emulate";
    pub const BINARY_DEBUG: &str = "binary.allow.debug";
    pub const BINARY_LIBRARIES: &str = "binary.allow.libraries";
    pub const BINARY_WRITE: &str = "binary.allow.write";
}

/// Determine the `settings.jsonc` / `settings.json` path corresponding to
/// `agent_dir`.
///
/// In production (`<config>/dove/agent` or `<config>/dove/profiles/<p>/agent`),
/// the settings file sits in the parent directory (`<config>/dove/settings.jsonc`).
/// In standalone test directories not named `agent`, it sits directly inside
/// `agent_dir`.
pub fn settings_file_for_agent_dir(agent_dir: &Path) -> PathBuf {
    let dir = if agent_dir.file_name() == Some(OsStr::new("agent")) { agent_dir.parent().unwrap_or(agent_dir) } else { agent_dir };
    paths::resolve_settings_file(dir)
}

/// Translate a legacy `agent/config.json` object into canonical dotted
/// `settings.jsonc` keys (pure function; does not touch disk).
pub fn translate_legacy_agent_config(legacy: &Value) -> Map<String, Value> {
    let mut out = Map::new();

    // Carry older dove's `approvals.mode: "ask"` into `agents.allow.edit: "ask"`
    // when no explicit `approvals.edit` was set.
    let approvals = legacy.get("approvals");
    if let Some(mode) = approvals.and_then(|a| a.get("mode")).and_then(Value::as_str) {
        out.insert(keys::APPROVAL_MODE.to_owned(), json!(mode));
        if mode == "ask" && approvals.and_then(|a| a.get("edit")).is_none() {
            out.insert(keys::ALLOW_EDIT.to_owned(), json!("ask"));
        }
    }

    let simple_pointers: &[(&str, &str)] = &[
        ("/approvals/edit", keys::ALLOW_EDIT),
        ("/approvals/run", keys::ALLOW_RUN),
        ("/approvals/delete", keys::ALLOW_DELETE),
        ("/approvals/internet", keys::ALLOW_INTERNET),
        ("/approvals/publish", keys::ALLOW_PUSH),
        ("/approvals/allowedCommands", keys::ALLOWED_COMMANDS),
        ("/approvals/tools", keys::TOOL_APPROVALS),
        ("/approvals/mcp/read", keys::TOOLS_READ),
        ("/approvals/mcp/change", keys::TOOLS_CHANGE),
        ("/approvals/mcp/servers", keys::MCP_SERVER_APPROVALS),
        ("/privacy/neverSend", keys::NEVER_SEND),
        ("/privacy/fileList", keys::FILE_LIST),
        ("/tools/browser", keys::BROWSER),
        ("/tools/editDiagnostics", keys::EDIT_DIAGNOSTICS),
        ("/tools/editMode", keys::EDIT_MODE),
        ("/thinking", keys::EFFORT),
        ("/flockThinking", keys::LEAD_EFFORT),
        ("/routing", keys::ROUTING),
        ("/isolation/merge", keys::ISOLATION_MERGE),
        ("/computer/headsUp", keys::HEADS_UP),
        ("/guards", keys::GUARDS),
        ("/approvals/binary/change", keys::BINARY_CHANGE),
        ("/approvals/binary/emulate", keys::BINARY_EMULATE),
        ("/approvals/binary/debug", keys::BINARY_DEBUG),
        ("/approvals/binary/libraries", keys::BINARY_LIBRARIES),
        ("/approvals/binary/write", keys::BINARY_WRITE),
    ];

    for (ptr, target) in simple_pointers {
        if let Some(val) = legacy.pointer(ptr)
            && !val.is_null()
        {
            out.insert((*target).to_owned(), val.clone());
        }
    }

    // Roles: store `suggestions` and `titles` solely under their dedicated
    // Settings UI keys (`ai.model.suggestions` / `ai.model.titles`) and strip
    // them from `ai.roles` so resetting them in Settings takes effect cleanly.
    if let Some(roles) = legacy.get("roles").and_then(Value::as_object)
        && !roles.is_empty()
    {
        let mut cleaned = roles.clone();
        if let Some(s) = cleaned.remove("suggestions").and_then(|v| v.as_str().map(str::to_owned)).filter(|s| !s.is_empty()) {
            out.insert(keys::SUGGESTIONS_MODEL.to_owned(), json!(s));
        }
        if let Some(t) = cleaned.remove("titles").and_then(|v| v.as_str().map(str::to_owned)).filter(|s| !s.is_empty()) {
            out.insert(keys::TITLES_MODEL.to_owned(), json!(t));
        }
        if !cleaned.is_empty() {
            out.insert(keys::ROLES.to_owned(), Value::Object(cleaned));
        }
    }

    // Compaction: map enabled + thresholdPercent to `agents.compact` when it
    // fits the UI's choices, and preserve the full compaction object in
    // `agents.compaction` so custom numeric thresholds are never lost.
    if let Some(compaction) = legacy.get("compaction").and_then(Value::as_object)
        && !compaction.is_empty()
    {
        if compaction.get("enabled").and_then(Value::as_bool) == Some(false) {
            out.insert(keys::COMPACT.to_owned(), json!("off"));
        } else if let Some(share) = compaction.get("thresholdPercent").and_then(Value::as_f64) {
            let pct = (share * 100.0).round() as i64;
            if matches!(pct, 80 | 90 | 95) {
                out.insert(keys::COMPACT.to_owned(), json!(pct.to_string()));
            }
        }
        out.insert(keys::COMPACTION.to_owned(), Value::Object(compaction.clone()));
    }

    out
}

/// One-time migration from `agent_dir/config.json` into `settings.jsonc`.
///
/// Copies migrated values into `settings.jsonc` without overwriting any key
/// already present there, and preserves a `config.json.bak` backup copy.
/// Returns `Ok(true)` when a migration was performed.
pub fn migrate_legacy_agent_config(agent_dir: &Path) -> Result<bool> {
    let legacy_path = agent_dir.join("config.json");
    if !legacy_path.exists() {
        return Ok(false);
    }

    let _guard = paths::lock_settings_write();
    if !legacy_path.exists() {
        return Ok(false);
    }

    let legacy_text = fs::read_to_string(&legacy_path).with_context(|| format!("reading {}", legacy_path.display()))?;
    let legacy_val = match jsonc::parse_value(&legacy_text) {
        Ok(val) if val.is_object() => val,
        Ok(_) => anyhow::bail!("{} is not a JSON object", legacy_path.display()),
        Err(err) => anyhow::bail!("{err}"),
    };

    let migrated = translate_legacy_agent_config(&legacy_val);
    let settings_path = settings_file_for_agent_dir(agent_dir);

    if !migrated.is_empty() {
        let existing_text = match fs::read_to_string(&settings_path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => paths::STARTER_SETTINGS_JSONC.to_owned(),
            Err(err) => return Err(err.into()),
        };
        let existing_obj = jsonc::parse_object(&existing_text)
            .map_err(|err| anyhow::anyhow!("cannot migrate into broken {}: {err}", settings_path.display()))?
            .unwrap_or_default();

        let mut updated_text = existing_text;
        let mut wrote_any = false;
        for (key, value) in &migrated {
            if existing_obj.contains_key(key) {
                continue;
            }
            updated_text = jsonc::set_top_level_key(&updated_text, key, Some(value))
                .map_err(|err| anyhow::anyhow!("editing {}: {err}", settings_path.display()))?;
            wrote_any = true;
        }
        if wrote_any {
            paths::write_text_atomic(&settings_path, &updated_text)?;
        }
    }

    // Keep a `.bak` copy of the original `agent/config.json` and remove the active legacy file.
    let backup = agent_dir.join("config.json.bak");
    if !backup.exists() {
        fs::rename(&legacy_path, &backup)
            .or_else(|_| {
                fs::copy(&legacy_path, &backup)?;
                fs::remove_file(&legacy_path)
            })
            .with_context(|| format!("backing up {} to {}", legacy_path.display(), backup.display()))?;
    } else {
        let _ = fs::remove_file(&legacy_path);
    }

    Ok(true)
}

/// Load the unified resolved configuration map for `agent_dir`:
/// 1. Migrates `agent_dir/config.json` once into `settings.jsonc` if present.
/// 2. Parses `settings.jsonc` (or `settings.json`) as JSONC with in-memory
///    migrations and active OS overrides (`os.macos` / `os.windows` / `os.linux`).
/// 3. Applies any active CLI `--config <file>` overlays on top (read-only).
pub fn load_resolved_agent_values(agent_dir: &Path) -> (Map<String, Value>, Option<String>) {
    let mut warning = None;
    if let Err(err) = migrate_legacy_agent_config(agent_dir) {
        let msg = format!("Ignoring {}: {err:#}", agent_dir.join("config.json").display());
        log::warn!("{msg}");
        warning = Some(msg);
    }
    let path = settings_file_for_agent_dir(agent_dir);
    let mut values = match fs::read_to_string(&path) {
        Ok(text) => match jsonc::parse_object(&text) {
            Ok(Some(mut map)) => {
                migrations::migrate_in_memory(&mut map);
                map
            }
            Ok(None) => Map::new(),
            Err(err) => {
                warning = Some(format!("Ignoring {}: {err}", path.display()));
                Map::new()
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(err) => {
            warning = Some(format!("Can't read {}: {err}", path.display()));
            Map::new()
        }
    };

    // Flatten active OS override block (`os.macos` / `os.windows` / `os.linux`).
    let os_key = format!("os.{}", layers::current_os());
    if let Some(os_map) = values.get(&os_key).and_then(Value::as_object).cloned() {
        for (k, v) in os_map {
            if !v.is_null() {
                values.insert(k, v);
            }
        }
    }

    // Apply repeatable CLI `--config <file>` overlays on top (already normalized
    // in `set_cli_overlays`, including legacy key translation, active OS block,
    // and `ExtendingVec` merge for `agents.allowed_commands`). Never written back.
    let apply_overlay_entry = |values: &mut Map<String, Value>, k: String, v: Value| {
        if v.is_null() || crate::diagnostics::is_os_block(&k) || crate::diagnostics::is_language_block(&k) {
            return;
        }
        if k == keys::ALLOWED_COMMANDS
            && let Some(prev) = values.get(&k).cloned()
        {
            values.insert(k, layers::merge_values(MergeStrategy::ExtendingVec, prev, v));
        } else {
            values.insert(k, v);
        }
    };
    for (_, overlay_map) in overlay::cli_overlays() {
        let os_block = overlay_map.get(&os_key).and_then(Value::as_object).cloned();
        for (k, v) in overlay_map {
            apply_overlay_entry(&mut values, k, v);
        }
        if let Some(os_map) = os_block {
            for (k, v) in os_map {
                apply_overlay_entry(&mut values, k, v);
            }
        }
    }

    (values, warning)
}

/// Stamp for change detection on `settings.jsonc` (and legacy `config.json`
/// before migration) so running Flock sessions hot-reload at turn boundaries.
pub fn agent_config_stamp(agent_dir: &Path) -> Option<(SystemTime, u64)> {
    let settings = settings_file_for_agent_dir(agent_dir);
    if let Ok(meta) = fs::metadata(&settings) {
        return Some((meta.modified().ok()?, meta.len()));
    }
    let legacy = agent_dir.join("config.json");
    let meta = fs::metadata(&legacy).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// Surgically set or remove a top-level dotted key in the unified
/// `settings.jsonc` for `agent_dir`, preserving comments and formatting.
pub fn save_agent_setting(agent_dir: &Path, key: &str, value: Option<&Value>) -> Result<()> {
    let _ = migrate_legacy_agent_config(agent_dir);
    let _guard = paths::lock_settings_write();
    let path = settings_file_for_agent_dir(agent_dir);
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_owned(),
        Err(err) => return Err(err.into()),
    };
    let updated =
        jsonc::set_top_level_key(&existing, key, value).map_err(|err| anyhow::anyhow!("{} is not valid JSONC: {err}", path.display()))?;
    paths::write_text_atomic(&path, &updated)
}

/// Atomically read and mutate a raw top-level object setting (such as
/// `agents.guards` or `ai.roles`) inside the process-wide settings write lock,
/// never reading `os.*` blocks or CLI `--config` overlays so read-only overlays
/// can never leak onto disk.
pub fn update_agent_object_setting(agent_dir: &Path, top_key: &str, update: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
    let _ = migrate_legacy_agent_config(agent_dir);
    let _guard = paths::lock_settings_write();
    let path = settings_file_for_agent_dir(agent_dir);
    let existing = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_owned(),
        Err(err) => return Err(err.into()),
    };
    let parsed =
        jsonc::parse_object(&existing).map_err(|err| anyhow::anyhow!("{} is not valid JSONC: {err}", path.display()))?.unwrap_or_default();

    let mut obj = parsed.get(top_key).and_then(Value::as_object).cloned().unwrap_or_default();
    update(&mut obj);
    let next_val = (!obj.is_empty()).then_some(Value::Object(obj));
    let updated = jsonc::set_top_level_key(&existing, top_key, next_val.as_ref())
        .map_err(|err| anyhow::anyhow!("{} is not valid JSONC: {err}", path.display()))?;
    paths::write_text_atomic(&path, &updated)
}

/// Surgically update a nested key inside a top-level object setting (such as
/// `ai.roles`, `agents.guards`, or `agents.compaction`) in `settings.jsonc`.
pub fn save_agent_nested_key(agent_dir: &Path, top_key: &str, sub_path: &[&str], value: Option<&Value>) -> Result<()> {
    update_agent_object_setting(agent_dir, top_key, |obj| {
        if let Some((last, parents)) = sub_path.split_last() {
            let mut cursor = obj;
            for &seg in parents {
                let next = cursor.entry(seg.to_owned()).or_insert_with(|| Value::Object(Map::new()));
                if !next.is_object() {
                    *next = Value::Object(Map::new());
                }
                cursor = next.as_object_mut().expect("object");
            }
            match value {
                Some(v) => {
                    cursor.insert((*last).to_owned(), v.clone());
                }
                None => {
                    cursor.remove(*last);
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_agent_config_json_to_settings_jsonc_and_keeps_bak() {
        let dir = std::env::temp_dir().join(format!("dove-config-agent-mig-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let agent_dir = dir.join("agent");
        fs::create_dir_all(&agent_dir).unwrap();

        // Pre-existing commented settings.jsonc with one explicit override.
        let settings = dir.join("settings.jsonc");
        fs::write(&settings, "// user settings\n{\n  \"ai.effort\": \"low\",\n}\n").unwrap();

        // Legacy agent/config.json with roles, approvals, compaction, routing.
        let legacy = json!({
            "thinking": "high",
            "flockThinking": "medium",
            "routing": "mixed",
            "roles": {
                "lead": "venice/deepseek",
                "worker": "anthropic/claude-sonnet",
                "suggestions": "openai/gpt-mini"
            },
            "approvals": {
                "mode": "ask",
                "run": "allow",
                "allowedCommands": ["cargo test"]
            },
            "isolation": { "merge": "review" },
            "computer": { "headsUp": false }
        });
        fs::write(agent_dir.join("config.json"), serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        assert!(migrate_legacy_agent_config(&agent_dir).unwrap());
        assert!(!agent_dir.join("config.json").exists(), "legacy file moved to .bak");
        assert!(agent_dir.join("config.json.bak").exists(), "backup created");

        let text = fs::read_to_string(&settings).unwrap();
        assert!(text.contains("// user settings"), "comments preserved:\n{text}");
        let (resolved, warn) = load_resolved_agent_values(&agent_dir);
        assert_eq!(warn, None);
        assert_eq!(resolved[keys::EFFORT], json!("low"), "existing settings.jsonc key preserved");
        assert_eq!(resolved[keys::ROUTING], json!("mixed"));
        assert_eq!(resolved[keys::APPROVAL_MODE], json!("ask"));
        assert_eq!(resolved[keys::ALLOW_EDIT], json!("ask"), "carry_old_ask applied");
        assert_eq!(resolved[keys::ALLOW_RUN], json!("allow"));
        assert_eq!(resolved[keys::ALLOWED_COMMANDS], json!(["cargo test"]));
        assert_eq!(resolved[keys::ISOLATION_MERGE], json!("review"));
        assert_eq!(resolved[keys::HEADS_UP], json!(false));
        assert_eq!(resolved[keys::ROLES]["lead"], json!("venice/deepseek"));
        assert_eq!(resolved[keys::ROLES]["worker"], json!("anthropic/claude-sonnet"));
        assert!(resolved[keys::ROLES].get("suggestions").is_none(), "suggestions stored only under ai.model.suggestions");
        assert_eq!(resolved[keys::SUGGESTIONS_MODEL], json!("openai/gpt-mini"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_legacy_agent_config_surfaces_warning_instead_of_silent_drop() {
        let dir = std::env::temp_dir().join(format!("dove-config-agent-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let agent_dir = dir.join("agent");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(agent_dir.join("config.json"), "{not valid").unwrap();

        assert!(migrate_legacy_agent_config(&agent_dir).is_err());
        let (_, warning) = load_resolved_agent_values(&agent_dir);
        assert!(warning.as_deref().is_some_and(|w| w.contains("config.json")), "got {warning:?}");

        let _ = fs::remove_dir_all(&dir);
    }
}
