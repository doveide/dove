//! Diffs of two texts (dove-diff): taking every change, none, or some gives
//! back the texts, every line is in the views exactly once, and the line
//! mappings, hunks, folds and emphasis stay inside the texts. A wrong answer
//! here corrupts a file without a panic, so the target checks answers.
#![no_main]

use arbitrary::Arbitrary;
use dove_diff::{Diff, DiffOptions, LineIndex, LineMapping, Picks, RangeMapping, RowKind, Side, Whitespace};
use dove_fuzz::Text;
use libfuzzer_sys::fuzz_target;

#[derive(Arbitrary, Debug)]
struct Input {
    old: Text,
    new: Text,
    whitespace: u8,
    ignore_blank_lines: bool,
    /// Changes taken from the other side: a block or a row, by index.
    picks: Vec<(bool, u16, bool)>,
    take_all: bool,
    context: u8,
}

fuzz_target!(|input: Input| {
    let (old, new) = (input.old.render(), input.new.render());
    let whitespace =
        [Whitespace::Exact, Whitespace::IgnoreTrailing, Whitespace::IgnoreAmount, Whitespace::IgnoreAll][usize::from(input.whitespace) % 4];
    let options = DiffOptions { whitespace, ignore_blank_lines: input.ignore_blank_lines, deadline: None };
    let diff = Diff::new(&old, &new, &options);
    let (old_lines, new_lines) = (diff.old_lines().clone(), diff.new_lines().clone());
    assert_eq!(old_lines, LineIndex::new(&old));
    assert_eq!(new_lines, LineIndex::new(&new));

    // Composing.
    assert_eq!(diff.compose(&old, &new, &Picks::all()), new, "taking every change isn't the new text");
    assert_eq!(diff.compose(&old, &new, &Picks::none()), old, "taking no change isn't the old text");
    if whitespace == Whitespace::Exact && !input.ignore_blank_lines {
        // Line endings come from the base, so only the lines' text is compared.
        let (mut every, mut undone) = (Picks::none(), Picks::all());
        for block in 0..diff.blocks().len() {
            every.set_block(block, Side::New);
            undone.set_block(block, Side::Old);
        }
        assert_eq!(lines(&diff.compose(&old, &new, &every)), lines(&new), "taking each block isn't the new text");
        assert_eq!(lines(&diff.compose(&old, &new, &undone)), lines(&old), "undoing each block isn't the old text");
    }
    let mut picks = if input.take_all { Picks::all() } else { Picks::none() };
    for &(row, index, take_new) in input.picks.iter().take(64) {
        let side = if take_new { Side::New } else { Side::Old };
        match row {
            true if diff.row_count() > 0 => picks.set_row(usize::from(index) % diff.row_count(), side),
            false if !diff.blocks().is_empty() => picks.set_block(usize::from(index) % diff.blocks().len(), side),
            _ => {}
        }
    }
    diff.compose(&old, &new, &picks);

    // The unified view: every line once, in order.
    let rows: Vec<_> = diff.rows().collect();
    assert_eq!(rows.len(), diff.row_count());
    let (mut next_old, mut next_new) = (0, 0);
    let (mut added, mut removed) = (0, 0);
    for (at, row) in rows.iter().enumerate() {
        assert_eq!(diff.row(at), *row);
        match row.kind {
            RowKind::Context => assert!(row.old.is_some() && row.new.is_some()),
            RowKind::Removed => assert!(row.old.is_some() && row.new.is_none()),
            RowKind::Added => assert!(row.old.is_none() && row.new.is_some()),
        }
        if let Some(line) = row.old {
            assert_eq!(line, next_old, "old line out of order at row {at}");
            next_old += 1;
            assert_eq!(diff.row_of(Side::Old, line), at);
        }
        if let Some(line) = row.new {
            assert_eq!(line, next_new, "new line out of order at row {at}");
            next_new += 1;
            assert_eq!(diff.row_of(Side::New, line), at);
        }
        if row.kind == RowKind::Context && !row.ignored && whitespace == Whitespace::Exact {
            let (a, b) = (row.old.unwrap(), row.new.unwrap());
            assert_eq!(old_lines.line(&old, a), new_lines.line(&new, b), "a context row whose lines differ");
        }
        if !row.ignored {
            added += usize::from(row.kind == RowKind::Added);
            removed += usize::from(row.kind == RowKind::Removed);
        }
        if let Some(pair) = row.pair {
            let emphasis = diff.emphasis(&old, &new, &pair);
            let (a, b) = (old_lines.line(&old, pair.old), new_lines.line(&new, pair.new));
            for (ranges, line) in [(&emphasis.old, a), (&emphasis.new, b)] {
                for range in ranges {
                    assert!(range.start < range.end && range.end <= line.len(), "emphasis {range:?} in {line:?}");
                    assert!(line.is_char_boundary(range.start) && line.is_char_boundary(range.end), "emphasis {range:?} in {line:?}");
                }
                assert!(ranges.windows(2).all(|two| two[0].end < two[1].start), "emphasis out of order or touching: {ranges:?}");
            }
        }
    }
    assert_eq!((next_old, next_new), (old_lines.len(), new_lines.len()), "lines missing from the rows");
    let summary = diff.summary();
    assert_eq!((summary.added, summary.removed), (added, removed), "the summary's counts aren't the rows'");

    // The side-by-side view: every line once, in order.
    let (mut next_old, mut next_new) = (0, 0);
    for (at, row) in diff.side_rows().enumerate() {
        assert_eq!(diff.side_row(at), row);
        if let Some(line) = row.old {
            assert_eq!(line, next_old, "old line out of order at side row {at}");
            next_old += 1;
            assert_eq!(diff.side_row_of(Side::Old, line), at);
        }
        if let Some(line) = row.new {
            assert_eq!(line, next_new, "new line out of order at side row {at}");
            next_new += 1;
            assert_eq!(diff.side_row_of(Side::New, line), at);
        }
    }
    assert_eq!((next_old, next_new), (old_lines.len(), new_lines.len()), "lines missing from the side rows");

    // Mapping lines and runs of lines into the other text.
    for (from, lines, other) in [(Side::Old, &old_lines, &new_lines), (Side::New, &new_lines, &old_lines)] {
        for line in 0..lines.len() {
            match diff.map_line(from, line) {
                LineMapping::Kept(to) => assert!(to < other.len()),
                LineMapping::Changed { replaced_by, paired, nearest } => {
                    assert!(replaced_by.start <= replaced_by.end && replaced_by.end <= other.len(), "{replaced_by:?}");
                    assert!(paired.is_none_or(|to| replaced_by.contains(&to)), "{paired:?} outside {replaced_by:?}");
                    assert!(nearest.is_none_or(|to| to < other.len()));
                }
            }
        }
        let len = lines.len();
        for (start, end) in [(0, len), (len / 3, len - len / 3), (len / 2, len / 2)] {
            match diff.map_range(from, start..end) {
                RangeMapping::Kept(to) => assert!(to.start <= to.end && to.end <= other.len() && to.len() == end - start, "{to:?}"),
                RangeMapping::Changed { replaced_by, nearest } => {
                    assert!(replaced_by.start <= replaced_by.end && replaced_by.end <= other.len(), "{replaced_by:?}");
                    assert!(nearest.is_none_or(|to| to < other.len()));
                }
            }
        }
    }

    // Hunks and folds share out the rows between them.
    let context = usize::from(input.context % 8);
    let mut spans: Vec<_> =
        diff.hunks(context).into_iter().map(|hunk| hunk.rows).chain(diff.folds(context).into_iter().map(|fold| fold.rows)).collect();
    spans.sort_by_key(|rows| rows.start);
    let mut at = 0;
    for rows in spans {
        assert_eq!(rows.start, at, "hunks and folds leave a gap or overlap at row {at}");
        at = rows.end;
    }
    assert_eq!(at, diff.row_count(), "hunks and folds stop before the last row");
});

/// The text of each line, without line endings.
fn lines(text: &str) -> Vec<&str> {
    let index = LineIndex::new(text);
    (0..index.len()).map(|line| index.line(text, line)).collect()
}
