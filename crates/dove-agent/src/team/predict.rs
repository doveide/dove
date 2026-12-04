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

/// Where `mine` (changed from `my_base`) and `theirs` (changed from
/// `their_base`) change the same or touching lines differently, as git's
/// merge would see them; identical changes don't conflict.
pub fn conflicts(my_base: &str, mine: &str, their_base: &str, theirs: &str) -> Vec<Region> {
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
    let mut changes: Vec<Change> = my_diff.blocks().iter().map(|block| Change { ours: true, base: block.old.clone(), out: block.new.clone() }).collect();
    changes.extend(their_diff.blocks().iter().map(|block| Change {
        ours: false,
        base: bases.as_ref().map_or_else(|| block.old.clone(), |bases| to_my_base(bases.blocks(), &block.old)),
        out: block.new.clone(),
    }));
    changes.sort_by_key(|change| (change.base.start, change.base.end));

    let mut regions = Vec::new();
    let mut cluster: Vec<Change> = Vec::new();
    let mut end = 0;
    for change in changes {
        // Overlapping or touching (no unchanged line between) go together.
        if !cluster.is_empty() && change.base.start > end {
            regions.extend(region(&cluster, (&mine, my_diff.new_lines()), (&theirs, their_diff.new_lines())));
            cluster.clear();
        }
        end = if cluster.is_empty() { change.base.end } else { end.max(change.base.end) };
        cluster.push(change);
    }
    regions.extend(region(&cluster, (&mine, my_diff.new_lines()), (&theirs, their_diff.new_lines())));
    regions
}

/// One side's change: the lines of my base it replaces, and its lines in
/// its own version.
struct Change {
    ours: bool,
    base: Range<usize>,
    out: Range<usize>,
}

/// A run of changes that touch: a conflict when both sides are in it and
/// they don't leave the same text.
fn region(cluster: &[Change], (mine, my_lines): (&str, &LineIndex), (theirs, their_lines): (&str, &LineIndex)) -> Option<Region> {
    let start = cluster.iter().map(|change| change.base.start).min()?;
    let end = cluster.iter().map(|change| change.base.end).max()?;
    let ours = span(cluster.iter().filter(|change| change.ours), start..end, my_lines.len())?;
    let theirs_range = span(cluster.iter().filter(|change| !change.ours), start..end, their_lines.len())?;
    let ours_text = &mine[my_lines.span(ours.clone())];
    let theirs_text = &theirs[their_lines.span(theirs_range.clone())];
    (ours_text != theirs_text).then(|| Region {
        ours,
        theirs: theirs_range,
        ours_text: ours_text.to_owned(),
        theirs_text: theirs_text.to_owned(),
    })
}

/// The lines of one side's version that `base` (lines of my base) became,
/// from its changes in it: the lines around them are unchanged on that
/// side. `None` when the side has no change there.
fn span<'a>(mut changes: impl Iterator<Item = &'a Change>, base: Range<usize>, lines: usize) -> Option<Range<usize>> {
    let first = changes.next()?;
    let last = changes.last().unwrap_or(first);
    let start = first.out.start.saturating_sub(first.base.start.saturating_sub(base.start));
    let end = (last.out.end + base.end.saturating_sub(last.base.end)).min(lines);
    Some(start..end.max(start))
}

/// `range` of their base as lines of my base, through `blocks` (their base
/// → my base). An end that falls in lines the bases don't share takes the
/// whole of that difference.
fn to_my_base(blocks: &[Block], range: &Range<usize>) -> Range<usize> {
    // Lines added (or removed) before `line` of their base, by changes that
    // end at or before it.
    let shift = |line: usize| -> isize {
        blocks
            .iter()
            .take_while(|block| block.old.end <= line)
            .map(|block| block.new.len() as isize - block.old.len() as isize)
            .sum()
    };
    let moved = |line: usize| line.saturating_add_signed(shift(line));
    if range.is_empty() {
        let at = range.start;
        // An insertion inside lines the bases don't share, or where the
        // other base inserted: the whole difference.
        if let Some(block) = blocks.iter().find(|block| (block.old.start < at && at < block.old.end) || (block.old.is_empty() && block.old.start == at)) {
            return block.new.clone();
        }
        let at = moved(at);
        return at..at;
    }
    let inside = |line: usize| blocks.iter().find(|block| block.old.contains(&line));
    let start = inside(range.start).map_or_else(|| moved(range.start), |block| block.new.start);
    let last = range.end - 1;
    let end = inside(last).map_or_else(|| moved(last) + 1, |block| block.new.end);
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
        assert_eq!(
            found,
            vec![Region { ours: 4..5, theirs: 4..5, ours_text: "mine\n".into(), theirs_text: "theirs\n".into() }]
        );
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
}
