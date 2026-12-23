//! Small inline marks: counts, tinted tags ("2 need you"), status dots and
//! keyboard keys.

use gpui_kit::*;

use crate::{
    kit::{Color, DynamicSpacing, RadiusScale, TextScale},
    theme::{Tokens, with_alpha},
};

/// What a [`tag`] is tinted with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// Grey: a plain count.
    Neutral,
    /// Waiting for you.
    Needs,
    Good,
}

impl Tone {
    pub fn color(self, t: &Tokens) -> Hsla {
        match self {
            Tone::Neutral => Color::Secondary.resolve(t),
            Tone::Needs => Color::Yellow.resolve(t),
            Tone::Good => Color::Green.resolve(t),
        }
    }
}

/// A count pill beside a label (the Changes tab's "5", a column's count):
/// medium 11px in secondary ink on a faint fill.
pub fn count(n: impl Into<SharedString>, t: &Tokens) -> Div {
    tag(n, Tone::Neutral, t)
}

/// A rounded pill in `tone` on its own tint ("2 need you", "NEW").
pub fn tag(label: impl Into<SharedString>, tone: Tone, t: &Tokens) -> Div {
    let (bg, text) = match tone {
        Tone::Neutral => (Color::BorderSubtle.resolve(t), Color::Secondary.resolve(t)),
        tone => (with_alpha(tone.color(t), 0x2e), tone.color(t)),
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(DynamicSpacing::Base04.of(t))
        .px(DynamicSpacing::Base06.of(t))
        .py(px(1.))
        .rounded(RadiusScale::Lg.of(t))
        .bg(bg)
        .text_size(TextScale::Sm.of(t))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text)
        .whitespace_nowrap()
        .child(label.into())
}

/// A 6px status dot.
pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(6.)).rounded_full().bg(color)
}

/// A keyboard shortcut in a key cap ("Ctrl K"): mono 10.5px on a faint fill.
pub fn kbd(keys: impl Into<SharedString>, t: &Tokens) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(DynamicSpacing::Base06.of(t))
        .py(DynamicSpacing::Base02.of(t))
        .rounded(RadiusScale::Sm.of(t))
        .bg(Color::Active.resolve(t))
        .font_family(t.mono_font.clone())
        .text_size(TextScale::Xs.of(t))
        .text_color(Color::Muted.resolve(t))
        .whitespace_nowrap()
        .child(keys.into())
}

/// A shortcut as plain mono text, the way menus and hints print them
/// ("Ctrl Shift F12"), in `color` or the muted ink.
pub fn keys(keys: impl Into<SharedString>, color: Option<Hsla>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .font_family(t.mono_font.clone())
        .text_size(TextScale::MonoSm.of(t))
        .text_color(color.unwrap_or_else(|| Color::Muted.resolve(t)))
        .whitespace_nowrap()
        .child(keys.into())
}
