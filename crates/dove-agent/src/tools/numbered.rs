//! Numbered lines as `read` and `edit` show them: `  12 | text`. The number
//! is right-aligned to the widest one shown (at least four columns, so most
//! files keep one width from start to end) and the text follows the bar and
//! one space exactly as it is in the file.

use std::collections::BTreeSet;

use super::util;

/// Longest line shown whole, in characters. Hand-written code stays under
/// 200; a line past 1,000 is minified or data, where the rest costs tokens
/// without helping. `raw: true` shows such lines whole.
pub const MAX_COLUMNS: usize = 1000;

/// The column width of line numbers up to `last`.
pub fn width(last: u32) -> usize {
    last.max(1).ilog10() as usize + 1
}

/// The number column for lines up to `last`: at least four wide.
pub fn padded(last: u32) -> usize {
    width(last).max(4)
}

/// One row.
pub fn row(line: u32, pad: usize, text: &str) -> String {
    marked_row(line, pad, '|', text)
}

/// One row with its own separator: `search` marks context rows with `:`.
pub fn marked_row(line: u32, pad: usize, mark: char, text: &str) -> String {
    if text.is_empty() { format!("{line:>pad$} {mark}") } else { format!("{line:>pad$} {mark} {text}") }
}

/// The row standing for lines left out where numbers skip.
pub fn gap(pad: usize) -> String {
    format!("{:>pad$} ┆", "…")
}

/// Rows for `lines` (1-based numbers into `all`), cut at [`MAX_COLUMNS`],
/// with a `…` row where numbers skip. Returns the body and the cut lines.
pub fn rows(all: &[&str], lines: &BTreeSet<u32>) -> (String, Vec<u32>) {
    let pad = padded(lines.last().copied().unwrap_or(1));
    let mut out = String::new();
    let mut cut = Vec::new();
    let mut previous: Option<u32> = None;
    for &line in lines {
        let Some(text) = all.get(line as usize - 1) else { continue };
        if previous.is_some_and(|previous| line > previous + 1) {
            out.push_str(&gap(pad));
            out.push('\n');
        }
        let (shown, was_cut) = util::truncate_chars(text, MAX_COLUMNS);
        if was_cut {
            cut.push(line);
        }
        out.push_str(&row(line, pad, &shown));
        out.push('\n');
        previous = Some(line);
    }
    out.pop();
    (out, cut)
}

/// `2,310`.
pub fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, c) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `12–14`, or `12` for one line.
pub fn span(first: u32, last: u32) -> String {
    if first == last { thousands(first as usize) } else { format!("{}–{}", thousands(first as usize), thousands(last as usize)) }
}

/// `4–9, 20` for a set of lines.
pub fn spans(lines: &BTreeSet<u32>) -> String {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &line in lines {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == line => *last = line,
            _ => runs.push((line, line)),
        }
    }
    runs.iter().map(|&(first, last)| span(first, last)).collect::<Vec<_>>().join(", ")
}

/// The number of a pasted row (`  12 | text` or `  12 |`), and its text.
fn pasted_row(line: &str) -> Option<(u32, &str)> {
    let rest = line.trim_start();
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 || digits > 9 {
        return None;
    }
    let number = rest[..digits].parse().ok()?;
    let after = rest[digits..].strip_prefix(" |")?;
    if after.is_empty() {
        return Some((number, ""));
    }
    after.strip_prefix(' ').map(|text| (number, text))
}

/// Whether `text` is rows copied from a `read` result rather than file
/// text: two or more lines, every line a numbered row, numbers counting up
/// by one. Such text is refused, never repaired.
pub fn looks_numbered(text: &str) -> bool {
    let mut previous: Option<u32> = None;
    let mut rows = 0;
    for line in text.lines() {
        let Some((number, _)) = pasted_row(line) else { return false };
        if previous.is_some_and(|previous| number != previous + 1) {
            return false;
        }
        previous = Some(number);
        rows += 1;
    }
    rows >= 2
}

/// What to say when [`looks_numbered`] refuses `field`.
pub fn numbered_refusal(field: &str) -> String {
    format!(
        "`{field}` holds numbered rows copied from a read result (`  12 | …`). Send the file text only, without the numbers and the bar."
    )
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn rows_align_numbers_and_mark_gaps() {
        let all = ["fn a() {", "", "}", "x", "y"];
        let (body, cut) = rows(&all, &BTreeSet::from([1, 2, 3, 5]));
        assert_eq!(body, "   1 | fn a() {\n   2 |\n   3 | }\n   … ┆\n   5 | y");
        assert!(cut.is_empty());
        let wide = "z".repeat(MAX_COLUMNS + 5);
        let (_, cut) = rows(&[wide.as_str()], &BTreeSet::from([1]));
        assert_eq!(cut, [1]);
    }

    #[test]
    fn numbers_read_with_separators_and_dashes() {
        assert_eq!(thousands(2310), "2,310");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000_000), "1,000,000");
        assert_eq!(span(1, 400), "1–400");
        assert_eq!(spans(&BTreeSet::from([4, 5, 6, 9])), "4–6, 9");
        assert_eq!(width(10_000), 5);
    }

    #[test]
    fn pasted_rows_are_recognized_and_plain_text_is_not() {
        assert!(looks_numbered("  12 | let a = 1;\n  13 |\n  14 | }"));
        assert!(!looks_numbered("  12 | let a = 1;"), "one row is not enough");
        assert!(!looks_numbered("  12 | a\n  14 | b"), "numbers must count up by one");
        assert!(!looks_numbered("| a | b |\n| - | - |"), "a markdown table is text");
        assert!(!looks_numbered("let a = 1;\nlet b = 2;"));
    }
}
