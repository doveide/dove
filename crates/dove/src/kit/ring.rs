//! Progress rings: how full a task's context is (the 12px ring on a card,
//! the 16px one in the composer). A faint track and an arc that fills
//! clockwise from 12 o'clock.

use std::f32::consts::TAU;

use gpui_kit::*;

use crate::theme::Tokens;

/// A `size`px ring with a `stroke`px line, `used` full (0..=1) in `color`.
pub fn ring(size: f32, stroke: f32, used: f32, color: Hsla, t: &Tokens) -> Div {
    let track = t.veil(0x1a);
    let radius = (size - stroke) / 2. - 0.5;
    let arcs = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            );
            paint_arc(window, center, radius, stroke, 0., 1., track, false);
            if used > 0. {
                paint_arc(window, center, radius, stroke, 0., used.min(1.), color, false);
            }
        },
    )
    .absolute()
    .size_full();
    div().flex_none().relative().size(px(size)).child(arcs)
}

/// The point at `turn` (0..1, clockwise from 12 o'clock) on the circle.
fn on_circle(center: Point<Pixels>, radius: f32, turn: f32) -> Point<Pixels> {
    let angle = turn * TAU;
    point(center.x + px(radius * angle.sin()), center.y - px(radius * angle.cos()))
}

/// Stroke `sweep` of the circle (0..=1) starting at `start`, with round
/// caps when `caps`.
#[allow(clippy::too_many_arguments)] // The arc's geometry and look, each needed.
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
