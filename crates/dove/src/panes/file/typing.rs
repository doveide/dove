//! What shows under the code while you type ("Ask AI inside the editor"):
//!
//! - **The next edit**: after you rename a name on a line, the next place
//!   that still has the old name is pointed to ("↓ Tab  jump to line 88 ·
//!   same rename", "2 more after that"), that line lit with what it becomes
//!   ("→ self.wait"). Tab jumps there with the old name selected; Tab again
//!   makes the same rename and points to the next. Esc lets it go, and so
//!   does an edit on another line that isn't the same rename.
//! - **Where an agent is working**: with the caret on lines an agent is
//!   changing, a note under them says why no suggestion shows there ("No
//!   suggestions on lines 40–43 while Worker changes them. Ctrl+I there asks
//!   to wait or take over.").

use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Icon, h_flex,
    input::{EditorState, LineBackground, LineBackgroundCollection, LineGap, Rope, RopeExt as _},
};
use gpui_kit::*;

use super::FilePanel;
use crate::{
    kit::Role,
    theme::{tokens, with_alpha},
};

/// The jump row under the edited line.
const JUMP_ROW: f32 = 38.;
/// The note under an agent's lines.
const NOTE_ROW: f32 = 24.;
/// The most places counted.
const MOST: usize = 500;

/// A rename made on one line, and the places still to make it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rename {
    pub old: String,
    pub new: String,
    /// The line it was made on (0-based).
    row: usize,
    /// Byte offsets of the old name elsewhere, the nearest after `row`
    /// first.
    places: Vec<usize>,
    /// Tab jumped: the caret is on `places[0]`.
    jumped: bool,
}

/// The file pane's next edit and agent note.
pub(crate) struct Typing {
    /// The text before the last edit.
    prev: Option<Rope>,
    /// The line the edits are on (0-based), and its text before they began.
    editing: Option<(usize, String)>,
    rename: Option<Rename>,
    /// What the gaps show now: the hint's row, the agent note's lines.
    shown: (Option<usize>, Option<(Range<usize>, Role)>),
    /// The next place's line, lit.
    target: LineBackgroundCollection,
}

impl Typing {
    pub fn new(editor: &Entity<EditorState>, cx: &mut App) -> Self {
        let target = editor.update(cx, |editor, cx| editor.create_line_backgrounds_collection(Vec::new(), cx));
        Self { prev: None, editing: None, rename: None, shown: (None, None), target }
    }
}

fn is_word(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_name(text: &str) -> bool {
    text.chars().next().is_some_and(|ch| ch.is_alphabetic() || ch == '_') && text.chars().all(is_word)
}

/// The rename that turned `before` into `after`: the one name that
/// changed, whole (`debounce` → `wait`). `None` for any other edit.
pub(crate) fn rename(before: &str, after: &str) -> Option<(String, String)> {
    if before == after {
        return None;
    }
    let prefix: usize = before.chars().zip(after.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum();
    let room = before.len().min(after.len()) - prefix;
    let mut suffix = 0;
    for (a, b) in before[prefix..].chars().rev().zip(after[prefix..].chars().rev()) {
        if a != b || suffix + a.len_utf8() > room {
            break;
        }
        suffix += a.len_utf8();
    }
    // Out to the whole words on both sides.
    let start = before[..prefix].char_indices().rev().take_while(|(_, ch)| is_word(*ch)).last().map_or(prefix, |(at, _)| at);
    let tail =
        before[before.len() - suffix..].char_indices().take_while(|(_, ch)| is_word(*ch)).map(|(_, ch)| ch.len_utf8()).sum::<usize>();
    let suffix = suffix - tail;
    let old = &before[start..before.len() - suffix];
    let new = &after[start..after.len() - suffix];
    (is_name(old) && is_name(new) && old != new).then(|| (old.to_owned(), new.to_owned()))
}

/// Where `name` stands as a whole word in `text`, outside `skip`: the
/// places at or after `from` first, then the ones before it.
pub(crate) fn places(text: &str, name: &str, skip: &Range<usize>, from: usize) -> Vec<usize> {
    let mut found: Vec<usize> = text
        .match_indices(name)
        .map(|(at, _)| at)
        .filter(|at| !skip.contains(at))
        .filter(|&at| {
            let before = text[..at].chars().next_back().is_none_or(|ch| !is_word(ch));
            let after = text[at + name.len()..].chars().next().is_none_or(|ch| !is_word(ch));
            before && after
        })
        .take(MOST)
        .collect();
    let split = found.partition_point(|&at| at < from);
    found.rotate_left(split);
    found
}

/// What the place at `at` of `line` becomes, as its line's tag shows it:
/// the name with what leads to it ("self.debounce" → "self.wait").
pub(crate) fn becomes(line: &str, at: usize, new: &str) -> String {
    let lead =
        line[..at].char_indices().rev().take_while(|(_, ch)| is_word(*ch) || matches!(ch, '.' | ':')).last().map_or(at, |(start, _)| start);
    format!("{}{new}", &line[lead..at])
}

impl FilePanel {
    /// The buffer changed: follow the line being edited, and the rename
    /// made on it.
    pub(super) fn track_next_edit(&mut self, cx: &mut Context<Self>) {
        let editor = self.editor.read(cx);
        let rope = editor.text().clone();
        let caret = editor.cursor();
        let prev = self.ai.typing.prev.replace(rope.clone());
        let Some(prev) = prev else {
            return;
        };
        // Ctrl+I's change writes lines itself; lines added or taken away
        // aren't a rename. Skip multi-megabyte buffers to avoid full `to_string()`.
        if self.ai.has_change() || prev.lines_len() != rope.lines_len() || rope.len() > 2 * 1024 * 1024 {
            self.ai.typing.editing = None;
            self.set_rename(None, cx);
            return;
        }
        let row = rope.offset_to_point(caret.min(rope.len())).row;
        let line = |rope: &Rope| rope.slice(rope.line_start_offset(row)..rope.line_end_offset(row)).to_string();
        let before = match &self.ai.typing.editing {
            Some((at, before)) if *at == row => before.clone(),
            _ => {
                let before = line(&prev);
                self.ai.typing.editing = Some((row, before.clone()));
                before
            }
        };
        let found = rename(&before, &line(&rope)).and_then(|(old, new)| {
            let text = rope.to_string();
            let own = rope.line_start_offset(row)..rope.line_end_offset(row) + 1;
            let places = places(&text, &old, &own, own.end);
            (!places.is_empty()).then_some(Rename { old, new, row, places, jumped: false })
        });
        self.set_rename(found, cx);
    }

    fn set_rename(&mut self, rename: Option<Rename>, cx: &mut Context<Self>) {
        if self.ai.typing.rename == rename {
            return;
        }
        self.ai.typing.rename = rename;
        self.sync_typing(cx);
        self.light_next_place(cx);
    }

    /// While the hint shows: the edited line lit green (until Tab jumps
    /// away from it) and the next place's line purple.
    fn light_next_place(&mut self, cx: &mut Context<Self>) {
        let t = tokens(cx);
        let shown = self.ai.typing.shown.0.is_some();
        let rope = self.editor.read(cx).text();
        let line = |row: usize| rope.line_start_offset(row)..rope.line_end_offset(row).max(rope.line_start_offset(row) + 1).min(rope.len());
        let mut lit = Vec::new();
        if let Some(rename) = self.ai.typing.rename.as_ref().filter(|_| shown) {
            if !rename.jumped && rename.row < rope.lines_len() {
                lit.push(LineBackground::new(line(rename.row), with_alpha(t.green, 0x1c)));
            }
            if let Some(&at) = rename.places.first() {
                lit.push(LineBackground::new(line(rope.offset_to_point(at).row), with_alpha(t.purple, 0x0f)));
            }
        }
        self.ai.typing.target.set(lit, cx);
    }

    /// Whether `range` is the old name Tab jumped to and selected: the jump
    /// hint under it says what Tab does there, so no selection toolbar
    /// covers it.
    pub(super) fn is_next_edit_selection(&self, range: &Range<usize>) -> bool {
        self.ai
            .typing
            .rename
            .as_ref()
            .is_some_and(|rename| rename.jumped && rename.places.first() == Some(&range.start) && range.len() == rename.old.len())
    }

    /// The row the jump hint sits under while the caret is on it: the
    /// edited line, or the place Tab jumped to.
    fn hint_row(&self, cx: &App) -> Option<usize> {
        let rename = self.ai.typing.rename.as_ref()?;
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let caret = rope.offset_to_point(editor.cursor().min(rope.len())).row;
        let row = if rename.jumped { rope.offset_to_point(*rename.places.first()?).row } else { rename.row };
        (caret == row).then_some(row)
    }

    /// The agent's lines the caret is on while suggestions are on: the
    /// note says why none shows.
    fn busy_lines(&self, cx: &App) -> Option<(Range<usize>, Role)> {
        if !crate::settings::store::get::<bool>("editor.ai_suggestions", None) {
            return None;
        }
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let caret = rope.offset_to_point(editor.cursor().min(rope.len())).row;
        super::agent_changes::agent_editing_lines(&self.path, caret, cx)
    }

    /// The caret moved or the text changed: the hint and the note follow,
    /// their gaps laid out again only when what shows changed.
    pub(super) fn sync_typing(&mut self, cx: &mut Context<Self>) {
        // The text the first edit is told apart from.
        if self.ai.typing.prev.is_none() {
            self.ai.typing.prev = Some(self.editor.read(cx).text().clone());
        }
        let shown = (self.hint_row(cx), self.busy_lines(cx));
        if shown != self.ai.typing.shown {
            self.ai.typing.shown = shown;
            self.light_next_place(cx);
            self.set_line_gaps(cx);
        }
    }

    /// Tab: jump to the next place, or (there) make the same rename. False
    /// when Tab is the editor's: a suggestion or the completion menu shows,
    /// or there is no hint on the caret's line.
    pub(super) fn tab_next_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        {
            let editor = self.editor.read(cx);
            if editor.has_inline_completion() || editor.completion_menu_state().open {
                return false;
            }
        }
        if self.hint_row(cx).is_none() {
            return false;
        }
        let Some(rename) = self.ai.typing.rename.as_mut() else {
            return false;
        };
        let Some(&at) = rename.places.first() else {
            return false;
        };
        let range = at..at + rename.old.len();
        if !rename.jumped {
            rename.jumped = true;
            // The caret to the place (the editor scrolls to it), then the
            // old name selected.
            self.editor.update(cx, |editor, cx| {
                let position = editor.text().offset_to_position(range.end);
                editor.set_cursor_position(position, window, cx);
                editor.set_selected_range(range, cx);
            });
            self.sync_typing(cx);
            return true;
        }
        // The place may have moved under other edits: rename only the old
        // name still there.
        let new = rename.new.clone();
        let still = self.editor.read(cx).text().slice(range.clone()) == rename.old;
        if !still {
            self.set_rename(None, cx);
            return true;
        }
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
            editor.replace(new, window, cx);
        });
        true
    }

    /// Esc: the hint goes. Whether there was one to dismiss.
    pub(super) fn dismiss_next_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let editor = self.editor.read(cx);
        if self.ai.typing.shown.0.is_none() || editor.has_inline_completion() || editor.completion_menu_state().open {
            return false;
        }
        self.ai.typing.editing = None;
        self.set_rename(None, cx);
        true
    }

    /// The jump row under the hint's line, and the note under the agent's
    /// lines.
    pub(super) fn typing_gaps(&self, panel: WeakEntity<FilePanel>) -> Vec<LineGap> {
        let mut gaps = Vec::new();
        if let Some(row) = self.ai.typing.shown.0 {
            let panel = panel.clone();
            gaps.push(LineGap::new(row + 1, px(JUMP_ROW), move |_, cx| render_jump(&panel, cx)));
        }
        if let Some((lines, role)) = self.ai.typing.shown.1.clone() {
            gaps.push(LineGap::new(lines.end, px(NOTE_ROW), move |_, cx| render_note(&lines, role, cx)));
        }
        gaps
    }

    /// "→ self.wait" at the right of the next place's line.
    pub(super) fn render_next_place(&self, cx: &App) -> Option<AnyElement> {
        self.ai.typing.shown.0?;
        let rename = self.ai.typing.rename.as_ref()?;
        let &at = rename.places.first()?;
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let point = rope.offset_to_point(at);
        if !editor.visible_row_range().is_some_and(|rows| rows.contains(&point.row)) {
            return None;
        }
        let start = rope.line_start_offset(point.row);
        let line = rope.slice(start..rope.line_end_offset(point.row)).to_string();
        let bounds = editor.range_to_bounds(&(start..start))?;
        let pane = self.bounds.get();
        let t = tokens(cx);
        let top = bounds.top() - pane.top() + (bounds.size.height - px(16.)) / 2.;
        Some(
            div()
                .absolute()
                .right(px(10.))
                .top(top)
                .h(px(16.))
                .font_family(t.mono_font.clone())
                .text_size(px(12.))
                .text_color(t.purple)
                .child(format!("→ {}", becomes(&line, point.column, &rename.new)))
                .into_any_element(),
        )
    }
}

/// "↓ Tab  jump to line 88 · same rename   2 more after that".
fn render_jump(panel: &WeakEntity<FilePanel>, cx: &mut App) -> AnyElement {
    let Some(this) = panel.upgrade() else {
        return div().into_any_element();
    };
    let t = tokens(cx);
    let this = this.read(cx);
    let Some(rename) = this.ai.typing.rename.as_ref() else {
        return div().into_any_element();
    };
    let Some(&at) = rename.places.first() else {
        return div().into_any_element();
    };
    let rope = this.editor.read(cx).text();
    let target = rope.offset_to_point(at).row;
    let here = this.ai.typing.shown.0.unwrap_or(rename.row);
    let (icon, label) = if rename.jumped {
        (IconName::Sparkles, format!("rename to {} here", rename.new))
    } else {
        (if target < here { IconName::ArrowUp } else { IconName::ArrowDown }, format!("jump to line {} · same rename", target + 1))
    };
    let rest = rename.places.len() - 1;
    let more = match (rest, rename.jumped) {
        (0, _) => None,
        (1, false) => Some("1 more after that".to_owned()),
        (rest, false) => Some(format!("{rest} more after that")),
        (1, true) => Some("1 more after this".to_owned()),
        (rest, true) => Some(format!("{rest} more after this")),
    };
    let tab = panel.clone();
    h_flex()
        .id("next-edit")
        .w_full()
        .h(px(JUMP_ROW))
        .pl(px(57.))
        .gap(px(8.))
        .font_family(t.ui_font.clone())
        .child(
            h_flex()
                .id("next-edit-jump")
                .h(px(26.))
                .pl(px(8.))
                .pr(px(10.))
                .gap(px(6.))
                .rounded(px(7.))
                .bg(with_alpha(t.purple, 0x24))
                .border_1()
                .border_color(with_alpha(t.purple, 0x66))
                .cursor_pointer()
                .block_mouse_except_scroll()
                .on_click(move |_, window, cx| {
                    let _ = tab.update(cx, |this, cx| this.tab_next_edit(window, cx));
                })
                .child(Icon::new(icon).size(px(12.)).text_color(t.purple))
                .child(
                    div()
                        .px(px(6.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(t.surface_active)
                        .font_family(t.mono_font.clone())
                        .text_size(px(10.5))
                        .text_color(t.text_muted)
                        .child("Tab"),
                )
                .child(div().text_size(px(12.)).text_color(t.text).child(label)),
        )
        .children(more.map(|more| div().text_size(px(11.5)).text_color(t.text_muted).child(more)))
        .into_any_element()
}

/// "✦ No suggestions on lines 40–43 while Worker changes them. Ctrl+I
/// there asks to wait or take over."
fn render_note(lines: &Range<usize>, role: Role, cx: &mut App) -> AnyElement {
    let t = tokens(cx);
    let on = if lines.len() == 1 { format!("line {}", lines.start + 1) } else { format!("lines {}–{}", lines.start + 1, lines.end) };
    h_flex()
        .w_full()
        .h(px(NOTE_ROW))
        .pt(px(10.))
        .pl(px(57.))
        .gap(px(7.))
        .font_family(t.ui_font.clone())
        .child(Icon::new(IconName::Sparkles).size(px(13.)).text_color(t.text_muted))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(t.text_muted)
                .child(format!("No suggestions on {on} while {} changes them. Ctrl+I there asks to wait or take over.", role.label())),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{becomes, places, rename};
    use std::prelude::rust_2024::test;

    #[test]
    fn a_rename_is_one_whole_name_changed() {
        let pair = |old: &str, new: &str| Some((old.to_owned(), new.to_owned()));
        assert_eq!(rename("    let debounce = x.debounce();", "    let wait = x.debounce();"), pair("debounce", "wait"));
        // Typing in the middle of the name still names it whole.
        assert_eq!(rename("let debounce = 1;", "let debounced = 1;"), pair("debounce", "debounced"));
        assert_eq!(rename("let debounce = 1;", "let deb_ounce = 1;"), pair("debounce", "deb_ounce"));
        // Not a rename: a name typed where none was, a removed name, other edits.
        assert_eq!(rename("let  = 1;", "let a = 1;"), None);
        assert_eq!(rename("let a = 1;", "let  = 1;"), None);
        assert_eq!(rename("let a = 1;", "let a = 2;"), None);
        assert_eq!(rename("f(a, b)", "f(a.b)"), None);
        assert_eq!(rename("same", "same"), None);
    }

    #[test]
    fn places_are_whole_words_nearest_after_the_line_first() {
        let text = "a debounce\nlet wait = debounce_ms;\nself.debounce\ndebounce(x)\n";
        let own = 11..35;
        // Past the edited line first, then from the top; `debounce_ms` is another name.
        assert_eq!(places(text, "debounce", &own, own.end), vec![40, 49, 2]);
    }

    #[test]
    fn the_tag_shows_what_leads_to_the_name() {
        assert_eq!(becomes("    self.timer.restart(self.debounce, cx);", 28, "wait"), "self.wait");
        assert_eq!(becomes("Settings::debounce", 10, "wait"), "Settings::wait");
        assert_eq!(becomes("(debounce)", 1, "wait"), "wait");
    }
}
