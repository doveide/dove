//! [`GpuiEditorAdapter`]: connects [`dove_vim::VimEngine`] to `EditorState` and `TextareaState`.

use std::ops::Range;

use dove_commands::CommandInvocation;
use dove_types::KeyContext as DoveKeyContext;
use dove_vim::{
    AtomicSpan, ClipboardOption, EditorBuffer, FeedResult, RegisterEntry, SyntaxObjectKind, VimEffect, VimEngine, VimKey, VimMode,
};
use gpui_kit::component::input::{EditorState, Rope, RopeExt as _, TextareaState};
use gpui_kit::*;

use super::{GlobalVimShared, cursor_shape_to_gpui, syntax_object_to_gpui, vim_key_from_gpui};

/// Read-only [`EditorBuffer`] view over a `gpui-base` [`EditorState`].
struct EditorBufferView<'a> {
    state: &'a EditorState,
}

/// Read-only [`EditorBuffer`] view over a `gpui-base` [`TextareaState`] (used by the composer).
struct TextareaBufferView<'a> {
    state: &'a TextareaState,
}

fn rope_line_count(rope: &Rope) -> usize {
    rope.lines_len().max(1)
}

fn rope_line_to_offset(rope: &Rope, line: usize) -> usize {
    let clamped = line.min(rope_line_count(rope).saturating_sub(1));
    rope.line_start_offset(clamped)
}

fn rope_offset_to_line(rope: &Rope, offset: usize) -> usize {
    rope.offset_to_point(offset.min(rope.len())).row
}

fn rope_line_range(rope: &Rope, line: usize) -> Range<usize> {
    let clamped = line.min(rope_line_count(rope).saturating_sub(1));
    let start = rope.line_start_offset(clamped);
    let mut end = rope.line_end_offset(clamped);
    if end > start && rope.is_char_boundary(end - 1) && rope.char_at(end - 1) == Some('\r') {
        end -= 1;
    }
    start..end
}

fn rope_text_slice(rope: &Rope, range: Range<usize>) -> String {
    let len = rope.len();
    let mut start = range.start.min(len);
    while start > 0 && !rope.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = range.end.min(len).max(start);
    while end < len && !rope.is_char_boundary(end) {
        end += 1;
    }
    rope.slice(start..end).to_string()
}

fn rope_char_at(rope: &Rope, offset: usize) -> Option<char> {
    if offset >= rope.len() || !rope.is_char_boundary(offset) {
        return None;
    }
    rope.char_at(offset)
}

fn rope_prev_char_boundary(rope: &Rope, offset: usize) -> usize {
    let mut pos = offset.min(rope.len());
    if pos == 0 {
        return 0;
    }
    pos -= 1;
    while pos > 0 && !rope.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn rope_next_char_boundary(rope: &Rope, offset: usize) -> usize {
    let pos = offset.min(rope.len());
    if pos >= rope.len() {
        return rope.len();
    }
    let ch_len = rope.char_at(pos).map_or(1, char::len_utf8);
    (pos + ch_len).min(rope.len())
}

impl EditorBuffer for EditorBufferView<'_> {
    fn len(&self) -> usize {
        self.state.text().len()
    }

    fn line_count(&self) -> usize {
        rope_line_count(self.state.text())
    }

    fn line_to_offset(&self, line: usize) -> usize {
        rope_line_to_offset(self.state.text(), line)
    }

    fn offset_to_line(&self, offset: usize) -> usize {
        rope_offset_to_line(self.state.text(), offset)
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        rope_line_range(self.state.text(), line)
    }

    fn text_slice(&self, range: Range<usize>) -> String {
        rope_text_slice(self.state.text(), range)
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        rope_char_at(self.state.text(), offset)
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        rope_prev_char_boundary(self.state.text(), offset)
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        rope_next_char_boundary(self.state.text(), offset)
    }

    fn cursor(&self) -> usize {
        self.state.cursor()
    }

    fn selections(&self) -> Vec<Range<usize>> {
        self.state.selection_ranges()
    }

    fn preferred_column(&self) -> Option<usize> {
        self.state.preferred_column()
    }

    fn visible_lines(&self) -> Range<usize> {
        self.state.visible_row_range().unwrap_or(0..rope_line_count(self.state.text()))
    }

    fn atomic_spans(&self) -> Vec<AtomicSpan> {
        self.state.inline_token_spans().iter().map(|span| AtomicSpan::new(span.range())).collect()
    }

    fn syntax_node_range(&self, offset: usize, kind: SyntaxObjectKind, inner: bool) -> Option<Range<usize>> {
        self.state.syntax_node_range(offset, syntax_object_to_gpui(kind), inner)
    }
}

impl EditorBuffer for TextareaBufferView<'_> {
    fn len(&self) -> usize {
        self.state.text().len()
    }

    fn line_count(&self) -> usize {
        rope_line_count(self.state.text())
    }

    fn line_to_offset(&self, line: usize) -> usize {
        rope_line_to_offset(self.state.text(), line)
    }

    fn offset_to_line(&self, offset: usize) -> usize {
        rope_offset_to_line(self.state.text(), offset)
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        rope_line_range(self.state.text(), line)
    }

    fn text_slice(&self, range: Range<usize>) -> String {
        rope_text_slice(self.state.text(), range)
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        rope_char_at(self.state.text(), offset)
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        rope_prev_char_boundary(self.state.text(), offset)
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        rope_next_char_boundary(self.state.text(), offset)
    }

    fn cursor(&self) -> usize {
        self.state.cursor()
    }

    fn selections(&self) -> Vec<Range<usize>> {
        self.state.selection_ranges()
    }

    fn preferred_column(&self) -> Option<usize> {
        self.state.preferred_column()
    }

    fn visible_lines(&self) -> Range<usize> {
        self.state.visible_row_range().unwrap_or(0..rope_line_count(self.state.text()))
    }

    fn atomic_spans(&self) -> Vec<AtomicSpan> {
        self.state.inline_token_spans().iter().map(|span| AtomicSpan::new(span.range())).collect()
    }
}

/// Thin GPUI adapter owning one [`VimEngine`] per editor/composer instance.
#[derive(Default)]
pub struct GpuiEditorAdapter {
    engine: VimEngine,
    last_yank_highlight: Option<(Vec<Range<usize>>, u32)>,
    pending_yank_highlight: Option<(Vec<Range<usize>>, u32)>,
    timeout_generation: u64,
    pending_timeout_ms: Option<u32>,
}

impl GpuiEditorAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> VimMode {
        self.engine.mode()
    }

    pub fn engine(&self) -> &VimEngine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut VimEngine {
        &mut self.engine
    }

    /// Monotonic generation bumped on every keystroke so stale mapping timeouts never fire.
    pub fn timeout_generation(&self) -> u64 {
        self.timeout_generation
    }

    /// Take any `(generation, ms)` mapping timeout armed by the most recent keystroke.
    pub fn take_armed_timeout(&mut self) -> Option<(u64, u32)> {
        self.pending_timeout_ms.take().map(|ms| (self.timeout_generation, ms))
    }

    /// Take any yank highlight flash emitted by the most recent keystroke or timeout.
    pub fn take_yank_highlight(&mut self) -> Option<(Vec<Range<usize>>, u32)> {
        self.pending_yank_highlight.take()
    }

    /// True if Vim is currently in a mode or pending state where Escape should be consumed by Vim
    /// rather than falling through to higher-level app/composer Escape handlers.
    pub fn will_consume_escape(&self) -> bool {
        self.engine.mode() != VimMode::Normal || self.engine.has_pending()
    }

    /// Crisp pill text for the editor header (e.g. `"NORMAL"`, `"NORMAL 2d"`, `"INSERT"`, `"V-BLOCK"`).
    pub fn mode_pill(&self) -> String {
        let base = self.engine.mode().pill_label();
        let pending = self.engine.pending_display();
        if pending.is_empty() { base.to_string() } else { format!("{base} {pending}") }
    }

    /// Build a GPUI [`KeyContext`] from `base` enriched with `VimControl` (when Vim is active
    /// outside Insert mode) and `vim_mode = <mode>` whenever `enabled` is `true`.
    pub fn key_context(&self, base: &str, enabled: bool) -> KeyContext {
        let mut ctx = KeyContext::parse(base).unwrap_or_default();
        if enabled {
            let mode = self.engine.mode();
            if mode.is_vim_control() {
                ctx.add("VimControl");
            }
            ctx.set("vim_mode", mode.context_value());
        }
        ctx
    }

    /// Synchronize an [`EditorState`]'s cursor shape and text-input blocking flag with Vim state.
    pub fn sync_editor(&self, enabled: bool, editor: &Entity<EditorState>, cx: &mut App) {
        let mode = self.engine.mode();
        editor.update(cx, |state, cx| {
            if enabled {
                state.set_cursor_shape(cursor_shape_to_gpui(mode.cursor_shape()), cx);
                state.set_block_text_input(mode.blocks_text_input());
            } else {
                state.set_cursor_shape(gpui_kit::component::input::CursorShape::Bar, cx);
                state.set_block_text_input(false);
            }
        });
    }

    /// Synchronize a [`TextareaState`]'s cursor shape and text-input blocking flag with Vim state.
    pub fn sync_textarea(&self, enabled: bool, textarea: &Entity<TextareaState>, cx: &mut App) {
        let mode = self.engine.mode();
        textarea.update(cx, |state, cx| {
            if enabled {
                state.set_cursor_shape(cursor_shape_to_gpui(mode.cursor_shape()), cx);
                state.set_block_text_input(mode.blocks_text_input());
            } else {
                state.set_cursor_shape(gpui_kit::component::input::CursorShape::Bar, cx);
                state.set_block_text_input(false);
            }
        });
    }

    /// Handle a keystroke targeted at an [`EditorState`] using a default `Editor` context.
    ///
    /// Returns `true` when Vim consumed the keystroke (caller must stop propagation and call
    /// `window.prevent_default()`); returns `false` for IME composition in Insert/Replace,
    /// idle Normal Escape, or non-Vim app chords.
    pub fn handle_key_down_editor(
        &mut self,
        event: &KeyDownEvent,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let ctx = self.default_dove_context();
        self.handle_key_down_editor_in_context(event, editor, &ctx, window, cx)
    }

    /// Handle a keystroke targeted at an [`EditorState`] against an explicit focus context stack.
    pub fn handle_key_down_editor_in_context(
        &mut self,
        event: &KeyDownEvent,
        editor: &Entity<EditorState>,
        context: &[DoveKeyContext],
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        // IME safety: never intercept keys while an IME preedit is active in Insert/Replace mode.
        if editor.read(cx).is_composing() && matches!(self.engine.mode(), VimMode::Insert | VimMode::Replace) {
            return false;
        }
        let Some(vim_key) = vim_key_from_gpui(&event.keystroke) else {
            return false;
        };
        // Bump generation immediately so any in-flight prefix timer is invalidated.
        self.timeout_generation = self.timeout_generation.wrapping_add(1);
        self.pending_timeout_ms = None;

        if self.engine.key_may_read_clipboard(vim_key, &cx.default_global::<GlobalVimShared>().shared, context) {
            sync_system_clipboard_into_shared(cx);
        }

        let mut shared = std::mem::take(&mut cx.default_global::<GlobalVimShared>().shared);
        let (result, effects) = {
            let state = editor.read(cx);
            let view = EditorBufferView { state };
            self.engine.feed_key_in_context(vim_key, &view, &mut shared, context)
        };
        cx.default_global::<GlobalVimShared>().shared = shared;

        if !effects.is_empty() {
            self.apply_effects_editor(editor, &effects, window, cx);
        }
        result == FeedResult::Handled
    }

    /// Flush buffered mapping keys on an [`EditorState`] when the armed `timeout_ms` timer expires.
    pub fn handle_timeout_editor(
        &mut self,
        editor: &Entity<EditorState>,
        context: &[DoveKeyContext],
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        self.pending_timeout_ms = None;
        if self.engine.pending_may_read_clipboard(&cx.default_global::<GlobalVimShared>().shared, context) {
            sync_system_clipboard_into_shared(cx);
        }
        let mut shared = std::mem::take(&mut cx.default_global::<GlobalVimShared>().shared);
        let mut effects = Vec::new();
        let result = {
            let state = editor.read(cx);
            let view = EditorBufferView { state };
            self.engine.on_timeout_in_context(&view, &mut shared, context, &mut effects)
        };
        cx.default_global::<GlobalVimShared>().shared = shared;

        if !effects.is_empty() {
            self.apply_effects_editor(editor, &effects, window, cx);
        }
        result == FeedResult::Handled
    }

    /// Flush buffered mapping keys on a [`TextareaState`] when the armed `timeout_ms` timer expires.
    pub fn handle_timeout_textarea(&mut self, textarea: &Entity<TextareaState>, window: &mut Window, cx: &mut App) -> bool {
        self.pending_timeout_ms = None;
        let ctx = self.default_dove_context();
        if self.engine.pending_may_read_clipboard(&cx.default_global::<GlobalVimShared>().shared, &ctx) {
            sync_system_clipboard_into_shared(cx);
        }
        let mut shared = std::mem::take(&mut cx.default_global::<GlobalVimShared>().shared);
        let mut effects = Vec::new();
        let result = {
            let state = textarea.read(cx);
            let view = TextareaBufferView { state };
            self.engine.on_timeout(&view, &mut shared, &mut effects)
        };
        cx.default_global::<GlobalVimShared>().shared = shared;

        if !effects.is_empty() {
            self.apply_effects_textarea(textarea, &effects, window, cx);
        }
        result == FeedResult::Handled
    }

    fn default_dove_context(&self) -> Vec<DoveKeyContext> {
        let mut ws = DoveKeyContext::new();
        ws.add("Workspace");
        let mut ed = DoveKeyContext::new();
        ed.add("DoveFile");
        ed.add("Editor");
        let mode = self.engine.mode();
        if mode.is_vim_control() {
            ed.add("VimControl");
        }
        ed.set("vim_mode", mode.context_value());
        vec![ws, ed]
    }

    /// Handle a keystroke targeted at a [`TextareaState`] (such as the agent composer).
    pub fn handle_key_down_textarea(
        &mut self,
        event: &KeyDownEvent,
        textarea: &Entity<TextareaState>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if textarea.read(cx).is_composing() && matches!(self.engine.mode(), VimMode::Insert | VimMode::Replace) {
            return false;
        }
        let Some(vim_key) = vim_key_from_gpui(&event.keystroke) else {
            return false;
        };
        self.timeout_generation = self.timeout_generation.wrapping_add(1);
        self.pending_timeout_ms = None;
        let ctx = self.default_dove_context();
        if self.engine.key_may_read_clipboard(vim_key, &cx.default_global::<GlobalVimShared>().shared, &ctx) {
            sync_system_clipboard_into_shared(cx);
        }

        let mut shared = std::mem::take(&mut cx.default_global::<GlobalVimShared>().shared);
        let (result, effects) = {
            let state = textarea.read(cx);
            let view = TextareaBufferView { state };
            self.engine.feed_key(vim_key, &view, &mut shared)
        };
        cx.default_global::<GlobalVimShared>().shared = shared;

        if !effects.is_empty() {
            self.apply_effects_textarea(textarea, &effects, window, cx);
        }
        result == FeedResult::Handled
    }

    /// Execute a programmatic sequence of [`VimKey`]s on an [`EditorState`].
    pub fn send_keys_editor(&mut self, seq: &[VimKey], editor: &Entity<EditorState>, window: &mut Window, cx: &mut App) {
        let mut shared = std::mem::take(&mut cx.default_global::<GlobalVimShared>().shared);
        for &key in seq {
            let (res, mut effects) = {
                let state = editor.read(cx);
                let view = EditorBufferView { state };
                self.engine.feed_key(key, &view, &mut shared)
            };
            if res == FeedResult::Unhandled && self.engine.mode() == VimMode::Insert {
                let state = editor.read(cx);
                let cur = state.cursor();
                if let dove_vim::VimKeyCode::Char(ch) = key.code
                    && key.is_unmodified_or_shift()
                {
                    let s = ch.to_string();
                    let next = cur + s.len();
                    let range = next..next;
                    effects.push(VimEffect::Edit { range: cur..cur, text: s });
                    effects.push(VimEffect::SetSelections { selections: vec![range], preferred_column: None, preserve_zero_width: false });
                }
            }
            if !effects.is_empty() {
                self.apply_effects_editor(editor, &effects, window, cx);
            }
        }
        cx.default_global::<GlobalVimShared>().shared = shared;
    }

    /// Notify Vim that external/agent edits changed `range` to `new_len` bytes so marks adjust.
    pub fn on_text_changed(&mut self, range: Range<usize>, new_len: usize, cx: &mut App) {
        let shared = &mut cx.default_global::<GlobalVimShared>().shared;
        self.engine.text_changed(range, new_len, shared);
    }

    /// Last yank highlight range/duration recorded by this adapter.
    pub fn last_yank_highlight(&self) -> Option<&(Vec<Range<usize>>, u32)> {
        self.last_yank_highlight.as_ref()
    }

    /// Apply a batch of [`VimEffect`]s atomically to an [`EditorState`].
    pub fn apply_effects_editor(&mut self, editor: &Entity<EditorState>, effects: &[VimEffect], window: &mut Window, cx: &mut App) {
        let mut clipboard_writes = Vec::new();
        let mut commands = Vec::new();
        let mut last_yank = None;
        let mut armed_timeout = None;

        editor.update(cx, |state, cx| {
            apply_effects_to_state!(state, effects, window, cx, clipboard_writes, commands, last_yank, armed_timeout);
        });

        if let Some(ms) = armed_timeout {
            self.pending_timeout_ms = Some(ms);
        }
        if let Some(yank) = last_yank {
            self.last_yank_highlight = Some(yank.clone());
            self.pending_yank_highlight = Some(yank);
        }
        for text in clipboard_writes {
            cx.default_global::<GlobalVimShared>().last_system_clipboard = Some(text.clone());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        for (action, args) in commands {
            let invocation = CommandInvocation { id: action.into(), args };
            let _ = crate::commands::dispatch_invocation(&invocation, window, cx);
        }
    }

    /// Apply a batch of [`VimEffect`]s atomically to a [`TextareaState`].
    pub fn apply_effects_textarea(&mut self, textarea: &Entity<TextareaState>, effects: &[VimEffect], window: &mut Window, cx: &mut App) {
        let mut clipboard_writes = Vec::new();
        let mut commands = Vec::new();
        let mut last_yank = None;
        let mut armed_timeout = None;

        textarea.update(cx, |state, cx| {
            apply_effects_to_state!(state, effects, window, cx, clipboard_writes, commands, last_yank, armed_timeout);
        });

        if let Some(ms) = armed_timeout {
            self.pending_timeout_ms = Some(ms);
        }
        if let Some(yank) = last_yank {
            self.last_yank_highlight = Some(yank.clone());
            self.pending_yank_highlight = Some(yank);
        }
        for text in clipboard_writes {
            cx.default_global::<GlobalVimShared>().last_system_clipboard = Some(text.clone());
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        for (action, args) in commands {
            let invocation = CommandInvocation { id: action.into(), args };
            let _ = crate::commands::dispatch_invocation(&invocation, window, cx);
        }
    }
}

/// Mirror external OS clipboard text into `+` (and `"` when `vim.clipboard == "system"`)
/// whenever the OS clipboard changed outside of Vim's own yanks.
fn sync_system_clipboard_into_shared(cx: &mut App) {
    let Some(sys_text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return;
    };
    let global = cx.default_global::<GlobalVimShared>();
    if global.last_system_clipboard.as_deref() == Some(sys_text.as_str()) {
        return;
    }
    global.last_system_clipboard = Some(sys_text.clone());
    let entry = RegisterEntry::new(sys_text, false);
    global.shared.set_register('+', entry.clone());
    if global.shared.clipboard == ClipboardOption::System {
        global.shared.set_register('"', entry);
    }
}

macro_rules! apply_effects_to_state {
    ($state:expr, $effects:expr, $window:expr, $cx:expr, $clipboard_writes:expr, $commands:expr, $last_yank:expr, $armed_timeout:expr) => {{
        let mut i = 0;
        while i < $effects.len() {
            if matches!($effects[i], VimEffect::Edit { .. }) {
                let mut edits: Vec<(Range<usize>, String)> = Vec::new();
                while i < $effects.len() {
                    if let VimEffect::Edit { range, text } = &$effects[i] {
                        edits.push((range.clone(), text.clone()));
                        i += 1;
                    } else {
                        break;
                    }
                }
                $state.apply_edits_atomic(&edits, $window, $cx);
                continue;
            }
            match &$effects[i] {
                VimEffect::Edit { .. } => unreachable!(),
                VimEffect::SetSelections { selections, preferred_column, preserve_zero_width } => {
                    $state.set_selections(selections.clone(), *preserve_zero_width, $window, $cx);
                    $state.set_preferred_column(*preferred_column);
                }
                VimEffect::BeginUndoGroup => $state.begin_undo_group(),
                VimEffect::CommitUndoGroup => $state.commit_undo_group(),
                VimEffect::BreakUndoCoalescing => $state.break_undo_coalescing(),
                VimEffect::Undo => {
                    $state.undo_once($window, $cx);
                }
                VimEffect::Redo => {
                    $state.redo_once($window, $cx);
                }
                VimEffect::SetCursorShape(shape) => {
                    $state.set_cursor_shape(cursor_shape_to_gpui(*shape), $cx);
                }
                VimEffect::SetBlockTextInput(block) => {
                    $state.set_block_text_input(*block);
                }
                VimEffect::ModeChanged(_) | VimEffect::SetRegister { .. } => {}
                VimEffect::ArmTimeout { ms } => {
                    $armed_timeout = Some(*ms);
                }
                VimEffect::HighlightYank { ranges, duration_ms } => {
                    $last_yank = Some((ranges.clone(), *duration_ms));
                }
                VimEffect::YankToSystemClipboard { text } => {
                    $clipboard_writes.push(text.clone());
                }
                VimEffect::AppCommand { action, args, .. } => {
                    $commands.push((action.clone(), args.clone()));
                }
            }
            i += 1;
        }
    }};
}
use apply_effects_to_state;

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use dove_types::CursorShape as DoveCursorShape;
    use dove_vim::VimShared;
    use gpui_kit::component::input::{CursorShape as GpuiCursorShape, InlineToken, SyntaxObjectKind as GpuiSyntaxObjectKind};

    use super::*;

    #[test]
    fn cursor_shape_and_key_conversions_roundtrip() {
        for shape in [DoveCursorShape::Bar, DoveCursorShape::Block, DoveCursorShape::Underline, DoveCursorShape::HollowBlock] {
            assert_eq!(crate::vim::cursor_shape_from_gpui(cursor_shape_to_gpui(shape)), shape);
        }
        assert_eq!(syntax_object_to_gpui(SyntaxObjectKind::Function), GpuiSyntaxObjectKind::Function);
        assert_eq!(syntax_object_to_gpui(SyntaxObjectKind::Class), GpuiSyntaxObjectKind::Class);
        assert_eq!(syntax_object_to_gpui(SyntaxObjectKind::Argument), GpuiSyntaxObjectKind::Argument);
        assert_eq!(syntax_object_to_gpui(SyntaxObjectKind::Scope), GpuiSyntaxObjectKind::Scope);

        let ks = Keystroke::parse("ctrl-v").unwrap();
        assert_eq!(vim_key_from_gpui(&ks), Some(VimKey::ctrl('v')));
        let esc = Keystroke::parse("escape").unwrap();
        assert_eq!(vim_key_from_gpui(&esc), Some(VimKey::escape()));
    }

    #[test]
    fn key_context_emits_vim_control_and_vim_mode() {
        let mut adapter = GpuiEditorAdapter::new();
        // Disabled: no Vim entries emitted.
        let disabled = adapter.key_context("DoveFile Editor", false);
        assert_eq!(disabled, KeyContext::parse("DoveFile Editor").unwrap());

        // Enabled in Normal: VimControl + vim_mode=normal.
        let normal = adapter.key_context("DoveFile Editor", true);
        let mut expected = KeyContext::parse("DoveFile Editor").unwrap();
        expected.add("VimControl");
        expected.set("vim_mode", "normal");
        assert_eq!(normal, expected);

        // Insert mode: vim_mode=insert and NO VimControl.
        let buf = dove_vim::StringBuffer::new("hello");
        let mut shared = VimShared::new();
        let _ = adapter.engine_mut().feed_key(VimKey::char('i'), &buf, &mut shared);
        let insert = adapter.key_context("DoveFile Editor", true);
        let mut expected_ins = KeyContext::parse("DoveFile Editor").unwrap();
        expected_ins.set("vim_mode", "insert");
        assert_eq!(insert, expected_ins);
    }

    fn key_down(spec: &'static str) -> KeyDownEvent {
        KeyDownEvent { keystroke: Keystroke::parse(spec).unwrap(), is_held: false, prefer_character_input: false }
    }

    #[gpui_test::test]
    fn gpui_editor_adapter_hooks_syntax_objects_ime_and_atomic_chips(cx: &mut gpui_test::TestAppContext) {
        let window = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::init(crate::theme::ThemeKey::dark(), cx);
            crate::vim::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(0.), px(0.)), size(px(420.), px(320.))))),
                ..WindowOptions::default()
            };
            cx.open_window(options, |window, cx| {
                let editor = cx.new(|cx| EditorState::new(window, cx).language("rust"));
                let textarea = cx.new(|cx| TextareaState::new(window, cx));
                cx.new(|_| Harness { editor, textarea })
            })
            .expect("test window opens")
        });

        let (editor, textarea) = cx.update(|cx| {
            let h = window.read(cx).expect("window open");
            (h.editor.clone(), h.textarea.clone())
        });

        cx.update(|cx| {
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    // First draw attaches the tree-sitter highlighter factory via `Editor::render`.
                    window.draw(cx).clear(cx);

                    // 1. Test syntax_node_range on Rust code via tree-sitter InputHighlighter.
                    let src = "fn add(first: i32, second: i32) -> i32 {\n    first + second\n}\n\nstruct Foo {\n    x: i32,\n}\n";
                    editor.update(cx, |ed, cx| {
                        ed.set_highlighter("rust", cx);
                        ed.set_value(src, window, cx);
                    });
                    window.draw(cx).clear(cx);

                    let body_offset = src.find("first + second").unwrap();
                    let fn_outer = editor.read(cx).syntax_node_range(body_offset, GpuiSyntaxObjectKind::Function, false).unwrap();
                    assert_eq!(&src[fn_outer], "fn add(first: i32, second: i32) -> i32 {\n    first + second\n}");

                    let fn_inner = editor.read(cx).syntax_node_range(body_offset, GpuiSyntaxObjectKind::Function, true).unwrap();
                    assert_eq!(&src[fn_inner], "\n    first + second\n");

                    let arg_offset = src.find("first: i32").unwrap() + 1;
                    let arg_inner = editor.read(cx).syntax_node_range(arg_offset, GpuiSyntaxObjectKind::Argument, true).unwrap();
                    assert_eq!(&src[arg_inner], "first: i32");
                    let arg_outer = editor.read(cx).syntax_node_range(arg_offset, GpuiSyntaxObjectKind::Argument, false).unwrap();
                    assert_eq!(&src[arg_outer], "first: i32, ");

                    let struct_offset = src.find("x: i32").unwrap();
                    let cls_outer = editor.read(cx).syntax_node_range(struct_offset, GpuiSyntaxObjectKind::Class, false).unwrap();
                    assert_eq!(&src[cls_outer], "struct Foo {\n    x: i32,\n}");

                    // Multibyte UTF-8 arguments straddling the ±32-byte separator scan window must never panic.
                    let mb_src = format!("fn mb() {{\n    call(\"{}\", arg_one, \"{}\");\n}}\n", "日本語".repeat(12), "🚀🦀".repeat(12));
                    editor.update(cx, |ed, cx| {
                        ed.set_value(&mb_src, window, cx);
                    });
                    window.draw(cx).clear(cx);
                    let mb_first_off = mb_src.find("日本語").unwrap();
                    let mb_first_outer = editor.read(cx).syntax_node_range(mb_first_off, GpuiSyntaxObjectKind::Argument, false).unwrap();
                    assert_eq!(&mb_src[mb_first_outer], format!("\"{}\", ", "日本語".repeat(12)));
                    let mb_last_off = mb_src.find("🚀🦀").unwrap();
                    let mb_last_outer = editor.read(cx).syntax_node_range(mb_last_off, GpuiSyntaxObjectKind::Argument, false).unwrap();
                    assert_eq!(&mb_src[mb_last_outer], format!(", \"{}\"", "🚀🦀".repeat(12)));

                    // Restore `src` for subsequent cursor/IME assertions.
                    editor.update(cx, |ed, cx| {
                        ed.set_value(src, window, cx);
                    });
                    window.draw(cx).clear(cx);

                    // 2. Test CursorShape (layout & paint for all 4 shapes), block_text_input, and IME bypass.
                    let mut adapter = GpuiEditorAdapter::new();
                    adapter.sync_editor(true, &editor, cx);
                    assert_eq!(editor.read(cx).cursor_shape(), GpuiCursorShape::Block);
                    assert!(editor.read(cx).block_text_input());
                    for shape in [GpuiCursorShape::Bar, GpuiCursorShape::Block, GpuiCursorShape::Underline, GpuiCursorShape::HollowBlock] {
                        editor.update(cx, |ed, cx| ed.set_cursor_shape(shape, cx));
                        window.draw(cx).clear(cx);
                    }
                    adapter.sync_editor(true, &editor, cx);

                    // OS text input while blocked is dropped; programmatic edits still work!
                    let before = editor.read(cx).value().to_string();
                    editor.update(cx, |ed, cx| {
                        ed.replace_text_in_range(None, "stray_dead_key", window, cx);
                    });
                    assert_eq!(editor.read(cx).value().as_ref(), before.as_str());

                    // Entering Insert sets Bar cursor and allows text/IME input.
                    assert!(adapter.handle_key_down_editor(&key_down("i"), &editor, window, cx));
                    assert_eq!(adapter.mode(), VimMode::Insert);
                    assert_eq!(editor.read(cx).cursor_shape(), GpuiCursorShape::Bar);
                    assert!(!editor.read(cx).block_text_input());

                    // Simulate active IME composition: Vim must NOT intercept Escape or chars while composing!
                    editor.update(cx, |ed, cx| {
                        ed.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
                    });
                    assert!(editor.read(cx).is_composing());
                    assert!(!adapter.handle_key_down_editor(&key_down("escape"), &editor, window, cx));
                    assert_eq!(adapter.mode(), VimMode::Insert);

                    // Commit IME, then Escape returns to Normal with Block cursor and atomic undo!
                    editor.update(cx, |ed, cx| {
                        ed.replace_text_in_range(None, "日本", window, cx);
                    });
                    assert!(!editor.read(cx).is_composing());
                    assert!(adapter.handle_key_down_editor(&key_down("escape"), &editor, window, cx));
                    assert_eq!(adapter.mode(), VimMode::Normal);
                    assert_eq!(editor.read(cx).cursor_shape(), GpuiCursorShape::Block);
                    assert!(editor.read(cx).block_text_input());

                    // 3. Visual Block preserves zero-width multi-carets across empty lines.
                    editor.update(cx, |ed, cx| {
                        ed.set_value("ab\n\n\ncd", window, cx);
                        ed.set_selections(vec![1..2, 3..3, 4..4, 6..7], true, window, cx);
                    });
                    assert_eq!(editor.read(cx).selection_ranges(), vec![1..2, 3..3, 4..4, 6..7]);

                    // 4. Atomic inline chip deletion in TextareaState leaves zero corrupt fragments.
                    textarea.update(cx, |ta, cx| {
                        ta.set_value("Fix  please", window, cx);
                        let _ = ta.replace_range_with_token(4..4, InlineToken::new("chip1", "@src/main.rs"), window, cx);
                        ta.set_selected_range(4..4, cx);
                    });
                    assert_eq!(textarea.read(cx).value().as_ref(), "Fix @src/main.rs please");
                    assert_eq!(textarea.read(cx).inline_token_spans().len(), 1);

                    let mut ta_adapter = GpuiEditorAdapter::new();
                    ta_adapter.sync_textarea(true, &textarea, cx);
                    assert!(ta_adapter.handle_key_down_textarea(&key_down("x"), &textarea, window, cx));
                    assert_eq!(textarea.read(cx).value().as_ref(), "Fix  please");
                    assert!(textarea.read(cx).inline_token_spans().is_empty());

                    // 5. Multibyte-ending lines never panic in rope_line_range / text_slice / motions / Esc.
                    editor.update(cx, |ed, cx| {
                        ed.set_value("hello 日本", window, cx);
                        ed.set_selected_range(0..0, cx);
                    });
                    let mut mb_adapter = GpuiEditorAdapter::new();
                    mb_adapter.sync_editor(true, &editor, cx);
                    assert!(mb_adapter.handle_key_down_editor(&key_down("$"), &editor, window, cx));
                    assert!(mb_adapter.handle_key_down_editor(&key_down("h"), &editor, window, cx));
                    assert!(mb_adapter.handle_key_down_editor(&key_down("a"), &editor, window, cx));
                    assert_eq!(mb_adapter.mode(), VimMode::Insert);
                    assert!(mb_adapter.handle_key_down_editor(&key_down("escape"), &editor, window, cx));
                    assert_eq!(mb_adapter.mode(), VimMode::Normal);
                    assert_eq!(editor.read(cx).value().as_ref(), "hello 日本");
                    // Direct unaligned slice bounds on multibyte rope clip cleanly without panicking.
                    let sliced = rope_text_slice(editor.read(cx).text(), 7..10);
                    assert_eq!(sliced, "日本");
                })
                .expect("window update succeeds");
        });
    }

    struct Harness {
        editor: Entity<EditorState>,
        textarea: Entity<TextareaState>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(gpui_kit::component::input::Editor::new(&self.editor).h_full())
        }
    }
}
