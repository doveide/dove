//! Settings › Editor › Minimap: a small overview of the file next to the
//! scrollbar. Each line is a row of 2px marks, one per run of characters,
//! with the part the editor shows lit; a press or drag on it scrolls there.

use std::{cell::Cell, rc::Rc};

use gpui_kit::component::input::{EditorState, RopeExt as _};
use gpui_kit::*;

use crate::theme::tokens;

/// The overview's width, and its distance from the editor's right edge
/// (left of the 6px scrollbar track, 2px from the edge).
pub(super) const WIDTH: f32 = 80.;
const RIGHT: f32 = 10.;
/// Each line's pitch and its marks' height; a character's width.
const PITCH: f32 = 3.;
const MARK: f32 = 2.;
const CHAR: f32 = 1.;
const TAB: usize = 4;

/// Whether the minimap shows; its last bounds, for presses.
#[derive(Default)]
pub(super) struct Minimap {
    pub on: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

/// Where the overview starts and what it lights, for a file of `total`
/// lines of which `visible` show from line `first`, with room for `fit`
/// lines: the overview's first line, then the lit band's first line and
/// length in the overview's rows. A file longer than the overview scrolls
/// it in proportion to the editor.
fn window(total: usize, fit: usize, first: f32, visible: f32) -> (usize, f32) {
    if total <= fit {
        return (0, first);
    }
    let scrollable = (total as f32 - visible).max(1.);
    let top = ((first / scrollable).clamp(0., 1.) * (total - fit) as f32).round() as usize;
    (top, first - top as f32)
}

/// The runs of non-blank characters of `line`, as (start column, length),
/// tabs counting `TAB` columns, cut at `columns`.
fn runs(line: &str, columns: usize) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut column = 0;
    let mut start: Option<usize> = None;
    for c in line.chars() {
        if column >= columns {
            break;
        }
        let blank = c.is_whitespace();
        match (blank, start) {
            (false, None) => start = Some(column),
            (true, Some(from)) => {
                runs.push((from, column - from));
                start = None;
            }
            _ => {}
        }
        column += if c == '\t' { TAB - column % TAB } else { 1 };
    }
    if let Some(from) = start {
        runs.push((from, column.min(columns) - from));
    }
    runs
}

impl Minimap {
    /// The overview of `editor`'s text, or nothing while it's off.
    pub(super) fn render(&self, editor: &Entity<EditorState>, cx: &App) -> Option<AnyElement> {
        if !self.on {
            return None;
        }
        let t = tokens(cx);
        let state = editor.read(cx);
        let rope = state.text().clone();
        let line_height = f32::from(state.line_height().unwrap_or(t.editor_line_height)).max(1.);
        let (_, viewport) = state.scroll_geometry();
        let offset = state.scroll_offset();
        let total = rope.lines_len().max(1);
        let first = (-f32::from(offset.y) / line_height).max(0.);
        let visible = f32::from(viewport.size.height) / line_height;
        let ink = crate::theme::with_alpha(t.code_text, 0x59);
        let band = t.veil(0x0f);
        let bounds = self.bounds.clone();
        let paint_bounds = self.bounds.clone();
        let press = {
            let editor = editor.downgrade();
            let bounds = self.bounds.clone();
            move |position: Point<Pixels>, cx: &mut App| {
                let Some(editor) = editor.upgrade() else { return };
                let area = bounds.get();
                let fit = (f32::from(area.size.height) / PITCH).floor() as usize;
                let (top, _) = window(total, fit, first, visible);
                let line = top as f32 + f32::from(position.y - area.origin.y) / PITCH;
                let target = (line - visible / 2.).max(0.);
                editor.update(cx, |editor, cx| {
                    let x = editor.scroll_offset().x;
                    editor.set_scroll_offset(point(x, px(-target * line_height)), cx);
                });
            }
        };
        let drag = press.clone();
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(RIGHT))
                .w(px(WIDTH))
                .cursor_default()
                .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                    cx.stop_propagation();
                    press(event.position, cx)
                })
                .on_mouse_move(move |event, _, cx| {
                    if event.pressed_button == Some(MouseButton::Left) && bounds.get().contains(&event.position) {
                        drag(event.position, cx)
                    }
                })
                .child(
                    canvas(
                        move |area, _, _| {
                            paint_bounds.set(area);
                            let fit = (f32::from(area.size.height) / PITCH).floor() as usize;
                            let (top, lit) = window(total, fit, first, visible);
                            let columns = (WIDTH / CHAR) as usize;
                            let mut marks = Vec::new();
                            for (row, line) in (top..total.min(top + fit)).enumerate() {
                                let text = rope.slice_line(line).to_string();
                                for (column, length) in runs(&text, columns) {
                                    marks.push(Bounds::new(
                                        point(area.origin.x + px(column as f32 * CHAR), area.origin.y + px(row as f32 * PITCH)),
                                        size(px(length as f32 * CHAR), px(MARK)),
                                    ));
                                }
                            }
                            let band = Bounds::new(
                                point(area.origin.x, area.origin.y + px(lit * PITCH)),
                                size(area.size.width, px((visible * PITCH).max(MARK))),
                            );
                            (marks, band)
                        },
                        move |_, (marks, lit), window, _| {
                            window.paint_quad(fill(lit, band));
                            for mark in marks {
                                window.paint_quad(fill(mark, ink));
                            }
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::rust_2024::test;

    #[test]
    fn a_short_file_never_scrolls_the_overview() {
        assert_eq!(window(50, 200, 10., 30.), (0, 10.));
    }

    #[test]
    fn a_long_file_scrolls_the_overview_in_step() {
        // At the top, both are at the top; at the end, both at the end.
        assert_eq!(window(1000, 200, 0., 40.), (0, 0.));
        let (top, lit) = window(1000, 200, 960., 40.);
        assert_eq!(top, 800);
        assert_eq!(lit, 160.);
    }

    #[test]
    fn runs_skip_blanks_and_expand_tabs() {
        assert_eq!(runs("let x = 1;", 80), vec![(0, 3), (4, 1), (6, 1), (8, 2)]);
        assert_eq!(runs("\tfoo", 80), vec![(4, 3)]);
        assert_eq!(runs("abcdef", 4), vec![(0, 4)]);
    }
}
