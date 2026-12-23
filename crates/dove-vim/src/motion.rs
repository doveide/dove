//! Pure Vim motion and text-object range calculations over [`EditorBuffer`].

use std::ops::Range;

use crate::{EditorBuffer, FindKind, SyntaxObjectKind, expand_for_atomic_spans, snap_offset_for_atomic_spans};

/// Kind of motion result when paired with an operator (`d`, `c`, `y`, `>`, `<`, `~`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotionKind {
    /// Exclusive characterwise motion (`w`, `b`, `0`, `^`, `h`, `l`, `{`, `}`).
    Exclusive,
    /// Inclusive characterwise motion (`e`, `E`, `$`, `%`, `f`, `t`).
    Inclusive,
    /// Linewise motion (`j`, `k`, `gg`, `G`, `H`, `M`, `L`).
    Linewise,
}

/// Target produced by evaluating a Vim motion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MotionTarget {
    pub offset: usize,
    pub kind: MotionKind,
    /// Updated `curswant` (character column), or `None` to preserve the previous one.
    pub preferred_column: Option<usize>,
    /// True if this motion preserves the caller's existing `preferred_column` (`j`/`k`/`<C-d>`/`<C-u>`).
    pub keep_preferred_column: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CharClass {
    Whitespace,
    Word,
    Punctuation,
}

fn classify_word(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' {
        CharClass::Word
    } else {
        CharClass::Punctuation
    }
}

fn classify_big_word(ch: char) -> CharClass {
    if ch.is_whitespace() { CharClass::Whitespace } else { CharClass::Word }
}

fn classify(ch: char, big_word: bool) -> CharClass {
    if big_word { classify_big_word(ch) } else { classify_word(ch) }
}

/// First non-blank byte offset on `line` (or `line_range.start` if all blank/empty).
pub fn first_non_blank(buf: &dyn EditorBuffer, line: usize) -> usize {
    let r = buf.line_range(line);
    let text = buf.text_slice(r.clone());
    for (idx, ch) in text.char_indices() {
        if ch != ' ' && ch != '\t' {
            return r.start + idx;
        }
    }
    if r.is_empty() { r.start } else { buf.prev_char_boundary(r.end) }
}

/// Move left by `count` characters on the current line (`h`).
pub fn move_left(buf: &dyn EditorBuffer, cursor: usize, count: usize) -> MotionTarget {
    let line = buf.offset_to_line(cursor);
    let r = buf.line_range(line);
    let spans = buf.atomic_spans();
    let mut pos = cursor.min(r.end);
    for _ in 0..count.max(1) {
        if pos <= r.start {
            break;
        }
        pos = buf.prev_char_boundary(pos);
        pos = snap_offset_for_atomic_spans(pos, &spans, false);
    }
    MotionTarget {
        offset: pos,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(pos)),
        keep_preferred_column: false,
    }
}

/// Move right by `count` characters on the current line (`l`).
pub fn move_right(buf: &dyn EditorBuffer, cursor: usize, count: usize, allow_eol: bool) -> MotionTarget {
    let line = buf.offset_to_line(cursor);
    let r = buf.line_range(line);
    let max_pos = if r.is_empty() {
        r.start
    } else if allow_eol {
        r.end
    } else {
        buf.prev_char_boundary(r.end)
    };
    let spans = buf.atomic_spans();
    let mut pos = cursor.min(max_pos);
    for _ in 0..count.max(1) {
        if pos >= max_pos {
            break;
        }
        pos = buf.next_char_boundary(pos).min(max_pos);
        pos = snap_offset_for_atomic_spans(pos, &spans, true).min(max_pos);
    }
    MotionTarget {
        offset: pos,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(pos)),
        keep_preferred_column: false,
    }
}

/// Move vertically by `delta` lines (`j`/`k`), preserving `preferred_col` (`curswant`)
/// and clamping to Normal-mode EOL when `allow_eol` is `false`.
pub fn move_vertical(buf: &dyn EditorBuffer, cursor: usize, delta: isize, preferred_col: Option<usize>, allow_eol: bool) -> MotionTarget {
    let cur_line = buf.offset_to_line(cursor);
    let col = preferred_col.unwrap_or_else(|| buf.offset_to_char_col(cursor));
    let max_line = buf.line_count().saturating_sub(1);
    let target_line = if delta < 0 { cur_line.saturating_sub(delta.unsigned_abs()) } else { (cur_line + delta as usize).min(max_line) };
    let r = buf.line_range(target_line);
    let raw = buf.line_char_col_to_offset(target_line, col);
    let mut pos = if r.is_empty() {
        r.start
    } else if !allow_eol && raw >= r.end {
        buf.prev_char_boundary(r.end)
    } else {
        raw
    };
    pos = snap_offset_for_atomic_spans(pos, &buf.atomic_spans(), false);
    MotionTarget { offset: pos, kind: MotionKind::Linewise, preferred_column: Some(col), keep_preferred_column: true }
}

/// Move to start of line (`0`).
pub fn move_line_start(buf: &dyn EditorBuffer, cursor: usize) -> MotionTarget {
    let line = buf.offset_to_line(cursor);
    let offset = buf.line_to_offset(line);
    MotionTarget { offset, kind: MotionKind::Exclusive, preferred_column: Some(0), keep_preferred_column: false }
}

/// Move to first non-blank character on line (`^`).
pub fn move_first_non_blank(buf: &dyn EditorBuffer, cursor: usize) -> MotionTarget {
    let line = buf.offset_to_line(cursor);
    let offset = first_non_blank(buf, line);
    MotionTarget {
        offset,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(offset)),
        keep_preferred_column: false,
    }
}

/// Move to end of line (`$`).
pub fn move_line_end(buf: &dyn EditorBuffer, cursor: usize, count: usize, allow_eol: bool) -> MotionTarget {
    let max_line = buf.line_count().saturating_sub(1);
    let target_line = (buf.offset_to_line(cursor) + count.saturating_sub(1)).min(max_line);
    let r = buf.line_range(target_line);
    let offset = if r.is_empty() {
        r.start
    } else if allow_eol {
        r.end
    } else {
        buf.prev_char_boundary(r.end)
    };
    MotionTarget { offset, kind: MotionKind::Inclusive, preferred_column: Some(usize::MAX / 2), keep_preferred_column: false }
}

/// Move to 1-indexed line `target_line_1based` (`gg`, `G`), landing on first non-blank.
pub fn move_to_line(buf: &dyn EditorBuffer, target_line_1based: usize) -> MotionTarget {
    let max_line = buf.line_count().saturating_sub(1);
    let line = target_line_1based.saturating_sub(1).min(max_line);
    let offset = first_non_blank(buf, line);
    MotionTarget {
        offset,
        kind: MotionKind::Linewise,
        preferred_column: Some(buf.offset_to_char_col(offset)),
        keep_preferred_column: false,
    }
}

/// Viewport top/middle/bottom (`H`/`M`/`L`).
pub fn move_viewport(buf: &dyn EditorBuffer, which: char, count: usize) -> MotionTarget {
    let vis = buf.visible_lines();
    let max_line = buf.line_count().saturating_sub(1);
    let top = vis.start.min(max_line);
    let bottom = vis.end.saturating_sub(1).min(max_line).max(top);
    let line = match which {
        'H' => (top + count.saturating_sub(1)).min(bottom),
        'L' => bottom.saturating_sub(count.saturating_sub(1)).max(top),
        _ => top + (bottom - top) / 2,
    };
    let offset = first_non_blank(buf, line);
    MotionTarget {
        offset,
        kind: MotionKind::Linewise,
        preferred_column: Some(buf.offset_to_char_col(offset)),
        keep_preferred_column: false,
    }
}

/// Half-page scroll motion (`<C-d>` / `<C-u>`).
pub fn move_half_page(buf: &dyn EditorBuffer, cursor: usize, down: bool, count: Option<usize>) -> MotionTarget {
    let vis = buf.visible_lines();
    let half = count.unwrap_or_else(|| (vis.end.saturating_sub(vis.start) / 2).max(1));
    let delta = if down { half as isize } else { -(half as isize) };
    move_vertical(buf, cursor, delta, buf.preferred_column(), false)
}

/// Forward word start (`w` / `W`).
pub fn move_word_forward(buf: &dyn EditorBuffer, cursor: usize, count: usize, big_word: bool, for_change: bool) -> MotionTarget {
    let len = buf.len();
    let mut pos = cursor.min(len);
    for step in 0..count.max(1) {
        if pos >= len {
            break;
        }
        let Some(first) = buf.char_at(pos) else { break };
        let start_class = classify(first, big_word);

        // `cw` in Vim behaves like `ce` when starting on a non-whitespace character.
        if for_change && step + 1 == count.max(1) && start_class != CharClass::Whitespace {
            let mut end = pos;
            while end < len {
                let Some(ch) = buf.char_at(end) else { break };
                if ch == '\n' || classify(ch, big_word) != start_class {
                    break;
                }
                end = buf.next_char_boundary(end);
            }
            return MotionTarget {
                offset: end,
                kind: MotionKind::Exclusive,
                preferred_column: Some(buf.offset_to_char_col(end)),
                keep_preferred_column: false,
            };
        }

        if start_class != CharClass::Whitespace {
            while pos < len {
                let Some(ch) = buf.char_at(pos) else { break };
                if classify(ch, big_word) != start_class {
                    break;
                }
                pos = buf.next_char_boundary(pos);
            }
        }
        // Skip whitespace (stopping on an empty line's start if crossing multiple newlines).
        let mut newlines = 0usize;
        while pos < len {
            let Some(ch) = buf.char_at(pos) else { break };
            if !ch.is_whitespace() {
                break;
            }
            if ch == '\n' {
                newlines += 1;
                pos = buf.next_char_boundary(pos);
                if newlines >= 2 {
                    break;
                }
            } else {
                pos = buf.next_char_boundary(pos);
            }
        }
    }
    MotionTarget {
        offset: pos,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(pos)),
        keep_preferred_column: false,
    }
}

/// Backward word start (`b` / `B`).
pub fn move_word_backward(buf: &dyn EditorBuffer, cursor: usize, count: usize, big_word: bool) -> MotionTarget {
    let mut pos = cursor.min(buf.len());
    for _ in 0..count.max(1) {
        if pos == 0 {
            break;
        }
        pos = buf.prev_char_boundary(pos);
        // Skip whitespace backwards.
        while pos > 0 && buf.char_at(pos).is_some_and(char::is_whitespace) {
            pos = buf.prev_char_boundary(pos);
        }
        if let Some(ch) = buf.char_at(pos) {
            let cls = classify(ch, big_word);
            while pos > 0 {
                let prev = buf.prev_char_boundary(pos);
                if buf.char_at(prev).is_some_and(|c| classify(c, big_word) == cls) {
                    pos = prev;
                } else {
                    break;
                }
            }
        }
    }
    MotionTarget {
        offset: pos,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(pos)),
        keep_preferred_column: false,
    }
}

/// Forward word end (`e` / `E`).
pub fn move_word_end(buf: &dyn EditorBuffer, cursor: usize, count: usize, big_word: bool) -> MotionTarget {
    let len = buf.len();
    let mut pos = cursor.min(len);
    for _ in 0..count.max(1) {
        if pos >= len {
            break;
        }
        pos = buf.next_char_boundary(pos);
        while pos < len && buf.char_at(pos).is_some_and(char::is_whitespace) {
            pos = buf.next_char_boundary(pos);
        }
        if pos >= len {
            pos = buf.prev_char_boundary(len);
            break;
        }
        if let Some(ch) = buf.char_at(pos) {
            let cls = classify(ch, big_word);
            loop {
                let next = buf.next_char_boundary(pos);
                if next < len && buf.char_at(next).is_some_and(|c| classify(c, big_word) == cls) {
                    pos = next;
                } else {
                    break;
                }
            }
        }
    }
    MotionTarget {
        offset: pos,
        kind: MotionKind::Inclusive,
        preferred_column: Some(buf.offset_to_char_col(pos)),
        keep_preferred_column: false,
    }
}

/// Paragraph motion (`{` / `}`).
pub fn move_paragraph(buf: &dyn EditorBuffer, cursor: usize, forward: bool, count: usize) -> MotionTarget {
    let total = buf.line_count();
    let mut line = buf.offset_to_line(cursor);
    let is_blank = |l: usize| buf.text_slice(buf.line_range(l)).trim().is_empty();

    for _ in 0..count.max(1) {
        if forward {
            while line + 1 < total && is_blank(line) {
                line += 1;
            }
            while line + 1 < total && !is_blank(line) {
                line += 1;
            }
        } else {
            if line == 0 {
                break;
            }
            line -= 1;
            while line > 0 && is_blank(line) {
                line -= 1;
            }
            while line > 0 && !is_blank(line - 1) {
                line -= 1;
            }
            if line > 0 && is_blank(line - 1) {
                line -= 1;
            }
        }
    }
    let offset = if forward && line + 1 == total && !is_blank(line) {
        let r = buf.line_range(line);
        if r.is_empty() { r.start } else { buf.prev_char_boundary(r.end) }
    } else {
        buf.line_to_offset(line)
    };
    MotionTarget {
        offset,
        kind: MotionKind::Exclusive,
        preferred_column: Some(buf.offset_to_char_col(offset)),
        keep_preferred_column: false,
    }
}

/// Matching bracket motion (`%`).
pub fn move_matching_bracket(buf: &dyn EditorBuffer, cursor: usize) -> Option<MotionTarget> {
    let line = buf.offset_to_line(cursor);
    let lr = buf.line_range(line);
    // Find bracket at cursor or later on the same line.
    let mut pos = cursor.min(lr.end);
    let (open_ch, close_ch, forward) = loop {
        if pos >= lr.end {
            return None;
        }
        match buf.char_at(pos)? {
            '(' => break ('(', ')', true),
            '[' => break ('[', ']', true),
            '{' => break ('{', '}', true),
            ')' => break ('(', ')', false),
            ']' => break ('[', ']', false),
            '}' => break ('{', '}', false),
            _ => pos = buf.next_char_boundary(pos),
        }
    };

    let mut depth = 0usize;
    if forward {
        let mut p = pos;
        while p < buf.len() {
            let ch = buf.char_at(p)?;
            if ch == open_ch {
                depth += 1;
            } else if ch == close_ch {
                depth -= 1;
                if depth == 0 {
                    return Some(MotionTarget {
                        offset: p,
                        kind: MotionKind::Inclusive,
                        preferred_column: Some(buf.offset_to_char_col(p)),
                        keep_preferred_column: false,
                    });
                }
            }
            p = buf.next_char_boundary(p);
        }
    } else {
        let mut p = pos;
        loop {
            let ch = buf.char_at(p)?;
            if ch == close_ch {
                depth += 1;
            } else if ch == open_ch {
                depth -= 1;
                if depth == 0 {
                    return Some(MotionTarget {
                        offset: p,
                        kind: MotionKind::Inclusive,
                        preferred_column: Some(buf.offset_to_char_col(p)),
                        keep_preferred_column: false,
                    });
                }
            }
            if p == 0 {
                break;
            }
            p = buf.prev_char_boundary(p);
        }
    }
    None
}

/// Inline character find (`f`/`F`/`t`/`T`, and repeated `;`/`,`).
pub fn find_char_on_line(buf: &dyn EditorBuffer, cursor: usize, kind: FindKind, target: char, count: usize) -> Option<MotionTarget> {
    let line = buf.offset_to_line(cursor);
    let lr = buf.line_range(line);
    let text = buf.text_slice(lr.clone());
    let rel_cursor = cursor.saturating_sub(lr.start).min(text.len());
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.is_empty() {
        return None;
    }
    let cur_idx = chars.iter().position(|(off, _)| *off >= rel_cursor).unwrap_or(chars.len() - 1);

    let mut remaining = count.max(1);
    let found_idx = match kind {
        FindKind::ForwardOn | FindKind::ForwardBefore => {
            let mut idx = None;
            for (i, &(_, ch)) in chars.iter().enumerate().skip(cur_idx + 1) {
                if ch == target {
                    remaining -= 1;
                    if remaining == 0 {
                        idx = Some(i);
                        break;
                    }
                }
            }
            let hit = idx?;
            if kind == FindKind::ForwardBefore { hit.saturating_sub(1) } else { hit }
        }
        FindKind::BackwardOn | FindKind::BackwardAfter => {
            let mut idx = None;
            for i in (0..cur_idx).rev() {
                if chars[i].1 == target {
                    remaining -= 1;
                    if remaining == 0 {
                        idx = Some(i);
                        break;
                    }
                }
            }
            let hit = idx?;
            if kind == FindKind::BackwardAfter { (hit + 1).min(chars.len() - 1) } else { hit }
        }
    };

    let offset = lr.start + chars[found_idx].0;
    let motion_kind = match kind {
        FindKind::ForwardOn | FindKind::ForwardBefore => MotionKind::Inclusive,
        FindKind::BackwardOn | FindKind::BackwardAfter => MotionKind::Exclusive,
    };
    Some(MotionTarget { offset, kind: motion_kind, preferred_column: Some(buf.offset_to_char_col(offset)), keep_preferred_column: false })
}

/// Convert `(start, target)` into an operator byte range (and whether it is linewise),
/// expanding atomically across any [`crate::AtomicSpan`].
pub fn operator_range(buf: &dyn EditorBuffer, start: usize, target: MotionTarget) -> (Range<usize>, bool) {
    let spans = buf.atomic_spans();
    match target.kind {
        MotionKind::Linewise => {
            let l1 = buf.offset_to_line(start);
            let l2 = buf.offset_to_line(target.offset);
            let first = l1.min(l2);
            let last = l1.max(l2);
            let r_start = buf.line_to_offset(first);
            let r_end = buf.line_range_with_newline(last).end;
            (expand_for_atomic_spans(r_start..r_end, &spans), true)
        }
        MotionKind::Exclusive => {
            let (lo, hi) = if start <= target.offset { (start, target.offset) } else { (target.offset, start) };
            (expand_for_atomic_spans(lo..hi, &spans), false)
        }
        MotionKind::Inclusive => {
            let (lo, hi) = if start <= target.offset { (start, target.offset) } else { (target.offset, start) };
            let hi_inc = if hi < buf.len() && buf.char_at(hi) != Some('\n') { buf.next_char_boundary(hi) } else { hi };
            (expand_for_atomic_spans(lo..hi_inc, &spans), false)
        }
    }
}

/// Resolve a text object (`iw`/`aw`, `iW`/`aW`, quotes, brackets, or syntax objects `af`/`if`/`ac`/`ic`/`aa`/`ia`/`as`/`is`).
pub fn text_object_range(buf: &dyn EditorBuffer, cursor: usize, inner: bool, object: char) -> Option<Range<usize>> {
    let raw = match object {
        'w' => word_text_object(buf, cursor, inner, false),
        'W' => word_text_object(buf, cursor, inner, true),
        'p' => paragraph_text_object(buf, cursor, inner),
        '"' | '\'' | '`' => quote_text_object(buf, cursor, inner, object),
        '(' | ')' | 'b' => delimited_text_object(buf, cursor, inner, '(', ')'),
        '[' | ']' => delimited_text_object(buf, cursor, inner, '[', ']'),
        '{' | '}' | 'B' => delimited_text_object(buf, cursor, inner, '{', '}'),
        '<' | '>' => delimited_text_object(buf, cursor, inner, '<', '>'),
        'f' => buf.syntax_node_range(cursor, SyntaxObjectKind::Function, inner),
        'c' => buf.syntax_node_range(cursor, SyntaxObjectKind::Class, inner),
        'a' => buf.syntax_node_range(cursor, SyntaxObjectKind::Argument, inner),
        's' => buf.syntax_node_range(cursor, SyntaxObjectKind::Scope, inner),
        _ => None,
    }?;
    Some(expand_for_atomic_spans(raw, &buf.atomic_spans()))
}

fn word_text_object(buf: &dyn EditorBuffer, cursor: usize, inner: bool, big_word: bool) -> Option<Range<usize>> {
    if buf.is_empty() {
        return None;
    }
    let pos = cursor.min(buf.prev_char_boundary(buf.len()));
    let ch = buf.char_at(pos)?;
    let cls = classify(ch, big_word);

    let mut start = pos;
    while start > 0 {
        let prev = buf.prev_char_boundary(start);
        if buf.char_at(prev).is_some_and(|c| c != '\n' && classify(c, big_word) == cls) {
            start = prev;
        } else {
            break;
        }
    }
    let mut end = buf.next_char_boundary(pos);
    while end < buf.len() {
        if buf.char_at(end).is_some_and(|c| c != '\n' && classify(c, big_word) == cls) {
            end = buf.next_char_boundary(end);
        } else {
            break;
        }
    }

    if !inner && cls != CharClass::Whitespace {
        // Include trailing horizontal whitespace if present; otherwise leading horizontal whitespace.
        let mut after = end;
        while after < buf.len() && buf.char_at(after).is_some_and(|c| c == ' ' || c == '\t') {
            after = buf.next_char_boundary(after);
        }
        if after > end {
            end = after;
        } else {
            let mut before = start;
            while before > 0 {
                let prev = buf.prev_char_boundary(before);
                if buf.char_at(prev).is_some_and(|c| c == ' ' || c == '\t') {
                    before = prev;
                } else {
                    break;
                }
            }
            start = before;
        }
    }

    Some(start..end)
}

fn quote_text_object(buf: &dyn EditorBuffer, cursor: usize, inner: bool, quote: char) -> Option<Range<usize>> {
    let line = buf.offset_to_line(cursor);
    let lr = buf.line_range(line);
    let text = buf.text_slice(lr.clone());
    let rel = cursor.saturating_sub(lr.start).min(text.len());

    // Collect unescaped quote byte positions on this line.
    let mut positions = Vec::new();
    let mut escaped = false;
    for (idx, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            positions.push(idx);
        }
    }
    if positions.len() < 2 {
        return None;
    }

    // Prefer a pair enclosing `rel`, else the next pair after `rel` on the same line.
    let mut chosen = None;
    for &[a, b] in positions.as_chunks::<2>().0 {
        if rel >= a && rel <= b {
            chosen = Some((a, b));
            break;
        }
        if a > rel && chosen.is_none() {
            chosen = Some((a, b));
        }
    }
    let (a, b) = chosen?;
    let qlen = quote.len_utf8();
    if inner { Some((lr.start + a + qlen)..(lr.start + b)) } else { Some((lr.start + a)..(lr.start + b + qlen)) }
}

fn delimited_text_object(buf: &dyn EditorBuffer, cursor: usize, inner: bool, open: char, close: char) -> Option<Range<usize>> {
    let len = buf.len();
    if len == 0 {
        return None;
    }
    let pos = cursor.min(buf.prev_char_boundary(len));

    // Find enclosing opening delimiter scanning backwards.
    let mut start = None;
    let mut depth = 0usize;
    let mut p = pos;
    loop {
        if let Some(ch) = buf.char_at(p) {
            if ch == open {
                if depth == 0 {
                    start = Some(p);
                    break;
                }
                depth -= 1;
            } else if ch == close && p != pos {
                depth += 1;
            }
        }
        if p == 0 {
            break;
        }
        p = buf.prev_char_boundary(p);
    }

    // If cursor isn't inside one, search forward on the same line for an opening delimiter.
    let open_pos = match start {
        Some(s) => s,
        None => {
            let lr = buf.line_range(buf.offset_to_line(pos));
            let mut q = pos;
            let mut found = None;
            while q < lr.end {
                if buf.char_at(q) == Some(open) {
                    found = Some(q);
                    break;
                }
                q = buf.next_char_boundary(q);
            }
            found?
        }
    };

    // Match forward to closing delimiter.
    let mut close_pos = None;
    let mut depth = 0usize;
    let mut q = open_pos;
    while q < len {
        if let Some(ch) = buf.char_at(q) {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    close_pos = Some(q);
                    break;
                }
            }
        }
        q = buf.next_char_boundary(q);
    }
    let close_pos = close_pos?;

    if inner { Some(buf.next_char_boundary(open_pos)..close_pos) } else { Some(open_pos..buf.next_char_boundary(close_pos)) }
}

fn paragraph_text_object(buf: &dyn EditorBuffer, cursor: usize, inner: bool) -> Option<Range<usize>> {
    let lines = buf.line_count();
    if lines == 0 {
        return None;
    }
    let cur_line = buf.offset_to_line(cursor).min(lines - 1);
    let is_blank = |line: usize| buf.text_slice(buf.line_range(line)).trim().is_empty();
    let cur_blank = is_blank(cur_line);

    let mut start_line = cur_line;
    while start_line > 0 && is_blank(start_line - 1) == cur_blank {
        start_line -= 1;
    }
    let mut end_line = cur_line;
    while end_line + 1 < lines && is_blank(end_line + 1) == cur_blank {
        end_line += 1;
    }

    if !inner {
        if !cur_blank {
            let mut after = end_line;
            while after + 1 < lines && is_blank(after + 1) {
                after += 1;
            }
            if after > end_line {
                end_line = after;
            } else {
                while start_line > 0 && is_blank(start_line - 1) {
                    start_line -= 1;
                }
            }
        } else {
            while end_line + 1 < lines && !is_blank(end_line + 1) {
                end_line += 1;
            }
        }
    }

    let start = buf.line_to_offset(start_line);
    let end = buf.line_range_with_newline(end_line).end;
    Some(start..end)
}
