//! Canonical checkbox primitive ([`Checkbox`]) supporting both binary and
//! tri-state ([`CheckState::Indeterminate`]) values.

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{
    kit::{Color, Control as _, DynamicSpacing, RadiusScale, TextScale},
    theme::{Tokens, tokens},
};

/// State of a [`Checkbox`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    #[default]
    Unchecked,
    Checked,
    Indeterminate,
}

impl CheckState {
    /// Toggle to the next binary state (`Unchecked`/`Indeterminate` -> `Checked`,
    /// `Checked` -> `Unchecked`).
    pub fn next(self) -> Self {
        match self {
            CheckState::Checked => CheckState::Unchecked,
            CheckState::Unchecked | CheckState::Indeterminate => CheckState::Checked,
        }
    }

    pub fn is_checked(self) -> bool {
        matches!(self, CheckState::Checked)
    }

    fn aria_toggled(self) -> accesskit::Toggled {
        match self {
            CheckState::Unchecked => accesskit::Toggled::False,
            CheckState::Checked => accesskit::Toggled::True,
            CheckState::Indeterminate => accesskit::Toggled::Mixed,
        }
    }
}

impl From<bool> for CheckState {
    fn from(checked: bool) -> Self {
        if checked { CheckState::Checked } else { CheckState::Unchecked }
    }
}

type CheckHandler = Rc<dyn Fn(CheckState, &mut Window, &mut App)>;

/// Interactive checkbox with optional label and tri-state support.
#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    state: CheckState,
    label: Option<SharedString>,
    disabled: bool,
    on_change: Option<CheckHandler>,
}

impl Checkbox {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), state: CheckState::Unchecked, label: None, disabled: false, on_change: None }
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.state = CheckState::from(checked);
        self
    }

    pub fn state(mut self, state: CheckState) -> Self {
        self.state = state;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_change(mut self, handler: impl Fn(CheckState, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    /// Binary convenience wrapper around [`Self::on_change`].
    pub fn on_click(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |next, window, cx| handler(next.is_checked(), window, cx)));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let state = self.state;
        let disabled = self.disabled;
        let name = self.label.clone().unwrap_or_else(|| "Checkbox".into());
        let on_change = self.on_change;
        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .gap(DynamicSpacing::Base06.of(&t))
            .when(disabled, |this| this.opacity(0.45).role(accesskit::Role::CheckBox).aria_label(name.clone()).aria_disabled(true))
            .when(!disabled, |this| this.cursor_pointer().control(accesskit::Role::CheckBox, name, &t))
            .aria_toggled(state.aria_toggled())
            .when(!disabled, |this| {
                this.when_some(on_change, |this, handler| {
                    this.on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        handler(state.next(), window, cx);
                    })
                })
            })
            .child(checkbox_state(state, &t))
            .when_some(self.label, |this, label| {
                this.child(
                    div()
                        .text_size(TextScale::Base.of(&t))
                        .line_height(TextScale::Base.line_height(t.density))
                        .text_color(Color::Default.resolve(&t))
                        .child(label),
                )
            })
    }
}

/// Visual-only checkbox box for custom interactive rows (binary).
pub fn checkbox(checked: bool, t: &Tokens) -> Div {
    checkbox_state(CheckState::from(checked), t)
}

/// Visual-only checkbox box supporting [`CheckState::Indeterminate`].
pub fn checkbox_state(state: CheckState, t: &Tokens) -> Div {
    let active = matches!(state, CheckState::Checked | CheckState::Indeterminate);
    let icon = match state {
        CheckState::Checked => Some(IconName::Check),
        CheckState::Indeterminate => Some(IconName::Minus),
        CheckState::Unchecked => None,
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(14.))
        .rounded(RadiusScale::Xs.of(t))
        .when(active, |this| this.bg(Color::Accent.resolve(t)))
        .when(!active, |this| this.border_1().border_color(Color::BorderStrong.resolve(t)))
        .when_some(icon, |this, icon| this.child(Icon::new(icon).size(px(11.)).text_color(Color::OnAccent.resolve(t))))
}
