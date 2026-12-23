//! Settings › Editor › Minimap: the file's code shrunk down next to the
//! scrollbar, as VS Code draws it. Each character is a 1px by 2px block in
//! its syntax colour and blanks stay empty, so the code's shape and colours
//! show; the part the editor shows is lit, and a press or drag on it
//! scrolls there.
//!
//! Only the lines the overview shows are drawn. Their runs (neighbouring
//! characters of one colour, one quad each) are kept per line until the
//! highlighter's revision or the theme changes, so a frame that only scrolls
//! colours just the lines it brings in.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::Hasher as _,
    ops::Range,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::component::ActiveTheme as _;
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
/// The columns the overview has room for.
const COLUMNS: usize = (WIDTH / CHAR) as usize;
/// The bytes that can make up `COLUMNS` columns: styles past them can't
/// show, so a long line is styled only this far.
const REACH: usize = COLUMNS * 4;
/// The code's opacity: its syntax colours, a little quieter than the text.
const INK: f32 = 0.75;

/// Whether the minimap shows; its last bounds, for presses; whether a press
/// on it is being dragged; its coloured lines.
#[derive(Default)]
pub(super) struct Minimap {
    pub on: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    dragging: Rc<Cell<bool>>,
    lines: Rc<RefCell<Lines>>,
}

/// Neighbouring characters of one colour on a line: the first column, how
/// many columns, the colour.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    column: u16,
    length: u16,
    color: Hsla,
}

/// What the kept lines were coloured with: the highlighter's revision
/// (`None` without one: then each line is checked against its text), the
/// syntax theme and the colour of unstyled text.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    syntax: Option<u64>,
    theme: usize,
    ink: Hsla,
}

/// A line's runs, with a hash of its text when there is no highlighter
/// revision to tell an edit.
struct Line {
    text: Option<u64>,
    runs: Vec<Run>,
}

/// The overview's lines as drawn, by buffer line.
#[derive(Default)]
struct Lines {
    key: Option<Key>,
    rows: HashMap<usize, Line>,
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

/// Where the editor scrolls to (its first line) for a press `row` rows
/// down the overview: the lit band centred on the press, as [`window`] will
/// draw it, the file's start and end as far as it goes.
fn scroll_to(total: usize, fit: usize, visible: f32, row: f32) -> f32 {
    let band = row - visible / 2.;
    if total <= fit {
        return band.max(0.);
    }
    // `window` draws the band `first / (total - visible)` of the way down
    // the overview's room for it, `fit - visible` rows.
    let scrollable = (total as f32 - visible).max(1.);
    (band / (fit as f32 - visible).max(1.)).clamp(0., 1.) * scrollable
}

/// The runs of a line whose text is `chars`, starting at byte `start`:
/// every non-blank character in the colour `styles` (ordered byte ranges)
/// gives it, else `ink`, at `INK` opacity; tabs count `TAB` columns, and
/// the line is cut at `COLUMNS`.
fn line_runs(chars: impl IntoIterator<Item = char>, start: usize, styles: &[(Range<usize>, HighlightStyle)], ink: Hsla) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut style = styles.partition_point(|(range, _)| range.end <= start);
    let mut offset = start;
    let mut column = 0;
    for c in chars {
        if column >= COLUMNS {
            break;
        }
        let width = if c == '\t' { TAB - column % TAB } else { 1 };
        if !c.is_whitespace() && !c.is_control() {
            while styles.get(style).is_some_and(|(range, _)| range.end <= offset) {
                style += 1;
            }
            let color =
                styles.get(style).filter(|(range, _)| range.start <= offset).and_then(|(_, highlight)| highlight.color).unwrap_or(ink);
            let color = Hsla { a: color.a * INK, ..color };
            match runs.last_mut() {
                Some(run) if run.color == color && usize::from(run.column + run.length) == column => run.length += 1,
                _ => runs.push(Run { column: column as u16, length: 1, color }),
            }
        }
        column += width;
        offset += c.len_utf8();
    }
    runs
}

/// The editor's lines, the first one it shows (in part), how many it has
/// room for, and its line height. Lines are the buffer's, as the overview
/// draws them: wrapped rows, folds and change cards are counted out.
fn view(state: &EditorState, line_height: Pixels) -> (usize, f32, f32, Pixels) {
    let line_height = state.line_height().unwrap_or(line_height).max(px(1.));
    let (_, viewport) = state.scroll_geometry();
    let y = (-state.scroll_offset().y).max(px(0.));
    let first = state.buffer_line_at_y(y, line_height);
    let visible = state.buffer_line_at_y(y + viewport.size.height, line_height) - first;
    (state.text().lines_len().max(1), first, visible, line_height)
}

impl Lines {
    /// Colour the lines `rows` of `state` that aren't kept yet, after
    /// dropping what `key` or an edit made stale and lines far off them.
    fn fill(&mut self, state: &EditorState, rows: Range<usize>, key: Key) {
        if self.key != Some(key) {
            self.rows.clear();
            self.key = Some(key);
        }
        let rope = state.text();
        if self.rows.len() > rows.len() * 4 + 64 {
            let keep = rows.start.saturating_sub(rows.len())..rows.end + rows.len();
            self.rows.retain(|line, _| keep.contains(line));
        }
        let hash = |line: usize| {
            key.syntax.is_none().then(|| {
                let mut hasher = std::hash::DefaultHasher::new();
                // Hash only up to REACH bytes (matching the overview width) so
                // multi-KB/MB TSV or minified lines are not hashed whole every frame.
                let mut remaining = REACH;
                for chunk in rope.slice_line(line).chunks() {
                    let bytes = chunk.as_bytes();
                    let take = bytes.len().min(remaining);
                    hasher.write(&bytes[..take]);
                    remaining -= take;
                    if remaining == 0 {
                        break;
                    }
                }
                hasher.finish()
            })
        };
        let mut missing = Vec::new();
        for line in rows {
            let text = hash(line);
            if self.rows.get(&line).is_none_or(|kept| kept.text != text) {
                missing.push((line, text));
            }
        }
        // One styles query per stretch of neighbouring lines, a long line
        // its own, styled only as far as the overview reaches.
        let long = |line: usize| rope.line_end_offset(line) - rope.line_start_offset(line) > REACH;
        let mut at = 0;
        while at < missing.len() {
            let first = missing[at].0;
            let mut end = at + 1;
            if !long(first) {
                while end < missing.len() && missing[end].0 == missing[end - 1].0 + 1 && !long(missing[end].0) {
                    end += 1;
                }
            }
            let start = rope.line_start_offset(first);
            let stop = if long(first) { start + REACH } else { rope.line_end_offset(missing[end - 1].0) };
            let styles = if key.syntax.is_some() { state.syntax_styles(start..stop.min(rope.len())) } else { Vec::new() };
            for &(line, text) in &missing[at..end] {
                let from = rope.line_start_offset(line);
                let runs = line_runs(rope.slice_line(line).chars(), from, &styles, key.ink);
                self.rows.insert(line, Line { text, runs });
            }
            at = end;
        }
    }
}

impl Minimap {
    /// The overview of `editor`'s text, or nothing while it's off.
    pub(super) fn render(&self, editor: &Entity<EditorState>, cx: &App) -> Option<AnyElement> {
        if !self.on {
            return None;
        }
        let t = tokens(cx);
        let ink = t.code_text;
        let default_line_height = t.editor_line_height;
        let band = t.surface_subtle;
        let press = {
            let editor = editor.downgrade();
            let bounds = self.bounds.clone();
            move |position: Point<Pixels>, cx: &mut App| {
                let Some(editor) = editor.upgrade() else { return };
                let (total, _, visible, line_height) = view(editor.read(cx), default_line_height);
                let area = bounds.get();
                let fit = (f32::from(area.size.height) / PITCH).floor() as usize;
                let target = scroll_to(total, fit, visible, f32::from(position.y - area.origin.y) / PITCH);
                editor.update(cx, |editor, cx| {
                    let x = editor.scroll_offset().x;
                    let y = editor.y_of_buffer_line(target, line_height);
                    editor.set_scroll_offset(point(x, -y), cx);
                });
            }
        };
        let drag = press.clone();
        let dragging = self.dragging.clone();
        let pressed = self.dragging.clone();
        let paint_bounds = self.bounds.clone();
        let editor = editor.clone();
        let lines = self.lines.clone();
        let painted = self.lines.clone();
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
                    pressed.set(true);
                    press(event.position, cx)
                })
                .child(
                    canvas(
                        move |area, _, cx| {
                            paint_bounds.set(area);
                            let state = editor.read(cx);
                            let (total, first, visible, _) = view(state, default_line_height);
                            let fit = (f32::from(area.size.height) / PITCH).floor() as usize;
                            let (top, lit) = window(total, fit, first, visible);
                            let rows = top..total.min(top + fit);
                            let key =
                                Key { syntax: state.syntax_revision(), theme: Arc::as_ptr(&cx.theme().highlight_theme) as usize, ink };
                            lines.borrow_mut().fill(state, rows.clone(), key);
                            let band = Bounds::new(
                                point(area.origin.x, area.origin.y + px(lit * PITCH)),
                                size(area.size.width, px((visible * PITCH).max(MARK))),
                            );
                            (rows, band)
                        },
                        move |area, (rows, lit), window, _| {
                            // A drag keeps scrolling past the overview's
                            // edges, until the button goes up.
                            let held = dragging.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != DispatchPhase::Bubble || !held.get() {
                                    return;
                                }
                                if event.pressed_button == Some(MouseButton::Left) {
                                    drag(event.position, cx)
                                } else {
                                    held.set(false);
                                }
                            });
                            let released = dragging.clone();
                            window.on_mouse_event(move |_: &MouseUpEvent, _, _, _| released.set(false));
                            window.paint_quad(fill(lit, band));
                            let lines = painted.borrow();
                            for (row, line) in rows.enumerate().filter_map(|(row, line)| Some((row, lines.rows.get(&line)?))) {
                                let y = area.origin.y + px(row as f32 * PITCH);
                                for run in &line.runs {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(area.origin.x + px(f32::from(run.column) * CHAR), y),
                                            size(px(f32::from(run.length) * CHAR), px(MARK)),
                                        ),
                                        run.color,
                                    ));
                                }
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
    fn a_press_centres_the_lit_band_on_it() {
        // A long file: wherever the press, the band then drawn is centred
        // on it, so a drag moves the band with the pointer.
        for row in [60., 100., 140.] {
            let first = scroll_to(1000, 200, 40., row);
            let (_, lit) = window(1000, 200, first, 40.);
            assert!((lit + 20. - row).abs() < 1., "row {row}: band at {lit}");
        }
        // Past the ends, the file's start and end.
        assert_eq!(scroll_to(1000, 200, 40., 0.), 0.);
        assert_eq!(scroll_to(1000, 200, 40., 200.), 960.);
        // A short file: the band's middle on the press.
        assert_eq!(scroll_to(50, 200, 30., 25.), 10.);
    }

    fn spans(runs: &[Run]) -> Vec<(u16, u16)> {
        runs.iter().map(|run| (run.column, run.length)).collect()
    }

    #[test]
    fn blanks_stay_empty_and_tabs_expand() {
        let ink = hsla(0., 0., 1., 1.);
        assert_eq!(spans(&line_runs("let x = 1;".chars(), 0, &[], ink)), vec![(0, 3), (4, 1), (6, 1), (8, 2)]);
        assert_eq!(spans(&line_runs("\tfoo".chars(), 0, &[], ink)), vec![(4, 3)]);
        assert_eq!(spans(&line_runs("x".repeat(COLUMNS + 10).chars(), 0, &[], ink)), vec![(0, COLUMNS as u16)]);
    }

    #[test]
    fn each_token_takes_its_syntax_colour() {
        let ink = hsla(0., 0., 1., 1.);
        let keyword = hsla(0.8, 0.5, 0.5, 1.);
        let number = hsla(0.1, 0.5, 0.5, 1.);
        let style = |color| HighlightStyle { color: Some(color), ..Default::default() };
        // "let x = 10;" at byte 100 of the file: `let` a keyword, `10` a
        // number, the rest unstyled.
        let styles = [(90..100, style(number)), (100..103, style(keyword)), (108..110, style(number))];
        let runs = line_runs("let x = 10;".chars(), 100, &styles, ink);
        let quiet = |color: Hsla| Hsla { a: INK, ..color };
        assert_eq!(
            runs,
            vec![
                Run { column: 0, length: 3, color: quiet(keyword) },
                Run { column: 4, length: 1, color: quiet(ink) },
                Run { column: 6, length: 1, color: quiet(ink) },
                Run { column: 8, length: 2, color: quiet(number) },
                Run { column: 10, length: 1, color: quiet(ink) },
            ]
        );
    }
}
