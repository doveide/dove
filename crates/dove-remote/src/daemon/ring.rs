//! A session's scrollback: the last few MiB of PTY output, replayed on
//! attach.

use std::collections::VecDeque;

/// How much output each session keeps.
pub(crate) const SCROLLBACK_CAP: usize = 4 << 20;

/// How far past the hard cut to look for a newline. Cutting there instead
/// means a replay rarely starts inside an escape sequence or a UTF-8
/// character; output without newlines is cut at the hard limit.
const NEWLINE_SEARCH: usize = 64 << 10;

pub(crate) struct Scrollback {
    buf: VecDeque<u8>,
    cap: usize,
}

impl Scrollback {
    pub(crate) fn new(cap: usize) -> Self {
        Self { buf: VecDeque::new(), cap }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend(bytes);
        if self.buf.len() <= self.cap {
            return;
        }
        let excess = self.buf.len() - self.cap;
        let search_end = (excess + NEWLINE_SEARCH).min(self.buf.len());
        let cut = self
            .buf
            .range(excess..search_end)
            .position(|&b| b == b'\n')
            .map_or(excess, |i| excess + i + 1);
        self.buf.drain(..cut);
    }

    pub(crate) fn len(&self) -> usize {
        self.buf.len()
    }

    pub(crate) fn snapshot(&self) -> Vec<u8> {
        let (a, b) = self.buf.as_slices();
        let mut out = Vec::with_capacity(a.len() + b.len());
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_everything_under_the_cap() {
        let mut ring = Scrollback::new(16);
        ring.push(b"hello ");
        ring.push(b"world");
        assert_eq!(ring.snapshot(), b"hello world");
        assert_eq!(ring.len(), 11);
    }

    #[test]
    fn trims_at_the_newline_after_the_cut() {
        let mut ring = Scrollback::new(10);
        ring.push(b"ab\ncdef\ngh");
        // 10 bytes: at the cap, nothing cut.
        assert_eq!(ring.snapshot(), b"ab\ncdef\ngh");
        ring.push(b"ij");
        // 2 over: the hard cut would leave "\ncdef…"; the newline-aligned
        // cut drops through the first newline instead.
        assert_eq!(ring.snapshot(), b"cdef\nghij");
        ring.push(b"klmnop");
        // 15 bytes, 5 over, no newline past the cut: a hard cut.
        assert_eq!(ring.snapshot(), b"ghijklmnop");
        assert!(ring.len() <= 10);
    }

    #[test]
    fn trims_hard_without_newlines() {
        let mut ring = Scrollback::new(8);
        ring.push(b"0123456789abcdef");
        assert_eq!(ring.snapshot(), b"89abcdef");
        ring.push(b"XY");
        assert_eq!(ring.snapshot(), b"abcdefXY");
    }

    #[test]
    fn real_cap_stays_bounded() {
        let mut ring = Scrollback::new(SCROLLBACK_CAP);
        let line = b"some terminal output \x1b[1mbold\x1b[0m\r\n";
        for _ in 0..(SCROLLBACK_CAP / line.len() * 3) {
            ring.push(line);
        }
        assert!(ring.len() <= SCROLLBACK_CAP);
        assert!(ring.len() > SCROLLBACK_CAP - NEWLINE_SEARCH);
        // The replay starts on a line boundary.
        assert!(ring.snapshot().starts_with(b"some terminal output"));
    }
}
