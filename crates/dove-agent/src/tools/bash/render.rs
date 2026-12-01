//! The inline view of a command's output.
//!
//! Terminal noise is cleaned up line by line: carriage-return redraws keep
//! only their final state, escape sequences go, and runs of identical lines
//! fold into one with a count. Then the view keeps a head and a tail within
//! a budget that favors the tail when the command failed. Line numbers are
//! the artifact's (as `read` numbers it), so a footer's ranges can be read
//! from there directly.

use super::sink::{Body, Captured, HEAD_KEEP, TAIL_KEEP, TAIL_LINES, count_lines};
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
