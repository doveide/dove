//! What each piece of a pseudocode line looks like, decided without a
//! window: its colour class (frame A3's token colours), the token it is,
//! the address it names (clickable), and whether an annotation renamed it.
//!
//! - The engine's token kinds give the class. Casts and declarations come
//!   as one token (`*(uint64_t*)`, `(int32_t)`): their identifiers are
//!   types, the rest is text, as the design colours them.
//! - A global without an address (a register the engine keeps as one,
//!   `rsp`) reads as text; one with an address is a name.
//! - A line an annotation renamed is shown with its saved names, and the
//!   engine's tokens index the line before: they are moved onto it, so a
//!   renamed token keeps its class and is known as renamed.
//! - Lines without tokens (managed methods, a line too large for token
//!   evidence) are coloured by a small C lexer.

use std::ops::Range;

use dove_binary::wire::decompile::{Basis, PseudoLine, Token, TokenKind};
use gpui_kit::Hsla;

use crate::theme::Tokens;

/// A colour class of the code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Keyword,
    Type,
    /// Functions, imports and globals: the design's names (#F0CF8E).
    Name,
    /// Locals, parameters and everything else in plain text (#D6D6DB).
    Text,
    Number,
    String,
    Comment,
    /// What the engine could not model (`__opaque(…)`).
    Unknown,
}

impl Class {
    /// The class of a token's whole text.
    fn of(token: &Token) -> Class {
        match token.kind {
            TokenKind::Keyword | TokenKind::Label => Class::Keyword,
            TokenKind::Type => Class::Type,
            TokenKind::Function | TokenKind::Import | TokenKind::Intrinsic => Class::Name,
            TokenKind::Global if token.address().is_some() => Class::Name,
            TokenKind::Global | TokenKind::Local | TokenKind::Param | TokenKind::Field | TokenKind::Operator | TokenKind::Punct => {
                Class::Text
            }
            TokenKind::Literal => Class::Number,
            TokenKind::String => Class::String,
            TokenKind::Unknown => Class::Unknown,
        }
    }

    /// The theme token holding the design's colour for this class.
    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            Class::Keyword => t.syntax.keyword,
            Class::Type => t.syntax.type_,
            Class::Name => t.syntax.function,
            Class::Text => t.code_text,
            Class::Number => t.syntax.immediate,
            Class::String => t.syntax.literal,
            Class::Comment => t.syntax.comment,
            Class::Unknown => t.text_muted,
        }
    }
}

/// A styled piece of a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Bytes of [`PseudoLine::shown`].
    pub range: Range<usize>,
    pub class: Class,
    /// The engine's token it is (an index into `line.tokens`), when one.
    pub token: Option<usize>,
    /// The address it names: a click goes there.
    pub target: Option<u64>,
    /// The token's text before an annotation renamed it.
    pub renamed_from: Option<String>,
}

/// Function, import and global tokens that name an address go there.
fn target(token: &Token) -> Option<u64> {
    matches!(token.kind, TokenKind::Function | TokenKind::Import | TokenKind::Global).then(|| token.address()).flatten()
}

/// A token an annotation can rename.
pub fn renameable(kind: TokenKind) -> bool {
    matches!(kind, TokenKind::Local | TokenKind::Param | TokenKind::Function | TokenKind::Import | TokenKind::Global)
}

fn identifier_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '@' | ':' | '~' | '.' | '?')
}

/// Where each token of `raw` lies in `shown`, the line with its saved
/// names: the text between tokens is the same in both, and only a name
/// may differ. `None` when the two do not line up.
fn align(raw: &str, shown: &str, tokens: &[Token]) -> Option<Vec<Range<usize>>> {
    let mut out = Vec::with_capacity(tokens.len());
    let (mut r, mut s) = (0, 0);
    for (index, token) in tokens.iter().enumerate() {
        let gap = raw.get(r..token.range.start)?;
        if !shown.get(s..)?.starts_with(gap) {
            return None;
        }
        s += gap.len();
        let text = raw.get(token.range.clone())?;
        let rest = shown.get(s..)?;
        let len = if !renameable(token.kind) {
            rest.starts_with(text).then_some(text.len())?
        } else {
            let next = tokens.get(index + 1).map_or(raw.len(), |next| next.range.start);
            let after = raw.get(token.range.end..next)?;
            let len = if after.is_empty() { rest.find(|c: char| !identifier_char(c)).unwrap_or(rest.len()) } else { rest.find(after)? };
            // Only a name may differ: anything else in its place means
            // the line changed around it.
            if len == 0 || !rest[..len].chars().all(identifier_char) {
                return None;
            }
            len
        };
        out.push(s..s + len);
        s += len;
        r = token.range.end;
    }
    (shown.get(s..)? == raw.get(r..)?).then_some(out)
}

/// The styled pieces of `line` as shown. A whole-line `//` comment is one
/// comment; text between tokens that opens a comment is comment to the
/// next token or the line's end.
pub fn spans(line: &PseudoLine) -> Vec<Span> {
    let shown = line.shown();
    if shown.trim_start().starts_with("//") {
        let start = shown.len() - shown.trim_start().len();
        return vec![Span { range: start..shown.len(), class: Class::Comment, token: None, target: None, renamed_from: None }];
    }
    if line.tokens.is_empty() {
        return lex(shown);
    }
    let ranges = match &line.annotated_text {
        None => line.tokens.iter().map(|token| token.range.clone()).collect(),
        Some(annotated) => match align(&line.text, annotated, &line.tokens) {
            Some(ranges) => ranges,
            None => return lex(shown),
        },
    };
    let mut out = Vec::with_capacity(line.tokens.len() + 1);
    let mut at = 0;
    let gap = |from: usize, to: usize, out: &mut Vec<Span>| {
        let piece = &shown[from..to];
        if let Some(open) = piece.find("/*").or_else(|| piece.find("//")) {
            out.push(Span { range: from + open..to, class: Class::Comment, token: None, target: None, renamed_from: None });
        }
    };
    for (index, (token, range)) in line.tokens.iter().zip(ranges).enumerate() {
        if range.start > at {
            gap(at, range.start, &mut out);
        }
        at = range.end;
        if range.is_empty() {
            continue;
        }
        let raw = &line.text[token.range.clone()];
        let renamed_from = (line.annotated_text.is_some() && &shown[range.clone()] != raw).then(|| raw.to_owned());
        let class = Class::of(token);
        let piece = &shown[range.clone()];
        // A cast comes as an operator token with a type in it; a plain
        // operator (`-`) has no word and stays one text span.
        let typed = match token.kind {
            TokenKind::Type => true,
            TokenKind::Operator => piece.contains(|c: char| c.is_alphanumeric() || c == '_'),
            _ => false,
        };
        if !typed {
            out.push(Span { range, class, token: Some(index), target: target(token), renamed_from });
            continue;
        }
        // A cast or a declaration's type: identifiers are types.
        let mut start = None;
        for (offset, c) in piece.char_indices().chain([(piece.len(), ' ')]) {
            let word = c.is_alphanumeric() || c == '_';
            match (word, start) {
                (true, None) => start = Some(offset),
                (false, Some(from)) => {
                    let range = range.start + from..range.start + offset;
                    out.push(Span { range, class: Class::Type, token: Some(index), target: None, renamed_from: None });
                    start = None;
                }
                _ => {}
            }
        }
    }
    if at < shown.len() {
        gap(at, shown.len(), &mut out);
    }
    out
}

const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "return",
    "goto",
    "while",
    "for",
    "do",
    "switch",
    "case",
    "default",
    "break",
    "continue",
    "new",
    "throw",
    "try",
    "catch",
    "finally",
    "null",
    "true",
    "false",
    "this",
    "void",
    "sizeof",
    "instanceof",
    "nullptr",
];

const TYPES: &[&str] = &[
    "int8_t", "int16_t", "int32_t", "int64_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int", "long", "short", "char", "bool",
    "boolean", "byte", "float", "double", "f32", "f64", "i32", "i64", "v128", "object", "string", "String", "Object",
];

/// A C-like line without tokens, coloured by its words: keywords, known
/// types and a word declaring the next one (`Stream a0`), calls, numbers,
/// strings and comments.
pub fn lex(text: &str) -> Vec<Span> {
    let span = |range: Range<usize>, class: Class| Span { range, class, token: None, target: None, renamed_from: None };
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let c = rest.chars().next().unwrap_or(' ');
        if rest.starts_with("//") {
            out.push(span(at..text.len(), Class::Comment));
            break;
        }
        if rest.starts_with("/*") {
            let end = rest.find("*/").map_or(text.len(), |end| at + end + 2);
            out.push(span(at..end, Class::Comment));
            at = end;
            continue;
        }
        if c == '"' || (c == 'L' && rest[1..].starts_with('"')) {
            let open = if c == 'L' { at + 1 } else { at };
            let mut end = open + 1;
            while end < text.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = (end + 1).min(text.len());
            out.push(span(at..end, Class::String));
            at = end;
            continue;
        }
        if c.is_ascii_digit() {
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric()).map_or(text.len(), |end| at + end);
            out.push(span(at..end, Class::Number));
            at = end;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).map_or(text.len(), |end| at + end);
            let word = &text[at..end];
            let after = text[end..].trim_start_matches(['*', '[', ']']);
            let next = after.trim_start();
            let class = if KEYWORDS.contains(&word) {
                Class::Keyword
            } else if TYPES.contains(&word) {
                Class::Type
            } else if next.starts_with('(') {
                Class::Name
            } else if after.starts_with(' ') && next.starts_with(|c: char| c.is_alphabetic() || c == '_') && !next.starts_with("instanceof")
            {
                // A word followed by a name declares it: a type.
                Class::Type
            } else {
                Class::Text
            };
            if class != Class::Text {
                out.push(span(at..end, class));
            }
            at = end;
            continue;
        }
        at += c.len_utf8();
    }
    out
}

/// The card's explanation of a line: what was read from the file and what
/// is assumed.
pub fn card_note(line: &PseudoLine) -> String {
    let cited = line.cited().len();
    let mut note = match cited {
        0 => "This line cites no instruction.".to_owned(),
        1 => "Read from the file: this instruction and its bytes.".to_owned(),
        n => format!("Read from the file: these {n} instructions and their bytes."),
    };
    if line.call_sites.iter().any(|site| site.indirect) {
        note.push_str(" The call goes through a register or memory.");
    }
    let text = &line.text;
    let mut assumed: Vec<&str> = Vec::new();
    for token in &line.tokens {
        let piece = text[token.range.clone()].trim();
        if token.basis == Basis::Assumed
            && !matches!(token.kind, TokenKind::Punct | TokenKind::Type | TokenKind::Operator)
            && !piece.is_empty()
            && !assumed.contains(&piece)
        {
            assumed.push(piece);
        }
    }
    if !assumed.is_empty() {
        let more = assumed.len().saturating_sub(4);
        let mut names = assumed.iter().take(4).copied().collect::<Vec<_>>().join(", ");
        if more > 0 {
            names.push_str(&format!(" and {more} more"));
        }
        note.push_str(&format!(" Inferred, from a calling convention or an argument count: {names}."));
    } else if cited > 0 {
        note.push_str(" The rest of the line is derived from them.");
    }
    note
}

/// The register names an instruction's operands use, for the evidence
/// card's colours.
pub fn is_register(word: &str) -> bool {
    const X86: &[&str] = &[
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp", "rip", "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "eip", "ax",
        "bx", "cx", "dx", "si", "di", "bp", "sp", "al", "bl", "cl", "dl", "ah", "bh", "ch", "dh", "sil", "dil", "bpl", "spl", "cs", "ds",
        "es", "fs", "gs", "ss",
    ];
    let lower = word.to_ascii_lowercase();
    if X86.contains(&lower.as_str()) || matches!(lower.as_str(), "sp" | "lr" | "pc" | "fp" | "xzr" | "wzr") {
        return true;
    }
    let numbered = |prefix: &str, suffixes: &[&str]| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            let digits = rest.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            let suffix = &rest[digits.len()..];
            !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) && suffixes.contains(&suffix)
        })
    };
    numbered("r", &["", "d", "w", "b"])
        || numbered("xmm", &[""])
        || numbered("ymm", &[""])
        || numbered("zmm", &[""])
        || numbered("x", &[""])
        || numbered("w", &[""])
        || numbered("v", &[""])
        || numbered("q", &[""])
        || numbered("d", &[""])
        || numbered("s", &[""])
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::prelude::rust_2024::test;

    use super::*;

    fn line(value: serde_json::Value) -> PseudoLine {
        PseudoLine::parse(&value).0
    }

    fn classes(line: &PseudoLine) -> Vec<(&str, Class)> {
        spans(line).into_iter().map(|span| (&line.shown()[span.range], span.class)).collect()
    }

    #[test]
    fn tokens_take_the_designs_classes() {
        // A3 line 9 and line 4, as the engine writes them.
        let call = line(json!({"text": "    HANDLE v2 = CreateFileW(rcx, 0x80000000);", "tokens": [
            [4, 6, 9, 0, 1], [11, 2, 1, 0, 1], [16, 11, 5, 0, 0, 2, 2, 4096], [27, 1, 14, 0, 2], [28, 3, 2, 0, 2], [33, 10, 6, 0, 1], [43, 1, 14, 0, 2]
        ]}));
        assert_eq!(
            classes(&call),
            [
                ("HANDLE", Class::Type),
                ("v2", Class::Text),
                ("CreateFileW", Class::Name),
                ("(", Class::Text),
                ("rcx", Class::Text),
                ("0x80000000", Class::Number),
                (")", Class::Text)
            ]
        );
        assert_eq!(spans(&call)[2].target, Some(4096));
        let store = line(json!({"text": "    *(uint64_t*)(rsp - 0x18) = g_180005010;", "tokens": [
            [4, 12, 8, 0, 1], [17, 3, 3, 0, 1], [21, 1, 8, 0, 1], [23, 4, 6, 0, 1], [31, 11, 3, 0, 2, 2, 2, 6442471440u64]
        ]}));
        assert_eq!(
            classes(&store),
            [("uint64_t", Class::Type), ("rsp", Class::Text), ("-", Class::Text), ("0x18", Class::Number), ("g_180005010", Class::Name)]
        );
    }

    #[test]
    fn the_design_colours_map_to_theme_tokens() {
        let t = Tokens::dark();
        let hex = |value: u32| -> Hsla { gpui_kit::rgb(value).into() };
        assert_eq!(Class::Type.color(&t), hex(0x7fd8cf));
        assert_eq!(Class::Number.color(&t), hex(0xf2a97e));
        assert_eq!(Class::Name.color(&t), hex(0xf0cf8e));
        assert_eq!(Class::Comment.color(&t), hex(0x7f8c98));
        assert_eq!(Class::Text.color(&t), hex(0xd6d6db));
        assert_eq!(Class::Keyword.color(&t), hex(0xa3b5ff));
        assert_eq!(Class::String.color(&t), hex(0xb5d99c));
    }

    #[test]
    fn a_renamed_line_keeps_its_tokens_and_knows_what_was_renamed() {
        let renamed = line(json!({
            "text": "    return (uint64_t)v1;",
            "annotated_text": "    return (uint64_t)encoding;",
            "tokens": [[4, 6, 0, 0, 1], [11, 10, 9, 0, 1], [21, 2, 1, 0, 1]]
        }));
        let spans = spans(&renamed);
        let shown: Vec<(&str, Class, Option<&str>)> =
            spans.iter().map(|span| (&renamed.shown()[span.range.clone()], span.class, span.renamed_from.as_deref())).collect();
        assert_eq!(shown, [("return", Class::Keyword, None), ("uint64_t", Class::Type, None), ("encoding", Class::Text, Some("v1"))]);
        assert_eq!(spans[2].token, Some(2));
        // Text that no longer lines up is coloured by its words.
        let moved = line(json!({"text": "f(v1);", "annotated_text": "g(x, v1);", "tokens": [[0, 1, 4, 0, 1], [2, 2, 1, 0, 1]]}));
        assert!(spans_of(&moved).iter().all(|span| span.token.is_none()));
    }

    fn spans_of(line: &PseudoLine) -> Vec<Span> {
        spans(line)
    }

    #[test]
    fn lines_without_tokens_are_lexed() {
        let managed = line(json!({"text": "int32_t s0 = a0.ReadByte(\"x\") + 0xef; // read"}));
        assert_eq!(
            classes(&managed),
            [
                ("int32_t", Class::Type),
                ("ReadByte", Class::Name),
                ("\"x\"", Class::String),
                ("0xef", Class::Number),
                ("// read", Class::Comment)
            ]
        );
        let declaration = line(json!({"text": "int32_t DetectEncoding(Stream a0) {"}));
        assert_eq!(classes(&declaration), [("int32_t", Class::Type), ("DetectEncoding", Class::Name), ("Stream", Class::Type)]);
        assert_eq!(classes(&line(json!({"text": "    if (v6 == 0x7a7a) {"}))), [("if", Class::Keyword), ("0x7a7a", Class::Number)]);
    }

    #[test]
    fn the_card_says_what_was_read_and_what_is_inferred() {
        let call = line(json!({
            "text": "    HeapSetInformation(0, 1, 0, 0);",
            "source": {"address": "0x180001010", "bytes": "33f6", "size": 2},
            "call_sites": [{"address": "0x180001040", "bytes": "48ff15612e0000", "indirect": true, "size": 7}],
            "tokens": [[4, 18, 5, 17, 0, 2, 2, 4096], [22, 1, 14, 17, 2, 4, 0], [23, 1, 6, 16, 1], [26, 1, 6, 533, 2]]
        }));
        assert_eq!(
            card_note(&call),
            "Read from the file: these 2 instructions and their bytes. The call goes through a register or memory. \
             Inferred, from a calling convention or an argument count: 1."
        );
        let plain = line(json!({"text": "v2 = v1;", "source": {"address": "0x10", "bytes": "90"}, "tokens": [[0, 2, 1, 0, 1]]}));
        assert_eq!(card_note(&plain), "Read from the file: this instruction and its bytes. The rest of the line is derived from them.");
    }

    #[test]
    fn registers_are_told_from_words() {
        assert!(is_register("r8d") && is_register("xmm0") && is_register("x0") && !is_register("dword") && !is_register("CreateFileW"));
    }
}
