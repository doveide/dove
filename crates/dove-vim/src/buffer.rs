//! Read-only [`EditorBuffer`] port, atomic inline chip spans, syntax object kinds,
//! and [`StringBuffer`] headless test harness.

use std::collections::BTreeMap;
use std::ops::Range;

use dove_types::CursorShape;
use serde::{Deserialize, Serialize};

use crate::{VimEffect, VimMode};

/// Parser-agnostic syntax text object kind (`af`/`if`, `ac`/`ic`, `aa`/`ia`, `as`/`is`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
pub enum SyntaxObjectKind {
    Function,
    Class,
    Argument,
    Scope,
}

/// An atomic inline chip/token byte span in the buffer (for example, a file or attachment chip).
///
/// Any selection, cursor landing, or destructive edit touching an [`AtomicSpan`] MUST snap or
/// expand atomically to cover the entire span so a partial edit never leaves a corrupt fragment.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct AtomicSpan {
    pub range: Range<usize>,
}

impl AtomicSpan {
    pub const fn new(range: Range<usize>) -> Self {
        Self { range }
    }
}

/// Expand `range` so it never partially intersects any [`AtomicSpan`].
///
/// - If `range` is non-empty and overlaps any byte of a span, `range` expands to cover
///   that span completely (iterating to a fixed point if spans are adjacent).
/// - If `range` is empty and lies strictly inside a span (`span.start < pos < span.end`),
///   `range` expands to cover that span completely.
pub fn expand_for_atomic_spans(mut range: Range<usize>, spans: &[AtomicSpan]) -> Range<usize> {
    if spans.is_empty() {
        return range;
    }
    let mut changed = true;
    while changed {
        changed = false;
        for span in spans {
            if span.range.is_empty() {
                continue;
            }
            let intersects = if range.is_empty() {
                range.start > span.range.start && range.start < span.range.end
            } else {
                range.start < span.range.end && span.range.start < range.end
            };
            if intersects {
                let new_start = range.start.min(span.range.start);
                let new_end = range.end.max(span.range.end);
                if new_start != range.start || new_end != range.end {
                    range = new_start..new_end;
                    changed = true;
                }
            }
        }
    }
    range
}

/// Snap a single cursor offset so it never sits strictly inside an [`AtomicSpan`].
///
/// When `prefer_end` is `true` (e.g. moving right), snaps to `span.range.end`;
/// otherwise snaps to `span.range.start`.
pub fn snap_offset_for_atomic_spans(offset: usize, spans: &[AtomicSpan], prefer_end: bool) -> usize {
    for span in spans {
        if offset > span.range.start && offset < span.range.end {
            return if prefer_end { span.range.end } else { span.range.start };
        }
    }
    offset
}

/// Pure read-only view of an editor buffer consumed by [`crate::VimEngine`].
///
/// Implemented by [`StringBuffer`] for headless unit/stress tests and by
/// `GpuiEditorAdapter` over `gpui-base`'s `Rope` in `crates/dove`.
pub trait EditorBuffer {
    /// Total UTF-8 byte length of the buffer.
    fn len(&self) -> usize;

    /// True if the buffer has zero bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of lines in the buffer (always `>= 1`).
    fn line_count(&self) -> usize;

    /// Starting UTF-8 byte offset of 0-based `line` (clamped to `line_count() - 1`).
    fn line_to_offset(&self, line: usize) -> usize;

    /// 0-based line index containing UTF-8 byte `offset`.
    fn offset_to_line(&self, offset: usize) -> usize;

    /// UTF-8 byte range of 0-based `line`, excluding any trailing `\n` (or `\r\n`).
    fn line_range(&self, line: usize) -> Range<usize>;

    /// Copy the UTF-8 slice covering `range` (clamped safely to UTF-8 boundaries).
    fn text_slice(&self, range: Range<usize>) -> String;

    /// Character beginning at UTF-8 byte `offset`, if `offset < len()`.
    fn char_at(&self, offset: usize) -> Option<char>;

    /// Largest valid UTF-8 character boundary strictly less than `offset` (or `0`).
    fn prev_char_boundary(&self, offset: usize) -> usize;

    /// Smallest valid UTF-8 character boundary strictly greater than `offset` (or `len()`).
    fn next_char_boundary(&self, offset: usize) -> usize;

    /// Active cursor UTF-8 byte offset.
    fn cursor(&self) -> usize;

    /// All active selections as byte ranges (index 0 is the primary/active selection).
    fn selections(&self) -> Vec<Range<usize>>;

    /// Remembered preferred character column (`curswant`) for vertical motions (`j`/`k`).
    fn preferred_column(&self) -> Option<usize>;

    /// Currently visible 0-based line range in the viewport (for `H`/`M`/`L`, `<C-d>`/`<C-u>`).
    fn visible_lines(&self) -> Range<usize>;

    /// Atomic inline token/chip spans present in the buffer.
    fn atomic_spans(&self) -> Vec<AtomicSpan> {
        Vec::new()
    }

    /// Parser-agnostic syntax text object range around `offset` (`af`/`if`, `ac`/`ic`, `aa`/`ia`, `as`/`is`).
    fn syntax_node_range(&self, offset: usize, kind: SyntaxObjectKind, inner: bool) -> Option<Range<usize>> {
        let _ = (offset, kind, inner);
        None
    }

    /// UTF-8 byte range of 0-based `line` including its trailing `\n`, if any.
    fn line_range_with_newline(&self, line: usize) -> Range<usize> {
        let r = self.line_range(line);
        let mut end = r.end;
        if end < self.len() && self.char_at(end) == Some('\r') {
            end += 1;
        }
        if end < self.len() && self.char_at(end) == Some('\n') {
            end += 1;
        }
        r.start..end
    }

    /// Character column (0-based char count from line start) of `offset`.
    fn offset_to_char_col(&self, offset: usize) -> usize {
        let clamped = offset.min(self.len());
        let line = self.offset_to_line(clamped);
        let start = self.line_to_offset(line);
        self.text_slice(start..clamped).chars().count()
    }

    /// Byte offset at 0-based character column `col` on `line`, clamped to `line_range(line).end`.
    fn line_char_col_to_offset(&self, line: usize, col: usize) -> usize {
        let r = self.line_range(line);
        let text = self.text_slice(r.clone());
        let mut offset = r.start;
        for (i, ch) in text.chars().enumerate() {
            if i == col {
                return offset;
            }
            offset += ch.len_utf8();
        }
        r.end
    }

    /// Clamp a byte offset on its line so Normal mode never rests on `\n` of a non-empty line.
    fn clamp_normal_offset(&self, offset: usize) -> usize {
        let clamped = offset.min(self.len());
        let line = self.offset_to_line(clamped);
        let r = self.line_range(line);
        let pos = if r.is_empty() {
            r.start
        } else if clamped >= r.end {
            self.prev_char_boundary(r.end)
        } else {
            clamped
        };
        let spans = self.atomic_spans();
        snap_offset_for_atomic_spans(pos, &spans, false)
    }
}

#[derive(Clone, Debug)]
struct UndoSnapshot {
    text: String,
    selections: Vec<Range<usize>>,
    atomic_spans: Vec<AtomicSpan>,
}

/// Pure in-memory [`EditorBuffer`] implementation for headless unit and stress testing.
#[derive(Clone, Debug)]
pub struct StringBuffer {
    pub text: String,
    pub selections: Vec<Range<usize>>,
    pub cursor_offset: usize,
    pub preferred_col: Option<usize>,
    pub visible: Range<usize>,
    pub atomic: Vec<AtomicSpan>,
    pub syntax_ranges: BTreeMap<(SyntaxObjectKind, bool), Vec<Range<usize>>>,
    pub cursor_shape: CursorShape,
    pub block_text_input: bool,
    pub mode: VimMode,
    pub preserve_zero_width_last: bool,
    pub system_clipboard: Option<String>,
    pub last_yank_highlight: Option<(Vec<Range<usize>>, u32)>,
    pub app_commands: Vec<(String, Option<serde_json::Value>, Option<Range<usize>>)>,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    undo_group_depth: usize,
    undo_group_snapshot: Option<UndoSnapshot>,
    undo_group_dirty: bool,
}

impl StringBuffer {
    pub fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        let lines = text.bytes().filter(|&b| b == b'\n').count() + 1;
        Self {
            text,
            selections: crate::effects::one_range(0..0),
            cursor_offset: 0,
            preferred_col: None,
            visible: 0..lines.max(1),
            atomic: Vec::new(),
            syntax_ranges: BTreeMap::new(),
            cursor_shape: CursorShape::Block,
            block_text_input: true,
            mode: VimMode::Normal,
            preserve_zero_width_last: false,
            system_clipboard: None,
            last_yank_highlight: None,
            app_commands: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            undo_group_depth: 0,
            undo_group_snapshot: None,
            undo_group_dirty: false,
        }
    }

    pub fn with_cursor(mut self, offset: usize) -> Self {
        let o = offset.min(self.text.len());
        self.cursor_offset = o;
        self.selections = crate::effects::one_range(o..o);
        self
    }

    pub fn with_visible_lines(mut self, visible: Range<usize>) -> Self {
        self.visible = visible;
        self
    }

    pub fn with_atomic_spans(mut self, spans: Vec<AtomicSpan>) -> Self {
        self.atomic = spans;
        self
    }

    pub fn with_syntax_range(mut self, kind: SyntaxObjectKind, inner: bool, range: Range<usize>) -> Self {
        self.syntax_ranges.entry((kind, inner)).or_default().push(range);
        self
    }

    fn snapshot(&self) -> UndoSnapshot {
        UndoSnapshot { text: self.text.clone(), selections: self.selections.clone(), atomic_spans: self.atomic.clone() }
    }

    fn adjust_atomic_spans(&mut self, range: &Range<usize>, new_len: usize) {
        let old_len = range.end.saturating_sub(range.start);
        self.atomic.retain_mut(|span| {
            if span.range.end <= range.start {
                true
            } else if span.range.start >= range.end {
                span.range.start = span.range.start - old_len + new_len;
                span.range.end = span.range.end - old_len + new_len;
                true
            } else {
                // Span was removed/replaced atomically.
                false
            }
        });
    }

    /// Apply a single edit (adjusting atomic spans and recording undo state).
    pub fn apply_edit(&mut self, range: Range<usize>, replacement: &str) {
        let start = self.clamp_to_char_boundary(range.start.min(self.text.len()));
        let end = self.clamp_to_char_boundary(range.end.min(self.text.len()).max(start));
        let expanded = expand_for_atomic_spans(start..end, &self.atomic);

        if self.undo_group_depth == 0 {
            self.undo_stack.push(self.snapshot());
            self.redo_stack.clear();
        } else {
            if self.undo_group_snapshot.is_none() {
                self.undo_group_snapshot = Some(self.snapshot());
            }
            self.undo_group_dirty = true;
            self.redo_stack.clear();
        }

        self.text.replace_range(expanded.clone(), replacement);
        self.adjust_atomic_spans(&expanded, replacement.len());
        let new_pos = (expanded.start + replacement.len()).min(self.text.len());
        self.cursor_offset = new_pos;
        self.selections = crate::effects::one_range(new_pos..new_pos);
    }

    /// Apply a sequence of [`VimEffect`]s emitted by [`crate::VimEngine`].
    pub fn apply_effects(&mut self, effects: &[VimEffect]) {
        // Batch consecutive Edit effects together (highest offset first) just like `GpuiEditorAdapter`.
        let mut i = 0;
        while i < effects.len() {
            if matches!(effects[i], VimEffect::Edit { .. }) {
                let mut edits: Vec<(Range<usize>, String)> = Vec::new();
                while i < effects.len() {
                    if let VimEffect::Edit { range, text } = &effects[i] {
                        edits.push((range.clone(), text.clone()));
                        i += 1;
                    } else {
                        break;
                    }
                }
                if edits.len() > 1 {
                    let outer_opened = self.undo_group_depth == 0;
                    if outer_opened {
                        self.begin_undo_group();
                    }
                    edits.sort_by_key(|(r, _)| std::cmp::Reverse(r.start));
                    for (range, text) in edits {
                        self.apply_edit(range, &text);
                    }
                    if outer_opened {
                        self.commit_undo_group();
                    }
                } else if let Some((range, text)) = edits.into_iter().next() {
                    self.apply_edit(range, &text);
                }
                continue;
            }

            match &effects[i] {
                VimEffect::Edit { .. } => unreachable!(),
                VimEffect::SetSelections { selections, preferred_column, preserve_zero_width } => {
                    self.preserve_zero_width_last = *preserve_zero_width;
                    self.preferred_col = *preferred_column;
                    if !selections.is_empty() {
                        let len = self.text.len();
                        let mut clamped: Vec<Range<usize>> = selections
                            .iter()
                            .map(|r| {
                                let s = self.clamp_to_char_boundary(r.start.min(len));
                                let e = self.clamp_to_char_boundary(r.end.min(len));
                                s..e
                            })
                            .collect();
                        if !preserve_zero_width {
                            // Mirror gpui-base's default overlap merge when preserve_zero_width is false.
                            clamped.dedup();
                        }
                        self.cursor_offset = clamped[0].end;
                        self.selections = clamped;
                    }
                }
                VimEffect::BeginUndoGroup => self.begin_undo_group(),
                VimEffect::CommitUndoGroup => self.commit_undo_group(),
                VimEffect::BreakUndoCoalescing => {}
                VimEffect::Undo => {
                    if let Some(prev) = self.undo_stack.pop() {
                        self.redo_stack.push(self.snapshot());
                        self.text = prev.text;
                        self.selections = prev.selections;
                        self.atomic = prev.atomic_spans;
                        self.cursor_offset = self.selections.first().map_or(0, |r| r.end.min(self.text.len()));
                    }
                }
                VimEffect::Redo => {
                    if let Some(next) = self.redo_stack.pop() {
                        self.undo_stack.push(self.snapshot());
                        self.text = next.text;
                        self.selections = next.selections;
                        self.atomic = next.atomic_spans;
                        self.cursor_offset = self.selections.first().map_or(0, |r| r.end.min(self.text.len()));
                    }
                }
                VimEffect::SetCursorShape(shape) => self.cursor_shape = *shape,
                VimEffect::SetBlockTextInput(block) => self.block_text_input = *block,
                VimEffect::ModeChanged(mode) => self.mode = *mode,
                VimEffect::HighlightYank { ranges, duration_ms } => {
                    self.last_yank_highlight = Some((ranges.clone(), *duration_ms));
                }
                VimEffect::SetRegister { .. } => {}
                VimEffect::YankToSystemClipboard { text } => self.system_clipboard = Some(text.clone()),
                VimEffect::ArmTimeout { .. } => {}
                VimEffect::AppCommand { action, args, range } => {
                    self.app_commands.push((action.clone(), args.clone(), range.clone()));
                }
            }
            i += 1;
        }
    }

    pub fn begin_undo_group(&mut self) {
        if self.undo_group_depth == 0 {
            self.undo_group_snapshot = Some(self.snapshot());
            self.undo_group_dirty = false;
        }
        self.undo_group_depth += 1;
    }

    pub fn commit_undo_group(&mut self) {
        if self.undo_group_depth == 0 {
            return;
        }
        self.undo_group_depth -= 1;
        if self.undo_group_depth == 0 {
            if self.undo_group_dirty
                && let Some(snap) = self.undo_group_snapshot.take()
            {
                self.undo_stack.push(snap);
            } else {
                self.undo_group_snapshot = None;
            }
            self.undo_group_dirty = false;
        }
    }

    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    fn clamp_to_char_boundary(&self, mut offset: usize) -> usize {
        offset = offset.min(self.text.len());
        while offset > 0 && !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn line_starts(&self) -> Vec<usize> {
        let mut starts = vec![0usize];
        for (i, b) in self.text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        starts
    }
}

impl EditorBuffer for StringBuffer {
    fn len(&self) -> usize {
        self.text.len()
    }

    fn line_count(&self) -> usize {
        self.text.bytes().filter(|&b| b == b'\n').count() + 1
    }

    fn line_to_offset(&self, line: usize) -> usize {
        let starts = self.line_starts();
        starts[line.min(starts.len() - 1)]
    }

    fn offset_to_line(&self, offset: usize) -> usize {
        let clamped = self.clamp_to_char_boundary(offset);
        self.text[..clamped].bytes().filter(|&b| b == b'\n').count()
    }

    fn line_range(&self, line: usize) -> Range<usize> {
        let starts = self.line_starts();
        let idx = line.min(starts.len() - 1);
        let start = starts[idx];
        let mut end = if idx + 1 < starts.len() { starts[idx + 1] - 1 } else { self.text.len() };
        if end > start && self.text.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        start..end
    }

    fn text_slice(&self, range: Range<usize>) -> String {
        let start = self.clamp_to_char_boundary(range.start.min(self.text.len()));
        let end = self.clamp_to_char_boundary(range.end.min(self.text.len()).max(start));
        self.text[start..end].to_string()
    }

    fn char_at(&self, offset: usize) -> Option<char> {
        if offset >= self.text.len() || !self.text.is_char_boundary(offset) {
            return None;
        }
        self.text[offset..].chars().next()
    }

    fn prev_char_boundary(&self, offset: usize) -> usize {
        let mut pos = self.clamp_to_char_boundary(offset);
        if pos == 0 {
            return 0;
        }
        pos -= 1;
        while pos > 0 && !self.text.is_char_boundary(pos) {
            pos -= 1;
        }
        pos
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        let pos = self.clamp_to_char_boundary(offset);
        if pos >= self.text.len() {
            return self.text.len();
        }
        let ch = self.text[pos..].chars().next().expect("valid char");
        pos + ch.len_utf8()
    }

    fn cursor(&self) -> usize {
        self.clamp_to_char_boundary(self.cursor_offset)
    }

    fn selections(&self) -> Vec<Range<usize>> {
        self.selections.clone()
    }

    fn preferred_column(&self) -> Option<usize> {
        self.preferred_col
    }

    fn visible_lines(&self) -> Range<usize> {
        self.visible.clone()
    }

    fn atomic_spans(&self) -> Vec<AtomicSpan> {
        self.atomic.clone()
    }

    fn syntax_node_range(&self, offset: usize, kind: SyntaxObjectKind, inner: bool) -> Option<Range<usize>> {
        let candidates = self.syntax_ranges.get(&(kind, inner))?;
        candidates.iter().filter(|r| offset >= r.start && offset <= r.end).min_by_key(|r| r.end.saturating_sub(r.start)).cloned()
    }
}
