//! Peek ("Editor · more interactions", Alt F12): the definition, a
//! reference, the type or an implementation of the symbol at the cursor, in
//! a small window under its line, without leaving the file. Esc or ✕
//! closes it; "Open file" goes there.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Sizable as _,
    Icon,
    input::{Editor, EditorState, GutterDecorationCollection, LineBackground, LineBackgroundCollection, RopeExt as _},
};
use gpui_kit::*;

use super::{FilePanel, read_text};
use crate::{
    lsp::{self, Goto, Reference},
    project::NoticeLevel,
    theme::{tokens, with_alpha},
    workspace::notify,
};

/// Lines of the place a peek shows.
const PEEK_LINES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Peek {
    Definition,
    References,
    TypeDefinition,
    Implementations,
}

/// An open peek window.
pub(crate) struct PeekView {
    /// The 0-based line it opened under.
    pub line: usize,
    pub target: Reference,
    /// "crates/dove/src · line 48".
    detail: SharedString,
    name: SharedString,
    editor: Entity<EditorState>,
    /// The peeked line's blue fill.
    _fill: LineBackgroundCollection,
    /// Empty: it keeps the change bar's 3px, so the code starts at 57 as
    /// in the file (16802).
    _strip: GutterDecorationCollection,
}

/// The lines a peek shows of `text` from 1-based `line`: up to
/// [`PEEK_LINES`], stopping after a line that closes the block, without
/// their common indent (16802's peek starts a method at the code's left).
pub(crate) fn excerpt(text: &str, line: u32) -> (String, Vec<u32>) {
    let start = line.saturating_sub(1) as usize;
    let mut lines = Vec::new();
    let mut numbers = Vec::new();
    for (ix, code) in text.lines().enumerate().skip(start).take(PEEK_LINES) {
        lines.push(code);
        numbers.push(ix as u32 + 1);
        if ix > start && code.trim() == "}" {
            break;
        }
    }
    let indent = lines
        .iter()
        .filter(|code| !code.trim().is_empty())
        .map(|code| code.len() - code.trim_start().len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = lines.iter().map(|code| code.get(indent..).unwrap_or("")).collect();
    (lines.join("\n"), numbers)
}

impl FilePanel {
    /// Find the places `peek` asks for and show the first under the
    /// cursor's line.
    pub(super) fn peek(&mut self, peek: Peek, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.lsp.clone() else {
            notify(window, cx, NoticeLevel::Info, format!("No language server for {}: nothing to peek at", self.name));
            return;
        };
        let (rope, offset) = {
            let editor = self.editor.read(cx);
            (editor.text().clone(), editor.cursor())
        };
        let line = rope.offset_to_point(offset).row;
        let places: Task<anyhow::Result<Vec<Reference>>> = match peek {
            Peek::Definition => {
                let links = doc.definitions(&rope, offset, window, cx);
                cx.background_executor().spawn(async move {
                    Ok(links
                        .await?
                        .into_iter()
                        .filter_map(|link| {
                            let path = dove_lsp::uri_to_path(&link.target_uri)?;
                            let start = link.target_selection_range.start;
                            Some(Reference { path, line: start.line + 1, col: start.character + 1, text: String::new() })
                        })
                        .collect())
                })
            }
            Peek::References => doc.references(&rope, offset, cx),
            Peek::TypeDefinition => doc.goto(Goto::TypeDefinition, &rope, offset, cx),
            Peek::Implementations => doc.goto(Goto::Implementation, &rope, offset, cx),
        };
        self.lsp_request = cx.spawn_in(window, async move |this, cx| {
            let places = places.await;
            let _ = this.update_in(cx, |this, window, cx| match places {
                Err(err) => notify(window, cx, NoticeLevel::Error, lsp::error_text(&err)),
                Ok(places) => match places.into_iter().next() {
                    None => notify(window, cx, NoticeLevel::Info, "Nothing to peek at here"),
                    Some(place) => this.open_peek(line, place, window, cx),
                },
            });
        });
    }

    fn open_peek(&mut self, line: usize, target: Reference, window: &mut Window, cx: &mut Context<Self>) {
        let text = if target.path == self.path {
            self.editor.read(cx).text().to_string()
        } else {
            match read_text(&target.path) {
                Ok((text, _)) => text,
                Err(err) => {
                    notify(window, cx, NoticeLevel::Error, err);
                    return;
                }
            }
        };
        let (code, numbers) = excerpt(&text, target.line);
        let t = tokens(cx);
        let language = crate::panes::language_for(&target.path);
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .line_number_text_size(t.line_number_size)
                .indent_guides(false)
                .soft_wrap(false)
                .default_value(code)
        });
        let (fill, strip) = editor.update(cx, |editor, cx| {
            editor.set_line_number_labels(Some(numbers.into()), cx);
            editor.set_readonly(true, cx);
            // The file's gutter: numbers in a 44px column, code at 57; no
            // number lit (16802's peek keeps them all faint).
            editor.set_gutter_geometry(Some(super::gutter::GEOMETRY), cx);
            editor.set_bright_line_numbers(Some(Vec::new()), cx);
            let first = editor.text().line_end_offset(0).max(1);
            (
                editor.create_line_backgrounds_collection(vec![LineBackground::new(0..first, with_alpha(t.blue, 0x1a))], cx),
                editor.create_gutter_decorations_collection(Vec::new(), cx),
            )
        });
        let relative = self.deps.project.read(cx).relative(&target.path).unwrap_or_else(|| target.path.to_string_lossy().into_owned());
        let dir = relative.rsplit_once('/').map_or(String::new(), |(dir, _)| dir.to_string());
        let name: SharedString = target.path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default().into();
        let detail = if dir.is_empty() { format!("line {}", target.line) } else { format!("{dir} · line {}", target.line) };
        self.peek = Some(PeekView { line, target, detail: detail.into(), name, editor, _fill: fill, _strip: strip });
        self.mark_menu_symbol(cx);
        cx.notify();
    }

    pub(super) fn close_peek(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.peek.take().is_some();
        if open {
            if let Some(mark) = &self.menu_mark {
                mark.set(Vec::new(), cx);
            }
            cx.notify();
        }
        open
    }

    /// The peek window, under its line, `width` wide from the pane's left
    /// plus 20 (the design's inset).
    pub(super) fn render_peek(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let peek = self.peek.as_ref()?;
        let t = tokens(cx);
        let editor = self.editor.read(cx);
        let rope = editor.text();
        let lines = rope.lines_len().max(1);
        let row = peek.line.min(lines - 1);
        // Scrolled away, the window goes with its line.
        if !editor.visible_row_range().is_some_and(|rows| rows.contains(&row)) {
            return None;
        }
        let start = rope.line_start_offset(row);
        let line_bounds = editor.range_to_bounds(&(start..start))?;
        let pane = self.bounds.get();
        let top = line_bounds.bottom() - pane.top() + px(2.);
        let rows = peek.editor.read(cx).text().lines_len().max(1);
        let height = t.editor_line_height * rows as f32 + px(14.);
        let target: PathBuf = peek.target.path.clone();
        let (line, col) = (peek.target.line, peek.target.col);
        let workspace = self.deps.workspace.clone();
        let close = cx.weak_entity();
        Some(
            div()
                .id("peek")
                .absolute()
                .left(px(20.))
                .right(px(20.))
                .top(top)
                .flex()
                .flex_col()
                .bg(t.input_bg)
                .border_1()
                .border_color(with_alpha(t.blue, 0x99))
                .rounded(px(8.))
                .shadow(vec![crate::theme::Tokens::drop_shadow(&t, 8., 20., 0x80)])
                .overflow_hidden()
                .occlude()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .pt(px(6.))
                        .pb(px(6.))
                        .pl(px(12.))
                        .pr(px(10.))
                        .bg(with_alpha(t.blue, 0x1a))
                        .child(Icon::new(IconName::FileText).size(px(13.)).text_color(t.blue))
                        .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).text_color(t.text).child(peek.name.clone()))
                        .child(div().text_size(px(11.5)).text_color(t.text_muted).child(peek.detail.clone()))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("peek-open")
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .text_color(t.blue)
                                .child("Open file")
                                .on_click(move |_, window, cx| {
                                    let target = target.clone();
                                    let _ = workspace.update(cx, |workspace, cx| workspace.open_file_at(target, line, col, window, cx));
                                }),
                        )
                        .child(
                            div()
                                .id("peek-close")
                                .cursor_pointer()
                                .child(Icon::new(IconName::X).size(px(16.)).text_color(t.text_muted))
                                .on_click(move |_, _, cx| {
                                    let _ = close.update(cx, |this, cx| this.close_peek(cx));
                                }),
                        ),
                )
                .child(
                    div()
                        .h(height)
                        .pt(px(6.))
                        .pb(px(8.))
                        .child(Editor::new(&peek.editor).bordered(false).xsmall().line_height(t.editor_line_height).h_full()),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::excerpt;

    #[test]
    fn a_peek_shows_the_place_and_stops_at_its_block_end() {
        let text = "a\nb\npub fn debounce(&self) -> Duration {\n    x\n}\nnext\nmore\n";
        assert_eq!(excerpt(text, 3), ("pub fn debounce(&self) -> Duration {\n    x\n}".to_string(), vec![3, 4, 5]));
        assert_eq!(excerpt(text, 6).1, vec![6, 7]);
        // A method keeps its body's indent under it, not the impl's.
        let text = "impl A {\n    pub fn debounce(&self) {\n\n        x\n    }\n}\n";
        assert_eq!(excerpt(text, 2).0, "pub fn debounce(&self) {\n\n    x\n}");
    }
}
