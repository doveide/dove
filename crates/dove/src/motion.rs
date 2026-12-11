//! Motion: the user's pace setting, durations and springs scaled by it, row
//! staggering, and a FLIP helper for animating list reorders.
//!
//! Everything here honours `cx.reduce_motion()`: durations collapse to zero
//! and FLIP offsets are dropped, so elements jump straight to their end state.

use std::{cell::RefCell, collections::HashMap, f32::consts::FRAC_PI_2, rc::Rc, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::*;
use serde::{Deserialize, Serialize};

/// How fast interface motion runs. Stored in settings and installed as a
/// global at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Pace {
    /// Slower, softer motion (durations ×1.4).
    Calm,
    /// The designed timings.
    #[default]
    Balanced,
    /// Near-instant motion (durations capped at 80 ms).
    Fast,
}

impl Global for Pace {}

/// The current pace, `Balanced` until [`set_pace`] runs.
///
/// ```ignore
/// if motion::pace(cx) == Pace::Fast { /* skip the decorative fade */ }
/// ```
pub fn pace(cx: &App) -> Pace {
    cx.try_global::<Pace>().copied().unwrap_or_default()
}

/// Install `pace` and redraw every window.
///
/// ```ignore
/// motion::set_pace(settings.pace, cx);
/// ```
pub fn set_pace(pace: Pace, cx: &mut App) {
    cx.set_global(pace);
    cx.refresh_windows();
}

/// Install the pace Settings › Appearance › Pace stores.
pub fn apply_pace(cx: &mut App) {
    set_pace(crate::settings::store::get("appearance.pace", None), cx);
}

/// Install the caret, scroll and typing motion switches Settings ›
/// Appearance › Motion stores, as the globals inputs, editors and
/// scrollables read, and redraw every window. Under the lean look
/// (`crate::lean`) all of them are off, and so is every animation under
/// Accessibility › Less motion (no sliding panels or moving wires), as
/// when the system asks for less motion.
pub fn apply_motion(cx: &mut App) {
    use crate::settings::store::get;
    // What the system (or the lean look) asked for before any setting.
    if !cx.has_global::<SystemMotion>() {
        let reduced = cx.reduce_motion();
        cx.set_global(SystemMotion { reduced });
    }
    let less = get::<bool>("appearance.less_motion", None);
    let reduced = cx.global::<SystemMotion>().reduced || crate::lean::is_on(cx) || less;
    cx.set_reduce_motion(reduced);
    let moving = !crate::lean::is_on(cx) && !less;
    let smooth_scroll = moving && get::<bool>("appearance.smooth_scroll", None);
    cx.set_global(gpui_kit::base::input::InputMotion {
        smooth_caret: moving && get::<bool>("appearance.smooth_caret", None),
        smooth_scroll,
        typing_animation: moving && get::<bool>("appearance.typing_animation", None),
    });
    cx.set_global(ScrollMotion { smooth: smooth_scroll });
    cx.refresh_windows();
}

/// Whether motion was reduced at launch, before Less motion applied.
struct SystemMotion {
    reduced: bool,
}

impl Global for SystemMotion {}

/// Upper bound of every duration at [`Pace::Fast`].
const FAST_CAP: Duration = Duration::from_millis(80);
/// Delay between consecutive rows of a staggered entrance at `Balanced`.
const STAGGER_STEP: Duration = Duration::from_millis(20);
/// Rows after this one enter together with it.
const STAGGER_MAX_ROWS: usize = 8;

/// `base` scaled by the pace; zero when the system asks for reduced motion.
///
/// ```ignore
/// div().with_animation(
///     "toast-in",
///     Animation::new(motion::duration(Duration::from_millis(180), cx)).with_easing(ease_out_quint()),
///     |this, t| this.opacity(t),
/// )
/// ```
pub fn duration(base: Duration, cx: &App) -> Duration {
    if cx.reduce_motion() {
        return Duration::ZERO;
    }
    match pace(cx) {
        Pace::Calm => base.mul_f32(1.4),
        Pace::Balanced => base,
        Pace::Fast => base.min(FAST_CAP),
    }
}

/// Entrance delay for row `index` of a list (20 ms per row, scaled by pace,
/// rows past the eighth enter with the eighth).
///
/// ```ignore
/// let delay = motion::stagger(ix, cx);
/// row.with_animation(("row-in", ix), Animation::new(delay + motion::duration(BASE, cx)), |row, t| {
///     let t = motion::delayed(t, delay, delay + motion::duration(BASE, cx));
///     row.opacity(t)
/// })
/// ```
pub fn stagger(index: usize, cx: &App) -> Duration {
    duration(STAGGER_STEP * index.min(STAGGER_MAX_ROWS) as u32, cx)
}

/// Map an animation's overall progress `t` (0..=1 over `total`) to the
/// progress of a segment that starts after `delay`. For staggered rows.
pub fn delayed(t: f32, delay: Duration, total: Duration) -> f32 {
    let total = total.as_secs_f32();
    if total <= 0. {
        return 1.;
    }
    let start = delay.as_secs_f32() / total;
    if start >= 1. {
        return if t >= 1. { 1. } else { 0. };
    }
    ((t - start) / (1. - start)).clamp(0., 1.)
}

/// Spring for layout moves (rows reordering, panes sliding): critically
/// damped, settles in about 220 ms, no overshoot.
///
/// ```ignore
/// el.with_spring("pane-x", SpringAnimation::new(motion::spring_move()).to(target_x), |el, x| el.left(x))
/// ```
pub fn spring_move() -> SpringConfig {
    // ω₀ = √380 ≈ 19.5 rad/s, ζ ≈ 1.0.
    SpringConfig::new(380., 39., 1.)
}

/// Spring for sheets and popovers rising into place: a slight overshoot.
///
/// ```ignore
/// sheet.with_spring(
///     "sheet-rise",
///     SpringAnimation::new(motion::spring_pop()).to(px(0.)).from(px(24.)),
///     |sheet, y| sheet.top(y),
/// )
/// ```
pub fn spring_pop() -> SpringConfig {
    // ω₀ = √420 ≈ 20.5 rad/s, ζ ≈ 0.72.
    SpringConfig::new(420., 29.5, 1.)
}

/// Crisp, critically-damped spring for micro-interactions (hover pills,
/// toggle switches, chevrons, sliding segmented pills): settles in ~150 ms
/// with no overshoot.
pub fn spring_snappy() -> SpringConfig {
    // ω₀ = √520 ≈ 22.8 rad/s, ζ ≈ 1.0.
    SpringConfig::new(520., 45.6, 1.)
}

/// Default entrance fade duration for newly mounted elements and expanded
/// sections.
const ENTER_FADE: Duration = Duration::from_millis(150);
/// Default entrance duration for floating popovers, menus, cards and toasts.
const POP_IN: Duration = Duration::from_millis(170);
/// Default entrance duration for side-sliding submenus and banners.
const SLIDE_IN: Duration = Duration::from_millis(190);

/// Fade `element` in over 150 ms (scaled by pace; instant under reduced
/// motion). Wrap newly revealed panels, views or accordion bodies with a
/// stable `id` so the fade plays once when mounted.
pub fn enter_fade(id: impl Into<ElementId>, element: impl IntoElement, cx: &App) -> AnyElement {
    let length = duration(ENTER_FADE, cx);
    if length.is_zero() {
        return element.into_any_element();
    }
    div()
        .w_full()
        .child(element)
        .with_animation(id.into(), Animation::new(length).with_easing(ease_out_quint()), |el, t| el.opacity(t))
        .into_any_element()
}

/// Fade `element` in while gliding vertically by `offset_y` pixels into its
/// resting place (`offset_y > 0` rises up; `offset_y < 0` drops gently down).
/// Instant under reduced motion.
pub fn pop_in(id: impl Into<ElementId>, element: impl IntoElement, offset_y: f32, cx: &App) -> AnyElement {
    let length = duration(POP_IN, cx);
    if length.is_zero() {
        return element.into_any_element();
    }
    div()
        .relative()
        .child(element)
        .with_animation(id.into(), Animation::new(length).with_easing(ease_out_quint()), move |el, t| {
            el.opacity(t).top(px(offset_y * (1. - t)))
        })
        .into_any_element()
}

/// Fade `element` in while gliding horizontally by `offset_x` pixels into its
/// resting place (`offset_x > 0` enters from the right; `offset_x < 0` from
/// the left). Instant under reduced motion.
pub fn slide_in_x(id: impl Into<ElementId>, element: impl IntoElement, offset_x: f32, cx: &App) -> AnyElement {
    let length = duration(SLIDE_IN, cx);
    if length.is_zero() {
        return element.into_any_element();
    }
    div()
        .relative()
        .child(element)
        .with_animation(id.into(), Animation::new(length).with_easing(ease_out_quint()), move |el, t| {
            el.opacity(t).left(px(offset_x * (1. - t)))
        })
        .into_any_element()
}

/// A fold's chevron that rotates smoothly between right (`open == false`)
/// and down (`open == true`) with [`spring_snappy`].
pub fn chevron(id: impl Into<ElementId>, open: bool, size: f32, color: Hsla) -> AnyElement {
    Icon::new(IconName::ChevronRight)
        .size(px(size))
        .text_color(color)
        .with_spring(id.into(), SpringAnimation::new(spring_snappy()).to(open), |icon, phase| {
            icon.rotate(radians(FRAC_PI_2 * phase.0.clamp(0., 1.)))
        })
        .into_any_element()
}

/// Below this movement (in pixels) a relayout is not animated.
const FLIP_THRESHOLD: f32 = 0.5;

#[derive(Default)]
struct FlipItem {
    /// Where layout last put the item, without any FLIP offset applied.
    layout: Option<Point<Pixels>>,
    /// The offset the current animation started from (old − new).
    from: Point<Pixels>,
    /// The offset drawn in the last frame.
    current: Point<Pixels>,
    /// Bumped on every new move so the spring restarts from `from`.
    generation: u64,
}

#[derive(Default)]
struct FlipState {
    items: HashMap<ElementId, FlipItem>,
}

/// FLIP ("first, last, invert, play") for list reorders.
///
/// Keep one `Flip` per list (it is a cheap `Rc` handle, clone it into
/// closures) and wrap each row with [`Flip::animate`] under a stable key.
/// After each layout the row's position is recorded; when a row lands
/// somewhere new it is drawn at its old position and sprung to the new one
/// with [`spring_move`].
///
/// ```ignore
/// struct AgentStack { flip: Flip, agents: Vec<Agent> }
///
/// impl Render for AgentStack {
///     fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
///         self.flip.retain(|key| self.agents.iter().any(|a| a.key == *key));
///         v_flex().children(self.agents.iter().map(|agent| {
///             self.flip.animate(agent.key.clone(), render_agent_row(agent, cx), cx)
///         }))
///     }
/// }
/// ```
#[derive(Clone, Default)]
pub struct Flip {
    state: Rc<RefCell<FlipState>>,
}

impl Flip {
    pub fn new() -> Self {
        Self::default()
    }

    /// The offset (old − new) the item with `key` is currently drawn at;
    /// zero when it is settled or unknown.
    pub fn offset(&self, key: &ElementId) -> Point<Pixels> {
        self.state.borrow().items.get(key).map(|item| item.current).unwrap_or_default()
    }

    /// Forget an item, e.g. when it leaves the list.
    pub fn forget(&self, key: &ElementId) {
        self.state.borrow_mut().items.remove(key);
    }

    /// Keep only the items for which `keep` returns true.
    pub fn retain(&self, mut keep: impl FnMut(&ElementId) -> bool) {
        self.state.borrow_mut().items.retain(|key, _| keep(key));
    }

    /// Record that layout put the item with `key` at `origin` (in window
    /// coordinates, including the offset currently drawn). Returns true when
    /// the item moved and a new animation starts; the caller should then
    /// request a frame. [`Flip::animate`] calls this itself.
    pub fn record(&self, key: &ElementId, origin: Point<Pixels>, reduce_motion: bool) -> bool {
        let mut state = self.state.borrow_mut();
        // Look up first so the steady state never clones the key.
        if !state.items.contains_key(key) {
            state.items.insert(key.clone(), FlipItem::default());
        }
        let Some(item) = state.items.get_mut(key) else {
            return false;
        };
        let layout = origin - item.current;
        let Some(previous) = item.layout.replace(layout) else {
            return false;
        };
        let moved = previous - layout;
        if f32::from(moved.x).abs() < FLIP_THRESHOLD && f32::from(moved.y).abs() < FLIP_THRESHOLD {
            return false;
        }
        if reduce_motion {
            item.from = Point::default();
            item.current = Point::default();
            return false;
        }
        // Start from where the item is drawn now, so an interrupted move
        // continues without a jump.
        item.from = moved + item.current;
        item.current = item.from;
        item.generation += 1;
        true
    }

    /// Wrap `element` so it springs from its previous position to its new one
    /// whenever a relayout moves it. `key` must be stable for the item and
    /// unique within this `Flip`.
    pub fn animate(&self, key: impl Into<ElementId>, element: impl IntoElement, cx: &App) -> AnyElement {
        let key: ElementId = key.into();
        let (from, generation) = self.state.borrow().items.get(&key).map(|item| (item.from, item.generation)).unwrap_or_default();
        let reduce_motion = cx.reduce_motion();

        let recorder = {
            let flip = self.clone();
            let key = key.clone();
            canvas(
                move |bounds, window, _| {
                    if flip.record(&key, bounds.origin, reduce_motion) {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };

        let body = div().relative().child(element).child(recorder);
        if generation == 0 || from == Point::default() {
            return div().id(key).child(body).into_any_element();
        }

        // One spring drives the remaining fraction of the offset (1 → 0); both
        // axes scale with it. A new generation restarts it from `from`.
        let fraction = SpringAnimation::new(spring_move()).to(0f32).from(1f32);
        let flip = self.clone();
        let item_key = key.clone();
        div()
            .id(key)
            .child(body.with_spring(("flip", generation), fraction, move |body, fraction| {
                let offset = point(from.x * fraction, from.y * fraction);
                if let Some(item) = flip.state.borrow_mut().items.get_mut(&item_key) {
                    item.current = offset;
                }
                body.left(offset.x).top(offset.y)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{FAST_CAP, Pace, duration, set_pace, spring_move, spring_snappy};

    #[test]
    fn spring_snappy_is_critically_damped_and_faster_than_move() {
        let snappy = spring_snappy();
        let moving = spring_move();
        assert!(snappy.stiffness > moving.stiffness);
        // ζ = c / (2 * sqrt(k * m)) should be ~1.0 (critically damped, no overshoot).
        let zeta = snappy.damping / (2. * (snappy.stiffness * snappy.mass).sqrt());
        assert!((zeta - 1.0).abs() < 0.05, "expected critically damped spring, got zeta={zeta}");
    }

    #[test]
    fn duration_scales_with_pace_and_collapses_under_reduce_motion() {
        let cx = gpui_test::TestAppContext::single();
        cx.update(|cx| {
            let base = Duration::from_millis(160);
            cx.set_reduce_motion(false);
            set_pace(Pace::Balanced, cx);
            assert_eq!(duration(base, cx), base);
            set_pace(Pace::Calm, cx);
            assert!(duration(base, cx) > base);
            set_pace(Pace::Fast, cx);
            assert_eq!(duration(base, cx), FAST_CAP);
            cx.set_reduce_motion(true);
            assert_eq!(duration(base, cx), Duration::ZERO);
        });
    }
}
