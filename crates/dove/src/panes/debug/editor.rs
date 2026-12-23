//! A file pane's share of the debugger: breakpoint marks in the gutter's
//! debug lane (a click toggles one, Shift+click turns it off and on, a
//! right-click edits its condition, hit count or log message), the
//! execution pointer and the tinted line it is on, and inline values while
//! paused. Breakpoints follow edits: when lines move, the store learns
//! where its breakpoints went.

use std::{cell::RefCell, path::Path, rc::Rc};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    DebugLaneClick, DebugLaneTooltip, DebugMark, DebugMarkCollection, DebugMarkKind, EditorState, InlineValue, InlineValueCollection,
    LineBackground, LineGap, RopeExt as _,
};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;

use super::{
    condition::{self, ConditionEditor, ConditionEvent},
    inline,
    model::{BreakpointField, BreakpointKind},
    store::{self, Pointer},
};
use crate::{
    kit::{Menu, MenuEvent, MenuItem, menu_overlay},
    panes::{language_for, line_fade::LineFade, mix},
    theme::{Tokens, tokens, with_alpha},
};

/// Lines above the stopped line read for inline values.
const INLINE_WINDOW: usize = 400;
/// The panic card's gap under the line that panicked takes no room: the
/// card floats over the lines below, 4px under the line (frame "Run tab ·
/// debugger", Paused on a panic).
const PANIC_GAP: f32 = 0.;

/// What floats over the pane: the breakpoint editor, or a breakpoint's
/// right-click menu.
enum Floating {
    Editor(Entity<ConditionEditor>),
    Menu(Entity<Menu>),
}

type Overlay = Rc<RefCell<Option<(Floating, Subscription)>>>;

/// Where a panic paused the program in this file: the 0-based line under
/// the one that panicked, the message, and "gutter.rs:88".
#[derive(Clone, Debug, PartialEq)]
struct PanicCard {
    below: usize,
    message: SharedString,
    place: SharedString,
}

pub struct EditorDebug {
    revision: u64,
    /// The debugger's activity last drawn (the toolbar follows it).
    activity: Option<SharedString>,
    marks: DebugMarkCollection,
    values: InlineValueCollection,
    /// The execution lines' tints, fading in and out as the program stops,
    /// steps, runs on and ends.
    current_line: LineFade,
    /// The breakpoint lines last drawn (1-based, the store's order): the
    /// first marks of `marks`.
    lines: Vec<u32>,
    overlay: Overlay,
    panic: Option<PanicCard>,
    /// The panic card came or went since the pane last read [`Self::gaps`].
    gaps_changed: bool,
    /// The editor the lane is in: where a line's row is, for a menu opened
    /// from its number.
    editor: WeakEntity<EditorState>,
}

impl EditorDebug {
    /// Set up the lane for `path` in `editor`; `host` is redrawn when the
    /// breakpoint editor opens or closes.
    pub fn new(path: &Path, editor: &Entity<EditorState>, host: AnyWeakEntity, cx: &mut App) -> Self {
        let t = tokens(cx);
        let overlay: Overlay = Rc::new(RefCell::new(None));
        let click_path = path.to_path_buf();
        let click_overlay = overlay.clone();
        let handler: Rc<dyn Fn(&DebugLaneClick, &mut Window, &mut App)> =
            Rc::new(move |click, window, cx| on_lane_click(&click_path, click, &click_overlay, &host, window, cx));
        let (marks, values, current_line) = editor.update(cx, |editor, cx| {
            editor.set_debug_lane_click(Some(handler));
            // The ghost dot and "Add a breakpoint  F9" under the pointer
            // (frame "Run tab · debugger", Hover the gutter).
            editor.set_debug_lane_hover_color(Some(with_alpha(t.red, 0x73)));
            let tooltip: DebugLaneTooltip = Rc::new(|_, _, cx| Some(add_breakpoint_tooltip(cx)));
            editor.set_debug_lane_tooltip(Some(tooltip));
            (
                editor.create_debug_marks_collection(Vec::new(), cx),
                editor.create_inline_values_collection(Vec::new(), cx),
                editor.create_line_backgrounds_collection(Vec::new(), cx),
            )
        });
        Self {
            revision: u64::MAX,
            activity: None,
            marks,
            values,
            current_line: LineFade::new(current_line),
            lines: Vec::new(),
            overlay,
            panic: None,
            gaps_changed: false,
            editor: editor.downgrade(),
        }
    }

    /// Redraw from the store if anything changed since last time. Returns
    /// whether the pane should draw again (the marks or the toolbar
    /// changed).
    pub fn sync(&mut self, path: &Path, editor: &Entity<EditorState>, cx: &mut App) -> bool {
        let Some(store) = store::read(cx) else { return false };
        let revision = store.revision();
        let activity = super::activity_of(store);
        if revision == self.revision && activity == self.activity {
            return false;
        }
        self.activity = activity;
        if revision != self.revision {
            self.revision = revision;
            self.apply(path, editor, cx);
        }
        true
    }

    fn apply(&mut self, path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        let t = tokens(cx);
        let Some(store) = store::read(cx) else { return };
        let marks = store.marks(path);
        let pointers = store.pointers(path);
        let frame_values = store.frame_values(path);
        let rope = editor.read(cx).text().clone();
        let lines = rope.lines_len().max(1);
        let line_range = |line: u32| {
            let row = (line.max(1) as usize - 1).min(lines - 1);
            let start = rope.line_start_offset(row);
            let end = rope.line_end_offset(row);
            // An empty line still needs a range that tracks with it.
            start..end.max((start + 1).min(rope.len()))
        };
        let mut drawn = Vec::with_capacity(marks.len() + pointers.len());
        self.lines.clear();
        for (line, kind, enabled, verified) in marks {
            let kind = match (enabled, verified, kind) {
                (false, _, _) => DebugMarkKind::DisabledBreakpoint,
                (true, Some(false), _) => DebugMarkKind::UnverifiedBreakpoint,
                (true, _, BreakpointKind::Logpoint) => DebugMarkKind::Logpoint,
                (true, _, BreakpointKind::Conditional) => DebugMarkKind::ConditionalBreakpoint,
                (true, _, BreakpointKind::Plain) => DebugMarkKind::Breakpoint,
            };
            self.lines.push(line);
            drawn.push(DebugMark::new(line_range(line), kind, t.danger));
        }
        let mut backgrounds = Vec::new();
        let mut panic = None;
        for (line, pointer) in &pointers {
            // The stop's line in the paused yellow, a panic's in red, a frame
            // picked in the call stack in grey.
            let (kind, mark, tint) = match pointer {
                Pointer::Stop => (DebugMarkKind::ExecutionPointer, t.yellow, with_alpha(t.yellow, 0x29)),
                Pointer::Panic => (DebugMarkKind::ExecutionPointer, t.red, with_alpha(t.red, 0x38)),
                Pointer::Picked => (DebugMarkKind::FramePointer, t.text_muted, t.surface_subtle),
            };
            // A panic's arrow sits on a dark red chip (#3a1f1e in the design).
            let drawn_mark = DebugMark::new(line_range(*line), kind, mark);
            drawn.push(match pointer {
                Pointer::Panic => drawn_mark.with_chip(mix(t.input_bg, t.red, 0.14)),
                _ => drawn_mark,
            });
            // A panic's line is the stop's yellow under the panic's red, as
            // the design layers them.
            if *pointer == Pointer::Panic {
                backgrounds.push(LineBackground::new(line_range(*line), with_alpha(t.yellow, 0x29)));
            }
            backgrounds.push(LineBackground::new(line_range(*line), tint));
            if *pointer == Pointer::Panic
                && let Some(message) = store.live().and_then(|live| live.panic())
            {
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                panic = Some(PanicCard { below: *line as usize, message, place: format!("{name}:{line}").into() });
            }
        }
        self.marks.set(drawn, cx);
        self.current_line.set(backgrounds, cx);
        if panic != self.panic {
            self.panic = panic;
            self.gaps_changed = true;
        }

        let mut values = Vec::new();
        if let Some((line, variables)) = frame_values.filter(|(line, _)| *line > 0) {
            let stop = (line as usize - 1).min(lines - 1);
            let first = stop.saturating_sub(INLINE_WINDOW);
            let text: Vec<String> =
                (first..=stop).map(|row| rope.slice_line(row).to_string().trim_end_matches(['\n', '\r']).to_owned()).collect();
            let borrowed: Vec<&str> = text.iter().map(String::as_str).collect();
            let language = language_for(path);
            for (row, parts) in inline::inline_values(&borrowed, stop - first, &variables, language) {
                let range = line_range((first + row) as u32 + 1);
                // "debounce = 150ms · edits: 3 pending", on the design's chip.
                values.push(InlineValue::new(range, parts.join(" · ")).with_color(t.text_muted).with_background(t.surface_subtle));
            }
        }
        self.values.set(values, cx);
    }

    /// The text changed: tell the store where the breakpoints went.
    pub fn edited(&mut self, path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        if self.lines.is_empty() {
            return;
        }
        let rope = editor.read(cx).text().clone();
        let moved: Vec<u32> =
            self.marks.get(cx).iter().take(self.lines.len()).map(|mark| rope.offset_to_point(mark.range().start).row as u32 + 1).collect();
        if moved.len() == self.lines.len() && moved != self.lines {
            self.lines = moved.clone();
            let path = path.to_path_buf();
            store::store(cx).update(cx, |store, cx| store.relocate(&path, &moved, cx));
        }
    }

    /// The room the debugger takes between the lines: the panic card under
    /// the line that panicked. The pane adds these to its own gaps.
    pub fn gaps(&self) -> Vec<LineGap> {
        let Some(card) = self.panic.clone() else { return Vec::new() };
        vec![LineGap::new(card.below, px(PANIC_GAP), move |_, cx| panic_card(&card, cx))]
    }

    /// Whether [`Self::gaps`] changed since this was last asked.
    pub fn take_gaps_changed(&mut self) -> bool {
        std::mem::take(&mut self.gaps_changed)
    }

    /// The breakpoint editor card, while open.
    pub fn overlay(&self, cx: &App) -> Option<AnyElement> {
        let overlay = self.overlay.borrow();
        let (floating, _) = overlay.as_ref()?;
        Some(match floating {
            Floating::Editor(editor) => condition::overlay(editor, cx).into_any_element(),
            Floating::Menu(menu) => menu_overlay(menu, cx).into_any_element(),
        })
    }

    /// F9: add or remove a breakpoint on the cursor's line.
    pub fn toggle_at_cursor(path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        let line = editor.read(cx).cursor_position().line + 1;
        let path = path.to_path_buf();
        store::store(cx).update(cx, |store, cx| store.toggle_breakpoint(&path, line, cx));
    }

    /// Open the breakpoint editor for 1-based `line` on `field` (a
    /// condition, a log message) at `position`: the line-number menu's "Add
    /// conditional breakpoint…" and "Add logpoint…". `host` (the file pane)
    /// draws it.
    #[allow(clippy::too_many_arguments, reason = "one breakpoint, where it shows and who draws it")]
    pub fn edit_breakpoint(
        &self,
        path: &Path,
        line: u32,
        field: BreakpointField,
        position: Point<Pixels>,
        host: AnyWeakEntity,
        window: &mut Window,
        cx: &mut App,
    ) {
        open_condition(path, line, field, position, &self.overlay, &host, window, cx);
    }

    /// A right press on 1-based `line`'s number: its breakpoint's menu,
    /// placed by the line as a press on the breakpoint places it (frame
    /// "Run tab · debugger", Right-click a breakpoint); at `position` when
    /// the line isn't laid out. `false` when the line has none.
    pub fn breakpoint_menu(
        &self,
        path: &Path,
        line: u32,
        position: Point<Pixels>,
        host: AnyWeakEntity,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let enabled = store::store(cx)
            .read(cx)
            .breakpoints()
            .iter()
            .find(|spec| spec.line == line && super::model::path_key(&spec.path) == super::model::path_key(path))
            .map(|spec| spec.enabled);
        let Some(enabled) = enabled else { return false };
        let place = self.lane_row(line, cx).map_or(Placement::at(position), Placement::by_row);
        open_menu(path, line, enabled, place, &self.overlay, &host, window, cx);
        true
    }

    /// 1-based `line`'s piece of the debug lane in window coordinates, as
    /// the lane reports a press on it ([`DebugLaneClick::row`]).
    fn lane_row(&self, line: u32, cx: &App) -> Option<Bounds<Pixels>> {
        let editor = self.editor.upgrade()?;
        let editor = editor.read(cx);
        let lane_left = editor.gutter_geometry()?.lane_left;
        let rope = editor.text();
        let line = (line as usize).checked_sub(1).filter(|&line| line < rope.lines_len())?;
        let start = rope.line_start_offset(line);
        let caret = editor.range_to_bounds(&(start..start))?;
        Some(Bounds::new(point(editor.input_bounds().left() + lane_left, caret.top()), size(px(14.), caret.size.height)))
    }
}

fn on_lane_click(path: &Path, click: &DebugLaneClick, overlay: &Overlay, host: &AnyWeakEntity, window: &mut Window, cx: &mut App) {
    let line = click.line as u32 + 1;
    let store = store::store(cx);
    let existing = store
        .read(cx)
        .breakpoints()
        .iter()
        .find(|spec| spec.line == line && super::model::path_key(&spec.path) == super::model::path_key(path))
        .map(|spec| spec.enabled);
    match click.button {
        MouseButton::Right => match existing {
            Some(enabled) => open_menu(path, line, enabled, Placement::by_row(click.row), overlay, host, window, cx),
            None => open_condition(path, line, BreakpointField::Condition, Placement::by_row(click.row).card, overlay, host, window, cx),
        },
        _ if click.modifiers.shift => match existing {
            Some(enabled) => store.update(cx, |store, cx| store.set_enabled(path, line, !enabled, cx)),
            None => store.update(cx, |store, cx| store.toggle_breakpoint(path, line, cx)),
        },
        _ => store.update(cx, |store, cx| store.toggle_breakpoint(path, line, cx)),
    }
}

/// Where a breakpoint's menu opens (its `anchor` corner at `menu`) and
/// where its editor card opens from it.
#[derive(Clone, Copy)]
struct Placement {
    menu: Point<Pixels>,
    anchor: Anchor,
    card: Point<Pixels>,
}

impl Placement {
    /// At the pointer: a line number's menu.
    fn at(position: Point<Pixels>) -> Self {
        Self { menu: position, anchor: Anchor::TopLeft, card: position }
    }

    /// By the pressed row of the debug lane, as the design draws them: the
    /// menu above the line, its left edge 8px right of the dot's; the card
    /// 4px under the line, 24px right of the dot's left edge (frame "Run tab
    /// · debugger", Right-click a breakpoint and Breakpoint condition). The
    /// row starts 1px right of the dot's left edge.
    fn by_row(row: Bounds<Pixels>) -> Self {
        Self {
            menu: point(row.left() + px(7.), row.top() - px(7.)),
            anchor: Anchor::BottomLeft,
            card: point(row.left() + px(23.), row.bottom() + px(4.)),
        }
    }
}

/// A breakpoint's right-click menu (frame "Run tab · debugger", Right-click
/// a breakpoint): its condition or log message, disable, remove, and the
/// same for every breakpoint.
#[allow(clippy::too_many_arguments, reason = "one breakpoint, where it shows and who draws it")]
fn open_menu(
    path: &Path,
    line: u32,
    enabled: bool,
    place: Placement,
    overlay: &Overlay,
    host: &AnyWeakEntity,
    window: &mut Window,
    cx: &mut App,
) {
    let count = store::store(cx).read(cx).breakpoints().len();
    let edit = |field: BreakpointField| {
        let (path, overlay, host) = (path.to_path_buf(), Rc::downgrade(overlay), host.clone());
        move |window: &mut Window, cx: &mut App| {
            if let Some(overlay) = overlay.upgrade() {
                open_condition(&path, line, field, place.card, &overlay, &host, window, cx);
            }
        }
    };
    let (enable_path, remove_path) = (path.to_path_buf(), path.to_path_buf());
    let items = vec![
        MenuItem::new("Edit condition…").icon(IconName::Funnel).on_select(edit(BreakpointField::Condition)),
        MenuItem::new("Log a message instead").icon(IconName::Terminal).on_select(edit(BreakpointField::LogMessage)),
        MenuItem::new(if enabled { "Disable" } else { "Enable" }).icon(if enabled { IconName::Minus } else { IconName::Power }).on_select(
            move |_, cx| {
                store::store(cx).update(cx, |store, cx| store.set_enabled(&enable_path, line, !enabled, cx));
            },
        ),
        MenuItem::new("Remove").icon(IconName::X).kbd("F9").on_select(move |_, cx| {
            store::store(cx).update(cx, |store, cx| store.remove_breakpoint(&remove_path, line, cx));
        }),
        MenuItem::separator(),
        MenuItem::new("Disable all breakpoints").on_select(|_, cx| {
            let store = store::store(cx);
            let all: Vec<_> = store.read(cx).breakpoints().iter().map(|spec| (spec.path.clone(), spec.line)).collect();
            store.update(cx, |store, cx| {
                for (path, line) in all {
                    store.set_enabled(&path, line, false, cx);
                }
            });
        }),
        MenuItem::new("Remove all breakpoints").detail(count.to_string()).on_select(|_, cx| {
            store::store(cx).update(cx, |store, cx| store.remove_all_breakpoints(cx));
        }),
    ];
    let menu = cx.new(|cx| Menu::new(items, place.menu, place.anchor, window, cx).width(250.));
    let close_overlay = Rc::downgrade(overlay);
    let close_host = host.clone();
    let close_menu = menu.downgrade();
    let subscription = cx.subscribe(&menu, move |_, event: &MenuEvent, cx| {
        if !matches!(event, MenuEvent::Dismissed) {
            return;
        }
        // An item that opened the breakpoint editor has replaced the menu.
        if let Some(overlay) = close_overlay.upgrade() {
            let mut overlay = overlay.borrow_mut();
            if matches!(overlay.as_ref(), Some((Floating::Menu(open), _)) if open.downgrade() == close_menu) {
                overlay.take();
            }
        }
        redraw(&close_host, cx);
    });
    *overlay.borrow_mut() = Some((Floating::Menu(menu), subscription));
    redraw(host, cx);
}

/// The breakpoint editor for `line`'s `field` at `position`, drawn by `host`.
#[allow(clippy::too_many_arguments, reason = "one breakpoint, where it shows and who draws it")]
fn open_condition(
    path: &Path,
    line: u32,
    field: BreakpointField,
    position: Point<Pixels>,
    overlay: &Overlay,
    host: &AnyWeakEntity,
    window: &mut Window,
    cx: &mut App,
) {
    let path = path.to_path_buf();
    let editor = cx.new(|cx| ConditionEditor::new(path, line, field, position, window, cx));
    // Weak: the cell holds this subscription, and a callback that held the
    // cell would keep both, and the editor, for good after the pane is gone.
    let close_overlay = Rc::downgrade(overlay);
    let close_host = host.clone();
    let subscription = cx.subscribe(&editor, move |_, ConditionEvent::Closed, cx| {
        if let Some(overlay) = close_overlay.upgrade() {
            overlay.borrow_mut().take();
        }
        redraw(&close_host, cx);
    });
    *overlay.borrow_mut() = Some((Floating::Editor(editor), subscription));
    redraw(host, cx);
}

/// Ask `host` (the file pane) to draw again.
fn redraw(host: &AnyWeakEntity, cx: &mut App) {
    if let Some(host) = host.upgrade() {
        cx.notify(host.entity_id());
    }
}

/// "Add a breakpoint  F9" beside the ghost dot on the debug lane.
fn add_breakpoint_tooltip(cx: &App) -> AnyElement {
    let t = tokens(cx);
    // Drawn inside the editor, whose code font it would take.
    h_flex()
        .font_family(t.ui_font.clone())
        .gap(px(8.))
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .border_1()
        .border_color(t.border_default)
        .bg(t.tooltip_bg)
        .child(div().text_size(px(11.5)).line_height(px(14.)).text_color(t.text).child("Add a breakpoint"))
        .child(div().font_family(t.mono_font.clone()).text_size(px(11.)).line_height(px(15.)).text_color(t.text_muted).child("F9"))
        .into_any_element()
}

/// "⚠ Paused on a panic   ✦ Explain  ✦ Fix with AI", the message, and
/// where (frame "Run tab · debugger", Paused on a panic).
fn panic_card(card: &PanicCard, cx: &App) -> AnyElement {
    let t = tokens(cx);
    let ai = |id: &'static str, icon: IconName, size: f32, label: &'static str, fix: bool, t: &Tokens| {
        h_flex()
            .id(id)
            .flex_none()
            .gap(px(4.))
            .cursor_pointer()
            .child(Icon::new(icon).size(px(size)).text_color(t.purple))
            .child(div().text_size(px(12.)).text_color(t.purple).child(label))
            .on_click(move |_, window, cx| crate::pages::run::panic_action(fix, window, cx))
    };
    div()
        .size_full()
        .pt(px(4.))
        .pl(px(40.))
        .child(
            v_flex()
                // Drawn between the code's lines, whose font it would take.
                .font_family(t.ui_font.clone())
                // Rows 15, 16 and 15 tall, not the code's line height.
                .line_height(px(15.))
                .id("debug-panic-card")
                .block_mouse_except_scroll()
                .w(px(560.))
                .h(px(76.))
                .px(px(12.))
                .py(px(8.))
                .gap(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(with_alpha(t.red, 0x80))
                .bg(t.error_surface)
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .child(Icon::new(IconName::TriangleAlert).size(px(12.)).text_color(t.red))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(t.red).child("Paused on a panic"))
                        .child(div().flex_1())
                        .child(ai("debug-panic-explain", IconName::Sparkles, 13., "Explain", false, &t))
                        .child(ai("debug-panic-fix", IconName::WandSparkles, 14., "Fix with AI", true, &t)),
                )
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .font_family(t.mono_font.clone())
                        .line_height(px(16.))
                        .text_size(px(12.))
                        .text_color(t.error_text)
                        .child(card.message.clone()),
                )
                .child(
                    div().w_full().truncate().text_size(px(12.)).text_color(t.text_secondary).child(format!("Panicked at {}", card.place)),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // `super::*` brings in `gpui::test` (through `gpui_kit::*`); these are
    // plain tests.
    use core::prelude::v1::test;

    use super::*;
    use crate::chrome::floating;

    #[test]
    fn a_pane_closed_with_its_breakpoint_editor_open_lets_go_of_it() {
        let cx = gpui_test::TestAppContext::single();
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.open_window(WindowOptions::default(), |window, cx| {
                cx.new(|cx| EditorState::new(window, cx).default_value("int total = 0;\n"))
            })
            .expect("the test platform opens windows")
        });
        // What the pane holds: the cell its lane handler fills.
        let overlay: Overlay = Rc::new(RefCell::new(None));
        let entered = |cx: &mut App| window.update(cx, |_, window, cx| floating::entered(window, cx)).expect("the window is open");
        let editor = cx.update(|cx| {
            let host = window.entity(cx).expect("the window is open").downgrade().into();
            let click = DebugLaneClick {
                line: 0,
                button: MouseButton::Right,
                position: point(px(20.), px(8.)),
                modifiers: Modifiers::default(),
                row: Bounds::new(point(px(14.), px(0.)), size(px(14.), px(20.))),
            };
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| on_lane_click(Path::new("src/main.c"), &click, &overlay, &host, window, cx))
                .expect("the window is open");
            overlay
                .borrow()
                .as_ref()
                .and_then(|(floating, _)| match floating {
                    Floating::Editor(editor) => Some(editor.downgrade()),
                    Floating::Menu(_) => None,
                })
                .expect("a right click opens the editor")
        });
        cx.run_until_parked();
        assert_eq!(cx.update(entered), [floating::Kind::BreakpointEditor]);

        // The file is closed from the palette: no press outside the
        // editor closed it first.
        cx.update(|_| drop(overlay));
        cx.run_until_parked();
        assert!(cx.update(|_| editor.upgrade().is_none()), "the breakpoint editor outlives its pane");
        assert_eq!(cx.update(entered), []);
    }
}
