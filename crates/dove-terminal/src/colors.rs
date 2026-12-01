use alacritty_terminal::{
    term::color::Colors,
    vte::ansi::{Color, NamedColor, Rgb},
};
use gpui::{Hsla, Rgba};

/// The colors a terminal draws with: the 16 ANSI colors plus the defaults.
///
/// Indexes 16..=255 follow the xterm 6×6×6 color cube and grayscale ramp.
/// Colors the running program set with OSC 4/10/11/12 take precedence.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalPalette {
    pub foreground: Hsla,
    pub background: Hsla,
    pub cursor: Hsla,
    pub selection: Hsla,
    pub ansi: [Hsla; 16],
}

impl TerminalPalette {
    /// The color for a palette index, as alacritty numbers them.
    fn indexed(&self, index: usize) -> Hsla {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let index = index - 16;
                let level = |v: usize| if v == 0 { 0. } else { (55 + v * 40) as f32 / 255. };
                Hsla::from(Rgba {
                    r: level(index / 36),
                    g: level((index / 6) % 6),
                    b: level(index % 6),
                    a: 1.,
                })
            }
            232..=255 => {
                let value = (8 + (index - 232) * 10) as f32 / 255.;
                Hsla::from(Rgba {
                    r: value,
                    g: value,
                    b: value,
                    a: 1.,
                })
            }
            _ => self.named(index),
        }
    }

    fn named(&self, index: usize) -> Hsla {
        const FOREGROUND: usize = NamedColor::Foreground as usize;
        const BACKGROUND: usize = NamedColor::Background as usize;
        const CURSOR: usize = NamedColor::Cursor as usize;
        const BRIGHT_FOREGROUND: usize = NamedColor::BrightForeground as usize;
        const DIM_FOREGROUND: usize = NamedColor::DimForeground as usize;
        const DIM_BLACK: usize = NamedColor::DimBlack as usize;
        const DIM_WHITE: usize = NamedColor::DimWhite as usize;
        match index {
            FOREGROUND | BRIGHT_FOREGROUND => self.foreground,
            DIM_FOREGROUND => self.foreground.opacity(0.7),
            BACKGROUND => self.background,
            CURSOR => self.cursor,
            DIM_BLACK..=DIM_WHITE => self.ansi[index - DIM_BLACK].opacity(0.7),
            _ => self.foreground,
        }
    }

    /// Resolve a cell color, honoring colors the program overrode.
    pub(crate) fn resolve(&self, color: Color, overrides: &Colors) -> Hsla {
        match color {
            Color::Spec(rgb) => from_rgb(rgb),
            Color::Named(named) => overrides[named]
                .map(from_rgb)
                .unwrap_or_else(|| self.indexed(named as usize)),
            Color::Indexed(index) => overrides[index as usize]
                .map(from_rgb)
                .unwrap_or_else(|| self.indexed(index as usize)),
        }
    }

    /// Answer an OSC color query for `index`.
    pub(crate) fn rgb_for_index(&self, index: usize) -> Rgb {
        let color = self.indexed(index).to_rgb();
        let channel = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        Rgb {
            r: channel(color.r),
            g: channel(color.g),
            b: channel(color.b),
        }
    }
}

fn from_rgb(rgb: Rgb) -> Hsla {
    Hsla::from(Rgba {
        r: rgb.r as f32 / 255.,
        g: rgb.g as f32 / 255.,
        b: rgb.b as f32 / 255.,
        a: 1.,
    })
}
