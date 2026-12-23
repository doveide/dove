//! Core identity, appearance, and selection types for Dove themes.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Whether a theme targets a dark or light surface hierarchy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    Dark,
    Light,
}

impl Appearance {
    #[inline]
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    #[inline]
    pub const fn is_light(self) -> bool {
        matches!(self, Self::Light)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// Stable identifier and appearance for a loaded theme.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThemeKey {
    /// Canonical normalized slug (e.g. `"dark"`, `"light"`, `"gruvbox-dark"`).
    pub id: String,
    pub appearance: Appearance,
}

impl Default for ThemeKey {
    fn default() -> Self {
        Self::dark()
    }
}

impl ThemeKey {
    pub fn new(id: impl Into<String>, appearance: Appearance) -> Self {
        let raw = id.into();
        Self { id: normalize_theme_id(&raw), appearance }
    }

    pub fn dark() -> Self {
        Self { id: "dark".to_owned(), appearance: Appearance::Dark }
    }

    pub fn light() -> Self {
        Self { id: "light".to_owned(), appearance: Appearance::Light }
    }

    #[inline]
    pub fn is_dark(&self) -> bool {
        self.appearance.is_dark()
    }

    #[inline]
    pub fn is_light(&self) -> bool {
        self.appearance.is_light()
    }
}

/// Normalize a theme display name, slug, or legacy alias into a canonical ID.
///
/// Legacy aliases:
/// - `"Dark"`, `"Dusk"`, `"Dove Dark"` -> `"dark"`
/// - `"Light"`, `"Ivory"`, `"Dove Light"` -> `"light"`
pub fn normalize_theme_id(name: &str) -> String {
    let trimmed = name.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "dark" | "dusk" | "dove dark" | "dove-dark" => return "dark".to_owned(),
        "light" | "ivory" | "dove light" | "dove-light" => return "light".to_owned(),
        _ => {}
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut prev_dash = true;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() { "custom".to_owned() } else { out }
}

/// How Dove chooses between the dark and light theme slots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Follow the operating system's dark/light appearance using the `dark` and `light` slots.
    System,
    /// Always use the `dark` slot.
    #[default]
    Dark,
    /// Always use the `light` slot.
    Light,
}

impl ThemeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

/// User theme selection with dual dark/light slots and `system | dark | light` mode.
///
/// Accepts both legacy flat strings (`"dark"`, `"light"`, `"system"`, `"gruvbox-dark"`,
/// `"Dusk"`, `"Ivory"`) and structured objects:
/// ```json
/// { "mode": "system", "dark": "gruvbox-dark", "light": "ayu-light" }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeSelection {
    #[serde(default)]
    pub mode: ThemeMode,
    #[serde(default = "default_dark_slot")]
    pub dark: String,
    #[serde(default = "default_light_slot")]
    pub light: String,
}

fn default_dark_slot() -> String {
    "dark".to_owned()
}

fn default_light_slot() -> String {
    "light".to_owned()
}

impl Default for ThemeSelection {
    fn default() -> Self {
        Self { mode: ThemeMode::Dark, dark: default_dark_slot(), light: default_light_slot() }
    }
}

impl ThemeSelection {
    pub fn dark(theme_id: impl Into<String>) -> Self {
        Self { mode: ThemeMode::Dark, dark: normalize_theme_id(&theme_id.into()), light: default_light_slot() }
    }

    pub fn light(theme_id: impl Into<String>) -> Self {
        Self { mode: ThemeMode::Light, dark: default_dark_slot(), light: normalize_theme_id(&theme_id.into()) }
    }

    pub fn system(dark_id: impl Into<String>, light_id: impl Into<String>) -> Self {
        Self { mode: ThemeMode::System, dark: normalize_theme_id(&dark_id.into()), light: normalize_theme_id(&light_id.into()) }
    }

    /// Resolve which theme ID should be active for the given OS appearance.
    pub fn active_id(&self, os_appearance: Appearance) -> &str {
        match self.mode {
            ThemeMode::Dark => &self.dark,
            ThemeMode::Light => &self.light,
            ThemeMode::System => match os_appearance {
                Appearance::Dark => &self.dark,
                Appearance::Light => &self.light,
            },
        }
    }

    /// Parse `appearance.theme` from a JSON value (either a legacy flat string or
    /// a structured `{ mode, dark, light }` object).
    ///
    /// `appearance_lookup` lets a flat custom theme name like `"ayu-light"` be placed
    /// into the light slot automatically when the registry knows its appearance.
    pub fn from_value_with_lookup(value: &Value, appearance_lookup: impl Fn(&str) -> Option<Appearance>) -> Self {
        match value {
            Value::String(raw) => Self::from_str_with_lookup(raw, appearance_lookup),
            Value::Object(map) => {
                let mode = map.get("mode").and_then(Value::as_str).and_then(ThemeMode::parse).unwrap_or(ThemeMode::System);
                let dark = map
                    .get("dark")
                    .and_then(Value::as_str)
                    .map(normalize_theme_id)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(default_dark_slot);
                let light = map
                    .get("light")
                    .and_then(Value::as_str)
                    .map(normalize_theme_id)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(default_light_slot);
                Self { mode, dark, light }
            }
            _ => Self::default(),
        }
    }

    /// Parse without a registry lookup (legacy `"light"` / `"ivory"` / `"dove light"` -> Light,
    /// `"system"` / `"auto"` -> System, `"dark"` / `"dusk"` / `"dove dark"` -> Dark, other
    /// strings default to the dark slot unless the name ends with `light`).
    pub fn from_value(value: &Value) -> Self {
        Self::from_value_with_lookup(value, |id| if id == "light" || id.ends_with("-light") { Some(Appearance::Light) } else { None })
    }

    pub fn from_str_with_lookup(raw: &str, appearance_lookup: impl Fn(&str) -> Option<Appearance>) -> Self {
        let lower = raw.trim().to_ascii_lowercase();
        match lower.as_str() {
            "" | "dark" | "dusk" | "dove dark" | "dove-dark" => Self::default(),
            "light" | "ivory" | "dove light" | "dove-light" => Self::light("light"),
            "system" | "auto" => Self::system("dark", "light"),
            _ => {
                let id = normalize_theme_id(raw);
                match appearance_lookup(&id) {
                    Some(Appearance::Light) => Self::light(id),
                    _ => Self::dark(id),
                }
            }
        }
    }

    /// Layer optional flat overrides (`appearance.theme.mode`, `appearance.theme.dark`,
    /// `appearance.theme.light`) on top of this selection.
    pub fn apply_slot_overrides(&mut self, mode: Option<&str>, dark: Option<&str>, light: Option<&str>) {
        if let Some(m) = mode.and_then(ThemeMode::parse) {
            self.mode = m;
        }
        if let Some(d) = dark.filter(|s| !s.trim().is_empty()) {
            self.dark = normalize_theme_id(d);
        }
        if let Some(l) = light.filter(|s| !s.trim().is_empty()) {
            self.light = normalize_theme_id(l);
        }
    }

    /// Serialize compactly for `settings.jsonc`: uses a simple string (`"dark"`,
    /// `"light"`, `"system"`) when both slots are the default built-ins, or a
    /// structured object whenever custom slots are configured.
    pub fn to_setting_value(&self) -> Value {
        if self.dark == "dark" && self.light == "light" {
            Value::String(self.mode.as_str().to_owned())
        } else {
            json!({
                "mode": self.mode.as_str(),
                "dark": self.dark,
                "light": self.light,
            })
        }
    }
}

/// Where a theme definition was loaded from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemeSource {
    BuiltIn,
    User(std::path::PathBuf),
}
