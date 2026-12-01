use crate::{Icon, IconName, Sizable, Size};
use gpui::{
    App, EntityId, Hsla, IntoElement, ParentElement, RenderOnce, Styled as _, Transformation,
    Window, div, percentage, prelude::FluentBuilder as _,
};
use instant::{Duration, Instant};
use std::{cell::RefCell, collections::HashSet, sync::OnceLock};

// dove patch (spinner frames): a spinner turns in steps, `TICK` apart, on a
// timer, instead of with an animation that asks for every frame. A spinner
// redraws the view it is in (and the views around it) at each frame it
// asks for: an agent's running tool kept the whole window drawing ~30
// times a second for a 12px icon. Stepped, it draws 10 times a second.

/// How often a spinning spinner redraws.
const TICK: Duration = Duration::from_millis(100);
/// Steps in a turn at the default speed: each a third of the 8-spoke
/// loader's 45° symmetry, so they read as turning forward (a step of 45°
/// would look still).
const STEPS_PER_TURN: u32 = 24;

/// When spinners started turning: every spinner takes the same steps.
fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

thread_local! {
    /// Views with a step on its way: one timer per view, however many
    /// spinners it shows and however often it draws in between.
    static PENDING: RefCell<HashSet<EntityId>> = RefCell::new(HashSet::new());
}

/// The time of the current step (whole steps since the spinners' epoch),
/// and a redraw of the view being drawn at the next one. For whatever else
/// turns while something works: on the same clock its redraws fall in the
/// spinners' frames.
pub fn step_time(window: &Window, cx: &mut App) -> Instant {
    let elapsed = epoch().elapsed();
    let tick = TICK.as_nanos();
    let view = window.current_view();
    if PENDING.with(|pending| pending.borrow_mut().insert(view)) {
        let wait = Duration::from_nanos((tick - elapsed.as_nanos() % tick) as u64);
        cx.spawn(async move |cx| {
            cx.background_executor().timer(wait).await;
            PENDING.with(|pending| pending.borrow_mut().remove(&view));
            cx.update(|cx| cx.notify(view));
        })
        .detach();
    }
    epoch() + Duration::from_nanos((elapsed.as_nanos() / tick * tick) as u64)
}

/// A cycling loading spinner.
#[derive(IntoElement)]
pub struct Spinner {
    size: Size,
    icon: Icon,
    /// One turn.
    speed: Duration,
    easing: Box<dyn Fn(f32) -> f32>,
    color: Option<Hsla>,
}

impl Spinner {
    /// Create a new loading spinner.
    pub fn new() -> Self {
        Self {
            size: Size::Medium,
            speed: TICK * STEPS_PER_TURN,
            easing: Box::new(|delta| delta),
            icon: Icon::new(IconName::Loader),
            color: None,
        }
    }

    /// Set specified icon for the spinner.
    ///
    /// Default is [`IconName::Loader`].
    ///
    /// Please ensure the icon used is suitable for a loading spinner.
    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = icon.into();
        self
    }

    /// Set the icon color.
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }

    /// Set the easing function of a turn.
    pub fn ease(mut self, easing: impl Fn(f32) -> f32 + 'static) -> Self {
        self.easing = Box::new(easing);
        self
    }
}

impl Sizable for Spinner {
    fn with_size(mut self, size: impl Into<Size>) -> Self {
        self.size = size.into();
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let turn = if cx.reduce_motion() {
            None
        } else {
            let step = step_time(window, cx).duration_since(epoch());
            let turns = step.as_secs_f64() / self.speed.as_secs_f64().max(f64::EPSILON);
            Some((self.easing)(turns.fract() as f32))
        };
        div()
            .child(
                self.icon
                    .with_size(self.size)
                    .when_some(self.color, |this, color| this.text_color(color))
                    .when_some(turn, |this, turn| this.transform(Transformation::rotate(percentage(turn)))),
            )
            .into_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, TestAppContext, px, size};

    struct SpinnerHost;

    impl Render for SpinnerHost {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            Spinner::new()
        }
    }

    #[gpui::test]
    fn reduced_motion_spinner_is_static_and_requests_no_frame(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let window = cx.open_window(size(px(100.), px(100.)), |_, _| SpinnerHost);
        cx.run_until_parked();

        assert_eq!(
            window
                .update(cx, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap(),
            0
        );
    }

    /// A spinning spinner asks for no frames of its own: it redraws its
    /// view once a step, however often the view draws in between (each draw
    /// must not start a timer of its own, or the redraws would multiply).
    /// The test platform draws a notified window when it parks, so the
    /// spinner keeps stepping by itself.
    #[gpui::test]
    fn spinning_redraws_its_view_once_a_step(cx: &mut TestAppContext) {
        let window = cx.open_window(size(px(100.), px(100.)), |_, _| SpinnerHost);
        cx.run_until_parked();
        let view = window.root(cx).unwrap();
        let notified = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update({
            let notified = notified.clone();
            move |cx| cx.observe(&view, move |_, _| notified.set(notified.get() + 1)).detach()
        });
        assert_eq!(
            window
                .update(cx, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap(),
            0
        );
        for _ in 0..3 {
            gpui::AppContext::update_window(cx, window.into(), |_, window, cx| {
                window.draw(cx).clear(cx)
            })
            .unwrap();
        }
        cx.executor().advance_clock(TICK);
        cx.run_until_parked();
        assert_eq!(notified.get(), 1);
        cx.executor().advance_clock(TICK * 5);
        cx.run_until_parked();
        assert_eq!(notified.get(), 6);
    }
}
