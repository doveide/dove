//! Numeric stepper controls: standalone [`Stepper`], keyed [`StepperField`],
//! [`parse_number`], and settings-bound [`stepper_field`] / [`stepper`].

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    input::{Input, InputEvent, InputState},
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::{
    kit::{Color, Control as _, DynamicSpacing, RadiusScale, TextScale},
    settings::{
        registry::{Control, Setting, grouped},
        store::{self, Scope},
    },
    theme::tokens,
};

/// A typed number: the value it is, or why it isn't one.
pub fn parse_number(text: &str, min: f64, max: f64, unit: &str) -> Result<f64, String> {
    let range = || {
        let unit = if unit.is_empty() { String::new() } else { format!(" {unit}") };
        format!("Between {} and {}{unit}.", grouped(min), grouped(max))
    };
    let n: f64 = text.trim().replace(',', "").parse().map_err(|_| range())?;
    if !n.is_finite() || n < min || n > max {
        return Err(range());
    }
    Ok(n)
}

/// A number as JSON: whole numbers as integers.
pub fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 1e15 { Value::from(n as i64) } else { Value::from(n) }
}

type ChangeHandler = Rc<dyn Fn(f64, &mut Window, &mut App)>;

/// Standalone `− value unit +` numeric stepper for dialogs, toolbars, and
/// Component Preview.
#[derive(IntoElement)]
pub struct Stepper {
    id: ElementId,
    value: f64,
    min: f64,
    max: f64,
    step: f64,
    unit: SharedString,
    on_change: Option<ChangeHandler>,
}

impl Stepper {
    pub fn new(id: impl Into<ElementId>, value: f64) -> Self {
        Self { id: id.into(), value, min: 0., max: 100., step: 1., unit: SharedString::default(), on_change: None }
    }

    pub fn range(mut self, min: f64, max: f64) -> Self {
        self.min = min;
        self.max = max;
        self
    }

    pub fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }

    pub fn unit(mut self, unit: impl Into<SharedString>) -> Self {
        self.unit = unit.into();
        self
    }

    pub fn on_change(mut self, handler: impl Fn(f64, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Stepper {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = tokens(cx);
        let current = self.value;
        let min = self.min;
        let max = self.max;
        let step = self.step;
        let on_minus = self.on_change.clone();
        let on_plus = self.on_change;
        let can_minus = current > min;
        let can_plus = current < max;

        div()
            .id(self.id)
            .flex()
            .flex_none()
            .items_center()
            .h(px(28.))
            .rounded(RadiusScale::Md.of(&t))
            .bg(Color::Subtle.resolve(&t))
            .border_1()
            .border_color(Color::BorderDefault.resolve(&t))
            .child(
                div()
                    .id("minus")
                    .control(accesskit::Role::Button, "Less", &t)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .when(can_minus, |this| {
                        this.cursor_pointer().hover(|this| this.bg(Color::Hover.resolve(&t))).when_some(on_minus, |this, handler| {
                            this.on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                handler((current - step).clamp(min, max), window, cx);
                            })
                        })
                    })
                    .when(!can_minus, |this| this.opacity(0.35))
                    .child(Icon::new(IconName::Minus).size(px(15.)).text_color(Color::Secondary.resolve(&t))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(DynamicSpacing::Base04.of(&t))
                    .h(px(26.))
                    .px(DynamicSpacing::Base08.of(&t))
                    .border_l_1()
                    .border_r_1()
                    .border_color(Color::BorderSubtle.resolve(&t))
                    .child(
                        div()
                            .font_family(t.mono_font.clone())
                            .text_size(TextScale::Base.of(&t))
                            .text_color(Color::Default.resolve(&t))
                            .child(grouped(current)),
                    )
                    .when(!self.unit.is_empty(), |this| {
                        this.child(
                            div()
                                .text_size(TextScale::Sm.of(&t))
                                .line_height(TextScale::Sm.line_height(t.density))
                                .text_color(Color::Muted.resolve(&t))
                                .child(self.unit),
                        )
                    }),
            )
            .child(
                div()
                    .id("plus")
                    .control(accesskit::Role::Button, "More", &t)
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(26.))
                    .when(can_plus, |this| {
                        this.cursor_pointer().hover(|this| this.bg(Color::Hover.resolve(&t))).when_some(on_plus, |this, handler| {
                            this.on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                handler((current + step).clamp(min, max), window, cx);
                            })
                        })
                    })
                    .when(!can_plus, |this| this.opacity(0.35))
                    .child(Icon::new(IconName::Plus).size(px(15.)).text_color(Color::Secondary.resolve(&t))),
            )
    }
}

/// A stepper's field, kept between frames under its key.
pub struct StepperField {
    pub input: Entity<InputState>,
    _events: Subscription,
    /// What the field last showed of the stored value, so a change from
    /// elsewhere replaces the text while the field isn't being typed in.
    shown: Option<Value>,
}

/// The field of the stepper `key`, which writes `id` in `scope` when a
/// valid number is entered (Enter, or leaving the field).
pub fn stepper_field(
    key: impl Into<ElementId>,
    setting: &'static Setting,
    scope: Scope,
    window: &mut Window,
    cx: &mut App,
) -> Entity<StepperField> {
    window.use_keyed_state(key, cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe_in(&input, window, move |this: &mut StepperField, input, event: &InputEvent, _, cx| {
            let enter = matches!(event, InputEvent::PressEnter { .. });
            let blur = matches!(event, InputEvent::Blur);
            if enter || blur {
                let Control::Number { min, max, unit, .. } = setting.control else {
                    return;
                };
                if let Ok(n) = parse_number(&input.read(cx).value(), min, max, unit) {
                    let value = number_value(n);
                    if store::shown(setting.id, &scope) != value {
                        store::set(setting.id, &scope, Some(value), cx);
                    }
                }
            }
            if blur {
                this.shown = None;
            }
            if enter || blur || matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        StepperField { input, _events: events, shown: None }
    })
}

/// The settings stepper: `− value unit +`, its value typed in place with inline
/// validation.
pub fn stepper(
    key: SharedString,
    field: &Entity<StepperField>,
    value: &Value,
    setting: &'static Setting,
    scope: Scope,
    window: &mut Window,
    cx: &mut App,
) -> (AnyElement, Option<String>) {
    let t = tokens(cx);
    let Control::Number { min, max, step, unit } = setting.control else {
        return (div().into_any_element(), None);
    };
    let current = value.as_f64().unwrap_or(min);
    let input = field.read(cx).input.clone();
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    if !focused && field.read(cx).shown.as_ref() != Some(value) {
        let text = value.as_f64().map_or_else(|| setting.describe(value).trim_end_matches(unit).trim().to_string(), grouped);
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        field.update(cx, |field, _| field.shown = Some(value.clone()));
    }
    let typed = input.read(cx).value().to_string();
    let error = focused
        .then(|| parse_number(&typed, min, max, unit).err())
        .flatten()
        .map(|range| format!("{range} Still using {}.", setting.describe(value)));
    let bad = error.is_some();
    let bump = |delta: f64| {
        let scope = scope.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let next = (current + delta).clamp(min, max);
            if next != current {
                store::set(setting.id, &scope, Some(number_value(next)), cx);
            }
        }
    };
    let width = typed.chars().map(|c| if c.is_ascii_digit() { 8. } else { 4.5 }).sum::<f32>().max(16.) + 8.;
    let element = div()
        .id(ElementId::Name(format!("stepper-{key}").into()))
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .rounded(RadiusScale::Md.of(&t))
        .bg(Color::Subtle.resolve(&t))
        .when(bad, |this| this.border(px(1.5)).border_color(Color::Danger.resolve(&t)))
        .when(!bad, |this| this.border_1().border_color(Color::BorderDefault.resolve(&t)))
        .child(
            div()
                .id("minus")
                .control(accesskit::Role::Button, "Less", &t)
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .cursor_pointer()
                .hover(|this| this.bg(Color::Hover.resolve(&t)))
                .on_click(bump(-step))
                .child(Icon::new(IconName::Minus).size(px(16.)).text_color(Color::Secondary.resolve(&t))),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(DynamicSpacing::Base04.of(&t))
                .h(px(26.))
                .px(DynamicSpacing::Base08.of(&t))
                .border_l_1()
                .border_r_1()
                .border_color(Color::BorderSubtle.resolve(&t))
                .child(
                    div()
                        .w(px(width))
                        .text_color(if bad { Color::Danger.resolve(&t) } else { Color::Default.resolve(&t) })
                        .child(Input::new(&input).appearance(false).px_0().py_0().text_size(TextScale::Base.of(&t))),
                )
                .when(!unit.is_empty(), |this| {
                    this.child(div().text_size(TextScale::Sm.of(&t)).line_height(px(14.)).text_color(Color::Muted.resolve(&t)).child(unit))
                }),
        )
        .child(
            div()
                .id("plus")
                .control(accesskit::Role::Button, "More", &t)
                .flex()
                .items_center()
                .justify_center()
                .size(px(26.))
                .cursor_pointer()
                .hover(|this| this.bg(Color::Hover.resolve(&t)))
                .on_click(bump(step))
                .child(Icon::new(IconName::Plus).size(px(15.)).text_color(Color::Secondary.resolve(&t))),
        )
        .into_any_element();
    (element, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_number_out_of_range_says_the_range() {
        assert_eq!(parse_number("300", 0., 2000., "ms"), Ok(300.));
        assert_eq!(parse_number("1,500", 0., 2000., "ms"), Ok(1500.));
        assert_eq!(parse_number("5000", 0., 2000., "ms"), Err("Between 0 and 2,000 ms.".to_string()));
        assert_eq!(parse_number("abc", 1., 16., ""), Err("Between 1 and 16.".to_string()));
        assert!(parse_number("NaN", 0., 1., "").is_err());
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(grouped(2000.), "2,000");
        assert_eq!(grouped(1234567.), "1,234,567");
        assert_eq!(grouped(150.), "150");
        assert_eq!(grouped(0.5), "0.5");
    }
}
