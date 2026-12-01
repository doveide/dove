//! Zoom and pan math shared by the views that show something larger than
//! themselves at a scale: the image view (`panes/image_view.rs`) and the
//! Flock flow canvas (`flow_editor`). Pure: logical pixels in, logical
//! pixels out.

use gpui_kit::{Point, Size, point};

/// How much a pixel of Ctrl+wheel zooms (a notch of three lines is ~1.2×).
pub(crate) const WHEEL_ZOOM: f32 = 0.003;

/// The scale that fits `natural` (the content at 100%) in `view` with
/// `margin` around it (none when the view is too small for it), within
/// `min..=max`.
pub(crate) fn fit_scale(view: Size<f32>, natural: Size<f32>, margin: f32, min: f32, max: f32) -> f32 {
    if natural.width <= 0. || natural.height <= 0. {
        return max.min(1.);
    }
    // A view too small for a margin uses all of itself.
    let margin = if view.width > 4. * margin && view.height > 4. * margin { margin } else { 0. };
    let width = (view.width - 2. * margin).max(1.);
    let height = (view.height - 2. * margin).max(1.);
    (width / natural.width).min(height / natural.height).clamp(min, max)
}

/// The next of `steps` (ascending) above (`up`) or below `scale`; past the
/// ends, the end.
pub(crate) fn step_scale(scale: f32, up: bool, steps: &[f32]) -> f32 {
    // A scale within 1% of a step counts as that step.
    let next = if up {
        steps.iter().copied().find(|step| *step > scale * 1.01)
    } else {
        steps.iter().rev().copied().find(|step| *step < scale / 1.01)
    };
    let end = if up { steps.last() } else { steps.first() };
    next.or(end.copied()).unwrap_or(scale)
}

/// The scale after a Ctrl+wheel turn of `dy` pixels (up zooms in).
pub(crate) fn wheel_scale(scale: f32, dy: f32) -> f32 {
    scale * (dy * WHEEL_ZOOM).exp()
}

/// The pan that keeps the content point under `anchor` there while the
/// scale goes from `old` to `new`. `pan` and `anchor` are measured from the
/// same reference point of the view (its centre for the image view, its top
/// left for the flow canvas).
pub(crate) fn pan_for_zoom(pan: Point<f32>, anchor: Point<f32>, old: f32, new: f32) -> Point<f32> {
    let ratio = new / old;
    point(anchor.x - (anchor.x - pan.x) * ratio, anchor.y - (anchor.y - pan.y) * ratio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::size;
    use std::prelude::rust_2024::test;

    const STEPS: [f32; 5] = [0.25, 0.5, 1., 1.5, 2.];

    #[test]
    fn fit_keeps_a_margin_and_stays_in_range() {
        // Smaller than the view: the max (100%).
        assert_eq!(fit_scale(size(800., 600.), size(200., 100.), 16., 0.02, 1.), 1.);
        // Wider than the view: the width decides, inside the margins.
        assert_eq!(fit_scale(size(832., 600.), size(1600., 400.), 16., 0.02, 1.), 0.5);
        // Taller: the height.
        assert_eq!(fit_scale(size(800., 432.), size(400., 1600.), 16., 0.02, 1.), 0.25);
        // Too small a view for a margin uses all of it.
        assert_eq!(fit_scale(size(40., 40.), size(80., 80.), 16., 0.02, 1.), 0.5);
        // Never below the smallest zoom.
        assert_eq!(fit_scale(size(100., 100.), size(1_000_000., 10.), 16., 0.02, 1.), 0.02);
    }

    #[test]
    fn steps_go_to_the_next_stop() {
        assert_eq!(step_scale(1., true, &STEPS), 1.5);
        assert_eq!(step_scale(1., false, &STEPS), 0.5);
        assert_eq!(step_scale(0.6, true, &STEPS), 1.);
        assert_eq!(step_scale(0.6, false, &STEPS), 0.5);
        // Within a hair of a stop counts as at it.
        assert_eq!(step_scale(0.995, true, &STEPS), 1.5);
        assert_eq!(step_scale(2., true, &STEPS), 2.);
        assert_eq!(step_scale(0.25, false, &STEPS), 0.25);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_pointer() {
        // The content point under the anchor, before and after.
        let under = |pan: Point<f32>, anchor: Point<f32>, scale: f32| {
            point((anchor.x - pan.x) / scale, (anchor.y - pan.y) / scale)
        };
        let (pan, anchor) = (point(30., -12.), point(-100., 80.));
        let after = pan_for_zoom(pan, anchor, 0.5, 2.);
        let (a, b) = (under(pan, anchor, 0.5), under(after, anchor, 2.));
        assert!((a.x - b.x).abs() < 1e-3 && (a.y - b.y).abs() < 1e-3);
        // Around the reference point, the pan just scales.
        assert_eq!(pan_for_zoom(point(10., 20.), point(0., 0.), 1., 3.), point(30., 60.));
    }

    #[test]
    fn a_wheel_notch_zooms_about_a_fifth() {
        let up = wheel_scale(1., 60.);
        assert!((up - 1.197).abs() < 0.01, "{up}");
        assert!((wheel_scale(up, -60.) - 1.).abs() < 1e-5);
    }
}
