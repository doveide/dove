//! The context ring on the model pill (`design/dove-context-ring-compaction-dusk.png`):
//! a track and an arc that fills clockwise from 12 o'clock with round
//! caps, in the accent while there is room, amber from 60% and red from
//! 85%. During compaction a short arc spins instead. The model's provider
//! logo sits in its middle.

use std::{f32::consts::TAU, time::Instant};

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Tokens;

/// Below this the ring is the accent.
pub(super) const FILLING_FROM: f32 = 0.60;
/// From here the ring is red and the pill offers to compact.
pub(super) const FULL_FROM: f32 = 0.85;
/// The arc a compacting ring spins, as a fraction of the circle.
const SPIN_ARC: f32 = 0.3;
/// One turn of the compacting ring, in seconds.
const SPIN_PERIOD: f32 = 1.0;

/// How full the context is, as the ring colours it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fill {
    Room,
    Filling,
    Full,
}

pub(super) fn fill(used: f32) -> Fill {
    if used >= FULL_FROM {
        Fill::Full
    } else if used >= FILLING_FROM {
        Fill::Filling
    } else {
        Fill::Room
    }
}

pub(super) fn fill_color(fill: Fill, t: &Tokens) -> Hsla {
    match fill {
        Fill::Room => t.accent,
        Fill::Filling => t.git_modified,
        Fill::Full => t.git_deleted,
    }
}

/// `used` as a whole percent, 0..=100.
pub(super) fn percent(used: f32) -> u32 {
    (used.clamp(0., 1.) * 100.).round() as u32
}

/// `950`, `18k`, `418k`, `1M`, `1.2M`.
pub(super) fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        tokens.to_string()
    } else if tokens < 1_000_000 {
        let k = (tokens as f64 / 1_000.).round() as u64;
        if k >= 1_000 { "1M".into() } else { format!("{k}k") }
    } else {
        let m = tokens as f64 / 1_000_000.;
        let tenths = (m * 10.).round() / 10.;
        if tenths.fract() == 0. { format!("{tenths:.0}M") } else { format!("{tenths:.1}M") }
    }
}

/// The ring's geometry: the 16px ring on the pill and the frame's 28px one
/// in the hover card.
#[derive(Clone, Copy)]
pub(super) struct RingSize {
    size: f32,
    stroke: f32,
    radius: f32,
    /// The provider logo's width in the middle, with air between it and the
    /// stroke.
    logo: f32,
}

/// 16px, 2px stroke (a 14.5px track inset 0.75px) around a 10.5px hole: a
/// 7px logo keeps 1.75px clear of the stroke (the frame's 14px ring left
/// the logo touching it).
pub(super) const SMALL: RingSize = RingSize { size: 16., stroke: 2., radius: 6.25, logo: 7. };
/// 28px, 3px stroke (a 25px track inset 1.5px), a 16px logo.
pub(super) const LARGE: RingSize = RingSize { size: 28., stroke: 3., radius: 11., logo: 16. };

/// A ring `used` full (0..=1) in `color`, or spinning since `spin` (when
/// motion is allowed) while compacting, around the provider `logo` drawn in
/// the pill's text colour.
pub(super) fn ring(
    geometry: RingSize,
    used: f32,
    color: Hsla,
    t: &Tokens,
    spin: Option<Instant>,
    logo: Option<&'static str>,
) -> impl IntoElement {
    let track = t.line_number.opacity(0.6);
    let RingSize { size, stroke, radius, logo: logo_size } = geometry;
    let arcs = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            );
            paint_arc(window, center, radius, stroke, 0., 1., track, false);
            match spin {
                Some(since) => {
                    let turns = since.elapsed().as_secs_f32() / SPIN_PERIOD;
                    paint_arc(window, center, radius, stroke, turns.fract(), SPIN_ARC, color, true);
                    window.request_animation_frame();
                }
                None if used > 0. => paint_arc(window, center, radius, stroke, 0., used.min(1.), color, true),
                None => {}
            }
        },
    )
    .absolute()
    .size_full();
    div()
        .flex_none()
        .relative()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(arcs)
        .when_some(logo, |this, logo| {
            this.child(svg().path(logo).size(px(logo_size)).text_color(t.text_secondary))
        })
}

/// The point at `turn` (0..1, clockwise from 12 o'clock) on the circle.
fn on_circle(center: Point<Pixels>, radius: f32, turn: f32) -> Point<Pixels> {
    let angle = turn * TAU;
    point(center.x + px(radius * angle.sin()), center.y - px(radius * angle.cos()))
}

/// Stroke `sweep` of the circle (0..=1) starting at `start`, with round
/// caps when `caps`.
#[allow(clippy::too_many_arguments)]
fn paint_arc(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    stroke: f32,
    start: f32,
    sweep: f32,
    color: Hsla,
    caps: bool,
) {
    let radii = point(px(radius), px(radius));
    let mut path = PathBuilder::stroke(px(stroke));
    path.move_to(on_circle(center, radius, start));
    if sweep >= 0.999 {
        // A full circle: two half arcs (one arc can't end where it starts).
        path.arc_to(radii, px(0.), false, true, on_circle(center, radius, start + 0.5));
        path.arc_to(radii, px(0.), false, true, on_circle(center, radius, start + 1.));
    } else {
        path.arc_to(radii, px(0.), sweep > 0.5, true, on_circle(center, radius, start + sweep));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
    if caps && sweep < 0.999 {
        for turn in [start, start + sweep] {
            paint_dot(window, on_circle(center, radius, turn), stroke / 2., color);
        }
    }
}

/// A filled dot: the round cap at an arc's end.
fn paint_dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Hsla) {
    let radii = point(px(radius), px(radius));
    let top = point(center.x, center.y - px(radius));
    let bottom = point(center.x, center.y + px(radius));
    let mut dot = PathBuilder::fill();
    dot.move_to(top);
    dot.arc_to(radii, px(0.), false, true, bottom);
    dot.arc_to(radii, px(0.), false, true, top);
    dot.close();
    if let Ok(path) = dot.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings its own `test` attribute.
    use gpui_kit::{point, px};

    use super::{Fill, fill, fill_color, format_tokens, on_circle, percent};
    use crate::theme::Tokens;

    #[test]
    fn colours_by_threshold() {
        assert_eq!(fill(0.), Fill::Room);
        assert_eq!(fill(0.04), Fill::Room);
        assert_eq!(fill(0.5999), Fill::Room);
        assert_eq!(fill(0.60), Fill::Filling);
        assert_eq!(fill(0.72), Fill::Filling);
        assert_eq!(fill(0.8499), Fill::Filling);
        assert_eq!(fill(0.85), Fill::Full);
        assert_eq!(fill(0.91), Fill::Full);
        assert_eq!(fill(1.2), Fill::Full);
        let t = Tokens::dusk();
        assert_eq!(fill_color(Fill::Room, &t), t.accent);
        assert_eq!(fill_color(Fill::Filling, &t), t.git_modified);
        assert_eq!(fill_color(Fill::Full, &t), t.git_deleted);
    }

    #[test]
    fn formats_tokens_and_percent() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(18_200), "18k");
        assert_eq!(format_tokens(418_000), "418k");
        assert_eq!(format_tokens(999_700), "1M");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens(1_200_000), "1.2M");
        assert_eq!(percent(0.42), 42);
        assert_eq!(percent(0.905), 91);
        assert_eq!(percent(1.5), 100);
    }

    #[test]
    fn arcs_start_at_twelve_and_run_clockwise() {
        let center = point(px(7.), px(7.));
        let top = on_circle(center, 5., 0.);
        assert!((top.x.as_f32() - 7.).abs() < 1e-4 && (top.y.as_f32() - 2.).abs() < 1e-4);
        // A quarter turn clockwise is 3 o'clock (y grows downward).
        let right = on_circle(center, 5., 0.25);
        assert!((right.x.as_f32() - 12.).abs() < 1e-4 && (right.y.as_f32() - 7.).abs() < 1e-4);
    }
}
