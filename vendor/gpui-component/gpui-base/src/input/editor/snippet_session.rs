//! dove patch (completion): inserting completions as snippets, and moving
//! through the tabstops of an inserted snippet.
//!
//! The snippet text logic lives in [`super::snippet`]; this module applies it
//! to the editor: per-cursor insertion, one undo step, selections and the
//! session kept in [`crate::input::EditorExtras`].

use std::ops::Range;

use gpui::{App, Context, Window};
use lsp_types::{CompletionItem, CompletionItemKind, CompletionTextEdit, TextEdit};

use crate::input::{
    EditorMode, InputBaseState, RopeExt,
    cursor::CursorSelection,
    snippet::{Snippet, SnippetSession},
};

/// What [`InputBaseState::insert_snippet`] inserts.
pub(crate) struct SnippetInsertion<'a> {
    /// Replaced at the primary cursor, in current document bytes.
    pub(crate) range: Range<usize>,
    pub(crate) text: &'a str,
    /// `text` is snippet syntax rather than plain text.
    pub(crate) is_snippet: bool,
    /// Indent continuation lines like the line inserted on.
    pub(crate) adjust_indentation: bool,
    /// Further edits (auto-imports), current document bytes.
    pub(crate) additional: Vec<(Range<usize>, String)>,
}

fn overlaps(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start == b.start || (a.start < b.end && b.start < a.end)
}

impl InputBaseState<EditorMode> {
    /// Insert a completion's text at every cursor, together with its
    /// additional edits, as one undo step.
    ///
    /// The primary cursor replaces `insertion.range`. Every other cursor
    /// replaces the same span around itself when the text there matches, or
    /// just its selection otherwise. A snippet with tabstops selects its
    /// first tabstop and starts a session (inside an active tabstop, the new
    /// stops are spliced into the running session); otherwise the cursors
    /// land on the final tabstop.
    pub(crate) fn insert_snippet(
        &mut self,
        insertion: SnippetInsertion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_editable() {
            return;
        }
        let primary = *self.selections.active();
        let range = insertion.range.clone();
        let around_cursor = range.start <= primary.start && primary.end <= range.end;

        // (replaced range, the selection it belongs to); primary first.
        let mut targets: Vec<(Range<usize>, CursorSelection)> = vec![(range.clone(), primary)];
        if around_cursor {
            let prefix = self.text.slice(range.start..primary.start).to_string();
            let suffix = self.text.slice(primary.end..range.end).to_string();
            for selection in self.selections.iter().skip(1) {
                let start = selection.start.checked_sub(prefix.len());
                let end = selection.end + suffix.len();
                let target = start
                    .filter(|&start| {
                        end <= self.text.len()
                            && self.text.is_char_boundary(start)
                            && self.text.is_char_boundary(end)
                            && self.text.slice(start..selection.start) == prefix.as_str()
                            && self.text.slice(selection.end..end) == suffix.as_str()
                    })
                    .map_or(selection.start..selection.end, |start| start..end);
                if !targets.iter().any(|(kept, _)| overlaps(kept, &target)) {
                    targets.push((target, *selection));
                }
            }
        }

        let indent_unit = self.mode.tab_size().to_string();
        let snippets: Vec<Snippet> = targets
            .iter()
            .map(|(target, selection)| {
                let mut snippet = if insertion.is_snippet {
                    let selection = selection.start..selection.end;
                    Snippet::parse(insertion.text, &mut |name| {
                        self.snippet_variable(name, &selection, cx)
                    })
                } else {
                    Snippet::plain(insertion.text)
                };
                if insertion.adjust_indentation {
                    let line_indent = self.line_indent_before(target.start);
                    snippet.adjust_indentation(&line_indent, &indent_unit);
                }
                snippet
            })
            .collect();

        let mut edits: Vec<(Range<usize>, String)> = targets
            .iter()
            .zip(&snippets)
            .map(|((target, _), snippet)| (target.clone(), snippet.text.clone()))
            .collect();
        // Additional edits must not touch the insertion (LSP requires it);
        // drop any that do rather than corrupt the text.
        for (range, text) in insertion.additional {
            if range.end <= self.text.len()
                && !edits.iter().any(|(kept, _)| overlaps(kept, &range))
            {
                edits.push((range, text));
            }
        }

        // Where each edit starts once all are applied.
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&ix| edits[ix].0.start);
        let mut new_starts = vec![0usize; edits.len()];
        let mut delta = 0isize;
        for ix in order {
            let (range, text) = &edits[ix];
            new_starts[ix] = (range.start as isize + delta) as usize;
            delta += text.len() as isize - range.len() as isize;
        }

        let selections_before: Vec<CursorSelection> = self.selections.iter().copied().collect();
        self.undo_manager.begin_transaction();
        self.undo_manager
            .record_selections(selections_before.clone(), selections_before.clone());
        self.completion_inserting = true;
        self.replace_text_in_ranges(&edits, window, cx);
        self.completion_inserting = false;

        let copies: Vec<(usize, &Snippet)> = snippets
            .iter()
            .enumerate()
            .map(|(ix, snippet)| (new_starts[ix], snippet))
            .collect();
        let starts_tabstops = !snippets[0].is_trivial();
        if starts_tabstops {
            let session = SnippetSession::new(&copies);
            let inserted = copies[0].0..copies[0].0 + copies[0].1.text.len();
            match self.extras.snippet_session.as_mut() {
                Some(outer) if outer.active_contains(&inserted) => outer.merge(session),
                _ => self.extras.snippet_session = Some(session),
            }
            self.select_snippet_tabstop();
        } else {
            let ranges = copies
                .iter()
                .map(|(offset, snippet)| {
                    let range = snippet.final_range();
                    offset + range.start..offset + range.end
                })
                .collect();
            self.select_ranges(ranges);
        }
        self.undo_manager
            .record_selections(selections_before, self.selections.iter().copied().collect());
        self.undo_manager.commit_transaction();
        // A plain insertion (such as a picked choice) leaves a running
        // session's tabstop as it is, without offering its choices again.
        if starts_tabstops {
            self.present_snippet_choices(cx);
        }
        self.scroll_to(self.cursor(), None, cx);
        cx.notify();
    }

    /// Move to the next or previous tabstop of the active snippet. Returns
    /// false, leaving the key to its default meaning, when there is no
    /// session, the cursor has left the snippet, or there is no previous
    /// tabstop.
    pub(crate) fn move_snippet_tabstop(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let cursor = self.cursor();
        let Some(session) = self.extras.snippet_session.as_mut() else {
            return false;
        };
        if !session.contains(cursor) {
            self.extras.snippet_session = None;
            return false;
        }

        let text = &self.text;
        let transform_edits = session.transform_edits(|range| text.slice(range).to_string());
        if !session.step(forward) {
            return false;
        }
        if !transform_edits.is_empty() {
            // The edits shift the session; keep the stop being entered.
            self.replace_text_in_ranges(&transform_edits, window, cx);
        }
        self.select_snippet_tabstop();
        self.present_snippet_choices(cx);
        self.scroll_to(self.cursor(), None, cx);
        cx.notify();
        true
    }

    /// Leave snippet mode, keeping the selections. Returns whether there was
    /// a session to leave.
    pub(crate) fn leave_snippet(&mut self, cx: &mut Context<Self>) -> bool {
        if self.extras.snippet_session.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    /// Select every editable occurrence of the active tabstop. Reaching the
    /// final tabstop ends the session.
    fn select_snippet_tabstop(&mut self) {
        let Some(session) = self.extras.snippet_session.as_ref() else {
            return;
        };
        let ranges = session.active_ranges();
        if session.is_at_final() {
            self.extras.snippet_session = None;
        }
        if !ranges.is_empty() {
            self.select_ranges(ranges);
        }
    }

    /// Replace the selections by `ranges`, the first one primary.
    fn select_ranges(&mut self, ranges: Vec<Range<usize>>) {
        let mut primary = *self.selections.active();
        let mut selections = Vec::with_capacity(ranges.len());
        for (ix, range) in ranges.into_iter().enumerate() {
            if ix == 0 {
                primary.start = range.start;
                primary.end = range.end;
                primary.reversed = false;
                primary.column_anchor = None;
                selections.push(primary);
            } else {
                let id = self.selections.generate_id();
                selections.push(CursorSelection::new(id, range.start, range.end));
            }
        }
        self.selections.replace_all(selections);
        self.selections.merge_overlapping();
        self.update_preferred_column();
    }

    /// Offer the values of an active choice tabstop (`${1|a,b|}`) in the
    /// completion menu; picking one replaces the tabstop.
    fn present_snippet_choices(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.extras.snippet_session.as_ref() else {
            return;
        };
        let choices = session.active_choices();
        let Some(range) = session.active_ranges().into_iter().next() else {
            return;
        };
        if choices.is_empty() {
            return;
        }
        let edit_range = lsp_types::Range::new(
            self.text.offset_to_position(range.start),
            self.text.offset_to_position(range.end),
        );
        let items = choices
            .iter()
            .enumerate()
            .map(|(ix, choice)| CompletionItem {
                label: choice.clone(),
                kind: Some(CompletionItemKind::VALUE),
                sort_text: Some(format!("{ix:04}")),
                filter_text: Some(String::new()),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                    edit_range,
                    choice.clone(),
                ))),
                ..Default::default()
            })
            .collect();
        self.present_completion_items(range.start, "", items, cx);
    }

    /// The whitespace a line starts with, up to `offset`.
    fn line_indent_before(&self, offset: usize) -> String {
        let row = self.text.offset_to_point(offset).row;
        let line_start = self.text.line_start_offset(row);
        self.text
            .slice(line_start..offset)
            .chars()
            .take_while(|ch| *ch == ' ' || *ch == '\t')
            .collect()
    }

    /// Values of the snippet variables an editor knows without a file:
    /// <https://code.visualstudio.com/docs/editing/userdefinedsnippets#_variables>.
    /// Others are unknown and become placeholders.
    fn snippet_variable(&self, name: &str, selection: &Range<usize>, cx: &App) -> Option<String> {
        let row = self.text.offset_to_point(selection.start).row;
        Some(match name {
            "TM_SELECTED_TEXT" => self.text.slice(selection.clone()).to_string(),
            "TM_CURRENT_LINE" => self.text.slice_line(row).to_string(),
            "TM_CURRENT_WORD" => self.text.word_at(selection.start),
            "TM_LINE_INDEX" => row.to_string(),
            "TM_LINE_NUMBER" => (row + 1).to_string(),
            "CLIPBOARD" => cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default(),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{EditorState, Escape, IndentInline, OutdentInline, Undo};
    use crate::theme::Theme;
    use gpui::{
        AppContext as _, Entity, EntityInputHandler, IntoElement, ParentElement, Render, Styled,
        TestAppContext, VisualTestContext, div,
    };
    use lsp_types::{InsertTextFormat, Position};

    struct Root(Entity<EditorState>);

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// Run `f` on an editor holding `text` with the cursor at `cursor`.
    fn with_editor(
        cx: &mut TestAppContext,
        text: &str,
        cursor: usize,
        f: impl FnOnce(&mut EditorState, &mut Window, &mut Context<EditorState>),
    ) {
        let mut editor = None;
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                cx.set_global(Theme::default());
                crate::input::init(cx);
                let state = cx.new(|cx| EditorState::new(window, cx));
                editor = Some(state.clone());
                cx.new(|_| Root(state))
            })
            .unwrap()
        });
        let editor = editor.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let text = text.to_string();
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_value(text, window, cx);
                state.set_selected_range(cursor..cursor, cx);
                f(state, window, cx);
            })
        });
    }

    fn edit(range: (u32, u32, u32, u32), new_text: &str) -> TextEdit {
        TextEdit::new(
            lsp_types::Range::new(Position::new(range.0, range.1), Position::new(range.2, range.3)),
            new_text.to_string(),
        )
    }

    fn snippet_item(range: (u32, u32, u32, u32), new_text: &str) -> CompletionItem {
        CompletionItem {
            label: new_text.to_string(),
            insert_text_format: Some(InsertTextFormat::SNIPPET),
            text_edit: Some(CompletionTextEdit::Edit(edit(range, new_text))),
            ..Default::default()
        }
    }

    fn ranges(state: &EditorState) -> Vec<Range<usize>> {
        let mut ranges: Vec<_> = state.selections.iter().map(|s| s.start..s.end).collect();
        ranges.sort_by_key(|range| range.start);
        ranges
    }

    fn type_text(
        state: &mut EditorState,
        text: &str,
        window: &mut Window,
        cx: &mut Context<EditorState>,
    ) {
        state.replace_text_in_range(None, text, window, cx);
    }

    #[gpui::test]
    fn tab_walks_placeholders_to_the_final_tabstop(cx: &mut TestAppContext) {
        with_editor(cx, "let x = fo", 10, |state, window, cx| {
            let item = snippet_item((0, 8, 0, 10), "foo(${1:a}, ${2:b})$0;");
            state.insert_completion(&item, 8..10, window, cx);
            assert_eq!(state.value(), "let x = foo(a, b);");
            assert_eq!(state.selected_range(), 12..13);

            type_text(state, "xy", window, cx);
            assert_eq!(state.value(), "let x = foo(xy, b);");
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.selected_range(), 16..17);
            state.outdent_inline(&OutdentInline, window, cx);
            assert_eq!(state.selected_range(), 12..14);
            state.indent_inline(&IndentInline, window, cx);
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.selected_range(), 18..18);
            assert!(state.extras.snippet_session.is_none());

            // Out of the snippet, Tab indents again.
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.value(), "let x = foo(xy, b)  ;");
        });
    }

    #[gpui::test]
    fn mirrors_are_edited_together(cx: &mut TestAppContext) {
        with_editor(cx, "", 0, |state, window, cx| {
            let item = snippet_item((0, 0, 0, 0), "let ${1:v} = 1; $1 + $1");
            state.insert_completion(&item, 0..0, window, cx);
            assert_eq!(state.value(), "let v = 1; v + v");
            assert_eq!(ranges(state), vec![4..5, 11..12, 15..16]);
            type_text(state, "ab", window, cx);
            assert_eq!(state.value(), "let ab = 1; ab + ab");
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(ranges(state), vec![19..19]);
        });
    }

    #[gpui::test]
    fn every_cursor_gets_the_completion(cx: &mut TestAppContext) {
        with_editor(cx, "fo\nfo\nxx", 2, |state, window, cx| {
            state.add_selection(5..5, cx);
            state.add_selection(8..8, cx);
            let item = CompletionItem {
                label: "foo".into(),
                text_edit: Some(CompletionTextEdit::Edit(edit((0, 0, 0, 2), "foo()"))),
                ..Default::default()
            };
            state.insert_completion(&item, 0..2, window, cx);
            // The third cursor has no "fo" before it, so it only inserts.
            assert_eq!(state.value(), "foo()\nfoo()\nxxfoo()");
            assert_eq!(ranges(state), vec![5..5, 11..11, 19..19]);
        });
    }

    #[gpui::test]
    fn additional_edits_undo_with_the_insertion(cx: &mut TestAppContext) {
        with_editor(cx, "\nHa", 3, |state, window, cx| {
            let item = CompletionItem {
                label: "HashMap".into(),
                text_edit: Some(CompletionTextEdit::Edit(edit((1, 0, 1, 2), "HashMap"))),
                additional_text_edits: Some(vec![edit(
                    (0, 0, 0, 0),
                    "use std::collections::HashMap;",
                )]),
                ..Default::default()
            };
            state.insert_completion(&item, 1..3, window, cx);
            assert_eq!(state.value(), "use std::collections::HashMap;\nHashMap");
            assert_eq!(state.selected_range(), 38..38);
            state.undo(&Undo, window, cx);
            assert_eq!(state.value(), "\nHa");
            assert_eq!(state.selected_range(), 3..3);
        });
    }

    #[gpui::test]
    fn insert_text_replaces_the_typed_word(cx: &mut TestAppContext) {
        with_editor(cx, "pri", 3, |state, window, cx| {
            let item = CompletionItem {
                label: "println!".into(),
                insert_text: Some("println!($0)".into()),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..Default::default()
            };
            state.insert_completion(&item, 0..3, window, cx);
            assert_eq!(state.value(), "println!()");
            assert_eq!(state.selected_range(), 9..9);
            assert!(state.extras.snippet_session.is_none());
        });
    }

    #[gpui::test]
    fn continuation_lines_take_the_line_indent(cx: &mut TestAppContext) {
        with_editor(cx, "    fo", 6, |state, window, cx| {
            let item = snippet_item((0, 4, 0, 6), "fn() {\n\t$0\n}");
            state.insert_completion(&item, 4..6, window, cx);
            assert_eq!(state.value(), "    fn() {\n      \n    }");
            assert_eq!(state.selected_range(), 17..17);
        });
    }

    #[gpui::test]
    fn escape_leaves_the_snippet(cx: &mut TestAppContext) {
        with_editor(cx, "", 0, |state, window, cx| {
            state.insert_completion(&snippet_item((0, 0, 0, 0), "f(${1:a}, $2)"), 0..0, window, cx);
            assert!(state.extras.snippet_session.is_some());
            state.escape(&Escape, window, cx);
            assert!(state.extras.snippet_session.is_none());
            assert_eq!(state.selected_range(), 2..3);
        });
    }

    #[gpui::test]
    fn choices_open_the_completion_menu(cx: &mut TestAppContext) {
        with_editor(cx, "", 0, |state, window, cx| {
            let item = snippet_item((0, 0, 0, 0), "${1|one,two|};");
            state.insert_completion(&item, 0..0, window, cx);
            assert_eq!(state.value(), "one;");
            assert_eq!(state.selected_range(), 0..3);
            assert!(state.completion_menu_state().open);

            let choice = CompletionItem {
                label: "two".into(),
                text_edit: Some(CompletionTextEdit::Edit(edit((0, 0, 0, 3), "two"))),
                ..Default::default()
            };
            state.insert_completion(&choice, 0..3, window, cx);
            assert_eq!(state.value(), "two;");
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.selected_range(), 4..4);
        });
    }

    #[gpui::test]
    fn a_snippet_inside_a_placeholder_nests(cx: &mut TestAppContext) {
        with_editor(cx, "", 0, |state, window, cx| {
            state.insert_completion(&snippet_item((0, 0, 0, 0), "outer($1, $2)"), 0..0, window, cx);
            assert_eq!(state.selected_range(), 6..6);
            let inner = snippet_item((0, 6, 0, 6), "inner(${1:x})");
            state.insert_completion(&inner, 6..6, window, cx);
            assert_eq!(state.value(), "outer(inner(x), )");
            assert_eq!(state.selected_range(), 12..13);
            // The inner snippet's end, then the outer's next tabstop.
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.selected_range(), 14..14);
            state.indent_inline(&IndentInline, window, cx);
            assert_eq!(state.selected_range(), 16..16);
        });
    }
}
