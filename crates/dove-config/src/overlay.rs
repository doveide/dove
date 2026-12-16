//! Repeatable CLI `--config <file>` one-shot overlays.
//!
//! Overlay files are parsed as JSONC, applied at the highest precedence
//! (`LayerScope::CliOverlay`) in the order given on the command line, and
//! **never** persisted back to `settings.jsonc`. Both `dove` and `flock` read
//! the exact same overlays so CLI runs and GUI sessions stay consistent.

use std::{
    path::PathBuf,
    sync::{LazyLock, Mutex, PoisonError},
};

use anyhow::{Context as _, Result};
use serde_json::{Map, Value};

use crate::{
    agent, diagnostics, jsonc,
    layers::{ConfigLayer, LayerScope},
    migrations,
};

/// Normalize a parsed overlay map once at load time: run in-memory v1->v2
/// migrations and translate legacy `agent/config.json` nested keys (both at top
/// level and inside `os.*` blocks) so every consumer (Settings UI, provenance
/// badges, `flock config`, and `dove-agent`) sees identical canonical keys.
fn normalize_overlay_map(values: &mut Map<String, Value>) {
    migrations::migrate_in_memory(values);
    let translated = agent::translate_legacy_agent_config(&Value::Object(values.clone()));
    for (k, v) in translated {
        if !values.contains_key(&k) && !v.is_null() {
            values.insert(k, v);
        }
    }
    let os_keys: Vec<String> = values.keys().filter(|k| diagnostics::is_os_block(k)).cloned().collect();
    for os_key in os_keys {
        if let Some(os_map) = values.get_mut(&os_key).and_then(Value::as_object_mut) {
            migrations::migrate_in_memory(os_map);
            let os_translated = agent::translate_legacy_agent_config(&Value::Object(os_map.clone()));
            for (k, v) in os_translated {
                if !os_map.contains_key(&k) && !v.is_null() {
                    os_map.insert(k, v);
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct OverlayEntry {
    path: PathBuf,
    values: Map<String, Value>,
}

static OVERLAYS: LazyLock<Mutex<Vec<OverlayEntry>>> = LazyLock::new(Mutex::default);

/// Load and install repeatable `--config <file>` overlays for this process.
/// Validates that every specified file exists and parses as a JSONC object,
/// and normalizes legacy Dove/agent keys once so all consumers resolve them
/// identically.
pub fn set_cli_overlays(paths: Vec<PathBuf>) -> Result<()> {
    let mut loaded = Vec::with_capacity(paths.len());
    for path in paths {
        let text = std::fs::read_to_string(&path).with_context(|| format!("reading --config {}", path.display()))?;
        let mut values = jsonc::parse_object(&text)
            .map_err(|err| anyhow::anyhow!("invalid JSONC in --config {}: {err}", path.display()))?
            .unwrap_or_default();
        normalize_overlay_map(&mut values);
        loaded.push(OverlayEntry { path, values });
    }
    *OVERLAYS.lock().unwrap_or_else(PoisonError::into_inner) = loaded;
    Ok(())
}

/// Clear all active CLI overlays (primarily for tests).
pub fn clear_cli_overlays() {
    OVERLAYS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Whether any `--config` CLI overlays are currently active.
pub fn has_cli_overlays() -> bool {
    !OVERLAYS.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
}

/// Active CLI overlays as ordered `(path, values)` pairs (earliest first;
/// later overlays win).
pub fn cli_overlays() -> Vec<(PathBuf, Map<String, Value>)> {
    OVERLAYS.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|entry| (entry.path.clone(), entry.values.clone())).collect()
}

/// Active CLI overlays formatted as [`ConfigLayer`]s for [`crate::layers::resolve_key`].
pub fn cli_overlay_layers() -> Vec<ConfigLayer> {
    OVERLAYS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|entry| ConfigLayer { scope: LayerScope::CliOverlay(entry.path.clone()), values: entry.values.clone(), is_project: false })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn repeatable_cli_overlays_apply_in_order_and_support_jsonc() {
        let dir = std::env::temp_dir().join(format!("dove-config-overlay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.jsonc");
        let b = dir.join("b.jsonc");
        std::fs::write(&a, "// overlay A\n{\n  \"editor.tab_size\": 2,\n  \"ai.effort\": \"low\",\n}\n").unwrap();
        std::fs::write(&b, "// overlay B\n{\n  \"ai.effort\": \"high\",\n}\n").unwrap();

        set_cli_overlays(vec![a.clone(), b.clone()]).unwrap();
        let layers = cli_overlay_layers();
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].values["editor.tab_size"], json!(2));
        assert_eq!(layers[0].values["ai.effort"], json!("low"));
        assert_eq!(layers[1].values["ai.effort"], json!("high"));

        clear_cli_overlays();
        assert!(!has_cli_overlays());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_broken_cli_overlay_fails_fast() {
        let missing = PathBuf::from("/nonexistent-dove-config-overlay-12345.jsonc");
        assert!(set_cli_overlays(vec![missing]).is_err());
    }
}
