//! The function picker: every function of the binary, searched fuzzily.

use std::sync::Arc;

use dove_disasm::Binary;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::{fuzzy, motion, theme::tokens};

/// How many matches the list shows.
const LIMIT: usize = 200;
const WIDTH: f32 = 460.;
const ROW_HEIGHT: f32 = 26.;
const FADE_IN: std::time::Duration = std::time::Duration::from_millis(120);

pub(crate) enum PickerEvent {
    /// A function was chosen (its index in the binary).
    Chosen(usize),
    Dismissed,
}

pub(crate) struct FunctionPicker {
    binary: Arc<Binary>,
    search: Entity<InputState>,
    /// Indices into the binary's functions, best match first.
    matches: Vec<usize>,
    highlight: usize,
    scroll: UniformListScrollHandle,
    anchor: Point<Pixels>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PickerEvent> for FunctionPicker {}

impl FunctionPicker {
    pub(crate) fn new(binary: Arc<Binary>, anchor: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Go to function…"));
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscriptions = vec![cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| match event {
            InputEvent::Change => this.rank(cx),
            InputEvent::PressEnter { .. } => this.choose(this.highlight, cx),
            InputEvent::Blur => cx.emit(PickerEvent::Dismissed),
            InputEvent::Focus => {}
        })];
        let mut this = Self {
            binary,
            search,
            matches: Vec::new(),
            highlight: 0,
            scroll: UniformListScrollHandle::new(),
            anchor,
            _subscriptions: subscriptions,
        };
        this.rank(cx);
        this
    }

    pub(crate) fn anchor(&self) -> Point<Pixels> {
        self.anchor
    }

    fn rank(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        self.matches = fuzzy::rank(
            &query,
            self.binary.functions.iter().map(|function| function.name.as_str()),
            false,
            LIMIT,
        );
        self.highlight = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn choose(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(&function) = self.matches.get(ix) {
            cx.emit(PickerEvent::Chosen(function));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PickerEvent::Dismissed),
            "down" if self.highlight + 1 < self.matches.len() => {
                self.highlight += 1;
                self.scroll.scroll_to_item(self.highlight, ScrollStrategy::Center);
                cx.notify();
            }
            "up" if self.highlight > 0 => {
                self.highlight -= 1;
                self.scroll.scroll_to_item(self.highlight, ScrollStrategy::Center);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let function = &self.binary.functions[self.matches[ix]];
        let highlighted = ix == self.highlight;
        h_flex()
            .id(("disasm-fn", ix))
            .h(px(ROW_HEIGHT))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(7.))
            .cursor_pointer()
            .when(highlighted, |this| this.bg(t.hover_bg))
            .hover(|style| style.bg(t.hover_bg))
            .child(Icon::new(IconName::SquareFunction).size(px(13.)).text_color(t.syntax.function))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.mono_font.clone())
                    .text_size(px(12.))
                    .text_color(if highlighted { t.text } else { t.text_secondary })
                    .child(function.name.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(t.mono_font.clone())
                    .text_size(px(11.))
                    .text_color(t.line_number)
                    .child(format!("{} B", function.size)),
            )
            .on_hover(cx.listener(move |this, hovering: &bool, _, cx| {
                if *hovering && this.highlight != ix {
                    this.highlight = ix;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose(ix, cx)))
            .into_any_element()
    }
}

impl Render for FunctionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.matches.len();
        let fade = motion::duration(FADE_IN, cx);
        v_flex()
            .id("disasm-picker")
            .w(px(WIDTH))
            .p(px(6.))
            .gap(px(4.))
            .rounded(t.radius_popover)
            .backdrop_blur(t.popover_blur)
            .bg(t.popover_bg)
            .border_1()
            .border_color(t.glass_border)
            .shadow(t.popover_shadows())
            .font_family(t.ui_font.clone())
            .text_color(t.text)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(PickerEvent::Dismissed)))
            .child(
                h_flex()
                    .h(px(30.))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .child(Icon::new(IconName::Search).small().text_color(t.text_muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search).small().appearance(false).px_0().text_size(px(12.5))),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(t.text_muted)
                            .child(format!("{} functions", self.binary.functions.len())),
                    ),
            )
            .map(|this| {
                if count == 0 {
                    this.child(
                        div()
                            .px(px(8.))
                            .py(px(10.))
                            .text_size(px(12.))
                            .text_color(t.text_muted)
                            .child("No function matches"),
                    )
                } else {
                    this.child(
                        uniform_list(
                            "disasm-fn-list",
                            count,
                            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                                range.map(|ix| this.render_row(ix, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .h(px(ROW_HEIGHT * (count.min(12) as f32)))
                        .track_scroll(&self.scroll),
                    )
                }
            })
            .with_animation("disasm-picker-in", Animation::new(fade), |picker, t| picker.opacity(t))
    }
}

/// The picker over the window, where the function row was clicked.
pub(crate) fn overlay(picker: &Entity<FunctionPicker>, cx: &App) -> impl IntoElement + use<> {
    deferred(
        anchored()
            .position(picker.read(cx).anchor())
            .snap_to_window_with_margin(px(8.))
            .child(picker.clone()),
    )
    .with_priority(1)
}
