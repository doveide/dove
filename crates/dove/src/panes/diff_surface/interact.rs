//! What the pointer and the keys do to the rows: selecting text and whole
//! lines, copying what is selected, and the keys that act on "here" (the
//! next change, the fold here, this file).
//!
//! A selection is kept as two places in the text of the change (a file, a
//! side, a line, a byte), so it holds whatever is folded and whichever way
//! the sides are laid out. Each frame it is turned into rows ([`Span`]),
//! and only the rows on screen are compared with it.

use std::{cmp::Ordering, ops::Range};

use dove_diff::Side;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::{
    BodyKind, CODE_GAP, DiffSurface, EDGE, FoldStep, LANE, RULER, SurfaceEvent,
    act::{bar_button, glass_bar},
    model::{Body, HEADER_HEIGHT, ItemKind, LINE_HEIGHT, Mode, row_in_span, row_line},
    paint::{Placed, Tone},
    parts::count_label,
    select::{TextPoint, folded_in, lines_text, offset_at_column, source_offset, text_between, word_at},
};
use crate::{changes::FileId, theme::tokens};

/// The selection bar: its height, and the room kept around it.
const BAR_HEIGHT: f32 = 28.;
const BAR_GAP: f32 = 4.;
/// How far a row with nothing on the selection's side looks for the nearest
/// line that has something.
const FILLER_REACH: usize = 4096;
/// The fastest a drag past the edge scrolls, in pixels a frame.
const DRAG_SCROLL: f32 = 48.;
/// Where J and K put the change they go to, from the top of the viewport.
const CHANGE_TOP: f32 = HEADER_HEIGHT + 3. * LINE_HEIGHT;

/// A place in the text of a change: a byte of a line of one side of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Caret {
    pub file: FileId,
    pub side: Side,
    pub line: usize,
    /// A byte of the line.
    pub offset: usize,
}

/// What is selected: from `anchor` to `head`, either way round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Caret,
    pub head: Caret,
    /// Whole lines, picked in the number column.
    pub lines: bool,
}

/// One end of a selection against the rows as they are laid out now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct End {
    /// The file's place in the scroll.
    pub place: usize,
    /// The row, in the mode's numbering.
    pub row: usize,
    pub offset: usize,
    pub line: usize,
}

/// A selection against the rows as they are laid out now: `start` is at or
/// before `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: End,
    pub end: End,
    pub lines: bool,
    /// In split, the side it is on.
    pub side: Option<Side>,
}

impl Span {
    /// Whether `row` of the file at `place` is inside.
    pub fn covers(&self, place: usize, row: usize) -> bool {
        (self.start.place, self.start.row) <= (place, row) && (place, row) <= (self.end.place, self.end.row)
    }

    pub fn starts_at(&self, place: usize, row: usize) -> bool {
        (self.start.place, self.start.row) == (place, row)
    }

    pub fn ends_at(&self, place: usize, row: usize) -> bool {
        (self.end.place, self.end.row) == (place, row)
    }
}

/// What a drag extends the selection by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grain {
    Character,
    Word,
    Line,
    /// Whole lines, from the number column.
    Rows,
}

/// A selection being dragged out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Drag {
    grain: Grain,
    /// What the press itself picked: the drag never selects less.
    origin: (Caret, Caret),
    /// In split, the side the drag stays on.
    side: Option<Side>,
    /// Down the host's lane: the lines picked are to be commented on.
    lane: bool,
}

/// Which part of a row a place is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
    Lane,
    Numbers,
    Code,
}

/// How a row was found for a place that may not be on one.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Near {
    /// The place is on the row, this far below its top.
    On(f32),
    /// The row is the nearest above: its end.
    End,
    /// The row is the nearest below: its start.
    Start,
}

impl DiffSurface {
    pub(crate) fn set_selection(&mut self, selection: Option<Selection>, cx: &mut Context<Self>) {
        if self.selection != selection {
            self.selection = selection;
            cx.emit(SurfaceEvent::Selection);
            cx.notify();
        }
    }

    /// Where `caret` is among the rows now; `None` when its file or line is
    /// gone.
    fn end_of(&self, caret: &Caret) -> Option<End> {
        let place = self.place(caret.file)?;
        let data = self.files[place].data.as_ref()?;
        (caret.line < data.diff.lines(caret.side).len()).then(|| End {
            place,
            row: self.row_of(data, caret.side, caret.line),
            offset: caret.offset,
            line: caret.line,
        })
    }

    /// The selection against the rows as they are now; `None` when nothing
    /// is selected (a place alone selects nothing).
    pub(crate) fn span(&self) -> Option<Span> {
        let selection = self.selection?;
        // Side by side a selection is of one side.
        if self.mode == Mode::Split && selection.anchor.side != selection.head.side {
            return None;
        }
        let (anchor, head) = (self.end_of(&selection.anchor)?, self.end_of(&selection.head)?);
        if !selection.lines && anchor == head {
            return None;
        }
        let key = |end: &End| (end.place, end.row, end.offset);
        let (start, end) = if key(&anchor) <= key(&head) { (anchor, head) } else { (head, anchor) };
        Some(Span { start, end, lines: selection.lines, side: (self.mode == Mode::Split).then_some(selection.head.side) })
    }

    fn order(&self, a: &Caret, b: &Caret) -> Ordering {
        let key = |caret: &Caret| self.end_of(caret).map(|end| (end.place, end.row, end.offset));
        key(a).cmp(&key(b))
    }

    /// The byte of `line` of `side` drawn at `x` from the code column's
    /// left edge (as scrolled), `within` below the top of its row. `snap`:
    /// the nearest place between two characters (a selection's end);
    /// otherwise the character under `x`, or `None` beside the text.
    fn offset_in_row(&self, place: usize, row: usize, side: Side, line: usize, x: f32, within: f32, snap: bool) -> Option<usize> {
        let data = self.files[place].data.as_ref()?;
        let source = data.line(side, line);
        let display_row = (within / LINE_HEIGHT).floor().max(0.) as u32;
        let shape = self
            .shown
            .iter()
            .find(|shown| shown.place == place && shown.row == row)
            .and_then(|shown| shown.cells.iter().flatten().find(|cell| cell.side == side && cell.line == line && cell.tone != Tone::Filler))
            .and_then(|cell| cell.shape.as_ref());
        match shape {
            Some(shape) if snap => Some(source_offset(source, shape.boundary_at(display_row, x))),
            Some(shape) => shape.byte_at(display_row, x).map(|byte| source_offset(source, byte)),
            // Not drawn yet: the code font is monospace.
            None => {
                let column = (x / self.geometry.advance.max(1.)).max(0.);
                let offset = offset_at_column(source, if snap { column.round() } else { column.floor() } as u32);
                (snap || (x >= 0. && offset < source.len())).then_some(offset)
            }
        }
    }

    /// The row at `local` below the top of file `place`, or the nearest
    /// one: the end of the last row above a header, a fold row or a card,
    /// else the start of the first row below.
    fn row_near(&self, place: usize, local: f64) -> Option<(usize, usize, Near)> {
        let rows_of = |place: usize| {
            let state = &self.files[place];
            state.data.is_some().then_some(&state.sheet.items)
        };
        let span_of = |kind: &ItemKind| match kind {
            ItemKind::Rows(span) => Some(span.clone()),
            _ => None,
        };
        let state = &self.files[place];
        let index = state.sheet.item_at(local.max(0.));
        if let Some(items) = rows_of(place) {
            let item = &items[index];
            if let ItemKind::Rows(span) = &item.kind {
                let (row, top) = row_in_span(span, local - item.top, state.wrapped.as_deref());
                return Some((place, row, Near::On((local - item.top - top) as f32)));
            }
            if let Some(span) = items[..index].iter().rev().find_map(|item| span_of(&item.kind)) {
                return Some((place, span.end - 1, Near::End));
            }
        }
        let above = (0..place).rev().find_map(|place| {
            rows_of(place)?.iter().rev().find_map(|item| span_of(&item.kind)).map(|span| (place, span.end - 1, Near::End))
        });
        above.or_else(|| {
            (place..self.files.len()).find_map(|at| {
                let from = if at == place { index } else { 0 };
                rows_of(at)?[from..].iter().find_map(|item| span_of(&item.kind)).map(|span| (at, span.start, Near::Start))
            })
        })
    }

    /// The place in the text nearest `position` of the viewport, for the
    /// end of a selection: always somewhere while any file shows rows. In
    /// split the place is on `side`, or on the half `position` is over.
    fn nearest(&self, position: Point<Pixels>, side: Option<Side>) -> Option<Caret> {
        let geometry = self.geometry;
        let y = f32::from(position.y).clamp(0., (geometry.height - 1.).max(0.));
        let x = f32::from(position.x).clamp(0., (geometry.width - RULER - 1.).max(0.));
        let content = (self.scroll_top() + f64::from(y) - f64::from(self.lead)).max(0.);
        let at = self.stack.file_at(content)?;
        let (place, mut row, mut near) = self.row_near(at, content - self.stack.top(at))?;
        let state = &self.files[place];
        let data = state.data.as_ref()?;
        let half = side.unwrap_or(if self.mode == Mode::Split && x > geometry.cell { Side::New } else { Side::Old });
        let line_of = |row: usize| row_line(&data.diff, self.mode, half, row);
        let (side, line) = match line_of(row) {
            Some(found) => found,
            // Nothing on this half of the row: the line above, else below.
            None => {
                let rows = state.rows(self.mode);
                let above = (row.saturating_sub(FILLER_REACH)..row).rev().find_map(|row| line_of(row).map(|found| (row, found, Near::End)));
                let (found_row, found, found_near) = above.or_else(|| {
                    (row + 1..rows.min(row + FILLER_REACH)).find_map(|row| line_of(row).map(|found| (row, found, Near::Start)))
                })?;
                (row, near) = (found_row, found_near);
                found
            }
        };
        let offset = match near {
            Near::On(within) => {
                let in_code = x - geometry.cell_x(half) - geometry.code + self.scroll_x;
                self.offset_in_row(place, row, side, line, in_code, within, true).unwrap_or(0)
            }
            Near::End => data.line(side, line).len(),
            Near::Start => 0,
        };
        Some(Caret { file: state.id, side, line, offset })
    }

    /// The line `position` of the viewport is on, the part of its row, and
    /// (over the code) the character there.
    fn hit(&self, position: Point<Pixels>, snap: bool) -> Option<(Caret, Zone)> {
        let geometry = self.geometry;
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        if x < 0. || x >= geometry.width - RULER || y < 0. || y >= geometry.height {
            return None;
        }
        let content = self.scroll_top() + f64::from(y) - f64::from(self.lead);
        if content < 0. {
            return None;
        }
        let place = self.stack.file_at(content)?;
        if content - self.stack.top(place) >= self.files[place].sheet.height {
            return None;
        }
        let (place, row, Near::On(within)) = self.row_near(place, content - self.stack.top(place))? else {
            return None;
        };
        let state = &self.files[place];
        let data = state.data.as_ref()?;
        let half = if self.mode == Mode::Split && x > geometry.cell { Side::New } else { Side::Old };
        let (side, line) = row_line(&data.diff, self.mode, half, row)?;
        let in_cell = x - geometry.cell_x(half);
        let zone = if in_cell < LANE {
            Zone::Lane
        } else if in_cell < geometry.code - EDGE - CODE_GAP {
            Zone::Numbers
        } else {
            Zone::Code
        };
        let offset = match zone {
            Zone::Code => self.offset_in_row(place, row, side, line, in_cell - geometry.code + self.scroll_x, within, snap)?,
            _ => 0,
        };
        Some((Caret { file: state.id, side, line, offset }, zone))
    }

    /// The name at `position` of the viewport: its line and its bytes there.
    pub(crate) fn name_at(&self, position: Point<Pixels>) -> Option<(Caret, Range<usize>)> {
        let (caret, Zone::Code) = self.hit(position, false)? else {
            return None;
        };
        let data = self.state(caret.file)?.data.as_ref()?;
        let line = data.line(caret.side, caret.line);
        let word = word_at(line, caret.offset);
        line[word.clone()].chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_').then_some((caret, word))
    }

    /// The word or the line around `caret`, as two places.
    fn unit_around(&self, caret: Caret, grain: Grain) -> (Caret, Caret) {
        let line = self.state(caret.file).and_then(|state| state.data.as_ref()).map_or("", |data| data.line(caret.side, caret.line));
        let range = match grain {
            Grain::Word => word_at(line, caret.offset),
            Grain::Line => 0..line.len(),
            Grain::Character | Grain::Rows => caret.offset..caret.offset,
        };
        (Caret { offset: range.start, ..caret }, Caret { offset: range.end, ..caret })
    }

    /// The left button went down on the rows.
    pub(crate) fn press(&mut self, event: &MouseDownEvent, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.close_card(cx);
        let Some((caret, zone)) = self.hit(position, true) else {
            // A press on nothing lets go of what was selected.
            self.set_selection(None, cx);
            return;
        };
        let split_side = (self.mode == Mode::Split).then_some(caret.side);
        // Shift extends what is there, when it is of the same kind and (in
        // split) on the same side.
        let held = self.selection;
        let extends = |lines: bool| {
            held.filter(|selection| {
                event.modifiers.shift && selection.lines == lines && split_side.is_none_or(|side| side == selection.anchor.side)
            })
        };
        let (selection, drag) = match zone {
            // The lane is the host's: lines picked there are to be
            // commented on, when there is a host to do it.
            Zone::Lane if self.host.is_none() => return,
            Zone::Lane | Zone::Numbers => {
                let anchor = extends(true).filter(|_| zone == Zone::Numbers).map_or(caret, |selection| selection.anchor);
                (
                    Selection { anchor, head: caret, lines: true },
                    Drag { grain: Grain::Rows, origin: (anchor, anchor), side: split_side, lane: zone == Zone::Lane },
                )
            }
            Zone::Code if event.modifiers.secondary(cx) => {
                self.go_to_definition_at(caret, window, cx);
                return;
            }
            Zone::Code => {
                let grain = match event.click_count {
                    1 => Grain::Character,
                    2 => Grain::Word,
                    _ => Grain::Line,
                };
                let (start, end) = self.unit_around(caret, grain);
                let anchor = extends(false).map_or(start, |selection| selection.anchor);
                (Selection { anchor, head: end, lines: false }, Drag { grain, origin: (start, end), side: split_side, lane: false })
            }
        };
        self.current = None;
        self.drag = Some(drag);
        self.pointer = Some(position);
        self.set_selection(Some(selection), cx);
    }

    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The pointer moved with the button down: the selection's end follows
    /// it.
    pub(crate) fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.pointer = Some(position);
        let (Some(drag), Some(selection)) = (self.drag, self.selection) else {
            return;
        };
        let Some(caret) = self.nearest(position, drag.side) else {
            return;
        };
        let dragged = match drag.grain {
            Grain::Character | Grain::Rows => Selection { head: caret, ..selection },
            Grain::Word | Grain::Line => {
                let (start, end) = self.unit_around(caret, drag.grain);
                if self.order(&caret, &drag.origin.0) == Ordering::Less {
                    Selection { anchor: drag.origin.1, head: start, lines: false }
                } else {
                    Selection { anchor: drag.origin.0, head: end, lines: false }
                }
            }
        };
        self.set_selection(Some(dragged), cx);
    }

    /// The button came up.
    pub(crate) fn release(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        // Lines picked down the lane go to the host as a comment's lines.
        if drag.lane
            && let Some((file, side, lines)) = self.picked_lines()
        {
            self.set_selection(None, cx);
            cx.emit(SurfaceEvent::Comment { file, side, lines });
        }
        cx.notify();
    }

    /// While a drag holds the pointer past the top or the bottom, the rows
    /// scroll under it. Whether they did.
    pub(crate) fn drag_scroll(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(_), Some(pointer)) = (self.drag, self.pointer) else {
            return false;
        };
        let y = f32::from(pointer.y);
        let past = if y < 0. { y } else { (y - self.geometry.height).max(0.) };
        if past == 0. {
            return false;
        }
        let step = (past * 0.4).clamp(-DRAG_SCROLL, DRAG_SCROLL);
        let top = (self.scroll.top + f64::from(step)).clamp(0., self.max_scroll());
        if top == self.scroll.top {
            return false;
        }
        self.scroll.jump(top);
        self.drag_to(pointer, cx);
        true
    }

    /// The first place of the change's text on `side` (any side in
    /// unified), and the last.
    fn text_ends(&self, side: Side) -> Option<(Caret, Caret)> {
        let caret = |place: usize, row: usize, at_end: bool| {
            let state = &self.files[place];
            let data = state.data.as_ref()?;
            let (side, line) = row_line(&data.diff, self.mode, side, row)?;
            Some(Caret { file: state.id, side, line, offset: if at_end { data.line(side, line).len() } else { 0 } })
        };
        let shows = |place: &usize| self.files[*place].body == BodyKind::Rows;
        let first = (0..self.files.len())
            .filter(shows)
            .find_map(|place| (0..self.files[place].rows(self.mode).min(FILLER_REACH)).find_map(|row| caret(place, row, false)))?;
        let last = (0..self.files.len()).rev().filter(shows).find_map(|place| {
            let rows = self.files[place].rows(self.mode);
            (rows.saturating_sub(FILLER_REACH)..rows).rev().find_map(|row| caret(place, row, true))
        })?;
        Some((first, last))
    }

    /// Select the text of every file (in split, of the side the selection
    /// or the pointer is on, else the new one).
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let side = self.selection.map(|selection| selection.head.side).unwrap_or(Side::New);
        if let Some((anchor, head)) = self.text_ends(side) {
            self.set_selection(Some(Selection { anchor, head, lines: false }), cx);
        }
    }

    /// What is selected, as text: the lines themselves, without numbers or
    /// markers, folded lines included.
    pub fn selected_text(&self) -> Option<String> {
        let span = self.span()?;
        let side = span.side.unwrap_or(Side::New);
        let mut text = String::new();
        for place in span.start.place..=span.end.place {
            let state = &self.files[place];
            let (Some(data), BodyKind::Rows) = (&state.data, state.body) else {
                continue;
            };
            let rows = state.rows(self.mode);
            if rows == 0 {
                continue;
            }
            let from = if place == span.start.place {
                TextPoint { row: span.start.row, offset: span.start.offset }
            } else {
                TextPoint { row: 0, offset: 0 }
            };
            let to = if place == span.end.place {
                TextPoint { row: span.end.row, offset: span.end.offset }
            } else {
                TextPoint { row: rows - 1, offset: usize::MAX }
            };
            if span.lines {
                text.push_str(&lines_text(&data.diff, &data.old, &data.new, self.mode, side, from.row..to.row + 1));
            } else {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&text_between(&data.diff, &data.old, &data.new, self.mode, side, from, to));
            }
        }
        Some(text)
    }

    /// Put what is selected on the clipboard.
    pub fn copy_selection(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text().filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// How many lines a line selection holds, and how many of them are
    /// folded away.
    fn picked_counts(&self, span: &Span) -> (usize, usize) {
        let side = span.side.unwrap_or(Side::New);
        let (mut lines, mut folded) = (0, 0);
        for place in span.start.place..=span.end.place {
            let state = &self.files[place];
            let (Some(data), BodyKind::Rows) = (&state.data, state.body) else {
                continue;
            };
            let rows = state.rows(self.mode);
            if rows == 0 {
                continue;
            }
            let first = if place == span.start.place { span.start.row } else { 0 };
            let last = if place == span.end.place { span.end.row } else { rows - 1 };
            lines += match self.mode {
                Mode::Unified => last + 1 - first,
                // The ends are on lines of the side, and its lines run on
                // in order between them.
                Mode::Split => {
                    let count = data.diff.lines(side).len();
                    let from = if place == span.start.place { span.start.line } else { 0 };
                    let to = if place == span.end.place { span.end.line + 1 } else { count };
                    to.saturating_sub(from)
                }
            };
            folded += folded_in(&data.regions, &state.open, self.mode, &(first..last + 1));
        }
        (lines, folded)
    }

    /// The bar under a line selection: how much is picked, what the source
    /// can do to the changed lines in it, and Copy.
    pub(crate) fn selection_bar(&mut self, span: &Span, cx: &mut Context<Self>) -> Option<Placed> {
        let t = tokens(cx);
        let (lines, folded) = self.picked_counts(span);
        if lines == 0 {
            return None;
        }
        // Under the selection's last row, kept on screen.
        let state = &self.files[span.end.place];
        let bottom = self.file_top(span.end.place) + state.sheet.row_top(span.end.row, state.wrapped.as_deref())? + f64::from(LINE_HEIGHT)
            - self.scroll_top();
        let y = (bottom as f32 + BAR_GAP)
            .clamp(HEADER_HEIGHT + BAR_GAP, (self.geometry.height - BAR_HEIGHT - BAR_GAP).max(HEADER_HEIGHT + BAR_GAP));
        let side = span.side.unwrap_or(Side::Old);
        let label = match (lines, folded) {
            (1, _) => "1 line".to_string(),
            (lines, 0) => format!("{} lines", count_label(lines)),
            (lines, folded) => format!("{} lines \u{b7} {} folded", count_label(lines), count_label(folded)),
        };
        let acts = self.selection_acts(span, &t, cx);
        let comment = self.host.is_some().then(|| {
            bar_button("diff-selection-comment", IconName::MessageSquarePlus, "Comment", Some("C"), false, &t).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some((file, side, lines)) = this.picked_lines() {
                        this.set_selection(None, cx);
                        cx.emit(SurfaceEvent::Comment { file, side, lines });
                    }
                },
            ))
        });
        let bar = glass_bar("diff-selection-bar", &t)
            .child(div().px(px(8.)).text_size(px(11.5)).text_color(t.text_muted).child(label))
            .children(acts)
            .children(comment)
            .child(
                bar_button(
                    "diff-selection-copy",
                    IconName::Copy,
                    "Copy",
                    Some(concat!(crate::actions::secondary_name!(), " C")),
                    false,
                    &t,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_selection(cx))),
            );
        let element = h_flex().size_full().justify_end().pr(px(10.)).child(bar).into_any_element();
        Some(Placed { element, x: self.geometry.cell_x(side), y, width: self.geometry.cell_width(side), height: BAR_HEIGHT, moving: false })
    }

    /// Where "here" is down the viewport for the keys that act on what is
    /// here: under the pointer, else at the change the keys last went to
    /// or the selection's end when that is on screen, else at the top.
    pub(crate) fn here(&self) -> f32 {
        let visible = |y: f32| (0.0..self.geometry.height).contains(&y);
        if let Some(pointer) = self.pointer.map(|pointer| f32::from(pointer.y)).filter(|y| visible(*y)) {
            return pointer;
        }
        let current = self.current.and_then(|(file, block)| {
            let place = self.place(file)?;
            let data = self.files[place].data.as_ref()?;
            let block = &data.diff.blocks()[data.diff.block_with_id(block)?];
            self.row_y(place, self.block_rows(block).start)
        });
        let selected = || self.selection.and_then(|selection| self.end_of(&selection.head)).and_then(|end| self.row_y(end.place, end.row));
        current.filter(|y| visible(*y)).or_else(|| selected().filter(|y| visible(*y))).map_or(HEADER_HEIGHT, |y| y + LINE_HEIGHT / 2.)
    }

    /// The line the pointer is on, and how far down the viewport it is.
    pub(crate) fn line_under_pointer(&self) -> Option<(Caret, f32)> {
        let (caret, _) = self.hit(self.pointer?, true)?;
        Some((caret, self.caret_y(&caret)?))
    }

    /// The top of the row `caret` is on from the top of the viewport, when
    /// the row is not folded away.
    pub(crate) fn caret_y(&self, caret: &Caret) -> Option<f32> {
        let end = self.end_of(caret)?;
        self.row_y(end.place, end.row)
    }

    /// The top of `row` of file `place` from the top of the viewport, when
    /// the row is not folded away.
    fn row_y(&self, place: usize, row: usize) -> Option<f32> {
        let state = &self.files[place];
        Some((self.file_top(place) + state.sheet.row_top(row, state.wrapped.as_deref())? - self.scroll_top()) as f32)
    }

    /// The file `y` of the viewport is in.
    pub(crate) fn file_here(&self, y: f32) -> Option<usize> {
        self.stack.file_at((self.scroll_top() + f64::from(y) - f64::from(self.lead)).max(0.))
    }

    /// Go to the next change (or the previous one): the one after the
    /// change the keys last went to while that is on screen, else the first
    /// one below the top of the viewport.
    pub fn step_change(&mut self, forward: bool, cx: &mut Context<Self>) {
        // Where the glide is going counts, so quick presses add up.
        let top = self.scroll.target;
        let on_screen = |place: usize, row: usize| {
            let state = &self.files[place];
            state.sheet.row_top(row, state.wrapped.as_deref()).is_some_and(|row_top| {
                let y = self.file_top(place) + row_top - top;
                y >= 0. && y < f64::from(self.geometry.height)
            })
        };
        // Where to look from: a change starting at or after `ahead` is
        // next, one starting before `behind` is previous.
        let from_current = self.current.and_then(|(file, block)| {
            let place = self.place(file)?;
            let data = self.files[place].data.as_ref()?;
            let row = self.block_rows(&data.diff.blocks()[data.diff.block_with_id(block)?]).start;
            on_screen(place, row).then_some((place, row + 1, row))
        });
        let from = from_current.or_else(|| {
            let content = (top + f64::from(HEADER_HEIGHT) - f64::from(self.lead)).max(0.);
            let place = self.stack.file_at(content)?;
            Some(match self.row_near(place, content - self.stack.top(place)) {
                // A change that starts on the top row is the one being read.
                Some((place, row, Near::On(_))) => (place, row + 1, row),
                Some((place, row, Near::End)) => (place, row + 1, row + 1),
                Some((place, row, Near::Start)) => (place, row, row),
                None => (place, 0, 0),
            })
        });
        let Some((place, ahead, behind)) = from else {
            return;
        };
        let shows = |place: usize| (self.files[place].body == BodyKind::Rows).then(|| self.files[place].data.as_ref()).flatten();
        let target = if forward {
            let here = shows(place)
                .and_then(|data| data.diff.blocks().iter().find(|block| self.block_rows(block).start >= ahead).map(|block| (place, block)));
            here.or_else(|| (place + 1..self.files.len()).find_map(|place| shows(place)?.diff.blocks().first().map(|block| (place, block))))
        } else {
            let here = shows(place).and_then(|data| {
                data.diff.blocks().iter().rev().find(|block| self.block_rows(block).start < behind).map(|block| (place, block))
            });
            here.or_else(|| (0..place).rev().find_map(|place| shows(place)?.diff.blocks().last().map(|block| (place, block))))
        };
        let Some((place, block)) = target else {
            return;
        };
        let (id, rows) = (block.id, self.block_rows(block));
        self.current = Some((self.files[place].id, id));
        self.pointer_leads = false;
        let state = &self.files[place];
        let wrapped = state.wrapped.as_deref();
        if let (Some(first), Some(last)) =
            (state.sheet.row_top(rows.start, wrapped), state.sheet.row_top(rows.end.saturating_sub(1), wrapped))
        {
            let file_top = self.file_top(place);
            let (y, bottom) = (file_top + first - top, file_top + last + f64::from(LINE_HEIGHT) - top);
            // A change that is all on screen stays where it is.
            if y < f64::from(HEADER_HEIGHT) || bottom > f64::from(self.geometry.height) {
                self.scroll_to(file_top + first - f64::from(CHANGE_TOP), true, cx);
            }
        }
        cx.notify();
    }

    /// Open the fold nearest "here" among those on screen, or show the
    /// diff of the generated file there.
    pub fn open_fold_here(&mut self, cx: &mut Context<Self>) {
        let here = f64::from(self.here());
        let height = f64::from(self.geometry.height);
        enum What {
            Fold(usize),
            Generated,
        }
        let mut nearest: Option<(f64, FileId, What)> = None;
        for place in self.in_view.clone() {
            let Some(state) = self.files.get(place) else {
                continue;
            };
            let file_top = self.file_top(place) - self.scroll_top();
            for item in &state.sheet.items {
                let what = match item.kind {
                    ItemKind::Fold(region) => What::Fold(region),
                    ItemKind::Body(Body::Note) if state.body == BodyKind::Generated => What::Generated,
                    _ => continue,
                };
                let (top, bottom) = (file_top + item.top, file_top + item.top + item.height);
                if bottom <= 0. || top >= height {
                    continue;
                }
                let distance = if here < top { top - here } else { (here - bottom).max(0.) };
                if nearest.as_ref().is_none_or(|(least, ..)| distance < *least) {
                    nearest = Some((distance, state.id, what));
                }
            }
        }
        match nearest {
            Some((_, id, What::Fold(region))) => self.open_fold(id, region, FoldStep::All, cx),
            Some((_, id, What::Generated)) => self.show_generated(id, cx),
            None => {}
        }
    }

    /// Fold again the opened lines nearest "here" among those on screen.
    pub fn fold_again_here(&mut self, cx: &mut Context<Self>) {
        let here = f64::from(self.here());
        let height = f64::from(self.geometry.height);
        let mut nearest: Option<(f64, FileId, usize)> = None;
        for place in self.in_view.clone() {
            let Some(state) = self.files.get(place) else {
                continue;
            };
            let Some(data) = &state.data else {
                continue;
            };
            let wrapped = state.wrapped.as_deref();
            let file_top = self.file_top(place) - self.scroll_top();
            for (region, open) in state.open.iter().enumerate().filter(|(_, open)| open.is_touched()) {
                let fold = &data.regions[region];
                let (start, hidden) = (fold.start(self.mode), open.hidden(fold.len()));
                // What it shows: rows from its top, and rows up to its end.
                for shown in [start..start + hidden.start, start + hidden.end..start + fold.len()] {
                    let (Some(first), false) = (state.sheet.row_top(shown.start, wrapped), shown.is_empty()) else {
                        continue;
                    };
                    let (top, bottom) = (file_top + first, file_top + first + super::model::rows_height(&shown, wrapped));
                    if bottom <= 0. || top >= height {
                        continue;
                    }
                    let distance = if here < top { top - here } else { (here - bottom).max(0.) };
                    if nearest.is_none_or(|(least, ..)| distance < least) {
                        nearest = Some((distance, state.id, region));
                    }
                }
            }
        }
        if let Some((_, id, region)) = nearest {
            self.close_fold(id, region, cx);
        }
    }

    /// Mark the file here viewed and go to the next one.
    pub fn view_here(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.file_here(self.here()) else {
            return;
        };
        self.set_viewed(self.files[place].id, true, cx);
        if place + 1 < self.files.len() {
            self.scroll_to(self.file_top(place + 1), true, cx);
        }
    }

    /// Open the file here in the editor: at the selection's end when that
    /// is in it, else at its first change.
    pub fn open_here(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.file_here(self.here()) else {
            return;
        };
        let id = self.files[place].id;
        let at = self.selection.map(|selection| selection.head).filter(|head| head.file == id && head.side == Side::New);
        let path = self.set.read(cx).file(id).and_then(|file| file.new_path.clone());
        match (at, path) {
            (Some(head), Some(path)) => {
                let column = self.files[place].data.as_ref().map_or(0, |data| {
                    let line = data.line(Side::New, head.line);
                    line[..head.offset.min(line.len())].chars().count()
                });
                cx.emit(SurfaceEvent::Open { path, line: head.line as u32 + 1, column: column as u32 + 1 });
            }
            _ => self.open_in_editor(id, cx),
        }
    }

    /// Escape: let go of the search, else of what is selected, else of the
    /// file being edited.
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_card(cx);
        if self.find.is_some() {
            self.close_find(window, cx);
        } else if self.selection.is_some() || self.current.is_some() {
            self.current = None;
            self.set_selection(None, cx);
            cx.notify();
        } else if self.editing.is_some() {
            self.finish_editing(cx);
        }
    }
}
