//! What the fuzz targets share.

use arbitrary::Arbitrary;

/// The lines [`Text::Lines`] picks from: few enough that two texts share
/// lines and diff into real changes, with blank lines, braces, whitespace
/// variants and a character of more than one byte.
const LINES: &[&str] = &["", "a", "b", "c", "fn f() {", "}", "    x = 1;", "\tx = 1;", "x  =  1;", "x = 1;  ", "é", " "];

/// The most lines a [`Text::Lines`] has, so one run stays fast.
const MAX_LINES: usize = 400;

/// A text for the targets that compare texts line by line.
#[derive(Arbitrary, Debug)]
pub enum Text {
    /// Lines from [`LINES`]: each byte picks one with its low bits and ends
    /// it with `\r\n` when its top bit is set, `\n` otherwise.
    Lines { lines: Vec<u8>, final_newline: bool },
    /// Any text: lone `\r`, no newline at all, and so on.
    Raw(String),
}

impl Text {
    pub fn render(&self) -> String {
        match self {
            Text::Lines { lines, final_newline } => {
                let mut text = String::new();
                let count = lines.len().min(MAX_LINES);
                for (at, &byte) in lines[..count].iter().enumerate() {
                    text.push_str(LINES[usize::from(byte & 0x7f) % LINES.len()]);
                    if at + 1 < count || *final_newline {
                        text.push_str(if byte & 0x80 != 0 { "\r\n" } else { "\n" });
                    }
                }
                text
            }
            Text::Raw(text) => text.clone(),
        }
    }
}
