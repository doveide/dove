//! Surfaces and small structural pieces: popover cards, fields, section
//! labels, dividers, the project avatar, a plan's step bar and loading
//! skeletons.

use std::time::Duration;

use gpui_kit::*;

use crate::{
    kit::{Color, DynamicSpacing, ElevationIndex, RadiusScale, TextScale},
    motion,
    theme::{Tokens, derive_vivid, on_color},
};

/// One loading pulse of a skeleton.
const PULSE: Duration = Duration::from_millis(1400);

/// A floating card: menus' look for popovers the app draws itself (Ctrl K,
/// the branch menu, the project picker, status bar popups).
pub fn popover(t: &Tokens) -> Div {
    ElevationIndex::ElevatedSurface.apply(div().flex().flex_col().rounded(RadiusScale::Xl.of(t)).overflow_hidden(), t)
}

/// A text field's shell (the top bar's search, a panel's filter): a faint
/// fill and stroke, rounded corners. The caller sets its height and children.
pub fn field(t: &Tokens) -> Div {
    div()
        .flex()
        .items_center()
        .gap(DynamicSpacing::Base08.of(t))
        .rounded(RadiusScale::Lg.of(t))
        .bg(Color::Subtle.resolve(t))
        .border_1()
        .border_color(Color::BorderSubtle.resolve(t))
}

/// A section's caps label ("NEEDS YOU · 2", "TESTS"): semibold 10.5px.
pub fn section_label(label: impl Into<SharedString>, color: Hsla) -> Div {
    let label: SharedString = label.into();
    div()
        .flex_none()
        .text_size(TextScale::Xs.px(crate::kit::UiDensity::Default))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .whitespace_nowrap()
        .child(SharedString::from(label.to_uppercase()))
}

/// A 1px vertical rule `height`px tall, as between top bar groups.
pub fn vertical_divider(height: f32, t: &Tokens) -> Div {
    div().flex_none().w(px(1.)).h(px(height)).bg(Color::BorderDefault.resolve(t))
}

/// A project's letter tile (20px, 5px corners) in its colour.
pub fn avatar(letter: impl Into<SharedString>, color: Hsla, size: f32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(size / 4.))
        .bg(color)
        .text_size(px(size * 0.525))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(on_color(color))
        .child(letter.into())
}

/// Where a plan step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Done,
    /// Running now.
    Active,
    /// Waiting on you.
    Needs,
    /// Where the task stopped on a failure.
    Failed,
    Todo,
}

/// A plan's step bar: one 4px segment per step, `width`px each, 3px apart.
pub fn steps(states: &[StepState], width: f32, t: &Tokens) -> Div {
    div().flex().flex_none().items_center().gap(px(3.)).children(states.iter().map(|state| {
        let color = match state {
            StepState::Done => t.step_done,
            // Solid marks: OKLCH vivid hues in both themes.
            StepState::Active => derive_vivid(Color::Blue.resolve(t)),
            StepState::Needs => derive_vivid(Color::Yellow.resolve(t)),
            StepState::Failed => derive_vivid(Color::Red.resolve(t)),
            StepState::Todo => Color::BorderDefault.resolve(t),
        };
        div().flex_none().w(px(width)).h(px(4.)).rounded(px(2.)).bg(color)
    }))
}

/// A loading placeholder `width`×`height`, pulsing unless motion is off.
pub fn skeleton(id: impl Into<ElementId>, width: Length, height: f32, t: &Tokens, cx: &App) -> AnyElement {
    skeleton_veiled(id, width, height, 0x14, t, cx)
}

/// [`skeleton`] in the veil at `alpha`.
pub fn skeleton_veiled(id: impl Into<ElementId>, width: Length, height: f32, alpha: u8, t: &Tokens, cx: &App) -> AnyElement {
    let bar = div().flex_none().w(width).h(px(height)).rounded(px((height / 2.).min(5.))).bg(t.surface_step(f32::from(alpha) / 255.0));
    let pulse = motion::duration(PULSE, cx);
    if pulse.is_zero() {
        return bar.into_any_element();
    }
    bar.with_animation(id.into(), Animation::new(pulse).repeat(), |bar, delta| {
        let wave = 0.5 + 0.5 * (delta * std::f32::consts::TAU).cos();
        bar.opacity(0.55 + 0.45 * wave)
    })
    .into_any_element()
}
