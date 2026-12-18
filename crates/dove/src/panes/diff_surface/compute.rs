//! What the surface computes about a file off the UI thread: its diff, the
//! widths of its lines and its folds, once per file revision; and the syntax
//! colours of each side, from that side's own whole text.

use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use dove_diff::{Diff, DiffOptions, LineChange, Pair, Side, Summary, Whitespace};
use gpui_kit::HighlightStyle;
use gpui_kit::component::{
    Rope,
    highlighter::{HighlightTheme, SyntaxHighlighter},
};

use super::model::{FoldRegion, SideLines, fold_regions, line_widths};

/// A file's diff and what the row model needs beside it.
pub struct FileData {
    /// The [`crate::changes::ChangeFile::revision`] the texts belong to.
    pub revision: u64,
    pub old: Arc<str>,
    pub new: Arc<str>,
    pub diff: Diff,
    old_widths: Vec<u32>,
    new_widths: Vec<u32>,
    pub regions: Vec<FoldRegion>,
    /// The widest line of either side, in columns.
    pub columns: u32,
    pub summary: Summary,
}

impl FileData {
    /// Diff `old` with `new`. With `hide_whitespace`, lines that differ only
    /// in whitespace count as unchanged.
    pub fn new(revision: u64, old: Arc<str>, new: Arc<str>, hide_whitespace: bool) -> Self {
        const DIFF_DEADLINE: Duration = Duration::from_millis(500);
        const UNPAIRED_THRESHOLD: usize = 8 * 1024 * 1024;
        let options = DiffOptions {
            whitespace: if hide_whitespace { Whitespace::IgnoreAll } else { Whitespace::Exact },
            deadline: Some(Instant::now() + DIFF_DEADLINE),
            ..DiffOptions::default()
        };
        let diff = if old.len() + new.len() > UNPAIRED_THRESHOLD {
            Diff::new_unpaired(&old, &new, &options)
        } else {
            Diff::new(&old, &new, &options)
        };
        let old_widths = line_widths(&old, diff.old_lines());
        let new_widths = line_widths(&new, diff.new_lines());
        let columns = old_widths.iter().chain(&new_widths).copied().max().unwrap_or(0);
        let regions = fold_regions(&diff, &new);
        let summary = diff.summary();
        Self { revision, old, new, diff, old_widths, new_widths, regions, columns, summary }
    }

    pub fn text(&self, side: Side) -> &Arc<str> {
        match side {
            Side::Old => &self.old,
            Side::New => &self.new,
        }
    }

    /// The content of `line` of `side`.
    pub fn line(&self, side: Side, line: usize) -> &str {
        self.diff.lines(side).line(self.text(side), line)
    }

    pub fn side(&self, side: Side) -> SideLines<'_> {
        match side {
            Side::Old => SideLines { text: &self.old, lines: self.diff.old_lines(), widths: &self.old_widths },
            Side::New => SideLines { text: &self.new, lines: self.diff.new_lines(), widths: &self.new_widths },
        }
    }

    pub fn width(&self, side: Side, line: usize) -> u32 {
        match side {
            Side::Old => self.old_widths[line],
            Side::New => self.new_widths[line],
        }
    }

    /// The bytes of `line` of `side` that changed against its partner, and
    /// whether the two differ only in whitespace.
    pub fn emphasis(&self, side: Side, pair: &Pair) -> (Vec<Range<usize>>, bool) {
        let emphasis = self.diff.emphasis(&self.old, &self.new, pair);
        let ranges = match side {
            Side::Old => emphasis.old,
            Side::New => emphasis.new,
        };
        (ranges, emphasis.change == LineChange::WhitespaceOnly)
    }
}

/// The syntax colours of one whole text: styled spans in order, none
/// overlapping.
#[derive(Default)]
pub struct Highlights {
    spans: Vec<(Range<u32>, HighlightStyle)>,
}

/// Maximum file byte length for whole-file tree-sitter highlighting.
const MAX_HIGHLIGHT_BYTES: usize = 2 * 1024 * 1024;

impl Highlights {
    /// Colour `text` as `language`. The whole text is parsed, so a line is
    /// coloured by what surrounds it in its own file.
    pub fn new(text: &str, language: &str, theme: &HighlightTheme) -> Self {
        if language == "text" || text.is_empty() || text.len() > MAX_HIGHLIGHT_BYTES {
            return Self::default();
        }
        let mut highlighter = SyntaxHighlighter::new(language);
        let rope = Rope::from(text);
        highlighter.update(None, &rope, None);
        let mut spans: Vec<(Range<u32>, HighlightStyle)> = highlighter
            .styles(&(0..text.len()), theme)
            .into_iter()
            .filter(|(range, style)| !range.is_empty() && *style != HighlightStyle::default())
            .map(|(range, style)| (range.start as u32..range.end as u32, style))
            .collect();
        spans.sort_by_key(|(range, _)| range.start);
        // Looking spans up by line needs their ends in order too.
        let mut end = 0;
        spans.retain(|(range, _)| {
            let keep = range.start >= end;
            if keep {
                end = range.end;
            }
            keep
        });
        Self { spans }
    }

    /// The spans that touch `range` of the text.
    pub fn within(&self, range: &Range<usize>) -> &[(Range<u32>, HighlightStyle)] {
        let (start, end) = (range.start as u32, range.end as u32);
        let first = self.spans.partition_point(|(span, _)| span.end <= start);
        let count = self.spans[first..].partition_point(|(span, _)| span.start < end);
        &self.spans[first..first + count]
    }

    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}
