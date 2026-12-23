//! Text input ([`TextField`], [`TextFieldBox`], [`text_field`]) and editable
//! tag chips ([`ChipsField`], [`chips`]).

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
    settings::store::{self, RowCx},
    theme::{Tokens, tokens},
};

/// A styled single-line text field shell wrapping an [`InputState`].
pub fn text_field_box(input: &Entity<InputState>, width: Option<Pixels>, t: &Tokens) -> Div {
    div()
        .flex_none()
        .when_some(width, |this, w| this.w(w))
        .when(width.is_none(), |this| this.w_full())
        .max_w_full()
        .h(px(28.))
        .flex()
        .items_center()
        .px(DynamicSpacing::Base08.of(t))
        .rounded(RadiusScale::Md.of(t))
        .bg(Color::Subtle.resolve(t))
        .border_1()
        .border_color(Color::BorderDefault.resolve(t))
        .child(Input::new(input).appearance(false).px_0().py_0().text_size(TextScale::Base.of(t)))
}

/// What a chips list's change does with the new list.
pub type OnChips = Rc<dyn Fn(Vec<String>, &mut Window, &mut App)>;

/// A chips list's Add field, kept between frames under its key, with the
/// list and handler of the latest frame.
pub struct ChipsField {
    pub input: Entity<InputState>,
    pub adding: bool,
    items: Vec<String>,
    on_change: OnChips,
    _events: Subscription,
}

/// Chips: each string with `×`, and Add (a field while typing; Enter adds,
/// Esc or leaving it cancels). `on_change` gets the new list.
pub fn chips(
    key: impl Into<SharedString>,
    items: &[String],
    placeholder: &'static str,
    window: &mut Window,
    cx: &mut App,
    on_change: OnChips,
) -> AnyElement {
    let key: SharedString = key.into();
    let t = tokens(cx);
    let list: Vec<String> = items.to_vec();
    let field = {
        let on_change = on_change.clone();
        window.use_keyed_state(ElementId::Name(format!("chips-{key}").into()), cx, move |window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            let events = cx.subscribe_in(&input, window, move |this: &mut ChipsField, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().trim().to_string();
                    this.adding = false;
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    if !text.is_empty() && !this.items.contains(&text) {
                        let mut next = this.items.clone();
                        next.push(text);
                        (this.on_change.clone())(next, window, cx);
                    }
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.adding = false;
                    cx.notify();
                }
                _ => {}
            });
            ChipsField { input, adding: false, items: Vec::new(), on_change, _events: events }
        })
    };
    field.update(cx, |field, _| {
        field.items = list.clone();
        field.on_change = on_change.clone();
    });
    let adding = field.read(cx).adding;
    let input = field.read(cx).input.clone();
    let chip_rows = list.iter().enumerate().map(|(ix, item)| {
        let on_change = on_change.clone();
        let list = list.clone();
        div()
            .id(ix)
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .pl(DynamicSpacing::Base08.of(&t))
            .pr(DynamicSpacing::Base06.of(&t))
            .py(DynamicSpacing::Base02.of(&t))
            .rounded(RadiusScale::Sm.of(&t))
            .bg(Color::Active.resolve(&t))
            .child(
                div()
                    .font_family(t.mono_font.clone())
                    .text_size(TextScale::Sm.of(&t))
                    .line_height(px(15.))
                    .text_color(Color::Default.resolve(&t))
                    .child(item.clone()),
            )
            .child(
                div()
                    .id("remove")
                    .control(accesskit::Role::Button, format!("Remove {item}"), &t)
                    .cursor_pointer()
                    .child(Icon::new(IconName::X).size(px(16.)).text_color(Color::Muted.resolve(&t)))
                    .on_click(move |_, window, cx| {
                        let mut next = list.clone();
                        next.remove(ix);
                        on_change(next, window, cx);
                    }),
            )
            .into_any_element()
    });
    let add = if adding {
        div()
            .w(px(140.))
            .px(DynamicSpacing::Base06.of(&t))
            .py(DynamicSpacing::Base02.of(&t))
            .rounded(RadiusScale::Sm.of(&t))
            .border_1()
            .border_color(Color::Info.resolve(&t))
            .font_family(t.mono_font.clone())
            .child(Input::new(&input).appearance(false).px_0().py_0().text_size(TextScale::Sm.of(&t)))
            .into_any_element()
    } else {
        let field = field.clone();
        div()
            .id("add")
            .control(accesskit::Role::Button, "Add", &t)
            .flex()
            .flex_none()
            .items_center()
            .gap(DynamicSpacing::Base04.of(&t))
            .pl(DynamicSpacing::Base06.of(&t))
            .pr(DynamicSpacing::Base08.of(&t))
            .py(DynamicSpacing::Base02.of(&t))
            .rounded(RadiusScale::Sm.of(&t))
            .border_1()
            .border_color(Color::BorderStrong.resolve(&t))
            .cursor_pointer()
            .hover(|this| this.bg(Color::Hover.resolve(&t)))
            .child(Icon::new(IconName::Plus).size(px(15.)).text_color(Color::Secondary.resolve(&t)))
            .child(div().text_size(TextScale::Sm.of(&t)).line_height(px(14.)).text_color(Color::Secondary.resolve(&t)).child("Add"))
            .on_click(move |_, window, cx| {
                field.update(cx, |field, cx| {
                    field.adding = true;
                    field.input.update(cx, |input, cx| input.focus(window, cx));
                    cx.notify();
                });
            })
            .into_any_element()
    };
    div()
        .id(ElementId::Name(format!("chips-{key}").into()))
        .flex()
        .flex_wrap()
        .justify_end()
        .items_center()
        .gap(DynamicSpacing::Base06.of(&t))
        .max_w(px(300.))
        .min_w_0()
        .children(chip_rows)
        .child(add)
        .into_any_element()
}

/// A text field that saves on Enter and when left.
pub struct TextField {
    pub input: Entity<InputState>,
    shown: Option<Value>,
    _events: Subscription,
}

/// The text control of `setting` in `scope`.
pub fn text_field(key: impl Into<ElementId>, row: &RowCx, placeholder: &'static str, window: &mut Window, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let setting = row.setting;
    let scope = row.scope.clone();
    let field = window.use_keyed_state(key, cx, move |window, cx| {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let events = cx.subscribe_in(&input, window, move |this: &mut TextField, input, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let text = input.read(cx).value().to_string();
                let value = Value::from(text);
                if store::shown(setting.id, &scope) != value {
                    this.shown = Some(value.clone());
                    store::set(setting.id, &scope, Some(value), cx);
                }
            }
        });
        TextField { input, shown: None, _events: events }
    });
    let input = field.read(cx).input.clone();
    if !input.read(cx).focus_handle(cx).is_focused(window) && field.read(cx).shown.as_ref() != Some(&row.value) {
        let text = row.value.as_str().unwrap_or_default().to_string();
        input.update(cx, |input, cx| input.set_value(text, window, cx));
        let value = row.value.clone();
        field.update(cx, |field, _| field.shown = Some(value));
    }
    text_field_box(&input, Some(px(220.)), &t).h(px(26.)).into_any_element()
}
