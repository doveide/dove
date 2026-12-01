//! The bracket structure of a text, which tells an `edit` view where it is
//! (the opening lines of the blocks around the rows it shows).

use std::collections::BTreeSet;

// --------------------------------------------------------- block context

/// Bracket pairs spanning lines: `(opening line, closing line)`, 1-based.
/// Lexical: strings, character literals and comments are skipped.
pub fn bracket_pairs(lines: &[&str]) -> Vec<(u32, u32)> {
    #[derive(PartialEq)]
    enum Mode {
        Code,
        Block,
        Triple(u8),
        Template,
    }
    let mut mode = Mode::Code;
    let mut stack: Vec<(u8, u32)> = Vec::new();
    let mut pairs = Vec::new();
    for (index, text) in lines.iter().enumerate() {
        let line = index as u32 + 1;
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            let next = bytes.get(at + 1).copied();
            match mode {
                Mode::Block => {
                    if byte == b'*' && next == Some(b'/') {
                        mode = Mode::Code;
                        at += 1;
                    }
                }
                Mode::Triple(quote) => {
                    if bytes[at..].starts_with(&[quote; 3]) {
                        mode = Mode::Code;
                        at += 2;
                    }
                }
                Mode::Template => match byte {
                    b'\\' => at += 1,
                    b'`' => mode = Mode::Code,
                    _ => {}
                },
                Mode::Code => match byte {
                    b'/' if next == Some(b'/') => break,
                    b'/' if next == Some(b'*') => {
                        mode = Mode::Block;
                        at += 1;
                    }
                    b'#' if (at == 0 || bytes[at - 1].is_ascii_whitespace())
                        && next.is_none_or(|c| c == b' ' || c == b'\t') =>
                    {
                        break;
                    }
                    b'"' | b'\'' if bytes[at..].starts_with(&[byte; 3]) => {
                        mode = Mode::Triple(byte);
                        at += 2;
                    }
                    b'"' => at = skip_quoted(bytes, at, b'"'),
                    b'\'' => {
                        let is_lifetime = next.is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
                            && bytes.get(at + 2).is_some_and(|&c| c != b'\'');
                        if !is_lifetime && bytes[at + 1..].contains(&b'\'') {
                            at = skip_quoted(bytes, at, b'\'');
                        }
                    }
                    b'`' => mode = Mode::Template,
                    b'(' | b'[' | b'{' => stack.push((byte, line)),
                    b')' | b']' | b'}' => {
                        let open = match byte {
                            b')' => b'(',
                            b']' => b'[',
                            _ => b'{',
                        };
                        if let Some(depth) = stack.iter().rposition(|(kind, _)| *kind == open) {
                            let (_, start) = stack[depth];
                            stack.truncate(depth);
                            if start != line {
                                pairs.push((start, line));
                            }
                        }
                    }
                    _ => {}
                },
            }
            at += 1;
        }
    }
    pairs
}

/// The index of the closing quote of the string opening at `at` (or the
/// last byte when it does not close on this line).
fn skip_quoted(bytes: &[u8], at: usize, quote: u8) -> usize {
    let mut i = at + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            c if c == quote => return i,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// Most block-context rows added to one view.
const MAX_CONTEXT_ROWS: usize = 12;

/// Lines outside `window` that tell the model where it is: the other end
/// of a bracket pair with one end inside a run of the window, and the
/// opening lines of the blocks enclosing a run (innermost first).
pub fn block_context(lines: &[&str], window: &BTreeSet<u32>) -> Vec<u32> {
    if window.is_empty() || window.len() >= lines.len() {
        return Vec::new();
    }
    let pairs = bracket_pairs(lines);
    let runs = contiguous_runs(window);
    let mut picked: Vec<(u32, u32)> = Vec::new();
    for &(first, last) in &runs {
        let mut enclosing: Vec<(u32, u32)> = Vec::new();
        for &(open, close) in &pairs {
            let open_in = (first..=last).contains(&open);
            let close_in = (first..=last).contains(&close);
            if open_in && !close_in && !window.contains(&close) {
                picked.push((close.abs_diff(last), close));
            } else if close_in && !open_in && !window.contains(&open) {
                picked.push((first.abs_diff(open), open));
            } else if open < first && close > last && !window.contains(&open) {
                enclosing.push((open, close));
            }
        }
        enclosing.sort_by_key(|&(open, _)| std::cmp::Reverse(open));
        for (open, _) in enclosing.into_iter().take(3) {
            picked.push((first.abs_diff(open), open));
        }
    }
    picked.sort();
    let mut out: Vec<u32> = Vec::new();
    for (_, line) in picked {
        if !out.contains(&line) && out.len() < MAX_CONTEXT_ROWS {
            out.push(line);
        }
    }
    out.sort_unstable();
    out
}

/// `(first, last)` of each run of consecutive numbers.
pub fn contiguous_runs(lines: &BTreeSet<u32>) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &line in lines {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == line => *last = line,
            _ => runs.push((line, line)),
        }
    }
    runs
}
