//! An agent's avatar in the desktop dock: its logo inside a progress ring
//! (the frames' `ra/*` ellipses: a track and an arc from 12 o'clock,
//! `inner: 0.86`), in its status colour. Progress that isn't known spins a
//! short arc while the agent works (a still quarter under reduced motion),
//! in steps with the spinners: a frame for it redraws the whole window.

use std::{f32::consts::TAU, time::Instant};

use gpui_kit::{component::spinner, *};

/// The ring's thickness as a fraction of its radius (the frame's `inner`
/// is 0.86 of the outer radius).
const THICKNESS: f32 = 0.14;
/// The arc an unknown progress spins, as a fraction of the circle.
const SPIN_ARC: f32 = 0.25;
/// One turn of that arc, in seconds.
const SPIN_PERIOD: f32 = 1.6;

/// What the arc shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sweep {
    /// This much of the circle (0..=1).
    Fraction(f32),
    /// Unknown progress while working, spinning since the given instant.
    Spin(Instant),
    /// Unknown progress, drawn still.
    Still,
}

/// A ring `size` across: the track in `track`, the arc in `color`.
pub fn ring(size: Pixels, arc: Sweep, color: Hsla, track: Hsla) -> impl IntoElement {
    let outer = f32::from(size) / 2.;
    let stroke = outer * THICKNESS;
    let radius = outer - stroke / 2.;
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            let center = point(
                bounds.origin.x + bounds.size.width / 2.,
                bounds.origin.y + bounds.size.height / 2.,
            );
            paint_arc(window, center, radius, stroke, 0., 1., track);
            match arc {
                Sweep::Fraction(fraction) if fraction > 0. => {
                    paint_arc(window, center, radius, stroke, 0., fraction.min(1.), color)
                }
                Sweep::Fraction(_) => {}
                Sweep::Spin(since) => {
                    let step = spinner::step_time(window, cx);
                    let turns = step.saturating_duration_since(since).as_secs_f32() / SPIN_PERIOD;
                    paint_arc(window, center, radius, stroke, turns.fract(), SPIN_ARC, color);
                }
                Sweep::Still => paint_arc(window, center, radius, stroke, 0., SPIN_ARC, color),
            }
        },
    )
    .absolute()
    .inset_0()
}

/// The point at `turn` (0..1, clockwise from 12 o'clock) on the circle.
fn on_circle(center: Point<Pixels>, radius: f32, turn: f32) -> Point<Pixels> {
    let angle = turn * TAU;
    point(center.x + px(radius * angle.sin()), center.y - px(radius * angle.cos()))
}

/// Stroke `sweep` of the circle (0..=1) starting at `start`, butt-ended as
/// the frame's arcs are.
fn paint_arc(window: &mut Window, center: Point<Pixels>, radius: f32, stroke: f32, start: f32, sweep: f32, color: Hsla) {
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
}
