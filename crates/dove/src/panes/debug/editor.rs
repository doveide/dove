//! A file pane's share of the debugger: breakpoint marks in the gutter's
//! debug lane (a click toggles one, Shift+click turns it off and on, a
//! right-click edits its condition, hit count or log message), the
//! execution pointer and the tinted line it is on, and inline values while
//! paused. Breakpoints follow edits: when lines move, the store learns
//! where its breakpoints went.

use std::{cell::RefCell, path::Path, rc::Rc};

use gpui_kit::component::input::{
    DebugLaneClick, DebugMark, DebugMarkCollection, DebugMarkKind, EditorState, InlineValue, InlineValueCollection,
    LineBackground, RopeExt as _,
};
use gpui_kit::*;

use super::{
    condition::{self, ConditionEditor, ConditionEvent},
    inline,
    model::{BreakpointField, BreakpointKind},
    store,
};
use crate::{
    panes::{language_for, line_fade::LineFade},
    theme::tokens,
};

/// Lines above the stopped line read for inline values.
const INLINE_WINDOW: usize = 400;

type Overlay = Rc<RefCell<Option<(Entity<ConditionEditor>, Subscription)>>>;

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
}

impl EditorDebug {
    /// Set up the lane for `path` in `editor`; `host` is redrawn when the
    /// breakpoint editor opens or closes.
    pub fn new(path: &Path, editor: &Entity<EditorState>, host: AnyWeakEntity, cx: &mut App) -> Self {
        let t = tokens(cx);
        let overlay: Overlay = Rc::new(RefCell::new(None));
        let click_path = path.to_path_buf();
        let click_overlay = overlay.clone();
        let handler: Rc<dyn Fn(&DebugLaneClick, &mut Window, &mut App)> = Rc::new(move |click, window, cx| {
            on_lane_click(&click_path, click, &click_overlay, &host, window, cx)
        });
        let (marks, values, current_line) = editor.update(cx, |editor, cx| {
            editor.set_debug_lane_click(Some(handler));
            editor.set_debug_lane_hover_color(Some(t.danger.opacity(0.3)));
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
        for (line, top) in &pointers {
            let kind = if *top { DebugMarkKind::ExecutionPointer } else { DebugMarkKind::FramePointer };
            drawn.push(DebugMark::new(line_range(*line), kind, t.accent));
            backgrounds.push(LineBackground::new(
                line_range(*line),
                t.accent.opacity(if *top { 0.10 } else { 0.06 }),
            ));
        }
        self.marks.set(drawn, cx);
        self.current_line.set(backgrounds, cx);

        let mut values = Vec::new();
        if let Some((line, variables)) = frame_values.filter(|(line, _)| *line > 0) {
            let stop = (line as usize - 1).min(lines - 1);
            let first = stop.saturating_sub(INLINE_WINDOW);
            let text: Vec<String> = (first..=stop)
                .map(|row| rope.slice_line(row).to_string().trim_end_matches(['\n', '\r']).to_owned())
                .collect();
            let borrowed: Vec<&str> = text.iter().map(String::as_str).collect();
            let language = language_for(path);
            for (row, parts) in inline::inline_values(&borrowed, stop - first, &variables, language) {
                let range = line_range((first + row) as u32 + 1);
                values.push(InlineValue::new(range, parts.join("   ")).with_color(t.text_muted));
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
        let moved: Vec<u32> = self
            .marks
            .get(cx)
            .iter()
            .take(self.lines.len())
            .map(|mark| rope.offset_to_point(mark.range().start).row as u32 + 1)
            .collect();
        if moved.len() == self.lines.len() && moved != self.lines {
            self.lines = moved.clone();
            let path = path.to_path_buf();
            store::store(cx).update(cx, |store, cx| store.relocate(&path, &moved, cx));
        }
    }

    /// The breakpoint editor card, while open.
    pub fn overlay(&self, cx: &App) -> Option<AnyElement> {
        let overlay = self.overlay.borrow();
        let (editor, _) = overlay.as_ref()?;
        Some(condition::overlay(editor, cx).into_any_element())
    }

    /// F9: add or remove a breakpoint on the cursor's line.
    pub fn toggle_at_cursor(path: &Path, editor: &Entity<EditorState>, cx: &mut App) {
        let line = editor.read(cx).cursor_position().line + 1;
        let path = path.to_path_buf();
        store::store(cx).update(cx, |store, cx| store.toggle_breakpoint(&path, line, cx));
    }
}

fn on_lane_click(path: &Path, click: &DebugLaneClick, overlay: &Overlay, host: &AnyWeakEntity, window: &mut Window, cx: &mut App) {
    let line = click.line as u32 + 1;
    let store = store::store(cx);
    match click.button {
        MouseButton::Right => {
            let path = path.to_path_buf();
            let editor = cx.new(|cx| ConditionEditor::new(path, line, BreakpointField::Condition, click.position, window, cx));
            // Weak: the cell holds this subscription, and a callback that
            // held the cell would keep both, and the editor, for good
            // after the pane is gone.
            let close_overlay = Rc::downgrade(overlay);
            let close_host = host.clone();
            let subscription = cx.subscribe(&editor, move |_, ConditionEvent::Closed, cx| {
                if let Some(overlay) = close_overlay.upgrade() {
                    overlay.borrow_mut().take();
                }
                redraw(&close_host, cx);
            });
            *overlay.borrow_mut() = Some((editor, subscription));
            redraw(host, cx);
        }
        _ if click.modifiers.shift => {
            let enabled = store
                .read(cx)
                .breakpoints()
                .iter()
                .find(|spec| spec.line == line && super::model::path_key(&spec.path) == super::model::path_key(path))
                .map(|spec| spec.enabled);
            match enabled {
                Some(enabled) => store.update(cx, |store, cx| store.set_enabled(path, line, !enabled, cx)),
                None => store.update(cx, |store, cx| store.toggle_breakpoint(path, line, cx)),
            }
        }
        _ => store.update(cx, |store, cx| store.toggle_breakpoint(path, line, cx)),
    }
}

/// Ask `host` (the file pane) to draw again.
fn redraw(host: &AnyWeakEntity, cx: &mut App) {
    if let Some(host) = host.upgrade() {
        cx.notify(host.entity_id());
    }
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
            cx.open_window(WindowOptions::default(), |window, cx| cx.new(|cx| EditorState::new(window, cx).default_value("int total = 0;\n")))
                .expect("the test platform opens windows")
        });
        // What the pane holds: the cell its lane handler fills.
        let overlay: Overlay = Rc::new(RefCell::new(None));
        let entered = |cx: &mut App| window.update(cx, |_, window, cx| floating::entered(window, cx)).expect("the window is open");
        let editor = cx.update(|cx| {
            let host = window.entity(cx).expect("the window is open").downgrade().into();
            let click = DebugLaneClick { line: 0, button: MouseButton::Right, position: point(px(20.), px(8.)), modifiers: Modifiers::default() };
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| on_lane_click(Path::new("src/main.c"), &click, &overlay, &host, window, cx))
                .expect("the window is open");
            overlay.borrow().as_ref().map(|(editor, _)| editor.downgrade()).expect("a right click opens the editor")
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
