//! The Types document's logic, without a window: the editor's text from
//! the stored definitions, the declarations the text holds and the field
//! the caret is on, which functions a type changes, and the Preview's rows
//! (a function read without and with types).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

#[cfg(test)]
use dove_binary::wire::define_types::Definitions;
use dove_binary::wire::{
    define_types::{Definition, Layout},
    types::{TypeKind, TypeRow},
};
use dove_diff::{Diff, DiffOptions};

/// The editor's text: every definition of yours, each after the ones it
/// uses, as C with the engine's offset comments taken out and the fields'
/// names lined up.
pub fn editor_text(definitions: &[Definition]) -> String {
    let order = dependency_order(definitions);
    order.into_iter().map(|ix| tidy(&definitions[ix])).collect::<Vec<_>>().join("\n\n")
}

/// The indices of `definitions`, each after the definitions it uses (in
/// their given order otherwise). A cycle (pointers to each other) keeps the
/// given order where it closes.
fn dependency_order(definitions: &[Definition]) -> Vec<usize> {
    let names: HashMap<&str, usize> = definitions.iter().enumerate().map(|(ix, def)| (def.layout.name.as_str(), ix)).collect();
    let uses: Vec<Vec<usize>> = definitions
        .iter()
        .enumerate()
        .map(|(ix, def)| {
            let mut types: Vec<&str> = def.layout.fields.iter().map(|field| field.ty.as_str()).collect();
            types.extend(def.layout.target.as_deref());
            let mut used: Vec<usize> = types
                .iter()
                .flat_map(|ty| identifiers(ty))
                .filter_map(|word| names.get(word).copied())
                .filter(|&other| other != ix)
                .collect();
            used.dedup();
            used
        })
        .collect();
    let mut placed = vec![false; definitions.len()];
    let mut visiting = vec![false; definitions.len()];
    let mut out = Vec::with_capacity(definitions.len());
    fn visit(ix: usize, uses: &[Vec<usize>], placed: &mut [bool], visiting: &mut [bool], out: &mut Vec<usize>) {
        if placed[ix] || visiting[ix] {
            return;
        }
        visiting[ix] = true;
        for &used in &uses[ix] {
            visit(used, uses, placed, visiting, out);
        }
        visiting[ix] = false;
        placed[ix] = true;
        out.push(ix);
    }
    for ix in 0..definitions.len() {
        visit(ix, &uses, &mut placed, &mut visiting, &mut out);
    }
    out
}

/// The C identifiers in `text`, in order.
pub fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_'))
}

/// A definition's C as the editor shows it.
fn tidy(definition: &Definition) -> String {
    let lines: Vec<String> = definition.decl.lines().map(|line| strip_engine_comment(line).to_owned()).collect();
    let lines = match definition.layout.kind {
        TypeKind::Struct | TypeKind::Union => align_fields(lines, &definition.layout),
        TypeKind::Enum => align_enumerators(lines),
        _ => lines,
    };
    lines.join("\n")
}

/// A line without the comment the engine adds after a field or a
/// definition (`// 0x8`, `// 0x0 bits 0..2`, `// size 0x18, align 8`).
fn strip_engine_comment(line: &str) -> &str {
    match line.rfind("//") {
        Some(at) if matches!(line[at + 2..].trim_start().split(' ').next(), Some(word) if word.starts_with("0x") || word == "size") => {
            line[..at].trim_end()
        }
        _ => line,
    }
}

/// Struct fields with their names in one column: `HANDLE   file;`.
fn align_fields(lines: Vec<String>, layout: &Layout) -> Vec<String> {
    // Each field's line split into its type and the rest, where the type
    // is a plain one (no function pointer).
    let split = |line: &str| -> Option<(String, String)> {
        let body = line.strip_prefix("    ")?;
        if body.starts_with(' ') || body.contains('(') {
            return None;
        }
        layout.fields.iter().find_map(|field| {
            let base = field.ty.split('[').next().unwrap_or(&field.ty).trim_end().trim_end_matches('*').trim_end();
            let rest = body.strip_prefix(base)?.strip_prefix(' ')?;
            identifiers(rest).any(|word| word == field.name).then(|| (base.to_owned(), rest.trim_start().to_owned()))
        })
    };
    let pieces: Vec<Option<(String, String)>> = lines.iter().map(|line| split(line)).collect();
    let width = pieces.iter().flatten().map(|(ty, _)| ty.len()).max().unwrap_or(0);
    lines.into_iter().zip(pieces).map(|(line, piece)| piece.map_or(line, |(ty, rest)| format!("    {ty:width$} {rest}"))).collect()
}

/// Enumerators with their values in one column: `A     = 0,`.
fn align_enumerators(lines: Vec<String>) -> Vec<String> {
    let split = |line: &str| -> Option<(String, String)> {
        let body = line.strip_prefix("    ")?;
        let (name, value) = body.split_once('=')?;
        Some((name.trim().to_owned(), value.trim().to_owned()))
    };
    let pieces: Vec<Option<(String, String)>> = lines.iter().map(|line| split(line)).collect();
    let width = pieces.iter().flatten().map(|(name, _)| name.len()).max().unwrap_or(0);
    lines.into_iter().zip(pieces).map(|(line, piece)| piece.map_or(line, |(name, value)| format!("    {name:width$} = {value}"))).collect()
}

/// One top-level declaration of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The name its layout goes by: the tag (`struct S`), else the typedef's.
    pub name: String,
    /// Its lines (0-based).
    pub lines: Range<usize>,
}

/// The declarations in `text`, in order. Comments and preprocessor lines
/// (`#pragma pack`) are no declaration.
pub fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start: Option<usize> = None;
    let mut piece = String::new();
    let mut in_block_comment = false;
    for (line_ix, line) in text.lines().enumerate() {
        let mut chars = line.char_indices().peekable();
        if !in_block_comment && depth == 0 && start.is_none() && line.trim_start().starts_with('#') {
            continue;
        }
        while let Some((_, c)) = chars.next() {
            if in_block_comment {
                if c == '*' && chars.peek().is_some_and(|(_, next)| *next == '/') {
                    chars.next();
                    in_block_comment = false;
                }
                continue;
            }
            match c {
                '/' if chars.peek().is_some_and(|(_, next)| *next == '/') => break,
                '/' if chars.peek().is_some_and(|(_, next)| *next == '*') => {
                    chars.next();
                    in_block_comment = true;
                    continue;
                }
                c if c.is_whitespace() => {
                    if start.is_some() {
                        piece.push(' ');
                    }
                    continue;
                }
                _ => {}
            }
            if start.is_none() {
                start = Some(line_ix);
            }
            match c {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                ';' if depth == 0 => {
                    if let (Some(from), Some(name)) = (start.take(), declared_name(&piece)) {
                        out.push(Block { name, lines: from..line_ix + 1 });
                    }
                    piece.clear();
                    continue;
                }
                _ => {}
            }
            if depth == 0 || (depth == 1 && c == '{') {
                piece.push(c);
            }
        }
        if start.is_some() {
            piece.push(' ');
        }
    }
    out
}

/// The name a declaration's text (its top level only) declares.
fn declared_name(piece: &str) -> Option<String> {
    let words: Vec<&str> = identifiers(piece).collect();
    let tag = words.windows(2).find(|pair| matches!(pair[0], "struct" | "union" | "enum")).map(|pair| pair[1]);
    let braces = piece.contains('{');
    if braces && let Some(tag) = tag {
        return Some(tag.to_owned());
    }
    if let Some(at) = piece.find("(*") {
        return identifiers(&piece[at..]).next().map(str::to_owned);
    }
    let before_array = piece.split('[').next().unwrap_or(piece);
    identifiers(before_array)
        .last()
        .filter(|word| !matches!(*word, "struct" | "union" | "enum"))
        .map(str::to_owned)
        .or(tag.map(str::to_owned))
}

/// The declaration holding line `line`.
pub fn block_at(blocks: &[Block], line: usize) -> Option<&Block> {
    blocks.iter().find(|block| block.lines.contains(&line))
}

/// The field or enumerator of `layout` that `line` of the text declares.
pub fn member_at(layout: &Layout, line: &str) -> Option<usize> {
    let code = line.split("//").next().unwrap_or(line);
    let words: Vec<&str> = identifiers(code).collect();
    let names: Vec<&str> = if layout.kind == TypeKind::Enum {
        layout.enumerators.iter().map(|(name, _)| name.as_str()).collect()
    } else {
        layout.fields.iter().map(|field| field.name.as_str()).collect()
    };
    words.iter().rev().find_map(|word| names.iter().position(|name| name == word))
}

/// The applied types (signatures and parameter or local types) whose C
/// names `name`, as the functions they change, in the listing's order.
pub fn functions_using(rows: &[TypeRow], name: &str) -> Vec<u64> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter(|row| matches!(row.kind, TypeKind::Signature | TypeKind::Variable))
        .filter(|row| [row.decl.as_deref(), row.ty.as_deref()].into_iter().flatten().any(|c| identifiers(c).any(|word| word == name)))
        .filter_map(|row| row.address)
        .filter(|address| seen.insert(*address))
        .collect()
}

/// What a row of the Preview is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A line as it read without the types.
    Was,
    /// A line as it reads with them.
    Now,
    /// A line the types leave alone, around a change.
    Same,
}

/// One row of the Preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreviewRow {
    pub kind: RowKind,
    /// The line's index in its text: the old one for `Was`, the new one
    /// otherwise.
    pub line: usize,
}

/// The rows showing how `new` differs from `old` (lines of one function's
/// C without and with types), with `context` unchanged lines around each
/// change, and how many lines change.
pub fn preview_rows<S: AsRef<str>>(old: &[S], new: &[S], context: usize) -> (Vec<PreviewRow>, usize) {
    let join = |lines: &[S]| lines.iter().map(AsRef::as_ref).collect::<Vec<_>>().join("\n");
    let diff = Diff::new(&join(old), &join(new), &DiffOptions::default());
    let mut rows = Vec::new();
    let mut changed = 0;
    // Unchanged new lines shown so far end here.
    let mut shown_to = 0usize;
    let blocks = diff.blocks();
    for (ix, block) in blocks.iter().enumerate() {
        changed += block.old.len().max(block.new.len());
        let before = block.new.start.saturating_sub(context).max(shown_to);
        rows.extend((before..block.new.start).map(|line| PreviewRow { kind: RowKind::Same, line }));
        rows.extend(block.old.clone().filter(|line| *line < old.len()).map(|line| PreviewRow { kind: RowKind::Was, line }));
        rows.extend(block.new.clone().filter(|line| *line < new.len()).map(|line| PreviewRow { kind: RowKind::Now, line }));
        let next = blocks.get(ix + 1).map_or(new.len(), |next| next.new.start);
        let after = (block.new.end + context).min(next).min(new.len());
        rows.extend((block.new.end..after).map(|line| PreviewRow { kind: RowKind::Same, line }));
        shown_to = after;
    }
    (rows, changed)
}

/// "2 lines change".
pub fn changes_label(changed: usize) -> String {
    match changed {
        0 => "No lines change".to_owned(),
        1 => "1 line changes".to_owned(),
        n => format!("{n} lines change"),
    }
}

/// A colour class of C in the Preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CClass {
    Keyword,
    Type,
    Function,
    Number,
    String,
    Comment,
}

const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "default",
    "break",
    "continue",
    "return",
    "goto",
    "sizeof",
    "struct",
    "union",
    "enum",
    "typedef",
    "const",
    "volatile",
    "static",
    "extern",
    "__stdcall",
    "__cdecl",
    "__fastcall",
    "__thiscall",
];

const BUILTIN_TYPES: &[&str] =
    &["void", "char", "short", "int", "long", "unsigned", "signed", "float", "double", "bool", "_Bool", "wchar_t", "size_t"];

/// The coloured pieces of a line of C (byte ranges): keywords, types
/// (built-in, `*_t`, after `struct`/`union`/`enum`, or one of `types`),
/// called functions, numbers, strings and comments. The rest is plain.
pub fn c_spans(line: &str, types: &HashSet<String>) -> Vec<(Range<usize>, CClass)> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    let mut tag_next = false;
    while at < bytes.len() {
        let c = bytes[at];
        if c == b'/' && bytes.get(at + 1) == Some(&b'/') {
            out.push((at..bytes.len(), CClass::Comment));
            break;
        }
        if c == b'/' && bytes.get(at + 1) == Some(&b'*') {
            let end = line[at + 2..].find("*/").map_or(bytes.len(), |end| at + 2 + end + 2);
            out.push((at..end, CClass::Comment));
            at = end;
            continue;
        }
        if c == b'"' || c == b'\'' {
            let mut end = at + 1;
            while end < bytes.len() && bytes[end] != c {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = (end + 1).min(bytes.len());
            out.push((at..end, CClass::String));
            at = end;
            continue;
        }
        if c.is_ascii_digit() {
            let mut end = at;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            out.push((at..end, CClass::Number));
            at = end;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let mut end = at;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let word = &line[at..end];
            let called = line[end..].trim_start().starts_with('(');
            let class = if KEYWORDS.contains(&word) {
                Some(CClass::Keyword)
            } else if tag_next || BUILTIN_TYPES.contains(&word) || word.ends_with("_t") || types.contains(word) {
                Some(CClass::Type)
            } else if called {
                Some(CClass::Function)
            } else {
                None
            };
            tag_next = matches!(word, "struct" | "union" | "enum");
            if let Some(class) = class {
                out.push((at..end, class));
            }
            at = end;
            continue;
        }
        at += line[at..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// "536 bytes", "1 byte".
pub fn bytes_label(size: u64) -> String {
    if size == 1 { "1 byte".to_owned() } else { format!("{size} bytes") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::prelude::rust_2024::test;

    fn stored() -> Vec<Definition> {
        // `types detail:full` rows as a store answers them (hand-written),
        // sorted by name: the struct before the enum it uses.
        Definitions::parse(&json!({"status": "complete", "rows": [
            {"kind": "struct", "key": "FILE_STATE", "source": "declared", "by": "agent",
             "decl": "struct FILE_STATE {\n    HANDLE file; // 0x0\n    enum ENCODING encoding; // 0x8\n    uint32_t line_ending; // 0xc\n    wchar_t path[260]; // 0x10\n    char *name; // 0x218\n    int (*cb)(int); // 0x220\n}; // size 0x228, align 8",
             "definition": {"kind": "struct", "name": "FILE_STATE", "size": 552, "fields": [
                {"name": "file", "offset": 0, "size": 8, "type": "HANDLE"},
                {"name": "encoding", "offset": 8, "size": 4, "type": "enum ENCODING"},
                {"name": "line_ending", "offset": 12, "size": 4, "type": "uint32_t"},
                {"name": "path", "offset": 16, "size": 520, "type": "wchar_t [260]"},
                {"name": "name", "offset": 536, "size": 8, "type": "char *"},
                {"name": "cb", "offset": 544, "size": 8, "type": "int (*)(int)"}]}},
            {"kind": "enum", "key": "ENCODING", "source": "declared",
             "decl": "enum ENCODING : uint32_t {\n    ENCODING_ANSI = 0,\n    ENCODING_UTF16_LE = 1,\n}; // size 0x4",
             "definition": {"kind": "enum", "name": "ENCODING", "size": 4, "enumerators": [["ENCODING_ANSI", 0], ["ENCODING_UTF16_LE", 1]]}},
        ]}))
        .unwrap()
        .rows
    }

    #[test]
    fn the_text_puts_used_types_first_and_lines_names_up() {
        let text = editor_text(&stored());
        assert_eq!(
            text,
            "enum ENCODING : uint32_t {\n    ENCODING_ANSI     = 0,\n    ENCODING_UTF16_LE = 1,\n};\n\n\
             struct FILE_STATE {\n    HANDLE        file;\n    enum ENCODING encoding;\n    uint32_t      line_ending;\n    wchar_t       path[260];\n    char          *name;\n    int (*cb)(int);\n};"
        );
    }

    #[test]
    fn blocks_name_each_declaration_and_its_lines() {
        let text = "#pragma pack(1)\nenum E : uint32_t {\n  A = 0, // first\n};\n\n/* a {comment} */\nstruct S {\n  struct { int x; } inner;\n};\ntypedef struct S *PS;\ntypedef int (*CB)(int a);\ntypedef struct { int y; } ANON;\nint broken";
        let found = blocks(text);
        let named: Vec<(&str, Range<usize>)> = found.iter().map(|block| (block.name.as_str(), block.lines.clone())).collect();
        assert_eq!(named, [("E", 1..4), ("S", 6..9), ("PS", 9..10), ("CB", 10..11), ("ANON", 11..12)]);
        assert_eq!(block_at(&found, 7).map(|block| block.name.as_str()), Some("S"));
        assert_eq!(block_at(&found, 4), None, "a blank line is in no declaration");
    }

    #[test]
    fn the_caret_line_names_its_member() {
        let defs = stored();
        let state = &defs[0].layout;
        assert_eq!(member_at(state, "    enum ENCODING encoding;"), Some(1));
        assert_eq!(member_at(state, "    wchar_t       path[260]; // the file"), Some(3));
        assert_eq!(member_at(state, "struct FILE_STATE {"), None);
        assert_eq!(member_at(&defs[1].layout, "    ENCODING_UTF16_LE = 1,"), Some(1));
    }

    #[test]
    fn applied_types_name_the_functions_they_change() {
        let rows: Vec<TypeRow> = [
            json!({"kind": "function_signature", "key": "0x18000cb80", "decl": "uint64_t f(struct FILE_STATE *p)", "source": "declared"}),
            json!({"kind": "variable", "key": "0x18000cb80/rcx", "type": "struct FILE_STATE *", "source": "declared"}),
            json!({"kind": "variable", "key": "0x180010000/rdx", "type": "struct FILE_STATE_EX *", "source": "declared"}),
            json!({"kind": "global", "key": "0x180035638", "type": "ENCODING", "source": "declared"}),
            json!({"kind": "variable", "key": "0x180011000/r8", "type": "ENCODING", "source": "declared"}),
        ]
        .iter()
        .filter_map(TypeRow::parse)
        .collect();
        assert_eq!(functions_using(&rows, "FILE_STATE"), [0x1_8000_cb80]);
        assert_eq!(functions_using(&rows, "ENCODING"), [0x1_8001_1000], "a global is no function");
    }

    #[test]
    fn c_lines_colour_keywords_types_calls_and_numbers() {
        let types: HashSet<String> = ["FILE_STATE".to_owned()].into();
        let line = "    if (p->encoding == 4) write_out(p->file, 0x18002a9c0, \"a\\\"b\"); // x";
        let spans: Vec<(&str, CClass)> = c_spans(line, &types).into_iter().map(|(range, class)| (&line[range], class)).collect();
        assert_eq!(
            spans,
            [
                ("if", CClass::Keyword),
                ("4", CClass::Number),
                ("write_out", CClass::Function),
                ("0x18002a9c0", CClass::Number),
                ("\"a\\\"b\"", CClass::String),
                ("// x", CClass::Comment)
            ]
        );
        let header = "uint64_t f(FILE_STATE* p, struct EXC *q, uint32_t r8) {";
        let spans: Vec<&str> = c_spans(header, &types).into_iter().map(|(range, _)| &header[range]).collect();
        assert_eq!(spans, ["uint64_t", "f", "FILE_STATE", "struct", "EXC", "uint32_t"]);
    }

    #[test]
    fn the_preview_shows_changed_lines_with_context() {
        let old = [
            "uint64_t f(uint64_t rcx) {",
            "    if (*(uint32_t*)(rcx + 0x8) == 4) {",
            "        a();",
            "        b();",
            "        c();",
            "    }",
            "}",
        ];
        let new = [
            "uint64_t f(FILE_STATE* p) {",
            "    if (p->encoding == ENCODING_UTF8_BOM) {",
            "        a();",
            "        b();",
            "        c();",
            "    }",
            "}",
        ];
        let (rows, changed) = preview_rows(&old, &new, 2);
        use RowKind::*;
        let kinds: Vec<(RowKind, usize)> = rows.iter().map(|row| (row.kind, row.line)).collect();
        assert_eq!(kinds, [(Was, 0), (Was, 1), (Now, 0), (Now, 1), (Same, 2), (Same, 3)]);
        assert_eq!(changes_label(changed), "2 lines change");
        let (none, changed) = preview_rows(&old, &old, 2);
        assert!(none.is_empty());
        assert_eq!(changes_label(changed), "No lines change");
        // Two changes close together share their context.
        let mut far = old;
        far[5] = "    } // done";
        let (rows, changed) = preview_rows(&old, &far, 2);
        assert_eq!(changed, 1);
        assert_eq!(rows.iter().map(|row| (row.kind, row.line)).collect::<Vec<_>>(), [(Same, 3), (Same, 4), (Was, 5), (Now, 5), (Same, 6)]);
    }
}
