//! The `lsp` tool's text work, without a server: where a symbol named on a
//! line starts, what a server's edits make of a file, and the short forms
//! results are shown in.

use dove_lsp::{PositionEncoding, lsp_types as lsp};

/// How far from the given line a symbol is looked for when it isn't on it.
const NEARBY: usize = 5;
/// The longest line text shown beside a location.
const LINE_MAX: usize = 160;

/// A position the model named, resolved in a file's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    /// 0-based.
    pub line: usize,
    /// Byte offsets in the line: the symbol's start and end (equal without one).
    pub start: usize,
    pub end: usize,
    /// Said beside the result when the position isn't exactly what was asked.
    pub note: Option<String>,
}

impl Located {
    /// The server's position of the start.
    pub fn position(&self, text: &str, encoding: PositionEncoding) -> lsp::Position {
        let line = line_of(text, self.line);
        lsp::Position::new(self.line as u32, encoding.column_of_byte(line, self.start))
    }

    /// The server's range of the symbol (the whole line without one).
    pub fn range(&self, text: &str, encoding: PositionEncoding) -> lsp::Range {
        let line = line_of(text, self.line);
        let (start, end) = if self.end > self.start { (self.start, self.end) } else { (0, line.len()) };
        lsp::Range::new(
            lsp::Position::new(self.line as u32, encoding.column_of_byte(line, start)),
            lsp::Position::new(self.line as u32, encoding.column_of_byte(line, end)),
        )
    }
}

/// Line `row` (0-based) of `text`, without its line break; empty past the end.
pub fn line_of(text: &str, row: usize) -> &str {
    let line = text.split('\n').nth(row).unwrap_or_default();
    line.strip_suffix('\r').unwrap_or(line)
}

/// Resolve `line` (1-based) and `symbol` (a name written on it) or
/// `column` (1-based, in characters) in `text`. A symbol that isn't on the
/// line is looked for on the lines nearest it; `occurrence` (1-based) picks
/// among several on one line. Without either, the line's first word.
pub fn locate(
    text: &str,
    line: usize,
    symbol: Option<&str>,
    column: Option<usize>,
    occurrence: Option<usize>,
) -> Result<Located, String> {
    let lines: Vec<&str> = text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect();
    let count = if text.ends_with('\n') { lines.len() - 1 } else { lines.len() };
    if line == 0 || line > count.max(1) {
        return Err(format!("line {line} is out of range: the file has {count} lines"));
    }
    let row = line - 1;
    let symbol = symbol.map(str::trim).filter(|symbol| !symbol.is_empty());
    if let Some(symbol) = symbol {
        let nth = occurrence.unwrap_or(1).max(1);
        if let Some((start, end)) = find_symbol(lines[row], symbol, nth) {
            return Ok(Located { line: row, start, end, note: None });
        }
        for distance in 1..=NEARBY {
            for candidate in [row.checked_sub(distance), Some(row + distance)].into_iter().flatten() {
                if candidate < count
                    && let Some((start, end)) = find_symbol(lines[candidate], symbol, 1)
                {
                    return Ok(Located {
                        line: candidate,
                        start,
                        end,
                        note: Some(format!("`{symbol}` is on line {}, not {line}.", candidate + 1)),
                    });
                }
            }
        }
        return Err(format!(
            "`{symbol}` is not on line {line} (or within {NEARBY} lines of it). Line {line} is: {}",
            shorten(lines[row].trim())
        ));
    }
    let text_line = lines[row];
    if let Some(column) = column {
        let start = text_line.char_indices().nth(column.saturating_sub(1)).map_or(text_line.len(), |(byte, _)| byte);
        return Ok(Located { line: row, start, end: start, note: None });
    }
    let start = text_line.find(is_ident).unwrap_or_else(|| text_line.len() - text_line.trim_start().len());
    let end = text_line[start..].find(|c: char| !is_ident(c)).map_or(text_line.len(), |len| start + len);
    Ok(Located { line: row, start, end, note: None })
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// The byte span in `line` of the `nth` (1-based) whole-word `symbol`. A
/// path or member access (`Foo::new`, `self.count`) points at its last
/// name.
fn find_symbol(line: &str, symbol: &str, nth: usize) -> Option<(usize, usize)> {
    let mut seen = 0;
    let mut from = 0;
    while let Some(found) = line[from..].find(symbol) {
        let start = from + found;
        let end = start + symbol.len();
        let before = line[..start].chars().next_back();
        let after = line[end..].chars().next();
        let starts_word = !symbol.starts_with(is_ident) || before.is_none_or(|c| !is_ident(c));
        let ends_word = !symbol.ends_with(is_ident) || after.is_none_or(|c| !is_ident(c));
        if starts_word && ends_word {
            seen += 1;
            if seen == nth {
                // The last name in it.
                let tail = symbol.rfind(|c: char| !is_ident(c)).map_or(0, |at| at + symbol[at..].chars().next().map_or(1, char::len_utf8));
                return Some(if tail < symbol.len() { (start + tail, end) } else { (start, end) });
            }
        }
        from = start + symbol.chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// `text` cut to [`LINE_MAX`] characters.
pub fn shorten(text: &str) -> String {
    match text.char_indices().nth(LINE_MAX) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// The byte offset in `text` of a server's `position`.
pub fn offset_of(text: &str, position: lsp::Position, encoding: PositionEncoding) -> usize {
    let mut start = 0;
    for _ in 0..position.line {
        match text[start..].find('\n') {
            Some(at) => start += at + 1,
            None => return text.len(),
        }
    }
    let end = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let line = &text[start..end];
    let line = line.strip_suffix('\r').unwrap_or(line);
    start + encoding.byte_of_column(line, position.character)
}

/// `text` with a server's `edits` applied (all against `text`, as the
/// protocol has them). Inserts at one place keep their order.
pub fn apply_edits(text: &str, edits: &[lsp::TextEdit], encoding: PositionEncoding) -> Result<String, String> {
    let mut spans: Vec<(usize, usize, usize, &str)> = edits
        .iter()
        .enumerate()
        .map(|(ix, edit)| {
            let start = offset_of(text, edit.range.start, encoding);
            let end = offset_of(text, edit.range.end, encoding).max(start);
            (start, end, ix, edit.new_text.as_str())
        })
        .collect();
    spans.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
    if spans.windows(2).any(|pair| pair[0].0 < pair[1].0 && pair[1].0 < pair[0].1) {
        return Err("the server's edits overlap".into());
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, _, new_text) in spans {
        // An insert at the start of a replacement before it goes after it.
        let start = start.max(at);
        out.push_str(&text[at..start]);
        out.push_str(new_text);
        at = end.max(start);
    }
    out.push_str(&text[at..]);
    Ok(out)
}

/// The text of a hover, trimmed to `max` characters: markdown kept, blank
/// runs and rulers folded.
pub fn hover_text(contents: &lsp::HoverContents, max: usize) -> String {
    fn marked(string: &lsp::MarkedString) -> String {
        match string {
            lsp::MarkedString::String(text) => text.clone(),
            lsp::MarkedString::LanguageString(code) => format!("```{}\n{}\n```", code.language, code.value),
        }
    }
    let raw = match contents {
        lsp::HoverContents::Scalar(string) => marked(string),
        lsp::HoverContents::Array(strings) => strings.iter().map(marked).collect::<Vec<_>>().join("\n\n"),
        lsp::HoverContents::Markup(markup) => markup.value.clone(),
    };
    let mut out = String::new();
    let mut blank = false;
    for line in raw.lines() {
        let line = line.trim_end();
        if line.is_empty() || line == "---" || line == "___" {
            blank = !out.is_empty();
            continue;
        }
        if blank {
            out.push('\n');
            blank = false;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim_end();
    match out.char_indices().nth(max) {
        Some((at, _)) => format!("{}\n… (cut)", &out[..at]),
        None => out.to_owned(),
    }
}

pub fn symbol_kind(kind: lsp::SymbolKind) -> &'static str {
    match kind {
        lsp::SymbolKind::FILE => "file",
        lsp::SymbolKind::MODULE => "mod",
        lsp::SymbolKind::NAMESPACE => "namespace",
        lsp::SymbolKind::PACKAGE => "package",
        lsp::SymbolKind::CLASS => "class",
        lsp::SymbolKind::METHOD => "method",
        lsp::SymbolKind::PROPERTY => "property",
        lsp::SymbolKind::FIELD => "field",
        lsp::SymbolKind::CONSTRUCTOR => "constructor",
        lsp::SymbolKind::ENUM => "enum",
        lsp::SymbolKind::INTERFACE => "interface",
        lsp::SymbolKind::FUNCTION => "fn",
        lsp::SymbolKind::VARIABLE => "var",
        lsp::SymbolKind::CONSTANT => "const",
        lsp::SymbolKind::STRING => "string",
        lsp::SymbolKind::NUMBER => "number",
        lsp::SymbolKind::BOOLEAN => "bool",
        lsp::SymbolKind::ARRAY => "array",
        lsp::SymbolKind::OBJECT => "object",
        lsp::SymbolKind::KEY => "key",
        lsp::SymbolKind::NULL => "null",
        lsp::SymbolKind::ENUM_MEMBER => "variant",
        lsp::SymbolKind::STRUCT => "struct",
        lsp::SymbolKind::EVENT => "event",
        lsp::SymbolKind::OPERATOR => "operator",
        lsp::SymbolKind::TYPE_PARAMETER => "type-param",
        _ => "symbol",
    }
}

pub fn severity(severity: Option<lsp::DiagnosticSeverity>) -> &'static str {
    match severity {
        Some(lsp::DiagnosticSeverity::WARNING) => "warning",
        Some(lsp::DiagnosticSeverity::INFORMATION) => "info",
        Some(lsp::DiagnosticSeverity::HINT) => "hint",
        _ => "error",
    }
}

/// "error[E0308] mismatched types (rustc)": the first line of the message.
pub fn diagnostic_line(diagnostic: &lsp::Diagnostic) -> String {
    let mut out = severity(diagnostic.severity).to_owned();
    if let Some(code) = &diagnostic.code {
        let code = match code {
            lsp::NumberOrString::Number(number) => number.to_string(),
            lsp::NumberOrString::String(text) => text.clone(),
        };
        out.push_str(&format!("[{code}]"));
    }
    out.push(' ');
    let message = diagnostic.message.lines().next().unwrap_or_default().trim();
    out.push_str(&shorten(message));
    if let Some(source) = diagnostic.source.as_deref().filter(|source| !source.is_empty()) {
        out.push_str(&format!(" ({source})"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "fn main() {\n    let count = count_items(&items);\r\n    println!(\"{count}\");\n}\n";

    #[test]
    fn symbols_resolve_on_their_line_or_nearby() {
        let found = locate(TEXT, 2, Some("count_items"), None, None).unwrap();
        assert_eq!((found.line, found.start, found.end, found.note), (1, 16, 27, None));
        // Whole words: `count` is not the start of `count_items`.
        assert_eq!(locate(TEXT, 2, Some("count"), None, None).unwrap().start, 8);
        let second = locate(TEXT, 2, Some("count"), None, Some(2)).unwrap();
        assert_eq!(second.line, 2, "no second whole `count` on line 2: the nearest line's");
        // Off by one: found on the next line, with a note.
        let found = locate(TEXT, 1, Some("println"), None, None).unwrap();
        assert_eq!(found.line, 2);
        assert!(found.note.unwrap().contains("line 3"));
        // A path points at its last name.
        let found = locate("let x = Foo::new();", 1, Some("Foo::new"), None, None).unwrap();
        assert_eq!((found.start, found.end), (13, 16));
        assert!(locate(TEXT, 9, Some("x"), None, None).unwrap_err().contains("4 lines"));
        assert!(locate(TEXT, 2, Some("nothing"), None, None).unwrap_err().contains("let count"));
        // No symbol: the first word; a column counts characters.
        assert_eq!(locate(TEXT, 2, None, None, None).unwrap().start, 4);
        assert_eq!(locate("é x", 1, None, Some(3), None).unwrap().start, 3);
    }

    #[test]
    fn positions_count_in_the_servers_encoding() {
        let text = "let é = 1;\nlet b = é;\n";
        let found = locate(text, 2, Some("é"), None, None).unwrap();
        assert_eq!(found.position(text, PositionEncoding::Utf8), lsp::Position::new(1, 8));
        assert_eq!(found.position(text, PositionEncoding::Utf16), lsp::Position::new(1, 8));
        let found = locate(text, 2, Some("b"), None, None).unwrap();
        assert_eq!(found.range(text, PositionEncoding::Utf16), lsp::Range::new(lsp::Position::new(1, 4), lsp::Position::new(1, 5)));
    }

    #[test]
    fn edits_apply_last_first_and_keep_insert_order() {
        let text = "let a = 1;\r\nlet b = a + a;\n";
        let edit = |line, start, end, new: &str| {
            lsp::TextEdit::new(lsp::Range::new(lsp::Position::new(line, start), lsp::Position::new(line, end)), new.into())
        };
        let edits = [edit(0, 4, 5, "alpha"), edit(1, 8, 9, "alpha"), edit(1, 12, 13, "alpha"), edit(1, 0, 0, "// x\n"), edit(1, 0, 0, "// y\n")];
        assert_eq!(
            apply_edits(text, &edits, PositionEncoding::Utf16).unwrap(),
            "let alpha = 1;\r\n// x\n// y\nlet b = alpha + alpha;\n"
        );
        assert!(apply_edits(text, &[edit(0, 0, 5, ""), edit(0, 3, 6, "")], PositionEncoding::Utf8).is_err());
        // Past the end clamps.
        assert_eq!(apply_edits("ab", &[edit(3, 0, 0, "!")], PositionEncoding::Utf8).unwrap(), "ab!");
    }

    #[test]
    fn hovers_and_diagnostics_read_short() {
        let hover = lsp::HoverContents::Markup(lsp::MarkupContent {
            kind: lsp::MarkupKind::Markdown,
            value: "```rust\nfn f() -> u8\n```\n\n---\n\n\nDocs here.\n".into(),
        });
        assert_eq!(hover_text(&hover, 1000), "```rust\nfn f() -> u8\n```\n\nDocs here.");
        assert_eq!(hover_text(&hover, 5), "```ru\n… (cut)");
        let diagnostic = lsp::Diagnostic {
            severity: Some(lsp::DiagnosticSeverity::ERROR),
            code: Some(lsp::NumberOrString::String("E0308".into())),
            source: Some("rustc".into()),
            message: "mismatched types\nexpected u8".into(),
            ..Default::default()
        };
        assert_eq!(diagnostic_line(&diagnostic), "error[E0308] mismatched types (rustc)");
    }
}
