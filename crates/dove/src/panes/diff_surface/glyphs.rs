//! Laying out a line of code without the platform's text shaper.
//!
//! The code font is monospace, so the glyphs of a line of ASCII sit one
//! column apart and nothing about the line needs measuring. What the shaper
//! does add is ligatures, and those only happen inside runs of punctuation
//! (`->`, `!=`, `::`, `///`): each distinct run is shaped once and kept.
//! A line is then put together from kept glyphs, which costs a few
//! microseconds where shaping it costs a fraction of a millisecond. That
//! difference is what a frame of forty rows never seen before is made of
//! (dragging the scrollbar through a hundred thousand rows).
//!
//! Anything else (a character outside ASCII, a bold or italic span, a glyph
//! that is not one column wide) goes through the shaper as a whole line.

use std::{collections::HashMap, rc::Rc};

use gpui_kit::*;

/// A line ready to paint: put together from kept glyphs, or shaped.
pub(crate) enum Laid {
    Built { layout: LineLayout, colors: Vec<DecorationRun> },
    Shaped(ShapedLine),
}

impl Laid {
    fn layout(&self) -> &LineLayout {
        match self {
            Laid::Built { layout, .. } => layout,
            Laid::Shaped(line) => line,
        }
    }

    pub fn width(&self) -> Pixels {
        self.layout().width
    }

    /// The x of byte `index` of the text.
    pub fn x_for_index(&self, index: usize) -> Pixels {
        self.layout().x_for_index(index)
    }

    /// The byte of the text drawn at `x`; `None` past the end.
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        self.layout().index_for_x(x)
    }

    pub fn paint(&self, origin: Point<Pixels>, line_height: Pixels, window: &mut Window, cx: &mut App) {
        let _ = match self {
            Laid::Built { layout, colors } => layout.paint(origin, line_height, TextAlign::Left, None, colors, window, cx),
            Laid::Shaped(line) => line.paint(origin, line_height, TextAlign::Left, None, window, cx),
        };
    }
}

/// Whether a run of two or more of `c` may be drawn as a ligature: any
/// ASCII punctuation, and `w` (the font joins `www`).
fn joins(c: u8) -> bool {
    c.is_ascii_punctuation() || c == b'w'
}

/// The glyphs of the code font at one size, kept as lines ask for them.
pub(crate) struct Glyphs {
    font: Font,
    size: Pixels,
    /// What a line shaped by the platform says about the font.
    font_id: FontId,
    advance: Pixels,
    ascent: Pixels,
    descent: Pixels,
    /// The glyph of each ASCII character alone; `Some(None)` for one that
    /// is not a single glyph one column wide.
    single: [Option<Option<GlyphId>>; 128],
    /// The glyphs of each run of punctuation met, with their x from the
    /// run's start; `None` for a run that is not as wide as its columns.
    runs: HashMap<Box<[u8]>, Option<Rc<[(GlyphId, Pixels)]>>>,
}

impl Glyphs {
    /// `None` when the font cannot be laid out by column (its `m` is not
    /// one glyph).
    pub fn new(font: Font, size: Pixels, window: &mut Window) -> Option<Self> {
        let sample = shape(&font, size, "m", window);
        let run = sample.runs.first()?;
        if sample.runs.len() != 1 || run.glyphs.len() != 1 || sample.width <= px(0.) {
            return None;
        }
        Some(Self {
            font_id: run.font_id,
            advance: sample.width,
            ascent: sample.ascent,
            descent: sample.descent,
            font,
            size,
            single: [None; 128],
            runs: HashMap::new(),
        })
    }

    pub fn is_for(&self, font: &Font, size: Pixels) -> bool {
        self.font == *font && self.size == size
    }

    fn single(&mut self, c: u8, window: &mut Window) -> Option<GlyphId> {
        if let Some(known) = self.single[c as usize] {
            return known;
        }
        let mut buffer = [0u8; 4];
        let shaped = shape(&self.font, self.size, (c as char).encode_utf8(&mut buffer), window);
        let glyph = match shaped.runs.as_slice() {
            [run] if run.font_id == self.font_id && run.glyphs.len() == 1 && same(shaped.width, self.advance) => Some(run.glyphs[0].id),
            _ => None,
        };
        self.single[c as usize] = Some(glyph);
        glyph
    }

    fn run(&mut self, run: &[u8], window: &mut Window) -> Option<Rc<[(GlyphId, Pixels)]>> {
        if let Some(known) = self.runs.get(run) {
            return known.clone();
        }
        // Runs are ASCII by construction.
        let shaped = shape(&self.font, self.size, std::str::from_utf8(run).unwrap_or_default(), window);
        let glyphs = match shaped.runs.as_slice() {
            [only] if only.font_id == self.font_id && same(shaped.width, self.advance * run.len() as f32) => {
                Some(only.glyphs.iter().map(|glyph| (glyph.id, glyph.position.x)).collect::<Rc<[_]>>())
            }
            _ => None,
        };
        self.runs.insert(run.into(), glyphs.clone());
        glyphs
    }

    /// Lay `text` out from kept glyphs. `None` when it has something the
    /// shaper must see: the caller shapes the line instead.
    pub fn lay(&mut self, text: &str, colors: &[TextRun], window: &mut Window) -> Option<Laid> {
        if !text.is_ascii() || colors.iter().any(|run| run.font != self.font || run.underline.is_some() || run.strikethrough.is_some()) {
            return None;
        }
        let bytes = text.as_bytes();
        let advance = self.advance;
        let column = |index: usize| advance * index as f32;
        let mut glyphs = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            let c = bytes[at];
            // A run of punctuation (or of `w`) is drawn as the font joins it.
            let mut end = at + 1;
            if joins(c) {
                while end < bytes.len() && joins(bytes[end]) && (c == b'w') == (bytes[end] == b'w') {
                    end += 1;
                }
            }
            if end - at >= if c == b'w' { 3 } else { 2 } {
                for (id, x) in self.run(&bytes[at..end], window)?.iter() {
                    // The byte a glyph stands for: the column it starts in.
                    let index = at + ((f32::from(*x) / f32::from(advance)).round().max(0.) as usize).min(end - at - 1);
                    glyphs.push(ShapedGlyph { id: *id, position: point(column(at) + *x, px(0.)), index, is_emoji: false });
                }
            } else {
                // A space is a glyph too: positions are read from glyphs.
                for (index, &byte) in bytes.iter().enumerate().take(end).skip(at) {
                    let id = self.single(byte, window)?;
                    glyphs.push(ShapedGlyph { id, position: point(column(index), px(0.)), index, is_emoji: false });
                }
            }
            at = end;
        }
        let layout = LineLayout {
            font_size: self.size,
            width: self.advance * bytes.len() as f32,
            ascent: self.ascent,
            descent: self.descent,
            runs: vec![ShapedRun { font_id: self.font_id, glyphs }],
            len: bytes.len(),
        };
        let colors = colors
            .iter()
            .map(|run| DecorationRun {
                len: run.len as u32,
                color: run.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            })
            .collect();
        Some(Laid::Built { layout, colors })
    }
}

fn same(a: Pixels, b: Pixels) -> bool {
    (f32::from(a) - f32::from(b)).abs() < 0.02
}

fn shape(font: &Font, size: Pixels, text: &str, window: &mut Window) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(SharedString::from(text.to_owned()), size, &[run], None)
}
