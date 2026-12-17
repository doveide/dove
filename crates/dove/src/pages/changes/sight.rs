//! Viewport windowing for long fixed-height lists in the Changes view: only
//! rows near the visible scroll range are built, and skipped ranges become a
//! single blank spacer of the exact same height so the scroll bar and scroll
//! position behave identically to rendering every row.

use std::ops::Range;

use gpui_kit::*;

/// The part of a scrollable column currently in sight (with an overscan margin):
/// only what intersects `[top, bottom)` is materialized; skipped heights merge
/// into a single spacer element before the next pushed item or at the end.
pub(super) struct Sight {
    top: f32,
    bottom: f32,
    /// How far down the list has come.
    y: f32,
    /// Blank space not placed yet.
    gap: f32,
    pub rows: Vec<AnyElement>,
}

impl Sight {
    pub(super) fn new(scroll_y: f32, viewport_height: f32, overscan: f32) -> Self {
        Self::for_offset_range(scroll_y, 0., 0., viewport_height, overscan)
    }

    /// Window for a section whose start offset lies in `[min_offset, max_offset]`:
    /// uses `max_offset` for the upper bound and `min_offset` for the lower bound
    /// so variable-height content above the section can never blank visible rows
    /// at either edge of the viewport.
    pub(super) fn for_offset_range(scroll_y: f32, min_offset: f32, max_offset: f32, viewport_height: f32, overscan: f32) -> Self {
        Self {
            top: scroll_y - max_offset - overscan,
            bottom: scroll_y - min_offset + viewport_height + overscan,
            y: 0.,
            gap: 0.,
            rows: Vec::new(),
        }
    }

    /// Whether something `height` tall, next in the list, is in sight; if
    /// not, it is passed as blank space.
    pub(super) fn sees(&mut self, height: f32) -> bool {
        let seen = self.y + height > self.top && self.y < self.bottom;
        if !seen {
            self.skip(height);
        }
        seen
    }

    pub(super) fn skip(&mut self, height: f32) {
        if height > 0. {
            self.gap += height;
            self.y += height;
        }
    }

    pub(super) fn push(&mut self, height: f32, row: AnyElement) {
        self.close_gap();
        self.rows.push(row);
        self.y += height;
    }

    pub(super) fn close_gap(&mut self) {
        if self.gap > 0. {
            self.rows.push(div().flex_none().h(px(self.gap)).into_any_element());
            self.gap = 0.;
        }
    }

    /// Of the next `count` fixed-height rows (each `stride` tall), the range in
    /// sight; rows above it are passed as blank space. The caller pushes each
    /// row in the returned range and then skips `(count - end) as f32 * stride`.
    pub(super) fn rows_in_sight(&mut self, count: usize, stride: f32) -> Range<usize> {
        let range = visible_range(self.top, self.bottom, self.y, count, stride);
        self.skip(range.start as f32 * stride);
        range
    }

    /// Finish the list (flushing any trailing spacer) and return its elements.
    pub(super) fn into_rows(mut self) -> Vec<AnyElement> {
        self.close_gap();
        self.rows
    }
}

/// Pure range calculation for [`Sight::rows_in_sight`].
pub(super) fn visible_range(top: f32, bottom: f32, y: f32, count: usize, stride: f32) -> Range<usize> {
    if count == 0 || stride <= 0. {
        return 0..0;
    }
    let first = (((top - y) / stride).floor().max(0.) as usize).min(count);
    let end = (((bottom - y) / stride).ceil().max(0.) as usize).clamp(first, count);
    first..end
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn large_list_only_materializes_the_visible_window() {
        // 3,000 changed files at 27px each = 81,000px total height; viewport 800px, overscan 400px.
        let count = 3_000;
        let stride = 27.;
        let scroll_y = 40_500.; // halfway down
        let range = visible_range(scroll_y - 400., scroll_y + 800. + 400., 0., count, stride);
        // Window is 1600px wide -> ~60 rows instead of 3,000.
        assert!(range.len() <= 62, "expected ~60 rows, got {}", range.len());
        assert!(range.start * 27 <= (scroll_y - 400.) as usize);
        assert!(range.end * 27 >= (scroll_y + 1200.) as usize);
    }

    #[test]
    fn visible_range_handles_top_bottom_and_past_end() {
        assert_eq!(visible_range(-400., 1200., 0., 0, 27.), 0..0);
        assert_eq!(visible_range(-400., 1200., 0., 10, 27.), 0..10);
        // Section completely below viewport returns an empty range at 0..0.
        assert_eq!(visible_range(0., 800., 2000., 500, 27.), 0..0);
        // Section completely above viewport returns an empty range at count..count.
        assert_eq!(visible_range(50_000., 51_000., 0., 500, 27.), 500..500);
    }

    #[test]
    fn sight_preserves_exact_total_height_across_skips() {
        let mut sight = Sight::new(2700., 600., 270.);
        let count = 1000;
        let stride = 27.;
        let seen = sight.rows_in_sight(count, stride);
        let rendered = seen.len();
        for _ in seen.clone() {
            sight.push(stride, div().h(px(stride)).into_any_element());
        }
        sight.skip((count - seen.end) as f32 * stride);
        sight.close_gap();
        assert!((sight.y - count as f32 * stride).abs() < 1e-2);
        // Leading spacer + rendered rows + trailing spacer.
        assert_eq!(sight.rows.len(), rendered + 2);
    }

    #[test]
    fn offset_range_covers_both_min_and_max_header_heights() {
        // True header height lies somewhere in [1200, 1600]; scrolled to 1500 with 600px viewport.
        let mut sight = Sight::for_offset_range(1500., 1200., 1600., 600., 400.);
        let seen = sight.rows_in_sight(200, 30.);
        // At max_offset = 1600, top of branches is visible -> row 0 MUST be materialized.
        assert_eq!(seen.start, 0);
        // At min_offset = 1200, scroll inside branches is 300..900 -> rows up to 900 + 400 = 1300px (>= 44) MUST be materialized.
        assert!(seen.end * 30 >= 1300, "got end={}", seen.end);
    }
}
