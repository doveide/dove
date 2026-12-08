//! The loader that turns while something works: lucide's loader-circle,
//! stepping on the kit spinners' shared clock (`spinner::step_time`), so a
//! view showing any number of them redraws ten times a second, once, and no
//! more than that.

use std::{sync::OnceLock, time::Duration};

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, spinner::step_time};
use gpui_kit::*;

use crate::motion;

/// One turn at the Balanced pace.
const TURN: Duration = Duration::from_millis(1200);

/// A `size`px loader in `color`, turning while it is drawn; still under
/// reduced motion.
///
/// ```ignore
/// h_flex().child(kit::spinner(13., t.purple)).child("Building…")
/// ```
pub fn spinner(size: f32, color: Hsla) -> Spinner {
    Spinner { size, color }
}

/// `name` at `size` in `color`, turning when it is the loader: for the
/// slots that take any icon (an empty state's, a palette row's).
pub fn icon_or_spinner(name: IconName, size: f32, color: Hsla) -> AnyElement {
    match name {
        IconName::LoaderCircle => spinner(size, color).into_any_element(),
        name => Icon::new(name).size(px(size)).text_color(color).into_any_element(),
    }
}

/// See [`spinner`].
#[derive(IntoElement)]
pub struct Spinner {
    size: f32,
    color: Hsla,
}

impl RenderOnce for Spinner {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let icon = Icon::new(IconName::LoaderCircle).flex_none().size(px(self.size)).text_color(self.color);
        let period = motion::duration(TURN, cx);
        if period.is_zero() {
            return icon;
        }
        // Fast caps transitions at 80 ms; a turn that short would flicker
        // at ten steps a second, so it keeps the designed one.
        let period = period.max(TURN);
        // Every spinner counts its turns from the first step any took, so
        // all of them on screen point the same way.
        static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
        let step = step_time(window, cx);
        let elapsed = step.saturating_duration_since(*EPOCH.get_or_init(|| step));
        let turn = (elapsed.as_secs_f64() / period.as_secs_f64()).fract() as f32;
        icon.transform(Transformation::rotate(percentage(turn)))
    }
}
