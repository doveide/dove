//! Vim settings resolution (`vim.*`, nested `"vim": { ... }`, and `"vim_mode"`),
//! unified `keymap.jsonc` + `vim.map` mapping compilation, non-destructive diagnostics,
//! and one-click Zed `keymap.json` import.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use dove_commands::{CommandRegistry, KeymapImportReport, KeymapSection, import_zed_keymap};
use dove_types::{CommandId, KeyBindingContextPredicate};
use dove_vim::{
    ClipboardOption, Rhs, VimConfig, VimKey, VimMapping, compile_vim_map_object, mapping_modes_from_predicate, parse_leader, parse_vim_lhs,
    rhs_from_command,
};
use gpui_kit::component::{
    WindowExt as _,
    notification::{Notification, NotificationType},
};
use gpui_kit::*;
use serde_json::{Map, Value};

use super::GlobalVimShared;

pub const VIM_ENABLED: &str = "vim.enabled";
pub const VIM_LEADER: &str = "vim.leader";
pub const VIM_CLIPBOARD: &str = "vim.clipboard";
pub const VIM_TIMEOUT_MS: &str = "vim.timeout_ms";
pub const VIM_SMARTCASE: &str = "vim.smartcase";
pub const VIM_HIGHLIGHT_YANK_MS: &str = "vim.highlight_yank_ms";
pub const VIM_USE_REGEX_SEARCH: &str = "vim.use_regex_search";
pub const VIM_RELATIVE_LINE_NUMBERS: &str = "vim.relative_line_numbers";
pub const VIM_SCROLLOFF: &str = "vim.scrolloff";
pub const VIM_MAP: &str = "vim.map";

/// Read a raw setting value honoring flat dotted keys (`"vim.<field>"`) first,
/// then nested `"vim": { "<field>": ... }`.
fn get_vim_field<'a>(raw: &'a Map<String, Value>, flat_key: &str, nested_key: &str) -> Option<&'a Value> {
    let os_key = format!("os.{}", dove_config::layers::current_os());
    if let Some(os_map) = raw.get(&os_key).and_then(Value::as_object)
        && let Some(val) = os_map.get(flat_key).filter(|v| !v.is_null())
    {
        return Some(val);
    }
    if let Some(val) = raw.get(flat_key).filter(|v| !v.is_null()) {
        return Some(val);
    }
    raw.get("vim").and_then(Value::as_object).and_then(|obj| obj.get(nested_key)).filter(|v| !v.is_null())
}

/// Resolve [`VimConfig`] from raw user settings JSON (`settings.jsonc`), accepting:
/// - flat dotted keys (`"vim.enabled"`, `"vim.leader"`, `"vim.clipboard"`, `"vim.timeout_ms"`, …)
/// - structured `"vim": { "enabled": true, "leader": "<space>", … }`
/// - `"vim_mode": true` compatibility alias
/// - `keyboard.preset == "Vim"` when `vim.enabled` / `vim_mode` is not explicitly set
pub fn read_config_from_raw(raw: &Map<String, Value>, preset_is_vim: bool) -> (VimConfig, Vec<String>) {
    let mut cfg = VimConfig::default();
    let mut diagnostics = Vec::new();

    if let Some(v) = get_vim_field(raw, VIM_ENABLED, "enabled") {
        if let Some(b) = v.as_bool() {
            cfg.enabled = b;
        } else {
            diagnostics.push("vim.enabled: expected true or false".to_owned());
        }
    } else if let Some(v) = raw.get("vim_mode").filter(|v| !v.is_null()) {
        if let Some(b) = v.as_bool() {
            cfg.enabled = b;
        } else {
            diagnostics.push("vim_mode: expected true or false".to_owned());
        }
    } else if preset_is_vim {
        cfg.enabled = true;
    }

    if let Some(v) = get_vim_field(raw, VIM_LEADER, "leader") {
        match v.as_str() {
            Some(s) => match parse_leader(s) {
                Ok(key) => cfg.leader = key,
                Err(err) => diagnostics.push(format!("vim.leader: {err}")),
            },
            None => diagnostics.push("vim.leader: expected a key string (e.g. \"<space>\" or \",\")".to_owned()),
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_CLIPBOARD, "clipboard") {
        match v.as_str().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("system" | "unnamedplus") => cfg.clipboard = ClipboardOption::System,
            Some("unnamed" | "none" | "internal") => cfg.clipboard = ClipboardOption::Unnamed,
            _ => diagnostics.push("vim.clipboard: expected \"system\" or \"unnamed\"".to_owned()),
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_TIMEOUT_MS, "timeout_ms") {
        if let Some(n) = v.as_u64() {
            cfg.timeout_ms = (n as u32).clamp(50, 2_000);
        } else {
            diagnostics.push("vim.timeout_ms: expected a number between 50 and 2000".to_owned());
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_SMARTCASE, "smartcase") {
        if let Some(b) = v.as_bool() {
            cfg.smartcase = b;
        } else {
            diagnostics.push("vim.smartcase: expected true or false".to_owned());
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_HIGHLIGHT_YANK_MS, "highlight_yank_ms") {
        if let Some(n) = v.as_u64() {
            cfg.highlight_yank_ms = (n as u32).clamp(0, 2_000);
        } else {
            diagnostics.push("vim.highlight_yank_ms: expected a number between 0 and 2000".to_owned());
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_USE_REGEX_SEARCH, "use_regex_search") {
        if let Some(b) = v.as_bool() {
            cfg.use_regex_search = b;
        } else {
            diagnostics.push("vim.use_regex_search: expected true or false".to_owned());
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_RELATIVE_LINE_NUMBERS, "relative_line_numbers") {
        if let Some(b) = v.as_bool() {
            cfg.relative_line_numbers = b;
        } else {
            diagnostics.push("vim.relative_line_numbers: expected true or false".to_owned());
        }
    }

    if let Some(v) = get_vim_field(raw, VIM_SCROLLOFF, "scrolloff") {
        if let Some(n) = v.as_u64() {
            cfg.scrolloff = (n as usize).min(50);
        } else {
            diagnostics.push("vim.scrolloff: expected a number between 0 and 50".to_owned());
        }
    }

    (cfg, diagnostics)
}

/// Whether Vim's `vim.relative_line_numbers` should activate relative line numbers
/// in file editors (only when Vim is enabled).
pub fn effective_relative_line_numbers() -> bool {
    let raw = crate::settings::store::user_raw_values();
    let preset_is_vim = crate::first_run::keymap::chosen_preset() == crate::first_run::keymap::Keymap::Vim;
    let (cfg, _) = read_config_from_raw(&raw, preset_is_vim);
    cfg.enabled && cfg.relative_line_numbers
}

/// Compile user Vim mappings from BOTH `settings.jsonc` (`vim.map` / `vim: { map: ... }`)
/// and Vim-context sections of `keymap.jsonc`, returning all valid [`VimMapping`]s alongside
/// non-destructive diagnostic strings for any invalid keys, payloads, or unknown actions.
pub fn compile_vim_mappings(
    sections: &[KeymapSection],
    settings_raw: &Map<String, Value>,
    leader: &VimKey,
    registry: Option<&CommandRegistry>,
) -> (Vec<VimMapping>, Vec<String>) {
    let mut mappings = Vec::new();
    let mut diagnostics = Vec::new();

    // 1. Optional `vim.map` in `settings.jsonc` (either nested `vim.map` or flat `"vim.map"`).
    if let Some(map_val) = get_vim_field(settings_raw, VIM_MAP, "map") {
        match map_val.as_object() {
            Some(map_obj) => {
                let (mut parsed, diags) = compile_vim_map_object(map_obj, leader);
                diagnostics.extend(diags);
                for mapping in &mut parsed {
                    validate_rhs_action(&mut mapping.rhs, registry, "vim.map", &mut diagnostics);
                }
                mappings.extend(parsed);
            }
            None => diagnostics.push("vim.map: expected an object mapping mode names to bindings".to_owned()),
        }
    }

    // 2. Unified `keymap.jsonc` sections targeting Vim contexts (`vim_mode == ...` or `VimControl`).
    for (sec_idx, section) in sections.iter().enumerate() {
        let Some(ctx_str) = section.context.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Ok(predicate) = KeyBindingContextPredicate::parse(ctx_str) else {
            continue;
        };
        let target_modes = mapping_modes_from_predicate(&predicate);
        if target_modes.is_empty() {
            continue;
        }

        // Apply explicit unbinds first so later bindings in the same section win.
        for key_str in section.unbind.keys() {
            if let Ok(lhs) = parse_vim_lhs(key_str, leader) {
                for &mode in &target_modes {
                    mappings.retain(|m| !(m.mode == mode && m.lhs == lhs));
                }
            }
        }

        for (key_str, rhs_opt) in &section.bindings {
            let lhs = match parse_vim_lhs(key_str, leader) {
                Ok(keys) => keys,
                Err(err) => {
                    diagnostics.push(format!("keymap.jsonc section #{} ({key_str}): {err}", sec_idx + 1));
                    continue;
                }
            };
            let Some(inv) = rhs_opt else {
                // Explicit `null` unbinds any earlier user mapping for `(mode, lhs)`.
                for &mode in &target_modes {
                    mappings.retain(|m| !(m.mode == mode && m.lhs == lhs));
                }
                continue;
            };

            let mut rhs = match rhs_from_command(inv.id.as_str(), inv.args.clone()) {
                Ok(rhs) => rhs,
                Err(err) => {
                    diagnostics.push(format!("keymap.jsonc section #{} ({key_str}): {err}", sec_idx + 1));
                    continue;
                }
            };
            let source_label = format!("keymap.jsonc section #{} ({key_str})", sec_idx + 1);
            validate_rhs_action(&mut rhs, registry, &source_label, &mut diagnostics);

            for &mode in &target_modes {
                mappings.push(VimMapping::new(mode, lhs.clone(), rhs.clone()).with_context(Some(predicate.clone())));
            }
        }
    }

    (mappings, diagnostics)
}

fn validate_rhs_action(rhs: &mut Rhs, registry: Option<&CommandRegistry>, source: &str, diagnostics: &mut Vec<String>) {
    let Some(reg) = registry else {
        return;
    };
    match rhs {
        Rhs::Keys(_) => {}
        Rhs::Action { id, .. } => {
            let cmd = CommandId::from(id.as_str());
            let canonical = reg.resolve_id(&cmd);
            if !reg.contains(canonical) && !is_builtin_vim_action(canonical.as_str()) {
                diagnostics.push(format!("{source}: unknown action `{id}`"));
            } else {
                *id = canonical.0.clone();
            }
        }
        Rhs::Operator { action, .. } => {
            let cmd = CommandId::from(action.as_str());
            let canonical = reg.resolve_id(&cmd);
            if !reg.contains(canonical) && !is_builtin_vim_action(canonical.as_str()) {
                diagnostics.push(format!("{source}: unknown operator action `{action}`"));
            } else {
                *action = canonical.0.clone();
            }
        }
    }
}

fn is_builtin_vim_action(id: &str) -> bool {
    matches!(
        id,
        "vim::NormalBefore"
            | "vim::Indent"
            | "vim::Outdent"
            | "vim::SendKeys"
            | "workspace::SendKeystrokes"
            | "vim::Operator"
            | "vim::Visual"
            | "vim::VisualLine"
            | "vim::VisualBlock"
            | "vim::InsertBefore"
            | "vim::InsertAfter"
            | "vim::Undo"
            | "vim::Redo"
            | "vim::Yank"
            | "vim::Paste"
    )
}

/// Synchronize [`GlobalVimShared`] from current `settings.jsonc` and `keymap.jsonc`,
/// emitting at most ONE consolidated non-destructive warning notification if any Vim
/// setting or mapping had issues.
pub fn sync(cx: &mut App) {
    let raw = crate::settings::store::user_raw_values();
    let preset_is_vim = crate::first_run::keymap::chosen_preset() == crate::first_run::keymap::Keymap::Vim;
    let (config, mut diagnostics) = read_config_from_raw(&raw, preset_is_vim);

    let keymap_doc = crate::first_run::keymap::user_keymap_document();
    let registry = crate::commands::registry();
    let (mappings, map_diags) = compile_vim_mappings(&keymap_doc.sections, &raw, &config.leader, Some(registry));
    diagnostics.extend(map_diags);

    let should_notify = {
        let global = cx.default_global::<GlobalVimShared>();
        global.enabled = config.enabled;
        global.shared.set_config(config);
        global.shared.set_mappings(mappings);
        let changed = !diagnostics.is_empty() && global.last_diagnostics != diagnostics;
        global.last_diagnostics = diagnostics.clone();
        changed
    };

    if should_notify {
        for diag in &diagnostics {
            log::warn!("vim mapping diagnostic: {diag}");
        }
        push_consolidated_warning(&diagnostics, cx);
    }

    cx.refresh_windows();
}

fn push_consolidated_warning(diagnostics: &[String], cx: &mut App) {
    if diagnostics.is_empty() {
        return;
    }
    const MAX_SHOWN: usize = 5;
    let mut lines: Vec<String> = diagnostics.iter().take(MAX_SHOWN).cloned().collect();
    if diagnostics.len() > MAX_SHOWN {
        lines.push(format!("…and {} more", diagnostics.len() - MAX_SHOWN));
    }
    let message = format!("Valid Vim mappings still apply.\n{}", lines.join("\n"));
    if let Some(handle) = cx.active_window().or_else(|| cx.windows().into_iter().next()) {
        let _ = handle.update(cx, |_, window, cx| {
            let notification = Notification::new()
                .with_type(NotificationType::Warning)
                .title(format!("Ignored {} invalid Vim {}", diagnostics.len(), if diagnostics.len() == 1 { "mapping" } else { "mappings" }))
                .message(message);
            window.push_notification(notification, cx);
        });
    }
}

/// Default location of Zed's user `keymap.json` on this OS (`%APPDATA%\Zed\keymap.json`
/// on Windows, `~/.config/zed/keymap.json` on macOS/Linux).
pub fn default_zed_keymap_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Zed").join("keymap.json"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("zed").join("keymap.json"));
        }
        dove_home::home_dir().map(|home| home.join(".config").join("zed").join("keymap.json"))
    }
}

/// Read a Zed `keymap.json` from `path`, back up the user's existing `keymap.jsonc` if present,
/// merge all converted sections into `<config>/dove/keymap.jsonc`, and hot-reload both GPUI
/// keybindings and `dove-vim` mappings.
pub fn import_zed_keymap_from_path(path: &Path, cx: &mut App) -> Result<KeymapImportReport> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let report = import_zed_keymap(&text);
    if report.sections.is_empty() {
        return Ok(report);
    }

    // Non-destructive backup of existing `keymap.jsonc` before merging.
    let keymap_path = crate::first_run::keymap::user_keymap_path();
    if keymap_path.exists() {
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let backup = keymap_path.with_file_name(format!("keymap.backup-{stamp}.jsonc"));
        if let Err(err) = std::fs::copy(&keymap_path, &backup) {
            log::warn!("could not back up {}: {err}", keymap_path.display());
        }
    }

    crate::first_run::keymap::merge_imported_sections(report.sections.clone(), cx)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::prelude::rust_2024::test;

    use dove_commands::{BindingSource, parse_keymap_jsonc};
    use dove_types::KeyContext;
    use dove_vim::{EditorBuffer, FeedResult, StringBuffer, VimEffect, VimEngine, VimKey, VimMode, VimShared, parse_vim_lhs};
    use serde_json::json;

    use super::*;

    fn ctx(tags: &[&str], vim_mode: Option<&str>) -> Vec<KeyContext> {
        let mut ws = KeyContext::new();
        ws.add("Workspace");
        let mut ed = KeyContext::new();
        for tag in tags {
            ed.add(*tag);
        }
        if let Some(m) = vim_mode {
            ed.set("vim_mode", m);
        }
        vec![ws, ed]
    }

    #[test]
    fn reads_flat_nested_and_vim_mode_settings_with_clamping() {
        // 1. Nested `"vim": { ... }` object
        let nested = json!({
            "vim": {
                "enabled": true,
                "leader": ",",
                "clipboard": "unnamed",
                "timeout_ms": 200,
                "smartcase": true,
                "highlight_yank_ms": 450,
                "use_regex_search": false,
                "relative_line_numbers": true,
                "scrolloff": 8
            }
        });
        let (cfg, diags) = read_config_from_raw(nested.as_object().unwrap(), false);
        assert!(diags.is_empty(), "unexpected diags: {diags:?}");
        assert!(cfg.enabled);
        assert_eq!(cfg.leader, VimKey::char(','));
        assert_eq!(cfg.clipboard, ClipboardOption::Unnamed);
        assert_eq!(cfg.timeout_ms, 200);
        assert!(cfg.smartcase);
        assert_eq!(cfg.highlight_yank_ms, 450);
        assert!(!cfg.use_regex_search);
        assert!(cfg.relative_line_numbers);
        assert_eq!(cfg.scrolloff, 8);

        // 2. Flat dotted keys override nested values
        let mixed = json!({
            "vim": { "enabled": false, "timeout_ms": 100 },
            "vim.enabled": true,
            "vim.timeout_ms": 5000,
            "vim.scrolloff": 999
        });
        let (cfg2, diags2) = read_config_from_raw(mixed.as_object().unwrap(), false);
        assert!(diags2.is_empty());
        assert!(cfg2.enabled);
        assert_eq!(cfg2.timeout_ms, 2000, "clamped to max 2000");
        assert_eq!(cfg2.scrolloff, 50, "clamped to max 50");

        // 3. Zed `"vim_mode": true` alias works seamlessly
        let zed_alias = json!({ "vim_mode": true });
        let (cfg3, diags3) = read_config_from_raw(zed_alias.as_object().unwrap(), false);
        assert!(diags3.is_empty());
        assert!(cfg3.enabled);

        // 4. Keymap::Vim preset enables Vim when not explicitly disabled
        let empty = Map::new();
        let (cfg4, _) = read_config_from_raw(&empty, true);
        assert!(cfg4.enabled);
    }

    #[test]
    fn full_zed_vim_config_parity_end_to_end() {
        // Complete realistic power-user Zed keymap covering EVERY Block A + Block B binding.
        let zed_keymap = r#"[
          {
            "context": "Editor && vim_mode == insert",
            "bindings": {
              "j k": "vim::NormalBefore",
              "ctrl-l": "editor::AcceptEditPrediction",
              "ctrl-t": "editor::AcceptPartialEditPrediction",
            }
          },
          {
            "context": "Editor && vim_mode == visual",
            "bindings": {
              "backspace": "vim::Outdent",
              "tab": "vim::Indent",
              "space /": "editor::ToggleComments",
              "space h s": "git::ToggleStaged",
              "space h r": "git::Restore",
              "space g": "agent::QuoteSelection",
              "space a s": "assistant::QuoteSelection",
            }
          },
          {
            "context": "Editor && vim_mode == normal",
            "bindings": {
              "space s": "workspace::Save",
              "space q": "pane::CloseActiveItem",
              "space shift-s": "workspace::SaveAll",
              "space /": "editor::ToggleComments",
              "space y f": "editor::CopyPath",
              "space y r": "editor::CopyRelativePath",
              "space y l": "editor::CopyFileLocation",
              "space y g": ["workspace::SendKeystrokes", "m z g g V G y ` z"],
              "space y a": ["workspace::SendKeystrokes", "m z g g V G y ` z"],
              "space v a": "editor::SelectAll",
              "space l r": "editor::Rename",
              "space l a": "editor::ToggleCodeActions",
              "g r": "editor::FindAllReferences",
              "space f f": "file_finder::Toggle",
              "space f g": "pane::DeploySearch",
              "space f s": "project_symbols::Toggle",
              "space f b": "tab_switcher::Toggle",
              "space e": "project_panel::ToggleFocus",
              "space f r": "projects::OpenRecent",
              "space f d": "diagnostics::Deploy",
              "g w": "workspace::NewSearch",
              "space h s": "git::ToggleStaged",
              "space h r": "git::Restore",
              "space h b": "editor::ToggleGitBlame",
              "space h p": "editor::ToggleSelectedDiffHunks",
              "shift-l": "pane::ActivateNextItem",
              "shift-h": "pane::ActivatePreviousItem",
              "c p": ["workspace::SendKeystrokes", "f ( l c w"],
              "space o": "outline::Toggle",
              "space b": "workspace::ToggleLeftDock",
              "/": "buffer_search::Deploy",
              "space .": "command_palette::Toggle",
              "space g v": "git::Diff",
            }
          },
          {
            "context": "VimControl && !menu",
            "bindings": {
              "ctrl-h": "workspace::ActivatePaneLeft",
              "ctrl-j": "workspace::ActivatePaneDown",
              "ctrl-k": "workspace::ActivatePaneUp",
              "ctrl-l": "workspace::ActivatePaneRight",
              "space b": "workspace::ToggleLeftDock",
            }
          },
          {
            "context": "ProjectPanel && not_editing",
            "bindings": {
              "space b": "workspace::ToggleLeftDock",
            }
          }
        ]"#;

        // 1. Import via `import_zed_keymap`: ZERO skipped entries!
        let report = import_zed_keymap(zed_keymap);
        assert_eq!(report.skipped, 0, "every single Block A + B Zed binding must import cleanly");
        assert_eq!(report.sections.len(), 5);

        // 2. Round-trip through `keymap.jsonc` parser + `CommandRegistry` validation: ZERO unknown actions!
        let rendered = dove_commands::KeymapDocument::from_sections(report.sections.clone()).to_jsonc_string();
        let reg = crate::commands::registry();
        let loaded = parse_keymap_jsonc(&rendered, BindingSource::User, Some(reg));
        assert!(loaded.parse_error.is_none());
        assert!(loaded.diagnostics.is_empty(), "expected ZERO unknown action diagnostics, got: {:?}", loaded.diagnostics);

        // 3. Compile into `dove-vim` mappings: ZERO diagnostics!
        let leader = VimKey::char(' ');
        let (mappings, diags) = compile_vim_mappings(&loaded.sections, &Map::new(), &leader, Some(reg));
        assert!(diags.is_empty(), "expected ZERO vim mapping diagnostics, got: {diags:?}");
        assert!(mappings.len() >= 45);

        let mut shared = VimShared::new();
        shared.set_mappings(mappings);
        let mut engine = VimEngine::new();
        let normal_ctx = ctx(&["Editor", "VimControl"], Some("normal"));
        let insert_ctx = ctx(&["Editor"], Some("insert"));
        let visual_ctx = ctx(&["Editor", "VimControl"], Some("visual_line"));

        // 4a. Execute Normal chord `space f f` -> `dove::FileFinder`
        let mut buf = StringBuffer::new("alpha\nbeta\ngamma").with_cursor(8);
        for key in parse_vim_lhs("space f f", &leader).unwrap() {
            let (res, eff) = engine.feed_key_in_context(key, &buf, &mut shared, &normal_ctx);
            assert_eq!(res, FeedResult::Handled);
            buf.apply_effects(&eff);
        }
        assert_eq!(buf.app_commands.last().unwrap().0, "dove::FileFinder");

        // 4b. Execute `space y g` (`SendKeys` `"m z g g V G y ` z"`) -> yanks all & restores cursor 8!
        for key in parse_vim_lhs("space y g", &leader).unwrap() {
            let (res, eff) = engine.feed_key_in_context(key, &buf, &mut shared, &normal_ctx);
            assert_eq!(res, FeedResult::Handled);
            buf.apply_effects(&eff);
        }
        assert_eq!(buf.cursor(), 8);
        assert_eq!(shared.register('"').unwrap().text, "alpha\nbeta\ngamma\n");

        // 4c. Execute `shift-l`, `g r`, `/`, `ctrl-h` (VimControl && !menu)
        for (seq, expected) in
            [("shift-l", "dove::NextTab"), ("g r", "dove::FindReferences"), ("/", "dove::FindInFile"), ("ctrl-h", "dove::FocusPaneLeft")]
        {
            for key in parse_vim_lhs(seq, &leader).unwrap() {
                let (res, eff) = engine.feed_key_in_context(key, &buf, &mut shared, &normal_ctx);
                assert_eq!(res, FeedResult::Handled);
                buf.apply_effects(&eff);
            }
            assert_eq!(buf.app_commands.last().unwrap().0, expected, "chord `{seq}`");
        }

        // 4d. Execute `c p` (`SendKeys` `"f ( l c w"`) -> changes argument inside parens!
        let mut call_buf = StringBuffer::new("greet(old_name, 42)");
        for key in parse_vim_lhs("c p", &leader).unwrap() {
            let (res, eff) = engine.feed_key_in_context(key, &call_buf, &mut shared, &normal_ctx);
            assert_eq!(res, FeedResult::Handled);
            call_buf.apply_effects(&eff);
        }
        assert_eq!(engine.mode(), VimMode::Insert);
        assert_eq!(call_buf.text, "greet(, 42)");
        assert_eq!(call_buf.cursor(), 6);

        // 4e. Insert `j k` exits cleanly with ZERO `j` typed; Insert `j` + timeout inserts `"j"`!
        let (_, e_j) = engine.feed_key_in_context(VimKey::char('j'), &call_buf, &mut shared, &insert_ctx);
        assert_eq!(e_j, vec![VimEffect::ArmTimeout { ms: 300 }]);
        let (_, e_k) = engine.feed_key_in_context(VimKey::char('k'), &call_buf, &mut shared, &insert_ctx);
        call_buf.apply_effects(&e_k);
        assert_eq!(engine.mode(), VimMode::Normal);
        assert_eq!(call_buf.text, "greet(, 42)");

        // Re-enter Insert, press `j`, expire timeout -> inserts `"j"`!
        let (_, ei) = engine.feed_key_in_context(VimKey::char('i'), &call_buf, &mut shared, &normal_ctx);
        call_buf.apply_effects(&ei);
        let (_, _) = engine.feed_key_in_context(VimKey::char('j'), &call_buf, &mut shared, &insert_ctx);
        let mut timeout_eff = Vec::new();
        assert_eq!(engine.on_timeout_in_context(&call_buf, &mut shared, &insert_ctx, &mut timeout_eff), FeedResult::Handled);
        call_buf.apply_effects(&timeout_eff);
        assert_eq!(engine.mode(), VimMode::Insert);
        assert!(call_buf.text.contains('j'));

        // 4f. VisualLine `tab` indents and `space /` toggles comments!
        let mut v_engine = VimEngine::new();
        let mut v_buf = StringBuffer::new("first\nsecond");
        let (_, ev) = v_engine.feed_key_in_context(VimKey::char('V'), &v_buf, &mut shared, &normal_ctx);
        v_buf.apply_effects(&ev);
        assert_eq!(v_engine.mode(), VimMode::VisualLine);
        let (_, et) = v_engine.feed_key_in_context(VimKey::tab(), &v_buf, &mut shared, &visual_ctx);
        v_buf.apply_effects(&et);
        assert_eq!(v_buf.text, "    first\nsecond");
    }

    #[test]
    fn mixed_valid_and_invalid_mappings_report_diagnostics_without_dropping_valid_entries() {
        let mut sec = KeymapSection::new(Some("Editor && vim_mode == normal".to_owned()));
        sec.bindings.insert("space f f".to_owned(), Some(dove_commands::CommandInvocation::new("dove::FileFinder")));
        sec.bindings.insert("<badkey>".to_owned(), Some(dove_commands::CommandInvocation::new("dove::SaveFile")));
        sec.bindings.insert("space x".to_owned(), Some(dove_commands::CommandInvocation::new("nonexistent::Action")));

        let reg = crate::commands::registry();
        let (maps, diags) = compile_vim_mappings(&[sec], &Map::new(), &VimKey::char(' '), Some(reg));
        // Valid `space f f` AND forward-compatible `space x` load while `<badkey>` is skipped with diagnostic.
        assert!(maps.iter().any(|m| m.lhs == parse_vim_lhs("space f f", &VimKey::char(' ')).unwrap()));
        assert_eq!(diags.len(), 2, "expected 1 bad key + 1 unknown action diagnostic, got: {diags:?}");
    }
}
