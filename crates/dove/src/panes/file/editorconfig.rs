//! `.editorconfig`: the indentation a project's EditorConfig files give a
//! file (`indent_style`, `indent_size`, `tab_width`) and what saving tidies
//! (`trim_trailing_whitespace`, `insert_final_newline`), read the way the
//! EditorConfig spec says: every `.editorconfig` from the file's folder up
//! to the one that says `root = true`, nearer files and later sections
//! winning.

use std::path::{Path, PathBuf};

/// The indentation `.editorconfig` sets for one file. A field is `None`
/// where no section matching the file says it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditorConfigIndent {
    /// `indent_style = tab` (true) or `space` (false).
    pub tabs: Option<bool>,
    /// Columns per indent level (`indent_size`, or `tab_width` with tabs).
    pub size: Option<usize>,
}

impl EditorConfigIndent {
    pub fn is_empty(&self) -> bool {
        self.tabs.is_none() && self.size.is_none()
    }
}

/// Every `.editorconfig` from `file`'s folder up to the root one, with its
/// folder, the nearest first.
fn configs_above(file: &Path) -> Vec<(PathBuf, String)> {
    let mut configs = Vec::new();
    let mut dir = file.parent();
    while let Some(folder) = dir {
        let candidate = folder.join(".editorconfig");
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            let root = is_root(&text);
            configs.push((folder.to_path_buf(), text));
            if root {
                break;
            }
        }
        dir = folder.parent();
    }
    configs
}

/// What every `.editorconfig` above `file` says of tidying it on save:
/// (`trim_trailing_whitespace`, `insert_final_newline`), `None` where
/// nothing says.
pub(crate) fn tidy_for(file: &Path) -> (Option<bool>, Option<bool>) {
    let (mut trim, mut newline) = (None, None);
    for (folder, text) in configs_above(file).iter().rev() {
        let Ok(relative) = file.strip_prefix(folder) else { continue };
        let relative = relative.to_string_lossy().replace('\\', "/");
        let mut matching = false;
        for line in text.lines().map(str::trim) {
            if let Some(section) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
                matching = section_matches(section, &relative);
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|_| matching && !line.starts_with(['#', ';'])) else { continue };
            let value = match value.trim().to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "trim_trailing_whitespace" => trim = value,
                "insert_final_newline" => newline = value,
                _ => {}
            }
        }
    }
    (trim, newline)
}

/// What every `.editorconfig` above `file` says of its indentation, and
/// the nearest file that says anything of it.
pub(crate) fn indent_for(file: &Path) -> (EditorConfigIndent, Option<PathBuf>) {
    let configs = configs_above(file);
    let mut style: Option<bool> = None;
    let mut indent_size: Option<IndentSize> = None;
    let mut tab_width: Option<usize> = None;
    let mut source = None;
    // The farthest first, so nearer files override.
    for (folder, text) in configs.iter().rev() {
        let Ok(relative) = file.strip_prefix(folder) else { continue };
        let relative = relative.to_string_lossy().replace('\\', "/");
        let said = apply(text, &relative, &mut style, &mut indent_size, &mut tab_width);
        if said {
            source = Some(folder.join(".editorconfig"));
        }
    }
    (resolve(style, indent_size, tab_width), source)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndentSize {
    Columns(usize),
    /// `indent_size = tab`: as wide as a tab.
    Tab,
}

fn resolve(style: Option<bool>, indent_size: Option<IndentSize>, tab_width: Option<usize>) -> EditorConfigIndent {
    let size = match indent_size {
        Some(IndentSize::Columns(columns)) => Some(columns),
        Some(IndentSize::Tab) => tab_width,
        // The spec: with tabs and no indent_size, tab_width is the size.
        None => tab_width.filter(|_| style == Some(true)),
    };
    EditorConfigIndent { tabs: style, size }
}

/// Whether the file's preamble says `root = true`.
fn is_root(text: &str) -> bool {
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            return false;
        }
        if let Some((key, value)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("root")
        {
            return value.trim().eq_ignore_ascii_case("true");
        }
    }
    false
}

/// A size in columns, as Settings › Editor allows them: 1 to 16.
fn columns(value: &str) -> Option<usize> {
    value.parse::<usize>().ok().filter(|n| *n > 0).map(|n| n.min(16))
}

/// Apply the sections of `text` that match `relative` (a path relative to
/// the file's folder, with `/`). Returns whether any indentation was said.
fn apply(
    text: &str,
    relative: &str,
    style: &mut Option<bool>,
    indent_size: &mut Option<IndentSize>,
    tab_width: &mut Option<usize>,
) -> bool {
    let mut matching = false;
    let mut said = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            matching = section_matches(section, relative);
            continue;
        }
        if !matching {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().to_ascii_lowercase();
        match key.trim().to_ascii_lowercase().as_str() {
            "indent_style" => {
                *style = match value.as_str() {
                    "tab" => Some(true),
                    "space" => Some(false),
                    _ => None,
                };
                said = true;
            }
            "indent_size" => {
                *indent_size = match value.as_str() {
                    "tab" => Some(IndentSize::Tab),
                    number => columns(number).map(IndentSize::Columns),
                };
                said = true;
            }
            "tab_width" => {
                *tab_width = columns(&value);
                said = true;
            }
            _ => {}
        }
    }
    said
}

/// Whether a section's glob matches `relative`. A glob without a `/`
/// matches the file name in any folder; with one, the path from the
/// `.editorconfig`'s folder.
fn section_matches(glob: &str, relative: &str) -> bool {
    let glob = glob.trim();
    if glob.contains('/') {
        let glob = glob.strip_prefix('/').unwrap_or(glob);
        expand_braces(glob).iter().any(|glob| glob_matches(glob.as_bytes(), relative.as_bytes()))
    } else {
        let name = relative.rsplit('/').next().unwrap_or(relative);
        expand_braces(glob).iter().any(|glob| glob_matches(glob.as_bytes(), name.as_bytes()))
    }
}

/// `{a,b}` alternatives spelled out (nested ones too).
fn expand_braces(glob: &str) -> Vec<String> {
    let Some(open) = glob.find('{') else {
        return vec![glob.to_string()];
    };
    let mut depth = 0;
    let mut close = None;
    for (ix, c) in glob[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + ix);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return vec![glob.to_string()];
    };
    let inner = &glob[open + 1..close];
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (ix, c) in inner.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[start..ix]);
                start = ix + 1;
            }
            _ => {}
        }
    }
    parts.push(&inner[start..]);
    if parts.len() == 1 {
        // `{single}` is literal braces in the spec.
        return expand_braces(&glob[close + 1..]).into_iter().map(|rest| format!("{}{{{}}}{rest}", &glob[..open], inner)).collect();
    }
    let mut out = Vec::new();
    for part in parts {
        out.extend(expand_braces(&format!("{}{part}{}", &glob[..open], &glob[close + 1..])));
    }
    out
}

/// `*` (not `/`), `**` (anything), `?`, `[abc]` / `[!abc]`.
fn glob_matches(glob: &[u8], text: &[u8]) -> bool {
    match glob.first() {
        None => text.is_empty(),
        Some(b'*') if glob.get(1) == Some(&b'*') => {
            let rest = &glob[2..];
            (0..=text.len()).any(|skip| glob_matches(rest, &text[skip..]))
        }
        Some(b'*') => {
            let rest = &glob[1..];
            for skip in 0..=text.len() {
                if glob_matches(rest, &text[skip..]) {
                    return true;
                }
                if text.get(skip) == Some(&b'/') {
                    break;
                }
            }
            false
        }
        Some(b'?') => text.first().is_some_and(|c| *c != b'/') && glob_matches(&glob[1..], &text[1..]),
        Some(b'[') => {
            let Some(end) = glob.iter().skip(1).position(|c| *c == b']').map(|ix| ix + 1) else {
                return text.first() == Some(&b'[') && glob_matches(&glob[1..], &text[1..]);
            };
            let Some(&c) = text.first() else { return false };
            let set = &glob[1..end];
            let (negated, set) = match set.first() {
                Some(b'!') => (true, &set[1..]),
                _ => (false, set),
            };
            let mut found = false;
            let mut ix = 0;
            while ix < set.len() {
                if ix + 2 < set.len() && set[ix + 1] == b'-' {
                    found |= (set[ix]..=set[ix + 2]).contains(&c);
                    ix += 3;
                } else {
                    found |= set[ix] == c;
                    ix += 1;
                }
            }
            found != negated && glob_matches(&glob[end + 1..], &text[1..])
        }
        Some(b'\\') if glob.len() > 1 => text.first() == Some(&glob[1]) && glob_matches(&glob[2..], &text[1..]),
        Some(c) => text.first() == Some(c) && glob_matches(&glob[1..], &text[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_as_editorconfig_says() {
        assert!(section_matches("*", "src/a.rs"));
        assert!(section_matches("*.rs", "src/deep/a.rs"));
        assert!(!section_matches("*.rs", "src/a.rsx"));
        assert!(section_matches("*.{js,ts}", "web/app.ts"));
        assert!(section_matches("Makefile", "sub/Makefile"));
        assert!(section_matches("src/**.rs", "src/a/b.rs"));
        assert!(!section_matches("src/*.rs", "src/a/b.rs"));
        assert!(section_matches("/docs/*.md", "docs/a.md"));
        assert!(section_matches("[Mm]akefile", "makefile"));
        assert!(!section_matches("[!M]akefile", "Makefile"));
    }

    #[test]
    fn later_sections_and_nearer_files_win() {
        let (mut style, mut size, mut width) = (None, None, None);
        let text = "root = true\n[*]\nindent_style = space\nindent_size = 4\n\n[*.go]\nindent_style = tab\n";
        assert!(apply(text, "main.go", &mut style, &mut size, &mut width));
        assert_eq!(resolve(style, size, width), EditorConfigIndent { tabs: Some(true), size: Some(4) });
        let near = "[*.go]\nindent_size = tab\ntab_width = 8\n";
        apply(near, "main.go", &mut style, &mut size, &mut width);
        assert_eq!(resolve(style, size, width), EditorConfigIndent { tabs: Some(true), size: Some(8) });
    }

    #[test]
    fn tabs_without_a_size_take_the_tab_width() {
        assert_eq!(resolve(Some(true), None, Some(2)), EditorConfigIndent { tabs: Some(true), size: Some(2) });
        assert_eq!(resolve(Some(false), None, Some(2)), EditorConfigIndent { tabs: Some(false), size: None });
    }

    #[test]
    fn the_root_is_said_before_any_section() {
        assert!(is_root("# top\nroot = true\n[*]\n"));
        assert!(!is_root("[*]\nroot = true\n"));
    }

    #[test]
    fn files_are_read_up_to_the_root() {
        let dir = std::env::temp_dir().join(format!("dove-editorconfig-{}", std::process::id()));
        let sub = dir.join("project").join("web");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.join(".editorconfig"), "[*]\nindent_size = 8\n").unwrap();
        std::fs::write(dir.join("project").join(".editorconfig"), "root = true\n[*]\nindent_style = space\nindent_size = 4\n").unwrap();
        std::fs::write(sub.join(".editorconfig"), "[*.ts]\nindent_size = 2\n").unwrap();
        let (indent, source) = indent_for(&sub.join("app.ts"));
        assert_eq!(indent, EditorConfigIndent { tabs: Some(false), size: Some(2) });
        assert_eq!(source, Some(sub.join(".editorconfig")));
        let (indent, _) = indent_for(&dir.join("project").join("lib.rs"));
        assert_eq!(indent.size, Some(4), "the file above the root is not read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_tidies_as_the_editorconfig_says() {
        let dir = std::env::temp_dir().join(format!("dove-editorconfig-tidy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config =
            "root = true\n[*]\ntrim_trailing_whitespace = true\ninsert_final_newline = true\n[*.md]\ntrim_trailing_whitespace = false\n";
        std::fs::write(dir.join(".editorconfig"), config).unwrap();
        assert_eq!(tidy_for(&dir.join("notes.md")), (Some(false), Some(true)));
        assert_eq!(tidy_for(&dir.join("main.rs")), (Some(true), Some(true)));
        std::fs::write(dir.join(".editorconfig"), "root = true\n[*.rs]\nindent_size = 4\n").unwrap();
        assert_eq!(tidy_for(&dir.join("main.rs")), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sizes_past_what_settings_allow_are_held_to_sixteen() {
        let (mut style, mut size, mut width) = (None, None, None);
        apply(
            "[*]\nindent_style = space\nindent_size = 18446744073709551615\ntab_width = 4000000000\n",
            "a.rs",
            &mut style,
            &mut size,
            &mut width,
        );
        assert_eq!(resolve(style, size, width).size, Some(16));
        assert_eq!(width, Some(16));
    }
}
