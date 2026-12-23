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
//! - [`schema`]: Draft 2019-09 JSON Schema generation ([`theme_schema`]).

pub mod file;
pub mod palette;
pub mod refine;
pub mod registry;
pub mod schema;
pub mod types;
pub mod vars;
pub mod watch;

pub use file::{
    ThemeDiagnostic, ThemeOverrides, default_dark_palette, default_light_palette, default_palette_for, parse_theme_file, parse_theme_str,
};
pub use palette::{
    Accent, AppearancePrefs, DesignMetrics, DesignMetricsOverride, FileTypePalette, FileTypePaletteOverride, FlamePalette,
    FlamePaletteOverride, FlowPalette, FlowPaletteOverride, MONO_FONT, SyntaxPalette, SyntaxPaletteOverride, ThemePalette,
    ThemePaletteOverride, ThemePreviewData, ThemeSpec, ThemeSpecOverride, UI_FONT, hsla_hex, hsla_hexa, light_veil, scale_alpha, vivid,
    with_alpha,
};
pub use refine::Refineable;
pub use registry::{ThemeManager, ThemeRegistry, is_theme_filename, user_themes_dir};
pub use schema::theme_schema;
pub use types::{Appearance, ThemeKey, ThemeMode, ThemeSelection, ThemeSource, normalize_theme_id};
pub use watch::{ThemeReloadEvent, ThemeWatcher};

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex, mpsc},
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use dove_types::Rgba;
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
    fn vivid_and_with_alpha_preserve_light_ink_mapping() {
        let light = default_light_palette();
        let dark = default_dark_palette();
        assert_eq!(hex_u32(vivid(light.green)), hex_u32(dark.green));
        assert_eq!(hex_u32(with_alpha(light.green, 0x14)), 0x30d15814);
        assert_eq!(hex_u32(with_alpha(dark.blue, 0x29)), 0x409cff29);
        assert_eq!(Rgba::from(vivid(hsla_hex(0x000000))).to_u32(), 0x000000ff);
    }
}
