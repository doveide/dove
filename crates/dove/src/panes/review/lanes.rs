//! The thread lane: which marker and which range bar each line shows.
//!
//! A thread's marker sits on the last line of its range, beside the card
//! that hangs under that line; a range of several lines also has a bar down
//! the lane from its first line to its last. Where threads overlap, the one
//! that most needs the user wins ([`urgency`]). The index is rebuilt when
//! the threads change, so the lane asks it once per line on screen.

use std::ops::Range;

use dove_review::{Marker, Severity, ThreadId};
use gpui_kit::Hsla;
use gpui_kit::assets::IconName;

use crate::theme::Tokens;

/// How much a marker needs the user: lower comes first. To check, then
/// findings by severity, working, open, draft, pending, outdated, resolved.
pub(crate) fn urgency(marker: Marker) -> u8 {
    match marker {
        Marker::ToCheck => 0,
        Marker::Finding(Severity::Blocker) => 1,
        Marker::Finding(Severity::Major) => 2,
        Marker::Finding(Severity::Minor) => 3,
        Marker::Working => 4,
        Marker::Open => 5,
        Marker::Draft => 6,
        Marker::Pending => 7,
        Marker::Outdated => 8,
        Marker::Resolved => 9,
    }
}

/// A marker's icon and colour.
pub(crate) fn marker_face(marker: Marker, t: &Tokens) -> (IconName, Hsla) {
    match marker {
        Marker::Draft => (IconName::MessageSquareText, t.accent),
        Marker::Pending => (IconName::MessageSquareDashed, t.text_secondary),
        Marker::Open => (IconName::MessageSquare, t.accent),
        Marker::Working => (IconName::MessageSquareMore, t.accent),
        Marker::ToCheck => (IconName::MessageSquareDot, t.warning),
        Marker::Resolved => (IconName::MessageSquareCheck, t.status_done.opacity(0.8)),
        Marker::Outdated => (IconName::MessageSquareOff, t.text_muted),
        Marker::Finding(Severity::Blocker) => (IconName::MessageSquareWarning, t.danger),
        Marker::Finding(Severity::Major) => (IconName::MessageSquareWarning, t.warning),
        Marker::Finding(Severity::Minor) => (IconName::MessageSquareWarning, t.text_secondary),
    }
}

/// The line a thread's marker and card go on: the last of its range (the
/// line it sits before, for an empty one).
pub(crate) fn marker_line(range: &Range<usize>) -> usize {
    range.end.checked_sub(1).filter(|_| !range.is_empty()).unwrap_or(range.start)
}

/// What the lane shows on one line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaneLook {
    /// The thread whose marker is on the line.
    pub marker: Option<(ThreadId, Marker)>,
    /// The range bar passing the line: its thread's marker (for the colour),
    /// and whether the range starts and ends on the line.
    pub bar: Option<(Marker, bool, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    thread: ThreadId,
    marker: Marker,
    range: Range<usize>,
}

/// The threads of one side of one file, by line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaneIndex {
    /// By first line.
    spans: Vec<Span>,
    /// The most lines any span covers, so a look back stops in time.
    longest: usize,
}

impl LaneIndex {
    pub fn new(threads: impl IntoIterator<Item = (ThreadId, Marker, Range<usize>)>) -> Self {
        let mut spans: Vec<Span> = threads.into_iter().map(|(thread, marker, range)| Span { thread, marker, range }).collect();
        spans.sort_by_key(|span| (span.range.start, span.thread));
        let longest = spans.iter().map(|span| span.range.len().max(1)).max().unwrap_or(0);
        Self { spans, longest }
    }

    /// The spans that may hold `line`: those starting at or before it,
    /// back as far as the longest span reaches.
    fn near(&self, line: usize) -> impl Iterator<Item = &Span> {
        let end = self.spans.partition_point(|span| span.range.start <= line);
        let from = self.spans[..end].partition_point(|span| span.range.start + self.longest <= line);
        self.spans[from..end].iter()
    }

    /// What the lane shows on `line`.
    pub fn look(&self, line: usize) -> LaneLook {
        let mut look = LaneLook::default();
        for span in self.near(line) {
            if marker_line(&span.range) == line && look.marker.is_none_or(|(_, marker)| urgency(span.marker) < urgency(marker)) {
                look.marker = Some((span.thread, span.marker));
            }
            if span.range.len() > 1
                && span.range.contains(&line)
                && look.bar.is_none_or(|(marker, ..)| urgency(span.marker) < urgency(marker))
            {
                look.bar = Some((span.marker, span.range.start == line, span.range.end == line + 1));
            }
        }
        look
    }

    /// The threads whose markers are on `lines`: how many, and the one that
    /// most needs the user (what a fold row hiding them shows).
    pub fn within(&self, lines: &Range<usize>) -> (usize, Option<(ThreadId, Marker)>) {
        let mut count = 0;
        let mut first: Option<(ThreadId, Marker)> = None;
        for span in self.spans.iter().filter(|span| lines.contains(&marker_line(&span.range))) {
            count += 1;
            if first.is_none_or(|(_, marker)| urgency(span.marker) < urgency(marker)) {
                first = Some((span.thread, span.marker));
            }
        }
        (count, first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn index() -> LaneIndex {
        LaneIndex::new([
            (ThreadId(1), Marker::Pending, 10..13),
            (ThreadId(2), Marker::ToCheck, 12..13),
            (ThreadId(3), Marker::Resolved, 40..41),
            (ThreadId(4), Marker::Draft, 50..50),
        ])
    }

    #[test]
    fn the_marker_sits_on_the_last_line_and_the_bar_runs_the_range() {
        let index = index();
        assert_eq!(index.look(9), LaneLook::default());
        assert_eq!(index.look(10), LaneLook { marker: None, bar: Some((Marker::Pending, true, false)) });
        assert_eq!(index.look(11), LaneLook { marker: None, bar: Some((Marker::Pending, false, false)) });
        // Two threads end on line 12: the one to check wins the marker; the
        // bar is the only range of several lines there.
        assert_eq!(index.look(12), LaneLook { marker: Some((ThreadId(2), Marker::ToCheck)), bar: Some((Marker::Pending, false, true)) });
        assert_eq!(index.look(13), LaneLook::default());
        // One line: a marker and no bar.
        assert_eq!(index.look(40), LaneLook { marker: Some((ThreadId(3), Marker::Resolved)), bar: None });
        // An empty range sits before its line.
        assert_eq!(index.look(50).marker, Some((ThreadId(4), Marker::Draft)));
    }

    #[test]
    fn a_long_range_is_found_from_far_below_its_start() {
        let index = LaneIndex::new([(ThreadId(1), Marker::Open, 0..500), (ThreadId(2), Marker::Pending, 300..301)]);
        assert_eq!(index.look(499).marker, Some((ThreadId(1), Marker::Open)));
        assert_eq!(index.look(450).bar, Some((Marker::Open, false, false)));
        assert_eq!(index.look(300), LaneLook { marker: Some((ThreadId(2), Marker::Pending)), bar: Some((Marker::Open, false, false)) });
    }

    #[test]
    fn a_fold_counts_the_markers_it_hides_and_shows_the_most_urgent() {
        let index = index();
        assert_eq!(index.within(&(0..10)), (0, None));
        assert_eq!(index.within(&(11..45)), (3, Some((ThreadId(2), Marker::ToCheck))));
        assert_eq!(index.within(&(30..60)), (2, Some((ThreadId(4), Marker::Draft))));
    }

    #[test]
    fn urgency_puts_the_user_first() {
        let order = [
            Marker::ToCheck,
            Marker::Finding(Severity::Blocker),
            Marker::Finding(Severity::Minor),
            Marker::Working,
            Marker::Open,
            Marker::Draft,
            Marker::Pending,
            Marker::Outdated,
            Marker::Resolved,
        ];
        assert!(order.windows(2).all(|pair| urgency(pair[0]) < urgency(pair[1])));
        assert_eq!(marker_line(&(4..7)), 6);
        assert_eq!(marker_line(&(4..4)), 4);
    }
}
