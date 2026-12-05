//! Where a Vim motion lands in the editor's rope. Offsets are UTF-8 bytes on
//! character boundaries; rows are the editor's lines (split at `\n`).

use gpui_kit::component::input::{Rope, RopeExt as _};

/// The character at `offset`.
pub(super) fn after(text: &Rope, offset: usize) -> Option<char> {
    text.char_at(offset)
}

/// The character that ends at `offset`.
pub(super) fn before(text: &Rope, offset: usize) -> Option<char> {
    if offset == 0 {
        return None;
    }
    text.chars_at(offset).reversed().next()
}

/// The boundary after the character at `offset` (`offset` at the text's end).
pub(super) fn next(text: &Rope, offset: usize) -> usize {
    offset + after(text, offset).map_or(0, char::len_utf8)
}

/// The boundary before the character that ends at `offset`.
pub(super) fn prev(text: &Rope, offset: usize) -> usize {
    offset - before(text, offset).map_or(0, char::len_utf8)
}

pub(super) fn row_of(text: &Rope, offset: usize) -> usize {
    text.offset_to_point(offset).row
}

pub(super) fn line_start(text: &Rope, row: usize) -> usize {
    text.line_start_offset(row)
}

/// The end of `row`, before its `\n`.
pub(super) fn line_end(text: &Rope, row: usize) -> usize {
    text.line_end_offset(row)
}

/// The last row a motion reaches: the empty row the editor shows after a
/// final `\n` is not a line of the file.
pub(super) fn last_row(text: &Rope) -> usize {
    let rows = text.lines_len();
    if rows > 1 && text.line_len(rows - 1) == 0 { rows - 2 } else { rows.saturating_sub(1) }
}

pub(super) fn first_nonblank(text: &Rope, row: usize) -> usize {
    let mut offset = line_start(text, row);
    while matches!(after(text, offset), Some(' ' | '\t')) {
        offset += 1;
    }
    offset
}

/// Where the cursor rests at the end of `row`: on its last character, or at
/// its start when it is empty.
pub(super) fn last_char(text: &Rope, row: usize) -> usize {
    let (start, end) = (line_start(text, row), line_end(text, row));
    if end > start { prev(text, end) } else { start }
}

/// `offset` moved back onto a character: a normal-mode cursor never stands
/// after its line's last one.
pub(super) fn rest(text: &Rope, offset: usize) -> usize {
    let offset = offset.min(text.len());
    offset.min(last_char(text, row_of(text, offset)))
}

/// The column of `offset` in its line, in characters.
pub(super) fn column(text: &Rope, offset: usize) -> usize {
    let start = line_start(text, row_of(text, offset));
    text.slice(start..offset).chars().count()
}

/// The place of `column` on `row`, or the row's last character before it.
pub(super) fn at_column(text: &Rope, row: usize, column: usize) -> usize {
    let (start, end) = (line_start(text, row), line_end(text, row));
    let offset = start + text.slice(start..end).chars().take(column).map(char::len_utf8).sum::<usize>();
    offset.min(last_char(text, row))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Blank,
    Newline,
    Word,
    Punctuation,
}

/// `big` words (`W`, `B`, `E`) are everything between blanks.
fn class(c: char, big: bool) -> Class {
    match c {
        '\n' => Class::Newline,
        c if c.is_whitespace() => Class::Blank,
        c if big || c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Punctuation,
    }
}

fn class_at(text: &Rope, offset: usize, big: bool) -> Option<Class> {
    after(text, offset).map(|c| class(c, big))
}

/// `w`: the start of the next word. An empty line is a word.
pub(super) fn word_forward(text: &Rope, mut offset: usize, big: bool) -> usize {
    let Some(start) = class_at(text, offset, big) else {
        return offset;
    };
    let mut at_line_start = false;
    match start {
        Class::Word | Class::Punctuation => {
            while class_at(text, offset, big) == Some(start) {
                offset = next(text, offset);
            }
        }
        Class::Newline => {
            offset += 1;
            at_line_start = true;
        }
        Class::Blank => {}
    }
    loop {
        match class_at(text, offset, big) {
            Some(Class::Blank) => {
                offset = next(text, offset);
                at_line_start = false;
            }
            Some(Class::Newline) if at_line_start => return offset,
            Some(Class::Newline) => {
                offset += 1;
                at_line_start = true;
            }
            _ => return offset,
        }
    }
}

/// `b`: the start of the word before `offset`.
pub(super) fn word_backward(text: &Rope, mut offset: usize, big: bool) -> usize {
    loop {
        match before(text, offset).map(|c| class(c, big)) {
            None => return 0,
            Some(Class::Blank) => offset = prev(text, offset),
            Some(Class::Newline) => {
                offset -= 1;
                // The `\n` just passed ends an empty line.
                if matches!(before(text, offset), None | Some('\n')) && after(text, offset) == Some('\n') {
                    return offset;
                }
            }
            Some(word) => {
                while before(text, offset).map(|c| class(c, big)) == Some(word) {
                    offset = prev(text, offset);
                }
                return offset;
            }
        }
    }
}

/// `e`: the last character of the word that ends after `offset`. With
/// `stay`, a word `offset` is in counts (`cw`).
pub(super) fn word_end(text: &Rope, mut offset: usize, big: bool, stay: bool) -> usize {
    if !stay {
        offset = next(text, offset);
    }
    while matches!(class_at(text, offset, big), Some(Class::Blank | Class::Newline)) {
        offset = next(text, offset);
    }
    let Some(word) = class_at(text, offset, big) else {
        return rest(text, offset);
    };
    loop {
        let following = next(text, offset);
        if class_at(text, following, big) != Some(word) {
            return offset;
        }
        offset = following;
    }
}

/// `f`, `t`, `F`, `T`: the `count`th `target` on the cursor's line.
pub(super) fn find(text: &Rope, offset: usize, target: char, forward: bool, till: bool, count: usize) -> Option<usize> {
    let mut left = count.max(1);
    if forward {
        let mut at = next(text, offset);
        while let Some(c) = after(text, at).filter(|c| *c != '\n') {
            if c == target {
                left -= 1;
                if left == 0 {
                    return Some(if till { prev(text, at) } else { at });
                }
            }
            at += c.len_utf8();
        }
    } else {
        let mut at = offset;
        while let Some(c) = before(text, at).filter(|c| *c != '\n') {
            at -= c.len_utf8();
            if c == target {
                left -= 1;
                if left == 0 {
                    return Some(if till { at + c.len_utf8() } else { at });
                }
            }
        }
    }
    None
}
