//! Settings › Editor as the editor reads them: one snapshot of every
//! setting for a project (its own values over the user's), and the
//! indentation a file gets from them and its `.editorconfig`.

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{settings::store::get, shell::indent::Indent};

use super::editorconfig::{self, EditorConfigIndent};

/// Settings › Editor › Line numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LineNumbers {
    #[default]
    On,
    Relative,
    Off,
}

/// Settings › Editor › Show spaces and tabs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Whitespace {
    Never,
    #[default]
    InSelections,
    Always,
}

/// Every Settings › Editor value one editor needs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EditorPrefs {
    pub tab_size: usize,
    pub insert_spaces: bool,
    pub format_on_save: bool,
    pub close_brackets: bool,
    pub wrap: bool,
    pub line_numbers: LineNumbers,
    pub minimap: bool,
    pub indent_guides: bool,
    pub whitespace: Whitespace,
    pub git_gutter: bool,
    /// How long after the last keystroke the change markers update.
    pub gutter_delay_ms: u64,
    /// The markers update when the file is saved, not while typing.
    pub gutter_on_save: bool,
}

impl EditorPrefs {
    /// The values for a file of the project at `root`.
    pub fn read(root: Option<&Path>) -> Self {
        let mut line_numbers = match get::<String>("editor.line_numbers", root).as_str() {
            "relative" => LineNumbers::Relative,
            "off" => LineNumbers::Off,
            _ => LineNumbers::On,
        };
        if line_numbers == LineNumbers::On && crate::vim::settings::effective_relative_line_numbers() {
            line_numbers = LineNumbers::Relative;
        }
        let whitespace = match get::<String>("editor.whitespace", root).as_str() {
            "none" => Whitespace::Never,
            "all" => Whitespace::Always,
            _ => Whitespace::InSelections,
        };
        Self {
            tab_size: get::<usize>("editor.tab_size", root).clamp(1, 16),
            insert_spaces: get("editor.insert_spaces", root),
            format_on_save: get("editor.format_on_save", root),
            close_brackets: get("editor.close_brackets", root),
            wrap: get::<String>("editor.wrap", root) != "off",
            line_numbers,
            minimap: get("editor.minimap", root),
            indent_guides: get("editor.indent_guides", root),
            whitespace,
            git_gutter: get("editor.git_gutter", root),
            gutter_delay_ms: get::<u64>("editor.gutter_delay", root).min(2_000),
            gutter_on_save: get("editor.gutter_on_save", root),
        }
    }

    /// The indent a file without one of its own gets.
    pub fn indent(&self) -> Indent {
        Indent { tabs: !self.insert_spaces, size: self.tab_size }
    }
}

thread_local! {
    /// Each file's `.editorconfig` indentation and where it came from: read
    /// once, again after an `.editorconfig` is saved ([`forget_editorconfig`]).
    static EDITORCONFIG: RefCell<HashMap<PathBuf, (EditorConfigIndent, Option<PathBuf>)>> = Default::default();
}

/// What `.editorconfig` says of `file`'s indentation, and which file says it.
pub(crate) fn editorconfig_of(file: &Path) -> (EditorConfigIndent, Option<PathBuf>) {
    EDITORCONFIG.with(|cache| cache.borrow_mut().entry(file.to_path_buf()).or_insert_with(|| editorconfig::indent_for(file)).clone())
}

/// An `.editorconfig` (or a file moved) changed: read them again.
pub(crate) fn forget_editorconfig() {
    EDITORCONFIG.with(|cache| cache.borrow_mut().clear());
}

/// The indentation a file gets when nobody picked one in the status bar:
/// its `.editorconfig`'s, filled in from the settings; else what its text
/// uses (tabs as wide as the settings say); else the settings'.
pub(crate) fn indent(file: &Path, root: Option<&Path>, detected: Option<Indent>) -> Indent {
    let prefs = EditorPrefs::read(root);
    let (config, _) = editorconfig_of(file);
    if !config.is_empty() {
        let tabs = config.tabs.unwrap_or(!prefs.insert_spaces);
        return Indent { tabs, size: config.size.unwrap_or(prefs.tab_size) };
    }
    combine(detected, prefs.indent())
}

/// What a file's text uses, else `settings`; a file indented with tabs
/// shows them as wide as `settings` says.
fn combine(detected: Option<Indent>, settings: Indent) -> Indent {
    match detected {
        Some(Indent { tabs: true, .. }) => Indent { tabs: true, size: settings.size },
        Some(detected) => detected,
        None => settings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_with_no_indent_takes_the_settings() {
        let settings = Indent { tabs: false, size: 2 };
        assert_eq!(combine(None, settings), settings);
        // Spaces in the text win over the settings' size.
        assert_eq!(combine(Some(Indent { tabs: false, size: 4 }), settings), Indent { tabs: false, size: 4 });
        // Tabs in the text show as wide as the settings say.
        assert_eq!(combine(Some(Indent { tabs: true, size: 4 }), settings), Indent { tabs: true, size: 2 });
    }
}
