//! The debug console (bottom dock): the program's output, the adapter's
//! messages, and a REPL that evaluates in the selected frame ("Evaluate in
//! goroutine 18…"), with the expressions echoed and their values coloured.
//! Up and Down walk the history.

use std::{ops::Range, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon,
    dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::PopupMenu,
    v_flex,
};
use gpui_kit::*;

use super::{
    panel::value_color,
    store::{DebugStore, LineKind, Phase, store},
};
use crate::{
    panes::{PaneDeps, Tool, Tools},
    theme::tokens,
};

pub const PANEL_NAME: &str = "dove.debug-console";

/// Expressions remembered for Up and Down.
const MAX_HISTORY: usize = 200;

pub struct ConsolePanel {
    store: Entity<DebugStore>,
    focus_handle: FocusHandle,
    input: Entity<InputState>,
    scroll: UniformListScrollHandle,
    /// The console's revision when last scrolled to the end.
    seen: u64,
    history: Vec<String>,
    /// Where Up/Down are in the history (`history.len()`: a new line).
    cursor: usize,
    placeholder: SharedString,
    tools: Tools,
    _subscriptions: Vec<Subscription>,
}

impl ConsolePanel {
    pub fn new(_: PaneDeps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = store(cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Evaluate…"));
        let subscriptions = vec![
            cx.observe_in(&store, window, |this, _, window, cx| this.store_changed(window, cx)),
            cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    let expression = input.read(cx).value().to_string();
                    if expression.trim().is_empty() {
                        return;
                    }
                    input.update(cx, |input, cx| input.set_value("", window, cx));
                    this.history.retain(|old| *old != expression);
                    this.history.push(expression.clone());
                    if this.history.len() > MAX_HISTORY {
                        this.history.remove(0);
                    }
                    this.cursor = this.history.len();
                    this.store.update(cx, |store, cx| store.evaluate(expression, cx));
                }
            }),
        ];
        let weak = store.downgrade();
        let tools: Tools = Rc::new([Tool {
            id: "debug-console-copy",
            icon: IconName::Copy,
            label: "Copy the console",
            run: Box::new(move |_, cx| {
                let Some(store) = weak.upgrade() else { return };
                let text: String = store
                    .read(cx)
                    .console()
                    .iter()
                    .map(|line| match line.kind {
                        LineKind::Input => format!("› {}\n", line.text),
                        _ => format!("{}\n", line.text),
                    })
                    .collect();
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }),
        }]);
        let mut this = Self {
            store,
            focus_handle: cx.focus_handle(),
            input,
            scroll: UniformListScrollHandle::new(),
            seen: 0,
            history: Vec::new(),
            cursor: 0,
            placeholder: SharedString::new_static("Evaluate…"),
            tools,
            _subscriptions: subscriptions,
        };
        this.store_changed(window, cx);
        this
    }

    pub(crate) fn tools(&self) -> &Tools {
        &self.tools
    }

    fn store_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let revision = store.console_revision();
        let count = store.console().len();
        let placeholder: SharedString = match store.phase() {
            Phase::Live(live) if live.is_paused() => match live.thread_long() {
                Some(thread) => format!("Evaluate in {thread}…").into(),
                None => "Evaluate…".into(),
            },
            Phase::Live(_) => "Evaluate (pause to use the program's variables)…".into(),
            _ => "Start debugging (F5) to evaluate".into(),
        };
        if placeholder != self.placeholder {
            self.placeholder = placeholder.clone();
            self.input.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        if revision != self.seen {
            self.seen = revision;
            if count > 0 {
                self.scroll.scroll_to_item(count - 1, ScrollStrategy::Bottom);
            }
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let up = match event.keystroke.key.as_str() {
            "up" => true,
            "down" => false,
            _ => return,
        };
        if self.history.is_empty() {
            return;
        }
        if up {
            self.cursor = self.cursor.saturating_sub(1);
        } else {
            self.cursor = (self.cursor + 1).min(self.history.len());
        }
        let text = self.history.get(self.cursor).cloned().unwrap_or_default();
        self.input.update(cx, |input, cx| input.set_value(text, window, cx));
        cx.stop_propagation();
    }

    fn render_lines(&self, range: Range<usize>, cx: &App) -> Vec<AnyElement> {
        let t = tokens(cx);
        let store = self.store.read(cx);
        let console = store.console();
        range
            .filter_map(|ix| console.get(ix))
            .map(|line| {
                let row = h_flex().h(px(20.)).w_full().whitespace_nowrap().overflow_hidden();
                match line.kind {
                    LineKind::Input => row
                        .child(div().flex_none().text_color(t.accent).child("› "))
                        .child(div().text_color(t.text).child(line.text.clone())),
                    LineKind::Value(kind) => row.child(
                        div()
                            .pl(px(15.))
                            .text_color(value_color(kind, &t))
                            .child(line.text.clone()),
                    ),
                    LineKind::Error => row.child(div().text_color(t.danger).child(line.text.clone())),
                    LineKind::Stderr => row.child(div().text_color(t.warning).child(line.text.clone())),
                    LineKind::Stdout => row.child(div().text_color(t.text).child(line.text.clone())),
                    LineKind::Info => row.child(div().text_color(t.text_muted).child(line.text.clone())),
                }
                .into_any_element()
            })
            .collect()
    }
}

impl EventEmitter<PanelEvent> for ConsolePanel {}

impl Focusable for ConsolePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl BasePanel for ConsolePanel {
    fn panel_name(&self) -> &'static str {
        PANEL_NAME
    }

    fn dump(&self, _: &App) -> PanelState {
        PanelState::new(PANEL_NAME)
    }
}

impl Panel for ConsolePanel {
    fn tab_name(&self, _: &App) -> Option<SharedString> {
        Some("Debug console".into())
    }

    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        h_flex()
            .gap(px(7.))
            .child(Icon::new(IconName::MessageSquare).size(px(14.)).text_color(t.accent))
            .child("Debug console")
    }

    fn dropdown_menu(&mut self, menu: PopupMenu, _: &mut Window, cx: &mut Context<Self>) -> PopupMenu {
        let store = self.store.downgrade();
        let empty = self.store.read(cx).console().is_empty();
        menu.item(
            gpui_kit::component::menu::PopupMenuItem::new("Clear console")
                .icon(IconName::Eraser)
                .disabled(empty)
                .on_click(move |_, _, cx| {
                    let _ = store.update(cx, |store, cx| store.clear_console(cx));
                }),
        )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Menu)
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ConsolePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let count = self.store.read(cx).console().len();
        v_flex()
            .id("dove-debug-console")
            .key_context("DoveDebugConsole")
            .track_focus(&self.focus_handle)
            .size_full()
            .px(px(16.))
            .py(px(8.))
            .gap(px(1.))
            .font_family(t.mono_font.clone())
            .text_size(px(12.5))
            .child(
                uniform_list(
                    "debug-console-lines",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| this.render_lines(range, cx)),
                )
                .flex_1()
                .min_h_0()
                .w_full()
                .track_scroll(&self.scroll),
            )
            .child(
                h_flex()
                    .flex_none()
                    .w_full()
                    .h(px(30.))
                    .px(px(10.))
                    .gap(px(8.))
                    .rounded(px(8.))
                    .bg(t.raised_bg)
                    .capture_key_down(cx.listener(Self::on_key))
                    .child(div().flex_none().text_size(px(13.)).text_color(t.accent).child("›"))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.input)
                                .appearance(false)
                                .px_0()
                                .text_size(px(12.5)),
                        ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .bg(t.raised_bg)
                            .border_1()
                            .border_color(t.border_strong)
                            .text_size(px(10.5))
                            .text_color(t.text_secondary)
                            .child("↵"),
                    ),
            )
    }
}
