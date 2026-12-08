//! Where dove keeps its state on disk, and the small settings file.
//!
//! Everything lives under the platform config directory
//! (`%APPDATA%\dove` on Windows, `~/.config/dove` on Linux,
//! `~/Library/Application Support/dove` on macOS; under `DOVE_HOME` in a
//! test instance, see `dove_home::config_dir`):
//!
//! - `settings.json`: theme, last folder, motion pace and smoothing, window
//!   material, navigation preferences, the default agent, the recently
//!   picked agent models, each project's run configuration and the test
//!   commands set up for projects no test runner serves, and the desktop
//!   dock's settings with where it was left on each monitor, the open and
//!   recent projects, and each language's server switch, own program and
//!   arguments, and whether to offer installing it, whether saving formats
//!   a file, and Live Share's name and network (`live_share`).
//! - `layouts/<hash>.json`: the dock layout of each workspace folder.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use gpui_kit::{App, ScrollMotion, base::input::InputMotion};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

pub use crate::motion::Pace;

/// What the window is made of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Material {
    /// Translucent, blurred window with glass surfaces.
    #[default]
    Glass,
    /// Translucent, blurred window with lighter frosting.
    Clear,
    /// Opaque window.
    Solid,
}

impl Material {
    /// Whether the window shows the blurred desktop behind it.
    pub fn is_translucent(self) -> bool {
        matches!(self, Material::Glass | Material::Clear)
    }

    /// The material a window can have on this system: `self`, or Solid where
    /// [`translucency_available`] says Glass and Clear are not.
    pub fn on_this_system(self) -> Material {
        if self.is_translucent() && !translucency_available() {
            Material::Solid
        } else {
            self
        }
    }
}

/// Whether this system offers Glass and Clear. Not Windows 10: there a window
/// over the blurred desktop lags behind the mouse while it is dragged or
/// resized, with either of the system's blurs (acrylic or blur-behind), so
/// dove's window is Solid whatever Material says. The setting is kept.
pub fn translucency_available() -> bool {
    translucent_on(windows_build())
}

/// Windows 11 is build 22000 and later; `None` is not Windows (or a Windows
/// that didn't say), which keeps the translucent materials.
fn translucent_on(windows_build: Option<u32>) -> bool {
    windows_build.is_none_or(|build| build >= 22_000)
}

/// The Windows build dove runs on (19045 for Windows 10 22H2), read once.
#[cfg(windows)]
fn windows_build() -> Option<u32> {
    use windows::{Wdk::System::SystemServices::RtlGetVersion, Win32::System::SystemInformation::OSVERSIONINFOW};

    static BUILD: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // RtlGetVersion, unlike GetVersionEx, reports the real build whatever
        // the exe's manifest says.
        unsafe { RtlGetVersion(&mut version) }
            .is_ok()
            .then_some(version.dwBuildNumber)
    })
}

#[cfg(not(windows))]
fn windows_build() -> Option<u32> {
    None
}

/// How the nest (project overview) opens from its key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NestMode {
    /// Shown while the key is held.
    #[default]
    Hold,
    /// Press to open, press again to close.
    Toggle,
}

/// Which dock bar items show their text label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DockLabels {
    /// Only the active item.
    #[default]
    Active,
    All,
    None,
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
    #[serde(deserialize_with = "lenient")]
    pub material: Material,
    /// Whether dove takes the lean look by itself where no graphics card
    /// draws it (`crate::lean`): an opaque window, no motion and a steady
    /// caret, whatever `material` and the motion settings say.
    #[serde(deserialize_with = "lenient_true")]
    pub lean_look: bool,
    /// Whether the nest overview is available.
    #[serde(deserialize_with = "lenient_true")]
    pub nest_enabled: bool,
    #[serde(deserialize_with = "lenient")]
    pub nest_opens_as: NestMode,
    /// Whether the files drawer starts pinned open.
    #[serde(deserialize_with = "lenient_true")]
    pub files_drawer_pinned: bool,
    /// Whether path segments open folder popovers.
    #[serde(deserialize_with = "lenient_true")]
    pub folder_popovers: bool,
    #[serde(deserialize_with = "lenient")]
    pub dock_labels: DockLabels,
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
    /// The macOS permissions dove last saw on (`permissions::Permission::key`),
    /// to tell the user when macOS turns one off, as it does when dove is
    /// updated or reinstalled.
    #[serde(deserialize_with = "lenient")]
    pub permissions_granted: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: None,
            last_folder: None,
            pace: Pace::default(),
            material: Material::default(),
            lean_look: true,
            nest_enabled: true,
            nest_opens_as: NestMode::default(),
            files_drawer_pinned: true,
            folder_popovers: true,
            dock_labels: DockLabels::default(),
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
            permissions_granted: Vec::new(),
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
        let Some(raw) = std::fs::read_to_string(settings_path())
            .ok()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        else {
            return Self::default();
        };
        // Someone who used dove before the first run existed is done with it.
        let first_run_done = crate::first_run::first_run_done(&raw);
        let mut settings: Self = serde_json::from_value(raw).unwrap_or_default();
        settings.first_run_done = first_run_done;
        settings
    }

    pub fn save(&self) -> Result<()> {
        write_json(&settings_path(), self)
    }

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
    fn glass_and_clear_need_windows_11() {
        assert!(!translucent_on(Some(19045)), "Windows 10 22H2");
        assert!(!translucent_on(Some(21999)));
        assert!(translucent_on(Some(22000)), "Windows 11 21H2");
        assert!(translucent_on(Some(26100)));
        assert!(translucent_on(None), "not Windows");
    }

    #[cfg(windows)]
    #[test]
    fn reads_the_windows_build() {
        // Windows 10's first build is 10240.
        assert!(windows_build().is_some_and(|build| build >= 10240), "{:?}", windows_build());
    }
}
