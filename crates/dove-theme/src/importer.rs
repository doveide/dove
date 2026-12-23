//! GPUI-free importer for VS Code (`.json` / `.jsonc` with workbench `colors`
//! and TextMate `tokenColors`) and Zed theme family files.
//!
//! Missing Dove-specific tokens (`flow.*`, `flame.*`, `agent_roles.*`,
//! `surface_*`, `border_*`, `on_*`, tooltip contrast) are derived automatically
//! in OKLab/OKLCH so imported themes remain cohesive across every Dove view.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use dove_types::{FontStyle, FontWeight, HighlightStyle, Hsla, Oklab, Rgba, UnderlineStyle};
use serde_json::{Map, Value, json};

use crate::{
    file::{default_palette_for, parse_theme_str},
    palette::{DesignMetrics, ThemePaletteOverride, ThemeSpec, with_alpha},
    syntax::{SyntaxTheme, highlight_style_to_json, parse_font_style, parse_font_weight},
    types::{Appearance, ThemeKey, ThemeSource},
};

/// Detected external or native theme file format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectedThemeFormat {
    Dove,
    VsCode,
    Zed,
}

/// Detect whether a parsed JSON theme document is a Zed theme family, a VS Code
/// color theme, or a native Dove theme.
pub fn detect_theme_format(root: &Value) -> DetectedThemeFormat {
    let Some(obj) = root.as_object() else {
        return DetectedThemeFormat::Dove;
    };

    // Zed theme family: `{ "themes": [ { "style": { ... } } ] }`.
    if let Some(themes) = obj.get("themes").and_then(Value::as_array)
        && themes.iter().any(|t| t.get("style").and_then(Value::as_object).is_some())
    {
        return DetectedThemeFormat::Zed;
    }

    // VS Code theme: has `tokenColors`, `semanticTokenColors`, `type`, or dotted
    // workbench keys like `editor.background` inside `colors`.
    if obj.contains_key("tokenColors") || obj.contains_key("semanticTokenColors") || obj.get("type").and_then(Value::as_str).is_some() {
        return DetectedThemeFormat::VsCode;
    }
    if let Some(colors) = obj.get("colors").and_then(Value::as_object)
        && colors.keys().any(|k| k.contains('.'))
    {
        return DetectedThemeFormat::VsCode;
    }

    DetectedThemeFormat::Dove
}

/// Parse a VS Code theme JSON/JSONC document into a complete Dove [`ThemeSpec`].
pub fn import_vscode_theme(jsonc: &str, fallback_name: Option<&str>) -> Result<ThemeSpec> {
    let root = dove_config::jsonc::parse_value(jsonc).map_err(|err| anyhow!("invalid VS Code theme JSONC: {err}"))?;
    let Some(obj) = root.as_object() else {
        bail!("VS Code theme root must be a JSON object");
    };

    let colors = obj.get("colors").and_then(Value::as_object);
    let get_color = |keys: &[&str]| -> Option<Hsla> {
        let map = colors?;
        for k in keys {
            if let Some(s) = map.get(*k).and_then(Value::as_str)
                && let Ok(rgba) = Rgba::from_hex(s)
            {
                return Some(rgba.into());
            }
        }
        None
    };

    let appearance = match obj.get("type").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("light" | "hclight") => Appearance::Light,
        Some("dark" | "hc" | "hcblack") => Appearance::Dark,
        _ => {
            if let Some(bg) = get_color(&["editor.background", "sideBar.background"]) {
                if Oklab::from(bg.to_rgba()).l >= 0.52 { Appearance::Light } else { Appearance::Dark }
            } else {
                Appearance::Dark
            }
        }
    };

    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(fallback_name)
        .unwrap_or("Imported VS Code Theme")
        .to_owned();

    let author = obj.get("author").and_then(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());

    let mut palette = default_palette_for(appearance);
    let mut explicit = ThemePaletteOverride::default();

    // Core surfaces
    if let Some(c) = get_color(&["editor.background"]) {
        palette.panel_bg = opaque(c);
        palette.sheet_bg = palette.panel_bg;
        explicit.panel_bg = Some(palette.panel_bg);
    }
    if let Some(c) = get_color(&["sideBar.background", "activityBar.background", "titleBar.activeBackground", "statusBar.background"]) {
        palette.chrome_bg = opaque(c);
        palette.window_bg = palette.chrome_bg;
        palette.agent_stack_ring = palette.chrome_bg;
    } else {
        palette.chrome_bg = palette.panel_bg.to_rgba().shift_lightness_oklab(-0.03).into();
        palette.window_bg = palette.chrome_bg;
        palette.agent_stack_ring = palette.chrome_bg;
    }
    if let Some(c) =
        get_color(&["editorWidget.background", "dropdown.background", "menu.background", "quickInput.background", "panel.background"])
    {
        palette.raised_bg = opaque(c);
        palette.popover_bg = palette.raised_bg;
    } else {
        let delta = if appearance.is_dark() { 0.045 } else { 0.0 };
        palette.raised_bg = palette.panel_bg.to_rgba().shift_lightness_oklab(delta).into();
        palette.popover_bg = palette.raised_bg;
    }
    if let Some(c) = get_color(&["input.background"]) {
        palette.input_bg = opaque(c);
    } else {
        palette.input_bg = palette.chrome_bg;
    }
    if let Some(c) = get_color(&["editorHoverWidget.background", "editorWidget.background"]) {
        palette.tooltip_bg = opaque(c);
    } else {
        palette.tooltip_bg = palette.raised_bg;
    }
    if let Some(c) = get_color(&["editorHoverWidget.border"]) {
        palette.tooltip_border = c;
        explicit.tooltip_border = Some(c);
    }

    // Borders & interactive states
    if let Some(c) = get_color(&["panel.border", "sideBar.border", "editorGroup.border", "contrastBorder"]) {
        palette.hairline = c;
        palette.border = c;
        palette.border_default = c;
        explicit.border = Some(c);
        explicit.border_default = Some(c);
    }
    if let Some(c) = get_color(&["list.hoverBackground", "toolbar.hoverBackground"]) {
        palette.hover_bg = c;
        palette.surface_hover = c;
        explicit.hover_bg = Some(c);
        explicit.surface_hover = Some(c);
    }
    if let Some(c) = get_color(&["list.activeSelectionBackground", "tab.activeBackground"]) {
        palette.surface_selected = c;
        explicit.surface_selected = Some(c);
    }

    // Foreground & text
    if let Some(c) = get_color(&["editor.foreground", "foreground"]) {
        palette.text = opaque(c);
        palette.code_text = palette.text;
        palette.primary = palette.text;
        explicit.text = Some(palette.text);
        explicit.primary = Some(palette.primary);
    }
    if let Some(c) = get_color(&["sideBar.foreground", "foreground"]) {
        palette.text_secondary = opaque(c);
    } else {
        palette.text_secondary = palette.text.to_rgba().mix_oklab(palette.panel_bg.to_rgba(), 0.25).into();
    }
    if let Some(c) = get_color(&["descriptionForeground", "tab.inactiveForeground"]) {
        palette.text_muted = opaque(c);
    } else {
        palette.text_muted = palette.text.to_rgba().mix_oklab(palette.panel_bg.to_rgba(), 0.42).into();
    }
    if let Some(c) = get_color(&["editorLineNumber.foreground"]) {
        palette.line_number = opaque(c);
        palette.text_faint = palette.line_number;
    } else {
        palette.line_number = palette.text.to_rgba().mix_oklab(palette.panel_bg.to_rgba(), 0.56).into();
        palette.text_faint = palette.line_number;
    }

    // Accent & links
    if let Some(c) = get_color(&["focusBorder", "button.background", "textLink.foreground", "activityBarBadge.background"]) {
        let acc = opaque(c);
        palette.accent = acc;
        palette.accent_tint = with_alpha(acc, 0x24);
        palette.accent_border = with_alpha(acc, 0x80);
        palette.link = get_color(&["textLink.foreground"]).map(opaque).unwrap_or(acc);
    }

    // Terminal ANSI 16 palette (also seeds semantic hues cleanly!)
    const VSCODE_ANSI_KEYS: [&str; 16] = [
        "terminal.ansiBlack",
        "terminal.ansiRed",
        "terminal.ansiGreen",
        "terminal.ansiYellow",
        "terminal.ansiBlue",
        "terminal.ansiMagenta",
        "terminal.ansiCyan",
        "terminal.ansiWhite",
        "terminal.ansiBrightBlack",
        "terminal.ansiBrightRed",
        "terminal.ansiBrightGreen",
        "terminal.ansiBrightYellow",
        "terminal.ansiBrightBlue",
        "terminal.ansiBrightMagenta",
        "terminal.ansiBrightCyan",
        "terminal.ansiBrightWhite",
    ];
    for (idx, key) in VSCODE_ANSI_KEYS.iter().enumerate() {
        if let Some(c) = get_color(&[key]) {
            palette.terminal_ansi[idx] = opaque(c);
        }
    }
    if let Some(c) = get_color(&["terminal.selectionBackground", "editor.selectionBackground"]) {
        palette.terminal_selection = c;
    } else {
        palette.terminal_selection = with_alpha(palette.accent, 0x48);
    }

    // Seed semantic hues from ANSI / diagnostics / git decorations
    if let Some(c) = get_color(&["editorError.foreground", "errorForeground", "terminal.ansiRed"]) {
        palette.red = opaque(c);
        palette.danger = palette.red;
    }
    if let Some(c) = get_color(&["editorWarning.foreground", "terminal.ansiYellow"]) {
        palette.yellow = opaque(c);
        palette.warning = palette.yellow;
    }
    if let Some(c) =
        get_color(&["gitDecoration.addedResourceForeground", "gitDecoration.untrackedResourceForeground", "terminal.ansiGreen"])
    {
        palette.green = opaque(c);
        palette.status_done = palette.green;
        palette.git_added = palette.green;
    }
    if let Some(c) = get_color(&["terminal.ansiBlue", "editorInfo.foreground"]) {
        palette.blue = opaque(c);
    }
    if let Some(c) = get_color(&["terminal.ansiMagenta"]) {
        palette.purple = opaque(c);
        palette.pink = palette.purple.to_rgba().with_hue_oklch(12.0_f32.to_radians()).into();
    }
    if let Some(c) = get_color(&["terminal.ansiCyan"]) {
        palette.teal = opaque(c);
    }
    if let Some(c) = get_color(&["gitDecoration.modifiedResourceForeground"]) {
        palette.git_modified = opaque(c);
    } else {
        palette.git_modified = palette.yellow;
    }
    if let Some(c) = get_color(&["gitDecoration.deletedResourceForeground"]) {
        palette.git_deleted = opaque(c);
    } else {
        palette.git_deleted = palette.red;
    }
    if let Some(c) = get_color(&["gitDecoration.conflictingResourceForeground"]) {
        palette.git_conflict = opaque(c);
        palette.orange = palette.git_conflict;
    } else {
        palette.orange = palette.red.to_rgba().mix_oklab(palette.yellow.to_rgba(), 0.5).into();
        palette.git_conflict = palette.orange;
    }

    // Parse TextMate `tokenColors` into full `SyntaxTheme`.
    let mut syntax_theme =
        SyntaxTheme::from_palette_colors(&palette.syntax, palette.panel_bg, palette.text, palette.text_muted, palette.link, palette.accent);

    if let Some(token_colors) = obj.get("tokenColors").and_then(Value::as_array) {
        apply_vscode_token_colors(token_colors, &mut syntax_theme);
    }

    palette.syntax_theme = syntax_theme;
    palette.sync_syntax_palette_from_theme();
    palette.derive_cohesive_dove_tokens_with_explicit(appearance, Some(&explicit));

    Ok(ThemeSpec {
        key: ThemeKey::new(&name, appearance),
        name,
        author,
        description: Some("Imported from VS Code theme".to_owned()),
        source: ThemeSource::BuiltIn,
        palette,
        metrics: DesignMetrics::default(),
    })
}

/// Parse a Zed theme family JSON/JSONC document into one or more Dove [`ThemeSpec`]s.
pub fn import_zed_theme(jsonc: &str) -> Result<Vec<ThemeSpec>> {
    let root = dove_config::jsonc::parse_value(jsonc).map_err(|err| anyhow!("invalid Zed theme JSONC: {err}"))?;
    let Some(obj) = root.as_object() else {
        bail!("Zed theme root must be a JSON object");
    };
    let top_author = obj.get("author").and_then(Value::as_str).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let Some(themes) = obj.get("themes").and_then(Value::as_array) else {
        bail!("Zed theme file must contain a \"themes\" array");
    };
    if themes.is_empty() {
        bail!("Zed theme \"themes\" array is empty");
    }

    let mut out = Vec::with_capacity(themes.len());
    for (idx, item) in themes.iter().enumerate() {
        let Some(t_obj) = item.as_object() else {
            bail!("Zed themes[{idx}] must be an object");
        };
        let name = t_obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Zed themes[{idx}] is missing \"name\""))?
            .to_owned();
        let appearance = match t_obj.get("appearance").and_then(Value::as_str).map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("light") => Appearance::Light,
            Some("dark") | None => Appearance::Dark,
            Some(other) => bail!("Zed themes[{idx}] has invalid appearance {other:?}"),
        };
        let Some(style) = t_obj.get("style").and_then(Value::as_object) else {
            bail!("Zed themes[{idx}] is missing \"style\" object");
        };

        let get_color = |keys: &[&str]| -> Option<Hsla> {
            for k in keys {
                if let Some(s) = style.get(*k).and_then(Value::as_str)
                    && let Ok(rgba) = Rgba::from_hex(s)
                {
                    return Some(rgba.into());
                }
            }
            None
        };

        let mut palette = default_palette_for(appearance);
        let mut explicit = ThemePaletteOverride::default();

        // Surfaces
        if let Some(c) = get_color(&["editor.background", "background"]) {
            palette.panel_bg = opaque(c);
            palette.sheet_bg = palette.panel_bg;
            explicit.panel_bg = Some(palette.panel_bg);
        }
        if let Some(c) = get_color(&["background", "surface.background", "panel.background"]) {
            palette.chrome_bg = opaque(c);
            palette.window_bg = palette.chrome_bg;
            palette.agent_stack_ring = palette.chrome_bg;
        }
        if let Some(c) = get_color(&["elevated_surface.background", "surface.background", "element.background"]) {
            palette.raised_bg = opaque(c);
            palette.popover_bg = palette.raised_bg;
            palette.tooltip_bg = palette.raised_bg;
        }
        if let Some(c) = get_color(&["element.background", "surface.background"]) {
            palette.input_bg = opaque(c);
        }
        if let Some(c) = get_color(&["border", "border.variant"]) {
            palette.border = c;
            palette.border_default = c;
            palette.hairline = c;
            explicit.border = Some(c);
            explicit.border_default = Some(c);
        }
        if let Some(c) = get_color(&["border.variant"]) {
            palette.border_subtle = c;
            explicit.border_subtle = Some(c);
        }
        if let Some(c) = get_color(&["element.hover", "ghost_element.hover"]) {
            palette.hover_bg = c;
            palette.surface_hover = c;
            explicit.hover_bg = Some(c);
            explicit.surface_hover = Some(c);
        }
        if let Some(c) = get_color(&["element.active", "ghost_element.active"]) {
            palette.surface_active = c;
            explicit.surface_active = Some(c);
        }
        if let Some(c) = get_color(&["element.selected", "ghost_element.selected"]) {
            palette.surface_selected = c;
            explicit.surface_selected = Some(c);
        }

        // Foreground & text
        if let Some(c) = get_color(&["editor.foreground", "text"]) {
            palette.text = opaque(c);
            palette.code_text = palette.text;
            palette.primary = palette.text;
            explicit.text = Some(palette.text);
            explicit.primary = Some(palette.primary);
        }
        if let Some(c) = get_color(&["text.muted"]) {
            palette.text_muted = opaque(c);
            palette.text_secondary = palette.text.to_rgba().mix_oklab(palette.text_muted.to_rgba(), 0.45).into();
        }
        if let Some(c) = get_color(&["editor.line_number", "text.placeholder", "text.disabled"]) {
            palette.line_number = opaque(c);
            palette.text_faint = palette.line_number;
        }

        // Accent & semantic status
        if let Some(c) = get_color(&["text.accent", "border.focused", "link_text.hover", "info"]) {
            let acc = opaque(c);
            palette.accent = acc;
            palette.accent_tint = with_alpha(acc, 0x24);
            palette.accent_border = with_alpha(acc, 0x80);
            palette.link = acc;
        }
        if let Some(c) = get_color(&["error", "deleted", "terminal.ansi.red"]) {
            palette.red = opaque(c);
            palette.danger = palette.red;
        }
        if let Some(c) = get_color(&["warning", "modified", "terminal.ansi.yellow"]) {
            palette.yellow = opaque(c);
            palette.warning = palette.yellow;
        }
        if let Some(c) = get_color(&["success", "created", "terminal.ansi.green"]) {
            palette.green = opaque(c);
            palette.status_done = palette.green;
        }
        if let Some(c) = get_color(&["info", "terminal.ansi.blue"]) {
            palette.blue = opaque(c);
        }
        if let Some(c) = get_color(&["terminal.ansi.magenta"]) {
            palette.purple = opaque(c);
            palette.pink = palette.purple.to_rgba().with_hue_oklch(12.0_f32.to_radians()).into();
        }
        if let Some(c) = get_color(&["terminal.ansi.cyan"]) {
            palette.teal = opaque(c);
        }
        if let Some(c) = get_color(&["created", "success"]) {
            palette.git_added = opaque(c);
        }
        if let Some(c) = get_color(&["modified", "warning"]) {
            palette.git_modified = opaque(c);
        }
        if let Some(c) = get_color(&["deleted", "error"]) {
            palette.git_deleted = opaque(c);
        }
        if let Some(c) = get_color(&["conflict"]) {
            palette.git_conflict = opaque(c);
            palette.orange = palette.git_conflict;
        }

        // Terminal ANSI 16 palette
        const ZED_ANSI_KEYS: [&str; 16] = [
            "terminal.ansi.black",
            "terminal.ansi.red",
            "terminal.ansi.green",
            "terminal.ansi.yellow",
            "terminal.ansi.blue",
            "terminal.ansi.magenta",
            "terminal.ansi.cyan",
            "terminal.ansi.white",
            "terminal.ansi.bright_black",
            "terminal.ansi.bright_red",
            "terminal.ansi.bright_green",
            "terminal.ansi.bright_yellow",
            "terminal.ansi.bright_blue",
            "terminal.ansi.bright_magenta",
            "terminal.ansi.bright_cyan",
            "terminal.ansi.bright_white",
        ];
        for (i, key) in ZED_ANSI_KEYS.iter().enumerate() {
            if let Some(c) = get_color(&[key]) {
                palette.terminal_ansi[i] = opaque(c);
            }
        }
        palette.terminal_selection = with_alpha(palette.accent, 0x48);

        // Zed syntax scopes map almost 1:1 to Dove `SyntaxTheme` captures.
        let mut syntax_theme = SyntaxTheme::from_palette_colors(
            &palette.syntax,
            palette.panel_bg,
            palette.text,
            palette.text_muted,
            palette.link,
            palette.accent,
        );

        if let Some(syn_obj) = style.get("syntax").and_then(Value::as_object) {
            for (scope, val) in syn_obj {
                let Some(entry) = val.as_object() else { continue };
                let color = entry.get("color").and_then(Value::as_str).and_then(|s| Rgba::from_hex(s).ok()).map(Hsla::from);
                let background_color =
                    entry.get("background_color").and_then(Value::as_str).and_then(|s| Rgba::from_hex(s).ok()).map(Hsla::from);
                let font_style = entry.get("font_style").and_then(|v| parse_font_style(v, scope).ok());
                let font_weight = entry.get("font_weight").and_then(|v| parse_font_weight(v, scope).ok());
                let hs = HighlightStyle { color, background_color, font_weight, font_style, ..Default::default() };
                if hs != HighlightStyle::default() {
                    syntax_theme.insert(scope.clone(), hs);
                }
            }
        }

        palette.syntax_theme = syntax_theme;
        palette.sync_syntax_palette_from_theme();
        palette.derive_cohesive_dove_tokens_with_explicit(appearance, Some(&explicit));

        out.push(ThemeSpec {
            key: ThemeKey::new(&name, appearance),
            name,
            author: top_author.clone(),
            description: Some("Imported from Zed theme".to_owned()),
            source: ThemeSource::BuiltIn,
            palette,
            metrics: DesignMetrics::default(),
        });
    }

    Ok(out)
}

/// Auto-detect VS Code vs Zed vs native Dove theme JSONC and convert into
/// [`ThemeSpec`]s.
pub fn import_theme_str(jsonc: &str, fallback_name: Option<&str>) -> Result<Vec<ThemeSpec>> {
    let root = dove_config::jsonc::parse_value(jsonc).map_err(|err| anyhow!("invalid theme JSONC: {err}"))?;
    match detect_theme_format(&root) {
        DetectedThemeFormat::Zed => import_zed_theme(jsonc),
        DetectedThemeFormat::VsCode => Ok(vec![import_vscode_theme(jsonc, fallback_name)?]),
        DetectedThemeFormat::Dove => parse_theme_str(jsonc, ThemeSource::BuiltIn),
    }
}

/// Serialize a resolved [`ThemeSpec`] into a standalone, pretty-printable Dove
/// theme JSON value that loads cleanly through [`parse_theme_str`].
pub fn theme_spec_to_json(spec: &ThemeSpec) -> Value {
    let p = &spec.palette;
    let hx = |c: Hsla| Value::String(c.to_rgba().to_hex());

    let mut syntax_obj = Map::new();
    for (scope, style) in p.syntax_theme.iter() {
        syntax_obj.insert(scope.to_owned(), highlight_style_to_json(style));
    }

    let mut colors = Map::new();
    let pairs: &[(&str, Hsla)] = &[
        ("window_bg", p.window_bg),
        ("chrome_bg", p.chrome_bg),
        ("panel_bg", p.panel_bg),
        ("raised_bg", p.raised_bg),
        ("hover_bg", p.hover_bg),
        ("surface_subtle", p.surface_subtle),
        ("surface_hover", p.surface_hover),
        ("surface_active", p.surface_active),
        ("surface_selected", p.surface_selected),
        ("border", p.border),
        ("border_subtle", p.border_subtle),
        ("border_default", p.border_default),
        ("border_strong", p.border_strong),
        ("hairline", p.hairline),
        ("input_bg", p.input_bg),
        ("tooltip_bg", p.tooltip_bg),
        ("tooltip_text", p.tooltip_text),
        ("tooltip_border", p.tooltip_border),
        ("popover_bg", p.popover_bg),
        ("sheet_bg", p.sheet_bg),
        ("card_bg", p.card_bg),
        ("well_bg", p.well_bg),
        ("pill_bg", p.pill_bg),
        ("shadow", p.shadow),
        ("scrim", p.scrim),
        ("toggle_knob", p.toggle_knob),
        ("agent_stack_bg", p.agent_stack_bg),
        ("agent_stack_ring", p.agent_stack_ring),
        ("warning_surface", p.warning_surface),
        ("error_surface", p.error_surface),
        ("text", p.text),
        ("text_secondary", p.text_secondary),
        ("text_muted", p.text_muted),
        ("text_faint", p.text_faint),
        ("line_number", p.line_number),
        ("code_text", p.code_text),
        ("removed_text", p.removed_text),
        ("removed_code", p.removed_code),
        ("added_ink", p.added_ink),
        ("step_done", p.step_done),
        ("error_text", p.error_text),
        ("struck_text", p.struck_text),
        ("flag_ink", p.flag_ink),
        ("accent", p.accent),
        ("accent_tint", p.accent_tint),
        ("accent_border", p.accent_border),
        ("on_accent", p.on_accent),
        ("link", p.link),
        ("primary", p.primary),
        ("on_primary", p.on_primary),
        ("danger", p.danger),
        ("on_danger", p.on_danger),
        ("warning", p.warning),
        ("on_warning", p.on_warning),
        ("status_done", p.status_done),
        ("on_success", p.on_success),
        ("red", p.red),
        ("yellow", p.yellow),
        ("green", p.green),
        ("blue", p.blue),
        ("pink", p.pink),
        ("teal", p.teal),
        ("indigo", p.indigo),
        ("purple", p.purple),
        ("orange", p.orange),
        ("git_added", p.git_added),
        ("git_modified", p.git_modified),
        ("git_deleted", p.git_deleted),
        ("git_conflict", p.git_conflict),
        ("mark_bg", p.mark_bg),
        ("brand_tile_bg", p.brand_tile_bg),
        ("flock_tile", p.flock_tile),
        ("flock_mark", p.flock_mark),
        ("terminal_selection", p.terminal_selection),
    ];
    for (k, v) in pairs {
        colors.insert((*k).to_owned(), hx(*v));
    }

    colors.insert(
        "agent_roles".to_owned(),
        json!({
            "worker": hx(p.agent_roles.worker),
            "reviewer": hx(p.agent_roles.reviewer),
            "tester": hx(p.agent_roles.tester),
            "lead": hx(p.agent_roles.lead),
            "ai": hx(p.agent_roles.ai),
        }),
    );
    colors.insert("avatars".to_owned(), Value::Array(p.avatars.iter().map(|c| hx(*c)).collect()));
    colors.insert("terminal_ansi".to_owned(), Value::Array(p.terminal_ansi.iter().map(|c| hx(*c)).collect()));
    colors.insert("syntax".to_owned(), Value::Object(syntax_obj));
    colors.insert(
        "flame".to_owned(),
        json!({
            "system": hx(p.flame.system),
            "hot": hx(p.flame.hot),
            "palette": p.flame.palette.iter().map(|c| hx(*c)).collect::<Vec<_>>(),
            "text": hx(p.flame.text),
        }),
    );
    let mut flow_obj = Map::new();
    for (k, v) in [
        ("canvas_bg", p.flow.canvas_bg),
        ("chrome_bg", p.flow.chrome_bg),
        ("grid_minor", p.flow.grid_minor),
        ("grid_major", p.flow.grid_major),
        ("node_bg", p.flow.node_bg),
        ("node_bg_selected", p.flow.node_bg_selected),
        ("node_border", p.flow.node_border),
        ("node_shadow", p.flow.node_shadow),
        ("chip_bg", p.flow.chip_bg),
        ("tool_chip_bg", p.flow.tool_chip_bg),
        ("head_agent", p.flow.head_agent),
        ("head_control", p.flow.head_control),
        ("head_tool", p.flow.head_tool),
        ("head_trigger", p.flow.head_trigger),
        ("head_output", p.flow.head_output),
        ("icon_control", p.flow.icon_control),
        ("icon_tool", p.flow.icon_tool),
        ("icon_trigger", p.flow.icon_trigger),
        ("icon_output", p.flow.icon_output),
        ("exec", p.flow.exec),
        ("delegate", p.flow.delegate),
        ("data", p.flow.data),
        ("talk", p.flow.talk),
        ("pin_text", p.flow.pin_text),
        ("pin_files", p.flow.pin_files),
        ("pin_yesno", p.flow.pin_yesno),
        ("pin_list", p.flow.pin_list),
        ("ask", p.flow.ask),
        ("wire_yes", p.flow.wire_yes),
        ("wire_no", p.flow.wire_no),
        ("ai", p.flow.ai),
        ("grey", p.flow.grey),
        ("port_fill", p.flow.port_fill),
        ("selection", p.flow.selection),
        ("marquee_fill", p.flow.marquee_fill),
        ("pill_bg", p.flow.pill_bg),
        ("pill_border", p.flow.pill_border),
        ("legend_bg", p.flow.legend_bg),
        ("legend_border", p.flow.legend_border),
        ("badge_bg", p.flow.badge_bg),
        ("running", p.flow.running),
        ("done", p.flow.done),
        ("failed", p.flow.failed),
        ("queued", p.flow.queued),
    ] {
        flow_obj.insert(k.to_owned(), hx(v));
    }
    colors.insert("flow".to_owned(), Value::Object(flow_obj));

    let mut root = Map::new();
    root.insert("name".to_owned(), Value::String(spec.name.clone()));
    root.insert("id".to_owned(), Value::String(spec.key.id.clone()));
    if let Some(ref author) = spec.author {
        root.insert("author".to_owned(), Value::String(author.clone()));
    }
    if let Some(ref desc) = spec.description {
        root.insert("description".to_owned(), Value::String(desc.clone()));
    }
    root.insert("appearance".to_owned(), Value::String(spec.key.appearance.as_str().to_owned()));
    root.insert("colors".to_owned(), Value::Object(colors));
    Value::Object(root)
}

/// Auto-detect and import a VS Code, Zed, or native Dove theme file into
/// `themes_dir` (`<themes_dir>/<slug>.json`), returning the written file paths.
pub fn import_theme_file_to_dir(src_path: &Path, themes_dir: &Path) -> Result<Vec<PathBuf>> {
    let text = std::fs::read_to_string(src_path).with_context(|| format!("reading theme file {}", src_path.display()))?;
    let stem = src_path.file_stem().and_then(|s| s.to_str());
    let specs = import_theme_str(&text, stem).with_context(|| format!("importing theme {}", src_path.display()))?;

    std::fs::create_dir_all(themes_dir).with_context(|| format!("creating themes directory {}", themes_dir.display()))?;

    let mut written = Vec::with_capacity(specs.len());
    for spec in specs {
        let out_path = themes_dir.join(format!("{}.json", spec.key.id));
        let json_val = theme_spec_to_json(&spec);
        let formatted = serde_json::to_string_pretty(&json_val).context("serializing imported theme JSON")?;
        std::fs::write(&out_path, formatted).with_context(|| format!("writing imported theme {}", out_path.display()))?;
        written.push(out_path);
    }
    Ok(written)
}

fn opaque(c: Hsla) -> Hsla {
    Hsla { a: 1.0, ..c }
}

fn apply_vscode_token_colors(rules: &[Value], syntax: &mut SyntaxTheme) {
    for rule in rules {
        let Some(obj) = rule.as_object() else { continue };
        let Some(settings) = obj.get("settings").and_then(Value::as_object) else { continue };

        let color = settings.get("foreground").and_then(Value::as_str).and_then(|s| Rgba::from_hex(s).ok()).map(Hsla::from);
        let background_color = settings.get("background").and_then(Value::as_str).and_then(|s| Rgba::from_hex(s).ok()).map(Hsla::from);
        let mut font_style = None;
        let mut font_weight = None;
        let mut underline = None;
        let mut strikethrough = false;

        if let Some(fs) = settings.get("fontStyle").and_then(Value::as_str) {
            for token in fs.split_whitespace() {
                match token.to_ascii_lowercase().as_str() {
                    "italic" => font_style = Some(FontStyle::Italic),
                    "oblique" => font_style = Some(FontStyle::Oblique),
                    "bold" => font_weight = Some(FontWeight::BOLD),
                    "underline" => underline = Some(UnderlineStyle { color, wavy: false }),
                    "strikethrough" => strikethrough = true,
                    _ => {}
                }
            }
        }

        let style = HighlightStyle { color, background_color, font_weight, font_style, underline, strikethrough, fade_out: None };
        if style == HighlightStyle::default() {
            continue;
        }

        let mut raw_scopes: Vec<&str> = Vec::new();
        match obj.get("scope") {
            Some(Value::String(s)) => {
                for part in s.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        raw_scopes.push(trimmed);
                    }
                }
            }
            Some(Value::Array(arr)) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        for part in s.split(',') {
                            let trimmed = part.trim();
                            if !trimmed.is_empty() {
                                raw_scopes.push(trimmed);
                            }
                        }
                    }
                }
            }
            _ => continue,
        }

        for tm_scope in raw_scopes {
            for dove_scope in map_textmate_scope(tm_scope) {
                let merged = syntax.style(dove_scope).map_or(style, |existing| existing.merge(style));
                syntax.insert(*dove_scope, merged);
            }
        }
    }
}

/// Map a TextMate scope string (from VS Code `tokenColors`) to Dove tree-sitter
/// syntax capture names.
fn map_textmate_scope(scope: &str) -> &'static [&'static str] {
    let s = scope.trim();
    // Handle exact / more-specific prefixes before general prefixes.
    if s.starts_with("comment.block.documentation") || s.starts_with("comment.line.documentation") {
        return &["comment.doc"];
    }
    if s.starts_with("comment") {
        return &["comment"];
    }
    if s.starts_with("constant.character.escape") {
        return &["string.escape"];
    }
    if s.starts_with("string.regexp") {
        return &["string.regex"];
    }
    if s.starts_with("string") {
        return &["string", "text.literal"];
    }
    if s.starts_with("constant.numeric") {
        return &["number"];
    }
    if s.starts_with("constant.language.boolean") {
        return &["boolean"];
    }
    if s.starts_with("constant.language") || s.starts_with("support.constant") {
        return &["constant.builtin", "boolean"];
    }
    if s.starts_with("constant") {
        return &["constant"];
    }
    if s.starts_with("keyword.operator") {
        return &["keyword.operator", "operator"];
    }
    if s.starts_with("keyword.control.return") || s.starts_with("keyword.control.flow") {
        return &["keyword.return", "keyword.control"];
    }
    if s.starts_with("keyword.control.directive") || s.starts_with("meta.preprocessor") {
        return &["preproc"];
    }
    if s.starts_with("keyword.control") {
        return &["keyword.control", "keyword"];
    }
    if s.starts_with("keyword") || s.starts_with("storage") {
        return &["keyword"];
    }
    if s.starts_with("entity.name.method") {
        return &["function.method"];
    }
    if s.starts_with("meta.function-call") {
        return &["function.method.call"];
    }
    if s.starts_with("support.function") {
        return &["function.builtin", "function"];
    }
    if s.starts_with("entity.name.function") {
        return &["function"];
    }
    if s.starts_with("entity.name.type.enum") {
        return &["enum"];
    }
    if s.starts_with("support.type") || s.starts_with("support.class") {
        return &["type.builtin", "type"];
    }
    if s.starts_with("entity.name.type")
        || s.starts_with("entity.name.class")
        || s.starts_with("entity.name.struct")
        || s.starts_with("entity.other.inherited-class")
    {
        return &["type", "constructor"];
    }
    if s.starts_with("variable.parameter") {
        return &["variable.parameter"];
    }
    if s.starts_with("variable.language") || s.starts_with("support.variable") {
        return &["variable.builtin", "variable.special"];
    }
    if s.starts_with("variable.other.property")
        || s.starts_with("variable.other.member")
        || s.starts_with("variable.other.object.property")
        || s.starts_with("meta.object-literal.key")
    {
        return &["property"];
    }
    if s.starts_with("variable") {
        return &["variable"];
    }
    if s.starts_with("entity.name.tag") || s.starts_with("support.class.component") {
        return &["tag"];
    }
    if s.starts_with("entity.other.attribute-name") {
        return &["attribute"];
    }
    if s.starts_with("punctuation.section") || s.starts_with("meta.brace") {
        return &["punctuation.bracket"];
    }
    if s.starts_with("punctuation.separator") || s.starts_with("punctuation.terminator") {
        return &["punctuation.delimiter"];
    }
    if s.starts_with("punctuation.definition.template-expression") {
        return &["punctuation.special"];
    }
    if s.starts_with("punctuation") {
        return &["punctuation"];
    }
    if s.starts_with("markup.heading") || s.starts_with("entity.name.section") {
        return &["title"];
    }
    if s.starts_with("markup.italic") {
        return &["emphasis"];
    }
    if s.starts_with("markup.bold") {
        return &["emphasis.strong"];
    }
    if s.starts_with("markup.underline.link") {
        return &["link_uri"];
    }
    if s.starts_with("markup.inline.raw") || s.starts_with("markup.fenced_code") {
        return &["text.code.span", "text.literal"];
    }
    if s.starts_with("entity.name.label") {
        return &["label"];
    }
    &[]
}
