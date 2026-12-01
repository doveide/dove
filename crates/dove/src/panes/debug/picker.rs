//! The attach picker: the running processes, filtered as you type, each
//! with the runtime dove would debug it with (Go, Python, Node, .NET or
//! native), and Enter attaches to the highlighted one.

use dove_dap::process::{self, ProcessInfo};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, Sizable as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::tokens;

const WIDTH: f32 = 440.;
const ROW: f32 = 30.;
const MAX_ROWS: usize = 12;

pub enum PickerEvent {
    Picked(ProcessInfo),
    Dismissed,
}

struct Row {
    process: ProcessInfo,
    runtime: SharedString,
    /// Lowercased name, pid and command, for the filter.
    haystack: String,
}

pub struct ProcessPicker {
    focus_handle: FocusHandle,
    filter: Entity<InputState>,
    rows: Option<Vec<Row>>,
    /// Indices into `rows` that match the filter.
    shown: Vec<usize>,
    highlight: usize,
    scroll: ScrollHandle,
    _load: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<PickerEvent> for ProcessPicker {}

impl Focusable for ProcessPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ProcessPicker {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Attach to process: name, pid or command…"));
        filter.update(cx, |state, cx| state.focus(window, cx));
        let subscription = cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => this.refilter(cx),
            InputEvent::PressEnter { .. } => this.pick(this.highlight, window, cx),
            _ => {}
        });
        let load = cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    process::list()
                        .into_iter()
                        .map(|process| {
                            let runtime = process::language_of(&process).label().into();
                            let haystack =
                                format!("{} {} {}", process.name, process.pid, process.command).to_lowercase();
                            Row {
                                process,
                                runtime,
                                haystack,
                            }
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.rows = Some(rows);
                this.refilter(cx);
            });
        });
        Self {
            focus_handle: cx.focus_handle(),
            filter,
            rows: None,
            shown: Vec::new(),
            highlight: 0,
            scroll: ScrollHandle::new(),
            _load: load,
            _subscription: subscription,
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        self.shown = self
            .rows
            .iter()
            .flatten()
            .enumerate()
            .filter(|(_, row)| words.iter().all(|word| row.haystack.contains(word)))
            .map(|(ix, _)| ix)
            .collect();
        self.highlight = 0;
        cx.notify();
    }

    fn pick(&mut self, shown: usize, _: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.shown.get(shown).and_then(|&ix| self.rows.as_ref()?.get(ix)) else {
            return;
        };
        cx.emit(PickerEvent::Picked(row.process.clone()));
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PickerEvent::Dismissed),
            "down" => {
                if self.highlight + 1 < self.shown.len() {
                    self.highlight += 1;
                    self.scroll.scroll_to_item(self.highlight);
                    cx.notify();
                }
            }
            "up" => {
                if self.highlight > 0 {
                    self.highlight -= 1;
                    self.scroll.scroll_to_item(self.highlight);
                    cx.notify();
                }
            }
            "enter" => self.pick(self.highlight, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for ProcessPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let rows = self.rows.as_ref();
        let body: AnyElement = match rows {
            None => div()
                .px(px(10.))
                .py(px(8.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child("Listing processes…")
                .into_any_element(),
            Some(_) if self.shown.is_empty() => div()
                .px(px(10.))
                .py(px(8.))
                .text_size(px(12.))
                .text_color(t.text_muted)
                .child("No process matches")
                .into_any_element(),
            Some(rows) => v_flex()
                .id("attach-rows")
                .max_h(px(ROW * MAX_ROWS as f32))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(self.shown.iter().enumerate().map(|(shown, &ix)| {
                    let row = &rows[ix];
                    let highlighted = shown == self.highlight;
                    h_flex()
                        .id(("attach-row", shown))
                        .flex_none()
                        .h(px(ROW))
                        .px(px(8.))
                        .gap(px(8.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(highlighted, |this| this.bg(t.accent_tint))
                        .hover(|style| style.bg(t.hover_bg))
                        .child(
                            div()
                                .flex_none()
                                .w(px(52.))
                                .text_size(px(11.))
                                .text_color(t.text_muted)
                                .child(row.runtime.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(150.))
                                .truncate()
                                .text_size(px(12.5))
                                .text_color(t.text)
                                .child(row.process.name.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.5))
                                .text_color(t.text_muted)
                                .child(row.process.pid.to_string()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(t.mono_font.clone())
                                .text_size(px(11.))
                                .text_color(t.line_number)
                                .child(row.process.command.clone()),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| this.pick(shown, window, cx)))
                }))
                .into_any_element(),
        };
        v_flex()
            .id("attach-picker")
            .key_context("DoveAttachPicker")
            .track_focus(&self.focus_handle)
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
            .capture_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(|_, _: &MouseDownEvent, _, cx| cx.emit(PickerEvent::Dismissed)))
            .child(
                h_flex()
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(8.))
                    .rounded(px(9.))
                    .bg(t.raised_bg)
                    .border_1()
                    .border_color(t.border)
                    .child(Icon::new(IconName::Unplug).small().text_color(t.text_muted))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.filter)
                                .small()
                                .appearance(false)
                                .px_0()
                                .text_size(t.row_size),
                        ),
                    ),
            )
            .child(body)
    }
}
