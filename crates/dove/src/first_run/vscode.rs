//! Import VS Code's settings: its light or dark theme (or following the
//! system), smooth scrolling, the smooth caret, and its keys (Vim's when
//! the Vim extension is configured).
//!
//! Reads the user `settings.json` (`%APPDATA%\Code\User` on Windows), which
//! is JSON with comments and trailing commas. Nothing else is read.

use std::path::PathBuf;

use serde_json::Value;

use super::{keymap::Keymap, theme_choice::ThemeChoice};
use crate::settings::Settings;

/// VS Code's user `settings.json`, when VS Code has one.
pub fn settings_path() -> Option<PathBuf> {
    let path = dove_home::config_dir()?.join("Code").join("User").join("settings.json");
    path.is_file().then_some(path)
}

/// What dove takes from VS Code's settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Imported {
    pub theme: Option<ThemeChoice>,
    pub smooth_scroll: Option<bool>,
    pub smooth_caret: Option<bool>,
    pub keymap: Keymap,
}

impl Imported {
    /// Write what was imported into `settings`; returns what it covered, for
    /// the confirmation ("theme, smooth scrolling and VS Code keys").
    pub fn apply_to(&self, settings: &mut Settings) -> String {
        let mut parts = Vec::new();
        if let Some(theme) = self.theme {
            settings.theme = Some(theme.setting().to_string());
            parts.push("theme");
        }
        if let Some(smooth) = self.smooth_scroll {
            settings.smooth_scroll = smooth;
            parts.push("smooth scrolling");
        }
        if let Some(smooth) = self.smooth_caret {
            settings.smooth_caret = smooth;
            parts.push("caret");
        }
        settings.keymap = self.keymap;
        let keys = format!("{} keys", self.keymap.label());
        match parts.split_last() {
            None => keys,
            Some((last, [])) => format!("{last} and {keys}"),
            Some(_) => format!("{}, and {keys}", parts.join(", ")),
        }
    }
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
        settings.get("workbench.colorTheme").and_then(Value::as_str).map(|name| {
            if name.to_lowercase().contains("light") {
                ThemeChoice::Light
            } else {
                ThemeChoice::Dark
            }
        })
    };
    let smooth_caret = settings
        .get("editor.cursorSmoothCaretAnimation")
        .and_then(|value| match value {
            Value::String(mode) => Some(mode != "off"),
            Value::Bool(on) => Some(*on),
            _ => None,
        });
    let vim = settings.keys().any(|key| key.starts_with("vim."));
    Some(Imported {
        theme,
        smooth_scroll: settings.get("editor.smoothScrolling").and_then(Value::as_bool),
        smooth_caret,
        keymap: if vim { Keymap::Vim } else { Keymap::VsCode },
    })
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
        assert_eq!(
            imported,
            Imported {
                theme: Some(ThemeChoice::Light),
                smooth_scroll: Some(true),
                smooth_caret: Some(true),
                keymap: Keymap::VsCode,
            }
        );
    }

    #[test]
    fn dark_themes_system_appearance_and_vim() {
        let dark = parse(r#"{"workbench.colorTheme": "One Dark Pro", "vim.leader": "<space>"}"#).unwrap();
        assert_eq!((dark.theme, dark.keymap), (Some(ThemeChoice::Dark), Keymap::Vim));
        let system = parse(r#"{"window.autoDetectColorScheme": true, "workbench.colorTheme": "Dark+"}"#).unwrap();
        assert_eq!(system.theme, Some(ThemeChoice::System));
        let off = parse(r#"{"editor.cursorSmoothCaretAnimation": "off"}"#).unwrap();
        assert_eq!((off.theme, off.smooth_caret, off.smooth_scroll), (None, Some(false), None));
        assert!(parse("[1, 2]").is_none());
        assert!(parse("not json").is_none());
    }

    #[test]
    fn applying_says_what_it_covered() {
        let mut settings = Settings::default();
        let imported = Imported {
            theme: Some(ThemeChoice::System),
            smooth_scroll: Some(false),
            smooth_caret: None,
            keymap: Keymap::VsCode,
        };
        assert_eq!(imported.apply_to(&mut settings), "theme, smooth scrolling, and VS Code keys");
        assert_eq!(settings.theme.as_deref(), Some("System"));
        assert!(!settings.smooth_scroll);
        assert_eq!(settings.keymap, Keymap::VsCode);
        let keys_only = Imported { keymap: Keymap::Vim, ..Imported::default() };
        assert_eq!(keys_only.apply_to(&mut settings), "Vim keys");
        let one = Imported { smooth_caret: Some(true), ..Imported::default() };
        assert_eq!(one.apply_to(&mut settings), "caret and Dove keys");
    }
}
