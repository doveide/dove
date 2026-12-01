//! Where a line, or a run of lines, of one text is in the other.

use std::ops::Range;

use crate::diff::{Diff, SegmentKind, Side};

/// Where one line of one text is in the other text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineMapping {
    /// The line is unchanged, and is this line of the other text.
    Kept(usize),
    /// The line is part of a change.
    Changed {
        /// The lines of the other text that took its place. When the line
        /// is the whole of its side of a block, that is the whole other
        /// side. Otherwise it is the line's partner alone if it has one,
        /// and if it has none, the unpaired lines opposite it between the
        /// nearest pairs. Empty when the line was simply deleted (or,
        /// mapping new to old, simply inserted); `start` is then where it
        /// would be.
        replaced_by: Range<usize>,
        /// The line it is paired with, if any.
        paired: Option<usize>,
        /// The nearest unchanged line, as a line of the other text: the
        /// closer of the unchanged lines before and after the change, the
        /// one after when they are equally far. `None` only when no line is
        /// unchanged on that side of the file at all.
        nearest: Option<usize>,
    },
}

/// Where a run of lines of one text is in the other text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeMapping {
    /// Every line is unchanged and nothing was put between them: the run is
    /// this run of the other text, line for line.
    Kept(Range<usize>),
    /// At least one line changed, or lines were put between them.
    Changed {
        /// The lines of the other text that took the run's place: from where
        /// its first line went to where its last line went, with whatever
        /// lies between. Empty when the whole run was deleted; `start` is
        /// then where it would be.
        replaced_by: Range<usize>,
        /// The nearest unchanged line, as a line of the other text: the
        /// first unchanged line of the run if it has one, else the nearest
        /// one outside it as for [`LineMapping::Changed`].
        nearest: Option<usize>,
    },
}

impl Diff {
    /// Where `line` of side `from` is in the other text. Panics when the
    /// line is past the end.
    pub fn map_line(&self, from: Side, line: usize) -> LineMapping {
        let index = self.segment_of_line(from, line);
        let segment = &self.segments[index];
        let to = from.other();
        if segment.is_context() {
            return LineMapping::Kept(segment.start(to) + (line - segment.start(from)));
        }
        let paired = match segment.kind {
            SegmentKind::Block(block) => self.blocks[block].pair_of(from, line).map(|pair| line_of(pair, to)),
            _ => None,
        };
        LineMapping::Changed {
            replaced_by: self.image(from, &(line..line + 1)),
            paired,
            nearest: self.nearest(index, from, line..line + 1),
        }
    }

    /// Where the lines `range` of side `from` are in the other text. Panics
    /// when the range runs past the end. An empty range maps to the empty
    /// range at the same place.
    pub fn map_range(&self, from: Side, range: Range<usize>) -> RangeMapping {
        let to = from.other();
        let length = self.lines(from).len();
        assert!(range.start <= range.end && range.end <= length, "lines {range:?} are past the end ({length} lines)");
        if range.is_empty() {
            let at = match self.segments.get(self.segments.partition_point(|segment| segment.end(from) <= range.start)) {
                None => self.lines(to).len(),
                Some(segment) if segment.is_context() => segment.start(to) + (range.start - segment.start(from)),
                Some(_) => self.image_start(self.segment_of_line(from, range.start), from, range.start),
            };
            return RangeMapping::Kept(at..at);
        }
        let first = self.segment_of_line(from, range.start);
        let last = self.segment_of_line(from, range.end - 1);
        let image = self.image(from, &range);
        if self.segments[first..=last].iter().all(|segment| segment.is_context()) {
            return RangeMapping::Kept(image);
        }
        let kept = self.segments[first..=last].iter().find(|segment| segment.is_context());
        let nearest = match kept {
            Some(segment) => Some(segment.start(to) + (range.start.max(segment.start(from)) - segment.start(from))),
            None => self.nearest(first, from, range.clone()),
        };
        RangeMapping::Changed { replaced_by: image, nearest }
    }

    /// The lines of the other text that took the place of `lines`, which is
    /// not empty: from where its first line went to where its last line
    /// went. A block whose whole side lies inside `lines` is replaced by
    /// its whole other side; a block that is only partly inside goes by
    /// its pairs.
    fn image(&self, from: Side, lines: &Range<usize>) -> Range<usize> {
        let to = from.other();
        let first = self.segment_of_line(from, lines.start);
        let last = self.segment_of_line(from, lines.end - 1);
        let covered = |index: usize| lines.start <= self.segments[index].start(from) && self.segments[index].end(from) <= lines.end;
        let segment = &self.segments[first];
        let start = if segment.is_context() {
            segment.start(to) + (lines.start - segment.start(from))
        } else if covered(first) {
            segment.start(to)
        } else {
            self.image_start(first, from, lines.start)
        };
        let segment = &self.segments[last];
        let end = if segment.is_context() {
            segment.start(to) + (lines.end - segment.start(from))
        } else if covered(last) {
            segment.end(to)
        } else {
            self.image_end(last, from, lines.end - 1)
        };
        start..end.max(start)
    }

    /// For a line inside a change: where, in the other text, what replaced
    /// it starts. Its partner if it has one, else just past the partner of
    /// the nearest paired line above it.
    fn image_start(&self, index: usize, from: Side, line: usize) -> usize {
        let segment = &self.segments[index];
        let to = from.other();
        let SegmentKind::Block(block) = segment.kind else {
            return segment.start(to);
        };
        let pairs = &self.blocks[block].pairs;
        let above = pairs.partition_point(|&pair| line_of(pair, from) < line);
        match pairs.get(above) {
            Some(&pair) if line_of(pair, from) == line => line_of(pair, to),
            _ if above > 0 => line_of(pairs[above - 1], to) + 1,
            _ => segment.start(to),
        }
    }

    /// For a line inside a change: where, in the other text, what replaced
    /// it ends. Just past its partner if it has one, else at the partner of
    /// the nearest paired line below it.
    fn image_end(&self, index: usize, from: Side, line: usize) -> usize {
        let segment = &self.segments[index];
        let to = from.other();
        let SegmentKind::Block(block) = segment.kind else {
            return segment.end(to);
        };
        let pairs = &self.blocks[block].pairs;
        let through = pairs.partition_point(|&pair| line_of(pair, from) <= line);
        match through.checked_sub(1).map(|at| pairs[at]) {
            Some(pair) if line_of(pair, from) == line => line_of(pair, to) + 1,
            _ => pairs.get(through).map_or(segment.end(to), |&pair| line_of(pair, to)),
        }
    }

    /// The unchanged line nearest to `lines`, which lie inside the change
    /// segment `index`, as a line of the other text.
    fn nearest(&self, index: usize, from: Side, lines: Range<usize>) -> Option<usize> {
        let segment = &self.segments[index];
        let to = from.other();
        // Changes are never adjacent, so the segments either side are
        // unchanged lines.
        let above = (index > 0).then(|| (lines.start - segment.start(from) + 1, segment.start(to) - 1));
        let below = (index + 1 < self.segments.len()).then(|| (segment.end(from) - lines.end + 1, segment.end(to)));
        match (above, below) {
            (Some((up, line)), Some((down, _))) if up < down => Some(line),
            (_, Some((_, line))) => Some(line),
            (Some((_, line)), None) => Some(line),
            (None, None) => None,
        }
    }
}

fn line_of(pair: crate::Pair, side: Side) -> usize {
    match side {
        Side::Old => pair.old,
        Side::New => pair.new,
    }
}
