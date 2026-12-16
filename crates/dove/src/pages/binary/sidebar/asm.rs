//! One instruction's text in the design's colours (B2's hit rows): the
//! mnemonic, registers, numbers and the rest, each its own run.

use gpui_kit::*;

use crate::theme::Tokens;

/// What a run of an instruction's text is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Mnemonic,
    Register,
    Number,
    /// Punctuation, size words, symbols.
    Plain,
}

/// Split an instruction's text into runs: the mnemonic (with its space),
/// then registers, numbers and everything else.
pub(super) fn split(text: &str) -> Vec<(Part, &str)> {
    let mut parts = Vec::new();
    let (mnemonic, rest) = match text.find(char::is_whitespace) {
        Some(end) => {
            let operands = text[end..].trim_start();
            (&text[..text.len() - operands.len()], operands)
        }
        None => (text, ""),
    };
    if !mnemonic.is_empty() {
        parts.push((Part::Mnemonic, mnemonic));
    }
    let mut start = 0;
    let mut plain = 0;
    let bytes = rest.as_bytes();
    while start < rest.len() {
        let word = rest[start..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '#')).map_or(rest.len(), |end| start + end);
        if word == start {
            start += rest[start..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let token = &rest[start..word];
        let kind = if is_number(token) {
            Part::Number
        } else if is_register(token) && (start == 0 || bytes[start - 1] != b'>') {
            Part::Register
        } else {
            Part::Plain
        };
        if kind != Part::Plain {
            if plain < start {
                parts.push((Part::Plain, &rest[plain..start]));
            }
            parts.push((kind, token));
            plain = word;
        }
        start = word;
    }
    if plain < rest.len() {
        parts.push((Part::Plain, &rest[plain..]));
    }
    parts
}

fn is_number(token: &str) -> bool {
    let token = token.trim_start_matches('#');
    // MASM's hex, as the engine writes x86 immediates: `0FEFFh`.
    if let Some(hex) = token.strip_suffix('h').or_else(|| token.strip_suffix('H'))
        && hex.starts_with(|c: char| c.is_ascii_digit())
        && hex.chars().all(|c| c.is_ascii_hexdigit())
    {
        return true;
    }
    let digits = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X"));
    match digits {
        Some(hex) => !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()),
        None => !token.is_empty() && token.chars().all(|c| c.is_ascii_digit()),
    }
}

fn is_register(token: &str) -> bool {
    const NAMED: [&str; 56] = [
        "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rsp", "rbp", "rip", "eax", "ebx", "ecx", "edx", "esi", "edi", "esp", "ebp", "eip", "ax",
        "bx", "cx", "dx", "si", "di", "sp", "bp", "al", "bl", "cl", "dl", "ah", "bh", "ch", "dh", "sil", "dil", "spl", "bpl", "cs", "ds",
        "es", "fs", "gs", "ss", "lr", "fp", "xzr", "wzr", "pc", "ra", "gp", "tp", "zero", "nzcv", "cpsr", "fpsr",
    ];
    let lower = token.to_ascii_lowercase();
    if NAMED.contains(&lower.as_str()) {
        return true;
    }
    let numbered = |prefix: &str, suffixes: &[&str]| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            let digits = suffixes.iter().find_map(|suffix| rest.strip_suffix(suffix)).unwrap_or(rest);
            !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
        })
    };
    numbered("r", &["d", "w", "b"])
        || ["x", "w", "v", "q", "d", "s", "h", "b", "xmm", "ymm", "zmm", "k", "st"].iter().any(|prefix| numbered(prefix, &[]))
}

/// The runs of `text` as styled text, at 11.5px in the mono font.
pub(super) fn styled(text: &str, t: &Tokens) -> StyledText {
    let mut highlights = Vec::new();
    let mut at = 0;
    for (part, run) in split(text) {
        let color = match part {
            Part::Mnemonic => t.syntax.keyword,
            Part::Register => t.syntax.register,
            Part::Number => t.syntax.immediate,
            Part::Plain => t.code_text,
        };
        let start = text[at..].find(run).map_or(at, |found| at + found);
        highlights.push((start..start + run.len(), HighlightStyle { color: Some(color), ..HighlightStyle::default() }));
        at = start + run.len();
    }
    StyledText::new(SharedString::from(text.to_owned())).with_highlights(highlights)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn an_instruction_splits_like_the_design() {
        assert_eq!(
            split("mov word [rsp+0x30], 0xfeff"),
            [
                (Part::Mnemonic, "mov "),
                (Part::Plain, "word ["),
                (Part::Register, "rsp"),
                (Part::Plain, "+"),
                (Part::Number, "0x30"),
                (Part::Plain, "], "),
                (Part::Number, "0xfeff"),
            ]
        );
        assert_eq!(
            split("cmp ax, 0xfeff"),
            [(Part::Mnemonic, "cmp "), (Part::Register, "ax"), (Part::Plain, ", "), (Part::Number, "0xfeff")]
        );
        assert_eq!(split("ret"), [(Part::Mnemonic, "ret")]);
        assert_eq!(
            split("cmp eax,0FEFFh"),
            [(Part::Mnemonic, "cmp "), (Part::Register, "eax"), (Part::Plain, ","), (Part::Number, "0FEFFh")]
        );
        assert!(!is_number("each") && !is_number("FEFFh"), "a word, or hex without its leading digit");
        assert_eq!(split("add x0, x0, #0x68")[1], (Part::Register, "x0"));
        assert_eq!(split("add x0, x0, #0x68").last(), Some(&(Part::Number, "#0x68")));
        assert_eq!(split("call detect_encoding"), [(Part::Mnemonic, "call "), (Part::Plain, "detect_encoding")]);
        assert!(is_register("r15d") && is_register("xmm0") && !is_register("rx") && !is_register("word"));
    }
}
