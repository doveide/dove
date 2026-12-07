//! dove patch (line gaps): room between two lines of a code editor for an
//! element the application draws there (a review bar over an agent's
//! change, the lines it removed), pushing the lines below it down.
//!
//! A [`LineGap`] sits above a buffer line. Each frame the editor turns the
//! gaps into [`GapRows`] (by display row), lays out its rows with the gaps
//! between them, and prepaints each visible gap's element across the
//! editor's whole width, gutter included, above the text. Line layouts carry
//! their own gap (`LineLayout::gap`), so hit testing, carets and selections
//! measure past it without knowing about it.

use std::rc::Rc;

use gpui::{AnyElement, App, Pixels, Window, px};

type RenderGap = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// Room `height` tall above buffer `line` (0-based), filled by `render`'s
/// element. The element gets the editor's full width; it should occlude so
/// clicks on it stay off the text.
#[derive(Clone)]
pub struct LineGap {
    pub line: usize,
    pub height: Pixels,
    render: RenderGap,
}

impl LineGap {
    pub fn new(line: usize, height: Pixels, render: impl Fn(&mut Window, &mut App) -> AnyElement + 'static) -> Self {
        Self { line, height, render: Rc::new(render) }
    }

    pub(crate) fn render(&self, window: &mut Window, cx: &mut App) -> AnyElement {
        (self.render)(window, cx)
    }
}

impl std::fmt::Debug for LineGap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LineGap").field("line", &self.line).field("height", &self.height).finish()
    }
}

/// One gap placed: above display row `row`, the first row of buffer line
/// `line`, `height` tall; `gap` indexes the editor's gap list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GapRow {
    pub row: usize,
    pub line: usize,
    pub height: Pixels,
    pub gap: usize,
}

/// The gaps of one frame by display row, in order, to turn rows into y and
/// back. A display row `r`'s text starts at `line_height * r + upto(r)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GapRows {
    rows: Vec<GapRow>,
}

impl GapRows {
    /// From gaps already placed on display rows; gaps of hidden lines are
    /// left out by the caller. Two gaps on one row add up.
    pub(crate) fn new(mut rows: Vec<GapRow>) -> Self {
        rows.sort_by_key(|row| (row.row, row.gap));
        Self { rows }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub(crate) fn rows(&self) -> &[GapRow] {
        &self.rows
    }

    /// Room above display row `row` from the gaps of earlier rows.
    pub(crate) fn before(&self, row: usize) -> Pixels {
        self.rows.iter().take_while(|gap| gap.row < row).map(|gap| gap.height).sum()
    }

    /// Room above display row `row`'s text: earlier gaps and its own.
    pub(crate) fn upto(&self, row: usize) -> Pixels {
        self.rows.iter().take_while(|gap| gap.row <= row).map(|gap| gap.height).sum()
    }

    /// The room above buffer line `line`.
    pub(crate) fn of_line(&self, line: usize) -> Pixels {
        self.rows.iter().filter(|gap| gap.line == line).map(|gap| gap.height).sum()
    }

    pub(crate) fn total(&self) -> Pixels {
        self.rows.iter().map(|gap| gap.height).sum()
    }

    /// The display row at content y `y`: a y in a gap is the row below it.
    pub(crate) fn row_at(&self, y: Pixels, line_height: Pixels) -> usize {
        let mut y = y.max(px(0.));
        for gap in &self.rows {
            let top = line_height * gap.row as f32;
            if y < top {
                break;
            }
            if y < top + gap.height {
                return gap.row;
            }
            y -= gap.height;
        }
        (y / line_height).floor().max(0.) as usize
    }
}

#[cfg(test)]
mod tests {
    use gpui::px;

    use super::{GapRow, GapRows};

    fn rows() -> GapRows {
        // A 26px bar and a 20px removed line above row 10, 8px above row 3.
        GapRows::new(vec![
            GapRow { row: 10, line: 10, height: px(26.), gap: 1 },
            GapRow { row: 3, line: 3, height: px(8.), gap: 0 },
            GapRow { row: 10, line: 10, height: px(20.), gap: 2 },
        ])
    }

    #[test]
    fn rows_move_down_by_the_gaps_above_them() {
        let rows = rows();
        assert_eq!(rows.before(3), px(0.));
        assert_eq!(rows.upto(3), px(8.));
        assert_eq!(rows.before(10), px(8.));
        assert_eq!(rows.upto(10), px(54.));
        assert_eq!(rows.upto(40), px(54.));
        assert_eq!(rows.of_line(10), px(46.));
        assert_eq!(rows.total(), px(54.));
    }

    #[test]
    fn a_y_finds_its_row_past_the_gaps() {
        let rows = rows();
        let lh = px(20.);
        assert_eq!(rows.row_at(px(59.), lh), 2);
        // Row 3's gap starts at 60 and is row 3's; its text at 68..88.
        assert_eq!(rows.row_at(px(61.), lh), 3);
        assert_eq!(rows.row_at(px(87.), lh), 3);
        assert_eq!(rows.row_at(px(88.), lh), 4);
        // Row 10's gaps span 208..254; its text 254..274.
        assert_eq!(rows.row_at(px(207.), lh), 9);
        assert_eq!(rows.row_at(px(230.), lh), 10);
        assert_eq!(rows.row_at(px(260.), lh), 10);
        assert_eq!(rows.row_at(px(275.), lh), 11);
        assert_eq!(GapRows::default().row_at(px(41.), lh), 2);
    }
}
