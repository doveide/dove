//! `replace`: exact text swapped for new text. Each `old` must match once
//! (unless `all`); when it matches nowhere exactly but exactly once with
//! indentation and trailing spaces ignored, that place is used and `new` is
//! re-indented to it. Each pair applies to the text the ones before it left.

use std::collections::BTreeSet;

use super::{
    args::Pair,
    outcome::{Failure, kind},
};
use crate::tools::{numbered, util};

/// Character comparisons the closest-match search may spend: about 30 ms,
/// enough for a 3,000-line file and a 10-line `old`.
const HINT_BUDGET: usize = 3_000_000;
/// Places an ambiguous `old` lists; past three the agent needs more context
/// lines, not more places.
const PLACES_SHOWN: usize = 3;

/// A line in a message: JSON-quoted, so spaces and tabs show.
pub fn quote(line: &str) -> String {
    util::json_quote(&util::truncate_chars(line, 160).0)
}

/// `text` with `pair` applied (`which` names it in messages: `edits[1]: `),
/// and a note when it matched loosely.
pub fn apply(text: &str, pair: &Pair, which: &str, display: &str) -> Result<(String, Option<String>), Failure> {
    let count = text.matches(pair.old.as_str()).count();
    match count {
        0 => match tolerant(text, &pair.old, &pair.new) {
            Tolerant::One(replaced) => Ok((
                replaced,
                Some(format!("{which}`old` matched with indentation or trailing spaces ignored; `new` was re-indented to fit.")),
            )),
            Tolerant::Many(places) => Err(Failure::new(
                kind::AMBIGUOUS_MATCH,
                format!(
                    "{which}`old` isn't in {display} exactly, and with indentation ignored it fits {} places (lines {}). Copy it exactly, with a line or two more so it fits one place.",
                    places.len(),
                    places.iter().map(|at| (at + 1).to_string()).collect::<Vec<_>>().join(", ")
                ),
            )),
            Tolerant::None => Err(no_match(which, display, text, &pair.old)),
        },
        1 => Ok((text.replacen(pair.old.as_str(), &pair.new, 1), None)),
        _ if pair.all => Ok((text.replace(pair.old.as_str(), &pair.new), None)),
        _ => Err(ambiguous(which, display, text, &pair.old, count)),
    }
}

enum Tolerant {
    One(String),
    Many(Vec<usize>),
    None,
}

fn leading(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Whole lines compared without indentation and trailing spaces.
fn tolerant(text: &str, old: &str, new: &str) -> Tolerant {
    let lines = util::split_lines(text);
    let old_lines: Vec<&str> = old.strip_suffix('\n').unwrap_or(old).split('\n').collect();
    if old_lines.iter().all(|line| line.trim().is_empty()) || old_lines.len() > lines.len() {
        return Tolerant::None;
    }
    let found: Vec<usize> = (0..=lines.len() - old_lines.len())
        .filter(|&at| old_lines.iter().enumerate().all(|(k, line)| lines[at + k].trim() == line.trim()))
        .collect();
    let at = match found.as_slice() {
        [] => return Tolerant::None,
        [at] => *at,
        _ => return Tolerant::Many(found),
    };
    // Shift `new` by the indentation difference of the first non-blank line.
    let first = old_lines.iter().position(|line| !line.trim().is_empty()).unwrap_or(0);
    let (want, have) = (leading(lines[at + first]), leading(old_lines[first]));
    let fit = |line: &str| -> String {
        if line.trim().is_empty() {
            return String::new();
        }
        match line.strip_prefix(have) {
            Some(rest) => format!("{want}{rest}"),
            None => line.to_owned(),
        }
    };
    let new_lines: Vec<String> =
        if new.is_empty() { Vec::new() } else { new.strip_suffix('\n').unwrap_or(new).split('\n').map(fit).collect() };
    let mut out: Vec<String> = lines[..at].iter().map(|line| (*line).to_owned()).collect();
    out.extend(new_lines);
    out.extend(lines[at + old_lines.len()..].iter().map(|line| (*line).to_owned()));
    let mut joined = out.join("\n");
    if !out.is_empty() && text.ends_with('\n') {
        joined.push('\n');
    }
    Tolerant::One(joined)
}

/// Levenshtein distance of two strings, by characters.
fn distance(a: &[char], b: &[char]) -> usize {
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut row = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            row[j + 1] = (previous[j] + usize::from(ca != cb)).min(previous[j + 1] + 1).min(row[j] + 1);
        }
        std::mem::swap(&mut previous, &mut row);
    }
    previous[b.len()]
}

/// "Not found": the closest window of as many lines, its current text,
/// and the first line that differs.
fn no_match(which: &str, display: &str, text: &str, old: &str) -> Failure {
    let lines = util::split_lines(text);
    let old_lines: Vec<&str> = old.strip_suffix('\n').unwrap_or(old).split('\n').collect();
    let old_chars: Vec<char> = old_lines.join("\n").chars().collect();
    let mut best: Option<(usize, f64)> = None;
    let mut spent = 0usize;
    if old_lines.len() <= lines.len() {
        for at in 0..=lines.len() - old_lines.len() {
            let window: Vec<char> = lines[at..at + old_lines.len()].join("\n").chars().collect();
            spent += window.len() * old_chars.len();
            if spent > HINT_BUDGET {
                break;
            }
            let longest = window.len().max(old_chars.len()).max(1);
            let score = 1.0 - distance(&old_chars, &window) as f64 / longest as f64;
            if score > 0.5 && best.is_none_or(|(_, best)| score > best) {
                best = Some((at, score));
            }
        }
    }
    let hint = match best {
        Some((at, score)) => {
            let first = at as u32 + 1;
            let last = (at + old_lines.len()) as u32;
            let differs = old_lines.iter().enumerate().find(|(k, line)| lines.get(at + k).is_none_or(|have| have != *line));
            let detail = differs.map_or(String::new(), |(k, line)| {
                format!(
                    "\nFirst difference, line {}:\n  old:  {}\n  file: {}",
                    at + k + 1,
                    quote(line),
                    quote(lines.get(at + k).copied().unwrap_or(""))
                )
            });
            let rows: BTreeSet<u32> = (first..=last.min(first + 11)).collect();
            format!(
                " The closest text is lines {} ({:.0}% alike):\n{}{detail}",
                numbered::span(first, last),
                score * 100.0,
                numbered::rows(&lines, &rows).0
            )
        }
        None => " Nothing in it is close. Read the file and copy `old` from it, indentation included.".into(),
    };
    Failure::new(kind::NO_MATCH, format!("{which}`old` is not in {display}.{hint}"))
}

fn ambiguous(which: &str, display: &str, text: &str, old: &str, count: usize) -> Failure {
    let lines = util::split_lines(text);
    let mut places = Vec::new();
    let mut from = 0usize;
    while let Some(found) = text[from..].find(old) {
        let at = from + found;
        places.push(text[..at].matches('\n').count() as u32 + 1);
        from = at + old.len().max(1);
        if places.len() == PLACES_SHOWN {
            break;
        }
    }
    let shown: Vec<String> =
        places.iter().map(|&line| numbered::rows(&lines, &(line.saturating_sub(1).max(1)..=line + 1).collect()).0).collect();
    Failure::new(
        kind::AMBIGUOUS_MATCH,
        format!(
            "{which}`old` appears {count} times in {display}. Add a line or two around it so it appears once, or set `all: true` to change every one. The first places:\n{}",
            shown.join("\n\n")
        ),
    )
}
