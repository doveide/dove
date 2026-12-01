//! Collects a command's output with bounded memory.
//!
//! Output stays in memory until it passes [`MEMORY_LIMIT`]. Then it spills to
//! the artifact file and everything after goes there directly; memory keeps a
//! head and a rolling tail, which is all the inline view can show anyway.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

/// Output kept whole in memory before spilling.
pub(crate) const MEMORY_LIMIT: usize = 64 * 1024;
/// The head kept after a spill.
pub(crate) const HEAD_KEEP: usize = 16 * 1024;
/// The rolling tail kept after a spill: at most this many bytes...
pub(crate) const TAIL_KEEP: usize = 64 * 1024;
/// ...and this many lines.
pub(crate) const TAIL_LINES: usize = 1500;

pub(crate) struct Sink {
    path: PathBuf,
    whole: String,
    spill: Option<Spill>,
    bytes: usize,
    lines: LineCounter,
}

struct Spill {
    file: Option<BufWriter<File>>,
    head: String,
    tail: Tail,
    error: Option<String>,
}

/// What a command printed.
pub(crate) struct Captured {
    pub body: Body,
    /// Total bytes (UTF-8) and lines, counted as `read` counts them.
    pub bytes: usize,
    pub lines: usize,
    /// The artifact, once written.
    pub artifact: Option<PathBuf>,
    /// Why the artifact could not be written.
    pub error: Option<String>,
    path: PathBuf,
}

pub(crate) enum Body {
    /// Everything (no spill).
    Whole(String),
    /// The first bytes (possibly ending mid-line) and the last ones
    /// (starting at a line start), after a spill.
    Split { head: String, tail: String },
}

impl Sink {
    /// A sink whose artifact would be `path`.
    pub(crate) fn new(path: PathBuf) -> Self {
        Sink { path, whole: String::new(), spill: None, bytes: 0, lines: LineCounter::default() }
    }

    pub(crate) fn push(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.bytes += text.len();
        self.lines.feed(text);
        match &mut self.spill {
            None => {
                self.whole.push_str(text);
                if self.whole.len() > MEMORY_LIMIT {
                    self.spill = Some(Spill::start(&self.path, std::mem::take(&mut self.whole)));
                }
            }
            Some(spill) => spill.push(text),
        }
    }

    pub(crate) fn finish(self) -> Captured {
        let lines = self.lines.total();
        let (body, artifact, error) = match self.spill {
            None => (Body::Whole(self.whole), None, None),
            Some(mut spill) => {
                if let Some(mut file) = spill.file.take()
                    && let Err(error) = file.flush()
                {
                    spill.error.get_or_insert(error.to_string());
                }
                let artifact = spill.error.is_none().then(|| self.path.clone());
                (Body::Split { head: spill.head, tail: spill.tail.text }, artifact, spill.error)
            }
        };
        Captured { body, bytes: self.bytes, lines, artifact, error, path: self.path }
    }
}

impl Captured {
    /// Writes the whole output to the artifact if it isn't there yet (the
    /// inline view had to shorten output that never spilled).
    pub(crate) fn save(&mut self) {
        if self.artifact.is_some() || self.error.is_some() {
            return;
        }
        let Body::Whole(text) = &self.body else { return };
        let written = self
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&self.path, text));
        match written {
            Ok(()) => self.artifact = Some(self.path.clone()),
            Err(error) => self.error = Some(error.to_string()),
        }
    }
}

impl Spill {
    fn start(path: &Path, whole: String) -> Self {
        let opened = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| File::create(path))
            .map(BufWriter::new);
        let mut spill = match opened {
            Ok(file) => Spill { file: Some(file), head: String::new(), tail: Tail::default(), error: None },
            Err(error) => Spill { file: None, head: String::new(), tail: Tail::default(), error: Some(error.to_string()) },
        };
        let mut cut = HEAD_KEEP.min(whole.len());
        while !whole.is_char_boundary(cut) {
            cut -= 1;
        }
        spill.head = whole[..cut].to_owned();
        spill.push(&whole);
        spill
    }

    fn push(&mut self, text: &str) {
        if let Some(file) = &mut self.file
            && let Err(error) = file.write_all(text.as_bytes())
        {
            self.error = Some(error.to_string());
            self.file = None;
        }
        self.tail.push(text);
    }
}

/// The last [`TAIL_KEEP`] bytes and [`TAIL_LINES`] lines, starting at a line
/// start when one is in reach.
#[derive(Default)]
struct Tail {
    text: String,
    newlines: usize,
}

impl Tail {
    fn push(&mut self, text: &str) {
        self.text.push_str(text);
        self.newlines += bytecount(text.as_bytes(), b'\n');
        if self.text.len() > 2 * TAIL_KEEP || self.newlines > 2 * TAIL_LINES {
            self.trim();
        }
    }

    fn trim(&mut self) {
        let bytes = self.text.as_bytes();
        let mut start = bytes.len().saturating_sub(TAIL_KEEP);
        if self.newlines > TAIL_LINES {
            // Just after the newline that ends line (newlines - TAIL_LINES).
            let mut seen = 0;
            for (at, &byte) in bytes.iter().enumerate().rev() {
                if byte == b'\n' {
                    seen += 1;
                    if seen == TAIL_LINES + 1 {
                        start = start.max(at + 1);
                        break;
                    }
                }
            }
        }
        if start > 0 && bytes[start - 1] != b'\n' {
            match bytes[start..].iter().position(|&byte| byte == b'\n') {
                Some(at) if start + at + 1 < bytes.len() => start += at + 1,
                _ => {
                    while !self.text.is_char_boundary(start) {
                        start += 1;
                    }
                }
            }
        }
        self.newlines -= bytecount(&bytes[..start], b'\n');
        self.text.drain(..start);
    }
}

fn bytecount(bytes: &[u8], needle: u8) -> usize {
    bytes.iter().filter(|&&byte| byte == needle).count()
}

/// Counts lines the way `read` numbers them: `\n`, `\r\n` and a lone `\r`
/// each end a line, and a trailing remainder after the last ending is a line
/// only when it is not empty.
#[derive(Default)]
pub(crate) struct LineCounter {
    endings: usize,
    pending_cr: bool,
    /// The last character seen ended a line (or nothing was seen).
    at_line_start: bool,
    seen: bool,
}

impl LineCounter {
    pub(crate) fn feed(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            self.seen = true;
            if self.pending_cr {
                self.pending_cr = false;
                self.endings += 1;
                if byte == b'\n' {
                    self.at_line_start = true;
                    continue;
                }
            }
            match byte {
                b'\r' => self.pending_cr = true,
                b'\n' => {
                    self.endings += 1;
                    self.at_line_start = true;
                }
                _ => self.at_line_start = false,
            }
        }
    }

    pub(crate) fn total(&self) -> usize {
        if !self.seen {
            return 0;
        }
        if self.pending_cr {
            return self.endings + 1;
        }
        self.endings + usize::from(!self.at_line_start)
    }
}

/// [`LineCounter`] over one piece of text.
pub(crate) fn count_lines(text: &str) -> usize {
    let mut counter = LineCounter::default();
    counter.feed(text);
    counter.total()
}
