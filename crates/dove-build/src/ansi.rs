//! Just enough of ANSI escape sequences for build output: SGR colours and
//! weights become [`Span`]s over the plain text, everything else (cursor
//! moves, erase-line, OSC hyperlinks) is dropped.

use std::{borrow::Cow, ops::Range};

/// A foreground colour from an SGR sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// One of the 16 palette colours (8–15 are the bright ones).
    Ansi(u8),
    /// The 256-colour palette (16–231 the cube, 232–255 the greys).
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Option<Color>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
}

impl Style {
    fn is_plain(&self) -> bool {
        *self == Style::default()
    }
}

/// A styled stretch of the plain text (byte range).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub range: Range<usize>,
    pub style: Style,
}

/// Whether `input` has any escape sequence at all.
pub fn has_escapes(input: &str) -> bool {
    input.as_bytes().contains(&0x1b)
}

/// `input` without its escape sequences (borrowed when it has none).
pub fn strip(input: &str) -> Cow<'_, str> {
    if !has_escapes(input) {
        return Cow::Borrowed(input);
    }
    let mut text = String::with_capacity(input.len());
    walk(input, |piece| match piece {
        Piece::Text(chunk) => text.push_str(chunk),
        Piece::Sgr(_) => {}
    });
    Cow::Owned(text)
}

/// `input` as plain text and the spans its SGR sequences styled. Stretches
/// in the default style get no span.
pub fn parse(input: &str) -> (String, Vec<Span>) {
    if !has_escapes(input) {
        return (input.to_owned(), Vec::new());
    }
    let mut text = String::with_capacity(input.len());
    let mut spans: Vec<Span> = Vec::new();
    let mut style = Style::default();
    walk(input, |piece| match piece {
        Piece::Text(chunk) => {
            let start = text.len();
            text.push_str(chunk);
            if style.is_plain() || chunk.is_empty() {
                return;
            }
            match spans.last_mut() {
                Some(last) if last.range.end == start && last.style == style => last.range.end = text.len(),
                _ => spans.push(Span {
                    range: start..text.len(),
                    style,
                }),
            }
        }
        Piece::Sgr(params) => apply_sgr(&mut style, params),
    });
    (text, spans)
}

enum Piece<'a> {
    Text(&'a str),
    /// The parameters of an SGR (`ESC [ … m`) sequence.
    Sgr(&'a str),
}

/// Split `input` into text and SGR sequences, dropping other sequences.
fn walk<'a>(input: &'a str, mut f: impl FnMut(Piece<'a>)) {
    let bytes = input.as_bytes();
    let mut ix = 0;
    let mut text_start = 0;
    while ix < bytes.len() {
        if bytes[ix] != 0x1b {
            ix += 1;
            continue;
        }
        if text_start < ix {
            f(Piece::Text(&input[text_start..ix]));
        }
        let start = ix;
        ix += 1;
        match bytes.get(ix) {
            Some(b'[') => {
                // CSI: parameters and intermediates, then one final byte.
                ix += 1;
                let params_start = ix;
                while ix < bytes.len() && !(0x40..=0x7e).contains(&bytes[ix]) {
                    ix += 1;
                }
                if ix < bytes.len() {
                    if bytes[ix] == b'm' {
                        f(Piece::Sgr(&input[params_start..ix]));
                    }
                    ix += 1;
                }
            }
            Some(b']') => {
                // OSC: up to BEL or ESC \.
                ix += 1;
                while ix < bytes.len() {
                    if bytes[ix] == 0x07 {
                        ix += 1;
                        break;
                    }
                    if bytes[ix] == 0x1b && bytes.get(ix + 1) == Some(&b'\\') {
                        ix += 2;
                        break;
                    }
                    ix += 1;
                }
            }
            Some(_) => ix += 1,
            None => {}
        }
        debug_assert!(ix > start);
        text_start = ix;
    }
    if text_start < bytes.len() {
        f(Piece::Text(&input[text_start..]));
    }
}

fn apply_sgr(style: &mut Style, params: &str) {
    if params.is_empty() {
        *style = Style::default();
        return;
    }
    let mut codes = params.split([';', ':']).map(|code| code.parse::<u16>().unwrap_or(0));
    while let Some(code) = codes.next() {
        match code {
            0 => *style = Style::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            3 => style.italic = true,
            4 => style.underline = true,
            21 | 22 => {
                style.bold = false;
                style.dim = false;
            }
            23 => style.italic = false,
            24 => style.underline = false,
            30..=37 => style.fg = Some(Color::Ansi((code - 30) as u8)),
            39 => style.fg = None,
            90..=97 => style.fg = Some(Color::Ansi((code - 90 + 8) as u8)),
            38 => style.fg = extended(&mut codes),
            // Background colours are not drawn, but their arguments must
            // not be read as codes.
            48 | 58 => {
                extended(&mut codes);
            }
            _ => {}
        }
    }
}

/// The colour of a `38;5;n` or `38;2;r;g;b` sequence.
fn extended(codes: &mut impl Iterator<Item = u16>) -> Option<Color> {
    match codes.next()? {
        5 => {
            let index = codes.next()?.min(255) as u8;
            Some(if index < 16 {
                Color::Ansi(index)
            } else {
                Color::Indexed(index)
            })
        }
        2 => {
            let r = codes.next()?.min(255) as u8;
            let g = codes.next()?.min(255) as u8;
            let b = codes.next()?.min(255) as u8;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

/// The RGB value of a 256-colour palette entry from the cube or grey ramp.
pub fn indexed_rgb(index: u8) -> (u8, u8, u8) {
    match index {
        16..=231 => {
            let index = index - 16;
            let level = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            (level(index / 36), level((index / 6) % 6), level(index % 6))
        }
        232..=255 => {
            let grey = 8 + (index - 232) * 10;
            (grey, grey, grey)
        }
        // The 16 palette colours come from the theme.
        _ => (0, 0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_has_no_spans() {
        assert_eq!(parse("Compiling dove"), ("Compiling dove".to_owned(), vec![]));
    }

    #[test]
    fn cargo_status_line() {
        // `cargo build --color=always`
        let (text, spans) = parse("\u{1b}[1m\u{1b}[32m   Compiling\u{1b}[0m dove v0.1.0");
        assert_eq!(text, "   Compiling dove v0.1.0");
        assert_eq!(
            spans,
            vec![Span {
                range: 0..12,
                style: Style {
                    fg: Some(Color::Ansi(2)),
                    bold: true,
                    ..Style::default()
                },
            }]
        );
    }

    #[test]
    fn rustc_rendered_error() {
        let line = "\u{1b}[0m\u{1b}[1m\u{1b}[38;5;9merror[E0425]\u{1b}[0m\u{1b}[0m\u{1b}[1m: cannot find value `x` in this scope\u{1b}[0m";
        let (text, spans) = parse(line);
        assert_eq!(text, "error[E0425]: cannot find value `x` in this scope");
        assert_eq!(spans[0].range, 0..12);
        assert_eq!(spans[0].style.fg, Some(Color::Ansi(9)));
        assert!(spans[0].style.bold);
        assert_eq!(spans[1].range, 12..text.len());
        assert_eq!(spans[1].style.fg, None);
        assert!(spans[1].style.bold);
    }

    #[test]
    fn truecolor_and_background_arguments() {
        let (text, spans) = parse("\u{1b}[48;5;1;38;2;10;20;30mx\u{1b}[m");
        assert_eq!(text, "x");
        assert_eq!(spans[0].style.fg, Some(Color::Rgb(10, 20, 30)));
    }

    #[test]
    fn drops_other_sequences() {
        assert_eq!(
            strip("\u{1b}]8;;file:///a.rs\u{7}a.rs\u{1b}]8;;\u{7}\u{1b}[K done"),
            "a.rs done"
        );
    }

    #[test]
    fn cube_colours() {
        assert_eq!(indexed_rgb(196), (255, 0, 0));
        assert_eq!(indexed_rgb(232), (8, 8, 8));
    }
}
