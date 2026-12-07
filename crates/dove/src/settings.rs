//! Where dove keeps its state on disk, and the small settings file.
//!
//! Everything lives under the platform config directory
//! (`%APPDATA%\dove` on Windows, `~/.config/dove` on Linux,
//! `~/Library/Application Support/dove` on macOS; under `DOVE_HOME` in a
//! test instance, see `dove_home::config_dir`):
//!
//! - `settings.json`: theme, last folder, motion pace and smoothing, the
//!   lean look's switch, navigation preferences, the recently
//!   picked agent models, each project's run configuration and the test
//!   commands set up for projects no test runner serves, and the desktop
//!   dock's settings with where it was left on each monitor, the open and
//!   recent projects, and each language's server switch, own program and
//!   arguments, and whether to offer installing it, whether saving formats
//!   a file, and Live Share's name and network (`live_share`).
//! - `layouts/<hash>.json`: the dock layout of each workspace folder.
//! - the Settings page's values, as flat dotted ids (`editor.tab_size`),
//!   next to the fields above: see [`registry`] and [`store`].

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use gpui_kit::{App, ScrollMotion, base::input::InputMotion};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

pub mod registry;
pub mod store;

pub use crate::motion::Pace;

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
}

impl Default for CodeLayout {
    fn default() -> Self {
        Self { sidebar: true, bottom_panel: true, agents_panel: true, status_bar: true, bottom_right: false, agents_left: false }
    }
}

/// The shell new terminals run (Settings › Terminal › Default shell).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalShell {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Deserialize a field, falling back to its default when the stored value is
/// missing, of the wrong type or an unknown variant, so old or hand-edited
/// settings never fail to load.
fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(value).unwrap_or_default())
}

fn lenient_true<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(true))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(deserialize_with = "lenient")]
    pub theme: Option<String>,
    #[serde(deserialize_with = "lenient")]
    pub last_folder: Option<PathBuf>,
    #[serde(deserialize_with = "lenient")]
    pub pace: Pace,
    /// Whether dove takes the lean look by itself where no graphics card
    /// draws it (`crate::lean`): no motion and a steady caret, whatever the
    /// motion settings say.
    #[serde(deserialize_with = "lenient_true")]
    pub lean_look: bool,
    /// Whether the nest overview is available.
    #[serde(deserialize_with = "lenient_true")]
    pub nest_enabled: bool,
    #[serde(deserialize_with = "lenient")]
    pub nest_opens_as: NestMode,
    /// Whether the text caret glides between positions instead of jumping.
    #[serde(deserialize_with = "lenient_true")]
    pub smooth_caret: bool,
    /// Whether wheel and keyboard scrolling ease to their target.
    #[serde(deserialize_with = "lenient_true")]
    pub smooth_scroll: bool,
    /// Whether newly typed text fades in.
    #[serde(deserialize_with = "lenient_true")]
    pub typing_animation: bool,
    /// Model ids last picked in the agent composer's model picker, newest
    /// first, at most five.
    #[serde(deserialize_with = "lenient")]
    pub recent_models: Vec<String>,
    /// Whether a build, check or test that fails with problems opens the
    /// problems block (keeping focus where it was).
    #[serde(deserialize_with = "lenient_true")]
    pub open_problems_on_failure: bool,
    /// Whether saving a file first formats it with its language server.
    #[serde(deserialize_with = "lenient")]
    pub format_on_save: bool,
    /// Whether agents that were working when dove closed (or crashed) go on
    /// by themselves when it reopens their chat. Off: they show as
    /// interrupted and wait for Resume.
    #[serde(deserialize_with = "lenient")]
    pub resume_interrupted_agents: bool,
    /// The run target and configuration picked for each project, by
    /// [`project_key`].
    #[serde(deserialize_with = "lenient")]
    pub run_configs: BTreeMap<String, dove_build::Selection>,
    /// The test command set up for each project no test runner serves, by
    /// [`project_key`] (the test explorer's "Add a test command").
    #[serde(deserialize_with = "lenient")]
    pub test_commands: BTreeMap<String, dove_tests::CustomConfig>,
    /// Whether the first run (the welcome) was finished or skipped. Missing
    /// from settings written before it existed: see [`Settings::load`].
    #[serde(deserialize_with = "lenient")]
    pub first_run_done: bool,
    /// The shortcut preset over dove's own keys.
    #[serde(deserialize_with = "lenient")]
    pub keymap: crate::first_run::keymap::Keymap,
    /// The desktop dock: when it shows, how it looks and where it was left.
    #[serde(deserialize_with = "lenient")]
    pub desktop_dock: crate::desktop_dock::DockSettings,
    /// The projects open in the main window, the shown one, the recent ones
    /// and the All projects layout. Settings from before it get it from
    /// `last_folder` (see `projects::model::migrate`).
    #[serde(deserialize_with = "lenient")]
    pub projects: crate::projects::ProjectsSettings,
    /// Whether the Changes pane shows the two sides of a diff side by side
    /// (the layout last picked there with L).
    #[serde(deserialize_with = "lenient")]
    pub changes_split: bool,
    /// How wide the Changes pane's files panel was dragged; `None` until it
    /// is.
    #[serde(deserialize_with = "lenient")]
    pub changes_tree_width: Option<f32>,
    /// Whether the Changes pane's files panel is hidden.
    #[serde(deserialize_with = "lenient")]
    pub changes_tree_hidden: bool,
    /// Where the browser live view was last dragged or resized to; `None`
    /// until it is.
    #[serde(deserialize_with = "lenient")]
    pub browser_view: Option<crate::browser_live::Place>,
    /// Per language (by the server registry's language id: `json`,
    /// `python`): its server switched off, run from a path of the user's,
    /// or not offered for install.
    #[serde(deserialize_with = "lenient")]
    pub language_servers: BTreeMap<String, LanguageServerSettings>,
    /// Live Share's name and network.
    #[serde(deserialize_with = "lenient")]
    pub live_share: LiveShareSettings,
    /// The Code view's layout preferences.
    #[serde(deserialize_with = "lenient")]
    pub code_layout: CodeLayout,
    /// The shell new terminals run; `None`: the system's default.
    #[serde(deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub terminal_shell: Option<TerminalShell>,
    /// The Settings page's values by their dotted ids (`editor.tab_size`):
    /// read and written through [`store`], kept here so saving these typed
    /// settings keeps them.
    #[serde(flatten)]
    pub values: serde_json::Map<String, serde_json::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: None,
            last_folder: None,
            pace: Pace::default(),
            lean_look: true,
            nest_enabled: true,
            nest_opens_as: NestMode::default(),
            smooth_caret: true,
            smooth_scroll: true,
            typing_animation: true,
            recent_models: Vec::new(),
            open_problems_on_failure: true,
            format_on_save: false,
            resume_interrupted_agents: false,
            run_configs: BTreeMap::new(),
            test_commands: BTreeMap::new(),
            first_run_done: false,
            keymap: Default::default(),
            desktop_dock: Default::default(),
            projects: Default::default(),
            changes_split: false,
            changes_tree_width: None,
            changes_tree_hidden: false,
            browser_view: None,
            language_servers: BTreeMap::new(),
            live_share: LiveShareSettings::default(),
            code_layout: CodeLayout::default(),
            terminal_shell: None,
            values: serde_json::Map::new(),
        }
    }
}

/// What the user set for one language's server (Settings › Toolchains).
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

pub fn config_dir() -> PathBuf {
    dove_home::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("dove")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        match read_user_file() {
            Ok(Some(raw)) => Self::from_json(raw),
            Ok(None) | Err(_) => Self::default(),
        }
    }

    /// The settings in `raw` (a settings.json's JSON). Keys this dove has no
    /// field for (the page's dotted ids, an older or newer dove's fields)
    /// stay in `values`, so saving writes them back untouched.
    pub fn from_json(raw: serde_json::Value) -> Self {
        // Someone who used dove before the first run existed is done with it.
        let first_run_done = crate::first_run::first_run_done(&raw);
        let mut settings: Self = serde_json::from_value(raw).unwrap_or_default();
        settings.first_run_done = first_run_done;
        settings
    }

    /// Write settings.json. While the file there isn't a JSON object (a
    /// typo made in the editor), nothing is written: saving would replace
    /// everything in it with defaults.
    pub fn save(&self) -> Result<()> {
        read_user_file()?;
        let saved = write_json(&settings_path(), self);
        store::forget_user();
        saved
    }
}

/// settings.json's JSON: None when there is none yet (or it is blank), an
/// error when it can't be read or isn't a JSON object.
fn read_user_file() -> Result<Option<serde_json::Value>> {
    let path = settings_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(raw) if raw.is_object() => Ok(Some(raw)),
        Ok(_) => anyhow::bail!("{} isn't a JSON object: fix it, then dove saves again", path.display()),
        Err(err) => anyhow::bail!("{} isn't valid JSON ({err}): fix it, then dove saves again", path.display()),
    }
}

impl Settings {
    /// Install the caret, scroll and typing motion switches as the globals
    /// inputs, editors and scrollables read, and redraw every window. They are
    /// independent of [`Pace`]. Under the lean look (`crate::lean`) all of
    /// them are off.
    pub fn apply_motion(&self, cx: &mut App) {
        let moving = !crate::lean::is_on(cx);
        cx.set_global(InputMotion {
            smooth_caret: moving && self.smooth_caret,
            smooth_scroll: moving && self.smooth_scroll,
            typing_animation: moving && self.typing_animation,
        });
        cx.set_global(ScrollMotion {
            smooth: moving && self.smooth_scroll,
        });
        cx.refresh_windows();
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
    let name = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());
    let safe: String = name
        .chars()
        .map(|ch| if ch.is_alphanumeric() || ch == '-' || ch == '_' { ch } else { '_' })
        .collect();
    config_dir()
        .join("layouts")
        .join(format!("{safe}-{:016x}.json", hasher.finish()))
}

/// Write `value` as pretty JSON, atomically (write a sibling then rename).
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let json = serde_json::to_string_pretty(value)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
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
    fn settings_written_with_the_old_chrome_still_load() {
        let old = r#"{"theme": "Light", "material": "Glass", "dock_labels": "All", "folder_popovers": false,
            "files_drawer_pinned": false, "format_on_save": true}"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(settings.theme.as_deref(), Some("Light"));
        assert!(settings.format_on_save, "what is still a setting keeps its value");
    }

    #[test]
    fn the_default_shell_survives_a_save_and_a_broken_one_falls_back_to_the_system_s() {
        let chosen = TerminalShell { program: r"C:\Windows\System32\wsl.exe".into(), args: vec!["-d".into(), "Ubuntu".into()] };
        let settings = Settings { terminal_shell: Some(chosen.clone()), ..Settings::default() };
        let saved = serde_json::to_string(&settings).unwrap();
        let loaded: Settings = serde_json::from_str(&saved).unwrap();
        assert_eq!(loaded.terminal_shell, Some(chosen));
        let broken: Settings = serde_json::from_str(r#"{"terminal_shell": "pwsh"}"#).unwrap();
        assert_eq!(broken.terminal_shell, None);
        let unset = serde_json::to_string(&Settings::default()).unwrap();
        assert!(!unset.contains("terminal_shell"), "no choice writes nothing");
    }
}
