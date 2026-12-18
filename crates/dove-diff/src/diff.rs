//! The diff of two texts as rows, blocks, folds and hunks.

use std::collections::HashMap;
use std::ops::Range;
use std::time::Instant;

use crate::align::{Alignment, align};
use crate::fnv1a;
use crate::lines::{LineEnding, LineIndex};
use crate::pair::pair_lines;
use crate::words::{Emphasis, emphasize};

/// One of the two texts of a diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// The text before the change.
    Old,
    /// The text after the change.
    New,
}

impl Side {
    /// The other side.
    pub fn other(self) -> Side {
        match self {
            Side::Old => Side::New,
            Side::New => Side::Old,
        }
    }
}

/// Which whitespace differences make two lines different.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Whitespace {
    /// Every byte counts.
    #[default]
    Exact,
    /// Whitespace at the end of a line does not count.
    IgnoreTrailing,
    /// A run of whitespace equals any other run of whitespace, and
    /// whitespace at the end of a line does not count (git's `-b`). Adding
    /// whitespace where there was none still counts.
    IgnoreAmount,
    /// Whitespace does not count at all (git's `-w`).
    IgnoreAll,
}

/// How to compare two texts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffOptions {
    /// Which whitespace differences count.
    pub whitespace: Whitespace,
    /// When set, a change that only adds or removes blank lines does not
    /// count: its rows are still there, marked [`Row::ignored`], but it is
    /// not a block, is not counted, and folds like unchanged text.
    pub ignore_blank_lines: bool,
    /// When to stop refining. A diff that runs into its deadline is still
    /// complete and valid, only coarser; see [`Diff::is_approximate`].
    pub deadline: Option<Instant>,
}

/// What a row of the unified view is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// A line both texts have.
    Context,
    /// A line only the old text has.
    Removed,
    /// A line only the new text has.
    Added,
}

/// A removed line and the added line it turned into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Pair {
    /// The removed line, in the old text.
    pub old: usize,
    /// The added line, in the new text.
    pub new: usize,
    /// Whether the two lines differ only in whitespace.
    pub whitespace_only: bool,
}

/// One row of the unified view: one line of the old text, of the new text,
/// or of both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// What the row is.
    pub kind: RowKind,
    /// The line in the old text; `None` for an added row.
    pub old: Option<usize>,
    /// The line in the new text; `None` for a removed row.
    pub new: Option<usize>,
    /// The changed block the row belongs to, as an index into
    /// [`Diff::blocks`]. `None` for context rows and ignored rows.
    pub block: Option<usize>,
    /// The pair this removed or added line is half of, if it has a partner.
    pub pair: Option<Pair>,
    /// The row hides a difference the options said not to count. On a
    /// context row the two lines differ in whitespace (show the new one). On
    /// a removed or added row the line is a blank line that came or went;
    /// draw it as unchanged text, or leave a removed one out.
    pub ignored: bool,
}

/// What a row of the side-by-side view is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SideKind {
    /// The same line on both sides.
    Context,
    /// A removed line on the left and the added line it turned into on the
    /// right.
    Modified,
    /// A removed line on the left, nothing on the right.
    Removed,
    /// An added line on the right, nothing on the left.
    Added,
}

/// One row of the side-by-side view. A side that is `None` is filler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SideRow {
    /// What the row is.
    pub kind: SideKind,
    /// The line on the left, in the old text.
    pub old: Option<usize>,
    /// The line on the right, in the new text.
    pub new: Option<usize>,
    /// The changed block the row belongs to; see [`Row::block`].
    pub block: Option<usize>,
    /// On a modified row: the two lines differ only in whitespace.
    pub whitespace_only: bool,
    /// The row hides a difference the options said not to count; see
    /// [`Row::ignored`].
    pub ignored: bool,
}

/// The identity of a changed block: its removed and added line contents, and
/// which of the blocks with that content it is, counting from the top.
///
/// Two diffs of the same file give a block the same id as long as that
/// block's own lines did not change, whatever happened to the rest of the
/// file. That lets a view remember "this change was undone" or "this change
/// was kept" while the file keeps being edited. Two blocks that make the
/// same change in two places differ only in their count, so adding a third
/// identical change above them renumbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId {
    content: u64,
    occurrence: u32,
}

/// A run of removed lines and the added lines that replaced them. Either
/// range can be empty (a pure insertion or a pure deletion), never both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The block's identity across diffs of the same file.
    pub id: BlockId,
    /// The removed lines, in the old text. When empty, `old.start` is the
    /// old line the added lines were inserted before.
    pub old: Range<usize>,
    /// The added lines, in the new text. When empty, `new.start` is the new
    /// line that follows the deletion.
    pub new: Range<usize>,
    /// The block's rows in the unified view: the removed lines, then the
    /// added lines.
    pub rows: Range<usize>,
    /// The block's rows in the side-by-side view.
    pub side_rows: Range<usize>,
    /// Which removed line became which added line, in order on both sides.
    /// Lines that are in no pair have filler opposite them side by side.
    pub pairs: Vec<Pair>,
}

impl Block {
    /// The pair that `line` of `side` is half of.
    pub fn pair_of(&self, side: Side, line: usize) -> Option<Pair> {
        let found = match side {
            Side::Old => self.pairs.binary_search_by_key(&line, |pair| pair.old),
            Side::New => self.pairs.binary_search_by_key(&line, |pair| pair.new),
        };
        found.ok().map(|at| self.pairs[at])
    }

    /// The side-by-side row, counted from the block's first, of pair `at`.
    fn pair_row(&self, at: usize) -> usize {
        let pair = self.pairs[at];
        (pair.old - self.old.start) + (pair.new - self.new.start) - at
    }

    /// The side-by-side row `at`, counted from the block's first: between
    /// two pairs come the unpaired removed lines, then the unpaired added
    /// ones.
    pub(crate) fn side_row(&self, at: usize) -> (Option<usize>, Option<usize>, Option<Pair>) {
        let (mut low, mut high) = (0, self.pairs.len());
        while low < high {
            let middle = (low + high) / 2;
            if self.pair_row(middle) <= at {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let before = low;
        if before > 0 && self.pair_row(before - 1) == at {
            let pair = self.pairs[before - 1];
            return (Some(pair.old), Some(pair.new), Some(pair));
        }
        let (old_from, new_from, first) = match before.checked_sub(1) {
            Some(last) => (self.pairs[last].old + 1, self.pairs[last].new + 1, self.pair_row(last) + 1),
            None => (self.old.start, self.new.start, 0),
        };
        let old_to = self.pairs.get(before).map_or(self.old.end, |pair| pair.old);
        let offset = at - first;
        if offset < old_to - old_from {
            (Some(old_from + offset), None, None)
        } else {
            (None, Some(new_from + offset - (old_to - old_from)), None)
        }
    }

    /// The side-by-side row, counted from the block's first, that shows
    /// `line` of `side`.
    fn side_row_of(&self, side: Side, line: usize) -> usize {
        match side {
            Side::Old => {
                let before = self.pairs.partition_point(|pair| pair.old < line);
                if self.pairs.get(before).is_some_and(|pair| pair.old == line) {
                    return self.pair_row(before);
                }
                let added_before = before.checked_sub(1).map_or(0, |last| self.pairs[last].new + 1 - self.new.start);
                (line - self.old.start) + added_before - before
            }
            Side::New => {
                let before = self.pairs.partition_point(|pair| pair.new < line);
                if self.pairs.get(before).is_some_and(|pair| pair.new == line) {
                    return self.pair_row(before);
                }
                let removed_before = self.pairs.get(before).map_or(self.old.len(), |pair| pair.old - self.old.start);
                (line - self.new.start) + removed_before - before
            }
        }
    }
}

/// The facts about a diff that belong to the file, not to a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    /// Lines added, not counting ignored ones.
    pub added: usize,
    /// Lines removed, not counting ignored ones.
    pub removed: usize,
    /// The old text is not empty and does not end with a newline.
    pub old_missing_final_newline: bool,
    /// The new text is not empty and does not end with a newline.
    pub new_missing_final_newline: bool,
    /// The file's line endings changed, from the first to the second. Line
    /// endings never make a line count as changed; this is where a change
    /// from CRLF to LF, or back, is reported instead.
    pub line_endings_changed: Option<(LineEnding, LineEnding)>,
}

/// A run of rows that are not near any change, which a view may fold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fold {
    /// The rows in the unified view.
    pub rows: Range<usize>,
    /// The rows in the side-by-side view.
    pub side_rows: Range<usize>,
    /// The old lines.
    pub old: Range<usize>,
    /// The new lines.
    pub new: Range<usize>,
}

/// Changes and the context around them: one `@@` section of a patch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// The rows in the unified view.
    pub rows: Range<usize>,
    /// The rows in the side-by-side view.
    pub side_rows: Range<usize>,
    /// The old lines, context included.
    pub old: Range<usize>,
    /// The new lines, context included.
    pub new: Range<usize>,
    /// The changed blocks inside, as indices into [`Diff::blocks`].
    pub blocks: Range<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SegmentKind {
    /// Lines that are the same text on both sides.
    Equal,
    /// Lines that are the same only under the whitespace option.
    Equivalent,
    /// A changed block, by index.
    Block(usize),
    /// Blank lines added or removed while blank-line changes are ignored.
    IgnoredBlank,
}

/// A run of rows of one kind. The segments of a diff cover both texts
/// completely and in order, and two changes are never adjacent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Segment {
    pub kind: SegmentKind,
    pub old: usize,
    pub new: usize,
    pub old_len: usize,
    pub new_len: usize,
    /// The first unified row and the first side-by-side row.
    pub row: usize,
    pub side_row: usize,
    /// How many side-by-side rows.
    pub side_len: usize,
}

impl Segment {
    pub fn is_context(&self) -> bool {
        matches!(self.kind, SegmentKind::Equal | SegmentKind::Equivalent)
    }

    /// How many unified rows.
    pub fn rows(&self) -> usize {
        if self.is_context() { self.old_len } else { self.old_len + self.new_len }
    }

    pub fn start(&self, side: Side) -> usize {
        match side {
            Side::Old => self.old,
            Side::New => self.new,
        }
    }

    pub fn len(&self, side: Side) -> usize {
        match side {
            Side::Old => self.old_len,
            Side::New => self.new_len,
        }
    }

    pub fn end(&self, side: Side) -> usize {
        self.start(side) + self.len(side)
    }

    pub fn lines(&self, side: Side) -> Range<usize> {
        self.start(side)..self.end(side)
    }
}

/// The complete diff of two texts.
///
/// Every line of both texts is in it exactly once. See the crate
/// documentation for the model and how a view reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    pub(crate) old_lines: LineIndex,
    pub(crate) new_lines: LineIndex,
    pub(crate) segments: Vec<Segment>,
    pub(crate) blocks: Vec<Block>,
    rows: usize,
    side_rows: usize,
    added: usize,
    removed: usize,
    approximate: bool,
}

impl Diff {
    /// Compare `old` with `new`. This never fails and never gives up on a
    /// text for its size; with a deadline in `options` the result may be
    /// coarser, see [`Diff::is_approximate`].
    pub fn new(old: &str, new: &str, options: &DiffOptions) -> Self {
        Self::build(old, new, options, true)
    }

    /// Compare `old` with `new` without intra-block line pairing. Useful for
    /// unified views, hunk/block extraction, or counting where side-by-side
    /// line pairs are not needed.
    pub fn new_unpaired(old: &str, new: &str, options: &DiffOptions) -> Self {
        Self::build(old, new, options, false)
    }

    /// Count added/removed lines and line-ending metadata without computing
    /// line pairs, block content hashes, or row segments.
    pub fn counts(old: &str, new: &str, options: &DiffOptions) -> Summary {
        let old_lines = LineIndex::new(old);
        let new_lines = LineIndex::new(new);
        let Alignment { changes, .. } = align(old, &old_lines, new, &new_lines, options.whitespace, options.deadline);
        let is_blank =
            |text: &str, lines: &LineIndex, range: &Range<usize>| range.clone().all(|line| lines.line(text, line).trim().is_empty());
        let (mut added, mut removed) = (0usize, 0usize);
        for (old_range, new_range) in changes {
            if options.ignore_blank_lines && is_blank(old, &old_lines, &old_range) && is_blank(new, &new_lines, &new_range) {
                continue;
            }
            removed += old_range.len();
            added += new_range.len();
        }
        let missing = |lines: &LineIndex| !lines.is_empty() && !lines.has_final_newline();
        let line_endings_changed = match (old_lines.ending_style(), new_lines.ending_style()) {
            (Some(old_end), Some(new_end)) if old_end != new_end => Some((old_end, new_end)),
            _ => None,
        };
        Summary {
            added,
            removed,
            old_missing_final_newline: missing(&old_lines),
            new_missing_final_newline: missing(&new_lines),
            line_endings_changed,
        }
    }

    fn build(old: &str, new: &str, options: &DiffOptions, enable_pairing: bool) -> Self {
        let old_lines = LineIndex::new(old);
        let new_lines = LineIndex::new(new);
        let Alignment { changes, approximate } = align(old, &old_lines, new, &new_lines, options.whitespace, options.deadline);
        let mut diff = Diff {
            old_lines,
            new_lines,
            segments: Vec::with_capacity(changes.len() * 2 + 1),
            blocks: Vec::with_capacity(changes.len()),
            rows: 0,
            side_rows: 0,
            added: 0,
            removed: 0,
            approximate,
        };
        let is_blank =
            |text: &str, lines: &LineIndex, range: &Range<usize>| range.clone().all(|line| lines.line(text, line).trim().is_empty());
        let mut occurrences: HashMap<u64, u32> = HashMap::new();
        let mut pairing = enable_pairing;
        let (mut old_at, mut new_at) = (0, 0);
        for (old_range, new_range) in changes {
            diff.push_context(old, new, old_at, new_at, old_range.start - old_at, options.whitespace);
            (old_at, new_at) = (old_range.end, new_range.end);
            let (old_len, new_len) = (old_range.len(), new_range.len());
            if options.ignore_blank_lines && is_blank(old, &diff.old_lines, &old_range) && is_blank(new, &diff.new_lines, &new_range) {
                diff.push_segment(SegmentKind::IgnoredBlank, old_range.start, new_range.start, old_len, new_len, old_len + new_len);
                continue;
            }
            // Pairing is the last refinement, so it is the first to go when
            // the deadline has passed.
            if pairing && options.deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                pairing = false;
                diff.approximate = true;
            }
            let pairs = if pairing {
                pair_lines(old, &diff.old_lines, old_range.clone(), new, &diff.new_lines, new_range.clone())
            } else {
                Vec::new()
            };
            let content = block_content(old, &diff.old_lines, &old_range, new, &diff.new_lines, &new_range);
            let occurrence = occurrences.entry(content).or_default();
            let id = BlockId { content, occurrence: *occurrence };
            *occurrence += 1;
            let side_len = old_len + new_len - pairs.len();
            diff.blocks.push(Block {
                id,
                old: old_range.clone(),
                new: new_range.clone(),
                rows: diff.rows..diff.rows + old_len + new_len,
                side_rows: diff.side_rows..diff.side_rows + side_len,
                pairs,
            });
            diff.removed += old_len;
            diff.added += new_len;
            diff.push_segment(SegmentKind::Block(diff.blocks.len() - 1), old_range.start, new_range.start, old_len, new_len, side_len);
        }
        let rest = diff.old_lines.len() - old_at;
        debug_assert_eq!(rest, diff.new_lines.len() - new_at, "the alignment kept a different number of lines on each side");
        diff.push_context(old, new, old_at, new_at, rest, options.whitespace);
        diff
    }

    fn push_segment(&mut self, kind: SegmentKind, old: usize, new: usize, old_len: usize, new_len: usize, side_len: usize) {
        let segment = Segment { kind, old, new, old_len, new_len, row: self.rows, side_row: self.side_rows, side_len };
        self.rows += segment.rows();
        self.side_rows += side_len;
        self.segments.push(segment);
    }

    /// Add `len` unchanged lines. Under a whitespace option they are split
    /// into the runs that are the same text and the runs that only compare
    /// equal.
    fn push_context(&mut self, old: &str, new: &str, old_at: usize, new_at: usize, len: usize, whitespace: Whitespace) {
        if len == 0 {
            return;
        }
        if whitespace == Whitespace::Exact {
            self.push_segment(SegmentKind::Equal, old_at, new_at, len, len, len);
            return;
        }
        let same = |offset: usize| self.old_lines.line(old, old_at + offset) == self.new_lines.line(new, new_at + offset);
        let mut runs = Vec::new();
        let mut start = 0;
        let mut run_same = same(0);
        for offset in 1..len {
            let now = same(offset);
            if now != run_same {
                runs.push((start, offset, run_same));
                (start, run_same) = (offset, now);
            }
        }
        runs.push((start, len, run_same));
        for (start, end, same) in runs {
            let kind = if same { SegmentKind::Equal } else { SegmentKind::Equivalent };
            self.push_segment(kind, old_at + start, new_at + start, end - start, end - start, end - start);
        }
    }

    /// The line index of the old text.
    pub fn old_lines(&self) -> &LineIndex {
        &self.old_lines
    }

    /// The line index of the new text.
    pub fn new_lines(&self) -> &LineIndex {
        &self.new_lines
    }

    /// The line index of one side.
    pub fn lines(&self, side: Side) -> &LineIndex {
        match side {
            Side::Old => &self.old_lines,
            Side::New => &self.new_lines,
        }
    }

    /// Whether the deadline passed before the diff was fully refined. The
    /// diff is still complete and still turns the old text into the new one,
    /// but lines that would have been matched may show as removed and added,
    /// and blocks may have no pairs.
    pub fn is_approximate(&self) -> bool {
        self.approximate
    }

    /// Whether anything counts as changed. This can be `false` for two
    /// different texts: when only line endings or the final newline differ
    /// (see [`Diff::summary`]), or when every difference is one the options
    /// ignore.
    pub fn has_changes(&self) -> bool {
        !self.blocks.is_empty()
    }

    /// Line counts, missing final newlines and changed line endings.
    pub fn summary(&self) -> Summary {
        let missing = |lines: &LineIndex| !lines.is_empty() && !lines.has_final_newline();
        let endings = match (self.old_lines.ending_style(), self.new_lines.ending_style()) {
            (Some(old), Some(new)) if old != new => Some((old, new)),
            _ => None,
        };
        Summary {
            added: self.added,
            removed: self.removed,
            old_missing_final_newline: missing(&self.old_lines),
            new_missing_final_newline: missing(&self.new_lines),
            line_endings_changed: endings,
        }
    }

    /// The changed blocks, top to bottom.
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// The index of the block with this identity, if this diff has it.
    pub fn block_with_id(&self, id: BlockId) -> Option<usize> {
        self.blocks.iter().position(|block| block.id == id)
    }

    /// How many rows the unified view has: every context line once, every
    /// removed line, every added line.
    pub fn row_count(&self) -> usize {
        self.rows
    }

    /// Row `index` of the unified view. Panics past the end.
    pub fn row(&self, index: usize) -> Row {
        assert!(index < self.rows, "row {index} is past the end ({} rows)", self.rows);
        self.row_in(self.segment_of_row(index), index)
    }

    /// Every row of the unified view, top to bottom.
    pub fn rows(&self) -> Rows<'_> {
        self.rows_in(0..self.rows)
    }

    /// The rows of the unified view in `range` (clamped to the row count),
    /// for a view that draws only what is on screen.
    pub fn rows_in(&self, range: Range<usize>) -> Rows<'_> {
        let end = range.end.min(self.rows);
        let next = range.start.min(end);
        Rows { diff: self, next, end, segment: if next < end { self.segment_of_row(next) } else { 0 } }
    }

    /// The unified row that shows `line` of `side`. Panics when the line
    /// is past the end.
    pub fn row_of(&self, side: Side, line: usize) -> usize {
        let segment = &self.segments[self.segment_of_line(side, line)];
        let offset = line - segment.start(side);
        match (segment.is_context(), side) {
            (true, _) | (false, Side::Old) => segment.row + offset,
            (false, Side::New) => segment.row + segment.old_len + offset,
        }
    }

    /// How many rows the side-by-side view has.
    pub fn side_row_count(&self) -> usize {
        self.side_rows
    }

    /// Row `index` of the side-by-side view. Panics past the end.
    pub fn side_row(&self, index: usize) -> SideRow {
        assert!(index < self.side_rows, "row {index} is past the end ({} rows)", self.side_rows);
        self.side_row_in(self.segment_of_side_row(index), index)
    }

    /// Every row of the side-by-side view, top to bottom.
    pub fn side_rows(&self) -> SideRows<'_> {
        self.side_rows_in(0..self.side_rows)
    }

    /// The rows of the side-by-side view in `range` (clamped to the row
    /// count).
    pub fn side_rows_in(&self, range: Range<usize>) -> SideRows<'_> {
        let end = range.end.min(self.side_rows);
        let next = range.start.min(end);
        SideRows { diff: self, next, end, segment: if next < end { self.segment_of_side_row(next) } else { 0 } }
    }

    /// The side-by-side row that shows `line` of `side`. Panics when the
    /// line is past the end.
    pub fn side_row_of(&self, side: Side, line: usize) -> usize {
        let segment = &self.segments[self.segment_of_line(side, line)];
        let offset = line - segment.start(side);
        match (segment.kind, side) {
            (SegmentKind::Block(block), _) => segment.side_row + self.blocks[block].side_row_of(side, line),
            (SegmentKind::IgnoredBlank, Side::New) => segment.side_row + segment.old_len + offset,
            _ => segment.side_row + offset,
        }
    }

    /// The runs of rows further than `context` rows from every change: what
    /// a view folds when it shows `context` lines around each change. Rows
    /// the options ignore count as unchanged. A diff without changes is one
    /// fold over everything. Folds can be a single row; a view that spends a
    /// row on the fold itself may want to leave those open.
    pub fn folds(&self, context: usize) -> Vec<Fold> {
        let mut folds = Vec::new();
        let mut from = 0;
        let ends = self.hunk_rows(context).into_iter().map(|(rows, _)| (rows.start, rows.end)).chain([(self.rows, self.rows)]);
        for (to, next) in ends {
            if to > from {
                let (start, end) = (self.position(from), self.position(to));
                folds.push(Fold { rows: from..to, side_rows: start.2..end.2, old: start.0..end.0, new: start.1..end.1 });
            }
            from = next;
        }
        folds
    }

    /// The changes grouped with `context` rows around them, the way a
    /// unified patch groups them: two changes whose context touches or
    /// overlaps share a hunk. `folds(context)` is exactly the rows between.
    ///
    /// For a patch that applies, diff with the default options: a diff that
    /// ignores whitespace has context rows whose two sides differ.
    pub fn hunks(&self, context: usize) -> Vec<Hunk> {
        self.hunk_rows(context)
            .into_iter()
            .map(|(rows, blocks)| {
                let (start, end) = (self.position(rows.start), self.position(rows.end));
                Hunk { rows, side_rows: start.2..end.2, old: start.0..end.0, new: start.1..end.1, blocks }
            })
            .collect()
    }

    /// Compare the two lines of a pair. `old` and `new` are the texts the
    /// diff was made from.
    pub fn emphasis(&self, old: &str, new: &str, pair: &Pair) -> Emphasis {
        emphasize(self.old_lines.line(old, pair.old), self.new_lines.line(new, pair.new))
    }

    /// The row ranges and block ranges of the hunks for `context`.
    fn hunk_rows(&self, context: usize) -> Vec<(Range<usize>, Range<usize>)> {
        let mut hunks: Vec<(Range<usize>, Range<usize>)> = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            let start = block.rows.start.saturating_sub(context);
            let end = block.rows.end.saturating_add(context).min(self.rows);
            match hunks.last_mut() {
                Some((rows, blocks)) if start <= rows.end => {
                    rows.end = end;
                    blocks.end = index + 1;
                }
                _ => hunks.push((start..end, index..index + 1)),
            }
        }
        hunks
    }

    /// How many old lines, new lines and side-by-side rows come before
    /// unified row `row`. `row` is never strictly inside a block.
    fn position(&self, row: usize) -> (usize, usize, usize) {
        let Some(segment) = self.segments.get(self.segments.partition_point(|segment| segment.row + segment.rows() <= row)) else {
            return (self.old_lines.len(), self.new_lines.len(), self.side_rows);
        };
        let offset = row - segment.row;
        if segment.is_context() {
            return (segment.old + offset, segment.new + offset, segment.side_row + offset);
        }
        debug_assert!(offset == 0 || segment.kind == SegmentKind::IgnoredBlank);
        (segment.old + offset.min(segment.old_len), segment.new + offset.saturating_sub(segment.old_len), segment.side_row + offset)
    }

    fn segment_of_row(&self, row: usize) -> usize {
        self.segments.partition_point(|segment| segment.row + segment.rows() <= row)
    }

    fn segment_of_side_row(&self, row: usize) -> usize {
        self.segments.partition_point(|segment| segment.side_row + segment.side_len <= row)
    }

    /// The segment that holds `line` of `side`. Panics past the end.
    pub(crate) fn segment_of_line(&self, side: Side, line: usize) -> usize {
        assert!(line < self.lines(side).len(), "line {line} is past the end ({} lines)", self.lines(side).len());
        self.segments.partition_point(|segment| segment.end(side) <= line)
    }

    fn row_in(&self, segment: usize, index: usize) -> Row {
        let segment = &self.segments[segment];
        let offset = index - segment.row;
        if segment.is_context() {
            return Row {
                kind: RowKind::Context,
                old: Some(segment.old + offset),
                new: Some(segment.new + offset),
                block: None,
                pair: None,
                ignored: segment.kind == SegmentKind::Equivalent,
            };
        }
        let block = match segment.kind {
            SegmentKind::Block(block) => Some(block),
            _ => None,
        };
        let (kind, side, line) = if offset < segment.old_len {
            (RowKind::Removed, Side::Old, segment.old + offset)
        } else {
            (RowKind::Added, Side::New, segment.new + offset - segment.old_len)
        };
        Row {
            kind,
            old: (side == Side::Old).then_some(line),
            new: (side == Side::New).then_some(line),
            block,
            pair: block.and_then(|block| self.blocks[block].pair_of(side, line)),
            ignored: block.is_none(),
        }
    }

    fn side_row_in(&self, segment: usize, index: usize) -> SideRow {
        let segment = &self.segments[segment];
        let offset = index - segment.side_row;
        match segment.kind {
            SegmentKind::Equal | SegmentKind::Equivalent => SideRow {
                kind: SideKind::Context,
                old: Some(segment.old + offset),
                new: Some(segment.new + offset),
                block: None,
                whitespace_only: false,
                ignored: segment.kind == SegmentKind::Equivalent,
            },
            SegmentKind::Block(block) => {
                let (old, new, pair) = self.blocks[block].side_row(offset);
                let kind = match (old, new) {
                    (Some(_), Some(_)) => SideKind::Modified,
                    (Some(_), None) => SideKind::Removed,
                    _ => SideKind::Added,
                };
                SideRow {
                    kind,
                    old,
                    new,
                    block: Some(block),
                    whitespace_only: pair.is_some_and(|pair| pair.whitespace_only),
                    ignored: false,
                }
            }
            SegmentKind::IgnoredBlank => {
                let removed = offset < segment.old_len;
                SideRow {
                    kind: if removed { SideKind::Removed } else { SideKind::Added },
                    old: removed.then(|| segment.old + offset),
                    new: (!removed).then(|| segment.new + offset - segment.old_len),
                    block: None,
                    whitespace_only: false,
                    ignored: true,
                }
            }
        }
    }
}

/// A hash of a block's removed and added line contents. Line endings are
/// left out, so normalising them does not change a block's identity.
fn block_content(
    old: &str,
    old_lines: &LineIndex,
    old_range: &Range<usize>,
    new: &str,
    new_lines: &LineIndex,
    new_range: &Range<usize>,
) -> u64 {
    // 0xFF and 0xFE never occur in UTF-8, so they separate lines and sides
    // without ambiguity.
    let mut hash = 0;
    for line in old_range.clone() {
        hash = fnv1a(fnv1a(hash, old_lines.line(old, line).as_bytes()), &[0xFF]);
    }
    hash = fnv1a(hash, &[0xFE]);
    for line in new_range.clone() {
        hash = fnv1a(fnv1a(hash, new_lines.line(new, line).as_bytes()), &[0xFF]);
    }
    hash
}

/// The rows of the unified view; see [`Diff::rows`].
#[derive(Clone, Debug)]
pub struct Rows<'a> {
    diff: &'a Diff,
    next: usize,
    end: usize,
    segment: usize,
}

impl Iterator for Rows<'_> {
    type Item = Row;

    fn next(&mut self) -> Option<Row> {
        if self.next >= self.end {
            return None;
        }
        while self.diff.segments[self.segment].row + self.diff.segments[self.segment].rows() <= self.next {
            self.segment += 1;
        }
        let row = self.diff.row_in(self.segment, self.next);
        self.next += 1;
        Some(row)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end - self.next;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Rows<'_> {}

/// The rows of the side-by-side view; see [`Diff::side_rows`].
#[derive(Clone, Debug)]
pub struct SideRows<'a> {
    diff: &'a Diff,
    next: usize,
    end: usize,
    segment: usize,
}

impl Iterator for SideRows<'_> {
    type Item = SideRow;

    fn next(&mut self) -> Option<SideRow> {
        if self.next >= self.end {
            return None;
        }
        while self.diff.segments[self.segment].side_row + self.diff.segments[self.segment].side_len <= self.next {
            self.segment += 1;
        }
        let row = self.diff.side_row_in(self.segment, self.next);
        self.next += 1;
        Some(row)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end - self.next;
        (left, Some(left))
    }
}

impl ExactSizeIterator for SideRows<'_> {}
