//! Settings file discovery and symlink-safe atomic writing.
//!
//! Dove prefers `settings.jsonc` for human-authored configuration while
//! transparently reading and editing existing `settings.json` files so
//! upgraded installations keep working without disruption.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context as _, Result};

/// Preferred settings filename (JSON with comments and trailing commas).
pub const SETTINGS_JSONC: &str = "settings.jsonc";

/// Legacy settings filename, still supported seamlessly when already present.
pub const SETTINGS_JSON: &str = "settings.json";

/// Whether `name` is one of Dove's settings filenames (`settings.jsonc` or
/// `settings.json`).
pub fn is_settings_filename(name: &OsStr) -> bool {
    name == SETTINGS_JSONC || name == SETTINGS_JSON
}

/// Resolve the settings file inside `dir`:
/// 1. `dir/settings.jsonc` if it exists (or if neither exists yet).
/// 2. `dir/settings.json` if only the legacy file exists.
pub fn resolve_settings_file(dir: &Path) -> PathBuf {
    let jsonc = dir.join(SETTINGS_JSONC);
    if jsonc.exists() {
        return jsonc;
    }
    let json = dir.join(SETTINGS_JSON);
    if json.exists() {
        return json;
    }
    jsonc
}

/// Resolve the user's configuration root directory (`<config>/dove`, or
/// `<config>/dove/profiles/<name>` when `--profile <name>` is active).
pub fn user_config_dir() -> PathBuf {
    dove_home::dove_config_root().unwrap_or_else(|| std::env::temp_dir().join("dove"))
}

/// Resolve the user's data directory (`<data>/dove`, or
/// `<data>/dove/profiles/<name>` when `--profile <name>` is active).
pub fn user_data_dir() -> PathBuf {
    dove_home::dove_data_root().unwrap_or_else(|| std::env::temp_dir().join("dove"))
}

/// Return the [`crate::LayerScope`] corresponding to the active user or
/// profile settings file.
pub fn user_layer_scope() -> crate::LayerScope {
    let path = user_settings_file();
    match dove_home::active_profile() {
        Some(name) => crate::LayerScope::Profile { name, path },
        None => crate::LayerScope::User(path),
    }
}

/// Resolve the user's settings file (`<config>/dove/settings.jsonc`, falling
/// back to `<config>/dove/settings.json` if only that file exists).
pub fn user_settings_file() -> PathBuf {
    resolve_settings_file(&user_config_dir())
}

/// Resolve a project's settings file (`<root>/.dove/settings.jsonc`, falling
/// back to `<root>/.dove/settings.json` if only that file exists).
pub fn project_settings_file(root: &Path) -> PathBuf {
    resolve_settings_file(&root.join(".dove"))
}

static WRITE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
static SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the process-wide lock serializing writes and migrations to unified
/// user settings files (`settings.jsonc` / `settings.json`) across Settings UI
/// persistence and agent config helpers.
pub fn lock_settings_write() -> MutexGuard<'static, ()> {
    SETTINGS_WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Resolve the final destination for an atomic write: if `path` is a symlink
/// (including a dangling symlink whose target does not exist yet), follow it
/// so the atomic rename updates the symlink target instead of replacing the
/// user's dotfiles symlink with a regular file.
pub fn resolve_write_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..32 {
        if !std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink()) {
            break;
        }
        let Ok(target) = std::fs::read_link(&current) else {
            break;
        };
        current =
            if target.is_absolute() { target } else { current.parent().map_or_else(|| target.clone(), |parent| parent.join(&target)) };
    }
    current
}

/// Write UTF-8 `text` atomically to `path` (write a sibling in the resolved
/// target directory, then rename), preserving symlinks.
pub fn write_text_atomic(path: &Path, text: &str) -> Result<()> {
    let target = resolve_write_target(path);
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let seq = WRITE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = target.file_name().map(OsString::from).unwrap_or_else(|| OsString::from("settings"));
    tmp_name.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = target.with_file_name(tmp_name);
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    if let Err(err) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("replacing {}", target.display()));
    }
    Ok(())
}

/// Default starter content written when creating a fresh `settings.jsonc`.
pub const STARTER_SETTINGS_JSONC: &str =
    "// Dove settings — comments and trailing commas are supported.\n// Changes apply automatically when saved.\n{\n}\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_jsonc_and_falls_back_to_existing_json() {
        let dir = std::env::temp_dir().join(format!("dove-config-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Neither exists -> settings.jsonc
        assert_eq!(resolve_settings_file(&dir), dir.join("settings.jsonc"));

        // Only legacy settings.json exists -> settings.json
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        assert_eq!(resolve_settings_file(&dir), dir.join("settings.json"));

        // Both exist -> settings.jsonc wins
        std::fs::write(dir.join("settings.jsonc"), "{}").unwrap();
        assert_eq!(resolve_settings_file(&dir), dir.join("settings.jsonc"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
