//! dove patch: eased mouse-wheel scrolling.
//!
//! Discrete wheel ticks ([`ScrollDelta::Lines`](crate::ScrollDelta::Lines))
//! glide to their target instead of jumping a whole step at once. Precise
//! pixel deltas (touchpads, touch pans and their momentum) are already smooth
//! and keep being applied directly.

use std::time::Duration;

use scheduler::Instant;

use crate::{App, Global, Pixels, Point};

/// How scroll containers respond to discrete mouse-wheel input.
///
/// Read by overflow-scrolling divs, [`uniform_list`](crate::uniform_list) and
/// [`list`](crate::list). Without the global, wheel scrolling is smooth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollMotion {
    /// Ease mouse-wheel ticks toward their target instead of jumping.
    pub smooth: bool,
}

impl Default for ScrollMotion {
    fn default() -> Self {
        Self { smooth: true }
    }
}

impl Global for ScrollMotion {}

impl ScrollMotion {
    /// Whether wheel scrolling should be eased for this app.
    pub(crate) fn is_smooth(cx: &App) -> bool {
        cx.try_global::<ScrollMotion>()
            .is_none_or(|motion| motion.smooth)
    }
}

/// Time a wheel tick takes to reach its target.
const WHEEL_SCROLL_DURATION: Duration = Duration::from_millis(120);

/// An in-flight eased scroll toward an accumulated wheel target, expressed as
/// travel relative to where the current leg started so it works for pixel
/// offsets and item-anchored lists alike.
///
/// Each tick starts a new leg from the current position toward the old
/// target plus the tick, so quick repeated ticks add up instead of
/// restarting from scratch.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WheelScroll {
    /// Total travel of the current leg.
    travel: Point<Pixels>,
    /// Portion of `travel` already handed out by [`Self::step`].
    applied: Point<Pixels>,
    /// When the current leg started; `None` at rest.
    started_at: Option<Instant>,
}

impl WheelScroll {
    pub(crate) fn is_active(&self) -> bool {
        self.started_at.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        *self = Self::default();
    }

    /// Adds a wheel tick to the target and starts a new leg from the current
    /// position. The total remaining travel is clamped component-wise to
    /// `min..=max` (the room left before the scroll bounds), so overshooting
    /// ticks don't bank distance that would swallow a reversal.
    ///
    /// Returns whether there is anywhere to go.
    pub(crate) fn push(
        &mut self,
        delta: Point<Pixels>,
        min: Point<Pixels>,
        max: Point<Pixels>,
        now: Instant,
    ) -> bool {
        let remaining = if self.is_active() {
            self.travel - self.applied
        } else {
            Point::default()
        };
        let travel = remaining + delta;
        let travel = Point::new(
            travel.x.clamp(min.x.min(Pixels::ZERO), max.x.max(Pixels::ZERO)),
            travel.y.clamp(min.y.min(Pixels::ZERO), max.y.max(Pixels::ZERO)),
        );
        if travel == Point::default() {
            self.cancel();
            return false;
        }
        self.travel = travel;
        self.applied = Point::default();
        self.started_at = Some(now);
        true
    }

    /// Returns the distance to move by now, settling once the leg is done.
    pub(crate) fn step(&mut self, now: Instant) -> Point<Pixels> {
        let Some(started_at) = self.started_at else {
            return Point::default();
        };
        let t = now.saturating_duration_since(started_at).as_secs_f32()
            / WHEEL_SCROLL_DURATION.as_secs_f32();
        let reached = if t >= 1. {
            self.started_at = None;
            self.travel
        } else {
            // Cubic ease-out: quick to respond, gentle to land.
            let progress = 1. - (1. - t).powi(3);
            self.travel * progress
        };
        let step = reached - self.applied;
        self.applied = reached;
        step
    }

    /// The travel covered since the current leg started (all of it once
    /// settled), for callers that position absolutely from the leg's origin
    /// so the landing is exact.
    pub(crate) fn covered(&self) -> Point<Pixels> {
        self.applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, px};

    fn room() -> (Point<Pixels>, Point<Pixels>) {
        (point(px(-1000.), px(-1000.)), point(px(1000.), px(1000.)))
    }

    fn assert_near(actual: Point<Pixels>, expected: Point<Pixels>) {
        let error = actual - expected;
        assert!(
            error.x.abs() < px(0.001) && error.y.abs() < px(0.001),
            "{actual:?} != {expected:?}"
        );
    }

    #[test]
    fn wheel_scroll_lands_on_target() {
        let (min, max) = room();
        let start = Instant::now();
        let mut wheel = WheelScroll::default();
        assert!(wheel.push(point(px(0.), px(-60.)), min, max, start));
        let mut total = Point::<Pixels>::default();
        for ms in [8u64, 16, 40, 90, 200] {
            total += wheel.step(start + Duration::from_millis(ms));
        }
        assert!(!wheel.is_active());
        assert_near(total, point(px(0.), px(-60.)));
    }

    #[test]
    fn repeated_ticks_accumulate() {
        let (min, max) = room();
        let start = Instant::now();
        let mut wheel = WheelScroll::default();
        wheel.push(point(px(0.), px(-60.)), min, max, start);
        let mut total = wheel.step(start + Duration::from_millis(30));
        wheel.push(
            point(px(0.), px(-60.)),
            min,
            max,
            start + Duration::from_millis(30),
        );
        total += wheel.step(start + Duration::from_millis(500));
        assert_near(total, point(px(0.), px(-120.)));
    }

    #[test]
    fn travel_is_clamped_to_room() {
        let start = Instant::now();
        let mut wheel = WheelScroll::default();
        let min = point(px(0.), px(-30.));
        let max = point(px(0.), px(0.));
        wheel.push(point(px(0.), px(-60.)), min, max, start);
        wheel.push(point(px(0.), px(-60.)), min, max, start);
        assert_eq!(
            wheel.step(start + Duration::from_secs(1)),
            point(px(0.), px(-30.))
        );
        assert!(!wheel.push(point(px(0.), px(-60.)), max, max, start));
        assert!(!wheel.is_active());
    }
}
