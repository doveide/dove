//! Renderer-agnostic color, typography, and highlight primitives.

use std::fmt;

use serde::{Deserialize, Serialize};

/// An sRGB color with linear alpha, channels in `0.0..=1.0`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const TRANSPARENT: Self = Self::new(0.0, 0.0, 0.0, 0.0);
    pub const BLACK: Self = Self::new(0.0, 0.0, 0.0, 1.0);
    pub const WHITE: Self = Self::new(1.0, 1.0, 1.0, 1.0);

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    /// Construct from a packed `0xRRGGBBAA` integer.
    pub fn from_u32(rgba: u32) -> Self {
        let r = ((rgba >> 24) & 0xff) as f32 / 255.0;
        let g = ((rgba >> 16) & 0xff) as f32 / 255.0;
        let b = ((rgba >> 8) & 0xff) as f32 / 255.0;
        let a = (rgba & 0xff) as f32 / 255.0;
        Self { r, g, b, a }
    }

    /// Pack into `0xRRGGBBAA`.
    pub fn to_u32(self) -> u32 {
        let r = (self.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (self.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (self.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        let a = (self.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        (r << 24) | (g << 16) | (b << 8) | a
    }

    /// Parse `#RGB`, `#RGBA`, `#RRGGBB`, or `#RRGGBBAA` (leading `#` optional).
    pub fn from_hex(input: &str) -> Result<Self, ColorParseError> {
        let trimmed = input.trim();
        let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
        if !hex.is_ascii() {
            return Err(ColorParseError(input.to_string()));
        }
        let bytes = hex.as_bytes();
        match bytes.len() {
            3 => {
                let r = parse_hex_nibble(bytes[0])?;
                let g = parse_hex_nibble(bytes[1])?;
                let b = parse_hex_nibble(bytes[2])?;
                Ok(Self::new((r * 17) as f32 / 255.0, (g * 17) as f32 / 255.0, (b * 17) as f32 / 255.0, 1.0))
            }
            4 => {
                let r = parse_hex_nibble(bytes[0])?;
                let g = parse_hex_nibble(bytes[1])?;
                let b = parse_hex_nibble(bytes[2])?;
                let a = parse_hex_nibble(bytes[3])?;
                Ok(Self::new((r * 17) as f32 / 255.0, (g * 17) as f32 / 255.0, (b * 17) as f32 / 255.0, (a * 17) as f32 / 255.0))
            }
            6 => {
                let r = parse_hex_byte(bytes[0], bytes[1])?;
                let g = parse_hex_byte(bytes[2], bytes[3])?;
                let b = parse_hex_byte(bytes[4], bytes[5])?;
                Ok(Self::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0))
            }
            8 => {
                let r = parse_hex_byte(bytes[0], bytes[1])?;
                let g = parse_hex_byte(bytes[2], bytes[3])?;
                let b = parse_hex_byte(bytes[4], bytes[5])?;
                let a = parse_hex_byte(bytes[6], bytes[7])?;
                Ok(Self::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0))
            }
            _ => Err(ColorParseError(input.to_string())),
        }
    }

    /// Format as `#RRGGBB` when opaque, or `#RRGGBBAA` when translucent.
    pub fn to_hex(self) -> String {
        let r = (self.r.clamp(0.0, 1.0) * 255.0).round() as u8;
        let g = (self.g.clamp(0.0, 1.0) * 255.0).round() as u8;
        let b = (self.b.clamp(0.0, 1.0) * 255.0).round() as u8;
        let a = (self.a.clamp(0.0, 1.0) * 255.0).round() as u8;
        if a == 255 { format!("#{r:02x}{g:02x}{b:02x}") } else { format!("#{r:02x}{g:02x}{b:02x}{a:02x}") }
    }

    pub fn with_alpha(mut self, a: f32) -> Self {
        self.a = a.clamp(0.0, 1.0);
        self
    }

    /// Standard straight-alpha Porter-Duff `source-over` blend of `other` on top of `self`.
    pub fn blend(self, other: Self) -> Self {
        let src_a = other.a.clamp(0.0, 1.0);
        let dst_a = self.a.clamp(0.0, 1.0);
        if src_a >= 1.0 {
            return Self { a: 1.0, ..other };
        }
        if src_a <= 0.0 {
            return self;
        }
        let inv = 1.0 - src_a;
        let out_a = src_a + dst_a * inv;
        if out_a <= 0.0 {
            return Self::TRANSPARENT;
        }
        Self {
            r: (other.r * src_a + self.r * dst_a * inv) / out_a,
            g: (other.g * src_a + self.g * dst_a * inv) / out_a,
            b: (other.b * src_a + self.b * dst_a * inv) / out_a,
            a: out_a,
        }
    }

    /// Perceptually uniform interpolation in OKLab space (`t` in `0.0..=1.0`).
    pub fn mix_oklab(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let a = Oklab::from(self);
        let b = Oklab::from(other);
        Oklab { l: a.l + (b.l - a.l) * t, a: a.a + (b.a - a.a) * t, b: a.b + (b.b - a.b) * t, alpha: a.alpha + (b.alpha - a.alpha) * t }
            .into()
    }
}

/// Error returned when parsing a hex color string fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColorParseError(pub String);

impl fmt::Display for ColorParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid hex color: {:?}", self.0)
    }
}

impl std::error::Error for ColorParseError {}

fn parse_hex_nibble(b: u8) -> Result<u8, ColorParseError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(ColorParseError(char::from(b).to_string())),
    }
}

fn parse_hex_byte(hi: u8, lo: u8) -> Result<u8, ColorParseError> {
    Ok((parse_hex_nibble(hi)? << 4) | parse_hex_nibble(lo)?)
}

/// An HSLA color with all channels normalized to `0.0..=1.0`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Hsla {
    pub h: f32,
    pub s: f32,
    pub l: f32,
    pub a: f32,
}

impl Hsla {
    pub const fn new(h: f32, s: f32, l: f32, a: f32) -> Self {
        Self { h, s, l, a }
    }

    pub fn with_alpha(mut self, a: f32) -> Self {
        self.a = a.clamp(0.0, 1.0);
        self
    }

    pub fn to_rgba(self) -> Rgba {
        self.into()
    }

    pub fn to_oklab(self) -> Oklab {
        Oklab::from(Rgba::from(self))
    }
}

impl From<Rgba> for Hsla {
    fn from(c: Rgba) -> Self {
        let r = c.r.clamp(0.0, 1.0);
        let g = c.g.clamp(0.0, 1.0);
        let b = c.b.clamp(0.0, 1.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let l = (max + min) * 0.5;
        let d = max - min;
        if d <= 1e-6 {
            return Self { h: 0.0, s: 0.0, l, a: c.a };
        }
        let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
        let mut h = if (max - r).abs() <= 1e-6 {
            (g - b) / d + if g < b { 6.0 } else { 0.0 }
        } else if (max - g).abs() <= 1e-6 {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h /= 6.0;
        Self { h: h.rem_euclid(1.0), s: s.clamp(0.0, 1.0), l, a: c.a }
    }
}

impl From<Hsla> for Rgba {
    fn from(c: Hsla) -> Self {
        let h = c.h.rem_euclid(1.0);
        let s = c.s.clamp(0.0, 1.0);
        let l = c.l.clamp(0.0, 1.0);
        if s <= 1e-6 {
            return Self { r: l, g: l, b: l, a: c.a };
        }
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let hue_to_rgb = |mut t: f32| {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            }
        };
        Self { r: hue_to_rgb(h + 1.0 / 3.0), g: hue_to_rgb(h), b: hue_to_rgb(h - 1.0 / 3.0), a: c.a }
    }
}

/// Perceptually uniform OKLab color (`l` in `0..=1`, `a`/`b` chromaticity, `alpha` in `0..=1`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Oklab {
    pub l: f32,
    pub a: f32,
    pub b: f32,
    pub alpha: f32,
}

/// Cylindrical OKLCH form (`l` lightness, `c` chroma, `h` hue in radians, `alpha`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub alpha: f32,
}

fn srgb_to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

impl From<Rgba> for Oklab {
    fn from(c: Rgba) -> Self {
        let r = srgb_to_linear(c.r);
        let g = srgb_to_linear(c.g);
        let b = srgb_to_linear(c.b);

        let l = 0.41222146 * r + 0.53633255 * g + 0.051445995 * b;
        let m = 0.2119035 * r + 0.6806995 * g + 0.10739696 * b;
        let s = 0.08830246 * r + 0.28171885 * g + 0.6299787 * b;

        let l_ = l.cbrt();
        let m_ = m.cbrt();
        let s_ = s.cbrt();

        Self {
            l: 0.21045426 * l_ + 0.7936178 * m_ - 0.004072047 * s_,
            a: 1.9779985 * l_ - 2.4285922 * m_ + 0.4505937 * s_,
            b: 0.025904037 * l_ + 0.78277177 * m_ - 0.80867577 * s_,
            alpha: c.a,
        }
    }
}

impl From<Oklab> for Rgba {
    fn from(c: Oklab) -> Self {
        let l_ = c.l + 0.39633778 * c.a + 0.21580376 * c.b;
        let m_ = c.l - 0.105561346 * c.a - 0.06385417 * c.b;
        let s_ = c.l - 0.08948418 * c.a - 1.2914855 * c.b;

        let l = l_ * l_ * l_;
        let m = m_ * m_ * m_;
        let s = s_ * s_ * s_;

        let r = 4.0767417 * l - 3.3077116 * m + 0.23096994 * s;
        let g = -1.268438 * l + 2.6097574 * m - 0.34131938 * s;
        let b = -0.0041960863 * l - 0.7034186 * m + 1.7076147 * s;

        Self { r: linear_to_srgb(r), g: linear_to_srgb(g), b: linear_to_srgb(b), a: c.alpha }
    }
}

impl From<Oklab> for Oklch {
    fn from(c: Oklab) -> Self {
        let chroma = (c.a * c.a + c.b * c.b).sqrt();
        let hue = c.b.atan2(c.a);
        Self { l: c.l, c: chroma, h: hue, alpha: c.alpha }
    }
}

impl From<Oklch> for Oklab {
    fn from(c: Oklch) -> Self {
        Self { l: c.l, a: c.c * c.h.cos(), b: c.c * c.h.sin(), alpha: c.alpha }
    }
}

/// Tagged color value supporting either `Rgba` or `Hsla`.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Color {
    Rgba(Rgba),
    Hsla(Hsla),
}

impl Color {
    pub fn to_rgba(self) -> Rgba {
        match self {
            Self::Rgba(c) => c,
            Self::Hsla(c) => c.into(),
        }
    }

    pub fn to_hsla(self) -> Hsla {
        match self {
            Self::Rgba(c) => c.into(),
            Self::Hsla(c) => c,
        }
    }
}

impl From<Rgba> for Color {
    fn from(c: Rgba) -> Self {
        Self::Rgba(c)
    }
}

impl From<Hsla> for Color {
    fn from(c: Hsla) -> Self {
        Self::Hsla(c)
    }
}

/// CSS-style numeric font weight (`100.0`..=`900.0`).
#[derive(Copy, Clone, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct FontWeight(pub f32);

impl FontWeight {
    pub const THIN: Self = Self(100.0);
    pub const EXTRA_LIGHT: Self = Self(200.0);
    pub const LIGHT: Self = Self(300.0);
    pub const NORMAL: Self = Self(400.0);
    pub const MEDIUM: Self = Self(500.0);
    pub const SEMIBOLD: Self = Self(600.0);
    pub const BOLD: Self = Self(700.0);
    pub const EXTRA_BOLD: Self = Self(800.0);
    pub const BLACK: Self = Self(900.0);
}

impl Default for FontWeight {
    fn default() -> Self {
        Self::NORMAL
    }
}

/// Font slant style.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// Underline decoration style (solid or wavy, optionally with its own color).
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnderlineStyle {
    pub color: Option<Hsla>,
    pub wavy: bool,
}

/// Renderer-agnostic inline text highlight style (for syntax, search, diagnostics).
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HighlightStyle {
    pub color: Option<Hsla>,
    pub background_color: Option<Hsla>,
    pub font_weight: Option<FontWeight>,
    pub font_style: Option<FontStyle>,
    pub underline: Option<UnderlineStyle>,
    pub strikethrough: bool,
    pub fade_out: Option<f32>,
}

impl HighlightStyle {
    /// Overlay `other` on top of `self`, overriding any set fields.
    pub fn merge(self, other: Self) -> Self {
        Self {
            color: other.color.or(self.color),
            background_color: other.background_color.or(self.background_color),
            font_weight: other.font_weight.or(self.font_weight),
            font_style: other.font_style.or(self.font_style),
            underline: other.underline.or(self.underline),
            strikethrough: other.strikethrough || self.strikethrough,
            fade_out: other.fade_out.or(self.fade_out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_u32_round_trip() {
        let c = Rgba::from_hex("#3a7bd5").unwrap();
        assert_eq!(c.to_hex(), "#3a7bd5");
        assert_eq!(Rgba::from_u32(c.to_u32()).to_hex(), "#3a7bd5");

        let alpha = Rgba::from_hex("#ff00aa80").unwrap();
        assert_eq!(alpha.to_hex(), "#ff00aa80");

        let short = Rgba::from_hex("#0f8").unwrap();
        assert_eq!(short.to_hex(), "#00ff88");
        assert!(Rgba::from_hex("#12345").is_err());
        // Non-ASCII and signed inputs must return `Err` instead of panicking or succeeding.
        assert!(Rgba::from_hex("日本").is_err());
        assert!(Rgba::from_hex("#a🦀b").is_err());
        assert!(Rgba::from_hex("🦀🦀").is_err());
        assert!(Rgba::from_hex("+1+2+3").is_err());
    }

    #[test]
    fn blend_uses_porter_duff_source_over_for_translucent_destination() {
        // Blending semi-transparent red over fully transparent must preserve pure red.
        let red_half = Rgba::new(1.0, 0.0, 0.0, 0.5);
        let over_transparent = Rgba::TRANSPARENT.blend(red_half);
        assert!((over_transparent.r - 1.0).abs() < 1e-6);
        assert!((over_transparent.g - 0.0).abs() < 1e-6);
        assert!((over_transparent.b - 0.0).abs() < 1e-6);
        assert!((over_transparent.a - 0.5).abs() < 1e-6);

        // Blending 50% red over 50% blue gives out_a = 0.75, r = 0.5 / 0.75, b = 0.25 / 0.75.
        let blue_half = Rgba::new(0.0, 0.0, 1.0, 0.5);
        let mixed = blue_half.blend(red_half);
        assert!((mixed.a - 0.75).abs() < 1e-6);
        assert!((mixed.r - (2.0 / 3.0)).abs() < 1e-6);
        assert!((mixed.b - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn rgba_hsla_oklab_round_trips() {
        let samples = [
            Rgba::from_hex("#e06c75").unwrap(),
            Rgba::from_hex("#98c379").unwrap(),
            Rgba::from_hex("#61afef").unwrap(),
            Rgba::from_hex("#282c34").unwrap(),
            Rgba::WHITE,
            Rgba::BLACK,
        ];
        for orig in samples {
            let via_hsl = Rgba::from(Hsla::from(orig));
            assert!((orig.r - via_hsl.r).abs() < 1e-4);
            assert!((orig.g - via_hsl.g).abs() < 1e-4);
            assert!((orig.b - via_hsl.b).abs() < 1e-4);

            let oklab = Oklab::from(orig);
            let oklch = Oklch::from(oklab);
            let via_ok = Rgba::from(Oklab::from(oklch));
            assert!((orig.r - via_ok.r).abs() < 1e-3);
            assert!((orig.g - via_ok.g).abs() < 1e-3);
            assert!((orig.b - via_ok.b).abs() < 1e-3);
        }
    }

    #[test]
    fn oklab_mix_stays_bounded() {
        let mid = Rgba::from_hex("#ff0000").unwrap().mix_oklab(Rgba::from_hex("#0000ff").unwrap(), 0.5);
        assert!((0.0..=1.0).contains(&mid.r));
        assert!((0.0..=1.0).contains(&mid.g));
        assert!((0.0..=1.0).contains(&mid.b));
    }
}
