//! Dove's mark, the origami dove ("new dove" Socials: 189762 on dark, 189773
//! on light, 189784 one colour), and its tile.
//!
//! The folded mark is drawn as three one-colour layers tinted with the
//! version's colours: the silhouette, then the lightest pieces (front wing,
//! head, tail) and the middle ones (beak, belly), so it stays sharp at any
//! size (`tools/brand` cuts the layers from the design's SVGs). Below
//! [`FOLDS_FROM`] the folds can't be seen and the mark is one colour, as the
//! app icon does at 24 and 16 px (189400) and the top bar's tile (189373).

use gpui_kit::*;

use crate::theme::Tokens;

/// The mark's height for its width (the components' 340 × 335.9).
const ASPECT: f32 = 335.9 / 340.;
/// From this width up the mark shows its folds (the 32 px app icon's mark
/// is 20.48 wide).
const FOLDS_FROM: f32 = 20.;

const SILHOUETTE: &str = "brand/dove-mark-one-colour.svg";
const FOLDS: &str = "brand/dove-mark-folds.svg";
const SHADE: &str = "brand/dove-mark-shade.svg";

/// What the mark sits on, which picks its version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Dark,
    Light,
}

impl Ground {
    /// The theme's own background.
    pub fn of(t: &Tokens) -> Self {
        if t.dark { Ground::Dark } else { Ground::Light }
    }

    /// The silhouette's, the folds' and the shade's colours; the silhouette's
    /// alone is the one-colour mark's (white on dark, near-black on light).
    fn colors(self) -> [Hsla; 3] {
        match self {
            Ground::Dark => [rgb(0xaeb7bd).into(), rgb(0xffffff).into(), rgb(0xd0d4d8).into()],
            Ground::Light => [rgb(0x56565e).into(), rgb(0x1c1c1e).into(), rgb(0x3a3a40).into()],
        }
    }

    fn one_colour(self) -> Hsla {
        match self {
            Ground::Dark => rgb(0xffffff).into(),
            Ground::Light => rgb(0x1c1c1e).into(),
        }
    }
}

/// The mark, `width` wide, in its version for `ground`.
pub fn dove_mark(width: f32, ground: Ground) -> Div {
    let (w, h) = (px(width), px(width * ASPECT));
    let layer = |path: &'static str, color: Hsla| svg().path(path).absolute().top_0().left_0().w(w).h(h).text_color(color);
    let mark = div().relative().flex_none().w(w).h(h);
    if width < FOLDS_FROM {
        return mark.child(layer(SILHOUETTE, ground.one_colour()));
    }
    let [silhouette, folds, shade] = ground.colors();
    mark.child(layer(SILHOUETTE, silhouette)).child(layer(FOLDS, folds)).child(layer(SHADE, shade))
}

/// The mark on its tile, `size` square with corners of `radius`: a light
/// tile in the dark theme and a near-black one in the light theme, as the app
/// icon (the start page, the first-run welcome, the tray card).
pub fn dove_tile(size: f32, radius: f32, mark_width: f32, t: &Tokens) -> Div {
    let (bg, ground): (Hsla, _) = if t.dark { (rgb(0xffffff).into(), Ground::Light) } else { (rgb(0x1c1c1e).into(), Ground::Dark) };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(radius))
        .bg(bg)
        .child(dove_mark(mark_width, ground))
}
