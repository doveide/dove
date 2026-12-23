//! Core GPUI-free modal Vim state machine ([`VimEngine`]).

use std::ops::Range;

use crate::{
    EditorBuffer, FeedResult, FindKind, LastFind, Mark, VimEffect, VimKey, VimKeyCode, VimMode, VimShared,
    effects::one_range,
    expand_for_atomic_spans,
    motion::{
        MotionKind, MotionTarget, find_char_on_line, first_non_blank, move_first_non_blank, move_half_page, move_left, move_line_end,
        move_line_start, move_matching_bracket, move_paragraph, move_right, move_to_line, move_vertical, move_viewport, move_word_backward,
        move_word_end, move_word_forward, operator_range, text_object_range,
    },
    snap_offset_for_atomic_spans,
};

const MAX_COUNT: usize = 10_000;
const MAX_SEND_KEYS_STEPS: usize = 4_096;
const INDENT_WIDTH: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingOperator {
    Delete,
    Change,
    Yank,
    Indent,
    Outdent,
    ToggleCase,
}

impl PendingOperator {
    const fn symbol(self) -> char {
        match self {
            Self::Delete => 'd',
            Self::Change => 'c',
            Self::Yank => 'y',
            Self::Indent => '>',
            Self::Outdent => '<',
            Self::ToggleCase => '~',
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingPrefix {
    G,
    Find(FindKind),
    Mark,
    JumpExact,
    JumpLine,
    Register,
    ReplaceChar,
    TextObject { inner: bool },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VisualBlockState {
    anchor_line: usize,
    anchor_col: usize,
    head_line: usize,
    head_col: usize,
}

/// Pure, GPUI-free Vim modal editing engine.
#[derive(Clone, Debug)]
pub struct VimEngine {
    mode: VimMode,
    count: Option<usize>,
    op_count: Option<usize>,
    pending_op: Option<PendingOperator>,
    pending_prefix: Option<PendingPrefix>,
    selected_register: Option<char>,
    visual_anchor: Option<usize>,
    visual_block: Option<VisualBlockState>,
    preferred_column: Option<usize>,
    insert_undo_open: bool,
    recording_change: Option<Vec<VimKey>>,
    pending_op_keys: Vec<VimKey>,
    last_change: Option<Vec<VimKey>>,
    replaying_dot: bool,
}

impl Default for VimEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl VimEngine {
    /// Construct a new Vim engine starting in [`VimMode::Normal`].
    pub fn new() -> Self {
        Self {
            mode: VimMode::Normal,
            count: None,
            op_count: None,
            pending_op: None,
            pending_prefix: None,
            selected_register: None,
            visual_anchor: None,
            visual_block: None,
            preferred_column: None,
            insert_undo_open: false,
            recording_change: None,
            pending_op_keys: Vec::new(),
            last_change: None,
            replaying_dot: false,
        }
    }

    /// Current modal state.
    pub const fn mode(&self) -> VimMode {
        self.mode
    }

    /// True if any count, operator, register, or multi-key prefix is currently pending.
    pub const fn has_pending(&self) -> bool {
        self.count.is_some()
            || self.op_count.is_some()
            || self.pending_op.is_some()
            || self.pending_prefix.is_some()
            || self.selected_register.is_some()
    }

    /// Human-readable representation of pending command keys (e.g. `"2d"`, `"g"`, `"\"a"`).
    pub fn pending_display(&self) -> String {
        let mut s = String::new();
        if let Some(reg) = self.selected_register {
            s.push('"');
            s.push(reg);
        }
        if let Some(c) = self.op_count {
            s.push_str(&c.to_string());
        }
        if let Some(op) = self.pending_op {
            s.push(op.symbol());
        }
        if let Some(c) = self.count {
            s.push_str(&c.to_string());
        }
        if let Some(prefix) = self.pending_prefix {
            match prefix {
                PendingPrefix::G => s.push('g'),
                PendingPrefix::Find(FindKind::ForwardOn) => s.push('f'),
                PendingPrefix::Find(FindKind::BackwardOn) => s.push('F'),
                PendingPrefix::Find(FindKind::ForwardBefore) => s.push('t'),
                PendingPrefix::Find(FindKind::BackwardAfter) => s.push('T'),
                PendingPrefix::Mark => s.push('m'),
                PendingPrefix::JumpExact => s.push('`'),
                PendingPrefix::JumpLine => s.push('\''),
                PendingPrefix::Register => s.push('"'),
                PendingPrefix::ReplaceChar => s.push('r'),
                PendingPrefix::TextObject { inner: true } => s.push('i'),
                PendingPrefix::TextObject { inner: false } => s.push('a'),
            }
        }
        s
    }

    /// Notify the engine that external or agent edits mutated `range` to `new_len` bytes,
    /// adjusting marks and any active visual anchor cleanly.
    pub fn text_changed(&mut self, range: Range<usize>, new_len: usize, shared: &mut VimShared) {
        shared.adjust_marks_for_edit(&range, new_len);
        if let Some(anchor) = self.visual_anchor.as_mut() {
            let old_len = range.end.saturating_sub(range.start);
            if *anchor >= range.end {
                *anchor = *anchor - old_len + new_len;
            } else if *anchor > range.start {
                *anchor = range.start;
            }
        }
    }

    /// Built-in `NormalBefore` action: return to Normal mode cleanly if currently in another mode.
    pub fn normal_before(&mut self, buf: &dyn EditorBuffer) -> Vec<VimEffect> {
        let mut effects = Vec::new();
        if self.mode == VimMode::Normal && !self.has_pending() {
            return effects;
        }
        if matches!(self.mode, VimMode::Insert | VimMode::Replace) {
            self.leave_insert_like(buf, &mut effects);
        } else {
            self.clear_pending();
            self.visual_anchor = None;
            self.visual_block = None;
            let pos = buf.clamp_normal_offset(buf.cursor());
            self.transition_mode(VimMode::Normal, &mut effects);
            effects.push(VimEffect::SetSelections {
                selections: one_range(pos..pos),
                preferred_column: Some(buf.offset_to_char_col(pos)),
                preserve_zero_width: false,
            });
        }
        effects
    }

    /// Built-in `Indent` action on the active line or visual selection.
    pub fn indent(&mut self, buf: &dyn EditorBuffer, shared: &mut VimShared) -> Vec<VimEffect> {
        let mut effects = Vec::new();
        let range = self.active_linewise_range(buf);
        self.apply_indent(buf, range, true, shared, &mut effects);
        effects
    }

    /// Built-in `Outdent` action on the active line or visual selection.
    pub fn outdent(&mut self, buf: &dyn EditorBuffer, shared: &mut VimShared) -> Vec<VimEffect> {
        let mut effects = Vec::new();
        let range = self.active_linewise_range(buf);
        self.apply_indent(buf, range, false, shared, &mut effects);
        effects
    }

    /// Execute a programmatic key sequence non-recursively, invoking `apply` after each key
    /// so subsequent keys observe the updated buffer and cursor state.
    pub fn send_keys<B, A>(&mut self, seq: &[VimKey], buf: &mut B, shared: &mut VimShared, mut apply: A) -> Vec<VimEffect>
    where
        B: EditorBuffer,
        A: FnMut(&mut B, &[VimEffect]),
    {
        let mut all_effects = Vec::new();
        let prev_replaying = self.replaying_dot;
        for &key in seq.iter().take(MAX_SEND_KEYS_STEPS) {
            let (res, mut effects) = self.feed_key(key, buf, shared);
            // During programmatic send_keys/dot-replay in Insert mode, synthesize literal edits
            // for unhandled character/Enter/Backspace keys so sequences like `f(lcwfoo<Esc>` work headlessly.
            if res == FeedResult::Unhandled && self.mode == VimMode::Insert {
                effects.extend(synthesize_insert_key(key, buf));
            }
            if !effects.is_empty() {
                apply(buf, &effects);
                all_effects.extend(effects);
            }
        }
        self.replaying_dot = prev_replaying;
        all_effects
    }

    /// Feed a single keystroke into the Vim engine.
    pub fn feed_key(&mut self, key: VimKey, buf: &dyn EditorBuffer, shared: &mut VimShared) -> (FeedResult, Vec<VimEffect>) {
        // Never steal Cmd/Win or Alt app chords.
        if key.modifiers.platform || key.modifiers.alt || key.modifiers.function {
            return (FeedResult::Unhandled, Vec::new());
        }

        // Layered Escape (`<Esc>` or `<C-[>`) handling.
        if key.is_escape() {
            return self.handle_escape(buf);
        }

        // `<C-c>` acts as Escape when leaving Insert/Visual/pending, but passes through in idle Normal.
        if key.is_ctrl_only() && matches!(key.code, VimKeyCode::Char('c')) {
            if self.mode != VimMode::Normal || self.has_pending() {
                return self.handle_escape(buf);
            }
            return (FeedResult::Unhandled, Vec::new());
        }

        match self.mode {
            VimMode::Insert => self.feed_insert(key),
            VimMode::Replace => self.feed_replace(key, buf),
            VimMode::Normal | VimMode::OperatorPending => self.feed_normal(key, buf, shared),
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock => self.feed_visual(key, buf, shared),
        }
    }

    fn handle_escape(&mut self, buf: &dyn EditorBuffer) -> (FeedResult, Vec<VimEffect>) {
        let mut effects = Vec::new();
        match self.mode {
            VimMode::Insert | VimMode::Replace => {
                if let Some(mut rec) = self.recording_change.take()
                    && !self.replaying_dot
                {
                    rec.push(VimKey::escape());
                    self.last_change = Some(rec);
                }
                self.leave_insert_like(buf, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimMode::Visual | VimMode::VisualLine | VimMode::VisualBlock => {
                self.clear_pending();
                self.visual_anchor = None;
                self.visual_block = None;
                let pos = buf.clamp_normal_offset(buf.cursor());
                self.transition_mode(VimMode::Normal, &mut effects);
                let col = buf.offset_to_char_col(pos);
                self.preferred_column = Some(col);
                effects.push(VimEffect::SetSelections {
                    selections: one_range(pos..pos),
                    preferred_column: Some(col),
                    preserve_zero_width: false,
                });
                (FeedResult::Handled, effects)
            }
            VimMode::OperatorPending => {
                self.clear_pending();
                self.recording_change = None;
                self.transition_mode(VimMode::Normal, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimMode::Normal => {
                if self.has_pending() {
                    self.clear_pending();
                    self.recording_change = None;
                    (FeedResult::Handled, effects)
                } else {
                    // Idle Normal mode: let Escape fall through to app-level dismiss!
                    (FeedResult::Unhandled, Vec::new())
                }
            }
        }
    }

    fn leave_insert_like(&mut self, buf: &dyn EditorBuffer, effects: &mut Vec<VimEffect>) {
        self.clear_pending();
        if self.insert_undo_open {
            self.insert_undo_open = false;
            effects.push(VimEffect::CommitUndoGroup);
        }
        let cursor = buf.cursor();
        let line = buf.offset_to_line(cursor);
        let lr = buf.line_range(line);
        let stepped = if cursor > lr.start { buf.prev_char_boundary(cursor) } else { cursor };
        let clamped = buf.clamp_normal_offset(stepped);
        let col = buf.offset_to_char_col(clamped);
        self.preferred_column = Some(col);
        self.transition_mode(VimMode::Normal, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(clamped..clamped),
            preferred_column: Some(col),
            preserve_zero_width: false,
        });
    }

    fn feed_insert(&mut self, key: VimKey) -> (FeedResult, Vec<VimEffect>) {
        // Record printable/editing keys so `.` can repeat Insert/Change sessions.
        if !self.replaying_dot
            && let Some(rec) = self.recording_change.as_mut()
            && key.is_unmodified_or_shift()
            && matches!(key.code, VimKeyCode::Char(_) | VimKeyCode::Enter | VimKeyCode::Backspace | VimKeyCode::Tab)
        {
            rec.push(key);
        }
        // Let the host editor handle all typing, Backspace, Enter, completions, and IME natively.
        (FeedResult::Unhandled, Vec::new())
    }

    fn feed_replace(&mut self, key: VimKey, buf: &dyn EditorBuffer) -> (FeedResult, Vec<VimEffect>) {
        if !key.is_unmodified_or_shift() {
            return (FeedResult::Unhandled, Vec::new());
        }
        let mut effects = Vec::new();
        match key.code {
            VimKeyCode::Char(ch) => {
                if !self.replaying_dot
                    && let Some(rec) = self.recording_change.as_mut()
                {
                    rec.push(key);
                }
                let cursor = buf.cursor();
                let lr = buf.line_range(buf.offset_to_line(cursor));
                let range = if cursor < lr.end {
                    let end = buf.next_char_boundary(cursor);
                    expand_for_atomic_spans(cursor..end, &buf.atomic_spans())
                } else {
                    cursor..cursor
                };
                let replacement = ch.to_string();
                let next_pos = range.start + replacement.len();
                effects.push(VimEffect::Edit { range, text: replacement });
                effects.push(VimEffect::SetSelections {
                    selections: one_range(next_pos..next_pos),
                    preferred_column: None,
                    preserve_zero_width: false,
                });
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Backspace => {
                let cursor = buf.cursor();
                let lr = buf.line_range(buf.offset_to_line(cursor));
                if cursor > lr.start {
                    let prev = buf.prev_char_boundary(cursor);
                    effects.push(VimEffect::SetSelections {
                        selections: one_range(prev..prev),
                        preferred_column: Some(buf.offset_to_char_col(prev)),
                        preserve_zero_width: false,
                    });
                }
                (FeedResult::Handled, effects)
            }
            _ => (FeedResult::Unhandled, Vec::new()),
        }
    }

    fn feed_normal(&mut self, key: VimKey, buf: &dyn EditorBuffer, shared: &mut VimShared) -> (FeedResult, Vec<VimEffect>) {
        // Control bindings recognized in Normal mode.
        if key.is_ctrl_only() {
            let mut effects = Vec::new();
            return match key.code {
                VimKeyCode::Char('r') => {
                    let count = self.take_effective_count();
                    self.clear_pending();
                    for _ in 0..count {
                        effects.push(VimEffect::Redo);
                    }
                    (FeedResult::Handled, effects)
                }
                VimKeyCode::Char('v') => {
                    self.clear_pending();
                    self.enter_visual_block(buf, &mut effects);
                    (FeedResult::Handled, effects)
                }
                VimKeyCode::Char('d') | VimKeyCode::Char('u') => {
                    let down = matches!(key.code, VimKeyCode::Char('d'));
                    let count = self.count.take();
                    let target = move_half_page(buf, buf.cursor(), down, count);
                    self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                    (FeedResult::Handled, effects)
                }
                _ => (FeedResult::Unhandled, Vec::new()),
            };
        }

        if !key.is_unmodified_or_shift() {
            return (FeedResult::Unhandled, Vec::new());
        }

        let mut effects = Vec::new();

        // 1. Resolve active prefix state first.
        if let Some(prefix) = self.pending_prefix.take() {
            if self.pending_op.is_some() {
                self.pending_op_keys.push(key);
            }
            return self.resolve_normal_prefix(prefix, key, buf, shared);
        }

        if self.pending_op.is_some() {
            self.pending_op_keys.push(key);
        }

        // 2. Count digits (`1..=9`, or `0` if a count is already accumulating).
        if let VimKeyCode::Char(ch @ '0'..='9') = key.code {
            let digit = (ch as u8 - b'0') as usize;
            if digit > 0 || self.count.is_some() {
                let next = self.count.unwrap_or(0).saturating_mul(10).saturating_add(digit).min(MAX_COUNT);
                self.count = Some(next);
                return (FeedResult::Handled, effects);
            }
        }

        // 3. Operator-pending special cases (doubled operator `dd`/`cc`/`yy`/`>>`/`<<`, text objects `i`/`a`).
        if let Some(op) = self.pending_op
            && let VimKeyCode::Char(ch) = key.code
        {
            if ch == op.symbol() {
                let count = self.take_effective_count();
                self.pending_op = None;
                self.execute_linewise_operator(op, count, buf, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            if ch == 'i' || ch == 'a' {
                self.pending_prefix = Some(PendingPrefix::TextObject { inner: ch == 'i' });
                return (FeedResult::Handled, effects);
            }
        }

        // 4. Arrow / navigation keys.
        match key.code {
            VimKeyCode::Left => {
                let count = self.take_effective_count();
                let target = move_left(buf, buf.cursor(), count);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Right => {
                let count = self.take_effective_count();
                let target = move_right(buf, buf.cursor(), count, self.pending_op.is_some());
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Up => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, buf.cursor(), -(count as isize), self.effective_preferred_col(buf), false);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Down => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, buf.cursor(), count as isize, self.effective_preferred_col(buf), false);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Home => {
                let target = move_line_start(buf, buf.cursor());
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::End => {
                let count = self.take_effective_count();
                let target = move_line_end(buf, buf.cursor(), count, self.pending_op.is_some());
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                (FeedResult::Handled, effects)
            }
            VimKeyCode::Char(ch) => self.feed_normal_char(ch, buf, shared),
            _ => (FeedResult::Unhandled, Vec::new()),
        }
    }

    fn feed_normal_char(&mut self, ch: char, buf: &dyn EditorBuffer, shared: &mut VimShared) -> (FeedResult, Vec<VimEffect>) {
        let mut effects = Vec::new();
        let cur = buf.cursor();

        // Motions (valid both standalone and after an operator).
        match ch {
            'h' => {
                let count = self.take_effective_count();
                let target = move_left(buf, cur, count);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'l' => {
                let count = self.take_effective_count();
                let target = move_right(buf, cur, count, self.pending_op.is_some());
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'j' => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, cur, count as isize, self.effective_preferred_col(buf), false);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'k' => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, cur, -(count as isize), self.effective_preferred_col(buf), false);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'w' | 'W' => {
                let count = self.take_effective_count();
                let for_change = self.pending_op == Some(PendingOperator::Change);
                let target = move_word_forward(buf, cur, count, ch == 'W', for_change);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'b' | 'B' => {
                let count = self.take_effective_count();
                let target = move_word_backward(buf, cur, count, ch == 'B');
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'e' | 'E' => {
                let count = self.take_effective_count();
                let target = move_word_end(buf, cur, count, ch == 'E');
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            '0' => {
                let target = move_line_start(buf, cur);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            '^' => {
                let target = move_first_non_blank(buf, cur);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            '$' => {
                let count = self.take_effective_count();
                let target = move_line_end(buf, cur, count, false);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'G' => {
                let explicit = self.count.take().or(self.op_count.take());
                let line_1based = explicit.unwrap_or_else(|| buf.line_count());
                shared.push_jump(cur);
                let target = move_to_line(buf, line_1based);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            'g' => {
                self.pending_prefix = Some(PendingPrefix::G);
                return (FeedResult::Handled, effects);
            }
            '{' | '}' => {
                let count = self.take_effective_count();
                shared.push_jump(cur);
                let target = move_paragraph(buf, cur, ch == '}', count);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            '%' => {
                if let Some(target) = move_matching_bracket(buf, cur) {
                    shared.push_jump(cur);
                    self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                } else {
                    self.cancel_operator(&mut effects);
                }
                return (FeedResult::Handled, effects);
            }
            'f' => {
                self.pending_prefix = Some(PendingPrefix::Find(FindKind::ForwardOn));
                return (FeedResult::Handled, effects);
            }
            'F' => {
                self.pending_prefix = Some(PendingPrefix::Find(FindKind::BackwardOn));
                return (FeedResult::Handled, effects);
            }
            't' => {
                self.pending_prefix = Some(PendingPrefix::Find(FindKind::ForwardBefore));
                return (FeedResult::Handled, effects);
            }
            'T' => {
                self.pending_prefix = Some(PendingPrefix::Find(FindKind::BackwardAfter));
                return (FeedResult::Handled, effects);
            }
            ';' | ',' => {
                let count = self.take_effective_count();
                if let Some(last) = shared.last_find {
                    let kind = if ch == ',' { last.kind.inverted() } else { last.kind };
                    if let Some(target) = find_char_on_line(buf, cur, kind, last.ch, count) {
                        self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                    } else {
                        self.cancel_operator(&mut effects);
                    }
                } else {
                    self.cancel_operator(&mut effects);
                }
                return (FeedResult::Handled, effects);
            }
            'H' | 'M' | 'L' => {
                let count = self.take_effective_count();
                let target = move_viewport(buf, ch, count);
                self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                return (FeedResult::Handled, effects);
            }
            '`' => {
                self.pending_prefix = Some(PendingPrefix::JumpExact);
                return (FeedResult::Handled, effects);
            }
            '\'' => {
                self.pending_prefix = Some(PendingPrefix::JumpLine);
                return (FeedResult::Handled, effects);
            }
            _ => {}
        }

        // If an operator was pending and the key wasn't a valid motion/text-object, cancel it.
        if self.pending_op.is_some() {
            self.cancel_operator(&mut effects);
            return (FeedResult::Handled, effects);
        }

        // Standalone Normal commands.
        match ch {
            '"' => {
                self.pending_prefix = Some(PendingPrefix::Register);
            }
            'm' => {
                self.pending_prefix = Some(PendingPrefix::Mark);
            }
            'd' => self.begin_operator(PendingOperator::Delete, &mut effects),
            'c' => self.begin_operator(PendingOperator::Change, &mut effects),
            'y' => self.begin_operator(PendingOperator::Yank, &mut effects),
            '>' => self.begin_operator(PendingOperator::Indent, &mut effects),
            '<' => self.begin_operator(PendingOperator::Outdent, &mut effects),
            '~' => {
                let count = self.take_effective_count();
                self.record_simple_change(count, &[VimKey::char('~')]);
                self.toggle_case_at_cursor(buf, count, &mut effects);
            }
            'D' => {
                let count = self.take_effective_count();
                self.record_simple_change(count, &[VimKey::char('D')]);
                let target = move_line_end(buf, cur, count, false);
                let (range, _) = operator_range(buf, cur, target);
                self.apply_delete(buf, range, false, shared, &mut effects);
            }
            'C' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('C')]);
                let target = move_line_end(buf, cur, count, false);
                let (range, _) = operator_range(buf, cur, target);
                self.apply_change(buf, range, false, shared, &mut effects);
            }
            'x' => {
                let count = self.take_effective_count();
                self.record_simple_change(count, &[VimKey::char('x')]);
                let lr = buf.line_range(buf.offset_to_line(cur));
                if cur < lr.end {
                    let mut end = cur;
                    for _ in 0..count {
                        if end >= lr.end {
                            break;
                        }
                        end = buf.next_char_boundary(end).min(lr.end);
                    }
                    let range = expand_for_atomic_spans(cur..end, &buf.atomic_spans());
                    self.apply_delete(buf, range, false, shared, &mut effects);
                }
            }
            'X' => {
                let count = self.take_effective_count();
                self.record_simple_change(count, &[VimKey::char('X')]);
                let lr = buf.line_range(buf.offset_to_line(cur));
                if cur > lr.start {
                    let mut start = cur;
                    for _ in 0..count {
                        if start <= lr.start {
                            break;
                        }
                        start = buf.prev_char_boundary(start).max(lr.start);
                    }
                    let range = expand_for_atomic_spans(start..cur, &buf.atomic_spans());
                    self.apply_delete(buf, range, false, shared, &mut effects);
                }
            }
            's' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('s')]);
                let lr = buf.line_range(buf.offset_to_line(cur));
                let mut end = cur;
                for _ in 0..count {
                    if end >= lr.end {
                        break;
                    }
                    end = buf.next_char_boundary(end).min(lr.end);
                }
                let range = expand_for_atomic_spans(cur..end, &buf.atomic_spans());
                self.apply_change(buf, range, false, shared, &mut effects);
            }
            'S' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('S')]);
                self.execute_linewise_operator(PendingOperator::Change, count, buf, shared, &mut effects);
            }
            'r' => {
                self.pending_prefix = Some(PendingPrefix::ReplaceChar);
            }
            'R' => {
                self.clear_pending();
                self.start_insert_recording(1, &[VimKey::char('R')]);
                self.enter_replace(buf, &mut effects);
            }
            'J' => {
                let count = self.take_effective_count();
                self.record_simple_change(count, &[VimKey::char('J')]);
                self.join_lines(buf, count, &mut effects);
            }
            'p' | 'P' => {
                let count = self.take_effective_count();
                let reg = self.selected_register.take().unwrap_or('"');
                self.record_simple_change(count, &[VimKey::char(ch)]);
                self.put_register(buf, shared, reg, ch == 'p', count, &mut effects);
            }
            'u' => {
                let count = self.take_effective_count();
                self.clear_pending();
                for _ in 0..count {
                    effects.push(VimEffect::Undo);
                }
            }
            '.' => {
                let repeat_count = self.count.take();
                self.clear_pending();
                if let Some(keys) = self.last_change.clone() {
                    let to_run = if let Some(c) = repeat_count {
                        let mut patched = count_to_keys(c);
                        // Strip leading digits from recorded sequence when an explicit repeat count is given.
                        let skip =
                            keys.iter().take_while(|k| matches!(k.code, VimKeyCode::Char('0'..='9')) && k.is_unmodified_or_shift()).count();
                        patched.extend_from_slice(&keys[skip..]);
                        patched
                    } else {
                        keys
                    };
                    // Replay single-buffer-step dot directly when simple, or via a virtual StringBuffer snapshot.
                    self.replay_dot_on_readonly(buf, &to_run, shared, &mut effects);
                }
            }
            'i' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('i')]);
                self.enter_insert_at(cur, &mut effects);
            }
            'I' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('I')]);
                let pos = first_non_blank(buf, buf.offset_to_line(cur));
                self.enter_insert_at(pos, &mut effects);
            }
            'a' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('a')]);
                let lr = buf.line_range(buf.offset_to_line(cur));
                let pos = if cur < lr.end {
                    let next = buf.next_char_boundary(cur);
                    snap_offset_for_atomic_spans(next, &buf.atomic_spans(), true)
                } else {
                    cur
                };
                self.enter_insert_at(pos, &mut effects);
            }
            'A' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char('A')]);
                let lr = buf.line_range(buf.offset_to_line(cur));
                self.enter_insert_at(lr.end, &mut effects);
            }
            'o' | 'O' => {
                let count = self.take_effective_count();
                self.start_insert_recording(count, &[VimKey::char(ch)]);
                self.open_line(buf, ch == 'o', &mut effects);
            }
            'v' => {
                self.clear_pending();
                self.enter_visual(buf, false, &mut effects);
            }
            'V' => {
                self.clear_pending();
                self.enter_visual(buf, true, &mut effects);
            }
            _ => {
                self.clear_pending();
                return (FeedResult::Handled, effects);
            }
        }

        (FeedResult::Handled, effects)
    }

    fn resolve_normal_prefix(
        &mut self,
        prefix: PendingPrefix,
        key: VimKey,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
    ) -> (FeedResult, Vec<VimEffect>) {
        let mut effects = Vec::new();
        let VimKeyCode::Char(ch) = key.code else {
            self.cancel_operator(&mut effects);
            return (FeedResult::Handled, effects);
        };
        let cur = buf.cursor();

        match prefix {
            PendingPrefix::G => {
                if ch == 'g' {
                    let explicit = self.count.take().or(self.op_count.take());
                    let line_1based = explicit.unwrap_or(1);
                    shared.push_jump(cur);
                    let target = move_to_line(buf, line_1based);
                    self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                } else {
                    self.cancel_operator(&mut effects);
                }
            }
            PendingPrefix::Find(kind) => {
                let count = self.take_effective_count();
                shared.last_find = Some(LastFind { kind, ch });
                if let Some(target) = find_char_on_line(buf, cur, kind, ch, count) {
                    self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                } else {
                    self.cancel_operator(&mut effects);
                }
            }
            PendingPrefix::Mark => {
                self.clear_pending();
                if ch.is_ascii_lowercase() {
                    let line = buf.offset_to_line(cur);
                    shared.set_mark(ch, Mark { offset: cur, line });
                }
            }
            PendingPrefix::JumpExact | PendingPrefix::JumpLine => {
                if ch.is_ascii_lowercase()
                    && let Some(mark) = shared.mark(ch)
                {
                    shared.push_jump(cur);
                    let clamped = buf.clamp_normal_offset(mark.offset.min(buf.len()));
                    let (offset, kind) = if prefix == PendingPrefix::JumpLine {
                        let line = buf.offset_to_line(clamped);
                        (first_non_blank(buf, line), MotionKind::Linewise)
                    } else {
                        (clamped, MotionKind::Exclusive)
                    };
                    let target =
                        MotionTarget { offset, kind, preferred_column: Some(buf.offset_to_char_col(offset)), keep_preferred_column: false };
                    self.apply_normal_motion_or_op(buf, target, shared, &mut effects);
                } else {
                    self.cancel_operator(&mut effects);
                }
            }
            PendingPrefix::Register if ch.is_ascii_alphanumeric() || matches!(ch, '"' | '+' | '*' | '_') => {
                self.selected_register = Some(ch);
            }
            PendingPrefix::Register => {}
            PendingPrefix::ReplaceChar => {
                let count = self.take_effective_count();
                self.clear_pending();
                let lr = buf.line_range(buf.offset_to_line(cur));
                if cur < lr.end {
                    let mut end = cur;
                    let mut replaced = 0usize;
                    while replaced < count && end < lr.end {
                        end = buf.next_char_boundary(end).min(lr.end);
                        replaced += 1;
                    }
                    if replaced == count {
                        let range = expand_for_atomic_spans(cur..end, &buf.atomic_spans());
                        let replacement: String = std::iter::repeat_n(ch, replaced).collect();
                        let final_pos = range.start + replacement.len().saturating_sub(ch.len_utf8());
                        let preferred_col = buf.offset_to_char_col(range.start) + replaced.saturating_sub(1);
                        self.record_simple_change(count, &[VimKey::char('r'), VimKey::char(ch)]);
                        effects.push(VimEffect::BreakUndoCoalescing);
                        effects.push(VimEffect::Edit { range, text: replacement });
                        effects.push(VimEffect::SetSelections {
                            selections: one_range(final_pos..final_pos),
                            preferred_column: Some(preferred_col),
                            preserve_zero_width: false,
                        });
                    }
                }
            }
            PendingPrefix::TextObject { inner } => {
                let op = self.pending_op.take();
                let count = self.take_effective_count();
                if let Some(op) = op
                    && let Some(range) = text_object_range(buf, cur, inner, ch)
                {
                    let obj_keys = [VimKey::char(op.symbol()), VimKey::char(if inner { 'i' } else { 'a' }), VimKey::char(ch)];
                    if op == PendingOperator::Change {
                        self.start_insert_recording(count, &obj_keys);
                    } else if op != PendingOperator::Yank {
                        self.record_simple_change(count, &obj_keys);
                    }
                    self.execute_operator_on_range(op, range, false, buf, shared, &mut effects);
                } else {
                    self.clear_pending();
                    self.transition_mode(VimMode::Normal, &mut effects);
                }
            }
        }

        (FeedResult::Handled, effects)
    }

    fn feed_visual(&mut self, key: VimKey, buf: &dyn EditorBuffer, shared: &mut VimShared) -> (FeedResult, Vec<VimEffect>) {
        let mut effects = Vec::new();

        if key.is_ctrl_only() {
            return match key.code {
                VimKeyCode::Char('v') => {
                    if self.mode == VimMode::VisualBlock {
                        return self.handle_escape(buf);
                    }
                    self.enter_visual_block(buf, &mut effects);
                    (FeedResult::Handled, effects)
                }
                VimKeyCode::Char('d') | VimKeyCode::Char('u') => {
                    let down = matches!(key.code, VimKeyCode::Char('d'));
                    let count = self.count.take();
                    let head = self.visual_head(buf);
                    let target = move_half_page(buf, head, down, count);
                    self.update_visual_head(buf, target, &mut effects);
                    (FeedResult::Handled, effects)
                }
                _ => (FeedResult::Unhandled, Vec::new()),
            };
        }

        if !key.is_unmodified_or_shift() {
            return (FeedResult::Unhandled, Vec::new());
        }

        if let Some(prefix) = self.pending_prefix.take() {
            return self.resolve_visual_prefix(prefix, key, buf, shared);
        }

        if let VimKeyCode::Char(ch @ '0'..='9') = key.code {
            let digit = (ch as u8 - b'0') as usize;
            if digit > 0 || self.count.is_some() {
                let next = self.count.unwrap_or(0).saturating_mul(10).saturating_add(digit).min(MAX_COUNT);
                self.count = Some(next);
                return (FeedResult::Handled, effects);
            }
        }

        let head = self.visual_head(buf);
        match key.code {
            VimKeyCode::Left => {
                let target = move_left(buf, head, self.take_effective_count());
                self.update_visual_head(buf, target, &mut effects);
            }
            VimKeyCode::Right => {
                let target = move_right(buf, head, self.take_effective_count(), false);
                self.update_visual_head(buf, target, &mut effects);
            }
            VimKeyCode::Up => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, head, -(count as isize), self.effective_preferred_col(buf), false);
                self.update_visual_head(buf, target, &mut effects);
            }
            VimKeyCode::Down => {
                let count = self.take_effective_count();
                let target = move_vertical(buf, head, count as isize, self.effective_preferred_col(buf), false);
                self.update_visual_head(buf, target, &mut effects);
            }
            VimKeyCode::Char(ch) => match ch {
                'h' => {
                    let target = move_left(buf, head, self.take_effective_count());
                    self.update_visual_head(buf, target, &mut effects);
                }
                'l' => {
                    let target = move_right(buf, head, self.take_effective_count(), false);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'j' => {
                    let count = self.take_effective_count();
                    let target = move_vertical(buf, head, count as isize, self.effective_preferred_col(buf), false);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'k' => {
                    let count = self.take_effective_count();
                    let target = move_vertical(buf, head, -(count as isize), self.effective_preferred_col(buf), false);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'w' | 'W' => {
                    let target = move_word_forward(buf, head, self.take_effective_count(), ch == 'W', false);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'b' | 'B' => {
                    let target = move_word_backward(buf, head, self.take_effective_count(), ch == 'B');
                    self.update_visual_head(buf, target, &mut effects);
                }
                'e' | 'E' => {
                    let target = move_word_end(buf, head, self.take_effective_count(), ch == 'E');
                    self.update_visual_head(buf, target, &mut effects);
                }
                '0' => {
                    let target = move_line_start(buf, head);
                    self.update_visual_head(buf, target, &mut effects);
                }
                '^' => {
                    let target = move_first_non_blank(buf, head);
                    self.update_visual_head(buf, target, &mut effects);
                }
                '$' => {
                    let target = move_line_end(buf, head, self.take_effective_count(), false);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'G' => {
                    let line_1based = self.count.take().unwrap_or_else(|| buf.line_count());
                    let target = move_to_line(buf, line_1based);
                    self.update_visual_head(buf, target, &mut effects);
                }
                'g' => {
                    self.pending_prefix = Some(PendingPrefix::G);
                }
                '{' | '}' => {
                    let target = move_paragraph(buf, head, ch == '}', self.take_effective_count());
                    self.update_visual_head(buf, target, &mut effects);
                }
                '%' => {
                    if let Some(target) = move_matching_bracket(buf, head) {
                        self.update_visual_head(buf, target, &mut effects);
                    }
                }
                'f' => self.pending_prefix = Some(PendingPrefix::Find(FindKind::ForwardOn)),
                'F' => self.pending_prefix = Some(PendingPrefix::Find(FindKind::BackwardOn)),
                't' => self.pending_prefix = Some(PendingPrefix::Find(FindKind::ForwardBefore)),
                'T' => self.pending_prefix = Some(PendingPrefix::Find(FindKind::BackwardAfter)),
                ';' | ',' => {
                    let count = self.take_effective_count();
                    if let Some(last) = shared.last_find {
                        let kind = if ch == ',' { last.kind.inverted() } else { last.kind };
                        if let Some(target) = find_char_on_line(buf, head, kind, last.ch, count) {
                            self.update_visual_head(buf, target, &mut effects);
                        }
                    }
                }
                'H' | 'M' | 'L' => {
                    let target = move_viewport(buf, ch, self.take_effective_count());
                    self.update_visual_head(buf, target, &mut effects);
                }
                'i' | 'a' => {
                    self.pending_prefix = Some(PendingPrefix::TextObject { inner: ch == 'i' });
                }
                '"' => {
                    self.pending_prefix = Some(PendingPrefix::Register);
                }
                'o' => {
                    self.swap_visual_ends(buf, &mut effects);
                }
                'v' => {
                    if self.mode == VimMode::Visual {
                        return self.handle_escape(buf);
                    }
                    self.transition_mode(VimMode::Visual, &mut effects);
                    self.visual_block = None;
                    let anchor = self.visual_anchor.unwrap_or(head);
                    self.emit_visual_selection(buf, anchor, head, &mut effects);
                }
                'V' => {
                    if self.mode == VimMode::VisualLine {
                        return self.handle_escape(buf);
                    }
                    self.transition_mode(VimMode::VisualLine, &mut effects);
                    self.visual_block = None;
                    let anchor = self.visual_anchor.unwrap_or(head);
                    self.emit_visual_selection(buf, anchor, head, &mut effects);
                }
                'd' | 'x' => self.execute_visual_operator(PendingOperator::Delete, buf, shared, &mut effects),
                'c' | 's' => self.execute_visual_operator(PendingOperator::Change, buf, shared, &mut effects),
                'y' => self.execute_visual_operator(PendingOperator::Yank, buf, shared, &mut effects),
                '>' => self.execute_visual_operator(PendingOperator::Indent, buf, shared, &mut effects),
                '<' => self.execute_visual_operator(PendingOperator::Outdent, buf, shared, &mut effects),
                '~' => self.execute_visual_operator(PendingOperator::ToggleCase, buf, shared, &mut effects),
                _ => {
                    self.count = None;
                }
            },
            _ => return (FeedResult::Unhandled, Vec::new()),
        }

        (FeedResult::Handled, effects)
    }

    fn resolve_visual_prefix(
        &mut self,
        prefix: PendingPrefix,
        key: VimKey,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
    ) -> (FeedResult, Vec<VimEffect>) {
        let mut effects = Vec::new();
        let VimKeyCode::Char(ch) = key.code else {
            return (FeedResult::Handled, effects);
        };
        let head = self.visual_head(buf);
        match prefix {
            PendingPrefix::G if ch == 'g' => {
                let line_1based = self.count.take().unwrap_or(1);
                let target = move_to_line(buf, line_1based);
                self.update_visual_head(buf, target, &mut effects);
            }
            PendingPrefix::Find(kind) => {
                let count = self.take_effective_count();
                shared.last_find = Some(LastFind { kind, ch });
                if let Some(target) = find_char_on_line(buf, head, kind, ch, count) {
                    self.update_visual_head(buf, target, &mut effects);
                }
            }
            PendingPrefix::TextObject { inner } => {
                if let Some(range) = text_object_range(buf, head, inner, ch) {
                    self.visual_anchor = Some(range.start);
                    self.visual_block = None;
                    if self.mode == VimMode::VisualBlock {
                        self.transition_mode(VimMode::Visual, &mut effects);
                    }
                    let head_pos = if range.end > range.start { buf.prev_char_boundary(range.end) } else { range.start };
                    effects.push(VimEffect::SetSelections {
                        selections: one_range(range),
                        preferred_column: Some(buf.offset_to_char_col(head_pos)),
                        preserve_zero_width: false,
                    });
                }
            }
            PendingPrefix::Register if ch.is_ascii_alphanumeric() || matches!(ch, '"' | '+' | '*' | '_') => {
                self.selected_register = Some(ch);
            }
            _ => {}
        }
        (FeedResult::Handled, effects)
    }

    // ---- Helpers ----

    fn begin_operator(&mut self, op: PendingOperator, effects: &mut Vec<VimEffect>) {
        self.op_count = self.count.take();
        self.pending_op = Some(op);
        self.pending_op_keys.clear();
        if let Some(c) = self.op_count {
            self.pending_op_keys.extend(count_to_keys(c));
        }
        self.pending_op_keys.push(VimKey::char(op.symbol()));
        self.transition_mode(VimMode::OperatorPending, effects);
    }

    fn cancel_operator(&mut self, effects: &mut Vec<VimEffect>) {
        self.clear_pending();
        if self.mode == VimMode::OperatorPending {
            self.transition_mode(VimMode::Normal, effects);
        }
    }

    fn clear_pending(&mut self) {
        self.count = None;
        self.op_count = None;
        self.pending_op = None;
        self.pending_prefix = None;
        self.selected_register = None;
        self.pending_op_keys.clear();
    }

    fn take_effective_count(&mut self) -> usize {
        let c1 = self.op_count.take();
        let c2 = self.count.take();
        match (c1, c2) {
            (Some(a), Some(b)) => a.saturating_mul(b).clamp(1, MAX_COUNT),
            (Some(a), None) | (None, Some(a)) => a.clamp(1, MAX_COUNT),
            (None, None) => 1,
        }
    }

    fn effective_preferred_col(&self, buf: &dyn EditorBuffer) -> Option<usize> {
        self.preferred_column.or_else(|| buf.preferred_column())
    }

    fn transition_mode(&mut self, next: VimMode, effects: &mut Vec<VimEffect>) {
        if self.mode == next {
            return;
        }
        self.mode = next;
        effects.push(VimEffect::SetCursorShape(next.cursor_shape()));
        effects.push(VimEffect::SetBlockTextInput(next.blocks_text_input()));
        effects.push(VimEffect::ModeChanged(next));
    }

    fn enter_insert_at(&mut self, offset: usize, effects: &mut Vec<VimEffect>) {
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;
        if !self.insert_undo_open {
            self.insert_undo_open = true;
            effects.push(VimEffect::BeginUndoGroup);
        }
        self.transition_mode(VimMode::Insert, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(offset..offset),
            preferred_column: None,
            preserve_zero_width: false,
        });
    }

    fn enter_replace(&mut self, buf: &dyn EditorBuffer, effects: &mut Vec<VimEffect>) {
        let cur = buf.cursor();
        if !self.insert_undo_open {
            self.insert_undo_open = true;
            effects.push(VimEffect::BeginUndoGroup);
        }
        self.transition_mode(VimMode::Replace, effects);
        effects.push(VimEffect::SetSelections { selections: one_range(cur..cur), preferred_column: None, preserve_zero_width: false });
    }

    fn open_line(&mut self, buf: &dyn EditorBuffer, below: bool, effects: &mut Vec<VimEffect>) {
        let line = buf.offset_to_line(buf.cursor());
        let lr = buf.line_range(line);
        let indent: String = buf.text_slice(lr.clone()).chars().take_while(|&c| c == ' ' || c == '\t').collect();
        self.clear_pending();
        if !self.insert_undo_open {
            self.insert_undo_open = true;
            effects.push(VimEffect::BeginUndoGroup);
        }
        let (insert_at, text, new_cursor) = if below {
            let t = format!("\n{indent}");
            let pos = lr.end + t.len();
            (lr.end, t, pos)
        } else {
            let t = format!("{indent}\n");
            let pos = lr.start + indent.len();
            (lr.start, t, pos)
        };
        effects.push(VimEffect::Edit { range: insert_at..insert_at, text });
        self.transition_mode(VimMode::Insert, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(new_cursor..new_cursor),
            preferred_column: None,
            preserve_zero_width: false,
        });
    }

    fn apply_normal_motion_or_op(
        &mut self,
        buf: &dyn EditorBuffer,
        target: MotionTarget,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        if let Some(op) = self.pending_op.take() {
            let recorded_keys = std::mem::take(&mut self.pending_op_keys);
            if !self.replaying_dot && !recorded_keys.is_empty() {
                if op == PendingOperator::Change {
                    self.recording_change = Some(recorded_keys);
                } else if op != PendingOperator::Yank {
                    self.last_change = Some(recorded_keys);
                }
            }
            let cur = buf.cursor();
            let (range, linewise) = operator_range(buf, cur, target);
            self.execute_operator_on_range(op, range, linewise, buf, shared, effects);
            return;
        }
        let clamped = buf.clamp_normal_offset(target.offset);
        let next_pref = if target.keep_preferred_column {
            self.effective_preferred_col(buf).or(target.preferred_column)
        } else {
            target.preferred_column
        };
        self.preferred_column = next_pref;
        effects.push(VimEffect::SetSelections {
            selections: one_range(clamped..clamped),
            preferred_column: next_pref,
            preserve_zero_width: false,
        });
    }

    fn execute_linewise_operator(
        &mut self,
        op: PendingOperator,
        count: usize,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let start_line = buf.offset_to_line(buf.cursor());
        let end_line = (start_line + count.saturating_sub(1)).min(buf.line_count().saturating_sub(1));
        let r_start = buf.line_to_offset(start_line);
        let r_end = buf.line_range_with_newline(end_line).end;
        let range = expand_for_atomic_spans(r_start..r_end, &buf.atomic_spans());
        let op_keys = [VimKey::char(op.symbol()), VimKey::char(op.symbol())];
        if op == PendingOperator::Change {
            self.start_insert_recording(count, &op_keys);
        } else if op != PendingOperator::Yank {
            self.record_simple_change(count, &op_keys);
        }
        self.execute_operator_on_range(op, range, true, buf, shared, effects);
    }

    fn execute_operator_on_range(
        &mut self,
        op: PendingOperator,
        range: Range<usize>,
        linewise: bool,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let range = expand_for_atomic_spans(range, &buf.atomic_spans());
        match op {
            PendingOperator::Delete => self.apply_delete(buf, range, linewise, shared, effects),
            PendingOperator::Change => self.apply_change(buf, range, linewise, shared, effects),
            PendingOperator::Yank => self.apply_yank(buf, range, linewise, shared, effects),
            PendingOperator::Indent => self.apply_indent(buf, range, true, shared, effects),
            PendingOperator::Outdent => self.apply_indent(buf, range, false, shared, effects),
            PendingOperator::ToggleCase => self.apply_toggle_case_range(buf, range, effects),
        }
    }

    fn apply_delete(
        &mut self,
        buf: &dyn EditorBuffer,
        range: Range<usize>,
        linewise: bool,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let reg = self.selected_register.take();
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;

        // If deleting the last line linewise and there is a preceding newline, delete that newline too.
        let mut edit_range = range.clone();
        let text = buf.text_slice(range.clone());
        if linewise && edit_range.end == buf.len() && edit_range.start > 0 && buf.char_at(edit_range.start - 1) == Some('\n') {
            edit_range.start -= 1;
            if edit_range.start > 0 && buf.char_at(edit_range.start - 1) == Some('\r') {
                edit_range.start -= 1;
            }
        }
        let reg_text = if linewise && !text.ends_with('\n') { format!("{text}\n") } else { text };
        self.record_register(shared, reg, false, reg_text, linewise, effects);

        effects.push(VimEffect::BreakUndoCoalescing);
        if !edit_range.is_empty() {
            effects.push(VimEffect::Edit { range: edit_range.clone(), text: String::new() });
        }
        let cursor_pos = edit_range.start.min(buf.len().saturating_sub(edit_range.len()));
        self.transition_mode(VimMode::Normal, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(cursor_pos..cursor_pos),
            preferred_column: None,
            preserve_zero_width: false,
        });
    }

    fn apply_change(
        &mut self,
        buf: &dyn EditorBuffer,
        range: Range<usize>,
        linewise: bool,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let reg = self.selected_register.take();
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;

        let text = buf.text_slice(range.clone());
        let reg_text = if linewise && !text.ends_with('\n') { format!("{text}\n") } else { text };
        self.record_register(shared, reg, false, reg_text, linewise, effects);

        if !self.insert_undo_open {
            self.insert_undo_open = true;
            effects.push(VimEffect::BeginUndoGroup);
        }

        let (edit_range, replacement, new_cursor) = if linewise {
            // Preserve leading indentation and keep the line's trailing newline if present.
            let line = buf.offset_to_line(range.start);
            let lr = buf.line_range(line);
            let indent: String = buf.text_slice(lr).chars().take_while(|&c| c == ' ' || c == '\t').collect();
            let mut del_end = range.end;
            if del_end > range.start && buf.char_at(del_end - 1) == Some('\n') {
                del_end -= 1;
                if del_end > range.start && buf.char_at(del_end - 1) == Some('\r') {
                    del_end -= 1;
                }
            }
            let pos = range.start + indent.len();
            (range.start..del_end, indent, pos)
        } else {
            (range.clone(), String::new(), range.start)
        };

        if !edit_range.is_empty() || !replacement.is_empty() {
            effects.push(VimEffect::Edit { range: edit_range, text: replacement });
        }
        self.transition_mode(VimMode::Insert, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(new_cursor..new_cursor),
            preferred_column: None,
            preserve_zero_width: false,
        });
    }

    fn apply_yank(
        &mut self,
        buf: &dyn EditorBuffer,
        range: Range<usize>,
        linewise: bool,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let reg = self.selected_register.take();
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;

        let text = buf.text_slice(range.clone());
        let reg_text = if linewise && !text.ends_with('\n') { format!("{text}\n") } else { text };
        self.record_register(shared, reg, true, reg_text, linewise, effects);
        if shared.highlight_yank_ms > 0 && !range.is_empty() {
            effects.push(VimEffect::HighlightYank { ranges: one_range(range.clone()), duration_ms: shared.highlight_yank_ms });
        }

        let cursor = buf.clamp_normal_offset(range.start);
        self.transition_mode(VimMode::Normal, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(cursor..cursor),
            preferred_column: Some(buf.offset_to_char_col(cursor)),
            preserve_zero_width: false,
        });
    }

    fn apply_indent(
        &mut self,
        buf: &dyn EditorBuffer,
        range: Range<usize>,
        indent: bool,
        _shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;

        let first_line = buf.offset_to_line(range.start);
        let end_off = if range.end > range.start && buf.char_at(range.end - 1) == Some('\n') { range.end - 1 } else { range.end };
        let last_line = buf.offset_to_line(end_off).max(first_line);

        let spaces = " ".repeat(INDENT_WIDTH);
        let mut edits = Vec::new();
        for line in first_line..=last_line {
            let lr = buf.line_range(line);
            if indent {
                if !lr.is_empty() {
                    edits.push(VimEffect::Edit { range: lr.start..lr.start, text: spaces.clone() });
                }
            } else {
                let text = buf.text_slice(lr.clone());
                let remove_bytes =
                    if text.starts_with('\t') { 1 } else { text.bytes().take(INDENT_WIDTH).take_while(|&b| b == b' ').count() };
                if remove_bytes > 0 {
                    edits.push(VimEffect::Edit { range: lr.start..(lr.start + remove_bytes), text: String::new() });
                }
            }
        }
        effects.push(VimEffect::BreakUndoCoalescing);
        effects.extend(edits);

        let land = buf.line_to_offset(first_line);
        self.transition_mode(VimMode::Normal, effects);
        effects.push(VimEffect::SetSelections { selections: one_range(land..land), preferred_column: Some(0), preserve_zero_width: false });
    }

    fn apply_toggle_case_range(&mut self, buf: &dyn EditorBuffer, range: Range<usize>, effects: &mut Vec<VimEffect>) {
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;
        if !range.is_empty() {
            let flipped = toggle_case_str(&buf.text_slice(range.clone()));
            effects.push(VimEffect::BreakUndoCoalescing);
            effects.push(VimEffect::Edit { range: range.clone(), text: flipped });
        }
        let cursor = range.start;
        self.transition_mode(VimMode::Normal, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(cursor..cursor),
            preferred_column: Some(buf.offset_to_char_col(cursor)),
            preserve_zero_width: false,
        });
    }

    fn toggle_case_at_cursor(&mut self, buf: &dyn EditorBuffer, count: usize, effects: &mut Vec<VimEffect>) {
        let cur = buf.cursor();
        let lr = buf.line_range(buf.offset_to_line(cur));
        if cur >= lr.end {
            return;
        }
        let mut end = cur;
        for _ in 0..count {
            if end >= lr.end {
                break;
            }
            end = buf.next_char_boundary(end).min(lr.end);
        }
        let range = expand_for_atomic_spans(cur..end, &buf.atomic_spans());
        let flipped = toggle_case_str(&buf.text_slice(range.clone()));
        let new_lr_end = lr.end - range.len() + flipped.len();
        let after = range.start + flipped.len();
        let (land, preferred_col) = if after >= new_lr_end {
            let last_ch_len = flipped.chars().next_back().map_or(0, char::len_utf8);
            let pos = after.saturating_sub(last_ch_len);
            let col = buf.offset_to_char_col(range.start) + flipped.chars().count().saturating_sub(1);
            (pos, col)
        } else {
            let col = buf.offset_to_char_col(range.start) + flipped.chars().count();
            (after, col)
        };
        effects.push(VimEffect::BreakUndoCoalescing);
        effects.push(VimEffect::Edit { range, text: flipped });
        effects.push(VimEffect::SetSelections {
            selections: one_range(land..land),
            preferred_column: Some(preferred_col),
            preserve_zero_width: false,
        });
    }

    fn join_lines(&mut self, buf: &dyn EditorBuffer, count: usize, effects: &mut Vec<VimEffect>) {
        let start_line = buf.offset_to_line(buf.cursor());
        let joins = count.saturating_sub(1).max(1);
        let end_line = (start_line + joins).min(buf.line_count().saturating_sub(1));
        if end_line <= start_line {
            return;
        }
        let first_end = buf.line_range(start_line).end;
        let mut edits = Vec::new();
        for line in start_line..end_line {
            let cur_lr = buf.line_range(line);
            let next_lr = buf.line_range(line + 1);
            let next_text = buf.text_slice(next_lr.clone());
            let leading_ws: usize = next_text.chars().take_while(|&c| c == ' ' || c == '\t').map(char::len_utf8).sum();
            let join_range = cur_lr.end..(next_lr.start + leading_ws);
            let sep = if cur_lr.is_empty() || next_lr.start + leading_ws == next_lr.end { "" } else { " " };
            edits.push(VimEffect::Edit { range: join_range, text: sep.to_string() });
        }
        effects.push(VimEffect::BreakUndoCoalescing);
        effects.extend(edits);
        effects.push(VimEffect::SetSelections {
            selections: one_range(first_end..first_end),
            preferred_column: Some(buf.offset_to_char_col(first_end)),
            preserve_zero_width: false,
        });
    }

    fn put_register(
        &mut self,
        buf: &dyn EditorBuffer,
        shared: &VimShared,
        reg: char,
        after: bool,
        count: usize,
        effects: &mut Vec<VimEffect>,
    ) {
        let Some(entry) = shared.register(reg) else {
            return;
        };
        if entry.text.is_empty() {
            return;
        }
        let cur = buf.cursor();
        let repeated: String = std::iter::repeat_n(entry.text.as_str(), count.max(1)).collect();
        effects.push(VimEffect::BreakUndoCoalescing);
        if entry.linewise {
            let line = buf.offset_to_line(cur);
            let lr = buf.line_range(line);
            let body = repeated.trim_end_matches('\n');
            if after {
                let text = format!("\n{body}");
                let land = lr.end + 1;
                effects.push(VimEffect::Edit { range: lr.end..lr.end, text });
                effects.push(VimEffect::SetSelections {
                    selections: one_range(land..land),
                    preferred_column: Some(0),
                    preserve_zero_width: false,
                });
            } else {
                let text = format!("{body}\n");
                let land = lr.start;
                effects.push(VimEffect::Edit { range: lr.start..lr.start, text });
                effects.push(VimEffect::SetSelections {
                    selections: one_range(land..land),
                    preferred_column: Some(0),
                    preserve_zero_width: false,
                });
            }
        } else {
            let lr = buf.line_range(buf.offset_to_line(cur));
            let insert_at = if after && cur < lr.end { buf.next_char_boundary(cur) } else { cur };
            let last_char_len = repeated.chars().next_back().map_or(0, char::len_utf8);
            let land = insert_at + repeated.len().saturating_sub(last_char_len);
            effects.push(VimEffect::Edit { range: insert_at..insert_at, text: repeated });
            effects.push(VimEffect::SetSelections {
                selections: one_range(land..land),
                preferred_column: None,
                preserve_zero_width: false,
            });
        }
    }

    fn record_register(
        &self,
        shared: &mut VimShared,
        explicit_reg: Option<char>,
        is_yank: bool,
        text: String,
        linewise: bool,
        effects: &mut Vec<VimEffect>,
    ) {
        let target_name = explicit_reg.unwrap_or('"');
        effects.push(VimEffect::SetRegister { name: target_name, text: text.clone(), linewise });
        if let Some(sys) = shared.record_yank_or_delete(explicit_reg, is_yank, text, linewise) {
            effects.push(VimEffect::YankToSystemClipboard { text: sys });
        }
    }

    // ---- Visual modes ----

    fn enter_visual(&mut self, buf: &dyn EditorBuffer, linewise: bool, effects: &mut Vec<VimEffect>) {
        let cur = buf.clamp_normal_offset(buf.cursor());
        self.visual_anchor = Some(cur);
        self.visual_block = None;
        let next = if linewise { VimMode::VisualLine } else { VimMode::Visual };
        self.transition_mode(next, effects);
        self.emit_visual_selection(buf, cur, cur, effects);
    }

    fn enter_visual_block(&mut self, buf: &dyn EditorBuffer, effects: &mut Vec<VimEffect>) {
        let cur = buf.clamp_normal_offset(buf.cursor());
        let line = buf.offset_to_line(cur);
        let col = buf.offset_to_char_col(cur);
        self.visual_anchor = Some(cur);
        self.visual_block = Some(VisualBlockState { anchor_line: line, anchor_col: col, head_line: line, head_col: col });
        self.transition_mode(VimMode::VisualBlock, effects);
        self.emit_visual_block_selections(buf, effects);
    }

    fn visual_head(&self, buf: &dyn EditorBuffer) -> usize {
        if let Some(block) = self.visual_block {
            let line = block.head_line.min(buf.line_count().saturating_sub(1));
            let r = buf.line_range(line);
            let raw = buf.line_char_col_to_offset(line, block.head_col);
            return if r.is_empty() {
                r.start
            } else if raw >= r.end {
                buf.prev_char_boundary(r.end)
            } else {
                raw
            };
        }
        let anchor = self.visual_anchor.unwrap_or_else(|| buf.cursor());
        let sel = buf.selections().into_iter().next().unwrap_or(anchor..anchor);
        if sel.start > sel.end {
            sel.end
        } else if sel.start < anchor {
            sel.start
        } else if sel.end > sel.start {
            buf.prev_char_boundary(sel.end)
        } else {
            sel.start
        }
    }

    fn update_visual_head(&mut self, buf: &dyn EditorBuffer, target: MotionTarget, effects: &mut Vec<VimEffect>) {
        let clamped = buf.clamp_normal_offset(target.offset);
        let next_pref = if target.keep_preferred_column {
            self.effective_preferred_col(buf).or(target.preferred_column)
        } else {
            target.preferred_column
        };
        self.preferred_column = next_pref;

        if self.mode == VimMode::VisualBlock
            && let Some(mut block) = self.visual_block
        {
            block.head_line = buf.offset_to_line(clamped);
            block.head_col = next_pref.unwrap_or_else(|| buf.offset_to_char_col(clamped));
            if block.head_col >= usize::MAX / 4 {
                block.head_col = buf.offset_to_char_col(clamped);
            }
            self.visual_block = Some(block);
            self.emit_visual_block_selections(buf, effects);
            return;
        }

        let anchor = self.visual_anchor.unwrap_or(clamped);
        self.emit_visual_selection(buf, anchor, clamped, effects);
    }

    fn swap_visual_ends(&mut self, buf: &dyn EditorBuffer, effects: &mut Vec<VimEffect>) {
        if self.mode == VimMode::VisualBlock
            && let Some(mut block) = self.visual_block
        {
            std::mem::swap(&mut block.anchor_line, &mut block.head_line);
            std::mem::swap(&mut block.anchor_col, &mut block.head_col);
            self.visual_block = Some(block);
            self.emit_visual_block_selections(buf, effects);
            return;
        }
        let anchor = self.visual_anchor.unwrap_or_else(|| buf.cursor());
        let head = self.visual_head(buf);
        self.visual_anchor = Some(head);
        self.emit_visual_selection(buf, head, anchor, effects);
    }

    fn emit_visual_selection(&self, buf: &dyn EditorBuffer, anchor: usize, head: usize, effects: &mut Vec<VimEffect>) {
        let spans = buf.atomic_spans();
        let range = match self.mode {
            VimMode::VisualLine => {
                let l1 = buf.offset_to_line(anchor);
                let l2 = buf.offset_to_line(head);
                let first = l1.min(l2);
                let last = l1.max(l2);
                let start = buf.line_to_offset(first);
                let end = buf.line_range_with_newline(last).end;
                expand_for_atomic_spans(start..end, &spans)
            }
            _ => {
                let (lo, hi) = if anchor <= head { (anchor, head) } else { (head, anchor) };
                let hi_inc = if hi < buf.len() && buf.char_at(hi) != Some('\n') { buf.next_char_boundary(hi) } else { hi };
                let expanded = expand_for_atomic_spans(lo..hi_inc, &spans);
                if head < anchor { expanded.end..expanded.start } else { expanded }
            }
        };
        effects.push(VimEffect::SetSelections {
            selections: one_range(range),
            preferred_column: self.preferred_column,
            preserve_zero_width: false,
        });
    }

    fn emit_visual_block_selections(&self, buf: &dyn EditorBuffer, effects: &mut Vec<VimEffect>) {
        let Some(block) = self.visual_block else {
            return;
        };
        let ranges = self.compute_visual_block_ranges(buf, block);
        effects.push(VimEffect::SetSelections { selections: ranges, preferred_column: self.preferred_column, preserve_zero_width: true });
    }

    fn compute_visual_block_ranges(&self, buf: &dyn EditorBuffer, block: VisualBlockState) -> Vec<Range<usize>> {
        let max_line = buf.line_count().saturating_sub(1);
        let first_line = block.anchor_line.min(block.head_line).min(max_line);
        let last_line = block.anchor_line.max(block.head_line).min(max_line);
        let min_col = block.anchor_col.min(block.head_col);
        let max_col = block.anchor_col.max(block.head_col);
        let spans = buf.atomic_spans();

        let mut selections = Vec::with_capacity(last_line - first_line + 1);
        for line in first_line..=last_line {
            let lr = buf.line_range(line);
            if lr.is_empty() {
                // Keep a distinct zero-width caret on every empty line so Visual Block never collapses!
                selections.push(lr.start..lr.start);
                continue;
            }
            let start = buf.line_char_col_to_offset(line, min_col);
            if start >= lr.end {
                selections.push(lr.end..lr.end);
            } else {
                let end_at_col = buf.line_char_col_to_offset(line, max_col);
                let end_inc = if end_at_col < lr.end { buf.next_char_boundary(end_at_col) } else { lr.end };
                let range = expand_for_atomic_spans(start..end_inc, &spans);
                selections.push(range);
            }
        }
        selections
    }

    fn execute_visual_operator(
        &mut self,
        op: PendingOperator,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        if self.mode == VimMode::VisualBlock
            && let Some(block) = self.visual_block
        {
            self.execute_visual_block_operator(op, block, buf, shared, effects);
            return;
        }
        let linewise = self.mode == VimMode::VisualLine;
        let anchor = self.visual_anchor.unwrap_or_else(|| buf.cursor());
        let head = self.visual_head(buf);
        let range = if linewise {
            let l1 = buf.offset_to_line(anchor);
            let l2 = buf.offset_to_line(head);
            let first = l1.min(l2);
            let last = l1.max(l2);
            buf.line_to_offset(first)..buf.line_range_with_newline(last).end
        } else {
            let (lo, hi) = if anchor <= head { (anchor, head) } else { (head, anchor) };
            let hi_inc = if hi < buf.len() && buf.char_at(hi) != Some('\n') { buf.next_char_boundary(hi) } else { hi };
            lo..hi_inc
        };
        self.execute_operator_on_range(op, range, linewise, buf, shared, effects);
    }

    fn execute_visual_block_operator(
        &mut self,
        op: PendingOperator,
        block: VisualBlockState,
        buf: &dyn EditorBuffer,
        shared: &mut VimShared,
        effects: &mut Vec<VimEffect>,
    ) {
        let ranges = self.compute_visual_block_ranges(buf, block);
        let reg = self.selected_register.take();
        self.clear_pending();
        self.visual_anchor = None;
        self.visual_block = None;

        let combined_text: String = ranges.iter().map(|r| buf.text_slice(r.clone())).collect::<Vec<_>>().join("\n");
        let first_start = ranges.first().map_or(0, |r| r.start);

        match op {
            PendingOperator::Yank => {
                self.record_register(shared, reg, true, combined_text, false, effects);
                if shared.highlight_yank_ms > 0 {
                    effects.push(VimEffect::HighlightYank { ranges, duration_ms: shared.highlight_yank_ms });
                }
                self.transition_mode(VimMode::Normal, effects);
                effects.push(VimEffect::SetSelections {
                    selections: one_range(first_start..first_start),
                    preferred_column: Some(buf.offset_to_char_col(first_start)),
                    preserve_zero_width: false,
                });
            }
            PendingOperator::Delete => {
                self.record_register(shared, reg, false, combined_text, false, effects);
                effects.push(VimEffect::BreakUndoCoalescing);
                for range in ranges.into_iter().rev() {
                    if !range.is_empty() {
                        effects.push(VimEffect::Edit { range, text: String::new() });
                    }
                }
                self.transition_mode(VimMode::Normal, effects);
                effects.push(VimEffect::SetSelections {
                    selections: one_range(first_start..first_start),
                    preferred_column: None,
                    preserve_zero_width: false,
                });
            }
            PendingOperator::Change => {
                self.record_register(shared, reg, false, combined_text, false, effects);
                if !self.insert_undo_open {
                    self.insert_undo_open = true;
                    effects.push(VimEffect::BeginUndoGroup);
                }
                for range in ranges.iter().rev() {
                    if !range.is_empty() {
                        effects.push(VimEffect::Edit { range: range.clone(), text: String::new() });
                    }
                }
                self.transition_mode(VimMode::Insert, effects);
                effects.push(VimEffect::SetSelections {
                    selections: one_range(first_start..first_start),
                    preferred_column: None,
                    preserve_zero_width: false,
                });
            }
            PendingOperator::Indent | PendingOperator::Outdent => {
                let last_end = ranges.last().map_or(first_start, |r| r.end);
                self.apply_indent(buf, first_start..last_end, op == PendingOperator::Indent, shared, effects);
            }
            PendingOperator::ToggleCase => {
                effects.push(VimEffect::BreakUndoCoalescing);
                for range in ranges.into_iter().rev() {
                    if !range.is_empty() {
                        let flipped = toggle_case_str(&buf.text_slice(range.clone()));
                        effects.push(VimEffect::Edit { range, text: flipped });
                    }
                }
                self.transition_mode(VimMode::Normal, effects);
                effects.push(VimEffect::SetSelections {
                    selections: one_range(first_start..first_start),
                    preferred_column: None,
                    preserve_zero_width: false,
                });
            }
        }
    }

    fn active_linewise_range(&self, buf: &dyn EditorBuffer) -> Range<usize> {
        if self.mode.is_visual() {
            let anchor = self.visual_anchor.unwrap_or_else(|| buf.cursor());
            let head = self.visual_head(buf);
            let l1 = buf.offset_to_line(anchor);
            let l2 = buf.offset_to_line(head);
            let first = l1.min(l2);
            let last = l1.max(l2);
            buf.line_to_offset(first)..buf.line_range_with_newline(last).end
        } else {
            let line = buf.offset_to_line(buf.cursor());
            buf.line_range_with_newline(line)
        }
    }

    fn record_simple_change(&mut self, count: usize, keys: &[VimKey]) {
        if self.replaying_dot {
            return;
        }
        let mut seq = if count > 1 { count_to_keys(count) } else { Vec::new() };
        seq.extend_from_slice(keys);
        self.last_change = Some(seq);
    }

    fn start_insert_recording(&mut self, count: usize, keys: &[VimKey]) {
        if self.replaying_dot {
            return;
        }
        let mut seq = if count > 1 { count_to_keys(count) } else { Vec::new() };
        seq.extend_from_slice(keys);
        self.recording_change = Some(seq);
    }

    /// Replay a recorded `.` change against a snapshot of `buf`, collapsing the resulting
    /// edits into one atomic effect list so a single `feed_key(VimKey::char('.'))` works
    /// identically on both `StringBuffer` and `GpuiEditorAdapter`.
    fn replay_dot_on_readonly(&mut self, buf: &dyn EditorBuffer, seq: &[VimKey], shared: &mut VimShared, effects: &mut Vec<VimEffect>) {
        let mut scratch = crate::StringBuffer::new(buf.text_slice(0..buf.len()))
            .with_cursor(buf.cursor())
            .with_visible_lines(buf.visible_lines())
            .with_atomic_spans(buf.atomic_spans());
        scratch.selections = buf.selections();
        scratch.preferred_col = buf.preferred_column();
        let before = scratch.text.clone();

        let mut replay_engine = Self::new();
        replay_engine.replaying_dot = true;
        replay_engine.preferred_column = self.preferred_column;
        let _ = replay_engine.send_keys(seq, &mut scratch, shared, |b, eff| b.apply_effects(eff));

        let after = scratch.text;
        let new_cursor = scratch.cursor_offset;
        if before != after {
            // Emit a minimal common-prefix/common-suffix single edit so undo is atomic and clean.
            let (edit_range, replacement) = minimal_diff_edit(&before, &after);
            effects.push(VimEffect::BreakUndoCoalescing);
            effects.push(VimEffect::Edit { range: edit_range, text: replacement });
        }
        self.transition_mode(replay_engine.mode, effects);
        effects.push(VimEffect::SetSelections {
            selections: one_range(new_cursor..new_cursor),
            preferred_column: replay_engine.preferred_column,
            preserve_zero_width: false,
        });
    }
}

fn count_to_keys(count: usize) -> Vec<VimKey> {
    count.to_string().chars().map(VimKey::char).collect()
}

fn toggle_case_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_lowercase() {
            for u in ch.to_uppercase() {
                out.push(u);
            }
        } else if ch.is_uppercase() {
            for l in ch.to_lowercase() {
                out.push(l);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn minimal_diff_edit(before: &str, after: &str) -> (Range<usize>, String) {
    let mut prefix = 0usize;
    for (bc, ac) in before.chars().zip(after.chars()) {
        if bc != ac {
            break;
        }
        prefix += bc.len_utf8();
    }
    let before_tail = &before[prefix..];
    let after_tail = &after[prefix..];
    let mut suffix = 0usize;
    for (bc, ac) in before_tail.chars().rev().zip(after_tail.chars().rev()) {
        if bc != ac {
            break;
        }
        suffix += bc.len_utf8();
    }
    let end_before = before.len() - suffix;
    let end_after = after.len() - suffix;
    (prefix..end_before, after[prefix..end_after].to_string())
}

fn synthesize_insert_key(key: VimKey, buf: &dyn EditorBuffer) -> Vec<VimEffect> {
    if !key.is_unmodified_or_shift() {
        return Vec::new();
    }
    let cur = buf.cursor();
    match key.code {
        VimKeyCode::Char(ch) => {
            let s = ch.to_string();
            let next = cur + s.len();
            vec![
                VimEffect::Edit { range: cur..cur, text: s },
                VimEffect::SetSelections { selections: one_range(next..next), preferred_column: None, preserve_zero_width: false },
            ]
        }
        VimKeyCode::Enter => {
            let next = cur + 1;
            vec![
                VimEffect::Edit { range: cur..cur, text: "\n".to_string() },
                VimEffect::SetSelections { selections: one_range(next..next), preferred_column: None, preserve_zero_width: false },
            ]
        }
        VimKeyCode::Tab => {
            let s = " ".repeat(INDENT_WIDTH);
            let next = cur + s.len();
            vec![
                VimEffect::Edit { range: cur..cur, text: s },
                VimEffect::SetSelections { selections: one_range(next..next), preferred_column: None, preserve_zero_width: false },
            ]
        }
        VimKeyCode::Backspace => {
            if cur == 0 {
                return Vec::new();
            }
            let prev = buf.prev_char_boundary(cur);
            let range = expand_for_atomic_spans(prev..cur, &buf.atomic_spans());
            let next = range.start;
            vec![
                VimEffect::Edit { range, text: String::new() },
                VimEffect::SetSelections { selections: one_range(next..next), preferred_column: None, preserve_zero_width: false },
            ]
        }
        _ => Vec::new(),
    }
}
