//! Theme registry (built-in + user themes) and non-destructive live preview manager.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use crate::{
    file::{
        BUILTIN_AYU_LIGHT_JSON, BUILTIN_CATPPUCCIN_MOCHA_JSON, BUILTIN_DARK_JSON, BUILTIN_GRUVBOX_DARK_JSON, BUILTIN_LIGHT_JSON,
        BUILTIN_NORD_JSON, ThemeDiagnostic, ThemeOverrides, parse_theme_file, parse_theme_str,
    },
    palette::ThemeSpec,
    types::{Appearance, ThemeKey, ThemeMode, ThemeSelection, ThemeSource, normalize_theme_id},
};

/// Curated display ordering for Dove's built-in themes.
const BUILTIN_ORDER: &[&str] = &["dark", "light", "gruvbox-dark", "ayu-light", "nord", "catppuccin-mocha"];

/// Returns true if `path` has a `.json` or `.jsonc` extension.
pub fn is_theme_filename(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("json") || ext.eq_ignore_ascii_case("jsonc"))
}

/// Resolve the user themes directory (`<config>/dove/themes`).
pub fn user_themes_dir() -> PathBuf {
    dove_config::paths::user_config_dir().join("themes")
}

/// Registry holding built-in themes and user-authored theme files.
#[derive(Clone, Debug)]
pub struct ThemeRegistry {
    builtins: BTreeMap<String, ThemeSpec>,
    themes: BTreeMap<String, ThemeSpec>,
    /// Tracks which theme IDs were loaded from each user file path so edits and
    /// removals cleanly update or restore built-ins.
    file_index: BTreeMap<PathBuf, Vec<String>>,
    diagnostics: Vec<ThemeDiagnostic>,
}

impl Default for ThemeRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl ThemeRegistry {
    /// Create a registry pre-populated with Dove's embedded built-in themes.
    pub fn with_builtins() -> Self {
        let mut builtins = BTreeMap::new();
        for raw in [
            BUILTIN_DARK_JSON,
            BUILTIN_LIGHT_JSON,
            BUILTIN_GRUVBOX_DARK_JSON,
            BUILTIN_AYU_LIGHT_JSON,
            BUILTIN_NORD_JSON,
            BUILTIN_CATPPUCCIN_MOCHA_JSON,
        ] {
            for spec in parse_theme_str(raw, ThemeSource::BuiltIn).expect("embedded built-in theme must parse") {
                builtins.insert(spec.key.id.clone(), spec);
            }
        }
        Self { themes: builtins.clone(), builtins, file_index: BTreeMap::new(), diagnostics: Vec::new() }
    }

    /// Create a registry with built-in themes plus any valid theme files in `dir`.
    pub fn load(user_dir: &Path) -> Self {
        let mut reg = Self::with_builtins();
        reg.load_user_dir(user_dir);
        reg
    }

    /// Scan `dir` for `*.json` and `*.jsonc` files, adding valid user themes
    /// while collecting diagnostics for broken files without dropping valid ones.
    pub fn load_user_dir(&mut self, dir: &Path) -> Vec<ThemeDiagnostic> {
        let mut new_diags = Vec::new();
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            return new_diags;
        };

        let mut paths: Vec<PathBuf> =
            read_dir.flatten().map(|entry| entry.path()).filter(|p| p.is_file() && is_theme_filename(p)).collect();
        paths.sort();

        for path in paths {
            if let Err(diag) = self.reload_user_file(&path) {
                new_diags.push(diag);
            }
        }
        self.diagnostics = new_diags.clone();
        new_diags
    }

    /// Parse and install (or update) all themes defined in `path`.
    ///
    /// If parsing or validation fails, **no existing theme is modified or removed**
    /// and a [`ThemeDiagnostic`] error is returned.
    pub fn reload_user_file(&mut self, path: &Path) -> Result<Vec<ThemeKey>, ThemeDiagnostic> {
        let parsed = match parse_theme_file(path) {
            Ok(specs) => specs,
            Err(err) => {
                let diag = ThemeDiagnostic::new(Some(path.to_path_buf()), format!("{err:#}"));
                return Err(diag);
            }
        };

        // Valid parse: swap out any previous IDs from this file that are no longer present.
        let new_ids: Vec<String> = parsed.iter().map(|s| s.key.id.clone()).collect();
        if let Some(old_ids) = self.file_index.get(path).cloned() {
            for old_id in old_ids {
                if !new_ids.contains(&old_id) {
                    self.restore_or_remove(&old_id);
                }
            }
        }

        let mut keys = Vec::with_capacity(parsed.len());
        for spec in parsed {
            keys.push(spec.key.clone());
            self.themes.insert(spec.key.id.clone(), spec);
        }
        self.file_index.insert(path.to_path_buf(), new_ids);
        self.diagnostics.retain(|d| d.path.as_deref() != Some(path));
        Ok(keys)
    }

    /// Remove all user themes previously loaded from `path`, restoring built-in
    /// themes if `path` had overridden one.
    pub fn remove_user_file(&mut self, path: &Path) -> Vec<ThemeKey> {
        let mut affected = Vec::new();
        if let Some(old_ids) = self.file_index.remove(path) {
            for id in old_ids {
                if let Some(restored) = self.restore_or_remove(&id) {
                    affected.push(restored);
                }
            }
        }
        self.diagnostics.retain(|d| d.path.as_deref() != Some(path));
        affected
    }

    fn restore_or_remove(&mut self, id: &str) -> Option<ThemeKey> {
        if let Some(builtin) = self.builtins.get(id).cloned() {
            let key = builtin.key.clone();
            self.themes.insert(id.to_owned(), builtin);
            Some(key)
        } else {
            self.themes.remove(id).map(|removed| removed.key)
        }
    }

    /// Look up a theme by canonical ID, display name, or legacy alias.
    pub fn get(&self, id_or_name: &str) -> Option<&ThemeSpec> {
        let normalized = normalize_theme_id(id_or_name);
        if let Some(spec) = self.themes.get(&normalized) {
            return Some(spec);
        }
        self.themes.values().find(|spec| spec.name.eq_ignore_ascii_case(id_or_name.trim()))
    }

    /// Look up a theme by its [`ThemeKey`].
    pub fn get_by_key(&self, key: &ThemeKey) -> Option<&ThemeSpec> {
        self.themes.get(&key.id)
    }

    /// Return the default built-in theme for `appearance`.
    pub fn fallback(&self, appearance: Appearance) -> &ThemeSpec {
        let id = match appearance {
            Appearance::Dark => "dark",
            Appearance::Light => "light",
        };
        self.themes.get(id).or_else(|| self.builtins.get(id)).expect("built-in dark and light themes always exist")
    }

    /// Resolve a [`ThemeSelection`] against `os_appearance`, safely falling back
    /// to the matching built-in theme if the configured ID is unavailable.
    pub fn resolve(&self, selection: &ThemeSelection, os_appearance: Appearance) -> &ThemeSpec {
        let target_id = selection.active_id(os_appearance);
        if let Some(spec) = self.get(target_id) {
            return spec;
        }
        let fallback_appearance = match selection.mode {
            ThemeMode::Dark => Appearance::Dark,
            ThemeMode::Light => Appearance::Light,
            ThemeMode::System => os_appearance,
        };
        self.fallback(fallback_appearance)
    }

    /// Parse `appearance.theme` using this registry to infer the appearance of
    /// flat custom theme names (e.g. `"ayu-light"` -> Light slot).
    pub fn parse_selection(&self, value: &serde_json::Value) -> ThemeSelection {
        ThemeSelection::from_value_with_lookup(value, |id| self.get(id).map(|spec| spec.key.appearance))
    }

    /// All loaded themes: built-ins in curated order first, then user themes sorted by name.
    pub fn list(&self) -> Vec<&ThemeSpec> {
        let mut out = Vec::with_capacity(self.themes.len());
        for id in BUILTIN_ORDER {
            if let Some(spec) = self.themes.get(*id) {
                out.push(spec);
            }
        }
        let mut extras: Vec<&ThemeSpec> = self.themes.values().filter(|s| !BUILTIN_ORDER.contains(&s.key.id.as_str())).collect();
        extras.sort_by_key(|a| a.name.to_ascii_lowercase());
        out.extend(extras);
        out
    }

    /// Themes matching `appearance`, in display order.
    pub fn list_by_appearance(&self, appearance: Appearance) -> Vec<&ThemeSpec> {
        self.list().into_iter().filter(|spec| spec.key.appearance == appearance).collect()
    }

    /// Theme identifiers for JSON Schema dynamic enums (`"system"` plus every loaded theme ID).
    pub fn theme_ids(&self) -> Vec<String> {
        let mut ids = Vec::with_capacity(self.themes.len() + 1);
        ids.push("system".to_owned());
        for spec in self.list() {
            ids.push(spec.key.id.clone());
        }
        ids
    }

    /// Diagnostics collected during the last user-directory scan.
    pub fn diagnostics(&self) -> &[ThemeDiagnostic] {
        &self.diagnostics
    }

    /// Register or replace a theme directly in memory (useful for tests).
    pub fn insert(&mut self, spec: ThemeSpec) {
        self.themes.insert(spec.key.id.clone(), spec);
    }
}

/// Stateful, GPUI-free theme controller managing selection, OS appearance,
/// user `theme_overrides`, and non-destructive live preview.
#[derive(Clone, Debug)]
pub struct ThemeManager {
    registry: ThemeRegistry,
    selection: ThemeSelection,
    os_appearance: Appearance,
    overrides: ThemeOverrides,
    preview: Option<ThemeKey>,
}

impl Default for ThemeManager {
    fn default() -> Self {
        Self::new(ThemeRegistry::with_builtins())
    }
}

impl ThemeManager {
    pub fn new(registry: ThemeRegistry) -> Self {
        Self {
            registry,
            selection: ThemeSelection::default(),
            os_appearance: Appearance::Dark,
            overrides: ThemeOverrides::default(),
            preview: None,
        }
    }

    pub fn registry(&self) -> &ThemeRegistry {
        &self.registry
    }

    pub fn registry_mut(&mut self) -> &mut ThemeRegistry {
        &mut self.registry
    }

    pub fn selection(&self) -> &ThemeSelection {
        &self.selection
    }

    pub fn set_selection(&mut self, selection: ThemeSelection) {
        self.selection = selection;
    }

    pub fn os_appearance(&self) -> Appearance {
        self.os_appearance
    }

    pub fn set_os_appearance(&mut self, appearance: Appearance) {
        self.os_appearance = appearance;
    }

    pub fn overrides(&self) -> &ThemeOverrides {
        &self.overrides
    }

    pub fn set_overrides(&mut self, overrides: ThemeOverrides) {
        self.overrides = overrides;
    }

    /// Key of the committed theme (ignoring any active live preview).
    pub fn committed_key(&self) -> ThemeKey {
        self.registry.resolve(&self.selection, self.os_appearance).key.clone()
    }

    /// Key of the currently displayed theme (live preview if set, else committed).
    pub fn active_key(&self) -> ThemeKey {
        if let Some(ref key) = self.preview
            && let Some(spec) = self.registry.get(&key.id)
        {
            return spec.key.clone();
        }
        self.committed_key()
    }

    /// Whether a non-destructive live preview is currently active.
    pub fn is_previewing(&self) -> bool {
        self.preview.is_some()
    }

    /// Enter or update live preview without mutating [`Self::selection`].
    pub fn set_preview(&mut self, key: Option<ThemeKey>) {
        self.preview = key.and_then(|k| self.registry.get(&k.id).map(|spec| spec.key.clone()));
    }

    /// Cancel live preview and revert to the committed selection.
    /// Returns `true` if a preview was active.
    pub fn cancel_preview(&mut self) -> bool {
        self.preview.take().is_some()
    }

    /// Commit the active live preview into [`Self::selection`] (preserving the
    /// opposite appearance slot) and exit preview mode.
    pub fn commit_preview(&mut self) -> Option<ThemeKey> {
        let key = self.preview.take()?;
        let spec = self.registry.get(&key.id)?;
        let committed = spec.key.clone();
        match committed.appearance {
            Appearance::Dark => {
                self.selection.mode = ThemeMode::Dark;
                self.selection.dark = committed.id.clone();
            }
            Appearance::Light => {
                self.selection.mode = ThemeMode::Light;
                self.selection.light = committed.id.clone();
            }
        }
        Some(committed)
    }

    /// Resolve the active [`ThemeSpec`] with user `appearance.theme_overrides` refined on top.
    pub fn active_theme(&self) -> ThemeSpec {
        let base = if let Some(ref key) = self.preview
            && let Some(spec) = self.registry.get(&key.id)
        {
            spec.clone()
        } else {
            self.registry.resolve(&self.selection, self.os_appearance).clone()
        };
        let mut resolved = base;
        self.overrides.apply_to(&mut resolved);
        resolved
    }
}
