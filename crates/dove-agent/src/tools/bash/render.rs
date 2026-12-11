//! The inline view of a command's output.
//!
//! Terminal noise is cleaned up line by line: carriage-return redraws keep
//! only their final state, escape sequences go, and runs of identical lines
//! fold into one with a count. Then the view keeps a head and a tail within
//! a budget that favors the tail when the command failed. Line numbers are
//! the artifact's (as `read` numbers it), so a footer's ranges can be read
//! from there directly.

use std::collections::BTreeMap;

use super::{
    classify::OutputKind,
    sink::{Body, Captured, HEAD_KEEP, TAIL_KEEP, TAIL_LINES, count_lines},
};
use crate::tools::util::{format_bytes, truncate_bytes};

/// Runs of at least this many identical lines fold into one.
const FOLD_RUN: usize = 3;

/// The widest line shown inline, in bytes. 1 KiB holds a whole compiler
/// diagnostic, stack frame, URL-laden log line or JSON log record; lines
/// longer than that are nearly always minified code, base64 or data dumps,
/// which cost tokens without telling the model much, and three of them
/// would already eat a tenth of the failure budget. The artifact keeps them
/// whole for `read`.
pub(crate) const MAX_LINE_BYTES: usize = 1024;

/// One cleaned line, or a folded run of identical ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    pub text: String,
    /// The first artifact line it stands for.
    pub first: usize,
    /// How many artifact lines it stands for.
    pub lines: usize,
    /// How many raw bytes it stands for.
    pub bytes: usize,
    /// How many identical lines were folded into it (1: none).
    pub repeats: usize,
}

impl Line {
    fn last(&self) -> usize {
        self.first + self.lines - 1
    }

    fn display(&self) -> String {
        match (self.repeats, self.text.is_empty()) {
            (1, _) => self.text.clone(),
            (n, true) => format!("[{n} blank lines]"),
            (n, false) => format!("{} [×{n}]", self.text),
        }
    }
}

/// Byte and line limits of each half of the inline view.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Budget {
    pub head_bytes: usize,
    pub head_lines: usize,
    pub tail_bytes: usize,
    pub tail_lines: usize,
}

/// A command that succeeded: about 16 KiB (some 4k tokens) in all. Its
/// output mostly confirms what was expected, so a short head (what it set
/// out to do) and a somewhat longer tail (its summary) are enough; the
/// artifact holds the rest.
pub(crate) const PASSED: Budget = Budget { head_bytes: 6 * 1024, head_lines: 80, tail_bytes: 10 * 1024, tail_lines: 120 };
/// A failed, timed-out or cancelled command: twice that, 32 KiB, because
/// the model has to act on it. Errors and the last thing before a hang sit
/// at the end, so the head keeps only the opening lines and the tail gets
/// the rest, room for a long compiler error or test failure listing.
pub(crate) const FAILED: Budget = Budget { head_bytes: 2 * 1024, head_lines: 30, tail_bytes: 30 * 1024, tail_lines: 400 };

// A spilled capture keeps only a head and a tail in memory; each must hold
// at least what the larger budget can show.
const _: () = assert!(
    PASSED.head_bytes <= HEAD_KEEP
        && FAILED.head_bytes <= HEAD_KEEP
        && PASSED.tail_bytes <= TAIL_KEEP
        && FAILED.tail_bytes <= TAIL_KEEP
        && PASSED.tail_lines <= TAIL_LINES
        && FAILED.tail_lines <= TAIL_LINES
);

/// What the inline view shows.
#[derive(Debug, Default)]
pub(crate) struct View {
    pub body: String,
    /// Set when the middle was left out.
    pub elided: Option<Elided>,
    /// Artifact lines (first line of each shown line) cut to the column cap.
    pub cut: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Elided {
    pub head_end: usize,
    pub tail_start: usize,
    pub total: usize,
    pub lines: usize,
    pub bytes: usize,
}

impl View {
    /// The view needs the artifact to be complete.
    pub(crate) fn needs_artifact(&self) -> bool {
        self.elided.is_some() || !self.cut.is_empty()
    }
}

/// The inline view of `captured` within `budget`, using shape-aware truncation
/// when the classified output kind benefits from structural summaries (`Diff`,
/// `Json`, `Paths`, `Matches`).
pub(crate) fn view_classified(captured: &Captured, budget: Budget, kind: &OutputKind) -> View {
    let mut base = view(captured, budget);
    if base.elided.is_none() {
        return base;
    }
    let (raw_sample, is_split) = match &captured.body {
        Body::Whole(text) => (text.as_str(), false),
        Body::Split { head, .. } => (head.as_str(), true),
    };
    // Strip ANSI escape sequences before parsing so colored output (`git -c color.ui=always`,
    // `rg --color=always`, `jq -C`) parses cleanly and never leaks ANSI codes into summaries.
    let cleaned = strip_ansi_lines(raw_sample);
    let header_note = match kind {
        OutputKind::Diff => summarize_diff_structure(&cleaned, is_split),
        OutputKind::Json => summarize_json_structure(&cleaned, is_split),
        OutputKind::Paths => summarize_path_groups(&cleaned, false, is_split),
        OutputKind::Matches => summarize_path_groups(&cleaned, true, is_split),
        _ => None,
    };
    if let Some(note) = header_note {
        base.body = format!("{note}\n{}", base.body);
    }
    base
}

fn strip_ansi_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in clean(raw, 1, false) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line.text);
    }
    out
}

fn summarize_diff_structure(text: &str, is_split: bool) -> Option<String> {
    let mut files = Vec::new();
    let mut total_files = 0usize;
    let mut hunks = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            total_files += 1;
            if let Some(b) = rest.split_whitespace().nth(1) {
                let clean = b.strip_prefix("b/").unwrap_or(b);
                if files.len() < 12 {
                    files.push(clean.to_owned());
                }
            }
        } else if line.starts_with("@@ ") {
            hunks += 1;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            removed += 1;
        }
    }
    if total_files == 0 && hunks == 0 {
        return None;
    }
    let more = total_files.saturating_sub(files.len());
    let file_list = if files.is_empty() {
        String::new()
    } else if more > 0 {
        format!(" ({}, +{more} more)", files.join(", "))
    } else {
        format!(" ({})", files.join(", "))
    };
    let label = if is_split { "diff head preview" } else { "diff summary" };
    Some(format!("[{label}: {} file(s){file_list}, {hunks} hunk(s), +{added}/-{removed}]", total_files.max(1)))
}

fn summarize_json_structure(text: &str, is_split: bool) -> Option<String> {
    let trimmed = text.trim();
    if !is_split && let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return match value {
            serde_json::Value::Object(map) => {
                let keys: Vec<&str> = map.keys().take(12).map(String::as_str).collect();
                let more = map.len().saturating_sub(keys.len());
                let suffix = if more > 0 { format!(", +{more} more") } else { String::new() };
                Some(format!("[json object: {} key(s): {}{suffix}]", map.len(), keys.join(", ")))
            }
            serde_json::Value::Array(items) => {
                let sample = items
                    .first()
                    .and_then(serde_json::Value::as_object)
                    .map(|m| {
                        let ks: Vec<&str> = m.keys().take(8).map(String::as_str).collect();
                        format!("; item keys: {}", ks.join(", "))
                    })
                    .unwrap_or_default();
                Some(format!("[json array: {} item(s){sample}]", items.len()))
            }
            _ => None,
        };
    }
    // Fallback for truncated split JSON head: extract top-level quoted keys seen so far.
    let mut keys = Vec::new();
    for line in trimmed.lines().take(80) {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix('"')
            && let Some(end) = rest.find("\":")
        {
            let key = &rest[..end];
            if !key.is_empty() && key.len() <= 40 && !keys.contains(&key) {
                keys.push(key);
                if keys.len() >= 10 {
                    break;
                }
            }
        }
    }
    let label = if is_split { "json head preview keys" } else { "json keys seen" };
    (!keys.is_empty()).then(|| format!("[{label}: {}]", keys.join(", ")))
}

/// Extract the path prefix from a `Paths` or `Matches` line, preserving Windows
/// drive letters (`C:\...`) and ignoring `ls -la` long-listing metadata/timestamps.
fn extract_group_dir(line: &str, is_matches: bool) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with("total ") {
        return None;
    }
    // `ls -la` lines start with a 10-char Unix mode like `drwxr-xr-x` or `-rw-r--r--`;
    // skip grouping those rather than mis-splitting timestamps (`12:34`) into `(root)`.
    let bytes = t.as_bytes();
    if !is_matches
        && bytes.len() >= 10
        && matches!(bytes[0], b'd' | b'-' | b'l' | b'c' | b'b' | b'p' | b's')
        && bytes[1..10].iter().all(|b| matches!(b, b'r' | b'w' | b'x' | b'-' | b's' | b'S' | b't' | b'T'))
    {
        return None;
    }
    let path_raw = if is_matches {
        // For `Matches` (`path:line:text`), skip a leading Windows drive colon (`C:`).
        let search_from = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' { 2 } else { 0 };
        match t[search_from..].find(':') {
            Some(rel) => &t[..search_from + rel],
            None => t,
        }
    } else {
        t
    };
    let normalized = path_raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    // Strip Windows drive root `C:/` so `C:\dev\app\main.rs` groups under `dev/` (or `C:/dev/`).
    let (prefix, rest) = if trimmed.len() >= 3 && trimmed.as_bytes()[0].is_ascii_alphabetic() && trimmed[1..].starts_with(":/") {
        (&trimmed[..3], &trimmed[3..])
    } else {
        ("", trimmed)
    };
    let dir = match rest.split_once('/') {
        Some((head, _)) if !head.is_empty() => format!("{prefix}{head}/"),
        _ => "(root)".to_owned(),
    };
    Some(dir)
}

fn summarize_path_groups(text: &str, is_matches: bool, is_split: bool) -> Option<String> {
    let mut dirs: BTreeMap<String, usize> = BTreeMap::new();
    let mut total = 0usize;
    for line in text.lines() {
        let Some(dir) = extract_group_dir(line, is_matches) else { continue };
        *dirs.entry(dir).or_insert(0) += 1;
        total += 1;
    }
    if total < 10 || dirs.is_empty() {
        return None;
    }
    let mut ranked: Vec<(String, usize)> = dirs.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<String> = ranked.into_iter().take(8).map(|(d, c)| format!("{d} ({c})")).collect();
    let label = if is_split { "path groups head preview" } else { "path groups" };
    Some(format!("[{label} ({total} entries): {}]", top.join(", ")))
}

/// The inline view of `captured` within `budget`.
pub(crate) fn view(captured: &Captured, budget: Budget) -> View {
    match &captured.body {
        Body::Whole(text) => {
            let lines = clean(text, 1, false);
            let shown: Vec<Shown> = lines.iter().map(Shown::new).collect();
            let size: usize = shown.iter().map(Shown::size).sum();
            if size <= budget.head_bytes + budget.tail_bytes && shown.len() <= budget.head_lines + budget.tail_lines {
                return assemble(&shown, &[], None);
            }
            select(&shown, &shown, budget, captured)
        }
        Body::Split { head, tail } => {
            let head_lines = clean(head, 1, true);
            let tail_first = captured.lines.saturating_sub(count_lines(tail)) + 1;
            let tail_lines = clean(tail, tail_first, false);
            let head: Vec<Shown> = head_lines.iter().map(Shown::new).collect();
            let tail: Vec<Shown> = tail_lines.iter().map(Shown::new).collect();
            select(&head, &tail, budget, captured)
        }
    }
}

/// A line as shown: display text capped at the column limit.
struct Shown<'a> {
    line: &'a Line,
    text: String,
    cut: bool,
}

impl<'a> Shown<'a> {
    fn new(line: &'a Line) -> Self {
        let display = line.display();
        let (text, cut) = truncate_bytes(&display, MAX_LINE_BYTES);
        Shown { line, text: text.into_owned(), cut }
    }

    fn size(&self) -> usize {
        self.text.len() + 1
    }
}

/// The head of `head` and the tail of `tail` within `budget`, without
/// showing any artifact line twice.
fn select(head: &[Shown], tail: &[Shown], budget: Budget, captured: &Captured) -> View {
    let mut used = 0;
    let mut head_count = 0;
    for shown in head {
        if head_count >= budget.head_lines || used + shown.size() > budget.head_bytes {
            break;
        }
        used += shown.size();
        head_count += 1;
    }
    let head = &head[..head_count];
    let head_end = head.last().map_or(0, |shown| shown.line.last());
    let mut used = 0;
    let mut tail_start = tail.len();
    for (index, shown) in tail.iter().enumerate().rev() {
        if shown.line.first <= head_end || tail.len() - index > budget.tail_lines || used + shown.size() > budget.tail_bytes {
            break;
        }
        used += shown.size();
        tail_start = index;
    }
    let tail = &tail[tail_start..];
    let next = tail.first().map_or(captured.lines + 1, |shown| shown.line.first);
    let elided = (next > head_end + 1).then(|| {
        let covered: usize = head.iter().chain(tail).map(|shown| shown.line.bytes).sum();
        Elided {
            head_end,
            tail_start: next,
            total: captured.lines,
            lines: next - head_end - 1,
            bytes: captured.bytes.saturating_sub(covered),
        }
    });
    assemble(head, tail, elided)
}

fn assemble(head: &[Shown], tail: &[Shown], elided: Option<Elided>) -> View {
    let mut view = View { body: String::new(), elided, cut: Vec::new() };
    let emit = |view: &mut View, shown: &Shown| {
        view.body.push_str(&shown.text);
        view.body.push('\n');
        if shown.cut {
            view.cut.push(shown.line.first);
        }
    };
    head.iter().for_each(|shown| emit(&mut view, shown));
    if let Some(elided) = &elided {
        let what = if elided.lines > 1 {
            format!("{} lines, {}", elided.lines, format_bytes(elided.bytes))
        } else {
            format!("1 line, {}", format_bytes(elided.bytes))
        };
        view.body.push_str(&format!("[... {what} not shown ...]\n"));
    }
    tail.iter().for_each(|shown| emit(&mut view, shown));
    while view.body.ends_with('\n') {
        view.body.pop();
    }
    view
}

/// Cleans `raw` into lines numbered from `first`. With `drop_partial`, a last
/// line without its newline is left out (the text was cut there), unless it
/// is the only one.
pub(crate) fn clean(raw: &str, first: usize, drop_partial: bool) -> Vec<Line> {
    let mut pieces: Vec<&str> = raw.split_inclusive('\n').collect();
    if drop_partial && pieces.len() > 1 && pieces.last().is_some_and(|last| !last.ends_with('\n')) {
        pieces.pop();
    }
    let mut out: Vec<Line> = Vec::new();
    let mut number = first;
    for piece in pieces {
        let lines = count_lines(piece);
        let content = piece.strip_suffix('\n').unwrap_or(piece);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let text = render_line(content);
        let line = Line { text, first: number, lines, bytes: piece.len(), repeats: 1 };
        number += lines;
        out.push(line);
    }
    fold(out)
}

/// Folds runs of [`FOLD_RUN`] or more identical lines.
fn fold(lines: Vec<Line>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::with_capacity(lines.len());
    let mut lines = lines.into_iter().peekable();
    while let Some(mut line) = lines.next() {
        let mut run = Vec::new();
        while let Some(same) = lines.next_if(|next| next.text == line.text) {
            run.push(same);
        }
        if run.len() + 1 >= FOLD_RUN {
            for same in run {
                line.lines += same.lines;
                line.bytes += same.bytes;
                line.repeats += 1;
            }
            out.push(line);
        } else {
            out.push(line);
            out.extend(run);
        }
    }
    out
}

/// The final state of one terminal line: `\r` returns to column 0 and later
/// text overwrites, backspace steps back, erase-in-line and cursor-column
/// sequences apply, every other escape sequence and control character goes.
pub(crate) fn render_line(raw: &str) -> String {
    if !raw.chars().any(|c| c.is_control() && c != '\t') {
        return raw.to_owned();
    }
    let mut cells: Vec<char> = Vec::with_capacity(raw.len());
    let mut cursor = 0usize;
    let mut redrawn = false;
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                cursor = 0;
                redrawn = true;
            }
            '\u{8}' => cursor = cursor.saturating_sub(1),
            '\u{1b}' => match chars.next() {
                Some('[') => csi(&mut chars, &mut cells, &mut cursor, &mut redrawn),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                Some(next) if ('\u{20}'..='\u{2f}').contains(&next) => {
                    // Intermediates, then one final character.
                    while chars.next_if(|c| ('\u{20}'..='\u{2f}').contains(c)).is_some() {}
                    chars.next();
                }
                _ => {}
            },
            '\u{9b}' => csi(&mut chars, &mut cells, &mut cursor, &mut redrawn),
            '\u{9d}' => skip_string(&mut chars),
            '\t' => put(&mut cells, &mut cursor, '\t'),
            c if c.is_control() => {}
            c => put(&mut cells, &mut cursor, c),
        }
    }
    let mut line: String = cells.into_iter().collect();
    if redrawn {
        line.truncate(line.trim_end().len());
    }
    line
}

fn put(cells: &mut Vec<char>, cursor: &mut usize, c: char) {
    if *cursor < cells.len() {
        cells[*cursor] = c;
    } else {
        cells.resize(*cursor, ' ');
        cells.push(c);
    }
    *cursor += 1;
}

/// A control sequence after `ESC [`: parameters, intermediates, final byte.
fn csi(chars: &mut std::iter::Peekable<std::str::Chars>, cells: &mut Vec<char>, cursor: &mut usize, redrawn: &mut bool) {
    let mut params = String::new();
    while let Some(c) = chars.next_if(|c| ('\u{30}'..='\u{3f}').contains(c)) {
        params.push(c);
    }
    while chars.next_if(|c| ('\u{20}'..='\u{2f}').contains(c)).is_some() {}
    let Some(last) = chars.next_if(|c| ('\u{40}'..='\u{7e}').contains(c)) else { return };
    let number = |default: usize| params.split(';').next().and_then(|n| n.parse::<usize>().ok()).unwrap_or(default);
    match last {
        // Erase in line: to the end, to the start, or all of it.
        'K' => {
            *redrawn = true;
            match number(0) {
                0 => cells.truncate(*cursor),
                1 => cells.iter_mut().take(*cursor + 1).for_each(|cell| *cell = ' '),
                _ => cells.clear(),
            }
        }
        // Cursor to column, forward, back.
        'G' => *cursor = number(1).max(1) - 1,
        'C' => *cursor += number(1).max(1),
        'D' => *cursor = cursor.saturating_sub(number(1).max(1)),
        _ => {}
    }
}

/// An OSC, DCS or similar string, up to BEL or `ESC \`.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars>) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' => {
                chars.next_if_eq(&'\\');
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_diff_counts_all_files_and_strips_ansi_and_labels_split_preview() {
        let mut diff = String::new();
        for i in 0..15 {
            diff.push_str(&format!("\x1b[1mdiff --git a/src/f{i}.rs b/src/f{i}.rs\x1b[0m\n@@ -1,1 +1,2 @@\n+let x = {i};\n"));
        }
        let cleaned = strip_ansi_lines(&diff);
        let whole = summarize_diff_structure(&cleaned, false).unwrap();
        assert!(whole.starts_with("[diff summary: 15 file(s) (src/f0.rs"), "{whole}");
        assert!(whole.contains("+3 more)"), "{whole}");
        assert!(!whole.contains("\x1b["), "{whole}");

        let split = summarize_diff_structure(&cleaned, true).unwrap();
        assert!(split.starts_with("[diff head preview: 15 file(s)"), "{split}");
    }

    #[test]
    fn summarize_path_groups_handles_windows_paths_and_skips_ls_long_listings() {
        let mut win_matches = String::new();
        for i in 0..12 {
            win_matches.push_str(&format!("C:\\dev\\app\\src\\f{i}.rs:10:pub fn run()\n"));
        }
        let summary = summarize_path_groups(&win_matches, true, false).unwrap();
        assert!(summary.contains("C:/dev/ (12)"), "{summary}");

        let mut ls_long = String::from("total 48\n");
        for i in 0..12 {
            ls_long.push_str(&format!("-rw-r--r--  1 user staff  123 Dec 11 12:34 file_{i}.rs\n"));
        }
        assert!(summarize_path_groups(&ls_long, false, false).is_none());
    }
}
