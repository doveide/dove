//! Read VS Code's settings: its light or dark theme (or following the
//! system) and its keys (Vim's when the Vim extension is configured), for
//! Settings' import and the first launch's "Bring my settings".
//!
//! VS Code's `settings.json` is JSON with comments and trailing commas.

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
    serde_json::from_str(&strip_jsonc(text)).ok()
}

/// [`parse_value`] when it is an object.
pub fn parse_object(text: &str) -> Option<serde_json::Map<String, Value>> {
    match parse_value(text)? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Parse VS Code's `settings.json` text. `None` when it isn't a JSON object.
pub fn parse(text: &str) -> Option<Imported> {
    let value: Value = serde_json::from_str(&strip_jsonc(text)).ok()?;
    let settings = value.as_object()?;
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

/// Drop `//` and `/* */` comments and trailing commas outside strings.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut chars = text.char_indices().peekable();
    while let Some((ix, c)) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some((_, escaped)) = chars.next() {
                        out.push(escaped);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        let next = chars.peek().map(|(_, next)| *next);
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if next == Some('/') => {
                for (_, c) in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if next == Some('*') => {
                chars.next();
                let mut last = '\0';
                for (_, c) in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            // A comma whose next significant character closes the object
            // or array is a trailing comma.
            ',' if matches!(strip_leading_comments(&text[ix + 1..]).chars().next(), Some('}' | ']')) => {}
            _ => out.push(c),
        }
    }
    out
}

/// `text` without its leading whitespace and comments.
fn strip_leading_comments(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix("//") {
            text = rest.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(rest) = text.strip_prefix("/*") {
            text = rest.split_once("*/").map_or("", |(_, rest)| rest);
        } else {
            return text;
        }
    }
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
}
