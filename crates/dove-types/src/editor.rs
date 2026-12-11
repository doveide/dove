//! Editor, pane, and layout identifiers independent of any UI toolkit.

use serde::{Deserialize, Serialize};

/// Stable identifier for a workspace pane.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct PaneId(pub u64);

/// Stable identifier for an open text buffer.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct BufferId(pub u64);

/// Stable identifier for a tab inside a pane.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct TabId(pub u64);

/// Visual cursor shape for editors and modal modes (e.g. Vim normal/insert/replace).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum CursorShape {
    #[default]
    Bar,
    Block,
    Underline,
    HollowBlock,
}

/// Zero-based `(row, col)` character/column coordinate in a text buffer.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct TextPoint {
    pub row: usize,
    pub col: usize,
}

impl TextPoint {
    pub const ZERO: Self = Self { row: 0, col: 0 };

    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// A half-open `[start, end)` range of [`TextPoint`]s.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct TextRange {
    pub start: TextPoint,
    pub end: TextPoint,
}

impl TextRange {
    pub const fn new(start: TextPoint, end: TextPoint) -> Self {
        Self { start, end }
    }

    pub fn normalized(self) -> Self {
        if self.start <= self.end { self } else { Self { start: self.end, end: self.start } }
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    pub fn contains(self, point: TextPoint) -> bool {
        let r = self.normalized();
        point >= r.start && point < r.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_range_ordering_and_contains() {
        let r = TextRange::new(TextPoint::new(3, 5), TextPoint::new(1, 2)).normalized();
        assert_eq!(r.start, TextPoint::new(1, 2));
        assert_eq!(r.end, TextPoint::new(3, 5));
        assert!(r.contains(TextPoint::new(2, 0)));
        assert!(!r.contains(TextPoint::new(3, 5)));
    }
}
