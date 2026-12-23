//! Data-driven, 100% GPUI-free theme engine for Dove.
//!
//! - [`types`]: [`Appearance`], [`ThemeKey`], [`ThemeMode`], [`ThemeSelection`]
//!   (dual dark/light auto-slots + legacy string compatibility), and canonical
//!   ID / legacy alias normalization.
//! - [`palette`]: [`ThemePalette`], [`SyntaxPalette`], [`FlowPalette`],
//!   [`FlamePalette`], [`FileTypePalette`], [`DesignMetrics`],
//!   [`AppearancePrefs`], [`Accent`], and derived [`ThemePreviewData`].
//! - [`refine`]: [`Refineable`] trait and partial override layers so a minimal
//!   custom theme file or `appearance.theme_overrides` refines cleanly over
//!   built-in semantic defaults with zero missing tokens.
//! - [`vars`]: recursive `"$name"` and `"var(name)"` palette alias resolution
//!   with cycle detection.
//! - [`file`]: built-in embedded themes (`dark`, `light`, `gruvbox-dark`,
//!   `ayu-light`, `nord`, `catppuccin-mocha`), lenient JSONC theme parsing, and
//!   [`ThemeOverrides`].
//! - [`registry`]: [`ThemeRegistry`] and [`ThemeManager`] with non-destructive
//!   live preview (`set_preview`, `commit_preview`, `cancel_preview`).
//! - [`watch`]: debounced, symlink-safe [`ThemeWatcher`] that keeps the active
//!   theme intact on mid-edit JSON errors and recovers cleanly once fixed.
//! - [`syntax`]: full [`SyntaxTheme`] with O(1) style IDs and longest dot-prefix fallback.
//! - [`importer`]: GPUI-free VS Code & Zed theme importers with OKLab derivation.
//! - [`schema`]: Draft 2019-09 JSON Schema generation ([`theme_schema`]).

pub mod file;
pub mod importer;
pub mod palette;
pub mod refine;
pub mod registry;
pub mod schema;
pub mod syntax;
pub mod types;
pub mod vars;
pub mod watch;

pub use file::{
    ThemeDiagnostic, ThemeOverrides, default_dark_palette, default_light_palette, default_palette_for, parse_theme_file, parse_theme_str,
};
pub use importer::{
    DetectedThemeFormat, detect_theme_format, import_theme_file_to_dir, import_theme_str, import_vscode_theme, import_zed_theme,
    theme_spec_to_json,
};
pub use palette::{
    Accent, AgentRoleColors, AgentRoleColorsOverride, AppearancePrefs, DesignMetrics, DesignMetricsOverride, FileTypePalette,
    FileTypePaletteOverride, FlamePalette, FlamePaletteOverride, FlowPalette, FlowPaletteOverride, MONO_FONT, SyntaxPalette,
    SyntaxPaletteOverride, ThemePalette, ThemePaletteOverride, ThemePreviewData, ThemeSpec, ThemeSpecOverride, UI_FONT,
    derive_surface_tint, derive_vivid, ensure_contrast, hsla_hex, hsla_hexa, on_color, scale_alpha, with_alpha,
};
pub use refine::Refineable;
pub use registry::{ThemeManager, ThemeRegistry, is_theme_filename, user_themes_dir};
pub use schema::theme_schema;
pub use syntax::{SyntaxStyleOverride, SyntaxTheme, SyntaxThemeOverride};
pub use types::{Appearance, ThemeKey, ThemeMode, ThemeSelection, ThemeSource, normalize_theme_id};
pub use watch::{ThemeReloadEvent, ThemeWatcher};

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex, mpsc},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use serde_json::json;

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("dove-theme-{label}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex_u32(c: dove_types::Hsla) -> u32 {
        c.to_rgba().to_u32()
    }

    #[test]
    fn builtins_and_presets_load_completely_and_match_exact_dove_defaults() {
        let reg = ThemeRegistry::with_builtins();
        let listed: Vec<&str> = reg.list().iter().map(|s| s.key.id.as_str()).collect();
        assert_eq!(listed, vec!["dark", "light", "gruvbox-dark", "ayu-light", "nord", "catppuccin-mocha"]);

        // Legacy alias normalization.
        assert_eq!(reg.get("Dusk").unwrap().key.id, "dark");
        assert_eq!(reg.get("Dove Dark").unwrap().key.id, "dark");
        assert_eq!(reg.get("Ivory").unwrap().key.id, "light");
        assert_eq!(reg.get("Dove Light").unwrap().key.id, "light");
        assert_eq!(reg.get("Gruvbox Dark").unwrap().key.id, "gruvbox-dark");
        assert_eq!(reg.get("Ayu Light").unwrap().key.id, "ayu-light");

        // Exact Dove Dark & Light palette verification.
        let dark = reg.get("dark").unwrap();
        assert_eq!(dark.key.appearance, Appearance::Dark);
        assert_eq!(hex_u32(dark.palette.chrome_bg), 0x1c1c1eff);
        assert_eq!(hex_u32(dark.palette.panel_bg), 0x232326ff);
        assert_eq!(hex_u32(dark.palette.raised_bg), 0x2c2c2eff);
        assert_eq!(hex_u32(dark.palette.text), 0xececf1ff);
        assert_eq!(hex_u32(dark.palette.accent), 0x409cffff);
        assert_eq!(hex_u32(dark.palette.syntax.keyword), 0xa3b5ffff);
        assert_eq!(hex_u32(dark.palette.syntax.function), 0xf0cf8eff);

        let light = reg.get("light").unwrap();
        assert_eq!(light.key.appearance, Appearance::Light);
        assert_eq!(hex_u32(light.palette.chrome_bg), 0xf3f3f5ff);
        assert_eq!(hex_u32(light.palette.panel_bg), 0xffffffff);
        assert_eq!(hex_u32(light.palette.text), 0x1d1d1fff);
        assert_eq!(hex_u32(light.palette.accent), 0x0a6cdbff);
        assert_eq!(hex_u32(light.palette.syntax.keyword), 0x3f51d6ff);
        assert_eq!(hex_u32(light.palette.syntax.function), 0x9a6700ff);
    }

    #[test]
    fn vars_alias_resolution_and_cycle_detection() {
        let src = r##"{
            // JSONC comments and trailing commas are supported
            "name": "Var Test",
            "appearance": "dark",
            "vars": {
                "base": "#101218",
                "surface": "$base",
                "hi": "var(accent_blue)",
                "accent_blue": "#38bdf8",
            },
            "colors": {
                "chrome_bg": "$surface",
                "panel_bg": "var(base)",
                "accent": "$hi",
            },
        }"##;
        let specs = parse_theme_str(src, ThemeSource::BuiltIn).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].key.id, "var-test");
        assert_eq!(hex_u32(specs[0].palette.chrome_bg), 0x101218ff);
        assert_eq!(hex_u32(specs[0].palette.panel_bg), 0x101218ff);
        assert_eq!(hex_u32(specs[0].palette.accent), 0x38bdf8ff);

        // Cycle detection.
        let cyclic = r##"{
            "name": "Cyclic",
            "vars": { "a": "$b", "b": "var(c)", "c": "$a" },
            "colors": { "panel_bg": "$a" }
        }"##;
        let err = parse_theme_str(cyclic, ThemeSource::BuiltIn).unwrap_err();
        assert!(format!("{err:#}").contains("cyclic"), "expected cycle error, got: {err:#}");

        // Unknown variable detection.
        let missing = r##"{
            "name": "Missing Var",
            "vars": { "bg": "#111111" },
            "colors": { "panel_bg": "$does_not_exist" }
        }"##;
        let err = parse_theme_str(missing, ThemeSource::BuiltIn).unwrap_err();
        assert!(format!("{err:#}").contains("unknown theme variable"), "got: {err:#}");
    }

    #[test]
    fn minimal_15_line_custom_theme_and_user_overrides_refine_cleanly() {
        let minimal = r##"{
            "name": "Midnight Mint",
            "appearance": "dark",
            "vars": {
                "bg": "#0f171a",
                "mint": "#2dd4bf"
            },
            "colors": {
                "chrome_bg": "$bg",
                "panel_bg": "#132024",
                "accent": "$mint",
                "syntax": {
                    "keyword": "$mint"
                }
            }
        }"##;
        let specs = parse_theme_str(minimal, ThemeSource::BuiltIn).unwrap();
        let theme = &specs[0];

        // Overridden tokens & cascaded tokens update cleanly.
        assert_eq!(hex_u32(theme.palette.chrome_bg), 0x0f171aff);
        assert_eq!(hex_u32(theme.palette.window_bg), 0x0f171aff);
        assert_eq!(hex_u32(theme.palette.panel_bg), 0x132024ff);
        assert_eq!(hex_u32(theme.palette.flow.canvas_bg), 0x132024ff);
        assert_eq!(hex_u32(theme.palette.accent), 0x2dd4bfff);
        assert_eq!(hex_u32(theme.palette.link), 0x2dd4bfff);
        assert_eq!(hex_u32(theme.palette.syntax.keyword), 0x2dd4bfff);

        // Unspecified tokens inherit complete built-in dark defaults.
        let dark = default_dark_palette();
        assert_eq!(theme.palette.syntax.string, dark.syntax.string);
        assert_eq!(theme.palette.filetype.rust, dark.filetype.rust);
        assert_eq!(theme.palette.avatars, dark.avatars);

        // Apply user `appearance.theme_overrides` (global + per-theme).
        let overrides = ThemeOverrides::from_value(&json!({
            "panel_bg": "#111111",
            "midnight-mint": {
                "accent": "#f472b6",
                "syntax": { "string": "#bef264" }
            }
        }))
        .unwrap();

        let mut reg = ThemeRegistry::with_builtins();
        reg.insert(theme.clone());
        let mut mgr = ThemeManager::new(reg);
        mgr.set_selection(ThemeSelection::dark("midnight-mint"));
        mgr.set_overrides(overrides);

        let active = mgr.active_theme();
        assert_eq!(hex_u32(active.palette.panel_bg), 0x111111ff);
        assert_eq!(hex_u32(active.palette.accent), 0xf472b6ff);
        assert_eq!(hex_u32(active.palette.syntax.string), 0xbef264ff);
        // Unoverridden custom keyword stays mint!
        assert_eq!(hex_u32(active.palette.syntax.keyword), 0x2dd4bfff);
    }

    #[test]
    fn dual_dark_light_auto_slots_and_legacy_strings() {
        let reg = ThemeRegistry::with_builtins();

        // Structured dual-slot object.
        let sel = reg.parse_selection(&json!({
            "mode": "system",
            "dark": "gruvbox-dark",
            "light": "ayu-light"
        }));
        assert_eq!(sel.mode, ThemeMode::System);
        assert_eq!(reg.resolve(&sel, Appearance::Dark).key.id, "gruvbox-dark");
        assert_eq!(reg.resolve(&sel, Appearance::Light).key.id, "ayu-light");
        assert_eq!(sel.to_setting_value(), json!({ "mode": "system", "dark": "gruvbox-dark", "light": "ayu-light" }));

        // Legacy flat strings.
        let legacy_dark = reg.parse_selection(&json!("Dusk"));
        assert_eq!(reg.resolve(&legacy_dark, Appearance::Light).key.id, "dark");
        assert_eq!(legacy_dark.to_setting_value(), json!("dark"));

        let legacy_light = reg.parse_selection(&json!("Ivory"));
        assert_eq!(reg.resolve(&legacy_light, Appearance::Dark).key.id, "light");
        assert_eq!(legacy_light.to_setting_value(), json!("light"));

        let legacy_sys = reg.parse_selection(&json!("system"));
        assert_eq!(reg.resolve(&legacy_sys, Appearance::Dark).key.id, "dark");
        assert_eq!(reg.resolve(&legacy_sys, Appearance::Light).key.id, "light");
        assert_eq!(legacy_sys.to_setting_value(), json!("system"));

        // Flat custom theme name infers appearance slot from registry.
        let flat_ayu = reg.parse_selection(&json!("Ayu Light"));
        assert_eq!(flat_ayu.mode, ThemeMode::Light);
        assert_eq!(reg.resolve(&flat_ayu, Appearance::Dark).key.id, "ayu-light");
    }

    #[test]
    fn user_dir_loads_valid_themes_and_isolates_broken_files() {
        let dir = scratch_dir("user-dir");
        std::fs::write(
            dir.join("ocean.jsonc"),
            r##"// Custom ocean theme
            {
                "name": "Ocean Deep",
                "appearance": "dark",
                "colors": { "panel_bg": "#0b192c", "accent": "#38bdf8", },
            }"##,
        )
        .unwrap();
        std::fs::write(dir.join("broken.json"), "{ not valid json !!!").unwrap();

        let reg = ThemeRegistry::load(&dir);
        assert!(reg.get("ocean-deep").is_some(), "valid user theme loaded");
        assert_eq!(hex_u32(reg.get("ocean-deep").unwrap().palette.panel_bg), 0x0b192cff);
        assert_eq!(reg.diagnostics().len(), 1, "broken file recorded as diagnostic");
        assert!(reg.get("dark").is_some(), "built-in themes intact");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preview_enter_cancel_and_commit_round_trip() {
        let mut mgr = ThemeManager::new(ThemeRegistry::with_builtins());
        mgr.set_selection(ThemeSelection::system("dark", "ayu-light"));
        mgr.set_os_appearance(Appearance::Dark);
        assert_eq!(mgr.active_key().id, "dark");
        assert!(!mgr.is_previewing());

        // Enter live preview without mutating selection.
        mgr.set_preview(Some(ThemeKey::new("nord", Appearance::Dark)));
        assert!(mgr.is_previewing());
        assert_eq!(mgr.active_key().id, "nord");
        assert_eq!(mgr.committed_key().id, "dark");
        assert_eq!(mgr.active_theme().key.id, "nord");

        // Cancel reverts cleanly.
        assert!(mgr.cancel_preview());
        assert!(!mgr.is_previewing());
        assert_eq!(mgr.active_key().id, "dark");

        // Preview and commit updates dark slot while preserving light slot.
        mgr.set_preview(Some(ThemeKey::new("catppuccin-mocha", Appearance::Dark)));
        let committed = mgr.commit_preview().unwrap();
        assert_eq!(committed.id, "catppuccin-mocha");
        assert!(!mgr.is_previewing());
        assert_eq!(mgr.selection().dark, "catppuccin-mocha");
        assert_eq!(mgr.selection().light, "ayu-light");
        assert_eq!(mgr.selection().mode, ThemeMode::Dark);
    }

    #[test]
    fn preview_data_is_derived_automatically_from_palette() {
        let reg = ThemeRegistry::with_builtins();
        for spec in reg.list() {
            let p = spec.palette.preview();
            assert_eq!(p.side, spec.palette.chrome_bg);
            assert_eq!(p.code, spec.palette.panel_bg);
            assert_eq!(p.code_line, spec.palette.text_faint);
            assert_eq!(p.accent, spec.palette.accent);
            assert_eq!(p.keyword, spec.palette.syntax.keyword);
            assert_eq!(p.function, spec.palette.syntax.function);
        }
    }

    #[test]
    fn theme_schema_is_valid_draft_2019_09() {
        let s = theme_schema();
        assert_eq!(s["$schema"], "https://json-schema.org/draft/2019-09/schema");
        assert!(s["$defs"]["theme"]["properties"]["vars"].is_object());
        assert!(s["$defs"]["theme"]["properties"]["colors"]["properties"]["panel_bg"].is_object());
        assert!(s["$defs"]["theme"]["properties"]["syntax"]["properties"]["keyword"].is_object());
    }

    #[test]
    fn hot_reload_watcher_updates_valid_keeps_active_on_error_and_recovers() {
        let dir = scratch_dir("watcher");
        let theme_file = dir.join("custom.jsonc");
        std::fs::write(
            &theme_file,
            r##"{
                "name": "Live Custom",
                "appearance": "dark",
                "colors": { "panel_bg": "#112233" }
            }"##,
        )
        .unwrap();

        let registry = Arc::new(Mutex::new(ThemeRegistry::load(&dir)));
        assert_eq!(hex_u32(registry.lock().unwrap().get("live-custom").unwrap().palette.panel_bg), 0x112233ff);

        let (tx, rx) = mpsc::channel::<ThemeReloadEvent>();
        let watcher = ThemeWatcher::start(dir.clone(), registry.clone(), move |ev| {
            let _ = tx.send(ev);
        })
        .unwrap();

        // Give OS watcher a moment to arm on Windows.
        std::thread::sleep(Duration::from_millis(150));

        // 1. Valid edit hot-reloads cleanly.
        std::fs::write(
            &theme_file,
            r##"{
                "name": "Live Custom",
                "appearance": "dark",
                "colors": { "panel_bg": "#223344" }
            }"##,
        )
        .unwrap();

        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("expected Updated event");
        assert!(matches!(ev, ThemeReloadEvent::Updated { .. }), "got: {ev:?}");
        assert_eq!(hex_u32(registry.lock().unwrap().get("live-custom").unwrap().palette.panel_bg), 0x223344ff);

        // 2. Broken JSON keeps previous valid theme active and emits Error.
        std::fs::write(&theme_file, "{ \"name\": \"Live Custom\", \"colors\": { broken ").unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("expected Error event");
        assert!(matches!(ev, ThemeReloadEvent::Error { .. }), "got: {ev:?}");
        assert_eq!(
            hex_u32(registry.lock().unwrap().get("live-custom").unwrap().palette.panel_bg),
            0x223344ff,
            "previous valid theme must remain active while file is broken"
        );

        // 3. Fixing JSON recovers cleanly and updates palette.
        std::fs::write(
            &theme_file,
            r##"{
                "name": "Live Custom",
                "appearance": "dark",
                "colors": { "panel_bg": "#334455" }
            }"##,
        )
        .unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("expected recovery Updated event");
        assert!(matches!(ev, ThemeReloadEvent::Updated { .. }), "got: {ev:?}");
        assert_eq!(hex_u32(registry.lock().unwrap().get("live-custom").unwrap().palette.panel_bg), 0x334455ff);

        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oklab_vivid_derivation_works_for_any_hue_and_leaves_greys_alone() {
        let light = default_light_palette();
        let dark = default_dark_palette();
        // Deepened light chromatic inks lift in OKLab lightness while preserving hue.
        for ink in [light.green, light.blue, light.red, light.purple, light.pink, light.orange] {
            let lifted = derive_vivid(ink);
            let orig_lch = dove_types::Oklch::from(dove_types::Oklab::from(ink.to_rgba()));
            let lifted_lch = dove_types::Oklch::from(dove_types::Oklab::from(lifted.to_rgba()));
            assert!(lifted_lch.l > orig_lch.l, "expected deepened ink to lift in lightness");
            assert!((lifted_lch.h - orig_lch.h).abs() < 0.08, "hue should remain stable");
        }
        // Already-vivid dark inks and achromatic greys pass through unchanged.
        for c in [dark.blue, dark.green, hsla_hex(0x000000), hsla_hex(0xffffff), hsla_hex(0x808080)] {
            assert_eq!(hex_u32(derive_vivid(c)), hex_u32(c));
        }
        // Arbitrary custom deepened emerald (not in any lookup table!) also lifts cleanly.
        let custom_emerald = hsla_hex(0x0f766e);
        let lifted_custom = derive_vivid(custom_emerald);
        assert!(dove_types::Oklab::from(lifted_custom.to_rgba()).l > dove_types::Oklab::from(custom_emerald.to_rgba()).l);
    }

    #[test]
    fn wcag_contrast_across_builtins_high_contrast_and_tinted_themes() {
        let reg = ThemeRegistry::with_builtins();
        let mut specs: Vec<ThemeSpec> = reg.list().into_iter().cloned().collect();

        // Add synthetic High Contrast Dark, High Contrast Light, tinted dark, and tinted light themes.
        let synthetics = [
            r##"{ "name": "High Contrast Dark", "appearance": "dark", "colors": { "chrome_bg": "#000000", "panel_bg": "#000000", "raised_bg": "#111111", "tooltip_bg": "#000000", "text": "#ffffff", "accent": "#ffd60a" } }"##,
            r##"{ "name": "High Contrast Light", "appearance": "light", "colors": { "chrome_bg": "#ffffff", "panel_bg": "#ffffff", "raised_bg": "#f5f5f5", "tooltip_bg": "#ffffff", "text": "#000000", "accent": "#0044cc" } }"##,
            r##"{ "name": "Deep Ocean Tinted", "appearance": "dark", "colors": { "chrome_bg": "#0a192f", "panel_bg": "#112240", "raised_bg": "#1d3557", "tooltip_bg": "#1d3557", "text": "#e6f1ff", "accent": "#64ffda" } }"##,
            r##"{ "name": "Warm Sepia Light", "appearance": "light", "colors": { "chrome_bg": "#f4ecd8", "panel_bg": "#fbf5e6", "raised_bg": "#efe5cc", "tooltip_bg": "#efe5cc", "text": "#2c221e", "accent": "#b45309" } }"##,
        ];
        for src in synthetics {
            specs.extend(parse_theme_str(src, ThemeSource::BuiltIn).unwrap());
        }

        for spec in &specs {
            let p = &spec.palette;
            let name = &spec.name;
            // Text on panel/chrome/tooltip >= 4.5:1.
            assert!(
                p.text.to_rgba().contrast_ratio(p.panel_bg.to_rgba()) >= 4.5,
                "{name}: text on panel_bg ratio {}",
                p.text.to_rgba().contrast_ratio(p.panel_bg.to_rgba())
            );
            assert!(
                p.tooltip_text.to_rgba().contrast_ratio(p.tooltip_bg.to_rgba()) >= 4.5,
                "{name}: tooltip_text on tooltip_bg ratio {}",
                p.tooltip_text.to_rgba().contrast_ratio(p.tooltip_bg.to_rgba())
            );
            // WCAG-safe foregrounds on accent/danger/warning/success >= 4.5:1.
            assert!(p.on_accent.to_rgba().contrast_ratio(p.accent.to_rgba()) >= 4.5, "{name}: on_accent");
            assert!(p.on_danger.to_rgba().contrast_ratio(p.danger.to_rgba()) >= 4.5, "{name}: on_danger");
            assert!(p.on_warning.to_rgba().contrast_ratio(p.warning.to_rgba()) >= 4.5, "{name}: on_warning");
            assert!(p.on_success.to_rgba().contrast_ratio(p.status_done.to_rgba()) >= 4.5, "{name}: on_success");
            // Agent roles legible on panel_bg.
            for (role, color) in [
                ("worker", p.agent_roles.worker),
                ("reviewer", p.agent_roles.reviewer),
                ("tester", p.agent_roles.tester),
                ("lead", p.agent_roles.lead),
                ("ai", p.agent_roles.ai),
            ] {
                assert!(
                    color.to_rgba().contrast_ratio(p.panel_bg.to_rgba()) >= 4.49,
                    "{name}: agent_roles.{role} ratio {}",
                    color.to_rgba().contrast_ratio(p.panel_bg.to_rgba())
                );
            }
            // Diff / surface tints distinguishable from panel_bg.
            assert_ne!(hex_u32(p.surface_selected), hex_u32(p.panel_bg), "{name}: surface_selected");
            assert_ne!(hex_u32(p.warning_surface), hex_u32(p.panel_bg), "{name}: warning_surface");
            assert_ne!(hex_u32(p.error_surface), hex_u32(p.panel_bg), "{name}: error_surface");
        }
    }

    #[test]
    fn accent_decoupled_from_literal_blue_and_color_blind_shifts_added_hue() {
        let mut dark = default_dark_palette().clone();
        let original_blue = dark.blue;
        for accent in [Accent::Purple, Accent::Pink, Accent::Yellow, Accent::Green, Accent::Graphite] {
            let mut p = dark.clone();
            p.apply_accent(accent, Appearance::Dark);
            assert_eq!(p.blue, original_blue, "accent {:?} must NOT overwrite literal blue", accent);
            assert_eq!(p.accent, accent.color(Appearance::Dark));
            assert_eq!(p.link, accent.color(Appearance::Dark));
            assert!(p.on_accent.to_rgba().contrast_ratio(p.accent.to_rgba()) >= 4.5);
        }

        // Color-blind mode shifts diff-added green toward blue/cyan in OKLCH.
        let orig_added_h = dove_types::Oklch::from(dove_types::Oklab::from(dark.git_added.to_rgba())).h.to_degrees().rem_euclid(360.0);
        dark.apply_color_blind_mode();
        let cb_added_h = dove_types::Oklch::from(dove_types::Oklab::from(dark.git_added.to_rgba())).h.to_degrees().rem_euclid(360.0);
        assert!((120.0..170.0).contains(&orig_added_h), "expected green hue, got {orig_added_h}");
        assert!((200.0..260.0).contains(&cb_added_h), "expected blue/cyan hue in color-blind mode, got {cb_added_h}");
        assert!(dark.git_added.to_rgba().contrast_ratio(dark.panel_bg.to_rgba()) >= 4.49);
    }

    #[test]
    fn syntax_theme_longest_dot_prefix_fallback_and_font_styles() {
        let src = r##"{
            "name": "Rich Syntax",
            "appearance": "dark",
            "syntax": {
                "function": "#f0cf8e",
                "function.method": { "color": "#7fd8cf", "font_style": "italic", "font_weight": 600 },
                "comment.doc": { "color": "#8899aa", "font_style": "oblique", "underline": true }
            }
        }"##;
        let spec = &parse_theme_str(src, ThemeSource::BuiltIn).unwrap()[0];
        let st = &spec.palette.syntax_theme;

        let id_fn = st.resolve_id("function").unwrap();
        let id_method = st.resolve_id("function.method").unwrap();
        // Longest dot-prefix fallback: "function.method.call.async" -> "function.method", NOT "function"!
        let id_call = st.resolve_id("function.method.call.async").unwrap();
        assert_eq!(id_call, id_method);
        assert_ne!(id_method, id_fn);

        let method_style = st.style_by_id(id_call).unwrap();
        assert_eq!(hex_u32(method_style.color.unwrap()), 0x7fd8cfff);
        assert_eq!(method_style.font_style, Some(dove_types::FontStyle::Italic));
        assert_eq!(method_style.font_weight, Some(dove_types::FontWeight::SEMIBOLD));

        // Unknown sub-scope under "function" falls back to "function".
        assert_eq!(st.resolve_id("function.custom_unknown"), Some(id_fn));

        let doc_style = st.style("comment.doc").unwrap();
        assert_eq!(doc_style.font_style, Some(dove_types::FontStyle::Oblique));
        assert!(doc_style.underline.is_some());
    }

    #[test]
    fn vscode_and_zed_importers_round_trip_through_registry() {
        let vscode_jsonc = r##"{
            // Realistic VS Code theme
            "name": "Tokyo Night Sample",
            "type": "dark",
            "colors": {
                "editor.background": "#1a1b26",
                "editor.foreground": "#c0caf5",
                "sideBar.background": "#16161e",
                "activityBar.background": "#16161e",
                "editorLineNumber.foreground": "#3b4261",
                "focusBorder": "#7aa2f7",
                "list.activeSelectionBackground": "#283457",
                "terminal.ansiRed": "#f7768e",
                "terminal.ansiGreen": "#9ece6a",
                "terminal.ansiYellow": "#e0af68",
                "terminal.ansiBlue": "#7aa2f7",
                "terminal.ansiMagenta": "#bb9af7",
                "terminal.ansiCyan": "#7dcfff",
                "gitDecoration.modifiedResourceForeground": "#e0af68"
            },
            "tokenColors": [
                {
                    "scope": "comment, comment.block.documentation",
                    "settings": { "foreground": "#565f89", "fontStyle": "italic" }
                },
                {
                    "scope": ["keyword", "storage.type"],
                    "settings": { "foreground": "#9d7cd8", "fontStyle": "bold" }
                },
                {
                    "scope": "entity.name.function",
                    "settings": { "foreground": "#7aa2f7" }
                },
                {
                    "scope": "string",
                    "settings": { "foreground": "#9ece6a" }
                },
                {
                    "scope": "variable.parameter",
                    "settings": { "foreground": "#e0af68", "fontStyle": "italic" }
                }
            ]
        }"##;

        let vs_spec = import_vscode_theme(vscode_jsonc, None).unwrap();
        assert_eq!(vs_spec.key.id, "tokyo-night-sample");
        assert_eq!(vs_spec.key.appearance, Appearance::Dark);
        assert_eq!(hex_u32(vs_spec.palette.panel_bg), 0x1a1b26ff);
        assert_eq!(hex_u32(vs_spec.palette.chrome_bg), 0x16161eff);
        assert_eq!(hex_u32(vs_spec.palette.accent), 0x7aa2f7ff);
        assert_eq!(hex_u32(vs_spec.palette.syntax_theme.style("keyword").unwrap().color.unwrap()), 0x9d7cd8ff);
        assert_eq!(vs_spec.palette.syntax_theme.style("keyword").unwrap().font_weight, Some(dove_types::FontWeight::BOLD));
        assert_eq!(vs_spec.palette.syntax_theme.style("comment").unwrap().font_style, Some(dove_types::FontStyle::Italic));
        assert_eq!(hex_u32(vs_spec.palette.syntax_theme.style("variable.parameter").unwrap().color.unwrap()), 0xe0af68ff);
        // Derived Dove tokens are populated and legible, and imported semantic tokens are preserved.
        assert_eq!(hex_u32(vs_spec.palette.surface_selected), 0x283457ff);
        assert_eq!(vs_spec.palette.flow.canvas_bg, vs_spec.palette.panel_bg);
        assert!(vs_spec.palette.on_accent.to_rgba().contrast_ratio(vs_spec.palette.accent.to_rgba()) >= 4.5);
        assert!(vs_spec.palette.agent_roles.worker.to_rgba().contrast_ratio(vs_spec.palette.panel_bg.to_rgba()) >= 4.49);

        let zed_jsonc = r##"{
            "name": "Rosé Pine Family",
            "author": "Rosé Pine",
            "themes": [
                {
                    "name": "Rosé Pine",
                    "appearance": "dark",
                    "style": {
                        "background": "#191724",
                        "surface.background": "#1f1d2e",
                        "editor.background": "#191724",
                        "editor.foreground": "#e0def4",
                        "text": "#e0def4",
                        "text.muted": "#908caa",
                        "text.accent": "#c4a7e7",
                        "border": "#26233a",
                        "element.hover": "#26233a",
                        "created": "#9ccfd8",
                        "deleted": "#eb6f92",
                        "modified": "#f6c177",
                        "syntax": {
                            "keyword": { "color": "#31748f", "font_weight": 600 },
                            "function": { "color": "#ebbcba" },
                            "comment": { "color": "#6e6a86", "font_style": "italic" }
                        }
                    }
                },
                {
                    "name": "Rosé Pine Dawn",
                    "appearance": "light",
                    "style": {
                        "background": "#faf4ed",
                        "surface.background": "#fffaf3",
                        "editor.background": "#faf4ed",
                        "editor.foreground": "#575279",
                        "text": "#575279",
                        "text.muted": "#797593",
                        "text.accent": "#907aa9",
                        "border": "#dfdad9",
                        "syntax": {
                            "keyword": { "color": "#286983" },
                            "function": { "color": "#d7827e" }
                        }
                    }
                }
            ]
        }"##;

        let zed_specs = import_zed_theme(zed_jsonc).unwrap();
        assert_eq!(zed_specs.len(), 2);
        assert_eq!(zed_specs[0].key.appearance, Appearance::Dark);
        assert_eq!(zed_specs[1].key.appearance, Appearance::Light);
        assert_eq!(hex_u32(zed_specs[0].palette.panel_bg), 0x191724ff);
        assert_eq!(hex_u32(zed_specs[1].palette.panel_bg), 0xfaf4edff);
        assert_eq!(zed_specs[0].palette.syntax_theme.style("keyword").unwrap().font_weight, Some(dove_types::FontWeight::SEMIBOLD));
        assert_eq!(zed_specs[0].palette.syntax_theme.style("comment").unwrap().font_style, Some(dove_types::FontStyle::Italic));
        // Explicitly imported Zed border and hover tokens are preserved and feed derived flow borders.
        assert_eq!(hex_u32(zed_specs[0].palette.border), 0x26233aff);
        assert_eq!(hex_u32(zed_specs[0].palette.border_default), 0x26233aff);
        assert_eq!(hex_u32(zed_specs[0].palette.surface_hover), 0x26233aff);
        assert_eq!(hex_u32(zed_specs[0].palette.hover_bg), 0x26233aff);
        assert_eq!(hex_u32(zed_specs[0].palette.flow.node_border), 0x26233aff);

        // Round-trip both files through `import_theme_file_to_dir` + `ThemeRegistry::load`.
        let dir = scratch_dir("importer-rt");
        let src_vs = dir.join("src_vscode.jsonc");
        let src_zed = dir.join("src_zed.json");
        let out_dir = dir.join("installed");
        std::fs::write(&src_vs, vscode_jsonc).unwrap();
        std::fs::write(&src_zed, zed_jsonc).unwrap();

        let written_vs = import_theme_file_to_dir(&src_vs, &out_dir).unwrap();
        let written_zed = import_theme_file_to_dir(&src_zed, &out_dir).unwrap();
        assert_eq!(written_vs.len(), 1);
        assert_eq!(written_zed.len(), 2);

        let reg = ThemeRegistry::load(&out_dir);
        assert!(reg.diagnostics().is_empty(), "diagnostics: {:?}", reg.diagnostics());
        assert!(reg.get("tokyo-night-sample").is_some());
        assert!(reg.get("Rosé Pine").is_some());
        assert!(reg.get("Rosé Pine Dawn").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unrelated_theme_override_preserves_base_semantic_tokens() {
        let custom_src = r##"{
            "name": "Custom Semantic",
            "appearance": "dark",
            "colors": {
                "panel_bg": "#1e1e2e",
                "hover_bg": "#45475a",
                "border": "#585b70",
                "toggle_knob": "#f5e0dc",
                "tooltip_bg": "#313244",
                "tooltip_text": "#cdd6f4",
                "agent_roles": { "worker": "#f38ba8" }
            }
        }"##;
        let base = parse_theme_str(custom_src, ThemeSource::BuiltIn).unwrap().pop().unwrap();
        assert_eq!(hex_u32(base.palette.hover_bg), 0x45475aff);
        assert_eq!(hex_u32(base.palette.surface_hover), 0x45475aff);
        assert_eq!(hex_u32(base.palette.border), 0x585b70ff);
        assert_eq!(hex_u32(base.palette.border_default), 0x585b70ff);
        assert_eq!(hex_u32(base.palette.toggle_knob), 0xf5e0dcff);
        assert_eq!(hex_u32(base.palette.tooltip_text), 0xcdd6f4ff);
        assert_eq!(hex_u32(base.palette.agent_roles.worker), 0xf38ba8ff);

        // Refining an unrelated syntax token must NOT clobber base theme semantic tokens.
        let overrides = ThemeOverrides::from_value(&json!({
            "syntax": { "keyword": "#cba6f7" }
        }))
        .unwrap();
        let mut refined = base.clone();
        overrides.apply_to(&mut refined);
        assert_eq!(hex_u32(refined.palette.syntax.keyword), 0xcba6f7ff);
        assert_eq!(hex_u32(refined.palette.hover_bg), 0x45475aff);
        assert_eq!(hex_u32(refined.palette.surface_hover), 0x45475aff);
        assert_eq!(hex_u32(refined.palette.border), 0x585b70ff);
        assert_eq!(hex_u32(refined.palette.border_default), 0x585b70ff);
        assert_eq!(hex_u32(refined.palette.toggle_knob), 0xf5e0dcff);
        assert_eq!(hex_u32(refined.palette.tooltip_text), 0xcdd6f4ff);
        assert_eq!(hex_u32(refined.palette.agent_roles.worker), 0xf38ba8ff);

        // Refining `accent` updates `on_accent` and `surface_selected`, while preserving `hover_bg`/`border`/`toggle_knob`.
        let accent_override = ThemeOverrides::from_value(&json!({
            "accent": "#ffd60a"
        }))
        .unwrap();
        let mut accent_refined = base;
        accent_override.apply_to(&mut accent_refined);
        assert_eq!(hex_u32(accent_refined.palette.accent), 0xffd60aff);
        assert!(accent_refined.palette.on_accent.to_rgba().contrast_ratio(accent_refined.palette.accent.to_rgba()) >= 4.5);
        assert_eq!(hex_u32(accent_refined.palette.hover_bg), 0x45475aff);
        assert_eq!(hex_u32(accent_refined.palette.border), 0x585b70ff);
        assert_eq!(hex_u32(accent_refined.palette.toggle_knob), 0xf5e0dcff);
    }
}
