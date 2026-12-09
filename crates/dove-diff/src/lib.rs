//! Complete diffs: every line of both texts, never elided.
//!
//! A [`Diff`] of two texts holds all of both. Unchanged text is there to be
//! folded by the view, not dropped by the model; a file is never "too large
//! to diff" and never falls back to "everything removed, everything added"
//! because of its size. The same `Diff` feeds a unified view, a side-by-side
//! view, patch generation and the anchors of review comments.
//!
//! The crate is plain data in, plain data out: no I/O, no UI types, no
//! threads. Line numbers are 0-based everywhere; add one to show them.
//!
//! # Making a diff
//!
//! ```
//! use dove_diff::{Diff, DiffOptions, RowKind};
//!
//! let old = "fn main() {\n    hello();\n}\n";
//! let new = "fn main() {\n    hello();\n    world();\n}\n";
//! let diff = Diff::new(old, new, &DiffOptions::default());
//!
//! assert_eq!(diff.row_count(), 4);
//! let added: Vec<_> = diff.rows().filter(|row| row.kind == RowKind::Added).collect();
//! assert_eq!(added[0].new, Some(2));
//! assert_eq!(diff.summary().added, 1);
//! ```
//!
//! A `Diff` does not keep the texts. It keeps a [`LineIndex`] of each
//! ([`Diff::old_lines`], [`Diff::new_lines`]), which turns a line number into
//! a byte range, and the methods that need text ([`Diff::emphasis`],
//! [`Diff::compose`]) take the two texts again. Bytes that are not known to
//! be text go through [`as_text`] first; [`is_binary`] files have no diff.
//!
//! # The model
//!
//! **Rows.** The unified view is [`Diff::row_count`] rows: a
//! [`RowKind::Context`] row for each line both texts have (it carries both
//! line numbers), a `Removed` row for each line only the old text has, an
//! `Added` row for each line only the new text has. Every old line and every
//! new line is in exactly one row, and the rows are in file order, so
//! walking them rebuilds either text. [`Diff::rows_in`] gives the rows of a
//! window without walking from the top, for a view that draws only what is
//! on screen, and [`Diff::row_of`] finds the row of a line.
//!
//! **Blocks.** A run of removed rows and the added rows after it is a
//! [`Block`]: one change. Inside a block each removed line is paired with
//! the added line it turned into ([`Block::pairs`]); pairs never cross, and
//! a blank line pairs only with a blank line. A block's [`BlockId`] stays
//! the same across diffs of the same file while its own lines do.
//!
//! **Side by side.** [`Diff::side_rows`] is the same diff with each pair on
//! one row ([`SideKind::Modified`]) and filler opposite the lines without a
//! partner. It has its own row numbering ([`Diff::side_row_count`],
//! [`Diff::side_rows_in`], [`Diff::side_row_of`]).
//!
//! **Emphasis.** For a pair, [`Diff::emphasis`] (or [`emphasize`] on two
//! strings) gives the byte ranges inside each line that changed, found on
//! words and punctuation and narrowed inside a renamed word. Two lines with
//! little in common get no ranges ([`LineChange::Whole`]); a pair that
//! differs only in whitespace says so ([`Pair::whitespace_only`],
//! [`LineChange::WhitespaceOnly`]). Emphasis is computed when asked for, so
//! a view pays only for the rows it draws; cache it per pair if it is drawn
//! often.
//!
//! **Folds and hunks.** [`Diff::hunks`] groups the changes with a number of
//! context rows the way a patch does, and [`Diff::folds`] is the rest: the
//! runs a view may collapse. Both carry row ranges for either view and line
//! ranges for either text.
//!
//! **Line mapping.** [`Diff::map_line`] and [`Diff::map_range`] say where a
//! line or a run of lines of one text is in the other: kept at a line, or
//! changed, with what replaced it and the nearest line that survived. This
//! is what keeps a comment on its code while the file is edited.
//!
//! **Picking changes.** [`Diff::compose`] builds the text that takes some
//! changes and not others ([`Picks`]): "undo this change", "keep this
//! change".
//!
//! **File facts.** [`Diff::summary`] has the added and removed counts, a
//! missing newline at the end of either text, and a change of line endings.
//! Line endings never make a line count as changed: a file converted from
//! CRLF to LF has no changed rows and one fact. [`generated`] hints that a
//! file is a lockfile, generated or minified. [`find_renames`] pairs the
//! deleted files of a change set with the added ones.
//!
//! # Options
//!
//! [`DiffOptions::whitespace`] chooses which whitespace differences make two
//! lines different, and [`DiffOptions::ignore_blank_lines`] whether a change
//! of only blank lines counts. A difference that is ignored still has its
//! rows: two lines that are equal only under the whitespace option share a
//! context row marked [`Row::ignored`] (show the new line), and blank lines
//! that came or went are removed or added rows marked the same way, outside
//! any block and uncounted.
//!
//! [`DiffOptions::deadline`] bounds the work. A diff that runs into it is
//! still complete and still exact about what each text contains; it is
//! coarser ([`Diff::is_approximate`]): text not yet aligned shows as one
//! block, and blocks reached after the deadline have no pairs. The deadline
//! is checked between pieces of a few thousand lines and between blocks, so
//! it can be overrun by the time one of those takes, which is milliseconds.
//!
//! # How lines are aligned
//!
//! Lines are aligned with the histogram algorithm of the `imara-diff` crate,
//! followed by its port of git's indent heuristic. Histogram diff anchors on
//! the lines that are rarest in both texts, which is what makes an inserted
//! function show as that function; the indent heuristic then slides each
//! change to start and end where the indentation says a unit starts and
//! ends, so the function is not shown straddling two closing braces.
//!
//! Large texts are aligned in pieces, cut where both texts have the same two
//! adjacent lines and have each of them only once; a long stretch without
//! such lines is followed with a sliding window instead. That keeps the
//! work linear in the size of the texts and gives the deadline places to
//! stop.
//! It also keeps `imara-diff` 0.2 away from the one input it is quadratic
//! on, two long texts that share only lines occurring very often (unrelated
//! files that share braces and blank lines): alone it needs about a second
//! for two such files of 100 000 lines, and a hundred times that for a
//! million. In this crate's timed test (a release build), a 100 000-line
//! file with 516 scattered edits takes about 12 ms and two unrelated
//! 100 000-line files 130 to 160 ms.
//!
//! `similar` was the alternative already in the lockfile. It has no
//! histogram diff and no indent heuristic, and its patience diff runs an
//! unbounded Myers between anchors, which on large unrelated inputs is only
//! stopped by a deadline. `imara-diff` adds itself, `hashbrown` 0.15 and
//! `foldhash` to the lockfile.

mod align;
mod compose;
mod diff;
mod file;
mod lines;
mod map;
mod pair;
mod rename;
mod words;

#[cfg(test)]
mod tests;

pub use compose::Picks;
pub use diff::{
    Block, BlockId, Diff, DiffOptions, Fold, Hunk, Pair, Row, RowKind, Rows, Side, SideKind, SideRow, SideRows, Summary, Whitespace,
};
pub use file::{Generated, as_text, generated, is_binary};
pub use lines::{LineEnding, LineIndex};
pub use map::{LineMapping, RangeMapping};
pub use rename::{FileText, RENAME_THRESHOLD, Rename, Renames, find_renames};
pub use words::{Emphasis, LineChange, emphasize};

/// FNV-1a over `bytes`, continuing from `state` (0 to start). The crate's
/// hashes identify content across runs, so they cannot use a hasher whose
/// output may change between Rust releases.
pub(crate) fn fnv1a(state: u64, bytes: &[u8]) -> u64 {
    let mut hash = state ^ 0xcbf2_9ce4_8422_2325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
