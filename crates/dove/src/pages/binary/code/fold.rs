//! Folding the C: a block (`{` to its closing `}`, with any `else` arms)
//! folds to one line, and that line says what the folded lines do (frame
//! A3: "lines 17–34 folded: three early exits; v4 and v5 are set here").
//!
//! The summary's rule, from the folded lines alone:
//! 1. its exits: every `return` statement, "one early exit", "three early
//!    exits" ("exits" when the fold reaches the function's end);
//! 2. the variables it sets: a plain name on the left of `=` or a compound
//!    assignment (`v4 = …`, `uint32_t v5 = …`, `v1 += 1`), in the order
//!    they are first set; stores through a pointer or into an array are
//!    not variables. Three at most are named ("v1, v2, v3 and 4 more").
//! 3. with neither, the functions it calls (three at most);
//! 4. with none of these, the fold says only which lines it holds.

/// The text of a line without its comments and string literals: what the
/// brace and assignment rules read.
fn code_of(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => break,
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                out.push(' ');
            }
            '"' | '\'' => {
                let quote = c;
                let mut escaped = false;
                for c in chars.by_ref() {
                    if !escaped && c == quote {
                        break;
                    }
                    escaped = !escaped && c == '\\';
                }
                out.push_str("\"\"");
            }
            c => out.push(c),
        }
    }
    out
}

/// The braces a line opens minus those it closes.
fn depth_change(line: &str) -> i64 {
    code_of(line)
        .chars()
        .map(|c| match c {
            '{' => 1,
            '}' => -1,
            _ => 0,
        })
        .sum()
}

/// The lines (indices) a fold opened at `line` holds: from it to the line
/// where its braces close again. `None` when the line opens no block, or
/// its block does not close in `lines` (more pages to come).
pub fn block_at(lines: &[&str], line: usize) -> Option<std::ops::RangeInclusive<usize>> {
    let opens = code_of(lines.get(line)?).trim_end().ends_with('{');
    if !opens {
        return None;
    }
    let mut depth = depth_change(lines[line]);
    for (offset, text) in lines[line + 1..].iter().enumerate() {
        depth += depth_change(text);
        if depth <= 0 {
            let end = line + 1 + offset;
            return (end > line).then_some(line..=end);
        }
    }
    None
}

const WORDS: [&str; 11] = ["no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];

fn count(n: usize, one: &str, many: &str) -> String {
    let number = WORDS.get(n).map_or_else(|| n.to_string(), |word| (*word).to_owned());
    format!("{number} {}", if n == 1 { one } else { many })
}

/// "a", "a and b", "a, b and c", "a, b, c and 4 more".
fn listing(names: &[String]) -> String {
    const SHOWN: usize = 3;
    match names.len() {
        0 => String::new(),
        1 => names[0].clone(),
        n if n <= SHOWN => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
        n => format!("{} and {} more", names[..SHOWN].join(", "), n - SHOWN),
    }
}

fn is_identifier(word: &str) -> bool {
    word.starts_with(|c: char| c.is_alphabetic() || c == '_') && word.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The variable a statement sets, if it sets a plain one.
fn assigned(code: &str) -> Option<String> {
    let bytes = code.as_bytes();
    let mut at = 0;
    while let Some(offset) = code[at..].find('=') {
        let index = at + offset;
        let before = index.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(index + 1).copied();
        at = index + 1;
        let shift = code[..index].ends_with("<<") || code[..index].ends_with(">>");
        if after == Some(b'=') || (!shift && matches!(before, Some(b'=' | b'!' | b'<' | b'>'))) {
            // A comparison (`==`, `!=`, `<=`, `>=`).
            if after == Some(b'=') {
                at += 1;
            }
            continue;
        }
        let mut lhs = &code[..index];
        for op in ["<<", ">>", "+", "-", "*", "/", "%", "&", "|", "^"] {
            if let Some(rest) = lhs.strip_suffix(op) {
                lhs = rest;
                break;
            }
        }
        let lhs = lhs.trim();
        // Only the statement's own left side: after `else`, a `)` or a `{`.
        let lhs = lhs.rsplit([')', '{', ';']).next().unwrap_or(lhs).trim();
        let lhs = lhs.strip_prefix("else ").unwrap_or(lhs).trim();
        if lhs.contains(['*', '[', '(', '.', '&']) || lhs.contains("->") {
            return None;
        }
        let name = lhs.split_whitespace().last()?;
        return is_identifier(name).then(|| name.to_owned());
    }
    None
}

/// The functions a line calls: a name right before `(` that is no keyword.
fn calls(code: &str) -> Vec<String> {
    const NOT_CALLS: &[&str] = &["if", "while", "for", "switch", "return", "sizeof"];
    let mut out = Vec::new();
    for (index, _) in code.match_indices('(') {
        let before = code[..index].trim_end();
        let start = before.char_indices().rev().find(|(_, c)| !(c.is_alphanumeric() || *c == '_')).map_or(0, |(at, c)| at + c.len_utf8());
        let name = &before[start..];
        if is_identifier(name) && !NOT_CALLS.contains(&name) && !name.ends_with("_t") {
            out.push(name.to_owned());
        }
    }
    out
}

/// What a fold of `lines` (the folded lines' text) says, with the line
/// numbers it holds (from 1) and whether it reaches the function's end.
pub fn summary(first: usize, last: usize, lines: &[&str], at_end: bool) -> String {
    let held = if first == last { format!("line {first} folded") } else { format!("lines {first}\u{2013}{last} folded") };
    let mut exits = 0;
    let mut set: Vec<String> = Vec::new();
    let mut called: Vec<String> = Vec::new();
    for line in lines {
        let code = code_of(line);
        exits += code.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|word| *word == "return").count();
        for statement in code.split(';') {
            if let Some(name) = assigned(statement)
                && !set.contains(&name)
            {
                set.push(name);
            }
        }
        for name in calls(&code) {
            if !called.contains(&name) {
                called.push(name);
            }
        }
    }
    let mut parts = Vec::new();
    if exits > 0 {
        parts.push(if at_end { count(exits, "exit", "exits") } else { count(exits, "early exit", "early exits") });
    }
    match set.len() {
        0 => {}
        1 => parts.push(format!("{} is set here", set[0])),
        _ => parts.push(format!("{} are set here", listing(&set))),
    }
    if parts.is_empty() && !called.is_empty() {
        parts.push(format!("calls {}", listing(&called)));
    }
    if parts.is_empty() { held } else { format!("{held}: {}", parts.join("; ")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_block_folds_to_its_closing_brace_with_its_else_arms() {
        let lines = [
            "    if (v3 != 0) {",
            "        v1 = g_180005010;",
            "        if (v3 > 1) {",
            "            return 1; /* } */",
            "        }",
            "    } else {",
            "        v1 = 2;",
            "    }",
            "    return v1;",
        ];
        assert_eq!(block_at(&lines, 0), Some(0..=7));
        assert_eq!(block_at(&lines, 2), Some(2..=4), "braces in comments don't count");
        assert_eq!(block_at(&lines, 1), None, "the line opens no block");
        assert_eq!(block_at(&lines[..6], 0), None, "the block does not close yet");
    }

    #[test]
    fn the_summary_counts_exits_and_names_the_variables_set() {
        // A3's fold: three early exits; v4 and v5 are set here.
        let folded = [
            "    if (v2 == 0xffffffffffffffff) {",
            "        return 0;",
            "    }",
            "    uint32_t v4 = *(uint16_t*)(rsp - 0x20);",
            "    *(uint32_t*)(rsp - 0x28) = 0x80;",
            "    if (v4 == 0x7a7a) return 1;",
            "    v5 += 2;",
            "    if (v5 >= 3 && v4 != 0) {",
            "        return 2;",
            "    }",
        ];
        assert_eq!(summary(17, 34, &folded, false), "lines 17\u{2013}34 folded: three early exits; v4 and v5 are set here");
        assert_eq!(summary(5, 5, &["    return v1;"], true), "line 5 folded: one exit");
        let many = ["v1 = 1;", "v2 = 2;", "uint64_t v3 = 3;", "v4 = v1 == v2;", "v5 <<= 1;"];
        assert_eq!(summary(1, 5, &many, false), "lines 1\u{2013}5 folded: v1, v2, v3 and 2 more are set here");
        assert_eq!(
            summary(2, 4, &["    CloseHandle(v2);", "    if (f(1) > 0) {", "    }"], false),
            "lines 2\u{2013}4 folded: calls CloseHandle and f"
        );
        assert_eq!(summary(2, 3, &["    {", "    }"], false), "lines 2\u{2013}3 folded");
        assert_eq!(summary(1, 2, &["    s = \"return x = 1\";", "    *(v1) = 2;"], false), "lines 1\u{2013}2 folded: s is set here");
    }
}
