//! Conversion adapters between renderer-agnostic [`dove_types`] primitives and GPUI.
//!
//! All GPUI coupling for shared value types stays strictly inside `crates/dove`
//! so domain crates (`dove-types`, `dove-scheduler`, and future config/theme/
//! editor/vim crates) never import GPUI.

use dove_scheduler::{AppScheduler, WakeCallback};
use dove_types::{
    FontStyle as DoveFontStyle, FontWeight as DoveFontWeight, HighlightStyle as DoveHighlightStyle, Hsla as DoveHsla,
    Keystroke as DoveKeystroke, Modifiers as DoveModifiers, Point as DovePoint, Rect as DoveRect, Rgba as DoveRgba, Size as DoveSize,
};
use gpui_kit::{
    Bounds, FontStyle, FontWeight, HighlightStyle, Hsla, Keystroke, Modifiers, Pixels, Point, Rgba, Size, StrikethroughStyle,
    UnderlineStyle, point, px, size,
};

/// Build a production [`AppScheduler`] wired to a host UI wake callback.
pub fn app_scheduler(wake: Option<WakeCallback>) -> AppScheduler {
    AppScheduler::new(wake)
}

pub fn rgba_to_gpui(c: DoveRgba) -> Rgba {
    Rgba { r: c.r, g: c.g, b: c.b, a: c.a }
}

pub fn rgba_from_gpui(c: Rgba) -> DoveRgba {
    DoveRgba { r: c.r, g: c.g, b: c.b, a: c.a }
}

pub fn hsla_to_gpui(c: DoveHsla) -> Hsla {
    Hsla { h: c.h, s: c.s, l: c.l, a: c.a }
}

pub fn hsla_from_gpui(c: Hsla) -> DoveHsla {
    DoveHsla { h: c.h, s: c.s, l: c.l, a: c.a }
}

pub fn font_weight_to_gpui(w: DoveFontWeight) -> FontWeight {
    FontWeight(w.0)
}

pub fn font_weight_from_gpui(w: FontWeight) -> DoveFontWeight {
    DoveFontWeight(w.0)
}

pub fn font_style_to_gpui(s: DoveFontStyle) -> FontStyle {
    match s {
        DoveFontStyle::Normal => FontStyle::Normal,
        DoveFontStyle::Italic => FontStyle::Italic,
        DoveFontStyle::Oblique => FontStyle::Oblique,
    }
}

pub fn font_style_from_gpui(s: FontStyle) -> DoveFontStyle {
    match s {
        FontStyle::Normal => DoveFontStyle::Normal,
        FontStyle::Italic => DoveFontStyle::Italic,
        FontStyle::Oblique => DoveFontStyle::Oblique,
    }
}

pub fn highlight_to_gpui(h: DoveHighlightStyle) -> HighlightStyle {
    HighlightStyle {
        color: h.color.map(hsla_to_gpui),
        background_color: h.background_color.map(hsla_to_gpui),
        font_weight: h.font_weight.map(font_weight_to_gpui),
        font_style: h.font_style.map(font_style_to_gpui),
        underline: h.underline.map(|u| UnderlineStyle { thickness: px(1.0), color: u.color.or(h.color).map(hsla_to_gpui), wavy: u.wavy }),
        strikethrough: h.strikethrough.then(|| StrikethroughStyle { thickness: px(1.0), color: h.color.map(hsla_to_gpui) }),
        fade_out: h.fade_out,
    }
}

pub fn point_to_gpui(p: DovePoint) -> Point<Pixels> {
    point(px(p.x), px(p.y))
}

pub fn point_from_gpui(p: Point<Pixels>) -> DovePoint {
    DovePoint::new(f32::from(p.x), f32::from(p.y))
}

pub fn size_to_gpui(s: DoveSize) -> Size<Pixels> {
    size(px(s.width), px(s.height))
}

pub fn size_from_gpui(s: Size<Pixels>) -> DoveSize {
    DoveSize::new(f32::from(s.width), f32::from(s.height))
}

pub fn rect_to_gpui(r: DoveRect) -> Bounds<Pixels> {
    Bounds { origin: point_to_gpui(r.origin), size: size_to_gpui(r.size) }
}

pub fn rect_from_gpui(b: Bounds<Pixels>) -> DoveRect {
    DoveRect::new(point_from_gpui(b.origin), size_from_gpui(b.size))
}

pub fn modifiers_to_gpui(m: DoveModifiers) -> Modifiers {
    Modifiers { control: m.control, alt: m.alt, shift: m.shift, platform: m.platform, function: m.function }
}

pub fn modifiers_from_gpui(m: Modifiers) -> DoveModifiers {
    DoveModifiers { control: m.control, alt: m.alt, shift: m.shift, platform: m.platform, function: m.function }
}

pub fn keystroke_to_gpui(k: &DoveKeystroke) -> Keystroke {
    Keystroke { modifiers: modifiers_to_gpui(k.modifiers), key: k.key.clone(), key_char: k.key_char.clone() }
}

pub fn keystroke_from_gpui(k: &Keystroke) -> DoveKeystroke {
    DoveKeystroke { modifiers: modifiers_from_gpui(k.modifiers), key: k.key.clone(), key_char: k.key_char.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_primitives_through_gpui() {
        let rgba = DoveRgba::from_hex("#61afefcc").unwrap();
        assert_eq!(rgba_from_gpui(rgba_to_gpui(rgba)), rgba);

        let hsla = DoveHsla::from(rgba);
        assert_eq!(hsla_from_gpui(hsla_to_gpui(hsla)), hsla);

        let rect = DoveRect::from_xywh(12.0, 24.0, 320.0, 180.0);
        assert_eq!(rect_from_gpui(rect_to_gpui(rect)), rect);

        let ks = DoveKeystroke::parse("cmd-shift-p").unwrap();
        assert_eq!(keystroke_from_gpui(&keystroke_to_gpui(&ks)), ks);

        let hl = DoveHighlightStyle {
            color: Some(hsla),
            font_weight: Some(DoveFontWeight::BOLD),
            font_style: Some(DoveFontStyle::Italic),
            underline: Some(dove_types::UnderlineStyle { color: None, wavy: true }),
            ..Default::default()
        };
        let gpui_hl = highlight_to_gpui(hl);
        assert_eq!(gpui_hl.font_weight, Some(FontWeight::BOLD));
        assert_eq!(gpui_hl.font_style, Some(FontStyle::Italic));
        assert!(gpui_hl.underline.is_some_and(|u| u.wavy));
    }
}
