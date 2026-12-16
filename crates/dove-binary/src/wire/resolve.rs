//! Go to an address (state 12): what the user types, read as a place in
//! the file. The engine resolves a name or a `0x…` address on its own
//! (`parse_subject`); sums (`detect_encoding + 0x52`), bare hex, file
//! offsets and section names are read here, and file offsets are mapped
//! through the segment table `inspect_artifact` answers.
//!
//! Numbers are hexadecimal, as in IDA and Zword: `0x52`, `52`, `52h`.
//! A file offset is written `file 0x400` (`file:0x400`, `file+0x400`).

use super::overview::{Segment, Summary};
use super::{hex, text};

/// What the typed text is relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    /// A virtual address (the default).
    Address,
    /// A position in the file on disk.
    FileOffset,
}

/// One term of a sum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Atom {
    Number(u64),
    /// A name: a function, a symbol or a section. `hex` is the address the
    /// word also spells, used when no name matches (`deadbeef`, and the
    /// engine's own `sub_180001000`, `g_180002010`).
    Name {
        text: String,
        hex: Option<u64>,
    },
}

/// What was typed, parsed: terms added (or subtracted) in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    pub base: Base,
    /// `true` subtracts the term.
    pub terms: Vec<(bool, Atom)>,
}

/// Prefixes of the names the engine and IDA give unnamed places, followed
/// by the place's address.
const AUTO_NAMES: [&str; 10] = ["sub_", "loc_", "g_", "off_", "unk_", "byte_", "word_", "dword_", "qword_", "j_sub_"];

/// A hexadecimal number as typed: `0x52`, `52h`, or bare `52`; `_` and
/// `` ` `` may group digits (`0x1_8000_0000`, `00000001`80001000`).
pub fn number(word: &str) -> Option<u64> {
    let word: String = word.chars().filter(|ch| *ch != '_' && *ch != '`').collect();
    let digits = if let Some(rest) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        rest
    } else if let Some(rest) = word.strip_suffix('h').or_else(|| word.strip_suffix('H')) {
        rest
    } else {
        &word
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

/// The address an engine-made name spells (`sub_180001000`).
fn auto_name(word: &str) -> Option<u64> {
    AUTO_NAMES.iter().find_map(|prefix| word.strip_prefix(prefix)).and_then(number)
}

/// Whether `ch` may continue a name: identifiers, C++ scopes (`::`),
/// MSVC decorations (`?`, `@`, `$`), sections (`.text`).
fn name_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '$' | '@' | '?' | '.' | ':' | '~' | '`')
}

/// Read `input`. Errors are the sentence the dialog shows.
pub fn parse(input: &str) -> Result<Expr, String> {
    let mut rest = input.trim();
    if rest.is_empty() {
        return Err("Type a name, an address or a file offset.".to_owned());
    }
    let mut base = Base::Address;
    if let Some(after) = strip_keyword(rest, "file") {
        base = Base::FileOffset;
        rest = after.trim_start();
        rest = rest.strip_prefix([':', '+']).unwrap_or(rest).trim_start();
        if rest.is_empty() {
            return Err("Type the offset in the file after \u{201c}file\u{201d}.".to_owned());
        }
    }
    let mut terms = Vec::new();
    let mut negative = false;
    let mut expect_term = true;
    let mut chars = rest.char_indices().peekable();
    while let Some(&(at, ch)) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if matches!(ch, '+' | '-') {
            if expect_term {
                // A sign before the first term, or two in a row.
                if !terms.is_empty() || ch == '+' {
                    return Err(format!("Expected a name or a number after \u{201c}{}\u{201d}.", rest[..at].trim_end()));
                }
                if ch == '-' {
                    return Err("An address can't start with \u{201c}-\u{201d}.".to_owned());
                }
            }
            negative = ch == '-';
            expect_term = true;
            chars.next();
            continue;
        }
        if !expect_term {
            return Err(format!("Join the parts with + or -: \u{201c}{}\u{201d}.", rest.trim()));
        }
        // One word: up to a sign or a space, keeping template arguments
        // (`vector<int, alloc>::push_back`) whole.
        let start = at;
        let mut end = at;
        let mut depth = 0usize;
        while let Some(&(at, ch)) = chars.peek() {
            let keep = match ch {
                '<' | '(' => {
                    depth += 1;
                    true
                }
                '>' | ')' if depth > 0 => {
                    depth -= 1;
                    true
                }
                _ if depth > 0 => true,
                _ => name_char(ch),
            };
            if !keep {
                break;
            }
            end = at + ch.len_utf8();
            chars.next();
        }
        if end == start {
            return Err(format!("\u{201c}{ch}\u{201d} can't be part of an address."));
        }
        let word = &rest[start..end];
        let atom = if word.starts_with(|ch: char| ch.is_ascii_digit()) {
            Atom::Number(number(word).ok_or_else(|| format!("\u{201c}{word}\u{201d} isn't a hexadecimal number."))?)
        } else {
            Atom::Name { text: word.to_owned(), hex: auto_name(word).or_else(|| number(word)) }
        };
        if base == Base::FileOffset && matches!(atom, Atom::Name { hex: None, .. }) {
            return Err("A file offset is a number: file 0x400.".to_owned());
        }
        terms.push((negative, atom));
        negative = false;
        expect_term = false;
    }
    if expect_term {
        return Err(format!("Expected a name or a number after \u{201c}{}\u{201d}.", rest.trim()));
    }
    Ok(Expr { base, terms })
}

/// `input` after `keyword` and a separator, case-insensitively.
fn strip_keyword<'a>(input: &'a str, keyword: &str) -> Option<&'a str> {
    let head = input.get(..keyword.len())?;
    let after = &input[keyword.len()..];
    (head.eq_ignore_ascii_case(keyword) && after.starts_with(|ch: char| ch.is_whitespace() || ch == ':' || ch == '+')).then_some(after)
}

impl Expr {
    /// The names to look up before [`Expr::evaluate`].
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.terms.iter().filter_map(|(_, atom)| match atom {
            Atom::Name { text, .. } => Some(text.as_str()),
            Atom::Number(_) => None,
        })
    }

    /// The sum, with `lookup` giving each name's address (a function, a
    /// symbol, a section's start). A name `lookup` doesn't know falls back
    /// to the address it spells, if any.
    pub fn evaluate(&self, lookup: impl Fn(&str) -> Option<u64>) -> Result<u64, String> {
        let mut sum: u64 = 0;
        for (negative, atom) in &self.terms {
            let value = match atom {
                Atom::Number(value) => *value,
                Atom::Name { text, hex } => {
                    lookup(text).or(*hex).ok_or_else(|| format!("Nothing in this file is named \u{201c}{}\u{201d}.", text::label(text)))?
                }
            };
            sum = if *negative { sum.checked_sub(value) } else { sum.checked_add(value) }
                .ok_or_else(|| "That sum is outside the address space.".to_owned())?;
        }
        Ok(sum)
    }
}

/// Where the file's bytes lie in memory: its sections, and for a PE file
/// the headers mapped at the image base.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub segments: Vec<Segment>,
    /// The headers' address and size, when the format maps them (PE).
    pub headers: Option<(u64, u64)>,
}

impl Layout {
    pub fn new(summary: &Summary) -> Layout {
        let pe = summary.format.as_deref().is_some_and(|format| format.eq_ignore_ascii_case("pe"));
        let first = summary.segments.iter().filter_map(|segment| segment.file_offset.filter(|_| segment.file_size > 0)).min();
        let headers = match (pe, summary.image_base, first) {
            (true, Some(base), Some(size)) if size > 0 => Some((base, size)),
            _ => None,
        };
        Layout { segments: summary.segments.clone(), headers }
    }

    /// The section holding `address` in memory.
    pub fn section(&self, address: u64) -> Option<&Segment> {
        self.segments.iter().find(|segment| {
            segment
                .address
                .is_some_and(|start| (start..start.saturating_add(segment.memory_size.max(segment.file_size))).contains(&address))
        })
    }

    /// A section by its name (`.text`), for sums like `.text + 0x10`.
    pub fn section_named(&self, name: &str) -> Option<&Segment> {
        self.segments.iter().find(|segment| segment.name == name)
    }

    /// Whether `address` is in the file's image: a section or the headers.
    pub fn contains(&self, address: u64) -> bool {
        self.section(address).is_some() || self.headers.is_some_and(|(base, size)| (base..base + size).contains(&address))
    }

    /// Where `address` is in the file on disk; none for memory the file
    /// doesn't hold (zero-filled data past a section's bytes).
    pub fn file_offset(&self, address: u64) -> Option<u64> {
        if let Some(segment) = self.section(address) {
            let start = segment.address?;
            let delta = address - start;
            return (delta < segment.file_size).then(|| segment.file_offset.map(|offset| offset + delta)).flatten();
        }
        let (base, size) = self.headers?;
        (base..base + size).contains(&address).then(|| address - base)
    }

    /// The address the file's byte at `offset` is loaded at.
    pub fn address_of_offset(&self, offset: u64) -> Option<u64> {
        let mapped = self.segments.iter().find_map(|segment| {
            let start = segment.file_offset?;
            (start..start.saturating_add(segment.file_size)).contains(&offset).then(|| Some(segment.address? + (offset - start)))?
        });
        mapped.or_else(|| {
            let (base, size) = self.headers?;
            (offset < size).then(|| base + offset)
        })
    }
}

/// Where typed text leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// An address in the image.
    Inside { address: u64, section: Option<String>, file_offset: Option<u64> },
    /// The sum is outside every section: the dialog says so.
    Outside { address: u64 },
    /// A file offset past the file's mapped bytes.
    OffsetOutside { offset: u64 },
}

impl Resolved {
    /// What the dialog says of a place outside the file.
    pub fn message(&self) -> Option<String> {
        match self {
            Resolved::Inside { .. } => None,
            Resolved::Outside { address } => Some(format!("{} is outside the file.", hex(*address))),
            Resolved::OffsetOutside { offset } => Some(format!("File offset {} is outside the file's sections.", hex(*offset))),
        }
    }
}

/// Resolve `expr` in `layout`, `lookup` naming addresses (sections are
/// looked up here, after `lookup`).
pub fn resolve(expr: &Expr, layout: &Layout, lookup: impl Fn(&str) -> Option<u64>) -> Result<Resolved, String> {
    let value = expr.evaluate(|name| lookup(name).or_else(|| layout.section_named(name)?.address))?;
    let address = match expr.base {
        Base::Address => value,
        Base::FileOffset => match layout.address_of_offset(value) {
            Some(address) => address,
            None => return Ok(Resolved::OffsetOutside { offset: value }),
        },
    };
    if !layout.contains(address) {
        return Ok(Resolved::Outside { address });
    }
    Ok(Resolved::Inside {
        address,
        section: layout.section(address).map(|segment| text::label(&segment.name)),
        file_offset: layout.file_offset(address),
    })
}

/// The preview under the address (`cmp rax, -1 · detect_encoding, line 10
/// · .text`): what is there, the function and C line holding it, and the
/// section. Missing parts are left out.
pub fn preview(instruction: Option<&str>, function: Option<&str>, line: Option<usize>, section: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(instruction.filter(|text| !text.is_empty()).map(str::to_owned));
    match (function, line) {
        (Some(function), Some(line)) => parts.push(format!("{function}, line {line}")),
        (Some(function), None) => parts.push(function.to_owned()),
        (None, _) => {}
    }
    parts.extend(section.map(str::to_owned));
    parts.join(" \u{b7} ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn name(text: &str) -> Atom {
        Atom::Name { text: text.to_owned(), hex: None }
    }

    /// switch-O0.dll's segments (tests/fixtures/README.md): `.text` at
    /// 0x180001000 (file 0x400, 0xcb bytes), `.rdata` at 0x180002000 (file
    /// 0x600), `.pdata` at 0x180003000 (file 0x800, 0x18 bytes).
    fn switch() -> Layout {
        let reply: Value = serde_json::from_str(include_str!("../../tests/fixtures/inspect-switch.json")).unwrap();
        Layout::new(&Summary::parse(&reply).unwrap())
    }

    #[test]
    fn numbers_are_hexadecimal_in_every_spelling() {
        assert_eq!(number("0x52"), Some(0x52));
        assert_eq!(number("0X18000104E"), Some(0x1_8000_104e));
        assert_eq!(number("52"), Some(0x52));
        assert_eq!(number("18000104Eh"), Some(0x1_8000_104e));
        assert_eq!(number("0x1_8000_104e"), Some(0x1_8000_104e));
        assert_eq!(number("00000001`8000104e"), Some(0x1_8000_104e));
        assert_eq!(number("0x"), None);
        assert_eq!(number("12g"), None);
        assert_eq!(number("0x1ffffffffffffffff"), None, "more than 64 bits");
    }

    #[test]
    fn a_name_plus_an_offset_is_a_sum() {
        let expr = parse("detect_encoding + 0x52").unwrap();
        assert_eq!(expr, Expr { base: Base::Address, terms: vec![(false, name("detect_encoding")), (false, Atom::Number(0x52))] });
        assert_eq!(parse("detect_encoding+52").unwrap(), expr, "spaces don't matter, bare numbers are hex");
        let at = expr.evaluate(|name| (name == "detect_encoding").then_some(0x1_8000_1000)).unwrap();
        assert_eq!(at, 0x1_8000_1052);
    }

    #[test]
    fn addresses_resolve_bare_prefixed_and_by_suffix() {
        for typed in ["0x18000104e", "18000104e", "18000104Eh", "  0x18000104e  "] {
            let expr = parse(typed).unwrap();
            assert_eq!(expr.evaluate(|_| None).unwrap(), 0x1_8000_104e, "{typed}");
        }
    }

    #[test]
    fn a_word_that_spells_hex_is_a_name_first() {
        let expr = parse("deadbeef").unwrap();
        assert_eq!(expr.terms, vec![(false, Atom::Name { text: "deadbeef".into(), hex: Some(0xdead_beef) })]);
        assert_eq!(expr.evaluate(|name| (name == "deadbeef").then_some(0x10)).unwrap(), 0x10);
        assert_eq!(expr.evaluate(|_| None).unwrap(), 0xdead_beef);
    }

    #[test]
    fn the_engines_own_names_spell_their_address() {
        assert_eq!(parse("sub_180001000 + 52").unwrap().evaluate(|_| None).unwrap(), 0x1_8000_1052);
        assert_eq!(parse("g_180002010").unwrap().evaluate(|_| None).unwrap(), 0x1_8000_2010);
        // A saved name wins over the spelling.
        assert_eq!(parse("sub_180001000").unwrap().evaluate(|_| Some(7)).unwrap(), 7);
    }

    #[test]
    fn unknown_names_say_so() {
        let error = parse("no_such_thing + 4").unwrap().evaluate(|_| None).unwrap_err();
        assert!(error.contains("no_such_thing"), "{error}");
    }

    #[test]
    fn subtraction_and_several_terms() {
        let expr = parse("main - 0x10 + 4").unwrap();
        assert_eq!(expr.evaluate(|_| Some(0x1000)).unwrap(), 0xff4);
        assert!(parse("0x10 - 0x20").unwrap().evaluate(|_| None).is_err(), "below zero");
        assert!(parse("ffffffffffffffff + 1").unwrap().evaluate(|_| None).is_err(), "past 64 bits");
    }

    #[test]
    fn cpp_and_msvc_names_stay_whole() {
        let expr = parse("std::vector<int, std::allocator<int> >::push_back + 8").unwrap();
        assert_eq!(expr.names().collect::<Vec<_>>(), ["std::vector<int, std::allocator<int> >::push_back"]);
        let expr = parse("?Create@CMainWnd@@QEAAHXZ").unwrap();
        assert_eq!(expr.names().collect::<Vec<_>>(), ["?Create@CMainWnd@@QEAAHXZ"]);
        assert_eq!(parse(".text+0x10").unwrap().names().collect::<Vec<_>>(), [".text"]);
    }

    #[test]
    fn malformed_input_is_explained() {
        assert!(parse("").is_err());
        assert!(parse("   ").is_err());
        assert!(parse("main 0x10").is_err(), "two terms need an operator");
        assert!(parse("main +").is_err());
        assert!(parse("main + + 4").is_err());
        assert!(parse("-4").is_err());
        assert!(parse("12xyz").is_err(), "a word starting with a digit is a number");
        assert!(parse("main * 2").is_err());
    }

    #[test]
    fn file_offsets_take_a_keyword() {
        for typed in ["file 0x400", "file:0x400", "file+0x400", "FILE 400", "file 0x200 + 0x200"] {
            let expr = parse(typed).unwrap();
            assert_eq!(expr.base, Base::FileOffset, "{typed}");
            assert_eq!(expr.evaluate(|_| None).unwrap(), 0x400, "{typed}");
        }
        assert!(parse("file").is_ok_and(|expr| expr.base == Base::Address), "a function named file");
        assert!(parse("file ").is_ok_and(|expr| expr.base == Base::Address));
        assert!(parse("file main").is_err());
        assert!(parse("filename + 4").is_ok_and(|expr| expr.base == Base::Address));
    }

    #[test]
    fn sections_map_addresses_and_file_offsets() {
        let mut layout = switch();
        assert_eq!(layout.headers, Some((0x1_8000_0000, 0x400)));
        assert_eq!(layout.section(0x1_8000_1030).map(|segment| segment.name.as_str()), Some(".text"));
        assert_eq!(layout.file_offset(0x1_8000_1030), Some(0x430));
        assert_eq!(layout.address_of_offset(0x430), Some(0x1_8000_1030));
        // The headers.
        assert_eq!(layout.file_offset(0x1_8000_0040), Some(0x40));
        assert_eq!(layout.address_of_offset(0x40), Some(0x1_8000_0040));
        assert!(!layout.contains(0x1_9000_0000));
        assert!(!layout.contains(0x1_7fff_ffff));
        // A section larger in memory than in the file (zero-filled data):
        // the rest has no file offset.
        layout.segments[2].memory_size = 0x100;
        assert_eq!(layout.section(0x1_8000_3080).map(|segment| segment.name.as_str()), Some(".pdata"));
        assert_eq!(layout.file_offset(0x1_8000_3080), None);
        assert_eq!(layout.file_offset(0x1_8000_3010), Some(0x810));
    }

    #[test]
    fn resolving_reports_the_section_and_outside_places() {
        let layout = switch();
        let resolved = resolve(&parse("file 0x430").unwrap(), &layout, |_| None).unwrap();
        assert_eq!(resolved, Resolved::Inside { address: 0x1_8000_1030, section: Some(".text".into()), file_offset: Some(0x430) });
        let resolved = resolve(&parse(".rdata + 8").unwrap(), &layout, |_| None).unwrap();
        assert!(matches!(resolved, Resolved::Inside { address: 0x1_8000_2008, .. }), "{resolved:?}");
        let outside = resolve(&parse("0x190000000").unwrap(), &layout, |_| None).unwrap();
        assert_eq!(outside, Resolved::Outside { address: 0x1_9000_0000 });
        assert_eq!(outside.message().unwrap(), "0x190000000 is outside the file.");
        let past = resolve(&parse("file 0x999999").unwrap(), &layout, |_| None).unwrap();
        assert_eq!(past, Resolved::OffsetOutside { offset: 0x99_9999 });
        assert!(past.message().is_some());
    }

    #[test]
    fn the_preview_joins_what_is_known() {
        assert_eq!(
            preview(Some("cmp rax, -1"), Some("detect_encoding"), Some(10), Some(".text")),
            "cmp rax, -1 \u{b7} detect_encoding, line 10 \u{b7} .text"
        );
        assert_eq!(preview(None, Some("g_flag"), None, Some(".data")), "g_flag \u{b7} .data");
        assert_eq!(preview(None, None, None, Some(".rsrc")), ".rsrc");
        assert_eq!(preview(Some(""), None, None, None), "");
    }
}
