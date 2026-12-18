// dove patch (editor gutter): a gutter laid out to the host's numbers.
//! The gutter as the host lays it out: a column of right-aligned line
//! numbers of at least a given width, the decoration strip right after it,
//! then a gap to the text. The debug lane sits at a fixed place left of the
//! numbers; the fold chevrons fill the room right of the numbers
//! (`number_right`), shown while the pointer is on the gutter and always on
//! a folded line.
//!
//! Every distance is from the editor's left edge (the gutter's, padding
//! included).

use gpui::{Pixels, px};

/// Set with `EditorState::set_gutter_geometry`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GutterGeometry {
    /// The numbers' column is at least this wide.
    pub min_column: Pixels,
    /// Kept clear left of the numbers when they grow (the debug lane's room).
    pub number_left: Pixels,
    /// Between the numbers' right edge and the column's end.
    pub number_right: Pixels,
    /// Where the debug lane starts.
    pub lane_left: Pixels,
    /// Between the decoration strip and the text.
    pub text_gap: Pixels,
}

/// Where the parts of a gutter laid out by [`GutterGeometry`] are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GutterColumns {
    /// The column's end, where the decoration strip starts.
    pub column: Pixels,
    /// The numbers' right edge.
    pub numbers_end: Pixels,
    /// Where the text starts.
    pub text: Pixels,
}

impl GutterGeometry {
    /// The columns for numbers `numbers_width` wide and a decoration strip
    /// `strip` wide (zero without one).
    pub(crate) fn columns(&self, numbers_width: Pixels, strip: Pixels) -> GutterColumns {
        let column = self
            .min_column
            .max(self.number_left + numbers_width + self.number_right);
        GutterColumns {
            column,
            numbers_end: column - self.number_right,
            text: column + strip + self.text_gap,
        }
    }
}

/// The digits a column of numbers up to `widest` reserves: at least two, at
/// most nine (dove patch (large file perf): supports multi-million-line files).
pub(crate) fn number_digits(widest: usize) -> usize {
    (widest.max(1).ilog10() as usize + 1).clamp(2, 9)
}

/// No strip: the text follows the numbers' column after the gap alone.
pub(crate) const NO_STRIP: Pixels = px(0.);

#[cfg(test)]
mod tests {
    use super::*;

    fn design() -> GutterGeometry {
        GutterGeometry {
            min_column: px(44.),
            number_left: px(18.),
            number_right: px(12.),
            lane_left: px(3.),
            text_gap: px(10.),
        }
    }

    #[test]
    fn two_digit_numbers_keep_the_minimum_column() {
        let columns = design().columns(px(14.), px(3.));
        assert_eq!(columns.column, px(44.));
        assert_eq!(columns.numbers_end, px(32.));
        assert_eq!(columns.text, px(57.));
    }

    #[test]
    fn wide_numbers_push_the_column_and_the_text() {
        // Five digits at 7px: 18 + 35 + 12 = 65.
        let columns = design().columns(px(35.), px(3.));
        assert_eq!(columns.column, px(65.));
        assert_eq!(columns.numbers_end, px(53.));
        assert_eq!(columns.text, px(78.));
    }

    #[test]
    fn without_a_strip_the_text_follows_the_gap() {
        assert_eq!(design().columns(px(14.), NO_STRIP).text, px(54.));
    }

    #[test]
    fn digits_reserved() {
        assert_eq!(number_digits(0), 2);
        assert_eq!(number_digits(9), 2);
        assert_eq!(number_digits(99), 2);
        assert_eq!(number_digits(100), 3);
        assert_eq!(number_digits(123_456_789), 9);
        assert_eq!(number_digits(1_234_567_890), 9);
    }
}
