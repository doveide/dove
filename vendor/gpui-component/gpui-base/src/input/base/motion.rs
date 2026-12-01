//! dove patch (input motion): the caret glide, smooth scrolling and the
//! typing fade of every input and editor, each switched by [`InputMotion`].
//!
//! Everything here is sampled from the time of the frame, so it runs the
//! same at any frame rate, and stops asking for frames once it has settled.

use gpui::{App, Bounds, Global, Hsla, Pixels, Point, point, px};
use smallvec::SmallVec;
use std::{ops::Range, time::Duration};
use web_time::Instant;

/// Which input animations run.
///
/// Install it as a global; inputs read it on every frame, so a change takes
/// effect on the next one. A switched off animation is instant.
///
/// ```
/// use gpui_base::input::InputMotion;
///
/// let motion = InputMotion { smooth_scroll: false, ..InputMotion::default() };
/// assert!(motion.smooth_caret && motion.typing_animation);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InputMotion {
    /// The caret glides to where it moves, and blinks by fading.
    pub smooth_caret: bool,
    /// The mouse wheel, and scrolls that reveal the caret, animate.
    pub smooth_scroll: bool,
    /// Typed characters fade and rise in.
    pub typing_animation: bool,
}

impl Default for InputMotion {
    fn default() -> Self {
        Self {
            smooth_caret: true,
            smooth_scroll: true,
            typing_animation: true,
        }
    }
}

impl Global for InputMotion {}

impl InputMotion {
    const STILL: Self = Self {
        smooth_caret: false,
        smooth_scroll: false,
        typing_animation: false,
    };

    /// The installed motion, or the default without one. Under GPUI's test
    /// scheduler, which delivers no frames by itself, a missing global means
    /// no motion, so tests see every scroll and caret move at once.
    pub(crate) fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_else(|| {
            let under_test = cx
                .background_executor()
                .scheduler_executor()
                .scheduler()
                .as_test()
                .is_some();
            if under_test {
                Self::STILL
            } else {
                Self::default()
            }
        })
    }
}

/// A caret moving further than this many rows jumps.
const CARET_JUMP_ROWS: f32 = 40.;
/// How long a glide takes: this, plus `CARET_MS_PER_ROW` for every row of
/// distance, at most `CARET_MAX_MS`. A character takes about 75 ms, a line
/// about 80 ms, a click six lines away the full 160 ms.
const CARET_BASE_MS: f32 = 70.;
const CARET_MS_PER_ROW: f32 = 12.;
const CARET_MAX_MS: f32 = 160.;
/// The spring is stiffened so that, by the end of its glide, it is within
/// this many pixels of its place, where it lands.
const CARET_LANDING: f32 = 0.25;
/// Below this distance (px) and speed (px/s) the caret is at rest.
const CARET_REST_DISTANCE: f32 = 0.2;
const CARET_REST_SPEED: f32 = 12.;

/// Where the caret is painted while it glides to its place.
///
/// Positions are relative to the text, without the input's scroll, so
/// scrolling moves the caret with the text instead of starting a glide.
///
/// Keys, typing and clicks glide. The caret jumps when it moves more than
/// [`CARET_JUMP_ROWS`], when where it was is out of the view it is going to
/// show, and while a drag selection follows the pointer; a caret appearing
/// (a click in another input focuses this one) starts where it belongs.
#[derive(Default)]
pub(crate) struct CaretMotion {
    /// Where the caret belongs, as of the last frame.
    target: Option<Point<Pixels>>,
    /// Offset from `target` and velocity at `since`, while moving.
    displacement: Point<f32>,
    velocity: Point<f32>,
    since: Option<Instant>,
    /// The glide's stiffness (rad/s) and length (s).
    omega: f32,
    duration: f32,
    /// A drag selection moved the caret since the last frame.
    dragged: bool,
}

impl CaretMotion {
    /// The next caret move follows a dragging pointer, so it does not lag.
    pub(crate) fn pointer_dragged(&mut self) {
        self.dragged = true;
    }

    /// Forget the caret, so it next appears where it belongs.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    /// Where to paint a caret that belongs at `target`, and whether it
    /// still moves. `view` is the part of the text, in the same coordinates,
    /// that the input shows once its scroll settles.
    pub(crate) fn step(
        &mut self,
        target: Point<Pixels>,
        line_height: Pixels,
        view: Bounds<Pixels>,
        now: Instant,
    ) -> (Point<Pixels>, bool) {
        let dragged = std::mem::take(&mut self.dragged);
        let Some(previous) = self.target.replace(target) else {
            return (target, false);
        };
        if previous != target {
            let (shown, velocity) = self.sample(previous, now);
            let gap = shown - target;
            let line = line_height.as_f32().max(1.);
            let distance = gap.x.as_f32().hypot(gap.y.as_f32());
            let out_of_view = shown.y + line_height <= view.top()
                || shown.y >= view.bottom()
                || shown.x < view.left()
                || shown.x > view.right();
            if dragged || out_of_view || gap.y.abs().as_f32() / line > CARET_JUMP_ROWS {
                self.since = None;
                return (target, false);
            }
            let rows = distance / line;
            self.duration = (CARET_BASE_MS + CARET_MS_PER_ROW * rows).min(CARET_MAX_MS) / 1000.;
            self.omega = landing_exponent(distance) / self.duration;
            self.displacement = point(gap.x.as_f32(), gap.y.as_f32());
            self.velocity = velocity;
            self.since = Some(now);
        }
        let Some(since) = self.since else {
            return (target, false);
        };
        let (shown, velocity) = self.sample(target, now);
        let gap = shown - target;
        let resting = now.saturating_duration_since(since).as_secs_f32() >= self.duration
            || (gap.x.abs().as_f32() < CARET_REST_DISTANCE
                && gap.y.abs().as_f32() < CARET_REST_DISTANCE
                && velocity.x.abs() < CARET_REST_SPEED
                && velocity.y.abs() < CARET_REST_SPEED);
        if resting {
            self.since = None;
            (target, false)
        } else {
            (shown, true)
        }
    }

    /// Position and velocity at `now` of a caret gliding to `target`.
    fn sample(&self, target: Point<Pixels>, now: Instant) -> (Point<Pixels>, Point<f32>) {
        let Some(since) = self.since else {
            return (target, Point::default());
        };
        let t = now.saturating_duration_since(since).as_secs_f32();
        let omega = self.omega;
        let decay = (-omega * t).exp();
        // x(t) = (d + (v + ωd)t)e^(-ωt), the critically damped solution.
        let axis = |d: f32, v: f32| {
            let b = v + omega * d;
            ((d + b * t) * decay, (v - omega * b * t) * decay)
        };
        let (dx, vx) = axis(self.displacement.x, self.velocity.x);
        let (dy, vy) = axis(self.displacement.y, self.velocity.y);
        (point(target.x + px(dx), target.y + px(dy)), point(vx, vy))
    }
}

/// The `ωt` at which a critically damped spring released `distance` pixels
/// away has come within [`CARET_LANDING`] of rest: the root of
/// `(1 + x)e^(-x) = CARET_LANDING / distance`. Longer glides stiffen, so
/// every glide lands within a fraction of a pixel when its time is up.
fn landing_exponent(distance: f32) -> f32 {
    let ratio = (distance / CARET_LANDING).max(1.5);
    let mut x = ratio.ln();
    for _ in 0..4 {
        x = ratio.ln() + (1. + x).ln();
    }
    x
}

/// How long a scroll animation runs.
const SCROLL_DURATION: Duration = Duration::from_millis(120);

/// An animated scroll offset, eased out toward its target.
///
/// The scroll handle holds the offset shown; this holds where it is going.
/// A new target restarts the ease from the offset shown, so wheel notches
/// that arrive mid-flight add up.
#[derive(Default)]
pub(crate) struct ScrollTween {
    from: Point<Pixels>,
    to: Point<Pixels>,
    /// The offset this last showed, to notice anything else moving it.
    shown: Point<Pixels>,
    since: Option<Instant>,
}

impl ScrollTween {
    /// Where the running animation lands.
    pub(crate) fn target(&self) -> Option<Point<Pixels>> {
        self.since.map(|_| self.to)
    }

    pub(crate) fn is_active(&self) -> bool {
        self.since.is_some()
    }

    /// Animate from `shown`, the offset on screen, to `target`.
    pub(crate) fn retarget(&mut self, shown: Point<Pixels>, target: Point<Pixels>, now: Instant) {
        if shown == target {
            self.since = None;
            return;
        }
        self.from = shown;
        self.to = target;
        self.shown = shown;
        self.since = Some(now);
    }

    pub(crate) fn cancel(&mut self) {
        self.since = None;
    }

    /// The offset to show at `now`, given the scroll handle shows `current`.
    /// `None` when nothing animates, or something else moved the scroll (a
    /// scrollbar drag, a touchpad), which ends the animation.
    pub(crate) fn step(&mut self, current: Point<Pixels>, now: Instant) -> Option<Point<Pixels>> {
        let since = self.since?;
        if current != self.shown {
            self.since = None;
            return None;
        }
        let t = now.saturating_duration_since(since).as_secs_f32() / SCROLL_DURATION.as_secs_f32();
        let offset = if t >= 1. {
            self.since = None;
            self.to
        } else {
            let eased = 1. - (1. - t).powi(3);
            self.from + (self.to - self.from) * eased
        };
        self.shown = offset;
        Some(offset)
    }
}

/// How long a typed character takes to fade and rise in.
const TYPING_DURATION: Duration = Duration::from_millis(90);
/// How far below its place a typed character starts.
pub(crate) const TYPING_RISE: Pixels = px(2.);
/// Characters typed at once, at most, for one keystroke to animate.
const TYPING_MAX_CHARS: usize = 4;
/// Keystrokes animating at once, at most.
const TYPING_MAX_RUNS: usize = 8;

/// The characters typed in the last moment, still fading in.
#[derive(Default)]
pub(crate) struct TypedGlyphs {
    /// The document revision these ranges describe.
    revision: u64,
    ranges: SmallVec<[(Range<usize>, Instant); 4]>,
}

impl TypedGlyphs {
    /// Whether `text` inserted by one keystroke animates.
    pub(crate) fn animates(text: &str) -> bool {
        !text.is_empty()
            && !text.contains(['\n', '\r'])
            && text.chars().count() <= TYPING_MAX_CHARS
    }

    /// Note `replaced` typed over by `len` bytes, an edit that took the
    /// document from revision `before` to `after`. Earlier keystrokes keep
    /// animating only when nothing else edited in between.
    pub(crate) fn typed(
        &mut self,
        replaced: Range<usize>,
        len: usize,
        before: u64,
        after: u64,
        now: Instant,
    ) {
        if self.revision != before {
            self.ranges.clear();
        }
        self.ranges.retain(|(range, since)| {
            now.saturating_duration_since(*since) < TYPING_DURATION
                && (range.end <= replaced.start || range.start >= replaced.end)
        });
        for (range, _) in &mut self.ranges {
            if range.start >= replaced.end {
                range.start = range.start - replaced.len() + len;
                range.end = range.end - replaced.len() + len;
            }
        }
        if self.ranges.len() >= TYPING_MAX_RUNS {
            self.ranges.remove(0);
        }
        self.ranges
            .push((replaced.start..replaced.start + len, now));
        self.revision = after;
    }

    /// The animating ranges of a document at `revision` and `len` bytes, by
    /// start, each with its eased progress.
    pub(crate) fn live(
        &self,
        revision: u64,
        len: usize,
        now: Instant,
    ) -> SmallVec<[(Range<usize>, f32); 4]> {
        let mut live = SmallVec::new();
        if self.revision != revision {
            return live;
        }
        for (range, since) in &self.ranges {
            let t = now.saturating_duration_since(*since).as_secs_f32()
                / TYPING_DURATION.as_secs_f32();
            if t < 1. && range.end <= len {
                live.push((range.clone(), 1. - (1. - t).powi(3)));
            }
        }
        live.sort_by_key(|entry| entry.0.start);
        live
    }
}

/// A typed range painted on its own while it rises in.
pub(crate) struct RisingGlyphs {
    /// Byte range in the document.
    pub(crate) range: Range<usize>,
    pub(crate) color: Hsla,
    /// How far below its place it is painted.
    pub(crate) drop: Pixels,
}

/// What a frame does with the editor's scroll animation, decided while the
/// carets are laid out.
pub(crate) enum ScrollFollow {
    /// Show the laid out offset at once; any animation ends.
    Jump,
    /// Keep showing the animated offset.
    Keep,
    /// Animate from the offset shown to this one.
    Glide(Point<Pixels>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn view() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(800.), px(2000.)))
    }

    #[test]
    fn caret_settles_at_its_target() {
        let mut motion = CaretMotion::default();
        let start = Instant::now();
        let line = px(20.);
        let origin = point(px(0.), px(0.));
        assert_eq!(motion.step(origin, line, view(), start), (origin, false));
        let target = point(px(8.), px(0.));
        let (shown, moving) = motion.step(target, line, view(), start);
        assert!(moving);
        assert_eq!(shown, origin);
        let later = start + Duration::from_millis(40);
        let (shown, moving) = motion.step(target, line, view(), later);
        assert!(moving && shown.x > px(0.) && shown.x < target.x);
        let later = start + Duration::from_millis(200);
        assert_eq!(motion.step(target, line, view(), later), (target, false));
    }

    #[test]
    fn a_click_lines_away_glides_within_the_cap() {
        let mut motion = CaretMotion::default();
        let start = Instant::now();
        let line = px(20.);
        motion.step(point(px(40.), px(122. * 20.)), line, view(), start);
        let target = point(px(40.), px(128. * 20.));
        let view = Bounds::new(point(px(0.), px(2000.)), size(px(800.), px(1000.)));
        assert!(motion.step(target, line, view, start).1);
        let later = start + Duration::from_millis(100);
        let (shown, moving) = motion.step(target, line, view, later);
        assert!(moving && shown.y > px(122. * 20.) && shown.y < target.y);
        let capped = start + Duration::from_millis(161);
        assert_eq!(motion.step(target, line, view, capped), (target, false));
    }

    #[test]
    fn caret_jumps_far_out_of_view_and_while_dragged() {
        let start = Instant::now();
        let line = px(20.);
        let origin = point(px(0.), px(0.));

        let mut motion = CaretMotion::default();
        motion.step(origin, line, view(), start);
        let target = point(px(0.), px(41. * 20.));
        assert_eq!(motion.step(target, line, view(), start), (target, false));

        let mut motion = CaretMotion::default();
        motion.step(origin, line, view(), start);
        let scrolled = Bounds::new(point(px(0.), px(600.)), size(px(800.), px(400.)));
        let target = point(px(0.), px(700.));
        assert_eq!(motion.step(target, line, scrolled, start), (target, false));

        let mut motion = CaretMotion::default();
        motion.step(origin, line, view(), start);
        motion.pointer_dragged();
        let target = point(px(0.), px(60.));
        assert_eq!(motion.step(target, line, view(), start), (target, false));
    }

    #[test]
    fn scroll_tween_adds_up_and_yields_to_others() {
        let mut tween = ScrollTween::default();
        let start = Instant::now();
        let zero = point(px(0.), px(0.));
        tween.retarget(zero, point(px(0.), px(-100.)), start);
        let mid = tween.step(zero, start + Duration::from_millis(60)).unwrap();
        assert!(mid.y < px(0.) && mid.y > px(-100.));
        assert_eq!(tween.step(mid, start + Duration::from_millis(500)), Some(point(px(0.), px(-100.))));
        assert!(!tween.is_active());

        tween.retarget(zero, point(px(0.), px(-100.)), start);
        assert_eq!(tween.step(point(px(0.), px(-7.)), start), None);
        assert!(!tween.is_active());
    }

    #[test]
    fn typed_glyphs_follow_the_text() {
        let mut typed = TypedGlyphs::default();
        let start = Instant::now();
        typed.typed(3..3, 1, 0, 1, start);
        typed.typed(4..4, 1, 1, 2, start);
        let live = typed.live(2, 10, start + Duration::from_millis(10));
        assert_eq!(live.len(), 2);
        assert_eq!(live[1].0, 4..5);
        assert!(typed.live(3, 10, start).is_empty());
        assert!(typed.live(2, 10, start + Duration::from_millis(200)).is_empty());
    }
}
