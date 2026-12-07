//! The breakpoint editor: a small glass card to give a breakpoint a
//! condition, a hit count or a log message (which makes it a logpoint).
//! Opened from the gutter's right-click menu and the Debug pane's
//! breakpoint rows; Enter saves, Escape cancels.

use std::path::{Path, PathBuf};

use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{model::BreakpointField, store};
use crate::{
    chrome::floating::{self, Afloat},
    panes::{SELECT_EASE, ease, ease_id, mix},
    theme::tokens,
};

const WIDTH: f32 = 560.;
const FIELDS: [BreakpointField; 3] = [
    BreakpointField::Condition,
    BreakpointField::HitCondition,
    BreakpointField::LogMessage,
];

pub enum ConditionEvent {
    Closed,
}

pub struct ConditionEditor {
    focus_handle: FocusHandle,
    path: PathBuf,
    /// 1-based.
    line: u32,
    field: BreakpointField,
    input: Entity<InputState>,
    /// Window coordinates of the card's top left.
    anchor: Point<Pixels>,
    _subscription: Subscription,
    afloat: Afloat,
}

impl EventEmitter<ConditionEvent> for ConditionEditor {}

impl Focusable for ConditionEditor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ConditionEditor {
    pub fn new(
        path: PathBuf,
        line: u32,
        field: BreakpointField,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let current = Self::current(&path, line, field, cx);
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(field.placeholder())
                .default_value(current)
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.save(cx);
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            path,
            line,
            field,
            input,
            anchor,
            _subscription: subscription,
            afloat: floating::enter(floating::Kind::BreakpointEditor, window, cx),
        }
    }

    fn current(path: &Path, line: u32, field: BreakpointField, cx: &mut App) -> String {
        let store = store(cx).read(cx);
        store
            .breakpoints()
            .iter()
            .find(|spec| spec.line == line && super::model::path_key(&spec.path) == super::model::path_key(path))
            .and_then(|spec| field.get(spec).map(str::to_owned))
            .unwrap_or_default()
    }

    pub fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    fn switch_field(&mut self, field: BreakpointField, window: &mut Window, cx: &mut Context<Self>) {
        if self.field == field {
            return;
        }
        self.field = field;
        let current = Self::current(&self.path, self.line, field, cx);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(field.placeholder(), window, cx);
            input.set_value(current, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let value = self.input.read(cx).value().to_string();
        let (path, line, field) = (self.path.clone(), self.line, self.field);
        store(cx).update(cx, |store, cx| store.edit_breakpoint(&path, line, field, Some(value), cx));
        cx.emit(ConditionEvent::Closed);
    }
}

impl Render for ConditionEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let selected = FIELDS.iter().position(|field| *field == self.field).unwrap_or(0);
        let id = cx.entity_id().as_u64();
        let segments = FIELDS.iter().enumerate().map(|(ix, &field)| {
            let on = ease(
                ease_id("bp-field", id * 4 + ix as u64),
                if ix == selected { 1. } else { 0. },
                SELECT_EASE,
                window,
                cx,
            );
            div()
                .id(("bp-field", ix))
                .py(px(2.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(5.))
                .cursor_pointer()
                .bg(t.veil(0x1a).opacity(on))
                .text_size(px(11.5))
                .text_color(mix(t.text_secondary, t.text, on))
                .when(on > 0.5, |this| this.font_weight(FontWeight::MEDIUM))
                .child(field.label())
                .on_click(cx.listener(move |this, _, window, cx| this.switch_field(field, window, cx)))
        });
        let segments: Vec<_> = segments.collect();
        // Frame "Run tab · debugger", Breakpoint condition.
        v_flex()
            .id("bp-condition")
            .key_context("DoveBreakpointEditor")
            .track_focus(&self.focus_handle)
            .w(px(WIDTH))
            .pt(px(10.))
            .pb(px(10.))
            .px(px(12.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(t.raised_bg)
            .border_1()
            .border_color(t.veil(0x1f))
            .shadow(vec![t.drop_shadow(8., 22., 0x90)])
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .capture_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ConditionEvent::Closed);
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(ConditionEvent::Closed)))
            .child(
                h_flex()
                    .h(px(22.))
                    .gap(px(8.))
                    .child(div().flex_none().size(px(9.)).rounded_full().bg(t.red))
                    .child(div().text_size(px(12.)).text_color(t.text_secondary).child(format!("Breakpoint on line {}", self.line)))
                    .child(div().flex_1())
                    .child(h_flex().p(px(2.)).gap(px(2.)).rounded(px(6.)).bg(t.veil(0x0d)).children(segments)),
            )
            .child(
                h_flex()
                    .w_full()
                    // 32 tall as the design's; the input's own height is
                    // more than its line, so the row sets it.
                    .h(px(32.))
                    .px(px(9.))
                    .rounded(px(6.))
                    .bg(t.input_bg)
                    .border(px(1.5))
                    .border_color(t.blue)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(t.mono_font.clone())
                            .child(Input::new(&self.input).appearance(false).px_0().text_size(px(12.5))),
                    )
                    .child(div().flex_none().text_size(px(11.5)).text_color(t.text_faint).child(self.field.hint())),
            )
            .child(div().text_size(px(11.5)).text_color(t.text_muted).child("Enter to save · Esc to cancel"))
    }
}

/// The card anchored where it belongs, above its pane's content. It takes
/// the pointer: the code under it is not hovered.
pub fn overlay(editor: &Entity<ConditionEditor>, cx: &App) -> impl IntoElement + use<> {
    let card = editor.read(cx);
    floating::layer(&card.afloat, card.anchor(), editor.clone())
}
