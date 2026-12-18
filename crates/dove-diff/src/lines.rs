//! Where the lines of a text are.
//!
//! A line is the text up to and including its terminator, `\n` or `\r\n`.
//! The last line may have no terminator. A lone `\r` is ordinary content, as
//! it is for git. The empty text has no lines; `"a\n"` has one; `"a\nb"` has
//! two, the second without a terminator.

use std::ops::Range;

/// How a line ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineEnding {
    /// `\n`
    Lf,
    /// `\r\n`
    CrLf,
}

impl LineEnding {
    /// The terminator's bytes.
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
        }
    }
}

/// The byte range of every line of one text.
///
/// The index does not borrow the text, so a view can keep it beside an owned
/// string. Every method that returns text takes the text again; it must be
/// the one the index was built from. Line numbers are 0-based, and asking for
/// a line past the end panics like slice indexing does.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineIndex {
    /// Where each line starts, then the length of the text.
    starts: Vec<usize>,
    /// One bit per line, set when the line ends in `\r\n`. Empty when no line
    /// does, which is the usual case and costs nothing.
    crlf: Vec<u64>,
    crlf_count: usize,
    final_newline: bool,
}

impl LineIndex {
    /// Index `text`. One pass over the bytes.
    pub fn new(text: &str) -> Self {
        let bytes = text.as_bytes();
        // Cap initial capacity so wide-line files (e.g. TSVs or minified JS)
        // don't pre-allocate tens of megabytes for a handful of lines.
        let mut starts = Vec::with_capacity((bytes.len() / 64).min(1 << 16) + 2);
        starts.push(0);
        let mut crlf: Vec<u64> = Vec::new();
        let mut crlf_count = 0usize;
        let mut at = 0;
        while let Some(found) = text[at..].find('\n') {
            let newline = at + found;
            if newline > at && bytes[newline - 1] == b'\r' {
                let line = starts.len() - 1;
                let word = line / 64;
                if word >= crlf.len() {
                    crlf.resize(word + 1, 0);
                }
                crlf[word] |= 1u64 << (line % 64);
                crlf_count += 1;
            }
            at = newline + 1;
            starts.push(at);
        }
        let final_newline = at == bytes.len();
        if !final_newline {
            starts.push(bytes.len());
        }
        if starts.capacity() > starts.len().saturating_mul(4) + 256 {
            starts.shrink_to_fit();
        }
        Self { starts, crlf, crlf_count, final_newline }
    }

    /// The number of lines.
    pub fn len(&self) -> usize {
        self.starts.len() - 1
    }

    /// Whether the text has no lines, which is only true of the empty text.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The length of the indexed text in bytes.
    pub fn text_len(&self) -> usize {
        self.starts[self.len()]
    }

    /// The bytes of `line` without its terminator.
    pub fn range(&self, line: usize) -> Range<usize> {
        let end = self.starts[line + 1];
        let terminator = match self.ending(line) {
            Some(LineEnding::CrLf) => 2,
            Some(LineEnding::Lf) => 1,
            None => 0,
        };
        self.starts[line]..end - terminator
    }

    /// The bytes of `line` with its terminator.
    pub fn full_range(&self, line: usize) -> Range<usize> {
        self.starts[line]..self.starts[line + 1]
    }

    /// The bytes of a run of lines, terminators included. `lines.end` may be
    /// the line count.
    pub fn span(&self, lines: Range<usize>) -> Range<usize> {
        self.starts[lines.start]..self.starts[lines.end.max(lines.start)]
    }

    /// How `line` ends; `None` for a last line without a terminator.
    pub fn ending(&self, line: usize) -> Option<LineEnding> {
        assert!(line < self.len(), "line {line} is past the end ({} lines)", self.len());
        if line + 1 == self.len() && !self.final_newline {
            None
        } else if self.crlf.get(line / 64).is_some_and(|word| word & (1 << (line % 64)) != 0) {
            Some(LineEnding::CrLf)
        } else {
            Some(LineEnding::Lf)
        }
    }

    /// The content of `line` in `text`, without its terminator.
    pub fn line<'a>(&self, text: &'a str, line: usize) -> &'a str {
        &text[self.range(line)]
    }

    /// The line that holds the byte at `offset`. An offset at or past the end
    /// of the text gives the last line (0 for the empty text).
    pub fn line_at(&self, offset: usize) -> usize {
        let after = self.starts[..self.len()].partition_point(|&start| start <= offset);
        after.saturating_sub(1)
    }

    /// Whether the text ends with a line terminator. The empty text counts as
    /// ending properly: there is no line to be missing one.
    pub fn has_final_newline(&self) -> bool {
        self.final_newline
    }

    /// How many lines end in `\n` alone and how many in `\r\n`.
    pub fn ending_counts(&self) -> (usize, usize) {
        let terminated = self.len() - usize::from(!self.final_newline);
        (terminated - self.crlf_count, self.crlf_count)
    }

    /// The ending most lines use: `\r\n` only when it outnumbers `\n`. `None`
    /// when no line has a terminator.
    pub fn ending_style(&self) -> Option<LineEnding> {
        match self.ending_counts() {
            (0, 0) => None,
            (lf, crlf) if crlf > lf => Some(LineEnding::CrLf),
            _ => Some(LineEnding::Lf),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn lines(text: &str) -> Vec<&str> {
        let index = LineIndex::new(text);
        (0..index.len()).map(|line| index.line(text, line)).collect()
    }

    #[test]
    fn the_empty_text_has_no_lines() {
        let index = LineIndex::new("");
        assert_eq!(index.len(), 0);
        assert!(index.is_empty());
        assert!(index.has_final_newline());
        assert_eq!(index.ending_style(), None);
        assert_eq!(index.line_at(0), 0);
    }

    #[test]
    fn a_final_newline_does_not_start_another_line() {
        assert_eq!(lines("a\nb\n"), ["a", "b"]);
        assert_eq!(lines("a\nb"), ["a", "b"]);
        assert_eq!(lines("\n"), [""]);
        assert_eq!(lines("\n\n"), ["", ""]);
        assert!(LineIndex::new("a\nb\n").has_final_newline());
        assert!(!LineIndex::new("a\nb").has_final_newline());
    }

    #[test]
    fn crlf_is_one_terminator_and_a_lone_cr_is_content() {
        let text = "a\r\nb\nc\rd\r\ne";
        let index = LineIndex::new(text);
        assert_eq!(lines(text), ["a", "b", "c\rd", "e"]);
        assert_eq!(index.ending(0), Some(LineEnding::CrLf));
        assert_eq!(index.ending(1), Some(LineEnding::Lf));
        assert_eq!(index.ending(2), Some(LineEnding::CrLf));
        assert_eq!(index.ending(3), None);
        assert_eq!(index.ending_counts(), (1, 2));
        assert_eq!(index.ending_style(), Some(LineEnding::CrLf));
        assert_eq!(&text[index.full_range(0)], "a\r\n");
        assert_eq!(&text[index.span(1..3)], "b\nc\rd\r\n");
        assert_eq!(index.span(4..4), text.len()..text.len());
        assert_eq!(index.text_len(), text.len());
    }

    #[test]
    fn many_crlf_lines_cross_a_bitset_word() {
        let text = "x\r\n".repeat(130) + "y\n";
        let index = LineIndex::new(&text);
        assert_eq!(index.len(), 131);
        assert_eq!(index.ending(129), Some(LineEnding::CrLf));
        assert_eq!(index.ending(130), Some(LineEnding::Lf));
        assert_eq!(index.line(&text, 129), "x");
    }

    #[test]
    fn offsets_find_their_line() {
        let text = "ab\n\ncd";
        let index = LineIndex::new(text);
        assert_eq!(index.line_at(0), 0);
        assert_eq!(index.line_at(2), 0);
        assert_eq!(index.line_at(3), 1);
        assert_eq!(index.line_at(4), 2);
        assert_eq!(index.line_at(99), 2);
    }

    #[test]
    fn non_ascii_lines_are_sliced_on_character_boundaries() {
        let text = "héllo\n日本語\r\n🙂";
        assert_eq!(lines(text), ["héllo", "日本語", "🙂"]);
    }
}
