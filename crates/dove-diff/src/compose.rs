//! Build a text that takes some of a diff's changes and leaves the others.

use std::collections::BTreeMap;

use crate::diff::{Diff, SegmentKind, Side};

/// Which side each change of a diff is taken from.
///
/// A set of picks starts from one side, the base, and names the blocks or
/// single rows that come from the other. Everything that is not a change
/// (unchanged lines, their line endings, and differences the diff's options
/// ignore) comes from the base.
///
/// - "Undo this change" in a file that holds the new text:
///   `Picks::all().block(index, Side::Old)`.
/// - "Keep only this change": `Picks::none().block(index, Side::New)`.
///
/// For a removed row, `Side::New` means the line goes and `Side::Old` means
/// it stays. For an added row, `Side::New` means the line is there and
/// `Side::Old` means it is not. A choice for a row wins over the choice for
/// its block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picks {
    base: Side,
    blocks: BTreeMap<usize, Side>,
    rows: BTreeMap<usize, Side>,
}

impl Picks {
    /// Every change taken: composing gives the new text, byte for byte.
    pub fn all() -> Self {
        Self { base: Side::New, blocks: BTreeMap::new(), rows: BTreeMap::new() }
    }

    /// No change taken: composing gives the old text, byte for byte.
    pub fn none() -> Self {
        Self { base: Side::Old, blocks: BTreeMap::new(), rows: BTreeMap::new() }
    }

    /// Take block `block` (an index into [`Diff::blocks`]) from `side`.
    pub fn block(mut self, block: usize, side: Side) -> Self {
        self.set_block(block, side);
        self
    }

    /// Take the changed row `row` (a row of the unified view) from `side`.
    pub fn row(mut self, row: usize, side: Side) -> Self {
        self.set_row(row, side);
        self
    }

    /// Take block `block` from `side`.
    pub fn set_block(&mut self, block: usize, side: Side) {
        self.blocks.insert(block, side);
    }

    /// Take the changed row `row` from `side`.
    pub fn set_row(&mut self, row: usize, side: Side) {
        self.rows.insert(row, side);
    }

    /// The side everything not named comes from.
    pub fn base(&self) -> Side {
        self.base
    }

    /// The side the changed row `row` of block `block` comes from.
    pub fn side_of(&self, block: usize, row: usize) -> Side {
        self.rows.get(&row).or_else(|| self.blocks.get(&block)).copied().unwrap_or(self.base)
    }
}

impl Diff {
    /// The text that results from taking each change from the side `picks`
    /// says. `old` and `new` are the texts the diff was made from.
    ///
    /// [`Picks::all`] gives `new` exactly and [`Picks::none`] gives `old`
    /// exactly. Anything between is the base text with the other side's
    /// version of the named changes. Each line keeps the line ending it has
    /// on the side it came from, and so does the end of the text: if the
    /// last line of the result has no newline on its side, the result has
    /// none. When a line without a newline ends up before another line, it
    /// gets its side's usual line ending.
    ///
    /// Inside a block the result follows the side-by-side order: where a
    /// removed line is kept and the added line it is paired with is taken,
    /// the kept line comes first, directly followed by the added one.
    pub fn compose(&self, old: &str, new: &str, picks: &Picks) -> String {
        let mut out = Composer { diff: self, old, new, text: String::with_capacity(old.len().max(new.len())), last: picks.base() };
        for segment in &self.segments {
            let SegmentKind::Block(index) = segment.kind else {
                out.push(picks.base(), segment.lines(picks.base()));
                continue;
            };
            let block = &self.blocks[index];
            if picks.rows.range(block.rows.clone()).next().is_none() {
                let side = picks.side_of(index, block.rows.start);
                out.push(side, segment.lines(side));
                continue;
            }
            for offset in 0..block.side_rows.len() {
                let (removed, added, _) = block.side_row(offset);
                if let Some(line) = removed
                    && picks.side_of(index, block.rows.start + (line - block.old.start)) == Side::Old
                {
                    out.push(Side::Old, line..line + 1);
                }
                if let Some(line) = added
                    && picks.side_of(index, block.rows.start + block.old.len() + (line - block.new.start)) == Side::New
                {
                    out.push(Side::New, line..line + 1);
                }
            }
        }
        out.text
    }
}

struct Composer<'a> {
    diff: &'a Diff,
    old: &'a str,
    new: &'a str,
    text: String,
    /// The side the last pushed line came from.
    last: Side,
}

impl Composer<'_> {
    /// Append the lines `lines` of `side`, with their line endings.
    fn push(&mut self, side: Side, lines: std::ops::Range<usize>) {
        if lines.is_empty() {
            return;
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            // The line before had no newline because it ended its text.
            // Here it does not end the text, so it needs one.
            let ending = self.diff.lines(self.last).ending_style().or(self.diff.lines(self.last.other()).ending_style());
            self.text.push_str(ending.map_or("\n", |ending| ending.as_str()));
        }
        let source = match side {
            Side::Old => self.old,
            Side::New => self.new,
        };
        self.text.push_str(&source[self.diff.lines(side).span(lines)]);
        self.last = side;
    }
}
