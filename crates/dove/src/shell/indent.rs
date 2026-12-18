//! The active file's indentation and language, as the status bar shows and
//! its popups change them: spaces or tabs and their size (detected from the
//! file until you pick one), converting the file's indentation, and the
//! language it is highlighted as (detected from its name until you pick
//! one).
//!
//! What you picked is kept per file for the session, so the status bar,
//! the popups and the editor agree whichever of them reads it.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use gpui_kit::component::input::TabSize;
use gpui_kit::*;

use crate::panes::{file::FilePanel, language_for, language_label};

/// How a file is indented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub tabs: bool,
    /// Columns per level (a tab's width with tabs).
    pub size: usize,
}

impl Default for Indent {
    fn default() -> Self {
        Self { tabs: false, size: 4 }
    }
}

impl Indent {
    /// "Spaces: 4" / "Tabs: 4", as the status bar prints it.
    pub fn label(self) -> String {
        format!("{}: {}", if self.tabs { "Tabs" } else { "Spaces" }, self.size)
    }
}

/// The sizes the indentation popup offers.
pub const SIZES: [usize; 3] = [2, 4, 8];

/// The indentation `text` uses: tabs when more indented lines start with a
/// tab than with spaces, else spaces at the step most lines go in by.
/// `None` when nothing in it is indented.
pub fn detect(text: &str) -> Option<Indent> {
    let (mut tab_lines, mut space_lines) = (0usize, 0usize);
    // How often each step between one line's indent and the next appears.
    let mut steps = [0usize; 9];
    let mut previous = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if line.starts_with('\t') {
            tab_lines += 1;
            continue;
        }
        let spaces = line.len() - line.trim_start_matches(' ').len();
        // Block comments' " * " continuation lines are no indent level.
        if line[spaces..].starts_with('*') {
            continue;
        }
        if spaces > 0 {
            space_lines += 1;
        }
        let step = spaces.abs_diff(previous);
        if (1..=8).contains(&step) {
            steps[step] += 1;
        }
        previous = spaces;
    }
    if tab_lines == 0 && space_lines == 0 {
        return None;
    }
    if tab_lines > space_lines {
        return Some(Indent { tabs: true, size: 4 });
    }
    // The most common step; ties go to the larger (2 and 4 both divide 8).
    let size = (2..=8).rev().max_by_key(|&step| steps[step]).filter(|&step| steps[step] > 0).unwrap_or(4);
    Some(Indent { tabs: false, size })
}

/// `text` with its leading tabs (`to_spaces`) or its leading runs of
/// `size` spaces turned into the other, keeping what is left over.
pub fn convert(text: &str, size: usize, to_spaces: bool) -> String {
    let size = size.max(1);
    let mut out = String::with_capacity(text.len());
    for (ix, line) in text.split('\n').enumerate() {
        if ix > 0 {
            out.push('\n');
        }
        let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
        let (indent, rest) = line.split_at(lead);
        // The indent's width in columns, tabs stopping at multiples of size.
        let columns = indent.chars().fold(0, |columns, c| if c == '\t' { (columns / size + 1) * size } else { columns + 1 });
        if to_spaces {
            out.extend(std::iter::repeat_n(' ', columns));
        } else {
            out.extend(std::iter::repeat_n('\t', columns / size));
            out.extend(std::iter::repeat_n(' ', columns % size));
        }
        out.push_str(rest);
    }
    out
}

/// A language the language picker offers: the editor's name for it and
/// the name people use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Language {
    pub id: &'static str,
    pub label: &'static str,
}

/// Every language the editor highlights, plus plain text.
pub const LANGUAGES: [&str; 18] = [
    "rust",
    "typescript",
    "tsx",
    "javascript",
    "python",
    "json",
    "toml",
    "markdown",
    "yaml",
    "bash",
    "css",
    "html",
    "make",
    "go",
    "c",
    "cpp",
    "cmake",
    "text",
];

pub fn language(id: &str) -> Language {
    let id = LANGUAGES.iter().copied().find(|known| *known == id).unwrap_or("text");
    Language { id, label: if id == "text" { "Plain text" } else { language_label(id) } }
}

/// A file name of `language`'s, for its file-type icon.
pub fn sample_name(language: &str) -> &'static str {
    match language {
        "rust" => "a.rs",
        "typescript" => "a.ts",
        "tsx" => "a.tsx",
        "javascript" => "a.js",
        "python" => "a.py",
        "json" => "a.json",
        "toml" => "a.toml",
        "markdown" => "a.md",
        "yaml" => "a.yaml",
        "bash" => "a.sh",
        "css" => "a.css",
        "html" => "a.html",
        "make" => "Makefile",
        "go" => "a.go",
        "c" => "a.c",
        "cpp" => "a.cpp",
        "cmake" => "CMakeLists.txt",
        _ => "",
    }
}

/// The languages the picker lists before you type: the detected one, the
/// project's own (most files first), then plain text.
pub fn suggested(detected: &str, files: &[String]) -> Vec<&'static str> {
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    for file in files {
        let language = language_for(Path::new(file));
        if language != "text" {
            *counts.entry(language).or_default() += 1;
        }
    }
    let mut project: Vec<(&'static str, usize)> = counts.into_iter().collect();
    project.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let detected = language(detected).id;
    let mut list = vec![detected];
    list.extend(project.into_iter().map(|(language, _)| language).filter(|language| *language != detected).take(5));
    if detected != "text" {
        list.push("text");
    }
    list
}

/// What you picked per file: its indentation, its language.
#[derive(Default)]
struct Picked {
    indent: HashMap<PathBuf, Indent>,
    language: HashMap<PathBuf, &'static str>,
}

impl Global for Picked {}

/// The indentation `file` uses: what you picked, else its `.editorconfig`'s,
/// else what its text uses, else Settings › Editor's (see
/// `panes::file::prefs::indent`).
pub fn indent_of(file: &FilePanel, cx: &App) -> Indent {
    if let Some(indent) = cx.try_global::<Picked>().and_then(|picked| picked.indent.get(file.path())) {
        return *indent;
    }
    let text = file.editor().read(cx).text();
    // Read again only when the text's length changed: the status bar asks
    // every frame.
    let detected = DETECTED.with(|detected| {
        let mut detected = detected.borrow_mut();
        let len = text.len();
        if let Some((known, indent)) = detected.get(file.path())
            && *known == len
        {
            return *indent;
        }
        // Sample only the leading 64 KiB so multi-megabyte files never allocate
        // or scan their entire text on the UI thread just to detect indent style.
        const INDENT_SAMPLE_BYTES: usize = 64 * 1024;
        let sample = if len <= INDENT_SAMPLE_BYTES {
            text.to_string()
        } else {
            let end = text.floor_char_boundary(INDENT_SAMPLE_BYTES);
            text.slice(0..end).to_string()
        };
        let indent = detect(&sample);
        detected.insert(file.path().to_path_buf(), (len, indent));
        indent
    });
    crate::panes::file::prefs::indent(file.path(), Some(&file.project_root(cx)), detected)
}

thread_local! {
    /// Each file's detected indentation, with the text length it was read at.
    static DETECTED: std::cell::RefCell<HashMap<PathBuf, (usize, Option<Indent>)>> = Default::default();
}

/// The language `file` is highlighted as.
pub fn language_of(file: &FilePanel, cx: &App) -> Language {
    let picked = cx.try_global::<Picked>().and_then(|picked| picked.language.get(file.path()).copied());
    language(picked.unwrap_or_else(|| language_for(file.path())))
}

/// Whether `file`'s language follows its name (auto-detect on).
pub fn language_detected(file: &FilePanel, cx: &App) -> bool {
    !cx.try_global::<Picked>().is_some_and(|picked| picked.language.contains_key(file.path()))
}

/// Indent `file` with `indent` from now on (`None`: as its text does).
pub fn set_indent(file: &Entity<FilePanel>, indent: Option<Indent>, cx: &mut App) {
    let path = file.read(cx).path().to_path_buf();
    match indent {
        Some(indent) => cx.default_global::<Picked>().indent.insert(path, indent),
        None => cx.default_global::<Picked>().indent.remove(&path),
    };
    apply_indent(file, cx);
}

/// Tell `file`'s editor the indentation it uses now.
pub fn apply_indent(file: &Entity<FilePanel>, cx: &mut App) {
    let indent = indent_of(file.read(cx), cx);
    let editor = file.read(cx).editor().clone();
    editor.update(cx, |editor, cx| editor.set_tab_size(TabSize { tab_size: indent.size, hard_tabs: indent.tabs }, cx));
    cx.refresh_windows();
}

/// Re-indent `file`'s text with spaces (or tabs), one undoable edit, and
/// indent with them from now on.
pub fn convert_file(file: &Entity<FilePanel>, to_spaces: bool, window: &mut Window, cx: &mut App) {
    let indent = indent_of(file.read(cx), cx);
    let editor = file.read(cx).editor().clone();
    let (line, col) = file.read(cx).cursor(cx);
    let text = editor.read(cx).value();
    let converted = convert(&text, indent.size, to_spaces);
    if converted != text.as_ref() {
        editor.update(cx, |editor, cx| editor.replace_all(converted, window, cx));
        file.update(cx, |file, cx| file.goto(line, col, window, cx));
    }
    set_indent(file, Some(Indent { tabs: !to_spaces, size: indent.size }), cx);
}

/// Highlight `file` as `language` (`None`: as its name says).
pub fn set_language(file: &Entity<FilePanel>, language: Option<&'static str>, cx: &mut App) {
    let path = file.read(cx).path().to_path_buf();
    let id = match language {
        Some(language) => {
            cx.default_global::<Picked>().language.insert(path.clone(), language);
            language
        }
        None => {
            cx.default_global::<Picked>().language.remove(&path);
            language_for(&path)
        }
    };
    let editor = file.read(cx).editor().clone();
    editor.update(cx, |editor, cx| editor.set_highlighter(id, cx));
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not gpui's `test` (the glob brings it): the standard one.
    use std::prelude::rust_2024::test;

    #[test]
    fn detects_the_step_most_lines_go_in_by() {
        let rust = "fn a() {\n    let x = 1;\n    if x {\n        y();\n    }\n}\n";
        assert_eq!(detect(rust), Some(Indent { tabs: false, size: 4 }));
        let yaml = "a:\n  b:\n    c: 1\n  d: 2\n";
        assert_eq!(detect(yaml), Some(Indent { tabs: false, size: 2 }));
        let go = "func a() {\n\tx := 1\n\tif x {\n\t\ty()\n\t}\n}\n";
        assert_eq!(detect(go), Some(Indent { tabs: true, size: 4 }));
        assert_eq!(detect("a\nb\n"), None);
    }

    #[test]
    fn block_comment_continuations_are_no_indent_level() {
        let c = "/*\n * one\n * two\n */\nint a() {\n    return 1;\n}\n";
        assert_eq!(detect(c), Some(Indent { tabs: false, size: 4 }));
    }

    #[test]
    fn converting_keeps_what_does_not_fill_a_level() {
        assert_eq!(convert("\tx\n\t\ty\n  z", 4, true), "    x\n        y\n  z");
        assert_eq!(convert("    x\n      y\nz", 4, false), "\tx\n\t  y\nz");
        // A tab after spaces stops at the next multiple of the size.
        assert_eq!(convert("  \tx", 4, true), "    x");
        // Only the leading run changes.
        assert_eq!(convert("\ta\tb", 2, true), "  a\tb");
    }

    #[test]
    fn the_picker_suggests_the_detected_then_the_projects_languages() {
        let files: Vec<String> =
            ["a.rs", "b.rs", "Cargo.toml", "README.md", "c.rs", "x.toml", "LICENSE"].iter().map(|f| f.to_string()).collect();
        assert_eq!(suggested("rust", &files), ["rust", "toml", "markdown", "text"]);
        assert_eq!(suggested("text", &files), ["text", "rust", "toml", "markdown"]);
        assert_eq!(language("text").label, "Plain text");
        assert_eq!(language("nope").id, "text");
    }
}
