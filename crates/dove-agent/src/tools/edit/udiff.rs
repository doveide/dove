//! Unified diffs, applied by their context lines (the `@@` numbers are
//! only hints, and models get them wrong): each hunk's old side must be
//! found once after the previous hunk, exactly first, then ignoring
//! trailing spaces, then ignoring all whitespace differences.

use super::{
    outcome::{Failure, kind},
    replace::quote,
};
use crate::tools::util;

/// Character comparisons spent looking for where a missed hunk was meant
/// to go: about 20 ms of work.
const HINT_BUDGET: usize = 2_000_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HunkLine {
    Context(String),
    Removed(String),
    Added(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<HunkLine>,
}

/// One file of a diff. `None` paths are `/dev/null` (a created or deleted
/// file).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub hunks: Vec<Hunk>,
}

fn header_path(rest: &str, side: &str) -> Option<String> {
    // `--- a/src/x.rs\t2024-01-01 …`: the path ends at a tab.
    let path = rest.split('\t').next().unwrap_or(rest).trim();
    let path = path.strip_prefix('"').and_then(|path| path.strip_suffix('"')).unwrap_or(path);
    if path == "/dev/null" || path.is_empty() {
        return None;
    }
    Some(path.strip_prefix(side).unwrap_or(path).to_owned())
}

/// The files of `text`. Without `---`/`+++` headers the diff is for
/// `path`.
pub fn parse(text: &str, path: Option<&str>) -> Result<Vec<DiffFile>, Failure> {
    let normalized = util::normalize_to_lf(text);
    // The piece after a final newline is not a line of the diff.
    let lines: Vec<&str> = util::split_lines(&normalized);
    let mut files: Vec<DiffFile> = Vec::new();
    let mut at = 0usize;
    let fail = |line: usize, message: String| Failure::new(kind::ARGS, format!("`diff` line {}: {message}", line + 1));
    while at < lines.len() {
        let line = lines[at];
        if let Some(rest) = line.strip_prefix("--- ")
            && let Some(next) = lines.get(at + 1).and_then(|next| next.strip_prefix("+++ "))
        {
            files.push(DiffFile { old_path: header_path(rest, "a/"), new_path: header_path(next, "b/"), hunks: Vec::new() });
            at += 2;
            continue;
        }
        if line.starts_with("@@") {
            if files.is_empty() {
                let Some(path) = path else {
                    return Err(fail(at, "a hunk before any `--- a/path` / `+++ b/path` header; add the headers or send `path`.".into()));
                };
                files.push(DiffFile { old_path: Some(path.to_owned()), new_path: Some(path.to_owned()), hunks: Vec::new() });
            }
            let mut hunk = Hunk { header: line.to_owned(), lines: Vec::new() };
            at += 1;
            while at < lines.len() {
                let line = lines[at];
                if line.starts_with("@@") || (line.starts_with("--- ") && lines.get(at + 1).is_some_and(|next| next.starts_with("+++ "))) {
                    break;
                }
                match line.chars().next() {
                    Some(' ') => hunk.lines.push(HunkLine::Context(line[1..].to_owned())),
                    Some('-') => hunk.lines.push(HunkLine::Removed(line[1..].to_owned())),
                    Some('+') => hunk.lines.push(HunkLine::Added(line[1..].to_owned())),
                    Some('\\') => {}
                    // An empty context line whose leading space was lost.
                    None => hunk.lines.push(HunkLine::Context(String::new())),
                    Some(_) => {
                        // The end of the diff (git's trailer, prose after it) is fine.
                        if lines[at..].iter().all(|rest| !rest.starts_with(['+', '-', '@'])) {
                            break;
                        }
                        return Err(fail(
                            at,
                            format!("{} is not a hunk line: hunk lines start with a space (unchanged), `-` or `+`.", quote(line)),
                        ));
                    }
                }
                at += 1;
            }
            files.last_mut().expect("a file").hunks.push(hunk);
            continue;
        }
        // `diff --git`, `index …`, mode lines and anything before the first header.
        at += 1;
    }
    if files.is_empty() {
        return Err(Failure::new(kind::ARGS, "`diff` has no hunks: it needs `@@` lines followed by ` `, `-` and `+` lines."));
    }
    if let Some(file) = files
        .iter()
        .find(|file| file.hunks.is_empty() && file.old_path.is_some() && file.new_path.is_some() && file.old_path == file.new_path)
    {
        return Err(Failure::new(kind::ARGS, format!("`diff` has headers for {} but no hunks.", file.old_path.as_deref().unwrap_or(""))));
    }
    Ok(files)
}

/// The text a hunk adds, line by line.
pub fn added(hunk: &Hunk) -> impl Iterator<Item = &str> {
    hunk.lines.iter().filter_map(|line| match line {
        HunkLine::Added(text) => Some(text.as_str()),
        _ => None,
    })
}

fn loose(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` (LF) with `hunks` applied, and whether whitespace was ignored to
/// place any of them.
pub fn apply(text: &str, hunks: &[Hunk], display: &str) -> Result<(String, bool), Failure> {
    let lines = util::split_lines(text);
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 16);
    let mut cursor = 0usize;
    let mut loosely = false;
    for (number, hunk) in hunks.iter().enumerate() {
        let number = number + 1;
        let old: Vec<&str> = hunk
            .lines
            .iter()
            .filter_map(|line| match line {
                HunkLine::Context(text) | HunkLine::Removed(text) => Some(text.as_str()),
                HunkLine::Added(_) => None,
            })
            .collect();
        if old.is_empty() {
            if !lines.is_empty() {
                return Err(Failure::new(
                    kind::NO_MATCH,
                    format!(
                        "Hunk {number} (`{}`) for {display} has only `+` lines, so where it goes is unknown; include a few unchanged lines around it.",
                        hunk.header
                    ),
                ));
            }
            out.extend(added(hunk).map(str::to_owned));
            continue;
        }
        let find = |same: &dyn Fn(&str, &str) -> bool| -> Vec<usize> {
            (cursor..=lines.len().saturating_sub(old.len()))
                .filter(|&at| at + old.len() <= lines.len() && old.iter().enumerate().all(|(k, line)| same(lines[at + k], line)))
                .collect()
        };
        let mut found = find(&|a, b| a == b);
        if found.is_empty() {
            found = find(&|a, b| a.trim_end() == b.trim_end());
        }
        if found.is_empty() {
            found = find(&|a, b| loose(a) == loose(b));
            loosely |= !found.is_empty();
        }
        let at = match found.as_slice() {
            [at] => *at,
            [] => return Err(missed(number, hunk, &lines, &old, cursor, display)),
            many => {
                let places: Vec<String> = many.iter().take(4).map(|at| (at + 1).to_string()).collect();
                return Err(Failure::new(
                    kind::AMBIGUOUS_MATCH,
                    format!(
                        "Hunk {number} (`{}`) for {display} fits {} places (lines {}); add unchanged lines around it until it fits one.",
                        hunk.header,
                        many.len(),
                        places.join(", ")
                    ),
                ));
            }
        };
        out.extend(lines[cursor..at].iter().map(|line| (*line).to_owned()));
        let mut k = 0usize;
        for line in &hunk.lines {
            match line {
                // The file's own spelling of an unchanged line.
                HunkLine::Context(_) => {
                    out.push(lines[at + k].to_owned());
                    k += 1;
                }
                HunkLine::Removed(_) => k += 1,
                HunkLine::Added(text) => out.push(text.clone()),
            }
        }
        cursor = at + old.len();
    }
    out.extend(lines[cursor..].iter().map(|line| (*line).to_owned()));
    let mut new_text = out.join("\n");
    if !out.is_empty() && (text.ends_with('\n') || lines.is_empty()) {
        new_text.push('\n');
    }
    Ok((new_text, loosely))
}

/// A hunk found nowhere: the window most like it, and its first difference.
fn missed(number: usize, hunk: &Hunk, lines: &[&str], old: &[&str], cursor: usize, display: &str) -> Failure {
    let mut best: Option<(usize, usize)> = None;
    let mut spent = 0usize;
    for at in 0..=lines.len().saturating_sub(old.len()) {
        spent += old.len();
        if spent > HINT_BUDGET {
            break;
        }
        let score = old.iter().enumerate().filter(|(k, line)| lines.get(at + k).is_some_and(|have| loose(have) == loose(line))).count();
        if score > 0 && best.is_none_or(|(_, best)| score > best) {
            best = Some((at, score));
        }
    }
    let hint = match best {
        Some((at, score)) => {
            let differs = old.iter().enumerate().find(|(k, line)| lines.get(at + k).is_none_or(|have| loose(have) != loose(line)));
            let detail = differs.map_or(String::new(), |(k, line)| {
                format!(
                    "\nFirst difference, line {}:\n  diff: {}\n  file: {}",
                    at + k + 1,
                    quote(line),
                    quote(lines.get(at + k).copied().unwrap_or(""))
                )
            });
            format!(" Most alike: lines {}–{} ({score} of {} lines match).{detail}", at + 1, at + old.len(), old.len())
        }
        None => " No similar lines were found.".into(),
    };
    let after = if cursor > 0 { " after the previous hunk" } else { "" };
    Failure::new(
        kind::NO_MATCH,
        format!(
            "Hunk {number} (`{}`) for {display}: its unchanged and `-` lines aren't in the file{after}. Copy them from a fresh read.{hint}",
            hunk.header
        ),
    )
}
