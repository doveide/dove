//! Canonical animated switch control ([`Toggle`]).
//!
//! Uses `Role::Switch`, `aria_toggled`, a spring-animated knob in
//! `t.toggle_knob`, and a vivid [`Color::Accent`] active track.

use std::rc::Rc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, RadiusScale, focus_ring},
    motion,
    theme::{Tokens, derive_vivid, tokens},
};

type ToggleHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Visual size of a [`Toggle`] switch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToggleSize {
    Small,
    #[default]
    Medium,
}

/// Canonical animated toggle switch.
#[derive(IntoElement)]
pub struct Toggle {
    id: ElementId,
    on: bool,
    size: ToggleSize,
    disabled: bool,
    aria_label: Option<SharedString>,
    on_toggle: Option<ToggleHandler>,
}

impl Toggle {
    pub fn new(id: impl Into<ElementId>, on: bool) -> Self {
        Self { id: id.into(), on, size: ToggleSize::Medium, disabled: false, aria_label: None, on_toggle: None }
    }

    /// Compact 28×16 switch (e.g. debugger/sidebar inline switches).
    pub fn small(mut self) -> Self {
        self.size = ToggleSize::Small;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Accessible label read by screen readers.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Handler invoked with the next boolean state on click or Space/Enter.
    pub fn on_toggle(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_toggle = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Toggle {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        render_toggle(self.id, self.on, self.size, self.disabled, self.aria_label, self.on_toggle, &t)
    }
}

fn render_toggle(
    id: ElementId,
    on: bool,
    size: ToggleSize,
    disabled: bool,
    aria_label: Option<SharedString>,
    on_toggle: Option<ToggleHandler>,
    t: &Tokens,
) -> Stateful<Div> {
    let (track_w, track_h, knob_size) = match size {
        ToggleSize::Small => (28., 16., 12.),
        ToggleSize::Medium => (32., 18., 14.),
    };
    let travel = track_w - knob_size - 4.;
    let spring_id = SharedString::from(format!("toggle-spring-{id:?}"));
    let track_off = Color::BorderStrong.resolve(t);
    let track_on = derive_vivid(Color::Accent.resolve(t));
    let knob = t.toggle_knob;
    let ring = focus_ring(t);
    let radius = RadiusScale::Full.px(t.density);

    div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(track_w))
        .h(px(track_h))
        .rounded(radius)
        .role(accesskit::Role::Switch)
        .aria_toggled(if on { accesskit::Toggled::True } else { accesskit::Toggled::False })
        .when_some(aria_label, |this, label| this.aria_label(label))
        .when(disabled, |this| this.opacity(0.45).aria_disabled(true))
        .when(!disabled && on_toggle.is_some(), |this| this.cursor_pointer().tab_index(0).focus_visible(move |style| style.shadow(ring)))
        .when(!disabled, |this| {
            this.when_some(on_toggle, |this, handler| {
                this.on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    handler(!on, window, cx);
                })
            })
        })
        .child(div().absolute().inset_0().rounded(radius).with_spring(
            spring_id,
            SpringAnimation::new(motion::spring_snappy()).to(on),
            move |track, phase| {
                let p = phase.0.clamp(0., 1.);
                track
                    .bg(phase.interpolate_clamped(track_off, track_on))
                    .child(div().absolute().top(px(2.)).left(px(2. + travel * p)).size(px(knob_size)).rounded_full().bg(knob))
            },
        ))
}

/// Functional shorthand for a standard interactive [`Toggle`] returning a
/// [`Stateful<Div>`] so callers can chain `.aria_label(...)` or layout helpers.
pub fn toggle(id: impl Into<ElementId>, on: bool, t: &Tokens, on_toggle: impl Fn(bool, &mut Window, &mut App) + 'static) -> Stateful<Div> {
    render_toggle(id.into(), on, ToggleSize::Medium, false, None, Some(Rc::new(on_toggle)), t)
}
