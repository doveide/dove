//! Call-site excerpts: the one pseudocode line of a function that holds a
//! site the References and Flow panes list (a call to the function asked
//! about, a use of a string, a call through a vtable slot), trimmed and
//! split into coloured pieces.
//!
//! The line is found from `decompile`'s evidence: the call instructions a
//! line cites (observed), its lowest cited instruction, and the addresses
//! its tokens name. A line the user's names rewrote has no tokens; its
//! pieces are then read from the text the way a C highlighter would.

use std::ops::Range;

use super::decompile::{PseudoLine, TokenKind};

/// One line of pseudocode, trimmed, in coloured pieces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Excerpt {
    pub text: String,
    /// Sorted, non-overlapping; text between them is plain.
    pub pieces: Vec<Piece>,
}

/// A coloured piece of an [`Excerpt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Bytes of [`Excerpt::text`].
    pub range: Range<usize>,
    pub kind: TokenKind,
    /// The address it names, when the engine says.
    pub address: Option<u64>,
}

impl Excerpt {
    /// The piece naming `address` (a callee, a string, a global).
    pub fn naming(&self, address: u64) -> Option<&Piece> {
        self.pieces.iter().find(|piece| piece.address == Some(address))
    }
}

/// The line holding `site`, an instruction of the decompiled function.
/// `names`, when given, is what the site refers to (a string, a global, a
/// callee): among the lines naming it, the one cited nearest before the
/// site wins.
pub fn line_for(lines: &[PseudoLine], site: u64, names: Option<u64>) -> Option<usize> {
    // The call instruction itself (observed).
    if let Some(index) = lines.iter().position(|line| line.call_sites.iter().any(|call| call.contains(site))) {
        return Some(index);
    }
    if let Some(index) = lines.iter().position(|line| line.source.iter().chain(line.control.iter()).any(|span| span.contains(site))) {
        return Some(index);
    }
    let target = names?;
    let naming: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.tokens.iter().any(|token| token.address() == Some(target)))
        .map(|(index, _)| index)
        .collect();
    // The statement whose lowest cited instruction is the closest one
    // before the site; a line citing nothing comes last.
    naming
        .iter()
        .copied()
        .filter(|&index| lines[index].cited().first().is_some_and(|span| span.address <= site))
        .max_by_key(|&index| lines[index].cited().first().map(|span| span.address))
        .or_else(|| naming.first().copied())
}

/// The excerpt of `line`: its shown text without the indent, in pieces.
pub fn excerpt(line: &PseudoLine) -> Excerpt {
    let shown = line.shown();
    let start = shown.len() - shown.trim_start().len();
    let text = shown.trim().to_owned();
    let end = start + text.len();
    let tokens = line.shown_tokens();
    let pieces = if tokens.is_empty() {
        lexical(&text)
    } else {
        tokens
            .iter()
            .filter(|token| token.range.start >= start && token.range.end <= end)
            .map(|token| Piece { range: token.range.start - start..token.range.end - start, kind: token.kind, address: token.address() })
            .collect()
    };
    Excerpt { text, pieces }
}

/// The excerpt of the line of `lines` holding `site` (see [`line_for`]).
pub fn at_site(lines: &[PseudoLine], site: u64, names: Option<u64>) -> Option<Excerpt> {
    line_for(lines, site, names).map(|index| excerpt(&lines[index]))
}

const KEYWORDS: &[&str] =
    &["if", "else", "while", "for", "do", "return", "switch", "case", "default", "break", "continue", "goto", "sizeof", "new", "this"];
const TYPES: &[&str] =
    &["void", "char", "short", "int", "long", "unsigned", "signed", "float", "double", "bool", "const", "struct", "union", "enum"];

/// An expression or line with no token evidence (a caller's argument as
/// the engine writes it), in pieces as a C highlighter reads it.
pub fn plain(text: &str) -> Excerpt {
    Excerpt { text: text.to_owned(), pieces: lexical(text) }
}

/// Pieces of a line without token evidence: keywords, types, numbers,
/// strings and called names, as a C highlighter reads them.
fn lexical(text: &str) -> Vec<Piece> {
    let bytes = text.as_bytes();
    let mut pieces = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let c = bytes[at];
        let quoted = c == b'"' || c == b'\'' || (c == b'L' && matches!(bytes.get(at + 1), Some(b'"' | b'\'')));
        if quoted {
            let open = if c == b'L' { at + 1 } else { at };
            let quote = bytes[open];
            let mut end = open + 1;
            while end < bytes.len() && bytes[end] != quote {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            let end = (end + 1).min(bytes.len());
            pieces.push(Piece { range: at..end, kind: TokenKind::String, address: None });
            at = end;
        } else if c.is_ascii_digit() {
            let end = at + bytes[at..].iter().take_while(|b| b.is_ascii_alphanumeric()).count();
            pieces.push(Piece { range: at..end, kind: TokenKind::Literal, address: None });
            at = end;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let end = at + bytes[at..].iter().take_while(|b| b.is_ascii_alphanumeric() || **b == b'_').count();
            let word = &text[at..end];
            let called = bytes[end..].iter().find(|b| **b != b' ') == Some(&b'(');
            let kind = if KEYWORDS.contains(&word) {
                Some(TokenKind::Keyword)
            } else if TYPES.contains(&word) || word.ends_with("_t") {
                Some(TokenKind::Type)
            } else if called {
                Some(TokenKind::Function)
            } else {
                None
            };
            if let Some(kind) = kind {
                pieces.push(Piece { range: at..end, kind, address: None });
            }
            at = end;
        } else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    pieces
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn line(value: serde_json::Value) -> PseudoLine {
        PseudoLine::parse(&value).0
    }

    /// Synthetic lines in `decompile`'s evidence shape: a call to memset,
    /// a call in a condition, and a call naming a string.
    fn lines() -> Vec<PseudoLine> {
        vec![
            line(json!({"text": "uint64_t sub_180005384(uint32_t rcx) {", "source": null})),
            line(json!({
                "text": "    memset(buf_40, 0, 0x140);",
                "source": {"address": "0x180005389", "bytes": "55", "size": 1},
                "call_sites": [{"address": "0x1800053ea", "bytes": "e83f120000", "size": 5}],
                "tokens": [[4, 6, 4, 0, 0, 2, 2, "0x18000662e"], [10, 1, 14, 0, 0], [11, 6, 1, 0, 0], [19, 1, 6, 0, 0], [22, 5, 6, 0, 0]]
            })),
            line(json!({
                "text": "    if ((uint8_t)sub_1800019f8() == 0) {",
                "source": {"address": "0x18000542e", "bytes": "e8c5c5ffff", "size": 5},
                "call_sites": [{"address": "0x18000542e", "bytes": "e8c5c5ffff", "size": 5}],
                "control_address": "0x180005438",
                "tokens": [[4, 2, 0, 0, 0], [9, 7, 9, 0, 0], [17, 13, 4, 0, 0, 2, 2, "0x1800019f8"], [36, 1, 6, 0, 0]]
            })),
            line(json!({
                "text": "        SetWindowTextW(v6, L\"UTF-8 with BOM\");",
                "source": {"address": "0x18000e2e0", "bytes": "488bce", "size": 3},
                "call_sites": [{"address": "0x18000e2f1", "bytes": "ff15", "size": 6}],
                "tokens": [[8, 14, 5, 0, 0], [23, 2, 1, 0, 0], [27, 17, 7, 0, 0, 2, 2, "0x1800298e8"]]
            })),
        ]
    }

    #[test]
    fn a_call_site_finds_the_line_that_calls() {
        let lines = lines();
        assert_eq!(line_for(&lines, 0x1_8000_53ea, None), Some(1));
        // Inside the call instruction's bytes.
        assert_eq!(line_for(&lines, 0x1_8000_53ec, None), Some(1));
        assert_eq!(line_for(&lines, 0x1_8000_542e, None), Some(2));
        assert_eq!(line_for(&lines, 0x1_8000_9999, None), None, "a site no line cites has no excerpt");
    }

    #[test]
    fn the_excerpt_drops_the_indent_and_keeps_the_pieces_on_the_text() {
        let excerpt = at_site(&lines(), 0x1_8000_542e, None).unwrap();
        assert_eq!(excerpt.text, "if ((uint8_t)sub_1800019f8() == 0) {");
        let pieces: Vec<(&str, TokenKind)> = excerpt.pieces.iter().map(|piece| (&excerpt.text[piece.range.clone()], piece.kind)).collect();
        assert_eq!(
            pieces,
            [("if", TokenKind::Keyword), ("uint8_t", TokenKind::Type), ("sub_1800019f8", TokenKind::Function), ("0", TokenKind::Literal)]
        );
        assert_eq!(excerpt.naming(0x1_8000_19f8).map(|piece| &excerpt.text[piece.range.clone()]), Some("sub_1800019f8"));
    }

    #[test]
    fn a_string_use_is_the_line_naming_the_string_nearest_before_the_site() {
        let mut lines = lines();
        // The same string named again earlier in the function.
        lines.insert(
            1,
            line(json!({
                "text": "    v9 = L\"UTF-8 with BOM\";",
                "source": {"address": "0x180001000", "bytes": "90", "size": 1},
                "tokens": [[4, 2, 1, 0, 0], [9, 17, 7, 0, 0, 2, 2, "0x1800298e8"]]
            })),
        );
        // The lea at 0x18000e2e8 is cited by no line: the token decides.
        let index = line_for(&lines, 0x1_8000_e2e8, Some(0x1_8002_98e8)).unwrap();
        assert_eq!(index, 4);
        let excerpt = excerpt(&lines[index]);
        assert_eq!(excerpt.text, "SetWindowTextW(v6, L\"UTF-8 with BOM\");");
        let string = excerpt.naming(0x1_8002_98e8).unwrap();
        assert_eq!(&excerpt.text[string.range.clone()], "L\"UTF-8 with BOM\"");
        assert_eq!(string.kind, TokenKind::String);
        assert_eq!(line_for(&lines, 0x1_8000_e2e8, None), None, "without what it names, an uncited site has no line");
    }

    #[test]
    fn a_renamed_line_without_tokens_is_read_like_c() {
        let renamed = line(json!({
            "text": "    if (sub_18000ca10(v4) == 1) {",
            "annotated_text": "    if (detect_encoding(v4) == 1) {",
            "call_sites": [{"address": "0x18001b31a", "bytes": "e8", "size": 5}],
            "tokens": [[4, 2, 0, 0, 0]]
        }));
        let excerpt = excerpt(&renamed);
        assert_eq!(excerpt.text, "if (detect_encoding(v4) == 1) {");
        let pieces: Vec<(&str, TokenKind)> = excerpt.pieces.iter().map(|piece| (&excerpt.text[piece.range.clone()], piece.kind)).collect();
        assert_eq!(pieces, [("if", TokenKind::Keyword), ("detect_encoding", TokenKind::Function), ("1", TokenKind::Literal)]);
        let strings = lexical("SendMessageW(v1, 0x143, 0, L\"a \\\" b\");");
        let texts: Vec<&str> = strings.iter().map(|piece| &"SendMessageW(v1, 0x143, 0, L\"a \\\" b\");"[piece.range.clone()]).collect();
        assert_eq!(texts, ["SendMessageW", "0x143", "0", "L\"a \\\" b\""]);
    }
}
