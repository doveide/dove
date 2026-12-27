//! The test merge: which lines of my version and a teammate's version of a
//! file would conflict when merged, each version against its own base.

use std::{borrow::Cow, ops::Range};

use dove_diff::{Block, Diff, DiffOptions, LineIndex};

/// Lines both sides changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    /// 0-based lines of my version.
    pub ours: Range<usize>,
    /// 0-based lines of their version.
    pub theirs: Range<usize>,
    pub ours_text: String,
    pub theirs_text: String,
}

/// A conflict region together with the `my_base` ranges that `mine` modified
/// inside it (used to tell an expanded local clobber from an unchanged
/// standing conflict).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConflictSpan {
    pub region: Region,
    pub ours_base: Vec<Range<usize>>,
}

/// Where `mine` (changed from `my_base`) and `theirs` (changed from
/// `their_base`) change the same or touching lines differently, as git's
/// merge would see them; identical changes don't conflict.
pub fn conflicts(my_base: &str, mine: &str, their_base: &str, theirs: &str) -> Vec<Region> {
    conflicts_detailed(my_base, mine, their_base, theirs).into_iter().map(|span| span.region).collect()
}

/// [`conflicts`], also carrying the `my_base` line ranges that `mine`
/// changed inside each conflicting cluster.
pub(crate) fn conflicts_detailed(my_base: &str, mine: &str, their_base: &str, theirs: &str) -> Vec<ConflictSpan> {
    let (my_base, mine, their_base, theirs) = (lf(my_base), lf(mine), lf(their_base), lf(theirs));
    let options = DiffOptions::default();
    let my_diff = Diff::new(&my_base, &mine, &options);
    if !my_diff.has_changes() {
        return Vec::new();
    }
    let their_diff = Diff::new(&their_base, &theirs, &options);
    if !their_diff.has_changes() {
        return Vec::new();
    }
    // Their changes in my base's lines: through the bases' own diff when
    // they differ, so upstream changes between them count for neither side.
    let bases = (my_base != their_base).then(|| Diff::new(&their_base, &my_base, &options));
    let base_blocks = bases.as_ref().map(Diff::blocks);
    let mut changes: Vec<Change> = my_diff
        .blocks()
        .iter()
        .map(|block| Change { ours: true, base: block.old.clone(), own_base: block.old.clone(), out: block.new.clone() })
        .collect();
    changes.extend(their_diff.blocks().iter().map(|block| Change {
        ours: false,
        base: base_blocks.map_or_else(|| block.old.clone(), |blocks| to_my_base(blocks, &block.old)),
        own_base: block.old.clone(),
        out: block.new.clone(),
    }));
    changes.sort_by_key(|change| (change.base.start, change.base.end, change.own_base.start, change.own_base.end));

    let mut regions = Vec::new();
    let mut cluster: Vec<Change> = Vec::new();
    let mut end = 0;
    for change in changes {
        // Overlapping or touching (no unchanged line between) go together.
        if !cluster.is_empty() && change.base.start > end {
            regions.extend(region(&cluster, base_blocks, (&mine, my_diff.new_lines()), (&theirs, their_diff.new_lines())));
            cluster.clear();
        }
        end = if cluster.is_empty() { change.base.end } else { end.max(change.base.end) };
        cluster.push(change);
    }
    regions.extend(region(&cluster, base_blocks, (&mine, my_diff.new_lines()), (&theirs, their_diff.new_lines())));
    regions
}

/// One side's change: the lines of my base it maps to (for clustering),
/// the lines of its own base it replaces, and its lines in its own version.
struct Change {
    ours: bool,
    base: Range<usize>,
    own_base: Range<usize>,
    out: Range<usize>,
}

/// A run of changes that touch: a conflict when both sides are in it and
/// they don't leave the same text.
fn region(
    cluster: &[Change],
    base_blocks: Option<&[Block]>,
    (mine, my_lines): (&str, &LineIndex),
    (theirs, their_lines): (&str, &LineIndex),
) -> Option<ConflictSpan> {
    let start = cluster.iter().map(|change| change.base.start).min()?;
    let end = cluster.iter().map(|change| change.base.end).max()?;
    let ours = span(cluster.iter().filter(|change| change.ours), start..end, my_lines.len())?;
    // Map the cluster span back into `their_base` coordinates before slicing
    // `theirs`, so deltas computed in `my_base` are never applied directly
    // to `theirs` line indices.
    let their_base_span = match base_blocks {
        None => start..end,
        Some(blocks) => {
            let mapped = to_their_base(blocks, &(start..end));
            let t_start = cluster.iter().filter(|change| !change.ours).map(|change| change.own_base.start).min()?;
            let t_end = cluster.iter().filter(|change| !change.ours).map(|change| change.own_base.end).max()?;
            mapped.start.min(t_start)..mapped.end.max(t_end)
        }
    };
    let theirs_range = span(cluster.iter().filter(|change| !change.ours), their_base_span, their_lines.len())?;
    let ours_text = &mine[my_lines.span(ours.clone())];
    let theirs_text = &theirs[their_lines.span(theirs_range.clone())];
    (ours_text != theirs_text).then(|| {
        let ours_base = cluster.iter().filter(|change| change.ours).map(|change| change.own_base.clone()).collect();
        ConflictSpan {
            region: Region { ours, theirs: theirs_range, ours_text: ours_text.to_owned(), theirs_text: theirs_text.to_owned() },
            ours_base,
        }
    })
}

/// The lines of one side's version that `base` (lines of that side's own
/// base) became, from its changes in it: the lines around them are
/// unchanged on that side. `None` when the side has no change there.
fn span<'a>(mut changes: impl Iterator<Item = &'a Change>, base: Range<usize>, lines: usize) -> Option<Range<usize>> {
    let first = changes.next()?;
    let last = changes.last().unwrap_or(first);
    let start = first.out.start.saturating_sub(first.own_base.start.saturating_sub(base.start));
    let end = (last.out.end + base.end.saturating_sub(last.own_base.end)).min(lines);
    Some(start..end.max(start))
}

/// `range` of their base as lines of my base, through `blocks` (their base
/// → my base). An end that falls in lines the bases don't share takes the
/// whole of that difference.
fn to_my_base(blocks: &[Block], range: &Range<usize>) -> Range<usize> {
    map_base(blocks, range, true)
}

/// `range` of my base as lines of their base, through `blocks` (their base
/// → my base), the inverse of [`to_my_base`].
fn to_their_base(blocks: &[Block], range: &Range<usize>) -> Range<usize> {
    map_base(blocks, range, false)
}

fn map_base(blocks: &[Block], range: &Range<usize>, forward: bool) -> Range<usize> {
    let src = |block: &Block| -> Range<usize> { if forward { block.old.clone() } else { block.new.clone() } };
    let dst = |block: &Block| -> Range<usize> { if forward { block.new.clone() } else { block.old.clone() } };
    // Lines added (or removed) before `line` in `src` coordinates, by blocks
    // that end at or before it.
    let shift = |line: usize| -> isize {
        blocks.iter().take_while(|block| src(block).end <= line).map(|block| dst(block).len() as isize - src(block).len() as isize).sum()
    };
    let moved = |line: usize| line.saturating_add_signed(shift(line));
    if range.is_empty() {
        let at = range.start;
        // An insertion inside lines the bases don't share, or where the
        // other base inserted: the whole difference.
        if let Some(block) = blocks.iter().find(|block| {
            let s = src(block);
            (s.start < at && at < s.end) || (s.is_empty() && s.start == at)
        }) {
            return dst(block);
        }
        let at = moved(at);
        return at..at;
    }
    let inside = |line: usize| blocks.iter().find(|block| src(block).contains(&line));
    let start = inside(range.start).map_or_else(|| moved(range.start), |block| dst(block).start);
    let last = range.end - 1;
    let end = inside(last).map_or_else(|| moved(last) + 1, |block| dst(block).end);
    start..end.max(start)
}

/// `text` with CRLF line endings as LF.
fn lf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") { Cow::Owned(text.replace("\r\n", "\n")) } else { Cow::Borrowed(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `count` numbered lines, `l0`…
    fn lines(count: usize) -> Vec<String> {
        (0..count).map(|n| format!("l{n}")).collect()
    }

    fn text(lines: &[String]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    /// `base` with line `at` set to `to`.
    fn set(base: &[String], at: usize, to: &str) -> Vec<String> {
        let mut out = base.to_vec();
        out[at] = to.to_owned();
        out
    }

    fn insert(base: &[String], at: usize, line: &str) -> Vec<String> {
        let mut out = base.to_vec();
        out.insert(at, line.to_owned());
        out
    }

    #[test]
    fn same_base_same_line_changed_differently_conflicts() {
        let base = lines(10);
        let mine = set(&base, 4, "mine");
        let theirs = set(&base, 4, "theirs");
        let found = conflicts(&text(&base), &text(&mine), &text(&base), &text(&theirs));
        assert_eq!(found, vec![Region { ours: 4..5, theirs: 4..5, ours_text: "mine\n".into(), theirs_text: "theirs\n".into() }]);
    }

    #[test]
    fn changes_far_apart_dont_conflict() {
        let base = lines(10);
        let found = conflicts(&text(&base), &text(&set(&base, 1, "mine")), &text(&base), &text(&set(&base, 8, "theirs")));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn identical_edits_dont_conflict() {
        let base = lines(10);
        let both = text(&set(&base, 4, "same"));
        assert!(conflicts(&text(&base), &both, &text(&base), &both).is_empty());
    }

    #[test]
    fn adjacent_edits_conflict() {
        let base = lines(10);
        let found = conflicts(&text(&base), &text(&set(&base, 4, "mine")), &text(&base), &text(&set(&base, 5, "theirs")));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].ours.clone(), found[0].theirs.clone()), (4..6, 4..6));
        assert_eq!(found[0].ours_text, "mine\nl5\n");
        assert_eq!(found[0].theirs_text, "l4\ntheirs\n");
    }

    #[test]
    fn one_unchanged_line_between_keeps_them_apart() {
        let base = lines(10);
        let found = conflicts(&text(&base), &text(&set(&base, 4, "mine")), &text(&base), &text(&set(&base, 6, "theirs")));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn insertions_at_the_same_point_conflict() {
        let base = lines(10);
        let found = conflicts(&text(&base), &text(&insert(&base, 5, "mine")), &text(&base), &text(&insert(&base, 5, "theirs")));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].ours.clone(), found[0].theirs.clone()), (5..6, 5..6));
        assert_eq!((found[0].ours_text.as_str(), found[0].theirs_text.as_str()), ("mine\n", "theirs\n"));
        // The same line inserted by both is no conflict.
        let both = text(&insert(&base, 5, "same"));
        assert!(conflicts(&text(&base), &both, &text(&base), &both).is_empty());
    }

    #[test]
    fn an_insertion_next_to_a_change_conflicts() {
        let base = lines(10);
        // They insert right after line 4, which I change.
        let found = conflicts(&text(&base), &text(&set(&base, 4, "mine")), &text(&base), &text(&insert(&base, 5, "theirs")));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].ours_text, "mine\n");
        assert_eq!(found[0].theirs_text, "l4\ntheirs\n");
        // And right before it.
        let found = conflicts(&text(&base), &text(&set(&base, 4, "mine")), &text(&base), &text(&insert(&base, 4, "theirs")));
        assert_eq!(found.len(), 1, "{found:?}");
        // An insertion one unchanged line away is not.
        let found = conflicts(&text(&base), &text(&set(&base, 4, "mine")), &text(&base), &text(&insert(&base, 6, "theirs")));
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn upstream_changes_between_the_bases_are_nobodys_work() {
        // My branch left the default branch later than theirs: my base has
        // an upstream edit (line 5) and three new lines (after line 1)
        // their base doesn't.
        let their_base = lines(20);
        let mut my_base = set(&their_base, 5, "upstream");
        for n in 0..3 {
            my_base.insert(2, format!("new{n}"));
        }
        // I change line 15 (18 in my base); they change line 10: apart.
        let mine = set(&my_base, 18, "mine");
        let theirs = set(&their_base, 10, "theirs");
        assert!(conflicts(&text(&my_base), &text(&mine), &text(&their_base), &text(&theirs)).is_empty());
        // The upstream edit itself is in neither side's changes, though it
        // sits next to their line 4 and my line 6 (9 in my base).
        let theirs = set(&their_base, 4, "theirs");
        let mine = set(&my_base, 9, "mine");
        assert!(conflicts(&text(&my_base), &text(&mine), &text(&their_base), &text(&theirs)).is_empty());
        // Their line 10 is my base's line 13: changing it conflicts.
        let theirs = set(&their_base, 10, "theirs");
        let mine = set(&my_base, 13, "mine");
        let found = conflicts(&text(&my_base), &text(&mine), &text(&their_base), &text(&theirs));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].ours.clone(), found[0].theirs.clone()), (13..14, 10..11));
        assert_eq!((found[0].ours_text.as_str(), found[0].theirs_text.as_str()), ("mine\n", "theirs\n"));
    }

    #[test]
    fn a_change_over_lines_the_bases_differ_in_takes_the_whole_difference() {
        let their_base = lines(10);
        let my_base = set(&their_base, 5, "upstream");
        // They rewrote line 5 as it was in their base; I change it as it is in mine.
        let theirs = set(&their_base, 5, "theirs");
        let mine = set(&my_base, 5, "mine");
        let found = conflicts(&text(&my_base), &text(&mine), &text(&their_base), &text(&theirs));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].theirs_text, "theirs\n");
    }

    #[test]
    fn line_endings_dont_count() {
        let base = text(&lines(6));
        let mine = text(&set(&lines(6), 2, "mine")).replace('\n', "\r\n");
        assert!(conflicts(&base, &mine, &base.replace('\n', "\r\n"), &base).is_empty());
        let theirs = text(&set(&lines(6), 2, "theirs"));
        let found = conflicts(&base.replace('\n', "\r\n"), &mine, &base, &theirs);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ours_text, "mine\n");
    }

    #[test]
    fn several_regions_are_reported_apart() {
        let base = lines(30);
        let mine = set(&set(&base, 3, "m3"), 20, "m20");
        let theirs = set(&set(&base, 3, "t3"), 21, "t21");
        let found = conflicts(&text(&base), &text(&mine), &text(&base), &text(&theirs));
        assert_eq!(found.iter().map(|region| region.theirs.clone()).collect::<Vec<_>>(), vec![3..4, 20..22]);
    }

    #[test]
    fn cross_base_upstream_insertions_never_shift_their_slice_into_unrelated_lines() {
        // their_base: 20 lines (l0..l19).
        // my_base: 5 upstream lines (u0..u4) inserted before l10, shifting l10 -> index 15.
        let their_base = lines(20);
        let mut my_base = their_base.clone();
        for k in (0..5).rev() {
            my_base.insert(10, format!("u{k}"));
        }
        // Teammate edits l10 (index 10 in their_base, index 15 in my_base).
        let theirs = set(&their_base, 10, "THEIRS_L10");

        // Case 1: editing 9..15 (l9 + u0..u4, touching l10 at 15) must slice
        // ONLY l9 + THEIRS_L10 (9..11) in theirs — never unrelated l4..l8.
        let mut mine = my_base.clone();
        for (i, line) in mine.iter_mut().enumerate().take(15).skip(9) {
            *line = format!("MINE_{i}");
        }
        let found = conflicts(&text(&my_base), &text(&mine), &text(&their_base), &text(&theirs));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].theirs, 9..11, "{found:?}");
        assert_eq!(found[0].theirs_text, "l9\nTHEIRS_L10\n", "{found:?}");
        assert!(!found[0].theirs_text.contains("l4"), "{found:?}");

        // Case 2: editing ONLY u4 (index 14 in my_base, absent from their_base,
        // adjacent to l10) must NEVER pull untouched l9 into region.theirs.
        let mine_u4 = set(&my_base, 14, "MINE_U4");
        let found_u4 = conflicts(&text(&my_base), &text(&mine_u4), &text(&their_base), &text(&theirs));
        assert_eq!(found_u4.len(), 1, "{found_u4:?}");
        assert_eq!(found_u4[0].theirs, 10..11, "{found_u4:?}");
        assert_eq!(found_u4[0].theirs_text, "THEIRS_L10\n", "{found_u4:?}");
        assert!(!found_u4[0].theirs_text.contains("l9"), "{found_u4:?}");

        // Case 3: upstream lines inserted AFTER l10 (before l11); editing u0..u4 + l11
        // slices only l10..l12 (never l12..l16), and editing only u0 never pulls l11.
        let mut my_base_after = their_base.clone();
        for k in (0..5).rev() {
            my_base_after.insert(11, format!("u{k}"));
        }
        let mut mine_after = my_base_after.clone();
        for (i, line) in mine_after.iter_mut().enumerate().take(17).skip(11) {
            *line = format!("MINE_{i}");
        }
        let found_after = conflicts(&text(&my_base_after), &text(&mine_after), &text(&their_base), &text(&theirs));
        assert_eq!(found_after.len(), 1, "{found_after:?}");
        assert_eq!(found_after[0].theirs, 10..12, "{found_after:?}");
        assert_eq!(found_after[0].theirs_text, "THEIRS_L10\nl11\n", "{found_after:?}");

        let mine_u0 = set(&my_base_after, 11, "MINE_U0");
        let found_u0 = conflicts(&text(&my_base_after), &text(&mine_u0), &text(&their_base), &text(&theirs));
        assert_eq!(found_u0.len(), 1, "{found_u0:?}");
        assert_eq!(found_u0[0].theirs, 10..11, "{found_u0:?}");
        assert_eq!(found_u0[0].theirs_text, "THEIRS_L10\n", "{found_u0:?}");

        // Case 4: upstream lines DELETED before l10 (l5..l10 removed in my_base);
        // editing l10 (index 5 in my_base) maps cleanly back to index 10 in theirs.
        let mut my_base_del = their_base.clone();
        my_base_del.drain(5..10);
        let mine_del = set(&my_base_del, 5, "MINE_L10");
        let found_del = conflicts(&text(&my_base_del), &text(&mine_del), &text(&their_base), &text(&theirs));
        assert_eq!(found_del.len(), 1, "{found_del:?}");
        assert_eq!(found_del[0].theirs, 10..11, "{found_del:?}");
        assert_eq!(found_del[0].theirs_text, "THEIRS_L10\n", "{found_del:?}");
    }
}
