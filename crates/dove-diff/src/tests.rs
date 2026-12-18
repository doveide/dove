//! Tests of the diff as a whole: the invariants every diff must hold, checked
//! on generated edits, and the behaviours a reader of a diff relies on.

use core::prelude::v1::test;
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::align::key;
use crate::*;

fn options(whitespace: Whitespace, ignore_blank_lines: bool) -> DiffOptions {
    DiffOptions { whitespace, ignore_blank_lines, deadline: None }
}

fn diff(old: &str, new: &str) -> Diff {
    let diff = Diff::new(old, new, &DiffOptions::default());
    check(&diff, old, new, &DiffOptions::default());
    diff
}

/// The removed and added lines of each block, as text.
fn changes<'a>(diff: &Diff, old: &'a str, new: &'a str) -> Vec<(Vec<&'a str>, Vec<&'a str>)> {
    diff.blocks()
        .iter()
        .map(|block| {
            (
                block.old.clone().map(|line| diff.old_lines().line(old, line)).collect(),
                block.new.clone().map(|line| diff.new_lines().line(new, line)).collect(),
            )
        })
        .collect()
}

/// Everything that must be true of any diff of `old` and `new`.
fn check(diff: &Diff, old: &str, new: &str, options: &DiffOptions) {
    let (old_lines, new_lines) = (diff.old_lines(), diff.new_lines());
    let rows: Vec<Row> = diff.rows().collect();
    assert_eq!(rows.len(), diff.row_count());

    // Every line of each text is in exactly one row, in order, and the rows
    // rebuild both texts byte for byte.
    let (mut old_at, mut new_at) = (0, 0);
    let (mut old_text, mut new_text) = (String::new(), String::new());
    let (mut added, mut removed) = (0, 0);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(diff.row(index), *row);
        if let Some(line) = row.old {
            assert_eq!(line, old_at);
            assert_eq!(diff.row_of(Side::Old, line), index);
            old_text.push_str(&old[old_lines.full_range(line)]);
            old_at += 1;
        }
        if let Some(line) = row.new {
            assert_eq!(line, new_at);
            assert_eq!(diff.row_of(Side::New, line), index);
            new_text.push_str(&new[new_lines.full_range(line)]);
            new_at += 1;
        }
        match row.kind {
            RowKind::Context => {
                let (a, b) = (old_lines.line(old, row.old.unwrap()), new_lines.line(new, row.new.unwrap()));
                assert_eq!(key(a, options.whitespace), key(b, options.whitespace), "context row {index} joins different lines");
                assert_eq!(row.ignored, a != b);
                assert_eq!((row.block, row.pair), (None, None));
            }
            RowKind::Removed | RowKind::Added => {
                assert!(row.old.is_some() != row.new.is_some());
                assert_eq!(row.ignored, row.block.is_none());
                if row.ignored {
                    assert!(options.ignore_blank_lines);
                    let line = row.old.map_or_else(|| new_lines.line(new, row.new.unwrap()), |line| old_lines.line(old, line));
                    assert!(line.trim().is_empty());
                } else if row.kind == RowKind::Removed {
                    removed += 1;
                } else {
                    added += 1;
                }
            }
        }
    }
    assert_eq!((old_at, new_at), (old_lines.len(), new_lines.len()));
    assert_eq!((old_text.as_str(), new_text.as_str()), (old, new));
    let summary = diff.summary();
    assert_eq!((summary.added, summary.removed), (added, removed));
    assert_eq!(diff.has_changes(), added + removed > 0);

    // Blocks are the runs of counted removed and added rows.
    for (index, block) in diff.blocks().iter().enumerate() {
        assert!(!block.old.is_empty() || !block.new.is_empty());
        assert_eq!(block.rows.len(), block.old.len() + block.new.len());
        for (offset, row) in rows[block.rows.clone()].iter().enumerate() {
            assert_eq!(row.block, Some(index));
            if offset < block.old.len() {
                assert_eq!((row.kind, row.old), (RowKind::Removed, Some(block.old.start + offset)));
                assert_eq!(row.pair, block.pair_of(Side::Old, block.old.start + offset));
            } else {
                assert_eq!((row.kind, row.new), (RowKind::Added, Some(block.new.start + offset - block.old.len())));
                assert_eq!(row.pair, block.pair_of(Side::New, row.new.unwrap()));
            }
        }
        if let Some(next) = diff.blocks().get(index + 1) {
            assert!(block.rows.end < next.rows.start, "blocks {index} and {} touch", index + 1);
        }
        for pair in &block.pairs {
            assert!(block.old.contains(&pair.old) && block.new.contains(&pair.new));
            let (a, b) = (old_lines.line(old, pair.old), new_lines.line(new, pair.new));
            assert_eq!(a.trim().is_empty(), b.trim().is_empty(), "a blank line is paired with code");
        }
        assert!(block.pairs.windows(2).all(|pair| pair[0].old < pair[1].old && pair[0].new < pair[1].new));
        assert_eq!(block.side_rows.len(), block.rows.len() - block.pairs.len());
        assert_eq!(diff.block_with_id(block.id), Some(index));
    }
    assert_eq!(rows.iter().filter(|row| row.block.is_some()).count(), diff.blocks().iter().map(|block| block.rows.len()).sum::<usize>());

    // The side-by-side rows hold the same lines, pairs on one row.
    let side_rows: Vec<SideRow> = diff.side_rows().collect();
    assert_eq!(side_rows.len(), diff.side_row_count());
    let (mut old_at, mut new_at) = (0, 0);
    for (index, row) in side_rows.iter().enumerate() {
        assert_eq!(diff.side_row(index), *row);
        if let Some(line) = row.old {
            assert_eq!(line, old_at);
            assert_eq!(diff.side_row_of(Side::Old, line), index);
            old_at += 1;
        }
        if let Some(line) = row.new {
            assert_eq!(line, new_at);
            assert_eq!(diff.side_row_of(Side::New, line), index);
            new_at += 1;
        }
        match row.kind {
            SideKind::Context => assert!(row.old.is_some() && row.new.is_some() && row.block.is_none()),
            SideKind::Modified => {
                let block = &diff.blocks()[row.block.unwrap()];
                let pair = block.pair_of(Side::Old, row.old.unwrap()).unwrap();
                assert_eq!((Some(pair.new), pair.whitespace_only), (row.new, row.whitespace_only));
                assert!(block.side_rows.contains(&index));
            }
            SideKind::Removed => assert!(row.old.is_some() && row.new.is_none()),
            SideKind::Added => assert!(row.old.is_none() && row.new.is_some()),
        }
    }
    assert_eq!((old_at, new_at), (old_lines.len(), new_lines.len()));

    // A window of rows is the same rows.
    let (from, to) = (rows.len() / 3, rows.len() * 2 / 3 + 1);
    assert!(diff.rows_in(from..to).eq(rows.iter().copied().skip(from).take(to - from)));
    let (from, to) = (side_rows.len() / 3, side_rows.len() * 2 / 3 + 1);
    assert!(diff.side_rows_in(from..to).eq(side_rows.iter().copied().skip(from).take(to - from)));
    assert_eq!(diff.rows_in(rows.len()..rows.len() + 5).count(), 0);

    // Hunks and folds split the rows between them, for any context.
    for context in [0, 1, 3, 1000] {
        let (hunks, folds) = (diff.hunks(context), diff.folds(context));
        // Rows, side-by-side rows, old lines, new lines, and whether it is a hunk.
        let mut spans: Vec<([&Range<usize>; 4], bool)> = hunks
            .iter()
            .map(|hunk| ([&hunk.rows, &hunk.side_rows, &hunk.old, &hunk.new], true))
            .chain(folds.iter().map(|fold| ([&fold.rows, &fold.side_rows, &fold.old, &fold.new], false)))
            .collect();
        spans.sort_by_key(|span| span.0[0].start);
        let (mut row, mut side_row, mut old_line, mut new_line) = (0, 0, 0, 0);
        let mut last_was_hunk = None;
        for ([span_rows, span_side_rows, span_old, span_new], is_hunk) in spans {
            assert!(!span_rows.is_empty());
            assert_eq!((span_rows.start, span_side_rows.start, span_old.start, span_new.start), (row, side_row, old_line, new_line));
            assert_ne!(last_was_hunk, Some(is_hunk), "two hunks or two folds touch");
            assert_eq!(rows[span_rows.clone()].iter().filter(|row| row.old.is_some()).count(), span_old.len());
            assert_eq!(rows[span_rows.clone()].iter().filter(|row| row.new.is_some()).count(), span_new.len());
            if !is_hunk {
                assert!(rows[span_rows.clone()].iter().all(|row| row.block.is_none()));
            }
            (row, side_row, old_line, new_line) = (span_rows.end, span_side_rows.end, span_old.end, span_new.end);
            last_was_hunk = Some(is_hunk);
        }
        assert_eq!((row, side_row, old_line, new_line), (rows.len(), side_rows.len(), old_lines.len(), new_lines.len()));
        assert_eq!(hunks.iter().map(|hunk| hunk.blocks.len()).sum::<usize>(), diff.blocks().len());
        // Every changed row has its context around it, inside its hunk.
        for hunk in &hunks {
            let first = diff.blocks()[hunk.blocks.start].rows.start;
            let last = diff.blocks()[hunk.blocks.end - 1].rows.end;
            assert_eq!(hunk.rows.start, first.saturating_sub(context));
            assert_eq!(hunk.rows.end, (last + context).min(rows.len()));
        }
    }

    // Line mapping agrees with the rows, in both directions.
    for row in &rows {
        for (side, line) in [(Side::Old, row.old), (Side::New, row.new)] {
            let Some(line) = line else { continue };
            let other = if side == Side::Old { row.new } else { row.old };
            match diff.map_line(side, line) {
                LineMapping::Kept(to) => assert_eq!((row.kind, other), (RowKind::Context, Some(to))),
                LineMapping::Changed { replaced_by, paired, nearest } => {
                    assert_ne!(row.kind, RowKind::Context);
                    assert_eq!(paired, row.pair.map(|pair| if side == Side::Old { pair.new } else { pair.old }));
                    if let Some(paired) = paired {
                        assert!(replaced_by.contains(&paired));
                    }
                    assert!(replaced_by.end <= diff.lines(side.other()).len());
                    if let Some(nearest) = nearest {
                        assert_eq!(rows[diff.row_of(side.other(), nearest)].kind, RowKind::Context);
                    } else {
                        assert!(rows.iter().all(|row| row.kind != RowKind::Context));
                    }
                }
            }
            assert_eq!(
                matches!(diff.map_range(side, line..line + 1), RangeMapping::Kept(_)),
                matches!(diff.map_line(side, line), LineMapping::Kept(_))
            );
        }
    }

    // Taking every change is the new text; taking none is the old text.
    assert_eq!(diff.compose(old, new, &Picks::all()), new);
    assert_eq!(diff.compose(old, new, &Picks::none()), old);
}

/// A small deterministic generator, so failures reproduce.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    /// A line of made-up code. The vocabulary is small on purpose: repeated
    /// lines are what makes alignment hard.
    fn line(&mut self) -> String {
        const CALLS: [&str; 8] = ["render", "update", "push", "flush", "open", "close", "measure", "token.style"];
        let indent = "    ".repeat(self.below(3));
        match self.below(10) {
            0 => String::new(),
            1 => format!("{indent}}}"),
            2 => format!("{indent}if ready_{} {{", self.below(4)),
            3 => format!("{indent}// étape {} — naïve café", self.below(5)),
            _ => format!("{indent}{}({});", CALLS[self.below(CALLS.len())], self.below(6)),
        }
    }

    /// `lines` with a few edits of every kind.
    fn edit(&mut self, lines: &[String]) -> Vec<String> {
        let mut lines = lines.to_vec();
        for _ in 0..1 + self.below(6) {
            let at = self.below(lines.len() + 1);
            let run = 1 + self.below(4);
            match self.below(7) {
                0 => _ = lines.splice(at..at, (0..run).map(|_| self.line()).collect::<Vec<_>>()),
                1 => _ = lines.drain(at.min(lines.len())..(at + run).min(lines.len())),
                2 if at < lines.len() => lines[at] = format!("{} // changed", lines[at]),
                3 if at < lines.len() => lines[at] = format!("  {}  ", lines[at].trim()),
                4 if at < lines.len() => lines[at] = lines[at].replace('(', " ( ").replace("    ", "\t"),
                5 if at < lines.len() => {
                    let moved: Vec<String> = lines.drain(at..(at + run).min(lines.len())).collect();
                    let to = self.below(lines.len() + 1);
                    lines.splice(to..to, moved);
                }
                6 => _ = lines.splice(at..at, vec![String::new(); run]),
                _ => {}
            }
        }
        lines
    }
}

fn join(lines: &[String], ending: &str, final_newline: bool) -> String {
    let mut text = lines.join(ending);
    if final_newline && !lines.is_empty() {
        text.push_str(ending);
    }
    text
}

#[test]
fn generated_edits_round_trip_under_every_option() {
    let modes = [Whitespace::Exact, Whitespace::IgnoreTrailing, Whitespace::IgnoreAmount, Whitespace::IgnoreAll];
    for seed in 1..=400u64 {
        let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let count = random.below(60);
        let old_lines: Vec<String> = (0..count).map(|_| random.line()).collect();
        let new_lines = random.edit(&old_lines);
        let old = join(&old_lines, if seed % 5 == 0 { "\r\n" } else { "\n" }, seed % 3 != 0);
        let new = join(&new_lines, if seed % 7 == 0 { "\r\n" } else { "\n" }, seed % 4 != 0);
        let options = options(modes[(seed % 4) as usize], seed % 2 == 0);
        check(&Diff::new(&old, &new, &options), &old, &new, &options);
        // And the other way round.
        check(&Diff::new(&new, &old, &options), &new, &old, &options);
    }
}

#[test]
fn empty_and_identical_texts() {
    let empty = diff("", "");
    assert_eq!((empty.row_count(), empty.side_row_count(), empty.has_changes()), (0, 0, false));
    assert!(empty.folds(3).is_empty() && empty.hunks(3).is_empty());

    let created = diff("", "a\nb\n");
    assert_eq!(changes(&created, "", "a\nb\n"), [(vec![], vec!["a", "b"])]);
    assert_eq!((created.summary().added, created.summary().removed), (2, 0));

    let deleted = diff("a\nb\n", "");
    assert_eq!((deleted.summary().added, deleted.summary().removed), (0, 2));

    let same = diff("a\nb\n", "a\nb\n");
    assert!(!same.has_changes());
    assert_eq!(same.folds(3), [Fold { rows: 0..2, side_rows: 0..2, old: 0..2, new: 0..2 }]);
}

#[test]
fn an_inserted_function_is_shown_as_that_function() {
    let old = "fn first() {\n    one();\n}\n\nfn third() {\n    three();\n}\n";
    let new = "fn first() {\n    one();\n}\n\nfn second() {\n    two();\n}\n\nfn third() {\n    three();\n}\n";
    let diff = diff(old, new);
    // Not "}", "", "fn second() {", "    two();", which is the same edit
    // one line up and what a plain shortest-edit diff may give.
    assert_eq!(changes(&diff, old, new), [(vec![], vec!["fn second() {", "    two();", "}", ""])]);
}

#[test]
fn an_inserted_loop_does_not_straddle_two_closing_braces() {
    let old = "void f() {\n    for (a) {\n        one();\n    }\n}\n";
    let new = "void f() {\n    for (a) {\n        one();\n    }\n    for (b) {\n        two();\n    }\n}\n";
    let diff = diff(old, new);
    assert_eq!(changes(&diff, old, new), [(vec![], vec!["    for (b) {", "        two();", "    }"])]);
}

#[test]
fn a_changed_line_is_paired_and_only_the_inserted_part_is_emphasised() {
    let old = "function paint(token) {\n  const style = getTokenStyleObject(token);\n  return apply(style);\n}\n";
    let new = "function paint(token) {\n  const extra = theme.extra;\n  const style = token.htmlStyle ?? getTokenStyleObject(token);\n  return apply(style);\n}\n";
    let diff = diff(old, new);
    let [block] = diff.blocks() else { panic!("one block expected: {:?}", diff.blocks()) };
    assert_eq!((block.old.clone(), block.new.clone()), (1..2, 1..3));
    assert_eq!(block.pairs, [Pair { old: 1, new: 2, whitespace_only: false }]);

    let emphasis = diff.emphasis(old, new, &block.pairs[0]);
    assert_eq!(emphasis.change, LineChange::Partial);
    assert!(emphasis.old.is_empty());
    let line = diff.new_lines().line(new, 2);
    assert_eq!(emphasis.new.iter().map(|range| &line[range.clone()]).collect::<Vec<_>>(), ["token.htmlStyle ??"]);

    // Side by side: the added line that has no partner faces filler, the
    // pair shares a row.
    let side: Vec<(SideKind, Option<usize>, Option<usize>)> = diff.side_rows().map(|row| (row.kind, row.old, row.new)).collect();
    assert_eq!(
        side,
        [
            (SideKind::Context, Some(0), Some(0)),
            (SideKind::Added, None, Some(1)),
            (SideKind::Modified, Some(1), Some(2)),
            (SideKind::Context, Some(2), Some(3)),
            (SideKind::Context, Some(3), Some(4)),
        ]
    );
    // Unified: the removed line, then both added lines.
    let unified: Vec<(RowKind, Option<usize>, Option<usize>)> = diff.rows().map(|row| (row.kind, row.old, row.new)).collect();
    assert_eq!(unified[1..4], [(RowKind::Removed, Some(1), None), (RowKind::Added, None, Some(1)), (RowKind::Added, None, Some(2))]);
}

#[test]
fn side_by_side_puts_unpaired_lines_between_the_pairs_around_them() {
    let old = "keep();\nalpha(one);\nremoved_only();\nbeta(two);\nkeep();\n";
    let new = "keep();\nalpha(one, 1);\nbeta(two, 2);\nadded_only_first();\nkeep();\n";
    let diff = diff(old, new);
    let side: Vec<(SideKind, Option<usize>, Option<usize>)> = diff.side_rows().map(|row| (row.kind, row.old, row.new)).collect();
    assert_eq!(
        side,
        [
            (SideKind::Context, Some(0), Some(0)),
            (SideKind::Modified, Some(1), Some(1)),
            (SideKind::Removed, Some(2), None),
            (SideKind::Modified, Some(3), Some(2)),
            (SideKind::Added, None, Some(3)),
            (SideKind::Context, Some(4), Some(4)),
        ]
    );
}

#[test]
fn whitespace_changes_count_exactly_as_the_option_says() {
    // Line 0 gains trailing space, line 1 changes the amount of space, line
    // 2 gains space where there was none, line 3 really changes.
    let old = "trailing();\nlet  x = 1;\ncall(a,b);\nreal(1);\nsame();\n";
    let new = "trailing();  \nlet x  =  1;\ncall(a, b);\nreal(2);\nsame();\n";
    let changed = |whitespace| {
        let options = options(whitespace, false);
        let diff = Diff::new(old, new, &options);
        check(&diff, old, new, &options);
        let changed: Vec<usize> = diff.rows().filter(|row| row.kind == RowKind::Removed).filter_map(|row| row.old).collect();
        let ignored: Vec<usize> = diff.rows().filter(|row| row.ignored).filter_map(|row| row.new).collect();
        (changed, ignored)
    };
    assert_eq!(changed(Whitespace::Exact), (vec![0, 1, 2, 3], vec![]));
    assert_eq!(changed(Whitespace::IgnoreTrailing), (vec![1, 2, 3], vec![0]));
    assert_eq!(changed(Whitespace::IgnoreAmount), (vec![2, 3], vec![0, 1]));
    assert_eq!(changed(Whitespace::IgnoreAll), (vec![3], vec![0, 1, 2]));
}

#[test]
fn an_ignored_whitespace_difference_is_a_context_row_that_shows_the_new_text() {
    let (old, new) = ("if x {\n    work();\n}\n", "if x {\n\twork();\n}\n");
    let options = options(Whitespace::IgnoreAll, false);
    let diff = Diff::new(old, new, &options);
    check(&diff, old, new, &options);
    assert!(!diff.has_changes());
    let row = diff.row(1);
    assert_eq!((row.kind, row.old, row.new, row.ignored), (RowKind::Context, Some(1), Some(1), true));
    assert_eq!(diff.new_lines().line(new, row.new.unwrap()), "\twork();");
    assert!(!diff.row(0).ignored);

    // Exactly, the same change is a block whose pair is whitespace only.
    let exact = self::diff(old, new);
    assert_eq!(exact.blocks()[0].pairs, [Pair { old: 1, new: 1, whitespace_only: true }]);
    assert!(exact.side_row(1).whitespace_only);
    assert_eq!(exact.emphasis(old, new, &exact.blocks()[0].pairs[0]).change, LineChange::WhitespaceOnly);
}

#[test]
fn blank_line_changes_count_unless_ignored() {
    let old = "a();\nb();\nc();\n\nd();\n";
    let new = "a();\n\nb();\nc();\nd();\ne();\n";
    let counted = diff(old, new);
    assert_eq!((counted.summary().added, counted.summary().removed), (2, 1));

    let options = options(Whitespace::Exact, true);
    let ignoring = Diff::new(old, new, &options);
    check(&ignoring, old, new, &options);
    assert_eq!((ignoring.summary().added, ignoring.summary().removed), (1, 0));
    assert_eq!(changes(&ignoring, old, new), [(vec![], vec!["e();"])]);
    let ignored: Vec<(RowKind, Option<usize>, Option<usize>)> =
        ignoring.rows().filter(|row| row.ignored).map(|row| (row.kind, row.old, row.new)).collect();
    assert_eq!(ignored, [(RowKind::Added, None, Some(1)), (RowKind::Removed, Some(3), None)]);
    // The ignored rows fold with the unchanged text around them.
    assert_eq!(ignoring.folds(1), [Fold { rows: 0..5, side_rows: 0..5, old: 0..4, new: 0..4 }]);

    // A block that mixes blank lines with code still counts whole.
    let mixed = Diff::new("a();\n", "a();\n\nb();\n", &options);
    assert_eq!(mixed.summary().added, 2);
}

#[test]
fn line_endings_are_a_fact_about_the_file_not_a_change_on_every_line() {
    let (old, new) = ("one\r\ntwo\r\nthree\r\n", "one\ntwo\nTHREE\n");
    let diff = diff(old, new);
    assert_eq!(changes(&diff, old, new), [(vec!["three"], vec!["THREE"])]);
    assert_eq!(diff.summary().line_endings_changed, Some((LineEnding::CrLf, LineEnding::Lf)));

    let converted = self::diff("one\r\ntwo\r\n", "one\ntwo\n");
    assert!(!converted.has_changes());
    assert_eq!(converted.summary().line_endings_changed, Some((LineEnding::CrLf, LineEnding::Lf)));
    assert_eq!(self::diff("one\ntwo\n", "one\ntwo\nthree\n").summary().line_endings_changed, None);
}

#[test]
fn a_missing_final_newline_is_reported_for_each_side() {
    let diff = diff("one\ntwo", "one\ntwo\n");
    assert!(!diff.has_changes());
    let summary = diff.summary();
    assert_eq!((summary.old_missing_final_newline, summary.new_missing_final_newline), (true, false));

    let (old, new) = ("one\ntwo\n", "one\ntwo\nthree");
    let diff = self::diff(old, new);
    assert_eq!(changes(&diff, old, new), [(vec![], vec!["three"])]);
    let summary = diff.summary();
    assert_eq!((summary.old_missing_final_newline, summary.new_missing_final_newline), (false, true));
    let empty = self::diff("", "").summary();
    assert_eq!((empty.old_missing_final_newline, empty.new_missing_final_newline), (false, false));
}

#[test]
fn non_ascii_text_diffs_and_emphasises_on_character_boundaries() {
    let old = "// Überschrift\nlet grüße = \"héllo wörld\";\nprintln!(\"日本語のテキスト\");\nlet face = \"🙂\";\n";
    let new = "// Überschrift\nlet grüße = \"héllo wörld!\";\nprintln!(\"日本語の文章\");\nlet face = \"🙃\";\n";
    let diff = diff(old, new);
    let [block] = diff.blocks() else { panic!("one block expected") };
    assert_eq!(block.pairs.iter().map(|pair| (pair.old, pair.new)).collect::<Vec<_>>(), [(1, 1), (2, 2), (3, 3)]);
    let marked: Vec<(Vec<&str>, Vec<&str>)> = block
        .pairs
        .iter()
        .map(|pair| {
            let emphasis = diff.emphasis(old, new, pair);
            let (a, b) = (diff.old_lines().line(old, pair.old), diff.new_lines().line(new, pair.new));
            (emphasis.old.iter().map(|range| &a[range.clone()]).collect(), emphasis.new.iter().map(|range| &b[range.clone()]).collect())
        })
        .collect();
    assert_eq!(marked, [(vec![], vec!["!"]), (vec!["テキスト"], vec!["文章"]), (vec!["🙂"], vec!["🙃"])]);
}

/// A source file of `count` lines in which most lines are unique and some
/// (braces, blank lines) repeat, as in real code.
fn source(count: usize, salt: usize) -> Vec<String> {
    (0..count)
        .map(|line| match line % 8 {
            0 => format!("fn function_{salt}_{line}(input: &Input) -> Output {{"),
            5 => "        }".to_owned(),
            6 => "}".to_owned(),
            7 => String::new(),
            _ => format!("    let value_{line} = input.field_{salt}_{}.compute({line});", line % 13),
        })
        .collect()
}

#[test]
fn two_unrelated_large_files_diff_quickly_and_validly() {
    let old = join(&source(30_000, 1), "\n", true);
    let new = join(&source(34_000, 2), "\n", true);
    let started = Instant::now();
    let diff = Diff::new(&old, &new, &DiffOptions::default());
    let took = started.elapsed();
    assert!(!diff.is_approximate());
    check(&diff, &old, &new, &DiffOptions::default());
    // The tight bound is in the timed release test below. This one only
    // has to hold in a debug build on a busy machine.
    assert!(took < Duration::from_secs(10), "took {took:?}");
}

/// `lines` with one edit about every `every` lines: replacements, insertions
/// and deletions in turn. Returns the edited lines and the number of edits.
fn scatter_edits(lines: &[String], every: usize) -> (Vec<String>, usize) {
    let mut edited = Vec::with_capacity(lines.len() + lines.len() / every);
    let mut edits = 0;
    for (index, line) in lines.iter().enumerate() {
        if index % every == every / 2 && index % 8 >= 1 && index % 8 <= 4 {
            edits += 1;
            match edits % 3 {
                0 => edited.push(format!("{line} // edited {index}")),
                1 => {
                    edited.push(line.clone());
                    edited.push(format!("    inserted_call_{index}();"));
                }
                _ => {}
            }
        } else {
            edited.push(line.clone());
        }
    }
    (edited, edits)
}

#[test]
fn a_large_file_is_aligned_in_pieces_without_losing_or_inventing_changes() {
    // Large enough to be cut into pieces (see `align`), with edits near and
    // far from the cuts.
    let lines = source(70_000, 1);
    let (edited, edits) = scatter_edits(&lines, 97);
    let (old, new) = (join(&lines, "\n", true), join(&edited, "\n", true));
    let diff = Diff::new(&old, &new, &DiffOptions::default());
    check(&diff, &old, &new, &DiffOptions::default());
    assert_eq!(diff.blocks().len(), edits);
    assert!(diff.blocks().iter().all(|block| block.old.len() <= 1 && block.new.len() <= 1));
}

/// The timed test. Run it in a release build:
/// `cargo test --release -p dove-diff --target-dir target/diffcore -- --ignored --nocapture`
#[test]
#[ignore = "timed; run in a release build"]
fn a_100k_line_file_with_scattered_edits_diffs_within_the_bound() {
    const BOUND: Duration = Duration::from_millis(250);
    let lines = source(100_000, 1);
    let (edited, edits) = scatter_edits(&lines, 97);
    let (old, new) = (join(&lines, "\n", true), join(&edited, "\n", true));
    // Best of five, so one slow run on a busy machine does not fail it.
    let mut best = Duration::MAX;
    let mut blocks = 0;
    for _ in 0..5 {
        let started = Instant::now();
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        best = best.min(started.elapsed());
        blocks = diff.blocks().len();
    }
    println!("100k lines ({} bytes), {edits} edits: {best:?} (bound {BOUND:?})", old.len());
    assert_eq!(blocks, edits);
    assert!(best < BOUND, "took {best:?}, bound {BOUND:?}");

    // Two unrelated files of the same size that share only their braces
    // and blank lines: the input that used to give up, and the one
    // `imara-diff` alone is quadratic on (about a second here).
    let other = join(&source(100_000, 2), "\n", true);
    let started = Instant::now();
    let unrelated = Diff::new(&old, &other, &DiffOptions::default());
    let took = started.elapsed();
    println!("100k unrelated lines: {took:?}, {} blocks", unrelated.blocks().len());
    assert!(took < Duration::from_millis(500), "took {took:?}");
}

#[test]
fn a_passed_deadline_gives_a_coarser_but_valid_diff() {
    let lines = source(400, 1);
    let (edited, _) = scatter_edits(&lines, 50);
    let (old, new) = (join(&lines, "\n", true), join(&edited, "\n", true));
    let options = DiffOptions { deadline: Some(Instant::now()), ..DiffOptions::default() };
    let coarse = Diff::new(&old, &new, &options);
    assert!(coarse.is_approximate());
    check(&coarse, &old, &new, &options);
    // Everything between the first and the last difference is one block,
    // and nothing in it is paired.
    assert_eq!(coarse.blocks().len(), 1);
    assert!(coarse.blocks()[0].pairs.is_empty());
    assert!(coarse.row(0).kind == RowKind::Context && coarse.row(coarse.row_count() - 1).kind == RowKind::Context);

    // A deadline that is not reached changes nothing.
    let relaxed = DiffOptions { deadline: Some(Instant::now() + Duration::from_secs(3600)), ..DiffOptions::default() };
    let fine = Diff::new(&old, &new, &relaxed);
    assert!(!fine.is_approximate());
    assert_eq!(fine.blocks(), Diff::new(&old, &new, &DiffOptions::default()).blocks());
}

#[test]
fn folds_and_hunks_follow_the_context_size() {
    // 30 lines; line 5 changes and line 20 changes.
    let old: String = (0..30).map(|line| format!("line {line}\n")).collect();
    let new = old.replace("line 5\n", "LINE 5\n").replace("line 20\n", "LINE 20\n");
    let diff = diff(&old, &new);
    // Rows: 0..5 context, 5 removed, 6 added, 7..21 context (old 6..20),
    // 21 removed, 22 added, 23..32 context.
    assert_eq!(diff.row_count(), 32);

    // Each hunk as its rows, old lines and new lines; each fold as its rows.
    let ends = |range: Range<usize>| (range.start, range.end);
    let hunks = |context| -> Vec<[(usize, usize); 3]> {
        diff.hunks(context).into_iter().map(|hunk| [ends(hunk.rows), ends(hunk.old), ends(hunk.new)]).collect()
    };
    let folds = |context| -> Vec<(usize, usize)> { diff.folds(context).into_iter().map(|fold| ends(fold.rows)).collect() };
    assert_eq!(hunks(0), [[(5, 7), (5, 6), (5, 6)], [(21, 23), (20, 21), (20, 21)]]);
    assert_eq!(folds(0), [(0, 5), (7, 21), (23, 32)]);
    assert_eq!(hunks(3), [[(2, 10), (2, 9), (2, 9)], [(18, 26), (17, 24), (17, 24)]]);
    assert_eq!(folds(3), [(0, 2), (10, 18), (26, 32)]);
    // With 7 lines of context the two hunks touch and become one.
    assert_eq!(hunks(7), [[(0, 30), (0, 28), (0, 28)]]);
    assert_eq!(folds(7), [(30, 32)]);
    assert_eq!(hunks(100), [[(0, 32), (0, 30), (0, 30)]]);
    assert!(folds(100).is_empty());
    assert_eq!(diff.hunks(7)[0].blocks, 0..2);

    // A fold knows its lines on both sides and its rows in both views.
    let fold = &diff.folds(3)[1];
    assert_eq!((fold.old.clone(), fold.new.clone(), fold.side_rows.clone()), (9..17, 9..17, 9..17));
}

#[test]
fn lines_map_through_insertions_deletions_and_replacements() {
    //             0      1      2      3      4      5      6
    let old = "keep0\nkeep1\ngone2\nkeep3\nedit4\nedit5\nkeep6\n";
    //             0      1      2      3     4      5       6      7
    let new = "new0\nkeep0\nkeep1\nkeep3\nEDIT4\nEDIT5 more\nextra\nkeep6\n";
    let diff = diff(old, new);
    use LineMapping::{Changed, Kept};

    // Kept lines shift by what was inserted and deleted above them.
    assert_eq!(diff.map_line(Side::Old, 0), Kept(1));
    assert_eq!(diff.map_line(Side::Old, 1), Kept(2));
    assert_eq!(diff.map_line(Side::Old, 3), Kept(3));
    assert_eq!(diff.map_line(Side::Old, 6), Kept(7));
    assert_eq!(diff.map_line(Side::New, 7), Kept(6));

    // A deleted line is replaced by nothing; the line after it is as near
    // as the line before, and wins.
    assert_eq!(diff.map_line(Side::Old, 2), Changed { replaced_by: 3..3, paired: None, nearest: Some(3) });
    // An inserted line maps back to the gap it was put in.
    assert_eq!(diff.map_line(Side::New, 0), Changed { replaced_by: 0..0, paired: None, nearest: Some(0) });

    // Replaced lines map to their partners.
    assert_eq!(diff.map_line(Side::Old, 4), Changed { replaced_by: 4..5, paired: Some(4), nearest: Some(3) });
    assert_eq!(diff.map_line(Side::Old, 5), Changed { replaced_by: 5..6, paired: Some(5), nearest: Some(7) });
    assert_eq!(diff.map_line(Side::New, 5), Changed { replaced_by: 5..6, paired: Some(5), nearest: Some(6) });
    // The added line without a partner maps to the gap after the last pair.
    assert_eq!(diff.map_line(Side::New, 6), Changed { replaced_by: 6..6, paired: None, nearest: Some(6) });
}

#[test]
fn ranges_map_as_a_whole() {
    let old = "keep0\nkeep1\ngone2\nkeep3\nedit4\nedit5\nkeep6\n";
    let new = "new0\nkeep0\nkeep1\nkeep3\nEDIT4\nEDIT5 more\nextra\nkeep6\n";
    let diff = diff(old, new);
    use RangeMapping::{Changed, Kept};

    // Unchanged and still together: shifted.
    assert_eq!(diff.map_range(Side::Old, 0..2), Kept(1..3));
    assert_eq!(diff.map_range(Side::New, 1..3), Kept(0..2));
    // Unchanged lines with a deletion between them are not the same run.
    assert_eq!(diff.map_range(Side::Old, 1..4), Changed { replaced_by: 2..4, nearest: Some(2) });
    // The other way, a line was inserted between them.
    assert_eq!(diff.map_range(Side::New, 2..4), Changed { replaced_by: 1..4, nearest: Some(1) });
    // All the replaced lines move to all that replaced them, the added
    // line without a partner included. The unchanged lines either side are
    // equally near, and the one after wins.
    assert_eq!(diff.map_range(Side::Old, 4..6), Changed { replaced_by: 4..7, nearest: Some(7) });
    // One of the replaced lines moves to its partner.
    assert_eq!(diff.map_range(Side::Old, 4..5), Changed { replaced_by: 4..5, nearest: Some(3) });
    assert_eq!(diff.map_range(Side::Old, 5..6), Changed { replaced_by: 5..6, nearest: Some(7) });
    // A run that starts unchanged and ends replaced spans both.
    assert_eq!(diff.map_range(Side::Old, 3..6), Changed { replaced_by: 3..7, nearest: Some(3) });
    // A run that was only deleted is replaced by nothing.
    assert_eq!(diff.map_range(Side::Old, 2..3), Changed { replaced_by: 3..3, nearest: Some(3) });
    // Empty ranges map to the same place.
    assert_eq!(diff.map_range(Side::Old, 3..3), Kept(3..3));
    assert_eq!(diff.map_range(Side::Old, 7..7), Kept(8..8));

    // A block with no pairs at all: every line maps to the whole replacement.
    let rewritten = self::diff("a\nalpha();\nb\n", "a\n\n\nb\n");
    assert_eq!(rewritten.map_range(Side::Old, 1..2), Changed { replaced_by: 1..3, nearest: Some(3) });
    // Nothing survives: there is no nearest line.
    let replaced = self::diff("alpha();\n", "\n");
    assert_eq!(replaced.map_line(Side::Old, 0), LineMapping::Changed { replaced_by: 0..1, paired: None, nearest: None });
}

#[test]
fn composing_takes_the_picked_changes_and_leaves_the_rest() {
    let old = "a\nb\nc\nd\ne\nf\ng\n";
    let new = "a\nB\nc\nd\ninserted\ne\ng\n";
    let diff = diff(old, new);
    assert_eq!(diff.blocks().len(), 3);

    // Keep only the second change.
    let mixed = diff.compose(old, new, &Picks::none().block(1, Side::New));
    assert_eq!(mixed, "a\nb\nc\nd\ninserted\ne\nf\ng\n");
    // Diffing the result against the old text shows exactly that change.
    let second = self::diff(old, &mixed);
    assert_eq!(changes(&second, old, &mixed), [(vec![], vec!["inserted"])]);
    assert_eq!(second.blocks()[0].id, diff.blocks()[1].id);

    // Undo only the second change.
    let undone = diff.compose(old, new, &Picks::all().block(1, Side::Old));
    assert_eq!(undone, "a\nB\nc\nd\ne\ng\n");
    let rest = self::diff(old, &undone);
    assert_eq!(rest.blocks().iter().map(|block| block.id).collect::<Vec<_>>(), [diff.blocks()[0].id, diff.blocks()[2].id]);

    // Every mix round-trips: the picked blocks are exactly the changes.
    for mask in 0..8u32 {
        let picked: Vec<usize> = (0..3).filter(|block| mask & (1 << block) != 0).collect();
        let picks = picked.iter().fold(Picks::none(), |picks, &block| picks.block(block, Side::New));
        let text = diff.compose(old, new, &picks);
        let again = self::diff(old, &text);
        assert_eq!(
            again.blocks().iter().map(|block| block.id).collect::<Vec<_>>(),
            picked.iter().map(|&block| diff.blocks()[block].id).collect::<Vec<_>>()
        );
        // The same choice written from the other base.
        let inverse = (0..3).filter(|block| !picked.contains(block)).fold(Picks::all(), |picks, block| picks.block(block, Side::Old));
        assert_eq!(diff.compose(old, new, &inverse), text);
    }
}

#[test]
fn composing_can_pick_single_rows() {
    let old = "start\none();\ntwo();\nend\n";
    let new = "start\none(1);\ntwo(2);\nthree(3);\nend\n";
    let diff = diff(old, new);
    let [block] = diff.blocks() else { panic!("one block expected") };
    assert_eq!(block.rows, 1..6);
    // Rows: 1 removed one(), 2 removed two(), 3 added one(1), 4 added
    // two(2), 5 added three(3). Take the change to the first line only.
    let picks = Picks::none().row(1, Side::New).row(3, Side::New);
    assert_eq!(diff.compose(old, new, &picks), "start\none(1);\ntwo();\nend\n");
    // Take everything but the last added line.
    assert_eq!(diff.compose(old, new, &Picks::all().row(5, Side::Old)), "start\none(1);\ntwo(2);\nend\n");
    // Keep a removed line and take its replacement too: old first.
    assert_eq!(diff.compose(old, new, &Picks::all().row(2, Side::Old)), "start\none(1);\ntwo();\ntwo(2);\nthree(3);\nend\n");
    assert_eq!(picks.side_of(0, 1), Side::New);
    assert_eq!(picks.side_of(0, 2), Side::Old);
}

#[test]
fn composing_keeps_each_line_ending_from_the_side_it_came_from() {
    // The old text is CRLF, the new one LF with one line changed and one added.
    let old = "one\r\ntwo\r\nthree\r\n";
    let new = "one\nTWO\nthree\nfour\n";
    let diff = diff(old, new);
    assert_eq!(diff.compose(old, new, &Picks::all()), new);
    assert_eq!(diff.compose(old, new, &Picks::none()), old);
    // Old base: unchanged lines keep CRLF, the taken line brings its LF.
    assert_eq!(diff.compose(old, new, &Picks::none().block(0, Side::New)), "one\r\nTWO\nthree\r\n");
    // New base with one change undone: the restored line brings its CRLF.
    assert_eq!(diff.compose(old, new, &Picks::all().block(0, Side::Old)), "one\ntwo\r\nthree\nfour\n");
}

#[test]
fn composing_keeps_or_adds_the_final_newline_as_the_lines_need() {
    // The old text has no final newline; the new one appends a line.
    let (old, new) = ("one\ntwo", "one\ntwo\nthree\n");
    let diff = diff(old, new);
    assert_eq!(diff.compose(old, new, &Picks::all()), new);
    assert_eq!(diff.compose(old, new, &Picks::none()), old);
    // Old base plus the added line: "two" no longer ends the text, so it
    // gets a newline; "three" brings its own.
    assert_eq!(diff.compose(old, new, &Picks::none().block(0, Side::New)), "one\ntwo\nthree\n");
    // New base without the added line: "two" comes from the new text, with
    // its newline.
    assert_eq!(diff.compose(old, new, &Picks::all().block(0, Side::Old)), "one\ntwo\n");

    // The new text loses the final newline and changes the last line.
    let (old, new) = ("one\r\ntwo\r\n", "one\r\nTWO");
    let diff = self::diff(old, new);
    assert_eq!(diff.compose(old, new, &Picks::none().block(0, Side::New)), "one\r\nTWO");
    assert_eq!(diff.compose(old, new, &Picks::all().block(0, Side::Old)), "one\r\ntwo\r\n");
    // Both versions of the last line: the unterminated one is followed by
    // another line, so it gets its text's line ending.
    let both = Picks::none().row(diff.blocks()[0].rows.start + 1, Side::New);
    assert_eq!(diff.compose(old, new, &both), "one\r\ntwo\r\nTWO");
    let (old, new) = ("one\r\ntwo", "one\r\nTWO\r\n");
    let diff = self::diff(old, new);
    let both = Picks::none().row(diff.blocks()[0].rows.start + 1, Side::New);
    assert_eq!(diff.compose(old, new, &both), "one\r\ntwo\r\nTWO\r\n");
}

#[test]
fn composing_with_ignored_differences_still_gives_each_text_exactly() {
    let old = "if x {\n    work();\n\n}\nold();\n";
    let new = "if x {\n\twork();\n}\nnew();\n";
    let options = options(Whitespace::IgnoreAll, true);
    let diff = Diff::new(old, new, &options);
    check(&diff, old, new, &options);
    assert_eq!(diff.blocks().len(), 1);
    // Old base keeps the old indentation and the old blank line.
    assert_eq!(diff.compose(old, new, &Picks::none().block(0, Side::New)), "if x {\n    work();\n\n}\nnew();\n");
    assert_eq!(diff.compose(old, new, &Picks::all().block(0, Side::Old)), "if x {\n\twork();\n}\nold();\n");
}

#[test]
fn block_ids_survive_edits_elsewhere_in_the_file() {
    let old = "a\nb\nc\nd\ne\nf\ng\nh\n";
    let first = "a\nB\nc\nd\ne\nf\nG\nh\n";
    let before = diff(old, first);
    let [top, bottom] = before.blocks() else { panic!("two blocks expected") };

    // The file keeps being edited: a line is added above both changes, the
    // top change is edited further, the bottom one is left alone.
    let second = "zero\na\nB!\nc\nd\ne\nf\nG\nh\n";
    let after = diff(old, second);
    assert_eq!(after.blocks().len(), 3);
    assert_eq!(after.block_with_id(bottom.id), Some(2));
    assert_eq!(after.block_with_id(top.id), None);

    // The same change in two places is told apart by its order.
    let twice = diff("x\nsame\ny\nsame\nz\n", "x\nSAME\ny\nSAME\nz\n");
    let [one, two] = twice.blocks() else { panic!("two blocks expected") };
    assert_ne!(one.id, two.id);
    assert_eq!((twice.block_with_id(one.id), twice.block_with_id(two.id)), (Some(0), Some(1)));
    // Line endings are not part of the identity.
    let crlf = diff("a\r\nb\r\nc\r\n", "a\r\nB\r\nc\r\n");
    assert_eq!(crlf.blocks()[0].id, diff("a\nb\nc\n", "a\nB\nc\n").blocks()[0].id);
}

#[test]
fn counts_and_unpaired_match_full_diff_summary_and_bounds_wide_lines() {
    let old = "alpha\nbeta\ngamma\ndelta\n";
    let new = "alpha\nBETA\ngamma\ndelta\nepsilon\n";
    let opts = DiffOptions::default();
    let full = Diff::new(old, new, &opts);
    let unpaired = Diff::new_unpaired(old, new, &opts);
    let summary = Diff::counts(old, new, &opts);
    assert_eq!(summary, full.summary());
    assert_eq!(unpaired.summary(), full.summary());
    assert!(unpaired.blocks().iter().all(|b| b.pairs.is_empty()));

    // Wide lines past the word-diff cap return Whole without hanging Myers.
    let wide_old = format!("{}\n", "a,".repeat(12_000));
    let wide_new = format!("{}\n", "b,".repeat(12_000));
    let wide_diff = Diff::new(&wide_old, &wide_new, &opts);
    assert_eq!(wide_diff.blocks().len(), 1);
    let em = crate::emphasize(&wide_old, &wide_new);
    assert_eq!(em.change, crate::LineChange::Whole);
    assert!(em.old.is_empty() && em.new.is_empty());
}
