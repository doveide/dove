//! A tool call's arguments as they stream (partial JSON), decoded once into
//! what guards read: the text the call introduces and the file it names.
//! `write`: its `content`, each of a `files` list a section of its own;
//! `edit`: what `tools::edit::introduced_text`
//! reports for the whole call — `new` of replacements, `text` of line and
//! block changes, the `+` lines of a `diff` (each file under `+++ b/PATH`
//! on its own), and for calls in the earlier format `new_string` and the
//! `+` lines of a patch `input` (each `[PATH#TAG]` section on its own);
//! each change of a `files` list is a section of its own; `bash`: the
//! command; any other tool: every string value. Linear in the arguments:
//! each byte is looked at once.

use std::path::PathBuf;

/// What the arguments amount to so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArgEvent {
    /// Introduced text.
    Text(String),
    /// The file of what follows (and of what came before, for a tool whose
    /// path comes after its content).
    Path(PathBuf),
    /// A new section about another file: what came before is complete.
    Section(PathBuf),
}

/// Which strings of which keys a tool's arguments contribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Write,
    Edit,
    Bash,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// At the start of a line of the patch input.
    Start,
    /// A `+` line: its text streams.
    Plus,
    /// A `+` line right after a `--- ` line: `+++ ` would make it a diff
    /// file header; its first characters wait until that is known.
    MaybeDiffHeader,
    /// A `[PATH#TAG]` header, collected.
    Header,
    /// A unified diff's `+++ b/PATH`, collected.
    DiffHeader,
    /// Anything else (ops, `-` lines): skipped.
    Skip,
}

enum Frame {
    Object { key: Option<String>, expecting_key: bool },
    Array,
}

/// The decoder of one call's arguments.
pub(crate) struct ArgStream {
    shape: Shape,
    stack: Vec<Frame>,
    in_string: bool,
    is_key: bool,
    escape: bool,
    /// `\uXXXX` digits so far, and a pending high surrogate.
    unicode: Option<String>,
    high: Option<u16>,
    /// The key being read, or the value's key.
    key: String,
    value_key: Option<String>,
    /// A path value being read.
    path: String,
    /// The patch line state, and a header's text (or a `+` line's first
    /// characters, while it may be a diff header).
    line: Line,
    header: String,
    /// The line being skipped starts with `--- ` (so far), and the
    /// previous line did.
    old_header: bool,
    after_old_header: bool,
    /// Characters of the skipped line so far (up to four).
    skipped: usize,
}

impl ArgStream {
    pub fn new(tool: &str) -> Self {
        let shape = match tool {
            "write" => Shape::Write,
            "edit" => Shape::Edit,
            "bash" => Shape::Bash,
            _ => Shape::Other,
        };
        Self {
            shape,
            stack: Vec::new(),
            in_string: false,
            is_key: false,
            escape: false,
            unicode: None,
            high: None,
            key: String::new(),
            value_key: None,
            path: String::new(),
            line: Line::Start,
            header: String::new(),
            old_header: false,
            after_old_header: false,
            skipped: 0,
        }
    }

    /// Decode `delta`; the events it completes go to `out`.
    pub fn push(&mut self, delta: &str, out: &mut Vec<ArgEvent>) {
        let mut text = String::new();
        for ch in delta.chars() {
            self.step(ch, &mut text, out);
        }
        flush(&mut text, out);
    }

    fn step(&mut self, ch: char, text: &mut String, out: &mut Vec<ArgEvent>) {
        if !self.in_string {
            match ch {
                '{' => self.stack.push(Frame::Object { key: None, expecting_key: true }),
                '[' => self.stack.push(Frame::Array),
                '}' | ']' => {
                    self.stack.pop();
                },
                ',' => {
                    if let Some(Frame::Object { expecting_key, .. }) = self.stack.last_mut() {
                        *expecting_key = true;
                    }
                },
                ':' => {
                    if let Some(Frame::Object { expecting_key, .. }) = self.stack.last_mut() {
                        *expecting_key = false;
                    }
                },
                '"' => {
                    self.in_string = true;
                    self.is_key = matches!(self.stack.last(), Some(Frame::Object { expecting_key: true, .. }));
                    if self.is_key {
                        self.key.clear();
                    } else {
                        self.value_key = self.current_key();
                        self.path.clear();
                        self.line = Line::Start;
                        self.after_old_header = false;
                    }
                },
                _ => {},
            }
            return;
        }
        let decoded = if let Some(digits) = &mut self.unicode {
            digits.push(ch);
            if digits.len() < 4 {
                return;
            }
            let unit = u16::from_str_radix(digits, 16).unwrap_or(0xFFFD);
            self.unicode = None;
            match (self.high.take(), unit) {
                (None, 0xD800..=0xDBFF) => {
                    self.high = Some(unit);
                    return;
                },
                (Some(high), 0xDC00..=0xDFFF) => {
                    char::from_u32(0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00)).unwrap_or('\u{FFFD}')
                },
                (_, unit) => char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}'),
            }
        } else if self.escape {
            self.escape = false;
            match ch {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'u' => {
                    self.unicode = Some(String::new());
                    return;
                },
                other => other,
            }
        } else if ch == '\\' {
            self.escape = true;
            return;
        } else if ch == '"' {
            self.in_string = false;
            if self.is_key {
                if let Some(Frame::Object { key, .. }) = self.stack.last_mut() {
                    *key = Some(std::mem::take(&mut self.key));
                }
            } else {
                self.end_value(text, out);
            }
            return;
        } else {
            ch
        };
        if self.is_key {
            self.key.push(decoded);
        } else {
            self.value_char(decoded, text, out);
        }
    }

    /// The key a value at this depth belongs to (an array's: its object's).
    fn current_key(&self) -> Option<String> {
        self.stack.iter().rev().find_map(|frame| match frame {
            Frame::Object { key, .. } => key.clone(),
            Frame::Array => None,
        })
    }

    fn value_char(&mut self, ch: char, text: &mut String, out: &mut Vec<ArgEvent>) {
        let key = self.value_key.as_deref().unwrap_or("");
        match (self.shape, key) {
            (Shape::Write | Shape::Edit, "path") => self.path.push(ch),
            (Shape::Write, "content") | (Shape::Edit, "new" | "text" | "new_string") | (Shape::Bash, "command") => text.push(ch),
            (Shape::Edit, "diff" | "input") => self.patch_char(ch, text, out),
            (Shape::Other, _) => text.push(ch),
            _ => {},
        }
    }

    fn patch_char(&mut self, ch: char, text: &mut String, out: &mut Vec<ArgEvent>) {
        match self.line {
            Line::Start => {
                let after_old_header = std::mem::take(&mut self.after_old_header);
                self.line = match ch {
                    '+' if after_old_header => {
                        self.header.clear();
                        Line::MaybeDiffHeader
                    },
                    '+' => Line::Plus,
                    '[' => {
                        self.header.clear();
                        Line::Header
                    },
                    '\n' => Line::Start,
                    _ => {
                        self.old_header = ch == '-';
                        self.skipped = 1;
                        Line::Skip
                    },
                };
            },
            Line::Plus => {
                text.push(ch);
                if ch == '\n' {
                    self.line = Line::Start;
                }
            },
            Line::MaybeDiffHeader => {
                self.header.push(ch);
                if self.header == "++ " {
                    self.header.clear();
                    self.line = Line::DiffHeader;
                } else if !"++ ".starts_with(self.header.as_str()) {
                    text.push_str(&self.header);
                    self.line = if ch == '\n' { Line::Start } else { Line::Plus };
                }
            },
            Line::Header | Line::DiffHeader => {
                if ch == '\n' {
                    self.end_header(text, out);
                    self.line = Line::Start;
                } else {
                    self.header.push(ch);
                }
            },
            Line::Skip => {
                if ch == '\n' {
                    self.after_old_header = self.old_header && self.skipped >= 4;
                    self.line = Line::Start;
                } else if self.skipped < 4 {
                    self.old_header &= ch == if self.skipped < 3 { '-' } else { ' ' };
                    self.skipped += 1;
                }
            },
        }
    }

    /// A complete header line: a new section.
    fn end_header(&mut self, text: &mut String, out: &mut Vec<ArgEvent>) {
        let path = match self.line {
            Line::Header => header_path(&self.header),
            Line::DiffHeader => diff_header_path(&self.header),
            _ => None,
        };
        if let Some(path) = path {
            flush(text, out);
            out.push(ArgEvent::Section(path));
        }
    }

    fn end_value(&mut self, text: &mut String, out: &mut Vec<ArgEvent>) {
        let key = self.value_key.take().unwrap_or_default();
        match (self.shape, key.as_str()) {
            // An item of `files` starts another file's section.
            (Shape::Write | Shape::Edit, "path") if !self.path.trim().is_empty() && self.stack.len() > 1 => {
                flush(text, out);
                out.push(ArgEvent::Section(PathBuf::from(self.path.trim())));
            },
            (Shape::Write | Shape::Edit, "path") if !self.path.trim().is_empty() => {
                flush(text, out);
                out.push(ArgEvent::Path(PathBuf::from(self.path.trim())));
            },
            (Shape::Edit, "diff" | "input") => {
                match self.line {
                    Line::Header | Line::DiffHeader => self.end_header(text, out),
                    Line::MaybeDiffHeader => text.push_str(&self.header),
                    _ => {},
                }
                self.line = Line::Start;
                self.after_old_header = false;
            },
            (Shape::Other, _) => text.push('\n'),
            _ => {},
        }
    }
}

fn flush(text: &mut String, out: &mut Vec<ArgEvent>) {
    if text.is_empty() {
        return;
    }
    match out.last_mut() {
        Some(ArgEvent::Text(last)) => last.push_str(text),
        _ => out.push(ArgEvent::Text(text.clone())),
    }
    text.clear();
}

/// `PATH` of a section header `PATH#TAG]` (the `[` already read).
fn header_path(header: &str) -> Option<PathBuf> {
    let inner = header.trim().strip_suffix(']')?;
    let path = match inner.rfind('#') {
        Some(at) => &inner[..at],
        None => inner,
    };
    let path = path.trim().trim_matches('"');
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// `PATH` of a unified diff's `+++ b/PATH` (the `+++ ` already read); none
/// for `/dev/null`.
fn diff_header_path(header: &str) -> Option<PathBuf> {
    let path = header.split('\t').next().unwrap_or(header).trim().trim_matches('"');
    let path = path.strip_prefix("b/").unwrap_or(path);
    (!path.is_empty() && path != "/dev/null").then(|| PathBuf::from(path))
}

/// The events of complete arguments `json` (tests, the live test).
#[cfg(test)]
pub(crate) fn decode_all(tool: &str, json: &str) -> Vec<ArgEvent> {
    let mut stream = ArgStream::new(tool);
    let mut out = Vec::new();
    stream.push(json, &mut out);
    out
}
