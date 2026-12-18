//! Which lines of the old text survive in the new one.
//!
//! The lines are interned (after the whitespace option has normalised them)
//! and aligned with `imara-diff`'s histogram algorithm, then its indent
//! heuristic slides each change to where a person would put it.
//!
//! Large inputs are aligned in pieces, for two reasons. A deadline can only
//! be checked between calls into `imara-diff`, so the calls have to be small.
//! And `imara-diff` 0.2 has one input it is quadratic on: long stretches in
//! which the only lines the two sides share are lines that occur very often
//! (two unrelated source files that share nothing but `}` and blank lines).
//! Its Myers fallback then rescans the stretch once per such line. Keeping
//! every call below a fixed size bounds that cost, so the whole alignment
//! stays linear in the size of the texts.
//!
//! A piece normally ends at a pair of adjacent lines that occur exactly once
//! in each text and are part of the longest run of such lines in the same
//! order (the anchors of a patience diff). Cutting there cannot separate
//! lines that belong together, and no change can slide across the cut. Where
//! a stretch has no such lines for longer than a piece may be, it is aligned
//! through a sliding window instead: each window is aligned, the first half
//! of the result is kept up to its last unchanged line, and the next window
//! starts there. That follows small edits in repetitive text; it cannot see
//! a move or an insertion larger than the window, which in text without any
//! distinctive line nothing could place with confidence anyway.

use std::borrow::Cow;
use std::ops::Range;
use std::time::Instant;

use imara_diff::{Algorithm, IndentHeuristic, IndentLevel, Interner, Token};

use crate::Whitespace;
use crate::lines::LineIndex;

/// Old and new lines between two cuts, when the texts are large enough to be
/// cut at all.
const PIECE_LINES: usize = 8192;

/// The most lines a piece may have on one side, once the lines its two sides
/// start and end with in common are set aside, and still be aligned in one
/// call. This bounds the quadratic case described above to a few tens of
/// milliseconds per piece.
const PIECE_CAP: usize = 8192;

/// The lines of each side that one step of the sliding window looks at.
const WINDOW: usize = 2048;

/// The result of aligning two texts.
pub(crate) struct Alignment {
    /// The changed runs in order: old lines and the new lines that replaced
    /// them. Runs are separated by at least one unchanged line.
    pub changes: Vec<(Range<usize>, Range<usize>)>,
    /// Whether the deadline passed before everything was aligned.
    pub approximate: bool,
}

/// What a line is compared by under `whitespace`.
pub(crate) fn key(line: &str, whitespace: Whitespace) -> Cow<'_, str> {
    match whitespace {
        Whitespace::Exact => Cow::Borrowed(line),
        Whitespace::IgnoreTrailing => Cow::Borrowed(line.trim_end()),
        Whitespace::IgnoreAmount => {
            let line = line.trim_end();
            let mut after_space = false;
            let normal = line.chars().all(|c| {
                let fine = !c.is_whitespace() || (c == ' ' && !after_space);
                after_space = c.is_whitespace();
                fine
            });
            if normal {
                return Cow::Borrowed(line);
            }
            let mut collapsed = String::with_capacity(line.len());
            let mut after_space = false;
            for c in line.chars() {
                if !c.is_whitespace() {
                    collapsed.push(c);
                } else if !after_space {
                    collapsed.push(' ');
                }
                after_space = c.is_whitespace();
            }
            Cow::Owned(collapsed)
        }
        Whitespace::IgnoreAll => {
            if line.contains(char::is_whitespace) {
                Cow::Owned(line.chars().filter(|c| !c.is_whitespace()).collect())
            } else {
                Cow::Borrowed(line)
            }
        }
    }
}

/// Whether two lines compare equal under `whitespace` without allocating when
/// they are already byte-identical.
fn lines_equal(a: &str, b: &str, whitespace: Whitespace) -> bool {
    if a == b {
        return true;
    }
    match whitespace {
        Whitespace::Exact => false,
        Whitespace::IgnoreTrailing => a.trim_end() == b.trim_end(),
        Whitespace::IgnoreAmount | Whitespace::IgnoreAll => key(a, whitespace) == key(b, whitespace),
    }
}

/// Align the lines of `old` with the lines of `new`.
pub(crate) fn align(
    old: &str,
    old_lines: &LineIndex,
    new: &str,
    new_lines: &LineIndex,
    whitespace: Whitespace,
    deadline: Option<Instant>,
) -> Alignment {
    // imara-diff counts lines in 31 bits. Texts beyond that are not source
    // files; they get the one answer that is always valid.
    if old_lines.len().max(new_lines.len()) >= i32::MAX as usize {
        let changes = vec![(0..old_lines.len(), 0..new_lines.len())];
        return Alignment { changes, approximate: true };
    }

    // Strip common prefix and suffix before interning so large files with
    // localized edits never hash or allocate for unchanged outer regions.
    let old_total = old_lines.len();
    let new_total = new_lines.len();
    let common_min = old_total.min(new_total);
    let mut head = 0usize;
    while head < common_min && lines_equal(old_lines.line(old, head), new_lines.line(new, head), whitespace) {
        head += 1;
    }
    let remaining = common_min - head;
    let mut tail = 0usize;
    while tail < remaining && lines_equal(old_lines.line(old, old_total - 1 - tail), new_lines.line(new, new_total - 1 - tail), whitespace)
    {
        tail += 1;
    }
    if head + tail == old_total && head + tail == new_total {
        return Alignment { changes: Vec::new(), approximate: false };
    }
    // Keep up to two unchanged context lines on each boundary so the indent
    // heuristic sees the same neighbours as it would on the whole file.
    let lead = head.min(2);
    let trail = tail.min(2);
    let old_base = head - lead;
    let new_base = head - lead;
    let old_slice_end = old_total - tail + trail;
    let new_slice_end = new_total - tail + trail;

    let mut interner = Interner::new((old_slice_end - old_base) + (new_slice_end - new_base));
    // The indentation of the first line that produced each token. Under the
    // whitespace options lines that compare equal can be indented
    // differently; the first one stands for all of them.
    let mut indents: Vec<IndentLevel> = Vec::new();
    let mut intern = |text, lines: &LineIndex, range: Range<usize>| -> Vec<Token> {
        range
            .map(|line| {
                let content = lines.line(text, line);
                let token = interner.intern(key(content, whitespace));
                if token.0 as usize == indents.len() {
                    indents.push(IndentLevel::for_ascii_line(content.bytes(), 8));
                }
                token
            })
            .collect()
    };
    let old_tokens = intern(old, old_lines, old_base..old_slice_end);
    let new_tokens = intern(new, new_lines, new_base..new_slice_end);

    let cuts = cuts(&old_tokens, &new_tokens, &indents);
    let ends = cuts.iter().map(|&(old, new)| (old + 2, new + 2)).chain([(old_tokens.len(), new_tokens.len())]);
    let mut aligner = Aligner::new(&old_tokens, &new_tokens, &indents, deadline);
    let (mut old_from, mut new_from) = (0, 0);
    let mut approximate = false;
    for (old_to, new_to) in ends {
        if aligner.expired() {
            aligner.coarse(old_from, new_from);
            approximate = true;
            break;
        }
        if !aligner.piece(old_from..old_to, new_from..new_to) {
            approximate = true;
            break;
        }
        // The next piece starts on the two anchor lines this one ended with,
        // so the indent heuristic sees the same neighbours either side of a
        // cut as it would in the whole text.
        (old_from, new_from) = (old_to.saturating_sub(2), new_to.saturating_sub(2));
    }
    let changes = aligner
        .changes
        .into_iter()
        .map(|(old_r, new_r)| (old_r.start + old_base..old_r.end + old_base, new_r.start + new_base..new_r.end + new_base))
        .collect();
    Alignment { changes, approximate }
}

/// Where to cut two large token lists into pieces: `(old, new)` positions of
/// the first of two adjacent anchor lines. Empty for inputs small enough to
/// align in one go.
fn cuts(old: &[Token], new: &[Token], indents: &[IndentLevel]) -> Vec<(usize, usize)> {
    if old.len() + new.len() <= 2 * PIECE_LINES {
        return Vec::new();
    }
    // Occurrences of each token per side, saturating at 2, and where the old
    // one is.
    let mut old_seen = vec![0u8; indents.len()];
    let mut new_seen = vec![0u8; indents.len()];
    let mut old_at = vec![0u32; indents.len()];
    for (at, token) in old.iter().enumerate() {
        let seen = &mut old_seen[token.0 as usize];
        *seen = seen.saturating_add(1).min(2);
        old_at[token.0 as usize] = at as u32;
    }
    for token in new {
        let seen = &mut new_seen[token.0 as usize];
        *seen = seen.saturating_add(1).min(2);
    }
    // Lines unique on both sides, in new order, as (old, new) positions.
    let unique: Vec<(u32, u32)> = new
        .iter()
        .enumerate()
        .filter(|(_, token)| old_seen[token.0 as usize] == 1 && new_seen[token.0 as usize] == 1)
        .map(|(at, token)| (old_at[token.0 as usize], at as u32))
        .collect();

    // The longest subsequence of them that is also in old order (patience
    // sorting): `tails[k]` is the entry ending the best run of length k + 1.
    let mut tails: Vec<u32> = Vec::new();
    let mut previous = vec![u32::MAX; unique.len()];
    for (entry, &(old_line, _)) in unique.iter().enumerate() {
        let length = tails.partition_point(|&tail| unique[tail as usize].0 < old_line);
        if length > 0 {
            previous[entry] = tails[length - 1];
        }
        if length == tails.len() {
            tails.push(entry as u32);
        } else {
            tails[length] = entry as u32;
        }
    }
    let mut anchors = Vec::with_capacity(tails.len());
    let mut entry = tails.last().copied().unwrap_or(u32::MAX);
    while entry != u32::MAX {
        anchors.push(unique[entry as usize]);
        entry = previous[entry as usize];
    }
    anchors.reverse();

    let blank = IndentLevel::for_ascii_line([], 8);
    let is_blank = |line: u32| indents[old[line as usize].0 as usize] == blank;
    let mut cuts = Vec::new();
    let (mut last_old, mut last_new) = (0, 0);
    for pair in anchors.windows(2) {
        let ((old_line, new_line), next) = (pair[0], pair[1]);
        let adjacent = next == (old_line + 1, new_line + 1);
        let far_enough = (old_line as usize - last_old) + (new_line as usize - last_new) >= PIECE_LINES;
        if adjacent && far_enough && !is_blank(old_line) && !is_blank(old_line + 1) {
            cuts.push((old_line as usize, new_line as usize));
            (last_old, last_new) = (old_line as usize, new_line as usize);
        }
    }
    cuts
}

/// Aligns pieces of two token lists and collects the changes.
struct Aligner<'a> {
    old: &'a [Token],
    new: &'a [Token],
    indents: &'a [IndentLevel],
    deadline: Option<Instant>,
    /// The changes found so far, in order.
    changes: Vec<(Range<usize>, Range<usize>)>,
    /// The changes of the last call to `run`.
    found: Vec<(Range<usize>, Range<usize>)>,
    diff: imara_diff::Diff,
    /// Each call renumbers the tokens of its piece from 0, because
    /// `imara-diff` allocates per distinct token: `renumbered` maps a token
    /// to its number in the current piece (`u32::MAX` when it has none) and
    /// `numbered` lists the tokens to reset afterwards.
    renumbered: Vec<u32>,
    numbered: Vec<u32>,
    piece_old: Vec<Token>,
    piece_new: Vec<Token>,
    piece_indents: Vec<IndentLevel>,
}

impl<'a> Aligner<'a> {
    fn new(old: &'a [Token], new: &'a [Token], indents: &'a [IndentLevel], deadline: Option<Instant>) -> Self {
        Self {
            old,
            new,
            indents,
            deadline,
            changes: Vec::new(),
            found: Vec::new(),
            diff: imara_diff::Diff::default(),
            renumbered: vec![u32::MAX; indents.len()],
            numbered: Vec::new(),
            piece_old: Vec::new(),
            piece_new: Vec::new(),
            piece_indents: Vec::new(),
        }
    }

    fn expired(&self) -> bool {
        self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// Record a change, joining it to the one before when they touch.
    fn push(&mut self, old: Range<usize>, new: Range<usize>) {
        if old.is_empty() && new.is_empty() {
            return;
        }
        match self.changes.last_mut() {
            Some(last) if last.0.end == old.start && last.1.end == new.start => {
                last.0.end = old.end;
                last.1.end = new.end;
            }
            _ => self.changes.push((old, new)),
        }
    }

    /// Everything from `(old_from, new_from)` to the end as one change,
    /// apart from the lines the two rests start and end with in common.
    fn coarse(&mut self, old_from: usize, new_from: usize) {
        let (old, new) = (&self.old[old_from..], &self.new[new_from..]);
        let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        self.push(old_from + head..self.old.len() - tail, new_from + head..self.new.len() - tail);
    }

    /// Align `old` with `new` in one call and leave the changes in
    /// `self.found`.
    fn run(&mut self, old: Range<usize>, new: Range<usize>) {
        self.piece_indents.clear();
        for (tokens, piece) in [(&self.old[old.clone()], &mut self.piece_old), (&self.new[new.clone()], &mut self.piece_new)] {
            piece.clear();
            for token in tokens {
                let number = &mut self.renumbered[token.0 as usize];
                if *number == u32::MAX {
                    *number = self.numbered.len() as u32;
                    self.numbered.push(token.0);
                    self.piece_indents.push(self.indents[token.0 as usize]);
                }
                piece.push(Token(*number));
            }
        }
        self.diff.compute_with(Algorithm::Histogram, &self.piece_old, &self.piece_new, self.numbered.len() as u32);
        let indents = &self.piece_indents;
        self.diff.postprocess_with(&self.piece_old, &self.piece_new, IndentHeuristic::new(|token: Token| indents[token.0 as usize]));
        self.found.clear();
        self.found.extend(self.diff.hunks().map(|hunk| {
            (
                old.start + hunk.before.start as usize..old.start + hunk.before.end as usize,
                new.start + hunk.after.start as usize..new.start + hunk.after.end as usize,
            )
        }));
        for token in self.numbered.drain(..) {
            self.renumbered[token as usize] = u32::MAX;
        }
    }

    /// Align one piece. Returns `false` when the deadline passed part-way;
    /// the rest of both texts is then already recorded as one change.
    fn piece(&mut self, old: Range<usize>, new: Range<usize>) -> bool {
        let (old_tokens, new_tokens) = (&self.old[old.clone()], &self.new[new.clone()]);
        let head = old_tokens.iter().zip(new_tokens).take_while(|(a, b)| a == b).count();
        let tail = old_tokens[head..].iter().rev().zip(new_tokens[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        let inner = (old.start + head..old.end - tail, new.start + head..new.end - tail);
        if inner.0.is_empty() && inner.1.is_empty() {
            return true;
        }
        let lead = head.min(2);
        let trail = tail.min(2);
        if inner.0.len().max(inner.1.len()) > PIECE_CAP {
            return self.windows(inner.0, inner.1, lead, trail);
        }
        self.run(inner.0.start - lead..inner.0.end + trail, inner.1.start - lead..inner.1.end + trail);
        for (old, new) in std::mem::take(&mut self.found) {
            self.push(old, new);
        }
        true
    }

    /// Align a stretch too long for one call by sliding a window over it.
    /// `lead` and `trail` are how many lines just before and just after the
    /// stretch are known to be unchanged; they are shown to the indent
    /// heuristic as context. Returns `false` when the deadline passed.
    fn windows(&mut self, old: Range<usize>, new: Range<usize>, lead: usize, trail: usize) -> bool {
        let (mut old_at, mut new_at, mut lead) = (old.start, new.start, lead);
        loop {
            if old_at == old.end || new_at == new.end {
                self.push(old_at..old.end, new_at..new.end);
                return true;
            }
            if self.expired() {
                self.coarse(old_at, new_at);
                return false;
            }
            let (old_to, new_to) = ((old_at + WINDOW).min(old.end), (new_at + WINDOW).min(new.end));
            let last = old_to == old.end && new_to == new.end;
            let trail = if last { trail } else { 0 };
            self.run(old_at - lead..old_to + trail, new_at - lead..new_to + trail);
            let found = std::mem::take(&mut self.found);
            if last {
                for (old, new) in found {
                    self.push(old, new);
                }
                return true;
            }

            // The far end of a window is cut off mid-text, so only its first
            // half is trusted: keep the changes up to the last unchanged
            // line there and start the next window after that line.
            let (old_trusted, new_trusted) = (old_at + WINDOW / 2, new_at + WINDOW / 2);
            let mut keep: Option<(usize, usize, usize)> = None;
            let (mut old_run, mut new_run) = (old_at - lead, new_at - lead);
            let runs = found.iter().map(|(old, new)| (old.start, old.end, new.end)).chain([(old_to, old_to, new_to)]);
            for (count, (run_end, old_next, new_next)) in runs.enumerate() {
                let run = run_end - old_run;
                let trusted = run.min(old_trusted.saturating_sub(old_run)).min(new_trusted.saturating_sub(new_run));
                if trusted > 0 {
                    keep = Some((old_run + trusted, new_run + trusted, count));
                }
                if trusted < run {
                    break;
                }
                (old_run, new_run) = (old_next, new_next);
            }
            let (old_kept, new_kept, count) =
                keep.map_or((old_at, new_at, 0), |(old, new, count)| (old.max(old_at), new.max(new_at), count));
            for (old, new) in found.into_iter().take(count) {
                self.push(old, new);
            }
            if (old_kept - old_at) + (new_kept - new_at) >= WINDOW / 2 {
                (old_at, new_at, lead) = (old_kept, new_kept, 1);
                continue;
            }
            // Next to nothing in the trusted half is unchanged. Call the
            // half changed and move on, but only on a side the window cut
            // off: lines of a side that fits may yet find their match.
            let old_next = if old_to < old.end { old_trusted.max(old_kept) } else { old_kept };
            let new_next = if new_to < new.end { new_trusted.max(new_kept) } else { new_kept };
            self.push(old_kept..old_next, new_kept..new_next);
            (old_at, new_at, lead) = (old_next, new_next, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// Intern `old` and `new` line by line and align them.
    fn changes(old: &[String], new: &[String]) -> Vec<(Range<usize>, Range<usize>)> {
        let (old, new) = (old.join("\n") + "\n", new.join("\n") + "\n");
        let (old_lines, new_lines) = (LineIndex::new(&old), LineIndex::new(&new));
        let alignment = align(&old, &old_lines, &new, &new_lines, Whitespace::Exact, None);
        assert!(!alignment.approximate);
        // Valid: what lies between the changes is the same on both sides.
        let (mut old_at, mut new_at) = (0, 0);
        for (old_range, new_range) in
            alignment.changes.iter().cloned().chain([(old_lines.len()..old_lines.len(), new_lines.len()..new_lines.len())])
        {
            assert_eq!(old_range.start - old_at, new_range.start - new_at);
            for offset in 0..old_range.start - old_at {
                assert_eq!(old_lines.line(&old, old_at + offset), new_lines.line(&new, new_at + offset));
            }
            (old_at, new_at) = (old_range.end, new_range.end);
        }
        alignment.changes
    }

    #[test]
    fn keys_follow_the_whitespace_option() {
        let line = "  let  x\t= 1;  ";
        assert_eq!(key(line, Whitespace::Exact), line);
        assert_eq!(key(line, Whitespace::IgnoreTrailing), "  let  x\t= 1;");
        assert_eq!(key(line, Whitespace::IgnoreAmount), " let x = 1;");
        assert_eq!(key(line, Whitespace::IgnoreAll), "letx=1;");
        assert!(matches!(key(" a b", Whitespace::IgnoreAmount), Cow::Borrowed(_)));
        assert!(matches!(key("ab", Whitespace::IgnoreAll), Cow::Borrowed(_)));
    }

    #[test]
    fn large_texts_are_cut_only_at_adjacent_unique_lines() {
        // Every line is unique and both sides agree, so cuts fall a piece apart.
        let tokens: Vec<Token> = (0..3 * PIECE_LINES as u32).map(Token).collect();
        let indents = vec![IndentLevel::for_ascii_line("x".bytes(), 8); tokens.len()];
        let cuts = cuts(&tokens, &tokens, &indents);
        let half = PIECE_LINES / 2;
        assert_eq!(cuts, [(half, half), (2 * half, 2 * half), (3 * half, 3 * half), (4 * half, 4 * half), (5 * half, 5 * half)]);

        // Nothing is unique: no cuts, one piece.
        let same = vec![Token(0); 3 * PIECE_LINES];
        assert!(super::cuts(&same, &same, &indents).is_empty());
    }

    /// Text in which no line is distinctive: a few lines repeated in a
    /// pattern that does not line up with itself when shifted.
    fn repetitive(count: usize) -> Vec<String> {
        (0..count).map(|line| format!("value = {};", (line * line + line / 7) % 5)).collect()
    }

    #[test]
    fn text_without_distinctive_lines_is_still_aligned_around_small_edits() {
        // Far more than one piece, and nothing to cut at, so this goes
        // through the sliding window.
        let old = repetitive(60_000);
        let mut new = old.clone();
        new[40_000] = "value = changed;".to_owned();
        new.insert(25_000, "value = inserted;".to_owned());
        new.remove(10_000);
        let changes = changes(&old, &new);
        let changed: usize = changes.iter().map(|(old, new)| old.len() + new.len()).sum();
        // The minimum is 4 changed lines (one removed, one added, one
        // replaced). The window may place the deletion among equal lines
        // differently, but it must not lose the alignment.
        assert!(changed <= 12, "{changed} changed lines in {} changes: {changes:?}", changes.len());
        assert!(changes.iter().any(|(_, new)| new.contains(&24_999)));
        assert!(changes.iter().any(|(old, new)| old.contains(&40_000) && new.contains(&40_000)));
    }

    #[test]
    fn a_large_insertion_between_distinctive_lines_is_one_change() {
        // The inserted stretch is longer than a piece may be and shares only
        // frequent lines with the rest.
        let old: Vec<String> = (0..2_000).map(|line| format!("distinct_{line}();")).collect();
        let mut new = old.clone();
        new.splice(1_000..1_000, repetitive(30_000));
        assert_eq!(changes(&old, &new), [(1_000..1_000, 1_000..31_000)]);
    }
}
