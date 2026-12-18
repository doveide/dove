//! What a selection holds and what a search finds, against the rows and
//! lines of a diff: plain data, like the rest of the row model. Folded rows
//! are rows like any other here, so a selection across a fold copies the
//! folded lines and a search reaches them.

use std::ops::Range;

use dove_diff::{Diff, RowKind, Side};

use super::model::{CONTEXT, FoldOpen, FoldRegion, Mode, advance, row_line};

/// The byte of `line` drawn at byte `shown` of
/// [`expand_tabs`](super::model::expand_tabs)`(line)`: the inverse of
/// [`display_offset`](super::model::display_offset). A position inside a
/// tab's spaces is the tab itself.
pub fn source_offset(line: &str, shown: usize) -> usize {
    if !line.as_bytes().contains(&b'\t') {
        return shown.min(line.len());
    }
    let (mut column, mut at_shown) = (0, 0);
    for (at, c) in line.char_indices() {
        let width = advance(c, column);
        let len = if c == '\t' { width as usize } else { c.len_utf8() };
        if at_shown + len > shown {
            return at;
        }
        at_shown += len;
        column += width;
    }
    line.len()
}

/// The byte of `line` at display column `column`: where a pointer that far
/// along the line is, when the line's shape is not at hand. Past the end is
/// the end; inside a tab or a wide character is that character.
pub fn offset_at_column(line: &str, column: u32) -> usize {
    let mut at_column = 0;
    for (at, c) in line.char_indices() {
        let width = advance(c, at_column);
        if at_column + width > column {
            return at;
        }
        at_column += width;
    }
    line.len()
}

impl FoldOpen {
    /// Open just enough to show the row `offset` from the region's first
    /// with [`CONTEXT`] rows around it, from the nearer end.
    pub fn reveal(&mut self, offset: usize, len: usize) {
        let hidden = self.hidden(len);
        if !hidden.contains(&offset) {
            return;
        }
        if offset - hidden.start <= hidden.end - 1 - offset {
            self.top = (offset + 1 + CONTEXT).min(len - self.bottom);
        } else {
            self.bottom = (len - offset + CONTEXT).min(len - self.top);
        }
    }
}

/// The fold hiding `row` (in `mode`'s numbering), when one does.
pub fn fold_hiding(regions: &[FoldRegion], open: &[FoldOpen], mode: Mode, row: usize) -> Option<usize> {
    // Regions are in row order: the last one that starts at or before the row.
    let index = regions.partition_point(|region| region.start(mode) <= row).checked_sub(1)?;
    let region = &regions[index];
    let hidden = open.get(index).copied().unwrap_or_default().hidden(region.len());
    let start = region.start(mode);
    (start + hidden.start..start + hidden.end).contains(&row).then_some(index)
}

/// How many of the rows `rows` (in `mode`'s numbering) are folded away.
pub fn folded_in(regions: &[FoldRegion], open: &[FoldOpen], mode: Mode, rows: &Range<usize>) -> usize {
    let first = regions.partition_point(|region| region.start(mode) + region.len() <= rows.start);
    regions[first..]
        .iter()
        .enumerate()
        .take_while(|(_, region)| region.start(mode) < rows.end)
        .map(|(offset, region)| {
            let hidden = open.get(first + offset).copied().unwrap_or_default().hidden(region.len());
            let start = region.start(mode);
            (start + hidden.end).min(rows.end).saturating_sub((start + hidden.start).max(rows.start))
        })
        .sum()
}

/// The text of whole rows, one line each, as copying a line selection gives
/// it: every row in unified (removed lines, then added ones), and in split
/// the lines `side` has on those rows.
pub fn lines_text(diff: &Diff, old: &str, new: &str, mode: Mode, side: Side, rows: Range<usize>) -> String {
    let mut text = String::new();
    let mut push = |side: Side, line: usize| {
        text.push_str(match side {
            Side::Old => diff.old_lines().line(old, line),
            Side::New => diff.new_lines().line(new, line),
        });
        text.push('\n');
    };
    match mode {
        Mode::Unified => {
            for row in diff.rows_in(rows) {
                match (row.kind, row.old, row.new) {
                    (RowKind::Removed, Some(line), _) => push(Side::Old, line),
                    (_, _, Some(line)) => push(Side::New, line),
                    _ => {}
                }
            }
        }
        Mode::Split => {
            for row in diff.side_rows_in(rows) {
                let line = match side {
                    Side::Old => row.old,
                    Side::New => row.new,
                };
                if let Some(line) = line {
                    push(side, line);
                }
            }
        }
    }
    text
}

/// A place in the text of the diff: a row of the mode's numbering and a
/// byte in that row's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextPoint {
    pub row: usize,
    pub offset: usize,
}

/// The text between two places, as dragging over the code selects it. In
/// split the selection stays on `side` and filler rows add nothing.
pub fn text_between(diff: &Diff, old: &str, new: &str, mode: Mode, side: Side, from: TextPoint, to: TextPoint) -> String {
    let (from, to) = if from <= to { (from, to) } else { (to, from) };
    let mut text = String::new();
    let mut first = true;
    for row in from.row..=to.row {
        let Some((line_side, line)) = row_line(diff, mode, side, row) else {
            continue;
        };
        let line = match line_side {
            Side::Old => diff.old_lines().line(old, line),
            Side::New => diff.new_lines().line(new, line),
        };
        let start = if row == from.row { clamp_to_char(line, from.offset) } else { 0 };
        let end = if row == to.row { clamp_to_char(line, to.offset) } else { line.len() };
        if !first {
            text.push('\n');
        }
        first = false;
        text.push_str(&line[start.min(end)..end]);
    }
    text
}

/// `offset` moved back to a character boundary of `line`.
pub fn clamp_to_char(line: &str, offset: usize) -> usize {
    let mut offset = offset.min(line.len());
    while !line.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// The word around byte `offset` of `line`: a run of letters, digits and
/// `_`, or the single character there.
pub fn word_at(line: &str, offset: usize) -> Range<usize> {
    let offset = clamp_to_char(line, offset);
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let Some(at) = line[offset..].chars().next() else {
        return offset..offset;
    };
    if !is_word(at) {
        return offset..offset + at.len_utf8();
    }
    let start = line[..offset].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(offset, |(index, _)| index);
    let end = line[offset..].char_indices().find(|(_, c)| !is_word(*c)).map_or(line.len(), |(index, _)| offset + index);
    start..end
}

/// One place the text being searched for occurs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// The unified row it is on.
    pub row: usize,
    pub side: Side,
    pub line: usize,
    /// The bytes of the line.
    pub range: Range<usize>,
}

/// Maximum search matches reported per file, preventing memory blowups when
/// searching a single common letter across a huge file.
const MAX_FIND_MATCHES: usize = 50_000;

/// Find every non-overlapping occurrence of `needle` inside `haystack`.
/// When `!exact`, performs zero-allocation ASCII case-insensitive matching.
fn find_in_slice(haystack: &str, needle: &str, exact: bool, mut on_match: impl FnMut(usize) -> bool) {
    if exact {
        for (at, _) in haystack.match_indices(needle) {
            if !on_match(at) {
                break;
            }
        }
        return;
    }
    let hay = haystack.as_bytes();
    let needle_lower: Vec<u8> = needle.as_bytes().iter().map(u8::to_ascii_lowercase).collect();
    let nlen = needle_lower.len();
    if nlen == 0 || hay.len() < nlen {
        return;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let mut i = 0;
    let last = hay.len() - nlen;
    while i <= last {
        let b = hay[i];
        if (b == first_lo || b == first_hi)
            && hay[i..i + nlen].iter().zip(&needle_lower).all(|(h, &n)| h.to_ascii_lowercase() == n)
            && haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + nlen)
        {
            if !on_match(i) {
                break;
            }
            i += nlen;
        } else {
            i += 1;
        }
    }
}

/// Every place `needle` occurs in the diff, in row order: in the new text,
/// and in the old text on removed lines (an unchanged line is one row and
/// is found once). Letters match whatever their case unless `needle` has a
/// capital in it.
pub fn find_matches(diff: &Diff, old: &str, new: &str, needle: &str) -> Vec<Match> {
    if needle.is_empty() || needle.contains('\n') {
        return Vec::new();
    }
    let exact = needle.chars().any(char::is_uppercase);
    let mut matches = Vec::new();
    let new_lines = diff.lines(Side::New);
    find_in_slice(new, needle, exact, |at| {
        let line = new_lines.line_at(at);
        let range = new_lines.range(line);
        if at + needle.len() > range.end {
            return true;
        }
        let row = diff.row_of(Side::New, line);
        matches.push(Match { row, side: Side::New, line, range: at - range.start..at - range.start + needle.len() });
        matches.len() < MAX_FIND_MATCHES
    });
    // On Side::Old, only removed lines (inside changed blocks) can match;
    // scanning blocks directly avoids scanning the whole unchanged old text.
    let old_lines = diff.lines(Side::Old);
    'blocks: for block in diff.blocks() {
        for line in block.old.clone() {
            if matches.len() >= MAX_FIND_MATCHES {
                break 'blocks;
            }
            let row = diff.row_of(Side::Old, line);
            if diff.row(row).kind != RowKind::Removed {
                continue;
            }
            let text = old_lines.line(old, line);
            find_in_slice(text, needle, exact, |at| {
                matches.push(Match { row, side: Side::Old, line, range: at..at + needle.len() });
                matches.len() < MAX_FIND_MATCHES
            });
        }
    }
    matches.sort_by_key(|a| (a.row, a.range.start));
    matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use dove_diff::DiffOptions;

    use super::super::model::{Sheet, SheetInput, display_offset, expand_tabs, fold_regions};

    /// `count` numbered lines, and the same with the lines in `changed`
    /// replaced.
    fn edited(count: usize, changed: &[usize]) -> (String, String) {
        let old = (0..count).map(|line| format!("line {line}\n")).collect();
        let new =
            (0..count).map(|line| if changed.contains(&line) { format!("changed {line}\n") } else { format!("line {line}\n") }).collect();
        (old, new)
    }

    #[test]
    fn display_and_source_offsets_are_inverse_around_tabs() {
        let line = "\tif x {\t// é";
        let shown = expand_tabs(line);
        for (offset, _) in line.char_indices().chain([(line.len(), ' ')]) {
            let display = display_offset(line, offset);
            assert!(shown.is_char_boundary(display));
            assert_eq!(source_offset(line, display), offset, "offset {offset}");
        }
        // Inside a tab's spaces is the tab.
        assert_eq!(source_offset(line, 2), 0);
        assert_eq!(source_offset("abc", 9), 3);
    }

    #[test]
    fn revealing_a_row_opens_the_nearer_end_with_context() {
        let mut open = FoldOpen::default();
        open.reveal(2, 40);
        assert_eq!(open, FoldOpen { top: 6, bottom: 0 });
        let mut open = FoldOpen::default();
        open.reveal(37, 40);
        assert_eq!(open, FoldOpen { top: 0, bottom: 6 });
        // Already showing: nothing changes.
        open.reveal(38, 40);
        assert_eq!(open, FoldOpen { top: 0, bottom: 6 });
        let mut open = FoldOpen { top: 5, bottom: 5 };
        open.reveal(6, 12);
        assert!(!open.hidden(12).contains(&6));
    }

    #[test]
    fn a_line_selection_copies_its_rows_folded_or_not() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        // Row 10 is the removed line, row 11 the added one.
        assert_eq!(lines_text(&diff, &old, &new, Mode::Unified, Side::New, 9..13), "line 9\nline 10\nchanged 10\nline 11\n");
        // Across the fold between the changes: every folded line is there.
        let text = lines_text(&diff, &old, &new, Mode::Unified, Side::New, 12..62);
        assert_eq!(text.lines().count(), 50);
        assert!(text.starts_with("line 11\n") && text.contains("line 40\n") && text.ends_with("line 59\nline 60\n"));
        let regions = fold_regions(&diff, &new);
        assert_eq!(regions[1].rows, 15..58);
        assert_eq!(folded_in(&regions, &[], Mode::Unified, &(12..62)), 43);
        assert_eq!(folded_in(&regions, &[], Mode::Unified, &(20..30)), 10);
        let mut open = vec![FoldOpen::default(); 3];
        open[1].open_down(10, 43);
        assert_eq!(folded_in(&regions, &open, Mode::Unified, &(12..62)), 33);
        assert_eq!(folded_in(&regions, &open, Mode::Unified, &(9..13)), 0);
    }

    #[test]
    fn in_split_a_line_selection_copies_one_side() {
        let old = "fn a() {\n    one();\n}\n";
        let new = "fn a() {\n    two();\n    three();\n}\n";
        let diff = Diff::new(old, new, &DiffOptions::default());
        // Rows: fn | fn, one | two, (nothing) | three, } | }.
        assert_eq!(lines_text(&diff, old, new, Mode::Split, Side::New, 1..3), "    two();\n    three();\n");
        assert_eq!(lines_text(&diff, old, new, Mode::Split, Side::Old, 1..3), "    one();\n");
        assert_eq!(lines_text(&diff, old, new, Mode::Split, Side::Old, 0..4), old);
        assert_eq!(lines_text(&diff, old, new, Mode::Split, Side::New, 0..4), new);
    }

    #[test]
    fn a_column_is_the_character_drawn_there() {
        assert_eq!(offset_at_column("let x = 1;", 4), 4);
        assert_eq!(offset_at_column("let x", 40), 5);
        // A tab runs to column 4; anywhere in it is the tab.
        assert_eq!(offset_at_column("\tx", 3), 0);
        assert_eq!(offset_at_column("\tx", 4), 1);
        // A wide character takes two columns.
        assert_eq!(offset_at_column("日本", 1), 0);
        assert_eq!(offset_at_column("日本", 2), 3);
    }

    #[test]
    fn a_text_selection_maps_to_the_text_between_its_ends() {
        let old = "fn a() {\n    one();\n}\n";
        let new = "fn a() {\n    two();\n    three();\n}\n";
        let diff = Diff::new(old, new, &DiffOptions::default());
        let point = |row, offset| TextPoint { row, offset };
        // Unified: rows are fn, -one, +two, +three, }.
        assert_eq!(text_between(&diff, old, new, Mode::Unified, Side::New, point(0, 3), point(0, 4)), "a");
        assert_eq!(text_between(&diff, old, new, Mode::Unified, Side::New, point(1, 4), point(3, 9)), "one();\n    two();\n    three");
        // Backwards is the same text.
        assert_eq!(text_between(&diff, old, new, Mode::Unified, Side::New, point(3, 9), point(1, 4)), "one();\n    two();\n    three");
        // Split: one side only; the filler opposite `three` adds nothing.
        assert_eq!(diff.side_row_count(), 4);
        assert_eq!(text_between(&diff, old, new, Mode::Split, Side::Old, point(0, 0), point(3, 1)), "fn a() {\n    one();\n}");
        assert_eq!(text_between(&diff, old, new, Mode::Split, Side::New, point(1, 4), point(2, 11)), "two();\n    three()");
        // An offset past the line, or inside a character, is clamped.
        let accented = Diff::new("é\n", "é\n", &DiffOptions::default());
        assert_eq!(text_between(&accented, "é\n", "é\n", Mode::Unified, Side::New, point(0, 1), point(0, 99)), "é");
    }

    #[test]
    fn a_word_is_letters_digits_and_underscores() {
        let line = "let debounce_ms = settings.gutter;";
        assert_eq!(&line[word_at(line, 6)], "debounce_ms");
        assert_eq!(&line[word_at(line, 4)], "debounce_ms");
        assert_eq!(&line[word_at(line, 16)], "=");
        assert_eq!(&line[word_at(line, 27)], "gutter");
        assert_eq!(word_at(line, line.len()), line.len()..line.len());
    }

    #[test]
    fn find_reports_each_place_once_in_row_order() {
        let old = "alpha\nbeta gamma\nGamma ray\nomega\n";
        let new = "alpha\nbeta delta\nGamma ray\nomega gamma\n";
        let diff = Diff::new(old, new, &DiffOptions::default());
        let found = find_matches(&diff, old, new, "gamma");
        let places: Vec<_> = found.iter().map(|found| (found.row, found.side, found.line, found.range.clone())).collect();
        assert_eq!(
            places,
            [
                // The removed line.
                (1, Side::Old, 1, 5..10),
                // The unchanged line, once, whatever its case.
                (3, Side::New, 2, 0..5),
                // The added line (the rows run: alpha, -beta, +beta, Gamma, -omega, +omega).
                (5, Side::New, 3, 6..11),
            ]
        );
        // A capital makes the search exact.
        let exact = find_matches(&diff, old, new, "Gamma");
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].row, 3);
        assert!(find_matches(&diff, old, new, "").is_empty());
        assert!(find_matches(&diff, old, new, "nowhere").is_empty());
        assert!(find_matches(&diff, old, new, "alpha\nbeta").is_empty());
    }

    #[test]
    fn find_reaches_rows_behind_folds() {
        let (old, new) = edited(100, &[10, 60]);
        let diff = Diff::new(&old, &new, &DiffOptions::default());
        let found = find_matches(&diff, &old, &new, "line 40");
        assert_eq!(found.len(), 1);
        let regions = fold_regions(&diff, &new);
        // It is behind the middle fold; revealing it there shows it.
        assert_eq!(fold_hiding(&regions, &[], Mode::Unified, found[0].row), Some(1));
        let input = SheetInput { mode: Mode::Unified, rows: diff.row_count(), regions: &regions, open: &[], wrapped: None, hosts: &[] };
        assert_eq!(Sheet::of_rows(&input).row_top(found[0].row, None), None);
        let mut open = vec![FoldOpen::default(); 3];
        open[1].reveal(found[0].row - regions[1].rows.start, regions[1].len());
        assert_eq!(fold_hiding(&regions, &open, Mode::Unified, found[0].row), None);
        let input = SheetInput { open: &open, ..input };
        assert!(Sheet::of_rows(&input).row_top(found[0].row, None).is_some());
        // The same line in the side-by-side numbering.
        let side_row = diff.side_row_of(found[0].side, found[0].line);
        assert_eq!(fold_hiding(&regions, &[], Mode::Split, side_row), Some(1));
        assert_eq!(fold_hiding(&regions, &open, Mode::Split, side_row), None);
        // A row no fold holds.
        assert_eq!(fold_hiding(&regions, &[], Mode::Unified, 11), None);
    }
}
