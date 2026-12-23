//! Read VS Code's settings: its light or dark theme (or following the
//! system) and its keys (Vim's when the Vim extension is configured), for
//! Settings' import and the first launch's "Bring my settings".
//!
//! VS Code's `settings.json` is JSON with comments and trailing commas.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{keymap::Keymap, theme_choice::ThemeChoice};

/// What dove takes from VS Code's settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub theme: Option<ThemeChoice>,
    pub keymap: Keymap,
}

/// Parse JSON with comments and trailing commas (VS Code's files).
pub fn parse_value(text: &str) -> Option<Value> {
    dove_config::jsonc::parse_value(text).ok()
}

/// [`parse_value`] when it is an object.
pub fn parse_object(text: &str) -> Option<serde_json::Map<String, Value>> {
    dove_config::jsonc::parse_object(text).ok().flatten()
}

/// Parse VS Code's `settings.json` text. `None` when it isn't a JSON object.
pub fn parse(text: &str) -> Option<Imported> {
    let settings = parse_object(text)?;
    let theme = if settings.get("window.autoDetectColorScheme").and_then(Value::as_bool) == Some(true) {
        Some(ThemeChoice::System)
    } else {
        settings
            .get("workbench.colorTheme")
            .and_then(Value::as_str)
            .map(|name| if name.to_lowercase().contains("light") { ThemeChoice::Light } else { ThemeChoice::Dark })
    };
    let vim = settings.keys().any(|key| key.starts_with("vim."));
    Some(Imported { theme, keymap: if vim { Keymap::Vim } else { Keymap::VsCode } })
}

/// Locate a VS Code color theme JSON file by display name (`workbench.colorTheme`)
/// inside an installed VS Code / Cursor `extensions` directory by scanning each
/// extension's `package.json` `contributes.themes` entries.
pub fn find_extension_theme(extensions_dir: &Path, theme_name: &str) -> Option<PathBuf> {
    let target = theme_name.trim();
    if target.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(extensions_dir).ok()?;
    for entry in entries.flatten() {
        let ext_root = entry.path();
        if !ext_root.is_dir() {
            continue;
        }
        let manifest_path = ext_root.join("package.json");
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Some(pkg) = parse_object(&raw) else {
            continue;
        };
        let Some(themes) = pkg.get("contributes").and_then(|c| c.get("themes")).and_then(Value::as_array) else {
            continue;
        };
        for theme in themes {
            let label = theme.get("label").and_then(Value::as_str).map(str::trim);
            let id = theme.get("id").and_then(Value::as_str).map(str::trim);
            let matches = label.is_some_and(|l| l.eq_ignore_ascii_case(target)) || id.is_some_and(|i| i.eq_ignore_ascii_case(target));
            if !matches {
                continue;
            }
            if let Some(rel_path) = theme.get("path").and_then(Value::as_str) {
                let candidate = ext_root.join(rel_path);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Import a VS Code extension theme matching `theme_name` into `themes_dir`
/// using `dove_theme::import_theme_file_to_dir`.
// Exposed for first-run and unit tests importing VS Code extension themes directly.
#[allow(dead_code)]
pub fn import_extension_theme_to_dir(extensions_dir: &Path, theme_name: &str, themes_dir: &Path) -> Option<Vec<PathBuf>> {
    let src = find_extension_theme(extensions_dir, theme_name)?;
    dove_theme::import_theme_file_to_dir(&src, themes_dir).ok()
}

/// VS Code's commands with an action of dove's that does the same.
const COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.showCommands", "dove::CommandList"),
    ("workbench.action.quickOpen", "dove::FileFinder"),
    ("workbench.action.openSettings", "dove::OpenSettings"),
    ("workbench.action.zoomIn", "dove::IncreaseTextSize"),
    ("editor.action.fontZoomIn", "dove::IncreaseTextSize"),
    ("workbench.action.zoomOut", "dove::DecreaseTextSize"),
    ("editor.action.fontZoomOut", "dove::DecreaseTextSize"),
    ("workbench.action.zoomReset", "dove::ResetTextSize"),
    ("workbench.action.findInFiles", "dove::FindInFiles"),
    ("workbench.view.search", "dove::FindInFiles"),
    ("workbench.action.terminal.new", "dove::NewTerminal"),
    ("workbench.action.terminal.toggleTerminal", "dove::ToggleTerminalDock"),
    ("workbench.action.splitEditor", "dove::SplitRight"),
    ("workbench.action.splitEditorRight", "dove::SplitRight"),
    ("workbench.action.splitEditorDown", "dove::SplitDown"),
    ("workbench.action.toggleSidebarVisibility", "dove::ToggleSidebar"),
    ("workbench.view.explorer", "dove::ToggleExplorer"),
    ("workbench.action.togglePanel", "dove::ToggleBottomPanel"),
    ("workbench.action.toggleMaximizedPanel", "dove::MaximizeBottomPanel"),
    ("workbench.action.navigateBack", "dove::GoBack"),
    ("workbench.action.navigateForward", "dove::GoForward"),
    ("workbench.view.scm", "dove::ToggleGitPanel"),
    ("workbench.action.files.openFolder", "dove::OpenFolder"),
    ("workbench.action.files.save", "dove::SaveFile"),
    ("markdown.showPreview", "dove::OpenMarkdownPreview"),
    ("copyRelativeFilePath", "dove::CopyRelativePath"),
    ("editor.action.quickFix", "dove::QuickFix"),
    ("editor.action.rename", "dove::RenameSymbol"),
    ("editor.action.goToReferences", "dove::FindReferences"),
    ("editor.action.marker.nextInFiles", "dove::NextProblem"),
    ("editor.action.marker.prevInFiles", "dove::PreviousProblem"),
    ("workbench.action.gotoSymbol", "dove::GoToSymbol"),
    ("workbench.action.showAllSymbols", "dove::GoToProjectSymbol"),
    ("workbench.action.gotoLine", "dove::GoToLine"),
    ("workbench.actions.view.problems", "dove::ShowProblems"),
    ("workbench.action.tasks.build", "dove::BuildProject"),
    ("workbench.action.debug.run", "dove::RunProject"),
    ("testing.runAll", "dove::TestProject"),
    ("git.commit", "dove::CommitStaged"),
    ("git.branch", "dove::NewBranch"),
    ("workbench.action.newWindow", "dove::NewWindow"),
    ("workbench.action.closeWindow", "dove::CloseWindow"),
    ("workbench.action.closeActiveEditor", "dock::ClosePanel"),
];

/// VS Code's keys ("ctrl+k ctrl+s") as dove writes them ("ctrl-k
/// ctrl-s"); `None` for keys named by scan code or on the number pad,
/// which dove's keys don't name.
fn keys_of(keys: &str) -> Option<String> {
    let strokes: Option<Vec<String>> = keys
        .split_whitespace()
        .map(|stroke| {
            let parts: Option<Vec<&str>> = stroke
                .split('+')
                .map(|part| match part.to_lowercase().as_str() {
                    "meta" | "cmd" => Some("cmd"),
                    "win" => Some("win"),
                    _ if part.len() > 1 && (part.starts_with('[') || part.starts_with("oem") || part.starts_with("numpad")) => None,
                    _ => Some(part),
                })
                .collect();
            Some(parts?.join("-").to_lowercase())
        })
        .collect();
    strokes.filter(|strokes| !strokes.is_empty()).map(|strokes| strokes.join(" "))
}

/// VS Code's own shortcuts (`keybindings.json`): those dove can take (its
/// action, the keys), and how many there are in all. Entries that only
/// take a VS Code key away ("-command") aren't counted.
pub fn custom_keys(text: &str) -> (Vec<(String, String)>, usize) {
    let Some(Value::Array(entries)) = parse_value(text) else { return (Vec::new(), 0) };
    let mut total = 0;
    let mut taken: Vec<(String, String)> = Vec::new();
    for entry in &entries {
        let (Some(command), Some(keys)) = (entry.get("command").and_then(Value::as_str), entry.get("key").and_then(Value::as_str)) else {
            continue;
        };
        if command.starts_with('-') {
            continue;
        }
        total += 1;
        let Some(action) = COMMANDS.iter().find(|(known, _)| *known == command).map(|(_, action)| *action) else { continue };
        let Some(keys) = keys_of(keys) else { continue };
        // The last binding of an action wins, as in VS Code.
        taken.retain(|(known, _)| known != action);
        taken.push((action.to_string(), keys));
    }
    (taken, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings gpui's `test` macro; keep the built-in one.
    use core::prelude::v1::test;

    #[test]
    fn reads_vs_code_settings_with_comments() {
        let text = r#"{
            // Appearance
            "workbench.colorTheme": "GitHub Light Default", /* light */
            "editor.smoothScrolling": true,
            "editor.cursorSmoothCaretAnimation": "explicit",
            "files.exclude": { "**/.git": true, },
            "url": "https://example.com//not-a-comment",
        }"#;
        let imported = parse(text).unwrap();
        assert_eq!(imported, Imported { theme: Some(ThemeChoice::Light), keymap: Keymap::VsCode });
    }

    #[test]
    fn dark_themes_system_appearance_and_vim() {
        let dark = parse(r#"{"workbench.colorTheme": "One Dark Pro", "vim.leader": "<space>"}"#).unwrap();
        assert_eq!((dark.theme, dark.keymap), (Some(ThemeChoice::Dark), Keymap::Vim));
        let system = parse(r#"{"window.autoDetectColorScheme": true, "workbench.colorTheme": "Dark+"}"#).unwrap();
        assert_eq!(system.theme, Some(ThemeChoice::System));
        assert!(parse(r#"{"editor.cursorSmoothCaretAnimation": "off"}"#).unwrap().theme.is_none());
        assert!(parse("[1, 2]").is_none());
        assert!(parse("not json").is_none());
    }

    #[test]
    fn custom_keys_with_a_match_come_over() {
        let text = r#"[
            // mine
            { "key": "ctrl+shift+p", "command": "workbench.action.quickOpen" },
            { "key": "ctrl+k ctrl+t", "command": "workbench.action.terminal.new", "when": "editorFocus" },
            { "key": "ctrl+[Backquote]", "command": "workbench.action.terminal.toggleTerminal" },
            { "key": "ctrl+e", "command": "some.extension.command" },
            { "key": "ctrl+p", "command": "-workbench.action.quickOpen" },
            { "key": "alt+p", "command": "workbench.action.quickOpen" },
        ]"#;
        let (taken, total) = custom_keys(text);
        assert_eq!(total, 5);
        assert_eq!(
            taken,
            vec![("dove::NewTerminal".to_string(), "ctrl-k ctrl-t".to_string()), ("dove::FileFinder".to_string(), "alt-p".to_string())]
        );
        assert_eq!(custom_keys("{}"), (Vec::new(), 0));
    }

    #[test]
    fn finds_and_imports_installed_vscode_extension_theme() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("dove-vscode-ext-{}-{nanos}", std::process::id()));
        let ext_dir = root.join("extensions").join("sample.my-theme-1.0.0");
        let themes_sub = ext_dir.join("themes");
        std::fs::create_dir_all(&themes_sub).unwrap();
        std::fs::write(
            ext_dir.join("package.json"),
            r#"{
                "name": "my-theme",
                "contributes": {
                    "themes": [
                        { "label": "Midnight Sample", "uiTheme": "vs-dark", "path": "./themes/midnight.json" }
                    ]
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            themes_sub.join("midnight.json"),
            r##"{
                "name": "Midnight Sample",
                "type": "dark",
                "colors": { "editor.background": "#10141e", "editor.foreground": "#d8dee9", "focusBorder": "#88c0d0" },
                "tokenColors": [
                    { "scope": "keyword", "settings": { "foreground": "#81a1c1" } }
                ]
            }"##,
        )
        .unwrap();

        let found = find_extension_theme(&root.join("extensions"), "Midnight Sample").expect("theme file found");
        assert!(found.ends_with("midnight.json"));

        let out_dir = root.join("dove-themes");
        let written = import_extension_theme_to_dir(&root.join("extensions"), "Midnight Sample", &out_dir).expect("imported");
        assert_eq!(written.len(), 1);
        let reg = dove_theme::ThemeRegistry::load(&out_dir);
        assert!(reg.get("midnight-sample").is_some());

        let _ = std::fs::remove_dir_all(&root);
    }
}
