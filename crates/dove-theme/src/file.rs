//! Parsing theme files (`.json` / `.jsonc`) and `appearance.theme_overrides`
//! into typed [`ThemeSpec`] and [`ThemeSpecOverride`] structures.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use anyhow::{Context as _, Result, anyhow, bail};
use dove_types::{Hsla, Rgba};
use serde_json::{Map, Value};

use crate::{
    palette::{
        AgentRoleColors, AgentRoleColorsOverride, DesignMetrics, DesignMetricsOverride, FileTypePalette, FileTypePaletteOverride,
        FlamePalette, FlamePaletteOverride, FlowPalette, FlowPaletteOverride, SyntaxPalette, SyntaxPaletteOverride, ThemePalette,
        ThemePaletteOverride, ThemeSpec, ThemeSpecOverride,
    },
    refine::Refineable as _,
    syntax::{SyntaxTheme, parse_syntax_theme_override},
    types::{Appearance, ThemeKey, ThemeSource, normalize_theme_id},
    vars,
};

/// Embedded built-in theme data files.
pub const BUILTIN_DARK_JSON: &str = include_str!("../themes/dark.json");
pub const BUILTIN_LIGHT_JSON: &str = include_str!("../themes/light.json");
pub const BUILTIN_GRUVBOX_DARK_JSON: &str = include_str!("../themes/gruvbox-dark.json");
pub const BUILTIN_AYU_LIGHT_JSON: &str = include_str!("../themes/ayu-light.json");
pub const BUILTIN_NORD_JSON: &str = include_str!("../themes/nord.json");
pub const BUILTIN_CATPPUCCIN_MOCHA_JSON: &str = include_str!("../themes/catppuccin-mocha.json");

/// A non-fatal warning or error recorded while loading or reloading a theme file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeDiagnostic {
    pub path: Option<PathBuf>,
    pub message: String,
}

impl ThemeDiagnostic {
    pub fn new(path: Option<PathBuf>, message: impl Into<String>) -> Self {
        Self { path, message: message.into() }
    }
}

/// Complete default dark [`ThemePalette`] loaded from the embedded `dark.json`.
pub fn default_dark_palette() -> &'static ThemePalette {
    static DARK: OnceLock<ThemePalette> = OnceLock::new();
    DARK.get_or_init(|| {
        let mut root = dove_config::jsonc::parse_value(BUILTIN_DARK_JSON).expect("built-in dark.json must be valid JSON");
        resolve_root_vars(&mut root).expect("built-in dark.json vars must resolve");
        let colors = root.get("colors").and_then(Value::as_object).expect("built-in dark.json must have colors object");
        parse_complete_palette(colors).expect("built-in dark.json must define all palette tokens")
    })
}

/// Complete default light [`ThemePalette`] loaded from the embedded `light.json`.
pub fn default_light_palette() -> &'static ThemePalette {
    static LIGHT: OnceLock<ThemePalette> = OnceLock::new();
    LIGHT.get_or_init(|| {
        let mut root = dove_config::jsonc::parse_value(BUILTIN_LIGHT_JSON).expect("built-in light.json must be valid JSON");
        resolve_root_vars(&mut root).expect("built-in light.json vars must resolve");
        let colors = root.get("colors").and_then(Value::as_object).expect("built-in light.json must have colors object");
        parse_complete_palette(colors).expect("built-in light.json must define all palette tokens")
    })
}

/// Complete default palette for `appearance`.
pub fn default_palette_for(appearance: Appearance) -> ThemePalette {
    match appearance {
        Appearance::Dark => default_dark_palette().clone(),
        Appearance::Light => default_light_palette().clone(),
    }
}

/// Parse one or more themes from a `.json` or `.jsonc` string.
///
/// Supports both single-theme files (`{ "name": "...", "appearance": "dark", "colors": { ... } }`)
/// and theme bundle files (`{ "author": "...", "themes": [ { ... }, ... ] }`).
pub fn parse_theme_str(content: &str, source: ThemeSource) -> Result<Vec<ThemeSpec>> {
    let root = dove_config::jsonc::parse_value(content).map_err(|err| anyhow!("invalid JSONC: {err}"))?;
    let Some(obj) = root.as_object() else {
        bail!("theme file root must be a JSON object");
    };

    if obj.contains_key("themes") {
        // Multi-theme bundle: inherit top-level `author` and `vars` into each entry.
        let top_author = obj.get("author").and_then(Value::as_str).map(str::to_owned);
        let top_vars = obj.get("vars").and_then(Value::as_object).cloned();
        let Some(entries) = obj.get("themes").and_then(Value::as_array) else {
            bail!("\"themes\" must be an array of theme objects");
        };
        if entries.is_empty() {
            bail!("\"themes\" array must contain at least one theme");
        }
        let mut specs = Vec::with_capacity(entries.len());
        for (idx, entry) in entries.iter().enumerate() {
            let mut item = entry.clone();
            let Some(item_obj) = item.as_object_mut() else {
                bail!("themes[{idx}] must be an object");
            };
            if let Some(ref author) = top_author
                && !item_obj.contains_key("author")
            {
                item_obj.insert("author".to_owned(), Value::String(author.clone()));
            }
            if let Some(ref shared_vars) = top_vars {
                let mut merged = shared_vars.clone();
                if let Some(local) = item_obj.get("vars").and_then(Value::as_object) {
                    for (k, v) in local {
                        merged.insert(k.clone(), v.clone());
                    }
                }
                item_obj.insert("vars".to_owned(), Value::Object(merged));
            }
            let spec = parse_single_theme_value(item, source.clone(), None).with_context(|| format!("in themes[{idx}]"))?;
            specs.push(spec);
        }
        return Ok(specs);
    }

    let stem = match &source {
        ThemeSource::User(p) => p.file_stem().and_then(|s| s.to_str()).map(str::to_owned),
        ThemeSource::BuiltIn => None,
    };
    Ok(vec![parse_single_theme_value(root, source, stem.as_deref())?])
}

/// Read and parse a theme file from disk.
pub fn parse_theme_file(path: &Path) -> Result<Vec<ThemeSpec>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_theme_str(&text, ThemeSource::User(path.to_path_buf()))
}

fn resolve_root_vars(root: &mut Value) -> Result<()> {
    if let Some(raw_vars) = root.get("vars") {
        let Some(var_map) = raw_vars.as_object() else {
            bail!("\"vars\" must be an object mapping variable names to strings");
        };
        let resolved = vars::resolve_var_table(var_map)?;
        vars::substitute_vars(root, &resolved)?;
    } else {
        // Still validate that no unresolved `$var` / `var(...)` slipped in without a vars map.
        vars::substitute_vars(root, &BTreeMap::new())?;
    }
    Ok(())
}

fn parse_single_theme_value(mut root: Value, source: ThemeSource, fallback_name: Option<&str>) -> Result<ThemeSpec> {
    resolve_root_vars(&mut root)?;

    let Some(obj) = root.as_object() else {
        bail!("theme definition must be a JSON object");
    };

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_name)
        .ok_or_else(|| anyhow!("theme is missing a non-empty \"name\" field"))?
        .to_owned();

    let id_raw = obj.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&name);

    let appearance = match obj.get("appearance").or_else(|| obj.get("mode")) {
        None => Appearance::Dark,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Appearance::Dark,
            "light" => Appearance::Light,
            other => bail!("invalid appearance {other:?}; expected \"dark\" or \"light\""),
        },
        Some(_) => bail!("\"appearance\" must be \"dark\" or \"light\""),
    };

    let author = obj.get("author").and_then(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let description = obj.get("description").and_then(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());

    let mut palette = default_palette_for(appearance);
    let palette_override = parse_palette_override_from_root(obj)?;
    palette.refine(&palette_override);

    let mut metrics = DesignMetrics::default();
    if let Some(metrics_val) = obj.get("metrics") {
        let Some(metrics_obj) = metrics_val.as_object() else {
            bail!("\"metrics\" must be an object");
        };
        let metrics_override = parse_metrics_override(metrics_obj)?;
        metrics.refine(&metrics_override);
    }

    Ok(ThemeSpec { key: ThemeKey::new(id_raw, appearance), name, author, description, source, palette, metrics })
}

/// User-configured `appearance.theme_overrides` from `settings.jsonc`.
///
/// Supports:
/// - Global overrides at the top level (`{ "panel_bg": "#18181a", "syntax": { "keyword": "#c678dd" } }`)
/// - Wildcard `"*"` global overrides (`{ "*": { "accent": "#ff6482" } }`)
/// - Theme-specific overrides keyed by theme ID or display name (`{ "gruvbox-dark": { ... }, "Ayu Light": { ... } }`)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThemeOverrides {
    pub global: ThemeSpecOverride,
    pub per_theme: BTreeMap<String, ThemeSpecOverride>,
}

impl ThemeOverrides {
    pub fn is_empty(&self) -> bool {
        self.global.is_empty() && self.per_theme.values().all(ThemeSpecOverride::is_empty)
    }

    /// Parse `appearance.theme_overrides` from a JSON value.
    pub fn from_value(value: &Value) -> Result<Self> {
        if value.is_null() {
            return Ok(Self::default());
        }
        let Some(obj) = value.as_object() else {
            bail!("appearance.theme_overrides must be a JSON object");
        };

        let mut out = Self::default();
        let mut global_map = Map::new();

        for (k, v) in obj {
            if k == "*" {
                let Some(sub) = v.as_object() else {
                    bail!("appearance.theme_overrides[\"*\"] must be an object");
                };
                let parsed = parse_spec_override_object(sub)?;
                merge_spec_override(&mut out.global, parsed);
                continue;
            }
            if is_override_section_or_token_key(k) {
                global_map.insert(k.clone(), v.clone());
                continue;
            }
            if let Some(sub) = v.as_object() {
                let theme_id = normalize_theme_id(k);
                let parsed = parse_spec_override_object(sub).with_context(|| format!("in theme_overrides[{k:?}]"))?;
                let entry = out.per_theme.entry(theme_id).or_default();
                merge_spec_override(entry, parsed);
            } else {
                // Unknown top-level scalar: pass to global parser so invalid color values report cleanly.
                global_map.insert(k.clone(), v.clone());
            }
        }

        if !global_map.is_empty() {
            let parsed = parse_spec_override_object(&global_map)?;
            merge_spec_override(&mut out.global, parsed);
        }

        Ok(out)
    }

    /// Apply global and theme-specific overrides on top of `spec`.
    pub fn apply_to(&self, spec: &mut ThemeSpec) {
        if !self.global.is_empty() {
            spec.refine(&self.global);
        }
        if let Some(specific) = self.per_theme.get(&spec.key.id) {
            spec.refine(specific);
        }
    }
}

fn merge_spec_override(base: &mut ThemeSpecOverride, extra: ThemeSpecOverride) {
    if let Some(p) = extra.palette {
        match &mut base.palette {
            Some(existing) => merge_palette_override(existing, p),
            None => base.palette = Some(p),
        }
    }
    if let Some(m) = extra.metrics {
        match &mut base.metrics {
            Some(existing) => merge_metrics_override(existing, m),
            None => base.metrics = Some(m),
        }
    }
}

fn merge_palette_override(dst: &mut ThemePaletteOverride, src: ThemePaletteOverride) {
    macro_rules! take_opt {
        ($($f:ident),+ $(,)?) => {
            $(if src.$f.is_some() { dst.$f = src.$f; })+
        };
    }
    take_opt!(
        window_bg,
        chrome_bg,
        panel_bg,
        raised_bg,
        hover_bg,
        surface_subtle,
        surface_hover,
        surface_active,
        surface_selected,
        border,
        border_subtle,
        border_default,
        border_strong,
        hairline,
        input_bg,
        tooltip_bg,
        tooltip_text,
        tooltip_border,
        popover_bg,
        sheet_bg,
        card_bg,
        well_bg,
        pill_bg,
        shadow,
        scrim,
        toggle_knob,
        agent_stack_bg,
        agent_stack_ring,
        warning_surface,
        error_surface,
        text,
        text_secondary,
        text_muted,
        text_faint,
        line_number,
        code_text,
        removed_text,
        removed_code,
        added_ink,
        step_done,
        error_text,
        struck_text,
        flag_ink,
        accent,
        accent_tint,
        accent_border,
        on_accent,
        link,
        primary,
        on_primary,
        danger,
        on_danger,
        warning,
        on_warning,
        status_done,
        on_success,
        red,
        yellow,
        green,
        blue,
        pink,
        teal,
        indigo,
        purple,
        orange,
        agent_roles,
        git_added,
        git_modified,
        git_deleted,
        git_conflict,
        mark_bg,
        brand_tile_bg,
        brand_mark_dark,
        brand_mark_light,
        flock_tile,
        flock_mark,
        avatars,
        filetype,
        syntax,
        flame,
        flow,
        terminal_ansi,
        terminal_selection,
    );
    if let Some(st) = src.syntax_theme {
        match &mut dst.syntax_theme {
            Some(existing) => existing.merge_from(st),
            None => dst.syntax_theme = Some(st),
        }
    }
}

fn merge_metrics_override(dst: &mut DesignMetricsOverride, src: DesignMetricsOverride) {
    macro_rules! take_opt {
        ($($f:ident),+ $(,)?) => {
            $(if src.$f.is_some() { dst.$f = src.$f; })+
        };
    }
    take_opt!(
        radius_pane,
        radius_control,
        radius_sheet,
        radius_bar,
        radius_popover,
        pane_gap,
        ui_font,
        mono_font,
        ui_size,
        mono_size,
        row_size,
        status_size,
        editor_line_height,
        line_number_size,
        chip_size,
        terminal_line_height,
        compact,
    );
}

fn is_override_section_or_token_key(key: &str) -> bool {
    matches!(
        key,
        "colors"
            | "syntax"
            | "filetype"
            | "flame"
            | "flow"
            | "terminal"
            | "metrics"
            | "vars"
            | "window_bg"
            | "chrome_bg"
            | "panel_bg"
            | "raised_bg"
            | "hover_bg"
            | "surface_subtle"
            | "surface_hover"
            | "surface_active"
            | "surface_selected"
            | "border"
            | "border_subtle"
            | "border_default"
            | "border_strong"
            | "hairline"
            | "input_bg"
            | "tooltip_bg"
            | "tooltip_text"
            | "tooltip_border"
            | "popover_bg"
            | "sheet_bg"
            | "card_bg"
            | "well_bg"
            | "pill_bg"
            | "shadow"
            | "scrim"
            | "toggle_knob"
            | "agent_stack_bg"
            | "agent_stack_ring"
            | "warning_surface"
            | "error_surface"
            | "text"
            | "text_secondary"
            | "text_muted"
            | "text_faint"
            | "line_number"
            | "code_text"
            | "removed_text"
            | "removed_code"
            | "added_ink"
            | "step_done"
            | "error_text"
            | "struck_text"
            | "flag_ink"
            | "accent"
            | "accent_tint"
            | "accent_border"
            | "on_accent"
            | "link"
            | "primary"
            | "on_primary"
            | "danger"
            | "on_danger"
            | "warning"
            | "on_warning"
            | "status_done"
            | "on_success"
            | "red"
            | "yellow"
            | "green"
            | "blue"
            | "pink"
            | "teal"
            | "indigo"
            | "purple"
            | "orange"
            | "agent_roles"
            | "git_added"
            | "git_modified"
            | "git_deleted"
            | "git_conflict"
            | "mark_bg"
            | "brand_tile_bg"
            | "brand_mark_dark"
            | "brand_mark_light"
            | "flock_tile"
            | "flock_mark"
            | "avatars"
            | "terminal_ansi"
            | "terminal_selection"
    )
}

fn parse_spec_override_object(obj: &Map<String, Value>) -> Result<ThemeSpecOverride> {
    let mut owned = Value::Object(obj.clone());
    if owned.get("vars").is_some() {
        resolve_root_vars(&mut owned)?;
    }
    let map = owned.as_object().expect("owned is Object");
    let palette = parse_palette_override_from_root(map)?;
    let metrics = match map.get("metrics") {
        Some(Value::Object(m)) => Some(parse_metrics_override(m)?),
        Some(_) => bail!("\"metrics\" must be an object"),
        None => None,
    };
    Ok(ThemeSpecOverride { palette: (!palette.is_empty()).then_some(palette), metrics })
}

fn parse_palette_override_from_root(root: &Map<String, Value>) -> Result<ThemePaletteOverride> {
    let mut out = if let Some(colors_val) = root.get("colors") {
        let Some(colors_obj) = colors_val.as_object() else {
            bail!("\"colors\" must be an object");
        };
        parse_palette_override_map(colors_obj)?
    } else {
        ThemePaletteOverride::default()
    };

    // Also accept flat color keys directly on the object (convenient for `theme_overrides`).
    let direct = parse_palette_override_map(root)?;
    merge_palette_override(&mut out, direct);

    // Optional top-level shorthand sections (`syntax`, `filetype`, `flame`, `flow`, `terminal`).
    if let Some(v) = root.get("syntax") {
        let Some(m) = v.as_object() else { bail!("\"syntax\" must be an object") };
        let (core, rich) = parse_syntax_section(m)?;
        out.syntax = Some(core);
        match &mut out.syntax_theme {
            Some(existing) => existing.merge_from(rich),
            None => out.syntax_theme = Some(rich),
        }
    }
    if let Some(v) = root.get("agent_roles") {
        let Some(m) = v.as_object() else { bail!("\"agent_roles\" must be an object") };
        out.agent_roles = Some(parse_agent_roles_override(m)?);
    }
    if let Some(v) = root.get("filetype") {
        let Some(m) = v.as_object() else { bail!("\"filetype\" must be an object") };
        out.filetype = Some(parse_filetype_override(m)?);
    }
    if let Some(v) = root.get("flame") {
        let Some(m) = v.as_object() else { bail!("\"flame\" must be an object") };
        out.flame = Some(parse_flame_override(m)?);
    }
    if let Some(v) = root.get("flow") {
        let Some(m) = v.as_object() else { bail!("\"flow\" must be an object") };
        out.flow = Some(parse_flow_override(m)?);
    }
    if let Some(v) = root.get("terminal") {
        let Some(m) = v.as_object() else { bail!("\"terminal\" must be an object") };
        if let Some(ansi) = m.get("ansi") {
            out.terminal_ansi = Some(parse_color_array::<16>(ansi, "terminal.ansi")?);
        }
        if let Some(sel) = m.get("selection") {
            out.terminal_selection = Some(parse_color_value(sel, "terminal.selection")?);
        }
    }

    Ok(out)
}

fn parse_color_value(val: &Value, field: &str) -> Result<Hsla> {
    let Some(s) = val.as_str() else {
        bail!("color token {field:?} must be a hex string (e.g. \"#409cff\")");
    };
    let rgba = Rgba::from_hex(s).with_context(|| format!("invalid color for {field:?}: {s:?}"))?;
    Ok(rgba.into())
}

fn opt_color(map: &Map<String, Value>, key: &str) -> Result<Option<Hsla>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => Ok(Some(parse_color_value(v, key)?)),
    }
}

fn req_color(map: &Map<String, Value>, key: &str) -> Result<Hsla> {
    opt_color(map, key)?.ok_or_else(|| anyhow!("missing required color token {key:?}"))
}

fn parse_color_array<const N: usize>(val: &Value, field: &str) -> Result<[Hsla; N]> {
    let Some(arr) = val.as_array() else {
        bail!("{field:?} must be an array of {N} hex colors");
    };
    if arr.len() != N {
        bail!("{field:?} must contain exactly {N} colors, got {}", arr.len());
    }
    let mut out = [Hsla::default(); N];
    for (idx, item) in arr.iter().enumerate() {
        out[idx] = parse_color_value(item, &format!("{field}[{idx}]"))?;
    }
    Ok(out)
}

fn parse_palette_override_map(map: &Map<String, Value>) -> Result<ThemePaletteOverride> {
    let mut o = ThemePaletteOverride {
        window_bg: opt_color(map, "window_bg")?,
        chrome_bg: opt_color(map, "chrome_bg")?,
        panel_bg: opt_color(map, "panel_bg")?,
        raised_bg: opt_color(map, "raised_bg")?,
        hover_bg: opt_color(map, "hover_bg")?,
        surface_subtle: opt_color(map, "surface_subtle")?,
        surface_hover: opt_color(map, "surface_hover")?,
        surface_active: opt_color(map, "surface_active")?,
        surface_selected: opt_color(map, "surface_selected")?,
        border: opt_color(map, "border")?,
        border_subtle: opt_color(map, "border_subtle")?,
        border_default: opt_color(map, "border_default")?,
        border_strong: opt_color(map, "border_strong")?,
        hairline: opt_color(map, "hairline")?,
        input_bg: opt_color(map, "input_bg")?,
        tooltip_bg: opt_color(map, "tooltip_bg")?,
        tooltip_text: opt_color(map, "tooltip_text")?,
        tooltip_border: opt_color(map, "tooltip_border")?,
        popover_bg: opt_color(map, "popover_bg")?,
        sheet_bg: opt_color(map, "sheet_bg")?,
        card_bg: opt_color(map, "card_bg")?,
        well_bg: opt_color(map, "well_bg")?,
        pill_bg: opt_color(map, "pill_bg")?,
        shadow: opt_color(map, "shadow")?,
        scrim: opt_color(map, "scrim")?,
        toggle_knob: opt_color(map, "toggle_knob")?,
        agent_stack_bg: opt_color(map, "agent_stack_bg")?,
        agent_stack_ring: opt_color(map, "agent_stack_ring")?,
        warning_surface: opt_color(map, "warning_surface")?,
        error_surface: opt_color(map, "error_surface")?,
        text: opt_color(map, "text")?,
        text_secondary: opt_color(map, "text_secondary")?,
        text_muted: opt_color(map, "text_muted")?,
        text_faint: opt_color(map, "text_faint")?,
        line_number: opt_color(map, "line_number")?,
        code_text: opt_color(map, "code_text")?,
        removed_text: opt_color(map, "removed_text")?,
        removed_code: opt_color(map, "removed_code")?,
        added_ink: opt_color(map, "added_ink")?,
        step_done: opt_color(map, "step_done")?,
        error_text: opt_color(map, "error_text")?,
        struck_text: opt_color(map, "struck_text")?,
        flag_ink: opt_color(map, "flag_ink")?,
        accent: opt_color(map, "accent")?,
        accent_tint: opt_color(map, "accent_tint")?,
        accent_border: opt_color(map, "accent_border")?,
        on_accent: opt_color(map, "on_accent")?,
        link: opt_color(map, "link")?,
        primary: opt_color(map, "primary")?,
        on_primary: opt_color(map, "on_primary")?,
        danger: opt_color(map, "danger")?,
        on_danger: opt_color(map, "on_danger")?,
        warning: opt_color(map, "warning")?,
        on_warning: opt_color(map, "on_warning")?,
        status_done: opt_color(map, "status_done")?,
        on_success: opt_color(map, "on_success")?,
        red: opt_color(map, "red")?,
        yellow: opt_color(map, "yellow")?,
        green: opt_color(map, "green")?,
        blue: opt_color(map, "blue")?,
        pink: opt_color(map, "pink")?,
        teal: opt_color(map, "teal")?,
        indigo: opt_color(map, "indigo")?,
        purple: opt_color(map, "purple")?,
        orange: opt_color(map, "orange")?,
        agent_roles: None,
        git_added: opt_color(map, "git_added")?,
        git_modified: opt_color(map, "git_modified")?,
        git_deleted: opt_color(map, "git_deleted")?,
        git_conflict: opt_color(map, "git_conflict")?,
        mark_bg: opt_color(map, "mark_bg")?,
        brand_tile_bg: opt_color(map, "brand_tile_bg")?,
        brand_mark_dark: map.get("brand_mark_dark").map(|v| parse_color_array::<3>(v, "brand_mark_dark")).transpose()?,
        brand_mark_light: map.get("brand_mark_light").map(|v| parse_color_array::<3>(v, "brand_mark_light")).transpose()?,
        flock_tile: opt_color(map, "flock_tile")?,
        flock_mark: opt_color(map, "flock_mark")?,
        avatars: map.get("avatars").map(|v| parse_color_array::<8>(v, "avatars")).transpose()?,
        filetype: None,
        syntax: None,
        syntax_theme: None,
        flame: None,
        flow: None,
        terminal_ansi: map.get("terminal_ansi").map(|v| parse_color_array::<16>(v, "terminal_ansi")).transpose()?,
        terminal_selection: opt_color(map, "terminal_selection")?,
    };

    if let Some(v) = map.get("agent_roles") {
        let Some(m) = v.as_object() else { bail!("\"colors.agent_roles\" must be an object") };
        o.agent_roles = Some(parse_agent_roles_override(m)?);
    }
    if let Some(v) = map.get("filetype") {
        let Some(m) = v.as_object() else { bail!("\"colors.filetype\" must be an object") };
        o.filetype = Some(parse_filetype_override(m)?);
    }
    if let Some(v) = map.get("syntax") {
        let Some(m) = v.as_object() else { bail!("\"colors.syntax\" must be an object") };
        let (core, rich) = parse_syntax_section(m)?;
        o.syntax = Some(core);
        o.syntax_theme = Some(rich);
    }
    if let Some(v) = map.get("flame") {
        let Some(m) = v.as_object() else { bail!("\"colors.flame\" must be an object") };
        o.flame = Some(parse_flame_override(m)?);
    }
    if let Some(v) = map.get("flow") {
        let Some(m) = v.as_object() else { bail!("\"colors.flow\" must be an object") };
        o.flow = Some(parse_flow_override(m)?);
    }

    Ok(o)
}

fn parse_agent_roles_override(map: &Map<String, Value>) -> Result<AgentRoleColorsOverride> {
    Ok(AgentRoleColorsOverride {
        worker: opt_color(map, "worker")?,
        reviewer: opt_color(map, "reviewer")?,
        tester: opt_color(map, "tester")?,
        lead: opt_color(map, "lead")?,
        ai: opt_color(map, "ai")?,
    })
}

fn parse_syntax_section(map: &Map<String, Value>) -> Result<(SyntaxPaletteOverride, crate::syntax::SyntaxThemeOverride)> {
    let rich = parse_syntax_theme_override(map)?;
    let core = SyntaxPaletteOverride {
        keyword: rich.entries.get("keyword").and_then(|s| s.color),
        number: rich.entries.get("number").and_then(|s| s.color),
        string: rich.entries.get("string").and_then(|s| s.color),
        comment: rich.entries.get("comment").and_then(|s| s.color),
        type_: rich.entries.get("type").and_then(|s| s.color),
        function: rich.entries.get("function").and_then(|s| s.color),
        constant: rich.entries.get("constant").and_then(|s| s.color),
        punctuation: rich.entries.get("punctuation").and_then(|s| s.color),
        tag: rich.entries.get("tag").and_then(|s| s.color),
        attribute: rich.entries.get("attribute").and_then(|s| s.color),
        title: rich.entries.get("title").and_then(|s| s.color),
    };
    Ok((core, rich))
}

fn parse_filetype_override(map: &Map<String, Value>) -> Result<FileTypePaletteOverride> {
    Ok(FileTypePaletteOverride {
        rust: opt_color(map, "rust")?,
        toml: opt_color(map, "toml")?,
        markdown: opt_color(map, "markdown")?,
        git: opt_color(map, "git")?,
        c: opt_color(map, "c")?,
        cpp: opt_color(map, "cpp")?,
        go: opt_color(map, "go")?,
        cmake: opt_color(map, "cmake")?,
        python: opt_color(map, "python")?,
        typescript: opt_color(map, "typescript")?,
        zig: opt_color(map, "zig")?,
    })
}

fn parse_flame_override(map: &Map<String, Value>) -> Result<FlamePaletteOverride> {
    Ok(FlamePaletteOverride {
        system: opt_color(map, "system")?,
        hot: opt_color(map, "hot")?,
        palette: map.get("palette").map(|v| parse_color_array::<5>(v, "flame.palette")).transpose()?,
        text: opt_color(map, "text")?,
    })
}

fn parse_flow_override(map: &Map<String, Value>) -> Result<FlowPaletteOverride> {
    Ok(FlowPaletteOverride {
        canvas_bg: opt_color(map, "canvas_bg")?,
        chrome_bg: opt_color(map, "chrome_bg")?,
        grid_minor: opt_color(map, "grid_minor")?,
        grid_major: opt_color(map, "grid_major")?,
        node_bg: opt_color(map, "node_bg")?,
        node_bg_selected: opt_color(map, "node_bg_selected")?,
        node_border: opt_color(map, "node_border")?,
        node_shadow: opt_color(map, "node_shadow")?,
        chip_bg: opt_color(map, "chip_bg")?,
        tool_chip_bg: opt_color(map, "tool_chip_bg")?,
        head_agent: opt_color(map, "head_agent")?,
        head_control: opt_color(map, "head_control")?,
        head_tool: opt_color(map, "head_tool")?,
        head_trigger: opt_color(map, "head_trigger")?,
        head_output: opt_color(map, "head_output")?,
        icon_control: opt_color(map, "icon_control")?,
        icon_tool: opt_color(map, "icon_tool")?,
        icon_trigger: opt_color(map, "icon_trigger")?,
        icon_output: opt_color(map, "icon_output")?,
        exec: opt_color(map, "exec")?,
        delegate: opt_color(map, "delegate")?,
        data: opt_color(map, "data")?,
        talk: opt_color(map, "talk")?,
        pin_text: opt_color(map, "pin_text")?,
        pin_files: opt_color(map, "pin_files")?,
        pin_yesno: opt_color(map, "pin_yesno")?,
        pin_list: opt_color(map, "pin_list")?,
        ask: opt_color(map, "ask")?,
        wire_yes: opt_color(map, "wire_yes")?,
        wire_no: opt_color(map, "wire_no")?,
        ai: opt_color(map, "ai")?,
        grey: opt_color(map, "grey")?,
        port_fill: opt_color(map, "port_fill")?,
        selection: opt_color(map, "selection")?,
        marquee_fill: opt_color(map, "marquee_fill")?,
        pill_bg: opt_color(map, "pill_bg")?,
        pill_border: opt_color(map, "pill_border")?,
        legend_bg: opt_color(map, "legend_bg")?,
        legend_border: opt_color(map, "legend_border")?,
        badge_bg: opt_color(map, "badge_bg")?,
        running: opt_color(map, "running")?,
        done: opt_color(map, "done")?,
        failed: opt_color(map, "failed")?,
        queued: opt_color(map, "queued")?,
    })
}

fn opt_f32(map: &Map<String, Value>, key: &str) -> Result<Option<f32>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(n) = v.as_f64().filter(|n| n.is_finite()) else {
                bail!("metrics.{key} must be a finite number");
            };
            Ok(Some(n as f32))
        }
    }
}

fn opt_str(map: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => bail!("metrics.{key} must be a string"),
    }
}

fn opt_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => bail!("metrics.{key} must be a boolean"),
    }
}

fn parse_metrics_override(map: &Map<String, Value>) -> Result<DesignMetricsOverride> {
    Ok(DesignMetricsOverride {
        radius_pane: opt_f32(map, "radius_pane")?,
        radius_control: opt_f32(map, "radius_control")?,
        radius_sheet: opt_f32(map, "radius_sheet")?,
        radius_bar: opt_f32(map, "radius_bar")?,
        radius_popover: opt_f32(map, "radius_popover")?,
        pane_gap: opt_f32(map, "pane_gap")?,
        ui_font: opt_str(map, "ui_font")?,
        mono_font: opt_str(map, "mono_font")?,
        ui_size: opt_f32(map, "ui_size")?,
        mono_size: opt_f32(map, "mono_size")?,
        row_size: opt_f32(map, "row_size")?,
        status_size: opt_f32(map, "status_size")?,
        editor_line_height: opt_f32(map, "editor_line_height")?,
        line_number_size: opt_f32(map, "line_number_size")?,
        chip_size: opt_f32(map, "chip_size")?,
        terminal_line_height: opt_f32(map, "terminal_line_height")?,
        compact: opt_bool(map, "compact")?,
    })
}

fn parse_complete_palette(map: &Map<String, Value>) -> Result<ThemePalette> {
    let ft_map = map.get("filetype").and_then(Value::as_object).ok_or_else(|| anyhow!("missing colors.filetype"))?;
    let syn_map = map.get("syntax").and_then(Value::as_object).ok_or_else(|| anyhow!("missing colors.syntax"))?;
    let flame_map = map.get("flame").and_then(Value::as_object).ok_or_else(|| anyhow!("missing colors.flame"))?;
    let flow_map = map.get("flow").and_then(Value::as_object).ok_or_else(|| anyhow!("missing colors.flow"))?;

    let panel_bg = req_color(map, "panel_bg")?;
    let hover_bg = req_color(map, "hover_bg")?;
    let border = req_color(map, "border")?;
    let text = req_color(map, "text")?;
    let text_muted = req_color(map, "text_muted")?;
    let link = req_color(map, "link")?;
    let accent = req_color(map, "accent")?;
    let danger = req_color(map, "danger")?;
    let warning = req_color(map, "warning")?;
    let status_done = req_color(map, "status_done")?;
    let pink = req_color(map, "pink")?;
    let teal = req_color(map, "teal")?;
    let indigo = req_color(map, "indigo")?;
    let orange = req_color(map, "orange")?;
    let purple = req_color(map, "purple")?;

    let syntax = SyntaxPalette {
        keyword: req_color(syn_map, "keyword")?,
        number: req_color(syn_map, "number")?,
        string: req_color(syn_map, "string")?,
        comment: req_color(syn_map, "comment")?,
        type_: req_color(syn_map, "type")?,
        function: req_color(syn_map, "function")?,
        constant: req_color(syn_map, "constant")?,
        punctuation: req_color(syn_map, "punctuation")?,
        tag: req_color(syn_map, "tag")?,
        attribute: req_color(syn_map, "attribute")?,
        title: req_color(syn_map, "title")?,
    };
    let mut syntax_theme = SyntaxTheme::from_palette_colors(&syntax, panel_bg, text, text_muted, link, accent);
    let rich_syntax = parse_syntax_theme_override(syn_map)?;
    syntax_theme.refine(&rich_syntax);

    let mut palette = ThemePalette {
        window_bg: req_color(map, "window_bg")?,
        chrome_bg: req_color(map, "chrome_bg")?,
        panel_bg,
        raised_bg: req_color(map, "raised_bg")?,
        hover_bg,
        surface_subtle: opt_color(map, "surface_subtle")?.unwrap_or(hover_bg),
        surface_hover: opt_color(map, "surface_hover")?.unwrap_or(hover_bg),
        surface_active: opt_color(map, "surface_active")?.unwrap_or(hover_bg),
        surface_selected: opt_color(map, "surface_selected")?.unwrap_or(hover_bg),
        border,
        border_subtle: opt_color(map, "border_subtle")?.unwrap_or(border),
        border_default: opt_color(map, "border_default")?.unwrap_or(border),
        border_strong: req_color(map, "border_strong")?,
        hairline: req_color(map, "hairline")?,
        input_bg: req_color(map, "input_bg")?,
        tooltip_bg: req_color(map, "tooltip_bg")?,
        tooltip_text: opt_color(map, "tooltip_text")?.unwrap_or(text),
        tooltip_border: opt_color(map, "tooltip_border")?.unwrap_or(border),
        popover_bg: req_color(map, "popover_bg")?,
        sheet_bg: req_color(map, "sheet_bg")?,
        card_bg: req_color(map, "card_bg")?,
        well_bg: req_color(map, "well_bg")?,
        pill_bg: req_color(map, "pill_bg")?,
        shadow: req_color(map, "shadow")?,
        scrim: req_color(map, "scrim")?,
        toggle_knob: opt_color(map, "toggle_knob")?.unwrap_or(text),
        agent_stack_bg: req_color(map, "agent_stack_bg")?,
        agent_stack_ring: req_color(map, "agent_stack_ring")?,
        warning_surface: req_color(map, "warning_surface")?,
        error_surface: req_color(map, "error_surface")?,
        text,
        text_secondary: req_color(map, "text_secondary")?,
        text_muted,
        text_faint: req_color(map, "text_faint")?,
        line_number: req_color(map, "line_number")?,
        code_text: req_color(map, "code_text")?,
        removed_text: req_color(map, "removed_text")?,
        removed_code: req_color(map, "removed_code")?,
        added_ink: req_color(map, "added_ink")?,
        step_done: req_color(map, "step_done")?,
        error_text: req_color(map, "error_text")?,
        struck_text: req_color(map, "struck_text")?,
        flag_ink: req_color(map, "flag_ink")?,
        accent,
        accent_tint: req_color(map, "accent_tint")?,
        accent_border: req_color(map, "accent_border")?,
        on_accent: opt_color(map, "on_accent")?.unwrap_or(text),
        link,
        primary: req_color(map, "primary")?,
        on_primary: req_color(map, "on_primary")?,
        danger,
        on_danger: opt_color(map, "on_danger")?.unwrap_or(text),
        warning,
        on_warning: opt_color(map, "on_warning")?.unwrap_or(text),
        status_done,
        on_success: opt_color(map, "on_success")?.unwrap_or(text),
        red: req_color(map, "red")?,
        yellow: req_color(map, "yellow")?,
        green: req_color(map, "green")?,
        blue: req_color(map, "blue")?,
        pink,
        teal,
        indigo,
        purple,
        orange,
        agent_roles: AgentRoleColors { worker: pink, reviewer: teal, tester: indigo, lead: orange, ai: purple },
        git_added: req_color(map, "git_added")?,
        git_modified: req_color(map, "git_modified")?,
        git_deleted: req_color(map, "git_deleted")?,
        git_conflict: req_color(map, "git_conflict")?,
        mark_bg: req_color(map, "mark_bg")?,
        brand_tile_bg: opt_color(map, "brand_tile_bg")?.unwrap_or(text),
        brand_mark_dark: [Hsla::default(); 3],
        brand_mark_light: [Hsla::default(); 3],
        flock_tile: req_color(map, "flock_tile")?,
        flock_mark: req_color(map, "flock_mark")?,
        avatars: parse_color_array::<8>(map.get("avatars").ok_or_else(|| anyhow!("missing colors.avatars"))?, "avatars")?,
        filetype: FileTypePalette {
            rust: req_color(ft_map, "rust")?,
            toml: req_color(ft_map, "toml")?,
            markdown: req_color(ft_map, "markdown")?,
            git: req_color(ft_map, "git")?,
            c: req_color(ft_map, "c")?,
            cpp: req_color(ft_map, "cpp")?,
            go: req_color(ft_map, "go")?,
            cmake: req_color(ft_map, "cmake")?,
            python: req_color(ft_map, "python")?,
            typescript: req_color(ft_map, "typescript")?,
            zig: req_color(ft_map, "zig")?,
        },
        syntax,
        syntax_theme,
        flame: FlamePalette {
            system: req_color(flame_map, "system")?,
            hot: req_color(flame_map, "hot")?,
            palette: parse_color_array::<5>(
                flame_map.get("palette").ok_or_else(|| anyhow!("missing colors.flame.palette"))?,
                "flame.palette",
            )?,
            text: req_color(flame_map, "text")?,
        },
        flow: FlowPalette {
            canvas_bg: req_color(flow_map, "canvas_bg")?,
            chrome_bg: req_color(flow_map, "chrome_bg")?,
            grid_minor: req_color(flow_map, "grid_minor")?,
            grid_major: req_color(flow_map, "grid_major")?,
            node_bg: req_color(flow_map, "node_bg")?,
            node_bg_selected: req_color(flow_map, "node_bg_selected")?,
            node_border: req_color(flow_map, "node_border")?,
            node_shadow: req_color(flow_map, "node_shadow")?,
            chip_bg: req_color(flow_map, "chip_bg")?,
            tool_chip_bg: req_color(flow_map, "tool_chip_bg")?,
            head_agent: req_color(flow_map, "head_agent")?,
            head_control: req_color(flow_map, "head_control")?,
            head_tool: req_color(flow_map, "head_tool")?,
            head_trigger: req_color(flow_map, "head_trigger")?,
            head_output: req_color(flow_map, "head_output")?,
            icon_control: req_color(flow_map, "icon_control")?,
            icon_tool: req_color(flow_map, "icon_tool")?,
            icon_trigger: req_color(flow_map, "icon_trigger")?,
            icon_output: req_color(flow_map, "icon_output")?,
            exec: req_color(flow_map, "exec")?,
            delegate: req_color(flow_map, "delegate")?,
            data: req_color(flow_map, "data")?,
            talk: req_color(flow_map, "talk")?,
            pin_text: req_color(flow_map, "pin_text")?,
            pin_files: req_color(flow_map, "pin_files")?,
            pin_yesno: req_color(flow_map, "pin_yesno")?,
            pin_list: req_color(flow_map, "pin_list")?,
            ask: req_color(flow_map, "ask")?,
            wire_yes: req_color(flow_map, "wire_yes")?,
            wire_no: req_color(flow_map, "wire_no")?,
            ai: req_color(flow_map, "ai")?,
            grey: req_color(flow_map, "grey")?,
            port_fill: req_color(flow_map, "port_fill")?,
            selection: req_color(flow_map, "selection")?,
            marquee_fill: req_color(flow_map, "marquee_fill")?,
            pill_bg: req_color(flow_map, "pill_bg")?,
            pill_border: req_color(flow_map, "pill_border")?,
            legend_bg: req_color(flow_map, "legend_bg")?,
            legend_border: req_color(flow_map, "legend_border")?,
            badge_bg: req_color(flow_map, "badge_bg")?,
            running: req_color(flow_map, "running")?,
            done: req_color(flow_map, "done")?,
            failed: req_color(flow_map, "failed")?,
            queued: req_color(flow_map, "queued")?,
        },
        terminal_ansi: parse_color_array::<16>(
            map.get("terminal_ansi").ok_or_else(|| anyhow!("missing colors.terminal_ansi"))?,
            "terminal_ansi",
        )?,
        terminal_selection: req_color(map, "terminal_selection")?,
    };
    let explicit = parse_palette_override_map(map)?;
    palette.derive_semantic_tokens(Some(&explicit));
    if let Some(roles) = &explicit.agent_roles {
        palette.agent_roles.refine(roles);
    }
    Ok(palette)
}
