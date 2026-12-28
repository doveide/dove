//! Where dove keeps its user preferences (`settings.json`) and ephemeral state
//! (`state.json`) on disk.
//!
//! User preferences live under the platform config directory
//! (`%APPDATA%\dove` on Windows, `~/.config/dove` on Linux,
//! `~/Library/Application Support/dove` on macOS; under `DOVE_HOME` in a
//! test instance, see `dove_home::config_dir`):
//!
//! - `settings.json`: sparse, user-owned preferences stored as flat dotted ids
//!   (`editor.tab_size`, `appearance.theme`, `appearance.code_layout`, …) via
//!   [`store`] and [`registry`].
//! - `layouts/<hash>.json`: the dock layout of each workspace folder.
//!
//! Ephemeral UI and session state lives under the platform data directory
//! (`dove_home::data_dir`):
//!
//! - `state.json`: open/recent projects, last folder, recent agent models,
//!   per-project run/test selections, Changes pane split/width, floating
//!   browser geometry, desktop dock monitor positions, `first_run_done`, and
//!   `last_seen_build` (managed via [`state`]).

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

pub mod registry;
pub(crate) mod review_hold;
pub mod state;
pub mod store;

/// How the nest (project overview) opens from its key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NestMode {
    /// Shown while the key is held.
    #[default]
    Hold,
    /// Press to open, press again to close.
    Toggle,
}

/// How Live Share finds teammates' doves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShareNetwork {
    /// Anywhere: through relays when no direct path can be made.
    #[default]
    Public,
    /// The same network or a VPN only: direct addresses, no relays.
    Local,
}

impl From<ShareNetwork> for dove_share::Network {
    fn from(network: ShareNetwork) -> Self {
        match network {
            ShareNetwork::Public => dove_share::Network::Public,
            ShareNetwork::Local => dove_share::Network::Local,
        }
    }
}

/// Live Share (Settings › Live Share).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveShareSettings {
    /// The name teammates see; without one, git's `user.name`, else the
    /// system's user name.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub network: ShareNetwork,
}

/// Which parts of the Code view show and where its panels sit (Settings ›
/// Layout).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CodeLayout {
    /// The sidebar (Files, Search, Outline); hidden, a thin strip of its
    /// tabs stays.
    #[serde(deserialize_with = "lenient_true")]
    pub sidebar: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub bottom_panel: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub agents_panel: bool,
    #[serde(deserialize_with = "lenient_true")]
    pub status_bar: bool,
    /// The bottom panel sits right of the editor instead of below it.
    #[serde(deserialize_with = "lenient")]
    pub bottom_right: bool,
    /// The agents panel sits left of the editor instead of right of it.
    #[serde(deserialize_with = "lenient")]
    pub agents_left: bool,
    /// The agents panel is a tab of the editor area, whatever its side.
    #[serde(deserialize_with = "lenient")]
    pub agents_center: bool,
}

impl Default for CodeLayout {
    fn default() -> Self {
        Self {
            sidebar: true,
            bottom_panel: true,
            agents_panel: true,
            status_bar: true,
            bottom_right: false,
            agents_left: false,
            agents_center: false,
        }
    }
}

/// The shell new terminals run (Settings › Terminal › Default shell).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalShell {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// What the user set for one language's server (Settings › Editor › Languages).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageServerSettings {
    /// Off: the language's files get no server.
    #[serde(deserialize_with = "lenient_true")]
    pub enabled: bool,
    /// The program to run instead of the one dove finds.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// Its arguments instead of the registry's.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    /// Don't offer to install the server when it's missing.
    #[serde(deserialize_with = "lenient")]
    pub dont_ask: bool,
}

impl Default for LanguageServerSettings {
    fn default() -> Self {
        Self { enabled: true, path: None, args: None, dont_ask: false }
    }
}

impl LanguageServerSettings {
    /// Whether it says nothing a default wouldn't (it can go from the file).
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Deserialize a field, falling back to its default when the stored value is
/// missing, of the wrong type or an unknown variant, so old or hand-edited
/// settings never fail to load.
pub(crate) fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

pub(crate) fn lenient_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(true))
}

/// The platform configuration directory (`<config>/dove`).
pub fn config_dir() -> PathBuf {
    dove_config::paths::user_config_dir()
}

/// The platform data directory (`<data>/dove`), where ephemeral state such as
/// `state.json` lives.
pub fn data_dir() -> PathBuf {
    dove_config::paths::user_data_dir()
}

pub(crate) fn settings_path() -> PathBuf {
    dove_config::paths::user_settings_file()
}

/// The Code view's layout preferences from the unified settings store.
pub fn code_layout() -> CodeLayout {
    store::get(crate::pages::settings::appearance::CODE_LAYOUT_ID, None)
}

/// Per-language LSP overrides from the unified settings store.
pub fn language_servers() -> BTreeMap<String, LanguageServerSettings> {
    store::get(crate::pages::settings::editor::LANGUAGE_SERVERS_ID, None)
}

/// What settings.json held when dove last read it, and why it can't be
/// read now (`error`, while it can't).
struct UserFile {
    good: Option<serde_json::Value>,
    error: Option<String>,
}

static USER_FILE: Mutex<UserFile> = Mutex::new(UserFile { good: None, error: None });

/// settings.json's JSON: None when there is none yet (or it is blank), an
/// error when it can't be read or isn't a JSON object.
pub(crate) fn read_user_file() -> Result<Option<serde_json::Value>> {
    let path = settings_path();
    let read = read_settings_file(&path);
    let mut last = USER_FILE.lock().unwrap_or_else(PoisonError::into_inner);
    match &read {
        Ok(raw) => {
            last.good = raw.clone();
            last.error = None;
        }
        Err(why) => last.error = Some(why.clone()),
    }
    read.map_err(|why| anyhow::anyhow!("{} can't be read ({why}): fix it, then dove saves again", path.display()))
}

/// What settings.json held when it last could be read.
fn last_good() -> Option<serde_json::Value> {
    USER_FILE.lock().unwrap_or_else(PoisonError::into_inner).good.clone()
}

/// The keys settings.json holds; while it can't be read, the ones it held
/// when it last could.
pub(crate) fn user_values() -> serde_json::Map<String, serde_json::Value> {
    let raw = match read_user_file() {
        Ok(raw) => raw,
        Err(_) => last_good(),
    };
    match raw {
        Some(serde_json::Value::Object(values)) => values,
        _ => serde_json::Map::new(),
    }
}

/// Why settings.json can't be read, as of the last time it was (None: it
/// can). Meanwhile dove keeps the settings it held and saves no change.
pub fn user_file_error() -> Option<String> {
    USER_FILE.lock().unwrap_or_else(PoisonError::into_inner).error.clone()
}

/// A settings file's JSONC object (the user's, a project's, or state.json):
/// None when there is none (or it is blank / comments-only), why not when it
/// can't be read or isn't a JSON object. Supports `//` and `/* */` comments,
/// trailing commas, and UTF-8 BOM.
pub(crate) fn read_settings_file(path: &Path) -> std::result::Result<Option<serde_json::Value>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    match dove_config::jsonc::parse_object(&text) {
        Ok(Some(map)) => Ok(Some(serde_json::Value::Object(map))),
        Ok(None) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}

/// Read both the raw text and parsed JSONC object of `path`.
pub(crate) fn read_settings_file_with_text(
    path: &Path,
) -> std::result::Result<(Option<String>, Option<serde_json::Map<String, serde_json::Value>>), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(err) => return Err(err.to_string()),
    };
    match dove_config::jsonc::parse_object(&text) {
        Ok(map) => Ok((Some(text), map)),
        Err(err) => Err(err.to_string()),
    }
}

/// How settings tell projects apart: the folder's path, lowercased as the
/// layouts are.
pub fn project_key(root: &Path) -> String {
    root.to_string_lossy().to_lowercase()
}

/// The layout file for the workspace rooted at `root`.
pub fn layout_path(root: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    root.to_string_lossy().to_lowercase().hash(&mut hasher);
    let name = root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "root".into());
    let safe: String = name.chars().map(|ch| if ch.is_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' }).collect();
    config_dir().join("layouts").join(format!("{safe}-{:016x}.json", hasher.finish()))
}

/// Write `value` as pretty JSON, atomically (write a sibling then rename),
/// preserving symlinks (such as git-tracked dotfiles).
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let json = serde_json::to_string_pretty(value)?;
    dove_config::paths::write_text_atomic(path, &json)
}

/// Write UTF-8 `text` atomically to `path`, preserving symlinks.
pub(crate) fn write_text_atomic(path: &Path, text: &str) -> Result<()> {
    dove_config::paths::write_text_atomic(path, text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_preferences_missing_from_the_file_show_everything() {
        let layout: CodeLayout = serde_json::from_str(r#"{"sidebar": false, "bottom_right": "yes"}"#).unwrap();
        assert_eq!(layout, CodeLayout { sidebar: false, ..CodeLayout::default() });
    }

    #[test]
    fn the_default_shell_survives_a_round_trip() {
        let chosen = TerminalShell { program: r"C:\Windows\System32\wsl.exe".into(), args: vec!["-d".into(), "Ubuntu".into()] };
        let saved = serde_json::to_string(&chosen).unwrap();
        let loaded: TerminalShell = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded, chosen);
    }

    #[cfg(unix)]
    #[test]
    fn write_json_preserves_symlinks() {
        let dir = std::env::temp_dir().join(format!("dove-symlink-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("dotfiles-settings.json");
        let link = dir.join("settings.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_json(&link, &serde_json::json!({"editor.tab_size": 2})).unwrap();

        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "symlink must stay a symlink");
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(saved, serde_json::json!({"editor.tab_size": 2}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_json_preserves_dangling_and_relative_symlinks() {
        let dir = std::env::temp_dir().join(format!("dove-dangling-symlink-write-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let link_dir = dir.join("config");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("settings.json");
        std::os::unix::fs::symlink("../dotfiles/settings.json", &link).unwrap();

        write_json(&link, &serde_json::json!({"editor.tab_size": 2})).unwrap();

        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "dangling symlink must stay a symlink");
        let target = dir.join("dotfiles").join("settings.json");
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(saved, serde_json::json!({"editor.tab_size": 2}));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The variable a test's child process finds its scratch `DOVE_HOME` in.
    const SCRATCH_HOME: &str = "DOVE_SETTINGS_TEST_HOME";

    #[test]
    fn a_settings_file_that_doesnt_parse_keeps_what_it_held_and_is_never_written_over() {
        const NAME: &str = "settings::tests::a_settings_file_that_doesnt_parse_keeps_what_it_held_and_is_never_written_over";
        let Some(home) = std::env::var_os(SCRATCH_HOME).map(PathBuf::from) else {
            let home = std::env::temp_dir().join(format!("dove-settings-unreadable-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&home);
            std::fs::create_dir_all(&home).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(SCRATCH_HOME, &home)
                .env(dove_home::OVERRIDE, &home)
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            assert!(status.success());
            return;
        };
        assert!(settings_path().starts_with(&home), "{} is not under {}", settings_path().display(), home.display());
        std::fs::create_dir_all(config_dir()).unwrap();
        let good = r#"{"theme": "Light", "pace": "Calm", "editor.tab_size": 2}"#;
        std::fs::write(settings_path(), good).unwrap();
        assert_eq!(store::value("appearance.pace", None), serde_json::json!("Calm"));
        assert_eq!(store::value("editor.tab_size", None), serde_json::json!(2));
        assert_eq!(user_file_error(), None);

        // Trailing commas and comments are valid JSONC!
        let with_comments = "// user comment\n{\"theme\": \"Light\", \"pace\": \"Calm\", \"editor.tab_size\": 2,}\n";
        std::fs::write(settings_path(), with_comments).unwrap();
        store::forget_user();
        assert_eq!(store::value("appearance.pace", None), serde_json::json!("Calm"));
        assert_eq!(store::value("editor.tab_size", None), serde_json::json!(2));
        assert_eq!(user_file_error(), None);

        // Actual syntax error (missing closing brace): keeps last good values and never overwrites.
        let broken = "{\"theme\": \"Light\", \"editor.tab_size\": 2";
        std::fs::write(settings_path(), broken).unwrap();
        store::forget_user();
        assert_eq!(store::value("appearance.pace", None), serde_json::json!("Calm"));
        assert_eq!(store::value("editor.tab_size", None), serde_json::json!(2));
        assert!(user_file_error().is_some(), "{:?}", user_file_error());
        assert!(store::write_user_sync("editor.tab_size", Some(serde_json::json!(4))).is_err());
        assert_eq!(std::fs::read_to_string(settings_path()).unwrap(), broken, "never written over");

        // Fixed (saved with a byte order mark, as PowerShell does): read again.
        std::fs::write(settings_path(), format!("\u{feff}{with_comments}")).unwrap();
        store::forget_user();
        assert_eq!(store::value("appearance.pace", None), serde_json::json!("Calm"));
        assert_eq!(user_file_error(), None);
    }
}
